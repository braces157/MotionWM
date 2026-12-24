//! Layer bindings, static poses, compositor animations and atomic layout cuts.

use super::*;
use crate::render::compositor::edge_fill::FillSurfaces;
use std::time::Instant;

/// A few frames. Two layouts of the same text on top of each other look blurred,
/// so this only takes the edge off the change.
pub(crate) const CONTENT_BLEND_NS: u64 = 33_000_000;

/// The share of a motion after which the tile looks at rest.
const RESTING_AT: f64 = 0.6;
/// A tile at rest should change once. Many apps paint a new size in two steps, so it
/// waits until the app has been quiet for the first time, and at most for the second.
const QUIET_NS: u64 = 40_000_000;
const MOST_QUIET_NS: u64 = 80_000_000;
/// After the landing, the app usually counts as done sooner than this, and the overlay
/// fades to its window. Another picture right before that would only delay it.
const LANDED_EXTRA_NS: u64 = 24_000_000;

/// A picture of the app that has to wait for its moment. A newer one replaces it.
pub(super) struct WaitingFrame {
    frame: SizedFrame,
    /// When the first picture began to wait, and when this one came.
    since_ns: u64,
    came_ns: u64,
}

impl WindowNode {
    /// Returns the uniform source content scale applied to Layer 2 (`(1.0, 1.0)` on all
    /// same-DPI resizes; uniform `target_dpi / source_backing_dpi` on mixed-DPI transfers).
    pub fn applied_source_scale(&self) -> (f32, f32) {
        if self.source_backing.is_none() || self.source_covers_end {
            return (1.0, 1.0);
        }
        compute_source_content_scale(self.source_backing_dpi, self.target_dpi)
    }

    #[allow(clippy::too_many_arguments)]
    fn configure_backdrop_layer(
        &self,
        show_backdrop: bool,
        grow_x: bool,
        grow_y: bool,
        eff_src_w: i32,
        eff_src_h: i32,
        max_w: i32,
        max_h: i32,
    ) -> Result<()> {
        unsafe {
            if !show_backdrop {
                self.backdrop_scale.SetScaleX2(0.0)?;
                self.backdrop_scale.SetScaleY2(0.0)?;
                return Ok(());
            }
            if grow_x && !grow_y && self.current_edge_bands.is_some() {
                // Horizontal grow or column->row reshape: continue uniform horizontal bands
                // (titlebar, editor canvas, status bar) aligned vertically with Layer 2.
                self.backdrop_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                self.backdrop_visual.SetContent(&self.right_bands_surface)?;
                self.backdrop_scale.SetScaleX2(max_w.max(1) as f32)?;
                self.backdrop_scale.SetScaleY2(
                    eff_src_h.max(max_h).max(GRID_DIM as i32) as f32 / GRID_DIM as f32,
                )?;
            } else if grow_y && !grow_x && self.current_edge_bands.is_some() {
                // Vertical grow: continue uniform vertical column bands (sidebar vs editor)
                // aligned horizontally with Layer 2.
                self.backdrop_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                self.backdrop_visual
                    .SetContent(&self.bottom_bands_surface)?;
                self.backdrop_scale.SetScaleX2(
                    eff_src_w.max(max_w).max(GRID_DIM as i32) as f32 / GRID_DIM as f32,
                )?;
                self.backdrop_scale.SetScaleY2(max_h.max(1) as f32)?;
            } else {
                self.backdrop_visual.SetBitmapInterpolationMode(
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                )?;
                self.backdrop_visual.SetContent(&self.backdrop_surface)?;
                self.backdrop_scale.SetScaleX2(max_w.max(1) as f32)?;
                self.backdrop_scale.SetScaleY2(max_h.max(1) as f32)?;
            }
        }
        Ok(())
    }

    /// Configures the visual layers of this persistent node for a fresh or retargeted
    /// transition, enforcing the single-authoritative-content invariant.
    #[allow(clippy::too_many_arguments)]
    pub fn configure_layers(
        &mut self,
        gpu: &D3d11Context,
        device: &IDCompositionDesktopDevice,
        authoritative_content: AuthoritativeContent,
        source_backing: Option<StillSource>,
        source_content_size: (i32, i32),
        source_backing_dpi: u32,
        target_dpi: u32,
        source_covers_end: bool,
        live_visual: Option<LiveThumbVisual>,
        backdrop_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        area: Rect,
        start_pose: Pose,
        end_pose: Pose,
        source_frame: Rect,
    ) -> Result<()> {
        // The scene may have already selected a cached or returned frozen layout.
        // Keep it ahead of a live visual retained for a later cut.
        let content = match (&source_backing, authoritative_content) {
            (Some(_), AuthoritativeContent::CachedDestination) => {
                AuthoritativeContent::CachedDestination
            }
            (Some(_), _) => AuthoritativeContent::SourceSnapshot,
            (None, wanted)
                if live_visual.is_some()
                    && (wanted == AuthoritativeContent::LiveWindow
                        || !self.shape.exposes_new_pixels()) =>
            {
                AuthoritativeContent::LiveWindow
            }
            (None, _) => AuthoritativeContent::None,
        };
        let plan = AuthoritativeLayerPlan::initial(self.shape, content, source_covers_end);

        // Reset layer bindings cleanly before attaching the new generation's textures.
        // DWM unregisters immediately, before DComp presents the replacement.
        // Keep the last visible live cut registered through a rapid reversal.
        if self.authoritative == AuthoritativeContent::LiveWindow || self.follows_window {
            self.detached_live = self.live.take();
        }
        unsafe {
            self.source_layer.SetEffect(None)?;
            self.source_layer.RemoveAllVisuals()?;
            self.live_slot.RemoveAllVisuals()?;
            self.live_slot.SetEffect(None)?;
            self.follow_slot.RemoveAllVisuals()?;
            self.validated_layer.RemoveAllVisuals()?;
            self.validated_layer.SetEffect(None)?;
            self.group.SetEffect(None)?;
        }
        self.source_image = None;
        self.validated_image = None;
        self.fading_surface = None;
        self.group_fade = None;
        self.validated_surface = None;
        self.follows_window = false;
        self.interrupted = self.motion.take();
        self.blend_until_ns = None;
        self.has_validated_gpu_surface = false;
        self.authoritative = AuthoritativeContent::None;
        self.validated_ready_at_ns = None;
        self.swap_after_ns = 0;
        self.waiting_frame = None;
        self.shows_old_layout = false;
        self.page_is_old = false;
        self.placed_ns = None;
        self.validated_reason = None;
        self.source_content_size = source_content_size;
        self.source_backing_dpi = source_backing_dpi;
        self.target_dpi = target_dpi;
        self.source_covers_end = plan.source_covers_end && plan.attach_source_layer();

        if let Some(bg) = backdrop_bgra {
            self.set_backdrop_color(gpu, bg)?;
        }
        if let Some(bands) = edge_bands {
            self.set_edge_bands(gpu, bands)?;
        }

        // Single authoritative content visual: attach EITHER `source_backing`
        // (CachedDestination or SourceSnapshot) OR `live_slot` — NEVER two layouts!
        let max_w = source_frame
            .width
            .max(start_pose.rect.width)
            .max(end_pose.rect.width)
            .max(1);
        let max_h = source_frame
            .height
            .max(start_pose.rect.height)
            .max(end_pose.rect.height)
            .max(1);

        // Position the static first frame before SetWindowPos runs.
        self.start_pose = start_pose;
        self.end_pose = end_pose;
        self.source_frame = source_frame;

        self.detach_source();
        if let Some(still) = source_backing {
            self.source_backing = Some(still);
            self.attach_source_image(device, (max_w, max_h))?;
        }

        if plan.attach_live_layer()
            && let Some(live) = &live_visual
        {
            // A new live picture is empty in its first frame. The last one, below it,
            // covers for it.
            let last = self
                .detached_live
                .as_ref()
                .filter(|old| old.hwnd == live.hwnd);
            unsafe {
                if let Some(last) = last {
                    self.live_slot.AddVisual(&last.visual, false, None)?;
                }
                self.live_slot.AddVisual(&live.visual, false, None)?;
            }
        }
        self.authoritative = plan.content;
        self.live = live_visual;

        self.apply_static_pose(device, area, start_pose)?;

        // A fitted image covers the tile on its own. Sampled colors stand in
        // where there is no image.
        let uncovered = self
            .source_image
            .as_ref()
            .is_none_or(|image| !image.covers(self.source_image_size(), (max_w, max_h)));
        self.configure_backdrop_layer(
            plan.show_backdrop_bands && uncovered,
            max_w > source_frame.width + 2,
            max_h > source_frame.height + 2,
            source_frame.width,
            source_frame.height,
            max_w,
            max_h,
        )?;
        Ok(())
    }

    /// True once the tile has almost landed, where every change of its content is seen.
    pub fn rests(&self, now_ns: u64) -> bool {
        self.motion.as_ref().is_none_or(|m| {
            let moving = (m.timing.duration_ns as f64 * RESTING_AT) as u64;
            now_ns >= m.timing.start_ns.saturating_add(moving)
        })
    }

    pub fn motion_end_ns(&self) -> Option<u64> {
        let timing = self.motion?.timing;
        Some(timing.start_ns.saturating_add(timing.duration_ns))
    }

    /// True once the tile stands, or will by the time a new picture has dissolved in.
    pub fn has_landed(&self, now_ns: u64) -> bool {
        self.motion.as_ref().is_some_and(|m| {
            let end_ns = m.timing.start_ns.saturating_add(m.timing.duration_ns);
            now_ns.saturating_add(CONTENT_BLEND_NS) >= end_ns
        })
    }

    fn attach_source_image(
        &mut self,
        device: &IDCompositionDesktopDevice,
        reach: (i32, i32),
    ) -> Result<()> {
        let Some(still) = &self.source_backing else {
            return Ok(());
        };
        // The layer's DPI scale applies to the image, so fit in image pixels.
        let (sx, sy) = self.applied_source_scale();
        let reach = (
            (reach.0 as f32 / sx).ceil() as i32,
            (reach.1 as f32 / sy).ceil() as i32,
        );
        let size = self.source_image_size();
        let image = match still {
            StillSource::GpuSurface(surface) => Fitted::from_surface(
                device,
                surface,
                size,
                self.source_backing_dpi,
                self.edge_bars,
                reach,
            )?,
            StillSource::DwmFrozen(bands) => bands.fit(device, size, reach)?,
        };
        unsafe { self.source_layer.AddVisual(&image.root, false, None)? };
        self.source_image = Some(image);
        Ok(())
    }

    /// Shows the window's background behind the edges of whichever image on this
    /// tile has the given size.
    pub(in crate::render::compositor) fn fill_gaps(
        &self,
        device: &IDCompositionDesktopDevice,
        size: (i32, i32),
        fill: &FillSurfaces,
    ) -> Result<()> {
        for (image, _) in self.images() {
            let own = image.size();
            if own.0.abs_diff(size.0) <= 2 && own.1.abs_diff(size.1) <= 2 {
                image.set_fill(device, fill)?;
            }
        }
        Ok(())
    }

    fn source_image_size(&self) -> (i32, i32) {
        let pick = |content: i32, frame: i32| if content > 0 { content } else { frame }.max(1);
        (
            pick(self.source_content_size.0, self.source_frame.width),
            pick(self.source_content_size.1, self.source_frame.height),
        )
    }

    /// The area an image fills in a tile at `rect`. Pop-ins and pop-outs scale
    /// the whole group, so their content keeps one size.
    fn content_span(&self, rect: Rect) -> (f32, f32) {
        let (w, h) = match self.shape {
            TileTransitionShape::PopIn => (self.end_pose.rect.width, self.end_pose.rect.height),
            TileTransitionShape::PopOut => self.source_image_size(),
            _ => (rect.width, rect.height),
        };
        (w.max(1) as f32, h.max(1) as f32)
    }

    fn images(&self) -> impl Iterator<Item = (&Fitted, (f32, f32))> {
        let source = self
            .source_image
            .iter()
            .map(|i| (i, self.applied_source_scale()));
        source.chain(self.validated_image.iter().map(|i| (i, (1.0, 1.0))))
    }

    fn follow_motion(
        &self,
        device: &IDCompositionDesktopDevice,
        image: &Fitted,
        (sx, sy): (f32, f32),
    ) -> Result<()> {
        let span = |rect| {
            let (w, h) = self.content_span(rect);
            (w / sx, h / sy)
        };
        match self.motion {
            Some(m) => image.animate(device, span(m.from), span(m.to), m.timing, m.begin_qpc),
            None => image.place(span(self.current_pose.rect)),
        }
    }

    /// Positions the node statically at `pose` (used for initial frame and static fallback).
    pub fn apply_static_pose(
        &mut self,
        device: &IDCompositionDesktopDevice,
        area: Rect,
        pose: Pose,
    ) -> Result<()> {
        self.current_pose = pose;
        self.motion = None;
        for (image, scale) in self.images() {
            self.follow_motion(device, image, scale)?;
        }
        let rect = pose.rect;
        let popin = matches!(self.shape, TileTransitionShape::PopIn);
        let popout = matches!(self.shape, TileTransitionShape::PopOut);
        unsafe {
            self.group.SetOffsetX2((rect.x - area.x) as f32)?;
            self.group.SetOffsetY2((rect.y - area.y) as f32)?;
            let (w, h) = self.content_span(rect);
            self.clip.SetRight2(w - self.clip_inset)?;
            self.clip.SetBottom2(h - self.clip_inset)?;
            self.frame.place(device, (w, h))?;
            if popin {
                let sx = rect.width.max(1) as f32 / self.end_pose.rect.width.max(1) as f32;
                let sy = rect.height.max(1) as f32 / self.end_pose.rect.height.max(1) as f32;
                self.popin_scale.SetScaleX2(sx)?;
                self.popin_scale.SetScaleY2(sy)?;
            } else if popout {
                let (sw, sh) = self.source_image_size();
                let (sx, sy) = popout_scale_factors(rect, (sw, sh));
                self.popin_scale.SetScaleX2(sx)?;
                self.popin_scale.SetScaleY2(sy)?;
            } else {
                self.popin_scale.SetScaleX2(1.0)?;
                self.popin_scale.SetScaleY2(1.0)?;
            }
            let opacity = f32::from(pose.alpha) / 255.0 * self.see_through.0;
            if opacity >= 1.0 {
                self.group.SetEffect(None)?;
                self.group_fade = None;
            } else {
                let fx = device.CreateEffectGroup()?;
                fx.SetOpacity2(opacity)?;
                self.group.SetEffect(&fx)?;
                self.group_fade = Some(fx);
            }
        }
        let (ssx, ssy) = self.applied_source_scale();
        unsafe {
            self.source_scale.SetScaleX2(ssx)?;
            self.source_scale.SetScaleY2(ssy)?;
        }
        Ok(())
    }

    /// How opaque the window looks on screen now.
    pub fn see_through_at(&self, now_ns: u64) -> f32 {
        let (from, to) = self.see_through;
        let progress = self.motion.map_or(1.0, |m| m.progress_at(now_ns));
        from + (to - from) * progress as f32
    }

    pub fn interrupts_motion(&self) -> bool {
        self.interrupted.is_some()
    }

    /// Where the interrupted motion has brought the tile by now. The old tree stays on
    /// screen while the new one is built, which can take several frames.
    pub fn take_place_on_screen(&mut self, now_ns: u64) -> Option<Rect> {
        self.interrupted.take().map(|m| m.rect_at(now_ns))
    }

    /// Lets a motion that has not begun start from another place.
    pub fn restart_from(
        &mut self,
        device: &IDCompositionDesktopDevice,
        area: Rect,
        rect: Rect,
    ) -> Result<Pose> {
        self.start_pose.rect = rect;
        if let Some(path) = &mut self.local_path {
            path.start = rect;
        }
        self.apply_static_pose(device, area, self.start_pose)?;
        Ok(self.start_pose)
    }

    /// Commits GPU-clock DirectComposition animations for position, clip, pop-in scale,
    /// opacity, border and shadow on one unified timing curve.
    pub(crate) fn commit_gpu_animations(
        &mut self,
        device: &IDCompositionDesktopDevice,
        area: Rect,
        from: Pose,
        to: Pose,
        timing: SlideTiming,
        begin_qpc: i64,
    ) -> Result<()> {
        let popin = matches!(self.shape, TileTransitionShape::PopIn);
        let popout = matches!(self.shape, TileTransitionShape::PopOut);
        unsafe {
            if from.rect.x != to.rect.x {
                let ax = win_sched::create_curve_animation(
                    device,
                    timing,
                    begin_qpc,
                    (from.rect.x - area.x) as f32,
                    (to.rect.x - area.x) as f32,
                )?;
                self.group.SetOffsetX(&ax)?;
            } else {
                self.group.SetOffsetX2((to.rect.x - area.x) as f32)?;
            }

            if from.rect.y != to.rect.y {
                let ay = win_sched::create_curve_animation(
                    device,
                    timing,
                    begin_qpc,
                    (from.rect.y - area.y) as f32,
                    (to.rect.y - area.y) as f32,
                )?;
                self.group.SetOffsetY(&ay)?;
            } else {
                self.group.SetOffsetY2((to.rect.y - area.y) as f32)?;
            }

            let (span0, span1) = (self.content_span(from.rect), self.content_span(to.rect));
            self.frame
                .animate(device, span0, span1, timing, begin_qpc)?;
            let cut = |a: f32, b: f32| {
                let (a, b) = (a - self.clip_inset, b - self.clip_inset);
                (a != b)
                    .then(|| win_sched::create_curve_animation(device, timing, begin_qpc, a, b))
                    .transpose()
            };
            match cut(span0.0, span1.0)? {
                Some(right) => self.clip.SetRight(&right)?,
                None => self.clip.SetRight2(span1.0 - self.clip_inset)?,
            }
            match cut(span0.1, span1.1)? {
                Some(bottom) => self.clip.SetBottom(&bottom)?,
                None => self.clip.SetBottom2(span1.1 - self.clip_inset)?,
            }
            if popin {
                let sx0 = from.rect.width.max(1) as f32 / self.end_pose.rect.width.max(1) as f32;
                let sy0 = from.rect.height.max(1) as f32 / self.end_pose.rect.height.max(1) as f32;
                let sx1 = to.rect.width.max(1) as f32 / self.end_pose.rect.width.max(1) as f32;
                let sy1 = to.rect.height.max(1) as f32 / self.end_pose.rect.height.max(1) as f32;
                if (sx0 - sx1).abs() > 1e-4 {
                    let asx =
                        win_sched::create_curve_animation(device, timing, begin_qpc, sx0, sx1)?;
                    self.popin_scale.SetScaleX(&asx)?;
                } else {
                    self.popin_scale.SetScaleX2(sx1)?;
                }
                if (sy0 - sy1).abs() > 1e-4 {
                    let asy =
                        win_sched::create_curve_animation(device, timing, begin_qpc, sy0, sy1)?;
                    self.popin_scale.SetScaleY(&asy)?;
                } else {
                    self.popin_scale.SetScaleY2(sy1)?;
                }
            } else if popout {
                let (sw, sh) = self.source_image_size();
                let (sx0, sy0) = popout_scale_factors(from.rect, (sw, sh));
                let (sx1, sy1) = popout_scale_factors(to.rect, (sw, sh));
                if (sx0 - sx1).abs() > 1e-4 {
                    let asx =
                        win_sched::create_curve_animation(device, timing, begin_qpc, sx0, sx1)?;
                    self.popin_scale.SetScaleX(&asx)?;
                } else {
                    self.popin_scale.SetScaleX2(sx1)?;
                }
                if (sy0 - sy1).abs() > 1e-4 {
                    let asy =
                        win_sched::create_curve_animation(device, timing, begin_qpc, sy0, sy1)?;
                    self.popin_scale.SetScaleY(&asy)?;
                } else {
                    self.popin_scale.SetScaleY2(sy1)?;
                }
            } else {
                self.popin_scale.SetScaleX2(1.0)?;
                self.popin_scale.SetScaleY2(1.0)?;
            }

            // Keep Layer 2 at strict 1:1 native scale on same-DPI resizes (or uniform
            // DPI compensation ONLY when `source_backing_dpi != target_dpi`) — NEVER
            // stretch application text, icons, or sidebars across growing axes!
            let (ssx, ssy) = self.applied_source_scale();
            self.source_scale.SetScaleX2(ssx)?;
            self.source_scale.SetScaleY2(ssy)?;

            let a0 = f32::from(from.alpha) / 255.0 * self.see_through.0;
            let a1 = f32::from(to.alpha) / 255.0 * self.see_through.1;
            if (a0 - a1).abs() > 1e-4 {
                let fx = device.CreateEffectGroup()?;
                let aa = win_sched::create_curve_animation(device, timing, begin_qpc, a0, a1)?;
                win_sched::animate_opacity(&fx, a0, &aa)?;
                self.group.SetEffect(&fx)?;
                self.group_fade = Some(fx);
            } else if a1 >= 1.0 {
                self.group.SetEffect(None)?;
                self.group_fade = None;
            } else {
                let fx = device.CreateEffectGroup()?;
                fx.SetOpacity2(a1)?;
                self.group.SetEffect(&fx)?;
                self.group_fade = Some(fx);
            }
        }

        self.motion = Some(NodeMotion {
            from: from.rect,
            to: to.rect,
            timing,
            begin_qpc,
        });
        for (image, scale) in self.images() {
            self.follow_motion(device, image, scale)?;
        }

        Ok(())
    }

    /// Shows a picture of the tile's new size, or keeps it until its moment has come:
    /// a shrinking tile has to be small enough, a dissolve has to be over, and at rest
    /// the app has to be quiet unless the picture is `settled`.
    pub fn show_frame(
        &mut self,
        device: &IDCompositionDesktopDevice,
        frame: SizedFrame,
        settled: bool,
        origin: Instant,
        now_ns: u64,
    ) -> Result<()> {
        let since_ns = self.waiting_frame.take().map_or(now_ns, |w| w.since_ns);
        let waiting = WaitingFrame {
            frame,
            since_ns,
            came_ns: if settled { 0 } else { now_ns },
        };
        if now_ns < self.due_ns(&waiting, now_ns) {
            self.waiting_frame = Some(waiting);
            return Ok(());
        }
        self.present_frame(device, waiting.frame, origin, now_ns)
    }

    fn due_ns(&self, waiting: &WaitingFrame, now_ns: u64) -> u64 {
        let free = self.swap_after_ns.max(self.blend_until_ns.unwrap_or(0));
        if waiting.came_ns == 0 || !self.rests(now_ns) {
            return free;
        }
        let quiet = waiting.came_ns.saturating_add(QUIET_NS);
        let due = free.max(quiet.min(waiting.since_ns.saturating_add(MOST_QUIET_NS)));
        if self.has_landed(waiting.since_ns) {
            due.saturating_add(LANDED_EXTRA_NS)
        } else {
            due
        }
    }

    fn present_frame(
        &mut self,
        device: &IDCompositionDesktopDevice,
        frame: SizedFrame,
        origin: Instant,
        now_ns: u64,
    ) -> Result<()> {
        let SizedFrame {
            surface,
            size,
            earlier,
        } = frame;
        match earlier {
            None => self.present_validated_gpu_surface(device, surface, size, origin, now_ns),
            Some(earlier) => {
                self.present_cached_destination(device, surface, size, origin, now_ns)?;
                self.shows_old_layout = matches!(earlier, Earlier::Old { .. });
                Ok(())
            }
        }
    }

    /// Shows the frame that [`Self::show_frame`] kept, once it is due. Returns its size.
    pub fn show_waiting_frame(
        &mut self,
        device: &IDCompositionDesktopDevice,
        origin: Instant,
        now_ns: u64,
    ) -> Option<(i32, i32)> {
        let due = self.due_ns(self.waiting_frame.as_ref()?, now_ns);
        let frame = self.waiting_frame.take_if(|_| now_ns >= due)?.frame;
        let size = frame.size;
        self.present_frame(device, frame, origin, now_ns).ok()?;
        Some(size)
    }

    /// True while a new picture dissolves in or waits for its moment.
    pub fn is_changing(&self, now_ns: u64) -> bool {
        self.waiting_frame.is_some() || self.blend_until_ns.is_some_and(|end| now_ns < end)
    }

    pub fn has_waiting_frame(&self) -> bool {
        self.waiting_frame.is_some()
    }

    /// Forgets a frame of the app that turned out to be incomplete.
    pub fn drop_waiting_frame(&mut self) {
        let dropped = self.waiting_frame.take_if(|w| w.frame.earlier.is_none());
        if dropped.is_some() {
            // The app may bring the same picture again, and nobody has seen it yet.
            self.last_content_hash = None;
        }
    }

    /// Shows the window itself on top of its last picture. A tile that is done but has
    /// to wait for a neighbor keeps following its app this way.
    pub fn follow_window(
        &mut self,
        device: &IDCompositionDesktopDevice,
        live: LiveThumbVisual,
        origin: Instant,
        now_ns: u64,
    ) -> Result<()> {
        // The app may have changed since its last picture.
        let begin = win_sched::begin_qpc_at(device, origin, now_ns)?;
        let fade_in = win_sched::opacity_ease(device, begin, CONTENT_BLEND_NS, (0.0, 1.0))?;
        unsafe {
            self.follow_slot.RemoveAllVisuals()?;
            self.follow_slot.SetEffect(&fade_in)?;
            self.follow_slot.AddVisual(&live.visual, false, None)?;
        }
        self.live = Some(live);
        self.follows_window = true;
        Ok(())
    }

    /// Returns to the last picture. The window turned out to be incomplete.
    pub fn unfollow_window(&mut self) -> bool {
        if !std::mem::take(&mut self.follows_window) {
            return false;
        }
        let _ = unsafe { self.follow_slot.RemoveAllVisuals() };
        // DWM forgets a thumbnail at once, ahead of the commit that removes it.
        self.detached_live = self.live.take();
        true
    }

    /// Shows a picture of the app at its new size. It dissolves in over the image
    /// already on screen, which stays opaque below, so nothing shines through, and
    /// joins the running edge animation.
    pub fn present_validated_gpu_surface(
        &mut self,
        device: &IDCompositionDesktopDevice,
        surface: Rc<IDCompositionSurface>,
        size: (i32, i32),
        origin: Instant,
        now_ns: u64,
    ) -> Result<()> {
        let reach = (
            self.start_pose.rect.width.max(self.end_pose.rect.width),
            self.start_pose.rect.height.max(self.end_pose.rect.height),
        );
        let size = (
            if size.0 > 0 { size.0 } else { reach.0 }.max(1),
            if size.1 > 0 { size.1 } else { reach.1 }.max(1),
        );
        let image = Fitted::from_surface(
            device,
            &surface,
            size,
            self.target_dpi,
            self.edge_bars,
            reach,
        )?;
        self.follow_motion(device, &image, (1.0, 1.0))?;

        let covered = self.source_image.is_some() || self.validated_image.is_some();
        unsafe {
            self.validated_layer.RemoveAllVisuals()?;
            if let Some(previous) = self.validated_image.take() {
                self.source_layer.RemoveAllVisuals()?;
                self.source_layer.SetEffect(None)?;
                self.source_scale.SetScaleX2(1.0)?;
                self.source_scale.SetScaleY2(1.0)?;
                self.source_layer.AddVisual(&previous.root, false, None)?;
                self.source_image = Some(previous);
                self.fading_surface = self.validated_surface.take();
            }
            if covered {
                let begin = win_sched::begin_qpc_at(device, origin, now_ns)?;
                let fade_in = win_sched::opacity_ease(device, begin, CONTENT_BLEND_NS, (0.0, 1.0))?;
                let gone = win_sched::opacity_step(device, begin, CONTENT_BLEND_NS, 1.0, 0.0)?;
                self.validated_layer.SetEffect(&fade_in)?;
                self.source_layer.SetEffect(&gone)?;
                self.blend_until_ns = Some(now_ns.saturating_add(CONTENT_BLEND_NS));
            } else {
                self.validated_layer.SetEffect(None)?;
            }
            self.validated_layer.AddVisual(&image.root, false, None)?;
            self.live_slot.RemoveAllVisuals()?;
            self.live_slot.SetEffect(None)?;
        }
        self.unfollow_window();
        self.validated_image = Some(image);
        self.validated_surface = Some(surface);
        self.has_validated_gpu_surface = true;
        self.authoritative = AuthoritativeContent::ValidatedDestination;
        self.source_covers_end = true;
        self.source_content_size = size;
        self.detach_source();
        self.configure_backdrop_layer(false, false, false, 0, 0, 0, 0)
    }

    /// Like [`Self::present_validated_gpu_surface`], but a cached picture never
    /// authorizes the native handoff.
    pub fn present_cached_destination(
        &mut self,
        device: &IDCompositionDesktopDevice,
        surface: Rc<IDCompositionSurface>,
        size: (i32, i32),
        origin: Instant,
        now_ns: u64,
    ) -> Result<()> {
        self.present_validated_gpu_surface(device, surface, size, origin, now_ns)?;
        self.has_validated_gpu_surface = false;
        self.authoritative = AuthoritativeContent::CachedDestination;
        Ok(())
    }

    /// Starts a compositor-clock fade-out of the entire compositor node (used ONLY when
    /// the underlying native window is verified aligned and painted).
    pub fn begin_handoff_fade(
        &mut self,
        device: &IDCompositionDesktopDevice,
        origin: Instant,
        start_ns: u64,
        fade_ns: u64,
    ) -> Result<()> {
        let fx = unsafe { device.CreateEffectGroup()? };
        let shown = self.see_through.1;
        win_sched::apply_linear_opacity_ramp(device, origin, &fx, start_ns, fade_ns, shown, 0.0)?;
        unsafe { self.group.SetEffect(&fx)? };
        self.group_fade = Some(fx);
        Ok(())
    }
}

pub(super) fn popout_scale_factors(rect: Rect, source_size: (i32, i32)) -> (f32, f32) {
    let sw = source_size.0.max(1) as f32;
    let sh = source_size.1.max(1) as f32;
    (
        rect.width.max(1) as f32 / sw,
        rect.height.max(1) as f32 / sh,
    )
}

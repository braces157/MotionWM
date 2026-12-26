//! Layer bindings, static poses, compositor animations and atomic layout cuts.

use super::content::{Cut, Moment, Together};
use super::fitted::Margins;
use super::*;
use crate::render::compositor::edge_fill::FillSurfaces;
use crate::render::compositor::validation::{Hold, Layout, Shift};
use std::time::Instant;

/// A few frames. Two layouts of the same text on top of each other look blurred,
/// so this only takes the edge off the change.
pub(crate) const CONTENT_BLEND_NS: u64 = 33_000_000;
/// In a tile that stands, such a change is all that moves. Taking its time, it looks like
/// the page settles, and not like a blink.
const RESTING_BLEND_NS: u64 = 110_000_000;
/// The first look of a new app has only its color below it, so it can take its time.
const FIRST_LOOK_NS: u64 = 80_000_000;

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
        self.carried = None;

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
        self.frame
            .set_shares(self.authoritative != AuthoritativeContent::LiveWindow)?;

        self.apply_static_pose(device, area, start_pose)?;

        // A fitted image covers the tile on its own. Sampled colors stand in
        // where there is no image.
        let uncovered = self
            .source_image
            .as_ref()
            .is_none_or(|image| !image.covers(self.source_image_size(), (max_w, max_h)));
        // The bands continue a picture. A tile without one gets a single color.
        let continues = |grows: bool| grows && !self.is_bare();
        self.configure_backdrop_layer(
            plan.show_backdrop_bands && uncovered,
            continues(max_w > source_frame.width + 2),
            continues(max_h > source_frame.height + 2),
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

    pub fn motion_start_ns(&self) -> Option<u64> {
        Some(self.motion?.timing.start_ns)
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
            StillSource::GpuSurface(picture) => {
                let (start, end) = (self.start_pose.rect, self.end_pose.rect);
                let cut = self.cut_between(picture, size, (start, end), (sx, sy));
                let margins = self.margins_of(size, self.source_backing_dpi, cut.as_ref());
                Fitted::from_picture(device, picture, size, margins, reach)?
            }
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
        fill: &Rc<FillSurfaces>,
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

    fn margins_of(&self, size: (i32, i32), dpi: u32, cut: Option<&Cut>) -> Margins {
        Margins::new(size, dpi, self.edge_bars.of(size)).around(cut, size)
    }

    /// Learns how a page moves before it does, from an earlier picture of its next layout.
    pub fn foresee(&mut self, now: &Layout, next: &Layout) {
        let tile = next.page.size();
        let known = self.ways.of(now, tile);
        // What another size has shown is only a part of it.
        if known.is_none_or(|way| !way.is_seen)
            && let Some(shift) = now.shift_to(next)
        {
            self.ways.learn(now, next, shift);
        }
    }

    /// How a picture has to be cut whose tile goes from one place to another, so that its
    /// content can move like that of the app.
    pub fn cut_between(
        &self,
        picture: &Picture,
        size: (i32, i32),
        (from, to): (Rect, Rect),
        (sx, sy): (f32, f32),
    ) -> Option<Cut> {
        let shown = |rect| {
            let (w, h) = self.content_span(rect);
            ((w / sx).round(), (h / sy).round())
        };
        let ((w0, h0), (w1, h1)) = (shown(from), shown(to));
        let ends = ((w0 as i32, h0 as i32), (w1 as i32, h1 as i32));
        let layout = picture.layout()?;
        let way = self.ways.of(&layout, ends.1)?;
        let seen = self.carried.map(|margins| margins.moved_in((w0, h0)));
        Cut::between(&way, size, ends, seen)
    }

    /// Lets a new picture take over from the one on screen while the tile moves. Also gives
    /// the margins with which that one has to go on until it is gone.
    fn hand_over(
        &mut self,
        picture: &Picture,
        size: (i32, i32),
        now_ns: u64,
    ) -> (Margins, Option<Margins>) {
        let rect = self
            .motion
            .map_or(self.current_pose.rect, |m| m.rect_at(now_ns));
        let own = |node: &Self| {
            let cut = node.cut_between(picture, size, (rect, node.end_pose.rect), (1.0, 1.0));
            (node.margins_of(size, node.target_dpi, cut.as_ref()), None)
        };
        let layouts = |old: &Picture| Some((old.layout()?, picture.layout()?));
        let Some((image, old, can_cut)) = self.on_screen() else {
            return own(self);
        };
        let Some((before, after)) = layouts(old) else {
            return own(self);
        };
        let shift = before.shift_to(&after);
        let stays = |s: Shift| s.by == 0 && s.hold == Hold::Top;
        // A video or new messages do not make another page of it.
        let is_same_page = || !after.page.is_other_page(&before.page);
        if image.size() == size && can_cut && shift.map_or_else(is_same_page, stays) {
            return (image.margins(), None);
        }
        let Some(shift) = shift else {
            self.ways.meet(&before, &after, None);
            return own(self);
        };
        let (w, h) = self.content_span(rect);
        let now = Moment {
            tile: (w.round() as i32, h.round() as i32),
            moved: image.margins().moved_in((w.round(), h.round())),
        };
        let together = Together::new(&before, &after, &shift, now);
        let old_dpi = before.page.dpi();
        let old_margins = can_cut
            .then(|| self.margins_of(image.size(), old_dpi, together.old.as_ref()))
            .filter(|margins| *margins != image.margins());
        let margins = self.margins_of(size, self.target_dpi, together.new.as_ref());
        self.ways.meet(&before, &after, Some(shift));
        (margins, old_margins)
    }

    /// The picture on screen, and whether it can be cut in another way.
    fn on_screen(&self) -> Option<(&Fitted, &Picture, bool)> {
        match (&self.validated_image, &self.validated_surface) {
            (Some(image), Some(picture)) => Some((image, &**picture, true)),
            _ if self.applied_source_scale() != (1.0, 1.0) => None,
            _ => match (self.source_image.as_ref()?, self.source_backing.as_ref()?) {
                (image, StillSource::GpuSurface(picture)) => Some((image, &**picture, true)),
                (image, StillSource::DwmFrozen(bands)) => {
                    bands.picture().map(|picture| (image, picture, false))
                }
            },
        }
    }

    /// Like [`Self::hand_over`] for a picture of a size that the tile only passes.
    fn pass_over(&mut self, picture: &Picture, size: (i32, i32), now_ns: u64) -> Margins {
        let now = self.motion.map(|m| m.rect_at(now_ns));
        let (now, end) = (now.unwrap_or(self.current_pose.rect), self.end_pose.rect);
        let taken_over = self.on_screen().and_then(|(image, old, _)| {
            let (before, after) = (old.layout()?, picture.layout()?);
            Some((image.margins(), before, after))
        });
        let taken_over = taken_over.and_then(|(margins, before, after)| {
            let shift = before.shift_to(&after);
            self.ways.meet(&before, &after, shift);
            Some((margins, before, after, shift?))
        });
        let cut = if let Some((margins, before, after, shift)) = taken_over {
            let whole = |(w, h): (f32, f32)| (w.round() as i32, h.round() as i32);
            let (tile, end) = (self.content_span(now), whole(self.content_span(end)));
            let now = Moment {
                tile: whole(tile),
                moved: margins.moved_in((tile.0.round(), tile.1.round())),
            };
            let way = self.ways.of(&after, end);
            Cut::passing((&before, &after), &shift, now, way.as_ref(), end)
        } else {
            self.cut_between(picture, size, (now, end), (1.0, 1.0))
        };
        self.margins_of(size, self.target_dpi, cut.as_ref())
    }

    /// The picture on screen, cut in another way.
    fn cut_again(
        &self,
        device: &IDCompositionDesktopDevice,
        margins: Margins,
        reach: (i32, i32),
    ) -> Result<Option<Fitted>> {
        let shown = match (&self.validated_image, &self.validated_surface) {
            (Some(image), Some(picture)) => (image, picture),
            _ => match (&self.source_image, &self.source_backing) {
                (Some(image), Some(StillSource::GpuSurface(picture))) => (image, picture),
                _ => return Ok(None),
            },
        };
        let (image, picture) = shown;
        let again = Fitted::from_picture(device, picture, image.size(), margins, reach)?;
        if let Some(fill) = image.fill() {
            again.set_fill(device, &fill)?;
        }
        self.follow_motion(device, &again, (1.0, 1.0))?;
        Ok(Some(again))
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
        self.place_glass(device, area, pose)
    }

    /// Its window was hidden and is there now, for example because the new layout has room
    /// for it.
    pub fn arrives(&self) -> bool {
        !self.was_uncloaked && self.start_pose == self.end_pose
    }

    /// The way of this tile over its display.
    pub fn passing(&self) -> Passing {
        let fade = |pose: Pose| f32::from(pose.alpha) / 255.0;
        Passing {
            start: self.start_pose.rect,
            end: self.end_pose.rect,
            fade: (fade(self.start_pose), fade(self.end_pose)),
            appears: self.start_pose.alpha < self.end_pose.alpha || self.arrives(),
            leaves: self.shape == TileTransitionShape::PopOut,
        }
    }

    /// Decides how much this tile hides of those that it passes over. An interrupted motion
    /// goes on with what is on screen. `new_glass` gives a piece of the wallpaper.
    pub fn hide_below(
        &mut self,
        device: &IDCompositionDesktopDevice,
        area: Rect,
        (hides, veil): (Hides, Veil),
        now_ns: u64,
        new_glass: impl FnOnce() -> Option<Glass>,
    ) -> Result<()> {
        let (from, to) = self.hides_below;
        let before = self
            .interrupted
            .map(|motion| from + (to - from) * motion.progress_at(now_ns) as f32);
        self.hides_below = (before.unwrap_or(hides.start), hides.end);
        self.veil = veil;
        self.needs_glass = hides.passes
            && self.hides_below != (0.0, 0.0)
            && (self.see_through.0 < 1.0 || self.see_through.1 < 1.0);
        if !self.needs_glass {
            return Ok(());
        }
        if self.glass.is_none() {
            self.glass = new_glass();
        }
        if let Some(glass) = &self.glass {
            glass.set_radius(self.clip_radius)?;
        }
        self.place_glass(device, area, self.start_pose)
    }

    /// The real desktop shows nothing of a window that is hidden below another one. Here its
    /// shadow would add to that of the upper one, and its border would shine through. Both
    /// would be gone when the overlay goes away. So they fade in while the window comes out
    /// and fade out while it is covered.
    pub fn show_frame_around(
        &mut self,
        device: &IDCompositionDesktopDevice,
        now_ns: u64,
    ) -> Result<()> {
        let (from, to) = self.framed;
        let before = self
            .interrupted
            .map(|motion| from + (to - from) * motion.progress_at(now_ns) as f32);
        let start = if self.arrives() { 0.0 } else { 1.0 };
        // It leaves, but does not fade: another tile lies over it by then.
        let covered = self.shape == TileTransitionShape::PopOut && self.end_pose.alpha == 255;
        self.framed = (before.unwrap_or(start), if covered { 0.0 } else { 1.0 });
        self.frame
            .fade(device, (self.framed.0, self.framed.0), None)
    }

    /// The wallpaper that its glass shows is gone. The next motion that needs one makes it.
    pub fn drop_glass(&mut self, tiles: &IDCompositionVisual2) {
        if let Some(glass) = self.glass.take() {
            // It is only there while the tile passes others.
            let _ = unsafe { tiles.RemoveVisual(&glass.root) };
        }
    }

    /// The glass right below this tile, if it needs one now.
    pub fn glass_below(&self) -> Option<&Glass> {
        self.glass.as_ref().filter(|_| self.needs_glass)
    }

    fn glass_edges(&self, area: Rect, rect: Rect) -> [f32; 4] {
        let inset = self.clip_inset;
        [
            (rect.left() - area.x) as f32 + inset,
            (rect.top() - area.y) as f32 + inset,
            (rect.right() - area.x) as f32 - inset,
            (rect.bottom() - area.y) as f32 - inset,
        ]
    }

    fn place_glass(
        &self,
        device: &IDCompositionDesktopDevice,
        area: Rect,
        pose: Pose,
    ) -> Result<()> {
        let Some(glass) = self.glass_below() else {
            return Ok(());
        };
        let progress = if pose.rect == self.start_pose.rect {
            0.0
        } else {
            1.0
        };
        let strength = self.backing(pose, pose).at(progress);
        glass.place(device, self.glass_edges(area, pose.rect), strength)
    }

    fn backing(&self, from: Pose, to: Pose) -> Backing<'_> {
        let alpha = |pose: Pose| f32::from(pose.alpha) / 255.0;
        let (fade, window) = ((alpha(from), alpha(to)), self.see_through);
        Backing {
            veil: &self.veil,
            hides: self.hides_below,
            fade,
            opacity: (fade.0 * window.0, fade.1 * window.1),
        }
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

    /// Whether the last tile shows the window itself, which this motion resizes. It must be
    /// off the screen by then.
    pub fn replaces_live_window(&self) -> bool {
        let (from, to) = (self.source_frame, self.end_pose.rect);
        self.detached_live.is_some()
            && self.authoritative != AuthoritativeContent::LiveWindow
            && (from.width, from.height) != (to.width, to.height)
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
            self.frame
                .fade(device, self.framed, Some((timing, begin_qpc)))?;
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

        if let Some(glass) = self.glass_below() {
            let edges = |pose: Pose| self.glass_edges(area, pose.rect);
            let backing = self.backing(from, to);
            glass.animate(device, (edges(from), edges(to)), backing, timing, begin_qpc)?;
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
        if self.is_bare() {
            return 0;
        }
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

    /// Keeps what the app has painted for a size that the tile only passes on its way. It
    /// is newer than the picture on screen, unless that has the layout of the end already.
    pub fn offer_passing_size(&mut self, picture: Rc<Picture>, size: (i32, i32)) {
        if self.authoritative == AuthoritativeContent::SourceSnapshot {
            self.passing = Some((picture, size));
        }
    }

    /// Shows that picture, once a shrinking tile is small enough for it. It lasts for a few
    /// frames only. With a dissolve from each to the next, the text would be blurred for as
    /// long as the key is down. So it takes over at once, like in a window that somebody
    /// resizes with the mouse. Returns its size.
    pub fn show_passing_size(
        &mut self,
        device: &IDCompositionDesktopDevice,
        now_ns: u64,
    ) -> Option<(i32, i32)> {
        let &(_, (width, height)) = self.passing.as_ref()?;
        if self.authoritative != AuthoritativeContent::SourceSnapshot
            || self.applied_source_scale() != (1.0, 1.0)
        {
            self.passing = None;
            return None;
        }
        let end = self.end_pose.rect;
        let now = self.motion.map(|m| m.rect_at(now_ns));
        let (tile_w, tile_h) = self.content_span(now.unwrap_or(self.current_pose.rect));
        let fits = |tile: f32, own: i32, end: i32| end >= own || tile <= own as f32 + 2.0;
        if !fits(tile_w, width, end.width) || !fits(tile_h, height, end.height) {
            return None;
        }
        let (picture, size) = self.passing.take()?;
        self.replace_source(device, picture, size, now_ns).ok()?;
        Some(size)
    }

    fn replace_source(
        &mut self,
        device: &IDCompositionDesktopDevice,
        picture: Rc<Picture>,
        size: (i32, i32),
        now_ns: u64,
    ) -> Result<()> {
        let (start, end) = (self.start_pose.rect, self.end_pose.rect);
        let reach = (start.width.max(end.width), start.height.max(end.height));
        let margins = self.pass_over(&picture, size, now_ns);
        let image = Fitted::from_picture(device, &picture, size, margins, reach)?;
        self.follow_motion(device, &image, (1.0, 1.0))?;
        unsafe {
            self.source_layer.RemoveAllVisuals()?;
            self.source_layer.AddVisual(&image.root, false, None)?;
        }
        self.detach_source();
        self.source_backing = Some(StillSource::GpuSurface(picture));
        self.source_backing_dpi = self.target_dpi;
        self.source_content_size = size;
        self.source_image = Some(image);
        Ok(())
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
    /// to wait for a neighbor keeps following its app this way, and so does a new window
    /// that takes long to paint.
    pub fn follow_window(
        &mut self,
        device: &IDCompositionDesktopDevice,
        live: LiveThumbVisual,
        origin: Instant,
        now_ns: u64,
    ) -> Result<()> {
        // The app may have changed since its last picture.
        let begin = win_sched::begin_qpc_at(device, origin, now_ns)?;
        let fade_ns = self.blend_ns(now_ns);
        let fade_in = win_sched::opacity_ease(device, begin, fade_ns, (0.0, 1.0))?;
        unsafe {
            self.follow_slot.RemoveAllVisuals()?;
            self.follow_slot.SetEffect(&fade_in)?;
            self.follow_slot.AddVisual(&live.visual, false, None)?;
        }
        if self.is_bare() {
            self.authoritative = AuthoritativeContent::LiveWindow;
            self.blend_until_ns = Some(now_ns.saturating_add(fade_ns));
        }
        self.live = Some(live);
        self.follows_window = true;
        Ok(())
    }

    /// Returns to the last picture. The window turned out to be incomplete.
    pub fn unfollow_window(&mut self) -> bool {
        let has_picture = self.source_image.is_some() || self.validated_image.is_some();
        if !has_picture || !std::mem::take(&mut self.follows_window) {
            return false;
        }
        let _ = unsafe { self.follow_slot.RemoveAllVisuals() };
        // DWM forgets a thumbnail at once, ahead of the commit that removes it.
        self.detached_live = self.live.take();
        true
    }

    /// How long something new takes to dissolve in.
    fn blend_ns(&self, now_ns: u64) -> u64 {
        if self.is_bare() {
            FIRST_LOOK_NS
        } else if self.motion.is_some() && self.rests(now_ns) {
            RESTING_BLEND_NS
        } else {
            CONTENT_BLEND_NS
        }
    }

    /// Shows a picture of the app at its new size. It dissolves in over the image
    /// already on screen, which stays opaque below, so nothing shines through, and
    /// joins the running edge animation.
    pub fn present_validated_gpu_surface(
        &mut self,
        device: &IDCompositionDesktopDevice,
        surface: Rc<Picture>,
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
        let (margins, old_margins) = self.hand_over(&surface, size, now_ns);
        let image = Fitted::from_picture(device, &surface, size, margins, reach)?;
        self.follow_motion(device, &image, (1.0, 1.0))?;
        let old_image = match old_margins {
            Some(margins) => self.cut_again(device, margins, reach)?,
            None => None,
        };

        let bare = self.is_bare();
        let covered = bare || self.source_image.is_some() || self.validated_image.is_some();
        let blend_ns = self.blend_ns(now_ns);
        unsafe {
            self.validated_layer.RemoveAllVisuals()?;
            if let Some(previous) = self.validated_image.take() {
                let previous = old_image.unwrap_or(previous);
                self.source_layer.RemoveAllVisuals()?;
                self.source_layer.SetEffect(None)?;
                self.source_scale.SetScaleX2(1.0)?;
                self.source_scale.SetScaleY2(1.0)?;
                self.source_layer.AddVisual(&previous.root, false, None)?;
                self.source_image = Some(previous);
                self.fading_surface = self.validated_surface.take();
            } else if let Some(previous) = old_image {
                self.source_layer.RemoveAllVisuals()?;
                self.source_layer.AddVisual(&previous.root, false, None)?;
                self.source_image = Some(previous);
            }
            if covered {
                let begin = win_sched::begin_qpc_at(device, origin, now_ns)?;
                let fade_in = win_sched::opacity_ease(device, begin, blend_ns, (0.0, 1.0))?;
                let gone = win_sched::opacity_step(device, begin, blend_ns, 1.0, 0.0)?;
                self.validated_layer.SetEffect(&fade_in)?;
                self.source_layer.SetEffect(&gone)?;
                self.blend_until_ns = Some(now_ns.saturating_add(blend_ns));
            } else {
                self.validated_layer.SetEffect(None)?;
            }
            self.validated_layer.AddVisual(&image.root, false, None)?;
            self.live_slot.RemoveAllVisuals()?;
            self.live_slot.SetEffect(None)?;
        }
        // A new window that shows itself already goes on with that above its first picture. It
        // is always up to date, and the picture is there if it turns out to be incomplete.
        self.unfollow_window();
        self.passing = None;
        self.frame.set_shares(true)?;
        self.validated_image = Some(image);
        self.validated_surface = Some(surface);
        self.has_validated_gpu_surface = true;
        self.authoritative = AuthoritativeContent::ValidatedDestination;
        self.source_covers_end = true;
        self.source_content_size = size;
        self.detach_source();
        if bare {
            // Its color stays below until the picture covers it.
            return Ok(());
        }
        self.configure_backdrop_layer(false, false, false, 0, 0, 0, 0)
    }

    /// Like [`Self::present_validated_gpu_surface`], but a cached picture never
    /// authorizes the native handoff.
    pub fn present_cached_destination(
        &mut self,
        device: &IDCompositionDesktopDevice,
        surface: Rc<Picture>,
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

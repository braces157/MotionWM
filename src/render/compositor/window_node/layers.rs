//! Layer bindings, static poses, compositor animations and atomic layout cuts.

use super::*;
use std::time::Instant;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DwmGetWindowAttribute};

const GROW_EDGE_CLIP_INSET_PX: i32 = 3;

impl WindowNode {
    /// Returns the uniform source content scale applied to Layer 2 (`(1.0, 1.0)` on all
    /// same-DPI resizes; uniform `target_dpi / source_backing_dpi` on mixed-DPI transfers).
    pub fn applied_source_scale(&self) -> (f32, f32) {
        if self.source_backing.is_none() || self.source_covers_end {
            return (1.0, 1.0);
        }
        compute_source_content_scale(self.source_backing_dpi, self.target_dpi)
    }

    /// Effective physical pixel span occupied by Layer 2 (`source_layer`) in target-stage
    /// coordinates after uniform DPI compensation (never stretched non-uniformly).
    pub(crate) fn effective_source_span(&self) -> (i32, i32) {
        let (sx, sy) = self.applied_source_scale();
        let sw = if self.source_content_size.0 > 0 {
            self.source_content_size.0
        } else {
            self.source_frame.width
        };
        let sh = if self.source_content_size.1 > 0 {
            self.source_content_size.1
        } else {
            self.source_frame.height
        };
        (
            ((sw.max(0) as f32) * sx).round() as i32,
            ((sh.max(0) as f32) * sy).round() as i32,
        )
    }

    /// Keep the displayed source across a divider repeat or interrupted reflow.
    pub fn retarget_source_poses(
        &mut self,
        gpu: &D3d11Context,
        device: &IDCompositionDesktopDevice,
        border_bgra: [u8; 4],
        area: Rect,
        start_pose: Pose,
        end_pose: Pose,
    ) -> Result<()> {
        unsafe {
            self.source_layer.SetEffect(None)?;
            self.validated_visual.SetContent(None)?;
            self.validated_visual.SetEffect(None)?;
        }
        self.validated_surface = None;
        self.staged_shrink = None;
        self.reshape_cut_ns = None;
        self.last_composed_ns = None;
        self.has_validated_gpu_surface = false;
        self.authoritative = if self.source_covers_end {
            AuthoritativeContent::CachedDestination
        } else {
            AuthoritativeContent::SourceSnapshot
        };
        self.validated_ready_at_ns = None;
        self.validated_reason = None;
        self.needs_snapshot_sync = false;
        self.set_border_color(gpu, border_bgra)?;

        let max_w = self
            .source_frame
            .width
            .max(start_pose.rect.width)
            .max(end_pose.rect.width)
            .max(1);
        let max_h = self
            .source_frame
            .height
            .max(start_pose.rect.height)
            .max(end_pose.rect.height)
            .max(1);
        let (eff_w, eff_h) = self.effective_source_span();
        let grow_x = !self.source_covers_end && max_w > eff_w + 2;
        let grow_y = !self.source_covers_end && max_h > eff_h + 2;
        let src_w = if self.source_content_size.0 > 0 {
            self.source_content_size.0
        } else {
            self.source_frame.width
        };
        let src_h = if self.source_content_size.1 > 0 {
            self.source_content_size.1
        } else {
            self.source_frame.height
        };
        let edge_inset =
            (((4 * self.source_backing_dpi.max(96) + 48) / 96) as i32).max(GROW_EDGE_CLIP_INSET_PX);
        if (grow_x || grow_y) && src_w > edge_inset * 2 && src_h > edge_inset * 2 {
            let cr = if grow_x { src_w - edge_inset } else { src_w };
            let cb = if grow_y { src_h - edge_inset } else { src_h };
            unsafe {
                self.source_clip.SetLeft2(0.0)?;
                self.source_clip.SetTop2(0.0)?;
                self.source_clip.SetRight2(cr as f32)?;
                self.source_clip.SetBottom2(cb as f32)?;
                self.source_layer.SetClip(&self.source_clip)?;
            }
        }
        self.set_border_visible(true)?;
        self.start_pose = start_pose;
        self.current_pose = start_pose;
        self.end_pose = end_pose;
        self.apply_static_pose(device, area, start_pose)?;
        self.configure_backdrop_layer(true, grow_x, grow_y, eff_w, eff_h, max_w, max_h)?;
        Ok(())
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
            if matches!(self.shape, TileTransitionShape::Reshape { .. })
                && self.was_uncloaked
                && self.source_dpi == self.target_dpi
                && self.current_edge_bands.is_some()
            {
                self.backdrop_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                self.backdrop_visual.SetContent(&self.reflow_surface)?;
                self.backdrop_scale
                    .SetScaleX2(max_w as f32 / REFLOW_DIM as f32)?;
                self.backdrop_scale
                    .SetScaleY2(max_h as f32 / REFLOW_DIM as f32)?;
            } else if grow_x && !grow_y && self.current_edge_bands.is_some() {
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
        border_bgra: [u8; 4],
        show_border_overlay: bool,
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
            (None, _) if live_visual.is_some() && !self.shape.exposes_new_pixels() => {
                AuthoritativeContent::LiveWindow
            }
            (None, _) => AuthoritativeContent::None,
        };
        let plan = AuthoritativeLayerPlan::initial(self.shape, content, source_covers_end);

        // Reset layer bindings cleanly before attaching the new generation's textures.
        // DWM unregisters immediately, before DComp presents the replacement.
        // Keep the last visible live cut registered through a rapid reversal.
        if self.authoritative == AuthoritativeContent::LiveWindow {
            self.detached_live = self.live.take();
        }
        unsafe {
            self.source_layer.SetEffect(None)?;
            self.source_layer.RemoveAllVisuals()?;
            self.source_layer.SetClip(None)?;
            self.source_gpu_visual.SetContent(None)?;
            self.live_slot.RemoveAllVisuals()?;
            self.live_slot.SetEffect(None)?;
            self.validated_visual.SetContent(None)?;
            self.validated_visual.SetEffect(None)?;
            self.group.SetEffect(None)?;
        }
        self.group_fade = None;
        self.live_fade = None;
        self.validated_surface = None;
        self.staged_shrink = None;
        self.reshape_cut_ns = None;
        self.last_composed_ns = None;
        self.has_validated_gpu_surface = false;
        self.authoritative = AuthoritativeContent::None;
        self.validated_ready_at_ns = None;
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
        self.set_border_color(gpu, border_bgra)?;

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

        let mut expose_right = false;
        let mut expose_bottom = false;
        let mut eff_w = source_frame.width;
        let mut eff_h = source_frame.height;

        self.detach_source();
        if let Some(src) = source_backing {
            match &src {
                StillSource::GpuSurface(surf) => unsafe {
                    self.source_gpu_visual.SetContent(surf.as_ref())?;
                    self.source_layer
                        .AddVisual(&self.source_gpu_visual, false, None)?;
                },
                StillSource::DwmFrozen { visual, .. } => unsafe {
                    self.source_layer.AddVisual(visual, false, None)?;
                },
            }
            self.source_backing = Some(src);
            (eff_w, eff_h) = self.effective_source_span();
            // Check exposed gutters against actual displayed span (including temporary
            // shrinking-axis gutters when CachedDestination is used during Reshape!).
            expose_right = max_w > eff_w + 2;
            expose_bottom = max_h > eff_h + 2;
            let clip_right = expose_right;
            let clip_bottom = expose_bottom;
            let src_w = if source_content_size.0 > 0 {
                source_content_size.0
            } else {
                source_frame.width
            };
            let src_h = if source_content_size.1 > 0 {
                source_content_size.1
            } else {
                source_frame.height
            };
            // On cold growing edges, clip the full DPI-scaled outer DWM border (4–7 px).
            // On warm `CachedDestination` shrinking-axis edges (Columns <-> Rows), clip 2 px
            // to hide the 1px DWM edge line mid-flight while staying covered by Layer 5's
            // border overlay once landed.
            let edge_inset = if source_covers_end {
                2
            } else {
                (((4 * source_backing_dpi.max(96) + 48) / 96) as i32).max(GROW_EDGE_CLIP_INSET_PX)
            };
            if (clip_right || clip_bottom) && src_w > edge_inset * 2 && src_h > edge_inset * 2 {
                let cr = if clip_right {
                    src_w - edge_inset
                } else {
                    src_w
                };
                let cb = if clip_bottom {
                    src_h - edge_inset
                } else {
                    src_h
                };
                unsafe {
                    self.source_clip.SetLeft2(0.0)?;
                    self.source_clip.SetTop2(0.0)?;
                    self.source_clip.SetRight2(cr as f32)?;
                    self.source_clip.SetBottom2(cb as f32)?;
                    self.source_layer.SetClip(&self.source_clip)?;
                }
            }
        }

        if plan.attach_live_layer()
            && let Some(live) = &live_visual
        {
            unsafe {
                self.live_slot.AddVisual(&live.visual, false, None)?;
            }
        }
        self.authoritative = plan.content;
        self.live = live_visual;

        // Layer 5: Animated native-thickness focused/unfocused border overlay
        let border_px = query_visible_border_thickness(self.hwnd);
        self.border.set_static_geometry(
            start_pose.rect.width,
            start_pose.rect.height,
            border_px,
        )?;
        self.set_border_visible(show_border_overlay)?;

        // Position static first frame immediately (before SetWindowPos runs!)
        self.start_pose = start_pose;
        self.current_pose = start_pose;
        self.end_pose = end_pose;
        self.source_frame = source_frame;
        self.apply_static_pose(device, area, start_pose)?;

        // Only show Layer 0 backdrop / uniform-band continuation on transitions that can
        // expose growing/reshaping gutters; hide on ConstantSize / PopIn / MonitorLeave.
        self.configure_backdrop_layer(
            plan.show_backdrop_bands,
            expose_right,
            expose_bottom,
            eff_w,
            eff_h,
            max_w,
            max_h,
        )?;
        Ok(())
    }

    /// Positions the node statically at `pose` (used for initial frame and static fallback).
    pub fn apply_static_pose(
        &mut self,
        device: &IDCompositionDesktopDevice,
        area: Rect,
        pose: Pose,
    ) -> Result<()> {
        self.current_pose = pose;
        let rect = pose.rect;
        let popin = matches!(self.shape, TileTransitionShape::PopIn);
        let popout = matches!(self.shape, TileTransitionShape::PopOut);
        unsafe {
            self.group.SetOffsetX2((rect.x - area.x) as f32)?;
            self.group.SetOffsetY2((rect.y - area.y) as f32)?;
            if popin {
                self.clip
                    .SetRight2(rect.width.max(self.end_pose.rect.width).max(1) as f32)?;
                self.clip
                    .SetBottom2(rect.height.max(self.end_pose.rect.height).max(1) as f32)?;
                let sx = rect.width.max(1) as f32 / self.end_pose.rect.width.max(1) as f32;
                let sy = rect.height.max(1) as f32 / self.end_pose.rect.height.max(1) as f32;
                self.popin_scale.SetScaleX2(sx)?;
                self.popin_scale.SetScaleY2(sy)?;
            } else if popout {
                let (sw, sh) = self.popout_source_size();
                self.clip.SetRight2(sw as f32)?;
                self.clip.SetBottom2(sh as f32)?;
                let (sx, sy) = popout_scale_factors(rect, (sw, sh));
                self.popin_scale.SetScaleX2(sx)?;
                self.popin_scale.SetScaleY2(sy)?;
            } else {
                self.clip.SetRight2(rect.width.max(1) as f32)?;
                self.clip.SetBottom2(rect.height.max(1) as f32)?;
                self.popin_scale.SetScaleX2(1.0)?;
                self.popin_scale.SetScaleY2(1.0)?;
            }
            if pose.alpha == 255 {
                self.group.SetEffect(None)?;
                self.group_fade = None;
            } else {
                let fx = device.CreateEffectGroup()?;
                fx.SetOpacity2(f32::from(pose.alpha) / 255.0)?;
                self.group.SetEffect(&fx)?;
                self.group_fade = Some(fx);
            }
        }
        let (ssx, ssy) = self.applied_source_scale();
        unsafe {
            self.source_scale.SetScaleX2(ssx)?;
            self.source_scale.SetScaleY2(ssy)?;
        }
        if self.border.visible {
            self.border
                .set_static_geometry(rect.width, rect.height, self.border.thickness)?;
        }
        Ok(())
    }

    fn popout_source_size(&self) -> (i32, i32) {
        let sw = if self.source_content_size.0 > 0 {
            self.source_content_size.0
        } else {
            self.source_frame.width
        }
        .max(1);
        let sh = if self.source_content_size.1 > 0 {
            self.source_content_size.1
        } else {
            self.source_frame.height
        }
        .max(1);
        (sw, sh)
    }

    /// Commits GPU-clock DirectComposition animations for position, clip, pop-in scale,
    /// opacity, shrink reveal ramp, and animated borders on one unified timing curve.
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

            if popin {
                self.clip
                    .SetRight2(from.rect.width.max(to.rect.width).max(1) as f32)?;
                self.clip
                    .SetBottom2(from.rect.height.max(to.rect.height).max(1) as f32)?;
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
                let (sw, sh) = self.popout_source_size();
                self.clip
                    .SetRight2(from.rect.width.max(to.rect.width).max(sw) as f32)?;
                self.clip
                    .SetBottom2(from.rect.height.max(to.rect.height).max(sh) as f32)?;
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
                if from.rect.width != to.rect.width {
                    let aw = win_sched::create_curve_animation(
                        device,
                        timing,
                        begin_qpc,
                        from.rect.width.max(1) as f32,
                        to.rect.width.max(1) as f32,
                    )?;
                    self.clip.SetRight(&aw)?;
                } else {
                    self.clip.SetRight2(to.rect.width.max(1) as f32)?;
                }
                if from.rect.height != to.rect.height {
                    let ah = win_sched::create_curve_animation(
                        device,
                        timing,
                        begin_qpc,
                        from.rect.height.max(1) as f32,
                        to.rect.height.max(1) as f32,
                    )?;
                    self.clip.SetBottom(&ah)?;
                } else {
                    self.clip.SetBottom2(to.rect.height.max(1) as f32)?;
                }
            }

            // Keep Layer 2 at strict 1:1 native scale on same-DPI resizes (or uniform
            // DPI compensation ONLY when `source_backing_dpi != target_dpi`) — NEVER
            // stretch application text, icons, or sidebars across growing axes!
            let (ssx, ssy) = self.applied_source_scale();
            self.source_scale.SetScaleX2(ssx)?;
            self.source_scale.SetScaleY2(ssy)?;

            let a0 = f32::from(from.alpha) / 255.0;
            let a1 = f32::from(to.alpha) / 255.0;
            if (a0 - a1).abs() > 1e-4 {
                let fx = device.CreateEffectGroup()?;
                let aa = win_sched::create_curve_animation(device, timing, begin_qpc, a0, a1)?;
                fx.SetOpacity(&aa)?;
                self.group.SetEffect(&fx)?;
                self.group_fade = Some(fx);
            } else if to.alpha == 255 {
                self.group.SetEffect(None)?;
                self.group_fade = None;
            } else {
                let fx = device.CreateEffectGroup()?;
                fx.SetOpacity2(a1)?;
                self.group.SetEffect(&fx)?;
                self.group_fade = Some(fx);
            }

            // For Shrink, keep full original source visible until 86% of duration,
            // then crossfade smoothly into the live resized window across the final 14%
            // using a fresh IDCompositionEffectGroup — EXCEPT on large (>300 px)
            // Chromium/Electron shrinks (e.g. split restore 2729 -> 1354), which reflow
            // panels asynchronously (~350 ms) and instead wait for validated Layer 4!
            let large_chromium_shrink = self.engine_hint == ClientEngineHint::ChromiumElectron
                && (self.source_frame.width.saturating_sub(to.rect.width) > 300
                    || self.source_frame.height.saturating_sub(to.rect.height) > 300);
            if matches!(self.shape, TileTransitionShape::Shrink)
                && !large_chromium_shrink
                && let Some(ref lv) = self.live
            {
                let fx = device.CreateEffectGroup()?;
                win_sched::apply_shrink_reveal_ramp(device, &fx, begin_qpc, timing.duration_ns)?;
                self.live_slot.RemoveAllVisuals()?;
                self.live_slot.AddVisual(&lv.visual, false, None)?;
                self.live_slot.SetEffect(&fx)?;
                self.live_fade = Some(fx);
            }
        }

        if self.border.visible {
            self.border
                .animate_edges(device, from.rect, to.rect, timing, begin_qpc)?;
        }

        Ok(())
    }

    pub(crate) fn before_reshape_cut(&self, now_ns: u64) -> bool {
        self.reshape_cut_ns
            .is_some_and(|cut| self.last_composed_ns.unwrap_or(now_ns) < cut)
    }

    pub(crate) fn schedule_reshape(
        &mut self,
        device: &IDCompositionDesktopDevice,
        surface: Rc<IDCompositionSurface>,
        size: (i32, i32),
        timing: SlideTiming,
        begin_qpc: i64,
    ) -> Result<()> {
        if size.0 < self.end_pose.rect.width || size.1 < self.end_pose.rect.height {
            return Err(E_FAIL.into());
        }
        self.preserve_source_edges()?;
        let delay = timing.reshape_cut_delay_ns();
        self.schedule_shrink_cut(device, begin_qpc, delay, Some(surface))?;
        // Keep the dimensions of the visible source intact until the scheduled cut.
        self.reshape_cut_ns = Some(timing.start_ns.saturating_add(delay));
        self.last_composed_ns = None;
        self.authoritative = AuthoritativeContent::ValidatedDestination;
        self.has_validated_gpu_surface = true;
        Ok(())
    }

    /// Bind both images before motion starts. The two step functions share the
    /// clip clock, so only one layout is visible even when the UI thread stalls.
    pub fn schedule_shrink_cut(
        &mut self,
        device: &IDCompositionDesktopDevice,
        begin_qpc: i64,
        duration_ns: u64,
        surface: Option<Rc<IDCompositionSurface>>,
    ) -> Result<()> {
        let step = |from, to| -> Result<IDCompositionEffectGroup> {
            unsafe {
                let anim = device.CreateAnimation()?;
                anim.SetAbsoluteBeginTime(begin_qpc)?;
                anim.AddCubic(0.0, from, 0.0, 0.0, 0.0)?;
                anim.End(duration_ns as f64 / 1e9, to)?;
                let fx = device.CreateEffectGroup()?;
                fx.SetOpacity(&anim)?;
                Ok(fx)
            }
        };
        let outgoing = step(1.0, 0.0)?;
        let incoming = step(0.0, 1.0)?;
        unsafe {
            if let Some(surface) = surface {
                self.validated_visual.SetEffect(&incoming)?;
                self.validated_visual.SetContent(surface.as_ref())?;
                if let Err(err) = self.source_layer.SetEffect(&outgoing) {
                    let _ = self.validated_visual.SetContent(None);
                    return Err(err);
                }
                self.validated_surface = Some(surface);
                self.authoritative = AuthoritativeContent::CachedDestination;
            } else {
                // A live DWM view follows the app's reflow without a readback
                // round trip. Only use it on a same-DPI, fully covered shrink.
                let live = self.live.as_ref().ok_or(E_FAIL)?;
                self.live_slot.SetEffect(&incoming)?;
                self.live_slot.AddVisual(&live.visual, false, None)?;
                if let Err(err) = self.source_layer.SetEffect(&outgoing) {
                    let _ = self.live_slot.RemoveAllVisuals();
                    return Err(err);
                }
                self.authoritative = AuthoritativeContent::LiveWindow;
            }
        }
        Ok(())
    }

    /// Atomically replaces the node's authoritative content with a freshly captured,
    /// GPU-validated (or provisional) destination-resolution texture in a single
    /// DirectComposition commit.
    ///
    /// Clears `source_layer` and `live_slot` in the exact same commit so an incompatible
    /// narrow/old layout can NEVER coexist with or ghost behind the new destination layout.
    pub fn present_validated_gpu_surface(
        &mut self,
        surface: Rc<IDCompositionSurface>,
        dest_size: (i32, i32),
    ) -> Result<()> {
        // A fresher capture may replace the destination, but must preserve
        // the scheduled image switch and the independent geometry clock.
        if self.has_validated_gpu_surface
            && self.has_source_backing()
            && matches!(self.shape, TileTransitionShape::Reshape { .. })
        {
            if dest_size.0 < self.end_pose.rect.width || dest_size.1 < self.end_pose.rect.height {
                return Err(E_FAIL.into());
            }
            unsafe {
                self.validated_visual.SetContent(surface.as_ref())?;
            }
            self.validated_surface = Some(surface);
            return Ok(());
        }
        unsafe {
            // Attach the complete destination texture opaque (0 ms atomic cut — avoids
            // double-button crossfade ghosting between incompatible layouts) and detach
            // prior layout visuals in the exact same commit!
            self.validated_visual.SetContent(surface.as_ref())?;
            self.validated_visual.SetEffect(None)?;
            self.source_layer.RemoveAllVisuals()?;
            self.source_layer.SetClip(None)?;
            self.source_gpu_visual.SetContent(None)?;
            self.live_slot.RemoveAllVisuals()?;
            self.live_slot.SetEffect(None)?;
        }
        self.has_validated_gpu_surface = true;
        self.authoritative = AuthoritativeContent::ValidatedDestination;
        self.source_covers_end = true;
        self.validated_surface = Some(surface);
        self.detach_source();
        self.live_fade = None;
        if dest_size.0 > 0 && dest_size.1 > 0 {
            self.source_content_size = dest_size;
        }
        // Keep Layer 0 backdrop band aligned with any still-shrinking Reshape axis until
        // the shrinking axis reaches `end_pose`.
        let max_w = self
            .source_frame
            .width
            .max(self.start_pose.rect.width)
            .max(self.end_pose.rect.width)
            .max(1);
        let max_h = self
            .source_frame
            .height
            .max(self.start_pose.rect.height)
            .max(self.end_pose.rect.height)
            .max(1);
        let dw = if dest_size.0 > 0 {
            dest_size.0
        } else {
            self.end_pose.rect.width
        };
        let dh = if dest_size.1 > 0 {
            dest_size.1
        } else {
            self.end_pose.rect.height
        };
        let _ = self.configure_backdrop_layer(
            true,
            max_w > dw + 2,
            max_h > dh + 2,
            dw,
            dh,
            max_w,
            max_h,
        );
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
        win_sched::apply_linear_opacity_ramp(device, origin, &fx, start_ns, fade_ns, 1.0, 0.0)?;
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

fn query_visible_border_thickness(hwnd: isize) -> i32 {
    if hwnd == 0 {
        return 1;
    }
    let mut thickness = 0i32;
    if unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
            (&mut thickness as *mut i32).cast(),
            size_of::<i32>() as u32,
        )
    }
    .is_ok()
        && thickness > 0
    {
        thickness.clamp(1, 3)
    } else {
        1
    }
}

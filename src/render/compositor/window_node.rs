//! Persistent per-window DirectComposition visual node.
//!
//! Each `WindowNode` owns reusable COM visuals, transforms, clips, opacity
//! effects, GPU-sampled interior backdrop and safe uniform-band continuation
//! layers, cached destination backing, immutable displayed GPU snapshot
//! references, validated WGC GPU surface layer, and native-thickness animated
//! border overlays matching `focused_border_hex` / `unfocused_border_hex`.
//!
//! ## Native-Scale Content Principle
//! Same-DPI window resizing NEVER stretches source UI textures non-uniformly:
//! `compute_source_content_scale` returns `(1.0, 1.0)` on same-DPI transitions
//! and strictly uniform `(dpi_ratio, dpi_ratio)` ONLY when `source_backing_dpi`
//! differs from `target_dpi` (preventing double DPI scaling and aspect distortion).

/// Computes the exact source-texture scale `(sx, sy)` to apply to Layer 2 (`source_layer`).
///
/// - Same-DPI transitions (or unknown DPI): strictly `(1.0, 1.0)` — window geometry
///   animates independently from application content so text, icons, and sidebars
///   never stretch horizontally or vertically.
/// - Mixed-DPI transitions where `source_backing_dpi != target_dpi`: strictly uniform
///   `(dpi_ratio, dpi_ratio)` clamped to `[0.5, 2.0]` (1.000 aspect ratio) so UI
///   features match the destination display's physical DPI without double-scaling.
#[inline]
pub fn compute_source_content_scale(source_backing_dpi: u32, target_dpi: u32) -> (f32, f32) {
    if source_backing_dpi != 0 && target_dpi != 0 && source_backing_dpi != target_dpi {
        let ratio = (target_dpi as f32 / source_backing_dpi as f32).clamp(0.5, 2.0);
        (ratio, ratio)
    } else {
        (1.0, 1.0)
    }
}

#[cfg(windows)]
mod win_node {
    use std::rc::Rc;
    use std::time::Instant;

    use super::compute_source_content_scale;
    use windows::Win32::Foundation::{E_FAIL, HWND, POINT};
    use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, ID3D11Texture2D};
    use windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionDesktopDevice,
        IDCompositionEffectGroup, IDCompositionRectangleClip, IDCompositionScaleTransform,
        IDCompositionSurface, IDCompositionVisual2,
    };
    use windows::Win32::Graphics::Dwm::{
        DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DwmGetWindowAttribute, DwmUnregisterThumbnail,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };
    use windows::core::Result;

    use crate::layout::{Rect, WindowId};
    use crate::render::compositor::handoff::{HandoffPlan, TileTransitionShape};
    use crate::render::compositor::scheduler::{LocalTransferPath, win_sched};
    use crate::render::compositor::state::{HandoffReason, WindowStateMachine};
    use crate::render::compositor::validation::{
        ClientEngineHint, GRID_DIM, SafeEdgeBands, TransitionCategory,
    };
    use crate::render::d3d11::D3d11Context;
    use crate::timeline::{Pose, SlideTiming};

    /// Default neutral dark backdrop when no interior color has been sampled yet.
    pub const DEFAULT_BACKDROP_BGRA: [u8; 4] = [24, 22, 28, 255];
    const GROW_EDGE_CLIP_INSET_PX: i32 = 3;

    /// Owned DWM shared thumbnail handle unregistered cleanly on Drop.
    pub struct SharedThumbHandle(pub isize);

    impl Drop for SharedThumbHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                let _ = unsafe { DwmUnregisterThumbnail(self.0) };
            }
        }
    }

    /// Backing storage for a frozen or cached still layer.
    #[allow(dead_code)]
    pub enum StillSource {
        /// Immutable-while-displayed DirectComposition GPU surface from `GpuTexturePool`.
        GpuSurface(Rc<IDCompositionSurface>),
        /// Cold-start DWM frozen thumbnail fallback when no GPU snapshot exists yet.
        DwmFrozen {
            visual: IDCompositionVisual2,
            _thumb: SharedThumbHandle,
        },
    }

    /// Live DWM shared thumbnail visual bound inside a node.
    pub struct LiveThumbVisual {
        pub hwnd: isize,
        pub visual: IDCompositionVisual2,
        pub _thumb: SharedThumbHandle,
        pub origin: (i32, i32),
    }

    /// Reusable 4-edge GPU-colored border frame tracking animated tile edges with
    /// native DWM thickness and matching rounded outer clipping.
    struct BorderFrameVisuals {
        container: IDCompositionVisual2,
        surface: IDCompositionSurface,
        current_bgra: [u8; 4],
        thickness: i32,
        top: IDCompositionVisual2,
        top_scale: IDCompositionScaleTransform,
        bottom: IDCompositionVisual2,
        bottom_scale: IDCompositionScaleTransform,
        left: IDCompositionVisual2,
        left_scale: IDCompositionScaleTransform,
        right: IDCompositionVisual2,
        right_scale: IDCompositionScaleTransform,
        visible: bool,
    }

    impl BorderFrameVisuals {
        fn new(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            initial_bgra: [u8; 4],
        ) -> Result<Self> {
            let surface = unsafe {
                device.CreateSurface(
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            fill_1x1_surface(gpu, &surface, initial_bgra)?;
            let container = unsafe { device.CreateVisual()? };

            let mk_edge = || -> Result<(IDCompositionVisual2, IDCompositionScaleTransform)> {
                let v = unsafe { device.CreateVisual()? };
                let s = unsafe { device.CreateScaleTransform()? };
                unsafe {
                    v.SetContent(&surface)?;
                    v.SetTransform(&s)?;
                    v.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    )?;
                    container.AddVisual(&v, false, None)?;
                }
                Ok((v, s))
            };

            let (top, top_scale) = mk_edge()?;
            let (bottom, bottom_scale) = mk_edge()?;
            let (left, left_scale) = mk_edge()?;
            let (right, right_scale) = mk_edge()?;

            Ok(Self {
                container,
                surface,
                current_bgra: initial_bgra,
                thickness: 1,
                top,
                top_scale,
                bottom,
                bottom_scale,
                left,
                left_scale,
                right,
                right_scale,
                visible: false,
            })
        }

        fn set_color(&mut self, gpu: &D3d11Context, bgra: [u8; 4]) -> Result<()> {
            if self.current_bgra != bgra {
                fill_1x1_surface(gpu, &self.surface, bgra)?;
                self.current_bgra = bgra;
            }
            Ok(())
        }

        fn set_static_geometry(&mut self, width: i32, height: i32, thickness: i32) -> Result<()> {
            let t = thickness.clamp(1, 3);
            self.thickness = t;
            let w = width.max(t) as f32;
            let h = height.max(t) as f32;
            let tf = t as f32;
            unsafe {
                self.top.SetOffsetX2(0.0)?;
                self.top.SetOffsetY2(0.0)?;
                self.top_scale.SetScaleX2(w)?;
                self.top_scale.SetScaleY2(tf)?;

                self.left.SetOffsetX2(0.0)?;
                self.left.SetOffsetY2(0.0)?;
                self.left_scale.SetScaleX2(tf)?;
                self.left_scale.SetScaleY2(h)?;

                self.right.SetOffsetX2((w - tf).max(0.0))?;
                self.right.SetOffsetY2(0.0)?;
                self.right_scale.SetScaleX2(tf)?;
                self.right_scale.SetScaleY2(h)?;

                self.bottom.SetOffsetX2(0.0)?;
                self.bottom.SetOffsetY2((h - tf).max(0.0))?;
                self.bottom_scale.SetScaleX2(w)?;
                self.bottom_scale.SetScaleY2(tf)?;
            }
            Ok(())
        }

        #[allow(clippy::too_many_arguments)]
        fn animate_edges(
            &mut self,
            device: &IDCompositionDesktopDevice,
            from: Rect,
            to: Rect,
            x_timing: SlideTiming,
            y_timing: SlideTiming,
            begin_qpc: i64,
        ) -> Result<()> {
            let t = self.thickness.clamp(1, 3);
            let max_w = from.width.max(to.width).max(t) as f32;
            let max_h = from.height.max(to.height).max(t) as f32;
            let tf = t as f32;
            unsafe {
                self.top_scale.SetScaleX2(max_w)?;
                self.top_scale.SetScaleY2(tf)?;
                self.left_scale.SetScaleX2(tf)?;
                self.left_scale.SetScaleY2(max_h)?;
                self.right_scale.SetScaleX2(tf)?;
                self.right_scale.SetScaleY2(max_h)?;
                self.bottom_scale.SetScaleX2(max_w)?;
                self.bottom_scale.SetScaleY2(tf)?;

                if from.width != to.width {
                    let anim_r = win_sched::create_curve_animation(
                        device,
                        x_timing,
                        begin_qpc,
                        (from.width - t).max(0) as f32,
                        (to.width - t).max(0) as f32,
                    )?;
                    self.right.SetOffsetX(&anim_r)?;
                } else {
                    self.right.SetOffsetX2((to.width - t).max(0) as f32)?;
                }

                if from.height != to.height {
                    let anim_b = win_sched::create_curve_animation(
                        device,
                        y_timing,
                        begin_qpc,
                        (from.height - t).max(0) as f32,
                        (to.height - t).max(0) as f32,
                    )?;
                    self.bottom.SetOffsetY(&anim_b)?;
                } else {
                    self.bottom.SetOffsetY2((to.height - t).max(0) as f32)?;
                }
            }
            Ok(())
        }
    }

    /// Persistent per-window DirectComposition scene node reused across transitions.
    pub struct WindowNode {
        pub window: WindowId,
        pub hwnd: isize,
        pub pid: u32,
        pub sm: WindowStateMachine,
        pub shape: TileTransitionShape,
        pub plan: Option<HandoffPlan>,
        pub local_path: Option<LocalTransferPath>,
        pub start_pose: Pose,
        pub current_pose: Pose,
        pub end_pose: Pose,
        pub source_frame: Rect,
        pub source_dpi: u32,
        pub source_backing_dpi: u32,
        pub target_dpi: u32,
        pub engine_hint: ClientEngineHint,
        pub category: TransitionCategory,
        pub was_uncloaked: bool,
        pub needs_snapshot_sync: bool,
        pub validated_ready_at_ns: Option<u64>,
        pub blend_committed_ns: Option<u64>,
        pub validated_reason: Option<HandoffReason>,
        pub has_validated_gpu_surface: bool,
        pub last_content_hash: Option<u64>,
        pub attached_to_scene: bool,
        pending_reshape_surface: Option<Rc<IDCompositionSurface>>,

        // Persistent COM visual hierarchy (reused across commands without churn).
        // Effect groups are created fresh per animated fade and detached via SetEffect(None)
        // when opaque so Windows 11 DirectComposition never pins a reused EffectGroup at a
        // previous animation's End() opacity.
        pub group: IDCompositionVisual2,
        pub clip: IDCompositionRectangleClip,
        group_fade: Option<IDCompositionEffectGroup>,
        pub popin_scale: IDCompositionScaleTransform,

        // Layer 0: GPU interior-sampled solid backdrop + safe uniform-band continuation strips
        backdrop_visual: IDCompositionVisual2,
        backdrop_surface: IDCompositionSurface,
        right_bands_surface: IDCompositionSurface,
        bottom_bands_surface: IDCompositionSurface,
        backdrop_scale: IDCompositionScaleTransform,
        backdrop_bgra: [u8; 4],
        current_edge_bands: Option<SafeEdgeBands>,

        // Layer 1: Cached destination-sized GPU snapshot (for Grow/Reshape/Enter)
        dest_visual: IDCompositionVisual2,
        dest_surface: Option<Rc<IDCompositionSurface>>,

        // Layer 2: Source snapshot layer (immutable GPU surface or cold DWM freeze)
        source_layer: IDCompositionVisual2,
        source_clip: IDCompositionRectangleClip,
        source_scale: IDCompositionScaleTransform,
        source_gpu_visual: IDCompositionVisual2,
        source_backing: Option<StillSource>,
        pub source_content_size: (i32, i32),
        source_covers_end: bool,

        // Layer 3: Live DWM shared visual (only attached when safe or during Shrink reveal)
        live_slot: IDCompositionVisual2,
        live_fade: Option<IDCompositionEffectGroup>,
        pub live: Option<LiveThumbVisual>,

        // Layer 4: Freshly validated destination GPU surface (immune to delayed blank frames!)
        validated_visual: IDCompositionVisual2,
        validated_fade: Option<IDCompositionEffectGroup>,
        validated_surface: Option<Rc<IDCompositionSurface>>,

        // Layer 5: Consistent rounded focused/unfocused border frame
        border: BorderFrameVisuals,
    }

    impl WindowNode {
        pub fn new(
            window: WindowId,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            corner_radius_px: f32,
            border_bgra: [u8; 4],
        ) -> Result<Self> {
            let group = unsafe { device.CreateVisual()? };
            let clip = unsafe { device.CreateRectangleClip()? };
            let popin_scale = unsafe { device.CreateScaleTransform()? };

            let backdrop_surface = unsafe {
                device.CreateSurface(
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            let right_bands_surface = unsafe {
                device.CreateSurface(
                    1,
                    GRID_DIM as u32,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            let bottom_bands_surface = unsafe {
                device.CreateSurface(
                    GRID_DIM as u32,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            fill_1x1_surface(gpu, &backdrop_surface, DEFAULT_BACKDROP_BGRA)?;
            let default_strip = [DEFAULT_BACKDROP_BGRA; GRID_DIM];
            fill_band_surface(
                gpu,
                &right_bands_surface,
                1,
                GRID_DIM as u32,
                &default_strip,
            )?;
            fill_band_surface(
                gpu,
                &bottom_bands_surface,
                GRID_DIM as u32,
                1,
                &default_strip,
            )?;
            let backdrop_visual = unsafe { device.CreateVisual()? };
            let backdrop_scale = unsafe { device.CreateScaleTransform()? };

            let dest_visual = unsafe { device.CreateVisual()? };

            let source_layer = unsafe { device.CreateVisual()? };
            let source_clip = unsafe { device.CreateRectangleClip()? };
            let source_scale = unsafe { device.CreateScaleTransform()? };
            let source_gpu_visual = unsafe { device.CreateVisual()? };

            let live_slot = unsafe { device.CreateVisual()? };
            let validated_visual = unsafe { device.CreateVisual()? };

            let border = BorderFrameVisuals::new(gpu, device, border_bgra)?;

            unsafe {
                clip.SetLeft2(0.0)?;
                clip.SetTop2(0.0)?;
                apply_clip_radii(&clip, corner_radius_px)?;
                group.SetClip(&clip)?;
                popin_scale.SetScaleX2(1.0)?;
                popin_scale.SetScaleY2(1.0)?;
                group.SetTransform(&popin_scale)?;

                backdrop_visual.SetContent(&backdrop_surface)?;
                backdrop_visual.SetTransform(&backdrop_scale)?;
                backdrop_visual.SetBitmapInterpolationMode(
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                )?;
                source_scale.SetScaleX2(1.0)?;
                source_scale.SetScaleY2(1.0)?;
                source_layer.SetTransform(&source_scale)?;
                source_layer
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;

                // Deterministic back-to-front visual stack inside the clipped group.
                group.AddVisual(&backdrop_visual, false, None)?;
                group.AddVisual(&dest_visual, false, None)?;
                group.AddVisual(&source_layer, false, None)?;
                group.AddVisual(&live_slot, false, None)?;
                group.AddVisual(&validated_visual, false, None)?;
            }

            Ok(Self {
                window,
                hwnd: 0,
                pid: 0,
                sm: WindowStateMachine::new(),
                shape: TileTransitionShape::ConstantSize,
                plan: None,
                local_path: None,
                start_pose: Pose::default(),
                current_pose: Pose::default(),
                end_pose: Pose::default(),
                source_frame: Rect::default(),
                source_dpi: 0,
                source_backing_dpi: 0,
                target_dpi: 0,
                engine_hint: ClientEngineHint::Unknown,
                category: TransitionCategory::SmallAdjustment,
                was_uncloaked: false,
                needs_snapshot_sync: false,
                validated_ready_at_ns: None,
                blend_committed_ns: None,
                validated_reason: None,
                has_validated_gpu_surface: false,
                last_content_hash: None,
                attached_to_scene: false,
                pending_reshape_surface: None,
                group,
                clip,
                group_fade: None,
                popin_scale,
                backdrop_visual,
                backdrop_surface,
                right_bands_surface,
                bottom_bands_surface,
                backdrop_scale,
                backdrop_bgra: DEFAULT_BACKDROP_BGRA,
                current_edge_bands: None,
                dest_visual,
                dest_surface: None,
                source_layer,
                source_clip,
                source_scale,
                source_gpu_visual,
                source_backing: None,
                source_content_size: (0, 0),
                source_covers_end: false,
                live_slot,
                live_fade: None,
                live: None,
                validated_visual,
                validated_fade: None,
                validated_surface: None,
                border,
            })
        }

        pub fn set_corner_radius(&self, radius_px: f32) -> Result<()> {
            apply_clip_radii(&self.clip, radius_px)
        }

        pub fn set_backdrop_color(&mut self, gpu: &D3d11Context, bgra: [u8; 4]) -> Result<()> {
            if self.backdrop_bgra != bgra {
                fill_1x1_surface(gpu, &self.backdrop_surface, bgra)?;
                self.backdrop_bgra = bgra;
            }
            Ok(())
        }

        pub fn set_edge_bands(&mut self, gpu: &D3d11Context, bands: SafeEdgeBands) -> Result<()> {
            if self.current_edge_bands != Some(bands) {
                fill_band_surface(
                    gpu,
                    &self.right_bands_surface,
                    1,
                    GRID_DIM as u32,
                    &bands.right_bands,
                )?;
                fill_band_surface(
                    gpu,
                    &self.bottom_bands_surface,
                    GRID_DIM as u32,
                    1,
                    &bands.bottom_bands,
                )?;
                self.current_edge_bands = Some(bands);
            }
            Ok(())
        }

        pub fn set_border_color(&mut self, gpu: &D3d11Context, bgra: [u8; 4]) -> Result<()> {
            self.border.set_color(gpu, bgra)
        }

        pub fn set_border_visible(&mut self, visible: bool) -> Result<()> {
            if visible == self.border.visible {
                return Ok(());
            }
            unsafe {
                if visible {
                    self.group.AddVisual(&self.border.container, false, None)?;
                } else {
                    self.group.RemoveVisual(&self.border.container)?;
                }
            }
            self.border.visible = visible;
            Ok(())
        }

        /// Clears dynamic transition bindings when returning cleanly to `Idle`,
        /// releasing displayed surface refs back to `GpuTexturePool` while keeping
        /// all persistent COM visuals allocated for instant reuse.
        pub fn reset_to_idle(&mut self) {
            unsafe {
                let _ = self.source_layer.RemoveAllVisuals();
                let _ = self.source_layer.SetClip(None);
                let _ = self.source_scale.SetScaleX2(1.0);
                let _ = self.source_scale.SetScaleY2(1.0);
                let _ = self.live_slot.RemoveAllVisuals();
                let _ = self.live_slot.SetEffect(None);
                let _ = self.dest_visual.SetContent(None);
                let _ = self.source_gpu_visual.SetContent(None);
                let _ = self.validated_visual.SetContent(None);
                let _ = self.validated_visual.SetEffect(None);
                let _ = self.group.SetEffect(None);
                let _ = self.popin_scale.SetScaleX2(1.0);
                let _ = self.popin_scale.SetScaleY2(1.0);
            }
            let _ = self.set_border_visible(false);
            self.group_fade = None;
            self.live_fade = None;
            self.validated_fade = None;
            self.dest_surface = None;
            self.source_backing = None;
            self.live = None;
            self.validated_surface = None;
            self.plan = None;
            self.local_path = None;
            self.needs_snapshot_sync = false;
            self.validated_ready_at_ns = None;
            self.blend_committed_ns = None;
            self.validated_reason = None;
            self.has_validated_gpu_surface = false;
            self.pending_reshape_surface = None;
            self.source_content_size = (0, 0);
            self.source_covers_end = false;
            self.source_dpi = 0;
            self.source_backing_dpi = 0;
            self.target_dpi = 0;
            self.engine_hint = ClientEngineHint::Unknown;
            self.category = TransitionCategory::SmallAdjustment;
            self.was_uncloaked = false;
        }

        pub fn has_source_backing(&self) -> bool {
            self.source_backing.is_some()
        }

        pub fn has_dest_layer(&self) -> bool {
            self.dest_surface.is_some()
        }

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
        fn effective_source_span(&self) -> (i32, i32) {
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

        /// Attaches a freshly captured 1:1 provisional destination surface onto Layer 1
        /// (`dest_visual`, behind Layer 2 `source_layer`) so newly exposed right/bottom
        /// regions populate immediately with real destination UI while `[0..src_w, 0..src_h]`
        /// remains rock-solid at native scale during active motion!
        pub fn attach_provisional_dest_layer(
            &mut self,
            surface: Rc<IDCompositionSurface>,
        ) -> Result<()> {
            unsafe {
                self.dest_visual.SetContent(surface.as_ref())?;
            }
            self.dest_surface = Some(surface);
            Ok(())
        }

        /// Fast-path divider repeat retarget: keeps the original crisp pre-burst
        /// `source_backing` intact so rapid 40-50 ms key repeats never freeze a
        /// half-painted intermediate window or stall on `WaitForCommitCompletion`.
        pub fn retarget_divider_poses(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            border_bgra: [u8; 4],
            area: Rect,
            start_pose: Pose,
            end_pose: Pose,
        ) -> Result<()> {
            unsafe {
                self.validated_visual.SetContent(None)?;
                self.validated_visual.SetEffect(None)?;
            }
            self.validated_fade = None;
            self.validated_surface = None;
            self.pending_reshape_surface = None;
            self.has_validated_gpu_surface = false;
            self.validated_ready_at_ns = None;
            self.blend_committed_ns = None;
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
            let src_w = self.source_content_size.0.max(self.source_frame.width);
            let src_h = self.source_content_size.1.max(self.source_frame.height);
            if (grow_x || grow_y)
                && src_w > GROW_EDGE_CLIP_INSET_PX * 2
                && src_h > GROW_EDGE_CLIP_INSET_PX * 2
            {
                let cr = if grow_x {
                    src_w - GROW_EDGE_CLIP_INSET_PX
                } else {
                    src_w
                };
                let cb = if grow_y {
                    src_h - GROW_EDGE_CLIP_INSET_PX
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
                if grow_x && !grow_y && self.current_edge_bands.is_some() {
                    // Horizontal grow or column->row reshape: continue uniform horizontal bands
                    // (titlebar, editor canvas, status bar) aligned vertically with Layer 2.
                    self.backdrop_visual.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
                    )?;
                    self.backdrop_visual.SetContent(&self.right_bands_surface)?;
                    self.backdrop_scale.SetScaleX2(max_w.max(1) as f32)?;
                    self.backdrop_scale.SetScaleY2(
                        eff_src_h.max(max_h).max(GRID_DIM as i32) as f32 / GRID_DIM as f32,
                    )?;
                } else if grow_y && !grow_x && self.current_edge_bands.is_some() {
                    // Vertical grow: continue uniform vertical column bands (sidebar vs editor)
                    // aligned horizontally with Layer 2.
                    self.backdrop_visual.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
                    )?;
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

        /// Configures the visual layers of this persistent node for a fresh or retargeted transition.
        #[allow(clippy::too_many_arguments)]
        pub fn configure_layers(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            dest_backing: Option<Rc<IDCompositionSurface>>,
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
            // Reset layer bindings cleanly before attaching the new generation's textures.
            unsafe {
                self.source_layer.RemoveAllVisuals()?;
                self.source_layer.SetClip(None)?;
                self.live_slot.RemoveAllVisuals()?;
                self.live_slot.SetEffect(None)?;
                self.validated_visual.SetContent(None)?;
                self.validated_visual.SetEffect(None)?;
                self.group.SetEffect(None)?;
            }
            self.group_fade = None;
            self.live_fade = None;
            self.validated_fade = None;
            self.validated_surface = None;
            self.pending_reshape_surface = None;
            self.has_validated_gpu_surface = false;
            self.validated_ready_at_ns = None;
            self.blend_committed_ns = None;
            self.validated_reason = None;
            self.source_content_size = source_content_size;
            self.source_backing_dpi = source_backing_dpi;
            self.target_dpi = target_dpi;
            self.source_covers_end = source_covers_end;

            if let Some(bg) = backdrop_bgra {
                self.set_backdrop_color(gpu, bg)?;
            }
            if let Some(bands) = edge_bands {
                self.set_edge_bands(gpu, bands)?;
            }
            self.set_border_color(gpu, border_bgra)?;

            // Layer 1: Cached destination backing (crisp 1:1 target UI behind source on Grow/Reshape)
            if let Some(surf) = dest_backing {
                unsafe { self.dest_visual.SetContent(surf.as_ref())? };
                self.dest_surface = Some(surf);
            } else {
                unsafe { self.dest_visual.SetContent(None)? };
                self.dest_surface = None;
            }

            // Layer 2: Native-scale (or uniform DPI-compensated) source snapshot clipped inset
            // on growing edges so old borders never create internal vertical/horizontal seams.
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

            let mut grow_x = false;
            let mut grow_y = false;
            let mut eff_w = source_frame.width;
            let mut eff_h = source_frame.height;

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
                grow_x = !source_covers_end && max_w > eff_w + 2;
                grow_y = !source_covers_end && max_h > eff_h + 2;
                let src_w = source_content_size.0.max(source_frame.width);
                let src_h = source_content_size.1.max(source_frame.height);
                if (grow_x || grow_y)
                    && src_w > GROW_EDGE_CLIP_INSET_PX * 2
                    && src_h > GROW_EDGE_CLIP_INSET_PX * 2
                {
                    let cr = if grow_x {
                        src_w - GROW_EDGE_CLIP_INSET_PX
                    } else {
                        src_w
                    };
                    let cb = if grow_y {
                        src_h - GROW_EDGE_CLIP_INSET_PX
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
            } else {
                self.source_backing = None;
            }

            // Layer 3: Live DWM visual (ONLY attach to live_slot when safe to show immediately;
            // on Grow/Reshape/Enter/Shrink, keep detached so unvalidated frames can never leak!).
            if let Some(lv) = live_visual {
                let show_live_now = matches!(
                    self.shape,
                    TileTransitionShape::ConstantSize | TileTransitionShape::PopIn
                ) || (!self.shape.exposes_new_pixels()
                    && self.source_backing.is_none()
                    && self.dest_surface.is_none());
                if show_live_now {
                    unsafe {
                        self.live_slot.AddVisual(&lv.visual, false, None)?;
                    }
                }
                self.live = Some(lv);
            } else {
                self.live = None;
            }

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
            let show_backdrop = matches!(
                self.shape,
                TileTransitionShape::Grow { .. }
                    | TileTransitionShape::Reshape { .. }
                    | TileTransitionShape::MonitorEnter { .. }
                    | TileTransitionShape::Shrink
            );
            self.configure_backdrop_layer(
                show_backdrop,
                grow_x,
                grow_y,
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

        /// Commits GPU-clock DirectComposition animations for position, clip, pop-in scale,
        /// opacity, shrink reveal ramp, and animated borders.
        pub(crate) fn commit_gpu_animations(
            &mut self,
            device: &IDCompositionDesktopDevice,
            area: Rect,
            from: Pose,
            to: Pose,
            timing: SlideTiming,
            begin_qpc: i64,
        ) -> Result<()> {
            let (x_timing, y_timing) = if matches!(self.shape, TileTransitionShape::Reshape { .. })
            {
                (
                    timing.with_reshape_axis(from.rect.width > to.rect.width),
                    timing.with_reshape_axis(from.rect.height > to.rect.height),
                )
            } else {
                (timing, timing)
            };

            let popin = matches!(self.shape, TileTransitionShape::PopIn);
            unsafe {
                if from.rect.x != to.rect.x {
                    let ax = win_sched::create_curve_animation(
                        device,
                        x_timing,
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
                        y_timing,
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
                    let sx0 =
                        from.rect.width.max(1) as f32 / self.end_pose.rect.width.max(1) as f32;
                    let sy0 =
                        from.rect.height.max(1) as f32 / self.end_pose.rect.height.max(1) as f32;
                    let sx1 = to.rect.width.max(1) as f32 / self.end_pose.rect.width.max(1) as f32;
                    let sy1 =
                        to.rect.height.max(1) as f32 / self.end_pose.rect.height.max(1) as f32;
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
                            x_timing,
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
                            y_timing,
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
                    win_sched::apply_shrink_reveal_ramp(
                        device,
                        &fx,
                        begin_qpc,
                        timing.duration_ns,
                    )?;
                    self.live_slot.RemoveAllVisuals()?;
                    self.live_slot.AddVisual(&lv.visual, false, None)?;
                    self.live_slot.SetEffect(&fx)?;
                    self.live_fade = Some(fx);
                }
            }

            if self.border.visible {
                self.border
                    .animate_edges(device, from.rect, to.rect, x_timing, y_timing, begin_qpc)?;
            }

            Ok(())
        }

        /// Binds an immutable validated GPU destination texture.
        ///
        /// When `defer_foreground` is true (during an in-flight aspect-ratio `Reshape`
        /// where one axis is still shrinking), binds the surface onto Layer 1 (`dest_visual`,
        /// behind `source_layer`) so the newly exposed growing axis fills seamlessly with
        /// real destination UI without a mid-reshape seam, and queues promotion to Layer 4
        /// once the shrinking axis lands at `MotionDeadlineReached`.
        pub fn present_validated_gpu_surface(
            &mut self,
            device: &IDCompositionDesktopDevice,
            origin: Instant,
            surface: Rc<IDCompositionSurface>,
            now_ns: u64,
            fade_ns: u64,
            defer_foreground: bool,
        ) -> Result<()> {
            self.has_validated_gpu_surface = true;
            if defer_foreground {
                unsafe {
                    self.dest_visual.SetContent(surface.as_ref())?;
                }
                self.dest_surface = Some(surface.clone());
                self.pending_reshape_surface = Some(surface);
                return Ok(());
            }
            self.pending_reshape_surface = None;
            unsafe {
                self.validated_visual.SetContent(surface.as_ref())?;
            }
            self.validated_surface = Some(surface);
            if fade_ns > 0 {
                let fx = unsafe { device.CreateEffectGroup()? };
                win_sched::apply_linear_opacity_ramp(
                    device, origin, &fx, now_ns, fade_ns, 0.0, 1.0,
                )?;
                unsafe { self.validated_visual.SetEffect(&fx)? };
                self.validated_fade = Some(fx);
            } else {
                unsafe { self.validated_visual.SetEffect(None)? };
                self.validated_fade = None;
            }
            Ok(())
        }

        /// Promotes a deferred `Reshape` validated GPU surface onto Layer 4 once the
        /// shrinking axis reaches `end_pose`.
        pub fn promote_pending_reshape_validated(&mut self) -> Result<bool> {
            let Some(surface) = self.pending_reshape_surface.take() else {
                return Ok(false);
            };
            unsafe {
                self.validated_visual.SetContent(surface.as_ref())?;
                self.validated_visual.SetEffect(None)?;
            }
            self.validated_fade = None;
            self.validated_surface = Some(surface);
            Ok(true)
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

    pub fn fill_band_surface(
        gpu: &D3d11Context,
        surface: &IDCompositionSurface,
        width: u32,
        height: u32,
        pixels: &[[u8; 4]],
    ) -> Result<()> {
        let count = (width as usize).saturating_mul(height as usize);
        if count == 0 || pixels.len() < count {
            return Err(E_FAIL.into());
        }
        let mut buf = Vec::with_capacity(count * 4);
        for px in &pixels[..count] {
            buf.extend_from_slice(&[px[0], px[1], px[2], 255u8]);
        }
        let _guard = gpu.lock_context();
        let mut offset = POINT::default();
        let tex: ID3D11Texture2D = unsafe { surface.BeginDraw(None, &mut offset)? };
        let (Ok(x), Ok(y)) = (u32::try_from(offset.x), u32::try_from(offset.y)) else {
            let _ = unsafe { surface.EndDraw() };
            return Err(E_FAIL.into());
        };
        let dst_box = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + width,
            bottom: y + height,
            back: 1,
        };
        let row_pitch = width * 4;
        unsafe {
            gpu.immediate_context().UpdateSubresource(
                &tex,
                0,
                Some(&dst_box),
                buf.as_ptr().cast(),
                row_pitch,
                row_pitch * height,
            );
            surface.EndDraw()?;
        }
        Ok(())
    }

    pub fn fill_1x1_surface(
        gpu: &D3d11Context,
        surface: &IDCompositionSurface,
        bgra: [u8; 4],
    ) -> Result<()> {
        let _guard = gpu.lock_context();
        let mut offset = POINT::default();
        let tex: ID3D11Texture2D = unsafe { surface.BeginDraw(None, &mut offset)? };
        let (Ok(x), Ok(y)) = (u32::try_from(offset.x), u32::try_from(offset.y)) else {
            let _ = unsafe { surface.EndDraw() };
            return Err(E_FAIL.into());
        };
        let dst_box = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + 1,
            bottom: y + 1,
            back: 1,
        };
        let px = [bgra[0], bgra[1], bgra[2], 255u8];
        unsafe {
            gpu.immediate_context().UpdateSubresource(
                &tex,
                0,
                Some(&dst_box),
                px.as_ptr().cast(),
                4,
                4,
            );
            surface.EndDraw()?;
        }
        Ok(())
    }

    fn apply_clip_radii(clip: &IDCompositionRectangleClip, radius_px: f32) -> Result<()> {
        let r = radius_px.max(0.0);
        unsafe {
            clip.SetTopLeftRadiusX2(r)?;
            clip.SetTopLeftRadiusY2(r)?;
            clip.SetTopRightRadiusX2(r)?;
            clip.SetTopRightRadiusY2(r)?;
            clip.SetBottomLeftRadiusX2(r)?;
            clip.SetBottomLeftRadiusY2(r)?;
            clip.SetBottomRightRadiusX2(r)?;
            clip.SetBottomRightRadiusY2(r)?;
        }
        Ok(())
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
}

#[cfg(windows)]
pub use win_node::{
    DEFAULT_BACKDROP_BGRA, LiveThumbVisual, SharedThumbHandle, StillSource, WindowNode,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_content_scale_is_strictly_1_to_1_on_same_dpi_and_uniform_without_doubling_on_mixed_dpi()
     {
        // Same-monitor grow/reshape (e.g. 1354x1736 -> 2729x858 at 168 DPI): strictly 1.0x1.0!
        assert_eq!(compute_source_content_scale(168, 168), (1.0, 1.0));
        assert_eq!(compute_source_content_scale(120, 120), (1.0, 1.0));
        assert_eq!(compute_source_content_scale(0, 168), (1.0, 1.0));

        // Mixed-DPI portrait 125% (120) -> primary 175% (168): uniform 1.4x1.4 (1.000 aspect ratio)
        let (sx, sy) = compute_source_content_scale(120, 168);
        assert!((sx - 1.4).abs() < 1e-4);
        assert_eq!(sx, sy);

        // Mixed-DPI primary 175% (168) -> portrait 125% (120): uniform 0.714x0.714
        let (sx_down, sy_down) = compute_source_content_scale(168, 120);
        assert!((sx_down - (120.0 / 168.0)).abs() < 1e-4);
        assert_eq!(sx_down, sy_down);

        // Target-DPI cached texture on mixed-DPI transfer has source_backing_dpi == target_dpi -> 1.0!
        assert_eq!(compute_source_content_scale(168, 168), (1.0, 1.0));
    }
}

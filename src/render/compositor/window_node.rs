//! Persistent per-window DirectComposition visual node.
//!
//! Each `WindowNode` owns reusable COM visuals, transforms, clips, opacity
//! effects, GPU-sampled interior backdrop and safe uniform-band continuation
//! layers, cached destination backing, immutable displayed GPU snapshot
//! references, validated WGC GPU surface layer, and native-thickness animated
//! border overlays matching `focused_border_hex` / `unfocused_border_hex`.
//!
//! ## Native-Scale & Single-Authoritative-Content Principles
//! 1. Same-DPI window resizing NEVER stretches source UI textures non-uniformly:
//!    `compute_source_content_scale` returns `(1.0, 1.0)` on same-DPI transitions
//!    and strictly uniform `(dpi_ratio, dpi_ratio)` ONLY when `source_backing_dpi`
//!    differs from `target_dpi` (preventing double DPI scaling and aspect distortion).
//! 2. At any visible instant, a `WindowNode` displays AT MOST ONE authoritative
//!    application layout texture (`AuthoritativeContent`). Source and destination
//!    layouts are NEVER simultaneously stacked over each other, eliminating
//!    duplicated controls, double buttons, and internal visual seams.

/// Which single visual representation currently owns a [`WindowNode`]'s content pixels.
///
/// Structural invariant: `source_layer` (`SourceSnapshot | CachedDestination`),
/// `live_slot` (`LiveWindow`), and `validated_visual` (`ValidatedDestination`) are
/// mutually exclusive while visible. Incompatible application layouts can never
/// appear simultaneously inside the same window.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum AuthoritativeContent {
    None,
    /// Live DWM shared thumbnail (ConstantSize / PopIn / MonitorLeave).
    LiveWindow,
    /// Native-scale (or uniform-DPI) original source snapshot over Layer 0 backdrop bands.
    SourceSnapshot,
    /// Fresh, non-stale destination-sized texture inside the animated tile clip.
    CachedDestination,
    /// Freshly captured & GPU-validated destination frame (atomically replaces prior layout).
    ValidatedDestination,
}

impl AuthoritativeContent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::LiveWindow => "LiveWindow",
            Self::SourceSnapshot => "SourceSnapshot",
            Self::CachedDestination => "CachedDest",
            Self::ValidatedDestination => "ValidatedDest",
        }
    }
}

/// Pure layer-selection decision enforcing the single-authoritative-content invariant.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AuthoritativeLayerPlan {
    pub content: AuthoritativeContent,
    pub attach_source_layer: bool,
    pub attach_live_layer: bool,
    pub attach_validated_layer: bool,
    pub show_backdrop_bands: bool,
    pub source_covers_end: bool,
}

impl AuthoritativeLayerPlan {
    /// Returns the count of simultaneously visible application-layout textures (MUST be <= 1).
    pub fn visible_layout_layers(self) -> usize {
        usize::from(self.attach_source_layer)
            + usize::from(self.attach_live_layer)
            + usize::from(self.attach_validated_layer)
    }
}

/// Computes the single authoritative content layer for a transition start.
///
/// - `ConstantSize | PopIn | MonitorLeave`: uses live/source window directly (`1` layer).
/// - `Shrink`: retains the complete original `SourceSnapshot` (`1` layer) so shrinking
///   clips naturally without exposing an empty strip until landed.
/// - `Grow | Reshape | MonitorEnter`:
///   - When a fresh, valid, content-compatible `cached_dest` exists (`has_fresh_cached_dest`),
///     selects `CachedDestination` as the SOLE authoritative layout inside the animated clip
///     (ZERO dual-layout stacking, ZERO duplicated controls, ZERO blank growing region).
///   - When cold/stale (`!has_fresh_cached_dest`), selects `SourceSnapshot` over Layer 0
///     `SafeEdgeBands` until the first valid destination frame atomically replaces it.
pub fn plan_initial_authoritative_content(
    shape: crate::render::compositor::handoff::TileTransitionShape,
    has_fresh_cached_dest: bool,
    has_source_snapshot: bool,
    has_live_visual: bool,
) -> AuthoritativeLayerPlan {
    use crate::render::compositor::handoff::TileTransitionShape;
    match shape {
        TileTransitionShape::ConstantSize | TileTransitionShape::PopIn => AuthoritativeLayerPlan {
            content: if has_live_visual {
                AuthoritativeContent::LiveWindow
            } else if has_source_snapshot {
                AuthoritativeContent::SourceSnapshot
            } else {
                AuthoritativeContent::None
            },
            attach_source_layer: !has_live_visual && has_source_snapshot,
            attach_live_layer: has_live_visual,
            attach_validated_layer: false,
            show_backdrop_bands: false,
            source_covers_end: true,
        },
        TileTransitionShape::PopOut => AuthoritativeLayerPlan {
            content: if has_source_snapshot {
                AuthoritativeContent::SourceSnapshot
            } else {
                AuthoritativeContent::None
            },
            attach_source_layer: has_source_snapshot,
            attach_live_layer: false,
            attach_validated_layer: false,
            show_backdrop_bands: false,
            source_covers_end: true,
        },
        TileTransitionShape::MonitorLeave => AuthoritativeLayerPlan {
            content: if has_source_snapshot {
                AuthoritativeContent::SourceSnapshot
            } else if has_live_visual {
                AuthoritativeContent::LiveWindow
            } else {
                AuthoritativeContent::None
            },
            attach_source_layer: has_source_snapshot,
            attach_live_layer: !has_source_snapshot && has_live_visual,
            attach_validated_layer: false,
            show_backdrop_bands: false,
            source_covers_end: true,
        },
        TileTransitionShape::Shrink => AuthoritativeLayerPlan {
            content: if has_source_snapshot {
                AuthoritativeContent::SourceSnapshot
            } else if has_live_visual {
                AuthoritativeContent::LiveWindow
            } else {
                AuthoritativeContent::None
            },
            attach_source_layer: has_source_snapshot,
            attach_live_layer: !has_source_snapshot && has_live_visual,
            attach_validated_layer: false,
            show_backdrop_bands: true,
            source_covers_end: true,
        },
        TileTransitionShape::Grow { .. }
        | TileTransitionShape::Reshape { .. }
        | TileTransitionShape::MonitorEnter { .. } => {
            if has_fresh_cached_dest {
                AuthoritativeLayerPlan {
                    content: AuthoritativeContent::CachedDestination,
                    attach_source_layer: true,
                    attach_live_layer: false,
                    attach_validated_layer: false,
                    show_backdrop_bands: true,
                    source_covers_end: true,
                }
            } else if has_source_snapshot {
                AuthoritativeLayerPlan {
                    content: AuthoritativeContent::SourceSnapshot,
                    attach_source_layer: true,
                    attach_live_layer: false,
                    attach_validated_layer: false,
                    show_backdrop_bands: true,
                    source_covers_end: false,
                }
            } else {
                AuthoritativeLayerPlan {
                    content: AuthoritativeContent::None,
                    attach_source_layer: false,
                    attach_live_layer: false,
                    attach_validated_layer: false,
                    show_backdrop_bands: true,
                    source_covers_end: false,
                }
            }
        }
    }
}

/// Computes the atomic single-authoritative replacement plan when a fresh validated or
/// provisional destination texture arrives (`0 ms` atomic cut — never stacks two layouts).
pub fn plan_atomic_destination_replacement(
    shape: crate::render::compositor::handoff::TileTransitionShape,
    in_wait_state: bool,
) -> Option<AuthoritativeLayerPlan> {
    use crate::render::compositor::handoff::TileTransitionShape;
    // Pure shrinks keep the complete wider source clipping smoothly until landed, then cut.
    if matches!(shape, TileTransitionShape::Shrink) && !in_wait_state {
        return None;
    }
    Some(AuthoritativeLayerPlan {
        content: AuthoritativeContent::ValidatedDestination,
        attach_source_layer: false,
        attach_live_layer: false,
        attach_validated_layer: true,
        show_backdrop_bands: true,
        source_covers_end: true,
    })
}

/// Chromium can submit a crop of the wide layout at the new dimensions. Keep
/// the complete, current-epoch layout ahead of that unconfirmed capture.
#[cfg(any(windows, test))]
pub(super) fn shrink_landing<T>(
    shape: crate::render::compositor::handoff::TileTransitionShape,
    staged: Option<T>,
    fresh_cache: impl FnOnce() -> Option<T>,
) -> Option<(AuthoritativeContent, T)> {
    use crate::render::compositor::handoff::TileTransitionShape;
    if shape != TileTransitionShape::Shrink {
        return None;
    }
    fresh_cache()
        .map(|frame| (AuthoritativeContent::CachedDestination, frame))
        .or_else(|| staged.map(|frame| (AuthoritativeContent::ValidatedDestination, frame)))
}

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

    use super::{AuthoritativeContent, compute_source_content_scale};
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
        ClientEngineHint, GRID_DIM, REFLOW_DIM, SafeEdgeBands, TransitionCategory,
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

        fn animate_edges(
            &mut self,
            device: &IDCompositionDesktopDevice,
            from: Rect,
            to: Rect,
            timing: SlideTiming,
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
                        timing,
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
                        timing,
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
        reshape_cut_ns: Option<u64>,
        pub(crate) last_composed_ns: Option<u64>,
        pub blend_committed_ns: Option<u64>,
        pub validated_reason: Option<HandoffReason>,
        pub has_validated_gpu_surface: bool,
        pub authoritative: AuthoritativeContent,
        pub last_content_hash: Option<u64>,
        pub attached_to_scene: bool,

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
        reflow_surface: IDCompositionSurface,
        backdrop_scale: IDCompositionScaleTransform,
        backdrop_bgra: [u8; 4],
        current_edge_bands: Option<SafeEdgeBands>,

        // Single authoritative pre-validation layout visual (EITHER SourceSnapshot OR
        // CachedDestination — NEVER stacked simultaneously with another UI layout!)
        source_layer: IDCompositionVisual2,
        source_clip: IDCompositionRectangleClip,
        source_scale: IDCompositionScaleTransform,
        source_gpu_visual: IDCompositionVisual2,
        source_backing: Option<StillSource>,
        detached_thumbnail: Option<StillSource>,
        pub source_content_size: (i32, i32),
        source_covers_end: bool,

        // Live DWM shared visual (only attached on ConstantSize/PopIn/Shrink reveal)
        live_slot: IDCompositionVisual2,
        live_fade: Option<IDCompositionEffectGroup>,
        pub live: Option<LiveThumbVisual>,
        detached_live: Option<LiveThumbVisual>,

        // Freshly validated/provisional destination GPU surface (atomically replaces
        // `source_layer` in the same DirectComposition commit so zero duplicate UI exists!)
        validated_visual: IDCompositionVisual2,
        validated_fade: Option<IDCompositionEffectGroup>,
        validated_surface: Option<Rc<IDCompositionSurface>>,
        pub staged_shrink: Option<(Rc<IDCompositionSurface>, (i32, i32))>,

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
            let reflow_surface = unsafe {
                device.CreateSurface(
                    REFLOW_DIM as u32,
                    REFLOW_DIM as u32,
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
                // `source_layer`, `live_slot`, and `validated_visual` are strictly mutually
                // exclusive while visible (single-authoritative-content invariant).
                group.AddVisual(&backdrop_visual, false, None)?;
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
                reshape_cut_ns: None,
                last_composed_ns: None,
                blend_committed_ns: None,
                validated_reason: None,
                has_validated_gpu_surface: false,
                authoritative: AuthoritativeContent::None,
                last_content_hash: None,
                attached_to_scene: false,
                group,
                clip,
                group_fade: None,
                popin_scale,
                backdrop_visual,
                backdrop_surface,
                right_bands_surface,
                bottom_bands_surface,
                reflow_surface,
                backdrop_scale,
                backdrop_bgra: DEFAULT_BACKDROP_BGRA,
                current_edge_bands: None,
                source_layer,
                source_clip,
                source_scale,
                source_gpu_visual,
                source_backing: None,
                detached_thumbnail: None,
                source_content_size: (0, 0),
                source_covers_end: false,
                live_slot,
                live_fade: None,
                live: None,
                detached_live: None,
                validated_visual,
                validated_fade: None,
                validated_surface: None,
                staged_shrink: None,
                border,
            })
        }

        pub fn set_corner_radius(&self, radius_px: f32) -> Result<()> {
            apply_clip_radii(&self.clip, radius_px)
        }

        pub fn set_backdrop_color(&mut self, gpu: &D3d11Context, bgra: [u8; 4]) -> Result<bool> {
            if self.backdrop_bgra != bgra {
                fill_1x1_surface(gpu, &self.backdrop_surface, bgra)?;
                self.backdrop_bgra = bgra;
                return Ok(true);
            }
            Ok(false)
        }

        pub fn set_edge_bands(&mut self, gpu: &D3d11Context, bands: SafeEdgeBands) -> Result<bool> {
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
                fill_band_surface(
                    gpu,
                    &self.reflow_surface,
                    REFLOW_DIM as u32,
                    REFLOW_DIM as u32,
                    &bands.reflow_colors,
                )?;
                self.current_edge_bands = Some(bands);
                return Ok(true);
            }
            Ok(false)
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
                let _ = self.source_layer.SetEffect(None);
                let _ = self.source_scale.SetScaleX2(1.0);
                let _ = self.source_scale.SetScaleY2(1.0);
                let _ = self.live_slot.RemoveAllVisuals();
                let _ = self.live_slot.SetEffect(None);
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
            self.source_backing = None;
            self.detached_thumbnail = None;
            self.live = None;
            self.detached_live = None;
            self.validated_surface = None;
            self.staged_shrink = None;
            self.plan = None;
            self.local_path = None;
            self.needs_snapshot_sync = false;
            self.validated_ready_at_ns = None;
            self.blend_committed_ns = None;
            self.validated_reason = None;
            self.reshape_cut_ns = None;
            self.last_composed_ns = None;
            self.has_validated_gpu_surface = false;
            self.authoritative = AuthoritativeContent::None;
            self.source_content_size = (0, 0);
            self.source_covers_end = false;
            self.source_dpi = 0;
            self.source_backing_dpi = 0;
            self.target_dpi = 0;
            self.engine_hint = ClientEngineHint::Unknown;
            self.category = TransitionCategory::SmallAdjustment;
            self.was_uncloaked = false;
        }

        pub(crate) fn has_reflow_backdrop(&self) -> bool {
            self.has_source_backing()
                && self.current_edge_bands.is_some()
                && self.was_uncloaked
                && self.source_dpi == self.target_dpi
                && self.local_path.is_none()
        }

        pub fn has_source_backing(&self) -> bool {
            self.source_backing.is_some()
        }

        pub fn has_validated_source_backing(&self) -> bool {
            matches!(self.source_backing, Some(StillSource::GpuSurface(_)))
        }

        pub fn take_source_backing_for_exit(
            &mut self,
        ) -> Option<(StillSource, (i32, i32), u32, Rect)> {
            let source = self.source_backing.take()?;
            Some((
                source,
                self.source_content_size,
                self.source_backing_dpi,
                self.source_frame,
            ))
        }

        /// A workspace return can interrupt the split or arrive after its cut.
        pub fn take_departing_thumbnail(&mut self) -> Option<StillSource> {
            if !matches!(
                self.shape,
                TileTransitionShape::Shrink | TileTransitionShape::MonitorLeave
            ) {
                return None;
            }
            if matches!(self.source_backing, Some(StillSource::DwmFrozen { .. })) {
                self.source_backing.take()
            } else if self.shape == TileTransitionShape::Shrink && self.source_backing.is_none() {
                self.detached_thumbnail.take()
            } else {
                None
            }
        }

        fn detach_source(&mut self) {
            // DwmUnregisterThumbnail takes effect independently of the pending DComp
            // commit. Keep the frozen registration alive until reset, even if several
            // provisional frames replace each other before the stage hides.
            if let Some(frozen @ StillSource::DwmFrozen { .. }) = self.source_backing.take() {
                self.detached_thumbnail = Some(frozen);
            }
        }

        pub fn is_showing_cached_destination(&self) -> bool {
            self.authoritative == AuthoritativeContent::CachedDestination
        }

        pub(crate) fn preserve_source_edges(&self) -> Result<()> {
            unsafe { self.source_layer.SetClip(None) }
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
            self.validated_fade = None;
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
            let edge_inset = (((4 * self.source_backing_dpi.max(96) + 48) / 96) as i32)
                .max(GROW_EDGE_CLIP_INSET_PX);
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
                    self.backdrop_visual.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
                    )?;
                    self.backdrop_visual.SetContent(&self.reflow_surface)?;
                    self.backdrop_scale
                        .SetScaleX2(max_w as f32 / REFLOW_DIM as f32)?;
                    self.backdrop_scale
                        .SetScaleY2(max_h as f32 / REFLOW_DIM as f32)?;
                } else if grow_x && !grow_y && self.current_edge_bands.is_some() {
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
            self.validated_fade = None;
            self.validated_surface = None;
            self.staged_shrink = None;
            self.reshape_cut_ns = None;
            self.last_composed_ns = None;
            self.has_validated_gpu_surface = false;
            self.authoritative = authoritative_content;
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
                    (((4 * source_backing_dpi.max(96) + 48) / 96) as i32)
                        .max(GROW_EDGE_CLIP_INSET_PX)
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

            // Live DWM visual (ONLY attached to live_slot when safe to show immediately AND
            // no other authoritative layout visual is attached!).
            if let Some(lv) = live_visual {
                let show_live_now = self.source_backing.is_none()
                    && (matches!(
                        self.shape,
                        TileTransitionShape::ConstantSize | TileTransitionShape::PopIn
                    ) || !self.shape.exposes_new_pixels());
                if show_live_now {
                    unsafe {
                        self.live_slot.AddVisual(&lv.visual, false, None)?;
                    }
                    self.authoritative = AuthoritativeContent::LiveWindow;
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
                if dest_size.0 < self.end_pose.rect.width || dest_size.1 < self.end_pose.rect.height
                {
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
            self.validated_fade = None;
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

    fn popout_scale_factors(rect: Rect, source_size: (i32, i32)) -> (f32, f32) {
        let sw = source_size.0.max(1) as f32;
        let sh = source_size.1.max(1) as f32;
        (
            rect.width.max(1) as f32 / sw,
            rect.height.max(1) as f32 / sh,
        )
    }

    #[test]
    fn popout_scale_maps_the_full_source_to_the_inset_exit_pose() {
        let source = Rect::new(119, 32, 1354, 1736);
        let start = Pose::opaque(source);
        let end = Pose::exit_popout(source);
        let size = (source.width, source.height);
        assert_eq!(popout_scale_factors(start.rect, size), (1.0, 1.0));
        let (sx, sy) = popout_scale_factors(end.rect, size);
        assert!((sx - end.rect.width as f32 / source.width as f32).abs() < 1e-6);
        assert!((sy - end.rect.height as f32 / source.height as f32).abs() < 1e-6);
        assert!(sx > 0.0 && sx < 1.0);
        assert!(sy > 0.0 && sy < 1.0);
        assert_eq!(end.alpha, 0);
        assert!(end.rect.y > source.y);
        assert!(end.rect.width < source.width && end.rect.height < source.height);
    }

    #[test]
    fn commit_gpu_animations_uses_shared_timing_for_reshape_axes() {
        use crate::config::{Easing, MotionSection};
        use crate::render::compositor::scheduler::{ANIMATION_SEGMENTS, cubic_segment};
        use crate::timeline::{MotionTimeline, TrackTarget, TransitionKind};
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;

        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let area = Rect::new(105, 18, 2757, 1764);
        let from = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
        let to = Pose::opaque(Rect::new(119, 911, 2729, 857));

        for easing in [Easing::Smooth, Easing::Glide, Easing::Linear] {
            let mut node =
                WindowNode::new(WindowId(1), &gpu, &device, 14.0, DEFAULT_BACKDROP_BGRA).unwrap();
            node.shape = TileTransitionShape::Reshape { cached_dest: false };
            node.set_border_visible(true).unwrap();
            node.start_pose = from;
            node.current_pose = from;
            node.end_pose = to;
            node.source_frame = from.rect;

            let mut timeline = MotionTimeline::with_capacity(1);
            timeline.set_motion(MotionSection {
                compositor_slides: true,
                window_easing: easing,
                reflow_or_swap_ms: 280,
                ..MotionSection::DEFAULT
            });
            timeline.start_or_retarget(
                1,
                0,
                TransitionKind::ReflowOrSwap,
                &[TrackTarget {
                    window: node.window,
                    start: from,
                    end: to,
                    native_scale: true,
                }],
            );
            let timing = timeline.track_resize_timing(node.window).unwrap();
            let begin = win_sched::begin_qpc_at(&device, Instant::now(), 0).unwrap();
            node.commit_gpu_animations(&device, area, from, to, timing, begin)
                .unwrap();

            let delay = timing.reshape_cut_delay_ns();
            assert!((timing.sample(delay as f64 / timing.duration_ns as f64) - 0.5).abs() < 0.0001);
            let cut = timing.start_ns + delay;
            node.source_content_size = (from.rect.width, from.rect.height);
            node.schedule_reshape(
                &device,
                Rc::new(node.backdrop_surface.clone()),
                (to.rect.width, to.rect.height),
                timing,
                begin,
            )
            .unwrap();
            node.last_composed_ns = Some(cut - 1);
            assert!(node.before_reshape_cut(cut + 1));
            assert_eq!(
                node.source_content_size,
                (from.rect.width, from.rect.height)
            );
            node.last_composed_ns = Some(cut);
            assert!(!node.before_reshape_cut(cut + 1));

            // Verify X, Y, width, and height share identical normalized progress at every knot.
            for i in 0..ANIMATION_SEGMENTS {
                let (ox, cx) = cubic_segment(
                    timing,
                    (from.rect.x - area.x) as f32,
                    (to.rect.x - area.x) as f32,
                    i,
                );
                let (oy, cy) = cubic_segment(
                    timing,
                    (from.rect.y - area.y) as f32,
                    (to.rect.y - area.y) as f32,
                    i,
                );
                let (ow, cw) =
                    cubic_segment(timing, from.rect.width as f32, to.rect.width as f32, i);
                let (oh, ch) =
                    cubic_segment(timing, from.rect.height as f32, to.rect.height as f32, i);
                assert_eq!(ox, oy);
                assert_eq!(ox, ow);
                assert_eq!(ox, oh);
                let px =
                    (cx[0] - (from.rect.x - area.x) as f32) / ((to.rect.x - from.rect.x) as f32);
                let py =
                    (cy[0] - (from.rect.y - area.y) as f32) / ((to.rect.y - from.rect.y) as f32);
                let pw =
                    (cw[0] - from.rect.width as f32) / ((to.rect.width - from.rect.width) as f32);
                let ph = (ch[0] - from.rect.height as f32)
                    / ((to.rect.height - from.rect.height) as f32);
                assert!(
                    (px - py).abs() < 1e-4,
                    "{easing:?} seg {i}: px={px} py={py}"
                );
                assert!(
                    (px - pw).abs() < 1e-4,
                    "{easing:?} seg {i}: px={px} pw={pw}"
                );
                assert!(
                    (px - ph).abs() < 1e-4,
                    "{easing:?} seg {i}: px={px} ph={ph}"
                );
            }
        }
    }

    #[test]
    fn configure_layers_keeps_live_in_reserve_while_frozen_or_cached_pixels_own_the_tile() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node =
            WindowNode::new(WindowId(1), &gpu, &device, 0.0, DEFAULT_BACKDROP_BGRA).unwrap();
        let rect = Rect::new(0, 0, 64, 64);
        let frozen = StillSource::DwmFrozen {
            visual: unsafe { device.CreateVisual() }.unwrap(),
            _thumb: SharedThumbHandle(0),
        };
        let cached = StillSource::GpuSurface(Rc::new(node.backdrop_surface.clone()));
        for (shape, content, backing, expected) in [
            (
                TileTransitionShape::Shrink,
                AuthoritativeContent::SourceSnapshot,
                Some(frozen),
                AuthoritativeContent::SourceSnapshot,
            ),
            (
                TileTransitionShape::ConstantSize,
                AuthoritativeContent::CachedDestination,
                Some(cached),
                AuthoritativeContent::CachedDestination,
            ),
            (
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                },
                AuthoritativeContent::None,
                None,
                AuthoritativeContent::None,
            ),
            (
                TileTransitionShape::Shrink,
                AuthoritativeContent::None,
                None,
                AuthoritativeContent::LiveWindow,
            ),
        ] {
            node.shape = shape;
            let live = LiveThumbVisual {
                hwnd: 1,
                visual: unsafe { device.CreateVisual() }.unwrap(),
                _thumb: SharedThumbHandle(0),
                origin: (0, 0),
            };
            node.configure_layers(
                &gpu,
                &device,
                content,
                backing,
                (64, 64),
                96,
                96,
                true,
                Some(live),
                None,
                None,
                DEFAULT_BACKDROP_BGRA,
                false,
                rect,
                Pose::opaque(rect),
                Pose::opaque(rect),
                rect,
            )
            .unwrap();
            assert_eq!(node.authoritative, expected);
            assert!(node.live.is_some());
            assert_eq!(
                node.has_source_backing(),
                content != AuthoritativeContent::None
            );
            if content == AuthoritativeContent::CachedDestination {
                assert!(node.has_validated_source_backing());
                assert!(matches!(
                    node.detached_thumbnail,
                    Some(StillSource::DwmFrozen { .. })
                ));
            }
        }
    }

    #[test]
    fn cold_shrink_binds_live_content_without_reusing_a_stale_surface() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node =
            WindowNode::new(WindowId(1), &gpu, &device, 0.0, DEFAULT_BACKDROP_BGRA).unwrap();
        let begin = win_sched::begin_qpc_at(&device, Instant::now(), 0).unwrap();
        assert!(
            node.schedule_shrink_cut(&device, begin, 180_000_000, None)
                .is_err()
        );
        node.live = Some(LiveThumbVisual {
            hwnd: 1,
            visual: unsafe { device.CreateVisual() }.unwrap(),
            _thumb: SharedThumbHandle(0),
            origin: (0, 0),
        });
        node.schedule_shrink_cut(&device, begin, 180_000_000, None)
            .unwrap();
        assert_eq!(node.authoritative, AuthoritativeContent::LiveWindow);
        assert!(node.validated_surface.is_none());
        let split = Rect::new(1494, 32, 1354, 1736);
        let full = Rect::new(119, 32, 2729, 1736);
        node.configure_layers(
            &gpu,
            &device,
            AuthoritativeContent::CachedDestination,
            Some(StillSource::GpuSurface(Rc::new(
                node.backdrop_surface.clone(),
            ))),
            (full.width, full.height),
            168,
            168,
            true,
            None,
            None,
            None,
            DEFAULT_BACKDROP_BGRA,
            false,
            full,
            Pose::opaque(split),
            Pose::opaque(full),
            split,
        )
        .unwrap();
        assert!(node.live.is_none());
        assert!(node.detached_live.is_some());
        node.reset_to_idle();
        assert!(node.detached_live.is_none());
        assert!(node.live.is_none());
        assert_eq!(node.authoritative, AuthoritativeContent::None);
    }

    #[test]
    fn workspace_shrink_can_return_its_original_thumbnail_once() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node =
            WindowNode::new(WindowId(1), &gpu, &device, 0.0, DEFAULT_BACKDROP_BGRA).unwrap();
        node.shape = TileTransitionShape::Shrink;
        for replaced in [false, true] {
            node.source_backing = Some(StillSource::DwmFrozen {
                visual: unsafe { device.CreateVisual() }.unwrap(),
                _thumb: SharedThumbHandle(0),
            });
            if replaced {
                node.detach_source();
            }
            assert!(matches!(
                node.take_departing_thumbnail(),
                Some(StillSource::DwmFrozen { .. })
            ));
            assert!(node.take_departing_thumbnail().is_none());
        }
    }

    #[test]
    fn frozen_thumbnail_outlives_replacement_without_becoming_a_retarget_source() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;

        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node =
            WindowNode::new(WindowId(1), &gpu, &device, 0.0, DEFAULT_BACKDROP_BGRA).unwrap();
        let visual = unsafe { device.CreateVisual() }.unwrap();
        unsafe { node.source_layer.AddVisual(&visual, false, None) }.unwrap();
        node.source_backing = Some(StillSource::DwmFrozen {
            visual,
            _thumb: SharedThumbHandle(0),
        });
        let surface = Rc::new(node.backdrop_surface.clone());
        for _ in 0..2 {
            node.present_validated_gpu_surface(surface.clone(), (1, 1))
                .unwrap();
            assert!(!node.has_source_backing());
            assert!(node.detached_thumbnail.is_some());
        }
        node.reset_to_idle();
        assert!(node.detached_thumbnail.is_none());
        node.source_backing = Some(StillSource::GpuSurface(surface.clone()));
        node.present_validated_gpu_surface(surface.clone(), (1, 1))
            .unwrap();
        assert_eq!(Rc::strong_count(&surface), 2);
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

    fn fill_1x1_surface(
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

    #[test]
    fn shrink_landing_keeps_a_complete_layout_over_a_newer_cropped_frame() {
        use crate::render::compositor::handoff::TileTransitionShape;

        let wide = TestImage::render_app_layout(320, 120, false);
        let narrow = TestImage::render_app_layout(160, 120, false);
        let shrink = TileTransitionShape::Shrink;
        let start = plan_initial_authoritative_content(shrink, true, true, true);
        assert_eq!(start.content, AuthoritativeContent::SourceSnapshot);
        let button = [40, 40, 240, 255];
        let cropped = TestImage::composite_single_authoritative(
            start,
            160,
            120,
            [0; 4],
            Some(&wide),
            None,
            None,
        );
        assert_eq!(cropped.count_color_components(button), 0);

        let (kind, image) = shrink_landing(shrink, Some(&cropped), || Some(&narrow)).unwrap();
        assert_eq!(kind, AuthoritativeContent::CachedDestination);
        assert_eq!(image.count_color_components(button), 1);
        let (kind, image) = shrink_landing(shrink, Some(&narrow), || None).unwrap();
        assert_eq!(kind, AuthoritativeContent::ValidatedDestination);
        assert_eq!(image.count_color_components(button), 1);
        assert!(shrink_landing::<&TestImage>(shrink, None, || None).is_none());
        assert!(
            shrink_landing(TileTransitionShape::ConstantSize, None, || Some(&narrow)).is_none()
        );
    }

    #[test]
    fn single_authoritative_invariant_holds_for_every_shape_and_phase() {
        use crate::render::compositor::handoff::TileTransitionShape;

        let shapes = [
            TileTransitionShape::ConstantSize,
            TileTransitionShape::PopIn,
            TileTransitionShape::PopOut,
            TileTransitionShape::MonitorLeave,
            TileTransitionShape::MonitorEnter { cached_dest: false },
            TileTransitionShape::MonitorEnter { cached_dest: true },
            TileTransitionShape::Shrink,
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            },
            TileTransitionShape::Grow {
                cached_dest: true,
                is_divider: false,
            },
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: true,
            },
            TileTransitionShape::Reshape { cached_dest: false },
            TileTransitionShape::Reshape { cached_dest: true },
        ];

        for shape in shapes {
            for cached in [false, true] {
                for has_src in [false, true] {
                    for has_live in [false, true] {
                        let plan =
                            plan_initial_authoritative_content(shape, cached, has_src, has_live);
                        assert!(
                            plan.visible_layout_layers() <= 1,
                            "shape={shape:?} cached={cached} violated single-authoritative invariant: {plan:?}"
                        );
                    }
                }
            }
            for in_wait in [false, true] {
                if let Some(repl) = plan_atomic_destination_replacement(shape, in_wait) {
                    assert_eq!(
                        repl.visible_layout_layers(),
                        1,
                        "atomic replacement must display exactly 1 authoritative layout: {repl:?}"
                    );
                    assert!(repl.attach_validated_layer);
                    assert!(!repl.attach_source_layer);
                    assert!(!repl.attach_live_layer);
                }
            }
        }
    }

    #[test]
    fn popout_plan_requires_a_retained_source_snapshot() {
        use crate::render::compositor::handoff::TileTransitionShape;

        let with_source =
            plan_initial_authoritative_content(TileTransitionShape::PopOut, true, true, true);
        assert_eq!(with_source.content, AuthoritativeContent::SourceSnapshot);
        assert!(with_source.attach_source_layer);
        assert!(!with_source.attach_live_layer);
        assert!(!with_source.attach_validated_layer);
        assert!(!with_source.show_backdrop_bands);
        assert!(with_source.source_covers_end);
        assert_eq!(with_source.visible_layout_layers(), 1);

        let cold =
            plan_initial_authoritative_content(TileTransitionShape::PopOut, true, false, true);
        assert_eq!(cold.content, AuthoritativeContent::None);
        assert_eq!(cold.visible_layout_layers(), 0);
    }

    #[derive(Clone)]
    struct TestImage {
        w: usize,
        h: usize,
        pixels: Vec<[u8; 4]>,
    }

    impl TestImage {
        fn filled(w: usize, h: usize, bg: [u8; 4]) -> Self {
            Self {
                w,
                h,
                pixels: vec![bg; w * h],
            }
        }

        fn fill_rect(&mut self, x0: usize, y0: usize, x1: usize, y1: usize, color: [u8; 4]) {
            for y in y0.min(self.h)..y1.min(self.h) {
                for x in x0.min(self.w)..x1.min(self.w) {
                    self.pixels[y * self.w + x] = color;
                }
            }
        }

        fn render_app_layout(w: usize, h: usize, stale_banner: bool) -> Self {
            let bg = [18, 16, 22, 255];
            let sidebar = [34, 30, 40, 255];
            let red_btn = [40, 40, 240, 255]; // BGRA bright red right-aligned control
            let blue_input = [235, 130, 50, 255]; // BGRA centered input box
            let green_badge = [80, 220, 40, 255]; // BGRA bottom-aligned status badge
            let yellow_stale = [40, 230, 240, 255]; // BGRA distinct stale Tab A banner
            let divider = [90, 90, 105, 255];

            let mut img = Self::filled(w, h, bg);
            // Fixed-width responsive sidebar (always 24 px wide regardless of window width)
            img.fill_rect(0, 0, 24, h, sidebar);
            // Split-view internal divider halfway across content area
            let content_mid = 24 + (w.saturating_sub(24)) / 2;
            img.fill_rect(
                content_mid,
                8,
                content_mid + 2,
                h.saturating_sub(20),
                divider,
            );
            // Centered input box at bottom
            let in_x0 = (content_mid.saturating_sub(18)).max(28);
            let in_x1 = (in_x0 + 36).min(w.saturating_sub(18));
            img.fill_rect(
                in_x0,
                h.saturating_sub(18),
                in_x1,
                h.saturating_sub(8),
                blue_input,
            );
            // Right-aligned red action button
            img.fill_rect(
                w.saturating_sub(14),
                h.saturating_sub(16),
                w.saturating_sub(4),
                h.saturating_sub(6),
                red_btn,
            );
            // Bottom-aligned centered status badge
            let b_x0 = (content_mid.saturating_sub(5)).max(28);
            img.fill_rect(
                b_x0,
                h.saturating_sub(6),
                b_x0 + 10,
                h.saturating_sub(1),
                green_badge,
            );
            if stale_banner {
                img.fill_rect(30, 4, w.saturating_sub(10), 12, yellow_stale);
            }
            img
        }

        fn composite_single_authoritative(
            plan: AuthoritativeLayerPlan,
            clip_w: usize,
            clip_h: usize,
            backdrop: [u8; 4],
            source: Option<&TestImage>,
            cached_dest: Option<&TestImage>,
            validated: Option<&TestImage>,
        ) -> Self {
            assert!(plan.visible_layout_layers() <= 1);
            let mut out = Self::filled(clip_w, clip_h, backdrop);
            let active = match plan.content {
                AuthoritativeContent::CachedDestination => cached_dest,
                AuthoritativeContent::SourceSnapshot => source,
                AuthoritativeContent::ValidatedDestination => validated,
                AuthoritativeContent::LiveWindow | AuthoritativeContent::None => None,
            };
            if let Some(tex) = active {
                for y in 0..clip_h.min(tex.h) {
                    for x in 0..clip_w.min(tex.w) {
                        out.pixels[y * clip_w + x] = tex.pixels[y * tex.w + x];
                    }
                }
            }
            out
        }

        /// Counts distinct connected components matching `target` color (4-neighbor flood fill).
        fn count_color_components(&self, target: [u8; 4]) -> usize {
            let mut seen = vec![false; self.w * self.h];
            let mut comps = 0usize;
            let mut stack = Vec::new();
            for y in 0..self.h {
                for x in 0..self.w {
                    let idx = y * self.w + x;
                    if seen[idx] || self.pixels[idx] != target {
                        continue;
                    }
                    comps += 1;
                    seen[idx] = true;
                    stack.push((x, y));
                    while let Some((cx, cy)) = stack.pop() {
                        for (nx, ny) in [
                            (cx.wrapping_sub(1), cy),
                            (cx + 1, cy),
                            (cx, cy.wrapping_sub(1)),
                            (cx, cy + 1),
                        ] {
                            if nx < self.w && ny < self.h {
                                let nidx = ny * self.w + nx;
                                if !seen[nidx] && self.pixels[nidx] == target {
                                    seen[nidx] = true;
                                    stack.push((nx, ny));
                                }
                            }
                        }
                    }
                }
            }
            comps
        }

        fn sidebar_right_edge(&self, sidebar_color: [u8; 4]) -> usize {
            let mid_y = self.h / 2;
            let mut edge = 0;
            for x in 0..self.w {
                if self.pixels[mid_y * self.w + x] == sidebar_color {
                    edge = x + 1;
                } else {
                    break;
                }
            }
            edge
        }
    }

    #[test]
    fn pixel_compositor_never_duplicates_right_aligned_button_bottom_button_or_centered_input() {
        use crate::render::compositor::handoff::TileTransitionShape;

        let backdrop = [18, 16, 22, 255];
        let sidebar = [34, 30, 40, 255];
        let red_btn = [40, 40, 240, 255];
        let blue_input = [235, 130, 50, 255];
        let green_badge = [80, 220, 40, 255];
        let yellow_stale = [40, 230, 240, 255];

        let narrow = TestImage::render_app_layout(160, 120, false);
        let wide = TestImage::render_app_layout(320, 120, false);
        let tall = TestImage::render_app_layout(160, 240, false);
        let row = TestImage::render_app_layout(320, 60, false);
        let stale_wide = TestImage::render_app_layout(320, 120, true);

        // 1. Warm horizontal Grow (narrow 160x120 -> wide 320x120): right-aligned red button,
        //    centered blue input box, and bottom green badge must NEVER appear twice!
        let warm_grow = plan_initial_authoritative_content(
            TileTransitionShape::Grow {
                cached_dest: true,
                is_divider: false,
            },
            true,
            true,
            true,
        );
        assert_eq!(warm_grow.content, AuthoritativeContent::CachedDestination);
        for clip_w in [160usize, 200, 260, 320] {
            let frame = TestImage::composite_single_authoritative(
                warm_grow,
                clip_w,
                120,
                backdrop,
                Some(&narrow),
                Some(&wide),
                None,
            );
            assert!(
                frame.count_color_components(red_btn) <= 1,
                "duplicate red button at clip_w={clip_w}"
            );
            assert!(
                frame.count_color_components(blue_input) <= 1,
                "duplicate centered input at clip_w={clip_w}"
            );
            assert!(
                frame.count_color_components(green_badge) <= 1,
                "duplicate bottom badge at clip_w={clip_w}"
            );
            assert_eq!(
                frame.sidebar_right_edge(sidebar),
                24,
                "sidebar width must stay strictly 1:1 (24 px)"
            );
            assert!(frame.pixels.iter().all(|p| p[3] == 255));
        }

        // 2. Vertical expansion / Portrait arrival (160x120 -> 160x240): bottom-aligned red
        //    control and green badge must NEVER appear in both middle and bottom!
        let warm_vert = plan_initial_authoritative_content(
            TileTransitionShape::MonitorEnter { cached_dest: true },
            true,
            true,
            true,
        );
        for clip_h in [120usize, 160, 200, 240] {
            let frame = TestImage::composite_single_authoritative(
                warm_vert,
                160,
                clip_h,
                backdrop,
                Some(&narrow),
                Some(&tall),
                None,
            );
            assert!(frame.count_color_components(red_btn) <= 1);
            assert!(frame.count_color_components(green_badge) <= 1);
            assert_eq!(frame.sidebar_right_edge(sidebar), 24);
        }

        // 3. Cold horizontal Grow + atomic provisional replacement during active movement
        //    (Compositing) and during WaitingForNativeFrame + final ValidatedDestination.
        let cold_shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        let cold_start = plan_initial_authoritative_content(cold_shape, false, true, true);
        assert_eq!(cold_start.content, AuthoritativeContent::SourceSnapshot);
        let f_cold = TestImage::composite_single_authoritative(
            cold_start,
            240,
            120,
            backdrop,
            Some(&narrow),
            Some(&stale_wide), // stale cache MUST NOT leak onto cold frame!
            None,
        );
        assert_eq!(f_cold.count_color_components(red_btn), 1);
        assert_eq!(f_cold.count_color_components(yellow_stale), 0);
        assert_eq!(f_cold.sidebar_right_edge(sidebar), 24);

        // Provisional arrives while sliding (`in_wait = false`) -> atomic replacement!
        let prov_plan =
            plan_atomic_destination_replacement(cold_shape, false).expect("provisional replaces");
        let f_prov = TestImage::composite_single_authoritative(
            prov_plan,
            280,
            120,
            backdrop,
            Some(&narrow),
            None,
            Some(&wide),
        );
        assert!(f_prov.count_color_components(red_btn) <= 1);
        assert_eq!(f_prov.count_color_components(blue_input), 1);
        assert_eq!(f_prov.sidebar_right_edge(sidebar), 24);

        // Final validated replaces provisional at full width -> exact 1 copy of every control!
        let val_plan =
            plan_atomic_destination_replacement(cold_shape, true).expect("validated replaces");
        let f_val = TestImage::composite_single_authoritative(
            val_plan,
            320,
            120,
            backdrop,
            Some(&narrow),
            None,
            Some(&wide),
        );
        assert_eq!(f_val.count_color_components(red_btn), 1);
        assert_eq!(f_val.count_color_components(blue_input), 1);
        assert_eq!(f_val.count_color_components(green_badge), 1);
        assert_eq!(f_val.sidebar_right_edge(sidebar), 24);

        // 4. Reshape (Columns 160x120 -> Rows 320x60) & Pure Shrink (320x120 -> 160x120)
        let reshape_plan = plan_initial_authoritative_content(
            TileTransitionShape::Reshape { cached_dest: true },
            true,
            true,
            true,
        );
        let f_row = TestImage::composite_single_authoritative(
            reshape_plan,
            320,
            60,
            backdrop,
            Some(&narrow),
            Some(&row),
            None,
        );
        assert_eq!(f_row.count_color_components(red_btn), 1);
        assert_eq!(f_row.sidebar_right_edge(sidebar), 24);

        // Pure shrink holds complete source until landed, then cuts atomically in wait state.
        assert!(plan_atomic_destination_replacement(TileTransitionShape::Shrink, false).is_none());
        assert!(plan_atomic_destination_replacement(TileTransitionShape::Shrink, true).is_some());
    }
}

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

use super::handoff::TileTransitionShape;

#[cfg(windows)]
mod layers;
#[cfg(test)]
mod tests;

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

/// The chosen layout determines the only application visual that can be attached.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AuthoritativeLayerPlan {
    pub content: AuthoritativeContent,
    pub show_backdrop_bands: bool,
    pub source_covers_end: bool,
}

impl AuthoritativeLayerPlan {
    fn initial(
        shape: TileTransitionShape,
        content: AuthoritativeContent,
        source_covers_end: bool,
    ) -> Self {
        Self {
            content,
            show_backdrop_bands: shape.exposes_new_pixels() || shape == TileTransitionShape::Shrink,
            source_covers_end,
        }
    }

    pub fn attach_source_layer(self) -> bool {
        matches!(
            self.content,
            AuthoritativeContent::SourceSnapshot | AuthoritativeContent::CachedDestination
        )
    }

    pub fn attach_live_layer(self) -> bool {
        self.content == AuthoritativeContent::LiveWindow
    }

    pub fn attach_validated_layer(self) -> bool {
        self.content == AuthoritativeContent::ValidatedDestination
    }

    pub fn visible_layout_layers(self) -> usize {
        usize::from(self.attach_source_layer())
            + usize::from(self.attach_live_layer())
            + usize::from(self.attach_validated_layer())
    }
}

/// Prefer live content on moves and pop-ins, a retained still on departure or
/// shrink, and a fresh destination on transitions that expose new pixels.
pub fn plan_initial_authoritative_content(
    shape: TileTransitionShape,
    has_fresh_cached_dest: bool,
    has_source_snapshot: bool,
    has_live_visual: bool,
) -> AuthoritativeLayerPlan {
    use AuthoritativeContent::{CachedDestination, LiveWindow, SourceSnapshot};
    use TileTransitionShape::{ConstantSize, MonitorLeave, PopIn, Shrink};

    let content = match shape {
        ConstantSize | PopIn if has_live_visual => LiveWindow,
        _ if shape.exposes_new_pixels() && has_fresh_cached_dest => CachedDestination,
        _ if has_source_snapshot => SourceSnapshot,
        MonitorLeave | Shrink if has_live_visual => LiveWindow,
        _ => AuthoritativeContent::None,
    };
    AuthoritativeLayerPlan::initial(
        shape,
        content,
        !shape.exposes_new_pixels() || content == CachedDestination,
    )
}

/// Computes the atomic single-authoritative replacement plan when a fresh validated or
/// provisional destination texture arrives (`0 ms` atomic cut — never stacks two layouts).
pub fn plan_atomic_destination_replacement(
    shape: TileTransitionShape,
    in_wait_state: bool,
) -> Option<AuthoritativeLayerPlan> {
    // Pure shrinks keep the complete wider source clipping smoothly until landed, then cut.
    if matches!(shape, TileTransitionShape::Shrink) && !in_wait_state {
        return None;
    }
    Some(AuthoritativeLayerPlan {
        content: AuthoritativeContent::ValidatedDestination,
        show_backdrop_bands: true,
        source_covers_end: true,
    })
}

/// Chromium can submit a crop of the wide layout at the new dimensions. Keep
/// the complete, current-epoch layout ahead of that unconfirmed capture.
#[cfg(any(windows, test))]
pub(super) fn shrink_landing<T>(
    shape: TileTransitionShape,
    staged: Option<T>,
    fresh_cache: impl FnOnce() -> Option<T>,
) -> Option<(AuthoritativeContent, T)> {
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
use {
    crate::layout::{Rect, WindowId},
    crate::render::compositor::handoff::HandoffPlan,
    crate::render::compositor::scheduler::{LocalTransferPath, win_sched},
    crate::render::compositor::state::{HandoffReason, WindowStateMachine},
    crate::render::compositor::validation::{
        ClientEngineHint, GRID_DIM, REFLOW_DIM, SafeEdgeBands, TransitionCategory,
    },
    crate::render::d3d11::D3d11Context,
    crate::timeline::{Pose, SlideTiming},
    std::rc::Rc,
    windows::Win32::Foundation::{E_FAIL, POINT},
    windows::Win32::Graphics::Direct3D11::{D3D11_BOX, ID3D11Texture2D},
    windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionDesktopDevice,
        IDCompositionEffectGroup, IDCompositionRectangleClip, IDCompositionScaleTransform,
        IDCompositionSurface, IDCompositionVisual2,
    },
    windows::Win32::Graphics::Dwm::DwmUnregisterThumbnail,
    windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    },
    windows::core::Result,
};

#[cfg(windows)]
/// Default neutral dark backdrop when no interior color has been sampled yet.
pub const DEFAULT_BACKDROP_BGRA: [u8; 4] = [24, 22, 28, 255];

#[cfg(windows)]
/// Owned DWM shared thumbnail handle unregistered cleanly on Drop.
pub struct SharedThumbHandle(pub isize);

#[cfg(windows)]
impl Drop for SharedThumbHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = unsafe { DwmUnregisterThumbnail(self.0) };
        }
    }
}

#[cfg(windows)]
/// Backing storage for a frozen or cached still layer.
pub enum StillSource {
    /// Immutable-while-displayed DirectComposition GPU surface from `GpuTexturePool`.
    GpuSurface(Rc<IDCompositionSurface>),
    /// Cold-start DWM frozen thumbnail fallback when no GPU snapshot exists yet.
    DwmFrozen {
        visual: IDCompositionVisual2,
        _thumb: SharedThumbHandle,
    },
}

#[cfg(windows)]
/// Live DWM shared thumbnail visual bound inside a node.
pub struct LiveThumbVisual {
    pub hwnd: isize,
    pub visual: IDCompositionVisual2,
    pub _thumb: SharedThumbHandle,
    pub origin: (i32, i32),
}

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(windows)]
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
    validated_surface: Option<Rc<IDCompositionSurface>>,
    pub staged_shrink: Option<(Rc<IDCompositionSurface>, (i32, i32))>,

    // Layer 5: Consistent rounded focused/unfocused border frame
    border: BorderFrameVisuals,
}

#[cfg(windows)]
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

    pub fn take_source_backing_for_exit(&mut self) -> Option<(StillSource, (i32, i32), u32, Rect)> {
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
}

#[cfg(windows)]
fn fill_band_surface(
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

#[cfg(windows)]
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

#[cfg(windows)]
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

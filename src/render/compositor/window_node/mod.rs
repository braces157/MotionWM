//! Persistent per-window DirectComposition visual node.
//!
//! Each `WindowNode` owns reusable COM visuals, transforms, clips, opacity
//! effects, GPU-sampled interior backdrop and safe uniform-band continuation
//! layers, cached destination backing, immutable displayed GPU snapshot
//! references, validated WGC GPU surface layer, and a copy of the border and the
//! shadow that Windows draws around the real window (`frame`).
//!
//! ## Native-Scale & Single-Authoritative-Content Principles
//! 1. Same-DPI window resizing NEVER stretches source UI textures non-uniformly:
//!    `compute_source_content_scale` returns `(1.0, 1.0)` on same-DPI transitions
//!    and strictly uniform `(dpi_ratio, dpi_ratio)` ONLY when `source_backing_dpi`
//!    differs from `target_dpi` (preventing double DPI scaling and aspect distortion).
//! 2. One image owns the tile (`AuthoritativeContent`). A newer image dissolves in
//!    over the one it replaces within `CONTENT_BLEND_NS`, then stands alone.
//! 3. Every image covers the whole tile at any size (`fitted`), so a transition
//!    never has to wait for the application to paint.

use super::handoff::TileTransitionShape;

pub mod content;
pub mod fitted;
pub mod frame;
pub mod glass;
#[cfg(windows)]
mod layers;
#[cfg(windows)]
pub mod place;
#[cfg(test)]
mod tests;

/// Which single visual representation currently owns a [`WindowNode`]'s content pixels.
///
/// One image owns the tile at a time. The image it replaces stays below only while
/// the new one dissolves in.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum AuthoritativeContent {
    None,
    /// Live DWM shared thumbnail (ConstantSize / PopIn / MonitorLeave).
    LiveWindow,
    /// Native-scale (or uniform-DPI) original source snapshot over Layer 0 backdrop bands.
    SourceSnapshot,
    /// Fresh, non-stale destination-sized texture inside the animated tile clip.
    CachedDestination,
    /// Freshly captured & GPU-validated destination frame (dissolves in over the prior layout).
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
            // A new live picture is empty in its first frames, and shows a color until then.
            show_backdrop_bands: shape.exposes_new_pixels()
                || shape == TileTransitionShape::Shrink
                || (shape == TileTransitionShape::PopIn
                    && matches!(
                        content,
                        AuthoritativeContent::None | AuthoritativeContent::LiveWindow
                    )),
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
    crate::render::compositor::scheduler::{
        LocalTransferPath,
        win_sched::{self, Begin, Fade},
    },
    crate::render::compositor::state::{HandoffReason, NodeEvent, WindowStateMachine},
    crate::render::compositor::validation::{
        ClientEngineHint, GRID_DIM, SafeEdgeBands, TransitionCategory,
    },
    crate::render::d3d11::D3d11Context,
    crate::timeline::{Pose, SlideTiming},
    fitted::{Fitted, FrozenBands, Picture},
    frame::{FrameLook, FrameSkins, WindowFrame},
    glass::{Backing, Glass, Hides, Passing, Veil},
    layers::WaitingFrame,
    place::Place,
    std::rc::Rc,
    windows::Win32::Foundation::{E_FAIL, POINT},
    windows::Win32::Graphics::Direct3D11::{D3D11_BOX, ID3D11Texture2D},
    windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_LAYER,
        IDCompositionDesktopDevice, IDCompositionEffectGroup, IDCompositionRectangleClip,
        IDCompositionScaleTransform, IDCompositionSurface, IDCompositionVisual2,
    },
    windows::Win32::Graphics::Dwm::DwmUnregisterThumbnail,
    windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM},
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
    GpuSurface(Rc<Picture>),
    /// The window as DWM last composed it, for tiles without a fresh GPU snapshot.
    DwmFrozen(FrozenBands),
}

#[cfg(windows)]
/// A picture of the app at the tile's new size.
pub struct SizedFrame {
    pub surface: Rc<Picture>,
    pub size: (i32, i32),
    /// Set for an earlier picture of this size, which never authorizes the handoff.
    pub earlier: Option<Earlier>,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Earlier {
    /// Nothing has happened in the app since.
    Current,
    /// The user has worked in the app since. The title was this one.
    Old { title: u64 },
}

#[cfg(windows)]
/// The image on screen when another command interrupts a transition.
pub struct CarriedStill {
    pub still: StillSource,
    pub size: (i32, i32),
    pub dpi: u32,
}

#[cfg(windows)]
/// The running edge animation. Images that arrive later join its clock.
#[derive(Copy, Clone)]
struct NodeMotion {
    from: Rect,
    to: Rect,
    timing: SlideTiming,
    begin: Begin,
}

#[cfg(windows)]
impl NodeMotion {
    fn progress_at(&self, now_ns: u64) -> f64 {
        let elapsed = now_ns.saturating_sub(self.timing.start_ns) as f64;
        let t = (elapsed / self.timing.duration_ns.max(1) as f64).min(1.0);
        self.timing.sample(t)
    }

    fn rect_at(&self, now_ns: u64) -> Rect {
        let (from, to) = (Pose::opaque(self.from), Pose::opaque(self.to));
        Pose::interpolate(from, to, self.progress_at(now_ns)).rect
    }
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
/// What is known about a window that has just opened.
#[derive(Copy, Clone, Default)]
pub struct Opening {
    /// The app had time to paint the size that the window opened with.
    pub had_page: bool,
    /// Until then, Windows zooms the window in, and a live picture of it would do that too.
    pub zoomed_ns: u64,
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
    pub opening: Opening,
    pub needs_snapshot_sync: bool,
    pub validated_ready_at_ns: Option<u64>,
    /// A picture of the new size has to wait until then, see [`Self::show_frame`].
    pub swap_after_ns: u64,
    waiting_frame: Option<WaitingFrame>,
    /// What the app has painted for a size that the tile only passes. See
    /// [`Self::show_passing_size`].
    passing: Option<(Rc<Picture>, (i32, i32))>,
    /// Shows an old picture of the new size, which the app replaces once it paints.
    pub shows_old_layout: bool,
    /// The newest frame of the app still shows its old page at the new size.
    pub page_is_old: bool,
    /// When the app got its new size. Taken by its first picture.
    pub placed_ns: Option<u64>,
    /// How opaque Windows draws the window before and after this motion, from 0 to 1.
    pub see_through: (f32, f32),
    /// Nothing shows through the window itself.
    pub is_opaque: bool,
    /// How opaque most of the window itself is.
    pub page_alpha: u8,
    /// The window floats above the tiles.
    pub is_on_top: bool,
    /// Dead PopOut node (closing window / hiding scratchpad) that should paint above normal tiles
    /// rather than fading underneath a moving focused tile.
    pub popout_above: bool,
    motion: Option<NodeMotion>,
    /// The motion that a new command interrupts. It stays on screen until the first
    /// commit of the new one.
    interrupted: Option<NodeMotion>,
    /// Height of the app's status bar, once its edges are known.
    pub(crate) edge_bars: fitted::SeenBars,
    /// When the image on screen finishes dissolving into a newer one.
    pub blend_until_ns: Option<u64>,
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
    /// Holds every picture of the app, cut to the tile.
    body: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    group_fade: Option<IDCompositionEffectGroup>,
    place: Place,
    /// A motion has used `clip`, `place` and those of the frame.
    has_moved: bool,

    // Layer 0: GPU interior-sampled solid backdrop + safe uniform-band continuation strips.
    // DWM leaves out all that lies below it, such as the wallpaper and other tiles. It cannot
    // know that for the live or frozen picture of a window above it.
    backdrop_visual: IDCompositionVisual2,
    backdrop_surface: IDCompositionSurface,
    right_bands_surface: IDCompositionSurface,
    bottom_bands_surface: IDCompositionSurface,
    backdrop_scale: IDCompositionScaleTransform,
    backdrop_bgra: [u8; 4],
    current_edge_bands: Option<SafeEdgeBands>,

    // Single authoritative pre-validation layout visual (EITHER SourceSnapshot OR
    // CachedDestination — NEVER stacked simultaneously with another UI layout!)
    source_layer: IDCompositionVisual2,
    source_scale: IDCompositionScaleTransform,
    source_image: Option<Fitted>,
    source_backing: Option<StillSource>,
    // Keeps replaced pixels alive while they are still fading out.
    detached_source: Option<StillSource>,
    fading_surface: Option<Rc<Picture>>,
    /// How the content moved in the picture that another command interrupts.
    carried: Option<fitted::Margins>,
    ways: content::Ways,
    pub source_content_size: (i32, i32),
    source_covers_end: bool,

    // Live DWM shared visual (only attached on ConstantSize/PopIn/Shrink reveal)
    live_slot: IDCompositionVisual2,
    pub live: Option<LiveThumbVisual>,
    /// The tile shows the window itself on top of its last picture.
    pub follows_window: bool,
    follow_slot: IDCompositionVisual2,
    detached_live: Option<LiveThumbVisual>,
    /// Windows may not have taken it off the screen yet.
    shows_detached_live: bool,
    /// Its live picture is empty until DWM has it, and nothing covers for that.
    pub has_new_live: bool,

    // Freshly validated, provisional or cached destination picture. It dissolves in
    // over `source_layer`.
    validated_layer: IDCompositionVisual2,
    validated_image: Option<Fitted>,
    validated_surface: Option<Rc<Picture>>,

    /// The shadow below the content and the border above it.
    frame: WindowFrame,
    /// How far the content stays inside the tile, below the border.
    clip_inset: f32,
    clip_radius: f32,
    /// Lies right below this tile while it passes over others.
    glass: Option<Glass>,
    needs_glass: bool,
    /// How much of them it hides, from the start to the end of the motion.
    hides_below: (f32, f32),
    /// Where it lies over them on the way.
    veil: Veil,
    /// How strong its border and its shadow are, from the start to the end of the motion.
    framed: (f32, f32),
}

#[cfg(windows)]
impl WindowNode {
    pub fn new(
        window: WindowId,
        gpu: &D3d11Context,
        device: &IDCompositionDesktopDevice,
    ) -> Result<Self> {
        let group = unsafe { device.CreateVisual()? };
        let body = unsafe { device.CreateVisual()? };
        let clip = unsafe { device.CreateRectangleClip()? };
        let place = Place::new(device, &group)?;

        let backdrop_surface = unsafe {
            device.CreateSurface(1, 1, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_IGNORE)?
        };
        let right_bands_surface = unsafe {
            device.CreateSurface(
                1,
                GRID_DIM as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_IGNORE,
            )?
        };
        let bottom_bands_surface = unsafe {
            device.CreateSurface(
                GRID_DIM as u32,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_IGNORE,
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
        let source_scale = unsafe { device.CreateScaleTransform()? };

        let live_slot = unsafe { device.CreateVisual()? };
        let validated_layer = unsafe { device.CreateVisual()? };
        let follow_slot = unsafe { device.CreateVisual()? };

        let frame = WindowFrame::new(device)?;

        unsafe {
            clip.SetLeft2(0.0)?;
            clip.SetTop2(0.0)?;
            body.SetClip(&clip)?;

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

            // Deterministic back-to-front visual stack inside the clipped body.
            // The top layer owns the tile. The one below stays only while it fades out.
            body.AddVisual(&backdrop_visual, false, None)?;
            body.AddVisual(&source_layer, false, None)?;
            body.AddVisual(&live_slot, false, None)?;
            body.AddVisual(&validated_layer, false, None)?;
            body.AddVisual(frame.shared(), false, None)?;
            body.AddVisual(&follow_slot, false, None)?;
            // The shadow would shine through a window that fades layer by layer.
            group.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
            group.AddVisual(frame.shadow(), false, None)?;
            group.AddVisual(&body, false, None)?;
            group.AddVisual(frame.border(), false, None)?;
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
            opening: Opening::default(),
            needs_snapshot_sync: false,
            validated_ready_at_ns: None,
            swap_after_ns: 0,
            waiting_frame: None,
            passing: None,
            shows_old_layout: false,
            page_is_old: false,
            placed_ns: None,
            motion: None,
            interrupted: None,
            edge_bars: fitted::SeenBars::default(),
            blend_until_ns: None,
            validated_reason: None,
            has_validated_gpu_surface: false,
            authoritative: AuthoritativeContent::None,
            last_content_hash: None,
            attached_to_scene: false,
            group,
            body,
            clip,
            group_fade: None,
            place,
            has_moved: false,
            see_through: (1.0, 1.0),
            is_on_top: false,
            popout_above: false,
            is_opaque: false,
            page_alpha: u8::MAX,
            backdrop_visual,
            backdrop_surface,
            right_bands_surface,
            bottom_bands_surface,
            backdrop_scale,
            backdrop_bgra: DEFAULT_BACKDROP_BGRA,
            current_edge_bands: None,
            source_layer,
            source_scale,
            source_image: None,
            source_backing: None,
            detached_source: None,
            fading_surface: None,
            carried: None,
            ways: content::Ways::default(),
            source_content_size: (0, 0),
            source_covers_end: false,
            live_slot,
            live: None,
            follows_window: false,
            follow_slot,
            detached_live: None,
            shows_detached_live: false,
            has_new_live: false,
            validated_layer,
            validated_image: None,
            validated_surface: None,
            frame,
            clip_inset: 0.0,
            clip_radius: 0.0,
            glass: None,
            needs_glass: false,
            hides_below: (1.0, 1.0),
            veil: Veil::default(),
            framed: (1.0, 1.0),
        })
    }

    /// Gives the tile the border and the shadow of its window.
    pub fn set_frame(
        &mut self,
        gpu: &D3d11Context,
        device: &IDCompositionDesktopDevice,
        skins: &mut FrameSkins,
        look: FrameLook,
    ) -> Result<()> {
        self.frame.wear(gpu, device, skins, look)?;
        // The content ends below the middle of the border, so neither its corners nor
        // its soft edge stick out.
        self.clip_inset = look.inset_px();
        self.clip_radius = look.radius_px() - self.clip_inset;
        self.shape_clip()
    }

    fn shape_clip(&self) -> Result<()> {
        unsafe {
            self.clip.SetLeft2(self.clip_inset)?;
            self.clip.SetTop2(self.clip_inset)?;
        }
        apply_clip_radii(&self.clip, self.clip_radius)
    }

    /// Everything that a motion moves needs new objects for the next one, see [`Place`].
    fn renew_places(&mut self, device: &IDCompositionDesktopDevice) -> Result<()> {
        self.place = Place::new(device, &self.group)?;
        self.frame.renew(device)?;
        self.clip = unsafe { device.CreateRectangleClip()? };
        self.shape_clip()?;
        unsafe { self.body.SetClip(&self.clip) }
    }

    /// Its first picture tells that one sees through the window.
    pub fn cut_shadow(
        &mut self,
        gpu: &D3d11Context,
        device: &IDCompositionDesktopDevice,
        skins: &mut FrameSkins,
    ) -> Result<()> {
        let Some(look) = self.frame.look().filter(|look| !look.is_glass) else {
            return Ok(());
        };
        let is_glass = true;
        self.frame
            .wear(gpu, device, skins, FrameLook { is_glass, ..look })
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
            self.current_edge_bands = Some(bands);
            return Ok(true);
        }
        Ok(false)
    }

    /// Clears dynamic transition bindings when returning cleanly to `Idle`,
    /// releasing displayed surface refs back to `GpuTexturePool` while keeping
    /// all persistent COM visuals allocated for instant reuse.
    pub fn reset_to_idle(&mut self) {
        unsafe {
            let _ = self.source_layer.RemoveAllVisuals();
            let _ = self.source_layer.SetEffect(None);
            let _ = self.source_scale.SetScaleX2(1.0);
            let _ = self.source_scale.SetScaleY2(1.0);
            let _ = self.live_slot.RemoveAllVisuals();
            let _ = self.live_slot.SetEffect(None);
            let _ = self.follow_slot.RemoveAllVisuals();
            let _ = self.validated_layer.RemoveAllVisuals();
            let _ = self.validated_layer.SetEffect(None);
            let _ = self.group.SetEffect(None);
        }
        self.group_fade = None;
        self.source_image = None;
        self.validated_image = None;
        self.source_backing = None;
        self.detached_source = None;
        self.fading_surface = None;
        self.live = None;
        self.follows_window = false;
        self.detached_live = None;
        self.validated_surface = None;
        self.plan = None;
        self.local_path = None;
        self.popout_above = false;
        self.needs_snapshot_sync = false;
        self.validated_ready_at_ns = None;
        self.swap_after_ns = 0;
        self.waiting_frame = None;
        self.passing = None;
        self.shows_old_layout = false;
        self.page_is_old = false;
        self.placed_ns = None;
        self.validated_reason = None;
        self.motion = None;
        self.interrupted = None;
        self.blend_until_ns = None;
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
        self.opening = Opening::default();
    }

    /// The tile of a new window that shows only the app's color, because the app has not
    /// painted this size yet.
    pub fn is_bare(&self) -> bool {
        self.shape == TileTransitionShape::PopIn && self.authoritative == AuthoritativeContent::None
    }

    pub fn has_source_backing(&self) -> bool {
        self.source_backing.is_some()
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
        } else if self.shape == TileTransitionShape::Shrink
            && self.source_backing.is_none()
            && matches!(self.detached_source, Some(StillSource::DwmFrozen(_)))
        {
            self.detached_source.take()
        } else {
            None
        }
    }

    /// Extends a running wait so the new picture finishes dissolving in.
    pub(crate) fn keep_until_blended(&mut self, generation: u64) {
        let Some(end) = self.blend_until_ns else {
            return;
        };
        let mut deadline_ns = end;
        if let Some(plan) = &mut self.plan {
            deadline_ns = deadline_ns.saturating_add(plan.present_grace_ns);
            if plan.wait_reason.is_some() {
                // An app that never stops painting must not hold the overlay forever.
                let more = deadline_ns.saturating_sub(plan.hard_deadline_ns);
                let more = more.min(plan.extension_ns);
                plan.extension_ns -= more;
                plan.hard_deadline_ns += more;
                deadline_ns = deadline_ns.min(plan.hard_deadline_ns);
            }
        }
        self.sm.apply(NodeEvent::ExtendWaitDeadline {
            generation,
            min_deadline_ns: deadline_ns,
        });
    }

    /// Takes the image on screen. The window behind it may not have painted the
    /// interrupted size yet, so a new picture of it could be half black.
    pub fn take_visible_still(&mut self) -> Option<CarriedStill> {
        let shown = self.validated_image.as_ref().or(self.source_image.as_ref());
        self.carried = shown.map(Fitted::margins);
        let (still, dpi) = match self.authoritative {
            AuthoritativeContent::SourceSnapshot => {
                (self.source_backing.take()?, self.source_backing_dpi)
            }
            AuthoritativeContent::CachedDestination
            | AuthoritativeContent::ValidatedDestination => {
                match self.validated_surface.take().map(StillSource::GpuSurface) {
                    Some(still) => (still, self.target_dpi),
                    None => (self.source_backing.take()?, self.source_backing_dpi),
                }
            }
            AuthoritativeContent::LiveWindow | AuthoritativeContent::None => return None,
        };
        Some(CarriedStill {
            still,
            size: self.source_content_size,
            dpi,
        })
    }

    fn detach_source(&mut self) {
        // DwmUnregisterThumbnail takes effect at once, ahead of the pending DComp
        // commit, and the pool may reuse a released surface. Keep the replaced
        // pixels until reset, even if several frames follow before the stage hides.
        if let Some(source) = self.source_backing.take() {
            self.detached_source = Some(source);
        }
    }

    pub fn is_showing_cached_destination(&self) -> bool {
        self.authoritative == AuthoritativeContent::CachedDestination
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
pub(in crate::render::compositor) fn fill_1x1_surface(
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

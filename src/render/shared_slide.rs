//! DirectComposition workspace slides and clipped window resize previews.
//! The normal timeline still owns redirection, deadlines and source lifetimes.

use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{E_FAIL, HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCompositionCreateDevice3,
    IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionEffectGroup,
    IDCompositionRectangleClip, IDCompositionScaleTransform, IDCompositionSurface,
    IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_VISIBLE, DwmUnregisterThumbnail,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
use windows::core::{HRESULT, IUnknown, Interface, PCSTR, Result, w};

use super::d3d11::D3d11Context;
use super::readiness::{HandoffPolicy, HandoffState, ProbeTarget, RedrawReady};
use crate::layout::{Rect, WindowId};
use crate::timeline::{MotionTimeline, Pose, SlideTiming, compute_desktop_background_crop};
use crate::win32::{PlatformBackend, Win32Backend};

// Private DWM ABI. See TFMain/{DwmThumbnailAPI.hpp,FlyoutAnimation.cpp,DXHelper.cpp} at
// https://github.com/ALTaleX531/TranslucentFlyouts/tree/017970cbac7b77758ab6217628912a8d551fcf7c/TFMain
type CreateShared = unsafe extern "system" fn(
    HWND,
    HWND,
    u32,
    *mut DWM_THUMBNAIL_PROPERTIES,
    *mut c_void,
    *mut *mut c_void,
    *mut isize,
) -> HRESULT;
const DWM_TNP_FREEZE: u32 = 0x0010_0000;
const DWM_TNP_ENABLE3D: u32 = 0x04000000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum ResizeKind {
    Live,
    Shrink,
    Reshape,
}

impl ResizeKind {
    fn between(from: Rect, to: Rect, motion: TileMotion) -> Self {
        if motion == TileMotion::Enter || (to.width >= from.width && to.height >= from.height) {
            Self::Live
        } else if to.width <= from.width && to.height <= from.height {
            Self::Shrink
        } else {
            Self::Reshape
        }
    }

    fn reuse(self, saved: Rect, frame: Rect, end: Rect, leaving: bool) -> bool {
        // On a reversal this display may already have the final image at
        // native resolution. Never enlarge a smaller snapshot to fill it.
        if !leaving && self == Self::Live {
            return saved.width == end.width && saved.height == end.height;
        }
        saved.max_boundary_delta(frame) <= 2 || (!leaving && saved.max_boundary_delta(end) <= 2)
    }

    fn handoff_policy(self) -> HandoffPolicy {
        match self {
            Self::Live => HandoffPolicy::Grow,
            Self::Reshape => HandoffPolicy::Reshape,
            Self::Shrink => HandoffPolicy::Shrink,
        }
    }
}

pub(super) struct SlideDevice {
    device: IDCompositionDesktopDevice,
    gpu: D3d11Context,
    create: CreateShared,
    origin: Instant,
}

struct Thumbnail(isize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScenePhase {
    /// DirectComposition animations committed on the GPU clock.
    Animating,
    /// Static per-tick fallback (when DComp animation commit failed or before `after_placement`).
    StaticFallback,
}

impl ScenePhase {
    pub(super) fn is_animating(&self) -> bool {
        matches!(self, Self::Animating)
    }
}

pub(super) struct ResizeScene {
    pub(super) generation: u64,
    pub(super) waiting_for_pixels: bool,
    pub(super) phase: ScenePhase,
    target: Rc<CompositionTarget>,
    root: IDCompositionVisual2,
    _wallpaper: Thumbnail,
    destination: HWND,
    area: Rect,
    tiles: HashMap<WindowId, ResizeTile>,
}

struct ResizeTile {
    group: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    backdrop: Option<ReshapeBackdrop>,
    still_parent: IDCompositionVisual2,
    edge_fills: Vec<EdgeFillVisual>,
    live_clip: Option<IDCompositionRectangleClip>,
    live_fade: Option<IDCompositionEffectGroup>,
    live_handoff: Option<HandoffState>,
    _live: Option<Thumbnail>,
    still: Option<Still>,
    cacheable_still: bool,
    fresh_still: bool,
    still_covers_end: bool,
    fade: Option<IDCompositionEffectGroup>,
    handoff: Option<HandoffState>,
    post_slide_hold: Option<PostSlideHold>,
    kind: ResizeKind,
    motion: TileMotion,
    start_alpha: u8,
    end_alpha: u8,
    source_frame: Rect,
    end_rect: Rect,
    group_fade: Option<IDCompositionEffectGroup>,
    popin_scale: Option<IDCompositionScaleTransform>,
}

impl ResizeTile {
    fn handoff_policy(&self) -> HandoffPolicy {
        tile_handoff_policy(self.kind, self.still_covers_end)
    }
}

fn still_covers_end_rect(still_frame: Rect, end_rect: Rect) -> bool {
    still_frame.width.abs_diff(end_rect.width) <= 2
        && still_frame.height.abs_diff(end_rect.height) <= 2
}

fn tile_handoff_policy(kind: ResizeKind, still_covers_end: bool) -> HandoffPolicy {
    match kind {
        ResizeKind::Live if still_covers_end => HandoffPolicy::GrowCached,
        other => other.handoff_policy(),
    }
}

/// Returns whether a tile's frozen `still` is stacked behind `_live` so usable
/// previous window content remains visible without drawing an interior DWM
/// border over the expanding live surface.
fn still_behind_live(kind: ResizeKind, still_covers_end: bool) -> bool {
    matches!(kind, ResizeKind::Reshape) || (kind == ResizeKind::Live && !still_covers_end)
}

const DEFAULT_RESHAPE_BACKDROP_BGRA: [u8; 4] = [30, 30, 30, 255];
const RESHAPE_BORDER_INSET_PX: i32 = 2;
/// Inset inside the window's extended frame so edge-fill strips never sample
/// the 1–2 px DWM active/inactive border (at 100%–175% DPI).
const EDGE_FILL_INSET_PX: i32 = 3;
const EDGE_FILL_STRIP_PX: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EdgeStripSpec {
    /// Crop inside the window's extended frame `(0, 0, frame.width, frame.height)`.
    source: Rect,
    stretch_x: bool,
    stretch_y: bool,
}

struct EdgeFillVisual {
    scale: IDCompositionScaleTransform,
    spec: EdgeStripSpec,
    _image: Thumbnail,
}

impl EdgeFillVisual {
    fn update_scale(&self, target_w: i32, target_h: i32) -> Result<()> {
        let sx = if self.spec.stretch_x {
            (target_w - self.spec.source.x).max(self.spec.source.width) as f32
                / self.spec.source.width.max(1) as f32
        } else {
            1.0
        };
        let sy = if self.spec.stretch_y {
            (target_h - self.spec.source.y).max(self.spec.source.height) as f32
                / self.spec.source.height.max(1) as f32
        } else {
            1.0
        };
        unsafe {
            self.scale.SetScaleX2(sx)?;
            self.scale.SetScaleY2(sy)?;
        }
        Ok(())
    }
}

/// Computes `(right, bottom, corner)` edge-clamped frozen strips from `frame`
/// that extend the window's exact per-row/per-column edge colors across any
/// growing axis while `_live` waits for an app (e.g. Electron) to repaint.
fn compute_edge_fill_strips(
    frame: Rect,
    target_w: i32,
    target_h: i32,
) -> (
    Option<EdgeStripSpec>,
    Option<EdgeStripSpec>,
    Option<EdgeStripSpec>,
) {
    let min_span = EDGE_FILL_INSET_PX + EDGE_FILL_STRIP_PX;
    let grow_x = target_w > frame.width && frame.width > min_span && frame.height > 0;
    let grow_y = target_h > frame.height && frame.height > min_span && frame.width > 0;
    let rx = frame.width - min_span;
    let by = frame.height - min_span;

    let right = grow_x.then_some(EdgeStripSpec {
        source: Rect::new(rx, 0, EDGE_FILL_STRIP_PX, frame.height),
        stretch_x: true,
        stretch_y: false,
    });
    let bottom = grow_y.then_some(EdgeStripSpec {
        source: Rect::new(0, by, frame.width, EDGE_FILL_STRIP_PX),
        stretch_x: false,
        stretch_y: true,
    });
    let corner = (grow_x && grow_y).then_some(EdgeStripSpec {
        source: Rect::new(rx, by, EDGE_FILL_STRIP_PX, EDGE_FILL_STRIP_PX),
        stretch_x: true,
        stretch_y: true,
    });
    (right, bottom, corner)
}

/// Returns `(right, bottom)` clip bounds for the frozen `still` when stacked
/// with edge-fill strips on growing axes, hiding `still`'s old DWM border on
/// any growing edge so it joins the edge fill with no interior line.
fn still_growing_edge_clip(frame: Rect, target_w: i32, target_h: i32) -> Option<(i32, i32)> {
    let min_span = EDGE_FILL_INSET_PX + EDGE_FILL_STRIP_PX;
    let grow_x = target_w > frame.width && frame.width > min_span;
    let grow_y = target_h > frame.height && frame.height > min_span;
    if !grow_x && !grow_y {
        return None;
    }
    let right = if grow_x {
        frame.width - EDGE_FILL_INSET_PX
    } else {
        frame.width
    };
    let bottom = if grow_y {
        frame.height - EDGE_FILL_INSET_PX
    } else {
        frame.height
    };
    Some((right, bottom))
}

/// Returns the `(right, bottom)` clip bounds for `_live` during a `Reshape`
/// transition. Any shrinking axis (`from > to`) is inset by 2 px so `_live`'s
/// DWM border does not draw an interior line across the solid backdrop while
/// `tile.clip` exceeds `to`.
fn reshape_live_clip_inset(from: Rect, to: Rect) -> (i32, i32) {
    let right = if from.width > to.width {
        (to.width - RESHAPE_BORDER_INSET_PX).max(1)
    } else {
        to.width.max(1)
    };
    let bottom = if from.height > to.height {
        (to.height - RESHAPE_BORDER_INSET_PX).max(1)
    } else {
        to.height.max(1)
    };
    (right, bottom)
}

/// Returns `(hold_s, dur_s, slope)` for restoring a `Reshape` shrinking edge
/// from `inset` back to `final_edge` over `0.90*dur..1.0*dur`.
fn reshape_edge_restore_ramp(
    duration_ns: u64,
    inset: i32,
    final_edge: i32,
) -> Option<(f64, f64, f32)> {
    if duration_ns == 0 || inset == final_edge {
        return None;
    }
    let dur_s = duration_ns as f64 / 1e9;
    let hold_s = dur_s * 0.90;
    let restore_s = dur_s - hold_s;
    if hold_s <= 0.0 || restore_s <= 0.0 {
        return None;
    }
    Some((
        hold_s,
        dur_s,
        ((final_edge - inset) as f64 / restore_s) as f32,
    ))
}

/// Returns `(hold_s, dur_s, slope)` for a DirectComposition `Shrink` still
/// opacity ramp: `1.0` across `0..0.86*dur`, then linear `1.0 -> 0.0` across
/// `0.86*dur..1.0*dur`.
fn shrink_opacity_ramp(duration_ns: u64) -> Option<(f64, f64, f32)> {
    if duration_ns == 0 {
        return None;
    }
    let dur_s = duration_ns as f64 / 1e9;
    let hold_s = dur_s * 0.86;
    let fade_s = dur_s - hold_s;
    if hold_s <= 0.0 || fade_s <= 0.0 {
        return None;
    }
    Some((hold_s, dur_s, (-1.0 / fade_s) as f32))
}

const COLD_ENTER_MIN_HOLD_NS: u64 = 120 * 1_000_000;
const ENTER_PROBE_DELAY_NS: u64 = 180 * 1_000_000;
const ENTER_SIDEBAR_GRACE_NS: u64 = 130 * 1_000_000;
const ENTER_SETTLE_MAX_EXTRA_NS: u64 = 280 * 1_000_000;
const ENTER_HANDOFF_FADE_NS: u64 = 32 * 1_000_000;

/// Keeps a cached full-resolution cross-monitor `Enter` still parked cleanly at
/// its final resting position after the slide ends until WGC confirms Electron
/// finished painting the full layout + responsive sidebar, then crossfades out.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum PostSlideHold {
    WaitingForLive {
        slide_end_ns: u64,
        max_release_ns: u64,
        not_before_ns: u64,
    },
    SettlingLayout {
        release_at_ns: u64,
    },
    FadingOut {
        done_at_ns: u64,
    },
    Done,
}

impl PostSlideHold {
    fn new(start_ns: u64, duration_ns: u64) -> Self {
        let slide_end_ns = start_ns.saturating_add(duration_ns);
        let max_release_ns = slide_end_ns.saturating_add(ENTER_SETTLE_MAX_EXTRA_NS);
        let not_before_ns = start_ns
            .saturating_add(ENTER_PROBE_DELAY_NS)
            .min(slide_end_ns);
        Self::WaitingForLive {
            slide_end_ns,
            max_release_ns,
            not_before_ns,
        }
    }

    fn mark_ready(&mut self, now_ns: u64) {
        if let Self::WaitingForLive {
            slide_end_ns,
            max_release_ns,
            ..
        } = *self
        {
            let release_at_ns = now_ns
                .saturating_add(ENTER_SIDEBAR_GRACE_NS)
                .max(slide_end_ns)
                .min(max_release_ns);
            *self = Self::SettlingLayout { release_at_ns };
        }
    }

    fn poll(&mut self, now_ns: u64) -> Option<(u64, u64)> {
        match *self {
            Self::WaitingForLive { max_release_ns, .. } if now_ns >= max_release_ns => {
                *self = Self::FadingOut {
                    done_at_ns: now_ns.saturating_add(ENTER_HANDOFF_FADE_NS),
                };
                Some((now_ns, ENTER_HANDOFF_FADE_NS))
            }
            Self::SettlingLayout { release_at_ns } if now_ns >= release_at_ns => {
                *self = Self::FadingOut {
                    done_at_ns: now_ns.saturating_add(ENTER_HANDOFF_FADE_NS),
                };
                Some((now_ns, ENTER_HANDOFF_FADE_NS))
            }
            Self::FadingOut { done_at_ns } if now_ns >= done_at_ns => {
                *self = Self::Done;
                None
            }
            _ => None,
        }
    }

    fn is_active(&self) -> bool {
        !matches!(self, Self::Done)
    }

    fn probe_window(&self) -> Option<(u64, u64)> {
        match *self {
            Self::WaitingForLive {
                not_before_ns,
                max_release_ns,
                ..
            } => Some((not_before_ns, max_release_ns)),
            _ => None,
        }
    }
}

struct ReshapeBackdrop {
    surface: IDCompositionSurface,
    scale: IDCompositionScaleTransform,
    fade: IDCompositionEffectGroup,
    colored: bool,
}

fn fill_solid_surface_with(
    gpu: &D3d11Context,
    surface: &IDCompositionSurface,
    bgra: [u8; 4],
) -> Result<()> {
    let mut offset = POINT::default();
    let texture: ID3D11Texture2D = unsafe { surface.BeginDraw(None, &mut offset)? };
    let Ok(x) = u32::try_from(offset.x) else {
        let _ = unsafe { surface.EndDraw() };
        return Err(E_FAIL.into());
    };
    let Ok(y) = u32::try_from(offset.y) else {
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
    let pixel = [bgra[0], bgra[1], bgra[2], 255u8];
    unsafe {
        gpu.immediate_context().UpdateSubresource(
            &texture,
            0,
            Some(&dst_box),
            pixel.as_ptr().cast(),
            4,
            4,
        );
        surface.EndDraw()?;
    }
    Ok(())
}

fn create_solid_backdrop_with(
    gpu: &D3d11Context,
    device: &IDCompositionDesktopDevice,
    bgra: [u8; 4],
    width: i32,
    height: i32,
) -> Result<(IDCompositionVisual2, ReshapeBackdrop)> {
    let surface = unsafe {
        device.CreateSurface(
            1,
            1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?
    };
    fill_solid_surface_with(gpu, &surface, bgra)?;
    let visual = unsafe { device.CreateVisual()? };
    let scale = unsafe { device.CreateScaleTransform()? };
    let fade = unsafe { device.CreateEffectGroup()? };
    unsafe {
        scale.SetScaleX2(width.max(1) as f32)?;
        scale.SetScaleY2(height.max(1) as f32)?;
        fade.SetOpacity2(0.0)?;
        visual.SetContent(&surface)?;
        visual.SetTransform(&scale)?;
        visual.SetEffect(&fade)?;
        visual
            .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
    }
    Ok((
        visual,
        ReshapeBackdrop {
            surface,
            scale,
            fade,
            colored: false,
        },
    ))
}

const STILL_CACHE_TTL_ENTER: Duration = Duration::from_secs(60);
const STILL_CACHE_TTL_RESIZE: Duration = Duration::from_secs(10);

pub(super) struct Still {
    frame: Rect,
    captured_at: Instant,
    visual: IDCompositionVisual2,
    _image: Thumbnail,
}

fn popin_scale_factors(rect: Rect, end: Rect) -> (f32, f32) {
    (
        rect.width.max(1) as f32 / end.width.max(1) as f32,
        rect.height.max(1) as f32 / end.height.max(1) as f32,
    )
}

fn should_capture_still(
    popin: bool,
    motion: TileMotion,
    frame: Rect,
    end: Rect,
    has_still: bool,
) -> bool {
    !popin
        && !has_still
        && (motion == TileMotion::Leave
            || frame.width.abs_diff(end.width) > 2
            || frame.height.abs_diff(end.height) > 2)
}

fn tile_waits_for_pixels(
    motion: TileMotion,
    frame: Rect,
    end: Rect,
    still_covers_end: bool,
) -> bool {
    !still_covers_end
        && (motion == TileMotion::Enter
            || (motion == TileMotion::Resize
                && (frame.width < end.width || frame.height < end.height)))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum TileMotion {
    Enter,
    Leave,
    Resize,
}

impl ResizeScene {
    pub(super) fn needs_snapshot(&self) -> bool {
        self.tiles.values().any(|tile| tile.fresh_still)
    }

    /// Saves reusable native-DPI frozen stills into the monitor's persistent
    /// cache before the scene is torn down (e.g. when a window leaves a display
    /// and may later return to the same slot size).
    pub(super) fn drain_cacheable_stills(&mut self, cache: &mut HashMap<WindowId, Still>) {
        for (&id, tile) in &mut self.tiles {
            if tile.cacheable_still
                && let Some(saved) = tile.still.take()
            {
                unsafe {
                    let _ = tile.still_parent.RemoveVisual(&saved.visual);
                    let _ = saved.visual.SetClip(None);
                    let _ = saved.visual.SetEffect(None);
                }
                cache.insert(id, saved);
            }
        }
    }

    pub(super) fn has_post_slide_hold(&self) -> bool {
        self.tiles.values().any(|tile| {
            tile.post_slide_hold
                .as_ref()
                .is_some_and(PostSlideHold::is_active)
        })
    }

    pub(super) fn probe_targets(
        &self,
        hwnd_by_window: &HashMap<WindowId, isize>,
        deadline_ns: u64,
    ) -> Vec<ProbeTarget> {
        if !self.phase.is_animating() {
            return Vec::new();
        }
        self.tiles
            .iter()
            .filter_map(|(&window, tile)| {
                let _saved = tile.still.as_ref()?;
                if tile.handoff_policy() == HandoffPolicy::Shrink {
                    return None;
                }
                let post_slide_probe = tile
                    .post_slide_hold
                    .as_ref()
                    .and_then(PostSlideHold::probe_window);
                let needs_handoff = tile.handoff.as_ref().is_some_and(HandoffState::is_waiting);
                let needs_live_reveal = tile
                    .live_handoff
                    .as_ref()
                    .is_some_and(HandoffState::is_waiting);
                let needs_backdrop_color = tile.backdrop.as_ref().is_some_and(|b| !b.colored);
                if post_slide_probe.is_none()
                    && !needs_handoff
                    && !needs_live_reveal
                    && !needs_backdrop_color
                {
                    return None;
                }
                let &hwnd = hwnd_by_window.get(&window)?;
                let (not_before_ns, target_deadline_ns) =
                    post_slide_probe.unwrap_or((0, deadline_ns));
                Some(ProbeTarget {
                    generation: self.generation,
                    window,
                    hwnd,
                    old_width: tile.source_frame.width,
                    old_height: tile.source_frame.height,
                    target_width: tile.end_rect.width,
                    target_height: tile.end_rect.height,
                    not_before_ns,
                    deadline_ns: target_deadline_ns,
                })
            })
            .collect()
    }

    pub(super) fn position(
        &mut self,
        id: WindowId,
        rect: Rect,
        alpha: u8,
        now_ns: u64,
        duration_ns: u64,
    ) -> Result<()> {
        let tile = self.tiles.get_mut(&id).ok_or(E_FAIL)?;
        unsafe {
            tile.group.SetOffsetX2((rect.x - self.area.x) as f32)?;
            tile.group.SetOffsetY2((rect.y - self.area.y) as f32)?;
            if tile.popin_scale.is_some() {
                tile.clip
                    .SetRight2(rect.width.max(tile.end_rect.width) as f32)?;
                tile.clip
                    .SetBottom2(rect.height.max(tile.end_rect.height) as f32)?;
            } else {
                tile.clip.SetRight2(rect.width as f32)?;
                tile.clip.SetBottom2(rect.height as f32)?;
            }
            if let Some(transform) = &tile.popin_scale {
                let (sx, sy) = popin_scale_factors(rect, tile.end_rect);
                transform.SetScaleX2(sx)?;
                transform.SetScaleY2(sy)?;
            }
            if let Some(effect) = &tile.group_fade {
                effect.SetOpacity2(f32::from(alpha) / 255.0)?;
            }
            let max_w = rect.width.max(tile.end_rect.width).max(1);
            let max_h = rect.height.max(tile.end_rect.height).max(1);
            if let Some(backdrop) = &tile.backdrop {
                backdrop.scale.SetScaleX2(max_w as f32)?;
                backdrop.scale.SetScaleY2(max_h as f32)?;
            }
            for fill in &tile.edge_fills {
                fill.update_scale(max_w, max_h)?;
            }
            if let Some(live_clip) = &tile.live_clip {
                let (right, bottom) = reshape_live_clip_inset(rect, tile.end_rect);
                live_clip.SetRight2(right as f32)?;
                live_clip.SetBottom2(bottom as f32)?;
            }
            if let Some(live_fade) = &tile.live_fade {
                let policy = tile.handoff_policy();
                let motion = tile.motion;
                let live_handoff = tile.live_handoff.get_or_insert_with(|| {
                    let state = HandoffState::new(now_ns, duration_ns, policy);
                    if motion == TileMotion::Enter {
                        state.with_min_hold(COLD_ENTER_MIN_HOLD_NS)
                    } else {
                        state
                    }
                });
                let _ = live_handoff.poll_transition(now_ns);
                let revealed = !live_handoff.is_waiting();
                live_fade.SetOpacity2(if revealed { 1.0 } else { 0.0 })?;
                if revealed
                    && tile.kind == ResizeKind::Live
                    && let Some(still_fade) = &tile.fade
                {
                    still_fade.SetOpacity2(0.0)?;
                }
            }
            if tile.live_fade.is_none()
                && let Some(effect) = &tile.fade
            {
                let policy = if tile.motion == TileMotion::Enter && tile.still_covers_end {
                    HandoffPolicy::Shrink
                } else {
                    match tile.handoff_policy() {
                        HandoffPolicy::Reshape => HandoffPolicy::Shrink,
                        other => other,
                    }
                };
                let handoff = tile
                    .handoff
                    .get_or_insert_with(|| HandoffState::new(now_ns, duration_ns, policy));
                let _ = handoff.poll_transition(now_ns);
                effect.SetOpacity2(handoff.opacity(now_ns))?;
            }
        }
        Ok(())
    }

    pub(super) fn commit(&self) -> Result<()> {
        unsafe {
            self.target.handle.SetRoot(&self.root)?;
            self.target.device.Commit()
        }
    }
}

impl SlideDevice {
    pub(super) fn resize_scene(
        &self,
        dest: isize,
        area: Rect,
        generation: u64,
        previous: Option<&ResizeScene>,
        slide: Option<&SharedSlide>,
    ) -> Result<ResizeScene> {
        let dest = HWND(dest as *mut _);
        let target = match (previous, slide) {
            (Some(old), _) => old.target.clone(),
            (_, Some(slide)) => slide.target.clone(),
            _ => self.new_target(dest)?,
        };
        let shell = unsafe { GetShellWindow() };
        let bounds = Win32Backend::new()
            .extended_frame_bounds(shell.0 as isize)
            .ok_or(E_FAIL)?;
        let crop = compute_desktop_background_crop(bounds, area).ok_or(E_FAIL)?;
        let (wallpaper, thumb) = self.thumbnail(
            dest,
            shell,
            crop.source_crop,
            area.width,
            area.height,
            false,
        )?;
        let root = unsafe { self.device.CreateVisual() }?;
        unsafe {
            root.AddVisual(&wallpaper, false, None)?;
        }
        Ok(ResizeScene {
            generation,
            waiting_for_pixels: false,
            phase: ScenePhase::StaticFallback,
            root,
            target,
            _wallpaper: thumb,
            destination: dest,
            area,
            tiles: HashMap::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn attach_tile(
        &self,
        scene: &mut ResizeScene,
        previous: Option<&mut ResizeScene>,
        still_cache: &mut HashMap<WindowId, Still>,
        source: isize,
        id: WindowId,
        start: Pose,
        end: Pose,
        motion: TileMotion,
    ) -> Result<()> {
        let raw = Win32Backend::raw_window_rect(source).ok_or(E_FAIL)?;
        let frame = Win32Backend::new()
            .extended_frame_bounds(source)
            .ok_or(E_FAIL)?;
        if frame.is_empty() || end.rect.is_empty() {
            return Err(E_FAIL.into());
        }
        let group = unsafe { self.device.CreateVisual() }?;
        let clip = unsafe { self.device.CreateRectangleClip() }?;
        let image = |rect: Rect, frozen| {
            let crop = Rect::new(
                (frame.x - raw.x).max(0),
                (frame.y - raw.y).max(0),
                rect.width,
                rect.height,
            );
            self.thumbnail(
                scene.destination,
                HWND(source as *mut _),
                crop,
                rect.width,
                rect.height,
                frozen,
            )
        };
        unsafe {
            clip.SetLeft2(0.0)?;
            clip.SetTop2(0.0)?;
            group.SetClip(&clip)?;
            // With a null reference, false appends above existing children.
            // The controller submits the focused tile last.
            scene.root.AddVisual(&group, false, None)?;
        }
        let popin = start.alpha != end.alpha;
        let leaving = motion == TileMotion::Leave;
        let kind = ResizeKind::between(frame, end.rect, motion);
        let mut fade = None;
        let mut backdrop = None;
        let mut still_parent = group.clone();
        let mut edge_fills = Vec::new();
        let mut live_clip = None;
        let mut live_fade = None;
        let mut popin_scale = None;
        let mut group_fade = None;
        if popin {
            let effect = unsafe { self.device.CreateEffectGroup()? };
            unsafe {
                effect.SetOpacity2(f32::from(start.alpha) / 255.0)?;
                group.SetEffect(&effect)?;
            }
            group_fade = Some(effect);
        }
        // Reversing a shrink or returning to a display before WM_DPICHANGED
        // finishes can leave the live image blank or narrow. Reuse this
        // display's original full-size image from the active scene or cache.
        let mut still = None;
        let mut fresh_still = false;
        if !popin
            && let Some(old) = previous.and_then(|tree| tree.tiles.get_mut(&id))
            && old
                .still
                .as_ref()
                .is_some_and(|saved| kind.reuse(saved.frame, frame, end.rect, leaving))
            && let Some(saved) = old.still.take()
        {
            unsafe {
                old.still_parent.RemoveVisual(&saved.visual)?;
                saved.visual.SetClip(None)?;
                saved.visual.SetEffect(None)?;
            }
            still = Some(saved);
        }
        if still.is_none() && !popin && !leaving {
            let ttl = if motion == TileMotion::Enter {
                STILL_CACHE_TTL_ENTER
            } else {
                STILL_CACHE_TTL_RESIZE
            };
            let cache_state = still_cache.get(&id).map(|saved| {
                (
                    saved.captured_at.elapsed() <= ttl,
                    still_covers_end_rect(saved.frame, end.rect),
                )
            });
            match cache_state {
                Some((false, _)) => {
                    still_cache.remove(&id);
                }
                Some((true, true)) => {
                    still = still_cache.remove(&id);
                }
                _ => {}
            }
        }
        // DWM ignores crop updates on frozen sources. Clip the parent instead.
        if should_capture_still(popin, motion, frame, end.rect, still.is_some()) {
            let (visual, handle) = image(frame, true)?;
            still = Some(Still {
                frame,
                captured_at: Instant::now(),
                visual,
                _image: handle,
            });
            fresh_still = true;
        }
        let still_covers_end = still
            .as_ref()
            .is_some_and(|saved| still_covers_end_rect(saved.frame, end.rect));
        let cacheable_still = motion != TileMotion::Enter || still_covers_end;
        let behind_live = !leaving && still_behind_live(kind, still_covers_end);
        let gate_live = behind_live && still.is_some();
        let pad_l = (frame.x - raw.x).max(0);
        let pad_t = (frame.y - raw.y).max(0);
        let max_w = frame.width.max(start.rect.width).max(end.rect.width);
        let max_h = frame.height.max(start.rect.height).max(end.rect.height);

        // Layer 0 (Reshape only): transparent backdrop until real WGC color arrives.
        if !popin
            && !leaving
            && kind == ResizeKind::Reshape
            && let Ok((bd_visual, bd)) =
                self.create_solid_backdrop(DEFAULT_RESHAPE_BACKDROP_BGRA, max_w, max_h)
        {
            unsafe { group.AddVisual(&bd_visual, false, None)? };
            backdrop = Some(bd);
        }
        // Layer 1 (fresh Grow & Reshape): edge-clamped strips + 1:1 frozen still BEHIND `_live`.
        if behind_live && let Some(saved) = &still {
            let still_layer = unsafe { self.device.CreateVisual()? };
            let effect = unsafe { self.device.CreateEffectGroup()? };
            unsafe {
                effect.SetOpacity2(1.0)?;
                still_layer.SetEffect(&effect)?;
                group.AddVisual(&still_layer, false, None)?;
            }
            if saved.frame.max_boundary_delta(frame) <= 2 {
                let (right, bottom, corner) = compute_edge_fill_strips(frame, max_w, max_h);
                for spec in [corner, bottom, right].into_iter().flatten() {
                    if let Ok((fill_visual, fill)) = self.create_edge_fill_strip(
                        scene.destination,
                        HWND(source as *mut _),
                        pad_l,
                        pad_t,
                        spec,
                        max_w,
                        max_h,
                    ) {
                        unsafe {
                            still_layer.AddVisual(&fill_visual, false, None)?;
                        }
                        edge_fills.push(fill);
                    }
                }
            }
            if !edge_fills.is_empty()
                && let Some((clip_r, clip_b)) = still_growing_edge_clip(saved.frame, max_w, max_h)
            {
                let still_clip = unsafe { self.device.CreateRectangleClip()? };
                unsafe {
                    still_clip.SetLeft2(0.0)?;
                    still_clip.SetTop2(0.0)?;
                    still_clip.SetRight2(clip_r as f32)?;
                    still_clip.SetBottom2(clip_b as f32)?;
                    saved.visual.SetClip(&still_clip)?;
                }
            }
            unsafe {
                still_layer.AddVisual(&saved.visual, false, None)?;
            }
            still_parent = still_layer;
            fade = Some(effect);
        }
        // Layer 2: live 1:1 thumbnail. When growing/reshaping over a frozen still +
        // edge fills, keep `_live` hidden until WGC confirms painted non-black pixels
        // so Electron apps never expose an unpainted black resize bar.
        let live = if leaving {
            None
        } else {
            let (base, handle) = image(end.rect, false)?;
            if popin {
                let transform = unsafe { self.device.CreateScaleTransform()? };
                unsafe { base.SetTransform(&transform)? };
                popin_scale = Some(transform);
            } else if kind == ResizeKind::Reshape {
                let clip = unsafe { self.device.CreateRectangleClip()? };
                unsafe {
                    clip.SetLeft2(0.0)?;
                    clip.SetTop2(0.0)?;
                    clip.SetRight2(end.rect.width as f32)?;
                    clip.SetBottom2(end.rect.height as f32)?;
                    base.SetClip(&clip)?;
                }
                live_clip = Some(clip);
            }
            if gate_live {
                let effect = unsafe { self.device.CreateEffectGroup()? };
                unsafe {
                    effect.SetOpacity2(0.0)?;
                    base.SetEffect(&effect)?;
                }
                live_fade = Some(effect);
            }
            unsafe { group.AddVisual(&base, false, None)? };
            Some(handle)
        };
        // Layer 3 (Shrink, GrowCached, Leave): 1:1 frozen still ON TOP of `_live`.
        if !behind_live && let Some(saved) = &still {
            unsafe {
                group.AddVisual(&saved.visual, false, None)?;
                if leaving {
                    saved.visual.SetEffect(None)?;
                } else {
                    let effect = self.device.CreateEffectGroup()?;
                    effect.SetOpacity2(1.0)?;
                    saved.visual.SetEffect(&effect)?;
                    fade = Some(effect);
                }
            }
        }
        scene.waiting_for_pixels |=
            tile_waits_for_pixels(motion, frame, end.rect, still_covers_end);
        scene.tiles.insert(
            id,
            ResizeTile {
                group,
                clip,
                backdrop,
                still_parent,
                edge_fills,
                live_clip,
                live_fade,
                live_handoff: None,
                _live: live,
                still,
                cacheable_still,
                fresh_still,
                still_covers_end,
                fade,
                handoff: None,
                post_slide_hold: None,
                kind,
                motion,
                start_alpha: start.alpha,
                end_alpha: end.alpha,
                source_frame: frame,
                end_rect: end.rect,
                group_fade,
                popin_scale,
            },
        );
        Ok(())
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = unsafe { DwmUnregisterThumbnail(self.0) };
        }
    }
}

pub(super) struct SharedSlide {
    target: Rc<CompositionTarget>,
    wallpaper: Thumbnail,
    strip: IDCompositionVisual2,
    sources: Vec<(WindowId, IDCompositionVisual2, Thumbnail)>,
}

impl SharedSlide {
    pub(super) fn remove_source(&mut self, window: WindowId) -> Result<bool> {
        if let Some(index) = self.sources.iter().position(|(id, _, _)| *id == window) {
            let (_, visual, _thumbnail) = self.sources.swap_remove(index);
            if self.sources.is_empty() {
                return Ok(false);
            }
            unsafe {
                self.strip.RemoveVisual(&visual)?;
                self.target.device.Commit()?;
            }
        }
        Ok(true)
    }
}

// Windows accepts only one target per overlay. Slides and resizes can
// interrupt each other while the old visual tree is still on screen.
struct CompositionTarget {
    device: IDCompositionDesktopDevice,
    handle: IDCompositionTarget,
}

impl Drop for CompositionTarget {
    fn drop(&mut self) {
        unsafe {
            let _ = self.handle.SetRoot(None);
            let _ = self.device.Commit();
        }
    }
}

impl SlideDevice {
    fn new_target(&self, dest: HWND) -> Result<Rc<CompositionTarget>> {
        Ok(Rc::new(CompositionTarget {
            device: self.device.clone(),
            handle: unsafe { self.device.CreateTargetForHwnd(dest, true) }?,
        }))
    }

    pub(super) fn fallback(err: windows::core::Error) {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| {
            eprintln!("DirectComposition slide unavailable, using DWM thumbnails: {err}")
        });
    }

    pub(super) fn new(origin: Instant) -> Result<Self> {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        unsafe { RtlGetVersion(&mut version) }.ok()?;
        if !cfg!(target_arch = "x86_64") || version.dwBuildNumber != 26300 {
            return Err(E_FAIL.into());
        }
        // dwmapi is already imported by the regular thumbnail renderer.
        let dwm = unsafe { GetModuleHandleW(w!("dwmapi.dll")) }?;
        let proc = unsafe { GetProcAddress(dwm, PCSTR(147usize as *const u8)) }.ok_or(E_FAIL)?;
        let create = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateShared>(proc)
        };
        let gpu = D3d11Context::new().map_err(|_| E_FAIL)?;
        let device = unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }?;
        Ok(Self {
            device,
            gpu,
            create,
            origin,
        })
    }

    fn fill_solid_surface(&self, surface: &IDCompositionSurface, bgra: [u8; 4]) -> Result<()> {
        fill_solid_surface_with(&self.gpu, surface, bgra)
    }

    fn create_solid_backdrop(
        &self,
        bgra: [u8; 4],
        width: i32,
        height: i32,
    ) -> Result<(IDCompositionVisual2, ReshapeBackdrop)> {
        create_solid_backdrop_with(&self.gpu, &self.device, bgra, width, height)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_edge_fill_strip(
        &self,
        dest: HWND,
        source: HWND,
        pad_l: i32,
        pad_t: i32,
        spec: EdgeStripSpec,
        target_w: i32,
        target_h: i32,
    ) -> Result<(IDCompositionVisual2, EdgeFillVisual)> {
        let crop = Rect::new(
            pad_l + spec.source.x,
            pad_t + spec.source.y,
            spec.source.width,
            spec.source.height,
        );
        let (visual, image) = self.thumbnail(
            dest,
            source,
            crop,
            spec.source.width,
            spec.source.height,
            true,
        )?;
        let scale = unsafe { self.device.CreateScaleTransform()? };
        let fill = EdgeFillVisual {
            scale,
            spec,
            _image: image,
        };
        fill.update_scale(target_w, target_h)?;
        unsafe {
            visual.SetOffsetX2(spec.source.x as f32)?;
            visual.SetOffsetY2(spec.source.y as f32)?;
            visual.SetTransform(&fill.scale)?;
            visual.SetBitmapInterpolationMode(
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            )?;
        }
        Ok((visual, fill))
    }

    fn thumbnail(
        &self,
        dest: HWND,
        source: HWND,
        crop: Rect,
        width: i32,
        height: i32,
        frozen: bool,
    ) -> Result<(IDCompositionVisual2, Thumbnail)> {
        let mut props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE
                | DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_ENABLE3D
                | if frozen { DWM_TNP_FREEZE } else { 0 },
            rcSource: RECT {
                left: crop.x,
                top: crop.y,
                right: crop.right(),
                bottom: crop.bottom(),
            },
            rcDestination: RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
        };
        let mut thumb = Thumbnail(0);
        let mut raw = std::ptr::null_mut();
        let hr = unsafe {
            (self.create)(
                dest,
                source,
                0,
                &mut props,
                self.device.as_raw(),
                &mut raw,
                &mut thumb.0,
            )
        };
        hr.ok()?;
        if raw.is_null() {
            return Err(E_FAIL.into());
        }
        // The private ABI returns an owned COM pointer without an IID.
        // Query the interface rather than assuming a particular visual vtable.
        let visual = unsafe { IUnknown::from_raw(raw) };
        if thumb.0 == 0 {
            return Err(E_FAIL.into());
        }
        Ok((visual.cast()?, thumb))
    }

    pub(super) fn last_frame_ns(&self) -> Option<u64> {
        let stats = unsafe { self.device.GetFrameStatistics() }.ok()?;
        frame_time_ns(
            self.origin.elapsed().as_nanos() as u64,
            stats.timeFrequency,
            stats.currentTime,
            stats.lastFrameTime,
        )
    }

    pub(super) fn begin_time_at(&self, start_ns: u64) -> Result<i64> {
        let stats = unsafe { self.device.GetFrameStatistics() }?;
        let now = self.origin.elapsed().as_nanos() as u64;
        if stats.timeFrequency <= 0 || stats.currentTime <= 0 {
            return Err(E_FAIL.into());
        }
        let delta_ns = i128::from(start_ns) - i128::from(now);
        let ticks = (delta_ns as f64 * stats.timeFrequency as f64 / 1e9).round() as i64;
        stats.currentTime.checked_add(ticks).ok_or(E_FAIL.into())
    }

    pub(super) fn begin_time(&self, timing: SlideTiming) -> Result<i64> {
        let now = self.origin.elapsed().as_nanos() as u64;
        if now.saturating_sub(timing.start_ns) >= timing.duration_ns {
            return Err(E_FAIL.into());
        }
        self.begin_time_at(timing.start_ns)
    }

    pub(super) fn apply_fade(
        &self,
        effect: &IDCompositionEffectGroup,
        start_ns: u64,
        fade_ns: u64,
    ) -> Result<()> {
        if fade_ns == 0 {
            unsafe { effect.SetOpacity2(0.0)? };
            return Ok(());
        }
        let fade_s = fade_ns as f64 / 1e9;
        let begin = self.begin_time_at(start_ns)?;
        let opacity = unsafe { self.device.CreateAnimation() }?;
        unsafe {
            opacity.SetAbsoluteBeginTime(begin)?;
            opacity.AddCubic(0.0, 1.0, (-1.0 / fade_s) as f32, 0.0, 0.0)?;
            opacity.End(fade_s, 0.0)?;
            effect.SetOpacity(&opacity)?;
        }
        Ok(())
    }

    pub(super) fn mark_tile_ready(
        &self,
        scene: &mut ResizeScene,
        ready: RedrawReady,
        now_ns: u64,
    ) -> Result<bool> {
        let Some(tile) = scene.tiles.get_mut(&ready.window) else {
            return Ok(false);
        };
        let mut dirty = false;
        if let (Some(backdrop), Some(bgra)) = (&mut tile.backdrop, ready.fill_bgra)
            && self.fill_solid_surface(&backdrop.surface, bgra).is_ok()
        {
            unsafe { backdrop.fade.SetOpacity2(1.0)? };
            backdrop.colored = true;
            dirty = true;
        }
        if let (Some(live_handoff), Some(live_fade)) = (&mut tile.live_handoff, &tile.live_fade)
            && live_handoff.mark_ready(now_ns).is_some()
        {
            unsafe { live_fade.SetOpacity2(1.0)? };
            // On fresh Grow, hide the underlying still+edge_fills in the same commit
            // so translucent/glass Electron windows never double-composite.
            if tile.kind == ResizeKind::Live
                && let Some(still_fade) = &tile.fade
            {
                unsafe { still_fade.SetOpacity2(0.0)? };
            }
            dirty = true;
        }
        if let Some(hold) = &mut tile.post_slide_hold {
            hold.mark_ready(now_ns);
        }
        if let (Some(handoff), Some(effect)) = (&mut tile.handoff, &tile.fade)
            && let Some((start_ns, fade_ns)) = handoff.mark_ready(now_ns)
        {
            self.apply_fade(effect, start_ns, fade_ns)?;
            dirty = true;
        }
        Ok(dirty)
    }

    pub(super) fn poll_scene_handoffs(&self, scene: &mut ResizeScene, now_ns: u64) -> Result<bool> {
        let mut dirty = false;
        for tile in scene.tiles.values_mut() {
            if let (Some(live_handoff), Some(live_fade)) = (&mut tile.live_handoff, &tile.live_fade)
                && live_handoff.poll_transition(now_ns).is_some()
            {
                unsafe { live_fade.SetOpacity2(1.0)? };
                if tile.kind == ResizeKind::Live
                    && let Some(still_fade) = &tile.fade
                {
                    unsafe { still_fade.SetOpacity2(0.0)? };
                }
                dirty = true;
            }
            if let (Some(hold), Some(effect)) = (&mut tile.post_slide_hold, &tile.fade)
                && let Some((start_ns, fade_ns)) = hold.poll(now_ns)
            {
                self.apply_fade(effect, start_ns, fade_ns)?;
                dirty = true;
            }
            let (Some(handoff), Some(effect)) = (&mut tile.handoff, &tile.fade) else {
                continue;
            };
            if let Some((start_ns, fade_ns)) = handoff.poll_transition(now_ns) {
                self.apply_fade(effect, start_ns, fade_ns)?;
                dirty = true;
            }
        }
        Ok(dirty)
    }

    pub(super) fn commit(&self) -> Result<()> {
        unsafe { self.device.Commit() }
    }

    pub(super) fn finish_snapshot(&self) -> Result<()> {
        unsafe { self.device.WaitForCommitCompletion() }
    }

    fn animation(
        &self,
        timing: SlideTiming,
        begin: i64,
        from: f32,
        to: f32,
    ) -> Result<IDCompositionAnimation> {
        let animation = unsafe { self.device.CreateAnimation() }?;
        unsafe {
            animation.SetAbsoluteBeginTime(begin)?;
        }
        for i in 0..SEGMENTS {
            let (offset, [c0, c1, c2, c3]) = segment(timing, from, to, i);
            unsafe {
                animation.AddCubic(offset, c0, c1, c2, c3)?;
            }
        }
        unsafe {
            animation.End(timing.duration_ns as f64 / 1e9, to)?;
        }
        Ok(animation)
    }

    fn translation(
        &self,
        timing: SlideTiming,
        begin: i64,
        delta: i32,
    ) -> Result<IDCompositionAnimation> {
        self.animation(timing, begin, 0.0, delta as f32)
    }

    // The static first frame has already been committed. Bind only values
    // that move, and let every tile and display share the same QPC epoch.
    pub(super) fn animate_tile(
        &self,
        scene: &mut ResizeScene,
        id: WindowId,
        from: Rect,
        to: Rect,
        timing: SlideTiming,
        begin: i64,
    ) -> Result<()> {
        let tile = scene.tiles.get_mut(&id).ok_or(E_FAIL)?;
        let (x_timing, y_timing) = if tile.kind == ResizeKind::Reshape {
            (
                timing.with_reshape_axis(from.width > to.width),
                timing.with_reshape_axis(from.height > to.height),
            )
        } else {
            (timing, timing)
        };
        let tween =
            |axis: SlideTiming, a: i32, b: i32| self.animation(axis, begin, a as f32, b as f32);
        let area = scene.area;
        unsafe {
            if from.x != to.x {
                tile.group
                    .SetOffsetX(&tween(x_timing, from.x - area.x, to.x - area.x)?)?;
            }
            if from.y != to.y {
                tile.group
                    .SetOffsetY(&tween(y_timing, from.y - area.y, to.y - area.y)?)?;
            }
            if tile.popin_scale.is_some() {
                tile.clip
                    .SetRight2(from.width.max(to.width).max(tile.end_rect.width) as f32)?;
                tile.clip
                    .SetBottom2(from.height.max(to.height).max(tile.end_rect.height) as f32)?;
            } else {
                if from.width != to.width {
                    tile.clip
                        .SetRight(&tween(x_timing, from.width, to.width)?)?;
                }
                if from.height != to.height {
                    tile.clip
                        .SetBottom(&tween(y_timing, from.height, to.height)?)?;
                }
            }
            if let Some(transform) = &tile.popin_scale {
                let (sx0, sy0) = popin_scale_factors(from, tile.end_rect);
                let (sx1, sy1) = popin_scale_factors(to, tile.end_rect);
                if sx0 != sx1 {
                    transform.SetScaleX(&self.animation(timing, begin, sx0, sx1)?)?;
                } else {
                    transform.SetScaleX2(sx1)?;
                }
                if sy0 != sy1 {
                    transform.SetScaleY(&self.animation(timing, begin, sy0, sy1)?)?;
                } else {
                    transform.SetScaleY2(sy1)?;
                }
            }
            if let Some(effect) = &tile.group_fade {
                let a0 = f32::from(tile.start_alpha) / 255.0;
                let a1 = f32::from(tile.end_alpha) / 255.0;
                if a0 != a1 {
                    effect.SetOpacity(&self.animation(timing, begin, a0, a1)?)?;
                } else {
                    effect.SetOpacity2(a1)?;
                }
            }
            let max_w = from.width.max(to.width).max(tile.end_rect.width).max(1);
            let max_h = from.height.max(to.height).max(tile.end_rect.height).max(1);
            if let Some(backdrop) = &tile.backdrop {
                backdrop.scale.SetScaleX2(max_w as f32)?;
                backdrop.scale.SetScaleY2(max_h as f32)?;
            }
            for fill in &tile.edge_fills {
                fill.update_scale(max_w, max_h)?;
            }
            if let Some(live_clip) = &tile.live_clip {
                let (right_inset, bottom_inset) = reshape_live_clip_inset(from, to);
                if let Some((hold_s, dur_s, slope)) =
                    reshape_edge_restore_ramp(timing.duration_ns, right_inset, to.width)
                {
                    let anim = self.device.CreateAnimation()?;
                    anim.SetAbsoluteBeginTime(begin)?;
                    anim.AddCubic(0.0, right_inset as f32, 0.0, 0.0, 0.0)?;
                    anim.AddCubic(hold_s, right_inset as f32, slope, 0.0, 0.0)?;
                    anim.End(dur_s, to.width as f32)?;
                    live_clip.SetRight(&anim)?;
                } else {
                    live_clip.SetRight2(to.width.max(1) as f32)?;
                }
                if let Some((hold_s, dur_s, slope)) =
                    reshape_edge_restore_ramp(timing.duration_ns, bottom_inset, to.height)
                {
                    let anim = self.device.CreateAnimation()?;
                    anim.SetAbsoluteBeginTime(begin)?;
                    anim.AddCubic(0.0, bottom_inset as f32, 0.0, 0.0, 0.0)?;
                    anim.AddCubic(hold_s, bottom_inset as f32, slope, 0.0, 0.0)?;
                    anim.End(dur_s, to.height as f32)?;
                    live_clip.SetBottom(&anim)?;
                } else {
                    live_clip.SetBottom2(to.height.max(1) as f32)?;
                }
            }
            let policy = tile.handoff_policy();
            if let Some(live_fade) = &tile.live_fade {
                live_fade.SetOpacity2(0.0)?;
                let mut state = HandoffState::new(timing.start_ns, timing.duration_ns, policy);
                if tile.motion == TileMotion::Enter {
                    state = state.with_min_hold(COLD_ENTER_MIN_HOLD_NS);
                }
                tile.live_handoff = Some(state);
                if let Some(effect) = &tile.fade {
                    if policy == HandoffPolicy::Reshape {
                        if let Some((hold_s, dur_s, slope)) =
                            shrink_opacity_ramp(timing.duration_ns)
                        {
                            let opacity = self.device.CreateAnimation()?;
                            opacity.SetAbsoluteBeginTime(begin)?;
                            opacity.AddCubic(0.0, 1.0, 0.0, 0.0, 0.0)?;
                            opacity.AddCubic(hold_s, 1.0, slope, 0.0, 0.0)?;
                            opacity.End(dur_s, 0.0)?;
                            effect.SetOpacity(&opacity)?;
                        } else {
                            effect.SetOpacity2(0.0)?;
                        }
                    } else {
                        effect.SetOpacity2(1.0)?;
                    }
                }
                tile.handoff = None;
            } else if let Some(effect) = &tile.fade {
                if tile.motion == TileMotion::Enter && tile.still_covers_end {
                    // Hold the cached full-resolution still at opacity 1.0 across
                    // the entire slide, then wait post-slide until WGC confirms
                    // Electron finished painting + sidebar layout before fading out.
                    effect.SetOpacity2(1.0)?;
                    tile.handoff = None;
                    tile.post_slide_hold =
                        Some(PostSlideHold::new(timing.start_ns, timing.duration_ns));
                } else if matches!(policy, HandoffPolicy::Shrink | HandoffPolicy::Reshape) {
                    if let Some((hold_s, dur_s, slope)) = shrink_opacity_ramp(timing.duration_ns) {
                        let opacity = self.device.CreateAnimation()?;
                        opacity.SetAbsoluteBeginTime(begin)?;
                        opacity.AddCubic(0.0, 1.0, 0.0, 0.0, 0.0)?;
                        opacity.AddCubic(hold_s, 1.0, slope, 0.0, 0.0)?;
                        opacity.End(dur_s, 0.0)?;
                        effect.SetOpacity(&opacity)?;
                    } else {
                        effect.SetOpacity2(0.0)?;
                    }
                    tile.handoff = None;
                    tile.post_slide_hold = None;
                } else {
                    effect.SetOpacity2(1.0)?;
                    tile.handoff = Some(HandoffState::new(
                        timing.start_ns,
                        timing.duration_ns,
                        policy,
                    ));
                    tile.post_slide_hold = None;
                }
            }
        }
        Ok(())
    }

    /// Workspace slides share a parent transform. Swaps share only a clock.
    pub(super) fn start(
        &self,
        dest: isize,
        area: Rect,
        timeline: &MotionTimeline,
        handles: &HashMap<WindowId, isize>,
        timing: SlideTiming,
        current: &mut Option<SharedSlide>,
    ) -> Result<bool> {
        let swap = !timeline.is_workspace_slide();
        let first = timeline.slide_targets().next().ok_or(E_FAIL)?;
        let dx = first
            .end
            .rect
            .x
            .checked_sub(first.start.rect.x)
            .ok_or(E_FAIL)?;
        if !swap
            && (dx == 0
                || timeline
                    .slide_targets()
                    .any(|t| t.start.alpha != 255 || t.start.shifted(dx, 0) != t.end))
        {
            return Ok(false);
        }
        let dest = HWND(dest as *mut _);
        let device = &self.device;
        // Keep the previous tree attached until its replacement can be committed.
        let target = match current.as_ref() {
            Some(slide) => slide.target.clone(),
            None => self.new_target(dest)?,
        };
        let mut sources = Vec::with_capacity(timeline.track_count());
        let backend = Win32Backend::new();
        let shell = unsafe { GetShellWindow() };
        let bounds = backend
            .extended_frame_bounds(shell.0 as isize)
            .ok_or(E_FAIL)?;
        let crop = compute_desktop_background_crop(bounds, area).ok_or(E_FAIL)?;
        let (wallpaper, background) = self.thumbnail(
            dest,
            shell,
            crop.source_crop,
            area.width,
            area.height,
            false,
        )?;
        let root = unsafe { device.CreateVisual() }?;
        let strip = unsafe { device.CreateVisual() }?;
        unsafe {
            root.AddVisual(&wallpaper, false, None)?;
            root.AddVisual(&strip, true, &wallpaper)?;
        }
        let begin = self.begin_time(timing)?;
        for track in timeline.slide_targets() {
            let &hwnd = handles.get(&track.window).ok_or(E_FAIL)?;
            let raw = Win32Backend::raw_window_rect(hwnd).ok_or(E_FAIL)?;
            let visible = backend.extended_frame_bounds(hwnd).ok_or(E_FAIL)?;
            let start = track.start.rect;
            let crop = Rect::new(
                (visible.x - raw.x).max(0),
                (visible.y - raw.y).max(0),
                visible.width,
                visible.height,
            );
            if crop.is_empty() || start.is_empty() {
                return Err(E_FAIL.into());
            }
            let (visual, thumb) = self.thumbnail(
                dest,
                HWND(hwnd as *mut _),
                crop,
                start.width,
                start.height,
                false,
            )?;
            unsafe {
                visual.SetOffsetX2((start.x - area.x) as f32)?;
                visual.SetOffsetY2((start.y - area.y) as f32)?;
            }
            // A swap translates each app independently. A workspace slide
            // animates their shared parent instead.
            let layer = if swap {
                let layer = unsafe { device.CreateVisual() }?;
                unsafe {
                    layer.AddVisual(&visual, false, None)?;
                }
                let dx = track.end.rect.x - start.x;
                let dy = track.end.rect.y - start.y;
                if dx != 0 {
                    let motion = self.translation(timing, begin, dx)?;
                    unsafe {
                        layer.SetOffsetX(&motion)?;
                    }
                }
                if dy != 0 {
                    let motion = self.translation(timing, begin, dy)?;
                    unsafe {
                        layer.SetOffsetY(&motion)?;
                    }
                }
                layer
            } else {
                visual
            };
            unsafe {
                strip.AddVisual(&layer, false, None)?;
            }
            sources.push((track.window, layer, thumb));
        }

        if !swap {
            let animation = self.translation(timing, begin, dx)?;
            unsafe {
                strip.SetOffsetX(&animation)?;
            }
        }
        unsafe {
            target.handle.SetRoot(&root)?;
            device.Commit()?;
        }
        if let Some(slide) = current {
            slide.sources = sources;
            slide.strip = strip;
            slide.wallpaper = background;
        } else {
            *current = Some(SharedSlide {
                target,
                wallpaper: background,
                strip,
                sources,
            });
        }
        Ok(true)
    }
}

// The last composed frame can target a future presentation. Convert the signed
// QPC delta, discarding stale samples outside two 60 Hz refresh intervals.
fn frame_time_ns(elapsed_ns: u64, frequency: i64, current: i64, frame: i64) -> Option<u64> {
    if frequency <= 0 || current <= 0 || frame <= 0 {
        return None;
    }
    let offset = i128::from(frame - current) * 1_000_000_000 / i128::from(frequency);
    if offset.abs() > 33_333_334 {
        return None;
    }
    elapsed_ns.checked_add_signed(offset as i64)
}

// DComp takes cubics in seconds. Match position and velocity at each knot.
const SEGMENTS: usize = 32;

fn segment(timing: SlideTiming, from: f32, to: f32, i: usize) -> (f64, [f32; 4]) {
    let dx = f64::from(to) - f64::from(from);
    let duration = timing.duration_ns as f64 / 1e9;
    let step = duration / SEGMENTS as f64;
    let a = i as f64 / SEGMENTS as f64;
    let b = (i + 1) as f64 / SEGMENTS as f64;
    let x = timing.sample(a) * dx;
    let delta = timing.sample(b) * dx - x;
    let v0 = timing.derivative(a) * dx / duration;
    let v1 = timing.derivative(b) * dx / duration;
    let c2 = (3.0 * delta / step - 2.0 * v0 - v1) / step;
    let c3 = (v0 + v1 - 2.0 * delta / step) / (step * step);
    (
        a * duration,
        [
            (f64::from(from) + x) as f32,
            v0 as f32,
            c2 as f32,
            c3 as f32,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Easing, MotionConfig, MotionSection};
    use crate::timeline::{FrameStatus, Pose, TrackTarget, TransitionKind};

    #[test]
    fn handoff_policy_mapping_and_dynamic_ramp_complete_inside_move() {
        assert_eq!(ResizeKind::Live.handoff_policy(), HandoffPolicy::Grow);
        assert_eq!(ResizeKind::Reshape.handoff_policy(), HandoffPolicy::Reshape);
        assert_eq!(ResizeKind::Shrink.handoff_policy(), HandoffPolicy::Shrink);

        for ms in [1, 50, 105, 240, 310, 520, 2000] {
            let duration_ns = ms * 1_000_000;
            for kind in [ResizeKind::Live, ResizeKind::Shrink, ResizeKind::Reshape] {
                let mut state = HandoffState::new(0, duration_ns, kind.handoff_policy());
                assert!(state.is_waiting());
                assert_eq!(state.opacity(0), 1.0);
                // Force timeout fallback and verify linear ramp (or clean cut) finishes by duration_ns.
                let (fade_start, fade_ns) = state
                    .poll_transition(duration_ns)
                    .expect("handoff transitions on or before duration end");
                if fade_ns == 0 {
                    assert_eq!(state, HandoffState::Live);
                    assert_eq!(state.opacity(fade_start), 0.0);
                } else {
                    let fade_s = fade_ns as f64 / 1e9;
                    let slope = (-1.0 / fade_s) as f32;
                    for step in 0..=20 {
                        let elapsed_ns = fade_ns * step / 20;
                        let expected =
                            (1.0 + slope * (elapsed_ns as f64 / 1e9) as f32).clamp(0.0, 1.0);
                        assert!((state.opacity(fade_start + elapsed_ns) - expected).abs() < 1e-4);
                    }
                    assert_eq!(state.opacity(fade_start + fade_ns), 0.0);
                }
            }
        }
    }

    #[test]
    fn pixel_wait_uses_one_refresh_for_fresh_growth_and_reshape_and_zero_for_shrink_or_cached() {
        let small = Rect::new(1494, 32, 1354, 1736);
        let large = Rect::new(119, 32, 2729, 1736);
        let column = Rect::new(1953, 32, 895, 1736);
        let row = Rect::new(119, 32, 2729, 858);

        // Fresh growth captures a frozen still behind live and waits one refresh for pixels.
        assert!(should_capture_still(
            false,
            TileMotion::Resize,
            small,
            large,
            false
        ));
        assert!(tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            large,
            false
        ));

        // Cached reversal (`still_covers_end == true`) has zero pixel wait.
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            large,
            true
        ));

        // Pure shrink has zero pixel wait.
        assert!(should_capture_still(
            false,
            TileMotion::Resize,
            large,
            small,
            false
        ));
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            large,
            small,
            false
        ));

        // Reshape in both directions waits one refresh for the growing axis to paint.
        assert!(tile_waits_for_pixels(
            TileMotion::Resize,
            column,
            row,
            false
        ));
        assert!(tile_waits_for_pixels(
            TileMotion::Resize,
            row,
            column,
            false
        ));

        // Cold cross-monitor entering tile captures a frozen still (for edge-clamped
        // gating until WM_DPICHANGED finishes) and waits one refresh; cached Enter
        // (`still_covers_end == true`) skips capture and has zero pixel wait.
        assert!(should_capture_still(
            false,
            TileMotion::Enter,
            small,
            large,
            false
        ));
        assert!(!should_capture_still(
            false,
            TileMotion::Enter,
            small,
            large,
            true
        ));
        assert!(tile_waits_for_pixels(
            TileMotion::Enter,
            small,
            large,
            false
        ));
        assert!(!tile_waits_for_pixels(
            TileMotion::Enter,
            small,
            large,
            true
        ));

        // Leaving tile captures frozen still and never waits for pixels.
        assert!(should_capture_still(
            false,
            TileMotion::Leave,
            small,
            large,
            false
        ));
        assert!(!tile_waits_for_pixels(
            TileMotion::Leave,
            small,
            large,
            false
        ));

        // Opening pop-in skips frozen still.
        assert!(!should_capture_still(
            true,
            TileMotion::Resize,
            small,
            large,
            false
        ));

        // Pure translation (<=2px size delta) skips frozen still and does not wait for pixels.
        let translated = Rect::new(119, 32, 1354, 1736);
        assert!(!should_capture_still(
            false,
            TileMotion::Resize,
            small,
            translated,
            false
        ));
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            translated,
            false
        ));
    }

    #[test]
    fn popin_scale_maps_inset_pose_to_native_size_without_clipping() {
        let end = Rect::new(119, 32, 1354, 1736);
        let start = Pose::enter_popin(end);
        assert_eq!(start.alpha, 0);
        let (sx0, sy0) = popin_scale_factors(start.rect, end);
        assert!((sx0 - 0.87).abs() < 0.01);
        assert!((sy0 - 0.87).abs() < 0.01);
        assert!(((end.width as f32 * sx0) - start.rect.width as f32).abs() < 0.01);
        assert!(((end.height as f32 * sy0) - start.rect.height as f32).abs() < 0.01);
        assert_eq!(popin_scale_factors(end, end), (1.0, 1.0));
    }

    #[test]
    fn growth_uses_live_pixels_and_only_reuses_a_matching_reversal() {
        let end = Rect::new(119, 32, 2729, 1736);
        for old in [
            Rect::new(1494, 32, 1354, 1736),
            Rect::new(119, 32, 2729, 858),
            Rect::new(119, 32, 895, 858),
        ] {
            let kind = ResizeKind::between(old, end, TileMotion::Resize);
            assert_eq!(kind, ResizeKind::Live);
            assert!(!kind.reuse(old, old, end, false));
            assert!(kind.reuse(end, old, end, false));
            assert!(!kind.reuse(end, old, end, true));
        }
    }

    #[test]
    fn no_tile_enlarges_content_on_grow_shrink_or_reshape() {
        let column = Rect::new(1953, 32, 896, 1736);
        let row = Rect::new(119, 32, 2729, 858);

        // Column -> Row (Win + Up): width grows, height shrinks -> only bottom edge inset by 2 px.
        assert_eq!(
            ResizeKind::between(column, row, TileMotion::Resize),
            ResizeKind::Reshape
        );
        assert_eq!(
            ResizeKind::between(column, row, TileMotion::Enter),
            ResizeKind::Live
        );
        assert_eq!(
            reshape_live_clip_inset(column, row),
            (row.width, row.height - RESHAPE_BORDER_INSET_PX)
        );
        let (hold_s, dur_s, slope) =
            reshape_edge_restore_ramp(300_000_000, row.height - 2, row.height).unwrap();
        assert!((hold_s - 0.27).abs() < 1e-9);
        assert!((dur_s - 0.30).abs() < 1e-9);
        assert!(
            ((row.height - 2) as f64 + f64::from(slope) * (dur_s - hold_s) - row.height as f64)
                .abs()
                < 1e-3
        );

        // Row -> Column: width shrinks, height grows -> only right edge inset by 2 px.
        assert_eq!(
            ResizeKind::between(row, column, TileMotion::Resize),
            ResizeKind::Reshape
        );
        assert_eq!(
            reshape_live_clip_inset(row, column),
            (column.width - RESHAPE_BORDER_INSET_PX, column.height)
        );
        assert!(reshape_edge_restore_ramp(300_000_000, column.height, column.height).is_none());

        // Once settled at `to`, no edge is inset.
        assert_eq!(reshape_live_clip_inset(row, row), (row.width, row.height));
        assert_eq!(
            reshape_live_clip_inset(column, column),
            (column.width, column.height)
        );
    }

    #[test]
    fn reshape_preserves_still_behind_live_and_bounds_uncovered_corner() {
        assert!(still_behind_live(ResizeKind::Reshape, false));
        assert!(still_behind_live(ResizeKind::Live, false));
        assert!(!still_behind_live(ResizeKind::Shrink, false));
        assert!(!still_behind_live(ResizeKind::Live, true));

        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: Easing::Balanced,
            reflow_or_swap_ms: 300,
            ..MotionSection::DEFAULT
        });
        let column = Rect::new(1953, 32, 895, 1736);
        let row = Rect::new(119, 32, 2729, 858);
        assert_eq!(column.right(), row.right());
        let work_area = f64::from(row.width) * f64::from(column.height);

        for (from, to) in [(column, row), (row, column)] {
            timeline.start_or_retarget(
                1,
                0,
                TransitionKind::ReflowOrSwap,
                &[TrackTarget {
                    window: WindowId(1),
                    start: Pose::opaque(from),
                    end: Pose::opaque(to),
                    native_scale: false,
                }],
            );
            let base = timeline.resize_timing().unwrap();
            let x_timing = base.with_reshape_axis(from.width > to.width);
            let y_timing = base.with_reshape_axis(from.height > to.height);

            let min_w = f64::from(from.width.min(to.width));
            let min_h = f64::from(from.height.min(to.height));
            let mut max_uncovered_frac = 0.0f64;
            let mut sum_uncovered_frac = 0.0f64;

            for step in 0..=100 {
                let t = step as f64 / 100.0;
                let px = x_timing.sample(t);
                let py = y_timing.sample(t);
                let x = f64::from(from.x) + f64::from(to.x - from.x) * px;
                let w = f64::from(from.width) + f64::from(to.width - from.width) * px;
                let h = f64::from(from.height) + f64::from(to.height - from.height) * py;

                // Right edge stays locked to 0.00 px because x and w share x_timing.
                assert!(
                    ((x + w) - f64::from(from.right())).abs() < 0.01,
                    "step={step} right={} expected={}",
                    x + w,
                    from.right()
                );

                // Both 1:1 `still` (`from`) and 1:1 `_live` (`to`) are anchored at (0, 0),
                // leaving only `(min_w..w) x (min_h..h)` uncovered inside the tile clip.
                let uncovered = (w - min_w).max(0.0) * (h - min_h).max(0.0);
                let uncovered_frac = uncovered / work_area;
                max_uncovered_frac = max_uncovered_frac.max(uncovered_frac);
                sum_uncovered_frac += uncovered_frac;
                assert!(
                    1.0 - uncovered_frac > 0.977,
                    "step={step} covered={:.4}%",
                    (1.0 - uncovered_frac) * 100.0
                );
            }
            assert!(
                max_uncovered_frac < 0.023,
                "max_uncovered_frac={:.4}%",
                max_uncovered_frac * 100.0
            );
            assert!(
                sum_uncovered_frac / 101.0 < 0.011,
                "mean_uncovered_frac={:.4}%",
                (sum_uncovered_frac / 101.0) * 100.0
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn solid_backdrop_surface_creates_and_updates_on_d3d11_dcomp() {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let gpu = D3d11Context::new().expect("D3D11 device creation");
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }
                .expect("DCompositionCreateDevice3");
        let (_visual, backdrop) =
            create_solid_backdrop_with(&gpu, &device, [30, 30, 30, 255], 2729, 1736)
                .expect("create_solid_backdrop_with initial color");
        assert!(!backdrop.colored);
        unsafe { device.Commit() }.expect("initial DComp commit");

        fill_solid_surface_with(&gpu, &backdrop.surface, [77, 179, 51, 255])
            .expect("fill_solid_surface_with updated color");
        unsafe {
            backdrop.fade.SetOpacity2(1.0).expect("backdrop opacity");
            device.Commit().expect("updated DComp commit");
        }

        // Verify the exact BGRA texel lands at (offset.x, offset.y) inside the DComp atlas.
        let mut offset = POINT::default();
        let texture: ID3D11Texture2D =
            unsafe { backdrop.surface.BeginDraw(None, &mut offset) }.expect("BeginDraw readback");
        let x = u32::try_from(offset.x).expect("non-negative x offset");
        let y = u32::try_from(offset.y).expect("non-negative y offset");
        let box_1x1 = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + 1,
            bottom: y + 1,
            back: 1,
        };
        let expected = [77u8, 179, 51, 255];
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe {
            gpu.immediate_context().UpdateSubresource(
                &texture,
                0,
                Some(&box_1x1),
                expected.as_ptr().cast(),
                4,
                4,
            );
            gpu.device()
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .expect("create 1x1 staging texture");
            let staging = staging.expect("staging texture");
            gpu.immediate_context().CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &texture,
                0,
                Some(&box_1x1),
            );
            backdrop.surface.EndDraw().expect("EndDraw readback");
            device.Commit().expect("final DComp commit");
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.immediate_context()
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map staging texture");
            let actual = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), 4);
            let actual = [actual[0], actual[1], actual[2], actual[3]];
            gpu.immediate_context().Unmap(&staging, 0);
            assert_eq!(actual, expected);
        }
        gpu.check_device_healthy()
            .expect("D3D11 device remains healthy after backdrop updates");
    }

    #[test]
    fn compositor_swaps_follow_the_window_curve_and_reverse_at_the_composed_position() {
        let mut timeline = MotionTimeline::with_capacity(2);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: Easing::Linear,
            workspace_easing: Easing::EaseOut,
            reflow_or_swap_ms: 300,
            ..MotionSection::DEFAULT
        });
        let area = Rect::new(105, 18, 2757, 1764);
        let a = Pose::opaque(Rect::new(119, 32, 1354, 1736));
        let b = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
        let tile = |id, start, end| TrackTarget {
            window: WindowId(id),
            start,
            end,
            native_scale: false,
        };
        timeline.start_or_retarget(
            1,
            0,
            TransitionKind::ReflowOrSwap,
            &[tile(1, a, b), tile(2, b, a)],
        );
        let timing = timeline.swap_timing(area, Some(120), true).unwrap();
        assert_eq!(timing.sample(0.25), 0.25);
        assert!(
            timeline
                .swap_timing(Rect::new(-1022, 10, 1012, 1900), Some(60), false)
                .is_none()
        );
        timeline.sync_composed_pose(70_000_000, 75_000_000);
        timeline.start_or_retarget(
            2,
            70_000_000,
            TransitionKind::ReflowOrSwap,
            &[tile(1, b, a), tile(2, a, b)],
        );
        let start: Vec<_> = timeline.slide_targets().map(|t| t.start).collect();
        assert_eq!(
            start,
            [Pose::interpolate(a, b, 0.25), Pose::interpolate(b, a, 0.25)]
        );
        let mut frame = Vec::new();
        timeline.evaluate_frame(370_000_000, &mut frame);
        assert_eq!([frame[0].pose, frame[1].pose], [a, b]);
        timeline.start_or_retarget(
            3,
            380_000_000,
            TransitionKind::ReflowOrSwap,
            &[
                tile(1, a, b),
                tile(2, b, Pose::opaque(Rect::new(119, 32, 2729, 858))),
            ],
        );
        assert!(timeline.swap_timing(area, Some(120), true).is_none());
    }

    #[test]
    fn resize_segments_keep_the_mixed_dpi_clip_and_edges_on_one_clock() {
        let mut timeline = MotionTimeline::with_capacity(1);
        let start = Rect::new(1494, 32, 1354, 1736);
        let end = Rect::new(119, 32, 2729, 1736);
        let grow = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(start),
            end: Pose::opaque(end),
            native_scale: true,
        };
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: Easing::Balanced,
            monitor_transfer_ms: 520,
            ..MotionSection::DEFAULT
        });
        timeline.start_or_retarget(1, 0, TransitionKind::MonitorTransfer, &[grow]);
        timeline.wait_for_resize_frame(4_000_000, 60);
        let clock = timeline.resize_timing().unwrap();
        assert_eq!(clock.start_ns + clock.duration_ns, 520_000_000);
        for i in 0..120 {
            let t = i as f64 / 120.;
            let value = |a: f32, b: f32| {
                let (offset, coeffs) = segment(clock, a, b, i * SEGMENTS / 120);
                let [x, v, c, d] = coeffs.map(f64::from);
                let dt = t * clock.duration_ns as f64 / 1e9 - offset;
                x + dt * (v + dt * (c + dt * d))
            };
            let left = value(1494., 119.);
            let width = value(1354., 2729.);
            let incoming = value(2757., 14.);
            let outgoing = value(503., 1012.);
            assert!((left + width - 2848.).abs() < 0.01);
            assert!((1354. - 0.01..=2729. + 0.01).contains(&width));
            assert!((incoming - (2757. - 2743. * clock.sample(t))).abs() < 0.01);
            assert!((outgoing - (503. + 509. * clock.sample(t))).abs() < 0.01);
        }
        timeline.sync_composed_pose(150_000_000, 155_000_000);
        let visible = Pose::interpolate(
            grow.start,
            grow.end,
            clock.sample((155_000_000 - clock.start_ns) as f64 / clock.duration_ns as f64),
        );
        timeline.start_or_retarget(
            2,
            150_000_000,
            TransitionKind::MonitorTransfer,
            &[TrackTarget {
                start: grow.end,
                end: grow.start,
                ..grow
            }],
        );
        assert_eq!(timeline.slide_targets().next().unwrap().start, visible);
        timeline.cancel();
        assert!(timeline.resize_timing().is_none());
    }

    #[test]
    fn growth_waits_for_the_slow_display_without_moving_the_deadline() {
        let mut timeline = MotionTimeline::with_capacity(1);
        let kind = TransitionKind::MonitorTransfer;
        let mut grow = tile(0);
        grow.start.rect.width = 488;
        timeline.start_or_retarget(1, 0, kind, &[grow]);
        timeline.wait_for_resize_frame(4_000_000, 60);
        let mut frame = Vec::new();
        timeline.evaluate_frame(20_000_000, &mut frame);
        assert_eq!(frame[0].pose, grow.start);
        timeline.evaluate_frame(30_000_000, &mut frame);
        assert!(frame[0].pose.rect.width > 488);
        assert!(matches!(
            timeline.evaluate_frame(kind.duration_ns(), &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, grow.end);
    }

    fn tile(dx: i32) -> TrackTarget {
        TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(0, 0, 2757, 1764)),
            end: Pose::opaque(Rect::new(dx, 0, 2757, 1764)),
            native_scale: false,
        }
    }

    fn slide(easing: Easing, duration_ms: u64) -> MotionTimeline {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            workspace_easing: easing,
            workspace_switch_ms: duration_ms,
            compositor_slides: true,
            ..MotionSection::default()
        });
        timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
        timeline.set_slide_refresh(Some(120));
        timeline
    }

    #[test]
    fn composition_clock_accepts_signed_lead_and_rejects_stale_or_invalid_samples() {
        let ns = |frame| frame_time_ns(100_000_000, 10_000_000, 1_000_000, frame);
        assert_eq!(ns(1_168_424), Some(116_842_400));
        assert_eq!(ns(950_000), Some(95_000_000));
        assert_eq!(ns(1_000_000), Some(100_000_000));
        assert_eq!(ns(0), None);
        assert_eq!(ns(1_400_000), None);
        assert_eq!(ns(600_000), None);
        assert_eq!(frame_time_ns(0, 10_000_000, 2, 1), None);
        assert_eq!(frame_time_ns(u64::MAX, 10_000_000, 1, 2), None);
        assert_eq!(frame_time_ns(1, 0, 1, 2), None);
        assert_eq!(frame_time_ns(1, 100, -1, 2), None);
    }

    #[test]
    fn native_redirect_uses_the_composed_pose_and_preserves_deadline_and_speed() {
        // A measured reversal arrived 139.6268 ms into a 120 Hz slide. The
        // previous tree already had a frame in flight for 156.4692 ms.
        let command = 139_626_800;
        let composed = frame_time_ns(command, 10_000_000, 1_000_000, 1_168_424).unwrap();
        for destination in [0, 5514] {
            let mut tl = slide(Easing::Balanced, 500);
            let original = tl.compositor_timing(Some(120)).unwrap();
            tl.commit_slide_timing(original);
            let mut frame = Vec::new();
            tl.evaluate_frame(command - 8_333_333, &mut frame);
            let stale = frame[0].pose.rect.x;
            tl.sync_composed_pose(command, composed);
            tl.start_or_retarget(
                2,
                command,
                TransitionKind::WorkspaceSwitch,
                &[tile(destination)],
            );
            let after = tl.compositor_timing(Some(120)).unwrap();
            assert_eq!(after.start_ns, composed);
            assert_eq!(after.start_ns + after.duration_ns, command + 500_000_000);
            let t = (composed - original.start_ns) as f64 / original.duration_ns as f64;
            let start_x = tl.slide_targets().next().unwrap().start.rect.x;
            assert_eq!(start_x, (2757.0 * original.sample(t)).round() as i32);
            assert!(start_x - stale > 240);
            if destination == 5514 {
                let old_speed = original.derivative(t) * 2757.0 / original.duration_ns as f64;
                let new_speed = after.derivative(0.0) * (destination - start_x) as f64
                    / after.duration_ns as f64;
                assert!((old_speed - new_speed).abs() < 1e-12);
            }
            tl.commit_slide_timing(after);
            tl.evaluate_frame(composed, &mut frame);
            assert_eq!(frame[0].pose.rect.x, start_x);
            tl.evaluate_frame(composed + 8_333_333, &mut frame);
            let dx = frame[0].pose.rect.x - start_x;
            assert!(if destination == 0 {
                (-4..0).contains(&dx)
            } else {
                (65..=100).contains(&dx)
            });
            tl.evaluate_frame(command + 500_000_000, &mut frame);
            assert_eq!(frame[0].pose.rect.x, destination);
            assert!(!tl.is_active());
        }
    }

    #[test]
    fn future_sample_near_completion_keeps_native_tree_until_the_real_deadline() {
        let mut tl = slide(Easing::Balanced, 500);
        tl.commit_slide_timing(tl.compositor_timing(Some(120)).unwrap());
        tl.sync_composed_pose(495_000_000, 510_000_000);
        assert!(tl.is_active());
        assert_eq!(
            tl.interrupted_slide(495_000_000).next().unwrap().1,
            tile(2757).end
        );
        let mut frame = Vec::new();
        tl.evaluate_frame(500_000_000, &mut frame);
        assert!(!tl.is_active());
    }

    #[test]
    fn opt_out_cancels_the_existing_slide_and_leaves_fallback_enabled() {
        let off = MotionConfig::from_toml_str("[motion]").unwrap().motion;
        assert!(!off.compositor_slides);
        let mut timeline = slide(Easing::Balanced, 500);
        timeline.set_motion(off);
        assert!(!timeline.is_active());
        timeline.start_or_retarget(2, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
        timeline.set_slide_refresh(Some(120));
        assert!(timeline.compositor_timing(Some(120)).is_none());
        let mut frame = Vec::new();
        timeline.evaluate_frame(0, &mut frame);
        assert!(frame[0].pose.rect.x > 0);
        let on = MotionConfig::from_toml_str("[motion]\ncompositor_slides = true")
            .unwrap()
            .motion;
        timeline.set_motion(on);
        timeline.start_or_retarget(3, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
        assert!(timeline.compositor_timing(Some(120)).is_some());
    }

    #[test]
    fn presentation_offset_is_bounded_and_keeps_the_native_and_model_deadlines_equal() {
        for (duration_ms, hz) in [
            (500, Some(120)),
            (500, Some(60)),
            (40, Some(30)),
            (1, Some(120)),
            (500, None),
        ] {
            let mut timeline = slide(Easing::Balanced, duration_ms);
            let timing = timeline.compositor_timing(hz).unwrap();
            let end_ns = duration_ms * 1_000_000;
            assert_eq!(timing.start_ns + timing.duration_ns, end_ns);
            assert!(timing.start_ns <= (end_ns / 20).min(16_666_667));
            if hz.is_none() {
                assert_eq!(timing.start_ns, 0);
            }
            timeline.commit_slide_timing(timing);
            let mut frame = Vec::new();
            if duration_ms == 500 && hz == Some(120) {
                timeline.evaluate_frame(16_666_667, &mut frame);
                assert!((40..=45).contains(&frame[0].pose.rect.x));
            }
            assert!(matches!(
                timeline.evaluate_frame(end_ns - 1, &mut frame),
                FrameStatus::Active { .. }
            ));
            assert!(matches!(
                timeline.evaluate_frame(end_ns, &mut frame),
                FrameStatus::Completed { .. }
            ));
            assert_eq!(frame[0].pose, tile(2757).end);
        }
    }

    #[test]
    fn native_cubics_follow_the_timeline_on_fresh_and_redirected_slides() {
        for easing in [
            Easing::Balanced,
            Easing::EaseOut,
            Easing::Linear,
            Easing::Smooth,
        ] {
            let mut timeline = slide(easing, 500);
            let mut frame = Vec::new();
            let mut previous = None;
            for (generation, dest_x) in [(1, 2757), (2, 5514), (3, 0)] {
                let start_ns = (generation - 1) * 100_000_000;
                if generation > 1 {
                    timeline.start_or_retarget(
                        generation,
                        start_ns,
                        TransitionKind::WorkspaceSwitch,
                        &[tile(dest_x)],
                    );
                    timeline.set_slide_refresh(Some(120));
                }
                let timing = timeline.compositor_timing(Some(120)).unwrap();
                timeline.commit_slide_timing(timing);
                let track = timeline.slide_targets().next().unwrap();
                if let Some(last) = previous {
                    assert_eq!(track.start, last);
                    assert_eq!(timing.start_ns, start_ns);
                }
                let dx = track.end.rect.x - track.start.rect.x;
                for tick in 0..=12 {
                    let now_ns = start_ns + tick * 1_000_000_000 / 120;
                    timeline.evaluate_frame(now_ns, &mut frame);
                    let elapsed = now_ns.saturating_sub(timing.start_ns);
                    let i = elapsed * SEGMENTS as u64 / timing.duration_ns;
                    let (offset, coeffs) = segment(timing, 0., dx as f32, i as usize);
                    let t = elapsed as f64 / 1e9 - offset;
                    let [a, b, c, d] = coeffs.map(f64::from);
                    let expected = f64::from(track.start.rect.x) + a + t * (b + t * (c + t * d));
                    assert!((expected - f64::from(frame[0].pose.rect.x)).abs() < 0.51);
                    previous = Some(frame[0].pose);
                }
            }
        }
    }

    #[test]
    fn shrink_handoff_holds_full_opacity_until_86_percent_for_full_portrait_motion() {
        // Shrink tiles keep `still` on top and never wait for pixels or WGC probes.
        assert_eq!(
            tile_handoff_policy(ResizeKind::Shrink, false),
            HandoffPolicy::Shrink
        );
        assert!(!still_behind_live(ResizeKind::Shrink, false));
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            Rect::new(119, 32, 2729, 1736),
            Rect::new(1494, 32, 1354, 1736),
            false
        ));

        // Simulate a 60 Hz portrait shrink across typical durations (e.g. 520 ms = ~31 frames).
        for duration_ms in [120u64, 300, 520] {
            let duration_ns = duration_ms * 1_000_000;
            let (hold_s, dur_s, slope) = shrink_opacity_ramp(duration_ns).unwrap();
            assert!((hold_s - dur_s * 0.86).abs() < 1e-12);
            assert!((dur_s - duration_ms as f64 / 1000.0).abs() < 1e-12);

            let eval_ramp = |t_s: f64| -> f32 {
                if t_s < hold_s {
                    1.0
                } else if t_s >= dur_s {
                    0.0
                } else {
                    (1.0 + slope * (t_s - hold_s) as f32).clamp(0.0, 1.0)
                }
            };

            let mut state = HandoffState::new(0, duration_ns, HandoffPolicy::Shrink);
            // Early readiness signals during Shrink are ignored until 86%.
            assert_eq!(state.mark_ready(16_000_000), None);
            assert_eq!(state.mark_ready(duration_ns * 85 / 100), None);

            let hold_ns = duration_ns * 86 / 100;
            let frame_ns = 1_000_000_000u64 / 60;
            let mut full_opacity_frames = 0u32;
            let mut prev_opacity = 1.0f32;
            let mut t_ns = 0u64;
            while t_ns < hold_ns {
                let ramp_op = eval_ramp(t_ns as f64 / 1e9);
                assert_eq!(state.poll_transition(t_ns), None);
                assert_eq!(ramp_op, 1.0);
                assert_eq!(state.opacity(t_ns), 1.0);
                full_opacity_frames += 1;
                t_ns += frame_ns;
            }
            assert!(state.poll_transition(hold_ns).is_some());
            while t_ns < duration_ns {
                let ramp_op = eval_ramp(t_ns as f64 / 1e9);
                let state_op = state.opacity(t_ns);
                assert!((ramp_op - state_op).abs() < 1e-3);
                assert!(ramp_op <= prev_opacity + 1e-5);
                prev_opacity = ramp_op;
                t_ns += frame_ns;
            }
            assert_eq!(eval_ramp(dur_s), 0.0);
            if duration_ms == 520 {
                // At 60 Hz over 520 ms, >=27 frames stay at opacity 1.0 before the 86%..100% ramp.
                assert!(full_opacity_frames >= 27, "frames={full_opacity_frames}");
            }
        }
    }

    #[test]
    fn growth_and_reshape_stacking_and_policy_match_cached_vs_fresh_stills() {
        let small = Rect::new(1494, 32, 1354, 1736);
        let large = Rect::new(119, 32, 2729, 1736);
        let near_large = Rect::new(119, 32, 2727, 1738);
        let column = Rect::new(1953, 32, 895, 1736);
        let row = Rect::new(119, 32, 2729, 858);

        // Fresh growth still is captured at `small` (does NOT cover `large`):
        // stacked behind `_live` with 1-refresh pixel wait.
        let fresh_covers_end = still_covers_end_rect(small, large);
        assert!(!fresh_covers_end);
        assert_eq!(
            tile_handoff_policy(ResizeKind::Live, fresh_covers_end),
            HandoffPolicy::Grow
        );
        assert!(still_behind_live(ResizeKind::Live, fresh_covers_end));
        assert!(tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            large,
            fresh_covers_end
        ));

        // Cached reversal still matches `large` (within <= 2 px):
        // stacked on top of `_live` with zero pixel wait.
        for cached in [large, near_large] {
            let covers_end = still_covers_end_rect(cached, large);
            assert!(covers_end);
            assert_eq!(
                tile_handoff_policy(ResizeKind::Live, covers_end),
                HandoffPolicy::GrowCached
            );
            assert!(!still_behind_live(ResizeKind::Live, covers_end));
            assert!(!tile_waits_for_pixels(
                TileMotion::Resize,
                small,
                large,
                covers_end
            ));
        }

        // Reshape stacks `still` behind `_live` and waits one refresh for the growing axis.
        let reshape_covers_end = still_covers_end_rect(column, row);
        assert!(!reshape_covers_end);
        assert_eq!(
            tile_handoff_policy(ResizeKind::Reshape, reshape_covers_end),
            HandoffPolicy::Reshape
        );
        assert!(still_behind_live(ResizeKind::Reshape, reshape_covers_end));
        assert!(tile_waits_for_pixels(
            TileMotion::Resize,
            column,
            row,
            reshape_covers_end
        ));
    }

    #[test]
    fn edge_fill_strips_cover_growing_axes_inside_dwm_border_with_zero_seam() {
        // Horizontal grow (e.g. Electron 1354x1736 -> 2729x1736) or Win+Up Reshape (1354x1736 -> 2729x858).
        let col = Rect::new(119, 32, 1354, 1736);
        let (r, b, c) = compute_edge_fill_strips(col, 2729, 1736);
        let r = r.expect("horizontal grow must create right edge strip");
        assert!(b.is_none());
        assert!(c.is_none());
        assert_eq!(r.source, Rect::new(1349, 0, 2, 1736));
        assert!(r.stretch_x && !r.stretch_y);
        // Strip ends at x=1351, strictly inside the 2 px DWM border at 1352..1354.
        assert_eq!(still_growing_edge_clip(col, 2729, 1736), Some((1351, 1736)));

        // Vertical grow (Rows -> Columns: 2729x858 -> 1354x1736).
        let row = Rect::new(119, 32, 2729, 858);
        let (r, b, c) = compute_edge_fill_strips(row, 2729, 1736);
        assert!(r.is_none());
        let b = b.expect("vertical grow must create bottom edge strip");
        assert!(c.is_none());
        assert_eq!(b.source, Rect::new(0, 853, 2729, 2));
        assert!(!b.stretch_x && b.stretch_y);
        assert_eq!(still_growing_edge_clip(row, 2729, 1736), Some((2729, 855)));

        // 2D grow creates right, bottom, and corner strips.
        let quad = Rect::new(0, 0, 800, 600);
        let (r, b, c) = compute_edge_fill_strips(quad, 2729, 1736);
        assert!(r.is_some() && b.is_some());
        let c = c.expect("2D grow must create corner strip");
        assert_eq!(c.source, Rect::new(795, 595, 2, 2));
        assert!(c.stretch_x && c.stretch_y);
        assert_eq!(still_growing_edge_clip(quad, 2729, 1736), Some((797, 597)));

        // Pure shrink and tiny windows produce no edge fills and never underflow.
        assert_eq!(compute_edge_fill_strips(col, 800, 900), (None, None, None));
        assert_eq!(still_growing_edge_clip(col, 800, 900), None);
        let tiny = Rect::new(0, 0, 4, 4);
        assert_eq!(compute_edge_fill_strips(tiny, 100, 100), (None, None, None));
        assert_eq!(still_growing_edge_clip(tiny, 100, 100), None);
    }

    #[test]
    fn post_slide_hold_and_cold_enter_min_hold_cover_electron_dpi_settle() {
        let start = 1_000 * 1_000_000;
        let dur = 520 * 1_000_000;
        let slide_end = start + dur;

        let mut cold =
            HandoffState::new(0, dur, HandoffPolicy::Grow).with_min_hold(COLD_ENTER_MIN_HOLD_NS);
        // Stale pre-WM_DPICHANGED readiness at 18 ms must not reveal live early.
        assert_eq!(cold.mark_ready(18 * 1_000_000), None);
        assert!(cold.is_waiting());
        assert_eq!(
            cold.poll_transition(COLD_ENTER_MIN_HOLD_NS),
            Some((COLD_ENTER_MIN_HOLD_NS, 0))
        );
        assert!(!cold.is_waiting());

        // Slow Electron transfer: paints at 570 ms, sidebar reopens by 700 ms, fades 700..732 ms.
        let mut slow = PostSlideHold::new(start, dur);
        assert!(slow.is_active());
        assert_eq!(
            slow.probe_window(),
            Some((
                start + ENTER_PROBE_DELAY_NS,
                slide_end + ENTER_SETTLE_MAX_EXTRA_NS
            ))
        );
        assert_eq!(slow.poll(slide_end), None);
        assert!(slow.is_active());
        slow.mark_ready(start + 570 * 1_000_000);
        assert_eq!(slow.probe_window(), None);
        assert_eq!(slow.poll(start + 699 * 1_000_000), None);
        assert_eq!(
            slow.poll(start + 700 * 1_000_000),
            Some((start + 700 * 1_000_000, ENTER_HANDOFF_FADE_NS))
        );
        assert!(slow.is_active());
        assert_eq!(slow.poll(start + 731 * 1_000_000), None);
        assert!(slow.is_active());
        assert_eq!(slow.poll(start + 732 * 1_000_000), None);
        assert!(!slow.is_active());

        // Fast Chrome transfer: ready at 190 ms -> fades immediately when slide arrives at 520 ms.
        let mut fast = PostSlideHold::new(start, dur);
        fast.mark_ready(start + 190 * 1_000_000);
        assert_eq!(fast.poll(slide_end - 1), None);
        assert_eq!(
            fast.poll(slide_end),
            Some((slide_end, ENTER_HANDOFF_FADE_NS))
        );
        assert_eq!(fast.poll(slide_end + ENTER_HANDOFF_FADE_NS), None);
        assert!(!fast.is_active());

        // Hung app: bounded cap releases at slide_end + ENTER_SETTLE_MAX_EXTRA_NS.
        let mut hung = PostSlideHold::new(start, dur);
        let cap = slide_end + ENTER_SETTLE_MAX_EXTRA_NS;
        assert_eq!(hung.poll(cap - 1), None);
        assert_eq!(hung.poll(cap), Some((cap, ENTER_HANDOFF_FADE_NS)));
        assert_eq!(hung.poll(cap + ENTER_HANDOFF_FADE_NS), None);
        assert!(!hung.is_active());
    }
}

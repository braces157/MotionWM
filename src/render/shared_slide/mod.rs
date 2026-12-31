//! DirectComposition workspace slides and clipped window resize previews.
//! The normal timeline still owns redirection, deadlines and source lifetimes.

use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::OnceLock;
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
    DWM_TNP_VISIBLE, DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DwmGetWindowAttribute,
    DwmUnregisterThumbnail,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
use windows::core::{HRESULT, IUnknown, Interface, PCSTR, Result, w};

use super::d3d11::D3d11Context;
use super::gpu_cache::{CACHE_ENTRY_TTL, GpuSurfaceCache};
use super::readiness::{HandoffPolicy, HandoffState, ProbeTarget, RedrawReady};
use crate::layout::{Rect, ResizeAxis, WindowId};
use crate::timeline::{
    MotionTimeline, Pose, SlideTiming, TrackTarget, compute_desktop_background_crop,
};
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
        // A destination-sized image cannot cover the wide or tall first frame
        // of a shrink. Reuse only an image of the current source in that case.
        saved.max_boundary_delta(frame) <= 2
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

pub(super) fn trace_handoff_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MOTIONWM_TRACE_HANDOFF")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

pub(super) struct ResizeScene {
    pub(super) generation: u64,
    monitor_transfer: bool,
    interrupted_repaint: bool,
    pub(super) waiting_for_pixels: bool,
    pub(super) phase: ScenePhase,
    dpi_x: u32,
    frame_period_ns: u64,
    corner_radius_px: f32,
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
    divider_border: Option<DividerBorder>,
    live_clip: Option<IDCompositionRectangleClip>,
    live_fade: Option<IDCompositionEffectGroup>,
    live_handoff: Option<HandoffState>,
    live: Option<LiveImage>,
    still: Option<Still>,
    /// Optional cached destination-sized backing surface (e.g. Columns surface
    /// held behind a Rows still during Reshape so newly exposed bottom/right
    /// regions show real UI instead of stretched edge strips or flat fills).
    end_backing: Option<Still>,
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

struct LiveImage {
    hwnd: isize,
    visual: IDCompositionVisual2,
    _image: Thumbnail,
    origin: (i32, i32),
}

impl ResizeTile {
    fn handoff_policy(&self) -> HandoffPolicy {
        tile_handoff_policy(self.kind, self.still_covers_end)
    }

    // rcSource is relative to the raw HWND. After WM_DPICHANGED the invisible
    // resize border can be a different width than when we made the thumbnail.
    fn refresh_enter_crop(&mut self, device: &SlideDevice, destination: HWND) -> Result<bool> {
        if self.motion == TileMotion::Enter
            && let Some(live) = &mut self.live
            && let Some(raw) = Win32Backend::raw_window_rect(live.hwnd)
            && let Some(frame) = Win32Backend::new().extended_frame_bounds(live.hwnd)
            && still_covers_end_rect(frame, self.end_rect)
        {
            let left = (frame.x - raw.x).max(0);
            let top = (frame.y - raw.y).max(0);
            if live.origin == (left, top) {
                return Ok(false);
            }
            // Shared visuals keep their initial crop. Replace only the hidden
            // live layer, preserving its position relative to the frozen one.
            let crop = Rect::new(left, top, self.end_rect.width, self.end_rect.height);
            let Ok((visual, image)) = device.thumbnail(
                destination,
                HWND(live.hwnd as *mut _),
                crop,
                crop.width,
                crop.height,
                false,
            ) else {
                return Ok(false);
            };
            unsafe {
                if let Some(effect) = &self.live_fade {
                    visual.SetEffect(effect)?;
                }
                self.group.AddVisual(&visual, true, &live.visual)?;
                self.group.RemoveVisual(&live.visual)?;
            }
            live.visual = visual;
            live._image = image;
            live.origin = (left, top);
            return Ok(true);
        }
        Ok(false)
    }
}

fn still_covers_end_rect(still_frame: Rect, end_rect: Rect) -> bool {
    still_frame.width.abs_diff(end_rect.width) <= 2
        && still_frame.height.abs_diff(end_rect.height) <= 2
}

fn hold_cached_image(motion: TileMotion, covers_end: bool, from: Rect, to: Rect) -> bool {
    covers_end
        && (motion == TileMotion::Enter
            || (motion == TileMotion::Resize && (to.width > from.width || to.height > from.height)))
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
    kind != ResizeKind::Live || !still_covers_end
}

const DEFAULT_RESHAPE_BACKDROP_BGRA: [u8; 4] = [28, 22, 24, 255];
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

impl EdgeStripSpec {
    fn crop(self, reshape: bool) -> Rect {
        // A terminal's last visible row can contain text. Extending that row
        // down the pane turns every glyph into a column of stripes.
        let mut crop = self.source;
        if self.stretch_y {
            crop.x += (crop.width - 16).max(0);
        } else if reshape {
            crop.y += (crop.height - 16).max(0);
            crop.x = (crop.x - 16).max(0);
        } else {
            return crop;
        }
        Rect::new(crop.x, crop.y, 1, 1)
    }
}

struct EdgeFillVisual {
    scale: IDCompositionScaleTransform,
    spec: EdgeStripSpec,
    _image: Thumbnail,
}

// The fixed top and left borders are already in the still. Keep the opposite
// edge at native thickness as the parent clip expands or contracts.
struct DividerBorder {
    visual: IDCompositionVisual2,
    _image: Thumbnail,
    axis: ResizeAxis,
    thickness: i32,
}

fn divider_border_crop(frame: Rect, end: Rect, thickness: i32) -> Option<(ResizeAxis, Rect)> {
    if thickness <= 0 || thickness >= frame.width.min(frame.height) {
        return None;
    }
    match (frame.width != end.width, frame.height != end.height) {
        (true, false) => Some((
            ResizeAxis::Width,
            Rect::new(frame.width - thickness, 0, thickness, frame.height),
        )),
        (false, true) => Some((
            ResizeAxis::Height,
            Rect::new(0, frame.height - thickness, frame.width, thickness),
        )),
        _ => None,
    }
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
/// that cover the growing axes while the application repaints.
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

const COLD_ENTER_MIN_HOLD_NS: u64 = 60 * 1_000_000;
const ENTER_PROBE_DELAY_NS: u64 = 35 * 1_000_000;
const ENTER_SIDEBAR_GRACE_NS: u64 = 16 * 1_000_000;
const ENTER_SETTLE_MAX_EXTRA_NS: u64 = 280 * 1_000_000;
/// Minimum total repaint budget from command start for large growth or reshape
/// transitions (e.g. Split -> Empty Workspace at 180 ms motion, or Rows -> Columns
/// at 330 ms motion) where Electron needs ~416–510 ms to repaint the new pane.
const LARGE_REFLOW_MIN_BUDGET_NS: u64 = 580 * 1_000_000;
/// Maximum post-slide hold budget for rapidly reversed expanding neighbors where
/// a delayed queued narrow resize can clear and repaint as late as ~640–765 ms.
const REVERSAL_SETTLE_MAX_EXTRA_NS: u64 = 580 * 1_000_000;
const ENTER_HANDOFF_FADE_NS: u64 = 16 * 1_000_000;
const REPAINT_LIMIT_NS: u64 = 120 * 1_000_000;
const RESIZE_PRESENT_GRACE_MIN_NS: u64 = 8 * 1_000_000;
const RESIZE_PRESENT_GRACE_MAX_NS: u64 = 17 * 1_000_000;
const REVERSAL_PRESENT_GRACE_NS: u64 = 16 * 1_000_000;
const LARGE_REFLOW_DELTA_PX: i32 = 180;

pub(super) fn monitor_frame_period_ns(refresh_hz: Option<u32>) -> u64 {
    refresh_hz
        .filter(|&hz| hz > 1)
        .map_or(RESIZE_PRESENT_GRACE_MAX_NS, |hz| {
            (1_000_000_000u64 / u64::from(hz))
                .clamp(RESIZE_PRESENT_GRACE_MIN_NS, RESIZE_PRESENT_GRACE_MAX_NS)
        })
}

pub(super) fn window_corner_radius_px(dpi_x: u32, rounded_corners: bool) -> f32 {
    if !rounded_corners || dpi_x == 0 {
        0.0
    } else {
        // Windows 11 DWMWCP_ROUND radius is 8 logical pixels scaled by monitor DPI.
        8.0 * (dpi_x as f32 / 96.0)
    }
}

/// Motion ends on time. Keep the last image at its destination until the
/// resized client has painted, with a bounded wait if capture is unavailable.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum PostSlideHold {
    Reflow {
        not_before_ns: u64,
        release_ns: u64,
    },
    Resize {
        end_ns: u64,
        release_ns: u64,
        present_grace_ns: u64,
    },
    WaitingForLive {
        slide_end_ns: u64,
        max_release_ns: u64,
        not_before_ns: u64,
    },
    ReversedGrowth {
        start_ns: u64,
        end_ns: u64,
        release_ns: u64,
        present_grace_ns: u64,
    },
    FadingOut {
        done_at_ns: u64,
    },
    Done,
}

impl PostSlideHold {
    // Rapid reversals can leave more than one DPI resize queued on the client
    // thread. Extend only the safety ceiling, never the ready path.
    fn interrupted_transfer(mut self) -> Self {
        match &mut self {
            Self::Reflow { release_ns, .. } => {
                *release_ns = release_ns.saturating_add(ENTER_SETTLE_MAX_EXTRA_NS / 2);
            }
            Self::WaitingForLive {
                slide_end_ns,
                max_release_ns,
                ..
            } => {
                let cap = slide_end_ns.saturating_add(REVERSAL_SETTLE_MAX_EXTRA_NS);
                *max_release_ns = (*max_release_ns).max(cap);
            }
            Self::ReversedGrowth {
                end_ns, release_ns, ..
            } => {
                *release_ns = end_ns.saturating_add(REVERSAL_SETTLE_MAX_EXTRA_NS);
            }
            _ => {}
        }
        self
    }

    fn reflow(
        start_ns: u64,
        duration_ns: u64,
        motion: TileMotion,
        monitor_transfer: bool,
        large_reflow: bool,
    ) -> Self {
        let end_ns = start_ns.saturating_add(duration_ns);
        let release_ns = if monitor_transfer || large_reflow {
            end_ns
                .saturating_add(ENTER_SETTLE_MAX_EXTRA_NS)
                .max(start_ns.saturating_add(LARGE_REFLOW_MIN_BUDGET_NS))
        } else {
            end_ns.saturating_add(REPAINT_LIMIT_NS)
        };
        Self::Reflow {
            not_before_ns: if motion == TileMotion::Enter {
                start_ns.saturating_add(COLD_ENTER_MIN_HOLD_NS.min(duration_ns))
            } else {
                0
            },
            release_ns,
        }
    }

    fn resize(end_ns: u64, frame_period_ns: u64) -> Self {
        Self::Resize {
            end_ns,
            release_ns: end_ns.saturating_add(REPAINT_LIMIT_NS),
            present_grace_ns: frame_period_ns
                .clamp(RESIZE_PRESENT_GRACE_MIN_NS, RESIZE_PRESENT_GRACE_MAX_NS),
        }
    }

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

    // Full -> narrow -> full can briefly deliver a painted frame of the first
    // full layout, followed by the delayed narrow frame. Probe concurrently
    // from the start with QPC dwell confirmation and a tight <=120 ms post-slide cap.
    fn protect_reversed_growth(&mut self, start_ns: u64, frame_period_ns: u64) {
        if let Self::WaitingForLive { slide_end_ns, .. } = *self {
            *self = Self::ReversedGrowth {
                start_ns,
                end_ns: slide_end_ns,
                release_ns: slide_end_ns.saturating_add(REVERSAL_SETTLE_MAX_EXTRA_NS),
                present_grace_ns: frame_period_ns.max(REVERSAL_PRESENT_GRACE_NS),
            };
        }
    }

    fn mark_ready(&mut self, now_ns: u64, frame_ns: Option<u64>) -> Option<(u64, u64)> {
        let observed_ns = frame_ns.unwrap_or(now_ns).min(now_ns);
        if let Self::Reflow { release_ns, .. } = self {
            *release_ns = (*release_ns).min(now_ns.saturating_add(ENTER_HANDOFF_FADE_NS));
            return None;
        }
        if let Self::Resize {
            end_ns,
            release_ns,
            present_grace_ns,
        }
        | Self::ReversedGrowth {
            end_ns,
            release_ns,
            present_grace_ns,
            ..
        } = self
        {
            // Anchor presentation grace to the actual compositor capture timestamp
            // so already-painted frames release right at motion end with zero stall.
            let presented = observed_ns.saturating_add(*present_grace_ns);
            *release_ns = (*release_ns).min(presented.max(*end_ns));
            return None;
        }
        if let Self::WaitingForLive {
            slide_end_ns,
            max_release_ns,
            ..
        } = *self
        {
            // Schedule against the compositor clock now, so an early repaint
            // finishes its synchronized crossfade right on the last motion frame.
            let fade_start_ns = observed_ns
                .saturating_add(ENTER_SIDEBAR_GRACE_NS)
                .max(slide_end_ns.saturating_sub(ENTER_HANDOFF_FADE_NS))
                .min(max_release_ns)
                .max(now_ns);
            return Some(self.start_fade(fade_start_ns));
        }
        None
    }

    fn start_fade(&mut self, start_ns: u64) -> (u64, u64) {
        *self = Self::FadingOut {
            done_at_ns: start_ns.saturating_add(ENTER_HANDOFF_FADE_NS),
        };
        (start_ns, ENTER_HANDOFF_FADE_NS)
    }

    fn poll(&mut self, now_ns: u64) -> Option<(u64, u64)> {
        match *self {
            Self::Resize { release_ns, .. }
            | Self::ReversedGrowth { release_ns, .. }
            | Self::Reflow { release_ns, .. }
                if now_ns >= release_ns =>
            {
                *self = Self::Done;
                None
            }
            Self::WaitingForLive { max_release_ns, .. } if now_ns >= max_release_ns => {
                Some(self.start_fade(now_ns))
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
            Self::Reflow {
                not_before_ns,
                release_ns,
            } => Some((not_before_ns, release_ns)),
            Self::ReversedGrowth { release_ns, .. } => Some((0, release_ns)),
            // Start probing immediately after SetWindowPos so fast repaints
            // confirm during motion and release at `end_ns` with zero extra wait.
            Self::Resize { release_ns, .. } => Some((0, release_ns)),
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
    let _guard = gpu.lock_context();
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

#[allow(dead_code)]
enum StillBacking {
    /// Legacy DWM frozen thumbnail visual (`DWM_TNP_FREEZE`).
    Dwm(Thumbnail),
    /// Immutable-while-displayed DirectComposition GPU surface populated from WGC.
    GpuSurface(Rc<IDCompositionSurface>),
}

pub(super) struct Still {
    frame: Rect,
    captured_at: Instant,
    visual: IDCompositionVisual2,
    _backing: StillBacking,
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
    Divider,
}

#[derive(Debug, PartialEq)]
enum TileHandoffPlan {
    Divider { growing: bool },
    LiveShrink,
    LiveReflow { large: bool },
    HoldCached,
    FadeStill(HandoffPolicy),
    Unchanged,
}

struct TileHandoffInput {
    motion: TileMotion,
    kind: ResizeKind,
    still_covers_end: bool,
    has_live_fade: bool,
    has_still_fade: bool,
    source_frame: Rect,
    end_rect: Rect,
}

impl TileHandoffInput {
    fn plan(&self, from: Rect, to: Rect) -> TileHandoffPlan {
        if self.motion == TileMotion::Divider {
            return TileHandoffPlan::Divider {
                growing: to.width > from.width || to.height > from.height,
            };
        }
        let policy = tile_handoff_policy(self.kind, self.still_covers_end);
        if self.has_live_fade {
            if policy == HandoffPolicy::Shrink {
                return TileHandoffPlan::LiveShrink;
            }
            let large_growth = |start: Rect, end: Rect| {
                end.width.saturating_sub(start.width) > LARGE_REFLOW_DELTA_PX
                    || end.height.saturating_sub(start.height) > LARGE_REFLOW_DELTA_PX
            };
            return TileHandoffPlan::LiveReflow {
                large: large_growth(from, to) || large_growth(self.source_frame, self.end_rect),
            };
        }
        if !self.has_still_fade {
            return TileHandoffPlan::Unchanged;
        }
        // The growing neighbor can still be blank after a monitor transfer,
        // even when the arriving window is fully painted.
        if hold_cached_image(self.motion, self.still_covers_end, from, to) {
            TileHandoffPlan::HoldCached
        } else {
            TileHandoffPlan::FadeStill(policy)
        }
    }
}

impl ResizeScene {
    // Reuse the first complete image during key repeat. Recapturing after
    // each SetWindowPos can freeze an unpainted strip from the last step.
    pub(super) fn retarget_divider(
        &mut self,
        generation: u64,
        targets: &[crate::timeline::TrackTarget],
    ) -> bool {
        if self.tiles.len() != targets.len()
            || !targets.iter().all(|target| {
                let Some(tile) = self.tiles.get(&target.window) else {
                    return false;
                };
                if tile.end_rect != target.start.rect {
                    return false;
                }
                if tile.motion != TileMotion::Divider {
                    return target.start == target.end && tile.still.is_none();
                }
                let Some(still) = &tile.still else {
                    return false;
                };
                let end = target.end.rect;
                // A different split axis needs a new edge strip and border.
                (end.width == still.frame.width || tile.edge_fills.iter().any(|f| f.spec.stretch_x))
                    && (end.height == still.frame.height
                        || tile.edge_fills.iter().any(|f| f.spec.stretch_y))
            })
            || !self.tiles.values().any(|t| t.motion == TileMotion::Divider)
        {
            return false;
        }
        self.generation = generation;
        self.phase = ScenePhase::StaticFallback;
        for target in targets {
            let tile = self.tiles.get_mut(&target.window).unwrap();
            tile.fresh_still = false;
            tile.source_frame = tile.end_rect;
            tile.end_rect = target.end.rect;
            tile.post_slide_hold = None;
        }
        true
    }

    pub(super) fn needs_snapshot(&self) -> bool {
        self.tiles.values().any(|tile| tile.fresh_still)
    }

    /// Saves reusable native-DPI frozen stills into the monitor's persistent
    /// cache before the scene is torn down (e.g. when a window leaves a display
    /// and may later return to the same slot size).
    pub(super) fn drain_cacheable_stills(&mut self, cache: &mut HashMap<WindowId, Still>) {
        for (&id, tile) in &mut self.tiles {
            if let Some(backing) = tile.end_backing.take() {
                unsafe {
                    let _ = tile.still_parent.RemoveVisual(&backing.visual);
                    let _ = backing.visual.SetClip(None);
                    let _ = backing.visual.SetEffect(None);
                }
                if !tile.cacheable_still {
                    cache.insert(id, backing);
                }
            }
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
        // A partial animation commit can leave a hold on an earlier tile.
        // Static fallback never polls the GPU handoff, so it must retire on time.
        if !self.phase.is_animating() {
            return false;
        }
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
                if tile.motion != TileMotion::Divider
                    && tile.handoff_policy() == HandoffPolicy::Shrink
                {
                    return None;
                }
                let post_slide_probe = tile
                    .post_slide_hold
                    .as_ref()
                    .and_then(PostSlideHold::probe_window);
                let needs_handoff = tile.handoff.as_ref().is_some_and(HandoffState::is_waiting);
                let needs_backdrop_color = tile.backdrop.as_ref().is_some_and(|b| !b.colored);
                if post_slide_probe.is_none() && !needs_handoff && !needs_backdrop_color {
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
                    defer_capture: matches!(
                        tile.post_slide_hold,
                        Some(PostSlideHold::ReversedGrowth { .. })
                    ),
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
            if let Some(edge) = &tile.divider_border {
                match edge.axis {
                    ResizeAxis::Width => edge
                        .visual
                        .SetOffsetX2((rect.width - edge.thickness) as f32)?,
                    ResizeAxis::Height => edge
                        .visual
                        .SetOffsetY2((rect.height - edge.thickness) as f32)?,
                }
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
                live_fade.SetOpacity2(1.0 - live_handoff.opacity(now_ns))?;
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

    pub(super) fn tile_end_rect(&self, window: WindowId) -> Option<Rect> {
        self.tiles.get(&window).map(|tile| tile.end_rect)
    }

    pub(super) fn stage_root(&self) -> Result<()> {
        unsafe { self.target.handle.SetRoot(&self.root) }
    }
}

impl SlideDevice {
    pub(super) fn gpu_context(&self) -> D3d11Context {
        self.gpu.clone()
    }

    pub(super) fn dcomp(&self) -> &IDCompositionDesktopDevice {
        &self.device
    }

    fn gpu_surface_still(
        &self,
        surface: Rc<IDCompositionSurface>,
        frame: Rect,
        captured_at: Instant,
    ) -> Result<Still> {
        let visual = unsafe { self.device.CreateVisual()? };
        unsafe {
            visual.SetContent(surface.as_ref())?;
        }
        Ok(Still {
            frame,
            captured_at,
            visual,
            _backing: StillBacking::GpuSurface(surface),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resize_scene(
        &self,
        dest: isize,
        area: Rect,
        generation: u64,
        dpi_x: u32,
        frame_period_ns: u64,
        corner_radius_px: f32,
        recent_transfer: bool,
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
            monitor_transfer: false,
            interrupted_repaint: recent_transfer
                || previous
                    .is_some_and(|scene| scene.monitor_transfer && scene.has_post_slide_hold()),
            waiting_for_pixels: false,
            phase: ScenePhase::StaticFallback,
            dpi_x,
            frame_period_ns,
            corner_radius_px,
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
        gpu_cache: Option<&mut GpuSurfaceCache>,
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
            if scene.corner_radius_px > 0.0 {
                let r = scene.corner_radius_px;
                clip.SetTopLeftRadiusX2(r)?;
                clip.SetTopLeftRadiusY2(r)?;
                clip.SetTopRightRadiusX2(r)?;
                clip.SetTopRightRadiusY2(r)?;
                clip.SetBottomLeftRadiusX2(r)?;
                clip.SetBottomLeftRadiusY2(r)?;
                clip.SetBottomRightRadiusX2(r)?;
                clip.SetBottomRightRadiusY2(r)?;
            }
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
        let mut end_backing = None;
        let mut fresh_still = false;
        let divider = motion == TileMotion::Divider;
        let mut gpu_cache = gpu_cache;
        if !divider
            && !popin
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
        // Prefer the persistent DPI-matched GPU texture cache (WGC -> immutable
        // IDCompositionSurface) for returning destinations (`Enter` / growing
        // `Resize` / `MoveAndFollow` full-width return). Never reuse stale GPU
        // cache entries as the *starting* source frame of a Shrink/Reshape/Leave.
        if still.is_none()
            && !popin
            && !leaving
            && !divider
            && kind == ResizeKind::Live
            && let Some(cache) = gpu_cache.as_deref_mut()
            && let Some((meta, surface)) = cache.lookup(
                id,
                end.rect.width,
                end.rect.height,
                scene.dpi_x,
                CACHE_ENTRY_TTL,
            )
            && let Ok(gpu_still) = self.gpu_surface_still(surface, meta.frame, meta.captured_at)
        {
            still = Some(gpu_still);
        }
        // For Reshape (e.g. Rows -> Columns), check GPU cache then per-monitor
        // DWM still cache for a real destination-sized backing surface so newly
        // exposed bottom/right panes show real UI instead of stretched 2px strips.
        if !popin && !leaving && !divider && kind == ResizeKind::Reshape {
            if let Some(cache) = gpu_cache
                && let Some((meta, surface)) = cache.lookup(
                    id,
                    end.rect.width,
                    end.rect.height,
                    scene.dpi_x,
                    CACHE_ENTRY_TTL,
                )
                && let Ok(gpu_backing) =
                    self.gpu_surface_still(surface, meta.frame, meta.captured_at)
            {
                end_backing = Some(gpu_backing);
            } else if still_cache.get(&id).is_some_and(|saved| {
                saved.captured_at.elapsed() <= STILL_CACHE_TTL_ENTER
                    && still_covers_end_rect(saved.frame, end.rect)
            }) {
                end_backing = still_cache.remove(&id);
            }
        }
        // Fallback to per-monitor DWM still cache for destination reuse when cold.
        if still.is_none() && !popin && !leaving && !divider && kind == ResizeKind::Live {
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
        if divider || should_capture_still(popin, motion, frame, end.rect, still.is_some()) {
            let (visual, handle) = image(frame, true)?;
            still = Some(Still {
                frame,
                captured_at: Instant::now(),
                visual,
                _backing: StillBacking::Dwm(handle),
            });
            fresh_still = true;
        }
        let still_covers_end = still
            .as_ref()
            .is_some_and(|saved| still_covers_end_rect(saved.frame, end.rect));
        let cacheable_still = !divider && (motion != TileMotion::Enter || still_covers_end);
        let behind_live = divider || (!leaving && still_behind_live(kind, still_covers_end));
        let gate_live = behind_live && still.is_some();
        let pad_l = (frame.x - raw.x).max(0);
        let pad_t = (frame.y - raw.y).max(0);
        let max_w = frame.width.max(start.rect.width).max(end.rect.width);
        let max_h = frame.height.max(start.rect.height).max(end.rect.height);

        // Layer 0 (Reshape only): solid backdrop behind still_layer. Keep it
        // opaque when `end_backing` replaces stretched edge strips so transient
        // shrinking-axis corners stay dark and never expose wallpaper or bright
        // stretched bottom-bar pixels.
        if !popin
            && !leaving
            && kind == ResizeKind::Reshape
            && let Ok((bd_visual, bd)) =
                self.create_solid_backdrop(DEFAULT_RESHAPE_BACKDROP_BGRA, max_w, max_h)
        {
            if end_backing.is_some() {
                unsafe { bd.fade.SetOpacity2(1.0)? };
            }
            unsafe { group.AddVisual(&bd_visual, false, None)? };
            backdrop = Some(bd);
        }
        // Keep the whole source behind a shrinking live view. Fading the
        // source would expose wallpaper outside the smaller destination.
        if behind_live && let Some(saved) = &still {
            let still_layer = if divider || kind != ResizeKind::Live {
                group.clone()
            } else {
                unsafe {
                    let layer = self.device.CreateVisual()?;
                    let effect = self.device.CreateEffectGroup()?;
                    effect.SetOpacity2(1.0)?;
                    layer.SetEffect(&effect)?;
                    group.AddVisual(&layer, false, None)?;
                    fade = Some(effect);
                    layer
                }
            };
            // Prime both sides of a split so reversing past the original size
            // can keep using the same complete frame.
            let max_w = if divider && frame.width != end.rect.width {
                max_w.max(frame.width + 1)
            } else {
                max_w
            };
            let max_h = if divider && frame.height != end.rect.height {
                max_h.max(frame.height + 1)
            } else {
                max_h
            };
            if saved.frame.max_boundary_delta(frame) <= 2 && end_backing.is_none() {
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
                        kind == ResizeKind::Reshape && !divider,
                    ) {
                        unsafe {
                            still_layer.AddVisual(&fill_visual, false, None)?;
                        }
                        edge_fills.push(fill);
                    }
                }
            }
            if let Some(backing) = &end_backing {
                unsafe {
                    still_layer.AddVisual(&backing.visual, false, None)?;
                }
            }
            if (!edge_fills.is_empty() || end_backing.is_some())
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
        }
        let mut divider_border = None;
        if divider {
            let mut thickness = 0i32;
            let hwnd = HWND(source as *mut _);
            if unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
                    (&mut thickness as *mut i32).cast(),
                    size_of::<i32>() as u32,
                )
            }
            .is_ok()
                && let Some((axis, crop)) = divider_border_crop(frame, end.rect, thickness)
                && let Ok((visual, image)) = self.thumbnail(
                    scene.destination,
                    hwnd,
                    Rect::new(crop.x + pad_l, crop.y + pad_t, crop.width, crop.height),
                    crop.width,
                    crop.height,
                    true,
                )
            {
                unsafe { group.AddVisual(&visual, false, None)? };
                divider_border = Some(DividerBorder {
                    visual,
                    _image: image,
                    axis,
                    thickness,
                });
            }
        }
        // Layer 2: live 1:1 thumbnail. When growing/reshaping over a frozen still +
        // edge fills, keep `_live` hidden until WGC confirms painted non-black pixels
        // so Electron apps never expose an unpainted black resize bar.
        let live = if leaving || divider {
            None
        } else {
            let (base, handle) = image(end.rect, false)?;
            if popin {
                let transform = unsafe { self.device.CreateScaleTransform()? };
                unsafe { base.SetTransform(&transform)? };
                popin_scale = Some(transform);
            } else if matches!(kind, ResizeKind::Reshape | ResizeKind::Shrink) {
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
            Some(LiveImage {
                hwnd: source,
                visual: base,
                _image: handle,
                origin: (pad_l, pad_t),
            })
        };
        // Layer 3 (GrowCached, Leave): 1:1 frozen still ON TOP of `_live`.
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
        scene.monitor_transfer |= matches!(motion, TileMotion::Enter | TileMotion::Leave);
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
                divider_border,
                live_clip,
                live_fade,
                live_handoff: None,
                live,
                still,
                end_backing,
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
    sources: Vec<(WindowId, IDCompositionVisual2, Thumbnail, Option<Thumbnail>)>,
}

// In a two-pane swap the focused pane moves straight into its new slot.
// Draw the neighbor on both sides of it so the outgoing part wraps around
// the screen instead of leaving both outer halves empty at the midpoint.
fn swap_neighbors(other: TrackTarget, focus: TrackTarget) -> Option<(Rect, Rect)> {
    let a = other.end.rect;
    let b = focus.end.rect;
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    if (dx == 0) == (dy == 0)
        || a.width.abs_diff(b.width) > 1
        || a.height.abs_diff(b.height) > 1
        || a.overlaps(b)
    {
        return None;
    }
    let center = Pose::opaque(Rect::new(
        focus.start.rect.x,
        focus.start.rect.y,
        a.width,
        a.height,
    ));
    Some((center.shifted(dx, dy).rect, center.shifted(-dx, -dy).rect))
}

impl SharedSlide {
    pub(super) fn remove_source(&mut self, window: WindowId) -> Result<bool> {
        if let Some(index) = self.sources.iter().position(|(id, ..)| *id == window) {
            let (_, visual, _thumbnail, _wrapped) = self.sources.swap_remove(index);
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

impl Drop for SlideDevice {
    /// DirectComposition keeps a visual that had content, and the whole device with it,
    /// until the next commit after the visual is gone.
    fn drop(&mut self) {
        let _ = unsafe { self.device.Commit() };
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
        if !cfg!(target_arch = "x86_64") || version.dwBuildNumber < 22000 {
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
        reshape: bool,
    ) -> Result<(IDCompositionVisual2, EdgeFillVisual)> {
        let mut crop = spec.crop(reshape);
        crop.x += pad_l;
        crop.y += pad_t;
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
        let mut dirty = tile.refresh_enter_crop(self, scene.destination)?;
        if let (Some(backdrop), Some(bgra)) = (&mut tile.backdrop, ready.fill_bgra)
            && self.fill_solid_surface(&backdrop.surface, bgra).is_ok()
        {
            unsafe { backdrop.fade.SetOpacity2(1.0)? };
            backdrop.colored = true;
            dirty = true;
        }
        if trace_handoff_enabled() {
            eprintln!(
                "[handoff] ready gen={} win={} now_ms={:.1} frame_ms={:?} transient={} hold={:?}",
                scene.generation,
                ready.window.0,
                now_ns as f64 / 1e6,
                ready
                    .frame_ns
                    .map(|ns| (ns as f64 / 1e6 * 10.0).round() / 10.0),
                ready.saw_transient,
                tile.post_slide_hold
            );
        }
        if let Some(hold) = &mut tile.post_slide_hold {
            // A bounds-only fallback has no pixel evidence for early release.
            let now_ns = match *hold {
                PostSlideHold::Resize { end_ns, .. } if ready.fill_bgra.is_none() => {
                    now_ns.max(end_ns)
                }
                _ => now_ns,
            };
            if matches!(hold, PostSlideHold::Reflow { .. })
                && let Some(effect) = &tile.live_fade
            {
                // The live image can be shorter than the current animated
                // clip. Reveal it above the complete, opaque backing image.
                let opacity = unsafe { self.device.CreateAnimation()? };
                let seconds = ENTER_HANDOFF_FADE_NS as f64 / 1e9;
                unsafe {
                    opacity.SetAbsoluteBeginTime(self.begin_time_at(now_ns)?)?;
                    opacity.AddCubic(0.0, 0.0, (1.0 / seconds) as f32, 0.0, 0.0)?;
                    opacity.End(seconds, 1.0)?;
                    effect.SetOpacity(&opacity)?;
                }
                if let Some(still) = &tile.fade {
                    self.apply_fade(
                        still,
                        now_ns.saturating_add(ENTER_HANDOFF_FADE_NS),
                        1_000_000,
                    )?;
                }
                dirty = true;
            }
            if let Some((start_ns, fade_ns)) = hold.mark_ready(now_ns, ready.frame_ns)
                && let Some(effect) = &tile.fade
            {
                self.apply_fade(effect, start_ns, fade_ns)?;
                dirty = true;
            }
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
            if let Some(hold) = &mut tile.post_slide_hold
                && let Some((start_ns, fade_ns)) = hold.poll(now_ns)
                && let Some(effect) = &tile.fade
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
            let plan = TileHandoffInput {
                motion: tile.motion,
                kind: tile.kind,
                still_covers_end: tile.still_covers_end,
                has_live_fade: tile.live_fade.is_some(),
                has_still_fade: tile.fade.is_some(),
                source_frame: tile.source_frame,
                end_rect: tile.end_rect,
            }
            .plan(from, to);
            let show_still = || -> Result<()> {
                if let Some(effect) = &tile.fade {
                    effect.SetOpacity2(1.0)?;
                }
                Ok(())
            };
            match plan {
                TileHandoffPlan::Divider { growing } => {
                    if let Some(edge) = &tile.divider_border {
                        let n = edge.thickness;
                        match edge.axis {
                            ResizeAxis::Width => edge.visual.SetOffsetX(&tween(
                                x_timing,
                                from.width - n,
                                to.width - n,
                            )?)?,
                            ResizeAxis::Height => edge.visual.SetOffsetY(&tween(
                                y_timing,
                                from.height - n,
                                to.height - n,
                            )?)?,
                        }
                    }
                    if growing {
                        tile.post_slide_hold = Some(PostSlideHold::resize(
                            timing.start_ns.saturating_add(timing.duration_ns),
                            scene.frame_period_ns,
                        ));
                    }
                    return Ok(());
                }
                TileHandoffPlan::LiveShrink => {
                    if let Some(live_fade) = &tile.live_fade {
                        live_fade.SetOpacity2(0.0)?;
                        if let Some((hold_s, dur_s, slope)) =
                            shrink_opacity_ramp(timing.duration_ns)
                        {
                            let opacity = self.device.CreateAnimation()?;
                            opacity.SetAbsoluteBeginTime(begin)?;
                            opacity.AddCubic(0.0, 0.0, 0.0, 0.0, 0.0)?;
                            opacity.AddCubic(hold_s, 0.0, -slope, 0.0, 0.0)?;
                            opacity.End(dur_s, 1.0)?;
                            live_fade.SetOpacity(&opacity)?;
                        } else {
                            live_fade.SetOpacity2(1.0)?;
                        }
                    }
                    tile.live_handoff = None;
                    return Ok(());
                }
                TileHandoffPlan::LiveReflow { large } => {
                    if let Some(live_fade) = &tile.live_fade {
                        live_fade.SetOpacity2(0.0)?;
                    }
                    show_still()?;
                    tile.live_handoff = None;
                    tile.handoff = None;
                    tile.post_slide_hold = Some(PostSlideHold::reflow(
                        timing.start_ns,
                        timing.duration_ns,
                        tile.motion,
                        scene.monitor_transfer,
                        large,
                    ));
                }
                TileHandoffPlan::HoldCached => {
                    show_still()?;
                    tile.handoff = None;
                    let mut hold = PostSlideHold::new(timing.start_ns, timing.duration_ns);
                    let recent_still = || {
                        let limit = timing.duration_ns.saturating_add(ENTER_SETTLE_MAX_EXTRA_NS);
                        tile.still.as_ref().is_some_and(|saved| {
                            saved.captured_at.elapsed() < Duration::from_nanos(limit)
                        })
                    };
                    if scene.monitor_transfer
                        && tile.motion == TileMotion::Resize
                        && (scene.interrupted_repaint || recent_still())
                    {
                        hold.protect_reversed_growth(timing.start_ns, scene.frame_period_ns);
                    }
                    tile.post_slide_hold = Some(hold);
                }
                TileHandoffPlan::FadeStill(policy) => {
                    show_still()?;
                    tile.handoff = Some(HandoffState::new(
                        timing.start_ns,
                        timing.duration_ns,
                        policy,
                    ));
                    tile.post_slide_hold = None;
                }
                TileHandoffPlan::Unchanged => {}
            }
        }
        if scene.monitor_transfer && scene.interrupted_repaint {
            tile.post_slide_hold = tile
                .post_slide_hold
                .map(PostSlideHold::interrupted_transfer);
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
        let fade = !swap && timeline.fades_workspaces();
        // The legacy shared-slide fast path only animates uniform translation (slide) or
        // in-place opacity (fade); reject per-window moving tracks during fades and any
        // size-changing zoom/pop-in tracks so the per-frame fallback renders their geometry.
        if !swap
            && timeline.slide_targets().any(|t| {
                (fade && t.start.rect != t.end.rect)
                    || (!fade
                        && (t.start.rect.width != t.end.rect.width
                            || t.start.rect.height != t.end.rect.height))
            })
        {
            return Ok(false);
        }
        let first = timeline.slide_targets().next().ok_or(E_FAIL)?;
        let dx = first
            .end
            .rect
            .x
            .checked_sub(first.start.rect.x)
            .ok_or(E_FAIL)?;
        if !swap
            && !fade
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
        // Glide crosses the tiles in place with the focused window on top.
        // The linear profile keeps its continuous, wrapping strip.
        let wrap = if swap && !timeline.uses_glide() && timeline.track_count() == 2 {
            let focus = timeline.slide_targets().nth(1).ok_or(E_FAIL)?;
            swap_neighbors(first, focus).map(|positions| (positions, focus))
        } else {
            None
        };
        for track in timeline.slide_targets() {
            let &hwnd = handles.get(&track.window).ok_or(E_FAIL)?;
            let raw = Win32Backend::raw_window_rect(hwnd).ok_or(E_FAIL)?;
            let visible = backend.extended_frame_bounds(hwnd).ok_or(E_FAIL)?;
            let neighbor = wrap.filter(|_| track.window == first.window);
            let start = neighbor.map_or(track.start.rect, |((rect, _), _)| rect);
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
                if fade {
                    let effect = device.CreateEffectGroup()?;
                    let from = f32::from(track.start.alpha) / 255.0;
                    let to = f32::from(track.end.alpha) / 255.0;
                    effect.SetOpacity(&self.animation(timing, begin, from, to)?)?;
                    visual.SetEffect(&effect)?;
                }
            }
            let mut wrapped = None;
            let layer = if swap {
                let layer = unsafe { device.CreateVisual() }?;
                unsafe {
                    layer.AddVisual(&visual, false, None)?;
                }
                if let Some(((_, opposite), _)) = neighbor {
                    let (copy, image) = self.thumbnail(
                        dest,
                        HWND(hwnd as *mut _),
                        crop,
                        start.width,
                        start.height,
                        false,
                    )?;
                    unsafe {
                        copy.SetOffsetX2((opposite.x - area.x) as f32)?;
                        copy.SetOffsetY2((opposite.y - area.y) as f32)?;
                        layer.AddVisual(&copy, false, None)?;
                    }
                    wrapped = Some(image);
                }
                let motion = neighbor.map_or(track, |(_, focus)| focus);
                let dx = motion.end.rect.x - motion.start.rect.x;
                let dy = motion.end.rect.y - motion.start.rect.y;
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
            sources.push((track.window, layer, thumb, wrapped));
        }

        if !swap && !fade {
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
mod tests;

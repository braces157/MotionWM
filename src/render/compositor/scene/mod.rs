//! Persistent multi-monitor Hybrid GPU Compositor Scene Graph.
//!
//! Owns one shared `D3d11Context`, one shared `IDCompositionDesktopDevice`,
//! persistent per-monitor `MonitorStage`s (reusing `IDCompositionTarget`,
//! stationary Explorer wallpaper visuals, and `WindowNode`s across commands),
//! and the unified `GpuTexturePool`.
//!
//! Shared geometry commits atomically across displays. A retained exit may
//! start separately while surviving windows prepare their new surfaces.

#![cfg(windows)]

mod app_color;
mod arrival;
mod cache;
mod capture_events;
mod cut_off;
#[cfg(test)]
pub(crate) mod film;
mod launch;
mod others;
mod overview;
#[cfg(test)]
mod overview_tests;
mod pace;
mod planning;
mod prepare;
mod presentation;
mod stage;
mod stand_by;
mod switcher;
#[cfg(test)]
mod tests;
mod workspace;

pub use cache::Occasion;
pub use cut_off::CutOff;
pub use overview::{Board, Held, Hit, Pane};
pub(crate) use overview::{overview_card_pad_world, overview_label_gap_world};

use stage::SharedCompositorDevice;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionTarget,
    IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_VISIBLE, DWMWA_NCRENDERING_ENABLED, DwmFlush, DwmGetWindowAttribute,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE, GetAwarenessFromDpiAwarenessContext,
    GetDpiForWindow, GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowTextW};
use windows::core::{BOOL, HRESULT, IUnknown, Interface, PCSTR, Result, w};

use crate::displays::DisplayInfo;
use crate::lab::DisposableSurface;
use crate::layout::{Rect, WindowId};
use crate::render::compositor::capture::{CaptureEvent, CaptureTarget, ValidatedGpuFrame};
use crate::render::compositor::diagnostics::{DiagnosticsRecorder, DiagnosticsSummary};
use crate::render::compositor::edge_fill::{EdgeFills, Wanted};
use crate::render::compositor::handoff::{
    HandoffPlan, NativeAlignment, TileTransitionShape, check_native_alignment,
};
use crate::render::compositor::scheduler::{LocalTransferPath, monitor_frame_period_ns, win_sched};
use crate::render::compositor::state::{
    HandoffReason, NodeAction, NodeEvent, RecoveryReason, WindowCompositorState,
};
use crate::render::compositor::texture_pool::{
    CacheMissReason, DEFAULT_POOL_TTL, DESTINATION_CACHE_MAX_AGE, GpuTexturePool, SnapshotScale,
    TexturePoolConfig, TexturePoolStats, WARM_CACHE_REFRESH_AGE,
};
use crate::render::compositor::validation::{ClientEngineHint, TransitionCategory};
use crate::render::compositor::window_node::{
    AuthoritativeContent, Earlier, LiveThumbVisual, Opening, SharedThumbHandle, SizedFrame,
    StillSource, WindowNode, compute_source_content_scale,
    fitted::{FrozenBands, Known, Margins, Picture},
    frame::{Corner, FrameLook, FrameSkins, shadow_reach},
};
use crate::render::d3d11::D3d11Context;
use crate::timeline::{
    EvaluatedTrack, FrameStatus, MotionTimeline, Pose, SlideTiming, TrackTarget, TransitionKind,
    compute_desktop_background_crop, intersect_rect,
};
use crate::win32::{PlatformBackend, Win32Backend};

const NEVER_NS: u64 = u64::MAX;

/// A hidden Electron app that does 250 ms of layout work paints a new size within
/// 300 ms. See `docs/motion.md`.
const HIDDEN_PAINT_NS: u64 = 450 * 1_000_000;

pub const MAX_TRANSACTION_WAIT_NS: u64 = 220 * 1_000_000;
const EXIT_DURATION_NS: u64 = 180_000_000;
/// A screen read waits for about one DWM frame.
const EDGE_READ_LIMIT: Duration = Duration::from_millis(24);
/// The tile of a new window shows only its color until the app has painted. After this
/// time it shows the window itself, whatever that looks like.
const BARE_LIMIT_NS: u64 = 300 * 1_000_000;
/// The fastest browser window needs longer than this from its creation to its first page.
const FIRST_PAGE_NS: u64 = 40 * 1_000_000;
/// A window that stays hidden for so long is not about to open.
const EXPECTED_NS: u64 = 60_000 * 1_000_000;

/// How long the user waits for a page to be laid out before the overlay leaves anyway.
/// With the last fade, it is gone after 400 ms.
const OLD_PAGE_LIMIT_NS: u64 = 320 * 1_000_000;

fn accepts_capture(
    stage: (u32, u64),
    event: (u32, u64),
    eligible: bool,
    shape: TileTransitionShape,
) -> bool {
    stage == event && eligible && shape != TileTransitionShape::MonitorLeave
}

/// A Chromium window that arrives from another display can show a temporary scroll
/// position at its new scale. Keep the complete cached layout until the native window
/// takes over.
pub(super) fn keep_arrival_preview(
    path: Option<LocalTransferPath>,
    engine: ClientEngineHint,
    content: AuthoritativeContent,
) -> bool {
    engine == ClientEngineHint::ChromiumElectron
        && content == AuthoritativeContent::CachedDestination
        && path.is_some_and(|path| !path.leaving)
}

/// Returns `true` when any resized target reverses a window's width or height
/// direction relative to the previous recent resize transition (e.g. rapid same-monitor
/// `Split -> Full -> Split` or `Columns -> Rows -> Columns`).
pub(crate) fn detect_same_monitor_reversal(
    prev_resizes: &[(WindowId, Rect, Rect)],
    targets: &[TrackTarget],
) -> bool {
    targets.iter().any(|t| {
        let cur_dw = t.end.rect.width - t.start.rect.width;
        let cur_dh = t.end.rect.height - t.start.rect.height;
        prev_resizes.iter().any(|&(win, prev_start, prev_end)| {
            if win != t.window {
                return false;
            }
            let prev_dw = prev_end.width - prev_start.width;
            let prev_dh = prev_end.height - prev_start.height;
            (prev_dw > 2 && cur_dw < -2)
                || (prev_dw < -2 && cur_dw > 2)
                || (prev_dh > 2 && cur_dh < -2)
                || (prev_dh < -2 && cur_dh > 2)
        })
    })
}

/// Computes whether a growing/entering transition requires rapid-reversal protection,
/// decoupled from destination-cache hit/miss state so cache eviction never weakens protection.
pub(crate) fn should_guard_reversed_growth(
    recent_reversal: bool,
    shape: TileTransitionShape,
) -> bool {
    recent_reversal
        && !matches!(
            shape,
            TileTransitionShape::Grow {
                is_divider: true,
                ..
            }
        )
        && shape.exposes_new_pixels()
}

/// Queries the Win32 window class name without reading private titles to seed
/// `ClientEngineHint` (e.g. `Chrome_WidgetWin_*` -> `ChromiumElectron`).
fn query_client_engine_hint(hwnd: isize) -> ClientEngineHint {
    if hwnd == 0 {
        return ClientEngineHint::Unknown;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) };
    if len <= 0 {
        return ClientEngineHint::Unknown;
    }
    let class_name = String::from_utf16_lossy(&buf[..len as usize]);
    ClientEngineHint::from_window_class(&class_name)
}

/// Computes a non-reversible 64-bit FNV-1a hash of the window title to detect browser
/// tab switches and document switches immediately without storing or logging any text.
pub fn query_window_title_hash(hwnd: isize) -> u64 {
    if hwnd == 0 {
        return 0;
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(HWND(hwnd as *mut _), &mut buf) };
    title_hash(&buf[..len.max(0) as usize])
}

/// Marks and the counter in front of a title do not count. "(3) Chat" is the page that was
/// "Chat" a moment ago, and a star marks a file that is not saved yet. Any other number does:
/// "Invoice 12" and "Invoice 13" must never show each other's picture.
fn title_hash(title: &[u16]) -> u64 {
    if title.is_empty() {
        return 0;
    }
    let title = String::from_utf16_lossy(title);
    let is_mark = |c: char| {
        c.is_whitespace() || matches!(c, '*' | '!') || !(c.is_ascii() || c.is_alphanumeric())
    };
    let is_count = |c: char| matches!(c, '0'..='9' | '+' | ',' | '.');
    let page = title.trim_start_matches(is_mark);
    let page = match page.strip_prefix('(').and_then(|t| t.split_once(')')) {
        Some((count, page)) if !count.is_empty() && count.chars().all(is_count) => page,
        _ => page,
    };
    let mut words: Vec<&str> = page.split(is_mark).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        // A title of nothing but marks is one, too.
        words.push(&title);
    }
    // Without the spaces, "1 23" would be the same as "12 3".
    let letters = words.iter().flat_map(|word| word.chars().chain([' ']));
    let hash = letters.fold(0xcbf2_9ce4_8422_2325, |hash: u64, c| {
        (hash ^ u64::from(c)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    hash.max(1)
}

/// Classifies a tile transition into a dedicated repaint-profile category so small
/// adjustments never pollute mixed-DPI or rapid-reversal paint histories.
pub(crate) fn classify_transition_category(
    shape: TileTransitionShape,
    source_frame: Rect,
    end_rect: Rect,
    is_monitor_transfer: bool,
    is_reversed_growth: bool,
    dpi_changed: bool,
    was_uncloaked_resize: bool,
) -> TransitionCategory {
    if is_reversed_growth {
        TransitionCategory::RapidReversal
    } else if dpi_changed || is_monitor_transfer {
        TransitionCategory::MonitorDpiTransfer
    } else if was_uncloaked_resize {
        TransitionCategory::WorkspaceRestore
    } else if matches!(shape, TileTransitionShape::Reshape { .. }) {
        TransitionCategory::LayoutReshape
    } else if matches!(
        shape,
        TileTransitionShape::Grow {
            is_divider: true,
            ..
        }
    ) {
        TransitionCategory::SmallAdjustment
    } else if matches!(shape, TileTransitionShape::Grow { .. })
        && (end_rect.width.saturating_sub(source_frame.width) > 300
            || end_rect.height.saturating_sub(source_frame.height) > 300)
    {
        TransitionCategory::SplitToFull
    } else {
        TransitionCategory::SmallAdjustment
    }
}

/// Runtime settings for [`HybridCompositor`].
#[derive(Copy, Clone, Debug)]
pub struct HybridCompositorConfig {
    pub gpu_surface_cache: bool,
    pub rounded_corners: bool,
    pub border_radius_logical_px: u8,
    pub focused_border_bgra: [u8; 4],
    pub unfocused_border_bgra: [u8; 4],
    pub stacked_focused_border_bgra: [u8; 4],
    pub stacked_unfocused_border_bgra: [u8; 4],
    /// Effective focused border width in overview in screen logical pixels (`0` = disabled).
    pub overview_focused_border_width: u8,
    /// Border thickness around each workspace's visible screen area in screen logical pixels.
    pub overview_workspace_border_width: u8,
    /// Straight BGRA color `[B, G, R, A]` for the active workspace frame border (`A == 0` disables).
    pub overview_workspace_border_bgra: [u8; 4],
    /// Whether to apply Gaussian blur to the overview background wallpaper.
    pub overview_background_blur: bool,
    /// Overview background Gaussian blur radius (standard deviation) in logical pixels.
    pub overview_background_blur_radius: u8,
    /// Whether to display configured workspace/tag names beneath workspace cards in overview.
    pub overview_show_workspace_names: bool,
    /// Percent, as in the configuration.
    pub focused_opacity: u8,
    pub unfocused_opacity: u8,
    pub adaptive_repaint_protection: bool,
    pub pool: TexturePoolConfig,
    pub diagnostics: bool,
}

impl Default for HybridCompositorConfig {
    fn default() -> Self {
        Self {
            gpu_surface_cache: true,
            rounded_corners: true,
            border_radius_logical_px: 8,
            focused_border_bgra: [0xF8, 0xB8, 0xCE, 0xFF], // #ceb8f8 in BGRA
            unfocused_border_bgra: [0x4F, 0x43, 0x47, 0xFF], // #47434f in BGRA
            stacked_focused_border_bgra: [0xF8, 0xB8, 0xCE, 0xFF],
            stacked_unfocused_border_bgra: [0x4F, 0x43, 0x47, 0xFF],
            overview_focused_border_width: 1,
            overview_workspace_border_width: 1,
            overview_workspace_border_bgra: [0xFF, 0xFF, 0xFF, 71], // #ffffff @ 28%
            overview_background_blur: true,
            overview_background_blur_radius: 20,
            overview_show_workspace_names: true,
            focused_opacity: 100,
            unfocused_opacity: 100,
            adaptive_repaint_protection: true,
            pool: TexturePoolConfig::default(),
            diagnostics: false,
        }
    }
}

/// Parses `#RRGGBB` into `[B, G, R, 255]`.
pub fn parse_hex_bgra(hex: &str, fallback: [u8; 4]) -> [u8; 4] {
    crate::config::parse_hex_rgb(hex).map_or(fallback, |[r, g, b]| [b, g, r, 255])
}

// A frozen DWM visual belongs to its original stage. Only the immediately
// following transfer may reuse it, with the same freshness bound as GpuSource.
/// A tile starts from a picture this fresh. An older one could jump back to an earlier line
/// of a chat or a terminal. A command key brings one, usually 100 to 300 ms ahead.
const SOURCE_MAX_AGE: Duration = Duration::from_millis(700);
const DEPARTURE_MAX_AGE: Duration = Duration::from_secs(2);
const LEAVER_SIZE_TOLERANCE_PX: i32 = 2;

/// Windows lets go of a picture first. Then the driver takes two rounds to free it, and
/// three more for what it wants to keep.
const TRIM_ROUNDS: u8 = 6;
const TRIM_GAP: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReturnKey {
    window: WindowId,
    hwnd: isize,
    pid: u32,
    title: u64,
    epoch: u64,
    size: (i32, i32),
    dpi: u32,
}

struct Departure {
    key: ReturnKey,
    captured_at: Instant,
    // An interrupted split still owns this image on the WindowNode.
    thumbnail: Option<StillSource>,
}

impl Departure {
    fn matches(&self, key: ReturnKey) -> bool {
        self.key == key && self.captured_at.elapsed() < DEPARTURE_MAX_AGE
    }

    fn take_return(&mut self, key: ReturnKey, node: &mut WindowNode) -> Option<StillSource> {
        if !self.matches(key) {
            return None;
        }
        self.thumbnail.take().or_else(|| {
            if node.shape == TileTransitionShape::Shrink {
                node.take_departing_thumbnail()
            } else {
                None
            }
        })
    }
}

/// A window that the layout has no room for any more, as it looks right now.
struct Leaver {
    source: StillSource,
    size: (i32, i32),
    /// How opaque the window is, from 0 to 1.
    see_through: f32,
}

fn fills_tile(size: (i32, i32), rect: Rect) -> bool {
    size.0 > 0
        && size.1 > 0
        && rect.width > 0
        && rect.height > 0
        && (size.0 - rect.width).abs() <= LEAVER_SIZE_TOLERANCE_PX
        && (size.1 - rect.height).abs() <= LEAVER_SIZE_TOLERANCE_PX
}

fn is_popout_target(target: &TrackTarget) -> bool {
    target.start.alpha > target.end.alpha && target.end.alpha == 0
}

/// Whether another tile painted above `leaver` (later in `targets`, back-to-front order)
/// lies over `leaver`'s starting rectangle before or after the motion.
fn is_covered(leaver: &TrackTarget, targets: &[TrackTarget], at: fn(&TrackTarget) -> Pose) -> bool {
    let place = leaver.start.rect;
    let covers = |over: Pose| over.alpha == 255 && intersect_rect(over.rect, place) == Some(place);
    let after_idx = targets
        .iter()
        .position(|t| t.window == leaver.window)
        .map_or(0, |i| i + 1);
    targets[after_idx..].iter().any(|t| covers(at(t)))
}

fn is_dead_popout_node(node: &WindowNode) -> bool {
    node.shape == TileTransitionShape::PopOut && node.hwnd == 0
}

fn source_surface_dpi(hwnd: HWND, stage_dpi: u32, same_monitor: bool) -> u32 {
    let reported = unsafe { GetDpiForWindow(hwnd) };
    if same_monitor
        && reported != stage_dpi
        && matches!(
            unsafe { GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)) },
            DPI_AWARENESS_UNAWARE | DPI_AWARENESS_SYSTEM_AWARE
        )
    {
        stage_dpi
    } else {
        reported
    }
}

// A quick return may put the retained split on the opposite side. Moving
// an unchanged client on one display does not require another paint.
fn restore_resizes_client(source: Rect, end: Rect, same_display_scale: bool) -> bool {
    source != end
        && (!same_display_scale || source.width != end.width || source.height != end.height)
}

type StagedSurface = (Rc<Picture>, (i32, i32));

#[derive(Copy, Clone, Debug)]
struct ResizePlan {
    effective_shape: TileTransitionShape,
    category: TransitionCategory,
    adaptive_extra: u64,
    is_reversed_growth: bool,
    was_uncloaked_resize: bool,
}

#[derive(Default)]
enum LaunchContent {
    #[default]
    Missing,
    /// Keeps the preview on screen.
    Preview,
    Staged(StagedSurface),
}

#[derive(Default)]
struct LaunchEntry {
    plan: Option<ResizePlan>,
    required: bool,
    content: LaunchContent,
}

impl LaunchEntry {
    fn waiting(&self) -> bool {
        self.required && matches!(self.content, LaunchContent::Missing)
    }
}

struct PendingLaunch {
    generation: u64,
    deadline_ns: u64,
    entries: HashMap<(u32, WindowId), LaunchEntry>,
    is_monitor_transfer: bool,
    recent_reversal: bool,
}

impl PendingLaunch {
    fn ready(&self) -> bool {
        !self.entries.values().any(LaunchEntry::waiting)
    }
}

/// Persistent DirectComposition visual stage owned for a single physical monitor.
struct MonitorStage {
    monitor_id: u32,
    device_name: String,
    area: Rect,
    /// What the overlay covers. Usually only the area.
    place: Rect,
    /// The whole display, also what a bar covers.
    screen: Rect,
    scale: SnapshotScale,
    refresh_hz: Option<u32>,
    surface: DisposableSurface,
    _target: IDCompositionTarget,
    root_visual: IDCompositionVisual2,
    wallpaper: Option<stage::Wallpaper>,
    tiles_layer: IDCompositionVisual2,
    nodes: HashMap<WindowId, WindowNode>,
    departure: Option<Departure>,
    /// Nodes on this stage that became eligible to reveal native content while a sibling
    /// still keeps the stage visible. Drained into `retired_handoffs` ONLY when the stage
    /// actually hides and exposes native windows, keeping pre-handoff monitoring active.
    pending_reveal_handoffs: Vec<(u64, WindowId)>,
    active_generation: u64,
    is_workspace_slide: bool,
    visible: bool,
    static_fallback: bool,
    /// The stage is fading out over the native windows until this time.
    dissolve_until_ns: Option<u64>,
    /// The stage is hidden, but keeps its tiles until this time.
    empty_at_ns: Option<u64>,
    left_at: Option<Instant>,
    /// The stage waits for something to move.
    stand_by: Option<stand_by::StandBy>,
    /// It looked like the windows until the current motion.
    stood_by: bool,
    /// Windows that are no tiles, which the stage would hide.
    others: Vec<others::Other>,
    /// A window behind the tiles of a test.
    #[cfg(test)]
    backdrop: Option<isize>,
}

/// Persistent multi-monitor Hybrid GPU Compositor.
pub struct HybridCompositor {
    stages: Vec<MonitorStage>,
    /// The windows that one only sees a part of while nothing moves.
    cut_offs: Vec<cut_off::Piece>,
    carriers: Vec<cut_off::Carrier>,
    /// All workspaces of each display, while the user looks at them.
    views: Vec<overview::View>,
    unseen_views: Option<overview::Unseen>,
    /// Native GPU-composited jump badges mounted inside the open Overview views.
    overview_badges: HashMap<WindowId, overview::OverviewBadgeSpec>,
    /// Live DComp App Switcher popup overlay, while open.
    switcher: Option<switcher::SwitcherScene>,
    /// Long-lived hidden preview sign so closing the switcher notifies Chromium via `show(false)`
    /// without destroying the window (avoiding a 50 ms desktop-thread sleep on every close).
    switcher_preview_sign: Option<crate::win32::previews::PreviewSign>,
    pool: GpuTexturePool,
    edge_fills: EdgeFills,
    app_colors: app_color::AppColors,
    frame_skins: FrameSkins,
    /// When the latest transition put its first picture on screen.
    stage_shown_ns: u64,
    /// The current motion took over from another one, on overlays that were there.
    interrupts: bool,
    /// The frame that it goes on from, until Windows has its tiles.
    goes_on_from_ns: Option<u64>,
    /// An overlay had to show up for the current motion.
    appears: bool,
    /// When the tiles for a new window were built.
    stood_by_at_ns: u64,
    /// Windows that apps have made and not shown yet, and when that was.
    expected: HashMap<isize, stand_by::Made>,
    diag: DiagnosticsRecorder,
    config: HybridCompositorConfig,
    origin: Instant,
    frame_buf: Vec<EvaluatedTrack>,
    last_transfer_at: Option<Instant>,
    last_transition_was_rapid_transfer: bool,
    last_resize_at: Option<Instant>,
    last_resize_windows: Vec<(WindowId, Rect, Rect)>,
    last_transition_was_rapid_reversal: bool,
    last_transition_was_divider: bool,
    last_transition_kind: TransitionKind,
    pending_launch: Option<PendingLaunch>,
    /// The motion of this generation runs already, while its windows are being placed.
    launched: Option<(u64, SlideTiming)>,
    unseen: Option<launch::Unseen>,
    /// How long each app took to paint a new size lately.
    paint_ns: HashMap<WindowId, u64>,
    repaints: pace::Repaints,
    /// Windows resized while hidden or cloaked mid-repaint that must pass WGC
    /// validation on their next workspace reveal instead of using raw DirectLive.
    /// Windows whose size changed while hidden, and when they have probably painted it.
    /// Until a capture proves it, their next slide ends with a check.
    pending_hidden_paint: HashMap<WindowId, u64>,
    /// Per-(window, width, height, scale) warm-attempt throttle so moving a window to a
    /// brand-new dimension (e.g. split -> full) is never locked out by an earlier size!
    last_warm_attempt: HashMap<(WindowId, i32, i32, SnapshotScale), Instant>,
    warm_after_content_change_ns: Option<u64>,
    last_idle_look: Instant,
    /// When to give graphics memory back, and in how many more rounds.
    memory_trim: Option<(Instant, u8)>,
    retired_handoffs: Vec<(u64, WindowId, u32)>,
    /// The last field. See its `Drop`.
    dev: SharedCompositorDevice,
}

impl HybridCompositor {
    pub fn new(
        displays: &[DisplayInfo],
        origin: Instant,
        config: HybridCompositorConfig,
    ) -> Result<Self> {
        let dev = SharedCompositorDevice::new()?;
        let stages = MonitorStage::build_all(displays, &dev)?;
        let _ = unsafe { dev.dcomp.Commit() };

        let mut pool = GpuTexturePool::new(config.pool);
        pool.set_cache_enabled(config.gpu_surface_cache);
        Ok(Self {
            stages,
            cut_offs: Vec::new(),
            carriers: Vec::new(),
            views: Vec::new(),
            unseen_views: None,
            overview_badges: HashMap::new(),
            switcher: None,
            switcher_preview_sign: None,
            pool,
            edge_fills: EdgeFills::default(),
            app_colors: app_color::AppColors::default(),
            frame_skins: FrameSkins::default(),
            stage_shown_ns: 0,
            interrupts: false,
            goes_on_from_ns: None,
            appears: true,
            stood_by_at_ns: 0,
            expected: HashMap::new(),
            diag: DiagnosticsRecorder::new(config.diagnostics),
            config,
            origin,
            frame_buf: Vec::with_capacity(32),
            last_transfer_at: None,
            last_transition_was_rapid_transfer: false,
            last_resize_at: None,
            last_resize_windows: Vec::new(),
            last_transition_was_rapid_reversal: false,
            last_transition_was_divider: false,
            last_transition_kind: TransitionKind::ReflowOrSwap,
            pending_launch: None,
            launched: None,
            unseen: None,
            paint_ns: HashMap::new(),
            repaints: pace::Repaints::default(),
            pending_hidden_paint: HashMap::with_capacity(8),
            last_warm_attempt: HashMap::with_capacity(16),
            warm_after_content_change_ns: None,
            last_idle_look: Instant::now(),
            memory_trim: Some((Instant::now() + Duration::from_secs(8), TRIM_ROUNDS)),
            retired_handoffs: Vec::with_capacity(8),
            dev,
        })
    }

    /// Drains `(generation, window, monitor_id)` tuples for nodes whose native handoff
    /// just committed so the `HybridCaptureManager` can transition them out of active
    /// pre-handoff monitoring.
    pub fn take_committed_handoffs(&mut self) -> Vec<(u64, WindowId, u32)> {
        std::mem::take(&mut self.retired_handoffs)
    }

    pub fn gpu_context(&self) -> D3d11Context {
        self.dev.gpu.clone()
    }

    pub fn pool_stats(&self) -> TexturePoolStats {
        self.pool.stats()
    }

    /// Keeps the diagnostics in a file as well, while they are enabled.
    pub fn log_diagnostics(&mut self, path: &std::path::Path) {
        self.diag.log_to(path);
    }

    /// Keeps the colors of apps in a file, so that their tiles look right from the start.
    pub fn keep_app_colors(&mut self, path: &std::path::Path) {
        self.app_colors.keep_in(path);
    }

    pub fn diagnostics_summary(&self) -> DiagnosticsSummary {
        self.diag.summary()
    }

    pub fn update_capture_session_count(&mut self, active_sessions: usize) {
        self.diag
            .update_resources(self.pool.stats().total_bytes, active_sessions);
    }

    pub fn reconfigure(&mut self, config: HybridCompositorConfig) {
        let levels = crate::render::compositor::color::hdr_white_levels();
        for stage in &mut self.stages {
            let next_hdr = levels.get(&stage.device_name).copied();
            if stage.scale.hdr_white_level != next_hdr {
                stage.scale.hdr_white_level = next_hdr;
                self.last_warm_attempt.clear();
            }
            stage.departure = None;
            // Its tiles have the old colors.
            if !stage.visible && stage.stand_by.take().is_some() {
                stage.empty_at_ns = Some(0);
            }
        }
        self.cut_offs.clear();
        self.carriers.clear();
        self.pool.set_cache_enabled(config.gpu_surface_cache);
        if !config.gpu_surface_cache {
            self.warm_after_content_change_ns = None;
        } else {
            self.pool.reconfigure(config.pool);
        }
        self.diag.set_enabled(config.diagnostics);
        self.config = config;
    }

    pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
        self.pool.set_visible_windows(visible);
    }

    pub fn set_stacked_windows(&mut self, stacked: std::collections::HashSet<WindowId>) {
        self.edge_fills.set_stacked_windows(stacked);
    }

    pub fn mark_pending_hidden_paint(&mut self, windows: &[WindowId]) {
        self.diag.report_hidden("not known to be painted", windows);
        for &window in windows {
            self.pending_hidden_paint.insert(window, NEVER_NS);
        }
    }

    /// Like [`Self::mark_pending_hidden_paint`] for windows that can paint while hidden.
    pub fn mark_hidden_resize(&mut self, windows: &[WindowId]) {
        self.diag.report_hidden("resized", windows);
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        for &window in windows {
            let usual_ns = self.paint_ns.get(&window).map_or(0, |ns| ns * 2);
            let painted_ns = now_ns + usual_ns.max(HIDDEN_PAINT_NS);
            self.pending_hidden_paint.insert(window, painted_ns);
        }
    }

    /// Marks any window being cloaked while still waiting on an unvalidated
    /// repaint so its next workspace switch protects and validates it.
    pub fn on_windows_hidden(&mut self, windows: &[WindowId]) {
        for &window in windows {
            let unvalidated = self.stages.iter().any(|stage| {
                stage.nodes.get(&window).is_some_and(|node| {
                    node.sm.is_active()
                        && (node.shape.exposes_new_pixels()
                            || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                        && node.validated_reason.is_none()
                })
            });
            if unvalidated {
                self.pending_hidden_paint.insert(window, NEVER_NS);
            }
        }
    }

    pub fn invalidate_user_content(&mut self, window: WindowId) {
        // The background keeps its colors in most cases, and the next picture corrects them.
        // Reading the screen first would delay the next motion.
        self.pool.invalidate_user_content(window);
        if self.config.gpu_surface_cache {
            let now_ns = self.origin.elapsed().as_nanos() as u64;
            self.warm_after_content_change_ns = Some(now_ns.saturating_add(800_000_000));
        }
        self.forget_departure(window);
        self.last_warm_attempt
            .retain(|(w, _, _, _), _| *w != window);
    }

    fn forget_departure(&mut self, window: WindowId) {
        for stage in &mut self.stages {
            if stage
                .departure
                .as_ref()
                .is_some_and(|d| d.key.window == window)
            {
                stage.departure = None;
            }
        }
    }

    pub(crate) fn expire_departures(&mut self) {
        let now = Instant::now();
        self.edge_fills.receive(&self.dev.gpu);
        if !self.is_visible() {
            if now.saturating_duration_since(self.last_idle_look) >= Duration::from_secs(5) {
                self.last_idle_look = now;
                self.app_colors.save();
                if self.pool.expire() > 0 && self.memory_trim.is_none() {
                    self.trim_memory_in(Duration::ZERO);
                }
            }
            if let Some((_, rounds)) = self.memory_trim.filter(|(at, _)| now >= *at) {
                self.pool.expire();
                self.pool.free_memory();
                if rounds == TRIM_ROUNDS {
                    self.edge_fills.free_memory();
                }
                let _ = unsafe { self.dev.dcomp.Commit() };
                self.dev.gpu.trim_gpu_memory(rounds == TRIM_ROUNDS - 1);
                self.memory_trim = (rounds > 1).then(|| (now + TRIM_GAP, rounds - 1));
            }
            let _ = self.pool.prepare(&self.dev.gpu, &self.dev.dcomp);
            let _ = self.edge_fills.prepare(&self.dev.gpu, &self.dev.dcomp);
        }
        for stage in &mut self.stages {
            if stage
                .departure
                .as_ref()
                .is_some_and(|d| d.captured_at.elapsed() >= DEPARTURE_MAX_AGE)
            {
                stage.departure = None;
            }
        }
    }

    fn trim_memory_in(&mut self, wait: Duration) {
        self.memory_trim = Some((Instant::now() + wait, TRIM_ROUNDS));
    }

    pub fn overlay_handles(&self) -> Vec<isize> {
        self.stages.iter().map(|s| s.surface.raw_handle()).collect()
    }

    pub fn is_visible(&self) -> bool {
        self.stages.iter().any(|s| s.visible)
    }

    /// True while any stage is visible and still actively covering the desktop (i.e. not
    /// already dissolving back onto resting native windows).
    pub fn is_actively_visible(&self) -> bool {
        self.stages
            .iter()
            .any(|s| s.visible && s.dissolve_until_ns.is_none())
    }

    pub fn has_post_slide_hold(&self) -> bool {
        self.stages.iter().any(MonitorStage::has_post_slide_hold)
    }

    /// Whether a tile has landed that nobody has told so yet.
    pub fn has_landed_tiles(&self, now_ns: u64) -> bool {
        let landed = |n: &WindowNode| {
            let end = n.motion_end_ns();
            n.sm.is_active() && !n.sm.is_holding_post_slide() && end.is_some_and(|e| now_ns >= e)
        };
        let mut stages = self.stages.iter().filter(|s| s.visible);
        stages.any(|s| s.nodes.values().any(landed))
    }

    /// True if any visible stage has an active node (compositing or waiting)
    /// with a pending repaint validation plan.
    pub fn has_active_validation_plans(&self) -> bool {
        self.stages.iter().any(|stage| {
            stage.visible
                && stage.nodes.values().any(|node| {
                    node.sm.is_active() && node.plan.is_some_and(|p| p.wait_reason.is_some())
                })
        })
    }

    pub fn has_pending_launch(&self) -> bool {
        self.pending_launch.is_some()
    }

    /// Samples the DirectComposition compositor clock so interruptions start
    /// from the exact currently presented frame pose on every monitor.
    pub fn sync_composed(
        &mut self,
        area: Option<Rect>,
        timeline: &mut MotionTimeline,
        now_ns: u64,
    ) {
        if timeline.is_deferred() {
            return;
        }
        let any_active = self.stages.iter().any(|s| {
            s.visible
                && (s.has_active_nodes() || s.has_post_slide_hold())
                && match area {
                    Some(rect) => s.is_workspace_slide && s.area == rect,
                    None => !s.is_workspace_slide,
                }
        });
        if !any_active {
            return;
        }
        let Some(last_ns) = win_sched::last_composed_ns(&self.dev.dcomp, self.origin) else {
            return;
        };
        timeline.sync_composed_pose(now_ns, last_ns);
        for stage in &mut self.stages {
            let moves = match area {
                Some(rect) => stage.is_workspace_slide && stage.area == rect,
                None => !stage.is_workspace_slide,
            };
            if !stage.visible || !moves {
                continue;
            }
            for (&win, node) in &mut stage.nodes {
                if !node.sm.is_active() {
                    continue;
                }
                let p = timeline.track_progress(win);
                if let Some(path) = node.local_path {
                    node.current_pose = Pose::new(path.sample(p), node.current_pose.alpha);
                } else if let Some(pose) = timeline.track_pose(win) {
                    node.current_pose = pose;
                }
            }
        }
    }

    /// Whether another display is still busy with an earlier command.
    pub fn runs_elsewhere(&self, generation: u64) -> bool {
        self.stages
            .iter()
            .any(|s| s.visible && s.active_generation != generation && s.has_active_nodes())
    }

    /// Drops retained pool/cache entries for a closed window after its closing PopOut animation
    /// has already cloned any retained GPU texture, leaving active PopOut visuals untouched.
    pub fn forget_closed_cache(&mut self, window: WindowId) {
        self.pending_hidden_paint.remove(&window);
        self.pool.remove_window(window);
        self.edge_fills.remove(window);
        self.app_colors.remove(window);
        self.paint_ns.remove(&window);
        self.repaints.forget(window);
    }

    /// Safely removes a closed or minimized window without flashing active siblings.
    pub fn remove_source(&mut self, window: WindowId, mut cancel: impl FnMut(Rect)) {
        self.forget_departure(window);
        self.pending_hidden_paint.remove(&window);
        self.pool.remove_window(window);
        self.edge_fills.remove(window);
        self.app_colors.remove(window);
        self.paint_ns.remove(&window);
        self.repaints.forget(window);
        if let Some(pending) = &mut self.pending_launch {
            pending.entries.retain(|&(_, w), _| w != window);
        }
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let mut dirty = false;
        for stage in &mut self.stages {
            let others = stage
                .nodes
                .iter()
                .any(|(&w, node)| w != window && node.sm.is_active());
            let leaves = !stage.visible || stage.dissolve_until_ns.is_some() || !others;
            if leaves && let Some(node) = stage.nodes.get_mut(&window) {
                // The stage is on its way out. A tile that disappeared from it now would
                // show the wallpaper for a frame, so it goes with the stage.
                node.hwnd = 0;
                node.shape = TileTransitionShape::PopOut;
                node.sm.apply(NodeEvent::Recover {
                    reason: RecoveryReason::EmergencyStop,
                });
                node.sm.apply(NodeEvent::RecoveryComplete);
                if stage.visible && stage.dissolve_until_ns.is_none() {
                    cancel(stage.area);
                    stage.hide_and_idle_all(now_ns);
                    dirty = true;
                } else if !stage.visible && stage.empty_at_ns.is_none() {
                    stage.nodes.remove(&window);
                }
            } else if let Some(mut node) = stage.nodes.remove(&window) {
                if node.attached_to_scene {
                    let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                    dirty = true;
                }
                node.reset_to_idle();
            }
        }
        if !self
            .stages
            .iter()
            .any(|s| s.visible && !s.is_workspace_slide && s.has_active_nodes())
        {
            self.pending_launch = None;
        }
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    pub fn hide_preview(&mut self, workspace_area: Option<Rect>) {
        if workspace_area.is_none() {
            self.pending_launch = None;
        }
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let mut dirty = false;
        for stage in &mut self.stages {
            if workspace_area.is_none_or(|a| a == stage.area) {
                stage.departure = None;
                if stage.visible {
                    if !stage.is_workspace_slide {
                        self.pending_launch = None;
                    }
                    stage.hide_and_idle_all(now_ns);
                    dirty = true;
                }
            }
        }
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    /// Ends every preview, with the usual soft change to the real windows. The user has
    /// started to work in one of them. A page that is not laid out yet could not show an
    /// answer, so its tile gets a bit more time. Returns false then, and the overlay stays.
    pub fn fade_out(&mut self, now_ns: u64) -> bool {
        let unfinished = |n: &WindowNode| n.page_is_old && n.sm.is_active();
        let limit_ns = self.stage_shown_ns.saturating_add(OLD_PAGE_LIMIT_NS);
        if now_ns < limit_ns
            && self
                .stages
                .iter()
                .any(|s| s.visible && s.nodes.values().any(unfinished))
        {
            return false;
        }
        self.pending_launch = None;
        for stage in self.stages.iter_mut().filter(|s| s.visible) {
            stage.finish_all_nodes();
        }
        self.retire_idle_stages(now_ns);
        true
    }

    /// Whether tiles of a hidden stage go soon. Those that are ready for the next motion stay
    /// for a while.
    pub fn is_leaving(&self) -> bool {
        let mut stages = self.stages.iter();
        stages.any(|s| s.empty_at_ns.is_some() && s.stand_by.is_none())
    }

    /// Frees the tiles of stages that have left the screen.
    pub fn empty_hidden_stages(&mut self, now_ns: u64) {
        let mut emptied = false;
        for stage in &mut self.stages {
            if stage.empty_at_ns.is_some_and(|at| now_ns >= at) {
                emptied |= stage.empty();
            }
        }
        if emptied {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    pub fn cancel_and_hide(&mut self) {
        self.pending_launch = None;
        self.hide_preview(None);
    }

    /// Whether the graphics driver has stopped working, e.g. for an update.
    pub fn has_lost_device(&self) -> bool {
        self.dev.gpu.check_device_healthy().is_err()
    }

    /// See [`D3d11Context::is_current`].
    pub fn has_current_device(&self) -> bool {
        self.dev.gpu.is_current()
    }

    /// Takes the wallpaper from a new Explorer ahead of the next motion. A new picture is
    /// empty for a moment.
    pub fn renew_wallpapers(&mut self) {
        for stage in &mut self.stages {
            stage.renew_wallpaper(&self.dev);
        }
        let _ = unsafe { self.dev.dcomp.Commit() };
    }

    /// Lets the overlay of each area cover the place next to it, as soon as nobody sees it.
    pub fn cover(&mut self, places: &[(Rect, Rect)]) {
        let mut changed = false;
        for stage in &mut self.stages {
            let place = places.iter().find(|(area, _)| *area == stage.area);
            changed |= place.is_some_and(|&(_, place)| stage.cover(&self.dev, place));
        }
        if changed {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    /// Fits the overlays to the displays. A bar that starts again changes the room for
    /// windows several times, so the device and the pictures of the windows stay if they
    /// can. Returns whether the device is a new one.
    pub fn rebuild(&mut self, displays: &[DisplayInfo]) -> Result<bool> {
        self.repaints.clear();
        self.cancel_and_hide();
        self.drop_overview();
        let renew = !self.has_current_device() || self.renew_stages(displays).is_err();
        if renew {
            self.renew_device(displays)?;
        }
        Ok(renew)
    }

    fn renew_device(&mut self, displays: &[DisplayInfo]) -> Result<()> {
        // All that was made with the old one goes before it, see its `Drop`.
        self.stages.clear();
        self.cut_offs.clear();
        self.carriers.clear();
        self.views.clear();
        self.unseen_views = None;
        self.pool.clear();
        self.edge_fills.clear();
        self.frame_skins.clear();
        self.last_warm_attempt.clear();
        self.switcher = None;
        if let Some(sign) = &self.switcher_preview_sign {
            sign.show(false);
        }
        self.dev = SharedCompositorDevice::new()?;
        self.renew_stages(displays)
    }

    fn renew_stages(&mut self, displays: &[DisplayInfo]) -> Result<()> {
        self.stages = MonitorStage::build_all(displays, &self.dev)?;
        unsafe { self.dev.dcomp.Commit() }
    }
}

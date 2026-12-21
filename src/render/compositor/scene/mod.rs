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

mod cache;
mod capture_events;
mod launch;
mod planning;
mod prepare;
mod presentation;
mod stage;
#[cfg(test)]
mod tests;
mod workspace;

use stage::SharedCompositorDevice;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionSurface,
    IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_VISIBLE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE, GetAwarenessFromDpiAwarenessContext,
    GetDpiForWindow, GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetShellWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
    WS_EX_TOPMOST,
};
use windows::core::{HRESULT, IUnknown, Interface, PCSTR, Result, w};

use crate::displays::DisplayInfo;
use crate::lab::{DisposableSurface, WATCHDOG_OVERDUE_GRACE_MS};
use crate::layout::{Rect, WindowId};
use crate::render::compositor::capture::{
    CaptureEvent, CaptureTarget, PairCapture, ValidatedGpuFrame,
};
use crate::render::compositor::diagnostics::{DiagnosticsRecorder, DiagnosticsSummary};
use crate::render::compositor::handoff::{
    HandoffPlan, NativeAlignment, TileTransitionShape, check_native_alignment,
};
use crate::render::compositor::scheduler::{
    LocalTransferPath, monitor_frame_period_ns, win_sched, window_corner_radius_px,
};
use crate::render::compositor::state::{
    HandoffReason, NodeAction, NodeEvent, RecoveryReason, WindowCompositorState,
};
use crate::render::compositor::texture_pool::{
    CacheMissReason, DEFAULT_POOL_TTL, DESTINATION_CACHE_MAX_AGE, GpuTexturePool, SnapshotScale,
    TexturePoolConfig, TexturePoolStats, WARM_CACHE_REFRESH_AGE,
};
use crate::render::compositor::validation::{ClientEngineHint, TransitionCategory};
use crate::render::compositor::window_node::{
    AuthoritativeContent, LiveThumbVisual, SharedThumbHandle, StillSource, WindowNode,
    compute_source_content_scale, plan_atomic_destination_replacement, shrink_landing,
};
use crate::render::d3d11::D3d11Context;
use crate::timeline::{
    EvaluatedTrack, FrameStatus, MotionTimeline, Pose, TrackTarget, TransitionKind,
    compute_desktop_background_crop, intersect_rect,
};
use crate::win32::{PlatformBackend, Win32Backend};

pub const MAX_TRANSACTION_WAIT_NS: u64 = 220 * 1_000_000;
// T3 can submit a blank reset after 300 ms and its first painted frame
// around 500 ms. This is a ceiling, never a minimum dwell.
const ELECTRON_CLOSE_WAIT_NS: u64 = 720_000_000;
const EXIT_DURATION_NS: u64 = 180_000_000;

/// Selects the unique monitor stage that owns a capture event for `(monitor_id, generation)`,
/// strictly excluding `MonitorLeave` nodes so cross-monitor transfers never route to the
/// departing monitor regardless of display enumeration order.
pub(crate) fn select_capture_target_stage(
    candidates: &[(u32, u64, bool, TileTransitionShape)],
    monitor_id: u32,
    generation: u64,
) -> Option<usize> {
    candidates.iter().position(|&(mon, gen_id, active, shape)| {
        mon == monitor_id
            && gen_id == generation
            && active
            && !matches!(shape, TileTransitionShape::MonitorLeave)
    })
}

/// A destination-size Chromium capture can still contain a temporary scroll
/// position. Keep the complete cached layout until the native window takes over.
pub(super) fn keep_arrival_preview(
    kind: TransitionKind,
    path: Option<LocalTransferPath>,
    shape: TileTransitionShape,
    engine: ClientEngineHint,
    content: AuthoritativeContent,
) -> bool {
    if engine != ClientEngineHint::ChromiumElectron
        || content != AuthoritativeContent::CachedDestination
    {
        return false;
    }
    if let Some(path) = path {
        return !path.leaving;
    }
    kind == TransitionKind::MoveAndFollow
        && matches!(
            shape,
            TileTransitionShape::Shrink
                | TileTransitionShape::Grow {
                    is_divider: false,
                    ..
                }
        )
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
    if len <= 0 {
        return 0;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &unit in &buf[..len as usize] {
        hash ^= u64::from(unit);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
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
    pub focused_border_bgra: [u8; 4],
    pub unfocused_border_bgra: [u8; 4],
    pub adaptive_repaint_protection: bool,
    pub pool: TexturePoolConfig,
    pub diagnostics: bool,
}

impl Default for HybridCompositorConfig {
    fn default() -> Self {
        Self {
            gpu_surface_cache: true,
            rounded_corners: true,
            focused_border_bgra: [0xF8, 0xB8, 0xCE, 0xFF], // #ceb8f8 in BGRA
            unfocused_border_bgra: [0x4F, 0x43, 0x47, 0xFF], // #47434f in BGRA
            adaptive_repaint_protection: true,
            pool: TexturePoolConfig::default(),
            diagnostics: false,
        }
    }
}

/// Parses `#RRGGBB` into `[B, G, R, 255]`.
pub fn parse_hex_bgra(hex: &str, fallback: [u8; 4]) -> [u8; 4] {
    let Some(s) = hex.strip_prefix('#') else {
        return fallback;
    };
    if s.len() != 6 {
        return fallback;
    }
    let (Ok(r), Ok(g), Ok(b)) = (
        u8::from_str_radix(&s[0..2], 16),
        u8::from_str_radix(&s[2..4], 16),
        u8::from_str_radix(&s[4..6], 16),
    ) else {
        return fallback;
    };
    [b, g, r, 255]
}

// A frozen DWM visual belongs to its original stage. Only the immediately
// following transfer may reuse it, with the same freshness bound as GpuSource.
const SOURCE_MAX_AGE: Duration = Duration::from_secs(2);
// A closing window's validated still is only useful for the reflow command
// that follows its removal. Keep the pending slot small and short-lived.
pub(crate) const PENDING_EXIT_MAX: usize = 4;
pub(crate) const PENDING_EXIT_TTL: Duration = Duration::from_millis(500);
const PENDING_EXIT_SIZE_TOLERANCE_PX: i32 = 2;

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
        self.key == key && self.captured_at.elapsed() < SOURCE_MAX_AGE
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

/// Validated still retained from a closing window until the close reflow
/// can attach it to an ephemeral dead-HWND PopOut node.
struct PendingExit {
    window: WindowId,
    monitor_id: u32,
    scale: SnapshotScale,
    tile_rect: Rect,
    start_pose: Option<Pose>,
    source_content_size: (i32, i32),
    source: StillSource,
    captured_at: Instant,
}

impl PendingExit {
    fn matches(
        &self,
        target: &TrackTarget,
        monitor_id: u32,
        scale: SnapshotScale,
        now: Instant,
    ) -> bool {
        self.window == target.window
            && self.monitor_id == monitor_id
            && self.scale == scale
            && self.tile_rect == target.start.rect
            && pending_exit_size_matches(self.source_content_size, target.start.rect)
            && now.saturating_duration_since(self.captured_at) < PENDING_EXIT_TTL
    }
}

fn pending_exit_size_matches(size: (i32, i32), rect: Rect) -> bool {
    size.0 > 0
        && size.1 > 0
        && rect.width > 0
        && rect.height > 0
        && (size.0 - rect.width).abs() <= PENDING_EXIT_SIZE_TOLERANCE_PX
        && (size.1 - rect.height).abs() <= PENDING_EXIT_SIZE_TOLERANCE_PX
}

fn is_popout_target(target: &TrackTarget) -> bool {
    target.start.alpha > target.end.alpha && target.end.alpha == 0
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

type StagedSurface = (Rc<IDCompositionSurface>, (i32, i32));

#[derive(Copy, Clone, Debug)]
struct ResizePlan {
    effective_shape: TileTransitionShape,
    category: TransitionCategory,
    adaptive_extra: u64,
    is_reversed_growth: bool,
    large_shrink: bool,
    was_uncloaked_resize: bool,
}

fn covers_destination(tex_size: (i32, i32), end: Rect) -> bool {
    tex_size.0 >= end.width && tex_size.1 >= end.height
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Normal,
    PaintedGrowth,
    CoveredReflow,
    CloseReflow,
    LocalReshape,
}

#[derive(Default)]
enum LaunchContent {
    #[default]
    Missing,
    // Normal launches may keep an existing preview without installing a surface.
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
    mode: LaunchMode,
    entries: HashMap<(u32, WindowId), LaunchEntry>,
    is_monitor_transfer: bool,
    recent_reversal: bool,
}

impl PendingLaunch {
    fn ready(&self) -> bool {
        !self.entries.values().any(LaunchEntry::waiting)
    }

    fn accepts(&self, size: (i32, i32), end: Rect) -> bool {
        self.mode == LaunchMode::Normal || covers_destination(size, end)
    }
}

/// Persistent DirectComposition visual stage owned for a single physical monitor.
struct MonitorStage {
    monitor_id: u32,
    device_name: String,
    area: Rect,
    scale: SnapshotScale,
    refresh_hz: Option<u32>,
    surface: DisposableSurface,
    _target: IDCompositionTarget,
    _root_visual: IDCompositionVisual2,
    _wallpaper: Option<(IDCompositionVisual2, SharedThumbHandle)>,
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
}

/// Persistent multi-monitor Hybrid GPU Compositor.
pub struct HybridCompositor {
    dev: SharedCompositorDevice,
    stages: Vec<MonitorStage>,
    pool: GpuTexturePool,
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
    pending_exits: Vec<PendingExit>,
    /// Windows resized while hidden or cloaked mid-repaint that must pass WGC
    /// validation on their next workspace reveal instead of using raw DirectLive.
    pending_hidden_paint: HashSet<WindowId>,
    /// Per-(window, width, height, scale) warm-attempt throttle so moving a window to a
    /// brand-new dimension (e.g. split -> full) is never locked out by an earlier size!
    last_warm_attempt: HashMap<(WindowId, i32, i32, SnapshotScale), Instant>,
    warm_after_shrink_ns: Option<u64>,
    warm_after_content_change_ns: Option<u64>,
    last_idle_trim: Instant,
    idle_gpu_trim_due: Option<Instant>,
    retired_handoffs: Vec<(u64, WindowId, u32)>,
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
            dev,
            stages,
            pool,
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
            pending_exits: Vec::with_capacity(PENDING_EXIT_MAX),
            pending_hidden_paint: HashSet::with_capacity(8),
            last_warm_attempt: HashMap::with_capacity(16),
            warm_after_shrink_ns: None,
            warm_after_content_change_ns: None,
            last_idle_trim: Instant::now(),
            idle_gpu_trim_due: Some(Instant::now() + Duration::from_secs(8)),
            retired_handoffs: Vec::with_capacity(8),
        })
    }

    /// Drains `(generation, window, monitor_id)` tuples for nodes whose native handoff
    /// just committed so [`HybridCaptureManager`] can transition them out of active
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
        }
        self.pending_exits.clear();
        let rounded_changed = self.config.rounded_corners != config.rounded_corners;
        self.pool.set_cache_enabled(config.gpu_surface_cache);
        if !config.gpu_surface_cache {
            self.warm_after_content_change_ns = None;
        } else {
            self.pool.reconfigure(config.pool);
        }
        self.diag.set_enabled(config.diagnostics);
        self.config = config;
        if rounded_changed {
            for stage in &mut self.stages {
                let r = window_corner_radius_px(stage.scale.dpi_x, config.rounded_corners);
                for node in stage.nodes.values() {
                    let _ = node.set_corner_radius(r);
                }
            }
        }
    }

    pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
        self.pool.set_visible_windows(visible);
    }

    pub fn mark_pending_hidden_paint(&mut self, windows: &[WindowId]) {
        for &window in windows {
            self.pending_hidden_paint.insert(window);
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
                self.pending_hidden_paint.insert(window);
            }
        }
    }

    pub fn invalidate_user_content(&mut self, window: WindowId) {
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
        if !self.is_visible() {
            if now.saturating_duration_since(self.last_idle_trim) >= Duration::from_secs(5) {
                self.last_idle_trim = now;
                if self.pool.trim_idle() > 0 {
                    let _ = unsafe { self.dev.dcomp.Commit() };
                    self.dev.gpu.flush();
                }
            }
            if self.idle_gpu_trim_due.is_some_and(|at| now >= at) {
                self.idle_gpu_trim_due = None;
                self.pool.trim_idle();
                let _ = unsafe { self.dev.dcomp.Commit() };
                self.dev.gpu.trim_gpu_memory();
            }
        }
        for stage in &mut self.stages {
            if stage
                .departure
                .as_ref()
                .is_some_and(|d| d.captured_at.elapsed() >= SOURCE_MAX_AGE)
            {
                stage.departure = None;
            }
        }
        self.pending_exits
            .retain(|exit| now.saturating_duration_since(exit.captured_at) < PENDING_EXIT_TTL);
    }

    fn purge_expired_pending_exits(&mut self, now: Instant) {
        self.pending_exits
            .retain(|exit| now.saturating_duration_since(exit.captured_at) < PENDING_EXIT_TTL);
    }

    /// A resting window can have an idle capture without ever having had
    /// a scene node. Use its last visible placement, even after HWND destruction.
    pub(crate) fn stage_exit_source(
        &mut self,
        tile: &crate::layout::TilePlacement,
        handle: crate::model::HandleFingerprint,
    ) -> bool {
        let now = Instant::now();
        self.purge_expired_pending_exits(now);
        let Some(stage) = self.stages.get_mut(tile.monitor) else {
            return false;
        };
        let window = tile.window;
        let rect = tile.rect;
        if rect.is_empty() || !stage.area.overlaps(rect) {
            return false;
        }

        let interrupted_pose = stage.nodes.get(&window).and_then(|node| {
            (node.sm.is_active()
                && node.hwnd == handle.hwnd
                && node.pid == handle.pid
                && !node.current_pose.rect.is_empty()
                && node.current_pose.alpha > 0)
                .then_some(node.current_pose)
        });
        let pooled = if self.config.gpu_surface_cache {
            self.pool
                .lookup_detailed(
                    window,
                    rect.width,
                    rect.height,
                    stage.scale,
                    DESTINATION_CACHE_MAX_AGE,
                    query_window_title_hash(handle.hwnd),
                )
                .ok()
                .and_then(|(meta, surface)| {
                    let size = (meta.content_width as i32, meta.content_height as i32);
                    (meta.hwnd == handle.hwnd
                        && meta.pid == handle.pid
                        && meta.monitor_id == stage.monitor_id
                        && pending_exit_size_matches(size, rect))
                    .then_some((StillSource::GpuSurface(surface), size))
                })
        } else {
            None
        };
        let candidate = pooled.or_else(|| {
            stage.nodes.get_mut(&window).and_then(|node| {
                if node.hwnd != handle.hwnd
                    || node.pid != handle.pid
                    || node.end_pose.rect != rect
                    || !node.has_validated_source_backing()
                {
                    return None;
                }
                let (source, size, dpi, _) = node.take_source_backing_for_exit()?;
                (dpi == stage.scale.dpi_x && pending_exit_size_matches(size, rect))
                    .then_some((source, size))
            })
        });
        let Some((source, source_content_size)) = candidate else {
            return false;
        };
        if self.pending_exits.len() >= PENDING_EXIT_MAX {
            self.pending_exits.remove(0);
        }
        self.pending_exits.push(PendingExit {
            window,
            monitor_id: stage.monitor_id,
            scale: stage.scale,
            tile_rect: rect,
            start_pose: interrupted_pose,
            source_content_size,
            source,
            captured_at: now,
        });
        true
    }

    pub fn overlay_handles(&self) -> Vec<isize> {
        self.stages.iter().map(|s| s.surface.raw_handle()).collect()
    }

    pub fn is_visible(&self) -> bool {
        self.stages.iter().any(|s| s.visible)
    }

    pub fn has_post_slide_hold(&self) -> bool {
        self.stages.iter().any(MonitorStage::has_post_slide_hold)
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
        if area.is_none() {
            for stage in &mut self.stages {
                if !stage.visible || stage.is_workspace_slide {
                    continue;
                }
                for (&win, node) in &mut stage.nodes {
                    if !node.sm.is_active() {
                        continue;
                    }
                    node.last_composed_ns = Some(last_ns);
                    let p = timeline.track_progress(win);
                    if let Some(path) = node.local_path {
                        node.current_pose = Pose::new(path.sample(p), node.current_pose.alpha);
                    } else if let Some(pose) = timeline.track_pose(win) {
                        node.current_pose = pose;
                    }
                }
            }
        }
    }

    /// Safely removes a closed or minimized window without flashing active siblings.
    pub fn remove_source(&mut self, window: WindowId, mut cancel: impl FnMut(Rect)) {
        self.forget_departure(window);
        self.pending_hidden_paint.remove(&window);
        self.pool.remove_window(window);
        if let Some(pending) = &mut self.pending_launch {
            pending.entries.retain(|&(_, w), _| w != window);
        }
        let mut dirty = false;
        for stage in &mut self.stages {
            if let Some(mut node) = stage.nodes.remove(&window) {
                if node.attached_to_scene {
                    let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                    dirty = true;
                }
                node.reset_to_idle();
                if !stage.has_active_nodes() && stage.visible {
                    cancel(stage.area);
                    stage.hide_and_idle_all();
                    dirty = true;
                }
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
            self.pending_exits.clear();
        }
        let mut dirty = false;
        for stage in &mut self.stages {
            if workspace_area.is_none_or(|a| a == stage.area) {
                stage.departure = None;
                self.pending_exits
                    .retain(|exit| exit.monitor_id != stage.monitor_id);
                if stage.visible {
                    if !stage.is_workspace_slide {
                        self.pending_launch = None;
                    }
                    stage.hide_and_idle_all();
                    dirty = true;
                }
            }
        }
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    pub fn cancel_and_hide(&mut self) {
        self.pending_launch = None;
        self.hide_preview(None);
    }

    pub fn rebuild(&mut self, displays: &[DisplayInfo]) -> Result<()> {
        self.pending_launch = None;
        self.pending_hidden_paint.clear();
        self.cancel_and_hide();
        self.pool.clear();
        let dev = SharedCompositorDevice::new()?;
        let stages = MonitorStage::build_all(displays, &dev)?;
        let _ = unsafe { dev.dcomp.Commit() };
        self.dev = dev;
        self.stages = stages;

        Ok(())
    }
}

impl Drop for HybridCompositor {
    fn drop(&mut self) {
        self.cancel_and_hide();
        self.pool.clear();
    }
}

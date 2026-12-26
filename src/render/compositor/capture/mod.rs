//! Adaptive Windows Graphics Capture (WGC) session manager and asynchronous GPU
//! frame validator running off the UI thread.
//!
//! Shares the compositor's single `D3d11Context`, uses [`GpuGridValidator`]
//! (`cs_5_0` compute shader + non-blocking `D3D11_MAP_FLAG_DO_NOT_WAIT` readback),
//! pools reusable `ID3D11Texture2D` snapshot buffers, and adapts reversal/flat-pane
//! confirmation windows per process via [`AppRepaintProfiler`].

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(windows)]
use crate::{
    model::HandleFingerprint,
    render::{
        compositor::validation::{
            EarlierPage, FrameAnalysis, GpuGridValidator, PageMap, PageTracker, PendingGridTicket,
        },
        d3d11::D3d11Context,
        win_capture::{FrameGuard, frame_qpc_to_origin_ns, qpc_100ns},
    },
    win32::{PlatformBackend, Win32Backend},
};
#[cfg(windows)]
use std::collections::{HashMap, VecDeque};
#[cfg(windows)]
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                ID3D11Texture2D,
            },
            Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::Interface,
};

use crate::layout::WindowId;
use crate::render::compositor::diagnostics::RejectReason;
use crate::render::compositor::state::HandoffReason;
use crate::render::compositor::texture_pool::SnapshotScale;
use crate::render::compositor::validation::{
    AppRepaintProfiler, ClientEngineHint, SafeEdgeBands, TransitionCategory,
};
#[cfg(windows)]
use crate::render::compositor::validation::{Layout, ResizeGridResult};

const PROBE_ACTIVE_WAIT_MS: u64 = 3;
const POST_HANDOFF_WATCH_MS: u64 = 350;
pub use crate::render::win_capture::SETTLE_TOLERANCE_PX;

/// Capture/validation request submitted for one window during a transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct CaptureTarget {
    pub generation: u64,
    pub content_epoch: u64,
    pub window: WindowId,
    pub hwnd: isize,
    pub pid: u32,
    pub old_width: i32,
    pub old_height: i32,
    pub target_width: i32,
    pub target_height: i32,
    pub not_before_ns: u64,
    pub is_reversed_growth: bool,
    pub previous_content_hash: Option<u64>,
    pub deadline_ns: u64,
    pub monitor_deadline_ns: u64,
    pub adaptive_protection: bool,
    pub was_uncloaked_resize: bool,
    pub source_dpi: u32,
    pub target_dpi: u32,
    pub monitor_id: u32,
    pub hdr_white_level: Option<NonZeroU32>,
    pub cache_only: bool,
    pub category: TransitionCategory,
    pub engine_hint: ClientEngineHint,
    /// The tile shows the app's last layout of this size.
    pub shows_layout: bool,
    /// The user has worked in the app since, so some of its text may be out of date.
    pub layout_is_old: bool,
    /// The window has just opened, and its tile is bare until the first good picture.
    pub is_new: bool,
    /// The app had time to paint such a window before it got this size.
    pub had_page: bool,
}

impl CaptureTarget {
    fn dpi_changed(&self) -> bool {
        self.source_dpi != 0 && self.target_dpi != 0 && self.source_dpi != self.target_dpi
    }
}

#[cfg(windows)]
impl CaptureTarget {
    fn pixel_format(&self) -> DirectXPixelFormat {
        if self.hdr_white_level.is_some() {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        }
    }

    // A resting snapshot needs its own validation. The resize probe keeps
    // comparing a dark margin to the old seam even after the page has settled.
    fn resting_after_reshape(self, now_ns: u64) -> Option<Self> {
        if self.cache_only
            || self.source_dpi != self.target_dpi
            || !matches!(
                self.category,
                TransitionCategory::LayoutReshape | TransitionCategory::RapidReversal
            )
            || !((self.old_width > self.target_width && self.old_height < self.target_height)
                || (self.old_width < self.target_width && self.old_height > self.target_height))
        {
            return None;
        }
        Some(Self {
            generation: 0,
            cache_only: true,
            old_width: self.target_width,
            old_height: self.target_height,
            not_before_ns: now_ns,
            deadline_ns: now_ns.saturating_add(1_500_000_000),
            monitor_deadline_ns: 0,
            is_reversed_growth: false,
            was_uncloaked_resize: false,
            previous_content_hash: None,
            adaptive_protection: false,
            category: TransitionCategory::SmallAdjustment,
            shows_layout: false,
            layout_is_old: false,
            is_new: false,
            had_page: false,
            ..self
        })
    }

    fn is_shrink(&self) -> bool {
        self.target_width <= self.old_width && self.target_height <= self.old_height
    }

    /// Chromium first submits its old page at the new size, then draws new
    /// caption buttons over it, and only then lays the page out again.
    fn first_frame_may_be_cut_off(&self) -> bool {
        self.is_shrink()
            && !self.dpi_changed()
            && self.engine_hint == ClientEngineHint::ChromiumElectron
    }

    /// Whether to tell the app's new layout from its old page by comparing pages. The
    /// sizes can be the same if the app has not painted since an earlier resize.
    fn follows_page(&self) -> bool {
        self.compares_pages() && !self.dpi_changed()
    }

    /// Whether to look for the layout that the app had at this size before. A page of
    /// another scale cannot be compared, but this one can.
    fn compares_pages(&self) -> bool {
        self.engine_hint == ClientEngineHint::ChromiumElectron && !self.cache_only
    }

    fn resizes(&self) -> bool {
        (self.old_width, self.old_height) != (self.target_width, self.target_height)
    }

    fn changes_less_than(&self, px: i32) -> bool {
        (self.target_width - self.old_width).abs() < px
            && (self.target_height - self.old_height).abs() < px
    }

    fn effective_monitor_deadline_ns(&self) -> u64 {
        self.monitor_deadline_ns
            .max(self.deadline_ns.saturating_add(200_000_000))
    }
}

/// Validated GPU-resident window frame produced on the shared D3D11 device.
#[cfg(windows)]
#[derive(Clone)]
pub struct ValidatedGpuFrame {
    pub generation: u64,
    pub window: WindowId,
    pub monitor_id: u32,
    pub frame_seq: u64,
    pub frame_token: u64,
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pub(crate) owner: Arc<()>,
    pub width: u32,
    pub height: u32,
    pub frame_qpc_100ns: i64,
    pub capture_scale: SnapshotScale,
    pub dominant_bg_bgra: Option<[u8; 4]>,
    pub interior_edge_density: f32,
    pub dark_band_mask: (u16, u16),
    pub content_hash: u64,
    /// What the page looks like, if the app is one that lays it out late.
    pub layout: Option<Layout>,
}

#[cfg(windows)]
impl ValidatedGpuFrame {
    pub(crate) fn bytes_per_pixel(&self) -> usize {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.texture.GetDesc(&mut desc) };
        crate::render::compositor::texture_pool::bytes_per_pixel(desc.Format).unwrap_or(8)
    }

    /// Returns the underlying D3D11 texture for recycling only when no other
    /// cloned `ValidatedGpuFrame` (e.g. a paired Provisional + Ready event)
    /// still references it.
    pub fn into_unique_texture(
        self,
    ) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        (Arc::strong_count(&self.owner) == 1).then_some(self.texture)
    }
}

#[cfg(windows)]
unsafe impl Send for ValidatedGpuFrame {}

/// Event emitted back to the compositor UI thread when a window validates, updates
/// provisionally, revokes readiness, or rejects.
#[derive(Copy, Clone, Debug)]
pub enum CaptureEvent {
    FrameRejected {
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        reason: RejectReason,
    },
    /// Usable valid GPU texture arrived while newer same-size frames are still pending
    /// validation or while monitoring continues. Safe to present on Layer 4, NEVER
    /// authorizes final native handoff on its own.
    ProvisionalFrame {
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        dominant_bg_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        interior_edge_density: f32,
        content_hash: u64,
        frame_ns: Option<u64>,
        frame_seq: u64,
        frame_token: u64,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
    },
    /// A newer invalidating or incomplete frame arrived BEFORE native handoff committed;
    /// revokes provisional handoff authorization while keeping the immutable valid Layer 4
    /// GPU texture covering the window.
    ReadinessRevoked {
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        frame_seq: u64,
        reason: RejectReason,
    },
    FrameReady {
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        dominant_bg_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        interior_edge_density: f32,
        content_hash: u64,
        frame_ns: Option<u64>,
        capture_startup_us: Option<u64>,
        saw_transient: bool,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        frame_seq: u64,
        frame_token: u64,
        newest_received_seq: u64,
        client_paint_ms: Option<f64>,
        /// Its picture is for later motions. The tile already looks like this.
        is_shown: bool,
        reason: HandoffReason,
    },
    CacheSnapshotReady {
        window: WindowId,
        content_epoch: u64,
        hwnd: isize,
        pid: u32,
        monitor_id: u32,
        dpi_x: u32,
        width: u32,
        height: u32,
        frame_seq: u64,
        frame_token: u64,
        dominant_bg_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        interior_edge_density: f32,
        content_hash: u64,
    },
}

/// Returns `true` when `target` is high-risk enough to stay continuously monitored by
/// WGC after provisional `FrameReady` until native handoff commits (plus brief passive
/// post-handoff learning), while keeping fast native Rust adjustments zero-overhead.
pub(crate) fn should_monitor_until_handoff(target: &CaptureTarget, is_multi_stage: bool) -> bool {
    if target.cache_only || !target.adaptive_protection {
        return false;
    }
    target.engine_hint == ClientEngineHint::ChromiumElectron
        || is_multi_stage
        || target.is_reversed_growth
        || target.dpi_changed()
        || matches!(
            target.category,
            TransitionCategory::LayoutReshape
                | TransitionCategory::WorkspaceRestore
                | TransitionCategory::MonitorDpiTransfer
                | TransitionCategory::RapidReversal
        )
}

/// Returns `true` if a WGC frame's content dimensions represent an unsettled/invalidating
/// intermediate frame for a transition from `(old_w, old_h)` to `(target_w, target_h)`.
pub(crate) fn frame_is_invalidating_size(
    width: i32,
    height: i32,
    _old_w: i32,
    _old_h: i32,
    target_w: i32,
    target_h: i32,
) -> bool {
    if width <= 0 || height <= 0 {
        return true;
    }
    !crate::render::win_capture::bounds_settled(width, height, target_w, target_h)
}

/// Returns `true` when an in-flight GPU readback from `frame_qpc_100ns` has been
/// superseded by a newer invalidating frame (narrow/empty/DPI-unsettled) and must be discarded.
pub(crate) fn is_inflight_stale_after_invalidation(
    frame_qpc_100ns: i64,
    last_invalidation_qpc_100ns: Option<i64>,
) -> bool {
    last_invalidation_qpc_100ns.is_some_and(|inv| frame_qpc_100ns <= inv)
}

/// Configuration for adaptive WGC session lifetimes.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct CapturePoolConfig {
    pub max_warm_sessions: usize,
    pub warm_retention_ms: u64,
}

impl Default for CapturePoolConfig {
    fn default() -> Self {
        Self {
            max_warm_sessions: 2,
            warm_retention_ms: 3_000,
        }
    }
}

#[derive(Default)]
struct WorkerCommandState {
    batch_seq: u64,
    targets: Vec<CaptureTarget>,
    warm_targets: Vec<CaptureTarget>,
    handoff_committed: Vec<(u64, WindowId, u32)>,
    transition_active: bool,
    finish_active: bool,
    replace_monitors: Vec<u32>,
    replace_windows: Vec<WindowId>,
    replace_all: bool,
    #[cfg(windows)]
    submitted_100ns: Option<i64>,
    #[cfg(windows)]
    invalidate: bool,
    #[cfg(windows)]
    evict_windows: Vec<WindowId>,
    config: CapturePoolConfig,
}

#[derive(Default)]
struct CaptureShared {
    state: Mutex<WorkerCommandState>,
    wake: Condvar,
    frame_signal: AtomicBool,
    shutdown: AtomicBool,
    active_sessions: AtomicUsize,
    profiler: Mutex<AppRepaintProfiler>,
    #[cfg(windows)]
    validated_frames: Mutex<Vec<ValidatedGpuFrame>>,
    #[cfg(windows)]
    recycled_textures: Mutex<VecDeque<RecycledTexture>>,
    #[cfg(windows)]
    pages: Mutex<PageMemory>,
}

/// The pages of windows as they last looked at each size.
#[cfg(windows)]
#[derive(Default)]
struct PageMemory(HashMap<WindowId, VecDeque<KnownPage>>);

#[cfg(windows)]
struct KnownPage {
    hwnd: isize,
    size: (i32, i32),
    page: PageMap,
    seen: Instant,
    /// The app was done with it. Any other one only tells what it showed last.
    settled: bool,
}

#[cfg(windows)]
impl PageMemory {
    /// As many sizes as the texture pool can hold for one window.
    const SIZES: usize = 8;
    /// A command key brings new pictures right before the resize.
    const CURRENT: Duration = Duration::from_millis(1_000);
    /// A key that stays down needs less to send the edge across the whole display.
    const RECENT: Duration = Duration::from_millis(3_000);

    /// Keeps the page that a window shows at its new size. As long as it is not `settled`,
    /// it can still move, so it does not take the place of one that is.
    fn remember(&mut self, target: &CaptureTarget, page: PageMap, settled: bool) {
        let known = self.0.entry(target.window).or_default();
        let size = (target.target_width, target.target_height);
        let same = |k: &KnownPage| k.size == size && k.page.dpi() == page.dpi();
        known.retain(|k| k.hwnd == target.hwnd && k.settled && !(settled && same(k)));
        known.truncate(Self::SIZES - 1);
        known.push_front(KnownPage {
            hwnd: target.hwnd,
            size,
            page,
            seen: Instant::now(),
            settled,
        });
    }

    fn tracker(&self, target: &CaptureTarget) -> PageTracker {
        let next = (target.target_width, target.target_height);
        let old = (target.old_width, target.old_height);
        let mut before = Vec::new();
        let mut known = None;
        if target.compares_pages() {
            let pages = self.0.get(&target.window).into_iter().flatten();
            let ours = |k: &&KnownPage| k.hwnd == target.hwnd && k.page.dpi() == target.target_dpi;
            for (age, k) in pages.filter(ours).enumerate() {
                if k.size == next {
                    if k.settled {
                        known = Some(k.page.clone());
                    }
                } else if !target.dpi_changed() && (k.size == old || age < 2) {
                    // The newest one is what the app painted last.
                    before.push(EarlierPage {
                        size: k.size,
                        page: k.page.clone(),
                        is_current: k.size == old && k.seen.elapsed() < Self::CURRENT,
                        is_recent: k.seen.elapsed() < Self::RECENT,
                    });
                }
            }
        }
        let tracker = PageTracker::new(before, known);
        if target.compares_pages() {
            tracker.with_page_at(Win32Backend::page_top(target.hwnd))
        } else {
            tracker
        }
    }
}

impl CaptureShared {
    fn new(config: CapturePoolConfig) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WorkerCommandState {
                config,
                ..Default::default()
            }),
            #[cfg(windows)]
            validated_frames: Mutex::new(Vec::with_capacity(8)),
            ..Default::default()
        })
    }

    fn commands(&self) -> std::sync::MutexGuard<'_, WorkerCommandState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn profiler(&self) -> std::sync::MutexGuard<'_, AppRepaintProfiler> {
        self.profiler.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[cfg(windows)]
    fn pages(&self) -> std::sync::MutexGuard<'_, PageMemory> {
        self.pages.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Off-UI-thread adaptive WGC capture & GPU validation engine.
pub struct HybridCaptureManager {
    shared: Arc<CaptureShared>,
    worker: Option<JoinHandle<()>>,
}

impl HybridCaptureManager {
    #[cfg(windows)]
    pub fn spawn<F>(
        origin: Instant,
        shared_gpu: Option<crate::render::d3d11::D3d11Context>,
        config: CapturePoolConfig,
        mut on_event: F,
    ) -> Self
    where
        F: FnMut(CaptureEvent) + Send + 'static,
    {
        let shared = CaptureShared::new(config);
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("motionwm-hybrid-capture".to_owned())
            .spawn(move || {
                worker::run_capture_worker(worker_shared, origin, shared_gpu, &mut on_event);
            })
            .expect("spawn hybrid capture worker");
        Self {
            shared,
            worker: Some(worker),
        }
    }

    #[cfg(not(windows))]
    pub fn spawn<F>(origin: Instant, config: CapturePoolConfig, _on_event: F) -> Self
    where
        F: FnMut(CaptureEvent) + Send + 'static,
    {
        let _ = origin;
        let shared = CaptureShared::new(config);
        Self {
            shared,
            worker: None,
        }
    }

    /// Return an exclusively owned, unused snapshot from this manager's shared device.
    #[cfg(windows)]
    pub fn recycle_texture(&self, tex: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D) {
        self.shared.recycle_texture(tex);
    }

    pub fn active_session_count(&self) -> usize {
        self.shared.active_sessions.load(Ordering::Relaxed)
    }

    pub fn reconfigure(&self, config: CapturePoolConfig) {
        let mut guard = self.shared.commands();
        guard.config = config;
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Seeds client engine identity (e.g. `ChromiumElectron` from `Chrome_WidgetWin_*`).
    pub fn set_client_engine_hint(&self, pid: u32, hint: ClientEngineHint) {
        if pid == 0 || hint == ClientEngineHint::Unknown {
            return;
        }
        let mut prof = self.shared.profiler();
        prof.set_client_engine_hint(pid, hint);
    }

    /// Queries transition-category-aware post-slide wait ceiling for `(pid, category)`.
    pub fn category_adaptive_extra_ns(
        &self,
        pid: u32,
        category: TransitionCategory,
        base_extra_ns: u64,
    ) -> u64 {
        let prof = self.shared.profiler();
        prof.category_adaptive_extra_ns(pid, category, base_extra_ns)
    }

    /// Notifies the capture worker that native handoff has committed for `(generation, window, monitor_id)`
    /// without bumping `batch_seq` (so sibling windows still validating in the same generation
    /// are never interrupted). Transitions monitored high-risk targets into brief passive
    /// post-handoff learning and parks others cleanly.
    pub fn notify_handoff_committed(&self, generation: u64, window: WindowId, monitor_id: u32) {
        let mut guard = self.shared.commands();
        guard
            .handoff_committed
            .push((generation, window, monitor_id));
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Takes the validated GPU frame matching the exact per-event `frame_token`.
    /// Returns `None` when `frame_token == 0` (event had no attached texture).
    #[cfg(windows)]
    pub fn take_validated_frame(&self, frame_token: u64) -> Option<ValidatedGpuFrame> {
        if frame_token == 0 {
            return None;
        }
        let mut frames = self
            .shared
            .validated_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let idx = frames.iter().position(|f| f.frame_token == frame_token)?;
        Some(frames.swap_remove(idx))
    }

    /// Submits a new batch of capture validation targets, replacing any previous batch.
    pub fn track(&self, generation: u64, mut targets: Vec<CaptureTarget>) {
        for target in &mut targets {
            target.generation = generation;
            target.cache_only = false;
        }
        self.submit(targets, false);
    }

    /// Submits workspace-slide validation targets for a single monitor without
    /// cancelling active validations running concurrently on other monitors.
    pub fn track_monitor(&self, generation: u64, monitor_id: u32, mut targets: Vec<CaptureTarget>) {
        if targets.is_empty() {
            return;
        }
        for target in &mut targets {
            target.generation = generation;
            target.cache_only = false;
        }
        let mut guard = self.shared.commands();
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        #[cfg(windows)]
        {
            guard.submitted_100ns = qpc_100ns();
        }
        guard.transition_active = true;
        guard.finish_active = false;
        guard.warm_targets.clear();
        guard.targets.retain(|t| t.monitor_id != monitor_id);
        guard.targets.extend(targets);
        if !guard.replace_all && !guard.replace_monitors.contains(&monitor_id) {
            guard.replace_monitors.push(monitor_id);
        }
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Submits targets for some windows. All others go on with theirs: their apps still
    /// paint the sizes that they got from an earlier command.
    pub fn track_windows(&self, generation: u64, mut targets: Vec<CaptureTarget>) {
        if targets.is_empty() {
            return;
        }
        for target in &mut targets {
            target.generation = generation;
            target.cache_only = false;
        }
        let mut guard = self.shared.commands();
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        #[cfg(windows)]
        {
            guard.submitted_100ns = qpc_100ns();
        }
        guard.transition_active = true;
        guard.finish_active = false;
        guard.warm_targets.clear();
        for target in &targets {
            guard.targets.retain(|t| t.window != target.window);
            if !guard.replace_all && !guard.replace_windows.contains(&target.window) {
                guard.replace_windows.push(target.window);
            }
        }
        guard.targets.extend(targets);
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Queues background snapshots when no transition targets are pending.
    /// The warm pool can retain their capture sessions for reuse.
    pub fn warm_cache(&self, targets: Vec<CaptureTarget>) {
        if targets.is_empty() {
            return;
        }
        let mut guard = self.shared.commands();
        if !guard.targets.is_empty() {
            return;
        }
        guard.warm_targets = targets;
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Marks the active transition complete while allowing warm sessions to stay cached
    /// within the configured adaptive retention window.
    pub fn finish(&self) {
        let mut guard = self.shared.commands();
        // The final pacer tick can arrive after idle warming has started.
        // Finish each transition once, even if the worker already drained
        // its targets and consumed the first finish notification.
        if !std::mem::take(&mut guard.transition_active) {
            return;
        }
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        guard.targets.clear();
        guard.replace_all = false;
        guard.replace_monitors.clear();
        guard.replace_windows.clear();
        guard.finish_active = true;
        #[cfg(windows)]
        {
            guard.submitted_100ns = None;
        }
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Immediately cancels active probes and closes all cached WGC sessions.
    pub fn clear(&self) {
        self.submit(Vec::new(), true);
    }

    /// Forgets a closed window. A hidden one keeps its pages, as it can return before it
    /// has painted.
    #[cfg(windows)]
    pub fn forget_window(&self, window: WindowId) {
        self.evict_windows(&[window]);
        self.shared.pages().0.remove(&window);
    }

    /// Evicts WGC sessions and queued textures for closed, minimized, or hidden windows.
    pub fn evict_windows(&self, windows: &[WindowId]) {
        if windows.is_empty() {
            return;
        }
        #[cfg(windows)]
        {
            if let Ok(mut frames) = self.shared.validated_frames.lock() {
                frames.retain(|f| !windows.contains(&f.window));
            }
            let mut guard = self.shared.commands();
            for &w in windows {
                if !guard.evict_windows.contains(&w) {
                    guard.evict_windows.push(w);
                }
            }
            guard.targets.retain(|t| !windows.contains(&t.window));
            guard.warm_targets.retain(|t| !windows.contains(&t.window));
            guard.batch_seq = guard.batch_seq.wrapping_add(1);
            drop(guard);
            self.shared.wake.notify_one();
        }
        #[cfg(not(windows))]
        let _ = windows;
    }

    fn submit(&self, targets: Vec<CaptureTarget>, invalidate: bool) {
        let mut guard = self.shared.commands();
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        #[cfg(windows)]
        {
            guard.submitted_100ns = if targets.is_empty() {
                None
            } else {
                qpc_100ns()
            };
            guard.invalidate |= invalidate;
        }
        #[cfg(not(windows))]
        let _ = invalidate;
        guard.transition_active = !targets.is_empty();
        guard.replace_all = true;
        guard.replace_monitors.clear();
        guard.replace_windows.clear();
        guard.targets = targets;
        guard.warm_targets.clear();
        guard.finish_active = false;
        drop(guard);
        self.shared.wake.notify_one();
    }
}

impl Drop for HybridCaptureManager {
    fn drop(&mut self) {
        let mut guard = self.shared.commands();
        self.shared.shutdown.store(true, Ordering::Release);
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        guard.targets.clear();
        drop(guard);
        self.shared.wake.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Disposition of a completed asynchronous GPU readback relative to newer WGC frames.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) enum CompletionDisposition {
    /// Superseded by a newer invalidating frame or already-completed higher sequence.
    Obsolete,
    /// Validated cleanly, but a newer valid-size frame is already queued for validation.
    /// May be used ONLY as a provisional visual texture; MUST NOT authorize native handoff.
    ProvisionalOnly,
    /// Matches the latest received frame with no newer unvalidated frame pending.
    Current,
}

#[cfg(any(windows, test))]
mod confirm;
#[cfg(any(windows, test))]
pub(crate) use confirm::{
    ConfirmationRequirements, FrameSequencer, PaintEvidence, ResizeFacts,
    compute_confirmation_requirements,
};
#[cfg(windows)]
mod sdr;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
const POOL_BYTE_LIMIT: u64 = 64 * 1024 * 1024;
#[cfg(windows)]
const POOL_COUNT_LIMIT: usize = 2;

// Each queue has its own budget. Reject oversized entries before evicting useful ones.
#[cfg(windows)]
fn make_room<T>(
    queue: &mut VecDeque<T>,
    limit: usize,
    bytes: u64,
    size: impl Fn(&T) -> u64,
) -> bool {
    if limit == 0 || bytes > POOL_BYTE_LIMIT {
        return false;
    }
    while queue.len() >= limit.min(POOL_COUNT_LIMIT)
        || queue.iter().map(&size).sum::<u64>() > POOL_BYTE_LIMIT - bytes
    {
        queue.pop_front();
    }
    true
}

#[cfg(windows)]
struct RecycledTexture {
    texture: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
    bytes: u64,
}

#[cfg(windows)]
impl CaptureShared {
    fn recycle_texture(&self, texture: ID3D11Texture2D) {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let bpp = match desc.Format {
            DXGI_FORMAT_B8G8R8A8_UNORM => 4,
            DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
            _ => return,
        };
        if desc.MipLevels != 1
            || desc.ArraySize != 1
            || desc.SampleDesc.Count != 1
            || desc.Usage != D3D11_USAGE_DEFAULT
        {
            return;
        }
        let bytes = u64::from(desc.Width) * u64::from(desc.Height) * bpp;
        let mut queue = self
            .recycled_textures
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // Check under the same lock used to drain the queue on entry to idle.
        if self.active_sessions.load(Ordering::Acquire) != 0
            && make_room(&mut queue, POOL_COUNT_LIMIT, bytes, |item| item.bytes)
        {
            queue.push_back(RecycledTexture {
                texture,
                desc,
                bytes,
            });
        }
    }
}

#[cfg(windows)]
struct CaptureContext {
    d3d11: D3d11Context,
    shared_with_compositor: bool,
    winrt_device: IDirect3DDevice,
    interop: IGraphicsCaptureItemInterop,
    validator: GpuGridValidator,
    /// Built with the first HDR capture. An error keeps the half floats.
    sdr: Option<windows::core::Result<sdr::SdrPass>>,
}

#[cfg(windows)]
impl CaptureContext {
    fn new(shared_gpu: Option<D3d11Context>) -> Option<Self> {
        let shared_with_compositor = shared_gpu.is_some();
        let d3d11 = match shared_gpu {
            Some(gpu) => gpu,
            None => D3d11Context::new().ok()?,
        };
        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(d3d11.dxgi_device()) }.ok()?;
        let winrt_device: IDirect3DDevice = inspectable.cast().ok()?;
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
        let validator = GpuGridValidator::new(d3d11.clone());
        Some(Self {
            d3d11,
            shared_with_compositor,
            winrt_device,
            interop,
            validator,
            sdr: None,
        })
    }

    fn copy_validated_snapshot(
        &mut self,
        shared: &CaptureShared,
        target: &CaptureTarget,
        inflight: &InFlightReadback,
        analysis: &FrameAnalysis,
        grid: &ResizeGridResult,
    ) -> Option<ValidatedGpuFrame> {
        let (width, height) = (inflight.valid_w, inflight.valid_h);
        let src_texture = &inflight.texture;
        if !self.shared_with_compositor || width == 0 || height == 0 {
            return None;
        }
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_texture.GetDesc(&mut source_desc) };
        let to_sdr = target
            .hdr_white_level
            .filter(|_| grid.fits_sdr)
            .and_then(|white| {
                let pass = self
                    .sdr
                    .get_or_insert_with(|| sdr::SdrPass::new(&self.d3d11));
                Some((pass.as_ref().ok()?, white))
            });
        let format = if to_sdr.is_some() {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            source_desc.Format
        };
        // Only 8-bit pictures are ever drawn.
        let bind_flags = if format == DXGI_FORMAT_B8G8R8A8_UNORM {
            D3D11_BIND_RENDER_TARGET.0 as u32
        } else {
            0
        };
        let recycled = {
            let mut queue = shared
                .recycled_textures
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            queue
                .iter()
                .position(|item| {
                    item.desc.Width == width
                        && item.desc.Height == height
                        && item.desc.Format == format
                        && item.desc.BindFlags == bind_flags
                })
                .and_then(|idx| queue.remove(idx))
        };
        let dst = if let Some(item) = recycled {
            item.texture
        } else {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind_flags,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut created = None;
            unsafe {
                self.d3d11
                    .device()
                    .CreateTexture2D(&desc, None, Some(&mut created))
                    .ok()?;
            }
            created?
        };

        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: width,
            bottom: height,
            back: 1,
        };
        if let Some((pass, white)) = to_sdr {
            pass.draw(&self.d3d11, src_texture, &dst, (width, height), white)
                .ok()?;
        } else {
            let _guard = self.d3d11.lock_context();
            unsafe {
                self.d3d11.immediate_context().CopySubresourceRegion(
                    &dst,
                    0,
                    0,
                    0,
                    0,
                    src_texture,
                    0,
                    Some(&src_box),
                );
            }
        }
        Some(ValidatedGpuFrame {
            generation: target.generation,
            window: target.window,
            monitor_id: target.monitor_id,
            frame_seq: inflight.frame_seq,
            frame_token: 0,
            texture: dst,
            owner: Arc::new(()),
            width,
            height,
            frame_qpc_100ns: inflight.frame_qpc,
            capture_scale: SnapshotScale {
                dpi_x: target.target_dpi,
                hdr_white_level: target.hdr_white_level,
            },
            dominant_bg_bgra: analysis.dominant_interior_bgra,
            interior_edge_density: analysis.interior_edge_density,
            dark_band_mask: (analysis.dark_cols, analysis.dark_rows),
            content_hash: analysis.content_hash,
            layout: grid.page.clone().map(Layout::new),
        })
    }
}

#[cfg(windows)]
struct InFlightReadback {
    ticket: PendingGridTicket,
    _frame: FrameGuard,
    texture: ID3D11Texture2D,
    valid_w: u32,
    valid_h: u32,
    frame_seq: u64,
    frame_qpc: i64,
    frame_ns: Option<u64>,
}

#[cfg(windows)]
struct WgcSession {
    item: GraphicsCaptureItem,
    source: HandleFingerprint,
    listening: Arc<AtomicBool>,
    submitted_100ns: Option<i64>,
    opened_qpc_100ns: Option<i64>,
    last_seen_frame_qpc_100ns: Option<i64>,
    last_invalidation_qpc_100ns: Option<i64>,
    startup_us: Option<u64>,
    sequencer: FrameSequencer,
    in_flight: Option<InFlightReadback>,
    /// Bounded 1-slot coalesced newest valid-dimension WGC frame preserved across
    /// asynchronous GPU readback completion so newer frames are never lost.
    pending_frame: Option<(u64, FrameGuard)>,
    paint: confirm::PaintState,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_arrived_token: Option<i64>,
    pool_size: SizeInt32,
    pool_format: DirectXPixelFormat,
}

#[cfg(windows)]
impl WgcSession {
    fn open(
        ctx: &CaptureContext,
        target: &CaptureTarget,
        submitted: Option<i64>,
        shared: &Arc<CaptureShared>,
    ) -> Option<Self> {
        if target.hwnd == 0 || target.target_width <= 0 || target.target_height <= 0 {
            return None;
        }
        let open_t0 = Instant::now();
        let pid = Win32Backend::current_pid(target.hwnd)?;
        let source = HandleFingerprint {
            hwnd: target.hwnd,
            pid,
        };
        let item: GraphicsCaptureItem =
            unsafe { ctx.interop.CreateForWindow(HWND(target.hwnd as *mut _)) }.ok()?;
        let item_size = item.Size().ok()?;
        if item_size.Width <= 0 || item_size.Height <= 0 {
            return None;
        }
        let pool_size = SizeInt32 {
            Width: item_size.Width.max(target.target_width),
            Height: item_size.Height.max(target.target_height),
        };
        let pool_format = target.pixel_format();
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &ctx.winrt_device,
            pool_format,
            2,
            pool_size,
        )
        .ok()?;

        let wake_shared = Arc::clone(shared);
        let listening = Arc::new(AtomicBool::new(true));
        let enabled = Arc::clone(&listening);
        let handler = TypedEventHandler::new(move |_sender, _args| {
            if !enabled.load(Ordering::Acquire) {
                return Ok(());
            }
            let _guard = wake_shared.commands();
            wake_shared.frame_signal.store(true, Ordering::Release);
            drop(_guard);
            wake_shared.wake.notify_one();
            Ok(())
        });
        let frame_arrived_token = pool.FrameArrived(&handler).ok();

        let close_pool = || {
            if let Some(tok) = frame_arrived_token {
                let _ = pool.RemoveFrameArrived(tok);
            }
            let _ = pool.Close();
        };
        let Ok(session) = pool.CreateCaptureSession(&item) else {
            close_pool();
            return None;
        };
        let started = session.SetIsBorderRequired(false).and_then(|()| {
            let _ = session.SetIsCursorCaptureEnabled(false);
            session.StartCapture()
        });
        if started.is_err() {
            let _ = session.Close();
            close_pool();
            return None;
        }
        let startup_us = open_t0.elapsed().as_micros() as u64;
        Some(Self {
            item,
            source,
            listening,
            submitted_100ns: if target.is_reversed_growth {
                submitted
            } else {
                None
            },
            opened_qpc_100ns: submitted.or_else(qpc_100ns),
            last_seen_frame_qpc_100ns: None,
            last_invalidation_qpc_100ns: None,
            startup_us: Some(startup_us),
            sequencer: FrameSequencer::default(),
            in_flight: None,
            pending_frame: None,
            paint: confirm::PaintState::following(shared.pages().tracker(target)),
            pool,
            session,
            frame_arrived_token,
            pool_size,
            pool_format,
        })
    }

    fn release_in_flight(&mut self, validator: &mut GpuGridValidator) {
        if let Some(old) = self.in_flight.take() {
            validator.discard_ticket(old.ticket);
        }
    }

    fn record_invalidation(
        &mut self,
        validator: &mut GpuGridValidator,
        invalidation_qpc_100ns: Option<i64>,
        mark_transient: bool,
    ) {
        self.release_in_flight(validator);
        self.pending_frame = None;
        self.paint.invalidate(mark_transient);
        if let Some(qpc) = invalidation_qpc_100ns {
            self.last_invalidation_qpc_100ns = Some(
                self.last_invalidation_qpc_100ns
                    .map_or(qpc, |prev| prev.max(qpc)),
            );
        }
    }

    fn retarget(
        mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        submitted: Option<i64>,
        shared: &CaptureShared,
    ) -> Option<Self> {
        self.release_in_flight(&mut ctx.validator);
        self.pending_frame = None;
        while self.pool.TryGetNextFrame().is_ok() {}
        if !Win32Backend::new().is_window_valid(self.source) {
            return None;
        }
        let size = self.item.Size().ok()?;
        if size.Width <= 0 || size.Height <= 0 {
            return None;
        }
        let needed_w = target.target_width.max(size.Width);
        let needed_h = target.target_height.max(size.Height);
        let next_format = target.pixel_format();
        if needed_w > self.pool_size.Width
            || needed_h > self.pool_size.Height
            || next_format != self.pool_format
            || i64::from(self.pool_size.Width) * i64::from(self.pool_size.Height)
                > i64::from(needed_w) * i64::from(needed_h) * 2
        {
            let next_size = SizeInt32 {
                Width: needed_w,
                Height: needed_h,
            };
            self.pool
                .Recreate(&ctx.winrt_device, next_format, 2, next_size)
                .ok()?;
            self.pool_size = next_size;
            self.pool_format = next_format;
        }
        self.submitted_100ns = if target.cache_only { None } else { submitted };
        self.opened_qpc_100ns = submitted.or_else(qpc_100ns);
        self.paint = confirm::PaintState::following(shared.pages().tracker(target));
        self.last_seen_frame_qpc_100ns = None;
        self.last_invalidation_qpc_100ns = None;
        self.startup_us = Some(0); // warm reuse!
        self.sequencer.reset();
        self.listening.store(true, Ordering::Release);
        Some(self)
    }

    /// Submits `self.pending_frame` onto the GPU validator without blocking.
    /// Keeps `self.pending_frame` intact if all 16 GPU readback slots are currently busy.
    /// Returns `Some(InFlightReadback)` when dispatched cleanly.
    fn dispatch_pending_frame(
        &mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        origin: Instant,
    ) -> Result<Option<InFlightReadback>, (u64, RejectReason)> {
        let Some((seq, frame)) = self.pending_frame.take() else {
            return Ok(None);
        };
        if self.sequencer.is_obsolete(seq) {
            return Ok(None);
        }
        let frame_qpc = frame.0.SystemRelativeTime().ok().map(|t| t.duration);
        let Some(sz) = frame
            .0
            .ContentSize()
            .ok()
            .filter(|sz| sz.Width > 0 && sz.Height > 0)
        else {
            self.sequencer.on_external_invalidation();
            self.record_invalidation(&mut ctx.validator, frame_qpc.or_else(qpc_100ns), false);
            return Err((seq, RejectReason::EmptyContentSize));
        };
        if frame_is_invalidating_size(
            sz.Width,
            sz.Height,
            target.old_width,
            target.old_height,
            target.target_width,
            target.target_height,
        ) {
            self.sequencer.on_external_invalidation();
            self.record_invalidation(&mut ctx.validator, frame_qpc.or_else(qpc_100ns), true);
            return Err((seq, RejectReason::DimensionsUnsettled));
        }

        let Ok(surface) = frame.0.Surface() else {
            return Ok(None);
        };
        let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else {
            return Ok(None);
        };
        let Ok(texture) = (unsafe { access.GetInterface::<ID3D11Texture2D>() }) else {
            return Ok(None);
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let valid_w = desc.Width.min(sz.Width as u32);
        let valid_h = desc.Height.min(sz.Height as u32);
        if valid_w == 0
            || valid_h == 0
            || (valid_w as i32) < target.target_width - SETTLE_TOLERANCE_PX
            || (valid_h as i32) < target.target_height - SETTLE_TOLERANCE_PX
        {
            self.sequencer.on_external_invalidation();
            self.record_invalidation(&mut ctx.validator, frame_qpc.or_else(qpc_100ns), true);
            return Err((seq, RejectReason::DimensionsUnsettled));
        }

        let (width, height) = (target.old_width, target.old_height);
        let old_w = width.max(0) as u32;
        let old_h = height.max(0) as u32;
        // Idle captures of Chromium windows remember their page for the next resize.
        let page_dpi =
            (target.engine_hint == ClientEngineHint::ChromiumElectron).then_some(target.target_dpi);
        if let Some(ticket) = ctx.validator.dispatch_frame(
            &texture,
            (old_w, old_h),
            (valid_w, valid_h),
            target.hdr_white_level.map_or(1000, NonZeroU32::get),
            page_dpi,
        ) {
            self.sequencer.mark_submitted(seq);
            let qpc = frame_qpc.or_else(qpc_100ns).unwrap_or(0);
            let frame_ns = frame_qpc.and_then(|t| frame_qpc_to_origin_ns(origin, t));
            Ok(Some(InFlightReadback {
                ticket,
                _frame: frame,
                texture,
                valid_w,
                valid_h,
                frame_seq: seq,
                frame_qpc: qpc,
                frame_ns,
            }))
        } else {
            // All 16 readback slots are busy with other concurrent windows; keep the
            // frame safely in our 1-slot coalesced buffer for the next poll.
            self.pending_frame = Some((seq, frame));
            self.sequencer.restore_pending_after_slot_busy(seq);
            Ok(None)
        }
    }

    /// Starts GPU validation of `self.pending_frame` in the background (used right
    /// before returning a provisional/rejected result from an earlier readback so a
    /// newer same-size frame is never dropped and overlaps with UI processing).
    fn kick_pending_async(
        &mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        origin: Instant,
    ) {
        if self.in_flight.is_none()
            && self.pending_frame.is_some()
            && let Ok(Some(inflight)) = self.dispatch_pending_frame(ctx, target, origin)
        {
            self.in_flight = Some(inflight);
        }
    }
}

#[cfg(windows)]
impl Drop for WgcSession {
    fn drop(&mut self) {
        self.in_flight = None;
        self.pending_frame = None;
        let _ = self.session.Close();
        if let Some(tok) = self.frame_arrived_token.take() {
            let _ = self.pool.RemoveFrameArrived(tok);
        }
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests;

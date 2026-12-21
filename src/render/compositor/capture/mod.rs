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
use std::time::Instant;

#[cfg(windows)]
use windows::Graphics::DirectX::DirectXPixelFormat;

use crate::layout::WindowId;
use crate::render::compositor::diagnostics::RejectReason;
use crate::render::compositor::state::HandoffReason;
use crate::render::compositor::texture_pool::SnapshotScale;
use crate::render::compositor::validation::{
    AppRepaintProfiler, ClientEngineHint, SafeEdgeBands, TransitionCategory,
};

const PROBE_ACTIVE_WAIT_MS: u64 = 3;
const POST_HANDOFF_WATCH_MS: u64 = 350;
pub use crate::render::win_capture::SETTLE_TOLERANCE_PX;

/// Preview eligibility for a tile whose neighbors share the stage.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PairCapture {
    None,
    Cold,
    Transfer {
        source_span: (i32, i32),
    },
    Cached {
        edge_density_bits: u32,
        dark_cols: u16,
        dark_rows: u16,
    },
}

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
    pub pair: PairCapture,
    pub category: TransitionCategory,
    pub engine_hint: ClientEngineHint,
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

    // Scope the horizontal margin preview to a local split expanding
    // across a row. Only the SuspectFlat path consults this predicate.
    fn local_horizontal_growth(&self) -> bool {
        self.pair == PairCapture::None
            && self.category == TransitionCategory::SplitToFull
            && !self.is_reversed_growth
            && !self.was_uncloaked_resize
            && self.source_dpi != 0
            && self.source_dpi == self.target_dpi
            && self.old_width < self.target_width
            && self.old_height == self.target_height
    }

    fn validation_span(&self) -> (i32, i32) {
        match self.pair {
            PairCapture::Transfer { source_span } => source_span,
            _ => (self.old_width, self.old_height),
        }
    }

    // A resting snapshot needs its own validation. The resize probe keeps
    // comparing a dark margin to the old seam even after the page has settled.
    fn resting_after_reshape(self, now_ns: u64) -> Option<Self> {
        if self.cache_only
            || self.source_dpi != self.target_dpi
            || self.pair != PairCapture::None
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
            ..self
        })
    }

    fn is_shrink(&self) -> bool {
        self.target_width <= self.old_width && self.target_height <= self.old_height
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
}

#[cfg(windows)]
impl ValidatedGpuFrame {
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

/// Monotonic sequence tracker guaranteeing bounded 1-slot frame coalescing without
/// losing newer frames or allowing stale readbacks to authorize handoff.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct FrameSequencer {
    newest_received_seq: u64,
    newest_submitted_seq: u64,
    newest_completed_seq: u64,
    newest_invalidating_seq: u64,
    pending_valid_seq: Option<u64>,
}

impl FrameSequencer {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn newest_received_seq(&self) -> u64 {
        self.newest_received_seq
    }

    #[cfg(test)]
    pub(crate) fn newest_submitted_seq(&self) -> u64 {
        self.newest_submitted_seq
    }

    #[cfg(test)]
    pub(crate) fn newest_completed_seq(&self) -> u64 {
        self.newest_completed_seq
    }

    #[cfg(test)]
    pub(crate) fn newest_invalidating_seq(&self) -> u64 {
        self.newest_invalidating_seq
    }

    pub(crate) fn has_pending_frame(&self) -> bool {
        self.pending_valid_seq.is_some()
    }

    pub(crate) fn on_frame_received(&mut self, invalidating: bool) -> u64 {
        self.newest_received_seq = self.newest_received_seq.saturating_add(1);
        let seq = self.newest_received_seq;
        if invalidating {
            self.newest_invalidating_seq = seq;
            self.pending_valid_seq = None;
        } else {
            self.pending_valid_seq = Some(seq);
        }
        seq
    }

    pub(crate) fn on_external_invalidation(&mut self) -> u64 {
        self.on_frame_received(true)
    }

    pub(crate) fn is_obsolete(&self, seq: u64) -> bool {
        seq <= self.newest_invalidating_seq || seq < self.newest_completed_seq
    }

    pub(crate) fn mark_submitted(&mut self, seq: u64) {
        if self.pending_valid_seq == Some(seq) {
            self.pending_valid_seq = None;
        }
        self.newest_submitted_seq = self.newest_submitted_seq.max(seq);
    }

    pub(crate) fn restore_pending_after_slot_busy(&mut self, seq: u64) {
        if seq > self.newest_invalidating_seq && self.pending_valid_seq.is_none_or(|p| seq > p) {
            self.pending_valid_seq = Some(seq);
        }
    }

    pub(crate) fn on_validation_completed(&mut self, seq: u64) -> CompletionDisposition {
        if self.is_obsolete(seq) {
            return CompletionDisposition::Obsolete;
        }
        self.newest_completed_seq = self.newest_completed_seq.max(seq);
        if self.pending_valid_seq.is_some_and(|p| p > seq) {
            CompletionDisposition::ProvisionalOnly
        } else {
            CompletionDisposition::Current
        }
    }

    /// Returns `true` only when `seq` is still the latest frame received, no newer
    /// invalidation occurred, and neither an in-flight readback nor a newer queued
    /// frame is waiting to be validated.
    pub(crate) fn is_quiescent_with_latest(&self, seq: u64, has_in_flight: bool) -> bool {
        !has_in_flight
            && self.pending_valid_seq.is_none()
            && seq > self.newest_invalidating_seq
            && seq == self.newest_received_seq
    }
}

/// Returns `true` when `target` is high-risk enough to stay continuously monitored by
/// WGC after provisional `FrameReady` until native handoff commits (plus brief passive
/// post-handoff learning), while keeping fast native Rust adjustments zero-overhead.
pub(crate) fn should_monitor_until_handoff(target: &CaptureTarget, is_multi_stage: bool) -> bool {
    if target.cache_only || !target.adaptive_protection {
        return false;
    }
    let dpi_changed =
        target.source_dpi != 0 && target.target_dpi != 0 && target.source_dpi != target.target_dpi;
    target.engine_hint == ClientEngineHint::ChromiumElectron
        || is_multi_stage
        || target.is_reversed_growth
        || dpi_changed
        || matches!(
            target.category,
            TransitionCategory::LayoutReshape
                | TransitionCategory::WorkspaceRestore
                | TransitionCategory::MonitorDpiTransfer
                | TransitionCategory::RapidReversal
        )
}

// Only checked on the latest, drained frame. The normal static-page
// timeout remains in effect for any margin without continuous coverage.
#[cfg(any(windows, test))]
fn margin_settled(since: Option<i64>, now: i64) -> bool {
    since.is_some_and(|start| start > 0 && now.saturating_sub(start) >= 90 * 10_000)
}

#[cfg(any(windows, test))]
fn cold_pair_needs_preview(
    pair: PairCapture,
    emitted_preview: bool,
    painted_margin_since: Option<i64>,
) -> bool {
    pair == PairCapture::Cold && !emitted_preview && painted_margin_since.is_some()
}

/// Unified confirmation requirements ensuring rapid reversals can NEVER bypass mixed-DPI
/// stability checks and multi-stage clients never drop to 32 ms after an unstable frame.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) struct ConfirmationRequirements {
    pub needs_reversal_guard: bool,
    pub needs_stability_peak: bool,
    pub min_elapsed_100ns: i64,
    pub dwell_100ns: i64,
    pub max_hold_100ns: i64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_confirmation_requirements(
    prof: &AppRepaintProfiler,
    pid: u32,
    adaptive_protection: bool,
    is_reversed_growth: bool,
    dpi_changed: bool,
    large_change: bool,
    large_shrink: bool,
    was_uncloaked_resize: bool,
    saw_transient: bool,
    saw_blank_pane: bool,
    content_changed: bool,
    saw_reflow_delta: bool,
) -> ConfirmationRequirements {
    let is_multi_stage = prof.is_multi_stage_app(pid);
    let rev_guard = if is_reversed_growth {
        prof.reversal_guard_100ns(pid, adaptive_protection, saw_transient, content_changed)
    } else {
        0
    };
    let rev_dwell = if is_reversed_growth {
        let ms: i64 = if is_multi_stage || saw_blank_pane {
            65
        } else if saw_transient {
            40
        } else {
            55
        };
        ms * 10_000
    } else {
        0
    };

    // A size-correct Chromium frame can be a crop of the old swap chain.
    // Reuse the app's repaint guard until we observe the layout change.
    let waiting_for_reflow = adaptive_protection
        && large_shrink
        && !saw_reflow_delta
        && prof.stats(pid).engine_hint == ClientEngineHint::ChromiumElectron;
    let needs_stability_peak = adaptive_protection
        && (waiting_for_reflow
            || dpi_changed
            || ((large_change || was_uncloaked_resize) && (saw_blank_pane || is_multi_stage)));
    let (stab_dwell, stab_min_elapsed) = if needs_stability_peak {
        prof.stability_window_100ns(
            pid,
            saw_blank_pane,
            large_change,
            was_uncloaked_resize,
            dpi_changed,
            saw_reflow_delta,
        )
    } else {
        (0, 0)
    };

    let shrink_guard = if waiting_for_reflow {
        prof.reversal_guard_100ns(pid, true, false, content_changed)
    } else {
        0
    };
    let min_elapsed_100ns = rev_guard.max(stab_min_elapsed).max(shrink_guard);
    let dwell_100ns = rev_dwell.max(stab_dwell);
    let max_hold_ms: i64 = if dpi_changed || (is_reversed_growth && is_multi_stage) {
        460
    } else if large_change && is_multi_stage {
        210
    } else {
        180
    };
    ConfirmationRequirements {
        needs_reversal_guard: is_reversed_growth,
        needs_stability_peak,
        min_elapsed_100ns,
        dwell_100ns,
        max_hold_100ns: max_hold_ms * 10_000,
    }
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
    replace_all: bool,
    #[cfg(windows)]
    submitted_100ns: Option<i64>,
    #[cfg(windows)]
    invalidate: bool,
    #[cfg(windows)]
    evict_windows: Vec<WindowId>,
    config: CapturePoolConfig,
}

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
    recycled_textures: Mutex<std::collections::VecDeque<worker::RecycledTexture>>,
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
        let shared = Arc::new(CaptureShared {
            state: Mutex::new(WorkerCommandState {
                config,
                ..Default::default()
            }),
            wake: Condvar::new(),
            frame_signal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            active_sessions: AtomicUsize::new(0),
            profiler: Mutex::new(AppRepaintProfiler::default()),
            recycled_textures: Mutex::default(),
            validated_frames: Mutex::new(Vec::with_capacity(8)),
        });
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
        let shared = Arc::new(CaptureShared {
            state: Mutex::new(WorkerCommandState {
                config,
                ..Default::default()
            }),
            wake: Condvar::new(),
            frame_signal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            active_sessions: AtomicUsize::new(0),
            profiler: Mutex::new(AppRepaintProfiler::default()),
        });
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
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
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
        let mut prof = self
            .shared
            .profiler
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        prof.set_client_engine_hint(pid, hint);
    }

    /// Queries transition-category-aware post-slide wait ceiling for `(pid, category)`.
    pub fn category_adaptive_extra_ns(
        &self,
        pid: u32,
        category: TransitionCategory,
        base_extra_ns: u64,
    ) -> u64 {
        let prof = self
            .shared
            .profiler
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        prof.category_adaptive_extra_ns(pid, category, base_extra_ns)
    }

    /// Notifies the capture worker that native handoff has committed for `(generation, window, monitor_id)`
    /// without bumping `batch_seq` (so sibling windows still validating in the same generation
    /// are never interrupted). Transitions monitored high-risk targets into brief passive
    /// post-handoff learning and parks others cleanly.
    pub fn notify_handoff_committed(&self, generation: u64, window: WindowId, monitor_id: u32) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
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
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        #[cfg(windows)]
        {
            guard.submitted_100ns = crate::render::win_capture::qpc_100ns();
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

    /// Queues background snapshots when no transition targets are pending.
    /// The warm pool can retain their capture sessions for reuse.
    pub fn warm_cache(&self, targets: Vec<CaptureTarget>) {
        if targets.is_empty() {
            return;
        }
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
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
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        // The final pacer tick can arrive after idle warming has started.
        // Finish each transition once, even if the worker already drained
        // its targets and consumed the first finish notification.
        if !std::mem::take(&mut guard.transition_active) {
            return;
        }
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        guard.targets.clear();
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
            let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            for &w in windows {
                if !guard.evict_windows.contains(&w) {
                    guard.evict_windows.push(w);
                }
            }
            guard.batch_seq = guard.batch_seq.wrapping_add(1);
            drop(guard);
            self.shared.wake.notify_one();
        }
        #[cfg(not(windows))]
        let _ = windows;
    }

    fn submit(&self, targets: Vec<CaptureTarget>, invalidate: bool) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        #[cfg(windows)]
        {
            guard.submitted_100ns = if targets.is_empty() {
                None
            } else {
                crate::render::win_capture::qpc_100ns()
            };
            guard.invalidate |= invalidate;
        }
        #[cfg(not(windows))]
        let _ = invalidate;
        guard.transition_active = !targets.is_empty();
        guard.replace_all = true;
        guard.replace_monitors.clear();
        guard.targets = targets;
        guard.warm_targets.clear();
        guard.finish_active = false;
        drop(guard);
        self.shared.wake.notify_one();
    }
}

impl Drop for HybridCaptureManager {
    fn drop(&mut self) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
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

#[cfg(windows)]
mod worker;

#[cfg(test)]
mod tests;

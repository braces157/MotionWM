//! Adaptive Windows Graphics Capture (WGC) session manager and asynchronous GPU
//! frame validator running off the UI thread.
//!
//! Shares the compositor's single `D3d11Context`, uses [`GpuGridValidator`]
//! (`cs_5_0` compute shader + non-blocking `D3D11_MAP_FLAG_DO_NOT_WAIT` readback),
//! pools reusable `ID3D11Texture2D` snapshot buffers, and adapts reversal/flat-pane
//! confirmation windows per process via [`AppRepaintProfiler`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use crate::layout::WindowId;
use crate::render::compositor::diagnostics::RejectReason;
use crate::render::compositor::state::HandoffReason;
use crate::render::compositor::validation::AppRepaintProfiler;

const PROBE_ACTIVE_WAIT_MS: u64 = 3;
pub const SETTLE_TOLERANCE_PX: i32 = 2;

/// Capture/validation request submitted for one window during a transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct CaptureTarget {
    pub generation: u64,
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
    pub adaptive_protection: bool,
    pub was_uncloaked_resize: bool,
    pub source_dpi: u32,
    pub target_dpi: u32,
    pub monitor_id: u32,
    pub cache_only: bool,
}

/// Validated GPU-resident window frame produced on the shared D3D11 device.
#[cfg(windows)]
pub struct ValidatedGpuFrame {
    pub generation: u64,
    pub window: WindowId,
    pub monitor_id: u32,
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub frame_qpc_100ns: i64,
    pub dominant_bg_bgra: Option<[u8; 4]>,
    pub interior_edge_density: f32,
    pub content_hash: u64,
}

#[cfg(windows)]
unsafe impl Send for ValidatedGpuFrame {}

/// Event emitted back to the compositor UI thread when a window validates or rejects.
#[derive(Copy, Clone, Debug)]
pub enum CaptureEvent {
    FrameRejected {
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        reason: RejectReason,
    },
    FrameReady {
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        dominant_bg_bgra: Option<[u8; 4]>,
        interior_edge_density: f32,
        content_hash: u64,
        frame_ns: Option<u64>,
        capture_startup_us: Option<u64>,
        saw_transient: bool,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        reason: HandoffReason,
    },
    CacheSnapshotReady {
        window: WindowId,
        hwnd: isize,
        pid: u32,
        monitor_id: u32,
        dpi_x: u32,
        width: u32,
        height: u32,
        dominant_bg_bgra: Option<[u8; 4]>,
        interior_edge_density: f32,
        content_hash: u64,
    },
}

/// Returns `true` if a WGC frame's content dimensions represent an unsettled/invalidating
/// intermediate frame for a transition from `(old_w, old_h)` to `(target_w, target_h)`.
pub(crate) fn frame_is_invalidating_size(
    width: i32,
    height: i32,
    old_w: i32,
    old_h: i32,
    target_w: i32,
    target_h: i32,
) -> bool {
    if width <= 0 || height <= 0 {
        return true;
    }
    let grew = target_w > old_w || target_h > old_h;
    if grew {
        width < target_w - SETTLE_TOLERANCE_PX || height < target_h - SETTLE_TOLERANCE_PX
    } else {
        width.abs_diff(target_w) > SETTLE_TOLERANCE_PX as u32
            || height.abs_diff(target_h) > SETTLE_TOLERANCE_PX as u32
    }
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
            max_warm_sessions: 6,
            warm_retention_ms: 8_000,
        }
    }
}

#[derive(Default)]
struct WorkerCommandState {
    batch_seq: u64,
    targets: Vec<CaptureTarget>,
    warm_targets: Vec<CaptureTarget>,
    finish_active: bool,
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
            validated_frames: Mutex::new(Vec::with_capacity(8)),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("motionwm-hybrid-capture".to_owned())
            .spawn(move || {
                win_worker::run_capture_worker(worker_shared, origin, shared_gpu, &mut on_event);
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

    /// Queries adaptive post-slide wait ceiling for `pid` based on observed repaint history.
    pub fn adaptive_post_slide_extra_ns(
        &self,
        pid: u32,
        base_extra_ns: u64,
        is_reversed: bool,
    ) -> u64 {
        let prof = self
            .shared
            .profiler
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        prof.adaptive_post_slide_extra_ns(pid, base_extra_ns, is_reversed)
    }

    /// Takes the most recently validated GPU frame matching `(window, generation, monitor_id)`.
    #[cfg(windows)]
    pub fn take_validated_frame(
        &self,
        window: WindowId,
        generation: u64,
        monitor_id: u32,
    ) -> Option<ValidatedGpuFrame> {
        let mut frames = self
            .shared
            .validated_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let idx = frames.iter().position(|f| {
            f.window == window && f.generation == generation && f.monitor_id == monitor_id
        })?;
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

    /// Queues low-priority background resting-window snapshots (`cache_only = true`)
    /// that run ONLY when no transition validation is active and immediately release
    /// their WGC sessions upon capture so idle session count stays zero.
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
                win_worker::qpc_100ns()
            };
            guard.invalidate |= invalidate;
        }
        #[cfg(not(windows))]
        let _ = invalidate;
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
mod win_worker {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
    };
    use windows::core::Interface;

    use super::{
        CaptureEvent, CapturePoolConfig, CaptureShared, CaptureTarget, PROBE_ACTIVE_WAIT_MS,
        SETTLE_TOLERANCE_PX, ValidatedGpuFrame, frame_is_invalidating_size,
        is_inflight_stale_after_invalidation,
    };
    use crate::layout::WindowId;
    use crate::model::HandleFingerprint;
    use crate::render::compositor::diagnostics::RejectReason;
    use crate::render::compositor::state::HandoffReason;
    use crate::render::compositor::validation::{
        FrameAnalysis, FrameVerdict, GpuGridValidator, PendingGridTicket, ResizeGridResult,
        StructuralPeak, analyze_resize_grid, evaluate_frame_analysis,
    };
    use crate::render::d3d11::D3d11Context;
    use crate::win32::{PlatformBackend, Win32Backend};

    pub(super) fn qpc_100ns() -> Option<i64> {
        let (mut ticks, mut freq) = (0i64, 0i64);
        unsafe {
            QueryPerformanceFrequency(&mut freq).ok()?;
            QueryPerformanceCounter(&mut ticks).ok()?;
        }
        if freq <= 0 {
            return None;
        }
        i64::try_from(i128::from(ticks) * 10_000_000 / i128::from(freq)).ok()
    }

    fn frame_qpc_to_origin_ns(origin: Instant, frame_qpc_100ns: i64) -> Option<u64> {
        let now_qpc = qpc_100ns()?;
        let now_ns = origin.elapsed().as_nanos() as u64;
        let age_100ns = now_qpc.saturating_sub(frame_qpc_100ns).max(0) as u64;
        Some(now_ns.saturating_sub(age_100ns.saturating_mul(100)))
    }

    fn bounds_settled(actual_w: i32, actual_h: i32, target_w: i32, target_h: i32) -> bool {
        actual_w.abs_diff(target_w) <= SETTLE_TOLERANCE_PX as u32
            && actual_h.abs_diff(target_h) <= SETTLE_TOLERANCE_PX as u32
    }

    fn is_current_batch(shared: &CaptureShared, batch_seq: u64) -> bool {
        shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .batch_seq
            == batch_seq
    }

    struct RoInitGuard(bool);
    impl RoInitGuard {
        fn init() -> Self {
            match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => Self(true),
                Err(err) if err.code() == RPC_E_CHANGED_MODE => Self(false),
                Err(_) => Self(false),
            }
        }
    }
    impl Drop for RoInitGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize() };
            }
        }
    }

    struct CaptureContext {
        d3d11: D3d11Context,
        shared_with_compositor: bool,
        winrt_device: IDirect3DDevice,
        interop: IGraphicsCaptureItemInterop,
        validator: GpuGridValidator,
        /// Small recycle pool of GPU-default snapshot textures to avoid per-frame allocations.
        tex_pool: Vec<(u32, u32, ID3D11Texture2D)>,
    }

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
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .ok()?;
            let validator = GpuGridValidator::new(d3d11.clone());
            Some(Self {
                d3d11,
                shared_with_compositor,
                winrt_device,
                interop,
                validator,
                tex_pool: Vec::with_capacity(8),
            })
        }

        #[allow(clippy::too_many_arguments)]
        fn copy_validated_snapshot(
            &mut self,
            generation: u64,
            window: WindowId,
            monitor_id: u32,
            src_texture: &ID3D11Texture2D,
            width: u32,
            height: u32,
            frame_qpc_100ns: i64,
            dominant_bg_bgra: Option<[u8; 4]>,
            interior_edge_density: f32,
            content_hash: u64,
        ) -> Option<ValidatedGpuFrame> {
            if !self.shared_with_compositor || width == 0 || height == 0 {
                return None;
            }
            let dst = if let Some(idx) = self
                .tex_pool
                .iter()
                .position(|(w, h, _)| *w == width && *h == height)
            {
                self.tex_pool.swap_remove(idx).2
            } else {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: 0,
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
            {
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
                generation,
                window,
                monitor_id,
                texture: dst,
                width,
                height,
                frame_qpc_100ns,
                dominant_bg_bgra,
                interior_edge_density,
                content_hash,
            })
        }
    }

    struct FrameGuard(Direct3D11CaptureFrame);
    impl Drop for FrameGuard {
        fn drop(&mut self) {
            let _ = self.0.Close();
        }
    }

    struct InFlightReadback {
        ticket: PendingGridTicket,
        _frame: FrameGuard,
        texture: ID3D11Texture2D,
        valid_w: u32,
        valid_h: u32,
        frame_qpc: i64,
        frame_ns: Option<u64>,
    }

    struct PendingReversal {
        first_qpc_100ns: i64,
        after_transient: bool,
        content_changed: bool,
        dominant_bg: Option<[u8; 4]>,
        interior_edge_density: f32,
        content_hash: u64,
        frame_ns: Option<u64>,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        captured: Option<ValidatedGpuFrame>,
    }

    struct PendingQuiescence {
        first_qpc_100ns: i64,
        content_hash: u64,
        exposed_hash: u64,
        dominant_bg: Option<[u8; 4]>,
        interior_edge_density: f32,
        frame_ns: Option<u64>,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        captured: Option<ValidatedGpuFrame>,
    }

    struct PendingStability {
        started_qpc_100ns: i64,
        first_stable_qpc_100ns: i64,
        last_analysis: FrameAnalysis,
        peak: StructuralPeak,
        saw_reflow_delta: bool,
        frame_ns: Option<u64>,
        readback_slot: Option<(usize, u64)>,
        captured: Option<ValidatedGpuFrame>,
    }

    enum PollResult {
        Pending,
        Rejected(RejectReason),
        Ready {
            dominant_bg_bgra: Option<[u8; 4]>,
            interior_edge_density: f32,
            content_hash: u64,
            frame_ns: Option<u64>,
            capture_startup_us: Option<u64>,
            saw_transient: bool,
            saw_blank_pane: bool,
            exposed_cells: Option<usize>,
            readback_slot: Option<(usize, u64)>,
            reason: HandoffReason,
            captured: Option<ValidatedGpuFrame>,
        },
    }

    struct WgcSession {
        item: GraphicsCaptureItem,
        source: HandleFingerprint,
        listening: Arc<AtomicBool>,
        submitted_100ns: Option<i64>,
        opened_qpc_100ns: Option<i64>,
        last_frame_qpc_100ns: Option<i64>,
        last_invalidation_qpc_100ns: Option<i64>,
        startup_us: Option<u64>,
        saw_transient_resize: bool,
        saw_blank_pane: bool,
        in_flight: Option<InFlightReadback>,
        deferred_frame: Option<FrameGuard>,
        pending_reversal: Option<PendingReversal>,
        pending_quiescence: Option<PendingQuiescence>,
        pending_stability: Option<PendingStability>,
        pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        frame_arrived_token: Option<i64>,
        pool_size: SizeInt32,
    }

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
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &ctx.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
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
                let _guard = wake_shared.state.lock().unwrap_or_else(|p| p.into_inner());
                wake_shared.frame_signal.store(true, Ordering::Release);
                drop(_guard);
                wake_shared.wake.notify_one();
                Ok(())
            });
            let frame_arrived_token = pool.FrameArrived(&handler).ok();

            let session = match pool.CreateCaptureSession(&item) {
                Ok(s) => s,
                Err(_) => {
                    if let Some(tok) = frame_arrived_token {
                        let _ = pool.RemoveFrameArrived(tok);
                    }
                    let _ = pool.Close();
                    return None;
                }
            };
            if session.SetIsBorderRequired(false).is_err() {
                let _ = session.Close();
                if let Some(tok) = frame_arrived_token {
                    let _ = pool.RemoveFrameArrived(tok);
                }
                let _ = pool.Close();
                return None;
            }
            let _ = session.SetIsCursorCaptureEnabled(false);
            if session.StartCapture().is_err() {
                let _ = session.Close();
                if let Some(tok) = frame_arrived_token {
                    let _ = pool.RemoveFrameArrived(tok);
                }
                let _ = pool.Close();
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
                last_frame_qpc_100ns: None,
                last_invalidation_qpc_100ns: None,
                startup_us: Some(startup_us),
                saw_transient_resize: false,
                saw_blank_pane: false,
                in_flight: None,
                deferred_frame: None,
                pending_reversal: None,
                pending_quiescence: None,
                pending_stability: None,
                pool,
                session,
                frame_arrived_token,
                pool_size,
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
            self.deferred_frame = None;
            if mark_transient {
                self.saw_transient_resize = true;
            }
            self.pending_reversal = None;
            self.pending_quiescence = None;
            self.pending_stability = None;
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
            submitted: i64,
        ) -> Option<Self> {
            self.release_in_flight(&mut ctx.validator);
            self.deferred_frame = None;
            if !Win32Backend::new().is_window_valid(self.source) {
                return None;
            }
            let size = self.item.Size().ok()?;
            if size.Width <= 0 || size.Height <= 0 {
                return None;
            }
            let w = target.target_width.max(size.Width);
            let h = target.target_height.max(size.Height);
            if w > self.pool_size.Width || h > self.pool_size.Height {
                self.pool_size = SizeInt32 {
                    Width: w,
                    Height: h,
                };
                self.pool
                    .Recreate(
                        &ctx.winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        self.pool_size,
                    )
                    .ok()?;
            }
            self.submitted_100ns = Some(submitted);
            self.opened_qpc_100ns = Some(submitted);
            self.last_frame_qpc_100ns = None;
            self.last_invalidation_qpc_100ns = None;
            self.startup_us = Some(0); // warm reuse!
            self.saw_transient_resize = false;
            self.saw_blank_pane = false;
            self.pending_reversal = None;
            self.pending_quiescence = None;
            self.pending_stability = None;
            self.listening.store(true, Ordering::Release);
            Some(self)
        }

        fn poll(
            &mut self,
            ctx: &mut CaptureContext,
            _backend: &Win32Backend,
            target: &CaptureTarget,
            origin: Instant,
            shared: &CaptureShared,
            grid_buf: &mut ResizeGridResult,
        ) -> PollResult {
            // 1. Drain any newly arrived WGC frames first so we notice transient narrow,
            //    empty, or unsettled frames immediately and discard any older in-flight GPU
            //    readback before it can ever be processed or promote stale readiness.
            let mut newest: Option<FrameGuard> = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                let f_qpc = frame.SystemRelativeTime().ok().map(|t| t.duration);
                let is_post_submit = target.cache_only
                    || self
                        .submitted_100ns
                        .is_none_or(|sub| f_qpc.is_some_and(|t| t > sub));
                if is_post_submit {
                    let invalidating = match frame.ContentSize() {
                        Ok(sz) => frame_is_invalidating_size(
                            sz.Width,
                            sz.Height,
                            target.old_width,
                            target.old_height,
                            target.target_width,
                            target.target_height,
                        ),
                        Err(_) => true,
                    };
                    if invalidating {
                        self.record_invalidation(
                            &mut ctx.validator,
                            f_qpc.or_else(qpc_100ns),
                            true,
                        );
                    }
                }
                newest = Some(FrameGuard(frame));
            }
            if newest.is_some() {
                self.deferred_frame = None;
            }

            let dpi_changed = !target.cache_only
                && target.source_dpi != 0
                && target.target_dpi != 0
                && target.source_dpi != target.target_dpi;
            if dpi_changed {
                let cur_dpi = unsafe { GetDpiForWindow(HWND(target.hwnd as *mut _)) };
                if cur_dpi != 0 && cur_dpi != target.target_dpi {
                    self.record_invalidation(&mut ctx.validator, qpc_100ns(), true);
                    return PollResult::Rejected(RejectReason::DimensionsUnsettled);
                }
            }

            // 2. If we still have a non-invalidated in-flight GPU readback, check if ready.
            if let Some(inflight) = self.in_flight.take() {
                if is_inflight_stale_after_invalidation(
                    inflight.frame_qpc,
                    self.last_invalidation_qpc_100ns,
                ) {
                    ctx.validator.discard_ticket(inflight.ticket);
                } else {
                    match ctx
                        .validator
                        .try_read_resize_grid(inflight.ticket, true, grid_buf)
                    {
                        Ok(true) => {
                            let res = self
                                .process_completed_grid(ctx, target, shared, grid_buf, &inflight);
                            if !matches!(res, PollResult::Pending) {
                                return res;
                            }
                        }
                        Ok(false) => {
                            // GPU still working — keep waiting without blocking.
                            self.in_flight = Some(inflight);
                            if newest.is_none() && self.deferred_frame.is_none() {
                                return PollResult::Pending;
                            }
                        }
                        Err(()) => {}
                    }
                }
            }

            // 3. Submit newest WGC frame (or previously slot-deferred frame) to GPU validator.
            if let Some(frame) = newest.or_else(|| self.deferred_frame.take()) {
                let frame_qpc = frame.0.SystemRelativeTime().ok().map(|t| t.duration);
                if !target.cache_only
                    && let Some(sub) = self.submitted_100ns
                    && frame_qpc.is_none_or(|t| t <= sub)
                {
                    return PollResult::Rejected(RejectReason::StaleTimestamp);
                }
                if frame_qpc.is_some() && frame_qpc == self.last_frame_qpc_100ns {
                    return PollResult::Pending;
                }
                let prev_frame_qpc = self.last_frame_qpc_100ns;
                self.last_frame_qpc_100ns = frame_qpc;

                let Ok(sz) = frame.0.ContentSize() else {
                    self.record_invalidation(
                        &mut ctx.validator,
                        frame_qpc.or_else(qpc_100ns),
                        false,
                    );
                    return PollResult::Rejected(RejectReason::EmptyContentSize);
                };
                if sz.Width <= 0 || sz.Height <= 0 {
                    self.record_invalidation(
                        &mut ctx.validator,
                        frame_qpc.or_else(qpc_100ns),
                        false,
                    );
                    return PollResult::Rejected(RejectReason::EmptyContentSize);
                }
                if sz.Width > self.pool_size.Width || sz.Height > self.pool_size.Height {
                    let next = SizeInt32 {
                        Width: sz.Width.max(self.pool_size.Width),
                        Height: sz.Height.max(self.pool_size.Height),
                    };
                    if self
                        .pool
                        .Recreate(
                            &ctx.winrt_device,
                            DirectXPixelFormat::B8G8R8A8UIntNormalized,
                            2,
                            next,
                        )
                        .is_ok()
                    {
                        self.pool_size = next;
                    }
                }

                if frame_is_invalidating_size(
                    sz.Width,
                    sz.Height,
                    target.old_width,
                    target.old_height,
                    target.target_width,
                    target.target_height,
                ) {
                    self.record_invalidation(
                        &mut ctx.validator,
                        frame_qpc.or_else(qpc_100ns),
                        true,
                    );
                    return PollResult::Rejected(RejectReason::DimensionsUnsettled);
                }

                let Ok(surface) = frame.0.Surface() else {
                    return PollResult::Pending;
                };
                let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else {
                    return PollResult::Pending;
                };
                let Ok(texture) = (unsafe { access.GetInterface::<ID3D11Texture2D>() }) else {
                    return PollResult::Pending;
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
                    self.record_invalidation(
                        &mut ctx.validator,
                        frame_qpc.or_else(qpc_100ns),
                        true,
                    );
                    return PollResult::Rejected(RejectReason::DimensionsUnsettled);
                }

                // Release any older still-busy in-flight readback for this session before
                // reserving a slot for the newer frame so each session owns at most one slot.
                self.release_in_flight(&mut ctx.validator);
                let old_w = target.old_width.max(0) as u32;
                let old_h = target.old_height.max(0) as u32;
                if let Some(ticket) = ctx
                    .validator
                    .dispatch_for_resize(&texture, old_w, old_h, valid_w, valid_h)
                {
                    let qpc = frame_qpc.or_else(qpc_100ns).unwrap_or(0);
                    let frame_ns = frame_qpc.and_then(|t| frame_qpc_to_origin_ns(origin, t));
                    let inflight = InFlightReadback {
                        ticket,
                        _frame: frame,
                        texture,
                        valid_w,
                        valid_h,
                        frame_qpc: qpc,
                        frame_ns,
                    };
                    // Attempt immediate non-blocking readback; if GPU is still executing,
                    // store in `self.in_flight` and finish on the very next 3 ms poll.
                    match ctx
                        .validator
                        .try_read_resize_grid(inflight.ticket, true, grid_buf)
                    {
                        Ok(true) => {
                            return self
                                .process_completed_grid(ctx, target, shared, grid_buf, &inflight);
                        }
                        Ok(false) => {
                            self.in_flight = Some(inflight);
                            return PollResult::Pending;
                        }
                        Err(()) => return PollResult::Pending,
                    }
                } else {
                    // All readback slots are currently reserved by other concurrent windows;
                    // defer this frame cleanly to the next poll instead of dropping it.
                    self.last_frame_qpc_100ns = prev_frame_qpc;
                    self.deferred_frame = Some(frame);
                    return PollResult::Pending;
                }
            }

            // 4. Static-window timer checks: if a static window stopped emitting frames
            //    after a valid reversal candidate or quiescent flat pane, confirm cleanly.
            if let Some(now_qpc) = qpc_100ns() {
                if let Some(pending) = &self.pending_reversal {
                    let guard_100ns = {
                        let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                        prof.reversal_guard_100ns(
                            target.pid,
                            target.adaptive_protection,
                            pending.after_transient,
                            pending.content_changed,
                        )
                    };
                    let sub_ok = self
                        .submitted_100ns
                        .is_none_or(|sub| now_qpc.saturating_sub(sub) >= guard_100ns);
                    let dwell = if pending.after_transient {
                        32 * 10_000
                    } else {
                        55 * 10_000
                    };
                    if sub_ok && now_qpc.saturating_sub(pending.first_qpc_100ns) >= dwell {
                        let done = self.pending_reversal.take().unwrap();
                        return PollResult::Ready {
                            dominant_bg_bgra: done.dominant_bg,
                            interior_edge_density: done.interior_edge_density,
                            content_hash: done.content_hash,
                            frame_ns: done.frame_ns,
                            capture_startup_us: self.startup_us,
                            saw_transient: done.after_transient,
                            saw_blank_pane: self.saw_blank_pane,
                            exposed_cells: done.exposed_cells,
                            readback_slot: done.readback_slot,
                            reason: HandoffReason::ValidatedFrame,
                            captured: done.captured,
                        };
                    }
                }
                if let Some(st) = &self.pending_stability {
                    let dpi_changed = target.source_dpi != 0
                        && target.target_dpi != 0
                        && target.source_dpi != target.target_dpi;
                    let large_change = (target.target_width - target.old_width).abs() > 300
                        || (target.target_height - target.old_height).abs() > 300;
                    let (dwell_100ns, min_elapsed_100ns) = {
                        let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                        prof.stability_window_100ns(
                            target.pid,
                            self.saw_blank_pane,
                            large_change,
                            target.was_uncloaked_resize,
                            dpi_changed,
                            st.saw_reflow_delta,
                        )
                    };
                    let origin_qpc = self.submitted_100ns.or(self.opened_qpc_100ns);
                    let elapsed_ok = min_elapsed_100ns == 0
                        || origin_qpc
                            .is_none_or(|sub| now_qpc.saturating_sub(sub) >= min_elapsed_100ns);
                    let max_hold_ms: i64 = if dpi_changed { 460 } else { 200 };
                    let max_hold_done =
                        now_qpc.saturating_sub(st.started_qpc_100ns) >= max_hold_ms * 10_000;
                    if elapsed_ok
                        && (max_hold_done
                            || now_qpc.saturating_sub(st.first_stable_qpc_100ns) >= dwell_100ns)
                    {
                        let done = self.pending_stability.take().unwrap();
                        return PollResult::Ready {
                            dominant_bg_bgra: done.last_analysis.dominant_interior_bgra,
                            interior_edge_density: done.last_analysis.interior_edge_density,
                            content_hash: done.last_analysis.content_hash,
                            frame_ns: done.frame_ns,
                            capture_startup_us: self.startup_us,
                            saw_transient: self.saw_transient_resize,
                            saw_blank_pane: self.saw_blank_pane,
                            exposed_cells: Some(done.last_analysis.exposed_cells),
                            readback_slot: done.readback_slot,
                            reason: HandoffReason::ValidatedFrame,
                            captured: done.captured,
                        };
                    }
                }
                if let Some(q) = &self.pending_quiescence {
                    let wait_100ns = {
                        let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                        prof.flat_pane_quiescence_100ns(target.pid)
                    };
                    if now_qpc.saturating_sub(q.first_qpc_100ns) >= wait_100ns {
                        let done = self.pending_quiescence.take().unwrap();
                        return PollResult::Ready {
                            dominant_bg_bgra: done.dominant_bg,
                            interior_edge_density: done.interior_edge_density,
                            content_hash: done.content_hash,
                            frame_ns: done.frame_ns,
                            capture_startup_us: self.startup_us,
                            saw_transient: self.saw_transient_resize,
                            saw_blank_pane: self.saw_blank_pane,
                            exposed_cells: done.exposed_cells,
                            readback_slot: done.readback_slot,
                            reason: HandoffReason::StaticQuiescence,
                            captured: done.captured,
                        };
                    }
                }
            }

            PollResult::Pending
        }

        fn process_completed_grid(
            &mut self,
            ctx: &mut CaptureContext,
            target: &CaptureTarget,
            shared: &CaptureShared,
            grid_buf: &ResizeGridResult,
            inflight: &InFlightReadback,
        ) -> PollResult {
            let analysis = analyze_resize_grid(
                grid_buf,
                target.old_width,
                target.old_height,
                target.target_width,
                target.target_height,
            );
            let slot_info = Some((inflight.ticket.slot, inflight.ticket.version));
            let (baseline_edges, is_transparent) = {
                let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                let st = prof.stats(target.pid);
                (st.baseline_edge_density, st.is_transparent)
            };

            let exact_size = bounds_settled(
                inflight.valid_w as i32,
                inflight.valid_h as i32,
                target.target_width,
                target.target_height,
            );

            match evaluate_frame_analysis(&analysis, baseline_edges, is_transparent) {
                FrameVerdict::Rejected(reason) => {
                    self.saw_transient_resize = true;
                    self.saw_blank_pane = true;
                    self.pending_reversal = None;
                    self.pending_quiescence = None;
                    self.pending_stability = None;
                    PollResult::Rejected(reason)
                }
                FrameVerdict::SuspectFlat(reason) => {
                    self.saw_blank_pane = true;
                    self.pending_reversal = None;
                    self.pending_stability = None;
                    let captured = if exact_size {
                        ctx.copy_validated_snapshot(
                            target.generation,
                            target.window,
                            target.monitor_id,
                            &inflight.texture,
                            inflight.valid_w,
                            inflight.valid_h,
                            inflight.frame_qpc,
                            analysis.dominant_interior_bgra,
                            analysis.interior_edge_density,
                            analysis.content_hash,
                        )
                    } else {
                        None
                    };
                    match &mut self.pending_quiescence {
                        Some(q) if q.exposed_hash == analysis.exposed_hash => {
                            q.content_hash = analysis.content_hash;
                            q.frame_ns = inflight.frame_ns;
                            q.exposed_cells = Some(analysis.exposed_cells);
                            q.readback_slot = slot_info;
                            if captured.is_some() {
                                q.captured = captured;
                            }
                        }
                        _ => {
                            self.pending_quiescence = Some(PendingQuiescence {
                                first_qpc_100ns: inflight.frame_qpc,
                                content_hash: analysis.content_hash,
                                exposed_hash: analysis.exposed_hash,
                                dominant_bg: analysis.dominant_interior_bgra,
                                interior_edge_density: analysis.interior_edge_density,
                                frame_ns: inflight.frame_ns,
                                exposed_cells: Some(analysis.exposed_cells),
                                readback_slot: slot_info,
                                captured,
                            });
                        }
                    }
                    PollResult::Rejected(reason)
                }
                FrameVerdict::Valid => {
                    self.pending_quiescence = None;
                    let captured = if exact_size {
                        ctx.copy_validated_snapshot(
                            target.generation,
                            target.window,
                            target.monitor_id,
                            &inflight.texture,
                            inflight.valid_w,
                            inflight.valid_h,
                            inflight.frame_qpc,
                            analysis.dominant_interior_bgra,
                            analysis.interior_edge_density,
                            analysis.content_hash,
                        )
                    } else {
                        None
                    };

                    if target.is_reversed_growth {
                        let content_changed = target
                            .previous_content_hash
                            .is_some_and(|prev| prev != analysis.content_hash);
                        let now_qpc = qpc_100ns().unwrap_or(inflight.frame_qpc);
                        let guard_100ns = {
                            let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                            prof.reversal_guard_100ns(
                                target.pid,
                                target.adaptive_protection,
                                self.saw_transient_resize,
                                content_changed,
                            )
                        };
                        let dwell = if self.saw_transient_resize {
                            32 * 10_000
                        } else {
                            55 * 10_000
                        };
                        if let Some(existing) = &mut self.pending_reversal {
                            existing.dominant_bg = analysis.dominant_interior_bgra;
                            existing.interior_edge_density = analysis.interior_edge_density;
                            existing.content_hash = analysis.content_hash;
                            existing.frame_ns = inflight.frame_ns;
                            existing.exposed_cells = Some(analysis.exposed_cells);
                            existing.readback_slot = slot_info;
                            existing.after_transient |= self.saw_transient_resize;
                            existing.content_changed |= content_changed;
                            if captured.is_some() {
                                existing.captured = captured;
                            }
                            let sub_ok = self
                                .submitted_100ns
                                .is_none_or(|sub| now_qpc.saturating_sub(sub) >= guard_100ns);
                            if sub_ok && now_qpc.saturating_sub(existing.first_qpc_100ns) >= dwell {
                                let done = self.pending_reversal.take().unwrap();
                                return PollResult::Ready {
                                    dominant_bg_bgra: done.dominant_bg,
                                    interior_edge_density: done.interior_edge_density,
                                    content_hash: done.content_hash,
                                    frame_ns: done.frame_ns,
                                    capture_startup_us: self.startup_us,
                                    saw_transient: done.after_transient,
                                    saw_blank_pane: self.saw_blank_pane,
                                    exposed_cells: done.exposed_cells,
                                    readback_slot: done.readback_slot,
                                    reason: HandoffReason::ValidatedFrame,
                                    captured: done.captured,
                                };
                            }
                        } else {
                            self.pending_reversal = Some(PendingReversal {
                                first_qpc_100ns: inflight.frame_qpc,
                                after_transient: self.saw_transient_resize,
                                content_changed,
                                dominant_bg: analysis.dominant_interior_bgra,
                                interior_edge_density: analysis.interior_edge_density,
                                content_hash: analysis.content_hash,
                                frame_ns: inflight.frame_ns,
                                exposed_cells: Some(analysis.exposed_cells),
                                readback_slot: slot_info,
                                captured,
                            });
                        }
                        return PollResult::Rejected(RejectReason::AwaitingReversalGuard);
                    }

                    self.pending_reversal = None;
                    if target.cache_only {
                        return PollResult::Ready {
                            dominant_bg_bgra: analysis.dominant_interior_bgra,
                            interior_edge_density: analysis.interior_edge_density,
                            content_hash: analysis.content_hash,
                            frame_ns: inflight.frame_ns,
                            capture_startup_us: self.startup_us,
                            saw_transient: false,
                            saw_blank_pane: false,
                            exposed_cells: Some(analysis.exposed_cells),
                            readback_slot: slot_info,
                            reason: HandoffReason::ValidatedFrame,
                            captured,
                        };
                    }
                    let dpi_changed = target.source_dpi != 0
                        && target.target_dpi != 0
                        && target.source_dpi != target.target_dpi;
                    let large_change = (target.target_width - target.old_width).abs() > 300
                        || (target.target_height - target.old_height).abs() > 300;
                    let is_multi_stage = {
                        let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                        prof.is_multi_stage_app(target.pid)
                    };
                    let needs_stability = target.adaptive_protection
                        && (dpi_changed
                            || ((large_change || target.was_uncloaked_resize)
                                && (self.saw_blank_pane || is_multi_stage)));
                    if needs_stability {
                        let now_qpc = qpc_100ns().unwrap_or(inflight.frame_qpc);
                        if let Some(existing) = &mut self.pending_stability {
                            let grew_struct = existing.peak.observe_growth(&analysis);
                            if grew_struct {
                                existing.first_stable_qpc_100ns = inflight.frame_qpc;
                                existing.saw_reflow_delta = true;
                            }
                            existing.last_analysis = analysis;
                            existing.frame_ns = inflight.frame_ns;
                            existing.readback_slot = slot_info;
                            if captured.is_some() {
                                existing.captured = captured;
                            }
                            let (dwell_100ns, min_elapsed_100ns) = {
                                let prof =
                                    shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                                prof.stability_window_100ns(
                                    target.pid,
                                    self.saw_blank_pane,
                                    large_change,
                                    target.was_uncloaked_resize,
                                    dpi_changed,
                                    existing.saw_reflow_delta,
                                )
                            };
                            let origin_qpc = self.submitted_100ns.or(self.opened_qpc_100ns);
                            let elapsed_ok = min_elapsed_100ns == 0
                                || origin_qpc.is_none_or(|sub| {
                                    now_qpc.saturating_sub(sub) >= min_elapsed_100ns
                                });
                            let max_hold_ms: i64 = if dpi_changed { 460 } else { 200 };
                            let max_hold_done = now_qpc.saturating_sub(existing.started_qpc_100ns)
                                >= max_hold_ms * 10_000;
                            if elapsed_ok
                                && (max_hold_done
                                    || (!grew_struct
                                        && now_qpc.saturating_sub(existing.first_stable_qpc_100ns)
                                            >= dwell_100ns))
                            {
                                let done = self.pending_stability.take().unwrap();
                                return PollResult::Ready {
                                    dominant_bg_bgra: done.last_analysis.dominant_interior_bgra,
                                    interior_edge_density: done.last_analysis.interior_edge_density,
                                    content_hash: done.last_analysis.content_hash,
                                    frame_ns: done.frame_ns,
                                    capture_startup_us: self.startup_us,
                                    saw_transient: self.saw_transient_resize,
                                    saw_blank_pane: self.saw_blank_pane,
                                    exposed_cells: Some(done.last_analysis.exposed_cells),
                                    readback_slot: done.readback_slot,
                                    reason: HandoffReason::ValidatedFrame,
                                    captured: done.captured,
                                };
                            }
                        } else {
                            self.pending_stability = Some(PendingStability {
                                started_qpc_100ns: inflight.frame_qpc,
                                first_stable_qpc_100ns: inflight.frame_qpc,
                                peak: StructuralPeak::from_analysis(&analysis),
                                last_analysis: analysis,
                                saw_reflow_delta: false,
                                frame_ns: inflight.frame_ns,
                                readback_slot: slot_info,
                                captured,
                            });
                        }
                        return PollResult::Rejected(RejectReason::AwaitingStabilityDwell);
                    }

                    PollResult::Ready {
                        dominant_bg_bgra: analysis.dominant_interior_bgra,
                        interior_edge_density: analysis.interior_edge_density,
                        content_hash: analysis.content_hash,
                        frame_ns: inflight.frame_ns,
                        capture_startup_us: self.startup_us,
                        saw_transient: self.saw_transient_resize,
                        saw_blank_pane: self.saw_blank_pane,
                        exposed_cells: Some(analysis.exposed_cells),
                        readback_slot: slot_info,
                        reason: HandoffReason::ValidatedFrame,
                        captured,
                    }
                }
            }
        }
    }

    impl Drop for WgcSession {
        fn drop(&mut self) {
            self.in_flight = None;
            self.deferred_frame = None;
            let _ = self.session.Close();
            if let Some(tok) = self.frame_arrived_token.take() {
                let _ = self.pool.RemoveFrameArrived(tok);
            }
            let _ = self.pool.Close();
        }
    }

    enum Tracker {
        Wgc(Box<WgcSession>),
        Fallback { ticks_remaining: Option<u8> },
    }

    struct ActiveEntry {
        target: CaptureTarget,
        started_at: Instant,
        tracker: Tracker,
    }

    struct WarmPool {
        config: CapturePoolConfig,
        sessions: VecDeque<(Instant, ActiveEntry)>,
    }

    impl WarmPool {
        fn new(config: CapturePoolConfig) -> Self {
            Self {
                config,
                sessions: VecDeque::with_capacity(config.max_warm_sessions),
            }
        }

        fn set_config(&mut self, config: CapturePoolConfig) {
            self.config = config;
            while self.sessions.len() > self.config.max_warm_sessions {
                self.sessions.pop_front();
            }
            if self.config.warm_retention_ms == 0 {
                self.sessions.clear();
            }
        }

        fn park(
            &mut self,
            target: CaptureTarget,
            mut session: WgcSession,
            validator: Option<&mut GpuGridValidator>,
        ) {
            if let Some(v) = validator {
                session.release_in_flight(v);
            }
            session.deferred_frame = None;
            session.listening.store(false, Ordering::Release);
            if self.config.warm_retention_ms == 0 || self.config.max_warm_sessions == 0 {
                return;
            }
            self.sessions
                .retain(|(_, entry)| entry.target.window != target.window);
            while self.sessions.len() >= self.config.max_warm_sessions {
                self.sessions.pop_front();
            }
            self.sessions.push_back((
                Instant::now() + Duration::from_millis(self.config.warm_retention_ms),
                ActiveEntry {
                    target,
                    started_at: Instant::now(),
                    tracker: Tracker::Wgc(Box::new(session)),
                },
            ));
        }

        fn remove_window(&mut self, window: WindowId) {
            self.sessions.retain(|(_, e)| e.target.window != window);
        }

        fn next_expiry(&self) -> Option<Instant> {
            self.sessions.front().map(|(t, _)| *t)
        }

        fn expire(&mut self, now: Instant) {
            while self.next_expiry().is_some_and(|t| t <= now) {
                self.sessions.pop_front();
            }
        }

        fn take(
            &mut self,
            previous: &mut Vec<ActiveEntry>,
            target: &CaptureTarget,
        ) -> Option<WgcSession> {
            let same =
                |e: &ActiveEntry| e.target.window == target.window && e.target.hwnd == target.hwnd;
            let entry = if let Some(idx) = previous.iter().position(same) {
                previous.swap_remove(idx)
            } else {
                self.expire(Instant::now());
                let idx = self.sessions.iter().position(|(_, e)| same(e))?;
                self.sessions.remove(idx)?.1
            };
            match entry.tracker {
                Tracker::Wgc(s) => Some(*s),
                Tracker::Fallback { .. } => None,
            }
        }

        fn len(&self) -> usize {
            self.sessions.len()
        }
    }

    fn fallback_bounds_ready(backend: &Win32Backend, target: &CaptureTarget) -> bool {
        if target.hwnd == 0 {
            return false;
        }
        let Some(bounds) = backend.extended_frame_bounds(target.hwnd) else {
            return false;
        };
        if !bounds_settled(
            bounds.width,
            bounds.height,
            target.target_width,
            target.target_height,
        ) {
            return false;
        }
        let res = unsafe {
            SendMessageTimeoutW(
                HWND(target.hwnd as *mut _),
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_NORMAL,
                16,
                None,
            )
        };
        res.0 != 0
    }

    pub(super) fn run_capture_worker<F>(
        shared: Arc<CaptureShared>,
        origin: Instant,
        shared_gpu: Option<D3d11Context>,
        on_event: &mut F,
    ) where
        F: FnMut(CaptureEvent),
    {
        let _ro = RoInitGuard::init();
        let backend = Win32Backend::new();
        let mut capture_ctx = CaptureContext::new(shared_gpu);
        let init_cfg = shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .config;

        let mut active_batch_seq = 0u64;
        let mut active: Vec<ActiveEntry> = Vec::new();
        let mut warm = WarmPool::new(init_cfg);
        let mut grid_buf = ResizeGridResult::default();
        let release_entry = |entry: &mut ActiveEntry, ctx: &mut Option<CaptureContext>| {
            if let (Tracker::Wgc(s), Some(c)) = (&mut entry.tracker, ctx.as_mut()) {
                s.release_in_flight(&mut c.validator);
                s.deferred_frame = None;
            }
        };

        loop {
            warm.expire(Instant::now());
            shared
                .active_sessions
                .store(active.len() + warm.len(), Ordering::Relaxed);

            let next_batch = {
                let mut guard = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                if active.is_empty()
                    && guard.batch_seq == active_batch_seq
                    && !shared.shutdown.load(Ordering::Acquire)
                {
                    if let Some(exp) = warm.next_expiry() {
                        let _ = shared
                            .wake
                            .wait_timeout(guard, exp.saturating_duration_since(Instant::now()));
                    } else {
                        drop(shared.wake.wait(guard));
                    }
                    continue;
                }
                if shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
                if guard.batch_seq != active_batch_seq {
                    active_batch_seq = guard.batch_seq;
                    Some((
                        std::mem::take(&mut guard.targets),
                        std::mem::take(&mut guard.warm_targets),
                        std::mem::take(&mut guard.finish_active),
                        guard.submitted_100ns,
                        std::mem::take(&mut guard.invalidate),
                        std::mem::take(&mut guard.evict_windows),
                        guard.config,
                    ))
                } else {
                    None
                }
            };

            if let Some((
                new_targets,
                warm_targets,
                finish_active,
                submitted,
                invalidate,
                evict_wins,
                cfg,
            )) = next_batch
            {
                warm.set_config(cfg);
                if invalidate {
                    for entry in &mut active {
                        release_entry(entry, &mut capture_ctx);
                    }
                    active.clear();
                    warm = WarmPool::new(cfg);
                    if let Ok(mut frames) = shared.validated_frames.lock() {
                        frames.clear();
                    }
                } else if finish_active {
                    for leftover in std::mem::take(&mut active) {
                        if !leftover.target.cache_only
                            && let Tracker::Wgc(s) = leftover.tracker
                        {
                            warm.park(
                                leftover.target,
                                *s,
                                capture_ctx.as_mut().map(|c| &mut c.validator),
                            );
                        } else if let Tracker::Wgc(mut s) = leftover.tracker
                            && let Some(c) = capture_ctx.as_mut()
                        {
                            s.release_in_flight(&mut c.validator);
                        }
                    }
                }
                for w in evict_wins {
                    for entry in &mut active {
                        if entry.target.window == w {
                            release_entry(entry, &mut capture_ctx);
                        }
                    }
                    active.retain(|e| e.target.window != w);
                    warm.remove_window(w);
                }
                let effective_targets = if !new_targets.is_empty() || invalidate {
                    new_targets
                } else if active.is_empty() && !warm_targets.is_empty() {
                    warm_targets
                } else {
                    Vec::new()
                };
                if !effective_targets.is_empty() || invalidate {
                    let mut previous = std::mem::take(&mut active);
                    for target in effective_targets {
                        if shared.shutdown.load(Ordering::Acquire)
                            || !is_current_batch(&shared, active_batch_seq)
                        {
                            break;
                        }
                        if origin.elapsed().as_nanos() as u64 >= target.deadline_ns {
                            continue;
                        }
                        let tracker = capture_ctx
                            .as_mut()
                            .and_then(|ctx| {
                                let reused = if target.cache_only {
                                    None
                                } else {
                                    submitted.and_then(|t| {
                                        warm.take(&mut previous, &target)?.retarget(ctx, &target, t)
                                    })
                                };
                                reused
                                    .or_else(|| WgcSession::open(ctx, &target, submitted, &shared))
                            })
                            .map_or(
                                Tracker::Fallback {
                                    ticks_remaining: None,
                                },
                                |s| Tracker::Wgc(Box::new(s)),
                            );
                        active.push(ActiveEntry {
                            target,
                            started_at: Instant::now(),
                            tracker,
                        });
                    }
                    for leftover in previous {
                        if !leftover.target.cache_only
                            && let Tracker::Wgc(s) = leftover.tracker
                        {
                            warm.park(
                                leftover.target,
                                *s,
                                capture_ctx.as_mut().map(|c| &mut c.validator),
                            );
                        } else if let Tracker::Wgc(mut s) = leftover.tracker
                            && let Some(c) = capture_ctx.as_mut()
                        {
                            s.release_in_flight(&mut c.validator);
                        }
                    }
                }
                shared
                    .active_sessions
                    .store(active.len() + warm.len(), Ordering::Relaxed);
                if active.is_empty() {
                    continue;
                }
            }

            shared.frame_signal.store(false, Ordering::Release);

            let mut superseded = false;
            let mut i = 0;
            while i < active.len() {
                if shared.shutdown.load(Ordering::Acquire)
                    || !is_current_batch(&shared, active_batch_seq)
                {
                    superseded = true;
                    break;
                }
                let now_ns = origin.elapsed().as_nanos() as u64;
                if now_ns >= active[i].target.deadline_ns {
                    let expired = active.swap_remove(i);
                    if !expired.target.cache_only
                        && let Tracker::Wgc(s) = expired.tracker
                    {
                        warm.park(
                            expired.target,
                            *s,
                            capture_ctx.as_mut().map(|c| &mut c.validator),
                        );
                    } else if let Tracker::Wgc(mut s) = expired.tracker
                        && let Some(c) = capture_ctx.as_mut()
                    {
                        s.release_in_flight(&mut c.validator);
                    }
                    continue;
                }
                if now_ns < active[i].target.not_before_ns {
                    i += 1;
                    continue;
                }

                let target = active[i].target;
                let elapsed_ms = active[i].started_at.elapsed().as_secs_f64() * 1e3;
                let result = match &mut active[i].tracker {
                    Tracker::Wgc(session) => match capture_ctx.as_mut() {
                        Some(ctx) => {
                            session.poll(ctx, &backend, &target, origin, &shared, &mut grid_buf)
                        }
                        None => PollResult::Pending,
                    },
                    Tracker::Fallback { ticks_remaining } => match ticks_remaining {
                        Some(rem) => {
                            *rem = rem.saturating_sub(1);
                            if *rem == 0 {
                                PollResult::Ready {
                                    dominant_bg_bgra: None,
                                    interior_edge_density: 0.0,
                                    content_hash: 0,
                                    frame_ns: None,
                                    capture_startup_us: None,
                                    saw_transient: false,
                                    saw_blank_pane: false,
                                    exposed_cells: None,
                                    readback_slot: None,
                                    reason: HandoffReason::BoundsFallback,
                                    captured: None,
                                }
                            } else {
                                PollResult::Pending
                            }
                        }
                        None => {
                            if fallback_bounds_ready(&backend, &target) {
                                *ticks_remaining = Some(2);
                            }
                            PollResult::Pending
                        }
                    },
                };

                match result {
                    PollResult::Rejected(reason) => {
                        if !target.cache_only
                            && !shared.shutdown.load(Ordering::Acquire)
                            && is_current_batch(&shared, active_batch_seq)
                        {
                            on_event(CaptureEvent::FrameRejected {
                                generation: target.generation,
                                window: target.window,
                                monitor_id: target.monitor_id,
                                reason,
                            });
                        }
                        i += 1;
                    }
                    PollResult::Ready {
                        dominant_bg_bgra,
                        interior_edge_density,
                        content_hash,
                        frame_ns,
                        capture_startup_us,
                        saw_transient,
                        saw_blank_pane,
                        exposed_cells,
                        readback_slot,
                        reason,
                        captured,
                    } => {
                        let done = active.swap_remove(i);
                        // Only feed genuine pixel-exposing or DPI-changing repaints into
                        // AppRepaintProfiler — never bounds-only fallbacks or fast pure shrinks
                        // (which only populate the GPU cache and would artificially depress EWMA).
                        let measured_repaint = target.target_width > target.old_width
                            || target.target_height > target.old_height
                            || (target.source_dpi != 0
                                && target.target_dpi != 0
                                && target.source_dpi != target.target_dpi);
                        if !target.cache_only
                            && target.pid != 0
                            && reason != HandoffReason::BoundsFallback
                            && measured_repaint
                        {
                            let mut prof =
                                shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                            prof.record_settled_frame(
                                target.pid,
                                elapsed_ms,
                                interior_edge_density,
                                saw_transient,
                                saw_blank_pane,
                            );
                        }
                        let cap_dims = captured.as_ref().map(|f| (f.width, f.height));
                        if let Some(frame) = captured
                            && let Ok(mut frames) = shared.validated_frames.lock()
                        {
                            if let Some(slot) = frames.iter_mut().find(|f| {
                                f.window == target.window && f.monitor_id == target.monitor_id
                            }) {
                                *slot = frame;
                            } else {
                                if frames.len() >= 8 {
                                    frames.remove(0);
                                }
                                frames.push(frame);
                            }
                        }
                        if !shared.shutdown.load(Ordering::Acquire)
                            && is_current_batch(&shared, active_batch_seq)
                        {
                            if target.cache_only {
                                if let Some((width, height)) = cap_dims {
                                    on_event(CaptureEvent::CacheSnapshotReady {
                                        window: target.window,
                                        hwnd: target.hwnd,
                                        pid: target.pid,
                                        monitor_id: target.monitor_id,
                                        dpi_x: target.target_dpi,
                                        width,
                                        height,
                                        dominant_bg_bgra,
                                        interior_edge_density,
                                        content_hash,
                                    });
                                }
                            } else {
                                on_event(CaptureEvent::FrameReady {
                                    generation: target.generation,
                                    window: target.window,
                                    monitor_id: target.monitor_id,
                                    dominant_bg_bgra,
                                    interior_edge_density,
                                    content_hash,
                                    frame_ns,
                                    capture_startup_us,
                                    saw_transient,
                                    exposed_cells,
                                    readback_slot,
                                    reason,
                                });
                            }
                        }
                        if !target.cache_only
                            && let Tracker::Wgc(s) = done.tracker
                        {
                            warm.park(target, *s, capture_ctx.as_mut().map(|c| &mut c.validator));
                        } else if let Tracker::Wgc(mut s) = done.tracker
                            && let Some(c) = capture_ctx.as_mut()
                        {
                            s.release_in_flight(&mut c.validator);
                        }
                    }
                    PollResult::Pending => {
                        i += 1;
                    }
                }
            }

            if superseded || shared.shutdown.load(Ordering::Acquire) {
                continue;
            }
            if !active.is_empty() && !shared.shutdown.load(Ordering::Acquire) {
                let guard = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                if guard.batch_seq == active_batch_seq
                    && !shared.shutdown.load(Ordering::Acquire)
                    && !shared.frame_signal.swap(false, Ordering::AcqRel)
                {
                    let _ = shared
                        .wake
                        .wait_timeout(guard, Duration::from_millis(PROBE_ACTIVE_WAIT_MS));
                }
            }
        }

        for entry in &mut active {
            release_entry(entry, &mut capture_ctx);
        }
        active.clear();
        shared.active_sessions.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn stale_inflight_readback_is_invalidated_by_newer_narrow_or_unsettled_frame() {
        // Growth 1354 -> 2729: frame at 1354x1736 is invalidating, frame at 2729x1736 is settled.
        assert!(frame_is_invalidating_size(
            1354, 1736, 1354, 1736, 2729, 1736
        ));
        assert!(!frame_is_invalidating_size(
            2729, 1736, 1354, 1736, 2729, 1736
        ));
        // Shrink 2729 -> 1354: stale oversized 2729x1736 frame is invalidating!
        assert!(frame_is_invalidating_size(
            2729, 1736, 2729, 1736, 1354, 1736
        ));
        assert!(!frame_is_invalidating_size(
            1354, 1736, 2729, 1736, 1354, 1736
        ));
        // Empty size is always invalidating.
        assert!(frame_is_invalidating_size(0, 1736, 1354, 1736, 2729, 1736));

        // Frame A dispatched at qpc=1000, then narrow frame B arrives at qpc=1050:
        // A's readback MUST be rejected as stale, while a later frame C at qpc=1100 survives.
        assert!(!is_inflight_stale_after_invalidation(1000, None));
        assert!(is_inflight_stale_after_invalidation(1000, Some(1050)));
        assert!(is_inflight_stale_after_invalidation(1050, Some(1050)));
        assert!(!is_inflight_stale_after_invalidation(1100, Some(1050)));
    }

    #[cfg(windows)]
    #[test]
    fn hybrid_capture_manager_spawns_evicts_and_drops_cleanly() {
        let origin = Instant::now();
        let (tx, _rx) = mpsc::channel();
        let mgr =
            HybridCaptureManager::spawn(origin, None, CapturePoolConfig::default(), move |ev| {
                let _ = tx.send(ev);
            });
        assert_eq!(mgr.active_session_count(), 0);
        mgr.evict_windows(&[WindowId(1)]);
        mgr.clear();
        let t0 = Instant::now();
        drop(mgr);
        assert!(t0.elapsed() < Duration::from_secs(2));
    }
}

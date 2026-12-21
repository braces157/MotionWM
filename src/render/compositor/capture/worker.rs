use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::core::Interface;

use super::{
    CaptureEvent, CapturePoolConfig, CaptureShared, CaptureTarget, CompletionDisposition,
    FrameSequencer, POST_HANDOFF_WATCH_MS, PROBE_ACTIVE_WAIT_MS, PairCapture, SETTLE_TOLERANCE_PX,
    TransitionCategory, ValidatedGpuFrame, compute_confirmation_requirements,
    frame_is_invalidating_size, is_inflight_stale_after_invalidation, should_monitor_until_handoff,
};
use crate::layout::WindowId;
use crate::model::HandleFingerprint;
use crate::render::compositor::diagnostics::RejectReason;
use crate::render::compositor::state::HandoffReason;
use crate::render::compositor::texture_pool::SnapshotScale;
use crate::render::compositor::validation::{
    ClientEngineHint, FrameAnalysis, FrameVerdict, GpuGridValidator, PendingGridTicket,
    ResizeGridResult, SafeEdgeBands, StructuralPeak, analyze_resize_grid, evaluate_frame_analysis,
};
use crate::render::d3d11::D3d11Context;
use crate::win32::{PlatformBackend, Win32Backend};

use crate::render::win_capture::{
    FrameGuard, RoInitGuard, bounds_settled, fallback_bounds_ready, frame_qpc_to_origin_ns,
    qpc_100ns,
};

fn is_current_batch(shared: &CaptureShared, batch_seq: u64) -> bool {
    shared
        .state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .batch_seq
        == batch_seq
}

/// Returns true when a newer command supersedes opening `target` on
/// `(monitor_id, window)`. A monitor-scoped submission for another display
/// leaves unrelated monitors' setup loops intact.
pub(super) fn is_target_superseded(
    shared: &CaptureShared,
    batch_seq: u64,
    monitor_id: u32,
    window: WindowId,
) -> bool {
    let guard = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    if guard.batch_seq == batch_seq {
        return false;
    }
    guard.invalidate
        || guard.finish_active
        || guard.replace_all
        || guard.replace_monitors.contains(&monitor_id)
        || guard.evict_windows.contains(&window)
}

const POOL_BYTE_LIMIT: u64 = 64 * 1024 * 1024;
const POOL_COUNT_LIMIT: usize = 2;

// Each queue has its own budget. Reject oversized entries before evicting useful ones.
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

pub(super) struct RecycledTexture {
    texture: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
    bytes: u64,
}

impl CaptureShared {
    pub(super) fn recycle_texture(&self, texture: ID3D11Texture2D) {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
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

struct CaptureContext {
    d3d11: D3d11Context,
    shared_with_compositor: bool,
    winrt_device: IDirect3DDevice,
    interop: IGraphicsCaptureItemInterop,
    validator: GpuGridValidator,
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
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
        let validator = GpuGridValidator::new(d3d11.clone());
        Some(Self {
            d3d11,
            shared_with_compositor,
            winrt_device,
            interop,
            validator,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_validated_snapshot(
        &mut self,
        shared: &CaptureShared,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        frame_seq: u64,
        src_texture: &ID3D11Texture2D,
        width: u32,
        height: u32,
        frame_qpc_100ns: i64,
        capture_scale: SnapshotScale,
        dominant_bg_bgra: Option<[u8; 4]>,
        interior_edge_density: f32,
        dark_band_mask: (u16, u16),
        content_hash: u64,
    ) -> Option<ValidatedGpuFrame> {
        if !self.shared_with_compositor || width == 0 || height == 0 {
            return None;
        }
        let mut source_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_texture.GetDesc(&mut source_desc) };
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
                        && item.desc.Format == source_desc.Format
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
                Format: source_desc.Format,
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
            frame_seq,
            frame_token: 0,
            texture: dst,
            owner: Arc::new(()),
            width,
            height,
            frame_qpc_100ns,
            capture_scale,
            dominant_bg_bgra,
            interior_edge_density,
            dark_band_mask,
            content_hash,
        })
    }
}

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

struct PendingQuiescence {
    painted_margin_since: Option<i64>,
    emitted_preview: bool,
    first_qpc_100ns: i64,
    frame_seq: u64,
    content_hash: u64,
    exposed_hash: u64,
    dominant_bg: Option<[u8; 4]>,
    edge_bands: Option<SafeEdgeBands>,
    interior_edge_density: f32,
    frame_ns: Option<u64>,
    client_paint_ms: Option<f64>,
    observed_transparent: bool,
    exposed_cells: Option<usize>,
    readback_slot: Option<(usize, u64)>,
    captured: Option<ValidatedGpuFrame>,
}

/// Unified confirmation state covering reversal guards, mixed-DPI stability, and
/// multi-stage structural peak tracking so reversals can never bypass DPI stability.
struct PendingConfirmation {
    started_qpc_100ns: i64,
    first_stable_qpc_100ns: i64,
    frame_seq: u64,
    after_transient: bool,
    content_changed: bool,
    last_analysis: FrameAnalysis,
    peak: StructuralPeak,
    saw_reflow_delta: bool,
    frame_ns: Option<u64>,
    client_paint_ms: Option<f64>,
    readback_slot: Option<(usize, u64)>,
    captured: Option<ValidatedGpuFrame>,
}

impl PendingConfirmation {
    fn timer_due(
        &self,
        reqs: super::ConfirmationRequirements,
        origin_qpc: Option<i64>,
        now_qpc: i64,
    ) -> bool {
        let elapsed_ok = reqs.min_elapsed_100ns == 0
            || origin_qpc.is_none_or(|sub| now_qpc.saturating_sub(sub) >= reqs.min_elapsed_100ns);
        let dwell_ok = now_qpc.saturating_sub(self.first_stable_qpc_100ns) >= reqs.dwell_100ns;
        let max_hold_done = now_qpc.saturating_sub(self.started_qpc_100ns) >= reqs.max_hold_100ns;
        elapsed_ok && (dwell_ok || max_hold_done)
    }
    fn arrival_due(
        &self,
        reqs: super::ConfirmationRequirements,
        origin_qpc: Option<i64>,
        now_qpc: i64,
        grew_struct: bool,
    ) -> bool {
        let elapsed_ok = reqs.min_elapsed_100ns == 0
            || origin_qpc.is_none_or(|sub| now_qpc.saturating_sub(sub) >= reqs.min_elapsed_100ns);
        let dwell_ok =
            !grew_struct && now_qpc.saturating_sub(self.first_stable_qpc_100ns) >= reqs.dwell_100ns;
        let max_hold_done = now_qpc.saturating_sub(self.started_qpc_100ns) >= reqs.max_hold_100ns;
        elapsed_ok && (dwell_ok || max_hold_done)
    }
}
#[derive(Default)]
struct PendingCandidates {
    quiescence: Option<PendingQuiescence>,
    confirmation: Option<PendingConfirmation>,
}
impl PendingCandidates {
    fn invalidate(&mut self) {
        self.quiescence = None;
        self.confirmation = None;
    }
}
enum PollResult {
    Pending,
    Rejected(RejectReason),
    /// Valid usable GPU snapshot emitted without authorizing native handoff yet
    /// (because a newer same-size frame is queued or confirmation dwell is still running).
    Provisional {
        dominant_bg_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        interior_edge_density: f32,
        content_hash: u64,
        frame_ns: Option<u64>,
        frame_seq: u64,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        captured: Option<ValidatedGpuFrame>,
    },
    /// A newer invalidating/incomplete frame arrived while continuously monitoring
    /// a previously ready target before native handoff committed.
    Revoked {
        frame_seq: u64,
        reason: RejectReason,
    },
    Ready {
        dominant_bg_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        interior_edge_density: f32,
        content_hash: u64,
        frame_ns: Option<u64>,
        capture_startup_us: Option<u64>,
        saw_transient: bool,
        saw_blank_pane: bool,
        observed_transparent: bool,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        frame_seq: u64,
        newest_received_seq: u64,
        client_paint_ms: Option<f64>,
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
    first_valid_qpc_100ns: Option<i64>,
    last_seen_frame_qpc_100ns: Option<i64>,
    last_invalidation_qpc_100ns: Option<i64>,
    startup_us: Option<u64>,
    saw_transient_resize: bool,
    saw_blank_pane: bool,
    emitted_provisional_for_valid: bool,
    sequencer: FrameSequencer,
    in_flight: Option<InFlightReadback>,
    /// Bounded 1-slot coalesced newest valid-dimension WGC frame preserved across
    /// asynchronous GPU readback completion so newer frames are never lost.
    pending_frame: Option<(u64, FrameGuard)>,
    pending: PendingCandidates,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_arrived_token: Option<i64>,
    pool_size: SizeInt32,
    pool_format: DirectXPixelFormat,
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
            first_valid_qpc_100ns: None,
            last_seen_frame_qpc_100ns: None,
            last_invalidation_qpc_100ns: None,
            startup_us: Some(startup_us),
            saw_transient_resize: false,
            saw_blank_pane: false,
            emitted_provisional_for_valid: false,
            sequencer: FrameSequencer::default(),
            in_flight: None,
            pending_frame: None,
            pending: PendingCandidates::default(),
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
        self.first_valid_qpc_100ns = None;
        self.emitted_provisional_for_valid = false;
        if mark_transient {
            self.saw_transient_resize = true;
        }
        self.pending.invalidate();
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
        self.first_valid_qpc_100ns = None;
        self.last_seen_frame_qpc_100ns = None;
        self.last_invalidation_qpc_100ns = None;
        self.startup_us = Some(0); // warm reuse!
        self.saw_transient_resize = false;
        self.saw_blank_pane = false;
        self.emitted_provisional_for_valid = false;
        self.sequencer.reset();
        self.pending.quiescence = None;
        self.pending.confirmation = None;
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
        let Ok(sz) = frame.0.ContentSize() else {
            self.sequencer.on_external_invalidation();
            self.record_invalidation(&mut ctx.validator, frame_qpc.or_else(qpc_100ns), false);
            return Err((seq, RejectReason::EmptyContentSize));
        };
        if sz.Width <= 0 || sz.Height <= 0 {
            self.sequencer.on_external_invalidation();
            self.record_invalidation(&mut ctx.validator, frame_qpc.or_else(qpc_100ns), false);
            return Err((seq, RejectReason::EmptyContentSize));
        }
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

        let (width, height) = target.validation_span();
        let old_w = width.max(0) as u32;
        let old_h = height.max(0) as u32;
        if let Some(ticket) = ctx.validator.dispatch_for_resize_with_white_level(
            &texture,
            old_w,
            old_h,
            valid_w,
            valid_h,
            target.hdr_white_level.map_or(1000, NonZeroU32::get),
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

    #[allow(clippy::too_many_arguments)]
    fn poll(
        &mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        origin: Instant,
        shared: &CaptureShared,
        grid_buf: &mut ResizeGridResult,
        monitoring: bool,
        confirmed_via_quiescence: bool,
        needs_snapshot_copy: bool,
    ) -> PollResult {
        // 1. Drain newly arrived WGC frames into our bounded 1-slot coalesced buffer
        //    (`self.pending_frame`) with monotonic sequence IDs. Invalidating frames
        //    immediately invalidate stale in-flight readbacks; valid-size frames NEVER
        //    cancel an active in-flight readback (preventing starvation at 120 Hz) and
        //    are NEVER dropped when an older readback returns early!
        let mut revoked_in_drain: Option<(u64, RejectReason)> = None;
        let mut rejected_in_drain: Option<RejectReason> = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            let f_qpc = frame.SystemRelativeTime().ok().map(|t| t.duration);
            let is_post_submit = target.cache_only
                || self
                    .submitted_100ns
                    .is_none_or(|sub| f_qpc.is_some_and(|t| t > sub));
            if !is_post_submit {
                rejected_in_drain.get_or_insert(RejectReason::StaleTimestamp);
                continue;
            }
            if f_qpc.is_some() && f_qpc == self.last_seen_frame_qpc_100ns {
                continue;
            }
            self.last_seen_frame_qpc_100ns = f_qpc;

            let (invalidating, reject_reason) = match frame.ContentSize() {
                Ok(sz) => {
                    if sz.Width > self.pool_size.Width || sz.Height > self.pool_size.Height {
                        let next = SizeInt32 {
                            Width: sz.Width.max(self.pool_size.Width),
                            Height: sz.Height.max(self.pool_size.Height),
                        };
                        if self
                            .pool
                            .Recreate(&ctx.winrt_device, self.pool_format, 2, next)
                            .is_ok()
                        {
                            self.pool_size = next;
                        }
                    }
                    if sz.Width <= 0 || sz.Height <= 0 {
                        (true, RejectReason::EmptyContentSize)
                    } else if frame_is_invalidating_size(
                        sz.Width,
                        sz.Height,
                        target.old_width,
                        target.old_height,
                        target.target_width,
                        target.target_height,
                    ) {
                        (true, RejectReason::DimensionsUnsettled)
                    } else {
                        (false, RejectReason::DimensionsUnsettled)
                    }
                }
                Err(_) => (true, RejectReason::EmptyContentSize),
            };

            let seq = self.sequencer.on_frame_received(invalidating);
            if invalidating {
                self.record_invalidation(
                    &mut ctx.validator,
                    f_qpc.or_else(qpc_100ns),
                    reject_reason == RejectReason::DimensionsUnsettled,
                );
                if monitoring {
                    revoked_in_drain = Some((seq, reject_reason));
                } else {
                    rejected_in_drain = Some(reject_reason);
                }
            } else {
                // Valid-size frame coalesces cleanly into the 1-slot pending buffer.
                self.pending_frame = Some((seq, FrameGuard(frame)));
            }
        }

        let dpi_changed = !target.cache_only
            && target.source_dpi != 0
            && target.target_dpi != 0
            && target.source_dpi != target.target_dpi;
        if dpi_changed {
            let cur_dpi = unsafe { GetDpiForWindow(HWND(target.hwnd as *mut _)) };
            if cur_dpi != 0 && cur_dpi != target.target_dpi {
                let seq = self.sequencer.on_external_invalidation();
                self.record_invalidation(&mut ctx.validator, qpc_100ns(), true);
                return if monitoring {
                    PollResult::Revoked {
                        frame_seq: seq,
                        reason: RejectReason::DimensionsUnsettled,
                    }
                } else {
                    PollResult::Rejected(RejectReason::DimensionsUnsettled)
                };
            }
        }

        if let Some((seq, reason)) = revoked_in_drain {
            // If a valid-size newer frame also arrived after the invalidating frame in
            // the same drain, kick off its validation immediately while revoking readiness!
            self.kick_pending_async(ctx, target, origin);
            return PollResult::Revoked {
                frame_seq: seq,
                reason,
            };
        }

        // 2. Poll any still-valid in-flight GPU readback WITHOUT discarding `pending_frame`.
        if let Some(inflight) = self.in_flight.take() {
            if self.sequencer.is_obsolete(inflight.frame_seq)
                || is_inflight_stale_after_invalidation(
                    inflight.frame_qpc,
                    self.last_invalidation_qpc_100ns,
                )
            {
                ctx.validator.discard_ticket(inflight.ticket);
            } else {
                match ctx
                    .validator
                    .try_read_resize_grid(inflight.ticket, true, grid_buf)
                {
                    Ok(true) => {
                        let disp = self.sequencer.on_validation_completed(inflight.frame_seq);
                        match disp {
                            CompletionDisposition::Obsolete => {
                                // Superseded â€” fall through and submit `pending_frame`.
                            }
                            CompletionDisposition::ProvisionalOnly => {
                                let res = self.process_completed_grid(
                                    ctx,
                                    target,
                                    shared,
                                    grid_buf,
                                    &inflight,
                                    true,
                                    monitoring,
                                    confirmed_via_quiescence,
                                    needs_snapshot_copy,
                                );
                                // Immediately kick off the newer pending frame so it is
                                // NEVER dropped by returning Provisional/Rejected/Revoked!
                                self.kick_pending_async(ctx, target, origin);
                                if !matches!(res, PollResult::Pending) {
                                    return res;
                                }
                            }
                            CompletionDisposition::Current => {
                                let res = self.process_completed_grid(
                                    ctx,
                                    target,
                                    shared,
                                    grid_buf,
                                    &inflight,
                                    false,
                                    monitoring,
                                    confirmed_via_quiescence,
                                    needs_snapshot_copy,
                                );
                                if !matches!(res, PollResult::Pending) {
                                    return res;
                                }
                            }
                        }
                    }
                    Ok(false) => {
                        // GPU still working â€” keep waiting without blocking and preserve
                        // `self.pending_frame` so continuous 120 Hz frames never starve.
                        self.in_flight = Some(inflight);
                        return PollResult::Pending;
                    }
                    Err(()) => {}
                }
            }
        }

        // 3. Submit the newest pending WGC frame when no GPU readback is currently in flight.
        if self.in_flight.is_none() && self.pending_frame.is_some() {
            match self.dispatch_pending_frame(ctx, target, origin) {
                Ok(Some(inflight)) => {
                    match ctx
                        .validator
                        .try_read_resize_grid(inflight.ticket, true, grid_buf)
                    {
                        Ok(true) => {
                            let disp = self.sequencer.on_validation_completed(inflight.frame_seq);
                            if disp != CompletionDisposition::Obsolete {
                                let provisional_only =
                                    disp == CompletionDisposition::ProvisionalOnly;
                                return self.process_completed_grid(
                                    ctx,
                                    target,
                                    shared,
                                    grid_buf,
                                    &inflight,
                                    provisional_only,
                                    monitoring,
                                    confirmed_via_quiescence,
                                    needs_snapshot_copy,
                                );
                            }
                        }
                        Ok(false) => {
                            self.in_flight = Some(inflight);
                            return PollResult::Pending;
                        }
                        Err(()) => return PollResult::Pending,
                    }
                }
                Ok(None) => return PollResult::Pending,
                Err((seq, reason)) => {
                    return if monitoring {
                        PollResult::Revoked {
                            frame_seq: seq,
                            reason,
                        }
                    } else {
                        PollResult::Rejected(reason)
                    };
                }
            }
        }

        if let Some(reason) = rejected_in_drain
            && reason != RejectReason::StaleTimestamp
        {
            return PollResult::Rejected(reason);
        }

        // 4. Static-window timer checks: ONLY fire when NOT monitoring, NO GPU readback
        //    is in flight, NO newer unvalidated frame is pending, and the pending candidate
        //    still matches `newest_received_seq`!
        if !monitoring
            && self.in_flight.is_none()
            && !self.sequencer.has_pending_frame()
            && let Some(now_qpc) = qpc_100ns()
        {
            if let Some(conf) = &self.pending.confirmation
                && self
                    .sequencer
                    .is_quiescent_with_latest(conf.frame_seq, false)
            {
                let large_change = (target.target_width - target.old_width).abs() > 300
                    || (target.target_height - target.old_height).abs() > 300;
                let reqs = {
                    let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                    compute_confirmation_requirements(
                        &prof,
                        target.pid,
                        target.adaptive_protection,
                        target.is_reversed_growth,
                        dpi_changed,
                        large_change,
                        large_change && target.is_shrink(),
                        target.was_uncloaked_resize,
                        conf.after_transient,
                        self.saw_blank_pane,
                        conf.content_changed,
                        conf.saw_reflow_delta,
                    )
                };
                let origin_qpc = self.submitted_100ns.or(self.opened_qpc_100ns);
                if conf.timer_due(reqs, origin_qpc, now_qpc) {
                    let done = self.pending.confirmation.take().unwrap();
                    return PollResult::Ready {
                        dominant_bg_bgra: done.last_analysis.dominant_interior_bgra,
                        edge_bands: done.last_analysis.edge_bands,
                        interior_edge_density: done.last_analysis.interior_edge_density,
                        content_hash: done.last_analysis.content_hash,
                        frame_ns: done.frame_ns,
                        capture_startup_us: self.startup_us,
                        saw_transient: done.after_transient || self.saw_transient_resize,
                        saw_blank_pane: self.saw_blank_pane,
                        observed_transparent: done.last_analysis.unexposed_opaque_ratio < 0.90,
                        exposed_cells: Some(done.last_analysis.exposed_cells),
                        readback_slot: done.readback_slot,
                        frame_seq: done.frame_seq,
                        newest_received_seq: self.sequencer.newest_received_seq(),
                        client_paint_ms: done.client_paint_ms,
                        reason: HandoffReason::ValidatedFrame,
                        captured: done.captured,
                    };
                }
            }
            if let Some(q) = &self.pending.quiescence
                && self.sequencer.is_quiescent_with_latest(q.frame_seq, false)
            {
                let wait_100ns = {
                    let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                    prof.flat_pane_quiescence_for_category_100ns(target.pid, target.category)
                };
                if now_qpc.saturating_sub(q.first_qpc_100ns) >= wait_100ns
                    || super::margin_settled(q.painted_margin_since, now_qpc)
                {
                    let done = self.pending.quiescence.take().unwrap();
                    return PollResult::Ready {
                        dominant_bg_bgra: done.dominant_bg,
                        edge_bands: done.edge_bands,
                        interior_edge_density: done.interior_edge_density,
                        content_hash: done.content_hash,
                        frame_ns: done.frame_ns,
                        capture_startup_us: self.startup_us,
                        saw_transient: self.saw_transient_resize,
                        saw_blank_pane: self.saw_blank_pane,
                        observed_transparent: done.observed_transparent,
                        exposed_cells: done.exposed_cells,
                        readback_slot: done.readback_slot,
                        frame_seq: done.frame_seq,
                        newest_received_seq: self.sequencer.newest_received_seq(),
                        client_paint_ms: done.client_paint_ms,
                        reason: HandoffReason::StaticQuiescence,
                        captured: done.captured,
                    };
                }
            }
        }

        if let Some(reason) = rejected_in_drain {
            return PollResult::Rejected(reason);
        }

        PollResult::Pending
    }

    #[allow(clippy::too_many_arguments)]
    fn process_completed_grid(
        &mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        shared: &CaptureShared,
        grid_buf: &ResizeGridResult,
        inflight: &InFlightReadback,
        provisional_only: bool,
        monitoring: bool,
        confirmed_via_quiescence: bool,
        needs_snapshot_copy: bool,
    ) -> PollResult {
        let (width, height) = target.validation_span();
        let analysis = analyze_resize_grid(
            grid_buf,
            width,
            height,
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
        let observed_transparent = analysis.unexposed_opaque_ratio < 0.90;

        let mut verdict = evaluate_frame_analysis(&analysis, baseline_edges, is_transparent);
        // A one-pixel difference in the old split can move the seam probe
        // onto a dark line on a fully painted page. Require a fresh exact
        // destination reference and matching structure before starting dwell.
        let matched_seam = matches!(
            target.pair,
            PairCapture::Cached {
                edge_density_bits,
                dark_cols,
                dark_rows,
            } if exact_size
                && !observed_transparent
                && !is_transparent
                && analysis.matches_cached_seam(
                    f32::from_bits(edge_density_bits),
                    dark_cols,
                    dark_rows,
                )
        );
        let opaque_browser = !target.cache_only
            && exact_size
            && !is_transparent
            && !observed_transparent
            && target.engine_hint == ClientEngineHint::ChromiumElectron;
        let local_reshape = opaque_browser
            && target.source_dpi == target.target_dpi
            && matches!(
                target.category,
                TransitionCategory::LayoutReshape | TransitionCategory::RapidReversal
            );
        let painted_tall = local_reshape
            && target.old_width > target.target_width
            && target.old_height < target.target_height
            && analysis.painted_tall_browser_preview();
        if (matched_seam || painted_tall)
            && verdict == FrameVerdict::Rejected(RejectReason::DarkBlankFill)
        {
            verdict = FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill);
        }
        let horizontal_transfer = opaque_browser
            && matches!(target.pair, PairCapture::Transfer { .. })
            && target.source_dpi == target.target_dpi
            && target.old_height == target.target_height;
        match verdict {
            FrameVerdict::Rejected(reason) => {
                self.saw_transient_resize = true;
                self.saw_blank_pane = true;
                self.first_valid_qpc_100ns = None;
                self.emitted_provisional_for_valid = false;
                self.pending.quiescence = None;
                self.pending.confirmation = None;
                if !monitoring
                    && horizontal_transfer
                    && reason == RejectReason::DarkBlankFill
                    && analysis.painted_oled_preview()
                    && needs_snapshot_copy
                    && let Some(frame) = ctx.copy_validated_snapshot(
                        shared,
                        target.generation,
                        target.window,
                        target.monitor_id,
                        inflight.frame_seq,
                        &inflight.texture,
                        inflight.valid_w,
                        inflight.valid_h,
                        inflight.frame_qpc,
                        SnapshotScale {
                            dpi_x: target.target_dpi,
                            hdr_white_level: target.hdr_white_level,
                        },
                        analysis.dominant_interior_bgra,
                        analysis.interior_edge_density,
                        (analysis.dark_cols, analysis.dark_rows),
                        analysis.content_hash,
                    )
                {
                    return PollResult::Provisional {
                        dominant_bg_bgra: analysis.dominant_interior_bgra,
                        edge_bands: analysis.edge_bands,
                        interior_edge_density: analysis.interior_edge_density,
                        content_hash: analysis.content_hash,
                        frame_ns: inflight.frame_ns,
                        frame_seq: inflight.frame_seq,
                        exposed_cells: Some(analysis.exposed_cells),
                        readback_slot: slot_info,
                        captured: Some(frame),
                    };
                }
                if monitoring {
                    PollResult::Revoked {
                        frame_seq: inflight.frame_seq,
                        reason,
                    }
                } else {
                    PollResult::Rejected(reason)
                }
            }
            FrameVerdict::SuspectFlat(reason) => {
                if monitoring {
                    if confirmed_via_quiescence {
                        // Already confirmed via `StaticQuiescence` for a legitimate
                        // dark/minimal margin (e.g. cursor blink during Layer 4 blend
                        // or passive post-handoff watch). Only hard `Rejected` frames
                        // revoke readiness or record a post-handoff failure!
                        return PollResult::Pending;
                    }
                    self.saw_blank_pane = true;
                    self.first_valid_qpc_100ns = None;
                    self.emitted_provisional_for_valid = false;
                    self.pending.confirmation = None;
                    self.pending.quiescence = None;
                    return PollResult::Revoked {
                        frame_seq: inflight.frame_seq,
                        reason,
                    };
                }
                self.saw_blank_pane = true;
                self.first_valid_qpc_100ns = None;
                self.emitted_provisional_for_valid = false;
                self.pending.confirmation = None;
                let origin_qpc = self.submitted_100ns.or(self.opened_qpc_100ns);
                let paint_ms = origin_qpc
                    .map(|sub| (inflight.frame_qpc.saturating_sub(sub).max(0) as f64) / 10_000.0);
                // Reflow can change the exposed hash on every frame while the
                // page margin remains painted. Track its uninterrupted coverage
                // separately. A weak sample clears it, even on a matching hash.
                let (previous, prev_emitted) =
                    self.pending.quiescence.as_ref().map_or((None, false), |q| {
                        (q.painted_margin_since, q.emitted_preview)
                    });
                let paired_margin =
                    matches!(target.pair, PairCapture::Cold | PairCapture::Cached { .. })
                        && exact_size
                        && !observed_transparent
                        && !is_transparent
                        && (analysis.painted_margin_preview() || matched_seam);
                let painted_wide = opaque_browser && analysis.painted_wide_browser_preview();
                let reshape_margin = painted_tall
                    || (local_reshape
                        && painted_wide
                        && target.old_width < target.target_width
                        && target.old_height > target.target_height);
                let painted_margin_since = (reason == RejectReason::DarkBlankFill
                    && (paired_margin || reshape_margin))
                    .then_some(previous.unwrap_or(inflight.frame_qpc));
                let browser_preview = reason == RejectReason::DarkBlankFill
                    && (painted_tall
                        || painted_wide
                        || ((horizontal_transfer
                            || (opaque_browser && target.local_horizontal_growth()))
                            && analysis.painted_horizontal_preview()));
                let emitted_preview =
                    prev_emitted && (painted_margin_since.is_some() || browser_preview);
                let needs_preview = super::cold_pair_needs_preview(
                    target.pair,
                    emitted_preview,
                    painted_margin_since,
                ) || (browser_preview && !emitted_preview);
                let captured = if needs_snapshot_copy
                    && exact_size
                    && (target.pair == PairCapture::None || needs_preview)
                {
                    ctx.copy_validated_snapshot(
                        shared,
                        target.generation,
                        target.window,
                        target.monitor_id,
                        inflight.frame_seq,
                        &inflight.texture,
                        inflight.valid_w,
                        inflight.valid_h,
                        inflight.frame_qpc,
                        SnapshotScale {
                            dpi_x: target.target_dpi,
                            hdr_white_level: target.hdr_white_level,
                        },
                        analysis.dominant_interior_bgra,
                        analysis.interior_edge_density,
                        (analysis.dark_cols, analysis.dark_rows),
                        analysis.content_hash,
                    )
                } else {
                    None
                };
                match &mut self.pending.quiescence {
                    Some(q) if q.exposed_hash == analysis.exposed_hash => {
                        q.painted_margin_since = painted_margin_since;
                        q.emitted_preview = emitted_preview;
                        q.frame_seq = inflight.frame_seq;
                        q.content_hash = analysis.content_hash;
                        q.frame_ns = inflight.frame_ns;
                        q.exposed_cells = Some(analysis.exposed_cells);
                        q.readback_slot = slot_info;
                        if captured.is_some() {
                            q.captured = captured;
                        }
                    }
                    _ => {
                        self.pending.quiescence = Some(PendingQuiescence {
                            painted_margin_since,
                            emitted_preview,
                            first_qpc_100ns: inflight.frame_qpc,
                            frame_seq: inflight.frame_seq,
                            content_hash: analysis.content_hash,
                            exposed_hash: analysis.exposed_hash,
                            dominant_bg: analysis.dominant_interior_bgra,
                            edge_bands: analysis.edge_bands,
                            interior_edge_density: analysis.interior_edge_density,
                            frame_ns: inflight.frame_ns,
                            client_paint_ms: paint_ms,
                            observed_transparent,
                            exposed_cells: Some(analysis.exposed_cells),
                            readback_slot: slot_info,
                            captured,
                        });
                    }
                }
                // The first covered capture may supply a preview. It never
                // enters the cache or authorizes handoff on its own.
                if needs_preview
                    && let Some(q) = &mut self.pending.quiescence
                    && let Some(frame) = q.captured.take()
                {
                    q.emitted_preview = true;
                    return PollResult::Provisional {
                        dominant_bg_bgra: q.dominant_bg,
                        edge_bands: q.edge_bands,
                        interior_edge_density: q.interior_edge_density,
                        content_hash: q.content_hash,
                        frame_ns: q.frame_ns,
                        frame_seq: q.frame_seq,
                        exposed_cells: q.exposed_cells,
                        readback_slot: q.readback_slot,
                        captured: Some(frame),
                    };
                }
                PollResult::Rejected(reason)
            }
            FrameVerdict::Valid => {
                self.pending.quiescence = None;
                let cached_preview = matches!(target.pair, PairCapture::Cached { .. });
                let captured = if needs_snapshot_copy
                    && exact_size
                    && !(cached_preview && provisional_only && !monitoring)
                {
                    ctx.copy_validated_snapshot(
                        shared,
                        target.generation,
                        target.window,
                        target.monitor_id,
                        inflight.frame_seq,
                        &inflight.texture,
                        inflight.valid_w,
                        inflight.valid_h,
                        inflight.frame_qpc,
                        SnapshotScale {
                            dpi_x: target.target_dpi,
                            hdr_white_level: target.hdr_white_level,
                        },
                        analysis.dominant_interior_bgra,
                        analysis.interior_edge_density,
                        (analysis.dark_cols, analysis.dark_rows),
                        analysis.content_hash,
                    )
                } else {
                    None
                };

                // While monitoring a ready/post-handoff window, a valid frame does not
                // revoke readiness; emit a fresh Provisional texture update if available.
                if monitoring {
                    return if captured.is_some() {
                        PollResult::Provisional {
                            dominant_bg_bgra: analysis.dominant_interior_bgra,
                            edge_bands: analysis.edge_bands,
                            interior_edge_density: analysis.interior_edge_density,
                            content_hash: analysis.content_hash,
                            frame_ns: inflight.frame_ns,
                            frame_seq: inflight.frame_seq,
                            exposed_cells: Some(analysis.exposed_cells),
                            readback_slot: slot_info,
                            captured,
                        }
                    } else {
                        PollResult::Pending
                    };
                }

                // Record pure client paint time (excluding policy dwell wait) on first valid frame.
                let first_valid_qpc = *self.first_valid_qpc_100ns.get_or_insert(inflight.frame_qpc);
                let origin_qpc = self.submitted_100ns.or(self.opened_qpc_100ns);
                let client_paint_ms = origin_qpc
                    .map(|sub| (first_valid_qpc.saturating_sub(sub).max(0) as f64) / 10_000.0);

                let dpi_changed = target.source_dpi != 0
                    && target.target_dpi != 0
                    && target.source_dpi != target.target_dpi;
                let large_change = (target.target_width - target.old_width).abs() > 300
                    || (target.target_height - target.old_height).abs() > 300;
                let content_changed = target
                    .previous_content_hash
                    .is_some_and(|prev| prev != analysis.content_hash);

                // Unified confirmation gate (Issue B): rapid reversals NEVER bypass mixed-DPI
                // stability checks, and unstable multi-stage clients never drop to 32 ms.
                let requirements = || {
                    let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                    compute_confirmation_requirements(
                        &prof,
                        target.pid,
                        target.adaptive_protection,
                        target.is_reversed_growth,
                        dpi_changed,
                        large_change,
                        large_change && target.is_shrink(),
                        target.was_uncloaked_resize,
                        self.saw_transient_resize,
                        self.saw_blank_pane,
                        content_changed,
                        false,
                    )
                };

                let new_confirmation = |captured| PendingConfirmation {
                    started_qpc_100ns: inflight.frame_qpc,
                    first_stable_qpc_100ns: inflight.frame_qpc,
                    frame_seq: inflight.frame_seq,
                    after_transient: self.saw_transient_resize,
                    content_changed,
                    peak: StructuralPeak::from_analysis(&analysis),
                    last_analysis: analysis,
                    saw_reflow_delta: false,
                    frame_ns: inflight.frame_ns,
                    client_paint_ms,
                    readback_slot: slot_info,
                    captured,
                };

                // Issue C guard: a newer valid-size frame is ALREADY queued behind this one!
                // Start or advance confirmation dwell so continuously
                // animating 60-120 Hz apps never starve confirmation dwell, and surface this
                // frame ONLY as a provisional GPU texture (NEVER authorizing handoff yet!).
                if provisional_only {
                    if let Some(existing) = &mut self.pending.confirmation {
                        if existing.peak.observe_growth(&analysis) {
                            existing.first_stable_qpc_100ns = inflight.frame_qpc;
                            existing.saw_reflow_delta = true;
                        }
                        existing.frame_seq = inflight.frame_seq;
                        existing.after_transient |= self.saw_transient_resize;
                        existing.last_analysis = analysis;
                        existing.frame_ns = inflight.frame_ns;
                        existing.readback_slot = slot_info;
                    } else if !target.cache_only {
                        let reqs = requirements();
                        if reqs.needs_reversal_guard || reqs.needs_stability_peak {
                            // Keep timing evidence only. The queued frame must validate
                            // before the sequencer can authorize a handoff.
                            self.pending.confirmation = Some(new_confirmation(None));
                        }
                    }
                    return PollResult::Provisional {
                        dominant_bg_bgra: analysis.dominant_interior_bgra,
                        edge_bands: analysis.edge_bands,
                        interior_edge_density: analysis.interior_edge_density,
                        content_hash: analysis.content_hash,
                        frame_ns: inflight.frame_ns,
                        frame_seq: inflight.frame_seq,
                        exposed_cells: Some(analysis.exposed_cells),
                        readback_slot: slot_info,
                        captured,
                    };
                }

                if target.cache_only {
                    return PollResult::Ready {
                        dominant_bg_bgra: analysis.dominant_interior_bgra,
                        edge_bands: analysis.edge_bands,
                        interior_edge_density: analysis.interior_edge_density,
                        content_hash: analysis.content_hash,
                        frame_ns: inflight.frame_ns,
                        capture_startup_us: self.startup_us,
                        saw_transient: false,
                        saw_blank_pane: false,
                        observed_transparent,
                        exposed_cells: Some(analysis.exposed_cells),
                        readback_slot: slot_info,
                        frame_seq: inflight.frame_seq,
                        newest_received_seq: self.sequencer.newest_received_seq(),
                        client_paint_ms,
                        reason: HandoffReason::ValidatedFrame,
                        captured,
                    };
                }

                let base_reqs = requirements();
                if base_reqs.needs_reversal_guard || base_reqs.needs_stability_peak {
                    let now_qpc = qpc_100ns().unwrap_or(inflight.frame_qpc);
                    if let Some(existing) = &mut self.pending.confirmation {
                        let grew_struct = if base_reqs.needs_stability_peak {
                            existing.peak.observe_growth(&analysis)
                        } else {
                            false
                        };
                        if grew_struct {
                            existing.first_stable_qpc_100ns = inflight.frame_qpc;
                            existing.saw_reflow_delta = true;
                        }
                        existing.frame_seq = inflight.frame_seq;
                        existing.after_transient |= self.saw_transient_resize;
                        existing.content_changed |= content_changed;
                        existing.last_analysis = analysis;
                        existing.frame_ns = inflight.frame_ns;
                        existing.readback_slot = slot_info;
                        if captured.is_some() {
                            existing.captured = captured;
                        }
                        let reqs = {
                            let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                            compute_confirmation_requirements(
                                &prof,
                                target.pid,
                                target.adaptive_protection,
                                target.is_reversed_growth,
                                dpi_changed,
                                large_change,
                                large_change && target.is_shrink(),
                                target.was_uncloaked_resize,
                                existing.after_transient,
                                self.saw_blank_pane,
                                existing.content_changed,
                                existing.saw_reflow_delta,
                            )
                        };
                        if existing.arrival_due(reqs, origin_qpc, now_qpc, grew_struct) {
                            let done = self.pending.confirmation.take().unwrap();
                            return PollResult::Ready {
                                dominant_bg_bgra: done.last_analysis.dominant_interior_bgra,
                                edge_bands: done.last_analysis.edge_bands,
                                interior_edge_density: done.last_analysis.interior_edge_density,
                                content_hash: done.last_analysis.content_hash,
                                frame_ns: done.frame_ns,
                                capture_startup_us: self.startup_us,
                                saw_transient: done.after_transient || self.saw_transient_resize,
                                saw_blank_pane: self.saw_blank_pane,
                                observed_transparent: done.last_analysis.unexposed_opaque_ratio
                                    < 0.90,
                                exposed_cells: Some(done.last_analysis.exposed_cells),
                                readback_slot: done.readback_slot,
                                frame_seq: done.frame_seq,
                                newest_received_seq: self.sequencer.newest_received_seq(),
                                client_paint_ms: done.client_paint_ms,
                                reason: HandoffReason::ValidatedFrame,
                                captured: done.captured,
                            };
                        }
                    } else {
                        // The snapshot is immutable. Each event gets its own token and
                        // COM reference without a second full-window GPU allocation and copy.
                        let provisional_copy = if !cached_preview
                            && !self.emitted_provisional_for_valid
                            && captured.is_some()
                        {
                            self.emitted_provisional_for_valid = true;
                            captured.clone()
                        } else {
                            None
                        };
                        self.pending.confirmation = Some(new_confirmation(captured));
                        if provisional_copy.is_some() {
                            return PollResult::Provisional {
                                dominant_bg_bgra: analysis.dominant_interior_bgra,
                                edge_bands: analysis.edge_bands,
                                interior_edge_density: analysis.interior_edge_density,
                                content_hash: analysis.content_hash,
                                frame_ns: inflight.frame_ns,
                                frame_seq: inflight.frame_seq,
                                exposed_cells: Some(analysis.exposed_cells),
                                readback_slot: slot_info,
                                captured: provisional_copy,
                            };
                        }
                    }
                    return PollResult::Rejected(if base_reqs.needs_reversal_guard {
                        RejectReason::AwaitingReversalGuard
                    } else {
                        RejectReason::AwaitingStabilityDwell
                    });
                }

                self.pending.confirmation = None;
                PollResult::Ready {
                    dominant_bg_bgra: analysis.dominant_interior_bgra,
                    edge_bands: analysis.edge_bands,
                    interior_edge_density: analysis.interior_edge_density,
                    content_hash: analysis.content_hash,
                    frame_ns: inflight.frame_ns,
                    capture_startup_us: self.startup_us,
                    saw_transient: self.saw_transient_resize,
                    saw_blank_pane: self.saw_blank_pane,
                    observed_transparent,
                    exposed_cells: Some(analysis.exposed_cells),
                    readback_slot: slot_info,
                    frame_seq: inflight.frame_seq,
                    newest_received_seq: self.sequencer.newest_received_seq(),
                    client_paint_ms,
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
        self.pending_frame = None;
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

impl Tracker {
    fn has_in_flight_readback(&self) -> bool {
        matches!(self, Self::Wgc(session) if session.in_flight.is_some())
    }

    fn has_frame_arrived_callback(&self) -> bool {
        matches!(self, Self::Wgc(session) if session.frame_arrived_token.is_some())
    }
}

#[derive(Copy, Clone, Debug)]
enum EntryPhase {
    /// Actively validating frames before first handoff authorization.
    Validating,
    /// `FrameReady` already emitted; continuing WGC observation until native handoff
    /// commits so a late blank/incomplete frame can immediately revoke readiness!
    MonitoringUntilHandoff {
        last_content_hash: u64,
        confirmed_via_quiescence: bool,
    },
    /// Native handoff already committed; briefly observing passively (zero UI events,
    /// never re-flashing overlays) to teach `AppRepaintProfiler` about late failures
    /// and optionally populate the resting-window destination cache after a timeout.
    PostHandoffWatch {
        until: Instant,
        confirmed_via_quiescence: bool,
        refresh_cache_on_valid: bool,
    },
}

impl EntryPhase {
    fn after_handoff(self, now: Instant) -> Self {
        let (confirmed_via_quiescence, refresh_cache_on_valid) = match self {
            Self::PostHandoffWatch { .. } => return self,
            Self::MonitoringUntilHandoff {
                confirmed_via_quiescence,
                ..
            } => (confirmed_via_quiescence, false),
            // A timeout can leave the settled destination uncached.
            Self::Validating => (false, true),
        };
        Self::PostHandoffWatch {
            until: now + Duration::from_millis(POST_HANDOFF_WATCH_MS),
            confirmed_via_quiescence,
            refresh_cache_on_valid,
        }
    }

    fn needs_snapshot_copy(self) -> bool {
        !matches!(
            self,
            Self::PostHandoffWatch {
                refresh_cache_on_valid: false,
                ..
            }
        )
    }
}

fn prepare_refresh(
    phase: &mut EntryPhase,
    next_cache_seq: &mut u64,
    shared: &CaptureShared,
    active_batch_seq: u64,
) -> Option<u64> {
    if let EntryPhase::PostHandoffWatch {
        refresh_cache_on_valid,
        ..
    } = phase
    {
        *refresh_cache_on_valid = false;
    }
    let cache_seq = *next_cache_seq;
    *next_cache_seq = cache_seq.wrapping_add(1).max(1);
    (!shared.shutdown.load(Ordering::Acquire) && is_current_batch(shared, active_batch_seq))
        .then_some(cache_seq)
}
struct ActiveEntry {
    target: CaptureTarget,
    started_at: Instant,
    phase: EntryPhase,
    tracker: Tracker,
}

fn frame_pool_bytes(size: SizeInt32, format: DirectXPixelFormat) -> u64 {
    let bpp = if format == DirectXPixelFormat::R16G16B16A16Float {
        8
    } else {
        4
    };
    // WGC allocates two buffers at the pool size, even for smaller content.
    size.Width as u64 * size.Height as u64 * bpp * 2
}

struct WarmPool {
    config: CapturePoolConfig,
    sessions: VecDeque<(Instant, ActiveEntry)>,
}

impl WarmPool {
    fn new(config: CapturePoolConfig) -> Self {
        Self {
            config,
            sessions: VecDeque::with_capacity(POOL_COUNT_LIMIT),
        }
    }

    fn set_config(&mut self, config: CapturePoolConfig) {
        self.config = config;
        while self.sessions.len() > self.config.max_warm_sessions.min(POOL_COUNT_LIMIT) {
            self.sessions.pop_front();
        }
        if self.config.warm_retention_ms == 0 {
            self.sessions.clear();
        }
    }

    fn park_until(&self, now: Instant) -> Option<Instant> {
        (self.config.warm_retention_ms > 0 && self.config.max_warm_sessions > 0)
            .then(|| now + Duration::from_millis(self.config.warm_retention_ms))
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
        session.pending_frame = None;
        session.pending.confirmation = None;
        session.pending.quiescence = None;
        session.listening.store(false, Ordering::Release);
        if target.cache_only {
            return;
        }
        let now = Instant::now();
        let Some(expiry) = self.park_until(now) else {
            return;
        };
        self.sessions
            .retain(|(_, entry)| entry.target.window != target.window);
        let bytes = frame_pool_bytes(session.pool_size, session.pool_format);
        if bytes > POOL_BYTE_LIMIT {
            // Allow a single oversized session (e.g. 4K HDR) so it still gets
            // warm reuse instead of cold-opening every transition, while
            // evicting all other parked sessions to keep memory bounded.
            if self.config.max_warm_sessions == 0 {
                return;
            }
            self.sessions.clear();
        } else if !make_room(
            &mut self.sessions,
            self.config.max_warm_sessions,
            bytes,
            |(_, entry)| match &entry.tracker {
                Tracker::Wgc(s) => frame_pool_bytes(s.pool_size, s.pool_format),
                Tracker::Fallback { .. } => 0,
            },
        ) {
            return;
        }
        self.sessions.push_back((
            expiry,
            ActiveEntry {
                target,
                started_at: now,
                phase: EntryPhase::Validating,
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

    fn expire(&mut self, now: Instant) -> bool {
        let mut expired = false;
        while self.next_expiry().is_some_and(|t| t <= now) {
            self.sessions.pop_front();
            expired = true;
        }
        expired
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

pub(super) fn run_capture_worker<F>(
    shared: Arc<CaptureShared>,
    origin: Instant,
    shared_gpu: Option<D3d11Context>,
    on_event: &mut F,
) where
    F: FnMut(CaptureEvent),
{
    if shared.shutdown.load(Ordering::Acquire) {
        return;
    }
    let _ro = RoInitGuard::init();
    let backend = Win32Backend::new();
    let mut capture_ctx_attempted = shared_gpu.is_some();
    let mut capture_ctx = if capture_ctx_attempted {
        CaptureContext::new(shared_gpu)
    } else {
        None
    };
    let init_cfg = shared
        .state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .config;

    let mut active_batch_seq = 0u64;
    let mut next_cache_seq = 1u64;
    let mut next_frame_token = 1u64;
    let mut prev_session_count = 0usize;
    let mut active: Vec<ActiveEntry> = Vec::new();
    let mut warm = WarmPool::new(init_cfg);
    let mut grid_buf = ResizeGridResult::default();
    let release_entry = |entry: &mut ActiveEntry, ctx: &mut Option<CaptureContext>| {
        if let (Tracker::Wgc(s), Some(c)) = (&mut entry.tracker, ctx.as_mut()) {
            s.release_in_flight(&mut c.validator);
            s.pending_frame = None;
        }
    };
    let store_validated_frame =
        |shared: &CaptureShared, token_gen: &mut u64, mut frame: ValidatedGpuFrame| -> u64 {
            let token = *token_gen;
            *token_gen = token.wrapping_add(1).max(1);
            frame.frame_token = token;
            if let Ok(mut frames) = shared.validated_frames.lock() {
                if frames.len() >= 16 {
                    frames.remove(0);
                }
                frames.push(frame);
            }
            token
        };

    loop {
        let expired_warm = warm.expire(Instant::now());
        let session_count = active.len() + warm.len();
        shared
            .active_sessions
            .store(session_count, Ordering::Release);
        let mut cleared_recycled = false;
        if session_count == 0 {
            let mut recycled = shared
                .recycled_textures
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !recycled.is_empty() {
                recycled.clear();
                cleared_recycled = true;
            }
        }
        if (expired_warm || cleared_recycled || session_count < prev_session_count)
            && let Some(ctx) = capture_ctx.as_ref()
        {
            ctx.d3d11.flush();
        }
        prev_session_count = session_count;

        let (next_batch, committed_handoffs) = {
            let mut guard = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            if active.is_empty()
                && guard.batch_seq == active_batch_seq
                && guard.handoff_committed.is_empty()
                && !shared.shutdown.load(Ordering::Acquire)
            {
                if let Some(expiry) = warm.next_expiry() {
                    let timeout = expiry.saturating_duration_since(Instant::now());
                    drop(shared.wake.wait_timeout(guard, timeout));
                } else {
                    drop(shared.wake.wait(guard));
                }
                continue;
            }
            if shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            let committed = std::mem::take(&mut guard.handoff_committed);
            let batch = if guard.batch_seq != active_batch_seq {
                active_batch_seq = guard.batch_seq;
                Some((
                    std::mem::take(&mut guard.targets),
                    std::mem::take(&mut guard.warm_targets),
                    std::mem::take(&mut guard.finish_active),
                    std::mem::take(&mut guard.replace_all),
                    std::mem::take(&mut guard.replace_monitors),
                    guard.submitted_100ns,
                    std::mem::take(&mut guard.invalidate),
                    std::mem::take(&mut guard.evict_windows),
                    guard.config,
                ))
            } else {
                None
            };
            (batch, committed)
        };

        // Process per-window handoff commit notifications without interrupting active
        // sibling probes in the same generation.
        for (gen_id, win, mon_id) in committed_handoffs {
            if let Some(idx) = active.iter().position(|e| {
                e.target.generation == gen_id
                    && e.target.window == win
                    && e.target.monitor_id == mon_id
                    && !matches!(e.phase, EntryPhase::PostHandoffWatch { .. })
            }) {
                let keep_post_watch = matches!(active[idx].tracker, Tracker::Wgc(_)) && {
                    let is_multi = shared
                        .profiler
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .is_multi_stage_app(active[idx].target.pid);
                    should_monitor_until_handoff(&active[idx].target, is_multi)
                };
                if keep_post_watch {
                    active[idx].phase = active[idx].phase.after_handoff(Instant::now());
                } else {
                    let done = active.swap_remove(idx);
                    if let Tracker::Wgc(s) = done.tracker {
                        warm.park(
                            done.target,
                            *s,
                            capture_ctx.as_mut().map(|c| &mut c.validator),
                        );
                    }
                }
            }
        }

        if let Some((
            new_targets,
            warm_targets,
            finish_active,
            replace_all,
            replace_monitors,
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
                let mut retained_post_watch = Vec::new();
                for mut leftover in std::mem::take(&mut active) {
                    if !leftover.target.cache_only && matches!(leftover.tracker, Tracker::Wgc(_)) {
                        leftover.phase = leftover.phase.after_handoff(Instant::now());
                        retained_post_watch.push(leftover);
                    } else if let Tracker::Wgc(s) = leftover.tracker {
                        warm.park(
                            leftover.target,
                            *s,
                            capture_ctx.as_mut().map(|c| &mut c.validator),
                        );
                    }
                }
                active = retained_post_watch;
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
            let has_live_validation = active.iter().any(|entry| {
                !entry.target.cache_only
                    && !matches!(entry.phase, EntryPhase::PostHandoffWatch { .. })
            });
            if !new_targets.is_empty() || invalidate {
                let mut previous = if !invalidate && !replace_all && !replace_monitors.is_empty() {
                    let mut kept = Vec::new();
                    let mut replaced = Vec::new();
                    for entry in std::mem::take(&mut active) {
                        if replace_monitors.contains(&entry.target.monitor_id) {
                            replaced.push(entry);
                        } else {
                            kept.push(entry);
                        }
                    }
                    active = kept;
                    replaced
                } else {
                    std::mem::take(&mut active)
                };
                for target in new_targets {
                    if shared.shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    if is_target_superseded(
                        &shared,
                        active_batch_seq,
                        target.monitor_id,
                        target.window,
                    ) {
                        continue;
                    }
                    if origin.elapsed().as_nanos() as u64 >= target.deadline_ns {
                        continue;
                    }
                    if !target.cache_only && target.pid != 0 {
                        shared
                            .profiler
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .set_client_engine_hint(target.pid, target.engine_hint);
                    }
                    if !capture_ctx_attempted {
                        capture_ctx = CaptureContext::new(None);
                        capture_ctx_attempted = true;
                    }
                    let tracker = capture_ctx
                        .as_mut()
                        .and_then(|ctx| {
                            let reused = warm
                                .take(&mut previous, &target)
                                .and_then(|s| s.retarget(ctx, &target, submitted));
                            reused.or_else(|| WgcSession::open(ctx, &target, submitted, &shared))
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
                        phase: EntryPhase::Validating,
                        tracker,
                    });
                }
                for leftover in previous {
                    if let Tracker::Wgc(s) = leftover.tracker {
                        warm.park(
                            leftover.target,
                            *s,
                            capture_ctx.as_mut().map(|c| &mut c.validator),
                        );
                    }
                }
            } else if !has_live_validation && !warm_targets.is_empty() {
                // Run resting-window cache warming even while `PostHandoffWatch` entries
                // are still passively observing (previously dropped on the floor!).
                for target in warm_targets {
                    if shared.shutdown.load(Ordering::Acquire)
                        || !is_current_batch(&shared, active_batch_seq)
                    {
                        break;
                    }
                    if origin.elapsed().as_nanos() as u64 >= target.deadline_ns {
                        continue;
                    }
                    if let Some(existing) = active.iter_mut().find(|entry| {
                        entry.target.window == target.window
                            && entry.target.content_epoch == target.content_epoch
                            && entry.target.hwnd == target.hwnd
                            && entry.target.monitor_id == target.monitor_id
                            && entry.target.target_dpi == target.target_dpi
                            && bounds_settled(
                                entry.target.target_width,
                                entry.target.target_height,
                                target.target_width,
                                target.target_height,
                            )
                    }) {
                        if let EntryPhase::PostHandoffWatch {
                            refresh_cache_on_valid,
                            ..
                        } = &mut existing.phase
                        {
                            *refresh_cache_on_valid = true;
                        }
                        continue;
                    }
                    if active.iter().any(|entry| {
                        entry.target.window == target.window && entry.target.hwnd != target.hwnd
                    }) {
                        continue;
                    }
                    if !capture_ctx_attempted {
                        capture_ctx = CaptureContext::new(None);
                        capture_ctx_attempted = true;
                    }
                    if let Some(session) = capture_ctx.as_mut().and_then(|ctx| {
                        warm.take(&mut active, &target)
                            .and_then(|s| s.retarget(ctx, &target, None))
                            .or_else(|| WgcSession::open(ctx, &target, None, &shared))
                    }) {
                        active.push(ActiveEntry {
                            target,
                            started_at: Instant::now(),
                            phase: EntryPhase::Validating,
                            tracker: Tracker::Wgc(Box::new(session)),
                        });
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
            let phase = active[i].phase;
            match phase {
                EntryPhase::PostHandoffWatch {
                    until,
                    refresh_cache_on_valid,
                    ..
                } => {
                    if Instant::now() >= until {
                        let expired = active.swap_remove(i);
                        if let Tracker::Wgc(mut s) = expired.tracker {
                            // A static page may send no new frame after pool
                            // recreation. Open a fresh idle capture for the
                            // requested layout and validate it independently.
                            if refresh_cache_on_valid
                                && let Some(target) = expired.target.resting_after_reshape(now_ns)
                                && let Some(ctx) = capture_ctx.as_mut()
                                && let Some(session) = WgcSession::open(ctx, &target, None, &shared)
                            {
                                s.release_in_flight(&mut ctx.validator);
                                active.push(ActiveEntry {
                                    target,
                                    started_at: Instant::now(),
                                    phase: EntryPhase::Validating,
                                    tracker: Tracker::Wgc(Box::new(session)),
                                });
                                continue;
                            }
                            // If the window stayed completely clean through the entire
                            // post-handoff watch without emitting a new static frame, promote
                            // its already-validated pre-timeout snapshot into the cache.
                            if refresh_cache_on_valid
                                && let Some(conf) = s.pending.confirmation.take()
                                && let Some(mut frame) = conf.captured
                            {
                                let (w, h) = (frame.width, frame.height);
                                let cache_seq = next_cache_seq;
                                next_cache_seq = next_cache_seq.wrapping_add(1).max(1);
                                frame.generation = 0;
                                frame.frame_seq = cache_seq;
                                let t = expired.target;
                                if !shared.shutdown.load(Ordering::Acquire)
                                    && is_current_batch(&shared, active_batch_seq)
                                {
                                    let frame_token = store_validated_frame(
                                        &shared,
                                        &mut next_frame_token,
                                        frame,
                                    );
                                    on_event(CaptureEvent::CacheSnapshotReady {
                                        window: t.window,
                                        content_epoch: t.content_epoch,
                                        hwnd: t.hwnd,
                                        pid: t.pid,
                                        monitor_id: t.monitor_id,
                                        dpi_x: t.target_dpi,
                                        width: w,
                                        height: h,
                                        frame_seq: cache_seq,
                                        frame_token,
                                        dominant_bg_bgra: conf.last_analysis.dominant_interior_bgra,
                                        edge_bands: conf.last_analysis.edge_bands,
                                        interior_edge_density: conf
                                            .last_analysis
                                            .interior_edge_density,
                                        content_hash: conf.last_analysis.content_hash,
                                    });
                                }
                            }
                            warm.park(
                                expired.target,
                                *s,
                                capture_ctx.as_mut().map(|c| &mut c.validator),
                            );
                        }
                        continue;
                    }
                    if now_ns < active[i].target.not_before_ns {
                        i += 1;
                        continue;
                    }
                }
                EntryPhase::MonitoringUntilHandoff { .. } => {
                    // Keep monitoring active through any sibling/pair reveal tail,
                    // with a bounded fallback if a handoff notification is lost.
                    if now_ns >= active[i].target.effective_monitor_deadline_ns() {
                        let expired = active.swap_remove(i);
                        if let Tracker::Wgc(s) = expired.tracker {
                            warm.park(
                                expired.target,
                                *s,
                                capture_ctx.as_mut().map(|c| &mut c.validator),
                            );
                        }
                        continue;
                    }
                }
                EntryPhase::Validating => {
                    if now_ns >= active[i].target.deadline_ns {
                        if !active[i].target.cache_only
                            && matches!(active[i].tracker, Tracker::Wgc(_))
                        {
                            // Keep the WGC session briefly in passive PostHandoffWatch so
                            // late failures teach the profiler and settled frames still cache.
                            active[i].phase = phase.after_handoff(Instant::now());
                            i += 1;
                            continue;
                        }
                        let expired = active.swap_remove(i);
                        if let Tracker::Wgc(mut s) = expired.tracker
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
                }
            }

            let target = active[i].target;
            let elapsed_ms = active[i].started_at.elapsed().as_secs_f64() * 1e3;
            let (monitoring, confirmed_via_quiescence) = match phase {
                EntryPhase::Validating => (false, false),
                EntryPhase::MonitoringUntilHandoff {
                    confirmed_via_quiescence,
                    ..
                }
                | EntryPhase::PostHandoffWatch {
                    confirmed_via_quiescence,
                    ..
                } => (true, confirmed_via_quiescence),
            };
            let result = match &mut active[i].tracker {
                Tracker::Wgc(session) => match capture_ctx.as_mut() {
                    Some(ctx) => session.poll(
                        ctx,
                        &target,
                        origin,
                        &shared,
                        &mut grid_buf,
                        monitoring,
                        confirmed_via_quiescence,
                        phase.needs_snapshot_copy(),
                    ),
                    None => PollResult::Pending,
                },
                Tracker::Fallback { ticks_remaining } => match ticks_remaining {
                    Some(rem) => {
                        *rem = rem.saturating_sub(1);
                        if *rem == 0 {
                            PollResult::Ready {
                                dominant_bg_bgra: None,
                                edge_bands: None,
                                interior_edge_density: 0.0,
                                content_hash: 0,
                                frame_ns: None,
                                capture_startup_us: None,
                                saw_transient: false,
                                saw_blank_pane: false,
                                observed_transparent: false,
                                exposed_cells: None,
                                readback_slot: None,
                                frame_seq: 0,
                                newest_received_seq: 0,
                                client_paint_ms: None,
                                reason: HandoffReason::BoundsFallback,
                                captured: None,
                            }
                        } else {
                            PollResult::Pending
                        }
                    }
                    None => {
                        if fallback_bounds_ready(
                            &backend,
                            target.hwnd,
                            target.target_width,
                            target.target_height,
                        ) {
                            *ticks_remaining = Some(2);
                        }
                        PollResult::Pending
                    }
                },
            };

            match result {
                PollResult::Rejected(reason) => {
                    if matches!(phase, EntryPhase::Validating)
                        && !target.cache_only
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
                PollResult::Provisional {
                    dominant_bg_bgra,
                    edge_bands,
                    interior_edge_density,
                    content_hash,
                    frame_ns,
                    frame_seq,
                    exposed_cells,
                    readback_slot,
                    captured,
                } => {
                    match phase {
                        EntryPhase::PostHandoffWatch {
                            refresh_cache_on_valid: true,
                            ..
                        } => {
                            // Passively populate resting destination cache after a timeout
                            // using the already-open WGC session (zero UI events / zero flash).
                            if let Some(mut frame) = captured {
                                let (w, h) = (frame.width, frame.height);
                                if let Some(cache_seq) = prepare_refresh(
                                    &mut active[i].phase,
                                    &mut next_cache_seq,
                                    &shared,
                                    active_batch_seq,
                                ) {
                                    frame.generation = 0;
                                    frame.frame_seq = cache_seq;
                                    let frame_token = store_validated_frame(
                                        &shared,
                                        &mut next_frame_token,
                                        frame,
                                    );
                                    on_event(CaptureEvent::CacheSnapshotReady {
                                        window: target.window,
                                        content_epoch: target.content_epoch,
                                        hwnd: target.hwnd,
                                        pid: target.pid,
                                        monitor_id: target.monitor_id,
                                        dpi_x: target.target_dpi,
                                        width: w,
                                        height: h,
                                        frame_seq: cache_seq,
                                        frame_token,
                                        dominant_bg_bgra,
                                        edge_bands,
                                        interior_edge_density,
                                        content_hash,
                                    });
                                }
                            }
                        }
                        EntryPhase::PostHandoffWatch { .. } => {}
                        _ if !target.cache_only => {
                            let should_emit = match phase {
                                EntryPhase::MonitoringUntilHandoff {
                                    last_content_hash, ..
                                } => content_hash != last_content_hash,
                                _ => true,
                            };
                            if should_emit {
                                if let EntryPhase::MonitoringUntilHandoff {
                                    last_content_hash,
                                    ..
                                } = &mut active[i].phase
                                {
                                    *last_content_hash = content_hash;
                                }
                                if !shared.shutdown.load(Ordering::Acquire)
                                    && is_current_batch(&shared, active_batch_seq)
                                {
                                    let frame_token = captured.map_or(0, |frame| {
                                        store_validated_frame(&shared, &mut next_frame_token, frame)
                                    });
                                    on_event(CaptureEvent::ProvisionalFrame {
                                        generation: target.generation,
                                        window: target.window,
                                        monitor_id: target.monitor_id,
                                        dominant_bg_bgra,
                                        edge_bands,
                                        interior_edge_density,
                                        content_hash,
                                        frame_ns,
                                        frame_seq,
                                        frame_token,
                                        exposed_cells,
                                        readback_slot,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                PollResult::Revoked { frame_seq, reason } => match phase {
                    EntryPhase::MonitoringUntilHandoff { .. } => {
                        active[i].phase = EntryPhase::Validating;
                        if !target.cache_only
                            && !shared.shutdown.load(Ordering::Acquire)
                            && is_current_batch(&shared, active_batch_seq)
                        {
                            on_event(CaptureEvent::ReadinessRevoked {
                                generation: target.generation,
                                window: target.window,
                                monitor_id: target.monitor_id,
                                frame_seq,
                                reason,
                            });
                        }
                        i += 1;
                    }
                    EntryPhase::PostHandoffWatch {
                        until,
                        refresh_cache_on_valid,
                        ..
                    } => {
                        // A late rejection must never re-flash the overlay.
                        if target.pid != 0 {
                            shared
                                .profiler
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .record_post_handoff_failure(target.pid, target.category);
                        }
                        if refresh_cache_on_valid && target.resting_after_reshape(now_ns).is_some()
                        {
                            // An idle request may have joined this watch. Discard
                            // the bad image, then revalidate from scratch once
                            // the original watch expires. Never reuse the rejection.
                            active[i].target.not_before_ns = now_ns.saturating_add(
                                until.saturating_duration_since(Instant::now()).as_nanos() as u64,
                            );
                            i += 1;
                            continue;
                        }
                        let done = active.swap_remove(i);
                        if let Tracker::Wgc(s) = done.tracker {
                            warm.park(target, *s, capture_ctx.as_mut().map(|c| &mut c.validator));
                        }
                    }
                    EntryPhase::Validating => {
                        i += 1;
                    }
                },
                PollResult::Ready {
                    dominant_bg_bgra,
                    edge_bands,
                    interior_edge_density,
                    content_hash,
                    frame_ns,
                    capture_startup_us,
                    saw_transient,
                    saw_blank_pane,
                    observed_transparent,
                    exposed_cells,
                    readback_slot,
                    frame_seq,
                    newest_received_seq,
                    client_paint_ms,
                    reason,
                    captured,
                } => {
                    // Only feed genuine pixel-exposing or DPI-changing repaints into
                    // AppRepaintProfiler â€” using measured client paint latency separate
                    // from policy dwell wait!
                    let measured_repaint = target.target_width > target.old_width
                        || target.target_height > target.old_height
                        || (target.source_dpi != 0
                            && target.target_dpi != 0
                            && target.source_dpi != target.target_dpi);
                    let is_multi_stage = if !target.cache_only
                        && target.pid != 0
                        && reason != HandoffReason::BoundsFallback
                        && measured_repaint
                    {
                        let mut prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                        let sample_ms = client_paint_ms.unwrap_or(elapsed_ms);
                        prof.record_paint_sample(
                            target.pid,
                            target.category,
                            sample_ms,
                            interior_edge_density,
                            saw_transient,
                            saw_blank_pane,
                            observed_transparent,
                        );
                        prof.is_multi_stage_app(target.pid)
                    } else {
                        shared
                            .profiler
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .is_multi_stage_app(target.pid)
                    };

                    if shared.shutdown.load(Ordering::Acquire)
                        || !is_current_batch(&shared, active_batch_seq)
                    {
                        // A concurrent batch change (such as evicting a closed sibling window)
                        // bumped `batch_seq` while polling this entry. Leave this entry in
                        // `Validating` rather than advancing it to monitoring/parked without
                        // delivering `FrameReady` to the UI.
                        superseded = true;
                        break;
                    }

                    if target.cache_only {
                        if let Some(mut frame) = captured {
                            let (width, height) = (frame.width, frame.height);
                            let cache_seq = next_cache_seq;
                            next_cache_seq = next_cache_seq.wrapping_add(1).max(1);
                            frame.generation = 0;
                            frame.frame_seq = cache_seq;
                            let frame_token =
                                store_validated_frame(&shared, &mut next_frame_token, frame);
                            on_event(CaptureEvent::CacheSnapshotReady {
                                window: target.window,
                                content_epoch: target.content_epoch,
                                hwnd: target.hwnd,
                                pid: target.pid,
                                monitor_id: target.monitor_id,
                                dpi_x: target.target_dpi,
                                width,
                                height,
                                frame_seq: cache_seq,
                                frame_token,
                                dominant_bg_bgra,
                                edge_bands,
                                interior_edge_density,
                                content_hash,
                            });
                        }
                    } else {
                        let frame_token = captured.map_or(0, |frame| {
                            store_validated_frame(&shared, &mut next_frame_token, frame)
                        });
                        on_event(CaptureEvent::FrameReady {
                            generation: target.generation,
                            window: target.window,
                            monitor_id: target.monitor_id,
                            dominant_bg_bgra,
                            edge_bands,
                            interior_edge_density,
                            content_hash,
                            frame_ns,
                            capture_startup_us,
                            saw_transient,
                            exposed_cells,
                            readback_slot,
                            frame_seq,
                            frame_token,
                            newest_received_seq,
                            client_paint_ms,
                            reason,
                        });
                    }

                    // Issue D: For high-risk targets (Chromium/Electron, multi-stage,
                    // reversals, mixed-DPI, reshapes, workspace restores), keep WGC
                    // observing until native handoff commits so any late incomplete
                    // frame immediately revokes readiness instead of sneaking past!
                    let keep_monitoring = !target.cache_only
                        && reason != HandoffReason::BoundsFallback
                        && matches!(active[i].tracker, Tracker::Wgc(_))
                        && should_monitor_until_handoff(&target, is_multi_stage);
                    if keep_monitoring {
                        active[i].phase = EntryPhase::MonitoringUntilHandoff {
                            last_content_hash: content_hash,
                            confirmed_via_quiescence: reason == HandoffReason::StaticQuiescence,
                        };
                        i += 1;
                    } else {
                        let mut done = active.swap_remove(i);
                        if target.cache_only {
                            release_entry(&mut done, &mut capture_ctx);
                        } else if let Tracker::Wgc(s) = done.tracker {
                            warm.park(target, *s, capture_ctx.as_mut().map(|c| &mut c.validator));
                        }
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
            let has_inflight = active
                .iter()
                .any(|entry| entry.tracker.has_in_flight_readback());
            let wait_dur = if has_inflight {
                Duration::from_millis(1)
            } else if active.iter().all(|entry| {
                matches!(entry.phase, EntryPhase::PostHandoffWatch { .. })
                    && entry.tracker.has_frame_arrived_callback()
            }) {
                let now = Instant::now();
                let earliest = active
                    .iter()
                    .filter_map(|entry| match entry.phase {
                        EntryPhase::PostHandoffWatch { until, .. } => Some(until),
                        _ => None,
                    })
                    .chain(warm.next_expiry())
                    .min();
                earliest.map_or(Duration::from_millis(PROBE_ACTIVE_WAIT_MS), |until| {
                    until.saturating_duration_since(now)
                })
            } else {
                Duration::from_millis(PROBE_ACTIVE_WAIT_MS)
            };
            if !wait_dur.is_zero() {
                let guard = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                if guard.batch_seq == active_batch_seq
                    && guard.handoff_committed.is_empty()
                    && !shared.shutdown.load(Ordering::Acquire)
                    && !shared.frame_signal.swap(false, Ordering::AcqRel)
                {
                    let _ = shared.wake.wait_timeout(guard, wait_dur);
                }
            }
        }
    }

    for entry in &mut active {
        release_entry(entry, &mut capture_ctx);
    }
    active.clear();
    shared.active_sessions.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod pool_tests {
    use super::super::{AppRepaintProfiler, AtomicUsize, Condvar, Mutex, WorkerCommandState};
    use super::*;

    #[test]
    fn timer_and_arrival_confirm_identical_evidence_at_the_same_deadline() {
        let conf = stable_candidate();
        let reqs = super::super::ConfirmationRequirements {
            needs_reversal_guard: true,
            needs_stability_peak: true,
            min_elapsed_100ns: 380,
            dwell_100ns: 115,
            max_hold_100ns: 460,
        };
        for (origin, now, expected) in [
            (Some(0), 379, false),
            (Some(0), 380, true),
            (None, 314, false),
            (None, 315, true),
            (Some(200), 560, false),
        ] {
            assert_eq!(conf.timer_due(reqs, origin, now), expected);
            assert_eq!(conf.arrival_due(reqs, origin, now, false), expected);
        }
        assert!(!conf.arrival_due(reqs, Some(0), 380, true));
        assert!(conf.arrival_due(reqs, Some(0), 560, true));
    }

    fn stable_candidate() -> PendingConfirmation {
        let analysis = analyze_resize_grid(&ResizeGridResult::default(), 100, 100, 200, 100);
        PendingConfirmation {
            started_qpc_100ns: 100,
            first_stable_qpc_100ns: 200,
            frame_seq: 1,
            after_transient: true,
            content_changed: true,
            last_analysis: analysis,
            peak: StructuralPeak::from_analysis(&analysis),
            saw_reflow_delta: false,
            frame_ns: Some(20000),
            client_paint_ms: Some(0.01),
            readback_slot: Some((1, 2)),
            captured: None,
        }
    }

    #[test]
    fn invalidation_during_stability_dwell_discards_the_candidate() {
        let mut seq = FrameSequencer::default();
        let frame = seq.on_frame_received(false);
        seq.mark_submitted(frame);
        seq.on_validation_completed(frame);
        let mut pending = PendingCandidates {
            confirmation: Some(stable_candidate()),
            ..Default::default()
        };
        assert!(seq.is_quiescent_with_latest(frame, false));
        seq.on_external_invalidation();
        pending.invalidate();
        assert!(!seq.is_quiescent_with_latest(frame, false));
        assert!(pending.confirmation.is_none());
    }

    #[test]
    fn batch_replaced_immediately_before_cache_publication_consumes_refresh_without_publishing() {
        let shared = Arc::new(CaptureShared {
            state: Mutex::new(WorkerCommandState {
                batch_seq: 1,
                ..Default::default()
            }),
            wake: Condvar::new(),
            frame_signal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            active_sessions: AtomicUsize::new(0),
            profiler: Mutex::new(AppRepaintProfiler::default()),
            recycled_textures: Mutex::default(),
            validated_frames: Mutex::new(Vec::new()),
        });

        let mut phase = EntryPhase::Validating.after_handoff(Instant::now());
        let mut next = 1;
        assert!(phase.needs_snapshot_copy());
        shared.state.lock().unwrap().batch_seq = 2;
        assert_eq!(prepare_refresh(&mut phase, &mut next, &shared, 1), None);
        assert!(!phase.needs_snapshot_copy());
        assert_eq!(next, 2);
        assert!(shared.validated_frames.lock().unwrap().is_empty());
    }

    #[test]
    fn warm_pool_limits_two_buffers_and_evicts_oldest_first() {
        let size = SizeInt32 {
            Width: 2048,
            Height: 1024,
        };
        let sdr = frame_pool_bytes(size, DirectXPixelFormat::B8G8R8A8UIntNormalized);
        let hdr = frame_pool_bytes(size, DirectXPixelFormat::R16G16B16A16Float);
        assert_eq!(sdr, 16 * 1024 * 1024);
        assert_eq!(hdr, 2 * sdr);
        let mut queue = VecDeque::from([sdr, hdr]);
        assert!(make_room(&mut queue, 8, hdr, |n| *n));
        assert_eq!(queue, [hdr]);
        assert!(make_room(&mut queue, 8, hdr + 1, |n| *n));
        assert!(queue.is_empty());
        queue.extend([sdr, sdr]);
        assert!(!make_room(&mut queue, 8, POOL_BYTE_LIMIT + 1, |n| *n));
        assert_eq!(queue.len(), 2);
        assert!(make_room(&mut queue, 8, sdr, |n| *n));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn zero_retention_preserves_post_handoff_watch_and_copy_policy() {
        let warm = WarmPool::new(CapturePoolConfig {
            warm_retention_ms: 0,
            ..Default::default()
        });
        let now = Instant::now();
        let watching = EntryPhase::MonitoringUntilHandoff {
            last_content_hash: 1,
            confirmed_via_quiescence: true,
        };
        assert!(watching.needs_snapshot_copy());
        let passive = watching.after_handoff(now);
        assert!(!passive.needs_snapshot_copy());
        assert!(
            matches!(passive.after_handoff(now + Duration::from_millis(25)),
            EntryPhase::PostHandoffWatch { until, confirmed_via_quiescence: true, .. }
            if until == now + Duration::from_millis(350))
        );
        let timeout = EntryPhase::Validating.after_handoff(now);
        assert!(timeout.needs_snapshot_copy());
        assert!(matches!(timeout, EntryPhase::PostHandoffWatch { until, .. }
            if until == now + Duration::from_millis(350)));
        assert!(warm.park_until(now + Duration::from_millis(350)).is_none());
        assert_eq!(
            WarmPool::new(CapturePoolConfig::default()).park_until(now),
            Some(now + Duration::from_secs(3))
        );
    }
}

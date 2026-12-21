//! Own the active probes and warm pool on the capture thread.
use super::{
    CaptureContext, CaptureEvent, CapturePoolConfig, CaptureShared, CaptureTarget, HandoffReason,
    POOL_BYTE_LIMIT, POOL_COUNT_LIMIT, POST_HANDOFF_WATCH_MS, PROBE_ACTIVE_WAIT_MS,
    ValidatedGpuFrame, WgcSession,
    confirm::{Frame, PollResult},
    make_room, should_monitor_until_handoff,
};
use crate::layout::WindowId;
use crate::render::{
    compositor::validation::{GpuGridValidator, ResizeGridResult},
    d3d11::D3d11Context,
    win_capture::{RoInitGuard, bounds_settled, fallback_bounds_ready},
};
use crate::win32::Win32Backend;
use std::collections::VecDeque;
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};
use windows::Graphics::{DirectX::DirectXPixelFormat, SizeInt32};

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

pub(super) enum Tracker {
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
pub(super) enum EntryPhase {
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
    pub(super) fn confirmed_via_quiescence(self) -> bool {
        match self {
            Self::Validating => false,
            Self::MonitoringUntilHandoff {
                confirmed_via_quiescence,
                ..
            }
            | Self::PostHandoffWatch {
                confirmed_via_quiescence,
                ..
            } => confirmed_via_quiescence,
        }
    }

    pub(super) fn after_handoff(self, now: Instant) -> Self {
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

    pub(super) fn needs_snapshot_copy(self) -> bool {
        !matches!(
            self,
            Self::PostHandoffWatch {
                refresh_cache_on_valid: false,
                ..
            }
        )
    }
}

pub(super) struct ActiveEntry {
    pub(super) target: CaptureTarget,
    pub(super) started_at: Instant,
    pub(super) phase: EntryPhase,
    pub(super) tracker: Tracker,
}

pub(super) fn frame_pool_bytes(size: SizeInt32, format: DirectXPixelFormat) -> u64 {
    let bpp = if format == DirectXPixelFormat::R16G16B16A16Float {
        8
    } else {
        4
    };
    // WGC allocates two buffers at the pool size, even for smaller content.
    size.Width as u64 * size.Height as u64 * bpp * 2
}

pub(super) struct WarmPool {
    config: CapturePoolConfig,
    sessions: VecDeque<(Instant, ActiveEntry)>,
}

impl WarmPool {
    pub(super) fn new(config: CapturePoolConfig) -> Self {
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

    pub(super) fn park_until(&self, now: Instant) -> Option<Instant> {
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
        session.paint = Default::default();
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

    Worker::new(shared, origin, shared_gpu, on_event).run();
}

enum Step {
    Next,
    Removed,
    Superseded,
}

enum CacheSource {
    Watch,
    Ready,
}

pub(super) struct Worker<'a, F> {
    shared: Arc<CaptureShared>,
    origin: Instant,
    on_event: &'a mut F,
    pub(super) active_batch_seq: u64,
    pub(super) next_cache_seq: u64,
    next_frame_token: u64,
    prev_session_count: usize,
    grid_buf: ResizeGridResult,
    warm: WarmPool,
    pub(super) active: Vec<ActiveEntry>,
    capture_ctx: Option<CaptureContext>,
    capture_ctx_attempted: bool,
    backend: Win32Backend,
}

impl<'a, F: FnMut(CaptureEvent)> Worker<'a, F> {
    pub(super) fn new(
        shared: Arc<CaptureShared>,
        origin: Instant,
        shared_gpu: Option<D3d11Context>,
        on_event: &'a mut F,
    ) -> Self {
        let backend = Win32Backend::new();
        let capture_ctx_attempted = shared_gpu.is_some();
        let capture_ctx = if capture_ctx_attempted {
            CaptureContext::new(shared_gpu)
        } else {
            None
        };
        let init_cfg = shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .config;

        Self {
            shared,
            origin,
            on_event,
            active_batch_seq: 0,
            next_cache_seq: 1,
            next_frame_token: 1,
            prev_session_count: 0,
            grid_buf: ResizeGridResult::default(),
            warm: WarmPool::new(init_cfg),
            active: Vec::new(),
            capture_ctx,
            capture_ctx_attempted,
            backend,
        }
    }

    fn current(&self) -> bool {
        !self.shared.shutdown.load(Ordering::Acquire)
            && is_current_batch(&self.shared, self.active_batch_seq)
    }

    fn run(&mut self) {
        loop {
            self.maintain_pool();
            let (next_batch, committed_handoffs) = {
                let mut guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                if self.active.is_empty()
                    && guard.batch_seq == self.active_batch_seq
                    && guard.handoff_committed.is_empty()
                    && !self.shared.shutdown.load(Ordering::Acquire)
                {
                    if let Some(expiry) = self.warm.next_expiry() {
                        let timeout = expiry.saturating_duration_since(Instant::now());
                        drop(self.shared.wake.wait_timeout(guard, timeout));
                    } else {
                        drop(self.shared.wake.wait(guard));
                    }
                    continue;
                }
                if self.shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
                let committed = std::mem::take(&mut guard.handoff_committed);
                let batch = if guard.batch_seq != self.active_batch_seq {
                    self.active_batch_seq = guard.batch_seq;
                    Some(super::WorkerCommandState {
                        targets: std::mem::take(&mut guard.targets),
                        warm_targets: std::mem::take(&mut guard.warm_targets),
                        finish_active: std::mem::take(&mut guard.finish_active),
                        replace_all: std::mem::take(&mut guard.replace_all),
                        replace_monitors: std::mem::take(&mut guard.replace_monitors),
                        submitted_100ns: guard.submitted_100ns,
                        invalidate: std::mem::take(&mut guard.invalidate),
                        evict_windows: std::mem::take(&mut guard.evict_windows),
                        config: guard.config,
                        ..Default::default()
                    })
                } else {
                    None
                };
                (batch, committed)
            };

            for (generation, window, monitor_id) in committed_handoffs {
                self.commit_handoff(generation, window, monitor_id);
            }
            if let Some(batch) = next_batch {
                self.apply_batch(batch);
                if self.active.is_empty() {
                    continue;
                }
            }
            self.shared.frame_signal.store(false, Ordering::Release);
            let mut i = 0;
            while i < self.active.len() {
                if !self.current() {
                    break;
                }
                let now_ns = self.origin.elapsed().as_nanos() as u64;
                let step = match self.expire_entry(i, now_ns) {
                    Some(step) => step,
                    None => self.poll_entry(i, now_ns),
                };
                match step {
                    Step::Next => i += 1,
                    Step::Removed => {}
                    Step::Superseded => break,
                }
            }
            if i == self.active.len() && !self.shared.shutdown.load(Ordering::Acquire) {
                self.wait_for_frames();
            }
        }
        for entry in &mut self.active {
            entry.release(&mut self.capture_ctx);
        }
        self.active.clear();
        self.shared.active_sessions.store(0, Ordering::Relaxed);
    }

    fn maintain_pool(&mut self) {
        let expired_warm = self.warm.expire(Instant::now());
        let session_count = self.active.len() + self.warm.len();
        self.shared
            .active_sessions
            .store(session_count, Ordering::Release);
        let mut cleared_recycled = false;
        if session_count == 0 {
            let mut recycled = self
                .shared
                .recycled_textures
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !recycled.is_empty() {
                recycled.clear();
                cleared_recycled = true;
            }
        }
        if (expired_warm || cleared_recycled || session_count < self.prev_session_count)
            && let Some(ctx) = self.capture_ctx.as_ref()
        {
            ctx.d3d11.flush();
        }
        self.prev_session_count = session_count;
    }

    fn wait_for_frames(&self) {
        if !self.active.is_empty() && !self.shared.shutdown.load(Ordering::Acquire) {
            let has_inflight = self
                .active
                .iter()
                .any(|entry| entry.tracker.has_in_flight_readback());
            let wait_dur = if has_inflight {
                Duration::from_millis(1)
            } else if self.active.iter().all(|entry| {
                matches!(entry.phase, EntryPhase::PostHandoffWatch { .. })
                    && entry.tracker.has_frame_arrived_callback()
            }) {
                let now = Instant::now();
                let earliest = self
                    .active
                    .iter()
                    .filter_map(|entry| match entry.phase {
                        EntryPhase::PostHandoffWatch { until, .. } => Some(until),
                        _ => None,
                    })
                    .chain(self.warm.next_expiry())
                    .min();
                earliest.map_or(Duration::from_millis(PROBE_ACTIVE_WAIT_MS), |until| {
                    until.saturating_duration_since(now)
                })
            } else {
                Duration::from_millis(PROBE_ACTIVE_WAIT_MS)
            };
            if !wait_dur.is_zero() {
                let guard = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                if guard.batch_seq == self.active_batch_seq
                    && guard.handoff_committed.is_empty()
                    && !self.shared.shutdown.load(Ordering::Acquire)
                    && !self.shared.frame_signal.swap(false, Ordering::AcqRel)
                {
                    let _ = self.shared.wake.wait_timeout(guard, wait_dur);
                }
            }
        }
    }

    fn park(&mut self, entry: ActiveEntry) {
        if let Tracker::Wgc(s) = entry.tracker {
            self.warm.park(
                entry.target,
                *s,
                self.capture_ctx.as_mut().map(|c| &mut c.validator),
            );
        }
    }

    fn commit_handoff(&mut self, gen_id: u64, win: WindowId, mon_id: u32) {
        if let Some(idx) = self.active.iter().position(|e| {
            e.target.generation == gen_id
                && e.target.window == win
                && e.target.monitor_id == mon_id
                && !matches!(e.phase, EntryPhase::PostHandoffWatch { .. })
        }) {
            let keep_post_watch = matches!(self.active[idx].tracker, Tracker::Wgc(_)) && {
                let is_multi = self
                    .shared
                    .profiler
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .is_multi_stage_app(self.active[idx].target.pid);
                should_monitor_until_handoff(&self.active[idx].target, is_multi)
            };
            if keep_post_watch {
                self.active[idx].phase = self.active[idx].phase.after_handoff(Instant::now());
            } else {
                let done = self.active.swap_remove(idx);

                self.park(done);
            }
        }
    }

    fn ensure_context(&mut self) {
        if !self.capture_ctx_attempted {
            self.capture_ctx = CaptureContext::new(None);
            self.capture_ctx_attempted = true;
        }
    }

    fn apply_batch(&mut self, batch: super::WorkerCommandState) {
        let super::WorkerCommandState {
            targets: new_targets,
            warm_targets,
            finish_active,
            replace_all,
            replace_monitors,
            submitted_100ns: submitted,
            invalidate,
            evict_windows: evict_wins,
            config: cfg,
            ..
        } = batch;
        self.warm.set_config(cfg);
        if invalidate {
            for entry in &mut self.active {
                entry.release(&mut self.capture_ctx);
            }
            self.active.clear();
            self.warm = WarmPool::new(cfg);
            if let Ok(mut frames) = self.shared.validated_frames.lock() {
                frames.clear();
            }
        } else if finish_active {
            let mut retained_post_watch = Vec::new();
            for mut leftover in std::mem::take(&mut self.active) {
                if !leftover.target.cache_only && matches!(leftover.tracker, Tracker::Wgc(_)) {
                    leftover.phase = leftover.phase.after_handoff(Instant::now());
                    retained_post_watch.push(leftover);
                } else if let Tracker::Wgc(s) = leftover.tracker {
                    self.warm.park(
                        leftover.target,
                        *s,
                        self.capture_ctx.as_mut().map(|c| &mut c.validator),
                    );
                }
            }
            self.active = retained_post_watch;
        }
        for w in evict_wins {
            for entry in &mut self.active {
                if entry.target.window == w {
                    entry.release(&mut self.capture_ctx);
                }
            }
            self.active.retain(|e| e.target.window != w);
            self.warm.remove_window(w);
        }
        let has_live_validation = self.active.iter().any(|entry| {
            !entry.target.cache_only && !matches!(entry.phase, EntryPhase::PostHandoffWatch { .. })
        });
        if !new_targets.is_empty() || invalidate {
            self.replace_targets(
                new_targets,
                submitted,
                if !invalidate && !replace_all {
                    &replace_monitors
                } else {
                    &[]
                },
            );
        } else if !has_live_validation && !warm_targets.is_empty() {
            self.warm_targets(warm_targets);
        }
        self.shared
            .active_sessions
            .store(self.active.len() + self.warm.len(), Ordering::Relaxed);
    }

    fn replace_targets(
        &mut self,
        new_targets: Vec<CaptureTarget>,
        submitted: Option<i64>,
        replace_monitors: &[u32],
    ) {
        let mut previous = if replace_monitors.is_empty() {
            std::mem::take(&mut self.active)
        } else {
            let (replaced, kept) = std::mem::take(&mut self.active)
                .into_iter()
                .partition(|e| replace_monitors.contains(&e.target.monitor_id));
            self.active = kept;
            replaced
        };
        for target in new_targets {
            if self.shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            if is_target_superseded(
                &self.shared,
                self.active_batch_seq,
                target.monitor_id,
                target.window,
            ) {
                continue;
            }
            if self.origin.elapsed().as_nanos() as u64 >= target.deadline_ns {
                continue;
            }
            if !target.cache_only && target.pid != 0 {
                self.shared
                    .profiler
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .set_client_engine_hint(target.pid, target.engine_hint);
            }
            self.ensure_context();
            let tracker = self
                .capture_ctx
                .as_mut()
                .and_then(|ctx| {
                    let reused = self
                        .warm
                        .take(&mut previous, &target)
                        .and_then(|s| s.retarget(ctx, &target, submitted));
                    reused.or_else(|| WgcSession::open(ctx, &target, submitted, &self.shared))
                })
                .map_or(
                    Tracker::Fallback {
                        ticks_remaining: None,
                    },
                    |s| Tracker::Wgc(Box::new(s)),
                );
            self.active.push(ActiveEntry {
                target,
                started_at: Instant::now(),
                phase: EntryPhase::Validating,
                tracker,
            });
        }

        for entry in previous {
            self.park(entry);
        }
    }

    fn warm_targets(&mut self, warm_targets: Vec<CaptureTarget>) {
        for target in warm_targets {
            if self.shared.shutdown.load(Ordering::Acquire)
                || !is_current_batch(&self.shared, self.active_batch_seq)
            {
                break;
            }
            if self.origin.elapsed().as_nanos() as u64 >= target.deadline_ns {
                continue;
            }
            if let Some(existing) = self.active.iter_mut().find(|entry| {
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
            if self.active.iter().any(|entry| {
                entry.target.window == target.window && entry.target.hwnd != target.hwnd
            }) {
                continue;
            }
            self.ensure_context();
            if let Some(session) = self.capture_ctx.as_mut().and_then(|ctx| {
                self.warm
                    .take(&mut self.active, &target)
                    .and_then(|s| s.retarget(ctx, &target, None))
                    .or_else(|| WgcSession::open(ctx, &target, None, &self.shared))
            }) {
                self.active.push(ActiveEntry {
                    target,
                    started_at: Instant::now(),
                    phase: EntryPhase::Validating,
                    tracker: Tracker::Wgc(Box::new(session)),
                });
            }
        }
    }

    // An expired entry may stay in place for passive observation. Removal
    // leaves the swapped-in entry at the current index for the next poll.
    fn expire_entry(&mut self, i: usize, now_ns: u64) -> Option<Step> {
        let phase = self.active[i].phase;
        let target = self.active[i].target;
        match phase {
            EntryPhase::PostHandoffWatch {
                until,
                refresh_cache_on_valid,
                ..
            } if Instant::now() >= until => {
                let expired = self.active.swap_remove(i);
                if let Tracker::Wgc(mut s) = expired.tracker {
                    // A static page may send no new frame after pool
                    // recreation. Open a fresh idle capture for the
                    // requested layout and validate it independently.
                    if refresh_cache_on_valid
                        && let Some(target) = expired.target.resting_after_reshape(now_ns)
                        && let Some(ctx) = self.capture_ctx.as_mut()
                        && let Some(session) = WgcSession::open(ctx, &target, None, &self.shared)
                    {
                        s.release_in_flight(&mut ctx.validator);
                        self.active.push(ActiveEntry {
                            target,
                            started_at: Instant::now(),
                            phase: EntryPhase::Validating,
                            tracker: Tracker::Wgc(Box::new(session)),
                        });
                        return Some(Step::Removed);
                    }

                    if refresh_cache_on_valid && let Some(frame) = s.paint.take_confirming_frame() {
                        self.publish_cache(target, frame, CacheSource::Watch);
                    }
                    self.warm.park(
                        target,
                        *s,
                        self.capture_ctx.as_mut().map(|c| &mut c.validator),
                    );
                }
            }
            EntryPhase::MonitoringUntilHandoff { .. } => {
                if now_ns < target.effective_monitor_deadline_ns() {
                    return None;
                }
                let done = self.active.swap_remove(i);
                self.park(done);
            }
            EntryPhase::Validating if now_ns >= target.deadline_ns => {
                if !target.cache_only && matches!(self.active[i].tracker, Tracker::Wgc(_)) {
                    self.active[i].phase = phase.after_handoff(Instant::now());
                    return Some(Step::Next);
                }
                self.active.swap_remove(i).release(&mut self.capture_ctx);
            }
            _ => return (now_ns < target.not_before_ns).then_some(Step::Next),
        }
        Some(Step::Removed)
    }

    fn poll_entry(&mut self, i: usize, now_ns: u64) -> Step {
        let phase = self.active[i].phase;
        let target = self.active[i].target;
        let elapsed_ms = self.active[i].started_at.elapsed().as_secs_f64() * 1e3;
        let result = match &mut self.active[i].tracker {
            Tracker::Wgc(session) => match self.capture_ctx.as_mut() {
                Some(ctx) => session.poll(
                    ctx,
                    &target,
                    self.origin,
                    &self.shared,
                    &mut self.grid_buf,
                    phase,
                ),
                None => PollResult::Pending,
            },
            Tracker::Fallback { ticks_remaining } => match ticks_remaining {
                Some(rem) => {
                    *rem = rem.saturating_sub(1);
                    if *rem == 0 {
                        PollResult::Ready {
                            frame: Frame::default(),
                            capture_startup_us: None,
                            saw_transient: false,
                            saw_blank_pane: false,
                            newest_received_seq: 0,
                            reason: HandoffReason::BoundsFallback,
                        }
                    } else {
                        PollResult::Pending
                    }
                }
                None => {
                    if fallback_bounds_ready(
                        &self.backend,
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

        self.handle_poll_result(i, now_ns, elapsed_ms, result)
    }

    fn handle_poll_result(
        &mut self,
        i: usize,
        now_ns: u64,
        elapsed_ms: f64,
        result: PollResult,
    ) -> Step {
        let phase = self.active[i].phase;
        let target = self.active[i].target;
        match result {
            PollResult::Pending => {}
            PollResult::Rejected(reason) => {
                if matches!(phase, EntryPhase::Validating) && !target.cache_only && self.current() {
                    (self.on_event)(CaptureEvent::FrameRejected {
                        generation: target.generation,
                        window: target.window,
                        monitor_id: target.monitor_id,
                        reason,
                    });
                }
            }
            PollResult::Provisional(frame) => self.provisional(i, frame),
            PollResult::Revoked { frame_seq, reason } => match phase {
                EntryPhase::MonitoringUntilHandoff { .. } => {
                    self.active[i].phase = EntryPhase::Validating;
                    if !target.cache_only && self.current() {
                        (self.on_event)(CaptureEvent::ReadinessRevoked {
                            generation: target.generation,
                            window: target.window,
                            monitor_id: target.monitor_id,
                            frame_seq,
                            reason,
                        });
                    }
                }
                EntryPhase::PostHandoffWatch {
                    until,
                    refresh_cache_on_valid,
                    ..
                } => {
                    // A late rejection must never re-flash the overlay.
                    if target.pid != 0 {
                        self.shared
                            .profiler
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .record_post_handoff_failure(target.pid, target.category);
                    }
                    if refresh_cache_on_valid && target.resting_after_reshape(now_ns).is_some() {
                        // An idle request may have joined this watch. Discard
                        // the bad image, then revalidate from scratch once
                        // the original watch expires. Never reuse the rejection.
                        self.active[i].target.not_before_ns = now_ns.saturating_add(
                            until.saturating_duration_since(Instant::now()).as_nanos() as u64,
                        );

                        return Step::Next;
                    }
                    let done = self.active.swap_remove(i);
                    self.park(done);
                    return Step::Removed;
                }
                EntryPhase::Validating => {}
            },
            PollResult::Ready {
                frame,
                capture_startup_us,
                saw_transient,
                saw_blank_pane,
                newest_received_seq,
                reason,
            } => {
                let content_hash = frame.content_hash;
                let is_multi_stage = {
                    let mut prof = self
                        .shared
                        .profiler
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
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
                        prof.record_paint_sample(
                            target.pid,
                            target.category,
                            frame.client_paint_ms.unwrap_or(elapsed_ms),
                            frame.interior_edge_density,
                            saw_transient,
                            saw_blank_pane,
                            frame.observed_transparent,
                        );
                    }
                    prof.is_multi_stage_app(target.pid)
                };
                // A replacement during polling leaves the entry validating. Never
                // advance it to monitoring or parking without delivering readiness.
                if !self.current() {
                    return Step::Superseded;
                }
                if target.cache_only {
                    self.publish_cache(target, frame, CacheSource::Ready);
                } else {
                    let frame_token = self.store_frame(frame.captured);
                    (self.on_event)(CaptureEvent::FrameReady {
                        generation: target.generation,
                        window: target.window,
                        monitor_id: target.monitor_id,
                        dominant_bg_bgra: frame.dominant_bg_bgra,
                        edge_bands: frame.edge_bands,
                        interior_edge_density: frame.interior_edge_density,
                        content_hash,
                        frame_ns: frame.frame_ns,
                        capture_startup_us,
                        saw_transient,
                        exposed_cells: frame.exposed_cells,
                        readback_slot: frame.readback_slot,
                        frame_seq: frame.frame_seq,
                        frame_token,
                        newest_received_seq,
                        client_paint_ms: frame.client_paint_ms,
                        reason,
                    });
                }
                if !target.cache_only
                    && reason != HandoffReason::BoundsFallback
                    && matches!(self.active[i].tracker, Tracker::Wgc(_))
                    && should_monitor_until_handoff(&target, is_multi_stage)
                {
                    self.active[i].phase = EntryPhase::MonitoringUntilHandoff {
                        last_content_hash: content_hash,
                        confirmed_via_quiescence: reason == HandoffReason::StaticQuiescence,
                    };
                } else {
                    let mut done = self.active.swap_remove(i);
                    if target.cache_only {
                        done.release(&mut self.capture_ctx);
                    } else {
                        self.park(done);
                    }
                    return Step::Removed;
                }
            }
        }
        Step::Next
    }

    pub(super) fn provisional(&mut self, i: usize, frame: Frame) {
        let target = self.active[i].target;
        match &mut self.active[i].phase {
            EntryPhase::PostHandoffWatch {
                refresh_cache_on_valid,
                ..
            } => {
                if *refresh_cache_on_valid && frame.captured.is_some() {
                    *refresh_cache_on_valid = false;
                    self.publish_cache(target, frame, CacheSource::Watch);
                }
                return;
            }
            _ if target.cache_only => return,
            EntryPhase::MonitoringUntilHandoff {
                last_content_hash, ..
            } => {
                if *last_content_hash == frame.content_hash {
                    return;
                }
                *last_content_hash = frame.content_hash;
            }
            EntryPhase::Validating => {}
        }
        if self.current() {
            let frame_token = self.store_frame(frame.captured);
            (self.on_event)(CaptureEvent::ProvisionalFrame {
                generation: target.generation,
                window: target.window,
                monitor_id: target.monitor_id,
                dominant_bg_bgra: frame.dominant_bg_bgra,
                edge_bands: frame.edge_bands,
                interior_edge_density: frame.interior_edge_density,
                content_hash: frame.content_hash,
                frame_ns: frame.frame_ns,
                frame_seq: frame.frame_seq,
                frame_token,
                exposed_cells: frame.exposed_cells,
                readback_slot: frame.readback_slot,
            });
        }
    }

    fn publish_cache(&mut self, target: CaptureTarget, frame: Frame, source: CacheSource) {
        let Some(mut snapshot) = frame.captured else {
            return;
        };
        let (width, height) = (snapshot.width, snapshot.height);
        let frame_seq = self.next_cache_seq;
        self.next_cache_seq = frame_seq.wrapping_add(1).max(1);
        snapshot.generation = 0;
        snapshot.frame_seq = frame_seq;
        // Watch refreshes consume their sequence even on cancellation. Ready
        // checks the batch before allocating a sequence or changing the entry.
        if matches!(source, CacheSource::Watch) && !self.current() {
            return;
        }
        let frame_token = self.store_frame(Some(snapshot));
        (self.on_event)(CaptureEvent::CacheSnapshotReady {
            window: target.window,
            content_epoch: target.content_epoch,
            hwnd: target.hwnd,
            pid: target.pid,
            monitor_id: target.monitor_id,
            dpi_x: target.target_dpi,
            width,
            height,
            frame_seq,
            frame_token,
            dominant_bg_bgra: frame.dominant_bg_bgra,
            edge_bands: frame.edge_bands,
            interior_edge_density: frame.interior_edge_density,
            content_hash: frame.content_hash,
        });
    }

    fn store_frame(&mut self, frame: Option<ValidatedGpuFrame>) -> u64 {
        let Some(mut frame) = frame else {
            return 0;
        };
        let token = self.next_frame_token;
        self.next_frame_token = token.wrapping_add(1).max(1);
        frame.frame_token = token;
        if let Ok(mut frames) = self.shared.validated_frames.lock() {
            if frames.len() >= 16 {
                frames.remove(0);
            }
            frames.push(frame);
        }
        token
    }
}

impl ActiveEntry {
    fn release(&mut self, ctx: &mut Option<CaptureContext>) {
        if let (Tracker::Wgc(s), Some(c)) = (&mut self.tracker, ctx.as_mut()) {
            s.release_in_flight(&mut c.validator);
            s.pending_frame = None;
        }
    }
}

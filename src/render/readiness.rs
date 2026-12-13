use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::layout::WindowId;

const NS_PER_MS: u64 = 1_000_000;
const SHRINK_HOLD_NUM: u128 = 86;
const SHRINK_HOLD_DEN: u128 = 100;
const GROW_CACHED_MIN_HOLD_NS: u64 = 16 * NS_PER_MS;
const GROW_CACHED_FADE_NS: u64 = 24 * NS_PER_MS;
const WAIT_CAP_MAX_NS: u64 = 60 * NS_PER_MS;
const SAMPLE_EDGE_INSET_PX: u32 = 20;
const PROBE_ACTIVE_WAIT_MS: u64 = 8;
const FLAT_SPREAD_TOLERANCE: u8 = 4;
const FLAT_CHANGE_TOLERANCE: u8 = 6;

/// Pixel tolerance when checking whether a window's frame bounds have settled
/// on the requested target dimensions.
pub const SETTLE_TOLERANCE_PX: i32 = 2;

/// Policy governing how long a frozen GPU snapshot is held before handing off
/// to live window content during a tiled resize transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum HandoffPolicy {
    /// Fresh growth (`old_size -> new_size`): holds the 1:1 old still until GPU
    /// redraw confirms the live window is painted, then performs an instant
    /// clean cut (`fade_ns == 0`) so differently sized text is never crossfaded.
    Grow,
    /// Reused full-size `end` snapshot (1:1 native text covering the target
    /// rectangle on reversal): holds until GPU redraw confirms live paint, then
    /// quick-fades smoothly.
    GrowCached,
    /// One axis grows while the other shrinks: holds 1:1 still until GPU redraw
    /// confirms live paint, then performs an instant clean cut (`fade_ns == 0`).
    Reshape,
    /// Target shrinks on both axes: enforces the coverage invariant (live window
    /// is smaller than the animated clip for all `t < 1.0`) by holding the 1:1
    /// frozen still at `opacity == 1.0` until 86% of `transition_duration_ns`,
    /// ignoring early readiness signals, then fading across the final 14%.
    Shrink,
}

/// Explicit state machine tracking the handoff from a frozen GPU snapshot to
/// live window pixels.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum HandoffState {
    Waiting {
        started_ns: u64,
        min_hold_ns: u64,
        max_hold_ns: u64,
        fade_ns: u64,
        ready_at_ns: Option<u64>,
    },
    Fading {
        start_ns: u64,
        duration_ns: u64,
    },
    Live,
}

impl HandoffState {
    /// Initializes a waiting handoff state with bounded hold and fade timings
    /// that guarantee `max_hold_ns + fade_ns <= transition_duration_ns` for any
    /// non-zero transition duration.
    pub fn new(started_ns: u64, transition_duration_ns: u64, policy: HandoffPolicy) -> Self {
        let (min_hold_ns, max_hold_ns, fade_ns) = match policy {
            HandoffPolicy::Shrink => {
                let hold =
                    ((transition_duration_ns as u128) * SHRINK_HOLD_NUM / SHRINK_HOLD_DEN) as u64;
                let fade = transition_duration_ns.saturating_sub(hold).max(1);
                (hold, hold, fade)
            }
            HandoffPolicy::GrowCached => {
                let fade_cap = (((transition_duration_ns as u128) * 3) / 10) as u64;
                let fade = GROW_CACHED_FADE_NS.min(fade_cap).max(1);
                let available = transition_duration_ns.saturating_sub(fade);
                let max_hold = available.min(
                    ((transition_duration_ns as u128) * SHRINK_HOLD_NUM / SHRINK_HOLD_DEN) as u64,
                );
                let min_hold = GROW_CACHED_MIN_HOLD_NS.min(max_hold);
                (min_hold, max_hold, fade)
            }
            HandoffPolicy::Grow | HandoffPolicy::Reshape => {
                let max_hold =
                    ((transition_duration_ns as u128) * SHRINK_HOLD_NUM / SHRINK_HOLD_DEN) as u64;
                (0, max_hold, 0)
            }
        };

        Self::Waiting {
            started_ns,
            min_hold_ns,
            max_hold_ns,
            fade_ns,
            ready_at_ns: None,
        }
    }

    /// Maximum pre-expansion `PendingStart` wait budget so slow apps never
    /// stall animation start indefinitely.
    pub fn wait_cap_ns(transition_duration_ns: u64) -> u64 {
        (transition_duration_ns / 4).min(WAIT_CAP_MAX_NS)
    }

    /// Records that the target window finished redrawing at `now_ns`. If
    /// `min_hold_ns` has already elapsed, immediately transitions to `Fading`
    /// (or directly to `Live` when `fade_ns == 0`) and returns
    /// `Some((start_ns, duration_ns))`.
    pub fn mark_ready(&mut self, now_ns: u64) -> Option<(u64, u64)> {
        let Self::Waiting {
            started_ns,
            min_hold_ns,
            fade_ns,
            ready_at_ns,
            ..
        } = self
        else {
            return None;
        };

        ready_at_ns.get_or_insert(now_ns);
        if now_ns >= started_ns.saturating_add(*min_hold_ns) {
            let fade = *fade_ns;
            if fade == 0 {
                *self = Self::Live;
            } else {
                *self = Self::Fading {
                    start_ns: now_ns,
                    duration_ns: fade,
                };
            }
            Some((now_ns, fade))
        } else {
            None
        }
    }

    /// Advances the state machine at `now_ns`:
    /// - `Waiting -> Fading` (or `Live` when `fade_ns == 0`) once ready and
    ///   past `min_hold_ns`, or once `max_hold_ns` elapses (returns
    ///   `Some((start_ns, duration_ns))`).
    /// - `Fading -> Live` once `start_ns + duration_ns` elapses (returns `None`).
    pub fn poll_transition(&mut self, now_ns: u64) -> Option<(u64, u64)> {
        match *self {
            Self::Waiting {
                started_ns,
                min_hold_ns,
                max_hold_ns,
                fade_ns,
                ready_at_ns,
            } => {
                let ready_and_held =
                    ready_at_ns.is_some() && now_ns >= started_ns.saturating_add(min_hold_ns);
                let timed_out = now_ns >= started_ns.saturating_add(max_hold_ns);
                if ready_and_held || timed_out {
                    if fade_ns == 0 {
                        *self = Self::Live;
                    } else {
                        *self = Self::Fading {
                            start_ns: now_ns,
                            duration_ns: fade_ns,
                        };
                    }
                    Some((now_ns, fade_ns))
                } else {
                    None
                }
            }
            Self::Fading {
                start_ns,
                duration_ns,
            } => {
                if now_ns >= start_ns.saturating_add(duration_ns) {
                    *self = Self::Live;
                }
                None
            }
            Self::Live => None,
        }
    }

    /// Returns the frozen snapshot's opacity at `now_ns`:
    /// `1.0` in `Waiting`, linear ramp `1.0 -> 0.0` in `Fading`, `0.0` in `Live`.
    pub fn opacity(&self, now_ns: u64) -> f32 {
        match *self {
            Self::Waiting { .. } => 1.0,
            Self::Fading {
                start_ns,
                duration_ns,
            } => {
                if duration_ns == 0 {
                    0.0
                } else if now_ns <= start_ns {
                    1.0
                } else {
                    let elapsed = now_ns.saturating_sub(start_ns);
                    if elapsed >= duration_ns {
                        0.0
                    } else {
                        (1.0 - (elapsed as f64 / duration_ns as f64)).clamp(0.0, 1.0) as f32
                    }
                }
            }
            Self::Live => 0.0,
        }
    }

    pub fn is_waiting(&self) -> bool {
        matches!(self, Self::Waiting { .. })
    }
}

/// Target window tracked by [`RedrawProbe`] during an active resize transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ProbeTarget {
    pub generation: u64,
    pub window: WindowId,
    pub hwnd: isize,
    pub old_width: i32,
    pub old_height: i32,
    pub target_width: i32,
    pub target_height: i32,
    pub deadline_ns: u64,
}

/// Readiness notification emitted once a tracked window has painted its newly
/// exposed pixels on the GPU (via WGC) or settled on the fallback path.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RedrawReady {
    pub generation: u64,
    pub window: WindowId,
    /// Representative painted interior BGRA color (`[b, g, r, 255]`) sampled
    /// from the captured WGC frame, or `None` on fallback / transparent frames.
    pub fill_bgra: Option<[u8; 4]>,
}

/// Computes interior sample coordinates inside the newly grown width band
/// (`[old_w..new_w)`) and/or height band (`[old_h..new_h)`), inset from outer
/// rounded corners by up to 20 px while remaining safely clamped inside
/// `[0..new_w) x [0..new_h)`.
///
/// If neither axis grew (`old_w >= new_w && old_h >= new_h`), samples 4
/// interior points (`25%`/`75%` x `25%`/`75%`) of `(new_w, new_h)`.
pub fn newly_exposed_sample_points(
    old_w: i32,
    old_h: i32,
    new_w: i32,
    new_h: i32,
) -> Vec<(u32, u32)> {
    if new_w <= 0 || new_h <= 0 {
        return Vec::new();
    }

    let w = new_w as u32;
    let h = new_h as u32;
    let ow = old_w.max(0) as u32;
    let oh = old_h.max(0) as u32;

    let mut points = Vec::with_capacity(12);
    let mut push_unique = |pt: (u32, u32)| {
        if !points.contains(&pt) {
            points.push(pt);
        }
    };

    let axis_three = |len: u32| -> [u32; 3] {
        let inset = SAMPLE_EDGE_INSET_PX.min(len.saturating_sub(1) / 2);
        let lo = inset;
        let hi = (len - 1).saturating_sub(inset);
        let mid = lo + (hi - lo) / 2;
        [lo, mid, hi]
    };

    let band_two = |start: u32, end: u32| -> [u32; 2] {
        let band = end - start;
        let outer_inset = SAMPLE_EDGE_INSET_PX.min(band.saturating_sub(1) / 2);
        let near = (start + band / 3).min(end - 1);
        let far = (end - 1 - outer_inset).max(start);
        [near, far]
    };

    let grew_w = w > ow;
    let grew_h = h > oh;

    if grew_w {
        let xs = band_two(ow, w);
        let ys = axis_three(h);
        for x in xs {
            for y in ys {
                push_unique((x, y));
            }
        }
    }

    if grew_h {
        let ys = band_two(oh, h);
        let xs = axis_three(w);
        for y in ys {
            for x in xs {
                push_unique((x, y));
            }
        }
    }

    if !grew_w && !grew_h {
        let x1 = (w / 4).min(w - 1);
        let x2 = ((w * 3) / 4).min(w - 1);
        let y1 = (h / 4).min(h - 1);
        let y2 = ((h * 3) / 4).min(h - 1);
        for pt in [(x1, y1), (x2, y1), (x1, y2), (x2, y2)] {
            push_unique(pt);
        }
    }

    points
}

/// Returns `true` iff `alphas` is non-empty and at least 75% of sampled pixels
/// have `alpha > 0`, rejecting unpainted `alpha == 0` DComp/DXGI strips while
/// tolerating an isolated transparent corner or widget.
pub fn samples_cover_exposed_region(alphas: &[u8]) -> bool {
    if alphas.is_empty() {
        return false;
    }
    let painted = alphas.iter().filter(|&&a| a > 0).count();
    painted.saturating_mul(4) >= alphas.len().saturating_mul(3)
}

/// Returns `true` iff `samples` has at least 75% `alpha > 0` pixels and at
/// least one painted sample has non-black RGB (`b | g | r != 0`), rejecting
/// both transparent `alpha == 0` DComp gutters and opaque `#000000` black bars
/// shown by Electron/Chromium HWNDs before their GPU swapchain resizes.
pub fn samples_cover_exposed_region_bgra(samples: &[[u8; 4]]) -> bool {
    if samples.is_empty() {
        return false;
    }
    let mut painted = 0_usize;
    let mut has_non_black = false;
    for &[b, g, r, a] in samples {
        if a > 0 {
            painted += 1;
            if (b | g | r) != 0 {
                has_non_black = true;
            }
        }
    }
    has_non_black && painted.saturating_mul(4) >= samples.len().saturating_mul(3)
}

/// Stateful per-target readiness tracker over WGC BGRA sample strips.
///
/// Electron apps frequently fill newly exposed resize and cross-DPI areas with
/// a flat opaque `BrowserWindow` `backgroundColor` (e.g. `RGB(23, 24, 32)`) for
/// 100–450 ms before their renderer paints real UI. This tracker rejects both
/// `alpha == 0` gutters and repeated flat uniform frames until either:
/// - samples across top/mid/bottom show real UI variation (`spread > 4`),
/// - the surface transitioned from transparent `alpha == 0` to non-black opaque
///   (genuine GPU swapchain present), or
/// - a flat surface changes color by `> 6` from its initial blank fill.
#[derive(Default, Copy, Clone, Eq, PartialEq, Debug)]
pub struct ExposedPaintTracker {
    saw_transparent: bool,
    initial_flat_bgr: Option<[u8; 3]>,
}

fn is_dark_blank_fill(bgr: [u8; 3]) -> bool {
    let max = bgr[0].max(bgr[1]).max(bgr[2]);
    let min = bgr[0].min(bgr[1]).min(bgr[2]);
    max <= 48 && (max - min) <= 16
}

impl ExposedPaintTracker {
    pub fn observe(&mut self, samples: &[[u8; 4]]) -> bool {
        if samples.is_empty() {
            return false;
        }
        let mut painted = 0_usize;
        let mut min_bgr = [255_u8; 3];
        let mut max_bgr = [0_u8; 3];
        let mut has_non_black = false;
        for &[b, g, r, a] in samples {
            if a > 0 {
                painted += 1;
                min_bgr[0] = min_bgr[0].min(b);
                min_bgr[1] = min_bgr[1].min(g);
                min_bgr[2] = min_bgr[2].min(r);
                max_bgr[0] = max_bgr[0].max(b);
                max_bgr[1] = max_bgr[1].max(g);
                max_bgr[2] = max_bgr[2].max(r);
                if (b | g | r) != 0 {
                    has_non_black = true;
                }
            }
        }
        if painted.saturating_mul(4) < samples.len().saturating_mul(3) {
            self.saw_transparent = true;
            return false;
        }
        if !has_non_black {
            return false;
        }
        let spread = (max_bgr[0] - min_bgr[0])
            .max(max_bgr[1] - min_bgr[1])
            .max(max_bgr[2] - min_bgr[2]);
        if spread > FLAT_SPREAD_TOLERANCE || self.saw_transparent || !is_dark_blank_fill(min_bgr) {
            return true;
        }
        match self.initial_flat_bgr {
            None => {
                self.initial_flat_bgr = Some(min_bgr);
                false
            }
            Some(prev) => {
                let delta = min_bgr[0]
                    .abs_diff(prev[0])
                    .max(min_bgr[1].abs_diff(prev[1]))
                    .max(min_bgr[2].abs_diff(prev[2]));
                delta > FLAT_CHANGE_TOLERANCE
            }
        }
    }
}

/// Picks a representative painted interior BGRA color (`[b, g, r, 255]`) from
/// captured pixel samples, ignoring unpainted `alpha == 0` pixels.
///
/// Prefers the most frequent opaque color when any color repeats across samples
/// (typical for solid window backgrounds) and falls back to the per-channel
/// median when all opaque samples are distinct. Returns `None` if no sample
/// has `alpha > 0`.
pub fn pick_backdrop_bgra(samples: &[[u8; 4]]) -> Option<[u8; 4]> {
    let mut opaque: Vec<[u8; 3]> = Vec::with_capacity(samples.len());
    for &[b, g, r, a] in samples {
        if a > 0 {
            opaque.push([b, g, r]);
        }
    }
    if opaque.is_empty() {
        return None;
    }

    let mut best_color = opaque[0];
    let mut best_count = 0_usize;
    for (idx, &candidate) in opaque.iter().enumerate() {
        let count = opaque[idx..].iter().filter(|&&c| c == candidate).count();
        if count > best_count {
            best_count = count;
            best_color = candidate;
        }
    }
    if best_count > 1 {
        return Some([best_color[0], best_color[1], best_color[2], 255]);
    }

    let mid = opaque.len() / 2;
    let mut bs: Vec<u8> = opaque.iter().map(|c| c[0]).collect();
    let mut gs: Vec<u8> = opaque.iter().map(|c| c[1]).collect();
    let mut rs: Vec<u8> = opaque.iter().map(|c| c[2]).collect();
    bs.sort_unstable();
    gs.sort_unstable();
    rs.sort_unstable();
    Some([bs[mid], gs[mid], rs[mid], 255])
}

struct ProbeState {
    batch_seq: u64,
    targets: Vec<ProbeTarget>,
}

struct ProbeShared {
    state: Mutex<ProbeState>,
    wake: Condvar,
    frame_signal: AtomicBool,
    shutdown: AtomicBool,
}

/// Off-UI-thread GPU redraw readiness prober. Sleeps indefinitely on a
/// `Condvar` when idle (zero wakeups, zero CPU, zero open WGC capture sessions
/// at rest) and uses pre-warmed Windows Graphics Capture (WGC) to detect when
/// newly exposed GPU pixels have actually been painted.
pub struct RedrawProbe {
    shared: Arc<ProbeShared>,
    worker: Option<JoinHandle<()>>,
}

impl RedrawProbe {
    pub fn spawn<F>(origin: Instant, mut on_ready: F) -> Self
    where
        F: FnMut(RedrawReady) + Send + 'static,
    {
        let shared = Arc::new(ProbeShared {
            state: Mutex::new(ProbeState {
                batch_seq: 0,
                targets: Vec::new(),
            }),
            wake: Condvar::new(),
            frame_signal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        });
        let worker_shared = Arc::clone(&shared);

        let worker = std::thread::Builder::new()
            .name("motionwm-redraw-probe".to_owned())
            .spawn(move || {
                run_probe_worker(worker_shared, origin, &mut on_ready);
            })
            .expect("spawn redraw probe thread");

        Self {
            shared,
            worker: Some(worker),
        }
    }

    /// Replaces the active probe batch and wakes the worker thread.
    pub fn track(&self, generation: u64, mut targets: Vec<ProbeTarget>) {
        for target in &mut targets {
            target.generation = generation;
        }
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        guard.targets = targets;
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Clears all pending targets so the worker immediately closes any active
    /// capture sessions and returns to sleep.
    pub fn clear(&self) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        guard.targets.clear();
        drop(guard);
        self.shared.wake.notify_one();
    }
}

impl Drop for RedrawProbe {
    fn drop(&mut self) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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

fn is_current_batch(shared: &ProbeShared, batch_seq: u64) -> bool {
    let guard = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.batch_seq == batch_seq
}

#[cfg_attr(not(windows), allow(dead_code))]
fn bounds_settled(
    actual_width: i32,
    actual_height: i32,
    target_width: i32,
    target_height: i32,
) -> bool {
    actual_width.abs_diff(target_width) <= SETTLE_TOLERANCE_PX as u32
        && actual_height.abs_diff(target_height) <= SETTLE_TOLERANCE_PX as u32
}

#[cfg(not(windows))]
fn run_probe_worker<F>(shared: Arc<ProbeShared>, origin: Instant, _on_ready: &mut F)
where
    F: FnMut(RedrawReady),
{
    let mut active_batch_seq = 0_u64;
    let mut active: Vec<ProbeTarget> = Vec::new();

    loop {
        let next_batch = {
            let mut guard = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while active.is_empty()
                && guard.batch_seq == active_batch_seq
                && !shared.shutdown.load(Ordering::Acquire)
            {
                guard = shared
                    .wake
                    .wait(guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if shared.shutdown.load(Ordering::Acquire) {
                active.clear();
                break;
            }
            if guard.batch_seq != active_batch_seq {
                active_batch_seq = guard.batch_seq;
                Some(std::mem::take(&mut guard.targets))
            } else {
                None
            }
        };

        if let Some(targets) = next_batch {
            active = targets;
            if active.is_empty() {
                continue;
            }
        }

        let now_ns = origin.elapsed().as_nanos() as u64;
        active.retain(|t| now_ns < t.deadline_ns);
        if active.is_empty() {
            continue;
        }

        if !shared.shutdown.load(Ordering::Acquire) {
            let guard = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
}

#[cfg(windows)]
fn run_probe_worker<F>(shared: Arc<ProbeShared>, origin: Instant, on_ready: &mut F)
where
    F: FnMut(RedrawReady),
{
    let _ro_guard = wgc::RoInitGuard::init();
    let backend = crate::win32::Win32Backend::new();
    let wgc_ctx = wgc::WgcContext::new();

    let mut active_batch_seq = 0_u64;
    let mut active: Vec<wgc::TrackedTarget> = Vec::new();
    let mut sample_buf: Vec<[u8; 4]> = Vec::with_capacity(16);

    loop {
        let next_batch = {
            let mut guard = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while active.is_empty()
                && guard.batch_seq == active_batch_seq
                && !shared.shutdown.load(Ordering::Acquire)
            {
                guard = shared
                    .wake
                    .wait(guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if shared.shutdown.load(Ordering::Acquire) {
                // Close all WGC sessions before exiting.
                active.clear();
                break;
            }
            if guard.batch_seq != active_batch_seq {
                active_batch_seq = guard.batch_seq;
                Some(std::mem::take(&mut guard.targets))
            } else {
                None
            }
        };

        if let Some(new_targets) = next_batch {
            // Immediately close every active WGC session from the prior batch.
            active.clear();
            let now_ns = origin.elapsed().as_nanos() as u64;
            for target in new_targets {
                if shared.shutdown.load(Ordering::Acquire)
                    || !is_current_batch(&shared, active_batch_seq)
                {
                    active.clear();
                    break;
                }
                if now_ns >= target.deadline_ns {
                    continue;
                }
                let tracker = wgc_ctx
                    .as_ref()
                    .and_then(|ctx| wgc::WgcTargetSession::open(ctx, &target, &shared))
                    .map_or(
                        wgc::TargetTracker::Fallback {
                            ticks_remaining: None,
                        },
                        wgc::TargetTracker::Wgc,
                    );
                active.push(wgc::TrackedTarget { target, tracker });
            }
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
                active.swap_remove(i);
                continue;
            }

            let entry = &mut active[i];
            let target = entry.target;
            let outcome = match &mut entry.tracker {
                wgc::TargetTracker::Wgc(session) => {
                    wgc_ctx.as_ref().map_or(wgc::PollOutcome::Pending, |ctx| {
                        session.poll_ready(ctx, &backend, &target, &mut sample_buf)
                    })
                }
                wgc::TargetTracker::Fallback { ticks_remaining } => match ticks_remaining {
                    Some(rem) => {
                        *rem = rem.saturating_sub(1);
                        if *rem == 0 {
                            wgc::PollOutcome::Ready(None)
                        } else {
                            wgc::PollOutcome::Pending
                        }
                    }
                    None => {
                        if wgc::probe_target_fallback_ready(&backend, &target) {
                            *ticks_remaining = Some(2);
                        }
                        wgc::PollOutcome::Pending
                    }
                },
            };

            if let wgc::PollOutcome::Ready(fill_bgra) = outcome {
                let done = active.swap_remove(i);
                // Explicitly drop WGC session & frame pool before emitting on_ready.
                let target = done.target;
                drop(done);
                if !shared.shutdown.load(Ordering::Acquire)
                    && is_current_batch(&shared, active_batch_seq)
                {
                    on_ready(RedrawReady {
                        generation: target.generation,
                        window: target.window,
                        fill_bgra,
                    });
                }
            } else {
                i += 1;
            }
        }

        if superseded || shared.shutdown.load(Ordering::Acquire) {
            active.clear();
            continue;
        }

        if !active.is_empty() && !shared.shutdown.load(Ordering::Acquire) {
            let guard = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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

    active.clear();
}

#[cfg(windows)]
mod wgc {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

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
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
    };
    use windows::core::Interface;

    use super::{
        ExposedPaintTracker, ProbeShared, ProbeTarget, SETTLE_TOLERANCE_PX, bounds_settled,
        newly_exposed_sample_points, pick_backdrop_bgra,
    };
    use crate::render::d3d11::D3d11Context;
    use crate::win32::{PlatformBackend, Win32Backend};

    pub(super) struct RoInitGuard(bool);

    impl RoInitGuard {
        pub(super) fn init() -> Self {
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

    pub(super) struct WgcContext {
        d3d11: D3d11Context,
        winrt_device: IDirect3DDevice,
        interop: IGraphicsCaptureItemInterop,
        staging: ID3D11Texture2D,
    }

    impl WgcContext {
        pub(super) fn new() -> Option<Self> {
            let d3d11 = D3d11Context::new().ok()?;
            let inspectable =
                unsafe { CreateDirect3D11DeviceFromDXGIDevice(d3d11.dxgi_device()) }.ok()?;
            let winrt_device: IDirect3DDevice = inspectable.cast().ok()?;
            let interop: IGraphicsCaptureItemInterop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .ok()?;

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
                d3d11
                    .device()
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            }
            .ok()?;
            let staging = staging?;

            Some(Self {
                d3d11,
                winrt_device,
                interop,
                staging,
            })
        }
    }

    struct FrameGuard(Direct3D11CaptureFrame);

    impl Drop for FrameGuard {
        fn drop(&mut self) {
            let _ = self.0.Close();
        }
    }

    pub(super) enum PollOutcome {
        Pending,
        Ready(Option<[u8; 4]>),
    }

    pub(super) struct WgcTargetSession {
        _item: GraphicsCaptureItem,
        pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        frame_arrived_token: Option<i64>,
        pool_size: SizeInt32,
        sample_points: Vec<(u32, u32)>,
        paint_tracker: ExposedPaintTracker,
    }

    impl WgcTargetSession {
        pub(super) fn open(
            ctx: &WgcContext,
            target: &ProbeTarget,
            shared: &Arc<ProbeShared>,
        ) -> Option<Self> {
            if target.hwnd == 0 || target.target_width <= 0 || target.target_height <= 0 {
                return None;
            }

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
            let handler = TypedEventHandler::new(move |_sender, _args| {
                let _guard = wake_shared
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                wake_shared.frame_signal.store(true, Ordering::Release);
                drop(_guard);
                wake_shared.wake.notify_one();
                Ok(())
            });
            let frame_arrived_token = pool.FrameArrived(&handler).ok();

            let session = match pool.CreateCaptureSession(&item) {
                Ok(session) => session,
                Err(_) => {
                    if let Some(token) = frame_arrived_token {
                        let _ = pool.RemoveFrameArrived(token);
                    }
                    let _ = pool.Close();
                    return None;
                }
            };

            // Never start WGC capture if the yellow capture border cannot be suppressed.
            if session.SetIsBorderRequired(false).is_err() {
                let _ = session.Close();
                if let Some(token) = frame_arrived_token {
                    let _ = pool.RemoveFrameArrived(token);
                }
                let _ = pool.Close();
                return None;
            }
            let _ = session.SetIsCursorCaptureEnabled(false);

            if session.StartCapture().is_err() {
                let _ = session.Close();
                if let Some(token) = frame_arrived_token {
                    let _ = pool.RemoveFrameArrived(token);
                }
                let _ = pool.Close();
                return None;
            }

            let sample_points = newly_exposed_sample_points(
                target.old_width,
                target.old_height,
                target.target_width,
                target.target_height,
            );

            Some(Self {
                _item: item,
                pool,
                session,
                frame_arrived_token,
                pool_size,
                sample_points,
                paint_tracker: ExposedPaintTracker::default(),
            })
        }

        pub(super) fn poll_ready(
            &mut self,
            ctx: &WgcContext,
            backend: &Win32Backend,
            target: &ProbeTarget,
            sample_buf: &mut Vec<[u8; 4]>,
        ) -> PollOutcome {
            let mut latest: Option<FrameGuard> = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                latest = Some(FrameGuard(frame));
            }
            let Some(frame) = latest else {
                return PollOutcome::Pending;
            };

            let Ok(content_size) = frame.0.ContentSize() else {
                return PollOutcome::Pending;
            };
            if content_size.Width <= 0 || content_size.Height <= 0 {
                return PollOutcome::Pending;
            }

            if content_size.Width > self.pool_size.Width
                || content_size.Height > self.pool_size.Height
            {
                let next_size = SizeInt32 {
                    Width: content_size.Width.max(self.pool_size.Width),
                    Height: content_size.Height.max(self.pool_size.Height),
                };
                if self
                    .pool
                    .Recreate(
                        &ctx.winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        next_size,
                    )
                    .is_ok()
                {
                    self.pool_size = next_size;
                }
            }

            let grew =
                target.target_width > target.old_width || target.target_height > target.old_height;
            let size_covers = content_size.Width >= target.target_width - SETTLE_TOLERANCE_PX
                && content_size.Height >= target.target_height - SETTLE_TOLERANCE_PX;
            let size_settled = if grew {
                size_covers
            } else {
                bounds_settled(
                    content_size.Width,
                    content_size.Height,
                    target.target_width,
                    target.target_height,
                ) || (size_covers
                    && backend.extended_frame_bounds(target.hwnd).is_some_and(|b| {
                        bounds_settled(b.width, b.height, target.target_width, target.target_height)
                    }))
            };
            if !size_settled {
                return PollOutcome::Pending;
            }

            let Ok(surface) = frame.0.Surface() else {
                return PollOutcome::Pending;
            };
            let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else {
                return PollOutcome::Pending;
            };
            let Ok(texture) = (unsafe { access.GetInterface::<ID3D11Texture2D>() }) else {
                return PollOutcome::Pending;
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            let valid_w = desc.Width.min(content_size.Width as u32);
            let valid_h = desc.Height.min(content_size.Height as u32);
            if valid_w == 0
                || valid_h == 0
                || (valid_w as i32) < target.target_width - SETTLE_TOLERANCE_PX
                || (valid_h as i32) < target.target_height - SETTLE_TOLERANCE_PX
            {
                return PollOutcome::Pending;
            }

            sample_buf.clear();
            let d3d_ctx = ctx.d3d11.immediate_context();
            let max_x = valid_w - 1;
            let max_y = valid_h - 1;
            for &(raw_x, raw_y) in &self.sample_points {
                let x = raw_x.min(max_x);
                let y = raw_y.min(max_y);
                let src_box = D3D11_BOX {
                    left: x,
                    top: y,
                    front: 0,
                    right: x + 1,
                    bottom: y + 1,
                    back: 1,
                };
                unsafe {
                    d3d_ctx.CopySubresourceRegion(
                        &ctx.staging,
                        0,
                        0,
                        0,
                        0,
                        &texture,
                        0,
                        Some(&src_box),
                    );
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    if d3d_ctx
                        .Map(&ctx.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .is_err()
                    {
                        return PollOutcome::Pending;
                    }
                    let px = *(mapped.pData as *const [u8; 4]);
                    d3d_ctx.Unmap(&ctx.staging, 0);
                    sample_buf.push(px);
                }
            }

            if self.paint_tracker.observe(sample_buf) {
                PollOutcome::Ready(pick_backdrop_bgra(sample_buf))
            } else {
                PollOutcome::Pending
            }
        }
    }

    impl Drop for WgcTargetSession {
        fn drop(&mut self) {
            let _ = self.session.Close();
            if let Some(token) = self.frame_arrived_token.take() {
                let _ = self.pool.RemoveFrameArrived(token);
            }
            let _ = self.pool.Close();
        }
    }

    pub(super) enum TargetTracker {
        Wgc(WgcTargetSession),
        Fallback { ticks_remaining: Option<u8> },
    }

    pub(super) struct TrackedTarget {
        pub(super) target: ProbeTarget,
        pub(super) tracker: TargetTracker,
    }

    pub(super) fn probe_target_fallback_ready(
        backend: &Win32Backend,
        target: &ProbeTarget,
    ) -> bool {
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
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    const ALL_POLICIES: [HandoffPolicy; 4] = [
        HandoffPolicy::Grow,
        HandoffPolicy::GrowCached,
        HandoffPolicy::Reshape,
        HandoffPolicy::Shrink,
    ];

    #[test]
    fn shrink_never_fades_early_even_when_marked_ready() {
        let start = 100 * NS_PER_MS;
        let duration = 310 * NS_PER_MS;
        let mut state = HandoffState::new(start, duration, HandoffPolicy::Shrink);

        let hold_86 = ((duration as u128) * 86 / 100) as u64;
        let expected_fade = duration - hold_86;

        // Marking ready at 10 ms MUST NOT trigger an early fade.
        assert_eq!(state.mark_ready(start + 10 * NS_PER_MS), None);
        assert!(state.is_waiting());
        assert_eq!(state.opacity(start + 10 * NS_PER_MS), 1.0);

        // Still opaque at 50 ms and 85% of transition duration.
        let t_50ms = start + 50 * NS_PER_MS;
        let t_85pct = start + ((duration as u128) * 85 / 100) as u64;
        assert_eq!(state.poll_transition(t_50ms), None);
        assert_eq!(state.opacity(t_50ms), 1.0);
        assert_eq!(state.poll_transition(t_85pct), None);
        assert_eq!(state.opacity(t_85pct), 1.0);
        assert_eq!(state.poll_transition(start + hold_86 - 1), None);
        assert_eq!(state.opacity(start + hold_86 - 1), 1.0);

        // At 86%, transitions smoothly into Fading across the final 14%.
        let fade_start = start + hold_86;
        assert_eq!(
            state.poll_transition(fade_start),
            Some((fade_start, expected_fade))
        );
        assert_eq!(state.opacity(fade_start), 1.0);

        let mut prev = 1.0_f32;
        for step in 1..10 {
            let t = fade_start + (expected_fade * step) / 10;
            let op = state.opacity(t);
            assert!(
                op < prev && op > 0.0,
                "expected smooth shrink fade at step {step}: prev={prev}, op={op}"
            );
            prev = op;
        }

        assert_eq!(state.opacity(start + duration), 0.0);
        assert_eq!(state.poll_transition(start + duration), None);
        assert_eq!(state, HandoffState::Live);
    }

    #[test]
    fn grow_live_and_reshape_cut_cleanly_at_zero_fade_on_readiness() {
        let start = 50 * NS_PER_MS;
        let duration = 310 * NS_PER_MS;

        for policy in [HandoffPolicy::Grow, HandoffPolicy::Reshape] {
            let mut state = HandoffState::new(start, duration, policy);
            let HandoffState::Waiting {
                min_hold_ns,
                fade_ns,
                ..
            } = state
            else {
                panic!("expected Waiting for {policy:?}");
            };
            assert_eq!(min_hold_ns, 0);
            assert_eq!(fade_ns, 0);
            assert_eq!(state.opacity(start + 12 * NS_PER_MS), 1.0);

            // Readiness cuts immediately to Live with fade_ns == 0 (zero crossfade).
            let ready_at = start + 18 * NS_PER_MS;
            assert_eq!(state.mark_ready(ready_at), Some((ready_at, 0)));
            assert_eq!(state, HandoffState::Live);
            assert!(!state.is_waiting());
            assert_eq!(state.opacity(ready_at), 0.0);
            assert_eq!(state.mark_ready(ready_at + NS_PER_MS), None);
            assert_eq!(state.poll_transition(ready_at + NS_PER_MS), None);
        }

        // Verify Fading with duration_ns == 0 also yields opacity 0.0 immediately.
        let zero_fade = HandoffState::Fading {
            start_ns: start,
            duration_ns: 0,
        };
        assert_eq!(zero_fade.opacity(start), 0.0);
    }

    #[test]
    fn grow_cached_respects_min_hold_and_ramps_smoothly() {
        let start = 100 * NS_PER_MS;
        let duration = 310 * NS_PER_MS;
        let mut state = HandoffState::new(start, duration, HandoffPolicy::GrowCached);
        let HandoffState::Waiting {
            min_hold_ns,
            fade_ns,
            ..
        } = state
        else {
            panic!("expected Waiting for GrowCached");
        };
        assert_eq!(min_hold_ns, 16 * NS_PER_MS);
        assert_eq!(fade_ns, 24 * NS_PER_MS);

        let early = start + 8 * NS_PER_MS;
        assert_eq!(state.mark_ready(early), None);
        assert!(state.is_waiting());
        assert_eq!(state.opacity(early), 1.0);

        let hold_end = start + min_hold_ns;
        assert_eq!(state.poll_transition(hold_end), Some((hold_end, fade_ns)));
        assert_eq!(state.opacity(hold_end), 1.0);

        let mut prev = 1.0_f32;
        for step in 1..10 {
            let t = hold_end + (fade_ns * step) / 10;
            let op = state.opacity(t);
            assert!(op < prev && op > 0.0);
            prev = op;
        }
        assert_eq!(state.opacity(hold_end + fade_ns), 0.0);
        assert_eq!(state.poll_transition(hold_end + fade_ns), None);
        assert_eq!(state, HandoffState::Live);
    }

    #[test]
    fn late_or_hung_app_never_stalls_past_max_hold_and_completes_before_transition_end() {
        let start = 50 * NS_PER_MS;
        for duration_ms in [105, 310, 520] {
            let duration = duration_ms * NS_PER_MS;
            for policy in ALL_POLICIES {
                let mut state = HandoffState::new(start, duration, policy);
                let HandoffState::Waiting {
                    max_hold_ns,
                    fade_ns,
                    ..
                } = state
                else {
                    panic!("expected Waiting");
                };

                if max_hold_ns > 0 {
                    assert_eq!(state.poll_transition(start + max_hold_ns - 1), None);
                    assert!(state.is_waiting());
                    assert_eq!(state.opacity(start + max_hold_ns - 1), 1.0);
                }

                let timeout_at = start + max_hold_ns;
                assert_eq!(
                    state.poll_transition(timeout_at),
                    Some((timeout_at, fade_ns))
                );
                assert!(
                    timeout_at + fade_ns <= start + duration,
                    "fade must complete by transition end for {policy:?} at {duration_ms}ms"
                );

                assert_eq!(state.poll_transition(start + duration), None);
                assert_eq!(state, HandoffState::Live);
                assert_eq!(state.opacity(start + duration), 0.0);
            }
        }
    }

    #[test]
    fn short_and_standard_durations_never_underflow_or_exceed_transition_duration() {
        let durations = [
            0,
            1,
            NS_PER_MS,
            50 * NS_PER_MS,
            105 * NS_PER_MS,
            310 * NS_PER_MS,
            520 * NS_PER_MS,
        ];

        for duration in durations {
            assert!(HandoffState::wait_cap_ns(duration) <= WAIT_CAP_MAX_NS);
            assert_eq!(
                HandoffState::wait_cap_ns(duration),
                (duration / 4).min(60 * NS_PER_MS)
            );

            for policy in ALL_POLICIES {
                let state = HandoffState::new(1_000, duration, policy);
                let HandoffState::Waiting {
                    min_hold_ns,
                    max_hold_ns,
                    fade_ns,
                    ..
                } = state
                else {
                    panic!("expected Waiting");
                };

                assert!(
                    min_hold_ns <= max_hold_ns,
                    "min_hold_ns ({min_hold_ns}) > max_hold_ns ({max_hold_ns}) for {policy:?} dur={duration}"
                );
                if duration >= 1 {
                    assert!(
                        max_hold_ns.saturating_add(fade_ns) <= duration,
                        "max_hold_ns ({max_hold_ns}) + fade_ns ({fade_ns}) > duration ({duration}) for {policy:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn newly_exposed_sample_points_cover_grown_bands_within_bounds() {
        // Width-only growth: every point must sit in [old_w..new_w) and inset from outer corners.
        let pts = newly_exposed_sample_points(800, 1000, 1600, 1000);
        assert!(!pts.is_empty());
        for &(x, y) in &pts {
            assert!((800..1600).contains(&x), "x={x} outside width band");
            assert!(
                x <= 1600 - 1 - 20,
                "x={x} not inset from outer right corner"
            );
            assert!((20..=1000 - 1 - 20).contains(&y), "y={y} not inset");
        }

        // Height-only growth: every point must sit in [old_h..new_h).
        let pts = newly_exposed_sample_points(1200, 600, 1200, 1400);
        assert!(!pts.is_empty());
        for &(x, y) in &pts {
            assert!((600..1400).contains(&y), "y={y} outside height band");
            assert!(
                y <= 1400 - 1 - 20,
                "y={y} not inset from outer bottom corner"
            );
            assert!((20..=1200 - 1 - 20).contains(&x), "x={x} not inset");
        }

        // 2-axis growth: covers both right band and bottom band.
        let pts = newly_exposed_sample_points(600, 400, 1200, 900);
        assert!(pts.iter().any(|&(x, _)| x >= 600));
        assert!(pts.iter().any(|&(_, y)| y >= 400));
        for &(x, y) in &pts {
            assert!(x < 1200 && y < 900);
            assert!(
                x >= 600 || y >= 400,
                "point ({x}, {y}) not in newly exposed region"
            );
        }

        // Narrow 1px and 4px growth bands stay strictly inside [0..new_w) x [0..new_h).
        for (ow, oh, nw, nh) in [(500, 500, 501, 500), (500, 500, 504, 504), (0, 0, 1, 1)] {
            let pts = newly_exposed_sample_points(ow, oh, nw, nh);
            assert!(!pts.is_empty());
            for &(x, y) in &pts {
                assert!(x < nw as u32 && y < nh as u32);
            }
        }

        // Neither axis grew (same-size / shrink): 4 interior 25%/75% points.
        let pts = newly_exposed_sample_points(1000, 800, 800, 600);
        assert_eq!(pts, vec![(200, 150), (600, 150), (200, 450), (600, 450)]);

        // Empty dimensions produce empty vector.
        assert!(newly_exposed_sample_points(100, 100, 0, 100).is_empty());
        assert!(newly_exposed_sample_points(100, 100, 100, 0).is_empty());
    }

    #[test]
    fn samples_cover_exposed_region_rejects_unpainted_alpha_zero_and_accepts_painted() {
        assert!(!samples_cover_exposed_region(&[]));
        assert!(!samples_cover_exposed_region(&[0, 0, 0, 0]));
        assert!(!samples_cover_exposed_region(&[255, 255, 0, 0])); // 50%
        assert!(!samples_cover_exposed_region(&[255, 255, 255, 255, 0, 0])); // 66.7%
        assert!(samples_cover_exposed_region(&[255, 255, 255, 0])); // 75%
        assert!(samples_cover_exposed_region(&[255, 255, 255, 255, 255, 0])); // 83.3%
        assert!(samples_cover_exposed_region(&[255, 255, 255, 255])); // 100%
        assert!(samples_cover_exposed_region(&[1, 1, 1, 1])); // any alpha > 0
    }

    #[test]
    fn samples_cover_exposed_region_bgra_rejects_alpha_zero_and_opaque_black_bar() {
        assert!(!samples_cover_exposed_region_bgra(&[]));
        // Unpainted transparent DComp strip.
        assert!(!samples_cover_exposed_region_bgra(&[
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
        ]));
        // Unpainted opaque black Electron resize gutter.
        assert!(!samples_cover_exposed_region_bgra(&[
            [0, 0, 0, 255],
            [0, 0, 0, 255],
            [0, 0, 0, 255],
            [0, 0, 0, 255],
        ]));
        // Dark-mode app with a non-black titlebar sample (e.g. Chrome on OLED-black page) passes.
        assert!(samples_cover_exposed_region_bgra(&[
            [36, 33, 32, 255],
            [0, 0, 0, 255],
            [0, 0, 0, 255],
            [0, 0, 0, 255],
        ]));
        // Fewer than 75% opaque pixels still fails even when non-black.
        assert!(!samples_cover_exposed_region_bgra(&[
            [30, 40, 50, 255],
            [30, 40, 50, 255],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
        ]));
        // Painted dark Electron editor passes.
        assert!(samples_cover_exposed_region_bgra(&[
            [20, 12, 9, 255],
            [20, 12, 9, 255],
            [20, 12, 9, 255],
            [0, 0, 0, 0],
        ]));
    }

    #[test]
    fn exposed_paint_tracker_rejects_flat_electron_background_until_real_ui_paints() {
        // Replays Antigravity's measured cross-DPI transfer sequence:
        // flat RGB(23, 24, 32) -> BGRA [32, 24, 23, 255] for 400 ms, then real UI.
        let mut tracker = ExposedPaintTracker::default();
        let flat_blank = [[32, 24, 23, 255]; 6];
        assert!(!tracker.observe(&flat_blank));
        assert!(!tracker.observe(&flat_blank));
        assert!(!tracker.observe(&flat_blank));

        // Real UI arrives with titlebar, editor, and status bar color variation.
        let painted_ui = [
            [61, 44, 51, 255],
            [68, 49, 61, 255],
            [52, 34, 41, 255],
            [61, 44, 51, 255],
            [68, 49, 61, 255],
            [52, 34, 41, 255],
        ];
        assert!(tracker.observe(&painted_ui));

        // A surface that transitions from alpha==0 to a solid non-black GPU present fires immediately.
        let mut dcomp = ExposedPaintTracker::default();
        assert!(!dcomp.observe(&[[0, 0, 0, 0]; 6]));
        assert!(dcomp.observe(&[[77, 179, 51, 255]; 6]));

        // A flat surface that repaints to a genuinely different solid color also fires.
        let mut solid_change = ExposedPaintTracker::default();
        assert!(!solid_change.observe(&[[32, 24, 23, 255]; 6]));
        assert!(solid_change.observe(&[[80, 60, 50, 255]; 6]));
    }

    #[test]
    fn pick_backdrop_bgra_prefers_painted_mode_ignores_alpha_zero_and_handles_empty() {
        assert_eq!(pick_backdrop_bgra(&[]), None);
        assert_eq!(
            pick_backdrop_bgra(&[[10, 20, 30, 0], [40, 50, 60, 0]]),
            None
        );
        // Ignores alpha == 0 samples and returns painted mode with alpha 255.
        assert_eq!(
            pick_backdrop_bgra(&[
                [0, 0, 0, 0],
                [30, 40, 50, 255],
                [220, 10, 10, 255],
                [30, 40, 50, 128],
            ]),
            Some([30, 40, 50, 255])
        );
        // Distinct opaque samples fall back to per-channel median with alpha 255.
        assert_eq!(
            pick_backdrop_bgra(&[[10, 100, 5, 255], [20, 150, 15, 255], [240, 200, 250, 255],]),
            Some([20, 150, 15, 255])
        );
        // Single painted sample keeps its BGR and forces alpha 255.
        assert_eq!(
            pick_backdrop_bgra(&[[77, 179, 51, 200]]),
            Some([77, 179, 51, 255])
        );
    }

    #[test]
    fn bounds_settled_respects_two_pixel_tolerance() {
        assert!(bounds_settled(1200, 800, 1200, 800));
        assert!(bounds_settled(1198, 802, 1200, 800));
        assert!(bounds_settled(1202, 798, 1200, 800));
        assert!(!bounds_settled(1197, 800, 1200, 800));
        assert!(!bounds_settled(1200, 803, 1200, 800));
    }

    #[test]
    fn redraw_probe_spawn_clear_and_drop_exits_cleanly() {
        let origin = Instant::now();
        let (tx, rx) = mpsc::channel();
        let probe = RedrawProbe::spawn(origin, move |ready| {
            let _ = tx.send(ready);
        });

        probe.clear();
        probe.track(
            1,
            vec![ProbeTarget {
                generation: 1,
                window: WindowId(7),
                hwnd: 0,
                old_width: 400,
                old_height: 300,
                target_width: 800,
                target_height: 600,
                deadline_ns: origin.elapsed().as_nanos() as u64 + 20 * NS_PER_MS,
            }],
        );
        probe.clear();

        let drop_start = Instant::now();
        drop(probe);
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "RedrawProbe::drop took too long"
        );
        assert!(rx.try_recv().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn wgc_probe_rejects_unpainted_dcomp_edge_and_fires_after_gpu_present() {
        use crate::render::clock::wait_for_compositor_clock;
        use std::ffi::c_void;
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
        use windows::Win32::Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::{
            DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2,
            IDXGISwapChain1,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE,
            PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOZORDER, SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WNDCLASSW,
            WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        unsafe extern "system" fn test_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        fn pump_messages() {
            unsafe {
                let mut msg = Default::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        fn clear_and_present(
            d3d11: &crate::render::d3d11::D3d11Context,
            swap_chain: &IDXGISwapChain1,
            color: [f32; 4],
        ) {
            unsafe {
                let back_buf: ID3D11Texture2D =
                    swap_chain.GetBuffer(0).expect("swapchain backbuffer");
                let mut rtv: Option<ID3D11RenderTargetView> = None;
                d3d11
                    .device()
                    .CreateRenderTargetView(&back_buf, None, Some(&mut rtv))
                    .expect("create RTV");
                let rtv = rtv.expect("RTV present");
                d3d11
                    .immediate_context()
                    .ClearRenderTargetView(&rtv, &color);
                swap_chain
                    .Present(0, Default::default())
                    .ok()
                    .expect("present");
            }
        }

        let old_w = 240_i32;
        let old_h = 200_i32;
        let new_w = 520_i32;
        let new_h = 200_i32;

        let hinstance = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let class_name = w!("MotionWmWgcProbeTestWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(test_wndproc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };

        struct WindowGuard {
            hwnd: HWND,
            class_name: PCWSTR,
            hinstance: windows::Win32::Foundation::HMODULE,
        }
        impl Drop for WindowGuard {
            fn drop(&mut self) {
                unsafe {
                    if !self.hwnd.0.is_null() {
                        let _ = DestroyWindow(self.hwnd);
                    }
                    let _ = UnregisterClassW(self.class_name, Some(self.hinstance.into()));
                }
            }
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                class_name,
                w!("MotionWM WGC Probe Test"),
                WS_POPUP,
                40,
                40,
                old_w,
                old_h,
                None,
                None,
                Some(hinstance.into()),
                None::<*const c_void>,
            )
        }
        .expect("create disposable DComp test window");
        let _guard = WindowGuard {
            hwnd,
            class_name,
            hinstance,
        };

        let d3d11 = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");
        let adapter = unsafe { d3d11.dxgi_device().GetAdapter() }.expect("DXGI adapter");
        let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }.expect("IDXGIFactory2");
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: old_w as u32,
            Height: old_h as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain =
            unsafe { factory.CreateSwapChainForComposition(d3d11.device(), &desc, None) }
                .expect("CreateSwapChainForComposition");

        let dcomp: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(d3d11.dxgi_device()) }.expect("DComp device");
        let target = unsafe { dcomp.CreateTargetForHwnd(hwnd, true) }.expect("DComp target");
        let visual = unsafe { dcomp.CreateVisual() }.expect("DComp visual");
        unsafe {
            visual.SetContent(&swap_chain).expect("SetContent");
            target.SetRoot(&visual).expect("SetRoot");
        }
        clear_and_present(&d3d11, &swap_chain, [0.1, 0.4, 0.8, 1.0]);
        unsafe {
            dcomp.Commit().expect("initial DComp commit");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        pump_messages();
        let _ = wait_for_compositor_clock(32);

        // Resize the HWND WITHOUT resizing the DComp swapchain -> newly exposed
        // right band [240..520) has alpha == 0 on the GPU.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                new_w,
                new_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .expect("resize HWND");
        }
        pump_messages();

        let origin = Instant::now();
        let (tx, rx) = mpsc::channel();
        let probe = RedrawProbe::spawn(origin, move |ready| {
            let _ = tx.send(ready);
        });

        probe.track(
            42,
            vec![ProbeTarget {
                generation: 42,
                window: WindowId(99),
                hwnd: hwnd.0 as isize,
                old_width: old_w,
                old_height: old_h,
                target_width: new_w,
                target_height: new_h,
                deadline_ns: origin.elapsed().as_nanos() as u64 + 1_500 * NS_PER_MS,
            }],
        );

        // Pump messages for 60 ms while newly exposed right edge is unpainted (alpha == 0).
        let unpainted_start = Instant::now();
        while unpainted_start.elapsed() < Duration::from_millis(60) {
            pump_messages();
            assert!(
                rx.try_recv().is_err(),
                "RedrawProbe fired prematurely while DComp newly exposed edge was alpha == 0"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Now resize & present the DComp swapchain so the exposed edge becomes opaque.
        unsafe {
            swap_chain
                .ResizeBuffers(
                    2,
                    new_w as u32,
                    new_h as u32,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
                .expect("ResizeBuffers");
        }
        clear_and_present(&d3d11, &swap_chain, [0.2, 0.7, 0.3, 1.0]);
        unsafe {
            dcomp.Commit().expect("post-resize DComp commit");
        }

        let present_start = Instant::now();
        let mut received = None;
        while present_start.elapsed() < Duration::from_millis(150) {
            pump_messages();
            if let Ok(ready) = rx.try_recv() {
                received = Some(ready);
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }

        let ready = received.expect("RedrawProbe did not fire within 150 ms after GPU present");
        assert_eq!(ready.generation, 42);
        assert_eq!(ready.window, WindowId(99));
        let fill_bgra = ready
            .fill_bgra
            .expect("WGC readiness must report sampled painted interior BGRA color");
        // Clear color [R=0.2, G=0.7, B=0.3, A=1.0] in BGRA8 is [77, 179, 51, 255].
        let expected_bgra = [77_u8, 179, 51, 255];
        for ch in 0..4 {
            assert!(
                fill_bgra[ch].abs_diff(expected_bgra[ch]) <= 2,
                "fill_bgra channel {ch} mismatch: got {fill_bgra:?}, expected {expected_bgra:?}"
            );
        }

        probe.clear();
        drop(probe);
        // Drop DComp/DXGI objects cleanly before destroying the window.
        drop(visual);
        drop(target);
        drop(dcomp);
        drop(swap_chain);
        drop(d3d11);
    }
}

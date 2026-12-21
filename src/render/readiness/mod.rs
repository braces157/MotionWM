use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(windows)]
use super::win_capture;
pub use super::win_capture::SETTLE_TOLERANCE_PX;
#[cfg(any(windows, test))]
use super::win_capture::bounds_settled;
use crate::layout::WindowId;

const NS_PER_MS: u64 = 1_000_000;
const SHRINK_HOLD_NUM: u128 = 86;
const SHRINK_HOLD_DEN: u128 = 100;
const GROW_HOLD_NUM: u128 = 92;
const GROW_CACHED_MIN_HOLD_NS: u64 = 16 * NS_PER_MS;
const GROW_CACHED_FADE_NS: u64 = 24 * NS_PER_MS;
const WAIT_CAP_MAX_NS: u64 = 60 * NS_PER_MS;
const SAMPLE_EDGE_INSET_PX: u32 = 20;
// Two sample lines with three points each on each of two growing axes,
// plus optional 4 interior anchor points for narrow dark-footer transfers.
const MAX_SAMPLE_POINTS: usize = 2 * 3 * 2 + 4;
const PROBE_ACTIVE_WAIT_MS: u64 = 4;
const FLAT_SPREAD_TOLERANCE: u8 = 4;
/// Minimum QPC dwell after a valid full-size frame when a reversal has NOT yet
/// observed a transient narrow/blank resize (guards against stale pre-narrow frames).
#[cfg(windows)]
const REVERSAL_DWELL_100NS: i64 = 65 * 10_000;
/// Guard window from `submitted_100ns` before accepting a reversal frame that has
/// not yet observed a transient narrow/blank resize (delayed Electron narrow frames
/// were measured arriving up to 440–462 ms after rapid reversals).
#[cfg(windows)]
const REVERSAL_STALE_GUARD_100NS: i64 = 520 * 10_000;
/// Short confirmation dwell once a transient narrow/blank resize HAS been observed
/// and followed by a valid painted full-size frame.
#[cfg(windows)]
const REVERSAL_POST_TRANSIENT_DWELL_100NS: i64 = 32 * 10_000;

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
                let max_hold = transition_duration_ns.saturating_sub(fade);
                let min_hold = GROW_CACHED_MIN_HOLD_NS.min(max_hold);
                (min_hold, max_hold, fade)
            }
            HandoffPolicy::Grow | HandoffPolicy::Reshape => {
                let max_hold =
                    ((transition_duration_ns as u128) * GROW_HOLD_NUM / SHRINK_HOLD_DEN) as u64;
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

    /// Enforces a minimum hold floor (clamped to `max_hold_ns`) so cross-monitor
    /// `WM_DPICHANGED` transitions cannot false-fire on a stale pre-transfer frame.
    pub fn with_min_hold(mut self, floor_ns: u64) -> Self {
        if let Self::Waiting {
            min_hold_ns,
            max_hold_ns,
            ..
        } = &mut self
        {
            *min_hold_ns = (*min_hold_ns).max(floor_ns).min(*max_hold_ns);
        }
        self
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
    pub not_before_ns: u64,
    /// Start a new capture only after the preceding resize has had time to finish.
    pub defer_capture: bool,
    pub deadline_ns: u64,
}

/// GPU-resident window frame copied from WGC on the shared D3D11 device
/// with zero CPU full-frame readback.
#[cfg(windows)]
pub struct CapturedFrame {
    pub generation: u64,
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub frame_qpc_100ns: i64,
}

#[cfg(windows)]
unsafe impl Send for CapturedFrame {}

/// Readiness notification emitted once a tracked window has painted its newly
/// exposed pixels on the GPU (via WGC) or settled on the fallback path.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RedrawReady {
    pub generation: u64,
    pub window: WindowId,
    /// Representative painted interior BGRA color (`[b, g, r, 255]`) sampled
    /// from the captured WGC frame, or `None` on fallback / transparent frames.
    pub fill_bgra: Option<[u8; 4]>,
    /// Monotonic `origin`-relative timestamp (ns) of the actual captured WGC
    /// frame (`SystemRelativeTime`), or `None` when unavailable (fallback path).
    pub frame_ns: Option<u64>,
    /// True if WGC observed an intermediate narrow/blank frame flush before the
    /// final painted frame arrived.
    pub saw_transient: bool,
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

    let mut points = Vec::with_capacity(MAX_SAMPLE_POINTS);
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

/// Returns `true` iff `samples` has at least 75% `alpha > 0` pixels and is not
/// a flat dark unpainted fill (`max_rgb <= 48`, `chroma <= 16`, `spread <= 4`)
/// such as `#000000` or Electron's `BrowserWindow` `backgroundColor`
/// (`RGB(23, 24, 32)`) shown during `WM_DPICHANGED` or resize before the
/// renderer paints real UI.
pub fn samples_cover_exposed_region_bgra(samples: &[[u8; 4]]) -> bool {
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
    if !has_non_black || painted.saturating_mul(4) < samples.len().saturating_mul(3) {
        return false;
    }
    let spread = (max_bgr[0] - min_bgr[0])
        .max(max_bgr[1] - min_bgr[1])
        .max(max_bgr[2] - min_bgr[2]);
    spread > FLAT_SPREAD_TOLERANCE || !is_dark_blank_fill(min_bgr)
}

/// Validates narrow vertical-only growth (e.g. landscape -> portrait transfer
/// where only the bottom status/input strip is newly exposed) using exposed
/// points for opacity/non-black coverage and combined exposed + interior
/// anchors for UI color variation.
pub fn samples_cover_with_interior(exposed: &[[u8; 4]], interior: &[[u8; 4]]) -> bool {
    if samples_cover_exposed_region_bgra(exposed) {
        return true;
    }
    if exposed.is_empty() || interior.is_empty() {
        return false;
    }
    let mut painted = 0_usize;
    let mut has_non_black = false;
    for &[b, g, r, a] in exposed {
        if a > 0 {
            painted += 1;
            if (b | g | r) != 0 {
                has_non_black = true;
            }
        }
    }
    if !has_non_black || painted.saturating_mul(4) < exposed.len().saturating_mul(3) {
        return false;
    }
    samples_cover_exposed_region_bgra(interior)
}

fn is_dark_blank_fill(bgr: [u8; 3]) -> bool {
    let max = bgr[0].max(bgr[1]).max(bgr[2]);
    let min = bgr[0].min(bgr[1]).min(bgr[2]);
    max <= 48 && (max - min) <= 16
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

#[derive(Default)]
struct ProbeState {
    batch_seq: u64,
    targets: Vec<ProbeTarget>,
    #[cfg(windows)]
    submitted_100ns: Option<i64>,
    #[cfg(windows)]
    invalidate: bool,
    #[cfg(windows)]
    evict_windows: Vec<WindowId>,
}

struct ProbeShared {
    state: Mutex<ProbeState>,
    wake: Condvar,
    frame_signal: AtomicBool,
    shutdown: AtomicBool,
    #[cfg(windows)]
    captured_frames: Mutex<Vec<(WindowId, CapturedFrame)>>,
    #[cfg(all(windows, test))]
    reuse_count: std::sync::atomic::AtomicUsize,
}

/// Off-UI-thread GPU redraw readiness prober. Keeps up to six recently
/// painted WGC sessions warm across bursts and transfers, publishes GPU-only
/// frame snapshots on the shared D3D11 device, and sleeps indefinitely at rest.
pub struct RedrawProbe {
    shared: Arc<ProbeShared>,
    worker: Option<JoinHandle<()>>,
}

impl RedrawProbe {
    pub fn spawn<F>(origin: Instant, on_ready: F) -> Self
    where
        F: FnMut(RedrawReady) + Send + 'static,
    {
        #[cfg(windows)]
        {
            Self::spawn_with_gpu(origin, None, on_ready)
        }
        #[cfg(not(windows))]
        {
            Self::spawn_inner(origin, on_ready)
        }
    }

    #[cfg(windows)]
    pub fn spawn_with_gpu<F>(
        origin: Instant,
        shared_gpu: Option<crate::render::d3d11::D3d11Context>,
        mut on_ready: F,
    ) -> Self
    where
        F: FnMut(RedrawReady) + Send + 'static,
    {
        let shared = Arc::new(ProbeShared {
            state: Mutex::new(ProbeState::default()),
            wake: Condvar::new(),
            frame_signal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            captured_frames: Mutex::new(Vec::with_capacity(8)),
            #[cfg(all(windows, test))]
            reuse_count: Default::default(),
        });
        let worker_shared = Arc::clone(&shared);

        let worker = std::thread::Builder::new()
            .name("motionwm-redraw-probe".to_owned())
            .spawn(move || {
                run_probe_worker(worker_shared, origin, shared_gpu, &mut on_ready);
            })
            .expect("spawn redraw probe thread");

        Self {
            shared,
            worker: Some(worker),
        }
    }

    #[cfg(not(windows))]
    fn spawn_inner<F>(origin: Instant, mut on_ready: F) -> Self
    where
        F: FnMut(RedrawReady) + Send + 'static,
    {
        let shared = Arc::new(ProbeShared {
            state: Mutex::new(ProbeState::default()),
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

    /// Takes the most recently validated GPU frame for `(window, generation)`, if any.
    #[cfg(windows)]
    pub fn take_captured_frame(&self, window: WindowId, generation: u64) -> Option<CapturedFrame> {
        let mut frames = self
            .shared
            .captured_frames
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let idx = frames
            .iter()
            .position(|(id, frame)| *id == window && frame.generation == generation)?;
        Some(frames.swap_remove(idx).1)
    }

    /// Immediately releases any cached WGC session and captured GPU texture for
    /// a closed or minimized window.
    pub fn evict_window(&self, window: WindowId) {
        #[cfg(windows)]
        {
            if let Ok(mut frames) = self.shared.captured_frames.lock() {
                frames.retain(|(id, _)| *id != window);
            }
            let mut guard = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !guard.evict_windows.contains(&window) {
                guard.evict_windows.push(window);
            }
            guard.batch_seq = guard.batch_seq.wrapping_add(1);
            drop(guard);
            self.shared.wake.notify_one();
        }
        #[cfg(not(windows))]
        let _ = window;
    }

    /// Replaces the active probe batch and wakes the worker thread.
    pub fn track(&self, generation: u64, mut targets: Vec<ProbeTarget>) {
        for target in &mut targets {
            target.generation = generation;
        }
        self.submit(targets, false);
    }

    /// Retire this generation but let a subsequent resize reuse a painted session.
    pub fn finish(&self) {
        self.submit(Vec::new(), false);
    }

    /// Cancel probes and invalidate all cached sessions, even if another
    /// command arrives before the worker sees this reset.
    pub fn clear(&self) {
        self.submit(Vec::new(), true);
    }

    fn submit(&self, targets: Vec<ProbeTarget>, invalidate: bool) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.batch_seq = guard.batch_seq.wrapping_add(1);
        #[cfg(windows)]
        {
            guard.submitted_100ns = if targets.is_empty() {
                None
            } else {
                win_capture::qpc_100ns()
            };
            guard.invalidate |= invalidate;
        }
        #[cfg(not(windows))]
        let _ = invalidate;
        guard.targets = targets;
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
fn run_probe_worker<F>(
    shared: Arc<ProbeShared>,
    origin: Instant,
    shared_gpu: Option<crate::render::d3d11::D3d11Context>,
    on_ready: &mut F,
) where
    F: FnMut(RedrawReady),
{
    let _ro_guard = win_capture::RoInitGuard::init();
    let backend = crate::win32::Win32Backend::new();
    let wgc_ctx = wgc::WgcContext::new(shared_gpu);

    let mut active_batch_seq = 0_u64;
    let mut active: Vec<wgc::TrackedTarget> = Vec::new();
    let mut warm = wgc::SessionCache::default();
    let mut sample_buf: Vec<[u8; 4]> = Vec::with_capacity(MAX_SAMPLE_POINTS);

    loop {
        // Closing WGC can block on FrameArrived. Never release a session
        // while holding the mutex that callback takes.
        warm.expire(Instant::now());
        let next_batch = {
            let mut guard = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if active.is_empty()
                && guard.batch_seq == active_batch_seq
                && !shared.shutdown.load(Ordering::Acquire)
            {
                if let Some(expiry) = warm.next_expiry() {
                    let _ = shared
                        .wake
                        .wait_timeout(guard, expiry.saturating_duration_since(Instant::now()));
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
                    guard.submitted_100ns,
                    std::mem::take(&mut guard.invalidate),
                    std::mem::take(&mut guard.evict_windows),
                ))
            } else {
                None
            }
        };

        if let Some((new_targets, submitted, invalidate, evict_windows)) = next_batch {
            if invalidate {
                active.clear();
                warm = wgc::SessionCache::default();
                if let Ok(mut frames) = shared.captured_frames.lock() {
                    frames.clear();
                }
            }
            for win in evict_windows {
                active.retain(|entry| entry.target.window != win);
                warm.remove_window(win);
            }
            if !new_targets.is_empty() || invalidate {
                let mut previous = std::mem::take(&mut active);
                for target in new_targets {
                    if shared.shutdown.load(Ordering::Acquire)
                        || !is_current_batch(&shared, active_batch_seq)
                    {
                        break;
                    }
                    if origin.elapsed().as_nanos() as u64 >= target.deadline_ns {
                        continue;
                    }
                    let tracker = wgc_ctx
                        .as_ref()
                        .and_then(|ctx| {
                            let reused = submitted.and_then(|time| {
                                warm.take(&mut previous, &target)?
                                    .retarget(ctx, &target, time)
                            });
                            #[cfg(test)]
                            if reused.is_some() {
                                shared.reuse_count.fetch_add(1, Ordering::Relaxed);
                            }
                            reused.or_else(|| {
                                wgc::WgcTargetSession::open(ctx, &target, submitted, &shared)
                            })
                        })
                        .map_or(
                            wgc::TargetTracker::Fallback {
                                ticks_remaining: None,
                            },
                            |session| wgc::TargetTracker::Wgc(Box::new(session)),
                        );
                    active.push(wgc::TrackedTarget { target, tracker });
                }
                // Park any previously active WGC sessions that were not retargeted
                // in this batch so switching focus/windows keeps them warm.
                for leftover in previous {
                    if let wgc::TargetTracker::Wgc(session) = leftover.tracker {
                        warm.park(leftover.target, *session);
                    }
                }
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
                let expired = active.swap_remove(i);
                if let wgc::TargetTracker::Wgc(session) = expired.tracker {
                    warm.park(expired.target, *session);
                }
                continue;
            }
            if now_ns < active[i].target.not_before_ns {
                i += 1;
                continue;
            }

            let entry = &mut active[i];
            let target = entry.target;
            let outcome = match &mut entry.tracker {
                wgc::TargetTracker::Wgc(session) => {
                    wgc_ctx.as_ref().map_or(wgc::PollOutcome::Pending, |ctx| {
                        session.poll_ready(ctx, &backend, &target, origin, &mut sample_buf)
                    })
                }
                wgc::TargetTracker::Fallback { ticks_remaining } => match ticks_remaining {
                    Some(rem) => {
                        *rem = rem.saturating_sub(1);
                        if *rem == 0 {
                            wgc::PollOutcome::Ready {
                                fill_bgra: None,
                                frame_ns: None,
                                saw_transient: false,
                                captured: None,
                            }
                        } else {
                            wgc::PollOutcome::Pending
                        }
                    }
                    None => {
                        if win_capture::fallback_bounds_ready(
                            &backend,
                            target.hwnd,
                            target.target_width,
                            target.target_height,
                        ) {
                            *ticks_remaining = Some(2);
                        }
                        wgc::PollOutcome::Pending
                    }
                },
            };

            if let wgc::PollOutcome::Ready {
                fill_bgra,
                frame_ns,
                saw_transient,
                captured,
            } = outcome
            {
                // Publish GPU snapshot & emit readiness first so the UI thread
                // never waits behind WGC session housekeeping.
                let done = active.swap_remove(i);
                let target = done.target;
                if let Some(frame) = captured
                    && let Ok(mut frames) = shared.captured_frames.lock()
                {
                    if let Some((_, slot)) = frames.iter_mut().find(|(id, _)| *id == target.window)
                    {
                        *slot = frame;
                    } else {
                        if frames.len() >= 8 {
                            frames.remove(0);
                        }
                        frames.push((target.window, frame));
                    }
                }
                if !shared.shutdown.load(Ordering::Acquire)
                    && is_current_batch(&shared, active_batch_seq)
                {
                    on_ready(RedrawReady {
                        generation: target.generation,
                        window: target.window,
                        fill_bgra,
                        frame_ns,
                        saw_transient,
                    });
                }
                if let wgc::TargetTracker::Wgc(session) = done.tracker {
                    warm.park(target, *session);
                }
            } else {
                i += 1;
            }
        }

        if superseded || shared.shutdown.load(Ordering::Acquire) {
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
    use std::collections::VecDeque;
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
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::core::Interface;

    use super::{
        CapturedFrame, MAX_SAMPLE_POINTS, ProbeShared, ProbeTarget, REVERSAL_DWELL_100NS,
        REVERSAL_POST_TRANSIENT_DWELL_100NS, REVERSAL_STALE_GUARD_100NS, SETTLE_TOLERANCE_PX,
        bounds_settled, newly_exposed_sample_points, pick_backdrop_bgra,
        samples_cover_exposed_region_bgra, samples_cover_with_interior,
    };
    use crate::layout::WindowId;
    use crate::model::HandleFingerprint;
    use crate::render::d3d11::D3d11Context;
    use crate::render::win_capture::{FrameGuard, frame_qpc_to_origin_ns, qpc_100ns};
    use crate::win32::{PlatformBackend, Win32Backend};

    const WARM_TTL: Duration = Duration::from_millis(8000);
    const WARM_CAPACITY: usize = 6;

    #[derive(Default)]
    pub(super) struct SessionCache(VecDeque<(Instant, TrackedTarget)>);

    impl SessionCache {
        pub(super) fn park(&mut self, target: ProbeTarget, session: WgcTargetSession) {
            session.listening.store(false, Ordering::Release);
            // Replace any older parked session for the same window.
            self.0
                .retain(|(_, entry)| entry.target.window != target.window);
            if self.0.len() >= WARM_CAPACITY {
                self.0.pop_front();
            }
            self.0.push_back((
                Instant::now() + WARM_TTL,
                TrackedTarget {
                    target,
                    tracker: TargetTracker::Wgc(Box::new(session)),
                },
            ));
        }

        pub(super) fn remove_window(&mut self, window: WindowId) {
            self.0.retain(|(_, entry)| entry.target.window != window);
        }

        pub(super) fn next_expiry(&self) -> Option<Instant> {
            self.0.front().map(|(deadline, _)| *deadline)
        }

        pub(super) fn expire(&mut self, now: Instant) {
            while self.next_expiry().is_some_and(|deadline| deadline <= now) {
                self.0.pop_front();
            }
        }

        pub(super) fn take(
            &mut self,
            previous: &mut Vec<TrackedTarget>,
            target: &ProbeTarget,
        ) -> Option<WgcTargetSession> {
            let same = |entry: &TrackedTarget| {
                entry.target.window == target.window && entry.target.hwnd == target.hwnd
            };
            let entry = if let Some(index) = previous.iter().position(same) {
                previous.swap_remove(index)
            } else {
                self.expire(Instant::now());
                let index = self.0.iter().position(|(_, entry)| same(entry))?;
                self.0.remove(index)?.1
            };
            match entry.tracker {
                TargetTracker::Wgc(session) => Some(*session),
                TargetTracker::Fallback { .. } => None,
            }
        }
    }

    pub(super) struct WgcContext {
        d3d11: D3d11Context,
        shared_with_compositor: bool,
        winrt_device: IDirect3DDevice,
        interop: IGraphicsCaptureItemInterop,
        staging: ID3D11Texture2D,
    }

    impl WgcContext {
        pub(super) fn new(shared_gpu: Option<D3d11Context>) -> Option<Self> {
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

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: MAX_SAMPLE_POINTS as u32,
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
                shared_with_compositor,
                winrt_device,
                interop,
                staging,
            })
        }

        fn copy_gpu_snapshot(
            &self,
            generation: u64,
            src_texture: &ID3D11Texture2D,
            width: u32,
            height: u32,
            frame_qpc_100ns: i64,
        ) -> Option<CapturedFrame> {
            if !self.shared_with_compositor || width == 0 || height == 0 {
                return None;
            }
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
            let mut dst = None;
            unsafe {
                self.d3d11
                    .device()
                    .CreateTexture2D(&desc, None, Some(&mut dst))
                    .ok()?;
            }
            let dst = dst?;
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
            Some(CapturedFrame {
                generation,
                texture: dst,
                width,
                height,
                frame_qpc_100ns,
            })
        }
    }

    pub(super) enum PollOutcome {
        Pending,
        Ready {
            fill_bgra: Option<[u8; 4]>,
            frame_ns: Option<u64>,
            saw_transient: bool,
            captured: Option<CapturedFrame>,
        },
    }

    struct PendingConfirmation {
        first_qpc_100ns: i64,
        after_transient: bool,
        fill_bgra: Option<[u8; 4]>,
        frame_ns: Option<u64>,
        captured: Option<CapturedFrame>,
    }

    impl PendingConfirmation {
        fn is_satisfied(&self, now_qpc: i64, submitted_100ns: Option<i64>) -> bool {
            // On a rapid reversal (`ReversedGrowth`), NEVER accept readiness before
            // `REVERSAL_STALE_GUARD_100NS` (520 ms from submit), even if an early
            // starting-size or transient frame arrived at t=15 ms: Electron's delayed
            // narrow repaint was observed blanking the right half at 385–462 ms.
            let stale_guard_ok = submitted_100ns
                .is_none_or(|sub| now_qpc.saturating_sub(sub) >= REVERSAL_STALE_GUARD_100NS);
            let dwell = if self.after_transient {
                REVERSAL_POST_TRANSIENT_DWELL_100NS
            } else {
                REVERSAL_DWELL_100NS
            };
            stale_guard_ok && now_qpc.saturating_sub(self.first_qpc_100ns) >= dwell
        }
    }

    pub(super) struct WgcTargetSession {
        item: GraphicsCaptureItem,
        source: HandleFingerprint,
        listening: Arc<AtomicBool>,
        submitted_100ns: Option<i64>,
        last_frame_qpc_100ns: Option<i64>,
        saw_transient_resize: bool,
        pending_confirm: Option<PendingConfirmation>,
        pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        frame_arrived_token: Option<i64>,
        pool_size: SizeInt32,
        sample_points: Vec<(u32, u32)>,
        exposed_count: usize,
    }

    fn build_sample_plan(target: &ProbeTarget) -> (Vec<(u32, u32)>, usize) {
        let mut points = newly_exposed_sample_points(
            target.old_width,
            target.old_height,
            target.target_width,
            target.target_height,
        );
        let exposed_count = points.len();
        // On narrow vertical-only growth (e.g. primary -> portrait transfer where
        // only the bottom ~144 px footer strip is newly exposed), append 4 interior
        // anchors so a legitimate dark Electron status bar never false-timeouts.
        let narrow_vertical_only = target.target_width <= target.old_width
            && target.target_height > target.old_height
            && (target.target_height - target.old_height) <= 180
            && target.target_width > 0
            && target.target_height > 0;
        if narrow_vertical_only {
            let w = target.target_width as u32;
            let h = target.target_height as u32;
            for pt in [
                (w / 4, h / 4),
                ((w * 3) / 4, h / 4),
                (w / 4, h / 2),
                ((w * 3) / 4, h / 2),
            ] {
                if points.len() < MAX_SAMPLE_POINTS {
                    points.push(pt);
                }
            }
        }
        (points, exposed_count)
    }

    impl WgcTargetSession {
        pub(super) fn open(
            ctx: &WgcContext,
            target: &ProbeTarget,
            submitted: Option<i64>,
            shared: &Arc<ProbeShared>,
        ) -> Option<Self> {
            if target.hwnd == 0 || target.target_width <= 0 || target.target_height <= 0 {
                return None;
            }
            let source = HandleFingerprint {
                hwnd: target.hwnd,
                pid: Win32Backend::current_pid(target.hwnd)?,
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

            let (sample_points, exposed_count) = build_sample_plan(target);

            Some(Self {
                item,
                source,
                listening,
                submitted_100ns: if target.defer_capture {
                    submitted
                } else {
                    None
                },
                last_frame_qpc_100ns: None,
                saw_transient_resize: false,
                pending_confirm: None,
                pool,
                session,
                frame_arrived_token,
                pool_size,
                sample_points,
                exposed_count,
            })
        }

        pub(super) fn retarget(
            mut self,
            ctx: &WgcContext,
            target: &ProbeTarget,
            submitted: i64,
        ) -> Option<Self> {
            if !Win32Backend::new().is_window_valid(self.source) {
                return None;
            }
            let size = self.item.Size().ok()?;
            if size.Width <= 0 || size.Height <= 0 {
                return None;
            }
            let width = target.target_width.max(size.Width);
            let height = target.target_height.max(size.Height);
            if width > self.pool_size.Width || height > self.pool_size.Height {
                self.pool_size = SizeInt32 {
                    Width: width,
                    Height: height,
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
            let (sample_points, exposed_count) = build_sample_plan(target);
            self.sample_points = sample_points;
            self.exposed_count = exposed_count;
            self.submitted_100ns = Some(submitted);
            self.last_frame_qpc_100ns = None;
            self.saw_transient_resize = false;
            self.pending_confirm = None;
            self.listening.store(true, Ordering::Release);
            Some(self)
        }

        pub(super) fn poll_ready(
            &mut self,
            ctx: &WgcContext,
            backend: &Win32Backend,
            target: &ProbeTarget,
            origin: Instant,
            sample_buf: &mut Vec<[u8; 4]>,
        ) -> PollOutcome {
            let mut latest: Option<FrameGuard> = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                // Inspect intermediate frames' ContentSize so a queued narrow
                // resize followed immediately by a full frame still marks
                // `saw_transient_resize` instead of being silently dropped.
                if let Ok(sz) = frame.ContentSize()
                    && self.submitted_100ns.is_none_or(|sub| {
                        frame
                            .SystemRelativeTime()
                            .is_ok_and(|time| time.duration > sub)
                    })
                    && (sz.Width < target.target_width - SETTLE_TOLERANCE_PX
                        || sz.Height < target.target_height - SETTLE_TOLERANCE_PX)
                {
                    self.saw_transient_resize = true;
                    self.pending_confirm = None;
                }
                latest = Some(FrameGuard(frame));
            }
            let Some(frame) = latest else {
                // Static windows stop emitting WGC frames once painted. Confirm
                // a pending reversal candidate only once BOTH the stability dwell
                // AND (if no transient narrow/blank resize was observed) the stale
                // pre-narrow guard window have elapsed with no bad frame arriving.
                if let Some(pending) = &self.pending_confirm
                    && let Some(now_qpc) = qpc_100ns()
                    && pending.is_satisfied(now_qpc, self.submitted_100ns)
                {
                    let done = self.pending_confirm.take().unwrap();
                    return PollOutcome::Ready {
                        fill_bgra: done.fill_bgra,
                        frame_ns: done.frame_ns,
                        saw_transient: done.after_transient,
                        captured: done.captured,
                    };
                }
                return PollOutcome::Pending;
            };

            let frame_qpc = frame.0.SystemRelativeTime().ok().map(|t| t.duration);

            // A reused frame pool can still contain the previous generation's
            // final image, even with identical dimensions after a reversal.
            if let Some(start) = self.submitted_100ns
                && frame_qpc.is_none_or(|time| time <= start)
            {
                return PollOutcome::Pending;
            }
            if frame_qpc.is_some() && frame_qpc == self.last_frame_qpc_100ns {
                return PollOutcome::Pending;
            }
            self.last_frame_qpc_100ns = frame_qpc;

            let Ok(content_size) = frame.0.ContentSize() else {
                self.pending_confirm = None;
                return PollOutcome::Pending;
            };
            if content_size.Width <= 0 || content_size.Height <= 0 {
                self.pending_confirm = None;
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
                // An intermediate narrower/shorter frame arrived after SetWindowPos:
                // any queued pre-reversal resize has flushed, so clear any candidate.
                self.saw_transient_resize = true;
                self.pending_confirm = None;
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
                self.saw_transient_resize = true;
                self.pending_confirm = None;
                return PollOutcome::Pending;
            }

            sample_buf.clear();
            let count = self.sample_points.len();
            if count == 0 || count > MAX_SAMPLE_POINTS {
                return PollOutcome::Pending;
            }
            let max_x = valid_w - 1;
            let max_y = valid_h - 1;
            // Hold the shared D3D11 context lock across the tiny 1-row staging readback.
            {
                let _guard = ctx.d3d11.lock_context();
                let d3d_ctx = ctx.d3d11.immediate_context();
                for (index, &(raw_x, raw_y)) in self.sample_points.iter().enumerate() {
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
                            index as u32,
                            0,
                            0,
                            &texture,
                            0,
                            Some(&src_box),
                        );
                    }
                }
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                unsafe {
                    if d3d_ctx
                        .Map(&ctx.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .is_err()
                    {
                        return PollOutcome::Pending;
                    }
                    sample_buf.extend_from_slice(std::slice::from_raw_parts(
                        mapped.pData.cast::<[u8; 4]>(),
                        count,
                    ));
                    d3d_ctx.Unmap(&ctx.staging, 0);
                }
            }

            let covered = if self.exposed_count < sample_buf.len() {
                samples_cover_with_interior(
                    &sample_buf[..self.exposed_count],
                    &sample_buf[self.exposed_count..],
                )
            } else {
                samples_cover_exposed_region_bgra(sample_buf)
            };
            if !covered {
                self.saw_transient_resize = true;
                self.pending_confirm = None;
                return PollOutcome::Pending;
            }

            let fill_bgra =
                pick_backdrop_bgra(&sample_buf[..self.exposed_count.min(sample_buf.len())]);
            let qpc = frame_qpc.or_else(qpc_100ns).unwrap_or(0);
            let frame_ns = frame_qpc.and_then(|t| frame_qpc_to_origin_ns(origin, t));
            // Only export a GPU snapshot when exact captured dimensions match target
            // within tolerance so mismatched/DPI-transitional textures never enter cache.
            let exact_size = bounds_settled(
                valid_w as i32,
                valid_h as i32,
                target.target_width,
                target.target_height,
            );
            let captured = if exact_size {
                ctx.copy_gpu_snapshot(target.generation, &texture, valid_w, valid_h, qpc)
            } else {
                None
            };

            if target.defer_capture {
                // Adaptive reversal confirmation:
                // - If a transient narrow/blank resize ALREADY flushed (`saw_transient_resize`),
                //   confirm promptly after a short 32 ms quiet dwell.
                // - Otherwise, guard against delayed pre-reversal narrow frames until
                //   `REVERSAL_STALE_GUARD_100NS` (520 ms from submit) while staying ready
                //   to reset immediately if a blank/narrow frame arrives.
                let now_qpc = qpc_100ns().unwrap_or(qpc);
                if let Some(existing) = &mut self.pending_confirm {
                    existing.fill_bgra = fill_bgra;
                    existing.frame_ns = frame_ns;
                    existing.after_transient |= self.saw_transient_resize;
                    if captured.is_some() {
                        existing.captured = captured;
                    }
                    if existing.is_satisfied(now_qpc, self.submitted_100ns) {
                        let done = self.pending_confirm.take().unwrap();
                        return PollOutcome::Ready {
                            fill_bgra: done.fill_bgra,
                            frame_ns: done.frame_ns,
                            saw_transient: done.after_transient,
                            captured: done.captured,
                        };
                    }
                } else {
                    self.pending_confirm = Some(PendingConfirmation {
                        first_qpc_100ns: qpc,
                        after_transient: self.saw_transient_resize,
                        fill_bgra,
                        frame_ns,
                        captured,
                    });
                }
                return PollOutcome::Pending;
            }

            self.pending_confirm = None;
            PollOutcome::Ready {
                fill_bgra,
                frame_ns,
                saw_transient: self.saw_transient_resize,
                captured,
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
        Wgc(Box<WgcTargetSession>),
        Fallback { ticks_remaining: Option<u8> },
    }

    pub(super) struct TrackedTarget {
        pub(super) target: ProbeTarget,
        pub(super) tracker: TargetTracker,
    }
}

#[cfg(test)]
mod tests;

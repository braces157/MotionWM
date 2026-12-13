use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use crate::layout::WindowId;
use crate::render::clock::wait_for_compositor_clock;

const NS_PER_MS: u64 = 1_000_000;
const GROW_RESHAPE_FADE_NS: u64 = 36 * NS_PER_MS;
const SHRINK_FADE_NS: u64 = 44 * NS_PER_MS;
const GROW_RESHAPE_MIN_HOLD_NS: u64 = 16 * NS_PER_MS;
const SHRINK_MIN_HOLD_NS: u64 = 24 * NS_PER_MS;
const GROW_MAX_HOLD_CAP_NS: u64 = 220 * NS_PER_MS;
const RESHAPE_MAX_HOLD_CAP_NS: u64 = 180 * NS_PER_MS;

/// Pixel tolerance when checking whether a window's DWM extended frame bounds
/// have settled on the requested target dimensions.
pub const SETTLE_TOLERANCE_PX: i32 = 2;

/// Policy governing how long a frozen GPU snapshot is held before fading into
/// live window content during a tiled resize transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum HandoffPolicy {
    /// Target grows (or enters): hold frozen still until the app redraws, then
    /// quick-fade with a bounded max hold so a hung app still finishes cleanly.
    Grow,
    /// One axis grows while the other shrinks: hold frozen still until the app
    /// redraws, then quick-fade with a tighter max hold cap.
    Reshape,
    /// Target shrinks on both axes: hold frozen still until ready or near the
    /// end of the transition so fast apps hand off cleanly once resized.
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
        let fade_cap = (((transition_duration_ns as u128) * 3) / 10) as u64;
        let base_fade = match policy {
            HandoffPolicy::Grow | HandoffPolicy::Reshape => GROW_RESHAPE_FADE_NS,
            HandoffPolicy::Shrink => SHRINK_FADE_NS,
        };
        let fade_ns = base_fade.min(fade_cap).max(1);

        let available_hold = transition_duration_ns.saturating_sub(fade_ns);
        let max_hold_ns = match policy {
            HandoffPolicy::Grow => available_hold.min(GROW_MAX_HOLD_CAP_NS),
            HandoffPolicy::Reshape => available_hold.min(RESHAPE_MAX_HOLD_CAP_NS),
            HandoffPolicy::Shrink => available_hold,
        };

        let base_min_hold = match policy {
            HandoffPolicy::Grow | HandoffPolicy::Reshape => GROW_RESHAPE_MIN_HOLD_NS,
            HandoffPolicy::Shrink => SHRINK_MIN_HOLD_NS,
        };
        let min_hold_ns = base_min_hold.min(max_hold_ns);

        Self::Waiting {
            started_ns,
            min_hold_ns,
            max_hold_ns,
            fade_ns,
            ready_at_ns: None,
        }
    }

    /// Records that the target window finished redrawing at `now_ns`. If
    /// `min_hold_ns` has already elapsed, immediately transitions to `Fading`
    /// and returns `Some((start_ns, duration_ns))`.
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
            *self = Self::Fading {
                start_ns: now_ns,
                duration_ns: fade,
            };
            Some((now_ns, fade))
        } else {
            None
        }
    }

    /// Advances the state machine at `now_ns`:
    /// - `Waiting -> Fading` once ready and past `min_hold_ns`, or once
    ///   `max_hold_ns` elapses (returns `Some((start_ns, duration_ns))`).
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
                    *self = Self::Fading {
                        start_ns: now_ns,
                        duration_ns: fade_ns,
                    };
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
                if now_ns <= start_ns {
                    1.0
                } else if duration_ns == 0 {
                    0.0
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
    pub target_width: i32,
    pub target_height: i32,
    pub deadline_ns: u64,
}

/// Readiness notification emitted once a tracked window has settled its frame
/// bounds, drained synchronous resize/paint messages, and latched a DWM tick.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RedrawReady {
    pub generation: u64,
    pub window: WindowId,
}

struct ProbeState {
    batch_seq: u64,
    targets: Vec<ProbeTarget>,
}

struct ProbeShared {
    state: Mutex<ProbeState>,
    wake: Condvar,
    shutdown: AtomicBool,
}

/// Off-UI-thread redraw readiness prober. Sleeps indefinitely on a `Condvar`
/// when no targets are pending (zero wakeups, zero CPU at rest) and probes
/// window bounds + `WM_NULL` responsiveness without ever stalling the UI thread.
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
            shutdown: AtomicBool::new(false),
        });
        let worker_shared = Arc::clone(&shared);

        let worker = std::thread::Builder::new()
            .name("motionwm-redraw-probe".to_owned())
            .spawn(move || {
                #[cfg(windows)]
                let backend = crate::win32::Win32Backend::new();

                loop {
                    let (batch_seq, targets) = {
                        let mut guard = worker_shared
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        while guard.targets.is_empty()
                            && !worker_shared.shutdown.load(Ordering::Acquire)
                        {
                            guard = worker_shared
                                .wake
                                .wait(guard)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                        if worker_shared.shutdown.load(Ordering::Acquire) {
                            break;
                        }
                        (guard.batch_seq, guard.targets.clone())
                    };

                    let mut acked = Vec::new();
                    let mut remaining = Vec::with_capacity(targets.len());
                    let mut superseded = false;

                    for target in targets {
                        if worker_shared.shutdown.load(Ordering::Acquire)
                            || !is_current_batch(&worker_shared, batch_seq)
                        {
                            superseded = true;
                            break;
                        }

                        let now_ns = origin.elapsed().as_nanos() as u64;
                        if now_ns >= target.deadline_ns {
                            continue;
                        }

                        #[cfg(windows)]
                        let ready = probe_target_ready(&backend, &target);
                        #[cfg(not(windows))]
                        let ready = false;

                        if ready {
                            acked.push(target);
                        } else {
                            remaining.push(target);
                        }
                    }

                    if superseded || worker_shared.shutdown.load(Ordering::Acquire) {
                        continue;
                    }

                    if !acked.is_empty() {
                        // Wait one compositor tick so DWM latches the newly presented swapchain/buffer.
                        let _ = wait_for_compositor_clock(20);
                        if worker_shared.shutdown.load(Ordering::Acquire)
                            || !is_current_batch(&worker_shared, batch_seq)
                        {
                            continue;
                        }
                        for target in acked {
                            on_ready(RedrawReady {
                                generation: target.generation,
                                window: target.window,
                            });
                        }
                    }

                    let still_pending = {
                        let mut guard = worker_shared
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if guard.batch_seq == batch_seq {
                            guard.targets = remaining;
                            !guard.targets.is_empty()
                        } else {
                            false
                        }
                    };

                    if still_pending && !worker_shared.shutdown.load(Ordering::Acquire) {
                        let _ = wait_for_compositor_clock(16);
                    }
                }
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

    /// Clears all pending targets so the worker immediately returns to sleep.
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

#[cfg(windows)]
fn probe_target_ready(backend: &crate::win32::Win32Backend, target: &ProbeTarget) -> bool {
    use crate::win32::PlatformBackend;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
    };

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

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    const POLICIES: [HandoffPolicy; 3] = [
        HandoffPolicy::Grow,
        HandoffPolicy::Reshape,
        HandoffPolicy::Shrink,
    ];

    #[test]
    fn early_readiness_respects_min_hold_and_transitions_once_elapsed() {
        let start = 100 * NS_PER_MS;
        let duration = 310 * NS_PER_MS;

        for policy in POLICIES {
            let mut state = HandoffState::new(start, duration, policy);
            let HandoffState::Waiting {
                min_hold_ns,
                fade_ns,
                ..
            } = state
            else {
                panic!("expected initial Waiting state for {policy:?}");
            };
            assert!(min_hold_ns > 0);
            assert!(state.is_waiting());

            // Ready signal arriving before min_hold_ns must keep holding the frozen still.
            let early_now = start + min_hold_ns / 2;
            assert_eq!(state.mark_ready(early_now), None);
            assert!(state.is_waiting());
            assert_eq!(state.opacity(early_now), 1.0);

            // Polling before min_hold_ns still waits.
            assert_eq!(state.poll_transition(start + min_hold_ns - 1), None);
            assert!(state.is_waiting());

            // Once min_hold_ns elapses, poll_transition immediately enters Fading.
            let hold_end = start + min_hold_ns;
            assert_eq!(state.poll_transition(hold_end), Some((hold_end, fade_ns)));
            assert!(!state.is_waiting());
            assert_eq!(
                state,
                HandoffState::Fading {
                    start_ns: hold_end,
                    duration_ns: fade_ns,
                }
            );

            // Direct readiness at or after min_hold_ns transitions immediately.
            let mut immediate = HandoffState::new(start, duration, policy);
            let ready_at = start + min_hold_ns + 5 * NS_PER_MS;
            assert_eq!(immediate.mark_ready(ready_at), Some((ready_at, fade_ns)));
            assert_eq!(
                immediate,
                HandoffState::Fading {
                    start_ns: ready_at,
                    duration_ns: fade_ns,
                }
            );
            // Subsequent mark_ready calls are no-ops.
            assert_eq!(immediate.mark_ready(ready_at + NS_PER_MS), None);
        }
    }

    #[test]
    fn late_or_hung_app_never_stalls_past_max_hold_and_completes_before_transition_end() {
        let start = 50 * NS_PER_MS;
        for duration_ms in [105, 310, 520] {
            let duration = duration_ms * NS_PER_MS;
            for policy in POLICIES {
                let mut state = HandoffState::new(start, duration, policy);
                let HandoffState::Waiting {
                    max_hold_ns,
                    fade_ns,
                    ..
                } = state
                else {
                    panic!("expected Waiting");
                };

                // Still waiting 1 ns before max_hold_ns.
                if max_hold_ns > 0 {
                    assert_eq!(state.poll_transition(start + max_hold_ns - 1), None);
                    assert!(state.is_waiting());
                    assert_eq!(state.opacity(start + max_hold_ns - 1), 1.0);
                }

                // Hung app times out cleanly at max_hold_ns.
                let timeout_at = start + max_hold_ns;
                assert_eq!(
                    state.poll_transition(timeout_at),
                    Some((timeout_at, fade_ns))
                );
                assert!(
                    timeout_at + fade_ns <= start + duration,
                    "fade must complete by transition end for {policy:?} at {duration_ms}ms"
                );

                // At transition end, state transitions to Live with opacity 0.0.
                assert_eq!(state.poll_transition(start + duration), None);
                assert_eq!(state, HandoffState::Live);
                assert_eq!(state.opacity(start + duration), 0.0);
            }
        }
    }

    #[test]
    fn opacity_ramps_monotonically_from_one_to_zero() {
        let start = 10 * NS_PER_MS;
        let mut state = HandoffState::new(start, 310 * NS_PER_MS, HandoffPolicy::Grow);

        assert_eq!(state.opacity(0), 1.0);
        assert_eq!(state.opacity(start), 1.0);
        assert_eq!(state.opacity(start + 10 * NS_PER_MS), 1.0);

        let fade_start = start + 20 * NS_PER_MS;
        let (actual_start, fade_ns) = state
            .mark_ready(fade_start)
            .expect("ready after min_hold enters fading");
        assert_eq!(actual_start, fade_start);
        assert_eq!(state.opacity(fade_start), 1.0);

        let mut prev = 1.0_f32;
        for step in 1..10 {
            let t = fade_start + (fade_ns * step) / 10;
            let op = state.opacity(t);
            assert!(
                op < prev && op > 0.0,
                "expected strict monotonic decrease at step {step}: prev={prev}, op={op}"
            );
            prev = op;
        }

        let fade_end = fade_start + fade_ns;
        assert_eq!(state.opacity(fade_end), 0.0);
        assert_eq!(state.opacity(fade_end + 10 * NS_PER_MS), 0.0);

        assert_eq!(state.poll_transition(fade_end), None);
        assert_eq!(state, HandoffState::Live);
        assert_eq!(state.opacity(fade_end), 0.0);
        assert_eq!(state.opacity(0), 0.0);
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
            for policy in POLICIES {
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

                assert!(fade_ns >= 1, "fade_ns must be >= 1");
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
}

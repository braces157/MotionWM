use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

/// Status returned by one Windows compositor clock wait.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ClockWaitResult {
    /// Compositor tick arrived cleanly.
    Tick,
    /// Wakeup handle fired before next compositor tick (e.g., new command / stop).
    Signaled,
    /// Timed out waiting on the compositor clock.
    TimedOut,
}

/// Waits for the Windows compositor clock (`DCompositionWaitForCompositorClock`) off the UI thread.
#[cfg(windows)]
pub fn wait_for_compositor_clock(timeout_ms: u32) -> ClockWaitResult {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Graphics::DirectComposition::DCompositionWaitForCompositorClock;

    let res = unsafe { DCompositionWaitForCompositorClock(None, timeout_ms) };
    if res == WAIT_OBJECT_0.0 {
        ClockWaitResult::Tick
    } else if res == WAIT_TIMEOUT.0 {
        ClockWaitResult::TimedOut
    } else {
        ClockWaitResult::Signaled
    }
}

#[cfg(not(windows))]
pub fn wait_for_compositor_clock(timeout_ms: u32) -> ClockWaitResult {
    std::thread::sleep(std::time::Duration::from_millis(timeout_ms.min(8) as u64));
    ClockWaitResult::Tick
}

/// Requests or releases Windows compositor clock boost during active animations.
#[cfg(windows)]
pub fn set_compositor_clock_boost(enable: bool) -> bool {
    use windows::Win32::Graphics::DirectComposition::DCompositionBoostCompositorClock;
    unsafe { DCompositionBoostCompositorClock(enable) }.is_ok()
}

#[cfg(not(windows))]
pub fn set_compositor_clock_boost(_enable: bool) -> bool {
    true
}

/// Off-UI-thread frame pacer: sleeps completely at rest (zero wakeups, zero CPU),
/// requests compositor boost while active, and ensures at most one frame is pending.
pub struct CompositorPacer {
    state: Arc<PacerShared>,
    worker: Option<JoinHandle<()>>,
}

struct PacerShared {
    active: Mutex<bool>,
    wake: Condvar,
    shutdown: AtomicBool,
    pending_frame: AtomicBool,
    boosted: AtomicBool,
}

impl CompositorPacer {
    pub fn spawn<F>(mut on_tick: F) -> Self
    where
        F: FnMut(u64) + Send + 'static,
    {
        let state = Arc::new(PacerShared {
            active: Mutex::new(false),
            wake: Condvar::new(),
            shutdown: AtomicBool::new(false),
            pending_frame: AtomicBool::new(false),
            boosted: AtomicBool::new(false),
        });
        let worker_state = Arc::clone(&state);
        let origin = Instant::now();

        let worker = std::thread::Builder::new()
            .name("motionwm-compositor-clock".to_owned())
            .spawn(move || {
                loop {
                    // Sleep cleanly at rest with zero polling.
                    let is_active = {
                        let mut guard = worker_state
                            .active
                            .lock()
                            .expect("compositor pacer lock poisoned");
                        while !*guard && !worker_state.shutdown.load(Ordering::Acquire) {
                            if worker_state.boosted.swap(false, Ordering::AcqRel) {
                                let _ = set_compositor_clock_boost(false);
                            }
                            guard = worker_state
                                .wake
                                .wait(guard)
                                .expect("compositor pacer condvar wait poisoned");
                        }
                        *guard
                    };

                    if worker_state.shutdown.load(Ordering::Acquire) {
                        if worker_state.boosted.swap(false, Ordering::AcqRel) {
                            let _ = set_compositor_clock_boost(false);
                        }
                        break;
                    }

                    if !is_active {
                        continue;
                    }

                    if !worker_state.boosted.swap(true, Ordering::AcqRel) {
                        let _ = set_compositor_clock_boost(true);
                    }

                    // Pace at most one pending frame per compositor tick.
                    let _ = wait_for_compositor_clock(32);
                    if worker_state.shutdown.load(Ordering::Acquire) {
                        continue;
                    }
                    if !worker_state.pending_frame.swap(true, Ordering::AcqRel) {
                        let now_ns = origin.elapsed().as_nanos() as u64;
                        on_tick(now_ns);
                    }
                }
            })
            .expect("spawn compositor clock thread");

        Self {
            state,
            worker: Some(worker),
        }
    }

    pub fn set_active(&self, active: bool) {
        let mut guard = self
            .state
            .active
            .lock()
            .expect("compositor pacer lock poisoned");
        if *guard != active {
            *guard = active;
            self.state.wake.notify_one();
        }
    }

    /// Marks the currently pending UI frame as consumed so the next tick can be scheduled.
    pub fn complete_pending_frame(&self) {
        self.state.pending_frame.store(false, Ordering::Release);
    }

    pub fn is_boosted(&self) -> bool {
        self.state.boosted.load(Ordering::Acquire)
    }
}

impl Drop for CompositorPacer {
    fn drop(&mut self) {
        let guard = self
            .state
            .active
            .lock()
            .expect("compositor pacer lock poisoned");
        self.state.shutdown.store(true, Ordering::Release);
        drop(guard);
        self.state.wake.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

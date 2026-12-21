use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::layout::Rect;

/// Unique native window class name for disposable MotionWM lab surfaces.
/// Styled with WS_POPUP + WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST so
/// GlazeWM and Windows task switching ignore these windows and they never steal focus.
pub const LAB_WINDOW_CLASS: &str = "MotionWM_Lab_OwnedSurface_V1";

/// Named Win32 event allowing an external `--stop` invocation to halt a running lab.
pub const LAB_STOP_EVENT_NAME: &str = "Local\\MotionWM_Lab_Stop_V1";

/// Maximum overdue grace period (ms) before the independent watchdog forcibly hides
/// a stalled preview (matches PLAN.md P02 / docs/EXPERIMENTS.md).
pub const WATCHDOG_OVERDUE_GRACE_MS: u64 = 350;

/// Observation tolerance (ms) for external visibility checks (matches PLAN.md P02).
pub const OBSERVATION_TOLERANCE_MS: u64 = 50;

/// Default lab transfer duration (ms) used for P02 timing budgets.
pub const LAB_TRANSFER_DURATION_MS: u64 = 240;

/// Exit code emitted when the watchdog terminates a deliberately blocked UI lab drill.
pub const WATCHDOG_STALL_EXIT_CODE: u8 = 3;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum LabLifecycleState {
    Idle,
    Active {
        generation: u64,
        started_ms: u64,
        scheduled_end_ms: u64,
        watchdog_deadline_ms: u64,
        track_count: usize,
    },
    Shutdown,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum LifecycleAction {
    NoOp,
    ShowPreview {
        generation: u64,
    },
    UpdatePreview {
        generation: u64,
    },
    HidePreview {
        generation: u64,
        reason: DismissReason,
    },
    ForceWatchdogKill {
        generation: u64,
        overdue_ms: u64,
    },
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum DismissReason {
    Completed,
    Cancelled,
    SourcesGone,
    Shutdown,
    WatchdogExpired,
}

/// Pure, deterministic state machine governing preview overlay lifetimes and stale-callback safety.
#[derive(Clone, Debug)]
pub struct PreviewLifecycle {
    generation: u64,
    active_sources: Vec<u64>,
    state: LabLifecycleState,
}

impl Default for PreviewLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewLifecycle {
    pub fn new() -> Self {
        Self {
            generation: 0,
            active_sources: Vec::new(),
            state: LabLifecycleState::Idle,
        }
    }

    pub fn state(&self) -> LabLifecycleState {
        self.state
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_visible(&self) -> bool {
        matches!(self.state, LabLifecycleState::Active { .. })
    }

    pub fn active_sources(&self) -> &[u64] {
        &self.active_sources
    }

    /// Starts or immediately retargets an active preview with a strictly newer generation.
    pub fn start_or_retarget(
        &mut self,
        now_ms: u64,
        duration_ms: u64,
        sources: &[u64],
    ) -> LifecycleAction {
        if matches!(self.state, LabLifecycleState::Shutdown) {
            return LifecycleAction::NoOp;
        }
        if sources.is_empty() {
            return self.cancel();
        }
        self.generation += 1;
        let was_active = self.is_visible();
        self.active_sources.clear();
        self.active_sources.extend_from_slice(sources);
        let scheduled_end_ms = now_ms.saturating_add(duration_ms);
        let watchdog_deadline_ms = scheduled_end_ms.saturating_add(WATCHDOG_OVERDUE_GRACE_MS);
        self.state = LabLifecycleState::Active {
            generation: self.generation,
            started_ms: now_ms,
            scheduled_end_ms,
            watchdog_deadline_ms,
            track_count: self.active_sources.len(),
        };
        if was_active {
            LifecycleAction::UpdatePreview {
                generation: self.generation,
            }
        } else {
            LifecycleAction::ShowPreview {
                generation: self.generation,
            }
        }
    }

    /// Extends the active preview's scheduled end and watchdog deadline when a
    /// deferred transition launches after waiting for initial destination pixels.
    pub fn extend_deadline(&mut self, scheduled_end_ms: u64) {
        if let LabLifecycleState::Active {
            scheduled_end_ms: cur_end,
            watchdog_deadline_ms,
            ..
        } = &mut self.state
            && scheduled_end_ms > *cur_end
        {
            *cur_end = scheduled_end_ms;
            *watchdog_deadline_ms = scheduled_end_ms.saturating_add(WATCHDOG_OVERDUE_GRACE_MS);
        }
    }

    /// Processes a normal completion callback tagged with `callback_generation`.
    /// Obsolete callbacks (`callback_generation != current`) are strictly ignored.
    pub fn on_complete_callback(&mut self, callback_generation: u64) -> LifecycleAction {
        match self.state {
            LabLifecycleState::Active { generation, .. } if generation == callback_generation => {
                self.active_sources.clear();
                self.state = LabLifecycleState::Idle;
                LifecycleAction::HidePreview {
                    generation,
                    reason: DismissReason::Completed,
                }
            }
            _ => LifecycleAction::NoOp,
        }
    }

    /// Processes a tick/deadline check at monotonic timestamp `now_ms`.
    /// `callback_generation` guards against obsolete timer callbacks.
    pub fn on_deadline_check(&mut self, callback_generation: u64, now_ms: u64) -> LifecycleAction {
        match self.state {
            LabLifecycleState::Active {
                generation,
                scheduled_end_ms,
                watchdog_deadline_ms,
                ..
            } if generation == callback_generation => {
                if now_ms >= watchdog_deadline_ms {
                    let overdue_ms = now_ms.saturating_sub(scheduled_end_ms);
                    self.active_sources.clear();
                    self.state = LabLifecycleState::Idle;
                    LifecycleAction::ForceWatchdogKill {
                        generation,
                        overdue_ms,
                    }
                } else if now_ms >= scheduled_end_ms {
                    self.active_sources.clear();
                    self.state = LabLifecycleState::Idle;
                    LifecycleAction::HidePreview {
                        generation,
                        reason: DismissReason::Completed,
                    }
                } else {
                    LifecycleAction::NoOp
                }
            }
            _ => LifecycleAction::NoOp,
        }
    }

    /// External watchdog poll that does not rely on UI callbacks.
    pub fn poll_watchdog(&mut self, now_ms: u64) -> LifecycleAction {
        match self.state {
            LabLifecycleState::Active {
                generation,
                scheduled_end_ms,
                watchdog_deadline_ms,
                ..
            } if now_ms >= watchdog_deadline_ms => {
                let overdue_ms = now_ms.saturating_sub(scheduled_end_ms);
                self.active_sources.clear();
                self.state = LabLifecycleState::Idle;
                LifecycleAction::ForceWatchdogKill {
                    generation,
                    overdue_ms,
                }
            }
            _ => LifecycleAction::NoOp,
        }
    }

    /// Removes a source handle that disappeared mid-transition.
    /// If no active sources remain, immediately hides the preview.
    pub fn on_source_disappeared(&mut self, source_id: u64) -> LifecycleAction {
        let LabLifecycleState::Active {
            generation,
            started_ms,
            scheduled_end_ms,
            watchdog_deadline_ms,
            ..
        } = self.state
        else {
            return LifecycleAction::NoOp;
        };

        let prev_len = self.active_sources.len();
        self.active_sources.retain(|&id| id != source_id);
        if self.active_sources.len() == prev_len {
            return LifecycleAction::NoOp;
        }
        if self.active_sources.is_empty() {
            self.state = LabLifecycleState::Idle;
            LifecycleAction::HidePreview {
                generation,
                reason: DismissReason::SourcesGone,
            }
        } else {
            self.state = LabLifecycleState::Active {
                generation,
                started_ms,
                scheduled_end_ms,
                watchdog_deadline_ms,
                track_count: self.active_sources.len(),
            };
            LifecycleAction::UpdatePreview { generation }
        }
    }

    pub fn cancel(&mut self) -> LifecycleAction {
        match self.state {
            LabLifecycleState::Active { generation, .. } => {
                self.active_sources.clear();
                self.state = LabLifecycleState::Idle;
                LifecycleAction::HidePreview {
                    generation,
                    reason: DismissReason::Cancelled,
                }
            }
            _ => LifecycleAction::NoOp,
        }
    }

    pub fn shutdown(&mut self) -> LifecycleAction {
        let prev = self.state;
        self.active_sources.clear();
        self.state = LabLifecycleState::Shutdown;
        match prev {
            LabLifecycleState::Active { generation, .. } => LifecycleAction::HidePreview {
                generation,
                reason: DismissReason::Shutdown,
            },
            _ => LifecycleAction::NoOp,
        }
    }
}

/// Computes a safe, non-intrusive test patch inside a monitor's usable rectangle.
pub fn nonactivating_test_patch(usable: Rect) -> Rect {
    let width = (usable.width / 4).clamp(160, 480).min(usable.width.max(0));
    let height = (usable.height / 5)
        .clamp(120, 320)
        .min(usable.height.max(0));
    let x = usable.x + (usable.width - width) / 2;
    let y = usable.y + (usable.height - height) / 2;
    Rect::new(x, y, width, height)
}

/// External observation record of native window visibility at a monotonic timestamp.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct VisibilitySample {
    pub elapsed_ms: u64,
    pub any_visible: bool,
    pub visible_count: usize,
}

#[derive(Clone, Debug)]
pub struct VisibilitySummary {
    pub samples: Vec<VisibilitySample>,
    pub first_visible_ms: Option<u64>,
    pub last_visible_ms: Option<u64>,
    pub max_continuous_visible_ms: u64,
}

impl VisibilitySummary {
    pub fn from_samples(samples: Vec<VisibilitySample>) -> Self {
        let mut first_visible_ms = None;
        let mut last_visible_ms = None;
        let mut run_start: Option<u64> = None;
        let mut max_continuous_visible_ms = 0u64;

        for s in &samples {
            if s.any_visible {
                if first_visible_ms.is_none() {
                    first_visible_ms = Some(s.elapsed_ms);
                }
                last_visible_ms = Some(s.elapsed_ms);
                let start = *run_start.get_or_insert(s.elapsed_ms);
                max_continuous_visible_ms =
                    max_continuous_visible_ms.max(s.elapsed_ms.saturating_sub(start));
            } else {
                run_start = None;
            }
        }

        Self {
            samples,
            first_visible_ms,
            last_visible_ms,
            max_continuous_visible_ms,
        }
    }

    pub fn observed_visible_span_ms(&self) -> Option<u64> {
        Some(self.last_visible_ms?.saturating_sub(self.first_visible_ms?))
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum LabError {
    WindowCreationFailed(String),
    StopSignalFailed(String),
    UnsupportedPlatform,
}

impl fmt::Display for LabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowCreationFailed(msg) => write!(f, "lab window creation failed: {msg}"),
            Self::StopSignalFailed(msg) => write!(f, "lab stop signal failed: {msg}"),
            Self::UnsupportedPlatform => write!(f, "native visual lab requires Windows"),
        }
    }
}

impl std::error::Error for LabError {}

/// Disposable Win32 nonactivating owned surface used only by `motionwm-lab` opt-in visual drills.
#[cfg(windows)]
pub struct DisposableSurface {
    hwnd_raw: isize,
    rect: Rect,
}

#[cfg(windows)]
impl DisposableSurface {
    /// Creates a hidden, nonactivating, click-through tool window ignored by GlazeWM.
    pub fn create(rect: Rect, click_through: bool) -> Result<Self, LabError> {
        Self::create_inner(rect, click_through, false)
    }

    /// Creates a DirectComposition host window with `WS_EX_NOREDIRECTIONBITMAP`
    /// so DWM does not allocate an unused full-monitor GDI redirection bitmap.
    pub fn create_dcomp(rect: Rect) -> Result<Self, LabError> {
        Self::create_inner(rect, true, true)
    }

    fn create_inner(
        rect: Rect,
        click_through: bool,
        no_redirection: bool,
    ) -> Result<Self, LabError> {
        use std::sync::Once;
        use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassExW, WINDOW_EX_STYLE, WNDCLASSEXW,
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
        };
        use windows::core::PCWSTR;

        static REGISTER: Once = Once::new();
        let class_wide: Vec<u16> = LAB_WINDOW_CLASS
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe extern "system" fn lab_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .map(Into::into)
            .map_err(|e| LabError::WindowCreationFailed(e.to_string()))?;

        REGISTER.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(lab_wnd_proc),
                hInstance: hinstance,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
                lpszClassName: PCWSTR(class_wide.as_ptr()),
                ..Default::default()
            };
            let _ = unsafe { RegisterClassExW(&wc) };
        });

        let mut ex_style: WINDOW_EX_STYLE =
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED;
        if no_redirection {
            ex_style |= WS_EX_NOREDIRECTIONBITMAP;
        }
        if click_through {
            ex_style |= WS_EX_TRANSPARENT;
        }

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(class_wide.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| LabError::WindowCreationFailed(e.to_string()))?;

        use windows::Win32::Graphics::Dwm::{
            DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
        };
        let disabled = 1u32;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&disabled as *const u32).cast(),
                4,
            )
        };
        Ok(Self {
            hwnd_raw: hwnd.0 as isize,
            rect,
        })
    }

    pub fn raw_handle(&self) -> isize {
        self.hwnd_raw
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn show_no_activate(&self) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
        let _ = unsafe { ShowWindow(HWND(self.hwnd_raw as *mut _), SW_SHOWNOACTIVATE) };
    }

    pub fn hide(&self) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
        let _ = unsafe { ShowWindow(HWND(self.hwnd_raw as *mut _), SW_HIDE) };
    }

    pub fn is_native_visible(&self) -> bool {
        is_native_hwnd_visible(self.hwnd_raw)
    }
}

#[cfg(windows)]
impl Drop for DisposableSurface {
    fn drop(&mut self) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow};
        let hwnd = HWND(self.hwnd_raw as *mut _);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// External native handle visibility check (`IsWindow && IsWindowVisible && !DWMWA_CLOAKED`).
#[cfg(windows)]
pub fn is_native_hwnd_visible(hwnd_raw: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};

    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        hr.is_err() || cloaked == 0
    }
}

#[cfg(not(windows))]
pub fn is_native_hwnd_visible(_hwnd_raw: isize) -> bool {
    false
}

/// Signals any active `motionwm-lab` instance to stop immediately via the named Win32 event.
#[cfg(windows)]
pub fn signal_lab_stop() -> Result<bool, LabError> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::core::PCWSTR;

    let name: Vec<u16> = LAB_STOP_EVENT_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => {
            let res = unsafe { SetEvent(handle) };
            let _ = unsafe { CloseHandle(handle) };
            res.map_err(|e| LabError::StopSignalFailed(e.to_string()))?;
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

#[cfg(not(windows))]
pub fn signal_lab_stop() -> Result<bool, LabError> {
    Err(LabError::UnsupportedPlatform)
}

/// Spawns an external visibility observer thread that samples native `HWND` visibility
/// on a monotonic clock independent of the UI thread.
pub fn spawn_visibility_observer(
    handles: Vec<isize>,
    stop_flag: Arc<AtomicBool>,
    poll_interval: Duration,
    max_duration: Duration,
) -> std::thread::JoinHandle<VisibilitySummary> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut samples = Vec::with_capacity(256);
        while !stop_flag.load(Ordering::Acquire) && start.elapsed() < max_duration {
            let visible_count = handles
                .iter()
                .filter(|&&h| is_native_hwnd_visible(h))
                .count();
            samples.push(VisibilitySample {
                elapsed_ms: start.elapsed().as_millis() as u64,
                any_visible: visible_count > 0,
                visible_count,
            });
            std::thread::sleep(poll_interval);
        }
        VisibilitySummary::from_samples(samples)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_deadline_prevents_premature_watchdog_kill_after_deferred_launch() {
        let mut lifecycle = PreviewLifecycle::new();
        let _ = lifecycle.start_or_retarget(0, 180, &[1]);
        // Without extending, 530 ms (= 180 + 350 grace) would trigger ForceWatchdogKill.
        // Deferred launch at 360 ms shifts scheduled_end_ms to 540 ms -> watchdog to 890 ms.
        lifecycle.extend_deadline(540);
        assert_eq!(lifecycle.poll_watchdog(530), LifecycleAction::NoOp);
        assert_eq!(lifecycle.poll_watchdog(560), LifecycleAction::NoOp);
        assert!(matches!(
            lifecycle.poll_watchdog(890),
            LifecycleAction::ForceWatchdogKill { .. }
        ));
    }
}

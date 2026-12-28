use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
#[cfg(windows)]
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
};

use crate::commands::ManagerCommand;
use crate::input::{
    Grab, HotkeyRouter, InputAction, KeyDecision, KeyEvent, KeyboardInput, StartMask, Wheel,
    WheelArea, vk,
};

// Only the first quick chord may use an unconfirmed Win press for actions
// other than switching workspaces (in particular, closing a window).
const WIN_SNAPSHOT_GRACE_MS: u32 = 100;

#[derive(Default)]
struct LeftWin {
    last_hook: Option<(u32, bool)>,
    raw_down: bool,
    confirmed_at: Option<u32>,
    first: bool,
}

struct HookState {
    router: HotkeyRouter,
    tx: Sender<KeyboardInput>,
    win: LeftWin,
    ui_thread: u32,
    /// It has the hooks, and looks after each message whether it still needs that for the mouse.
    hook_thread: u32,
    workspace_keys_queued: u64,
    /// Win and a mouse button take hold of these.
    windows: Vec<isize>,
    /// Where Win and the wheel do something.
    displays: Vec<WheelArea>,
    wheel: Wheel,
}

static KEYBOARD_STATE: Mutex<Option<HookState>> = Mutex::new(None);
static HOLDS_WINDOW: AtomicBool = AtomicBool::new(false);

/// Whether the user holds a window with Win and a mouse button. Windows does not know about
/// the button, because no app is supposed to see it.
pub fn holds_window() -> bool {
    HOLDS_WINDOW.load(Ordering::Acquire)
}

/// Nobody will see the release of the button.
pub fn forget_buttons() {
    let_go(HotkeyRouter::forget_buttons);
}

/// The drag is over, although the button is still down. Without this, MotionWM would take all
/// other clicks until it comes up.
pub fn end_hold() {
    let_go(HotkeyRouter::end_hold);
}

fn let_go(change: fn(&mut HotkeyRouter)) {
    // The invisible window above the desktop only goes with this, whatever has happened.
    let mut guard = KEYBOARD_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    HOLDS_WINDOW.store(false, Ordering::Release);
    let Some(state) = guard.as_mut() else {
        return;
    };
    let owned = state.router.owns_a_button();
    change(&mut state.router);
    #[cfg(windows)]
    if owned && !state.router.owns_a_button() {
        wake(state.hook_thread);
    }
}

#[cfg(windows)]
fn wake(thread: u32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};
    let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
}

static PASSED_APP_KEY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Monotonic sequence incremented on every non-hotkey keystroke passed through to the app.
pub fn passed_app_key_seq() -> u64 {
    PASSED_APP_KEY_SEQ.load(Ordering::Relaxed)
}

static COMMAND_KEY_SEQ: AtomicU64 = AtomicU64::new(0);

static COMMAND_KEY_TIME: AtomicU32 = AtomicU32::new(0);

/// When the last key of a command went down or up, on the clock of `GetTickCount`.
pub fn command_key_time_ms() -> u32 {
    COMMAND_KEY_TIME.load(Ordering::Relaxed)
}

#[cfg(windows)]
pub fn is_command_key_down() -> bool {
    is_key_physically_down(vk::LWIN) || is_key_physically_down(vk::LALT)
}

/// Goes up when Left Win or Left Alt goes down, usually a moment before a command.
pub fn command_key_seq() -> u64 {
    COMMAND_KEY_SEQ.load(Ordering::Relaxed)
}

#[cfg(all(windows, test))]
pub(crate) fn hold_window() {
    HOLDS_WINDOW.store(true, Ordering::Release);
}

#[cfg(windows)]
const MASK_KEY: u16 = 0xE8; // Unassigned VK. Suppress the Start menu without invoking a command.
#[cfg(windows)]
const MASK_TAG: usize = 0x4D574D4B;
#[cfg(windows)]
const RELEASE_TAG: usize = 0x4D575755;
/// Tests press the keys of the user with it.
#[cfg(all(windows, test))]
pub(crate) const TEST_TAG: usize = 0x4D575454;

/// A lone Left Win tap belongs to the launcher. Without one, it opens Start as usual.
fn start_mask(decision: KeyDecision, has_launcher: impl Fn() -> bool) -> StartMask {
    if decision.action == InputAction::ToggleWincast && !has_launcher() {
        StartMask::None
    } else {
        decision.mask
    }
}

#[cfg(windows)]
fn send_start_mask(mask: StartMask) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        SendInput, VIRTUAL_KEY,
    };
    let count = match mask {
        StartMask::None => return false,
        StartMask::Chord => 2,
        StartMask::Release => 3,
    };
    let key = |vk, scan, flags, tag| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                dwExtraInfo: tag,
                time: 0,
            },
        },
    };
    let inputs = [
        key(MASK_KEY, 0, Default::default(), MASK_TAG),
        key(MASK_KEY, 0, KEYEVENTF_KEYUP, MASK_TAG),
        key(
            vk::LWIN,
            vk::LWIN,
            KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
            RELEASE_TAG,
        ),
    ];
    let sent = unsafe { SendInput(&inputs[..count], size_of::<INPUT>() as i32) } as usize;
    if sent == 1 {
        // A partial send left the mask down. The physical Win release still passes.
        unsafe { SendInput(&inputs[1..2], size_of::<INPUT>() as i32) };
    }
    sent == count
}

#[cfg(windows)]
fn is_key_physically_down(vk: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

impl LeftWin {
    fn raw(&mut self, down: bool, time: u32) {
        // Hook calls can overtake queued WM_INPUT. A delayed packet from
        // the previous tap must neither revive it nor cancel the next tap.
        if self.last_hook.is_some_and(|(t, held)| {
            let delta = time.wrapping_sub(t) as i32;
            // With tied timestamps, an up after this press's raw down
            // completes the pair. An unmatched up can belong to the last tap.
            delta < 0 || (delta == 0 && held != down && (down || !self.raw_down))
        }) {
            return;
        }
        self.raw_down = down;
        if !down {
            self.confirmed_at = None;
            self.first = false;
        }
    }
}

#[cfg(windows)]
pub(super) fn raw_left_win(down: bool, time: u32) {
    if let Ok(mut guard) = KEYBOARD_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        state.win.raw(down, time);
    }
}

impl HookState {
    // A rapid second press can precede our queued replacement release.
    fn suppress_replacement(&self, ev: KeyEvent) -> bool {
        ev.vk == vk::LWIN && !ev.is_key_down && self.router.win_down()
    }

    fn route_physical(
        &mut self,
        ev: KeyEvent,
        time: u32,
        is_down: impl Fn(u16) -> bool,
    ) -> (KeyDecision, Option<KeyboardInput>) {
        if ev.vk == vk::LWIN {
            self.win.last_hook = Some((time, ev.is_key_down));
            if !ev.is_key_down {
                self.win.raw_down = false;
                self.win.confirmed_at = None;
                self.win.first = false;
            }
        }
        if ev.is_key_down {
            let win_down = self.win.raw_down || is_down(vk::LWIN);
            let workspace_digit = self.router.is_workspace_digit(ev.vk);
            // A hook-observed Win press stays valid for default workspace
            // digits until either release signal or an unrelated key. A
            // snapshot alone must never create a long-lived gesture.
            let keep_win = ev.vk != vk::LWIN
                && self.win.confirmed_at.is_some_and(|t| {
                    let recent = time.wrapping_sub(t) <= WIN_SNAPSHOT_GRACE_MS;
                    (recent && self.win.first)
                        || (workspace_digit
                            && (recent || matches!(self.win.last_hook, Some((_, true)))))
                });
            self.router.sync_passed_keys(|key| match key {
                vk::LWIN => win_down || keep_win,
                _ => is_down(key),
            });
            if ev.vk == vk::LWIN {
                self.win.confirmed_at = Some(time);
                self.win.first = !self.router.win_down();
            } else {
                self.win.first = false;
                if !workspace_digit {
                    self.win.confirmed_at = None;
                } else if win_down {
                    self.win.confirmed_at = Some(time);
                }
            }
            // Another hook can swallow Left Win's key-down but pass the chord key.
            if ev.vk != vk::LWIN && !self.router.win_down() && win_down {
                let _ = self.router.route_input(KeyEvent {
                    vk: vk::LWIN,
                    is_key_down: true,
                });
            }
        }
        self.router.route_input(ev)
    }

    /// Whether the next click could take hold of a window, or the wheel could move something.
    fn wants_mouse(&self, now: u32, is_down: impl Fn(u16) -> bool) -> bool {
        // Windows notes the key only after the hook, and nobody may have seen its release.
        let is_new = |(time, down)| down && now.wrapping_sub(time) <= WIN_SNAPSHOT_GRACE_MS;
        self.router.owns_a_button()
            || self.router.in_overview()
            || (self.router.win_down()
                && (self.router.grabs_windows()
                    || self.router.binds_wheel()
                    || !self.displays.is_empty())
                && (self.win.last_hook.is_some_and(is_new) || is_down(vk::LWIN)))
    }

    /// The wheel turns. Returns the key that this stands for and how often it goes down, unless
    /// the turn belongs to the app below.
    fn turn_wheel(
        &mut self,
        (sideways, turned): (bool, i32),
        at: (i32, i32),
        time: u32,
    ) -> Option<(u16, i32)> {
        let below = self.displays.iter().find(|d| d.area.contains(at));
        self.router.turn_over(below.copied());
        if !self.router.owns_wheel(Wheel::key(sideways, turned)) {
            // What an app has got does not count for the next step.
            self.wheel = Wheel::default();
            return None;
        }
        self.router.begin_turn();
        Some(self.wheel.turn(sideways, turned, time))
    }
}

/// Which window a mouse button takes hold of: one that has a place on the desktop, or a
/// dialog of one.
#[cfg(windows)]
fn window_to_grab(windows: &[isize], (x, y): (i32, i32)) -> Option<isize> {
    use super::Win32Backend;
    let hwnd = Win32Backend::window_at_point(x, y)?;
    let is_dialog = || {
        Win32Backend::window_has_caption(hwnd) && windows.contains(&Win32Backend::root_owner(hwnd))
    };
    (windows.contains(&hwnd) || is_dialog()).then_some(hwnd)
}

/// A mouse button went down or up while the user holds Win or a window. Returns whether it
/// belongs to MotionWM, so that nobody else hears of it.
#[cfg(windows)]
pub(super) fn route_button(ev: KeyEvent, at: (i32, i32), time: u32) -> bool {
    let Ok(mut guard) = KEYBOARD_STATE.lock() else {
        return false;
    };
    let Some(state) = guard.as_mut() else {
        return false;
    };
    if !ev.is_key_down {
        if !state.router.owns_button(ev.vk) {
            return false;
        }
    } else if !state.router.holds_window() {
        let Some(window) = window_to_grab(&state.windows, at) else {
            return false;
        };
        let resizes = ev.vk == vk::RBUTTON;
        let grab = Grab {
            window,
            at,
            resizes,
        };
        state.router.aim_at(Some(grab));
    }
    let answer = state.route_physical(ev, time, is_key_physically_down);
    HOLDS_WINDOW.store(state.router.holds_window(), Ordering::Release);
    let is_ours = pass_on(guard, answer, false);
    if is_ours {
        // This is no click into an app.
        COMMAND_KEY_TIME.store(time, Ordering::Relaxed);
    }
    is_ours
}

/// The wheel turns while the user holds Win or a window. Returns whether that belongs to
/// MotionWM, so that no app scrolls.
#[cfg(windows)]
pub(super) fn route_wheel(sideways: bool, turned: i32, at: (i32, i32), time: u32) -> bool {
    let turn = KEYBOARD_STATE.lock().ok().and_then(|mut guard| {
        let state = guard.as_mut()?;
        let is_heard = turned != 0 && state.wants_mouse(time, is_key_physically_down);
        is_heard.then(|| state.turn_wheel((sideways, turned), at, time))?
    });
    let Some((vk, steps)) = turn else {
        return false;
    };
    let mut is_ours = true;
    for _ in 0..steps {
        let Ok(mut guard) = KEYBOARD_STATE.lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        let is_key_down = true;
        let step = KeyEvent { vk, is_key_down };
        let answer = state.route_physical(step, time, is_key_physically_down);
        is_ours &= pass_on(guard, answer, false);
    }
    if is_ours {
        // Nobody scrolls in an app.
        COMMAND_KEY_TIME.store(time, Ordering::Relaxed);
    }
    is_ours
}

/// Whether the hook for the mouse has something to do.
#[cfg(windows)]
fn wants_mouse() -> bool {
    use windows::Win32::System::SystemInformation::GetTickCount;
    KEYBOARD_STATE.lock().is_ok_and(|state| {
        let now = unsafe { GetTickCount() };
        let state = state.as_ref();
        state.is_some_and(|s| s.wants_mouse(now, is_key_physically_down))
    })
}

#[cfg(windows)]
fn route_key(ev: KeyEvent, time: u32, injected: bool, tag: usize) -> bool {
    #[cfg(test)]
    let injected = injected && tag != TEST_TAG;
    if injected && tag != RELEASE_TAG {
        return false;
    }
    let Ok(mut guard) = KEYBOARD_STATE.lock() else {
        return false;
    };
    let Some(state) = guard.as_mut() else {
        return false;
    };
    if injected {
        return state.suppress_replacement(ev);
    }
    let old_mode = state.router.custom_mode_id();
    let (decision, input) = state.route_physical(ev, time, is_key_physically_down);
    if decision.is_app_key_press(ev) {
        PASSED_APP_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
    }
    let mut wake = old_mode != state.router.custom_mode_id();
    // With another modifier, the user may scroll or click in the app.
    if matches!(ev.vk, vk::LWIN | vk::LALT) || state.router.win_down() || is_command_key_down() {
        COMMAND_KEY_TIME.store(time, Ordering::Relaxed);
    }
    // While a key repeats, it already counts as down.
    if ev.is_key_down && matches!(ev.vk, vk::LWIN | vk::LALT) && !is_key_physically_down(ev.vk) {
        COMMAND_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
        wake = true;
    }
    pass_on(guard, (decision, input), wake)
}

/// Hands a command to the session and keeps Start closed if the shortcut is ours. Returns
/// whether Windows must not see the key.
#[cfg(windows)]
fn pass_on(
    mut guard: MutexGuard<'_, Option<HookState>>,
    (decision, input): (KeyDecision, Option<KeyboardInput>),
    mut wakes: bool,
) -> bool {
    let Some(state) = guard.as_mut() else {
        return false;
    };
    let ui_thread = state.ui_thread;
    if let Some(input) = input {
        let switch = matches!(
            input.single_command(),
            Some(ManagerCommand::SwitchWorkspace { .. })
        );
        if state.tx.send(input).is_ok() && switch {
            state.workspace_keys_queued += 1;
        }
        wakes = true;
    }
    // SendInput can reenter this callback. Record successful insertion
    // immediately, since the injected callback may arrive in a later gesture.
    let gesture = state.win.last_hook;
    drop(guard);
    let sent = send_start_mask(start_mask(decision, || {
        crate::input::wincast_receiver().is_ok()
    }));
    if sent
        && decision.mask == StartMask::Chord
        && let Ok(mut guard) = KEYBOARD_STATE.lock()
        && let Some(state) = guard.as_mut()
        && state.win.last_hook == gesture
    {
        state.router.mask_delivered();
    }
    if wakes {
        wake(ui_thread);
    }
    decision.consume(sent)
}

#[cfg(windows)]
struct KeyboardStop(OwnedHandle);

#[cfg(windows)]
impl KeyboardStop {
    fn new() -> Result<Self, String> {
        use windows::Win32::System::Threading::CreateEventW;
        let handle = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("keyboard stop event: {e}"))?;
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    fn signal(&self) -> windows::core::Result<()> {
        use windows::Win32::{Foundation::HANDLE, System::Threading::SetEvent};
        unsafe { SetEvent(HANDLE(self.0.as_raw_handle())) }
    }

    fn pump(&self) -> Result<(), String> {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::INFINITE;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT, WM_QUIT,
        };
        let handles = [HANDLE(self.0.as_raw_handle())];
        let mut msg = MSG::default();
        loop {
            // Stop has priority over a busy message queue. A failed wait also
            // ends the worker so the session can restore the desktop.
            let result = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if result == WAIT_OBJECT_0 {
                return Ok(());
            }
            if result.0 != WAIT_OBJECT_0.0 + 1 {
                return Err(format!(
                    "keyboard wait failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return Err("keyboard worker received an unexpected quit message".into());
                }
                unsafe { DispatchMessageW(&msg) };
            }
            // The hook for the keys runs while this thread looks for messages.
            super::mouse::listen(wants_mouse());
        }
    }
}

/// RAII guard for a live Win32 `WH_KEYBOARD_LL` global keyboard hook routing through `HotkeyRouter`.
/// ONLY installed inside an explicit `motionwm session --opt-in` run.
#[cfg(windows)]
pub struct KeyboardHookGuard {
    stop: Arc<KeyboardStop>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl KeyboardHookGuard {
    pub fn install(resize_step_percent: i32, tx: Sender<KeyboardInput>) -> Result<Self, String> {
        Self::start(HotkeyRouter::new(resize_step_percent), tx)
    }

    pub(crate) fn start(router: HotkeyRouter, tx: Sender<KeyboardInput>) -> Result<Self, String> {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        let ui_thread = unsafe { GetCurrentThreadId() };
        let stop = Arc::new(KeyboardStop::new()?);
        let worker_stop = Arc::clone(&stop);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("motionwm-keyboard".into())
            .spawn(move || {
                let state = HookState {
                    router,
                    tx,
                    ui_thread,
                    hook_thread: unsafe { GetCurrentThreadId() },
                    win: LeftWin::default(),
                    workspace_keys_queued: 0,
                    windows: Vec::new(),
                    displays: Vec::new(),
                    wheel: Wheel::default(),
                };
                if let Err(err) = Self::run(state, &ready, &worker_stop) {
                    let _ = ready.send(Err(err));
                }
            })
            .map_err(|err| format!("keyboard thread: {err}"))?;
        match started.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                worker: Some(worker),
            }),
            err => {
                let _ = worker.join();
                Err(match err {
                    Ok(Err(msg)) => msg,
                    _ => "keyboard thread exited during startup".into(),
                })
            }
        }
    }

    fn run(
        state: HookState,
        ready: &std::sync::mpsc::SyncSender<Result<(), String>>,
        stop: &KeyboardStop,
    ) -> Result<(), String> {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CallNextHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        };

        unsafe extern "system" fn ll_keyboard_proc(
            code: i32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if code >= 0 && lparam.0 != 0 {
                let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
                let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                let up = matches!(wparam.0 as u32, WM_KEYUP | WM_SYSKEYUP);
                if (down || up)
                    && route_key(
                        KeyEvent {
                            vk: kb.vkCode as u16,
                            is_key_down: down,
                        },
                        kb.time,
                        kb.flags.0 & LLKHF_INJECTED.0 != 0,
                        kb.dwExtraInfo,
                    )
                {
                    return LRESULT(1);
                }
            }
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }

        // The worker owns both the hook and the raw input message queue.
        let _sink = super::events::SystemEventWindow::keyboard_sink()?;
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
            .map_err(|e| format!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"))?;

        *KEYBOARD_STATE.lock().expect("keyboard state lock") = Some(state);
        let outcome = if ready.send(Ok(())).is_ok() {
            stop.pump()
        } else {
            Ok(())
        };
        if let Ok(mut guard) = KEYBOARD_STATE.lock() {
            *guard = None;
        }
        HOLDS_WINDOW.store(false, Ordering::Release);
        super::mouse::listen(false);
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        if let Err(err) = outcome {
            eprintln!("{err}");
        }
        Ok(())
    }

    pub(crate) fn workspace_keys_queued() -> u64 {
        KEYBOARD_STATE
            .lock()
            .ok()
            .and_then(|state| state.as_ref().map(|s| s.workspace_keys_queued))
            .unwrap_or_default()
    }

    /// Tells which windows Win and a mouse button take hold of.
    pub(crate) fn offer_windows(windows: Vec<isize>) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.windows = windows;
        }
    }

    /// Tells above which displays Win and the wheel do something.
    pub(crate) fn offer_displays(displays: Vec<WheelArea>) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.displays = displays;
        }
    }

    /// The displays show all of their workspaces from now on, or no longer.
    pub(crate) fn set_in_overview(on: bool) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.set_in_overview(on);
            wake(state.hook_thread);
        }
    }

    /// Whether a key has ended the overview, because the next ones belong to another app.
    pub(crate) fn has_left_overview() -> bool {
        KEYBOARD_STATE.lock().is_ok_and(|state| {
            let router = state.as_ref().map(|s| &s.router);
            router.is_some_and(|router| !router.in_overview())
        })
    }

    pub fn finish_mode(change: crate::input::ModeChange) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.finish_mode(change);
        }
    }

    pub fn disable_binding_mode(name: &str) -> bool {
        let Ok(mut guard) = KEYBOARD_STATE.lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        state.router.disable_binding_mode(name)
    }

    pub fn mode_snapshot() -> ((bool, Option<usize>), Option<String>) {
        let Ok(guard) = KEYBOARD_STATE.lock() else {
            return Default::default();
        };
        let Some(state) = guard.as_ref() else {
            return Default::default();
        };
        (
            state.router.custom_mode_id(),
            state.router.mode_name().map(str::to_owned),
        )
    }

    fn with_running_router(&self, f: impl FnOnce(&mut HotkeyRouter)) -> Result<(), &'static str> {
        let mut guard = KEYBOARD_STATE.lock().map_err(|_| Self::UNAVAILABLE)?;
        let state = guard.as_mut().ok_or(Self::UNAVAILABLE)?;
        if self
            .worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished())
        {
            return Err(Self::UNAVAILABLE);
        }
        f(&mut state.router);
        Ok(())
    }

    pub(crate) fn check_running(&self) -> Result<(), &'static str> {
        self.with_running_router(|_| {})
    }

    const UNAVAILABLE: &'static str =
        "Keyboard worker unavailable. Restart MotionWM to apply shortcuts.";

    pub fn configure(&self, cfg: &crate::config::MotionConfig) -> Result<(), String> {
        let bindings = crate::input::Bindings::compile(cfg)?;
        self.install_bindings(cfg, bindings).map_err(String::from)
    }

    pub(crate) fn install_bindings(
        &self,
        cfg: &crate::config::MotionConfig,
        bindings: crate::input::Bindings,
    ) -> Result<(), &'static str> {
        self.with_running_router(|router| router.install_bindings(cfg, bindings))
    }

    pub(crate) fn request_stop(&self) {
        if let Err(err) = self.stop.signal() {
            eprintln!("Could not signal keyboard shutdown: {err}");
        }
    }
}

#[cfg(windows)]
impl Drop for KeyboardHookGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take()
            && (worker.is_finished() || self.stop.signal().is_ok())
        {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::ManagerCommand;

    fn hook() -> HookState {
        HookState {
            router: HotkeyRouter::default(),
            tx: std::sync::mpsc::channel().0,
            win: LeftWin::default(),
            ui_thread: 0,
            hook_thread: 0,
            workspace_keys_queued: 0,
            windows: Vec::new(),
            displays: Vec::new(),
            wheel: Wheel::default(),
        }
    }

    const SOME_WINDOW: Grab = Grab {
        window: 7,
        at: (40, 50),
        resizes: false,
    };

    /// What becomes of a button that goes down above a window.
    fn click(state: &mut HookState, button: u16, time: u32) -> KeyDecision {
        state.router.aim_at(Some(Grab {
            resizes: button == vk::RBUTTON,
            ..SOME_WINDOW
        }));
        let has_win = state.router.win_down();
        let is_down = |key| has_win && key == vk::LWIN;
        let (decision, _) = state.route_physical(down(button), time, is_down);
        decision
    }

    #[test]
    fn win_and_a_mouse_button_take_hold_of_a_window_and_start_stays_closed() {
        for button in [vk::LBUTTON, vk::RBUTTON] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            let press = click(&mut state, button, 140);
            let resizes = button == vk::RBUTTON;
            let grab = Grab {
                resizes,
                ..SOME_WINDOW
            };
            assert_eq!(press.action, InputAction::Grab(grab));
            assert!(press.consume(false) && state.router.holds_window());

            // One hand is enough, and no app hears of the other one.
            let other = vk::LBUTTON + vk::RBUTTON - button;
            assert_eq!(click(&mut state, other, 160).action, InputAction::Consume);
            let (release, _) = state.route_physical(up(other), 170, |_| false);
            assert_eq!(release.action, InputAction::Consume);

            // The user lets go of Win first. It has repeated until now.
            for time in [600, 633, 666] {
                let (repeat, _) = state.route_physical(down(vk::LWIN), time, |_| true);
                assert_eq!(repeat.action, InputAction::PassThrough);
            }
            let (win, _) = state.route_physical(up(vk::LWIN), 700, |_| false);
            assert_eq!(win.action, InputAction::PassThrough);
            assert_eq!(win.mask, StartMask::Release);
            assert!(win.consume(true) && !win.consume(false));
            assert!(state.wants_mouse(5_000, |_| false));
            let (release, input) = state.route_physical(up(button), 5_000, |_| false);
            assert_eq!(release.action, InputAction::LetGo);
            assert!(release.consume(false) && input.is_some());
            assert!(!state.router.holds_window() && !state.wants_mouse(5_001, |_| false));

            // Now it is a click like all others.
            assert_eq!(
                click(&mut state, button, 5_100).action,
                InputAction::PassThrough
            );
        }
    }

    /// It has a window that closes, or the user has pressed a shortcut.
    #[test]
    fn a_drag_that_is_over_before_the_button_comes_up_takes_no_other_click() {
        for button in [vk::LBUTTON, vk::RBUTTON] {
            let other = vk::LBUTTON + vk::RBUTTON - button;
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            click(&mut state, button, 140);
            state.router.end_hold();
            assert!(!state.router.holds_window());
            state.route_physical(up(vk::LWIN), 200, |_| false);

            assert_eq!(
                click(&mut state, other, 300).action,
                InputAction::PassThrough
            );
            assert!(!state.router.owns_button(other), "nor its release");
            // Its own release is still no click into an app.
            assert!(state.wants_mouse(5_000, |_| false));
            let (release, _) = state.route_physical(up(button), 5_000, |_| false);
            assert_eq!(release.action, InputAction::Consume);
            assert!(!state.wants_mouse(5_001, |_| false));
        }
    }

    #[test]
    fn other_clicks_stay_with_the_app() {
        for modifier in [vk::LSHIFT, vk::LCTRL, vk::LALT] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            state.route_physical(down(modifier), 110, |_| false);
            let is_down = |key| key == modifier || key == vk::LWIN;
            state.router.aim_at(Some(SOME_WINDOW));
            let (press, _) = state.route_physical(down(vk::LBUTTON), 140, is_down);
            assert!(!press.consume(true), "with {modifier}");
            assert!(!state.router.owns_button(vk::LBUTTON));
        }
        let mut state = hook();
        state.router.set_grabs_windows(false);
        state.route_physical(down(vk::LWIN), 100, |_| false);
        assert!(!state.wants_mouse(110, |_| true), "it is switched off");
        assert!(!click(&mut state, vk::LBUTTON, 140).consume(true));
    }

    #[test]
    fn a_press_is_a_new_one_if_nobody_has_seen_the_last_release() {
        for forgets in [true, false] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            click(&mut state, vk::LBUTTON, 140);
            if forgets {
                state.router.forget_buttons();
                assert!(!state.wants_mouse(9_000, |_| false));
            }
            let press = click(&mut state, vk::LBUTTON, 9_100);
            assert!(matches!(press.action, InputAction::Grab(_)));
        }
    }

    #[test]
    fn the_mouse_is_heard_only_while_win_is_down() {
        let mut state = hook();
        assert!(!state.wants_mouse(90, |_| false));
        state.route_physical(down(vk::LWIN), 100, |_| false);
        // Windows notes the key a moment later.
        assert!(state.wants_mouse(101, |_| false));
        assert!(state.wants_mouse(9_000, |key| key == vk::LWIN));
        assert!(!state.wants_mouse(9_000, |_| false), "a missed release");
        state.route_physical(up(vk::LWIN), 9_100, |_| false);
        assert!(!state.wants_mouse(9_101, |_| true));
    }

    #[test]
    fn the_wheel_belongs_to_the_strip_below_it() {
        use crate::layout::Rect;
        let mut state = hook();
        state.router.set_grabs_windows(false);
        state.displays = vec![WheelArea {
            monitor: 1,
            area: Rect::new(100, 0, 100, 100),
            scrolls: true,
            steps: false,
        }];
        let turn = |state: &mut HookState, turned, x| state.turn_wheel((false, turned), (x, 5), 9);
        assert!(!state.wants_mouse(90, |_| false));
        state.route_physical(down(vk::LWIN), 100, |_| false);
        assert!(state.wants_mouse(110, |_| false), "only for the wheel");
        assert_eq!(turn(&mut state, -120, 150), Some((vk::WHEEL_DOWN, 1)));
        assert_eq!(turn(&mut state, 120, 99), None, "another display");
        // Not even a part of a step is a tap on Win, so Start stays closed.
        for (x, after) in [
            (99, InputAction::ToggleWincast),
            (150, InputAction::PassThrough),
        ] {
            state.route_physical(up(vk::LWIN), 101, |_| false);
            state.route_physical(down(vk::LWIN), 102, |_| false);
            turn(&mut state, 40, x);
            let (release, _) = state.route_physical(up(vk::LWIN), 103, |_| false);
            assert_eq!(release.action, after, "above {x}");
            state.route_physical(down(vk::LWIN), 104, |_| false);
        }
        // Two halves make a step, but not if an app has got something in between.
        for (between, steps) in [(None, 1), (Some(99), 0)] {
            state.wheel = Wheel::default();
            turn(&mut state, 60, 150);
            if let Some(x) = between {
                assert_eq!(turn(&mut state, 60, x), None);
            }
            assert_eq!(turn(&mut state, 60, 150), Some((vk::WHEEL_UP, steps)));
        }
        assert_eq!(turn(&mut state, 120, 200), None);
        state.displays.clear();
        assert!(!state.wants_mouse(110, |_| true));

        // A shortcut of the user works everywhere.
        let keys = "[bindings]\n\"Win+WheelUp\" = \"focus --next-workspace\"";
        let config = crate::config::MotionConfig::from_toml_str(keys).unwrap();
        state.router.configure(&config).unwrap();
        state.router.set_grabs_windows(false);
        assert!(state.wants_mouse(110, |_| true));
        assert_eq!(turn(&mut state, 120, 0), Some((vk::WHEEL_UP, 1)));
        assert_eq!(turn(&mut state, -120, 0), None);
    }

    #[test]
    fn a_lone_win_tap_opens_start_unless_a_launcher_runs() {
        let mut router = HotkeyRouter::default();
        router.route(down(vk::LWIN));
        let tap = router.route(up(vk::LWIN));
        assert_eq!(start_mask(tap, || true), StartMask::Release);
        assert_eq!(start_mask(tap, || false), StartMask::None);
        // Windows gets the release, so Start opens.
        assert!(!tap.consume(false));

        // A shortcut never opens Start.
        router.route(down(vk::LWIN));
        let chord = router.route(down(vk::KEY_1));
        assert_eq!(start_mask(chord, || false), StartMask::Chord);
    }

    fn down(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            is_key_down: true,
        }
    }

    fn up(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            is_key_down: false,
        }
    }

    #[cfg(windows)]
    #[test]
    fn keyboard_stop_wakes_the_worker_without_a_quit_message() {
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
        let stop = Arc::new(KeyboardStop::new().unwrap());
        let worker_stop = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
            tx.send("ready").unwrap();
            worker_stop.pump().unwrap();
            tx.send("stopped").unwrap();
        });
        let timeout = Duration::from_secs(3);
        assert_eq!(rx.recv_timeout(timeout).unwrap(), "ready");
        stop.signal().unwrap();
        assert_eq!(rx.recv_timeout(timeout).unwrap(), "stopped");
        worker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn unexpected_keyboard_quit_is_not_a_requested_stop() {
        use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
        let worker = std::thread::spawn(|| {
            let stop = KeyboardStop::new().unwrap();
            unsafe { PostQuitMessage(0) };
            stop.pump()
        });
        assert!(worker.join().unwrap().unwrap_err().contains("quit"));
    }

    #[cfg(windows)]
    #[test]
    fn missing_keyboard_router_rejects_binding_installation() {
        let guard = KeyboardHookGuard {
            stop: Arc::new(KeyboardStop::new().unwrap()),
            worker: Some(std::thread::spawn(|| {})),
        };
        assert!(guard.check_running().is_err());
        assert!(
            guard
                .configure(&crate::config::MotionConfig::default())
                .is_err()
        );
    }

    #[test]
    fn failed_chord_mask_retries_in_order_without_releasing_the_next_win_press() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        let (first, _) = state.route_physical(down(vk::KEY_1), 110, |_| false);
        assert_eq!(first.mask, StartMask::Chord);
        // The first SendInput failed. Only swallow Win-up on a complete retry.
        state.route_physical(up(vk::KEY_1), 120, |_| false);
        let (release, _) = state.route_physical(up(vk::LWIN), 130, |_| false);
        assert_eq!(release.mask, StartMask::Release);
        assert!(!release.consume(false));
        assert!(release.consume(true));
        assert!(!state.suppress_replacement(up(vk::LWIN)));
        state.route_physical(down(vk::LWIN), 140, |_| false);
        assert!(state.suppress_replacement(up(vk::LWIN)));
        let (_, input) = state.route_physical(down(vk::KEY_2), 150, |_| false);
        assert!(matches!(
            input.unwrap().single_command(),
            Some(ManagerCommand::SwitchWorkspace { workspace: 2, .. })
        ));
    }

    #[test]
    fn rapid_separate_win_taps_ignore_previous_raw_release() {
        let mut state = hook();
        let mut t = u32::MAX - 60;
        for i in 0..300u16 {
            let key = vk::KEY_1 + i % 3;
            state.route_physical(down(vk::LWIN), t, |_| false);
            // The previous Win-up reaches the raw queue after the next hook down.
            state.win.raw(false, t.wrapping_sub(5));
            let (decision, input) = state.route_physical(down(key), t.wrapping_add(12), |_| false);
            assert_eq!(decision.mask, StartMask::Chord);
            assert_eq!(
                input.unwrap().single_command(),
                Some(ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: 1 + (i % 3) as u8,
                })
            );
            // SendInput accepted the pair, but no injected callback is needed.
            state.router.mask_delivered();
            let (a, b) = if i % 2 == 0 {
                (key, vk::LWIN)
            } else {
                (vk::LWIN, key)
            };
            for (k, delta) in [(a, 20), (b, 25)] {
                let (result, input) = state.route_physical(up(k), t.wrapping_add(delta), |_| false);
                assert_eq!(result.consume(true), k == key);
                assert_ne!(result.mask, StartMask::Release);
                assert!(input.is_none());
            }
            t = t.wrapping_add(30);
        }
    }

    #[test]
    fn delayed_raw_down_cannot_resurrect_released_win() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(up(vk::LWIN), 110, |_| false);
        state.win.raw(true, 100);
        let (decision, _) = state.route_physical(down(vk::KEY_Q), 115, |_| false);
        assert_eq!(decision.action, InputAction::PassThrough);
    }

    #[test]
    fn same_tick_raw_up_after_raw_down_cancels_win_even_if_hook_up_is_missing() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.win.raw(true, 100);
        state.win.raw(false, 100);
        let (decision, input) = state.route_physical(down(vk::KEY_Q), 300, |_| false);
        assert_eq!(decision.action, InputAction::PassThrough);
        assert!(input.is_none());
    }

    #[test]
    fn previous_raw_up_tied_with_new_hook_down_does_not_cancel_the_new_tap() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 90, |_| false);
        state.win.raw(true, 90);
        state.route_physical(up(vk::LWIN), 100, |_| false);
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.win.raw(false, 100);
        let (decision, _) = state.route_physical(down(vk::KEY_2), 110, |_| false);
        assert!(matches!(
            decision.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace { workspace: 2, .. })
        ));
    }

    #[test]
    fn held_win_keeps_workspace_digits_after_the_first_chord_grace() {
        for press_again in [false, true] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            let (first, _) = state.route_physical(down(vk::KEY_1), 115, |_| false);
            assert!(first.consume(true));
            state.router.mask_delivered();
            state.route_physical(up(vk::KEY_1), 135, |_| false);
            if press_again {
                state.route_physical(up(vk::LWIN), 140, |_| false);
                state.route_physical(down(vk::LWIN), 165, |_| false);
                state.win.raw(false, 140);
            }
            // No release of the current Win press. The raw and asynchronous
            // snapshots are both unavailable when the next digit arrives.
            let (second, input) = state.route_physical(down(vk::KEY_2), 1100, |_| false);
            assert!(second.consume(true), "press_again={press_again}");
            assert_eq!(
                input.unwrap().single_command(),
                Some(ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: 2,
                })
            );
            state.route_physical(up(vk::KEY_2), 1110, |_| false);
            state.route_physical(up(vk::LWIN), 1120, |_| false);
            let (plain, _) = state.route_physical(down(vk::KEY_2), 1121, |_| false);
            assert_eq!(plain.action, InputAction::PassThrough);
        }
    }

    #[test]
    fn a_held_win_without_a_snapshot_cannot_recover_custom_or_released_digits() {
        let mut state = hook();
        let cfg = crate::config::PreparedConfig::from_toml_str("[bindings]\n\"Win+2\" = \"close\"")
            .unwrap();
        state.router.install_bindings(&cfg.config, cfg.bindings);
        state.route_physical(down(vk::LWIN), 100, |_| false);
        let (custom, _) = state.route_physical(down(vk::KEY_2), 900, |_| false);
        assert_eq!(custom.action, InputAction::PassThrough);

        for raw_release in [true, false] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            state.route_physical(down(vk::KEY_1), 140, |_| false);
            state.route_physical(up(vk::KEY_1), 150, |_| false);
            if raw_release {
                state.win.raw(false, 180);
            } else {
                // An unrelated key ends recovery if the release was missed.
                state.route_physical(down(vk::KEY_V), 230, |_| false);
                state.route_physical(up(vk::KEY_V), 240, |_| false);
            }
            let (plain, _) = state.route_physical(down(vk::KEY_2), 900, |_| false);
            assert_eq!(plain.action, InputAction::PassThrough);
        }
    }

    #[test]
    fn quick_workspace_digits_survive_a_delayed_win_snapshot() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        for (i, key) in [vk::KEY_1, vk::KEY_2, vk::KEY_3].into_iter().enumerate() {
            let time = 115 + i as u32 * 30;
            let (decision, input) = state.route_physical(down(key), time, |_| false);
            assert!(decision.consume(true), "lost digit {key}");
            assert_eq!(
                input.unwrap().single_command(),
                Some(ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: i as u8 + 1,
                })
            );
            state.router.mask_delivered();
            assert!(
                state
                    .route_physical(up(key), time + 10, |_| false)
                    .0
                    .consume(true)
            );
        }
        state.route_physical(up(vk::LWIN), 190, |_| false);
        assert_eq!(
            state
                .route_physical(down(vk::KEY_1), 191, |_| false)
                .0
                .action,
            InputAction::PassThrough
        );
    }

    #[test]
    fn first_win_chord_survives_late_async_and_raw_state() {
        for (key, expected) in [
            (vk::KEY_Q, ManagerCommand::CloseWindow { window: None }),
            (
                vk::KEY_1,
                ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: 1,
                },
            ),
        ] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            let (decision, input) = state.route_physical(down(key), 130, |_| false);
            assert_eq!(decision.action, InputAction::Command(expected));
            assert!(decision.consume(true));
            assert_eq!(input.unwrap().single_command(), Some(expected));
            state.router.mask_delivered();
            let (repeat, input) = state.route_physical(down(key), 400, |k| k == vk::LWIN);
            assert_eq!(repeat.action, InputAction::Consume);
            assert!(input.is_none());
        }
    }

    #[test]
    fn quick_unassigned_and_right_win_chords_stay_with_windows() {
        for (modifier, key) in [(vk::LWIN, vk::KEY_V), (vk::RWIN, vk::KEY_Q)] {
            let mut state = hook();
            state.route_physical(down(modifier), 100, |_| false);
            let (decision, input) =
                state.route_physical(down(key), 120, |k| k == vk::RWIN && k == modifier);
            assert_eq!(decision.action, InputAction::PassThrough);
            assert_eq!(decision.mask, StartMask::None);
            assert!(input.is_none());
        }
    }

    #[test]
    fn plain_q_after_either_release_or_a_stale_press_is_never_close() {
        for (hook_up, raw_releases, elapsed) in [
            (true, 0, 30),
            (false, 1, 30),
            (false, 0, WIN_SNAPSHOT_GRACE_MS + 1),
        ] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            if raw_releases == 1 {
                state.win.raw(false, 120);
            }
            if hook_up {
                let up = KeyEvent {
                    vk: vk::LWIN,
                    is_key_down: false,
                };
                state.route_physical(up, 120, |_| false);
            }
            let (decision, input) = state.route_physical(down(vk::KEY_Q), 100 + elapsed, |_| false);
            assert_eq!(decision.action, InputAction::PassThrough);
            assert!(input.is_none());
        }
    }

    #[test]
    fn unconfirmed_workspace_burst_cannot_close_a_window() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), u32::MAX - 10, |_| false);
        let (first, _) = state.route_physical(down(vk::KEY_1), 5, |_| false);
        assert!(first.consume(true));
        let (next, _) = state.route_physical(down(vk::KEY_Q), 15, |_| false);
        assert_eq!(next.action, InputAction::PassThrough);
    }

    #[test]
    fn missed_win_down_still_recovers_from_either_signal() {
        for (raw, asynchronous) in [(true, false), (false, true)] {
            let mut state = hook();
            state.win.raw(raw, 180);
            let (decision, _) =
                state.route_physical(down(vk::KEY_1), 200, |vk| asynchronous && vk == vk::LWIN);
            assert!(matches!(
                decision.action,
                InputAction::Command(ManagerCommand::SwitchWorkspace { workspace: 1, .. })
            ));
        }
    }
}

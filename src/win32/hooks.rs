use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use crate::commands::ManagerCommand;
use crate::input::{HotkeyRouter, KeyDecision, KeyEvent, KeyboardInput, StartMask, vk};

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
    workspace_keys_queued: u64,
}

static KEYBOARD_STATE: Mutex<Option<HookState>> = Mutex::new(None);
static PASSED_APP_KEY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Monotonic sequence incremented on every non-hotkey keystroke passed through to the app.
pub fn passed_app_key_seq() -> u64 {
    PASSED_APP_KEY_SEQ.load(Ordering::Relaxed)
}

#[cfg(windows)]
const MASK_KEY: u16 = 0xE8; // Unassigned VK. Suppress the Start menu without invoking a command.
#[cfg(windows)]
const MASK_TAG: usize = 0x4D574D4B;
#[cfg(windows)]
const RELEASE_TAG: usize = 0x4D575755;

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
            delta < 0 || (delta == 0 && held != down)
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
}

#[cfg(windows)]
fn route_key(ev: KeyEvent, time: u32, injected: bool, tag: usize) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};
    let Ok(mut guard) = KEYBOARD_STATE.lock() else {
        return false;
    };
    let Some(state) = guard.as_mut() else {
        return false;
    };
    if injected {
        if tag == MASK_TAG && ev.vk == MASK_KEY && ev.is_key_down {
            state.router.mask_delivered();
        }
        // A rapid second press may precede our own queued replacement release.
        return tag == RELEASE_TAG
            && ev.vk == vk::LWIN
            && !ev.is_key_down
            && state.router.win_down();
    }
    let ui_thread = state.ui_thread;
    let old_mode = state.router.custom_mode_id();
    let (decision, input) = state.route_physical(ev, time, is_key_physically_down);
    if decision.is_app_key_press(ev) {
        PASSED_APP_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
    }
    let mut wake = old_mode != state.router.custom_mode_id();
    if let Some(input) = input {
        let switch = matches!(
            input.single_command(),
            Some(ManagerCommand::SwitchWorkspace { .. })
        );
        if state.tx.send(input).is_ok() && switch {
            state.workspace_keys_queued += 1;
        }
        wake = true;
    }
    // SendInput can reenter this callback to acknowledge the tagged mask.
    drop(guard);
    let sent = send_start_mask(decision.mask);
    if wake {
        let _ = unsafe { PostThreadMessageW(ui_thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
    decision.consume(sent)
}

/// RAII guard for a live Win32 `WH_KEYBOARD_LL` global keyboard hook routing through `HotkeyRouter`.
/// ONLY installed inside an explicit `motionwm session --opt-in` run.
#[cfg(windows)]
pub struct KeyboardHookGuard {
    thread_id: u32,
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
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("motionwm-keyboard".into())
            .spawn(move || {
                let state = HookState {
                    router,
                    tx,
                    ui_thread,
                    win: LeftWin::default(),
                    workspace_keys_queued: 0,
                };
                if let Err(err) = Self::run(state, &ready) {
                    let _ = ready.send(Err(err));
                }
            })
            .map_err(|err| format!("keyboard thread: {err}"))?;
        match started.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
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
        ready: &std::sync::mpsc::SyncSender<Result<u32, String>>,
    ) -> Result<(), String> {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
            WM_SYSKEYDOWN, WM_SYSKEYUP,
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

        // Create the worker's queue before publishing its ID. Window placement,
        // focus changes and compositor work stay entirely on the session thread.
        let _sink = super::events::SystemEventWindow::keyboard_sink()?;
        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
            .map_err(|e| format!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"))?;

        *KEYBOARD_STATE.lock().expect("keyboard state lock") = Some(state);
        if ready.send(Ok(unsafe { GetCurrentThreadId() })).is_ok() {
            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                unsafe { DispatchMessageW(&msg) };
            }
        }
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        if let Ok(mut guard) = KEYBOARD_STATE.lock() {
            *guard = None;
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

    pub fn finish_mode(change: crate::input::ModeChange) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.finish_mode(change);
        }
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

    pub fn configure(&self, cfg: &crate::config::MotionConfig) {
        let bindings = crate::input::Bindings::compile(cfg).expect("validated bindings");
        self.install_bindings(cfg, bindings);
    }

    pub(crate) fn install_bindings(
        &self,
        cfg: &crate::config::MotionConfig,
        bindings: crate::input::Bindings,
    ) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.install_bindings(cfg, bindings);
        }
    }
}

#[cfg(windows)]
impl Drop for KeyboardHookGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished() {
                let _ =
                    unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            }
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::ManagerCommand;
    use crate::input::InputAction;

    fn hook() -> HookState {
        HookState {
            router: HotkeyRouter::default(),
            tx: std::sync::mpsc::channel().0,
            win: LeftWin::default(),
            ui_thread: 0,
            workspace_keys_queued: 0,
        }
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
            // The silent key can still be queued when the user releases Win.
            if i % 2 == 0 {
                state.router.mask_delivered();
            }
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

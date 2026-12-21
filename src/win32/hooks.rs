use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use crate::input::{HotkeyRouter, KeyEvent, KeyboardInput, StartMask, vk};
use crate::win32::events::{clear_raw_left_win_down, raw_left_win_down};

struct HookState {
    router: HotkeyRouter,
    tx: Sender<KeyboardInput>,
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

#[cfg(windows)]
fn route_key(ev: KeyEvent, injected: bool, tag: usize) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};
    let Ok(mut guard) = KEYBOARD_STATE.try_lock() else {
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
    if ev.vk == vk::LWIN && !ev.is_key_down {
        // The raw-input release can be delayed behind the low-level hook.
        // The hook release is authoritative for the current gesture and must
        // invalidate the fallback before another ordinary key arrives.
        clear_raw_left_win_down();
    }
    if ev.is_key_down {
        state.router.sync_passed_keys(|key| {
            is_key_physically_down(key) || (key == vk::LWIN && raw_left_win_down())
        });
        // Another global hook can swallow Left Win's key-down while allowing
        // the chord key through. Reconstruct the modifier from the physical
        // key state so Win+1, Win+H, and the other chords still route here.
        if ev.vk != vk::LWIN
            && !state.router.win_down()
            && (is_key_physically_down(vk::LWIN) || raw_left_win_down())
        {
            let _ = state.router.route_input(KeyEvent {
                vk: vk::LWIN,
                is_key_down: true,
            });
        }
    }
    let old_mode = state.router.custom_mode_id();
    let (decision, input) = state.router.route_input(ev);
    if decision.is_app_key_press(ev) {
        PASSED_APP_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
    }
    let mut wake = old_mode != state.router.custom_mode_id();
    if let Some(input) = input {
        let _ = state.tx.send(input);
        wake = true;
    }
    // SendInput can reenter this callback to acknowledge the tagged mask.
    drop(guard);
    let sent = send_start_mask(decision.mask);
    if wake {
        let _ = unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0)) };
    }
    decision.consume(sent)
}

/// RAII guard for a live Win32 `WH_KEYBOARD_LL` global keyboard hook routing through `HotkeyRouter`.
/// ONLY installed inside an explicit `motionwm session --opt-in` run.
#[cfg(windows)]
pub struct KeyboardHookGuard {
    hook: windows::Win32::UI::WindowsAndMessaging::HHOOK,
}

#[cfg(windows)]
impl KeyboardHookGuard {
    pub fn install(resize_step_percent: i32, tx: Sender<KeyboardInput>) -> Result<Self, String> {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CallNextHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED, SetWindowsHookExW, WH_KEYBOARD_LL,
            WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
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
                        kb.flags.0 & LLKHF_INJECTED.0 != 0,
                        kb.dwExtraInfo,
                    )
                {
                    return LRESULT(1);
                }
            }
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }

        let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
            .map_err(|e| format!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"))?;

        // Callbacks run on this thread when it pumps messages.
        *KEYBOARD_STATE.lock().expect("keyboard state lock") = Some(HookState {
            router: HotkeyRouter::new(resize_step_percent),
            tx,
        });
        Ok(Self { hook })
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
        use windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx;
        let _ = unsafe { UnhookWindowsHookEx(self.hook) };
        if let Ok(mut guard) = KEYBOARD_STATE.lock() {
            *guard = None;
        }
    }
}

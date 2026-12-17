use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use crate::input::{HotkeyRouter, InputAction, KeyEvent, KeyboardInput, StartMask, vk};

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
    if ev.is_key_down {
        state.router.sync_passed_keys(is_key_physically_down);
    }
    let old_mode = state.router.custom_mode_id();
    let (decision, input) = state.router.route_input(ev);
    if decision.action == InputAction::PassThrough {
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

        *KEYBOARD_STATE.lock().expect("keyboard state lock") = Some(HookState {
            router: HotkeyRouter::new(resize_step_percent),
            tx,
        });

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

        Ok(Self { hook })
    }

    pub fn mode_id(&self) -> (bool, Option<usize>) {
        KEYBOARD_STATE
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.router.custom_mode_id()))
            .unwrap_or_default()
    }
    pub fn mode_name() -> Option<String> {
        KEYBOARD_STATE
            .lock()
            .ok()?
            .as_ref()?
            .router
            .mode_name()
            .map(str::to_owned)
    }
    pub fn configure(&self, cfg: &crate::config::MotionConfig) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.configure(cfg).expect("validated bindings");
        }
    }

    pub fn in_resize_mode(&self) -> bool {
        KEYBOARD_STATE
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.router.in_resize_mode()))
            .unwrap_or(false)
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

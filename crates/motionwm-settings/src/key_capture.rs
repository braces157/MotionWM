//! Scoped Win32 `WH_KEYBOARD_LL` shortcut recorder on a dedicated message-loop thread.
//!
//! Only installs while the user actively records a shortcut, swallows intercepted
//! key-down and matching key-up events (preventing Start Menu or MotionWM chords
//! from firing mid-record), mirrors `desktop/ui/Shortcuts.cs` rules, and drains
//! still-held key releases asynchronously so closing capture never cuts off a key-up.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, KBDLLHOOKSTRUCT, KillTimer,
    MSG, PM_NOREMOVE, PeekMessageW, PostQuitMessage, PostThreadMessageW, SetTimer,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

const WM_STOP_RECORDING: u32 = WM_APP + 1;

struct ActiveCapture {
    generation: u64,
    thread_id: u32,
}

static ACTIVE_CAPTURE: Mutex<ActiveCapture> = Mutex::new(ActiveCapture {
    generation: 0,
    thread_id: 0,
});
/// Lock-free mirror of `ACTIVE_CAPTURE.generation` read synchronously inside `ll_keyboard_proc`.
static ACTIVE_CAPTURE_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_HOOK_THREADS: AtomicUsize = AtomicUsize::new(0);

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_ENTER: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_DELETE: u32 = 0x2E;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureEvent {
    Recorded(String),
    Cleared,
    Cancelled,
    Hint(&'static str),
    LostFocus,
}

struct HookState {
    tx: Sender<CaptureEvent>,
    target_hwnd: isize,
    held: HashSet<u32>,
    done: bool,
    generation: u64,
}

thread_local! {
    static HOOK_STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

pub struct KeyCapture {
    rx: Receiver<CaptureEvent>,
    thread_id: u32,
}

impl KeyCapture {
    pub fn start(target_hwnd: isize) -> Result<Self, String> {
        let (my_gen, prev_tid) = {
            let mut active = ACTIVE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
            active.generation = active.generation.wrapping_add(1);
            let next_gen = active.generation;
            ACTIVE_CAPTURE_GEN.store(next_gen, Ordering::Release);
            let prev = std::mem::replace(&mut active.thread_id, 0);
            (next_gen, prev)
        };
        // Retire any previous draining capture so overlapping hooks never leave a
        // stale key-down swallowing ordinary typing after the newer hook takes its key-up.
        if prev_tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(prev_tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();

        thread::spawn(move || {
            if ACTIVE_CAPTURE_GEN.load(Ordering::Acquire) != my_gen {
                let _ = ready_tx.send(Err("Shortcut capture superseded".to_owned()));
                return;
            }
            let tid = unsafe { GetCurrentThreadId() };
            HOOK_STATE.with(|slot| {
                *slot.borrow_mut() = Some(HookState {
                    tx,
                    target_hwnd,
                    held: HashSet::new(),
                    done: false,
                    generation: my_gen,
                });
            });

            let hook =
                match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
                {
                    Ok(h) => h,
                    Err(e) => {
                        HOOK_STATE.with(|slot| *slot.borrow_mut() = None);
                        let _ = ready_tx.send(Err(format!("SetWindowsHookExW failed: {e}")));
                        return;
                    }
                };
            ACTIVE_HOOK_THREADS.fetch_add(1, Ordering::AcqRel);
            // Force-create the thread's Win32 message queue before publishing `tid` so
            // `PostThreadMessageW` can never fail with ERROR_INVALID_THREAD_ID.
            let mut init_msg = MSG::default();
            unsafe {
                let _ = PeekMessageW(&mut init_msg, None, 0, 0, PM_NOREMOVE);
            }
            let timer_id = unsafe { SetTimer(None, 0, 100, None) };
            let still_current = {
                let mut active = ACTIVE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
                if active.generation == my_gen {
                    active.thread_id = tid;
                    true
                } else {
                    false
                }
            };
            if !still_current {
                if timer_id != 0 {
                    unsafe {
                        let _ = KillTimer(None, timer_id);
                    }
                }
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
                ACTIVE_HOOK_THREADS.fetch_sub(1, Ordering::AcqRel);
                HOOK_STATE.with(|slot| *slot.borrow_mut() = None);
                let _ = ready_tx.send(Err("Shortcut capture superseded".to_owned()));
                return;
            }
            let _ = ready_tx.send(Ok(tid));

            let mut msg = MSG::default();
            loop {
                let res = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
                if res <= 0 {
                    break;
                }
                if msg.message == WM_STOP_RECORDING {
                    let quit_now = HOOK_STATE.with(|slot| {
                        let mut guard = slot.borrow_mut();
                        let Some(st) = guard.as_mut() else {
                            return true;
                        };
                        st.done = true;
                        if ACTIVE_CAPTURE_GEN.load(Ordering::Acquire) != st.generation {
                            st.held.clear();
                            return true;
                        }
                        st.held.is_empty()
                    });
                    if quit_now {
                        break;
                    }
                    continue;
                }
                if msg.message == WM_TIMER {
                    let should_quit = HOOK_STATE.with(|slot| {
                        let mut guard = slot.borrow_mut();
                        let Some(st) = guard.as_mut() else {
                            return true;
                        };
                        // Exit immediately if superseded by a newer capture, even before `st.done`.
                        if ACTIVE_CAPTURE_GEN.load(Ordering::Acquire) != st.generation {
                            st.done = true;
                            st.held.clear();
                            return true;
                        }
                        if st.done {
                            return st.held.is_empty();
                        }
                        if st.target_hwnd != 0 {
                            let fg = unsafe { GetForegroundWindow().0 as isize };
                            if fg != st.target_hwnd {
                                st.done = true;
                                let _ = st.tx.send(CaptureEvent::LostFocus);
                                return st.held.is_empty();
                            }
                        }
                        false
                    });
                    if should_quit {
                        break;
                    }
                    continue;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            if timer_id != 0 {
                unsafe {
                    let _ = KillTimer(None, timer_id);
                }
            }
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
            ACTIVE_HOOK_THREADS.fetch_sub(1, Ordering::AcqRel);
            {
                let mut active = ACTIVE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
                if active.thread_id == tid {
                    active.thread_id = 0;
                }
            }
            HOOK_STATE.with(|slot| *slot.borrow_mut() = None);
        });

        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self { rx, thread_id }),
            Ok(Err(err)) => Err(err),
            Err(_) => Err("Shortcut capture thread exited unexpectedly".to_owned()),
        }
    }

    pub fn poll(&self) -> Option<CaptureEvent> {
        self.rx.try_recv().ok()
    }
}

impl Drop for KeyCapture {
    fn drop(&mut self) {
        if self.thread_id != 0 {
            // Stop recording immediately, but let the worker asynchronously drain
            // any still-held key-ups so intercepted releases stay suppressed.
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_STOP_RECORDING, WPARAM(0), LPARAM(0));
            }
        }
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if is_down || is_up {
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let swallow = HOOK_STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                // Synchronously yield to any newer capture even if Windows delivers
                // this sent hook callback before the posted WM_QUIT is dequeued.
                handle_hook_event(
                    st,
                    info.vkCode,
                    is_down,
                    ACTIVE_CAPTURE_GEN.load(Ordering::Acquire),
                )
            });
            if swallow {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn handle_hook_event(st: &mut HookState, vk: u32, down: bool, active_gen: u64) -> bool {
    if active_gen != st.generation {
        st.done = true;
        st.held.clear();
        unsafe { PostQuitMessage(0) };
        return false;
    }
    process_key_event(st, vk, down)
}

fn process_key_event(st: &mut HookState, vk: u32, down: bool) -> bool {
    if !down {
        let ours = st.held.remove(&vk);
        if st.done && st.held.is_empty() {
            unsafe { PostQuitMessage(0) };
        }
        return ours;
    }

    // MotionWM leaves Right Win to Windows.
    if st.done || vk == VK_RWIN {
        return st.held.contains(&vk);
    }

    st.held.insert(vk);
    if modifier_name(vk).is_some() {
        return true;
    }

    let order = ["Win", "Ctrl", "Alt", "Shift"];
    let mods: Vec<&'static str> = order
        .into_iter()
        .filter(|m| st.held.iter().any(|&k| modifier_name(k) == Some(*m)))
        .collect();

    if vk == VK_ESCAPE {
        st.done = true;
        let _ = st.tx.send(CaptureEvent::Cancelled);
        return true;
    }

    if mods.is_empty() && (vk == VK_BACK || vk == VK_DELETE) {
        st.done = true;
        let _ = st.tx.send(CaptureEvent::Cleared);
        return true;
    }

    if mods.is_empty() || mods.iter().all(|&m| m == "Shift") {
        let _ = st.tx.send(CaptureEvent::Hint("Include Win, Ctrl, or Alt"));
        return true;
    }

    let Some(key_name) = key_name_of(vk) else {
        let _ = st.tx.send(CaptureEvent::Hint("That key is not supported"));
        return true;
    };

    if mods.contains(&"Alt")
        && (vk == VK_TAB || (mods.len() == 2 && mods[1] == "Shift" && vk == b'Q' as u32))
    {
        let _ = st
            .tx
            .send(CaptureEvent::Hint("Alt+Tab and Alt+Shift+Q are reserved"));
        return true;
    }

    let mut chord = mods.join("+");
    chord.push('+');
    chord.push_str(&key_name);
    st.done = true;
    let _ = st.tx.send(CaptureEvent::Recorded(chord));
    true
}

fn modifier_name(vk: u32) -> Option<&'static str> {
    match vk {
        VK_LWIN => Some("Win"),
        0x10 | 0xA0 | 0xA1 => Some("Shift"),
        0x11 | 0xA2 | 0xA3 => Some("Ctrl"),
        0x12 | 0xA4 | 0xA5 => Some("Alt"),
        _ => None,
    }
}

/// Maps Windows virtual-key codes to the exact names `motionwm.exe` parses.
fn key_name_of(vk: u32) -> Option<String> {
    let static_name = match vk {
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x2D => "Insert",
        VK_DELETE => "Delete",
        VK_ENTER => "Enter",
        VK_SPACE => "Space",
        VK_TAB => "Tab",
        VK_BACK => "Backspace",
        0xBA => "Semicolon",
        0xBC => "Comma",
        0xBE => "Period",
        0xBF => "Slash",
        0xC0 => "Grave",
        0xDB => "[",
        0xDC => "Backslash",
        0xDD => "]",
        0xDE => "Quote",
        0xBD => "Minus",
        0xBB => "Plus",
        _ => "",
    };
    if !static_name.is_empty() {
        return Some(static_name.to_owned());
    }
    if (0x60..=0x69).contains(&vk) {
        return Some(format!("Numpad{}", vk - 0x60));
    }
    if (b'0' as u32..=b'9' as u32).contains(&vk) || (b'A' as u32..=b'Z' as u32).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x70..=0x87).contains(&vk) {
        return Some(format!("F{}", vk - 0x6F));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> (HookState, Receiver<CaptureEvent>) {
        let (tx, rx) = mpsc::channel();
        (
            HookState {
                tx,
                target_hwnd: 0,
                held: HashSet::new(),
                done: false,
                generation: 0,
            },
            rx,
        )
    }

    #[test]
    fn records_win_chord_and_swallows_release() {
        let (mut st, rx) = test_state();
        assert!(process_key_event(&mut st, VK_LWIN, true));
        assert!(process_key_event(&mut st, b'H' as u32, true));
        assert_eq!(
            rx.recv().unwrap(),
            CaptureEvent::Recorded("Win+H".to_owned())
        );
        assert!(st.done);
        assert!(process_key_event(&mut st, b'H' as u32, false));
        assert!(process_key_event(&mut st, VK_LWIN, false));
    }

    #[test]
    fn rejects_reserved_and_shift_only_chords() {
        let (mut st, rx) = test_state();
        assert!(process_key_event(&mut st, 0xA0, true));
        assert!(process_key_event(&mut st, b'A' as u32, true));
        assert_eq!(
            rx.recv().unwrap(),
            CaptureEvent::Hint("Include Win, Ctrl, or Alt")
        );
        assert!(!st.done);
        assert!(process_key_event(&mut st, b'A' as u32, false));
        assert!(process_key_event(&mut st, 0xA0, false));

        assert!(process_key_event(&mut st, 0xA4, true));
        assert!(process_key_event(&mut st, VK_TAB, true));
        assert_eq!(
            rx.recv().unwrap(),
            CaptureEvent::Hint("Alt+Tab and Alt+Shift+Q are reserved")
        );
        assert!(!st.done);
    }

    #[test]
    fn bare_backspace_unbinds_and_right_win_passes_through() {
        let (mut st, rx) = test_state();
        assert!(!process_key_event(&mut st, VK_RWIN, true));
        assert!(process_key_event(&mut st, VK_BACK, true));
        assert_eq!(rx.recv().unwrap(), CaptureEvent::Cleared);
        assert!(st.done);
    }

    #[test]
    fn superseded_hook_passes_through_fresh_key_and_clears_held() {
        let (mut st, _rx) = test_state();
        st.generation = 1;
        assert!(handle_hook_event(&mut st, VK_LWIN, true, 1));
        assert!(handle_hook_event(&mut st, b'H' as u32, true, 1));
        assert!(st.held.contains(&(b'H' as u32)));

        // Once generation advances, even a fresh H press passes through unsuppressed.
        assert!(!handle_hook_event(&mut st, b'H' as u32, true, 2));
        assert!(st.done);
        assert!(st.held.is_empty());
    }

    #[test]
    fn overlapping_windows_captures_retire_previous_hook_thread() {
        use std::time::{Duration, Instant};

        static CAPTURE_TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = CAPTURE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        fn wait_for_threads(expected: usize) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while ACTIVE_HOOK_THREADS.load(Ordering::Acquire) != expected
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(ACTIVE_HOOK_THREADS.load(Ordering::Acquire), expected);
        }

        let cap1 = KeyCapture::start(0).expect("first WH_KEYBOARD_LL hook must install");
        wait_for_threads(1);

        // Starting a second capture while the first is still alive must synchronously
        // advance generation and retire the older Win32 hook thread.
        let cap2 = KeyCapture::start(0).expect("second WH_KEYBOARD_LL hook must install");
        wait_for_threads(1);

        drop(cap1);
        wait_for_threads(1);

        drop(cap2);
        wait_for_threads(0);
    }
}

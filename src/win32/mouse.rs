//! Hears the buttons and the wheel of the mouse while the user holds Left Win, or a window with
//! the mouse.
//!
//! Every movement of the mouse waits for such a hook. So it is there only for that time, and
//! a game never has to do with it.

use std::cell::Cell;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, MSLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};

use crate::input::{KeyEvent, vk};

thread_local! {
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
}

/// Only for the thread that hears the keyboard. It goes on to look for messages.
pub(super) fn listen(on: bool) {
    match (HOOK.get(), on) {
        (None, true) => {
            let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0) };
            match hook {
                Ok(hook) => HOOK.set(Some(hook)),
                Err(err) => eprintln!("MotionWM cannot hear the mouse: {err}"),
            }
        }
        (Some(hook), false) => {
            HOOK.set(None);
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        }
        _ => {}
    }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let message = wparam.0 as u32;
    let is_wheel = matches!(message, WM_MOUSEWHEEL | WM_MOUSEHWHEEL);
    let is_button_msg = matches!(
        message,
        WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
    );
    if code >= 0 && lparam.0 != 0 && (is_wheel || is_button_msg) {
        let mouse = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let at = (mouse.pt.x, mouse.pt.y);
        let xbutton = || match (mouse.mouseData >> 16) as u16 {
            XBUTTON1 => Some(vk::XBUTTON1),
            XBUTTON2 => Some(vk::XBUTTON2),
            _ => None,
        };
        let button = match message {
            WM_LBUTTONDOWN => Some((vk::LBUTTON, true)),
            WM_LBUTTONUP => Some((vk::LBUTTON, false)),
            WM_RBUTTONDOWN => Some((vk::RBUTTON, true)),
            WM_RBUTTONUP => Some((vk::RBUTTON, false)),
            WM_MBUTTONDOWN => Some((vk::MBUTTON, true)),
            WM_MBUTTONUP => Some((vk::MBUTTON, false)),
            WM_XBUTTONDOWN => xbutton().map(|vk| (vk, true)),
            WM_XBUTTONUP => xbutton().map(|vk| (vk, false)),
            _ => None,
        };
        let is_ours = if let Some((vk, is_key_down)) = button {
            super::hooks::route_button(KeyEvent { vk, is_key_down }, at, mouse.time)
        } else if is_wheel {
            let turned = i32::from((mouse.mouseData >> 16) as i16);
            super::hooks::route_wheel(message == WM_MOUSEHWHEEL, turned, at, mouse.time)
        } else {
            false
        };
        if is_ours {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

//! Lets hidden Chromium windows paint while their previews are on screen.
//!
//! Chromium stops painting a window that others cover, except while window previews are
//! visible. It recognizes them by the class of the window they are in, and only knows the
//! one Windows 10 used for Alt + Tab. Without help, a window that was resized while it was
//! hidden stays half painted in the Alt + Tab of Windows 11.
//! Source: `ProcessEventHookCallback` in Chromium's `native_window_occlusion_tracker_win.cc`.

use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, IsWindowVisible, RegisterClassW,
    SW_HIDE, SW_SHOWNA, ShowWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// What Chromium looks for.
const ANNOUNCED: PCWSTR = w!("MultitaskingViewFrame");

/// Alt + Tab, Task View and the taskbar previews of Windows 11.
const SWITCHER: &str = "XamlExplorerHostIslandWindow";

/// An invisible window whose class says that previews are on screen while it is shown.
pub(super) struct PreviewSign(HWND);

impl PreviewSign {
    pub(super) fn new() -> Option<Self> {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            let registered = *REGISTERED.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    lpszClassName: ANNOUNCED,
                    ..Default::default()
                }) != 0
            });
            if !registered {
                return None;
            }
            // Nothing is ever drawn into it, and it lies outside of every display.
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                ANNOUNCED,
                PCWSTR::null(),
                WS_POPUP,
                -32_000,
                -32_000,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )
            .ok()
            .map(Self)
        }
    }

    pub(super) fn show(&self, on: bool) {
        let _ = unsafe { ShowWindow(self.0, if on { SW_SHOWNA } else { SW_HIDE }) };
    }
}

impl Drop for PreviewSign {
    fn drop(&mut self) {
        if unsafe { IsWindowVisible(self.0) }.as_bool() {
            self.show(false);
            // Chromium asks for the class a moment later, and must still find it.
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

pub(super) fn is_switcher(hwnd: isize) -> bool {
    class_name(HWND(hwnd as *mut _)) == SWITCHER
}

fn class_name(hwnd: HWND) -> String {
    let mut name = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..len.max(0) as usize])
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use super::*;
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, MSG, PM_REMOVE, PeekMessageW,
        WINEVENT_OUTOFCONTEXT,
    };

    static HEARD: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());

    unsafe extern "system" fn hear(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        if class_name(hwnd) == "MultitaskingViewFrame" {
            HEARD.lock().unwrap().push((event, hwnd.0 as isize));
        }
    }

    /// Listens on its own thread the way Chromium does.
    fn listen(ready: &AtomicBool) -> Vec<(u32, isize)> {
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_HIDE,
                None,
                Some(hear),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        ready.store(true, Ordering::Release);
        let limit = Instant::now() + Duration::from_secs(5);
        let heard = loop {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            let heard = HEARD.lock().unwrap().clone();
            if heard.len() >= 4 || Instant::now() > limit {
                break heard;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let _ = unsafe { UnhookWinEvent(hook) };
        heard
    }

    #[test]
    fn other_apps_hear_that_previews_open_and_close() {
        let ready = Arc::new(AtomicBool::new(false));
        let listener = std::thread::spawn({
            let ready = ready.clone();
            move || listen(&ready)
        });
        while !ready.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let sign = PreviewSign::new().unwrap();
        let hwnd = sign.0.0 as isize;
        assert!(!is_switcher(hwnd));
        sign.show(true);
        sign.show(true);
        sign.show(false);
        sign.show(true);
        // One that goes away while it is shown must not leave Chromium painting.
        drop(sign);

        let heard = listener.join().unwrap();
        let (show, hide) = ((EVENT_OBJECT_SHOW, hwnd), (EVENT_OBJECT_HIDE, hwnd));
        assert_eq!(heard, [show, hide, show, hide]);
    }
}

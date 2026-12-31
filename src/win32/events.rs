use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

/// Live desktop events emitted by `SetWinEventHook` and `SystemEventWindow`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SystemEvent {
    /// An app has made a window that nobody can see yet, see [`NewWindowWatcher`].
    WindowCreated {
        hwnd: isize,
    },
    WindowShown {
        hwnd: isize,
    },
    WindowUncloaked {
        hwnd: isize,
    },
    WindowHidden {
        hwnd: isize,
    },
    WindowDestroyed {
        hwnd: isize,
    },
    WindowTitleChanged {
        hwnd: isize,
    },
    ForegroundChanged {
        hwnd: isize,
    },
    MoveSizeStart {
        hwnd: isize,
    },
    MoveSizeEnd {
        hwnd: isize,
    },
    LocationChanged {
        hwnd: isize,
    },
    Minimized {
        hwnd: isize,
    },
    Unminimized {
        hwnd: isize,
    },
    DisplayChanged,
    ThemeChanged,
    PowerSuspend,
    PowerResume,
    TaskbarCreated,
}

static EVENT_TX: Mutex<Option<Sender<SystemEvent>>> = Mutex::new(None);
static MOUSE_MOVED: AtomicBool = AtomicBool::new(false);

pub fn take_mouse_moved() -> bool {
    MOUSE_MOVED.swap(false, Ordering::AcqRel)
}

/// RAII guard for Win32 `SetWinEventHook` subscriptions (`WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS`).
#[cfg(windows)]
pub struct WinEventWatcher {
    hooks: Vec<windows::Win32::UI::Accessibility::HWINEVENTHOOK>,
}

#[cfg(windows)]
impl WinEventWatcher {
    pub fn install(tx: Sender<SystemEvent>) -> Result<Self, String> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
        use windows::Win32::UI::WindowsAndMessaging::{
            EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
            EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW,
            EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART,
            OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
        };

        unsafe extern "system" fn win_event_cb(
            _hook: HWINEVENTHOOK,
            event: u32,
            hwnd: HWND,
            id_object: i32,
            id_child: i32,
            _event_thread: u32,
            _event_time: u32,
        ) {
            if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.0.is_null() {
                return;
            }
            let raw = hwnd.0 as isize;
            let mapped = match event {
                EVENT_OBJECT_SHOW => SystemEvent::WindowShown { hwnd: raw },
                EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED => SystemEvent::WindowHidden { hwnd: raw },
                EVENT_OBJECT_UNCLOAKED => SystemEvent::WindowUncloaked { hwnd: raw },
                EVENT_OBJECT_DESTROY => SystemEvent::WindowDestroyed { hwnd: raw },
                EVENT_SYSTEM_FOREGROUND => SystemEvent::ForegroundChanged { hwnd: raw },
                EVENT_SYSTEM_MOVESIZESTART => SystemEvent::MoveSizeStart { hwnd: raw },
                EVENT_SYSTEM_MOVESIZEEND => SystemEvent::MoveSizeEnd { hwnd: raw },
                EVENT_OBJECT_LOCATIONCHANGE => SystemEvent::LocationChanged { hwnd: raw },
                EVENT_OBJECT_NAMECHANGE => SystemEvent::WindowTitleChanged { hwnd: raw },
                EVENT_SYSTEM_MINIMIZESTART => SystemEvent::Minimized { hwnd: raw },
                EVENT_SYSTEM_MINIMIZEEND => SystemEvent::Unminimized { hwnd: raw },
                _ => return,
            };
            if let Ok(guard) = EVENT_TX.try_lock()
                && let Some(sender) = guard.as_ref()
            {
                let _ = sender.send(mapped);
            }
        }

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE),
        ];

        let mut hooks = Vec::with_capacity(ranges.len());
        for (min_ev, max_ev) in ranges {
            let h =
                unsafe { SetWinEventHook(min_ev, max_ev, None, Some(win_event_cb), 0, 0, flags) };
            if !h.is_invalid() {
                hooks.push(h);
            }
        }
        if hooks.is_empty() {
            return Err("SetWinEventHook failed to register any WinEvent range".to_owned());
        }
        // Out-of-context events are delivered by this thread's message loop.
        *EVENT_TX.lock().expect("event tx lock") = Some(tx);
        Ok(Self { hooks })
    }
}

#[cfg(windows)]
impl Drop for WinEventWatcher {
    fn drop(&mut self) {
        use windows::Win32::UI::Accessibility::UnhookWinEvent;
        for h in self.hooks.drain(..) {
            let _ = unsafe { UnhookWinEvent(h) };
        }
        if let Ok(mut guard) = EVENT_TX.lock() {
            *guard = None;
        }
    }
}

/// Hears about new windows before anyone can see them. An app often shows its window
/// 10 ms after it has made it, so this happens on a thread of its own.
#[cfg(windows)]
pub struct NewWindowWatcher {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Takes the news and wakes the thread that handles them.
#[cfg(windows)]
type NewsDesk = (Sender<SystemEvent>, std::sync::Arc<dyn Fn() + Send + Sync>);

#[cfg(windows)]
static NEW_WINDOWS: Mutex<Option<NewsDesk>> = Mutex::new(None);

#[cfg(windows)]
impl NewWindowWatcher {
    pub fn install(
        tx: Sender<SystemEvent>,
        wake: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
        use windows::Win32::UI::WindowsAndMessaging::{
            EVENT_OBJECT_CREATE, GetMessageW, MSG, OBJID_WINDOW, WINEVENT_OUTOFCONTEXT,
            WINEVENT_SKIPOWNPROCESS,
        };

        unsafe extern "system" fn on_created(
            _hook: HWINEVENTHOOK,
            _event: u32,
            hwnd: HWND,
            id_object: i32,
            id_child: i32,
            _event_thread: u32,
            _event_time: u32,
        ) {
            let hwnd = hwnd.0 as isize;
            if id_object != OBJID_WINDOW.0
                || id_child != 0
                || !super::Win32Backend::may_become_app_window(hwnd)
            {
                return;
            }
            if let Ok(desk) = NEW_WINDOWS.lock()
                && let Some((tx, wake)) = desk.as_ref()
                && tx.send(SystemEvent::WindowCreated { hwnd }).is_ok()
            {
                wake();
            }
        }

        *NEW_WINDOWS.lock().expect("new window lock") = Some((tx, wake));
        // If anything fails from here on, it takes that back.
        let mut watcher = Self {
            thread_id: 0,
            thread: None,
        };
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("motionwm-new-windows".to_owned())
            .spawn(move || {
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_CREATE,
                        EVENT_OBJECT_CREATE,
                        None,
                        Some(on_created),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                let _ = ready_tx.send((unsafe { GetCurrentThreadId() }, !hook.is_invalid()));
                let mut msg = MSG::default();
                // The callback runs in here. `WM_QUIT` ends it.
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
                let _ = unsafe { UnhookWinEvent(hook) };
            })
            .map_err(|e| e.to_string())?;
        watcher.thread = Some(thread);
        let (thread_id, hooked) = ready_rx.recv().map_err(|e| e.to_string())?;
        watcher.thread_id = thread_id;
        if hooked {
            Ok(watcher)
        } else {
            Err("SetWinEventHook failed for new windows".to_owned())
        }
    }
}

#[cfg(windows)]
impl Drop for NewWindowWatcher {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Ok(mut desk) = NEW_WINDOWS.lock() {
            *desk = None;
        }
    }
}

/// The message that every top-level window gets when Explorer has started.
#[cfg(windows)]
fn taskbar_created() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(windows::core::w!("TaskbarCreated")) })
}

/// Hidden top-level message window listening for `WM_DISPLAYCHANGE`, `WM_DPICHANGED`,
/// `WM_SETTINGCHANGE`, `TaskbarCreated`, and `WM_POWERBROADCAST` (sleep/resume).
#[cfg(windows)]
pub struct SystemEventWindow {
    hwnd_raw: isize,
}

#[cfg(windows)]
impl SystemEventWindow {
    pub fn create() -> Result<Self, String> {
        Self::create_window(false)
    }

    /// Keep keyboard packets on the hook thread even while placement blocks the UI.
    pub(super) fn keyboard_sink() -> Result<Self, String> {
        Self::create_window(true)
    }

    fn create_window(keyboard: bool) -> Result<Self, String> {
        use std::sync::Once;
        use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::Input::{
            GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
            RIDEV_INPUTSINK, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, HWND_MESSAGE,
            MSGFLT_ALLOW, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
            RegisterClassExW, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_INPUT, WM_POWERBROADCAST,
            WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::PCWSTR;

        static REGISTER: Once = Once::new();
        let class_wide: Vec<u16> = "MotionWM_SystemEvents_V1"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe extern "system" fn sys_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_INPUT {
                let mut raw = RAWINPUT::default();
                let mut size = std::mem::size_of::<RAWINPUT>() as u32;
                let copied = unsafe {
                    GetRawInputData(
                        HRAWINPUT(lparam.0 as *mut _),
                        RID_INPUT,
                        Some((&mut raw as *mut RAWINPUT).cast()),
                        &mut size,
                        std::mem::size_of::<RAWINPUTHEADER>() as u32,
                    )
                };
                if copied != u32::MAX {
                    if raw.header.dwType == RIM_TYPEMOUSE.0 {
                        const RAW_MOUSE_MOVE_ABSOLUTE: u16 = 0x0001;
                        let mouse = unsafe { raw.data.mouse };
                        let moved = (mouse.usFlags.0 & RAW_MOUSE_MOVE_ABSOLUTE) != 0
                            || mouse.lLastX != 0
                            || mouse.lLastY != 0;
                        if moved {
                            MOUSE_MOVED.store(true, Ordering::Release);
                        }
                    } else if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
                        use windows::Win32::UI::WindowsAndMessaging::{
                            GetMessageTime, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
                        };
                        let keyboard = unsafe { raw.data.keyboard };
                        if matches!(
                            keyboard.Message,
                            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
                        ) {
                            let is_key_down =
                                matches!(keyboard.Message, WM_KEYDOWN | WM_SYSKEYDOWN);
                            if keyboard.VKey == crate::input::vk::LWIN {
                                super::hooks::raw_left_win(
                                    is_key_down,
                                    unsafe { GetMessageTime() } as u32,
                                );
                            } else if is_key_down
                                && keyboard.VKey != crate::input::vk::RWIN
                                && !raw.header.hDevice.is_invalid()
                            {
                                super::hooks::note_raw_key_down(keyboard.VKey);
                            }
                        }
                    }
                }
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let ev = match msg {
                WM_DISPLAYCHANGE | WM_DPICHANGED => Some(SystemEvent::DisplayChanged),
                WM_SETTINGCHANGE => {
                    let is_theme = lparam.0 != 0
                        && unsafe {
                            let ptr = lparam.0 as *const u16;
                            let mut len = 0usize;
                            while len < 32 && *ptr.add(len) != 0 {
                                len += 1;
                            }
                            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
                                .eq_ignore_ascii_case("ImmersiveColorSet")
                        };
                    if is_theme {
                        Some(SystemEvent::ThemeChanged)
                    } else {
                        Some(SystemEvent::DisplayChanged)
                    }
                }
                _ if msg == taskbar_created() => Some(SystemEvent::TaskbarCreated),
                WM_POWERBROADCAST => match wparam.0 as u32 {
                    PBT_APMSUSPEND => Some(SystemEvent::PowerSuspend),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => Some(SystemEvent::PowerResume),
                    _ => None,
                },
                _ => None,
            };
            if let Some(system_ev) = ev
                && let Ok(guard) = EVENT_TX.try_lock()
                && let Some(sender) = guard.as_ref()
            {
                let _ = sender.send(system_ev);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .map(Into::into)
            .map_err(|e| e.to_string())?;

        REGISTER.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(sys_wnd_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_wide.as_ptr()),
                ..Default::default()
            };
            let _ = unsafe { RegisterClassExW(&wc) };
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class_wide.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                keyboard.then_some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| format!("SystemEventWindow CreateWindowExW failed: {e}"))?;

        let register = |usage| {
            let rid = [RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: usage,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            }];
            unsafe { RegisterRawInputDevices(&rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32) }
        };
        if !keyboard {
            // Explorer and non-elevated AppBars have fewer rights than a manager that runs as administrator.
            let _ =
                unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created(), MSGFLT_ALLOW, None) };
            let _ =
                unsafe { ChangeWindowMessageFilterEx(hwnd, WM_SETTINGCHANGE, MSGFLT_ALLOW, None) };
        }
        let (usage, device) = if keyboard {
            (0x06, "keyboard")
        } else {
            (0x02, "mouse")
        };
        if let Err(err) = register(usage) {
            eprintln!("warning: raw {device} input registration failed: {err}");
        }

        Ok(Self {
            hwnd_raw: hwnd.0 as isize,
        })
    }

    pub fn raw_handle(&self) -> isize {
        self.hwnd_raw
    }
}

#[cfg(windows)]
impl Drop for SystemEventWindow {
    fn drop(&mut self) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow};
        let h = HWND(self.hwnd_raw as *mut _);
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = DestroyWindow(h);
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_new_explorer_makes_the_session_look_at_the_displays() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_NULL};
        let window = SystemEventWindow::create().unwrap();
        let hwnd = HWND(window.raw_handle() as *mut _);
        let (tx, rx) = std::sync::mpsc::channel();
        *EVENT_TX.lock().unwrap() = Some(tx);
        for message in [WM_NULL, taskbar_created()] {
            unsafe { SendMessageW(hwnd, message, None, None) };
        }
        *EVENT_TX.lock().unwrap() = None;
        assert_eq!(rx.iter().collect::<Vec<_>>(), [SystemEvent::TaskbarCreated]);
    }
}

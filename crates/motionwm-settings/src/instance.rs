//! Single-instance mutex (`Local\MotionWM_Settings`) and wake event
//! (`Local\MotionWM_ShowSettings`) matching `desktop/ui/Program.cs` and `desktop/setup.iss`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::w;

pub enum InstanceLock {
    Primary(SingleInstanceGuard),
    SecondaryNotified,
}

pub struct SingleInstanceGuard {
    mutex_raw: isize,
    show_event_raw: isize,
    stop: Arc<AtomicBool>,
    hwnd: Arc<AtomicIsize>,
    watcher: Option<JoinHandle<()>>,
}

impl SingleInstanceGuard {
    pub fn noop() -> Self {
        Self {
            mutex_raw: 0,
            show_event_raw: 0,
            stop: Arc::new(AtomicBool::new(true)),
            hwnd: Arc::new(AtomicIsize::new(0)),
            watcher: None,
        }
    }

    pub fn set_window_hwnd(&self, hwnd: isize) {
        self.hwnd.store(hwnd, Ordering::Release);
    }

    fn start_watcher(&mut self) {
        if self.show_event_raw == 0 || self.watcher.is_some() {
            return;
        }
        let ev_raw = self.show_event_raw;
        let stop = Arc::clone(&self.stop);
        let hwnd_slot = Arc::clone(&self.hwnd);
        self.watcher = Some(thread::spawn(move || {
            let ev = HANDLE(ev_raw as *mut _);
            while !stop.load(Ordering::Acquire) {
                let res = unsafe { WaitForSingleObject(ev, 250) };
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if res == WAIT_OBJECT_0 {
                    let raw = hwnd_slot.load(Ordering::Acquire);
                    if raw != 0 {
                        let hwnd = HWND(raw as *mut _);
                        unsafe {
                            if IsIconic(hwnd).as_bool() {
                                let _ = ShowWindow(hwnd, SW_RESTORE);
                            }
                            let _ = SetForegroundWindow(hwnd);
                        }
                    }
                }
            }
        }));
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.show_event_raw != 0 {
            let ev = HANDLE(self.show_event_raw as *mut _);
            unsafe {
                let _ = SetEvent(ev);
            }
        }
        if let Some(handle) = self.watcher.take() {
            let _ = handle.join();
        }
        unsafe {
            if self.show_event_raw != 0 {
                let _ = CloseHandle(HANDLE(self.show_event_raw as *mut _));
            }
            if self.mutex_raw != 0 {
                let _ = CloseHandle(HANDLE(self.mutex_raw as *mut _));
            }
        }
    }
}

/// Acquires `Local\MotionWM_Settings` unless `allow_multi` is set.
/// A second instance signals `Local\MotionWM_ShowSettings` so the existing window surfaces.
pub fn acquire(allow_multi: bool) -> InstanceLock {
    if allow_multi {
        return InstanceLock::Primary(SingleInstanceGuard::noop());
    }
    unsafe {
        let Ok(mutex) = CreateMutexW(None, true, w!(r"Local\MotionWM_Settings")) else {
            return InstanceLock::Primary(SingleInstanceGuard::noop());
        };
        let already = GetLastError() == ERROR_ALREADY_EXISTS;
        let show = CreateEventW(None, false, false, w!(r"Local\MotionWM_ShowSettings")).ok();
        if already {
            if let Some(ev) = show {
                let _ = SetEvent(ev);
                let _ = CloseHandle(ev);
            }
            let _ = CloseHandle(mutex);
            return InstanceLock::SecondaryNotified;
        }
        let mut guard = SingleInstanceGuard {
            mutex_raw: mutex.0 as isize,
            show_event_raw: show.map_or(0, |h| h.0 as isize),
            stop: Arc::new(AtomicBool::new(false)),
            hwnd: Arc::new(AtomicIsize::new(0)),
            watcher: None,
        };
        guard.start_watcher();
        InstanceLock::Primary(guard)
    }
}

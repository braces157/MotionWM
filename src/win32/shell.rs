use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use windows::Win32::Foundation::{
    E_POINTER, GetLastError, HANDLE, HWND, SetLastError, WIN32_ERROR,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IServiceProvider,
};
use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetPropW, GetWindowLongW, IsHungAppWindow, IsWindowVisible, RemovePropW, SetPropW,
    SetWindowLongW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{GUID, HRESULT, IUnknown_Vtbl, Interface, PCWSTR, imp::define_interface, w};

use super::{HandleFingerprint, PlatformBackend, PlatformError, Win32Backend};

// Undocumented Explorer interfaces. Only the slots up to the called methods are needed.
// ABI: glzr-io/glazewm v3.10.1, wm-platform/src/platform_impl/windows/com.rs.
const SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
define_interface!(Views, ViewsVtbl, 0x1841c6d7_4f9d_42c0_af41_8747538f10e5);
define_interface!(View, ViewVtbl, 0x372e1d3b_38d3_42e4_a15b_8ab2b178f513);

#[repr(C)]
pub struct ViewsVtbl {
    base: IUnknown_Vtbl,
    reserved: [usize; 3],
    for_hwnd: unsafe extern "system" fn(*mut c_void, HWND, *mut Option<View>) -> HRESULT,
}

#[repr(C)]
pub struct ViewVtbl {
    base: IUnknown_Vtbl,
    reserved: [usize; 9],
    set_cloak: unsafe extern "system" fn(*mut c_void, u32, i32) -> HRESULT,
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(super) struct Shell {
    /// The desktop window of the Explorer that this is a connection to.
    desktop: isize,
    views: Views,
    taskbar: Option<ITaskbarList>,
    // Release the apartment-bound interfaces before balancing CoInitializeEx.
    _apartment: Apartment,
}

impl Shell {
    fn connect() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let apartment = Apartment;
            let provider: IServiceProvider = CoCreateInstance(&SHELL, None, CLSCTX_ALL)?;
            let views = provider.QueryService(&Views::IID)?;
            let taskbar: Option<ITaskbarList> =
                CoCreateInstance(&TaskbarList, None, CLSCTX_ALL).ok();
            if let Some(tb) = &taskbar {
                let _ = tb.HrInit();
            }
            Ok(Self {
                desktop: Win32Backend::shell_window(),
                views,
                taskbar,
                _apartment: apartment,
            })
        }
    }

    fn view(&self, hwnd: HWND) -> windows::core::Result<View> {
        let mut view = None;
        unsafe { (self.views.vtable().for_hwnd)(self.views.as_raw(), hwnd, &mut view).ok()? };
        view.ok_or_else(|| E_POINTER.into())
    }

    fn delete_tab(&self, hwnd: HWND) {
        if let Some(tb) = &self.taskbar {
            let _ = unsafe { tb.DeleteTab(hwnd) };
        }
    }

    fn add_tab(&self, hwnd: HWND) {
        if let Some(tb) = &self.taskbar {
            let _ = unsafe { tb.AddTab(hwnd) };
        }
    }
}

const MARKER: PCWSTR = w!("MotionWM_ShellCloak_V1");
const SWITCHER_MARKER: PCWSTR = w!("MotionWM_SwitcherHide_V1");
const SWITCHER_PRESENT: usize = 1 << 0;
const SWITCHER_HAD_TOOLWINDOW: usize = 1 << 1;
const SWITCHER_HAD_APPWINDOW: usize = 1 << 2;
/// Maximum time the controller waits on an off-thread `SetWindowLongW(GWL_EXSTYLE)` call
/// before deferring via `PlatformError::NoAnswer`.
const STYLE_WRITE_TIMEOUT: Duration = Duration::from_millis(20);

const fn pack_switcher_marker(pid: u32, ex_style: u32) -> usize {
    let mut bits = SWITCHER_PRESENT | ((pid as usize) << 8);
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        bits |= SWITCHER_HAD_TOOLWINDOW;
    }
    if (ex_style & WS_EX_APPWINDOW.0) != 0 {
        bits |= SWITCHER_HAD_APPWINDOW;
    }
    bits
}

const fn is_switcher_marker_for(raw: usize, pid: u32) -> bool {
    (raw & SWITCHER_PRESENT) != 0 && ((raw >> 8) as u32) == pid
}

pub(super) fn owns_cloak(fp: HandleFingerprint) -> bool {
    unsafe { GetPropW(HWND(fp.hwnd as *mut _), MARKER).0 as usize == fp.pid as usize }
}

pub(super) fn clear_marker(hwnd: HWND) {
    let _ = unsafe { RemovePropW(hwnd, MARKER) };
}

pub(super) fn owns_switcher_hide(fp: HandleFingerprint) -> bool {
    let raw = unsafe { GetPropW(HWND(fp.hwnd as *mut _), SWITCHER_MARKER).0 as usize };
    is_switcher_marker_for(raw, fp.pid)
}

/// True only when MotionWM owns the switcher-hide marker AND the style bits are applied.
pub(super) fn is_switcher_hidden(fp: HandleFingerprint) -> bool {
    if !owns_switcher_hide(fp) {
        return false;
    }
    let ex_style = unsafe { GetWindowLongW(HWND(fp.hwnd as *mut _), GWL_EXSTYLE) } as u32;
    (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_APPWINDOW.0)) == WS_EX_TOOLWINDOW.0
}

fn write_ex_style(hwnd: HWND, target: u32) -> Result<(), PlatformError> {
    unsafe { SetLastError(WIN32_ERROR(0)) };
    let prev = unsafe { SetWindowLongW(hwnd, GWL_EXSTYLE, target as i32) };
    if prev == 0 && unsafe { GetLastError() } != WIN32_ERROR(0) {
        return Err(PlatformError::AccessDenied(hwnd.0 as isize));
    }
    Ok(())
}

/// Restores the original `WS_EX_TOOLWINDOW`/`WS_EX_APPWINDOW` bits when inspecting a
/// window that MotionWM hid from the taskbar and Alt+Tab.
pub(super) fn effective_ex_style(fp: HandleFingerprint, ex_style: u32) -> u32 {
    let raw = unsafe { GetPropW(HWND(fp.hwnd as *mut _), SWITCHER_MARKER).0 as usize };
    if !is_switcher_marker_for(raw, fp.pid) {
        return ex_style;
    }
    let mut restored = ex_style;
    if (raw & SWITCHER_HAD_TOOLWINDOW) != 0 {
        restored |= WS_EX_TOOLWINDOW.0;
    } else {
        restored &= !WS_EX_TOOLWINDOW.0;
    }
    if (raw & SWITCHER_HAD_APPWINDOW) != 0 {
        restored |= WS_EX_APPWINDOW.0;
    } else {
        restored &= !WS_EX_APPWINDOW.0;
    }
    restored
}

pub(super) fn cloak_state(hwnd: HWND) -> Result<u32, PlatformError> {
    let mut flags = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut flags as *mut u32).cast(), 4) }
        .map_err(|e| PlatformError::ApiFailed {
            api: "DwmGetWindowAttribute(DWMWA_CLOAKED)",
            code: e.code().0,
        })?;
    Ok(flags)
}

impl Win32Backend {
    fn connect_shell(&mut self) -> windows::core::Result<&Shell> {
        // The first call to an Explorer that has quit would fail.
        self.shell
            .take_if(|shell| shell.desktop != Self::shell_window());
        if self.shell.is_none() {
            self.shell = Some(Shell::connect()?);
        }
        Ok(self.shell.as_ref().expect("shell just initialized"))
    }

    fn has_in_flight_switcher_write(&mut self, fp: HandleFingerprint) -> bool {
        self.switcher_writes
            .retain(|_, done| !done.load(Ordering::Acquire));
        self.switcher_writes.contains_key(&fp)
    }

    fn set_ex_style_bounded(
        &mut self,
        fp: HandleFingerprint,
        target: u32,
    ) -> Result<(), PlatformError> {
        let hwnd = HWND(fp.hwnd as *mut _);
        if fp.pid == std::process::id() {
            return write_ex_style(hwnd, target);
        }
        if self.has_in_flight_switcher_write(fp) || unsafe { IsHungAppWindow(hwnd) }.as_bool() {
            return Err(PlatformError::NoAnswer(fp.hwnd));
        }
        let done = Arc::new(AtomicBool::new(false));
        let worker_done = Arc::clone(&done);
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = if Win32Backend::current_pid(fp.hwnd) != Some(fp.pid) {
                Err(PlatformError::HandleInvalidOrReused(fp))
            } else {
                write_ex_style(HWND(fp.hwnd as *mut _), target)
            };
            worker_done.store(true, Ordering::Release);
            let _ = tx.send(result);
        });
        match rx.recv_timeout(STYLE_WRITE_TIMEOUT) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                self.switcher_writes.insert(fp, done);
                Err(PlatformError::NoAnswer(fp.hwnd))
            }
            Err(RecvTimeoutError::Disconnected) => Err(PlatformError::AccessDenied(fp.hwnd)),
        }
    }

    /// Removes or restores `fp` in the Windows taskbar and Alt+Tab without clearing
    /// `WS_VISIBLE`, so DWM live thumbnails in Overview and transitions stay intact.
    pub(super) fn set_switcher_hidden(
        &mut self,
        fp: HandleFingerprint,
        hide: bool,
    ) -> Result<(), PlatformError> {
        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let hwnd = HWND(fp.hwnd as *mut _);
        let raw = unsafe { GetPropW(hwnd, SWITCHER_MARKER).0 as usize };
        let has_marker = is_switcher_marker_for(raw, fp.pid);

        if self.has_in_flight_switcher_write(fp) {
            return Err(PlatformError::NoAnswer(fp.hwnd));
        }

        if hide {
            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            if !has_marker {
                let packed = pack_switcher_marker(fp.pid, ex_style);
                unsafe { SetPropW(hwnd, SWITCHER_MARKER, Some(HANDLE(packed as *mut _))) }
                    .map_err(|e| PlatformError::ApiFailed {
                        api: "SetPropW(SWITCHER_MARKER)",
                        code: e.code().0,
                    })?;
            }
            let target = (ex_style | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0;
            if target != ex_style
                && let Err(err) = self.set_ex_style_bounded(fp, target)
            {
                // Keep the marker on NoAnswer so a late completion can still be restored.
                if !has_marker && !matches!(err, PlatformError::NoAnswer(_)) {
                    let _ = unsafe { RemovePropW(hwnd, SWITCHER_MARKER) };
                }
                return Err(err);
            }
            if let Ok(shell) = self.connect_shell() {
                shell.delete_tab(hwnd);
            }
            return Ok(());
        }

        if !has_marker {
            return Ok(());
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        let restored = effective_ex_style(fp, ex_style);
        if restored != ex_style {
            self.set_ex_style_bounded(fp, restored)?;
        }
        let _ = unsafe { RemovePropW(hwnd, SWITCHER_MARKER) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool()
            && (raw & SWITCHER_HAD_TOOLWINDOW) == 0
            && let Ok(shell) = self.connect_shell()
        {
            shell.add_tab(hwnd);
        }
        Ok(())
    }

    pub(super) fn set_shell_cloak(
        &mut self,
        fp: HandleFingerprint,
        hide: bool,
        wait_for_view: bool,
    ) -> Result<(), PlatformError> {
        let hwnd = HWND(fp.hwnd as *mut _);
        let error = |e: windows::core::Error| PlatformError::ApiFailed {
            api: "Explorer SetCloak",
            code: e.code().0,
        };
        let mut view = self.connect_shell().map_err(error)?.view(hwnd);
        if view.is_err() && wait_for_view && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            // Explorer re-registers the IApplicationView ~1-2ms after WS_EX_TOOLWINDOW clears.
            let begun = std::time::Instant::now();
            while view.is_err() && begun.elapsed() < std::time::Duration::from_millis(60) {
                std::thread::sleep(std::time::Duration::from_millis(1));
                if !self.is_window_valid(fp) {
                    return Err(PlatformError::HandleInvalidOrReused(fp));
                }
                view = self.connect_shell().map_err(error)?.view(hwnd);
            }
        }
        let view = view.map_err(|e| {
            self.shell = None;
            error(e)
        })?;
        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        // This tag survives a manager crash and distinguishes our cloak from Windows' own.
        if hide {
            unsafe { SetPropW(hwnd, MARKER, Some(HANDLE(fp.pid as usize as *mut _))) }
                .map_err(error)?;
        }
        let status =
            unsafe { (view.vtable().set_cloak)(view.as_raw(), 1, if hide { 2 } else { 0 }) };
        if hide && status.is_err() {
            clear_marker(hwnd);
        }
        status.ok().map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use super::*;
    use crate::win32::{RaisedWindow, Win32Backend};
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, EnumWindows, HWND_NOTOPMOST, HWND_TOPMOST,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow,
        WINDOW_EX_STYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    /// The tests compare neighbors, so their windows must not mix.
    static ONE_PILE: Mutex<()> = Mutex::new(());

    /// Small windows far away from every display, from top to bottom.
    struct Pile(Vec<HWND>, #[allow(dead_code)] MutexGuard<'static, ()>);

    impl Pile {
        fn new(count: usize) -> Self {
            let only = ONE_PILE.lock().unwrap_or_else(|e| e.into_inner());
            let mut pile: Vec<_> = (0..count).map(|_| Self::window(None)).collect();
            pile.reverse();
            Self(pile, only)
        }

        fn window(owner: Option<HWND>) -> HWND {
            let style: WINDOW_EX_STYLE = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let (class, title) = (w!("STATIC"), w!("window order"));
            unsafe {
                let hwnd = CreateWindowExW(
                    style, class, title, WS_POPUP, 31_000, 31_000, 20, 20, owner, None, None, None,
                )
                .unwrap();
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                hwnd
            }
        }

        /// Hides window `index` like Explorer does for the manager.
        fn hide(&self, index: usize) -> HandleFingerprint {
            let (hwnd, on) = (self.0[index], 1i32);
            let pid = std::process::id();
            unsafe {
                SetPropW(hwnd, MARKER, Some(HANDLE(pid as usize as *mut _))).unwrap();
                DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const on).cast(), 4).unwrap();
            }
            HandleFingerprint {
                hwnd: hwnd.0 as isize,
                pid,
            }
        }

        /// The current order of the pile, by index.
        fn order(&self) -> Vec<usize> {
            unsafe extern "system" fn each(hwnd: HWND, all: LPARAM) -> windows::core::BOOL {
                unsafe { (*(all.0 as *mut Vec<HWND>)).push(hwnd) };
                true.into()
            }
            let mut all: Vec<HWND> = Vec::new();
            let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
            all.iter()
                .filter_map(|h| self.0.iter().position(|own| own == h))
                .collect()
        }

        fn band(&self, index: usize, after: HWND) {
            let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
            unsafe { SetWindowPos(self.0[index], Some(after), 0, 0, 0, 0, flags) }.unwrap();
        }
    }

    impl Drop for Pile {
        fn drop(&mut self) {
            for &hwnd in &self.0 {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }
    }

    fn ids(raised: &[RaisedWindow]) -> Vec<isize> {
        raised.iter().map(|r| r.fp.hwnd).collect()
    }

    #[test]
    fn hidden_windows_visit_the_top_and_return_below_their_neighbors() {
        // The app on screen, a floating window, and tiles it lies on.
        let pile = Pile::new(5);
        assert_eq!(pile.order(), [0, 1, 2, 3, 4]);
        let hidden = [pile.hide(4), pile.hide(2)];
        let mut backend = Win32Backend::new();

        let raised = backend.raise_hidden(&hidden);
        assert_eq!(pile.order(), [2, 4, 0, 1, 3], "in their old order");
        assert_eq!(ids(&raised), [hidden[1].hwnd, hidden[0].hwnd]);
        assert_eq!(raised[0].above[0], pile.0[1].0 as isize);

        backend.lower_hidden(&raised);
        assert_eq!(pile.order(), [0, 1, 2, 3, 4]);

        // A neighbor closed meanwhile.
        let raised = backend.raise_hidden(&hidden);
        unsafe { DestroyWindow(pile.0[3]) }.unwrap();
        backend.lower_hidden(&raised);
        assert_eq!(pile.order(), [0, 1, 2, 4]);
    }

    #[test]
    fn a_hidden_window_finds_its_place_even_if_a_whole_app_has_closed_above_it() {
        let pile = Pile::new(12);
        let hidden = [pile.hide(10)];
        let mut backend = Win32Backend::new();
        let raised = backend.raise_hidden(&hidden);
        for &hwnd in &pile.0[2..10] {
            unsafe { DestroyWindow(hwnd) }.unwrap();
        }
        backend.lower_hidden(&raised);
        assert_eq!(pile.order(), [0, 1, 10, 11]);
    }

    #[test]
    fn only_plain_hidden_windows_are_raised() {
        let mut pile = Pile::new(4);
        let visible = HandleFingerprint {
            hwnd: pile.0[1].0 as isize,
            pid: std::process::id(),
        };
        let (topmost, asks) = (pile.hide(2), pile.hide(3));
        pile.band(2, HWND_TOPMOST);
        let mut backend = Win32Backend::new();
        assert!(backend.raise_hidden(&[visible, topmost]).is_empty());

        // An open dialog comes along to the top, but it is hidden with its owner.
        let dialog = Pile::window(Some(pile.0[3]));
        pile.0.push(dialog);
        let hidden = cloak_state(dialog).unwrap() != 0;
        assert_eq!(backend.raise_hidden(&[asks]).len(), usize::from(hidden));

        // An app that makes itself topmost while it paints stays that way.
        pile.band(2, HWND_NOTOPMOST);
        let raised = backend.raise_hidden(&[topmost]);
        assert_eq!(ids(&raised), [topmost.hwnd]);
        pile.band(2, HWND_TOPMOST);
        backend.lower_hidden(&raised);
        assert!(Win32Backend::is_topmost(topmost.hwnd));
    }

    #[test]
    fn reveal_keeps_switcher_marker_and_returns_no_answer_while_hide_write_is_in_flight() {
        let pile = Pile::new(1);
        let hwnd = pile.0[0];
        let pid = std::process::id();
        let fp = HandleFingerprint {
            hwnd: hwnd.0 as isize,
            pid,
        };
        let orig_ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & !WS_EX_TOOLWINDOW.0
            | WS_EX_APPWINDOW.0;
        write_ex_style(hwnd, orig_ex).unwrap();

        // Simulate a hide write that tagged SWITCHER_MARKER and timed out before mutating GWL_EXSTYLE.
        let packed = pack_switcher_marker(pid, orig_ex);
        unsafe { SetPropW(hwnd, SWITCHER_MARKER, Some(HANDLE(packed as *mut _))) }.unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let mut backend = Win32Backend::new();
        backend.switcher_writes.insert(fp, Arc::clone(&done));

        // Reveal while the hide write is still in flight must NOT remove the marker or report Ok.
        assert_eq!(
            backend.set_switcher_hidden(fp, false),
            Err(PlatformError::NoAnswer(fp.hwnd))
        );
        assert!(owns_switcher_hide(fp));

        // The late hide worker now applies WS_EX_TOOLWINDOW and completes.
        let hidden_ex = (orig_ex | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0;
        write_ex_style(hwnd, hidden_ex).unwrap();
        done.store(true, Ordering::Release);

        // Retry reveal now restores the original ex_style and clears the marker.
        backend.set_switcher_hidden(fp, false).unwrap();
        assert!(!owns_switcher_hide(fp));
        assert_eq!(unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32, orig_ex);
    }
}

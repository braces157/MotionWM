use std::ffi::c_void;

use windows::Win32::Foundation::{E_POINTER, HANDLE, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IServiceProvider,
};
use windows::Win32::UI::WindowsAndMessaging::{GetPropW, RemovePropW, SetPropW};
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
    // Release the apartment-bound interface before balancing CoInitializeEx.
    _apartment: Apartment,
}

impl Shell {
    fn connect() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let apartment = Apartment;
            let provider: IServiceProvider = CoCreateInstance(&SHELL, None, CLSCTX_ALL)?;
            let views = provider.QueryService(&Views::IID)?;
            Ok(Self {
                desktop: Win32Backend::shell_window(),
                views,
                _apartment: apartment,
            })
        }
    }

    fn view(&self, hwnd: HWND) -> windows::core::Result<View> {
        let mut view = None;
        unsafe { (self.views.vtable().for_hwnd)(self.views.as_raw(), hwnd, &mut view).ok()? };
        view.ok_or_else(|| E_POINTER.into())
    }
}

const MARKER: PCWSTR = w!("MotionWM_ShellCloak_V1");

pub(super) fn owns_cloak(fp: HandleFingerprint) -> bool {
    unsafe { GetPropW(HWND(fp.hwnd as *mut _), MARKER).0 as usize == fp.pid as usize }
}

pub(super) fn clear_marker(hwnd: HWND) {
    let _ = unsafe { RemovePropW(hwnd, MARKER) };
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
    pub(super) fn set_shell_cloak(
        &mut self,
        fp: HandleFingerprint,
        hide: bool,
    ) -> Result<(), PlatformError> {
        let hwnd = HWND(fp.hwnd as *mut _);
        let error = |e: windows::core::Error| PlatformError::ApiFailed {
            api: "Explorer SetCloak",
            code: e.code().0,
        };
        // The first call to an Explorer that has quit would fail.
        self.shell
            .take_if(|shell| shell.desktop != Self::shell_window());
        let shell = match &self.shell {
            Some(shell) => shell,
            None => self.shell.insert(Shell::connect().map_err(error)?),
        };
        let view = shell.view(hwnd).map_err(|e| {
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
    fn windows_sort_from_the_lowest_to_the_highest() {
        let pile = Pile::new(3);
        let hwnd = |i: usize| pile.0[i].0 as isize;
        let mut windows = [hwnd(1), hwnd(2), 0, hwnd(0)];
        Win32Backend::sort_by_depth(&mut windows, |&h| h);
        assert_eq!(windows, [0, hwnd(2), hwnd(1), hwnd(0)]);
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
}

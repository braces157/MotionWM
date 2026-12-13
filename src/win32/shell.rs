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

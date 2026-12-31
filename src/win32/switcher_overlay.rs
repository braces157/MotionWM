//! Click-aware popup overlay window for the Live App Switcher.
//!
//! Provides both:
//! - [`SwitcherWindow`]: a `WS_EX_NOREDIRECTIONBITMAP` DComp host window used by `HybridCompositor`
//!   to composite live DWM thumbnails and crisp card chrome.
//! - [`SwitcherLayeredOverlay`]: an `UpdateLayeredWindow` fallback used when `RendererMode::Native`
//!   is active (or if DComp surface setup fails).

#![cfg(windows)]

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, Once};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, ClientToScreen,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LoadCursorW,
    MA_NOACTIVATE, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
    WM_RBUTTONDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCSTR, PCWSTR, Result, s, w};

use crate::layout::Rect;
use crate::win32::border_overlay::{register_overlay, unregister_overlay};

/// A mouse click delivered on the App Switcher overlay window (screen coordinates).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct SwitcherClick {
    pub at: (i32, i32),
    pub cancel: bool,
}

static CLICKS: Mutex<Vec<SwitcherClick>> = Mutex::new(Vec::new());

/// Drains pending mouse clicks recorded on the switcher window.
pub fn take_switcher_clicks() -> Vec<SwitcherClick> {
    CLICKS
        .lock()
        .map(|mut all| std::mem::take(&mut *all))
        .unwrap_or_default()
}

unsafe extern "system" fn switcher_wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            let [x, y] = [l.0, l.0 >> 16].map(|px| i32::from(px as i16));
            let mut at = POINT { x, y };
            let _ = unsafe { ClientToScreen(hwnd, &mut at) };
            if let Ok(mut all) = CLICKS.lock() {
                all.push(SwitcherClick {
                    at: (at.x, at.y),
                    cancel: msg == WM_RBUTTONDOWN,
                });
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn ensure_class() -> Result<(HINSTANCE, PCWSTR)> {
    static REGISTER: Once = Once::new();
    let class = w!("MotionWM_Switcher");
    let module: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
    REGISTER.call_once(|| unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(switcher_wnd_proc),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        });
    });
    Ok((module, class))
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

/// Applies live hardware GPU Acrylic blur behind a non-activating (`WS_EX_NOACTIVATE`) popup.
///
/// Unlike `DWMWA_SYSTEMBACKDROP_TYPE` (`DWMSBT_TRANSIENTWINDOW`), which Windows 11 falls back
/// to flat opaque gray whenever a window is inactive, `ACCENT_ENABLE_ACRYLICBLURBEHIND` keeps
/// crisp real-time frosted glass blur active at our exact obsidian/porcelain tint and opacity.
fn apply_acrylic_blur_behind(hwnd: HWND, dark_theme: bool) -> bool {
    type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
    let Ok(user32) = (unsafe { GetModuleHandleW(w!("user32.dll")) }) else {
        return false;
    };
    let Some(proc) =
        (unsafe { GetProcAddress(user32, PCSTR(s!("SetWindowCompositionAttribute").as_ptr())) })
    else {
        return false;
    };
    let set_wca: SetWcaFn = unsafe { std::mem::transmute(proc) };
    // 0xAABBGGRR: deep smoky dark glass (~62% tint) / clean frosted porcelain (~75% tint).
    let gradient_color: u32 = if dark_theme { 0x9E18_110E } else { 0xBEFA_F5F3 };
    let mut policy = AccentPolicy {
        accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
        accent_flags: 0,
        gradient_color,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: (&raw mut policy).cast(),
        cb_data: size_of::<AccentPolicy>(),
    };
    unsafe { set_wca(hwnd, &raw mut data) != 0 }
}

/// DirectComposition-hosted click-aware popup window for the live App Switcher.
pub struct SwitcherWindow {
    hwnd: HWND,
    has_acrylic: bool,
    dark_theme: bool,
}

impl SwitcherWindow {
    pub fn new(place: Rect, dark_theme: bool) -> Result<Self> {
        let (module, class) = ensure_class()?;
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                class,
                w!("MotionWM switcher"),
                WS_POPUP,
                place.x,
                place.y,
                place.width.max(1),
                place.height.max(1),
                None,
                None,
                Some(module),
                None,
            )?
        };
        let still = 1u32;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&raw const still).cast(),
                4,
            )
        };
        let round = DWMWCP_ROUND;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const round).cast(),
                size_of::<u32>() as u32,
            )
        };
        register_overlay(hwnd.0 as isize);
        let mut this = Self {
            hwnd,
            has_acrylic: false,
            dark_theme: !dark_theme,
        };
        this.apply_theme(dark_theme);
        Ok(this)
    }

    pub fn apply_theme(&mut self, dark_theme: bool) {
        if self.dark_theme == dark_theme {
            return;
        }
        self.dark_theme = dark_theme;
        let dark_val: u32 = u32::from(dark_theme);
        let _ = unsafe {
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_val).cast(),
                4,
            )
        };
        // Subtle frosted glass outer hairline border (COLORREF 0x00BBGGRR).
        let border_color: u32 = if dark_theme { 0x003E_342D } else { 0x00DF_D5CE };
        let _ = unsafe {
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border_color).cast(),
                4,
            )
        };
        self.has_acrylic = apply_acrylic_blur_behind(self.hwnd, dark_theme);
    }

    pub fn has_acrylic(&self) -> bool {
        self.has_acrylic
    }

    pub fn raw_handle(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn reposition_and_show(&self, place: Rect) {
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                place.x,
                place.y,
                place.width.max(1),
                place.height.max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
    }

    pub fn hide(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }
}

impl Drop for SwitcherWindow {
    fn drop(&mut self) {
        unregister_overlay(self.hwnd.0 as isize);
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Layered `UpdateLayeredWindow` fallback App Switcher overlay for `RendererMode::Native`.
#[derive(Default)]
pub struct SwitcherLayeredOverlay {
    hwnd: Option<HWND>,
}

impl SwitcherLayeredOverlay {
    fn ensure_window(&mut self, place: Rect) -> Option<HWND> {
        if let Some(hwnd) = self.hwnd {
            return Some(hwnd);
        }
        let (module, class) = ensure_class().ok()?;
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                class,
                w!("MotionWM switcher"),
                WS_POPUP,
                place.x,
                place.y,
                place.width.max(1),
                place.height.max(1),
                None,
                None,
                Some(module),
                None,
            )
        }
        .ok()?;
        register_overlay(hwnd.0 as isize);
        self.hwnd = Some(hwnd);
        Some(hwnd)
    }

    pub fn present(&mut self, place: Rect, pixels: &[u8]) -> bool {
        if place.is_empty() || pixels.len() < (place.width as usize) * (place.height as usize) * 4 {
            return false;
        }
        let Some(hwnd) = self.ensure_window(place) else {
            return false;
        };
        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return false;
        }
        let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        if mem_dc.is_invalid() {
            let _ = unsafe { ReleaseDC(None, screen_dc) };
            return false;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: place.width,
                biHeight: -place.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(dib) =
            (unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) })
        else {
            let _ = unsafe { DeleteDC(mem_dc) };
            let _ = unsafe { ReleaseDC(None, screen_dc) };
            return false;
        };
        if bits.is_null() {
            let _ = unsafe { DeleteObject(dib.into()) };
            let _ = unsafe { DeleteDC(mem_dc) };
            let _ = unsafe { ReleaseDC(None, screen_dc) };
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(
                pixels.as_ptr(),
                bits.cast::<u8>(),
                (place.width as usize) * (place.height as usize) * 4,
            );
        }
        let old = unsafe { SelectObject(mem_dc, dib.into()) };
        let dst = POINT {
            x: place.x,
            y: place.y,
        };
        let size = SIZE {
            cx: place.width,
            cy: place.height,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = unsafe {
            UpdateLayeredWindow(
                hwnd,
                Some(screen_dc),
                Some(&dst),
                Some(&size),
                Some(mem_dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .is_ok();
        unsafe {
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
        }
        if ok {
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                )
            };
        }
        ok
    }

    pub fn hide(&self) {
        if let Some(hwnd) = self.hwnd {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }
}

impl Drop for SwitcherLayeredOverlay {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            unregister_overlay(hwnd.0 as isize);
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }
}

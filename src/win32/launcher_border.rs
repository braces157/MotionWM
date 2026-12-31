//! Keep the focused outline visible while an app repaints its non-client frame.

use std::sync::OnceLock;

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DC_BRUSH, DeleteObject, EndPaint,
    FillRect, GetStockObject, HBRUSH, InvalidateRect, NULLREGION, PAINTSTRUCT, RGN_DIFF,
    SetDCBrushColor, SetWindowRgn, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_TOPMOST,
    IsWindow, LWA_ALPHA, RegisterClassW, SM_CXBORDER, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowLongPtrW,
    SetWindowPos, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::config::WindowCornerStyle;
use crate::layout::Rect;
use crate::render::compositor::scheduler::window_corner_radius_px;

const CLASS: PCWSTR = w!("MotionWM.LauncherBorder");
static REGISTERED: OnceLock<bool> = OnceLock::new();

pub(crate) struct LauncherBorder(HWND);

unsafe extern "system" fn paint(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let color = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32;
        SetDCBrushColor(dc, COLORREF(color));
        FillRect(dc, &ps.rcPaint, HBRUSH(GetStockObject(DC_BRUSH).0));
        let _ = EndPaint(hwnd, &ps);
    }
    LRESULT(0)
}

fn is_pre_win11() -> bool {
    static PRE_WIN11: OnceLock<bool> = OnceLock::new();
    *PRE_WIN11.get_or_init(|| {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        unsafe { RtlGetVersion(&mut version) }.is_ok() && version.dwBuildNumber < 22000
    })
}

impl LauncherBorder {
    pub(crate) fn show(
        owner: isize,
        bounds: Rect,
        color: u32,
        corners: WindowCornerStyle,
    ) -> Option<Self> {
        let target = HWND(owner as *mut _);
        let dpi = unsafe { GetDpiForWindow(target) };
        let mut thickness = 0i32;
        if unsafe {
            DwmGetWindowAttribute(
                target,
                DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
                (&mut thickness as *mut i32).cast(),
                size_of::<i32>() as u32,
            )
        }
        .is_err()
        {
            if !is_pre_win11() || !unsafe { IsWindow(Some(target)) }.as_bool() {
                return None;
            }
            thickness = unsafe { GetSystemMetricsForDpi(SM_CXBORDER, dpi.max(96)) };
        }
        let t = thickness.clamp(1, 3);
        if bounds.width <= t * 2 || bounds.height <= t * 2 {
            return None;
        }
        let radius = match corners {
            WindowCornerStyle::Square => 0,
            WindowCornerStyle::RoundSmall => (4.0 * dpi.max(96) as f32 / 96.0).round() as i32,
            WindowCornerStyle::Round => window_corner_radius_px(dpi, true).round() as i32,
        };
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
        if !*REGISTERED.get_or_init(|| unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(paint),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            }) != 0
        }) {
            return None;
        }
        unsafe {
            let border = Self(
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    CLASS,
                    PCWSTR::null(),
                    WS_POPUP,
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .ok()?,
            );
            let hwnd = border.0;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, color as isize);
            let disabled = 1u32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&disabled as *const u32).cast(),
                size_of::<u32>() as u32,
            );
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).ok()?;
            let shape = |inset: i32| {
                let right = bounds.width - inset;
                let bottom = bounds.height - inset;
                let diameter = 2 * (radius - inset);
                if diameter > 0 {
                    // GDI's rounded rectangle omits its rightmost and bottommost pixels.
                    CreateRoundRectRgn(inset, inset, right + 1, bottom + 1, diameter, diameter)
                } else {
                    CreateRectRgn(inset, inset, right, bottom)
                }
            };
            let outer = shape(0);
            if outer.is_invalid() {
                return None;
            }
            let inner = shape(t);
            let hollow = !inner.is_invalid()
                && CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF).0 > NULLREGION.0;
            if !inner.is_invalid() {
                let _ = DeleteObject(inner.into());
            }
            // SetWindowRgn takes ownership of the outer region only on success.
            if !hollow || SetWindowRgn(hwnd, Some(outer), false) == 0 {
                let _ = DeleteObject(outer.into());
                return None;
            }
            if !border.position(HWND_TOPMOST) {
                return None;
            }
            let _ = UpdateWindow(hwnd);
            Some(border)
        }
    }

    pub(crate) fn set_color(&self, color: u32) {
        unsafe {
            SetWindowLongPtrW(self.0, GWLP_USERDATA, color as isize);
            let _ = InvalidateRect(Some(self.0), None, false);
            let _ = UpdateWindow(self.0);
        }
    }

    /// Wincast is topmost and can overlap a split tile. Insert the ring
    /// directly below it so activation cannot raise the tile over its border.
    pub(crate) fn below_launcher(&self, launcher: isize) -> bool {
        self.position(HWND(launcher as *mut _))
    }

    pub(crate) fn cover_return(&self) -> bool {
        self.position(HWND_TOPMOST)
    }

    fn position(&self, after: HWND) -> bool {
        unsafe {
            SetWindowPos(
                self.0,
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW,
            )
            .is_ok()
        }
    }
}

impl Drop for LauncherBorder {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

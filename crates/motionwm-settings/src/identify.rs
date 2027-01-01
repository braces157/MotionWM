//! Temporary topmost click-through identification overlays shown on every physical monitor.

use std::sync::Once;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::thread;

use motionwm::displays::DisplayInfo;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, EndPaint, FW_SEMIBOLD, FillRect, PAINTSTRUCT, PS_SOLID, Rectangle,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
    LWA_ALPHA, MSG, PostThreadMessageW, RegisterClassW, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, SetTimer, ShowWindow, TranslateMessage, WM_PAINT, WM_QUIT,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

static ACTIVE_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_THREAD: AtomicU32 = AtomicU32::new(0);
static REGISTER_CLASS: Once = Once::new();

/// Shows a large centered monitor number on each physical display for `duration_ms`.
/// Cancels any previous Identify batch synchronously before spawning the new one.
pub fn show_identify_overlays(displays: &[DisplayInfo], duration_ms: u32) {
    let my_gen = ACTIVE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let prev = ACTIVE_THREAD.swap(0, Ordering::AcqRel);
    if prev != 0 {
        unsafe {
            let _ = PostThreadMessageW(prev, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    let targets: Vec<(i32, i32, i32, i32, u32, usize)> = displays
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            let scale = (d.dpi_x as f32 / 96.0).max(1.0);
            let w = (220.0 * scale).round() as i32;
            let h = (170.0 * scale).round() as i32;
            let x = d.monitor_rect.left() + (d.monitor_rect.width - w) / 2;
            let y = d.monitor_rect.top() + (d.monitor_rect.height - h) / 2;
            (x, y, w, h, d.dpi_x, idx + 1)
        })
        .collect();
    if targets.is_empty() {
        return;
    }

    thread::spawn(move || {
        // Bail out immediately if a newer Identify click arrived before this thread ran.
        if ACTIVE_GEN.load(Ordering::Acquire) != my_gen {
            return;
        }
        let class_name = w!("MotionWM_IdentifyOverlay");
        REGISTER_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(identify_wnd_proc),
                lpszClassName: class_name,
                ..Default::default()
            };
            unsafe {
                let _ = RegisterClassW(&wc);
            }
        });

        let tid = unsafe { GetCurrentThreadId() };
        // Publish our thread id only while still the active generation.
        if ACTIVE_THREAD
            .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
            || ACTIVE_GEN.load(Ordering::Acquire) != my_gen
        {
            let _ = ACTIVE_THREAD.compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Acquire);
            return;
        }

        let mut windows_list = Vec::with_capacity(targets.len());
        for (x, y, w, h, dpi, number) in targets {
            if ACTIVE_GEN.load(Ordering::Acquire) != my_gen {
                break;
            }
            let label: Vec<u16> = number.to_string().encode_utf16().chain(Some(0)).collect();
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE
                        | WS_EX_TRANSPARENT
                        | WS_EX_LAYERED,
                    class_name,
                    windows::core::PCWSTR(label.as_ptr()),
                    WS_POPUP,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    None,
                    Some(dpi as usize as *const _),
                )
            };
            if let Ok(h) = hwnd {
                unsafe {
                    let _ = SetLayeredWindowAttributes(h, COLORREF(0), 238, LWA_ALPHA);
                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                }
                windows_list.push(h);
            }
        }

        if ACTIVE_GEN.load(Ordering::Acquire) == my_gen {
            let timer = unsafe { SetTimer(None, 0, duration_ms, None) };
            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0).0 } > 0 {
                if msg.message == WM_TIMER {
                    break;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if timer != 0 {
                unsafe {
                    let _ = KillTimer(None, timer);
                }
            }
        }
        for hwnd in windows_list {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        let _ = ACTIVE_THREAD.compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Acquire);
    });
}

unsafe extern "system" fn identify_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        let mut rect = RECT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
            let bg = CreateSolidBrush(COLORREF(0x0010_0e0c));
            FillRect(hdc, &rect, bg);
            let _ = DeleteObject(bg.into());

            let pen = CreatePen(PS_SOLID, 3, COLORREF(0x00ff_c24c));
            let old_pen = SelectObject(hdc, pen.into());
            let old_brush = SelectObject(
                hdc,
                windows::Win32::Graphics::Gdi::GetStockObject(
                    windows::Win32::Graphics::Gdi::NULL_BRUSH,
                ),
            );
            let _ = Rectangle(
                hdc,
                rect.left + 1,
                rect.top + 1,
                rect.right - 1,
                rect.bottom - 1,
            );
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(pen.into());

            let mut buf = [0u16; 16];
            let len = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut buf);
            let height = ((rect.bottom - rect.top) as f32 * 0.56).round() as i32;
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
                windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
                windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
                windows::Win32::Graphics::Gdi::FONT_QUALITY(0),
                0,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(hdc, font.into());
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(0x00ff_ffff));
            if len > 0 {
                let _ = DrawTextW(
                    hdc,
                    &mut buf[..len as usize],
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }
            SelectObject(hdc, old_font);
            let _ = DeleteObject(font.into());
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

//! Per-monitor click-through topmost layered overlay for EasyMotion jump-label badges.
//!
//! Floats cleanly above both live desktop windows and the `Win+O` Overview window while letting
//! mouse clicks and drags pass through (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`).

#![cfg(windows)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::OnceLock;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, ULW_ALPHA,
    UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::input::labels::JumpBadge;
use crate::layout::Rect;
use crate::win32::border_overlay::{register_overlay, unregister_overlay};
use crate::win32::overlay_paint::{Rgb, blit_premul, paint_jump_badge};

const CLASS: PCWSTR = w!("MotionWM.JumpLabels");
static REGISTERED: OnceLock<bool> = OnceLock::new();

struct JumpSurface {
    hwnd: HWND,
    rect: Rect,
}

impl JumpSurface {
    fn create(rect: Rect) -> Option<Self> {
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
        let registered = *REGISTERED.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            };
            unsafe { RegisterClassW(&wc) != 0 }
        });
        if !registered {
            return None;
        }
        let ex =
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                CLASS,
                PCWSTR::null(),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.width.max(1),
                rect.height.max(1),
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;
        register_overlay(hwnd.0 as isize);
        Some(Self { hwnd, rect })
    }

    fn hide(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    fn present(&mut self, rect: Rect, pixels: &[u8]) -> bool {
        if rect.is_empty() || pixels.len() < (rect.width as usize) * (rect.height as usize) * 4 {
            return false;
        }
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
                biWidth: rect.width,
                biHeight: -rect.height,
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
                (rect.width as usize) * (rect.height as usize) * 4,
            );
        }
        let old = unsafe { SelectObject(mem_dc, dib.into()) };
        let dst = POINT {
            x: rect.x,
            y: rect.y,
        };
        let size = SIZE {
            cx: rect.width,
            cy: rect.height,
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
                self.hwnd,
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
            self.rect = rect;
            let _ = unsafe {
                SetWindowPos(
                    self.hwnd,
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
}

impl Drop for JumpSurface {
    fn drop(&mut self) {
        unregister_overlay(self.hwnd.0 as isize);
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// Manages one reusable jump-label overlay surface per monitor index.
#[derive(Default)]
pub struct JumpOverlays {
    surfaces: HashMap<usize, JumpSurface>,
}

/// Finds a bounded non-overlapping position inside `bounds` for a jump badge pill anchored near
/// `anchor`, scanning right across the current row and wrapping down (then above if needed) based
/// on the available monitor dimensions and already-placed pills.
fn place_non_overlapping_pill(
    anchor: (i32, i32),
    pill_size: (i32, i32),
    bounds: (i32, i32),
    gap: i32,
    nudge_step: i32,
    placed: &[Rect],
) -> Rect {
    let max_x = (bounds.0 - pill_size.0).max(0);
    let max_y = (bounds.1 - pill_size.1).max(0);
    let start_x = anchor.0.clamp(0, max_x);
    let start_y = anchor.1.clamp(0, max_y);
    let step_x = (pill_size.0 + nudge_step).max(1);
    let step_y = (pill_size.1 + nudge_step).max(1);

    let overlaps = |cand: Rect| {
        placed.iter().any(|p| {
            cand.left() < p.right() + gap
                && cand.right() + gap > p.left()
                && cand.top() < p.bottom() + gap
                && cand.bottom() + gap > p.top()
        })
    };

    let initial = Rect::new(start_x, start_y, pill_size.0, pill_size.1);
    if !overlaps(initial) {
        return initial;
    }

    let cols = ((max_x / step_x) + 2).clamp(1, 64);
    let rows = ((max_y / step_y) + 2).clamp(1, 64);
    let mut checks = 0usize;
    let max_checks = ((placed.len() + 1) * 4).clamp(32, 512);

    // Search rows at/below anchor first, then wrap above anchor if the lower area is full.
    let mut row_ys = Vec::with_capacity(rows as usize);
    let mut y = start_y;
    while y <= max_y && row_ys.len() < rows as usize {
        row_ys.push(y);
        if y == max_y {
            break;
        }
        y = (y + step_y).min(max_y);
    }
    let mut up_y = start_y - step_y;
    while up_y >= 0 && row_ys.len() < rows as usize {
        row_ys.push(up_y);
        up_y -= step_y;
    }

    for &ry in &row_ys {
        // Scan right from start_x, then left from 0..start_x on the same row.
        let mut x = start_x;
        for _ in 0..cols {
            let cand = Rect::new(x, ry, pill_size.0, pill_size.1);
            if !overlaps(cand) {
                return cand;
            }
            checks += 1;
            if checks >= max_checks {
                return initial;
            }
            let next_x = x + step_x;
            if next_x <= max_x {
                x = next_x;
            } else {
                break;
            }
        }
        let mut lx = 0;
        while lx < start_x {
            let cand = Rect::new(lx, ry, pill_size.0, pill_size.1);
            if !overlaps(cand) {
                return cand;
            }
            checks += 1;
            if checks >= max_checks {
                return initial;
            }
            lx += step_x;
        }
    }

    initial
}

impl JumpOverlays {
    pub fn sync(
        &mut self,
        monitors: &[(usize, Rect, u32)],
        badges: &[JumpBadge],
        accent_rgb: Rgb,
        dark_theme: bool,
    ) {
        if badges.is_empty() {
            self.hide_all();
            return;
        }
        let mut active_monitors = Vec::new();
        for &(mon_idx, mon_rect, dpi) in monitors {
            let mon_badges: Vec<&JumpBadge> =
                badges.iter().filter(|b| b.monitor == mon_idx).collect();
            if mon_badges.is_empty() || mon_rect.is_empty() {
                if let Some(surface) = self.surfaces.get(&mon_idx) {
                    surface.hide();
                }
                continue;
            }
            active_monitors.push(mon_idx);
            let scale =
                |logical: i32| ((logical as f32) * (dpi.max(96) as f32) / 96.0).round() as i32;
            let inset = scale(18);
            let nudge_step = scale(8);
            let mut canvas = vec![0u8; (mon_rect.width as usize) * (mon_rect.height as usize) * 4];
            let mut placed_pills: Vec<Rect> = Vec::with_capacity(mon_badges.len());

            for badge in mon_badges {
                let sprite = paint_jump_badge(
                    &badge.display_label,
                    badge.matched_len,
                    badge.dimmed,
                    dpi,
                    accent_rgb,
                    dark_theme,
                    false,
                );
                if sprite.width <= 0 || sprite.height <= 0 || sprite.bgra.is_empty() {
                    continue;
                }
                // Anchor cleanly inside the window's top-left corner so center content stays clear.
                let local_x = badge.rect.x - mon_rect.x;
                let local_y = badge.rect.y - mon_rect.y;
                let inset_x = inset.min(((badge.rect.width - sprite.pill.width) / 2).max(0));
                let inset_y = inset.min(((badge.rect.height - sprite.pill.height) / 2).max(0));
                let placed_rect = place_non_overlapping_pill(
                    (local_x + inset_x, local_y + inset_y),
                    (sprite.pill.width, sprite.pill.height),
                    (mon_rect.width, mon_rect.height),
                    scale(4),
                    nudge_step,
                    &placed_pills,
                );
                let pill_x = placed_rect.x;
                let pill_y = placed_rect.y;
                placed_pills.push(placed_rect);

                // Position full sprite so the inner pill lands exactly at (pill_x, pill_y) while
                // soft drop shadows bleed cleanly into surrounding pixels.
                let draw_x = pill_x - sprite.pill.x;
                let draw_y = pill_y - sprite.pill.y;
                blit_premul(
                    &mut canvas,
                    (mon_rect.width, mon_rect.height),
                    (draw_x, draw_y),
                    &sprite.bgra,
                    (sprite.width, sprite.height),
                );
            }
            let surface = match self.surfaces.entry(mon_idx) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let Some(created) = JumpSurface::create(mon_rect) else {
                        continue;
                    };
                    e.insert(created)
                }
            };
            let _ = surface.present(mon_rect, &canvas);
        }
        for (&mon_idx, surface) in &self.surfaces {
            if !active_monitors.contains(&mon_idx) {
                surface.hide();
            }
        }
    }

    pub fn hide_all(&mut self) {
        for surface in self.surfaces.values() {
            surface.hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::WindowId;
    use crate::win32::border_overlay::is_border_overlay_hwnd;

    #[test]
    fn jump_overlay_paints_registers_hides_and_cleans_up_on_drop() {
        let mut overlays = JumpOverlays::default();
        let monitors = [(0usize, Rect::new(-4000, -4000, 320, 240), 96u32)];
        let badges = [
            JumpBadge {
                window: WindowId(1),
                monitor: 0,
                rect: Rect::new(-3980, -3980, 120, 100),
                display_label: "A".into(),
                matched_len: 0,
                dimmed: false,
            },
            JumpBadge {
                window: WindowId(2),
                monitor: 0,
                rect: Rect::new(-3840, -3980, 120, 100),
                display_label: "FS".into(),
                matched_len: 1,
                dimmed: false,
            },
        ];
        overlays.sync(&monitors, &badges, [0x89, 0xB4, 0xFA], true);
        let hwnd = overlays.surfaces.get(&0).unwrap().hwnd.0 as isize;
        assert!(is_border_overlay_hwnd(hwnd));
        overlays.hide_all();
        drop(overlays);
        assert!(!is_border_overlay_hwnd(hwnd));
    }

    #[test]
    fn stacked_badges_beyond_eight_find_distinct_non_overlapping_slots() {
        let mut placed = Vec::new();
        for _ in 0..12 {
            let rect = place_non_overlapping_pill((18, 18), (32, 32), (1920, 1080), 4, 8, &placed);
            assert!(rect.left() >= 0 && rect.right() <= 1920);
            assert!(rect.top() >= 0 && rect.bottom() <= 1080);
            for existing in &placed {
                let overlaps = rect.left() < existing.right() + 4
                    && rect.right() + 4 > existing.left()
                    && rect.top() < existing.bottom() + 4
                    && rect.bottom() + 4 > existing.top();
                assert!(
                    !overlaps,
                    "badge {rect:?} must not overlap existing badge {existing:?}"
                );
            }
            placed.push(rect);
        }
    }
}

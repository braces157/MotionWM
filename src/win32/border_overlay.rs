//! Native click-through layered border overlays with smooth rounded corners.
//!
//! Draws thick custom borders (`border_width` 1..=12 logical px) directly from the engine
//! using per-pixel alpha (`UpdateLayeredWindow`) as unowned `WS_POPUP` surfaces aligned
//! flush with each managed window's visible frame (`extended_frame_bounds`) so resting
//! borders match the compositor's `FrameLook` with zero pixel shift across transitions.
//! Keeping overlays unowned avoids cross-thread `AttachThreadInput` input-queue coupling;
//! placing uncovered tiled-window borders at the bottom of `WS_EX_TOPMOST` (below bars,
//! menus, and `FloatLayer`, above all non-topmost windows) prevents mouse clicks and Alt+Tab
//! from raising a window over its own border, while covered windows demote their border
//! below any covering non-topmost window.

use std::collections::{HashMap, HashSet};
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_EXCLUDED_FROM_PEEK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GW_HWNDPREV, GetWindow,
    HTTRANSPARENT, HWND_NOTOPMOST, HWND_TOPMOST, IsWindow, MA_NOACTIVATE, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
    ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::Win32Backend;
use super::order::WindowOrder;
use crate::layout::Rect;
use crate::model::HandleFingerprint;

const CLASS: PCWSTR = w!("MotionWM.WindowBorder");
static REGISTERED: OnceLock<bool> = OnceLock::new();
static ACTIVE_OVERLAYS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();

fn active_overlays() -> &'static Mutex<HashSet<isize>> {
    ACTIVE_OVERLAYS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn register_overlay(hwnd: isize) {
    if let Ok(mut set) = active_overlays().lock() {
        set.insert(hwnd);
    }
}

pub(crate) fn unregister_overlay(hwnd: isize) {
    if let Ok(mut set) = active_overlays().lock() {
        set.remove(&hwnd);
    }
}

/// Returns `true` if `hwnd` is one of MotionWM's live native border overlay windows.
pub(super) fn is_border_overlay_hwnd(hwnd: isize) -> bool {
    if Win32Backend::current_pid(hwnd) != Some(std::process::id()) {
        return false;
    }
    active_overlays()
        .lock()
        .is_ok_and(|set| set.contains(&hwnd))
}

type Rgb = [u8; 3];

/// Specification for one visible window's custom border overlay.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BorderOverlayTarget {
    pub fp: HandleFingerprint,
    pub bounds: Rect,
    pub rgb: Rgb,
    pub width_logical_px: u8,
    pub radius_logical_px: u8,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct PaintedState {
    bounds: Rect,
    thickness_px: i32,
    radius_tenths_px: i32,
    rgb: Rgb,
}

struct BorderSurface {
    hwnd: HWND,
    visible: bool,
    painted: Option<PaintedState>,
}

/// Returns `true` if `rect` intersects the inward-painted border ring of thickness
/// `thickness_px` inside `bounds` (or extends outside `bounds`). Popups wholly inside the
/// transparent interior return `false`.
fn intersects_painted_ring(rect: Rect, bounds: Rect, thickness_px: i32) -> bool {
    if !rect.overlaps(bounds) || thickness_px <= 0 {
        return false;
    }
    let inner = Rect::new(
        bounds.x + thickness_px,
        bounds.y + thickness_px,
        (bounds.width - thickness_px * 2).max(0),
        (bounds.height - thickness_px * 2).max(0),
    );
    !(inner.width > 0
        && inner.height > 0
        && rect.left() >= inner.left()
        && rect.top() >= inner.top()
        && rect.right() <= inner.right()
        && rect.bottom() <= inner.bottom())
}

fn is_visible_covering_window(
    hwnd: isize,
    target_hwnd: isize,
    bounds: Rect,
    thickness_px: i32,
) -> bool {
    Win32Backend::is_shown(hwnd)
        && !Win32Backend::is_cloaked(hwnd)
        && Win32Backend::opacity(hwnd) > 0
        && Win32Backend::raw_window_rect(hwnd).is_some_and(|r| {
            // Owned interior popups stay above their owner even when the owner is foreground;
            // only demote if they intersect the opaque painted ring (or cross outside bounds).
            // Any unrelated window overlapping the target's bounds covers it and must sit above it.
            if Win32Backend::root_owner(hwnd) == target_hwnd {
                intersects_painted_ring(r, bounds, thickness_px)
            } else {
                r.overlaps(bounds)
            }
        })
}

fn is_covered_in_normal_band(
    target_hwnd: isize,
    bounds: Rect,
    thickness_px: i32,
    normal: &[isize],
    own_overlays: &HashSet<isize>,
) -> bool {
    let Some(target_idx) = normal.iter().position(|&h| h == target_hwnd) else {
        return true;
    };
    normal[..target_idx].iter().copied().any(|h| {
        !own_overlays.contains(&h)
            && !Win32Backend::is_decoration(h)
            && is_visible_covering_window(h, target_hwnd, bounds, thickness_px)
    })
}

impl BorderSurface {
    fn create() -> Option<Self> {
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
        if !*REGISTERED.get_or_init(|| unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            }) != 0
        }) {
            return None;
        }
        // Keep the overlay unowned (`hWndParent = None`) so win32k never attaches foreign
        // application input queues across threads via `AttachThreadInput`.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                CLASS,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;
        let enabled = 1u32;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&raw const enabled).cast(),
                size_of::<u32>() as u32,
            )
        };
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_EXCLUDED_FROM_PEEK,
                (&raw const enabled).cast(),
                size_of::<u32>() as u32,
            )
        };
        register_overlay(hwnd.0 as isize);
        Some(Self {
            hwnd,
            visible: false,
            painted: None,
        })
    }

    fn is_alive(&self) -> bool {
        unsafe { IsWindow(Some(self.hwnd)) }.as_bool()
    }

    fn hide(&mut self) {
        if self.visible && self.is_alive() {
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
        self.visible = false;
    }

    fn update_image(&mut self, state: PaintedState) -> bool {
        if self.painted == Some(state) {
            return true;
        }
        let (w, h) = (state.bounds.width, state.bounds.height);
        if w <= 0 || h <= 0 || state.thickness_px <= 0 {
            return false;
        }
        let radius_px = state.radius_tenths_px as f32 / 10.0;
        let ok = unsafe {
            upload_ring_bitmap(
                self.hwnd,
                state.bounds,
                state.thickness_px,
                radius_px,
                state.rgb,
            )
        };
        if ok {
            self.painted = Some(state);
        }
        ok
    }

    fn place_for_target(
        &mut self,
        target_hwnd: isize,
        bounds: Rect,
        thickness_px: i32,
        order: &WindowOrder,
        own_overlays: &HashSet<isize>,
    ) -> bool {
        let target_topmost = Win32Backend::is_topmost(target_hwnd);
        if target_topmost {
            return self.place_above_in_band(target_hwnd, true, own_overlays);
        }
        let topmost = order.on_top();
        let normal = &order.all()[topmost.len()..];
        if is_covered_in_normal_band(target_hwnd, bounds, thickness_px, normal, own_overlays) {
            self.place_above_in_band(target_hwnd, false, own_overlays)
        } else {
            self.place_at_bottom_of_topmost(
                target_hwnd,
                bounds,
                thickness_px,
                topmost,
                own_overlays,
            )
        }
    }

    /// Places an uncovered non-topmost window's border at the bottom of the `WS_EX_TOPMOST` band
    /// (below bars, menus, tooltips, `FloatLayer`, and floating windows, and above all non-topmost
    /// windows) so clicking or Alt+Tabbing the target never raises it over its own border.
    fn place_at_bottom_of_topmost(
        &mut self,
        target_hwnd: isize,
        bounds: Rect,
        thickness_px: i32,
        topmost: &[isize],
        own_overlays: &HashSet<isize>,
    ) -> bool {
        let own = self.hwnd.0 as isize;
        let last_other_idx = topmost.iter().rposition(|h| !own_overlays.contains(h));
        let own_is_topmost = Win32Backend::is_topmost(own);
        if self.visible && own_is_topmost {
            let own_idx = topmost.iter().position(|&h| h == own);
            if own_idx.is_some_and(|idx| last_other_idx.is_none_or(|last| idx > last)) {
                return false;
            }
        }

        let base_flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE;
        let show_flags = base_flags | SWP_SHOWWINDOW;
        for &anchor in topmost.iter().rev() {
            if own_overlays.contains(&anchor) {
                continue;
            }
            // Attempt placement directly below `anchor` in one atomic call. If `anchor` is in a
            // higher privilege/shell band, SetWindowPos returns Err without altering `self.hwnd`.
            if unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND(anchor as *mut _)),
                    0,
                    0,
                    0,
                    0,
                    show_flags,
                )
            }
            .is_ok()
            {
                if !Win32Backend::is_topmost(own) {
                    let _ = unsafe {
                        SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, base_flags)
                    };
                    let _ = unsafe {
                        SetWindowPos(
                            self.hwnd,
                            Some(HWND(anchor as *mut _)),
                            0,
                            0,
                            0,
                            0,
                            show_flags,
                        )
                    };
                }
                self.visible = true;
                return true;
            }
            // `anchor` rejected placement (e.g. an elevated Always-on-Top window). If it visibly
            // overlaps our border ring, never jump above it: demote below it into the normal band.
            if is_visible_covering_window(anchor, target_hwnd, bounds, thickness_px) {
                return self.place_above_in_band(target_hwnd, false, own_overlays);
            }
        }

        if unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, show_flags) }.is_ok() {
            self.visible = true;
            return true;
        }
        false
    }

    fn place_above_in_band(
        &mut self,
        target_hwnd: isize,
        target_topmost: bool,
        own_overlays: &HashSet<isize>,
    ) -> bool {
        let target = HWND(target_hwnd as *mut _);

        // If already visible and immediately above target with matching topmost band, avoid churn.
        if self.visible
            && Win32Backend::is_topmost(self.hwnd.0 as isize) == target_topmost
            && unsafe { GetWindow(self.hwnd, GW_HWNDNEXT) }.ok() == Some(target)
        {
            return false;
        }

        // `self.hwnd` belongs to MotionWM's own UI thread, so synchronous placement never blocks
        // on a foreign process and guarantees `WS_VISIBLE` and Z-order take effect immediately.
        // An elevated window rejects being used as `hWndInsertAfter`, so walk upward until a
        // window in the same band accepts placement, then fall back to the top of that band.
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        // Demoting a previously topmost overlay requires HWND_NOTOPMOST; inserting after a
        // non-topmost sibling or HWND_TOP alone can leave WS_EX_TOPMOST stuck.
        if !target_topmost && Win32Backend::is_topmost(self.hwnd.0 as isize) {
            let _ = unsafe { SetWindowPos(self.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags) };
        }
        let mut cursor = target;
        for _ in 0..64 {
            let Ok(prev) = (unsafe { GetWindow(cursor, GW_HWNDPREV) }) else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            cursor = prev;
            if prev == self.hwnd || own_overlays.contains(&(prev.0 as isize)) {
                continue;
            }
            if Win32Backend::is_topmost(prev.0 as isize) != target_topmost {
                break;
            }
            if unsafe { SetWindowPos(self.hwnd, Some(prev), 0, 0, 0, 0, flags) }.is_ok() {
                self.visible = true;
                return true;
            }
        }
        let top = if target_topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        if unsafe { SetWindowPos(self.hwnd, Some(top), 0, 0, 0, 0, flags) }.is_ok() {
            self.visible = true;
            return true;
        }
        false
    }
}

impl Drop for BorderSurface {
    fn drop(&mut self) {
        unregister_overlay(self.hwnd.0 as isize);
        if self.is_alive() {
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Manages native click-through border overlays for all visible managed windows.
#[derive(Default)]
pub(crate) struct BorderOverlays {
    surfaces: HashMap<HandleFingerprint, BorderSurface>,
    own_hwnds: HashSet<isize>,
}

impl BorderOverlays {
    #[cfg(test)]
    pub(crate) fn is_overlay(&self, hwnd: isize) -> bool {
        self.own_hwnds.contains(&hwnd)
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, fp: HandleFingerprint) -> bool {
        self.surfaces.contains_key(&fp)
    }

    #[cfg(test)]
    pub(crate) fn insert_dummy_for_test(&mut self, fp: HandleFingerprint) {
        self.surfaces.insert(
            fp,
            BorderSurface {
                hwnd: HWND(null_mut()),
                visible: true,
                painted: None,
            },
        );
    }

    pub(crate) fn clear(&mut self) {
        self.surfaces.clear();
        self.own_hwnds.clear();
    }

    pub(crate) fn hide_all(&mut self) {
        for surface in self.surfaces.values_mut() {
            surface.hide();
        }
    }

    pub(crate) fn remove(&mut self, fp: HandleFingerprint) {
        if let Some(surface) = self.surfaces.remove(&fp) {
            self.own_hwnds.remove(&(surface.hwnd.0 as isize));
        }
    }

    /// Updates only the RGB color of an already-active border overlay (used during smooth border
    /// color fades without walking all windows).
    pub(crate) fn recolor(&mut self, fp: HandleFingerprint, rgb: Rgb) {
        let Some(surface) = self.surfaces.get_mut(&fp) else {
            return;
        };
        if !surface.visible || !surface.is_alive() {
            return;
        }
        if let Some(mut state) = surface.painted
            && state.rgb != rgb
        {
            state.rgb = rgb;
            let _ = surface.update_image(state);
        }
    }

    /// Synchronizes all active border overlays to match `targets`. Any window not in `targets`
    /// has its overlay removed so stale/hidden/minimized windows never leave ghost borders.
    pub(crate) fn sync(&mut self, targets: &[BorderOverlayTarget]) {
        if targets.is_empty() {
            self.clear();
            return;
        }
        let wanted: HashSet<HandleFingerprint> = targets.iter().map(|t| t.fp).collect();
        self.surfaces.retain(|fp, surface| {
            let keep = wanted.contains(fp) && surface.is_alive();
            if !keep {
                self.own_hwnds.remove(&(surface.hwnd.0 as isize));
            }
            keep
        });

        let mut order = WindowOrder::now();
        for target in targets {
            if target.width_logical_px == 0 {
                self.remove(target.fp);
                continue;
            }
            let dpi = unsafe { GetDpiForWindow(HWND(target.fp.hwnd as *mut _)) }.max(96);
            let scale = dpi as f32 / 96.0;
            let thickness_px = (f32::from(target.width_logical_px) * scale)
                .round()
                .max(1.0) as i32;
            if target.bounds.width <= 0 || target.bounds.height <= 0 {
                self.remove(target.fp);
                continue;
            }
            // Align flush with the target's visible frame (`extended_frame_bounds`) so resting
            // borders match the compositor's `FrameLook` with zero pixel shift on transitions.
            let radius_tenths_px = (f32::from(target.radius_logical_px) * scale * 10.0)
                .round()
                .max(0.0) as i32;
            let state = PaintedState {
                bounds: target.bounds,
                thickness_px,
                radius_tenths_px,
                rgb: target.rgb,
            };

            let surface = match self.surfaces.entry(target.fp) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let Some(created) = BorderSurface::create() else {
                        continue;
                    };
                    self.own_hwnds.insert(created.hwnd.0 as isize);
                    entry.insert(created)
                }
            };

            if surface.update_image(state)
                && surface.place_for_target(
                    target.fp.hwnd,
                    target.bounds,
                    thickness_px,
                    &order,
                    &self.own_hwnds,
                )
            {
                order = WindowOrder::now();
            }
        }
    }
}

/// Renders an anti-aliased premultiplied BGRA rounded-rectangle border ring into `pixels`.
/// `pixels` must be zero-initialized and have length `width * height * 4`.
pub(crate) fn render_border_ring(
    pixels: &mut [u8],
    width: i32,
    height: i32,
    thickness: i32,
    radius: f32,
    rgb: Rgb,
) {
    if width <= 0 || height <= 0 || thickness <= 0 {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    if pixels.len() < w * h * 4 {
        return;
    }

    let hw = width as f32 * 0.5;
    let hh = height as f32 * 0.5;
    let t = (thickness as f32).min(hw).min(hh);
    let r_out = radius.clamp(0.0, hw.min(hh));
    let ihw = (hw - t).max(0.0);
    let ihh = (hh - t).max(0.0);
    let r_in = (r_out - t).max(0.0).min(ihw.min(ihh));

    let solid = [rgb[2], rgb[1], rgb[0], 255u8];
    let premul = |a: u8| -> [u8; 4] {
        if a == 255 {
            return solid;
        }
        let a16 = u16::from(a);
        [
            ((u16::from(rgb[2]) * a16 + 127) / 255) as u8,
            ((u16::from(rgb[1]) * a16 + 127) / 255) as u8,
            ((u16::from(rgb[0]) * a16 + 127) / 255) as u8,
            a,
        ]
    };

    let sample_alpha = |x: i32, y: i32| -> u8 {
        let px = (x as f32 + 0.5 - hw).abs();
        let py = (y as f32 + 0.5 - hh).abs();
        let out_dx = px - (hw - r_out);
        let out_dy = py - (hh - r_out);
        let dist_out = out_dx.max(0.0).hypot(out_dy.max(0.0)) + out_dx.max(out_dy).min(0.0) - r_out;
        let cov_out = (0.5 - dist_out).clamp(0.0, 1.0);
        if cov_out <= 0.0 {
            return 0;
        }
        let in_dx = px - (ihw - r_in);
        let in_dy = py - (ihh - r_in);
        let dist_in = in_dx.max(0.0).hypot(in_dy.max(0.0)) + in_dx.max(in_dy).min(0.0) - r_in;
        let cov_in = (dist_in + 0.5).clamp(0.0, 1.0);
        (cov_out * cov_in * 255.0).round() as u8
    };

    // Fast path for sharp square corners: fill exact 4 rectangular edges without SDF math.
    if r_out < 0.01 {
        let t_px = (thickness as usize).min(w).min(h);
        for y in 0..t_px {
            let row = y * w * 4;
            for x in 0..w {
                let idx = row + x * 4;
                pixels[idx..idx + 4].copy_from_slice(&solid);
            }
        }
        for y in (h.saturating_sub(t_px)).max(t_px)..h {
            let row = y * w * 4;
            for x in 0..w {
                let idx = row + x * 4;
                pixels[idx..idx + 4].copy_from_slice(&solid);
            }
        }
        let right_start = w.saturating_sub(t_px).max(t_px);
        for y in t_px..h.saturating_sub(t_px) {
            let row = y * w * 4;
            for x in 0..t_px {
                let idx = row + x * 4;
                pixels[idx..idx + 4].copy_from_slice(&solid);
            }
            for x in right_start..w {
                let idx = row + x * 4;
                pixels[idx..idx + 4].copy_from_slice(&solid);
            }
        }
        return;
    }

    // Rounded corners: evaluate SDF only on the top/bottom corner bands, and fill the straight
    // left/right side runs directly.
    let band = ((thickness + 1).max(r_out.ceil() as i32 + 2) as usize).min(h);
    let bottom_start = h.saturating_sub(band).max(band);
    for y in (0..band).chain(bottom_start..h) {
        let row = y * w * 4;
        for x in 0..w {
            let a = sample_alpha(x as i32, y as i32);
            if a > 0 {
                let idx = row + x * 4;
                pixels[idx..idx + 4].copy_from_slice(&premul(a));
            }
        }
    }

    let t_px = (thickness as usize).min(w);
    let right_start = w.saturating_sub(t_px).max(t_px);
    for y in band..bottom_start {
        let row = y * w * 4;
        for x in 0..t_px {
            let idx = row + x * 4;
            pixels[idx..idx + 4].copy_from_slice(&solid);
        }
        for x in right_start..w {
            let idx = row + x * 4;
            pixels[idx..idx + 4].copy_from_slice(&solid);
        }
    }
}

unsafe fn upload_ring_bitmap(
    hwnd: HWND,
    bounds: Rect,
    thickness_px: i32,
    radius_px: f32,
    rgb: Rgb,
) -> bool {
    let mem_dc = unsafe { CreateCompatibleDC(None) };
    if mem_dc.is_invalid() {
        return false;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bounds.width,
            // Negative height creates a top-down DIB matching (x, y) row order.
            biHeight: -bounds.height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut std::ffi::c_void = null_mut();
    let Ok(bitmap) =
        (unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) })
    else {
        let _ = unsafe { DeleteDC(mem_dc) };
        return false;
    };
    if bits.is_null() {
        let _ = unsafe { DeleteObject(bitmap.into()) };
        let _ = unsafe { DeleteDC(mem_dc) };
        return false;
    }

    let len = (bounds.width as usize) * (bounds.height as usize) * 4;
    let slice = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
    render_border_ring(
        slice,
        bounds.width,
        bounds.height,
        thickness_px,
        radius_px,
        rgb,
    );

    let old = unsafe { SelectObject(mem_dc, bitmap.into()) };
    let pt_dst = POINT {
        x: bounds.x,
        y: bounds.y,
    };
    let size = SIZE {
        cx: bounds.width,
        cy: bounds.height,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    let updated = unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&size),
            Some(mem_dc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
    .is_ok();

    let _ = unsafe { SelectObject(mem_dc, old) };
    let _ = unsafe { DeleteObject(bitmap.into()) };
    let _ = unsafe { DeleteDC(mem_dc) };
    updated
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindowVisible, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    fn pixel(buf: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let idx = (y * width + x) * 4;
        [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
    }

    #[test]
    fn sharp_ring_fills_edges_and_leaves_interior_transparent() {
        let (w, h, t) = (40, 30, 4);
        let mut buf = vec![0u8; w * h * 4];
        render_border_ring(&mut buf, w as i32, h as i32, t, 0.0, [0x89, 0xB4, 0xFA]);

        // Corners and edges are solid premultiplied BGRA.
        assert_eq!(pixel(&buf, w, 0, 0), [0xFA, 0xB4, 0x89, 255]);
        assert_eq!(pixel(&buf, w, w - 1, h - 1), [0xFA, 0xB4, 0x89, 255]);
        assert_eq!(pixel(&buf, w, 3, h / 2), [0xFA, 0xB4, 0x89, 255]);

        // Interior is completely transparent.
        assert_eq!(pixel(&buf, w, 4, 4), [0, 0, 0, 0]);
        assert_eq!(pixel(&buf, w, w / 2, h / 2), [0, 0, 0, 0]);
    }

    #[test]
    fn rounded_ring_cuts_outer_corner_and_keeps_straight_edges_solid() {
        let (w, h, t) = (60, 60, 4);
        let mut buf = vec![0u8; w * h * 4];
        render_border_ring(&mut buf, w as i32, h as i32, t, 10.0, [0xCE, 0xB8, 0xF8]);

        // Extreme outer corner is outside the rounded arc -> transparent.
        assert_eq!(pixel(&buf, w, 0, 0)[3], 0);
        // Straight middle of top and left edges -> fully opaque.
        assert_eq!(pixel(&buf, w, w / 2, 1), [0xF8, 0xB8, 0xCE, 255]);
        assert_eq!(pixel(&buf, w, 1, h / 2), [0xF8, 0xB8, 0xCE, 255]);
        // Center -> transparent.
        assert_eq!(pixel(&buf, w, w / 2, h / 2)[3], 0);
    }

    #[test]
    fn intersects_painted_ring_exempts_transparent_interior_only() {
        let bounds = Rect::new(100, 100, 200, 150);
        let t = 12;
        // Strictly outside.
        assert!(!intersects_painted_ring(
            Rect::new(320, 100, 100, 100),
            bounds,
            t
        ));
        // Wholly inside the transparent interior (x=112..288, y=112..238).
        assert!(!intersects_painted_ring(
            Rect::new(112, 112, 176, 126),
            bounds,
            t
        ));
        assert!(!intersects_painted_ring(
            Rect::new(120, 210, 150, 24),
            bounds,
            t
        ));
        // Inside outer bounds but intersecting the inward-painted 12px ring.
        assert!(intersects_painted_ring(
            Rect::new(105, 220, 100, 20),
            bounds,
            t
        ));
        // Crossing outer frame edge.
        assert!(intersects_painted_ring(
            Rect::new(96, 120, 40, 40),
            bounds,
            t
        ));
        // Small target whose interior is zero -> any overlapping popup intersects the ring.
        assert!(intersects_painted_ring(
            Rect::new(102, 102, 4, 4),
            Rect::new(100, 100, 10, 10),
            12
        ));
    }

    #[test]
    fn native_border_overlay_creates_updates_hides_and_cleans_up() {
        let host = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("border-overlay-test-host"),
                WS_POPUP,
                30_000,
                30_000,
                200,
                150,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let _ = unsafe { ShowWindow(host, SW_SHOWNOACTIVATE) };
        let z_flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER;

        // A topmost bar/float must always remain above an uncovered tiled window's border.
        let bar = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("border-overlay-test-bar"),
                WS_POPUP,
                30_000,
                30_000,
                200,
                30,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let _ = unsafe { ShowWindow(bar, SW_SHOWNOACTIVATE) };
        unsafe { SetWindowPos(bar, Some(HWND_TOPMOST), 0, 0, 0, 0, z_flags) }.unwrap();

        let fp = HandleFingerprint {
            hwnd: host.0 as isize,
            pid: std::process::id(),
        };
        let mut overlays = BorderOverlays::default();
        let target = BorderOverlayTarget {
            fp,
            bounds: Rect::new(30_000, 30_000, 200, 150),
            rgb: [0x89, 0xB4, 0xFA],
            width_logical_px: 4,
            radius_logical_px: 8,
        };
        overlays.sync(&[target]);
        let overlay_hwnd = overlays.surfaces[&fp].hwnd;
        assert!(overlays.is_overlay(overlay_hwnd.0 as isize));
        assert!(is_border_overlay_hwnd(overlay_hwnd.0 as isize));
        assert!(unsafe { IsWindowVisible(overlay_hwnd) }.as_bool());
        // Overlays must remain unowned so foreign application input queues are never attached.
        assert!(
            unsafe {
                GetWindow(
                    overlay_hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GW_OWNER,
                )
            }
            .ok()
            .is_none_or(|owner| owner.0.is_null()),
            "border overlay must stay unowned"
        );
        // The ring is aligned flush with target.bounds so resting borders match FrameLook.
        let painted = overlays.surfaces[&fp].painted.unwrap();
        assert_eq!(painted.bounds, target.bounds);

        // Uncovered non-topmost target: border sits at bottom of topmost (below `bar`, above
        // `host`), so raising `host` on mouse click or Alt+Tab can never push `host` above its
        // own border or cast a DWM drop shadow over the ring.
        let check_order = |bar_h: HWND, ov_h: HWND, host_h: HWND| {
            let order = WindowOrder::now();
            let bp = order.all().iter().position(|&h| h == bar_h.0 as isize);
            let op = order.all().iter().position(|&h| h == ov_h.0 as isize);
            let hp = order.all().iter().position(|&h| h == host_h.0 as isize);
            (bp, op, hp)
        };
        let (bp, op, hp) = check_order(bar, overlay_hwnd, host);
        assert!(
            matches!((bp, op, hp), (Some(b), Some(o), Some(h)) if b < o && o < h),
            "uncovered border must sit below topmost bar and above host (bar={bp:?}, overlay={op:?}, host={hp:?})"
        );
        // Simulate mouse click / Alt+Tab raising `host` to top of non-topmost band WITHOUT re-syncing.
        unsafe { SetWindowPos(host, Some(HWND::default()), 0, 0, 0, 0, z_flags) }.unwrap();
        let (bp, op, hp) = check_order(bar, overlay_hwnd, host);
        assert!(
            matches!((bp, op, hp), (Some(b), Some(o), Some(h)) if b < o && o < h),
            "raising host on click/Alt+Tab must never raise host above its border (bar={bp:?}, overlay={op:?}, host={hp:?})"
        );
        // FloatLayer must never sink below a tiled window's border overlay.
        let float_layer = super::super::order::FloatLayer::new(target.bounds).unwrap();
        let mut order = WindowOrder::now();
        let (layer_hwnd, _) = float_layer.arrange(&mut order, &[], target.bounds);
        let lp = order.all().iter().position(|&h| h == layer_hwnd);
        let op = order
            .all()
            .iter()
            .position(|&h| h == overlay_hwnd.0 as isize);
        assert!(
            matches!((lp, op), (Some(l), Some(o)) if l < o),
            "FloatLayer must stay above tiled window borders (layer={lp:?}, overlay={op:?})"
        );
        drop(float_layer);

        // An owned popup wholly inside the transparent interior must NOT demote host's border
        // out of topmost, while an owned popup intersecting the painted ring MUST demote it.
        let bubble = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("border-overlay-test-bubble"),
                WS_POPUP,
                30_030,
                30_040,
                100,
                40,
                Some(host),
                None,
                None,
                None,
            )
            .unwrap()
        };
        let _ = unsafe { ShowWindow(bubble, SW_SHOWNOACTIVATE) };
        overlays.sync(&[target]);
        assert!(
            Win32Backend::is_topmost(overlay_hwnd.0 as isize),
            "owned interior popup must keep host's border at bottom of topmost"
        );
        let _ = unsafe { DestroyWindow(bubble) };

        let ring_popup = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("border-overlay-test-ring-popup"),
                WS_POPUP,
                30_001,
                30_040,
                100,
                40,
                Some(host),
                None,
                None,
                None,
            )
            .unwrap()
        };
        let _ = unsafe { ShowWindow(ring_popup, SW_SHOWNOACTIVATE) };
        overlays.sync(&[target]);
        assert!(
            !Win32Backend::is_topmost(overlay_hwnd.0 as isize),
            "owned popup intersecting painted ring must demote host's border below it"
        );
        let _ = unsafe { DestroyWindow(ring_popup) };
        overlays.sync(&[target]);
        assert!(
            Win32Backend::is_topmost(overlay_hwnd.0 as isize),
            "removing ring-intersecting popup must promote host's border back"
        );

        // When a covering non-topmost window sits above host, syncing host's overlay must demote
        // it out of topmost and place it below the covering window and above host.
        let cover = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("border-overlay-test-cover"),
                WS_POPUP,
                30_000,
                30_000,
                200,
                150,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let _ = unsafe { ShowWindow(cover, SW_SHOWNOACTIVATE) };
        unsafe { SetWindowPos(cover, Some(HWND::default()), 0, 0, 0, 0, z_flags) }.unwrap();
        overlays.sync(&[target]);
        let overlay_hwnd = overlays.surfaces[&fp].hwnd;
        assert!(
            !Win32Backend::is_topmost(overlay_hwnd.0 as isize),
            "covered host's border must demote out of topmost"
        );
        let order = WindowOrder::now();
        let cover_pos = order.all().iter().position(|&h| h == cover.0 as isize);
        let overlay_pos = order
            .all()
            .iter()
            .position(|&h| h == overlay_hwnd.0 as isize);
        let host_pos = order.all().iter().position(|&h| h == host.0 as isize);
        assert!(
            matches!((cover_pos, overlay_pos, host_pos), (Some(c), Some(o), Some(h)) if c < o && o < h),
            "overlay must sit below covering window and above host (cover={cover_pos:?}, overlay={overlay_pos:?}, host={host_pos:?})"
        );
        let _ = unsafe { DestroyWindow(cover) };

        overlays.recolor(fp, [0x31, 0x32, 0x44]);
        assert_eq!(
            overlays.surfaces[&fp].painted.unwrap().rgb,
            [0x31, 0x32, 0x44]
        );

        // Promoting host to topmost must keep overlay above host; demoting host back must place
        // overlay back below topmost `bar` and above `host`.
        unsafe { SetWindowPos(host, Some(HWND_TOPMOST), 0, 0, 0, 0, z_flags) }.unwrap();
        overlays.sync(&[target]);
        assert!(Win32Backend::is_topmost(overlay_hwnd.0 as isize));
        let order = WindowOrder::now();
        let op = order
            .all()
            .iter()
            .position(|&h| h == overlay_hwnd.0 as isize);
        let hp = order.all().iter().position(|&h| h == host.0 as isize);
        assert!(
            matches!((op, hp), (Some(o), Some(h)) if o < h),
            "topmost host's overlay must sit above host (overlay={op:?}, host={hp:?})"
        );

        unsafe { SetWindowPos(host, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_flags) }.unwrap();
        overlays.sync(&[target]);
        let (bp, op, hp) = check_order(bar, overlay_hwnd, host);
        assert!(
            matches!((bp, op, hp), (Some(b), Some(o), Some(h)) if b < o && o < h),
            "demoted host's border must return below topmost bar and above host (bar={bp:?}, overlay={op:?}, host={hp:?})"
        );

        overlays.hide_all();
        assert!(!unsafe { IsWindowVisible(overlay_hwnd) }.as_bool());

        overlays.remove(fp);
        assert!(!is_border_overlay_hwnd(overlay_hwnd.0 as isize));
        assert!(!unsafe { IsWindow(Some(overlay_hwnd)) }.as_bool());
        let _ = unsafe { DestroyWindow(bar) };
        let _ = unsafe { DestroyWindow(host) };
    }
}

use super::{HandleFingerprint, PlatformBackend, Rect, Win32Backend};
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_CLASSDC, CS_OWNDC, GCL_STYLE, GWL_EXSTYLE, GWL_STYLE, GetClassLongW,
    GetLayeredWindowAttributes, GetPropW, GetWindowLongW, HWND_NOTOPMOST, HWND_TOPMOST,
    IsHungAppWindow, LWA_ALPHA, MINMAXINFO, RemovePropW, SM_CXMAXTRACK, SM_CXMINTRACK,
    SM_CYMAXTRACK, SM_CYMINTRACK, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
    SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW, SetLayeredWindowAttributes, SetPropW,
    SetWindowLongW, SetWindowPos, WINDOW_LONG_PTR_INDEX, WM_GETMINMAXINFO, WM_NULL, WS_CAPTION,
    WS_CHILD, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::{PCWSTR, w};

pub(super) fn transient_popup(style: u32, ex: u32, class: &str, title: &str) -> bool {
    matches!(
        class,
        "#32768" | "SysShadow" | "tooltips_class32" | "IME" | "MSCTFIME UI"
    ) || (style & WS_POPUP.0 != 0
        && style & (WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0) == 0
        && ex & WS_EX_APPWINDOW.0 == 0
        && title.trim().is_empty())
}

#[derive(Default, Debug, Eq, PartialEq)]
pub(super) struct Insets {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Insets {
    fn between(raw: Rect, frame: Rect) -> Self {
        // After an asynchronous move DWM may still report the *old* frame.
        // Never turn an entire monitor's offset into a drop shadow.
        let values = [
            frame.left().saturating_sub(raw.left()),
            frame.top().saturating_sub(raw.top()),
            raw.right().saturating_sub(frame.right()),
            raw.bottom().saturating_sub(frame.bottom()),
        ];
        if raw.is_empty() || frame.is_empty() || values.iter().any(|v| !(-2..=96).contains(v)) {
            return Self::default();
        }
        let [left, top, right, bottom] = values;
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(super) fn outer_rect(&self, frame: Rect) -> Rect {
        Rect::from_ltrb(
            frame.left().saturating_sub(self.left),
            frame.top().saturating_sub(self.top),
            frame.right().saturating_add(self.right),
            frame.bottom().saturating_add(self.bottom),
        )
    }

    fn minimum(&self, track: POINT, window_dpi: u32, screen_dpi: u32) -> Option<(i32, i32)> {
        if window_dpi == 0 || screen_dpi == 0 {
            return None;
        }
        let physical = |px: i32, pad: i32| {
            let px = u64::try_from(px).ok()?;
            let size = (px * u64::from(screen_dpi)).div_ceil(u64::from(window_dpi));
            let visible = i32::try_from(size).ok()?.checked_sub(pad)?;
            (px > 0 && (1..=65535).contains(&visible)).then_some(visible)
        };
        Some((
            physical(track.x, self.left + self.right)?,
            physical(track.y, self.top + self.bottom)?,
        ))
    }
}

impl Win32Backend {
    pub(super) fn frame_insets(&self, hwnd: isize) -> Insets {
        match (
            Self::raw_window_rect(hwnd),
            self.extended_frame_bounds(hwnd),
        ) {
            (Some(raw), Some(frame)) => Insets::between(raw, frame),
            _ => Insets::default(),
        }
    }

    /// Minimum visible frame in physical pixels on the HWND's current monitor. Waits for the
    /// app to answer. Call at discovery or a DPI change, never in a frame callback.
    pub fn ask_minimum_size(&self, fp: HandleFingerprint, timeout_ms: u32) -> Option<(i32, i32)> {
        // Foreign processes receive a marshalled copy of this system message.
        // An in-process WndProc could retain our pointer after timeout.
        if fp.pid == std::process::id()
            || !self.is_window_valid(fp)
            || self.fixed_size(fp.hwnd)
            || self.is_window_minimized(fp.hwnd)
        {
            return None;
        }
        let hwnd = HWND(fp.hwnd as *mut _);
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 {
            return None;
        }
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let (mut screen_dpi, mut dpi_y) = (0, 0);
        unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut screen_dpi, &mut dpi_y) }
            .ok()?;
        let metric = |key| unsafe { GetSystemMetricsForDpi(key, dpi) };
        let max = POINT {
            x: metric(SM_CXMAXTRACK),
            y: metric(SM_CYMAXTRACK),
        };
        let mut info = MINMAXINFO {
            ptMinTrackSize: POINT {
                x: metric(SM_CXMINTRACK),
                y: metric(SM_CYMINTRACK),
            },
            ptMaxTrackSize: max,
            ptMaxSize: max,
            ..Default::default()
        };
        let result = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETMINMAXINFO,
                WPARAM(0),
                LPARAM(std::ptr::from_mut(&mut info) as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                timeout_ms,
                None,
            )
        };
        if result.0 == 0 || !self.is_window_valid(fp) {
            return None;
        }
        self.frame_insets(fp.hwnd)
            .minimum(info.ptMinTrackSize, dpi, screen_dpi)
    }
}

// The property lives on the exact HWND. It disappears on destruction even
// if the same process immediately reuses the handle. Record only changes
// made by MotionWM, never a snapshot of unrelated application-owned flags.
const PROPERTY: PCWSTR = w!("MotionWM_WindowStyle_V1");
const CAPTION: usize = 1;
const ABOVE: usize = 2;
const BELOW: usize = 4;
const LAYER: usize = 8;
const ALPHA_SHIFT: u32 = 8;
const LAYER_MASK: usize = LAYER | ((u8::MAX as usize) << ALPHA_SHIFT);

fn changes(h: HWND) -> usize {
    unsafe { GetPropW(h, PROPERTY).0 as usize }
}

pub(super) fn caption_hidden(h: HWND) -> bool {
    changes(h) & CAPTION != 0
}

fn record(h: HWND, flags: usize) -> bool {
    if flags == 0 {
        let _ = unsafe { RemovePropW(h, PROPERTY) };
        return true;
    }
    unsafe { SetPropW(h, PROPERTY, Some(HANDLE(flags as *mut _))).is_ok() }
}

fn set_bit(h: HWND, field: WINDOW_LONG_PTR_INDEX, bit: u32, on: bool) -> bool {
    let style = unsafe { GetWindowLongW(h, field) } as u32;
    let wanted = if on { style | bit } else { style & !bit };
    if style == wanted {
        return true;
    }
    unsafe { SetWindowLongW(h, field, wanted as i32) };
    (unsafe { GetWindowLongW(h, field) } as u32 & bit) == (wanted & bit)
}

fn our_layer(h: HWND, flags: usize) -> bool {
    if flags & LAYER == 0 {
        return false;
    }
    let mut alpha = 0;
    let mut kind = Default::default();
    unsafe { GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut kind)) }.is_ok()
        && kind == LWA_ALPHA
        && alpha == (flags >> ALPHA_SHIFT) as u8
}

/// An app that drives its own layered surface keeps it. Windows cannot layer a window
/// that owns its device context.
fn takes_opacity(h: HWND, ours: bool) -> bool {
    let layered = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_LAYERED.0 != 0;
    (!layered || ours) && unsafe { GetClassLongW(h, GCL_STYLE) } & (CS_CLASSDC.0 | CS_OWNDC.0) == 0
}

fn alpha_of(percent: u8) -> u8 {
    ((u32::from(percent.clamp(1, 100)) * 255 + 50) / 100) as u8
}

impl Win32Backend {
    /// How opaque Windows draws this window now, from 0 to 255. Its live pictures and
    /// captures leave that out.
    pub fn opacity(hwnd: isize) -> u8 {
        let (mut alpha, mut kind) = (0, Default::default());
        let h = HWND(hwnd as *mut _);
        let asked =
            unsafe { GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut kind)) };
        if asked.is_ok() && kind.contains(LWA_ALPHA) {
            alpha
        } else {
            255
        }
    }

    /// The opacity that [`Self::apply_style`] will give this window.
    pub fn planned_opacity(hwnd: isize, percent: u8) -> u8 {
        let h = HWND(hwnd as *mut _);
        if takes_opacity(h, our_layer(h, changes(h))) {
            alpha_of(percent)
        } else {
            Self::opacity(hwnd)
        }
    }

    /// Only changes opt-in attributes. None restores the original topmost band.
    pub fn apply_style(
        &mut self,
        fp: HandleFingerprint,
        hide_title: bool,
        opacity: u8,
        topmost: Option<bool>,
    ) {
        if !self.is_window_valid(fp) {
            self.styled.remove(&fp);
            return;
        }
        let h = HWND(fp.hwnd as *mut _);
        let old = changes(h);
        if old != 0 {
            self.styled.insert(fp);
        }
        if old == 0 && !hide_title && opacity >= 100 && topmost.is_none() {
            self.styled.remove(&fp);
            return;
        }
        let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        if style & WS_CHILD.0 != 0 || unsafe { IsHungAppWindow(h) }.as_bool() {
            return;
        }
        let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        let hidden = old & CAPTION != 0;
        let captioned = style & WS_CAPTION.0 == WS_CAPTION.0;
        let hide = hide_title
            && (hidden || (captioned && style & WS_THICKFRAME.0 != 0 && style & WS_POPUP.0 == 0));
        let layered = ex & WS_EX_LAYERED.0 != 0;
        let owned = layered && our_layer(h, old);
        let alpha = alpha_of(opacity);
        let dim = alpha < 255 && takes_opacity(h, owned);
        let above = ex & WS_EX_TOPMOST.0 != 0;
        let original = match old & (ABOVE | BELOW) {
            ABOVE => false,
            BELOW => true,
            _ => above,
        };
        let wanted = topmost.unwrap_or(original);
        let mut next = if hide { CAPTION } else { 0 };
        if dim {
            next |= LAYER | (usize::from(alpha) << ALPHA_SHIFT);
        }
        if wanted != original {
            next |= if wanted { ABOVE } else { BELOW };
        }
        if old == next && (!hide || !captioned) && above == wanted && (!dim || owned) {
            return;
        }
        // Changing a frame style sends synchronous messages. Avoid calling
        // into a stalled app even before it qualifies as hung to Windows.
        if fp.pid != std::process::id()
            && (hide != hidden || dim != owned || (hide && captioned))
            && unsafe {
                SendMessageTimeoutW(
                    h,
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                    15,
                    None,
                )
            }
            .0 == 0
        {
            return;
        }
        let pending = if dim { old & !LAYER_MASK } else { old };
        if !self.is_window_valid(fp) || !record(h, pending | next) {
            return;
        }
        let caption_changed = if hide && captioned {
            set_bit(h, GWL_STYLE, WS_CAPTION.0, false)
        } else if hidden && !hide {
            set_bit(h, GWL_STYLE, WS_CAPTION.0, true)
        } else {
            false
        };
        if !caption_changed && hide != hidden {
            next = (next & !CAPTION) | (old & CAPTION);
        }
        if dim {
            if !set_bit(h, GWL_EXSTYLE, WS_EX_LAYERED.0, true)
                || unsafe { SetLayeredWindowAttributes(h, COLORREF(0), alpha, LWA_ALPHA) }.is_err()
            {
                if !layered {
                    set_bit(h, GWL_EXSTYLE, WS_EX_LAYERED.0, false);
                }
                next &= !LAYER_MASK;
                if owned {
                    next |= old & LAYER_MASK;
                }
            }
        } else if owned && !set_bit(h, GWL_EXSTYLE, WS_EX_LAYERED.0, false) {
            next |= old & LAYER_MASK;
        }

        let reorder = above != wanted || (old & (ABOVE | BELOW)) != (next & (ABOVE | BELOW));
        if caption_changed || reorder {
            let mut flags =
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
            if caption_changed {
                flags |= SWP_FRAMECHANGED;
            }
            if !reorder {
                flags |= SWP_NOZORDER;
            }
            let z = if wanted { HWND_TOPMOST } else { HWND_NOTOPMOST };
            if unsafe { SetWindowPos(h, Some(z), 0, 0, 0, 0, flags) }.is_err() {
                next = (next & !(ABOVE | BELOW)) | (old & (ABOVE | BELOW));
            }
        }
        if record(h, next) && next == 0 {
            self.styled.remove(&fp);
        } else {
            self.styled.insert(fp);
        }
    }

    pub fn restore_style(&mut self, fp: HandleFingerprint) {
        self.apply_style(fp, false, 100, None);
    }

    pub fn restore_styles(&mut self) -> usize {
        for fp in self.styled.iter().copied().collect::<Vec<_>>() {
            self.restore_style(fp);
        }
        self.styled.len()
    }
}

impl Drop for Win32Backend {
    fn drop(&mut self) {
        self.restore_styles();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_surfaces_leave_normal_popup_apps_alone() {
        let popup = WS_POPUP.0;
        assert!(transient_popup(popup, 0, "#32768", "Context menu"));
        assert!(transient_popup(popup, 0, "Splash", ""));
        assert!(!transient_popup(popup, WS_EX_APPWINDOW.0, "App", ""));
        assert!(!transient_popup(popup | WS_CAPTION.0, 0, "Dialog", ""));
        assert!(!transient_popup(popup | WS_THICKFRAME.0, 0, "App", ""));
    }

    #[test]
    fn stale_dwm_bounds_cannot_turn_a_move_into_a_resize() {
        let raw = Rect::new(-1010, 32, 700, 912);
        let target = Rect::new(120, 42, 1340, 1736);
        for stale in [target, Rect::new(-1010, 32, 120, 912), Rect::default()] {
            assert_eq!(Insets::between(raw, stale).outer_rect(target), target);
        }
    }

    #[test]
    fn minimum_scales_before_removing_physical_frame_margins() {
        let raw = Rect::new(-1010, 32, 700, 912);
        let visible = Rect::new(-1002, 32, 684, 904);
        let insets = Insets::between(raw, visible);
        assert_eq!(insets.outer_rect(visible), raw);
        let track = POINT { x: 321, y: 201 };
        assert_eq!(insets.minimum(track, 168, 168), Some((305, 193)));
        assert_eq!(insets.minimum(track, 96, 168), Some((546, 344)));
        assert_eq!(insets.minimum(POINT { x: -1, y: 0 }, 96, 168), None);
        assert_eq!(
            insets.minimum(
                POINT {
                    x: i32::MAX,
                    y: 512
                },
                96,
                168
            ),
            None
        );
    }
}

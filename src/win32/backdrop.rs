//! Optional opt-in Windows DWM backdrop blur (`Mica`, `MicaAlt`, `Acrylic`, `LegacyBlur`)
//! with explicit Windows 11 22H2+ build gating (`>= 22621`), click-through behind-window
//! frosted-glass surfaces for translucent windows (`opacity < 100`), and full restoration on exit.

use crate::config::{BackdropStyle, WindowCornerStyle};
use crate::layout::Rect;
use crate::model::HandleFingerprint;

/// Windows 11 22H2 (build 22621) introduced documented `DWMWA_SYSTEMBACKDROP_TYPE`.
pub const MIN_SYSTEM_BACKDROP_BUILD: u32 = 22_621;

/// `ACCENT_ENABLE_BLURBEHIND` for `SetWindowCompositionAttribute` (Windows 10 & 11).
pub const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
/// `ACCENT_ENABLE_ACRYLICBLURBEHIND` for `SetWindowCompositionAttribute` (Windows 10 1803+ & 11).
pub const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

/// Returns `true` when the OS build supports documented `DWMWA_SYSTEMBACKDROP_TYPE`.
pub const fn supports_system_backdrop(build_number: u32) -> bool {
    build_number >= MIN_SYSTEM_BACKDROP_BUILD
}

/// Maps a `BackdropStyle` + theme to the `(accent_state, gradient_color_aabbggrr)` pair used
/// on click-through behind-window backdrop surfaces for translucent (`opacity < 100`) windows.
///
/// Using `SetWindowCompositionAttribute` on non-activating (`WS_EX_NOACTIVATE`) backdrop
/// overlays keeps frosted glass active even on unfocused windows, whereas Windows 11's
/// `DWMWA_SYSTEMBACKDROP_TYPE` falls back to flat opaque gray whenever an HWND is inactive.
pub const fn backdrop_accent_policy(style: BackdropStyle, dark_theme: bool) -> Option<(u32, u32)> {
    match style {
        BackdropStyle::None => None,
        BackdropStyle::LegacyBlur => Some((ACCENT_ENABLE_BLURBEHIND, 0)),
        // Crisp low-tint Acrylic so the window's own opacity drives glass strength while DWM
        // supplies full-strength hardware frosted blur behind it.
        BackdropStyle::Acrylic => Some((
            ACCENT_ENABLE_ACRYLICBLURBEHIND,
            if dark_theme { 0x1C14_1210 } else { 0x24F6_F4F2 },
        )),
        // Softer, muted wallpaper-wash glass matching Mica without snapping to solid gray.
        BackdropStyle::Mica => Some((
            ACCENT_ENABLE_ACRYLICBLURBEHIND,
            if dark_theme { 0x801C_1A18 } else { 0x88F4_F2F0 },
        )),
        // Deeper, higher-contrast smoked frosted glass matching Mica Alt.
        BackdropStyle::MicaAlt => Some((
            ACCENT_ENABLE_ACRYLICBLURBEHIND,
            if dark_theme { 0xA412_1110 } else { 0x9CE8_E6E4 },
        )),
    }
}

/// Specification for one visible translucent window's behind-window frosted-glass backdrop.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BackdropOverlayTarget {
    pub fp: HandleFingerprint,
    pub bounds: Rect,
    pub style: BackdropStyle,
    pub corners: WindowCornerStyle,
    pub dark_theme: bool,
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::OnceLock;

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
        DWMWA_EXCLUDED_FROM_PEEK, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL,
        DWMWINDOWATTRIBUTE, DwmGetWindowAttribute, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BLACK_BRUSH, BeginPaint, EndPaint, FillRect, GetStockObject, HBRUSH, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GetClientRect, GetWindow,
        HTTRANSPARENT, HWND_NOTOPMOST, HWND_TOPMOST, IsWindow, MA_NOACTIVATE, RegisterClassW,
        SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW,
        SetWindowPos, ShowWindow, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT,
        WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCSTR, PCWSTR, s, w};

    use super::super::Win32Backend;
    use super::super::border_overlay::{register_overlay, unregister_overlay};
    use crate::recovery::{BackdropRecovery, RecoveryJournal};

    const DWMWA_SYSTEMBACKDROP_TYPE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(38);
    const DWMSBT_MAINWINDOW: u32 = 2;
    const DWMSBT_TRANSIENTWINDOW: u32 = 3;
    const DWMSBT_TABBEDWINDOW: u32 = 4;

    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_DISABLED: u32 = 0;

    const CLASS: PCWSTR = w!("MotionWM.WindowBackdrop");
    static REGISTERED: OnceLock<bool> = OnceLock::new();

    #[repr(C)]
    struct Margins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmExtendFrameIntoClientArea(hwnd: HWND, margins: *const Margins) -> i32;
    }

    #[repr(C)]
    struct OsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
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

    /// Queries the true OS build number via `RtlGetVersion` (unaffected by app-compat shims).
    pub(crate) fn windows_build_number() -> u32 {
        static BUILD: OnceLock<u32> = OnceLock::new();
        *BUILD.get_or_init(|| {
            type RtlGetVersionFn = unsafe extern "system" fn(*mut OsVersionInfoW) -> i32;
            let Ok(ntdll) = (unsafe { GetModuleHandleW(w!("ntdll.dll")) }) else {
                return 0;
            };
            let Some(proc) =
                (unsafe { GetProcAddress(ntdll, PCSTR(s!("RtlGetVersion").as_ptr())) })
            else {
                return 0;
            };
            let rtl_get_version: RtlGetVersionFn = unsafe { std::mem::transmute(proc) };
            let mut info = OsVersionInfoW {
                dw_os_version_info_size: size_of::<OsVersionInfoW>() as u32,
                dw_major_version: 0,
                dw_minor_version: 0,
                dw_build_number: 0,
                dw_platform_id: 0,
                sz_csd_version: [0; 128],
            };
            if unsafe { rtl_get_version(&raw mut info) } == 0 {
                info.dw_build_number
            } else {
                0
            }
        })
    }

    fn get_system_backdrop(hwnd: HWND) -> Option<u32> {
        if !supports_system_backdrop(windows_build_number()) {
            return None;
        }
        let mut value = 0u32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw mut value).cast(),
                size_of::<u32>() as u32,
            )
            .ok()?;
        }
        Some(value)
    }

    fn set_system_backdrop(hwnd: HWND, value: u32) -> bool {
        if !supports_system_backdrop(windows_build_number()) {
            return false;
        }
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
        }
    }

    fn set_accent_policy(hwnd: HWND, accent_state: u32, gradient_color: u32) -> bool {
        type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;
        let Ok(user32) = (unsafe { GetModuleHandleW(w!("user32.dll")) }) else {
            return false;
        };
        let Some(proc) = (unsafe {
            GetProcAddress(user32, PCSTR(s!("SetWindowCompositionAttribute").as_ptr()))
        }) else {
            return false;
        };
        let set_wca: SetWcaFn = unsafe { std::mem::transmute(proc) };
        let mut policy = AccentPolicy {
            accent_state,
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

    fn set_legacy_blur(hwnd: HWND, enable: bool) -> bool {
        set_accent_policy(
            hwnd,
            if enable {
                ACCENT_ENABLE_BLURBEHIND
            } else {
                ACCENT_DISABLED
            },
            0,
        )
    }

    /// Restores the original native DWM backdrop / legacy blur recorded before MotionWM modified
    /// `hwnd`. Used on clean unmanage/exit and during crash recovery (`motionwm recover`).
    pub(crate) fn restore_backdrop_record(hwnd: isize, record: BackdropRecovery) -> bool {
        let h = HWND(hwnd as *mut _);
        let mut ok = true;
        if record.restore_legacy_blur {
            ok &= set_legacy_blur(h, false);
        }
        if let Some(original) = record.original_system_backdrop {
            ok &= set_system_backdrop(h, original);
        }
        ok
    }

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    struct TrackedBackdrop {
        applied: BackdropStyle,
        /// Original `DWMWA_SYSTEMBACKDROP_TYPE` captured before MotionWM's first override.
        original_system_backdrop: u32,
    }

    impl TrackedBackdrop {
        const fn to_recovery(self, fp: HandleFingerprint) -> BackdropRecovery {
            BackdropRecovery {
                hwnd: fp.hwnd,
                pid: fp.pid,
                original_system_backdrop: Some(self.original_system_backdrop),
                restore_legacy_blur: false,
            }
        }
    }

    /// Tracks every managed HWND whose native DWM backdrop MotionWM modified, saving its
    /// original pre-MotionWM backdrop value so every window is restored cleanly on rule removal,
    /// unmanage, fullscreen, exit, or crash recovery.
    #[derive(Default)]
    pub(crate) struct BackdropTracker {
        styled: HashMap<HandleFingerprint, TrackedBackdrop>,
    }

    impl BackdropTracker {
        pub(crate) fn apply(
            &mut self,
            fp: HandleFingerprint,
            style: BackdropStyle,
            valid: bool,
            recovery: Option<&RecoveryJournal>,
        ) {
            self.apply_with_query(fp, style, valid, recovery, get_system_backdrop);
        }

        fn apply_with_query(
            &mut self,
            fp: HandleFingerprint,
            style: BackdropStyle,
            valid: bool,
            recovery: Option<&RecoveryJournal>,
            query_system_backdrop: impl Fn(HWND) -> Option<u32>,
        ) {
            if !valid {
                self.styled.remove(&fp);
                if let Some(journal) = recovery {
                    journal.record_backdrop_restored(fp);
                }
                return;
            }
            // Never apply `ACCENT_ENABLE_BLURBEHIND` directly onto managed app HWNDs for
            // `LegacyBlur`: DWM treats GDI's `alpha = 0` pixels across the entire client area as
            // transparent glass, turning WinForms/Win32 apps (including MotionWM Settings)
            // invisible. `LegacyBlur` renders safely behind translucent windows via
            // `BackdropOverlays` instead; switching to `LegacyBlur` clears any native system
            // backdrop previously applied by MotionWM.
            if matches!(style, BackdropStyle::None | BackdropStyle::LegacyBlur) {
                self.clear_one(fp, true, recovery);
                return;
            }
            if self.styled.get(&fp).is_some_and(|t| t.applied == style) {
                return;
            }
            let h = HWND(fp.hwnd as *mut _);
            let prev = self.styled.get(&fp).copied();

            // Capture original system backdrop before our very first system-backdrop override.
            // If querying the current value fails, skip overriding rather than guessing AUTO so
            // cleanup can never clobber an app's pre-existing backdrop.
            let original_system_backdrop = if let Some(p) = prev {
                p.original_system_backdrop
            } else {
                if !supports_system_backdrop(windows_build_number()) {
                    return;
                }
                let Some(original) = query_system_backdrop(h) else {
                    return;
                };
                original
            };

            let pending_recovery = BackdropRecovery {
                hwnd: fp.hwnd,
                pid: fp.pid,
                original_system_backdrop: Some(original_system_backdrop),
                restore_legacy_blur: false,
            };
            let had_journal_record =
                recovery.is_some_and(|journal| journal.backdrop_record(fp).is_some());
            // Persist recovery obligation BEFORE mutating the HWND so crashes remain recoverable.
            if let Some(journal) = recovery
                && journal.record_backdrop(pending_recovery).is_err()
            {
                return;
            }

            let ok = match style {
                BackdropStyle::Mica => set_system_backdrop(h, DWMSBT_MAINWINDOW),
                BackdropStyle::MicaAlt => set_system_backdrop(h, DWMSBT_TABBEDWINDOW),
                BackdropStyle::Acrylic => set_system_backdrop(h, DWMSBT_TRANSIENTWINDOW),
                BackdropStyle::None | BackdropStyle::LegacyBlur => false,
            };
            if ok {
                let tracked = TrackedBackdrop {
                    applied: style,
                    original_system_backdrop,
                };
                self.styled.insert(fp, tracked);
            } else if prev.is_none()
                && !had_journal_record
                && let Some(journal) = recovery
            {
                journal.record_backdrop_restored(fp);
            }
        }

        pub(crate) fn clear_one(
            &mut self,
            fp: HandleFingerprint,
            valid: bool,
            recovery: Option<&RecoveryJournal>,
        ) {
            self.clear_one_with(fp, valid, recovery, restore_backdrop_record);
        }

        fn clear_one_with(
            &mut self,
            fp: HandleFingerprint,
            valid: bool,
            recovery: Option<&RecoveryJournal>,
            mut restore_fn: impl FnMut(isize, BackdropRecovery) -> bool,
        ) {
            let tracked = self.styled.get(&fp).copied();
            let journal_record = recovery.and_then(|journal| journal.backdrop_record(fp));
            let record = match (tracked, journal_record) {
                (Some(prev), Some(j)) => BackdropRecovery {
                    hwnd: fp.hwnd,
                    pid: fp.pid,
                    original_system_backdrop: j
                        .original_system_backdrop
                        .or(Some(prev.original_system_backdrop)),
                    restore_legacy_blur: j.restore_legacy_blur,
                },
                (Some(prev), None) => prev.to_recovery(fp),
                (None, Some(j)) => j,
                (None, None) => return,
            };
            if valid && !restore_fn(fp.hwnd, record) {
                // Retain both in-memory tracking and the crash-recovery journal entry so a later
                // clear, restore_all, or `motionwm recover` can retry restoring the window.
                return;
            }
            self.styled.remove(&fp);
            if let Some(journal) = recovery {
                journal.record_backdrop_restored(fp);
            }
        }

        pub(crate) fn restore_all(
            &mut self,
            is_valid: impl Fn(HandleFingerprint) -> bool,
            recovery: Option<&RecoveryJournal>,
        ) {
            self.restore_all_with(is_valid, recovery, restore_backdrop_record);
        }

        fn restore_all_with(
            &mut self,
            is_valid: impl Fn(HandleFingerprint) -> bool,
            recovery: Option<&RecoveryJournal>,
            restore_fn: impl Fn(isize, BackdropRecovery) -> bool,
        ) {
            let mut failed = Vec::new();
            for (fp, prev) in self.styled.drain() {
                let record = recovery
                    .and_then(|journal| journal.backdrop_record(fp))
                    .map_or_else(
                        || prev.to_recovery(fp),
                        |j| BackdropRecovery {
                            hwnd: fp.hwnd,
                            pid: fp.pid,
                            original_system_backdrop: j
                                .original_system_backdrop
                                .or(Some(prev.original_system_backdrop)),
                            restore_legacy_blur: j.restore_legacy_blur,
                        },
                    );
                if is_valid(fp) && !restore_fn(fp.hwnd, record) {
                    failed.push((fp, prev));
                    continue;
                }
                if let Some(journal) = recovery {
                    journal.record_backdrop_restored(fp);
                }
            }
            for (fp, prev) in failed {
                self.styled.insert(fp, prev);
            }
        }

        #[cfg(test)]
        pub(crate) fn len(&self) -> usize {
            self.styled.len()
        }
    }

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    struct BackdropStyleKey {
        style: BackdropStyle,
        corners: WindowCornerStyle,
        dark_theme: bool,
    }

    struct BackdropSurface {
        hwnd: HWND,
        visible: bool,
        applied: Option<BackdropStyleKey>,
        last_bounds: Option<Rect>,
    }

    impl BackdropSurface {
        fn create() -> Option<Self> {
            let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
            if !*REGISTERED.get_or_init(|| unsafe {
                let black_brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: instance,
                    hbrBackground: black_brush,
                    lpszClassName: CLASS,
                    ..Default::default()
                }) != 0
            }) {
                return None;
            }
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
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
            let no_border = DWMWA_COLOR_NONE;
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR,
                    (&raw const no_border).cast(),
                    size_of::<u32>() as u32,
                )
            };
            let full_glass = Margins {
                left: -1,
                right: -1,
                top: -1,
                bottom: -1,
            };
            let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &full_glass) };
            register_overlay(hwnd.0 as isize);
            Some(Self {
                hwnd,
                visible: false,
                applied: None,
                last_bounds: None,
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

        fn apply_style(&mut self, key: BackdropStyleKey) -> bool {
            if self.applied == Some(key) {
                return true;
            }
            let Some((accent_state, gradient_color)) =
                backdrop_accent_policy(key.style, key.dark_theme)
            else {
                return false;
            };
            let dark_val: u32 = u32::from(key.dark_theme);
            let _ = unsafe {
                DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&raw const dark_val).cast(),
                    size_of::<u32>() as u32,
                )
            };
            let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = match key.corners {
                WindowCornerStyle::Square => DWMWCP_DONOTROUND,
                WindowCornerStyle::RoundSmall => DWMWCP_ROUNDSMALL,
                WindowCornerStyle::Round => DWMWCP_ROUND,
            };
            let _ = unsafe {
                DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const corner_pref).cast(),
                    size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
                )
            };
            let ok = set_accent_policy(self.hwnd, accent_state, gradient_color);
            if ok {
                self.applied = Some(key);
            }
            ok
        }

        fn place_behind_target(&mut self, target_hwnd: isize, bounds: Rect) -> bool {
            if bounds.width <= 0 || bounds.height <= 0 {
                self.hide();
                return false;
            }
            let target = HWND(target_hwnd as *mut _);
            let target_topmost = Win32Backend::is_topmost(target_hwnd);
            let own_topmost = Win32Backend::is_topmost(self.hwnd.0 as isize);

            if self.visible
                && self.last_bounds == Some(bounds)
                && own_topmost == target_topmost
                && unsafe { GetWindow(target, GW_HWNDNEXT) }.ok() == Some(self.hwnd)
            {
                return true;
            }

            if own_topmost != target_topmost {
                let band = if target_topmost {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                };
                let _ = unsafe {
                    SetWindowPos(
                        self.hwnd,
                        Some(band),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE,
                    )
                };
            }
            let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW;
            if unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(target),
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height,
                    flags,
                )
            }
            .is_ok()
            {
                self.visible = true;
                self.last_bounds = Some(bounds);
                true
            } else {
                self.hide();
                false
            }
        }
    }

    impl Drop for BackdropSurface {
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
            WM_ERASEBKGND => {
                let mut rc = windows::Win32::Foundation::RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    let hdc = windows::Win32::Graphics::Gdi::HDC(wp.0 as *mut _);
                    let black = HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0);
                    let _ = unsafe { FillRect(hdc, &rc, black) };
                }
                LRESULT(1)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if !hdc.is_invalid() {
                    let black = HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0);
                    let _ = unsafe { FillRect(hdc, &ps.rcPaint, black) };
                    let _ = unsafe { EndPaint(hwnd, &ps) };
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    /// Manages click-through DWM frosted-glass surfaces placed directly beneath translucent
    /// (`opacity < 100`) managed windows so real blur shows behind any app.
    #[derive(Default)]
    pub(crate) struct BackdropOverlays {
        surfaces: HashMap<HandleFingerprint, BackdropSurface>,
    }

    impl BackdropOverlays {
        pub(crate) fn clear(&mut self) {
            self.surfaces.clear();
        }

        pub(crate) fn hide_all(&mut self) {
            for surface in self.surfaces.values_mut() {
                surface.hide();
            }
        }

        pub(crate) fn remove(&mut self, fp: HandleFingerprint) {
            self.surfaces.remove(&fp);
        }

        /// Returns the live backdrop overlay HWND for `fp` when visible, so drop shadows can
        /// anchor directly beneath the backdrop surface without Z-order ping-pong.
        pub(crate) fn hwnd_for(&self, fp: HandleFingerprint) -> Option<isize> {
            self.surfaces
                .get(&fp)
                .filter(|s| s.visible && s.is_alive())
                .map(|s| s.hwnd.0 as isize)
        }

        pub(crate) fn sync(&mut self, targets: &[BackdropOverlayTarget]) {
            if targets.is_empty() {
                self.clear();
                return;
            }
            let wanted: HashSet<HandleFingerprint> = targets.iter().map(|t| t.fp).collect();
            self.surfaces
                .retain(|fp, surface| wanted.contains(fp) && surface.is_alive());

            for target in targets {
                if target.style == BackdropStyle::None
                    || target.bounds.width <= 0
                    || target.bounds.height <= 0
                {
                    self.remove(target.fp);
                    continue;
                }
                let key = BackdropStyleKey {
                    style: target.style,
                    corners: target.corners,
                    dark_theme: target.dark_theme,
                };
                let surface = match self.surfaces.entry(target.fp) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let Some(created) = BackdropSurface::create() else {
                            continue;
                        };
                        e.insert(created)
                    }
                };
                if surface.apply_style(key) {
                    let _ = surface.place_behind_target(target.fp.hwnd, target.bounds);
                }
            }
        }
    }

    #[cfg(test)]
    mod win_tests {
        use super::super::super::border_overlay::is_border_overlay_hwnd;
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        #[test]
        fn backdrop_tracker_applies_switches_and_restores_cleanly() {
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("motionwm-backdrop-test"),
                    WS_POPUP,
                    -4000,
                    -4000,
                    120,
                    80,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let fp = HandleFingerprint {
                hwnd: hwnd.0 as isize,
                pid: std::process::id(),
            };
            let mut tracker = BackdropTracker::default();
            let journal = RecoveryJournal::in_memory();
            // Simulate an app that already opted into Mica Alt (DWMSBT_TABBEDWINDOW = 4)
            // before MotionWM ever touched it.
            let pre_override = set_system_backdrop(hwnd, DWMSBT_TABBEDWINDOW);
            tracker.apply(fp, BackdropStyle::None, true, Some(&journal));
            assert_eq!(tracker.len(), 0);
            assert_eq!(journal.backdrop_count(), 0);
            // If querying the original system backdrop fails, skip the override instead of
            // guessing DWMSBT_AUTO and clobbering an unknown pre-existing backdrop.
            tracker.apply_with_query(fp, BackdropStyle::Mica, true, Some(&journal), |_| None);
            assert_eq!(tracker.len(), 0);
            assert_eq!(journal.backdrop_count(), 0);
            if pre_override {
                assert_eq!(get_system_backdrop(hwnd), Some(DWMSBT_TABBEDWINDOW));
            }

            // LegacyBlur must never apply ACCENT_ENABLE_BLURBEHIND directly onto a managed app
            // HWND (which makes GDI/WinForms client pixels alpha=0 transparent); it renders only
            // on the behind-window BackdropOverlays surface and clears any prior native backdrop.
            tracker.apply(fp, BackdropStyle::LegacyBlur, true, Some(&journal));
            assert_eq!(tracker.len(), 0);
            assert_eq!(journal.backdrop_count(), 0);

            tracker.apply(fp, BackdropStyle::Mica, true, Some(&journal));
            if pre_override {
                assert_eq!(tracker.len(), 1);
                assert_eq!(journal.backdrop_count(), 1);
                assert_eq!(get_system_backdrop(hwnd), Some(DWMSBT_MAINWINDOW));
            }
            // Switching from Mica -> LegacyBlur restores the original native system backdrop
            // instead of mutating the HWND with ACCENT_ENABLE_BLURBEHIND.
            tracker.apply(fp, BackdropStyle::LegacyBlur, true, Some(&journal));
            assert_eq!(tracker.len(), 0);
            assert_eq!(journal.backdrop_count(), 0);
            if pre_override {
                assert_eq!(get_system_backdrop(hwnd), Some(DWMSBT_TABBEDWINDOW));
            }

            tracker.apply(fp, BackdropStyle::Acrylic, true, Some(&journal));
            if pre_override {
                assert_eq!(tracker.len(), 1);
                assert_eq!(journal.backdrop_count(), 1);
                assert_eq!(get_system_backdrop(hwnd), Some(DWMSBT_TRANSIENTWINDOW));
                // A failed restore on a live window must retain both in-memory tracking and the
                // recovery journal entry so subsequent cleanup or `motionwm recover` can retry.
                tracker.clear_one_with(fp, true, Some(&journal), |_, _| false);
                assert_eq!(tracker.len(), 1);
                assert_eq!(journal.backdrop_count(), 1);
                tracker.restore_all_with(|_| true, Some(&journal), |_, _| false);
                assert_eq!(tracker.len(), 1);
                assert_eq!(journal.backdrop_count(), 1);
            }
            tracker.restore_all(|_| true, Some(&journal));
            assert_eq!(tracker.len(), 0);
            assert_eq!(journal.backdrop_count(), 0);
            if pre_override {
                assert_eq!(
                    get_system_backdrop(hwnd),
                    Some(DWMSBT_TABBEDWINDOW),
                    "cleanup must restore the app's original system backdrop value"
                );
            }
            // Backward-compatible crash recovery: a journal-only legacy_blur record from an
            // older version must be restored before being retired, and retained if restore fails.
            let legacy_rec = BackdropRecovery {
                hwnd: fp.hwnd,
                pid: fp.pid,
                original_system_backdrop: pre_override.then_some(DWMSBT_TABBEDWINDOW),
                restore_legacy_blur: true,
            };
            journal.record_backdrop(legacy_rec).unwrap();
            assert_eq!(tracker.len(), 0);
            assert_eq!(journal.backdrop_count(), 1);
            tracker.clear_one_with(fp, true, Some(&journal), |_, _| false);
            assert_eq!(
                journal.backdrop_count(),
                1,
                "failed restore on a journal-only record must retain it for retry"
            );
            let mut restored_rec = None;
            tracker.clear_one_with(fp, true, Some(&journal), |_, rec| {
                restored_rec = Some(rec);
                restore_backdrop_record(fp.hwnd, rec)
            });
            assert_eq!(restored_rec, Some(legacy_rec));
            assert_eq!(journal.backdrop_count(), 0);
            let _ = unsafe { DestroyWindow(hwnd) };
        }

        #[test]
        fn backdrop_overlay_registers_anchors_hides_and_cleans_up_on_drop() {
            use super::super::super::shadow_overlay::{ShadowOverlayTarget, ShadowOverlays};

            let target_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("motionwm-backdrop-overlay-target"),
                    WS_POPUP,
                    -4000,
                    -4000,
                    180,
                    120,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let fp = HandleFingerprint {
                hwnd: target_hwnd.0 as isize,
                pid: std::process::id(),
            };
            let mut overlays = BackdropOverlays::default();
            let mut shadows = ShadowOverlays::default();

            // Cycle through every supported style, theme, corner preference, and reposition.
            for (i, (style, corners, dark_theme)) in [
                (BackdropStyle::Acrylic, WindowCornerStyle::Round, true),
                (BackdropStyle::Mica, WindowCornerStyle::RoundSmall, false),
                (BackdropStyle::MicaAlt, WindowCornerStyle::Square, true),
                (BackdropStyle::LegacyBlur, WindowCornerStyle::Round, false),
            ]
            .into_iter()
            .enumerate()
            {
                let bounds = Rect::new(-4000 + (i as i32) * 10, -4000, 180 + (i as i32) * 4, 120);
                overlays.sync(&[BackdropOverlayTarget {
                    fp,
                    bounds,
                    style,
                    corners,
                    dark_theme,
                }]);
                let bg_hwnd = overlays.hwnd_for(fp).expect("visible backdrop hwnd");
                assert!(is_border_overlay_hwnd(bg_hwnd));

                // Anchor shadow directly behind the live backdrop overlay: target -> backdrop -> shadow.
                shadows.sync(
                    &[ShadowOverlayTarget {
                        fp,
                        bounds,
                        rgb: [0, 0, 0],
                        opacity: 45,
                        radius_logical_px: 14,
                        offset_x_logical_px: -4,
                        offset_y_logical_px: 6,
                        corner_radius_logical_px: 8,
                    }],
                    |f| overlays.hwnd_for(f).unwrap_or(f.hwnd),
                );
                let after_target = unsafe { GetWindow(target_hwnd, GW_HWNDNEXT) }.ok();
                assert_eq!(after_target, Some(HWND(bg_hwnd as *mut _)));
            }

            let bg_hwnd = overlays.hwnd_for(fp).expect("backdrop hwnd before hide");
            overlays.hide_all();
            assert_eq!(overlays.hwnd_for(fp), None);
            overlays.clear();
            shadows.clear();
            assert!(!is_border_overlay_hwnd(bg_hwnd));
            let _ = unsafe { DestroyWindow(target_hwnd) };
        }
    }
}

#[cfg(windows)]
pub(crate) use win_impl::{BackdropOverlays, BackdropTracker, restore_backdrop_record};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_backdrop_build_gate_distinguishes_win10_and_win11() {
        assert!(!supports_system_backdrop(19_045));
        assert!(!supports_system_backdrop(22_000));
        assert!(supports_system_backdrop(22_621));
        assert!(supports_system_backdrop(26_100));
    }

    #[test]
    fn backdrop_accent_policy_maps_all_styles_with_nonzero_acrylic_alpha() {
        assert_eq!(backdrop_accent_policy(BackdropStyle::None, true), None);
        assert_eq!(
            backdrop_accent_policy(BackdropStyle::LegacyBlur, true),
            Some((ACCENT_ENABLE_BLURBEHIND, 0))
        );
        for style in [
            BackdropStyle::Acrylic,
            BackdropStyle::Mica,
            BackdropStyle::MicaAlt,
        ] {
            for dark in [true, false] {
                let (state, color) = backdrop_accent_policy(style, dark).expect("policy");
                assert_eq!(state, ACCENT_ENABLE_ACRYLICBLURBEHIND);
                // Windows Acrylic requires a non-zero alpha byte to activate live blur.
                assert_ne!(color >> 24, 0);
            }
        }
    }
}

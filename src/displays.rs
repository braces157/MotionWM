use std::fmt;
use std::mem::size_of;

use serde::Serialize;

use crate::layout::{
    DEFAULT_INNER_GAP_LOGICAL_PX, DEFAULT_OUTER_GAP_LOGICAL_PX, LOCAL_WORKSPACES, MonitorSpec,
    Rect, scale_logical_px,
};

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize)]
pub struct GapConfig {
    pub inner_logical_px: u32,
    pub outer_logical_px: u32,
    pub reserved_top_logical_px: u32,
    pub reserved_right_logical_px: u32,
    pub reserved_bottom_logical_px: u32,
    pub reserved_left_logical_px: u32,
}

impl GapConfig {
    /// Returns per-edge reserved margins scaled to physical pixels as `(left, top, right, bottom)`.
    #[inline]
    pub fn reserved_px(self, dpi: u32) -> (i32, i32, i32, i32) {
        (
            scale_logical_px(self.reserved_left_logical_px, dpi),
            scale_logical_px(self.reserved_top_logical_px, dpi),
            scale_logical_px(self.reserved_right_logical_px, dpi),
            scale_logical_px(self.reserved_bottom_logical_px, dpi),
        )
    }

    #[inline]
    pub const fn has_reserved(self) -> bool {
        self.reserved_top_logical_px != 0
            || self.reserved_right_logical_px != 0
            || self.reserved_bottom_logical_px != 0
            || self.reserved_left_logical_px != 0
    }
}

impl Default for GapConfig {
    fn default() -> Self {
        Self {
            inner_logical_px: DEFAULT_INNER_GAP_LOGICAL_PX,
            outer_logical_px: DEFAULT_OUTER_GAP_LOGICAL_PX,
            reserved_top_logical_px: 0,
            reserved_right_logical_px: 0,
            reserved_bottom_logical_px: 0,
            reserved_left_logical_px: 0,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize)]
pub struct DisplayInfo {
    /// Live Win32 GDI device name (e.g., `\\.\DISPLAY1`).
    pub device_name: String,
    /// Stable hardware monitor device interface path (`EDD_GET_DEVICE_INTERFACE_NAME`) when available.
    pub stable_id: String,
    /// Live Win32 monitor adapter/display description.
    pub friendly_name: String,
    /// Live Win32 primary display flag (`MONITORINFOF_PRIMARY`).
    pub is_primary: bool,
    /// Live Win32 physical monitor bounds (`rcMonitor`).
    pub monitor_rect: Rect,
    /// Live Win32 standard Windows work area (`rcWork`), excluding taskbar / registered AppBars.
    pub work_rect: Rect,
    /// Live Win32 horizontal effective DPI (`GetDpiForMonitor`).
    pub dpi_x: u32,
    /// Live Win32 vertical effective DPI (`GetDpiForMonitor`).
    pub dpi_y: u32,
    /// Derived scale percentage from live effective DPI (`dpi_x * 100 / 96`).
    pub scale_percent: u32,
    /// Live Win32 active display refresh rate in Hz (`EnumDisplaySettingsExW`), if reported.
    pub refresh_hz: Option<u32>,
    /// Derived physical inner gap using live DPI and configured default logical gap.
    pub inner_gap_px: i32,
    /// Derived physical outer gap using live DPI and configured default logical gap.
    pub outer_gap_px: i32,
    /// Derived usable tile area (`work_rect` inset by `outer_gap_px`).
    /// Note: standard Windows `rcWork` may differ from GlazeWM's inset workspace.
    pub usable_rect_from_work_area: Rect,
    /// Configured default local workspace slots for this display (`1..=4`).
    pub local_workspaces: [u8; LOCAL_WORKSPACES],
}

/// Detects per-edge physical pixel insets `(left, top, right, bottom)` for
/// non-AppBar status bars (e.g. Zebar with `dockToEdge: false`) whose visible
/// windows sit along an edge inside `work_rect`.
///
/// Bars that already register a Windows AppBar (e.g. Caelestia or docked Zebar)
/// lie outside `work_rect` and contribute zero extra inset (preventing double padding
/// or stray margins when switching bars). Small widgets, tray windows, and centered
/// dialogs/settings windows are ignored.
pub fn detect_bar_insets(work_rect: Rect, dpi: u32, bar_rects: &[Rect]) -> (i32, i32, i32, i32) {
    if work_rect.is_empty() || bar_rects.is_empty() {
        return (0, 0, 0, 0);
    }
    let min_px = scale_logical_px(8, dpi).max(1);
    let max_x = scale_logical_px(96, dpi).min(work_rect.width / 4);
    let max_y = scale_logical_px(96, dpi).min(work_rect.height / 4);
    let edge_snap = scale_logical_px(24, dpi);

    let (mut left, mut top, mut right, mut bottom) = (0, 0, 0, 0);
    for &bar in bar_rects {
        let Some(overlap) = crate::timeline::intersect_rect(bar, work_rect) else {
            continue;
        };
        if overlap.width * 2 >= work_rect.width
            && overlap.height >= min_px
            && overlap.height <= max_y
        {
            if overlap.top() - work_rect.top() <= edge_snap {
                top = top.max(overlap.bottom() - work_rect.top());
                continue;
            }
            if work_rect.bottom() - overlap.bottom() <= edge_snap {
                bottom = bottom.max(work_rect.bottom() - overlap.top());
                continue;
            }
        }
        if overlap.height * 2 >= work_rect.height
            && overlap.width >= min_px
            && overlap.width <= max_x
        {
            if overlap.left() - work_rect.left() <= edge_snap {
                left = left.max(overlap.right() - work_rect.left());
            } else if work_rect.right() - overlap.right() <= edge_snap {
                right = right.max(work_rect.right() - overlap.left());
            }
        }
    }
    (left, top, right, bottom)
}

impl DisplayInfo {
    /// Returns a copy whose `work_rect` and `usable_rect_from_work_area` exclude
    /// the given physical-pixel edge insets `(left, top, right, bottom)`.
    pub fn with_reserved_insets(&self, insets_px: (i32, i32, i32, i32), gaps: GapConfig) -> Self {
        let (l, t, r, b) = insets_px;
        let outer_gap_px = scale_logical_px(gaps.outer_logical_px, self.dpi_x);
        let work_rect = self
            .work_rect
            .reserve_edges_for_gap(l, t, r, b, outer_gap_px);
        Self {
            work_rect,
            outer_gap_px,
            usable_rect_from_work_area: work_rect.inset(outer_gap_px),
            ..self.clone()
        }
    }

    /// Returns a copy whose `work_rect` and `usable_rect_from_work_area` exclude
    /// the configured DPI-scaled reserved edge margins (clamping oversubscribed
    /// margins rather than silently dropping the reservation).
    pub fn with_reserved_margins(&self, gaps: GapConfig) -> Self {
        self.with_reserved_insets(gaps.reserved_px(self.dpi_x), gaps)
    }

    pub fn to_monitor_spec(&self, initial_workspace: u8, gaps: GapConfig) -> MonitorSpec {
        MonitorSpec {
            id: self.device_name.clone(),
            monitor_rect: self.monitor_rect,
            work_rect: self.work_rect,
            dpi: self.dpi_x,
            inner_gap_logical_px: gaps.inner_logical_px,
            outer_gap_logical_px: gaps.outer_logical_px,
            initial_workspace,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize)]
pub struct DisplayReport {
    pub dpi_awareness: String,
    pub configured_gaps: GapConfig,
    pub displays: Vec<DisplayInfo>,
    pub notes: Vec<String>,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum DisplayError {
    EnumerationFailed(String),
    NoDisplaysFound,
    UnsupportedPlatform,
}

impl fmt::Display for DisplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnumerationFailed(msg) => write!(f, "Win32 display enumeration failed: {msg}"),
            Self::NoDisplaysFound => write!(f, "no active displays were returned by Win32"),
            Self::UnsupportedPlatform => {
                write!(f, "live display inspection is only supported on Windows")
            }
        }
    }
}

impl std::error::Error for DisplayError {}

/// Performs strictly read-only Win32 display discovery without creating windows,
/// registering hooks/shortcuts, or mutating any desktop state.
pub fn inspect_displays(gaps: GapConfig) -> Result<DisplayReport, DisplayError> {
    #[cfg(windows)]
    {
        inspect_displays_windows(gaps)
    }
    #[cfg(not(windows))]
    {
        let _ = gaps;
        Err(DisplayError::UnsupportedPlatform)
    }
}

/// Formats a human-readable report with explicit `[live Win32]`, `[configured default]`,
/// and `[derived]` provenance tags.
pub fn format_display_report(report: &DisplayReport) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(out, "MotionWM Read-Only Display Report");
    let _ = writeln!(out, "=================================");
    let _ = writeln!(
        out,
        "DPI awareness        : {} [live Win32]",
        report.dpi_awareness
    );
    let _ = writeln!(
        out,
        "Configured gaps      : inner={} px, outer={} px (at 96 DPI) [configured default]",
        report.configured_gaps.inner_logical_px, report.configured_gaps.outer_logical_px
    );
    if report.configured_gaps.has_reserved() {
        let _ = writeln!(
            out,
            "Configured reserved  : L={} px, T={} px, R={} px, B={} px (at 96 DPI) [configured default]",
            report.configured_gaps.reserved_left_logical_px,
            report.configured_gaps.reserved_top_logical_px,
            report.configured_gaps.reserved_right_logical_px,
            report.configured_gaps.reserved_bottom_logical_px
        );
    }
    let _ = writeln!(
        out,
        "Discovered displays  : {} [live Win32]",
        report.displays.len()
    );

    for (idx, d) in report.displays.iter().enumerate() {
        let role = if d.is_primary { "primary" } else { "secondary" };
        let hz = d
            .refresh_hz
            .map_or_else(|| "unknown".to_owned(), |v| format!("{v} Hz"));
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "Display [{idx}] {} ({role}) [live Win32]",
            d.device_name
        );
        let _ = writeln!(
            out,
            "  Friendly name      : {} [live Win32]",
            d.friendly_name
        );
        let _ = writeln!(out, "  Stable hardware ID : {} [live Win32]", d.stable_id);
        let _ = writeln!(
            out,
            "  Monitor rect (px)  : {} (L={}, T={}, R={}, B={}) [live Win32]",
            d.monitor_rect,
            d.monitor_rect.left(),
            d.monitor_rect.top(),
            d.monitor_rect.right(),
            d.monitor_rect.bottom()
        );
        let _ = writeln!(
            out,
            "  Windows work area  : {} (L={}, T={}, R={}, B={}) [live Win32]",
            d.work_rect,
            d.work_rect.left(),
            d.work_rect.top(),
            d.work_rect.right(),
            d.work_rect.bottom()
        );
        let _ = writeln!(
            out,
            "  Scale / DPI        : {}% ({}x{} DPI) [live Win32]",
            d.scale_percent, d.dpi_x, d.dpi_y
        );
        let _ = writeln!(out, "  Refresh rate       : {hz} [live Win32]");
        let _ = writeln!(
            out,
            "  Physical gaps      : inner={} px, outer={} px [derived: live DPI + configured default]",
            d.inner_gap_px, d.outer_gap_px
        );
        if report.configured_gaps.has_reserved() {
            let (l, t, r, b) = report.configured_gaps.reserved_px(d.dpi_x);
            let _ = writeln!(
                out,
                "  Reserved margins   : L={} px, T={} px, R={} px, B={} px [derived: live DPI + configured default]",
                l, t, r, b
            );
        }
        let usable_source = if report.configured_gaps.has_reserved() {
            "[derived: live work area - reserved margins - outer gap]"
        } else {
            "[derived: live work area - outer gap]"
        };
        let _ = writeln!(
            out,
            "  Usable tile area   : {} (L={}, T={}, R={}, B={}) {usable_source}",
            d.usable_rect_from_work_area,
            d.usable_rect_from_work_area.left(),
            d.usable_rect_from_work_area.top(),
            d.usable_rect_from_work_area.right(),
            d.usable_rect_from_work_area.bottom()
        );
        let _ = writeln!(
            out,
            "  Local workspaces   : {:?} [configured default: 4 persistent per display]",
            d.local_workspaces
        );
    }

    if !report.notes.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Notes:");
        for note in &report.notes {
            let _ = writeln!(out, "  - {note}");
        }
    }

    out
}

#[cfg(windows)]
fn inspect_displays_windows(gaps: GapConfig) -> Result<DisplayReport, DisplayError> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS,
        EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsExW, GetMonitorInfoW, HDC,
        HMONITOR, MONITORINFOEXW,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
        SetProcessDpiAwarenessContext,
    };
    use windows::core::{BOOL, PCWSTR};

    const MONITORINFOF_PRIMARY_FLAG: u32 = 1;
    const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x0000_0001;

    // Request Per-Monitor DPI Awareness V2 before querying display geometry.
    // Ignore errors when already set by the host or manifest.
    let dpi_ok = unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok()
    };
    let dpi_awareness = if dpi_ok {
        "Per-Monitor V2 (requested)"
    } else {
        "Per-Monitor V2 (already active or inherited)"
    }
    .to_owned();

    unsafe extern "system" fn enum_monitor_cb(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<HMONITOR>) };
        list.push(hmonitor);
        BOOL(1)
    }

    let mut handles: Vec<HMONITOR> = Vec::new();
    let enum_ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM((&mut handles as *mut Vec<HMONITOR>) as isize),
        )
    };
    if !enum_ok.as_bool() {
        return Err(DisplayError::EnumerationFailed(
            "EnumDisplayMonitors returned FALSE".to_owned(),
        ));
    }
    if handles.is_empty() {
        return Err(DisplayError::NoDisplaysFound);
    }

    let mut displays = Vec::with_capacity(handles.len());

    for hmonitor in handles {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

        let ok = unsafe { GetMonitorInfoW(hmonitor, (&mut mi.monitorInfo) as *mut _).as_bool() };
        if !ok {
            continue;
        }

        let device_name = utf16_z_to_string(&mi.szDevice);
        let is_primary = (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY_FLAG) != 0;

        let rc_mon = mi.monitorInfo.rcMonitor;
        let rc_work = mi.monitorInfo.rcWork;
        let monitor_rect = Rect::from_ltrb(rc_mon.left, rc_mon.top, rc_mon.right, rc_mon.bottom);
        let work_rect = Rect::from_ltrb(rc_work.left, rc_work.top, rc_work.right, rc_work.bottom);

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let _ = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        if dpi_x == 0 {
            dpi_x = 96;
        }
        if dpi_y == 0 {
            dpi_y = 96;
        }
        let scale_percent = ((dpi_x as u64 * 100) + 48) / 96;

        let mut devmode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let refresh_hz = unsafe {
            if EnumDisplaySettingsExW(
                PCWSTR(mi.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut devmode,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
                && devmode.dmDisplayFrequency > 1
            {
                Some(devmode.dmDisplayFrequency)
            } else {
                None
            }
        };

        let mut dd = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let (stable_id, friendly_name) = unsafe {
            if EnumDisplayDevicesW(
                PCWSTR(mi.szDevice.as_ptr()),
                0,
                &mut dd,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
            .as_bool()
            {
                let id = utf16_z_to_string(&dd.DeviceID);
                let name = utf16_z_to_string(&dd.DeviceString);
                (
                    if id.is_empty() {
                        device_name.clone()
                    } else {
                        id
                    },
                    if name.is_empty() {
                        "Unknown Display".to_owned()
                    } else {
                        name
                    },
                )
            } else {
                (device_name.clone(), "Unknown Display".to_owned())
            }
        };

        let (l, t, r, b) = gaps.reserved_px(dpi_x);
        let inner_gap_px = scale_logical_px(gaps.inner_logical_px, dpi_x);
        let outer_gap_px = scale_logical_px(gaps.outer_logical_px, dpi_x);
        let effective_work = work_rect.reserve_edges_for_gap(l, t, r, b, outer_gap_px);
        let usable_rect_from_work_area = effective_work.inset(outer_gap_px);

        displays.push(DisplayInfo {
            device_name,
            stable_id,
            friendly_name,
            is_primary,
            monitor_rect,
            work_rect,
            dpi_x,
            dpi_y,
            scale_percent: scale_percent as u32,
            refresh_hz,
            inner_gap_px,
            outer_gap_px,
            usable_rect_from_work_area,
            local_workspaces: [1, 2, 3, 4],
        });
    }

    // Deterministic left-to-right, top-to-bottom order so negative-X left monitors sort first.
    displays.sort_by(|a, b| {
        a.monitor_rect
            .x
            .cmp(&b.monitor_rect.x)
            .then_with(|| a.monitor_rect.y.cmp(&b.monitor_rect.y))
            .then_with(|| a.device_name.cmp(&b.device_name))
    });

    let notes = vec![
        "Windows rcWork reflects taskbar and registered AppBar reservations; GlazeWM's workingRect may apply additional configured workspace margins (e.g., around the Caelestia sidebar).".to_owned(),
        "No live GlazeWM WebSocket or CLI query was performed; local workspace slots 1..=4 and gaps (12/8 logical px) are labeled as configured defaults.".to_owned(),
    ];

    Ok(DisplayReport {
        dpi_awareness,
        configured_gaps: gaps,
        displays,
        notes,
    })
}

#[cfg(windows)]
fn utf16_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

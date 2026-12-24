#[cfg(windows)]
mod compatibility;
pub mod events;
pub mod hooks;
#[cfg(windows)]
pub(crate) mod launcher_border;
#[cfg(windows)]
mod previews;
#[cfg(windows)]
mod shell;

use std::fmt;

use crate::layout::Rect;
use crate::model::HandleFingerprint;
use crate::rules::WindowIdentity;

/// Converts `#RRGGBB` hex color into a Win32 `COLORREF` (`0x00BBGGRR`).
pub fn parse_hex_color_colorref(hex: &str) -> Option<u32> {
    let [r, g, b] = crate::config::parse_hex_rgb(hex)?;
    Some((u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r))
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct DiscoveredWindow {
    pub fingerprint: HandleFingerprint,
    pub identity: WindowIdentity,
    pub rect: Rect,
    pub is_minimized: bool,
    pub is_maximized: bool,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum PlatformError {
    HandleInvalidOrReused(HandleFingerprint),
    AccessDenied(isize),
    /// The app is busy. It will show or hide its window once it answers.
    NoAnswer(isize),
    ApiFailed {
        api: &'static str,
        code: i32,
    },
    UnsupportedPlatform,
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HandleInvalidOrReused(fp) => write!(
                f,
                "refused write to invalid or reused handle hwnd={:#x}/pid={}",
                fp.hwnd, fp.pid
            ),
            Self::AccessDenied(hwnd) => {
                write!(
                    f,
                    "access denied for elevated/inaccessible window {hwnd:#x}"
                )
            }
            Self::NoAnswer(hwnd) => write!(f, "window {hwnd:#x} does not answer"),
            Self::ApiFailed { api, code } => write!(f, "Win32 {api} failed (code={code:#x})"),
            Self::UnsupportedPlatform => write!(f, "Win32 backend requires Windows"),
        }
    }
}

impl std::error::Error for PlatformError {}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct CloakState {
    pub app: bool,
    pub shell: bool,
    pub inherited: bool,
}

impl CloakState {
    pub const NONE: Self = Self {
        app: false,
        shell: false,
        inherited: false,
    };

    pub fn is_uncloaked(self) -> bool {
        !self.app && !self.shell && !self.inherited
    }
}

/// A hidden window on top of the window order, and what was above it before.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct RaisedWindow {
    pub fp: HandleFingerprint,
    /// The nearest window first. Any of them can close in the meantime.
    pub above: Vec<isize>,
}

/// Platform abstraction over native Win32 window placement, cloaking, bounds queries,
/// decorations, and handle identity verification.
pub trait PlatformBackend {
    /// Returns true only if `fp.hwnd` still exists AND still belongs to `fp.pid`.
    fn is_window_valid(&self, fp: HandleFingerprint) -> bool;
    fn is_window_minimized(&self, hwnd: isize) -> bool;
    /// Native WS_VISIBLE is absent. This is independent of DWM workspace cloaking.
    fn is_window_hidden(&self, _hwnd: isize) -> bool {
        false
    }
    fn cloak_state(&self, _hwnd: isize) -> Option<CloakState> {
        Some(CloakState::NONE)
    }
    fn is_uncloaked(&self, hwnd: isize) -> bool {
        self.cloak_state(hwnd).is_some_and(CloakState::is_uncloaked)
    }
    fn owns_shell_cloak(&self, _fp: HandleFingerprint) -> bool {
        false
    }
    fn is_window_maximized(&self, hwnd: isize) -> bool;
    fn is_window_fullscreen(&self, _hwnd: isize, _monitor_rect: Rect, _work_rect: Rect) -> bool {
        false
    }
    fn extended_frame_bounds(&self, hwnd: isize) -> Option<Rect>;
    fn set_bounds(
        &mut self,
        fp: HandleFingerprint,
        target_extended: Rect,
    ) -> Result<(), PlatformError>;
    fn fixed_size(&self, _hwnd: isize) -> bool {
        false
    }
    fn minimum_size(&self, _fp: HandleFingerprint) -> Option<(i32, i32)> {
        None
    }
    fn set_float_bounds(
        &mut self,
        fp: HandleFingerprint,
        target: Rect,
    ) -> Result<(), PlatformError> {
        self.set_bounds(fp, target)
    }
    fn set_cloaked(&mut self, fp: HandleFingerprint, cloaked: bool) -> Result<(), PlatformError>;
    fn restore_visibility(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        self.set_cloaked(fp, false)
    }
    /// Puts windows this manager has cloaked above all others, where they can paint.
    /// Returns the ones that moved, from top to bottom in their old order.
    fn raise_hidden(&mut self, _windows: &[HandleFingerprint]) -> Vec<RaisedWindow> {
        Vec::new()
    }
    /// Puts them back below the windows they were under.
    fn lower_hidden(&mut self, _windows: &[RaisedWindow]) {}
    /// Whether Alt is down. Alt + Tab lists windows in their order.
    fn holds_alt(&self) -> bool {
        false
    }
    /// Whether the user looks at window previews, for example in Alt + Tab.
    fn previews_open(&self) -> bool {
        false
    }
    /// Lets Chromium windows paint although other windows cover them, or stops that.
    fn wake_covered(&mut self, _on: bool) {}
    fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError>;
    fn foreground_hwnd(&self) -> Option<isize>;

    /// Moves OS foreground to the desktop shell when switching to an empty workspace
    /// so keystrokes never target an invisible cloaked window and Windows does not
    /// fall back to an unrelated monitor.
    fn focus_desktop(&mut self) {}

    /// Applies Windows 11 DWM border color (`#RRGGBB`) and rounded corner preference.
    /// Default implementation is a no-op for mock backends.
    fn apply_decorations(
        &mut self,
        _fp: HandleFingerprint,
        _border_hex: Option<&str>,
        _rounded_corners: bool,
    ) -> Result<(), PlatformError> {
        Ok(())
    }
}

/// Native Win32 implementation using `SetWindowPos`, `DWMWA_EXTENDED_FRAME_BOUNDS`,
/// `DWMWA_CLOAK`, `DWMWA_BORDER_COLOR`, and `DWMWA_WINDOW_CORNER_PREFERENCE`, with
/// explicit handle-ownership verification before every mutation.
#[cfg(windows)]
#[derive(Default)]
pub struct Win32Backend {
    shell: Option<shell::Shell>,
    preserve_cloak_marker: bool,
    styled: std::collections::HashSet<HandleFingerprint>,
    preview_sign: Option<previews::PreviewSign>,
    /// Windows that have not answered yet, whether they were asked to show up, and when.
    unanswered: std::collections::HashMap<HandleFingerprint, (bool, std::time::Instant)>,
    /// When the current command began to wait for apps, and how long it has waited.
    waited: Option<(std::time::Instant, std::time::Duration)>,
}

/// How long a command waits for apps to hide or show their windows, all of them together.
/// Most need 1 or 2 ms.
#[cfg(windows)]
const ANSWER_TIME: std::time::Duration = std::time::Duration::from_millis(8);
/// A request waits for the app. It is not repeated before this.
#[cfg(windows)]
const ASK_AGAIN: std::time::Duration = std::time::Duration::from_secs(2);
/// Later than this, it is another command.
#[cfg(windows)]
const COMMAND_TIME: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(windows)]
impl Win32Backend {
    fn is_topmost(hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongW, WS_EX_TOPMOST};
        let style = unsafe { GetWindowLongW(HWND(hwnd as *mut _), GWL_EXSTYLE) };
        style as u32 & WS_EX_TOPMOST.0 != 0
    }

    fn reorder(hwnd: isize, after: windows::Win32::Foundation::HWND) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSENDCHANGING,
            SWP_NOSIZE, SetWindowPos,
        };
        let flags = SWP_ASYNCWINDOWPOS
            | SWP_NOACTIVATE
            | SWP_NOMOVE
            | SWP_NOOWNERZORDER
            | SWP_NOSENDCHANGING
            | SWP_NOSIZE;
        unsafe { SetWindowPos(HWND(hwnd as *mut _), Some(after), 0, 0, 0, 0, flags) }.is_ok()
    }

    /// Sorts `windows` the way they lie on screen, the lowest first.
    pub fn sort_by_depth<T>(windows: &mut [T], hwnd: impl Fn(&T) -> isize) {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
        use windows::core::BOOL;

        unsafe extern "system" fn each(hwnd: HWND, all: LPARAM) -> BOOL {
            unsafe { &mut *(all.0 as *mut Vec<isize>) }.push(hwnd.0 as isize);
            true.into()
        }
        if windows.len() < 2 {
            return;
        }
        let mut all: Vec<isize> = Vec::with_capacity(512);
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
        // One that is gone already lies below the others.
        windows.sort_by_key(|w| {
            let at = all.iter().position(|&h| h == hwnd(w));
            std::cmp::Reverse(at.unwrap_or(usize::MAX))
        });
    }

    /// `windows` from top to bottom, without those whose own dialogs are still visible.
    /// A dialog always stays above its owner, so it would come along.
    fn in_window_order(windows: &[HandleFingerprint]) -> Vec<RaisedWindow> {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GetWindow, IsWindowVisible,
        };
        use windows::core::BOOL;

        /// Enough to still find one after a few windows have closed.
        const REMEMBERED: usize = 8;
        struct Order<'a> {
            windows: &'a [HandleFingerprint],
            others: Vec<isize>,
            found: Vec<RaisedWindow>,
            owners: Vec<isize>,
        }
        unsafe extern "system" fn each(hwnd: HWND, order: LPARAM) -> BOOL {
            let order = unsafe { &mut *(order.0 as *mut Order<'_>) };
            let id = hwnd.0 as isize;
            if let Some(&fp) = order.windows.iter().find(|fp| fp.hwnd == id) {
                let above = order.others.iter().rev().take(REMEMBERED).copied();
                order.found.push(RaisedWindow {
                    fp,
                    above: above.collect(),
                });
            } else if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                if !Win32Backend::is_topmost(id) {
                    order.others.push(id);
                }
                if let Ok(owner) = unsafe { GetWindow(hwnd, GW_OWNER) }
                    && shell::cloak_state(hwnd).is_ok_and(|state| state == 0)
                {
                    order.owners.push(owner.0 as isize);
                }
            }
            true.into()
        }
        let mut order = Order {
            windows,
            others: Vec::with_capacity(64),
            found: Vec::with_capacity(windows.len()),
            owners: Vec::new(),
        };
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut order as isize)) };
        order.found.retain(|w| !order.owners.contains(&w.fp.hwnd));
        order.found
    }

    fn place_bounds(
        &mut self,
        fp: HandleFingerprint,
        target_extended: Rect,
        floating: bool,
    ) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND};
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER,
            SetWindowPos,
        };

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }

        // Compensate for invisible DWM drop-shadow borders so visible extended frame lands on target.
        let adjusted = self.frame_insets(fp.hwnd).outer_rect(target_extended);

        let mut flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING | SWP_ASYNCWINDOWPOS;
        // A fixed-size window owns its DPI conversion. Forcing its old physical
        // dimensions on every crossing can compound Windows' size adjustments.
        if floating && self.fixed_size(fp.hwnd) {
            flags |= SWP_NOSIZE;
        }
        unsafe {
            SetWindowPos(
                HWND(fp.hwnd as *mut _),
                None,
                adjusted.x,
                adjusted.y,
                adjusted.width,
                adjusted.height,
                // Apply the tile directly (Windows Terminal otherwise expands narrow columns)
                // and asynchronously so a hung/slow app thread cannot stall UI animation commits;
                // settle_queue verifies final bounds asynchronously.
                flags,
            )
        }
        .map_err(|e| {
            let code = e.code().0;
            if code == ERROR_ACCESS_DENIED.to_hresult().0 {
                PlatformError::AccessDenied(fp.hwnd)
            } else {
                PlatformError::ApiFailed {
                    api: "SetWindowPos",
                    code,
                }
            }
        })
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// A watchdog reveal may overlap an unfinished hide on the UI thread.
    pub(crate) fn for_watchdog() -> Self {
        Self {
            shell: None,
            preserve_cloak_marker: true,
            styled: Default::default(),
            preview_sign: None,
            unanswered: Default::default(),
            waited: None,
        }
    }

    /// Waits a moment for an app. Several busy apps in one command share the time.
    fn wait_for(&mut self, done: impl Fn() -> bool) -> bool {
        let begun = std::time::Instant::now();
        let (since, spent) = self
            .waited
            .filter(|(since, _)| since.elapsed() < COMMAND_TIME)
            .unwrap_or((begun, std::time::Duration::ZERO));
        let mut answered = done();
        while !answered && spent + begun.elapsed() < ANSWER_TIME {
            std::thread::sleep(std::time::Duration::from_millis(1));
            answered = done();
        }
        self.waited = Some((since, spent + begun.elapsed()));
        answered
    }

    pub fn is_revealed(&self, fp: HandleFingerprint) -> bool {
        self.is_window_valid(fp)
            && !self.is_window_hidden(fp.hwnd)
            && !self.is_window_minimized(fp.hwnd)
            && self.is_uncloaked(fp.hwnd)
    }

    pub fn current_pid(hwnd: isize) -> Option<u32> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

        let h = HWND(hwnd as *mut _);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return None;
            }
            let mut pid: u32 = 0;
            let tid = GetWindowThreadProcessId(h, Some(&mut pid));
            if tid == 0 || pid == 0 {
                None
            } else {
                Some(pid)
            }
        }
    }

    pub fn raw_window_rect(hwnd: isize) -> Option<Rect> {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let mut r = RECT::default();
        unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }.ok()?;
        Some(Rect::from_ltrb(r.left, r.top, r.right, r.bottom))
    }

    pub fn caption_hidden_by_manager(hwnd: isize) -> bool {
        compatibility::caption_hidden(windows::Win32::Foundation::HWND(hwnd as *mut _))
    }

    pub fn window_has_caption(hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW, WS_CAPTION};

        let style = unsafe { GetWindowLongW(HWND(hwnd as *mut _), GWL_STYLE) } as u32;
        (style & WS_CAPTION.0) == WS_CAPTION.0
    }

    pub fn window_at_point(x: i32, y: i32) -> Option<isize> {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint};

        let hit = unsafe { WindowFromPoint(POINT { x, y }) };
        if hit.0.is_null() {
            return None;
        }
        let root = unsafe { GetAncestor(hit, GA_ROOT) };
        let target = if root.0.is_null() { hit } else { root };
        (!target.0.is_null()).then_some(target.0 as isize)
    }

    pub fn window_title(hwnd: isize) -> Option<String> {
        use windows::Win32::Foundation::{ERROR_SUCCESS, GetLastError, HWND, SetLastError};
        use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

        let mut buf = [0u16; 512];
        unsafe { SetLastError(ERROR_SUCCESS) };
        let len = unsafe { GetWindowTextW(HWND(hwnd as *mut _), &mut buf) };
        if len < 0 || (len == 0 && unsafe { GetLastError() } != ERROR_SUCCESS) {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn process_name_from_toolhelp(pid: u32) -> Option<String> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };

        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
            loop {
                if entry.th32ProcessID == pid {
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    found = std::path::Path::new(&exe)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty());
                    break;
                }
                if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                    break;
                }
            }
        }
        let _ = unsafe { CloseHandle(snap) };
        found
    }

    pub fn reset_decorations(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DwmSetWindowAttribute,
        };

        self.restore_style(fp);
        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let h = HWND(fp.hwnd as *mut _);
        let default_color = DWMWA_COLOR_DEFAULT;
        let _ = unsafe {
            DwmSetWindowAttribute(
                h,
                DWMWA_BORDER_COLOR,
                (&default_color as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DEFAULT;
        let _ = unsafe {
            DwmSetWindowAttribute(
                h,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        };
        Ok(())
    }

    /// Inspects a single native `HWND` to gather its fingerprint, process/class/title metadata,
    /// style flags, and visible frame bounds.
    pub fn inspect_window(&self, hwnd: isize) -> Option<DiscoveredWindow> {
        use windows::Win32::Foundation::{CloseHandle, HWND};
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetWindow, GetWindowLongW,
            IsWindowVisible, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_THICKFRAME,
        };
        use windows::core::PWSTR;

        let h = HWND(hwnd as *mut _);
        let pid = Self::current_pid(hwnd)?;

        if !unsafe { IsWindowVisible(h) }.as_bool() {
            return None;
        }
        // WinEvent also reports child render surfaces that EnumWindows omits.
        let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        if style & WS_CHILD.0 != 0 {
            return None;
        }
        // Skip owned secondary windows (menus, tooltips, IME popups).
        if unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|owner| !owner.0.is_null()) {
            return None;
        }

        // Skip DWM-cloaked UWP background / other virtual desktop windows during discovery.
        if shell::cloak_state(h).is_ok_and(|state| state != 0) {
            return None;
        }

        let ex_style = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        let is_tool_window = (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0;
        let is_popup = (style & WS_POPUP.0) != 0;
        let is_resizable = (style & WS_THICKFRAME.0) != 0;

        let mut class_buf = [0u16; 256];
        let class_len = unsafe { GetClassNameW(h, &mut class_buf) } as usize;
        let class_name = String::from_utf16_lossy(&class_buf[..class_len]);

        let title = Self::window_title(hwnd).unwrap_or_default();
        if compatibility::transient_popup(style, ex_style, &class_name, &title) {
            return None;
        }

        let (process_name, process_inaccessible) = unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(proc_h) => {
                    let mut path_buf = [0u16; 512];
                    let mut len = path_buf.len() as u32;
                    let name = if QueryFullProcessImageNameW(
                        proc_h,
                        PROCESS_NAME_WIN32,
                        PWSTR(path_buf.as_mut_ptr()),
                        &mut len,
                    )
                    .is_ok()
                    {
                        let full = String::from_utf16_lossy(&path_buf[..len as usize]);
                        std::path::Path::new(&full)
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    } else {
                        Self::process_name_from_toolhelp(pid).unwrap_or_default()
                    };
                    let _ = CloseHandle(proc_h);
                    (name, false)
                }
                Err(_) => (
                    Self::process_name_from_toolhelp(pid).unwrap_or_default(),
                    true,
                ),
            }
        };

        let rect = self
            .extended_frame_bounds(hwnd)
            .or_else(|| Self::raw_window_rect(hwnd))?;
        if rect.is_empty() {
            return None;
        }

        Some(DiscoveredWindow {
            fingerprint: HandleFingerprint { hwnd, pid },
            identity: WindowIdentity {
                process_name,
                class_name,
                title,
                is_tool_window,
                is_popup,
                is_resizable,
                process_inaccessible,
            },
            rect,
            is_minimized: self.is_window_minimized(hwnd),
            is_maximized: self.is_window_maximized(hwnd),
        })
    }

    /// Read-only enumeration of all visible top-level candidate desktop windows.
    pub fn enumerate_manageable_windows(&self) -> Vec<DiscoveredWindow> {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
        use windows::core::BOOL;

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let list = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
            list.push(hwnd.0 as isize);
            BOOL(1)
        }

        let mut handles: Vec<isize> = Vec::with_capacity(64);
        let _ = unsafe {
            EnumWindows(
                Some(enum_cb),
                LPARAM((&mut handles as *mut Vec<isize>) as isize),
            )
        };

        let mut out = Vec::with_capacity(handles.len());
        for hwnd in handles {
            if let Some(info) = self.inspect_window(hwnd) {
                out.push(info);
            }
        }
        out
    }
}

#[cfg(windows)]
struct ThreadInputAttach {
    from: u32,
    to: u32,
    attached: bool,
}

#[cfg(windows)]
impl ThreadInputAttach {
    fn attach(from: u32, to: u32) -> Self {
        use windows::Win32::System::Threading::AttachThreadInput;

        let attached = from != 0
            && to != 0
            && from != to
            && unsafe { AttachThreadInput(from, to, true) }.as_bool();
        Self { from, to, attached }
    }
}

#[cfg(windows)]
impl Drop for ThreadInputAttach {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::AttachThreadInput;

        if self.attached {
            let _ = unsafe { AttachThreadInput(self.from, self.to, false) };
        }
    }
}

#[cfg(windows)]
fn activate_hwnd(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_MENU,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow,
        GetWindowThreadProcessId, SetForegroundWindow,
    };

    if unsafe { GetForegroundWindow() } == hwnd {
        return true;
    }

    let _ = unsafe { SetForegroundWindow(hwnd) };
    if unsafe { GetForegroundWindow() } == hwnd {
        return true;
    }

    let our_tid = unsafe { GetCurrentThreadId() };
    let fg_hwnd = unsafe { GetForegroundWindow() };
    let fg_tid = if fg_hwnd.0.is_null() {
        0
    } else {
        unsafe { GetWindowThreadProcessId(fg_hwnd, None) }
    };
    let target_tid = unsafe { GetWindowThreadProcessId(hwnd, None) };
    {
        let _fg_attach = ThreadInputAttach::attach(our_tid, fg_tid);
        let _target_attach = if target_tid != fg_tid {
            Some(ThreadInputAttach::attach(our_tid, target_tid))
        } else {
            None
        };
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let _ = unsafe { BringWindowToTop(hwnd) };
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
    if unsafe { GetForegroundWindow() } == hwnd {
        return true;
    }

    // Pairing VK_MENU with unassigned 0xE8 suppresses app menu-bar activation while unlocking
    // Windows' foreground lock; LLKHF_INJECTED ensures hooks.rs ignores the synthetic chord.
    const MASK_VK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
    let key = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                dwExtraInfo: 0,
                time: 0,
            },
        },
    };
    let inputs = [
        key(VK_MENU, KEYEVENTF_EXTENDEDKEY),
        key(MASK_VK, KEYBD_EVENT_FLAGS(0)),
        key(MASK_VK, KEYEVENTF_KEYUP),
        key(VK_MENU, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    let _ = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    {
        let _target_attach = ThreadInputAttach::attach(our_tid, target_tid);
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let _ = unsafe { BringWindowToTop(hwnd) };
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
    unsafe { GetForegroundWindow() == hwnd }
}

#[cfg(windows)]
impl PlatformBackend for Win32Backend {
    fn cloak_state(&self, hwnd: isize) -> Option<CloakState> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_CLOAKED_APP, DWM_CLOAKED_INHERITED, DWM_CLOAKED_SHELL,
        };

        let flags = shell::cloak_state(HWND(hwnd as *mut _)).ok()?;
        Some(CloakState {
            app: (flags & DWM_CLOAKED_APP) != 0,
            shell: (flags & DWM_CLOAKED_SHELL) != 0,
            inherited: (flags & DWM_CLOAKED_INHERITED) != 0,
        })
    }

    fn owns_shell_cloak(&self, fp: HandleFingerprint) -> bool {
        shell::owns_cloak(fp)
    }

    fn is_window_hidden(&self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        !unsafe { IsWindowVisible(HWND(hwnd as *mut _)) }.as_bool()
    }

    fn is_window_valid(&self, fp: HandleFingerprint) -> bool {
        fp.hwnd != 0 && Self::current_pid(fp.hwnd) == Some(fp.pid)
    }

    fn is_window_minimized(&self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        unsafe { IsIconic(HWND(hwnd as *mut _)).as_bool() }
    }

    fn is_window_maximized(&self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsZoomed;
        unsafe { IsZoomed(HWND(hwnd as *mut _)).as_bool() }
    }

    fn is_window_fullscreen(&self, hwnd: isize, monitor_rect: Rect, work_rect: Rect) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetClassNameW, GetWindowLongW, WS_CAPTION,
        };

        if monitor_rect.is_empty() {
            return false;
        }
        let h = HWND(hwnd as *mut _);
        let mut class_buf = [0u16; 64];
        let class_len = unsafe { GetClassNameW(h, &mut class_buf) } as usize;
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len]);
            if class_name.eq_ignore_ascii_case("Progman")
                || class_name.eq_ignore_ascii_case("WorkerW")
            {
                return false;
            }
        }
        let Some(raw) = Self::raw_window_rect(hwnd) else {
            return false;
        };
        let covers_monitor = raw.left() <= monitor_rect.left() + 2
            && raw.top() <= monitor_rect.top() + 2
            && raw.right() >= monitor_rect.right() - 2
            && raw.bottom() >= monitor_rect.bottom() - 2;
        if !covers_monitor {
            return false;
        }
        let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        let borderless = (style & WS_CAPTION.0) != WS_CAPTION.0;
        borderless || (!self.is_window_maximized(hwnd) && monitor_rect != work_rect)
    }

    fn extended_frame_bounds(&self, hwnd: isize) -> Option<Rect> {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};

        let mut r = RECT::default();
        unsafe {
            DwmGetWindowAttribute(
                HWND(hwnd as *mut _),
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut r as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
        }
        .ok()?;
        Some(Rect::from_ltrb(r.left, r.top, r.right, r.bottom))
    }

    fn set_bounds(&mut self, fp: HandleFingerprint, target: Rect) -> Result<(), PlatformError> {
        self.place_bounds(fp, target, false)
    }

    fn fixed_size(&self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW, WS_THICKFRAME};
        (unsafe { GetWindowLongW(HWND(hwnd as *mut _), GWL_STYLE) } as u32 & WS_THICKFRAME.0) == 0
    }

    fn minimum_size(&self, fp: HandleFingerprint) -> Option<(i32, i32)> {
        Win32Backend::minimum_size(self, fp)
    }

    fn set_float_bounds(
        &mut self,
        fp: HandleFingerprint,
        target: Rect,
    ) -> Result<(), PlatformError> {
        self.place_bounds(fp, target, true)
    }
    fn restore_visibility(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        // A fresh backend cannot see a queued hide from the previous process.
        // Queue the compensating show even when the window is still visible.
        if fp.pid != std::process::id()
            && self.is_window_valid(fp)
            && !self.is_window_hidden(fp.hwnd)
            && self.is_uncloaked(fp.hwnd)
        {
            let asked = (false, std::time::Instant::now());
            self.unanswered.insert(fp, asked);
        }
        // Nothing moves on screen, so every window gets its own time.
        self.waited = None;
        self.set_cloaked(fp, false)
    }

    fn set_cloaked(&mut self, fp: HandleFingerprint, cloaked: bool) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_CLOAKED_APP, DWM_CLOAKED_SHELL, DWMWA_CLOAK, DwmSetWindowAttribute,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
        };

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let hwnd = HWND(fp.hwnd as *mut _);
        let state = shell::cloak_state(hwnd)?;
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let local = fp.pid == std::process::id();
        let reveal_shell = !cloaked && shell::owns_cloak(fp);
        // An earlier request for the opposite can still be on its way.
        let asked = self.unanswered.remove(&fp);
        let changed_mind = asked.is_some_and(|(show, _)| show == cloaked);
        if let Some((show, at)) = asked
            && !changed_mind
            && visible == cloaked
            && at.elapsed() < ASK_AGAIN
        {
            self.unanswered.insert(fp, (show, at));
            return Err(PlatformError::NoAnswer(fp.hwnd));
        }
        if cloaked {
            if (!visible || state != 0) && !changed_mind {
                return Ok(());
            }
            // SWP_HIDEWINDOW can replace a live Chromium thumbnail with an app icon.
            if !local && self.set_shell_cloak(fp, true).is_ok() {
                return Ok(());
            }
        } else if reveal_shell {
            if (state & DWM_CLOAKED_SHELL) != 0 {
                self.set_shell_cloak(fp, false)?;
                if (shell::cloak_state(hwnd)? & DWM_CLOAKED_SHELL) != 0 {
                    return Err(PlatformError::AccessDenied(fp.hwnd));
                }
            }
            if !self.preserve_cloak_marker {
                shell::clear_marker(hwnd);
            }
            return Ok(());
        } else if visible
            && state == DWM_CLOAKED_SHELL
            && Self::process_name_from_toolhelp(fp.pid).is_some_and(|name| {
                [
                    "SearchHost",
                    "ShellExperienceHost",
                    "ShellHost",
                    "StartMenuExperienceHost",
                ]
                .iter()
                .any(|n| name.eq_ignore_ascii_case(n))
            })
        {
            // Earlier versions could journal an open Search or Start surface.
            // Windows owns this cloak and the HWND has no MotionWM marker.
            // Retire the obsolete record without showing a shell flyout.
            return Ok(());
        } else if state != 0 && !(local && state == DWM_CLOAKED_APP) {
            // For example, the user moved the app to a different virtual desktop.
            return Err(PlatformError::AccessDenied(fp.hwnd));
        } else if state == 0 && visible && !changed_mind {
            return Ok(());
        }

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if local {
            let val = u32::from(cloaked);
            unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAK,
                    (&val as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            }
            .map_err(|e| PlatformError::ApiFailed {
                api: "DwmSetWindowAttribute(DWMWA_CLOAK)",
                code: e.code().0,
            })?;
        } else if visible == cloaked || changed_mind {
            // Shell-less apps and windows hidden by older MotionWM builds.
            let visibility = if cloaked {
                SWP_HIDEWINDOW
            } else {
                SWP_SHOWWINDOW
            };
            unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_ASYNCWINDOWPOS
                        | SWP_NOACTIVATE
                        | SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOZORDER
                        | visibility,
                )
            }
            .map_err(|e| PlatformError::ApiFailed {
                api: "SetWindowPos(visibility)",
                code: e.code().0,
            })?;
            // A busy app must not hold up the command and every other window.
            let answered = self.wait_for(|| unsafe { IsWindowVisible(hwnd) }.as_bool() != cloaked);
            if !answered || changed_mind {
                self.unanswered
                    .retain(|&fp, _| Self::current_pid(fp.hwnd) == Some(fp.pid));
                let asked = (!cloaked, std::time::Instant::now());
                self.unanswered.insert(fp, asked);
            }
            if !answered {
                return Err(PlatformError::NoAnswer(fp.hwnd));
            }
        }
        let hidden = !unsafe { IsWindowVisible(hwnd) }.as_bool() || shell::cloak_state(hwnd)? != 0;
        if hidden != cloaked {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        Ok(())
    }

    fn raise_hidden(&mut self, windows: &[HandleFingerprint]) -> Vec<RaisedWindow> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{HWND_TOP, IsHungAppWindow};
        let mut raised = Self::in_window_order(windows);
        // The lowest one first keeps their order.
        raised.reverse();
        raised.retain(|&RaisedWindow { fp, .. }| {
            let hwnd = HWND(fp.hwnd as *mut _);
            self.is_window_valid(fp)
                && shell::owns_cloak(fp)
                && !self.is_uncloaked(fp.hwnd)
                && !Self::is_topmost(fp.hwnd)
                // It would only move once it answers again, perhaps in front of the user.
                && !unsafe { IsHungAppWindow(hwnd) }.as_bool()
                && Self::reorder(fp.hwnd, HWND_TOP)
        });
        raised.reverse();
        raised
    }

    fn lower_hidden(&mut self, windows: &[RaisedWindow]) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;
        // Windows of different apps move at different times, so none of them is placed
        // relative to another one. The lowest one first keeps their order.
        for RaisedWindow { fp, above } in windows.iter().rev() {
            // An app that made itself topmost meanwhile would lose that.
            if !self.is_window_valid(*fp) || Self::is_topmost(fp.hwnd) {
                continue;
            }
            let anchor = above.iter().find(|&&h| {
                unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool() && !Self::is_topmost(h)
            });
            if let Some(&h) = anchor {
                Self::reorder(fp.hwnd, HWND(h as *mut _));
            }
        }
    }

    fn holds_alt(&self) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
        let alt = unsafe { GetAsyncKeyState(i32::from(VK_MENU.0)) };
        alt < 0
    }

    fn previews_open(&self) -> bool {
        self.foreground_hwnd().is_some_and(previews::is_switcher)
    }

    fn wake_covered(&mut self, on: bool) {
        if on && self.preview_sign.is_none() {
            self.preview_sign = previews::PreviewSign::new();
        }
        if let Some(sign) = &self.preview_sign {
            sign.show(on);
        }
    }

    fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if !self.is_revealed(fp) {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        if activate_hwnd(HWND(fp.hwnd as *mut _)) {
            Ok(())
        } else {
            Err(PlatformError::AccessDenied(fp.hwnd))
        }
    }

    fn focus_desktop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
        let shell = unsafe { GetShellWindow() };
        if !shell.0.is_null() {
            let _ = activate_hwnd(shell);
        }
    }

    fn foreground_hwnd(&self) -> Option<isize> {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            None
        } else {
            Some(hwnd.0 as isize)
        }
    }

    fn apply_decorations(
        &mut self,
        fp: HandleFingerprint,
        border_hex: Option<&str>,
        rounded_corners: bool,
    ) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
        };

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let h = HWND(fp.hwnd as *mut _);

        let colorref = border_hex
            .and_then(parse_hex_color_colorref)
            .unwrap_or(DWMWA_COLOR_NONE);
        let _ = unsafe {
            DwmSetWindowAttribute(
                h,
                DWMWA_BORDER_COLOR,
                (&colorref as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };

        let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = if rounded_corners {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        let _ = unsafe {
            DwmSetWindowAttribute(
                h,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        };
        Ok(())
    }
}

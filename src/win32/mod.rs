pub(crate) mod backdrop;
#[cfg(windows)]
pub(crate) mod border_overlay;
#[cfg(windows)]
pub(crate) mod borders;
#[cfg(windows)]
mod compatibility;
#[cfg(windows)]
pub use compatibility::Band;
pub(crate) mod edge_window;
pub mod events;
pub mod gestures;
#[cfg(windows)]
pub(crate) mod grip;
pub mod hooks;
#[cfg(windows)]
pub(crate) mod jump_overlay;
#[cfg(windows)]
pub(crate) mod launcher_border;
#[cfg(windows)]
pub(crate) mod order;
#[cfg(windows)]
pub use order::WindowOrder;
#[cfg(windows)]
pub(crate) mod load;
#[cfg(windows)]
mod mouse;
pub(crate) mod overlay_paint;
#[cfg(windows)]
pub(crate) mod overview_window;
#[cfg(windows)]
pub(crate) mod previews;
#[cfg(windows)]
mod rights;
pub(crate) mod shadow_overlay;
#[cfg(windows)]
mod shell;
pub mod swallow;
#[cfg(windows)]
pub(crate) mod switcher_overlay;
#[cfg(windows)]
pub(crate) mod taskbar;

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

/// How the backend hides a managed window that should not be visible on screen.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum HideMode {
    /// Explorer shell cloak (`DWM_CLOAKED_SHELL`): invisible on screen, stays in taskbar & Alt+Tab.
    #[default]
    Cloak,
    /// Explorer shell cloak (for non-minimized windows) plus taskbar & Alt+Tab hiding,
    /// keeping `WS_VISIBLE` and live DWM thumbnails intact for Overview and animations.
    Hide,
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
    /// Whether this manager currently hides `fp` from the Windows taskbar and Alt+Tab.
    fn is_hidden_from_switcher(&self, _fp: HandleFingerprint) -> bool {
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
    /// Hides `fp` using `mode` (`Cloak` keeps taskbar & Alt+Tab; `Hide` removes from both).
    fn set_hidden_with_mode(
        &mut self,
        fp: HandleFingerprint,
        mode: HideMode,
    ) -> Result<(), PlatformError> {
        let _ = mode;
        self.set_cloaked(fp, true)
    }
    fn restore_visibility(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        self.set_cloaked(fp, false)
    }
    /// Restores the Windows taskbar after a session or crash left it hidden.
    fn restore_taskbar(
        &mut self,
        _record: crate::recovery::TaskbarRecovery,
    ) -> Result<(), PlatformError> {
        Ok(())
    }
    /// Restores a window's original native DWM backdrop after a crash or recovery.
    fn restore_backdrop(
        &mut self,
        _fp: HandleFingerprint,
        _record: crate::recovery::BackdropRecovery,
    ) -> Result<(), PlatformError> {
        Ok(())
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
    /// Puts a window that is always on top among the normal ones for a while. Windows raises
    /// the one that gets the keyboard, and it would go above the overlay.
    fn step_down(&mut self, _fp: HandleFingerprint) {}
    fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError>;
    /// Gives the keyboard to a window that this manager has hidden and is about to show.
    fn focus_hidden(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        self.focus_window(fp)
    }
    fn foreground_hwnd(&self) -> Option<isize>;
    /// Whether no window that the user can see has the keyboard.
    fn is_keyboard_lost(&self) -> bool {
        false
    }

    /// Moves OS foreground to the desktop shell when switching to an empty workspace
    /// so keystrokes never target an invisible cloaked window and Windows does not
    /// fall back to an unrelated monitor.
    fn focus_desktop(&mut self) {}

    /// Applies Windows 11 DWM border color (`#RRGGBB`) and corner clipping preference.
    /// Default implementation is a no-op for mock backends.
    fn apply_decorations(
        &mut self,
        _fp: HandleFingerprint,
        _border_hex: Option<&str>,
        _fade: std::time::Duration,
        _paint_dwm_border: bool,
        _corners: crate::config::WindowCornerStyle,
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
    borders: borders::Borders,
    border_overlays: border_overlay::BorderOverlays,
    shadow_overlays: shadow_overlay::ShadowOverlays,
    backdrop_overlays: backdrop::BackdropOverlays,
    backdrops: backdrop::BackdropTracker,
    recovery: Option<crate::recovery::RecoveryJournal>,
    /// Windows that have not answered yet, whether they were asked to show up, and when.
    unanswered: std::collections::HashMap<HandleFingerprint, (bool, std::time::Instant)>,
    /// In-flight off-thread `SetWindowLongW(GWL_EXSTYLE)` writes so a hung app never stalls
    /// the controller thread or spawns duplicate blocked workers.
    switcher_writes:
        std::collections::HashMap<HandleFingerprint, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// When the current command began to wait for apps, and how long it has waited.
    waited: Option<(std::time::Instant, std::time::Duration)>,
    /// How small some windows can get, for those that were asked before.
    minimum_sizes: std::collections::HashMap<HandleFingerprint, Option<(i32, i32)>>,
}

/// How long a command waits for apps to hide or show their windows, all of them together.
/// Most need 1 or 2 ms.
#[cfg(windows)]
const ANSWER_TIME: std::time::Duration = std::time::Duration::from_millis(8);
/// A request waits for the app. It is not repeated before this.
#[cfg(windows)]
const ASK_AGAIN: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a command waits for a window to tell how small it can get.
#[cfg(windows)]
const MINIMUM_SIZE_MS: u32 = 15;
/// Later than this, it is another command.
#[cfg(windows)]
const COMMAND_TIME: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(windows)]
impl Win32Backend {
    pub(crate) fn is_topmost(hwnd: isize) -> bool {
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

    /// Keeps the answer of a window about its smallest size, for the command that opens it.
    pub fn remember_minimum_size(&mut self, fp: HandleFingerprint, size: Option<(i32, i32)>) {
        self.minimum_sizes.insert(fp, size);
    }

    pub fn forget_minimum_size(&mut self, fp: HandleFingerprint) {
        self.minimum_sizes.remove(&fp);
    }

    /// `windows` from top to bottom, without those whose own dialogs are still visible.
    /// A dialog always stays above its owner, so it would come along.
    fn in_window_order(windows: &[HandleFingerprint]) -> Vec<RaisedWindow> {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GetWindow, IsWindowVisible,
        };
        use windows::core::BOOL;

        struct Order<'a> {
            windows: &'a [HandleFingerprint],
            others: Vec<isize>,
            found: Vec<RaisedWindow>,
            owners: Vec<isize>,
        }
        unsafe extern "system" fn each(hwnd: HWND, order: LPARAM) -> BOOL {
            let order = unsafe { &mut *(order.0 as *mut Order<'_>) };
            let id = hwnd.0 as isize;
            if border_overlay::is_border_overlay_hwnd(id) {
                return true.into();
            }
            if let Some(&fp) = order.windows.iter().find(|fp| fp.hwnd == id) {
                order.found.push(RaisedWindow {
                    fp,
                    above: order.others.iter().rev().copied().collect(),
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

    /// Clears `WS_MAXIMIZE` before tiling so Windows removes the hidden maximized top frame
    /// border instead of pulling it into view inside a tile. Never steals focus or reveals a
    /// hidden window, and never blocks on a hung app.
    fn unmaximize_for_tile(&self, fp: HandleFingerprint) -> bool {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongW, IsHungAppWindow, IsWindowVisible, SMTO_ABORTIFHUNG,
            SMTO_BLOCK, SMTO_ERRORONEXIT, SW_SHOWNOACTIVATE, SendMessageTimeoutW, SetWindowLongW,
            ShowWindow, ShowWindowAsync, WM_NULL, WS_MAXIMIZE,
        };

        if !self.is_window_maximized(fp.hwnd) {
            return false;
        }
        let h = HWND(fp.hwnd as *mut _);
        if !unsafe { IsWindowVisible(h) }.as_bool() {
            let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
            if style & WS_MAXIMIZE.0 != 0 {
                unsafe { SetWindowLongW(h, GWL_STYLE, (style & !WS_MAXIMIZE.0) as i32) };
            }
            return true;
        }
        let responsive = fp.pid == std::process::id()
            || (!unsafe { IsHungAppWindow(h) }.as_bool()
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
                .0 != 0);
        if responsive {
            let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        } else {
            let _ = unsafe { ShowWindowAsync(h, SW_SHOWNOACTIVATE) };
        }
        true
    }

    fn place_bounds(
        &mut self,
        fp: HandleFingerprint,
        target_extended: Rect,
        floating: bool,
    ) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND};
        use windows::Win32::UI::WindowsAndMessaging::{
            SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOSIZE,
            SWP_NOZORDER, SetWindowPos,
        };

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }

        let unmaximized = !floating && self.unmaximize_for_tile(fp);
        if unmaximized && !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }

        // Compensate for invisible DWM drop-shadow borders so visible extended frame lands on target.
        let adjusted = self.frame_insets(fp.hwnd).outer_rect(target_extended);

        let mut flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING | SWP_ASYNCWINDOWPOS;
        if unmaximized {
            flags |= SWP_FRAMECHANGED;
        }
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
        let mut backend = Self::new();
        backend.preserve_cloak_marker = true;
        backend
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

    #[cfg(windows)]
    fn set_swp_visibility(
        &mut self,
        fp: HandleFingerprint,
        hide: bool,
        changed_mind: bool,
    ) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
        };

        let hwnd = HWND(fp.hwnd as *mut _);
        let visibility = if hide { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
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
        let answered = self.wait_for(|| unsafe { IsWindowVisible(hwnd) }.as_bool() != hide);
        if !answered || changed_mind {
            self.unanswered
                .retain(|&fp, _| Self::current_pid(fp.hwnd) == Some(fp.pid));
            let asked = (!hide, std::time::Instant::now());
            self.unanswered.insert(fp, asked);
        }
        if !answered {
            return Err(PlatformError::NoAnswer(fp.hwnd));
        }
        Ok(())
    }

    #[cfg(windows)]
    fn apply_visibility(
        &mut self,
        fp: HandleFingerprint,
        cloaked: bool,
        mode: HideMode,
    ) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_CLOAKED_APP, DWM_CLOAKED_SHELL, DWMWA_CLOAK, DwmSetWindowAttribute,
        };
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let hwnd = HWND(fp.hwnd as *mut _);
        let state = shell::cloak_state(hwnd)?;
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let local = fp.pid == std::process::id();
        let owns_cloak = shell::owns_cloak(fp);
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

        if cloaked && mode == HideMode::Hide {
            if !visible {
                if changed_mind {
                    self.set_swp_visibility(fp, true, true)?;
                }
                return Ok(());
            }
            if unsafe { IsIconic(hwnd) }.as_bool() {
                if owns_cloak && (state & DWM_CLOAKED_SHELL) != 0 {
                    let had_switcher_hide = shell::owns_switcher_hide(fp);
                    if had_switcher_hide {
                        self.set_switcher_hidden(fp, false)?;
                    }
                    if self.set_shell_cloak(fp, false, had_switcher_hide).is_ok()
                        && (shell::cloak_state(hwnd).unwrap_or(state) & DWM_CLOAKED_SHELL) == 0
                    {
                        shell::clear_marker(hwnd);
                    }
                }
                return self.set_switcher_hidden(fp, true);
            }
            if !owns_cloak && state != 0 && !(local && (state & DWM_CLOAKED_APP) != 0) {
                // Already cloaked by another owner (such as a foreign virtual desktop).
                return Ok(());
            }
            if local {
                if (state & DWM_CLOAKED_APP) == 0 {
                    let val = 1u32;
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
                }
            } else if (state & DWM_CLOAKED_SHELL) == 0 {
                // If Explorer restarted while our switcher hide was active, temporarily restore
                // the original style so Explorer registers an IApplicationView we can cloak.
                let had_switcher_hide = shell::owns_switcher_hide(fp);
                if had_switcher_hide {
                    self.set_switcher_hidden(fp, false)?;
                }
                if self.set_shell_cloak(fp, true, had_switcher_hide).is_err() {
                    shell::clear_marker(hwnd);
                    // Fallback for shell-less legacy apps: SWP_HIDEWINDOW hides from switchers too.
                    self.set_swp_visibility(fp, true, changed_mind)?;
                    return Ok(());
                }
            }
            if let Err(
                err @ (PlatformError::HandleInvalidOrReused(_) | PlatformError::NoAnswer(_)),
            ) = self.set_switcher_hidden(fp, true)
            {
                return Err(err);
            }
            return Ok(());
        }

        let had_switcher_hide = shell::owns_switcher_hide(fp);
        let switcher_err = if had_switcher_hide {
            self.set_switcher_hidden(fp, false).err()
        } else {
            None
        };
        if let Some(err @ PlatformError::HandleInvalidOrReused(_)) = switcher_err {
            return Err(err);
        }
        let wait_for_view = had_switcher_hide && switcher_err.is_none();

        if cloaked {
            if state != 0 && !changed_mind {
                return match switcher_err {
                    Some(err) => Err(err),
                    None => Ok(()),
                };
            }
            // SWP_HIDEWINDOW can replace a live Chromium thumbnail with an app icon.
            if !local && self.set_shell_cloak(fp, true, wait_for_view).is_ok() {
                return match switcher_err {
                    Some(err) => Err(err),
                    None => Ok(()),
                };
            }
            // A window that was hidden through an earlier Explorer still has it.
            shell::clear_marker(hwnd);
        } else if owns_cloak {
            if (state & DWM_CLOAKED_SHELL) != 0 {
                match self.set_shell_cloak(fp, false, wait_for_view) {
                    Ok(()) => {
                        if (shell::cloak_state(hwnd)? & DWM_CLOAKED_SHELL) != 0 {
                            return Err(PlatformError::AccessDenied(fp.hwnd));
                        }
                    }
                    Err(err) => return Err(switcher_err.unwrap_or(err)),
                }
            }
            if !self.preserve_cloak_marker {
                shell::clear_marker(hwnd);
            }
            return match switcher_err {
                Some(err) => Err(err),
                None => Ok(()),
            };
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
            return match switcher_err {
                Some(err) => Err(err),
                None => Ok(()),
            };
        } else if state != 0 && !(local && state == DWM_CLOAKED_APP) {
            // For example, the user moved the app to a different virtual desktop.
            return Err(switcher_err.unwrap_or(PlatformError::AccessDenied(fp.hwnd)));
        } else if state == 0 && visible && !changed_mind {
            return match switcher_err {
                Some(err) => Err(err),
                None => Ok(()),
            };
        }

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if local {
            if cloaked || (state & DWM_CLOAKED_APP) != 0 {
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
            }
            if !cloaked && (!visible || changed_mind) {
                self.set_swp_visibility(fp, false, changed_mind)?;
            }
        } else if visible == cloaked || changed_mind {
            // Shell-less apps and windows hidden via SWP_HIDEWINDOW.
            self.set_swp_visibility(fp, cloaked, changed_mind)?;
        }
        let hidden = !unsafe { IsWindowVisible(hwnd) }.as_bool() || shell::cloak_state(hwnd)? != 0;
        if hidden != cloaked {
            return Err(switcher_err.unwrap_or(PlatformError::AccessDenied(fp.hwnd)));
        }
        match switcher_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub fn is_revealed(&self, fp: HandleFingerprint) -> bool {
        self.is_window_valid(fp)
            && !self.is_window_hidden(fp.hwnd)
            && !self.is_window_minimized(fp.hwnd)
            && self.is_uncloaked(fp.hwnd)
    }

    /// The window that Explorer draws the desktop in, or 0 while Explorer does not run.
    pub fn shell_window() -> isize {
        use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
        unsafe { GetShellWindow() }.0 as isize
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

    /// Returns `(hwnd, physical_rect)` for visible, uncloaked, non-minimized,
    /// unowned, non-dialog top-level windows belonging to verified connected bar hosts
    /// (matching both PID and process creation time while pinning handles). Read-only.
    pub fn visible_bar_windows_for_hosts(
        hosts: &[crate::compat_ws::BarHostId],
    ) -> Vec<(isize, Rect)> {
        use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT};
        use windows::Win32::Graphics::Dwm::{
            DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
        };
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongW,
            GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            WS_EX_DLGMODALFRAME,
        };
        use windows::core::BOOL;

        if hosts.is_empty() {
            return Vec::new();
        }
        struct PinnedHandle(HANDLE);
        impl Drop for PinnedHandle {
            fn drop(&mut self) {
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
        let mut pinned: Vec<PinnedHandle> = Vec::with_capacity(hosts.len());
        let mut verified_pids: Vec<u32> = Vec::with_capacity(hosts.len());
        for host in hosts {
            let Ok(handle) =
                (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, host.pid) })
            else {
                continue;
            };
            if handle.is_invalid() {
                continue;
            }
            let guard = PinnedHandle(handle);
            let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
            if unsafe { GetProcessTimes(guard.0, &mut created, &mut exit, &mut kernel, &mut user) }
                .is_err()
            {
                continue;
            }
            let creation_time =
                (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
            if creation_time == host.creation_time {
                verified_pids.push(host.pid);
                pinned.push(guard);
            }
        }
        if verified_pids.is_empty() {
            return Vec::new();
        }
        struct Ctx<'a> {
            pids: &'a [u32],
            out: Vec<(isize, Rect)>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut Ctx<'_>) };
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 || !ctx.pids.contains(&pid) {
                return BOOL(1);
            }
            // Skip owned dialogs/popups and standard modal dialogs (bars are unowned top-level windows).
            if unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|owner| !owner.0.is_null()) {
                return BOOL(1);
            }
            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            if (ex_style & WS_EX_DLGMODALFRAME.0) != 0 {
                return BOOL(1);
            }
            let mut class_buf = [0u16; 32];
            let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) } as usize;
            if class_len == 6
                && class_buf[..6]
                    == [
                        b'#' as u16,
                        b'3' as u16,
                        b'2' as u16,
                        b'7' as u16,
                        b'7' as u16,
                        b'0' as u16,
                    ]
            {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            if unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            }
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }
            let mut r = RECT::default();
            let ok = unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&mut r as *mut RECT).cast(),
                    std::mem::size_of::<RECT>() as u32,
                )
            }
            .is_ok()
                || unsafe { GetWindowRect(hwnd, &mut r) }.is_ok();
            if ok {
                let rect = Rect::from_ltrb(r.left, r.top, r.right, r.bottom);
                if !rect.is_empty() {
                    ctx.out.push((hwnd.0 as isize, rect));
                }
            }
            BOOL(1)
        }
        let mut ctx = Ctx {
            pids: &verified_pids,
            out: Vec::new(),
        };
        let _ = unsafe { EnumWindows(Some(cb), LPARAM((&mut ctx as *mut Ctx<'_>) as isize)) };
        drop(pinned);
        ctx.out
    }

    /// Where the page starts in a window of Chromium, in pixels from the top of its frame.
    /// The tabs and the toolbar of a browser are above it. Chromium keeps a window for screen
    /// readers over each page.
    pub fn page_top(hwnd: isize) -> Option<i32> {
        same_twice(|| Self::read_page_top(hwnd))
    }

    /// How many pixels at its right and its bottom edge a window keeps for its frame. Its
    /// `border` is there. Windows with a title bar of their own can leave one more pixel, like
    /// those of Chromium at a scale of 125 %, and it gets the color of the border.
    pub fn frame_edges(hwnd: isize, border: i32) -> (i32, i32) {
        // An app can draw below the border as well, and Windows keeps scroll bars outside of
        // some pages.
        let gap = |gap: i32| if gap == border + 1 { gap } else { border };
        let gaps = same_twice(|| Self::read_frame_edges(hwnd));
        gaps.map_or((border, border), |(right, bottom)| {
            (gap(right), gap(bottom))
        })
    }

    fn read_frame_edges(hwnd: isize) -> Option<(i32, i32)> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowInfo, WINDOWINFO};

        let mut info = WINDOWINFO {
            cbSize: std::mem::size_of::<WINDOWINFO>() as u32,
            ..Default::default()
        };
        let frame = Self::new().extended_frame_bounds(hwnd)?;
        unsafe { GetWindowInfo(HWND(hwnd as *mut _), &mut info) }.ok()?;
        let page = info.rcClient;
        Some((frame.right() - page.right, frame.bottom() - page.bottom))
    }

    fn read_page_top(hwnd: isize) -> Option<i32> {
        use windows::Win32::Foundation::{HWND, POINT, RECT};
        use windows::Win32::Graphics::Gdi::MapWindowPoints;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, GetClientRect, GetWindowInfo, IsWindowVisible, WINDOWINFO,
        };
        use windows::core::w;

        let parent = HWND(hwnd as *mut _);
        let mut info = WINDOWINFO {
            cbSize: std::mem::size_of::<WINDOWINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetWindowInfo(parent, &mut info) }.ok()?;
        let client_top = info.rcClient.top - info.rcWindow.top;
        let place = |page: HWND| {
            let (mut size, mut corner) = (RECT::default(), [POINT::default()]);
            unsafe {
                GetClientRect(page, &mut size).ok()?;
                MapWindowPoints(Some(page), Some(parent), &mut corner);
            }
            let area = i64::from(size.right) * i64::from(size.bottom);
            Some((area, client_top + corner[0].y))
        };
        let next = |previous: Option<HWND>| unsafe {
            FindWindowExW(
                Some(parent),
                previous,
                w!("Chrome_RenderWidgetHostHWND"),
                None,
            )
            .ok()
        };
        let pages = std::iter::successors(next(None), |page| next(Some(*page)))
            .take(16)
            .filter(|page| unsafe { IsWindowVisible(*page) }.as_bool())
            .filter_map(place);
        // A browser can have another one in a side panel.
        let (_, top) = pages.max_by_key(|&(area, _)| area)?;
        Some(top.max(0))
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

    /// The path of a program, if Windows knows it. The error means that this process may
    /// not ask.
    pub fn process_path(pid: u32) -> windows::core::Result<Option<String>> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        use windows::core::PWSTR;

        let mut path = [0u16; 512];
        let mut len = path.len() as u32;
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
            let out = PWSTR(path.as_mut_ptr());
            let asked = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, out, &mut len);
            let _ = CloseHandle(process);
            Ok(asked
                .is_ok()
                .then(|| String::from_utf16_lossy(&path[..len as usize])))
        }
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
        self.borders.forget(fp);
        self.border_overlays.remove(fp);
        self.shadow_overlays.remove(fp);
        self.backdrop_overlays.remove(fp);
        self.clear_backdrop(fp);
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

    /// A cheap first look at a window that was just made: it has a frame that can be
    /// resized or a caption, and it belongs to no other window.
    pub fn may_become_app_window(hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetWindow, GetWindowLongW, WS_CAPTION, WS_CHILD,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME,
        };
        let h = HWND(hwnd as *mut _);
        let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        let raw_ex_style = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        let ex_style = Self::current_pid(hwnd)
            .map(|pid| shell::effective_ex_style(HandleFingerprint { hwnd, pid }, raw_ex_style))
            .unwrap_or(raw_ex_style);
        style & WS_CHILD.0 == 0
            && (style & WS_THICKFRAME.0 != 0 || style & WS_CAPTION.0 == WS_CAPTION.0)
            && ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
            && !unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|owner| !owner.0.is_null())
            && Self::raw_window_rect(hwnd).is_some_and(|r| r.width > 100 && r.height > 60)
    }

    /// Lets Windows fade and zoom this window when it opens, closes or gets minimized, or
    /// stops that. To affect the opening, this has to come before the window shows.
    pub fn allow_transitions(hwnd: isize, allowed: bool) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
        };
        let disabled = windows::core::BOOL::from(!allowed);
        let _ = unsafe {
            DwmSetWindowAttribute(
                HWND(hwnd as *mut _),
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&raw const disabled).cast(),
                size_of_val(&disabled) as u32,
            )
        };
    }

    /// "Animation effects" in the settings of Windows. Many turn them off because moving things
    /// make them dizzy.
    pub fn has_animations() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut on = windows::core::BOOL(1);
        let at = Some((&raw mut on).cast());
        let _ =
            unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, at, Default::default()) };
        on.as_bool()
    }

    /// Whether Windows is currently set to Light mode (`AppsUseLightTheme == 1`, falling back
    /// to `SystemUsesLightTheme` if absent, defaulting to dark).
    pub fn is_light_theme() -> bool {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
        use windows::core::w;

        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let mut val: u32 = 0;
            let mut size = size_of::<u32>() as u32;
            let err = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    subkey,
                    name,
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&raw mut val).cast()),
                    Some(&mut size),
                )
            };
            if err.is_ok() {
                return val != 0;
            }
        }
        false
    }

    pub(crate) fn sync_border_overlays(&mut self, targets: &[border_overlay::BorderOverlayTarget]) {
        self.border_overlays.sync(targets);
    }

    pub(crate) fn clear_border_overlays_only(&mut self) {
        self.border_overlays.clear();
    }

    pub(crate) fn sync_backdrop_overlays(&mut self, targets: &[backdrop::BackdropOverlayTarget]) {
        self.backdrop_overlays.sync(targets);
    }

    pub(crate) fn clear_backdrop_overlays(&mut self) {
        self.backdrop_overlays.clear();
    }

    pub(crate) fn sync_shadow_overlays(&mut self, targets: &[shadow_overlay::ShadowOverlayTarget]) {
        let backdrops = &self.backdrop_overlays;
        self.shadow_overlays
            .sync(targets, |fp| backdrops.hwnd_for(fp).unwrap_or(fp.hwnd));
    }

    pub(crate) fn clear_shadow_overlays(&mut self) {
        self.shadow_overlays.clear();
    }

    pub(crate) fn hide_border_overlays(&mut self) {
        self.border_overlays.hide_all();
        self.backdrop_overlays.hide_all();
        self.shadow_overlays.hide_all();
    }

    pub(crate) fn clear_border_overlays(&mut self) {
        self.border_overlays.clear();
        self.backdrop_overlays.clear();
        self.shadow_overlays.clear();
    }

    pub(crate) fn remove_border_overlay(&mut self, fp: HandleFingerprint) {
        self.border_overlays.remove(fp);
        self.backdrop_overlays.remove(fp);
        self.shadow_overlays.remove(fp);
    }

    pub(crate) fn set_recovery_journal(&mut self, journal: crate::recovery::RecoveryJournal) {
        self.recovery = Some(journal);
    }

    pub(crate) fn apply_backdrop(
        &mut self,
        fp: HandleFingerprint,
        style: crate::config::BackdropStyle,
    ) {
        let valid = self.is_window_valid(fp);
        self.backdrops
            .apply(fp, style, valid, self.recovery.as_ref());
    }

    pub(crate) fn clear_backdrop(&mut self, fp: HandleFingerprint) {
        let valid = self.is_window_valid(fp);
        self.backdrops.clear_one(fp, valid, self.recovery.as_ref());
    }

    pub(crate) fn restore_backdrops(&mut self) {
        let mut tracker = std::mem::take(&mut self.backdrops);
        let recovery = self.recovery.clone();
        tracker.restore_all(|fp| self.is_window_valid(fp), recovery.as_ref());
        self.backdrops = tracker;
    }

    pub(crate) fn border_rgb(&self, fp: HandleFingerprint) -> Option<[u8; 3]> {
        self.borders.shown_rgb(fp)
    }

    /// Inspects a single native `HWND` to gather its fingerprint, process/class/title metadata,
    /// style flags, and visible frame bounds.
    pub fn inspect_window(&self, hwnd: isize) -> Option<DiscoveredWindow> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

        let h = HWND(hwnd as *mut _);
        // Skip DWM-cloaked UWP background / other virtual desktop windows during discovery.
        if !unsafe { IsWindowVisible(h) }.as_bool()
            || shell::cloak_state(h).is_ok_and(|state| state != 0)
        {
            return None;
        }
        self.describe_window(hwnd)
    }

    /// Like [`Self::inspect_window`], also for a window that is still hidden.
    pub fn describe_window(&self, hwnd: isize) -> Option<DiscoveredWindow> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetWindow, GetWindowLongW, WS_CHILD,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_THICKFRAME,
        };

        let h = HWND(hwnd as *mut _);
        let pid = Self::current_pid(hwnd)?;

        // WinEvent also reports child render surfaces that EnumWindows omits.
        let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        if style & WS_CHILD.0 != 0 {
            return None;
        }
        // Skip owned secondary windows (menus, tooltips, IME popups).
        if unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|owner| !owner.0.is_null()) {
            return None;
        }

        let raw_ex_style = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        let ex_style = shell::effective_ex_style(HandleFingerprint { hwnd, pid }, raw_ex_style);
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

        let path = Self::process_path(pid);
        let process_inaccessible = path.is_err();
        let process_name = path
            .ok()
            .flatten()
            .and_then(|path| {
                let stem = std::path::Path::new(&path).file_stem();
                stem.map(|s| s.to_string_lossy().into_owned())
            })
            .or_else(|| Self::process_name_from_toolhelp(pid))
            .unwrap_or_default();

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
                // A game can lock its process and still let its window move, so ask the window.
                out_of_reach: if process_inaccessible {
                    Self::refuses_changes(hwnd)
                } else {
                    Self::is_out_of_reach(pid)
                },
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

        // A test only sees its own windows. It must never touch those of whoever works on this PC.
        #[cfg(test)]
        handles.retain(|&hwnd| {
            use windows::Win32::System::Threading::GetCurrentThreadId;
            use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
            let owner = unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), None) };
            owner == unsafe { GetCurrentThreadId() }
        });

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
/// Reads something that changes in several steps, such as the places of a window and of its
/// page. What it says between two of them does not come twice in a row.
fn same_twice<T: PartialEq>(read: impl Fn() -> T) -> T {
    let mut last = read();
    for _ in 0..4 {
        let again = read();
        if again == last {
            break;
        }
        last = again;
    }
    last
}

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

    fn is_hidden_from_switcher(&self, fp: HandleFingerprint) -> bool {
        shell::is_switcher_hidden(fp)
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
        let known = self.minimum_sizes.get(&fp).copied();
        known.unwrap_or_else(|| self.ask_minimum_size(fp, MINIMUM_SIZE_MS))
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
            && !shell::owns_switcher_hide(fp)
        {
            let asked = (false, std::time::Instant::now());
            self.unanswered.insert(fp, asked);
        }
        // Nothing moves on screen, so every window gets its own time.
        self.waited = None;
        self.set_cloaked(fp, false)
    }

    fn restore_taskbar(
        &mut self,
        record: crate::recovery::TaskbarRecovery,
    ) -> Result<(), PlatformError> {
        taskbar::restore_taskbar(record)
    }

    fn restore_backdrop(
        &mut self,
        fp: HandleFingerprint,
        record: crate::recovery::BackdropRecovery,
    ) -> Result<(), PlatformError> {
        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let ok = backdrop::restore_backdrop_record(fp.hwnd, record);
        if ok {
            Ok(())
        } else {
            Err(PlatformError::ApiFailed {
                api: "restore_backdrop",
                code: -1,
            })
        }
    }

    fn set_cloaked(&mut self, fp: HandleFingerprint, cloaked: bool) -> Result<(), PlatformError> {
        self.apply_visibility(fp, cloaked, HideMode::Cloak)
    }

    fn set_hidden_with_mode(
        &mut self,
        fp: HandleFingerprint,
        mode: HideMode,
    ) -> Result<(), PlatformError> {
        self.apply_visibility(fp, true, mode)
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

    fn step_down(&mut self, fp: HandleFingerprint) {
        self.lower(fp);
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

    fn focus_hidden(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        use windows::Win32::Foundation::HWND;

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if self.is_window_hidden(fp.hwnd)
            || self.is_window_minimized(fp.hwnd)
            || !shell::owns_cloak(fp)
        {
            return self.focus_window(fp);
        }
        if activate_hwnd(HWND(fp.hwnd as *mut _)) {
            Ok(())
        } else {
            Err(PlatformError::AccessDenied(fp.hwnd))
        }
    }

    fn is_keyboard_lost(&self) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;

        let Some(hwnd) = self.foreground_hwnd() else {
            return true;
        };
        let owned = Self::current_pid(hwnd)
            .is_some_and(|pid| shell::owns_cloak(HandleFingerprint { hwnd, pid }));
        let mut name = [0u16; 16];
        let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut name) }.max(0) as usize;
        let name = String::from_utf16_lossy(&name[..len]);
        owned && !self.is_uncloaked(hwnd) || ["Progman", "WorkerW"].contains(&name.as_str())
    }

    fn focus_desktop(&mut self) {
        let shell = Self::shell_window();
        if shell != 0 {
            let _ = activate_hwnd(windows::Win32::Foundation::HWND(shell as *mut _));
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
        fade: std::time::Duration,
        paint_dwm_border: bool,
        corners: crate::config::WindowCornerStyle,
    ) -> Result<(), PlatformError> {
        use crate::config::WindowCornerStyle;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
            DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
        };

        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        let h = HWND(fp.hwnd as *mut _);
        self.set_border(fp, border_hex, fade, paint_dwm_border);

        let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = match corners {
            WindowCornerStyle::Square => DWMWCP_DONOTROUND,
            WindowCornerStyle::RoundSmall => DWMWCP_ROUNDSMALL,
            WindowCornerStyle::Round => DWMWCP_ROUND,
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, IsWindowVisible, MSG, PM_REMOVE,
        PeekMessageW, TranslateMessage, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZE,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::w;

    fn pump() {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            let _ = unsafe { TranslateMessage(&msg) };
            let _ = unsafe { DispatchMessageW(&msg) };
        }
    }

    #[test]
    fn tiling_clears_maximize_on_visible_and_hidden_windows_without_showing_hidden() {
        let pid = std::process::id();
        let mut backend = Win32Backend::new();

        // Hidden window with WS_MAXIMIZE clears the style bit without becoming visible.
        let hidden = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("motionwm-hidden-max"),
                WS_OVERLAPPEDWINDOW | WS_MAXIMIZE,
                30_000,
                30_000,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let hidden_fp = HandleFingerprint {
            hwnd: hidden.0 as isize,
            pid,
        };
        assert!(backend.is_window_maximized(hidden_fp.hwnd));
        assert!(!unsafe { IsWindowVisible(hidden) }.as_bool());
        backend
            .set_bounds(hidden_fp, Rect::new(30_100, 30_100, 400, 300))
            .unwrap();
        pump();
        assert!(!backend.is_window_maximized(hidden_fp.hwnd));
        assert!(!unsafe { IsWindowVisible(hidden) }.as_bool());
        let _ = unsafe { DestroyWindow(hidden) };

        // Visible maximized window is un-maximized when tiled, while floating preserves it.
        let visible = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("motionwm-visible-max"),
                WS_VISIBLE | WS_OVERLAPPEDWINDOW | WS_MAXIMIZE,
                30_000,
                30_000,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        pump();
        let visible_fp = HandleFingerprint {
            hwnd: visible.0 as isize,
            pid,
        };
        assert!(backend.is_window_maximized(visible_fp.hwnd));
        backend
            .set_float_bounds(visible_fp, Rect::new(30_050, 30_050, 350, 250))
            .unwrap();
        pump();
        assert!(
            backend.is_window_maximized(visible_fp.hwnd),
            "floating placement should not clear WS_MAXIMIZE"
        );
        backend
            .set_bounds(visible_fp, Rect::new(30_120, 30_120, 420, 320))
            .unwrap();
        pump();
        assert!(!backend.is_window_maximized(visible_fp.hwnd));
        let _ = unsafe { DestroyWindow(visible) };
    }

    #[test]
    fn hide_mode_hides_and_restores_normal_and_minimized_windows_without_unminimizing() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GetWindowLongW, MSG, PM_REMOVE,
            PeekMessageW, TranslateMessage, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_MINIMIZE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        use windows::core::w;

        let pump = || unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
            }
        };

        let pid = std::process::id();
        let mut backend = Win32Backend::new();

        let normal = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("motionwm-hide-normal"),
                WS_VISIBLE | WS_OVERLAPPEDWINDOW,
                30_000,
                30_000,
                260,
                180,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let minimized = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("motionwm-hide-min"),
                WS_VISIBLE | WS_OVERLAPPEDWINDOW | WS_MINIMIZE,
                30_000,
                30_000,
                260,
                180,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        pump();
        let normal_fp = HandleFingerprint {
            hwnd: normal.0 as isize,
            pid,
        };
        let min_fp = HandleFingerprint {
            hwnd: minimized.0 as isize,
            pid,
        };
        let orig_normal_ex = unsafe { GetWindowLongW(normal, GWL_EXSTYLE) } as u32;
        let orig_min_ex = unsafe { GetWindowLongW(minimized, GWL_EXSTYLE) } as u32;

        assert!(!backend.is_window_hidden(normal_fp.hwnd));
        assert!(!backend.is_window_hidden(min_fp.hwnd));
        assert!(backend.is_window_minimized(min_fp.hwnd));
        assert!(!backend.is_hidden_from_switcher(normal_fp));
        assert!(!backend.is_hidden_from_switcher(min_fp));

        backend
            .set_hidden_with_mode(normal_fp, HideMode::Hide)
            .unwrap();
        backend
            .set_hidden_with_mode(min_fp, HideMode::Hide)
            .unwrap();
        pump();
        assert!(
            !backend.is_window_hidden(normal_fp.hwnd),
            "HideMode::Hide must keep WS_VISIBLE so Overview DWM thumbnails stay live"
        );
        assert!(!backend.is_uncloaked(normal_fp.hwnd));
        assert!(backend.is_hidden_from_switcher(normal_fp));
        let hidden_normal_ex = unsafe { GetWindowLongW(normal, GWL_EXSTYLE) } as u32;
        assert_ne!(hidden_normal_ex & WS_EX_TOOLWINDOW.0, 0);
        assert_eq!(hidden_normal_ex & WS_EX_APPWINDOW.0, 0);
        assert_eq!(
            shell::effective_ex_style(normal_fp, hidden_normal_ex),
            orig_normal_ex
        );

        assert!(!backend.is_window_hidden(min_fp.hwnd));
        assert!(backend.is_hidden_from_switcher(min_fp));
        assert!(
            backend.is_window_minimized(min_fp.hwnd),
            "hiding a minimized window preserves WS_MINIMIZE"
        );

        // Switching Hide -> Cloak restores switcher visibility while keeping the window cloaked.
        backend
            .set_hidden_with_mode(normal_fp, HideMode::Cloak)
            .unwrap();
        pump();
        assert!(!backend.is_uncloaked(normal_fp.hwnd));
        assert!(!backend.is_hidden_from_switcher(normal_fp));
        assert_eq!(
            unsafe { GetWindowLongW(normal, GWL_EXSTYLE) } as u32,
            orig_normal_ex
        );

        // Re-hide then reveal both windows cleanly.
        backend
            .set_hidden_with_mode(normal_fp, HideMode::Hide)
            .unwrap();
        backend.set_cloaked(normal_fp, false).unwrap();
        backend.set_cloaked(min_fp, false).unwrap();
        pump();
        assert!(!backend.is_window_hidden(normal_fp.hwnd));
        assert!(backend.is_uncloaked(normal_fp.hwnd));
        assert!(!backend.is_hidden_from_switcher(normal_fp));
        assert_eq!(
            unsafe { GetWindowLongW(normal, GWL_EXSTYLE) } as u32,
            orig_normal_ex
        );
        assert!(!backend.is_window_hidden(min_fp.hwnd));
        assert!(!backend.is_hidden_from_switcher(min_fp));
        assert_eq!(
            unsafe { GetWindowLongW(minimized, GWL_EXSTYLE) } as u32,
            orig_min_ex
        );
        assert!(
            backend.is_window_minimized(min_fp.hwnd),
            "restoring visibility of a minimized window does not unminimize it"
        );

        let _ = unsafe { DestroyWindow(normal) };
        let _ = unsafe { DestroyWindow(minimized) };
    }
}

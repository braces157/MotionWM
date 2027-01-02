use crate::layout::WindowId;

const HOVER_POLL_INTERVAL_MS: u64 = 16;

/// Tracks which unfocused managed window currently receives the visual border
/// highlight on mouse hover without changing OS or WM keyboard focus.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct HoverHighlight {
    hovered: Option<WindowId>,
    last_cursor: Option<(i32, i32)>,
    last_poll_ms: Option<u64>,
}

impl HoverHighlight {
    pub fn hovered(&self) -> Option<WindowId> {
        self.hovered
    }

    pub fn highlighted(&self, focused: Option<WindowId>, enabled: bool) -> Option<WindowId> {
        if enabled {
            self.hovered.or(focused)
        } else {
            focused
        }
    }

    pub fn clear(&mut self) -> Option<WindowId> {
        self.last_cursor = None;
        self.hovered.take()
    }

    pub fn can_poll(&self, now_ms: u64) -> bool {
        self.last_poll_ms
            .is_none_or(|prev| now_ms.saturating_sub(prev) >= HOVER_POLL_INTERVAL_MS)
    }

    pub fn wait_ms(&self, now_ms: u64, idle_wait: u32) -> u32 {
        match self.last_poll_ms {
            Some(prev) => prev
                .saturating_add(HOVER_POLL_INTERVAL_MS)
                .saturating_sub(now_ms)
                .min(u64::from(idle_wait)) as u32,
            None => 0,
        }
    }

    pub fn update(
        &mut self,
        cursor: (i32, i32),
        hit: Option<WindowId>,
        focused: Option<WindowId>,
        now_ms: u64,
    ) -> Option<(Option<WindowId>, Option<WindowId>)> {
        if !self.can_poll(now_ms) || self.last_cursor == Some(cursor) {
            return None;
        }
        self.last_poll_ms = Some(now_ms);
        self.last_cursor = Some(cursor);

        let prev_highlight = self.highlighted(focused, true);
        self.hovered = hit.filter(|&id| Some(id) != focused);
        let next_highlight = self.highlighted(focused, true);
        (prev_highlight != next_highlight).then_some((prev_highlight, next_highlight))
    }
}

#[cfg(all(test, not(windows)))]
mod tests;

#[cfg(windows)]
#[path = "."]
pub mod live {
    use std::collections::HashMap;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::HoverHighlight;
    use crate::commands::ManagerCommand;
    use crate::compat_ws::{BarStateSnapshot, BarWindowMeta, CompatCommand, CompatWsServer};
    use crate::config::{MotionConfig, PreparedConfig};
    use crate::controller::{
        Controller, ControllerError, ExternalWindowEvent, FocusPolicy, MotionIntent,
    };
    use crate::displays::{DisplayInfo, detect_bar_insets, inspect_displays};
    use crate::input::{InputAction, WheelArea, broadcast_wincast_toggle_cached, cursor_position};
    use crate::ipc::{
        DEFAULT_INSTANCE_MUTEX, DEFAULT_IPC_PIPE, IpcRequest, IpcResponse, SingleInstanceGuard,
        serve_one_request,
    };
    use crate::layout::{Rect, WindowId};
    use crate::model::desktop::{Disconnected, Identity, Session};
    use crate::model::{HandleFingerprint, WindowMode, WorkspaceModel};
    use crate::recovery::{EMERGENCY_STOP_EVENT_NAME, RecoveryJournal};
    use crate::render::clock::CompositorPacer;
    use crate::render::compositor::ActiveRenderer;
    use crate::render::compositor::scene::{CutOff, Occasion};
    use crate::rules::{RuleEngine, WindowIdentity, WindowRuleAction};
    use crate::timeline::{MotionTimeline, TrackTarget, TransitionKind};
    use crate::win32::events::{
        NewWindowWatcher, SystemEvent, SystemEventWindow, WinEventWatcher, take_mouse_moved,
    };
    use crate::win32::hooks::KeyboardHookGuard;
    use crate::win32::launcher_border::LauncherBorder;
    use crate::win32::{Band, PlatformBackend, Win32Backend};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThreadId, SetPriorityClass,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{
        MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PostMessageW, PostThreadMessageW,
        QS_ALLINPUT, WM_CLOSE, WM_NULL,
    };

    mod edges;
    mod events;
    mod floats;
    mod grab;
    mod jump;
    mod openings;
    mod overview;
    mod reload;
    mod session;
    mod strips;
    mod switcher;

    use events::*;
    use overview::OverviewExit;
    use reload::*;
    pub use session::run_live_session;
    use session::*;

    #[cfg(test)]
    mod film;
    #[cfg(test)]
    mod test_session;
    #[cfg(test)]
    mod tests;

    struct ManagedMeta {
        window_id: WindowId,
        fingerprint: HandleFingerprint,
        process_creation_time: u64,
        drag_pointer: Option<(i32, i32)>,
        identity_at_open: WindowIdentity,
        float_options: Option<(bool, bool, bool)>,
        rule_effects: crate::rules::RuleEffects,
        had_caption: bool,
        bar_meta: BarWindowMeta,
    }

    impl ManagedMeta {
        fn identity(&self) -> WindowIdentity {
            WindowIdentity {
                process_name: self.bar_meta.process_name.clone(),
                class_name: self.bar_meta.class_name.clone(),
                title: self.bar_meta.title.clone(),
                ..self.identity_at_open.clone()
            }
        }
    }

    struct WindowRegistry {
        next_win_id: u32,
        by_hwnd: HashMap<isize, ManagedMeta>,
        hwnd_by_win: HashMap<WindowId, isize>,
    }

    impl WindowRegistry {
        fn new() -> Self {
            Self {
                next_win_id: 1,
                by_hwnd: HashMap::new(),
                hwnd_by_win: HashMap::new(),
            }
        }

        fn allocate(&mut self) -> WindowId {
            let id = self.next_id();
            self.next_win_id += 1;
            id
        }

        /// The number of the next new window.
        fn next_id(&self) -> WindowId {
            WindowId(self.next_win_id)
        }

        fn register(
            &mut self,
            hwnd: isize,
            window_id: WindowId,
            win: crate::win32::DiscoveredWindow,
            float_options: Option<(bool, bool, bool)>,
            rule_effects: crate::rules::RuleEffects,
        ) {
            self.hwnd_by_win.insert(window_id, hwnd);
            self.by_hwnd.insert(
                hwnd,
                ManagedMeta {
                    window_id,
                    fingerprint: win.fingerprint,
                    process_creation_time: crate::win32::swallow::process_creation_time(
                        win.fingerprint.pid,
                    ),
                    drag_pointer: None,
                    identity_at_open: win.identity.clone(),
                    float_options,
                    rule_effects,
                    had_caption: Win32Backend::window_has_caption(hwnd),
                    bar_meta: BarWindowMeta {
                        process_name: win.identity.process_name,
                        class_name: win.identity.class_name,
                        title: win.identity.title,
                    },
                },
            );
        }

        fn remove(&mut self, hwnd: isize) -> Option<ManagedMeta> {
            let meta = self.by_hwnd.remove(&hwnd)?;
            self.hwnd_by_win.remove(&meta.window_id);
            Some(meta)
        }

        fn get(&self, id: WindowId) -> Option<&ManagedMeta> {
            self.by_hwnd.get(self.hwnd_by_win.get(&id)?)
        }
    }

    #[derive(Default)]
    struct FocusTracker {
        last_foreground: Option<isize>,
        foreground_elevated: bool,
        launcher: Option<LauncherFocus>,
        pending: Option<PendingFocus>,
        decorations: PendingDecorations,
        due: Vec<WindowId>,
        hover: HoverHighlight,
        hover_dirty: bool,
    }

    #[derive(Default)]
    struct DesktopState {
        displays: Vec<DisplayInfo>,
        /// Verified host identities (PID + creation time) of connected external bars
        /// seen at the last display check.
        connected_bar_hosts: Vec<crate::compat_ws::BarHostId>,
        /// Top-level HWNDs observed on connected external bars so hide/destroy/minimize
        /// events can schedule a rescan even when the HWND's PID is no longer queryable.
        tracked_bar_hwnds: Vec<isize>,
        disconnected: Disconnected,
        refresh_at: Option<u64>,
        /// When Windows last told that something about the displays has changed.
        noticed_ms: u64,
        /// The window that Explorer draws the desktop in.
        shell: isize,
        /// When Explorer has quit or started, while that is not long ago.
        shell_changed_ms: Option<u64>,
        /// Since when there is room that windows do not use yet.
        free_since_ms: Option<u64>,
        /// Bypasses the bar-leaving delay right after MotionWM hides or restores the taskbar.
        taskbar_changed_until_ms: Option<u64>,
        placement_pending: bool,
        /// How often the renderer that the user wants may still be tried again.
        renderer_tries: u32,
        pending_reload: Option<PendingReload>,
    }

    struct Activity {
        workspace_keys_applied: u64,
        last_wm_tick: u64,
        last_wm_command_tick: u64,
        last_input: u32,
        last_key_seq: u64,
        consumed_enter_seq: u64,
        command_key_seq: u64,
        /// The keys that apps had received when the last command ran.
        keys_before_command: u64,
        /// The user has clicked or typed since that command.
        took_over: bool,
        /// A click on a bar can start a command. The button is still down then, and that
        /// is no click into an app.
        mouse_was_down: bool,
        /// Pictures that may still be taken before the command key is released.
        looks_left: u32,
        looked_at: Instant,
        cursor: Option<(i32, i32)>,
        title_foreground: Option<isize>,
    }

    struct Bars {
        server: Option<CompatWsServer>,
        child: Option<std::process::Child>,
        binding_mode: ((bool, Option<usize>), Option<String>),
    }

    struct LiveSession {
        bars: Bars,
        windows: WindowRegistry,
        focus: FocusTracker,
        activity: Activity,
        pending_hides: PendingHides,
        pending_scratchpads: Vec<(String, u64)>,
        openings: openings::Openings,
        floats: floats::Floats,
        edge_drag: Option<edges::EdgeDrag>,
        /// The window that follows the mouse.
        carried: Option<grab::Carried>,
        /// For which state of the desktop the mouse knows its windows.
        offered: (u64, usize),
        /// Where the wheel does something while Left Win is down.
        wheel_areas: Vec<WheelArea>,
        overview: overview::Overview,
        jump: jump::JumpRuntime,
        switcher: switcher::SwitcherRuntime,
        gestures_guard: Option<crate::win32::gestures::TouchpadGestureGuard>,
        gesture_tx: Sender<crate::config::GestureTrigger>,
        gesture_bindings: HashMap<crate::config::GestureTrigger, crate::input::KeyboardInput>,
        input_tx: Sender<crate::input::KeyboardInput>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
        last_settle_poll: Instant,
        wincast_message: Option<(String, u32)>,
        pacer: CompositorPacer,
        renderer: ActiveRenderer,
        origin: Instant,
        desktop: DesktopState,
        taskbar: crate::win32::taskbar::TaskbarGuard,
        shutdown_flag: Arc<AtomicBool>,
        controller: Controller<Win32Backend>,
        config: Arc<MotionConfig>,
        config_path: Option<PathBuf>,
        rules: RuleEngine,
    }

    struct Inbox {
        input: Receiver<crate::input::KeyboardInput>,
        bar: Receiver<CompatCommand>,
        system: Receiver<SystemEvent>,
        ipc: Receiver<IpcCommand>,
        ticks: Receiver<()>,
        gestures: Receiver<crate::config::GestureTrigger>,
    }

    // Grace window after a manager-initiated focus change so stale OS foreground
    // events from cloaked windows or another monitor cannot hijack focus back.
    const FOCUS_GRACE_MS: u64 = 160;
    const FOCUS_RETRY_MS: u64 = 25;

    fn wincast_pid() -> Option<u32> {
        let receiver = crate::input::wincast_receiver().ok()?;
        Win32Backend::current_pid(receiver.0 as isize)
    }

    // Electron may reset its DWM border for a compositor frame on both
    // activation and deactivation. Cover only that outline, never the client.
    struct LauncherFocus {
        border: LauncherBorder,
        owner: HandleFingerprint,
        bounds: Rect,
        corners: crate::config::WindowCornerStyle,
        launcher_pid: u32,
        // No expiry while Wincast has focus. Bound both failed opens and returns.
        expires_ms: Option<u64>,
    }

    impl LauncherFocus {
        fn begin(
            controller: &Controller<Win32Backend>,
            meta: &ManagedMeta,
            config: &MotionConfig,
            launcher_pid: u32,
            now_ms: u64,
        ) -> Option<Self> {
            let owner = meta.fingerprint;
            if controller.model().is_paused()
                || config.appearance.border_width > 0
                || meta.rule_effects.no_border
                || controller.model().is_fake_fullscreen(meta.window_id)
                || controller.model().focused_window() != Some(meta.window_id)
                || !controller.backend().is_revealed(owner)
            {
                return None;
            }
            let bounds = controller.backend().extended_frame_bounds(owner.hwnd)?;
            let stacked = controller.model().tab_members(meta.window_id).len() > 1;
            let hex = config.appearance.active_border_hex(true, stacked)?;
            let color = crate::win32::parse_hex_color_colorref(hex)?;
            let corners = config.appearance.effective_window_corner_style();
            let border = LauncherBorder::show(owner.hwnd, bounds, color, corners)?;
            Some(Self {
                border,
                owner,
                bounds,
                corners,
                launcher_pid,
                expires_ms: Some(now_ms.saturating_add(FOCUS_GRACE_MS)),
            })
        }

        fn refresh(
            &mut self,
            controller: &Controller<Win32Backend>,
            windows: &WindowRegistry,
            config: &MotionConfig,
        ) -> bool {
            if controller.model().is_paused() || config.appearance.border_width > 0 {
                return false;
            }
            let Some(meta) = windows.by_hwnd.get(&self.owner.hwnd) else {
                return false;
            };
            if meta.rule_effects.no_border || controller.model().is_fake_fullscreen(meta.window_id)
            {
                return false;
            }
            let stacked = controller.model().tab_members(meta.window_id).len() > 1;
            let Some(hex) = config.appearance.active_border_hex(true, stacked) else {
                return false;
            };
            let Some(color) = crate::win32::parse_hex_color_colorref(hex) else {
                return false;
            };
            let corners = config.appearance.effective_window_corner_style();
            if self.corners == corners {
                self.border.set_color(color);
                return true;
            }
            let Some(border) = LauncherBorder::show(self.owner.hwnd, self.bounds, color, corners)
            else {
                return false;
            };
            self.border = border;
            self.corners = corners;
            if let Some(fg) = controller.backend().foreground_hwnd()
                && Win32Backend::current_pid(fg) == Some(self.launcher_pid)
            {
                let _ = self.border.below_launcher(fg);
            }
            true
        }

        fn keep(&mut self, backend: &Win32Backend, foreground: Option<isize>, now_ms: u64) -> bool {
            if !backend.is_revealed(self.owner)
                || backend.extended_frame_bounds(self.owner.hwnd) != Some(self.bounds)
            {
                return false;
            }
            if let Some(hwnd) = foreground
                && Win32Backend::current_pid(hwnd) == Some(self.launcher_pid)
            {
                if self.expires_ms.is_some() && !self.border.below_launcher(hwnd) {
                    return false;
                }
                self.expires_ms = None;
            } else if foreground.is_some() && foreground != Some(self.owner.hwnd) {
                return false;
            } else if self.expires_ms.is_none() {
                // Activation raises the owner in the Z order. Keep the outline
                // above it until the 35 and 110 ms decoration passes have run.
                if !self.border.cover_return() {
                    return false;
                }
                self.expires_ms = Some(now_ms.saturating_add(FOCUS_GRACE_MS));
            }
            self.expires_ms.is_none_or(|deadline| now_ms < deadline)
        }
    }

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    enum FocusPollAction {
        IgnoreStale,
        Retry,
        Resolved,
        Expired,
    }

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    struct PendingFocus {
        expected_hwnd: Option<isize>,
        expected_window: Option<WindowId>,
        started_ms: u64,
        until_ms: u64,
        retried: bool,
    }

    impl PendingFocus {
        fn new(
            expected_hwnd: Option<isize>,
            expected_window: Option<WindowId>,
            now_ms: u64,
        ) -> Self {
            Self {
                expected_hwnd,
                expected_window,
                started_ms: now_ms,
                until_ms: now_ms.saturating_add(FOCUS_GRACE_MS),
                retried: false,
            }
        }

        fn poll(
            &mut self,
            observed_hwnd: Option<isize>,
            now_ms: u64,
            user_mouse_pressed: bool,
        ) -> FocusPollAction {
            if user_mouse_pressed {
                return FocusPollAction::Expired;
            }
            if self.expected_hwnd.is_some() && observed_hwnd == self.expected_hwnd {
                return FocusPollAction::Resolved;
            }
            if self.expected_hwnd.is_none() && observed_hwnd.is_none() {
                return FocusPollAction::Resolved;
            }
            if now_ms >= self.until_ms {
                return FocusPollAction::Expired;
            }
            if !self.retried && now_ms >= self.started_ms.saturating_add(FOCUS_RETRY_MS) {
                self.retried = true;
                return FocusPollAction::Retry;
            }
            FocusPollAction::IgnoreStale
        }
    }

    // Electron/Chromium coding apps (VS Code, Antigravity, Cursor, etc.) can
    // overwrite DWMWA_BORDER_COLOR asynchronously on WM_ACTIVATE or focus IPC
    // after MotionWM's immediate decoration pass. Re-assert borders on a short
    // bounded schedule, then return to zero idle wakeups.
    const DECORATION_REASSERT_DELAYS_MS: [u64; 4] = [35, 110, 260, 450];

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    struct DecorationSchedule {
        origin_ms: u64,
        next_step: usize,
    }

    #[derive(Default)]
    struct PendingDecorations(HashMap<WindowId, DecorationSchedule>);

    impl PendingDecorations {
        fn schedule(&mut self, window: WindowId, now_ms: u64) {
            self.0.insert(
                window,
                DecorationSchedule {
                    origin_ms: now_ms,
                    next_step: 0,
                },
            );
        }

        fn remove(&mut self, window: WindowId) {
            self.0.remove(&window);
        }

        fn drain_due(&mut self, now_ms: u64, out: &mut Vec<WindowId>) {
            out.clear();
            self.0.retain(|&window, sched| {
                let mut due = false;
                while let Some(&delay) = DECORATION_REASSERT_DELAYS_MS.get(sched.next_step) {
                    if now_ms >= sched.origin_ms.saturating_add(delay) {
                        sched.next_step += 1;
                        due = true;
                    } else {
                        break;
                    }
                }
                if due {
                    out.push(window);
                }
                sched.next_step < DECORATION_REASSERT_DELAYS_MS.len()
            });
        }

        fn wait_ms(&self, now_ms: u64, idle_wait: u32) -> u32 {
            self.0
                .values()
                .filter_map(|sched| {
                    DECORATION_REASSERT_DELAYS_MS
                        .get(sched.next_step)
                        .map(|&delay| sched.origin_ms.saturating_add(delay).saturating_sub(now_ms))
                })
                .min()
                .unwrap_or(u64::MAX)
                .min(u64::from(idle_wait)) as u32
        }
    }

    impl LiveSession {
        fn note_foreground_uipi(&mut self, hwnd: Option<isize>) {
            let elevated = hwnd
                .and_then(Win32Backend::current_pid)
                .is_some_and(Win32Backend::is_out_of_reach);
            if elevated || self.focus.foreground_elevated {
                KeyboardHookGuard::reconcile_uipi();
            }
            self.focus.foreground_elevated = elevated;
        }

        fn set_last_foreground(&mut self, hwnd: Option<isize>) {
            if hwnd != self.focus.last_foreground {
                self.note_foreground_uipi(hwnd);
                self.focus.last_foreground = hwnd;
            }
        }

        pub(super) fn is_unmanaged_foreground(&self, foreground: Option<isize>) -> bool {
            let Some(hwnd) = foreground else {
                return false;
            };
            !self.controller.backend().is_keyboard_lost()
                && Win32Backend::current_pid(hwnd).is_some()
                && !self.windows.by_hwnd.contains_key(&hwnd)
                && !crate::win32::taskbar::is_taskbar_window(hwnd)
                && !self.overview.is_last_unmanaged(hwnd)
        }

        fn sync_foreground(&mut self, now_ns: u64) -> Option<isize> {
            let now_ms = now_ns / 1_000_000;
            // Alt+Tab can reveal a shell-cloaked HWND before the workspace changes.
            // Ignore stale foreground handles during our own focus transition grace window.
            let mut foreground = self.controller.backend().foreground_hwnd();
            if self.overview.is_open() {
                let pre_reap_last_fg = self.focus.last_foreground;
                let mut closed_any = false;
                while let Some(closing_hwnd) = self.overview_closed_focused_hwnd() {
                    self.unmanage_window(closing_hwnd, false, now_ns);
                    closed_any = true;
                }
                if closed_any {
                    foreground = self.controller.backend().foreground_hwnd();
                    if foreground != pre_reap_last_fg && self.is_unmanaged_foreground(foreground) {
                        self.make_way_for(foreground);
                        if !self.overview.is_open() {
                            self.focus.pending = None;
                        }
                    }
                }
            }
            if foreground != self.focus.last_foreground {
                self.note_foreground_uipi(foreground);
                self.check_floats(now_ms);
            }
            // Wincast may also be opened by its own shortcut or tray icon.
            if foreground != self.focus.last_foreground
                && let Some(hwnd) = foreground
                && !self.windows.by_hwnd.contains_key(&hwnd)
                && let Some(pid) = wincast_pid()
                && Win32Backend::current_pid(hwnd) == Some(pid)
            {
                self.focus.pending = None;
                if self.focus.launcher.is_none()
                    && let Some(meta) = self
                        .focus
                        .last_foreground
                        .and_then(|h| self.windows.by_hwnd.get(&h))
                {
                    self.focus.launcher =
                        LauncherFocus::begin(&self.controller, meta, &self.config, pid, now_ms);
                }
            }
            if let Some(guard) = &mut self.focus.launcher
                && !guard.keep(self.controller.backend(), foreground, now_ms)
            {
                self.focus.launcher = None;
            }
            let run_os_focus_sync = if let Some(mut pf) = self.focus.pending {
                match pf.poll(foreground, now_ms, mouse_pressed()) {
                    FocusPollAction::Resolved => {
                        self.focus.pending = None;
                        if let Some(id) = pf.expected_window {
                            let highlighted = self.focus.hover.highlighted(
                                self.controller.model().focused_window(),
                                self.config.appearance.hover_highlight_active(),
                            );
                            if let Some(meta) = self.windows.get(id) {
                                decorate(&mut self.controller, meta, highlighted, &self.config);
                            }
                            self.focus.decorations.schedule(id, now_ms);
                        }
                        self.focus.last_foreground = foreground;
                        false
                    }
                    FocusPollAction::Retry => {
                        self.focus.pending = Some(pf);
                        if let Some(id) = pf.expected_window {
                            if self.controller.model().focused_window() == Some(id) {
                                let _ = self.controller.request_focus(id, now_ms);
                                self.check_floats(now_ms);
                                let highlighted = self.focus.hover.highlighted(
                                    self.controller.model().focused_window(),
                                    self.config.appearance.hover_highlight_active(),
                                );
                                if let Some(meta) = self.windows.get(id) {
                                    decorate(&mut self.controller, meta, highlighted, &self.config);
                                }
                                self.focus.decorations.schedule(id, now_ms);
                            }
                        } else if self.controller.model().focused_window().is_none() {
                            self.controller.backend_mut().focus_desktop();
                        }
                        let current_fg = self.controller.backend().foreground_hwnd();
                        self.set_last_foreground(current_fg);
                        false
                    }
                    FocusPollAction::IgnoreStale => {
                        self.focus.pending = Some(pf);
                        self.focus.last_foreground = foreground;
                        false
                    }
                    FocusPollAction::Expired => {
                        self.focus.pending = None;
                        true
                    }
                }
            } else {
                true
            };
            if run_os_focus_sync {
                if let Some(hwnd) = foreground
                    && let Some(meta) = self.windows.by_hwnd.get(&hwnd)
                    && !self.controller.model().is_paused()
                    && self.controller.model().focused_window() != Some(meta.window_id)
                    && (foreground != self.focus.last_foreground
                        || self.controller.recovery().contains(meta.fingerprint))
                    && self.controller.backend().is_revealed(meta.fingerprint)
                {
                    if self.overview.is_open() && self.overview.is_closing_grace_active() {
                        // A window in overview just closed or is mid-teardown; defer without
                        // overwriting `last_foreground` so genuine external activations
                        // (e.g. Alt+Tab) or unresolved handoffs reconcile once grace ends.
                    } else {
                        let window = meta.window_id;
                        if mouse_pressed() {
                            self.hold_strip_of(window);
                        }
                        self.execute_and_animate(ManagerCommand::FocusWindow { window }, now_ns);
                        self.leave_overview_for(OverviewExit::Yield);
                    }
                } else {
                    let deferred_managed_handoff = self.overview.is_open()
                        && self.overview.is_closing_grace_active()
                        && foreground
                            .and_then(|hwnd| self.windows.by_hwnd.get(&hwnd))
                            .is_some_and(|meta| {
                                self.controller.model().focused_window() != Some(meta.window_id)
                            });
                    if foreground != self.focus.last_foreground {
                        self.make_way_for(foreground);
                    }
                    // Returning from an unmanaged window (Taskbar, Wincast, popup)
                    // or blurring to one does not change model.focused_window(),
                    // but Electron/coding apps still reset DWMWA_BORDER_COLOR on
                    // WM_ACTIVATE. Re-apply and schedule bounded re-assertion.
                    if foreground != self.focus.last_foreground
                        && !self.controller.model().is_paused()
                    {
                        self.clear_hover_highlight(now_ms);
                        let highlighted = self.focus.hover.highlighted(
                            self.controller.model().focused_window(),
                            self.config.appearance.hover_highlight_active(),
                        );
                        for maybe_hwnd in [self.focus.last_foreground, foreground] {
                            if let Some(hwnd) = maybe_hwnd
                                && let Some(meta) = self.windows.by_hwnd.get(&hwnd)
                                && self.controller.backend().is_revealed(meta.fingerprint)
                            {
                                decorate(&mut self.controller, meta, highlighted, &self.config);
                                self.focus.decorations.schedule(meta.window_id, now_ms);
                            }
                        }
                        self.sync_border_overlays();
                    }
                    if !deferred_managed_handoff {
                        self.focus.last_foreground = foreground;
                    }
                }
            }

            foreground
        }

        fn pointer_enabled(&self) -> bool {
            self.config.appearance.hover_highlight_active()
                || self.config.layout.focus_follows_cursor
        }

        fn can_poll_pointer(&self) -> bool {
            self.pointer_enabled()
                && !self.controller.model().is_paused()
                && self.controller.model().dragging_window().is_none()
                && self.edge_drag.is_none()
                && !self.renderer.is_visible()
                && self.focus.launcher.is_none()
                && (!self.config.layout.focus_follows_cursor || self.focus.pending.is_none())
        }

        fn pointer(&mut self, foreground: Option<isize>, now_ns: u64) -> bool {
            let now_ms = now_ns / 1_000_000;
            let mouse_moved = take_mouse_moved();
            self.focus.hover_dirty =
                self.pointer_enabled() && (self.focus.hover_dirty || mouse_moved);
            if !self.focus.hover_dirty
                || !self.can_poll_pointer()
                || !self.focus.hover.can_poll(now_ms)
            {
                return mouse_moved;
            }
            self.focus.hover_dirty = false;
            let fg_allows_hover = foreground.is_none_or(|fg| {
                self.windows.by_hwnd.contains_key(&fg)
                    || !is_managed_window_fullscreen(
                        &self.controller,
                        fg,
                        self.controller.model().focused_monitor(),
                    )
            });
            if !fg_allows_hover {
                return mouse_moved;
            }
            let Some(cursor) = cursor_position() else {
                return mouse_moved;
            };
            let hit = Win32Backend::window_at_point(cursor.0, cursor.1)
                .and_then(|hwnd| self.windows.by_hwnd.get(&hwnd))
                .filter(|meta| {
                    self.controller.backend().is_revealed(meta.fingerprint)
                        && !matches!(
                            self.controller
                                .model()
                                .window(meta.window_id)
                                .map(|w| w.mode),
                            Some(WindowMode::NativeFullscreen { .. })
                        )
                })
                .map(|meta| meta.window_id);
            let focused = self.controller.model().focused_window();
            let changed = self.focus.hover.update(cursor, hit, focused, now_ms);
            if self.config.layout.focus_follows_cursor
                && let Some(window) = hit
                && Some(window) != focused
                && changed.is_some()
                && !mouse_pressed()
                && self.controller.model().window(window).is_some_and(|w| {
                    self.controller.model().active_workspace(w.monitor) == Some(w.workspace)
                })
                // The strip would run away below the pointer.
                && !self.controller.model().is_cut_off(window)
            {
                self.execute_and_animate(ManagerCommand::FocusWindow { window }, now_ns);
            } else if self.config.appearance.hover_highlight_active()
                && let Some((old_hi, new_hi)) = changed
            {
                for id in [old_hi, new_hi].into_iter().flatten() {
                    if let Some(meta) = self.windows.get(id) {
                        decorate(&mut self.controller, meta, new_hi, &self.config);
                        self.focus.decorations.schedule(id, now_ms);
                    }
                }
                self.sync_border_overlays();
            }

            mouse_moved
        }

        fn clear_hover_highlight(&mut self, now_ms: u64) {
            if let Some(prev_hovered) = self.focus.hover.clear() {
                let focused = self.controller.model().focused_window();
                let highlighted = self
                    .focus
                    .hover
                    .highlighted(focused, self.config.appearance.hover_highlight_active());
                for id in [Some(prev_hovered), focused].into_iter().flatten() {
                    if let Some(meta) = self.windows.get(id) {
                        decorate(&mut self.controller, meta, highlighted, &self.config);
                        self.focus.decorations.schedule(id, now_ms);
                    }
                }
                self.sync_border_overlays();
            }
        }

        pub(super) fn refresh_launcher_border(&mut self) {
            if let Some(launcher) = self.focus.launcher.as_mut()
                && !launcher.refresh(&self.controller, &self.windows, &self.config)
            {
                self.focus.launcher = None;
            }
        }

        pub(super) fn sync_border_overlays(&mut self) {
            let appearance = &self.config.appearance;
            let want_borders = appearance.has_any_border() && appearance.border_width > 0;
            let want_shadows = appearance.shadows_enabled
                && (appearance.focused_shadow_opacity > 0
                    || appearance.unfocused_shadow_opacity > 0);
            let want_backdrops = appearance.backdrop != crate::config::BackdropStyle::None
                || self.windows.by_hwnd.values().any(|m| {
                    m.rule_effects
                        .backdrop
                        .is_some_and(|b| b != crate::config::BackdropStyle::None)
                });
            if !want_borders && !want_shadows && !want_backdrops {
                self.controller.backend_mut().clear_border_overlays();
                return;
            }
            if !want_borders {
                self.controller.backend_mut().clear_border_overlays_only();
            }
            if !want_backdrops {
                self.controller.backend_mut().clear_backdrop_overlays();
            }
            if !want_shadows {
                self.controller.backend_mut().clear_shadow_overlays();
            }
            if self.controller.model().is_paused()
                || self.renderer.is_actively_visible()
                || self.overview.is_shown()
                || self.edge_drag.is_some()
            {
                self.controller.backend_mut().hide_border_overlays();
                return;
            }
            let model = self.controller.model();
            let dragging = model.dragging_window();
            let focused_win = model.focused_window();
            let highlighted = self
                .focus
                .hover
                .highlighted(focused_win, appearance.hover_highlight_active());
            let mut placements = Vec::with_capacity(16);
            model.collect_visible_placements(&mut placements);

            let width_logical_px = appearance.border_width;
            let radius_logical_px = appearance.effective_border_radius_logical_px();
            let corners = appearance.effective_window_corner_style();
            let dark_theme = !appearance.windows_light_theme;
            let focused_shadow_rgb =
                crate::config::parse_hex_rgb(&appearance.focused_shadow_hex).unwrap_or([0, 0, 0]);
            let unfocused_shadow_rgb =
                crate::config::parse_hex_rgb(&appearance.unfocused_shadow_hex).unwrap_or([0, 0, 0]);
            let mut border_targets =
                Vec::with_capacity(if want_borders { placements.len() } else { 0 });
            let mut backdrop_targets =
                Vec::with_capacity(if want_backdrops { placements.len() } else { 0 });
            let mut shadow_targets =
                Vec::with_capacity(if want_shadows { placements.len() } else { 0 });
            for p in placements {
                if dragging == Some(p.window) {
                    continue;
                }
                let Some(managed) = model.window(p.window) else {
                    continue;
                };
                let is_to_edges =
                    matches!(managed.mode, WindowMode::Fullscreen { to_edges: true, .. });
                if matches!(
                    managed.mode,
                    WindowMode::NativeFullscreen { .. }
                        | WindowMode::Fullscreen {
                            to_edges: false,
                            ..
                        }
                        | WindowMode::Minimized { .. }
                ) {
                    continue;
                }
                let Some(meta) = self.windows.get(p.window) else {
                    continue;
                };
                let fp = meta.fingerprint;
                if !self.controller.backend().is_revealed(fp) {
                    continue;
                }
                let bounds = self
                    .controller
                    .backend()
                    .extended_frame_bounds(fp.hwnd)
                    .filter(|r| !r.is_empty())
                    .unwrap_or(p.rect);
                let is_focused = focused_win == Some(p.window);
                let is_fake_fs = model.is_fake_fullscreen(p.window);
                if want_borders && !is_to_edges && !is_fake_fs && !meta.rule_effects.no_border {
                    let stacked = model.tab_members(p.window).len() > 1;
                    let is_highlighted = highlighted == Some(p.window);
                    let rgb = appearance
                        .active_border_hex(is_highlighted, stacked)
                        .and_then(crate::config::parse_hex_rgb)
                        .map(|fallback| {
                            self.controller.backend().border_rgb(fp).unwrap_or(fallback)
                        });
                    if let Some(rgb) = rgb {
                        border_targets.push(crate::win32::border_overlay::BorderOverlayTarget {
                            fp,
                            bounds,
                            rgb,
                            width_logical_px,
                            radius_logical_px,
                        });
                    }
                }
                if want_backdrops && !is_fake_fs {
                    let effective_backdrop =
                        meta.rule_effects.backdrop.unwrap_or(appearance.backdrop);
                    // Use actual applied window opacity so app-owned translucent windows get blur
                    // even at configured 100%, while apps that stay opaque incur zero overlay cost.
                    if effective_backdrop != crate::config::BackdropStyle::None
                        && Win32Backend::opacity(fp.hwnd) < u8::MAX
                    {
                        backdrop_targets.push(crate::win32::backdrop::BackdropOverlayTarget {
                            fp,
                            bounds,
                            style: effective_backdrop,
                            corners,
                            dark_theme,
                        });
                    }
                }
                if want_shadows
                    && !is_to_edges
                    && !is_fake_fs
                    && !meta.rule_effects.no_shadow
                    && !rect_covers_display(model, p.rect, p.monitor)
                {
                    let (rgb, opacity) = if is_focused {
                        (focused_shadow_rgb, appearance.focused_shadow_opacity)
                    } else {
                        (unfocused_shadow_rgb, appearance.unfocused_shadow_opacity)
                    };
                    if opacity > 0 {
                        shadow_targets.push(crate::win32::shadow_overlay::ShadowOverlayTarget {
                            fp,
                            bounds,
                            rgb,
                            opacity,
                            radius_logical_px: appearance.shadow_radius,
                            offset_x_logical_px: appearance.shadow_offset_x,
                            offset_y_logical_px: appearance.shadow_offset_y,
                            corner_radius_logical_px: radius_logical_px,
                        });
                    }
                }
            }
            if want_borders {
                self.controller
                    .backend_mut()
                    .sync_border_overlays(&border_targets);
            }
            if want_backdrops {
                self.controller
                    .backend_mut()
                    .sync_backdrop_overlays(&backdrop_targets);
            }
            if want_shadows {
                self.controller
                    .backend_mut()
                    .sync_shadow_overlays(&shadow_targets);
            }
        }
    }

    fn apply_all_decorations(
        controller: &mut Controller<Win32Backend>,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        highlighted: Option<WindowId>,
        config: &MotionConfig,
    ) {
        for meta in by_hwnd.values() {
            decorate(controller, meta, highlighted, config);
        }
    }

    fn rect_covers_display(model: &WorkspaceModel, rect: Rect, monitor: usize) -> bool {
        let Some(spec) = model.monitor_spec(monitor) else {
            return false;
        };
        let covers = |bounds: Rect| {
            !bounds.is_empty()
                && rect.left() <= bounds.left() + 2
                && rect.top() <= bounds.top() + 2
                && rect.right() >= bounds.right() - 2
                && rect.bottom() >= bounds.bottom() - 2
        };
        covers(spec.work_rect) || covers(spec.monitor_rect)
    }

    fn tile_covers_monitor(model: &WorkspaceModel, window: WindowId, monitor: usize) -> bool {
        let Some(mon_rect) = model.monitor_spec(monitor).map(|s| s.monitor_rect) else {
            return false;
        };
        let mut placements = Vec::with_capacity(8);
        model.collect_visible_placements(&mut placements);
        placements
            .into_iter()
            .find(|p| p.window == window)
            .is_some_and(|p| {
                p.rect.left() <= mon_rect.left() + 2
                    && p.rect.top() <= mon_rect.top() + 2
                    && p.rect.right() >= mon_rect.right() - 2
                    && p.rect.bottom() >= mon_rect.bottom() - 2
            })
    }

    fn is_floating(model: &WorkspaceModel, window: WindowId) -> bool {
        model
            .window(window)
            .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }))
    }

    fn is_managed_window_fullscreen(
        controller: &Controller<Win32Backend>,
        hwnd: isize,
        fallback_monitor: usize,
    ) -> bool {
        let mon_idx = Win32Backend::raw_window_rect(hwnd)
            .and_then(|r| monitor_for_rect(controller.model(), r))
            .unwrap_or(fallback_monitor);
        controller
            .model()
            .monitor_spec(mon_idx)
            .is_some_and(|spec| {
                controller
                    .backend()
                    .is_window_fullscreen(hwnd, spec.monitor_rect, spec.work_rect)
            })
    }

    fn float_bounds(
        action: WindowRuleAction,
        win: Rect,
        area: Rect,
        dpi: u32,
        options: Option<(bool, bool, bool)>,
        effects: crate::rules::RuleEffects,
    ) -> Option<Rect> {
        if !matches!(action, WindowRuleAction::Float { .. }) {
            return None;
        }
        let width = effects.width.map_or(win.width, |w| {
            w.to_px(area.width, dpi).clamp(1, area.width.max(1))
        });
        let height = effects.height.map_or(win.height, |h| {
            h.to_px(area.height, dpi).clamp(1, area.height.max(1))
        });
        if let Some((true, _, _)) = options {
            Some(Rect::new(
                area.x + ((area.width - width) / 2).max(0),
                area.y + ((area.height - height) / 2).max(0),
                width,
                height,
            ))
        } else {
            Some(Rect::new(win.x, win.y, width, height))
        }
    }

    pub(super) fn effective_backdrop_for_window(
        model: &WorkspaceModel,
        window: WindowId,
        rule_backdrop: Option<crate::config::BackdropStyle>,
        appearance: &crate::config::AppearanceSection,
    ) -> crate::config::BackdropStyle {
        let Some(managed) = model.window(window) else {
            return crate::config::BackdropStyle::None;
        };
        if model.is_fake_fullscreen(window)
            || matches!(
                managed.mode,
                WindowMode::NativeFullscreen { .. }
                    | WindowMode::Fullscreen {
                        to_edges: false,
                        ..
                    }
            )
        {
            return crate::config::BackdropStyle::None;
        }
        rule_backdrop.unwrap_or(appearance.backdrop)
    }

    fn decorate(
        controller: &mut Controller<Win32Backend>,
        meta: &ManagedMeta,
        highlighted: Option<WindowId>,
        config: &MotionConfig,
    ) {
        let Some(managed) = controller.model().window(meta.window_id) else {
            return;
        };
        if matches!(managed.mode, WindowMode::NativeFullscreen { .. }) {
            controller.backend_mut().restore_style(meta.fingerprint);
            controller.backend_mut().clear_backdrop(meta.fingerprint);
            let _ = controller.backend_mut().apply_decorations(
                meta.fingerprint,
                None,
                Duration::ZERO,
                false,
                crate::config::WindowCornerStyle::Square,
            );
            return;
        }
        let appearance = &config.appearance;
        let focused = controller.model().focused_window() == Some(meta.window_id);
        let is_fake_fs = controller.model().is_fake_fullscreen(meta.window_id);
        let opacity = meta.rule_effects.opacity.unwrap_or(if focused {
            appearance.focused_opacity
        } else {
            appearance.unfocused_opacity
        });
        let floating = is_floating(controller.model(), meta.window_id);
        if floating
            && !controller.model().is_named_scratchpad(meta.window_id)
            && let Some((center, above, _)) = meta.float_options
        {
            controller
                .model_mut()
                .sync_float_rule_flags(meta.window_id, (center, above));
        }
        let band = if controller.model().is_on_top(meta.window_id) {
            Band::Floating
        } else if floating && meta.float_options.is_some() {
            Band::Normal
        } else {
            Band::Own
        };
        let hide_title = is_fake_fs
            || meta
                .rule_effects
                .hide_title_bars
                .unwrap_or(appearance.hide_title_bars && !floating);
        controller
            .backend_mut()
            .apply_style(meta.fingerprint, hide_title, opacity, band);
        let stacked = controller.model().tab_members(meta.window_id).len() > 1;
        let color = if is_fake_fs || meta.rule_effects.no_border {
            None
        } else {
            appearance.active_border_hex(highlighted == Some(meta.window_id), stacked)
        };
        let _ = controller.backend_mut().apply_decorations(
            meta.fingerprint,
            color,
            config.motion.border_fade(),
            appearance.border_width == 0 && !is_fake_fs && !meta.rule_effects.no_border,
            if is_fake_fs {
                crate::config::WindowCornerStyle::Square
            } else {
                appearance.effective_window_corner_style()
            },
        );
        let backdrop = effective_backdrop_for_window(
            controller.model(),
            meta.window_id,
            meta.rule_effects.backdrop,
            &config.appearance,
        );
        controller
            .backend_mut()
            .apply_backdrop(meta.fingerprint, backdrop);
    }

    fn reapply_visible_bounds(
        controller: &mut Controller<Win32Backend>,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        highlighted: Option<WindowId>,
        config: &MotionConfig,
    ) {
        let mut visible = Vec::new();
        controller.model().collect_visible_placements(&mut visible);
        for p in visible {
            if let Some(managed) = controller.model().window(p.window)
                && !matches!(managed.mode, WindowMode::NativeFullscreen { .. })
                && let Some(fp) = managed.handle
            {
                let _ = controller.backend_mut().set_bounds(fp, p.rect);
            }
        }
        apply_all_decorations(controller, by_hwnd, highlighted, config);
    }

    impl LiveSession {
        fn decorate_transition(
            &mut self,
            command: ManagerCommand,
            transition: &crate::model::ModelTransition,
            prev_hovered: Option<WindowId>,
            now_ms: u64,
        ) {
            let highlighted = self.focus.hover.highlighted(
                transition.focused_window_after,
                self.config.appearance.hover_highlight_active(),
            );
            let mut decorated = [None; 8];
            let mut decorated_len = 0usize;
            let mut schedule_decorate = |id: WindowId, ctrl: &mut Controller<Win32Backend>| {
                if decorated[..decorated_len].contains(&Some(id)) {
                    return;
                }
                if let Some(meta) = self.windows.get(id) {
                    decorated[decorated_len] = Some(id);
                    decorated_len += 1;
                    decorate(ctrl, meta, highlighted, &self.config);
                    self.focus.decorations.schedule(id, now_ms);
                }
            };
            if let Some(prev_hov) = prev_hovered {
                schedule_decorate(prev_hov, &mut self.controller);
                if let Some(after) = transition.focused_window_after {
                    schedule_decorate(after, &mut self.controller);
                }
            }
            if transition.focused_window_before != transition.focused_window_after {
                for id in [
                    transition.focused_window_before,
                    transition.focused_window_after,
                ]
                .into_iter()
                .flatten()
                {
                    schedule_decorate(id, &mut self.controller);
                }
            } else if let Some(after) = transition.focused_window_after
                && matches!(
                    command,
                    ManagerCommand::SwitchWorkspace { .. }
                        | ManagerCommand::ViewTag { .. }
                        | ManagerCommand::ViewAllTags { .. }
                        | ManagerCommand::ToggleViewTag { .. }
                        | ManagerCommand::RecentTagView
                        | ManagerCommand::ToggleFloating
                        | ManagerCommand::TogglePin
                        | ManagerCommand::ToggleScratchpad { .. }
                        | ManagerCommand::MoveToScratchpad
                        | ManagerCommand::CycleScratchpad { .. }
                        | ManagerCommand::BindScratchpad { .. }
                        | ManagerCommand::ToggleSpecialWorkspace
                        | ManagerCommand::MoveToSpecialWorkspace
                        | ManagerCommand::ToggleFullscreen
                        | ManagerCommand::ToggleFakeFullscreen
                        | ManagerCommand::ToggleMaximizeEdges
                        | ManagerCommand::MoveWorkspace { .. }
                        | ManagerCommand::MoveAndFollow { .. }
                        | ManagerCommand::TargetMonitor { .. }
                        | ManagerCommand::DropOnWorkspace { .. }
                        | ManagerCommand::FocusWindow { .. }
                        | ManagerCommand::FocusDirection { .. }
                        | ManagerCommand::CycleFocus { .. }
                        | ManagerCommand::FocusRecentWindow
                        | ManagerCommand::CenterFloating
                        | ManagerCommand::Column(
                            crate::model::ColumnChange::FocusFirst
                                | crate::model::ColumnChange::FocusLast,
                        )
                )
            {
                schedule_decorate(after, &mut self.controller);
            }
            if let ManagerCommand::OpenWindow { window, .. }
            | ManagerCommand::OpenSwallowing { window, .. }
            | ManagerCommand::RouteWindow { window, .. }
            | ManagerCommand::RouteWindowTags { window, .. } = command
                && Some(window) != transition.focused_window_after
            {
                schedule_decorate(window, &mut self.controller);
            }
            if let ManagerCommand::SetNativeFullscreen { window, .. }
            | ManagerCommand::FloatRefusing { window, .. } = command
            {
                schedule_decorate(window, &mut self.controller);
            }
            if matches!(
                command,
                ManagerCommand::Stack(_)
                    | ManagerCommand::Unstack
                    | ManagerCommand::CycleStack { .. }
                    | ManagerCommand::Column(crate::model::ColumnChange::ToggleTabbed)
                    | ManagerCommand::CloseWindow { .. }
                    | ManagerCommand::CloseAll
                    | ManagerCommand::SendToWorkspace { .. }
                    | ManagerCommand::RouteWindow { .. }
                    | ManagerCommand::RouteWindowTags { .. }
                    | ManagerCommand::ViewTag { .. }
                    | ManagerCommand::ViewAllTags { .. }
                    | ManagerCommand::ToggleViewTag { .. }
                    | ManagerCommand::SetWindowTag { .. }
                    | ManagerCommand::SetWindowAllTags
                    | ManagerCommand::ToggleWindowTag { .. }
                    | ManagerCommand::RecentTagView
                    | ManagerCommand::ToggleFloating
                    | ManagerCommand::TogglePin
                    | ManagerCommand::ToggleScratchpad { .. }
                    | ManagerCommand::MoveToScratchpad
                    | ManagerCommand::CycleScratchpad { .. }
                    | ManagerCommand::BindScratchpad { .. }
                    | ManagerCommand::ToggleSpecialWorkspace
                    | ManagerCommand::MoveToSpecialWorkspace
                    | ManagerCommand::FloatRefusing { .. }
                    | ManagerCommand::MoveWorkspace { .. }
                    | ManagerCommand::MoveAndFollow { .. }
                    | ManagerCommand::TargetMonitor {
                        action: crate::commands::MonitorAction::MoveAndFollow
                            | crate::commands::MonitorAction::Send,
                        ..
                    }
                    | ManagerCommand::StepWorkspace {
                        takes_window: true,
                        ..
                    }
                    | ManagerCommand::SendStepWorkspace { .. }
                    | ManagerCommand::DropOnWorkspace { .. }
                    | ManagerCommand::Layout(_)
                    | ManagerCommand::CycleLayout { .. }
                    | ManagerCommand::SetLayoutMode { .. }
                    | ManagerCommand::LoadLayout
            ) {
                let mut visible = Vec::new();
                self.controller
                    .model()
                    .collect_visible_placements(&mut visible);
                for p in visible {
                    if let Some(meta) = self.windows.get(p.window) {
                        decorate(&mut self.controller, meta, highlighted, &self.config);
                        self.focus.decorations.schedule(p.window, now_ms);
                    }
                }
            }
        }
    }
}

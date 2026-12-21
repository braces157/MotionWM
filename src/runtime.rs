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

#[cfg(test)]
mod hover_tests {
    use super::*;

    #[test]
    fn hover_highlight_moves_border_without_changing_focus_and_throttles() {
        let mut hover = HoverHighlight::default();
        let focused = Some(WindowId(1));

        // Initial highlight is the focused window.
        assert_eq!(hover.highlighted(focused, true), Some(WindowId(1)));
        assert_eq!(hover.highlighted(focused, false), Some(WindowId(1)));

        // Hovering unfocused window B moves highlight from A to B.
        assert_eq!(
            hover.update((200, 150), Some(WindowId(2)), focused, 10),
            Some((Some(WindowId(1)), Some(WindowId(2))))
        );
        assert_eq!(hover.highlighted(focused, true), Some(WindowId(2)));
        // Disabling hover_highlight immediately falls back to focused window A.
        assert_eq!(hover.highlighted(focused, false), Some(WindowId(1)));

        // Within 16 ms throttle window, update is ignored without discarding cursor change.
        assert_eq!(
            hover.update((400, 150), Some(WindowId(3)), focused, 20),
            None
        );
        assert_eq!(hover.wait_ms(20, 250), 6);
        assert_eq!(hover.highlighted(focused, true), Some(WindowId(2)));

        // At >= 16 ms, moving to window C moves highlight from B to C.
        assert_eq!(
            hover.update((400, 150), Some(WindowId(3)), focused, 26),
            Some((Some(WindowId(2)), Some(WindowId(3))))
        );
        assert_eq!(hover.highlighted(focused, true), Some(WindowId(3)));

        // Unchanged cursor produces no redundant decoration update.
        assert_eq!(
            hover.update((400, 150), Some(WindowId(3)), focused, 60),
            None
        );

        // Moving onto focused window A returns highlight from C back to A.
        assert_eq!(
            hover.update((50, 150), Some(WindowId(1)), focused, 80),
            Some((Some(WindowId(3)), Some(WindowId(1))))
        );
        assert_eq!(hover.hovered(), None);
        assert_eq!(hover.highlighted(focused, true), Some(WindowId(1)));

        // Hovering B then moving to empty space (None) returns highlight to focused A.
        assert_eq!(
            hover.update((220, 150), Some(WindowId(2)), focused, 100),
            Some((Some(WindowId(1)), Some(WindowId(2))))
        );
        assert_eq!(
            hover.update((0, 0), None, focused, 120),
            Some((Some(WindowId(2)), Some(WindowId(1))))
        );

        // Clearing on keyboard focus change drops hover and cached cursor cleanly without mutating focus.
        assert_eq!(
            hover.update((225, 150), Some(WindowId(2)), focused, 140),
            Some((Some(WindowId(1)), Some(WindowId(2))))
        );
        assert_eq!(hover.clear(), Some(WindowId(2)));
        assert_eq!(hover.clear(), None);
        assert_eq!(hover.highlighted(focused, true), Some(WindowId(1)));
        // Returning to the same pixel after clear() re-highlights once the throttle expires.
        assert_eq!(
            hover.update((225, 150), Some(WindowId(2)), focused, 160),
            Some((Some(WindowId(1)), Some(WindowId(2))))
        );
    }
}

#[cfg(windows)]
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
    use crate::controller::{Controller, ExternalWindowEvent};
    use crate::displays::{DisplayInfo, inspect_displays};
    use crate::input::{InputAction, broadcast_wincast_toggle_cached, cursor_position};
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
    use crate::rules::{RuleEngine, WindowIdentity, WindowRuleAction};
    use crate::timeline::{TrackTarget, TransitionKind};
    use crate::win32::events::{SystemEvent, SystemEventWindow, WinEventWatcher, take_mouse_moved};
    use crate::win32::hooks::KeyboardHookGuard;
    use crate::win32::launcher_border::LauncherBorder;
    use crate::win32::{PlatformBackend, Win32Backend};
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

    fn last_input_tick_ms() -> u32 {
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut info) }.as_bool() {
            info.dwTime
        } else {
            0
        }
    }

    /// Keep the engine at the same scheduling class as Wincast. The keyboard
    /// hook callback is intentionally tiny, but the runtime still has to drain
    /// its input queue promptly while the compositor is busy.
    fn prefer_interactive_priority() {
        if let Err(error) =
            unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) }
        {
            eprintln!("[input] could not set Above Normal process priority: {error}");
        }
    }

    /// Detects genuine in-app keyboard or click input while idle without letting
    /// consumed MotionWM hotkeys trigger delayed cache invalidations:
    /// - Pass-through app keystrokes (`passed_app_key_seq`) ALWAYS invalidate even
    ///   inside the 350 ms post-WM suppression window (e.g. pressing Page Down 100 ms
    ///   after a preview closes).
    /// - Consumed WM hotkeys do not increment `passed_app_key_seq`, and their
    ///   `GetLastInputInfo()` ticks are absorbed during suppression so they never
    ///   fire a delayed invalidation 350 ms later.
    fn poll_idle_user_input(
        last_seen_input_tick: &mut u32,
        last_passed_key_seq: &mut u64,
        inp_tick: u32,
        passed_key_seq: u64,
        outside_wm_suppression: bool,
        cursor_unchanged_or_pressed: bool,
    ) -> bool {
        let app_key_pressed = passed_key_seq != *last_passed_key_seq;
        *last_passed_key_seq = passed_key_seq;
        let tick_changed = inp_tick != *last_seen_input_tick;
        *last_seen_input_tick = inp_tick;
        app_key_pressed || (tick_changed && outside_wm_suppression && cursor_unchanged_or_pressed)
    }

    enum IpcCommand {
        Request {
            req: IpcRequest,
            reply: Sender<IpcResponse>,
        },
    }

    struct ManagedMeta {
        window_id: WindowId,
        fingerprint: HandleFingerprint,
        drag_pointer: Option<(i32, i32)>,
        identity_at_open: WindowIdentity,
        float_options: Option<(bool, bool)>,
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

    struct PendingReload {
        reply: Sender<IpcResponse>,
        deadline_ms: u64,
        targets: Vec<(HandleFingerprint, Rect)>,
    }

    impl PendingReload {
        fn result(
            &self,
            now_ms: u64,
            mut frame: impl FnMut(HandleFingerprint) -> Option<Rect>,
        ) -> Option<IpcResponse> {
            if self.targets.iter().all(|&(fp, target)| {
                frame(fp)
                    .is_some_and(|bounds| Controller::<Win32Backend>::bounds_match(target, bounds))
            }) {
                Some(IpcResponse::ok("reloaded configuration"))
            } else if now_ms >= self.deadline_ms {
                Some(IpcResponse::err(
                    "Configuration loaded, but Windows did not confirm all requested window bounds.",
                ))
            } else {
                None
            }
        }
    }

    struct IpcDrainOutcome {
        reset_previews: bool,
        reloaded: bool,
        reload_reply: Option<Sender<IpcResponse>>,
    }

    // Terminal's dark background can be indistinguishable from a blank WGC
    // frame. Let DWM place a terminal-only reshape without capturing the panes.
    fn native_terminal_reshape(
        command: ManagerCommand,
        kind: TransitionKind,
        targets: &[TrackTarget],
        hwnd_by_win: &HashMap<WindowId, isize>,
        by_hwnd: &HashMap<isize, ManagedMeta>,
    ) -> bool {
        kind == TransitionKind::ReflowOrSwap
            && targets.iter().any(|t| {
                let (a, b) = (t.start.rect, t.end.rect);
                (a.width.abs_diff(b.width) > 2 || a.height.abs_diff(b.height) > 2)
                    && (matches!(
                        command,
                        ManagerCommand::Stack(_)
                            | ManagerCommand::Layout(_)
                            | ManagerCommand::LoadLayout
                            | ManagerCommand::CycleLayout { .. }
                            | ManagerCommand::SetLayoutMode { .. }
                            | ManagerCommand::Unstack
                            | ManagerCommand::SendToWorkspace { .. }
                            | ManagerCommand::RouteWindow { .. }
                    ) || (a.width < b.width && a.height > b.height)
                        || (a.width > b.width && a.height < b.height))
            })
            && targets
                .iter()
                .filter(|t| !(t.start.alpha > t.end.alpha && t.end.alpha == 0))
                .all(|t| {
                    hwnd_by_win
                        .get(&t.window)
                        .and_then(|h| by_hwnd.get(h))
                        .is_some_and(|m| {
                            m.bar_meta
                                .process_name
                                .eq_ignore_ascii_case("WindowsTerminal")
                        })
                })
    }

    // Consume only moves that are already queued. Never wait for a second
    // input, cross a monitor edge, or reorder a binding that launches an app.
    fn batch_moves<I: Iterator>(
        model: &WorkspaceModel,
        first: ManagerCommand,
        queue: &mut std::iter::Peekable<I>,
        command: impl Fn(&I::Item) -> Option<ManagerCommand>,
    ) -> ManagerCommand {
        use crate::layout::{Direction::*, SplitAxis::*};
        use ManagerCommand::{MoveDirection, SwapDirection};
        if !matches!(first, MoveDirection { .. } | SwapDirection { .. }) || queue.peek().is_none() {
            return first;
        }
        let Some((axis, origin, len)) = model.linear_slot() else {
            return first;
        };
        let step = |i: usize, cmd: ManagerCommand| {
            let (MoveDirection { direction } | SwapDirection { direction }) = cmd else {
                return None;
            };
            match (axis, direction) {
                (Horizontal, Left) | (Vertical, Up) => i.checked_sub(1),
                (Horizontal, Right) | (Vertical, Down) if i + 1 < len => Some(i + 1),
                _ => None,
            }
        };
        let Some(mut slot) = step(origin, first) else {
            return first;
        };
        let mut result = first;
        for _ in 1..16 {
            let Some(next) = queue
                .peek()
                .and_then(&command)
                .and_then(|cmd| step(slot, cmd))
            else {
                break;
            };
            queue.next();
            slot = next;
            result = ManagerCommand::MoveToSlot { slot };
        }
        result
    }

    // Give each repeat its own start even if both commands drain in the same loop.
    fn command_start_ns(command: ManagerCommand, loop_ns: u64, origin: Instant) -> u64 {
        if matches!(
            command,
            ManagerCommand::Resize { .. }
                | ManagerCommand::MoveDirection { .. }
                | ManagerCommand::MoveToSlot { .. }
                | ManagerCommand::SwapDirection { .. }
                | ManagerCommand::FocusDirection { .. }
        ) {
            origin.elapsed().as_nanos() as u64
        } else {
            loop_ns
        }
    }

    fn mouse_pressed() -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON,
        };
        // GetAsyncKeyState reports physical buttons even when Windows swaps them.
        unsafe {
            GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 || GetAsyncKeyState(VK_RBUTTON.0.into()) < 0
        }
    }

    // Some apps briefly remove WS_VISIBLE while changing their frame. Recheck
    // after their show/minimize events have had a chance to arrive.
    const HIDE_GRACE_MS: u64 = 50;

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
                || controller.model().focused_window() != Some(meta.window_id)
                || !controller.backend().is_revealed(owner)
            {
                return None;
            }
            let bounds = controller.backend().extended_frame_bounds(owner.hwnd)?;
            let color =
                crate::win32::parse_hex_color_colorref(&config.appearance.focused_border_hex)?;
            let border =
                LauncherBorder::show(owner.hwnd, bounds, color, config.appearance.rounded_corners)?;
            Some(Self {
                border,
                owner,
                bounds,
                launcher_pid,
                expires_ms: Some(now_ms.saturating_add(FOCUS_GRACE_MS)),
            })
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

    #[derive(Default)]
    struct PendingHides {
        deadlines: HashMap<isize, (WindowId, u64)>,
        batch: Vec<SystemEvent>,
        seen: std::collections::HashSet<(isize, bool)>,
    }

    impl PendingHides {
        fn next_event(
            &mut self,
            events: &Receiver<SystemEvent>,
            managed: &HashMap<isize, ManagedMeta>,
            now_ms: u64,
        ) -> Option<SystemEvent> {
            if self.batch.is_empty() {
                self.batch.extend(events.try_iter());
                // Keep the last of each change in its original position. Coalesce
                // before deferring hides so even a deferred hide is a barrier.
                self.batch.reverse();
                self.seen.clear();
                self.batch.retain(|event| match *event {
                    SystemEvent::LocationChanged { hwnd } => self.seen.insert((hwnd, false)),
                    SystemEvent::WindowTitleChanged { hwnd } => self.seen.insert((hwnd, true)),
                    _ => {
                        self.seen.clear();
                        true
                    }
                });
            }
            while let Some(event) = self.batch.pop() {
                let hwnd = match event {
                    SystemEvent::WindowHidden { hwnd } => hwnd,
                    // A destroy callback can run while the HWND is still valid.
                    // Never detach a live replacement based on an old event.
                    SystemEvent::WindowDestroyed { hwnd }
                        if managed.get(&hwnd).is_some_and(|meta| {
                            Win32Backend::current_pid(hwnd) == Some(meta.fingerprint.pid)
                        }) =>
                    {
                        hwnd
                    }
                    _ => return Some(event),
                };
                if let Some(meta) = managed.get(&hwnd) {
                    self.deadlines
                        .insert(hwnd, (meta.window_id, now_ms + HIDE_GRACE_MS));
                }
            }
            self.deadlines
                .extract_if(|_, (_, deadline)| now_ms >= *deadline)
                .find_map(|(hwnd, (id, _))| {
                    managed
                        .get(&hwnd)
                        .filter(|meta| meta.window_id == id)
                        .map(|_| SystemEvent::WindowHidden { hwnd })
                })
        }

        fn wait_ms(&self, now_ms: u64, idle_wait: u32) -> u32 {
            self.deadlines
                .values()
                .map(|(_, deadline)| deadline.saturating_sub(now_ms))
                .min()
                .unwrap_or(u64::MAX)
                .min(u64::from(idle_wait)) as u32
        }
    }

    /// Runs the full opt-in live Windows desktop session wiring items 1ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã¢â‚¬Å“6:
    /// - EnumWindows + SetWinEventHook live window tracking & RuleEngine filtering
    /// - WH_KEYBOARD_LL global hotkey & bare-Win Wincast routing
    /// - Per-monitor animated preview overlays + compositor clock pacing + 350 ms watchdog
    /// - Focus/unfocused DWM borders & rounded corners
    /// - Display hotplug / DPI / power-suspend listener
    /// - GlazeWM v3 compatible WebSocket server for YASB, Caelestia, Zebar, and custom bars
    /// - Independent emergency-stop recovery thread & named-pipe IPC
    pub fn run_live_session(config_path: Option<PathBuf>) -> Result<(), String> {
        prefer_interactive_priority();

        let _instance_guard = SingleInstanceGuard::acquire(DEFAULT_INSTANCE_MUTEX)
            .map_err(|e| format!("single-instance guard: {e}"))?;

        let PreparedConfig {
            mut config,
            mut rules,
            bindings,
        } = load_or_default_config(config_path.as_deref())?;

        let display_report = inspect_displays(config.gap_config())
            .map_err(|e| format!("display inspection: {e}"))?;
        let primary_idx = display_report
            .displays
            .iter()
            .position(|d| d.is_primary)
            .unwrap_or(0);
        let model =
            desktop_model(&display_report.displays, &config).ok_or("No usable display geometry")?;
        let mut disconnected = Disconnected::default();
        let session_path = config_path
            .as_ref()
            .map(|p| p.with_extension("session.json"))
            .unwrap_or_else(|| {
                RecoveryJournal::default_journal_path().with_file_name("session.json")
            });
        let journal = RecoveryJournal::with_file(RecoveryJournal::default_journal_path());
        let mut backend = Win32Backend::new();
        // Discovery excludes cloaked windows left behind by a crashed process.
        journal.restore_all(&mut backend);
        let mut controller = Controller::new(model, backend, journal.clone());
        controller.set_motion(config.motion);

        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let _emergency_thread =
            spawn_emergency_stop_watchdog(journal.clone(), Arc::clone(&shutdown_flag));

        let (sys_tx, sys_rx) = mpsc::channel::<SystemEvent>();
        let (input_tx, input_rx) = mpsc::channel();
        let (compat_tx, compat_rx) = mpsc::channel::<CompatCommand>();
        let (ipc_tx, ipc_rx) = mpsc::channel::<IpcCommand>();
        let (tick_tx, tick_rx) = mpsc::channel::<()>();

        // Install Win32 system window, WinEvent hooks, and low-level keyboard hook.
        let _sys_window = SystemEventWindow::create()?;
        let _win_events = WinEventWatcher::install(sys_tx)?;
        let kb_hook = KeyboardHookGuard::install(config.input.resize_step_percent, input_tx)?;
        kb_hook.install_bindings(&config, bindings);

        // Prepare per-monitor click-through renderer and compositor clock pacer.
        let origin = Instant::now();
        let ui_thread = unsafe { GetCurrentThreadId() };
        let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = unsafe { PostThreadMessageW(ui_thread, WM_NULL, WPARAM(0), LPARAM(0)) };
        });
        let mut last_displays = display_report.displays;
        let mut renderer =
            ActiveRenderer::new(&last_displays, origin, &config, Arc::clone(&wake_fn));
        let pacer_wake = Arc::clone(&wake_fn);
        let pacer = CompositorPacer::spawn(move |_| {
            let _ = tick_tx.send(());
            pacer_wake();
        });

        let mut next_win_id: u32 = 1;
        let mut by_hwnd: HashMap<isize, ManagedMeta> = HashMap::new();
        let mut hwnd_by_win: HashMap<WindowId, isize> = HashMap::new();

        // Initial desktop window discovery (skips Caelestia, YASB, Zebar, Wincast, lab, tool windows).
        let mut discovered = controller.backend().enumerate_manageable_windows();
        // EnumWindows is front-to-back. Preserve the user's foreground window.
        let mut routed = Vec::new();
        discovered.reverse();
        for win in discovered {
            if win.is_minimized {
                continue;
            }
            let decision = rules.decide(&win.identity);
            let action = decision.action;
            if matches!(action, WindowRuleAction::Ignore) {
                continue;
            }
            let mon_idx = monitor_for_rect(controller.model(), win.rect).unwrap_or(primary_idx);
            let win_id = WindowId(next_win_id);
            next_win_id += 1;
            let floating_rect = float_bounds(
                action,
                win.rect,
                controller
                    .model()
                    .monitor_usable_rect(mon_idx)
                    .unwrap_or(win.rect),
                decision.float_options(),
            );
            let already_fullscreen =
                is_managed_window_fullscreen(&controller, win.fingerprint.hwnd, mon_idx);
            let destination = action
                .destination(mon_idx, controller.model().monitor_count())
                .filter(|_| !already_fullscreen);
            let (target, workspace) = destination.unwrap_or((mon_idx, 1));
            if destination.is_some() {
                routed.push(win_id);
            }
            // Build the model first. No intermediate all-on-workspace-one placement.
            let opened = controller
                .model_mut()
                .open_at(
                    win_id,
                    Some(win.fingerprint),
                    Some(target),
                    Some(workspace),
                    floating_rect,
                    destination.is_none(),
                )
                .is_ok();
            if opened {
                hwnd_by_win.insert(win_id, win.fingerprint.hwnd);
                by_hwnd.insert(
                    win.fingerprint.hwnd,
                    ManagedMeta {
                        window_id: win_id,
                        fingerprint: win.fingerprint,
                        drag_pointer: None,
                        identity_at_open: win.identity.clone(),
                        float_options: decision.float_options(),
                        had_caption: Win32Backend::window_has_caption(win.fingerprint.hwnd),
                        bar_meta: BarWindowMeta {
                            process_name: win.identity.process_name,
                            class_name: win.identity.class_name,
                            title: win.identity.title,
                        },
                    },
                );
                if already_fullscreen {
                    let _ = controller.model_mut().set_native_fullscreen(win_id, true);
                }
            }
        }
        let mut initial = controller.model().clone();
        initial.refresh_layouts();
        let restored = Session::load(&session_path).is_some_and(|saved| {
            saved.restore(
                &mut initial,
                &display_keys(&last_displays),
                window_identities(&by_hwnd),
                &routed,
                &mut disconnected,
            )
        });
        if let Err(err) = controller.install_desktop(
            initial,
            config.motion,
            origin.elapsed().as_nanos() as u64,
            restored || !routed.is_empty(),
        ) {
            controller.recover_windows();
            return Err(format!("initial placement failed: {err}"));
        }
        sync_visible_windows(controller.model(), &mut renderer);
        let initial_highlighted = controller.model().focused_window();
        apply_all_decorations(&mut controller, &by_hwnd, initial_highlighted, &config);

        // Start GlazeWM-compatible WebSocket server for YASB / Caelestia / Zebar / custom bars.
        let initial_snap = build_bar_snapshot(controller.model(), &by_hwnd, &hwnd_by_win);
        let bar_ws = if config.bar_compat.enabled {
            let ws_wake = Arc::clone(&wake_fn);
            match CompatWsServer::start_with_wake(
                &config.bar_compat.bind_addr,
                initial_snap,
                Some(compat_tx),
                &config.bar_compat.trusted_clients,
                move || ws_wake(),
            ) {
                Ok(server) => {
                    println!(
                        "Bar compatibility WebSocket listening on ws://{} (YASB/Caelestia/Zebar)",
                        server.local_addr()
                    );
                    Some(server)
                }
                Err(err) => {
                    eprintln!("warning: bar compatibility WebSocket unavailable: {err}");
                    None
                }
            }
        } else {
            None
        };

        let mut bars_child = None;
        if let Some(ws) = &bar_ws {
            ws.set_appearance(&config.appearance);
            ensure_bars(&mut bars_child, controller.model(), &config, Some(ws));
            if tabs_available(&config, bar_ws.as_ref()) {
                controller.model_mut().configure_profiles(&config, true);
                reapply_visible_bounds(&mut controller, &by_hwnd, initial_highlighted, &config);
                ws.update_snapshot(build_bar_snapshot(
                    controller.model(),
                    &by_hwnd,
                    &hwnd_by_win,
                ));
                ws.publish_event("workspace_updated", json!({}));
            }
        }
        // Start local named-pipe IPC worker thread.
        let ipc_shutdown = Arc::clone(&shutdown_flag);
        let ipc_wake = Arc::clone(&wake_fn);
        let _ipc_thread = thread::Builder::new()
            .name("motionwm-ipc-server".to_owned())
            .spawn(move || {
                while !ipc_shutdown.load(Ordering::Acquire) {
                    let tx_clone = ipc_tx.clone();
                    let wake_req = Arc::clone(&ipc_wake);
                    let _ = serve_one_request(DEFAULT_IPC_PIPE, |req| {
                        let (r_tx, r_rx) = mpsc::channel();
                        if tx_clone
                            .send(IpcCommand::Request {
                                req: req.clone(),
                                reply: r_tx,
                            })
                            .is_err()
                        {
                            return IpcResponse::err("session shutting down");
                        }
                        wake_req();
                        r_rx.recv_timeout(Duration::from_secs(2))
                            .unwrap_or_else(|_| IpcResponse::err("session timed out"))
                    });
                }
            });

        println!(
            "MotionWM live session active on {} displays ({} managed windows, renderer={}). Press Alt+Shift+Q or run `motionwm stop` to exit.",
            controller.model().monitor_count(),
            by_hwnd.len(),
            renderer.mode().as_str()
        );

        let mut last_binding_mode = ((false, None), None);
        let mut last_foreground = controller.backend().foreground_hwnd();
        let mut refresh_at = None;
        let mut placement_pending = false;
        let mut pending_reload: Option<PendingReload> = None;
        let mut launcher_focus: Option<LauncherFocus> = None;
        let mut pending_focus: Option<PendingFocus> = None;
        let mut last_settle_poll = Instant::now();
        let mut last_wm_activity_tick_ms: u64 = unsafe { GetTickCount64() };
        let mut last_seen_input_tick: u32 = last_input_tick_ms();
        let mut last_passed_key_seq: u64 = crate::win32::hooks::passed_app_key_seq();
        let mut last_idle_cursor = cursor_position();
        let mut last_title_foreground = None;
        let mut wincast_message = None;
        let mut pending_hides = PendingHides::default();
        let mut pending_decorations = PendingDecorations::default();
        let mut due_decorations: Vec<WindowId> = Vec::new();
        let mut hover = HoverHighlight::default();
        let mut hover_dirty = false;
        let startup_ms = origin.elapsed().as_millis() as u64;
        for &id in hwnd_by_win.keys() {
            pending_decorations.schedule(id, startup_ms);
        }
        warm_visible_cache(
            controller.model(),
            &hwnd_by_win,
            &mut renderer,
            origin.elapsed().as_nanos() as u64,
        );

        while !shutdown_flag.load(Ordering::Acquire) {
            pump_win32_messages();
            let now_ns = origin.elapsed().as_nanos() as u64;
            let now_ms = now_ns / 1_000_000;

            // Alt+Tab can reveal a shell-cloaked HWND before the workspace changes.
            // Ignore stale foreground handles during our own focus transition grace window.
            let foreground = controller.backend().foreground_hwnd();
            // Wincast may also be opened by its own shortcut or tray icon.
            if foreground != last_foreground
                && let Some(hwnd) = foreground
                && !by_hwnd.contains_key(&hwnd)
                && let Some(pid) = wincast_pid()
                && Win32Backend::current_pid(hwnd) == Some(pid)
            {
                pending_focus = None;
                if launcher_focus.is_none()
                    && let Some(meta) = last_foreground.and_then(|h| by_hwnd.get(&h))
                {
                    launcher_focus = LauncherFocus::begin(&controller, meta, &config, pid, now_ms);
                }
            }
            if let Some(guard) = &mut launcher_focus
                && !guard.keep(controller.backend(), foreground, now_ms)
            {
                launcher_focus = None;
            }
            let run_os_focus_sync = if let Some(mut pf) = pending_focus {
                match pf.poll(foreground, now_ms, mouse_pressed()) {
                    FocusPollAction::Resolved => {
                        pending_focus = None;
                        if let Some(id) = pf.expected_window {
                            let highlighted = hover.highlighted(
                                controller.model().focused_window(),
                                config.appearance.hover_highlight,
                            );
                            if let Some(meta) =
                                hwnd_by_win.get(&id).and_then(|hwnd| by_hwnd.get(hwnd))
                            {
                                decorate(&mut controller, meta, highlighted, &config);
                            }
                            pending_decorations.schedule(id, now_ms);
                        }
                        last_foreground = foreground;
                        false
                    }
                    FocusPollAction::Retry => {
                        pending_focus = Some(pf);
                        if let Some(id) = pf.expected_window {
                            if controller.model().focused_window() == Some(id)
                                && let Some(fp) =
                                    controller.model().window(id).and_then(|w| w.handle)
                            {
                                let _ = controller.backend_mut().focus_window(fp);
                                let highlighted = hover.highlighted(
                                    controller.model().focused_window(),
                                    config.appearance.hover_highlight,
                                );
                                if let Some(meta) =
                                    hwnd_by_win.get(&id).and_then(|hwnd| by_hwnd.get(hwnd))
                                {
                                    decorate(&mut controller, meta, highlighted, &config);
                                }
                                pending_decorations.schedule(id, now_ms);
                            }
                        } else if controller.model().focused_window().is_none() {
                            controller.backend_mut().focus_desktop();
                        }
                        last_foreground = controller.backend().foreground_hwnd();
                        false
                    }
                    FocusPollAction::IgnoreStale => {
                        pending_focus = Some(pf);
                        last_foreground = foreground;
                        false
                    }
                    FocusPollAction::Expired => {
                        pending_focus = None;
                        true
                    }
                }
            } else {
                true
            };
            if run_os_focus_sync {
                if let Some(hwnd) = foreground
                    && let Some(meta) = by_hwnd.get(&hwnd)
                    && !controller.model().is_paused()
                    && controller.model().focused_window() != Some(meta.window_id)
                    && (foreground != last_foreground
                        || controller.recovery().contains(meta.fingerprint))
                    && controller.backend().is_revealed(meta.fingerprint)
                {
                    execute_and_animate(
                        &mut controller,
                        &mut renderer,
                        &pacer,
                        &hwnd_by_win,
                        &by_hwnd,
                        &config,
                        bar_ws.as_ref(),
                        &mut bars_child,
                        ManagerCommand::FocusWindow {
                            window: meta.window_id,
                        },
                        now_ns,
                        &mut pending_focus,
                        &mut pending_decorations,
                        &mut hover,
                        &mut last_foreground,
                    );
                } else {
                    // Returning from an unmanaged window (Taskbar, Wincast, popup)
                    // or blurring to one does not change model.focused_window(),
                    // but Electron/coding apps still reset DWMWA_BORDER_COLOR on
                    // WM_ACTIVATE. Re-apply and schedule bounded re-assertion.
                    if foreground != last_foreground && !controller.model().is_paused() {
                        clear_hover_highlight(
                            &mut hover,
                            &mut controller,
                            &hwnd_by_win,
                            &by_hwnd,
                            &config,
                            &mut pending_decorations,
                            now_ms,
                        );
                        let highlighted = hover.highlighted(
                            controller.model().focused_window(),
                            config.appearance.hover_highlight,
                        );
                        for maybe_hwnd in [last_foreground, foreground] {
                            if let Some(hwnd) = maybe_hwnd
                                && let Some(meta) = by_hwnd.get(&hwnd)
                                && controller.backend().is_revealed(meta.fingerprint)
                            {
                                decorate(&mut controller, meta, highlighted, &config);
                                pending_decorations.schedule(meta.window_id, now_ms);
                            }
                        }
                    }
                    last_foreground = foreground;
                }
            }

            let mut reload_requested = false;
            // 1. Drain keyboard actions (highest priority: immediate response).
            let mut inputs = input_rx.try_iter().peekable();
            while let Some(input) = inputs.next() {
                let single = input.single_command().is_some();
                for action in input.into_actions() {
                    if !matches!(action, InputAction::PassThrough) {
                        last_seen_input_tick = last_input_tick_ms();
                    }
                    if !matches!(action, InputAction::PassThrough | InputAction::Consume) {
                        last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                    }
                    match action {
                        InputAction::ToggleWincast => {
                            clear_hover_highlight(
                                &mut hover,
                                &mut controller,
                                &hwnd_by_win,
                                &by_hwnd,
                                &config,
                                &mut pending_decorations,
                                now_ms,
                            );
                            let Some(pid) = wincast_pid() else { continue };
                            let opening =
                                foreground.and_then(Win32Backend::current_pid) != Some(pid);
                            if opening
                                && config.input.route_launcher_to_cursor_monitor
                                && let Some((cx, cy)) = cursor_position()
                                && let Some(mon_idx) = monitor_for_point(controller.model(), cx, cy)
                                && mon_idx != controller.model().focused_monitor()
                            {
                                let ws = controller.model().active_workspace(mon_idx).unwrap_or(1);
                                execute_and_animate(
                                    &mut controller,
                                    &mut renderer,
                                    &pacer,
                                    &hwnd_by_win,
                                    &by_hwnd,
                                    &config,
                                    bar_ws.as_ref(),
                                    &mut bars_child,
                                    ManagerCommand::SwitchWorkspace {
                                        monitor: Some(mon_idx),
                                        workspace: ws,
                                    },
                                    now_ns,
                                    &mut pending_focus,
                                    &mut pending_decorations,
                                    &mut hover,
                                    &mut last_foreground,
                                );
                            }
                            if opening
                                && !renderer.is_visible()
                                && let Some(meta) = controller
                                    .backend()
                                    .foreground_hwnd()
                                    .and_then(|h| by_hwnd.get(&h))
                            {
                                launcher_focus =
                                    LauncherFocus::begin(&controller, meta, &config, pid, now_ms);
                            }
                            if broadcast_wincast_toggle_cached(
                                &config.input.bare_win_message,
                                &mut wincast_message,
                            )
                            .is_err()
                            {
                                launcher_focus = None;
                            }
                        }
                        InputAction::FinishMode(change) => KeyboardHookGuard::finish_mode(change),
                        InputAction::Command(cmd) => {
                            if !single
                                && controller.model().is_paused()
                                && cmd != ManagerCommand::TogglePause
                            {
                                break;
                            }
                            let cmd = if single {
                                batch_moves(controller.model(), cmd, &mut inputs, |i| {
                                    i.single_command()
                                })
                            } else {
                                cmd
                            };
                            let old_focus = controller.model().focused_window();
                            if !execute_and_animate(
                                &mut controller,
                                &mut renderer,
                                &pacer,
                                &hwnd_by_win,
                                &by_hwnd,
                                &config,
                                bar_ws.as_ref(),
                                &mut bars_child,
                                cmd,
                                command_start_ns(cmd, now_ns, origin),
                                &mut pending_focus,
                                &mut pending_decorations,
                                &mut hover,
                                &mut last_foreground,
                            ) {
                                break;
                            }
                            if config.layout.mouse_follows_focus
                                && !mouse_pressed()
                                && !controller.model().is_paused()
                                && let Some(id) = controller.model().focused_window()
                                && (old_focus != Some(id)
                                    || matches!(
                                        cmd,
                                        ManagerCommand::MoveDirection { .. }
                                            | ManagerCommand::MoveToSlot { .. }
                                            | ManagerCommand::SwapDirection { .. }
                                            | ManagerCommand::MoveWorkspace { .. }
                                            | ManagerCommand::MoveAndFollow { .. }
                                    ))
                            {
                                let mut tiles = Vec::new();
                                controller.model().collect_visible_placements(&mut tiles);
                                if let Some(tile) = tiles.iter().find(|t| t.window == id) {
                                    let _ = unsafe {
                                        windows::Win32::UI::WindowsAndMessaging::SetCursorPos(
                                            (tile.rect.center_x_2x() / 2) as i32,
                                            (tile.rect.center_y_2x() / 2) as i32,
                                        )
                                    };
                                }
                            }
                        }
                        InputAction::Redraw => {
                            let highlighted = hover.highlighted(
                                controller.model().focused_window(),
                                config.appearance.hover_highlight,
                            );
                            reapply_visible_bounds(&mut controller, &by_hwnd, highlighted, &config);
                        }
                        InputAction::ReloadConfig => reload_requested = true,
                        InputAction::ExitManager => {
                            shutdown_flag.store(true, Ordering::Release);
                        }
                        InputAction::PassThrough | InputAction::Consume => {}
                    }
                }
            }
            // Detect binding mode changes for YASB/Zebar binding mode widgets.
            let binding_mode = KeyboardHookGuard::mode_snapshot();
            let ((in_resize, _), _) = binding_mode;
            if binding_mode != last_binding_mode {
                last_binding_mode = binding_mode;
                if let Some(ws) = &bar_ws {
                    let snap = bar_snapshot_for_mode(
                        controller.model(),
                        in_resize,
                        last_binding_mode.1.clone(),
                        &by_hwnd,
                        &hwnd_by_win,
                    );
                    let modes = snap.binding_modes_json();
                    ws.update_snapshot(snap);
                    ws.publish_event("binding_modes_changed", modes);
                }
            }

            // Bar commands and keyboard shortcuts use the same transition path.
            let mut bar_commands = compat_rx.try_iter().peekable();
            while let Some(action) = bar_commands.next() {
                last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                let model = controller.model();
                let monitor = model.focused_monitor();
                let workspace = model.active_workspace(monitor).expect("focused monitor");
                let command = match action {
                    CompatCommand::Direct(command) => command,
                    CompatCommand::SendToWorkspace { ref name }
                    | CompatCommand::FocusWorkspace { ref name }
                    | CompatCommand::MoveToWorkspace { ref name } => {
                        let snap = build_bar_snapshot(model, &by_hwnd, &hwnd_by_win);
                        let Some((mon, workspace)) = config
                            .workspaces
                            .iter()
                            .find(|p| p.name == *name)
                            .map(|p| (p.monitor.unwrap_or(monitor), p.workspace))
                            .or_else(|| snap.resolve_workspace_name(name))
                        else {
                            continue;
                        };
                        if matches!(action, CompatCommand::SendToWorkspace { .. }) {
                            ManagerCommand::SendToWorkspace {
                                monitor: Some(mon),
                                workspace,
                            }
                        } else if matches!(action, CompatCommand::FocusWorkspace { .. }) {
                            ManagerCommand::SwitchWorkspace {
                                monitor: Some(mon),
                                workspace,
                            }
                        } else {
                            ManagerCommand::MoveAndFollow {
                                window: None,
                                monitor: Some(mon),
                                workspace,
                            }
                        }
                    }
                    CompatCommand::FocusNextWorkspace | CompatCommand::FocusPrevWorkspace => {
                        let count = (model.open_workspace_count(monitor) as u8).max(1);
                        let steps = if matches!(action, CompatCommand::FocusPrevWorkspace) {
                            count - 1
                        } else {
                            1
                        };
                        ManagerCommand::SwitchWorkspace {
                            monitor: Some(monitor),
                            workspace: (workspace - 1 + steps) % count + 1,
                        }
                    }
                    CompatCommand::SetLayout(mode) => ManagerCommand::SetLayoutMode {
                        monitor,
                        workspace,
                        mode,
                    },
                    CompatCommand::CycleLayout { reverse } => {
                        ManagerCommand::CycleLayout { reverse }
                    }
                    CompatCommand::MoveDirection(direction) => {
                        ManagerCommand::MoveDirection { direction }
                    }
                    CompatCommand::FocusDirection(direction) => {
                        ManagerCommand::FocusDirection { direction }
                    }
                    CompatCommand::Resize {
                        axis,
                        delta_percent,
                    } => ManagerCommand::Resize {
                        axis,
                        delta_percent,
                    },
                    CompatCommand::ToggleTilingDirection => ManagerCommand::ToggleSplitAxis,
                    CompatCommand::ToggleFloating => ManagerCommand::ToggleFloating,
                    CompatCommand::ToggleFullscreen => ManagerCommand::ToggleFullscreen,
                    CompatCommand::ToggleMinimized => ManagerCommand::ToggleMinimized,
                    CompatCommand::TogglePause => ManagerCommand::TogglePause,
                    CompatCommand::ReloadConfig => {
                        reload_requested = true;
                        continue;
                    }
                    CompatCommand::Redraw => {
                        let highlighted = hover.highlighted(
                            controller.model().focused_window(),
                            config.appearance.hover_highlight,
                        );
                        reapply_visible_bounds(&mut controller, &by_hwnd, highlighted, &config);
                        continue;
                    }
                    CompatCommand::Exit => {
                        shutdown_flag.store(true, Ordering::Release);
                        break;
                    }
                };
                let command = batch_moves(model, command, &mut bar_commands, |next| match next {
                    CompatCommand::MoveDirection(direction) => {
                        Some(ManagerCommand::MoveDirection {
                            direction: *direction,
                        })
                    }
                    CompatCommand::Direct(c) => Some(*c),
                    _ => None,
                });
                execute_and_animate(
                    &mut controller,
                    &mut renderer,
                    &pacer,
                    &hwnd_by_win,
                    &by_hwnd,
                    &config,
                    bar_ws.as_ref(),
                    &mut bars_child,
                    command,
                    command_start_ns(command, now_ns, origin),
                    &mut pending_focus,
                    &mut pending_decorations,
                    &mut hover,
                    &mut last_foreground,
                );
            }

            // 3. Drain WinEvents & system display/power broadcasts.
            while let Some(ev) = pending_hides.next_event(&sys_rx, &by_hwnd, now_ms) {
                if matches!(ev, SystemEvent::DisplayChanged | SystemEvent::PowerResume) {
                    refresh_at = Some(now_ms.saturating_add(150));
                    if matches!(ev, SystemEvent::DisplayChanged) {
                        continue;
                    }
                }
                handle_system_event(
                    ev,
                    &mut controller,
                    &mut renderer,
                    &pacer,
                    &rules,
                    &config,
                    bar_ws.as_ref(),
                    &mut bars_child,
                    &mut next_win_id,
                    &mut by_hwnd,
                    &mut hwnd_by_win,
                    now_ns,
                    &mut pending_focus,
                    &mut pending_decorations,
                    &mut hover,
                    &mut last_foreground,
                );
            }

            if refresh_at.is_some_and(|due| now_ms >= due)
                && !controller.model().is_paused()
                && controller.model().dragging_window().is_none()
            {
                refresh_at = None;
                match inspect_displays(config.gap_config()) {
                    Ok(report) if report.displays == last_displays && !placement_pending => {}
                    Ok(report) if let Some(next) = desktop_model(&report.displays, &config) => {
                        let reconciled = refreshed_model(
                            controller.model(),
                            &last_displays,
                            next,
                            &report.displays,
                            &mut disconnected,
                        );
                        if let Some(mut model) = reconciled {
                            model.configure_profiles(
                                &config,
                                tabs_available(&config, bar_ws.as_ref()),
                            );
                            renderer.cancel_and_hide();
                            pacer.set_active(false);
                            renderer.clear_capture();
                            pending_focus = None;
                            launcher_focus = None;
                            hover.clear();
                            let focus = controller
                                .backend()
                                .foreground_hwnd()
                                .is_some_and(|h| by_hwnd.contains_key(&h));
                            let placement =
                                controller.install_desktop(model, config.motion, now_ns, focus);
                            placement_pending = placement.is_err();
                            if let Err(err) = placement {
                                eprintln!("Display placement failed: {err}");
                                refresh_at = Some(now_ms.saturating_add(1000));
                            }
                            if last_displays != report.displays {
                                last_displays = report.displays;
                                renderer.rebuild(&last_displays, &config);
                            }
                            sync_visible_windows(controller.model(), &mut renderer);
                            let focused = controller.model().focused_window();
                            apply_all_decorations(&mut controller, &by_hwnd, focused, &config);
                            last_foreground = controller.backend().foreground_hwnd();
                            ensure_bars(
                                &mut bars_child,
                                controller.model(),
                                &config,
                                bar_ws.as_ref(),
                            );
                            if !placement_pending && let Some(ws) = bar_ws.as_ref() {
                                ws.update_snapshot(build_bar_snapshot(
                                    controller.model(),
                                    &by_hwnd,
                                    &hwnd_by_win,
                                ));
                                ws.publish_event("monitor_updated", json!({}));
                            }
                        } else {
                            refresh_at = Some(now_ms.saturating_add(1000));
                        }
                    }
                    _ => refresh_at = Some(now_ms.saturating_add(1000)),
                }
            }
            // 4. Drain named-pipe CLI IPC requests.
            let previous_paused = controller.model().is_paused();
            let previous = Arc::clone(&config);
            let ipc_outcome = drain_ipc_requests(
                &ipc_rx,
                reload_requested,
                &mut controller,
                &renderer,
                &mut config,
                &mut rules,
                &kb_hook,
                &by_hwnd,
                config_path.as_deref(),
                &shutdown_flag,
            );
            let reset_previews = ipc_outcome.reset_previews;

            if ipc_outcome.reloaded {
                supersede_reload(&mut pending_reload);
                if !config.appearance.hover_highlight {
                    hover.clear();
                    hover_dirty = false;
                }
                let ignored_hwnds: Vec<isize> = by_hwnd
                    .iter_mut()
                    .filter_map(|(&hwnd, meta)| {
                        let decision = rules.decide(&meta.identity());
                        meta.float_options = decision.float_options();
                        (decision.action == WindowRuleAction::Ignore).then_some(hwnd)
                    })
                    .collect();
                for hwnd in ignored_hwnds {
                    unmanage_window(
                        hwnd,
                        true,
                        &mut controller,
                        &mut renderer,
                        &pacer,
                        &mut by_hwnd,
                        &mut hwnd_by_win,
                        &config,
                        bar_ws.as_ref(),
                        &mut bars_child,
                        now_ns,
                        &mut pending_focus,
                        &mut pending_decorations,
                        &mut hover,
                        &mut last_foreground,
                    );
                }
                let highlighted = hover.highlighted(
                    controller.model().focused_window(),
                    config.appearance.hover_highlight,
                );
                apply_all_decorations(&mut controller, &by_hwnd, highlighted, &config);
            }

            let layout_changed = ipc_outcome.reloaded
                && (placement_pending
                    || previous.layout != config.layout
                    || previous.auto_layouts != config.auto_layouts
                    || previous.gaps != config.gaps
                    || previous.workspaces != config.workspaces
                    || previous.appearance != config.appearance);
            if reset_previews
                || layout_changed
                || (renderer.is_visible()
                    && !controller.has_active_previews()
                    && !renderer.has_post_slide_hold())
            {
                renderer.cancel_and_hide();
                controller.cancel_previews();
                pacer.set_active(false);
                renderer.clear_capture();
            }
            if previous.motion != config.motion || previous.appearance != config.appearance {
                renderer.reconfigure_or_switch(&last_displays, &config);
                sync_visible_windows(controller.model(), &mut renderer);
            }
            if ipc_outcome.reloaded
                && let Some(ws) = &bar_ws
            {
                ws.set_appearance(&config.appearance);
            }
            let mut placement_error = None;
            if layout_changed {
                let mut next = controller.model().clone();
                apply_layout_defaults(&mut next, Some(&previous.layout), &config);
                next.configure_profiles(&config, tabs_available(&config, bar_ws.as_ref()));
                let placement = controller.install_desktop(next, config.motion, now_ns, false);
                placement_pending = placement.is_err();
                if let Err(err) = placement {
                    eprintln!("Reload placement failed: {err}");
                    placement_error = Some(err);
                    refresh_at = Some(now_ms.saturating_add(1000));
                }
                sync_visible_windows(controller.model(), &mut renderer);
            }
            if let Some(reply) = ipc_outcome.reload_reply {
                if layout_changed && placement_error.is_none() {
                    pending_reload = Some(PendingReload {
                        reply,
                        deadline_ms: now_ms.saturating_add(1200),
                        targets: controller.pending_bounds(),
                    });
                } else {
                    let _ = reply.send(reload_response(placement_error));
                }
            }
            if (ipc_outcome.reloaded || previous_paused != controller.model().is_paused())
                && let Some(ws) = &bar_ws
            {
                ensure_bars(&mut bars_child, controller.model(), &config, Some(ws));
                ws.update_snapshot(build_bar_snapshot(
                    controller.model(),
                    &by_hwnd,
                    &hwnd_by_win,
                ));
                ws.publish_event("workspace_updated", json!({}));
            }

            // 4b. Share the throttled hit test for hover decoration and opt-in pointer focus.
            let mouse_moved = take_mouse_moved();
            if mouse_moved {
                hover_dirty = true;
            }
            let pointer_enabled =
                config.appearance.hover_highlight || config.layout.focus_follows_cursor;
            if !pointer_enabled {
                hover_dirty = false;
            }
            let hover_poll_eligible = pointer_enabled
                && !controller.model().is_paused()
                && controller.model().dragging_window().is_none()
                && !renderer.is_visible()
                && launcher_focus.is_none()
                && (!config.layout.focus_follows_cursor || pending_focus.is_none());
            if hover_dirty && hover_poll_eligible && hover.can_poll(now_ms) {
                hover_dirty = false;
                let fg_allows_hover = foreground.is_none_or(|fg| {
                    by_hwnd.contains_key(&fg)
                        || !is_managed_window_fullscreen(
                            &controller,
                            fg,
                            controller.model().focused_monitor(),
                        )
                });
                if fg_allows_hover && let Some(cursor) = cursor_position() {
                    let hit = Win32Backend::window_at_point(cursor.0, cursor.1)
                        .and_then(|hwnd| by_hwnd.get(&hwnd))
                        .filter(|meta| {
                            controller.backend().is_revealed(meta.fingerprint)
                                && !matches!(
                                    controller.model().window(meta.window_id).map(|w| w.mode),
                                    Some(WindowMode::NativeFullscreen { .. })
                                )
                        })
                        .map(|meta| meta.window_id);
                    let focused = controller.model().focused_window();
                    let changed = hover.update(cursor, hit, focused, now_ms);
                    if config.layout.focus_follows_cursor
                        && let Some(window) = hit
                        && Some(window) != focused
                        && changed.is_some()
                        && pending_focus.is_none()
                        && !mouse_pressed()
                        && controller.model().window(window).is_some_and(|w| {
                            controller.model().active_workspace(w.monitor) == Some(w.workspace)
                        })
                    {
                        execute_and_animate(
                            &mut controller,
                            &mut renderer,
                            &pacer,
                            &hwnd_by_win,
                            &by_hwnd,
                            &config,
                            bar_ws.as_ref(),
                            &mut bars_child,
                            ManagerCommand::FocusWindow { window },
                            now_ns,
                            &mut pending_focus,
                            &mut pending_decorations,
                            &mut hover,
                            &mut last_foreground,
                        );
                    } else if config.appearance.hover_highlight
                        && let Some((old_hi, new_hi)) = changed
                    {
                        for id in [old_hi, new_hi].into_iter().flatten() {
                            if let Some(meta) = hwnd_by_win.get(&id).and_then(|h| by_hwnd.get(h)) {
                                decorate(&mut controller, meta, new_hi, &config);
                                pending_decorations.schedule(id, now_ms);
                            }
                        }
                    }
                }
            }

            // 5. Apply redraw-readiness notifications and render compositor-clock-paced frames.
            let got_ready = renderer.drain_capture_events();
            if got_ready
                && renderer.try_launch_pending(
                    controller.timeline_mut(),
                    origin.elapsed().as_nanos() as u64,
                )
            {
                controller.sync_preview_watchdogs();
            }
            if got_ready && !controller.has_active_previews() && renderer.has_post_slide_hold() {
                renderer.tick_post_slide_hold(origin.elapsed().as_nanos() as u64);
                if !renderer.is_visible() {
                    pacer.set_active(false);
                    renderer.finish_capture();
                    last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                    last_seen_input_tick = last_input_tick_ms();
                    warm_visible_cache(
                        controller.model(),
                        &hwnd_by_win,
                        &mut renderer,
                        origin.elapsed().as_nanos() as u64,
                    );
                }
            }
            if tick_rx.try_recv().is_ok() {
                // Free the one-slot queue at dequeue. If a presentation spans
                // the next refresh, that tick can wake us as soon as we finish.
                pacer.complete_pending_frame();
                let frame_ns = origin.elapsed().as_nanos() as u64;
                controller.for_each_preview(|area, timeline| {
                    renderer.present_frame(timeline, frame_ns, area);
                });
                if !controller.has_active_previews() && renderer.has_post_slide_hold() {
                    if mouse_pressed() {
                        renderer.cancel_and_hide();
                        renderer.clear_capture();
                    } else {
                        renderer.tick_post_slide_hold(frame_ns);
                    }
                }
                if !renderer.is_visible() {
                    pacer.set_active(false);
                    renderer.finish_capture();
                    last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                    last_seen_input_tick = last_input_tick_ms();
                    warm_visible_cache(
                        controller.model(),
                        &hwnd_by_win,
                        &mut renderer,
                        origin.elapsed().as_nanos() as u64,
                    );
                }
            }

            // 6. Watchdog, bounded settle checks, and delayed border re-assertion.
            // Reassert Electron borders after the overlay retires. The first
            // decoration still happens immediately when focus changes.
            if !controller.model().is_paused() && !renderer.is_visible() {
                pending_decorations
                    .drain_due(origin.elapsed().as_millis() as u64, &mut due_decorations);
                let highlighted = hover.highlighted(
                    controller.model().focused_window(),
                    config.appearance.hover_highlight,
                );
                for &id in &due_decorations {
                    if let Some(meta) = hwnd_by_win.get(&id).and_then(|hwnd| by_hwnd.get(hwnd)) {
                        decorate(&mut controller, meta, highlighted, &config);
                    }
                }
            }
            let settle_interval_ms =
                if controller.has_pending_settle() || renderer.has_post_slide_hold() {
                    12
                } else {
                    25
                };
            if last_settle_poll.elapsed() >= Duration::from_millis(settle_interval_ms) {
                last_settle_poll = Instant::now();
                let settled = controller.poll_settle_checks(now_ms);
                settle_reload(&mut pending_reload, now_ms, |fp| {
                    let backend = controller.backend();
                    if !backend.is_window_valid(fp) {
                        return None;
                    }
                    backend.extended_frame_bounds(fp.hwnd)
                });
                for action in &settled {
                    if let crate::controller::SettleAction::RefusedSize { window, observed } =
                        *action
                    {
                        execute_and_animate(
                            &mut controller,
                            &mut renderer,
                            &pacer,
                            &hwnd_by_win,
                            &by_hwnd,
                            &config,
                            bar_ws.as_ref(),
                            &mut bars_child,
                            ManagerCommand::FloatRefusing {
                                window,
                                actual: observed,
                            },
                            now_ns,
                            &mut pending_focus,
                            &mut pending_decorations,
                            &mut hover,
                            &mut last_foreground,
                        );
                    }
                }
                if settled.iter().any(|a| {
                    matches!(
                        a,
                        crate::controller::SettleAction::FloatAdjusted { .. }
                            | crate::controller::SettleAction::LayoutAdjusted { .. }
                    )
                }) && let Some(ws) = bar_ws.as_ref()
                {
                    ws.update_snapshot(build_bar_snapshot(
                        controller.model(),
                        &by_hwnd,
                        &hwnd_by_win,
                    ));
                    ws.publish_event("workspace_updated", json!({}));
                }
                if !controller.has_active_previews() && renderer.has_post_slide_hold() {
                    if mouse_pressed() {
                        renderer.cancel_and_hide();
                        renderer.clear_capture();
                    } else {
                        renderer.tick_post_slide_hold(origin.elapsed().as_nanos() as u64);
                    }
                    if !renderer.is_visible() {
                        pacer.set_active(false);
                        renderer.finish_capture();
                        last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                        last_seen_input_tick = last_input_tick_ms();
                        warm_visible_cache(
                            controller.model(),
                            &hwnd_by_win,
                            &mut renderer,
                            origin.elapsed().as_nanos() as u64,
                        );
                    }
                }
                if renderer.is_visible() {
                    last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                    last_seen_input_tick = last_input_tick_ms();
                    controller.poll_watchdogs(now_ms, |area| renderer.hide_preview(area));
                    if !renderer.is_visible() {
                        pacer.set_active(false);
                        renderer.clear_capture();
                    }
                } else if !controller.has_active_previews() {
                    // Detect in-app tab/document/scroll changes while idle so cached destination
                    // textures from earlier tabs/scroll positions never flash on the next resize.
                    let now_tick = unsafe { GetTickCount64() };
                    let inp_tick = last_input_tick_ms();
                    let passed_key_seq = crate::win32::hooks::passed_app_key_seq();
                    let cur_pos = cursor_position();
                    let outside_wm_suppression =
                        now_tick.saturating_sub(last_wm_activity_tick_ms) >= 350;
                    let user_acted_in_app = poll_idle_user_input(
                        &mut last_seen_input_tick,
                        &mut last_passed_key_seq,
                        inp_tick,
                        passed_key_seq,
                        outside_wm_suppression,
                        cur_pos == last_idle_cursor || mouse_pressed(),
                    );
                    if let Some(fg_hwnd) = foreground
                        && let Some(wid) = by_hwnd.get(&fg_hwnd).map(|meta| meta.window_id)
                    {
                        let title_refreshed = (!mouse_moved
                            || user_acted_in_app
                            || foreground != last_title_foreground)
                            && refresh_window_title(
                                fg_hwnd,
                                &controller,
                                &mut renderer,
                                &mut by_hwnd,
                                bar_ws.as_ref(),
                                &hwnd_by_win,
                            );
                        if title_refreshed
                            && by_hwnd.get(&fg_hwnd).is_some_and(|meta| {
                                matches!(rules.evaluate(&meta.identity()), WindowRuleAction::Ignore)
                            })
                        {
                            unmanage_window(
                                fg_hwnd,
                                true,
                                &mut controller,
                                &mut renderer,
                                &pacer,
                                &mut by_hwnd,
                                &mut hwnd_by_win,
                                &config,
                                bar_ws.as_ref(),
                                &mut bars_child,
                                now_ns,
                                &mut pending_focus,
                                &mut pending_decorations,
                                &mut hover,
                                &mut last_foreground,
                            );
                        } else if !title_refreshed && user_acted_in_app {
                            renderer.invalidate_user_content(wid);
                        }
                    }
                    last_title_foreground = foreground;
                    last_idle_cursor = cur_pos;
                    if let ActiveRenderer::Hybrid { compositor, .. } = &mut renderer {
                        compositor.expire_departures();
                        if compositor.cache_warm_due(now_ns) {
                            warm_visible_cache(
                                controller.model(),
                                &hwnd_by_win,
                                &mut renderer,
                                now_ns,
                            );
                        }
                    }
                    ensure_bars(
                        &mut bars_child,
                        controller.model(),
                        &config,
                        bar_ws.as_ref(),
                    );
                }
            }

            // Keyboard, window events and compositor ticks wake us immediately.
            if shutdown_flag.load(Ordering::Acquire) {
                break;
            }
            let wait_ms = if controller.has_pending_settle() || renderer.has_post_slide_hold() {
                12
            } else if renderer.is_visible() || pending_focus.is_some() {
                25
            } else {
                250
            };
            let now_wait_ms = origin.elapsed().as_millis() as u64;
            if controller.model().is_paused() || renderer.is_visible() || reset_previews {
                launcher_focus = None;
            }
            let wait_ms = launcher_focus
                .as_ref()
                .and_then(|g| g.expires_ms)
                .map_or(wait_ms, |end| {
                    end.saturating_sub(now_wait_ms).min(u64::from(wait_ms)) as u32
                });
            let wait_ms = refresh_at
                .filter(|&due| due > now_wait_ms)
                .map_or(wait_ms, |due| {
                    u64::from(wait_ms).min(due - now_wait_ms) as u32
                });
            let wait_ms = if pending_reload.is_some() {
                wait_ms.min(25)
            } else {
                wait_ms
            };
            let wait_ms = pending_hides.wait_ms(now_wait_ms, wait_ms);
            let wait_ms = if controller.model().is_paused() || renderer.is_visible() {
                wait_ms
            } else {
                pending_decorations.wait_ms(now_wait_ms, wait_ms)
            };
            let hover_wait_eligible = hover_dirty
                && pointer_enabled
                && !controller.model().is_paused()
                && controller.model().dragging_window().is_none()
                && !renderer.is_visible()
                && launcher_focus.is_none()
                && (!config.layout.focus_follows_cursor || pending_focus.is_none());
            let wait_ms = if hover_wait_eligible {
                hover.wait_ms(now_wait_ms, wait_ms)
            } else {
                wait_ms
            };
            unsafe {
                MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }

        // Guaranteed clean teardown: stop pacer, hide overlays, uncloak all hidden windows.
        pacer.set_active(false);
        renderer.clear_capture();
        renderer.cancel_and_hide();
        drop(bar_ws);
        if let Some(mut child) = bars_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let saved = Session::capture(
            controller.model(),
            &display_keys(&last_displays),
            window_identities(&by_hwnd),
        )
        .with_detached(&disconnected);
        let unrestored_styles = controller.backend_mut().restore_styles();
        let report = controller.emergency_stop_and_restore();
        if let Err(err) = saved.save(&session_path) {
            eprintln!("Could not save session: {err}");
        }
        println!(
            "MotionWM session ended (restored={}, skipped_stale={}, failed={}, unrestored_styles={}).",
            report.restored, report.skipped_stale, report.failed, unrestored_styles
        );
        Ok(())
    }

    fn window_identities(by_hwnd: &HashMap<isize, ManagedMeta>) -> HashMap<WindowId, Identity> {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        by_hwnd
            .values()
            .filter_map(|meta| {
                let handle = meta.fingerprint;
                if Win32Backend::current_pid(handle.hwnd) != Some(handle.pid) {
                    return None;
                }
                let process =
                    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, handle.pid) }
                        .ok()?;
                let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
                let valid = unsafe {
                    GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user)
                };
                let _ = unsafe { CloseHandle(process) };
                valid.ok()?;
                let started =
                    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
                Some((
                    meta.window_id,
                    Identity {
                        handle,
                        started,
                        class: meta.bar_meta.class_name.clone(),
                    },
                ))
            })
            .collect()
    }

    fn display_keys(displays: &[DisplayInfo]) -> Vec<String> {
        displays
            .iter()
            .map(|d| {
                if d.stable_id.is_empty()
                    || displays
                        .iter()
                        .filter(|other| other.stable_id == d.stable_id)
                        .count()
                        > 1
                {
                    d.device_name.clone()
                } else {
                    d.stable_id.clone()
                }
            })
            .collect()
    }

    fn desktop_model(displays: &[DisplayInfo], config: &MotionConfig) -> Option<WorkspaceModel> {
        if displays
            .iter()
            .any(|d| d.work_rect.is_empty() || d.monitor_rect.is_empty())
        {
            return None;
        }
        let primary = displays.iter().position(|d| d.is_primary).unwrap_or(0);
        let specs = displays
            .iter()
            .map(|d| d.to_monitor_spec(1, config.gap_config()))
            .collect();
        let mut model = WorkspaceModel::new(specs, primary).ok()?;
        apply_layout_defaults(&mut model, None, config);
        Some(model)
    }

    fn sync_visible_windows(model: &WorkspaceModel, renderer: &mut ActiveRenderer) {
        let mut placements = Vec::with_capacity(16);
        model.collect_visible_placements(&mut placements);
        let visible_ids: Vec<WindowId> = placements.into_iter().map(|p| p.window).collect();
        renderer.set_visible_windows(&visible_ids);
    }

    fn warm_visible_cache(
        model: &WorkspaceModel,
        hwnd_by_win: &HashMap<WindowId, isize>,
        renderer: &mut ActiveRenderer,
        now_ns: u64,
    ) {
        if !renderer.can_warm_cache() {
            return;
        }
        let mut placements = Vec::with_capacity(16);
        model.collect_visible_placements(&mut placements);
        let visible: Vec<(WindowId, isize, Rect)> = placements
            .into_iter()
            .filter(|p| {
                !matches!(
                    model.window(p.window).map(|w| w.mode),
                    Some(WindowMode::NativeFullscreen { .. })
                )
            })
            .filter_map(|p| {
                hwnd_by_win
                    .get(&p.window)
                    .map(|&hwnd| (p.window, hwnd, p.rect))
            })
            .collect();
        renderer.warm_visible_windows(&visible, now_ns);
    }

    #[allow(clippy::too_many_arguments)]
    fn clear_hover_highlight(
        hover: &mut HoverHighlight,
        controller: &mut Controller<Win32Backend>,
        hwnd_by_win: &HashMap<WindowId, isize>,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        config: &MotionConfig,
        pending_decorations: &mut PendingDecorations,
        now_ms: u64,
    ) {
        if let Some(prev_hovered) = hover.clear() {
            let focused = controller.model().focused_window();
            let highlighted = hover.highlighted(focused, config.appearance.hover_highlight);
            for id in [Some(prev_hovered), focused].into_iter().flatten() {
                if let Some(meta) = hwnd_by_win.get(&id).and_then(|h| by_hwnd.get(h)) {
                    decorate(controller, meta, highlighted, config);
                    pending_decorations.schedule(id, now_ms);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_and_animate(
        controller: &mut Controller<Win32Backend>,
        renderer: &mut ActiveRenderer,
        pacer: &CompositorPacer,
        hwnd_by_win: &HashMap<WindowId, isize>,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        config: &MotionConfig,
        bar_ws: Option<&CompatWsServer>,
        bars_child: &mut Option<std::process::Child>,
        command: ManagerCommand,
        now_ns: u64,
        pending_focus: &mut Option<PendingFocus>,
        pending_decorations: &mut PendingDecorations,
        hover: &mut HoverHighlight,
        last_foreground: &mut Option<isize>,
    ) -> bool {
        let background_route = matches!(command, ManagerCommand::RouteWindow { handle, .. }
            if controller.backend().foreground_hwnd() != Some(handle.hwnd));
        if matches!(command, ManagerCommand::ToggleMinimized) {
            clear_hover_highlight(
                hover,
                controller,
                hwnd_by_win,
                by_hwnd,
                config,
                pending_decorations,
                now_ns / 1_000_000,
            );
            // Keep minimized apps in the taskbar. Workspace hiding would make them unreachable.
            use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindowAsync};
            if !controller.model().is_paused()
                && let Some(id) = controller.model().focused_window()
                && let Some(window) = controller.model().window(id)
                && let Some(fp) = window.handle
                && controller.backend().is_window_valid(fp)
            {
                renderer.evict_hidden_windows(&[id]);
                let _ = unsafe { ShowWindowAsync(HWND(fp.hwnd as *mut _), SW_MINIMIZE) };
            }
            return true;
        }
        if matches!(command, ManagerCommand::CloseWindow { window: None }) {
            clear_hover_highlight(
                hover,
                controller,
                hwnd_by_win,
                by_hwnd,
                config,
                pending_decorations,
                now_ns / 1_000_000,
            );
            // A close request can be declined, e.g. by an unsaved document.
            if !controller.model().is_paused()
                && let Some(hwnd) = controller.backend().foreground_hwnd()
                && let Some(meta) = by_hwnd.get(&hwnd)
                && controller.backend().is_window_valid(meta.fingerprint)
            {
                let _ = unsafe {
                    PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0))
                };
            }
            return true;
        }
        let prev_hovered = hover.clear();
        let workspace_area = command
            .workspace_switch(controller.model())
            .map(|(m, _)| m)
            .or_else(|| command.scroll_step(controller.model()).map(|(m, _)| m))
            .and_then(|monitor| controller.model().monitor_spec(monitor))
            .map(|spec| spec.work_rect);
        if config.motion.uses_compositor_slides() {
            controller.for_each_preview(|preview_area, timeline| {
                if preview_area == workspace_area
                    || workspace_area.is_none()
                    || preview_area.is_none()
                {
                    renderer.sync_composed(preview_area, timeline, now_ns);
                }
            });
        }
        let previous_layout = active_layout(controller.model());
        let dragged = controller.model().dragging_window();
        let result = controller.execute_with_preview_meta(
            command,
            now_ns,
            |timeline, targets, kind, focused_window| {
                if renderer.mode() == crate::config::RendererMode::Hybrid
                    && native_terminal_reshape(command, kind, targets, hwnd_by_win, by_hwnd)
                {
                    renderer.cancel_and_hide();
                    timeline.cancel();
                    return;
                }
                // Wait for the compositor concurrently with visual setup.
                if !matches!(renderer.mode(), crate::config::RendererMode::Native) {
                    pacer.set_active(true);
                }
                if !renderer.prepare_transition(
                    timeline,
                    now_ns,
                    workspace_area,
                    targets,
                    hwnd_by_win,
                    focused_window,
                    kind,
                    matches!(command, ManagerCommand::Resize { .. }),
                ) {
                    timeline.cancel();
                }
            },
        );
        let transition = match result {
            Ok(transition) => transition,
            Err(err) => {
                eprintln!("MotionWM command failed: {err}");
                renderer.cancel_and_hide();
                controller.cancel_previews();
                pacer.set_active(false);
                renderer.clear_capture();
                if let Some(prev_hov) = prev_hovered {
                    let focused = controller.model().focused_window();
                    let highlighted = hover.highlighted(focused, config.appearance.hover_highlight);
                    let err_ms = now_ns / 1_000_000;
                    for id in [Some(prev_hov), focused].into_iter().flatten() {
                        if let Some(meta) = hwnd_by_win.get(&id).and_then(|h| by_hwnd.get(h)) {
                            decorate(controller, meta, highlighted, config);
                            pending_decorations.schedule(id, err_ms);
                        }
                    }
                }
                return false;
            }
        };

        sync_visible_windows(controller.model(), renderer);
        let hidden_resized = controller.take_hidden_resized_windows();
        if !hidden_resized.is_empty() {
            renderer.mark_pending_hidden_paint(&hidden_resized);
        }
        let hidden_windows: Vec<WindowId> = transition
            .visibility_changes
            .iter()
            .filter(|c| c.after == crate::layout::Visibility::Hidden)
            .map(|c| c.window)
            .collect();
        // remove_source already evicts closed/minimized windows. Keep the
        // survivors' WGC sessions available for the resize immediately below.
        if matches!(command, ManagerCommand::TogglePause) {
            renderer.clear_capture();
        } else if !hidden_windows.is_empty() {
            renderer.evict_hidden_windows(&hidden_windows);
        }
        if controller.timeline().generation() == transition.generation {
            renderer.after_placement(
                transition.generation,
                controller.timeline_mut(),
                workspace_area,
                hwnd_by_win,
                &hidden_windows,
            );
        } else if workspace_area.is_some() && !renderer.has_active_validation_plans() {
            renderer.finish_capture();
        }

        // Shell-less windows use SWP_HIDEWINDOW. Their DWM sources can turn
        // into icon placeholders, so expose the native result immediately.
        if renderer.is_visible()
            && transition.visibility_changes.iter().any(|change| {
                change.after == crate::layout::Visibility::Hidden
                    && hwnd_by_win.get(&change.window).is_some_and(|&hwnd| {
                        !unsafe {
                            windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(
                                hwnd as *mut _,
                            ))
                        }
                        .as_bool()
                    })
            })
        {
            renderer.hide_preview(workspace_area);
            controller.cancel_preview(workspace_area);
        }
        let layout_or_visibility_changed =
            transition.before != transition.after || !transition.visibility_changes.is_empty();
        if renderer.is_visible()
            && !controller.has_active_previews()
            && (layout_or_visibility_changed || !renderer.has_post_slide_hold())
        {
            renderer.cancel_and_hide();
            renderer.clear_capture();
        }
        if !renderer.is_visible() {
            pacer.set_active(false);
            renderer.finish_capture();
        }
        let now_ms = now_ns / 1_000_000;
        let highlighted = hover.highlighted(
            transition.focused_window_after,
            config.appearance.hover_highlight,
        );
        let mut decorated = [None; 8];
        let mut decorated_len = 0usize;
        let mut schedule_decorate = |id: WindowId, controller: &mut Controller<Win32Backend>| {
            if decorated[..decorated_len].contains(&Some(id)) {
                return;
            }
            if let Some(meta) = hwnd_by_win.get(&id).and_then(|hwnd| by_hwnd.get(hwnd)) {
                decorated[decorated_len] = Some(id);
                decorated_len += 1;
                decorate(controller, meta, highlighted, config);
                pending_decorations.schedule(id, now_ms);
            }
        };
        if let Some(prev_hov) = prev_hovered {
            schedule_decorate(prev_hov, controller);
            if let Some(after) = transition.focused_window_after {
                schedule_decorate(after, controller);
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
                schedule_decorate(id, controller);
            }
        } else if let Some(after) = transition.focused_window_after
            && matches!(
                command,
                ManagerCommand::SwitchWorkspace { .. }
                    | ManagerCommand::ToggleFloating
                    | ManagerCommand::ToggleFullscreen
                    | ManagerCommand::MoveWorkspace { .. }
                    | ManagerCommand::MoveAndFollow { .. }
                    | ManagerCommand::FocusWindow { .. }
                    | ManagerCommand::FocusDirection { .. }
            )
        {
            schedule_decorate(after, controller);
        }
        if let ManagerCommand::OpenWindow { window, .. }
        | ManagerCommand::RouteWindow { window, .. } = command
            && Some(window) != transition.focused_window_after
        {
            schedule_decorate(window, controller);
        }
        if let ManagerCommand::SetNativeFullscreen { window, .. }
        | ManagerCommand::FloatRefusing { window, .. } = command
        {
            schedule_decorate(window, controller);
        }

        ensure_bars(bars_child, controller.model(), config, bar_ws);
        if let Some(ws) = bar_ws {
            let snap = build_bar_snapshot(controller.model(), by_hwnd, hwnd_by_win);
            let payload = match command {
                ManagerCommand::TogglePause => {
                    json!({ "isPaused": controller.model().is_paused() })
                }
                _ => json!({}),
            };
            ws.update_snapshot(snap);
            let (extras, event_name) = bar_events(
                command,
                &transition,
                dragged,
                workspace_area.is_some(),
                previous_layout != active_layout(controller.model()),
            );
            for event in extras.into_iter().flatten() {
                ws.publish_event(event, json!({}));
            }
            ws.publish_event(event_name, payload);
        }

        if suppress_foreground(command, &transition, background_route) {
            let target_win = transition.focused_window_after;
            let target_hwnd = target_win.and_then(|id| hwnd_by_win.get(&id).copied());
            *pending_focus = Some(PendingFocus::new(
                target_hwnd,
                target_win,
                now_ns / 1_000_000,
            ));
        }
        *last_foreground = controller.backend().foreground_hwnd();
        true
    }

    fn refresh_window_title(
        hwnd: isize,
        controller: &Controller<Win32Backend>,
        renderer: &mut ActiveRenderer,
        by_hwnd: &mut HashMap<isize, ManagedMeta>,
        bar_ws: Option<&CompatWsServer>,
        hwnd_by_win: &HashMap<WindowId, isize>,
    ) -> bool {
        let Some(meta) = by_hwnd.get_mut(&hwnd) else {
            return false;
        };
        if !controller.backend().is_window_valid(meta.fingerprint) {
            return false;
        }
        let Some(new_title) = Win32Backend::window_title(hwnd) else {
            return false;
        };
        if new_title == meta.bar_meta.title {
            return false;
        }
        let wid = meta.window_id;
        meta.bar_meta.title = new_title;
        renderer.invalidate_user_content(wid);
        if let Some(ws) = bar_ws {
            ws.update_snapshot(build_bar_snapshot(controller.model(), by_hwnd, hwnd_by_win));
            let event = if controller.model().focused_window() == Some(wid) {
                "focus_changed"
            } else {
                "workspace_updated"
            };
            ws.publish_event(event, json!({}));
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn unmanage_window(
        hwnd: isize,
        restore_decorations: bool,
        controller: &mut Controller<Win32Backend>,
        renderer: &mut ActiveRenderer,
        pacer: &CompositorPacer,
        by_hwnd: &mut HashMap<isize, ManagedMeta>,
        hwnd_by_win: &mut HashMap<WindowId, isize>,
        config: &MotionConfig,
        bar_ws: Option<&CompatWsServer>,
        bars_child: &mut Option<std::process::Child>,
        now_ns: u64,
        pending_focus: &mut Option<PendingFocus>,
        pending_decorations: &mut PendingDecorations,
        hover: &mut HoverHighlight,
        last_foreground: &mut Option<isize>,
    ) {
        let Some(meta) = by_hwnd.remove(&hwnd) else {
            return;
        };
        let id = meta.window_id;
        let fp = meta.fingerprint;
        hwnd_by_win.remove(&id);
        pending_decorations.remove(id);
        if !restore_decorations {
            renderer.stage_exit_source(controller.model(), id, fp);
        }
        renderer.remove_source(id, |area| controller.cancel_preview(Some(area)));
        controller.backend_mut().restore_style(fp);
        if restore_decorations && controller.backend().is_window_valid(fp) {
            let _ = controller.backend_mut().reset_decorations(fp);
        }
        execute_and_animate(
            controller,
            renderer,
            pacer,
            hwnd_by_win,
            by_hwnd,
            config,
            bar_ws,
            bars_child,
            ManagerCommand::CloseWindow { window: Some(id) },
            now_ns,
            pending_focus,
            pending_decorations,
            hover,
            last_foreground,
        );
        if let Some(ws) = bar_ws {
            ws.publish_event("window_unmanaged", json!({ "handle": hwnd }));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_system_event(
        ev: SystemEvent,
        controller: &mut Controller<Win32Backend>,
        renderer: &mut ActiveRenderer,
        pacer: &CompositorPacer,
        rules: &RuleEngine,
        config: &MotionConfig,
        bar_ws: Option<&CompatWsServer>,
        bars_child: &mut Option<std::process::Child>,
        next_win_id: &mut u32,
        by_hwnd: &mut HashMap<isize, ManagedMeta>,
        hwnd_by_win: &mut HashMap<WindowId, isize>,
        now_ns: u64,
        pending_focus: &mut Option<PendingFocus>,
        pending_decorations: &mut PendingDecorations,
        hover: &mut HoverHighlight,
        last_foreground: &mut Option<isize>,
    ) {
        let now_ms = now_ns / 1_000_000;
        // WinEvents are hints. A destroyed HWND may already belong to a new
        // process, and an old hide can arrive after a workspace was restored.
        if let SystemEvent::WindowHidden { hwnd }
        | SystemEvent::WindowDestroyed { hwnd }
        | SystemEvent::WindowShown { hwnd }
        | SystemEvent::WindowUncloaked { hwnd }
        | SystemEvent::Unminimized { hwnd } = ev
            && let Some(meta) = by_hwnd.get(&hwnd)
        {
            let fp = meta.fingerprint;
            if !controller.backend().is_window_valid(fp)
                || (matches!(ev, SystemEvent::WindowHidden { .. })
                    && controller.should_unmanage_hidden(fp))
            {
                unmanage_window(
                    hwnd,
                    false,
                    controller,
                    renderer,
                    pacer,
                    by_hwnd,
                    hwnd_by_win,
                    config,
                    bar_ws,
                    bars_child,
                    now_ns,
                    pending_focus,
                    pending_decorations,
                    hover,
                    last_foreground,
                );
            }
        }
        match ev {
            SystemEvent::WindowShown { hwnd }
            | SystemEvent::WindowUncloaked { hwnd }
            | SystemEvent::Unminimized { hwnd } => {
                if let Some(meta) = by_hwnd.get(&hwnd) {
                    if controller
                        .model()
                        .window(meta.window_id)
                        .is_some_and(|w| matches!(w.mode, WindowMode::Minimized { .. }))
                        && controller.backend().is_revealed(meta.fingerprint)
                    {
                        execute_and_animate(
                            controller,
                            renderer,
                            pacer,
                            hwnd_by_win,
                            by_hwnd,
                            config,
                            bar_ws,
                            bars_child,
                            ManagerCommand::FocusWindow {
                                window: meta.window_id,
                            },
                            now_ns,
                            pending_focus,
                            pending_decorations,
                            hover,
                            last_foreground,
                        );
                    }
                    if matches!(ev, SystemEvent::WindowUncloaked { .. }) && !renderer.is_visible() {
                        warm_visible_cache(controller.model(), hwnd_by_win, renderer, now_ns);
                    }
                    return;
                }
                if let Some(win) = controller.backend().inspect_window(hwnd) {
                    let decision = rules.decide(&win.identity);
                    let action = decision.action;
                    if matches!(action, WindowRuleAction::Ignore) {
                        return;
                    }
                    let win_id = WindowId(*next_win_id);
                    *next_win_id += 1;
                    let mon_idx = monitor_for_rect(controller.model(), win.rect);
                    let floating = float_bounds(
                        action,
                        win.rect,
                        mon_idx
                            .and_then(|i| controller.model().monitor_usable_rect(i))
                            .unwrap_or(win.rect),
                        decision.float_options(),
                    );
                    if win.is_minimized || controller.model().is_paused() {
                        return;
                    }
                    let resolved_mon =
                        mon_idx.unwrap_or_else(|| controller.model().focused_monitor());
                    let already_fullscreen =
                        is_managed_window_fullscreen(controller, hwnd, resolved_mon);
                    hwnd_by_win.insert(win_id, hwnd);
                    by_hwnd.insert(
                        hwnd,
                        ManagedMeta {
                            window_id: win_id,
                            fingerprint: win.fingerprint,
                            drag_pointer: None,
                            identity_at_open: win.identity.clone(),
                            float_options: decision.float_options(),
                            had_caption: Win32Backend::window_has_caption(hwnd),
                            bar_meta: BarWindowMeta {
                                process_name: win.identity.process_name,
                                class_name: win.identity.class_name,
                                title: win.identity.title,
                            },
                        },
                    );
                    if already_fullscreen {
                        renderer.hide_preview(None);
                        controller.cancel_preview(None);
                        if let Some(area) = controller
                            .model()
                            .monitor_spec(resolved_mon)
                            .map(|s| s.work_rect)
                        {
                            renderer.hide_preview(Some(area));
                            controller.cancel_preview(Some(area));
                        }
                        if !renderer.is_visible() {
                            pacer.set_active(false);
                            renderer.clear_capture();
                        }
                        if controller
                            .model_mut()
                            .open_window(win_id, Some(win.fingerprint), mon_idx, None, floating)
                            .is_ok()
                        {
                            let _ = controller.model_mut().set_native_fullscreen(win_id, true);
                            let _ = controller.model_mut().bump_generation();
                            hover.clear();
                            let highlighted = hover.highlighted(
                                controller.model().focused_window(),
                                config.appearance.hover_highlight,
                            );
                            reapply_visible_bounds(controller, by_hwnd, highlighted, config);
                            sync_visible_windows(controller.model(), renderer);
                            if let Some(ws) = bar_ws {
                                ws.update_snapshot(build_bar_snapshot(
                                    controller.model(),
                                    by_hwnd,
                                    hwnd_by_win,
                                ));
                            }
                        }
                    } else {
                        let command = if let Some((monitor, workspace)) =
                            action.destination(resolved_mon, controller.model().monitor_count())
                        {
                            ManagerCommand::RouteWindow {
                                window: win_id,
                                handle: win.fingerprint,
                                monitor,
                                workspace,
                            }
                        } else {
                            ManagerCommand::OpenWindow {
                                window: win_id,
                                handle: Some(win.fingerprint),
                                monitor: mon_idx,
                                workspace: None,
                                floating,
                            }
                        };
                        execute_and_animate(
                            controller,
                            renderer,
                            pacer,
                            hwnd_by_win,
                            by_hwnd,
                            config,
                            bar_ws,
                            bars_child,
                            command,
                            now_ns,
                            pending_focus,
                            pending_decorations,
                            hover,
                            last_foreground,
                        );
                    }
                    if controller.model().window(win_id).is_none() {
                        hwnd_by_win.remove(&win_id);
                        by_hwnd.remove(&hwnd);
                    } else if let Some(ws) = bar_ws {
                        ws.publish_event("window_managed", json!({ "handle": hwnd }));
                    }
                }
            }
            SystemEvent::WindowTitleChanged { hwnd } => {
                if refresh_window_title(hwnd, controller, renderer, by_hwnd, bar_ws, hwnd_by_win)
                    && by_hwnd.get(&hwnd).is_some_and(|meta| {
                        matches!(rules.evaluate(&meta.identity()), WindowRuleAction::Ignore)
                    })
                {
                    unmanage_window(
                        hwnd,
                        true,
                        controller,
                        renderer,
                        pacer,
                        by_hwnd,
                        hwnd_by_win,
                        config,
                        bar_ws,
                        bars_child,
                        now_ns,
                        pending_focus,
                        pending_decorations,
                        hover,
                        last_foreground,
                    );
                }
            }
            SystemEvent::Minimized { hwnd } => {
                if let Some(meta) = by_hwnd.get(&hwnd)
                    && controller.backend().is_window_valid(meta.fingerprint)
                {
                    renderer.remove_source(meta.window_id, |area| {
                        controller.cancel_preview(Some(area))
                    });
                    execute_and_animate(
                        controller,
                        renderer,
                        pacer,
                        hwnd_by_win,
                        by_hwnd,
                        config,
                        bar_ws,
                        bars_child,
                        ManagerCommand::MinimizeWindow {
                            window: meta.window_id,
                        },
                        now_ns,
                        pending_focus,
                        pending_decorations,
                        hover,
                        last_foreground,
                    );
                }
            }
            // The hook wakes the message loop. Focus is sampled before dispatch.
            // Refresh stale (>30 s) resting snapshots opportunistically while idle.
            SystemEvent::ForegroundChanged { .. } => {
                if !renderer.is_visible() {
                    warm_visible_cache(controller.model(), hwnd_by_win, renderer, now_ns);
                }
            }
            SystemEvent::MoveSizeStart { hwnd } => {
                clear_hover_highlight(
                    hover,
                    controller,
                    hwnd_by_win,
                    by_hwnd,
                    config,
                    pending_decorations,
                    now_ms,
                );
                if let Some(meta) = by_hwnd.get_mut(&hwnd)
                    && !controller.model().is_paused()
                    && controller.backend().is_revealed(meta.fingerprint)
                    && controller
                        .execute_command(
                            ManagerCommand::BeginUserDrag {
                                window: meta.window_id,
                            },
                            now_ns,
                        )
                        .is_ok()
                {
                    meta.drag_pointer = if mouse_pressed() {
                        cursor_position()
                    } else {
                        None
                    };
                    renderer.remove_source(meta.window_id, |area| {
                        controller.cancel_preview(Some(area))
                    });
                    renderer.clear_capture();
                    if !renderer.is_visible() {
                        pacer.set_active(false);
                    }
                }
            }
            SystemEvent::MoveSizeEnd { hwnd } => {
                if let Some(meta) = by_hwnd.get_mut(&hwnd)
                    && controller.model().dragging_window() == Some(meta.window_id)
                {
                    let pointer = meta.drag_pointer.take();
                    if !controller.backend().is_revealed(meta.fingerprint) {
                        controller.model_mut().end_user_drag();
                        return;
                    }
                    if let Some(bounds) = controller.backend().extended_frame_bounds(hwnd) {
                        controller
                            .model_mut()
                            .record_float_drop(meta.window_id, bounds);
                    }
                    // Keyboard moves and cancellations have no reliable drop location.
                    let command = match (pointer, cursor_position()) {
                        (Some(start), Some((x, y))) if start != (x, y) && !mouse_pressed() => {
                            ManagerCommand::DropTile { x, y }
                        }
                        _ => ManagerCommand::EndUserDrag,
                    };
                    execute_and_animate(
                        controller,
                        renderer,
                        pacer,
                        hwnd_by_win,
                        by_hwnd,
                        config,
                        bar_ws,
                        bars_child,
                        command,
                        now_ns,
                        pending_focus,
                        pending_decorations,
                        hover,
                        last_foreground,
                    );
                }
            }
            SystemEvent::LocationChanged { hwnd } => {
                if let Some(meta) = by_hwnd.get_mut(&hwnd)
                    && controller.model().dragging_window() != Some(meta.window_id)
                    && controller.backend().is_revealed(meta.fingerprint)
                {
                    let win_id = meta.window_id;
                    if !meta.had_caption && Win32Backend::window_has_caption(hwnd) {
                        meta.had_caption = true;
                    }
                    let had_caption = meta.had_caption;
                    let Some(managed) = controller.model().window(win_id).copied() else {
                        return;
                    };
                    if matches!(managed.mode, WindowMode::Fullscreen { .. }) {
                        return;
                    }
                    let was_fs = matches!(managed.mode, WindowMode::NativeFullscreen { .. });
                    let mon_idx = managed.monitor;
                    let mut is_fs = is_managed_window_fullscreen(controller, hwnd, mon_idx);
                    if is_fs
                        && !was_fs
                        && matches!(managed.mode, WindowMode::Tiling)
                        && (!had_caption || Win32Backend::caption_hidden_by_manager(hwnd))
                        && tile_covers_monitor(controller.model(), win_id, mon_idx)
                    {
                        is_fs = false;
                    }
                    if is_fs != was_fs {
                        renderer.hide_preview(None);
                        if let Some(area) = controller
                            .model()
                            .monitor_spec(mon_idx)
                            .map(|s| s.work_rect)
                        {
                            renderer.hide_preview(Some(area));
                            controller.cancel_preview(Some(area));
                        }
                        execute_and_animate(
                            controller,
                            renderer,
                            pacer,
                            hwnd_by_win,
                            by_hwnd,
                            config,
                            bar_ws,
                            bars_child,
                            ManagerCommand::SetNativeFullscreen {
                                window: win_id,
                                active: is_fs,
                            },
                            now_ns,
                            pending_focus,
                            pending_decorations,
                            hover,
                            last_foreground,
                        );
                    } else if !is_fs && !was_fs {
                        controller.handle_external_event(
                            ExternalWindowEvent::LateAppResize { window: win_id },
                            now_ms,
                        );
                    }
                }
            }
            SystemEvent::DisplayChanged => {}
            SystemEvent::PowerSuspend | SystemEvent::PowerResume => {
                renderer.cancel_and_hide();
                controller.cancel_previews();
                pacer.set_active(false);
                renderer.clear_capture();
            }
            SystemEvent::WindowHidden { .. } | SystemEvent::WindowDestroyed { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn drain_ipc_requests(
        ipc_rx: &Receiver<IpcCommand>,
        reload_requested: bool,
        controller: &mut Controller<Win32Backend>,
        renderer: &ActiveRenderer,
        config: &mut Arc<MotionConfig>,
        rules: &mut RuleEngine,
        kb_hook: &KeyboardHookGuard,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        config_path: Option<&Path>,
        shutdown_flag: &Arc<AtomicBool>,
    ) -> IpcDrainOutcome {
        drain_requests(ipc_rx, reload_requested, |req| match *req {
            IpcRequest::Explain { hwnd } => {
                let handle = hwnd.or_else(|| controller.backend().foreground_hwnd());
                let meta = handle
                    .and_then(|h| by_hwnd.get(&h))
                    .filter(|m| controller.backend().is_window_valid(m.fingerprint));
                let identity = meta.map(ManagedMeta::identity).or_else(|| {
                    handle
                        .and_then(|h| controller.backend().inspect_window(h))
                        .map(|w| w.identity)
                });
                if let Some(id) = identity {
                    let (action, reason) = rules.explain(&id);
                    let placement = meta
                        .and_then(|m| controller.model().window(m.window_id))
                        .map_or_else(
                            || "unmanaged".to_owned(),
                            |w| {
                                format!(
                                    "monitor={} workspace={} mode={:?} stack={:?} minimum={:?}",
                                    w.monitor,
                                    w.workspace,
                                    w.mode,
                                    controller.model().stack_members(w.id),
                                    w.min_size
                                )
                            },
                        );
                    IpcResponse::ok(format!(
                        "hwnd={} process={} class={} resizable={} rule={reason:?} action={action:?} {placement}",
                        handle.unwrap_or_default(),
                        id.process_name,
                        id.class_name,
                        id.is_resizable
                    ))
                } else {
                    IpcResponse::err(
                        "window unavailable or excluded before matching (hidden, cloaked, owned or child)",
                    )
                }
            }
            IpcRequest::Status => IpcResponse {
                ok: true,
                message: format!(
                    "running (paused={}, gen={}, displays={}, managed={}, hidden={}, layout={}, {})",
                    controller.model().is_paused(),
                    controller.model().generation(),
                    controller.model().monitor_count(),
                    by_hwnd.len(),
                    controller.recovery().hidden_count(),
                    active_layout(controller.model()).as_str(),
                    renderer.status_detail()
                ),
                paused: Some(controller.model().is_paused()),
                generation: Some(controller.model().generation()),
                managed_windows: Some(by_hwnd.len()),
                hidden_windows: Some(controller.recovery().hidden_count()),
            },
            IpcRequest::TogglePause => {
                let next = !controller.model().is_paused();
                controller.model_mut().set_paused(next);
                IpcResponse::ok(format!("paused={next}"))
            }
            IpcRequest::Reload | IpcRequest::ReloadChecked { .. } => {
                match reload_config(config_path, req) {
                    Ok(new) if new.config.bar_compat != config.bar_compat => IpcResponse::err(
                        "bar access or listener changed. Restart MotionWM to apply this file.",
                    ),
                    Ok(new) => {
                        kb_hook.install_bindings(&new.config, new.bindings);
                        controller.set_motion(new.config.motion);
                        *config = new.config;
                        *rules = new.rules;

                        IpcResponse::ok("reloaded configuration")
                    }
                    Err(err) => IpcResponse::err(format!("reload rejected: {err}")),
                }
            }
            IpcRequest::Recover => {
                let rep = controller.recover_windows();
                IpcResponse::ok(format!(
                    "recovered: restored={}, skipped_stale={}, failed={}",
                    rep.restored, rep.skipped_stale, rep.failed
                ))
            }
            IpcRequest::Stop => {
                shutdown_flag.store(true, Ordering::Release);
                IpcResponse::ok("stopping live MotionWM session")
            }
        })
    }

    fn drain_requests(
        ipc_rx: &Receiver<IpcCommand>,
        reload_requested: bool,
        mut handle: impl FnMut(&IpcRequest) -> IpcResponse,
    ) -> IpcDrainOutcome {
        let mut reset_previews = false;
        let mut reloaded = false;
        let mut reload_reply = None;
        let requests = reload_requested
            .then_some((IpcRequest::Reload, None))
            .into_iter()
            .chain(
                ipc_rx
                    .try_iter()
                    .map(|IpcCommand::Request { req, reply }| (req, Some(reply))),
            );
        for (req, reply) in requests {
            let resp = handle(&req);
            reset_previews |=
                resp.ok && !matches!(req, IpcRequest::Status | IpcRequest::Explain { .. });
            if resp.ok && matches!(req, IpcRequest::Reload | IpcRequest::ReloadChecked { .. }) {
                // One accepted revision per placement pass. Leave subsequent requests
                // queued so a later reload cannot acknowledge different bytes.
                reloaded = true;
                reload_reply = reply;
                break;
            }
            if let Some(reply) = reply {
                let _ = reply.send(resp);
            } else if !resp.ok {
                eprintln!("MotionWM reload failed: {}", resp.message);
            }
        }
        IpcDrainOutcome {
            reset_previews,
            reloaded,
            reload_reply,
        }
    }

    fn active_layout(model: &WorkspaceModel) -> crate::model::LayoutMode {
        let monitor = model.focused_monitor();
        model
            .active_workspace(monitor)
            .and_then(|ws| model.workspace_layout_mode(monitor, ws))
            .expect("active workspace")
    }

    fn model_needs_bars(model: &WorkspaceModel, config: &MotionConfig) -> bool {
        config.appearance.border_width > 0
            || (config.appearance.stack_tabs && model.has_any_stack())
    }

    fn bars_executable(server: &CompatWsServer) -> Option<PathBuf> {
        let endpoint = server.local_addr();
        if !endpoint.ip().is_loopback() || endpoint.port() == 0 {
            return None;
        }
        let ui = std::env::current_exe()
            .ok()?
            .with_file_name("MotionWMSettings.exe");
        ui.is_file().then_some(ui)
    }

    // The layout needs to reserve tab space on the very first stack command.
    fn tabs_available(config: &MotionConfig, server: Option<&CompatWsServer>) -> bool {
        config.appearance.stack_tabs && server.and_then(bars_executable).is_some()
    }

    fn ensure_bars(
        child: &mut Option<std::process::Child>,
        model: &WorkspaceModel,
        config: &MotionConfig,
        server: Option<&CompatWsServer>,
    ) {
        if let Some(process) = child {
            if matches!(process.try_wait(), Ok(None)) {
                return;
            }
            *child = None;
        }
        if let Some(server) = server
            && model_needs_bars(model, config)
        {
            *child = start_bars(server);
        }
    }

    fn start_bars(server: &CompatWsServer) -> Option<std::process::Child> {
        use std::os::windows::process::CommandExt;
        let ui = bars_executable(server)?;
        let endpoint = server.local_addr();
        let mut cmd = std::process::Command::new(ui);
        cmd.env("MOTIONWM_BAR_PID", std::process::id().to_string())
            .env("MOTIONWM_BAR_TOKEN", server.session_token())
            .arg("--bars")
            .arg("--endpoint")
            .arg(endpoint.to_string())
            .creation_flags(0x08000000);
        cmd.spawn().ok()
    }

    fn apply_layout_defaults(
        model: &mut WorkspaceModel,
        previous: Option<&crate::config::LayoutSection>,
        config: &MotionConfig,
    ) {
        let configured_modes = config.layout.modes();
        model.configure_workspaces(
            if config.layout.persistent_empty_workspaces {
                config.layout.local_workspaces_per_monitor
            } else {
                1
            },
            config.layout.max_workspaces_per_monitor,
            config.layout.default_mode,
            &configured_modes,
        );
        for monitor in 0..model.monitor_count() {
            let open = model.open_workspace_count(monitor);
            for ws_num in 1..=(open as u8) {
                let mode = config.layout.mode_for_workspace(ws_num);
                if previous.is_some_and(|old| old.mode_for_workspace(ws_num) == mode) {
                    continue;
                }
                model.reset_layout(monitor, ws_num);
            }
        }
        model.configure_profiles(config, false);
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
        options: Option<(bool, bool)>,
    ) -> Option<Rect> {
        if !matches!(action, WindowRuleAction::Float { .. }) {
            return None;
        }
        if let Some((true, _)) = options {
            Some(Rect::new(
                area.x + ((area.width - win.width) / 2).max(0),
                area.y + ((area.height - win.height) / 2).max(0),
                win.width,
                win.height,
            ))
        } else {
            Some(win)
        }
    }

    fn decorate(
        controller: &mut Controller<Win32Backend>,
        meta: &ManagedMeta,
        highlighted: Option<WindowId>,
        config: &MotionConfig,
    ) {
        if matches!(
            controller.model().window(meta.window_id).map(|w| w.mode),
            Some(WindowMode::NativeFullscreen { .. })
        ) {
            controller.backend_mut().restore_style(meta.fingerprint);
            let _ = controller
                .backend_mut()
                .apply_decorations(meta.fingerprint, None, false);
            return;
        }
        let appearance = &config.appearance;
        let focused = controller.model().focused_window() == Some(meta.window_id);
        let opacity = if focused {
            appearance.focused_opacity
        } else {
            appearance.unfocused_opacity
        };
        let floating = controller
            .model()
            .window(meta.window_id)
            .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }));
        if floating && let Some(flags) = meta.float_options {
            controller.model_mut().float_flags(meta.window_id, flags);
        }
        let topmost = meta.float_options.filter(|_| floating).map(|(_, top)| top);
        controller.backend_mut().apply_style(
            meta.fingerprint,
            appearance.hide_title_bars && !floating,
            opacity,
            topmost,
        );
        let color = if highlighted == Some(meta.window_id) {
            &config.appearance.focused_border_hex
        } else {
            &config.appearance.unfocused_border_hex
        };
        let _ = controller.backend_mut().apply_decorations(
            meta.fingerprint,
            Some(color),
            config.appearance.rounded_corners,
        );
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

    fn build_bar_snapshot(
        model: &WorkspaceModel,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        hwnd_by_win: &HashMap<WindowId, isize>,
    ) -> BarStateSnapshot {
        let ((resize, _), name) = KeyboardHookGuard::mode_snapshot();
        bar_snapshot_for_mode(model, resize, name, by_hwnd, hwnd_by_win)
    }

    fn bar_snapshot_for_mode(
        model: &WorkspaceModel,
        in_resize_mode: bool,
        name: Option<String>,
        by_hwnd: &HashMap<isize, ManagedMeta>,
        hwnd_by_win: &HashMap<WindowId, isize>,
    ) -> BarStateSnapshot {
        let mut snapshot = BarStateSnapshot::from_model(model, in_resize_mode, &|win_id| {
            hwnd_by_win
                .get(&win_id)
                .and_then(|h| by_hwnd.get(h))
                .map(|m| m.bar_meta.clone())
        });
        snapshot.custom_mode = name;
        snapshot
    }

    fn monitor_for_rect(model: &WorkspaceModel, rect: Rect) -> Option<usize> {
        let cx = rect.x + rect.width / 2;
        let cy = rect.y + rect.height / 2;
        monitor_for_point(model, cx, cy)
    }

    fn monitor_for_point(model: &WorkspaceModel, x: i32, y: i32) -> Option<usize> {
        for i in 0..model.monitor_count() {
            if let Some(spec) = model.monitor_spec(i) {
                let r = spec.monitor_rect;
                if x >= r.left() && x < r.right() && y >= r.top() && y < r.bottom() {
                    return Some(i);
                }
            }
        }
        None
    }

    fn reload_response(error: Option<crate::controller::ControllerError>) -> IpcResponse {
        match error {
            Some(err) => IpcResponse::err(format!(
                "Configuration loaded, but window placement failed. MotionWM will retry. {err}"
            )),
            None => IpcResponse::ok("reloaded configuration"),
        }
    }

    fn reload_config(path: Option<&Path>, request: &IpcRequest) -> Result<PreparedConfig, String> {
        use sha2::{Digest, Sha256};
        let IpcRequest::ReloadChecked {
            path: expected,
            sha256,
        } = request
        else {
            return load_or_default_config(path);
        };
        let active = path.ok_or("the session uses built-in defaults")?;
        // Resolve paths lexically. Never open a path supplied by an IPC client.
        let absolute = |p: &Path| std::path::absolute(p).map_err(|e| e.to_string());
        if absolute(active)? != absolute(expected)? {
            return Err("the session is using a different configuration file".into());
        }
        let contents = std::fs::read_to_string(active).map_err(|e| e.to_string())?;
        if &crate::hex_bytes(&Sha256::digest(contents.as_bytes())) != sha256 {
            return Err("configuration changed after save. Reload the file in Settings.".into());
        }
        PreparedConfig::from_toml_str(&contents).map_err(|e| e.to_string())
    }

    fn load_or_default_config(path: Option<&Path>) -> Result<PreparedConfig, String> {
        match path {
            Some(p) => PreparedConfig::load_file(p),
            None => PreparedConfig::new(MotionConfig::default()),
        }
        .map_err(|e| e.to_string())
    }

    fn pump_win32_messages() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            let _ = unsafe { TranslateMessage(&msg) };
            let _ = unsafe { DispatchMessageW(&msg) };
        }
    }

    struct EmergencyWatchdog {
        shutdown: OwnedHandle,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Drop for EmergencyWatchdog {
        fn drop(&mut self) {
            use windows::Win32::{Foundation::HANDLE, System::Threading::SetEvent};
            let _ = unsafe { SetEvent(HANDLE(self.shutdown.as_raw_handle())) };
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Independent OS thread that uncloaks every hidden window if `Local\MotionWM_EmergencyStop_V1`
    /// is signaled, even if the main Win32 loop is hung.
    fn spawn_emergency_stop_watchdog(
        journal: RecoveryJournal,
        shutdown_flag: Arc<AtomicBool>,
    ) -> Option<EmergencyWatchdog> {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
        use windows::core::HSTRING;

        let stop = unsafe {
            OwnedHandle::from_raw_handle(
                CreateEventW(None, true, false, &HSTRING::from(EMERGENCY_STOP_EVENT_NAME))
                    .ok()?
                    .0,
            )
        };
        let shutdown =
            unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None).ok()?.0) };
        // The guard keeps shutdown alive until the worker has joined.
        let raw_shutdown = shutdown.as_raw_handle() as usize;
        let thread = thread::Builder::new()
            .name("motionwm-emergency-recovery".to_owned())
            .spawn(move || {
                let events = [HANDLE(stop.as_raw_handle()), HANDLE(raw_shutdown as *mut _)];
                if unsafe { WaitForMultipleObjects(&events, false, INFINITE) } == WAIT_OBJECT_0 {
                    shutdown_flag.store(true, Ordering::Release);
                    // Give normal teardown time to restore the windows first.
                    thread::sleep(Duration::from_millis(350));
                    let mut backend = Win32Backend::for_watchdog();
                    let _ = journal.restore_snapshot(&mut backend);
                }
            })
            .ok()?;
        Some(EmergencyWatchdog {
            shutdown,
            thread: Some(thread),
        })
    }

    fn suppress_foreground(
        command: ManagerCommand,
        transition: &crate::model::ModelTransition,
        background_route: bool,
    ) -> bool {
        !background_route
            && matches!(
                command,
                ManagerCommand::SwitchWorkspace { .. }
                    | ManagerCommand::MoveWorkspace { .. }
                    | ManagerCommand::RecentWorkspace
                    | ManagerCommand::SendToWorkspace { .. }
                    | ManagerCommand::CycleStack { .. }
                    | ManagerCommand::RouteWindow { .. }
                    | ManagerCommand::MoveAndFollow { .. }
                    | ManagerCommand::FocusDirection { .. }
                    | ManagerCommand::MoveDirection { .. }
                    | ManagerCommand::MoveToSlot { .. }
                    | ManagerCommand::SwapDirection { .. }
                    | ManagerCommand::DropTile { .. }
                    | ManagerCommand::ToggleFloating
                    | ManagerCommand::ToggleFullscreen
                    | ManagerCommand::ToggleMinimized
                    | ManagerCommand::CloseWindow { .. }
                    | ManagerCommand::MinimizeWindow { .. }
            )
            && (transition.focused_window_after != transition.focused_window_before
                || transition.focused_monitor_after != transition.focused_monitor_before
                || matches!(
                    command,
                    ManagerCommand::SwitchWorkspace { .. }
                        | ManagerCommand::MoveWorkspace { .. }
                        | ManagerCommand::RecentWorkspace
                        | ManagerCommand::SendToWorkspace { .. }
                        | ManagerCommand::CycleStack { .. }
                        | ManagerCommand::RouteWindow { .. }
                        | ManagerCommand::MoveAndFollow { .. }
                ))
    }
    fn bar_events(
        command: ManagerCommand,
        transition: &crate::model::ModelTransition,
        dragged: Option<WindowId>,
        workspace_motion: bool,
        layout_changed: bool,
    ) -> ([Option<&'static str>; 3], &'static str) {
        let event_name = match command {
            ManagerCommand::DropTile { .. }
                if transition.before.iter().any(|p| {
                    transition.after.iter().any(|q| {
                        p.window == q.window
                            && (p.monitor != q.monitor
                                || (Some(p.window) != dragged && p.rect != q.rect))
                    })
                }) =>
            {
                "focused_container_moved"
            }
            ManagerCommand::SwitchWorkspace { .. } | ManagerCommand::RecentWorkspace => {
                "workspace_activated"
            }
            ManagerCommand::MoveWorkspace { .. }
            | ManagerCommand::SendToWorkspace { .. }
            | ManagerCommand::MoveAndFollow { .. }
            | ManagerCommand::MoveToSlot { .. }
            | ManagerCommand::SwapDirection { .. }
            | ManagerCommand::MoveDirection { .. } => "focused_container_moved",
            ManagerCommand::TogglePause => "pause_changed",
            ManagerCommand::ToggleSplitAxis
            | ManagerCommand::Layout(_)
            | ManagerCommand::Preselect(_)
            | ManagerCommand::CycleLayout { .. }
            | ManagerCommand::SetLayoutMode { .. } => "tiling_direction_changed",
            ManagerCommand::FocusDirection { .. } | ManagerCommand::FocusWindow { .. } => {
                "focus_changed"
            }
            _ => "workspace_updated",
        };
        let mut extras = [None; 3];
        if workspace_motion && matches!(command, ManagerCommand::FocusWindow { .. }) {
            extras[0] = Some("workspace_activated");
        }
        if layout_changed
            && matches!(
                command,
                ManagerCommand::MoveDirection { .. } | ManagerCommand::DropTile { .. }
            )
        {
            extras[1] = Some("tiling_direction_changed");
        }
        if (event_name == "focused_container_moved"
            || matches!(command, ManagerCommand::CycleStack { .. }))
            && (transition.focused_monitor_before != transition.focused_monitor_after
                || transition.focused_window_before != transition.focused_window_after)
        {
            extras[2] = Some("focus_changed");
        }
        (extras, event_name)
    }
    fn refreshed_model(
        current: &WorkspaceModel,
        last_displays: &[DisplayInfo],
        next: WorkspaceModel,
        displays: &[DisplayInfo],
        disconnected: &mut Disconnected,
    ) -> Option<WorkspaceModel> {
        if displays == last_displays {
            // Installation committed the model before placement failed.
            // Keep intervening user changes and the reconnect cache.
            Some(current.clone())
        } else {
            disconnected.reconcile(
                current,
                &display_keys(last_displays),
                next,
                &display_keys(displays),
            )
        }
    }
    fn supersede_reload(pending_reload: &mut Option<PendingReload>) {
        if let Some(previous) = pending_reload.take() {
            let _ = previous
                .reply
                .send(IpcResponse::err("Superseded by another reload."));
        }
    }
    fn settle_reload(
        pending_reload: &mut Option<PendingReload>,
        now_ms: u64,
        frame: impl FnMut(HandleFingerprint) -> Option<Rect>,
    ) {
        if let Some(pending) = pending_reload
            && let Some(result) = pending.result(now_ms, frame)
        {
            let _ = pending.reply.send(result);
            *pending_reload = None;
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::win32::PlatformError;
        const FP: HandleFingerprint = HandleFingerprint { hwnd: 41, pid: 22 };

        #[derive(Default)]
        struct PlacementBackend {
            bounds: Option<Rect>,
            reject: bool,
        }

        impl PlatformBackend for PlacementBackend {
            fn is_window_valid(&self, fp: HandleFingerprint) -> bool {
                fp == FP
            }
            fn is_window_minimized(&self, _: isize) -> bool {
                false
            }
            fn is_window_maximized(&self, _: isize) -> bool {
                false
            }
            fn extended_frame_bounds(&self, _: isize) -> Option<Rect> {
                self.bounds
            }
            fn set_bounds(
                &mut self,
                fp: HandleFingerprint,
                target: Rect,
            ) -> Result<(), PlatformError> {
                if self.reject {
                    return Err(PlatformError::AccessDenied(fp.hwnd));
                }
                self.bounds = Some(target);
                Ok(())
            }
            fn set_cloaked(&mut self, _: HandleFingerprint, _: bool) -> Result<(), PlatformError> {
                Ok(())
            }
            fn focus_window(&mut self, _: HandleFingerprint) -> Result<(), PlatformError> {
                Ok(())
            }
            fn foreground_hwnd(&self) -> Option<isize> {
                None
            }
        }

        fn empty_model() -> WorkspaceModel {
            let area = Rect::new(0, 0, 1200, 800);
            WorkspaceModel::new(
                vec![crate::layout::MonitorSpec {
                    id: "primary".into(),
                    monitor_rect: area,
                    work_rect: area,
                    dpi: 96,
                    inner_gap_logical_px: 10,
                    outer_gap_logical_px: 8,
                    initial_workspace: 1,
                }],
                0,
            )
            .unwrap()
        }

        fn failed_install() -> Controller<PlacementBackend> {
            let mut controller = Controller::new(
                empty_model(),
                PlacementBackend {
                    reject: true,
                    ..Default::default()
                },
                RecoveryJournal::in_memory(),
            );
            let mut next = empty_model();
            next.open_window(WindowId(1), Some(FP), None, None, None)
                .unwrap();
            assert!(matches!(
                controller.install_desktop(next, MotionConfig::default().motion, 0, false),
                Err(crate::controller::ControllerError::Platform(
                    PlatformError::AccessDenied(41)
                ))
            ));
            controller
        }

        #[test]
        fn failed_install_commits_model_before_reporting_placement_error() {
            let controller = failed_install();
            assert_eq!(controller.model().focused_window(), Some(WindowId(1)));
            assert_eq!(controller.model().generation(), 1);
            assert!(controller.has_pending_settle());
            assert_eq!(controller.backend().bounds, None);
        }

        #[test]
        fn same_display_retry_preserves_intervening_command_after_failed_install() {
            let mut controller = failed_install();
            controller.backend_mut().reject = false;
            let change = controller
                .execute_command(ManagerCommand::ToggleFullscreen, 1)
                .unwrap();
            let expected = change.after[0].rect;
            controller.backend_mut().bounds = None;
            let retry = refreshed_model(
                controller.model(),
                &[],
                empty_model(),
                &[],
                &mut Disconnected::default(),
            )
            .unwrap();
            controller
                .install_desktop(retry, MotionConfig::default().motion, 2, false)
                .unwrap();
            assert_eq!(controller.model().generation(), change.generation + 1);
            assert_eq!(controller.backend().bounds, Some(expected));
            assert!(matches!(
                controller.model().window(WindowId(1)).unwrap().mode,
                WindowMode::Fullscreen { .. }
            ));
        }

        #[test]
        fn overlapping_checked_reloads_only_confirm_the_matching_revision_once() {
            use sha2::{Digest, Sha256};
            let path =
                std::env::temp_dir().join(format!("motionwm-overlap-{}.toml", std::process::id()));
            let (tx, rx) = mpsc::channel();
            let queue = |bytes: &str| {
                let (reply, rx) = mpsc::channel();
                let req = IpcRequest::ReloadChecked {
                    path: path.clone(),
                    sha256: crate::hex_bytes(&Sha256::digest(bytes.as_bytes())),
                };
                tx.send(IpcCommand::Request { req, reply }).unwrap();
                rx
            };
            let first = queue("# one");
            let second = queue("# two");
            let mut pending = None;
            let accept = |bytes: &str, target: Rect, pending: &mut Option<PendingReload>| {
                std::fs::write(&path, bytes).unwrap();
                let outcome = drain_requests(&rx, false, |req| {
                    reload_config(Some(&path), req).unwrap();
                    IpcResponse::ok("accepted")
                });
                assert!(outcome.reloaded);
                supersede_reload(pending);
                *pending = Some(PendingReload {
                    reply: outcome.reload_reply.unwrap(),
                    deadline_ms: 1200,
                    targets: vec![(FP, target)],
                });
            };
            let a = Rect::new(0, 0, 600, 600);
            let b = Rect::new(0, 0, 1200, 600);
            accept("# one", a, &mut pending);
            assert!(first.try_recv().is_err());
            accept("# two", b, &mut pending);
            let old = first.try_recv().unwrap();
            assert!(!old.ok && old.message.contains("Superseded"));
            settle_reload(&mut pending, 10, |_| Some(a));
            assert!(second.try_recv().is_err());
            settle_reload(&mut pending, 20, |_| Some(b));
            settle_reload(&mut pending, 30, |_| Some(b));
            assert!(second.try_recv().unwrap().ok);
            for replies in [first, second] {
                assert!(matches!(
                    replies.try_recv(),
                    Err(mpsc::TryRecvError::Disconnected)
                ));
            }
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn command_focus_and_bar_decisions_are_independent() {
            use crate::layout::Direction::Left;
            use ManagerCommand::*;
            use TransitionKind::{ReflowOrSwap, SmallAdjustment};
            let window = WindowId(1);
            let mut model = empty_model();
            model
                .open_window(window, Some(FP), None, None, None)
                .unwrap();
            let mut t =
                crate::commands::CommandDispatcher::dispatch(&mut model, FocusWindow { window }, 0)
                    .unwrap();
            let route = RouteWindow {
                window,
                handle: FP,
                monitor: 0,
                workspace: 1,
            };
            let drop = DropTile { x: 1, y: 2 };
            // OS focus, desktop fallback, suppress stale foreground (unchanged / changed), primary event.
            for (command, os, desktop, always, changed, event) in [
                (
                    FocusWindow { window },
                    true,
                    false,
                    false,
                    false,
                    "focus_changed",
                ),
                (Stack(Left), true, false, false, false, "workspace_updated"),
                (Unstack, true, false, false, false, "workspace_updated"),
                (drop, true, false, false, true, "workspace_updated"),
                (
                    SwitchWorkspace {
                        monitor: None,
                        workspace: 1,
                    },
                    true,
                    true,
                    true,
                    true,
                    "workspace_activated",
                ),
                (
                    RecentWorkspace,
                    true,
                    true,
                    true,
                    true,
                    "workspace_activated",
                ),
                (
                    MoveWorkspace { monitor: 0 },
                    true,
                    true,
                    true,
                    true,
                    "focused_container_moved",
                ),
                (
                    SendToWorkspace {
                        monitor: None,
                        workspace: 1,
                    },
                    true,
                    true,
                    true,
                    true,
                    "focused_container_moved",
                ),
                (
                    MoveAndFollow {
                        window: None,
                        monitor: None,
                        workspace: 1,
                    },
                    true,
                    false,
                    true,
                    true,
                    "focused_container_moved",
                ),
                (
                    CycleStack { reverse: false },
                    true,
                    false,
                    true,
                    true,
                    "workspace_updated",
                ),
                (route, true, true, true, true, "workspace_updated"),
                (
                    FocusDirection { direction: Left },
                    true,
                    false,
                    false,
                    true,
                    "focus_changed",
                ),
                (
                    MoveDirection { direction: Left },
                    true,
                    false,
                    false,
                    true,
                    "focused_container_moved",
                ),
                (
                    SwapDirection { direction: Left },
                    true,
                    false,
                    false,
                    true,
                    "focused_container_moved",
                ),
                (
                    MoveToSlot { slot: 0 },
                    true,
                    false,
                    false,
                    true,
                    "focused_container_moved",
                ),
                (
                    ToggleFloating,
                    true,
                    false,
                    false,
                    true,
                    "workspace_updated",
                ),
                (
                    ToggleFullscreen,
                    true,
                    false,
                    false,
                    true,
                    "workspace_updated",
                ),
                (
                    ToggleMinimized,
                    true,
                    false,
                    false,
                    true,
                    "workspace_updated",
                ),
                (
                    CloseWindow {
                        window: Some(window),
                    },
                    false,
                    false,
                    false,
                    true,
                    "workspace_updated",
                ),
                (
                    MinimizeWindow { window },
                    false,
                    false,
                    false,
                    true,
                    "workspace_updated",
                ),
                (TogglePause, false, false, false, false, "pause_changed"),
                (
                    ToggleSplitAxis,
                    false,
                    false,
                    false,
                    false,
                    "tiling_direction_changed",
                ),
                (EndUserDrag, false, false, false, false, "workspace_updated"),
            ] {
                for focus_changed in [false, true] {
                    t.focused_window_before = (!focus_changed).then_some(window);
                    let close = matches!(command, CloseWindow { .. } | MinimizeWindow { .. });
                    assert_eq!(
                        crate::controller::placement_focus(command, ReflowOrSwap, &t, || Some(
                            FP.hwnd
                        )),
                        (os || (close && focus_changed), desktop),
                        "{command:?}"
                    );
                    assert_eq!(
                        suppress_foreground(command, &t, false),
                        if focus_changed { changed } else { always },
                        "{command:?}"
                    );
                    let (extra, primary) = bar_events(command, &t, Some(window), true, false);
                    assert_eq!(primary, event, "{command:?}");
                    assert_eq!(
                        extra[0],
                        matches!(command, FocusWindow { .. }).then_some("workspace_activated")
                    );
                    assert_eq!(
                        extra[2],
                        (focus_changed
                            && (event == "focused_container_moved"
                                || matches!(command, CycleStack { .. })))
                        .then_some("focus_changed")
                    );
                }
            }
            assert_eq!(
                crate::controller::placement_focus(route, ReflowOrSwap, &t, || None),
                (false, true)
            );
            assert!(!suppress_foreground(route, &t, true));
            assert_eq!(
                crate::controller::placement_focus(drop, SmallAdjustment, &t, || None),
                (false, false)
            );
            t.after[0].rect.x += 20;
            assert_eq!(
                bar_events(drop, &t, Some(window), false, false).1,
                "workspace_updated"
            );
            t.after[0].monitor += 1;
            assert_eq!(
                bar_events(drop, &t, Some(window), false, true),
                (
                    [
                        None,
                        Some("tiling_direction_changed"),
                        Some("focus_changed")
                    ],
                    "focused_container_moved"
                )
            );
        }

        #[test]
        fn checked_reload_requires_the_active_file_and_exact_revision() {
            let path =
                std::env::temp_dir().join(format!("motionwm-reload-{}.toml", std::process::id()));
            std::fs::write(&path, "").unwrap();
            let req = IpcRequest::ReloadChecked {
                path: path.clone(),
                sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
            };
            assert!(reload_config(None, &req).is_err());
            assert!(
                reload_config(Some(Path::new("other.toml")), &req)
                    .unwrap_err()
                    .contains("different")
            );
            assert!(reload_config(Some(&path), &req).is_ok());
            std::fs::write(&path, "# another revision").unwrap();
            assert!(
                reload_config(Some(&path), &req)
                    .unwrap_err()
                    .contains("changed")
            );
            assert!(reload_config(Some(&path), &IpcRequest::Reload).is_ok());
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn reload_waits_until_windows_reports_the_requested_frame() {
            let fp = HandleFingerprint { hwnd: 41, pid: 22 };
            let target = Rect::new(0, 0, 1200, 600);
            let check = PendingReload {
                reply: mpsc::channel().0,
                targets: vec![(fp, target)],
                deadline_ms: 1200,
            };
            assert!(
                check
                    .result(40, |_| Some(Rect::new(0, 0, 600, 600)))
                    .is_none()
            );
            assert!(check.result(100, |_| Some(target)).unwrap().ok);
            assert!(!check.result(1200, |_| None).unwrap().ok);
        }

        #[test]
        fn reload_fails_when_placement_needs_a_retry() {
            let error =
                crate::controller::ControllerError::Journal(std::io::ErrorKind::PermissionDenied);
            let response = reload_response(Some(error));
            assert!(!response.ok);
            assert!(response.message.contains("retry"));
            assert!(reload_response(None).ok);
        }

        #[test]
        fn queued_local_moves_match_individual_moves_and_stop_before_an_edge_or_other_action() {
            use crate::commands::{CommandDispatcher, ManagerCommand as M};
            use crate::layout::{Direction::*, MonitorSpec};
            let area = Rect::new(0, 0, 1200, 800);
            let mut m = WorkspaceModel::new(
                vec![MonitorSpec {
                    id: "primary".into(),
                    monitor_rect: area,
                    work_rect: area,
                    dpi: 96,
                    inner_gap_logical_px: 10,
                    outer_gap_logical_px: 8,
                    initial_workspace: 1,
                }],
                0,
            )
            .unwrap();
            for n in 1..=4 {
                m.open_window(WindowId(n), None, None, None, None).unwrap();
            }
            let left = M::MoveDirection { direction: Left };
            let right = M::SwapDirection { direction: Right };
            let up = M::MoveDirection { direction: Up };
            for (burst, remaining) in [
                (vec![left, left, right, left, left, left], vec![left]),
                (vec![left, right, up], vec![up]),
                (
                    vec![left, left, M::ToggleFloating, right],
                    vec![M::ToggleFloating, right],
                ),
                (vec![right, left], vec![left]),
            ] {
                let mut serial = m.clone();
                let mut batched = m.clone();
                let mut queue = burst.iter().copied().skip(1).peekable();
                let cmd = batch_moves(&m, burst[0], &mut queue, |m| Some(*m));
                assert_eq!(queue.collect::<Vec<_>>(), remaining);
                let mut expected = Vec::new();
                for &action in &burst[..burst.len() - remaining.len()] {
                    expected = CommandDispatcher::dispatch(&mut serial, action, 0)
                        .unwrap()
                        .after;
                }
                let actual = CommandDispatcher::dispatch(&mut batched, cmd, 0).unwrap();
                assert_eq!(actual.after, expected);
                assert_eq!(actual.focused_window_after, serial.focused_window());
            }
        }

        #[test]
        fn queued_arrow_commands_start_at_dispatch_even_in_the_same_loop() {
            let origin = Instant::now() - Duration::from_millis(43);
            let direction = crate::layout::Direction::Right;
            for command in [
                ManagerCommand::MoveDirection { direction },
                ManagerCommand::SwapDirection { direction },
                ManagerCommand::FocusDirection { direction },
            ] {
                assert!(command_start_ns(command, 0, origin) >= 43_000_000);
            }
        }

        #[test]
        fn resize_queued_during_preview_setup_gets_its_own_deadline() {
            use crate::layout::ResizeAxis;
            use crate::timeline::{FrameStatus, MotionTimeline, Pose, TrackTarget, TransitionKind};

            let mut timeline = MotionTimeline::with_capacity(1);
            let kind = TransitionKind::SmallAdjustment;
            let step = TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(Rect::new(119, 32, 1246, 1736)),
                end: Pose::opaque(Rect::new(119, 32, 1300, 1736)),
                native_scale: true,
            };
            timeline.start_or_retarget(1, 0, kind, &[step]);
            // The next repeat arrives while the same input queue is draining.
            let origin = Instant::now() - Duration::from_millis(43);
            let resize = ManagerCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: 2,
            };
            let start = command_start_ns(resize, 0, origin);
            timeline.start_or_retarget(
                2,
                start,
                kind,
                &[TrackTarget {
                    start: step.end,
                    end: Pose::opaque(Rect::new(119, 32, 1354, 1736)),
                    ..step
                }],
            );
            let mut frames = Vec::new();
            let first_deadline = kind.duration_ns();
            let status = timeline.evaluate_frame(first_deadline, &mut frames);
            assert!(
                matches!(status, FrameStatus::Active { .. }),
                "{status:?} at the previous deadline"
            );
            assert!(matches!(
                timeline.evaluate_frame(start + first_deadline, &mut frames),
                FrameStatus::Completed { .. }
            ));
            assert_eq!(frames[0].pose.rect.width, 1354);
        }

        #[test]
        fn only_terminal_reshapes_bypass_capture() {
            use crate::timeline::Pose;
            let mut app = registered(1);
            app.bar_meta.process_name = "WindowsTerminal".into();
            let ids = HashMap::from([(WindowId(1), 42), (WindowId(2), 43)]);
            let mut apps = HashMap::from([(42, app), (43, registered(2))]);
            let mut target = TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(Rect::new(0, 0, 2700, 565)),
                end: Pose::opaque(Rect::new(0, 0, 896, 1736)),
                native_scale: true,
            };
            let reflow = TransitionKind::ReflowOrSwap;
            let command = ManagerCommand::Layout(None);
            assert!(native_terminal_reshape(
                command,
                reflow,
                &[target],
                &ids,
                &apps
            ));
            assert!(!native_terminal_reshape(
                command,
                TransitionKind::MonitorTransfer,
                &[target],
                &ids,
                &apps
            ));
            apps.get_mut(&43).unwrap().bar_meta.process_name = "chrome".into();
            let browser = TrackTarget {
                window: WindowId(2),
                ..target
            };
            assert!(!native_terminal_reshape(
                command,
                reflow,
                &[target, browser],
                &ids,
                &apps
            ));
            target.start = Pose::opaque(Rect::new(0, 0, 895, 1736));
            target.end = Pose::opaque(Rect::new(0, 0, 1354, 1736));
            for action in [
                ManagerCommand::Stack(crate::layout::Direction::Left),
                ManagerCommand::SendToWorkspace {
                    monitor: None,
                    workspace: 4,
                },
            ] {
                assert!(native_terminal_reshape(
                    action,
                    reflow,
                    &[target],
                    &ids,
                    &apps
                ));
                assert!(!native_terminal_reshape(
                    action,
                    reflow,
                    &[target, browser],
                    &ids,
                    &apps
                ));
            }
            target.start = Pose::opaque(Rect::new(0, 0, 2700, 565));
            target.end = Pose::opaque(Rect::new(0, 580, 2700, 565));
            assert!(!native_terminal_reshape(
                command,
                reflow,
                &[target],
                &ids,
                &apps
            ));
        }

        fn registered(window: u32) -> ManagedMeta {
            ManagedMeta {
                window_id: WindowId(window),
                fingerprint: HandleFingerprint { hwnd: 42, pid: 7 },
                drag_pointer: None,
                identity_at_open: WindowIdentity::default(),
                float_options: None,
                had_caption: true,
                bar_meta: BarWindowMeta {
                    process_name: String::new(),
                    class_name: String::new(),
                    title: String::new(),
                },
            }
        }

        #[test]
        fn bars_follow_stack_demand_across_workspaces() {
            use crate::layout::{Direction, MonitorSpec};
            let area = Rect::new(0, 0, 1200, 800);
            let mut m = WorkspaceModel::new(
                vec![MonitorSpec {
                    id: "primary".into(),
                    monitor_rect: area,
                    work_rect: area,
                    dpi: 96,
                    inner_gap_logical_px: 10,
                    outer_gap_logical_px: 8,
                    initial_workspace: 1,
                }],
                0,
            )
            .unwrap();
            let mut config = MotionConfig::default();
            config.appearance.border_width = 0;
            config.appearance.stack_tabs = true;
            for id in 1..=2 {
                m.open_window(WindowId(id), None, None, None, None).unwrap();
            }
            assert!(!model_needs_bars(&m, &config));
            m.stack(Direction::Left).unwrap();
            assert!(model_needs_bars(&m, &config));
            m.switch_workspace(None, 2).unwrap();
            assert!(model_needs_bars(&m, &config));
            config.appearance.stack_tabs = false;
            assert!(!model_needs_bars(&m, &config));
            m.switch_workspace(None, 1).unwrap();
            m.unstack().unwrap();
            assert!(!m.has_any_stack());
            config.appearance.border_width = 2;
            assert!(model_needs_bars(&m, &config));
        }

        #[test]
        fn change_bursts_preserve_last_occurrences_and_event_boundaries() {
            use SystemEvent::*;
            let (tx, rx) = mpsc::channel();
            let mut pending = PendingHides::default();
            let managed = HashMap::new();
            let loc = LocationChanged { hwnd: 1 };
            let other = LocationChanged { hwnd: 2 };
            let title = WindowTitleChanged { hwnd: 1 };
            for barrier in [
                WindowShown { hwnd: 1 },
                WindowDestroyed { hwnd: 1 },
                ForegroundChanged { hwnd: 1 },
                MoveSizeStart { hwnd: 1 },
                MoveSizeEnd { hwnd: 1 },
            ] {
                for event in [loc, title, other, title, loc, barrier, loc, loc, title] {
                    tx.send(event).unwrap();
                }
                for event in [other, title, loc, barrier, loc, title] {
                    assert_eq!(pending.next_event(&rx, &managed, 0), Some(event));
                }
                assert_eq!(pending.next_event(&rx, &managed, 0), None);
            }
        }

        #[test]
        fn hides_are_coalesced_and_rechecked_after_immediate_events() {
            let (tx, rx) = mpsc::channel();
            let managed = HashMap::from([(42, registered(1))]);
            let mut pending = PendingHides::default();
            let hide = SystemEvent::WindowHidden { hwnd: 42 };
            let show = SystemEvent::WindowShown { hwnd: 42 };
            let uncloak = SystemEvent::WindowUncloaked { hwnd: 42 };
            for event in [
                SystemEvent::WindowHidden { hwnd: 17 },
                hide,
                hide,
                show,
                uncloak,
            ] {
                tx.send(event).unwrap();
            }
            assert_eq!(pending.next_event(&rx, &managed, 0), Some(show));
            assert_eq!(pending.next_event(&rx, &managed, 0), Some(uncloak));
            assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS - 1), None);
            assert_eq!(pending.wait_ms(HIDE_GRACE_MS - 1, 250), 1);
            assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), Some(hide));
            assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), None);
            assert_eq!(pending.wait_ms(HIDE_GRACE_MS, 250), 250);
        }

        #[test]
        fn delayed_hide_never_detaches_a_reopened_or_destroyed_source() {
            for replacement in [None, Some(registered(2))] {
                let (tx, rx) = mpsc::channel();
                let mut managed = HashMap::from([(42, registered(1))]);
                let mut pending = PendingHides::default();
                tx.send(SystemEvent::WindowHidden { hwnd: 42 }).unwrap();
                assert_eq!(pending.next_event(&rx, &managed, 0), None);
                managed.remove(&42);
                if let Some(meta) = replacement {
                    managed.insert(42, meta);
                }
                assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), None);
                assert_eq!(pending.wait_ms(HIDE_GRACE_MS, 250), 250);
            }
        }

        #[test]
        fn pending_focus_suppresses_stale_monitor_fallback_and_resolves_on_target() {
            let mut pf = PendingFocus::new(Some(200), Some(WindowId(2)), 1_000);
            assert_eq!(
                pf.poll(Some(100), 1_005, false),
                FocusPollAction::IgnoreStale
            );
            assert_eq!(
                pf.poll(Some(100), 1_020, false),
                FocusPollAction::IgnoreStale
            );
            assert_eq!(pf.poll(Some(200), 1_030, false), FocusPollAction::Resolved);

            let mut empty = PendingFocus::new(None, None, 2_000);
            assert_eq!(
                empty.poll(Some(100), 2_010, false),
                FocusPollAction::IgnoreStale
            );
            assert_eq!(empty.poll(None, 2_015, false), FocusPollAction::Resolved);
        }

        #[test]
        fn pending_focus_bypasses_immediately_on_mouse_click() {
            let mut pf = PendingFocus::new(Some(200), Some(WindowId(2)), 1_000);
            assert_eq!(pf.poll(Some(100), 1_005, true), FocusPollAction::Expired);
            assert_eq!(pf.poll(Some(200), 1_005, true), FocusPollAction::Expired);
        }

        #[test]
        fn pending_focus_retries_once_and_expires_cleanly() {
            let mut pf = PendingFocus::new(Some(200), Some(WindowId(2)), 1_000);
            assert_eq!(
                pf.poll(Some(100), 1_000 + FOCUS_RETRY_MS - 1, false),
                FocusPollAction::IgnoreStale
            );
            assert_eq!(
                pf.poll(Some(100), 1_000 + FOCUS_RETRY_MS, false),
                FocusPollAction::Retry
            );
            assert_eq!(
                pf.poll(Some(100), 1_000 + FOCUS_RETRY_MS + 1, false),
                FocusPollAction::IgnoreStale
            );
            assert_eq!(
                pf.poll(Some(100), 1_000 + FOCUS_GRACE_MS - 1, false),
                FocusPollAction::IgnoreStale
            );
            assert_eq!(
                pf.poll(Some(100), 1_000 + FOCUS_GRACE_MS, false),
                FocusPollAction::Expired
            );
        }

        #[test]
        fn pending_decorations_reasserts_on_schedule_and_goes_idle() {
            let mut pending = PendingDecorations::default();
            let mut due = Vec::new();
            assert_eq!(pending.wait_ms(1_000, 250), 250);

            pending.schedule(WindowId(7), 1_000);
            assert_eq!(
                pending.wait_ms(1_000, 250),
                DECORATION_REASSERT_DELAYS_MS[0] as u32
            );

            pending.drain_due(1_000 + DECORATION_REASSERT_DELAYS_MS[0] - 1, &mut due);
            assert!(due.is_empty());

            for &delay in &DECORATION_REASSERT_DELAYS_MS {
                pending.drain_due(1_000 + delay, &mut due);
                assert_eq!(due, vec![WindowId(7)]);
            }

            // Once every checkpoint completes, wait_ms returns the idle wait.
            assert_eq!(pending.wait_ms(2_000, 250), 250);
            pending.drain_due(5_000, &mut due);
            assert!(due.is_empty());
        }

        #[test]
        fn pending_decorations_coalesces_missed_steps_and_reschedules_cleanly() {
            let mut pending = PendingDecorations::default();
            let mut due = Vec::new();

            pending.schedule(WindowId(3), 1_000);
            // Jumping past the first two delays emits the window once and keeps remaining steps.
            pending.drain_due(1_000 + DECORATION_REASSERT_DELAYS_MS[1] + 5, &mut due);
            assert_eq!(due, vec![WindowId(3)]);
            assert_eq!(
                pending.wait_ms(1_000 + DECORATION_REASSERT_DELAYS_MS[1] + 5, 250),
                (DECORATION_REASSERT_DELAYS_MS[2] - (DECORATION_REASSERT_DELAYS_MS[1] + 5)) as u32
            );

            // Re-focusing resets the schedule from the new timestamp.
            pending.schedule(WindowId(3), 1_200);
            assert_eq!(
                pending.wait_ms(1_200, 250),
                DECORATION_REASSERT_DELAYS_MS[0] as u32
            );

            // Removing an unmanaged window cancels pending work immediately.
            pending.remove(WindowId(3));
            assert_eq!(pending.wait_ms(1_200, 250), 250);
        }

        #[test]
        fn hotkey_input_during_suppression_does_not_invalidate_cache_after_window_ends() {
            let mut last_seen = 1_000u32;
            let mut last_key_seq = 10u64;

            // WM hotkey press + release happen during the 350ms suppression window
            // (passed_key_seq does NOT advance because the hook consumed the hotkey).
            assert!(!poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                1_100,
                10,
                false,
                true
            ));
            assert!(!poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                1_160,
                10,
                false,
                true
            ));
            assert_eq!(last_seen, 1_160);

            // Once the suppression window ends with no new input, cache MUST remain valid!
            assert!(!poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                1_160,
                10,
                true,
                true
            ));

            // Pass-through app keystroke (e.g. Page Down 100ms after preview closes)
            // increments passed_key_seq and MUST invalidate even during suppression!
            assert!(poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                1_260,
                11,
                false,
                true
            ));
            assert_eq!(last_key_seq, 11);

            // Plain pointer hover without click must NOT invalidate.
            assert!(!poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                1_800,
                11,
                true,
                false
            ));
            assert_eq!(last_seen, 1_800);

            // Real mouse click or scroll outside suppression DOES invalidate once.
            assert!(poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                2_000,
                11,
                true,
                true
            ));
            assert!(!poll_idle_user_input(
                &mut last_seen,
                &mut last_key_seq,
                2_000,
                11,
                true,
                true
            ));
        }
    }
}

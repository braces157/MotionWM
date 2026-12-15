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
    use crate::config::MotionConfig;
    use crate::controller::{Controller, ExternalWindowEvent};
    use crate::displays::{DisplayInfo, inspect_displays};
    use crate::input::{InputAction, broadcast_wincast_toggle, cursor_position};
    use crate::ipc::{
        DEFAULT_INSTANCE_MUTEX, DEFAULT_IPC_PIPE, IpcRequest, IpcResponse, SingleInstanceGuard,
        serve_one_request,
    };
    use crate::layout::{Rect, WindowId};
    use crate::model::{HandleFingerprint, WindowMode, WorkspaceModel};
    use crate::recovery::{EMERGENCY_STOP_EVENT_NAME, RecoveryJournal};
    use crate::render::clock::CompositorPacer;
    use crate::render::compositor::ActiveRenderer;
    use crate::rules::{RuleEngine, WindowIdentity, WindowRuleAction};
    use crate::win32::events::{SystemEvent, SystemEventWindow, WinEventWatcher, take_mouse_moved};
    use crate::win32::hooks::KeyboardHookGuard;
    use crate::win32::launcher_border::LauncherBorder;
    use crate::win32::{PlatformBackend, Win32Backend};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::GetCurrentThreadId;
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
        had_caption: bool,
        bar_meta: BarWindowMeta,
    }

    impl ManagedMeta {
        fn identity(&self) -> WindowIdentity {
            WindowIdentity {
                process_name: self.bar_meta.process_name.clone(),
                class_name: self.bar_meta.class_name.clone(),
                title: self.bar_meta.title.clone(),
                is_tool_window: false,
                is_popup: false,
                is_resizable: true,
                process_inaccessible: false,
            }
        }
    }

    struct IpcDrainOutcome {
        reset_previews: bool,
        reloaded: bool,
    }

    // A resize repeat can arrive while the previous preview is being prepared.
    // Give it a fresh start even when both commands drain in the same loop.
    fn command_start_ns(command: ManagerCommand, loop_ns: u64, origin: Instant) -> u64 {
        if matches!(command, ManagerCommand::Resize { .. }) {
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
    struct PendingHides(HashMap<isize, (WindowId, u64)>);

    impl PendingHides {
        fn next_event(
            &mut self,
            events: &Receiver<SystemEvent>,
            managed: &HashMap<isize, ManagedMeta>,
            now_ms: u64,
        ) -> Option<SystemEvent> {
            for event in events.try_iter() {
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
                    self.0
                        .insert(hwnd, (meta.window_id, now_ms + HIDE_GRACE_MS));
                }
            }
            self.0
                .extract_if(|_, (_, deadline)| now_ms >= *deadline)
                .find_map(|(hwnd, (id, _))| {
                    managed
                        .get(&hwnd)
                        .filter(|meta| meta.window_id == id)
                        .map(|_| SystemEvent::WindowHidden { hwnd })
                })
        }

        fn wait_ms(&self, now_ms: u64, idle_wait: u32) -> u32 {
            self.0
                .values()
                .map(|(_, deadline)| deadline.saturating_sub(now_ms))
                .min()
                .unwrap_or(u64::MAX)
                .min(u64::from(idle_wait)) as u32
        }
    }

    /// Runs the full opt-in live Windows desktop session wiring items 1–6:
    /// - EnumWindows + SetWinEventHook live window tracking & RuleEngine filtering
    /// - WH_KEYBOARD_LL global hotkey & bare-Win Wincast routing
    /// - Per-monitor animated preview overlays + compositor clock pacing + 350 ms watchdog
    /// - Focus/unfocused DWM borders & rounded corners
    /// - Display hotplug / DPI / power-suspend listener
    /// - GlazeWM v3 compatible WebSocket server for YASB, Caelestia, Zebar, and custom bars
    /// - Independent emergency-stop recovery thread & named-pipe IPC
    pub fn run_live_session(config_path: Option<PathBuf>) -> Result<(), String> {
        let _instance_guard = SingleInstanceGuard::acquire(DEFAULT_INSTANCE_MUTEX)
            .map_err(|e| format!("single-instance guard: {e}"))?;

        let mut config = load_or_default_config(config_path.as_deref())?;
        let mut rules = config
            .build_rule_engine()
            .map_err(|e| format!("rule engine: {e}"))?;

        let display_report = inspect_displays(config.gap_config())
            .map_err(|e| format!("display inspection: {e}"))?;
        let specs: Vec<_> = display_report
            .displays
            .iter()
            .map(|d| d.to_monitor_spec(1, config.gap_config()))
            .collect();
        let primary_idx = display_report
            .displays
            .iter()
            .position(|d| d.is_primary)
            .unwrap_or(0);

        let mut model = WorkspaceModel::new(specs, primary_idx)
            .map_err(|e| format!("workspace model init: {e}"))?;
        apply_layout_defaults(&mut model, None, &config);
        let journal = RecoveryJournal::with_async_file(RecoveryJournal::default_journal_path());
        let backend = Win32Backend::new();
        let mut controller = Controller::new(model, backend, journal.clone());
        controller.set_motion(config.motion);

        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let _emergency_thread =
            spawn_emergency_stop_watchdog(journal.clone(), Arc::clone(&shutdown_flag));

        let (sys_tx, sys_rx) = mpsc::channel::<SystemEvent>();
        let (input_tx, input_rx) = mpsc::channel::<InputAction>();
        let (compat_tx, compat_rx) = mpsc::channel::<CompatCommand>();
        let (ipc_tx, ipc_rx) = mpsc::channel::<IpcCommand>();
        let (tick_tx, tick_rx) = mpsc::channel::<()>();

        // Install Win32 system window, WinEvent hooks, and low-level keyboard hook.
        let _sys_window = SystemEventWindow::create()?;
        let _win_events = WinEventWatcher::install(sys_tx)?;
        let kb_hook = KeyboardHookGuard::install(config.input.resize_step_percent, input_tx)?;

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
        discovered.reverse();
        for win in discovered {
            if win.is_minimized {
                continue;
            }
            let action = rules.evaluate(&win.identity);
            if matches!(action, WindowRuleAction::Ignore) {
                continue;
            }
            let mon_idx = monitor_for_rect(controller.model(), win.rect).unwrap_or(primary_idx);
            let win_id = WindowId(next_win_id);
            next_win_id += 1;
            let floating_rect = match action {
                WindowRuleAction::Float { .. } => Some(win.rect),
                _ => None,
            };
            let now_ns = origin.elapsed().as_nanos() as u64;
            let already_fullscreen =
                is_managed_window_fullscreen(&controller, win.fingerprint.hwnd, mon_idx);
            let opened = if already_fullscreen {
                if controller
                    .model_mut()
                    .open_window(
                        win_id,
                        Some(win.fingerprint),
                        Some(mon_idx),
                        Some(1),
                        floating_rect,
                    )
                    .is_ok()
                {
                    let _ = controller.model_mut().set_native_fullscreen(win_id, true);
                    let _ = controller.model_mut().bump_generation();
                    true
                } else {
                    false
                }
            } else {
                controller
                    .execute_command(
                        ManagerCommand::OpenWindow {
                            window: win_id,
                            handle: Some(win.fingerprint),
                            monitor: Some(mon_idx),
                            workspace: Some(1),
                            floating: floating_rect,
                        },
                        now_ns,
                    )
                    .is_ok()
            };
            if opened {
                hwnd_by_win.insert(win_id, win.fingerprint.hwnd);
                by_hwnd.insert(
                    win.fingerprint.hwnd,
                    ManagedMeta {
                        window_id: win_id,
                        fingerprint: win.fingerprint,
                        drag_pointer: None,
                        had_caption: Win32Backend::window_has_caption(win.fingerprint.hwnd),
                        bar_meta: BarWindowMeta {
                            process_name: win.identity.process_name,
                            class_name: win.identity.class_name,
                            title: win.identity.title,
                        },
                    },
                );
                if already_fullscreen {
                    let highlighted = controller.model().focused_window();
                    reapply_visible_bounds(&mut controller, &by_hwnd, highlighted, &config);
                }
            }
        }
        // Discovery has no presenter. Do not retarget the first live command from a fictitious opening pose.
        controller.cancel_previews();
        sync_visible_windows(controller.model(), &mut renderer);
        let initial_highlighted = controller.model().focused_window();
        apply_all_decorations(&mut controller, &by_hwnd, initial_highlighted, &config);

        // Start GlazeWM-compatible WebSocket server for YASB / Caelestia / Zebar / custom bars.
        let initial_snap = build_bar_snapshot(controller.model(), false, &by_hwnd);
        let bar_ws = if config.bar_compat.enabled {
            let ws_wake = Arc::clone(&wake_fn);
            match CompatWsServer::start_with_wake(
                &config.bar_compat.bind_addr,
                initial_snap,
                Some(compat_tx),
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

        let mut last_resize_mode = false;
        let mut last_foreground = None;
        let mut launcher_focus: Option<LauncherFocus> = None;
        let mut pending_focus: Option<PendingFocus> = None;
        let mut last_settle_poll = Instant::now();
        let mut last_wm_activity_tick_ms: u64 = unsafe { GetTickCount64() };
        let mut last_seen_input_tick: u32 = last_input_tick_ms();
        let mut last_passed_key_seq: u64 = crate::win32::hooks::passed_app_key_seq();
        let mut last_idle_cursor = cursor_position();
        let mut pending_content_warm_at: Option<Instant> = None;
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
                        kb_hook.in_resize_mode(),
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
            while let Ok(action) = input_rx.try_recv() {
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
                        let opening = foreground.and_then(Win32Backend::current_pid) != Some(pid);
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
                                kb_hook.in_resize_mode(),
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
                        if broadcast_wincast_toggle(&config.input.bare_win_message).is_err() {
                            launcher_focus = None;
                        }
                    }
                    InputAction::Command(cmd) => {
                        execute_and_animate(
                            &mut controller,
                            &mut renderer,
                            &pacer,
                            &hwnd_by_win,
                            &by_hwnd,
                            &config,
                            bar_ws.as_ref(),
                            kb_hook.in_resize_mode(),
                            cmd,
                            command_start_ns(cmd, now_ns, origin),
                            &mut pending_focus,
                            &mut pending_decorations,
                            &mut hover,
                            &mut last_foreground,
                        );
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

            // Detect resize-mode changes for YASB/Zebar binding mode widgets.
            let in_resize = kb_hook.in_resize_mode();
            if in_resize != last_resize_mode {
                last_resize_mode = in_resize;
                if let Some(ws) = &bar_ws {
                    let snap = build_bar_snapshot(controller.model(), in_resize, &by_hwnd);
                    let modes = snap.binding_modes_json();
                    ws.update_snapshot(snap);
                    ws.publish_event("binding_modes_changed", modes);
                }
            }

            // Bar commands and keyboard shortcuts use the same transition path.
            while let Ok(action) = compat_rx.try_recv() {
                last_wm_activity_tick_ms = unsafe { GetTickCount64() };
                let model = controller.model();
                let monitor = model.focused_monitor();
                let workspace = model.active_workspace(monitor).expect("focused monitor");
                let command = match action {
                    CompatCommand::FocusWorkspace { ref name }
                    | CompatCommand::MoveToWorkspace { ref name } => {
                        let snap = build_bar_snapshot(model, in_resize, &by_hwnd);
                        let Some((mon, workspace)) = snap.resolve_workspace_name(name) else {
                            continue;
                        };
                        if matches!(action, CompatCommand::FocusWorkspace { .. }) {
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
                execute_and_animate(
                    &mut controller,
                    &mut renderer,
                    &pacer,
                    &hwnd_by_win,
                    &by_hwnd,
                    &config,
                    bar_ws.as_ref(),
                    in_resize,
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
                handle_system_event(
                    ev,
                    &mut controller,
                    &mut renderer,
                    &pacer,
                    &mut last_displays,
                    &rules,
                    &config,
                    bar_ws.as_ref(),
                    in_resize,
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

            // 4. Drain named-pipe CLI IPC requests.
            let previous_layout = config.layout.clone();
            let previous_motion = config.motion;
            let previous_appearance = config.appearance.clone();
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
                if !config.appearance.hover_highlight {
                    hover.clear();
                    hover_dirty = false;
                }
                let ignored_hwnds: Vec<isize> = by_hwnd
                    .iter()
                    .filter(|(_, meta)| {
                        matches!(rules.evaluate(&meta.identity()), WindowRuleAction::Ignore)
                    })
                    .map(|(&hwnd, _)| hwnd)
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
                        in_resize,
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

            let layout_changed = previous_layout.modes() != config.layout.modes()
                || previous_layout.default_mode != config.layout.default_mode
                || previous_layout.local_workspaces_per_monitor
                    != config.layout.local_workspaces_per_monitor
                || previous_layout.max_workspaces_per_monitor
                    != config.layout.max_workspaces_per_monitor;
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
            if previous_motion != config.motion || previous_appearance != config.appearance {
                renderer.reconfigure_or_switch(&last_displays, &config);
                sync_visible_windows(controller.model(), &mut renderer);
            }
            if layout_changed {
                apply_layout_defaults(controller.model_mut(), Some(&previous_layout), &config);
                let highlighted = hover.highlighted(
                    controller.model().focused_window(),
                    config.appearance.hover_highlight,
                );
                reapply_visible_bounds(&mut controller, &by_hwnd, highlighted, &config);
                if let Some(ws) = &bar_ws {
                    ws.update_snapshot(build_bar_snapshot(controller.model(), in_resize, &by_hwnd));
                    ws.publish_event("workspace_updated", json!({}));
                }
            }

            // 4b. Mouse hover border highlight (throttled to 16 ms; never changes focus).
            if take_mouse_moved() {
                hover_dirty = true;
            }
            if !config.appearance.hover_highlight {
                hover_dirty = false;
            }
            let hover_poll_eligible = config.appearance.hover_highlight
                && !controller.model().is_paused()
                && controller.model().dragging_window().is_none()
                && !renderer.is_visible()
                && launcher_focus.is_none();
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
                    if let Some((old_hi, new_hi)) = hover.update(cursor, hit, focused, now_ms) {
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
                pacer.complete_pending_frame();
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
            if !controller.model().is_paused() {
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
                let _ = controller.poll_settle_checks(now_ms);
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
                        let title_refreshed = refresh_window_title(
                            fg_hwnd,
                            &controller,
                            &mut renderer,
                            &mut by_hwnd,
                            bar_ws.as_ref(),
                            in_resize,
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
                                in_resize,
                                now_ns,
                                &mut pending_focus,
                                &mut pending_decorations,
                                &mut hover,
                                &mut last_foreground,
                            );
                        } else if !title_refreshed && user_acted_in_app {
                            renderer.invalidate_user_content(wid);
                            pending_content_warm_at =
                                Some(Instant::now() + Duration::from_millis(800));
                        } else if title_refreshed {
                            pending_content_warm_at =
                                Some(Instant::now() + Duration::from_millis(800));
                        }
                    }
                    last_idle_cursor = cur_pos;
                    if pending_content_warm_at.is_some_and(|at| Instant::now() >= at) {
                        pending_content_warm_at = None;
                        warm_visible_cache(controller.model(), &hwnd_by_win, &mut renderer, now_ns);
                    }
                    if let ActiveRenderer::Hybrid { compositor, .. } = &mut renderer {
                        compositor.expire_departures();
                        if compositor.shrink_cache_due(now_ns) {
                            warm_visible_cache(
                                controller.model(),
                                &hwnd_by_win,
                                &mut renderer,
                                now_ns,
                            );
                        }
                    }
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
            let wait_ms = pending_hides.wait_ms(now_wait_ms, wait_ms);
            let wait_ms = pending_decorations.wait_ms(now_wait_ms, wait_ms);
            let hover_wait_eligible = hover_dirty
                && config.appearance.hover_highlight
                && !controller.model().is_paused()
                && controller.model().dragging_window().is_none()
                && !renderer.is_visible()
                && launcher_focus.is_none();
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
        let report = controller.emergency_stop_and_restore();
        println!(
            "MotionWM session exited cleanly (restored={}, skipped_stale={}, failed={}).",
            report.restored, report.skipped_stale, report.failed
        );
        Ok(())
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
        if renderer.is_visible() {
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
        in_resize_mode: bool,
        command: ManagerCommand,
        now_ns: u64,
        pending_focus: &mut Option<PendingFocus>,
        pending_decorations: &mut PendingDecorations,
        hover: &mut HoverHighlight,
        last_foreground: &mut Option<isize>,
    ) {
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
                renderer.clear_capture();
                let _ = unsafe { ShowWindowAsync(HWND(fp.hwnd as *mut _), SW_MINIMIZE) };
            }
            return;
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
            return;
        }
        let prev_hovered = hover.clear();
        let workspace_area = command
            .workspace_switch(controller.model())
            .and_then(|(monitor, _)| controller.model().monitor_spec(monitor))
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
                return;
            }
        };

        sync_visible_windows(controller.model(), renderer);
        let hidden_windows: Vec<WindowId> = transition
            .visibility_changes
            .iter()
            .filter(|c| c.after == crate::layout::Visibility::Hidden)
            .map(|c| c.window)
            .collect();
        if matches!(
            command,
            ManagerCommand::TogglePause
                | ManagerCommand::CloseWindow { .. }
                | ManagerCommand::MinimizeWindow { .. }
        ) {
            renderer.clear_capture();
        } else {
            if !hidden_windows.is_empty() {
                renderer.evict_hidden_windows(&hidden_windows);
            }
            if workspace_area.is_some() {
                renderer.finish_capture();
            }
        }
        if workspace_area.is_none() && controller.timeline().generation() == transition.generation {
            renderer.after_placement(
                transition.generation,
                controller.timeline_mut(),
                hwnd_by_win,
                &hidden_windows,
            );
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
        let mut schedule_decorate = |id: WindowId, controller: &mut Controller<Win32Backend>| {
            if let Some(meta) = hwnd_by_win.get(&id).and_then(|hwnd| by_hwnd.get(hwnd)) {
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
                    | ManagerCommand::MoveAndFollow { .. }
                    | ManagerCommand::FocusWindow { .. }
                    | ManagerCommand::FocusDirection { .. }
            )
        {
            schedule_decorate(after, controller);
        }
        if let ManagerCommand::OpenWindow { window, .. } = command
            && Some(window) != transition.focused_window_after
        {
            schedule_decorate(window, controller);
        }
        if let ManagerCommand::SetNativeFullscreen { window, .. } = command {
            schedule_decorate(window, controller);
        }

        if let Some(ws) = bar_ws {
            let snap = build_bar_snapshot(controller.model(), in_resize_mode, by_hwnd);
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
                ManagerCommand::SwitchWorkspace { .. } => "workspace_activated",
                ManagerCommand::MoveAndFollow { .. }
                | ManagerCommand::SwapDirection { .. }
                | ManagerCommand::MoveDirection { .. } => "focused_container_moved",
                ManagerCommand::TogglePause => "pause_changed",
                ManagerCommand::ToggleSplitAxis
                | ManagerCommand::CycleLayout { .. }
                | ManagerCommand::SetLayoutMode { .. } => "tiling_direction_changed",
                ManagerCommand::FocusDirection { .. } | ManagerCommand::FocusWindow { .. } => {
                    "focus_changed"
                }
                _ => "workspace_updated",
            };
            let payload = match command {
                ManagerCommand::TogglePause => {
                    json!({ "isPaused": controller.model().is_paused() })
                }
                _ => json!({}),
            };
            ws.update_snapshot(snap);
            if workspace_area.is_some() && matches!(command, ManagerCommand::FocusWindow { .. }) {
                ws.publish_event("workspace_activated", json!({}));
            }
            if previous_layout != active_layout(controller.model())
                && matches!(
                    command,
                    ManagerCommand::MoveDirection { .. } | ManagerCommand::DropTile { .. }
                )
            {
                ws.publish_event("tiling_direction_changed", json!({}));
            }
            if event_name == "focused_container_moved"
                && (transition.focused_monitor_before != transition.focused_monitor_after
                    || transition.focused_window_before != transition.focused_window_after)
            {
                ws.publish_event("focus_changed", json!({}));
            }
            ws.publish_event(event_name, payload);
        }

        if matches!(
            command,
            ManagerCommand::SwitchWorkspace { .. }
                | ManagerCommand::MoveAndFollow { .. }
                | ManagerCommand::FocusDirection { .. }
                | ManagerCommand::MoveDirection { .. }
                | ManagerCommand::SwapDirection { .. }
                | ManagerCommand::DropTile { .. }
                | ManagerCommand::ToggleFloating
                | ManagerCommand::ToggleFullscreen
                | ManagerCommand::ToggleMinimized
                | ManagerCommand::CloseWindow { .. }
                | ManagerCommand::MinimizeWindow { .. }
        ) && (transition.focused_window_after != transition.focused_window_before
            || transition.focused_monitor_after != transition.focused_monitor_before
            || matches!(
                command,
                ManagerCommand::SwitchWorkspace { .. } | ManagerCommand::MoveAndFollow { .. }
            ))
        {
            let target_win = transition.focused_window_after;
            let target_hwnd = target_win.and_then(|id| hwnd_by_win.get(&id).copied());
            *pending_focus = Some(PendingFocus::new(
                target_hwnd,
                target_win,
                now_ns / 1_000_000,
            ));
        }
        *last_foreground = controller.backend().foreground_hwnd();
    }

    fn refresh_window_title(
        hwnd: isize,
        controller: &Controller<Win32Backend>,
        renderer: &mut ActiveRenderer,
        by_hwnd: &mut HashMap<isize, ManagedMeta>,
        bar_ws: Option<&CompatWsServer>,
        in_resize_mode: bool,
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
            ws.update_snapshot(build_bar_snapshot(
                controller.model(),
                in_resize_mode,
                by_hwnd,
            ));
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
        in_resize_mode: bool,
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
        renderer.remove_source(id, |area| controller.cancel_preview(Some(area)));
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
            in_resize_mode,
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
        last_displays: &mut Vec<DisplayInfo>,
        rules: &RuleEngine,
        config: &MotionConfig,
        bar_ws: Option<&CompatWsServer>,
        in_resize_mode: bool,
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
                    in_resize_mode,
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
                            in_resize_mode,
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
                    let action = rules.evaluate(&win.identity);
                    if matches!(action, WindowRuleAction::Ignore) {
                        return;
                    }
                    let win_id = WindowId(*next_win_id);
                    *next_win_id += 1;
                    let mon_idx = monitor_for_rect(controller.model(), win.rect);
                    let floating = match action {
                        WindowRuleAction::Float { .. } => Some(win.rect),
                        _ => None,
                    };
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
                                    in_resize_mode,
                                    by_hwnd,
                                ));
                            }
                        }
                    } else {
                        let command = ManagerCommand::OpenWindow {
                            window: win_id,
                            handle: Some(win.fingerprint),
                            monitor: mon_idx,
                            workspace: None,
                            floating,
                        };
                        execute_and_animate(
                            controller,
                            renderer,
                            pacer,
                            hwnd_by_win,
                            by_hwnd,
                            config,
                            bar_ws,
                            in_resize_mode,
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
                if refresh_window_title(hwnd, controller, renderer, by_hwnd, bar_ws, in_resize_mode)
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
                        in_resize_mode,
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
                        in_resize_mode,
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
                        in_resize_mode,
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
                        && !had_caption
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
                            in_resize_mode,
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
            SystemEvent::DisplayChanged => {
                renderer.cancel_and_hide();
                controller.cancel_previews();
                pacer.set_active(false);
                renderer.clear_capture();
                if let Ok(rep) = inspect_displays(config.gap_config()) {
                    *last_displays = rep.displays;
                    renderer.rebuild(last_displays, config);
                    sync_visible_windows(controller.model(), renderer);
                    if let Some(ws) = bar_ws {
                        ws.update_snapshot(build_bar_snapshot(
                            controller.model(),
                            in_resize_mode,
                            by_hwnd,
                        ));
                        ws.publish_event("monitor_updated", json!({}));
                    }
                }
            }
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
        let mut reset_previews = false;
        let mut reloaded = false;
        let requests = reload_requested
            .then_some((IpcRequest::Reload, None))
            .into_iter()
            .chain(
                ipc_rx
                    .try_iter()
                    .map(|IpcCommand::Request { req, reply }| (req, Some(reply))),
            );
        for (req, reply) in requests {
            let resp = match req {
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
                IpcRequest::Reload => match load_or_default_config(config_path) {
                    Ok(new_cfg) => match new_cfg.build_rule_engine() {
                        Ok(new_rules) => {
                            kb_hook.set_resize_step_percent(new_cfg.input.resize_step_percent);
                            controller.set_motion(new_cfg.motion);
                            *config = new_cfg;
                            *rules = new_rules;
                            reloaded = true;
                            IpcResponse::ok("reloaded configuration")
                        }
                        Err(err) => IpcResponse::err(format!("reload rule error: {err}")),
                    },
                    Err(err) => IpcResponse::err(format!("reload rejected: {err}")),
                },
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
            };
            reset_previews |= resp.ok && !matches!(req, IpcRequest::Status);
            if let Some(reply) = reply {
                let _ = reply.send(resp);
            } else if !resp.ok {
                eprintln!("MotionWM reload failed: {}", resp.message);
            }
        }
        IpcDrainOutcome {
            reset_previews,
            reloaded,
        }
    }

    fn active_layout(model: &WorkspaceModel) -> crate::model::LayoutMode {
        let monitor = model.focused_monitor();
        model
            .active_workspace(monitor)
            .and_then(|ws| model.workspace_layout_mode(monitor, ws))
            .expect("active workspace")
    }

    fn apply_layout_defaults(
        model: &mut WorkspaceModel,
        previous: Option<&crate::config::LayoutSection>,
        config: &MotionConfig,
    ) {
        let configured_modes = config.layout.modes();
        model.configure_workspaces(
            config.layout.local_workspaces_per_monitor,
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
                let _ = model.set_workspace_layout_mode(monitor, ws_num, mode);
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
            let _ = controller
                .backend_mut()
                .apply_decorations(meta.fingerprint, None, false);
            return;
        }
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
        in_resize_mode: bool,
        by_hwnd: &HashMap<isize, ManagedMeta>,
    ) -> BarStateSnapshot {
        BarStateSnapshot::from_model(model, in_resize_mode, &|win_id| {
            by_hwnd
                .values()
                .find(|m| m.window_id == win_id)
                .map(|m| m.bar_meta.clone())
        })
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

    fn load_or_default_config(path: Option<&Path>) -> Result<Arc<MotionConfig>, String> {
        match path {
            Some(p) => MotionConfig::load_file(p).map_err(|e| e.to_string()),
            None => Ok(Arc::new(MotionConfig::default())),
        }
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

    /// Independent OS thread that uncloaks every hidden window if `Local\MotionWM_EmergencyStop_V1`
    /// is signaled, even if the main Win32 loop is hung.
    fn spawn_emergency_stop_watchdog(
        journal: RecoveryJournal,
        shutdown_flag: Arc<AtomicBool>,
    ) -> Option<thread::JoinHandle<()>> {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::PCWSTR;

        let wide: Vec<u16> = EMERGENCY_STOP_EVENT_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let event = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }.ok()?;
        let raw_event = event.0 as usize;

        thread::Builder::new()
            .name("motionwm-emergency-recovery".to_owned())
            .spawn(move || {
                let handle = windows::Win32::Foundation::HANDLE(raw_event as *mut _);
                while !shutdown_flag.load(Ordering::Acquire) {
                    let wait = unsafe { WaitForSingleObject(handle, 250) };
                    if wait == WAIT_OBJECT_0 {
                        shutdown_flag.store(true, Ordering::Release);
                        // Allow normal teardown to finish first. A blocked UI
                        // leaves the recovery records and shell tags for a retry.
                        thread::sleep(Duration::from_millis(350));
                        let mut backend = Win32Backend::for_watchdog();
                        let _ = journal.restore_snapshot(&mut backend);
                        break;
                    }
                }
                let _ = unsafe { CloseHandle(handle) };
            })
            .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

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

        fn registered(window: u32) -> ManagedMeta {
            ManagedMeta {
                window_id: WindowId(window),
                fingerprint: HandleFingerprint { hwnd: 42, pid: 7 },
                drag_pointer: None,
                had_caption: true,
                bar_meta: BarWindowMeta {
                    process_name: String::new(),
                    class_name: String::new(),
                    title: String::new(),
                },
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

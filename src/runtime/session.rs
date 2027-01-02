use super::*;

/// Runs the opt-in Windows desktop session.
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
        rules,
        bindings,
    } = load_or_default_config(config_path.as_deref())?;
    if follow_animation_switch(&mut config, Win32Backend::has_animations()) {
        println!("Windows has its animations switched off, so nothing moves here either.");
    }
    follow_windows_theme(&mut config, Win32Backend::is_light_theme());

    let session_path = config_path
        .as_ref()
        .map(|p| p.with_extension("session.json"))
        .unwrap_or_else(|| RecoveryJournal::default_journal_path().with_file_name("session.json"));
    let journal = RecoveryJournal::with_file(RecoveryJournal::default_journal_path());
    let mut backend = Win32Backend::new();
    backend.set_recovery_journal(journal.clone());
    let mut taskbar = crate::win32::taskbar::TaskbarGuard::new(journal.clone());
    // Discovery excludes cloaked windows left behind by a crashed process.
    // Apply or restore taskbar state before inspecting displays so rcWork is accurate on frame 0.
    if config.appearance.hide_taskbar {
        let inherited = journal.taskbar_recovery();
        journal.restore_windows_only(&mut backend);
        backend.restore_left_styles(crate::win32::WindowOrder::now().all());
        if let Err(err) = taskbar.hide(inherited) {
            eprintln!("MotionWM could not hide taskbar: {err}");
        }
    } else {
        journal.restore_all(&mut backend);
        backend.restore_left_styles(crate::win32::WindowOrder::now().all());
    }

    let display_report =
        inspect_displays(config.gap_config()).map_err(|e| format!("display inspection: {e}"))?;
    let primary_idx = display_report
        .displays
        .iter()
        .position(|d| d.is_primary)
        .unwrap_or(0);
    let model = desktop_model_for(&display_report.displays, &config, &[])
        .ok_or("No usable display geometry")?;
    let mut disconnected = Disconnected::default();
    let mut controller = Controller::new(model, backend, journal.clone());
    controller.set_motion(config.motion);
    controller
        .set_hide_inactive_workspace_windows(config.appearance.hide_inactive_workspace_windows);

    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let _emergency_thread =
        spawn_emergency_stop_watchdog(journal.clone(), Arc::clone(&shutdown_flag));

    let (sys_tx, sys_rx) = mpsc::channel::<SystemEvent>();
    let (input_tx, input_rx) = mpsc::channel();
    let (compat_tx, compat_rx) = mpsc::channel::<CompatCommand>();
    let (ipc_tx, ipc_rx) = mpsc::channel::<IpcCommand>();
    let (tick_tx, tick_rx) = mpsc::channel::<()>();
    let (gesture_tx, gesture_rx) = mpsc::channel::<crate::config::GestureTrigger>();

    // Install Win32 system window, WinEvent hooks, and low-level keyboard hook.
    let _sys_window = SystemEventWindow::create()?;
    let _win_events = WinEventWatcher::install(sys_tx.clone())?;
    let mut router = crate::input::HotkeyRouter::new(config.input.resize_step_percent);
    router.install_bindings(&config, bindings);
    let kb_hook = KeyboardHookGuard::start(router, input_tx.clone())?;

    // Prepare per-monitor click-through renderer and compositor clock pacer.
    let origin = Instant::now();
    let ui_thread = unsafe { GetCurrentThreadId() };
    let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = unsafe { PostThreadMessageW(ui_thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    });
    let last_displays = effective_displays(&display_report.displays, &config, &[]);
    let renderer = ActiveRenderer::new(&last_displays, origin, &config, Arc::clone(&wake_fn));
    let pacer_wake = Arc::clone(&wake_fn);
    let pacer = CompositorPacer::spawn(move |_| {
        let _ = tick_tx.send(());
        pacer_wake();
    });

    let (windows, routed) = discover_windows(&mut controller, &rules, primary_idx);
    let mut initial = controller.model().clone();
    initial.refresh_layouts();
    let restored = Session::load(&session_path).is_some_and(|saved| {
        saved.restore(
            &mut initial,
            &display_keys(&last_displays),
            window_identities(&windows.by_hwnd),
            &routed,
            &mut disconnected,
        )
    });
    let bars = Bars::start(&initial, &config, &windows, compat_tx, &wake_fn);
    if tabs_available(&config, bars.server.as_ref()) {
        initial.configure_profiles(&config, true);
    }
    let _ipc_thread = spawn_ipc_server(ipc_tx, Arc::clone(&shutdown_flag), Arc::clone(&wake_fn));

    let initial_foreground = controller.backend().foreground_hwnd();
    let initial_elevated = initial_foreground
        .and_then(Win32Backend::current_pid)
        .is_some_and(Win32Backend::is_out_of_reach);
    let gesture_bindings = compile_gesture_binding_map(&config);
    let gesture_wake = Arc::clone(&wake_fn);
    let gestures_guard = crate::win32::gestures::TouchpadGestureGuard::start(
        &config.gestures,
        gesture_tx.clone(),
        move || gesture_wake(),
    );

    let mut session = LiveSession {
        bars,
        focus: FocusTracker {
            last_foreground: initial_foreground,
            foreground_elevated: initial_elevated,
            ..Default::default()
        },
        last_settle_poll: Instant::now(),
        activity: Activity {
            workspace_keys_applied: 0,
            last_wm_tick: unsafe { GetTickCount64() },
            last_wm_command_tick: 0,
            last_input: last_input_tick_ms(),
            last_key_seq: crate::win32::hooks::passed_app_key_seq(),
            consumed_enter_seq: 0,
            command_key_seq: crate::win32::hooks::command_key_seq(),
            keys_before_command: crate::win32::hooks::passed_app_key_seq(),
            took_over: false,
            mouse_was_down: false,
            looks_left: 0,
            looked_at: Instant::now(),
            cursor: cursor_position(),
            title_foreground: None,
        },
        wincast_message: None,
        pending_hides: PendingHides::default(),
        pending_scratchpads: Vec::new(),
        openings: Default::default(),
        floats: Default::default(),
        edge_drag: None,
        carried: None,
        offered: Default::default(),
        wheel_areas: Vec::new(),
        overview: Default::default(),
        jump: Default::default(),
        switcher: Default::default(),
        gestures_guard,
        gesture_tx,
        gesture_bindings,
        input_tx,
        wake_fn: Arc::clone(&wake_fn),
        desktop: DesktopState {
            displays: last_displays,
            connected_bar_hosts: Vec::new(),
            tracked_bar_hwnds: Vec::new(),
            disconnected,
            shell: Win32Backend::shell_window(),
            ..Default::default()
        },
        taskbar,
        windows,
        pacer,
        renderer,
        origin,
        shutdown_flag,
        controller,
        config,
        config_path,
        rules,
    };
    // New windows still get their tiles without it, only a moment later.
    let _new_windows = NewWindowWatcher::install(sys_tx, wake_fn)
        .inspect_err(|err| eprintln!("MotionWM cannot see new windows early: {err}"));
    let inbox = Inbox {
        input: input_rx,
        bar: compat_rx,
        system: sys_rx,
        ipc: ipc_rx,
        ticks: tick_rx,
        gestures: gesture_rx,
    };
    if let Err(err) = session.begin(initial, restored || !routed.is_empty()) {
        let _ = session.taskbar.restore();
        session.controller.recover_windows();
        session.bars.stop();
        return Err(format!("initial placement failed: {err}"));
    }
    spawn_exec_once(&session.config.exec_once);
    println!(
        "MotionWM live session active on {} displays ({} managed windows, renderer={}). Press Alt+Shift+Q or run `motionwm stop` to exit.",
        session.controller.model().monitor_count(),
        session.windows.by_hwnd.len(),
        session.renderer.mode().as_str()
    );
    let result = session.run(&inbox, &kb_hook);
    session.shutdown_flag.store(true, Ordering::Release);
    if let Err(err) = &result
        && let Some(pending) = session.desktop.pending_reload.take()
    {
        let _ = pending.reply.send(IpcResponse::err(err.clone()));
    }
    // Stop accepting shortcuts now, but restore the desktop before joining.
    kb_hook.request_stop();
    session.shutdown(&session_path);
    drop(kb_hook);
    result
}

impl LiveSession {
    /// Arranges the windows for the first time. They glide into their tiles.
    pub(super) fn begin(
        &mut self,
        model: WorkspaceModel,
        focus: bool,
    ) -> Result<(), ControllerError> {
        match self.install(model, self.origin.elapsed().as_nanos() as u64, focus) {
            // One window that refuses must not keep all others from their tiles. The model
            // is in place, and the next refresh tries again.
            Err(ControllerError::Platform(err)) => {
                eprintln!("MotionWM could not place every window: {err}");
            }
            result => result?,
        }
        let highlighted = self.controller.model().focused_window();
        apply_all_decorations(
            &mut self.controller,
            &self.windows.by_hwnd,
            highlighted,
            &self.config,
        );
        self.sync_border_overlays();
        self.tell_bars("workspace_updated");
        let current_fg = self.controller.backend().foreground_hwnd();
        self.set_last_foreground(current_fg);
        Ok(())
    }

    fn run(&mut self, inbox: &Inbox, kb_hook: &KeyboardHookGuard) -> Result<(), String> {
        let startup_ms = self.origin.elapsed().as_millis() as u64;
        for &id in self.windows.hwnd_by_win.keys() {
            self.focus.decorations.schedule(id, startup_ms);
        }
        self.check_floats(startup_ms);
        if !self.renderer.is_visible() {
            warm_visible_cache(
                self.controller.model(),
                &self.windows.hwnd_by_win,
                &mut self.renderer,
                self.origin.elapsed().as_nanos() as u64,
                Occasion::Idle,
            );
        }

        while !self.shutdown_flag.load(Ordering::Acquire) {
            kb_hook.check_running()?;
            pump_win32_messages();
            let now_ns = self.origin.elapsed().as_nanos() as u64;

            let foreground = self.sync_foreground(now_ns);
            self.cover_for_switcher(now_ns);
            let _ = self.process_switcher_clicks(now_ns);
            self.drain_gestures(&inbox.gestures);
            let keyboard_reload = self.keyboard(&inbox.input, foreground, now_ns);
            let bar_reload = self.bar_commands(&inbox.bar, now_ns);
            self.system_events(&inbox.system, now_ns);
            if self.edge_drag.is_some() {
                self.follow_edge(edges::Mouse::now());
            }
            self.watch_carried(now_ns);
            self.let_strips_go(now_ns);
            self.bring_in_clicked(now_ns);
            self.run_overview(now_ns);
            self.run_jump();
            self.run_switcher(now_ns);
            self.offer_windows();
            self.refresh_displays(now_ns);
            let reset_previews =
                self.process_ipc(&inbox.ipc, keyboard_reload || bar_reload, kb_hook, now_ns);
            let mouse_moved = self.pointer(foreground, now_ns);
            self.controller
                .show_late_windows(self.origin.elapsed().as_nanos() as u64);
            self.render(&inbox.ticks);
            let keyboard = || kb_hook.check_running();
            self.settle(foreground, mouse_moved, now_ns, keyboard);
            self.poll_openings(now_ns);
            self.look_ahead(foreground, mouse_moved, now_ns);
            // Keyboard, window events and compositor ticks wake us immediately.
            if self.shutdown_flag.load(Ordering::Acquire) {
                break;
            }

            self.wait_for_input(reset_previews);
        }
        Ok(())
    }

    fn wait_for_input(&mut self, reset_previews: bool) {
        let wait_ms = if self.controller.has_pending_settle()
            || self.controller.has_hidden_work()
            || self.renderer.has_post_slide_hold()
        {
            12
        } else if self.renderer.is_visible()
            || self.renderer.is_leaving()
            || self.focus.pending.is_some()
        {
            25
        } else {
            250
        };
        let now_wait_ms = self.origin.elapsed().as_millis() as u64;
        if self.controller.model().is_paused() || self.renderer.is_visible() || reset_previews {
            self.focus.launcher = None;
        }
        let wait_ms = self
            .focus
            .launcher
            .as_ref()
            .and_then(|g| g.expires_ms)
            .map_or(wait_ms, |end| {
                end.saturating_sub(now_wait_ms).min(u64::from(wait_ms)) as u32
            });
        let moves = self.renderer.is_visible() || self.edge_drag.is_some();
        let wait_ms = match self.desktop.refresh_at {
            Some(due) if due > now_wait_ms => u64::from(wait_ms).min(due - now_wait_ms) as u32,
            Some(_)
                if self
                    .desktop
                    .is_refresh_due(now_wait_ms, self.controller.model(), moves) =>
            {
                0
            }
            _ => wait_ms,
        };
        let wait_ms = if self.desktop.pending_reload.is_some() {
            wait_ms.min(25)
        } else {
            wait_ms
        };
        let wait_ms = self.pending_hides.wait_ms(now_wait_ms, wait_ms);
        let wait_ms = if self.controller.model().is_paused() {
            wait_ms
        } else {
            self.focus.decorations.wait_ms(now_wait_ms, wait_ms)
        };
        let wait_ms = if self.controller.backend().has_fading_borders() {
            wait_ms.min(crate::win32::borders::STEP_MS)
        } else {
            wait_ms
        };
        let wait_ms = self.float_wait_ms(now_wait_ms, wait_ms);
        let is_unseen = self.renderer.is_overview_unseen();
        let wait_ms = self.overview.wait_ms(self.edge_wait_ms(wait_ms), is_unseen);
        let wait_ms = if self.switcher.is_open() || self.jump.is_desktop_active() {
            wait_ms.min(16)
        } else {
            wait_ms
        };
        let hover_wait_eligible = self.focus.hover_dirty && self.can_poll_pointer();
        let wait_ms = if hover_wait_eligible {
            self.focus.hover.wait_ms(now_wait_ms, wait_ms)
        } else {
            wait_ms
        };
        unsafe {
            MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }

    fn shutdown(&mut self, session_path: &Path) {
        // Guaranteed clean teardown: stop pacer, hide overlays, uncloak all hidden windows.
        self.cancel_jump();
        self.cancel_switcher();
        self.end_overview();
        if let Some(guard) = self.gestures_guard.take() {
            guard.stop();
        }
        let _ = self.controller.model_mut().unswallow_all();
        self.edge_drag = None;
        self.carried = None;
        self.pacer.set_active(false);
        self.openings.release(self.controller.backend_mut());
        self.renderer.clear_capture();
        self.renderer.cancel_and_hide();
        self.bars.stop();
        let saved = Session::capture(
            self.controller.model(),
            &display_keys(&self.desktop.displays),
            window_identities(&self.windows.by_hwnd),
        )
        .with_detached(&self.desktop.disconnected);
        self.controller.backend_mut().clear_border_overlays();
        let unrestored_styles = self.controller.backend_mut().restore_styles();
        self.renderer.show_cut_offs(&[], &[]);
        if let Err(err) = self.taskbar.restore() {
            eprintln!("MotionWM could not restore taskbar on exit: {err}");
        }
        let report = self.controller.emergency_stop_and_restore();
        self.bring_back();
        if let Err(err) = saved.save(session_path) {
            eprintln!("Could not save session: {err}");
        }
        println!(
            "MotionWM session ended (restored={}, skipped_stale={}, failed={}, unrestored_styles={}).",
            report.restored, report.skipped_stale, report.failed, unrestored_styles
        );
    }
}

pub(super) fn compile_gesture_binding_map(
    config: &MotionConfig,
) -> HashMap<crate::config::GestureTrigger, crate::input::KeyboardInput> {
    let mut map = HashMap::new();
    let Ok(bindings) = crate::input::Bindings::compile(config) else {
        return map;
    };
    for (raw_key, cmd) in &config.gestures.bindings {
        if let Some(trigger) = crate::config::GestureTrigger::parse(raw_key)
            && let Some(input) = bindings.compile_action(cmd, config)
        {
            map.insert(trigger, input);
        }
    }
    map
}

fn spawn_exec_once(commands: &[String]) {
    for raw in commands {
        let Some((program, args)) = crate::input::parse_launch_command(raw) else {
            eprintln!("MotionWM skipped invalid exec_once entry {raw:?}");
            continue;
        };
        if let Err(err) = std::process::Command::new(&program).args(&args).spawn() {
            eprintln!("MotionWM could not launch exec_once {program:?}: {err}");
        }
    }
}

pub(super) fn last_input_tick_ms() -> u32 {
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

/// Set by a press until [`LiveSession::user_takes_over`] has seen it. Windows reports one
/// only to the first caller that asks.
static WAS_PRESSED: AtomicBool = AtomicBool::new(false);

/// Whether the left and the right button are down. Also remembers a press since the last
/// call, because a tap on a touchpad can be over within a frame.
fn mouse_buttons() -> [bool; 2] {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    let states = [VK_LBUTTON, VK_RBUTTON].map(|b| unsafe { GetAsyncKeyState(b.0.into()) });
    if states.iter().any(|&s| s & 1 != 0) {
        WAS_PRESSED.store(true, Ordering::Relaxed);
    }
    states.map(|s| s < 0)
}

/// Whether a button is down.
pub(super) fn mouse_pressed() -> bool {
    mouse_buttons().contains(&true)
}

/// Whether the button is down that moves and resizes windows.
pub(super) fn is_drag_button_down() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    if crate::win32::hooks::holds_window() {
        return true;
    }
    let [left, right] = mouse_buttons();
    // `GetAsyncKeyState` reports the buttons of the device, also when Windows swaps them.
    let are_swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    if are_swapped { right } else { left }
}

pub(super) fn pump_win32_messages() {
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
                backend.restore_left_styles(crate::win32::WindowOrder::now().all());
            }
        })
        .ok()?;
    Some(EmergencyWatchdog {
        shutdown,
        thread: Some(thread),
    })
}

pub(super) fn discover_windows(
    controller: &mut Controller<Win32Backend>,
    rules: &RuleEngine,
    primary_idx: usize,
) -> (WindowRegistry, Vec<WindowId>) {
    let mut windows = WindowRegistry::new();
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
        let win_id = windows.allocate();
        let rule_effects = rules.effects(&win.identity);
        let dpi = controller
            .model()
            .monitor_spec(mon_idx)
            .map_or(96, |s| s.dpi);
        let floating_rect = float_bounds(
            action,
            win.rect,
            controller
                .model()
                .monitor_usable_rect(mon_idx)
                .unwrap_or(win.rect),
            dpi,
            decision.float_options(),
            rule_effects,
        );
        let already_fullscreen =
            is_managed_window_fullscreen(controller, win.fingerprint.hwnd, mon_idx);
        let tag_destination = action
            .tag_destination(mon_idx, controller.model().monitor_count())
            .filter(|_| !already_fullscreen);
        let destination = action
            .destination(mon_idx, controller.model().monitor_count())
            .filter(|_| !already_fullscreen);
        // Build the model first. No intermediate all-on-workspace-one placement.
        let opened = if let Some((target, tags)) = tag_destination {
            routed.push(win_id);
            controller
                .model_mut()
                .open_with_tags(
                    win_id,
                    Some(win.fingerprint),
                    Some(target),
                    tags,
                    floating_rect,
                    false,
                )
                .is_ok()
        } else {
            let (target, workspace) = destination.unwrap_or((mon_idx, 1));
            if destination.is_some() {
                routed.push(win_id);
            }
            controller
                .model_mut()
                .open_at(
                    win_id,
                    Some(win.fingerprint),
                    Some(target),
                    Some(workspace),
                    floating_rect,
                    destination.is_none(),
                )
                .is_ok()
        };
        if opened {
            let float_options = decision.float_options();
            if let Some(flags) = float_options {
                controller.model_mut().float_flags(win_id, flags);
            }
            if let Some(prop) = rule_effects.scroller_proportion {
                controller
                    .model_mut()
                    .set_initial_column_share(win_id, prop.share());
            }
            if rule_effects.start_fake_fullscreen {
                let _ = controller.model_mut().set_fake_fullscreen(win_id, true);
            }
            if rule_effects.start_fullscreen && !already_fullscreen {
                let _ = controller.model_mut().set_window_fullscreen(win_id, true);
            }
            controller.set_window_motion_override(
                win_id,
                rule_effects.animation_style,
                rule_effects.no_anim,
            );
            windows.register(
                win.fingerprint.hwnd,
                win_id,
                win,
                float_options,
                rule_effects,
            );
            if already_fullscreen {
                let _ = controller.model_mut().set_native_fullscreen(win_id, true);
            }
        }
    }
    (windows, routed)
}

/// How often the pictures are taken again while a command key stays down.
const LOOK_AGAIN: Duration = Duration::from_millis(500);
const MOST_LOOKS: u32 = 6;
/// The longest that a motion waits for pictures. Most are there after 40 ms.
const FIRST_LOOK: Duration = Duration::from_millis(80);

/// Windows rounds the two times differently.
const KEY_TICK_SPREAD_MS: u32 = 16;

/// Detects genuine in-app keyboard or click input while idle without letting
/// consumed MotionWM hotkeys trigger delayed cache invalidations:
/// - Pass-through app keystrokes (`passed_app_key_seq`) ALWAYS invalidate even
///   inside the 350 ms post-WM suppression window (e.g. pressing Page Down 100 ms
///   after a preview closes).
/// - Consumed WM hotkeys do not increment `passed_app_key_seq`, and their
///   `GetLastInputInfo()` ticks are absorbed during suppression so they never
///   fire a delayed invalidation 350 ms later.
/// - No key of a command outdates it by its time alone, not even Win or Shift.
pub(super) fn poll_idle_user_input(
    last_seen_input_tick: &mut u32,
    last_passed_key_seq: &mut u64,
    inp_tick: u32,
    last_key_tick: u32,
    passed_key_seq: u64,
    outside_wm_suppression: bool,
    cursor_unchanged_or_pressed: bool,
) -> bool {
    let app_key_pressed = passed_key_seq != *last_passed_key_seq;
    *last_passed_key_seq = passed_key_seq;
    // Keys that reach an app have their own counter. Without this, holding Win for a
    // command would count as work in the app, and outdate its picture right before use.
    let by_key = inp_tick.abs_diff(last_key_tick) <= KEY_TICK_SPREAD_MS;
    let tick_changed = inp_tick != *last_seen_input_tick && !by_key;
    *last_seen_input_tick = inp_tick;
    app_key_pressed || (tick_changed && outside_wm_suppression && cursor_unchanged_or_pressed)
}

pub(super) fn sync_visible_windows(model: &WorkspaceModel, renderer: &mut ActiveRenderer) {
    let mut placements = Vec::with_capacity(16);
    model.collect_visible_placements(&mut placements);
    let visible_ids: Vec<WindowId> = placements.into_iter().map(|p| p.window).collect();
    renderer.set_visible_windows(&visible_ids);
    renderer.set_stacked_windows(model.stacked_windows());
}

pub(super) fn warm_visible_cache(
    model: &WorkspaceModel,
    hwnd_by_win: &HashMap<WindowId, isize>,
    renderer: &mut ActiveRenderer,
    now_ns: u64,
    occasion: Occasion,
) {
    if renderer.can_warm_cache() {
        let visible = visible_windows(model, hwnd_by_win);
        renderer.warm_visible_windows(&visible, now_ns, occasion);
    }
}

/// The windows on screen that a motion can move, with their places in the layout.
fn visible_windows(
    model: &WorkspaceModel,
    hwnd_by_win: &HashMap<WindowId, isize>,
) -> Vec<(WindowId, isize, Rect)> {
    let mut placements = Vec::with_capacity(16);
    model.collect_visible_placements(&mut placements);
    placements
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
        .collect()
}

impl LiveSession {
    fn finish_capture(&mut self) {
        self.pacer.set_active(false);
        self.renderer.finish_capture();
        self.sync_border_overlays();
        self.activity.last_wm_tick = unsafe { GetTickCount64() };
        self.activity.last_input = last_input_tick_ms();
        warm_visible_cache(
            self.controller.model(),
            &self.windows.hwnd_by_win,
            &mut self.renderer,
            self.origin.elapsed().as_nanos() as u64,
            Occasion::Idle,
        );
        // Somebody who holds the key goes on.
        if crate::win32::hooks::is_command_key_down() {
            self.get_ready(self.origin.elapsed().as_nanos() as u64);
        }
    }

    /// Gives windows the size of their tiles once all apps have painted the last one, or as
    /// soon as no tile stands in for them any more.
    fn place_waiting_windows(&mut self, everyone: bool) {
        if self.controller.waiting_windows().is_empty() {
            return;
        }
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let busy = if everyone {
            Vec::new()
        } else {
            self.renderer.busy_windows(now_ns)
        };
        let ready = |window| !busy.contains(&window);
        let placed = self.controller.place_waiting(ready, now_ns / 1_000_000);
        if !placed.is_empty() {
            let generation = self.controller.timeline().generation();
            self.renderer
                .after_late_placement(generation, &self.windows.hwnd_by_win, &placed);
        }
    }

    pub(super) fn render(&mut self, tick_rx: &Receiver<()>) {
        let got_ready = self.renderer.drain_capture_events();
        self.place_waiting_windows(false);
        if got_ready
            && self.renderer.try_launch_pending(
                self.controller.timeline_mut(),
                self.origin.elapsed().as_nanos() as u64,
            )
        {
            self.controller.sync_preview_watchdogs();
        }
        if got_ready
            && !self.controller.has_active_previews()
            && self.renderer.has_post_slide_hold()
        {
            self.renderer
                .tick_post_slide_hold(self.origin.elapsed().as_nanos() as u64);
            if !self.renderer.is_visible() {
                self.finish_capture();
            } else if !self.renderer.is_actively_visible() {
                self.sync_border_overlays();
            }
        }
        if tick_rx.try_recv().is_ok() {
            // Free the one-slot queue at dequeue. If a presentation spans
            // the next refresh, that tick can wake us as soon as we finish.
            self.pacer.complete_pending_frame();
            let frame_ns = self.origin.elapsed().as_nanos() as u64;
            self.controller.for_each_preview(|area, timeline| {
                self.renderer.present_frame(timeline, frame_ns, area);
            });
            self.user_takes_over();
            if !self.controller.has_active_previews() && self.renderer.has_post_slide_hold() {
                let leaves = self.user_takes_over() && self.renderer.fade_out(frame_ns);
                if !leaves {
                    self.renderer.tick_post_slide_hold(frame_ns);
                }
            }
            if !self.renderer.is_visible() {
                self.finish_capture();
            } else if !self.renderer.is_actively_visible() {
                self.sync_border_overlays();
            }
        }
    }

    pub(super) fn settle(
        &mut self,
        foreground: Option<isize>,
        mouse_moved: bool,
        now_ns: u64,
        keyboard: impl FnOnce() -> Result<(), &'static str>,
    ) {
        let now_ms = now_ns / 1_000_000;
        self.renderer
            .empty_hidden_stages(self.origin.elapsed().as_nanos() as u64);
        // Nobody sees them fade below the overlay, which has its own borders.
        let covered = self.renderer.is_visible();
        self.controller.backend_mut().fade_borders(covered);
        self.keep_floats_on_top(now_ms);
        // Reassert Electron borders, also below the overlay: its end must not show a
        // border that changes a moment later. The first decoration still happens
        // immediately when focus changes.
        if !self.controller.model().is_paused() {
            self.focus.decorations.drain_due(
                self.origin.elapsed().as_millis() as u64,
                &mut self.focus.due,
            );
            let highlighted = self.focus.hover.highlighted(
                self.controller.model().focused_window(),
                self.config.appearance.hover_highlight_active(),
            );
            for &id in &self.focus.due {
                if let Some(meta) = self.windows.get(id) {
                    decorate(&mut self.controller, meta, highlighted, &self.config);
                }
            }
        }
        let settle_interval_ms = if self.controller.has_pending_settle()
            || self.controller.has_hidden_work()
            || self.renderer.has_post_slide_hold()
        {
            12
        } else {
            25
        };
        if self.last_settle_poll.elapsed() >= Duration::from_millis(settle_interval_ms) {
            self.last_settle_poll = Instant::now();
            let settled = self.controller.poll_settle_checks(now_ms);
            let hidden = self.controller.poll_hidden_tiles(now_ms);
            self.renderer.mark_hidden_resize(&hidden.resized);
            self.renderer.mark_pending_hidden_paint(&hidden.unpainted);
            self.show_cut_offs();
            self.desktop.settle_reload(
                now_ms,
                |fp| {
                    let backend = self.controller.backend();
                    if !backend.is_window_valid(fp) {
                        return None;
                    }
                    backend.extended_frame_bounds(fp.hwnd)
                },
                keyboard,
            );
            for action in &settled {
                if let crate::controller::SettleAction::RefusedSize { window, observed } = *action {
                    self.execute_and_animate(
                        ManagerCommand::FloatRefusing {
                            window,
                            actual: observed,
                        },
                        now_ns,
                    );
                }
            }
            if settled.iter().any(|a| {
                matches!(
                    a,
                    crate::controller::SettleAction::FloatAdjusted { .. }
                        | crate::controller::SettleAction::LayoutAdjusted { .. }
                )
            }) {
                self.tell_bars("workspace_updated");
            }
            if !self.controller.has_active_previews() && self.renderer.has_post_slide_hold() {
                let now_ns = self.origin.elapsed().as_nanos() as u64;
                let leaves = self.user_takes_over() && self.renderer.fade_out(now_ns);
                if !leaves {
                    self.renderer.tick_post_slide_hold(now_ns);
                }
                if !self.renderer.is_visible() {
                    self.finish_capture();
                }
            }
            if self.renderer.is_visible() {
                if self.renderer.is_actively_visible() {
                    self.controller.backend_mut().hide_border_overlays();
                } else {
                    self.sync_border_overlays();
                }
                self.activity.last_wm_tick = unsafe { GetTickCount64() };
                self.activity.last_input = last_input_tick_ms();
                self.controller
                    .poll_watchdogs(now_ms, |area| self.renderer.hide_preview(area));
                if !self.renderer.is_visible() {
                    self.pacer.set_active(false);
                    self.renderer.clear_capture();
                    self.sync_border_overlays();
                }
            } else if !self.controller.has_active_previews() {
                self.sync_border_overlays();
                self.tidy_workspaces();
                self.poll_idle(foreground, mouse_moved, now_ns);
            }
        }
    }

    /// Whether the user has clicked or typed in an app since the last command. The
    /// overlay must not lie above a window that somebody works in. Runs all the time
    /// while it is there, because a click can be over before the motion is.
    fn user_takes_over(&mut self) -> bool {
        let down = mouse_pressed();
        let pressed = WAS_PRESSED.swap(false, Ordering::Relaxed);
        let was_down = std::mem::replace(&mut self.activity.mouse_was_down, down);
        self.activity.took_over |= pressed
            || (down && !was_down)
            || crate::win32::hooks::passed_app_key_seq() != self.activity.keys_before_command;
        self.activity.took_over
    }

    /// A command key went down, so the next key may start a motion. It starts sooner from
    /// pictures and tiles that are ready by then.
    fn look_ahead(&mut self, foreground: Option<isize>, mouse_moved: bool, now_ns: u64) {
        let seq = crate::win32::hooks::command_key_seq();
        let pressed = std::mem::replace(&mut self.activity.command_key_seq, seq) != seq;
        // Somebody who thinks about the second key still gets a fresh picture.
        let again = self.activity.looks_left > 0
            && self.activity.looked_at.elapsed() >= LOOK_AGAIN
            && crate::win32::hooks::is_command_key_down();
        if pressed {
            self.activity.looks_left = MOST_LOOKS;
        }
        if !(pressed || again)
            || self.overview.is_shown()
            || self.controller.model().is_paused()
            || self.controller.has_active_previews()
            || !self.renderer.can_warm_cache()
        {
            return;
        }
        self.activity.looks_left -= 1;
        self.activity.looked_at = Instant::now();
        // Whatever was typed until now belongs into the pictures.
        self.note_user_input(foreground, mouse_moved, now_ns);
        warm_visible_cache(
            self.controller.model(),
            &self.windows.hwnd_by_win,
            &mut self.renderer,
            now_ns,
            Occasion::CommandAhead,
        );
        self.get_ready(now_ns);
    }

    fn poll_idle(&mut self, foreground: Option<isize>, mouse_moved: bool, now_ns: u64) {
        self.note_user_input(foreground, mouse_moved, now_ns);
        if let ActiveRenderer::Hybrid { compositor, .. } = &mut self.renderer {
            compositor.expire_departures();
            if compositor.cache_warm_due(now_ns) {
                warm_visible_cache(
                    self.controller.model(),
                    &self.windows.hwnd_by_win,
                    &mut self.renderer,
                    now_ns,
                    Occasion::Idle,
                );
            }
        }
        ensure_bars(
            &mut self.bars.child,
            self.controller.model(),
            &self.config,
            self.bars.server.as_ref(),
        );
    }

    pub(super) fn note_user_input(
        &mut self,
        foreground: Option<isize>,
        mouse_moved: bool,
        now_ns: u64,
    ) {
        // Detect in-app tab/document/scroll changes while idle so cached destination
        // textures from earlier tabs/scroll positions never flash on the next resize.
        let now_tick = unsafe { GetTickCount64() };
        let inp_tick = last_input_tick_ms();
        let passed_key_seq = crate::win32::hooks::passed_app_key_seq();
        let cur_pos = cursor_position();
        let outside_wm_suppression = now_tick.saturating_sub(self.activity.last_wm_tick) >= 350;
        let user_acted_in_app = poll_idle_user_input(
            &mut self.activity.last_input,
            &mut self.activity.last_key_seq,
            inp_tick,
            crate::win32::hooks::command_key_time_ms(),
            passed_key_seq,
            outside_wm_suppression,
            cur_pos == self.activity.cursor || mouse_pressed(),
        );
        if let Some(fg_hwnd) = foreground
            && let Some(wid) = self
                .windows
                .by_hwnd
                .get(&fg_hwnd)
                .map(|meta| meta.window_id)
        {
            let title_refreshed =
                (!mouse_moved || user_acted_in_app || foreground != self.activity.title_foreground)
                    && self.refresh_window_title(fg_hwnd);
            if title_refreshed
                && self.windows.by_hwnd.get(&fg_hwnd).is_some_and(|meta| {
                    matches!(
                        self.rules.evaluate(&meta.identity()),
                        WindowRuleAction::Ignore
                    )
                })
            {
                self.unmanage_window(fg_hwnd, true, now_ns);
            } else if !title_refreshed && user_acted_in_app {
                self.renderer.invalidate_user_content(wid);
            }
        }
        self.activity.title_foreground = foreground;
        self.activity.cursor = cur_pos;
    }
}

/// Stands in for windows while they move.
struct Overlay<'a> {
    renderer: &'a mut ActiveRenderer,
    pacer: &'a CompositorPacer,
    hwnd_by_win: &'a HashMap<WindowId, isize>,
    now_ns: u64,
    /// Where a workspace slides.
    slides_in: Option<Rect>,
    resizes: bool,
}

impl Overlay<'_> {
    fn prepare(
        self,
        timeline: &mut MotionTimeline,
        targets: &[TrackTarget],
        kind: TransitionKind,
        focused: Option<WindowId>,
    ) {
        // Wait for the compositor concurrently with visual setup.
        if !matches!(self.renderer.mode(), crate::config::RendererMode::Native) {
            self.pacer.set_active(true);
        }
        let is_ready = self.renderer.prepare_transition(
            timeline,
            self.now_ns,
            self.slides_in,
            targets,
            self.hwnd_by_win,
            focused,
            kind,
            self.resizes,
        );
        if !is_ready {
            timeline.cancel();
        }
    }
}

impl LiveSession {
    /// Lets the windows glide to the places that they have in another model of the desktop.
    /// Takes pictures of all windows that are about to move, if no key has announced that.
    /// Without them, Windows has to freeze one window after the other first, and the motion
    /// begins late and with a leap. Returns the time.
    fn look_first(&mut self, model: &WorkspaceModel) -> u64 {
        let now_ns = || self.origin.elapsed().as_nanos() as u64;
        if self.renderer.can_warm_cache() {
            let visible = visible_windows(model, &self.windows.hwnd_by_win);
            let ahead = Occasion::CommandAhead;
            self.renderer
                .warm_visible_windows(&visible, now_ns(), ahead);
            let begun = Instant::now();
            while self.renderer.lacks_pictures(&visible) && begun.elapsed() < FIRST_LOOK {
                thread::sleep(Duration::from_millis(1));
                self.renderer.drain_capture_events();
            }
        }
        now_ns()
    }

    pub(super) fn install(
        &mut self,
        model: WorkspaceModel,
        now_ns: u64,
        focus: bool,
    ) -> Result<(), ControllerError> {
        let now_ns = self.look_first(&model).max(now_ns);
        let overlay = Overlay {
            renderer: &mut self.renderer,
            pacer: &self.pacer,
            hwnd_by_win: &self.windows.hwnd_by_win,
            now_ns,
            slides_in: None,
            resizes: false,
        };
        let placement = self.desktop.install(
            &mut self.controller,
            model,
            self.config.motion,
            now_ns,
            focus,
            |timeline, targets, kind, focused| overlay.prepare(timeline, targets, kind, focused),
        );
        match placement {
            Ok(transition) => {
                self.finish_placement(false, &transition, None);
                Ok(())
            }
            Err(err) => {
                self.stop_motion();
                sync_visible_windows(self.controller.model(), &mut self.renderer);
                Err(err)
            }
        }
    }

    /// Shows the windows themselves at once.
    pub(super) fn stop_motion(&mut self) {
        self.renderer.cancel_and_hide();
        self.controller.cancel_previews();
        self.pacer.set_active(false);
        self.renderer.clear_capture();
    }

    pub(super) fn execute_and_animate(&mut self, command: ManagerCommand, now_ns: u64) -> bool {
        self.execute_and_animate_checked(command, now_ns).is_ok()
    }

    pub(super) fn execute_and_animate_checked(
        &mut self,
        command: ManagerCommand,
        now_ns: u64,
    ) -> Result<(), String> {
        let command = command.resolved(self.controller.model());
        let background_route = match command {
            ManagerCommand::RouteWindow { handle, .. }
            | ManagerCommand::RouteWindowTags { handle, .. } => {
                let is_silent = self
                    .windows
                    .by_hwnd
                    .get(&handle.hwnd)
                    .is_some_and(|m| m.rule_effects.silent);
                is_silent || self.controller.backend().foreground_hwnd() != Some(handle.hwnd)
            }
            _ => false,
        };
        if matches!(command, ManagerCommand::TogglePause) {
            self.end_overview();
            self.cancel_jump();
            self.cancel_switcher();
        }
        if matches!(command, ManagerCommand::ToggleMinimized) {
            self.clear_hover_highlight(now_ns / 1_000_000);
            // Keep minimized apps in the taskbar. Workspace hiding would make them unreachable.
            use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindowAsync};
            if !self.controller.model().is_paused()
                && let Some(id) = self.controller.model().focused_window()
                && let Some(window) = self.controller.model().window(id)
                && let Some(fp) = window.handle
                && self.controller.backend().is_window_valid(fp)
            {
                self.renderer.evict_hidden_windows(&[id]);
                let _ = unsafe { ShowWindowAsync(HWND(fp.hwnd as *mut _), SW_MINIMIZE) };
            }
            return Ok(());
        }
        if matches!(command, ManagerCommand::CloseWindow { window: None }) {
            self.clear_hover_highlight(now_ns / 1_000_000);
            // A close request can be declined, e.g. by an unsaved document.
            if !self.controller.model().is_paused() {
                let target_hwnd = if self.overview.is_open() {
                    self.controller
                        .model()
                        .focused_window()
                        .and_then(|id| self.windows.hwnd_by_win.get(&id).copied())
                } else {
                    self.controller.backend().foreground_hwnd()
                };
                if let Some(hwnd) = target_hwnd
                    && let Some(meta) = self.windows.by_hwnd.get(&hwnd)
                    && self.controller.backend().is_window_valid(meta.fingerprint)
                {
                    if self.overview.is_open() {
                        self.overview.note_closing();
                    }
                    let _ = unsafe {
                        PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0))
                    };
                }
            }
            return Ok(());
        }
        if matches!(command, ManagerCommand::CloseAll) {
            self.clear_hover_highlight(now_ns / 1_000_000);
            if !self.controller.model().is_paused() {
                let targets = self.controller.model().active_workspace_closable_windows();
                for id in targets {
                    if let Some(meta) = self.windows.get(id)
                        && self.controller.backend().is_window_valid(meta.fingerprint)
                    {
                        if self.overview.is_open() {
                            self.overview.note_closing();
                        }
                        let _ = unsafe {
                            PostMessageW(
                                Some(HWND(meta.fingerprint.hwnd as *mut _)),
                                WM_CLOSE,
                                WPARAM(0),
                                LPARAM(0),
                            )
                        };
                    }
                }
            }
            return Ok(());
        }
        let ends_pause =
            matches!(command, ManagerCommand::TogglePause) && self.controller.model().is_paused();
        let now_ns = if ends_pause {
            let model = self.controller.model().clone();
            self.look_first(&model).max(now_ns)
        } else {
            now_ns
        };
        self.activity.took_over = false;
        self.activity.mouse_was_down = mouse_pressed();
        WAS_PRESSED.store(false, Ordering::Relaxed);
        self.activity.keys_before_command = crate::win32::hooks::passed_app_key_seq();
        let prev_hovered = self.focus.hover.clear();
        let intent = MotionIntent::new(command, self.controller.model());
        let workspace_area = intent.workspace_area(self.controller.model());
        if self.config.motion.uses_compositor_slides() {
            self.controller.for_each_preview(|preview_area, timeline| {
                if preview_area == workspace_area
                    || workspace_area.is_none()
                    || preview_area.is_none()
                {
                    self.renderer.sync_composed(preview_area, timeline, now_ns);
                }
            });
        }
        let resizes = matches!(
            command,
            ManagerCommand::Resize { .. }
                | ManagerCommand::ResizeStep { .. }
                | ManagerCommand::ResizePx { .. }
                | ManagerCommand::CycleSize { .. }
                | ManagerCommand::DragEdges { .. }
        );
        if resizes {
            // A key that stays down brings sizes faster than apps can paint them.
            let now_ns = self.origin.elapsed().as_nanos() as u64;
            let busy = self.renderer.busy_windows(now_ns);
            self.controller.let_paint(busy);
        } else {
            self.controller.forget_waiting(command);
            self.place_waiting_windows(true);
        }
        let previous_layout = active_layout(self.controller.model());
        let dragged = self.controller.model().dragging_window();
        let before_workspaces =
            events::workspaces_affected_before(command, self.controller.model());
        let overlay = Overlay {
            renderer: &mut self.renderer,
            pacer: &self.pacer,
            hwnd_by_win: &self.windows.hwnd_by_win,
            now_ns,
            slides_in: workspace_area,
            resizes,
        };
        let result = self.controller.execute_with_intent(
            intent,
            now_ns,
            |timeline, targets, kind, focused| overlay.prepare(timeline, targets, kind, focused),
        );
        let transition = match result {
            Ok(transition) => transition,
            Err(err) => {
                eprintln!("MotionWM command failed: {err}");
                self.stop_motion();
                if let Some(prev_hov) = prev_hovered {
                    let focused = self.controller.model().focused_window();
                    let highlighted = self
                        .focus
                        .hover
                        .highlighted(focused, self.config.appearance.hover_highlight_active());
                    let err_ms = now_ns / 1_000_000;
                    for id in [Some(prev_hov), focused].into_iter().flatten() {
                        if let Some(meta) = self.windows.get(id) {
                            decorate(&mut self.controller, meta, highlighted, &self.config);
                            self.focus.decorations.schedule(id, err_ms);
                        }
                    }
                }
                return Err(err.to_string());
            }
        };

        let was_paused = matches!(command, ManagerCommand::TogglePause);
        self.finish_placement(was_paused, &transition, workspace_area);
        self.decorate_transition(command, &transition, prev_hovered, now_ns / 1_000_000);
        let affected_workspaces =
            events::affected_workspaces_for(command, &before_workspaces, self.controller.model());
        self.publish_transition(
            command,
            &transition,
            dragged,
            workspace_area.is_some(),
            previous_layout,
            &affected_workspaces,
        );

        if FocusPolicy::after(command, &transition).suppress_foreground(background_route) {
            let target_win = transition.focused_window_after;
            let target_hwnd = target_win.and_then(|id| self.windows.hwnd_by_win.get(&id).copied());
            self.focus.pending = Some(PendingFocus::new(
                target_hwnd,
                target_win,
                now_ns / 1_000_000,
            ));
        }
        if self.overview.is_open()
            && matches!(command, ManagerCommand::CloseWindow { .. })
            && transition.focused_window_before.is_some()
            && transition.focused_window_after.is_none()
            && !self.is_unmanaged_foreground(self.controller.backend().foreground_hwnd())
        {
            self.controller.backend_mut().focus_desktop();
        }
        let current_fg = self.controller.backend().foreground_hwnd();
        self.set_last_foreground(current_fg);
        self.check_floats(now_ns / 1_000_000);
        if matches!(command, ManagerCommand::TogglePause) && !self.controller.model().is_paused() {
            self.manage_new_windows(now_ns);
        }
        self.follow_overview();
        Ok(())
    }

    fn finish_placement(
        &mut self,
        was_paused: bool,
        transition: &crate::model::ModelTransition,
        workspace_area: Option<Rect>,
    ) {
        sync_visible_windows(self.controller.model(), &mut self.renderer);
        let hidden_resized = self.controller.take_hidden_resized_windows();
        if !hidden_resized.is_empty() {
            self.renderer.mark_pending_hidden_paint(&hidden_resized);
        }
        let hidden_windows: Vec<WindowId> = transition
            .visibility_changes
            .iter()
            .filter(|c| c.after == crate::layout::Visibility::Hidden)
            .map(|c| c.window)
            .collect();
        // remove_source already evicts closed/minimized windows. Keep the
        // survivors' WGC sessions available for the resize immediately below.
        if was_paused {
            self.renderer.clear_capture();
        } else if !hidden_windows.is_empty() {
            self.renderer.evict_hidden_windows(&hidden_windows);
        }
        if self.controller.timeline().generation() == transition.generation {
            let waiting = self.controller.waiting_windows().to_vec();
            self.renderer.after_placement(
                transition.generation,
                self.controller.timeline_mut(),
                workspace_area,
                &self.windows.hwnd_by_win,
                &hidden_windows,
                &waiting,
            );
        } else if workspace_area.is_some() && !self.renderer.has_active_validation_plans() {
            self.renderer.finish_capture();
        }

        // Shell-less windows use SWP_HIDEWINDOW. Their DWM sources can turn
        // into icon placeholders, so expose the native result immediately.
        // Skip windows already removed from the model (e.g. a closing window whose
        // HWND entry is retained momentarily so `attach_leaver` can clone its still).
        if self.renderer.is_visible()
            && has_invisible_hidden_managed_window(
                self.controller.model(),
                &self.windows.hwnd_by_win,
                &transition.visibility_changes,
                |hwnd| unsafe {
                    windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(hwnd as *mut _))
                        .as_bool()
                },
            )
        {
            self.renderer.hide_preview(workspace_area);
            self.controller.cancel_preview(workspace_area);
        }
        let layout_or_visibility_changed =
            transition.before != transition.after || !transition.visibility_changes.is_empty();
        if self.renderer.is_visible()
            && !self.controller.has_active_previews()
            && (layout_or_visibility_changed || !self.renderer.has_post_slide_hold())
        {
            self.renderer.cancel_and_hide();
            self.renderer.clear_capture();
        }
        if !self.renderer.is_visible() {
            self.pacer.set_active(false);
            self.renderer.finish_capture();
        }
        self.show_cut_offs();
        self.sync_border_overlays();
    }
}

pub(super) fn has_invisible_hidden_managed_window(
    model: &WorkspaceModel,
    hwnd_by_win: &HashMap<WindowId, isize>,
    changes: &[crate::layout::VisibilityChange],
    is_visible: impl Fn(isize) -> bool,
) -> bool {
    changes.iter().any(|change| {
        change.after == crate::layout::Visibility::Hidden
            && model.window(change.window).is_some()
            && hwnd_by_win
                .get(&change.window)
                .is_some_and(|&hwnd| !is_visible(hwnd))
    })
}

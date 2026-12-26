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
        config,
        rules,
        bindings,
    } = load_or_default_config(config_path.as_deref())?;

    let display_report =
        inspect_displays(config.gap_config()).map_err(|e| format!("display inspection: {e}"))?;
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
        .unwrap_or_else(|| RecoveryJournal::default_journal_path().with_file_name("session.json"));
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
    let _win_events = WinEventWatcher::install(sys_tx.clone())?;
    let mut router = crate::input::HotkeyRouter::new(config.input.resize_step_percent);
    router.install_bindings(&config, bindings);
    let kb_hook = KeyboardHookGuard::start(router, input_tx)?;

    // Prepare per-monitor click-through renderer and compositor clock pacer.
    let origin = Instant::now();
    let ui_thread = unsafe { GetCurrentThreadId() };
    let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = unsafe { PostThreadMessageW(ui_thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    });
    let last_displays = display_report.displays;
    let mut renderer = ActiveRenderer::new(&last_displays, origin, &config, Arc::clone(&wake_fn));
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
    apply_all_decorations(
        &mut controller,
        &windows.by_hwnd,
        initial_highlighted,
        &config,
    );

    let bars = Bars::start(
        &mut controller,
        &config,
        &windows,
        initial_highlighted,
        compat_tx,
        &wake_fn,
    );
    let _ipc_thread = spawn_ipc_server(ipc_tx, Arc::clone(&shutdown_flag), Arc::clone(&wake_fn));

    println!(
        "MotionWM live session active on {} displays ({} managed windows, renderer={}). Press Alt+Shift+Q or run `motionwm stop` to exit.",
        controller.model().monitor_count(),
        windows.by_hwnd.len(),
        renderer.mode().as_str()
    );

    let mut session = LiveSession {
        bars,
        focus: FocusTracker {
            last_foreground: controller.backend().foreground_hwnd(),
            ..Default::default()
        },
        last_settle_poll: Instant::now(),
        activity: Activity {
            workspace_keys_applied: 0,
            last_wm_tick: unsafe { GetTickCount64() },
            last_input: last_input_tick_ms(),
            last_key_seq: crate::win32::hooks::passed_app_key_seq(),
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
        openings: Default::default(),
        desktop: DesktopState {
            displays: last_displays,
            disconnected,
            shell: Win32Backend::shell_window(),
            ..Default::default()
        },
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
    };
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
    fn run(&mut self, inbox: &Inbox, kb_hook: &KeyboardHookGuard) -> Result<(), String> {
        let startup_ms = self.origin.elapsed().as_millis() as u64;
        for &id in self.windows.hwnd_by_win.keys() {
            self.focus.decorations.schedule(id, startup_ms);
        }
        warm_visible_cache(
            self.controller.model(),
            &self.windows.hwnd_by_win,
            &mut self.renderer,
            self.origin.elapsed().as_nanos() as u64,
            Occasion::Idle,
        );

        while !self.shutdown_flag.load(Ordering::Acquire) {
            kb_hook.check_running()?;
            pump_win32_messages();
            let now_ns = self.origin.elapsed().as_nanos() as u64;

            let foreground = self.sync_foreground(now_ns);
            let keyboard_reload = self.keyboard(&inbox.input, foreground, now_ns);
            let bar_reload = self.bar_commands(&inbox.bar, now_ns);
            self.system_events(&inbox.system, now_ns);
            self.refresh_displays(now_ns);
            let reset_previews =
                self.process_ipc(&inbox.ipc, keyboard_reload || bar_reload, kb_hook, now_ns);
            let mouse_moved = self.pointer(foreground, now_ns);
            self.controller
                .show_late_windows(self.origin.elapsed().as_nanos() as u64);
            self.render(&inbox.ticks);
            self.settle(foreground, mouse_moved, now_ns, kb_hook);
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
        let wait_ms = self
            .desktop
            .refresh_at
            .filter(|&due| due > now_wait_ms)
            .map_or(wait_ms, |due| {
                u64::from(wait_ms).min(due - now_wait_ms) as u32
            });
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
        self.pacer.set_active(false);
        self.openings.release(self.controller.backend_mut());
        self.renderer.clear_capture();
        self.renderer.cancel_and_hide();
        drop(self.bars.server.take());
        if let Some(mut child) = self.bars.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let saved = Session::capture(
            self.controller.model(),
            &display_keys(&self.desktop.displays),
            window_identities(&self.windows.by_hwnd),
        )
        .with_detached(&self.desktop.disconnected);
        let unrestored_styles = self.controller.backend_mut().restore_styles();
        let report = self.controller.emergency_stop_and_restore();
        if let Err(err) = saved.save(session_path) {
            eprintln!("Could not save session: {err}");
        }
        println!(
            "MotionWM session ended (restored={}, skipped_stale={}, failed={}, unrestored_styles={}).",
            report.restored, report.skipped_stale, report.failed, unrestored_styles
        );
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

/// Whether a button is down. Also remembers a press since the last call, because a tap on
/// a touchpad can be over within a frame.
pub(super) fn mouse_pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    // GetAsyncKeyState reports physical buttons even when Windows swaps them.
    let states = [VK_LBUTTON, VK_RBUTTON].map(|b| unsafe { GetAsyncKeyState(b.0.into()) });
    if states.iter().any(|&s| s & 1 != 0) {
        WAS_PRESSED.store(true, Ordering::Relaxed);
    }
    states.iter().any(|&s| s < 0)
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

fn discover_windows(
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
            is_managed_window_fullscreen(controller, win.fingerprint.hwnd, mon_idx);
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
            windows.register(win.fingerprint.hwnd, win_id, win, decision.float_options());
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
}

pub(super) fn warm_visible_cache(
    model: &WorkspaceModel,
    hwnd_by_win: &HashMap<WindowId, isize>,
    renderer: &mut ActiveRenderer,
    now_ns: u64,
    occasion: Occasion,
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
    renderer.warm_visible_windows(&visible, now_ns, occasion);
}

impl LiveSession {
    fn finish_capture(&mut self) {
        self.pacer.set_active(false);
        self.renderer.finish_capture();
        self.activity.last_wm_tick = unsafe { GetTickCount64() };
        self.activity.last_input = last_input_tick_ms();
        warm_visible_cache(
            self.controller.model(),
            &self.windows.hwnd_by_win,
            &mut self.renderer,
            self.origin.elapsed().as_nanos() as u64,
            Occasion::Idle,
        );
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

    fn render(&mut self, tick_rx: &Receiver<()>) {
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
            }
        }
    }

    fn settle(
        &mut self,
        foreground: Option<isize>,
        mouse_moved: bool,
        now_ns: u64,
        kb_hook: &KeyboardHookGuard,
    ) {
        let now_ms = now_ns / 1_000_000;
        self.renderer
            .empty_hidden_stages(self.origin.elapsed().as_nanos() as u64);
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
                self.config.appearance.hover_highlight,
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
            self.desktop.settle_reload(
                now_ms,
                |fp| {
                    let backend = self.controller.backend();
                    if !backend.is_window_valid(fp) {
                        return None;
                    }
                    backend.extended_frame_bounds(fp.hwnd)
                },
                || kb_hook.check_running(),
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
            }) && let Some(ws) = self.bars.server.as_ref()
            {
                ws.update_snapshot(build_bar_snapshot(self.controller.model(), &self.windows));
                ws.publish_event("workspace_updated", json!({}));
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
                self.activity.last_wm_tick = unsafe { GetTickCount64() };
                self.activity.last_input = last_input_tick_ms();
                self.controller
                    .poll_watchdogs(now_ms, |area| self.renderer.hide_preview(area));
                if !self.renderer.is_visible() {
                    self.pacer.set_active(false);
                    self.renderer.clear_capture();
                }
            } else if !self.controller.has_active_previews() {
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
    /// pictures that are ready by then.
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

impl LiveSession {
    pub(super) fn execute_and_animate(&mut self, command: ManagerCommand, now_ns: u64) -> bool {
        let background_route = matches!(command, ManagerCommand::RouteWindow { handle, .. }
            if self.controller.backend().foreground_hwnd() != Some(handle.hwnd));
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
            return true;
        }
        if matches!(command, ManagerCommand::CloseWindow { window: None }) {
            self.clear_hover_highlight(now_ns / 1_000_000);
            // A close request can be declined, e.g. by an unsaved document.
            if !self.controller.model().is_paused()
                && let Some(hwnd) = self.controller.backend().foreground_hwnd()
                && let Some(meta) = self.windows.by_hwnd.get(&hwnd)
                && self.controller.backend().is_window_valid(meta.fingerprint)
            {
                let _ = unsafe {
                    PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0))
                };
            }
            return true;
        }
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
        if matches!(command, ManagerCommand::Resize { .. }) {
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
        let result = self.controller.execute_with_intent(
            intent,
            now_ns,
            |timeline, targets, kind, focused_window| {
                // Wait for the compositor concurrently with visual setup.
                if !matches!(self.renderer.mode(), crate::config::RendererMode::Native) {
                    self.pacer.set_active(true);
                }
                if !self.renderer.prepare_transition(
                    timeline,
                    now_ns,
                    workspace_area,
                    targets,
                    &self.windows.hwnd_by_win,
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
                self.renderer.cancel_and_hide();
                self.controller.cancel_previews();
                self.pacer.set_active(false);
                self.renderer.clear_capture();
                if let Some(prev_hov) = prev_hovered {
                    let focused = self.controller.model().focused_window();
                    let highlighted = self
                        .focus
                        .hover
                        .highlighted(focused, self.config.appearance.hover_highlight);
                    let err_ms = now_ns / 1_000_000;
                    for id in [Some(prev_hov), focused].into_iter().flatten() {
                        if let Some(meta) = self.windows.get(id) {
                            decorate(&mut self.controller, meta, highlighted, &self.config);
                            self.focus.decorations.schedule(id, err_ms);
                        }
                    }
                }
                return false;
            }
        };

        self.finish_placement(command, &transition, workspace_area);
        self.decorate_transition(command, &transition, prev_hovered, now_ns / 1_000_000);
        self.publish_transition(
            command,
            &transition,
            dragged,
            workspace_area.is_some(),
            previous_layout,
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
        self.focus.last_foreground = self.controller.backend().foreground_hwnd();
        if matches!(command, ManagerCommand::TogglePause) && !self.controller.model().is_paused() {
            self.manage_new_windows(now_ns);
        }
        true
    }

    fn finish_placement(
        &mut self,
        command: ManagerCommand,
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
        if matches!(command, ManagerCommand::TogglePause) {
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
        if self.renderer.is_visible()
            && transition.visibility_changes.iter().any(|change| {
                change.after == crate::layout::Visibility::Hidden
                    && self
                        .windows
                        .hwnd_by_win
                        .get(&change.window)
                        .is_some_and(|&hwnd| {
                            !unsafe {
                                windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(
                                    hwnd as *mut _,
                                ))
                            }
                            .as_bool()
                        })
            })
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
    }
}

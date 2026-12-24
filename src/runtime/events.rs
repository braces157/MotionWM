use super::*;

// Some apps briefly remove WS_VISIBLE while changing their frame. Recheck
// after their show/minimize events have had a chance to arrive.
pub(super) const HIDE_GRACE_MS: u64 = 50;

#[derive(Default)]
pub(super) struct PendingHides {
    deadlines: HashMap<isize, (WindowId, u64)>,
    batch: Vec<SystemEvent>,
    seen: std::collections::HashSet<(isize, bool)>,
}

impl PendingHides {
    pub(super) fn next_event(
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

    pub(super) fn wait_ms(&self, now_ms: u64, idle_wait: u32) -> u32 {
        self.deadlines
            .values()
            .map(|(_, deadline)| deadline.saturating_sub(now_ms))
            .min()
            .unwrap_or(u64::MAX)
            .min(u64::from(idle_wait)) as u32
    }
}

impl LiveSession {
    pub(super) fn system_events(&mut self, sys_rx: &Receiver<SystemEvent>, now_ns: u64) {
        let now_ms = now_ns / 1_000_000;
        while let Some(ev) = self
            .pending_hides
            .next_event(sys_rx, &self.windows.by_hwnd, now_ms)
        {
            if matches!(ev, SystemEvent::DisplayChanged | SystemEvent::PowerResume) {
                self.desktop.refresh_at = Some(now_ms.saturating_add(150));
                if matches!(ev, SystemEvent::DisplayChanged) {
                    continue;
                }
            }
            self.handle_system_event(ev, now_ns);
        }
    }

    pub(super) fn refresh_window_title(&mut self, hwnd: isize) -> bool {
        let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd) else {
            return false;
        };
        if !self.controller.backend().is_window_valid(meta.fingerprint) {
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
        self.renderer.invalidate_user_content(wid);
        if let Some(ws) = self.bars.server.as_ref() {
            ws.update_snapshot(build_bar_snapshot(self.controller.model(), &self.windows));
            let event = if self.controller.model().focused_window() == Some(wid) {
                "focus_changed"
            } else {
                "workspace_updated"
            };
            ws.publish_event(event, json!({}));
        }
        true
    }

    pub(super) fn unmanage_window(&mut self, hwnd: isize, restore_decorations: bool, now_ns: u64) {
        let Some(meta) = self.windows.remove(hwnd) else {
            return;
        };
        let id = meta.window_id;
        let fp = meta.fingerprint;

        self.focus.decorations.remove(id);
        if !restore_decorations {
            self.renderer
                .stage_exit_source(self.controller.model(), id, fp);
        }
        self.renderer
            .remove_source(id, |area| self.controller.cancel_preview(Some(area)));
        self.controller.backend_mut().restore_style(fp);
        if restore_decorations && self.controller.backend().is_window_valid(fp) {
            let _ = self.controller.backend_mut().reset_decorations(fp);
        }
        self.execute_and_animate(ManagerCommand::CloseWindow { window: Some(id) }, now_ns);
        if let Some(ws) = self.bars.server.as_ref() {
            ws.publish_event("window_unmanaged", json!({ "handle": hwnd }));
        }
    }

    fn handle_system_event(&mut self, ev: SystemEvent, now_ns: u64) {
        let now_ms = now_ns / 1_000_000;
        // WinEvents are hints. A destroyed HWND may already belong to a new
        // process, and an old hide can arrive after a workspace was restored.
        if let SystemEvent::WindowHidden { hwnd }
        | SystemEvent::WindowDestroyed { hwnd }
        | SystemEvent::WindowShown { hwnd }
        | SystemEvent::WindowUncloaked { hwnd }
        | SystemEvent::Unminimized { hwnd } = ev
            && let Some(meta) = self.windows.by_hwnd.get(&hwnd)
        {
            let fp = meta.fingerprint;
            if !self.controller.backend().is_window_valid(fp)
                || (matches!(ev, SystemEvent::WindowHidden { .. })
                    && self.controller.should_unmanage_hidden(fp))
            {
                self.unmanage_window(hwnd, false, now_ns);
            }
        }
        match ev {
            SystemEvent::WindowShown { hwnd }
            | SystemEvent::WindowUncloaked { hwnd }
            | SystemEvent::Unminimized { hwnd } => {
                self.window_shown(
                    hwnd,
                    matches!(ev, SystemEvent::WindowUncloaked { .. }),
                    now_ns,
                );
            }
            SystemEvent::WindowTitleChanged { hwnd } => {
                if self.refresh_window_title(hwnd)
                    && self.windows.by_hwnd.get(&hwnd).is_some_and(|meta| {
                        matches!(
                            self.rules.evaluate(&meta.identity()),
                            WindowRuleAction::Ignore
                        )
                    })
                {
                    self.unmanage_window(hwnd, true, now_ns);
                }
            }
            SystemEvent::Minimized { hwnd } => {
                if let Some(meta) = self.windows.by_hwnd.get(&hwnd)
                    && self.controller.backend().is_window_valid(meta.fingerprint)
                {
                    self.renderer.remove_source(meta.window_id, |area| {
                        self.controller.cancel_preview(Some(area))
                    });
                    self.execute_and_animate(
                        ManagerCommand::MinimizeWindow {
                            window: meta.window_id,
                        },
                        now_ns,
                    );
                }
            }
            // The hook wakes the message loop. Focus is sampled before dispatch.
            // Refresh stale (>30 s) resting snapshots opportunistically while idle.
            SystemEvent::ForegroundChanged { .. } => {
                if !self.renderer.is_visible() {
                    warm_visible_cache(
                        self.controller.model(),
                        &self.windows.hwnd_by_win,
                        &mut self.renderer,
                        now_ns,
                        Occasion::Idle,
                    );
                }
            }
            SystemEvent::MoveSizeStart { hwnd } => {
                self.clear_hover_highlight(now_ms);
                if let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd)
                    && !self.controller.model().is_paused()
                    && self.controller.backend().is_revealed(meta.fingerprint)
                    && self
                        .controller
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
                    self.renderer.remove_source(meta.window_id, |area| {
                        self.controller.cancel_preview(Some(area))
                    });
                    self.renderer.clear_capture();
                    if !self.renderer.is_visible() {
                        self.pacer.set_active(false);
                    }
                }
            }
            SystemEvent::MoveSizeEnd { hwnd } => {
                if let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd)
                    && self.controller.model().dragging_window() == Some(meta.window_id)
                {
                    let pointer = meta.drag_pointer.take();
                    if !self.controller.backend().is_revealed(meta.fingerprint) {
                        self.controller.model_mut().end_user_drag();
                        return;
                    }
                    if let Some(bounds) = self.controller.backend().extended_frame_bounds(hwnd) {
                        self.controller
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
                    self.execute_and_animate(command, now_ns);
                }
            }
            SystemEvent::LocationChanged { hwnd } => {
                if let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd)
                    && self.controller.model().dragging_window() != Some(meta.window_id)
                    && self.controller.backend().is_revealed(meta.fingerprint)
                {
                    let win_id = meta.window_id;
                    if !meta.had_caption && Win32Backend::window_has_caption(hwnd) {
                        meta.had_caption = true;
                    }
                    let had_caption = meta.had_caption;
                    let Some(managed) = self.controller.model().window(win_id).copied() else {
                        return;
                    };
                    if matches!(managed.mode, WindowMode::Fullscreen { .. }) {
                        return;
                    }
                    let was_fs = matches!(managed.mode, WindowMode::NativeFullscreen { .. });
                    let mon_idx = managed.monitor;
                    let mut is_fs = is_managed_window_fullscreen(&self.controller, hwnd, mon_idx);
                    if is_fs
                        && !was_fs
                        && matches!(managed.mode, WindowMode::Tiling)
                        && (!had_caption || Win32Backend::caption_hidden_by_manager(hwnd))
                        && tile_covers_monitor(self.controller.model(), win_id, mon_idx)
                    {
                        is_fs = false;
                    }
                    if is_fs != was_fs {
                        self.renderer.hide_preview(None);
                        if let Some(area) = self
                            .controller
                            .model()
                            .monitor_spec(mon_idx)
                            .map(|s| s.work_rect)
                        {
                            self.renderer.hide_preview(Some(area));
                            self.controller.cancel_preview(Some(area));
                        }
                        self.execute_and_animate(
                            ManagerCommand::SetNativeFullscreen {
                                window: win_id,
                                active: is_fs,
                            },
                            now_ns,
                        );
                    } else if !is_fs && !was_fs {
                        self.controller.handle_external_event(
                            ExternalWindowEvent::LateAppResize { window: win_id },
                            now_ms,
                        );
                    }
                }
            }
            SystemEvent::DisplayChanged => {}
            SystemEvent::PowerSuspend | SystemEvent::PowerResume => {
                self.renderer.cancel_and_hide();
                self.controller.cancel_previews();
                self.pacer.set_active(false);
                self.renderer.clear_capture();
            }
            SystemEvent::WindowHidden { .. } | SystemEvent::WindowDestroyed { .. } => {}
        }
    }
}

pub(super) fn monitor_for_rect(model: &WorkspaceModel, rect: Rect) -> Option<usize> {
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;
    monitor_for_point(model, cx, cy)
}

pub(super) fn monitor_for_point(model: &WorkspaceModel, x: i32, y: i32) -> Option<usize> {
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

impl LiveSession {
    /// Windows that opened during a pause.
    pub(super) fn manage_new_windows(&mut self, now_ns: u64) {
        let mut found = self.controller.backend().enumerate_manageable_windows();
        // The front window comes last and gets the focus.
        found.reverse();
        for window in found {
            let hwnd = window.fingerprint.hwnd;
            if !self.windows.by_hwnd.contains_key(&hwnd) {
                self.window_shown(hwnd, false, now_ns);
            }
        }
    }

    fn window_shown(&mut self, hwnd: isize, uncloaked: bool, now_ns: u64) {
        if let Some(meta) = self.windows.by_hwnd.get(&hwnd) {
            if self
                .controller
                .model()
                .window(meta.window_id)
                .is_some_and(|w| matches!(w.mode, WindowMode::Minimized { .. }))
                && self.controller.backend().is_revealed(meta.fingerprint)
            {
                self.execute_and_animate(
                    ManagerCommand::FocusWindow {
                        window: meta.window_id,
                    },
                    now_ns,
                );
            }
            if uncloaked && !self.renderer.is_visible() {
                warm_visible_cache(
                    self.controller.model(),
                    &self.windows.hwnd_by_win,
                    &mut self.renderer,
                    now_ns,
                    Occasion::Idle,
                );
            }
            return;
        }
        if let Some(win) = self.controller.backend().inspect_window(hwnd) {
            let decision = self.rules.decide(&win.identity);
            let action = decision.action;
            if matches!(action, WindowRuleAction::Ignore) {
                return;
            }
            let win_id = self.windows.allocate();
            let mon_idx = monitor_for_rect(self.controller.model(), win.rect);
            let floating = float_bounds(
                action,
                win.rect,
                mon_idx
                    .and_then(|i| self.controller.model().monitor_usable_rect(i))
                    .unwrap_or(win.rect),
                decision.float_options(),
            );
            if win.is_minimized || self.controller.model().is_paused() {
                return;
            }
            let resolved_mon = mon_idx.unwrap_or_else(|| self.controller.model().focused_monitor());
            let already_fullscreen =
                is_managed_window_fullscreen(&self.controller, hwnd, resolved_mon);
            let fingerprint = win.fingerprint;
            self.windows
                .register(hwnd, win_id, win, decision.float_options());
            if already_fullscreen {
                self.renderer.hide_preview(None);
                self.controller.cancel_preview(None);
                if let Some(area) = self
                    .controller
                    .model()
                    .monitor_spec(resolved_mon)
                    .map(|s| s.work_rect)
                {
                    self.renderer.hide_preview(Some(area));
                    self.controller.cancel_preview(Some(area));
                }
                if !self.renderer.is_visible() {
                    self.pacer.set_active(false);
                    self.renderer.clear_capture();
                }
                if self
                    .controller
                    .model_mut()
                    .open_window(win_id, Some(fingerprint), mon_idx, None, floating)
                    .is_ok()
                {
                    let _ = self
                        .controller
                        .model_mut()
                        .set_native_fullscreen(win_id, true);
                    let _ = self.controller.model_mut().bump_generation();
                    self.focus.hover.clear();
                    let highlighted = self.focus.hover.highlighted(
                        self.controller.model().focused_window(),
                        self.config.appearance.hover_highlight,
                    );
                    reapply_visible_bounds(
                        &mut self.controller,
                        &self.windows.by_hwnd,
                        highlighted,
                        &self.config,
                    );
                    sync_visible_windows(self.controller.model(), &mut self.renderer);
                    if let Some(ws) = self.bars.server.as_ref() {
                        ws.update_snapshot(build_bar_snapshot(
                            self.controller.model(),
                            &self.windows,
                        ));
                    }
                }
            } else {
                let command = if let Some((monitor, workspace)) =
                    action.destination(resolved_mon, self.controller.model().monitor_count())
                {
                    ManagerCommand::RouteWindow {
                        window: win_id,
                        handle: fingerprint,
                        monitor,
                        workspace,
                    }
                } else {
                    ManagerCommand::OpenWindow {
                        window: win_id,
                        handle: Some(fingerprint),
                        monitor: mon_idx,
                        workspace: None,
                        floating,
                    }
                };
                self.execute_and_animate(command, now_ns);
            }
            if self.controller.model().window(win_id).is_none() {
                self.windows.remove(hwnd);
            } else if let Some(ws) = self.bars.server.as_ref() {
                ws.publish_event("window_managed", json!({ "handle": hwnd }));
            }
        }
    }
}

// Consume only moves that are already queued. Never wait for a second
// input, cross a monitor edge, or reorder a binding that launches an app.
pub(super) fn batch_moves<I: Iterator>(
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
pub(super) fn command_start_ns(command: ManagerCommand, loop_ns: u64, origin: Instant) -> u64 {
    if matches!(
        command,
        ManagerCommand::SwitchWorkspace { .. }
            | ManagerCommand::Resize { .. }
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

impl LiveSession {
    pub(super) fn keyboard(
        &mut self,
        input_rx: &Receiver<crate::input::KeyboardInput>,
        foreground: Option<isize>,
        now_ns: u64,
    ) -> bool {
        let now_ms = now_ns / 1_000_000;
        let mut reload_requested = false;
        let mut inputs = input_rx.try_iter().peekable();
        while let Some(input) = inputs.next() {
            let single = input.single_command().is_some();
            for action in input.into_actions() {
                if !matches!(action, InputAction::PassThrough) {
                    self.activity.last_input = last_input_tick_ms();
                }
                if !matches!(action, InputAction::PassThrough | InputAction::Consume) {
                    self.activity.last_wm_tick = unsafe { GetTickCount64() };
                }
                match action {
                    InputAction::ToggleWincast => {
                        self.clear_hover_highlight(now_ms);
                        let Some(pid) = wincast_pid() else { continue };
                        let opening = foreground.and_then(Win32Backend::current_pid) != Some(pid);
                        if opening
                            && self.config.input.route_launcher_to_cursor_monitor
                            && let Some((cx, cy)) = cursor_position()
                            && let Some(mon_idx) =
                                monitor_for_point(self.controller.model(), cx, cy)
                            && mon_idx != self.controller.model().focused_monitor()
                        {
                            let ws = self
                                .controller
                                .model()
                                .active_workspace(mon_idx)
                                .unwrap_or(1);
                            self.execute_and_animate(
                                ManagerCommand::SwitchWorkspace {
                                    monitor: Some(mon_idx),
                                    workspace: ws,
                                },
                                now_ns,
                            );
                        }
                        if opening
                            && !self.renderer.is_visible()
                            && let Some(meta) = self
                                .controller
                                .backend()
                                .foreground_hwnd()
                                .and_then(|h| self.windows.by_hwnd.get(&h))
                        {
                            self.focus.launcher = LauncherFocus::begin(
                                &self.controller,
                                meta,
                                &self.config,
                                pid,
                                now_ms,
                            );
                        }
                        if broadcast_wincast_toggle_cached(
                            &self.config.input.bare_win_message,
                            &mut self.wincast_message,
                        )
                        .is_err()
                        {
                            self.focus.launcher = None;
                        }
                    }
                    InputAction::FinishMode(change) => KeyboardHookGuard::finish_mode(change),
                    InputAction::Command(cmd) => {
                        if !single
                            && self.controller.model().is_paused()
                            && cmd != ManagerCommand::TogglePause
                        {
                            break;
                        }
                        let cmd = if single {
                            batch_moves(self.controller.model(), cmd, &mut inputs, |i| {
                                i.single_command()
                            })
                        } else {
                            cmd
                        };
                        let old_focus = self.controller.model().focused_window();
                        if !self
                            .execute_and_animate(cmd, command_start_ns(cmd, now_ns, self.origin))
                        {
                            break;
                        }
                        if single
                            && let ManagerCommand::SwitchWorkspace { monitor, workspace } = cmd
                            && !self.controller.model().is_paused()
                            && self.controller.model().active_workspace(
                                monitor
                                    .unwrap_or_else(|| self.controller.model().focused_monitor()),
                            ) == Some(workspace)
                        {
                            self.activity.workspace_keys_applied += 1;
                        }
                        if self.config.layout.mouse_follows_focus
                            && !mouse_pressed()
                            && !self.controller.model().is_paused()
                            && let Some(id) = self.controller.model().focused_window()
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
                            self.controller
                                .model()
                                .collect_visible_placements(&mut tiles);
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
                        let highlighted = self.focus.hover.highlighted(
                            self.controller.model().focused_window(),
                            self.config.appearance.hover_highlight,
                        );
                        reapply_visible_bounds(
                            &mut self.controller,
                            &self.windows.by_hwnd,
                            highlighted,
                            &self.config,
                        );
                    }
                    InputAction::ReloadConfig => reload_requested = true,
                    InputAction::ExitManager => {
                        self.shutdown_flag.store(true, Ordering::Release);
                    }
                    InputAction::PassThrough | InputAction::Consume => {}
                }
            }
        }
        // Detect binding mode changes for YASB/Zebar binding mode widgets.
        let binding_mode = KeyboardHookGuard::mode_snapshot();
        let ((in_resize, _), _) = binding_mode;
        if binding_mode != self.bars.binding_mode {
            self.bars.binding_mode = binding_mode;
            if let Some(ws) = &self.bars.server {
                let snap = bar_snapshot_for_mode(
                    self.controller.model(),
                    in_resize,
                    self.bars.binding_mode.1.clone(),
                    &self.windows,
                );
                let modes = snap.binding_modes_json();
                ws.update_snapshot(snap);
                ws.publish_event("binding_modes_changed", modes);
            }
        }

        reload_requested
    }

    pub(super) fn bar_commands(
        &mut self,
        compat_rx: &Receiver<CompatCommand>,
        now_ns: u64,
    ) -> bool {
        let mut reload_requested = false;
        // Bar commands and keyboard shortcuts use the same transition path.
        let mut bar_commands = compat_rx.try_iter().peekable();
        while let Some(action) = bar_commands.next() {
            self.activity.last_wm_tick = unsafe { GetTickCount64() };
            let model = self.controller.model();
            let monitor = model.focused_monitor();
            let workspace = model.active_workspace(monitor).expect("focused monitor");
            let command = match action {
                CompatCommand::Direct(command) => command,
                CompatCommand::SendToWorkspace { ref name }
                | CompatCommand::FocusWorkspace { ref name }
                | CompatCommand::MoveToWorkspace { ref name } => {
                    let snap = build_bar_snapshot(model, &self.windows);
                    let Some((mon, workspace)) = self
                        .config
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
                CompatCommand::CycleLayout { reverse } => ManagerCommand::CycleLayout { reverse },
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
                    let highlighted = self.focus.hover.highlighted(
                        self.controller.model().focused_window(),
                        self.config.appearance.hover_highlight,
                    );
                    reapply_visible_bounds(
                        &mut self.controller,
                        &self.windows.by_hwnd,
                        highlighted,
                        &self.config,
                    );
                    continue;
                }
                CompatCommand::Exit => {
                    self.shutdown_flag.store(true, Ordering::Release);
                    break;
                }
            };
            let command = batch_moves(model, command, &mut bar_commands, |next| match next {
                CompatCommand::MoveDirection(direction) => Some(ManagerCommand::MoveDirection {
                    direction: *direction,
                }),
                CompatCommand::Direct(c) => Some(*c),
                _ => None,
            });
            self.execute_and_animate(command, command_start_ns(command, now_ns, self.origin));
        }

        reload_requested
    }

    pub(super) fn publish_transition(
        &mut self,
        command: ManagerCommand,
        transition: &crate::model::ModelTransition,
        dragged: Option<WindowId>,
        workspace_motion: bool,
        previous_layout: crate::model::LayoutMode,
    ) {
        ensure_bars(
            &mut self.bars.child,
            self.controller.model(),
            &self.config,
            self.bars.server.as_ref(),
        );
        if let Some(ws) = self.bars.server.as_ref() {
            let snap = build_bar_snapshot(self.controller.model(), &self.windows);
            let payload = match command {
                ManagerCommand::TogglePause => {
                    json!({ "isPaused": self.controller.model().is_paused() })
                }
                _ => json!({}),
            };
            ws.update_snapshot(snap);
            let (extras, event_name) = bar_events(
                command,
                transition,
                dragged,
                workspace_motion,
                previous_layout != active_layout(self.controller.model()),
            );
            for event in extras.into_iter().flatten() {
                ws.publish_event(event, json!({}));
            }
            ws.publish_event(event_name, payload);
        }
    }
}

pub(super) fn bar_events(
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

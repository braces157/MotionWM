use super::*;
use crate::model::ColumnChange;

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
                SystemEvent::WindowHidden { hwnd } if managed.contains_key(&hwnd) => hwnd,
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
        let mut sync_borders = false;
        while let Some(ev) = self
            .pending_hides
            .next_event(sys_rx, &self.windows.by_hwnd, now_ms)
        {
            if matches!(
                ev,
                SystemEvent::DisplayChanged
                    | SystemEvent::TaskbarCreated
                    | SystemEvent::PowerResume
            ) {
                if self.taskbar.is_hidden() {
                    self.taskbar.rehide_all();
                }
                self.desktop.noticed_ms = now_ms;
                self.desktop.refresh_at = Some(now_ms.saturating_add(150));
                if matches!(ev, SystemEvent::PowerResume | SystemEvent::TaskbarCreated) {
                    KeyboardHookGuard::reinstall_keyboard_hook();
                }
                if matches!(
                    ev,
                    SystemEvent::DisplayChanged | SystemEvent::TaskbarCreated
                ) {
                    continue;
                }
            }
            self.handle_system_event(ev, now_ns);
            // Refresh border Z-order promptly when an unmanaged window or popup moves, shows,
            // or hides without changing foreground so promoted borders never linger over it.
            if let SystemEvent::WindowShown { hwnd }
            | SystemEvent::WindowUncloaked { hwnd }
            | SystemEvent::WindowHidden { hwnd }
            | SystemEvent::WindowDestroyed { hwnd }
            | SystemEvent::LocationChanged { hwnd } = ev
                && !self.windows.by_hwnd.contains_key(&hwnd)
            {
                sync_borders = true;
            }
        }
        if sync_borders
            && ((self.config.appearance.has_any_border()
                && self.config.appearance.border_width > 0)
                || self.config.appearance.shadows_enabled
                || self.config.appearance.backdrop != crate::config::BackdropStyle::None
                || self.windows.by_hwnd.values().any(|m| {
                    m.rule_effects
                        .backdrop
                        .is_some_and(|b| b != crate::config::BackdropStyle::None)
                }))
            && !self.controller.model().is_paused()
            && !self.renderer.is_actively_visible()
        {
            self.sync_border_overlays();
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
        let next_effects = self.rules.effects(&meta.identity());
        let effects_changed = meta.rule_effects != next_effects;
        if effects_changed {
            meta.rule_effects = next_effects;
        }
        let meta_clone = effects_changed.then_some((meta.fingerprint, meta.rule_effects));
        if let Some((fp, effects)) = meta_clone {
            self.controller.set_window_motion_override(
                wid,
                effects.animation_style,
                effects.no_anim,
            );
            let highlighted = self.focus.hover.highlighted(
                self.controller.model().focused_window(),
                self.config.appearance.hover_highlight_active(),
            );
            if let Some(meta_ref) = self.windows.by_hwnd.get(&hwnd) {
                decorate(&mut self.controller, meta_ref, highlighted, &self.config);
            } else {
                let backdrop = effective_backdrop_for_window(
                    self.controller.model(),
                    wid,
                    effects.backdrop,
                    &self.config.appearance,
                );
                self.controller.backend_mut().apply_backdrop(fp, backdrop);
            }
            self.sync_border_overlays();
        }
        self.renderer.invalidate_user_content(wid);
        if self.controller.model().focused_window() == Some(wid) {
            self.tell_bars("focus_changed");
        } else if let Some(server) = &self.bars.server {
            let snap = build_bar_snapshot(self.controller.model(), &self.windows);
            let payload = snap.workspace_json_for_window(wid).map_or_else(
                || snap.event_payload("workspace_updated"),
                |ws| json!({ "updatedWorkspace": ws }),
            );
            server.update_snapshot(snap);
            server.publish_event("workspace_updated", payload);
        }
        true
    }

    /// Sends the bars what the desktop looks like now.
    pub(super) fn tell_bars(&self, event: &str) {
        if let Some(server) = &self.bars.server {
            let snap = build_bar_snapshot(self.controller.model(), &self.windows);
            let payload = snap.event_payload(event);
            server.update_snapshot(snap);
            server.publish_event(event, payload);
        }
    }

    pub(super) fn unmanage_window(&mut self, hwnd: isize, restore_decorations: bool, now_ns: u64) {
        let Some((id, fp, rule_effects)) = self
            .windows
            .by_hwnd
            .get(&hwnd)
            .map(|m| (m.window_id, m.fingerprint, m.rule_effects))
        else {
            return;
        };

        let close_style = if rule_effects.no_anim {
            crate::config::AnimationStyle::None
        } else {
            rule_effects
                .animation_style
                .unwrap_or(self.config.motion.close_style)
        };
        let use_close_anim = !restore_decorations
            && !self.overview.is_shown()
            && self.config.motion.is_on()
            && self.config.motion.close_ms > 0
            && close_style != crate::config::AnimationStyle::None;

        if self.overview.is_open() {
            self.overview.note_unmanaged(hwnd);
        }
        self.overview.forget_held(id);

        self.focus.decorations.remove(id);
        self.controller.backend_mut().remove_border_overlay(fp);
        self.controller.backend_mut().clear_backdrop(fp);
        self.controller.backend_mut().restore_style(fp);
        if restore_decorations && self.controller.backend().is_window_valid(fp) {
            let _ = self.controller.backend_mut().reset_decorations(fp);
        }

        if use_close_anim {
            // Keep `id` in `hwnd_by_win` and the GPU pool during `CloseWindow` transition
            // preparation so `attach_leaver` can clone any retained WGC still into a PopOut node.
            self.execute_and_animate(ManagerCommand::CloseWindow { window: Some(id) }, now_ns);
            let _ = self.windows.remove(hwnd);
            self.renderer.forget_closed_cache(id);
        } else {
            let _ = self.windows.remove(hwnd);
            self.renderer
                .remove_source(id, |area| self.controller.cancel_preview(Some(area)));
            self.execute_and_animate(ManagerCommand::CloseWindow { window: Some(id) }, now_ns);
        }
        self.controller.remove_window_motion_override(id);
        if let Some(ws) = self.bars.server.as_ref() {
            ws.publish_event(
                "window_unmanaged",
                json!({
                    "unmanagedId": format!("win-{}", id.0),
                    "unmanagedHandle": hwnd,
                    "handle": hwnd,
                }),
            );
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
            let wid = meta.window_id;
            if !self.controller.backend().is_window_valid(fp)
                || (matches!(ev, SystemEvent::WindowHidden { .. })
                    && !self.controller.model().is_swallowed(wid)
                    && self.controller.should_unmanage_hidden(fp))
            {
                self.unmanage_window(hwnd, false, now_ns);
            }
        }
        if let SystemEvent::WindowShown { hwnd }
        | SystemEvent::WindowUncloaked { hwnd }
        | SystemEvent::WindowHidden { hwnd }
        | SystemEvent::WindowDestroyed { hwnd }
        | SystemEvent::Minimized { hwnd }
        | SystemEvent::Unminimized { hwnd }
        | SystemEvent::LocationChanged { hwnd } = ev
            && !self.windows.by_hwnd.contains_key(&hwnd)
            && (self.desktop.tracked_bar_hwnds.contains(&hwnd)
                || (!self.desktop.connected_bar_hosts.is_empty()
                    && Win32Backend::current_pid(hwnd).is_some_and(|pid| {
                        self.desktop
                            .connected_bar_hosts
                            .iter()
                            .any(|host| host.pid == pid)
                    })))
        {
            if matches!(ev, SystemEvent::WindowDestroyed { .. }) {
                self.desktop.tracked_bar_hwnds.retain(|&h| h != hwnd);
            }
            let due = now_ms.saturating_add(150);
            self.desktop.noticed_ms = now_ms;
            self.desktop.refresh_at = Some(
                self.desktop
                    .refresh_at
                    .map_or(due, |existing| existing.min(due)),
            );
        }
        match ev {
            SystemEvent::WindowCreated { hwnd } => self.window_created(hwnd, now_ns),
            SystemEvent::WindowShown { hwnd }
            | SystemEvent::WindowUncloaked { hwnd }
            | SystemEvent::Unminimized { hwnd } => {
                if self.taskbar.is_hidden() && crate::win32::taskbar::is_taskbar_window(hwnd) {
                    self.taskbar.rehide_hwnd(hwnd);
                    return;
                }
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
            // Reconcile keyboard state if an elevated window briefly took focus, and
            // refresh stale (>30 s) resting snapshots opportunistically while idle.
            SystemEvent::ForegroundChanged { hwnd } => {
                self.note_foreground_uipi(Some(hwnd));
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
                self.end_drags(now_ns);
                self.clear_hover_highlight(now_ms);
                if !self.grab_edge(hwnd) {
                    self.begin_native_drag(hwnd, now_ns);
                }
                self.sync_border_overlays();
            }
            SystemEvent::MoveSizeEnd { hwnd } => {
                self.check_floats(now_ns / 1_000_000);
                if !self.take_edge(hwnd) {
                    self.end_native_drag(hwnd, now_ns);
                }
                self.sync_border_overlays();
            }
            SystemEvent::LocationChanged { hwnd } => {
                if self.taskbar.is_hidden() && self.taskbar.rehide_tracked(hwnd) {
                    return;
                }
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
                    let is_fake_fs = self.controller.model().is_fake_fullscreen(win_id);
                    let was_fs = matches!(managed.mode, WindowMode::NativeFullscreen { .. });
                    let mon_idx = managed.monitor;
                    let mut is_fs = if is_fake_fs {
                        false
                    } else {
                        is_managed_window_fullscreen(&self.controller, hwnd, mon_idx)
                    };
                    let suppressed_exit =
                        is_fs && !was_fs && self.controller.is_exiting_fullscreen(win_id);
                    if !is_fs {
                        self.controller.clear_exiting_fullscreen(win_id);
                    }
                    if suppressed_exit
                        || (is_fs
                            && !was_fs
                            && matches!(managed.mode, WindowMode::Tiling)
                            && (!had_caption || Win32Backend::caption_hidden_by_manager(hwnd))
                            && tile_covers_monitor(self.controller.model(), win_id, mon_idx))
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
                    } else if !is_fs && !was_fs && !suppressed_exit {
                        self.controller.handle_external_event(
                            ExternalWindowEvent::LateAppResize { window: win_id },
                            now_ms,
                        );
                    }
                }
            }
            SystemEvent::DisplayChanged | SystemEvent::TaskbarCreated => {}
            SystemEvent::ThemeChanged => {
                self.follow_theme(Win32Backend::is_light_theme());
            }
            SystemEvent::PowerSuspend | SystemEvent::PowerResume => {
                self.end_drags(now_ns);
                self.renderer.cancel_and_hide();
                self.controller.cancel_previews();
                self.pacer.set_active(false);
                self.renderer.clear_capture();
            }
            SystemEvent::WindowDestroyed { hwnd } => {
                self.taskbar.forget_hwnd(hwnd);
            }
            SystemEvent::WindowHidden { .. } => {}
        }
    }
}

impl LiveSession {
    /// Windows moves or resizes a window for the user. Its tile waits for the end of that.
    pub(super) fn begin_native_drag(&mut self, hwnd: isize, now_ns: u64) {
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

    /// The user has let go of a window that Windows moved or resized. Its tile finds a place.
    pub(super) fn end_native_drag(&mut self, hwnd: isize, now_ns: u64) {
        let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd) else {
            return;
        };
        if self.controller.model().dragging_window() != Some(meta.window_id) {
            return;
        }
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

pub(super) fn monitor_for_rect(model: &WorkspaceModel, rect: Rect) -> Option<usize> {
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;
    model.monitor_at(cx, cy).or_else(|| {
        // It hangs over the edge of a display.
        let part = |i: &usize| {
            let screen = model.monitor_spec(*i)?.monitor_rect;
            let part = crate::timeline::intersect_rect(rect, screen)?;
            Some(i64::from(part.width) * i64::from(part.height))
        };
        let displays = 0..model.monitor_count();
        displays.filter(|i| part(i).is_some()).max_by_key(part)
    })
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

    pub(super) fn window_shown(&mut self, hwnd: isize, uncloaked: bool, now_ns: u64) {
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
        if let Some(mut win) = self.controller.backend().inspect_window(hwnd) {
            if let Some(rect) = self.opening_shows(&win, now_ns) {
                win.rect = rect;
            }
            let Some(command) = self.opening_command(self.windows.next_id(), &win) else {
                return;
            };
            let win_id = self.windows.allocate();
            if win.is_minimized || self.controller.model().is_paused() {
                return;
            }
            let mon_idx = monitor_for_rect(self.controller.model(), win.rect);
            let resolved_mon = mon_idx.unwrap_or_else(|| self.controller.model().focused_monitor());
            let already_fullscreen = !self.fills_its_tile(&win)
                && is_managed_window_fullscreen(&self.controller, hwnd, resolved_mon);
            let prev_focus_win = self.controller.model().focused_window();
            let prev_fg_hwnd = self.controller.backend().foreground_hwnd();
            let fingerprint = win.fingerprint;
            let identity_for_sp = win.identity.clone();
            let float_options = self.rules.decide(&win.identity).float_options();
            let rule_effects = self.rules.effects(&win.identity);
            self.controller.set_window_motion_override(
                win_id,
                rule_effects.animation_style,
                rule_effects.no_anim,
            );
            self.windows
                .register(hwnd, win_id, win, float_options, rule_effects);
            let mut matched_slot = None;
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
                let floating = match command {
                    ManagerCommand::OpenWindow { floating, .. } => floating,
                    _ => None,
                };
                if self
                    .controller
                    .model_mut()
                    .open_window(win_id, Some(fingerprint), mon_idx, None, floating)
                    .is_ok()
                {
                    if let Some(flags) = float_options {
                        self.controller.model_mut().float_flags(win_id, flags);
                    }
                    let _ = self
                        .controller
                        .model_mut()
                        .set_native_fullscreen(win_id, true);
                    let _ = self.controller.model_mut().bump_generation();
                    self.focus.hover.clear();
                    let highlighted = self.focus.hover.highlighted(
                        self.controller.model().focused_window(),
                        self.config.appearance.hover_highlight_active(),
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
                let now_ms = now_ns / 1_000_000;
                self.pending_scratchpads.retain(|(_, exp)| *exp > now_ms);
                matched_slot = self
                    .pending_scratchpads
                    .iter()
                    .find_map(|(name, _)| {
                        self.config
                            .scratchpads
                            .iter()
                            .enumerate()
                            .find(|(idx, rule)| {
                                rule.name.eq_ignore_ascii_case(name)
                                    && self
                                        .controller
                                        .model()
                                        .scratchpad_window(*idx as u16)
                                        .is_none()
                                    && rule.matches(&identity_for_sp)
                            })
                            .map(|(idx, _)| idx as u16)
                    })
                    .or_else(|| {
                        self.config
                            .scratchpads
                            .iter()
                            .enumerate()
                            .find(|(idx, rule)| {
                                self.controller
                                    .model()
                                    .scratchpad_window(*idx as u16)
                                    .is_none()
                                    && rule.matches(&identity_for_sp)
                            })
                            .map(|(idx, _)| idx as u16)
                    });
                let early_swallow = self.take_early_swallow(hwnd);
                let command = if matched_slot.is_none()
                    && let Some(swallow_match) = self.resolve_swallow_target(
                        command,
                        hwnd,
                        fingerprint.pid,
                        &identity_for_sp.process_name,
                        &rule_effects,
                        prev_focus_win,
                        prev_fg_hwnd,
                        early_swallow,
                    ) {
                    ManagerCommand::OpenSwallowing {
                        terminal: swallow_match.terminal(),
                        window: win_id,
                        handle: fingerprint,
                    }
                } else {
                    command
                };
                self.open_window(hwnd, command, now_ns);
            }
            if self.controller.model().window(win_id).is_none() {
                self.windows.remove(hwnd);
            } else {
                if let Some(flags) = float_options {
                    self.controller.model_mut().float_flags(win_id, flags);
                    if flags.2 {
                        self.check_floats(now_ns / 1_000_000);
                    }
                }
                if !already_fullscreen {
                    let mut bound_scratchpad = false;
                    if let Some(slot) = matched_slot {
                        bound_scratchpad = true;
                        if let Some(rule) = self.config.scratchpads.get(usize::from(slot)) {
                            self.pending_scratchpads
                                .retain(|(name, _)| !name.eq_ignore_ascii_case(&rule.name));
                        }
                        let _ = self.execute_and_animate(
                            ManagerCommand::BindScratchpad {
                                slot,
                                window: win_id,
                                show: true,
                            },
                            now_ns,
                        );
                    }
                    if !bound_scratchpad {
                        if let Some(prop) = rule_effects.scroller_proportion {
                            self.controller
                                .model_mut()
                                .set_initial_column_share(win_id, prop.share());
                            let highlighted = self.focus.hover.highlighted(
                                self.controller.model().focused_window(),
                                self.config.appearance.hover_highlight_active(),
                            );
                            reapply_visible_bounds(
                                &mut self.controller,
                                &self.windows.by_hwnd,
                                highlighted,
                                &self.config,
                            );
                        }
                        if rule_effects.start_fake_fullscreen {
                            let _ = self
                                .controller
                                .model_mut()
                                .set_fake_fullscreen(win_id, true);
                            let highlighted = self.focus.hover.highlighted(
                                self.controller.model().focused_window(),
                                self.config.appearance.hover_highlight_active(),
                            );
                            if let Some(meta) = self.windows.by_hwnd.get(&hwnd) {
                                decorate(&mut self.controller, meta, highlighted, &self.config);
                            }
                            self.sync_border_overlays();
                        }
                        let mut visible_now = Vec::new();
                        self.controller
                            .model()
                            .collect_visible_placements(&mut visible_now);
                        let is_visible_now = visible_now.iter().any(|p| p.window == win_id);
                        if rule_effects.start_fullscreen
                            && !(rule_effects.silent
                                && is_visible_now
                                && self.controller.model().focused_window() != Some(win_id))
                        {
                            self.execute_and_animate(
                                ManagerCommand::SetFullscreen {
                                    window: win_id,
                                    active: true,
                                },
                                now_ns,
                            );
                        }
                        if rule_effects.silent {
                            let is_visible_now = if rule_effects.start_fullscreen {
                                visible_now.clear();
                                self.controller
                                    .model()
                                    .collect_visible_placements(&mut visible_now);
                                visible_now.iter().any(|p| p.window == win_id)
                            } else {
                                is_visible_now
                            };
                            if (!is_visible_now
                                || self.controller.model().focused_window() != Some(win_id))
                                && self.controller.backend().foreground_hwnd() == Some(hwnd)
                            {
                                let restore_fp = prev_focus_win
                                    .and_then(|id| self.windows.get(id))
                                    .map(|m| m.fingerprint)
                                    .or_else(|| {
                                        prev_fg_hwnd
                                            .filter(|&h| h != hwnd)
                                            .and_then(|h| self.windows.by_hwnd.get(&h))
                                            .map(|m| m.fingerprint)
                                    });
                                if let Some(fp) = restore_fp {
                                    let _ = self.controller.backend_mut().focus_window(fp);
                                }
                            }
                        }
                    }
                }
                if let Some(ws) = self.bars.server.as_ref() {
                    let snap = build_bar_snapshot(self.controller.model(), &self.windows);
                    let mut payload = json!({ "handle": hwnd });
                    if let Some(managed_window) = snap.window_json(win_id) {
                        payload["managedWindow"] = managed_window;
                    }
                    ws.update_snapshot(snap);
                    ws.publish_event("window_managed", payload);
                }
            }
            if self.controller.model().focused_window() == Some(win_id) {
                // The user goes on with this app.
                self.leave_overview_for(OverviewExit::Yield);
            }
        } else {
            self.opening_has_owner(hwnd);
        }
    }

    fn prepare_scratchpad_toggle(
        &mut self,
        slot: u16,
        now_ms: u64,
    ) -> Result<Option<ManagerCommand>, String> {
        if self.controller.model().is_paused() {
            return Ok(None);
        }
        if let Some(bound) = self.controller.model().scratchpad_window(slot) {
            if let Some(rule) = self.config.scratchpads.get(usize::from(slot)) {
                self.pending_scratchpads
                    .retain(|(name, _)| !name.eq_ignore_ascii_case(&rule.name));
            }
            if let Some(win) = self.controller.model().window(bound)
                && matches!(win.mode, WindowMode::Minimized { .. })
            {
                if let Some(fp) = win.handle
                    && self.controller.backend().is_window_valid(fp)
                {
                    use windows::Win32::Foundation::HWND;
                    use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync};
                    let _ = unsafe { ShowWindowAsync(HWND(fp.hwnd as *mut _), SW_RESTORE) };
                }
                return Ok(None);
            }
            return Ok(Some(ManagerCommand::ToggleScratchpad { slot: Some(slot) }));
        }
        let Some(rule) = self.config.scratchpads.get(usize::from(slot)) else {
            return Ok(None);
        };
        let mut minimized_match = None;
        for meta in self.windows.by_hwnd.values() {
            if !rule.matches(&meta.identity()) {
                continue;
            }
            let Some(win) = self.controller.model().window(meta.window_id) else {
                continue;
            };
            match win.mode {
                WindowMode::Minimized { .. } => {
                    minimized_match.get_or_insert(meta.fingerprint);
                }
                WindowMode::NativeFullscreen { .. } => {}
                _ => {
                    self.pending_scratchpads
                        .retain(|(name, _)| !name.eq_ignore_ascii_case(&rule.name));
                    return Ok(Some(ManagerCommand::BindScratchpad {
                        slot,
                        window: meta.window_id,
                        show: true,
                    }));
                }
            }
        }
        if let Some(fp) = minimized_match {
            if self.controller.backend().is_window_valid(fp) {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync};
                let _ = unsafe { ShowWindowAsync(HWND(fp.hwnd as *mut _), SW_RESTORE) };
            }
            return Ok(None);
        }
        self.pending_scratchpads.retain(|(_, exp)| *exp > now_ms);
        if self
            .pending_scratchpads
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(&rule.name))
        {
            return Ok(None);
        }
        if launch_scratchpad_with(&rule.name, rule.launch_parts(), |program, args| {
            std::process::Command::new(program)
                .args(args)
                .spawn()
                .map(|_| ())
        })? {
            self.pending_scratchpads
                .push((rule.name.clone(), now_ms.saturating_add(10_000)));
        }
        Ok(None)
    }
}

/// The steps of a wheel that turns faster than windows move are one command. A step back is
/// another one: at the end of a strip, the steps before it have moved nothing.
pub(super) fn add_up_steps<I: Iterator>(
    first: ManagerCommand,
    queue: &mut std::iter::Peekable<I>,
    command: impl Fn(&I::Item) -> Option<ManagerCommand>,
) -> ManagerCommand {
    let ManagerCommand::ScrollStrip { monitor, mut steps } = first else {
        return first;
    };
    while let Some(ManagerCommand::ScrollStrip {
        monitor: same,
        steps: more,
    }) = queue.peek().and_then(&command)
        && same == monitor
        && more.signum() == steps.signum()
    {
        queue.next();
        steps += more;
    }
    ManagerCommand::ScrollStrip { monitor, steps }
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
            | ManagerCommand::ViewTag { .. }
            | ManagerCommand::ViewAllTags { .. }
            | ManagerCommand::ToggleViewTag { .. }
            | ManagerCommand::RecentTagView
            | ManagerCommand::Resize { .. }
            | ManagerCommand::ResizeStep { .. }
            | ManagerCommand::ResizePx { .. }
            | ManagerCommand::CycleSize { .. }
            | ManagerCommand::DragEdges { .. }
            | ManagerCommand::MoveDirection { .. }
            | ManagerCommand::MoveToSlot { .. }
            | ManagerCommand::SwapDirection { .. }
            | ManagerCommand::FocusDirection { .. }
            | ManagerCommand::ScrollStrip { .. }
            | ManagerCommand::Column(_)
    ) {
        origin.elapsed().as_nanos() as u64
    } else {
        loop_ns
    }
}

/// What decides whether the pointer follows the focused window after a command.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) struct CursorFollow {
    pub mouse_follows_focus: bool,
    pub mouse_pressed: bool,
    pub paused: bool,
    pub overview_shown: bool,
}

/// Where the pointer goes after a command, if it follows the focused window. It goes to the
/// middle of that window when the focus changes, when a command moves the window, or when
/// centering its column moves it. A held mouse button, a pause, the overview, and the wheel
/// keep the pointer where it is.
pub(super) fn cursor_follow_target(
    follow: CursorFollow,
    command: ManagerCommand,
    old_focus: Option<WindowId>,
    new_focus: Option<WindowId>,
    before: Option<Rect>,
    after: Option<Rect>,
) -> Option<(i32, i32)> {
    if !follow.mouse_follows_focus
        || follow.mouse_pressed
        || follow.paused
        || follow.overview_shown
        || matches!(command, ManagerCommand::ScrollStrip { .. })
    {
        return None;
    }
    let new_focus = new_focus?;
    let follows = old_focus != Some(new_focus)
        || matches!(
            command,
            ManagerCommand::MoveDirection { .. }
                | ManagerCommand::MoveToSlot { .. }
                | ManagerCommand::SwapDirection { .. }
                | ManagerCommand::SwapMaster
                | ManagerCommand::MoveWorkspace { .. }
                | ManagerCommand::MoveAndFollow { .. }
                | ManagerCommand::TargetMonitor {
                    action: crate::commands::MonitorAction::MoveAndFollow,
                    ..
                }
        )
        || (matches!(
            command,
            ManagerCommand::Column(
                ColumnChange::Center | ColumnChange::MoveFirst | ColumnChange::MoveLast
            ) | ManagerCommand::CenterFloating
        ) && before != after);
    if !follows {
        return None;
    }
    let rect = after?;
    Some((
        (rect.center_x_2x() / 2) as i32,
        (rect.center_y_2x() / 2) as i32,
    ))
}

/// The place of a window that a display shows now.
pub(super) fn focused_place(model: &WorkspaceModel, window: Option<WindowId>) -> Option<Rect> {
    let window = window?;
    let mut tiles = Vec::new();
    model.collect_visible_placements(&mut tiles);
    tiles
        .into_iter()
        .find(|tile| tile.window == window)
        .map(|tile| tile.rect)
}

impl LiveSession {
    fn collect_swallow_candidates(
        &self,
        command: ManagerCommand,
        prev_focus_win: Option<WindowId>,
    ) -> (Vec<crate::win32::swallow::TerminalCandidate>, Option<usize>) {
        let model = self.controller.model();
        let Some((target_mon, target_ws)) = (match command {
            ManagerCommand::OpenWindow {
                monitor,
                workspace,
                floating: None,
                ..
            } => {
                let mon = monitor.unwrap_or_else(|| model.focused_monitor());
                workspace
                    .or_else(|| model.active_workspace(mon))
                    .map(|ws| (mon, ws))
            }
            ManagerCommand::RouteWindow {
                monitor, workspace, ..
            } => {
                (model.active_workspace(monitor) == Some(workspace)).then_some((monitor, workspace))
            }
            ManagerCommand::RouteWindowTags { monitor, tags, .. } => model
                .active_workspace(monitor)
                .filter(|&ws| tags.contains(ws))
                .map(|ws| (monitor, ws)),
            _ => None,
        }) else {
            return (Vec::new(), None);
        };
        let mut candidates: Vec<crate::win32::swallow::TerminalCandidate> = model
            .all_windows()
            .filter(|win| {
                let on_target_ws = if model.is_tag_mode(target_mon) {
                    model
                        .window_tags(win.id)
                        .is_some_and(|tags| tags.contains(target_ws))
                        || win.workspace == target_ws
                } else {
                    win.workspace == target_ws
                };
                win.mode == WindowMode::Tiling
                    && win.monitor == target_mon
                    && on_target_ws
                    && !model.is_swallowed(win.id)
                    && !model.is_in_special_workspace(win.id)
                    && !model.is_stashed_scratchpad(win.id)
            })
            .filter_map(|win| {
                let meta = self.windows.get(win.id)?;
                let explicit = meta.rule_effects.is_terminal;
                if !explicit
                    && !crate::win32::swallow::is_default_terminal_process(
                        &meta.bar_meta.process_name,
                    )
                {
                    return None;
                }
                Some(crate::win32::swallow::TerminalCandidate {
                    window: win.id,
                    pid: meta.fingerprint.pid,
                    process_name: meta.bar_meta.process_name.clone(),
                    creation_time: meta.process_creation_time,
                    explicit_terminal_rule: explicit,
                })
            })
            .collect();
        let focused_idx =
            prev_focus_win.and_then(|focused| candidates.iter().position(|c| c.window == focused));
        if let Some(idx) = focused_idx {
            candidates.swap(0, idx);
        }
        (candidates, focused_idx)
    }

    /// Probes Tier 1 direct process-tree ancestry early at `EVENT_OBJECT_CREATE` so Windows 11
    /// App Execution Alias / CLI stubs (e.g. `notepad.exe` stub -> MSIX `Notepad.exe`) are
    /// matched before the intermediate stub exits.
    pub(super) fn probe_early_swallow_terminal(
        &self,
        command: ManagerCommand,
        child_pid: u32,
        child_process_name: &str,
        rule_effects: &crate::rules::RuleEffects,
    ) -> Option<WindowId> {
        if !self.config.layout.swallow_enabled
            || rule_effects.no_swallow
            || rule_effects.silent
            || rule_effects.is_terminal
            || crate::win32::swallow::is_default_terminal_process(child_process_name)
        {
            return None;
        }
        let prev_focus_win = self.controller.model().focused_window();
        let (candidates, _) = self.collect_swallow_candidates(command, prev_focus_win);
        if candidates.is_empty() {
            return None;
        }
        crate::win32::swallow::find_live_swallow_ancestor(child_pid, &candidates)
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_swallow_target(
        &mut self,
        command: ManagerCommand,
        child_hwnd: isize,
        child_pid: u32,
        child_process_name: &str,
        rule_effects: &crate::rules::RuleEffects,
        prev_focus_win: Option<WindowId>,
        prev_fg_hwnd: Option<isize>,
        early_swallow: Option<WindowId>,
    ) -> Option<crate::win32::swallow::SwallowMatch> {
        if !self.config.layout.swallow_enabled
            || rule_effects.no_swallow
            || rule_effects.silent
            || rule_effects.is_terminal
            || crate::win32::swallow::is_default_terminal_process(child_process_name)
        {
            return None;
        }
        let (candidates, focused_idx) = self.collect_swallow_candidates(command, prev_focus_win);
        if candidates.is_empty() {
            return None;
        }
        let now_tick_ms = unsafe { GetTickCount64() };
        let enter = crate::win32::hooks::last_app_enter();
        let prev_fg_pid = prev_fg_hwnd.and_then(Win32Backend::current_pid);
        let brokered = focused_idx.and_then(|_| {
            let focused_terminal = prev_focus_win?;
            let terminal_hwnd = self.windows.get(focused_terminal)?.fingerprint.hwnd;
            Some(crate::win32::swallow::BrokeredSwallowContext {
                focused_terminal,
                terminal_hwnd,
                child_hwnd,
                prev_fg_hwnd,
                prev_fg_pid,
                enter,
                consumed_enter_seq: self.activity.consumed_enter_seq,
                now_tick_ms,
                last_wm_tick_ms: self.activity.last_wm_command_tick,
                launcher_active: self.focus.launcher.is_some(),
            })
        });
        let early_match = early_swallow
            .filter(|term| candidates.iter().any(|c| c.window == *term))
            .map(crate::win32::swallow::SwallowMatch::Direct);
        let swallow_match = early_match.or_else(|| {
            crate::win32::swallow::find_live_swallow_target(
                child_pid,
                &candidates,
                brokered.as_ref(),
            )
        });
        if !cfg!(test)
            && (self.config.motion.diagnostics
                || std::env::var_os("MOTIONWM_DIAGNOSTICS")
                    .is_some_and(|v| v != "0" && !v.is_empty()))
        {
            log_swallow_diag_async(format!(
                "[swallow-diag] child={child_process_name} pid={child_pid} hwnd={child_hwnd} cands={} prev_focus={prev_focus_win:?} prev_fg={prev_fg_hwnd:?} prev_fg_pid={prev_fg_pid:?} enter={enter:?} consumed={} now={now_tick_ms} last_wm_cmd={} launcher={} early={early_swallow:?} matched={swallow_match:?}",
                candidates.len(),
                self.activity.consumed_enter_seq,
                self.activity.last_wm_command_tick,
                self.focus.launcher.is_some(),
            ));
        }
        let swallow_match = swallow_match?;
        if let Some(seq) = swallow_match.consumed_enter_seq() {
            self.activity.consumed_enter_seq = seq;
            crate::win32::hooks::clear_app_enter();
        }
        Some(swallow_match)
    }

    pub(super) fn drain_gestures(&mut self, gesture_rx: &Receiver<crate::config::GestureTrigger>) {
        for trigger in gesture_rx.try_iter() {
            if let Some(input) = self.gesture_bindings.get(&trigger) {
                let _ = self.input_tx.send(input.clone());
            }
        }
    }

    pub(super) fn keyboard(
        &mut self,
        input_rx: &Receiver<crate::input::KeyboardInput>,
        foreground: Option<isize>,
        now_ns: u64,
    ) -> bool {
        let now_ms = now_ns / 1_000_000;
        let mut reload_requested = false;
        let mut inputs = input_rx.try_iter().peekable();
        while let Some(mut input) = inputs.next() {
            let single = input.single_command().is_some();
            let switcher_epoch = input.switcher_epoch();
            let expected_switcher_step = input.has_switcher_step();
            let mut ran_switcher_step = false;
            if input.needs_mode_epoch()
                && let Some(epoch) = KeyboardHookGuard::mode_epoch()
            {
                input.stamp_mode_epoch_if_none(epoch);
            }
            for action in input.into_actions() {
                if !matches!(action, InputAction::PassThrough) {
                    self.activity.last_input = last_input_tick_ms();
                }
                if !matches!(
                    action,
                    InputAction::PassThrough | InputAction::Consume | InputAction::Release
                ) {
                    let tick = unsafe { GetTickCount64() };
                    self.activity.last_wm_tick = tick;
                    self.activity.last_wm_command_tick = tick;
                    crate::win32::hooks::clear_app_enter();
                }
                match action {
                    InputAction::ToggleWincast => {
                        self.cancel_jump();
                        self.cancel_switcher();
                        let Some(message_name) = self
                            .config
                            .input
                            .effective_bare_win_message()
                            .map(str::to_owned)
                        else {
                            continue;
                        };
                        self.clear_hover_highlight(now_ms);
                        let Some(pid) = wincast_pid() else { continue };
                        let opening = foreground.and_then(Win32Backend::current_pid) != Some(pid);
                        if opening
                            && self.config.input.route_launcher_to_cursor_monitor
                            && let Some((cx, cy)) = cursor_position()
                            && let Some(mon_idx) = self.controller.model().monitor_at(cx, cy)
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
                        if broadcast_wincast_toggle_cached(&message_name, &mut self.wincast_message)
                            .is_err()
                        {
                            self.focus.launcher = None;
                        }
                    }
                    InputAction::FinishMode(change) => KeyboardHookGuard::finish_mode(change),
                    InputAction::Grab(grab) => self.grab(grab, now_ns),
                    InputAction::Command(asked) | InputAction::Repeat(asked) => {
                        // The hook has counted these keys.
                        let is_workspace_key = single
                            && matches!(
                                asked,
                                ManagerCommand::SwitchWorkspace { .. }
                                    | ManagerCommand::ViewTag { .. }
                            );
                        let Some(asked) = self.in_overview(asked) else {
                            continue;
                        };
                        let asked = asked.resolved(self.controller.model());
                        let cmd = self.take_along(asked, now_ns);
                        if matches!(action, InputAction::Repeat(_)) {
                            self.controller.expect_more();
                        }
                        if !single
                            && self.controller.model().is_paused()
                            && cmd != ManagerCommand::TogglePause
                        {
                            break;
                        }
                        let cmd = if single {
                            let next = |i: &crate::input::KeyboardInput| i.single_command();
                            let cmd = add_up_steps(cmd, &mut inputs, next);
                            batch_moves(self.controller.model(), cmd, &mut inputs, next)
                        } else {
                            cmd
                        };
                        let cmd = if let ManagerCommand::ToggleScratchpad { slot: Some(slot) } = cmd
                        {
                            match self.prepare_scratchpad_toggle(slot, now_ns / 1_000_000) {
                                Ok(Some(resolved)) => resolved,
                                Ok(None) => continue,
                                Err(err) => {
                                    eprintln!("MotionWM {err}");
                                    continue;
                                }
                            }
                        } else {
                            cmd
                        };
                        let old_focus = self.controller.model().focused_window();
                        let tracking = self.config.layout.mouse_follows_focus
                            && !matches!(cmd, ManagerCommand::ScrollStrip { .. });
                        let old_place = (tracking
                            && matches!(cmd, ManagerCommand::Column(ColumnChange::Center)))
                        .then(|| focused_place(self.controller.model(), old_focus))
                        .flatten();
                        if !self
                            .execute_and_animate(cmd, command_start_ns(cmd, now_ns, self.origin))
                        {
                            break;
                        }
                        if is_workspace_key
                            && let ManagerCommand::SwitchWorkspace { monitor, workspace }
                            | ManagerCommand::ViewTag {
                                monitor,
                                tag: workspace,
                            } = asked
                            && !self.controller.model().is_paused()
                            && self.controller.model().active_workspace(
                                monitor
                                    .unwrap_or_else(|| self.controller.model().focused_monitor()),
                            ) == Some(workspace)
                        {
                            self.activity.workspace_keys_applied += 1;
                        }
                        let new_focus = self.controller.model().focused_window();
                        let new_place = tracking
                            .then(|| focused_place(self.controller.model(), new_focus))
                            .flatten();
                        if let Some((x, y)) = cursor_follow_target(
                            CursorFollow {
                                mouse_follows_focus: self.config.layout.mouse_follows_focus,
                                mouse_pressed: mouse_pressed(),
                                paused: self.controller.model().is_paused(),
                                overview_shown: self.overview.is_shown(),
                            },
                            cmd,
                            old_focus,
                            new_focus,
                            old_place,
                            new_place,
                        ) {
                            let _ = unsafe {
                                windows::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y)
                            };
                        }
                    }
                    InputAction::Redraw => {
                        let highlighted = self.focus.hover.highlighted(
                            self.controller.model().focused_window(),
                            self.config.appearance.hover_highlight_active(),
                        );
                        reapply_visible_bounds(
                            &mut self.controller,
                            &self.windows.by_hwnd,
                            highlighted,
                            &self.config,
                        );
                    }
                    InputAction::ToggleOverview => self.toggle_overview(now_ns),
                    InputAction::LeaveOverview => self.leave_overview_for(OverviewExit::Dismiss),
                    InputAction::JumpWindow => self.start_jump_window(),
                    InputAction::JumpKey(ch) => self.handle_jump_key(ch, now_ns),
                    InputAction::JumpBackspace => self.handle_jump_backspace(),
                    InputAction::CancelJump => self.cancel_jump(),
                    InputAction::SwitcherStep { reverse, scope } => {
                        ran_switcher_step = true;
                        self.switcher_step(
                            reverse,
                            scope,
                            switcher_epoch.is_none(),
                            switcher_epoch,
                        );
                    }
                    InputAction::SwitcherInstance { reverse } => {
                        self.switcher_step_instance(reverse);
                    }
                    InputAction::SwitcherCommit => self.switcher_commit(now_ns, switcher_epoch),
                    InputAction::SwitcherCancel => self.cancel_switcher_for(switcher_epoch),
                    InputAction::ToggleTaskbar => {
                        if let Err(err) = self.set_taskbar_hidden(!self.taskbar.is_hidden(), now_ns)
                        {
                            eprintln!("MotionWM taskbar toggle failed: {err}");
                        }
                    }
                    InputAction::ReloadConfig => reload_requested = true,
                    InputAction::ReloadApp => {
                        if let Err(err) = request_tray_reload() {
                            eprintln!("MotionWM reload-app failed: {err}");
                        }
                    }
                    InputAction::ExitManager => {
                        self.shutdown_flag.store(true, Ordering::Release);
                    }
                    InputAction::Release => self.renderer.release_key(),
                    // Every turn of the loop looks at what the mouse holds.
                    InputAction::PassThrough | InputAction::Consume | InputAction::LetGo => {}
                }
            }
            // If a sequence containing `switcher` aborted early (e.g. a preceding `launch` failed
            // or paused mode broke out of the chain), release only that sequence's hook capture.
            if expected_switcher_step && !ran_switcher_step {
                self.abort_switcher_sequence(switcher_epoch);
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
                let modes = snap.binding_modes_event_json();
                ws.update_snapshot(snap);
                ws.publish_event("binding_modes_changed", modes);
            }
        }

        reload_requested
    }

    /// Resolves and runs one `CompatCommand` from either WebSocket bars or `motionwm command` CLI.
    /// Returns `Ok(Some(cmd))` when a `ManagerCommand` should be executed (allowing `bar_commands`
    /// to coalesce consecutive directional moves), `Ok(None)` when handled directly, or `Err(msg)`.
    fn resolve_compat_command(
        &mut self,
        action: CompatCommand,
        now_ns: u64,
        reload_requested: &mut bool,
    ) -> Result<Option<ManagerCommand>, String> {
        let tick = unsafe { GetTickCount64() };
        self.activity.last_wm_tick = tick;
        self.activity.last_wm_command_tick = tick;
        crate::win32::hooks::clear_app_enter();
        let (subject_id, action) = action.into_subject_and_command();
        if let Some(expected_subject) = subject_id.as_deref()
            && !matches_live_focused_container(self.controller.model(), expected_subject)
        {
            return Err(format!(
                "subject container '{expected_subject}' is not focused"
            ));
        }
        let monitor = self.controller.model().focused_monitor();
        let workspace = self
            .controller
            .model()
            .active_workspace(monitor)
            .expect("focused monitor");
        let command = match action {
            CompatCommand::WithSubject { .. } => unreachable!("unwrapped above"),
            CompatCommand::Direct(command) => command,
            CompatCommand::SendToWorkspace { ref name }
            | CompatCommand::FocusWorkspace { ref name }
            | CompatCommand::MoveToWorkspace { ref name } => {
                let snap = build_bar_snapshot(self.controller.model(), &self.windows);
                let Some((mon, workspace)) = self
                    .config
                    .workspaces
                    .iter()
                    .find(|p| p.name == *name)
                    .map(|p| (p.monitor.unwrap_or(monitor), p.workspace))
                    .or_else(|| {
                        self.config
                            .tag_rules
                            .iter()
                            .find(|t| t.name.as_deref() == Some(name.as_str()))
                            .map(|t| (t.monitor.unwrap_or(monitor), t.tag))
                    })
                    .or_else(|| snap.resolve_workspace_name(name))
                else {
                    return Err(format!("unknown workspace '{name}'"));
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
            CompatCommand::SetLayout(mode) => ManagerCommand::SetLayoutMode {
                monitor,
                workspace,
                mode,
            },
            CompatCommand::CycleLayout { reverse } => ManagerCommand::CycleLayout { reverse },
            CompatCommand::MoveDirection(direction) => ManagerCommand::MoveDirection { direction },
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
            CompatCommand::ResizePx { axis, delta_px } => {
                ManagerCommand::ResizePx { axis, delta_px }
            }
            CompatCommand::ResizeStep { axis, grow } => ManagerCommand::ResizeStep { axis, grow },
            CompatCommand::CycleSize { axis, reverse } => {
                ManagerCommand::CycleSize { axis, reverse }
            }
            CompatCommand::ToggleTilingDirection => ManagerCommand::ToggleSplitAxis,
            CompatCommand::ToggleFloating => ManagerCommand::ToggleFloating,
            CompatCommand::TogglePin => ManagerCommand::TogglePin,
            CompatCommand::ToggleScratchpad { name: None } => {
                ManagerCommand::ToggleScratchpad { slot: None }
            }
            CompatCommand::ToggleScratchpad { name: Some(name) } => {
                let Some(slot) = self
                    .config
                    .scratchpads
                    .iter()
                    .position(|s| s.name.eq_ignore_ascii_case(&name))
                    .map(|i| i as u16)
                else {
                    return Err(format!("unknown scratchpad '{name}'"));
                };
                let Some(resolved) = self.prepare_scratchpad_toggle(slot, now_ns / 1_000_000)?
                else {
                    return Ok(None);
                };
                resolved
            }
            CompatCommand::MoveToScratchpad => ManagerCommand::MoveToScratchpad,
            CompatCommand::CycleScratchpad { reverse } => {
                ManagerCommand::CycleScratchpad { reverse }
            }
            CompatCommand::ToggleSpecialWorkspace => ManagerCommand::ToggleSpecialWorkspace,
            CompatCommand::MoveToSpecialWorkspace => ManagerCommand::MoveToSpecialWorkspace,
            CompatCommand::ToggleFullscreen => ManagerCommand::ToggleFullscreen,
            CompatCommand::ToggleMinimized => ManagerCommand::ToggleMinimized,
            CompatCommand::TogglePause => ManagerCommand::TogglePause,
            CompatCommand::ReloadConfig => {
                *reload_requested = true;
                return Ok(None);
            }
            CompatCommand::ReloadApp => {
                request_tray_reload()?;
                return Ok(None);
            }
            CompatCommand::ToggleOverview => {
                self.toggle_overview(now_ns);
                return Ok(None);
            }
            CompatCommand::JumpWindow => {
                self.start_jump_window();
                return Ok(None);
            }
            CompatCommand::Switcher { reverse, scope } => {
                self.switcher_step(reverse, scope, true, None);
                return Ok(None);
            }
            CompatCommand::ToggleTaskbar => {
                self.set_taskbar_hidden(!self.taskbar.is_hidden(), now_ns)?;
                return Ok(None);
            }
            CompatCommand::CloseWindow { window } => {
                if self.controller.model().is_paused() {
                    return Ok(None);
                }
                let target_id = window.or_else(|| self.controller.model().focused_window());
                let Some(id) = target_id else {
                    return Err("no target window to close".to_owned());
                };
                let Some(fp) = self.windows.get(id).map(|m| m.fingerprint) else {
                    return Err(format!("unknown window 'win-{}'", id.0));
                };
                if self.controller.model().is_swallowed(id) {
                    return Err(format!(
                        "window 'win-{}' is swallowed by another window",
                        id.0
                    ));
                }
                if !self.controller.backend().is_window_valid(fp) {
                    return Err(format!("window 'win-{}' is no longer valid", id.0));
                }
                // Reveal/focus inactive cloaked stack or deck members before WM_CLOSE so any
                // "Save changes?" confirmation prompt is immediately visible.
                let mut visible = Vec::new();
                self.controller
                    .model()
                    .collect_visible_placements(&mut visible);
                if !visible.iter().any(|p| p.window == id) {
                    self.execute_and_animate_checked(
                        ManagerCommand::FocusWindow { window: id },
                        now_ns,
                    )?;
                    self.controller.reveal_late_window(id, now_ns / 1_000_000);
                    if self.controller.recovery().contains(fp) {
                        return Err(format!("could not reveal window {} before closing", id.0));
                    }
                }
                unsafe {
                    PostMessageW(
                        Some(HWND(fp.hwnd as *mut _)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    )
                }
                .map_err(|err| format!("failed to close window 'win-{}': {err}", id.0))?;
                if self.overview.is_open() {
                    self.overview.note_closing();
                }
                return Ok(None);
            }
            CompatCommand::DisableBindingMode { name } => {
                if KeyboardHookGuard::disable_binding_mode(&name) {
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
                            let modes = snap.binding_modes_event_json();
                            ws.update_snapshot(snap);
                            ws.publish_event("binding_modes_changed", modes);
                        }
                    }
                }
                return Ok(None);
            }
            CompatCommand::Redraw => {
                self.stop_motion();
                let highlighted = self.focus.hover.highlighted(
                    self.controller.model().focused_window(),
                    self.config.appearance.hover_highlight_active(),
                );
                reapply_visible_bounds(
                    &mut self.controller,
                    &self.windows.by_hwnd,
                    highlighted,
                    &self.config,
                );
                return Ok(None);
            }
            CompatCommand::Exit => {
                self.shutdown_flag.store(true, Ordering::Release);
                return Ok(None);
            }
        };
        Ok(Some(command))
    }

    pub(super) fn execute_compat_command(
        &mut self,
        action: CompatCommand,
        now_ns: u64,
    ) -> Result<(), String> {
        let mut reload_requested = false;
        if let Some(command) = self.resolve_compat_command(action, now_ns, &mut reload_requested)?
            && let Some(command) = self.in_overview(command)
        {
            let command = command.resolved(self.controller.model());
            let command = self.take_along(command, now_ns);
            self.execute_and_animate_checked(
                command,
                command_start_ns(command, now_ns, self.origin),
            )?;
        }
        if reload_requested {
            return Err("use `motionwm reload` to reload configuration".into());
        }
        Ok(())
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
            let is_exit = matches!(action, CompatCommand::Exit);
            let command = match self.resolve_compat_command(action, now_ns, &mut reload_requested) {
                Ok(Some(command)) => command,
                Ok(None) => {
                    if is_exit {
                        break;
                    }
                    continue;
                }
                Err(err) => {
                    if err.contains("taskbar") {
                        eprintln!("MotionWM taskbar toggle failed: {err}");
                    } else {
                        eprintln!("MotionWM bar command failed: {err}");
                    }
                    continue;
                }
            };
            let command = batch_moves(
                self.controller.model(),
                command,
                &mut bar_commands,
                |next| match next {
                    CompatCommand::MoveDirection(direction) => {
                        Some(ManagerCommand::MoveDirection {
                            direction: *direction,
                        })
                    }
                    CompatCommand::Direct(c) => Some(*c),
                    _ => None,
                },
            );
            let Some(command) = self.in_overview(command) else {
                continue;
            };
            let command = command.resolved(self.controller.model());
            let command = self.take_along(command, now_ns);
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
        affected_workspaces: &[(usize, u8)],
    ) {
        if matches!(command, ManagerCommand::DragEdges { .. }) {
            // The drag tells them once it is over.
            return;
        }
        ensure_bars(
            &mut self.bars.child,
            self.controller.model(),
            &self.config,
            self.bars.server.as_ref(),
        );
        if let Some(ws) = self.bars.server.as_ref() {
            let snap = build_bar_snapshot(self.controller.model(), &self.windows);
            let (extras, event_name) = bar_events(
                command,
                transition,
                dragged,
                workspace_motion,
                previous_layout != active_layout(self.controller.model()),
            );
            let extra_payloads: Vec<_> = extras
                .into_iter()
                .flatten()
                .map(|event| (event, snap.event_payload(event)))
                .collect();
            let primary_payloads = primary_event_payloads(&snap, event_name, affected_workspaces);
            ws.update_snapshot(snap);
            for (event, event_payload) in extra_payloads {
                ws.publish_event(event, event_payload);
            }
            for payload in primary_payloads {
                ws.publish_event(event_name, payload);
            }
        }
    }
}

fn tray_reload_result(
    outcome: Result<crate::ipc::TraySignalOutcome, crate::ipc::IpcError>,
) -> Result<(), String> {
    match outcome {
        Ok(crate::ipc::TraySignalOutcome::Signaled) => Ok(()),
        Ok(crate::ipc::TraySignalOutcome::NotRunning) => {
            Err("no running MotionWM tray detected".to_owned())
        }
        Ok(crate::ipc::TraySignalOutcome::AccessDenied) => Err(
            "MotionWM tray is running as administrator; use Reload app from the tray icon or run MotionWM as administrator"
                .to_owned(),
        ),
        Err(err) => Err(err.to_string()),
    }
}

fn request_tray_reload() -> Result<(), String> {
    tray_reload_result(crate::ipc::signal_tray_reload())
}

fn launch_scratchpad_with(
    name: &str,
    launch_parts: Option<(String, Vec<String>)>,
    spawn: impl FnOnce(&str, &[String]) -> std::io::Result<()>,
) -> Result<bool, String> {
    let Some((program, args)) = launch_parts else {
        return Ok(false);
    };
    spawn(&program, &args).map_err(|err| format!("could not launch scratchpad {name:?}: {err}"))?;
    Ok(true)
}

/// Checks whether `subject_id` (`win-<id>`, `ws-<mon>-<ws>`, or `mon-<mon>`) matches
/// the currently focused container in the live `WorkspaceModel`.
pub(super) fn matches_live_focused_container(model: &WorkspaceModel, subject_id: &str) -> bool {
    if let Some(win) = model.focused_window()
        && format!("win-{}", win.0) == subject_id
    {
        return true;
    }
    let mon = model.focused_monitor();
    if format!("mon-{mon}") == subject_id {
        return true;
    }
    model
        .active_workspace(mon)
        .is_some_and(|ws| format!("ws-{mon}-{ws}") == subject_id)
}

fn push_unique_ws(out: &mut Vec<(usize, u8)>, pair: (usize, u8)) {
    if !out.contains(&pair) {
        out.push(pair);
    }
}

/// Captures `(monitor, workspace)` pairs directly referenced by `command` before it runs,
/// so removals (such as `CloseWindow` on a background monitor) still identify the exact
/// workspace whose window list changed.
pub(super) fn workspaces_affected_before(
    command: ManagerCommand,
    model: &WorkspaceModel,
) -> Vec<(usize, u8)> {
    let mut out = Vec::new();
    let window_id = match command {
        ManagerCommand::CloseWindow { window }
        | ManagerCommand::MoveAndFollow { window, .. }
        | ManagerCommand::ToggleWindowTag { window, .. } => {
            window.or_else(|| model.focused_window())
        }
        ManagerCommand::OpenSwallowing { terminal, .. } => Some(terminal),
        ManagerCommand::MinimizeWindow { window }
        | ManagerCommand::SetFullscreen { window, .. }
        | ManagerCommand::SetNativeFullscreen { window, .. }
        | ManagerCommand::LearnMinimum { window, .. }
        | ManagerCommand::FloatRefusing { window, .. }
        | ManagerCommand::DropOnWorkspace { window, .. } => Some(window),
        ManagerCommand::DropTile { .. } => {
            model.dragging_window().or_else(|| model.focused_window())
        }
        ManagerCommand::SendToWorkspace { .. }
        | ManagerCommand::SetWindowTag { .. }
        | ManagerCommand::SetWindowAllTags
        | ManagerCommand::MoveToSlot { .. } => model.focused_window(),
        _ => None,
    };
    if let Some(id) = window_id
        && let Some(w) = model.window(id)
    {
        if model.is_tag_mode(w.monitor)
            && let Some(tags) = model.window_tags(id)
        {
            for tag in tags.iter() {
                push_unique_ws(&mut out, (w.monitor, tag));
            }
        } else {
            push_unique_ws(&mut out, (w.monitor, w.workspace));
        }
    }
    match command {
        ManagerCommand::OpenWindow {
            monitor, workspace, ..
        } => {
            let mon = monitor.unwrap_or_else(|| model.focused_monitor());
            if let Some(ws) = workspace.or_else(|| model.active_workspace(mon)) {
                push_unique_ws(&mut out, (mon, ws));
            }
        }
        ManagerCommand::RouteWindow {
            monitor, workspace, ..
        }
        | ManagerCommand::SetLayoutMode {
            monitor, workspace, ..
        } => push_unique_ws(&mut out, (monitor, workspace)),
        ManagerCommand::RouteWindowTags { monitor, tags, .. } => {
            for tag in tags.iter() {
                push_unique_ws(&mut out, (monitor, tag));
            }
        }
        ManagerCommand::SendToWorkspace { monitor, workspace }
        | ManagerCommand::SetWindowTag {
            monitor,
            tag: workspace,
        }
        | ManagerCommand::MoveAndFollow {
            monitor, workspace, ..
        } => {
            let mon = monitor.unwrap_or_else(|| model.focused_monitor());
            push_unique_ws(&mut out, (mon, workspace));
        }
        ManagerCommand::ToggleWindowTag { tag, .. } => {
            let mon = window_id
                .and_then(|id| model.window(id).map(|w| w.monitor))
                .unwrap_or_else(|| model.focused_monitor());
            push_unique_ws(&mut out, (mon, tag));
        }
        ManagerCommand::DropOnWorkspace {
            monitor, workspace, ..
        } => push_unique_ws(&mut out, (monitor, workspace)),
        _ => {}
    }
    out
}

/// Merges `before_workspaces` with post-transition workspaces for `command`.
pub(super) fn affected_workspaces_for(
    command: ManagerCommand,
    before_workspaces: &[(usize, u8)],
    model: &WorkspaceModel,
) -> Vec<(usize, u8)> {
    let mut out = before_workspaces.to_vec();
    let window_id = match command {
        ManagerCommand::OpenWindow { window, .. }
        | ManagerCommand::OpenSwallowing { window, .. }
        | ManagerCommand::RouteWindow { window, .. }
        | ManagerCommand::RouteWindowTags { window, .. }
        | ManagerCommand::MinimizeWindow { window }
        | ManagerCommand::SetNativeFullscreen { window, .. }
        | ManagerCommand::LearnMinimum { window, .. }
        | ManagerCommand::FloatRefusing { window, .. }
        | ManagerCommand::DropOnWorkspace { window, .. } => Some(window),
        ManagerCommand::MoveAndFollow { window, .. }
        | ManagerCommand::ToggleWindowTag { window, .. } => {
            window.or_else(|| model.focused_window())
        }
        ManagerCommand::DropTile { .. }
        | ManagerCommand::SetWindowTag { .. }
        | ManagerCommand::SetWindowAllTags
        | ManagerCommand::MoveToSlot { .. } => model.focused_window(),
        _ => None,
    };
    if let Some(id) = window_id
        && let Some(w) = model.window(id)
    {
        if model.is_tag_mode(w.monitor)
            && let Some(tags) = model.window_tags(id)
        {
            for tag in tags.iter() {
                push_unique_ws(&mut out, (w.monitor, tag));
            }
        } else {
            push_unique_ws(&mut out, (w.monitor, w.workspace));
        }
    }
    out
}

pub(super) fn primary_event_payloads(
    snap: &BarStateSnapshot,
    event_name: &str,
    affected_workspaces: &[(usize, u8)],
) -> Vec<serde_json::Value> {
    if event_name == "workspace_updated" && !affected_workspaces.is_empty() {
        let payloads: Vec<_> = affected_workspaces
            .iter()
            .filter_map(|&(mon, ws)| {
                snap.workspace_json(mon, ws)
                    .map(|updated| json!({ "updatedWorkspace": updated }))
            })
            .collect();
        if !payloads.is_empty() {
            return payloads;
        }
    }
    vec![snap.event_payload(event_name)]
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
        ManagerCommand::SwitchWorkspace { .. }
        | ManagerCommand::RecentWorkspace
        | ManagerCommand::ViewTag { .. }
        | ManagerCommand::ViewAllTags { .. }
        | ManagerCommand::ToggleViewTag { .. }
        | ManagerCommand::RecentTagView
        | ManagerCommand::TargetMonitor {
            action: crate::commands::MonitorAction::Focus,
            ..
        } => "workspace_activated",
        ManagerCommand::MoveWorkspace { .. }
        | ManagerCommand::SendToWorkspace { .. }
        | ManagerCommand::SetWindowTag { .. }
        | ManagerCommand::SetWindowAllTags
        | ManagerCommand::ToggleWindowTag { .. }
        | ManagerCommand::SendStepWorkspace { .. }
        | ManagerCommand::MoveAndFollow { .. }
        | ManagerCommand::TargetMonitor {
            action:
                crate::commands::MonitorAction::MoveAndFollow | crate::commands::MonitorAction::Send,
            ..
        }
        | ManagerCommand::DropOnWorkspace { .. }
        | ManagerCommand::MoveToSlot { .. }
        | ManagerCommand::SwapDirection { .. }
        | ManagerCommand::SwapMaster
        | ManagerCommand::CenterFloating
        | ManagerCommand::Column(ColumnChange::MoveFirst | ColumnChange::MoveLast)
        | ManagerCommand::MoveDirection { .. } => "focused_container_moved",
        ManagerCommand::TogglePause => "pause_changed",
        ManagerCommand::ToggleSplitAxis
        | ManagerCommand::ToggleMonocle
        | ManagerCommand::Layout(_)
        | ManagerCommand::Preselect(_)
        | ManagerCommand::CycleLayout { .. }
        | ManagerCommand::SetLayoutMode { .. } => "tiling_direction_changed",
        ManagerCommand::FocusDirection { .. }
        | ManagerCommand::FocusWindow { .. }
        | ManagerCommand::ToggleFocusFloating
        | ManagerCommand::CycleFloating { .. }
        | ManagerCommand::CycleFocus { .. }
        | ManagerCommand::FocusRecentWindow
        | ManagerCommand::Column(ColumnChange::FocusFirst | ColumnChange::FocusLast)
        | ManagerCommand::ScrollStrip { .. } => "focus_changed",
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
        || matches!(
            command,
            ManagerCommand::CycleStack { .. }
                | ManagerCommand::TogglePin
                | ManagerCommand::ToggleScratchpad { .. }
                | ManagerCommand::MoveToScratchpad
                | ManagerCommand::CycleScratchpad { .. }
                | ManagerCommand::BindScratchpad { .. }
                | ManagerCommand::ToggleSpecialWorkspace
                | ManagerCommand::MoveToSpecialWorkspace
        ))
        && (transition.focused_monitor_before != transition.focused_monitor_after
            || transition.focused_window_before != transition.focused_window_after)
    {
        extras[2] = Some("focus_changed");
    }
    (extras, event_name)
}

/// Appends `[swallow-diag]` records to `%LOCALAPPDATA%\MotionWM\motion.log` on a lazy bounded
/// background thread so diagnostics I/O never stalls animations or input on the session loop.
fn log_swallow_diag_async(line: String) {
    use std::io::Write;
    use std::sync::OnceLock;
    use std::sync::mpsc::{SyncSender, sync_channel};

    static LOG_TX: OnceLock<SyncSender<String>> = OnceLock::new();
    let tx = LOG_TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(64);
        let _ = std::thread::Builder::new()
            .name("motionwm-swallow-diag".to_owned())
            .spawn(move || {
                let Some(data) = std::env::var_os("LOCALAPPDATA") else {
                    return;
                };
                let path = std::path::PathBuf::from(data)
                    .join("MotionWM")
                    .join("motion.log");
                for entry in rx {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Ok(mut file) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                    {
                        let _ = writeln!(file, "{entry}");
                    }
                }
            });
        tx
    });
    let _ = tx.try_send(line);
}

#[cfg(test)]
mod tests {
    use super::{launch_scratchpad_with, tray_reload_result};
    use crate::ipc::{IpcError, TraySignalOutcome};

    #[test]
    fn tray_reload_result_maps_all_outcomes() {
        assert_eq!(tray_reload_result(Ok(TraySignalOutcome::Signaled)), Ok(()));
        assert!(
            tray_reload_result(Ok(TraySignalOutcome::NotRunning))
                .unwrap_err()
                .contains("no running MotionWM tray")
        );
        assert!(
            tray_reload_result(Ok(TraySignalOutcome::AccessDenied))
                .unwrap_err()
                .contains("administrator")
        );
        assert!(
            tray_reload_result(Err(IpcError::Io("boom".into())))
                .unwrap_err()
                .contains("boom")
        );
    }

    #[test]
    fn launch_scratchpad_with_propagates_spawn_failure_only() {
        assert_eq!(
            launch_scratchpad_with("term", None, |_, _| panic!("must not spawn")),
            Ok(false)
        );
        assert_eq!(
            launch_scratchpad_with(
                "term",
                Some(("wt.exe".into(), vec!["--new".into()])),
                |program, args| {
                    assert_eq!(program, "wt.exe");
                    assert_eq!(args, ["--new"]);
                    Ok(())
                },
            ),
            Ok(true)
        );
        let err = launch_scratchpad_with("term", Some(("missing.exe".into(), vec![])), |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            ))
        })
        .unwrap_err();
        assert!(err.contains("term") && err.contains("not found"), "{err}");
    }
}

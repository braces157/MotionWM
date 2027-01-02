use super::*;

pub(super) enum IpcCommand {
    Request {
        req: IpcRequest,
        reply: Sender<IpcResponse>,
    },
}

pub(super) struct PendingReload {
    pub(super) reply: Sender<IpcResponse>,
    pub(super) deadline_ms: u64,
    pub(super) targets: Vec<(HandleFingerprint, Rect)>,
}

impl PendingReload {
    pub(super) fn result(
        &self,
        now_ms: u64,
        mut frame: impl FnMut(HandleFingerprint) -> Option<Rect>,
    ) -> Option<IpcResponse> {
        if self.targets.iter().all(|&(fp, target)| {
            frame(fp).is_some_and(|bounds| Controller::<Win32Backend>::bounds_match(target, bounds))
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

pub(super) struct IpcDrainOutcome {
    pub(super) reset_previews: bool,
    pub(super) reloaded: bool,
    pub(super) reload_reply: Option<Sender<IpcResponse>>,
}

pub(super) fn display_keys(displays: &[DisplayInfo]) -> Vec<String> {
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

pub(super) fn effective_displays(
    raw: &[DisplayInfo],
    config: &MotionConfig,
    bar_insets: &[(i32, i32, i32, i32)],
) -> Vec<DisplayInfo> {
    let gaps = config.gap_config();
    raw.iter()
        .enumerate()
        .map(|(i, d)| {
            let (ml, mt, mr, mb) = gaps.reserved_px(d.dpi_x);
            let (bl, bt, br, bb) = bar_insets.get(i).copied().unwrap_or((0, 0, 0, 0));
            d.with_reserved_insets((ml.max(bl), mt.max(bt), mr.max(br), mb.max(bb)), gaps)
        })
        .collect()
}

#[cfg(test)]
pub(super) fn desktop_model(
    displays: &[DisplayInfo],
    config: &MotionConfig,
) -> Option<WorkspaceModel> {
    desktop_model_for(displays, config, &[])
}

pub(super) fn desktop_model_for(
    displays: &[DisplayInfo],
    config: &MotionConfig,
    bar_insets: &[(i32, i32, i32, i32)],
) -> Option<WorkspaceModel> {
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
    model.set_bar_insets(bar_insets);
    model.follow_config(None, config, false);
    Some(model)
}

pub(super) fn drain_requests(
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
        reset_previews |= resp.ok
            && !matches!(
                req,
                IpcRequest::Status
                    | IpcRequest::Explain { .. }
                    | IpcRequest::TogglePause
                    | IpcRequest::Query { .. }
                    | IpcRequest::Command { .. }
            );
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

/// Whether windows or workspaces have another place with the new configuration.
pub(super) fn changes_layout(old: &MotionConfig, new: &MotionConfig, displays: usize) -> bool {
    old.layout != new.layout
        || old.auto_layouts != new.auto_layouts
        || old.gaps != new.gaps
        || old.workspaces != new.workspaces
        || old.tag_rules != new.tag_rules
        || old.appearance != new.appearance
        || old.scratchpad != new.scratchpad
        || old.scratchpads != new.scratchpads
        // A rule can send an app to a workspace by its number.
        || (0..displays).any(|i| old.fixed_workspaces(i) != new.fixed_workspaces(i))
}

pub(super) fn reload_response(error: Option<ControllerError>) -> IpcResponse {
    match error {
        Some(err) => IpcResponse::err(format!(
            "Configuration loaded, but window placement failed. MotionWM will retry. {err}"
        )),
        None => IpcResponse::ok("reloaded configuration"),
    }
}

// Placement may finish several frames after binding installation.
fn confirm_reload(response: IpcResponse, keyboard: Result<(), &'static str>) -> IpcResponse {
    match keyboard {
        Err(err) => IpcResponse::err(err),
        Ok(()) => response,
    }
}

pub(super) fn reload_config(
    path: Option<&Path>,
    request: &IpcRequest,
) -> Result<PreparedConfig, String> {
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
    let (prepared, summary) =
        PreparedConfig::from_toml_str_with_base(&contents, active).map_err(|e| e.to_string())?;
    for warning in &summary.warnings {
        eprintln!("MotionWM config warning: {warning}");
    }
    Ok(prepared)
}

/// Looks at the animation switch of Windows. Returns whether that changes anything.
pub(super) fn follow_animation_switch(config: &mut Arc<MotionConfig>, animates: bool) -> bool {
    let still = config.motion.follow_windows && !animates;
    let changed = config.motion.windows_stands_still != still;
    if changed {
        Arc::make_mut(config).motion.windows_stands_still = still;
    }
    changed
}

/// Looks at the light/dark mode switch of Windows. Returns whether that changes anything.
pub(super) fn follow_windows_theme(config: &mut Arc<MotionConfig>, is_light: bool) -> bool {
    let changed = config.appearance.windows_light_theme != is_light;
    if changed {
        Arc::make_mut(config).appearance.windows_light_theme = is_light;
    }
    changed
}

pub(super) fn load_or_default_config(path: Option<&Path>) -> Result<PreparedConfig, String> {
    match path {
        Some(p) => PreparedConfig::load_file(p),
        None => PreparedConfig::new(MotionConfig::default()),
    }
    .map_err(|e| e.to_string())
}

pub(super) fn refreshed_model(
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

/// A bar that quits gives its room back edge by edge, with breaks shorter than this.
const BAR_LEAVES_MS: u64 = 700;
/// A bar that starts again has its room back within this time.
const BAR_RETURNS_MS: u64 = 4000;

/// No motion takes longer, and none starts after this one because of a key that stays down.
const LONGEST_MOTION_MS: u64 = 1000;

/// The graphics driver can need a while until it works again.
const LOST_DEVICE_MS: u64 = 500;
/// After that, another renderer stands in, and this many attempts follow. The first one comes
/// after a second, and every other one after twice the time.
const RENDERER_TRIES: u32 = 5;

/// Whether the displays are the same, and windows have at least the room they had.
fn only_gives_room(before: &[DisplayInfo], now: &[DisplayInfo]) -> bool {
    let gives = |(before, now): (&DisplayInfo, &DisplayInfo)| {
        let same = DisplayInfo {
            work_rect: now.work_rect,
            usable_rect_from_work_area: now.usable_rect_from_work_area,
            ..before.clone()
        };
        let kept = crate::timeline::intersect_rect(before.work_rect, now.work_rect);
        same == *now && kept == Some(before.work_rect)
    };
    before.len() == now.len() && before.iter().zip(now).all(gives)
}

impl DesktopState {
    /// The room of a bar is free from when it quits until it has started again, and Explorer
    /// takes the room of all bars away when it starts. All windows would jump into that room
    /// and back, several times. Returns until when they wait before they use it.
    pub(super) fn bar_returns_by(
        &mut self,
        displays: &[DisplayInfo],
        bar_left_ms: Option<u64>,
        now_ms: u64,
    ) -> Option<u64> {
        let free_ms = self.free_since_ms.take().unwrap_or(now_ms);
        let gone_ms = bar_left_ms.max(self.shell_changed_ms);
        let returns_ms = gone_ms.map_or(0, |ms| ms.saturating_add(BAR_RETURNS_MS));
        let until_ms = returns_ms
            .max(self.noticed_ms.saturating_add(BAR_LEAVES_MS))
            // A script can connect and leave every second, and is no bar.
            .min(free_ms.saturating_add(BAR_LEAVES_MS + BAR_RETURNS_MS));
        if now_ms >= until_ms
            || self.displays == displays
            || !only_gives_room(&self.displays, displays)
        {
            return None;
        }
        self.free_since_ms = Some(free_ms);
        Some(until_ms)
    }

    /// How long to wait before the renderer is tried again that the user wants. `None` if it
    /// `works`, or if it never has.
    pub(super) fn next_renderer_try(&mut self, works: bool) -> Option<u64> {
        if works {
            self.renderer_tries = RENDERER_TRIES;
            return None;
        }
        self.renderer_tries = self.renderer_tries.checked_sub(1)?;
        Some(1_000 << (RENDERER_TRIES - 1 - self.renderer_tries))
    }

    pub(super) fn supersede_reload(&mut self) {
        if let Some(previous) = self.pending_reload.take() {
            let _ = previous
                .reply
                .send(IpcResponse::err("Superseded by another reload."));
        }
    }

    pub(super) fn settle_reload(
        &mut self,
        now_ms: u64,
        frame: impl FnMut(HandleFingerprint) -> Option<Rect>,
        keyboard: impl FnOnce() -> Result<(), &'static str>,
    ) {
        if let Some(pending) = &self.pending_reload
            && let Some(result) = pending.result(now_ms, frame)
        {
            let _ = pending.reply.send(confirm_reload(result, keyboard()));
            self.pending_reload = None;
        }
    }

    pub(super) fn defer_reload(
        &mut self,
        reply: Sender<IpcResponse>,
        now_ms: u64,
        targets: Vec<(HandleFingerprint, Rect)>,
    ) {
        self.pending_reload = Some(PendingReload {
            reply,
            deadline_ms: now_ms.saturating_add(1200),
            targets,
        });
    }

    /// Whether to look at the displays now. A running motion ends first, or it would break off.
    pub(super) fn is_refresh_due(&self, now_ms: u64, model: &WorkspaceModel, moves: bool) -> bool {
        let waits_ms = if moves { LONGEST_MOTION_MS } else { 0 };
        self.refresh_at
            .is_some_and(|due| now_ms >= due.saturating_add(waits_ms))
            && !model.is_paused()
            && model.dragging_window().is_none()
    }

    pub(super) fn take_due_refresh(
        &mut self,
        now_ms: u64,
        model: &WorkspaceModel,
        moves: bool,
    ) -> bool {
        let is_due = self.is_refresh_due(now_ms, model, moves);
        if is_due {
            self.refresh_at = None;
        }
        is_due
    }

    fn retry(&mut self, now_ms: u64) {
        self.refresh_at = Some(now_ms.saturating_add(1000));
    }

    // install_desktop commits its model even when native placement fails.
    // Keep any earlier display notification on success.
    pub(super) fn install<B: PlatformBackend>(
        &mut self,
        controller: &mut Controller<B>,
        model: WorkspaceModel,
        motion: crate::config::MotionSection,
        now_ns: u64,
        focus: bool,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) -> Result<crate::model::ModelTransition, ControllerError> {
        let result = controller.install_desktop(model, motion, now_ns, focus, prepare);
        self.placement_pending = result.is_err();
        if self.placement_pending {
            self.retry(now_ns / 1_000_000);
        }
        result
    }
}

impl LiveSession {
    /// Explorer starts again after a crash, and some tools restart it. While it does, it can
    /// show windows of hidden workspaces.
    pub(super) fn follow_explorer(&mut self, shell: isize, now_ms: u64) {
        if self.desktop.shell != shell {
            self.desktop.shell = shell;
            self.desktop.shell_changed_ms = Some(now_ms);
        }
        if let Some(changed_ms) = self.desktop.shell_changed_ms {
            self.renderer.renew_wallpapers();
            // Without Explorer, no window can be hidden like that.
            if shell != 0 {
                self.controller.check_hidden(now_ms);
                if self.taskbar.is_hidden() {
                    self.taskbar.rehide_all();
                }
            }
            let until_ms = changed_ms.saturating_add(BAR_RETURNS_MS);
            if now_ms < until_ms {
                self.desktop.refresh_at = Some(until_ms);
            } else {
                self.desktop.shell_changed_ms = None;
            }
        }
    }

    /// Windows does not always tell when the graphics driver has started again.
    pub(super) fn follow_graphics_driver(&mut self, now_ms: u64) {
        if self.desktop.refresh_at.is_some() {
            return;
        }
        let wait_ms = if self.renderer.has_lost_device() {
            Some(LOST_DEVICE_MS)
        } else {
            let works = self.renderer.mode() == self.config.motion.effective_renderer();
            self.desktop.next_renderer_try(works)
        };
        self.desktop.refresh_at = wait_ms.map(|ms| now_ms.saturating_add(ms));
    }

    fn rebuild_renderer(&mut self) {
        self.renderer.rebuild(&self.desktop.displays, &self.config);
        if self.switcher.is_open() {
            self.render_switcher();
        }
        if self.renderer.mode() == self.config.motion.effective_renderer() {
            // If it stops again, it gets all of its tries.
            self.desktop.next_renderer_try(true);
        }
    }

    /// Measures visible top-level windows of connected external `trusted_clients`
    /// bars to reserve space automatically for non-AppBar bars (such as Zebar)
    /// without double-padding AppBars (such as Caelestia or docked Zebar).
    pub(super) fn bar_insets_for(
        &mut self,
        raw_displays: &[DisplayInfo],
    ) -> Vec<(i32, i32, i32, i32)> {
        let hosts = self
            .bars
            .server
            .as_ref()
            .map_or_else(Vec::new, CompatWsServer::connected_bar_hosts);
        if hosts.is_empty() {
            self.desktop.tracked_bar_hwnds.clear();
            return vec![(0, 0, 0, 0); raw_displays.len()];
        }
        let bar_windows = Win32Backend::visible_bar_windows_for_hosts(&hosts);
        self.desktop.tracked_bar_hwnds = bar_windows.iter().map(|&(hwnd, _)| hwnd).collect();
        let rects: Vec<Rect> = bar_windows.into_iter().map(|(_, rect)| rect).collect();
        raw_displays
            .iter()
            .map(|d| detect_bar_insets(d.work_rect, d.dpi_x, &rects))
            .collect()
    }

    pub(super) fn refresh_displays(&mut self, now_ns: u64) {
        let now_ms = now_ns / 1_000_000;
        let hosts = self
            .bars
            .server
            .as_ref()
            .map_or_else(Vec::new, CompatWsServer::connected_bar_hosts);
        if hosts != self.desktop.connected_bar_hosts {
            self.desktop.connected_bar_hosts = hosts;
            self.desktop.noticed_ms = now_ms;
            self.desktop.refresh_at = Some(now_ms);
        }
        self.follow_graphics_driver(now_ms);
        let moves = self.renderer.is_visible() || self.edge_drag.is_some();
        let model = self.controller.model();
        if !self.desktop.take_due_refresh(now_ms, model, moves) {
            return;
        }
        let Ok(report) = inspect_displays(self.config.gap_config()) else {
            self.desktop.retry(now_ms);
            return;
        };
        self.follow_explorer(Win32Backend::shell_window(), now_ms);
        self.follow_animations(Win32Backend::has_animations());
        self.follow_theme(Win32Backend::is_light_theme());
        self.follow_displays(report.displays, now_ns);
    }

    /// The user can switch the animations of Windows on and off at any time.
    pub(super) fn follow_animations(&mut self, animates: bool) {
        if follow_animation_switch(&mut self.config, animates) {
            self.controller.set_motion(self.config.motion);
            self.pacer.set_active(false);
            self.renderer
                .reconfigure_or_switch(&self.desktop.displays, &self.config);
            sync_visible_windows(self.controller.model(), &mut self.renderer);
        }
    }

    /// The user can switch Windows between light and dark mode at any time.
    pub(super) fn follow_theme(&mut self, is_light: bool) {
        if follow_windows_theme(&mut self.config, is_light) {
            if !self.config.appearance.hover_highlight_active() {
                self.focus.hover.clear();
                self.focus.hover_dirty = false;
            }
            let highlighted = self.focus.hover.highlighted(
                self.controller.model().focused_window(),
                self.config.appearance.hover_highlight_active(),
            );
            apply_all_decorations(
                &mut self.controller,
                &self.windows.by_hwnd,
                highlighted,
                &self.config,
            );
            self.refresh_launcher_border();
            self.renderer
                .reconfigure_or_switch(&self.desktop.displays, &self.config);
            sync_visible_windows(self.controller.model(), &mut self.renderer);
            if let Some(ws) = &self.bars.server {
                ws.set_appearance(&self.config.appearance);
                self.tell_bars("workspace_updated");
            }
            self.sync_border_overlays();
        }
    }

    /// Hides or restores the Windows taskbar and refreshes display work areas immediately.
    pub(super) fn set_taskbar_hidden(&mut self, hide: bool, now_ns: u64) -> Result<bool, String> {
        let changed = if hide {
            self.taskbar.hide(None)?
        } else {
            self.taskbar.restore()?
        };
        if !changed {
            return Ok(false);
        }
        let now_ms = now_ns / 1_000_000;
        self.desktop.taskbar_changed_until_ms = Some(now_ms.saturating_add(1500));
        if let Ok(report) = inspect_displays(self.config.gap_config()) {
            self.follow_displays(report.displays, now_ns);
        }
        self.desktop.refresh_at = Some(now_ms.saturating_add(150));
        Ok(true)
    }

    /// Brings the windows, the overlays and the bars in line with the displays.
    pub(super) fn follow_displays(&mut self, raw_displays: Vec<DisplayInfo>, now_ns: u64) {
        let now_ms = now_ns / 1_000_000;
        let bar_insets = self.bar_insets_for(&raw_displays);
        let displays = effective_displays(&raw_displays, &self.config, &bar_insets);
        let ignore_bar_wait = self
            .desktop
            .taskbar_changed_until_ms
            .is_some_and(|until| now_ms < until);
        if ignore_bar_wait {
            self.desktop.free_since_ms = None;
        } else {
            let bar_left = self.bars.server.as_ref().and_then(|s| s.last_client_left());
            let bar_left_ms =
                bar_left.map(|at| at.saturating_duration_since(self.origin).as_millis() as u64);
            let bar_returns = self.desktop.bar_returns_by(&displays, bar_left_ms, now_ms);
            if bar_returns.is_some() {
                self.desktop.refresh_at = bar_returns;
                return;
            }
        }
        let raw_work_rects: Vec<Rect> = raw_displays.iter().map(|d| d.work_rect).collect();
        if displays == self.desktop.displays && !self.desktop.placement_pending {
            self.controller
                .model_mut()
                .sync_work_area_inputs(&raw_work_rects, &bar_insets);
            if !self.renderer.is_current(&self.config) {
                self.stop_motion();
                self.rebuild_renderer();
                sync_visible_windows(self.controller.model(), &mut self.renderer);
            }
            return;
        }
        let Some(mut model) =
            desktop_model_for(&raw_displays, &self.config, &bar_insets).and_then(|next| {
                refreshed_model(
                    self.controller.model(),
                    &self.desktop.displays,
                    next,
                    &displays,
                    &mut self.desktop.disconnected,
                )
            })
        else {
            self.desktop.retry(now_ms);
            return;
        };
        model.sync_work_area_inputs(&raw_work_rects, &bar_insets);
        model.configure_profiles(
            &self.config,
            tabs_available(&self.config, self.bars.server.as_ref()),
        );
        self.let_go_of_edge();
        self.end_overview();
        self.cancel_jump();
        self.cancel_switcher();
        self.stop_motion();
        self.focus.pending = None;
        self.focus.launcher = None;
        self.focus.hover.clear();
        let changed_monitors: Vec<usize> = if self.desktop.displays.len() == displays.len() {
            displays
                .iter()
                .enumerate()
                .filter_map(|(i, d)| (self.desktop.displays[i] != *d).then_some(i))
                .collect()
        } else {
            (0..displays.len()).collect()
        };
        if self.desktop.displays != displays {
            self.desktop.displays = displays;
            self.rebuild_renderer();
        }
        let foreground = self.controller.backend().foreground_hwnd();
        let focus = foreground.is_some_and(|h| self.windows.by_hwnd.contains_key(&h));
        if let Err(err) = self.install(model, now_ns, focus) {
            eprintln!("Display placement failed: {err}");
        }
        let focused = self.controller.model().focused_window();
        apply_all_decorations(
            &mut self.controller,
            &self.windows.by_hwnd,
            focused,
            &self.config,
        );
        let current_fg = self.controller.backend().foreground_hwnd();
        self.set_last_foreground(current_fg);
        self.check_floats(now_ms);
        ensure_bars(
            &mut self.bars.child,
            self.controller.model(),
            &self.config,
            self.bars.server.as_ref(),
        );
        if !self.desktop.placement_pending
            && let Some(server) = &self.bars.server
        {
            let snap = build_bar_snapshot(self.controller.model(), &self.windows);
            let payloads: Vec<serde_json::Value> = if changed_monitors.is_empty() {
                vec![snap.event_payload("monitor_updated")]
            } else {
                changed_monitors
                    .iter()
                    .filter_map(|&idx| {
                        snap.monitor_json(idx)
                            .map(|m| json!({ "updatedMonitor": m }))
                    })
                    .collect()
            };
            server.update_snapshot(snap);
            for payload in payloads {
                server.publish_event("monitor_updated", payload);
            }
        }
    }

    /// Lets all windows glide to where the new configuration wants them.
    pub(super) fn follow_layout(
        &mut self,
        previous: &crate::config::LayoutSection,
        now_ns: u64,
    ) -> Result<(), ControllerError> {
        let tabs = tabs_available(&self.config, self.bars.server.as_ref());
        let mut next = self.controller.model().clone();
        next.follow_config(Some(previous), &self.config, tabs);
        let changed_monitors: Vec<usize> = self
            .desktop
            .displays
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                next.monitor_spec(i)
                    .is_some_and(|s| s.work_rect != d.work_rect)
                    .then_some(i)
            })
            .collect();
        if !changed_monitors.is_empty() {
            for (i, d) in self.desktop.displays.iter_mut().enumerate() {
                if let Some(spec) = next.monitor_spec(i) {
                    d.work_rect = spec.work_rect;
                    d.outer_gap_px = spec.outer_gap_px();
                    d.usable_rect_from_work_area = spec.usable_rect();
                }
            }
            self.rebuild_renderer();
            sync_visible_windows(&next, &mut self.renderer);
        }
        self.install(next, now_ns, false)?;
        if !changed_monitors.is_empty()
            && let Some(server) = &self.bars.server
        {
            let snap = build_bar_snapshot(self.controller.model(), &self.windows);
            let payloads: Vec<serde_json::Value> = changed_monitors
                .iter()
                .filter_map(|&idx| {
                    snap.monitor_json(idx)
                        .map(|m| json!({ "updatedMonitor": m }))
                })
                .collect();
            server.update_snapshot(snap);
            for payload in payloads {
                server.publish_event("monitor_updated", payload);
            }
        }
        Ok(())
    }

    pub(super) fn process_ipc(
        &mut self,
        ipc_rx: &Receiver<IpcCommand>,
        reload_requested: bool,
        kb_hook: &KeyboardHookGuard,
        now_ns: u64,
    ) -> bool {
        let now_ms = now_ns / 1_000_000;
        let previous_paused = self.controller.model().is_paused();
        let previous = Arc::clone(&self.config);
        let ipc_outcome = self.drain_ipc_requests(ipc_rx, reload_requested, kb_hook, now_ns);
        let reset_previews = ipc_outcome.reset_previews;
        if ipc_outcome.reloaded || previous_paused != self.controller.model().is_paused() {
            self.check_floats(now_ms);
        }

        if ipc_outcome.reloaded {
            self.controller
                .model_mut()
                .set_size_config(self.config.input.size_config());
            self.end_overview();
            self.cancel_jump();
            self.cancel_switcher();
            self.end_drags(now_ns);
            self.desktop.supersede_reload();
            if previous.layout.swallow_enabled && !self.config.layout.swallow_enabled {
                let _ = self.controller.unswallow_and_reveal(now_ms);
            }
            self.gesture_bindings = compile_gesture_binding_map(&self.config);
            if previous.gestures != self.config.gestures {
                if let Some(guard) = self.gestures_guard.take() {
                    guard.stop();
                }
                let wake = Arc::clone(&self.wake_fn);
                self.gestures_guard = crate::win32::gestures::TouchpadGestureGuard::start(
                    &self.config.gestures,
                    self.gesture_tx.clone(),
                    move || wake(),
                );
            }
            if previous.scratchpads != self.config.scratchpads {
                prune_pending_scratchpads(
                    &mut self.pending_scratchpads,
                    &previous.scratchpads,
                    &self.config.scratchpads,
                );
            }
            if previous.appearance.hide_taskbar != self.config.appearance.hide_taskbar
                && let Err(err) =
                    self.set_taskbar_hidden(self.config.appearance.hide_taskbar, now_ns)
            {
                eprintln!("MotionWM taskbar update failed: {err}");
            }
            if previous.appearance.hide_inactive_workspace_windows
                != self.config.appearance.hide_inactive_workspace_windows
            {
                self.controller.set_hide_inactive_workspace_windows(
                    self.config.appearance.hide_inactive_workspace_windows,
                );
                if !self.controller.model().is_paused() {
                    self.controller.sync_inactive_window_hiding(now_ms);
                }
            }
            if !self.config.appearance.hover_highlight_active() {
                self.focus.hover.clear();
                self.focus.hover_dirty = false;
            }
            let mut motion_updates = Vec::new();
            let ignored_hwnds: Vec<isize> = self
                .windows
                .by_hwnd
                .iter_mut()
                .filter_map(|(&hwnd, meta)| {
                    let id = meta.identity();
                    let decision = self.rules.decide(&id);
                    meta.float_options = decision.float_options();
                    meta.rule_effects = self.rules.effects(&id);
                    motion_updates.push((
                        meta.window_id,
                        meta.rule_effects.animation_style,
                        meta.rule_effects.no_anim,
                    ));
                    (decision.action == WindowRuleAction::Ignore).then_some(hwnd)
                })
                .collect();
            for (wid, anim_style, no_anim) in motion_updates {
                self.controller
                    .set_window_motion_override(wid, anim_style, no_anim);
            }
            for hwnd in ignored_hwnds {
                self.unmanage_window(hwnd, true, now_ns);
            }
            let highlighted = self.focus.hover.highlighted(
                self.controller.model().focused_window(),
                self.config.appearance.hover_highlight_active(),
            );
            apply_all_decorations(
                &mut self.controller,
                &self.windows.by_hwnd,
                highlighted,
                &self.config,
            );
            self.refresh_launcher_border();
        }

        let displays = self.controller.model().monitor_count();
        let layout_changed = ipc_outcome.reloaded
            && (self.desktop.placement_pending
                || changes_layout(&previous, &self.config, displays));
        if reset_previews
            || layout_changed
            || (self.renderer.is_visible()
                && !self.controller.has_active_previews()
                && !self.renderer.has_post_slide_hold())
        {
            self.stop_motion();
        }
        if previous.motion != self.config.motion
            || previous.appearance != self.config.appearance
            || previous.overview != self.config.overview
        {
            self.renderer
                .reconfigure_or_switch(&self.desktop.displays, &self.config);
            sync_visible_windows(self.controller.model(), &mut self.renderer);
        }
        if ipc_outcome.reloaded
            && let Some(ws) = &self.bars.server
        {
            ws.set_appearance(&self.config.appearance);
        }
        let mut placement_error = None;
        if layout_changed && let Err(err) = self.follow_layout(&previous.layout, now_ns) {
            eprintln!("Reload placement failed: {err}");
            placement_error = Some(err);
        }
        if let Some(reply) = ipc_outcome.reload_reply {
            if layout_changed && placement_error.is_none() {
                self.desktop
                    .defer_reload(reply, now_ms, self.controller.pending_bounds());
            } else {
                let _ = reply.send(confirm_reload(
                    reload_response(placement_error),
                    kb_hook.check_running(),
                ));
            }
        }
        if (ipc_outcome.reloaded || previous_paused != self.controller.model().is_paused())
            && let Some(ws) = &self.bars.server
        {
            ensure_bars(
                &mut self.bars.child,
                self.controller.model(),
                &self.config,
                Some(ws),
            );
            self.tell_bars("workspace_updated");
        }
        if ipc_outcome.reloaded || previous_paused != self.controller.model().is_paused() {
            self.sync_border_overlays();
        }

        reset_previews
    }

    fn drain_ipc_requests(
        &mut self,
        ipc_rx: &Receiver<IpcCommand>,
        reload_requested: bool,
        kb_hook: &KeyboardHookGuard,
        now_ns: u64,
    ) -> IpcDrainOutcome {
        drain_requests(ipc_rx, reload_requested, |req| match req {
            &IpcRequest::Explain { hwnd } => {
                let handle = hwnd.or_else(|| self.controller.backend().foreground_hwnd());
                let meta = handle
                    .and_then(|h| self.windows.by_hwnd.get(&h))
                    .filter(|m| self.controller.backend().is_window_valid(m.fingerprint));
                let identity = meta.map(ManagedMeta::identity).or_else(|| {
                    handle
                        .and_then(|h| self.controller.backend().inspect_window(h))
                        .map(|w| w.identity)
                });
                if let Some(id) = identity {
                    let (action, reason) = self.rules.explain(&id);
                    let placement = meta
                        .and_then(|m| self.controller.model().window(m.window_id))
                        .map_or_else(
                            || "unmanaged".to_owned(),
                            |w| {
                                format!(
                                    "monitor={} workspace={} mode={:?} stack={:?} minimum={:?}",
                                    w.monitor,
                                    w.workspace,
                                    w.mode,
                                    self.controller.model().stack_members(w.id),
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
                    "running (paused={}, gen={}, displays={}, managed={}, hidden={}, layout={}, workspace_keys_queued={}, workspace_keys_applied={}, {})",
                    self.controller.model().is_paused(),
                    self.controller.model().generation(),
                    self.controller.model().monitor_count(),
                    self.windows.by_hwnd.len(),
                    self.controller.recovery().hidden_count(),
                    active_layout(self.controller.model()).as_str(),
                    KeyboardHookGuard::workspace_keys_queued(),
                    self.activity.workspace_keys_applied,
                    self.renderer.status_detail()
                ),
                paused: Some(self.controller.model().is_paused()),
                generation: Some(self.controller.model().generation()),
                managed_windows: Some(self.windows.by_hwnd.len()),
                hidden_windows: Some(self.controller.recovery().hidden_count()),
                data: None,
            },
            IpcRequest::Query { target } => {
                let ((in_resize, _), ref custom_mode) = self.bars.binding_mode;
                let snapshot = bar_snapshot_for_mode(
                    self.controller.model(),
                    in_resize,
                    custom_mode.clone(),
                    &self.windows,
                );
                match crate::compat_ws::query_snapshot_json(
                    target,
                    &snapshot,
                    &self.config.appearance,
                ) {
                    Ok(value) => IpcResponse::ok_data(format!("query:{target}"), value),
                    Err(err) => IpcResponse::err(err),
                }
            }
            IpcRequest::Command { args } => {
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                let (subject, cmd_args) = match refs.as_slice() {
                    ["--id" | "--subject-container-id", id, rest @ ..] => (Some(*id), rest),
                    other => (None, other),
                };
                match crate::compat_ws::parse_compat_command(cmd_args) {
                    Some(cmd) => {
                        let wrapped = match subject {
                            Some(id) if cmd.targets_focused_container() => {
                                crate::compat_ws::CompatCommand::WithSubject {
                                    subject_id: id.to_owned(),
                                    command: Box::new(cmd),
                                }
                            }
                            _ => cmd,
                        };
                        match self.execute_compat_command(wrapped, now_ns) {
                            Ok(()) => IpcResponse::ok("ok"),
                            Err(err) => IpcResponse::err(err),
                        }
                    }
                    None => IpcResponse::err(format!("unsupported command '{}'", args.join(" "))),
                }
            }
            IpcRequest::TogglePause => {
                self.execute_and_animate(ManagerCommand::TogglePause, now_ns);
                IpcResponse::ok(format!("paused={}", self.controller.model().is_paused()))
            }
            IpcRequest::ToggleTaskbar => match self
                .set_taskbar_hidden(!self.taskbar.is_hidden(), now_ns)
            {
                Ok(_) => IpcResponse::ok(format!("taskbar_hidden={}", self.taskbar.is_hidden())),
                Err(err) => IpcResponse::err(err),
            },
            IpcRequest::Reload | IpcRequest::ReloadChecked { .. } => {
                match reload_config(self.config_path.as_deref(), req) {
                    Ok(new) if new.config.bar_compat != self.config.bar_compat => IpcResponse::err(
                        "bar access or listener changed. Restart MotionWM to apply this file.",
                    ),
                    Ok(mut new) => {
                        if let Err(err) = kb_hook.install_bindings(&new.config, new.bindings) {
                            return IpcResponse::err(err);
                        }
                        follow_animation_switch(&mut new.config, Win32Backend::has_animations());
                        follow_windows_theme(&mut new.config, Win32Backend::is_light_theme());
                        self.controller.set_motion(new.config.motion);
                        self.config = new.config;
                        self.rules = new.rules;

                        IpcResponse::ok("reloaded configuration")
                    }
                    Err(err) => IpcResponse::err(format!("reload rejected: {err}")),
                }
            }
            IpcRequest::Recover => {
                let taskbar_err = self.set_taskbar_hidden(false, now_ns).err();
                let rep = self.controller.recover_windows();
                if let Some(err) = taskbar_err {
                    IpcResponse::err(format!(
                        "recovered windows (restored={}, skipped_stale={}, failed={}), but {err}",
                        rep.restored, rep.skipped_stale, rep.failed
                    ))
                } else {
                    IpcResponse::ok(format!(
                        "recovered: restored={}, skipped_stale={}, failed={}",
                        rep.restored, rep.skipped_stale, rep.failed
                    ))
                }
            }
            IpcRequest::Stop => {
                self.shutdown_flag.store(true, Ordering::Release);
                IpcResponse::ok("stopping live MotionWM session")
            }
        })
    }
}

pub(super) fn spawn_ipc_server(
    ipc_tx: Sender<IpcCommand>,
    ipc_shutdown: Arc<AtomicBool>,
    ipc_wake: Arc<dyn Fn() + Send + Sync>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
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
        })
}

pub(super) fn window_identities(
    by_hwnd: &HashMap<isize, ManagedMeta>,
) -> HashMap<WindowId, Identity> {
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

pub(super) fn active_layout(model: &WorkspaceModel) -> crate::model::LayoutMode {
    let monitor = model.focused_monitor();
    model
        .active_workspace(monitor)
        .and_then(|ws| model.workspace_layout_mode(monitor, ws))
        .expect("active workspace")
}

pub(super) fn model_needs_bars(model: &WorkspaceModel, config: &MotionConfig) -> bool {
    config.appearance.stack_tabs && model.has_any_stack()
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
pub(super) fn tabs_available(config: &MotionConfig, server: Option<&CompatWsServer>) -> bool {
    config.appearance.stack_tabs && server.and_then(bars_executable).is_some()
}

pub(super) fn ensure_bars(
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

pub(super) fn build_bar_snapshot(
    model: &WorkspaceModel,
    windows: &WindowRegistry,
) -> BarStateSnapshot {
    let ((resize, _), name) = KeyboardHookGuard::mode_snapshot();
    bar_snapshot_for_mode(model, resize, name, windows)
}

pub(super) fn bar_snapshot_for_mode(
    model: &WorkspaceModel,
    in_resize_mode: bool,
    name: Option<String>,
    windows: &WindowRegistry,
) -> BarStateSnapshot {
    let mut snapshot = BarStateSnapshot::from_model(model, in_resize_mode, &|win_id| {
        windows.get(win_id).map(|m| m.bar_meta.clone())
    });
    snapshot.custom_mode = name;
    snapshot
}

impl Bars {
    pub(super) fn start(
        model: &WorkspaceModel,
        config: &MotionConfig,
        windows: &WindowRegistry,
        compat_tx: Sender<CompatCommand>,
        wake_fn: &Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        // Start GlazeWM-compatible WebSocket server for YASB / Caelestia / Zebar / custom bars.
        let initial_snap = build_bar_snapshot(model, windows);
        let bar_ws = if config.bar_compat.enabled {
            let ws_wake = Arc::clone(wake_fn);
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
            ensure_bars(&mut bars_child, model, config, Some(ws));
        }

        Self {
            server: bar_ws,
            child: bars_child,
            binding_mode: ((false, None), None),
        }
    }

    pub(super) fn stop(&mut self) {
        drop(self.server.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(super) fn prune_pending_scratchpads(
    pending: &mut Vec<(String, u64)>,
    previous: &[crate::config::ScratchpadRule],
    current: &[crate::config::ScratchpadRule],
) {
    pending.retain(|(name, _)| {
        let prev = previous.iter().find(|r| r.name.eq_ignore_ascii_case(name));
        let next = current.iter().find(|r| r.name.eq_ignore_ascii_case(name));
        matches!(
            (prev, next),
            (Some(p), Some(n))
                if p.launch == n.launch
                    && p.patterns == n.patterns
                    && p.process_equals == n.process_equals
                    && p.process_prefix == n.process_prefix
                    && p.process_contains == n.process_contains
                    && p.class_equals == n.class_equals
                    && p.class_prefix == n.class_prefix
                    && p.title_equals == n.title_equals
                    && p.title_contains == n.title_contains
        )
    });
}

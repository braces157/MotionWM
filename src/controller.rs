use std::collections::HashMap;
use std::fmt;

use crate::commands::{CommandDispatcher, ManagerCommand};
use crate::config::MotionSection;
use crate::lab::{LifecycleAction, PreviewLifecycle};
use crate::layout::{Rect, TilePlacement, Visibility, WindowId};
use crate::model::{HandleFingerprint, ModelError, ModelTransition, WindowMode, WorkspaceModel};
use crate::recovery::{RecoveryJournal, RecoveryReport};
use crate::timeline::{MotionTimeline, Pose, TrackTarget, TransitionKind};
use crate::win32::{PlatformBackend, PlatformError};

/// Normal settle delay (ms) before rechecking extended frame bounds (from docs/EXPERIMENTS.md).
pub const NORMAL_SETTLE_DELAY_MS: u64 = 250;

// Give the foreground client its first paint before resizing a cloaked sibling.
const HIDDEN_REFLOW_DELAY_MS: u64 = 500;

/// Faster settle delay (ms) after cross-monitor DPI transfers so WM_DPICHANGED
/// size drift is corrected early enough for slow Electron apps to finish
/// relayout before the transfer slide ends.
pub const TRANSFER_SETTLE_DELAY_MS: u64 = 40;

/// Follow-up check (ms) when the first transfer check ran before WM_DPICHANGED.
const TRANSFER_RECHECK_DELAY_MS: u64 = 75;

/// Prompt correction delay (ms) when `EVENT_OBJECT_LOCATIONCHANGE` fires during
/// an active cross-monitor transfer (`WM_DPICHANGED` resized the window).
const TRANSFER_LATE_RESIZE_DELAY_MS: u64 = 16;

/// Allowed error in each physical position and size component.
pub const SETTLE_TOLERANCE_PX: u32 = 2;

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum ControllerError {
    Model(ModelError),
    Platform(PlatformError),
    Journal(std::io::ErrorKind),
}

impl From<ModelError> for ControllerError {
    fn from(e: ModelError) -> Self {
        Self::Model(e)
    }
}

impl From<PlatformError> for ControllerError {
    fn from(e: PlatformError) -> Self {
        Self::Platform(e)
    }
}

impl fmt::Display for ControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(e) => write!(f, "model error: {e}"),
            Self::Platform(e) => write!(f, "platform error: {e}"),
            Self::Journal(e) => write!(f, "could not save recovery journal: {e}"),
        }
    }
}

impl std::error::Error for ControllerError {}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct SettleTarget {
    target_rect: Rect,
    float_origin: Option<(Rect, Rect)>,
    due_ms: u64,
    corrected_once: bool,
    transferred: bool,
    rechecked_transfer: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SettleAction {
    LayoutAdjusted {
        window: WindowId,
    },
    FloatAdjusted {
        window: WindowId,
    },
    Corrected {
        window: WindowId,
        target: Rect,
        observed: Rect,
    },
    RefusedSize {
        window: WindowId,
        observed: Rect,
    },
    SkippedAlreadyCorrected {
        window: WindowId,
    },
    SkippedHandleInvalid {
        window: WindowId,
    },
    SkippedMode {
        window: WindowId,
    },
    Matched {
        window: WindowId,
    },
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ExternalWindowEvent {
    StaleNotification {
        event_generation: u64,
        window: WindowId,
    },
    LateAppResize {
        window: WindowId,
    },
    Minimized {
        window: WindowId,
    },
    Destroyed {
        window: WindowId,
    },
    DisplayLost {
        monitor: usize,
    },
}

struct PreviewMotion {
    workspace_area: Option<Rect>,
    timeline: MotionTimeline,
    lifecycle: PreviewLifecycle,
}

impl PreviewMotion {
    fn new(workspace_area: Option<Rect>) -> Self {
        Self {
            workspace_area,
            timeline: MotionTimeline::with_capacity(32),
            lifecycle: PreviewLifecycle::new(),
        }
    }

    fn cancel(&mut self) {
        self.timeline.cancel();
        self.lifecycle.cancel();
    }
}

/// Coordinates previews, single final window placement, generation reconciliation,
/// bounded single-retry settle verification, and independent crash/stop recovery.
pub struct Controller<B: PlatformBackend> {
    model: WorkspaceModel,
    backend: B,
    // Slot zero spans the desktop for reflows and transfers. Slides use one slot per monitor.
    previews: Vec<PreviewMotion>,
    current: usize,
    recovery: RecoveryJournal,
    settle_queue: HashMap<WindowId, SettleTarget>,
    hidden_reflows: HashMap<(usize, u8), u64>,
    drag_start: Option<Rect>,
    last_command_generation: u64,
}

impl<B: PlatformBackend> Controller<B> {
    pub fn new(model: WorkspaceModel, backend: B, recovery: RecoveryJournal) -> Self {
        let previews = Self::previews_for(&model);
        Self {
            model,
            backend,
            previews,
            current: 0,
            recovery,
            settle_queue: HashMap::new(),
            hidden_reflows: HashMap::new(),
            drag_start: None,
            last_command_generation: 0,
        }
    }

    fn previews_for(model: &WorkspaceModel) -> Vec<PreviewMotion> {
        let mut previews = Vec::with_capacity(model.monitor_count() + 1);
        previews.push(PreviewMotion::new(None));
        for i in 0..model.monitor_count() {
            previews.push(PreviewMotion::new(Some(
                model.monitor_spec(i).unwrap().work_rect,
            )));
        }
        previews
    }
    pub fn model(&self) -> &WorkspaceModel {
        &self.model
    }

    pub fn model_mut(&mut self) -> &mut WorkspaceModel {
        &mut self.model
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn timeline(&self) -> &MotionTimeline {
        &self.previews[self.current].timeline
    }

    pub fn timeline_mut(&mut self) -> &mut MotionTimeline {
        &mut self.previews[self.current].timeline
    }

    pub fn set_motion(&mut self, motion: MotionSection) {
        for preview in &mut self.previews {
            preview.timeline.set_motion(motion);
            if !preview.timeline.is_active() {
                preview.lifecycle.cancel();
            }
        }
    }

    pub fn lifecycle(&self) -> &PreviewLifecycle {
        &self.previews[self.current].lifecycle
    }

    pub fn has_active_previews(&self) -> bool {
        self.previews
            .iter()
            .any(|preview| preview.lifecycle.is_visible())
    }

    #[cfg(windows)]
    pub(crate) fn pending_bounds(&self) -> Vec<(HandleFingerprint, Rect)> {
        self.settle_queue
            .iter()
            .filter_map(|(&id, target)| Some((self.model.window(id)?.handle?, target.target_rect)))
            .collect()
    }

    pub fn has_pending_settle(&self) -> bool {
        (!self.settle_queue.is_empty() || !self.hidden_reflows.is_empty())
            && !self.model.is_paused()
            && self.model.dragging_window().is_none()
    }

    /// Extends active preview watchdog deadlines whenever a deferred timeline
    /// launches after waiting for initial destination pixels.
    pub fn sync_preview_watchdogs(&mut self) {
        for preview in &mut self.previews {
            if preview.lifecycle.is_visible()
                && let Some(end_ms) = preview.timeline.scheduled_end_ms()
            {
                preview.lifecycle.extend_deadline(end_ms);
            }
        }
    }

    /// Each active preview samples the same compositor tick. None denotes a desktop reflow.
    pub fn for_each_preview(&mut self, mut render: impl FnMut(Option<Rect>, &mut MotionTimeline)) {
        for preview in &mut self.previews {
            if preview.lifecycle.is_visible() {
                render(preview.workspace_area, &mut preview.timeline);
                if let Some(end_ms) = preview.timeline.scheduled_end_ms() {
                    preview.lifecycle.extend_deadline(end_ms);
                }
                if !preview.timeline.is_active() {
                    preview
                        .lifecycle
                        .on_complete_callback(preview.lifecycle.generation());
                }
            }
        }
    }

    pub fn poll_watchdogs(&mut self, now_ms: u64, mut hide: impl FnMut(Option<Rect>)) {
        for preview in &mut self.previews {
            if let Some(end_ms) = preview.timeline.scheduled_end_ms() {
                preview.lifecycle.extend_deadline(end_ms);
            }
            if preview
                .timeline
                .is_before_deadline(now_ms.saturating_mul(1_000_000))
            {
                continue;
            }
            if matches!(
                preview.lifecycle.poll_watchdog(now_ms),
                LifecycleAction::ForceWatchdogKill { .. }
            ) {
                preview.timeline.cancel();
                hide(preview.workspace_area);
            }
        }
    }

    pub fn cancel_previews(&mut self) {
        self.cancel_preview(None);
    }

    pub fn cancel_preview(&mut self, workspace_area: Option<Rect>) {
        for preview in &mut self.previews {
            if workspace_area.is_none() || preview.workspace_area == workspace_area {
                preview.cancel();
            }
        }
    }

    fn remove_monitor_previews(&mut self, monitor: usize) {
        self.cancel_previews();
        self.hidden_reflows.clear();
        self.previews.remove(monitor + 1);
        self.current = 0;
    }

    fn remove_source(&mut self, window: WindowId) {
        for preview in &mut self.previews {
            preview.timeline.remove_source(window);
            preview.lifecycle.on_source_disappeared(u64::from(window.0));
        }
    }

    pub fn recovery(&self) -> &RecoveryJournal {
        &self.recovery
    }

    fn hidden_by_app(&self, fp: HandleFingerprint) -> bool {
        let owned_fallback_hide = self.recovery.contains(fp) && !self.backend.owns_shell_cloak(fp);
        if owned_fallback_hide {
            return false;
        }
        self.backend.is_window_hidden(fp.hwnd)
            || self.backend.cloak_state(fp.hwnd).is_some_and(|c| c.app)
    }

    /// Decide from current native state after a hide or cloak has settled.
    /// Foreign virtual-desktop cloaks and taskbar-minimized windows (which keep
    /// WS_VISIBLE) retain their workspace membership.
    pub fn should_unmanage_hidden(&self, fp: HandleFingerprint) -> bool {
        let foreign_shell_cloak = self
            .backend
            .cloak_state(fp.hwnd)
            .is_none_or(|c| c.shell && !self.backend.owns_shell_cloak(fp));
        self.hidden_by_app(fp) && !foreign_shell_cloak
    }

    /// Executes a manager-initiated command:
    /// 1. Computes authoritative transition with monotonic generation.
    /// 2. Prepares previews from old -> new rectangles BEFORE mutating real windows.
    /// 3. Applies real window bounds and cloaking ONCE (never resizing per animation frame).
    /// 4. Records every cloaked window in the independent recovery journal.
    /// 5. Enqueues bounded settle verification.
    pub fn execute_command(
        &mut self,
        command: ManagerCommand,
        now_ns: u64,
    ) -> Result<ModelTransition, ControllerError> {
        self.execute_with_preview(command, now_ns, |_, _| {})
    }

    /// The presenter binds the active timeline before any source is hidden or resized.
    pub fn execute_with_preview(
        &mut self,
        command: ManagerCommand,
        now_ns: u64,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget]),
    ) -> Result<ModelTransition, ControllerError> {
        self.execute_with_preview_meta(command, now_ns, |timeline, targets, _, _| {
            prepare(timeline, targets);
        })
    }

    /// Variant of [`Self::execute_with_preview`] exposing the classified [`TransitionKind`]
    /// and post-command focused window so the hybrid GPU compositor can align borders,
    /// z-order, and adaptive repaint budgets accurately before native placement runs.
    pub fn execute_with_preview_meta(
        &mut self,
        command: ManagerCommand,
        now_ns: u64,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) -> Result<ModelTransition, ControllerError> {
        let scroll = command.scroll_step(&self.model);
        let slide = command
            .workspace_switch(&self.model)
            .and_then(|(monitor, workspace)| {
                let old = self.model.active_workspace(monitor)?;
                Some((monitor, (i32::from(workspace) - i32::from(old)).signum()))
            })
            .or(scroll);
        let closing = match command {
            ManagerCommand::CloseWindow { window } => window
                .or_else(|| self.model.focused_window())
                .and_then(|id| self.model.window(id).copied()),
            _ => None,
        };
        let source_workspace = match command {
            ManagerCommand::SendToWorkspace { monitor, workspace } => {
                Some((monitor.unwrap_or(self.model.focused_monitor()), workspace))
            }
            ManagerCommand::RouteWindow {
                monitor, workspace, ..
            } => Some((monitor, workspace)),
            ManagerCommand::MoveAndFollow { window, .. } => window
                .or_else(|| self.model.focused_window())
                .and_then(|id| self.model.window(id))
                .map(|w| (w.monitor, w.workspace)),
            ManagerCommand::CloseWindow { .. } => closing.map(|w| (w.monitor, w.workspace)),
            ManagerCommand::MinimizeWindow { window } => {
                self.model.window(window).map(|w| (w.monitor, w.workspace))
            }
            ManagerCommand::ToggleMinimized => self
                .model
                .focused_window()
                .and_then(|id| self.model.window(id))
                .map(|w| (w.monitor, w.workspace)),
            _ => None,
        };
        let release = if matches!(
            command,
            ManagerCommand::EndUserDrag | ManagerCommand::DropTile { .. }
        ) {
            self.model.dragging_window().and_then(|id| {
                self.observed_placement(id, false)
                    .ok()
                    .map(|(_, frame)| (id, frame))
            })
        } else {
            None
        };
        let command = match command {
            ManagerCommand::DropTile { x, y }
                if !release.is_some_and(|(window, frame)| self.moved_tile(window, frame, x, y)) =>
            {
                ManagerCommand::EndUserDrag
            }
            _ => command,
        };
        let mut transition = CommandDispatcher::dispatch(&mut self.model, command, now_ns)?;
        if let ManagerCommand::OpenWindow { window, .. }
        | ManagerCommand::RouteWindow { window, .. } = command
            && let Some(w) = self.model.window(window)
            && w.mode == WindowMode::Tiling
            && let Some(fp) = w.handle
            && let Some(min) = self.backend.minimum_size(fp)
        {
            let _ = self.model.set_min_size(window, Some(min));
            self.model.collect_visible_placements(&mut transition.after);
        }
        self.last_command_generation = transition.generation;
        if self.model.dragging_window().is_none() {
            self.drag_start = None;
        }
        if let ManagerCommand::BeginUserDrag { window } = command
            && self.model.dragging_window() == Some(window)
        {
            self.drag_start = self
                .observed_placement(window, false)
                .ok()
                .map(|(_, frame)| frame);
            self.settle_queue.remove(&window);
            self.remove_source(window);
        }
        if let ManagerCommand::RemoveMonitor { monitor } = command
            && !self.model.is_paused()
        {
            self.remove_monitor_previews(monitor);
        }

        if let Some(closed) = closing
            && self.model.window(closed.id).is_none()
        {
            self.settle_queue.remove(&closed.id);
            self.remove_source(closed.id);
            if let Some(fp) = closed.handle
                && self.recovery.contains(fp)
                && (!self.backend.is_window_valid(fp)
                    || self.backend.set_cloaked(fp, false).is_ok())
            {
                self.recovery.record_visible(fp);
            }
        }
        if let ManagerCommand::MinimizeWindow { window } = command
            && let Some(fp) = self.model.window(window).and_then(|w| w.handle)
        {
            self.settle_queue.remove(&window);
            self.remove_source(window);
            if self.recovery.contains(fp)
                && self.backend.is_window_valid(fp)
                && self.backend.set_cloaked(fp, false).is_ok()
            {
                self.recovery.record_visible(fp);
            }
        }
        if let ManagerCommand::SetNativeFullscreen { window, active } = command {
            if active {
                self.settle_queue.remove(&window);
                self.remove_source(window);
            }
            self.previews[0].cancel();
            if let Some(area) = self
                .model
                .window(window)
                .and_then(|w| self.model.monitor_spec(w.monitor))
                .map(|s| s.work_rect)
            {
                self.cancel_preview(Some(area));
            }
        }
        if transition.reflow_suppressed_by_drag || self.model.is_paused() {
            return Ok(transition);
        }

        let now_ms = now_ns / 1_000_000;
        // A switch needs the single-window layout immediately. A move back
        // instead uses the new split and must never apply the old target.
        if let Some((monitor, _)) = slide
            && let Some(workspace) = self.model.active_workspace(monitor)
            && self.hidden_reflows.remove(&(monitor, workspace)).is_some()
        {
            self.place_background(monitor, workspace);
        }
        let kind = if slide.is_some() {
            TransitionKind::WorkspaceSwitch
        } else {
            classify_transition(command, &transition)
        };
        // Classify by assigned slots before replacing the dragged tile's
        // starting pose with the actual frame at mouse release.
        if let Some((window, frame)) = release
            && let Some(tile) = transition.before.iter_mut().find(|p| p.window == window)
        {
            tile.rect = frame;
        }
        // Windows decides the final size of a fixed dialog on a DPI change.
        // A preview at its old dimensions would wait for an impossible capture.
        let native_float = kind == TransitionKind::MonitorTransfer
            && transition
                .focused_window_after
                .and_then(|id| self.model.window(id))
                .is_some_and(|win| {
                    matches!(win.mode, WindowMode::Floating { .. })
                        && win
                            .handle
                            .is_some_and(|fp| self.backend.fixed_size(fp.hwnd))
                });
        let duration_ms = if native_float {
            0
        } else {
            self.timeline().duration_ms(
                kind,
                kind == TransitionKind::ReflowOrSwap && is_position_swap(&transition),
            )
        };
        // A stack switch replaces the occupant of a stationary slot. A captured
        // preview would show the hidden window at its old size and delay focus.
        let switching_member = kind == TransitionKind::ReflowOrSwap
            && transition
                .focused_window_after
                .is_some_and(|id| self.model.stack_members(id).is_some())
            && transition.before.len() == transition.after.len()
            && transition
                .before
                .iter()
                .zip(&transition.after)
                .all(|(a, b)| a.rect == b.rect && a.monitor == b.monitor)
            && !transition.visibility_changes.is_empty();
        let mut tracks = if switching_member {
            self.cancel_previews();
            Vec::new()
        } else if matches!(command, ManagerCommand::SetNativeFullscreen { .. }) {
            Vec::new()
        } else if duration_ms == 0 {
            // Focus-only events must not interrupt a running slide.
            if transition.before != transition.after || slide.is_some_and(|(_, dir)| dir != 0) {
                self.cancel_previews();
            }
            Vec::new()
        } else if let Some((monitor, direction)) = scroll {
            let area = self.model.monitor_spec(monitor).unwrap().work_rect;
            let tracks = column_tracks(&transition, monitor, direction, area);
            if tracks.iter().any(|t| {
                self.model
                    .window(t.window)
                    .and_then(|w| w.handle)
                    .and_then(|fp| self.backend.extended_frame_bounds(fp.hwnd))
                    .is_some_and(|r| {
                        r.width.abs_diff(t.end.rect.width) > 2
                            || r.height.abs_diff(t.end.rect.height) > 2
                    })
            }) {
                // An offscreen column still has its old size. Give it its real
                // bounds under the cloak instead of stretching the old frame.
                self.cancel_previews();
                Vec::new()
            } else {
                tracks
            }
        } else if let Some((monitor, direction)) = slide {
            let area = self
                .model
                .monitor_spec(monitor)
                .expect("validated workspace monitor")
                .work_rect;
            let mut tracks = workspace_tracks(
                &transition,
                monitor,
                direction * area.width,
                self.timeline().fades_workspaces(),
            );
            if direction != 0 {
                self.continue_slide(&mut tracks, monitor, area, direction * area.width, now_ns);
            }
            tracks
        } else {
            reflow_tracks(&transition, kind)
        };
        tracks.retain(|track| {
            !self
                .model
                .window(track.window)
                .and_then(|w| w.handle)
                .is_some_and(|fp| self.hidden_by_app(fp))
        });
        if !tracks.is_empty() {
            self.current = slide.map_or(0, |(monitor, _)| monitor + 1);
            if self.current == 0 {
                for slide in &mut self.previews[1..] {
                    slide.cancel();
                }
            } else {
                self.previews[0].cancel();
            }
            let preview = &mut self.previews[self.current];
            let source_ids: Vec<_> = tracks.iter().map(|t| u64::from(t.window.0)).collect();
            preview
                .timeline
                .start_timed(transition.generation, now_ns, kind, &tracks, duration_ms);
            let _ = preview
                .lifecycle
                .start_or_retarget(now_ms, duration_ms, &source_ids);
            prepare(
                &mut preview.timeline,
                &tracks,
                kind,
                transition.focused_window_after,
            );
            if !preview.timeline.is_active() {
                preview.lifecycle.cancel();
            }
        }

        // Native focus events, startup discovery and background reflows must not
        // promote a window. Only explicit navigation or focus-changing commands request OS focus.
        let moved_tile = matches!(command, ManagerCommand::DropTile { .. })
            && kind != TransitionKind::SmallAdjustment;
        let should_focus = moved_tile
            || matches!(command, ManagerCommand::RouteWindow { handle, .. } if self.backend.foreground_hwnd() == Some(handle.hwnd))
            || matches!(
                command,
                ManagerCommand::SwitchWorkspace { .. }
                    | ManagerCommand::MoveWorkspace { .. }
                    | ManagerCommand::RecentWorkspace
                    | ManagerCommand::SendToWorkspace { .. }
                    | ManagerCommand::CycleStack { .. }
                    | ManagerCommand::Stack(_)
                    | ManagerCommand::Unstack
                    | ManagerCommand::MoveAndFollow { .. }
                    | ManagerCommand::FocusDirection { .. }
                    | ManagerCommand::MoveDirection { .. }
                    | ManagerCommand::MoveToSlot { .. }
                    | ManagerCommand::SwapDirection { .. }
                    | ManagerCommand::ToggleFloating
                    | ManagerCommand::ToggleFullscreen
                    | ManagerCommand::ToggleMinimized
                    | ManagerCommand::FocusWindow { .. }
            )
            || (matches!(
                command,
                ManagerCommand::CloseWindow { .. } | ManagerCommand::MinimizeWindow { .. }
            ) && transition.focused_window_after != transition.focused_window_before);
        let placement = self.apply_placement(
            &transition,
            kind,
            now_ms,
            should_focus,
            matches!(
                command,
                ManagerCommand::SwitchWorkspace { .. }
                    | ManagerCommand::MoveWorkspace { .. }
                    | ManagerCommand::RecentWorkspace
                    | ManagerCommand::SendToWorkspace { .. }
                    | ManagerCommand::RouteWindow { .. }
            ),
        );
        if let Err(ControllerError::Journal(err)) = placement {
            return Err(ControllerError::Journal(err));
        }
        // Only defer a split-to-single move. A fast reversal can reuse both
        // original window sizes. Recompute the hidden placement when it is due.
        if let Some((bg_mon, bg_ws)) = source_workspace
            && self.model.active_workspace(bg_mon) != Some(bg_ws)
        {
            if kind == TransitionKind::MoveAndFollow
                && self.timeline().is_active()
                && tracks.len() == 1
                && (tracks[0].start.rect.width < tracks[0].end.rect.width
                    || tracks[0].start.rect.height < tracks[0].end.rect.height)
            {
                self.hidden_reflows.insert(
                    (bg_mon, bg_ws),
                    now_ms.saturating_add(HIDDEN_REFLOW_DELAY_MS),
                );
            } else {
                self.hidden_reflows.remove(&(bg_mon, bg_ws));
                self.place_background(bg_mon, bg_ws);
            }
        }
        if let ManagerCommand::RemoveMonitor { monitor } = command {
            let fallback_idx = if monitor == 0 { 0 } else { monitor - 1 };
            let open = self.model.open_workspace_count(fallback_idx) as u8;
            for ws in 1..=open {
                if self.model.active_workspace(fallback_idx) != Some(ws) {
                    self.place_background(fallback_idx, ws);
                }
            }
        }
        placement?;
        Ok(transition)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn install_desktop(
        &mut self,
        mut model: WorkspaceModel,
        motion: MotionSection,
        now_ns: u64,
        restore_focus: bool,
    ) -> Result<(), ControllerError> {
        let mut after = Vec::new();
        let minima: Vec<_> = model
            .all_windows()
            .filter(|w| w.mode == WindowMode::Tiling)
            .filter_map(|w| Some((w.id, self.backend.minimum_size(w.handle?))))
            .collect();
        for (id, min) in minima {
            let _ = model.set_min_size(id, min);
        }
        model.collect_visible_placements(&mut after);
        let mut changes = Vec::new();
        for win in model.all_windows() {
            if matches!(win.mode, WindowMode::Minimized { .. }) {
                continue;
            }
            let visible = after.iter().any(|p| p.window == win.id);
            let hidden = win.handle.is_some_and(|fp| self.recovery.contains(fp));
            if visible == hidden {
                changes.push(crate::layout::VisibilityChange {
                    window: win.id,
                    before: if hidden {
                        Visibility::Hidden
                    } else {
                        Visibility::Visible
                    },
                    after: if visible {
                        Visibility::Visible
                    } else {
                        Visibility::Hidden
                    },
                });
            }
        }
        let transition = ModelTransition {
            generation: model.bump_generation(),
            timestamp_ns: now_ns,
            focused_monitor_before: self.model.focused_monitor(),
            focused_monitor_after: model.focused_monitor(),
            focused_window_before: self.model.focused_window(),
            focused_window_after: model.focused_window(),
            before: Vec::new(),
            after,
            visibility_changes: changes,
            reflow_suppressed_by_drag: false,
        };
        self.cancel_previews();
        self.settle_queue.clear();
        self.hidden_reflows.clear();
        if model.dragging_window().is_none()
            || model.dragging_window() != self.model.dragging_window()
        {
            self.drag_start = None;
        }
        self.current = 0;
        self.previews = Self::previews_for(&model);
        self.model = model;
        self.set_motion(motion);
        self.last_command_generation = transition.generation;
        self.apply_placement(
            &transition,
            TransitionKind::WorkspaceSwitch,
            now_ns / 1_000_000,
            restore_focus,
            restore_focus,
        )?;
        for (id, target) in &mut self.settle_queue {
            if matches!(
                self.model.window(*id).map(|w| w.mode),
                Some(WindowMode::Floating { .. })
            ) {
                target.transferred = true;
            }
        }
        Ok(())
    }

    fn apply_placement(
        &mut self,
        transition: &ModelTransition,
        kind: TransitionKind,
        now_ms: u64,
        should_focus: bool,
        focus_desktop: bool,
    ) -> Result<(), ControllerError> {
        // Commit the entire outgoing set before touching any HWND. Never hold
        // the journal lock while calling into Explorer or a foreign window.
        let mut outgoing = Vec::new();
        for change in &transition.visibility_changes {
            if change.after == Visibility::Hidden
                && let Some(managed) = self.model.window(change.window)
                && !matches!(managed.mode, WindowMode::Minimized { .. })
                && let Some(fp) = managed.handle
                && self.backend.is_window_valid(fp)
                && !self.hidden_by_app(fp)
            {
                outgoing.push((change.window, fp));
            }
        }
        let added = self
            .recovery
            .record_hidden_batch(outgoing.iter().map(|&(_, fp)| fp))
            .map_err(|e| ControllerError::Journal(e.kind()))?;
        let mut released = Vec::new();
        let mut placement_error = None;

        // The preview is latched. Give returning windows their split bounds
        // while still cloaked to avoid painting the previous full layout first.
        let place_before_reveal = (kind == TransitionKind::MoveAndFollow
            && self.timeline().is_active())
            || (kind == TransitionKind::ReflowOrSwap && !outgoing.is_empty())
            || ((kind == TransitionKind::ReflowOrSwap
                || (kind == TransitionKind::WorkspaceSwitch
                    && transition
                        .focused_window_after
                        .and_then(|id| self.model.window(id))
                        .is_some_and(|w| {
                            self.model.workspace_layout_mode(w.monitor, w.workspace)
                                == Some(crate::model::LayoutMode::Scrolling)
                        })))
                && transition.visibility_changes.iter().any(|change| {
                    change.after == Visibility::Visible
                        && self
                            .model
                            .window(change.window)
                            .and_then(|w| w.handle)
                            .is_some_and(|fp| self.recovery.contains(fp))
                }));
        if place_before_reveal {
            let bounds_error =
                self.place_visible(&transition.before, &transition.after, kind, now_ms);
            placement_error = placement_error.or(bounds_error);
        }

        // Reveal incoming windows and switch OS focus BEFORE cloaking outgoing windows
        // so Windows never falls back foreground to an unrelated monitor.
        for change in &transition.visibility_changes {
            if change.after == Visibility::Visible
                && let Some(fp) = self.model.window(change.window).and_then(|w| w.handle)
                && self.backend.is_window_valid(fp)
                && !self.hidden_by_app(fp)
            {
                match self.backend.set_cloaked(fp, false) {
                    Ok(()) => released.push(fp),
                    Err(err) => {
                        placement_error.get_or_insert(err);
                    }
                }
            }
        }

        if should_focus {
            if let Some(fw) = transition.focused_window_after {
                if let Some(managed) = self.model.window(fw)
                    && let Some(fp) = managed.handle
                    && self.backend.foreground_hwnd() != Some(fp.hwnd)
                    && self.backend.is_window_valid(fp)
                    && let Err(err) = self.backend.focus_window(fp)
                {
                    // The workspace transition already happened. Keep preview and bar state in sync.
                    eprintln!("MotionWM focus request failed: {err}");
                }
            } else if focus_desktop {
                self.backend.focus_desktop();
            }
        }

        for (window, fp) in outgoing {
            if let Err(err) = self.backend.set_cloaked(fp, true) {
                if added.contains(&fp) {
                    released.push(fp);
                }
                placement_error.get_or_insert(err);
            }
            self.settle_queue.remove(&window);
        }
        self.recovery.record_visible_batch(&released);

        if !place_before_reveal {
            let bounds_error =
                self.place_visible(&transition.before, &transition.after, kind, now_ms);
            placement_error = placement_error.or(bounds_error);
        }

        match placement_error {
            Some(err) => Err(err.into()),
            None => Ok(()),
        }
    }

    fn place_visible(
        &mut self,
        before: &[TilePlacement],
        after: &[TilePlacement],
        kind: TransitionKind,
        now_ms: u64,
    ) -> Option<PlatformError> {
        let mut first_error = None;
        for after_p in after {
            self.hidden_reflows
                .remove(&(after_p.monitor, after_p.workspace));
            if self.model.dragging_window() == Some(after_p.window) {
                continue;
            }
            let before_p = before.iter().find(|b| b.window == after_p.window);
            let transferred = before_p.is_some_and(|b| b.monitor != after_p.monitor);
            let bounds_changed = transferred || before_p.is_none_or(|b| b.rect != after_p.rect);

            if !bounds_changed {
                continue;
            }
            if let Some(managed) = self.model.window(after_p.window)
                && !matches!(managed.mode, WindowMode::NativeFullscreen { .. })
                && let Some(fp) = managed.handle
            {
                if !self.backend.is_window_valid(fp) || self.hidden_by_app(fp) {
                    continue;
                }
                // A freshly revealed window may already occupy its slot. A
                // pending asynchronous correction still needs superseding.
                if before_p.is_none()
                    && matches!(
                        kind,
                        TransitionKind::WorkspaceSwitch
                            | TransitionKind::MoveAndFollow
                            | TransitionKind::ReflowOrSwap
                    )
                    && !self.settle_queue.contains_key(&after_p.window)
                    && self.backend.extended_frame_bounds(fp.hwnd) == Some(after_p.rect)
                {
                    continue;
                }
                let floating = matches!(managed.mode, WindowMode::Floating { .. });
                let float_origin = before_p
                    .filter(|_| transferred && floating && self.backend.fixed_size(fp.hwnd))
                    .and_then(|p| {
                        self.model
                            .monitor_usable_rect(p.monitor)
                            .map(|area| (area, p.rect))
                    });
                let placement = if floating && transferred {
                    self.backend.set_float_bounds(fp, after_p.rect)
                } else {
                    self.backend.set_bounds(fp, after_p.rect)
                };
                if let Err(err) = placement {
                    first_error.get_or_insert(err);
                }
                let delay = if transferred {
                    TRANSFER_SETTLE_DELAY_MS
                } else {
                    NORMAL_SETTLE_DELAY_MS
                };
                self.settle_queue.insert(
                    after_p.window,
                    SettleTarget {
                        target_rect: after_p.rect,
                        float_origin,
                        due_ms: now_ms.saturating_add(delay),
                        corrected_once: false,
                        transferred,
                        rechecked_transfer: false,
                    },
                );
            }
        }
        first_error
    }

    fn place_background(&mut self, bg_mon: usize, bg_ws: u8) {
        let mut bg_placements = Vec::new();
        self.model
            .collect_workspace_placements(bg_mon, bg_ws, &mut bg_placements);
        for p in &bg_placements {
            if self.model.dragging_window() == Some(p.window) {
                continue;
            }
            if let Some(managed) = self.model.window(p.window)
                && matches!(managed.mode, WindowMode::Tiling)
                && let Some(fp) = managed.handle
                && self.backend.is_window_valid(fp)
                && !self.hidden_by_app(fp)
                && !self.backend.is_window_minimized(fp.hwnd)
                && !self.backend.is_window_maximized(fp.hwnd)
                && self.backend.extended_frame_bounds(fp.hwnd) != Some(p.rect)
            {
                let _ = self.backend.set_bounds(fp, p.rect);
            }
        }
    }

    // During A -> B -> C, B has not yet reached its resting position.
    // Move the whole strip together so A does not vanish and B and C stay adjacent.
    fn continue_slide(
        &self,
        tracks: &mut Vec<TrackTarget>,
        monitor: usize,
        area: Rect,
        offset: i32,
        now_ns: u64,
    ) {
        let timeline = &self.previews[monitor + 1].timeline;
        let mut previous = timeline
            .interrupted_slide(now_ns)
            .filter(|(id, _, _)| self.model.window(*id).is_some_and(|w| w.monitor == monitor));
        let Some((_, pose, end)) = previous.next() else {
            return;
        };
        let residual = pose.rect.x - end.rect.x;
        let continuing = !timeline.fades_workspaces() && residual.signum() == offset.signum();
        if continuing {
            for track in tracks.iter_mut() {
                track.start = track.start.shifted(residual, 0);
            }
        }
        for (window, start, previous_end) in timeline.interrupted_slide(now_ns) {
            if self
                .model
                .window(window)
                .is_some_and(|w| w.monitor == monitor)
                && crate::timeline::intersect_rect(start.rect, area).is_some()
                && !tracks.iter().any(|t| t.window == window)
            {
                tracks.push(TrackTarget {
                    window,
                    start,
                    end: if continuing {
                        start.shifted(-offset - residual, 0)
                    } else {
                        // Reversing toward a different workspace must not drop
                        // the trailing edge of the previous slide in one frame.
                        Pose::new(previous_end.rect, 0)
                    },
                    native_scale: false,
                });
            }
        }
    }

    /// Reconciles asynchronous OS/window events against the latest generation.
    pub fn handle_external_event(&mut self, event: ExternalWindowEvent, now_ms: u64) {
        match event {
            ExternalWindowEvent::StaleNotification {
                event_generation, ..
            } => {
                // Obsolete notifications never trigger reflows or dismiss newer previews.
                let _ = event_generation < self.last_command_generation;
            }
            ExternalWindowEvent::LateAppResize { window } => {
                if self.model.is_paused()
                    || self.model.dragging_window() == Some(window)
                    || matches!(
                        self.model.window(window).map(|w| w.mode),
                        Some(WindowMode::NativeFullscreen { .. })
                    )
                {
                    return;
                }
                let mut visible = Vec::new();
                self.model.collect_visible_placements(&mut visible);
                if let Some(p) = visible.into_iter().find(|p| p.window == window) {
                    self.settle_queue
                        .entry(window)
                        .and_modify(|e| {
                            if e.target_rect != p.rect {
                                e.target_rect = p.rect;
                                e.corrected_once = false;
                            }
                            let delay = if e.transferred && !e.corrected_once {
                                TRANSFER_LATE_RESIZE_DELAY_MS
                            } else {
                                NORMAL_SETTLE_DELAY_MS
                            };
                            e.due_ms = e.due_ms.min(now_ms.saturating_add(delay));
                        })
                        .or_insert(SettleTarget {
                            target_rect: p.rect,
                            float_origin: None,
                            due_ms: now_ms.saturating_add(NORMAL_SETTLE_DELAY_MS),
                            corrected_once: false,
                            transferred: false,
                            rechecked_transfer: false,
                        });
                }
            }
            ExternalWindowEvent::Minimized { window } => {
                self.settle_queue.remove(&window);
                self.remove_source(window);
            }
            ExternalWindowEvent::Destroyed { window } => {
                let _ = self.execute_command(
                    ManagerCommand::CloseWindow {
                        window: Some(window),
                    },
                    now_ms.saturating_mul(1_000_000),
                );
            }
            ExternalWindowEvent::DisplayLost { monitor } => {
                if self.model.remove_monitor(monitor).is_ok() {
                    self.remove_monitor_previews(monitor);
                }
            }
        }
    }

    fn moved_tile(&self, window: WindowId, frame: Rect, x: i32, y: i32) -> bool {
        let Some(start) = self.drag_start else {
            return false;
        };
        if (start.x == frame.x && start.y == frame.y) || self.model.is_paused() {
            return false;
        }
        let same_size = |width: i32, height: i32| {
            frame.width.abs_diff(width) <= SETTLE_TOLERANCE_PX
                && frame.height.abs_diff(height) <= SETTLE_TOLERANCE_PX
        };
        if same_size(start.width, start.height) {
            return true;
        }
        // Per-monitor-aware apps can resize on WM_DPICHANGED during a pure move.
        let Some(source) = self
            .model
            .window(window)
            .and_then(|w| self.model.monitor_spec(w.monitor))
        else {
            return false;
        };
        let dest = (0..self.model.monitor_count())
            .filter_map(|i| self.model.monitor_spec(i))
            .find(|spec| {
                let r = spec.monitor_rect;
                x >= r.left() && x < r.right() && y >= r.top() && y < r.bottom()
            });
        dest.is_some_and(|dest| {
            let scale = |n: i32| (n as f64 * dest.dpi as f64 / source.dpi as f64).round() as i32;
            source.dpi != dest.dpi && same_size(scale(start.width), scale(start.height))
        })
    }

    pub(crate) fn bounds_match(target: Rect, observed: Rect) -> bool {
        target.x.abs_diff(observed.x) <= SETTLE_TOLERANCE_PX
            && target.y.abs_diff(observed.y) <= SETTLE_TOLERANCE_PX
            && target.width.abs_diff(observed.width) <= SETTLE_TOLERANCE_PX
            && target.height.abs_diff(observed.height) <= SETTLE_TOLERANCE_PX
    }

    fn observed_placement(
        &self,
        window: WindowId,
        transfer: bool,
    ) -> Result<(HandleFingerprint, Rect), SettleAction> {
        let invalid = SettleAction::SkippedHandleInvalid { window };
        let managed = self.model.window(window).ok_or(invalid)?;
        let fp = managed.handle.ok_or(invalid)?;
        if !self.backend.is_window_valid(fp) {
            return Err(invalid);
        }
        let eligible = matches!(managed.mode, WindowMode::Tiling)
            || (transfer && matches!(managed.mode, WindowMode::Floating { .. }));
        if !eligible
            || self.model.active_workspace(managed.monitor) != Some(managed.workspace)
            || self.recovery.contains(fp)
            || self.backend.is_window_hidden(fp.hwnd)
            || !self.backend.is_uncloaked(fp.hwnd)
            || self.backend.is_window_minimized(fp.hwnd)
            || self.backend.is_window_maximized(fp.hwnd)
        {
            return Err(SettleAction::SkippedMode { window });
        }
        let frame = self
            .backend
            .extended_frame_bounds(fp.hwnd)
            .filter(|frame| !frame.is_empty())
            .ok_or(invalid)?;
        Ok((fp, frame))
    }

    fn refresh_transfer_minimum(
        &mut self,
        id: WindowId,
        fp: HandleFingerprint,
        now_ms: u64,
    ) -> bool {
        let Some(win) = self
            .model
            .window(id)
            .copied()
            .filter(|w| w.mode == WindowMode::Tiling)
        else {
            return false;
        };
        let minimum = self.backend.minimum_size(fp);
        if minimum == win.min_size {
            return false;
        }
        let mut before = Vec::new();
        self.model
            .collect_workspace_placements(win.monitor, win.workspace, &mut before);
        if self.model.set_min_size(id, minimum).is_err() {
            return false;
        }
        let mut after = Vec::new();
        self.model
            .collect_workspace_placements(win.monitor, win.workspace, &mut after);
        if before == after {
            return false;
        }
        let pending_transfers: Vec<_> = after
            .iter()
            .filter(|p| {
                self.settle_queue
                    .get(&p.window)
                    .is_some_and(|s| s.transferred)
            })
            .map(|p| p.window)
            .collect();
        let _ = self.place_visible(&before, &after, TransitionKind::ReflowOrSwap, now_ms);
        for sibling in pending_transfers {
            if let Some(s) = self.settle_queue.get_mut(&sibling) {
                s.transferred = true;
            }
        }
        before.iter().find(|p| p.window == id) != after.iter().find(|p| p.window == id)
    }

    /// Runs bounded settle verification after placement/transfer settles.
    /// Allows at most ONE correction per unchanged target (never causes a redraw loop).
    pub fn poll_settle_checks(&mut self, now_ms: u64) -> Vec<SettleAction> {
        if self.model.is_paused() || self.model.dragging_window().is_some() {
            return Vec::new();
        }

        let ready: Vec<_> = self
            .hidden_reflows
            .extract_if(|_, due| now_ms >= *due)
            .map(|(workspace, _)| workspace)
            .collect();
        for (monitor, workspace) in ready {
            if self.model.active_workspace(monitor) != Some(workspace) {
                self.place_background(monitor, workspace);
            }
        }
        let due_ids: Vec<WindowId> = self
            .settle_queue
            .iter()
            .filter(|&(_, s)| now_ms >= s.due_ms)
            .map(|(&id, _)| id)
            .collect();

        let mut actions = Vec::with_capacity(due_ids.len());

        for id in due_ids {
            if self
                .settle_queue
                .get(&id)
                .is_some_and(|s| s.due_ms > now_ms)
            {
                continue;
            }
            let Some(mut entry) = self.settle_queue.remove(&id) else {
                continue;
            };
            let (fp, observed) = match self.observed_placement(id, entry.transferred) {
                Ok(observation) => observation,
                Err(skipped) => {
                    actions.push(skipped);
                    continue;
                }
            };
            let target = entry.target_rect;
            if entry.transferred
                && target.overlaps(observed)
                && self.refresh_transfer_minimum(id, fp, now_ms)
            {
                actions.push(SettleAction::LayoutAdjusted { window: id });
                continue;
            }
            // With SWP_ASYNCWINDOWPOS the first observation can still be on
            // the old display. Its frame padding belongs to the old DPI.
            // Wait one more frame before spending the single correction.
            if entry.transferred
                && !entry.corrected_once
                && !entry.rechecked_transfer
                && !target.overlaps(observed)
            {
                entry.rechecked_transfer = true;
                entry.due_ms = now_ms.saturating_add(TRANSFER_LATE_RESIZE_DELAY_MS);
                self.settle_queue.insert(id, entry);
                continue;
            }
            if let Some((area, original)) = entry.float_origin
                && let Some(dest) = self
                    .model
                    .window(id)
                    .and_then(|w| self.model.monitor_usable_rect(w.monitor))
                && observed.overlaps(dest)
            {
                entry.target_rect = crate::model::float_destination(area, dest, original, observed);
                if entry.target_rect != target
                    && self.model.accept_float_bounds(id, entry.target_rect)
                {
                    actions.push(SettleAction::FloatAdjusted { window: id });
                }
            }
            let target = entry.target_rect;
            if Self::bounds_match(target, observed) {
                if entry.transferred && !entry.corrected_once && !entry.rechecked_transfer {
                    entry.rechecked_transfer = true;
                    entry.due_ms = now_ms.saturating_add(TRANSFER_RECHECK_DELAY_MS);
                    self.settle_queue.insert(id, entry);
                }
                actions.push(SettleAction::Matched { window: id });
                continue;
            }

            if entry.corrected_once {
                // Some fixed-size windows enforce their own size after WM_DPICHANGED.
                // Remember the actual frame without requesting another resize.
                if entry.transferred && self.model.accept_float_bounds(id, observed) {
                    actions.push(SettleAction::FloatAdjusted { window: id });
                    continue;
                }
                // A late move alone is not a refusal. Require an oversized frame
                // on the target screen after the bounded retry.
                if observed.overlaps(target)
                    && (observed.width > target.width + 16 || observed.height > target.height + 16)
                    && self
                        .model
                        .window(id)
                        .is_some_and(|w| w.mode == WindowMode::Tiling && w.min_size.is_some())
                {
                    actions.push(SettleAction::RefusedSize {
                        window: id,
                        observed,
                    });
                    continue;
                }
                actions.push(SettleAction::SkippedAlreadyCorrected { window: id });
                continue;
            }

            // Bounded single retry: apply final bounds once and mark `corrected_once = true`.
            let result = if entry.transferred
                && matches!(
                    self.model.window(id).map(|w| w.mode),
                    Some(WindowMode::Floating { .. })
                ) {
                self.backend.set_float_bounds(fp, entry.target_rect)
            } else {
                self.backend.set_bounds(fp, entry.target_rect)
            };
            if result.is_ok() {
                entry.corrected_once = true;
                entry.due_ms = now_ms.saturating_add(NORMAL_SETTLE_DELAY_MS);
                self.settle_queue.insert(id, entry);
                actions.push(SettleAction::Corrected {
                    window: id,
                    target: entry.target_rect,
                    observed,
                });
            }
        }

        actions
    }

    /// Emergency stop & recovery: releases all previews and uncloaks every hidden window.
    /// Idempotent when invoked repeatedly.
    pub fn emergency_stop_and_restore(&mut self) -> RecoveryReport {
        for preview in &mut self.previews {
            preview.lifecycle.shutdown();
        }
        self.recover_windows()
    }

    /// A live IPC recovery must leave the next preview able to start.
    pub fn recover_windows(&mut self) -> RecoveryReport {
        self.cancel_previews();
        self.settle_queue.clear();
        self.hidden_reflows.clear();
        self.recovery.restore_all(&mut self.backend)
    }
}

// Each shared column appears once. Move the two edge columns past the
// monitor clip so nothing can spill onto a second display.
fn column_tracks(
    t: &ModelTransition,
    monitor: usize,
    direction: i32,
    area: Rect,
) -> Vec<TrackTarget> {
    let outside = |r: Rect, side: i32| {
        let dx = if side > 0 {
            area.right() - r.left()
        } else {
            area.left() - r.right()
        };
        Pose::opaque(r).shifted(dx, 0)
    };
    let mut tracks = Vec::new();
    for p in t.before.iter().filter(|p| p.monitor == monitor) {
        let end = t
            .after
            .iter()
            .find(|q| q.window == p.window)
            .map_or_else(|| outside(p.rect, -direction), |q| Pose::opaque(q.rect));
        tracks.push(TrackTarget {
            window: p.window,
            start: Pose::opaque(p.rect),
            end,
            native_scale: false,
        });
    }
    for p in t
        .after
        .iter()
        .filter(|p| p.monitor == monitor && !t.before.iter().any(|q| q.window == p.window))
    {
        tracks.push(TrackTarget {
            window: p.window,
            start: outside(p.rect, direction),
            end: Pose::opaque(p.rect),
            native_scale: false,
        });
    }
    tracks
}

fn workspace_tracks(
    transition: &ModelTransition,
    monitor: usize,
    offset: i32,
    fade: bool,
) -> Vec<TrackTarget> {
    if offset == 0 {
        return Vec::new();
    }
    let mut tracks = Vec::new();
    for (tiles, from, to) in [
        (&transition.before, 0, -offset),
        (&transition.after, offset, 0),
    ] {
        for tile in tiles.iter().filter(|p| p.monitor == monitor) {
            let base = Pose::opaque(tile.rect);
            let pose = |shift| {
                if fade && shift != 0 {
                    Pose::new(tile.rect, 0)
                } else {
                    base.shifted(shift, 0)
                }
            };
            tracks.push(TrackTarget {
                window: tile.window,
                start: pose(from),
                end: pose(to),
                native_scale: false,
            });
        }
    }
    tracks
}

// Preserve the full repaint budget if even one tile changes size. Splitting
// an odd number of pixels can shift a column boundary by one physical pixel.
fn is_position_swap(t: &ModelTransition) -> bool {
    if !t.visibility_changes.is_empty() || t.before.len() != t.after.len() {
        return false;
    }
    let mut moving = 0;
    for to in &t.after {
        let Some(from) = t.before.iter().find(|p| p.window == to.window) else {
            return false;
        };
        if from.monitor != to.monitor
            || from.workspace != to.workspace
            || from.rect.width.abs_diff(to.rect.width) > 1
            || from.rect.height.abs_diff(to.rect.height) > 1
        {
            return false;
        }
        moving += usize::from(from.rect.x != to.rect.x || from.rect.y != to.rect.y);
    }
    moving >= 2
}

fn reflow_tracks(transition: &ModelTransition, kind: TransitionKind) -> Vec<TrackTarget> {
    let mut changed = Vec::new();
    for tile in &transition.after {
        if !transition.before.contains(tile) && !changed.contains(&tile.monitor) {
            changed.push(tile.monitor);
        }
    }
    let mut tracks: Vec<_> = transition
        .after
        .iter()
        .filter(|p| changed.contains(&p.monitor))
        .map(|after| {
            let end = Pose::opaque(after.rect);
            let start = match transition.before.iter().find(|b| b.window == after.window) {
                Some(before) => Pose::opaque(before.rect),
                None if kind == TransitionKind::Open => Pose::enter_popin(after.rect),
                None => end,
            };
            TrackTarget {
                window: after.window,
                start,
                end,
                // Existing apps reflow at native text size. A newly opened
                // app keeps its intentional pop-in scale.
                native_scale: kind.uses_native_scale_crop()
                    || (start.alpha == 255
                        && (start.rect.width != end.rect.width
                            || start.rect.height != end.rect.height)),
            }
        })
        .collect();
    // The presenter draws back to front. Keep the active tile above its
    // neighbors while they cross, regardless of its destination slot.
    if kind == TransitionKind::ReflowOrSwap
        && let Some(index) = tracks
            .iter()
            .position(|t| Some(t.window) == transition.focused_window_after)
    {
        tracks[index..].rotate_left(1);
    }
    tracks
}

fn classify_transition(command: ManagerCommand, transition: &ModelTransition) -> TransitionKind {
    match command {
        ManagerCommand::DropTile { .. } if transition.before == transition.after => {
            TransitionKind::SmallAdjustment
        }
        ManagerCommand::DropTile { .. }
            if transition.after.iter().any(|a| {
                transition
                    .before
                    .iter()
                    .any(|b| a.window == b.window && a.monitor != b.monitor)
            }) =>
        {
            TransitionKind::MonitorTransfer
        }
        ManagerCommand::MoveWorkspace { .. }
        | ManagerCommand::MoveAndFollow { .. }
        | ManagerCommand::SwapDirection { .. }
        | ManagerCommand::MoveDirection { .. }
            if transition.focused_monitor_before != transition.focused_monitor_after =>
        {
            TransitionKind::MonitorTransfer
        }
        ManagerCommand::MoveAndFollow { .. } => TransitionKind::MoveAndFollow,
        ManagerCommand::OpenWindow { .. } => TransitionKind::Open,
        ManagerCommand::Resize { .. } | ManagerCommand::EndUserDrag => {
            TransitionKind::SmallAdjustment
        }
        _ => TransitionKind::ReflowOrSwap,
    }
}

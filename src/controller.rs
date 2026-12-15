use std::collections::HashMap;
use std::fmt;

use crate::commands::{CommandDispatcher, ManagerCommand};
use crate::config::MotionSection;
use crate::lab::{LifecycleAction, PreviewLifecycle};
use crate::layout::{Rect, Visibility, WindowId};
use crate::model::{HandleFingerprint, ModelError, ModelTransition, WindowMode, WorkspaceModel};
use crate::recovery::{RecoveryJournal, RecoveryReport};
use crate::timeline::{MotionTimeline, Pose, TrackTarget, TransitionKind};
use crate::win32::{PlatformBackend, PlatformError};

/// Normal settle delay (ms) before rechecking extended frame bounds (from docs/EXPERIMENTS.md).
pub const NORMAL_SETTLE_DELAY_MS: u64 = 250;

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
    due_ms: u64,
    corrected_once: bool,
    transferred: bool,
    rechecked_transfer: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SettleAction {
    Corrected {
        window: WindowId,
        target: Rect,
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
    drag_start: Option<Rect>,
    last_command_generation: u64,
}

impl<B: PlatformBackend> Controller<B> {
    pub fn new(model: WorkspaceModel, backend: B, recovery: RecoveryJournal) -> Self {
        let mut previews = Vec::with_capacity(model.monitor_count() + 1);
        previews.push(PreviewMotion::new(None));
        for i in 0..model.monitor_count() {
            previews.push(PreviewMotion::new(Some(
                model.monitor_spec(i).unwrap().work_rect,
            )));
        }
        Self {
            model,
            backend,
            previews,
            current: 0,
            recovery,
            settle_queue: HashMap::new(),
            drag_start: None,
            last_command_generation: 0,
        }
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

    pub fn has_pending_settle(&self) -> bool {
        !self.settle_queue.is_empty()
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
        let slide = command
            .workspace_switch(&self.model)
            .and_then(|(monitor, workspace)| {
                let old = self.model.active_workspace(monitor)?;
                Some((monitor, (i32::from(workspace) - i32::from(old)).signum()))
            });
        let closing = match command {
            ManagerCommand::CloseWindow { window } => window
                .or_else(|| self.model.focused_window())
                .and_then(|id| self.model.window(id).copied()),
            _ => None,
        };
        let source_workspace = match command {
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
            self.model
                .dragging_window()
                .and_then(|id| self.observed_tile(id).ok().map(|(_, frame)| (id, frame)))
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
        self.last_command_generation = transition.generation;
        if self.model.dragging_window().is_none() {
            self.drag_start = None;
        }
        if let ManagerCommand::BeginUserDrag { window } = command
            && self.model.dragging_window() == Some(window)
        {
            self.drag_start = self.observed_tile(window).ok().map(|(_, frame)| frame);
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
        let duration_ms = self.timeline().duration_ms(kind);
        let mut tracks = if matches!(command, ManagerCommand::SetNativeFullscreen { .. }) {
            Vec::new()
        } else if duration_ms == 0 {
            // Focus-only events must not interrupt a running slide.
            if transition.before != transition.after || slide.is_some_and(|(_, dir)| dir != 0) {
                self.cancel_previews();
            }
            Vec::new()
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
                .start_or_retarget(transition.generation, now_ns, kind, &tracks);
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
        let mut visibility_error = None;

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
                        visibility_error.get_or_insert(err);
                    }
                }
            }
        }

        // Native focus events, startup discovery and background reflows must not
        // promote a window. Only explicit navigation or focus-changing commands request OS focus.
        let moved_tile = matches!(command, ManagerCommand::DropTile { .. })
            && kind != TransitionKind::SmallAdjustment;
        let should_focus = moved_tile
            || matches!(
                command,
                ManagerCommand::SwitchWorkspace { .. }
                    | ManagerCommand::MoveAndFollow { .. }
                    | ManagerCommand::FocusDirection { .. }
                    | ManagerCommand::MoveDirection { .. }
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
            } else if matches!(command, ManagerCommand::SwitchWorkspace { .. }) {
                self.backend.focus_desktop();
            }
        }

        for (window, fp) in outgoing {
            if let Err(err) = self.backend.set_cloaked(fp, true) {
                if added.contains(&fp) {
                    released.push(fp);
                }
                visibility_error.get_or_insert(err);
            }
            self.settle_queue.remove(&window);
        }
        self.recovery.record_visible_batch(&released);

        // Step 3: Apply final bounds ONCE for each visible window whose target changed.
        for after_p in &transition.after {
            if self.model.dragging_window() == Some(after_p.window) {
                continue;
            }
            let before_p = transition
                .before
                .iter()
                .find(|b| b.window == after_p.window);
            let transferred = before_p.is_some_and(|b| b.monitor != after_p.monitor);
            let bounds_changed = transferred || before_p.is_none_or(|b| b.rect != after_p.rect);

            if let Some(managed) = self.model.window(after_p.window)
                && !matches!(managed.mode, WindowMode::NativeFullscreen { .. })
                && let Some(fp) = managed.handle
            {
                if !self.backend.is_window_valid(fp) {
                    continue;
                }
                // Returning to a workspace normally needs just a visibility change.
                if bounds_changed
                    && !self.hidden_by_app(fp)
                    && !(slide.is_some()
                        && before_p.is_none()
                        && self.backend.extended_frame_bounds(fp.hwnd) == Some(after_p.rect))
                {
                    let _ = self.backend.set_bounds(fp, after_p.rect);
                    let delay = if transferred {
                        TRANSFER_SETTLE_DELAY_MS
                    } else {
                        NORMAL_SETTLE_DELAY_MS
                    };
                    self.settle_queue.insert(
                        after_p.window,
                        SettleTarget {
                            target_rect: after_p.rect,
                            due_ms: now_ms.saturating_add(delay),
                            corrected_once: false,
                            transferred,
                            rechecked_transfer: false,
                        },
                    );
                }
            }
        }

        // Step 3b: Resize surviving tiled windows on affected now-hidden background workspace(s)
        // while cloaked so switching back later needs no resize.
        let mut bg_workspaces = Vec::new();
        if let Some((bg_mon, bg_ws)) = source_workspace
            && self.model.active_workspace(bg_mon) != Some(bg_ws)
        {
            bg_workspaces.push((bg_mon, bg_ws));
        }
        if let ManagerCommand::RemoveMonitor { monitor } = command {
            let fallback_idx = if monitor == 0 { 0 } else { monitor - 1 };
            let open = self.model.open_workspace_count(fallback_idx) as u8;
            for ws in 1..=open {
                if self.model.active_workspace(fallback_idx) != Some(ws) {
                    bg_workspaces.push((fallback_idx, ws));
                }
            }
        }
        if !bg_workspaces.is_empty() {
            let mut bg_placements = Vec::new();
            for (bg_mon, bg_ws) in bg_workspaces {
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
        }

        match visibility_error {
            Some(err) => Err(err.into()),
            None => Ok(transition),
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

    fn observed_tile(&self, window: WindowId) -> Result<(HandleFingerprint, Rect), SettleAction> {
        let invalid = SettleAction::SkippedHandleInvalid { window };
        let managed = self.model.window(window).ok_or(invalid)?;
        let fp = managed.handle.ok_or(invalid)?;
        if !self.backend.is_window_valid(fp) {
            return Err(invalid);
        }
        if !matches!(managed.mode, WindowMode::Tiling)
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

    /// Runs bounded settle verification after placement/transfer settles.
    /// Allows at most ONE correction per unchanged target (never causes a redraw loop).
    pub fn poll_settle_checks(&mut self, now_ms: u64) -> Vec<SettleAction> {
        if self.model.is_paused() || self.model.dragging_window().is_some() {
            return Vec::new();
        }

        let due_ids: Vec<WindowId> = self
            .settle_queue
            .iter()
            .filter(|&(_, s)| now_ms >= s.due_ms)
            .map(|(&id, _)| id)
            .collect();

        let mut actions = Vec::with_capacity(due_ids.len());

        for id in due_ids {
            let Some(mut entry) = self.settle_queue.remove(&id) else {
                continue;
            };
            let (fp, observed) = match self.observed_tile(id) {
                Ok(observation) => observation,
                Err(skipped) => {
                    actions.push(skipped);
                    continue;
                }
            };
            let target = entry.target_rect;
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
            if target.x.abs_diff(observed.x) <= SETTLE_TOLERANCE_PX
                && target.y.abs_diff(observed.y) <= SETTLE_TOLERANCE_PX
                && target.width.abs_diff(observed.width) <= SETTLE_TOLERANCE_PX
                && target.height.abs_diff(observed.height) <= SETTLE_TOLERANCE_PX
            {
                if entry.transferred && !entry.corrected_once && !entry.rechecked_transfer {
                    entry.rechecked_transfer = true;
                    entry.due_ms = now_ms.saturating_add(TRANSFER_RECHECK_DELAY_MS);
                    self.settle_queue.insert(id, entry);
                }
                actions.push(SettleAction::Matched { window: id });
                continue;
            }

            if entry.corrected_once {
                actions.push(SettleAction::SkippedAlreadyCorrected { window: id });
                continue;
            }

            // Bounded single retry: apply final bounds once and mark `corrected_once = true`.
            if self.backend.set_bounds(fp, entry.target_rect).is_ok() {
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
        self.recovery.restore_all(&mut self.backend)
    }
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
        ManagerCommand::MoveAndFollow { .. }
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

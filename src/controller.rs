use std::collections::HashMap;
use std::fmt;

mod hidden;
mod late;
mod pace;
mod policy;
mod strips;
mod visibility;
pub(crate) use policy::{FocusPolicy, MotionIntent};
use strips::slide_offset;

use crate::commands::{CommandDispatcher, DraggedEdges, ManagerCommand};
use crate::config::{AnimationStyle, MotionSection};
use crate::lab::{LifecycleAction, PreviewLifecycle};
use crate::layout::{Direction, Rect, TilePlacement, Visibility, WindowId};
use crate::model::{
    HandleFingerprint, LayoutMode, ModelError, ModelTransition, WindowMode, WorkspaceModel,
    diff_visibility,
};
use crate::recovery::{RecoveryJournal, RecoveryReport};
use crate::timeline::{MotionTimeline, Pose, TrackTarget, TransitionKind};
use crate::win32::{HideMode, PlatformBackend, PlatformError};

/// Normal settle delay (ms) before rechecking extended frame bounds.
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
    float_origin: Option<(Rect, Rect)>,
    due_ms: u64,
    corrected_once: bool,
    transferred: bool,
    rechecked_transfer: bool,
    /// Set for manager-initiated floating placements so settle checks verify and reconcile them,
    /// while spontaneous `LateAppResize` events on idle floats remain untouched.
    verify_float: bool,
    /// Use `set_float_bounds` (`SWP_NOSIZE` for fixed-size windows) on bounded retries.
    preserve_float_size: bool,
    /// Set when a manager placement shrinks a monitor-covering window to a smaller target,
    /// so transient pre-resize `LocationChanged` frames do not re-trigger `NativeFullscreen`.
    exiting_fullscreen: bool,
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

/// The last frame of a motion can come this late.
const LAST_FRAME_MS: u64 = 100;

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
    hidden_resized_windows: Vec<WindowId>,
    hidden_work: hidden::HiddenWork,
    misplaced: visibility::Misplaced,
    late: late::LateWindows,
    pace: pace::Pace,
    drag_start: Option<Rect>,
    last_command_generation: u64,
    hide_inactive_workspace_windows: bool,
    /// Per-window rule overrides `(animation_style, no_anim)` supplied by the rule engine.
    window_motion_overrides: HashMap<WindowId, (Option<AnimationStyle>, bool)>,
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
            hidden_resized_windows: Vec::new(),
            hidden_work: hidden::HiddenWork::default(),
            misplaced: visibility::Misplaced::default(),
            late: late::LateWindows::default(),
            pace: pace::Pace::default(),
            drag_start: None,
            last_command_generation: 0,
            hide_inactive_workspace_windows: false,
            window_motion_overrides: HashMap::new(),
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

    pub fn set_hide_inactive_workspace_windows(&mut self, hide: bool) {
        self.hide_inactive_workspace_windows = hide;
    }

    pub fn set_window_motion_override(
        &mut self,
        window: WindowId,
        animation_style: Option<AnimationStyle>,
        no_anim: bool,
    ) {
        if animation_style.is_none() && !no_anim {
            self.window_motion_overrides.remove(&window);
        } else {
            self.window_motion_overrides
                .insert(window, (animation_style, no_anim));
        }
    }

    pub fn remove_window_motion_override(&mut self, window: WindowId) {
        self.window_motion_overrides.remove(&window);
    }

    fn motion_override(&self, window: WindowId) -> (Option<AnimationStyle>, bool) {
        self.window_motion_overrides
            .get(&window)
            .copied()
            .unwrap_or((None, false))
    }

    pub fn hide_inactive_workspace_windows(&self) -> bool {
        self.hide_inactive_workspace_windows
    }

    pub(super) fn is_on_active_workspace(&self, window: WindowId) -> bool {
        self.model
            .window(window)
            .is_some_and(|w| self.model.active_workspace(w.monitor) == Some(w.workspace))
    }

    pub(super) fn hide_mode_for(&self, window: WindowId) -> HideMode {
        if self.model.is_scratchpad_hidden(window)
            || self.model.is_swallowed(window)
            || (self.hide_inactive_workspace_windows && !self.is_on_active_workspace(window))
        {
            HideMode::Hide
        } else {
            HideMode::Cloak
        }
    }

    pub(super) fn should_hide_minimized(&self, window: WindowId) -> bool {
        self.hide_inactive_workspace_windows && !self.is_on_active_workspace(window)
    }

    /// Unswallows every swallowed terminal and reveals any that were hidden via `HideMode::Hide`.
    pub fn unswallow_and_reveal(&mut self, now_ms: u64) -> Vec<WindowId> {
        let restored = self.model.unswallow_all();
        for &id in &restored {
            if let Some(fp) = self.model.window(id).and_then(|w| w.handle)
                && self.recovery.contains(fp)
            {
                self.release(id, fp, now_ms);
            }
        }
        restored
    }

    /// Re-applies the active `hide_inactive_workspace_windows` policy to currently hidden
    /// and minimized windows (for example after a live config reload).
    pub fn sync_inactive_window_hiding(&mut self, now_ms: u64) {
        let mut visible = Vec::new();
        self.model.collect_visible_placements(&mut visible);
        let windows: Vec<_> = self.model.all_windows().copied().collect();
        let mut to_hide = Vec::new();
        let mut to_cloak = Vec::new();
        let mut to_reveal_minimized = Vec::new();

        for win in windows {
            let Some(fp) = win.handle else {
                continue;
            };
            if matches!(win.mode, WindowMode::Minimized { .. }) {
                if self.should_hide_minimized(win.id) {
                    if self.backend.is_window_valid(fp)
                        && !self.hidden_by_app(fp)
                        && !self.backend.is_hidden_from_switcher(fp)
                    {
                        to_hide.push((win.id, fp));
                    }
                } else if self.recovery.contains(fp) {
                    to_reveal_minimized.push((win.id, fp));
                }
                continue;
            }
            if visible.iter().any(|p| p.window == win.id) {
                continue;
            }
            if !self.backend.is_window_valid(fp) || self.hidden_by_app(fp) {
                continue;
            }
            match self.hide_mode_for(win.id) {
                HideMode::Hide => {
                    if !self.backend.is_hidden_from_switcher(fp) {
                        to_hide.push((win.id, fp));
                    }
                }
                HideMode::Cloak => {
                    if self.recovery.contains(fp) && self.backend.is_hidden_from_switcher(fp) {
                        to_cloak.push((win.id, fp));
                    }
                }
            }
        }

        let added = match self
            .recovery
            .record_hidden_batch(to_hide.iter().map(|&(_, fp)| fp))
        {
            Ok(added) => added,
            Err(_) => {
                for (window, fp) in to_hide.drain(..) {
                    self.misplaced.note(window, fp, now_ms);
                }
                Vec::new()
            }
        };
        let mut released = Vec::new();
        for (window, fp) in to_reveal_minimized {
            if !self.backend.is_window_valid(fp) || self.backend.set_cloaked(fp, false).is_ok() {
                released.push(fp);
            } else {
                self.misplaced.note(window, fp, now_ms);
            }
        }
        for (window, fp) in to_hide {
            if let Err(err) = self.backend.set_hidden_with_mode(fp, HideMode::Hide) {
                self.misplaced.note(window, fp, now_ms);
                if !matches!(err, PlatformError::NoAnswer(_)) && added.contains(&fp) {
                    released.push(fp);
                }
            }
        }
        for (window, fp) in to_cloak {
            if self
                .backend
                .set_hidden_with_mode(fp, HideMode::Cloak)
                .is_err()
            {
                self.misplaced.note(window, fp, now_ms);
            }
        }
        self.recovery.record_visible_batch(&released);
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
        if self.model.is_paused() {
            return self.misplaced.has_urgent_reveal();
        }
        (!self.settle_queue.is_empty() || self.misplaced.is_urgent())
            && self.model.dragging_window().is_none()
    }

    pub fn has_hidden_work(&self) -> bool {
        !self.hidden_work.is_empty()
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

    /// The tile that a window would get if this command opened it now. Nothing if it would
    /// not be a tile that the user sees.
    #[cfg(any(windows, test))]
    pub(crate) fn tile_for_new(&self, command: ManagerCommand) -> Option<Rect> {
        let (ManagerCommand::OpenWindow { window, .. }
        | ManagerCommand::RouteWindow { window, .. }
        | ManagerCommand::RouteWindowTags { window, .. }) = command
        else {
            return None;
        };
        let mut model = self.model.clone();
        let after = CommandDispatcher::dispatch(&mut model, command, 0)
            .ok()?
            .after;
        let tiled = model.window(window)?.mode == WindowMode::Tiling;
        let tile = after.iter().find(|p| p.window == window)?;
        tiled.then_some(tile.rect)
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
        let intent = MotionIntent::new(command, &self.model);
        self.execute_with_intent(intent, now_ns, prepare)
    }

    fn prepare_floating_resize(
        &mut self,
        command: ManagerCommand,
        axis: crate::layout::ResizeAxis,
    ) -> ManagerCommand {
        if let Some(focused) = self.model.focused_window()
            && let Some(managed) = self.model.window(focused).copied()
            && matches!(managed.mode, WindowMode::Floating { .. })
            && let Some(fp) = managed.handle
        {
            if self.backend.fixed_size(fp.hwnd) {
                return ManagerCommand::Resize {
                    axis,
                    delta_percent: 0,
                };
            }
            if managed.min_size.is_none()
                && let Some(min) = self.backend.minimum_size(fp)
            {
                let _ = self.model.set_min_size(focused, Some(min));
            }
        }
        command
    }

    pub(crate) fn execute_with_intent(
        &mut self,
        intent: MotionIntent,
        now_ns: u64,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) -> Result<ModelTransition, ControllerError> {
        let MotionIntent { command, slide } = intent;
        let busy = self.pace.take_busy();
        let held = self.pace.take_held();
        let resizes = matches!(
            command,
            ManagerCommand::Resize { .. }
                | ManagerCommand::ResizeStep { .. }
                | ManagerCommand::ResizePx { .. }
                | ManagerCommand::CycleSize { .. }
                | ManagerCommand::DragEdges { .. }
        );
        if !resizes {
            // This one starts from places that all windows have.
            self.forget_waiting(command);
            self.place_waiting(|_| true, now_ns / 1_000_000);
        }
        let closing = match command {
            ManagerCommand::CloseWindow { window } => window
                .or_else(|| self.model.focused_window())
                .and_then(|id| self.model.window(id).copied()),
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
        let resized = release.and_then(|(window, frame)| {
            let edges = self.dragged_edges(window, frame)?;
            Some(ManagerCommand::DragEdges { window, edges })
        });
        let command = match command {
            _ if resized.is_some() => resized.unwrap_or(command),
            ManagerCommand::DropTile { x, y }
                if !release.is_some_and(|(window, frame)| self.moved_tile(window, frame, x, y)) =>
            {
                ManagerCommand::EndUserDrag
            }
            ManagerCommand::Resize {
                axis,
                delta_percent,
            } if delta_percent != 0
                && !self.model.is_paused()
                && self.model.dragging_window().is_none() =>
            {
                self.prepare_floating_resize(command, axis)
            }
            ManagerCommand::ResizeStep { axis, .. } | ManagerCommand::CycleSize { axis, .. }
                if !self.model.is_paused() && self.model.dragging_window().is_none() =>
            {
                self.prepare_floating_resize(command, axis)
            }
            ManagerCommand::Column(
                change @ (crate::model::ColumnChange::NextWidth
                | crate::model::ColumnChange::PreviousWidth),
            ) if !self.model.is_paused() && self.model.dragging_window().is_none() => {
                let focused_is_floating = self
                    .model
                    .focused_window()
                    .and_then(|id| self.model.window(id))
                    .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }));
                let cmd = if focused_is_floating {
                    ManagerCommand::CycleSize {
                        axis: crate::layout::ResizeAxis::Width,
                        reverse: change == crate::model::ColumnChange::PreviousWidth,
                    }
                } else {
                    command
                };
                self.prepare_floating_resize(cmd, crate::layout::ResizeAxis::Width)
            }
            ManagerCommand::ResizePx { axis, delta_px }
                if delta_px != 0
                    && !self.model.is_paused()
                    && self.model.dragging_window().is_none() =>
            {
                self.prepare_floating_resize(command, axis)
            }
            _ => command,
        };
        let mut transition = CommandDispatcher::dispatch(&mut self.model, command, now_ns)?;
        if let ManagerCommand::OpenWindow { window, .. }
        | ManagerCommand::OpenSwallowing { window, .. }
        | ManagerCommand::RouteWindow { window, .. }
        | ManagerCommand::RouteWindowTags { window, .. } = command
            && let Some(w) = self.model.window(window)
            && w.mode == WindowMode::Tiling
            && let Some(fp) = w.handle
            && let Some(min) = self.backend.minimum_size(fp)
        {
            let _ = self.model.set_min_size(window, Some(min));
            // On a strip, it can need more of the display than its share.
            self.model.refresh_layouts();
            self.model.collect_visible_placements(&mut transition.after);
            transition.strips_after = self.model.strips();
            if transition.after.iter().any(|p| p.window == window) {
                transition.visibility_changes =
                    diff_visibility(&transition.before, &transition.after);
            }
        }
        self.last_command_generation = transition.generation;
        self.late.forget(|id| {
            let mut changes = transition.visibility_changes.iter();
            changes.any(|c| c.window == id && c.after == Visibility::Hidden)
                || self.model.window(id).is_none()
        });
        self.show_hidden_tiles(&transition);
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

        let closing_override = closing
            .and_then(|c| self.window_motion_overrides.get(&c.id).copied())
            .unwrap_or((None, false));
        if let Some(closed) = closing
            && self.model.window(closed.id).is_none()
        {
            self.window_motion_overrides.remove(&closed.id);
            self.retire_hidden_tile(closed.id);
            self.misplaced.remove(closed.id);
            self.settle_queue.remove(&closed.id);
            self.remove_source(closed.id);
            if let Some(fp) = closed.handle
                && self.recovery.contains(fp)
            {
                self.release(closed.id, fp, now_ns / 1_000_000);
            }
        }
        if let ManagerCommand::MinimizeWindow { window } = command
            && let Some(fp) = self.model.window(window).and_then(|w| w.handle)
        {
            self.retire_hidden_tile(window);
            self.misplaced.remove(window);
            self.settle_queue.remove(&window);
            self.remove_source(window);
            if self.recovery.contains(fp)
                && self.backend.is_window_valid(fp)
                && !self.should_hide_minimized(window)
            {
                self.release(window, fp, now_ns / 1_000_000);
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
        if self.model.is_paused() {
            let now_ms = now_ns / 1_000_000;
            if matches!(command, ManagerCommand::TogglePause) {
                // Entering pause: unswallow terminals so none remain stuck SW_HIDE while paused.
                let _ = self.unswallow_and_reveal(now_ms);
            } else {
                // A child closing while paused may unswallow its parent terminal; reveal it now.
                for vc in &transition.visibility_changes {
                    if vc.before == Visibility::Hidden
                        && vc.after == Visibility::Visible
                        && let Some(fp) = self.model.window(vc.window).and_then(|w| w.handle)
                        && self.recovery.contains(fp)
                    {
                        self.release(vc.window, fp, now_ms);
                    }
                }
            }
            return Ok(transition);
        }
        if transition.reflow_suppressed_by_drag {
            return Ok(transition);
        }
        if matches!(command, ManagerCommand::TogglePause) {
            return self.catch_up(now_ns, prepare);
        }

        let now_ms = now_ns / 1_000_000;
        let focused_is_floating = transition
            .focused_window_after
            .and_then(|id| self.model.window(id))
            .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }));
        let kind = if slide.is_some() {
            TransitionKind::WorkspaceSwitch
        } else if resized.is_some() && transition.before != transition.after {
            // The neighbors have the whole way before them.
            TransitionKind::ReflowOrSwap
        } else {
            classify_transition(command, &transition, focused_is_floating)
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
        let motion = self.timeline().motion();
        let is_overlay_toggle = matches!(
            command,
            ManagerCommand::ToggleScratchpad { .. }
                | ManagerCommand::CycleScratchpad { .. }
                | ManagerCommand::BindScratchpad { .. }
                | ManagerCommand::ToggleSpecialWorkspace
        ) && transition.before.iter().all(|b| {
            transition
                .after
                .iter()
                .find(|a| a.window == b.window)
                .is_none_or(|a| a.rect == b.rect && a.monitor == b.monitor)
        });
        let closing_anim_active = closing.is_some()
            && motion.close_ms > 0
            && !closing_override.1
            && closing_override.0.unwrap_or(motion.close_style) != AnimationStyle::None;
        let ws_style = self.timeline().workspace_style();
        let closing_id_and_ov = closing.map(|c| (c.id, closing_override));
        let effective_style_in = |overrides: &HashMap<WindowId, (Option<AnimationStyle>, bool)>,
                                  id: WindowId,
                                  fallback: AnimationStyle| {
            let (ov, no_anim) = if let Some((cid, cov)) = closing_id_and_ov
                && cid == id
            {
                cov
            } else {
                overrides.get(&id).copied().unwrap_or((None, false))
            };
            if no_anim {
                AnimationStyle::None
            } else {
                ov.unwrap_or(fallback)
            }
        };
        let overlay_has_reveal_anim = is_overlay_toggle
            && transition.after.iter().any(|a| {
                !transition.before.iter().any(|b| b.window == a.window)
                    && effective_style_in(
                        &self.window_motion_overrides,
                        a.window,
                        motion.scratchpad_style,
                    ) != AnimationStyle::None
            });
        let overlay_has_hide_anim = is_overlay_toggle
            && transition.before.iter().any(|b| {
                !transition.after.iter().any(|a| a.window == b.window)
                    && effective_style_in(
                        &self.window_motion_overrides,
                        b.window,
                        motion.scratchpad_style,
                    ) != AnimationStyle::None
            });
        let overlay_has_anim = overlay_has_reveal_anim || overlay_has_hide_anim;
        let workspace_has_anim = slide.is_some_and(|s| {
            let stays_put = |id: WindowId| {
                (self.model.is_pinned(id) || self.model.is_in_open_special(id))
                    && transition
                        .before
                        .iter()
                        .any(|p| p.monitor == s.monitor && p.window == id)
                    && transition
                        .after
                        .iter()
                        .any(|p| p.monitor == s.monitor && p.window == id)
            };
            transition
                .before
                .iter()
                .chain(transition.after.iter())
                .filter(|p| p.monitor == s.monitor && !stays_put(p.window))
                .any(|p| {
                    effective_style_in(&self.window_motion_overrides, p.window, ws_style)
                        != AnimationStyle::None
                })
        });
        let mut sibling_reflow_ms: Option<u64> = None;
        let mut duration_ms = if native_float
            || (slide.is_some() && !workspace_has_anim)
            || (is_overlay_toggle && !overlay_has_anim)
        {
            0
        } else if is_overlay_toggle && motion.is_on() {
            if overlay_has_reveal_anim {
                motion.open_ms
            } else {
                motion.close_ms
            }
        } else {
            let is_swap = kind == TransitionKind::ReflowOrSwap && is_position_swap(&transition);
            let base = pace::step_ms(self.timeline().duration_ms(kind, is_swap), held);
            if closing_anim_active && motion.is_on() {
                let only_closing = transition
                    .after
                    .iter()
                    .all(|a| transition.before.contains(a));
                if only_closing {
                    motion.close_ms
                } else {
                    sibling_reflow_ms = (base > 0).then_some(base);
                    base.max(motion.close_ms)
                }
            } else {
                base
            }
        };
        // A stack switch replaces the occupant of a stationary slot. A captured
        // preview would show the hidden window at its old size and delay focus.
        let switching_member = kind == TransitionKind::ReflowOrSwap
            && transition.focused_window_after.is_some_and(|id| {
                self.model.stack_members(id).is_some()
                    || self.model.tab_members(id).len() > 1
                    || self.model.window(id).is_some_and(|w| {
                        w.mode == WindowMode::Tiling
                            && self
                                .model
                                .workspace_layout_mode(w.monitor, w.workspace)
                                .is_some_and(|m| m == LayoutMode::Monocle || m.is_deck())
                    })
            })
            && transition.before.len() == transition.after.len()
            && transition
                .before
                .iter()
                .zip(&transition.after)
                .all(|(a, b)| a.rect == b.rect && a.monitor == b.monitor)
            && !transition.visibility_changes.is_empty();
        // Scratchpad and special-workspace reveals/hides that leave every existing tile
        // stationary should reveal synchronously when no affected overlay window animates.
        let instant_overlay_toggle = is_overlay_toggle && !overlay_has_anim;
        // Everything that the motion shows, also from outside of the displays.
        let (seen, mut strips) = self.with_strips(&transition, kind);
        let mut home = None;
        let mut tracks = if switching_member || instant_overlay_toggle {
            self.cancel_previews();
            Vec::new()
        } else if matches!(command, ManagerCommand::SetNativeFullscreen { .. }) {
            Vec::new()
        } else if duration_ms == 0 {
            // Focus-only events must not interrupt a running slide.
            if transition.before != transition.after || slide.is_some_and(|s| s.direction != 0) {
                self.cancel_previews();
            }
            Vec::new()
        } else if is_overlay_toggle {
            scratchpad_tracks(&self.model, &seen, &motion, |id| self.motion_override(id))
        } else if let Some(slide) = slide {
            let monitor = slide.monitor;
            let area = self
                .model
                .monitor_spec(monitor)
                .expect("validated workspace monitor")
                .work_rect;
            let offset = slide_offset(&seen, monitor, area, (slide.direction, slide.axis));
            let mut tracks = workspace_tracks(
                &seen,
                monitor,
                offset,
                ws_style,
                motion.zoom_start_percent,
                |id| self.model.is_pinned(id) || self.model.is_in_open_special(id),
                |id| self.motion_override(id),
            );
            if slide.direction != 0 && ws_style == AnimationStyle::Slide {
                self.continue_slide(&mut tracks, monitor, area, offset, now_ns);
            }
            tracks
        } else {
            let mut tracks = reflow_tracks(
                Some(&self.model),
                &seen,
                kind,
                closing.map(|w| w.id),
                &motion,
                |id| {
                    if closing.is_some_and(|c| c.id == id) {
                        closing_override
                    } else {
                        self.motion_override(id)
                    }
                },
            );
            let follows = kind == TransitionKind::MoveAndFollow;
            if matches!(
                command,
                ManagerCommand::ToggleFullscreen
                    | ManagerCommand::SetFullscreen { .. }
                    | ManagerCommand::ToggleMaximizeEdges
            ) {
                stay_below_fullscreen(&mut tracks, &seen);
            } else if self.previews[0].timeline.moves_workspaces() {
                if follows {
                    home = self.move_workspaces(&mut tracks, &seen);
                } else {
                    self.keep_hidden_windows(&mut tracks, &seen);
                }
            }
            self.keep_strips_together(&mut tracks, &seen, &mut strips, now_ns);
            tracks
        };
        let instant_windows: Vec<WindowId> = tracks
            .iter()
            .filter(|t| t.start == t.end)
            .filter(|t| {
                if is_overlay_toggle {
                    !seen.before.iter().any(|b| b.window == t.window)
                        && effective_style_in(
                            &self.window_motion_overrides,
                            t.window,
                            motion.scratchpad_style,
                        ) == AnimationStyle::None
                } else if slide.is_some() {
                    !seen.before.iter().any(|b| b.window == t.window)
                        && effective_style_in(&self.window_motion_overrides, t.window, ws_style)
                            == AnimationStyle::None
                } else if kind == TransitionKind::Open
                    && !seen.before.iter().any(|b| b.window == t.window)
                {
                    effective_style_in(&self.window_motion_overrides, t.window, motion.open_style)
                        == AnimationStyle::None
                } else if let Some(before) = seen.before.iter().find(|b| b.window == t.window)
                    && let Some(after) = seen.after.iter().find(|a| a.window == t.window)
                {
                    (before.rect != after.rect || before.monitor != after.monitor)
                        && effective_style_in(
                            &self.window_motion_overrides,
                            t.window,
                            motion.move_style,
                        ) == AnimationStyle::None
                } else {
                    false
                }
            })
            .map(|t| t.window)
            .collect();
        if !instant_windows.is_empty()
            && !tracks.is_empty()
            && tracks.iter().all(|t| t.start == t.end)
        {
            duration_ms = 0;
            tracks.clear();
            self.cancel_previews();
        }
        if duration_ms != 0
            && kind != TransitionKind::MonitorTransfer
            && self.previews[0].timeline.moves_workspaces()
            && let Some(monitor) = slide
                .map(|slide| slide.monitor)
                .or_else(|| self.only_monitor(&tracks))
            && self.keep_passing_windows(&mut tracks, monitor, slide.is_some(), now_ns)
        {
            home = Some(monitor);
        }
        if slide.is_none() && home.is_none() && !tracks.is_empty() {
            if kind == TransitionKind::MonitorTransfer {
                let displays = self.displays_of(&tracks, &transition);
                self.keep_leaving_windows(&mut tracks, &displays, now_ns);
            }
            self.keep_moving_elsewhere(&mut tracks, &seen, now_ns);
            self.keep_homes(&tracks, &mut strips);
        }
        tracks.retain(|track| {
            !self
                .model
                .window(track.window)
                .and_then(|w| w.handle)
                .is_some_and(|fp| self.hidden_by_app(fp))
        });
        // A new motion takes such a window from where it is on screen. One that goes on along
        // its strip can wait until that is at rest.
        let goes_on = |id| {
            let track = tracks.iter().find(|t| t.window == id);
            track.is_some_and(|t| strips.has(id) && t.start.rect.has_size_of(t.end.rect))
        };
        let passes_on: Vec<_> = self.late.windows().filter(|&id| goes_on(id)).collect();
        self.show_now(
            |id| tracks.iter().any(|t| t.window == id) && !passes_on.contains(&id),
            now_ms,
        );
        if !tracks.is_empty() {
            self.current = slide.map_or(0, |slide| slide.monitor + 1);
            // Each display finishes its own motion.
            match slide {
                Some(slide) => self.take_from_shared_preview(slide.monitor, now_ns),
                None => {
                    let displays = self.displays_of(&tracks, &transition);
                    for (monitor, slide) in self.previews[1..].iter_mut().enumerate() {
                        if displays.contains(&monitor) {
                            slide.cancel();
                        }
                    }
                }
            }
            let home = home.and_then(|m| Some(self.model.monitor_spec(m)?.work_rect));
            let zoom_in: Vec<WindowId> = tracks
                .iter()
                .filter(|t| {
                    t.start.alpha == 255
                        && t.end.alpha == 255
                        && (t.start.rect.width != t.end.rect.width
                            || t.start.rect.height != t.end.rect.height)
                })
                .filter(|t| {
                    let (ov, no_anim) = self.motion_override(t.window);
                    if no_anim {
                        return false;
                    }
                    if is_overlay_toggle {
                        !seen.before.iter().any(|b| b.window == t.window)
                            && ov.unwrap_or(motion.scratchpad_style) == AnimationStyle::Zoom
                    } else if slide.is_some() {
                        ov.unwrap_or(ws_style) == AnimationStyle::Zoom
                            && seen.after.iter().any(|a| a.window == t.window)
                            && !seen.before.iter().any(|b| b.window == t.window)
                    } else if kind == TransitionKind::Open
                        && !seen.before.iter().any(|b| b.window == t.window)
                    {
                        ov.unwrap_or(motion.open_style) == AnimationStyle::Zoom
                    } else if let Some(before) = seen.before.iter().find(|b| b.window == t.window)
                        && let Some(after) = seen.after.iter().find(|a| a.window == t.window)
                    {
                        (before.rect != after.rect || before.monitor != after.monitor)
                            && ov.unwrap_or(motion.move_style) == AnimationStyle::Zoom
                    } else {
                        false
                    }
                })
                .map(|t| t.window)
                .collect();
            let closing_track_id = closing_anim_active.then(|| closing.map(|c| c.id)).flatten();
            let closing_dur_ns = motion.close_ms.saturating_mul(1_000_000);
            let sibling_dur_ns = sibling_reflow_ms
                .filter(|&ms| ms != duration_ms)
                .map(|ms| ms.saturating_mul(1_000_000));
            let sibling_ids: Vec<WindowId> = if sibling_dur_ns.is_some() {
                tracks
                    .iter()
                    .filter(|t| Some(t.window) != closing_track_id)
                    .map(|t| t.window)
                    .collect()
            } else {
                Vec::new()
            };
            let adjust = |timeline: &mut MotionTimeline| {
                if !instant_windows.is_empty() {
                    timeline.snap_instant(|id| instant_windows.contains(&id));
                }
                if !zoom_in.is_empty() {
                    timeline.set_zoom_in(|id| zoom_in.contains(&id));
                }
                if let Some(closed_id) = closing_track_id
                    && motion.close_ms != duration_ms
                {
                    timeline.set_track_duration_ns(closed_id, closing_dur_ns);
                }
                if let Some(sib_ns) = sibling_dur_ns {
                    for id in &sibling_ids {
                        timeline.set_track_duration_ns(*id, sib_ns);
                    }
                }
                if held.is_some() {
                    timeline.start_softly();
                }
                if let Some(area) = home {
                    timeline.set_home(area);
                }
                strips.apply(timeline);
            };
            self.start_motion(&transition, (kind, duration_ms), tracks, adjust, prepare);
            for window in passes_on {
                if self.timeline().stands_in_for(window) {
                    self.late.renew(window, transition.generation);
                }
            }
        }

        let (should_focus, desktop) = FocusPolicy::after(command, &transition)
            .placement(kind, || self.backend.foreground_hwnd());
        if resizes {
            self.pace.set_busy(busy);
        }
        let placement = self.apply_placement(&transition, kind, now_ms, should_focus, desktop);
        self.pace.take_busy();
        if let Err(ControllerError::Journal(err)) = placement {
            return Err(ControllerError::Journal(err));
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
        self.show_late_windows(now_ns);
        // Only something that hides makes Chromium look at the window order again.
        let mut changes = transition.visibility_changes.iter();
        if changes.any(|c| c.after == Visibility::Hidden) {
            self.queue_hidden_tiles(now_ms, duration_ms);
        }
        Ok(transition)
    }

    /// Starts the motion of `tracks` in the current preview.
    fn start_motion(
        &mut self,
        transition: &ModelTransition,
        (kind, duration_ms): (TransitionKind, u64),
        mut tracks: Vec<TrackTarget>,
        adjust: impl FnOnce(&mut MotionTimeline),
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) {
        // What comes last lies on top.
        tracks.sort_by_key(|t| self.model.is_on_top(t.window));
        let now_ns = transition.timestamp_ns;
        let preview = &mut self.previews[self.current];
        let source_ids: Vec<_> = tracks.iter().map(|t| u64::from(t.window.0)).collect();
        preview
            .timeline
            .start_timed(transition.generation, now_ns, kind, &tracks, duration_ms);
        preview.timeline.set_on_top(|id| self.model.is_on_top(id));
        preview
            .timeline
            .set_stacked(|id| self.model.stack_members(id).is_some_and(|s| s.len() > 1));
        adjust(&mut preview.timeline);
        let _ = preview
            .lifecycle
            .start_or_retarget(now_ns / 1_000_000, duration_ms, &source_ids);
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

    /// Lets every window glide to where it belongs after a pause. The user may have moved
    /// some, and others may have closed.
    fn catch_up(
        &mut self,
        now_ns: u64,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) -> Result<ModelTransition, ControllerError> {
        let mut model = self.model.clone();
        let windows: Vec<_> = model.all_windows().copied().collect();
        for (win, fp) in windows.iter().filter_map(|w| Some((w, w.handle?))) {
            let was = matches!(win.mode, WindowMode::Minimized { .. });
            if self.backend.is_window_valid(fp) && was != self.backend.is_window_minimized(fp.hwnd)
            {
                let _ = model.set_minimized(win.id, !was);
            }
        }
        self.place_desktop(model, now_ns, false, prepare)
    }

    /// Shows a window that leaves the workspaces. It must not stay hidden, so a failure is
    /// not the end.
    fn release(&mut self, window: WindowId, fp: HandleFingerprint, now_ms: u64) {
        if !self.backend.is_window_valid(fp) || self.backend.set_cloaked(fp, false).is_ok() {
            self.recovery.record_visible(fp);
        } else {
            self.misplaced.note_reveal(window, fp, now_ms);
        }
    }

    /// Whether a window that the manager has hidden still is. Something else can show it.
    fn is_hidden_natively(&self, fp: HandleFingerprint) -> bool {
        self.recovery.contains(fp)
            && (self.backend.is_window_hidden(fp.hwnd) || !self.backend.is_uncloaked(fp.hwnd))
    }

    #[cfg(any(windows, test))]
    pub fn install_desktop(
        &mut self,
        model: WorkspaceModel,
        motion: MotionSection,
        now_ns: u64,
        restore_focus: bool,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) -> Result<ModelTransition, ControllerError> {
        self.set_motion(motion);
        self.place_desktop(model, now_ns, restore_focus, prepare)
    }

    /// Where windows that the user sees are now, in the order of their `tiles`. The others,
    /// which have none any more, come first.
    fn places_on_screen(
        &self,
        model: &WorkspaceModel,
        tiles: &[TilePlacement],
    ) -> Vec<TilePlacement> {
        let gone = model
            .all_windows()
            .filter(|w| !tiles.iter().any(|p| p.window == w.id))
            .map(|w| TilePlacement {
                window: w.id,
                monitor: w.monitor,
                workspace: w.workspace,
                rect: Rect::default(),
            });
        let seen = |place: TilePlacement| {
            let fp = model.window(place.window)?.handle?;
            let screen = model.monitor_spec(place.monitor)?.monitor_rect;
            let rect = self.backend.extended_frame_bounds(fp.hwnd)?;
            let (x, y) = (rect.x + rect.width / 2, rect.y + rect.height / 2);
            let is_here = screen.overlaps(Rect::new(x, y, 1, 1));
            let is_seen = self.backend.is_window_valid(fp)
                && self.backend.is_uncloaked(fp.hwnd)
                && !self.backend.is_window_hidden(fp.hwnd)
                && !self.backend.is_window_minimized(fp.hwnd);
            let rests = Self::bounds_match(place.rect, rect);
            let rect = if rests { place.rect } else { rect };
            // A column can lie mostly outside of its display.
            ((is_here || rests) && is_seen).then_some(TilePlacement { rect, ..place })
        };
        gone.chain(tiles.iter().copied()).filter_map(seen).collect()
    }

    /// Lets the windows glide to their places on displays that are the same as before.
    fn glide(
        &mut self,
        transition: &ModelTransition,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) {
        let kind = TransitionKind::ReflowOrSwap;
        let duration_ms = self
            .timeline()
            .duration_ms(kind, is_position_swap(transition));
        if duration_ms == 0 || self.model.is_paused() || self.model.dragging_window().is_some() {
            return;
        }
        let motion = self.timeline().motion();
        let mut tracks = reflow_tracks(Some(&self.model), transition, kind, None, &motion, |id| {
            self.motion_override(id)
        });
        if self.previews[0].timeline.moves_workspaces() {
            self.keep_hidden_windows(&mut tracks, transition);
        }
        tracks.retain(|track| {
            let window = self.model.window(track.window);
            !window
                .and_then(|w| w.handle)
                .is_some_and(|fp| self.hidden_by_app(fp))
        });
        let zoom_in: Vec<WindowId> = tracks
            .iter()
            .filter(|t| {
                t.start.alpha == 255
                    && t.end.alpha == 255
                    && (t.start.rect.width != t.end.rect.width
                        || t.start.rect.height != t.end.rect.height)
            })
            .filter(|t| {
                let (ov, no_anim) = self.motion_override(t.window);
                !no_anim
                    && transition
                        .before
                        .iter()
                        .find(|b| b.window == t.window)
                        .zip(transition.after.iter().find(|a| a.window == t.window))
                        .is_some_and(|(b, a)| {
                            (b.rect != a.rect || b.monitor != a.monitor)
                                && ov.unwrap_or(motion.move_style) == AnimationStyle::Zoom
                        })
            })
            .map(|t| t.window)
            .collect();
        if !tracks.is_empty() {
            self.start_motion(
                transition,
                (kind, duration_ms),
                tracks,
                |timeline| {
                    if !zoom_in.is_empty() {
                        timeline.set_zoom_in(|id| zoom_in.contains(&id));
                    }
                },
                prepare,
            );
        }
    }

    fn place_desktop(
        &mut self,
        mut model: WorkspaceModel,
        now_ns: u64,
        restore_focus: bool,
        prepare: impl FnOnce(&mut MotionTimeline, &[TrackTarget], TransitionKind, Option<WindowId>),
    ) -> Result<ModelTransition, ControllerError> {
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
            let hidden = win.handle.is_some_and(|fp| self.is_hidden_natively(fp));
            let journaled = win.handle.is_some_and(|fp| self.recovery.contains(fp));
            if visible == hidden || visible && journaled {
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
        // Windows itself moves windows around when a display changes.
        let screens = |model: &WorkspaceModel| {
            let specs = (0..model.monitor_count()).filter_map(|i| model.monitor_spec(i));
            let screens = specs.map(|s| (s.id.clone(), s.monitor_rect, s.dpi));
            screens.collect::<Vec<_>>()
        };
        let before = if screens(&self.model) == screens(&model) {
            self.places_on_screen(&model, &after)
        } else {
            Vec::new()
        };
        let mut transition = ModelTransition {
            generation: model.bump_generation(),
            timestamp_ns: now_ns,
            focused_monitor_before: self.model.focused_monitor(),
            focused_monitor_after: model.focused_monitor(),
            focused_window_before: self.model.focused_window(),
            focused_window_after: model.focused_window(),
            before,
            after,
            strips_before: self.model.strips(),
            strips_after: model.strips(),
            visibility_changes: changes,
            reflow_suppressed_by_drag: false,
        };
        self.cancel_previews();
        self.settle_queue.clear();
        self.misplaced.clear();
        self.late.clear();
        self.pace.clear();
        self.drop_hidden_work();
        if model.dragging_window().is_none()
            || model.dragging_window() != self.model.dragging_window()
        {
            self.drag_start = None;
        }
        self.current = 0;
        let motion = self.previews[0].timeline.motion();
        self.previews = Self::previews_for(&model);
        self.set_motion(motion);
        self.model = model;
        self.last_command_generation = transition.generation;
        if !transition.before.is_empty() {
            self.glide(&transition, prepare);
        }
        // Each window gets its place again, also one that Windows did not put there before.
        transition.before.clear();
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
        self.show_late_windows(now_ns);
        let motion_ms = self.timeline().scheduled_end_ms();
        let motion_ms = motion_ms.map_or(0, |end| end.saturating_sub(now_ns / 1_000_000));
        self.queue_hidden_tiles(now_ns / 1_000_000, motion_ms);
        Ok(transition)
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
        let mut to_cloak = Vec::new();
        let mut incoming_minimized = Vec::new();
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
        // Sync minimized windows and already-hidden windows (such as stacked tabs or
        // off-screen scrolling columns) whose active-workspace status changed.
        for managed in self.model.all_windows() {
            let Some(fp) = managed.handle else {
                continue;
            };
            if matches!(managed.mode, WindowMode::Minimized { .. }) {
                if self.should_hide_minimized(managed.id) {
                    if self.backend.is_window_valid(fp)
                        && !self.hidden_by_app(fp)
                        && !self.backend.is_hidden_from_switcher(fp)
                    {
                        outgoing.push((managed.id, fp));
                    }
                } else if self.recovery.contains(fp) {
                    incoming_minimized.push((managed.id, fp));
                }
                continue;
            }
            if transition.after.iter().any(|p| p.window == managed.id)
                || outgoing.iter().any(|&(w, _)| w == managed.id)
                || !self.recovery.contains(fp)
                || !self.backend.is_window_valid(fp)
            {
                continue;
            }
            match self.hide_mode_for(managed.id) {
                HideMode::Hide => {
                    if !self.backend.is_hidden_from_switcher(fp) {
                        outgoing.push((managed.id, fp));
                    }
                }
                HideMode::Cloak => {
                    if self.backend.is_hidden_from_switcher(fp) {
                        to_cloak.push((managed.id, fp));
                    }
                }
            }
        }
        let added = self
            .recovery
            .record_hidden_batch(outgoing.iter().map(|&(_, fp)| fp))
            .map_err(|e| ControllerError::Journal(e.kind()))?;
        let mut released = Vec::new();
        let mut placement_error = None;

        for change in &transition.visibility_changes {
            if change.after == Visibility::Visible
                && let Some(tile) = transition.after.iter().find(|p| p.window == change.window)
                && let Some(fp) = self.model.window(change.window).and_then(|w| w.handle)
                && self.can_wait(change.window, fp, tile.rect, transition.generation)
            {
                self.late.add(change.window, fp, transition.generation);
            }
        }

        // Keep the old painted size until preview capture, then resize the
        // incoming workspace under the overlay before revealing any tile.
        let incoming_resize = kind == TransitionKind::WorkspaceSwitch
            && transition.after.iter().any(|tile| {
                let Some(fp) = self.model.window(tile.window).and_then(|w| w.handle) else {
                    return false;
                };
                !transition.before.iter().any(|p| p.window == tile.window)
                    && self.backend.is_window_valid(fp)
                    && !self.hidden_by_app(fp)
                    && self
                        .backend
                        .extended_frame_bounds(fp.hwnd)
                        .is_some_and(|rect| rect != tile.rect)
            });
        let place_before_reveal = incoming_resize
            || (kind == TransitionKind::MoveAndFollow && self.timeline().is_active())
            || (kind == TransitionKind::ReflowOrSwap && !outgoing.is_empty())
            || transition.visibility_changes.iter().any(|change| {
                let window = change.window;
                // A hidden column is somewhere on the display.
                let on_strip = || {
                    transition
                        .strips_after
                        .tiles
                        .iter()
                        .any(|t| t.window == window)
                };
                change.after == Visibility::Visible
                    && (kind == TransitionKind::ReflowOrSwap || on_strip())
                    && self
                        .model
                        .window(window)
                        .and_then(|w| w.handle)
                        .is_some_and(|fp| self.recovery.contains(fp))
            });
        if place_before_reveal {
            let bounds_error =
                self.place_visible(&transition.before, &transition.after, kind, now_ms);
            placement_error = placement_error.or(bounds_error);
        }

        // Reveal incoming windows and switch OS focus BEFORE cloaking outgoing windows
        // so Windows never falls back foreground to an unrelated monitor.
        for change in &transition.visibility_changes {
            if change.after == Visibility::Visible
                && !self.late.contains(change.window)
                && let Some(fp) = self.model.window(change.window).and_then(|w| w.handle)
                && self.backend.is_window_valid(fp)
                && !self.hidden_by_app(fp)
            {
                match self.backend.set_cloaked(fp, false) {
                    Ok(()) => released.push(fp),
                    Err(err) => {
                        self.misplaced.note(change.window, fp, now_ms);
                        if !matches!(err, PlatformError::NoAnswer(_)) {
                            placement_error.get_or_insert(err);
                        }
                    }
                }
            }
        }

        for (window, fp) in incoming_minimized {
            if !self.backend.is_window_valid(fp) || self.backend.set_cloaked(fp, false).is_ok() {
                released.push(fp);
            } else {
                self.misplaced.note(window, fp, now_ms);
            }
        }
        for (window, fp) in to_cloak {
            if self
                .backend
                .set_hidden_with_mode(fp, HideMode::Cloak)
                .is_err()
            {
                self.misplaced.note(window, fp, now_ms);
            }
        }

        if should_focus {
            if let Some(fw) = transition.focused_window_after {
                if let Some(managed) = self.model.window(fw)
                    && let Some(fp) = managed.handle
                    && self.backend.foreground_hwnd() != Some(fp.hwnd)
                    && self.backend.is_window_valid(fp)
                    && let Err(err) = self.request_focus(fw, now_ms)
                {
                    // The workspace transition already happened. Keep preview and bar state in sync.
                    eprintln!("MotionWM focus request failed: {err}");
                }
            } else if focus_desktop {
                self.backend.focus_desktop();
            }
        }

        for (window, fp) in outgoing {
            let mode = self.hide_mode_for(window);
            if let Err(err) = self.backend.set_hidden_with_mode(fp, mode) {
                self.misplaced.note(window, fp, now_ms);
                // A slow app disappears once it answers, so its record has to stay.
                if !matches!(err, PlatformError::NoAnswer(_)) {
                    if added.contains(&fp) {
                        released.push(fp);
                    }
                    placement_error.get_or_insert(err);
                }
            }
            if self.settle_queue.remove(&window).is_some() {
                self.hidden_work.unsettled.push(window);
            }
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
            if self.model.dragging_window() == Some(after_p.window) {
                continue;
            }
            let before_p = before.iter().find(|b| b.window == after_p.window);
            let transferred = before_p.is_some_and(|b| b.monitor != after_p.monitor);
            let bounds_changed = transferred
                || before_p.is_none_or(|b| b.rect != after_p.rect)
                || self.pace.is_waiting(after_p.window);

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
                if self.pace.holds_back(after_p.window) {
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
                    && !self.hidden_work.overrides(after_p.window, after_p.rect)
                    && self.backend.extended_frame_bounds(fp.hwnd) == Some(after_p.rect)
                {
                    continue;
                }
                let floating = matches!(managed.mode, WindowMode::Floating { .. });
                // Keep `SWP_NOSIZE` for fixed-size windows on transfers and same-size floating
                // moves, but use `set_bounds` when a floating window must unmaximize or change
                // size (such as keyboard resize or exiting manager fullscreen).
                let preserve_float_size = floating
                    && (transferred
                        || (!self.backend.is_window_maximized(fp.hwnd)
                            && before_p.is_some_and(|b| {
                                b.rect.width == after_p.rect.width
                                    && b.rect.height == after_p.rect.height
                            })));
                let float_origin = before_p
                    .filter(|_| transferred && floating && self.backend.fixed_size(fp.hwnd))
                    .and_then(|p| {
                        self.model
                            .monitor_usable_rect(p.monitor)
                            .map(|area| (area, p.rect))
                    });
                let placement = if preserve_float_size {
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
                let covers_monitor = |monitor: usize, rect: Rect| {
                    self.model.monitor_spec(monitor).is_some_and(|spec| {
                        let m = spec.monitor_rect;
                        rect.left() <= m.left() + 2
                            && rect.top() <= m.top() + 2
                            && rect.right() >= m.right() - 2
                            && rect.bottom() >= m.bottom() - 2
                    })
                };
                let exiting_fullscreen = before_p
                    .is_some_and(|b| covers_monitor(b.monitor, b.rect))
                    && !covers_monitor(after_p.monitor, after_p.rect);
                self.settle_queue.insert(
                    after_p.window,
                    SettleTarget {
                        target_rect: after_p.rect,
                        float_origin,
                        due_ms: now_ms.saturating_add(delay),
                        corrected_once: false,
                        transferred,
                        rechecked_transfer: false,
                        verify_float: floating,
                        preserve_float_size,
                        exiting_fullscreen,
                    },
                );
            }
        }
        first_error
    }

    /// Drains windows that may need fresh paint after a monitor was removed.
    pub fn take_hidden_resized_windows(&mut self) -> Vec<WindowId> {
        std::mem::take(&mut self.hidden_resized_windows)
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
                if !self.hidden_resized_windows.contains(&p.window) {
                    self.hidden_resized_windows.push(p.window);
                }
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
        offset: (i32, i32),
        now_ns: u64,
    ) {
        let timeline = &self.previews[monitor + 1].timeline;
        let mut previous = timeline
            .interrupted_slide(now_ns)
            .filter(|(id, _, _)| self.model.window(*id).is_some_and(|w| w.monitor == monitor));
        let Some((_, pose, end)) = previous.next() else {
            return;
        };
        // Only along the way that workspaces take.
        let toward = (offset.0.signum(), offset.1.signum());
        let residual = (
            (pose.rect.x - end.rect.x) * toward.0.abs(),
            (pose.rect.y - end.rect.y) * toward.1.abs(),
        );
        let continuing =
            !timeline.fades_workspaces() && residual.0 * toward.0 + residual.1 * toward.1 > 0;
        if continuing {
            for track in tracks.iter_mut() {
                if track.start != track.end {
                    track.start = track.start.shifted(residual.0, residual.1);
                }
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
                        start.shifted(-offset.0 - residual.0, -offset.1 - residual.1)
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

    /// Moves both workspaces when an app takes the user along to another one: the old
    /// one slides out, the new one slides in while its windows make room, and the app
    /// goes straight to its new place on top. Returns the display.
    fn move_workspaces(
        &self,
        tracks: &mut Vec<TrackTarget>,
        transition: &ModelTransition,
    ) -> Option<usize> {
        let monitor = transition.focused_monitor_after;
        let area = self.model.monitor_spec(monitor)?.work_rect;
        let on = |tiles: &[TilePlacement]| {
            tiles
                .iter()
                .find(|p| p.monitor == monitor)
                .map(|p| p.workspace)
        };
        let (from, to) = (on(&transition.before)?, on(&transition.after)?);
        if self.previews[0].timeline.workspace_style() != AnimationStyle::Slide {
            add_leavers(tracks, transition, |_| true);
            return Some(monitor);
        }
        let direction = (i32::from(to) - i32::from(from)).signum();
        let axis = self.model.workspace_axis(monitor);
        let offset = slide_offset(transition, monitor, area, (direction, axis));
        // A hidden window still has the size it had when it was last seen. Nothing on a strip
        // makes room.
        let resting = |tile: &TilePlacement| {
            if transition
                .strips_after
                .on(monitor)
                .any(|t| t.window == tile.window)
            {
                return None;
            }
            let fp = self.model.window(tile.window)?.handle?;
            let frame = self.backend.extended_frame_bounds(fp.hwnd)?;
            let fits = frame.width <= area.width && frame.height <= area.height;
            (fits && frame.overlaps(area)).then_some(frame)
        };
        slide_workspaces(tracks, transition, monitor, offset, resting);
        Some(monitor)
    }

    /// A layout may have no room for some windows. Without them, there would be a hole until
    /// the others have grown over their places.
    fn keep_hidden_windows(&self, tracks: &mut Vec<TrackTarget>, transition: &ModelTransition) {
        // Windows moves a minimized window to the taskbar.
        add_leavers(tracks, transition, |id| {
            let window = self.model.window(id);
            window.is_some_and(|w| !matches!(w.mode, WindowMode::Minimized { .. }))
        });
    }

    fn only_monitor(&self, tracks: &[TrackTarget]) -> Option<usize> {
        // A window that closes has left the model already.
        let mut monitors = tracks
            .iter()
            .filter_map(|t| self.model.window(t.window).map(|w| w.monitor));
        let first = monitors.next()?;
        monitors.all(|m| m == first).then_some(first)
    }

    /// The displays that a motion takes place on.
    fn displays_of(&self, tracks: &[TrackTarget], transition: &ModelTransition) -> Vec<usize> {
        let mut displays: Vec<_> = tracks
            .iter()
            .flat_map(|t| {
                let before = transition.before.iter().find(|p| p.window == t.window);
                let after = self.model.window(t.window).map(|w| w.monitor);
                [before.map(|p| p.monitor), after]
            })
            .flatten()
            .collect();
        displays.sort_unstable();
        displays.dedup();
        displays
    }

    /// Windows that are still moving on another display go on to where they were going.
    fn keep_moving_elsewhere(
        &self,
        tracks: &mut Vec<TrackTarget>,
        transition: &ModelTransition,
        now_ns: u64,
    ) {
        let resting = &transition.after;
        let others: Vec<_> = self.previews[0]
            .timeline
            .unfinished(now_ns)
            .filter(|(window, _, end)| {
                !tracks.iter().any(|t| t.window == *window)
                    && resting
                        .iter()
                        .any(|p| p.window == *window && p.rect == end.rect)
            })
            .map(|(window, start, end)| TrackTarget {
                window,
                start,
                end,
                native_scale: start.rect.width != end.rect.width
                    || start.rect.height != end.rect.height,
            })
            .collect();
        tracks.splice(0..0, others);
    }

    /// The windows of a workspace that slides out of one of these displays go on, unless
    /// their way leads over another display.
    fn keep_leaving_windows(&self, tracks: &mut Vec<TrackTarget>, displays: &[usize], now_ns: u64) {
        let area = |monitor: usize| self.model.monitor_spec(monitor).map(|m| m.work_rect);
        let mut leaving = Vec::new();
        for &monitor in displays {
            let elsewhere = |rect: Rect| {
                (0..self.model.monitor_count())
                    .filter(|&m| m != monitor)
                    .any(|m| area(m).is_some_and(|a| a.overlaps(rect)))
            };
            for (window, start, end) in self.previews[monitor + 1].timeline.unfinished(now_ns) {
                if area(monitor).is_some_and(|a| a.overlaps(start.rect) && !a.overlaps(end.rect))
                    && !elsewhere(start.rect)
                    && !elsewhere(end.rect)
                    && !tracks.iter().any(|t| t.window == window)
                {
                    leaving.push(TrackTarget {
                        window,
                        start,
                        end,
                        native_scale: false,
                    });
                }
            }
        }
        tracks.splice(0..0, leaving);
    }

    /// A workspace starts to slide. Its windows have no part in another motion any more,
    /// and those on other displays go on.
    fn take_from_shared_preview(&mut self, monitor: usize, now_ns: u64) {
        let here: Vec<_> = self.previews[0]
            .timeline
            .unfinished(now_ns)
            .map(|(window, ..)| window)
            .filter(|&id| self.model.window(id).is_some_and(|w| w.monitor == monitor))
            .collect();
        let shared = &mut self.previews[0];
        for window in here {
            shared.timeline.remove_source(window);
            shared.lifecycle.on_source_disappeared(u64::from(window.0));
        }
        // One that has just ended still has to tell its tiles, with the next frame.
        let end_ms = shared.timeline.scheduled_end_ms();
        if end_ms.is_none_or(|end| now_ns / 1_000_000 > end + LAST_FRAME_MS) {
            shared.cancel();
        }
    }

    /// Starts every window from where it is on screen, also if another kind of motion
    /// brought it there. A window that was on its way out of the display and has no part
    /// in the new motion leaves below the others instead of vanishing. Returns whether a
    /// window starts outside its own tile.
    fn keep_passing_windows(
        &self,
        tracks: &mut Vec<TrackTarget>,
        monitor: usize,
        sliding: bool,
        now_ns: u64,
    ) -> bool {
        let Some(area) = self.model.monitor_spec(monitor).map(|m| m.work_rect) else {
            return false;
        };
        let mut passing = Vec::new();
        let mut taken_over = false;
        for (slot, preview) in [(0, &self.previews[0]), (1, &self.previews[monitor + 1])] {
            // A slide that continues another slide has already taken its windows over.
            if sliding && slot == 1 {
                continue;
            }
            for (window, pose, end) in preview.timeline.unfinished(now_ns) {
                if self
                    .model
                    .window(window)
                    .is_none_or(|w| w.monitor != monitor)
                {
                    continue;
                }
                if let Some(track) = tracks.iter_mut().find(|t| t.window == window) {
                    if track.end.alpha == 255 && pose.alpha == 255 {
                        track.start = pose;
                        taken_over |= slot == 1;
                    }
                } else if pose.rect.overlaps(area)
                    && !end.rect.overlaps(area)
                    && !passing.iter().any(|t: &TrackTarget| t.window == window)
                {
                    passing.push(TrackTarget {
                        window,
                        start: pose,
                        end,
                        native_scale: false,
                    });
                }
            }
        }
        if tracks.is_empty() {
            return false;
        }
        taken_over |= !passing.is_empty();
        tracks.splice(0..0, passing);
        taken_over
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
                            verify_float: false,
                            preserve_float_size: false,
                            exiting_fullscreen: false,
                        });
                }
            }
            ExternalWindowEvent::Minimized { window } => {
                self.pace.forget(window);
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

    /// Where the window was when the user began to drag it, if that is longer ago.
    pub fn set_drag_start(&mut self, frame: Rect) {
        if self.model.dragging_window().is_some() {
            self.drag_start = Some(frame);
        }
    }

    /// The sides of a tile that the user has moved, if they have resized its window.
    fn dragged_edges(&self, window: WindowId, frame: Rect) -> Option<DraggedEdges> {
        let start = self.drag_start?;
        let managed = self.model.window(window)?;
        if self.model.is_paused() || managed.mode != WindowMode::Tiling {
            return None;
        }
        let mut tiles = Vec::new();
        self.model.collect_visible_placements(&mut tiles);
        let tile = tiles.iter().find(|t| t.window == window)?.rect;
        let pick = |sides: [Direction; 2]| {
            let moved = sides.map(|side| frame.edge(side) - start.edge(side));
            match moved.map(|px: i32| px.unsigned_abs() > SETTLE_TOLERANCE_PX) {
                [true, false] => Ok(Some((sides[0], tile.edge(sides[0]) + moved[0]))),
                [false, true] => Ok(Some((sides[1], tile.edge(sides[1]) + moved[1]))),
                [false, false] => Ok(None),
                // The whole window has moved.
                [true, true] => Err(()),
            }
        };
        let x = pick([Direction::Left, Direction::Right]).ok()?;
        let y = pick([Direction::Up, Direction::Down]).ok()?;
        (x.is_some() || y.is_some()).then_some([x, y])
    }

    /// Whether the user has moved a tile whose sides are not [dragged](Self::dragged_edges).
    fn moved_tile(&self, window: WindowId, frame: Rect, x: i32, y: i32) -> bool {
        let Some(start) = self.drag_start else {
            return false;
        };
        if (start.x == frame.x && start.y == frame.y) || self.model.is_paused() {
            return false;
        }
        let keeps_size = frame.width.abs_diff(start.width) <= SETTLE_TOLERANCE_PX
            && frame.height.abs_diff(start.height) <= SETTLE_TOLERANCE_PX;
        // On another display, an app takes the size that it wants. It may not get as narrow as
        // Windows asks for, or it shows whole letters.
        let home = self.model.window(window).map(|w| w.monitor);
        let is_elsewhere = |x, y| self.model.monitor_at(x, y).is_some_and(|m| Some(m) != home);
        let middle = (frame.x + frame.width / 2, frame.y + frame.height / 2);
        keeps_size || is_elsewhere(x, y) || is_elsewhere(middle.0, middle.1)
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
        allow_float: bool,
    ) -> Result<(HandleFingerprint, Rect), SettleAction> {
        let invalid = SettleAction::SkippedHandleInvalid { window };
        let managed = self.model.window(window).ok_or(invalid)?;
        let fp = managed.handle.ok_or(invalid)?;
        if !self.backend.is_window_valid(fp) {
            return Err(invalid);
        }
        let eligible = matches!(managed.mode, WindowMode::Tiling)
            || (allow_float && matches!(managed.mode, WindowMode::Floating { .. }));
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
        // On a strip, a wider column can reach over the edge to the next display now.
        for change in diff_visibility(&before, &after) {
            let handle = self.model.window(change.window).and_then(|w| w.handle);
            if let Some(fp) = handle {
                self.misplaced.note(change.window, fp, now_ms);
            }
        }
        for sibling in pending_transfers {
            if let Some(s) = self.settle_queue.get_mut(&sibling) {
                s.transferred = true;
            }
        }
        before.iter().find(|p| p.window == id) != after.iter().find(|p| p.window == id)
    }

    /// Whether a manager-initiated placement is still settling after shrinking a
    /// monitor-covering window to a smaller target.
    pub fn is_exiting_fullscreen(&self, window: WindowId) -> bool {
        self.settle_queue
            .get(&window)
            .is_some_and(|s| s.exiting_fullscreen)
    }

    /// Clears the transient fullscreen-exit flag once the native frame has shrunk.
    pub fn clear_exiting_fullscreen(&mut self, window: WindowId) {
        if let Some(entry) = self.settle_queue.get_mut(&window) {
            entry.exiting_fullscreen = false;
        }
    }

    /// Runs bounded settle verification after placement/transfer settles.
    /// Allows at most ONE correction per unchanged target (never causes a redraw loop).
    pub fn poll_settle_checks(&mut self, now_ms: u64) -> Vec<SettleAction> {
        if self.model.is_paused() {
            self.poll_misplaced_reveals(now_ms);
            return Vec::new();
        }
        if self.model.dragging_window().is_some() {
            return Vec::new();
        }
        self.poll_misplaced(now_ms);
        if self.settle_queue.is_empty() {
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
            let (fp, observed) = match self.observed_placement(id, entry.verify_float) {
                Ok(observation) => observation,
                // The overlay still stands in for it. It has to be right once it shows up.
                Err(_) if self.late.contains(id) => {
                    entry.due_ms = now_ms.saturating_add(NORMAL_SETTLE_DELAY_MS);
                    self.settle_queue.insert(id, entry);
                    continue;
                }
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
            // One or two pixels are worth one try. An app that insists on them keeps
            // them. After a change of display, Windows may still correct the size.
            let settled = entry.corrected_once || (entry.transferred && !entry.rechecked_transfer);
            if target == observed || (settled && Self::bounds_match(target, observed)) {
                if entry.transferred && !entry.corrected_once && !entry.rechecked_transfer {
                    entry.rechecked_transfer = true;
                    entry.exiting_fullscreen = false;
                    entry.due_ms = now_ms.saturating_add(TRANSFER_RECHECK_DELAY_MS);
                    self.settle_queue.insert(id, entry);
                }
                actions.push(SettleAction::Matched { window: id });
                continue;
            }

            if entry.corrected_once {
                // Floating windows can enforce their own frame (DPI scaling, cell snapping,
                // or app-enforced minimums). Remember the actual frame instead of looping.
                if entry.verify_float && self.model.accept_float_bounds(id, observed) {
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

            // Do not overwrite an app that entered native fullscreen while a non-exit settle
            // check was pending.
            if !entry.exiting_fullscreen
                && let Some(spec) = self
                    .model
                    .window(id)
                    .and_then(|w| self.model.monitor_spec(w.monitor))
                && self
                    .backend
                    .is_window_fullscreen(fp.hwnd, spec.monitor_rect, spec.work_rect)
            {
                actions.push(SettleAction::SkippedMode { window: id });
                continue;
            }

            // Bounded single retry: apply final bounds once and mark `corrected_once = true`.
            let result = if entry.preserve_float_size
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
        self.misplaced.clear();
        self.late.clear();
        self.pace.clear();
        self.drop_hidden_work();
        self.recovery.restore_all(&mut self.backend)
    }
}

fn workspace_tracks(
    transition: &ModelTransition,
    monitor: usize,
    offset: (i32, i32),
    style: AnimationStyle,
    zoom_start_percent: u8,
    is_stationary: impl Fn(WindowId) -> bool,
    override_for: impl Fn(WindowId) -> (Option<AnimationStyle>, bool),
) -> Vec<TrackTarget> {
    let here = (0, 0);
    if offset == here {
        return Vec::new();
    }
    let stays_put = |id: WindowId| {
        is_stationary(id)
            && transition
                .before
                .iter()
                .any(|p| p.monitor == monitor && p.window == id)
            && transition
                .after
                .iter()
                .any(|p| p.monitor == monitor && p.window == id)
    };
    let mut tracks = Vec::new();
    for (tiles, is_outgoing, from, to) in [
        (&transition.before, true, here, (-offset.0, -offset.1)),
        (&transition.after, false, offset, here),
    ] {
        for tile in tiles.iter().filter(|p| p.monitor == monitor) {
            if stays_put(tile.window) {
                continue;
            }
            let (ov, no_anim) = override_for(tile.window);
            let win_style = if no_anim {
                AnimationStyle::None
            } else {
                ov.unwrap_or(style)
            };
            let base = Pose::opaque(tile.rect);
            if win_style == AnimationStyle::None {
                // Outgoing window vanishes immediately; incoming snaps directly to target.
                if !is_outgoing {
                    tracks.push(TrackTarget {
                        window: tile.window,
                        start: base,
                        end: base,
                        native_scale: false,
                    });
                }
                continue;
            }
            let pose = |shift: (i32, i32)| {
                if shift == here {
                    return base;
                }
                match win_style {
                    AnimationStyle::Slide => base.shifted(shift.0, shift.1),
                    AnimationStyle::Fade => Pose::new(tile.rect, 0),
                    AnimationStyle::Zoom => {
                        let alpha = if is_outgoing { 0 } else { 255 };
                        Pose::scaled_from_center(tile.rect, zoom_start_percent, alpha)
                    }
                    AnimationStyle::PopIn => {
                        Pose::scaled_from_center(tile.rect, zoom_start_percent, 0)
                    }
                    AnimationStyle::None => base,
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
    for tile in transition
        .after
        .iter()
        .filter(|p| p.monitor == monitor && stays_put(p.window))
    {
        let pose = Pose::opaque(tile.rect);
        tracks.push(TrackTarget {
            window: tile.window,
            start: pose,
            end: pose,
            native_scale: false,
        });
    }
    tracks
}

fn scratchpad_tracks(
    model: &WorkspaceModel,
    transition: &ModelTransition,
    motion: &MotionSection,
    override_for: impl Fn(WindowId) -> (Option<AnimationStyle>, bool),
) -> Vec<TrackTarget> {
    let mut affected = Vec::new();
    let mut mark = |m: usize| {
        if !affected.contains(&m) {
            affected.push(m);
        }
    };
    for tile in &transition.after {
        if !transition.before.iter().any(|b| b.window == tile.window) {
            mark(tile.monitor);
        }
    }
    for tile in &transition.before {
        if !transition.after.iter().any(|a| a.window == tile.window) {
            mark(tile.monitor);
        }
    }
    if affected.is_empty() {
        return Vec::new();
    }
    let area_of = |monitor: usize| {
        model
            .monitor_spec(monitor)
            .map_or(Rect::default(), |s| s.work_rect)
    };
    let mut tracks = Vec::new();
    // Keep stationary siblings visible on the stage while the scratchpad animates above them.
    for tile in transition
        .after
        .iter()
        .filter(|t| affected.contains(&t.monitor))
    {
        let was_visible = transition.before.iter().any(|b| b.window == tile.window);
        let end = Pose::opaque(tile.rect);
        let start = if was_visible {
            end
        } else {
            let (ov, no_anim) = override_for(tile.window);
            let style = if no_anim {
                AnimationStyle::None
            } else {
                ov.unwrap_or(motion.scratchpad_style)
            };
            Pose::enter_for_style(
                tile.rect,
                area_of(tile.monitor),
                style,
                motion.zoom_start_percent,
                true,
            )
            .unwrap_or(end)
        };
        tracks.push(TrackTarget {
            window: tile.window,
            start,
            end,
            native_scale: false,
        });
    }
    // Hidden scratchpads animate out on top of stationary siblings.
    for tile in transition.before.iter().filter(|t| {
        affected.contains(&t.monitor) && !transition.after.iter().any(|a| a.window == t.window)
    }) {
        let (ov, no_anim) = override_for(tile.window);
        let style = if no_anim {
            AnimationStyle::None
        } else {
            ov.unwrap_or(motion.scratchpad_style)
        };
        if let Some(end) = Pose::exit_for_style(
            tile.rect,
            area_of(tile.monitor),
            style,
            motion.zoom_start_percent,
            true,
        ) {
            tracks.push(TrackTarget {
                window: tile.window,
                start: Pose::opaque(tile.rect),
                end,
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

/// The other windows stay where they are until the one that fills the display covers them.
fn stay_below_fullscreen(tracks: &mut Vec<TrackTarget>, transition: &ModelTransition) {
    let covered: Vec<_> = transition
        .before
        .iter()
        .filter(|tile| !transition.after.iter().any(|t| t.window == tile.window))
        .map(|tile| TrackTarget {
            window: tile.window,
            start: Pose::opaque(tile.rect),
            end: Pose::opaque(tile.rect),
            native_scale: false,
        })
        .collect();
    if !tracks.is_empty() {
        tracks.splice(0..0, covered);
    }
}

fn reflow_tracks(
    model: Option<&WorkspaceModel>,
    transition: &ModelTransition,
    kind: TransitionKind,
    closing_window: Option<WindowId>,
    motion: &MotionSection,
    override_for: impl Fn(WindowId) -> (Option<AnimationStyle>, bool),
) -> Vec<TrackTarget> {
    let mut changed = Vec::new();
    let mut mark = |monitor: usize| {
        if !changed.contains(&monitor) {
            changed.push(monitor);
        }
    };
    for tile in &transition.after {
        if !transition.before.contains(tile) {
            mark(tile.monitor);
            if let Some(before) = transition.before.iter().find(|b| b.window == tile.window)
                && before.monitor != tile.monitor
            {
                mark(before.monitor);
                if let Some(model) = model {
                    let way = Rect::from_ltrb(
                        before.rect.left().min(tile.rect.left()),
                        before.rect.top().min(tile.rect.top()),
                        before.rect.right().max(tile.rect.right()),
                        before.rect.bottom().max(tile.rect.bottom()),
                    );
                    for monitor in 0..model.monitor_count() {
                        if model
                            .monitor_spec(monitor)
                            .is_some_and(|spec| spec.work_rect.overlaps(way))
                        {
                            mark(monitor);
                        }
                    }
                }
            }
        }
    }
    if let Some(closed) = closing_window
        && let Some(before) = transition.before.iter().find(|p| p.window == closed)
    {
        mark(before.monitor);
    }
    let area_of = |monitor: usize| {
        model
            .and_then(|m| m.monitor_spec(monitor))
            .map_or(Rect::default(), |s| s.work_rect)
    };
    let mut tracks: Vec<_> = transition
        .after
        .iter()
        .filter(|p| changed.contains(&p.monitor))
        .map(|after| {
            let (ov, no_anim) = override_for(after.window);
            let end = Pose::opaque(after.rect);
            let (start, intentional_scale) = match transition
                .before
                .iter()
                .find(|b| b.window == after.window)
            {
                Some(before) if before.rect == after.rect && before.monitor == after.monitor => {
                    (end, false)
                }
                Some(before) => {
                    let style = if no_anim {
                        AnimationStyle::None
                    } else {
                        ov.unwrap_or(motion.move_style)
                    };
                    match style {
                        AnimationStyle::Slide => (Pose::opaque(before.rect), false),
                        AnimationStyle::None => (end, false),
                        AnimationStyle::Fade => (Pose::new(after.rect, 0), false),
                        AnimationStyle::Zoom => (
                            Pose::scaled_from_center(after.rect, motion.zoom_start_percent, 255),
                            true,
                        ),
                        AnimationStyle::PopIn => (
                            Pose::scaled_from_center(after.rect, motion.zoom_start_percent, 0),
                            true,
                        ),
                    }
                }
                None if kind == TransitionKind::Open => {
                    let style = if no_anim {
                        AnimationStyle::None
                    } else {
                        ov.unwrap_or(motion.open_style)
                    };
                    let start = Pose::enter_for_style(
                        after.rect,
                        area_of(after.monitor),
                        style,
                        motion.zoom_start_percent,
                        false,
                    )
                    .unwrap_or(end);
                    let is_zoom = matches!(style, AnimationStyle::Zoom | AnimationStyle::PopIn);
                    (start, is_zoom)
                }
                None => (end, false),
            };
            TrackTarget {
                window: after.window,
                start,
                end,
                // Existing apps reflow at native text size during slides. Intentional zoom/pop-in
                // animations keep GPU center scaling.
                native_scale: !intentional_scale
                    && (kind.uses_native_scale_crop()
                        || (start.alpha == 255
                            && (start.rect.width != end.rect.width
                                || start.rect.height != end.rect.height))),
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
    // Optional GPU close animation using retained WGC still, rendered in front of reflowing
    // neighbors so it fades/zooms/slides out smoothly above them.
    if motion.close_ms > 0
        && let Some(closed) = closing_window
        && let Some(before) = transition.before.iter().find(|p| p.window == closed)
    {
        let (ov, no_anim) = override_for(closed);
        let style = if no_anim {
            AnimationStyle::None
        } else {
            ov.unwrap_or(motion.close_style)
        };
        if let Some(end) = Pose::exit_for_style(
            before.rect,
            area_of(before.monitor),
            style,
            motion.zoom_start_percent,
            false,
        ) {
            tracks.push(TrackTarget {
                window: closed,
                start: Pose::opaque(before.rect),
                end,
                native_scale: false,
            });
        }
    }
    tracks
}

/// Both workspaces move by `offset`, like in a switch without an app. `resting` tells
/// where a window of the new workspace was before it had to make room.
fn slide_workspaces(
    tracks: &mut Vec<TrackTarget>,
    transition: &ModelTransition,
    monitor: usize,
    offset: (i32, i32),
    resting: impl Fn(&TilePlacement) -> Option<Rect>,
) {
    let here = |p: &&TilePlacement| p.monitor == monitor;
    let has = |tiles: &[TilePlacement], id| tiles.iter().any(|p| p.window == id);
    for tile in transition.after.iter().filter(here) {
        if !has(&transition.before, tile.window)
            && let Some(track) = tracks.iter_mut().find(|t| t.window == tile.window)
        {
            let rect = resting(tile).unwrap_or(tile.rect);
            track.start = Pose::opaque(rect).shifted(offset.0, offset.1);
            track.native_scale = false;
        }
    }
    let leavers: Vec<_> = transition
        .before
        .iter()
        .filter(here)
        .filter(|p| !has(&transition.after, p.window))
        .map(|p| TrackTarget {
            window: p.window,
            start: Pose::opaque(p.rect),
            end: Pose::opaque(p.rect).shifted(-offset.0, -offset.1),
            native_scale: false,
        })
        .collect();
    if !tracks.is_empty() {
        tracks.splice(0..0, leavers);
    }
}

/// Windows that are gone afterwards fade out in place, below everything that moves.
fn add_leavers(
    tracks: &mut Vec<TrackTarget>,
    transition: &ModelTransition,
    is_seen: impl Fn(WindowId) -> bool,
) {
    let moves_on = |monitor| {
        let stays = |p: &TilePlacement| tracks.iter().any(|t| t.window == p.window);
        transition
            .after
            .iter()
            .any(|p| p.monitor == monitor && stays(p))
    };
    let leavers: Vec<_> = transition
        .before
        .iter()
        .filter(|b| !transition.after.iter().any(|a| a.window == b.window))
        .filter(|b| !tracks.iter().any(|t| t.window == b.window))
        .filter(|b| moves_on(b.monitor) && is_seen(b.window))
        .map(|b| TrackTarget {
            window: b.window,
            start: Pose::opaque(b.rect),
            end: Pose::new(b.rect, 0),
            native_scale: false,
        })
        .collect();
    tracks.splice(0..0, leavers);
}

fn classify_transition(
    command: ManagerCommand,
    transition: &ModelTransition,
    focused_is_floating: bool,
) -> TransitionKind {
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
        | ManagerCommand::DropOnWorkspace { .. }
        | ManagerCommand::SwapDirection { .. }
        | ManagerCommand::MoveDirection { .. }
            if transition.focused_monitor_before != transition.focused_monitor_after =>
        {
            TransitionKind::MonitorTransfer
        }
        ManagerCommand::MoveAndFollow { .. } | ManagerCommand::DropOnWorkspace { .. } => {
            TransitionKind::MoveAndFollow
        }
        ManagerCommand::OpenWindow { .. } | ManagerCommand::OpenSwallowing { .. } => {
            TransitionKind::Open
        }
        ManagerCommand::MoveDirection { .. } if focused_is_floating => {
            TransitionKind::SmallAdjustment
        }
        ManagerCommand::Resize { .. }
        | ManagerCommand::ResizeStep { .. }
        | ManagerCommand::ResizePx { .. }
        | ManagerCommand::CycleSize { .. }
        | ManagerCommand::CenterFloating
        | ManagerCommand::DragEdges { .. }
        | ManagerCommand::EndUserDrag => TransitionKind::SmallAdjustment,
        _ => TransitionKind::ReflowOrSwap,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Strips;

    #[test]
    fn windows_left_on_the_old_workspace_fade_out_below_the_one_that_moves() {
        let tile = |id, monitor, workspace, rect| TilePlacement {
            window: WindowId(id),
            monitor,
            workspace,
            rect,
        };
        let (left, right) = (Rect::new(0, 0, 500, 800), Rect::new(500, 0, 500, 800));
        let full = Rect::new(0, 0, 1000, 800);
        let other = Rect::new(1000, 0, 700, 800);
        let transition = ModelTransition {
            generation: 2,
            timestamp_ns: 0,
            focused_monitor_before: 0,
            focused_monitor_after: 0,
            focused_window_before: Some(WindowId(2)),
            focused_window_after: Some(WindowId(2)),
            before: vec![
                tile(1, 0, 1, left),
                tile(2, 0, 1, right),
                tile(3, 1, 1, other),
            ],
            after: vec![tile(2, 0, 2, full), tile(3, 1, 1, other)],
            strips_before: Strips::default(),
            strips_after: Strips::default(),
            visibility_changes: Vec::new(),
            reflow_suppressed_by_drag: false,
        };
        let mut tracks = reflow_tracks(
            None,
            &transition,
            TransitionKind::MoveAndFollow,
            None,
            &MotionSection::DEFAULT,
            |_| (None, false),
        );
        assert_eq!(tracks.len(), 1);
        add_leavers(&mut tracks, &transition, |_| true);
        let ids: Vec<_> = tracks.iter().map(|t| t.window).collect();
        assert_eq!(ids, [WindowId(1), WindowId(2)]);
        assert_eq!(
            (tracks[0].start, tracks[0].end),
            (Pose::opaque(left), Pose::new(left, 0))
        );
    }
}

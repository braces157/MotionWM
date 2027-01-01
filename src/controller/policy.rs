use super::{ManagerCommand, ModelTransition, TransitionKind, WorkspaceModel};
use crate::layout::SplitAxis;

/// A display that shows another workspace.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) struct Slide {
    pub monitor: usize,
    /// 1 if the new workspace comes from the right or from below, and -1 from the other side.
    pub direction: i32,
    pub axis: SplitAxis,
}

/// Resolve motion before dispatch changes the active workspace.
pub(crate) struct MotionIntent {
    pub(super) command: ManagerCommand,
    pub(super) slide: Option<Slide>,
}

impl MotionIntent {
    pub(crate) fn new(command: ManagerCommand, model: &WorkspaceModel) -> Self {
        let command = command.resolved(model);
        let slide = command
            .workspace_switch(model)
            .and_then(|(monitor, workspace)| {
                let old = model.active_workspace(monitor)?;
                Some(Slide {
                    monitor,
                    direction: (i32::from(workspace) - i32::from(old)).signum(),
                    axis: model.workspace_axis(monitor),
                })
            });
        Self { command, slide }
    }

    #[cfg(windows)]
    pub(crate) fn workspace_area(&self, model: &WorkspaceModel) -> Option<crate::layout::Rect> {
        Some(model.monitor_spec(self.slide?.monitor)?.work_rect)
    }
}

/// Placement sees the effective command (a canceled drop becomes EndUserDrag).
/// Foreground suppression sees the original command and the pre-dispatch route.
pub(crate) enum FocusPolicy {
    Workspace,
    Route(isize),
    Follow,
    Explicit,
    Navigation(bool),
    Drop(bool),
    Removal {
        window_changed: bool,
        focus_changed: bool,
    },
    Passive,
}

impl FocusPolicy {
    pub(crate) fn after(command: ManagerCommand, transition: &ModelTransition) -> Self {
        use ManagerCommand::*;
        let window_changed = transition.focused_window_before != transition.focused_window_after;
        let focus_changed =
            window_changed || transition.focused_monitor_before != transition.focused_monitor_after;
        match command {
            SwitchWorkspace { .. }
            | MoveWorkspace { .. }
            | RecentWorkspace
            | SendToWorkspace { .. }
            | ViewTag { .. }
            | ViewAllTags { .. }
            | ToggleViewTag { .. }
            | SetWindowTag { .. }
            | SetWindowAllTags
            | ToggleWindowTag { .. }
            | RecentTagView
            | ToggleScratchpad { .. }
            | MoveToScratchpad
            | CycleScratchpad { .. }
            | BindScratchpad { .. }
            | ToggleSpecialWorkspace
            | MoveToSpecialWorkspace => Self::Workspace,
            RouteWindow { handle, .. } | RouteWindowTags { handle, .. } => Self::Route(handle.hwnd),
            CycleStack { .. } | MoveAndFollow { .. } | DropOnWorkspace { .. } => Self::Follow,
            Stack(_) | Unstack | FocusWindow { .. } => Self::Explicit,
            FocusDirection { .. }
            | ScrollStrip { .. }
            | MoveDirection { .. }
            | MoveToSlot { .. }
            | SwapDirection { .. }
            | SwapMaster
            | CenterFloating
            | Column(
                crate::model::ColumnChange::MoveFirst | crate::model::ColumnChange::MoveLast,
            )
            | ToggleFloating
            | TogglePin
            | ToggleFullscreen
            | ToggleMaximizeEdges
            | ToggleMinimized => Self::Navigation(focus_changed),
            ToggleFocusFloating
            | CycleFloating { .. }
            | CycleFocus { .. }
            | FocusRecentWindow
            | Column(
                crate::model::ColumnChange::FocusFirst | crate::model::ColumnChange::FocusLast,
            ) if focus_changed => Self::Navigation(true),
            ToggleFocusFloating
            | CycleFloating { .. }
            | CycleFocus { .. }
            | FocusRecentWindow
            | Column(
                crate::model::ColumnChange::FocusFirst | crate::model::ColumnChange::FocusLast,
            ) => Self::Passive,
            DropTile { .. } => Self::Drop(focus_changed),
            CloseWindow { .. } | CloseAll | MinimizeWindow { .. } => Self::Removal {
                window_changed,
                focus_changed,
            },
            _ => Self::Passive,
        }
    }

    /// Respect the foreground at placement time, before cloaking outgoing windows.
    /// The second value permits desktop fallback when the workspace is empty.
    pub(crate) fn placement(
        &self,
        kind: TransitionKind,
        foreground: impl FnOnce() -> Option<isize>,
    ) -> (bool, bool) {
        match *self {
            Self::Workspace => (true, true),
            Self::Route(hwnd) => (foreground() == Some(hwnd), true),
            Self::Follow | Self::Explicit | Self::Navigation(_) => (true, false),
            Self::Drop(_) => (kind != TransitionKind::SmallAdjustment, false),
            Self::Removal { window_changed, .. } => (window_changed, false),
            Self::Passive => (false, false),
        }
    }

    #[cfg(windows)]
    pub(crate) fn suppress_foreground(&self, background_route: bool) -> bool {
        match *self {
            Self::Workspace | Self::Follow => true,
            Self::Route(_) => !background_route,
            Self::Navigation(changed)
            | Self::Drop(changed)
            | Self::Removal {
                focus_changed: changed,
                ..
            } => changed,
            Self::Explicit | Self::Passive => false,
        }
    }
}

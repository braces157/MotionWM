use crate::layout::{Direction, Rect, ResizeAxis, WindowId};
use crate::model::{
    HandleFingerprint, LayoutMode, ModelError, ModelTransition, WorkspaceModel, diff_visibility,
};

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ManagerCommand {
    FloatRefusing {
        window: WindowId,
        actual: Rect,
    },
    RecentWorkspace,
    MoveWorkspace {
        monitor: usize,
    },
    SaveLayout,
    LoadLayout,
    SendToWorkspace {
        monitor: Option<usize>,
        workspace: u8,
    },
    RouteWindow {
        window: WindowId,
        handle: HandleFingerprint,
        monitor: usize,
        workspace: u8,
    },
    Stack(Direction),
    CycleStack {
        reverse: bool,
    },
    Unstack,
    Preselect(Option<Direction>),
    Layout(Option<LayoutMode>),
    OpenWindow {
        window: WindowId,
        handle: Option<HandleFingerprint>,
        monitor: Option<usize>,
        workspace: Option<u8>,
        floating: Option<Rect>,
    },
    /// An app has told how small its window can get, after the window has opened.
    LearnMinimum {
        window: WindowId,
        size: (i32, i32),
    },
    CloseWindow {
        window: Option<WindowId>,
    },
    FocusWindow {
        window: WindowId,
    },
    FocusDirection {
        direction: Direction,
    },
    /// Final slot of a queued run of adjacent swaps on one row or column.
    MoveToSlot {
        slot: usize,
    },
    MoveDirection {
        direction: Direction,
    },
    CycleLayout {
        reverse: bool,
    },
    SwapDirection {
        direction: Direction,
    },
    Resize {
        axis: ResizeAxis,
        delta_percent: i32,
    },
    SwitchWorkspace {
        monitor: Option<usize>,
        workspace: u8,
    },
    /// Atomic move-and-follow: moves window and follows focus in one generation.
    MoveAndFollow {
        window: Option<WindowId>,
        monitor: Option<usize>,
        workspace: u8,
    },
    ToggleFloating,
    ToggleFullscreen,
    SetNativeFullscreen {
        window: WindowId,
        active: bool,
    },
    ToggleMinimized,
    MinimizeWindow {
        window: WindowId,
    },
    ToggleSplitAxis,
    SetLayoutMode {
        monitor: usize,
        workspace: u8,
        mode: LayoutMode,
    },
    TogglePause,
    BeginUserDrag {
        window: WindowId,
    },
    EndUserDrag,
    /// End a native mouse move over a physical desktop coordinate.
    DropTile {
        x: i32,
        y: i32,
    },
    RemoveMonitor {
        monitor: usize,
    },
}

impl ManagerCommand {
    pub(crate) fn scroll_step(self, model: &WorkspaceModel) -> Option<(usize, i32)> {
        match self {
            Self::FocusDirection { direction } => model.scroll_step(direction),
            _ => None,
        }
    }
    /// A native foreground change can select an exact window on an inactive workspace.
    pub fn workspace_switch(self, model: &WorkspaceModel) -> Option<(usize, u8)> {
        match self {
            Self::RecentWorkspace => model
                .recent_workspace()
                .map(|n| (model.focused_monitor(), n)),
            Self::SwitchWorkspace { monitor, workspace } => Some((
                monitor.unwrap_or_else(|| model.focused_monitor()),
                workspace,
            )),
            Self::FocusWindow { window } => {
                let win = model.window(window)?;
                (model.active_workspace(win.monitor)? != win.workspace)
                    .then_some((win.monitor, win.workspace))
            }
            _ => None,
        }
    }
}

/// Executes high-level manager commands against `WorkspaceModel`, producing one
/// immutable `ModelTransition` per command.
pub struct CommandDispatcher;

impl CommandDispatcher {
    pub fn dispatch(
        model: &mut WorkspaceModel,
        command: ManagerCommand,
        timestamp_ns: u64,
    ) -> Result<ModelTransition, ModelError> {
        let focused_monitor_before = model.focused_monitor();
        let focused_window_before = model.focused_window();
        let mut before = Vec::new();
        model.collect_visible_placements(&mut before);

        let mut reflow_suppressed_by_drag = false;

        // While paused, only TogglePause and explicit window close/drag-end are applied.
        if model.is_paused()
            && !matches!(
                command,
                ManagerCommand::TogglePause
                    | ManagerCommand::CloseWindow { window: Some(_) }
                    | ManagerCommand::SetNativeFullscreen { .. }
                    | ManagerCommand::EndUserDrag
                    | ManagerCommand::DropTile { .. }
            )
        {
            let generation = model.bump_generation();
            return Ok(ModelTransition {
                generation,
                timestamp_ns,
                focused_monitor_before,
                focused_monitor_after: model.focused_monitor(),
                focused_window_before,
                focused_window_after: model.focused_window(),
                after: before.clone(),
                before,
                visibility_changes: Vec::new(),
                reflow_suppressed_by_drag: false,
            });
        }

        match command {
            ManagerCommand::MoveWorkspace { monitor } => model.move_workspace(monitor)?,
            ManagerCommand::SaveLayout => model.save_layout(),
            ManagerCommand::FloatRefusing { window, actual } => {
                model.float_refusing_window(window, actual);
            }
            ManagerCommand::RecentWorkspace => {
                if let Some(n) = model.recent_workspace() {
                    model.switch_workspace(None, n)?;
                }
            }
            ManagerCommand::SendToWorkspace { monitor, workspace } => {
                model.move_to(None, monitor, workspace, false)?
            }
            ManagerCommand::RouteWindow {
                window,
                handle,
                monitor,
                workspace,
            } => model.open_at(
                window,
                Some(handle),
                Some(monitor),
                Some(workspace),
                None,
                false,
            )?,
            ManagerCommand::Stack(_)
            | ManagerCommand::Unstack
            | ManagerCommand::CycleStack { .. }
            | ManagerCommand::Preselect(_)
            | ManagerCommand::LoadLayout
            | ManagerCommand::Layout(_)
            | ManagerCommand::CycleLayout { .. }
            | ManagerCommand::SetLayoutMode { .. }
            | ManagerCommand::ToggleSplitAxis
                if model.dragging_window().is_some() =>
            {
                reflow_suppressed_by_drag = true
            }
            ManagerCommand::LoadLayout => model.load_layout(),
            ManagerCommand::Stack(direction) => model.stack(direction)?,
            ManagerCommand::CycleStack { reverse } => model.cycle_stack(reverse)?,
            ManagerCommand::Unstack => model.unstack()?,
            ManagerCommand::Preselect(direction) => model.preselect(direction),
            ManagerCommand::Layout(mode) => {
                let m = model.focused_monitor();
                let n = model.active_workspace(m).unwrap();
                if let Some(mode) = mode {
                    model.set_workspace_layout_mode(m, n, mode)?;
                } else {
                    model.reset_layout(m, n);
                }
            }
            ManagerCommand::OpenWindow {
                window,
                handle,
                monitor,
                workspace,
                floating,
            } => {
                model.open_window(window, handle, monitor, workspace, floating)?;
            }
            ManagerCommand::LearnMinimum { window, size } => {
                model.set_min_size(window, Some(size))?;
            }
            ManagerCommand::CloseWindow { window } => {
                let _ = model.close_window(window)?;
            }
            ManagerCommand::FocusWindow { window } => {
                model.focus_window(window)?;
            }
            ManagerCommand::FocusDirection { direction } => {
                model.focus_direction_from(direction, Some(&before))?;
            }
            ManagerCommand::MoveToSlot { slot } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.move_to_slot(slot)?;
                }
            }
            ManagerCommand::MoveDirection { direction } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.move_direction(direction)?;
                }
            }
            ManagerCommand::CycleLayout { reverse } => {
                let monitor = model.focused_monitor();
                let workspace = model.active_workspace(monitor).expect("focused monitor");
                let current = model
                    .workspace_layout_mode(monitor, workspace)
                    .expect("active workspace");
                model.set_workspace_layout_mode(monitor, workspace, current.cycle(reverse))?;
            }
            ManagerCommand::SwapDirection { direction } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.swap_direction(direction)?;
                }
            }
            ManagerCommand::Resize {
                axis,
                delta_percent,
            } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.resize_focused(axis, delta_percent)?;
                }
            }
            ManagerCommand::SwitchWorkspace { monitor, workspace } => {
                model.switch_workspace(monitor, workspace)?;
            }
            ManagerCommand::MoveAndFollow {
                window,
                monitor,
                workspace,
            } => {
                model.move_and_follow(window, monitor, workspace)?;
            }
            ManagerCommand::ToggleFloating => {
                model.toggle_floating()?;
            }
            ManagerCommand::ToggleFullscreen => {
                model.toggle_fullscreen()?;
            }
            ManagerCommand::SetNativeFullscreen { window, active } => {
                let _ = model.set_native_fullscreen(window, active)?;
            }
            ManagerCommand::MinimizeWindow { window } => model.minimize_window(window)?,
            ManagerCommand::ToggleMinimized => {
                model.toggle_minimized()?;
            }
            ManagerCommand::ToggleSplitAxis => {
                model.toggle_split_axis();
            }
            ManagerCommand::SetLayoutMode {
                monitor,
                workspace,
                mode,
            } => {
                model.set_workspace_layout_mode(monitor, workspace, mode)?;
            }
            ManagerCommand::TogglePause => {
                model.set_paused(!model.is_paused());
            }
            ManagerCommand::BeginUserDrag { window } => {
                model.begin_user_drag(window)?;
                reflow_suppressed_by_drag = true;
            }
            ManagerCommand::EndUserDrag => {
                model.end_user_drag();
            }
            ManagerCommand::DropTile { x, y } => {
                if let Some(window) = model.dragging_window() {
                    model.end_user_drag();
                    if !model.is_paused() && before.iter().any(|tile| tile.window == window) {
                        model.drop_tile(window, x, y)?;
                    }
                }
            }
            ManagerCommand::RemoveMonitor { monitor } => {
                let _ = model.remove_monitor(monitor)?;
            }
        }

        model.refresh_layouts();
        let generation = model.bump_generation();
        let mut after = Vec::new();
        model.collect_visible_placements(&mut after);
        let mut visibility_changes = diff_visibility(&before, &after);
        if let ManagerCommand::RouteWindow { window, .. } = command
            && !after.iter().any(|p| p.window == window)
        {
            use crate::layout::{Visibility, VisibilityChange};
            visibility_changes.push(VisibilityChange {
                window,
                before: Visibility::Visible,
                after: Visibility::Hidden,
            });
        }

        Ok(ModelTransition {
            generation,
            timestamp_ns,
            focused_monitor_before,
            focused_monitor_after: model.focused_monitor(),
            focused_window_before,
            focused_window_after: model.focused_window(),
            before,
            after,
            visibility_changes,
            reflow_suppressed_by_drag,
        })
    }
}

use crate::layout::{Direction, Rect, ResizeAxis, WindowId};
use crate::model::{
    ColumnChange, HandleFingerprint, LayoutMode, ModelError, ModelTransition, TagMask,
    WorkspaceModel, diff_visibility,
};

/// Which monitor a direct monitor command targets.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum MonitorTarget {
    Index(usize),
    Direction(Direction),
    Step { forward: bool },
}

/// What a direct monitor command does on the target monitor's active workspace.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum MonitorAction {
    Focus,
    MoveAndFollow,
    Send,
}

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
    /// Route a newly discovered window to one or more tags in `style = "tags"`.
    RouteWindowTags {
        window: WindowId,
        handle: HandleFingerprint,
        monitor: usize,
        tags: TagMask,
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
    /// Close all active (non-pinned) windows on the active workspace (or focused special workspace).
    CloseAll,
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
    /// Swap the focused tiled window with the master (first) slot.
    SwapMaster,
    /// Increase or decrease master window count (`nmaster`) on the active workspace.
    AdjustMasterCount {
        delta: i8,
    },
    /// Set master window count (`nmaster`, clamped `1..=8`) on the active workspace.
    SetMasterCount {
        count: u8,
    },
    /// Toggle borderless-in-tile fake fullscreen on the focused window.
    ToggleFakeFullscreen,
    /// Swallow `terminal` into `child`'s slot until `child` closes.
    SwallowWindow {
        terminal: WindowId,
        child: WindowId,
    },
    /// Open `window` directly into `terminal`'s slot in one atomic transition, hiding `terminal`
    /// until `window` closes.
    OpenSwallowing {
        terminal: WindowId,
        window: WindowId,
        handle: HandleFingerprint,
    },
    /// Focus another monitor's active workspace, or move/send the focused window there directly.
    TargetMonitor {
        target: MonitorTarget,
        action: MonitorAction,
    },
    Resize {
        axis: ResizeAxis,
        delta_percent: i32,
    },
    /// Resize the focused window (tiled or floating) by its configured step amount.
    ResizeStep {
        axis: ResizeAxis,
        grow: bool,
    },
    /// Resize the focused window (tiled or floating) by a DPI-scaled logical pixel delta.
    ResizePx {
        axis: ResizeAxis,
        delta_px: i32,
    },
    /// Cycle the focused window (tiled or floating) through its configured size presets.
    CycleSize {
        axis: ResizeAxis,
        reverse: bool,
    },
    /// Another width or place for the focused column of a strip.
    Column(ColumnChange),
    /// The user turns the wheel over a strip.
    ScrollStrip {
        monitor: usize,
        steps: i32,
    },
    SwitchWorkspace {
        monitor: Option<usize>,
        workspace: u8,
    },
    /// The workspace before or after the one that a display shows. The focused window can
    /// come along.
    StepWorkspace {
        monitor: Option<usize>,
        forward: bool,
        takes_window: bool,
    },
    /// Send the focused window to the previous or next workspace without following it.
    SendStepWorkspace {
        monitor: Option<usize>,
        forward: bool,
    },
    /// View exclusively `tag` (`1..=10`) on the target monitor (`style = "tags"`).
    ViewTag {
        monitor: Option<usize>,
        tag: u8,
    },
    /// View all tags simultaneously on the target monitor (`style = "tags"`).
    ViewAllTags {
        monitor: Option<usize>,
    },
    /// Toggle `tag` in/out of the viewed tag bitmask without leaving zero tags viewed.
    ToggleViewTag {
        monitor: Option<usize>,
        tag: u8,
    },
    /// Assign the focused window exclusively to `tag` without following (`style = "tags"`).
    SetWindowTag {
        monitor: Option<usize>,
        tag: u8,
    },
    /// Assign the focused window to all tags on its monitor (`style = "tags"`).
    SetWindowAllTags,
    /// Toggle `tag` on `window` (or focused window) without leaving zero tags assigned.
    ToggleWindowTag {
        window: Option<WindowId>,
        tag: u8,
    },
    /// Toggle back to the previously viewed tag bitmask on the focused monitor.
    RecentTagView,
    /// Atomic move-and-follow: moves window and follows focus in one generation.
    MoveAndFollow {
        window: Option<WindowId>,
        monitor: Option<usize>,
        workspace: u8,
    },
    /// The user drops a window on a workspace in the overview.
    DropOnWorkspace {
        window: WindowId,
        monitor: usize,
        workspace: u8,
        /// Where the pointer and the upper left corner of the window are, once the display
        /// shows this workspace.
        at: (i32, i32),
        corner: (i32, i32),
    },
    ToggleFloating,
    TogglePin,
    ToggleScratchpad {
        slot: Option<u16>,
    },
    MoveToScratchpad,
    CycleScratchpad {
        reverse: bool,
    },
    BindScratchpad {
        slot: u16,
        window: WindowId,
        show: bool,
    },
    ToggleSpecialWorkspace,
    MoveToSpecialWorkspace,
    ToggleFocusFloating,
    CycleFloating {
        reverse: bool,
    },
    /// Cycle focus across all focusable windows (tiled and floating) on the active workspace.
    CycleFocus {
        reverse: bool,
    },
    /// Toggle focus to the previously focused window on the active workspace.
    FocusRecentWindow,
    /// Re-center the focused floating window inside the monitor's usable work area.
    CenterFloating,
    ToggleFullscreen,
    /// Explicitly enter or exit managed fullscreen for a specific window (e.g., `start_fullscreen`
    /// rules on routed windows that do not take focus).
    SetFullscreen {
        window: WindowId,
        active: bool,
    },
    /// Maximize the focused window to the monitor work area edges (zero outer gaps, bars visible).
    ToggleMaximizeEdges,
    SetNativeFullscreen {
        window: WindowId,
        active: bool,
    },
    ToggleMinimized,
    MinimizeWindow {
        window: WindowId,
    },
    ToggleSplitAxis,
    ToggleMonocle,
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
    /// The user drags one side of a tile, or two at a corner. Each goes to a place on the
    /// desktop, and the neighbors behind it follow.
    DragEdges {
        window: WindowId,
        edges: DraggedEdges,
    },
    RemoveMonitor {
        monitor: usize,
    },
}

/// Up to one side for each axis, and where it goes.
pub type DraggedEdges = [Option<(Direction, i32)>; 2];

impl ManagerCommand {
    /// The command that this one stands for right now. Some depend on where the user is, like
    /// a step to the next workspace.
    pub(crate) fn resolved(self, model: &WorkspaceModel) -> Self {
        let step = |monitor: Option<usize>, forward, takes_window| {
            let shown = monitor.unwrap_or_else(|| model.focused_monitor());
            let workspace = model.next_workspace(shown, forward)?;
            Some(if takes_window {
                Self::MoveAndFollow {
                    window: None,
                    monitor,
                    workspace,
                }
            } else {
                Self::SwitchWorkspace { monitor, workspace }
            })
        };
        let nearest = |monitor: Option<usize>, workspace| {
            model.nearest_workspace(
                monitor.unwrap_or_else(|| model.focused_monitor()),
                workspace,
            )
        };
        match self {
            Self::StepWorkspace {
                monitor,
                forward,
                takes_window,
            } => step(monitor, forward, takes_window).unwrap_or(self),
            Self::SendStepWorkspace { monitor, forward } => {
                let shown = monitor.unwrap_or_else(|| model.focused_monitor());
                model
                    .next_workspace(shown, forward)
                    .map_or(self, |workspace| Self::SendToWorkspace {
                        monitor,
                        workspace,
                    })
            }
            Self::TargetMonitor { target, action } => {
                let Some(dst_mon) = model.target_monitor(target) else {
                    return self;
                };
                let Some(workspace) = model.active_workspace(dst_mon) else {
                    return self;
                };
                match action {
                    MonitorAction::Focus => Self::SwitchWorkspace {
                        monitor: Some(dst_mon),
                        workspace,
                    },
                    MonitorAction::MoveAndFollow => Self::MoveAndFollow {
                        window: None,
                        monitor: Some(dst_mon),
                        workspace,
                    },
                    MonitorAction::Send => Self::SendToWorkspace {
                        monitor: Some(dst_mon),
                        workspace,
                    },
                }
            }
            Self::FocusDirection { direction } if model.leaves_workspace(direction, false) => {
                step(None, direction == Direction::Down, false).unwrap_or(self)
            }
            Self::MoveDirection { direction } if model.leaves_workspace(direction, true) => {
                step(None, direction == Direction::Down, true).unwrap_or(self)
            }
            Self::SwitchWorkspace { monitor, workspace } => Self::SwitchWorkspace {
                monitor,
                workspace: nearest(monitor, workspace),
            },
            Self::SendToWorkspace { monitor, workspace } => Self::SendToWorkspace {
                monitor,
                workspace: nearest(monitor, workspace),
            },
            Self::MoveAndFollow {
                window,
                monitor,
                workspace,
            } => {
                let home = window.and_then(|w| model.window(w)).map(|w| w.monitor);
                Self::MoveAndFollow {
                    window,
                    monitor,
                    workspace: nearest(monitor.or(home), workspace),
                }
            }
            _ => self,
        }
    }

    /// A native foreground change can select an exact window on an inactive workspace.
    /// In `style = "tags"`, returns `Some` only for *disjoint* tag switches (triggering a
    /// workspace slide); overlapping tag toggles (`{1} <-> {1, 2}`) return `None` so they
    /// animate as smooth in-place reflows.
    pub fn workspace_switch(self, model: &WorkspaceModel) -> Option<(usize, u8)> {
        let tag_disjoint = |monitor: usize, target_mask: TagMask, target_primary: u8| {
            let cur = model.tag_view_mask(monitor)?;
            (!cur.intersects(target_mask)).then_some((monitor, target_primary))
        };
        match self {
            Self::RecentWorkspace => {
                let mon = model.focused_monitor();
                if model.is_tag_mode(mon) {
                    let (prev_mask, prev_primary) = model.prev_tag_view(mon)?;
                    tag_disjoint(mon, prev_mask, prev_primary)
                } else {
                    model.recent_workspace().map(|n| (mon, n))
                }
            }
            Self::RecentTagView => {
                let mon = model.focused_monitor();
                if model.is_tag_mode(mon) {
                    let (prev_mask, prev_primary) = model.prev_tag_view(mon)?;
                    tag_disjoint(mon, prev_mask, prev_primary)
                } else {
                    model.recent_workspace().map(|n| (mon, n))
                }
            }
            Self::SwitchWorkspace { monitor, workspace } => {
                let mon = monitor.unwrap_or_else(|| model.focused_monitor());
                if model.is_tag_mode(mon) {
                    tag_disjoint(mon, TagMask::single(workspace)?, workspace)
                } else {
                    Some((mon, workspace))
                }
            }
            Self::ViewTag { monitor, tag } => {
                let mon = monitor.unwrap_or_else(|| model.focused_monitor());
                if model.is_tag_mode(mon) {
                    tag_disjoint(mon, TagMask::single(tag)?, tag)
                } else {
                    Some((mon, tag))
                }
            }
            Self::ViewAllTags { .. } | Self::ToggleViewTag { .. } => None,
            Self::FocusWindow { window } => {
                let win = model.window(window)?;
                if model.is_tag_mode(win.monitor) {
                    if model.is_pinned(window) {
                        return None;
                    }
                    let tags = model.window_tags(window)?;
                    let target = tags.first_tag();
                    tag_disjoint(win.monitor, tags, target)
                } else {
                    (model.active_workspace(win.monitor)? != win.workspace)
                        .then_some((win.monitor, win.workspace))
                }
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
        let command = command.resolved(model);
        let focused_monitor_before = model.focused_monitor();
        let focused_window_before = model.focused_window();
        let mut before = Vec::new();
        model.collect_visible_placements(&mut before);
        let strips_before = model.strips();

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
                strips_after: strips_before.clone(),
                strips_before,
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
                if model.is_tag_mode(model.focused_monitor()) {
                    model.recent_tag_view()?;
                } else if let Some(n) = model.recent_workspace() {
                    model.switch_workspace(None, n)?;
                }
            }
            ManagerCommand::ViewTag { monitor, tag } => {
                model.view_tag(monitor, tag)?;
            }
            ManagerCommand::ViewAllTags { monitor } => {
                model.view_all_tags(monitor)?;
            }
            ManagerCommand::ToggleViewTag { monitor, tag } => {
                model.toggle_view_tag(monitor, tag)?;
            }
            ManagerCommand::SetWindowTag { monitor, tag } => {
                model.set_window_tag(monitor, tag)?;
            }
            ManagerCommand::SetWindowAllTags => {
                model.set_window_all_tags()?;
            }
            ManagerCommand::ToggleWindowTag { window, tag } => {
                model.toggle_window_tag(window, tag)?;
            }
            ManagerCommand::RecentTagView => {
                model.recent_tag_view()?;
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
            ManagerCommand::RouteWindowTags {
                window,
                handle,
                monitor,
                tags,
            } => model.open_with_tags(window, Some(handle), Some(monitor), tags, None, false)?,
            ManagerCommand::Stack(_)
            | ManagerCommand::Unstack
            | ManagerCommand::Column(_)
            | ManagerCommand::CycleStack { .. }
            | ManagerCommand::Preselect(_)
            | ManagerCommand::LoadLayout
            | ManagerCommand::Layout(_)
            | ManagerCommand::CycleLayout { .. }
            | ManagerCommand::SetLayoutMode { .. }
            | ManagerCommand::AdjustMasterCount { .. }
            | ManagerCommand::SetMasterCount { .. }
            | ManagerCommand::ToggleSplitAxis
            | ManagerCommand::ToggleMonocle
                if model.dragging_window().is_some() =>
            {
                reflow_suppressed_by_drag = true
            }
            ManagerCommand::LoadLayout => model.load_layout(),
            ManagerCommand::Column(change) => model.change_column(change),
            ManagerCommand::ScrollStrip { monitor, steps } => model.scroll(monitor, steps)?,
            // There is no workspace or monitor on this side.
            ManagerCommand::StepWorkspace { .. }
            | ManagerCommand::SendStepWorkspace { .. }
            | ManagerCommand::TargetMonitor { .. } => {}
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
            ManagerCommand::CloseAll => {
                for id in model.active_workspace_closable_windows() {
                    let _ = model.close_window(Some(id))?;
                }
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
                model.cycle_workspace_layout(monitor, workspace, reverse)?;
            }
            ManagerCommand::SwapDirection { direction } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.swap_direction(direction)?;
                }
            }
            ManagerCommand::SwapMaster => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.swap_master()?;
                }
            }
            ManagerCommand::AdjustMasterCount { delta } => {
                model.adjust_master_count(delta)?;
            }
            ManagerCommand::SetMasterCount { count } => {
                model.set_master_count(count)?;
            }
            ManagerCommand::ToggleFakeFullscreen => {
                model.toggle_fake_fullscreen()?;
            }
            ManagerCommand::SwallowWindow { terminal, child } => {
                model.swallow_window(terminal, child)?;
            }
            ManagerCommand::OpenSwallowing {
                terminal,
                window,
                handle,
            } => {
                model.open_swallowing(terminal, window, Some(handle))?;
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
            ManagerCommand::ResizeStep { axis, grow } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.resize_step_focused(axis, grow)?;
                }
            }
            ManagerCommand::ResizePx { axis, delta_px } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.resize_px_focused(axis, delta_px)?;
                }
            }
            ManagerCommand::CycleSize { axis, reverse } => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.cycle_size_focused(axis, reverse)?;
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
            ManagerCommand::TogglePin => {
                model.toggle_pin()?;
            }
            ManagerCommand::ToggleScratchpad { slot } => {
                let _ = model.toggle_scratchpad(slot)?;
            }
            ManagerCommand::MoveToScratchpad => {
                model.move_to_scratchpad()?;
            }
            ManagerCommand::CycleScratchpad { reverse } => {
                model.cycle_scratchpad(reverse)?;
            }
            ManagerCommand::BindScratchpad { slot, window, show } => {
                model.bind_named_scratchpad(slot, window, show)?;
            }
            ManagerCommand::ToggleSpecialWorkspace => {
                model.toggle_special_workspace()?;
            }
            ManagerCommand::MoveToSpecialWorkspace => {
                model.move_to_special_workspace()?;
            }
            ManagerCommand::ToggleFocusFloating => {
                model.toggle_focus_floating()?;
            }
            ManagerCommand::CycleFloating { reverse } => {
                model.cycle_focus_floating(reverse)?;
            }
            ManagerCommand::CycleFocus { reverse } => {
                model.cycle_focus_window(reverse)?;
            }
            ManagerCommand::FocusRecentWindow => {
                model.focus_recent_window()?;
            }
            ManagerCommand::CenterFloating => {
                if model.dragging_window().is_some() {
                    reflow_suppressed_by_drag = true;
                } else {
                    model.center_focused_floating()?;
                }
            }
            ManagerCommand::ToggleFullscreen => {
                model.toggle_fullscreen()?;
            }
            ManagerCommand::SetFullscreen { window, active } => {
                model.set_window_fullscreen(window, active)?;
            }
            ManagerCommand::ToggleMaximizeEdges => {
                model.toggle_maximize_edges()?;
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
            ManagerCommand::ToggleMonocle => {
                model.toggle_monocle();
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
            ManagerCommand::DropOnWorkspace {
                window,
                monitor,
                workspace,
                at,
                corner,
            } => model.drop_on_workspace(window, (monitor, workspace), at, corner)?,
            ManagerCommand::DragEdges { window, edges } => {
                if model.dragging_window() == Some(window) {
                    model.end_user_drag();
                }
                for (side, to) in edges.into_iter().flatten() {
                    model.drag_edge(window, side, to);
                }
            }
            ManagerCommand::RemoveMonitor { monitor } => {
                let _ = model.remove_monitor(monitor)?;
            }
        }

        let goes_on = matches!(
            command,
            ManagerCommand::FocusWindow { .. }
                | ManagerCommand::BeginUserDrag { .. }
                | ManagerCommand::DragEdges { .. }
        );
        if model.holds_views() && !goes_on {
            model.hold_views(false);
        }
        model.refresh_layouts();
        model.sync_focus_mru();
        let generation = model.bump_generation();
        let mut after = Vec::new();
        model.collect_visible_placements(&mut after);
        let mut visibility_changes = diff_visibility(&before, &after);
        if let ManagerCommand::RouteWindow { window, .. }
        | ManagerCommand::RouteWindowTags { window, .. } = command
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
            strips_before,
            strips_after: model.strips(),
            visibility_changes,
            reflow_suppressed_by_drag,
        })
    }
}

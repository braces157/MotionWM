pub mod dwindle;

use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Number of default persistent local workspaces per monitor (1..=4).
pub const LOCAL_WORKSPACES: usize = 4;

/// Maximum dynamic local workspaces per monitor (1..=10, Win+1..9 and Win+0).
pub const MAX_LOCAL_WORKSPACES: usize = 10;

/// Default weight per tile in basis points (10,000 = 1.0 share).
pub const DEFAULT_TILE_WEIGHT: u32 = 10_000;

/// Minimum allowed tile weight so repeated shrinks never collapse a tile.
pub const MIN_TILE_WEIGHT: u32 = 500;

/// Default logical gaps from docs/DESKTOP.md (12 px inner, 8 px outer at 96 DPI).
pub const DEFAULT_INNER_GAP_LOGICAL_PX: u32 = 12;
pub const DEFAULT_OUTER_GAP_LOGICAL_PX: u32 = 8;

/// Physical-pixel rectangle with signed virtual desktop coordinates.
/// Right (`x + width`) and bottom (`y + height`) edges are exclusive.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    #[inline]
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub const fn from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            x: left,
            y: top,
            width: right.saturating_sub(left),
            height: bottom.saturating_sub(top),
        }
    }

    #[inline]
    pub const fn left(self) -> i32 {
        self.x
    }

    #[inline]
    pub const fn top(self) -> i32 {
        self.y
    }

    #[inline]
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    #[inline]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    #[inline]
    pub const fn center_x_2x(self) -> i64 {
        (self.x as i64) * 2 + (self.width as i64)
    }

    #[inline]
    pub const fn center_y_2x(self) -> i64 {
        (self.y as i64) * 2 + (self.height as i64)
    }

    /// Shrinks all four sides inward by `margin`, clamping dimensions at zero.
    #[inline]
    pub fn inset(self, margin: i32) -> Self {
        let double = margin.saturating_mul(2);
        Self {
            x: self.x.saturating_add(margin),
            y: self.y.saturating_add(margin),
            width: self.width.saturating_sub(double).max(0),
            height: self.height.saturating_sub(double).max(0),
        }
    }

    /// Returns true if the two rectangles have a strictly positive area overlap.
    #[inline]
    pub const fn overlaps(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left() < other.right()
            && other.left() < self.right()
            && self.top() < other.bottom()
            && other.top() < self.bottom()
    }

    /// Maximum absolute difference across all four boundaries (left, top, right, bottom).
    #[inline]
    pub fn max_boundary_delta(self, other: Self) -> i32 {
        let dl = self.left().abs_diff(other.left());
        let dt = self.top().abs_diff(other.top());
        let dr = self.right().abs_diff(other.right());
        let db = self.bottom().abs_diff(other.bottom());
        dl.max(dt).max(dr).max(db) as i32
    }

    /// Maximum absolute difference across (x, y, width, height).
    #[inline]
    pub fn max_coord_delta(self, other: Self) -> i32 {
        let dx = self.x.abs_diff(other.x);
        let dy = self.y.abs_diff(other.y);
        let dw = self.width.abs_diff(other.width);
        let dh = self.height.abs_diff(other.height);
        dx.max(dy).max(dw).max(dh) as i32
    }
}

impl fmt::Display for Rect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "({}, {}, {}x{})",
            self.x, self.y, self.width, self.height
        )
    }
}

/// Scales a logical pixel value at 96 DPI to physical pixels with nearest-integer rounding.
#[inline]
pub const fn scale_logical_px(logical_px: u32, dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    (((logical_px as u64) * (effective_dpi as u64) + 48) / 96) as i32
}

/// Stable compact window identifier used inside the pure layout engine.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Serialize, Deserialize)]
pub struct WindowId(pub u32);

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "W{}", self.0)
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    /// Side-by-side equal columns (default desktop behavior).
    #[default]
    Horizontal,
    /// Top-to-bottom equal rows.
    Vertical,
}

impl SplitAxis {
    #[inline]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeAxis {
    Width,
    Height,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Visible,
    Hidden,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct VisibilityChange {
    pub window: WindowId,
    pub before: Visibility,
    pub after: Visibility,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TilePlacement {
    pub window: WindowId,
    pub monitor: usize,
    pub workspace: u8,
    pub rect: Rect,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Command {
    Open {
        window: WindowId,
        monitor: Option<usize>,
        workspace: Option<u8>,
    },
    Close {
        window: Option<WindowId>,
    },
    FocusWindow {
        window: WindowId,
    },
    FocusDirection {
        direction: Direction,
    },
    FocusMonitor {
        monitor: usize,
    },
    SwapDirection {
        direction: Direction,
    },
    SwapWindows {
        first: WindowId,
        second: WindowId,
    },
    Resize {
        axis: ResizeAxis,
        delta_percent: i32,
    },
    SwitchWorkspace {
        monitor: Option<usize>,
        workspace: u8,
    },
    /// Atomic move-and-follow: relocates a window to the target workspace/monitor
    /// and switches focus there in a single transition without an intermediate blank layout.
    MoveAndFollow {
        window: Option<WindowId>,
        monitor: Option<usize>,
        workspace: u8,
    },
    ToggleSplitAxis,
}

/// Immutable record of a single layout command's state transition.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct Transition {
    pub generation: u64,
    pub timestamp_ns: u64,
    pub command: Command,
    pub focused_monitor_before: usize,
    pub focused_monitor_after: usize,
    pub focused_window_before: Option<WindowId>,
    pub focused_window_after: Option<WindowId>,
    pub before: Vec<TilePlacement>,
    pub after: Vec<TilePlacement>,
    pub visibility_changes: Vec<VisibilityChange>,
}

impl Default for Transition {
    fn default() -> Self {
        Self {
            generation: 0,
            timestamp_ns: 0,
            command: Command::ToggleSplitAxis,
            focused_monitor_before: 0,
            focused_monitor_after: 0,
            focused_window_before: None,
            focused_window_after: None,
            before: Vec::new(),
            after: Vec::new(),
            visibility_changes: Vec::new(),
        }
    }
}

impl Transition {
    /// Allocates reusable scratch capacity for zero-allocation hot-loop transitions.
    pub fn with_capacity(max_windows: usize) -> Self {
        Self {
            before: Vec::with_capacity(max_windows),
            after: Vec::with_capacity(max_windows),
            visibility_changes: Vec::with_capacity(max_windows),
            ..Self::default()
        }
    }

    /// Deterministic FNV-1a 64-bit checksum over the resulting transition state.
    pub fn checksum(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |hash: &mut u64, value: u64| {
            *hash ^= value;
            *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };

        mix(&mut h, self.generation);
        mix(&mut h, self.focused_monitor_after as u64);
        mix(
            &mut h,
            self.focused_window_after.map_or(u64::MAX, |w| w.0 as u64),
        );
        mix(&mut h, self.after.len() as u64);
        for p in &self.after {
            mix(&mut h, p.window.0 as u64);
            mix(&mut h, p.monitor as u64);
            mix(&mut h, p.workspace as u64);
            mix(&mut h, p.rect.x as u32 as u64);
            mix(&mut h, p.rect.y as u32 as u64);
            mix(&mut h, p.rect.width as u32 as u64);
            mix(&mut h, p.rect.height as u32 as u64);
        }
        mix(&mut h, self.visibility_changes.len() as u64);
        for vc in &self.visibility_changes {
            mix(&mut h, vc.window.0 as u64);
            mix(
                &mut h,
                match vc.after {
                    Visibility::Visible => 1,
                    Visibility::Hidden => 2,
                },
            );
        }
        h
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum LayoutError {
    NoMonitors,
    InvalidMonitor(usize),
    InvalidWorkspace(u8),
    DuplicateWindow(WindowId),
    WindowNotFound(WindowId),
    NoFocusedWindow,
    UnknownMonitorName(String),
    UnknownWindowName(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoMonitors => write!(f, "layout engine requires at least one monitor"),
            Self::InvalidMonitor(idx) => write!(f, "monitor index {idx} out of range"),
            Self::InvalidWorkspace(ws) => {
                write!(
                    f,
                    "local workspace {ws} out of range (expected 1..={MAX_LOCAL_WORKSPACES})"
                )
            }
            Self::DuplicateWindow(id) => write!(f, "window {id} is already managed"),
            Self::WindowNotFound(id) => write!(f, "window {id} not found"),
            Self::NoFocusedWindow => write!(f, "no focused window to act on"),
            Self::UnknownMonitorName(name) => write!(f, "unknown monitor '{name}'"),
            Self::UnknownWindowName(name) => write!(f, "unknown window '{name}'"),
        }
    }
}

impl std::error::Error for LayoutError {}

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct MonitorSpec {
    pub id: String,
    pub monitor_rect: Rect,
    pub work_rect: Rect,
    pub dpi: u32,
    pub inner_gap_logical_px: u32,
    pub outer_gap_logical_px: u32,
    pub initial_workspace: u8,
}

impl MonitorSpec {
    pub fn inner_gap_px(&self) -> i32 {
        scale_logical_px(self.inner_gap_logical_px, self.dpi)
    }

    pub fn outer_gap_px(&self) -> i32 {
        scale_logical_px(self.outer_gap_logical_px, self.dpi)
    }

    pub fn usable_rect(&self) -> Rect {
        self.work_rect.inset(self.outer_gap_px())
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct Tile {
    id: WindowId,
    weight: u32,
}

#[derive(Clone, Eq, PartialEq, Debug, Default)]
struct WorkspaceState {
    tiles: Vec<Tile>,
    focused_window: Option<WindowId>,
    split_axis: SplitAxis,
}

impl WorkspaceState {
    fn index_of(&self, window: WindowId) -> Option<usize> {
        self.tiles.iter().position(|t| t.id == window)
    }

    fn insert_after_focus(&mut self, window: WindowId) {
        let insert_idx = self
            .focused_window
            .and_then(|fw| self.index_of(fw))
            .map_or(self.tiles.len(), |i| i + 1);
        self.tiles.insert(
            insert_idx,
            Tile {
                id: window,
                weight: DEFAULT_TILE_WEIGHT,
            },
        );
        self.focused_window = Some(window);
    }

    fn remove_at(&mut self, idx: usize) -> Tile {
        let removed = self.tiles.remove(idx);
        if self.focused_window == Some(removed.id) {
            self.focused_window = if self.tiles.is_empty() {
                None
            } else if idx > 0 {
                Some(self.tiles[idx - 1].id)
            } else {
                Some(self.tiles[0].id)
            };
        }
        removed
    }

    fn ensure_valid_focus(&mut self) {
        if let Some(fw) = self.focused_window
            && self.index_of(fw).is_some()
        {
            return;
        }
        self.focused_window = self.tiles.first().map(|t| t.id);
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
struct MonitorState {
    id: String,
    monitor_rect: Rect,
    work_rect: Rect,
    usable_rect: Rect,
    dpi: u32,
    inner_gap_px: i32,
    outer_gap_px: i32,
    active_workspace: usize,
    workspaces: Vec<WorkspaceState>,
}

impl MonitorState {
    fn ensure_workspace(&mut self, workspace: u8) -> Result<usize, LayoutError> {
        let idx = workspace_to_index(workspace)?;
        if self.workspaces.len() <= idx {
            self.workspaces.resize_with(idx + 1, WorkspaceState::default);
        }
        Ok(idx)
    }

    fn collapse_trailing_empty(&mut self) {
        while self.workspaces.len() > LOCAL_WORKSPACES {
            let idx = self.workspaces.len() - 1;
            if self.active_workspace == idx || !self.workspaces[idx].tiles.is_empty() {
                break;
            }
            self.workspaces.pop();
        }
    }
}

/// Pure, deterministic, multi-monitor tiling layout engine.
#[derive(Clone, Debug)]
pub struct LayoutEngine {
    monitors: Vec<MonitorState>,
    focused_monitor: usize,
    generation: u64,
}

impl LayoutEngine {
    pub fn new(
        specs: Vec<MonitorSpec>,
        initial_focused_monitor: usize,
    ) -> Result<Self, LayoutError> {
        if specs.is_empty() {
            return Err(LayoutError::NoMonitors);
        }
        if initial_focused_monitor >= specs.len() {
            return Err(LayoutError::InvalidMonitor(initial_focused_monitor));
        }

        let mut monitors = Vec::with_capacity(specs.len());
        for spec in specs {
            if !(1..=MAX_LOCAL_WORKSPACES as u8).contains(&spec.initial_workspace) {
                return Err(LayoutError::InvalidWorkspace(spec.initial_workspace));
            }
            let inner_gap_px = spec.inner_gap_px();
            let outer_gap_px = spec.outer_gap_px();
            let usable_rect = spec.usable_rect();
            let ws_count = LOCAL_WORKSPACES.max(spec.initial_workspace as usize);
            monitors.push(MonitorState {
                id: spec.id,
                monitor_rect: spec.monitor_rect,
                work_rect: spec.work_rect,
                usable_rect,
                dpi: spec.dpi,
                inner_gap_px,
                outer_gap_px,
                active_workspace: (spec.initial_workspace - 1) as usize,
                workspaces: vec![WorkspaceState::default(); ws_count],
            });
        }

        Ok(Self {
            monitors,
            focused_monitor: initial_focused_monitor,
            generation: 0,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn monitor_count(&self) -> usize {
        self.monitors.len()
    }

    pub fn monitor_id(&self, monitor: usize) -> Option<&str> {
        self.monitors.get(monitor).map(|m| m.id.as_str())
    }

    pub fn monitor_usable_rect(&self, monitor: usize) -> Option<Rect> {
        self.monitors.get(monitor).map(|m| m.usable_rect)
    }

    pub fn monitor_work_rect(&self, monitor: usize) -> Option<Rect> {
        self.monitors.get(monitor).map(|m| m.work_rect)
    }

    pub fn monitor_rect(&self, monitor: usize) -> Option<Rect> {
        self.monitors.get(monitor).map(|m| m.monitor_rect)
    }

    pub fn monitor_inner_gap_px(&self, monitor: usize) -> Option<i32> {
        self.monitors.get(monitor).map(|m| m.inner_gap_px)
    }

    pub fn monitor_outer_gap_px(&self, monitor: usize) -> Option<i32> {
        self.monitors.get(monitor).map(|m| m.outer_gap_px)
    }

    pub fn focused_monitor(&self) -> usize {
        self.focused_monitor
    }

    pub fn active_workspace(&self, monitor: usize) -> Option<u8> {
        self.monitors
            .get(monitor)
            .map(|m| (m.active_workspace + 1) as u8)
    }

    pub fn focused_window(&self) -> Option<WindowId> {
        let mon = &self.monitors[self.focused_monitor];
        mon.workspaces[mon.active_workspace].focused_window
    }

    pub fn open_workspace_count(&self, monitor: usize) -> usize {
        self.monitors
            .get(monitor)
            .map_or(0, |m| m.workspaces.len())
    }

    pub fn workspace_focused_window(&self, monitor: usize, workspace: u8) -> Option<WindowId> {
        let ws_idx = workspace_to_index(workspace).ok()?;
        self.monitors
            .get(monitor)
            .and_then(|m| m.workspaces.get(ws_idx))
            .and_then(|ws| ws.focused_window)
    }

    pub fn workspace_window_count(&self, monitor: usize, workspace: u8) -> Option<usize> {
        let ws_idx = workspace_to_index(workspace).ok()?;
        self.monitors
            .get(monitor)
            .and_then(|m| m.workspaces.get(ws_idx))
            .map(|ws| ws.tiles.len())
    }

    pub fn locate_window(&self, window: WindowId) -> Option<(usize, u8, usize)> {
        for (m_idx, mon) in self.monitors.iter().enumerate() {
            for (ws_idx, ws) in mon.workspaces.iter().enumerate() {
                if let Some(t_idx) = ws.index_of(window) {
                    return Some((m_idx, (ws_idx + 1) as u8, t_idx));
                }
            }
        }
        None
    }

    /// Computes placements for all currently visible workspaces across all monitors.
    pub fn visible_placements(&self) -> Vec<TilePlacement> {
        let mut out = Vec::new();
        self.collect_visible_placements(&mut out);
        out
    }

    /// Appends placements for all currently visible workspaces across all monitors into `out`.
    pub fn collect_visible_placements(&self, out: &mut Vec<TilePlacement>) {
        out.clear();
        for (m_idx, mon) in self.monitors.iter().enumerate() {
            let ws_idx = mon.active_workspace;
            let ws = &mon.workspaces[ws_idx];
            compute_workspace_placements(
                m_idx,
                (ws_idx + 1) as u8,
                mon.usable_rect,
                mon.inner_gap_px,
                ws.split_axis,
                &ws.tiles,
                out,
            );
        }
    }

    /// Applies one command and returns an immutable `Transition`.
    pub fn apply(
        &mut self,
        command: Command,
        timestamp_ns: u64,
    ) -> Result<Transition, LayoutError> {
        let mut transition = Transition::default();
        self.apply_into(command, timestamp_ns, &mut transition)?;
        Ok(transition)
    }

    /// Applies one command into a reusable `Transition` buffer with zero steady-state allocations.
    pub fn apply_into(
        &mut self,
        command: Command,
        timestamp_ns: u64,
        out: &mut Transition,
    ) -> Result<(), LayoutError> {
        let focused_monitor_before = self.focused_monitor;
        let focused_window_before = self.focused_window();
        self.collect_visible_placements(&mut out.before);

        self.execute_command(command)?;

        self.generation += 1;
        out.generation = self.generation;
        out.timestamp_ns = timestamp_ns;
        out.command = command;
        out.focused_monitor_before = focused_monitor_before;
        out.focused_monitor_after = self.focused_monitor;
        out.focused_window_before = focused_window_before;
        out.focused_window_after = self.focused_window();
        self.collect_visible_placements(&mut out.after);
        compute_visibility_changes(&out.before, &out.after, &mut out.visibility_changes);

        Ok(())
    }

    fn execute_command(&mut self, command: Command) -> Result<(), LayoutError> {
        match command {
            Command::Open {
                window,
                monitor,
                workspace,
            } => self.cmd_open(window, monitor, workspace),
            Command::Close { window } => self.cmd_close(window),
            Command::FocusWindow { window } => self.cmd_focus_window(window),
            Command::FocusDirection { direction } => self.cmd_focus_direction(direction),
            Command::FocusMonitor { monitor } => self.cmd_focus_monitor(monitor),
            Command::SwapDirection { direction } => self.cmd_swap_direction(direction),
            Command::SwapWindows { first, second } => self.cmd_swap_windows(first, second),
            Command::Resize {
                axis,
                delta_percent,
            } => self.cmd_resize(axis, delta_percent),
            Command::SwitchWorkspace { monitor, workspace } => {
                self.cmd_switch_workspace(monitor, workspace)
            }
            Command::MoveAndFollow {
                window,
                monitor,
                workspace,
            } => self.cmd_move_and_follow(window, monitor, workspace),
            Command::ToggleSplitAxis => {
                let mon = &mut self.monitors[self.focused_monitor];
                let ws = &mut mon.workspaces[mon.active_workspace];
                ws.split_axis = ws.split_axis.toggled();
                Ok(())
            }
        }
    }

    fn validate_monitor(&self, monitor: usize) -> Result<(), LayoutError> {
        if monitor < self.monitors.len() {
            Ok(())
        } else {
            Err(LayoutError::InvalidMonitor(monitor))
        }
    }

    fn cmd_open(
        &mut self,
        window: WindowId,
        monitor: Option<usize>,
        workspace: Option<u8>,
    ) -> Result<(), LayoutError> {
        if self.locate_window(window).is_some() {
            return Err(LayoutError::DuplicateWindow(window));
        }
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        self.validate_monitor(target_mon)?;
        let mon = &mut self.monitors[target_mon];
        let target_ws = match workspace {
            Some(ws) => mon.ensure_workspace(ws)?,
            None => mon.active_workspace,
        };

        mon.active_workspace = target_ws;
        mon.workspaces[target_ws].insert_after_focus(window);
        mon.collapse_trailing_empty();
        self.focused_monitor = target_mon;
        Ok(())
    }

    fn cmd_close(&mut self, window: Option<WindowId>) -> Result<(), LayoutError> {
        let target = match window {
            Some(id) => id,
            None => self.focused_window().ok_or(LayoutError::NoFocusedWindow)?,
        };
        let (m_idx, ws_num, t_idx) = self
            .locate_window(target)
            .ok_or(LayoutError::WindowNotFound(target))?;
        let ws_idx = (ws_num - 1) as usize;
        self.monitors[m_idx].workspaces[ws_idx].remove_at(t_idx);
        self.monitors[m_idx].collapse_trailing_empty();
        Ok(())
    }

    fn cmd_focus_window(&mut self, window: WindowId) -> Result<(), LayoutError> {
        let (m_idx, ws_num, _) = self
            .locate_window(window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        let ws_idx = (ws_num - 1) as usize;
        let mon = &mut self.monitors[m_idx];
        mon.active_workspace = ws_idx;
        mon.workspaces[ws_idx].focused_window = Some(window);
        mon.collapse_trailing_empty();
        self.focused_monitor = m_idx;
        Ok(())
    }

    fn cmd_focus_monitor(&mut self, monitor: usize) -> Result<(), LayoutError> {
        self.validate_monitor(monitor)?;
        self.focused_monitor = monitor;
        let active = self.monitors[monitor].active_workspace;
        self.monitors[monitor].workspaces[active].ensure_valid_focus();
        Ok(())
    }

    fn cmd_focus_direction(&mut self, direction: Direction) -> Result<(), LayoutError> {
        let m_idx = self.focused_monitor;
        let ws_idx = self.monitors[m_idx].active_workspace;
        let ws = &mut self.monitors[m_idx].workspaces[ws_idx];

        let step = direction_step_on_axis(direction, ws.split_axis);
        if let (Some(delta), Some(focused)) = (step, ws.focused_window)
            && let Some(curr_idx) = ws.index_of(focused)
        {
            let next_idx = curr_idx as isize + delta;
            if next_idx >= 0 && (next_idx as usize) < ws.tiles.len() {
                ws.focused_window = Some(ws.tiles[next_idx as usize].id);
                return Ok(());
            }
        }

        if let Some(adj_mon) = self.adjacent_monitor(m_idx, direction) {
            self.focused_monitor = adj_mon;
            let adj_ws_idx = self.monitors[adj_mon].active_workspace;
            let adj_ws = &mut self.monitors[adj_mon].workspaces[adj_ws_idx];
            if !adj_ws.tiles.is_empty() {
                let target_idx = match (direction, adj_ws.split_axis) {
                    (Direction::Left, SplitAxis::Horizontal)
                    | (Direction::Up, SplitAxis::Vertical) => adj_ws.tiles.len() - 1,
                    (Direction::Right, SplitAxis::Horizontal)
                    | (Direction::Down, SplitAxis::Vertical) => 0,
                    _ => adj_ws
                        .focused_window
                        .and_then(|fw| adj_ws.index_of(fw))
                        .unwrap_or(0),
                };
                adj_ws.focused_window = Some(adj_ws.tiles[target_idx].id);
            } else {
                adj_ws.focused_window = None;
            }
        }
        Ok(())
    }

    fn cmd_swap_direction(&mut self, direction: Direction) -> Result<(), LayoutError> {
        let m_idx = self.focused_monitor;
        let ws_idx = self.monitors[m_idx].active_workspace;
        let focused = self.monitors[m_idx].workspaces[ws_idx]
            .focused_window
            .ok_or(LayoutError::NoFocusedWindow)?;

        let axis = self.monitors[m_idx].workspaces[ws_idx].split_axis;
        let step = direction_step_on_axis(direction, axis);

        if let Some(delta) = step
            && let Some(curr_idx) = self.monitors[m_idx].workspaces[ws_idx].index_of(focused)
        {
            let next_idx = curr_idx as isize + delta;
            let len = self.monitors[m_idx].workspaces[ws_idx].tiles.len();
            if next_idx >= 0 && (next_idx as usize) < len {
                self.monitors[m_idx].workspaces[ws_idx]
                    .tiles
                    .swap(curr_idx, next_idx as usize);
                return Ok(());
            }
        }

        // At edge of current monitor: transfer across to adjacent monitor's active workspace.
        if let Some(adj_mon) = self.adjacent_monitor(m_idx, direction) {
            let src_t_idx = self.monitors[m_idx].workspaces[ws_idx]
                .index_of(focused)
                .ok_or(LayoutError::WindowNotFound(focused))?;
            self.monitors[m_idx].workspaces[ws_idx].remove_at(src_t_idx);

            let dst_ws_idx = self.monitors[adj_mon].active_workspace;
            let dst_ws = &mut self.monitors[adj_mon].workspaces[dst_ws_idx];
            let insert_idx = match (direction, dst_ws.split_axis) {
                (Direction::Left, SplitAxis::Horizontal) | (Direction::Up, SplitAxis::Vertical) => {
                    dst_ws.tiles.len()
                }
                _ => 0,
            };
            dst_ws.tiles.insert(
                insert_idx,
                Tile {
                    id: focused,
                    weight: DEFAULT_TILE_WEIGHT,
                },
            );
            dst_ws.focused_window = Some(focused);
            self.monitors[m_idx].collapse_trailing_empty();
            self.focused_monitor = adj_mon;
        }
        Ok(())
    }

    fn cmd_swap_windows(&mut self, first: WindowId, second: WindowId) -> Result<(), LayoutError> {
        if first == second {
            return Ok(());
        }
        let (m1, ws1, i1) = self
            .locate_window(first)
            .ok_or(LayoutError::WindowNotFound(first))?;
        let (m2, ws2, i2) = self
            .locate_window(second)
            .ok_or(LayoutError::WindowNotFound(second))?;
        let w1 = (ws1 - 1) as usize;
        let w2 = (ws2 - 1) as usize;

        if m1 == m2 && w1 == w2 {
            self.monitors[m1].workspaces[w1].tiles.swap(i1, i2);
        } else {
            let id_a = self.monitors[m1].workspaces[w1].tiles[i1].id;
            let id_b = self.monitors[m2].workspaces[w2].tiles[i2].id;
            self.monitors[m1].workspaces[w1].tiles[i1].id = id_b;
            self.monitors[m2].workspaces[w2].tiles[i2].id = id_a;
            if self.monitors[m1].workspaces[w1].focused_window == Some(id_a) {
                self.monitors[m1].workspaces[w1].focused_window = Some(id_b);
            }
            if self.monitors[m2].workspaces[w2].focused_window == Some(id_b) {
                self.monitors[m2].workspaces[w2].focused_window = Some(id_a);
            }
        }
        Ok(())
    }

    fn cmd_resize(&mut self, axis: ResizeAxis, delta_percent: i32) -> Result<(), LayoutError> {
        if delta_percent == 0 {
            return Ok(());
        }
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        let matches_axis = matches!(
            (axis, ws.split_axis),
            (ResizeAxis::Width, SplitAxis::Horizontal) | (ResizeAxis::Height, SplitAxis::Vertical)
        );
        if !matches_axis || ws.tiles.len() < 2 {
            return Ok(());
        }
        let focused = ws.focused_window.ok_or(LayoutError::NoFocusedWindow)?;
        let f_idx = ws
            .index_of(focused)
            .ok_or(LayoutError::WindowNotFound(focused))?;

        let total_weight: i64 = ws.tiles.iter().map(|t| t.weight as i64).sum();
        let raw_delta = (total_weight * (delta_percent as i64)) / 100;
        if raw_delta == 0 {
            return Ok(());
        }

        let current = ws.tiles[f_idx].weight as i64;
        let sibling_count = (ws.tiles.len() - 1) as i64;
        let max_target = total_weight - sibling_count * (MIN_TILE_WEIGHT as i64);
        let desired = (current + raw_delta).clamp(MIN_TILE_WEIGHT as i64, max_target);
        let applied = desired - current;
        if applied == 0 {
            return Ok(());
        }

        ws.tiles[f_idx].weight = desired as u32;

        // Distribute `-applied` across sibling tiles while preserving total_weight and MIN_TILE_WEIGHT.
        let mut remaining = -applied;
        if remaining < 0 {
            // Shrinking siblings: take proportionally from slack above MIN_TILE_WEIGHT.
            let mut to_take = -remaining;
            let total_slack: i64 = ws
                .tiles
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != f_idx)
                .map(|(_, t)| (t.weight as i64 - MIN_TILE_WEIGHT as i64).max(0))
                .sum();
            if total_slack > 0 {
                for (i, tile) in ws.tiles.iter_mut().enumerate() {
                    if i == f_idx || to_take == 0 {
                        continue;
                    }
                    let slack = (tile.weight as i64 - MIN_TILE_WEIGHT as i64).max(0);
                    let share = ((to_take * slack) / total_slack).min(slack);
                    tile.weight = (tile.weight as i64 - share) as u32;
                    to_take -= share;
                }
                // Distribute any integer truncation remainder cleanly.
                for (i, tile) in ws.tiles.iter_mut().enumerate() {
                    if i == f_idx || to_take == 0 {
                        continue;
                    }
                    let slack = (tile.weight as i64 - MIN_TILE_WEIGHT as i64).max(0);
                    let take = slack.min(to_take);
                    tile.weight = (tile.weight as i64 - take) as u32;
                    to_take -= take;
                }
            }
        } else {
            // Growing siblings evenly.
            let base_add = remaining / sibling_count;
            let mut rem = remaining % sibling_count;
            for (i, tile) in ws.tiles.iter_mut().enumerate() {
                if i == f_idx {
                    continue;
                }
                let extra = if rem > 0 {
                    rem -= 1;
                    1
                } else {
                    0
                };
                tile.weight = (tile.weight as i64 + base_add + extra) as u32;
            }
            remaining = 0;
            let _ = remaining;
        }

        Ok(())
    }

    fn cmd_switch_workspace(
        &mut self,
        monitor: Option<usize>,
        workspace: u8,
    ) -> Result<(), LayoutError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        self.validate_monitor(target_mon)?;

        let mon = &mut self.monitors[target_mon];
        let ws_idx = mon.ensure_workspace(workspace)?;
        mon.active_workspace = ws_idx;
        mon.workspaces[ws_idx].ensure_valid_focus();
        mon.collapse_trailing_empty();
        self.focused_monitor = target_mon;
        Ok(())
    }

    fn cmd_move_and_follow(
        &mut self,
        window: Option<WindowId>,
        monitor: Option<usize>,
        workspace: u8,
    ) -> Result<(), LayoutError> {
        let target_ws_idx = workspace_to_index(workspace)?;
        let win_id = match window {
            Some(id) => id,
            None => self.focused_window().ok_or(LayoutError::NoFocusedWindow)?,
        };
        let (src_mon, src_ws_num, src_t_idx) = self
            .locate_window(win_id)
            .ok_or(LayoutError::WindowNotFound(win_id))?;
        let src_ws_idx = (src_ws_num - 1) as usize;

        let dst_mon = monitor.unwrap_or(src_mon);
        self.validate_monitor(dst_mon)?;

        if src_mon == dst_mon && src_ws_idx == target_ws_idx {
            let mon = &mut self.monitors[dst_mon];
            mon.active_workspace = target_ws_idx;
            mon.workspaces[target_ws_idx].focused_window = Some(win_id);
            mon.collapse_trailing_empty();
            self.focused_monitor = dst_mon;
            return Ok(());
        }

        // Atomic move + follow: remove from source, insert into destination, activate & focus destination.
        self.monitors[src_mon].workspaces[src_ws_idx].remove_at(src_t_idx);
        let dst = &mut self.monitors[dst_mon];
        let target_ws_idx = dst.ensure_workspace(workspace)?;
        dst.workspaces[target_ws_idx].insert_after_focus(win_id);
        dst.active_workspace = target_ws_idx;
        self.monitors[src_mon].collapse_trailing_empty();
        if src_mon != dst_mon {
            self.monitors[dst_mon].collapse_trailing_empty();
        }
        self.focused_monitor = dst_mon;
        Ok(())
    }

    fn adjacent_monitor(&self, from: usize, direction: Direction) -> Option<usize> {
        let src = self.monitors[from].monitor_rect;
        let src_cx = src.center_x_2x();
        let src_cy = src.center_y_2x();

        let mut best: Option<(i64, usize)> = None;
        for (idx, candidate) in self.monitors.iter().enumerate() {
            if idx == from {
                continue;
            }
            let r = candidate.monitor_rect;
            let dx = r.center_x_2x() - src_cx;
            let dy = r.center_y_2x() - src_cy;
            let valid = match direction {
                Direction::Left => dx < 0,
                Direction::Right => dx > 0,
                Direction::Up => dy < 0,
                Direction::Down => dy > 0,
            };
            if !valid {
                continue;
            }
            let primary_dist = match direction {
                Direction::Left | Direction::Right => dx.abs(),
                Direction::Up | Direction::Down => dy.abs(),
            };
            let cross_dist = match direction {
                Direction::Left | Direction::Right => dy.abs(),
                Direction::Up | Direction::Down => dx.abs(),
            };
            let score = primary_dist * 4 + cross_dist;
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, idx));
            }
        }
        best.map(|(_, idx)| idx)
    }
}

#[inline]
fn workspace_to_index(workspace: u8) -> Result<usize, LayoutError> {
    if (1..=MAX_LOCAL_WORKSPACES as u8).contains(&workspace) {
        Ok((workspace - 1) as usize)
    } else {
        Err(LayoutError::InvalidWorkspace(workspace))
    }
}

#[inline]
const fn direction_step_on_axis(direction: Direction, axis: SplitAxis) -> Option<isize> {
    match (axis, direction) {
        (SplitAxis::Horizontal, Direction::Left) | (SplitAxis::Vertical, Direction::Up) => Some(-1),
        (SplitAxis::Horizontal, Direction::Right) | (SplitAxis::Vertical, Direction::Down) => {
            Some(1)
        }
        _ => None,
    }
}

/// Computes exact integer tile rectangles filling `usable` with `inner_gap` between tiles.
/// Uses exact integer largest-remainder distribution (trailing tie-break) so:
/// - Zero overlap and exact `inner_gap` separation
/// - Last tile right/bottom edge matches `usable.right()`/`usable.bottom()` exactly
/// - Single tile covers the entire usable rectangle
/// - Zero heap allocations for workspaces with up to 16 tiles
fn compute_workspace_placements(
    monitor: usize,
    workspace: u8,
    usable: Rect,
    inner_gap: i32,
    axis: SplitAxis,
    tiles: &[Tile],
    out: &mut Vec<TilePlacement>,
) {
    let n = tiles.len();
    if n == 0 || usable.is_empty() {
        return;
    }

    if n == 1 {
        out.push(TilePlacement {
            window: tiles[0].id,
            monitor,
            workspace,
            rect: usable,
        });
        return;
    }

    let (origin, span) = match axis {
        SplitAxis::Horizontal => (usable.x, usable.width),
        SplitAxis::Vertical => (usable.y, usable.height),
    };

    let gap_count = (n - 1) as i32;
    let effective_gap = if inner_gap > 0 && span > gap_count.saturating_mul(inner_gap) + n as i32 {
        inner_gap
    } else {
        0
    };
    let available = (span - gap_count.saturating_mul(effective_gap)).max(0) as u64;
    let total_weight: u64 = tiles.iter().map(|t| t.weight.max(1) as u64).sum();

    const STACK_CAP: usize = 16;
    if n <= STACK_CAP {
        let mut sizes = [0i32; STACK_CAP];
        let mut rems = [0u64; STACK_CAP];
        let mut order = [0usize; STACK_CAP];
        distribute_spans(
            tiles,
            available,
            total_weight,
            &mut sizes[..n],
            &mut rems[..n],
            &mut order[..n],
        );
        emit_placements(
            monitor,
            workspace,
            usable,
            axis,
            origin,
            effective_gap,
            tiles,
            &sizes[..n],
            out,
        );
    } else {
        let mut sizes = vec![0i32; n];
        let mut rems = vec![0u64; n];
        let mut order = vec![0usize; n];
        distribute_spans(
            tiles,
            available,
            total_weight,
            &mut sizes,
            &mut rems,
            &mut order,
        );
        emit_placements(
            monitor,
            workspace,
            usable,
            axis,
            origin,
            effective_gap,
            tiles,
            &sizes,
            out,
        );
    }
}

fn distribute_spans(
    tiles: &[Tile],
    available: u64,
    total_weight: u64,
    sizes: &mut [i32],
    rems: &mut [u64],
    order: &mut [usize],
) {
    let n = tiles.len();
    let mut sum_base: u64 = 0;
    for i in 0..n {
        let w = tiles[i].weight.max(1) as u64;
        let num = available * w;
        let base = num / total_weight;
        sizes[i] = base as i32;
        rems[i] = num % total_weight;
        order[i] = i;
        sum_base += base;
    }

    let leftover = available.saturating_sub(sum_base) as usize;
    if leftover > 0 {
        // Largest remainder first; break ties by trailing index descending so equal-column
        // 4-tile splits match the recorded reference (666, 666, 667, 667) exactly.
        order.sort_unstable_by(|&a, &b| rems[b].cmp(&rems[a]).then_with(|| b.cmp(&a)));
        for &idx in order.iter().take(leftover) {
            sizes[idx] += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_placements(
    monitor: usize,
    workspace: u8,
    usable: Rect,
    axis: SplitAxis,
    origin: i32,
    effective_gap: i32,
    tiles: &[Tile],
    sizes: &[i32],
    out: &mut Vec<TilePlacement>,
) {
    let mut cursor = origin;
    for (tile, &extent) in tiles.iter().zip(sizes.iter()) {
        let rect = match axis {
            SplitAxis::Horizontal => Rect::new(cursor, usable.y, extent, usable.height),
            SplitAxis::Vertical => Rect::new(usable.x, cursor, usable.width, extent),
        };
        out.push(TilePlacement {
            window: tile.id,
            monitor,
            workspace,
            rect,
        });
        cursor = cursor.saturating_add(extent).saturating_add(effective_gap);
    }
}

fn compute_visibility_changes(
    before: &[TilePlacement],
    after: &[TilePlacement],
    out: &mut Vec<VisibilityChange>,
) {
    out.clear();
    for b in before {
        if !after.iter().any(|a| a.window == b.window) {
            out.push(VisibilityChange {
                window: b.window,
                before: Visibility::Visible,
                after: Visibility::Hidden,
            });
        }
    }
    for a in after {
        if !before.iter().any(|b| b.window == a.window) {
            out.push(VisibilityChange {
                window: a.window,
                before: Visibility::Hidden,
                after: Visibility::Visible,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Sanitized JSON Replay Fixtures
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixtureMonitor {
    pub id: String,
    pub monitor_rect: Rect,
    pub work_rect: Rect,
    pub dpi: u32,
    #[serde(default = "default_inner_gap")]
    pub inner_gap_logical_px: u32,
    #[serde(default = "default_outer_gap")]
    pub outer_gap_logical_px: u32,
    #[serde(default = "default_initial_workspace")]
    pub initial_workspace: u8,
    #[serde(default)]
    pub reference_glazewm_names: Option<[String; LOCAL_WORKSPACES]>,
}

const fn default_inner_gap() -> u32 {
    DEFAULT_INNER_GAP_LOGICAL_PX
}

const fn default_outer_gap() -> u32 {
    DEFAULT_OUTER_GAP_LOGICAL_PX
}

const fn default_initial_workspace() -> u8 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FixtureCommand {
    Open {
        window: String,
        #[serde(default)]
        monitor: Option<String>,
        #[serde(default)]
        workspace: Option<u8>,
    },
    Close {
        #[serde(default)]
        window: Option<String>,
    },
    FocusWindow {
        window: String,
    },
    FocusDirection {
        direction: Direction,
    },
    FocusMonitor {
        monitor: String,
    },
    SwapDirection {
        direction: Direction,
    },
    SwapWindows {
        first: String,
        second: String,
    },
    Resize {
        axis: ResizeAxis,
        delta_percent: i32,
    },
    SwitchWorkspace {
        #[serde(default)]
        monitor: Option<String>,
        workspace: u8,
    },
    MoveAndFollow {
        #[serde(default)]
        window: Option<String>,
        #[serde(default)]
        monitor: Option<String>,
        workspace: u8,
    },
    ToggleSplitAxis,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExpectedRect {
    pub window: String,
    pub rect: Rect,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixtureStep {
    pub label: String,
    pub command: FixtureCommand,
    #[serde(default)]
    pub tolerance_px: Option<i32>,
    #[serde(default)]
    pub expected_focus: Option<String>,
    #[serde(default)]
    pub expected_rects: Option<Vec<ExpectedRect>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplayFixture {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub source_note: String,
    pub initial_focused_monitor: String,
    pub monitors: Vec<FixtureMonitor>,
    pub steps: Vec<FixtureStep>,
}

/// Compiled fixture with integer IDs for fast deterministic replay and benchmarking.
#[derive(Clone, Debug)]
pub struct CompiledFixture {
    pub name: String,
    pub description: String,
    pub source_note: String,
    pub monitor_specs: Vec<MonitorSpec>,
    pub initial_focused_monitor: usize,
    pub window_names: Vec<String>,
    pub steps: Vec<CompiledStep>,
}

#[derive(Clone, Debug)]
pub struct CompiledStep {
    pub label: String,
    pub command: Command,
    pub tolerance_px: i32,
    pub expected_focus: Option<WindowId>,
    pub expected_rects: Option<Vec<(WindowId, Rect)>>,
}

impl ReplayFixture {
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    pub fn compile(&self) -> Result<CompiledFixture, LayoutError> {
        let mut monitor_map: HashMap<&str, usize> = HashMap::with_capacity(self.monitors.len());
        let mut monitor_specs = Vec::with_capacity(self.monitors.len());

        for (idx, m) in self.monitors.iter().enumerate() {
            monitor_map.insert(m.id.as_str(), idx);
            monitor_specs.push(MonitorSpec {
                id: m.id.clone(),
                monitor_rect: m.monitor_rect,
                work_rect: m.work_rect,
                dpi: m.dpi,
                inner_gap_logical_px: m.inner_gap_logical_px,
                outer_gap_logical_px: m.outer_gap_logical_px,
                initial_workspace: m.initial_workspace,
            });
        }

        let initial_focused_monitor = *monitor_map
            .get(self.initial_focused_monitor.as_str())
            .ok_or_else(|| LayoutError::UnknownMonitorName(self.initial_focused_monitor.clone()))?;

        let mut window_map: HashMap<String, WindowId> = HashMap::new();
        let mut window_names: Vec<String> = Vec::new();
        let mut intern_window = |name: &str| -> WindowId {
            if let Some(&id) = window_map.get(name) {
                id
            } else {
                let id = WindowId(window_names.len() as u32 + 1);
                window_names.push(name.to_owned());
                window_map.insert(name.to_owned(), id);
                id
            }
        };

        let resolve_monitor = |name: &str| -> Result<usize, LayoutError> {
            monitor_map
                .get(name)
                .copied()
                .ok_or_else(|| LayoutError::UnknownMonitorName(name.to_owned()))
        };

        let mut steps = Vec::with_capacity(self.steps.len());
        for step in &self.steps {
            let cmd = match &step.command {
                FixtureCommand::Open {
                    window,
                    monitor,
                    workspace,
                } => Command::Open {
                    window: intern_window(window),
                    monitor: monitor.as_deref().map(resolve_monitor).transpose()?,
                    workspace: *workspace,
                },
                FixtureCommand::Close { window } => Command::Close {
                    window: window.as_deref().map(&mut intern_window),
                },
                FixtureCommand::FocusWindow { window } => Command::FocusWindow {
                    window: intern_window(window),
                },
                FixtureCommand::FocusDirection { direction } => Command::FocusDirection {
                    direction: *direction,
                },
                FixtureCommand::FocusMonitor { monitor } => Command::FocusMonitor {
                    monitor: resolve_monitor(monitor)?,
                },
                FixtureCommand::SwapDirection { direction } => Command::SwapDirection {
                    direction: *direction,
                },
                FixtureCommand::SwapWindows { first, second } => Command::SwapWindows {
                    first: intern_window(first),
                    second: intern_window(second),
                },
                FixtureCommand::Resize {
                    axis,
                    delta_percent,
                } => Command::Resize {
                    axis: *axis,
                    delta_percent: *delta_percent,
                },
                FixtureCommand::SwitchWorkspace { monitor, workspace } => {
                    Command::SwitchWorkspace {
                        monitor: monitor.as_deref().map(resolve_monitor).transpose()?,
                        workspace: *workspace,
                    }
                }
                FixtureCommand::MoveAndFollow {
                    window,
                    monitor,
                    workspace,
                } => Command::MoveAndFollow {
                    window: window.as_deref().map(&mut intern_window),
                    monitor: monitor.as_deref().map(resolve_monitor).transpose()?,
                    workspace: *workspace,
                },
                FixtureCommand::ToggleSplitAxis => Command::ToggleSplitAxis,
            };

            let expected_focus = step.expected_focus.as_deref().map(&mut intern_window);
            let expected_rects = step.expected_rects.as_ref().map(|rects| {
                rects
                    .iter()
                    .map(|er| (intern_window(&er.window), er.rect))
                    .collect()
            });

            steps.push(CompiledStep {
                label: step.label.clone(),
                command: cmd,
                tolerance_px: step.tolerance_px.unwrap_or(1),
                expected_focus,
                expected_rects,
            });
        }

        Ok(CompiledFixture {
            name: self.name.clone(),
            description: self.description.clone(),
            source_note: self.source_note.clone(),
            monitor_specs,
            initial_focused_monitor,
            window_names,
            steps,
        })
    }
}

impl CompiledFixture {
    pub fn window_label(&self, id: WindowId) -> &str {
        self.window_names
            .get(id.0.saturating_sub(1) as usize)
            .map_or("?", String::as_str)
    }

    pub fn build_engine(&self) -> Result<LayoutEngine, LayoutError> {
        LayoutEngine::new(self.monitor_specs.clone(), self.initial_focused_monitor)
    }
}

#[derive(Clone, Debug)]
pub struct ReplayStepOutcome {
    pub label: String,
    pub transition: Transition,
    pub max_boundary_delta_px: Option<i32>,
    pub mismatches: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ReplayReport {
    pub fixture_name: String,
    pub steps: Vec<ReplayStepOutcome>,
    pub checksum: u64,
    pub error_count: usize,
}

/// Runs a compiled fixture from start to finish, checking layout invariants and any expected rects.
pub fn run_replay(fixture: &CompiledFixture) -> Result<ReplayReport, LayoutError> {
    let mut engine = fixture.build_engine()?;
    let mut outcomes = Vec::with_capacity(fixture.steps.len());
    let mut combined_checksum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut error_count = 0usize;

    for (idx, step) in fixture.steps.iter().enumerate() {
        let transition = engine.apply(step.command, (idx as u64 + 1) * 1_000_000)?;
        combined_checksum ^= transition.checksum();
        combined_checksum = combined_checksum.wrapping_mul(0x0000_0100_0000_01b3);

        let mut mismatches = verify_layout_invariants(&engine, &transition);
        let mut max_delta: Option<i32> = None;

        if let Some(exp_focus) = step.expected_focus
            && transition.focused_window_after != Some(exp_focus)
        {
            mismatches.push(format!(
                "focus mismatch: expected {}, got {:?}",
                fixture.window_label(exp_focus),
                transition
                    .focused_window_after
                    .map(|id| fixture.window_label(id))
            ));
        }

        if let Some(exp_rects) = &step.expected_rects {
            if transition.after.len() != exp_rects.len() {
                mismatches.push(format!(
                    "visible tile count mismatch: expected {}, got {}",
                    exp_rects.len(),
                    transition.after.len()
                ));
            }
            let mut step_max = 0i32;
            for &(win_id, exp_rect) in exp_rects {
                match transition.after.iter().find(|p| p.window == win_id) {
                    Some(actual) => {
                        let delta = actual.rect.max_boundary_delta(exp_rect);
                        step_max = step_max.max(delta);
                        if delta > step.tolerance_px {
                            mismatches.push(format!(
                                "window {} rect {} differs from expected {} by {} px (tolerance {} px)",
                                fixture.window_label(win_id),
                                actual.rect,
                                exp_rect,
                                delta,
                                step.tolerance_px
                            ));
                        }
                    }
                    None => {
                        mismatches.push(format!(
                            "expected visible window {} missing from layout",
                            fixture.window_label(win_id)
                        ));
                    }
                }
            }
            max_delta = Some(step_max);
        }

        error_count += mismatches.len();
        outcomes.push(ReplayStepOutcome {
            label: step.label.clone(),
            transition,
            max_boundary_delta_px: max_delta,
            mismatches,
        });
    }

    Ok(ReplayReport {
        fixture_name: fixture.name.clone(),
        steps: outcomes,
        checksum: combined_checksum,
        error_count,
    })
}

/// Checks non-overlap, usable-rect containment, and exact coverage invariants on a transition.
pub fn verify_layout_invariants(engine: &LayoutEngine, transition: &Transition) -> Vec<String> {
    let mut errors = Vec::new();
    let placements = &transition.after;

    // Pairwise non-overlap check.
    for i in 0..placements.len() {
        let a = &placements[i];
        if a.rect.is_empty() {
            errors.push(format!("empty rect for window {}", a.window));
        }
        if let Some(usable) = engine.monitor_usable_rect(a.monitor)
            && (a.rect.left() < usable.left()
                || a.rect.top() < usable.top()
                || a.rect.right() > usable.right()
                || a.rect.bottom() > usable.bottom())
        {
            errors.push(format!(
                "window {} rect {} escapes usable rect {}",
                a.window, a.rect, usable
            ));
        }
        for b in &placements[(i + 1)..] {
            if a.rect.overlaps(b.rect) {
                errors.push(format!(
                    "windows {} ({}) and {} ({}) overlap",
                    a.window, a.rect, b.window, b.rect
                ));
            }
        }
    }

    // Single tile on any monitor must fill the entire usable rect.
    for m in 0..engine.monitor_count() {
        let mut count = 0usize;
        let mut only_rect = Rect::default();
        for p in placements {
            if p.monitor == m {
                count += 1;
                only_rect = p.rect;
            }
        }
        if count == 1
            && let Some(usable) = engine.monitor_usable_rect(m)
            && only_rect != usable
        {
            errors.push(format!(
                "sole tile on monitor {m} is {only_rect}, expected full usable rect {usable}"
            ));
        }
    }

    errors
}

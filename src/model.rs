use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(any(windows, test))]
pub(crate) mod desktop;
mod profiles;
mod workspace;
use profiles::{LayoutPreset, MonitorOptions};
pub use workspace::AutoLayout;

use crate::layout::dwindle::{
    DEFAULT_SPLIT_RATIO_BPS, DwindleTree, InsertionSide, MAX_SPLIT_RATIO_BPS, MIN_SPLIT_RATIO_BPS,
    directional_score, split_rect,
};
use crate::layout::{
    DEFAULT_TILE_WEIGHT, Direction, LOCAL_WORKSPACES, LayoutError, MAX_LOCAL_WORKSPACES,
    MIN_TILE_WEIGHT, MonitorSpec, Rect, ResizeAxis, SplitAxis, TilePlacement, Visibility,
    VisibilityChange, WindowId,
};

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    #[default]
    #[serde(alias = "columns")]
    EqualColumns,
    Rows,
    Grid,
    VerticalStack,
    HorizontalStack,
    RightMainVerticalStack,
    BottomMainHorizontalStack,
    Dwindle,
    Scrolling,
}

impl LayoutMode {
    pub const ALL: [Self; 9] = [
        Self::EqualColumns,
        Self::Rows,
        Self::Grid,
        Self::VerticalStack,
        Self::HorizontalStack,
        Self::RightMainVerticalStack,
        Self::BottomMainHorizontalStack,
        Self::Dwindle,
        Self::Scrolling,
    ];

    pub fn cycle(self, reverse: bool) -> Self {
        let n = Self::ALL.len();
        let step = if reverse { n - 1 } else { 1 };
        Self::ALL[(self as usize + step) % n]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EqualColumns => "equal_columns",
            Self::Rows => "rows",
            Self::Grid => "grid",
            Self::VerticalStack => "vertical_stack",
            Self::HorizontalStack => "horizontal_stack",
            Self::RightMainVerticalStack => "right_main_vertical_stack",
            Self::BottomMainHorizontalStack => "bottom_main_horizontal_stack",
            Self::Dwindle => "dwindle",
            Self::Scrolling => "scrolling",
        }
    }

    /// Axis dividing the main pane from its siblings.
    pub const fn axis(self) -> SplitAxis {
        match self {
            Self::Rows | Self::HorizontalStack | Self::BottomMainHorizontalStack => {
                SplitAxis::Vertical
            }
            _ => SplitAxis::Horizontal,
        }
    }

    fn toggled(self) -> Self {
        match self {
            Self::EqualColumns | Self::Grid | Self::Dwindle | Self::Scrolling => Self::Rows,
            Self::Rows => Self::EqualColumns,
            Self::VerticalStack => Self::HorizontalStack,
            Self::HorizontalStack => Self::VerticalStack,
            Self::RightMainVerticalStack => Self::BottomMainHorizontalStack,
            Self::BottomMainHorizontalStack => Self::RightMainVerticalStack,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum NativeFullscreenPrevious {
    Tiling,
    Floating {
        rect: Rect,
        centered: bool,
        topmost: bool,
    },
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum WindowMode {
    Tiling,
    Floating {
        rect: Rect,
        centered: bool,
        topmost: bool,
    },
    Fullscreen {
        previous_was_floating: bool,
    },
    NativeFullscreen {
        previous: NativeFullscreenPrevious,
    },
    Minimized {
        previous_was_floating: bool,
    },
}

/// Captures OS handle ownership so reused native `HWND`s are detected before any write.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct HandleFingerprint {
    pub hwnd: isize,
    pub pid: u32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ManagedWindow {
    pub id: WindowId,
    pub handle: Option<HandleFingerprint>,
    pub monitor: usize,
    pub workspace: u8,
    pub mode: WindowMode,
    pub min_size: Option<(i32, i32)>,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
struct EqualTile {
    id: WindowId,
    weight: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AuthoritativeWorkspace {
    #[serde(default)]
    preset: Option<LayoutPreset>,
    #[serde(default)]
    scroll_start: usize,
    #[serde(skip, default = "profiles::two")]
    scrolling_columns: usize,
    mode: LayoutMode,
    main_ratio_bps: u16,
    #[serde(default)]
    stacks: Vec<Vec<WindowId>>,
    #[serde(skip)]
    preselect: Option<Direction>,
    #[serde(default)]
    manual_layout: bool,
    #[serde(default)]
    automatic_layout: bool,
    equal_tiles: Vec<EqualTile>,
    dwindle: DwindleTree,
    floating: Vec<WindowId>,
    fullscreen: Option<WindowId>,
    focused_window: Option<WindowId>,
}

impl Default for AuthoritativeWorkspace {
    fn default() -> Self {
        Self {
            preset: None,
            scroll_start: 0,
            scrolling_columns: 2,
            mode: LayoutMode::EqualColumns,
            main_ratio_bps: DEFAULT_SPLIT_RATIO_BPS,
            stacks: Vec::new(),
            preselect: None,
            manual_layout: false,
            automatic_layout: false,
            equal_tiles: Vec::new(),
            dwindle: DwindleTree::new(InsertionSide::Second),
            floating: Vec::new(),
            fullscreen: None,
            focused_window: None,
        }
    }
}

enum SlotChange {
    Swap(usize),
    Insert(usize),
}

impl AuthoritativeWorkspace {
    fn with_mode(mode: LayoutMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    fn tiling_contains(&self, id: WindowId) -> bool {
        self.equal_tiles.iter().any(|t| t.id == id)
    }

    fn insert_tiled(
        &mut self,
        id: WindowId,
        usable: Rect,
        inner_gap: i32,
    ) -> Result<(), ModelError> {
        if self.tiling_contains(id) || self.stacks.iter().any(|s| s.contains(&id)) {
            return Err(ModelError::Layout(LayoutError::DuplicateWindow(id)));
        }
        let insert_idx = self
            .focused_window
            .and_then(|fw| self.equal_tiles.iter().position(|t| t.id == fw))
            .map_or(self.equal_tiles.len(), |i| i + 1);
        self.equal_tiles.insert(
            insert_idx,
            EqualTile {
                id,
                weight: DEFAULT_TILE_WEIGHT,
            },
        );
        if let Some(focused) = self.focused_window {
            let _ = self.dwindle.set_focus(focused);
        }
        let direction = if self.equal_tiles.len() > 1 {
            self.preselect.take()
        } else {
            None
        };
        let _ = self.dwindle.open_directed(id, usable, inner_gap, direction);
        self.focused_window = Some(id);
        self.scroll_start = self.viewport().start;
        Ok(())
    }

    fn remove_tiled(&mut self, id: WindowId) -> bool {
        if self.detach_member(id) {
            return true;
        }
        let Some(idx) = self.equal_tiles.iter().position(|t| t.id == id) else {
            return false;
        };
        self.equal_tiles.remove(idx);
        let _ = self.dwindle.close(id);
        if self.focused_window == Some(id) {
            self.focused_window = if self.equal_tiles.is_empty() {
                self.floating.last().copied()
            } else if idx > 0 {
                Some(self.equal_tiles[idx - 1].id)
            } else {
                Some(self.equal_tiles[0].id)
            };
        }
        true
    }

    fn rearrange(&mut self, slots: &mut [TilePlacement], from: usize, change: SlotChange) {
        let focused = slots[from].window;
        match change {
            SlotChange::Swap(to) => slots.swap(from, to),
            SlotChange::Insert(to) if from < to => slots[from..=to].rotate_left(1),
            SlotChange::Insert(to) => slots[to..=from].rotate_right(1),
        }
        // Reassign occupants only. Preserve slot weights and Dwindle's split tree.
        let range = self.viewport();
        for (tile, slot) in self.equal_tiles[range].iter_mut().zip(slots.iter()) {
            tile.id = slot.window;
        }
        self.dwindle.reorder(self.equal_tiles.iter().map(|t| t.id));
        self.focused_window = Some(focused);
        let _ = self.dwindle.set_focus(focused);
    }

    fn promote(&mut self, slots: &mut [TilePlacement], from: usize, edge: Direction) {
        self.rearrange(slots, from, SlotChange::Insert(0));
        self.set_manual(match edge {
            Direction::Up => LayoutMode::HorizontalStack,
            Direction::Down => LayoutMode::BottomMainHorizontalStack,
            Direction::Left => LayoutMode::VerticalStack,
            Direction::Right => LayoutMode::RightMainVerticalStack,
        });
        self.main_ratio_bps = DEFAULT_SPLIT_RATIO_BPS;
    }

    fn emit_tiles(
        &self,
        monitor: usize,
        workspace: u8,
        usable: Rect,
        gap: i32,
        out: &mut Vec<TilePlacement>,
    ) {
        let mut emit = |window, rect| {
            out.push(TilePlacement {
                window,
                monitor,
                workspace,
                rect,
            })
        };
        let tiles = &self.equal_tiles[self.viewport()];
        if tiles.is_empty() || usable.is_empty() {
            return;
        }
        if tiles.len() == 1 {
            emit(tiles[0].id, usable);
            return;
        }
        let axis = self.mode.axis();
        match self.mode {
            LayoutMode::Dwindle => {
                let mut rects = Vec::with_capacity(tiles.len());
                self.dwindle.compute_rects(usable, gap, &mut rects);
                for (window, rect) in rects {
                    emit(window, rect);
                }
            }
            LayoutMode::EqualColumns | LayoutMode::Scrolling | LayoutMode::Rows => {
                partition(
                    usable,
                    gap,
                    axis,
                    tiles.len(),
                    |i| tiles[i].weight,
                    |i, r| emit(tiles[i].id, r),
                );
            }
            LayoutMode::Grid => {
                let cols = grid_columns(tiles.len());
                let rows = tiles.len().div_ceil(cols);
                partition(
                    usable,
                    gap,
                    SplitAxis::Vertical,
                    rows,
                    |_| 1,
                    |row, area| {
                        let start = row * cols;
                        let row = &tiles[start..(start + cols).min(tiles.len())];
                        partition(
                            area,
                            gap,
                            SplitAxis::Horizontal,
                            row.len(),
                            |i| row[i].weight,
                            |i, r| emit(row[i].id, r),
                        );
                    },
                );
            }
            _ => {
                let (main, stack) = match self.mode {
                    LayoutMode::RightMainVerticalStack | LayoutMode::BottomMainHorizontalStack => {
                        let (stack, main) =
                            split_rect(usable, axis, 10_000 - self.main_ratio_bps, gap);
                        (main, stack)
                    }
                    _ => split_rect(usable, axis, self.main_ratio_bps, gap),
                };
                emit(tiles[0].id, main);
                let rest = &tiles[1..];
                partition(
                    stack,
                    gap,
                    axis.toggled(),
                    rest.len(),
                    |i| rest[i].weight,
                    |i, r| emit(rest[i].id, r),
                );
            }
        }
    }

    fn ensure_focus(&mut self) {
        if let Some(fw) = self.focused_window
            && (self.tiling_contains(fw)
                || self.floating.contains(&fw)
                || self.fullscreen == Some(fw))
        {
            return;
        }
        self.focused_window = self
            .fullscreen
            .or_else(|| self.equal_tiles.first().map(|t| t.id))
            .or_else(|| self.floating.last().copied());
    }
}

#[derive(Clone, Debug)]
struct AuthoritativeMonitor {
    options: MonitorOptions,
    spec: MonitorSpec,
    usable_rect: Rect,
    inner_gap_px: i32,
    default_workspaces: usize,
    max_workspaces: usize,
    default_mode: LayoutMode,
    workspace_modes: Vec<LayoutMode>,
    recent: Option<u8>,
    active_workspace: usize,
    workspaces: Vec<AuthoritativeWorkspace>,
}

impl AuthoritativeMonitor {
    fn default_mode_for(&self, ws_idx: usize) -> LayoutMode {
        self.options
            .profile(ws_idx)
            .and_then(|p| p.mode)
            .or_else(|| self.workspace_modes.get(ws_idx).copied())
            .unwrap_or(self.default_mode)
    }

    fn ensure_workspace(&mut self, workspace: u8) -> Result<usize, LayoutError> {
        if workspace == 0 || usize::from(workspace) > self.max_workspaces {
            return Err(LayoutError::InvalidWorkspace(workspace));
        }
        let idx = usize::from(workspace - 1);
        while self.workspaces.len() <= idx {
            let mode = self.default_mode_for(self.workspaces.len());
            let mut ws = AuthoritativeWorkspace::with_mode(mode);
            ws.scrolling_columns = self.options.columns(self.workspaces.len());
            self.workspaces.push(ws);
        }
        Ok(idx)
    }

    fn promotion_edge(&self, x: i32, y: i32) -> Option<Direction> {
        let area = self.usable_rect;
        let band =
            crate::layout::scale_logical_px(32, self.spec.dpi).min(area.width.min(area.height) / 4);
        match self.workspaces[self.active_workspace].mode {
            LayoutMode::EqualColumns if y < area.top() + band => Some(Direction::Up),
            LayoutMode::EqualColumns if y >= area.bottom() - band => Some(Direction::Down),
            LayoutMode::Rows if x < area.left() + band => Some(Direction::Left),
            LayoutMode::Rows if x >= area.right() - band => Some(Direction::Right),
            _ => None,
        }
    }
}

impl WindowMode {
    fn relocate_float(&mut self, from: Rect, to: Rect) {
        let rect = match self {
            Self::Floating { rect, .. }
            | Self::NativeFullscreen {
                previous: NativeFullscreenPrevious::Floating { rect, .. },
            } => rect,
            _ => return,
        };
        *rect = float_destination(from, to, *rect, *rect);
    }
}

// Fraction of free space stays constant even when Windows scales the client.
pub(crate) fn float_destination(from: Rect, to: Rect, original: Rect, mut size: Rect) -> Rect {
    let axis = |p: i32, old: i32, travel: i32, start: i32, space: i32| {
        let space = space.max(0);
        let offset = if travel <= 0 {
            space / 2
        } else {
            let pos = p.saturating_sub(old).clamp(0, travel);
            ((i64::from(pos) * i64::from(space) + i64::from(travel / 2)) / i64::from(travel)) as i32
        };
        start.saturating_add(offset)
    };
    size.x = axis(
        original.x,
        from.x,
        from.width.saturating_sub(original.width),
        to.x,
        to.width.saturating_sub(size.width),
    );
    size.y = axis(
        original.y,
        from.y,
        from.height.saturating_sub(original.height),
        to.y,
        to.height.saturating_sub(size.height),
    );
    size
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum ModelError {
    Layout(LayoutError),
    HandleReused {
        window: WindowId,
        expected: HandleFingerprint,
        observed: HandleFingerprint,
    },
    MinSizeRefused {
        window: WindowId,
        min_width: i32,
        min_height: i32,
    },
    CannotRemoveLastMonitor,
}

impl From<LayoutError> for ModelError {
    fn from(err: LayoutError) -> Self {
        Self::Layout(err)
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "{e}"),
            Self::HandleReused {
                window,
                expected,
                observed,
            } => write!(
                f,
                "handle reuse detected for {window}: expected hwnd={:#x}/pid={}, observed hwnd={:#x}/pid={}",
                expected.hwnd, expected.pid, observed.hwnd, observed.pid
            ),
            Self::MinSizeRefused {
                window,
                min_width,
                min_height,
            } => write!(
                f,
                "resize refused for {window}: violates minimum size {min_width}x{min_height}"
            ),
            Self::CannotRemoveLastMonitor => write!(f, "cannot remove the sole remaining monitor"),
        }
    }
}

impl std::error::Error for ModelError {}

/// Immutable transition emitted by the authoritative workspace model.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct ModelTransition {
    pub generation: u64,
    pub timestamp_ns: u64,
    pub focused_monitor_before: usize,
    pub focused_monitor_after: usize,
    pub focused_window_before: Option<WindowId>,
    pub focused_window_after: Option<WindowId>,
    pub before: Vec<TilePlacement>,
    pub after: Vec<TilePlacement>,
    pub visibility_changes: Vec<VisibilityChange>,
    pub reflow_suppressed_by_drag: bool,
}

/// Authoritative P04 workspace model owning monitors, persistent local workspaces,
/// window modes, handle fingerprints, focus history, drag state, and layout modes.
#[derive(Clone, Debug)]
pub struct WorkspaceModel {
    auto_layouts: Vec<AutoLayout>,
    monitors: Vec<AuthoritativeMonitor>,
    windows: HashMap<WindowId, ManagedWindow>,
    focused_monitor: usize,
    paused: bool,
    dragging_window: Option<WindowId>,
    generation: u64,
}

impl WorkspaceModel {
    pub fn new(
        specs: Vec<MonitorSpec>,
        initial_focused_monitor: usize,
    ) -> Result<Self, ModelError> {
        if specs.is_empty() {
            return Err(LayoutError::NoMonitors.into());
        }
        if initial_focused_monitor >= specs.len() {
            return Err(LayoutError::InvalidMonitor(initial_focused_monitor).into());
        }
        let mut monitors = Vec::with_capacity(specs.len());
        for spec in specs {
            if !(1..=MAX_LOCAL_WORKSPACES as u8).contains(&spec.initial_workspace) {
                return Err(LayoutError::InvalidWorkspace(spec.initial_workspace).into());
            }
            let usable_rect = spec.usable_rect();
            let inner_gap_px = spec.inner_gap_px();
            let active_workspace = (spec.initial_workspace - 1) as usize;
            let ws_count = LOCAL_WORKSPACES.max(spec.initial_workspace as usize);
            monitors.push(AuthoritativeMonitor {
                options: MonitorOptions::default(),
                spec,
                usable_rect,
                inner_gap_px,
                default_workspaces: LOCAL_WORKSPACES,
                max_workspaces: MAX_LOCAL_WORKSPACES,
                default_mode: LayoutMode::EqualColumns,
                workspace_modes: Vec::new(),
                recent: None,
                active_workspace,
                workspaces: (0..ws_count)
                    .map(|_| AuthoritativeWorkspace::default())
                    .collect(),
            });
        }

        Ok(Self {
            auto_layouts: Vec::new(),
            monitors,
            windows: HashMap::new(),
            focused_monitor: initial_focused_monitor,
            paused: false,
            dragging_window: None,
            generation: 0,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn dragging_window(&self) -> Option<WindowId> {
        self.dragging_window
    }

    pub fn begin_user_drag(&mut self, window: WindowId) -> Result<(), ModelError> {
        if !self.windows.contains_key(&window) {
            return Err(LayoutError::WindowNotFound(window).into());
        }
        self.dragging_window = Some(window);
        Ok(())
    }

    pub fn end_user_drag(&mut self) {
        self.dragging_window = None;
    }

    #[cfg(windows)]
    pub(crate) fn float_flags(&mut self, id: WindowId, (center, above): (bool, bool)) {
        if let Some(ManagedWindow {
            mode: WindowMode::Floating {
                centered, topmost, ..
            },
            ..
        }) = self.windows.get_mut(&id)
        {
            *centered = center;
            *topmost = above;
        }
    }

    pub(crate) fn accept_float_bounds(&mut self, id: WindowId, bounds: Rect) -> bool {
        let Some(win) = self.windows.get_mut(&id) else {
            return false;
        };
        if let WindowMode::Floating { rect, .. } = &mut win.mode
            && !bounds.is_empty()
            && bounds.overlaps(self.monitors[win.monitor].spec.monitor_rect)
        {
            *rect = bounds;
            return true;
        }
        false
    }

    #[cfg(any(windows, test))]
    pub(crate) fn record_float_drop(&mut self, id: WindowId, bounds: Rect) {
        if bounds.is_empty()
            || !matches!(
                self.window(id).map(|w| w.mode),
                Some(WindowMode::Floating { .. })
            )
        {
            return;
        }
        let x = bounds.x + bounds.width / 2;
        let y = bounds.y + bounds.height / 2;
        if let Some(dest) = self
            .monitors
            .iter()
            .position(|mon| contains_point(mon.spec.monitor_rect, x, y))
            && self.windows[&id].monitor != dest
        {
            let ws = (self.monitors[dest].active_workspace + 1) as u8;
            let _ = self.move_and_follow(Some(id), Some(dest), ws);
        }
        if let Some(ManagedWindow {
            mode: WindowMode::Floating { rect, centered, .. },
            ..
        }) = self.windows.get_mut(&id)
        {
            *rect = bounds;
            *centered = false;
        }
    }

    pub fn has_any_stack(&self) -> bool {
        self.monitors.iter().any(|m| {
            m.workspaces
                .iter()
                .any(|ws| ws.stacks.iter().any(|group| group.len() >= 2))
        })
    }

    pub fn monitor_count(&self) -> usize {
        self.monitors.len()
    }

    pub fn monitor_spec(&self, monitor: usize) -> Option<&MonitorSpec> {
        self.monitors.get(monitor).map(|m| &m.spec)
    }

    pub fn monitor_usable_rect(&self, monitor: usize) -> Option<Rect> {
        self.monitors.get(monitor).map(|m| m.usable_rect)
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
        let mon = self.monitors.get(self.focused_monitor)?;
        mon.workspaces[mon.active_workspace].focused_window
    }

    pub fn window(&self, id: WindowId) -> Option<&ManagedWindow> {
        self.windows.get(&id)
    }

    pub fn all_windows(&self) -> impl Iterator<Item = &ManagedWindow> {
        self.windows.values()
    }

    pub fn open_workspace_count(&self, monitor: usize) -> usize {
        self.monitors.get(monitor).map_or(0, |m| m.workspaces.len())
    }

    pub fn max_workspaces(&self, monitor: usize) -> usize {
        self.monitors.get(monitor).map_or(0, |m| m.max_workspaces)
    }

    pub fn configure_workspaces(
        &mut self,
        default_workspaces: usize,
        max_workspaces: usize,
        default_mode: LayoutMode,
        workspace_modes: &[LayoutMode],
    ) {
        let max_ws = max_workspaces.clamp(1, MAX_LOCAL_WORKSPACES);
        let def_ws = default_workspaces.clamp(1, max_ws);
        for m_idx in 0..self.monitors.len() {
            let highest_occupied = self
                .windows
                .values()
                .filter(|w| w.monitor == m_idx)
                .map(|w| usize::from(w.workspace))
                .max()
                .unwrap_or(0);
            let mon = &mut self.monitors[m_idx];
            let effective_max = max_ws.max(highest_occupied).max(mon.active_workspace + 1);
            mon.default_workspaces = def_ws;
            mon.max_workspaces = effective_max;
            mon.default_mode = default_mode;
            mon.workspace_modes = workspace_modes.to_vec();
            while mon.workspaces.len() < def_ws {
                let mode = mon.default_mode_for(mon.workspaces.len());
                mon.workspaces.push(AuthoritativeWorkspace::with_mode(mode));
            }
            self.collapse_trailing_empty(m_idx);
        }
    }

    fn collapse_trailing_empty(&mut self, monitor: usize) {
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        let mut len = mon.workspaces.len();
        let default_ws = mon.default_workspaces;
        let active_ws = mon.active_workspace;
        while len > default_ws {
            let idx = len - 1;
            let ws_num = (idx + 1) as u8;
            let occupied = active_ws == idx
                || mon.workspaces[idx].preset.is_some()
                || self
                    .windows
                    .values()
                    .any(|w| w.monitor == monitor && w.workspace == ws_num);
            if occupied {
                break;
            }
            len -= 1;
        }
        self.monitors[monitor].workspaces.truncate(len);
    }

    pub fn workspace_layout_mode(&self, monitor: usize, workspace: u8) -> Option<LayoutMode> {
        let ws_idx = ws_index(workspace).ok()?;
        self.monitors
            .get(monitor)
            .and_then(|m| m.workspaces.get(ws_idx))
            .map(|ws| ws.mode)
    }

    pub fn set_workspace_layout_mode(
        &mut self,
        monitor: usize,
        workspace: u8,
        mode: LayoutMode,
    ) -> Result<(), ModelError> {
        let mon = self
            .monitors
            .get_mut(monitor)
            .ok_or(LayoutError::InvalidMonitor(monitor))?;
        let ws_idx = mon.ensure_workspace(workspace)?;
        mon.workspaces[ws_idx].set_manual(mode);
        Ok(())
    }

    /// Validates that a live native handle still matches the registered window fingerprint.
    pub fn verify_handle(
        &self,
        window: WindowId,
        observed: HandleFingerprint,
    ) -> Result<(), ModelError> {
        let managed = self
            .windows
            .get(&window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        if let Some(expected) = managed.handle
            && expected != observed
        {
            return Err(ModelError::HandleReused {
                window,
                expected,
                observed,
            });
        }
        Ok(())
    }

    pub fn set_min_size(
        &mut self,
        window: WindowId,
        min_size: Option<(i32, i32)>,
    ) -> Result<(), ModelError> {
        let managed = self
            .windows
            .get_mut(&window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        managed.min_size = min_size;
        Ok(())
    }

    pub fn open_window(
        &mut self,
        window: WindowId,
        handle: Option<HandleFingerprint>,
        monitor: Option<usize>,
        workspace: Option<u8>,
        floating: Option<Rect>,
    ) -> Result<(), ModelError> {
        self.open_at(window, handle, monitor, workspace, floating, true)
    }

    pub(crate) fn open_at(
        &mut self,
        window: WindowId,
        handle: Option<HandleFingerprint>,
        monitor: Option<usize>,
        workspace: Option<u8>,
        floating: Option<Rect>,
        follow: bool,
    ) -> Result<(), ModelError> {
        if self.windows.contains_key(&window) {
            return Err(LayoutError::DuplicateWindow(window).into());
        }
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        let mon = &mut self.monitors[target_mon];
        let ws_idx = match workspace {
            Some(w) => mon.ensure_workspace(w)?,
            None => mon.active_workspace,
        };
        let usable = mon.usable_rect;
        let gap = mon.inner_gap_px;
        if follow {
            mon.activate(ws_idx);
        }

        let mode = match floating {
            Some(rect) => {
                mon.workspaces[ws_idx].floating.push(window);
                mon.workspaces[ws_idx].focused_window = Some(window);
                WindowMode::Floating {
                    rect,
                    centered: true,
                    topmost: true,
                }
            }
            None => {
                mon.workspaces[ws_idx].insert_tiled(window, usable, gap)?;
                WindowMode::Tiling
            }
        };

        if follow {
            self.focused_monitor = target_mon;
        } else if let Some(full) = mon.workspaces[ws_idx].fullscreen {
            mon.workspaces[ws_idx].focused_window = Some(full);
        }
        self.windows.insert(
            window,
            ManagedWindow {
                id: window,
                handle,
                monitor: target_mon,
                workspace: (ws_idx + 1) as u8,
                mode,
                min_size: None,
            },
        );
        self.collapse_trailing_empty(target_mon);
        Ok(())
    }

    pub fn close_window(&mut self, window: Option<WindowId>) -> Result<WindowId, ModelError> {
        let id = match window {
            Some(w) => w,
            None => self.focused_window().ok_or(LayoutError::NoFocusedWindow)?,
        };
        let managed = self
            .windows
            .remove(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if self.dragging_window == Some(id) {
            self.dragging_window = None;
        }
        let ws_idx = (managed.workspace - 1) as usize;
        if let Some(mon) = self.monitors.get_mut(managed.monitor) {
            let ws = &mut mon.workspaces[ws_idx];
            ws.remove_tiled(id);
            ws.floating.retain(|&w| w != id);
            if ws.fullscreen == Some(id) {
                ws.fullscreen = None;
            }
            ws.ensure_focus();
        }
        self.collapse_trailing_empty(managed.monitor);
        Ok(id)
    }

    pub fn switch_workspace(
        &mut self,
        monitor: Option<usize>,
        workspace: u8,
    ) -> Result<(), ModelError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        let ws_idx = self.monitors[target_mon].ensure_workspace(workspace)?;
        self.monitors[target_mon].activate(ws_idx);
        self.monitors[target_mon].workspaces[ws_idx].ensure_focus();
        self.collapse_trailing_empty(target_mon);
        self.focused_monitor = target_mon;
        Ok(())
    }

    /// Atomic single-command move-and-follow across workspaces or monitors.
    pub fn move_and_follow(
        &mut self,
        window: Option<WindowId>,
        monitor: Option<usize>,
        workspace: u8,
    ) -> Result<(), ModelError> {
        self.move_to(window, monitor, workspace, true)
    }
    pub(crate) fn move_to(
        &mut self,
        window: Option<WindowId>,
        monitor: Option<usize>,
        workspace: u8,
        follow: bool,
    ) -> Result<(), ModelError> {
        let id = window
            .or_else(|| self.focused_window())
            .ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let dst_mon = monitor.unwrap_or(managed.monitor);
        if dst_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(dst_mon).into());
        }
        let dst_ws_idx = self.monitors[dst_mon].ensure_workspace(workspace)?;
        let src_ws_idx = (managed.workspace - 1) as usize;

        if managed.monitor == dst_mon && src_ws_idx == dst_ws_idx {
            if follow {
                self.focus_window(id)?;
            }
            return Ok(());
        }

        // Remove from source workspace.
        {
            let src_ws = &mut self.monitors[managed.monitor].workspaces[src_ws_idx];
            src_ws.remove_tiled(id);
            src_ws.floating.retain(|&w| w != id);
            if src_ws.fullscreen == Some(id) {
                src_ws.fullscreen = None;
            }
            src_ws.ensure_focus();
        }

        // Insert into destination workspace and activate/focus it atomically.
        let src_usable = self.monitors[managed.monitor].usable_rect;
        let dst_usable = self.monitors[dst_mon].usable_rect;
        let dst_gap = self.monitors[dst_mon].inner_gap_px;
        let dst_ws = &mut self.monitors[dst_mon].workspaces[dst_ws_idx];
        match managed.mode {
            WindowMode::Tiling => {
                dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
            }
            WindowMode::Floating { .. } => {
                dst_ws.floating.push(id);
                dst_ws.focused_window = Some(id);
            }
            WindowMode::Fullscreen { .. } => {
                dst_ws.fullscreen = Some(id);
                dst_ws.focused_window = Some(id);
            }
            WindowMode::NativeFullscreen { previous } => match previous {
                NativeFullscreenPrevious::Tiling => {
                    dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
                }
                NativeFullscreenPrevious::Floating { .. } => {
                    dst_ws.floating.push(id);
                    dst_ws.focused_window = Some(id);
                }
            },
            WindowMode::Minimized { .. } => {
                dst_ws.focused_window = Some(id);
            }
        }
        if follow {
            self.monitors[dst_mon].activate(dst_ws_idx);
            self.focused_monitor = dst_mon;
        } else if let Some(full) = dst_ws.fullscreen {
            dst_ws.focused_window = Some(full);
        }

        if let Some(entry) = self.windows.get_mut(&id) {
            if managed.monitor != dst_mon {
                entry.mode.relocate_float(src_usable, dst_usable);
            }
            entry.monitor = dst_mon;
            entry.workspace = workspace;
        }
        self.collapse_trailing_empty(managed.monitor);
        if managed.monitor != dst_mon {
            self.collapse_trailing_empty(dst_mon);
        }
        Ok(())
    }

    pub fn focus_window(&mut self, window: WindowId) -> Result<(), ModelError> {
        let managed = *self
            .windows
            .get(&window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        let ws_idx = (managed.workspace - 1) as usize;
        self.focused_monitor = managed.monitor;
        self.monitors[managed.monitor].activate(ws_idx);
        if let Some(fullscreen) = self.monitors[managed.monitor].workspaces[ws_idx].fullscreen
            && fullscreen != window
        {
            self.monitors[managed.monitor].workspaces[ws_idx].focused_window = Some(fullscreen);
            self.toggle_fullscreen()?;
        }
        if matches!(managed.mode, WindowMode::Minimized { .. }) {
            self.toggle_minimized_window(window)?;
        }
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];
        ws.select_member(window);
        ws.focused_window = Some(window);
        ws.scroll_start = ws.viewport().start;
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(window);
        }
        self.collapse_trailing_empty(managed.monitor);
        Ok(())
    }

    pub fn focus_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.focus_direction_from(direction, None)
    }

    pub(crate) fn focus_direction_from(
        &mut self,
        direction: Direction,
        before: Option<&[TilePlacement]>,
    ) -> Result<(), ModelError> {
        let monitor = self.focused_monitor;
        if let Some((_, _, id)) = self.scroll_neighbor(direction) {
            return self.focus_window(id);
        }
        let mut visible = Vec::new();
        let placements = before.unwrap_or_else(|| {
            self.collect_visible_placements(&mut visible);
            &visible
        });
        let current = self
            .focused_window()
            .and_then(|id| placements.iter().find(|p| p.window == id));
        let origin = current.map_or(self.monitors[monitor].usable_rect, |p| p.rect);
        if let Some(next) = neighbor(placements, monitor, origin, direction) {
            return self.focus_window(next);
        }
        if let Some(adj) = self.adjacent_monitor(monitor, direction) {
            if let Some(next) = neighbor(placements, adj, origin, direction) {
                return self.focus_window(next);
            }
            self.focused_monitor = adj;
            let mon = &mut self.monitors[adj];
            mon.workspaces[mon.active_workspace].ensure_focus();
        }
        Ok(())
    }

    /// Release coordinates are physical desktop pixels. The dragged HWND has
    /// already moved, so hit-test the assigned slots, never its observed bounds.
    pub fn drop_tile(&mut self, window: WindowId, x: i32, y: i32) -> Result<(), ModelError> {
        let Some(source) = self.window(window) else {
            return Ok(());
        };
        if self.paused
            || source.mode != WindowMode::Tiling
            || self.active_workspace(source.monitor) != Some(source.workspace)
            || self.monitors[source.monitor].workspaces[(source.workspace - 1) as usize]
                .fullscreen
                .is_some()
        {
            return Ok(());
        }
        let Some(dest) = self
            .monitors
            .iter()
            .position(|m| contains_point(m.spec.monitor_rect, x, y))
        else {
            return Ok(());
        };
        let mon = &self.monitors[dest];
        let ws = &mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_some() || ws.floating.iter().any(|id| {
            matches!(self.windows[id].mode, WindowMode::Floating { rect, .. } if contains_point(rect, x, y))
        }) {
            return Ok(());
        }
        if source.monitor != dest {
            return self.transfer_tile(window, dest, x, y);
        }
        let mut slots = self.fitted_slots(dest);
        if slots.len() < 2 {
            return Ok(());
        }
        let from = slot_of(&slots, window)?;
        let edge = mon.promotion_edge(x, y);
        let mon = &mut self.monitors[dest];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if let Some(direction) = edge {
            ws.promote(&mut slots, from, direction);
        } else {
            let target = closest_slot(&slots, x, y);
            if target == from {
                return Ok(());
            }
            let change = drop_change(ws.mode, from, target, slots[target].rect, x, y);
            ws.rearrange(&mut slots, from, change);
        }
        self.focused_monitor = dest;
        Ok(())
    }

    /// Append a slot first, then choose the destination in the resulting geometry.
    /// This keeps existing windows in order regardless of the last focused tile.
    fn transfer_tile(
        &mut self,
        window: WindowId,
        dest: usize,
        x: i32,
        y: i32,
    ) -> Result<(), ModelError> {
        let mon = &mut self.monitors[dest];
        let workspace = (mon.active_workspace + 1) as u8;
        let ws = &mut mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_some() {
            return Ok(());
        }
        ws.focused_window = ws.equal_tiles.last().map(|t| t.id);
        self.move_and_follow(Some(window), Some(dest), workspace)?;
        let mut slots = self.fitted_slots(dest);
        let mon = &mut self.monitors[dest];
        let from = slot_of(&slots, window)?;
        let to = closest_slot(&slots, x, y);
        mon.workspaces[mon.active_workspace].rearrange(&mut slots, from, SlotChange::Insert(to));
        Ok(())
    }

    /// Only a flat row/column can fold adjacent swaps into a single insertion.
    pub(crate) fn linear_slot(&self) -> Option<(SplitAxis, usize, usize)> {
        if self.paused || self.dragging_window.is_some() {
            return None;
        }
        let mon = &self.monitors[self.focused_monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        if !matches!(ws.mode, LayoutMode::EqualColumns | LayoutMode::Rows)
            || ws.fullscreen.is_some()
            || !ws.stacks.is_empty()
        {
            return None;
        }
        let id = ws.focused_window?;
        if self.window(id)?.mode != WindowMode::Tiling {
            return None;
        }
        let i = ws.equal_tiles.iter().position(|t| t.id == id)?;
        Some((ws.mode.axis(), i, ws.equal_tiles.len()))
    }

    pub(crate) fn move_to_slot(&mut self, slot: usize) -> Result<(), ModelError> {
        let Some((_, from, len)) = self.linear_slot() else {
            return Ok(());
        };
        if slot >= len || slot == from {
            return Ok(());
        }
        let index = self.focused_monitor;
        let mut slots = self.fitted_slots(index);
        let mon = &mut self.monitors[index];
        if slots.len() == len {
            mon.workspaces[mon.active_workspace].rearrange(
                &mut slots,
                from,
                SlotChange::Insert(slot),
            );
        }
        Ok(())
    }

    /// Both arrow commands cross at monitor edges. Plain arrows also promote
    /// a tile to a new main pane when the requested edge has no neighbor.
    pub fn move_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.move_or_swap(direction, true)
    }

    pub fn swap_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.move_or_swap(direction, false)
    }

    fn move_or_swap(&mut self, direction: Direction, promote: bool) -> Result<(), ModelError> {
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let monitor = self.focused_monitor;
        let mon = &self.monitors[monitor];
        let usable = mon.usable_rect;
        let managed = self
            .windows
            .get_mut(&focused)
            .ok_or(LayoutError::WindowNotFound(focused))?;
        match &mut managed.mode {
            WindowMode::Floating { rect, centered, .. } if promote => {
                *centered = false;
                match direction {
                    Direction::Up => rect.y = usable.top(),
                    Direction::Down => rect.y = usable.bottom() - rect.height,
                    Direction::Left => rect.x = usable.left(),
                    Direction::Right => rect.x = usable.right() - rect.width,
                }
                return Ok(());
            }
            WindowMode::Tiling => {}
            WindowMode::NativeFullscreen { .. } => return Ok(()),
            _ => {
                if !promote && let Some(adj) = self.adjacent_monitor(monitor, direction) {
                    let workspace = (self.monitors[adj].active_workspace + 1) as u8;
                    self.move_and_follow(Some(focused), Some(adj), workspace)?;
                }
                return Ok(());
            }
        }
        if let Some((a, b, _)) = self.scroll_neighbor(direction) {
            let mon = &mut self.monitors[monitor];
            let ws = &mut mon.workspaces[mon.active_workspace];
            ws.equal_tiles.swap(a, b);
            ws.dwindle.reorder(ws.equal_tiles.iter().map(|t| t.id));
            ws.scroll_start = ws.viewport().start;
            return Ok(());
        }
        let mut slots = self.fitted_slots(monitor);
        let from = slot_of(&slots, focused)?;
        let rect = slots[from].rect;
        if let Some(other) = neighbor(&slots, monitor, rect, direction) {
            let to = slot_of(&slots, other)?;
            let mon = &mut self.monitors[monitor];
            mon.workspaces[mon.active_workspace].rearrange(&mut slots, from, SlotChange::Swap(to));
        } else if let Some(adj) = self.adjacent_monitor(monitor, direction) {
            let dest = self.monitors[adj].usable_rect;
            let cx = (rect.center_x_2x() / 2) as i32;
            let cy = (rect.center_y_2x() / 2) as i32;
            let (x, y) = match direction {
                Direction::Right => (dest.left(), cy),
                Direction::Left => (dest.right() - 1, cy),
                Direction::Down => (cx, dest.top()),
                Direction::Up => (cx, dest.bottom() - 1),
            };
            self.transfer_tile(focused, adj, x, y)?;
        } else if promote
            && slots.len() > 1
            && mon.workspaces[mon.active_workspace].mode != LayoutMode::Scrolling
        {
            let spans_edge = match direction {
                Direction::Up | Direction::Down => rect.width == usable.width,
                Direction::Left | Direction::Right => rect.height == usable.height,
            };
            if !spans_edge {
                let mon = &mut self.monitors[monitor];
                mon.workspaces[mon.active_workspace].promote(&mut slots, from, direction);
            }
        }
        Ok(())
    }

    pub fn resize_focused(
        &mut self,
        axis: ResizeAxis,
        delta_percent: i32,
    ) -> Result<(), ModelError> {
        if delta_percent == 0 {
            return Ok(());
        }
        let m_idx = self.focused_monitor;
        let ws_idx = self.monitors[m_idx].active_workspace;
        let focused = self.monitors[m_idx].workspaces[ws_idx]
            .focused_window
            .ok_or(LayoutError::NoFocusedWindow)?;
        if matches!(
            self.windows.get(&focused).map(|w| w.mode),
            Some(WindowMode::NativeFullscreen { .. })
        ) {
            return Ok(());
        }

        let ws = &self.monitors[m_idx].workspaces[ws_idx];
        let Some(index) = ws.equal_tiles.iter().position(|t| t.id == focused) else {
            return Ok(());
        };
        if ws.equal_tiles.len() < 2 {
            return Ok(());
        }
        let split = match axis {
            ResizeAxis::Width => SplitAxis::Horizontal,
            ResizeAxis::Height => SplitAxis::Vertical,
        };
        // Determine the affected weights before paying for the rollback snapshot.
        enum ResizeTarget {
            Dwindle,
            MainRatio,
            Weights(std::ops::Range<usize>),
        }
        let count = ws.equal_tiles.len();
        let target = match ws.mode {
            LayoutMode::Dwindle => ResizeTarget::Dwindle,
            LayoutMode::EqualColumns | LayoutMode::Rows if split == ws.mode.axis() => {
                ResizeTarget::Weights(0..count)
            }
            LayoutMode::Scrolling if axis == ResizeAxis::Width => {
                ResizeTarget::Weights(ws.viewport())
            }
            LayoutMode::Grid if axis == ResizeAxis::Width => {
                let cols = grid_columns(count);
                let start = index / cols * cols;
                ResizeTarget::Weights(start..(start + cols).min(count))
            }
            LayoutMode::EqualColumns
            | LayoutMode::Rows
            | LayoutMode::Grid
            | LayoutMode::Scrolling => return Ok(()),
            _ if split == ws.mode.axis() => ResizeTarget::MainRatio,
            _ => ResizeTarget::Weights(1..count),
        };
        if let ResizeTarget::Weights(range) = &target
            && (range.len() < 2 || !range.contains(&index))
        {
            return Ok(());
        }

        // Snapshot weights/dwindle before applying so minimum-size refusal can roll back cleanly.
        let prev_ws = self.monitors[m_idx].workspaces[ws_idx].clone();
        let mut previous = Vec::new();
        self.monitors[m_idx].emit(m_idx, ws_idx, &mut previous);

        let ws = &mut self.monitors[m_idx].workspaces[ws_idx];
        match target {
            ResizeTarget::Dwindle => {
                ws.dwindle.set_focus(focused)?;
                ws.dwindle.resize(axis, delta_percent)?;
            }
            ResizeTarget::Weights(range) => {
                let offset = index - range.start;
                resize_weights(&mut ws.equal_tiles[range], offset, delta_percent);
            }
            ResizeTarget::MainRatio => {
                let sign = if index == 0 { 1 } else { -1 };
                let delta = sign * i64::from(delta_percent) * 100;
                ws.main_ratio_bps = (i64::from(ws.main_ratio_bps) + delta).clamp(
                    i64::from(MIN_SPLIT_RATIO_BPS),
                    i64::from(MAX_SPLIT_RATIO_BPS),
                ) as u16;
            }
        }

        // Enforce minimum-size constraints: roll back if any window falls below its min_size.
        let mut requested = Vec::new();
        self.monitors[m_idx].emit(m_idx, ws_idx, &mut requested);
        let fitted = self.fitted_slots(m_idx);
        // A key step may improve a pre-existing constraint even while the
        // raw weights still fall short. Refuse steps that worsen a deficit.
        for p in &requested {
            if let Some(managed) = self.windows.get(&p.window)
                && let Some((min_w, min_h)) = managed.min_size
                && (p.rect.width < min_w || p.rect.height < min_h)
            {
                if previous.iter().any(|old| {
                    old.window == p.window
                        && old.rect.width.min(min_w) <= p.rect.width
                        && old.rect.height.min(min_h) <= p.rect.height
                }) && fitted.iter().any(|placed| {
                    placed.window == p.window
                        && placed.rect.width >= min_w
                        && placed.rect.height >= min_h
                }) {
                    continue;
                }
                self.monitors[m_idx].workspaces[ws_idx] = prev_ws;
                return Err(ModelError::MinSizeRefused {
                    window: p.window,
                    min_width: min_w,
                    min_height: min_h,
                });
            }
        }
        Ok(())
    }

    pub fn toggle_floating(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let ws_idx = (managed.workspace - 1) as usize;
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Tiling => {
                ws.remove_tiled(id);
                let float_w = (usable.width * 2 / 3).max(320).min(usable.width);
                let float_h = (usable.height * 2 / 3).max(240).min(usable.height);
                let rect = Rect::new(
                    usable.x + (usable.width - float_w) / 2,
                    usable.y + (usable.height - float_h) / 2,
                    float_w,
                    float_h,
                );
                ws.floating.push(id);
                ws.focused_window = Some(id);
                WindowMode::Floating {
                    rect,
                    centered: true,
                    topmost: true,
                }
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.insert_tiled(id, usable, gap)?;
                WindowMode::Tiling
            }
            other => other,
        };

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    pub fn toggle_fullscreen(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let ws_idx = (managed.workspace - 1) as usize;
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Fullscreen {
                previous_was_floating,
            } => {
                ws.fullscreen = None;
                if previous_was_floating {
                    ws.floating.push(id);
                    let float_w = (usable.width * 2 / 3).max(320).min(usable.width);
                    let float_h = (usable.height * 2 / 3).max(240).min(usable.height);
                    WindowMode::Floating {
                        rect: Rect::new(
                            usable.x + (usable.width - float_w) / 2,
                            usable.y + (usable.height - float_h) / 2,
                            float_w,
                            float_h,
                        ),
                        centered: true,
                        topmost: true,
                    }
                } else {
                    ws.insert_tiled(id, usable, gap)?;
                    WindowMode::Tiling
                }
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.fullscreen = Some(id);
                ws.focused_window = Some(id);
                WindowMode::Fullscreen {
                    previous_was_floating: true,
                }
            }
            WindowMode::Tiling => {
                ws.remove_tiled(id);
                ws.fullscreen = Some(id);
                ws.focused_window = Some(id);
                WindowMode::Fullscreen {
                    previous_was_floating: false,
                }
            }
            WindowMode::NativeFullscreen { .. } | WindowMode::Minimized { .. } => managed.mode,
        };

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    pub fn set_native_fullscreen(
        &mut self,
        window: WindowId,
        active: bool,
    ) -> Result<bool, ModelError> {
        let managed = self
            .windows
            .get_mut(&window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        let next_mode = if active {
            match managed.mode {
                WindowMode::Tiling => WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Tiling,
                },
                WindowMode::Floating {
                    rect,
                    centered,
                    topmost,
                } => WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating {
                        rect,
                        centered,
                        topmost,
                    },
                },
                WindowMode::NativeFullscreen { .. }
                | WindowMode::Fullscreen { .. }
                | WindowMode::Minimized { .. } => return Ok(false),
            }
        } else {
            match managed.mode {
                WindowMode::NativeFullscreen { previous } => match previous {
                    NativeFullscreenPrevious::Tiling => WindowMode::Tiling,
                    NativeFullscreenPrevious::Floating {
                        rect,
                        centered,
                        topmost,
                    } => WindowMode::Floating {
                        rect,
                        centered,
                        topmost,
                    },
                },
                _ => return Ok(false),
            }
        };
        managed.mode = next_mode;
        Ok(true)
    }

    pub fn toggle_minimized(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        self.toggle_minimized_window(id)
    }

    pub fn minimize_window(&mut self, id: WindowId) -> Result<(), ModelError> {
        if matches!(
            self.window(id).map(|w| w.mode),
            Some(WindowMode::Minimized { .. })
        ) {
            return Ok(());
        }
        self.toggle_minimized_window(id)
    }

    fn toggle_minimized_window(&mut self, id: WindowId) -> Result<(), ModelError> {
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let ws_idx = (managed.workspace - 1) as usize;
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Minimized {
                previous_was_floating,
            } => {
                if previous_was_floating {
                    ws.floating.push(id);
                    ws.focused_window = Some(id);
                    WindowMode::Floating {
                        rect: usable,
                        centered: true,
                        topmost: true,
                    }
                } else {
                    ws.insert_tiled(id, usable, gap)?;
                    WindowMode::Tiling
                }
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating: true,
                }
            }
            WindowMode::Tiling => {
                ws.remove_tiled(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating: false,
                }
            }
            WindowMode::Fullscreen {
                previous_was_floating,
            } => {
                ws.fullscreen = None;
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating,
                }
            }
            WindowMode::NativeFullscreen { previous } => {
                let previous_was_floating = match previous {
                    NativeFullscreenPrevious::Tiling => {
                        ws.remove_tiled(id);
                        false
                    }
                    NativeFullscreenPrevious::Floating { .. } => {
                        ws.floating.retain(|&w| w != id);
                        true
                    }
                };
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating,
                }
            }
        };

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    pub fn toggle_split_axis(&mut self) {
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        ws.set_manual(ws.mode.toggled());
    }

    /// Removes a disconnected monitor and migrates all its managed windows to a surviving monitor.
    pub fn remove_monitor(&mut self, removed_idx: usize) -> Result<usize, ModelError> {
        if self.monitors.len() <= 1 {
            return Err(ModelError::CannotRemoveLastMonitor);
        }
        if removed_idx >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(removed_idx).into());
        }

        let removed = self.monitors.remove(removed_idx);
        let fallback_idx = if removed_idx == 0 { 0 } else { removed_idx - 1 };

        // Minimized windows retain membership without occupying a tile.
        let mut migrated = 0usize;
        let mut needed_minimized_ws: Vec<u8> = Vec::new();
        let mut highest_migrated_ws = 0usize;
        for win in self.windows.values_mut() {
            if win.monitor == removed_idx {
                highest_migrated_ws = highest_migrated_ws.max(usize::from(win.workspace));
                if matches!(win.mode, WindowMode::Minimized { .. }) {
                    win.monitor = fallback_idx;
                    needed_minimized_ws.push(win.workspace);
                    migrated += 1;
                }
            } else if win.monitor > removed_idx {
                win.monitor -= 1;
            }
        }
        if highest_migrated_ws > self.monitors[fallback_idx].max_workspaces {
            self.monitors[fallback_idx].max_workspaces = highest_migrated_ws;
        }
        for ws_num in needed_minimized_ws {
            let _ = self.monitors[fallback_idx].ensure_workspace(ws_num);
        }

        // Migrate every window from the disconnected monitor to the fallback monitor's matching workspace.
        let fallback_usable = self.monitors[fallback_idx].usable_rect;
        let fallback_gap = self.monitors[fallback_idx].inner_gap_px;
        for (ws_idx, ws) in removed.workspaces.into_iter().enumerate() {
            if ws.equal_tiles.is_empty() && ws.floating.is_empty() && ws.fullscreen.is_none() {
                continue;
            }
            let ws_num = (ws_idx + 1) as u8;
            let Ok(dst_idx) = self.monitors[fallback_idx].ensure_workspace(ws_num) else {
                continue;
            };
            let dst_ws = &mut self.monitors[fallback_idx].workspaces[dst_idx];
            for tile in ws.equal_tiles {
                let _ = dst_ws.insert_tiled(tile.id, fallback_usable, fallback_gap);
                if let Some(w) = self.windows.get_mut(&tile.id) {
                    w.monitor = fallback_idx;
                }
                migrated += 1;
            }
            for stack in ws.stacks {
                for id in stack.iter().skip(1) {
                    if let Some(w) = self.windows.get_mut(id) {
                        w.monitor = fallback_idx;
                        migrated += 1;
                    }
                }
                dst_ws.stacks.push(stack);
            }
            for fl in ws.floating {
                dst_ws.floating.push(fl);
                if let Some(w) = self.windows.get_mut(&fl) {
                    w.mode.relocate_float(removed.usable_rect, fallback_usable);
                    w.monitor = fallback_idx;
                }
                migrated += 1;
            }
            if let Some(fs_id) = ws.fullscreen {
                dst_ws.fullscreen = Some(fs_id);
                if let Some(w) = self.windows.get_mut(&fs_id) {
                    w.monitor = fallback_idx;
                }
                migrated += 1;
            }
        }

        if self.focused_monitor == removed_idx {
            self.focused_monitor = fallback_idx;
        } else if self.focused_monitor > removed_idx {
            self.focused_monitor -= 1;
        }
        self.collapse_trailing_empty(fallback_idx);
        Ok(migrated)
    }

    pub fn bump_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    fn fitted_slots(&self, index: usize) -> Vec<TilePlacement> {
        let mon = &self.monitors[index];
        let ws = &mon.workspaces[mon.active_workspace];
        let mut tiles = Vec::with_capacity(ws.equal_tiles.len());
        mon.emit(index, mon.active_workspace, &mut tiles);
        self.fit_native_minima(&mut tiles, ws.mode);
        tiles
    }

    pub fn collect_workspace_placements(
        &self,
        monitor: usize,
        workspace: u8,
        out: &mut Vec<TilePlacement>,
    ) {
        out.clear();
        let Ok(ws_idx) = ws_index(workspace) else {
            return;
        };
        if let Some(mon) = self.monitors.get(monitor)
            && ws_idx < mon.workspaces.len()
        {
            self.append_workspace_placements(monitor, ws_idx, out);
        }
    }

    pub fn collect_visible_placements(&self, out: &mut Vec<TilePlacement>) {
        out.clear();
        for (m_idx, mon) in self.monitors.iter().enumerate() {
            self.append_workspace_placements(m_idx, mon.active_workspace, out);
        }
    }

    fn append_workspace_placements(
        &self,
        m_idx: usize,
        ws_idx: usize,
        out: &mut Vec<TilePlacement>,
    ) {
        let mon = &self.monitors[m_idx];
        let ws_num = (ws_idx + 1) as u8;
        let ws = &mon.workspaces[ws_idx];

        if let Some(fs_id) = ws.fullscreen {
            out.push(TilePlacement {
                window: fs_id,
                monitor: m_idx,
                workspace: ws_num,
                rect: mon.spec.monitor_rect,
            });
            return;
        }

        let start = out.len();
        mon.emit(m_idx, ws_idx, out);
        self.fit_native_minima(&mut out[start..], ws.mode);
        for p in &mut out[start..] {
            if matches!(
                self.windows.get(&p.window).map(|w| w.mode),
                Some(WindowMode::NativeFullscreen { .. })
            ) {
                p.rect = mon.spec.monitor_rect;
            }
        }

        for &fl_id in &ws.floating {
            if let Some(managed) = self.windows.get(&fl_id) {
                match managed.mode {
                    WindowMode::Floating { rect, .. } => {
                        out.push(TilePlacement {
                            window: fl_id,
                            monitor: m_idx,
                            workspace: ws_num,
                            rect,
                        });
                    }
                    WindowMode::NativeFullscreen { .. } => {
                        out.push(TilePlacement {
                            window: fl_id,
                            monitor: m_idx,
                            workspace: ws_num,
                            rect: mon.spec.monitor_rect,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    fn adjacent_monitor(&self, from: usize, direction: Direction) -> Option<usize> {
        let src = self.monitors[from].spec.monitor_rect;
        self.monitors
            .iter()
            .enumerate()
            .filter_map(|(idx, mon)| {
                let (overlap_tier, gap, cross) =
                    directional_score(src, mon.spec.monitor_rect, direction)?;
                // Monitors must actually face each other across this edge.
                (overlap_tier == 0).then_some((gap, cross, idx))
            })
            .min()
            .map(|(_, _, idx)| idx)
    }
}

fn contains_point(rect: Rect, x: i32, y: i32) -> bool {
    (rect.left()..rect.right()).contains(&x) && (rect.top()..rect.bottom()).contains(&y)
}

fn slot_of(slots: &[TilePlacement], id: WindowId) -> Result<usize, LayoutError> {
    slots
        .iter()
        .position(|slot| slot.window == id)
        .ok_or(LayoutError::WindowNotFound(id))
}

fn closest_slot(slots: &[TilePlacement], x: i32, y: i32) -> usize {
    slots
        .iter()
        .enumerate()
        .min_by_key(|(_, slot)| {
            let r = slot.rect;
            let dx = (r.left() - x).max(x - r.right() + 1).max(0);
            let dy = (r.top() - y).max(y - r.bottom() + 1).max(0);
            i64::from(dx) + i64::from(dy)
        })
        .expect("nonempty workspace")
        .0
}

fn drop_change(
    mode: LayoutMode,
    from: usize,
    target: usize,
    rect: Rect,
    x: i32,
    y: i32,
) -> SlotChange {
    // The middle half swaps. The leading and trailing quarters insert.
    let dx = (i64::from(x) * 2 - rect.center_x_2x()) as f64 / f64::from(rect.width.max(1));
    let dy = (i64::from(y) * 2 - rect.center_y_2x()) as f64 / f64::from(rect.height.max(1));
    let offset = match mode {
        LayoutMode::Rows => dy,
        LayoutMode::EqualColumns => dx,
        _ if dy.abs() > dx.abs() => dy,
        _ => dx,
    };
    if offset.abs() < 0.5 {
        SlotChange::Swap(target)
    } else {
        let boundary = target + usize::from(offset > 0.0);
        SlotChange::Insert(boundary - usize::from(from < boundary))
    }
}

fn neighbor(
    placements: &[TilePlacement],
    monitor: usize,
    origin: Rect,
    direction: Direction,
) -> Option<WindowId> {
    placements
        .iter()
        .filter(|p| p.monitor == monitor)
        .filter_map(|p| Some((directional_score(origin, p.rect, direction)?, p.window)))
        .min_by_key(|&(score, _)| score)
        .map(|(_, id)| id)
}

/// Read-only shadow mode comparison between predicted model state and observed desktop state.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct ShadowDisagreement {
    pub window: WindowId,
    pub message: String,
}

pub fn compare_shadow_state(
    predicted: &[TilePlacement],
    observed: &[TilePlacement],
    tolerance_px: i32,
) -> Vec<ShadowDisagreement> {
    let mut diffs = Vec::new();
    for p in predicted {
        match observed.iter().find(|o| o.window == p.window) {
            Some(o) => {
                if o.monitor != p.monitor || o.workspace != p.workspace {
                    diffs.push(ShadowDisagreement {
                        window: p.window,
                        message: format!(
                            "location mismatch: predicted m{}:ws{}, observed m{}:ws{}",
                            p.monitor, p.workspace, o.monitor, o.workspace
                        ),
                    });
                } else {
                    let delta = p.rect.max_boundary_delta(o.rect);
                    if delta > tolerance_px {
                        diffs.push(ShadowDisagreement {
                            window: p.window,
                            message: format!(
                                "rect mismatch by {delta} px: predicted {}, observed {}",
                                p.rect, o.rect
                            ),
                        });
                    }
                }
            }
            None => diffs.push(ShadowDisagreement {
                window: p.window,
                message: "predicted visible window missing in observed desktop".to_owned(),
            }),
        }
    }
    for o in observed {
        if !predicted.iter().any(|p| p.window == o.window) {
            diffs.push(ShadowDisagreement {
                window: o.window,
                message: "unexpected visible window in observed desktop".to_owned(),
            });
        }
    }
    diffs
}

pub(crate) fn diff_visibility(
    before: &[TilePlacement],
    after: &[TilePlacement],
) -> Vec<VisibilityChange> {
    let mut changes = Vec::new();
    for b in before {
        if !after.iter().any(|a| a.window == b.window) {
            changes.push(VisibilityChange {
                window: b.window,
                before: Visibility::Visible,
                after: Visibility::Hidden,
            });
        }
    }
    for a in after {
        if !before.iter().any(|b| b.window == a.window) {
            changes.push(VisibilityChange {
                window: a.window,
                before: Visibility::Hidden,
                after: Visibility::Visible,
            });
        }
    }
    changes
}

fn ws_index(workspace: u8) -> Result<usize, LayoutError> {
    if (1..=MAX_LOCAL_WORKSPACES as u8).contains(&workspace) {
        Ok((workspace - 1) as usize)
    } else {
        Err(LayoutError::InvalidWorkspace(workspace))
    }
}

fn grid_columns(count: usize) -> usize {
    let root = count.isqrt();
    root + usize::from(root * root < count)
}

fn resize_weights(tiles: &mut [EqualTile], focused: usize, delta_percent: i32) {
    if tiles.len() < 2 {
        return;
    }
    let total: i64 = tiles.iter().map(|t| i64::from(t.weight)).sum();
    let min = i64::from(MIN_TILE_WEIGHT);
    let siblings = (tiles.len() - 1) as i64;
    let current = i64::from(tiles[focused].weight);
    let desired =
        (current + total * i64::from(delta_percent) / 100).clamp(min, total - siblings * min);
    tiles[focused].weight = desired as u32;
    let mut remaining = current - desired;
    let mut available = if remaining < 0 {
        total - current - siblings * min
    } else {
        siblings
    };
    for (i, tile) in tiles.iter_mut().enumerate() {
        if i == focused || remaining == 0 {
            continue;
        }
        let weight = i64::from(tile.weight);
        let share = if remaining < 0 { weight - min } else { 1 };
        let change = remaining * share / available;
        tile.weight = (weight + change) as u32;
        available -= share;
        remaining -= change;
    }
}

fn partition(
    usable: Rect,
    inner_gap: i32,
    axis: SplitAxis,
    n: usize,
    weight: impl Fn(usize) -> u32,
    mut emit: impl FnMut(usize, Rect),
) {
    if n == 0 || usable.is_empty() {
        return;
    }
    if n == 1 {
        emit(0, usable);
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
    let total_w: u64 = (0..n).map(|i| u64::from(weight(i))).sum();

    let mut sizes = vec![0i32; n];
    let mut rems = vec![0u64; n];
    let mut order: Vec<usize> = (0..n).collect();
    let mut sum_base = 0u64;
    for i in 0..n {
        let num = available * u64::from(weight(i));
        let base = num / total_w;
        sizes[i] = base as i32;
        rems[i] = num % total_w;
        sum_base += base;
    }
    let leftover = available.saturating_sub(sum_base) as usize;
    if leftover > 0 {
        order.sort_unstable_by(|&a, &b| rems[b].cmp(&rems[a]).then_with(|| b.cmp(&a)));
        for &idx in order.iter().take(leftover) {
            sizes[idx] += 1;
        }
    }

    let mut cursor = origin;
    for (i, extent) in sizes.into_iter().enumerate() {
        let rect = match axis {
            SplitAxis::Horizontal => Rect::new(cursor, usable.y, extent, usable.height),
            SplitAxis::Vertical => Rect::new(usable.x, cursor, usable.width, extent),
        };
        emit(i, rect);
        cursor = cursor.saturating_add(extent).saturating_add(effective_gap);
    }
}

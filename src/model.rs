use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(any(windows, test))]
pub(crate) mod desktop;
mod geometry;
mod modes;
mod movement;
mod profiles;
mod workspace;
pub(crate) use geometry::float_destination;
use movement::neighbor;
use profiles::{LayoutPreset, MonitorOptions};
pub use workspace::AutoLayout;
use workspace::LayoutSource;

use crate::layout::dwindle::{
    DEFAULT_SPLIT_RATIO_BPS, DwindleTree, InsertionSide, MAX_SPLIT_RATIO_BPS, MIN_SPLIT_RATIO_BPS,
    directional_score, split_rect,
};
use crate::layout::{
    DEFAULT_TILE_WEIGHT, Direction, LOCAL_WORKSPACES, LayoutError, MAX_LOCAL_WORKSPACES,
    MIN_TILE_WEIGHT, MonitorSpec, Rect, ResizeAxis, SplitAxis, TilePlacement, VisibilityChange,
    WindowId, compute_visibility_changes, partition,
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
    #[serde(flatten)]
    layout_source: LayoutSource,
    equal_tiles: Vec<EqualTile>,
    dwindle: DwindleTree,
    floating: Vec<WindowId>,
    /// Fills the display. A tiled app keeps its tile, which it returns to.
    fullscreen: Option<WindowId>,
    /// Floating windows that appeared over the fullscreen app, like its own dialogs.
    #[serde(default)]
    above_fullscreen: Vec<WindowId>,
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
            layout_source: LayoutSource::Default,
            equal_tiles: Vec::new(),
            dwindle: DwindleTree::new(InsertionSide::Second),
            floating: Vec::new(),
            fullscreen: None,
            above_fullscreen: Vec::new(),
            focused_window: None,
        }
    }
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

    /// The user sees a window that comes with the focus, also over a fullscreen app.
    fn push_float(&mut self, id: WindowId, focused: bool) {
        self.floating.push(id);
        if focused && self.fullscreen.is_some() {
            self.above_fullscreen.push(id);
        }
    }

    /// Whether a window can be seen while another one fills the display.
    fn shows(&self, id: WindowId) -> bool {
        self.fullscreen
            .is_none_or(|full| full == id || self.above_fullscreen.contains(&id))
    }

    /// A window that leaves, or that stops filling the display.
    fn forget_fullscreen(&mut self, id: WindowId) {
        self.above_fullscreen.retain(|&w| w != id);
        if self.fullscreen == Some(id) {
            self.fullscreen = None;
            self.above_fullscreen.clear();
        }
    }

    fn ensure_focus(&mut self) {
        if let Some(fw) = self.focused_window
            && self.shows(fw)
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
            if floating.is_none() {
                self.leave_fullscreen(target_mon, ws_idx)?;
            }
        }
        let mon = &mut self.monitors[target_mon];

        let mode = match floating {
            Some(rect) => {
                let ws = &mut mon.workspaces[ws_idx];
                ws.push_float(window, follow);
                ws.focused_window = Some(window);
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
            ws.forget_fullscreen(id);
            ws.ensure_focus();
        }
        self.collapse_trailing_empty(managed.monitor);
        Ok(id)
    }

    pub fn bump_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }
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
    compute_visibility_changes(before, after, &mut changes);
    changes
}

fn ws_index(workspace: u8) -> Result<usize, LayoutError> {
    if (1..=MAX_LOCAL_WORKSPACES as u8).contains(&workspace) {
        Ok((workspace - 1) as usize)
    } else {
        Err(LayoutError::InvalidWorkspace(workspace))
    }
}

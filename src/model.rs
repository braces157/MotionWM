use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(any(windows, test))]
pub(crate) mod desktop;
mod edges;
mod geometry;
mod modes;
mod movement;
mod profiles;
mod scratchpad;
mod strip;
pub mod tags;
mod workspace;
pub(crate) use geometry::float_destination;
use movement::neighbor;
use profiles::{LayoutPreset, MonitorOptions};
pub use strip::{ColumnChange, Strips};
use strip::{ColumnWidth, StripOptions, View};
pub use tags::TagMask;
pub use workspace::AutoLayout;
use workspace::LayoutSource;

use crate::config::{
    DEFAULT_FLOATING_RESIZE_PRESETS, DEFAULT_TILED_RESIZE_PRESETS, SizeAmount, SizeConfig,
};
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
    Deck,
    CenterTile,
    Spiral,
    VerticalDeck,
    VerticalGrid,
    Tgmix,
    Monocle,
}

impl LayoutMode {
    pub const ALL: [Self; 16] = [
        Self::EqualColumns,
        Self::Rows,
        Self::Grid,
        Self::VerticalStack,
        Self::HorizontalStack,
        Self::RightMainVerticalStack,
        Self::BottomMainHorizontalStack,
        Self::Dwindle,
        Self::Scrolling,
        Self::Deck,
        Self::CenterTile,
        Self::Spiral,
        Self::VerticalDeck,
        Self::VerticalGrid,
        Self::Tgmix,
        Self::Monocle,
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
            Self::Deck => "deck",
            Self::CenterTile => "center_tile",
            Self::Spiral => "spiral",
            Self::VerticalDeck => "vertical_deck",
            Self::VerticalGrid => "vertical_grid",
            Self::Tgmix => "tgmix",
            Self::Monocle => "monocle",
        }
    }

    /// True for horizontal or vertical master+deck card layouts.
    pub const fn is_deck(self) -> bool {
        matches!(self, Self::Deck | Self::VerticalDeck)
    }

    /// True for classic 2-zone master-and-stack layouts.
    pub const fn is_master_stack(self) -> bool {
        matches!(
            self,
            Self::VerticalStack
                | Self::HorizontalStack
                | Self::RightMainVerticalStack
                | Self::BottomMainHorizontalStack
        )
    }

    /// Axis dividing the main pane from its siblings.
    pub const fn axis(self) -> SplitAxis {
        match self {
            Self::Rows
            | Self::HorizontalStack
            | Self::BottomMainHorizontalStack
            | Self::VerticalDeck => SplitAxis::Vertical,
            _ => SplitAxis::Horizontal,
        }
    }

    fn toggled(self) -> Self {
        match self {
            Self::EqualColumns
            | Self::Dwindle
            | Self::Scrolling
            | Self::CenterTile
            | Self::Spiral
            | Self::Tgmix
            | Self::Monocle => Self::Rows,
            Self::Rows => Self::EqualColumns,
            Self::Grid => Self::VerticalGrid,
            Self::VerticalGrid => Self::Grid,
            Self::Deck => Self::VerticalDeck,
            Self::VerticalDeck => Self::Deck,
            Self::VerticalStack => Self::HorizontalStack,
            Self::HorizontalStack => Self::VerticalStack,
            Self::RightMainVerticalStack => Self::BottomMainHorizontalStack,
            Self::BottomMainHorizontalStack => Self::RightMainVerticalStack,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct SavedFloat {
    pub rect: Rect,
    pub centered: bool,
    pub topmost: bool,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum NativeFullscreenPrevious {
    Tiling,
    Floating {
        rect: Rect,
        centered: bool,
        topmost: bool,
        #[serde(default)]
        pinned: bool,
    },
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum WindowMode {
    Tiling,
    Floating {
        rect: Rect,
        centered: bool,
        topmost: bool,
        #[serde(default)]
        pinned: bool,
    },
    Fullscreen {
        previous_was_floating: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        floating: Option<SavedFloat>,
        /// Fill the monitor work area (`work_rect`, 0 outer gaps, bars visible) instead of `monitor_rect`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        to_edges: bool,
    },
    NativeFullscreen {
        previous: NativeFullscreenPrevious,
    },
    Minimized {
        previous_was_floating: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        floating: Option<SavedFloat>,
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
    /// Last tiled strip column width remembered across moves, stacking, and minimize/restore.
    tiled_width: ColumnWidth,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
struct EqualTile {
    id: WindowId,
    weight: u32,
    /// On a strip, it lies in the same column as the tile before it.
    #[serde(default)]
    below: bool,
    /// How wide that column is. The one of its first tile counts.
    #[serde(default)]
    width: ColumnWidth,
}

type Windows = HashMap<WindowId, ManagedWindow>;

const fn default_nmaster() -> u8 {
    crate::config::DEFAULT_NMASTER
}

fn is_default_nmaster(n: &u8) -> bool {
    *n == crate::config::DEFAULT_NMASTER
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AuthoritativeWorkspace {
    #[serde(default)]
    preset: Option<LayoutPreset>,
    #[serde(skip)]
    strip: StripOptions,
    #[serde(skip)]
    view: View,
    /// The tiles, from the one that the user worked in last.
    #[serde(skip)]
    history: Vec<WindowId>,
    /// The windows that had the focus, the most recent first, tiles and floats alike.
    #[serde(skip)]
    recent_focus: Vec<WindowId>,
    mode: LayoutMode,
    main_ratio_bps: u16,
    #[serde(
        default = "default_nmaster",
        skip_serializing_if = "is_default_nmaster"
    )]
    nmaster: u8,
    #[serde(default)]
    stacks: Vec<Vec<WindowId>>,
    #[serde(skip)]
    preselect: Option<Direction>,
    #[serde(skip)]
    pre_monocle: Option<(LayoutMode, LayoutSource)>,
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
            strip: StripOptions::default(),
            view: View::default(),
            history: Vec::new(),
            recent_focus: Vec::new(),
            mode: LayoutMode::EqualColumns,
            main_ratio_bps: DEFAULT_SPLIT_RATIO_BPS,
            nmaster: default_nmaster(),
            stacks: Vec::new(),
            preselect: None,
            pre_monocle: None,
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
    fn with_defaults(mode: LayoutMode, nmaster: u8, main_ratio_bps: u16) -> Self {
        Self {
            mode,
            nmaster: nmaster.clamp(1, 8),
            main_ratio_bps: main_ratio_bps.clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS),
            ..Self::default()
        }
    }

    /// Gives a window the focus, and remembers it for switching between tiles and floats.
    fn set_focus(&mut self, id: Option<WindowId>) {
        self.focused_window = id;
        if let Some(id) = id {
            self.remember_focus(id);
        }
    }

    fn remember_focus(&mut self, id: WindowId) {
        if self.recent_focus.first() == Some(&id) {
            return;
        }
        self.recent_focus.retain(|&w| w != id);
        self.recent_focus.insert(0, id);
    }

    fn tiling_contains(&self, id: WindowId) -> bool {
        self.equal_tiles.iter().any(|t| t.id == id)
    }

    pub(super) fn monocle_active(&self) -> Option<WindowId> {
        if let Some(fw) = self.focused_window
            && self.tiling_contains(fw)
        {
            return Some(fw);
        }
        self.recent_focus
            .iter()
            .copied()
            .find(|&id| self.tiling_contains(id))
            .or_else(|| self.equal_tiles.first().map(|t| t.id))
    }

    /// Effective number of master slots (`1..=8`, clamped to at least 1).
    pub(super) fn master_count(&self) -> usize {
        usize::from(self.nmaster.clamp(1, 8))
    }

    /// Active card in the secondary pane of a `Deck` / `VerticalDeck` layout (indices `nmaster..`).
    pub(super) fn deck_active(&self) -> Option<WindowId> {
        let m = self.master_count();
        let deck = self.equal_tiles.get(m..)?;
        if deck.is_empty() {
            return None;
        }
        let in_deck = |id: WindowId| deck.iter().any(|t| t.id == id);
        if let Some(fw) = self.focused_window
            && in_deck(fw)
        {
            return Some(fw);
        }
        self.recent_focus
            .iter()
            .copied()
            .find(|&id| in_deck(id))
            .or_else(|| deck.first().map(|t| t.id))
    }

    /// Deck stack members ordered with the active card first (for tab bars), when 2+ cards exist.
    pub(super) fn deck_members(&self) -> Option<Vec<WindowId>> {
        let m = self.master_count();
        if !self.mode.is_deck() || self.equal_tiles.len() < m + 2 {
            return None;
        }
        let active = self.deck_active()?;
        let mut out = Vec::with_capacity(self.equal_tiles.len() - m);
        out.push(active);
        for tile in &self.equal_tiles[m..] {
            if tile.id != active {
                out.push(tile.id);
            }
        }
        Some(out)
    }

    fn insert_tiled_with_width(
        &mut self,
        id: WindowId,
        usable: Rect,
        inner_gap: i32,
        width: ColumnWidth,
    ) -> Result<(), ModelError> {
        self.insert_tiled_with_options(id, usable, inner_gap, width, false)
    }

    fn insert_tiled_with_master(
        &mut self,
        id: WindowId,
        usable: Rect,
        inner_gap: i32,
        at_master: bool,
    ) -> Result<(), ModelError> {
        self.insert_tiled_with_options(id, usable, inner_gap, ColumnWidth::default(), at_master)
    }

    fn insert_tiled_with_options(
        &mut self,
        id: WindowId,
        usable: Rect,
        inner_gap: i32,
        width: ColumnWidth,
        at_master: bool,
    ) -> Result<(), ModelError> {
        if self.tiling_contains(id) || self.stacks.iter().any(|s| s.contains(&id)) {
            return Err(ModelError::Layout(LayoutError::DuplicateWindow(id)));
        }
        let insert_idx = if at_master && !self.scrolls() {
            0
        } else if self.scrolls() {
            self.slot_for_new()
        } else {
            self.focused_window
                .and_then(|fw| self.index_of(fw))
                .map_or(self.equal_tiles.len(), |i| i + 1)
        };
        // Between two tiles of a column, it belongs to that.
        let next = self.equal_tiles.get(insert_idx);
        let tile = EqualTile {
            below: next.is_some_and(|t| t.below),
            width,
            ..EqualTile::new(id)
        };
        self.equal_tiles.insert(insert_idx, tile);
        if let Some(focused) = self.focused_window {
            let _ = self.dwindle.set_focus(focused);
        }
        let direction = if self.equal_tiles.len() > 1 {
            self.preselect.take()
        } else {
            None
        };
        let _ = self.dwindle.open_directed(id, usable, inner_gap, direction);
        if self.scrolls() || at_master {
            self.dwindle.reorder(self.equal_tiles.iter().map(|t| t.id));
        }
        self.set_focus(Some(id));
        Ok(())
    }

    fn remove_tiled(&mut self, id: WindowId) -> bool {
        if self.detach_member(id) {
            return true;
        }
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        let column = self.column_of(idx);
        self.take_tile(idx);
        let _ = self.dwindle.close(id);
        if self.focused_window == Some(id) {
            self.focused_window = if self.equal_tiles.is_empty() {
                self.floating.last().copied()
            } else if self.scrolls() {
                self.heir_in(column)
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
            self.remember_focus(fw);
            return;
        }
        let last_used = || self.last_used_tile().filter(|_| self.scrolls());
        let focus = self
            .fullscreen
            .or_else(|| {
                if self.mode == LayoutMode::Monocle {
                    self.monocle_active()
                } else {
                    self.equal_tiles.get(last_used().unwrap_or(0)).map(|t| t.id)
                }
            })
            .or_else(|| self.floating.last().copied());
        self.set_focus(focus);
    }
}

#[derive(Clone, Debug)]
struct AuthoritativeMonitor {
    options: MonitorOptions,
    spec: MonitorSpec,
    os_work_rect: Rect,
    /// Dynamic physical-pixel edge insets `(left, top, right, bottom)` detected from connected non-AppBar bars.
    bar_insets_px: (i32, i32, i32, i32),
    usable_rect: Rect,
    inner_gap_px: i32,
    default_workspaces: usize,
    max_workspaces: usize,
    default_mode: LayoutMode,
    workspace_modes: Vec<LayoutMode>,
    recent: Option<u8>,
    active_workspace: usize,
    workspaces: Vec<AuthoritativeWorkspace>,
    tag_state: Option<tags::TagMonitorState>,
}

impl AuthoritativeMonitor {
    fn default_mode_for(&self, ws_idx: usize) -> LayoutMode {
        self.options
            .mode_override(ws_idx)
            .or_else(|| self.workspace_modes.get(ws_idx).copied())
            .unwrap_or(self.default_mode)
    }

    fn new_workspace(&self, ws_idx: usize) -> AuthoritativeWorkspace {
        AuthoritativeWorkspace::with_defaults(
            self.default_mode_for(ws_idx),
            self.options.default_nmaster_for(ws_idx),
            self.options.default_mfact_bps_for(ws_idx),
        )
    }

    fn ensure_workspace(&mut self, workspace: u8) -> Result<usize, LayoutError> {
        if workspace == 0 || usize::from(workspace) > self.max_workspaces {
            return Err(LayoutError::InvalidWorkspace(workspace));
        }
        let idx = usize::from(workspace - 1);
        while self.workspaces.len() <= idx {
            let ws_idx = self.workspaces.len();
            self.workspaces.push(self.new_workspace(ws_idx));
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
    pub strips_before: Strips,
    pub strips_after: Strips,
    pub visibility_changes: Vec<VisibilityChange>,
    pub reflow_suppressed_by_drag: bool,
}

pub const DEFAULT_FLOATING_MOVE_STEP_PERCENT: i32 = 5;

/// The workspace model. It owns monitors, persistent local workspaces,
/// window modes, handle fingerprints, focus history, drag state, and layout modes.
#[derive(Clone, Debug)]
pub struct WorkspaceModel {
    auto_layouts: Vec<AutoLayout>,
    monitors: Vec<AuthoritativeMonitor>,
    windows: Windows,
    focused_monitor: usize,
    paused: bool,
    /// Strips stay where they are, see [`Self::hold_views`].
    holds_views: bool,
    dragging_window: Option<WindowId>,
    size_config: SizeConfig,
    scratchpad_config: crate::config::ScratchpadSection,
    scratchpad_rules: Vec<crate::config::ScratchpadRule>,
    scratchpad: scratchpad::ScratchpadState,
    /// Windows that were automatically floated by `toggle_pin()` from tiling so unpinning
    /// returns them cleanly back into the tiled layout on the current workspace.
    pinned_from_tiling: Vec<WindowId>,
    /// Windows in borderless-in-tile fake fullscreen (keep tile/float rect, hide caption/chrome).
    fake_fullscreen: HashSet<WindowId>,
    /// Terminal swallowing map: `child_window -> swallowed_terminal_window`.
    swallowed: HashMap<WindowId, WindowId>,
    /// Global most-recently-used focus order across all managed windows (index 0 = most recent).
    focus_mru: Vec<WindowId>,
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
            let os_work_rect = spec.work_rect;
            let usable_rect = spec.usable_rect();
            let inner_gap_px = spec.inner_gap_px();
            let active_workspace = (spec.initial_workspace - 1) as usize;
            let ws_count = LOCAL_WORKSPACES.max(spec.initial_workspace as usize);
            monitors.push(AuthoritativeMonitor {
                options: MonitorOptions::default(),
                spec,
                os_work_rect,
                bar_insets_px: (0, 0, 0, 0),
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
                tag_state: None,
            });
        }

        let mut model = Self {
            auto_layouts: Vec::new(),
            monitors,
            windows: HashMap::new(),
            focused_monitor: initial_focused_monitor,
            paused: false,
            holds_views: false,
            dragging_window: None,
            size_config: SizeConfig::default(),
            scratchpad_config: crate::config::ScratchpadSection::default(),
            scratchpad_rules: Vec::new(),
            scratchpad: scratchpad::ScratchpadState::default(),
            pinned_from_tiling: Vec::new(),
            fake_fullscreen: HashSet::new(),
            swallowed: HashMap::new(),
            focus_mru: Vec::new(),
            generation: 0,
        };
        model.settle_strips();
        Ok(model)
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

    pub fn set_floating_move_step_percent(&mut self, percent: i32) {
        self.size_config.floating_move_step =
            SizeAmount::Percent((percent.clamp(1, 100) as u16) * 100);
    }

    pub fn floating_move_step_percent(&self) -> i32 {
        match self.size_config.floating_move_step {
            SizeAmount::Percent(bps) => (i32::from(bps) + 50) / 100,
            SizeAmount::Pixels(_) => DEFAULT_FLOATING_MOVE_STEP_PERCENT,
        }
    }

    pub fn set_size_config(&mut self, size_config: SizeConfig) {
        self.size_config = size_config;
    }

    pub fn size_config(&self) -> &SizeConfig {
        &self.size_config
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
        let needs_tabs = |mon: &AuthoritativeMonitor, ws: &AuthoritativeWorkspace| {
            ws.stacks.iter().any(|group| group.len() >= 2)
                || (mon.options.deck_tabs()
                    && ws.mode.is_deck()
                    && ws.equal_tiles.len() >= ws.master_count() + 2)
        };
        let special_needs = self
            .scratchpad
            .special
            .open_on
            .and_then(|idx| self.monitors.get(idx))
            .is_some_and(|mon| needs_tabs(mon, &self.scratchpad.special.workspace));
        special_needs
            || self
                .monitors
                .iter()
                .any(|m| m.workspaces.iter().any(|ws| needs_tabs(m, ws)))
    }

    pub fn stacked_windows(&self) -> HashSet<WindowId> {
        let mut out = HashSet::new();
        for m in &self.monitors {
            for ws in &m.workspaces {
                for group in &ws.stacks {
                    if group.len() >= 2 {
                        out.extend(group.iter().copied());
                    }
                }
            }
        }
        out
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
        if self.is_special_focused() {
            return self.scratchpad.special.workspace.focused_window;
        }
        let mon = self.monitors.get(self.focused_monitor)?;
        mon.workspaces[mon.active_workspace].focused_window
    }

    pub fn window(&self, id: WindowId) -> Option<&ManagedWindow> {
        self.windows.get(&id)
    }

    fn saved_tiled_width(&self, id: WindowId) -> ColumnWidth {
        self.windows
            .get(&id)
            .map_or(ColumnWidth::default(), |w| w.tiled_width)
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
                let _ = mon.ensure_workspace((mon.workspaces.len() + 1) as u8);
            }
            self.collapse_trailing_empty(m_idx);
        }
    }

    /// Removes empty workspaces at the end, except for those that always stay. In the style of
    /// Niri, that is exactly one.
    fn collapse_trailing_empty(&mut self, monitor: usize) {
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        if mon.is_tag_mode() {
            let count = mon.max_workspaces.max(1);
            let mon = &mut self.monitors[monitor];
            if mon.workspaces.len() < count {
                let _ = mon.ensure_workspace(count as u8);
            } else if mon.workspaces.len() > count {
                mon.workspaces.truncate(count);
            }
            return;
        }
        let used = (0..mon.workspaces.len())
            .rfind(|&i| self.is_used(monitor, i))
            .map_or(0, |i| i + 1);
        let has_pinned = self
            .windows
            .values()
            .any(|w| w.monitor == monitor && self.is_pinned(w.id));
        let least = if mon.options.is_niri() {
            let niri_min = if used == 0 && has_pinned { 2 } else { used + 1 };
            niri_min
                .min(mon.max_workspaces)
                .max(mon.options.fixed_workspaces)
                .max(used)
        } else {
            used.max(mon.default_workspaces)
        };
        let count = least.max(mon.active_workspace + 1);
        let mon = &mut self.monitors[monitor];
        mon.workspaces.truncate(count);
        let _ = mon.ensure_workspace(count as u8);
    }

    /// Whether a workspace has windows, also minimized ones, or a saved layout.
    /// Actively carried floating pins, stashed scratchpads, and special-workspace windows
    /// do not occupy a normal workspace, whereas saved-pinned minimized/fullscreen windows
    /// retain their workspace so restoration stays valid.
    fn is_used(&self, monitor: usize, i: usize) -> bool {
        let holds = |w: &ManagedWindow| {
            w.monitor == monitor
                && usize::from(w.workspace) == i + 1
                && !self.is_pinned(w.id)
                && !self.is_scratchpad_hidden(w.id)
                && !self.is_in_special_workspace(w.id)
        };
        self.monitors[monitor].workspaces[i].preset.is_some() || self.windows.values().any(holds)
    }

    /// Switches `monitor` to `ws_idx`, carrying pinned floating windows along seamlessly.
    pub(super) fn activate_workspace(&mut self, monitor: usize, ws_idx: usize) {
        let old_ws = self.monitors[monitor].active_workspace;
        if old_ws == ws_idx {
            return;
        }
        self.monitors[monitor].activate(ws_idx);
        self.sync_special_workspace_number(monitor);
        let pinned: Vec<WindowId> = self.monitors[monitor].workspaces[old_ws]
            .floating
            .iter()
            .copied()
            .filter(|&id| self.is_pinned(id))
            .collect();
        if pinned.is_empty() {
            return;
        }
        let old = &mut self.monitors[monitor].workspaces[old_ws];
        let focused_pinned = old.focused_window.filter(|id| pinned.contains(id));
        for &id in &pinned {
            old.floating.retain(|&w| w != id);
            old.above_fullscreen.retain(|&w| w != id);
            old.recent_focus.retain(|&w| w != id);
            if old.focused_window == Some(id) {
                old.focused_window = None;
            }
        }
        old.ensure_focus();

        let new_num = (ws_idx + 1) as u8;
        let dest = &mut self.monitors[monitor].workspaces[ws_idx];
        for &id in &pinned {
            dest.floating.retain(|&w| w != id);
            dest.push_float(id, true);
            if let Some(win) = self.windows.get_mut(&id) {
                win.workspace = new_num;
            }
        }
        if let Some(id) = focused_pinned {
            dest.set_focus(Some(id));
        } else if dest.focused_window.is_none() {
            dest.ensure_focus();
        }
    }

    pub fn workspace_layout_mode(&self, monitor: usize, workspace: u8) -> Option<LayoutMode> {
        let ws_idx = ws_index(workspace).ok()?;
        self.monitors
            .get(monitor)
            .and_then(|m| m.canonical_workspace(ws_idx))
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
        if let Some(ref mut ts) = mon.tag_state
            && let Some((saved_idx, ref mut saved_ws)) = ts.saved_primary
            && saved_idx == ws_idx
        {
            saved_ws.set_manual(mode);
        }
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
            if self.is_tag_mode(target_mon)
                && let Some(target_tag) = workspace
                && let Some(target_mask) = TagMask::single(target_tag)
                && self.tag_view_mask(target_mon) != Some(target_mask)
            {
                self.apply_tag_view(target_mon, target_mask, target_tag, true)?;
            } else {
                self.activate_workspace(target_mon, ws_idx);
            }
            if floating.is_none() {
                self.leave_fullscreen(target_mon, ws_idx)?;
            }
        }
        let mon = &mut self.monitors[target_mon];

        let mode = match floating {
            Some(rect) => {
                let ws = &mut mon.workspaces[ws_idx];
                ws.push_float(window, follow);
                if follow || ws.focused_window.is_none() {
                    ws.set_focus(Some(window));
                }
                WindowMode::Floating {
                    rect,
                    centered: true,
                    topmost: true,
                    pinned: false,
                }
            }
            None => {
                let at_master = mon.options.new_is_master_for(ws_idx);
                let prev_focus = mon.workspaces[ws_idx].focused_window;
                mon.workspaces[ws_idx].insert_tiled_with_master(window, usable, gap, at_master)?;
                if !follow && prev_focus.is_some() {
                    mon.workspaces[ws_idx].focused_window = prev_focus;
                }
                WindowMode::Tiling
            }
        };

        if follow {
            self.scratchpad.special.focused = false;
            self.focused_monitor = target_mon;
        } else if let Some(full) = mon.workspaces[ws_idx].fullscreen {
            mon.workspaces[ws_idx].set_focus(Some(full));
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
                tiled_width: ColumnWidth::default(),
            },
        );
        if self.is_tag_mode(target_mon) {
            let tag_num = (ws_idx + 1) as u8;
            if let Some(mask) = TagMask::single(tag_num)
                && let Some(ts) = self.monitors[target_mon].tag_state.as_mut()
            {
                ts.window_tags.entry(window).or_insert(mask);
            }
            let view_info = self.monitors[target_mon]
                .tag_state
                .as_ref()
                .map(|ts| (ts.view_mask, ts.primary_tag, ts.saved_primary.is_some()));
            if let Some((view_mask, primary_tag, is_multi)) = view_info {
                if is_multi {
                    self.reconcile_canonical_tag(target_mon, tag_num, false);
                    if view_mask.contains(tag_num)
                        && ws_idx != self.monitors[target_mon].active_workspace
                    {
                        let _ = self.apply_tag_view(target_mon, view_mask, primary_tag, false);
                        if follow {
                            let active_ws = self.monitors[target_mon].active_workspace;
                            let ws = &mut self.monitors[target_mon].workspaces[active_ws];
                            ws.select_member(window);
                            ws.set_focus(Some(window));
                            if ws.mode == LayoutMode::Dwindle {
                                let _ = ws.dwindle.set_focus(window);
                            }
                        }
                    }
                }
                self.sync_managed_workspaces(target_mon);
            }
        }
        self.collapse_trailing_empty(target_mon);
        self.sync_focus_mru();
        Ok(())
    }

    pub fn close_window(&mut self, window: Option<WindowId>) -> Result<WindowId, ModelError> {
        let id = match window {
            Some(w) => w,
            None => self.focused_window().ok_or(LayoutError::NoFocusedWindow)?,
        };
        // If this closing window swallowed a parent terminal, restore that terminal into its slot.
        let _ = self.unswallow_for_child(id);
        // If a swallowed terminal itself exits while hidden, drop any mapping referencing it.
        self.swallowed.retain(|_, &mut term| term != id);
        self.fake_fullscreen.remove(&id);
        let managed = self
            .windows
            .remove(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if self.dragging_window == Some(id) {
            self.dragging_window = None;
        }
        self.pinned_from_tiling.retain(|&w| w != id);
        self.focus_mru.retain(|&w| w != id);
        let was_in_special = self.scratchpad.is_in_special(id);
        self.scratchpad.forget(id);
        if !was_in_special {
            if self.is_tag_mode(managed.monitor) {
                self.remove_window_from_all_tags(managed.monitor, id);
            } else {
                let ws_idx = (managed.workspace - 1) as usize;
                if let Some(mon) = self.monitors.get_mut(managed.monitor)
                    && let Some(ws) = mon.workspaces.get_mut(ws_idx)
                {
                    ws.remove_tiled(id);
                    ws.floating.retain(|&w| w != id);
                    ws.forget_fullscreen(id);
                    ws.recent_focus.retain(|&w| w != id);
                    ws.ensure_focus();
                }
            }
        }
        self.collapse_trailing_empty(managed.monitor);
        self.sync_focus_mru();
        Ok(id)
    }

    pub fn is_fake_fullscreen(&self, id: WindowId) -> bool {
        self.fake_fullscreen.contains(&id)
    }

    pub fn set_fake_fullscreen(&mut self, id: WindowId, active: bool) -> Result<(), ModelError> {
        if !self.windows.contains_key(&id) {
            return Err(LayoutError::WindowNotFound(id).into());
        }
        if active {
            self.fake_fullscreen.insert(id);
        } else {
            self.fake_fullscreen.remove(&id);
        }
        Ok(())
    }

    pub fn toggle_fake_fullscreen(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let active = !self.fake_fullscreen.contains(&id);
        self.set_fake_fullscreen(id, active)
    }

    pub fn master_count(&self, monitor: usize) -> u8 {
        self.monitors
            .get(monitor)
            .and_then(|m| m.workspaces.get(m.active_workspace))
            .map_or(crate::config::DEFAULT_NMASTER, |ws| ws.nmaster.clamp(1, 8))
    }

    pub fn adjust_master_count(&mut self, delta: i8) -> Result<(), ModelError> {
        let ws = if self.is_special_focused() {
            &mut self.scratchpad.special.workspace
        } else {
            let mon = &mut self.monitors[self.focused_monitor];
            &mut mon.workspaces[mon.active_workspace]
        };
        let next = (i16::from(ws.nmaster.clamp(1, 8)) + i16::from(delta)).clamp(1, 8) as u8;
        ws.nmaster = next;
        Ok(())
    }

    pub fn set_master_count(&mut self, count: u8) -> Result<(), ModelError> {
        let ws = if self.is_special_focused() {
            &mut self.scratchpad.special.workspace
        } else {
            let mon = &mut self.monitors[self.focused_monitor];
            &mut mon.workspaces[mon.active_workspace]
        };
        ws.nmaster = count.clamp(1, 8);
        Ok(())
    }

    /// Applies an initial scrolling column width share (e.g. from a rule's `scroller_proportion`).
    pub fn set_initial_column_share(&mut self, id: WindowId, share: u16) {
        let Some(managed) = self.windows.get(&id).copied() else {
            return;
        };
        if managed.mode != WindowMode::Tiling {
            return;
        }
        let Some(mon) = self.monitors.get_mut(managed.monitor) else {
            return;
        };
        let ws_idx = usize::from(managed.workspace.saturating_sub(1));
        let Some(ws) = mon.workspaces.get_mut(ws_idx) else {
            return;
        };
        ws.set_tile_column_share(&mut self.windows, id, share);
    }

    /// True if `id` is currently hidden because a child GUI window swallowed it.
    pub fn is_swallowed(&self, id: WindowId) -> bool {
        self.swallowed.values().any(|&term| term == id)
    }

    /// Returns the swallowed terminal window owned by `child`, if any.
    pub fn swallow_parent_of(&self, child: WindowId) -> Option<WindowId> {
        self.swallowed.get(&child).copied()
    }

    fn replace_terminal_with_child(
        &mut self,
        terminal: WindowId,
        child: WindowId,
        term_win: ManagedWindow,
    ) {
        let term_mon = term_win.monitor;
        let term_ws_idx = usize::from(term_win.workspace.saturating_sub(1));
        let Some(ws) = self
            .monitors
            .get_mut(term_mon)
            .and_then(|m| m.workspaces.get_mut(term_ws_idx))
        else {
            return;
        };
        if !ws.tiling_contains(terminal) {
            return;
        }
        ws.record_sole_tile_width(&mut self.windows, terminal);
        ws.replace_slot(terminal, child);
        if let Some(stack) = ws.stacks.iter_mut().find(|s| s.contains(&terminal)) {
            for member in stack.iter_mut() {
                if *member == terminal {
                    *member = child;
                }
            }
        }
        ws.set_focus(Some(child));
        if let Some(entry) = self.windows.get_mut(&child) {
            entry.monitor = term_mon;
            entry.workspace = term_win.workspace;
            entry.mode = WindowMode::Tiling;
        }
        self.swallowed.insert(child, terminal);
        if self.is_tag_mode(term_mon) {
            let term_tags = self.monitors[term_mon]
                .tag_state
                .as_ref()
                .and_then(|ts| ts.window_tags.get(&terminal).copied())
                .or_else(|| TagMask::single(term_win.workspace));
            if let Some(mask) = term_tags
                && let Some(ts) = self.monitors[term_mon].tag_state.as_mut()
            {
                ts.window_tags.insert(child, mask);
            }
            self.sync_window_across_tags(term_mon, terminal);
            self.sync_window_across_tags(term_mon, child);
            self.sync_managed_workspaces(term_mon);
        }
        self.sync_focus_mru();
    }

    /// Opens a brand-new `child` window directly into `terminal`'s exact tile slot in one atomic
    /// model transition (avoiding transient strip scrolling or sibling reflows) and hides
    /// `terminal` until `child` closes or `unswallow_all` runs.
    pub fn open_swallowing(
        &mut self,
        terminal: WindowId,
        child: WindowId,
        handle: Option<HandleFingerprint>,
    ) -> Result<(), ModelError> {
        if terminal == child {
            return Err(LayoutError::WindowNotFound(terminal).into());
        }
        if self.windows.contains_key(&child) {
            return self.swallow_window(terminal, child);
        }
        let term_win = *self
            .windows
            .get(&terminal)
            .ok_or(LayoutError::WindowNotFound(terminal))?;
        let mut target_ws_idx = usize::from(term_win.workspace.saturating_sub(1));
        let mut target_ws_num = term_win.workspace;
        let is_tag_mode = self.is_tag_mode(term_win.monitor);
        if is_tag_mode
            && let Some(mon) = self.monitors.get(term_win.monitor)
            && mon
                .workspaces
                .get(mon.active_workspace)
                .is_some_and(|ws| ws.tiling_contains(terminal))
        {
            target_ws_idx = mon.active_workspace;
            target_ws_num = (mon.active_workspace + 1) as u8;
        }
        let slot_owned = self
            .monitors
            .get(term_win.monitor)
            .and_then(|m| m.workspaces.get(target_ws_idx))
            .is_some_and(|ws| ws.tiling_contains(terminal));
        if term_win.mode != WindowMode::Tiling
            || !slot_owned
            || self.is_swallowed(terminal)
            || self.is_in_special_workspace(terminal)
            || self.is_stashed_scratchpad(terminal)
        {
            return self.open_window(
                child,
                handle,
                Some(term_win.monitor),
                Some(term_win.workspace),
                None,
            );
        }
        if is_tag_mode {
            if self.monitors[term_win.monitor].active_workspace != target_ws_idx
                && let Some(mask) = TagMask::single(target_ws_num)
            {
                self.apply_tag_view(term_win.monitor, mask, target_ws_num, true)?;
            }
        } else {
            self.activate_workspace(term_win.monitor, target_ws_idx);
        }
        self.leave_fullscreen(term_win.monitor, target_ws_idx)?;
        self.windows.insert(
            child,
            ManagedWindow {
                id: child,
                handle,
                monitor: term_win.monitor,
                workspace: target_ws_num,
                mode: WindowMode::Tiling,
                min_size: None,
                tiled_width: ColumnWidth::default(),
            },
        );
        self.scratchpad.special.focused = false;
        self.focused_monitor = term_win.monitor;
        let effective_term = ManagedWindow {
            workspace: target_ws_num,
            ..term_win
        };
        self.replace_terminal_with_child(terminal, child, effective_term);
        Ok(())
    }

    /// Swallows `terminal` in favor of `child`, placing `child` into `terminal`'s exact tile slot
    /// and hiding `terminal` until `child` closes (or `unswallow_all` runs).
    pub fn swallow_window(
        &mut self,
        terminal: WindowId,
        child: WindowId,
    ) -> Result<(), ModelError> {
        if terminal == child {
            return Ok(());
        }
        let term_win = *self
            .windows
            .get(&terminal)
            .ok_or(LayoutError::WindowNotFound(terminal))?;
        let child_win = *self
            .windows
            .get(&child)
            .ok_or(LayoutError::WindowNotFound(child))?;
        if term_win.mode != WindowMode::Tiling
            || child_win.mode != WindowMode::Tiling
            || self.is_swallowed(terminal)
            || self.swallowed.contains_key(&child)
            || self.is_in_special_workspace(terminal)
            || self.is_in_special_workspace(child)
            || self.is_stashed_scratchpad(terminal)
            || self.is_stashed_scratchpad(child)
        {
            return Ok(());
        }
        let term_ws_idx = usize::from(term_win.workspace.saturating_sub(1));
        if !self
            .monitors
            .get(term_win.monitor)
            .and_then(|m| m.workspaces.get(term_ws_idx))
            .is_some_and(|ws| ws.tiling_contains(terminal))
        {
            return Ok(());
        }
        self.leave_fullscreen(term_win.monitor, term_ws_idx)?;
        // Remove child from wherever it was opened first, then put it directly into terminal's slot.
        let child_mon = child_win.monitor;
        let child_ws_idx = usize::from(child_win.workspace.saturating_sub(1));
        if self.is_tag_mode(child_mon) {
            self.remove_window_from_all_tags(child_mon, child);
        } else if let Some(ws) = self
            .monitors
            .get_mut(child_mon)
            .and_then(|m| m.workspaces.get_mut(child_ws_idx))
        {
            ws.record_sole_tile_width(&mut self.windows, child);
            ws.remove_tiled(child);
            ws.floating.retain(|&w| w != child);
            ws.forget_fullscreen(child);
        }

        if self.focused_monitor == term_win.monitor
            && self.monitors[term_win.monitor].active_workspace == term_ws_idx
        {
            self.scratchpad.special.focused = false;
        }
        self.replace_terminal_with_child(terminal, child, term_win);
        Ok(())
    }

    /// Restores the terminal swallowed by `child` back into `child`'s tile slot (if still tiled)
    /// or re-inserts it onto `child`'s monitor/workspace. Returns the restored terminal `WindowId`.
    pub fn unswallow_for_child(&mut self, child: WindowId) -> Option<WindowId> {
        let terminal = self.swallowed.remove(&child)?;
        let term_win = self.windows.get(&terminal).copied()?;
        let old_mon = term_win.monitor;
        let child_win = self.windows.get(&child).copied();
        let in_special = self.scratchpad.is_in_special(child);
        if in_special {
            let child_mon = child_win.map_or(old_mon, |w| w.monitor);
            let child_ws = child_win.map_or(term_win.workspace, |w| w.workspace);
            let target_mon = self
                .scratchpad
                .special
                .open_on
                .unwrap_or(child_mon)
                .min(self.monitors.len().saturating_sub(1));
            let final_ws = if self.scratchpad.special.open_on.is_some() {
                (self.monitors[target_mon].active_workspace + 1) as u8
            } else {
                child_ws
            };
            if self.is_tag_mode(old_mon) {
                self.remove_window_from_all_tags(old_mon, terminal);
            }
            let special_area = self.special_area(target_mon);
            let gap = self.monitors[target_mon].inner_gap_px;
            let ws = &mut self.scratchpad.special.workspace;
            let child_had_focus = ws.focused_window == Some(child);
            let replaced = if ws.tiling_contains(child) {
                // `replace_slot` transfers focus to `terminal` iff `child` held it.
                ws.replace_slot(child, terminal);
                if let Some(stack) = ws.stacks.iter_mut().find(|s| s.contains(&child)) {
                    for member in stack.iter_mut() {
                        if *member == child {
                            *member = terminal;
                        }
                    }
                }
                true
            } else if let Some(stack) = ws.stacks.iter_mut().find(|s| s.contains(&child)) {
                for member in stack.iter_mut() {
                    if *member == child {
                        *member = terminal;
                    }
                }
                true
            } else {
                false
            };
            if !replaced {
                let prev_focus = ws.focused_window;
                let prev_recent = ws.recent_focus.clone();
                let _ =
                    ws.insert_tiled_with_width(terminal, special_area, gap, term_win.tiled_width);
                if !child_had_focus && prev_focus.is_some() {
                    ws.focused_window = prev_focus;
                    ws.recent_focus = prev_recent;
                }
            }
            if let Some(entry) = self.windows.get_mut(&terminal) {
                entry.monitor = target_mon;
                entry.workspace = final_ws;
                entry.mode = WindowMode::Tiling;
            }
            self.sync_focus_mru();
            return Some(terminal);
        }
        let (target_mon, target_ws) = child_win
            .map(|w| (w.monitor, w.workspace))
            .unwrap_or((term_win.monitor, term_win.workspace));
        let target_mon = target_mon.min(self.monitors.len().saturating_sub(1));
        let ws_idx = usize::from(target_ws.saturating_sub(1))
            .min(self.monitors[target_mon].workspaces.len().saturating_sub(1));
        let final_ws = (ws_idx + 1) as u8;
        let child_tag_mask = if self.is_tag_mode(target_mon) {
            child_win
                .filter(|w| w.monitor == target_mon)
                .and_then(|_| self.window_tags(child))
                .or_else(|| TagMask::single(final_ws))
        } else {
            None
        };
        if old_mon != target_mon && self.is_tag_mode(old_mon) {
            self.remove_window_from_all_tags(old_mon, terminal);
        }
        let usable = self.monitors[target_mon].usable_rect;
        let gap = self.monitors[target_mon].inner_gap_px;

        let child_had_focus = self.monitors[target_mon]
            .workspaces
            .get(ws_idx)
            .is_some_and(|ws| ws.focused_window == Some(child));
        let replaced = if let Some(ws) = self.monitors[target_mon].workspaces.get_mut(ws_idx) {
            if ws.tiling_contains(child) {
                // `replace_slot` transfers focus to `terminal` iff `child` held it, preserving
                // active focus and Deck/Monocle selection on background closes.
                ws.replace_slot(child, terminal);
                if let Some(stack) = ws.stacks.iter_mut().find(|s| s.contains(&child)) {
                    for member in stack.iter_mut() {
                        if *member == child {
                            *member = terminal;
                        }
                    }
                }
                true
            } else if let Some(stack) = ws.stacks.iter_mut().find(|s| s.contains(&child)) {
                for member in stack.iter_mut() {
                    if *member == child {
                        *member = terminal;
                    }
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if !replaced && let Some(ws) = self.monitors[target_mon].workspaces.get_mut(ws_idx) {
            let prev_focus = ws.focused_window;
            let prev_recent = ws.recent_focus.clone();
            let _ = ws.insert_tiled_with_width(terminal, usable, gap, term_win.tiled_width);
            if !child_had_focus && prev_focus.is_some() {
                ws.focused_window = prev_focus;
                ws.recent_focus = prev_recent;
            }
        }
        if let Some(entry) = self.windows.get_mut(&terminal) {
            entry.monitor = target_mon;
            entry.workspace = final_ws;
            entry.mode = WindowMode::Tiling;
        }
        if self.is_tag_mode(target_mon) {
            if let Some(mask) = child_tag_mask
                && let Some(ts) = self.monitors[target_mon].tag_state.as_mut()
            {
                ts.window_tags.insert(terminal, mask);
            }
            self.sync_window_across_tags(target_mon, terminal);
            self.sync_managed_workspaces(target_mon);
        }
        self.sync_focus_mru();
        Some(terminal)
    }

    /// Releases every swallowed terminal back into its workspace alongside its child window,
    /// unwinding each chain from its final visible child first so moved chains land together.
    pub fn unswallow_all(&mut self) -> Vec<WindowId> {
        let mut remaining: Vec<(WindowId, WindowId)> = self.swallowed.drain().collect();
        remaining.sort_by_key(|&(child, term)| (child.0, term.0));
        let mut pairs = Vec::with_capacity(remaining.len());
        while !remaining.is_empty() {
            let still_swallowed: HashSet<WindowId> =
                remaining.iter().map(|&(_, term)| term).collect();
            let before = remaining.len();
            let mut deferred = Vec::new();
            for pair in remaining {
                if !still_swallowed.contains(&pair.0) {
                    pairs.push(pair);
                } else {
                    deferred.push(pair);
                }
            }
            if deferred.len() == before {
                pairs.extend(deferred);
                break;
            }
            remaining = deferred;
        }
        let mut restored = Vec::new();
        for (child, terminal) in pairs {
            let Some(term_win) = self.windows.get(&terminal).copied() else {
                continue;
            };
            let old_mon = term_win.monitor;
            let child_win = self.windows.get(&child).copied();
            if self.scratchpad.is_in_special(child) {
                let child_mon = child_win.map_or(old_mon, |w| w.monitor);
                let child_ws = child_win.map_or(term_win.workspace, |w| w.workspace);
                let target_mon = self
                    .scratchpad
                    .special
                    .open_on
                    .unwrap_or(child_mon)
                    .min(self.monitors.len().saturating_sub(1));
                let final_ws = if self.scratchpad.special.open_on.is_some() {
                    (self.monitors[target_mon].active_workspace + 1) as u8
                } else {
                    child_ws
                };
                if self.is_tag_mode(old_mon) {
                    self.remove_window_from_all_tags(old_mon, terminal);
                }
                let special_area = self.special_area(target_mon);
                let gap = self.monitors[target_mon].inner_gap_px;
                let ws = &mut self.scratchpad.special.workspace;
                if !ws.owns_slot(terminal) {
                    let _ = ws.insert_tiled_with_width(
                        terminal,
                        special_area,
                        gap,
                        term_win.tiled_width,
                    );
                }
                if let Some(entry) = self.windows.get_mut(&terminal) {
                    entry.monitor = target_mon;
                    entry.workspace = final_ws;
                    entry.mode = WindowMode::Tiling;
                }
                restored.push(terminal);
                continue;
            }
            let (target_mon, target_ws) = child_win
                .map(|w| (w.monitor, w.workspace))
                .unwrap_or((term_win.monitor, term_win.workspace));
            let target_mon = target_mon.min(self.monitors.len().saturating_sub(1));
            let ws_idx = usize::from(target_ws.saturating_sub(1))
                .min(self.monitors[target_mon].workspaces.len().saturating_sub(1));
            let final_ws = (ws_idx + 1) as u8;
            let child_tag_mask = if self.is_tag_mode(target_mon) {
                child_win
                    .filter(|w| w.monitor == target_mon)
                    .and_then(|_| self.window_tags(child))
                    .or_else(|| TagMask::single(final_ws))
            } else {
                None
            };
            if old_mon != target_mon && self.is_tag_mode(old_mon) {
                self.remove_window_from_all_tags(old_mon, terminal);
            }
            let usable = self.monitors[target_mon].usable_rect;
            let gap = self.monitors[target_mon].inner_gap_px;
            if let Some(ws) = self.monitors[target_mon].workspaces.get_mut(ws_idx)
                && !ws.owns_slot(terminal)
            {
                let _ = ws.insert_tiled_with_width(terminal, usable, gap, term_win.tiled_width);
            }
            if let Some(entry) = self.windows.get_mut(&terminal) {
                entry.monitor = target_mon;
                entry.workspace = final_ws;
                entry.mode = WindowMode::Tiling;
            }
            if self.is_tag_mode(target_mon) {
                if let Some(mask) = child_tag_mask
                    && let Some(ts) = self.monitors[target_mon].tag_state.as_mut()
                {
                    ts.window_tags.insert(terminal, mask);
                }
                self.sync_window_across_tags(target_mon, terminal);
                self.sync_managed_workspaces(target_mon);
            }
            restored.push(terminal);
        }
        self.sync_focus_mru();
        restored
    }

    pub fn focus_mru(&self) -> &[WindowId] {
        &self.focus_mru
    }

    pub fn record_focus_mru(&mut self, id: WindowId) {
        if !self.windows.contains_key(&id) {
            return;
        }
        if self.focus_mru.first() == Some(&id) {
            return;
        }
        self.focus_mru.retain(|&w| w != id);
        self.focus_mru.insert(0, id);
    }

    pub(crate) fn sync_focus_mru(&mut self) {
        self.focus_mru.retain(|w| self.windows.contains_key(w));
        if let Some(focused) = self.focused_window() {
            self.record_focus_mru(focused);
        }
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

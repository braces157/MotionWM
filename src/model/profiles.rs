use super::*;
use crate::config::{MotionConfig, WorkspaceProfile};
use crate::layout::scale_logical_px;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct LayoutPreset {
    mode: LayoutMode,
    main_ratio_bps: u16,
    tiles: Vec<EqualTile>,
    tree: DwindleTree,
}

pub(super) const fn two() -> usize {
    2
}

#[derive(Clone, Debug, Default)]
pub(super) struct MonitorOptions {
    profiles: Vec<WorkspaceProfile>,
    columns: Option<usize>,
    smart_gaps: bool,
    tabs: bool,
}

impl MonitorOptions {
    pub(super) fn profile(&self, i: usize) -> Option<&WorkspaceProfile> {
        self.profiles
            .iter()
            .filter(|p| usize::from(p.workspace) == i + 1)
            .max_by_key(|p| p.monitor.is_some())
    }
    pub(super) fn columns(&self, i: usize) -> usize {
        self.profile(i)
            .and_then(|p| p.scrolling_columns)
            .or(self.columns)
            .unwrap_or(2)
    }
}

impl AuthoritativeWorkspace {
    // Move the viewport only when focus crosses its edge. No offscreen HWND
    // is placed on a neighboring display.
    pub(super) fn viewport(&self) -> std::ops::Range<usize> {
        let len = self.equal_tiles.len();
        if self.mode != LayoutMode::Scrolling {
            return 0..len;
        }
        let count = self.scrolling_columns.clamp(1, 8).min(len);
        let mut start = self.scroll_start.min(len - count);
        if let Some(index) = self
            .equal_tiles
            .iter()
            .position(|t| Some(t.id) == self.focused_window)
        {
            start = start.clamp((index + 1).saturating_sub(count), index);
        }
        start..start + count
    }
}

impl AuthoritativeMonitor {
    fn tab_height(&self, ws: &AuthoritativeWorkspace, id: WindowId) -> i32 {
        if self.options.tabs && ws.stacks.iter().any(|s| s[0] == id) {
            scale_logical_px(26, self.spec.dpi)
        } else {
            0
        }
    }
    pub(super) fn emit(&self, index: usize, i: usize, out: &mut Vec<TilePlacement>) {
        let start = out.len();
        self.emit_slots(index, i, out);
        let ws = &self.workspaces[i];
        if self.options.tabs && !ws.stacks.is_empty() {
            for tile in &mut out[start..] {
                let h = self.reserved_tab_height(ws, tile);
                tile.rect.y += h;
                tile.rect.height -= h;
            }
        }
    }
    fn reserved_tab_height(&self, ws: &AuthoritativeWorkspace, tile: &TilePlacement) -> i32 {
        let h = self.tab_height(ws, tile.window);
        if tile.rect.height > 2 * h { h } else { 0 }
    }
    fn emit_slots(&self, index: usize, i: usize, out: &mut Vec<TilePlacement>) {
        let ws = &self.workspaces[i];
        let profile = self.options.profile(i);
        let scale = |n| scale_logical_px(n, self.spec.dpi);
        let smart = profile
            .and_then(|p| p.smart_gaps)
            .unwrap_or(self.options.smart_gaps);
        let area = if smart && ws.viewport().len() == 1 {
            self.spec.work_rect
        } else if let Some(n) = profile.and_then(|p| p.outer_logical_px) {
            self.spec.work_rect.inset(scale(n))
        } else {
            self.usable_rect
        };
        let gap = profile
            .and_then(|p| p.inner_logical_px)
            .map_or(self.inner_gap_px, scale);
        ws.emit_tiles(index, (i + 1) as u8, area, gap, out);
    }
}

impl WorkspaceModel {
    pub fn configure_profiles(&mut self, cfg: &MotionConfig, tabs: bool) {
        for (index, mon) in self.monitors.iter_mut().enumerate() {
            let old_options = std::mem::take(&mut mon.options);
            mon.options = MonitorOptions {
                profiles: cfg
                    .workspaces
                    .iter()
                    .filter(|p| p.monitor.is_none_or(|m| m == index))
                    .cloned()
                    .collect(),
                columns: Some(cfg.layout.scrolling_columns),
                smart_gaps: cfg.layout.smart_gaps,
                tabs,
            };
            mon.spec.inner_gap_logical_px = cfg.gaps.inner_logical_px;
            mon.spec.outer_gap_logical_px = cfg.gaps.outer_logical_px;
            mon.usable_rect = mon.spec.usable_rect();
            mon.inner_gap_px = mon.spec.inner_gap_px();
            for i in 0..mon.workspaces.len() {
                let mode = mon.default_mode_for(i);
                let ws = &mut mon.workspaces[i];
                ws.scrolling_columns = mon.options.columns(i);
                if !ws.manual_layout
                    && (mon.options.profile(i).and_then(|p| p.mode).is_some()
                        || old_options.profile(i).and_then(|p| p.mode).is_some())
                {
                    ws.mode = mode;
                }
            }
        }
        self.configure_auto_layouts(&cfg.auto_layouts);
    }

    pub fn workspace_name(&self, monitor: usize, workspace: u8) -> Option<&str> {
        Some(
            self.monitors
                .get(monitor)?
                .options
                .profile(usize::from(workspace.checked_sub(1)?))?
                .name
                .as_str(),
        )
    }

    pub fn stack_bar_height(&self, id: WindowId) -> i32 {
        let Some(w) = self.window(id) else { return 0 };
        let mon = &self.monitors[w.monitor];
        if w.mode != WindowMode::Tiling {
            return 0;
        }
        let i = usize::from(w.workspace - 1);
        let h = mon.tab_height(&mon.workspaces[i], id);
        if h == 0 {
            return 0;
        }
        let mut tiles = Vec::new();
        mon.emit_slots(w.monitor, i, &mut tiles);
        tiles
            .iter()
            .find(|t| t.window == id)
            .map_or(0, |tile| mon.reserved_tab_height(&mon.workspaces[i], tile))
    }

    pub(crate) fn scroll_step(&self, direction: Direction) -> Option<(usize, i32)> {
        let (i, j, _) = self.scroll_neighbor(direction)?;
        let m = &self.monitors[self.focused_monitor];
        let ws = &m.workspaces[m.active_workspace];
        if ws.viewport().contains(&j) || !ws.floating.is_empty() {
            return None;
        }
        Some((self.focused_monitor, if i < j { 1 } else { -1 }))
    }

    pub(super) fn scroll_neighbor(&self, dir: Direction) -> Option<(usize, usize, WindowId)> {
        let m = &self.monitors[self.focused_monitor];
        let w = &m.workspaces[m.active_workspace];
        if w.mode != LayoutMode::Scrolling || w.fullscreen.is_some() {
            return None;
        }
        let id = w.focused_window?;
        let i = w.equal_tiles.iter().position(|t| t.id == id)?;
        let j = match dir {
            Direction::Left => i.checked_sub(1)?,
            Direction::Right => i + 1,
            _ => return None,
        };
        Some((i, j, w.equal_tiles.get(j)?.id))
    }

    pub fn save_layout(&mut self) {
        let m = &mut self.monitors[self.focused_monitor];
        let ws = &mut m.workspaces[m.active_workspace];
        ws.preset = Some(LayoutPreset {
            mode: ws.mode,
            main_ratio_bps: ws.main_ratio_bps,
            tiles: ws.equal_tiles.clone(),
            tree: ws.dwindle.clone(),
        });
    }

    pub fn load_layout(&mut self) {
        let m = &mut self.monitors[self.focused_monitor];
        let ws = &mut m.workspaces[m.active_workspace];
        let Some(p) = &ws.preset else { return };
        let mut tree = p.tree.clone();
        if p.tiles.len() == ws.equal_tiles.len() {
            let ids = p
                .tiles
                .iter()
                .zip(&ws.equal_tiles)
                .map(|(old, new)| (old.id, new.id))
                .collect();
            tree.remap(&ids);
            if tree.len() == ws.equal_tiles.len()
                && ws.equal_tiles.iter().all(|t| tree.contains(t.id))
            {
                ws.dwindle = tree;
                for (new, old) in ws.equal_tiles.iter_mut().zip(&p.tiles) {
                    new.weight = old.weight.max(MIN_TILE_WEIGHT);
                }
            }
        }
        ws.main_ratio_bps = p
            .main_ratio_bps
            .clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS);
        ws.set_manual(p.mode);
    }

    // Exchange active workspace contents in a single generation. No unrelated
    // workspace is activated or displaced, even on fully occupied displays.
    pub fn move_workspace(&mut self, dest: usize) -> Result<(), ModelError> {
        let src = self.focused_monitor;
        if src == dest || self.dragging_window.is_some() {
            return Ok(());
        }
        if dest >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(dest).into());
        }
        let a = self.monitors[src].active_workspace;
        let b = self.monitors[dest].active_workspace;
        let moving = |w: &ManagedWindow| {
            (w.monitor == src && usize::from(w.workspace) == a + 1)
                || (w.monitor == dest && usize::from(w.workspace) == b + 1)
        };
        if self
            .windows
            .values()
            .any(|w| moving(w) && matches!(w.mode, WindowMode::NativeFullscreen { .. }))
        {
            return Ok(());
        }
        for w in self.windows.values_mut().filter(|w| moving(w)) {
            let (target, ws) = if w.monitor == src {
                (dest, b)
            } else {
                (src, a)
            };
            w.mode.relocate_float(
                self.monitors[w.monitor].usable_rect,
                self.monitors[target].usable_rect,
            );
            w.monitor = target;
            w.workspace = (ws + 1) as u8;
        }
        let [left, right] = self.monitors.get_disjoint_mut([src, dest]).unwrap();
        std::mem::swap(&mut left.workspaces[a], &mut right.workspaces[b]);
        for (monitor, slot) in [(left, a), (right, b)] {
            let mode = monitor.default_mode_for(slot);
            let ws = &mut monitor.workspaces[slot];
            ws.scrolling_columns = monitor.options.columns(slot);
            if !ws.manual_layout {
                ws.mode = mode;
            }
        }
        self.focused_monitor = dest;
        Ok(())
    }
}

impl WorkspaceModel {
    // Redistribute only the missing pixels. Keep the stored proportions for
    // when a larger display can accommodate them without a constraint.
    pub(super) fn fit_native_minima(&self, tiles: &mut [TilePlacement], mode: LayoutMode) {
        if tiles.len() < 2
            || !matches!(
                mode,
                LayoutMode::EqualColumns | LayoutMode::Scrolling | LayoutMode::Rows
            )
        {
            return;
        }
        let rows = mode == LayoutMode::Rows;
        let length = |t: &TilePlacement| if rows { t.rect.height } else { t.rect.width };
        let min = |t: &TilePlacement| {
            self.windows
                .get(&t.window)
                .and_then(|w| w.min_size)
                .map_or(1, |(w, h)| if rows { h } else { w })
                .max(1)
        };
        let mut missing = 0i64;
        let mut spare = 0i64;
        for tile in tiles.iter() {
            let delta = i64::from(length(tile)) - i64::from(min(tile));
            spare += delta.max(0);
            missing += (-delta).max(0);
        }
        if missing == 0 || missing > spare {
            return;
        }
        let mut shift = 0;
        for tile in tiles {
            let delta = length(tile) - min(tile);
            let change = if delta <= 0 {
                -delta
            } else {
                let take = if spare == 0 {
                    0
                } else {
                    missing * i64::from(delta) / spare
                };
                spare -= i64::from(delta);
                missing -= take;
                -(take as i32)
            };
            if rows {
                tile.rect.y += shift;
                tile.rect.height += change;
            } else {
                tile.rect.x += shift;
                tile.rect.width += change;
            }
            shift += change;
        }
    }

    pub(crate) fn float_refusing_window(&mut self, id: WindowId, actual: Rect) -> bool {
        let Some(w) = self.windows.get_mut(&id) else {
            return false;
        };
        if w.mode != WindowMode::Tiling || actual.is_empty() {
            return false;
        }
        let m = &mut self.monitors[w.monitor];
        let ws = &mut m.workspaces[usize::from(w.workspace - 1)];
        if !ws.tiling_contains(id) {
            return false;
        }
        let focused = ws.focused_window;
        ws.remove_tiled(id);
        ws.floating.push(id);
        ws.focused_window = focused;
        w.mode = WindowMode::Floating {
            rect: actual,
            centered: false,
            topmost: false,
        };
        self.refresh_layouts();
        true
    }
}

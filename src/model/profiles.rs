use super::*;
use crate::config::{LayoutSection, LayoutStyle, MotionConfig, TagRule, WorkspaceProfile};
use crate::layout::scale_logical_px;

const fn default_preset_nmaster() -> u8 {
    crate::config::DEFAULT_NMASTER
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct LayoutPreset {
    mode: LayoutMode,
    main_ratio_bps: u16,
    #[serde(default = "default_preset_nmaster")]
    nmaster: u8,
    tiles: Vec<EqualTile>,
    tree: DwindleTree,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MonitorOptions {
    profiles: Vec<WorkspaceProfile>,
    tag_rules: Vec<TagRule>,
    layout: LayoutSection,
    tabs: bool,
    stack_bar_height: u8,
    /// So many workspaces stay, also while they are empty: something refers to their numbers.
    pub(super) fixed_workspaces: usize,
}

impl MonitorOptions {
    pub(super) fn profile(&self, i: usize) -> Option<&WorkspaceProfile> {
        self.profiles
            .iter()
            .filter(|p| usize::from(p.workspace) == i + 1)
            .max_by_key(|p| p.monitor.is_some())
    }

    pub(super) fn tag_rule(&self, i: usize) -> Option<&TagRule> {
        self.tag_rules
            .iter()
            .filter(|t| usize::from(t.tag) == i + 1)
            .max_by_key(|t| t.monitor.is_some())
    }

    pub(super) fn mode_override(&self, i: usize) -> Option<LayoutMode> {
        if self.is_tags() {
            self.tag_rule(i)
                .and_then(|t| t.mode)
                .or_else(|| self.profile(i).and_then(|p| p.mode))
        } else {
            self.profile(i).and_then(|p| p.mode)
        }
    }

    pub(super) fn is_niri(&self) -> bool {
        self.layout.style == LayoutStyle::Niri
    }

    pub(super) fn is_tags(&self) -> bool {
        self.layout.style == LayoutStyle::Tags
    }

    pub(super) fn deck_tabs(&self) -> bool {
        self.layout.deck_tabs
    }

    pub(super) fn default_nmaster_for(&self, i: usize) -> u8 {
        let tag_rule = self.is_tags().then(|| self.tag_rule(i)).flatten();
        let profile = self.profile(i);
        tag_rule
            .and_then(|t| t.nmaster)
            .or_else(|| profile.and_then(|p| p.nmaster))
            .unwrap_or(self.layout.default_nmaster)
            .clamp(1, 8)
    }

    pub(super) fn default_mfact_bps_for(&self, i: usize) -> u16 {
        let tag_rule = self.is_tags().then(|| self.tag_rule(i)).flatten();
        let profile = self.profile(i);
        let pct = tag_rule
            .and_then(|t| t.mfact)
            .or_else(|| profile.and_then(|p| p.mfact))
            .unwrap_or(self.layout.default_mfact)
            .clamp(10, 90);
        u16::from(pct) * 100
    }

    pub(super) fn new_is_master_for(&self, i: usize) -> bool {
        let tag_rule = self.is_tags().then(|| self.tag_rule(i)).flatten();
        let profile = self.profile(i);
        tag_rule
            .and_then(|t| t.new_is_master)
            .or_else(|| profile.and_then(|p| p.new_is_master))
            .unwrap_or(self.layout.new_is_master)
    }

    /// The axis of the strips on a display, unless a workspace has another one.
    pub(super) fn axis(&self, spec: &MonitorSpec) -> SplitAxis {
        self.layout.scrolling_direction.axis(spec.monitor_rect)
    }

    /// How the strip of a workspace behaves on a display like this.
    pub(super) fn strip(&self, i: usize, spec: &MonitorSpec) -> StripOptions {
        let tag_rule = self.is_tags().then(|| self.tag_rule(i)).flatten();
        let profile = self.profile(i);
        let columns = tag_rule
            .and_then(|t| t.scrolling_columns)
            .or_else(|| profile.and_then(|p| p.scrolling_columns));
        let columns = columns.unwrap_or(self.layout.scrolling_columns).clamp(1, 8);
        let direction = tag_rule
            .and_then(|t| t.scrolling_direction)
            .or_else(|| profile.and_then(|p| p.scrolling_direction));
        StripOptions {
            axis: direction.map_or_else(|| self.axis(spec), |d| d.axis(spec.monitor_rect)),
            share: strip::WHOLE / columns as u16,
            fills_alone: !self.is_niri(),
            centers: self.layout.center_focused_column,
            holds: false,
        }
    }

    /// The widths that a column can take one after the other.
    pub(super) fn widths(&self) -> Vec<u16> {
        self.layout
            .column_widths
            .iter()
            .map(|w| w.share())
            .collect()
    }
}

impl AuthoritativeMonitor {
    pub(super) fn has_tab_bars(&self, ws: &AuthoritativeWorkspace) -> bool {
        let m = ws.master_count();
        self.options.tabs
            && (!ws.stacks.is_empty()
                || (self.options.layout.deck_tabs
                    && ws.mode.is_deck()
                    && ws.equal_tiles.len() >= m + 2))
    }

    pub(super) fn tab_height(&self, ws: &AuthoritativeWorkspace, id: WindowId) -> i32 {
        let m = ws.master_count();
        let is_deck_card = self.options.layout.deck_tabs
            && ws.mode.is_deck()
            && ws.equal_tiles.len() >= m + 2
            && ws.equal_tiles[m..].iter().any(|t| t.id == id);
        if self.options.tabs && (ws.stacks.iter().any(|s| s[0] == id) || is_deck_card) {
            let logical = match self.options.stack_bar_height {
                0 => 26,
                h => u32::from(h.clamp(18, 48)),
            };
            scale_logical_px(logical, self.spec.dpi)
        } else {
            0
        }
    }
    /// The places of all tiles on a workspace. On a strip, some lie outside of the display.
    pub(super) fn emit(
        &self,
        windows: &Windows,
        index: usize,
        i: usize,
        out: &mut Vec<TilePlacement>,
    ) {
        let start = out.len();
        self.emit_slots(windows, index, i, out);
        let ws = &self.workspaces[i];
        if self.has_tab_bars(ws) {
            for tile in &mut out[start..] {
                let h = self.reserved_tab_height(ws, tile);
                tile.rect.y += h;
                tile.rect.height -= h;
            }
        }
    }
    /// The places of all tiles on a workspace, returning each tile's reserved tab height so
    /// callers can recover exact pre-reservation slots without guessing from rendered heights.
    pub(super) fn emit_with_reserved(
        &self,
        windows: &Windows,
        index: usize,
        i: usize,
        out: &mut Vec<TilePlacement>,
    ) -> Vec<i32> {
        let start = out.len();
        self.emit_slots(windows, index, i, out);
        let ws = &self.workspaces[i];
        let mut reserved = Vec::with_capacity(out.len() - start);
        if self.has_tab_bars(ws) {
            for tile in &mut out[start..] {
                let h = self.reserved_tab_height(ws, tile);
                reserved.push(h);
                tile.rect.y += h;
                tile.rect.height -= h;
            }
        } else {
            reserved.resize(out.len() - start, 0);
        }
        reserved
    }
    pub(super) fn reserved_tab_height(
        &self,
        ws: &AuthoritativeWorkspace,
        tile: &TilePlacement,
    ) -> i32 {
        let h = self.tab_height(ws, tile.window);
        if tile.rect.height > 2 * h { h } else { 0 }
    }
    fn emit_slots(&self, windows: &Windows, index: usize, i: usize, out: &mut Vec<TilePlacement>) {
        let (area, gap) = self.slot_area(i);
        self.workspaces[i].emit_tiles(windows, (index, i), area, gap, out);
    }
    /// The area of all tiles on a workspace, and the gap between them.
    pub(super) fn slot_area(&self, i: usize) -> (Rect, i32) {
        self.slot_area_for(i, &self.workspaces[i])
    }

    /// Computes tile area and gap for `ws` using slot `i`'s tag/workspace profile settings.
    pub(super) fn slot_area_for(&self, i: usize, ws: &AuthoritativeWorkspace) -> (Rect, i32) {
        let tag_rule = self
            .options
            .is_tags()
            .then(|| self.options.tag_rule(i))
            .flatten();
        let profile = self.options.profile(i);
        let scale = |n| scale_logical_px(n, self.spec.dpi);
        let smart = tag_rule
            .and_then(|t| t.smart_gaps)
            .or_else(|| profile.and_then(|p| p.smart_gaps))
            .unwrap_or(self.options.layout.smart_gaps);
        let outer_override = tag_rule
            .and_then(|t| t.outer_logical_px)
            .or_else(|| profile.and_then(|p| p.outer_logical_px));
        let inner_override = tag_rule
            .and_then(|t| t.inner_logical_px)
            .or_else(|| profile.and_then(|p| p.inner_logical_px));
        let area = if smart && ws.fills_display() {
            self.spec.work_rect
        } else if let Some(n) = outer_override {
            self.spec.work_rect.inset(scale(n))
        } else {
            self.usable_rect
        };
        let gap = inner_override.map_or(self.inner_gap_px, scale);
        (area, gap)
    }
}

impl WorkspaceModel {
    /// Sets per-monitor dynamic bar edge insets `(left, top, right, bottom)` in physical pixels.
    pub fn set_bar_insets(&mut self, insets: &[(i32, i32, i32, i32)]) {
        for (i, mon) in self.monitors.iter_mut().enumerate() {
            mon.bar_insets_px = insets.get(i).copied().unwrap_or((0, 0, 0, 0));
        }
    }

    /// Keeps raw OS work rectangles and detected bar insets current on every monitor even
    /// when effective display geometry did not change (e.g. a 40px bar replacing a 40px manual margin).
    pub fn sync_work_area_inputs(
        &mut self,
        os_work_rects: &[Rect],
        bar_insets: &[(i32, i32, i32, i32)],
    ) {
        for (i, mon) in self.monitors.iter_mut().enumerate() {
            if let Some(&raw) = os_work_rects.get(i) {
                mon.os_work_rect = raw;
            }
            mon.bar_insets_px = bar_insets.get(i).copied().unwrap_or((0, 0, 0, 0));
        }
    }

    /// Takes a new configuration. Workspaces that it gives another layout than the `previous`
    /// one get that, also if the user has chosen one for them meanwhile.
    pub fn follow_config(
        &mut self,
        previous: Option<&LayoutSection>,
        config: &MotionConfig,
        tabs: bool,
    ) {
        if config.layout.style != LayoutStyle::Tags {
            for index in 0..self.monitor_count() {
                self.leave_tag_mode(index);
            }
        }
        let layout = &config.layout;
        let stay = if layout.persistent_empty_workspaces {
            layout.local_workspaces_per_monitor
        } else {
            1
        };
        let most = layout.max_workspaces_per_monitor;
        let prev_ws_lens: Vec<usize> = self.monitors.iter().map(|m| m.workspaces.len()).collect();
        self.configure_workspaces(stay, most, layout.common_mode(), &layout.modes());
        for monitor in 0..self.monitor_count() {
            let prev_len = prev_ws_lens.get(monitor).copied().unwrap_or(0);
            for number in 1..=self.open_workspace_count(monitor) as u8 {
                let mode = layout.mode_for_workspace(number);
                let is_new = usize::from(number - 1) >= prev_len;
                if is_new || previous.is_none_or(|old| old.mode_for_workspace(number) != mode) {
                    self.reset_layout(monitor, number);
                }
            }
        }
        self.configure_profiles(config, tabs);
    }

    pub fn configure_profiles(&mut self, cfg: &MotionConfig, tabs: bool) {
        self.size_config = cfg.input.size_config();
        for (index, mon) in self.monitors.iter_mut().enumerate() {
            let old_options = std::mem::take(&mut mon.options);
            mon.options = MonitorOptions {
                profiles: cfg
                    .workspaces
                    .iter()
                    .filter(|p| p.monitor.is_none_or(|m| m == index))
                    .cloned()
                    .collect(),
                tag_rules: cfg
                    .tag_rules
                    .iter()
                    .filter(|t| t.monitor.is_none_or(|m| m == index))
                    .cloned()
                    .collect(),
                layout: cfg.layout.clone(),
                tabs,
                stack_bar_height: cfg.appearance.stack_bar_height,
                fixed_workspaces: cfg.fixed_workspaces(index),
            };
            let (ml, mt, mr, mb) = cfg.gaps.reserved_px(mon.spec.dpi);
            let (bl, bt, br, bb) = mon.bar_insets_px;
            mon.spec.inner_gap_logical_px = cfg.gaps.inner_logical_px;
            mon.spec.outer_gap_logical_px = cfg.gaps.outer_logical_px;
            let outer_gap_px = mon.spec.outer_gap_px();
            mon.spec.work_rect = mon.os_work_rect.reserve_edges_for_gap(
                ml.max(bl),
                mt.max(bt),
                mr.max(br),
                mb.max(bb),
                outer_gap_px,
            );
            mon.usable_rect = mon.spec.usable_rect();
            mon.inner_gap_px = mon.spec.inner_gap_px();
            let both_tags = mon.options.is_tags() && old_options.is_tags();
            for i in 0..mon.workspaces.len() {
                let mode = mon.default_mode_for(i);
                let tag_mode_changed = both_tags
                    && mon.options.tag_rule(i).and_then(|t| t.mode)
                        != old_options.tag_rule(i).and_then(|t| t.mode);
                let new_nmaster = mon.options.default_nmaster_for(i);
                let nmaster_changed = new_nmaster != old_options.default_nmaster_for(i);
                let new_mfact = mon.options.default_mfact_bps_for(i);
                let mfact_changed = new_mfact != old_options.default_mfact_bps_for(i);
                let ws = &mut mon.workspaces[i];
                if tag_mode_changed {
                    ws.layout_source = LayoutSource::Default;
                    ws.preselect = None;
                    ws.pre_monocle = None;
                    ws.mode = mode;
                } else if mon.options.mode_override(i).is_some()
                    || old_options.mode_override(i).is_some()
                {
                    ws.apply_default(mode);
                }
                if nmaster_changed {
                    ws.nmaster = new_nmaster;
                }
                if mfact_changed {
                    ws.main_ratio_bps = new_mfact;
                }
            }
            if let Some((saved_idx, mode)) = mon
                .tag_state
                .as_ref()
                .and_then(|ts| ts.saved_primary.as_ref())
                .map(|(saved_idx, _)| (*saved_idx, mon.default_mode_for(*saved_idx)))
            {
                let tag_mode_changed = both_tags
                    && mon.options.tag_rule(saved_idx).and_then(|t| t.mode)
                        != old_options.tag_rule(saved_idx).and_then(|t| t.mode);
                let has_override = mon.options.mode_override(saved_idx).is_some()
                    || old_options.mode_override(saved_idx).is_some();
                let new_nmaster = mon.options.default_nmaster_for(saved_idx);
                let nmaster_changed = new_nmaster != old_options.default_nmaster_for(saved_idx);
                let new_mfact = mon.options.default_mfact_bps_for(saved_idx);
                let mfact_changed = new_mfact != old_options.default_mfact_bps_for(saved_idx);
                if let Some(ref mut ts) = mon.tag_state
                    && let Some((_, ref mut saved_ws)) = ts.saved_primary
                {
                    if tag_mode_changed {
                        saved_ws.layout_source = LayoutSource::Default;
                        saved_ws.preselect = None;
                        saved_ws.pre_monocle = None;
                        saved_ws.mode = mode;
                    } else if has_override {
                        saved_ws.apply_default(mode);
                    }
                    if nmaster_changed {
                        saved_ws.nmaster = new_nmaster;
                    }
                    if mfact_changed {
                        saved_ws.main_ratio_bps = new_mfact;
                    }
                }
            }
        }
        let want_tags = cfg.layout.style == LayoutStyle::Tags;
        for index in 0..self.monitors.len() {
            if want_tags {
                self.enter_tag_mode(index);
            } else {
                self.leave_tag_mode(index);
            }
            self.collapse_trailing_empty(index);
        }
        self.configure_auto_layouts(&cfg.auto_layouts);
        self.configure_scratchpads(&cfg.scratchpad, &cfg.scratchpads);
    }

    pub fn workspace_name(&self, monitor: usize, workspace: u8) -> Option<&str> {
        let idx = usize::from(workspace.checked_sub(1)?);
        let mon = self.monitors.get(monitor)?;
        if mon.options.is_tags()
            && let Some(name) = mon.options.tag_rule(idx).and_then(|t| t.name.as_deref())
        {
            return Some(name);
        }
        Some(mon.options.profile(idx)?.name.as_str())
    }

    pub fn stack_bar_height(&self, id: WindowId) -> i32 {
        if self.is_stashed_scratchpad(id) {
            return 0;
        }
        let Some(w) = self.window(id) else { return 0 };
        let Some(mon) = self.monitors.get(w.monitor) else {
            return 0;
        };
        if w.mode != WindowMode::Tiling {
            return 0;
        }
        if self.is_in_special_workspace(id) {
            if self.scratchpad.special.open_on != Some(w.monitor) {
                return 0;
            }
            let ws = &self.scratchpad.special.workspace;
            if ws.fullscreen.is_some() || mon.tab_height(ws, id) == 0 {
                return 0;
            }
            let area = self.special_area(w.monitor);
            if area.is_empty() {
                return 0;
            }
            let mut tiles = Vec::new();
            ws.emit_tiles(
                &self.windows,
                (w.monitor, mon.active_workspace),
                area,
                mon.inner_gap_px,
                &mut tiles,
            );
            self.fit_native_minima(&mut tiles, ws);
            return tiles
                .iter()
                .find(|t| t.window == id)
                .map_or(0, |tile| mon.reserved_tab_height(ws, tile));
        }
        let i = usize::from(w.workspace - 1);
        let Some(ws) = mon.workspaces.get(i) else {
            return 0;
        };
        let h = mon.tab_height(ws, id);
        if h == 0 {
            return 0;
        }
        let mut tiles = Vec::new();
        mon.emit_slots(&self.windows, w.monitor, i, &mut tiles);
        tiles
            .iter()
            .find(|t| t.window == id)
            .map_or(0, |tile| mon.reserved_tab_height(&mon.workspaces[i], tile))
    }

    pub fn save_layout(&mut self) {
        let m = &mut self.monitors[self.focused_monitor];
        let ws = &mut m.workspaces[m.active_workspace];
        ws.preset = Some(LayoutPreset {
            mode: ws.mode,
            main_ratio_bps: ws.main_ratio_bps,
            nmaster: ws.nmaster.clamp(1, 8),
            tiles: ws.equal_tiles.clone(),
            tree: ws.dwindle.clone(),
        });
    }

    pub fn load_layout(&mut self) {
        let m = &mut self.monitors[self.focused_monitor];
        let ws = &mut m.workspaces[m.active_workspace];
        let Some(p) = &ws.preset else { return };
        let mut tree = p.tree.clone();
        let mut applied_tiles = false;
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
                    *new = EqualTile {
                        id: new.id,
                        weight: old.weight.max(MIN_TILE_WEIGHT),
                        ..*old
                    };
                }
                applied_tiles = true;
            }
        }
        ws.main_ratio_bps = p
            .main_ratio_bps
            .clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS);
        ws.nmaster = p.nmaster.clamp(1, 8);
        ws.set_manual(p.mode);
        if applied_tiles {
            if ws.scrolls() {
                ws.sync_all_column_widths(&mut self.windows);
            } else {
                ws.seed_column_widths(&mut self.windows);
            }
        }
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
        let on_swapped_ws = |w: &ManagedWindow| {
            !self.is_in_special_workspace(w.id)
                && !self.is_stashed_scratchpad(w.id)
                && ((w.monitor == src && usize::from(w.workspace) == a + 1)
                    || (w.monitor == dest && usize::from(w.workspace) == b + 1))
        };
        if self
            .windows
            .values()
            .any(|w| on_swapped_ws(w) && matches!(w.mode, WindowMode::NativeFullscreen { .. }))
        {
            return Ok(());
        }
        let pinned_src: Vec<WindowId> = self.monitors[src].workspaces[a]
            .floating
            .iter()
            .copied()
            .filter(|&id| self.is_pinned(id))
            .collect();
        let pinned_dst: Vec<WindowId> = self.monitors[dest].workspaces[b]
            .floating
            .iter()
            .copied()
            .filter(|&id| self.is_pinned(id))
            .collect();
        let moving_ids: Vec<WindowId> = self
            .windows
            .values()
            .filter(|w| {
                on_swapped_ws(w) && !pinned_src.contains(&w.id) && !pinned_dst.contains(&w.id)
            })
            .map(|w| w.id)
            .collect();
        for id in moving_ids {
            if let Some(w) = self.windows.get_mut(&id) {
                let (target, ws) = if w.monitor == src {
                    (dest, b)
                } else {
                    (src, a)
                };
                w.mode.relocate_float(
                    self.monitors[w.monitor].usable_rect,
                    self.monitors[target].usable_rect,
                );
                if w.mode.has_float() {
                    w.min_size = None;
                }
                w.monitor = target;
                w.workspace = (ws + 1) as u8;
            }
        }
        let [left, right] = self.monitors.get_disjoint_mut([src, dest]).unwrap();
        left.workspaces[a]
            .floating
            .retain(|id| !pinned_src.contains(id));
        left.workspaces[a]
            .above_fullscreen
            .retain(|id| !pinned_src.contains(id));
        right.workspaces[b]
            .floating
            .retain(|id| !pinned_dst.contains(id));
        right.workspaces[b]
            .above_fullscreen
            .retain(|id| !pinned_dst.contains(id));
        std::mem::swap(&mut left.workspaces[a], &mut right.workspaces[b]);
        for id in pinned_src {
            left.workspaces[a].push_float(id, true);
        }
        for id in pinned_dst {
            right.workspaces[b].push_float(id, true);
        }
        left.workspaces[a].ensure_focus();
        right.workspaces[b].ensure_focus();
        for (monitor, slot) in [(left, a), (right, b)] {
            let mode = monitor.default_mode_for(slot);
            monitor.workspaces[slot].apply_default(mode);
        }
        self.focused_monitor = dest;
        if self.is_tag_mode(src) || self.is_tag_mode(dest) {
            let src_tag = (a + 1) as u8;
            let dst_tag = (b + 1) as u8;
            for (m_idx, tag_num) in [(src, src_tag), (dest, dst_tag)] {
                if let Some(ts) = self.monitors[m_idx].tag_state.as_mut() {
                    ts.saved_primary = None;
                    ts.view_mask = TagMask::single(tag_num).unwrap();
                    ts.primary_tag = tag_num;
                }
                let ids: Vec<WindowId> = self
                    .windows
                    .values()
                    .filter(|w| {
                        w.monitor == m_idx
                            && w.workspace == tag_num
                            && !self.is_pinned(w.id)
                            && !self.is_in_special_workspace(w.id)
                            && !self.is_stashed_scratchpad(w.id)
                    })
                    .map(|w| w.id)
                    .collect();
                if let Some(ts) = self.monitors[m_idx].tag_state.as_mut() {
                    ts.window_tags
                        .retain(|id, _| self.windows.get(id).is_some_and(|w| w.monitor == m_idx));
                    for id in ids {
                        ts.window_tags.insert(id, TagMask::single(tag_num).unwrap());
                    }
                }
                let ws_count = self.monitors[m_idx].workspaces.len();
                for ws_i in 0..ws_count {
                    let t = (ws_i + 1) as u8;
                    if t != tag_num {
                        self.reconcile_canonical_tag(m_idx, t, false);
                    }
                }
            }
        }
        Ok(())
    }
}

impl WorkspaceModel {
    /// Gives apps the space that they need at least, also within the columns of a strip.
    pub(super) fn fit_native_minima(
        &self,
        tiles: &mut [TilePlacement],
        ws: &AuthoritativeWorkspace,
    ) {
        match ws.mode {
            LayoutMode::EqualColumns => self.fit_row(tiles, false),
            LayoutMode::Rows => self.fit_row(tiles, true),
            LayoutMode::Scrolling if tiles.len() == ws.equal_tiles.len() => {
                for column in ws.columns() {
                    self.fit_row(&mut tiles[column], ws.axis() == SplitAxis::Horizontal);
                }
            }
            _ => {}
        }
    }

    // Redistribute only the missing pixels. Keep the stored proportions for
    // when a larger display can accommodate them without a constraint.
    fn fit_row(&self, tiles: &mut [TilePlacement], rows: bool) {
        if tiles.len() < 2 {
            return;
        }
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
        if self.is_stashed_scratchpad(id) || self.is_in_special_workspace(id) {
            return false;
        }
        let Some(w) = self.windows.get_mut(&id) else {
            return false;
        };
        if w.mode != WindowMode::Tiling || actual.is_empty() {
            return false;
        }
        let Some(m) = self.monitors.get_mut(w.monitor) else {
            return false;
        };
        let Some(ws) = m.workspaces.get_mut(usize::from(w.workspace - 1)) else {
            return false;
        };
        if !ws.tiling_contains(id) {
            return false;
        }
        let focused = ws.focused_window;
        if let Some(width) = ws.sole_tile_width(id) {
            w.tiled_width = width;
        }
        ws.remove_tiled(id);
        ws.floating.push(id);
        ws.set_focus(focused);
        w.mode = WindowMode::Floating {
            rect: actual,
            centered: false,
            topmost: false,
            pinned: false,
        };
        self.refresh_layouts();
        true
    }
}

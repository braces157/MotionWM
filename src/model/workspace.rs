use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "LayoutFlagsV1", into = "LayoutFlagsV1")]
pub(super) enum LayoutSource {
    Default,
    Automatic,
    Manual,
}

// Version 1 stores two independent fields alongside the workspace mode.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct LayoutFlagsV1 {
    manual_layout: bool,
    automatic_layout: bool,
}

impl From<LayoutFlagsV1> for LayoutSource {
    fn from(flags: LayoutFlagsV1) -> Self {
        if flags.manual_layout {
            Self::Manual
        } else if flags.automatic_layout {
            Self::Automatic
        } else {
            Self::Default
        }
    }
}

impl From<LayoutSource> for LayoutFlagsV1 {
    fn from(source: LayoutSource) -> Self {
        Self {
            manual_layout: source == LayoutSource::Manual,
            automatic_layout: source == LayoutSource::Automatic,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoLayout {
    pub workspace: u8,
    #[serde(default)]
    pub monitor: Option<usize>,
    pub min_tiles: usize,
    pub mode: LayoutMode,
}

impl AuthoritativeMonitor {
    pub(super) fn activate(&mut self, index: usize) {
        if index != self.active_workspace {
            self.recent = Some((self.active_workspace + 1) as u8);
            self.active_workspace = index;
        }
    }
}

pub(super) fn replace_dedup(ids: &mut Vec<WindowId>, old: WindowId, new: WindowId) {
    let mut seen = false;
    ids.retain_mut(|id| {
        if *id == old {
            *id = new;
        }
        if *id == new {
            let keep = !seen;
            seen = true;
            keep
        } else {
            true
        }
    });
}

impl AuthoritativeWorkspace {
    pub(super) fn set_manual(&mut self, mode: LayoutMode) {
        if mode == LayoutMode::Monocle {
            if self.mode != LayoutMode::Monocle {
                self.pre_monocle = Some((self.mode, self.layout_source));
            }
        } else {
            self.pre_monocle = None;
        }
        self.mode = mode;
        self.layout_source = LayoutSource::Manual;
        if mode != LayoutMode::Dwindle {
            self.preselect = None;
        }
    }

    // Preserve automatic provenance until refresh_layouts reconciles the rules.
    pub(super) fn apply_default(&mut self, mode: LayoutMode) {
        if self.layout_source != LayoutSource::Manual {
            self.mode = mode;
        }
    }

    // Only the first member owns a slot. Keep both layout representations in sync
    // without rebuilding the split tree or changing the weight of the slot.
    pub(super) fn replace_slot(&mut self, old: WindowId, new: WindowId) {
        let slot = self
            .equal_tiles
            .iter_mut()
            .find(|t| t.id == old)
            .expect("stack has a slot");
        slot.id = new;
        self.dwindle.replace_leaf(old, new);
        self.view.replace(old, new);
        replace_dedup(&mut self.recent_focus, old, new);
        replace_dedup(&mut self.history, old, new);
        if self.focused_window == Some(old) {
            self.set_focus(Some(new));
        }
    }

    pub(super) fn select_member(&mut self, id: WindowId) {
        if let Some(stack) = self.stacks.iter_mut().find(|s| s.contains(&id)) {
            let old = stack[0];
            if old != id {
                let offset = stack.iter().position(|&v| v == id).unwrap();
                stack.rotate_left(offset);
                self.replace_slot(old, id);
            }
        }
    }

    /// Whether a window has a tile, alone or as a member of a stack.
    pub(super) fn owns_slot(&self, id: WindowId) -> bool {
        self.tiling_contains(id) || self.stacks.iter().any(|s| s.contains(&id))
    }

    pub(super) fn detach_member(&mut self, id: WindowId) -> bool {
        let Some(index) = self.stacks.iter().position(|s| s.contains(&id)) else {
            return false;
        };
        let stack = &mut self.stacks[index];
        let active = stack[0] == id;
        stack.retain(|&v| v != id);
        let next = stack[0];
        if stack.len() == 1 {
            self.stacks.swap_remove(index);
        }
        if active {
            self.replace_slot(id, next);
        }
        true
    }
}

impl WorkspaceModel {
    pub fn recent_workspace(&self) -> Option<u8> {
        let m = &self.monitors[self.focused_monitor];
        m.recent.filter(|&n| usize::from(n) <= m.max_workspaces)
    }

    pub fn stack_members(&self, id: WindowId) -> Option<&[WindowId]> {
        if self.is_stashed_scratchpad(id) {
            return None;
        }
        if self.is_in_special_workspace(id) {
            return self
                .scratchpad
                .special
                .workspace
                .stacks
                .iter()
                .find(|s| s.contains(&id))
                .map(Vec::as_slice);
        }
        let w = self.window(id)?;
        self.monitors
            .get(w.monitor)?
            .workspaces
            .get(usize::from(w.workspace - 1))?
            .stacks
            .iter()
            .find(|s| s.contains(&id))
            .map(Vec::as_slice)
    }

    /// Members shown in a clickable tab bar: explicit stacks first, then Deck secondary cards.
    pub fn tab_members(&self, id: WindowId) -> Vec<WindowId> {
        if self.is_stashed_scratchpad(id) {
            return Vec::new();
        }
        if let Some(stack) = self.stack_members(id) {
            return stack.to_vec();
        }
        let Some(w) = self.window(id) else {
            return Vec::new();
        };
        if w.mode != WindowMode::Tiling {
            return Vec::new();
        }
        let Some(mon) = self.monitors.get(w.monitor) else {
            return Vec::new();
        };
        if !mon.options.deck_tabs() {
            return Vec::new();
        }
        let ws = if self.is_in_special_workspace(id) {
            &self.scratchpad.special.workspace
        } else {
            let Some(ws) = mon.workspaces.get(usize::from(w.workspace - 1)) else {
                return Vec::new();
            };
            ws
        };
        let m = ws.master_count();
        if ws.mode.is_deck()
            && ws.equal_tiles.len() >= m + 2
            && ws.equal_tiles[m..].iter().any(|t| t.id == id)
        {
            return ws.deck_members().unwrap_or_default();
        }
        Vec::new()
    }

    /// Groups the focused tile with its neighbor. Along a strip, it goes into the next column,
    /// or out of its own one.
    pub fn stack(&mut self, direction: Direction) -> Result<(), ModelError> {
        if self.follows_strip(direction) == Some(true) {
            self.join_or_part(direction.along().1);
            return Ok(());
        }
        let index = self.focused_monitor;
        let slots = self.fitted_slots(index);
        let Some(origin) = slots
            .iter()
            .find(|p| Some(p.window) == self.focused_window())
        else {
            return Ok(());
        };
        let Some(target) = neighbor(&slots, index, origin.rect, direction) else {
            return Ok(());
        };
        let id = origin.window;
        if [id, target]
            .iter()
            .any(|w| self.windows[w].mode != WindowMode::Tiling)
        {
            return Ok(());
        }
        let mon = &mut self.monitors[index];
        let ws = &mut mon.workspaces[mon.active_workspace];
        ws.record_sole_tile_width(&mut self.windows, id);
        ws.record_sole_tile_width(&mut self.windows, target);
        ws.remove_tiled(id);
        if let Some(stack) = ws.stacks.iter_mut().find(|s| s[0] == target) {
            stack.insert(0, id);
        } else {
            ws.stacks.push(vec![id, target]);
        }
        ws.replace_slot(target, id);
        ws.set_focus(Some(id));
        let _ = ws.dwindle.set_focus(id);
        Ok(())
    }

    pub fn toggle_monocle(&mut self) {
        let mon = &mut self.monitors[self.focused_monitor];
        let is_niri = mon.options.is_niri();
        let fallback_mode = if is_niri {
            LayoutMode::Scrolling
        } else {
            LayoutMode::EqualColumns
        };
        let ws_idx = mon.active_workspace;
        let default_mode = mon.default_mode_for(ws_idx);
        let ws = &mut mon.workspaces[ws_idx];
        if ws.mode != LayoutMode::Monocle {
            if is_niri {
                return;
            }
            ws.set_manual(LayoutMode::Monocle);
            return;
        }
        if let Some((prev_mode, prev_source)) = ws
            .pre_monocle
            .take()
            .filter(|(m, _)| *m != LayoutMode::Monocle)
        {
            ws.pre_monocle = None;
            let (mode, source) = match prev_source {
                LayoutSource::Default => (default_mode, prev_source),
                _ => (prev_mode, prev_source),
            };
            if mode == LayoutMode::Monocle {
                ws.set_manual(fallback_mode);
                self.settle_strips();
                return;
            }
            ws.mode = mode;
            ws.layout_source = source;
            if mode != LayoutMode::Dwindle {
                ws.preselect = None;
            }
            self.refresh_layouts();
            let ws = &mut self.monitors[self.focused_monitor].workspaces[ws_idx];
            if ws.mode == LayoutMode::Monocle {
                ws.set_manual(fallback_mode);
                self.settle_strips();
            }
        } else {
            let fallback = match default_mode {
                LayoutMode::Monocle => fallback_mode,
                other => other,
            };
            ws.set_manual(fallback);
            self.settle_strips();
        }
    }

    pub fn cycle_workspace_layout(
        &mut self,
        monitor: usize,
        workspace: u8,
        reverse: bool,
    ) -> Result<(), ModelError> {
        let mon = self
            .monitors
            .get_mut(monitor)
            .ok_or(LayoutError::InvalidMonitor(monitor))?;
        let ws_idx = mon.ensure_workspace(workspace)?;
        let current = mon.workspaces[ws_idx].mode;
        let mut next = current.cycle(reverse);
        if mon.options.is_niri() && next == LayoutMode::Monocle {
            next = next.cycle(reverse);
        }
        mon.workspaces[ws_idx].set_manual(next);
        Ok(())
    }

    pub fn cycle_stack(&mut self, reverse: bool) -> Result<(), ModelError> {
        if let Some(stack) = self.focused_window().and_then(|id| self.stack_members(id)) {
            let next = if reverse { stack.len() - 1 } else { 1 };
            self.focus_window(stack[next])?;
            return Ok(());
        }
        let ws = if self.is_special_focused() {
            &self.scratchpad.special.workspace
        } else {
            let mon = &self.monitors[self.focused_monitor];
            &mon.workspaces[mon.active_workspace]
        };
        let m = ws.master_count();
        if ws.mode.is_deck() && ws.fullscreen.is_none() && ws.equal_tiles.len() >= m + 2 {
            let deck = &ws.equal_tiles[m..];
            let cur = ws
                .deck_active()
                .and_then(|active| deck.iter().position(|t| t.id == active))
                .unwrap_or(0);
            let len = deck.len();
            let next = if reverse {
                (cur + len - 1) % len
            } else {
                (cur + 1) % len
            };
            let target = deck[next].id;
            self.focus_window(target)?;
            return Ok(());
        }
        if ws.mode == LayoutMode::Monocle
            && ws.fullscreen.is_none()
            && ws.equal_tiles.len() > 1
            && let Some(idx) = ws.focused_window.and_then(|fw| ws.index_of(fw))
        {
            let len = ws.equal_tiles.len();
            let next = if reverse {
                (idx + len - 1) % len
            } else {
                (idx + 1) % len
            };
            let target = ws.equal_tiles[next].id;
            self.focus_window(target)?;
        }
        Ok(())
    }

    pub fn unstack(&mut self) -> Result<(), ModelError> {
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_none()
            && let Some(id) = ws.focused_window
        {
            let saved_width = self
                .windows
                .get(&id)
                .map_or(ColumnWidth::default(), |w| w.tiled_width);
            if ws.detach_member(id) {
                ws.insert_tiled_with_width(id, mon.usable_rect, mon.inner_gap_px, saved_width)?;
            } else if ws.scrolls() && ws.has_company() {
                ws.join_or_part(true, mon.usable_rect, mon.inner_gap_px, saved_width);
            }
        }
        Ok(())
    }

    pub fn preselect(&mut self, direction: Option<Direction>) {
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if direction.is_some() {
            ws.set_manual(LayoutMode::Dwindle);
        }
        ws.preselect = direction;
    }

    pub fn configure_auto_layouts(&mut self, rules: &[AutoLayout]) {
        self.auto_layouts = rules.to_vec();
        self.refresh_layouts();
    }

    pub(crate) fn reset_layout(&mut self, index: usize, workspace: u8) {
        let m = &mut self.monitors[index];
        let i = usize::from(workspace - 1);
        let mode = m.default_mode_for(i);
        let nmaster = m.options.default_nmaster_for(i);
        let main_ratio_bps = m.options.default_mfact_bps_for(i);
        let ws = &mut m.workspaces[i];
        ws.layout_source = LayoutSource::Default;
        ws.preselect = None;
        ws.pre_monocle = None;
        ws.mode = mode;
        ws.nmaster = nmaster;
        ws.main_ratio_bps = main_ratio_bps;
        if let Some(ref mut ts) = m.tag_state
            && let Some((saved_idx, ref mut saved_ws)) = ts.saved_primary
            && saved_idx == i
        {
            saved_ws.layout_source = LayoutSource::Default;
            saved_ws.preselect = None;
            saved_ws.pre_monocle = None;
            saved_ws.mode = mode;
            saved_ws.nmaster = nmaster;
            saved_ws.main_ratio_bps = main_ratio_bps;
        }
    }

    /// Every workspace gets the layout that the rules want for it, and strips scroll to where
    /// they belong.
    pub(crate) fn refresh_layouts(&mut self) {
        for (index, m) in self.monitors.iter_mut().enumerate() {
            for i in 0..m.workspaces.len() {
                let default = m.default_mode_for(i);
                let ws = &mut m.workspaces[i];
                if ws.layout_source == LayoutSource::Manual {
                    continue;
                }
                let rule = self
                    .auto_layouts
                    .iter()
                    .filter(|r| {
                        usize::from(r.workspace) == i + 1
                            && r.monitor.is_none_or(|n| n == index)
                            && r.min_tiles <= ws.equal_tiles.len()
                    })
                    .max_by_key(|r| (r.min_tiles, r.monitor.is_some()));
                if let Some(r) = rule {
                    ws.mode = r.mode;
                    ws.layout_source = LayoutSource::Automatic;
                } else if ws.layout_source == LayoutSource::Automatic {
                    ws.mode = default;
                    ws.layout_source = LayoutSource::Default;
                }
            }
        }
        self.settle_strips();
    }

    /// In the style of Niri, an empty workspace goes away once the user has left it, and the
    /// ones below it move up. Returns whether that has happened.
    pub fn tidy_workspaces(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.monitors.len() {
            let mon = &self.monitors[index];
            if !mon.options.is_niri() {
                continue;
            }
            // The last one is there for the next app.
            let rest = mon.options.fixed_workspaces..mon.workspaces.len() - 1;
            let gone = |&i: &usize| i != self.monitors[index].active_workspace;
            let empty: Vec<_> = rest
                .filter(gone)
                .filter(|&i| !self.is_used(index, i))
                .collect();
            for &i in empty.iter().rev() {
                self.remove_workspace(index, i);
            }
            changed |= !empty.is_empty();
            self.collapse_trailing_empty(index);
        }
        changed
    }

    fn remove_workspace(&mut self, index: usize, i: usize) {
        let mon = &mut self.monitors[index];
        mon.workspaces.remove(i);
        mon.active_workspace -= usize::from(mon.active_workspace > i);
        let number = (i + 1) as u8;
        mon.recent = mon.recent.filter(|&n| n != number);
        let recent = mon.recent.as_mut();
        let windows = self.windows.values_mut().filter(|w| w.monitor == index);
        for n in windows.map(|w| &mut w.workspace).chain(recent) {
            *n -= u8::from(*n > number);
        }
    }

    /// In the style of Niri, the workspace that a number means here. Behind the last one is
    /// nothing.
    pub(crate) fn nearest_workspace(&self, monitor: usize, workspace: u8) -> u8 {
        match self.monitors.get(monitor) {
            Some(mon) if mon.options.is_niri() => workspace.min(mon.workspaces.len() as u8),
            _ => workspace,
        }
    }

    /// The axis along which the workspaces of a display lie next to each other. In the style
    /// of Niri, that is across its strips.
    pub(crate) fn workspace_axis(&self, monitor: usize) -> SplitAxis {
        match self.monitors.get(monitor) {
            Some(mon) if mon.options.is_niri() => mon.options.axis(&mon.spec).toggled(),
            _ => SplitAxis::Horizontal,
        }
    }

    /// The axis along which the overview shows the workspaces of a display. The strips reach
    /// out of them on both sides, so it is the other one if there are any.
    pub fn overview_axis(&self, monitor: usize) -> SplitAxis {
        let workspaces = self.monitors.get(monitor).map(|mon| &mon.workspaces);
        let strip = workspaces.and_then(|all| all.iter().find(|ws| ws.scrolls()));
        strip.map_or(self.workspace_axis(monitor), |ws| ws.strip.axis.toggled())
    }

    /// The workspace before or behind the one that a display shows. The first one follows the
    /// last, except in the style of Niri.
    pub(crate) fn next_workspace(&self, monitor: usize, forward: bool) -> Option<u8> {
        let mon = self.monitors.get(monitor)?;
        let (now, count) = (mon.active_workspace, mon.workspaces.len());
        let is_last = now == if forward { count - 1 } else { 0 };
        if is_last && mon.options.is_niri() {
            return None;
        }
        let next = if forward { now + 1 } else { now + count - 1 };
        Some((next % count + 1) as u8)
    }

    /// The same in the overview, where one sees that nothing comes after the last one.
    pub fn next_in_overview(&self, monitor: usize, forward: bool) -> Option<u8> {
        let now = self.active_workspace(monitor)?;
        let next = self.next_workspace(monitor, forward)?;
        (next != now && (next > now) == forward).then_some(next)
    }
}

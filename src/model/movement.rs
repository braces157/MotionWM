use super::*;

enum SlotChange {
    Swap(usize),
    Insert(usize),
}

fn is_floating_mode(mode: WindowMode) -> bool {
    matches!(
        mode,
        WindowMode::Floating { .. }
            | WindowMode::NativeFullscreen {
                previous: NativeFullscreenPrevious::Floating { .. }
            }
    )
}

impl AuthoritativeWorkspace {
    /// Whether this window can get the focus: it is on this workspace, not minimized and not
    /// hidden behind a fullscreen app.
    pub(super) fn can_focus(&self, windows: &Windows, id: WindowId) -> bool {
        self.shows(id)
            && windows.get(&id).is_some_and(|w| {
                !matches!(
                    w.mode,
                    WindowMode::Minimized { .. } | WindowMode::Fullscreen { .. }
                )
            })
    }

    /// The tiled window that the user worked in last, or the first one.
    fn recent_tiled(&self, windows: &Windows) -> Option<WindowId> {
        let tiled = |&id: &WindowId| {
            self.equal_tiles.iter().any(|t| t.id == id) && self.can_focus(windows, id)
        };
        self.recent_focus
            .iter()
            .copied()
            .find(tiled)
            .or_else(|| self.equal_tiles.iter().map(|t| t.id).find(tiled))
    }

    /// Whether this window is a focusable floating window on this workspace.
    fn is_focusable_floating(&self, windows: &Windows, id: WindowId) -> bool {
        self.floating.contains(&id)
            && self.can_focus(windows, id)
            && windows.get(&id).is_some_and(|w| is_floating_mode(w.mode))
    }

    /// All focusable floating windows on this workspace in deterministic floating order.
    fn focusable_floats(&self, windows: &Windows) -> Vec<WindowId> {
        self.floating
            .iter()
            .copied()
            .filter(|&id| self.is_focusable_floating(windows, id))
            .collect()
    }

    /// The floating window that the user worked in last, or the one on top.
    fn recent_floating(&self, windows: &Windows) -> Option<WindowId> {
        let floating = |&id: &WindowId| self.is_focusable_floating(windows, id);
        self.recent_focus
            .iter()
            .copied()
            .find(floating)
            .or_else(|| self.floating.iter().rev().copied().find(floating))
    }

    fn rearrange(&mut self, slots: &mut [TilePlacement], from: usize, change: SlotChange) {
        if slots.len() != self.equal_tiles.len() {
            return;
        }
        let focused = slots[from].window;
        match change {
            SlotChange::Swap(to) => slots.swap(from, to),
            SlotChange::Insert(to) if from < to => slots[from..=to].rotate_left(1),
            SlotChange::Insert(to) => slots[to..=from].rotate_right(1),
        }
        // Reassign occupants only. Preserve slot weights and Dwindle's split tree.
        for (tile, slot) in self.equal_tiles.iter_mut().zip(slots.iter()) {
            tile.id = slot.window;
        }
        self.dwindle.reorder(self.equal_tiles.iter().map(|t| t.id));
        self.set_focus(Some(focused));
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
}

impl AuthoritativeMonitor {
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

impl WorkspaceModel {
    pub fn switch_workspace(
        &mut self,
        monitor: Option<usize>,
        workspace: u8,
    ) -> Result<(), ModelError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        if self.is_tag_mode(target_mon) {
            return self.view_tag(Some(target_mon), workspace);
        }
        let ws_idx = self.monitors[target_mon].ensure_workspace(workspace)?;
        self.scratchpad.special.focused = false;
        self.activate_workspace(target_mon, ws_idx);
        self.monitors[target_mon].workspaces[ws_idx].ensure_focus();
        self.collapse_trailing_empty(target_mon);
        self.focused_monitor = target_mon;
        let next_focus = self.focused_window();
        self.auto_hide_scratchpads_except(next_focus);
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
        if self.is_tag_mode(dst_mon) {
            let mask =
                TagMask::single(workspace).ok_or(LayoutError::InvalidWorkspace(workspace))?;
            return self.set_window_tags(Some(id), Some(dst_mon), mask, follow);
        }
        let was_in_special = self.scratchpad.is_in_special(id);
        let active_pin = !was_in_special && managed.mode.is_active_pin();
        let workspace = if active_pin && !follow {
            (self.monitors[dst_mon].active_workspace + 1) as u8
        } else {
            workspace
        };
        let dst_ws_idx = self.monitors[dst_mon].ensure_workspace(workspace)?;
        let src_ws_idx = (managed.workspace - 1) as usize;

        if !was_in_special && managed.monitor == dst_mon && src_ws_idx == dst_ws_idx {
            if follow {
                self.focus_window(id)?;
            }
            return Ok(());
        }

        // Remove from the owning container (special overlay or normal source workspace).
        if was_in_special {
            let ws = &mut self.scratchpad.special.workspace;
            ws.record_sole_tile_width(&mut self.windows, id);
            ws.remove_tiled(id);
            ws.floating.retain(|&w| w != id);
            ws.forget_fullscreen(id);
            ws.recent_focus.retain(|&w| w != id);
            ws.ensure_focus();
            self.scratchpad.special.minimized.retain(|&w| w != id);
            if self.scratchpad.is_special_empty() {
                self.scratchpad.special.open_on = None;
                self.scratchpad.special.focused = false;
            } else if follow || !self.scratchpad.has_visible_special() {
                self.scratchpad.special.focused = false;
            }
        } else if self.is_tag_mode(managed.monitor) {
            self.remove_window_from_all_tags(managed.monitor, id);
        } else {
            let src_ws = &mut self.monitors[managed.monitor].workspaces[src_ws_idx];
            src_ws.record_sole_tile_width(&mut self.windows, id);
            src_ws.remove_tiled(id);
            src_ws.floating.retain(|&w| w != id);
            src_ws.forget_fullscreen(id);
            src_ws.recent_focus.retain(|&w| w != id);
            src_ws.ensure_focus();
        }
        let floats = matches!(
            managed.mode,
            WindowMode::Floating { .. }
                | WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating { .. }
                }
        );
        if follow && !floats {
            self.leave_fullscreen(dst_mon, dst_ws_idx)?;
        }

        // Insert into destination workspace and activate/focus it atomically.
        let src_usable = self.monitors[managed.monitor].usable_rect;
        let dst_usable = self.monitors[dst_mon].usable_rect;
        let dst_gap = self.monitors[dst_mon].inner_gap_px;
        let saved_width = self.saved_tiled_width(id);
        let dst_ws = &mut self.monitors[dst_mon].workspaces[dst_ws_idx];
        let mut demoted = None;
        match managed.mode {
            WindowMode::Tiling => {
                dst_ws.insert_tiled_with_width(id, dst_usable, dst_gap, saved_width)?;
            }
            WindowMode::Floating { pinned, .. } => {
                dst_ws.push_float(id, follow || pinned);
                dst_ws.set_focus(Some(id));
            }
            WindowMode::Fullscreen {
                previous_was_floating,
                floating,
                ..
            } => {
                // Only one app can fill the display. Without the user, the one that is
                // there stays.
                let fills = dst_ws.fullscreen.is_none();
                if fills {
                    dst_ws.fullscreen = Some(id);
                }
                if !previous_was_floating {
                    dst_ws.insert_tiled_with_width(id, dst_usable, dst_gap, saved_width)?;
                    demoted = (!fills).then_some(WindowMode::Tiling);
                } else if !fills {
                    let mut relocated = floating;
                    if managed.monitor != dst_mon
                        && let Some(saved) = &mut relocated
                    {
                        saved.rect =
                            float_destination(src_usable, dst_usable, saved.rect, saved.rect);
                    }
                    dst_ws.floating.push(id);
                    demoted = Some(WindowMode::restore_float(relocated, dst_usable));
                }
                dst_ws.set_focus(Some(id));
            }
            WindowMode::NativeFullscreen { previous } => match previous {
                NativeFullscreenPrevious::Tiling => {
                    dst_ws.insert_tiled_with_width(id, dst_usable, dst_gap, saved_width)?;
                }
                NativeFullscreenPrevious::Floating { .. } => {
                    dst_ws.push_float(id, follow);
                    dst_ws.set_focus(Some(id));
                }
            },
            WindowMode::Minimized { .. } => {
                dst_ws.set_focus(Some(id));
            }
        }
        if follow {
            self.scratchpad.special.focused = false;
            self.activate_workspace(dst_mon, dst_ws_idx);
            // Preserve focus on the moved window even if removing it from the source workspace
            // temporarily left a carried pinned window focused there.
            self.monitors[dst_mon].workspaces[dst_ws_idx].set_focus(Some(id));
            self.focused_monitor = dst_mon;
        } else if let Some(full) = dst_ws.fullscreen {
            dst_ws.set_focus(Some(full));
        }

        if let Some(entry) = self.windows.get_mut(&id) {
            if managed.monitor != dst_mon {
                entry.mode.relocate_float(src_usable, dst_usable);
                if entry.mode.has_float() {
                    entry.min_size = None;
                }
            }
            if let Some(mode) = demoted {
                entry.mode = mode;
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
        if self.is_in_special_workspace(window) {
            self.focused_monitor = managed.monitor;
            if self.scratchpad.special.open_on != Some(managed.monitor) {
                self.toggle_special_workspace()?;
            }
            let returns_floating = matches!(
                managed.mode,
                WindowMode::Minimized {
                    previous_was_floating: true,
                    ..
                }
            );
            if !returns_floating && !self.scratchpad.special.workspace.shows(window) {
                let area = self.special_area(managed.monitor);
                let gap = self.monitors[managed.monitor].inner_gap_px;
                self.leave_special_fullscreen(area, gap)?;
            }
            if matches!(managed.mode, WindowMode::Minimized { .. }) {
                self.toggle_minimized_window(window)?;
            }
            self.scratchpad.special.focused = true;
            self.scratchpad.special.workspace.select_member(window);
            self.scratchpad.special.workspace.set_focus(Some(window));
            if self.scratchpad.special.workspace.mode == LayoutMode::Dwindle {
                let _ = self.scratchpad.special.workspace.dwindle.set_focus(window);
            }
            self.auto_hide_scratchpads_except(Some(window));
            return Ok(());
        }
        if let Some(slot) = self.scratchpad.named_slot_of(window)
            && self.scratchpad.named.get(&slot).is_some_and(|s| s.hidden)
        {
            let _ = self.toggle_scratchpad(Some(slot))?;
            self.auto_hide_scratchpads_except(Some(window));
            return Ok(());
        }
        if self.scratchpad.unnamed_stash.contains(&window) {
            self.scratchpad.unnamed_stash.retain(|&w| w != window);
            self.scratchpad.unnamed_shown.push(window);
            let target_mon = self.focused_monitor;
            let (mut rect, centered, topmost) = match managed.mode {
                WindowMode::Floating {
                    rect,
                    centered,
                    topmost,
                    ..
                } => (rect, centered, topmost),
                _ => match WindowMode::centered_float(self.monitors[target_mon].usable_rect) {
                    WindowMode::Floating {
                        rect,
                        centered,
                        topmost,
                        ..
                    } => (rect, centered, topmost),
                    _ => (self.monitors[target_mon].usable_rect, true, true),
                },
            };
            if managed.monitor != target_mon {
                rect = float_destination(
                    self.monitors[managed.monitor].usable_rect,
                    self.monitors[target_mon].usable_rect,
                    rect,
                    rect,
                );
            }
            self.show_floating_on_active(window, rect, centered, topmost);
            return Ok(());
        }
        self.scratchpad.special.focused = false;
        self.focused_monitor = managed.monitor;
        let ws_idx = if self.is_tag_mode(managed.monitor) {
            let view_mask = self.tag_view_mask(managed.monitor).unwrap();
            let win_tags = self
                .window_tags(window)
                .unwrap_or_else(|| TagMask::single(managed.workspace).unwrap());
            if !self.is_pinned(window) && !win_tags.intersects(view_mask) {
                let target_tag = win_tags.first_tag();
                self.apply_tag_view(
                    managed.monitor,
                    TagMask::single(target_tag).unwrap(),
                    target_tag,
                    true,
                )?;
            }
            self.monitors[managed.monitor].active_workspace
        } else {
            let ws_idx = (managed.workspace - 1) as usize;
            self.activate_workspace(managed.monitor, ws_idx);
            ws_idx
        };
        let returns_floating = matches!(
            managed.mode,
            WindowMode::Minimized {
                previous_was_floating: true,
                ..
            }
        );
        if !returns_floating && !self.monitors[managed.monitor].workspaces[ws_idx].shows(window) {
            self.leave_fullscreen(managed.monitor, ws_idx)?;
        }
        if matches!(managed.mode, WindowMode::Minimized { .. }) {
            self.toggle_minimized_window(window)?;
        }
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];
        ws.select_member(window);
        ws.set_focus(Some(window));
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(window);
        }
        self.collapse_trailing_empty(managed.monitor);
        self.auto_hide_scratchpads_except(Some(window));
        self.record_focus_mru(window);
        Ok(())
    }

    /// Switches the focus between the tiled and the floating layer of the active workspace.
    /// Nothing happens while paused, over a fullscreen app, or when the other layer is empty.
    pub fn toggle_focus_floating(&mut self) -> Result<(), ModelError> {
        if self.paused {
            return Ok(());
        }
        let monitor = self.focused_monitor;
        let ws_idx = self.monitors[monitor].active_workspace;
        let mon = &self.monitors[monitor];
        let ws = &mon.workspaces[ws_idx];
        if ws.fullscreen.is_some() {
            return Ok(());
        }
        let focused_floats = ws
            .focused_window
            .and_then(|id| self.windows.get(&id))
            .is_some_and(|w| is_floating_mode(w.mode));
        let target = if focused_floats {
            ws.recent_tiled(&self.windows)
        } else {
            ws.recent_floating(&self.windows)
        };
        let Some(target) = target else {
            return Ok(());
        };
        let ws = &mut self.monitors[monitor].workspaces[ws_idx];
        ws.select_member(target);
        ws.set_focus(Some(target));
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(target);
        }
        Ok(())
    }

    /// Cycles focus deterministically across all focusable floating windows on the active
    /// workspace. Nothing happens while paused, over a fullscreen app, or when there are no
    /// focusable floating windows.
    pub fn cycle_focus_floating(&mut self, reverse: bool) -> Result<(), ModelError> {
        if self.paused {
            return Ok(());
        }
        let monitor = self.focused_monitor;
        let ws_idx = self.monitors[monitor].active_workspace;
        let ws = &self.monitors[monitor].workspaces[ws_idx];
        if ws.fullscreen.is_some() {
            return Ok(());
        }
        let floats = ws.focusable_floats(&self.windows);
        if floats.is_empty() {
            return Ok(());
        }
        let target = if let Some(idx) = ws
            .focused_window
            .and_then(|id| floats.iter().position(|&w| w == id))
        {
            if floats.len() == 1 {
                return Ok(());
            }
            if reverse {
                floats[(idx + floats.len() - 1) % floats.len()]
            } else {
                floats[(idx + 1) % floats.len()]
            }
        } else {
            let Some(recent) = ws.recent_floating(&self.windows) else {
                return Ok(());
            };
            recent
        };
        let ws = &mut self.monitors[monitor].workspaces[ws_idx];
        ws.select_member(target);
        ws.set_focus(Some(target));
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(target);
        }
        Ok(())
    }

    /// Cycles focus deterministically across all focusable windows (tiled slots followed by
    /// floating windows) on the active workspace (or focused special workspace).
    pub fn cycle_focus_window(&mut self, reverse: bool) -> Result<(), ModelError> {
        if self.paused {
            return Ok(());
        }
        let special = self.is_special_focused();
        let monitor = self.focused_monitor;
        let ws_idx = self.monitors[monitor].active_workspace;
        let ws = if special {
            &self.scratchpad.special.workspace
        } else {
            &self.monitors[monitor].workspaces[ws_idx]
        };
        if ws.fullscreen.is_some() {
            return Ok(());
        }
        let mut order: Vec<WindowId> = ws
            .equal_tiles
            .iter()
            .map(|t| t.id)
            .filter(|&id| ws.can_focus(&self.windows, id))
            .collect();
        order.extend(ws.focusable_floats(&self.windows));
        if order.is_empty() {
            return Ok(());
        }
        let target = if let Some(idx) = ws
            .focused_window
            .and_then(|id| order.iter().position(|&w| w == id))
        {
            if order.len() == 1 {
                return Ok(());
            }
            if reverse {
                order[(idx + order.len() - 1) % order.len()]
            } else {
                order[(idx + 1) % order.len()]
            }
        } else if reverse {
            *order.last().unwrap()
        } else {
            order[0]
        };
        let ws = if special {
            &mut self.scratchpad.special.workspace
        } else {
            &mut self.monitors[monitor].workspaces[ws_idx]
        };
        ws.select_member(target);
        ws.set_focus(Some(target));
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(target);
        }
        self.auto_hide_scratchpads_except(Some(target));
        self.sync_focus_mru();
        Ok(())
    }

    /// Focuses the previously focused focusable window on the active workspace (or focused
    /// special workspace), toggling between the two most recently focused windows (including
    /// inactive members of a tabbed stack).
    pub fn focus_recent_window(&mut self) -> Result<(), ModelError> {
        if self.paused {
            return Ok(());
        }
        let special = self.is_special_focused();
        let monitor = self.focused_monitor;
        let ws_idx = self.monitors[monitor].active_workspace;
        let ws = if special {
            &self.scratchpad.special.workspace
        } else {
            &self.monitors[monitor].workspaces[ws_idx]
        };
        if ws.fullscreen.is_some() {
            return Ok(());
        }
        let current = ws.focused_window;
        let is_candidate = |&id: &WindowId| {
            Some(id) != current
                && (ws.owns_slot(id) || ws.floating.contains(&id))
                && ws.can_focus(&self.windows, id)
        };
        let Some(target) = self
            .focus_mru
            .iter()
            .copied()
            .find(&is_candidate)
            .or_else(|| ws.recent_focus.iter().copied().find(&is_candidate))
        else {
            return Ok(());
        };
        let ws = if special {
            &mut self.scratchpad.special.workspace
        } else {
            &mut self.monitors[monitor].workspaces[ws_idx]
        };
        ws.select_member(target);
        ws.set_focus(Some(target));
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(target);
        }
        self.auto_hide_scratchpads_except(Some(target));
        self.sync_focus_mru();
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
        let mut visible = Vec::new();
        let placements = before.unwrap_or_else(|| {
            self.collect_visible_placements(&mut visible);
            &visible
        });
        if self.is_special_focused() {
            let special_ws = &self.scratchpad.special.workspace;
            if let Some(next) = self.next_in_workspace_stack_layout(special_ws, direction, false) {
                return self.focus_window(next);
            }
            let special_only: Vec<TilePlacement> = placements
                .iter()
                .copied()
                .filter(|p| self.is_in_special_workspace(p.window))
                .collect();
            let origin = self
                .focused_window()
                .and_then(|id| special_only.iter().find(|p| p.window == id))
                .map_or_else(|| self.special_area(monitor), |p| p.rect);
            if let Some(next) = neighbor(&special_only, monitor, origin, direction) {
                return self.focus_window(next);
            }
            return Ok(());
        }
        let (next, origin) = self.next_here(direction, placements);
        if let Some(next) = next {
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

    /// When a floating window is focused and another focusable float exists on the same
    /// workspace, search those floats first using tiered directional matching:
    /// 1. Non-overlapping floats via `directional_score`.
    /// 2. Overlapping floats whose center is strictly further in `direction`.
    /// 3. Co-centered floats in deterministic floating order.
    fn float_neighbor(
        &self,
        direction: Direction,
        placements: &[TilePlacement],
    ) -> Option<WindowId> {
        let monitor = self.focused_monitor;
        let mon = &self.monitors[monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_some() {
            return None;
        }
        let focused = ws.focused_window?;
        if !ws.is_focusable_floating(&self.windows, focused)
            || !self
                .windows
                .get(&focused)
                .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }))
        {
            return None;
        }
        let floats: Vec<WindowId> = ws
            .focusable_floats(&self.windows)
            .into_iter()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }))
            })
            .collect();
        if floats.len() < 2 {
            return None;
        }
        let rect_of = |id: WindowId| {
            placements
                .iter()
                .find(|p| p.monitor == monitor && p.window == id)
                .map(|p| p.rect)
        };
        let cur_rect = rect_of(focused)?;

        // Tier 1: non-overlapping floats in `direction`.
        if let Some((_, id)) = floats
            .iter()
            .copied()
            .filter(|&id| id != focused)
            .filter_map(|id| Some((directional_score(cur_rect, rect_of(id)?, direction)?, id)))
            .min_by_key(|&(score, _)| score)
        {
            return Some(id);
        }

        // Tier 2: overlapping floats whose center is strictly further in `direction`.
        let cur_cx = cur_rect.center_x_2x();
        let cur_cy = cur_rect.center_y_2x();
        if let Some((_, id)) = floats
            .iter()
            .copied()
            .filter(|&id| id != focused)
            .filter_map(|id| {
                let rect = rect_of(id)?;
                if !rect.overlaps(cur_rect) {
                    return None;
                }
                let dx = rect.center_x_2x() - cur_cx;
                let dy = rect.center_y_2x() - cur_cy;
                let (primary, cross) = match direction {
                    Direction::Left if dx < 0 => (-dx, dy.abs()),
                    Direction::Right if dx > 0 => (dx, dy.abs()),
                    Direction::Up if dy < 0 => (-dy, dx.abs()),
                    Direction::Down if dy > 0 => (dy, dx.abs()),
                    _ => return None,
                };
                Some(((primary, cross), id))
            })
            .min_by_key(|&(score, _)| score)
        {
            return Some(id);
        }

        // Tier 3: co-centered floats in deterministic floating order.
        let co_centered: Vec<WindowId> = floats
            .iter()
            .copied()
            .filter(|&id| {
                rect_of(id).is_some_and(|r| r.center_x_2x() == cur_cx && r.center_y_2x() == cur_cy)
            })
            .collect();
        if co_centered.len() > 1
            && let Some(idx) = co_centered.iter().position(|&id| id == focused)
        {
            let next = match direction {
                Direction::Right | Direction::Down => (idx + 1) % co_centered.len(),
                Direction::Left | Direction::Up => {
                    (idx + co_centered.len() - 1) % co_centered.len()
                }
            };
            return Some(co_centered[next]);
        }

        None
    }

    fn next_in_workspace_stack_layout(
        &self,
        ws: &AuthoritativeWorkspace,
        direction: Direction,
        can_cross_monitor: bool,
    ) -> Option<WindowId> {
        if ws.fullscreen.is_some() {
            return None;
        }
        let focused = ws.focused_window?;
        let idx = ws.index_of(focused)?;
        let monitor = self.focused_monitor;
        let has_adj = can_cross_monitor && self.adjacent_monitor(monitor, direction).is_some();
        match ws.mode {
            LayoutMode::Monocle if ws.equal_tiles.len() > 1 => {
                let len = ws.equal_tiles.len();
                match direction {
                    Direction::Right | Direction::Down => {
                        if idx + 1 < len {
                            Some(ws.equal_tiles[idx + 1].id)
                        } else if has_adj {
                            None
                        } else {
                            Some(ws.equal_tiles[0].id)
                        }
                    }
                    Direction::Left | Direction::Up => {
                        if idx > 0 {
                            Some(ws.equal_tiles[idx - 1].id)
                        } else if has_adj {
                            None
                        } else {
                            Some(ws.equal_tiles[len - 1].id)
                        }
                    }
                }
            }
            LayoutMode::Deck if ws.equal_tiles.len() >= 3 && idx >= 1 => {
                let deck = &ws.equal_tiles[1..];
                let pos = idx - 1;
                let len = deck.len();
                match direction {
                    Direction::Down => {
                        if pos + 1 < len {
                            Some(deck[pos + 1].id)
                        } else if has_adj {
                            None
                        } else {
                            Some(deck[0].id)
                        }
                    }
                    Direction::Up => {
                        if pos > 0 {
                            Some(deck[pos - 1].id)
                        } else if has_adj {
                            None
                        } else {
                            Some(deck[len - 1].id)
                        }
                    }
                    Direction::Left | Direction::Right => None,
                }
            }
            _ => None,
        }
    }

    fn next_in_monocle(&self, direction: Direction) -> Option<WindowId> {
        let monitor = self.focused_monitor;
        let mon = &self.monitors[monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        if ws.mode != LayoutMode::Monocle || ws.fullscreen.is_some() {
            return None;
        }
        let len = ws.equal_tiles.len();
        if len <= 1 {
            return None;
        }
        let focused = ws.focused_window?;
        let idx = ws.index_of(focused)?;
        match direction {
            Direction::Right | Direction::Down => {
                if idx + 1 < len {
                    Some(ws.equal_tiles[idx + 1].id)
                } else if self.adjacent_monitor(monitor, direction).is_some() {
                    None
                } else {
                    Some(ws.equal_tiles[0].id)
                }
            }
            Direction::Left | Direction::Up => {
                if idx > 0 {
                    Some(ws.equal_tiles[idx - 1].id)
                } else if self.adjacent_monitor(monitor, direction).is_some() {
                    None
                } else {
                    Some(ws.equal_tiles[len - 1].id)
                }
            }
        }
    }

    fn next_in_deck(&self, direction: Direction) -> Option<WindowId> {
        let monitor = self.focused_monitor;
        let mon = &self.monitors[monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        if ws.mode != LayoutMode::Deck || ws.fullscreen.is_some() || ws.equal_tiles.len() < 3 {
            return None;
        }
        let focused = ws.focused_window?;
        let idx = ws.index_of(focused)?;
        if idx == 0 {
            return None;
        }
        let deck = &ws.equal_tiles[1..];
        let pos = idx - 1;
        let len = deck.len();
        match direction {
            Direction::Down => {
                if pos + 1 < len {
                    Some(deck[pos + 1].id)
                } else if self.adjacent_monitor(monitor, direction).is_some() {
                    None
                } else {
                    Some(deck[0].id)
                }
            }
            Direction::Up => {
                if pos > 0 {
                    Some(deck[pos - 1].id)
                } else if self.adjacent_monitor(monitor, direction).is_some() {
                    None
                } else {
                    Some(deck[len - 1].id)
                }
            }
            Direction::Left | Direction::Right => None,
        }
    }

    /// The next window in this direction on the focused display, and where the way to it begins.
    fn next_here(
        &self,
        direction: Direction,
        placements: &[TilePlacement],
    ) -> (Option<WindowId>, Rect) {
        let monitor = self.focused_monitor;
        let focused = self.focused_window();
        let current = focused.and_then(|id| placements.iter().find(|p| p.window == id));
        let origin = current.map_or(self.monitors[monitor].usable_rect, |p| p.rect);
        let next = self
            .float_neighbor(direction, placements)
            .or_else(|| self.next_on_strip(direction))
            .or_else(|| self.next_in_monocle(direction))
            .or_else(|| self.next_in_deck(direction))
            .or_else(|| neighbor(placements, monitor, origin, direction));
        (next, origin)
    }

    /// Whether the overview shows another workspace next in this direction, and no window.
    pub fn sees_workspace_next(&self, direction: Direction) -> bool {
        let mut placements = Vec::new();
        self.collect_visible_placements(&mut placements);
        if direction.along().0 != self.overview_axis(self.focused_monitor) {
            return false;
        }
        let monitor = self.focused_monitor;
        let mon = &self.monitors[monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        if ws.mode == LayoutMode::Monocle && ws.fullscreen.is_none() {
            return self.float_neighbor(direction, &placements).is_none();
        }
        self.next_here(direction, &placements).0.is_none()
    }

    /// The display at this point of the desktop.
    pub(crate) fn monitor_at(&self, x: i32, y: i32) -> Option<usize> {
        let mut monitors = self.monitors.iter();
        monitors.position(|m| contains_point(m.spec.monitor_rect, x, y))
    }

    /// Release coordinates are physical desktop pixels. The dragged HWND has
    /// already moved, so hit-test the assigned slots, never its observed bounds.
    pub fn drop_tile(&mut self, window: WindowId, x: i32, y: i32) -> Result<(), ModelError> {
        let dest = self.monitor_at(x, y);
        dest.map_or(Ok(()), |dest| self.drop_tile_on(window, dest, (x, y)))
    }

    /// The same for a point that can also lie beside this display, where a strip goes on.
    fn drop_tile_on(
        &mut self,
        window: WindowId,
        dest: usize,
        (x, y): (i32, i32),
    ) -> Result<(), ModelError> {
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
        let mon = &self.monitors[dest];
        let ws = &mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_some() || ws.floating.iter().any(|id| {
            matches!(self.windows[id].mode, WindowMode::Floating { rect, .. } if contains_point(rect, x, y))
        }) {
            return Ok(());
        }
        if source.monitor != dest {
            return self.transfer_tile(window, dest, (x, y), true);
        }
        let mut slots = self.fitted_slots(dest);
        if slots.len() < 2 {
            return Ok(());
        }
        let from = slot_of(&slots, window)?;
        let edge = mon.promotion_edge(x, y);
        let mon = &mut self.monitors[dest];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if ws.scrolls() {
            let target = closest_slot(&slots, x, y);
            if target != from {
                let side = nearest_side(slots[target].rect, (x, y), None);
                ws.record_sole_tile_width(&mut self.windows, window);
                ws.record_sole_tile_width(&mut self.windows, slots[target].window);
                let width = self
                    .windows
                    .get(&window)
                    .map_or(ColumnWidth::default(), |w| w.tiled_width);
                ws.put_beside(window, slots[target].window, side, width);
                ws.set_focus(Some(window));
                self.focused_monitor = dest;
            }
        } else if ws.mode == LayoutMode::Deck {
            let target = closest_slot(&slots, x, y);
            if target != from
                && let Some(a_idx) = ws.index_of(slots[from].window)
                && let Some(b_idx) = ws.index_of(slots[target].window)
            {
                let a = ws.equal_tiles[a_idx].id;
                let b = ws.equal_tiles[b_idx].id;
                ws.equal_tiles[a_idx].id = b;
                ws.equal_tiles[b_idx].id = a;
                let _ = ws.dwindle.swap(a, b);
                ws.set_focus(Some(window));
                let _ = ws.dwindle.set_focus(window);
            }
        } else if let Some(direction) = edge {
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
    /// This keeps existing windows in order regardless of the last focused tile. On a strip,
    /// the window gets a column of its own unless it `joins` one.
    fn transfer_tile(
        &mut self,
        window: WindowId,
        dest: usize,
        (x, y): (i32, i32),
        joins: bool,
    ) -> Result<(), ModelError> {
        let mon = &mut self.monitors[dest];
        let workspace = (mon.active_workspace + 1) as u8;
        let ws = &mut mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_some() {
            return Ok(());
        }
        // The user aims at the strip as it is now.
        let shown = self.fitted_slots(dest);
        let mon = &mut self.monitors[dest];
        let ws = &mut mon.workspaces[mon.active_workspace];
        ws.focused_window = ws.equal_tiles.last().map(|t| t.id);
        self.move_and_follow(Some(window), Some(dest), workspace)?;
        let dest_ws_idx = usize::from(workspace - 1);
        if self.monitors[dest].workspaces[dest_ws_idx].scrolls() {
            self.put_on_strip(window, dest, shown, (x, y), joins);
            return Ok(());
        }
        if matches!(
            self.monitors[dest].workspaces[dest_ws_idx].mode,
            LayoutMode::Monocle | LayoutMode::Deck
        ) {
            return Ok(());
        }
        let mut slots = self.fitted_slots(dest);
        if slots.len() < 2 {
            return Ok(());
        }
        let mon = &mut self.monitors[dest];
        let from = slot_of(&slots, window)?;
        let to = closest_slot(&slots, x, y);
        mon.workspaces[mon.active_workspace].rearrange(&mut slots, from, SlotChange::Insert(to));
        Ok(())
    }

    /// Puts a window where the user drops it in the overview, and goes to that workspace. A tile
    /// finds its place among the others like after a drag on the desktop.
    pub(crate) fn drop_on_workspace(
        &mut self,
        window: WindowId,
        (monitor, workspace): (usize, u8),
        at: (i32, i32),
        corner: (i32, i32),
    ) -> Result<(), ModelError> {
        let Some(old) = self.window(window).copied() else {
            return Ok(());
        };
        let mon = self.monitors.get(monitor);
        let ws = mon.and_then(|m| m.workspaces.get(usize::from(workspace).checked_sub(1)?));
        // An app that fills the display there makes way first.
        let is_free = ws.is_none_or(|ws| ws.fullscreen.is_none());
        if old.mode == WindowMode::Tiling && is_free {
            if (old.monitor, old.workspace) == (monitor, workspace) {
                self.focus_window(window)?;
                return self.drop_tile_on(window, monitor, at);
            }
            if let Some(src_mon) = self.monitors.get(old.monitor) {
                let active_ws = src_mon.workspaces.get(src_mon.active_workspace);
                if let Some(ws) = active_ws.filter(|ws| ws.owns_slot(window)) {
                    ws.record_sole_tile_width(&mut self.windows, window);
                } else if let Some(ws) = src_mon.workspaces.get(usize::from(old.workspace - 1)) {
                    ws.record_sole_tile_width(&mut self.windows, window);
                }
            }
            self.switch_workspace(Some(monitor), workspace)?;
            return self.transfer_tile(window, monitor, at, true);
        }
        self.move_and_follow(Some(window), Some(monitor), workspace)?;
        let area = self.monitors.get(monitor).map(|m| m.spec.work_rect);
        let mode = self.windows.get_mut(&window).map(|w| &mut w.mode);
        if let (Some(area), Some(WindowMode::Floating { rect, centered, .. })) = (area, mode) {
            // The pointer can also be on a column that lies beside the display.
            let (x, y) = corner;
            *rect = Rect { x, y, ..*rect }.pushed_into(area);
            *centered = false;
        }
        Ok(())
    }

    /// Puts a window that has come from another display next to the tile at this point.
    fn put_on_strip(
        &mut self,
        window: WindowId,
        monitor: usize,
        shown: Vec<TilePlacement>,
        at: (i32, i32),
        joins: bool,
    ) {
        let width = self.saved_tiled_width(window);
        let mon = &mut self.monitors[monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if shown.is_empty() {
            return;
        }
        let target = shown[closest_slot(&shown, at.0, at.1)];
        let axis = (!joins).then_some(ws.axis());
        ws.record_sole_tile_width(&mut self.windows, target.window);
        ws.put_beside(
            window,
            target.window,
            nearest_side(target.rect, at, axis),
            width,
        );
        ws.set_focus(Some(window));
    }

    /// Only a flat row/column can fold adjacent swaps into a single insertion.
    pub(crate) fn linear_slot(&self) -> Option<(SplitAxis, usize, usize)> {
        if self.paused || self.dragging_window.is_some() || self.is_special_focused() {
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

    /// Both commands cross at monitor edges. Moving also promotes a tile to a new
    /// main pane when the requested edge has no neighbor.
    pub fn move_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.move_or_swap(direction, true)
    }

    pub fn swap_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.move_or_swap(direction, false)
    }

    /// Swaps the focused tiled window with the master (first) slot, or with the next
    /// slot if the focused window is already in the master slot.
    pub fn swap_master(&mut self) -> Result<(), ModelError> {
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = self
            .window(focused)
            .copied()
            .ok_or(LayoutError::WindowNotFound(focused))?;
        if managed.mode != WindowMode::Tiling {
            return Ok(());
        }
        let ws = if self.scratchpad.is_in_special(focused) {
            &mut self.scratchpad.special.workspace
        } else {
            let mon = &mut self.monitors[managed.monitor];
            &mut mon.workspaces[mon.active_workspace]
        };
        if ws.fullscreen.is_some() || ws.equal_tiles.len() < 2 {
            return Ok(());
        }
        let Some(from) = ws.index_of(focused) else {
            return Ok(());
        };
        let to = if from == 0 {
            if ws.scrolls() {
                let col_end = ws.column_of(0).end;
                if col_end < ws.equal_tiles.len() {
                    col_end
                } else {
                    1
                }
            } else if ws.mode == LayoutMode::Deck {
                ws.deck_active().and_then(|id| ws.index_of(id)).unwrap_or(1)
            } else {
                1
            }
        } else {
            0
        };
        let a = ws.equal_tiles[from].id;
        let b = ws.equal_tiles[to].id;
        ws.equal_tiles[from].id = b;
        ws.equal_tiles[to].id = a;
        let _ = ws.dwindle.swap(a, b);
        ws.set_focus(Some(focused));
        let _ = ws.dwindle.set_focus(focused);
        Ok(())
    }

    fn move_or_swap(&mut self, direction: Direction, promote: bool) -> Result<(), ModelError> {
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let monitor = self.focused_monitor;
        let usable = self.monitors[monitor].usable_rect;
        let managed = self
            .window(focused)
            .copied()
            .ok_or(LayoutError::WindowNotFound(focused))?;
        match managed.mode {
            WindowMode::Tiling => {}
            WindowMode::NativeFullscreen { .. } => return Ok(()),
            WindowMode::Fullscreen { .. } if self.is_special_focused() => return Ok(()),
            _ => {
                // In the style of Niri, one key does both: step toward the edge, and from there
                // to the next display. Setting 100% preserves exact single-step edge snapping.
                let stays = !self.monitors[monitor].options.is_niri() || self.is_special_focused();
                let moved = promote
                    && if self.size_config.floating_move_step.is_full_percent() {
                        self.float_to_edge(focused, direction)
                    } else {
                        self.step_float(focused, direction)
                    };
                if promote && (moved || stays) {
                    return Ok(());
                }
                if self.is_special_focused() {
                    return Ok(());
                }
                if let Some(adj) = self.adjacent_monitor(monitor, direction) {
                    let workspace = (self.monitors[adj].active_workspace + 1) as u8;
                    self.move_and_follow(Some(focused), Some(adj), workspace)?;
                    if promote {
                        self.float_to_edge(focused, direction.opposite());
                    }
                }
                return Ok(());
            }
        }
        if self.is_special_focused() {
            return self.move_or_swap_in_special(focused, monitor, direction, promote);
        }
        if self.move_on_focused_strip(direction) {
            return Ok(());
        }
        {
            let mon = &mut self.monitors[monitor];
            let ws = &mut mon.workspaces[mon.active_workspace];
            if ws.mode == LayoutMode::Deck
                && ws.fullscreen.is_none()
                && ws.equal_tiles.len() >= 2
                && let Some(idx) = ws.index_of(focused)
            {
                let swap_with = match (idx, direction) {
                    (0, Direction::Right) => ws.deck_active().and_then(|id| ws.index_of(id)),
                    (i, Direction::Left) if i >= 1 => Some(0),
                    (i, Direction::Down) if i >= 1 && i + 1 < ws.equal_tiles.len() => Some(i + 1),
                    (i, Direction::Up) if i > 1 => Some(i - 1),
                    _ => None,
                };
                if let Some(other) = swap_with {
                    let a = ws.equal_tiles[idx].id;
                    let b = ws.equal_tiles[other].id;
                    ws.equal_tiles[idx].id = b;
                    ws.equal_tiles[other].id = a;
                    let _ = ws.dwindle.swap(a, b);
                    ws.set_focus(Some(focused));
                    let _ = ws.dwindle.set_focus(focused);
                    return Ok(());
                }
            }
            if ws.mode == LayoutMode::Monocle
                && ws.fullscreen.is_none()
                && ws.equal_tiles.len() > 1
                && let Some(idx) = ws.index_of(focused)
            {
                let len = ws.equal_tiles.len();
                let swap_with = match direction {
                    Direction::Right | Direction::Down if idx + 1 < len => Some(idx + 1),
                    Direction::Left | Direction::Up if idx > 0 => Some(idx - 1),
                    _ => None,
                };
                if let Some(other) = swap_with {
                    let a = ws.equal_tiles[idx].id;
                    let b = ws.equal_tiles[other].id;
                    ws.equal_tiles[idx].id = b;
                    ws.equal_tiles[other].id = a;
                    let _ = ws.dwindle.swap(a, b);
                    return Ok(());
                }
            }
        }
        let is_strip = self.follows_strip(direction).is_some();
        let mut slots = self.fitted_slots(monitor);
        let from = slot_of(&slots, focused)?;
        let rect = slots[from].rect;
        let next = neighbor(&slots, monitor, rect, direction).filter(|_| !is_strip);
        if let Some(other) = next {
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
            self.transfer_tile(focused, adj, (x, y), false)?;
        } else if promote && slots.len() > 1 && !is_strip {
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

    fn move_or_swap_in_special(
        &mut self,
        focused: WindowId,
        monitor: usize,
        direction: Direction,
        promote: bool,
    ) -> Result<(), ModelError> {
        let area = self.special_area(monitor);
        let gap = self.monitors[monitor].inner_gap_px;
        let ws_idx = self.monitors[monitor].active_workspace;
        {
            let ws = &mut self.scratchpad.special.workspace;
            if ws.scrolls() && ws.fullscreen.is_none() && ws.move_on_strip(direction) {
                return Ok(());
            }
            if ws.mode == LayoutMode::Deck && ws.fullscreen.is_none() {
                if ws.equal_tiles.len() >= 2
                    && let Some(idx) = ws.index_of(focused)
                {
                    let swap_with = match (idx, direction) {
                        (0, Direction::Right) => ws.deck_active().and_then(|id| ws.index_of(id)),
                        (i, Direction::Left) if i >= 1 => Some(0),
                        (i, Direction::Down) if i >= 1 && i + 1 < ws.equal_tiles.len() => {
                            Some(i + 1)
                        }
                        (i, Direction::Up) if i > 1 => Some(i - 1),
                        _ => None,
                    };
                    if let Some(other) = swap_with {
                        let a = ws.equal_tiles[idx].id;
                        let b = ws.equal_tiles[other].id;
                        ws.equal_tiles[idx].id = b;
                        ws.equal_tiles[other].id = a;
                        let _ = ws.dwindle.swap(a, b);
                        ws.set_focus(Some(focused));
                        let _ = ws.dwindle.set_focus(focused);
                    }
                }
                return Ok(());
            }
            if ws.mode == LayoutMode::Monocle && ws.fullscreen.is_none() {
                if ws.equal_tiles.len() > 1
                    && let Some(idx) = ws.index_of(focused)
                {
                    let len = ws.equal_tiles.len();
                    let swap_with = match direction {
                        Direction::Right | Direction::Down if idx + 1 < len => Some(idx + 1),
                        Direction::Left | Direction::Up if idx > 0 => Some(idx - 1),
                        _ => None,
                    };
                    if let Some(other) = swap_with {
                        let a = ws.equal_tiles[idx].id;
                        let b = ws.equal_tiles[other].id;
                        ws.equal_tiles[idx].id = b;
                        ws.equal_tiles[other].id = a;
                        let _ = ws.dwindle.swap(a, b);
                    }
                }
                return Ok(());
            }
        }
        let mut slots = Vec::new();
        self.scratchpad.special.workspace.emit_tiles(
            &self.windows,
            (monitor, ws_idx),
            area,
            gap,
            &mut slots,
        );
        self.fit_native_minima(&mut slots, &self.scratchpad.special.workspace);
        let Ok(from) = slot_of(&slots, focused) else {
            return Ok(());
        };
        let rect = slots[from].rect;
        let is_strip = self.scratchpad.special.workspace.scrolls()
            && self.scratchpad.special.workspace.fullscreen.is_none();
        let next = neighbor(&slots, monitor, rect, direction).filter(|_| !is_strip);
        if let Some(other) = next {
            let to = slot_of(&slots, other)?;
            self.scratchpad
                .special
                .workspace
                .rearrange(&mut slots, from, SlotChange::Swap(to));
        } else if promote && slots.len() > 1 && !is_strip {
            let spans_edge = match direction {
                Direction::Up | Direction::Down => rect.width == area.width,
                Direction::Left | Direction::Right => rect.height == area.height,
            };
            if !spans_edge {
                self.scratchpad
                    .special
                    .workspace
                    .promote(&mut slots, from, direction);
            }
        }
        Ok(())
    }

    /// Moves a floating window by one configured step toward `direction`, clamped to `usable_rect`.
    /// Returns whether the window moved.
    fn step_float(&mut self, window: WindowId, direction: Direction) -> bool {
        let move_step = self.size_config.floating_move_step;
        let Some(managed) = self.windows.get_mut(&window) else {
            return false;
        };
        let WindowMode::Floating { rect, centered, .. } = &mut managed.mode else {
            return false;
        };
        let mon = &self.monitors[managed.monitor];
        let usable = mon.usable_rect;
        if usable.is_empty() {
            return false;
        }
        let dpi = mon.spec.dpi;
        let step = |span: i32| move_step.to_px(span, dpi);
        let before = (rect.x, rect.y);
        match direction {
            Direction::Left => {
                let limit = usable.left().min(usable.right() - rect.width);
                if rect.x > limit {
                    rect.x = (rect.x - step(usable.width)).max(limit);
                }
            }
            Direction::Right => {
                let limit = usable.left().max(usable.right() - rect.width);
                if rect.x < limit {
                    rect.x = (rect.x + step(usable.width)).min(limit);
                }
            }
            Direction::Up => {
                let limit = usable.top().min(usable.bottom() - rect.height);
                if rect.y > limit {
                    rect.y = (rect.y - step(usable.height)).max(limit);
                }
            }
            Direction::Down => {
                let limit = usable.top().max(usable.bottom() - rect.height);
                if rect.y < limit {
                    rect.y = (rect.y + step(usable.height)).min(limit);
                }
            }
        }
        let moved = before != (rect.x, rect.y);
        if moved {
            *centered = false;
        }
        moved
    }

    /// Puts a floating window at this edge of its display. Says whether it was not there yet.
    fn float_to_edge(&mut self, window: WindowId, edge: Direction) -> bool {
        let Some(managed) = self.windows.get_mut(&window) else {
            return false;
        };
        let WindowMode::Floating { rect, centered, .. } = &mut managed.mode else {
            return false;
        };
        let usable = self.monitors[managed.monitor].usable_rect;
        let before = (rect.x, rect.y);
        match edge {
            Direction::Up => rect.y = usable.top(),
            Direction::Down => rect.y = usable.bottom() - rect.height,
            Direction::Left => rect.x = usable.left(),
            Direction::Right => rect.x = usable.right() - rect.width,
        }
        *centered = false;
        before != (rect.x, rect.y)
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
        let fallback_usable = self.monitors[fallback_idx].usable_rect;

        // Minimized windows retain membership without occupying a tile.
        let mut migrated = 0usize;
        let mut needed_minimized_ws: Vec<u8> = Vec::new();
        let mut highest_migrated_ws = 0usize;
        let scratchpad_managed: HashSet<WindowId> = self
            .windows
            .keys()
            .copied()
            .filter(|&id| self.is_stashed_scratchpad(id) || self.is_in_special_workspace(id))
            .collect();
        for win in self.windows.values_mut() {
            if scratchpad_managed.contains(&win.id) {
                continue;
            }
            if win.monitor == removed_idx {
                highest_migrated_ws = highest_migrated_ws.max(usize::from(win.workspace));
                if matches!(win.mode, WindowMode::Minimized { .. }) {
                    win.mode
                        .relocate_float(removed.usable_rect, fallback_usable);
                    if win.mode.has_float() {
                        win.min_size = None;
                    }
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
        let fallback_gap = self.monitors[fallback_idx].inner_gap_px;
        let mut relocated_floats = HashSet::new();
        for (ws_idx, ws) in removed.workspaces.into_iter().enumerate() {
            if ws.equal_tiles.is_empty() && ws.floating.is_empty() && ws.fullscreen.is_none() {
                continue;
            }
            let ws_num = (ws_idx + 1) as u8;
            let Ok(dst_idx) = self.monitors[fallback_idx].ensure_workspace(ws_num) else {
                continue;
            };
            for tile in &ws.equal_tiles {
                ws.record_sole_tile_width(&mut self.windows, tile.id);
            }
            let tile_widths: Vec<(WindowId, ColumnWidth)> = ws
                .equal_tiles
                .iter()
                .map(|tile| {
                    let width = if ws.scrolls() && ws.stacks.iter().any(|s| s[0] == tile.id) {
                        ws.column_width_of(tile.id).unwrap_or(tile.width)
                    } else {
                        self.windows
                            .get(&tile.id)
                            .map_or(tile.width, |w| w.tiled_width)
                    };
                    (tile.id, width)
                })
                .collect();
            let dst_ws = &mut self.monitors[fallback_idx].workspaces[dst_idx];
            for (tile_id, width) in tile_widths {
                let _ =
                    dst_ws.insert_tiled_with_width(tile_id, fallback_usable, fallback_gap, width);
                if let Some(w) = self.windows.get_mut(&tile_id) {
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
                    if relocated_floats.insert(fl) {
                        w.mode.relocate_float(removed.usable_rect, fallback_usable);
                        w.min_size = None;
                    }
                    w.monitor = fallback_idx;
                }
                migrated += 1;
            }
            if let Some(fs_id) = ws.fullscreen {
                let tiled = dst_ws.owns_slot(fs_id);
                let fills = dst_ws.fullscreen.is_none();
                let demoted_float = if !fills {
                    self.windows.get_mut(&fs_id).and_then(|w| {
                        if relocated_floats.insert(fs_id) {
                            w.mode.relocate_float(removed.usable_rect, fallback_usable);
                        }
                        match w.mode {
                            WindowMode::Fullscreen {
                                previous_was_floating: true,
                                floating,
                                ..
                            } => Some(WindowMode::restore_float(floating, fallback_usable)),
                            _ => None,
                        }
                    })
                } else {
                    None
                };
                if fills {
                    dst_ws.fullscreen = Some(fs_id);
                    dst_ws.above_fullscreen = ws.above_fullscreen;
                } else if demoted_float.is_some() {
                    dst_ws.floating.push(fs_id);
                } else if !tiled {
                    let width = self
                        .windows
                        .get(&fs_id)
                        .map_or(ColumnWidth::default(), |w| w.tiled_width);
                    let _ =
                        dst_ws.insert_tiled_with_width(fs_id, fallback_usable, fallback_gap, width);
                }
                if let Some(w) = self.windows.get_mut(&fs_id) {
                    w.monitor = fallback_idx;
                    if fills && relocated_floats.insert(fs_id) {
                        w.mode.relocate_float(removed.usable_rect, fallback_usable);
                    }
                    if w.mode.has_float() {
                        w.min_size = None;
                    }
                    if !fills {
                        w.mode = demoted_float.unwrap_or(WindowMode::Tiling);
                    }
                }
                migrated += usize::from(!tiled);
            }
            if let Some(full) = dst_ws.fullscreen {
                dst_ws.set_focus(Some(full));
            }
        }

        if self.is_tag_mode(fallback_idx) {
            let fallback_max = self.monitors[fallback_idx].max_workspaces;
            let removed_tags = removed.tag_state.as_ref().map(|ts| &ts.window_tags);
            for w in self.windows.values() {
                if w.monitor == fallback_idx
                    && !self.is_in_special_workspace(w.id)
                    && !self.is_stashed_scratchpad(w.id)
                    && let Some(ts) = self.monitors[fallback_idx].tag_state.as_mut()
                {
                    let mask = removed_tags
                        .and_then(|map| map.get(&w.id).copied())
                        .map(|m| m.clamp_to_count(fallback_max))
                        .or_else(|| TagMask::single(w.workspace));
                    if let Some(mask) = mask {
                        ts.window_tags.entry(w.id).or_insert(mask);
                    }
                }
            }
            let ws_count = self.monitors[fallback_idx].workspaces.len();
            for ws_i in 0..ws_count {
                self.reconcile_canonical_tag(fallback_idx, (ws_i + 1) as u8, false);
            }
            if let Some((vm, pt)) = self.monitors[fallback_idx]
                .tag_state
                .as_ref()
                .map(|ts| (ts.view_mask, ts.primary_tag))
            {
                let _ = self.apply_tag_view_inner(fallback_idx, vm, pt, false, false);
            }
        }
        self.migrate_scratchpads_on_monitor_remove(
            removed_idx,
            fallback_idx,
            removed.usable_rect,
            fallback_usable,
        );
        if self.focused_monitor == removed_idx {
            self.focused_monitor = fallback_idx;
        } else if self.focused_monitor > removed_idx {
            self.focused_monitor -= 1;
        }
        self.collapse_trailing_empty(fallback_idx);
        Ok(migrated)
    }

    pub(crate) fn target_monitor(&self, target: crate::commands::MonitorTarget) -> Option<usize> {
        use crate::commands::MonitorTarget;
        match target {
            MonitorTarget::Index(idx) => (idx < self.monitors.len()).then_some(idx),
            MonitorTarget::Direction(direction) => {
                self.adjacent_monitor(self.focused_monitor, direction)
            }
            MonitorTarget::Step { forward } => {
                let count = self.monitors.len();
                if count < 2 {
                    return None;
                }
                let cur = self.focused_monitor;
                Some(if forward {
                    (cur + 1) % count
                } else {
                    (cur + count - 1) % count
                })
            }
        }
    }

    pub(crate) fn adjacent_monitor(&self, from: usize, direction: Direction) -> Option<usize> {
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

/// The side of a tile that is closest to a point. With an `axis`, only its two ends count.
fn nearest_side(rect: Rect, (x, y): (i32, i32), axis: Option<SplitAxis>) -> Direction {
    let sides = [
        (Direction::Left, x - rect.left()),
        (Direction::Right, rect.right() - 1 - x),
        (Direction::Up, y - rect.top()),
        (Direction::Down, rect.bottom() - 1 - y),
    ];
    let counts = |side: &Direction| axis.is_none_or(|axis| side.along().0 == axis);
    let sides = sides.into_iter().filter(|(side, _)| counts(side));
    let nearest = sides.min_by_key(|&(_, distance)| distance);
    nearest.expect("both ends of an axis").0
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

pub(super) fn neighbor(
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

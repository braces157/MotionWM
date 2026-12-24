use super::*;

enum SlotChange {
    Swap(usize),
    Insert(usize),
}

impl AuthoritativeWorkspace {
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
            src_ws.forget_fullscreen(id);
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
        let dst_ws = &mut self.monitors[dst_mon].workspaces[dst_ws_idx];
        let mut demoted = None;
        match managed.mode {
            WindowMode::Tiling => {
                dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
            }
            WindowMode::Floating { .. } => {
                dst_ws.push_float(id, follow);
                dst_ws.focused_window = Some(id);
            }
            WindowMode::Fullscreen {
                previous_was_floating,
            } => {
                // Only one app can fill the display. Without the user, the one that is
                // there stays.
                let fills = dst_ws.fullscreen.is_none();
                if fills {
                    dst_ws.fullscreen = Some(id);
                }
                if !previous_was_floating {
                    dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
                    demoted = (!fills).then_some(WindowMode::Tiling);
                } else if !fills {
                    dst_ws.floating.push(id);
                    demoted = Some(WindowMode::centered_float(dst_usable));
                }
                dst_ws.focused_window = Some(id);
            }
            WindowMode::NativeFullscreen { previous } => match previous {
                NativeFullscreenPrevious::Tiling => {
                    dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
                }
                NativeFullscreenPrevious::Floating { .. } => {
                    dst_ws.push_float(id, follow);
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
        let ws_idx = (managed.workspace - 1) as usize;
        self.focused_monitor = managed.monitor;
        self.monitors[managed.monitor].activate(ws_idx);
        let returns_floating = matches!(
            managed.mode,
            WindowMode::Minimized {
                previous_was_floating: true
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
                let tiled = dst_ws.owns_slot(fs_id);
                let fills = dst_ws.fullscreen.is_none();
                if fills {
                    dst_ws.fullscreen = Some(fs_id);
                    dst_ws.above_fullscreen = ws.above_fullscreen;
                } else if !tiled {
                    let _ = dst_ws.insert_tiled(fs_id, fallback_usable, fallback_gap);
                }
                if let Some(w) = self.windows.get_mut(&fs_id) {
                    w.monitor = fallback_idx;
                    if !fills {
                        w.mode = WindowMode::Tiling;
                    }
                }
                migrated += usize::from(!tiled);
            }
            if let Some(full) = dst_ws.fullscreen {
                dst_ws.focused_window = Some(full);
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

pub(super) fn contains_point(rect: Rect, x: i32, y: i32) -> bool {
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

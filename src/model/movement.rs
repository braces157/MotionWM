use super::*;

enum SlotChange {
    Swap(usize),
    Insert(usize),
}

impl AuthoritativeWorkspace {
    /// Whether this window can get the focus: it is on this workspace, not minimized and not
    /// hidden behind a fullscreen app.
    fn can_focus(&self, windows: &Windows, id: WindowId) -> bool {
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

    /// The floating window that the user worked in last, or the one on top.
    fn recent_floating(&self, windows: &Windows) -> Option<WindowId> {
        let floating = |&id: &WindowId| {
            self.floating.contains(&id)
                && self.can_focus(windows, id)
                && windows.get(&id).is_some_and(|w| {
                    matches!(
                        w.mode,
                        WindowMode::Floating { .. }
                            | WindowMode::NativeFullscreen {
                                previous: NativeFullscreenPrevious::Floating { .. }
                            }
                    )
                })
        };
        self.recent_focus
            .iter()
            .copied()
            .find(floating)
            .or_else(|| self.floating.iter().rev().copied().find(floating))
    }

    fn rearrange(&mut self, slots: &mut [TilePlacement], from: usize, change: SlotChange) {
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
        let dst_ws = &mut self.monitors[dst_mon].workspaces[dst_ws_idx];
        let mut demoted = None;
        match managed.mode {
            WindowMode::Tiling => {
                dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
            }
            WindowMode::Floating { .. } => {
                dst_ws.push_float(id, follow);
                dst_ws.set_focus(Some(id));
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
                dst_ws.set_focus(Some(id));
            }
            WindowMode::NativeFullscreen { previous } => match previous {
                NativeFullscreenPrevious::Tiling => {
                    dst_ws.insert_tiled(id, dst_usable, dst_gap)?;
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
            self.monitors[dst_mon].activate(dst_ws_idx);
            self.focused_monitor = dst_mon;
        } else if let Some(full) = dst_ws.fullscreen {
            dst_ws.set_focus(Some(full));
        }

        if let Some(entry) = self.windows.get_mut(&id) {
            if managed.monitor != dst_mon {
                entry.mode.relocate_float(src_usable, dst_usable);
                if matches!(entry.mode, WindowMode::Floating { .. }) {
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
        ws.set_focus(Some(window));
        if ws.mode == LayoutMode::Dwindle {
            let _ = ws.dwindle.set_focus(window);
        }
        self.collapse_trailing_empty(managed.monitor);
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
            .is_some_and(|w| {
                matches!(
                    w.mode,
                    WindowMode::Floating { .. }
                        | WindowMode::NativeFullscreen {
                            previous: NativeFullscreenPrevious::Floating { .. }
                        }
                )
            });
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
            .next_on_strip(direction)
            .or_else(|| neighbor(placements, monitor, origin, direction));
        (next, origin)
    }

    /// Whether the overview shows another workspace next in this direction, and no window.
    pub fn sees_workspace_next(&self, direction: Direction) -> bool {
        let mut placements = Vec::new();
        self.collect_visible_placements(&mut placements);
        direction.along().0 == self.overview_axis(self.focused_monitor)
            && self.next_here(direction, &placements).0.is_none()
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
                ws.put_beside(window, slots[target].window, side);
                ws.set_focus(Some(window));
                self.focused_monitor = dest;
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
        if self.monitors[dest].workspaces[usize::from(workspace - 1)].scrolls() {
            self.put_on_strip(window, dest, shown, (x, y), joins);
            return Ok(());
        }
        let mut slots = self.fitted_slots(dest);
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
        let mon = &mut self.monitors[monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if shown.is_empty() {
            return;
        }
        let target = shown[closest_slot(&shown, at.0, at.1)];
        let axis = (!joins).then_some(ws.axis());
        ws.put_beside(window, target.window, nearest_side(target.rect, at, axis));
        ws.set_focus(Some(window));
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

    /// Both commands cross at monitor edges. Moving also promotes a tile to a new
    /// main pane when the requested edge has no neighbor.
    pub fn move_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.move_or_swap(direction, true)
    }

    pub fn swap_direction(&mut self, direction: Direction) -> Result<(), ModelError> {
        self.move_or_swap(direction, false)
    }

    fn move_or_swap(&mut self, direction: Direction, promote: bool) -> Result<(), ModelError> {
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let monitor = self.focused_monitor;
        let usable = self.monitors[monitor].usable_rect;
        let managed = self
            .window(focused)
            .ok_or(LayoutError::WindowNotFound(focused))?;
        match managed.mode {
            WindowMode::Tiling => {}
            WindowMode::NativeFullscreen { .. } => return Ok(()),
            _ => {
                // In the style of Niri, one key does both: step toward the edge, and from there
                // to the next display. Setting 100% preserves exact single-step edge snapping.
                let stays = !self.monitors[monitor].options.is_niri();
                let moved = promote
                    && if self.floating_move_step_percent >= 100 {
                        self.float_to_edge(focused, direction)
                    } else {
                        self.step_float(focused, direction)
                    };
                if promote && (moved || stays) {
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
        if self.move_on_focused_strip(direction) {
            return Ok(());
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

    /// Moves a floating window by one configured step toward `direction`, clamped to `usable_rect`.
    /// Returns whether the window moved.
    fn step_float(&mut self, window: WindowId, direction: Direction) -> bool {
        let step_percent = self.floating_move_step_percent.clamp(1, 100);
        let Some(managed) = self.windows.get_mut(&window) else {
            return false;
        };
        let WindowMode::Floating { rect, centered, .. } = &mut managed.mode else {
            return false;
        };
        let usable = self.monitors[managed.monitor].usable_rect;
        if usable.is_empty() {
            return false;
        }
        let step =
            |span: i32| ((i64::from(span) * i64::from(step_percent) + 50) / 100).max(1) as i32;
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
                    w.min_size = None;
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
                dst_ws.set_focus(Some(full));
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

    pub(super) fn adjacent_monitor(&self, from: usize, direction: Direction) -> Option<usize> {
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

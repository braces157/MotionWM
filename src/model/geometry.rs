use super::*;

impl AuthoritativeWorkspace {
    pub(super) fn emit_tiles(
        &self,
        windows: &Windows,
        (monitor, i): (usize, usize),
        usable: Rect,
        gap: i32,
        out: &mut Vec<TilePlacement>,
    ) {
        let mut emit = |window, rect| {
            out.push(TilePlacement {
                window,
                monitor,
                workspace: (i + 1) as u8,
                rect,
            })
        };
        let tiles = &self.equal_tiles;
        if tiles.is_empty() || usable.is_empty() {
            return;
        }
        if self.scrolls() {
            self.emit_strip(windows, usable, gap, emit);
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
            LayoutMode::EqualColumns | LayoutMode::Rows => {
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

impl WorkspaceModel {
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
        match self.windows.get(&focused).map(|w| w.mode) {
            Some(WindowMode::NativeFullscreen { .. } | WindowMode::Fullscreen { .. }) => {
                return Ok(());
            }
            Some(WindowMode::Floating { .. }) => {
                return self.resize_floating(focused, axis, delta_percent);
            }
            _ => {}
        }

        let ws = &self.monitors[m_idx].workspaces[ws_idx];
        let Some(index) = ws.index_of(focused) else {
            return Ok(());
        };
        let split = match axis {
            ResizeAxis::Width => SplitAxis::Horizontal,
            ResizeAxis::Height => SplitAxis::Vertical,
        };
        if ws.scrolls() && split == ws.axis() {
            return self.resize_focused_column(focused, delta_percent);
        }
        if ws.equal_tiles.len() < 2 {
            return Ok(());
        }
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
            LayoutMode::Scrolling => ResizeTarget::Weights(ws.column_of(index)),
            LayoutMode::Grid if axis == ResizeAxis::Width => {
                let cols = grid_columns(count);
                let start = index / cols * cols;
                ResizeTarget::Weights(start..(start + cols).min(count))
            }
            LayoutMode::EqualColumns | LayoutMode::Rows | LayoutMode::Grid => return Ok(()),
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
        self.monitors[m_idx].emit(&self.windows, m_idx, ws_idx, &mut previous);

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
        self.monitors[m_idx].emit(&self.windows, m_idx, ws_idx, &mut requested);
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

    /// Resizes a floating window around its center by `delta_percent` of the display usable span,
    /// clamping to minimum/maximum dimensions and keeping the window inside the display work area.
    fn resize_floating(
        &mut self,
        window: WindowId,
        axis: ResizeAxis,
        delta_percent: i32,
    ) -> Result<(), ModelError> {
        let Some(managed) = self.windows.get_mut(&window) else {
            return Ok(());
        };
        let monitor = managed.monitor;
        let min_size = managed.min_size;
        let WindowMode::Floating { rect, centered, .. } = &mut managed.mode else {
            return Ok(());
        };
        let mon = &self.monitors[monitor];
        let usable = mon.usable_rect;
        if usable.is_empty() {
            return Ok(());
        }
        let dpi = mon.spec.dpi;
        let (pos, cur, usable_start, usable_span, app_min, floor) = match axis {
            ResizeAxis::Width => (
                rect.x,
                rect.width,
                usable.x,
                usable.width,
                min_size.map_or(0, |(w, _)| w),
                crate::layout::scale_logical_px(120, dpi).max(1),
            ),
            ResizeAxis::Height => (
                rect.y,
                rect.height,
                usable.y,
                usable.height,
                min_size.map_or(0, |(_, h)| h),
                crate::layout::scale_logical_px(80, dpi).max(1),
            ),
        };
        let max_span = usable_span.max(cur);
        let mag =
            ((i64::from(usable_span) * i64::from(delta_percent.unsigned_abs()) + 50) / 100).max(1);
        let next = if delta_percent > 0 {
            let grow_min = app_min.min(max_span).max(1);
            (i64::from(cur) + mag).clamp(i64::from(grow_min), i64::from(max_span)) as i32
        } else {
            let min_span = app_min.max(floor).min(cur).max(1);
            (i64::from(cur) - mag).clamp(i64::from(min_span), i64::from(max_span)) as i32
        };
        if next == cur {
            return Ok(());
        }
        let desired_pos = pos - (next - cur) / 2;
        let usable_end = usable_start + usable_span;
        let low = usable_start.min(usable_end - next);
        let high = usable_start.max(usable_end - next);
        let next_pos = desired_pos.clamp(low, high);
        match axis {
            ResizeAxis::Width => {
                rect.x = next_pos;
                rect.width = next;
            }
            ResizeAxis::Height => {
                rect.y = next_pos;
                rect.height = next;
            }
        }
        *centered = *centered && next_pos == desired_pos;
        Ok(())
    }

    /// Gives the focused column of a strip another width.
    fn resize_focused_column(
        &mut self,
        focused: WindowId,
        delta_percent: i32,
    ) -> Result<(), ModelError> {
        let mon = &mut self.monitors[self.focused_monitor];
        let i = mon.active_workspace;
        let (area, gap) = mon.slot_area(i);
        let ws = &mut mon.workspaces[i];
        let (from, to) = area.span(ws.axis());
        let previous = ws.clone();
        if ws.resize_column(&self.windows, (to - from, gap), delta_percent * 100) {
            return Ok(());
        }
        *ws = previous;
        let least = self.windows.get(&focused).and_then(|w| w.min_size);
        let (min_width, min_height) = least.unwrap_or_default();
        Err(ModelError::MinSizeRefused {
            window: focused,
            min_width,
            min_height,
        })
    }

    pub(super) fn fitted_slots(&self, index: usize) -> Vec<TilePlacement> {
        self.fitted_tiles(index, self.monitors[index].active_workspace)
    }

    /// Returns `(shown, slots)` for the active workspace on `index`, where `slots` adds back
    /// only each tile's exact pre-reservation tab height rather than guessing from post-emit size.
    pub(super) fn fitted_slots_with_tabs(
        &self,
        index: usize,
    ) -> (Vec<TilePlacement>, Vec<TilePlacement>) {
        let mon = &self.monitors[index];
        let ws_idx = mon.active_workspace;
        let ws = &mon.workspaces[ws_idx];
        let mut shown = Vec::with_capacity(ws.equal_tiles.len());
        let reserved = mon.emit_with_reserved(&self.windows, index, ws_idx, &mut shown);
        self.fit_native_minima(&mut shown, ws);
        let mut slots = shown.clone();
        for (slot, h) in slots.iter_mut().zip(reserved) {
            if h > 0 {
                slot.rect.y -= h;
                slot.rect.height += h;
            }
        }
        (shown, slots)
    }

    /// The places of all tiles on a workspace, with the space that their apps need.
    pub(super) fn fitted_tiles(&self, index: usize, i: usize) -> Vec<TilePlacement> {
        let mon = &self.monitors[index];
        let ws = &mon.workspaces[i];
        let mut tiles = Vec::with_capacity(ws.equal_tiles.len());
        mon.emit(&self.windows, index, i, &mut tiles);
        self.fit_native_minima(&mut tiles, ws);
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

    /// All windows of a workspace at their places. Those of a strip can lie beside the display.
    pub fn collect_all_places(&self, monitor: usize, workspace: u8, out: &mut Vec<TilePlacement>) {
        self.collect_workspace_placements(monitor, workspace, out);
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        let i = usize::from(workspace.saturating_sub(1));
        let is_strip = |ws: &&AuthoritativeWorkspace| ws.scrolls() && ws.fullscreen.is_none();
        if mon.workspaces.get(i).filter(is_strip).is_none() {
            return;
        }
        let tiles = self.fitted_tiles(monitor, i);
        let missing = |t: &&TilePlacement| !out.iter().any(|p| p.window == t.window);
        let missing: Vec<_> = tiles.iter().filter(missing).copied().collect();
        out.splice(0..0, missing);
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
        } else {
            self.append_tiles(m_idx, ws_idx, out);
        }

        for &fl_id in ws.floating.iter().filter(|&&id| ws.shows(id)) {
            if let Some(managed) = self.windows.get(&fl_id) {
                let rect = match managed.mode {
                    WindowMode::Floating { rect, .. } => rect,
                    WindowMode::NativeFullscreen { .. } => mon.spec.monitor_rect,
                    _ => continue,
                };
                out.push(TilePlacement {
                    window: fl_id,
                    monitor: m_idx,
                    workspace: ws_num,
                    rect,
                });
            }
        }
    }

    fn append_tiles(&self, m_idx: usize, ws_idx: usize, out: &mut Vec<TilePlacement>) {
        let mon = &self.monitors[m_idx];
        if mon.workspaces[ws_idx].scrolls() {
            self.append_strip((m_idx, ws_idx), out, |_| {});
            return;
        }
        for mut tile in self.fitted_tiles(m_idx, ws_idx) {
            if self.fills_screen(tile.window) {
                tile.rect = mon.spec.monitor_rect;
            }
            out.push(tile);
        }
    }

    /// Whether an app shows a video or something else on the whole display.
    pub(super) fn fills_screen(&self, window: WindowId) -> bool {
        let mode = self.windows.get(&window).map(|w| w.mode);
        matches!(mode, Some(WindowMode::NativeFullscreen { .. }))
    }
}

pub(super) fn grid_columns(count: usize) -> usize {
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

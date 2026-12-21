use super::*;

impl AuthoritativeWorkspace {
    pub(super) fn emit_tiles(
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

    pub(super) fn fitted_slots(&self, index: usize) -> Vec<TilePlacement> {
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

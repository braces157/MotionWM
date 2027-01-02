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
        if self.mode == LayoutMode::Monocle {
            if let Some(active) = self.monocle_active() {
                emit(active, usable);
            }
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
            LayoutMode::Grid => emit_grid(usable, gap, tiles, &mut emit),
            LayoutMode::VerticalGrid => {
                let rows = grid_columns(tiles.len());
                let cols = tiles.len().div_ceil(rows);
                partition(
                    usable,
                    gap,
                    SplitAxis::Horizontal,
                    cols,
                    |_| 1,
                    |col, area| {
                        let start = col * rows;
                        let col = &tiles[start..(start + rows).min(tiles.len())];
                        partition(
                            area,
                            gap,
                            SplitAxis::Vertical,
                            col.len(),
                            |i| col[i].weight,
                            |i, r| emit(col[i].id, r),
                        );
                    },
                );
            }
            LayoutMode::Tgmix => {
                if tiles.len() <= 3 {
                    emit_master_stack(
                        usable,
                        gap,
                        SplitAxis::Horizontal,
                        true,
                        self.main_ratio_bps,
                        self.master_count(),
                        tiles,
                        &mut emit,
                    );
                } else {
                    emit_grid(usable, gap, tiles, &mut emit);
                }
            }
            LayoutMode::CenterTile => {
                let m = self.master_count().min(tiles.len());
                let masters = &tiles[..m];
                let stack = &tiles[m..];
                if stack.is_empty() {
                    partition(
                        usable,
                        gap,
                        SplitAxis::Vertical,
                        masters.len(),
                        |i| masters[i].weight,
                        |i, r| emit(masters[i].id, r),
                    );
                } else if stack.len() == 1 {
                    let (main, right) =
                        split_rect(usable, SplitAxis::Horizontal, self.main_ratio_bps, gap);
                    partition(
                        main,
                        gap,
                        SplitAxis::Vertical,
                        masters.len(),
                        |i| masters[i].weight,
                        |i, r| emit(masters[i].id, r),
                    );
                    emit(stack[0].id, right);
                } else {
                    let (left_rect, center_rect, right_rect) =
                        center_tile_rects(usable, self.main_ratio_bps, gap);
                    let left_count = stack.len() / 2;
                    let left = &stack[..left_count];
                    let right = &stack[left_count..];
                    // Emit in `equal_tiles` slice order (masters, then left stack, then right
                    // stack) so slot indices stay aligned with `equal_tiles` for swap/drag.
                    partition(
                        center_rect,
                        gap,
                        SplitAxis::Vertical,
                        masters.len(),
                        |i| masters[i].weight,
                        |i, r| emit(masters[i].id, r),
                    );
                    partition(
                        left_rect,
                        gap,
                        SplitAxis::Vertical,
                        left.len(),
                        |i| left[i].weight,
                        |i, r| emit(left[i].id, r),
                    );
                    partition(
                        right_rect,
                        gap,
                        SplitAxis::Vertical,
                        right.len(),
                        |i| right[i].weight,
                        |i, r| emit(right[i].id, r),
                    );
                }
            }
            LayoutMode::Spiral => {
                let mut rem = usable;
                for (i, tile) in tiles.iter().enumerate().take(tiles.len() - 1) {
                    let ratio = if i == 0 {
                        self.main_ratio_bps
                    } else {
                        spiral_split_ratio_bps(tile.weight)
                    };
                    let (tile_rect, next_rem) = match i % 4 {
                        0 => split_rect(rem, SplitAxis::Horizontal, ratio, gap),
                        1 => split_rect(rem, SplitAxis::Vertical, ratio, gap),
                        2 => {
                            let (first, second) =
                                split_rect(rem, SplitAxis::Horizontal, 10_000 - ratio, gap);
                            (second, first)
                        }
                        _ => {
                            let (first, second) =
                                split_rect(rem, SplitAxis::Vertical, 10_000 - ratio, gap);
                            (second, first)
                        }
                    };
                    emit(tile.id, tile_rect);
                    rem = next_rem;
                }
                emit(tiles[tiles.len() - 1].id, rem);
            }
            mode if mode.is_deck() => {
                let m = self.master_count().min(tiles.len());
                if tiles.len() <= m {
                    partition(
                        usable,
                        gap,
                        axis.toggled(),
                        tiles.len(),
                        |i| tiles[i].weight,
                        |i, r| emit(tiles[i].id, r),
                    );
                } else {
                    let (main, deck) = split_rect(usable, axis, self.main_ratio_bps, gap);
                    partition(
                        main,
                        gap,
                        axis.toggled(),
                        m,
                        |i| tiles[i].weight,
                        |i, r| emit(tiles[i].id, r),
                    );
                    if let Some(active) = self.deck_active() {
                        emit(active, deck);
                    }
                }
            }
            mode => {
                let main_first = !matches!(
                    mode,
                    LayoutMode::RightMainVerticalStack | LayoutMode::BottomMainHorizontalStack
                );
                emit_master_stack(
                    usable,
                    gap,
                    axis,
                    main_first,
                    self.main_ratio_bps,
                    self.master_count(),
                    tiles,
                    &mut emit,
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
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        match self.windows.get(&focused).map(|w| w.mode) {
            Some(WindowMode::NativeFullscreen { .. } | WindowMode::Fullscreen { .. }) => {
                return Ok(());
            }
            Some(WindowMode::Floating { .. }) => {
                let mon = &self.monitors[m_idx];
                let usable_span = span_on_axis(mon.usable_rect, axis);
                if usable_span <= 0 {
                    return Ok(());
                }
                let mag = ((i64::from(usable_span) * i64::from(delta_percent.unsigned_abs()) + 50)
                    / 100)
                    .max(1) as i32;
                let delta_px = if delta_percent > 0 { mag } else { -mag };
                return self.resize_floating_px(focused, axis, delta_px);
            }
            _ => {}
        }
        if self.is_in_special_workspace(focused) {
            return Ok(());
        }
        self.resize_tiled_bps(m_idx, ws_idx, focused, axis, delta_percent * 100)
    }

    /// Resizes the focused window (tiled or floating) by its configured step amount.
    pub fn resize_step_focused(&mut self, axis: ResizeAxis, grow: bool) -> Result<(), ModelError> {
        let m_idx = self.focused_monitor;
        let ws_idx = self.monitors[m_idx].active_workspace;
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let mon = &self.monitors[m_idx];
        let dpi = mon.spec.dpi;
        match self.windows.get(&focused).map(|w| w.mode) {
            Some(WindowMode::NativeFullscreen { .. } | WindowMode::Fullscreen { .. }) => Ok(()),
            Some(WindowMode::Floating { .. }) => {
                let usable_span = span_on_axis(mon.usable_rect, axis);
                if usable_span <= 0 {
                    return Ok(());
                }
                let step = self.size_config.floating_resize_step;
                let mag = step.to_px(usable_span, dpi);
                let delta_px = if grow { mag } else { -mag };
                self.resize_floating_px(focused, axis, delta_px)
            }
            _ => {
                if self.is_in_special_workspace(focused) {
                    return Ok(());
                }
                let step = self.size_config.tiled_resize_step;
                let reference_span = self.tiled_reference_span(m_idx, ws_idx, focused, axis);
                let mag_bps = step.to_bps(reference_span, dpi);
                if mag_bps == 0 {
                    return Ok(());
                }
                let delta_bps = if grow { mag_bps } else { -mag_bps };
                self.resize_tiled_bps(m_idx, ws_idx, focused, axis, delta_bps)
            }
        }
    }

    /// Resizes the focused window (tiled or floating) by a DPI-scaled logical pixel delta.
    pub fn resize_px_focused(&mut self, axis: ResizeAxis, delta_px: i32) -> Result<(), ModelError> {
        if delta_px == 0 {
            return Ok(());
        }
        let m_idx = self.focused_monitor;
        let ws_idx = self.monitors[m_idx].active_workspace;
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let mon = &self.monitors[m_idx];
        let dpi = mon.spec.dpi;
        let phys_mag = crate::layout::scale_logical_px(delta_px.unsigned_abs(), dpi).max(1);
        let phys_delta = if delta_px > 0 { phys_mag } else { -phys_mag };
        match self.windows.get(&focused).map(|w| w.mode) {
            Some(WindowMode::NativeFullscreen { .. } | WindowMode::Fullscreen { .. }) => Ok(()),
            Some(WindowMode::Floating { .. }) => self.resize_floating_px(focused, axis, phys_delta),
            _ => {
                if self.is_in_special_workspace(focused) {
                    return Ok(());
                }
                let reference_span = self.tiled_reference_span(m_idx, ws_idx, focused, axis);
                if reference_span <= 0 {
                    return Ok(());
                }
                let mag_bps = ((i64::from(phys_mag) * 10_000 + i64::from(reference_span) / 2)
                    / i64::from(reference_span))
                .clamp(1, 10_000) as i32;
                let delta_bps = if delta_px > 0 { mag_bps } else { -mag_bps };
                self.resize_tiled_bps(m_idx, ws_idx, focused, axis, delta_bps)
            }
        }
    }

    /// Cycles the focused window (tiled or floating) to the next/previous size preset along `axis`.
    pub fn cycle_size_focused(
        &mut self,
        axis: ResizeAxis,
        reverse: bool,
    ) -> Result<(), ModelError> {
        let m_idx = self.focused_monitor;
        let ws_idx = self.monitors[m_idx].active_workspace;
        let focused = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        match self.windows.get(&focused).map(|w| w.mode) {
            Some(WindowMode::NativeFullscreen { .. } | WindowMode::Fullscreen { .. }) => Ok(()),
            Some(WindowMode::Floating { .. }) => self.cycle_floating_size(focused, axis, reverse),
            _ => {
                if self.is_in_special_workspace(focused) {
                    return Ok(());
                }
                self.cycle_tiled_size(m_idx, ws_idx, focused, axis, reverse)
            }
        }
    }

    fn tiled_reference_span(
        &self,
        m_idx: usize,
        ws_idx: usize,
        focused: WindowId,
        axis: ResizeAxis,
    ) -> i32 {
        let mon = &self.monitors[m_idx];
        let ws = &mon.workspaces[ws_idx];
        let (area, gap) = mon.slot_area(ws_idx);
        let split = split_for_resize_axis(axis);
        if ws.scrolls() && split == ws.axis() {
            let (from, to) = area.span(ws.axis());
            return (to - from + gap).max(0);
        }
        if ws.mode == LayoutMode::Dwindle
            && let Some(span) = ws.dwindle.ancestor_span(area, gap, focused, axis)
        {
            return span;
        }
        let span = span_on_axis(area, axis);
        let Some(index) = ws.index_of(focused) else {
            return span;
        };
        match tiled_resize_target(ws, index, axis) {
            Some(TiledResizeTarget::MainRatio) => {
                let gap_count: i32 = if ws.mode == LayoutMode::CenterTile
                    && ws.equal_tiles.len() >= ws.master_count() + 2
                {
                    2
                } else {
                    1
                };
                let effective_gap =
                    if gap > 0 && span > gap_count.saturating_mul(gap) + gap_count + 1 {
                        gap
                    } else {
                        0
                    };
                (span - gap_count.saturating_mul(effective_gap)).max(1)
            }
            Some(TiledResizeTarget::SpiralSplit { split_index, .. }) => {
                let rem = spiral_remaining_area(ws, area, gap, split_index);
                let rem_span = span_on_axis(rem, axis);
                let effective_gap = if gap > 0 && rem_span > gap + 2 {
                    gap
                } else {
                    0
                };
                (rem_span - effective_gap).max(1)
            }
            Some(TiledResizeTarget::Weights(range)) => {
                let n = range.len();
                let gap_count = (n.saturating_sub(1)) as i32;
                let effective_gap = if gap > 0 && span > gap_count.saturating_mul(gap) + n as i32 {
                    gap
                } else {
                    0
                };
                (span - gap_count.saturating_mul(effective_gap)).max(1)
            }
            _ => span,
        }
    }

    fn resize_tiled_bps(
        &mut self,
        m_idx: usize,
        ws_idx: usize,
        focused: WindowId,
        axis: ResizeAxis,
        delta_bps: i32,
    ) -> Result<(), ModelError> {
        if delta_bps == 0 {
            return Ok(());
        }
        let ws = &self.monitors[m_idx].workspaces[ws_idx];
        let Some(index) = ws.index_of(focused) else {
            return Ok(());
        };
        let split = split_for_resize_axis(axis);
        if ws.scrolls() && split == ws.axis() {
            return self.resize_focused_column_bps(focused, delta_bps);
        }
        let Some(target) = tiled_resize_target(ws, index, axis) else {
            return Ok(());
        };

        // Snapshot weights/dwindle before applying so minimum-size refusal can roll back cleanly.
        let prev_ws = self.monitors[m_idx].workspaces[ws_idx].clone();
        let mut previous = Vec::new();
        self.monitors[m_idx].emit(&self.windows, m_idx, ws_idx, &mut previous);

        let ws = &mut self.monitors[m_idx].workspaces[ws_idx];
        match target {
            TiledResizeTarget::Dwindle => {
                ws.dwindle.set_focus(focused)?;
                ws.dwindle.resize_bps(axis, delta_bps)?;
            }
            TiledResizeTarget::Weights(range) => {
                let offset = index - range.start;
                resize_weights_bps(&mut ws.equal_tiles[range], offset, delta_bps);
            }
            TiledResizeTarget::MainRatio => {
                let delta = if is_center_tile_side(ws, index) {
                    // Growing a side column by +delta in 3-column CenterTile takes 2*delta from center.
                    -2 * i64::from(delta_bps)
                } else {
                    let sign = if is_main_slot(ws, index) { 1 } else { -1 };
                    sign * i64::from(delta_bps)
                };
                ws.main_ratio_bps = (i64::from(ws.main_ratio_bps) + delta).clamp(
                    i64::from(MIN_SPLIT_RATIO_BPS),
                    i64::from(MAX_SPLIT_RATIO_BPS),
                ) as u16;
            }
            TiledResizeTarget::SpiralSplit {
                split_index,
                is_first_side,
            } => {
                let current_ratio = spiral_split_ratio_bps(ws.equal_tiles[split_index].weight);
                let sign = if is_first_side { 1 } else { -1 };
                let next_ratio = (i64::from(current_ratio) + sign * i64::from(delta_bps)).clamp(
                    i64::from(MIN_SPLIT_RATIO_BPS),
                    i64::from(MAX_SPLIT_RATIO_BPS),
                ) as u16;
                ws.equal_tiles[split_index].weight = spiral_weight_for_ratio_bps(next_ratio);
            }
        }

        self.enforce_min_size_rollback(m_idx, ws_idx, prev_ws, &previous)
    }

    fn cycle_floating_size(
        &mut self,
        window: WindowId,
        axis: ResizeAxis,
        reverse: bool,
    ) -> Result<(), ModelError> {
        let Some(managed) = self.windows.get(&window) else {
            return Ok(());
        };
        let monitor = managed.monitor;
        let min_size = managed.min_size;
        let WindowMode::Floating { rect, .. } = managed.mode else {
            return Ok(());
        };
        let mon = &self.monitors[monitor];
        let usable = mon.usable_rect;
        if usable.is_empty() {
            return Ok(());
        }
        let dpi = mon.spec.dpi;
        let (cur, usable_span, app_min, floor) =
            floating_axis_metrics(rect, usable, min_size, dpi, axis);
        let max_span = usable_span.max(cur).max(1);
        let min_span = app_min.max(floor).min(max_span).max(1);
        let presets = self
            .size_config
            .floating_resize_presets
            .as_deref()
            .unwrap_or(&DEFAULT_FLOATING_RESIZE_PRESETS);
        let resolved: Vec<i32> = presets
            .iter()
            .map(|p| p.to_px(usable_span, dpi).clamp(min_span, max_span))
            .collect();
        let Some(target) = next_preset_value(cur, &resolved, reverse, 0) else {
            return Ok(());
        };
        self.set_floating_span(window, axis, target)
    }

    fn cycle_tiled_size(
        &mut self,
        m_idx: usize,
        ws_idx: usize,
        focused: WindowId,
        axis: ResizeAxis,
        reverse: bool,
    ) -> Result<(), ModelError> {
        let mon = &self.monitors[m_idx];
        let dpi = mon.spec.dpi;
        let ws = &mon.workspaces[ws_idx];
        let Some(index) = ws.index_of(focused) else {
            return Ok(());
        };
        let split = split_for_resize_axis(axis);
        let reference_span = self.tiled_reference_span(m_idx, ws_idx, focused, axis);
        let resolve_bps = |list: &[SizeAmount], min_bps: i32, max_bps: i32| -> Vec<i32> {
            list.iter()
                .map(|p| p.to_bps(reference_span, dpi).clamp(min_bps, max_bps))
                .collect()
        };

        if ws.scrolls() && split == ws.axis() {
            let (area, gap) = mon.slot_area(ws_idx);
            let (from, to) = area.span(ws.axis());
            let space = (to - from).max(1);
            let (presets, tolerance): (Vec<i32>, u16) =
                match self.size_config.tiled_resize_presets.as_deref() {
                    Some(list) => (
                        list.iter()
                            .map(|p| match *p {
                                SizeAmount::Percent(bps) => i32::from(bps).clamp(1_000, 10_000),
                                SizeAmount::Pixels(px) => {
                                    let phys = crate::layout::scale_logical_px(px, dpi).max(1);
                                    strip::share_of(phys, space, gap).clamp(1_000, 10_000)
                                }
                            })
                            .collect(),
                        2,
                    ),
                    None => (
                        mon.options.widths().into_iter().map(i32::from).collect(),
                        50,
                    ),
                };
            let prev_ws = self.monitors[m_idx].workspaces[ws_idx].clone();
            let mut previous = Vec::new();
            self.monitors[m_idx].emit(&self.windows, m_idx, ws_idx, &mut previous);
            let widths_u16: Vec<u16> = {
                let mut sorted = presets;
                sorted.sort_unstable();
                sorted.dedup();
                sorted.into_iter().map(|v| v as u16).collect()
            };
            let ws = &mut self.monitors[m_idx].workspaces[ws_idx];
            let before = ws.focused_window.and_then(|id| ws.column_width_of(id));
            ws.cycle_column_width(&widths_u16, reverse, tolerance);
            let result = self.enforce_min_size_rollback(m_idx, ws_idx, prev_ws, &previous);
            if result.is_ok() {
                let ws = &self.monitors[m_idx].workspaces[ws_idx];
                let after = ws.focused_window.and_then(|id| ws.column_width_of(id));
                if after != before {
                    ws.sync_focused_column_width(&mut self.windows);
                }
            }
            return result;
        }

        let Some(target) = tiled_resize_target(ws, index, axis) else {
            return Ok(());
        };
        let presets = self
            .size_config
            .tiled_resize_presets
            .as_deref()
            .unwrap_or(&DEFAULT_TILED_RESIZE_PRESETS);

        let prev_ws = self.monitors[m_idx].workspaces[ws_idx].clone();
        let mut previous = Vec::new();
        self.monitors[m_idx].emit(&self.windows, m_idx, ws_idx, &mut previous);

        let ws = &mut self.monitors[m_idx].workspaces[ws_idx];
        match target {
            TiledResizeTarget::Dwindle => {
                let Some(current) = ws.dwindle.ancestor_share_bps(focused, axis) else {
                    return Ok(());
                };
                let resolved = resolve_bps(
                    presets,
                    i32::from(MIN_SPLIT_RATIO_BPS),
                    i32::from(MAX_SPLIT_RATIO_BPS),
                );
                let Some(next) = next_preset_value(i32::from(current), &resolved, reverse, 2)
                else {
                    return Ok(());
                };
                ws.dwindle.set_focus(focused)?;
                ws.dwindle.resize_bps(axis, next - i32::from(current))?;
            }
            TiledResizeTarget::MainRatio => {
                if is_center_tile_side(ws, index) {
                    let current_side = (10_000i32 - i32::from(ws.main_ratio_bps)) / 2;
                    let min_side = (10_000 - i32::from(MAX_SPLIT_RATIO_BPS)) / 2;
                    let max_side = (10_000 - i32::from(MIN_SPLIT_RATIO_BPS)) / 2;
                    let resolved = resolve_bps(presets, min_side, max_side);
                    let Some(next_side) = next_preset_value(current_side, &resolved, reverse, 2)
                    else {
                        return Ok(());
                    };
                    ws.main_ratio_bps = (10_000 - 2 * next_side).clamp(
                        i32::from(MIN_SPLIT_RATIO_BPS),
                        i32::from(MAX_SPLIT_RATIO_BPS),
                    ) as u16;
                } else {
                    let in_main = is_main_slot(ws, index);
                    let current = if in_main {
                        ws.main_ratio_bps
                    } else {
                        10_000u16.saturating_sub(ws.main_ratio_bps)
                    };
                    let resolved = resolve_bps(
                        presets,
                        i32::from(MIN_SPLIT_RATIO_BPS),
                        i32::from(MAX_SPLIT_RATIO_BPS),
                    );
                    let Some(next) = next_preset_value(i32::from(current), &resolved, reverse, 2)
                    else {
                        return Ok(());
                    };
                    let ratio = if in_main { next } else { 10_000 - next };
                    ws.main_ratio_bps = ratio.clamp(
                        i32::from(MIN_SPLIT_RATIO_BPS),
                        i32::from(MAX_SPLIT_RATIO_BPS),
                    ) as u16;
                }
            }
            TiledResizeTarget::SpiralSplit {
                split_index,
                is_first_side,
            } => {
                let ratio = spiral_split_ratio_bps(ws.equal_tiles[split_index].weight);
                let current = if is_first_side {
                    ratio
                } else {
                    10_000u16.saturating_sub(ratio)
                };
                let resolved = resolve_bps(
                    presets,
                    i32::from(MIN_SPLIT_RATIO_BPS),
                    i32::from(MAX_SPLIT_RATIO_BPS),
                );
                let Some(next) = next_preset_value(i32::from(current), &resolved, reverse, 2)
                else {
                    return Ok(());
                };
                let next_ratio = if is_first_side { next } else { 10_000 - next }.clamp(
                    i32::from(MIN_SPLIT_RATIO_BPS),
                    i32::from(MAX_SPLIT_RATIO_BPS),
                ) as u16;
                ws.equal_tiles[split_index].weight = spiral_weight_for_ratio_bps(next_ratio);
            }
            TiledResizeTarget::Weights(range) => {
                let offset = index - range.start;
                let tiles = &mut ws.equal_tiles[range];
                let total: i64 = tiles.iter().map(|t| i64::from(t.weight)).sum();
                if total <= 0 {
                    return Ok(());
                }
                let min_weight = i64::from(MIN_TILE_WEIGHT);
                let siblings = (tiles.len() - 1) as i64;
                let max_weight = (total - siblings * min_weight).max(min_weight);
                let current_weight = i64::from(tiles[offset].weight);
                let resolved_weights: Vec<i32> = presets
                    .iter()
                    .map(|p| {
                        let bps = p.to_bps(reference_span, dpi).clamp(1, 10_000);
                        ((total * i64::from(bps) + 5_000) / 10_000).clamp(min_weight, max_weight)
                            as i32
                    })
                    .collect();
                let Some(next_weight) =
                    next_preset_value(current_weight as i32, &resolved_weights, reverse, 0)
                else {
                    return Ok(());
                };
                apply_focused_weight(
                    tiles,
                    offset,
                    total,
                    current_weight,
                    i64::from(next_weight),
                    min_weight,
                    siblings,
                );
            }
        }

        self.enforce_min_size_rollback(m_idx, ws_idx, prev_ws, &previous)
    }

    fn enforce_min_size_rollback(
        &mut self,
        m_idx: usize,
        ws_idx: usize,
        prev_ws: AuthoritativeWorkspace,
        previous: &[TilePlacement],
    ) -> Result<(), ModelError> {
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

    /// Resizes a floating window around its center by `delta_px` physical pixels,
    /// clamping to minimum/maximum dimensions and keeping the window inside the display work area.
    fn resize_floating_px(
        &mut self,
        window: WindowId,
        axis: ResizeAxis,
        delta_px: i32,
    ) -> Result<(), ModelError> {
        if delta_px == 0 {
            return Ok(());
        }
        let Some(managed) = self.windows.get(&window) else {
            return Ok(());
        };
        let monitor = managed.monitor;
        let min_size = managed.min_size;
        let WindowMode::Floating { rect, .. } = managed.mode else {
            return Ok(());
        };
        let mon = &self.monitors[monitor];
        let usable = mon.usable_rect;
        if usable.is_empty() {
            return Ok(());
        }
        let dpi = mon.spec.dpi;
        let (cur, usable_span, app_min, floor) =
            floating_axis_metrics(rect, usable, min_size, dpi, axis);
        let max_span = usable_span.max(cur);
        let next = if delta_px > 0 {
            let grow_min = app_min.min(max_span).max(1);
            (i64::from(cur) + i64::from(delta_px)).clamp(i64::from(grow_min), i64::from(max_span))
                as i32
        } else {
            let min_span = app_min.max(floor).min(cur).max(1);
            (i64::from(cur) + i64::from(delta_px)).clamp(i64::from(min_span), i64::from(max_span))
                as i32
        };
        self.set_floating_span(window, axis, next)
    }

    fn set_floating_span(
        &mut self,
        window: WindowId,
        axis: ResizeAxis,
        next: i32,
    ) -> Result<(), ModelError> {
        let Some(managed) = self.windows.get_mut(&window) else {
            return Ok(());
        };
        let monitor = managed.monitor;
        let WindowMode::Floating { rect, centered, .. } = &mut managed.mode else {
            return Ok(());
        };
        let usable = self.monitors[monitor].usable_rect;
        let (pos, cur, usable_start, usable_span) = match axis {
            ResizeAxis::Width => (rect.x, rect.width, usable.x, usable.width),
            ResizeAxis::Height => (rect.y, rect.height, usable.y, usable.height),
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

    /// Gives the focused column of a strip another width in basis points.
    fn resize_focused_column_bps(
        &mut self,
        focused: WindowId,
        delta_bps: i32,
    ) -> Result<(), ModelError> {
        let mon = &mut self.monitors[self.focused_monitor];
        let i = mon.active_workspace;
        let (area, gap) = mon.slot_area(i);
        let ws = &mut mon.workspaces[i];
        let (from, to) = area.span(ws.axis());
        let previous = ws.clone();
        let before = ws.focused_window.and_then(|id| ws.column_width_of(id));
        if ws.resize_column(&self.windows, (to - from, gap), delta_bps) {
            let after = ws.focused_window.and_then(|id| ws.column_width_of(id));
            if after != before {
                ws.sync_focused_column_width(&mut self.windows);
            }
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
            self.append_workspace_placements_from(monitor, ws_idx, false, out);
        }
    }

    /// All windows of a workspace at their places. Those of a strip can lie beside the display.
    /// In `style = "tags"`, renders each tag's own canonical layout (even while a multi-tag view
    /// is active on `primary_tag`).
    pub fn collect_all_places(&self, monitor: usize, workspace: u8, out: &mut Vec<TilePlacement>) {
        out.clear();
        let Ok(ws_idx) = ws_index(workspace) else {
            return;
        };
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        let Some(ws) = mon.canonical_workspace(ws_idx) else {
            return;
        };
        let use_canonical = mon.is_tag_mode();
        self.append_workspace_placements_from(monitor, ws_idx, use_canonical, out);
        if !ws.scrolls() || ws.fullscreen.is_some() {
            return;
        }
        let tiles = self.fitted_tiles_for_ws(monitor, ws_idx, ws);
        let missing = |t: &&TilePlacement| !out.iter().any(|p| p.window == t.window);
        let missing: Vec<_> = tiles.iter().filter(missing).copied().collect();
        out.splice(0..0, missing);
    }

    fn fitted_tiles_for_ws(
        &self,
        index: usize,
        i: usize,
        ws: &AuthoritativeWorkspace,
    ) -> Vec<TilePlacement> {
        let mon = &self.monitors[index];
        let (area, gap) = mon.slot_area_for(i, ws);
        let mut tiles = Vec::with_capacity(ws.equal_tiles.len());
        ws.emit_tiles(&self.windows, (index, i), area, gap, &mut tiles);
        if mon.has_tab_bars(ws) {
            for tile in &mut tiles {
                let h = mon.reserved_tab_height(ws, tile);
                tile.rect.y += h;
                tile.rect.height -= h;
            }
        }
        self.fit_native_minima(&mut tiles, ws);
        tiles
    }

    pub fn collect_visible_placements(&self, out: &mut Vec<TilePlacement>) {
        out.clear();
        for (m_idx, mon) in self.monitors.iter().enumerate() {
            self.append_workspace_placements_from(m_idx, mon.active_workspace, false, out);
            self.append_special_placements(m_idx, out);
        }
    }

    fn append_workspace_placements_from(
        &self,
        m_idx: usize,
        ws_idx: usize,
        canonical: bool,
        out: &mut Vec<TilePlacement>,
    ) {
        let mon = &self.monitors[m_idx];
        let ws_num = (ws_idx + 1) as u8;
        let Some(ws) = (if canonical {
            mon.canonical_workspace(ws_idx)
        } else {
            mon.workspaces.get(ws_idx)
        }) else {
            return;
        };

        if let Some(fs_id) = ws.fullscreen {
            let rect = if matches!(
                self.windows.get(&fs_id).map(|w| w.mode),
                Some(WindowMode::Fullscreen { to_edges: true, .. })
            ) {
                mon.spec.work_rect
            } else {
                mon.spec.monitor_rect
            };
            out.push(TilePlacement {
                window: fs_id,
                monitor: m_idx,
                workspace: ws_num,
                rect,
            });
        } else if canonical
            && mon.tag_state.as_ref().is_some_and(|ts| {
                ts.saved_primary
                    .as_ref()
                    .is_some_and(|(idx, _)| *idx == ws_idx)
            })
        {
            for mut tile in self.fitted_tiles_for_ws(m_idx, ws_idx, ws) {
                if self.fills_screen(tile.window) {
                    tile.rect = mon.spec.monitor_rect;
                }
                out.push(tile);
            }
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

fn emit_grid(usable: Rect, gap: i32, tiles: &[EqualTile], emit: &mut impl FnMut(WindowId, Rect)) {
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

#[allow(clippy::too_many_arguments)]
fn emit_master_stack(
    usable: Rect,
    gap: i32,
    axis: SplitAxis,
    main_first: bool,
    main_ratio_bps: u16,
    master_count: usize,
    tiles: &[EqualTile],
    emit: &mut impl FnMut(WindowId, Rect),
) {
    let m = master_count.min(tiles.len());
    if tiles.len() <= m {
        partition(
            usable,
            gap,
            axis.toggled(),
            tiles.len(),
            |i| tiles[i].weight,
            |i, r| emit(tiles[i].id, r),
        );
        return;
    }
    let (main, stack) = if main_first {
        split_rect(usable, axis, main_ratio_bps, gap)
    } else {
        let (stack, main) = split_rect(usable, axis, 10_000 - main_ratio_bps, gap);
        (main, stack)
    };
    partition(
        main,
        gap,
        axis.toggled(),
        m,
        |i| tiles[i].weight,
        |i, r| emit(tiles[i].id, r),
    );
    let rest = &tiles[m..];
    partition(
        stack,
        gap,
        axis.toggled(),
        rest.len(),
        |i| rest[i].weight,
        |i, r| emit(rest[i].id, r),
    );
}

pub(super) fn center_tile_rects(usable: Rect, ratio_bps: u16, gap: i32) -> (Rect, Rect, Rect) {
    let effective_gap = if gap > 0 && usable.width > gap.saturating_mul(2).saturating_add(3) {
        gap
    } else {
        0
    };
    let total_avail = (usable.width - 2 * effective_gap).max(0);
    if total_avail < 3 {
        let cw = total_avail.min(1);
        let rw = (total_avail - cw).min(1);
        let lw = total_avail - cw - rw;
        return (
            Rect::new(usable.x, usable.y, lw, usable.height),
            Rect::new(usable.x.saturating_add(lw), usable.y, cw, usable.height),
            Rect::new(
                usable.x.saturating_add(lw + cw),
                usable.y,
                rw,
                usable.height,
            ),
        );
    }
    let center_w = ((i64::from(total_avail) * i64::from(ratio_bps) + 5_000) / 10_000)
        .clamp(1, i64::from(total_avail - 2)) as i32;
    let rem = total_avail - center_w;
    let left_w = rem / 2;
    let right_w = rem - left_w;
    let left_rect = Rect::new(usable.x, usable.y, left_w, usable.height);
    let center_x = usable
        .x
        .saturating_add(left_w)
        .saturating_add(effective_gap);
    let center_rect = Rect::new(center_x, usable.y, center_w, usable.height);
    let right_x = center_x
        .saturating_add(center_w)
        .saturating_add(effective_gap);
    let right_rect = Rect::new(right_x, usable.y, right_w, usable.height);
    (left_rect, center_rect, right_rect)
}

pub(super) fn center_tile_group(
    count: usize,
    master_count: usize,
    index: usize,
) -> std::ops::Range<usize> {
    let m = master_count.min(count);
    if index < m {
        0..m
    } else {
        let stack_len = count - m;
        if stack_len == 1 {
            m..count
        } else {
            let left_count = stack_len / 2;
            let split = m + left_count;
            if index < split {
                m..split
            } else {
                split..count
            }
        }
    }
}

fn is_main_slot(ws: &AuthoritativeWorkspace, index: usize) -> bool {
    if ws.mode == LayoutMode::Spiral {
        index == 0
    } else {
        index < ws.master_count().min(ws.equal_tiles.len())
    }
}

fn is_center_tile_side(ws: &AuthoritativeWorkspace, index: usize) -> bool {
    ws.mode == LayoutMode::CenterTile
        && ws.equal_tiles.len() >= ws.master_count() + 2
        && !is_main_slot(ws, index)
}

fn spiral_split_ratio_bps(weight: u32) -> u16 {
    ((u64::from(weight) * 10_000) / (u64::from(weight) + u64::from(DEFAULT_TILE_WEIGHT))).clamp(
        u64::from(MIN_SPLIT_RATIO_BPS),
        u64::from(MAX_SPLIT_RATIO_BPS),
    ) as u16
}

fn spiral_weight_for_ratio_bps(ratio_bps: u16) -> u32 {
    let r = u64::from(ratio_bps.clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS));
    let denom = 10_000 - r;
    let w = (u64::from(DEFAULT_TILE_WEIGHT) * r + denom / 2) / denom;
    (w as u32).max(MIN_TILE_WEIGHT)
}

fn spiral_remaining_area(
    ws: &AuthoritativeWorkspace,
    usable: Rect,
    gap: i32,
    split_index: usize,
) -> Rect {
    let mut rem = usable;
    let limit = split_index.min(ws.equal_tiles.len().saturating_sub(1));
    for i in 0..limit {
        let ratio = if i == 0 {
            ws.main_ratio_bps
        } else {
            spiral_split_ratio_bps(ws.equal_tiles[i].weight)
        };
        let (_, next_rem) = match i % 4 {
            0 => split_rect(rem, SplitAxis::Horizontal, ratio, gap),
            1 => split_rect(rem, SplitAxis::Vertical, ratio, gap),
            2 => {
                let (first, second) = split_rect(rem, SplitAxis::Horizontal, 10_000 - ratio, gap);
                (second, first)
            }
            _ => {
                let (first, second) = split_rect(rem, SplitAxis::Vertical, 10_000 - ratio, gap);
                (second, first)
            }
        };
        rem = next_rem;
    }
    rem
}

enum TiledResizeTarget {
    Dwindle,
    MainRatio,
    SpiralSplit {
        split_index: usize,
        is_first_side: bool,
    },
    Weights(std::ops::Range<usize>),
}

const fn split_for_resize_axis(axis: ResizeAxis) -> SplitAxis {
    match axis {
        ResizeAxis::Width => SplitAxis::Horizontal,
        ResizeAxis::Height => SplitAxis::Vertical,
    }
}

const fn span_on_axis(rect: Rect, axis: ResizeAxis) -> i32 {
    match axis {
        ResizeAxis::Width => rect.width,
        ResizeAxis::Height => rect.height,
    }
}

fn floating_axis_metrics(
    rect: Rect,
    usable: Rect,
    min_size: Option<(i32, i32)>,
    dpi: u32,
    axis: ResizeAxis,
) -> (i32, i32, i32, i32) {
    match axis {
        ResizeAxis::Width => (
            rect.width,
            usable.width,
            min_size.map_or(0, |(w, _)| w),
            crate::layout::scale_logical_px(120, dpi).max(1),
        ),
        ResizeAxis::Height => (
            rect.height,
            usable.height,
            min_size.map_or(0, |(_, h)| h),
            crate::layout::scale_logical_px(80, dpi).max(1),
        ),
    }
}

fn tiled_resize_target(
    ws: &AuthoritativeWorkspace,
    index: usize,
    axis: ResizeAxis,
) -> Option<TiledResizeTarget> {
    if ws.equal_tiles.len() < 2 {
        return None;
    }
    let split = split_for_resize_axis(axis);
    let count = ws.equal_tiles.len();
    let target = match ws.mode {
        LayoutMode::Dwindle => TiledResizeTarget::Dwindle,
        LayoutMode::EqualColumns | LayoutMode::Rows if split == ws.mode.axis() => {
            TiledResizeTarget::Weights(0..count)
        }
        LayoutMode::Scrolling => TiledResizeTarget::Weights(ws.column_of(index)),
        LayoutMode::Grid if axis == ResizeAxis::Width => {
            let cols = grid_columns(count);
            let start = index / cols * cols;
            TiledResizeTarget::Weights(start..(start + cols).min(count))
        }
        LayoutMode::VerticalGrid if axis == ResizeAxis::Height => {
            let rows = grid_columns(count);
            let start = index / rows * rows;
            TiledResizeTarget::Weights(start..(start + rows).min(count))
        }
        LayoutMode::Tgmix if count >= 4 => {
            if axis == ResizeAxis::Width {
                let cols = grid_columns(count);
                let start = index / cols * cols;
                TiledResizeTarget::Weights(start..(start + cols).min(count))
            } else {
                return None;
            }
        }
        LayoutMode::CenterTile => {
            let m = ws.master_count().min(count);
            match axis {
                ResizeAxis::Width if count > m => TiledResizeTarget::MainRatio,
                ResizeAxis::Height => {
                    TiledResizeTarget::Weights(center_tile_group(count, m, index))
                }
                _ => return None,
            }
        }
        LayoutMode::Spiral => {
            if index == 0 || count == 2 {
                if axis == ResizeAxis::Width {
                    TiledResizeTarget::MainRatio
                } else {
                    return None;
                }
            } else if index < count - 1 {
                let own_axis = if index % 2 == 0 {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                };
                if split == own_axis {
                    TiledResizeTarget::SpiralSplit {
                        split_index: index,
                        is_first_side: true,
                    }
                } else if index == 1 && split == SplitAxis::Horizontal {
                    TiledResizeTarget::MainRatio
                } else {
                    return None;
                }
            } else {
                let parent_axis = if (index - 1) % 2 == 0 {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                };
                if split == parent_axis {
                    TiledResizeTarget::SpiralSplit {
                        split_index: index - 1,
                        is_first_side: false,
                    }
                } else {
                    return None;
                }
            }
        }
        LayoutMode::EqualColumns
        | LayoutMode::Rows
        | LayoutMode::Grid
        | LayoutMode::VerticalGrid
        | LayoutMode::Monocle => {
            return None;
        }
        mode if mode.is_deck() => {
            let m = ws.master_count().min(count);
            if count <= m {
                if split == mode.axis().toggled() {
                    TiledResizeTarget::Weights(0..count)
                } else {
                    return None;
                }
            } else if split == mode.axis() {
                TiledResizeTarget::MainRatio
            } else if index < m {
                TiledResizeTarget::Weights(0..m)
            } else {
                return None;
            }
        }
        mode => {
            let m = ws.master_count().min(count);
            if count <= m {
                if split == mode.axis().toggled() {
                    TiledResizeTarget::Weights(0..count)
                } else {
                    return None;
                }
            } else if split == mode.axis() {
                TiledResizeTarget::MainRatio
            } else if index < m {
                TiledResizeTarget::Weights(0..m)
            } else {
                TiledResizeTarget::Weights(m..count)
            }
        }
    };
    if let TiledResizeTarget::Weights(range) = &target
        && (range.len() < 2 || !range.contains(&index))
    {
        return None;
    }
    Some(target)
}

fn next_preset_value(current: i32, presets: &[i32], reverse: bool, tolerance: i32) -> Option<i32> {
    if presets.is_empty() {
        return None;
    }
    let mut sorted = presets.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let tol = tolerance.unsigned_abs();
    let others: Vec<i32> = sorted
        .iter()
        .copied()
        .filter(|&v| v.abs_diff(current) > tol)
        .collect();
    if others.is_empty() {
        return None;
    }
    if reverse {
        others
            .iter()
            .rev()
            .find(|&&v| v < current)
            .or_else(|| others.last())
            .copied()
    } else {
        others
            .iter()
            .find(|&&v| v > current)
            .or_else(|| others.first())
            .copied()
    }
}

fn resize_weights_bps(tiles: &mut [EqualTile], focused: usize, delta_bps: i32) {
    if tiles.len() < 2 {
        return;
    }
    let total: i64 = tiles.iter().map(|t| i64::from(t.weight)).sum();
    let min = i64::from(MIN_TILE_WEIGHT);
    let siblings = (tiles.len() - 1) as i64;
    let current = i64::from(tiles[focused].weight);
    let desired =
        (current + total * i64::from(delta_bps) / 10_000).clamp(min, total - siblings * min);
    apply_focused_weight(tiles, focused, total, current, desired, min, siblings);
}

fn apply_focused_weight(
    tiles: &mut [EqualTile],
    focused: usize,
    total: i64,
    current: i64,
    desired: i64,
    min: i64,
    siblings: i64,
) {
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

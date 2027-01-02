//! Moves the line between two tiles to where the user drags it. The other lines stay in
//! place, except behind the neighbors in a dwindle layout, which share what they get or lose.

use super::*;
use crate::layout::dwindle::ratio_at;
use crate::layout::scale_logical_px;

/// No tile gets smaller than this. The buttons of its title bar have to fit in.
const SMALLEST_TILE_LOGICAL_PX: u32 = 140;

impl AuthoritativeWorkspace {
    /// Puts the line at one side of a tile somewhere else. False if there is none, or no
    /// space for that. `slots` are the places of all tiles so far.
    fn put_line(
        &mut self,
        windows: &Windows,
        line: (WindowId, Direction, i32),
        area: Rect,
        gap: i32,
        slots: &[TilePlacement],
    ) -> bool {
        let (window, side, to) = line;
        let (axis, at_end) = side.along();
        let count = self.equal_tiles.len();
        let Some(index) = self.index_of(window) else {
            return false;
        };
        let m = self.master_count().min(count);
        let row = match self.mode {
            LayoutMode::Dwindle => return self.dwindle.put_line(line, area, gap),
            LayoutMode::Scrolling if axis == self.axis() => {
                return self.drag_column(windows, area.span(axis), gap, (index, at_end), to);
            }
            LayoutMode::Scrolling => self.column_of(index),
            LayoutMode::EqualColumns | LayoutMode::Rows if axis == self.mode.axis() => 0..count,
            LayoutMode::Grid if axis == SplitAxis::Horizontal => {
                let columns = geometry::grid_columns(count);
                let start = index / columns * columns;
                start..(start + columns).min(count)
            }
            LayoutMode::VerticalGrid if axis == SplitAxis::Vertical => {
                let rows = geometry::grid_columns(count);
                let start = index / rows * rows;
                start..(start + rows).min(count)
            }
            LayoutMode::Tgmix if count >= 4 => {
                if axis == SplitAxis::Horizontal {
                    let columns = geometry::grid_columns(count);
                    let start = index / columns * columns;
                    start..(start + columns).min(count)
                } else {
                    return false;
                }
            }
            LayoutMode::Spiral => {
                if count >= 2 && axis == SplitAxis::Horizontal {
                    if index == 0 && at_end {
                        self.main_ratio_bps = ratio_at(
                            area,
                            SplitAxis::Horizontal,
                            self.main_ratio_bps,
                            gap,
                            (true, to),
                        );
                        return true;
                    }
                    if count == 2 && index == 1 && !at_end {
                        self.main_ratio_bps = ratio_at(
                            area,
                            SplitAxis::Horizontal,
                            self.main_ratio_bps,
                            gap,
                            (false, to),
                        );
                        return true;
                    }
                }
                return false;
            }
            LayoutMode::CenterTile => {
                if count <= m {
                    if axis == SplitAxis::Vertical {
                        0..count
                    } else {
                        return false;
                    }
                } else if axis == SplitAxis::Vertical {
                    geometry::center_tile_group(count, m, index)
                } else if count == m + 1 {
                    if (index < m && at_end) || (index == m && !at_end) {
                        self.main_ratio_bps = ratio_at(
                            area,
                            SplitAxis::Horizontal,
                            self.main_ratio_bps,
                            gap,
                            (index < m, to),
                        );
                        return true;
                    }
                    return false;
                } else {
                    let effective_gap =
                        if gap > 0 && area.width > gap.saturating_mul(2).saturating_add(3) {
                            gap
                        } else {
                            0
                        };
                    let total_avail = area.width - 2 * effective_gap;
                    if total_avail < 3 {
                        return false;
                    }
                    let split = m + (count - m) / 2;
                    let new_side_w = if index >= m && index < split && at_end {
                        i64::from(to) - i64::from(area.x)
                    } else if index < m && !at_end {
                        i64::from(to) - i64::from(effective_gap) - i64::from(area.x)
                    } else if index < m && at_end {
                        i64::from(area.right()) - (i64::from(to) + i64::from(effective_gap))
                    } else if index >= split && !at_end {
                        i64::from(area.right()) - i64::from(to)
                    } else {
                        return false;
                    };
                    let total_avail_i64 = i64::from(total_avail);
                    let new_center_w =
                        (total_avail_i64 - 2 * new_side_w).clamp(1, total_avail_i64 - 2);
                    let bps = (new_center_w * 10_000 + total_avail_i64 / 2) / total_avail_i64;
                    self.main_ratio_bps =
                        (bps as u16).clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS);
                    return true;
                }
            }
            LayoutMode::EqualColumns
            | LayoutMode::Rows
            | LayoutMode::Grid
            | LayoutMode::VerticalGrid
            | LayoutMode::Monocle => return false,
            mode if mode.is_deck() => {
                let mode_axis = mode.axis();
                if count <= m {
                    if axis == mode_axis.toggled() {
                        0..count
                    } else {
                        return false;
                    }
                } else if axis == mode_axis {
                    if at_end != (index < m) {
                        return false;
                    }
                    self.main_ratio_bps =
                        ratio_at(area, axis, self.main_ratio_bps, gap, (at_end, to));
                    return true;
                } else if index < m {
                    0..m
                } else {
                    return false;
                }
            }
            // Master-stack layouts and Tgmix with <= 3 windows.
            mode => {
                let mode_axis = mode.axis();
                if count <= m {
                    if axis == mode_axis.toggled() {
                        0..count
                    } else {
                        return false;
                    }
                } else if axis == mode_axis {
                    let main_first = !matches!(
                        mode,
                        LayoutMode::RightMainVerticalStack | LayoutMode::BottomMainHorizontalStack
                    );
                    if at_end != ((index < m) == main_first) {
                        return false;
                    }
                    let turn = |bps: u16| if main_first { bps } else { 10_000 - bps };
                    let ratio = ratio_at(area, axis, turn(self.main_ratio_bps), gap, (at_end, to));
                    self.main_ratio_bps = turn(ratio);
                    return true;
                } else if index < m {
                    0..m
                } else {
                    m..count
                }
            }
        };
        let first = index.checked_sub(usize::from(!at_end));
        let Some(first) = first.filter(|i| row.contains(i) && row.contains(&(i + 1))) else {
            return false;
        };
        let slot = |id| slots.iter().find(|s| s.window == id).map(|s| s.rect);
        let tiles = &mut self.equal_tiles[row.clone()];
        let sizes = tiles.iter().map(|t| {
            let (start, end) = slot(t.id)?.span(axis);
            Some(end - start)
        });
        let (Some(mut sizes), Some(now)) = (sizes.collect::<Option<Vec<_>>>(), slot(window)) else {
            return false;
        };
        let moved = to - now.edge(side);
        sizes[first - row.start] += moved;
        sizes[first + 1 - row.start] -= moved;
        if sizes.iter().any(|&size| size <= 0) {
            return false;
        }
        // Everybody gets the share that they have on screen. If an app needs more space than
        // its weight gives it, that is another one.
        let space: u64 = sizes.iter().map(|&size| size as u64).sum();
        let total: u64 = tiles.iter().map(|t| u64::from(t.weight)).sum();
        for (tile, size) in tiles.iter_mut().zip(sizes) {
            let weight = (size as u64 * total + space / 2) / space;
            tile.weight = (weight as u32).max(MIN_TILE_WEIGHT);
        }
        true
    }
}

/// A line between tiles that is at one side of a tile.
struct Line {
    monitor: usize,
    /// Where it is.
    at: i32,
    /// What lies between it and the window: the tabs of a group.
    tabs: i32,
    /// The tiles on this display, without and with their tabs.
    shown: Vec<TilePlacement>,
    slots: Vec<TilePlacement>,
}

impl WorkspaceModel {
    /// Whether the user can move this side of a tile. At the edge of the display, or beside a
    /// row of the grid, there is nothing to move.
    pub fn has_line(&self, window: WindowId, side: Direction) -> bool {
        let Some(line) = self.line_at(window, side) else {
            return false;
        };
        let place = (window, side, line.at);
        self.clone()
            .try_line(line.monitor, place, &line.slots, &line.shown)
    }

    fn line_at(&self, window: WindowId, side: Direction) -> Option<Line> {
        let tile = self
            .window(window)
            .filter(|w| w.mode == WindowMode::Tiling)?;
        let (monitor, ws) = (tile.monitor, usize::from(tile.workspace - 1));
        let mon = &self.monitors[monitor];
        if mon.active_workspace != ws || mon.workspaces[ws].fullscreen.is_some() {
            return None;
        }
        let (shown, slots) = self.fitted_slots_with_tabs(monitor);
        let place = |tiles: &[TilePlacement]| {
            let tile = tiles.iter().find(|t| t.window == window)?;
            Some(tile.rect.edge(side))
        };
        let (at, seen) = (place(&slots)?, place(&shown)?);
        Some(Line {
            monitor,
            at,
            tabs: at - seen,
            shown,
            slots,
        })
    }

    /// Moves one side of a tile together with its neighbors there. It stops where one of the
    /// windows would get too small.
    pub fn drag_edge(&mut self, window: WindowId, side: Direction, to: i32) {
        let Some(line) = self.line_at(window, side) else {
            return;
        };
        let mon = &self.monitors[line.monitor];
        let ws_idx = mon.active_workspace;
        let (start, end) = mon.slot_area(ws_idx).0.span(side.along().0);
        let to = (to + line.tabs).clamp(start, end);
        let before_widths: Vec<(WindowId, ColumnWidth)> = {
            let ws = &mon.workspaces[ws_idx];
            if ws.scrolls() {
                ws.columns()
                    .into_iter()
                    .map(|col| {
                        let head = ws.equal_tiles[col.start];
                        (head.id, head.width)
                    })
                    .collect()
            } else {
                Vec::new()
            }
        };
        let mut reaches = |to| {
            let place = (window, side, to);
            self.try_line(line.monitor, place, &line.slots, &line.shown)
        };
        if !reaches(line.at) {
            return;
        }
        if !reaches(to) {
            let (mut good, mut bad) = (line.at, to);
            while good.abs_diff(bad) > 1 {
                let middle = good + (bad - good) / 2;
                if reaches(middle) {
                    good = middle;
                } else {
                    bad = middle;
                }
            }
        }
        let ws = &self.monitors[line.monitor].workspaces[ws_idx];
        if ws.scrolls() {
            for col in ws.columns() {
                let head_tile = ws.equal_tiles[col.start];
                if before_widths
                    .iter()
                    .find(|&&(id, _)| id == head_tile.id)
                    .map(|&(_, w)| w)
                    != Some(head_tile.width)
                {
                    ws.sync_column_width(&mut self.windows, col.start);
                }
            }
        }
    }

    /// Puts a line somewhere if all windows have enough space then.
    fn try_line(
        &mut self,
        index: usize,
        line: (WindowId, Direction, i32),
        slots: &[TilePlacement],
        shown: &[TilePlacement],
    ) -> bool {
        let mon = &mut self.monitors[index];
        let ws = mon.active_workspace;
        let (area, gap) = mon.slot_area(ws);
        let old = mon.workspaces[ws].clone();
        let fits = mon.workspaces[ws].put_line(&self.windows, line, area, gap, slots)
            && self.leaves_space(index, shown);
        if !fits {
            self.monitors[index].workspaces[ws] = old;
        }
        fits
    }

    /// Whether every window has the size that it needs. One that had less before keeps that.
    fn leaves_space(&self, index: usize, before: &[TilePlacement]) -> bool {
        let mon = &self.monitors[index];
        let mut after = Vec::with_capacity(before.len());
        mon.emit(&self.windows, index, mon.active_workspace, &mut after);
        let least = scale_logical_px(SMALLEST_TILE_LOGICAL_PX, mon.spec.dpi);
        after.iter().all(|tile| {
            let own = self.windows.get(&tile.window).and_then(|w| w.min_size);
            let (width, height) = own.unwrap_or_default();
            let old = before.iter().find(|b| b.window == tile.window);
            old.is_none_or(|old| {
                tile.rect.width >= width.max(least).min(old.rect.width)
                    && tile.rect.height >= height.max(least).min(old.rect.height)
            })
        })
    }
}

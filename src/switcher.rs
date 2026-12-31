//! Pure state machine and DPI-aware card layout for the GNOME-style Live App Switcher.

use std::collections::HashMap;

use crate::config::SwitcherScope;
use crate::layout::{Rect, WindowId};
use crate::model::{WindowMode, WorkspaceModel};

/// One managed window eligible for the App Switcher.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct SwitcherEntry {
    pub window: WindowId,
    pub hwnd: isize,
    pub monitor: usize,
    pub workspace: u8,
    pub title: String,
    pub process_name: String,
    /// Real window frame size `(width, height)` in pixels, or `(0, 0)` when unknown/minimized.
    pub size: (i32, i32),
    pub is_minimized: bool,
    pub is_special: bool,
    pub is_pinned: bool,
}

impl SwitcherEntry {
    /// Short badge label shown on the card (e.g. `"WS 2"`, `"SP"`, `"MIN"`, `"PIN"`).
    pub fn badge_text(&self) -> String {
        if self.is_special {
            "SP".to_owned()
        } else if self.is_minimized {
            "MIN".to_owned()
        } else if self.is_pinned {
            "PIN".to_owned()
        } else {
            format!("WS {}", self.workspace)
        }
    }

    /// Minimal chip label shown in the card header (e.g. `"2"`, `"SP"`, `"MIN"`, `"PIN"`).
    pub fn compact_badge_text(&self) -> String {
        if self.is_special {
            "SP".to_owned()
        } else if self.is_minimized {
            "MIN".to_owned()
        } else if self.is_pinned {
            "PIN".to_owned()
        } else {
            self.workspace.to_string()
        }
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            if self.process_name.trim().is_empty() {
                "Window"
            } else {
                self.process_name.trim()
            }
        } else {
            self.title.trim()
        }
    }
}

/// One top-level card in the switcher strip (a single window in flat scopes, or an app group in
/// [`SwitcherScope::Grouped`]).
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct SwitcherGroup {
    pub key: String,
    pub app_name: String,
    pub instances: Vec<SwitcherEntry>,
    pub active_instance: usize,
}

impl SwitcherGroup {
    pub fn current(&self) -> &SwitcherEntry {
        &self.instances[self
            .active_instance
            .min(self.instances.len().saturating_sub(1))]
    }
}

/// Pure interactive state of an open App Switcher session.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct SwitcherModel {
    pub scope: SwitcherScope,
    pub groups: Vec<SwitcherGroup>,
    pub selected: usize,
    pub max_visible: usize,
    pub scroll_offset: usize,
}

impl SwitcherModel {
    /// Builds a switcher snapshot ordered by `model.focus_mru()` for the requested `scope`.
    /// `meta_for` supplies `(hwnd, process_name, title)` for each window ID.
    pub fn build(
        model: &WorkspaceModel,
        scope: SwitcherScope,
        show_minimized: bool,
        max_visible: usize,
        meta_for: impl Fn(WindowId) -> Option<(isize, String, String)>,
    ) -> Self {
        let focused_mon = model.focused_monitor();
        let active_ws = model.active_workspace(focused_mon).unwrap_or(1);

        let mru_rank: HashMap<WindowId, usize> = model
            .focus_mru()
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, i))
            .collect();

        let mut entries = Vec::new();
        for win in model.all_windows() {
            if model.is_stashed_scratchpad(win.id) {
                continue;
            }
            let is_special = model.is_in_special_workspace(win.id);
            if is_special && !model.is_in_open_special(win.id) {
                continue;
            }
            let is_minimized = matches!(win.mode, WindowMode::Minimized { .. });
            if is_minimized && !show_minimized {
                continue;
            }
            let include = match scope {
                SwitcherScope::All | SwitcherScope::Grouped => true,
                SwitcherScope::Monitor => win.monitor == focused_mon,
                SwitcherScope::Workspace => {
                    win.monitor == focused_mon && (win.workspace == active_ws || is_special)
                }
            };
            if !include {
                continue;
            }
            let Some((hwnd, process_name, title)) = meta_for(win.id) else {
                continue;
            };
            entries.push(SwitcherEntry {
                window: win.id,
                hwnd,
                monitor: win.monitor,
                workspace: win.workspace,
                title,
                process_name,
                size: (0, 0),
                is_minimized,
                is_special,
                is_pinned: model.is_pinned(win.id),
            });
        }

        // Order active windows first in MRU order, followed by minimized windows in MRU order
        // (matching native Windows / macOS Alt-Tab logic so minimized apps never hijack quick swaps).
        entries.sort_by_key(|e| {
            let rank = mru_rank.get(&e.window).copied().unwrap_or(usize::MAX);
            (e.is_minimized, rank, e.monitor, e.workspace, e.window.0)
        });

        let groups = match scope {
            SwitcherScope::Grouped => {
                let mut by_key: HashMap<String, usize> = HashMap::new();
                let mut groups: Vec<SwitcherGroup> = Vec::new();
                for entry in entries {
                    let raw_name = entry.process_name.trim();
                    let app_name = if raw_name.is_empty() {
                        "Application".to_owned()
                    } else {
                        raw_name.to_owned()
                    };
                    let key = app_name.to_ascii_lowercase();
                    if let Some(&idx) = by_key.get(&key) {
                        groups[idx].instances.push(entry);
                    } else {
                        by_key.insert(key.clone(), groups.len());
                        groups.push(SwitcherGroup {
                            key,
                            app_name,
                            instances: vec![entry],
                            active_instance: 0,
                        });
                    }
                }
                groups
            }
            SwitcherScope::All | SwitcherScope::Monitor | SwitcherScope::Workspace => entries
                .into_iter()
                .map(|entry| {
                    let app_name = entry.process_name.clone();
                    SwitcherGroup {
                        key: format!("win-{}", entry.window.0),
                        app_name,
                        instances: vec![entry],
                        active_instance: 0,
                    }
                })
                .collect(),
        };

        Self {
            scope,
            groups,
            selected: 0,
            max_visible: max_visible.clamp(3, 12),
            scroll_offset: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Populates live `(width, height)` frame dimensions so thumbnail cards preserve each
    /// window's real aspect ratio (MangoWM / AltTab macOS style) instead of letterboxing.
    pub fn set_window_sizes(&mut self, mut size_for: impl FnMut(isize) -> Option<(i32, i32)>) {
        for group in &mut self.groups {
            for entry in &mut group.instances {
                if !entry.is_minimized
                    && let Some((w, h)) = size_for(entry.hwnd)
                    && w > 0
                    && h > 0
                {
                    entry.size = (w, h);
                }
            }
        }
    }

    pub fn step(&mut self, reverse: bool) {
        if self.groups.is_empty() {
            return;
        }
        let len = self.groups.len();
        self.selected = if reverse {
            (self.selected + len - 1) % len
        } else {
            (self.selected + 1) % len
        };
        self.ensure_selected_visible();
    }

    pub fn step_instance(&mut self, reverse: bool) -> bool {
        let Some(group) = self.groups.get_mut(self.selected) else {
            return false;
        };
        if group.instances.len() <= 1 {
            return false;
        }
        let len = group.instances.len();
        group.active_instance = if reverse {
            (group.active_instance + len - 1) % len
        } else {
            (group.active_instance + 1) % len
        };
        true
    }

    pub fn select_group(&mut self, index: usize) -> bool {
        if index >= self.groups.len() {
            return false;
        }
        self.selected = index;
        self.ensure_selected_visible();
        true
    }

    pub fn select_instance(&mut self, index: usize) -> bool {
        let Some(group) = self.groups.get_mut(self.selected) else {
            return false;
        };
        if index >= group.instances.len() {
            return false;
        }
        group.active_instance = index;
        true
    }

    pub fn selected_group(&self) -> Option<&SwitcherGroup> {
        self.groups.get(self.selected)
    }

    pub fn selected_entry(&self) -> Option<&SwitcherEntry> {
        self.selected_group().map(SwitcherGroup::current)
    }

    /// Removes closed windows while keeping the current selection valid.
    pub fn retain_windows(&mut self, mut is_alive: impl FnMut(WindowId) -> bool) -> bool {
        let selected_key = self.groups.get(self.selected).map(|g| g.key.clone());
        let mut changed = false;
        for group in &mut self.groups {
            let before_len = group.instances.len();
            let before_active = group.active_instance;
            let active_win = group.instances.get(group.active_instance).map(|e| e.window);
            group.instances.retain(|e| is_alive(e.window));
            let next_active = active_win
                .and_then(|id| group.instances.iter().position(|e| e.window == id))
                .unwrap_or(0);
            if group.instances.len() != before_len || next_active != before_active {
                changed = true;
            }
            group.active_instance = next_active;
        }
        let before_groups = self.groups.len();
        self.groups.retain(|g| !g.instances.is_empty());
        if self.groups.len() != before_groups {
            changed = true;
        }
        let prev_selected = self.selected;
        if let Some(key) = selected_key {
            if let Some(pos) = self.groups.iter().position(|g| g.key == key) {
                self.selected = pos;
            } else if self.selected >= self.groups.len() {
                self.selected = self.groups.len().saturating_sub(1);
            }
        } else {
            self.selected = 0;
        }
        if self.selected != prev_selected {
            changed = true;
        }
        self.ensure_selected_visible();
        changed
    }

    pub fn visible_range(&self) -> std::ops::Range<usize> {
        let vis = self.groups.len().min(self.max_visible);
        let start = self
            .scroll_offset
            .min(self.groups.len().saturating_sub(vis));
        start..start + vis
    }

    fn ensure_selected_visible(&mut self) {
        let vis = self.groups.len().min(self.max_visible);
        if vis == 0 {
            self.scroll_offset = 0;
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + vis {
            self.scroll_offset = self.selected + 1 - vis;
        }
        self.scroll_offset = self
            .scroll_offset
            .min(self.groups.len().saturating_sub(vis));
    }
}

/// Panel-local pixel coordinates for a single card in [`SwitcherLayout`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct CardLayout {
    pub group_index: usize,
    /// Outer card rectangle (panel-local coordinates).
    pub outer: Rect,
    /// Top header row (app icon + title + workspace chip) in thumbnail mode.
    pub header: Rect,
    /// Thumbnail slot inside the card (empty when `show_thumbnails == false`).
    pub thumb: Rect,
    /// Compact label slot beneath the icon when `show_thumbnails == false`.
    pub footer: Rect,
}

/// Panel-local rectangle for a grouped instance sub-strip pill.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct InstancePillLayout {
    pub instance_index: usize,
    pub rect: Rect,
}

/// Complete DPI-scaled geometry of the centered App Switcher panel.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct SwitcherLayout {
    /// Outer panel rectangle in desktop screen coordinates.
    pub panel: Rect,
    pub cards: Vec<CardLayout>,
    pub instances: Vec<InstancePillLayout>,
    pub panel_radius_px: i32,
    pub card_radius_px: i32,
}

/// Hit-test result for a screen-space mouse click on the App Switcher.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SwitcherHit {
    Card(usize),
    Instance(usize),
    PanelBackground,
    Outside,
}

/// Partitions `card_widths` into `target_rows` contiguous rows (preserving exact MRU reading
/// order) while minimizing pixel-width imbalance (`max_row_w - min_row_w`) so multi-row switchers
/// never leave giant lopsided empty margins on any row.
fn partition_pixel_balanced_rows(
    card_widths: &[i32],
    gap_x: i32,
    max_row_w: i32,
    target_rows: usize,
) -> Option<Vec<Vec<usize>>> {
    let n = card_widths.len();
    if n == 0 {
        return Some(Vec::new());
    }
    let rows = target_rows.clamp(1, n);
    if rows == 1 {
        let total: i32 = card_widths.iter().sum::<i32>() + gap_x * (n as i32 - 1);
        return (total <= max_row_w).then(|| vec![(0..n).collect()]);
    }

    let row_width = |start: usize, end: usize| -> i32 {
        let sum: i32 = card_widths[start..end].iter().sum();
        sum + gap_x * ((end - start) as i32 - 1)
    };

    let mut best_splits: Option<Vec<usize>> = None;
    let mut best_score = (i32::MAX, i32::MAX, i32::MAX);
    let mut cur_splits = Vec::with_capacity(rows + 1);
    cur_splits.push(0);

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        start: usize,
        rows_left: usize,
        n: usize,
        max_row_w: i32,
        row_width: &impl Fn(usize, usize) -> i32,
        cur_splits: &mut Vec<usize>,
        cur_min: i32,
        cur_max: i32,
        has_orphan: bool,
        best_score: &mut (i32, i32, i32),
        best_splits: &mut Option<Vec<usize>>,
    ) {
        if rows_left == 1 {
            let count = n - start;
            if count == 0 {
                return;
            }
            let rw = row_width(start, n);
            if rw > max_row_w {
                return;
            }
            let r_min = cur_min.min(rw);
            let r_max = cur_max.max(rw);
            let orphan = i32::from(has_orphan || (n >= 4 && count == 1));
            let score = (orphan, r_max - r_min, r_max);
            if score < *best_score {
                *best_score = score;
                let mut full = cur_splits.clone();
                full.push(n);
                *best_splits = Some(full);
            }
            return;
        }
        let max_end = n - (rows_left - 1);
        for end in (start + 1)..=max_end {
            let rw = row_width(start, end);
            if rw > max_row_w {
                break;
            }
            let count = end - start;
            cur_splits.push(end);
            dfs(
                end,
                rows_left - 1,
                n,
                max_row_w,
                row_width,
                cur_splits,
                cur_min.min(rw),
                cur_max.max(rw),
                has_orphan || (n >= 4 && count == 1),
                best_score,
                best_splits,
            );
            cur_splits.pop();
        }
    }

    dfs(
        0,
        rows,
        n,
        max_row_w,
        &row_width,
        &mut cur_splits,
        i32::MAX,
        0,
        false,
        &mut best_score,
        &mut best_splits,
    );

    best_splits.map(|splits| splits.windows(2).map(|w| (w[0]..w[1]).collect()).collect())
}

fn pack_greedy_rows(card_widths: &[i32], gap_x: i32, max_row_w: i32) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut rw = 0i32;
    for (idx, &w) in card_widths.iter().enumerate() {
        let next = if rw == 0 { w } else { rw + gap_x + w };
        if !cur.is_empty() && next > max_row_w {
            rows.push(std::mem::take(&mut cur));
            rw = w;
        } else {
            rw = next;
        }
        cur.push(idx);
    }
    if !cur.is_empty() {
        rows.push(cur);
    }
    rows
}

fn pack_balanced_rows(card_widths: &[i32], gap_x: i32, max_row_w: i32) -> Vec<Vec<usize>> {
    let max_try = card_widths.len().min(4);
    for rows in 1..=max_try {
        if let Some(packed) = partition_pixel_balanced_rows(card_widths, gap_x, max_row_w, rows) {
            return packed;
        }
    }
    pack_greedy_rows(card_widths, gap_x, max_row_w)
}

fn window_containing(
    total: usize,
    selected: usize,
    preferred_start: usize,
    cap: usize,
) -> std::ops::Range<usize> {
    let vis = total.min(cap.max(1));
    if vis == 0 {
        return 0..0;
    }
    let sel = selected.min(total - 1);
    let mut start = preferred_start.min(total - vis);
    if sel < start {
        start = sel;
    } else if sel >= start + vis {
        start = sel + 1 - vis;
    }
    start..start + vis
}

impl SwitcherLayout {
    pub fn compute(
        monitor_work: Rect,
        dpi: u32,
        model: &SwitcherModel,
        show_thumbnails: bool,
    ) -> Self {
        let scale = |logical: i32| ((logical as f32) * (dpi.max(96) as f32) / 96.0).round() as i32;
        let work_w = monitor_work.width.max(1);
        let work_h = monitor_work.height.max(1);

        // Screen-proportional bounds inspired by MangoWM (`0.80` screen) & AltTab macOS (`.large`).
        let max_panel_w = ((work_w as f32 * 0.84).round() as i32)
            .min((work_w - scale(48)).max(scale(320).min(work_w)))
            .clamp(1, work_w);
        let max_panel_h = ((work_h as f32 * 0.82).round() as i32)
            .min((work_h - scale(48)).max(scale(260).min(work_h)))
            .clamp(1, work_h);
        let pad_x = scale(20).min((max_panel_w / 6).max(0));
        let pad_y = scale(18).min((max_panel_h / 6).max(0));
        let gap_x = scale(12).min((max_panel_w / 12).max(1));
        let gap_y = scale(14).min((max_panel_h / 12).max(1));
        let max_row_w = (max_panel_w - pad_x * 2).max(1);

        let total_instances = model
            .selected_group()
            .filter(|g| g.instances.len() > 1)
            .map_or(0, |g| g.instances.len());
        let sub_gap = scale(10).min((max_panel_h / 16).max(1));
        let sub_h = if total_instances > 0 {
            scale(28).min((max_panel_h / 5).max(1))
        } else {
            0
        };
        let fixed_chrome_h = pad_y * 2 + if sub_h > 0 { sub_gap + sub_h } else { 0 };
        let max_grid_h = (max_panel_h - fixed_chrome_h).max(1);

        let card_pad = scale(10).min((max_row_w / 10).max(1));
        let header_h = scale(26).min((max_grid_h / 4).max(1));
        let header_gap = scale(8).min((max_grid_h / 16).max(1));
        let card_chrome_h = card_pad + header_h + header_gap + card_pad;

        let base_range = model.visible_range();
        let initial_cap = base_range.len();

        let (vis_groups, card_widths, card_h, rows) = if model.groups.is_empty() {
            (Vec::new(), Vec::new(), 1, Vec::new())
        } else if show_thumbnails {
            let ideal_thumb_h = ((work_h as f32 * 0.22).round() as i32)
                .clamp(scale(165), scale(250))
                .min((max_grid_h - card_chrome_h).max(1));
            let min_single_row_h = scale(132).min(ideal_thumb_h);
            let min_thumb_h = scale(96).min(ideal_thumb_h);
            let floor_thumb_h = scale(48).min(ideal_thumb_h).max(1);
            let min_card_w_normal = scale(164).min(max_row_w).max(1);
            let min_card_w_tight = scale(108).min(max_row_w).max(1);

            let fit_slice = |groups: &[usize]| -> Option<(Vec<i32>, i32, Vec<Vec<usize>>)> {
                let aspects: Vec<f32> = groups
                    .iter()
                    .map(|&gi| {
                        model
                            .groups
                            .get(gi)
                            .map(SwitcherGroup::current)
                            .filter(|e| !e.is_minimized && e.size.0 > 0 && e.size.1 > 0)
                            .map_or(1.50, |e| {
                                (e.size.0 as f32 / e.size.1 as f32).clamp(0.78, 1.72)
                            })
                    })
                    .collect();

                let try_target_rows = |target_rows: usize,
                                       min_h: i32,
                                       min_cw: i32|
                 -> Option<(Vec<i32>, i32, Vec<Vec<usize>>)> {
                    let widths_for = |th: i32| -> Vec<i32> {
                        aspects
                            .iter()
                            .map(|&a| {
                                let tw = (th as f32 * a).round() as i32;
                                (tw + card_pad * 2).clamp(min_cw, max_row_w)
                            })
                            .collect()
                    };
                    let fits = |th: i32| -> Option<(Vec<i32>, Vec<Vec<usize>>)> {
                        let ws = widths_for(th);
                        let packed =
                            partition_pixel_balanced_rows(&ws, gap_x, max_row_w, target_rows)?;
                        let nrows = packed.len().max(1) as i32;
                        let total_h = nrows * (th + card_chrome_h) + (nrows - 1) * gap_y;
                        (total_h <= max_grid_h).then_some((ws, packed))
                    };
                    let mut lo = min_h;
                    let mut hi = ideal_thumb_h;
                    let mut best: Option<(Vec<i32>, i32, Vec<Vec<usize>>)> = None;
                    while lo <= hi {
                        let mid = lo + (hi - lo) / 2;
                        if let Some((ws, packed)) = fits(mid) {
                            best = Some((ws, mid + card_chrome_h, packed));
                            lo = mid + 1;
                        } else {
                            hi = mid - 1;
                        }
                    }
                    best
                };

                // Prefer 1 sleek row for 1..=5 cards whenever readable, then balanced 2..=3 rows.
                let primary = if groups.len() <= 5 {
                    try_target_rows(1, min_single_row_h, min_card_w_normal)
                        .or_else(|| try_target_rows(2, min_thumb_h, min_card_w_normal))
                        .or_else(|| try_target_rows(3, min_thumb_h, min_card_w_normal))
                } else if groups.len() <= 10 {
                    try_target_rows(2, min_thumb_h, min_card_w_normal)
                        .or_else(|| try_target_rows(3, min_thumb_h, min_card_w_normal))
                } else {
                    try_target_rows(3, min_thumb_h, min_card_w_normal)
                        .or_else(|| try_target_rows(2, min_thumb_h, min_card_w_normal))
                };
                if primary.is_some() {
                    return primary;
                }
                // Tight fallback for compact/high-DPI work areas before trimming visible count.
                let max_try = groups.len().min(4);
                for rows in 1..=max_try {
                    if let Some(res) = try_target_rows(rows, floor_thumb_h, min_card_w_tight) {
                        return Some(res);
                    }
                }
                None
            };

            let mut chosen = None;
            for cap in (1..=initial_cap.max(1)).rev() {
                let slice: Vec<usize> =
                    window_containing(model.groups.len(), model.selected, model.scroll_offset, cap)
                        .collect();
                if let Some((ws, ch, packed)) = fit_slice(&slice) {
                    chosen = Some((slice, ws, ch, packed));
                    break;
                }
            }
            chosen.unwrap_or_else(|| {
                let slice: Vec<usize> =
                    window_containing(model.groups.len(), model.selected, model.scroll_offset, 1)
                        .collect();
                let ch = (floor_thumb_h + card_chrome_h).min(max_grid_h).max(1);
                (slice, vec![max_row_w], ch, vec![vec![0]])
            })
        } else {
            // Compact macOS/GNOME large-icon dock cards (AltTab `.appIcons` style).
            let card_w = scale(126).min(max_row_w).max(1);
            let card_h = scale(114).min(max_grid_h).max(1);
            let max_rows = ((max_grid_h + gap_y) / (card_h + gap_y)).max(1) as usize;
            let per_row = ((max_row_w + gap_x) / (card_w + gap_x)).max(1) as usize;
            let max_fit = initial_cap.min(max_rows.saturating_mul(per_row)).max(1);

            let mut chosen = None;
            for cap in (1..=max_fit).rev() {
                let slice: Vec<usize> =
                    window_containing(model.groups.len(), model.selected, model.scroll_offset, cap)
                        .collect();
                let ws = vec![card_w; slice.len()];
                let packed = pack_balanced_rows(&ws, gap_x, max_row_w);
                let nrows = packed.len().max(1) as i32;
                let total_h = nrows * card_h + (nrows - 1) * gap_y;
                if total_h <= max_grid_h {
                    chosen = Some((slice, ws, card_h, packed));
                    break;
                }
            }
            chosen.unwrap_or_else(|| {
                let slice: Vec<usize> =
                    window_containing(model.groups.len(), model.selected, model.scroll_offset, 1)
                        .collect();
                (slice, vec![card_w], card_h, vec![vec![0]])
            })
        };

        let mut max_actual_row_w = 0i32;
        let mut row_widths = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut rw = 0i32;
            for &slot in row {
                rw = if rw == 0 {
                    card_widths[slot]
                } else {
                    rw + gap_x + card_widths[slot]
                };
            }
            max_actual_row_w = max_actual_row_w.max(rw);
            row_widths.push(rw);
        }

        let pill_gap = scale(8).min((max_row_w / 12).max(1));
        let desired_sub_w = if total_instances > 0 {
            let target_tabs = total_instances.min(6) as i32;
            (target_tabs * scale(120) + (target_tabs - 1) * pill_gap).min(max_row_w)
        } else {
            0
        };
        let content_w = max_actual_row_w.max(desired_sub_w);
        let nrows = rows.len().max(1) as i32;
        let grid_h = nrows * card_h + (nrows - 1) * gap_y;
        let panel_w = (content_w + pad_x * 2).clamp(1, work_w);
        let panel_h =
            (pad_y * 2 + grid_h + if sub_h > 0 { sub_gap + sub_h } else { 0 }).clamp(1, work_h);
        let panel_x = monitor_work.x + (work_w - panel_w) / 2;
        let panel_y = monitor_work.y + (work_h - panel_h) / 2;
        let panel = Rect::new(panel_x, panel_y, panel_w, panel_h);

        let mut cards = Vec::with_capacity(vis_groups.len());
        for (row_idx, row) in rows.iter().enumerate() {
            let mut cursor_x = ((panel_w - row_widths[row_idx]) / 2).max(pad_x);
            let row_y = pad_y + row_idx as i32 * (card_h + gap_y);
            for &slot in row {
                let group_index = vis_groups[slot];
                let cw = card_widths[slot];
                let outer = Rect::new(cursor_x, row_y, cw, card_h);
                let (header, thumb, footer) = if show_thumbnails {
                    let inner_w = (outer.width - card_pad * 2).max(1);
                    let eff_header_h = header_h.min((outer.height - card_pad * 2).max(1));
                    let header = Rect::new(
                        outer.x + card_pad,
                        outer.y + card_pad,
                        inner_w,
                        eff_header_h,
                    );
                    let thumb_y = (header.bottom() + header_gap).min(outer.bottom());
                    let thumb_h = (outer.bottom() - card_pad - thumb_y).max(1);
                    let thumb = Rect::new(outer.x + card_pad, thumb_y, inner_w, thumb_h);
                    (header, thumb, Rect::new(0, 0, 0, 0))
                } else {
                    let label_h = scale(22).min(outer.height.max(1));
                    let foot_pad = scale(10).min((outer.height - label_h).max(0));
                    let footer = Rect::new(
                        outer.x + scale(8).min(outer.width / 4),
                        (outer.bottom() - label_h - foot_pad).max(outer.y),
                        (outer.width - scale(16).min(outer.width / 2)).max(1),
                        label_h,
                    );
                    (Rect::new(0, 0, 0, 0), Rect::new(0, 0, 0, 0), footer)
                };
                cards.push(CardLayout {
                    group_index,
                    outer,
                    header,
                    thumb,
                    footer,
                });
                cursor_x += cw + gap_x;
            }
        }

        let mut instances = Vec::new();
        let sub_y = pad_y + grid_h + sub_gap;
        if total_instances > 0 && sub_h > 0 {
            let max_sub_w = (panel_w - pad_x * 2).max(1);
            let min_tab_w = scale(64).min(max_sub_w).max(1);
            let max_tabs_fit = ((max_sub_w + pill_gap) / (min_tab_w + pill_gap)).max(1) as usize;
            let vis_tabs = total_instances.min(6).min(max_tabs_fit).max(1);
            let active_inst = model.selected_group().map_or(0, |g| g.active_instance);
            let tab_range = window_containing(total_instances, active_inst, 0, vis_tabs);
            let shown_n = tab_range.len().max(1) as i32;
            let avail_each = ((max_sub_w - pill_gap * (shown_n - 1)).max(1) / shown_n).max(1);
            let pill_w = avail_each.min(scale(260));
            let total_sub_w = pill_w * shown_n + pill_gap * (shown_n - 1);
            let sub_x = ((panel_w - total_sub_w) / 2).max(pad_x);
            instances.reserve(tab_range.len());
            for (slot, idx) in tab_range.enumerate() {
                instances.push(InstancePillLayout {
                    instance_index: idx,
                    rect: Rect::new(
                        sub_x + slot as i32 * (pill_w + pill_gap),
                        sub_y,
                        pill_w,
                        sub_h,
                    ),
                });
            }
        }

        Self {
            panel,
            cards,
            instances,
            panel_radius_px: scale(12),
            card_radius_px: scale(10),
        }
    }

    pub fn hit_test(&self, screen_pt: (i32, i32)) -> SwitcherHit {
        if !self.panel.contains(screen_pt) {
            return SwitcherHit::Outside;
        }
        let local = (screen_pt.0 - self.panel.x, screen_pt.1 - self.panel.y);
        for card in &self.cards {
            if card.outer.contains(local) {
                return SwitcherHit::Card(card.group_index);
            }
        }
        for pill in &self.instances {
            if pill.rect.contains(local) {
                return SwitcherHit::Instance(pill.instance_index);
            }
        }
        SwitcherHit::PanelBackground
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandDispatcher, ManagerCommand};
    use crate::layout::MonitorSpec;
    use crate::model::HandleFingerprint;

    fn mon(id: &str, x: i32) -> MonitorSpec {
        MonitorSpec {
            id: id.into(),
            monitor_rect: Rect::new(x, 0, 1920, 1080),
            work_rect: Rect::new(x, 0, 1920, 1040),
            dpi: 96,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 1,
        }
    }

    fn fp(id: u32) -> HandleFingerprint {
        HandleFingerprint {
            hwnd: 0x2000 + id as isize,
            pid: 9000 + id,
        }
    }

    #[test]
    fn switcher_orders_by_mru_filters_scopes_and_groups_by_process() {
        let mut model = WorkspaceModel::new(vec![mon("m0", 0), mon("m1", 1920)], 0).unwrap();
        model
            .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
            .unwrap();
        model
            .open_window(WindowId(2), Some(fp(2)), Some(0), Some(2), None)
            .unwrap();
        model
            .open_window(WindowId(3), Some(fp(3)), Some(1), Some(1), None)
            .unwrap();
        model
            .open_window(WindowId(4), Some(fp(4)), Some(0), Some(1), None)
            .unwrap();

        // Focus sequence: 1 -> 3 -> 2 -> 4 -> 1 so MRU is [1, 4, 2, 3].
        for (i, id) in [1u32, 3, 2, 4, 1].into_iter().enumerate() {
            CommandDispatcher::dispatch(
                &mut model,
                ManagerCommand::FocusWindow {
                    window: WindowId(id),
                },
                i as u64 + 1,
            )
            .unwrap();
        }
        assert_eq!(
            model.focus_mru(),
            &[WindowId(1), WindowId(4), WindowId(2), WindowId(3)]
        );

        let meta = |id: WindowId| -> Option<(isize, String, String)> {
            let (proc_name, title) = match id.0 {
                1 => ("code", "main.rs"),
                2 => ("wt", "PowerShell"),
                3 => ("code", "lib.rs"),
                4 => ("firefox", "Docs"),
                _ => return None,
            };
            Some((0x2000 + id.0 as isize, proc_name.into(), title.into()))
        };

        // All scope -> MRU [1, 4, 2, 3].
        let mut all = SwitcherModel::build(&model, SwitcherScope::All, true, 7, meta);
        let ids: Vec<WindowId> = all.groups.iter().map(|g| g.current().window).collect();
        assert_eq!(
            ids,
            vec![WindowId(1), WindowId(4), WindowId(2), WindowId(3)]
        );
        all.step(false);
        assert_eq!(all.selected_entry().unwrap().window, WindowId(4));
        all.step(true);
        assert_eq!(all.selected_entry().unwrap().window, WindowId(1));

        // Workspace scope (mon 0 active WS 1) -> [1, 4].
        let ws = SwitcherModel::build(&model, SwitcherScope::Workspace, true, 7, meta);
        let ws_ids: Vec<WindowId> = ws.groups.iter().map(|g| g.current().window).collect();
        assert_eq!(ws_ids, vec![WindowId(1), WindowId(4)]);

        // Monitor scope (mon 0 all workspaces) -> [1, 4, 2].
        let m_scope = SwitcherModel::build(&model, SwitcherScope::Monitor, true, 7, meta);
        let m_ids: Vec<WindowId> = m_scope.groups.iter().map(|g| g.current().window).collect();
        assert_eq!(m_ids, vec![WindowId(1), WindowId(4), WindowId(2)]);

        // Grouped scope -> "code" (instances [1, 3]), "firefox" ([4]), "wt" ([2]).
        let mut grouped = SwitcherModel::build(&model, SwitcherScope::Grouped, true, 7, meta);
        let keys: Vec<&str> = grouped.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, vec!["code", "firefox", "wt"]);
        assert_eq!(grouped.selected_entry().unwrap().window, WindowId(1));
        assert!(grouped.step_instance(false));
        assert_eq!(grouped.selected_entry().unwrap().window, WindowId(3));

        // Layout hit-testing matches cards & sub-strip pills cleanly.
        let layout = SwitcherLayout::compute(Rect::new(0, 0, 1920, 1040), 96, &grouped, true);
        assert_eq!(layout.cards.len(), 3);
        assert_eq!(layout.instances.len(), 2);
        let c1 = layout.cards[1].outer;
        let pt = (
            layout.panel.x + c1.x + c1.width / 2,
            layout.panel.y + c1.y + c1.height / 2,
        );
        assert_eq!(layout.hit_test(pt), SwitcherHit::Card(1));
        let p1 = layout.instances[1].rect;
        let pt_sub = (
            layout.panel.x + p1.x + p1.width / 2,
            layout.panel.y + p1.y + p1.height / 2,
        );
        assert_eq!(layout.hit_test(pt_sub), SwitcherHit::Instance(1));
        assert_eq!(layout.hit_test((0, 0)), SwitcherHit::Outside);
    }
}

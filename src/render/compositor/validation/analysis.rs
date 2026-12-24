//! Aggregate frame statistics and inspect exposed strips, seams, columns and rows.

use super::{
    FrameAnalysis, GRID_CELLS, GRID_DIM, ResizeGridResult, STRIP_CELLS, SUBGRID_SAMPLES_PER_CELL,
    TileCell, extract_safe_edge_bands, is_dark_blank_bgr,
};

/// Pure-Rust analyzer over the 16x16 GPU grid.
pub fn analyze_tile_grid(
    cells: &[TileCell; GRID_CELLS],
    old_w: i32,
    old_h: i32,
    new_w: i32,
    new_h: i32,
) -> FrameAnalysis {
    analyze_grid_impl(cells, None, None, None, None, old_w, old_h, new_w, new_h)
}

/// Pure-Rust analyzer over the 16x16 GPU grid plus dedicated newly-exposed outer-edge
/// and inner-seam resize strips.
pub fn analyze_resize_grid(
    grid: &ResizeGridResult,
    old_w: i32,
    old_h: i32,
    new_w: i32,
    new_h: i32,
) -> FrameAnalysis {
    analyze_grid_impl(
        &grid.full,
        grid.has_right_strip.then_some(&grid.right_strip),
        grid.has_bottom_strip.then_some(&grid.bottom_strip),
        grid.has_right_seam.then_some(&grid.right_seam_strip),
        grid.has_bottom_seam.then_some(&grid.bottom_seam_strip),
        old_w,
        old_h,
        new_w,
        new_h,
    )
}

#[derive(Default)]
struct ExposedAccumulator {
    cells: usize,
    opaque_sum: u64,
    non_black_sum: u64,
    samples_total: u64,
    flat_count: usize,
    dark_flat_count: usize,
    edge_sum: u64,
    flat_bins: [([u8; 3], usize); 16],
    flat_bin_len: usize,
    min_bgr: [u8; 3],
    max_bgr: [u8; 3],
    color_sum: [u64; 3],
    opaque_cells: usize,
    hash: u64,
}

impl ExposedAccumulator {
    fn new() -> Self {
        Self {
            min_bgr: [255; 3],
            hash: 0xcbf2_9ce4_8422_2325,
            ..Self::default()
        }
    }

    fn push(&mut self, cell: TileCell) {
        self.hash = fold_cell_hash(self.hash, cell);
        let bgra = cell.avg_bgra();
        let op = cell.opaque_count();
        let nb = cell.non_black_count();
        let edges = cell.edge_count();

        self.cells += 1;
        self.samples_total += u64::from(SUBGRID_SAMPLES_PER_CELL);
        self.opaque_sum += u64::from(op);
        self.non_black_sum += u64::from(nb);
        self.edge_sum += u64::from(edges);
        if cell.is_flat() {
            self.flat_count += 1;
            if op > 0 {
                if is_dark_blank_bgr([bgra[0], bgra[1], bgra[2]]) {
                    self.dark_flat_count += 1;
                }
                let key = [bgra[0] >> 3, bgra[1] >> 3, bgra[2] >> 3];
                if let Some(bin) = self.flat_bins[..self.flat_bin_len]
                    .iter_mut()
                    .find(|b| b.0 == key)
                {
                    bin.1 += 1;
                } else if self.flat_bin_len < self.flat_bins.len() {
                    self.flat_bins[self.flat_bin_len] = (key, 1);
                    self.flat_bin_len += 1;
                }
            }
        }
        if op > 0 {
            self.opaque_cells += 1;
            for (ch, &val) in bgra.iter().enumerate().take(3) {
                self.min_bgr[ch] = self.min_bgr[ch].min(val);
                self.max_bgr[ch] = self.max_bgr[ch].max(val);
                self.color_sum[ch] += u64::from(val);
            }
        }
    }
}

fn select_strict_2d_axis_mask(old_dim: i32, new_dim: i32) -> (u16, bool) {
    let d = new_dim.saturating_sub(old_dim);
    let new_f = new_dim.max(1) as f32;
    let old_f = old_dim.max(0) as f32;
    let cell = new_f / (GRID_DIM as f32);
    let large = d > 300 && d.saturating_mul(3) >= new_dim;

    if large {
        let mut mask = 0u16;
        for idx in 2..GRID_DIM - 2 {
            let lo = (idx as f32) * cell;
            if lo >= old_f + cell {
                mask |= 1u16 << idx;
            }
        }
        if mask.count_ones() >= 2 {
            return (mask, true);
        }
    }
    if d > 300 {
        let mut mask = 0u16;
        for idx in 1..GRID_DIM - 1 {
            let lo = (idx as f32) * cell;
            if lo >= old_f {
                mask |= 1u16 << idx;
            }
        }
        if mask.count_ones() >= 2 {
            return (mask, false);
        }
    }
    (0, false)
}

fn select_fallback_axis_mask(old_dim: i32, new_dim: i32) -> u16 {
    let new_f = new_dim.max(1) as f32;
    let old_f = old_dim.max(0) as f32;
    let cell = new_f / (GRID_DIM as f32);

    // Tier 2: strictly inside exposed area, excluding outermost border cell.
    let mut mask = 0u16;
    for idx in 1..GRID_DIM - 1 {
        let lo = (idx as f32) * cell;
        if lo >= old_f {
            mask |= 1u16 << idx;
        }
    }
    if mask != 0 {
        return mask;
    }
    // Tier 3: include outermost cell when growth falls in the last column/row.
    for idx in 0..GRID_DIM {
        let lo = (idx as f32) * cell;
        let mid = ((idx as f32) + 0.5) * cell;
        if lo >= old_f || mid >= old_f {
            mask |= 1u16 << idx;
        }
    }
    if mask != 0 {
        return mask;
    }
    // Tier 4: narrow increments (< cell / 2) — select cell(s) overlapping [old_dim, new_dim).
    for idx in 0..GRID_DIM {
        let hi = ((idx + 1) as f32) * cell;
        if hi > old_f {
            mask |= 1u16 << idx;
        }
    }
    mask
}

fn fold_cell_hash(mut hash: u64, cell: TileCell) -> u64 {
    let bgra = cell.avg_bgra();
    let op = cell.opaque_count();
    let edges = cell.edge_count();
    let q = u64::from(bgra[0] >> 3)
        | (u64::from(bgra[1] >> 3) << 5)
        | (u64::from(bgra[2] >> 3) << 10)
        | (u64::from(u8::from(edges > 0)) << 15)
        | (u64::from(u8::from(op >= SUBGRID_SAMPLES_PER_CELL / 2)) << 16);
    hash ^= q;
    hash.wrapping_mul(0x0000_0100_0000_01b3)
}

#[derive(Copy, Clone, Debug)]
struct BandSummary {
    opaque_ratio: f32,
    non_black_ratio: f32,
    dark_flat_ratio: f32,
    dark_bgr: Option<[u8; 3]>,
}

fn summarize_band(cells: impl Iterator<Item = TileCell>) -> Option<BandSummary> {
    let mut count = 0usize;
    let mut samples_total = 0u64;
    let mut opaque_sum = 0u64;
    let mut non_black_sum = 0u64;
    let mut dark_flat_count = 0usize;
    let mut dark_color_sum = [0u64; 3];

    for cell in cells {
        let op = cell.opaque_count();
        let nb = cell.non_black_count();
        let bgra = cell.avg_bgra();
        count += 1;
        samples_total += u64::from(SUBGRID_SAMPLES_PER_CELL);
        opaque_sum += u64::from(op);
        non_black_sum += u64::from(nb);
        if cell.is_flat() && op > 0 && is_dark_blank_bgr([bgra[0], bgra[1], bgra[2]]) {
            dark_flat_count += 1;
            dark_color_sum[0] += u64::from(bgra[0]);
            dark_color_sum[1] += u64::from(bgra[1]);
            dark_color_sum[2] += u64::from(bgra[2]);
        }
    }
    if count == 0 || samples_total == 0 {
        return None;
    }
    let dark_bgr = if dark_flat_count > 0 {
        Some([
            (dark_color_sum[0] / dark_flat_count as u64) as u8,
            (dark_color_sum[1] / dark_flat_count as u64) as u8,
            (dark_color_sum[2] / dark_flat_count as u64) as u8,
        ])
    } else {
        None
    };
    Some(BandSummary {
        opaque_ratio: opaque_sum as f32 / samples_total as f32,
        non_black_ratio: non_black_sum as f32 / samples_total as f32,
        dark_flat_ratio: dark_flat_count as f32 / count as f32,
        dark_bgr,
    })
}

struct WorstBands {
    opaque_ratio: f32,
    non_black_ratio: f32,
    dark_flat_ratio: f32,
    dark_bgr: Option<[u8; 3]>,
    is_seam: bool,
}
impl WorstBands {
    fn observe(&mut self, band: BandSummary, is_seam: bool) {
        self.observe_alpha_and_black(band);
        if band.dark_flat_ratio > self.dark_flat_ratio {
            self.dark_flat_ratio = band.dark_flat_ratio;
            self.dark_bgr = band.dark_bgr;
            self.is_seam = is_seam;
        }
    }
    fn observe_alpha_and_black(&mut self, band: BandSummary) {
        if band.opaque_ratio < self.opaque_ratio {
            self.opaque_ratio = band.opaque_ratio;
        }
        if band.non_black_ratio < self.non_black_ratio {
            self.non_black_ratio = band.non_black_ratio;
        }
    }
}

enum Axis {
    Width,
    Height,
}

struct BandScan<'a> {
    axis: Axis,
    grew: bool,
    old: f32,
    new: f32,
    outer: Option<&'a [TileCell; STRIP_CELLS]>,
    seam: Option<&'a [TileCell; STRIP_CELLS]>,
}

#[derive(Default)]
struct BandMasks {
    dark: u16,
    seam_dark: u16,
    max_contiguous_dark_px: i32,
}

impl BandScan<'_> {
    fn scan(
        &self,
        cells: &[TileCell; GRID_CELLS],
        hash: &mut u64,
        worst: &mut WorstBands,
    ) -> BandMasks {
        let mut masks = BandMasks::default();
        let cell_size = self.new / GRID_DIM as f32;
        if self.grew {
            for (strip, is_seam) in [(self.outer, false), (self.seam, true)] {
                let Some(strip) = strip else { continue };
                for &cell in strip {
                    *hash = fold_cell_hash(*hash, cell);
                }
                if let Some(band) = summarize_band(strip.iter().copied()) {
                    worst.observe(band, is_seam);
                    if is_seam && (band.dark_flat_ratio >= 0.85 || band.non_black_ratio <= 0.05) {
                        let growth = self.new - self.old;
                        let pad = 8.0f32.min(growth / 8.0);
                        let width = (growth / 4.0).clamp(1.0, 200.0);
                        let center = (self.old + pad + width * 0.5).min(self.new - 1.0);
                        masks.seam_dark |=
                            1u16 << ((center / cell_size) as usize).min(GRID_DIM - 1);
                    }
                }
            }
        }

        // The full dark mask includes unexposed bands, even on a stationary axis.
        let mut dark_run = 0;
        for index in 0..GRID_DIM {
            let interior = (2..GRID_DIM - 2).map(|cross| match self.axis {
                Axis::Width => cells[cross * GRID_DIM + index],
                Axis::Height => cells[index * GRID_DIM + cross],
            });
            let Some(band) = summarize_band(interior) else {
                continue;
            };
            let dark = band.dark_flat_ratio >= 0.85;
            if dark {
                masks.dark |= 1u16 << index;
            }

            let lo = index as f32 * cell_size;
            if !self.grew || lo < self.old {
                dark_run = 0;
                continue;
            }
            // Without an outer strip, chrome can trigger false dark-flat readings.
            // Still check opacity and pure black in those last two bands.
            if self.outer.is_none() && index >= GRID_DIM - 2 {
                worst.observe_alpha_and_black(band);
                continue;
            }
            let is_seam = lo < self.old + cell_size;
            worst.observe(band, is_seam);
            if is_seam && (dark || band.non_black_ratio <= 0.05) {
                masks.seam_dark |= 1u16 << index;
            }
            if dark {
                dark_run += 1;
                masks.max_contiguous_dark_px = masks
                    .max_contiguous_dark_px
                    .max((dark_run as f32 * cell_size).round() as i32);
            } else {
                dark_run = 0;
            }
        }
        masks
    }
}

/// Rows that can hold a title bar with caption buttons.
const CAPTION_ROWS: usize = 2;

/// Whether every cell that lies fully in the new area has the same flat color.
/// `None` when the growth is too narrow to cover a cell.
fn is_exposed_blank(
    cells: &[TileCell; GRID_CELLS],
    (ow, oh): (f32, f32),
    (nw, nh): (f32, f32),
) -> Option<bool> {
    let last = GRID_DIM - 1;
    let mut range: Option<([u8; 3], [u8; 3])> = None;
    for ty in CAPTION_ROWS..GRID_DIM {
        for tx in 0..GRID_DIM {
            // Rounded corners show whatever is behind the window.
            if ty == last && (tx == 0 || tx == last) {
                continue;
            }
            let x = tx as f32 * nw / GRID_DIM as f32;
            let y = ty as f32 * nh / GRID_DIM as f32;
            if x < ow - 0.5 && y < oh - 0.5 {
                continue;
            }
            let cell = cells[ty * GRID_DIM + tx];
            if !cell.is_flat() {
                return Some(false);
            }
            let [b, g, r, _] = cell.avg_bgra();
            let (lo, hi) = range.get_or_insert(([b, g, r], [b, g, r]));
            for (c, v) in [b, g, r].into_iter().enumerate() {
                lo[c] = lo[c].min(v);
                hi[c] = hi[c].max(v);
                if hi[c] - lo[c] > 6 {
                    return Some(false);
                }
            }
        }
    }
    range.map(|_| true)
}

#[allow(clippy::too_many_arguments)]
fn analyze_grid_impl(
    cells: &[TileCell; GRID_CELLS],
    right_strip: Option<&[TileCell; STRIP_CELLS]>,
    bottom_strip: Option<&[TileCell; STRIP_CELLS]>,
    right_seam_strip: Option<&[TileCell; STRIP_CELLS]>,
    bottom_seam_strip: Option<&[TileCell; STRIP_CELLS]>,
    old_w: i32,
    old_h: i32,
    new_w: i32,
    new_h: i32,
) -> FrameAnalysis {
    let nw = new_w.max(1) as f32;
    let nh = new_h.max(1) as f32;
    let ow = old_w.max(0) as f32;
    let oh = old_h.max(0) as f32;
    let grew_w = new_w > old_w + 2;
    let grew_h = new_h > old_h + 2;
    let narrow_vertical_only = !grew_w && grew_h && (new_h - old_h) <= 180;

    let mut exposed = ExposedAccumulator::new();
    let mut unexposed_cells = 0usize;
    let mut unexposed_edge_sum = 0u64;
    let mut unexposed_opaque_sum = 0u64;
    let mut unexposed_non_black_sum = 0u64;
    let mut unexposed_samples_total = 0u64;
    let mut unexposed_flat_bins: [([u8; 3], u32, [u64; 3]); 16] = [([0; 3], 0, [0; 3]); 16];
    let mut unexposed_flat_bin_len = 0usize;
    let mut unexposed_fallback_cells = 0usize;
    let mut unexposed_fallback_edge_sum = 0u64;
    let mut unexposed_fallback_opaque_sum = 0u64;
    let mut unexposed_fallback_non_black_sum = 0u64;
    let mut unexposed_fallback_samples_total = 0u64;

    let mut interior_cells = 0usize;
    let mut interior_edge_sum = 0u64;
    let mut quad_edges = [0u64; 4];
    let mut quad_counts = [0u64; 4];

    // Quantized interior color histogram (at most 144 interior tiles).
    let mut bg_bins: [([u8; 3], u32, [u64; 3]); 32] = [([0; 3], 0, [0; 3]); 32];
    let mut bg_bin_len = 0usize;

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

    for ty in 0..GRID_DIM {
        let cell_y_mid = ((ty as f32) + 0.5) * nh / (GRID_DIM as f32);
        let cell_y_hi = ((ty + 1) as f32) * nh / (GRID_DIM as f32);
        for tx in 0..GRID_DIM {
            let cell_x_mid = ((tx as f32) + 0.5) * nw / (GRID_DIM as f32);
            let cell_x_hi = ((tx + 1) as f32) * nw / (GRID_DIM as f32);
            let cell = cells[ty * GRID_DIM + tx];
            let bgra = cell.avg_bgra();
            let op = cell.opaque_count();
            let nb = cell.non_black_count();
            let edges = cell.edge_count();

            hash = fold_cell_hash(hash, cell);

            let in_client_interior =
                (1..GRID_DIM - 1).contains(&tx) && (1..GRID_DIM - 1).contains(&ty);
            let is_interior = (2..GRID_DIM - 2).contains(&tx) && (2..GRID_DIM - 2).contains(&ty);
            if is_interior {
                let q_idx = usize::from(ty >= GRID_DIM / 2) * 2 + usize::from(tx >= GRID_DIM / 2);
                quad_edges[q_idx] += u64::from(edges);
                quad_counts[q_idx] += 1;
                interior_cells += 1;
                interior_edge_sum += u64::from(edges);
                if op >= SUBGRID_SAMPLES_PER_CELL * 3 / 4 {
                    // Prefer low-edge interior cells for the window's true background fill
                    let weight = if cell.is_flat() { 3 } else { 1 };
                    let key = [bgra[0] >> 2, bgra[1] >> 2, bgra[2] >> 2];
                    if let Some(bin) = bg_bins[..bg_bin_len].iter_mut().find(|b| b.0 == key) {
                        bin.1 += weight;
                        bin.2[0] += u64::from(bgra[0]) * u64::from(weight);
                        bin.2[1] += u64::from(bgra[1]) * u64::from(weight);
                        bin.2[2] += u64::from(bgra[2]) * u64::from(weight);
                    } else if bg_bin_len < bg_bins.len() {
                        bg_bins[bg_bin_len] = (
                            key,
                            weight,
                            [
                                u64::from(bgra[0]) * u64::from(weight),
                                u64::from(bgra[1]) * u64::from(weight),
                                u64::from(bgra[2]) * u64::from(weight),
                            ],
                        );
                        bg_bin_len += 1;
                    }
                }
            }

            if (grew_w || grew_h) && in_client_interior {
                let strictly_unexposed =
                    (!grew_w || cell_x_hi <= ow + 0.5) && (!grew_h || cell_y_hi <= oh + 0.5);
                if strictly_unexposed {
                    unexposed_cells += 1;
                    unexposed_edge_sum += u64::from(edges);
                    unexposed_opaque_sum += u64::from(op);
                    unexposed_non_black_sum += u64::from(nb);
                    unexposed_samples_total += u64::from(SUBGRID_SAMPLES_PER_CELL);
                    if cell.is_flat() && op >= SUBGRID_SAMPLES_PER_CELL * 3 / 4 {
                        let key = [bgra[0] >> 3, bgra[1] >> 3, bgra[2] >> 3];
                        if let Some(bin) = unexposed_flat_bins[..unexposed_flat_bin_len]
                            .iter_mut()
                            .find(|b| b.0 == key)
                        {
                            bin.1 += 1;
                            bin.2[0] += u64::from(bgra[0]);
                            bin.2[1] += u64::from(bgra[1]);
                            bin.2[2] += u64::from(bgra[2]);
                        } else if unexposed_flat_bin_len < unexposed_flat_bins.len() {
                            unexposed_flat_bins[unexposed_flat_bin_len] = (
                                key,
                                1,
                                [u64::from(bgra[0]), u64::from(bgra[1]), u64::from(bgra[2])],
                            );
                            unexposed_flat_bin_len += 1;
                        }
                    }
                } else if (!grew_w || cell_x_mid < ow) && (!grew_h || cell_y_mid < oh) {
                    unexposed_fallback_cells += 1;
                    unexposed_fallback_edge_sum += u64::from(edges);
                    unexposed_fallback_opaque_sum += u64::from(op);
                    unexposed_fallback_non_black_sum += u64::from(nb);
                    unexposed_fallback_samples_total += u64::from(SUBGRID_SAMPLES_PER_CELL);
                }
            }
        }
    }

    for strip in [
        right_strip,
        bottom_strip,
        right_seam_strip,
        bottom_seam_strip,
    ]
    .into_iter()
    .flatten()
    {
        for &c in strip {
            hash = fold_cell_hash(hash, c);
        }
    }

    if !grew_w && !grew_h {
        for ty in 2..GRID_DIM - 2 {
            for tx in 2..GRID_DIM - 2 {
                exposed.push(cells[ty * GRID_DIM + tx]);
            }
        }
    } else {
        let mut visited = [false; GRID_CELLS];

        if grew_w {
            let (strict_x, deep_x) = select_strict_2d_axis_mask(old_w, new_w);
            if strict_x != 0 {
                let y_range = if deep_x {
                    2..GRID_DIM - 2
                } else {
                    1..GRID_DIM - 1
                };
                for ty in y_range {
                    for tx in 0..GRID_DIM {
                        if (strict_x & (1u16 << tx)) != 0 {
                            let idx = ty * GRID_DIM + tx;
                            if !visited[idx] {
                                visited[idx] = true;
                                exposed.push(cells[idx]);
                            }
                        }
                    }
                }
            } else if let Some(strip) = right_strip {
                for &cell in strip {
                    exposed.push(cell);
                }
            } else {
                let x_mask = select_fallback_axis_mask(old_w, new_w);
                for ty in 1..GRID_DIM - 1 {
                    for tx in 0..GRID_DIM {
                        if (x_mask & (1u16 << tx)) != 0 {
                            let idx = ty * GRID_DIM + tx;
                            if !visited[idx] {
                                visited[idx] = true;
                                exposed.push(cells[idx]);
                            }
                        }
                    }
                }
            }
        }

        if grew_h {
            let (strict_y, deep_y) = select_strict_2d_axis_mask(old_h, new_h);
            if strict_y != 0 {
                let x_range = if deep_y {
                    2..GRID_DIM - 2
                } else {
                    1..GRID_DIM - 1
                };
                for ty in 0..GRID_DIM {
                    if (strict_y & (1u16 << ty)) != 0 {
                        for tx in x_range.clone() {
                            let idx = ty * GRID_DIM + tx;
                            if !visited[idx] {
                                visited[idx] = true;
                                exposed.push(cells[idx]);
                            }
                        }
                    }
                }
            } else if let Some(strip) = bottom_strip {
                for &cell in strip {
                    exposed.push(cell);
                }
            } else {
                let y_mask = select_fallback_axis_mask(old_h, new_h);
                for ty in 0..GRID_DIM {
                    if (y_mask & (1u16 << ty)) != 0 {
                        for tx in 1..GRID_DIM - 1 {
                            let idx = ty * GRID_DIM + tx;
                            if !visited[idx] {
                                visited[idx] = true;
                                exposed.push(cells[idx]);
                            }
                        }
                    }
                }
            }
        }
    }

    let mut worst = WorstBands {
        opaque_ratio: 1.0,
        non_black_ratio: 1.0,
        dark_flat_ratio: 0.0,
        dark_bgr: None,
        is_seam: false,
    };
    // Hash strips in order and keep the first band on equal dark ratios.
    let cols = BandScan {
        axis: Axis::Width,
        grew: grew_w,
        old: ow,
        new: nw,
        outer: right_strip,
        seam: right_seam_strip,
    }
    .scan(cells, &mut exposed.hash, &mut worst);
    let rows = BandScan {
        axis: Axis::Height,
        grew: grew_h,
        old: oh,
        new: nh,
        outer: bottom_strip,
        seam: bottom_seam_strip,
    }
    .scan(cells, &mut exposed.hash, &mut worst);

    let worst_band_opaque_ratio = worst.opaque_ratio;
    let worst_band_non_black_ratio = worst.non_black_ratio;
    let worst_band_dark_flat_ratio = worst.dark_flat_ratio;
    let worst_band_dark_bgr = worst.dark_bgr;
    let worst_band_is_seam = worst.is_seam;

    if unexposed_cells == 0 {
        unexposed_cells = unexposed_fallback_cells;
        unexposed_edge_sum = unexposed_fallback_edge_sum;
        unexposed_opaque_sum = unexposed_fallback_opaque_sum;
        unexposed_non_black_sum = unexposed_fallback_non_black_sum;
        unexposed_samples_total = unexposed_fallback_samples_total;
    }

    let exposed_cells = exposed.cells;
    let agg_opaque_ratio = if exposed.samples_total > 0 {
        exposed.opaque_sum as f32 / exposed.samples_total as f32
    } else {
        0.0
    };
    let exposed_opaque_ratio = if exposed_cells > 0 {
        agg_opaque_ratio.min(worst_band_opaque_ratio)
    } else {
        0.0
    };
    // Keep aggregate `exposed_non_black_ratio` separate from `worst_band_non_black_ratio`
    // so localized pure-black outer margins on centered #000000 OLED pages do not zero out
    // the aggregate ratio before `evaluate_frame_analysis` checks the OLED exception.
    let exposed_non_black_ratio = if exposed.samples_total > 0 {
        exposed.non_black_sum as f32 / exposed.samples_total as f32
    } else {
        0.0
    };
    let exposed_flat_ratio = if exposed_cells > 0 {
        exposed.flat_count as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let agg_dark_flat_ratio = if exposed_cells > 0 {
        exposed.dark_flat_count as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let exposed_dark_flat_ratio = if exposed_cells > 0 {
        agg_dark_flat_ratio.max(worst_band_dark_flat_ratio)
    } else {
        0.0
    };
    let exposed_dominant_flat_count = exposed.flat_bins[..exposed.flat_bin_len]
        .iter()
        .map(|b| b.1)
        .max()
        .unwrap_or(0);
    let exposed_dominant_flat_ratio = if exposed_cells > 0 {
        exposed_dominant_flat_count as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let exposed_edge_density = if exposed_cells > 0 {
        exposed.edge_sum as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let unexposed_edge_density = if unexposed_cells > 0 {
        unexposed_edge_sum as f32 / unexposed_cells as f32
    } else {
        0.0
    };
    let unexposed_opaque_ratio = if unexposed_samples_total > 0 {
        unexposed_opaque_sum as f32 / unexposed_samples_total as f32
    } else {
        1.0
    };
    let unexposed_non_black_ratio = if unexposed_samples_total > 0 {
        unexposed_non_black_sum as f32 / unexposed_samples_total as f32
    } else {
        1.0
    };
    let unexposed_bg_bgr = unexposed_flat_bins[..unexposed_flat_bin_len]
        .iter()
        .max_by_key(|b| b.1)
        .filter(|b| b.1 >= 2)
        .map(|b| {
            let w = u64::from(b.1);
            [(b.2[0] / w) as u8, (b.2[1] / w) as u8, (b.2[2] / w) as u8]
        });
    let interior_edge_density = if interior_cells > 0 {
        interior_edge_sum as f32 / interior_cells as f32
    } else {
        0.0
    };

    let exp_color_spread = if exposed.opaque_cells > 0 {
        (exposed.max_bgr[0] - exposed.min_bgr[0])
            .max(exposed.max_bgr[1] - exposed.min_bgr[1])
            .max(exposed.max_bgr[2] - exposed.min_bgr[2])
    } else {
        0
    };
    let exposed_all_same_color = exposed.opaque_cells > 0 && exp_color_spread <= 6;
    let exposed_blank = is_exposed_blank(cells, (ow, oh), (nw, nh))
        .unwrap_or(exposed_all_same_color && exposed_flat_ratio >= 0.98);
    let dark_band_in_page = worst_band_dark_bgr.is_some_and(|band| {
        unexposed_flat_bins[..unexposed_flat_bin_len]
            .iter()
            .any(|&(_, n, sum)| {
                (0..3).all(|c| (sum[c] / u64::from(n)).abs_diff(u64::from(band[c])) <= 12)
            })
    });
    let exposed_color_bgr = if exposed.opaque_cells > 0 {
        [
            (exposed.color_sum[0] / exposed.opaque_cells as u64) as u8,
            (exposed.color_sum[1] / exposed.opaque_cells as u64) as u8,
            (exposed.color_sum[2] / exposed.opaque_cells as u64) as u8,
        ]
    } else {
        [0, 0, 0]
    };

    let dominant_interior_bgra = bg_bins[..bg_bin_len]
        .iter()
        .max_by_key(|b| b.1)
        .filter(|b| b.1 > 0)
        .map(|b| {
            let w = u64::from(b.1);
            [
                (b.2[0] / w) as u8,
                (b.2[1] / w) as u8,
                (b.2[2] / w) as u8,
                255,
            ]
        });

    let mut quadrant_edges = [0.0f32; 4];
    for i in 0..4 {
        if quad_counts[i] > 0 {
            quadrant_edges[i] = quad_edges[i] as f32 / quad_counts[i] as f32;
        }
    }

    let dw = new_w.saturating_sub(old_w);
    let dh = new_h.saturating_sub(old_h);
    let exposed_span_px = dw.max(dh);
    let narrow_marginal_strip = (grew_w || grew_h)
        && dw <= 300
        && dh <= 300
        && dw.saturating_mul(3) < new_w
        && dh.saturating_mul(3) < new_h;

    let edge_bands = dominant_interior_bgra.map(|bg| extract_safe_edge_bands(cells, bg));

    FrameAnalysis {
        exposed_cells,
        exposed_opaque_ratio,
        exposed_non_black_ratio,
        exposed_flat_ratio,
        exposed_dark_flat_ratio,
        exposed_dominant_flat_ratio,
        exposed_all_same_color,
        exposed_color_bgr,
        exposed_edge_density,
        unexposed_edge_density,
        unexposed_opaque_ratio,
        unexposed_non_black_ratio,
        unexposed_bg_bgr,
        worst_band_opaque_ratio,
        worst_band_non_black_ratio,
        worst_band_dark_flat_ratio,
        worst_band_dark_bgr,
        worst_band_is_seam,
        dark_cols: cols.dark,
        dark_rows: rows.dark,
        seam_dark_cols: cols.seam_dark,
        seam_dark_rows: rows.seam_dark,
        max_contiguous_dark_px: cols.max_contiguous_dark_px.max(rows.max_contiguous_dark_px),
        exposed_span_px,
        interior_edge_density,
        quadrant_edges,
        dominant_interior_bgra,
        edge_bands,
        content_hash: hash,
        exposed_blank,
        dark_band_in_page,
        exposed_hash: exposed.hash,
        narrow_vertical_only,
        narrow_marginal_strip,
        large_horizontal_growth: dw > 300,
        large_vertical_growth: dh > 300,
    }
}

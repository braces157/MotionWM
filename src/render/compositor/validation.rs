//! GPU compute-shader frame validation and adaptive per-application repaint profiling.
//!
//! Uses a D3D11 `cs_5_0` compute shader (compiled once via inbox `d3dcompiler_47.dll`,
//! with automatic CPU-grid fallback) to analyze a 16x16 tile grid (9,216 pixels)
//! across each captured WGC frame on the GPU and read back 4 KiB asynchronously
//! via double-buffered `D3D11_MAP_FLAG_DO_NOT_WAIT` staging buffers.
//!
//! Detects:
//! - Unpainted `alpha == 0` DXGI/DirectComposition strips
//! - Flat dark unpainted resize gutters (`#000000`, Electron `#171820`)
//! - Flat gray, purple, or arbitrary-color unpainted Chromium/Electron panes
//! - Partial half/quadrant painting (e.g. left half painted, right half blank)
//! - Stale pre-reversal frames vs freshly reflowed UI via 64-bit structural hashes
//! - Robust interior background color (excluding borders, titlebars, and corners)

use std::collections::HashMap;

use crate::render::compositor::diagnostics::RejectReason;

pub const GRID_DIM: usize = 16;
pub const GRID_CELLS: usize = GRID_DIM * GRID_DIM;
pub(super) const REFLOW_DIM: usize = GRID_DIM / 2;
pub const STRIP_CELLS: usize = GRID_DIM;
/// 256 full-grid cells + 16 right outer-edge/strip + 16 bottom outer-edge/strip
/// + 16 right seam-band + 16 bottom seam-band = 320 cells (5 KiB per slot).
pub const RESIZE_GRID_CELLS: usize = GRID_CELLS + STRIP_CELLS * 4;
const SUBGRID_SAMPLES_PER_CELL: u32 = 36; // 6x6 samples per tile
const FLAT_SPREAD_MAX: u32 = 4;
const NS_PER_MS: u64 = 1_000_000;

/// Full 16x16 grid plus dedicated GPU-sampled outer-edge and seam resize strips.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ResizeGridResult {
    pub full: [TileCell; GRID_CELLS],
    pub right_strip: [TileCell; STRIP_CELLS],
    pub bottom_strip: [TileCell; STRIP_CELLS],
    pub right_seam_strip: [TileCell; STRIP_CELLS],
    pub bottom_seam_strip: [TileCell; STRIP_CELLS],
    pub has_right_strip: bool,
    pub has_bottom_strip: bool,
    pub has_right_seam: bool,
    pub has_bottom_seam: bool,
}

impl Default for ResizeGridResult {
    fn default() -> Self {
        Self {
            full: [TileCell::default(); GRID_CELLS],
            right_strip: [TileCell::default(); STRIP_CELLS],
            bottom_strip: [TileCell::default(); STRIP_CELLS],
            right_seam_strip: [TileCell::default(); STRIP_CELLS],
            bottom_seam_strip: [TileCell::default(); STRIP_CELLS],
            has_right_strip: false,
            has_bottom_strip: false,
            has_right_seam: false,
            has_bottom_seam: false,
        }
    }
}

/// Per-cell summary written by the D3D11 compute shader (or CPU fallback).
/// Layout matches `struct TileCell { uint w0; uint w1; uint w2; uint w3; };` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct TileCell {
    /// Low 16: `opaque_count` (0..=36), High 16: `non_black_count` (0..=36).
    pub w0: u32,
    /// Low 16: `edge_count` (adjacent diffs >= 10), High 16: `max_channel_spread` (0..=255).
    pub w1: u32,
    /// Packed average BGRA: `b | (g << 8) | (r << 16) | (a << 24)`.
    pub w2: u32,
    /// Low 8: `min_luma`, 8..16: `max_luma`, 16..24: `avg_chroma`, 24..32: reserved.
    pub w3: u32,
}

impl TileCell {
    #[allow(clippy::too_many_arguments)]
    pub fn from_stats(
        opaque_count: u16,
        non_black_count: u16,
        edge_count: u16,
        spread: u16,
        avg_bgra: [u8; 4],
        min_luma: u8,
        max_luma: u8,
        chroma: u8,
    ) -> Self {
        Self {
            w0: u32::from(opaque_count) | (u32::from(non_black_count) << 16),
            w1: u32::from(edge_count) | (u32::from(spread) << 16),
            w2: u32::from(avg_bgra[0])
                | (u32::from(avg_bgra[1]) << 8)
                | (u32::from(avg_bgra[2]) << 16)
                | (u32::from(avg_bgra[3]) << 24),
            w3: u32::from(min_luma) | (u32::from(max_luma) << 8) | (u32::from(chroma) << 16),
        }
    }

    #[inline]
    pub fn opaque_count(self) -> u32 {
        self.w0 & 0xFFFF
    }

    #[inline]
    pub fn non_black_count(self) -> u32 {
        self.w0 >> 16
    }

    #[inline]
    pub fn edge_count(self) -> u32 {
        self.w1 & 0xFFFF
    }

    #[inline]
    pub fn spread(self) -> u32 {
        self.w1 >> 16
    }

    #[inline]
    pub fn avg_bgra(self) -> [u8; 4] {
        [
            (self.w2 & 0xFF) as u8,
            ((self.w2 >> 8) & 0xFF) as u8,
            ((self.w2 >> 16) & 0xFF) as u8,
            ((self.w2 >> 24) & 0xFF) as u8,
        ]
    }

    #[inline]
    pub fn is_flat(self) -> bool {
        self.spread() <= FLAT_SPREAD_MAX && self.edge_count() == 0
    }
}

/// Safe uniform background colors sampled per vertical band (for horizontal growth)
/// and per horizontal column band (for vertical growth). Only genuinely low-edge,
/// low-spread uniform background cells contribute; text/icon cells fall back to
/// `dominant_interior_bgra` so text is never smeared into large regions.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct SafeEdgeBands {
    pub right_bands: [[u8; 4]; GRID_DIM],
    pub bottom_bands: [[u8; 4]; GRID_DIM],
    pub reflow_colors: [[u8; 4]; REFLOW_DIM * REFLOW_DIM],
}

/// Complete structural summary derived from a 16x16 frame grid plus exposed bands.
#[derive(Copy, Clone, Debug)]
pub struct FrameAnalysis {
    pub exposed_cells: usize,
    pub exposed_opaque_ratio: f32,
    pub exposed_non_black_ratio: f32,
    pub exposed_flat_ratio: f32,
    pub exposed_dark_flat_ratio: f32,
    pub exposed_dominant_flat_ratio: f32,
    pub exposed_all_same_color: bool,
    pub exposed_color_bgr: [u8; 3],
    pub exposed_edge_density: f32,
    pub unexposed_edge_density: f32,
    pub unexposed_opaque_ratio: f32,
    pub unexposed_non_black_ratio: f32,
    pub unexposed_bg_bgr: Option<[u8; 3]>,
    pub worst_band_opaque_ratio: f32,
    pub worst_band_non_black_ratio: f32,
    pub worst_band_dark_flat_ratio: f32,
    pub worst_band_dark_bgr: Option<[u8; 3]>,
    pub worst_band_is_seam: bool,
    pub dark_cols: u16,
    pub dark_rows: u16,
    pub seam_dark_cols: u16,
    pub seam_dark_rows: u16,
    pub max_contiguous_dark_px: i32,
    pub exposed_span_px: i32,
    pub interior_edge_density: f32,
    pub quadrant_edges: [f32; 4], // TL, TR, BL, BR
    pub dominant_interior_bgra: Option<[u8; 4]>,
    pub edge_bands: Option<SafeEdgeBands>,
    pub content_hash: u64,
    pub exposed_hash: u64,
    pub narrow_vertical_only: bool,
    pub narrow_marginal_strip: bool,
    pub large_horizontal_growth: bool,
    pub large_vertical_growth: bool,
}

impl FrameAnalysis {
    /// Evidence for a painted dark outer margin on two-tile reflows.
    /// A painted toolbar above a blank pane cannot satisfy all four quadrants.
    pub(super) fn painted_margin_preview(&self) -> bool {
        !self.worst_band_is_seam && self.has_painted_quadrants()
    }

    fn painted_oled_content(&self) -> bool {
        self.exposed_opaque_ratio >= 0.99
            && self.worst_band_opaque_ratio >= 0.99
            && self
                .unexposed_bg_bgr
                .is_some_and(|bg| bg.iter().all(|&c| c <= 6))
            && self
                .worst_band_dark_bgr
                .is_some_and(|bg| bg.iter().all(|&c| c <= 6))
            && !self.worst_band_is_seam
            && self.exposed_flat_ratio <= 0.55
            && self.quadrant_edges.iter().all(|&q| q >= 2.)
    }

    pub(super) fn painted_oled_preview(&self) -> bool {
        self.large_horizontal_growth
            && !self.large_vertical_growth
            && self.painted_oled_content()
            && self.seam_dark_cols == 0
            && self.seam_dark_rows == 0
            && self.max_contiguous_dark_px <= self.exposed_span_px / 6
            && self.exposed_non_black_ratio >= 0.05
            && self.exposed_edge_density >= 2.
    }

    // A tall OLED page can have very little nonblack area along a text
    // baseline. Require detail in every row and quadrant, including content
    // in the darkest strip. A blank bottom pane or solid seam fails here.
    pub(super) fn painted_tall_browser_preview(&self) -> bool {
        self.large_vertical_growth
            && !self.large_horizontal_growth
            && self.painted_oled_content()
            && self.worst_band_non_black_ratio > 0.
            && self.dark_rows == 0
            && self.max_contiguous_dark_px == 0
            && self.exposed_non_black_ratio >= 0.08
            && self.exposed_edge_density >= 4.
    }

    pub(super) fn painted_wide_browser_preview(&self) -> bool {
        self.painted_oled_preview()
            && self.worst_band_non_black_ratio > 0.05
            && self.dark_cols & (1 << (GRID_DIM - 1)) == 0
            && self.exposed_edge_density >= 4.
    }

    pub(super) fn painted_horizontal_preview(&self) -> bool {
        let [tl, tr, bl, br] = self.quadrant_edges;
        self.large_horizontal_growth
            && !self.large_vertical_growth
            && self.seam_dark_cols == 0
            && self.seam_dark_rows == 0
            && !self.worst_band_is_seam
            && self.worst_band_opaque_ratio >= 0.99
            && self.worst_band_non_black_ratio >= 0.95
            && self.exposed_opaque_ratio >= 0.99
            && self.exposed_non_black_ratio >= 0.95
            && self.max_contiguous_dark_px <= self.exposed_span_px / 4
            && tl >= 1.0
            && tr >= 1.0
            && tr >= tl * 0.5
            && (br >= 0.8 || (bl <= 0.25 && br <= 0.25))
            && self
                .unexposed_bg_bgr
                .zip(self.worst_band_dark_bgr)
                .is_some_and(|(bg, margin)| bgr_matches_close(bg, margin, 8))
    }

    pub(super) fn matches_cached_seam(
        &self,
        cached_edges: f32,
        cached_dark_cols: u16,
        cached_dark_rows: u16,
    ) -> bool {
        self.worst_band_is_seam
            && (self.seam_dark_cols != 0 || self.seam_dark_rows != 0)
            && (self.seam_dark_cols & !cached_dark_cols) == 0
            && (self.seam_dark_rows & !cached_dark_rows) == 0
            && self.worst_band_opaque_ratio >= 0.99
            && self.worst_band_non_black_ratio >= 0.95
            && self.max_contiguous_dark_px <= self.exposed_span_px / 6
            && self.exposed_flat_ratio <= 0.65
            && cached_edges >= 1.0
            && (self.interior_edge_density - cached_edges).abs() <= cached_edges * 0.10
            && self.has_painted_quadrants()
    }

    fn has_painted_quadrants(&self) -> bool {
        self.exposed_opaque_ratio >= 0.99
            && self.exposed_non_black_ratio >= 0.95
            && self.exposed_flat_ratio <= 0.80
            && self.exposed_edge_density >= 1.0
            && self.quadrant_edges.iter().all(|&edges| edges >= 0.8)
            && self.max_contiguous_dark_px <= self.exposed_span_px / 3
            && self
                .unexposed_bg_bgr
                .zip(self.worst_band_dark_bgr)
                .is_some_and(|(bg, margin)| bgr_matches_close(bg, margin, 8))
    }
}

/// Extracts safe uniform background continuation bands from the 16x16 GPU grid.
///
/// Any row or column lacking genuinely uniform, low-edge background cells falls back
/// strictly to `fallback_bg`, preventing text, icons, scrollbars, or images from
/// smearing into growing regions.
pub fn extract_safe_edge_bands(
    cells: &[TileCell; GRID_CELLS],
    fallback_bg: [u8; 4],
) -> SafeEdgeBands {
    let fallback = [fallback_bg[0], fallback_bg[1], fallback_bg[2], 255];
    let fallback_bright = fallback[0].max(fallback[1]).max(fallback[2]);
    let is_uniform_bg = |c: TileCell| -> bool {
        if c.opaque_count() < 30 || c.edge_count() > 4 || c.spread() > 14 {
            return false;
        }
        // Allow genuine dark OLED / dark-mode backgrounds (`#08080c`, `#0b0a0f`), while
        // still rejecting uninitialized pure `[0, 0, 0]` black inside bright/medium apps.
        let bg = c.avg_bgra();
        let max_ch = bg[0].max(bg[1]).max(bg[2]);
        max_ch > 0 || fallback_bright < 16
    };
    let color_dist = |a: [u8; 4], b: [u8; 4]| -> u32 {
        u32::from(a[0].abs_diff(b[0]))
            + u32::from(a[1].abs_diff(b[1]))
            + u32::from(a[2].abs_diff(b[2]))
    };
    let pick_dominant = |samples: &[[u8; 4]], min_agree: usize| -> Option<[u8; 4]> {
        if samples.len() < min_agree {
            return None;
        }
        let mut best_count = 0usize;
        let mut best_sum = [0u32; 3];
        for &cand in samples {
            let mut count = 0usize;
            let mut sum = [0u32; 3];
            for &other in samples {
                if color_dist(cand, other) <= 18 {
                    count += 1;
                    sum[0] += u32::from(other[0]);
                    sum[1] += u32::from(other[1]);
                    sum[2] += u32::from(other[2]);
                }
            }
            if count > best_count {
                best_count = count;
                best_sum = sum;
            }
        }
        if best_count >= min_agree {
            let n = best_count as u32;
            Some([
                (best_sum[0] / n) as u8,
                (best_sum[1] / n) as u8,
                (best_sum[2] / n) as u8,
                255,
            ])
        } else {
            None
        }
    };

    let mut right_bands = [fallback; GRID_DIM];
    for (gy, dst) in right_bands.iter_mut().enumerate() {
        // Prioritize the uniform interior columns closest to the growing right seam (`11..15`
        // for body rows, `6..14` for top/bottom chrome) so subtle gradients/accents deeper
        // inside the window never create a visible color step at the growing edge; fall back
        // to `8..15` (`4..14` for chrome) if the edge-adjacent strip contains dense text/UI.
        let (near_range, wide_range) = if gy == 0 || gy == GRID_DIM - 1 {
            (6..14, 4..14)
        } else {
            (11..15, 8..15)
        };
        let mut samples = [[0u8; 4]; GRID_DIM];
        let mut len = 0usize;
        for gx in near_range {
            let c = cells[gy * GRID_DIM + gx];
            if is_uniform_bg(c) {
                let bg = c.avg_bgra();
                samples[len] = [bg[0], bg[1], bg[2], 255];
                len += 1;
            }
        }
        if let Some(color) = pick_dominant(&samples[..len], 2) {
            *dst = color;
            continue;
        }
        len = 0;
        for gx in wide_range {
            let c = cells[gy * GRID_DIM + gx];
            if is_uniform_bg(c) {
                let bg = c.avg_bgra();
                samples[len] = [bg[0], bg[1], bg[2], 255];
                len += 1;
            }
        }
        if let Some(color) = pick_dominant(&samples[..len], 2) {
            *dst = color;
        }
    }

    let mut bottom_bands = [fallback; GRID_DIM];
    for (gx, dst) in bottom_bands.iter_mut().enumerate() {
        // Prioritize rows closest to the growing bottom seam (`11..15`, avoiding bottom
        // status bar row 15), falling back to `8..15` when lower rows contain text.
        let mut samples = [[0u8; 4]; GRID_DIM];
        let mut len = 0usize;
        for gy in 11..15 {
            let c = cells[gy * GRID_DIM + gx];
            if is_uniform_bg(c) {
                let bg = c.avg_bgra();
                samples[len] = [bg[0], bg[1], bg[2], 255];
                len += 1;
            }
        }
        if let Some(color) = pick_dominant(&samples[..len], 2) {
            *dst = color;
            continue;
        }
        len = 0;
        for gy in 8..15 {
            let c = cells[gy * GRID_DIM + gx];
            if is_uniform_bg(c) {
                let bg = c.avg_bgra();
                samples[len] = [bg[0], bg[1], bg[2], 255];
                len += 1;
            }
        }
        if let Some(color) = pick_dominant(&samples[..len], 2) {
            *dst = color;
        }
    }

    // Suppress isolated 1-band outliers so a stray blank cell between text lines never stripes.
    let smooth_spikes = |bands: &mut [[u8; 4]; GRID_DIM]| {
        let orig = *bands;
        for i in 1..(GRID_DIM - 1) {
            if color_dist(orig[i - 1], orig[i + 1]) <= 18 && color_dist(orig[i], orig[i - 1]) > 24 {
                bands[i] = orig[i - 1];
            }
        }
    };
    smooth_spikes(&mut right_bands);
    smooth_spikes(&mut bottom_bands);

    // Average 2x2 blocks from the existing readback. The reflow backdrop
    // carries only broad colors, never a second copy of the UI.
    let reflow_colors = std::array::from_fn(|i| {
        let tl = (i / REFLOW_DIM) * 2 * GRID_DIM + (i % REFLOW_DIM) * 2;
        let colors = [tl, tl + 1, tl + GRID_DIM, tl + GRID_DIM + 1].map(|n| {
            if cells[n].opaque_count() >= 30 {
                cells[n].avg_bgra()
            } else {
                fallback
            }
        });
        let mut color = fallback;
        for c in 0..3 {
            let avg = colors.iter().map(|p| u16::from(p[c])).sum::<u16>() / 4;
            color[c] = ((avg + u16::from(fallback[c])) / 2) as u8;
        }
        color
    });
    SafeEdgeBands {
        right_bands,
        bottom_bands,
        reflow_colors,
    }
}

/// Verdict produced by [`evaluate_frame_analysis`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum FrameVerdict {
    Valid,
    /// Flat uniform region that looks suspiciously unpainted on a rich UI app,
    /// but may legitimately belong to a blank document / static pane if quiescent.
    SuspectFlat(RejectReason),
    /// Hard rejection (transparent alpha==0 or unpainted pure black / dark Electron gutter).
    Rejected(RejectReason),
}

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

fn bgr_matches_close(a: [u8; 3], b: [u8; 3], max_diff: u8) -> bool {
    a[0].abs_diff(b[0]) <= max_diff
        && a[1].abs_diff(b[1]) <= max_diff
        && a[2].abs_diff(b[2]) <= max_diff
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

    // Hierarchical band inspection: independently check outer edge strips, inner seam
    // bands, AND every exposed 2D grid column/row so no localized transparent hole,
    // black edge, or seam gap can ever be diluted by aggregate interior averages.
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
    let mut worst = WorstBands {
        opaque_ratio: 1.0,
        non_black_ratio: 1.0,
        dark_flat_ratio: 0.0,
        dark_bgr: None,
        is_seam: false,
    };
    let mut max_contiguous_dark_px = 0i32;
    let mut dark_cols = 0u16;
    for tx in 0..GRID_DIM {
        if summarize_band((2..GRID_DIM - 2).map(|ty| cells[ty * GRID_DIM + tx]))
            .is_some_and(|b| b.dark_flat_ratio >= 0.85)
        {
            dark_cols |= 1u16 << tx;
        }
    }
    let mut dark_rows = 0u16;
    for ty in 0..GRID_DIM {
        if summarize_band((2..GRID_DIM - 2).map(|tx| cells[ty * GRID_DIM + tx]))
            .is_some_and(|b| b.dark_flat_ratio >= 0.85)
        {
            dark_rows |= 1u16 << ty;
        }
    }
    let mut seam_dark_cols = 0u16;
    let mut seam_dark_rows = 0u16;

    if grew_w {
        let cell_w = nw / (GRID_DIM as f32);
        if let Some(strip) = right_strip {
            for &c in strip {
                exposed.hash = fold_cell_hash(exposed.hash, c);
            }
            if let Some(b) = summarize_band(strip.iter().copied()) {
                worst.observe(b, false);
            }
        }
        if let Some(strip) = right_seam_strip {
            for &c in strip {
                exposed.hash = fold_cell_hash(exposed.hash, c);
            }
            if let Some(b) = summarize_band(strip.iter().copied()) {
                worst.observe(b, true);
                if b.dark_flat_ratio >= 0.85 || b.non_black_ratio <= 0.05 {
                    let seam_pad = 8.0f32.min((nw - ow) / 8.0);
                    let seam_w = ((nw - ow) / 4.0).clamp(1.0, 200.0);
                    let center_x = (ow + seam_pad + seam_w * 0.5).min(nw - 1.0);
                    let tx = ((center_x / cell_w) as usize).min(GRID_DIM - 1);
                    seam_dark_cols |= 1u16 << tx;
                }
            }
        }
        // Inspect every exposed column (including outer columns 14..15 and seam column)
        // across client-interior rows (skipping titlebar/status bar/rounded corners).
        let mut dark_run_cols = 0i32;
        for tx in 0..GRID_DIM {
            let cell_x_lo = (tx as f32) * cell_w;
            if cell_x_lo >= ow {
                if let Some(b) =
                    summarize_band((2..GRID_DIM - 2).map(|ty| cells[ty * GRID_DIM + tx]))
                {
                    let is_seam_col = cell_x_lo < ow + cell_w;
                    // On narrow/outer-only checks where GPU strips were provided, inspect all
                    // interior columns cleanly; on `analyze_tile_grid` without strips (synthetic
                    // tests), keep outer chrome cols (tx >= 14) out of dark-flat false triggers
                    // unless a real GPU strip is present, while ALWAYS checking opacity & pure black.
                    if right_strip.is_some() || tx < GRID_DIM - 2 {
                        worst.observe(b, is_seam_col);
                        if is_seam_col && (b.dark_flat_ratio >= 0.85 || b.non_black_ratio <= 0.05) {
                            seam_dark_cols |= 1u16 << tx;
                        }
                        if b.dark_flat_ratio >= 0.85 {
                            dark_run_cols += 1;
                            max_contiguous_dark_px = max_contiguous_dark_px
                                .max((dark_run_cols as f32 * cell_w).round() as i32);
                        } else {
                            dark_run_cols = 0;
                        }
                    } else {
                        worst.observe_alpha_and_black(b);
                    }
                }
            } else {
                dark_run_cols = 0;
            }
        }
    }

    if grew_h {
        let cell_h = nh / (GRID_DIM as f32);
        if let Some(strip) = bottom_strip {
            for &c in strip {
                exposed.hash = fold_cell_hash(exposed.hash, c);
            }
            if let Some(b) = summarize_band(strip.iter().copied()) {
                worst.observe(b, false);
            }
        }
        if let Some(strip) = bottom_seam_strip {
            for &c in strip {
                exposed.hash = fold_cell_hash(exposed.hash, c);
            }
            if let Some(b) = summarize_band(strip.iter().copied()) {
                worst.observe(b, true);
                if b.dark_flat_ratio >= 0.85 || b.non_black_ratio <= 0.05 {
                    let seam_pad = 8.0f32.min((nh - oh) / 8.0);
                    let seam_h = ((nh - oh) / 4.0).clamp(1.0, 200.0);
                    let center_y = (oh + seam_pad + seam_h * 0.5).min(nh - 1.0);
                    let ty = ((center_y / cell_h) as usize).min(GRID_DIM - 1);
                    seam_dark_rows |= 1u16 << ty;
                }
            }
        }
        let mut dark_run_rows = 0i32;
        for ty in 0..GRID_DIM {
            let cell_y_lo = (ty as f32) * cell_h;
            if cell_y_lo >= oh {
                if let Some(b) =
                    summarize_band((2..GRID_DIM - 2).map(|tx| cells[ty * GRID_DIM + tx]))
                {
                    let is_seam_row = cell_y_lo < oh + cell_h;
                    if bottom_strip.is_some() || ty < GRID_DIM - 2 {
                        worst.observe(b, is_seam_row);
                        if is_seam_row && (b.dark_flat_ratio >= 0.85 || b.non_black_ratio <= 0.05) {
                            seam_dark_rows |= 1u16 << ty;
                        }
                        if b.dark_flat_ratio >= 0.85 {
                            dark_run_rows += 1;
                            max_contiguous_dark_px = max_contiguous_dark_px
                                .max((dark_run_rows as f32 * cell_h).round() as i32);
                        } else {
                            dark_run_rows = 0;
                        }
                    } else {
                        worst.observe_alpha_and_black(b);
                    }
                }
            } else {
                dark_run_rows = 0;
            }
        }
    }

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
        dark_cols,
        dark_rows,
        seam_dark_cols,
        seam_dark_rows,
        max_contiguous_dark_px,
        exposed_span_px,
        interior_edge_density,
        quadrant_edges,
        dominant_interior_bgra,
        edge_bands,
        content_hash: hash,
        exposed_hash: exposed.hash,
        narrow_vertical_only,
        narrow_marginal_strip,
        large_horizontal_growth: dw > 300,
        large_vertical_growth: dh > 300,
    }
}

fn is_dark_blank_bgr(bgr: [u8; 3]) -> bool {
    let max = bgr[0].max(bgr[1]).max(bgr[2]);
    let min = bgr[0].min(bgr[1]).min(bgr[2]);
    max <= 48 && (max - min) <= 32
}

/// Monotonic high-water tracker for multi-stage Electron/Chromium repaints so
/// newly painting panes extend stability while oscillating cursors/spinners do not.
#[derive(Copy, Clone, Debug)]
pub struct StructuralPeak {
    pub quadrant_edges: [f32; 4],
    pub exposed_edge_density: f32,
    pub interior_edge_density: f32,
    pub min_exposed_flat_ratio: f32,
    pub initial_bg: Option<[u8; 4]>,
    pub last_bg: Option<[u8; 4]>,
    pub resets: u32,
}

impl StructuralPeak {
    pub fn from_analysis(a: &FrameAnalysis) -> Self {
        Self {
            quadrant_edges: a.quadrant_edges,
            exposed_edge_density: a.exposed_edge_density,
            interior_edge_density: a.interior_edge_density,
            min_exposed_flat_ratio: a.exposed_flat_ratio,
            initial_bg: a.dominant_interior_bgra,
            last_bg: a.dominant_interior_bgra,
            resets: 0,
        }
    }

    /// Updates monotonic high-water marks from `curr` and returns `true` only when
    /// `curr` represents genuine new UI painting beyond any previously observed peak
    /// (including native-DPI text/sidebar sharpening after `WM_DPICHANGED`).
    pub fn observe_growth(&mut self, curr: &FrameAnalysis) -> bool {
        if self.resets >= 2 {
            return false;
        }
        let mut grew = false;
        if curr.exposed_flat_ratio <= self.min_exposed_flat_ratio - 0.08 {
            self.min_exposed_flat_ratio = curr.exposed_flat_ratio;
            grew = true;
        }
        if curr.exposed_edge_density >= self.exposed_edge_density + 0.55
            && curr.exposed_edge_density >= self.exposed_edge_density * 1.18
        {
            self.exposed_edge_density = curr.exposed_edge_density;
            grew = true;
        }
        if curr.interior_edge_density >= self.interior_edge_density + 0.50
            && curr.interior_edge_density >= self.interior_edge_density * 1.18
        {
            self.interior_edge_density = curr.interior_edge_density;
            grew = true;
        }
        for i in 0..4 {
            let p = self.quadrant_edges[i];
            let c = curr.quadrant_edges[i];
            if c >= p + 0.60 && c >= p * 1.20 {
                self.quadrant_edges[i] = c;
                grew = true;
            }
        }
        let differs = |a: [u8; 4], b: [u8; 4]| {
            a[0].abs_diff(b[0]) >= 12 || a[1].abs_diff(b[1]) >= 12 || a[2].abs_diff(b[2]) >= 12
        };
        if let (Some(pb), Some(cb)) = (self.last_bg, curr.dominant_interior_bgra)
            && differs(pb, cb)
            && self.initial_bg.is_none_or(|ib| differs(ib, cb))
        {
            self.last_bg = Some(cb);
            grew = true;
        }
        if grew {
            self.resets += 1;
        }
        grew
    }
}

/// Evaluates whether `analysis` represents a genuinely painted frame for a window
/// whose learned baseline structural richness is `baseline_edge_density`.
pub fn evaluate_frame_analysis(
    analysis: &FrameAnalysis,
    baseline_edge_density: f32,
    is_transparent_app: bool,
) -> FrameVerdict {
    if analysis.exposed_cells == 0 {
        return FrameVerdict::Rejected(RejectReason::EmptyContentSize);
    }

    // 1. Alpha coverage check: unpainted DXGI/DirectComposition strips or holes have alpha == 0.
    //    Check both aggregate opacity and localized per-band opacity (`worst_band_opaque_ratio`),
    //    while respecting known transparent surfaces (either flagged or observed translucent in
    //    the pre-resize unexposed region).
    let effectively_transparent = is_transparent_app || analysis.unexposed_opaque_ratio < 0.90;
    if !effectively_transparent
        && (analysis.exposed_opaque_ratio < 0.75 || analysis.worst_band_opaque_ratio < 0.75)
    {
        return FrameVerdict::Rejected(RejectReason::UnpaintedAlpha);
    }

    // 2. Pure black unpainted strip rejection (aggregate OR any localized edge/seam/interior band).
    if analysis.exposed_non_black_ratio <= 0.01 {
        return FrameVerdict::Rejected(RejectReason::DarkBlankFill);
    }
    let unexposed_is_oled_black = analysis
        .unexposed_bg_bgr
        .is_some_and(|bg| bg[0] <= 6 && bg[1] <= 6 && bg[2] <= 6)
        && analysis.unexposed_non_black_ratio <= 0.75;
    let oled_centered_outer_margin = unexposed_is_oled_black
        && !analysis.worst_band_is_seam
        && analysis.exposed_non_black_ratio >= 0.20
        && analysis.exposed_edge_density >= 0.5;
    if analysis.worst_band_non_black_ratio <= 0.05 {
        if analysis.unexposed_non_black_ratio < 0.15 || oled_centered_outer_margin {
            // Legitimate pure-black OLED terminal/media/centered web canvas (e.g. X.com dark
            // mode where unexposed interior is already #000000 and newly exposed seam+middle
            // already painted real UI): confirm via quiescence instead of hard timing out.
            return FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill);
        }
        return FrameVerdict::Rejected(RejectReason::DarkBlankFill);
    }

    // 3. Flat dark Electron BrowserWindow backgroundColor fill (`#000000`..`#303030`):
    //    Checks aggregate exposed region AND localized outer-edge / seam / contiguous bands.
    let dark_blank_uniform = analysis.exposed_all_same_color
        && analysis.exposed_flat_ratio >= 0.85
        && is_dark_blank_bgr(analysis.exposed_color_bgr);
    let dark_blank_dominant =
        analysis.exposed_cells >= 12 && analysis.exposed_dark_flat_ratio >= 0.85;
    let localized_dark_band = analysis.worst_band_dark_flat_ratio >= 0.85;
    if dark_blank_uniform || dark_blank_dominant || localized_dark_band {
        let band_matches_unexposed_dark_theme = analysis
            .worst_band_dark_bgr
            .or(Some(analysis.exposed_color_bgr))
            .is_some_and(|band_bgr| {
                analysis.unexposed_bg_bgr.is_some_and(|unexp| {
                    is_dark_blank_bgr(unexp) && bgr_matches_close(band_bgr, unexp, 16)
                })
            });
        let huge_contiguous_dark = analysis.max_contiguous_dark_px >= 500
            || (analysis.exposed_span_px > 0
                && analysis.max_contiguous_dark_px.saturating_mul(2) >= analysis.exposed_span_px
                && analysis.exposed_span_px >= 500);

        if (analysis.narrow_vertical_only || analysis.narrow_marginal_strip)
            && analysis.interior_edge_density >= 0.5
        {
            return FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill);
        }
        // On a large resize of a dark-themed editor or centered OLED dark site, a localized
        // dark outer margin matching the app's OWN unexposed dark background (with real UI
        // already painted across the exposed seam/middle) confirms via quiescence rather than
        // hard timing out; seam voids, mismatched gutters, and non-OLED >=500 px voids stay
        // hard Rejected.
        if !dark_blank_uniform
            && localized_dark_band
            && !analysis.worst_band_is_seam
            && (!huge_contiguous_dark || oled_centered_outer_margin)
            && band_matches_unexposed_dark_theme
            && analysis.interior_edge_density >= 0.5
        {
            return FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill);
        }
        return FrameVerdict::Rejected(RejectReason::DarkBlankFill);
    }

    // 4. Flat gray / purple / arbitrary-color unpainted Chromium/Electron pane (Failure B & C):
    //    Outlier-proof dominant-flat check so a few scrollbar/header cells cannot hide an
    //    unpainted canvas while either the unexposed half or learned app baseline has structure.
    let ref_edge_density = baseline_edge_density.max(analysis.unexposed_edge_density);
    let app_is_structurally_rich = ref_edge_density >= 0.6;
    if analysis.exposed_cells >= 16
        && (analysis.exposed_dominant_flat_ratio >= 0.85
            || (analysis.exposed_all_same_color
                && analysis.exposed_flat_ratio >= 0.85
                && analysis.exposed_edge_density <= 0.25))
        && app_is_structurally_rich
    {
        return FrameVerdict::SuspectFlat(RejectReason::FlatUnpaintedPane);
    }

    // 5. Partial-pane blank detection: e.g. outer chrome or middle panel painted while
    //    most of the deep exposed band remains flat/sparse relative to the painted half.
    if analysis.exposed_cells >= 16
        && analysis.exposed_flat_ratio >= 0.78
        && analysis.exposed_edge_density <= 0.30
        && ref_edge_density >= 0.8
        && analysis.exposed_edge_density <= ref_edge_density * 0.25
    {
        return FrameVerdict::SuspectFlat(RejectReason::PartialQuadrantBlank);
    }

    // 6. Quadrant-level asymmetry check on large expansions (e.g. wide `rows` right-side
    //    diff/preview pane painting 50-150 ms after the left/middle panels).
    if app_is_structurally_rich {
        let [tl, tr, bl, br] = analysis.quadrant_edges;
        if analysis.large_horizontal_growth {
            let left_max = tl.max(bl);
            let right_avg = (tr + br) * 0.5;
            if left_max >= 0.8
                && (right_avg <= 0.15
                    || (right_avg <= left_max * 0.30 && right_avg <= 1.2)
                    || (analysis.unexposed_edge_density >= 1.5
                        && analysis.exposed_edge_density <= analysis.unexposed_edge_density * 0.38
                        && analysis.exposed_flat_ratio >= 0.55)
                    || (tl >= 1.2 && tr <= 0.08)
                    || (bl >= 1.2 && br <= 0.08))
            {
                return FrameVerdict::SuspectFlat(RejectReason::PartialQuadrantBlank);
            }
        }
        if analysis.large_vertical_growth {
            let top_max = tl.max(tr);
            let bot_avg = (bl + br) * 0.5;
            if top_max >= 0.8
                && (bot_avg <= 0.15
                    || (bot_avg <= top_max * 0.15 && bot_avg <= 0.45)
                    || (tl >= 1.2 && bl <= 0.08)
                    || (tr >= 1.2 && br <= 0.08))
            {
                return FrameVerdict::SuspectFlat(RejectReason::PartialQuadrantBlank);
            }
        }
    }

    FrameVerdict::Valid
}

/// Client rendering engine hint used to seed repaint protection before enough live
/// samples accumulate; live evidence from actual frames always overrides the seed.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum ClientEngineHint {
    #[default]
    Unknown,
    /// Native Win32 / Rust / GPU-direct client (fast single-stage repaint unless proven slow).
    NativeFast,
    /// Chromium / Electron / CEF (`Chrome_WidgetWin_*`) multi-stage compositor client.
    ChromiumElectron,
}

impl ClientEngineHint {
    /// Classifies a Win32 window class name without reading any private window titles.
    pub fn from_window_class(class_name: &str) -> Self {
        if class_name.starts_with("Chrome_WidgetWin_")
            || class_name.starts_with("CefBrowserWindow")
            || class_name.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND")
        {
            Self::ChromiumElectron
        } else if !class_name.is_empty() {
            Self::NativeFast
        } else {
            Self::Unknown
        }
    }
}

/// Transition category tracked separately per process so fast divider tweaks do not
/// distort learned timings for expensive mixed-DPI transfers or aspect-ratio reshapes.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum TransitionCategory {
    #[default]
    SmallAdjustment,
    SplitToFull,
    LayoutReshape,
    WorkspaceRestore,
    MonitorDpiTransfer,
    RapidReversal,
}

/// Learned per-category paint latency (measured from placement to first valid painted frame,
/// strictly excluding policy stability/reversal wait).
#[derive(Clone, Copy, Debug)]
pub struct CategoryRepaintStats {
    pub ewma_paint_ms: f64,
    pub max_paint_ms: f64,
    pub samples: u32,
}

impl Default for CategoryRepaintStats {
    fn default() -> Self {
        Self {
            ewma_paint_ms: 85.0,
            max_paint_ms: 85.0,
            samples: 0,
        }
    }
}

/// Learned per-application repaint characteristics used for adaptive timing.
#[derive(Clone, Copy, Debug)]
pub struct AppRepaintStats {
    pub engine_hint: ClientEngineHint,
    pub ewma_repaint_ms: f64,
    pub max_observed_ms: f64,
    pub baseline_edge_density: f32,
    pub transient_count: u32,
    pub blank_pane_count: u32,
    /// Exponentially decayed instability scores (decay on clean frames, rise on failures).
    pub transient_score: f32,
    pub blank_score: f32,
    pub consecutive_fast_clean: u32,
    pub post_handoff_failures: u32,
    pub samples: u32,
    pub is_transparent: bool,
}

impl Default for AppRepaintStats {
    fn default() -> Self {
        Self {
            engine_hint: ClientEngineHint::Unknown,
            ewma_repaint_ms: 85.0,
            max_observed_ms: 85.0,
            baseline_edge_density: 0.0,
            transient_count: 0,
            blank_pane_count: 0,
            transient_score: 0.0,
            blank_score: 0.0,
            consecutive_fast_clean: 0,
            post_handoff_failures: 0,
            samples: 0,
            is_transparent: false,
        }
    }
}

/// Adaptive per-process & per-transition-category repaint profiler so native Rust/Win32
/// apps stay fast while slow multi-stage Electron/Chromium apps receive targeted protection.
#[derive(Default)]
pub struct AppRepaintProfiler {
    by_pid: HashMap<u32, AppRepaintStats>,
    by_category: HashMap<(u32, TransitionCategory), CategoryRepaintStats>,
}

impl AppRepaintProfiler {
    pub fn stats(&self, pid: u32) -> AppRepaintStats {
        self.by_pid.get(&pid).copied().unwrap_or_default()
    }

    pub fn category_stats(&self, pid: u32, category: TransitionCategory) -> CategoryRepaintStats {
        self.by_category
            .get(&(pid, category))
            .copied()
            .unwrap_or_else(|| {
                let base = self.stats(pid);
                CategoryRepaintStats {
                    ewma_paint_ms: base.ewma_repaint_ms,
                    max_paint_ms: base.max_observed_ms,
                    samples: 0,
                }
            })
    }

    /// Seeds client engine identity (e.g. `ChromiumElectron` from `Chrome_WidgetWin_*`).
    /// Never overwrites an already-set specific hint with `Unknown`.
    pub fn set_client_engine_hint(&mut self, pid: u32, hint: ClientEngineHint) {
        if pid == 0 || hint == ClientEngineHint::Unknown {
            return;
        }
        let entry = self.by_pid.entry(pid).or_default();
        if entry.engine_hint == ClientEngineHint::Unknown
            || hint == ClientEngineHint::ChromiumElectron
        {
            entry.engine_hint = hint;
        }
    }

    pub fn record_settled_frame(
        &mut self,
        pid: u32,
        repaint_ms: f64,
        interior_edge_density: f32,
        saw_transient: bool,
        saw_blank_pane: bool,
    ) {
        self.record_paint_sample(
            pid,
            TransitionCategory::SplitToFull,
            repaint_ms,
            interior_edge_density,
            saw_transient,
            saw_blank_pane,
            false,
        );
    }

    /// Records actual measured client paint latency (excluding policy dwell wait) for a
    /// `(pid, category)` pair and updates decayed instability scores so historical blips
    /// fade out when an application consistently paints cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn record_paint_sample(
        &mut self,
        pid: u32,
        category: TransitionCategory,
        client_paint_ms: f64,
        interior_edge_density: f32,
        saw_transient: bool,
        saw_blank_pane: bool,
        observed_transparent: bool,
    ) {
        let clamped_ms = client_paint_ms.clamp(8.0, 900.0);
        let entry = self.by_pid.entry(pid).or_default();
        if entry.samples == 0 {
            entry.ewma_repaint_ms = clamped_ms;
            entry.max_observed_ms = clamped_ms;
            entry.baseline_edge_density = interior_edge_density;
        } else {
            // Do not let routine SmallAdjustment samples drag down the global EWMA of an
            // app that repaints slowly on large growths/DPI changes.
            let weight = if category == TransitionCategory::SmallAdjustment {
                0.15
            } else {
                0.30
            };
            entry.ewma_repaint_ms = entry.ewma_repaint_ms * (1.0 - weight) + clamped_ms * weight;
            // Decay peak gently so a single ancient spike does not freeze ceilings forever.
            entry.max_observed_ms = (entry.max_observed_ms * 0.96).max(clamped_ms);
            if interior_edge_density > 0.0 {
                entry.baseline_edge_density =
                    entry.baseline_edge_density * 0.7 + interior_edge_density * 0.3;
            }
        }
        entry.samples = entry.samples.saturating_add(1);
        if observed_transparent {
            entry.is_transparent = true;
        }
        // Decayed instability scores: clean frames decay past flakiness; bad frames raise it.
        entry.transient_score = if saw_transient {
            entry.transient_count = entry.transient_count.saturating_add(1);
            (entry.transient_score * 0.80 + 1.0).min(4.0)
        } else {
            entry.transient_score * 0.80
        };
        entry.blank_score = if saw_blank_pane {
            entry.blank_pane_count = entry.blank_pane_count.saturating_add(1);
            (entry.blank_score * 0.80 + 1.0).min(4.0)
        } else {
            entry.blank_score * 0.80
        };
        if !saw_transient && !saw_blank_pane && clamped_ms <= 90.0 {
            entry.consecutive_fast_clean = entry.consecutive_fast_clean.saturating_add(1);
        } else {
            entry.consecutive_fast_clean = 0;
        }

        let cat = self.by_category.entry((pid, category)).or_default();
        if cat.samples == 0 {
            cat.ewma_paint_ms = clamped_ms;
            cat.max_paint_ms = clamped_ms;
        } else {
            cat.ewma_paint_ms = cat.ewma_paint_ms * 0.7 + clamped_ms * 0.3;
            cat.max_paint_ms = (cat.max_paint_ms * 0.95).max(clamped_ms);
        }
        cat.samples = cat.samples.saturating_add(1);
    }

    /// Records a late incomplete/blank frame observed shortly AFTER native handoff so
    /// subsequent transitions for `(pid, category)` increase protection automatically.
    pub fn record_post_handoff_failure(&mut self, pid: u32, category: TransitionCategory) {
        if pid == 0 {
            return;
        }
        let entry = self.by_pid.entry(pid).or_default();
        entry.post_handoff_failures = entry.post_handoff_failures.saturating_add(1);
        entry.blank_pane_count = entry.blank_pane_count.saturating_add(1);
        entry.blank_score = (entry.blank_score + 1.5).min(4.0);
        entry.transient_score = (entry.transient_score + 1.0).min(4.0);
        entry.consecutive_fast_clean = 0;
        let cat = self.by_category.entry((pid, category)).or_default();
        cat.ewma_paint_ms = cat.ewma_paint_ms.max(220.0);
        cat.max_paint_ms = cat.max_paint_ms.max(360.0);
    }

    pub fn remove_pid(&mut self, pid: u32) {
        self.by_pid.remove(&pid);
        self.by_category.retain(|&(p, _), _| p != pid);
    }

    /// Computes the adaptive reversal stale-frame guard (in 100 ns QPC ticks) for `pid`.
    ///
    /// Never uses an unconditional 32 ms shortcut for unstable or multi-stage Chromium/
    /// Electron clients: observing an intermediate transient/blank frame on an unstable
    /// client is evidence of multi-stage instability and retains an adaptive post-transient
    /// confirmation window, while demonstrably fast native apps keep their low-latency path.
    pub fn reversal_guard_100ns(
        &self,
        pid: u32,
        adaptive_enabled: bool,
        saw_transient: bool,
        content_changed: bool,
    ) -> i64 {
        if !adaptive_enabled {
            return 65 * 10_000;
        }
        let st = self.stats(pid);
        let rev_cat = self.category_stats(pid, TransitionCategory::RapidReversal);
        let eff_ewma = if rev_cat.samples > 0 {
            st.ewma_repaint_ms.max(rev_cat.ewma_paint_ms)
        } else {
            st.ewma_repaint_ms
        };
        let is_multi_stage = self.is_multi_stage_app(pid);
        if is_multi_stage {
            // Observing a transient bad/narrow/blank frame on a multi-stage client is
            // evidence of active resize instability (never proof that all remaining stages
            // are done). Keep an evidence-based guard scaled to learned paint latency.
            let ms = if saw_transient {
                (eff_ewma * 0.90).clamp(240.0, 420.0) as i64
            } else {
                (eff_ewma * 1.45).clamp(320.0, 520.0) as i64
            };
            return ms * 10_000;
        }
        // Demonstrably fast native app (not multi-stage / not Chromium-seeded).
        if st.samples >= 2 && eff_ewma <= 75.0 && st.blank_score < 0.25 {
            let ms = if saw_transient {
                48
            } else if content_changed {
                55
            } else {
                75
            };
            return ms * 10_000;
        }
        if saw_transient {
            // Unknown app that just emitted a transient bad frame: treat cautiously.
            return 180 * 10_000;
        }
        if content_changed && st.engine_hint == ClientEngineHint::NativeFast {
            return 65 * 10_000;
        }
        240 * 10_000
    }

    /// Returns `true` for apps seeded as Chromium/Electron (unless overridden by >= 3
    /// consecutive fast clean repaints) or empirically observed to paint slowly / in stages.
    pub fn is_multi_stage_app(&self, pid: u32) -> bool {
        let st = self.stats(pid);
        let empirical_multi_stage =
            st.blank_score >= 0.25 || st.transient_score >= 0.40 || st.ewma_repaint_ms >= 130.0;
        if empirical_multi_stage {
            return true;
        }
        if st.engine_hint == ClientEngineHint::ChromiumElectron {
            // Seed conservatively until live evidence proves >= 3 consecutive fast clean repaints.
            return st.consecutive_fast_clean < 3;
        }
        false
    }

    /// Computes temporal stability dwell (100 ns QPC ticks) and minimum post-submit wait
    /// after an uncloaked resize or mixed-DPI change so multi-stage Electron/Chromium apps
    /// finish painting all secondary panes and `WM_DPICHANGED` re-layouts before handoff,
    /// while fast same-DPI native apps pay zero extra wait.
    pub fn stability_window_100ns(
        &self,
        pid: u32,
        saw_blank: bool,
        large_change: bool,
        was_uncloaked_resize: bool,
        dpi_changed: bool,
        saw_reflow_delta: bool,
    ) -> (i64, i64) {
        let st = self.stats(pid);
        let multi_stage = self.is_multi_stage_app(pid);
        let dpi_cat = self.category_stats(pid, TransitionCategory::MonitorDpiTransfer);
        let eff_dpi_ms = if dpi_cat.samples > 0 {
            dpi_cat.ewma_paint_ms.max(st.ewma_repaint_ms)
        } else {
            st.ewma_repaint_ms
        };
        let dwell_ms: i64 = if !large_change && !dpi_changed && !was_uncloaked_resize {
            if saw_blank && multi_stage { 65 } else { 32 }
        } else if dpi_changed {
            if saw_reflow_delta { 75 } else { 115 }
        } else if st.engine_hint == ClientEngineHint::NativeFast && !multi_stage {
            // Native single-swapchain apps (GPUI/Zed/Win32) commit resized frames atomically
            // once painted; confirm quickly without Electron multi-stage dwell overhead.
            24
        } else if saw_reflow_delta {
            60
        } else if saw_blank || (was_uncloaked_resize && multi_stage) {
            80
        } else {
            65
        };
        let min_elapsed_ms: i64 = if dpi_changed && !saw_reflow_delta {
            if !multi_stage && st.samples >= 2 && eff_dpi_ms <= 90.0 {
                // Fast native app on mixed-DPI: brief settle without slowing it to 350 ms.
                (eff_dpi_ms * 1.25).clamp(80.0, 180.0) as i64
            } else {
                // Wait past the 320 ms monitor transfer slide for WM_DPICHANGED to finish
                // rendering native-DPI UI (instead of accepting the 1.4x DWM-upscaled first frame).
                let learned = if st.samples > 0 {
                    eff_dpi_ms * 1.1
                } else {
                    380.0
                };
                learned.clamp(350.0, 500.0) as i64
            }
        } else if was_uncloaked_resize && !saw_reflow_delta && multi_stage {
            let restore_cat = self.category_stats(pid, TransitionCategory::WorkspaceRestore);
            let base = if restore_cat.samples > 0 {
                st.ewma_repaint_ms.max(restore_cat.ewma_paint_ms)
            } else {
                st.ewma_repaint_ms
            };
            (base * 0.60).clamp(150.0, 220.0) as i64
        } else {
            0
        };
        (dwell_ms * 10_000, min_elapsed_ms * 10_000)
    }

    /// Computes how long a `SuspectFlat` frame must stay quiescent (no new exposed-region
    /// change) before being accepted as a legitimate minimal/dark margin.
    pub fn flat_pane_quiescence_100ns(&self, pid: u32) -> i64 {
        let st = self.stats(pid);
        if st.blank_score >= 0.25 || st.ewma_repaint_ms >= 150.0 || self.is_multi_stage_app(pid) {
            160 * 10_000
        } else {
            95 * 10_000
        }
    }

    /// Category-aware quiescence window: small divider adjustments (`+35..54 px`) on
    /// dark-themed editors confirm cleanly in `75..110 ms`, same-DPI expansions use
    /// `95..160 ms`, while mixed-DPI and rapid-reversal Chromium/Electron transitions
    /// require `520 ms` so a transient half-gray DWM placeholder during GPU DPI re-rasterization
    /// is never accepted prematurely as a static dark pane.
    pub fn flat_pane_quiescence_for_category_100ns(
        &self,
        pid: u32,
        category: TransitionCategory,
    ) -> i64 {
        let st = self.stats(pid);
        match category {
            TransitionCategory::SmallAdjustment => {
                if st.engine_hint == ClientEngineHint::ChromiumElectron {
                    110 * 10_000
                } else {
                    75 * 10_000
                }
            }
            TransitionCategory::MonitorDpiTransfer | TransitionCategory::RapidReversal
                if st.engine_hint == ClientEngineHint::ChromiumElectron
                    || self.is_multi_stage_app(pid) =>
            {
                520 * 10_000
            }
            _ => self.flat_pane_quiescence_100ns(pid),
        }
    }

    /// Computes an adaptive post-slide wait ceiling (ns) for `pid`, keeping fast apps tight
    /// while giving known slow Electron/Chromium apps enough time to finish repainting.
    pub fn adaptive_post_slide_extra_ns(
        &self,
        pid: u32,
        base_extra_ns: u64,
        is_reversed: bool,
    ) -> u64 {
        let cat = if is_reversed {
            TransitionCategory::RapidReversal
        } else {
            TransitionCategory::SplitToFull
        };
        self.category_adaptive_extra_ns(pid, cat, base_extra_ns)
    }

    /// Computes a transition-category-aware post-slide wait ceiling (ns) for `(pid, category)`.
    pub fn category_adaptive_extra_ns(
        &self,
        pid: u32,
        category: TransitionCategory,
        base_extra_ns: u64,
    ) -> u64 {
        let st = self.stats(pid);
        let cat = self.category_stats(pid, category);
        let multi_stage = self.is_multi_stage_app(pid);
        let peak_ms = if cat.samples > 0 {
            cat.max_paint_ms.max(st.ewma_repaint_ms)
        } else {
            st.max_observed_ms
        };
        // Multi-stage apps also run a temporal stability dwell (~115 ms) AFTER the first
        // valid paint frame arrives; include that confirmation headroom in the adaptive ceiling
        // so slow Chromium reflows finish cleanly instead of aborting into BoundedTimeout
        // mid-dwell, while fast apps still release immediately upon confirmation.
        let dwell_headroom = if multi_stage
            && matches!(
                category,
                TransitionCategory::SplitToFull
                    | TransitionCategory::LayoutReshape
                    | TransitionCategory::MonitorDpiTransfer
                    | TransitionCategory::RapidReversal
            ) {
            115.0
        } else {
            0.0
        };
        let learned_ms = (peak_ms * 1.25 + dwell_headroom).clamp(120.0, 620.0) as u64;
        let adaptive = learned_ms * NS_PER_MS;
        if category == TransitionCategory::RapidReversal {
            base_extra_ns.max(adaptive).min(640 * NS_PER_MS)
        } else if !multi_stage && st.samples >= 2 && st.ewma_repaint_ms <= 75.0 {
            base_extra_ns.min(220 * NS_PER_MS)
        } else {
            base_extra_ns.max(adaptive).min(600 * NS_PER_MS)
        }
    }
}

#[cfg(windows)]
mod gpu_compute {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use windows::Win32::Graphics::Direct3D::{D3D_SRV_DIMENSION_TEXTURE2D, ID3DBlob, ID3DInclude};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
        D3D11_BOX, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ,
        D3D11_CPU_ACCESS_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
        D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
        D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
        D3D11_TEXTURE2D_DESC, D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC,
        D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
        D3D11_USAGE_STAGING, ID3D11Buffer, ID3D11ComputeShader, ID3D11ShaderResourceView,
        ID3D11Texture2D, ID3D11UnorderedAccessView,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{HRESULT, PCSTR, w};

    use super::{GRID_CELLS, GRID_DIM, RESIZE_GRID_CELLS, ResizeGridResult, STRIP_CELLS, TileCell};
    use crate::render::d3d11::D3d11Context;

    const INITIAL_COMPUTE_SLOTS: usize = 4;
    const INITIAL_FALLBACK_SLOTS: usize = 2;
    const MAX_READBACK_SLOTS: usize = 16;
    const FLAG_RIGHT_STRIP: u32 = 1;
    const FLAG_BOTTOM_STRIP: u32 = 2;
    const FLAG_RIGHT_SEAM: u32 = 4;
    const FLAG_BOTTOM_SEAM: u32 = 8;
    const DEFAULT_MARGIN_PX: u32 = 4;

    const HLSL_GRID_SHADER: &str = r#"
Texture2D<float4> SrcTex : register(t0);

struct TileCell {
    uint w0;
    uint w1;
    uint w2;
    uint w3;
};

RWStructuredBuffer<TileCell> OutCells : register(u0);

cbuffer Params : register(b0) {
    uint ValidW;
    uint ValidH;
    uint OldW;
    uint OldH;
    uint MarginPx;
    uint Flags;
    float ScRgbScale;
    uint Pad1;
};

TileCell SampleRect(
    uint x0,
    uint x1,
    uint y0,
    uint y1,
    uint clampMinX,
    uint clampMaxX,
    uint clampMinY,
    uint clampMaxY
) {
    uint opaqueCount = 0;
    uint nonBlackCount = 0;
    uint edgeCount = 0;
    uint sumR = 0, sumG = 0, sumB = 0, sumA = 0;
    uint minR = 255, minG = 255, minB = 255;
    uint maxR = 0, maxG = 0, maxB = 0;
    uint minLuma = 255, maxLuma = 0;

    uint prevRowR[6];
    uint prevRowG[6];
    uint prevRowB[6];

    [loop]
    for (uint sy = 0; sy < 6; ++sy) {
        uint py = y0 + ((y1 > y0) ? ((sy * 2 + 1) * (y1 - y0)) / 12 : 0);
        py = clamp(py, clampMinY, clampMaxY);
        uint prevR = 0, prevG = 0, prevB = 0;
        [unroll]
        for (uint sx = 0; sx < 6; ++sx) {
            uint px = x0 + ((x1 > x0) ? ((sx * 2 + 1) * (x1 - x0)) / 12 : 0);
            px = clamp(px, clampMinX, clampMaxX);

            float4 c = SrcTex.Load(int3(px, py, 0));
            if (ScRgbScale > 0.0) {
                float3 linearRgb = saturate(c.rgb * ScRgbScale);
                c.rgb = linearRgb <= 0.0031308 ? 12.92 * linearRgb
                    : 1.055 * pow(linearRgb, 1.0 / 2.4) - 0.055;
            }
            uint r = (uint)round(saturate(c.r) * 255.0);
            uint g = (uint)round(saturate(c.g) * 255.0);
            uint b = (uint)round(saturate(c.b) * 255.0);
            uint a = (uint)round(saturate(c.a) * 255.0);

            if (a > 0) {
                opaqueCount++;
                if ((r | g | b) != 0) nonBlackCount++;
                sumR += r; sumG += g; sumB += b;
                minR = min(minR, r); minG = min(minG, g); minB = min(minB, b);
                maxR = max(maxR, r); maxG = max(maxG, g); maxB = max(maxB, b);
                uint luma = (r * 77 + g * 150 + b * 29) >> 8;
                minLuma = min(minLuma, luma);
                maxLuma = max(maxLuma, luma);
            }
            sumA += a;

            if (sx > 0) {
                uint dr = (r > prevR) ? (r - prevR) : (prevR - r);
                uint dg = (g > prevG) ? (g - prevG) : (prevG - g);
                uint db = (b > prevB) ? (b - prevB) : (prevB - b);
                if (max(dr, max(dg, db)) >= 10) edgeCount++;
            }
            if (sy > 0) {
                uint dr = (r > prevRowR[sx]) ? (r - prevRowR[sx]) : (prevRowR[sx] - r);
                uint dg = (g > prevRowG[sx]) ? (g - prevRowG[sx]) : (prevRowG[sx] - g);
                uint db = (b > prevRowB[sx]) ? (b - prevRowB[sx]) : (prevRowB[sx] - b);
                if (max(dr, max(dg, db)) >= 10) edgeCount++;
            }
            prevR = r; prevG = g; prevB = b;
            prevRowR[sx] = r; prevRowG[sx] = g; prevRowB[sx] = b;
        }
    }

    uint avgR = (opaqueCount > 0) ? (sumR / opaqueCount) : 0;
    uint avgG = (opaqueCount > 0) ? (sumG / opaqueCount) : 0;
    uint avgB = (opaqueCount > 0) ? (sumB / opaqueCount) : 0;
    uint avgA = sumA / 36;
    uint spread = (opaqueCount > 0)
        ? max(maxR - minR, max(maxG - minG, maxB - minB))
        : 0;
    uint mx = max(avgR, max(avgG, avgB));
    uint mn = min(avgR, min(avgG, avgB));
    uint chroma = mx - mn;

    TileCell res;
    res.w0 = (opaqueCount & 0xFFFF) | ((nonBlackCount & 0xFFFF) << 16);
    res.w1 = (edgeCount & 0xFFFF) | ((spread & 0xFFFF) << 16);
    res.w2 = (avgB & 0xFF) | ((avgG & 0xFF) << 8) | ((avgR & 0xFF) << 16) | ((avgA & 0xFF) << 24);
    res.w3 = (minLuma & 0xFF) | ((maxLuma & 0xFF) << 8) | ((chroma & 0xFF) << 16);
    return res;
}

[numthreads(16, 20, 1)]
void CSMain(uint3 tid : SV_DispatchThreadID) {
    uint tx = tid.x;
    uint ty = tid.y;
    if (tx >= 16 || ty >= 20) return;

    uint maxX = (ValidW > 0) ? (ValidW - 1) : 0;
    uint maxY = (ValidH > 0) ? (ValidH - 1) : 0;
    uint x0 = 0, x1 = 0, y0 = 0, y1 = 0;
    uint clampMinX = 0, clampMaxX = 0, clampMinY = 0, clampMaxY = 0;
    uint outIdx = ty * 16 + tx;

    if (ty < 16) {
        x0 = (tx * ValidW) / 16;
        x1 = ((tx + 1) * ValidW) / 16;
        y0 = (ty * ValidH) / 16;
        y1 = ((ty + 1) * ValidH) / 16;
        clampMinX = min(MarginPx, maxX);
        clampMaxX = (maxX > MarginPx) ? (maxX - MarginPx) : maxX;
        clampMinY = min(MarginPx, maxY);
        clampMaxY = (maxY > MarginPx) ? (maxY - MarginPx) : maxY;
    } else if (ty == 16) {
        outIdx = 256u + tx;
        if ((Flags & 1u) == 0u || ValidW <= OldW) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dw = ValidW - OldW;
        if (dw > 300u) {
            uint rightInset = min(max(MarginPx, 8u), dw / 8u);
            uint rx1 = (ValidW > rightInset) ? (ValidW - rightInset) : ValidW;
            uint outerW = max(1u, min(dw / 5u, 160u));
            x0 = max(OldW, (rx1 > outerW) ? (rx1 - outerW) : OldW);
            x1 = max(x0 + 1u, rx1);
        } else {
            uint rightInset = (dw > 180u) ? min(max(MarginPx, dw / 16u), 16u) : min(MarginPx, dw / 4u);
            x0 = min(OldW, maxX);
            x1 = (ValidW > rightInset) ? max(x0 + 1u, ValidW - rightInset) : (x0 + 1u);
        }
        x1 = min(x1, ValidW);
        clampMinX = x0;
        clampMaxX = (x1 > 0u) ? (x1 - 1u) : x0;

        uint yPad = (ValidH >= 64u) ? (ValidH / 16u) : min(MarginPx, ValidH / 4u);
        uint ySpan = (ValidH > yPad * 2u) ? (ValidH - yPad * 2u) : ValidH;
        y0 = yPad + (tx * ySpan) / 16u;
        y1 = yPad + ((tx + 1u) * ySpan) / 16u;
        y1 = max(y1, min(y0 + 1u, ValidH));
        clampMinY = min(yPad, maxY);
        clampMaxY = (maxY > yPad) ? (maxY - yPad) : maxY;
    } else if (ty == 17) {
        outIdx = 272u + tx;
        if ((Flags & 2u) == 0u || ValidH <= OldH) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dh = ValidH - OldH;
        if (dh > 300u) {
            uint botInset = min(max(MarginPx, 8u), dh / 8u);
            uint by1 = (ValidH > botInset) ? (ValidH - botInset) : ValidH;
            uint outerH = max(1u, min(dh / 5u, 160u));
            y0 = max(OldH, (by1 > outerH) ? (by1 - outerH) : OldH);
            y1 = max(y0 + 1u, by1);
        } else {
            uint botInset = (dh > 180u) ? min(max(MarginPx, dh / 16u), 16u) : min(MarginPx, dh / 4u);
            y0 = min(OldH, maxY);
            y1 = (ValidH > botInset) ? max(y0 + 1u, ValidH - botInset) : (y0 + 1u);
        }
        y1 = min(y1, ValidH);
        clampMinY = y0;
        clampMaxY = (y1 > 0u) ? (y1 - 1u) : y0;

        uint xPad = (ValidW >= 64u) ? (ValidW / 16u) : min(MarginPx, ValidW / 4u);
        uint xSpan = (ValidW > xPad * 2u) ? (ValidW - xPad * 2u) : ValidW;
        x0 = xPad + (tx * xSpan) / 16u;
        x1 = xPad + ((tx + 1u) * xSpan) / 16u;
        x1 = max(x1, min(x0 + 1u, ValidW));
        clampMinX = min(xPad, maxX);
        clampMaxX = (maxX > xPad) ? (maxX - xPad) : maxX;
    } else if (ty == 18) {
        outIdx = 288u + tx;
        if ((Flags & 4u) == 0u || ValidW <= OldW) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dw = ValidW - OldW;
        uint seamPad = min(8u, dw / 8u);
        uint rightInset = min(max(MarginPx, 8u), dw / 8u);
        uint seamW = max(1u, min(dw / 4u, 200u));
        x0 = min(OldW + seamPad, maxX);
        uint limitX = (ValidW > rightInset) ? (ValidW - rightInset) : ValidW;
        x1 = min(max(x0 + 1u, x0 + seamW), max(x0 + 1u, limitX));
        x1 = min(x1, ValidW);
        clampMinX = x0;
        clampMaxX = (x1 > 0u) ? (x1 - 1u) : x0;

        uint yPad = (ValidH >= 64u) ? (ValidH / 16u) : min(MarginPx, ValidH / 4u);
        uint ySpan = (ValidH > yPad * 2u) ? (ValidH - yPad * 2u) : ValidH;
        y0 = yPad + (tx * ySpan) / 16u;
        y1 = yPad + ((tx + 1u) * ySpan) / 16u;
        y1 = max(y1, min(y0 + 1u, ValidH));
        clampMinY = min(yPad, maxY);
        clampMaxY = (maxY > yPad) ? (maxY - yPad) : maxY;
    } else {
        outIdx = 304u + tx;
        if ((Flags & 8u) == 0u || ValidH <= OldH) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dh = ValidH - OldH;
        uint seamPad = min(8u, dh / 8u);
        uint botInset = min(max(MarginPx, 8u), dh / 8u);
        uint seamH = max(1u, min(dh / 4u, 200u));
        y0 = min(OldH + seamPad, maxY);
        uint limitY = (ValidH > botInset) ? (ValidH - botInset) : ValidH;
        y1 = min(max(y0 + 1u, y0 + seamH), max(y0 + 1u, limitY));
        y1 = min(y1, ValidH);
        clampMinY = y0;
        clampMaxY = (y1 > 0u) ? (y1 - 1u) : y0;

        uint xPad = (ValidW >= 64u) ? (ValidW / 16u) : min(MarginPx, ValidW / 4u);
        uint xSpan = (ValidW > xPad * 2u) ? (ValidW - xPad * 2u) : ValidW;
        x0 = xPad + (tx * xSpan) / 16u;
        x1 = xPad + ((tx + 1u) * xSpan) / 16u;
        x1 = max(x1, min(x0 + 1u, ValidW));
        clampMinX = min(xPad, maxX);
        clampMaxX = (maxX > xPad) ? (maxX - xPad) : maxX;
    }

    OutCells[outIdx] = SampleRect(x0, x1, y0, y1, clampMinX, clampMaxX, clampMinY, clampMaxY);
}
"#;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct GridParams {
        valid_w: u32,
        valid_h: u32,
        old_w: u32,
        old_h: u32,
        margin_px: u32,
        flags: u32,
        scrgb_scale: f32,
        pad1: u32,
    }

    type D3dCompileFn = unsafe extern "system" fn(
        p_src_data: *const c_void,
        src_data_size: usize,
        p_source_name: PCSTR,
        p_defines: *const c_void,
        p_include: *mut ID3DInclude,
        p_entrypoint: PCSTR,
        p_target: PCSTR,
        flags1: u32,
        flags2: u32,
        pp_code: *mut Option<ID3DBlob>,
        pp_error_msgs: *mut Option<ID3DBlob>,
    ) -> HRESULT;

    fn compile_grid_cs_bytecode() -> Option<&'static [u8]> {
        static BYTECODE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
        BYTECODE
            .get_or_init(|| {
                struct LibraryGuard(windows::Win32::Foundation::HMODULE);
                impl Drop for LibraryGuard {
                    fn drop(&mut self) {
                        let _ = unsafe { windows::Win32::Foundation::FreeLibrary(self.0) };
                    }
                }
                let module = unsafe { LoadLibraryW(w!("d3dcompiler_47.dll")) }.ok()?;
                let _lib = LibraryGuard(module);
                let proc = unsafe { GetProcAddress(module, PCSTR(c"D3DCompile".as_ptr().cast())) }?;
                let d3d_compile: D3dCompileFn = unsafe { std::mem::transmute(proc) };
                let src = HLSL_GRID_SHADER.as_bytes();
                let mut code: Option<ID3DBlob> = None;
                let mut errs: Option<ID3DBlob> = None;
                let hr = unsafe {
                    d3d_compile(
                        src.as_ptr().cast(),
                        src.len(),
                        PCSTR(c"motionwm_grid_cs.hlsl".as_ptr().cast()),
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        PCSTR(c"CSMain".as_ptr().cast()),
                        PCSTR(c"cs_5_0".as_ptr().cast()),
                        1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
                        0,
                        &mut code,
                        &mut errs,
                    )
                };
                let bytes = if hr.is_err() {
                    if let Some(blob) = errs.take() {
                        let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
                        let len = unsafe { blob.GetBufferSize() };
                        let msg = String::from_utf8_lossy(unsafe {
                            std::slice::from_raw_parts(ptr, len)
                        });
                        eprintln!("MotionWM compute shader compile failed: {msg}");
                    }
                    None
                } else if let Some(blob) = code.take() {
                    let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
                    let len = unsafe { blob.GetBufferSize() };
                    if ptr.is_null() || len == 0 {
                        None
                    } else {
                        Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
                    }
                } else {
                    None
                };
                // Drop COM blobs owned by d3dcompiler_47.dll before `_lib` unloads it.
                drop(code);
                drop(errs);
                bytes
            })
            .as_deref()
    }

    struct ComputeReadbackSlot {
        buffer: ID3D11Buffer,
        in_use: bool,
        version: u64,
        has_right_strip: bool,
        has_bottom_strip: bool,
        has_right_seam: bool,
        has_bottom_seam: bool,
    }

    struct FallbackReadbackSlot {
        texture: ID3D11Texture2D,
        format: DXGI_FORMAT,
        scrgb_scale: f32,
        in_use: bool,
        version: u64,
        has_right_strip: bool,
        has_bottom_strip: bool,
        has_right_seam: bool,
        has_bottom_seam: bool,
    }

    /// Exclusively-owned, versioned asynchronous D3D11 compute-shader grid analyzer.
    ///
    /// Each pending request reserves its own staging readback slot until it is
    /// either read back or explicitly discarded via [`Self::discard_ticket`],
    /// guaranteeing concurrent windows can never overwrite each other's results.
    ///
    /// Falls back cleanly to per-slot batched staging readback textures if the
    /// system lacks `d3dcompiler_47.dll` or an incoming WGC texture lacks SRV bind.
    pub struct GpuGridValidator {
        d3d11: D3d11Context,
        shader: Option<ID3D11ComputeShader>,
        cbuffer: Option<ID3D11Buffer>,
        uav_buf: Option<ID3D11Buffer>,
        uav: Option<ID3D11UnorderedAccessView>,
        compute_slots: Vec<ComputeReadbackSlot>,
        fallback_slots: Vec<FallbackReadbackSlot>,
        next_version: u64,
    }

    /// Pending non-blocking readback ticket from [`GpuGridValidator::dispatch`]
    /// or [`GpuGridValidator::dispatch_for_resize`].
    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    pub struct PendingGridTicket {
        pub slot: usize,
        pub version: u64,
        pub is_compute: bool,
    }

    impl GpuGridValidator {
        pub fn new(d3d11: D3d11Context) -> Self {
            let mut validator = Self {
                d3d11: d3d11.clone(),
                shader: None,
                cbuffer: None,
                uav_buf: None,
                uav: None,
                compute_slots: Vec::with_capacity(INITIAL_COMPUTE_SLOTS),
                fallback_slots: Vec::with_capacity(INITIAL_FALLBACK_SLOTS),
                next_version: 1,
            };
            validator.init_compute();
            validator.init_fallback_staging();
            validator
        }

        pub fn uses_compute_shader(&self) -> bool {
            self.shader.is_some()
        }

        pub fn in_use_count(&self) -> usize {
            self.compute_slots.iter().filter(|s| s.in_use).count()
                + self.fallback_slots.iter().filter(|s| s.in_use).count()
        }

        #[cfg(test)]
        pub(crate) fn disable_compute_for_test(&mut self) {
            self.shader = None;
        }

        fn next_ticket_version(&mut self) -> u64 {
            let v = self.next_version;
            self.next_version = self.next_version.wrapping_add(1).max(1);
            v
        }

        fn create_compute_staging_buffer(&self) -> Option<ID3D11Buffer> {
            let total_bytes = (std::mem::size_of::<TileCell>() * RESIZE_GRID_CELLS) as u32;
            let stg_desc = D3D11_BUFFER_DESC {
                ByteWidth: total_bytes,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut buf = None;
            unsafe {
                self.d3d11
                    .device()
                    .CreateBuffer(&stg_desc, None, Some(&mut buf))
                    .ok()?;
            }
            buf
        }

        fn create_fallback_staging_texture(&self, format: DXGI_FORMAT) -> Option<ID3D11Texture2D> {
            // 32x32 full grid + 4 x (32x2) strip bands (right, bottom, right seam, bottom seam).
            let desc = D3D11_TEXTURE2D_DESC {
                Width: (GRID_DIM * 2) as u32,
                Height: (GRID_DIM * 2 + 8) as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe {
                self.d3d11
                    .device()
                    .CreateTexture2D(&desc, None, Some(&mut tex))
                    .ok()?;
            }
            tex
        }

        fn init_compute(&mut self) {
            let Some(bytecode) = compile_grid_cs_bytecode() else {
                return;
            };
            let dev = self.d3d11.device();
            let mut cs = None;
            if unsafe { dev.CreateComputeShader(bytecode, None, Some(&mut cs)) }.is_err() {
                return;
            }
            let Some(cs) = cs else {
                return;
            };

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<GridParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut cb = None;
            if unsafe { dev.CreateBuffer(&cb_desc, None, Some(&mut cb)) }.is_err() {
                return;
            }

            let stride = std::mem::size_of::<TileCell>() as u32;
            let total_bytes = stride * RESIZE_GRID_CELLS as u32;
            let uav_desc = D3D11_BUFFER_DESC {
                ByteWidth: total_bytes,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: stride,
            };
            let mut uav_buf = None;
            if unsafe { dev.CreateBuffer(&uav_desc, None, Some(&mut uav_buf)) }.is_err() {
                return;
            }
            let Some(uav_buf) = uav_buf else {
                return;
            };

            let view_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: RESIZE_GRID_CELLS as u32,
                        Flags: 0,
                    },
                },
            };
            let mut uav = None;
            if unsafe { dev.CreateUnorderedAccessView(&uav_buf, Some(&view_desc), Some(&mut uav)) }
                .is_err()
            {
                return;
            }

            let mut slots = Vec::with_capacity(INITIAL_COMPUTE_SLOTS);
            for _ in 0..INITIAL_COMPUTE_SLOTS {
                let Some(buffer) = self.create_compute_staging_buffer() else {
                    return;
                };
                slots.push(ComputeReadbackSlot {
                    buffer,
                    in_use: false,
                    version: 0,
                    has_right_strip: false,
                    has_bottom_strip: false,
                    has_right_seam: false,
                    has_bottom_seam: false,
                });
            }

            self.shader = Some(cs);
            self.cbuffer = cb;
            self.uav_buf = Some(uav_buf);
            self.uav = uav;
            self.compute_slots = slots;
        }

        fn init_fallback_staging(&mut self) {
            let format = DXGI_FORMAT_B8G8R8A8_UNORM;
            for _ in 0..INITIAL_FALLBACK_SLOTS {
                if let Some(texture) = self.create_fallback_staging_texture(format) {
                    self.fallback_slots.push(FallbackReadbackSlot {
                        texture,
                        format,
                        scrgb_scale: 0.0,
                        in_use: false,
                        version: 0,
                        has_right_strip: false,
                        has_bottom_strip: false,
                        has_right_seam: false,
                        has_bottom_seam: false,
                    });
                }
            }
        }

        fn acquire_compute_slot(
            &mut self,
            has_right_strip: bool,
            has_bottom_strip: bool,
            has_right_seam: bool,
            has_bottom_seam: bool,
        ) -> Option<(usize, u64)> {
            let idx = if let Some(free) = self.compute_slots.iter().position(|s| !s.in_use) {
                free
            } else if self.compute_slots.len() < MAX_READBACK_SLOTS {
                let buffer = self.create_compute_staging_buffer()?;
                let idx = self.compute_slots.len();
                self.compute_slots.push(ComputeReadbackSlot {
                    buffer,
                    in_use: false,
                    version: 0,
                    has_right_strip: false,
                    has_bottom_strip: false,
                    has_right_seam: false,
                    has_bottom_seam: false,
                });
                idx
            } else {
                return None;
            };
            let version = self.next_ticket_version();
            let slot = &mut self.compute_slots[idx];
            slot.in_use = true;
            slot.version = version;
            slot.has_right_strip = has_right_strip;
            slot.has_bottom_strip = has_bottom_strip;
            slot.has_right_seam = has_right_seam;
            slot.has_bottom_seam = has_bottom_seam;
            Some((idx, version))
        }

        fn acquire_fallback_slot(
            &mut self,
            format: DXGI_FORMAT,
            scrgb_scale: f32,
            has_right_strip: bool,
            has_bottom_strip: bool,
            has_right_seam: bool,
            has_bottom_seam: bool,
        ) -> Option<(usize, u64)> {
            let idx = if let Some(free) = self
                .fallback_slots
                .iter()
                .position(|slot| !slot.in_use && slot.format == format)
            {
                free
            } else if self.fallback_slots.len() < MAX_READBACK_SLOTS {
                let texture = self.create_fallback_staging_texture(format)?;
                let idx = self.fallback_slots.len();
                self.fallback_slots.push(FallbackReadbackSlot {
                    texture,
                    format,
                    scrgb_scale,
                    in_use: false,
                    version: 0,
                    has_right_strip: false,
                    has_bottom_strip: false,
                    has_right_seam: false,
                    has_bottom_seam: false,
                });
                idx
            } else {
                let free = self.fallback_slots.iter().position(|slot| !slot.in_use)?;
                self.fallback_slots[free].texture = self.create_fallback_staging_texture(format)?;
                self.fallback_slots[free].format = format;
                free
            };
            let version = self.next_ticket_version();
            let slot = &mut self.fallback_slots[idx];
            slot.in_use = true;
            slot.version = version;
            slot.scrgb_scale = scrgb_scale;
            slot.has_right_strip = has_right_strip;
            slot.has_bottom_strip = has_bottom_strip;
            slot.has_right_seam = has_right_seam;
            slot.has_bottom_seam = has_bottom_seam;
            Some((idx, version))
        }

        /// Releases a previously issued ticket when its owner cancels, retargets,
        /// or observes a newer invalidating frame before readback completes.
        pub fn discard_ticket(&mut self, ticket: PendingGridTicket) {
            if ticket.is_compute {
                if let Some(slot) = self.compute_slots.get_mut(ticket.slot)
                    && slot.in_use
                    && slot.version == ticket.version
                {
                    slot.in_use = false;
                }
            } else if let Some(slot) = self.fallback_slots.get_mut(ticket.slot)
                && slot.in_use
                && slot.version == ticket.version
            {
                slot.in_use = false;
            }
        }

        /// Submits GPU compute analysis (non-blocking) for `texture` and returns an
        /// exclusively-owned ticket whose result can be polled with [`Self::try_read_grid`].
        pub fn dispatch(
            &mut self,
            texture: &ID3D11Texture2D,
            valid_w: u32,
            valid_h: u32,
        ) -> Option<PendingGridTicket> {
            self.dispatch_for_resize(texture, valid_w, valid_h, valid_w, valid_h)
        }

        /// Submits GPU analysis (non-blocking) for a resize from `(old_w, old_h)` to
        /// `(valid_w, valid_h)`, sampling both the 16x16 grid and any newly exposed
        /// right/bottom strips in a single GPU dispatch.
        pub fn dispatch_for_resize(
            &mut self,
            texture: &ID3D11Texture2D,
            old_w: u32,
            old_h: u32,
            valid_w: u32,
            valid_h: u32,
        ) -> Option<PendingGridTicket> {
            self.dispatch_for_resize_with_white_level(texture, old_w, old_h, valid_w, valid_h, 1000)
        }

        pub(crate) fn dispatch_for_resize_with_white_level(
            &mut self,
            texture: &ID3D11Texture2D,
            old_w: u32,
            old_h: u32,
            valid_w: u32,
            valid_h: u32,
            sdr_white_level: u32,
        ) -> Option<PendingGridTicket> {
            if valid_w == 0 || valid_h == 0 {
                return None;
            }
            let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut tex_desc) };
            let scrgb_scale = match tex_desc.Format {
                DXGI_FORMAT_B8G8R8A8_UNORM => 0.0,
                DXGI_FORMAT_R16G16B16A16_FLOAT => 1000.0 / sdr_white_level.max(1000) as f32,
                _ => return None,
            };
            let vw = valid_w.min(tex_desc.Width);
            let vh = valid_h.min(tex_desc.Height);
            if vw == 0 || vh == 0 {
                return None;
            }
            let ow = old_w.min(vw);
            let oh = old_h.min(vh);
            let dw = vw.saturating_sub(ow);
            let dh = vh.saturating_sub(oh);
            let has_right_strip = dw > 2;
            let has_bottom_strip = dh > 2;
            let has_right_seam = dw > 300;
            let has_bottom_seam = dh > 300;
            let flags = (u32::from(has_right_strip) * FLAG_RIGHT_STRIP)
                | (u32::from(has_bottom_strip) * FLAG_BOTTOM_STRIP)
                | (u32::from(has_right_seam) * FLAG_RIGHT_SEAM)
                | (u32::from(has_bottom_seam) * FLAG_BOTTOM_SEAM);
            let can_bind_srv = (tex_desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0;

            if can_bind_srv
                && self.shader.is_some()
                && self.cbuffer.is_some()
                && self.uav_buf.is_some()
                && self.uav.is_some()
            {
                let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: tex_desc.Format,
                    ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV {
                            MostDetailedMip: 0,
                            MipLevels: 1,
                        },
                    },
                };
                let mut srv: Option<ID3D11ShaderResourceView> = None;
                if unsafe {
                    self.d3d11.device().CreateShaderResourceView(
                        texture,
                        Some(&srv_desc),
                        Some(&mut srv),
                    )
                }
                .is_ok()
                    && let Some(srv) = srv
                {
                    let (slot_idx, version) = self.acquire_compute_slot(
                        has_right_strip,
                        has_bottom_strip,
                        has_right_seam,
                        has_bottom_seam,
                    )?;
                    let params = GridParams {
                        valid_w: vw,
                        valid_h: vh,
                        old_w: ow,
                        old_h: oh,
                        margin_px: DEFAULT_MARGIN_PX,
                        flags,
                        scrgb_scale,
                        pad1: 0,
                    };
                    let cs = self.shader.as_ref().unwrap();
                    let cb = self.cbuffer.as_ref().unwrap();
                    let uav_buf = self.uav_buf.as_ref().unwrap();
                    let uav = self.uav.as_ref().unwrap();
                    let staging_buf = &self.compute_slots[slot_idx].buffer;
                    let mapped_ok = {
                        let _guard = self.d3d11.lock_context();
                        let ctx = self.d3d11.immediate_context();
                        unsafe {
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            if ctx
                                .Map(cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                                .is_ok()
                            {
                                std::ptr::copy_nonoverlapping(
                                    &params as *const GridParams,
                                    mapped.pData.cast::<GridParams>(),
                                    1,
                                );
                                ctx.Unmap(cb, 0);
                                ctx.CSSetShader(cs, None);
                                ctx.CSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
                                ctx.CSSetShaderResources(0, Some(&[Some(srv)]));
                                ctx.CSSetUnorderedAccessViews(0, 1, Some(&Some(uav.clone())), None);
                                ctx.Dispatch(1, 1, 1);
                                // Unbind immediately so WGC / DComp never sees lingering SRV hazard.
                                ctx.CSSetShaderResources(0, Some(&[None]));
                                ctx.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
                                ctx.CopyResource(staging_buf, uav_buf);
                                true
                            } else {
                                false
                            }
                        }
                    };
                    if mapped_ok {
                        return Some(PendingGridTicket {
                            slot: slot_idx,
                            version,
                            is_compute: true,
                        });
                    }
                    self.compute_slots[slot_idx].in_use = false;
                    return None;
                }
            }

            // Fallback: copy 32x32 subsampled full grid + optional 32x2 outer-edge and seam strips
            // into an exclusively reserved staging texture.
            let (slot_idx, version) = self.acquire_fallback_slot(
                tex_desc.Format,
                scrgb_scale,
                has_right_strip,
                has_bottom_strip,
                has_right_seam,
                has_bottom_seam,
            )?;
            let staging = &self.fallback_slots[slot_idx].texture;
            let max_x = vw.saturating_sub(1);
            let max_y = vh.saturating_sub(1);
            let _guard = self.d3d11.lock_context();
            let ctx = self.d3d11.immediate_context();
            let copy_px = |dst_x: u32, dst_y: u32, src_x: u32, src_y: u32| {
                let src_box = D3D11_BOX {
                    left: src_x,
                    top: src_y,
                    front: 0,
                    right: src_x + 1,
                    bottom: src_y + 1,
                    back: 1,
                };
                unsafe {
                    ctx.CopySubresourceRegion(
                        staging,
                        0,
                        dst_x,
                        dst_y,
                        0,
                        texture,
                        0,
                        Some(&src_box),
                    );
                }
            };
            // Use asymmetric (2/7, 5/7) sub-cell offsets inside each 16x16 cell so the
            // 2x2 fallback sampler avoids power-of-2 beat aliasing on periodic UI rows/grids.
            for ty in 0..GRID_DIM {
                let y0 = (u64::from(vh) * ty as u64) / GRID_DIM as u64;
                let y1 = (u64::from(vh) * (ty + 1) as u64) / GRID_DIM as u64;
                let y_span = y1.saturating_sub(y0);
                for dy in 0..2u32 {
                    let num = if dy == 0 { 2u64 } else { 5u64 };
                    let y = (y0 + (num * y_span) / 7) as u32;
                    let y = y.min(max_y);
                    for tx in 0..GRID_DIM {
                        let x0 = (u64::from(vw) * tx as u64) / GRID_DIM as u64;
                        let x1 = (u64::from(vw) * (tx + 1) as u64) / GRID_DIM as u64;
                        let x_span = x1.saturating_sub(x0);
                        for dx in 0..2u32 {
                            let num_x = if dx == 0 { 2u64 } else { 5u64 };
                            let x = (x0 + (num_x * x_span) / 7) as u32;
                            let x = x.min(max_x);
                            copy_px((tx as u32) * 2 + dx, (ty as u32) * 2 + dy, x, y);
                        }
                    }
                }
            }
            let copy_vertical_strip = |dst_row: u32, sx0: u32, sx1: u32| {
                let clamp_rx1 = sx1.saturating_sub(1).max(sx0);
                let y_pad = if vh >= 64 {
                    vh / 16
                } else {
                    DEFAULT_MARGIN_PX.min(vh / 4)
                };
                let y_span = vh.saturating_sub(y_pad * 2).max(1);
                let c_min_y = y_pad.min(max_y);
                let c_max_y = max_y.saturating_sub(y_pad).max(c_min_y);
                for cell in 0..STRIP_CELLS {
                    let sy0 = y_pad + ((cell as u32) * y_span) / STRIP_CELLS as u32;
                    let sy1 = (y_pad + (((cell + 1) as u32) * y_span) / STRIP_CELLS as u32)
                        .max((sy0 + 1).min(vh));
                    for dy in 0..2u32 {
                        let py = (sy0 + ((dy * 2 + 1) * sy1.saturating_sub(sy0)) / 4)
                            .clamp(c_min_y, c_max_y);
                        for dx in 0..2u32 {
                            let px = (sx0 + ((dx * 2 + 1) * sx1.saturating_sub(sx0)) / 4)
                                .clamp(sx0, clamp_rx1);
                            copy_px((cell as u32) * 2 + dx, dst_row + dy, px, py);
                        }
                    }
                }
            };
            let copy_horizontal_strip = |dst_row: u32, sy0: u32, sy1: u32| {
                let clamp_by1 = sy1.saturating_sub(1).max(sy0);
                let x_pad = if vw >= 64 {
                    vw / 16
                } else {
                    DEFAULT_MARGIN_PX.min(vw / 4)
                };
                let x_span = vw.saturating_sub(x_pad * 2).max(1);
                let c_min_x = x_pad.min(max_x);
                let c_max_x = max_x.saturating_sub(x_pad).max(c_min_x);
                for cell in 0..STRIP_CELLS {
                    let sx0 = x_pad + ((cell as u32) * x_span) / STRIP_CELLS as u32;
                    let sx1 = (x_pad + (((cell + 1) as u32) * x_span) / STRIP_CELLS as u32)
                        .max((sx0 + 1).min(vw));
                    for dy in 0..2u32 {
                        let py = (sy0 + ((dy * 2 + 1) * sy1.saturating_sub(sy0)) / 4)
                            .clamp(sy0, clamp_by1);
                        for dx in 0..2u32 {
                            let px = (sx0 + ((dx * 2 + 1) * sx1.saturating_sub(sx0)) / 4)
                                .clamp(c_min_x, c_max_x);
                            copy_px((cell as u32) * 2 + dx, dst_row + dy, px, py);
                        }
                    }
                }
            };
            if has_right_strip {
                let (sx0, sx1) = if dw > 300 {
                    let right_inset = DEFAULT_MARGIN_PX.max(8).min(dw / 8);
                    let rx1 = vw.saturating_sub(right_inset);
                    let outer_w = (dw / 5).clamp(1, 160);
                    let sx0 = ow.max(rx1.saturating_sub(outer_w)).min(max_x);
                    (sx0, rx1.max(sx0 + 1).min(vw))
                } else {
                    let right_inset = if dw > 180 {
                        DEFAULT_MARGIN_PX.max(dw / 16).min(16)
                    } else {
                        DEFAULT_MARGIN_PX.min(dw / 4)
                    };
                    let sx0 = ow.min(max_x);
                    (sx0, vw.saturating_sub(right_inset).max(sx0 + 1).min(vw))
                };
                copy_vertical_strip((GRID_DIM * 2) as u32, sx0, sx1);
            }
            if has_bottom_strip {
                let (sy0, sy1) = if dh > 300 {
                    let bot_inset = DEFAULT_MARGIN_PX.max(8).min(dh / 8);
                    let by1 = vh.saturating_sub(bot_inset);
                    let outer_h = (dh / 5).clamp(1, 160);
                    let sy0 = oh.max(by1.saturating_sub(outer_h)).min(max_y);
                    (sy0, by1.max(sy0 + 1).min(vh))
                } else {
                    let bot_inset = if dh > 180 {
                        DEFAULT_MARGIN_PX.max(dh / 16).min(16)
                    } else {
                        DEFAULT_MARGIN_PX.min(dh / 4)
                    };
                    let sy0 = oh.min(max_y);
                    (sy0, vh.saturating_sub(bot_inset).max(sy0 + 1).min(vh))
                };
                copy_horizontal_strip((GRID_DIM * 2 + 2) as u32, sy0, sy1);
            }
            if has_right_seam {
                let seam_pad = 8u32.min(dw / 8);
                let right_inset = DEFAULT_MARGIN_PX.max(8).min(dw / 8);
                let seam_w = (dw / 4).clamp(1, 200);
                let sx0 = (ow + seam_pad).min(max_x);
                let limit_x = vw.saturating_sub(right_inset);
                let sx1 = (sx0 + seam_w).min(limit_x.max(sx0 + 1)).min(vw);
                copy_vertical_strip((GRID_DIM * 2 + 4) as u32, sx0, sx1);
            }
            if has_bottom_seam {
                let seam_pad = 8u32.min(dh / 8);
                let bot_inset = DEFAULT_MARGIN_PX.max(8).min(dh / 8);
                let seam_h = (dh / 4).clamp(1, 200);
                let sy0 = (oh + seam_pad).min(max_y);
                let limit_y = vh.saturating_sub(bot_inset);
                let sy1 = (sy0 + seam_h).min(limit_y.max(sy0 + 1)).min(vh);
                copy_horizontal_strip((GRID_DIM * 2 + 6) as u32, sy0, sy1);
            }
            Some(PendingGridTicket {
                slot: slot_idx,
                version,
                is_compute: false,
            })
        }

        /// Attempts to read back the 16x16 grid for `ticket`, releasing its slot on completion.
        ///
        /// When `non_blocking` is true, uses `D3D11_MAP_FLAG_DO_NOT_WAIT` so the GPU
        /// pipeline is never stalled; returns `Ok(false)` while GPU work is pending.
        #[allow(clippy::result_unit_err)]
        pub fn try_read_grid(
            &mut self,
            ticket: PendingGridTicket,
            non_blocking: bool,
            out: &mut [TileCell; GRID_CELLS],
        ) -> Result<bool, ()> {
            let mut full_res = ResizeGridResult::default();
            let ready = self.try_read_resize_grid(ticket, non_blocking, &mut full_res)?;
            if ready {
                out.copy_from_slice(&full_res.full);
            }
            Ok(ready)
        }

        /// Attempts to read back both the 16x16 grid and any newly-exposed resize strips
        /// for `ticket`, verifying exclusive slot ownership and releasing the slot on finish.
        #[allow(clippy::result_unit_err)]
        pub fn try_read_resize_grid(
            &mut self,
            ticket: PendingGridTicket,
            non_blocking: bool,
            out: &mut ResizeGridResult,
        ) -> Result<bool, ()> {
            let flags = if non_blocking {
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
            } else {
                0
            };
            let _guard = self.d3d11.lock_context();
            let ctx = self.d3d11.immediate_context();
            if ticket.is_compute {
                let slot = self.compute_slots.get_mut(ticket.slot).ok_or(())?;
                if !slot.in_use || slot.version != ticket.version {
                    return Err(());
                }
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                match unsafe { ctx.Map(&slot.buffer, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) }
                {
                    Ok(()) => {
                        let slice = unsafe {
                            std::slice::from_raw_parts(
                                mapped.pData.cast::<TileCell>(),
                                RESIZE_GRID_CELLS,
                            )
                        };
                        out.full.copy_from_slice(&slice[..GRID_CELLS]);
                        out.right_strip
                            .copy_from_slice(&slice[GRID_CELLS..GRID_CELLS + STRIP_CELLS]);
                        out.bottom_strip.copy_from_slice(
                            &slice[GRID_CELLS + STRIP_CELLS..GRID_CELLS + STRIP_CELLS * 2],
                        );
                        out.right_seam_strip.copy_from_slice(
                            &slice[GRID_CELLS + STRIP_CELLS * 2..GRID_CELLS + STRIP_CELLS * 3],
                        );
                        out.bottom_seam_strip.copy_from_slice(
                            &slice[GRID_CELLS + STRIP_CELLS * 3..RESIZE_GRID_CELLS],
                        );
                        out.has_right_strip = slot.has_right_strip;
                        out.has_bottom_strip = slot.has_bottom_strip;
                        out.has_right_seam = slot.has_right_seam;
                        out.has_bottom_seam = slot.has_bottom_seam;
                        unsafe { ctx.Unmap(&slot.buffer, 0) };
                        slot.in_use = false;
                        Ok(true)
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                    Err(_) => {
                        slot.in_use = false;
                        Err(())
                    }
                }
            } else {
                let slot = self.fallback_slots.get_mut(ticket.slot).ok_or(())?;
                if !slot.in_use || slot.version != ticket.version {
                    return Err(());
                }
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                match unsafe { ctx.Map(&slot.texture, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) }
                {
                    Ok(()) => {
                        let base = mapped.pData.cast::<u8>();
                        let pitch = mapped.RowPitch as usize;
                        let read_2x2 = |cell_x: usize, row_start: usize| -> TileCell {
                            let mut px = [[0u8; 4]; 4];
                            for dy in 0..2 {
                                let row = unsafe { base.add((row_start + dy) * pitch) };
                                for dx in 0..2 {
                                    let column = cell_x * 2 + dx;
                                    px[dy * 2 + dx] =
                                        if slot.format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                                            let rgba = unsafe {
                                                row.cast::<[u16; 4]>().add(column).read_unaligned()
                                            };
                                            scrgb_to_bgra(rgba, slot.scrgb_scale)
                                        } else {
                                            unsafe { *row.cast::<[u8; 4]>().add(column) }
                                        };
                                }
                            }
                            summarize_2x2_to_cell(px)
                        };
                        for ty in 0..GRID_DIM {
                            for tx in 0..GRID_DIM {
                                out.full[ty * GRID_DIM + tx] = read_2x2(tx, ty * 2);
                            }
                        }
                        if slot.has_right_strip {
                            for cell in 0..STRIP_CELLS {
                                out.right_strip[cell] = read_2x2(cell, GRID_DIM * 2);
                            }
                        } else {
                            out.right_strip = [TileCell::default(); STRIP_CELLS];
                        }
                        if slot.has_bottom_strip {
                            for cell in 0..STRIP_CELLS {
                                out.bottom_strip[cell] = read_2x2(cell, GRID_DIM * 2 + 2);
                            }
                        } else {
                            out.bottom_strip = [TileCell::default(); STRIP_CELLS];
                        }
                        if slot.has_right_seam {
                            for cell in 0..STRIP_CELLS {
                                out.right_seam_strip[cell] = read_2x2(cell, GRID_DIM * 2 + 4);
                            }
                        } else {
                            out.right_seam_strip = [TileCell::default(); STRIP_CELLS];
                        }
                        if slot.has_bottom_seam {
                            for cell in 0..STRIP_CELLS {
                                out.bottom_seam_strip[cell] = read_2x2(cell, GRID_DIM * 2 + 6);
                            }
                        } else {
                            out.bottom_seam_strip = [TileCell::default(); STRIP_CELLS];
                        }
                        out.has_right_strip = slot.has_right_strip;
                        out.has_bottom_strip = slot.has_bottom_strip;
                        out.has_right_seam = slot.has_right_seam;
                        out.has_bottom_seam = slot.has_bottom_seam;
                        unsafe { ctx.Unmap(&slot.texture, 0) };
                        slot.in_use = false;
                        Ok(true)
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                    Err(_) => {
                        slot.in_use = false;
                        Err(())
                    }
                }
            }
        }
    }

    fn scrgb_to_bgra(rgba: [u16; 4], scale: f32) -> [u8; 4] {
        fn positive_half(bits: u16) -> f32 {
            match bits >> 10 {
                0 => f32::from(bits) * 2.0_f32.powi(-24),
                1..=30 => f32::from_bits((u32::from(bits) << 13) + ((127 - 15) << 23)),
                31 if bits == 0x7c00 => f32::INFINITY,
                _ => 0.0,
            }
        }

        let srgb = |channel| {
            let linear = (positive_half(channel) * scale).min(1.0);
            let encoded = if linear <= 0.0031308 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            (encoded * 255.0).round_ties_even() as u8
        };
        let [red, green, blue, alpha] = rgba;
        [
            srgb(blue),
            srgb(green),
            srgb(red),
            (positive_half(alpha) * 255.0).round_ties_even() as u8,
        ]
    }

    fn summarize_2x2_to_cell(px: [[u8; 4]; 4]) -> TileCell {
        let mut op = 0u32;
        let mut nb = 0u32;
        let mut sum = [0u32; 4];
        let mut min_c = [255u8; 3];
        let mut max_c = [0u8; 3];
        let mut edges = 0u16;
        for &[b, g, r, a] in &px {
            sum[3] += u32::from(a);
            if a > 0 {
                op += 1;
                if (b | g | r) != 0 {
                    nb += 1;
                }
                sum[0] += u32::from(b);
                sum[1] += u32::from(g);
                sum[2] += u32::from(r);
                min_c[0] = min_c[0].min(b);
                min_c[1] = min_c[1].min(g);
                min_c[2] = min_c[2].min(r);
                max_c[0] = max_c[0].max(b);
                max_c[1] = max_c[1].max(g);
                max_c[2] = max_c[2].max(r);
            }
        }
        for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3)] {
            let diff = px[a][0]
                .abs_diff(px[b][0])
                .max(px[a][1].abs_diff(px[b][1]))
                .max(px[a][2].abs_diff(px[b][2]));
            if diff >= 10 {
                edges += 1;
            }
        }
        // Scale 4-sample counts to 36-sample equivalent so downstream ratios match compute shader.
        let op36 = (op * 9) as u16;
        let nb36 = (nb * 9) as u16;
        let avg = [
            sum[0].checked_div(op).unwrap_or(0) as u8,
            sum[1].checked_div(op).unwrap_or(0) as u8,
            sum[2].checked_div(op).unwrap_or(0) as u8,
            if op > 0 { (sum[3] / 4) as u8 } else { 0 },
        ];
        let spread = if op > 0 {
            u16::from(
                (max_c[0] - min_c[0])
                    .max(max_c[1] - min_c[1])
                    .max(max_c[2] - min_c[2]),
            )
        } else {
            0
        };
        let mx = avg[0].max(avg[1]).max(avg[2]);
        let mn = avg[0].min(avg[1]).min(avg[2]);
        TileCell::from_stats(op36, nb36, edges * 4, spread, avg, mn, mx, mx - mn)
    }
}

#[cfg(windows)]
pub use gpu_compute::{GpuGridValidator, PendingGridTicket};

#[cfg(test)]
mod tests {
    use super::*;

    fn make_grid(fill: impl Fn(usize, usize) -> TileCell) -> [TileCell; GRID_CELLS] {
        let mut grid = [TileCell::default(); GRID_CELLS];
        for ty in 0..GRID_DIM {
            for tx in 0..GRID_DIM {
                grid[ty * GRID_DIM + tx] = fill(tx, ty);
            }
        }
        grid
    }

    fn rich_cell(bgra: [u8; 4]) -> TileCell {
        TileCell::from_stats(36, 36, 12, 48, bgra, 20, 180, 40)
    }

    fn flat_cell(bgra: [u8; 4]) -> TileCell {
        let mx = bgra[0].max(bgra[1]).max(bgra[2]);
        let mn = bgra[0].min(bgra[1]).min(bgra[2]);
        let op = if bgra[3] > 0 { 36 } else { 0 };
        let nb = if bgra[3] > 0 && (bgra[0] | bgra[1] | bgra[2]) != 0 {
            36
        } else {
            0
        };
        TileCell::from_stats(op, nb, 0, 0, bgra, mn, mx, mx - mn)
    }

    #[test]
    fn dual_axis_growth_keeps_the_first_worst_band_and_ordered_strip_hash() {
        let mut grid = ResizeGridResult {
            full: make_grid(|x, y| {
                if x == 10 || x == 11 || y == 9 {
                    flat_cell([32, 32, 32, 255])
                } else {
                    rich_cell([120, 144, 160, 255])
                }
            }),
            right_strip: [rich_cell([80, 90, 100, 255]); STRIP_CELLS],
            right_seam_strip: [flat_cell([16, 16, 16, 255]); STRIP_CELLS],
            bottom_strip: [flat_cell([24, 24, 24, 255]); STRIP_CELLS],
            bottom_seam_strip: [flat_cell([8, 8, 8, 255]); STRIP_CELLS],
            has_right_strip: true,
            has_right_seam: true,
            has_bottom_strip: true,
            has_bottom_seam: true,
        };
        let tied = analyze_resize_grid(&grid, 800, 400, 1600, 1280);
        assert_eq!(tied.worst_band_dark_bgr, Some([16; 3]));
        assert!(tied.worst_band_is_seam);
        assert_eq!((tied.dark_cols, tied.dark_rows), (0x0c00, 0x0200));
        assert_eq!((tied.seam_dark_cols, tied.seam_dark_rows), (0x0200, 0x0040));
        assert_eq!(tied.max_contiguous_dark_px, 200);
        assert_eq!(tied.exposed_hash, 0xa78e_bfed_0bfe_40bd);

        // A darker bottom strip must still displace a partial horizontal band.
        grid.right_seam_strip[0] = grid.right_strip[0];
        grid.full.fill(grid.right_strip[0]);
        let stronger = analyze_resize_grid(&grid, 800, 400, 1600, 1280);
        assert_eq!(stronger.worst_band_dark_bgr, Some([24; 3]));
        assert!(!stronger.worst_band_is_seam);
    }

    #[cfg(windows)]
    #[test]
    fn reused_readback_clears_disappearing_strips_and_seams() {
        let d3d = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");
        let texture = create_test_bgra_texture(&d3d, 512, 512, true, |_, _| [80, 90, 100, 255]);
        let mut validator = GpuGridValidator::new(d3d);
        for compute in [true, false] {
            if !compute {
                validator.disable_compute_for_test();
            }
            let mut out = ResizeGridResult::default();
            for old_width in [128, 512] {
                let ticket = validator
                    .dispatch_for_resize(&texture, old_width, 128, 512, 512)
                    .unwrap();
                assert_eq!(ticket.is_compute, compute);
                assert!(
                    validator
                        .try_read_resize_grid(ticket, false, &mut out)
                        .unwrap()
                );
                let grew = old_width == 128;
                assert_eq!(out.has_right_strip, grew);
                assert_eq!(out.has_right_seam, grew);
                assert!(out.has_bottom_strip && out.has_bottom_seam);
                assert_eq!(out.right_strip == [TileCell::default(); STRIP_CELLS], !grew);
                assert_eq!(
                    out.right_seam_strip == [TileCell::default(); STRIP_CELLS],
                    !grew
                );
            }
        }
    }

    #[test]
    fn transfer_preview_rejects_a_dark_seam_tied_with_the_outer_margin() {
        for bg in [[0, 0, 0, 255], [23, 17, 13, 255]] {
            let mut grid = ResizeGridResult {
                full: make_grid(|x, y| {
                    if x < 7 && y == 5 {
                        flat_cell(bg)
                    } else {
                        rich_cell(bg)
                    }
                }),
                has_right_strip: true,
                right_strip: [flat_cell(bg); STRIP_CELLS],
                has_right_seam: true,
                right_seam_strip: [rich_cell(bg); STRIP_CELLS],
                ..Default::default()
            };
            let outer = analyze_resize_grid(&grid, 1354, 1736, 2729, 1736);
            assert_eq!(outer.seam_dark_cols, 0);
            if bg[0] == 0 {
                assert!(outer.painted_oled_preview(), "{outer:?}");
            } else {
                assert!(outer.painted_horizontal_preview(), "{outer:?}");
            }
            grid.right_seam_strip = grid.right_strip;
            let tied = analyze_resize_grid(&grid, 1354, 1736, 2729, 1736);
            assert!(!tied.worst_band_is_seam);
            assert_ne!(tied.seam_dark_cols, 0);
            assert!(!tied.painted_oled_preview());
            assert!(!tied.painted_horizontal_preview());
        }
    }

    #[test]
    fn oled_preview_does_not_promote_a_black_strip_to_native_readiness() {
        let grid = make_grid(|_, _| rich_cell([23, 17, 13, 255]));
        let mut a = analyze_tile_grid(&grid, 1354, 1736, 2729, 1736);
        a.worst_band_is_seam = false;
        a.unexposed_bg_bgr = Some([0; 3]);
        a.worst_band_dark_bgr = a.unexposed_bg_bgr;
        a.worst_band_non_black_ratio = 0.;
        a.exposed_non_black_ratio = 0.07;
        a.exposed_flat_ratio = 0.48;
        a.quadrant_edges = [8.0, 4.7, 21.4, 5.1];
        a.max_contiguous_dark_px = 171;
        assert!(a.painted_oled_preview());
        assert_eq!(
            evaluate_frame_analysis(&a, 4., false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill)
        );
        a.quadrant_edges[3] = 0.;
        assert!(!a.painted_oled_preview());
        a.quadrant_edges[3] = 5.;
        a.worst_band_is_seam = true;
        assert!(!a.painted_oled_preview());
        a.worst_band_is_seam = false;
        a.max_contiguous_dark_px = 682;
        assert!(!a.painted_oled_preview());
    }

    #[test]
    fn tall_oled_preview_requires_painted_rows_and_nonempty_seam() {
        let grid = make_grid(|_, _| rich_cell([23, 17, 13, 255]));
        let mut a = analyze_tile_grid(&grid, 2729, 858, 1354, 1736);
        a.unexposed_bg_bgr = Some([0; 3]);
        a.worst_band_dark_bgr = a.unexposed_bg_bgr;
        a.worst_band_non_black_ratio = 0.005;
        a.exposed_non_black_ratio = 0.11;
        a.exposed_flat_ratio = 0.42;
        a.exposed_edge_density = 9.2;
        a.quadrant_edges = [4.7, 9.7, 5.8, 14.6];
        a.seam_dark_rows = 0x100;
        assert!(a.painted_tall_browser_preview());
        a.worst_band_non_black_ratio = 0.;
        assert!(!a.painted_tall_browser_preview());
        a.worst_band_non_black_ratio = 0.005;
        a.worst_band_is_seam = true;
        assert!(!a.painted_tall_browser_preview());
        a.worst_band_is_seam = false;
        a.dark_rows = 0xff00;
        assert!(!a.painted_tall_browser_preview());
        a.dark_rows = 0;
        a.quadrant_edges[3] = 0.;
        assert!(!a.painted_tall_browser_preview());
    }

    #[test]
    fn mixed_dpi_grid_preview_accepts_painted_margins_but_not_the_unpainted_pane() {
        let grid = make_grid(|_, _| rich_cell([23, 17, 13, 255]));
        let mut a = analyze_tile_grid(&grid, 685, 2632, 2729, 858);
        a.unexposed_bg_bgr = Some([0; 3]);
        a.worst_band_dark_bgr = Some([0; 3]);
        a.worst_band_non_black_ratio = 0.07;
        a.worst_band_dark_flat_ratio = 0.92;
        a.exposed_non_black_ratio = 0.07;
        a.exposed_flat_ratio = 0.92;
        a.exposed_edge_density = 1.3;
        a.quadrant_edges = [6.1, 2.8, 4.9, 0.];
        a.max_contiguous_dark_px = 1876;
        a.dark_cols = 0xfff0;
        a.seam_dark_cols = 1 << 5;
        assert!(!a.painted_wide_browser_preview());
        a.exposed_non_black_ratio = 0.14;
        a.exposed_flat_ratio = 0.42;
        a.exposed_edge_density = 6.19;
        a.quadrant_edges = [9.9, 7.7, 10., 4.5];
        a.max_contiguous_dark_px = 171;
        a.dark_cols = 0x4003;
        assert!(!a.painted_wide_browser_preview());
        a.seam_dark_cols = 0;
        assert!(a.painted_wide_browser_preview());
        assert_eq!(
            evaluate_frame_analysis(&a, 4., false),
            FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill)
        );
        a.dark_cols |= 1 << 15;
        assert!(!a.painted_wide_browser_preview());
        a.dark_cols = 0x4003;
        a.worst_band_non_black_ratio = 0.;
        assert!(!a.painted_wide_browser_preview());
    }

    #[test]
    fn wide_preview_requires_document_detail_on_both_sides() {
        let grid = make_grid(|_, _| rich_cell([23, 17, 13, 255]));
        let mut a = analyze_tile_grid(&grid, 1354, 1736, 2729, 1736);
        a.worst_band_is_seam = false;
        a.worst_band_dark_bgr = Some([23, 17, 13]);
        a.unexposed_bg_bgr = a.worst_band_dark_bgr;
        a.quadrant_edges = [9.3, 0., 1., 0.];
        a.max_contiguous_dark_px = 1365;
        assert!(!a.painted_horizontal_preview());
        a.max_contiguous_dark_px = 171;
        assert!(!a.painted_horizontal_preview());
        a.quadrant_edges = [4.89, 5.5, 0., 0.];
        assert!(a.painted_horizontal_preview());
        a.quadrant_edges[2] = 2.;
        assert!(!a.painted_horizontal_preview());
        a.quadrant_edges[3] = 2.;
        a.worst_band_is_seam = true;
        assert!(!a.painted_horizontal_preview());
        a.worst_band_is_seam = false;
        a.worst_band_non_black_ratio = 0.;
        assert!(!a.painted_horizontal_preview());
    }

    #[test]
    fn paired_margin_preview_requires_detail_beyond_the_toolbar() {
        let grid = make_grid(|_, _| rich_cell([23, 17, 13, 255]));
        let mut a = analyze_tile_grid(&grid, 1354, 1736, 2729, 858);
        a.unexposed_bg_bgr = Some([23, 17, 13]);
        a.worst_band_dark_bgr = a.unexposed_bg_bgr;
        a.worst_band_is_seam = false;
        a.exposed_flat_ratio = 0.75;
        a.max_contiguous_dark_px = a.exposed_span_px / 4;
        assert!(a.painted_margin_preview());
        a.quadrant_edges[3] = 0.;
        assert!(!a.painted_margin_preview());
        a.quadrant_edges[3] = 1.;
        a.worst_band_is_seam = true;
        a.seam_dark_cols = 1 << 8;
        assert!(!a.painted_margin_preview());
        assert!(!a.matches_cached_seam(a.interior_edge_density, 1 << 8, 0));
        a.max_contiguous_dark_px = a.exposed_span_px / 8;
        a.exposed_flat_ratio = 0.50;
        // Cached texture without dark pixels at seam column 8 must keep rejecting.
        assert!(!a.matches_cached_seam(a.interior_edge_density, 0, 0));
        assert!(!a.matches_cached_seam(a.interior_edge_density, 1 << 9, 0));
        assert!(a.matches_cached_seam(a.interior_edge_density, 1 << 8, 0));
        assert!(!a.matches_cached_seam(a.interior_edge_density / 2., 1 << 8, 0));
        a.worst_band_non_black_ratio = 0.;
        assert!(!a.matches_cached_seam(a.interior_edge_density, 1 << 8, 0));
        a.worst_band_is_seam = false;
        a.worst_band_dark_bgr = Some([32, 32, 32]);
        assert!(!a.painted_margin_preview());

        // A 171 px dark placeholder column at the seam (tx=8) on 1354x1736 -> 2729x858
        // must fail matches_cached_seam when the cached texture was painted there.
        let cached_painted = make_grid(|_, _| rich_cell([23, 17, 13, 255]));
        let cached_analysis = analyze_tile_grid(&cached_painted, 2729, 858, 2729, 858);
        assert_eq!(cached_analysis.dark_cols & (1 << 8), 0);
        let blank_seam = make_grid(|tx, _| {
            if tx == 8 {
                flat_cell([23, 17, 13, 255])
            } else {
                rich_cell([23, 17, 13, 255])
            }
        });
        let live_analysis = analyze_tile_grid(&blank_seam, 1354, 1736, 2729, 858);
        assert!(live_analysis.worst_band_is_seam);
        assert_ne!(live_analysis.seam_dark_cols & (1 << 8), 0);
        assert!(!live_analysis.matches_cached_seam(
            cached_analysis.interior_edge_density,
            cached_analysis.dark_cols,
            cached_analysis.dark_rows,
        ));
    }

    #[test]
    fn rejects_flat_gray_and_purple_lower_half_on_reshape_failure_b() {
        // Rows -> Columns: top half has rich UI, bottom half is flat purple RGB(110, 82, 145)
        let purple_bgra = [145, 82, 110, 255];
        let grid = make_grid(|_, ty| {
            if ty < 8 {
                rich_cell([50, 42, 46, 255])
            } else {
                flat_cell(purple_bgra)
            }
        });
        let analysis = analyze_tile_grid(&grid, 1354, 858, 1354, 1736);
        assert!(analysis.exposed_all_same_color);
        assert!(analysis.exposed_flat_ratio >= 0.95);
        assert_eq!(
            evaluate_frame_analysis(&analysis, 4.0, false),
            FrameVerdict::SuspectFlat(RejectReason::FlatUnpaintedPane)
        );
    }

    #[test]
    fn electron_close_rejects_the_unpainted_half_and_subsequent_surface_reset() {
        // The HDR capture had a fully opaque #202020 right pane first.
        // On a later frame even the old half lost its content.
        let left = [13, 5, 4, 255];
        let reset = [21, 8, 6, 255];
        let gutter = make_grid(|x, _| {
            if x < GRID_DIM / 2 {
                rich_cell(left)
            } else {
                flat_cell([32, 32, 32, 255])
            }
        });
        for grid in [gutter, make_grid(|_, _| flat_cell(reset))] {
            let a = analyze_tile_grid(&grid, 1354, 1736, 2729, 1736);
            assert_eq!(
                evaluate_frame_analysis(&a, 4., false),
                FrameVerdict::Rejected(RejectReason::DarkBlankFill)
            );
            assert!(!a.painted_horizontal_preview());
            assert!(!a.painted_wide_browser_preview());
        }
    }

    #[test]
    fn rejects_blank_right_half_failure_a_and_c_and_accepts_painted_ui() {
        // Left half rich UI, right half dark blank Electron gutter RGB(23, 24, 32)
        let dark_gutter = [32, 24, 23, 255];
        let half_blank = make_grid(|tx, _| {
            if tx < 8 {
                rich_cell([60, 48, 54, 255])
            } else {
                flat_cell(dark_gutter)
            }
        });
        let a = analyze_tile_grid(&half_blank, 1354, 1736, 2729, 1736);
        assert_eq!(
            evaluate_frame_analysis(&a, 4.0, false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill)
        );

        // Once right half paints real UI, verdict flips cleanly to Valid
        let full_painted = make_grid(|_, _| rich_cell([52, 44, 48, 255]));
        let b = analyze_tile_grid(&full_painted, 1354, 1736, 2729, 1736);
        assert_eq!(evaluate_frame_analysis(&b, 4.0, false), FrameVerdict::Valid);
        assert_ne!(a.content_hash, b.content_hash);
    }

    #[test]
    fn accepts_legitimate_uniform_blank_document_or_light_app() {
        // Blank Notepad (both halves uniform white, low baseline edge density)
        let white_doc = make_grid(|_, _| flat_cell([248, 248, 248, 255]));
        let analysis = analyze_tile_grid(&white_doc, 1000, 1000, 2000, 1000);
        assert_eq!(
            evaluate_frame_analysis(&analysis, 0.2, false),
            FrameVerdict::Valid
        );
        assert_eq!(analysis.dominant_interior_bgra, Some([248, 248, 248, 255]));
    }

    #[test]
    fn adaptive_profiler_gives_fast_apps_short_guards_and_never_drops_slow_apps_to_32ms() {
        let mut profiler = AppRepaintProfiler::default();
        // Fast native Rust app: 28 ms repaint, zero transients
        profiler.set_client_engine_hint(100, ClientEngineHint::NativeFast);
        profiler.record_settled_frame(100, 28.0, 5.0, false, false);
        profiler.record_settled_frame(100, 32.0, 5.2, false, false);
        // Slow Electron app: 3 x 400 ms repaints with transients and blank panes
        profiler.set_client_engine_hint(200, ClientEngineHint::ChromiumElectron);
        for _ in 0..3 {
            profiler.record_settled_frame(200, 400.0, 6.0, true, true);
        }

        let fast_guard = profiler.reversal_guard_100ns(100, true, false, false);
        let fast_after_transient = profiler.reversal_guard_100ns(100, true, true, true);
        let slow_guard = profiler.reversal_guard_100ns(200, true, false, false);
        let slow_after_transient = profiler.reversal_guard_100ns(200, true, true, true);
        assert!(fast_guard <= 80 * 10_000, "fast_guard={fast_guard}");
        assert!(
            fast_after_transient <= 60 * 10_000,
            "fast_after_transient={fast_after_transient}"
        );
        assert!(slow_guard >= 480 * 10_000, "slow_guard={slow_guard}");
        // Observing a transient incomplete frame on an unstable Electron app must NOT
        // drop the reversal guard to 32 ms!
        assert!(
            slow_after_transient >= 300 * 10_000,
            "slow_after_transient={} ms (must not drop to 32 ms)",
            slow_after_transient / 10_000
        );

        // Chromium seed protects cold start, then yields to evidence after >= 3 fast clean frames.
        profiler.set_client_engine_hint(300, ClientEngineHint::ChromiumElectron);
        assert!(profiler.is_multi_stage_app(300));
        for _ in 0..3 {
            profiler.record_paint_sample(
                300,
                TransitionCategory::SplitToFull,
                40.0,
                4.0,
                false,
                false,
                false,
            );
        }
        assert!(
            !profiler.is_multi_stage_app(300),
            "3 consecutive fast clean frames should override Chromium seed"
        );
    }

    #[test]
    fn deep_interior_rejects_chrome_first_dark_purple_reshape_and_detects_structural_growth() {
        // Simulate Failure B `to_rows`: top/bottom 2-cell chrome (titlebar + tabs + status bar)
        // and left half are rich UI, while deep right exposed interior is flat dark purple (14, 5, 32).
        let dark_purple = [32, 5, 14, 255];
        let chrome_first = make_grid(|tx, ty| {
            let is_chrome = !(2..GRID_DIM - 2).contains(&ty) || !(9..GRID_DIM - 2).contains(&tx);
            if is_chrome {
                rich_cell([50, 42, 46, 255])
            } else {
                flat_cell(dark_purple)
            }
        });
        let a = analyze_tile_grid(&chrome_first, 1358, 1736, 2729, 861);
        assert_eq!(
            evaluate_frame_analysis(&a, 4.0, false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill)
        );

        // Next stage: partial right pane paints (`edges` small) -> then full right pane paints.
        let partial = make_grid(|tx, ty| {
            if tx < 9 || ty == 2 {
                rich_cell([50, 42, 46, 255])
            } else {
                TileCell::from_stats(36, 36, 1, 20, [25, 13, 23, 255], 12, 32, 12)
            }
        });
        let full = make_grid(|_, _| rich_cell([20, 5, 6, 255]));
        let a_partial = analyze_tile_grid(&partial, 1358, 1736, 2729, 1736);
        let a_full = analyze_tile_grid(&full, 1358, 1736, 2729, 1736);
        let mut peak = StructuralPeak::from_analysis(&a_partial);
        assert!(peak.observe_growth(&a_full));
        // Oscillating back down and up to the same peak must NOT trigger endless resets!
        assert!(!peak.observe_growth(&a_partial));
        assert!(!peak.observe_growth(&a_full));

        // Outlier-proof dark-blank detection: 2 bright scrollbar cells inside a 95% dark
        // `#090909` right half must STILL be rejected as DarkBlankFill.
        let outlier_dark = make_grid(|tx, ty| {
            if tx < 8 {
                TileCell::from_stats(36, 36, 1, 20, [50, 42, 46, 255], 12, 32, 12)
            } else if tx == 13 && (ty == 3 || ty == 4) {
                rich_cell([80, 75, 90, 255])
            } else {
                flat_cell([9, 9, 9, 255])
            }
        });
        let a_outlier = analyze_tile_grid(&outlier_dark, 1358, 1736, 2729, 1736);
        assert!(!a_outlier.exposed_all_same_color);
        assert!(a_outlier.exposed_dark_flat_ratio >= 0.90);
        assert_eq!(
            evaluate_frame_analysis(&a_outlier, 0.9, false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill)
        );

        // Medium divider growth (+381 px, 1358 -> 1739) must still have plenty of exposed cells
        // and never collapse to `EmptyContentSize`.
        let divider_painted = make_grid(|_, _| rich_cell([52, 44, 48, 255]));
        let a_div = analyze_tile_grid(&divider_painted, 1358, 1736, 1739, 1736);
        assert!(a_div.exposed_cells >= 24, "exposed={}", a_div.exposed_cells);
        assert_eq!(
            evaluate_frame_analysis(&a_div, 4.0, false),
            FrameVerdict::Valid
        );
    }

    #[cfg(windows)]
    #[test]
    fn gpu_compute_shader_analyzes_real_d3d11_texture_accurately() {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let d3d = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");
        let mut validator = GpuGridValidator::new(d3d.clone());
        assert!(
            validator.uses_compute_shader(),
            "expected d3dcompiler_47.dll CS_5_0 compute shader on Windows 11"
        );

        // Build a 256x256 BGRA texture: left half striped rich UI, right half flat purple (Failure B/C)
        let w = 256u32;
        let h = 256u32;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                if x < w / 2 {
                    // Alternating high-contrast stripes simulating UI text/chrome
                    let v = if ((x / 4) + (y / 4)) % 2 == 0 {
                        210u8
                    } else {
                        40u8
                    };
                    pixels[idx] = v;
                    pixels[idx + 1] = v;
                    pixels[idx + 2] = v;
                    pixels[idx + 3] = 255;
                } else {
                    // Flat purple placeholder RGB(110, 82, 145) -> BGRA(145, 82, 110, 255)
                    pixels[idx] = 145;
                    pixels[idx + 1] = 82;
                    pixels[idx + 2] = 110;
                    pixels[idx + 3] = 255;
                }
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            d3d.device()
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("create test texture");
        }
        let tex = tex.unwrap();

        let ticket = validator.dispatch(&tex, w, h).expect("dispatch compute");
        assert!(ticket.is_compute);
        let mut grid = [TileCell::default(); GRID_CELLS];
        assert!(validator.try_read_grid(ticket, false, &mut grid).unwrap());

        let analysis = analyze_tile_grid(&grid, (w / 2) as i32, h as i32, w as i32, h as i32);
        assert!(
            analysis.unexposed_edge_density > 5.0,
            "left half should have high edges: {}",
            analysis.unexposed_edge_density
        );
        assert_eq!(analysis.exposed_edge_density, 0.0);
        assert!(analysis.exposed_all_same_color);
        assert_eq!(analysis.exposed_color_bgr, [145, 82, 110]);
        assert_eq!(
            evaluate_frame_analysis(&analysis, 4.0, false),
            FrameVerdict::SuspectFlat(RejectReason::FlatUnpaintedPane)
        );
        assert_eq!(validator.in_use_count(), 0);
    }

    #[cfg(windows)]
    fn create_test_bgra_texture(
        d3d: &crate::render::d3d11::D3d11Context,
        w: u32,
        h: u32,
        bind_srv: bool,
        pixel_fn: impl Fn(u32, u32) -> [u8; 4],
    ) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                pixels[idx..idx + 4].copy_from_slice(&pixel_fn(x, y));
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: if bind_srv {
                D3D11_BIND_SHADER_RESOURCE.0 as u32
            } else {
                0
            },
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            d3d.device()
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("create test texture");
        }
        tex.unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn mixed_hdr_and_sdr_readbacks_preserve_srgb_colors_and_alpha() {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
        };

        let device = crate::render::d3d11::D3d11Context::new().unwrap();
        let mut validator = GpuGridValidator::new(device.clone());
        let pixels = vec![[0x3851u16, 0x3d00, 0x1d00, 0x3800]; 384 * 384];
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 384,
            Height: 384,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: desc.Width * 8,
            SysMemSlicePitch: 0,
        };
        let mut hdr = None;
        unsafe {
            device
                .device()
                .CreateTexture2D(&desc, Some(&init), Some(&mut hdr))
                .unwrap();
        }
        let hdr = hdr.unwrap();
        let sdr = create_test_bgra_texture(&device, 384, 384, true, |_, _| [33, 29, 25, 255]);
        for compute in [true, false] {
            if !compute {
                validator.disable_compute_for_test();
            }
            let requests = [
                (&hdr, 2500, [6, 188, 128, 128]),
                (&sdr, 2500, [33, 29, 25, 255]),
                (&hdr, 1000, [15, 255, 194, 128]),
            ];
            let pending = requests.map(|(texture, white, expected)| {
                let ticket = validator
                    .dispatch_for_resize_with_white_level(texture, 64, 64, 384, 384, white)
                    .unwrap();
                assert_eq!(ticket.is_compute, compute);
                (ticket, expected)
            });
            for (ticket, expected) in pending.into_iter().rev() {
                let mut grid = ResizeGridResult::default();
                assert!(
                    validator
                        .try_read_resize_grid(ticket, false, &mut grid)
                        .unwrap()
                );
                for cell in grid
                    .full
                    .iter()
                    .chain(&grid.right_strip)
                    .chain(&grid.bottom_strip)
                    .chain(&grid.right_seam_strip)
                    .chain(&grid.bottom_seam_strip)
                {
                    assert_eq!(cell.avg_bgra(), expected, "compute={compute}");
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn concurrent_gpu_readbacks_never_alias_in_compute_or_fallback_and_enforce_slot_lifecycle() {
        let d3d = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");
        let w = 256u32;
        let h = 256u32;

        // 6 distinct textures: index 0 has a dark blank right half, indices 1..6 are distinct painted UIs.
        let mut srv_textures = Vec::new();
        let mut no_srv_textures = Vec::new();
        for id in 0u8..6 {
            let mk = |x: u32, y: u32| -> [u8; 4] {
                if id == 0 && x >= w / 2 {
                    [28, 24, 24, 255]
                } else {
                    let b = if ((x / 4) + (y / 4)).is_multiple_of(2) {
                        35u8
                    } else {
                        180u8
                    };
                    [b, b.saturating_add(11 * id), b, 255]
                }
            };
            srv_textures.push(create_test_bgra_texture(&d3d, w, h, true, mk));
            no_srv_textures.push(create_test_bgra_texture(&d3d, w, h, false, mk));
        }

        for (label, disable_compute, textures) in [
            ("compute", false, &srv_textures),
            ("fallback", true, &no_srv_textures),
        ] {
            let mut validator = GpuGridValidator::new(d3d.clone());
            if disable_compute {
                validator.disable_compute_for_test();
            }

            // Capture ground-truth single-request reference grids.
            let mut refs = Vec::new();
            for tex in textures {
                let ticket = validator.dispatch(tex, w, h).expect("ref dispatch");
                assert_eq!(ticket.is_compute, !disable_compute);
                let mut g = [TileCell::default(); GRID_CELLS];
                assert!(validator.try_read_grid(ticket, false, &mut g).unwrap());
                // Double read of a consumed ticket must fail cleanly.
                assert!(validator.try_read_grid(ticket, false, &mut g).is_err());
                refs.push(g);
            }
            assert_eq!(validator.in_use_count(), 0, "{label}: leaked ref slot");

            // Overlap 1, 2, 3, and 6 simultaneous pending readbacks across repeated trials.
            for batch in [1usize, 2, 3, 6] {
                for _trial in 0..20 {
                    let mut pending = Vec::new();
                    for i in 0..batch {
                        let ticket = validator
                            .dispatch(&textures[i], w, h)
                            .expect("concurrent dispatch");
                        let mut g = [TileCell::default(); GRID_CELLS];
                        if validator.try_read_grid(ticket, true, &mut g).unwrap() {
                            assert_eq!(g, refs[i], "{label} batch={batch} immediate mismatch");
                        } else {
                            pending.push((i, ticket));
                        }
                    }
                    unsafe { d3d.immediate_context().Flush() };
                    for (i, ticket) in pending {
                        let mut g = [TileCell::default(); GRID_CELLS];
                        assert!(validator.try_read_grid(ticket, false, &mut g).unwrap());
                        assert_eq!(g, refs[i], "{label} batch={batch} async mismatch idx={i}");
                        if i == 0 {
                            let a = analyze_tile_grid(&g, 128, 256, 256, 256);
                            assert_eq!(
                                evaluate_frame_analysis(&a, 4.0, false),
                                FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                                "{label} batch={batch}: blank frame approved!"
                            );
                        }
                    }
                    assert_eq!(validator.in_use_count(), 0, "{label} batch={batch} leak");
                }
            }

            // Verify slot cap saturation (>16 overlapping dispatches never overwrite an active slot),
            // discard_ticket frees slots cleanly, and discarded tickets are rejected.
            let mut saturated = Vec::new();
            for i in 0..16 {
                let ticket = validator
                    .dispatch(&textures[i % textures.len()], w, h)
                    .expect("within MAX_READBACK_SLOTS");
                saturated.push((i % textures.len(), ticket));
            }
            assert_eq!(validator.in_use_count(), 16, "{label}: expected 16 in use");
            assert!(
                validator.dispatch(&textures[1], w, h).is_none(),
                "{label}: 17th overlapping dispatch must return None instead of overwriting"
            );

            // Discard slot 0, verify its old ticket fails and a fresh dispatch succeeds.
            let discarded = saturated.remove(0).1;
            validator.discard_ticket(discarded);
            assert_eq!(validator.in_use_count(), 15);
            let mut tmp = [TileCell::default(); GRID_CELLS];
            assert!(validator.try_read_grid(discarded, false, &mut tmp).is_err());

            let replacement = validator
                .dispatch(&textures[2], w, h)
                .expect("dispatch after discard");
            assert_eq!(replacement.slot, discarded.slot);
            assert_ne!(replacement.version, discarded.version);
            // Old stale ticket pointing to the reused slot must still be rejected!
            assert!(validator.try_read_grid(discarded, false, &mut tmp).is_err());
            assert!(
                validator
                    .try_read_grid(replacement, false, &mut tmp)
                    .unwrap()
            );
            assert_eq!(tmp, refs[2], "{label}: replacement data mismatch");

            for (idx, ticket) in saturated {
                let mut g = [TileCell::default(); GRID_CELLS];
                assert!(validator.try_read_grid(ticket, false, &mut g).unwrap());
                assert_eq!(g, refs[idx], "{label}: saturated slot mismatch idx={idx}");
            }
            assert_eq!(
                validator.in_use_count(),
                0,
                "{label}: leak after saturation"
            );
        }
    }

    #[test]
    fn analyze_tile_grid_never_misses_narrow_or_moderate_resize_increments() {
        let painted = [rich_cell([145, 120, 100, 255]); GRID_CELLS];
        for (ow, oh, w, h) in [
            (1354, 1736, 1408, 1736),
            (1740, 1736, 1794, 1736),
            (2729, 857, 2729, 891),
            (2729, 1080, 2729, 1114),
            (2729, 1100, 2729, 1134),
            (2729, 1400, 2729, 1434),
            (2529, 1736, 2729, 1736),
            (1740, 1736, 1920, 1736), // +180
            (1740, 1736, 1921, 1736), // +181
            (1740, 1736, 2040, 1736), // +300
            (1740, 1736, 2041, 1736), // +301
            (1354, 1736, 2729, 1736),
            (1354, 858, 1408, 892), // dual-axis narrow growth
        ] {
            let a = analyze_tile_grid(&painted, ow, oh, w, h);
            assert!(
                a.exposed_cells > 0,
                "{ow}x{oh} -> {w}x{h} yielded 0 exposed cells!"
            );
            assert_eq!(
                evaluate_frame_analysis(&a, 0.0, false),
                FrameVerdict::Valid,
                "{ow}x{oh} -> {w}x{h} failed on painted grid"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn gpu_resize_strip_sampling_distinguishes_painted_vs_blank_narrow_and_threshold_strips() {
        let d3d = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");
        let mut validator = GpuGridValidator::new(d3d.clone());
        assert!(validator.uses_compute_shader());

        // Test horizontal narrow (+54 at 1354 & 1740), threshold (+180, +181, +200, +300, +301),
        // and vertical narrow (+34 at 857, 1080, 1400) on REAL GPU textures!
        // Use compact scaled heights/widths that exercise the exact pixel boundaries fast.
        let cases: &[(u32, u32, u32, u32, bool)] = &[
            // (old_w, old_h, new_w, new_h, vertical_only)
            (1354, 512, 1408, 512, false), // +54 px narrow horizontal
            (1740, 512, 1794, 512, false), // +54 px narrow horizontal (failed before!)
            (1740, 512, 1920, 512, false), // +180 px boundary
            (1740, 512, 1921, 512, false), // +181 px boundary
            (2529, 512, 2729, 512, false), // +200 px moderate (failed before!)
            (1740, 512, 2040, 512, false), // +300 px boundary
            (1740, 512, 2041, 512, false), // +301 px boundary
            (512, 857, 512, 891, true),    // +34 px narrow vertical
            (512, 1080, 512, 1114, true),  // +34 px narrow vertical (failed before!)
            (512, 1400, 512, 1434, true),  // +34 px narrow vertical (failed before!)
            (512, 857, 566, 891, false),   // dual-axis narrow (+54 x +34)
        ];

        for &(ow, oh, nw, nh, vertical_only) in cases {
            let painted_tex = create_test_bgra_texture(&d3d, nw, nh, true, |x, y| {
                let v = if ((x / 4) + (y / 4)).is_multiple_of(2) {
                    205u8
                } else {
                    42u8
                };
                [v, v, v, 255]
            });
            let blank_tex = create_test_bgra_texture(&d3d, nw, nh, true, |x, y| {
                if x >= ow || y >= oh {
                    // Unpainted dark Electron gutter strictly in the newly exposed strip
                    [28, 24, 24, 255]
                } else {
                    let v = if ((x / 4) + (y / 4)) % 2 == 0 {
                        205u8
                    } else {
                        42u8
                    };
                    [v, v, v, 255]
                }
            });

            // 1. Fully painted frame MUST pass Valid with exposed_cells >= 16.
            let t_ok = validator
                .dispatch_for_resize(&painted_tex, ow, oh, nw, nh)
                .expect("dispatch painted");
            let mut g_ok = ResizeGridResult::default();
            assert!(
                validator
                    .try_read_resize_grid(t_ok, false, &mut g_ok)
                    .unwrap()
            );
            let a_ok = analyze_resize_grid(&g_ok, ow as i32, oh as i32, nw as i32, nh as i32);
            assert!(
                a_ok.exposed_cells >= 16,
                "{ow}x{oh}->{nw}x{nh} painted exposed_cells={}",
                a_ok.exposed_cells
            );
            assert_eq!(
                evaluate_frame_analysis(&a_ok, 4.0, false),
                FrameVerdict::Valid,
                "{ow}x{oh}->{nw}x{nh} painted should be Valid"
            );

            // 2. Painted old area + blank newly exposed strip MUST NOT pass Valid!
            let t_bad = validator
                .dispatch_for_resize(&blank_tex, ow, oh, nw, nh)
                .expect("dispatch blank");
            let mut g_bad = ResizeGridResult::default();
            assert!(
                validator
                    .try_read_resize_grid(t_bad, false, &mut g_bad)
                    .unwrap()
            );
            let a_bad = analyze_resize_grid(&g_bad, ow as i32, oh as i32, nw as i32, nh as i32);
            assert!(
                a_bad.unexposed_edge_density >= 2.0,
                "{ow}x{oh}->{nw}x{nh} unexposed control lost: {}",
                a_bad.unexposed_edge_density
            );
            let verdict = evaluate_frame_analysis(&a_bad, 4.0, false);
            let is_marginal =
                (nw - ow) <= 300 && (nh - oh) <= 300 && (nw - ow) * 3 < nw && (nh - oh) * 3 < nh;
            if vertical_only || is_marginal {
                assert_eq!(
                    verdict,
                    FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill),
                    "{ow}x{oh}->{nw}x{nh} blank marginal strip must be SuspectFlat(DarkBlankFill)"
                );
            } else {
                assert_eq!(
                    verdict,
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                    "{ow}x{oh}->{nw}x{nh} blank large strip must be Rejected(DarkBlankFill)"
                );
            }
            // Pure black (#000000) unpainted strip MUST ALWAYS be hard Rejected regardless of size.
            let pure_black_tex = create_test_bgra_texture(&d3d, nw, nh, true, |x, y| {
                if x >= ow || y >= oh {
                    [0, 0, 0, 255]
                } else {
                    let v = if ((x / 4) + (y / 4)).is_multiple_of(2) {
                        205u8
                    } else {
                        42u8
                    };
                    [v, v, v, 255]
                }
            });
            let t_blk = validator
                .dispatch_for_resize(&pure_black_tex, ow, oh, nw, nh)
                .expect("dispatch pure black");
            let mut g_blk = ResizeGridResult::default();
            assert!(
                validator
                    .try_read_resize_grid(t_blk, false, &mut g_blk)
                    .unwrap()
            );
            let a_blk = analyze_resize_grid(&g_blk, ow as i32, oh as i32, nw as i32, nh as i32);
            assert_eq!(
                evaluate_frame_analysis(&a_blk, 4.0, false),
                FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                "{ow}x{oh}->{nw}x{nh} pure black strip must always be hard Rejected"
            );
            assert_ne!(
                a_ok.content_hash, a_bad.content_hash,
                "{ow}x{oh}->{nw}x{nh} strip hash must distinguish painted vs blank"
            );
        }
        assert_eq!(validator.in_use_count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn gpu_large_resize_catches_outer_seam_and_middle_blind_spots_on_compute_and_fallback() {
        let d3d = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");

        // Compact proportional textures exercising every Issue A blind-spot geometry
        // (outer 320px edge, inner 320px seam, 600px/900px dark edge, 150px transparent hole,
        // and Spotify 992x1880 with 110px transparent right edge) on BOTH compute AND fallback!
        let painted_px = |x: u32, y: u32| -> [u8; 4] {
            let v = if ((x / 4) + (y / 4)).is_multiple_of(2) {
                205u8
            } else {
                48u8
            };
            [v, v.saturating_sub(8), v.saturating_sub(16), 255]
        };

        for disable_compute in [false, true] {
            let label = if disable_compute {
                "fallback"
            } else {
                "compute"
            };
            let mut validator = GpuGridValidator::new(d3d.clone());
            if disable_compute {
                validator.disable_compute_for_test();
            }

            // 1. Horizontal expansion 1354x256 -> 2729x256 (exact horizontal geometry from audit)
            let h_cases: &[(&str, u32, u32, [u8; 4], FrameVerdict)] = &[
                ("painted", 2729, 2729, [0, 0, 0, 255], FrameVerdict::Valid),
                (
                    "320px_black_edge",
                    2409,
                    2729,
                    [0, 0, 0, 255],
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                ),
                (
                    "320px_transparent_edge",
                    2409,
                    2729,
                    [0, 0, 0, 0],
                    FrameVerdict::Rejected(RejectReason::UnpaintedAlpha),
                ),
                (
                    "320px_dark_edge",
                    2409,
                    2729,
                    [23, 14, 11, 255],
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                ),
                (
                    "320px_dark_seam",
                    1354,
                    1674,
                    [23, 14, 11, 255],
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                ),
                (
                    "600px_dark_edge",
                    2129,
                    2729,
                    [23, 14, 11, 255],
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                ),
                (
                    "150px_transparent_middle_hole",
                    1704,
                    1854,
                    [0, 0, 0, 0],
                    FrameVerdict::Rejected(RejectReason::UnpaintedAlpha),
                ),
            ];
            for &(name, b0, b1, fill, expected) in h_cases {
                let tex = create_test_bgra_texture(&d3d, 2729, 256, !disable_compute, |x, y| {
                    if x >= b0 && x < b1 {
                        fill
                    } else {
                        painted_px(x, y)
                    }
                });
                let ticket = validator
                    .dispatch_for_resize(&tex, 1354, 256, 2729, 256)
                    .expect("dispatch h");
                let mut res = ResizeGridResult::default();
                assert!(
                    validator
                        .try_read_resize_grid(ticket, false, &mut res)
                        .unwrap()
                );
                let a = analyze_resize_grid(&res, 1354, 256, 2729, 256);
                assert_eq!(
                    evaluate_frame_analysis(&a, 4.0, false),
                    expected,
                    "{label} horiz {name}: opaque={:.2} dark={:.2} non_blk={:.2}",
                    a.exposed_opaque_ratio,
                    a.exposed_dark_flat_ratio,
                    a.exposed_non_black_ratio
                );
            }

            // 2. Vertical expansion 256x857 -> 256x1736 (exact vertical geometry from audit)
            let v_cases: &[(&str, u32, u32, [u8; 4], FrameVerdict)] = &[
                ("painted", 1736, 1736, [0, 0, 0, 255], FrameVerdict::Valid),
                (
                    "320px_transparent_bottom",
                    1416,
                    1736,
                    [0, 0, 0, 0],
                    FrameVerdict::Rejected(RejectReason::UnpaintedAlpha),
                ),
                (
                    "320px_black_bottom",
                    1416,
                    1736,
                    [0, 0, 0, 255],
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                ),
                (
                    "320px_dark_seam",
                    857,
                    1177,
                    [23, 14, 11, 255],
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill),
                ),
                (
                    "150px_transparent_middle_hole",
                    1207,
                    1357,
                    [0, 0, 0, 0],
                    FrameVerdict::Rejected(RejectReason::UnpaintedAlpha),
                ),
            ];
            for &(name, b0, b1, fill, expected) in v_cases {
                let tex = create_test_bgra_texture(&d3d, 256, 1736, !disable_compute, |x, y| {
                    if y >= b0 && y < b1 {
                        fill
                    } else {
                        painted_px(x, y)
                    }
                });
                let ticket = validator
                    .dispatch_for_resize(&tex, 256, 857, 256, 1736)
                    .expect("dispatch v");
                let mut res = ResizeGridResult::default();
                assert!(
                    validator
                        .try_read_resize_grid(ticket, false, &mut res)
                        .unwrap()
                );
                let a = analyze_resize_grid(&res, 256, 857, 256, 1736);
                assert_eq!(
                    evaluate_frame_analysis(&a, 4.0, false),
                    expected,
                    "{label} vert {name}: opaque={:.2} dark={:.2} non_blk={:.2}",
                    a.exposed_opaque_ratio,
                    a.exposed_dark_flat_ratio,
                    a.exposed_non_black_ratio
                );
            }

            // 3. Spotify control (992x256, old_w=496 -> 992) with 110px transparent right edge [882, 992)
            let spotify_hole =
                create_test_bgra_texture(&d3d, 992, 256, !disable_compute, |x, y| {
                    if x >= 882 {
                        [0, 0, 0, 0]
                    } else {
                        painted_px(x, y)
                    }
                });
            let t_sp = validator
                .dispatch_for_resize(&spotify_hole, 496, 256, 992, 256)
                .expect("dispatch spotify");
            let mut g_sp = ResizeGridResult::default();
            assert!(
                validator
                    .try_read_resize_grid(t_sp, false, &mut g_sp)
                    .unwrap()
            );
            let a_sp = analyze_resize_grid(&g_sp, 496, 256, 992, 256);
            assert!(
                a_sp.exposed_opaque_ratio < 0.25,
                "{label} Spotify 110px transparent edge opaque_ratio={:.2}",
                a_sp.exposed_opaque_ratio
            );
            assert_eq!(
                evaluate_frame_analysis(&a_sp, 4.0, false),
                FrameVerdict::Rejected(RejectReason::UnpaintedAlpha),
                "{label} Spotify 110px transparent right edge must be rejected"
            );

            // 4. Legitimately translucent window (unexposed half also translucent alpha=0)
            //    must NOT be falsely rejected as UnpaintedAlpha.
            let glass_tex = create_test_bgra_texture(&d3d, 992, 256, !disable_compute, |x, y| {
                if (x + y).is_multiple_of(3) {
                    [200, 200, 200, 255]
                } else {
                    [0, 0, 0, 0]
                }
            });
            let t_gl = validator
                .dispatch_for_resize(&glass_tex, 496, 256, 992, 256)
                .expect("dispatch glass");
            let mut g_gl = ResizeGridResult::default();
            assert!(
                validator
                    .try_read_resize_grid(t_gl, false, &mut g_gl)
                    .unwrap()
            );
            let a_gl = analyze_resize_grid(&g_gl, 496, 256, 992, 256);
            assert_eq!(
                evaluate_frame_analysis(&a_gl, 1.0, false),
                FrameVerdict::Valid,
                "{label} translucent window should be accepted"
            );

            assert_eq!(validator.in_use_count(), 0, "{label}: leaked readback slot");
        }
    }

    #[test]
    fn dark_editor_matching_outer_margin_uses_quiescence_while_mismatched_gutter_hard_rejects() {
        let editor_bg = [28, 24, 24, 255];
        let mismatched_gutter = [6, 6, 8, 255];

        // Dark editor: unexposed half has code rows + flat #18181c editor background cells,
        // newly exposed right half has code extending past old_w + 220px matching empty margin on outer right.
        let matching_margin = make_grid(|tx, ty| {
            if (tx >= 14 && (2..GRID_DIM - 2).contains(&ty))
                || (tx < 8 && (ty == 4 || ty == 5 || ty == 10 || ty == 11))
            {
                flat_cell(editor_bg)
            } else {
                rich_cell(editor_bg)
            }
        });
        let mut res_match = ResizeGridResult {
            full: matching_margin,
            has_right_strip: true,
            ..ResizeGridResult::default()
        };
        res_match.right_strip = [flat_cell(editor_bg); STRIP_CELLS];
        let a_match = analyze_resize_grid(&res_match, 1354, 1736, 2729, 1736);
        assert_eq!(
            evaluate_frame_analysis(&a_match, 4.0, false),
            FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill),
            "matching dark editor outer margin should settle via quiescence rather than permanent reject"
        );

        // Same layout, but outer edge is mismatched dark blank void -> hard Rejected!
        let mut res_mismatch = ResizeGridResult {
            full: matching_margin,
            has_right_strip: true,
            ..ResizeGridResult::default()
        };
        res_mismatch.right_strip = [flat_cell(mismatched_gutter); STRIP_CELLS];
        let a_mis = analyze_resize_grid(&res_mismatch, 1354, 1736, 2729, 1736);
        assert_eq!(
            evaluate_frame_analysis(&a_mis, 4.0, false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill),
            "mismatched dark gutter must remain hard Rejected"
        );
    }

    #[test]
    fn profiler_isolates_transition_categories_decays_instability_and_learns_post_handoff_failures()
    {
        let mut p = AppRepaintProfiler::default();
        assert_eq!(
            ClientEngineHint::from_window_class("Chrome_WidgetWin_1"),
            ClientEngineHint::ChromiumElectron
        );
        assert_eq!(
            ClientEngineHint::from_window_class("Zed::Window"),
            ClientEngineHint::NativeFast
        );

        // Fast SmallAdjustment samples must not erase slow MonitorDpiTransfer history.
        p.record_paint_sample(
            501,
            TransitionCategory::MonitorDpiTransfer,
            420.0,
            5.0,
            true,
            true,
            false,
        );
        for _ in 0..4 {
            p.record_paint_sample(
                501,
                TransitionCategory::SmallAdjustment,
                35.0,
                5.0,
                false,
                false,
                false,
            );
        }
        let dpi_extra = p.category_adaptive_extra_ns(
            501,
            TransitionCategory::MonitorDpiTransfer,
            180 * 1_000_000,
        );
        let small_extra =
            p.category_adaptive_extra_ns(501, TransitionCategory::SmallAdjustment, 180 * 1_000_000);
        assert!(
            dpi_extra >= 450 * 1_000_000,
            "dpi_extra={} ms",
            dpi_extra / 1_000_000
        );
        assert!(dpi_extra > small_extra);

        // Post-handoff late blank failure elevates app immediately into multi-stage protection.
        p.set_client_engine_hint(502, ClientEngineHint::NativeFast);
        p.record_paint_sample(
            502,
            TransitionCategory::SplitToFull,
            30.0,
            4.0,
            false,
            false,
            false,
        );
        assert!(!p.is_multi_stage_app(502));
        p.record_post_handoff_failure(502, TransitionCategory::SplitToFull);
        assert!(p.is_multi_stage_app(502));
        let elevated = p.reversal_guard_100ns(502, true, true, true);
        assert!(
            elevated >= 240 * 10_000,
            "elevated={} ms",
            elevated / 10_000
        );

        // Instability decays cleanly back down after sustained clean frames.
        for _ in 0..16 {
            p.record_paint_sample(
                502,
                TransitionCategory::SplitToFull,
                35.0,
                4.0,
                false,
                false,
                false,
            );
        }
        assert!(
            !p.is_multi_stage_app(502),
            "instability score should decay after sustained clean fast frames"
        );
    }

    #[test]
    fn reflow_colors_are_opaque_and_ignore_empty_samples() {
        let bg = [36, 50, 22, 255];
        let mut grid = [TileCell::from_stats(0, 0, 0, 0, [0; 4], 0, 0, 0); GRID_CELLS];
        grid[GRID_CELLS - 1] =
            TileCell::from_stats(36, 36, 0, 0, [116, 130, 102, 255], 102, 130, 0);
        let bands = extract_safe_edge_bands(&grid, bg);
        let (last, rest) = bands.reflow_colors.split_last().unwrap();
        assert_eq!(*last, [46, 60, 32, 255]);
        assert!(rest.iter().all(|p| *p == bg));
    }

    #[test]
    fn safe_edge_bands_never_smear_text_rows_and_preserve_uniform_chrome_and_sidebar() {
        let editor_bg = [24, 22, 26, 255];
        let title_bg = [44, 42, 48, 255];
        let sidebar_bg = [34, 32, 38, 255];
        let text_bright = [220, 220, 220, 255];

        let mut grid = [TileCell::from_stats(36, 36, 0, 2, editor_bg, 22, 26, 4); GRID_CELLS];
        // Row 0: uniform titlebar chrome
        for cell in &mut grid[0..GRID_DIM] {
            *cell = TileCell::from_stats(36, 36, 0, 2, title_bg, 42, 48, 4);
        }
        // Columns 0..3 (rows 1..15): uniform sidebar
        for gy in 1..GRID_DIM {
            for gx in 0..3 {
                grid[gy * GRID_DIM + gx] =
                    TileCell::from_stats(36, 36, 0, 2, sidebar_bg, 32, 38, 4);
            }
        }
        // Row 5 (all right interior columns): dense text/code with high edges and spread!
        for gx in 4..GRID_DIM {
            grid[5 * GRID_DIM + gx] = TileCell::from_stats(36, 36, 18, 96, text_bright, 24, 220, 8);
        }

        let bands = extract_safe_edge_bands(&grid, editor_bg);
        assert_eq!(
            bands.right_bands[0], title_bg,
            "uniform titlebar chrome should continue cleanly horizontally"
        );
        assert_eq!(
            bands.right_bands[5], editor_bg,
            "dense text row must NEVER smear bright text into growing area; must fall back to editor_bg"
        );
        assert_eq!(
            bands.bottom_bands[1], sidebar_bg,
            "uniform sidebar column should continue cleanly vertically"
        );
        assert_eq!(
            bands.bottom_bands[10], editor_bg,
            "uniform editor column should continue cleanly vertically"
        );

        // Dark-mode edge matching: seam-adjacent dark OLED background `#0b0a0f` (`non_black == 0`)
        // must be preferred over a brighter accent gradient deeper inside the window.
        let oled_dark = [15, 10, 11, 255];
        let bright_accent = [49, 30, 42, 255];
        let mut dark_grid = [TileCell::from_stats(36, 0, 0, 2, oled_dark, 10, 15, 3); GRID_CELLS];
        for gy in 1..(GRID_DIM - 1) {
            for gx in 6..11 {
                dark_grid[gy * GRID_DIM + gx] =
                    TileCell::from_stats(36, 36, 0, 2, bright_accent, 30, 49, 4);
            }
        }
        let dark_bands = extract_safe_edge_bands(&dark_grid, oled_dark);
        assert_eq!(
            dark_bands.right_bands[6], oled_dark,
            "dark seam-adjacent background must match `#0b0a0f` without bright accent seam"
        );
    }

    #[test]
    fn mixed_dpi_electron_quiescence_waits_past_gpu_rerasterization() {
        let mut prof = AppRepaintProfiler::default();
        prof.set_client_engine_hint(777, ClientEngineHint::ChromiumElectron);
        let small =
            prof.flat_pane_quiescence_for_category_100ns(777, TransitionCategory::SmallAdjustment);
        let split =
            prof.flat_pane_quiescence_for_category_100ns(777, TransitionCategory::SplitToFull);
        let mixed_dpi = prof
            .flat_pane_quiescence_for_category_100ns(777, TransitionCategory::MonitorDpiTransfer);
        let reversal =
            prof.flat_pane_quiescence_for_category_100ns(777, TransitionCategory::RapidReversal);
        assert_eq!(small, 110 * 10_000);
        assert_eq!(split, 160 * 10_000);
        assert!(
            mixed_dpi >= 500 * 10_000,
            "mixed-DPI Electron quiescence must wait >=500ms to avoid accepting transient half-gray DPI frames; got {}ms",
            mixed_dpi / 10_000
        );
        assert!(reversal >= 500 * 10_000);
    }

    #[test]
    fn oled_centered_web_page_uses_quiescence_while_non_oled_and_seam_voids_reject() {
        let oled_painted_seam = FrameAnalysis {
            exposed_cells: 60,
            exposed_opaque_ratio: 1.0,
            unexposed_opaque_ratio: 1.0,
            exposed_non_black_ratio: 0.42,
            unexposed_non_black_ratio: 0.48,
            exposed_flat_ratio: 0.55,
            exposed_dominant_flat_ratio: 0.55,
            exposed_dark_flat_ratio: 0.55,
            exposed_all_same_color: false,
            exposed_color_bgr: [0, 0, 0],
            exposed_edge_density: 3.2,
            unexposed_edge_density: 3.5,
            interior_edge_density: 3.4,
            quadrant_edges: [3.2, 3.0, 2.8, 3.1],
            exposed_hash: 42,
            content_hash: 99,
            dominant_interior_bgra: Some([0, 0, 0, 255]),
            edge_bands: None,
            narrow_vertical_only: false,
            narrow_marginal_strip: false,
            large_horizontal_growth: true,
            large_vertical_growth: false,
            worst_band_opaque_ratio: 1.0,
            worst_band_non_black_ratio: 0.0,
            worst_band_dark_flat_ratio: 1.0,
            worst_band_dark_bgr: Some([0, 0, 0]),
            worst_band_is_seam: false,
            dark_cols: 0,
            dark_rows: 0,
            seam_dark_cols: 0,
            seam_dark_rows: 0,
            unexposed_bg_bgr: Some([0, 0, 0]),
            max_contiguous_dark_px: 700,
            exposed_span_px: 1375,
        };
        assert_eq!(
            evaluate_frame_analysis(&oled_painted_seam, 3.0, false),
            FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill),
            "centered #000000 OLED site with painted seam+middle must confirm via quiescence"
        );

        // Non-OLED dark-slate app (`#20242c`) with a #000000 outer black edge MUST stay hard Rejected!
        let mut non_oled = oled_painted_seam;
        non_oled.unexposed_bg_bgr = Some([44, 36, 32]);
        non_oled.unexposed_non_black_ratio = 1.0;
        assert_eq!(
            evaluate_frame_analysis(&non_oled, 3.0, false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill),
            "non-OLED app with pure-black outer edge must remain hard Rejected"
        );

        // OLED app with a pure-black SEAM void immediately after old_width MUST stay hard Rejected!
        let mut seam_void = oled_painted_seam;
        seam_void.worst_band_is_seam = true;
        assert_eq!(
            evaluate_frame_analysis(&seam_void, 3.0, false),
            FrameVerdict::Rejected(RejectReason::DarkBlankFill),
            "pure-black seam gap on OLED app must remain hard Rejected"
        );
    }

    #[test]
    fn native_fast_same_dpi_uses_short_stability_dwell() {
        let mut prof = AppRepaintProfiler::default();
        prof.set_client_engine_hint(101, ClientEngineHint::NativeFast);
        prof.set_client_engine_hint(202, ClientEngineHint::ChromiumElectron);
        let (native_dwell, _) = prof.stability_window_100ns(101, true, true, false, false, false);
        let (electron_dwell, _) = prof.stability_window_100ns(202, true, true, false, false, false);
        let (native_dpi_dwell, _) =
            prof.stability_window_100ns(101, true, true, false, true, false);
        assert_eq!(native_dwell, 24 * 10_000);
        assert_eq!(electron_dwell, 80 * 10_000);
        assert_eq!(native_dpi_dwell, 115 * 10_000);
    }
}

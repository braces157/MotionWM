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

mod analysis;
#[cfg(windows)]
mod gpu;
mod profiler;
#[cfg(windows)]
mod sampling;
#[cfg(test)]
mod tests;

pub use analysis::{analyze_resize_grid, analyze_tile_grid};
#[cfg(windows)]
pub use gpu::{GpuGridValidator, PendingGridTicket};
pub use profiler::{
    AppRepaintProfiler, AppRepaintStats, CategoryRepaintStats, ClientEngineHint, TransitionCategory,
};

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

fn bgr_matches_close(a: [u8; 3], b: [u8; 3], max_diff: u8) -> bool {
    a[0].abs_diff(b[0]) <= max_diff
        && a[1].abs_diff(b[1]) <= max_diff
        && a[2].abs_diff(b[2]) <= max_diff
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

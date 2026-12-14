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
const SUBGRID_SAMPLES_PER_CELL: u32 = 36; // 6x6 samples per tile
const FLAT_SPREAD_MAX: u32 = 4;
const NS_PER_MS: u64 = 1_000_000;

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

/// Complete structural summary derived from a 16x16 frame grid.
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
    pub interior_edge_density: f32,
    pub quadrant_edges: [f32; 4], // TL, TR, BL, BR
    pub dominant_interior_bgra: Option<[u8; 4]>,
    pub content_hash: u64,
    pub narrow_vertical_only: bool,
    pub large_horizontal_growth: bool,
    pub large_vertical_growth: bool,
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
    let nw = new_w.max(1) as f32;
    let nh = new_h.max(1) as f32;
    let ow = old_w.max(0) as f32;
    let oh = old_h.max(0) as f32;
    let grew_w = new_w > old_w + 2;
    let grew_h = new_h > old_h + 2;
    let narrow_vertical_only = !grew_w && grew_h && (new_h - old_h) <= 180;

    let mut exposed_cells = 0usize;
    let mut exposed_opaque_sum = 0u64;
    let mut exposed_non_black_sum = 0u64;
    let mut exposed_samples_total = 0u64;
    let mut exposed_flat_count = 0usize;
    let mut exposed_dark_flat_count = 0usize;
    let mut exposed_edge_sum = 0u64;
    let mut exp_flat_bins: [([u8; 3], usize); 16] = [([0; 3], 0); 16];
    let mut exp_flat_bin_len = 0usize;

    let mut exp_min_bgr = [255u8; 3];
    let mut exp_max_bgr = [0u8; 3];
    let mut exp_color_sum = [0u64; 3];
    let mut exp_opaque_cells = 0usize;

    let mut unexposed_cells = 0usize;
    let mut unexposed_edge_sum = 0u64;

    let mut interior_cells = 0usize;
    let mut interior_edge_sum = 0u64;
    let mut quad_edges = [0u64; 4];
    let mut quad_counts = [0u64; 4];

    // Quantized interior color histogram (at most 144 interior tiles).
    let mut bg_bins: [([u8; 3], u32, [u64; 3]); 32] = [([0; 3], 0, [0; 3]); 32];
    let mut bg_bin_len = 0usize;

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

    for ty in 0..GRID_DIM {
        let cell_y_lo = (ty as f32) * nh / (GRID_DIM as f32);
        let cell_y_mid = ((ty as f32) + 0.5) * nh / (GRID_DIM as f32);
        for tx in 0..GRID_DIM {
            let cell_x_lo = (tx as f32) * nw / (GRID_DIM as f32);
            let cell_x_mid = ((tx as f32) + 0.5) * nw / (GRID_DIM as f32);
            let cell = cells[ty * GRID_DIM + tx];
            let bgra = cell.avg_bgra();
            let op = cell.opaque_count();
            let nb = cell.non_black_count();
            let edges = cell.edge_count();

            // FNV-1a structural fingerprint across all 256 cells
            let q = u64::from(bgra[0] >> 3)
                | (u64::from(bgra[1] >> 3) << 5)
                | (u64::from(bgra[2] >> 3) << 10)
                | (u64::from(u8::from(edges > 0)) << 15)
                | (u64::from(u8::from(op >= SUBGRID_SAMPLES_PER_CELL / 2)) << 16);
            hash ^= q;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);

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

            // Deep 2-cell chrome exclusion + 1-cell seam skip requires >= 33% growth
            // (at least ~5 grid columns/rows) so medium growths like +380 px divider resizes
            // never collapse to 0 exposed cells (`EmptyContentSize`).
            let dw = new_w.saturating_sub(old_w);
            let dh = new_h.saturating_sub(old_h);
            let large_growth_w = dw > 300 && dw.saturating_mul(3) >= new_w;
            let large_growth_h = dh > 300 && dh.saturating_mul(3) >= new_h;
            let moderate_growth = dw > 180 || dh > 180;
            let in_exposed = if grew_w || grew_h {
                let cell_w = nw / (GRID_DIM as f32);
                let cell_h = nh / (GRID_DIM as f32);
                // On large growths (> 300 px), exclude the 2-cell top/bottom/side chrome ring
                // (titlebar + VS Code tab bar + status bar) and the 1-cell resize seam so
                // chrome-first Electron/Chromium repaints cannot mask an empty client pane.
                let exp_w = if large_growth_w {
                    cell_x_lo >= ow + cell_w
                } else {
                    grew_w && (cell_x_mid >= ow || cell_x_lo >= ow)
                };
                let exp_h = if large_growth_h {
                    cell_y_lo >= oh + cell_h
                } else {
                    grew_h && (cell_y_mid >= oh || cell_y_lo >= oh)
                };
                let raw_exp = exp_w || exp_h;
                if large_growth_w || large_growth_h {
                    raw_exp && is_interior
                } else if moderate_growth {
                    raw_exp && in_client_interior
                } else {
                    raw_exp
                }
            } else {
                is_interior
            };

            if in_exposed {
                exposed_cells += 1;
                exposed_samples_total += u64::from(SUBGRID_SAMPLES_PER_CELL);
                exposed_opaque_sum += u64::from(op);
                exposed_non_black_sum += u64::from(nb);
                exposed_edge_sum += u64::from(edges);
                if cell.is_flat() {
                    exposed_flat_count += 1;
                    if op > 0 {
                        if is_dark_blank_bgr([bgra[0], bgra[1], bgra[2]]) {
                            exposed_dark_flat_count += 1;
                        }
                        let key = [bgra[0] >> 3, bgra[1] >> 3, bgra[2] >> 3];
                        if let Some(bin) = exp_flat_bins[..exp_flat_bin_len]
                            .iter_mut()
                            .find(|b| b.0 == key)
                        {
                            bin.1 += 1;
                        } else if exp_flat_bin_len < exp_flat_bins.len() {
                            exp_flat_bins[exp_flat_bin_len] = (key, 1);
                            exp_flat_bin_len += 1;
                        }
                    }
                }
                if op > 0 {
                    exp_opaque_cells += 1;
                    for ch in 0..3 {
                        exp_min_bgr[ch] = exp_min_bgr[ch].min(bgra[ch]);
                        exp_max_bgr[ch] = exp_max_bgr[ch].max(bgra[ch]);
                        exp_color_sum[ch] += u64::from(bgra[ch]);
                    }
                }
            } else if (1..GRID_DIM - 1).contains(&tx) && (1..GRID_DIM - 1).contains(&ty) {
                unexposed_cells += 1;
                unexposed_edge_sum += u64::from(edges);
            }
        }
    }

    let exposed_opaque_ratio = if exposed_samples_total > 0 {
        exposed_opaque_sum as f32 / exposed_samples_total as f32
    } else {
        0.0
    };
    let exposed_non_black_ratio = if exposed_samples_total > 0 {
        exposed_non_black_sum as f32 / exposed_samples_total as f32
    } else {
        0.0
    };
    let exposed_flat_ratio = if exposed_cells > 0 {
        exposed_flat_count as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let exposed_dark_flat_ratio = if exposed_cells > 0 {
        exposed_dark_flat_count as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let exposed_dominant_flat_count = exp_flat_bins[..exp_flat_bin_len]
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
        exposed_edge_sum as f32 / exposed_cells as f32
    } else {
        0.0
    };
    let unexposed_edge_density = if unexposed_cells > 0 {
        unexposed_edge_sum as f32 / unexposed_cells as f32
    } else {
        0.0
    };
    let interior_edge_density = if interior_cells > 0 {
        interior_edge_sum as f32 / interior_cells as f32
    } else {
        0.0
    };

    let exp_color_spread = if exp_opaque_cells > 0 {
        (exp_max_bgr[0] - exp_min_bgr[0])
            .max(exp_max_bgr[1] - exp_min_bgr[1])
            .max(exp_max_bgr[2] - exp_min_bgr[2])
    } else {
        0
    };
    let exposed_all_same_color = exp_opaque_cells > 0 && exp_color_spread <= 6;
    let exposed_color_bgr = if exp_opaque_cells > 0 {
        [
            (exp_color_sum[0] / exp_opaque_cells as u64) as u8,
            (exp_color_sum[1] / exp_opaque_cells as u64) as u8,
            (exp_color_sum[2] / exp_opaque_cells as u64) as u8,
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
        interior_edge_density,
        quadrant_edges,
        dominant_interior_bgra,
        content_hash: hash,
        narrow_vertical_only,
        large_horizontal_growth: new_w.saturating_sub(old_w) > 300,
        large_vertical_growth: new_h.saturating_sub(old_h) > 300,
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
        if self.resets >= 4 {
            return false;
        }
        let mut grew = false;
        if curr.exposed_flat_ratio <= self.min_exposed_flat_ratio - 0.05 {
            self.min_exposed_flat_ratio = curr.exposed_flat_ratio;
            grew = true;
        }
        if curr.exposed_edge_density >= self.exposed_edge_density + 0.25 {
            self.exposed_edge_density = curr.exposed_edge_density;
            grew = true;
        }
        if curr.interior_edge_density >= self.interior_edge_density + 0.25
            && curr.interior_edge_density >= self.interior_edge_density * 1.12
        {
            self.interior_edge_density = curr.interior_edge_density;
            grew = true;
        }
        for i in 0..4 {
            let p = self.quadrant_edges[i];
            let c = curr.quadrant_edges[i];
            if c >= p + 0.25 && c >= p * 1.12 {
                self.quadrant_edges[i] = c;
                grew = true;
            }
        }
        let differs = |a: [u8; 4], b: [u8; 4]| {
            a[0].abs_diff(b[0]) >= 10 || a[1].abs_diff(b[1]) >= 10 || a[2].abs_diff(b[2]) >= 10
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

    // 1. Alpha coverage check: unpainted DXGI/DirectComposition strips have alpha == 0.
    if !is_transparent_app && analysis.exposed_opaque_ratio < 0.75 {
        return FrameVerdict::Rejected(RejectReason::UnpaintedAlpha);
    }

    // 2. Pure black unpainted strip rejection.
    if analysis.exposed_non_black_ratio <= 0.01 {
        return FrameVerdict::Rejected(RejectReason::DarkBlankFill);
    }

    // 3. Flat dark Electron BrowserWindow backgroundColor fill (`#000000`..`#303030`).
    //    Uses both strict uniform-color check and outlier-proof `exposed_dark_flat_ratio`
    //    so 1-5 high-contrast scrollbar/toast/border cells cannot mask an 85%+ dark blank void.
    let dark_blank_uniform = analysis.exposed_all_same_color
        && analysis.exposed_flat_ratio >= 0.85
        && is_dark_blank_bgr(analysis.exposed_color_bgr);
    let dark_blank_dominant =
        analysis.exposed_cells >= 16 && analysis.exposed_dark_flat_ratio >= 0.85;
    if dark_blank_uniform || dark_blank_dominant {
        if analysis.narrow_vertical_only && analysis.interior_edge_density >= 0.5 {
            return FrameVerdict::Valid;
        }
        return FrameVerdict::Rejected(RejectReason::DarkBlankFill);
    }

    // 4. Flat gray / purple / arbitrary-color unpainted Chromium/Electron pane (Failure B & C):
    //    Outlier-proof dominant-flat check so a few scrollbar/header cells cannot hide an
    //    unpainted canvas while either the unexposed half or learned app baseline has structure.
    let ref_edge_density = baseline_edge_density.max(analysis.unexposed_edge_density);
    let app_is_structurally_rich = ref_edge_density >= 0.6;
    if analysis.exposed_cells >= 24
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
    if analysis.exposed_cells >= 24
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
                    || (right_avg <= left_max * 0.15 && right_avg <= 0.45)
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

/// Learned per-application repaint characteristics used for adaptive timing.
#[derive(Clone, Copy, Debug)]
pub struct AppRepaintStats {
    pub ewma_repaint_ms: f64,
    pub max_observed_ms: f64,
    pub baseline_edge_density: f32,
    pub transient_count: u32,
    pub blank_pane_count: u32,
    pub samples: u32,
    pub is_transparent: bool,
}

impl Default for AppRepaintStats {
    fn default() -> Self {
        Self {
            ewma_repaint_ms: 85.0,
            max_observed_ms: 85.0,
            baseline_edge_density: 0.0,
            transient_count: 0,
            blank_pane_count: 0,
            samples: 0,
            is_transparent: false,
        }
    }
}

/// Adaptive per-process repaint profiler so fast apps release quickly while slow
/// Electron/Chromium apps receive targeted protection against delayed narrow/blank frames.
#[derive(Default)]
pub struct AppRepaintProfiler {
    by_pid: HashMap<u32, AppRepaintStats>,
}

impl AppRepaintProfiler {
    pub fn stats(&self, pid: u32) -> AppRepaintStats {
        self.by_pid.get(&pid).copied().unwrap_or_default()
    }

    pub fn record_settled_frame(
        &mut self,
        pid: u32,
        repaint_ms: f64,
        interior_edge_density: f32,
        saw_transient: bool,
        saw_blank_pane: bool,
    ) {
        let entry = self.by_pid.entry(pid).or_default();
        let clamped_ms = repaint_ms.clamp(8.0, 900.0);
        if entry.samples == 0 {
            entry.ewma_repaint_ms = clamped_ms;
            entry.max_observed_ms = clamped_ms;
            entry.baseline_edge_density = interior_edge_density;
        } else {
            entry.ewma_repaint_ms = entry.ewma_repaint_ms * 0.7 + clamped_ms * 0.3;
            entry.max_observed_ms = entry.max_observed_ms.max(clamped_ms);
            if interior_edge_density > 0.0 {
                entry.baseline_edge_density =
                    entry.baseline_edge_density * 0.7 + interior_edge_density * 0.3;
            }
        }
        entry.samples = entry.samples.saturating_add(1);
        if saw_transient {
            entry.transient_count = entry.transient_count.saturating_add(1);
        }
        if saw_blank_pane {
            entry.blank_pane_count = entry.blank_pane_count.saturating_add(1);
        }
    }

    pub fn remove_pid(&mut self, pid: u32) {
        self.by_pid.remove(&pid);
    }

    /// Computes the adaptive reversal stale-frame guard (in 100 ns QPC ticks) for `pid`.
    ///
    /// - When a transient narrow/blank resize ALREADY flushed (`saw_transient`),
    ///   only a short 32 ms post-transient confirmation dwell is required.
    /// - When a fresh structural hash delta proves the app repainted a new layout
    ///   (`content_changed`), responsive apps confirm in 65 ms and slow/Electron apps
    ///   confirm in 95 ms.
    /// - When NO transient and NO structural change have been observed yet, protects
    ///   adaptively based on the app's learned EWMA & transient history instead of
    ///   forcing a flat 520 ms wait onto fast native windows.
    pub fn reversal_guard_100ns(
        &self,
        pid: u32,
        adaptive_enabled: bool,
        saw_transient: bool,
        content_changed: bool,
    ) -> i64 {
        if saw_transient {
            return 32 * 10_000;
        }
        if !adaptive_enabled {
            return 65 * 10_000;
        }
        let st = self.stats(pid);
        let is_slow_or_flaky =
            st.transient_count > 0 || st.blank_pane_count > 0 || st.ewma_repaint_ms >= 130.0;
        if is_slow_or_flaky {
            // Do NOT let a live cursor/timer `content_hash` change short-circuit a proven
            // flaky Electron/Chromium app before its queued pre-reversal resize flushes.
            let ms = (st.ewma_repaint_ms * 1.45).clamp(320.0, 520.0) as i64;
            return ms * 10_000;
        }
        if content_changed {
            return 55 * 10_000;
        }
        if st.samples >= 2 && st.ewma_repaint_ms <= 75.0 {
            // Verified responsive app: confirm rapidly without unnecessary stall.
            75 * 10_000
        } else {
            // Unknown first-time app on a rapid reversal: moderate guard.
            240 * 10_000
        }
    }

    /// Returns `true` for apps observed to paint asynchronously in multiple stages
    /// (typically Electron/Chromium apps that emit blank panes or > 130 ms repaints).
    pub fn is_multi_stage_app(&self, pid: u32) -> bool {
        let st = self.stats(pid);
        st.transient_count > 0 || st.blank_pane_count > 0 || st.ewma_repaint_ms >= 130.0
    }

    /// Computes temporal stability dwell (100 ns QPC ticks) and minimum post-submit wait
    /// after an uncloaked resize or mixed-DPI change so multi-stage Electron/Chromium apps
    /// finish painting all secondary panes and `WM_DPICHANGED` re-layouts before handoff,
    /// while fast same-DPI native apps pay zero extra wait.
    pub fn stability_window_100ns(
        &self,
        pid: u32,
        saw_blank: bool,
        was_uncloaked_resize: bool,
        dpi_changed: bool,
        saw_reflow_delta: bool,
    ) -> (i64, i64) {
        let st = self.stats(pid);
        let dwell_ms: i64 = if saw_reflow_delta {
            75
        } else if saw_blank || dpi_changed || (was_uncloaked_resize && self.is_multi_stage_app(pid))
        {
            115
        } else {
            75
        };
        let min_elapsed_ms: i64 = if dpi_changed && !saw_reflow_delta {
            // Wait past the 320 ms monitor transfer slide for WM_DPICHANGED to finish
            // rendering native-DPI UI (instead of accepting the 1.4x DWM-upscaled first frame).
            let learned = if st.samples > 0 {
                st.ewma_repaint_ms * 1.1
            } else {
                380.0
            };
            learned.clamp(350.0, 500.0) as i64
        } else if was_uncloaked_resize && !saw_reflow_delta && self.is_multi_stage_app(pid) {
            (st.ewma_repaint_ms * 0.95).clamp(240.0, 380.0) as i64
        } else {
            0
        };
        (dwell_ms * 10_000, min_elapsed_ms * 10_000)
    }

    /// Computes how long a `SuspectFlat` frame must stay quiescent (no new frame arriving)
    /// before being accepted as a legitimate minimal/blank pane rather than an unpainted buffer.
    pub fn flat_pane_quiescence_100ns(&self, pid: u32) -> i64 {
        let st = self.stats(pid);
        if st.blank_pane_count > 0 || st.ewma_repaint_ms >= 150.0 {
            160 * 10_000
        } else {
            95 * 10_000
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
        let st = self.stats(pid);
        let learned_ms = (st.max_observed_ms * 1.25).clamp(120.0, 620.0) as u64;
        let adaptive = learned_ms * NS_PER_MS;
        if is_reversed {
            base_extra_ns.max(adaptive).min(620 * NS_PER_MS)
        } else if st.samples >= 2 && st.ewma_repaint_ms <= 75.0 && st.blank_pane_count == 0 {
            base_extra_ns.min(220 * NS_PER_MS)
        } else {
            base_extra_ns.max(adaptive).min(560 * NS_PER_MS)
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
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{HRESULT, PCSTR, w};

    use super::{GRID_CELLS, GRID_DIM, TileCell};
    use crate::render::d3d11::D3d11Context;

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
    uint MarginPx;
    uint Pad;
};

[numthreads(16, 16, 1)]
void CSMain(uint3 tid : SV_DispatchThreadID) {
    uint tx = tid.x;
    uint ty = tid.y;
    if (tx >= 16 || ty >= 16) return;

    uint x0 = (tx * ValidW) / 16;
    uint x1 = ((tx + 1) * ValidW) / 16;
    uint y0 = (ty * ValidH) / 16;
    uint y1 = ((ty + 1) * ValidH) / 16;

    uint maxX = (ValidW > 0) ? (ValidW - 1) : 0;
    uint maxY = (ValidH > 0) ? (ValidH - 1) : 0;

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

    [unroll]
    for (uint sy = 0; sy < 6; ++sy) {
        uint py = y0 + ((y1 > y0) ? ((sy * 2 + 1) * (y1 - y0)) / 12 : 0);
        py = clamp(py, min(MarginPx, maxY), (maxY > MarginPx) ? (maxY - MarginPx) : maxY);
        uint prevR = 0, prevG = 0, prevB = 0;
        [unroll]
        for (uint sx = 0; sx < 6; ++sx) {
            uint px = x0 + ((x1 > x0) ? ((sx * 2 + 1) * (x1 - x0)) / 12 : 0);
            px = clamp(px, min(MarginPx, maxX), (maxX > MarginPx) ? (maxX - MarginPx) : maxX);

            float4 c = SrcTex.Load(int3(px, py, 0));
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
    OutCells[ty * 16 + tx] = res;
}
"#;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct GridParams {
        valid_w: u32,
        valid_h: u32,
        margin_px: u32,
        pad: u32,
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
                let module = unsafe { LoadLibraryW(w!("d3dcompiler_47.dll")) }.ok()?;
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
                if hr.is_err() {
                    if let Some(blob) = errs {
                        let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
                        let len = unsafe { blob.GetBufferSize() };
                        let msg = String::from_utf8_lossy(unsafe {
                            std::slice::from_raw_parts(ptr, len)
                        });
                        eprintln!("MotionWM compute shader compile failed: {msg}");
                    }
                    return None;
                }
                let blob = code?;
                let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
                let len = unsafe { blob.GetBufferSize() };
                if ptr.is_null() || len == 0 {
                    return None;
                }
                Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
            })
            .as_deref()
    }

    /// Double-buffered asynchronous D3D11 compute-shader grid analyzer.
    ///
    /// Falls back cleanly to a compact batched staging readback if the system lacks
    /// `d3dcompiler_47.dll` or if an incoming WGC texture lacks `D3D11_BIND_SHADER_RESOURCE`.
    pub struct GpuGridValidator {
        d3d11: D3d11Context,
        shader: Option<ID3D11ComputeShader>,
        cbuffer: Option<ID3D11Buffer>,
        uav_buf: Option<ID3D11Buffer>,
        uav: Option<ID3D11UnorderedAccessView>,
        staging_ring: Vec<ID3D11Buffer>,
        /// Fallback 16x16 staging texture when a texture cannot be bound as SRV.
        fallback_staging: Option<ID3D11Texture2D>,
        ring_cursor: usize,
    }

    /// Pending non-blocking readback ticket from [`GpuGridValidator::dispatch`].
    #[derive(Copy, Clone, Debug)]
    pub struct PendingGridTicket {
        pub slot: usize,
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
                staging_ring: Vec::with_capacity(2),
                fallback_staging: None,
                ring_cursor: 0,
            };
            validator.init_compute();
            validator.init_fallback_staging();
            validator
        }

        pub fn uses_compute_shader(&self) -> bool {
            self.shader.is_some()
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
            let total_bytes = stride * GRID_CELLS as u32;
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
                        NumElements: GRID_CELLS as u32,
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

            let stg_desc = D3D11_BUFFER_DESC {
                ByteWidth: total_bytes,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut ring = Vec::with_capacity(2);
            for _ in 0..2 {
                let mut buf = None;
                if unsafe { dev.CreateBuffer(&stg_desc, None, Some(&mut buf)) }.is_err() {
                    return;
                }
                if let Some(b) = buf {
                    ring.push(b);
                }
            }
            if ring.len() != 2 {
                return;
            }

            self.shader = Some(cs);
            self.cbuffer = cb;
            self.uav_buf = Some(uav_buf);
            self.uav = uav;
            self.staging_ring = ring;
        }

        fn init_fallback_staging(&mut self) {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: (GRID_DIM * 2) as u32,
                Height: (GRID_DIM * 2) as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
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
            if unsafe {
                self.d3d11
                    .device()
                    .CreateTexture2D(&desc, None, Some(&mut tex))
            }
            .is_ok()
            {
                self.fallback_staging = tex;
            }
        }

        /// Submits GPU compute analysis (non-blocking) for `texture` and returns a ticket
        /// whose result can be polled with [`Self::try_read_grid`].
        pub fn dispatch(
            &mut self,
            texture: &ID3D11Texture2D,
            valid_w: u32,
            valid_h: u32,
        ) -> Option<PendingGridTicket> {
            if valid_w == 0 || valid_h == 0 {
                return None;
            }
            let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut tex_desc) };
            let can_bind_srv = (tex_desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0;

            if can_bind_srv
                && let (Some(cs), Some(cb), Some(uav_buf), Some(uav)) =
                    (&self.shader, &self.cbuffer, &self.uav_buf, &self.uav)
            {
                let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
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
                    let slot = self.ring_cursor % self.staging_ring.len();
                    self.ring_cursor = self.ring_cursor.wrapping_add(1);
                    let params = GridParams {
                        valid_w: valid_w.min(tex_desc.Width),
                        valid_h: valid_h.min(tex_desc.Height),
                        margin_px: 4,
                        pad: 0,
                    };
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
                        }
                        ctx.CSSetShader(cs, None);
                        ctx.CSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
                        ctx.CSSetShaderResources(0, Some(&[Some(srv)]));
                        ctx.CSSetUnorderedAccessViews(0, 1, Some(&Some(uav.clone())), None);
                        ctx.Dispatch(1, 1, 1);
                        // Unbind immediately so WGC / DComp never sees lingering SRV hazard.
                        ctx.CSSetShaderResources(0, Some(&[None]));
                        ctx.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
                        ctx.CopyResource(&self.staging_ring[slot], uav_buf);
                    }
                    return Some(PendingGridTicket {
                        slot,
                        is_compute: true,
                    });
                }
            }

            // Fallback: copy a 32x32 subsampled grid (2x2 samples per 16x16 cell).
            let staging = self.fallback_staging.as_ref()?;
            let vw = valid_w.min(tex_desc.Width);
            let vh = valid_h.min(tex_desc.Height);
            let max_x = vw.saturating_sub(1);
            let max_y = vh.saturating_sub(1);
            let _guard = self.d3d11.lock_context();
            let ctx = self.d3d11.immediate_context();
            for sy in 0..(GRID_DIM * 2) {
                let y = (((sy as u64) * 2 + 1) * u64::from(vh) / (GRID_DIM as u64 * 4)) as u32;
                let y = y.min(max_y);
                for sx in 0..(GRID_DIM * 2) {
                    let x = (((sx as u64) * 2 + 1) * u64::from(vw) / (GRID_DIM as u64 * 4)) as u32;
                    let x = x.min(max_x);
                    let src_box = D3D11_BOX {
                        left: x,
                        top: y,
                        front: 0,
                        right: x + 1,
                        bottom: y + 1,
                        back: 1,
                    };
                    unsafe {
                        ctx.CopySubresourceRegion(
                            staging,
                            0,
                            sx as u32,
                            sy as u32,
                            0,
                            texture,
                            0,
                            Some(&src_box),
                        );
                    }
                }
            }
            Some(PendingGridTicket {
                slot: 0,
                is_compute: false,
            })
        }

        /// Attempts to read back the 16x16 grid for `ticket`.
        ///
        /// When `non_blocking` is true, uses `D3D11_MAP_FLAG_DO_NOT_WAIT` so the GPU
        /// pipeline is never stalled; returns `Ok(None)` if the GPU is still busy.
        #[allow(clippy::result_unit_err)]
        pub fn try_read_grid(
            &self,
            ticket: PendingGridTicket,
            non_blocking: bool,
            out: &mut [TileCell; GRID_CELLS],
        ) -> Result<bool, ()> {
            let flags = if non_blocking {
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
            } else {
                0
            };
            let _guard = self.d3d11.lock_context();
            let ctx = self.d3d11.immediate_context();
            if ticket.is_compute {
                let buf = self.staging_ring.get(ticket.slot).ok_or(())?;
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                match unsafe { ctx.Map(buf, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
                    Ok(()) => {
                        let slice = unsafe {
                            std::slice::from_raw_parts(mapped.pData.cast::<TileCell>(), GRID_CELLS)
                        };
                        out.copy_from_slice(slice);
                        unsafe { ctx.Unmap(buf, 0) };
                        Ok(true)
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                    Err(_) => Err(()),
                }
            } else {
                let staging = self.fallback_staging.as_ref().ok_or(())?;
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                match unsafe { ctx.Map(staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
                    Ok(()) => {
                        let base = mapped.pData.cast::<u8>();
                        let pitch = mapped.RowPitch as usize;
                        for ty in 0..GRID_DIM {
                            for tx in 0..GRID_DIM {
                                let mut px = [[0u8; 4]; 4];
                                for dy in 0..2 {
                                    let row = unsafe { base.add((ty * 2 + dy) * pitch) };
                                    for dx in 0..2 {
                                        let ptr = unsafe { row.add((tx * 2 + dx) * 4) };
                                        px[dy * 2 + dx] = unsafe {
                                            [*ptr, *ptr.add(1), *ptr.add(2), *ptr.add(3)]
                                        };
                                    }
                                }
                                out[ty * GRID_DIM + tx] = summarize_2x2_to_cell(px);
                            }
                        }
                        unsafe { ctx.Unmap(staging, 0) };
                        Ok(true)
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                    Err(_) => Err(()),
                }
            }
        }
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
    fn adaptive_profiler_gives_fast_apps_short_guards_and_protects_slow_electron_apps() {
        let mut profiler = AppRepaintProfiler::default();
        // Fast native app: 28 ms repaint, zero transients
        profiler.record_settled_frame(100, 28.0, 5.0, false, false);
        profiler.record_settled_frame(100, 32.0, 5.2, false, false);
        // Slow Electron app: 340 ms repaint, observed transient narrow frame
        profiler.record_settled_frame(200, 340.0, 6.0, true, true);

        let fast_guard = profiler.reversal_guard_100ns(100, true, false, false);
        let slow_guard = profiler.reversal_guard_100ns(200, true, false, false);
        assert!(fast_guard <= 80 * 10_000, "fast_guard={fast_guard}");
        assert!(slow_guard >= 350 * 10_000, "slow_guard={slow_guard}");
        // Once a transient already flushed, even the slow app releases in 32 ms
        assert_eq!(
            profiler.reversal_guard_100ns(200, true, true, true),
            32 * 10_000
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
    }
}

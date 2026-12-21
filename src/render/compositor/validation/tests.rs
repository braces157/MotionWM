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
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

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
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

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
        let spotify_hole = create_test_bgra_texture(&d3d, 992, 256, !disable_compute, |x, y| {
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
fn profiler_isolates_transition_categories_decays_instability_and_learns_post_handoff_failures() {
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
    let dpi_extra =
        p.category_adaptive_extra_ns(501, TransitionCategory::MonitorDpiTransfer, 180 * 1_000_000);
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
    grid[GRID_CELLS - 1] = TileCell::from_stats(36, 36, 0, 0, [116, 130, 102, 255], 102, 130, 0);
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
            grid[gy * GRID_DIM + gx] = TileCell::from_stats(36, 36, 0, 2, sidebar_bg, 32, 38, 4);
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
    let split = prof.flat_pane_quiescence_for_category_100ns(777, TransitionCategory::SplitToFull);
    let mixed_dpi =
        prof.flat_pane_quiescence_for_category_100ns(777, TransitionCategory::MonitorDpiTransfer);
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
    let (native_dpi_dwell, _) = prof.stability_window_100ns(101, true, true, false, true, false);
    assert_eq!(native_dwell, 24 * 10_000);
    assert_eq!(electron_dwell, 80 * 10_000);
    assert_eq!(native_dpi_dwell, 115 * 10_000);
}

use super::*;
use crate::config::{Easing, MotionConfig, MotionSection};
use crate::timeline::{FrameStatus, Pose, TrackTarget, TransitionKind};

#[test]
fn divider_border_uses_native_pixels_relative_to_the_source_frame() {
    let frame = Rect::new(-1000, 20, 480, 900);
    let wider = Rect::new(-1000, 20, 500, 900);
    let shorter = Rect::new(-1000, 20, 480, 850);
    assert_eq!(
        divider_border_crop(frame, wider, 1),
        Some((ResizeAxis::Width, Rect::new(479, 0, 1, 900)))
    );
    assert_eq!(
        divider_border_crop(frame, shorter, 2),
        Some((ResizeAxis::Height, Rect::new(0, 898, 480, 2)))
    );
    assert_eq!(divider_border_crop(frame, frame, 2), None);
    assert_eq!(divider_border_crop(frame, wider, 0), None);
}

#[test]
fn two_equal_tiles_slide_together_without_uncovering_the_desktop() {
    let left = Rect::new(119, 32, 1354, 1736);
    let right = Rect::new(1494, 32, 1354, 1736);
    let top = Rect::new(119, 32, 2729, 858);
    let bottom = Rect::new(119, 911, 2729, 857);
    for (from, to) in [(left, right), (right, left), (top, bottom), (bottom, top)] {
        let track = |id, start, end| TrackTarget {
            window: WindowId(id),
            start: Pose::opaque(start),
            end: Pose::opaque(end),
            native_scale: false,
        };
        let focus = track(1, from, to);
        let neighbor = track(2, to, from);
        let (outgoing, incoming) = swap_neighbors(neighbor, focus).unwrap();
        assert!(outgoing.max_boundary_delta(to) <= 1);
        let dx = to.x - from.x;
        let dy = to.y - from.y;
        assert_eq!(Pose::opaque(incoming).shifted(dx, dy).rect, from);
        for step in 0..=100 {
            let x = dx * step / 100;
            let y = dy * step / 100;
            let mut spans = [incoming, from, outgoing].map(|r| {
                if dx == 0 {
                    (r.y + y, r.bottom() + y)
                } else {
                    (r.x + x, r.right() + x)
                }
            });
            spans.sort_unstable();
            assert!(
                spans
                    .windows(2)
                    .all(|p| (20..=22).contains(&(p[1].0 - p[0].1)))
            );
        }
    }
}

#[test]
fn column_to_row_keeps_coverage_through_late_repaints() {
    let end = 310_000_000;
    let mut hold = PostSlideHold::reflow(0, end, TileMotion::Resize, false, false);
    assert_eq!(hold.probe_window(), Some((0, end + REPAINT_LIMIT_NS)));
    for now in [270_000_000, 302_000_000, end] {
        assert_eq!(hold.poll(now), None);
        assert!(hold.is_active());
    }
    assert_eq!(hold.mark_ready(325_000_000, None), None);
    hold.poll(325_000_000 + ENTER_HANDOFF_FADE_NS - 1);
    assert!(hold.is_active());
    hold.poll(325_000_000 + ENTER_HANDOFF_FADE_NS);
    assert!(!hold.is_active());
    let mut missed = PostSlideHold::reflow(0, end, TileMotion::Resize, false, false);
    missed.poll(end + REPAINT_LIMIT_NS);
    assert!(!missed.is_active());

    // Large reflow (Rows -> Columns at 330 ms or Split -> Empty Workspace at 180 ms)
    // keeps coverage through ~503 ms Electron repaints while releasing promptly when ready.
    let mut split_to_empty = PostSlideHold::reflow(0, 180_000_000, TileMotion::Resize, false, true);
    assert_eq!(
        split_to_empty.probe_window(),
        Some((0, LARGE_REFLOW_MIN_BUDGET_NS))
    );
    split_to_empty.poll(415_000_000);
    assert!(split_to_empty.is_active());
    assert_eq!(
        split_to_empty.mark_ready(416_000_000, Some(414_000_000)),
        None
    );
    split_to_empty.poll(416_000_000 + ENTER_HANDOFF_FADE_NS);
    assert!(!split_to_empty.is_active());
}

#[test]
fn cold_transfer_covers_both_windows_until_their_first_paint() {
    let end = 320_000_000;
    for motion in [TileMotion::Enter, TileMotion::Resize] {
        let mut hold = PostSlideHold::reflow(0, end, motion, true, true);
        let first = if motion == TileMotion::Enter {
            COLD_ENTER_MIN_HOLD_NS
        } else {
            0
        };
        assert_eq!(
            hold.probe_window(),
            Some((first, end + ENTER_SETTLE_MAX_EXTRA_NS))
        );
        hold.poll(451_000_000);
        assert!(hold.is_active());
        assert_eq!(hold.mark_ready(452_000_000, None), None);
        hold.poll(452_000_000 + ENTER_HANDOFF_FADE_NS);
        assert!(!hold.is_active());
    }
}

#[test]
fn divider_waits_for_the_last_repaint_without_extending_motion() {
    let end = 95_000_000;
    let hz120 = monitor_frame_period_ns(Some(120));
    let mut painted = PostSlideHold::resize(end, hz120);
    assert_eq!(painted.probe_window(), Some((0, end + REPAINT_LIMIT_NS)));
    // Early capture at 40 ms releases right at motion end (95 ms) with zero stall.
    assert_eq!(painted.mark_ready(45_000_000, Some(40_000_000)), None);
    painted.poll(end - 1);
    assert!(painted.is_active());
    painted.poll(end);
    assert!(!painted.is_active());

    // Late capture at end-1 ms adds one 120 Hz refresh period (~8.3 ms), not 17 ms.
    let mut fast = PostSlideHold::resize(end, hz120);
    assert_eq!(fast.mark_ready(end - 1, Some(end - 1)), None);
    fast.poll(end);
    assert!(fast.is_active());
    fast.poll(end + hz120);
    assert!(!fast.is_active());

    let mut slow = PostSlideHold::resize(end, hz120);
    assert!(slow.is_active());
    assert!(slow.probe_window().unwrap().1 > end);
    slow.poll(end);
    assert!(slow.is_active());
    assert_eq!(slow.mark_ready(140_000_000, Some(138_000_000)), None);
    slow.poll(140_000_000);
    assert!(slow.is_active());
    slow.poll(138_000_000 + hz120);
    assert!(!slow.is_active());

    let mut hung = PostSlideHold::resize(end, hz120);
    assert_eq!(hung.mark_ready(end + REPAINT_LIMIT_NS - 1, None), None);
    hung.poll(end + REPAINT_LIMIT_NS);
    assert!(!hung.is_active());
}

#[test]
fn handoff_policy_mapping_and_dynamic_ramp_complete_inside_move() {
    assert_eq!(ResizeKind::Live.handoff_policy(), HandoffPolicy::Grow);
    assert_eq!(ResizeKind::Reshape.handoff_policy(), HandoffPolicy::Reshape);
    assert_eq!(ResizeKind::Shrink.handoff_policy(), HandoffPolicy::Shrink);

    for ms in [1, 50, 105, 240, 310, 520, 2000] {
        let duration_ns = ms * 1_000_000;
        for kind in [ResizeKind::Live, ResizeKind::Shrink, ResizeKind::Reshape] {
            let mut state = HandoffState::new(0, duration_ns, kind.handoff_policy());
            assert!(state.is_waiting());
            assert_eq!(state.opacity(0), 1.0);
            // Force timeout fallback and verify linear ramp (or clean cut) finishes by duration_ns.
            let (fade_start, fade_ns) = state
                .poll_transition(duration_ns)
                .expect("handoff transitions on or before duration end");
            if fade_ns == 0 {
                assert_eq!(state, HandoffState::Live);
                assert_eq!(state.opacity(fade_start), 0.0);
            } else {
                let fade_s = fade_ns as f64 / 1e9;
                let slope = (-1.0 / fade_s) as f32;
                for step in 0..=20 {
                    let elapsed_ns = fade_ns * step / 20;
                    let expected = (1.0 + slope * (elapsed_ns as f64 / 1e9) as f32).clamp(0.0, 1.0);
                    assert!((state.opacity(fade_start + elapsed_ns) - expected).abs() < 1e-4);
                }
                assert_eq!(state.opacity(fade_start + fade_ns), 0.0);
            }
        }
    }
}

#[test]
fn pixel_wait_uses_one_refresh_for_fresh_growth_and_reshape_and_zero_for_shrink_or_cached() {
    let small = Rect::new(1494, 32, 1354, 1736);
    let large = Rect::new(119, 32, 2729, 1736);
    let column = Rect::new(1953, 32, 895, 1736);
    let row = Rect::new(119, 32, 2729, 858);

    // Fresh growth captures a frozen still behind live and waits one refresh for pixels.
    assert!(should_capture_still(
        false,
        TileMotion::Resize,
        small,
        large,
        false
    ));
    assert!(tile_waits_for_pixels(
        TileMotion::Resize,
        small,
        large,
        false
    ));

    // Cached reversal (`still_covers_end == true`) has zero pixel wait.
    assert!(!tile_waits_for_pixels(
        TileMotion::Resize,
        small,
        large,
        true
    ));

    // Pure shrink has zero pixel wait.
    assert!(should_capture_still(
        false,
        TileMotion::Resize,
        large,
        small,
        false
    ));
    assert!(!tile_waits_for_pixels(
        TileMotion::Resize,
        large,
        small,
        false
    ));

    // Reshape in both directions waits one refresh for the growing axis to paint.
    assert!(tile_waits_for_pixels(
        TileMotion::Resize,
        column,
        row,
        false
    ));
    assert!(tile_waits_for_pixels(
        TileMotion::Resize,
        row,
        column,
        false
    ));

    // Cold cross-monitor entering tile captures a frozen still (for edge-clamped
    // gating until WM_DPICHANGED finishes) and waits one refresh; cached Enter
    // (`still_covers_end == true`) skips capture and has zero pixel wait.
    assert!(should_capture_still(
        false,
        TileMotion::Enter,
        small,
        large,
        false
    ));
    assert!(!should_capture_still(
        false,
        TileMotion::Enter,
        small,
        large,
        true
    ));
    assert!(tile_waits_for_pixels(
        TileMotion::Enter,
        small,
        large,
        false
    ));
    assert!(!tile_waits_for_pixels(
        TileMotion::Enter,
        small,
        large,
        true
    ));

    // Leaving tile captures frozen still and never waits for pixels.
    assert!(should_capture_still(
        false,
        TileMotion::Leave,
        small,
        large,
        false
    ));
    assert!(!tile_waits_for_pixels(
        TileMotion::Leave,
        small,
        large,
        false
    ));

    // Opening pop-in skips frozen still.
    assert!(!should_capture_still(
        true,
        TileMotion::Resize,
        small,
        large,
        false
    ));

    // Pure translation (<=2px size delta) skips frozen still and does not wait for pixels.
    let translated = Rect::new(119, 32, 1354, 1736);
    assert!(!should_capture_still(
        false,
        TileMotion::Resize,
        small,
        translated,
        false
    ));
    assert!(!tile_waits_for_pixels(
        TileMotion::Resize,
        small,
        translated,
        false
    ));
}

#[test]
fn popin_scale_maps_inset_pose_to_native_size_without_clipping() {
    let end = Rect::new(119, 32, 1354, 1736);
    let start = Pose::enter_popin(end);
    assert_eq!(start.alpha, 0);
    let (sx0, sy0) = popin_scale_factors(start.rect, end);
    assert!((sx0 - 0.87).abs() < 0.01);
    assert!((sy0 - 0.87).abs() < 0.01);
    assert!(((end.width as f32 * sx0) - start.rect.width as f32).abs() < 0.01);
    assert!(((end.height as f32 * sy0) - start.rect.height as f32).abs() < 0.01);
    assert_eq!(popin_scale_factors(end, end), (1.0, 1.0));
}

#[test]
fn interrupted_transfer_protects_delayed_paint_without_penalizing_ready_frames() {
    let initial = PostSlideHold::new(0, 320_000_000);
    let mut slow = initial.interrupted_transfer();
    assert_eq!(slow.poll(650_000_000), None);
    assert!(slow.is_active());
    assert!(slow.mark_ready(660_000_000, Some(656_000_000)).is_some());
    slow.poll(700_000_000);
    assert!(!slow.is_active());
    let mut normal = initial;
    let mut fast = initial.interrupted_transfer();
    assert_eq!(
        fast.mark_ready(225_000_000, Some(220_000_000)),
        normal.mark_ready(225_000_000, Some(220_000_000))
    );
    let mut hung = initial.interrupted_transfer();
    let cap = 320_000_000 + REVERSAL_SETTLE_MAX_EXTRA_NS;
    assert!(hung.poll(cap).is_some());
    hung.poll(cap + ENTER_HANDOFF_FADE_NS);
    assert!(!hung.is_active());
}

#[test]
fn reversed_neighbor_probes_concurrently_and_covers_delayed_electron_narrow_paint() {
    let hz120 = monitor_frame_period_ns(Some(120));
    let mut hold = PostSlideHold::new(0, 320_000_000);
    hold.protect_reversed_growth(0, hz120);
    let mut hold = hold.interrupted_transfer();
    let expected_cap = 320_000_000 + REVERSAL_SETTLE_MAX_EXTRA_NS;
    assert_eq!(hold.probe_window(), Some((0, expected_cap)));
    let mut timed_out = hold;
    assert_eq!(timed_out.poll(expected_cap), None);
    assert!(!timed_out.is_active());
    // Ready frame after delayed Electron paint at 640 ms releases promptly after 16 ms grace.
    assert_eq!(hold.mark_ready(642_000_000, Some(640_000_000)), None);
    hold.poll(655_000_000);
    assert!(hold.is_active());
    assert_eq!(hold.poll(656_000_000), None);
    assert!(!hold.is_active());
}

#[test]
fn cached_neighbor_covers_a_late_dark_band_after_transfer() {
    let half = Rect::new(1494, 32, 1354, 1736);
    let full = Rect::new(119, 32, 2729, 1736);
    assert!(hold_cached_image(TileMotion::Resize, true, half, full));
    assert!(!hold_cached_image(TileMotion::Resize, true, full, half));
    assert!(!hold_cached_image(TileMotion::Resize, true, half, half));
    assert!(hold_cached_image(TileMotion::Enter, true, half, half));
    let mut hold = PostSlideHold::new(0, 320_000_000);
    for t in [320, 460, 500, 520] {
        assert_eq!(hold.poll(t * 1_000_000), None);
        assert!(hold.is_active());
    }
    assert_eq!(
        hold.mark_ready(530_000_000, Some(528_000_000)),
        Some((544_000_000, ENTER_HANDOFF_FADE_NS))
    );
    hold.poll(544_000_000 + ENTER_HANDOFF_FADE_NS - 1);
    assert!(hold.is_active());
    hold.poll(544_000_000 + ENTER_HANDOFF_FADE_NS);
    assert!(!hold.is_active());
}

#[test]
fn returning_window_needs_the_entire_expanded_neighbor_until_it_shrinks() {
    let narrow = Rect::new(1494, 32, 1354, 1736);
    let wide = Rect::new(119, 32, 2729, 1736);
    let shrink = ResizeKind::between(wide, narrow, TileMotion::Resize);
    // After a cold expansion the only cached image is still half width.
    assert!(!shrink.reuse(narrow, wide, narrow, false));
    assert!(shrink.reuse(wide, wide, narrow, false));
    let grow = ResizeKind::between(narrow, wide, TileMotion::Resize);
    assert!(grow.reuse(wide, narrow, wide, false));
    let row = Rect::new(119, 32, 2729, 858);
    let reshape = ResizeKind::between(row, narrow, TileMotion::Resize);
    assert!(!reshape.reuse(narrow, row, narrow, false));
    assert!(reshape.reuse(row, row, narrow, false));
}

#[test]
fn growth_uses_live_pixels_and_only_reuses_a_matching_reversal() {
    let end = Rect::new(119, 32, 2729, 1736);
    for old in [
        Rect::new(1494, 32, 1354, 1736),
        Rect::new(119, 32, 2729, 858),
        Rect::new(119, 32, 895, 858),
    ] {
        let kind = ResizeKind::between(old, end, TileMotion::Resize);
        assert_eq!(kind, ResizeKind::Live);
        assert!(!kind.reuse(old, old, end, false));
        assert!(kind.reuse(end, old, end, false));
        assert!(!kind.reuse(end, old, end, true));
    }
}

#[test]
fn no_tile_enlarges_content_on_grow_shrink_or_reshape() {
    let column = Rect::new(1953, 32, 896, 1736);
    let row = Rect::new(119, 32, 2729, 858);

    // Column -> Row (Win + Up): width grows, height shrinks -> only bottom edge inset by 2 px.
    assert_eq!(
        ResizeKind::between(column, row, TileMotion::Resize),
        ResizeKind::Reshape
    );
    assert_eq!(
        ResizeKind::between(column, row, TileMotion::Enter),
        ResizeKind::Live
    );
    assert_eq!(
        reshape_live_clip_inset(column, row),
        (row.width, row.height - RESHAPE_BORDER_INSET_PX)
    );
    let (hold_s, dur_s, slope) =
        reshape_edge_restore_ramp(300_000_000, row.height - 2, row.height).unwrap();
    assert!((hold_s - 0.27).abs() < 1e-9);
    assert!((dur_s - 0.30).abs() < 1e-9);
    assert!(
        ((row.height - 2) as f64 + f64::from(slope) * (dur_s - hold_s) - row.height as f64).abs()
            < 1e-3
    );

    // Row -> Column: width shrinks, height grows -> only right edge inset by 2 px.
    assert_eq!(
        ResizeKind::between(row, column, TileMotion::Resize),
        ResizeKind::Reshape
    );
    assert_eq!(
        reshape_live_clip_inset(row, column),
        (column.width - RESHAPE_BORDER_INSET_PX, column.height)
    );
    assert!(reshape_edge_restore_ramp(300_000_000, column.height, column.height).is_none());

    // Once settled at `to`, no edge is inset.
    assert_eq!(reshape_live_clip_inset(row, row), (row.width, row.height));
    assert_eq!(
        reshape_live_clip_inset(column, column),
        (column.width, column.height)
    );
}

#[test]
fn reshape_preserves_still_behind_live_and_bounds_uncovered_corner() {
    assert!(still_behind_live(ResizeKind::Reshape, false));
    assert!(still_behind_live(ResizeKind::Live, false));
    assert!(still_behind_live(ResizeKind::Shrink, false));
    assert!(!still_behind_live(ResizeKind::Live, true));

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Balanced,
        reflow_or_swap_ms: 300,
        ..MotionSection::DEFAULT
    });
    let column = Rect::new(1953, 32, 895, 1736);
    let row = Rect::new(119, 32, 2729, 858);
    assert_eq!(column.right(), row.right());
    let work_area = f64::from(row.width) * f64::from(column.height);

    for (from, to) in [(column, row), (row, column)] {
        timeline.start_or_retarget(
            1,
            0,
            TransitionKind::ReflowOrSwap,
            &[TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: false,
            }],
        );
        let base = timeline.resize_timing().unwrap();
        let x_timing = base.with_reshape_axis(from.width > to.width);
        let y_timing = base.with_reshape_axis(from.height > to.height);

        let min_w = f64::from(from.width.min(to.width));
        let min_h = f64::from(from.height.min(to.height));
        let mut max_uncovered_frac = 0.0f64;
        let mut sum_uncovered_frac = 0.0f64;

        for step in 0..=100 {
            let t = step as f64 / 100.0;
            let px = x_timing.sample(t);
            let py = y_timing.sample(t);
            let x = f64::from(from.x) + f64::from(to.x - from.x) * px;
            let w = f64::from(from.width) + f64::from(to.width - from.width) * px;
            let h = f64::from(from.height) + f64::from(to.height - from.height) * py;

            // Right edge stays locked to 0.00 px because x and w share x_timing.
            assert!(
                ((x + w) - f64::from(from.right())).abs() < 0.01,
                "step={step} right={} expected={}",
                x + w,
                from.right()
            );

            // Both 1:1 `still` (`from`) and 1:1 `_live` (`to`) are anchored at (0, 0),
            // leaving only `(min_w..w) x (min_h..h)` uncovered inside the tile clip.
            let uncovered = (w - min_w).max(0.0) * (h - min_h).max(0.0);
            let uncovered_frac = uncovered / work_area;
            max_uncovered_frac = max_uncovered_frac.max(uncovered_frac);
            sum_uncovered_frac += uncovered_frac;
            assert!(
                1.0 - uncovered_frac > 0.977,
                "step={step} covered={:.4}%",
                (1.0 - uncovered_frac) * 100.0
            );
        }
        assert!(
            max_uncovered_frac < 0.023,
            "max_uncovered_frac={:.4}%",
            max_uncovered_frac * 100.0
        );
        assert!(
            sum_uncovered_frac / 101.0 < 0.011,
            "mean_uncovered_frac={:.4}%",
            (sum_uncovered_frac / 101.0) * 100.0
        );
    }
}

#[cfg(windows)]
#[test]
fn solid_backdrop_surface_creates_and_updates_on_d3d11_dcomp() {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    let gpu = D3d11Context::new().expect("D3D11 device creation");
    let device: IDCompositionDesktopDevice =
        unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.expect("DCompositionCreateDevice3");
    let (_visual, backdrop) =
        create_solid_backdrop_with(&gpu, &device, [30, 30, 30, 255], 2729, 1736)
            .expect("create_solid_backdrop_with initial color");
    assert!(!backdrop.colored);
    unsafe { device.Commit() }.expect("initial DComp commit");

    fill_solid_surface_with(&gpu, &backdrop.surface, [77, 179, 51, 255])
        .expect("fill_solid_surface_with updated color");
    unsafe {
        backdrop.fade.SetOpacity2(1.0).expect("backdrop opacity");
        device.Commit().expect("updated DComp commit");
    }

    // Verify the exact BGRA texel lands at (offset.x, offset.y) inside the DComp atlas.
    let mut offset = POINT::default();
    let texture: ID3D11Texture2D =
        unsafe { backdrop.surface.BeginDraw(None, &mut offset) }.expect("BeginDraw readback");
    let x = u32::try_from(offset.x).expect("non-negative x offset");
    let y = u32::try_from(offset.y).expect("non-negative y offset");
    let box_1x1 = D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + 1,
        bottom: y + 1,
        back: 1,
    };
    let expected = [77u8, 179, 51, 255];
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: 1,
        Height: 1,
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
    let mut staging = None;
    unsafe {
        gpu.immediate_context().UpdateSubresource(
            &texture,
            0,
            Some(&box_1x1),
            expected.as_ptr().cast(),
            4,
            4,
        );
        gpu.device()
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .expect("create 1x1 staging texture");
        let staging = staging.expect("staging texture");
        gpu.immediate_context().CopySubresourceRegion(
            &staging,
            0,
            0,
            0,
            0,
            &texture,
            0,
            Some(&box_1x1),
        );
        backdrop.surface.EndDraw().expect("EndDraw readback");
        device.Commit().expect("final DComp commit");
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        gpu.immediate_context()
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .expect("map staging texture");
        let actual = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), 4);
        let actual = [actual[0], actual[1], actual[2], actual[3]];
        gpu.immediate_context().Unmap(&staging, 0);
        assert_eq!(actual, expected);
    }
    gpu.check_device_healthy()
        .expect("D3D11 device remains healthy after backdrop updates");
}

#[test]
fn compositor_swaps_follow_the_window_curve_and_reverse_at_the_composed_position() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Linear,
        workspace_easing: Easing::EaseOut,
        reflow_or_swap_ms: 300,
        ..MotionSection::DEFAULT
    });
    let area = Rect::new(105, 18, 2757, 1764);
    let a = Pose::opaque(Rect::new(119, 32, 1354, 1736));
    let b = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
    let tile = |id, start, end| TrackTarget {
        window: WindowId(id),
        start,
        end,
        native_scale: false,
    };
    timeline.start_or_retarget(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[tile(1, a, b), tile(2, b, a)],
    );
    let timing = timeline.swap_timing(area, Some(120), true).unwrap();
    assert_eq!(timing.sample(0.25), 0.25);
    assert!(
        timeline
            .swap_timing(Rect::new(-1022, 10, 1012, 1900), Some(60), false)
            .is_none()
    );
    timeline.sync_composed_pose(70_000_000, 75_000_000);
    timeline.start_or_retarget(
        2,
        70_000_000,
        TransitionKind::ReflowOrSwap,
        &[tile(1, b, a), tile(2, a, b)],
    );
    let start: Vec<_> = timeline.slide_targets().map(|t| t.start).collect();
    assert_eq!(
        start,
        [Pose::interpolate(a, b, 0.25), Pose::interpolate(b, a, 0.25)]
    );
    let mut frame = Vec::new();
    timeline.evaluate_frame(370_000_000, &mut frame);
    assert_eq!([frame[0].pose, frame[1].pose], [a, b]);
    timeline.start_or_retarget(
        3,
        380_000_000,
        TransitionKind::ReflowOrSwap,
        &[
            tile(1, a, b),
            tile(2, b, Pose::opaque(Rect::new(119, 32, 2729, 858))),
        ],
    );
    assert!(timeline.swap_timing(area, Some(120), true).is_none());
}

#[test]
fn resize_segments_keep_the_mixed_dpi_clip_and_edges_on_one_clock() {
    let mut timeline = MotionTimeline::with_capacity(1);
    let start = Rect::new(1494, 32, 1354, 1736);
    let end = Rect::new(119, 32, 2729, 1736);
    let grow = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(start),
        end: Pose::opaque(end),
        native_scale: true,
    };
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Balanced,
        monitor_transfer_ms: 520,
        ..MotionSection::DEFAULT
    });
    timeline.start_or_retarget(1, 0, TransitionKind::MonitorTransfer, &[grow]);
    timeline.wait_for_resize_frame(4_000_000, 60);
    let clock = timeline.resize_timing().unwrap();
    assert_eq!(clock.start_ns + clock.duration_ns, 520_000_000);
    for i in 0..120 {
        let t = i as f64 / 120.;
        let value = |a: f32, b: f32| {
            let (offset, coeffs) = segment(clock, a, b, i * SEGMENTS / 120);
            let [x, v, c, d] = coeffs.map(f64::from);
            let dt = t * clock.duration_ns as f64 / 1e9 - offset;
            x + dt * (v + dt * (c + dt * d))
        };
        let left = value(1494., 119.);
        let width = value(1354., 2729.);
        let incoming = value(2757., 14.);
        let outgoing = value(503., 1012.);
        assert!((left + width - 2848.).abs() < 0.01);
        assert!((1354. - 0.01..=2729. + 0.01).contains(&width));
        assert!((incoming - (2757. - 2743. * clock.sample(t))).abs() < 0.01);
        assert!((outgoing - (503. + 509. * clock.sample(t))).abs() < 0.01);
    }
    timeline.sync_composed_pose(150_000_000, 155_000_000);
    let visible = Pose::interpolate(
        grow.start,
        grow.end,
        clock.sample((155_000_000 - clock.start_ns) as f64 / clock.duration_ns as f64),
    );
    timeline.start_or_retarget(
        2,
        150_000_000,
        TransitionKind::MonitorTransfer,
        &[TrackTarget {
            start: grow.end,
            end: grow.start,
            ..grow
        }],
    );
    assert_eq!(timeline.slide_targets().next().unwrap().start, visible);
    timeline.cancel();
    assert!(timeline.resize_timing().is_none());
}

#[test]
fn growth_waits_for_the_slow_display_without_moving_the_deadline() {
    let mut timeline = MotionTimeline::with_capacity(1);
    let kind = TransitionKind::MonitorTransfer;
    let mut grow = tile(0);
    grow.start.rect.width = 488;
    timeline.start_or_retarget(1, 0, kind, &[grow]);
    timeline.wait_for_resize_frame(4_000_000, 60);
    let mut frame = Vec::new();
    timeline.evaluate_frame(20_000_000, &mut frame);
    assert_eq!(frame[0].pose, grow.start);
    timeline.evaluate_frame(30_000_000, &mut frame);
    assert!(frame[0].pose.rect.width > 488);
    assert!(matches!(
        timeline.evaluate_frame(kind.duration_ns(), &mut frame),
        FrameStatus::Completed { .. }
    ));
    assert_eq!(frame[0].pose, grow.end);
}

fn tile(dx: i32) -> TrackTarget {
    TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 2757, 1764)),
        end: Pose::opaque(Rect::new(dx, 0, 2757, 1764)),
        native_scale: false,
    }
}

fn slide(easing: Easing, duration_ms: u64) -> MotionTimeline {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        workspace_easing: easing,
        workspace_switch_ms: duration_ms,
        compositor_slides: true,
        ..MotionSection::default()
    });
    timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
    timeline.set_slide_refresh(Some(120));
    timeline
}

#[test]
fn composition_clock_accepts_signed_lead_and_rejects_stale_or_invalid_samples() {
    let ns = |frame| frame_time_ns(100_000_000, 10_000_000, 1_000_000, frame);
    assert_eq!(ns(1_168_424), Some(116_842_400));
    assert_eq!(ns(950_000), Some(95_000_000));
    assert_eq!(ns(1_000_000), Some(100_000_000));
    assert_eq!(ns(0), None);
    assert_eq!(ns(1_400_000), None);
    assert_eq!(ns(600_000), None);
    assert_eq!(frame_time_ns(0, 10_000_000, 2, 1), None);
    assert_eq!(frame_time_ns(u64::MAX, 10_000_000, 1, 2), None);
    assert_eq!(frame_time_ns(1, 0, 1, 2), None);
    assert_eq!(frame_time_ns(1, 100, -1, 2), None);
}

#[test]
fn native_redirect_uses_the_composed_pose_and_preserves_deadline_and_speed() {
    // A measured reversal arrived 139.6268 ms into a 120 Hz slide. The
    // previous tree already had a frame in flight for 156.4692 ms.
    let command = 139_626_800;
    let composed = frame_time_ns(command, 10_000_000, 1_000_000, 1_168_424).unwrap();
    for destination in [0, 5514] {
        let mut tl = slide(Easing::Balanced, 500);
        let original = tl.compositor_timing(Some(120)).unwrap();
        tl.commit_slide_timing(original);
        let mut frame = Vec::new();
        tl.evaluate_frame(command - 8_333_333, &mut frame);
        let stale = frame[0].pose.rect.x;
        tl.sync_composed_pose(command, composed);
        tl.start_or_retarget(
            2,
            command,
            TransitionKind::WorkspaceSwitch,
            &[tile(destination)],
        );
        let after = tl.compositor_timing(Some(120)).unwrap();
        assert_eq!(after.start_ns, composed);
        assert_eq!(after.start_ns + after.duration_ns, command + 500_000_000);
        let t = (composed - original.start_ns) as f64 / original.duration_ns as f64;
        let start_x = tl.slide_targets().next().unwrap().start.rect.x;
        assert_eq!(start_x, (2757.0 * original.sample(t)).round() as i32);
        assert!(start_x - stale > 240);
        if destination == 5514 {
            let old_speed = original.derivative(t) * 2757.0 / original.duration_ns as f64;
            let new_speed =
                after.derivative(0.0) * (destination - start_x) as f64 / after.duration_ns as f64;
            assert!((old_speed - new_speed).abs() < 1e-12);
        }
        tl.commit_slide_timing(after);
        tl.evaluate_frame(composed, &mut frame);
        assert_eq!(frame[0].pose.rect.x, start_x);
        tl.evaluate_frame(composed + 8_333_333, &mut frame);
        let dx = frame[0].pose.rect.x - start_x;
        assert!(if destination == 0 {
            (-4..0).contains(&dx)
        } else {
            (65..=100).contains(&dx)
        });
        tl.evaluate_frame(command + 500_000_000, &mut frame);
        assert_eq!(frame[0].pose.rect.x, destination);
        assert!(!tl.is_active());
    }
}

#[test]
fn future_sample_near_completion_keeps_native_tree_until_the_real_deadline() {
    let mut tl = slide(Easing::Balanced, 500);
    tl.commit_slide_timing(tl.compositor_timing(Some(120)).unwrap());
    tl.sync_composed_pose(495_000_000, 510_000_000);
    assert!(tl.is_active());
    assert_eq!(
        tl.interrupted_slide(495_000_000).next().unwrap().1,
        tile(2757).end
    );
    let mut frame = Vec::new();
    tl.evaluate_frame(500_000_000, &mut frame);
    assert!(!tl.is_active());
}

#[test]
fn opt_out_cancels_the_existing_slide_and_leaves_fallback_enabled() {
    let off = MotionConfig::from_toml_str("[motion]").unwrap().motion;
    assert!(!off.compositor_slides);
    let mut timeline = slide(Easing::Balanced, 500);
    timeline.set_motion(off);
    assert!(!timeline.is_active());
    timeline.start_or_retarget(2, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
    timeline.set_slide_refresh(Some(120));
    assert!(timeline.compositor_timing(Some(120)).is_none());
    let mut frame = Vec::new();
    timeline.evaluate_frame(0, &mut frame);
    assert!(frame[0].pose.rect.x > 0);
    let on = MotionConfig::from_toml_str("[motion]\ncompositor_slides = true")
        .unwrap()
        .motion;
    timeline.set_motion(on);
    timeline.start_or_retarget(3, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
    assert!(timeline.compositor_timing(Some(120)).is_some());
}

#[test]
fn presentation_offset_is_bounded_and_keeps_the_native_and_model_deadlines_equal() {
    for (duration_ms, hz) in [
        (500, Some(120)),
        (500, Some(60)),
        (40, Some(30)),
        (1, Some(120)),
        (500, None),
    ] {
        let mut timeline = slide(Easing::Balanced, duration_ms);
        let timing = timeline.compositor_timing(hz).unwrap();
        let end_ns = duration_ms * 1_000_000;
        assert_eq!(timing.start_ns + timing.duration_ns, end_ns);
        assert!(timing.start_ns <= (end_ns / 20).min(16_666_667));
        if hz.is_none() {
            assert_eq!(timing.start_ns, 0);
        }
        timeline.commit_slide_timing(timing);
        let mut frame = Vec::new();
        if duration_ms == 500 && hz == Some(120) {
            timeline.evaluate_frame(16_666_667, &mut frame);
            assert!((40..=45).contains(&frame[0].pose.rect.x));
        }
        assert!(matches!(
            timeline.evaluate_frame(end_ns - 1, &mut frame),
            FrameStatus::Active { .. }
        ));
        assert!(matches!(
            timeline.evaluate_frame(end_ns, &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, tile(2757).end);
    }
}

#[test]
fn native_cubics_follow_the_timeline_on_fresh_and_redirected_slides() {
    for easing in [
        Easing::Balanced,
        Easing::EaseOut,
        Easing::Linear,
        Easing::Smooth,
    ] {
        let mut timeline = slide(easing, 500);
        let mut frame = Vec::new();
        let mut previous = None;
        for (generation, dest_x) in [(1, 2757), (2, 5514), (3, 0)] {
            let start_ns = (generation - 1) * 100_000_000;
            if generation > 1 {
                timeline.start_or_retarget(
                    generation,
                    start_ns,
                    TransitionKind::WorkspaceSwitch,
                    &[tile(dest_x)],
                );
                timeline.set_slide_refresh(Some(120));
            }
            let timing = timeline.compositor_timing(Some(120)).unwrap();
            timeline.commit_slide_timing(timing);
            let track = timeline.slide_targets().next().unwrap();
            if let Some(last) = previous {
                assert_eq!(track.start, last);
                assert_eq!(timing.start_ns, start_ns);
            }
            let dx = track.end.rect.x - track.start.rect.x;
            for tick in 0..=12 {
                let now_ns = start_ns + tick * 1_000_000_000 / 120;
                timeline.evaluate_frame(now_ns, &mut frame);
                let elapsed = now_ns.saturating_sub(timing.start_ns);
                let i = elapsed * SEGMENTS as u64 / timing.duration_ns;
                let (offset, coeffs) = segment(timing, 0., dx as f32, i as usize);
                let t = elapsed as f64 / 1e9 - offset;
                let [a, b, c, d] = coeffs.map(f64::from);
                let expected = f64::from(track.start.rect.x) + a + t * (b + t * (c + t * d));
                assert!((expected - f64::from(frame[0].pose.rect.x)).abs() < 0.51);
                previous = Some(frame[0].pose);
            }
        }
    }
}

#[test]
fn shrink_handoff_holds_full_opacity_until_86_percent_for_full_portrait_motion() {
    // The full still covers the overhang while the smaller live view fades in.
    assert_eq!(
        tile_handoff_policy(ResizeKind::Shrink, false),
        HandoffPolicy::Shrink
    );
    assert!(still_behind_live(ResizeKind::Shrink, false));
    assert!(!tile_waits_for_pixels(
        TileMotion::Resize,
        Rect::new(119, 32, 2729, 1736),
        Rect::new(1494, 32, 1354, 1736),
        false
    ));

    // Simulate a 60 Hz portrait shrink across typical durations (e.g. 520 ms = ~31 frames).
    for duration_ms in [120u64, 300, 520] {
        let duration_ns = duration_ms * 1_000_000;
        let (hold_s, dur_s, slope) = shrink_opacity_ramp(duration_ns).unwrap();
        assert!((hold_s - dur_s * 0.86).abs() < 1e-12);
        assert!((dur_s - duration_ms as f64 / 1000.0).abs() < 1e-12);

        let eval_ramp = |t_s: f64| -> f32 {
            if t_s < hold_s {
                1.0
            } else if t_s >= dur_s {
                0.0
            } else {
                (1.0 + slope * (t_s - hold_s) as f32).clamp(0.0, 1.0)
            }
        };

        let mut state = HandoffState::new(0, duration_ns, HandoffPolicy::Shrink);
        // Early readiness signals during Shrink are ignored until 86%.
        assert_eq!(state.mark_ready(16_000_000), None);
        assert_eq!(state.mark_ready(duration_ns * 85 / 100), None);

        let hold_ns = duration_ns * 86 / 100;
        let frame_ns = 1_000_000_000u64 / 60;
        let mut full_opacity_frames = 0u32;
        let mut prev_opacity = 1.0f32;
        let mut t_ns = 0u64;
        while t_ns < hold_ns {
            let ramp_op = eval_ramp(t_ns as f64 / 1e9);
            assert_eq!(state.poll_transition(t_ns), None);
            assert_eq!(ramp_op, 1.0);
            assert_eq!(state.opacity(t_ns), 1.0);
            full_opacity_frames += 1;
            t_ns += frame_ns;
        }
        assert!(state.poll_transition(hold_ns).is_some());
        while t_ns < duration_ns {
            let ramp_op = eval_ramp(t_ns as f64 / 1e9);
            let state_op = state.opacity(t_ns);
            assert!((ramp_op - state_op).abs() < 1e-3);
            assert!(ramp_op <= prev_opacity + 1e-5);
            prev_opacity = ramp_op;
            t_ns += frame_ns;
        }
        assert_eq!(eval_ramp(dur_s), 0.0);
        if duration_ms == 520 {
            // At 60 Hz over 520 ms, >=27 frames stay at opacity 1.0 before the 86%..100% ramp.
            assert!(full_opacity_frames >= 27, "frames={full_opacity_frames}");
        }
    }
}

#[test]
fn growth_and_reshape_stacking_and_policy_match_cached_vs_fresh_stills() {
    let small = Rect::new(1494, 32, 1354, 1736);
    let large = Rect::new(119, 32, 2729, 1736);
    let near_large = Rect::new(119, 32, 2727, 1738);
    let column = Rect::new(1953, 32, 895, 1736);
    let row = Rect::new(119, 32, 2729, 858);

    // Fresh growth still is captured at `small` (does NOT cover `large`):
    // stacked behind `_live` with 1-refresh pixel wait.
    let fresh_covers_end = still_covers_end_rect(small, large);
    assert!(!fresh_covers_end);
    assert_eq!(
        tile_handoff_policy(ResizeKind::Live, fresh_covers_end),
        HandoffPolicy::Grow
    );
    assert!(still_behind_live(ResizeKind::Live, fresh_covers_end));
    assert!(tile_waits_for_pixels(
        TileMotion::Resize,
        small,
        large,
        fresh_covers_end
    ));

    // Cached reversal still matches `large` (within <= 2 px):
    // stacked on top of `_live` with zero pixel wait.
    for cached in [large, near_large] {
        let covers_end = still_covers_end_rect(cached, large);
        assert!(covers_end);
        assert_eq!(
            tile_handoff_policy(ResizeKind::Live, covers_end),
            HandoffPolicy::GrowCached
        );
        assert!(!still_behind_live(ResizeKind::Live, covers_end));
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            large,
            covers_end
        ));
    }

    // Reshape stacks `still` behind `_live` and waits one refresh for the growing axis.
    let reshape_covers_end = still_covers_end_rect(column, row);
    assert!(!reshape_covers_end);
    assert_eq!(
        tile_handoff_policy(ResizeKind::Reshape, reshape_covers_end),
        HandoffPolicy::Reshape
    );
    assert!(still_behind_live(ResizeKind::Reshape, reshape_covers_end));
    assert!(tile_waits_for_pixels(
        TileMotion::Resize,
        column,
        row,
        reshape_covers_end
    ));
}

#[test]
fn growing_a_stack_tile_never_stretches_a_text_row_into_stripes() {
    let tile = Rect::new(119, 910, 1354, 858);
    let (_, bottom, _) = compute_edge_fill_strips(tile, 1354, 1736);
    let bottom = bottom.unwrap();
    for reshape in [false, true] {
        assert_eq!(bottom.crop(reshape), Rect::new(1338, 853, 1, 1));
    }
    let (right, _, _) = compute_edge_fill_strips(tile, 2729, 858);
    let right = right.unwrap();
    assert_eq!(right.crop(false), right.source);
}

#[test]
fn edge_fill_strips_cover_growing_axes_inside_dwm_border_with_zero_seam() {
    // Horizontal grow (e.g. Electron 1354x1736 -> 2729x1736) or Win+Up Reshape (1354x1736 -> 2729x858).
    let col = Rect::new(119, 32, 1354, 1736);
    let (r, b, c) = compute_edge_fill_strips(col, 2729, 1736);
    let r = r.expect("horizontal grow must create right edge strip");
    assert!(b.is_none());
    assert!(c.is_none());
    assert_eq!(r.source, Rect::new(1349, 0, 2, 1736));
    assert!(r.stretch_x && !r.stretch_y);
    // Strip ends at x=1351, strictly inside the 2 px DWM border at 1352..1354.
    assert_eq!(still_growing_edge_clip(col, 2729, 1736), Some((1351, 1736)));

    // Vertical grow (Rows -> Columns: 2729x858 -> 1354x1736).
    let row = Rect::new(119, 32, 2729, 858);
    let (r, b, c) = compute_edge_fill_strips(row, 2729, 1736);
    assert!(r.is_none());
    let b = b.expect("vertical grow must create bottom edge strip");
    assert!(c.is_none());
    assert_eq!(b.source, Rect::new(0, 853, 2729, 2));
    assert!(!b.stretch_x && b.stretch_y);
    assert_eq!(still_growing_edge_clip(row, 2729, 1736), Some((2729, 855)));

    // 2D grow creates right, bottom, and corner strips.
    let quad = Rect::new(0, 0, 800, 600);
    let (r, b, c) = compute_edge_fill_strips(quad, 2729, 1736);
    assert!(r.is_some() && b.is_some());
    let c = c.expect("2D grow must create corner strip");
    assert_eq!(c.source, Rect::new(795, 595, 2, 2));
    assert!(c.stretch_x && c.stretch_y);
    assert_eq!(still_growing_edge_clip(quad, 2729, 1736), Some((797, 597)));

    // Pure shrink and tiny windows produce no edge fills and never underflow.
    assert_eq!(compute_edge_fill_strips(col, 800, 900), (None, None, None));
    assert_eq!(still_growing_edge_clip(col, 800, 900), None);
    let tiny = Rect::new(0, 0, 4, 4);
    assert_eq!(compute_edge_fill_strips(tiny, 100, 100), (None, None, None));
    assert_eq!(still_growing_edge_clip(tiny, 100, 100), None);
}

#[test]
fn post_slide_hold_and_cold_enter_min_hold_cover_electron_dpi_settle() {
    let start = 1_000 * 1_000_000;
    let dur = 320 * 1_000_000;
    let slide_end = start + dur;

    let mut cold =
        HandoffState::new(0, dur, HandoffPolicy::Grow).with_min_hold(COLD_ENTER_MIN_HOLD_NS);
    // Stale pre-WM_DPICHANGED readiness at 18 ms must not reveal live early.
    assert_eq!(cold.mark_ready(18 * 1_000_000), None);
    assert!(cold.is_waiting());
    assert_eq!(
        cold.poll_transition(COLD_ENTER_MIN_HOLD_NS),
        Some((COLD_ENTER_MIN_HOLD_NS, 0))
    );
    assert!(!cold.is_waiting());

    // Slow Electron transfer: keep the cached layer until paint plus a short grace.
    let mut slow = PostSlideHold::new(start, dur);
    assert!(slow.is_active());
    assert_eq!(
        slow.probe_window(),
        Some((
            start + ENTER_PROBE_DELAY_NS,
            slide_end + ENTER_SETTLE_MAX_EXTRA_NS
        ))
    );
    assert_eq!(slow.poll(slide_end), None);
    assert!(slow.is_active());
    assert_eq!(
        slow.mark_ready(start + 500 * 1_000_000, Some(start + 498 * 1_000_000)),
        Some((
            start + 498 * 1_000_000 + ENTER_SIDEBAR_GRACE_NS,
            ENTER_HANDOFF_FADE_NS
        ))
    );
    assert_eq!(slow.probe_window(), None);
    assert!(slow.is_active());
    let done_at = start + 498 * 1_000_000 + ENTER_SIDEBAR_GRACE_NS + ENTER_HANDOFF_FADE_NS;
    assert_eq!(slow.poll(done_at - 1), None);
    assert!(slow.is_active());
    assert_eq!(slow.poll(done_at), None);
    assert!(!slow.is_active());

    // Ready early enough to complete the entire fade during motion.
    let mut fast = PostSlideHold::new(start, dur);
    let fade_start = slide_end - ENTER_HANDOFF_FADE_NS;
    assert_eq!(
        fast.mark_ready(start + 190 * 1_000_000, Some(start + 185 * 1_000_000)),
        Some((fade_start, ENTER_HANDOFF_FADE_NS))
    );
    assert_eq!(fast.mark_ready(start + 195 * 1_000_000, None), None);
    assert_eq!(fast.poll(slide_end - 1), None);
    assert!(fast.is_active());
    assert_eq!(fast.poll(slide_end), None);
    assert!(!fast.is_active());

    // Hung app: bounded cap releases at slide_end + ENTER_SETTLE_MAX_EXTRA_NS.
    let mut hung = PostSlideHold::new(start, dur);
    let cap = slide_end + ENTER_SETTLE_MAX_EXTRA_NS;
    assert_eq!(hung.poll(cap - 1), None);
    assert_eq!(hung.poll(cap), Some((cap, ENTER_HANDOFF_FADE_NS)));
    assert_eq!(hung.poll(cap + ENTER_HANDOFF_FADE_NS), None);
    assert!(!hung.is_active());

    // Verify DPI-scaled rounded corner radius calculation matches Win11 DWMWCP_ROUND.
    assert!((window_corner_radius_px(96, true) - 8.0).abs() < 0.01);
    assert!((window_corner_radius_px(120, true) - 10.0).abs() < 0.01);
    assert!((window_corner_radius_px(168, true) - 14.0).abs() < 0.01);
    assert_eq!(window_corner_radius_px(168, false), 0.0);
}

#[test]
fn handoff_plan_prioritizes_dividers_and_live_fades_over_cached_stills() {
    let from = Rect::new(0, 0, 600, 400);
    let to = Rect::new(0, 0, 650, 400);
    let mut input = TileHandoffInput {
        motion: TileMotion::Divider,
        kind: ResizeKind::Live,
        still_covers_end: true,
        has_live_fade: true,
        has_still_fade: true,
        source_frame: from,
        end_rect: Rect::new(0, 0, 600, 581),
    };
    assert_eq!(
        input.plan(from, to),
        TileHandoffPlan::Divider { growing: true }
    );
    assert_eq!(
        input.plan(to, from),
        TileHandoffPlan::Divider { growing: false }
    );
    input.motion = TileMotion::Resize;
    assert_eq!(
        input.plan(from, to),
        TileHandoffPlan::LiveReflow { large: true }
    );
    input.end_rect.height -= 1;
    assert_eq!(
        input.plan(from, to),
        TileHandoffPlan::LiveReflow { large: false }
    );
    input.kind = ResizeKind::Shrink;
    assert_eq!(input.plan(to, from), TileHandoffPlan::LiveShrink);
    input.has_live_fade = false;
    assert_eq!(
        input.plan(to, from),
        TileHandoffPlan::FadeStill(HandoffPolicy::Shrink)
    );
    input.kind = ResizeKind::Live;
    assert_eq!(input.plan(from, to), TileHandoffPlan::HoldCached);
    input.has_still_fade = false;
    assert_eq!(input.plan(from, to), TileHandoffPlan::Unchanged);
}

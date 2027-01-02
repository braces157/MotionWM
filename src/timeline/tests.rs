use super::*;

#[test]
fn glide_tracks_the_reference_and_arrives_at_rest() {
    let config = crate::config::MotionConfig::from_toml_str(
        "[motion]\nwindow_easing = 'glide'\nworkspace_easing = 'glide'",
    )
    .unwrap();
    let curve = config.motion.window_easing;
    assert_eq!(config.motion.workspace_easing, curve);
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    assert_eq!(curve.derivative(0.0), 0.0);
    assert_eq!(curve.derivative(1.0), 0.0);

    // Approximate normalized progress from the 60 Hz tile crossing.
    for (t, progress) in [
        (0.1, 0.05),
        (0.25, 0.33),
        (0.5, 0.75),
        (0.75, 0.95),
        (0.9, 0.993),
    ] {
        assert!((curve.sample(t) - progress).abs() < 0.03);
    }
    let mut last = 0.0;
    for tick in 1..1000 {
        let t = f64::from(tick) / 1000.0;
        let value = curve.sample(t);
        assert!(last < value && value < 1.0);
        let slope = (curve.sample(t + 1e-6) - curve.sample(t - 1e-6)) / 2e-6;
        assert!((curve.derivative(t) - slope).abs() < 1e-7);
        last = value;
    }
}

#[test]
fn hyprland_ease_out_quart_tracks_the_reference_and_derivative() {
    let config = crate::config::MotionConfig::from_toml_str(
        "[motion]\nwindow_easing = 'hyprland'\nworkspace_easing = 'hyprland'",
    )
    .unwrap();
    let curve = config.motion.window_easing;
    assert_eq!(curve, Easing::Hyprland);
    assert_eq!(config.motion.workspace_easing, curve);
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    for tick in 0..=1000 {
        let t = f64::from(tick) / 1000.0;
        let expected = 1.0 - (1.0 - t).powi(4);
        assert!((curve.sample(t) - expected).abs() < 1e-12);
        let derivative = 4.0 * (1.0 - t).powi(3);
        assert!((curve.derivative(t) - derivative).abs() < 1e-12);
    }
    assert!((curve.sample(0.25) - 0.683_593_75).abs() < 1e-12);
    assert!((curve.sample(0.5) - 0.9375).abs() < 1e-12);
    assert!((curve.sample(0.75) - 0.996_093_75).abs() < 1e-12);
}

#[cfg(windows)]
#[test]
fn hyprland_reshapes_share_one_axis_curve_and_velocity() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Hyprland,
        reflow_or_swap_ms: 260,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 1000, 1200)),
        end: Pose::opaque(Rect::new(0, 0, 1400, 800)),
        native_scale: true,
    };
    let kind = TransitionKind::ReflowOrSwap;
    timeline.start_or_retarget(1, 0, kind, &[track]);
    let first = timeline.resize_timing().unwrap();
    for shrinking in [false, true] {
        let axis = first.with_reshape_axis(shrinking);
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            assert_eq!(axis.sample(t), first.sample(t));
            assert_eq!(axis.derivative(t), first.derivative(t));
        }
    }
    let mut frames = Vec::new();
    timeline.evaluate_frame(65_000_000, &mut frames);
    let visible = frames[0].pose;
    assert_eq!(
        visible,
        Pose::interpolate(track.start, track.end, first.sample(0.25))
    );
    let next = TrackTarget {
        start: track.end,
        end: Pose::opaque(Rect::new(0, 0, 1800, 400)),
        ..track
    };
    timeline.start_or_retarget(2, 65_000_000, kind, &[next]);
    let second = timeline.resize_timing().unwrap();
    let remaining = f64::from(next.end.rect.width - visible.rect.width);
    let velocity = 400.0 * first.derivative(0.25);
    assert!(velocity > 0.0);
    assert!((remaining * second.derivative(0.0) - velocity).abs() < 1e-6);
}

#[cfg(windows)]
#[test]
fn glide_reshapes_keep_one_clock_and_velocity_on_repeated_commands() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        reflow_or_swap_ms: 320,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 1000, 1200)),
        end: Pose::opaque(Rect::new(0, 0, 1400, 800)),
        native_scale: true,
    };
    let kind = TransitionKind::ReflowOrSwap;
    timeline.start_or_retarget(1, 0, kind, &[track]);
    let first = timeline.resize_timing().unwrap();
    let mut frames = Vec::new();
    timeline.evaluate_frame(80_000_000, &mut frames);
    let visible = frames[0].pose;
    assert_eq!(
        visible,
        Pose::interpolate(track.start, track.end, first.sample(0.25))
    );
    let next = TrackTarget {
        start: track.end,
        end: Pose::opaque(Rect::new(0, 0, 1800, 400)),
        ..track
    };
    timeline.start_or_retarget(2, 80_000_000, kind, &[next]);
    let second = timeline.resize_timing().unwrap();
    let remaining = f64::from(next.end.rect.width - visible.rect.width);
    let velocity = 400.0 * first.derivative(0.25);
    assert!(velocity > 0.0);
    assert!((remaining * second.derivative(0.0) - velocity).abs() < 1e-6);
    for timing in [first, second] {
        for shrinking in [false, true] {
            let axis = timing.with_reshape_axis(shrinking);
            assert_eq!(axis.sample(0.25), timing.sample(0.25));
            assert_eq!(axis.derivative(0.25), timing.derivative(0.25));
        }
    }
}

#[cfg(windows)]
#[test]
fn linear_reshapes_and_reversals_move_both_axes_at_constant_speed() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Linear,
        reflow_or_swap_ms: 300,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 600, 900)),
        end: Pose::opaque(Rect::new(0, 0, 1200, 450)),
        native_scale: true,
    };
    timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[track]);
    let timing = timeline.resize_timing().unwrap();
    for shrinking in [false, true] {
        assert_eq!(timing.with_reshape_axis(shrinking).sample(0.25), 0.25);
    }
    let mut frames = Vec::new();
    timeline.evaluate_frame(150_000_000, &mut frames);
    assert_eq!(frames[0].pose.rect, Rect::new(0, 0, 900, 675));
    let reverse = TrackTarget {
        start: track.end,
        end: track.start,
        ..track
    };
    timeline.start_or_retarget(2, 150_000_000, TransitionKind::ReflowOrSwap, &[reverse]);
    timeline.evaluate_frame(225_000_000, &mut frames);
    assert_eq!(frames[0].pose.rect.width, 825);
}

#[test]
fn fresh_slide_predicts_refresh_midpoints_without_advancing_completion_or_redirects() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        workspace_easing: Easing::Linear,
        workspace_switch_ms: 500,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 100, 100)),
        end: Pose::opaque(Rect::new(1200, 0, 100, 100)),
        native_scale: false,
    };
    let mut frame = Vec::new();
    for (hz, first_x) in [(None, 0), (Some(120), 10), (Some(60), 20), (Some(30), 20)] {
        timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[track]);
        timeline.set_slide_refresh(hz);
        timeline.evaluate_frame(0, &mut frame);
        assert_eq!(frame[0].pose.rect.x, first_x);
        timeline.evaluate_frame(2_500_000, &mut frame);
        assert_eq!(frame[0].pose.rect.x, first_x + 6);
        assert!(matches!(
            timeline.evaluate_frame(499_999_999, &mut frame),
            FrameStatus::Active { .. }
        ));
        assert!(matches!(
            timeline.evaluate_frame(500_000_000, &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, track.end);
    }
    timeline.start_or_retarget(2, 0, TransitionKind::WorkspaceSwitch, &[track]);
    timeline.set_slide_refresh(Some(120));
    timeline.evaluate_frame(100_000_000, &mut frame);
    let previous = frame[0].pose;
    let reverse = TrackTarget {
        start: track.end,
        end: track.start,
        ..track
    };
    timeline.start_or_retarget(3, 101_000_000, TransitionKind::WorkspaceSwitch, &[reverse]);
    timeline.set_slide_refresh(Some(120));
    timeline.evaluate_frame(101_000_000, &mut frame);
    assert_eq!(frame[0].pose, previous);
    timeline.cancel();
    timeline.start_or_retarget(4, 0, TransitionKind::Open, &[track]);
    timeline.set_slide_refresh(Some(120));
    timeline.evaluate_frame(0, &mut frame);
    assert_eq!(frame[0].pose, track.start);
}

#[test]
fn an_interrupted_motion_keeps_its_speed_and_lands_like_the_preset() {
    let slopes = (0..=80).map(|i| f64::from(i) / 10.0);
    for m in slopes.chain([2.499_999, 2.500_001, 3.999_999, 4.000_001]) {
        let curve = SlideCurve::Continuation(m);
        assert_eq!((curve.sample(0.0), curve.derivative(0.0)), (0.0, m));
        assert!((curve.sample(1.0) - 1.0).abs() < 1e-12);
        assert_eq!(curve.derivative(1.0), 0.0);
        let mut last = 0.0;
        for tick in 1..1000 {
            let t = f64::from(tick) / 1000.0;
            let value = curve.sample(t);
            assert!(value >= last, "{m} turns back at {t}");
            last = value;
            let slope = (curve.sample(t + 1e-6) - curve.sample(t - 1e-6)) / 2e-6;
            assert!((curve.derivative(t) - slope).abs() < 1e-7, "{m} at {t}");
            // Slopes that are close to each other give curves that are.
            let next = SlideCurve::Continuation(m + 1e-6).sample(t);
            assert!((next - value).abs() < 1e-6, "{m} at {t}");
        }
        // Not much is left to go in the last tenth, and it ends without a jolt.
        assert!(1.0 - curve.sample(0.9) < 0.012, "{m}");
        assert!(curve.derivative(0.95) < 0.08, "{m}");
    }
    for tick in 0..=100 {
        let t = f64::from(tick) / 100.0;
        let same = SlideCurve::Continuation(4.0).sample(t) - Easing::Hyprland.sample(t);
        assert!(same.abs() < 1e-12);
    }
}

#[cfg(windows)]
#[test]
fn a_motion_that_goes_on_a_picture_later_keeps_its_speed() {
    for kind in [
        TransitionKind::ReflowOrSwap,
        TransitionKind::WorkspaceSwitch,
    ] {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            ..Default::default()
        });
        let place = |x: i32| Pose::opaque(Rect::new(x, 0, 900, 700));
        let to = |start: i32, end: i32| TrackTarget {
            window: WindowId(1),
            start: place(start),
            end: place(end),
            native_scale: true,
        };
        let speed = |tl: &MotionTimeline, target: i32| {
            let timing = match kind {
                TransitionKind::WorkspaceSwitch => tl.compositor_timing(Some(120)),
                _ => tl.track_resize_timing(WindowId(1)),
            }
            .unwrap();
            let from = tl.track_pose(WindowId(1)).unwrap().rect.x;
            timing.derivative(0.0) * f64::from(target - from) / timing.duration_ns as f64
        };
        timeline.start_or_retarget(1, 0, kind, &[to(0, 10_000)]);
        timeline.sync_composed_pose(60_000_000, 60_000_000);
        timeline.start_or_retarget(2, 60_000_000, kind, &[to(0, 20_000)]);
        let before = speed(&timeline, 20_000);
        assert!(before > 0.0);
        // By the time that the new tiles are ready, the old motion has shown another picture.
        let x = timeline.track_pose(WindowId(1)).unwrap().rect.x;
        timeline.move_start(WindowId(1), place(x + 700));
        timeline.advance_start_to(68_333_333);
        let after = speed(&timeline, 20_000);
        assert!((after / before - 1.0).abs() < 0.001, "{before} {after}");
    }
}

/// How far a tile's edge gets in every 120 Hz picture while a key moves it by 28 pixels
/// again and again.
fn steps_of_a_held_key(interval_ms: u64, softly: bool) -> Vec<f64> {
    const PRESSES: i32 = 14;
    // Hundredths of a pixel, so that rounding does not hide anything.
    let tile = |presses: i32| Pose::opaque(Rect::new(0, 0, 100_000 + 2_800 * presses, 900));
    let mut timeline = MotionTimeline::with_capacity(1);
    let mut frame = Vec::new();
    let mut last = tile(0).rect.width;
    let mut presses = 0;
    let mut steps = Vec::new();
    for picture in 1..=60 {
        let shown = picture * 1_000_000_000 / 120;
        let mut press = presses as u64 * interval_ms * 1_000_000;
        while presses < PRESSES && press <= shown {
            timeline.evaluate_frame(press, &mut frame);
            timeline.start_timed(
                press + 1,
                press,
                TransitionKind::SmallAdjustment,
                &[TrackTarget {
                    window: WindowId(1),
                    start: tile(presses),
                    end: tile(presses + 1),
                    native_scale: true,
                }],
                if softly { 110 } else { 75 },
            );
            if softly {
                timeline.start_softly();
            }
            presses += 1;
            press += interval_ms * 1_000_000;
        }
        timeline.evaluate_frame(shown, &mut frame);
        let edge = frame.first().map_or(tile(presses), |t| t.pose).rect.width;
        steps.push(f64::from(edge - last) / 100.0);
        last = edge;
    }
    steps
}

#[test]
fn a_held_resize_key_gains_speed_once_and_then_keeps_it() {
    // Windows repeats a key every 33 ms unless the user chose something slower.
    let steps = steps_of_a_held_key(33, true);
    let steady = 28.0 * 25.0 / 3.0 / 33.0;
    let mut fastest: f64 = 0.0;
    for (i, &step) in steps[..52].iter().enumerate() {
        assert!(step > fastest - 0.6, "slows down at {i}: {steps:.1?}");
        assert!(step < steady * 1.08, "leaps at {i}: {steps:.1?}");
        fastest = fastest.max(step);
    }
    for &step in &steps[16..52] {
        assert!((step - steady).abs() < 0.6, "uneven: {steps:.1?}");
    }
    // The curve for a single press leaps and almost stops before the second one.
    let hard = steps_of_a_held_key(33, false);
    assert!(
        hard[0] > steady * 1.2 && hard[4] < steady / 2.0,
        "{hard:.1?}"
    );
}

#[test]
fn balanced_growth_reveals_pixels_gradually_without_delaying_equal_size_swaps() {
    let motion = MotionSection {
        compositor_slides: true,
        window_easing: Easing::Balanced,
        ..Default::default()
    };
    let grow = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 800, 700)),
        end: Pose::opaque(Rect::new(0, 0, 1600, 700)),
        native_scale: true,
    };
    let kind = TransitionKind::ReflowOrSwap;
    let curve = SlideCurve::window(&motion, kind, &[grow]);
    assert!(curve.sample(0.2) < 0.1);
    assert!(curve.sample(0.5) > 0.5);
    assert_eq!(curve.sample(1.), 1.);
    for i in 1..100 {
        let t = f64::from(i) / 100.;
        let slope = (curve.sample(t + 1e-6) - curve.sample(t - 1e-6)) / 2e-6;
        assert!(slope > 0. && (curve.derivative(t) - slope).abs() < 1e-6);
    }
    let swap = TrackTarget {
        end: grow.start.shifted(820, 0),
        ..grow
    };
    assert!(
        (SlideCurve::window(&motion, kind, &[swap]).sample(0.2) - Easing::Balanced.sample(0.2))
            .abs()
            < 1e-12
    );
    let linear = MotionSection {
        window_easing: Easing::Linear,
        ..motion
    };
    assert_eq!(SlideCurve::window(&linear, kind, &[grow]).sample(0.2), 0.2);
}

#[test]
fn balanced_slide_limits_initial_steps_and_keeps_velocity_across_rapid_redirects() {
    let curve = Easing::Balanced;
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    // A 500 ms slide has 60 intervals at 120 Hz.
    let mut previous = 0.0;
    for tick in 1..=60 {
        let progress = curve.sample(f64::from(tick) / 60.0);
        assert!((0.0..=2.35 / 60.0).contains(&(progress - previous)));
        previous = progress;
    }
    assert!((0.030..0.031).contains(&curve.sample(1.0 / 60.0)));
    assert!((0.54..0.55).contains(&curve.sample(0.25)));

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        workspace_easing: curve,
        workspace_switch_ms: 500,
        ..Default::default()
    });
    let mut target = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 100, 100)),
        end: Pose::opaque(Rect::new(2757, 0, 100, 100)),
        native_scale: false,
    };
    let mut frame = Vec::new();
    let mut x_at = |tl: &mut MotionTimeline, tick: u64| {
        tl.evaluate_frame(tick * 1_000_000_000 / 120, &mut frame);
        frame[0].pose.rect.x
    };
    timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[target]);
    timeline.set_slide_refresh(Some(120));
    assert_eq!(x_at(&mut timeline, 0), 41);
    for tick in [3, 6] {
        let before = x_at(&mut timeline, tick - 1);
        let x = x_at(&mut timeline, tick);
        target.end = target.end.shifted(2757, 0);
        timeline.start_or_retarget(
            tick,
            tick * 1_000_000_000 / 120,
            TransitionKind::WorkspaceSwitch,
            &[target],
        );
        timeline.set_slide_refresh(Some(120));
        assert_eq!(x_at(&mut timeline, tick), x);
        let after = x_at(&mut timeline, tick + 1);
        assert!(x > before && after > x);
        assert!(
            ((after - x) - (x - before)).abs() <= 5,
            "{before}, {x}, {after}"
        );
    }
    assert_eq!(x_at(&mut timeline, 66), target.end.rect.x);
}

#[cfg(windows)]
#[test]
fn redirected_resize_aligns_timing_to_composed_frame_with_continuous_velocity() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Balanced,
        reflow_or_swap_ms: 300,
        small_adjustment_ms: 120,
        ..MotionSection::DEFAULT
    });

    // 1. Continuing resize redirect within the duration/20 alignment window.
    let initial = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(100, 32, 800, 1200)),
        end: Pose::opaque(Rect::new(100, 32, 1200, 1400)),
        native_scale: false,
    };
    timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[initial]);
    let original = timeline.resize_timing().unwrap();
    assert_eq!(original.start_ns, 0);
    assert_eq!(original.duration_ns, 300_000_000);

    let command = 90_000_000;
    let composed = 98_000_000; // 8 ms ahead <= 300 ms / 20 (15 ms)
    timeline.sync_composed_pose(command, composed);

    let t_old = (composed - original.start_ns) as f64 / original.duration_ns as f64;
    let expected_start = Pose::interpolate(initial.start, initial.end, original.sample(t_old));
    let extended = TrackTarget {
        window: WindowId(1),
        start: initial.end,
        end: Pose::opaque(Rect::new(100, 32, 1600, 1600)),
        native_scale: false,
    };
    timeline.start_or_retarget(2, command, TransitionKind::ReflowOrSwap, &[extended]);

    let after = timeline.resize_timing().unwrap();
    assert_eq!(after.start_ns, composed);
    assert_eq!(after.start_ns + after.duration_ns, command + 300_000_000);
    let track = timeline.slide_targets().next().unwrap();
    assert_eq!(track.start, expected_start);

    // Incoming 4-edge velocity projected onto the new displacement matches the
    // outgoing initial speed in pixels/ns.
    let old_edges = [
        0.0,
        0.0,
        f64::from(initial.end.rect.right() - initial.start.rect.right()),
        f64::from(initial.end.rect.bottom() - initial.start.rect.bottom()),
    ];
    let new_edges = [
        0.0,
        0.0,
        f64::from(extended.end.rect.right() - expected_start.rect.right()),
        f64::from(extended.end.rect.bottom() - expected_start.rect.bottom()),
    ];
    let dot: f64 = old_edges
        .iter()
        .zip(new_edges.iter())
        .map(|(o, n)| o * n)
        .sum();
    let new_mag: f64 = new_edges.iter().map(|d| d * d).sum::<f64>().sqrt();
    let old_speed = (dot / new_mag) * original.derivative(t_old) / original.duration_ns as f64;
    let new_speed = after.derivative(0.0) * new_mag / after.duration_ns as f64;
    assert!(
        (old_speed - new_speed).abs() < 1e-12,
        "old_speed={old_speed} new_speed={new_speed}"
    );

    timeline.commit_slide_timing(after);
    let mut frame = Vec::with_capacity(2);
    timeline.evaluate_frame(composed, &mut frame);
    assert_eq!(frame[0].pose, expected_start);
    timeline.evaluate_frame(command + 300_000_000, &mut frame);
    assert_eq!(frame[0].pose, extended.end);
    assert!(!timeline.is_active());

    // 2. Composed frame further ahead than duration/20 is clamped while keeping
    //    the wall-clock deadline and exact velocity continuity.
    let step1 = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(100, 32, 800, 1000)),
        end: Pose::opaque(Rect::new(100, 32, 1040, 1000)),
        native_scale: false,
    };
    timeline.start_or_retarget(3, 0, TransitionKind::SmallAdjustment, &[step1]);
    let first_small = timeline.resize_timing().unwrap();
    let cmd2 = 30_000_000;
    let composed_far = 42_000_000; // 12 ms ahead > 120 ms / 20 (6 ms)
    timeline.sync_composed_pose(cmd2, composed_far);
    let t_small = (composed_far - first_small.start_ns) as f64 / first_small.duration_ns as f64;
    let start_w = Pose::interpolate(step1.start, step1.end, first_small.sample(t_small))
        .rect
        .width;
    let step2 = TrackTarget {
        window: WindowId(1),
        start: step1.end,
        end: Pose::opaque(Rect::new(100, 32, 1320, 1000)),
        native_scale: false,
    };
    timeline.start_or_retarget(4, cmd2, TransitionKind::SmallAdjustment, &[step2]);
    let bounded = timeline.resize_timing().unwrap();
    assert_eq!(bounded.start_ns, cmd2 + 120_000_000 / 20);
    assert_eq!(bounded.start_ns + bounded.duration_ns, cmd2 + 120_000_000);
    let old_w_speed = first_small.derivative(t_small) * 240.0 / first_small.duration_ns as f64;
    let new_w_speed =
        bounded.derivative(0.0) * f64::from(1320 - start_w) / bounded.duration_ns as f64;
    assert!(
        (old_w_speed - new_w_speed).abs() < 1e-12,
        "old_w_speed={old_w_speed} new_w_speed={new_w_speed}"
    );
}

#[cfg(windows)]
#[test]
fn multi_window_interruption_preserves_independent_per_track_velocity() {
    let mut timeline = MotionTimeline::with_capacity(3);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        reflow_or_swap_ms: 300,
        ..MotionSection::DEFAULT
    });

    // Window 1 moves right by 600 px; Window 2 moves right by 200 px; Window 3 starts static.
    let w1 = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 400, 800)),
        end: Pose::opaque(Rect::new(600, 0, 400, 800)),
        native_scale: false,
    };
    let w2 = TrackTarget {
        window: WindowId(2),
        start: Pose::opaque(Rect::new(800, 0, 400, 800)),
        end: Pose::opaque(Rect::new(1000, 0, 400, 800)),
        native_scale: false,
    };
    let w3 = TrackTarget {
        window: WindowId(3),
        start: Pose::opaque(Rect::new(1400, 0, 400, 800)),
        end: Pose::opaque(Rect::new(1400, 0, 400, 800)),
        native_scale: false,
    };
    timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[w1, w2, w3]);
    let mut frame = Vec::with_capacity(3);
    timeline.evaluate_frame(90_000_000, &mut frame);

    let p1 = frame[0].pose;
    let p2 = frame[1].pose;
    // Interrupt: W1 continues right (+400), W2 reverses left (-400), W3 begins moving down (+300).
    let next = [
        TrackTarget {
            window: WindowId(1),
            start: w1.end,
            end: Pose::opaque(Rect::new(p1.rect.x + 400, 0, 400, 800)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(2),
            start: w2.end,
            end: Pose::opaque(Rect::new(p2.rect.x - 400, 0, 400, 800)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(3),
            start: w3.end,
            end: Pose::opaque(Rect::new(1400, 300, 400, 800)),
            native_scale: false,
        },
    ];
    timeline.start_or_retarget(2, 90_000_000, TransitionKind::ReflowOrSwap, &next);

    let t1 = timeline.track_resize_timing(WindowId(1)).unwrap();
    let t2 = timeline.track_resize_timing(WindowId(2)).unwrap();
    let t3 = timeline.track_resize_timing(WindowId(3)).unwrap();
    // W1 continues with high positive incoming slope; W2 reverses cleanly with small min slope;
    // W3 is newly moving and starts with fresh Glide curve (derivative(0) == 0).
    assert!(t1.derivative(0.0) > 1.0, "W1 should preserve high velocity");
    assert!(
        t2.derivative(0.0) < t1.derivative(0.0),
        "reversing W2 must not inherit W1's forward speed"
    );
    assert!(
        t3.derivative(0.0) <= 0.05,
        "newly moving W3 must not jump with W1's speed"
    );
}

#[cfg(windows)]
#[test]
fn sync_composed_pose_at_or_after_deadline_reaches_endpoint_and_ignores_inactive() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        reflow_or_swap_ms: 200,
        ..MotionSection::DEFAULT
    });
    let start = Pose::opaque(Rect::new(0, 0, 500, 800));
    let end = Pose::opaque(Rect::new(500, 0, 1000, 800));
    timeline.start_or_retarget(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: WindowId(1),
            start,
            end,
            native_scale: true,
        }],
    );

    // Pre-deadline frame sample leaves sampled_t < 1.0.
    timeline.sync_composed_pose(180_000_000, 180_000_000);
    assert!(timeline.track_progress(WindowId(1)) < 1.0);

    // Command arrives after the 200ms deadline while DComp already composed the endpoint.
    timeline.sync_composed_pose(210_000_000, 205_000_000);
    assert!((timeline.track_progress(WindowId(1)) - 1.0).abs() < 1e-6);

    // Inactive timelines must remain untouched.
    timeline.cancel();
    timeline.sync_composed_pose(220_000_000, 220_000_000);
    assert!(!timeline.is_active());
}

#[test]
fn deferred_cancel_and_last_source_removal_reject_stale_launches() {
    let targets = [1, 2].map(|id| TrackTarget {
        window: WindowId(id),
        start: Pose::opaque(Rect::new(0, 0, 600, 800)),
        end: Pose::opaque(Rect::new(0, 0, 1200, 800)),
        native_scale: true,
    });
    let mut timeline = MotionTimeline::with_capacity(2);
    let mut frame = Vec::with_capacity(2);
    for cancel in [true, false] {
        timeline.start_timed(1, 0, TransitionKind::ReflowOrSwap, &targets, 200);
        timeline.defer_launch(0);
        timeline.remove_source(WindowId(1));
        assert!(timeline.is_deferred());
        assert_eq!(timeline.scheduled_end_ms(), Some(200));
        timeline.evaluate_frame(300_000_000, &mut frame);
        assert_eq!(frame.len(), 1);
        assert_eq!(frame[0].window, WindowId(2));
        if cancel {
            timeline.cancel();
        } else {
            timeline.remove_source(WindowId(2));
        }
        timeline.launch_deferred(310_000_000);
        assert_eq!(timeline.scheduled_end_ms(), None);
        assert!(!timeline.is_deferred());
        assert_eq!(timeline.track_count(), 0);
        assert_eq!(
            timeline.evaluate_frame(320_000_000, &mut frame),
            FrameStatus::Idle
        );
        assert!(frame.is_empty());
    }

    timeline.start_timed(2, 0, TransitionKind::ReflowOrSwap, &targets, 200);
    timeline.defer_launch(0);
    timeline.start_timed(3, 10_000_000, TransitionKind::ReflowOrSwap, &targets, 100);
    timeline.launch_deferred(50_000_000);
    assert_eq!(timeline.scheduled_end_ms(), Some(110));
    assert!(matches!(
        timeline.evaluate_frame(110_000_000, &mut frame),
        FrameStatus::Completed { .. }
    ));
    assert_eq!(timeline.track_count(), 2);
    timeline.launch_deferred(120_000_000);
    assert_eq!(
        timeline.evaluate_frame(130_000_000, &mut frame),
        FrameStatus::Idle
    );
    assert_eq!(timeline.track_count(), 2);
}

#[test]
fn deferred_launch_holds_at_start_until_launched_and_rebases_deadline() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Linear,
        reflow_or_swap_ms: 200,
        ..MotionSection::DEFAULT
    });
    let start = Pose::opaque(Rect::new(0, 0, 600, 800));
    let end = Pose::opaque(Rect::new(0, 0, 1200, 800));
    timeline.start_or_retarget(
        1,
        10_000_000,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: WindowId(1),
            start,
            end,
            native_scale: true,
        }],
    );
    assert!(!timeline.is_deferred());
    timeline.defer_launch(0);
    assert!(timeline.is_deferred());

    let mut frame = Vec::with_capacity(2);
    // Even past the original 200ms duration, deferred launch holds at start and stays Active.
    let status = timeline.evaluate_frame(300_000_000, &mut frame);
    assert!(matches!(status, FrameStatus::Active { .. }));
    assert!(timeline.is_active());
    assert!(timeline.is_deferred());
    assert_eq!(frame.len(), 1);
    assert_eq!(frame[0].pose, start);

    #[cfg(windows)]
    {
        timeline.sync_composed_pose(310_000_000, 310_000_000);
        assert_eq!(timeline.track_progress(WindowId(1)), 0.0);
    }

    // Launch at t = 150ms: deadline rebases to 150ms + 200ms = 350ms.
    timeline.launch_deferred(150_000_000);
    assert!(!timeline.is_deferred());
    let mid = timeline.evaluate_frame(250_000_000, &mut frame);
    assert!(matches!(mid, FrameStatus::Active { .. }));
    assert_eq!(frame[0].pose.rect.width, 900);

    let almost = timeline.evaluate_frame(349_000_000, &mut frame);
    assert!(matches!(almost, FrameStatus::Active { .. }));
    assert!(timeline.is_active());

    let done = timeline.evaluate_frame(350_000_000, &mut frame);
    assert!(matches!(done, FrameStatus::Completed { .. }));
    assert_eq!(frame[0].pose, end);
    assert!(!timeline.is_active());
}

#[test]
#[cfg(windows)]
fn a_fresh_motion_starts_with_its_first_visible_frame_and_keeps_its_duration() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 260,
        ..MotionSection::DEFAULT
    });
    let target = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 640, 720)),
        end: Pose::opaque(Rect::new(0, 0, 1280, 720)),
        native_scale: true,
    };
    timeline.start_or_retarget(1, 10_000_000, TransitionKind::ReflowOrSwap, &[target]);
    timeline.start_when_visible(43_000_000);
    let timing = timeline.resize_timing().unwrap();
    assert_eq!(
        (timing.start_ns, timing.duration_ns),
        (43_000_000, 260_000_000)
    );

    // An interruption continues from the frame on screen without a new delay.
    timeline.start_or_retarget(2, 90_000_000, TransitionKind::ReflowOrSwap, &[target]);
    timeline.start_when_visible(120_000_000);
    assert_eq!(timeline.resize_timing().unwrap().start_ns, 90_000_000);
}

#[test]
#[cfg(windows)]
fn deferred_reflow_preserves_the_full_visible_curve() {
    for wait_ms in [0, 40, 130, 480, 720] {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..MotionSection::DEFAULT
        });
        let target = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(0, 0, 640, 720)),
            end: Pose::opaque(Rect::new(0, 0, 1280, 720)),
            native_scale: true,
        };
        timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[target]);
        timeline.defer_launch(0);
        assert_eq!(timeline.scheduled_end_ms(), Some(260));
        let launch = wait_ms * 1_000_000;
        timeline.launch_deferred(launch);
        assert_eq!(timeline.scheduled_end_ms(), Some(wait_ms + 260));
        let timing = timeline.resize_timing().unwrap();
        assert_eq!(timing.start_ns, launch);
        assert_eq!(timing.duration_ns, 260_000_000);
        let mut frames = Vec::new();
        timeline.evaluate_frame(launch, &mut frames);
        assert_eq!(frames[0].pose, target.start);
        timeline.evaluate_frame(launch + timing.duration_ns, &mut frames);
        assert_eq!(frames[0].pose, target.end);
    }
}

#[test]
#[cfg(windows)]
fn reflow_keeps_the_outer_corner_fixed_through_reversal() {
    let tall = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
    let wide = Pose::opaque(Rect::new(119, 911, 2729, 857));
    let window = WindowId(1);
    for (start, end) in [(tall, wide), (wide, tall)] {
        for easing in [Easing::Linear, Easing::EaseOut] {
            let mut timeline = MotionTimeline::with_capacity(1);
            timeline.set_motion(MotionSection {
                window_easing: easing,
                reflow_or_swap_ms: 180,
                compositor_slides: true,
                ..Default::default()
            });
            let target = TrackTarget {
                window,
                start,
                end,
                native_scale: true,
            };
            timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[target]);
            timeline.defer_launch(0);
            let mut frames = Vec::new();
            timeline.evaluate_frame(90_000_000, &mut frames);
            assert_eq!(frames[0].pose, start);
            timeline.launch_deferred(140_000_000);
            let timing = timeline.track_resize_timing(window).unwrap();
            let mut last = start.rect;
            for ms in 0..=180 {
                timeline.evaluate_frame((140 + ms) * 1_000_000, &mut frames);
                let p = frames[0].pose.rect;
                assert_eq!((p.right(), p.bottom()), (2848, 1768));
                assert!((1354..=2729).contains(&p.width));
                assert!((857..=1736).contains(&p.height));
                // Both edges approach their target without ever turning back.
                let closer =
                    |now: i32, then: i32, end: i32| now.abs_diff(end) <= then.abs_diff(end);
                assert!(closer(p.x, last.x, end.rect.x) && closer(p.y, last.y, end.rect.y));
                let t = ms as f64 / 180.;
                let position = if easing == Easing::Linear {
                    t
                } else {
                    timing.sample(t)
                };
                let expected = Pose::interpolate(start, end, position).rect;
                assert_eq!(p, expected);
                last = p;
            }
            assert_eq!(last, end.rect);
            timeline.start_or_retarget(2, 350_000_000, TransitionKind::ReflowOrSwap, &[target]);
            timeline.sync_composed_pose(440_000_000, 440_000_000);
            timeline.start_or_retarget(
                3,
                440_000_000,
                TransitionKind::ReflowOrSwap,
                &[TrackTarget {
                    start: end,
                    end: start,
                    ..target
                }],
            );
            let mid = timeline.slide_targets().next().unwrap().start.rect;
            assert_eq!(
                mid,
                Pose::interpolate(start, end, timing.sample(0.5)).rect,
                "a reversal must start from the frame on screen"
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn mixed_reflow_keeps_the_shared_edge_aligned() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 240,
        ..Default::default()
    });
    let track = |id, from, to| TrackTarget {
        window: WindowId(id),
        start: Pose::opaque(from),
        end: Pose::opaque(to),
        native_scale: true,
    };
    timeline.start_or_retarget(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[
            track(1, Rect::new(600, 0, 600, 450), Rect::new(0, 300, 1200, 300)),
            track(
                2,
                Rect::new(0, 450, 1200, 450),
                Rect::new(0, 600, 1200, 300),
            ),
        ],
    );
    let mut frames = Vec::new();
    for ms in 0..=240 {
        timeline.evaluate_frame(ms * 1_000_000, &mut frames);
        assert_eq!(frames[0].pose.rect.bottom(), frames[1].pose.rect.top());
    }
}

#[cfg(windows)]
#[test]
fn sync_composed_pose_uses_per_track_duration_without_jumping_finished_sibling() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Linear,
        reflow_or_swap_ms: 180,
        ..Default::default()
    });
    let sibling_start = Pose::opaque(Rect::new(0, 0, 500, 800));
    let sibling_end = Pose::opaque(Rect::new(0, 0, 1000, 800));
    let closing_start = Pose::opaque(Rect::new(500, 0, 500, 800));
    let closing_end = Pose::new(Rect::new(550, 50, 400, 700), 0);

    // Timeline spans 1000 ms for the closing preview while the sibling reflows in 180 ms.
    timeline.start_timed(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[
            TrackTarget {
                window: WindowId(1),
                start: sibling_start,
                end: sibling_end,
                native_scale: true,
            },
            TrackTarget {
                window: WindowId(2),
                start: closing_start,
                end: closing_end,
                native_scale: false,
            },
        ],
        1000,
    );
    timeline.set_track_duration_ns(WindowId(1), 180_000_000);

    // At 300 ms, the 180 ms sibling is already finished while the 1000 ms close is at 30%.
    timeline.sync_composed_pose(300_000_000, 300_000_000);
    assert_eq!(timeline.track_pose(WindowId(1)), Some(sibling_end));
    assert!((timeline.track_progress(WindowId(1)) - 1.0).abs() < 1e-6);
    assert!(timeline.track_progress(WindowId(2)) < 0.5);

    // Redirecting at 300 ms must start the sibling from its finished pose, not jump back to 30%.
    let next_end = Pose::opaque(Rect::new(0, 0, 600, 800));
    timeline.start_timed(
        2,
        300_000_000,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: WindowId(1),
            start: sibling_end,
            end: next_end,
            native_scale: true,
        }],
        180,
    );
    let redirected = timeline.slide_targets().next().unwrap();
    assert_eq!(redirected.start, sibling_end);
    assert_eq!(redirected.end, next_end);

    // Explicitly snapped instant tracks expose `is_instant` so compositor retargeting snaps them.
    timeline.snap_instant(|w| w == WindowId(1));
    assert!(timeline.is_instant(WindowId(1)));
    assert_eq!(timeline.track_pose(WindowId(1)), Some(next_end));
}

#[test]
fn bezier_linear_matches_linear_preset() {
    let curve = Easing::bezier(0.0, 0.0, 1.0, 1.0).unwrap();
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    for tick in 0..=1000 {
        let t = f64::from(tick) / 1000.0;
        assert!(
            (curve.sample(t) - Easing::Linear.sample(t)).abs() < 1e-5,
            "sample mismatch at {t}"
        );
        assert!(
            (curve.derivative(t) - Easing::Linear.derivative(t)).abs() < 1e-5,
            "derivative mismatch at {t}"
        );
    }
}

#[test]
fn bezier_glide_matches_glide_preset() {
    let curve = Easing::bezier(0.28, 0.0, 0.25, 1.0).unwrap();
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    assert_eq!(curve.derivative(0.0), 0.0);
    assert_eq!(curve.derivative(1.0), 0.0);
    for tick in 0..=1000 {
        let t = f64::from(tick) / 1000.0;
        assert!(
            (curve.sample(t) - Easing::Glide.sample(t)).abs() < 1e-4,
            "sample mismatch at {t}"
        );
        assert!(
            (curve.derivative(t) - Easing::Glide.derivative(t)).abs() < 1e-4,
            "derivative mismatch at {t}"
        );
    }
}

#[test]
fn bezier_smooth_matches_smooth_preset() {
    let curve = Easing::bezier(1.0 / 3.0, 1.0, 2.0 / 3.0, 1.0).unwrap();
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    for tick in 0..=1000 {
        let t = f64::from(tick) / 1000.0;
        assert!(
            (curve.sample(t) - Easing::Smooth.sample(t)).abs() < 1e-3,
            "sample mismatch at {t}"
        );
        assert!(
            (curve.derivative(t) - Easing::Smooth.derivative(t)).abs() < 1e-3,
            "derivative mismatch at {t}"
        );
    }
}

#[test]
fn bezier_overshoot_spring_overshoots_and_matches_finite_differences() {
    let curve = Easing::bezier(0.34, 1.56, 0.64, 1.0).unwrap();
    assert_eq!(curve.sample(-0.5), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(1.5), 1.0);
    assert!(curve.derivative(0.0).is_finite());
    assert!(curve.derivative(1.0).is_finite());

    let mut max_y = f64::NEG_INFINITY;
    for tick in 1..1000 {
        let t = f64::from(tick) / 1000.0;
        let value = curve.sample(t);
        let deriv = curve.derivative(t);
        assert!(value.is_finite(), "non-finite sample at {t}");
        assert!(deriv.is_finite(), "non-finite derivative at {t}");
        max_y = max_y.max(value);

        let h = 1e-6;
        let fd = (curve.sample(t + h) - curve.sample(t - h)) / (2.0 * h);
        assert!(
            (deriv - fd).abs() < 1e-4,
            "derivative {deriv} != fd {fd} at {t}"
        );
    }
    assert!(max_y > 1.0, "expected mid-curve overshoot, got {max_y}");
}

#[test]
fn bezier_degenerate_and_steep_curves_stay_finite() {
    let samples = [
        -1.0,
        0.0,
        1e-6,
        1e-4,
        1e-3,
        1.0 - 1e-3,
        1.0 - 1e-4,
        1.0 - 1e-6,
        1.0,
        2.0,
        f64::NAN,
    ];
    for (x1, y1, x2, y2) in [
        (0.0, 0.0, 0.0, 1.0),
        (1.0, 0.0, 1.0, 1.0),
        (0.0, 1.0, 1.0, 0.0),
    ] {
        let curve = Easing::bezier(x1, y1, x2, y2).unwrap();
        assert_eq!(curve.sample(0.0), 0.0);
        assert_eq!(curve.sample(1.0), 1.0);
        for t in samples
            .into_iter()
            .chain((1..1000).map(|tick| f64::from(tick) / 1000.0))
        {
            let value = curve.sample(t);
            let deriv = curve.derivative(t);
            assert!(
                value.is_finite(),
                "non-finite sample for ({x1}, {y1}, {x2}, {y2}) at {t}"
            );
            assert!(
                deriv.is_finite() && (-50.0..=50.0).contains(&deriv),
                "invalid derivative {deriv} for ({x1}, {y1}, {x2}, {y2}) at {t}"
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn bezier_reshapes_preserve_custom_curve_and_start_frame_policy() {
    let spring = Easing::bezier(0.34, 1.56, 0.64, 1.0).unwrap();
    let glide = Easing::bezier(0.28, 0.0, 0.25, 1.0).unwrap();
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 1000, 1200)),
        end: Pose::opaque(Rect::new(0, 0, 1400, 800)),
        native_scale: true,
    };
    for (curve, expect_start_frame) in [(spring, false), (glide, true)] {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: curve,
            reflow_or_swap_ms: 260,
            ..Default::default()
        });
        timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[track]);
        assert_eq!(timeline.needs_start_frame(), expect_start_frame);
        let timing = timeline.resize_timing().unwrap();
        for shrinking in [false, true] {
            let axis = timing.with_reshape_axis(shrinking);
            for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
                assert_eq!(axis.sample(t), curve.sample(t));
                assert_eq!(axis.derivative(t), curve.derivative(t));
            }
        }
    }
}

#[test]
fn pose_interpolate_preserves_bezier_overshoot() {
    let curve = Easing::bezier(0.34, 1.56, 0.64, 1.0).unwrap();
    let y = curve.sample(0.5);
    assert!(y > 1.0, "expected overshoot at t=0.5, got {y}");
    let start = Pose::opaque(Rect::new(0, 0, 500, 400));
    let end = Pose::opaque(Rect::new(1000, 0, 500, 400));
    let pose = Pose::interpolate(start, end, y);
    let expected_x = (1000.0 * y).round() as i32;
    assert_eq!(pose.rect.x, expected_x);
    assert!(pose.rect.x > 1000);
    assert_eq!(pose.rect.width, 500);
    assert_eq!(pose.rect.height, 400);
    assert_eq!(pose.alpha, 255);
}

#[test]
fn pose_interpolate_anticipation_stays_finite_and_non_empty() {
    let start = Pose::new(Rect::new(100, 100, 400, 300), 0);
    let end = Pose::new(Rect::new(300, 200, 800, 600), 255);
    let pose = Pose::interpolate(start, end, -0.35);
    assert!(pose.rect.x < start.rect.x);
    assert!(pose.rect.y < start.rect.y);
    assert!(pose.rect.width >= 1 && pose.rect.height >= 1);
    assert_eq!(pose.alpha, 0);

    let extreme = Pose::interpolate(start, end, -10.0);
    assert!(extreme.rect.width >= 1 && extreme.rect.height >= 1);
    assert_eq!(extreme.alpha, 0);
}

#[test]
fn pose_interpolate_shrinking_overshoot_clamps_size_and_alpha() {
    let start = Pose::new(Rect::new(0, 0, 1000, 800), 255);
    let end = Pose::new(Rect::new(450, 350, 100, 100), 0);
    let pose = Pose::interpolate(start, end, 2.0);
    assert!(pose.rect.width >= 1 && pose.rect.height >= 1);
    assert_eq!(pose.alpha, 0);

    let fade_in = Pose::interpolate(end, start, 2.0);
    assert!(fade_in.rect.width >= 1 && fade_in.rect.height >= 1);
    assert_eq!(fade_in.alpha, 255);

    let huge_pos = Pose::interpolate(start, end, 1e20);
    assert!(huge_pos.rect.width >= 1 && huge_pos.rect.height >= 1);
    let huge_neg = Pose::interpolate(start, end, -1e20);
    assert!(huge_neg.rect.width >= 1 && huge_neg.rect.height >= 1);
}

#[test]
fn pose_interpolate_boundary_and_non_finite_progress() {
    let start = Pose::new(Rect::new(10, 20, 300, 200), 32);
    let end = Pose::new(Rect::new(400, 500, 600, 400), 220);
    assert_eq!(Pose::interpolate(start, end, 0.0), start);
    assert_eq!(Pose::interpolate(start, end, -0.0), start);
    assert_eq!(Pose::interpolate(start, end, 1.0), end);
    assert_eq!(Pose::interpolate(start, end, f64::NAN), end);
    assert_eq!(Pose::interpolate(start, end, f64::INFINITY), end);
    assert_eq!(Pose::interpolate(start, end, f64::NEG_INFINITY), end);
}

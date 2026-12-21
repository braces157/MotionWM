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
        timeline.defer_launch(Some(500_000_000));
        timeline.remove_source(WindowId(1));
        assert_eq!(timeline.deferred_started_ns(), Some(0));
        assert_eq!(timeline.scheduled_end_ms(), Some(500));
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
        assert_eq!(timeline.deferred_started_ns(), None);
        assert_eq!(timeline.track_count(), 0);
        assert_eq!(
            timeline.evaluate_frame(320_000_000, &mut frame),
            FrameStatus::Idle
        );
        assert!(frame.is_empty());
    }

    timeline.start_timed(2, 0, TransitionKind::ReflowOrSwap, &targets, 200);
    timeline.defer_launch(None);
    timeline.start_timed(3, 10_000_000, TransitionKind::ReflowOrSwap, &targets, 100);
    timeline.launch_deferred_with_duration(50_000_000, 200_000_000);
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
    timeline.defer_launch(None);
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
fn cold_close_compression_is_linear_and_bounded() {
    for (wait_ms, expected_ns) in [
        (0, 260_000_000),
        (100, 260_000_000),
        (120, 260_000_000),
        (285, 216_666_667),
        (450, 173_333_333),
        (700, 173_333_333),
    ] {
        let duration = |ns| compressed_cold_close_duration_ns(ns, wait_ms * 1_000_000);
        assert_eq!(duration(260_000_000), expected_ns);
        assert_eq!(duration(80_000_000), 80_000_000);
        assert_eq!(duration(0), 0);
    }
    assert_eq!(
        compressed_cold_close_duration_ns(200_000_000, u64::MAX),
        150_000_000
    );
}

#[test]
fn deferred_launch_overrides_duration_only_once_and_preserves_zero_override() {
    for (override_ns, visible_ns) in [(170_000_000, 170_000_000), (0, 260_000_000)] {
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
        timeline.defer_launch(None);
        assert_eq!(timeline.deferred_started_ns(), Some(10_000_000));
        let launch = 460_000_000;
        timeline.launch_deferred_with_duration(launch, override_ns);
        assert_eq!(timeline.deferred_started_ns(), None);
        timeline.launch_deferred_with_duration(launch + 1, 1);
        let mut frame = Vec::new();
        timeline.evaluate_frame(launch, &mut frame);
        assert_eq!(frame[0].pose, target.start);
        assert!(matches!(
            timeline.evaluate_frame(launch + visible_ns - 1, &mut frame),
            FrameStatus::Active { .. }
        ));
        assert!(matches!(
            timeline.evaluate_frame(launch + visible_ns, &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, target.end);
    }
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
        timeline.defer_launch(Some(720_000_000));
        assert_eq!(timeline.scheduled_end_ms(), Some(720));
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
fn native_reflow_keeps_the_outer_corner_fixed_through_reversal() {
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
            timeline.defer_launch(None);
            let mut frames = Vec::new();
            timeline.evaluate_frame(90_000_000, &mut frames);
            assert_eq!(frames[0].pose, start);
            timeline.launch_deferred(140_000_000);
            timeline.use_native_reflow();
            let timing = timeline.track_resize_timing(window).unwrap();
            let mut last = start.rect;
            for ms in 0..=180 {
                timeline.evaluate_frame((140 + ms) * 1_000_000, &mut frames);
                let p = frames[0].pose.rect;
                assert_eq!((p.right(), p.bottom()), (2848, 1768));
                if ms > 0 && ms < 180 {
                    assert!((1355..2729).contains(&p.width));
                    assert!((858..1736).contains(&p.height));
                }
                if ms != 0 {
                    assert_ne!(p.x, last.x);
                    assert_ne!(p.y, last.y);
                }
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
            timeline.use_native_reflow();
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
            assert_eq!(mid, Rect::new(807, 472, 2041, 1296));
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
    timeline.use_native_reflow();
    let mut frames = Vec::new();
    for ms in 0..=240 {
        timeline.evaluate_frame(ms * 1_000_000, &mut frames);
        assert_eq!(frames[0].pose.rect.bottom(), frames[1].pose.rect.top());
    }
}

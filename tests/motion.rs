use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use motionwm::layout::{Rect, WindowId};
use motionwm::render::composition::CompositionTree;
use motionwm::render::d3d11::D3d11Context;
use motionwm::timeline::{
    CadenceReport, EvaluatedTrack, FrameStatus, MotionTimeline, Pose, TrackTarget, TransitionKind,
    compute_desktop_background_crop, compute_visible_crop, ease_out_motion,
};

struct CountingAllocator;

thread_local! {
    static COUNTING_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn is_counting_this_thread() -> bool {
    COUNTING_THIS_THREAD.try_with(Cell::get).unwrap_or(false)
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if is_counting_this_thread() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if is_counting_this_thread() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[test]
fn easing_endpoints_monotonic_and_fast_initial_response() {
    assert_eq!(ease_out_motion(0.0), 0.0);
    assert_eq!(ease_out_motion(1.0), 1.0);
    assert_eq!(ease_out_motion(-0.5), 0.0);
    assert_eq!(ease_out_motion(1.5), 1.0);

    let mut prev = 0.0;
    for i in 1..=100 {
        let cur = ease_out_motion(i as f64 / 100.0);
        assert!(cur >= prev, "non-monotonic ease at step {i}");
        prev = cur;
    }
    // Covers most distance early (43pr / Hyprland reference).
    assert!(ease_out_motion(0.25) > 0.45);
}

#[test]
fn opening_popin_is_87_percent_and_retargeting_reverses_from_visible_position() {
    let target = Rect::new(119, 32, 2729, 1736);
    let popin = Pose::enter_popin(target);
    assert_eq!(popin.alpha, 0);
    // 87% of 2729 is ~2374 px
    assert!((popin.rect.width as f64 / target.width as f64 - 0.87).abs() < 0.01);

    let mut tl = MotionTimeline::with_capacity(8);
    let mut frame: Vec<EvaluatedTrack> = Vec::with_capacity(8);
    let left_rect = Rect::new(119, 32, 1354, 1736);
    let right_rect = Rect::new(1494, 32, 1354, 1736);

    tl.start_or_retarget(
        1,
        0,
        TransitionKind::MoveAndFollow,
        &[TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(left_rect),
            end: Pose::opaque(right_rect),
            native_scale: true,
        }],
    );

    // Sample partway through motion.
    let duration_ms = TransitionKind::MoveAndFollow.duration_ms();
    let status = tl.evaluate_frame(60_000_000, &mut frame);
    assert!(matches!(status, FrameStatus::Active { .. }));
    let mid_x = frame[0].pose.rect.x;
    assert!(mid_x > left_rect.x && mid_x < right_rect.x);

    // Rapid reversal back toward left_rect at 60 ms must start from mid_x immediately!
    tl.start_or_retarget(
        2,
        60_000_000,
        TransitionKind::MoveAndFollow,
        &[TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(right_rect), // ignored because WindowId(1) is already active
            end: Pose::opaque(left_rect),
            native_scale: true,
        }],
    );

    tl.evaluate_frame(60_000_000, &mut frame);
    assert_eq!(frame[0].pose.rect.x, mid_x);

    // Next frame moves back toward left_rect with zero stale forward jump.
    tl.evaluate_frame(70_000_000, &mut frame);
    assert!(frame[0].pose.rect.x < mid_x);

    // Completion lands on exact target.
    let end_status = tl.evaluate_frame(60_000_000 + duration_ms * 1_000_000, &mut frame);
    assert!(matches!(end_status, FrameStatus::Completed { .. }));
    assert_eq!(frame[0].pose.rect, left_rect);
    assert!(!tl.is_active());
}

#[test]
fn default_motion_matches_the_hyprland_preset_curve_and_durations() {
    use motionwm::config::{Easing, MotionConfig, MotionSection};

    let config = MotionConfig::from_toml_str("").unwrap();
    assert_eq!(config.motion, MotionSection::DEFAULT);
    assert_eq!(config.motion.workspace_easing, Easing::Hyprland);
    assert_eq!(config.motion.window_easing, Easing::Hyprland);

    // config.example.toml is the documented Hyprland preset; defaults must not drift.
    let example = MotionConfig::load_file(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/config.example.toml"
    )))
    .unwrap();
    assert_eq!(example.motion.workspace_easing, Easing::Hyprland);
    assert_eq!(example.motion.window_easing, Easing::Hyprland);
    assert_eq!(
        example.motion.workspace_switch_ms,
        config.motion.workspace_switch_ms
    );
    assert_eq!(
        example.motion.move_and_follow_ms,
        config.motion.move_and_follow_ms
    );
    assert_eq!(
        example.motion.monitor_transfer_ms,
        config.motion.monitor_transfer_ms
    );
    assert_eq!(example.motion.open_ms, config.motion.open_ms);
    assert_eq!(
        example.motion.small_adjustment_ms,
        config.motion.small_adjustment_ms
    );
    assert_eq!(
        example.motion.reflow_or_swap_ms,
        config.motion.reflow_or_swap_ms
    );
    for (kind, expected_ms) in [
        (TransitionKind::WorkspaceSwitch, 165),
        (TransitionKind::MoveAndFollow, 145),
        (TransitionKind::MonitorTransfer, 220),
        (TransitionKind::Open, 170),
        (TransitionKind::SmallAdjustment, 75),
        (TransitionKind::ReflowOrSwap, 180),
    ] {
        assert_eq!(kind.duration_ms(), expected_ms);
    }

    // Hyprland easeOutQuart: 1 - (1 - t)^4, derivative 4 * (1 - t)^3.
    let curve = config.motion.window_easing;
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    assert!((curve.sample(0.25) - 0.683_593_75).abs() < 1e-12);
    assert!((curve.sample(0.5) - 0.9375).abs() < 1e-12);
    assert!((curve.sample(0.75) - 0.996_093_75).abs() < 1e-12);
    let mut previous = 0.0;
    for step in 1..1000 {
        let t = f64::from(step) / 1000.0;
        let value = curve.sample(t);
        assert!(
            previous < value && value < 1.0,
            "non-monotonic hyprland curve at {t}"
        );
        let slope = (curve.sample(t + 1e-6) - curve.sample(t - 1e-6)) / 2e-6;
        assert!(slope > 0.0, "hyprland curve stalled at {t}");
        assert!(
            (slope - 4.0 * (1.0 - t).powi(3)).abs() < 1e-5,
            "hyprland derivative mismatch at {t}: {slope}"
        );
        previous = value;
    }

    // The default timeline uses that curve and finishes at the new deadline.
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 100, 100)),
        end: Pose::opaque(Rect::new(1000, 0, 100, 100)),
        native_scale: false,
    };
    let mut timeline = MotionTimeline::with_capacity(1);
    let mut frame = Vec::new();
    timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[track]);
    timeline.evaluate_frame(82_500_000, &mut frame);
    assert_eq!(
        frame[0].pose,
        Pose::interpolate(track.start, track.end, curve.sample(0.5))
    );
    assert!(matches!(
        timeline.evaluate_frame(164_000_000, &mut frame),
        FrameStatus::Active { .. }
    ));
    assert!(matches!(
        timeline.evaluate_frame(165_000_000, &mut frame),
        FrameStatus::Completed { .. }
    ));
    assert_eq!(frame[0].pose, track.end);
}

#[test]
fn edge_clipping_and_native_scale_crop_preserve_text_proportions() {
    let overlay_primary = Rect::new(119, 32, 2729, 1736);
    let overlay_portrait = Rect::new(-1012, 20, 992, 1880);

    // 1. Growing tile with native_scale=true keeps 1:1 width/height (zero text stretch).
    let animated_grown = Rect::new(119, 32, 2729, 1736);
    let crop = compute_visible_crop(animated_grown, overlay_primary, 1354, 1736, true).unwrap();
    assert_eq!(crop.source_crop.width, 1354);
    assert_eq!(crop.destination_local.width, 1354);
    assert_eq!(crop.source_crop.height, 1736);
    assert_eq!(crop.destination_local.height, 1736);

    // 2. Shrinking tile with native_scale=true crops cleanly instead of squashing text.
    let animated_shrunk = Rect::new(119, 32, 666, 1736);
    let crop_s = compute_visible_crop(animated_shrunk, overlay_primary, 1354, 1736, true).unwrap();
    assert_eq!(crop_s.destination_local.width, 666);
    assert_eq!(crop_s.source_crop.width, 666);

    // 3. Clipping on every edge (left, right, top, bottom) including negative X portrait.
    let half_left = Rect::new(-1500, 20, 992, 1880);
    let clip_left = compute_visible_crop(half_left, overlay_portrait, 992, 1880, false).unwrap();
    assert_eq!(clip_left.destination_local.x, 0);
    assert_eq!(clip_left.destination_local.width, 504);
    assert_eq!(clip_left.source_crop.width, 504);

    // 4. Completely off-screen returns None (clean hide, no invalid DWM rect).
    let offscreen = Rect::new(4000, 32, 1354, 1736);
    assert!(compute_visible_crop(offscreen, overlay_primary, 1354, 1736, false).is_none());

    // 5. Stationary Explorer desktop crop across virtual desktop starting at x = -1080.
    let shell = Rect::new(-1080, 0, 3960, 1920);
    let bg_portrait = compute_desktop_background_crop(shell, overlay_portrait).unwrap();
    assert_eq!(bg_portrait.source_crop, Rect::new(68, 20, 992, 1880));
    assert_eq!(bg_portrait.destination_local, Rect::new(0, 0, 992, 1880));
}

#[test]
fn disappearing_source_is_removed_immediately() {
    let mut tl = MotionTimeline::with_capacity(4);
    let mut frame = Vec::with_capacity(4);
    tl.start_or_retarget(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[
            TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(Rect::new(119, 32, 1354, 1736)),
                end: Pose::opaque(Rect::new(119, 32, 2729, 1736)),
                native_scale: false,
            },
            TrackTarget {
                window: WindowId(2),
                start: Pose::opaque(Rect::new(1494, 32, 1354, 1736)),
                end: Pose::opaque(Rect::new(1494, 32, 1354, 1736)),
                native_scale: false,
            },
        ],
    );

    tl.remove_source(WindowId(2));
    assert_eq!(tl.track_count(), 1);
    tl.evaluate_frame(50_000_000, &mut frame);
    assert_eq!(frame.len(), 1);
    assert_eq!(frame[0].window, WindowId(1));

    tl.remove_source(WindowId(1));
    assert!(!tl.is_active());
}

#[test]
fn zero_steady_state_heap_allocations_during_warmed_frames() {
    let mut tl = MotionTimeline::with_capacity(8);
    let mut frame: Vec<EvaluatedTrack> = Vec::with_capacity(8);
    let targets: [TrackTarget; 4] = [
        TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(119, 32, 666, 1736)),
            end: Pose::opaque(Rect::new(119, 32, 895, 1736)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(2),
            start: Pose::opaque(Rect::new(806, 32, 666, 1736)),
            end: Pose::opaque(Rect::new(1035, 32, 896, 1736)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(3),
            start: Pose::opaque(Rect::new(1493, 32, 667, 1736)),
            end: Pose::opaque(Rect::new(1952, 32, 896, 1736)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(4),
            start: Pose::enter_popin(Rect::new(2181, 32, 667, 1736)),
            end: Pose::opaque(Rect::new(2181, 32, 667, 1736)),
            native_scale: true,
        },
    ];

    // Warm once.
    tl.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &targets);
    let _ = tl.evaluate_frame(8_333_333, &mut frame);

    // Measure 1,000 warmed frame evaluations + retargets on this thread only.
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING_THIS_THREAD.with(|c| c.set(true));
    for step in 0..1_000u64 {
        if step % 60 == 0 {
            tl.start_or_retarget(
                step + 2,
                step * 8_333_333,
                TransitionKind::ReflowOrSwap,
                &targets,
            );
        }
        let _ = tl.evaluate_frame(step * 8_333_333 + 4_000_000, &mut frame);
    }
    COUNTING_THIS_THREAD.with(|c| c.set(false));
    let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(
        allocs, 0,
        "expected ZERO steady-state Rust heap allocations on warmed animation path, observed {allocs}"
    );
}

#[test]
fn cadence_report_separates_submission_and_presentation_and_checks_120hz_budget() {
    // 120 Hz = 8.333 ms per frame; 1.5 intervals = 12.5 ms.
    let sub: Vec<u64> = (0..120).map(|i| i * 8_333_333).collect();
    let report_no_pres = CadenceReport::analyze(120.0, &sub, None);
    assert!(report_no_pres.presentation_gaps_ms.is_none());
    assert!(report_no_pres.meets_1_percent_budget().is_none());
    assert_eq!(report_no_pres.submission_over_1_5x_pct, 0.0);

    let mut pres = sub.clone();
    // Inject one 15 ms dropped frame out of 119 intervals (0.84% <= 1% -> PASS).
    for ts in pres.iter_mut().skip(50) {
        *ts += 7_000_000;
    }
    let report_with_pres = CadenceReport::analyze(120.0, &sub, Some(&pres));
    assert_eq!(report_with_pres.meets_1_percent_budget(), Some(true));
    assert!(report_with_pres.presentation_worst_ms.unwrap() > 15.0);
}

#[cfg(windows)]
#[test]
fn headless_d3d11_and_directcomposition_device_init_and_cleanup() {
    // Creates offscreen D3D11 + DirectComposition device with ZERO visible windows.
    let d3d = D3d11Context::new().expect("create D3D11 device");
    d3d.check_device_healthy().expect("D3D11 device healthy");
    let mut comp = CompositionTree::new(d3d.dxgi_device(), 8).expect("create DirectComposition");
    assert_eq!(comp.pool_len(), 8);
    comp.update_visual_bounds(0, 12.0, 24.0, Some(Rect::new(0, 0, 640, 480)))
        .expect("update visual bounds");
    comp.commit().expect("DirectComposition commit");
    comp.clear_and_release();
}

#[test]
fn a_finished_slide_does_not_override_a_new_entry_pose() {
    let mut timeline = MotionTimeline::with_capacity(1);
    let target = Pose::opaque(Rect::new(119, 32, 2729, 1736));
    let mut track = TrackTarget {
        window: WindowId(1),
        start: target,
        end: target.shifted(-2757, 0),
        native_scale: false,
    };
    let mut frame = Vec::new();
    timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[track]);
    timeline.evaluate_frame(500_000_000, &mut frame);
    track.start = target.shifted(2757, 0);
    track.end = target;
    timeline.start_or_retarget(2, 700_000_000, TransitionKind::WorkspaceSwitch, &[track]);
    timeline.evaluate_frame(700_000_000, &mut frame);
    assert_eq!(frame[0].pose, track.start);
}

#[test]
fn independent_workspace_and_window_curves_sample_the_configured_timeline() {
    use motionwm::config::MotionConfig;
    let config = MotionConfig::from_toml_str(
        r#"
        [motion]
        workspace_easing = "linear"
        window_easing = "smooth"
        workspace_switch_ms = 100
        open_ms = 100
    "#,
    )
    .unwrap();
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 100, 100)),
        end: Pose::opaque(Rect::new(800, 0, 100, 100)),
        native_scale: false,
    };
    let mut timeline = MotionTimeline::with_capacity(1);
    let mut frame = Vec::new();
    timeline.set_motion(config.motion);
    timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[track]);
    timeline.evaluate_frame(50_000_000, &mut frame);
    assert_eq!(frame[0].pose.rect.x, 400);
    timeline.start_or_retarget(2, 51_000_000, TransitionKind::Open, &[track]);
    timeline.evaluate_frame(51_000_000, &mut frame);
    assert_eq!(frame[0].pose.rect.x, 400, "retarget jumped to a new pose");
    timeline.evaluate_frame(101_000_000, &mut frame);
    assert_eq!(frame[0].pose.rect.x, 750);
    timeline.evaluate_frame(151_000_000, &mut frame);
    assert_eq!(frame[0].pose, track.end);
}

#[test]
fn legacy_motion_settings_keep_original_easing_and_invalid_motion_is_rejected() {
    use motionwm::config::{Easing, MotionConfig, MotionSection};
    let config = MotionConfig::from_toml_str("[motion]\nopen_ms = 0").unwrap();
    assert_eq!(
        config.motion,
        MotionSection {
            open_ms: 0,
            ..MotionSection::default()
        }
    );
    assert_eq!(config.motion.window_easing, Easing::Hyprland);
    assert_eq!(config.motion.workspace_easing, Easing::Hyprland);
    let legacy = MotionConfig::from_toml_str(
        "[motion]\nwindow_easing = 'ease_out'\nworkspace_easing = 'ease_out'",
    )
    .unwrap();
    for i in 0..=100 {
        let t = f64::from(i) / 100.0;
        assert_eq!(legacy.motion.window_easing.sample(t), ease_out_motion(t));
        assert_eq!(legacy.motion.workspace_easing.sample(t), ease_out_motion(t));
    }
    for curve in [
        Easing::EaseOut,
        Easing::Smooth,
        Easing::Linear,
        Easing::Glide,
        Easing::Hyprland,
    ] {
        assert_eq!(curve.sample(-1.0), 0.0);
        assert_eq!(curve.sample(2.0), 1.0);
        for i in 0..100 {
            let t = f64::from(i) / 100.0;
            assert!(curve.sample(t) <= curve.sample(t + 0.01));
        }
    }
    for invalid in [
        "window_easing = 'bounce'",
        "workspace_easing = 12",
        "workspace_easng = 'smooth'",
        "monitor_transfer_ms = -1",
        "workspace_switch_ms = 2001",
    ] {
        assert!(
            MotionConfig::from_toml_str(&format!("[motion]\n{invalid}")).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn interrupted_workspace_strip_redirects_smoothly_at_both_refresh_rates() {
    use motionwm::config::{Easing, MotionSection};

    const WIDTH: i32 = 2757;
    let slide = TransitionKind::WorkspaceSwitch;
    // These velocity bounds were measured against the legacy ease-out curve
    // over a 500 ms workspace switch; keep that curve explicit here.
    let legacy = MotionSection {
        workspace_easing: Easing::EaseOut,
        workspace_switch_ms: 500,
        ..MotionSection::DEFAULT
    };
    let duration = legacy.workspace_switch_ms * 1_000_000;
    let pose = |x| Pose::opaque(Rect::new(x, 32, 2729, 1736));
    let strip = |end| {
        [0, 1].map(|i| TrackTarget {
            window: WindowId(i as u32),
            start: pose(i * WIDTH),
            end: pose((i + end) * WIDTH),
            native_scale: false,
        })
    };
    for hz in [60, 120] {
        let dt = 1_000_000_000 / hz;
        let peak = (WIDTH as f64 * 3.5 * dt as f64 / duration as f64).ceil() as i32;
        for direction in [-1, 1] {
            for reverse in [false, true] {
                for step in [1, 3, 6, 9, 12, 15, 18, 21] {
                    let mut tl = MotionTimeline::with_capacity(2);
                    tl.set_motion(legacy);
                    let mut frame = Vec::with_capacity(2);
                    tl.start_or_retarget(1, 0, slide, &strip(direction));
                    let now = step * dt;
                    tl.evaluate_frame(now - dt, &mut frame);
                    let before = frame[0].pose.rect.x;
                    tl.evaluate_frame(now, &mut frame);
                    let start = frame[0].pose.rect.x;
                    let target = if reverse { 0 } else { 2 * direction };
                    tl.start_or_retarget(2, now, slide, &strip(target));
                    tl.evaluate_frame(now, &mut frame);
                    assert_eq!(start, frame[0].pose.rect.x);

                    let mut prev = start;
                    for tick in 1..=duration.div_ceil(dt) {
                        tl.evaluate_frame(now + (tick * dt).min(duration), &mut frame);
                        let x = frame[0].pose.rect.x;
                        assert_eq!(frame[1].pose.rect.x - x, WIDTH);
                        let delta = x - prev;
                        assert!(delta.abs() <= peak);
                        assert!(delta * (target * WIDTH - start).signum() >= 0);
                        if tick == 1 {
                            assert_ne!(delta, 0);
                            if reverse {
                                assert!(delta.abs() <= if hz == 120 { 4 } else { 12 });
                            } else {
                                // A displacement difference scales with the squared tick length.
                                let acceleration =
                                    (delta - (start - before)).abs() * (hz * hz) as i32;
                                assert!(acceleration <= 8 * 120 * 120);
                            }
                        }
                        prev = x;
                    }
                    assert_eq!(prev, target * WIDTH);
                    assert!(!tl.is_active());
                }
            }
        }
    }
}

#[test]
fn rapid_three_width_slide_never_exceeds_the_normal_launch_speed() {
    use motionwm::config::{Easing, MotionSection};

    const WIDTH: i32 = 2757;
    let kind = TransitionKind::WorkspaceSwitch;
    let slow = MotionSection {
        workspace_easing: Easing::EaseOut,
        workspace_switch_ms: 500,
        ..MotionSection::DEFAULT
    };
    for hz in [60, 120] {
        let dt = 1_000_000_000 / hz;
        // The slope at which each curve starts, the frames between two presses, and how much
        // of the launch speed is allowed. A slide that ends as softly as any other has to be
        // faster on the way. That takes the slow curve above its launch if all presses come
        // within 50 ms, which no hand can do.
        for (motion, slope, gap, allowed) in [
            (MotionSection::DEFAULT, 4.0, 1, 1.0),
            (slow, 3.5, hz / 15, 1.0),
            (slow, 3.5, 1, 1.25),
        ] {
            let duration_ns = motion.workspace_switch_ms * 1_000_000;
            let launch = f64::from(WIDTH) * slope * dt as f64 / duration_ns as f64;
            let step_limit = (launch * allowed).ceil() as i32;
            let mut tl = MotionTimeline::with_capacity(1);
            tl.set_motion(motion);
            let mut frame = Vec::with_capacity(1);
            let pose = |x| Pose::opaque(Rect::new(x, 32, 2729, 1736));
            let mut previous = 0;
            for tick in 0..2 * gap + duration_ns.div_ceil(dt) {
                if tick % gap == 0 && tick / gap < 3 {
                    let press = tick / gap + 1;
                    let target = TrackTarget {
                        window: WindowId(1),
                        start: pose(previous),
                        end: pose(press as i32 * WIDTH),
                        native_scale: false,
                    };
                    tl.start_or_retarget(press, tick * dt, kind, &[target]);
                }
                tl.evaluate_frame((tick + 1) * dt, &mut frame);
                let x = frame[0].pose.rect.x;
                assert!(
                    (0..=step_limit).contains(&(x - previous)),
                    "{hz} Hz, {gap} frames between: step={} limit={step_limit}",
                    x - previous
                );
                previous = x;
            }
            assert_eq!(previous, WIDTH * 3);
        }
    }
}

#[test]
fn continuing_resize_redirect_preserves_incoming_velocity_across_steps() {
    use motionwm::config::{Easing, MotionSection};

    let kind = TransitionKind::SmallAdjustment;
    let duration = kind.duration_ns();

    for easing in [Easing::EaseOut, Easing::Balanced, Easing::Smooth] {
        for hz in [60u64, 120] {
            let dt = 1_000_000_000 / hz;
            let mut tl = MotionTimeline::with_capacity(2);
            tl.set_motion(MotionSection {
                window_easing: easing,
                ..MotionSection::DEFAULT
            });
            let mut frame = Vec::with_capacity(2);

            // Two adjacent panes separated by a 20 px gap; moving the divider right
            // and expanding height together exercises multi-edge resize continuation.
            let left_start = Rect::new(100, 32, 900, 1000);
            let right_start = Rect::new(1020, 32, 1300, 1000);
            let step1_left = Rect::new(100, 32, 1140, 1160);
            let step1_right = Rect::new(1260, 32, 1060, 1160);
            let step2_left = Rect::new(100, 32, 1380, 1320);
            let step2_right = Rect::new(1500, 32, 820, 1320);

            tl.start_or_retarget(
                1,
                0,
                kind,
                &[
                    TrackTarget {
                        window: WindowId(1),
                        start: Pose::opaque(left_start),
                        end: Pose::opaque(step1_left),
                        native_scale: false,
                    },
                    TrackTarget {
                        window: WindowId(2),
                        start: Pose::opaque(right_start),
                        end: Pose::opaque(step1_right),
                        native_scale: false,
                    },
                ],
            );

            // Sample two consecutive frames before the mid-flight redirect.
            let redirect_tick = if hz == 120 { 4 } else { 2 };
            let now = redirect_tick * dt;
            tl.evaluate_frame(now - dt, &mut frame);
            let prev_w = frame[0].pose.rect.width;
            let prev_h = frame[0].pose.rect.height;
            tl.evaluate_frame(now, &mut frame);
            let mid_left = frame[0].pose.rect;
            let mid_right = frame[1].pose.rect;
            let incoming_dw = mid_left.width - prev_w;
            let incoming_dh = mid_left.height - prev_h;
            assert!(incoming_dw > 0 && incoming_dh > 0);
            assert_eq!(mid_right.left() - mid_left.right(), 20);

            // Redirect in the same direction (e.g. repeated Alt+Shift+E resize step).
            tl.start_or_retarget(
                2,
                now,
                kind,
                &[
                    TrackTarget {
                        window: WindowId(1),
                        start: Pose::opaque(step1_left),
                        end: Pose::opaque(step2_left),
                        native_scale: false,
                    },
                    TrackTarget {
                        window: WindowId(2),
                        start: Pose::opaque(step1_right),
                        end: Pose::opaque(step2_right),
                        native_scale: false,
                    },
                ],
            );

            // Immediate sample at redirect timestamp starts at the exact current pose.
            tl.evaluate_frame(now, &mut frame);
            assert_eq!(frame[0].pose.rect, mid_left);
            assert_eq!(frame[1].pose.rect, mid_right);

            // First frame after redirect must carry incoming velocity without stalling
            // or resetting to zero speed.
            tl.evaluate_frame(now + dt, &mut frame);
            let outgoing_dw = frame[0].pose.rect.width - mid_left.width;
            let outgoing_dh = frame[0].pose.rect.height - mid_left.height;
            assert!(
                outgoing_dw > 0 && outgoing_dh > 0,
                "stalled after continuing redirect: easing={easing:?} hz={hz} dw={outgoing_dw} dh={outgoing_dh}"
            );
            let max_accel_px = if hz == 120 { 12 } else { 32 };
            assert!(
                (outgoing_dw - incoming_dw).abs() <= max_accel_px,
                "velocity discontinuity in width: easing={easing:?} hz={hz} in={incoming_dw} out={outgoing_dw}"
            );
            assert!(
                (outgoing_dh - incoming_dh).abs() <= max_accel_px,
                "velocity discontinuity in height: easing={easing:?} hz={hz} in={incoming_dh} out={outgoing_dh}"
            );

            // Remainder of animation progresses monotonically, keeps the 20 px seam locked,
            // and lands on the exact target at deadline.
            let mut last_w = frame[0].pose.rect.width;
            let mut last_h = frame[0].pose.rect.height;
            for tick in 2..=duration.div_ceil(dt) {
                tl.evaluate_frame(now + (tick * dt).min(duration), &mut frame);
                let l = frame[0].pose.rect;
                let r = frame[1].pose.rect;
                assert!(l.width >= last_w && l.width <= step2_left.width);
                assert!(l.height >= last_h && l.height <= step2_left.height);
                assert_eq!(r.left() - l.right(), 20);
                last_w = l.width;
                last_h = l.height;
            }
            assert_eq!(frame[0].pose.rect, step2_left);
            assert_eq!(frame[1].pose.rect, step2_right);
            assert!(!tl.is_active());
        }
    }
}

#[test]
fn reversing_resize_mid_flight_reverses_smoothly_without_stalling_or_overshooting() {
    for kind in [
        TransitionKind::SmallAdjustment,
        TransitionKind::ReflowOrSwap,
    ] {
        let duration = kind.duration_ns();
        let origin = Rect::new(119, 32, 900, 1200);
        let expanded = Rect::new(119, 32, 1700, 1600);

        for hz in [60u64, 120] {
            let dt = 1_000_000_000 / hz;
            for step in [2u64, 4, 8] {
                let now = step * dt;
                // The last pixels take the last quarter.
                if now * 4 >= duration * 3 {
                    continue;
                }
                let mut tl = MotionTimeline::with_capacity(1);
                let mut frame = Vec::with_capacity(1);
                tl.start_or_retarget(
                    1,
                    0,
                    kind,
                    &[TrackTarget {
                        window: WindowId(1),
                        start: Pose::opaque(origin),
                        end: Pose::opaque(expanded),
                        native_scale: false,
                    }],
                );
                tl.evaluate_frame(now, &mut frame);
                let mid = frame[0].pose.rect;
                assert!(mid.width > origin.width && mid.width < expanded.width);

                // Reverse mid-flight back to the original size.
                tl.start_or_retarget(
                    2,
                    now,
                    kind,
                    &[TrackTarget {
                        window: WindowId(1),
                        start: Pose::opaque(expanded),
                        end: Pose::opaque(origin),
                        native_scale: false,
                    }],
                );

                // Starts from exact visible pose at redirect timestamp.
                tl.evaluate_frame(now, &mut frame);
                assert_eq!(frame[0].pose.rect, mid);

                let mut prev = mid;
                for tick in 1..=duration.div_ceil(dt) {
                    tl.evaluate_frame(now + (tick * dt).min(duration), &mut frame);
                    let cur = frame[0].pose.rect;
                    assert!(
                        cur.width <= prev.width && cur.width >= origin.width,
                        "width overshot or bounced: kind={kind:?} hz={hz} step={step} tick={tick} prev={} cur={}",
                        prev.width,
                        cur.width
                    );
                    assert!(
                        cur.height <= prev.height && cur.height >= origin.height,
                        "height overshot or bounced: kind={kind:?} hz={hz} step={step} tick={tick} prev={} cur={}",
                        prev.height,
                        cur.height
                    );
                    if tick == 1 {
                        // Must begin reversing immediately without a 1-frame rounding stall.
                        assert!(
                            cur.width < mid.width,
                            "reversal stalled on first tick: kind={kind:?} hz={hz} step={step} mid={} cur={}",
                            mid.width,
                            cur.width
                        );
                    }
                    prev = cur;
                }
                assert_eq!(prev, origin);
                assert!(!tl.is_active());
            }
        }
    }
}

#[test]
fn zero_steady_state_heap_allocations_during_redirected_resizes() {
    let mut tl = MotionTimeline::with_capacity(8);
    let mut frame: Vec<EvaluatedTrack> = Vec::with_capacity(8);
    let grow = [
        TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(119, 32, 800, 1200)),
            end: Pose::opaque(Rect::new(119, 32, 1400, 1600)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(2),
            start: Pose::opaque(Rect::new(939, 32, 1400, 1200)),
            end: Pose::opaque(Rect::new(1539, 32, 800, 1600)),
            native_scale: false,
        },
    ];
    let shrink = [
        TrackTarget {
            window: WindowId(1),
            start: grow[0].end,
            end: grow[0].start,
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(2),
            start: grow[1].end,
            end: grow[1].start,
            native_scale: false,
        },
    ];

    // Warm once.
    tl.start_or_retarget(1, 0, TransitionKind::SmallAdjustment, &grow);
    let _ = tl.evaluate_frame(8_333_333, &mut frame);

    // Retarget every 4 ticks (~33 ms < 95 ms) so every retarget takes the
    // active window_continuation_slope path with zero heap allocations.
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING_THIS_THREAD.with(|c| c.set(true));
    for step in 1..=600u64 {
        let now = step * 8_333_333;
        if step % 4 == 0 {
            let targets = if (step / 4) % 2 == 0 { &grow } else { &shrink };
            tl.start_or_retarget(step + 1, now, TransitionKind::SmallAdjustment, targets);
        }
        let _ = tl.evaluate_frame(now + 4_000_000, &mut frame);
    }
    COUNTING_THIS_THREAD.with(|c| c.set(false));
    let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(
        allocs, 0,
        "expected ZERO steady-state Rust heap allocations during redirected resizes, observed {allocs}"
    );
}

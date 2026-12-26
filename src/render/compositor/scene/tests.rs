use super::*;

fn test_display(id: &str, primary: bool, work: Rect, dpi: u32, hz: u32) -> DisplayInfo {
    DisplayInfo {
        device_name: id.to_owned(),
        stable_id: id.to_owned(),
        friendly_name: "Test Display".to_owned(),
        is_primary: primary,
        monitor_rect: work,
        work_rect: work,
        dpi_x: dpi,
        dpi_y: dpi,
        scale_percent: (dpi * 100) / 96,
        refresh_hz: Some(hz),
        inner_gap_px: 12,
        outer_gap_px: 8,
        usable_rect_from_work_area: work,
        local_workspaces: [1, 2, 3, 4],
    }
}

#[test]
fn a_counter_or_mark_in_the_title_does_not_make_another_page() {
    let hash = |title: &str| title_hash(&title.encode_utf16().collect::<Vec<_>>());
    for same in [
        "(3) Chat - general",
        "(99+) Chat - general",
        "• Chat - general",
        "• (3) Chat - general",
        "Chat - general 🔔",
        "*Chat - general",
        "Chat* - general",
        "Chat ● - general",
    ] {
        assert_eq!(hash(same), hash("Chat - general"), "{same}");
    }
    assert_ne!(hash("Chat - random"), hash("Chat - general"));
    assert_ne!(hash("общий"), hash("случайный"));
    // Nothing but numbers or marks.
    assert_ne!(hash("2048"), hash("1024"));
    assert_ne!(hash("(3)"), 0);
    assert_ne!(hash("***"), 0);
    assert_eq!(hash(""), 0);
}

/// Someone may share the screen.
#[test]
fn a_title_with_another_number_is_another_page() {
    let hash = |title: &str| title_hash(&title.encode_utf16().collect::<Vec<_>>());
    let titles = [
        "Invoice 101.pdf - Edge",
        "Invoice 202.pdf - Edge",
        "Invoice 10 1.pdf - Edge",
        "Invoice (1).pdf - Edge",
        "Invoice (2).pdf - Edge",
        "Invoice.pdf - Edge",
        "New folder (2)",
        "New folder (3)",
        "notes.c",
        "notes.c++",
        "(draft) notes.c",
    ];
    for (i, one) in titles.iter().enumerate() {
        for other in &titles[i + 1..] {
            assert_ne!(hash(one), hash(other), "{one} / {other}");
        }
    }
}

#[test]
fn hybrid_compositor_initializes_multi_monitor_stages_and_reconfigures_cleanly() {
    let displays = vec![
        test_display(
            "\\\\.\\DISPLAY2",
            false,
            Rect::new(-1022, 10, 1012, 1900),
            120,
            60,
        ),
        test_display(
            "\\\\.\\DISPLAY1",
            true,
            Rect::new(105, 18, 2757, 1764),
            168,
            120,
        ),
    ];
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&displays, origin, HybridCompositorConfig::default())
        .expect("init hybrid compositor on D3D11 + DirectComposition");
    assert!(!comp.is_visible());
    assert!(!comp.has_post_slide_hold());
    assert_eq!(comp.overlay_handles().len(), 2);
    assert_eq!(comp.pool_stats().active_entries, 0);

    comp.set_visible_windows(&[WindowId(1), WindowId(2)]);
    let next_cfg = HybridCompositorConfig {
        rounded_corners: false,
        diagnostics: true,
        ..HybridCompositorConfig::default()
    };
    comp.reconfigure(next_cfg);
    comp.remove_source(WindowId(999), |_| {});
    comp.cancel_and_hide();
    assert!(!comp.is_visible());
    drop(comp);
}

#[test]
fn content_invalidation_schedules_one_idle_warm_without_followup_input() {
    let origin = Instant::now();
    let display = test_display("primary", true, Rect::new(0, 0, 640, 480), 96, 60);
    let mut compositor =
        HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
    compositor.invalidate_user_content(WindowId(1));
    let now = origin.elapsed().as_nanos() as u64;
    assert!(!compositor.cache_warm_due(now));
    assert!(compositor.cache_warm_due(now + 800_000_000));
    compositor.build_warm_cache_targets(&[], now + 800_000_000, Occasion::Idle);
    assert!(!compositor.cache_warm_due(now + 900_000_000));
}

#[test]
fn cross_monitor_capture_event_routes_to_entering_stage_in_both_display_orders() {
    use crate::render::compositor::handoff::TileTransitionShape;

    let enter = TileTransitionShape::MonitorEnter { cached_dest: false };
    let leave = TileTransitionShape::MonitorLeave;

    for (arrival, departure) in [(1, 0), (0, 1)] {
        let stage = (arrival, 42);
        let other = (departure, 42);
        assert!(accepts_capture(stage, stage, true, enter));
        assert!(!accepts_capture(other, other, true, leave));
        assert!(!accepts_capture(stage, other, true, enter));
        assert!(!accepts_capture(stage, (arrival, 41), true, enter));
        assert!(!accepts_capture(stage, stage, false, enter));
    }
}

#[test]
fn cached_chromium_arrival_keeps_its_layout_until_native_reveal() {
    use crate::render::compositor::scheduler::LocalTransferPath;
    use crate::render::compositor::validation::ClientEngineHint::*;
    use crate::render::compositor::window_node::AuthoritativeContent::{
        CachedDestination, SourceSnapshot, ValidatedDestination,
    };

    let area = Rect::new(0, 0, 2880, 1800);
    let portrait = Rect::new(-1012, 20, 992, 1880);
    let full = Rect::new(119, 32, 2729, 1736);
    let enter = LocalTransferPath::between(area, portrait, full);
    let leave = LocalTransferPath::between(area, full, portrait);
    let keep = |path, content| keep_arrival_preview(path, ChromiumElectron, content);
    assert!(keep(enter, CachedDestination));
    // The outgoing image and a cold arrival still need their usual updates.
    assert!(!keep(leave, CachedDestination));
    assert!(!keep(enter, SourceSnapshot));
    assert!(!keep(enter, ValidatedDestination));
    assert!(!keep_arrival_preview(enter, NativeFast, CachedDestination));
    // On one display, the page itself tells whether the app is done.
    assert!(!keep(None, CachedDestination));
}

#[test]
fn reversal_growth_guard_does_not_depend_on_destination_cache_hit() {
    use crate::render::compositor::handoff::TileTransitionShape;

    assert!(should_guard_reversed_growth(
        true,
        TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        }
    ));
    assert!(should_guard_reversed_growth(
        true,
        TileTransitionShape::MonitorEnter { cached_dest: false }
    ));
    assert!(should_guard_reversed_growth(
        true,
        TileTransitionShape::Reshape { cached_dest: false }
    ));
    // Divider nudges and non-growing shapes are unaffected.
    assert!(!should_guard_reversed_growth(
        true,
        TileTransitionShape::Grow {
            cached_dest: true,
            is_divider: true,
        }
    ));
    assert!(!should_guard_reversed_growth(
        true,
        TileTransitionShape::Shrink
    ));
    assert!(!should_guard_reversed_growth(
        false,
        TileTransitionShape::MonitorEnter { cached_dest: true }
    ));
}

#[test]
fn same_monitor_reversal_detects_opposite_resize_directions() {
    use crate::timeline::{Pose, TrackTarget};

    let split = Rect::new(0, 0, 1354, 1736);
    let full = Rect::new(0, 0, 2729, 1736);
    let row = Rect::new(0, 0, 2729, 858);
    let prev = vec![(WindowId(1), split, full)];

    // Full -> Split reverses Split -> Full.
    assert!(detect_same_monitor_reversal(
        &prev,
        &[TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(full),
            end: Pose::opaque(split),
            native_scale: true,
        }]
    ));
    // Columns -> Rows -> Columns reverses both axes.
    assert!(detect_same_monitor_reversal(
        &[(WindowId(1), split, row)],
        &[TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(row),
            end: Pose::opaque(split),
            native_scale: true,
        }]
    ));
    // Constant-size move or unrelated window is not a reversal.
    assert!(!detect_same_monitor_reversal(
        &prev,
        &[TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(full),
            end: Pose::opaque(full),
            native_scale: true,
        }]
    ));
    assert!(!detect_same_monitor_reversal(
        &prev,
        &[TrackTarget {
            window: WindowId(2),
            start: Pose::opaque(full),
            end: Pose::opaque(split),
            native_scale: true,
        }]
    ));
}

#[test]
fn arrival_requires_a_matching_retired_thumbnail() {
    let key = ReturnKey {
        window: WindowId(1),
        hwnd: 123,
        pid: 42,
        title: 77,
        epoch: 2,
        size: (2729, 1736),
        dpi: 168,
    };
    let mut departure = Departure {
        key,
        captured_at: Instant::now(),
        thumbnail: None,
    };
    let dev = SharedCompositorDevice::new().unwrap();
    let mut node = WindowNode::new(key.window, &dev.gpu, &dev.dcomp).unwrap();
    assert!(departure.take_return(key, &mut node).is_none());
    departure.thumbnail = Some(StillSource::DwmFrozen(FrozenBands::blank(&dev.dcomp)));
    assert!(departure.matches(key));
    for other in [
        ReturnKey {
            window: WindowId(2),
            ..key
        },
        ReturnKey { hwnd: 456, ..key },
        ReturnKey { pid: 73, ..key },
        ReturnKey { title: 88, ..key },
        ReturnKey { epoch: 3, ..key },
        ReturnKey {
            size: (992, 1880),
            ..key
        },
        ReturnKey { dpi: 120, ..key },
    ] {
        assert!(!departure.matches(other));
    }
    departure.captured_at -= DEPARTURE_MAX_AGE;
    assert!(!departure.matches(key));
}

#[test]
fn virtualized_window_uses_physical_display_pixels_for_local_resize() {
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_UNAWARE, SetThreadDpiAwarenessContext};
    let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE) };
    let source = DisposableSurface::create(Rect::new(0, 0, 350, 216), true);
    unsafe { SetThreadDpiAwarenessContext(previous) };
    let source = source.unwrap();
    let hwnd = HWND(source.raw_handle() as *mut _);
    assert_eq!(unsafe { GetDpiForWindow(hwnd) }, 96);
    assert_eq!(source_surface_dpi(hwnd, 120, true), 120);
    assert_eq!(source_surface_dpi(hwnd, 168, false), 96);
}

#[test]
fn retained_split_can_change_sides_without_repainting() {
    let left = Rect::new(119, 32, 1354, 1736);
    let right = Rect::new(1494, 32, 1354, 1736);
    assert!(!restore_resizes_client(left, right, true));
    assert!(restore_resizes_client(left, right, false));
    assert!(restore_resizes_client(
        left,
        Rect::new(119, 32, 2729, 1736),
        true
    ));
}

#[test]
#[ignore = "uses a nonactivating window and compositor overlay on a Windows desktop"]
fn interrupted_move_keeps_the_live_visual_and_composed_pose() {
    let area = Rect::new(240, 120, 640, 220);
    let mut display = crate::displays::inspect_displays(Default::default())
        .unwrap()
        .displays
        .into_iter()
        .find(|d| d.is_primary)
        .unwrap();
    display.work_rect = area;
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let left = Rect::new(240, 120, 300, 220);
    let right = Rect::new(580, 120, 300, 220);
    let source = DisposableSurface::create(left, true).unwrap();
    source.show_no_activate();
    let window = WindowId(1);
    let handles = HashMap::from([(window, source.raw_handle())]);
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 180,
        ..Default::default()
    });
    let kind = TransitionKind::ReflowOrSwap;
    let mut previous = None;
    for (generation, from, to) in [(1, left, right), (2, right, left)] {
        let targets = [TrackTarget {
            window,
            start: Pose::opaque(from),
            end: Pose::opaque(to),
            native_scale: false,
        }];
        let now = origin.elapsed().as_nanos() as u64;
        comp.sync_composed(None, &mut timeline, now);
        let visible = comp.stages[0]
            .nodes
            .get(&window)
            .map(|node| node.current_pose);
        timeline.start_or_retarget(generation, now, kind, &targets);
        assert!(comp.prepare_transition(
            &mut timeline,
            now,
            None,
            &targets,
            &handles,
            Some(window),
            kind,
            false
        ));
        let node = &comp.stages[0].nodes[&window];
        assert_eq!(
            node.shape,
            TileTransitionShape::ConstantSize,
            "{:?} to {:?}",
            node.source_frame,
            to
        );
        let visual = node.live.as_ref().unwrap().visual.clone();
        if let Some(first) = previous {
            assert_eq!(first, visual);
            // The screen can have moved on by a refresh since then.
            let gone = node.start_pose.rect.x - visible.unwrap().rect.x;
            assert!((0..60).contains(&gone), "{gone}");
            assert!(node.start_pose.rect.x > left.x && node.start_pose.rect.x < right.x);
        }
        previous = Some(visual);
        unsafe {
            SetWindowPos(
                HWND(source.raw_handle() as *mut _),
                None,
                to.x,
                to.y,
                to.width,
                to.height,
                SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            )
            .unwrap();
        }
        assert!(
            comp.after_placement(&mut timeline, &handles, &[], &[], |_, _, _, base| base)
                .is_empty()
        );
        assert!(!comp.has_pending_launch());
        std::thread::sleep(std::time::Duration::from_millis(55));
        comp.present_frame(&mut timeline, origin.elapsed().as_nanos() as u64, None);
    }
    comp.cancel_and_hide();
    source.hide();
}

#[test]
fn reshape_and_three_tile_layout_changes_animate_directly_and_retarget_from_current_pose() {
    let area = Rect::new(105, 18, 2757, 1764);
    let display = test_display("primary", true, area, 168, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
        .expect("compositor");

    type TileSpec = (u32, Rect, Rect);
    let cases: &[(&str, &[TileSpec])] = &[
        (
            "two_tile_columns_to_rows",
            &[
                (
                    1,
                    Rect::new(119, 32, 1354, 1736),
                    Rect::new(119, 32, 2729, 858),
                ),
                (
                    2,
                    Rect::new(1494, 32, 1354, 1736),
                    Rect::new(119, 911, 2729, 857),
                ),
            ],
        ),
        (
            "three_tile_layout_change",
            &[
                (
                    1,
                    Rect::new(119, 32, 1354, 1736),
                    Rect::new(119, 32, 900, 1736),
                ),
                (
                    2,
                    Rect::new(1494, 32, 1354, 858),
                    Rect::new(1031, 32, 900, 1736),
                ),
                (
                    3,
                    Rect::new(1494, 911, 1354, 857),
                    Rect::new(1943, 32, 905, 1736),
                ),
            ],
        ),
    ];

    for &(label, tiles) in cases {
        let mut timeline = MotionTimeline::with_capacity(tiles.len());
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            window_easing: crate::config::Easing::Smooth,
            reflow_or_swap_ms: 300,
            ..crate::config::MotionSection::DEFAULT
        });
        let targets: Vec<TrackTarget> = tiles
            .iter()
            .map(|&(id, from, to)| TrackTarget {
                window: WindowId(id),
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: from.width != to.width || from.height != to.height,
            })
            .collect();
        timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &targets);
        let base_timing = timeline.resize_timing().unwrap();
        let begin_qpc =
            win_sched::begin_qpc_at(&comp.dev.dcomp, origin, base_timing.start_ns).unwrap();

        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = 1;
            stage.nodes.clear();
            for &t in &targets {
                let mut node = WindowNode::new(t.window, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
                node.attached_to_scene = true;
                node.shape = TileTransitionShape::classify(
                    t.start.rect,
                    t.end.rect,
                    false,
                    false,
                    false,
                    false,
                    false,
                    false,
                );
                node.start_pose = t.start;
                node.current_pose = t.start;
                node.end_pose = t.end;
                node.source_frame = t.start.rect;
                node.sm.apply(NodeEvent::BeginPrepare {
                    generation: 1,
                    now_ns: 0,
                });
                let tile_timing = timeline
                    .track_resize_timing(t.window)
                    .unwrap_or(base_timing);
                node.commit_gpu_animations(
                    &comp.dev.dcomp,
                    stage.area,
                    node.start_pose,
                    node.end_pose,
                    tile_timing,
                    begin_qpc,
                )
                .unwrap();
                node.sm.apply(NodeEvent::CommitMotion {
                    generation: 1,
                    started_ns: tile_timing.start_ns,
                    deadline_ns: tile_timing.start_ns + tile_timing.duration_ns,
                });
                stage.nodes.insert(t.window, node);
            }
        }
        timeline.commit_slide_timing(base_timing);
        assert!(
            !comp.has_post_slide_hold(),
            "{label}: active tiles should slide directly without waiting holds"
        );

        // Sample mid-flight at 50%: every tile moves directly from start_pose to end_pose
        // on one shared curve with zero intermediate intersection-box collapse.
        let mid_ns = base_timing.start_ns + base_timing.duration_ns / 2;
        timeline.sync_composed_pose(mid_ns, mid_ns);
        let mut mid_poses = Vec::new();
        for &t in &targets {
            let p = timeline.track_progress(t.window);
            assert!(p > 0.1 && p < 0.9, "{label}: unexpected mid progress {p}");
            let expected = Pose::interpolate(t.start, t.end, p);
            let node = comp.stages[0].nodes.get_mut(&t.window).unwrap();
            node.current_pose = expected;
            if let Some(overlap) = intersect_rect(t.start.rect, t.end.rect)
                && t.start.rect.width != t.end.rect.width
                && t.start.rect.height != t.end.rect.height
            {
                assert!(
                    expected.rect.width > overlap.width || expected.rect.height > overlap.height,
                    "{label}: tile {:?} collapsed into intersection crop {overlap:?}",
                    t.window
                );
            }
            for (cur, a, b) in [
                (expected.rect.left(), t.start.rect.left(), t.end.rect.left()),
                (expected.rect.top(), t.start.rect.top(), t.end.rect.top()),
                (
                    expected.rect.right(),
                    t.start.rect.right(),
                    t.end.rect.right(),
                ),
                (
                    expected.rect.bottom(),
                    t.start.rect.bottom(),
                    t.end.rect.bottom(),
                ),
            ] {
                assert!(
                    cur >= a.min(b) && cur <= a.max(b),
                    "{label}: edge out of monotonic bounds"
                );
            }
            mid_poses.push((t.window, expected, t.start));
        }

        // Mid-flight interruption reversing back to start_pose must retarget seamlessly from
        // current_pose without snapping back to the original start_pose.
        let reverse_targets: Vec<TrackTarget> = mid_poses
            .iter()
            .map(|&(win, cur, orig_start)| TrackTarget {
                window: win,
                start: cur,
                end: orig_start,
                native_scale: cur.rect.width != orig_start.rect.width
                    || cur.rect.height != orig_start.rect.height,
            })
            .collect();
        timeline.start_or_retarget(2, mid_ns, TransitionKind::ReflowOrSwap, &reverse_targets);
        let retarget_timing = timeline.resize_timing().unwrap();
        let retarget_qpc =
            win_sched::begin_qpc_at(&comp.dev.dcomp, origin, retarget_timing.start_ns).unwrap();
        for &rt in &reverse_targets {
            let node = comp.stages[0].nodes.get_mut(&rt.window).unwrap();
            let prev_mid = node.current_pose;
            node.sm.apply(NodeEvent::Retarget {
                new_generation: 2,
                now_ns: mid_ns,
                current_pose: prev_mid,
            });
            node.start_pose = prev_mid;
            node.end_pose = rt.end;
            let tile_timing = timeline
                .track_resize_timing(rt.window)
                .unwrap_or(retarget_timing);
            node.commit_gpu_animations(
                &comp.dev.dcomp,
                area,
                node.start_pose,
                node.end_pose,
                tile_timing,
                retarget_qpc,
            )
            .unwrap();
            assert_eq!(node.start_pose, prev_mid);
            assert_eq!(node.current_pose, prev_mid);
        }
        comp.cancel_and_hide();
    }
}

#[test]
fn a_confirmed_frame_replaces_the_old_picture_during_the_motion_for_every_shape() {
    use crate::render::compositor::validation::SafeEdgeBands;
    use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    let area = Rect::new(0, 0, 2880, 1800);
    let display = test_display("primary", true, area, 168, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
        .expect("compositor");

    let make_frame = |gpu: &D3d11Context, gen_id: u64, w: u32, h: u32| -> ValidatedGpuFrame {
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
            ..Default::default()
        };
        let mut tex = None;
        unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
        ValidatedGpuFrame {
            generation: gen_id,
            window: WindowId(0),
            monitor_id: 0,
            frame_seq: 1,
            frame_token: 1,
            texture: tex.unwrap(),
            owner: std::sync::Arc::new(()),
            width: w,
            height: h,
            frame_qpc_100ns: 1,
            capture_scale: SnapshotScale {
                dpi_x: 168,
                hdr_white_level: None,
            },
            dominant_bg_bgra: None,
            interior_edge_density: 1.0,
            dark_band_mask: (0, 0),
            content_hash: 1,
            layout: None,
        }
    };

    let gen_id = 7u64;
    let cases = [
        (
            WindowId(1),
            TileTransitionShape::Reshape { cached_dest: false },
            Rect::new(0, 0, 64, 128),
            Rect::new(0, 0, 128, 64),
            false,
        ),
        (
            WindowId(2),
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            },
            Rect::new(0, 0, 64, 64),
            Rect::new(0, 0, 128, 64),
            false,
        ),
        (
            WindowId(3),
            TileTransitionShape::MonitorEnter { cached_dest: false },
            Rect::new(-128, 0, 128, 64),
            Rect::new(0, 0, 128, 64),
            false,
        ),
        (
            WindowId(4),
            TileTransitionShape::Shrink,
            Rect::new(0, 0, 128, 64),
            Rect::new(0, 0, 64, 64),
            true,
        ),
    ];

    let mut timeline = MotionTimeline::with_capacity(cases.len());
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 200,
        ..crate::config::MotionSection::DEFAULT
    });
    let targets: Vec<TrackTarget> = cases
        .iter()
        .map(|&(win, _, from, to, _)| TrackTarget {
            window: win,
            start: Pose::opaque(from),
            end: Pose::opaque(to),
            native_scale: true,
        })
        .collect();
    timeline.start_or_retarget(gen_id, 0, TransitionKind::ReflowOrSwap, &targets);

    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = gen_id;
        for &(win, shape, from, to, is_shrink) in &cases {
            let mut node = WindowNode::new(win, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
            node.attached_to_scene = true;
            node.shape = shape;
            node.authoritative = AuthoritativeContent::SourceSnapshot;
            node.start_pose = Pose::opaque(from);
            node.current_pose = Pose::opaque(from);
            node.end_pose = Pose::opaque(to);
            node.source_frame = from;
            let plan_shape = if is_shrink {
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                }
            } else {
                shape
            };
            let plan = HandoffPlan::build(
                plan_shape,
                0,
                200_000_000,
                8_333_333,
                from,
                to,
                false,
                false,
                400_000_000,
            );
            node.plan = Some(plan);
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: gen_id,
                now_ns: 0,
            });
            node.sm.apply(NodeEvent::CommitMotion {
                generation: gen_id,
                started_ns: 0,
                deadline_ns: 200_000_000,
            });
            stage.nodes.insert(win, node);
        }
    }

    // Mid-slide FrameReady (t = 80ms):
    // First verify a mismatched StaticQuiescence texture sequence is NOT uploaded to Layer 4.
    {
        let (win, _, _, to, _) = cases[1];
        let mut stale_frame = make_frame(&comp.dev.gpu, gen_id, to.width as u32, to.height as u32);
        stale_frame.window = win;
        stale_frame.frame_seq = 1;
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: gen_id,
                window: win,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None::<SafeEdgeBands>,
                interior_edge_density: 1.0,
                content_hash: 777,
                frame_ns: Some(70_000_000),
                capture_startup_us: Some(100),
                saw_transient: false,
                exposed_cells: Some(0),
                readback_slot: None,
                frame_seq: 2,
                frame_token: 2,
                newest_received_seq: 2,
                client_paint_ms: Some(10.0),
                reason: HandoffReason::StaticQuiescence,
                is_shown: false,
            },
            Some(stale_frame),
            70_000_000,
        );
        let node = &comp.stages[0].nodes[&win];
        assert!(
            !node.has_validated_gpu_surface,
            "StaticQuiescence must not upload a texture whose frame_seq differs from frame_seq"
        );
        assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
    }

    // Matching sequences show at once in every shape. StaticQuiescence uses a
    // transient upload that never enters the cache.
    for (idx, &(win, shape, _, to, _)) in cases.iter().enumerate() {
        let mut frame = make_frame(&comp.dev.gpu, gen_id, to.width as u32, to.height as u32);
        frame.window = win;
        frame.frame_seq = 3;
        let reason = if idx == 1 {
            HandoffReason::StaticQuiescence
        } else {
            HandoffReason::ValidatedFrame
        };
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: gen_id,
                window: win,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None::<SafeEdgeBands>,
                interior_edge_density: 1.0,
                content_hash: u64::from(win.0),
                frame_ns: Some(80_000_000),
                capture_startup_us: Some(100),
                saw_transient: false,
                exposed_cells: Some(0),
                readback_slot: None,
                frame_seq: 3,
                frame_token: 3,
                newest_received_seq: 3,
                client_paint_ms: Some(10.0),
                reason,
                is_shown: false,
            },
            Some(frame),
            80_000_000,
        );

        let node = &comp.stages[0].nodes[&win];
        assert!(
            node.has_validated_gpu_surface,
            "{shape:?} must show its confirmed frame at once"
        );
        assert_eq!(
            node.authoritative,
            AuthoritativeContent::ValidatedDestination
        );
    }
    comp.cancel_and_hide();
}

#[test]
fn sibling_stage_defers_handoff_commit_and_rearms_on_revoke_until_stage_hides() {
    use crate::render::compositor::diagnostics::RejectReason;
    use crate::render::compositor::state::WaitReason;

    let work = Rect::new(0, 0, 2880, 1800);
    let display = DisplayInfo {
        device_name: "DISPLAY1".to_owned(),
        stable_id: "DISPLAY1".to_owned(),
        friendly_name: "Primary".to_owned(),
        is_primary: true,
        monitor_rect: work,
        work_rect: work,
        dpi_x: 168,
        dpi_y: 168,
        scale_percent: 175,
        refresh_hz: Some(120),
        inner_gap_px: 12,
        outer_gap_px: 8,
        usable_rect_from_work_area: work,
        local_workspaces: [5, 6, 7, 8],
    };
    let mut comp = HybridCompositor::new(
        &[display],
        Instant::now(),
        HybridCompositorConfig::default(),
    )
    .expect("compositor");
    let gen_id = 42u64;
    let win_a = WindowId(1);
    let win_b = WindowId(2);
    let plan = HandoffPlan::build(
        TileTransitionShape::Grow {
            cached_dest: true,
            is_divider: false,
        },
        0,
        200_000_000,
        8_333_333,
        Rect::new(0, 0, 1400, 1800),
        Rect::new(0, 0, 2880, 1800),
        false,
        true,
        500_000_000,
    );
    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = gen_id;
        for w in [win_a, win_b] {
            let mut node = WindowNode::new(w, &comp.dev.gpu, &comp.dev.dcomp).expect("node");
            node.plan = Some(plan);
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: gen_id,
                now_ns: 0,
            });
            node.sm.apply(NodeEvent::CommitMotion {
                generation: gen_id,
                started_ns: 0,
                deadline_ns: plan.slide_end_ns,
            });
            node.sm.apply(NodeEvent::MotionDeadlineReached {
                generation: gen_id,
                now_ns: plan.slide_end_ns,
                wait_if_unready: Some((plan.hard_deadline_ns, WaitReason::ReversalStability)),
                handoff_fade_ns: 0,
            });
            stage.nodes.insert(w, node);
        }
        // Tile A validates and passes its presentation grace while sibling B still waits!
        let node_a = stage.nodes.get_mut(&win_a).unwrap();
        node_a.validated_ready_at_ns = Some(210_000_000);
        node_a.validated_reason = Some(HandoffReason::ValidatedFrame);
    }

    // Poll holds at 250ms: tile A becomes Idle (pending reveal) while sibling B stays waiting.
    comp.tick_post_slide_hold(250_000_000);
    assert!(
        comp.take_committed_handoffs().is_empty(),
        "committed handoff must NOT be reported to capture while sibling B holds the stage"
    );
    assert!(comp.stages[0].visible);
    assert!(
        comp.stages[0]
            .pending_reveal_handoffs
            .contains(&(gen_id, win_a))
    );

    // Now capture revokes readiness on tile A BEFORE native reveal!
    comp.on_capture_event(
        CaptureEvent::ReadinessRevoked {
            generation: gen_id,
            window: win_a,
            monitor_id: 0,
            frame_seq: 9,
            reason: RejectReason::DarkBlankFill,
        },
        None,
        260_000_000,
    );
    assert!(
        !comp.stages[0]
            .pending_reveal_handoffs
            .contains(&(gen_id, win_a)),
        "revoked pending-reveal tile must be removed from pending_reveal_handoffs"
    );
    assert!(
        comp.stages[0].nodes[&win_a].sm.is_active(),
        "revoked tile A must re-arm WaitingForNativeFrame so stage cannot hide prematurely"
    );

    // Sibling B finishes at 280ms; stage MUST remain visible because A was re-armed!
    {
        let node_b = comp.stages[0].nodes.get_mut(&win_b).unwrap();
        node_b.validated_ready_at_ns = Some(270_000_000);
        node_b.validated_reason = Some(HandoffReason::ValidatedFrame);
    }
    comp.tick_post_slide_hold(280_000_000);
    assert!(comp.stages[0].visible);
    assert!(comp.take_committed_handoffs().is_empty());

    // Tile A re-validates at 300ms: stage now hides and commits BOTH handoffs together!
    {
        let node_a = comp.stages[0].nodes.get_mut(&win_a).unwrap();
        node_a.validated_ready_at_ns = Some(295_000_000);
        node_a.validated_reason = Some(HandoffReason::ValidatedFrame);
    }
    comp.tick_post_slide_hold(300_000_000);
    assert!(comp.stages[0].visible && comp.has_post_slide_hold());
    assert!(comp.take_committed_handoffs().is_empty(), "still fading");
    comp.tick_post_slide_hold(300_000_000 + stage::FADE_NS);
    assert!(!comp.stages[0].visible);
    let committed = comp.take_committed_handoffs();
    assert!(committed.contains(&(gen_id, win_a, 0)));
    assert!(committed.contains(&(gen_id, win_b, 0)));
}

pub(super) fn make_frame(
    gpu: &D3d11Context,
    gen_id: u64,
    win: WindowId,
    w: u32,
    h: u32,
) -> ValidatedGpuFrame {
    use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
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
        ..Default::default()
    };
    let mut tex = None;
    unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
    ValidatedGpuFrame {
        generation: gen_id,
        window: win,
        monitor_id: 0,
        frame_seq: 1,
        frame_token: 1,
        texture: tex.unwrap(),
        owner: std::sync::Arc::new(()),
        width: w,
        height: h,
        frame_qpc_100ns: 1,
        capture_scale: SnapshotScale {
            dpi_x: 168,
            hdr_white_level: None,
        },
        dominant_bg_bgra: None,
        interior_edge_density: 1.0,
        dark_band_mask: (0, 0),
        content_hash: u64::from(win.0),
        layout: None,
    }
}

/// The capture worker has taken the picture of a resting window.
fn finish_warm_capture(comp: &mut HybridCompositor, target: CaptureTarget) {
    let (window, scale) = (target.window, comp.stages[0].scale);
    let (width, height) = (target.target_width as u32, target.target_height as u32);
    let mut frame = make_frame(&comp.dev.gpu, 0, window, width, height);
    frame.capture_scale = scale;
    comp.on_capture_event(
        CaptureEvent::CacheSnapshotReady {
            window,
            content_epoch: target.content_epoch,
            hwnd: target.hwnd,
            pid: target.pid,
            monitor_id: target.monitor_id,
            dpi_x: target.target_dpi,
            width,
            height,
            frame_seq: frame.frame_seq,
            frame_token: frame.frame_token,
            dominant_bg_bgra: Some([45, 46, 47, 255]),
            edge_bands: None,
            interior_edge_density: 1.0,
            content_hash: frame.content_hash,
        },
        Some(frame),
        0,
    );
}

#[test]
fn invalidation_rejects_inflight_warm_snapshot_and_accepts_fresh_capture() {
    let area = Rect::new(0, 0, 320, 192);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let source = DisposableSurface::create(area, true).unwrap();
    let window = WindowId(1);
    let visible = [(window, source.raw_handle(), area)];
    let old = comp
        .build_warm_cache_targets(&visible, 0, Occasion::Idle)
        .pop()
        .unwrap();
    comp.invalidate_user_content(window);
    finish_warm_capture(&mut comp, old);
    assert_eq!(comp.pool_stats().uploads, 0);
    assert!(comp.pool.window_appearance_hint(window).0.is_none());
    let fresh = comp
        .build_warm_cache_targets(&visible, 1, Occasion::Idle)
        .pop()
        .unwrap();
    finish_warm_capture(&mut comp, fresh);
    assert_eq!(comp.pool_stats().uploads, 1);
    assert!(comp.pool.has_fresh_snapshot(
        window,
        fresh.target_width,
        fresh.target_height,
        comp.stages[0].scale,
        WARM_CACHE_REFRESH_AGE
    ));
}

fn two_window_wait_with_first_frame() -> (HybridCompositor, MotionTimeline, u64) {
    let area = Rect::new(0, 0, 2880, 1800);
    let display = test_display("primary", true, area, 168, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
        .expect("compositor");

    let gen_id = 11u64;
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w_hidden = WindowId(3);
    let from1 = Rect::new(0, 0, 64, 64);
    let to1 = Rect::new(0, 0, 128, 64);
    let from2 = Rect::new(64, 0, 64, 128);
    let to2 = Rect::new(0, 64, 128, 64);

    let mut timeline = MotionTimeline::with_capacity(3);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        window_easing: crate::config::Easing::Glide,
        reflow_or_swap_ms: 200,
        ..crate::config::MotionSection::DEFAULT
    });
    let t0 = origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(
        gen_id,
        t0,
        TransitionKind::ReflowOrSwap,
        &[
            TrackTarget {
                window: w1,
                start: Pose::opaque(from1),
                end: Pose::opaque(to1),
                native_scale: true,
            },
            TrackTarget {
                window: w2,
                start: Pose::opaque(from2),
                end: Pose::opaque(to2),
                native_scale: true,
            },
            TrackTarget {
                window: w_hidden,
                start: Pose::opaque(from1),
                end: Pose::opaque(to1),
                native_scale: true,
            },
        ],
    );

    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = gen_id;
        for (win, shape, from, to) in [
            (
                w1,
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                },
                from1,
                to1,
            ),
            (
                w2,
                TileTransitionShape::Reshape { cached_dest: false },
                from2,
                to2,
            ),
            (
                w_hidden,
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                },
                from1,
                to1,
            ),
        ] {
            let mut node = WindowNode::new(win, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
            node.attached_to_scene = true;
            node.was_uncloaked = true;
            node.shape = shape;
            node.authoritative = AuthoritativeContent::SourceSnapshot;
            node.start_pose = Pose::opaque(from);
            node.current_pose = Pose::opaque(from);
            node.end_pose = Pose::opaque(to);
            node.source_frame = from;
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: gen_id,
                now_ns: t0,
            });
            stage.nodes.insert(win, node);
        }
    }

    let mut hwnds = HashMap::new();
    hwnds.insert(w1, 101);
    hwnds.insert(w2, 102);
    hwnds.insert(w_hidden, 103);

    let targets = comp.after_placement(&mut timeline, &hwnds, &[w_hidden], &[], |_, _, _, base| {
        base
    });
    assert!(comp.has_pending_launch());
    assert!(timeline.is_deferred());
    assert_eq!(targets.len(), 2);
    assert!(targets.iter().all(|t| t.not_before_ns == 0));
    assert!(targets.iter().all(|t| t.window != w_hidden));
    assert!(matches!(
        comp.stages[0].nodes[&w1].sm.state(),
        WindowCompositorState::Preparing { .. }
    ));
    assert!(matches!(
        comp.stages[0].nodes[&w2].sm.state(),
        WindowCompositorState::Preparing { .. }
    ));

    let t1 = t0 + 30_000_000;
    assert!(!comp.try_launch_pending(&mut timeline, t1));

    // Tile 1 delivers a ProvisionalFrame while Tile 2 is still painting:
    // Tile 1 must be staged without presenting early!
    let f1 = make_frame(
        &comp.dev.gpu,
        gen_id,
        w1,
        to1.width as u32,
        to1.height as u32,
    );
    comp.on_capture_event(
        CaptureEvent::ProvisionalFrame {
            generation: gen_id,
            window: w1,
            monitor_id: 0,
            dominant_bg_bgra: None,
            edge_bands: None,
            interior_edge_density: 1.0,
            content_hash: 11,
            frame_ns: Some(t1),
            frame_seq: 1,
            frame_token: 1,
            exposed_cells: Some(0),
            readback_slot: None,
        },
        Some(f1),
        t1,
    );
    assert!(comp.has_pending_launch());
    assert!(!comp.stages[0].nodes[&w1].has_validated_gpu_surface);
    assert_eq!(
        comp.stages[0].nodes[&w1].authoritative,
        AuthoritativeContent::SourceSnapshot
    );
    assert!(!comp.try_launch_pending(&mut timeline, t1));

    (comp, timeline, t0)
}

#[test]
fn removing_required_window_launches_staged_sibling_once() {
    let (mut comp, mut timeline, t0) = two_window_wait_with_first_frame();
    let launch = t0 + 40_000_000;
    assert!(!comp.try_launch_pending(&mut timeline, launch));
    comp.remove_source(WindowId(2), |_| panic!("sibling stage must stay visible"));
    assert!(!comp.stages[0].nodes.contains_key(&WindowId(2)));
    assert!(comp.try_launch_pending(&mut timeline, launch));
    assert!(!comp.has_pending_launch());
    assert!(!timeline.is_deferred());
    assert!(!comp.try_launch_pending(&mut timeline, launch + 1));
    let node = &comp.stages[0].nodes[&WindowId(1)];
    assert!(node.has_validated_gpu_surface);
    assert!(matches!(
        node.sm.state(),
        WindowCompositorState::Compositing { started_ns, .. } if started_ns == launch
    ));
    comp.cancel_and_hide();
}

#[test]
fn cold_grow_enters_transaction_wait_stages_painted_frames_and_launches_atomically_when_ready() {
    use crate::render::compositor::validation::SafeEdgeBands;
    let (mut comp, mut timeline, t0) = two_window_wait_with_first_frame();
    let gen_id = timeline.generation();
    let (w1, w2) = (WindowId(1), WindowId(2));
    let from1 = comp.stages[0].nodes[&w1].start_pose.rect;
    let from2 = comp.stages[0].nodes[&w2].start_pose.rect;
    let to2 = comp.stages[0].nodes[&w2].end_pose.rect;
    // Tile 2 delivers FrameReady (ValidatedFrame): still staged until atomic launch!
    let t2 = t0 + 55_000_000;
    let f2 = make_frame(
        &comp.dev.gpu,
        gen_id,
        w2,
        to2.width as u32,
        to2.height as u32,
    );
    comp.on_capture_event(
        CaptureEvent::FrameReady {
            generation: gen_id,
            window: w2,
            monitor_id: 0,
            dominant_bg_bgra: None,
            edge_bands: None::<SafeEdgeBands>,
            interior_edge_density: 1.0,
            content_hash: 22,
            frame_ns: Some(t2),
            capture_startup_us: Some(50),
            saw_transient: false,
            exposed_cells: Some(0),
            readback_slot: None,
            frame_seq: 1,
            frame_token: 2,
            newest_received_seq: 1,
            client_paint_ms: Some(12.0),
            reason: HandoffReason::ValidatedFrame,
            is_shown: false,
        },
        Some(f2),
        t2,
    );
    assert!(comp.has_pending_launch());
    assert!(!comp.stages[0].nodes[&w2].has_validated_gpu_surface);

    let launch = t2;
    let mut frames = Vec::new();
    assert!(comp.try_launch_pending(&mut timeline, launch));
    assert!(!comp.has_pending_launch());
    assert!(timeline.is_active());
    timeline.evaluate_frame(launch + 50_000_000, &mut frames);
    let expanded = frames.iter().find(|t| t.window == w2).unwrap().pose.rect;
    assert!(expanded.height < from2.height && expanded.height > to2.height);
    assert!(expanded.width > from2.width && expanded.width < to2.width);
    let node1 = &comp.stages[0].nodes[&w1];
    let node2 = &comp.stages[0].nodes[&w2];
    assert!(node1.has_validated_gpu_surface);
    assert_eq!(
        node1.authoritative,
        AuthoritativeContent::ValidatedDestination
    );
    assert!(node1.validated_ready_at_ns.is_none());
    assert!(matches!(
        node1.sm.state(),
        WindowCompositorState::Compositing { started_ns, .. } if started_ns == launch
    ));

    assert!(node2.has_validated_gpu_surface);
    assert_eq!(
        node2.authoritative,
        AuthoritativeContent::ValidatedDestination
    );
    let plan2 = node2.plan.expect("plan2");
    assert_eq!(node1.current_pose.rect, from1);
    assert_eq!(node2.current_pose.rect, from2);
    assert_eq!(plan2.slide_end_ns, launch + 200_000_000);
    assert_eq!(node2.validated_ready_at_ns, Some(plan2.slide_end_ns));
    assert!(matches!(
        node2.sm.state(),
        WindowCompositorState::Compositing { started_ns, .. } if started_ns == launch
    ));

    comp.cancel_and_hide();
}

fn cold_growth_fixture(kind: TransitionKind) -> (HybridCompositor, MotionTimeline, u64) {
    let area = Rect::new(0, 0, 2880, 1800);
    let display = test_display("primary", true, area, 168, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
        .expect("compositor");

    let gen_id = 12u64;
    let w1 = WindowId(1);
    let from = Rect::new(0, 0, 64, 64);
    let to = Rect::new(0, 0, 128, 64);
    comp.last_transition_kind = kind;

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        window_easing: crate::config::Easing::Glide,
        move_and_follow_ms: 180,
        reflow_or_swap_ms: 200,
        ..crate::config::MotionSection::DEFAULT
    });
    let t0 = origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(
        gen_id,
        t0,
        kind,
        &[TrackTarget {
            window: w1,
            start: Pose::opaque(from),
            end: Pose::opaque(to),
            native_scale: true,
        }],
    );
    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = gen_id;
        let mut node = WindowNode::new(w1, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
        node.attached_to_scene = true;
        node.was_uncloaked = true;
        node.shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        node.authoritative = AuthoritativeContent::SourceSnapshot;
        node.start_pose = Pose::opaque(from);
        node.current_pose = Pose::opaque(from);
        node.end_pose = Pose::opaque(to);
        node.source_frame = from;
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: gen_id,
            now_ns: t0,
        });
        stage.nodes.insert(w1, node);
    }

    let mut hwnds = HashMap::new();
    hwnds.insert(w1, 201);
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], &[], |_, _, _, base| base);
    assert!(comp.has_pending_launch());
    (comp, timeline, t0)
}

#[test]
fn wrong_monitor_and_stale_scale_frames_recycle_without_installing_a_surface() {
    let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
    let generation = timeline.generation();
    let window = WindowId(1);
    let now = t0 + 30_000_000;
    for (monitor_id, frame_monitor, dpi, frame_generation) in [
        (1, 1, 168, generation),
        (0, 1, 168, generation),
        (0, 0, 96, generation),
        (0, 0, 168, generation - 1),
    ] {
        let mut frame = make_frame(&comp.dev.gpu, generation, window, 128, 64);
        frame.generation = frame_generation;
        frame.monitor_id = frame_monitor;
        frame.capture_scale.dpi_x = dpi;
        let texture = frame.texture.clone();
        let recycled = comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation,
                window,
                monitor_id,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 1.0,
                content_hash: 42,
                frame_ns: Some(now),
                capture_startup_us: None,
                saw_transient: false,
                exposed_cells: Some(0),
                readback_slot: None,
                frame_seq: 1,
                frame_token: 1,
                newest_received_seq: 1,
                client_paint_ms: None,
                reason: HandoffReason::ValidatedFrame,
                is_shown: false,
            },
            Some(frame),
            now,
        );
        assert_eq!(recycled, Some(texture));
        assert_eq!(comp.pool_stats().uploads, 0);
        assert!(!comp.try_launch_pending(&mut timeline, now));
        let node = &comp.stages[0].nodes[&window];
        assert!(!node.has_validated_gpu_surface);
        assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
        assert!(comp.pending_launch.as_ref().unwrap().entries[&(0, window)].waiting());
    }
    comp.cancel_and_hide();
}

#[test]
fn secondary_slide_keeps_primary_motion_and_uses_its_own_refresh() {
    let left = Rect::new(-800, 0, 800, 600);
    let right = Rect::new(0, 0, 1200, 800);
    let screens = [
        test_display("left", false, left, 120, 60),
        test_display("right", true, right, 168, 144),
    ];
    let origin = Instant::now();
    let mut comp =
        HybridCompositor::new(&screens, origin, HybridCompositorConfig::default()).unwrap();
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        workspace_switch_ms: 400,
        ..Default::default()
    });
    let now = origin.elapsed().as_nanos() as u64;
    for (i, stage) in comp.stages.iter_mut().enumerate() {
        let w = WindowId(i as u32 + 1);
        stage.active_generation = 2 - i as u64;
        stage.is_workspace_slide = true;
        let mut node = WindowNode::new(w, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
        node.start_pose = Pose::opaque(stage.area);
        node.end_pose = node.start_pose.shifted(300, 0);
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: stage.active_generation,
            now_ns: now,
        });
        if i == 0 {
            timeline.start_or_retarget(
                2,
                now,
                TransitionKind::WorkspaceSwitch,
                &[TrackTarget {
                    window: w,
                    start: node.start_pose,
                    end: node.end_pose,
                    native_scale: false,
                }],
            );
            timeline.set_slide_refresh(stage.refresh_hz);
        }
        stage.nodes.insert(w, node);
    }
    let other = comp.stages[1].nodes[&WindowId(2)].sm.state();
    comp.commit_workspace_slide_animations(&mut timeline, left);
    // The clock starts half a refresh of this display later, when the slide can be seen,
    // and the whole duration is still to come.
    let timing = timeline.compositor_timing(None).unwrap();
    assert!(timing.start_ns >= now + 1_000_000_000 / 60 / 2);
    assert_eq!(timing.duration_ns, 400_000_000);
    assert_eq!(comp.stages[1].nodes[&WindowId(2)].sm.state(), other);
    assert!(!comp.stages[1].static_fallback);
}

#[test]
fn late_workspace_frame_gets_the_full_configured_motion() {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };

    let (mut comp, mut timeline, start) = cold_growth_fixture(TransitionKind::MoveAndFollow);
    let ready = start + 400_000_000;
    let surface = unsafe {
        comp.dev.dcomp.CreateSurface(
            128,
            64,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )
    }
    .unwrap();
    let pending = comp.pending_launch.as_mut().unwrap();
    pending.entries.get_mut(&(0, WindowId(1))).unwrap().content =
        LaunchContent::Staged((Rc::new(Picture::new(surface)), (128, 64)));
    assert!(comp.try_launch_pending(&mut timeline, ready));
    let mut tracks = Vec::new();
    timeline.evaluate_frame(ready + 90_000_000, &mut tracks);
    assert!((65..128).contains(&tracks[0].pose.rect.width));
    assert!(timeline.is_active());
    timeline.evaluate_frame(ready + 180_000_000, &mut tracks);
    assert_eq!(tracks[0].pose.rect.width, 128);
    assert!(!timeline.is_active());
}

#[test]
fn a_tile_without_any_picture_waits_briefly_then_moves_with_its_neighbors() {
    for kind in [TransitionKind::MoveAndFollow, TransitionKind::ReflowOrSwap] {
        let (mut comp, mut timeline, start) = cold_growth_fixture(kind);
        let window = WindowId(1);
        let deadline_ns = comp.pending_launch.as_ref().unwrap().deadline_ns;
        assert!(deadline_ns - start <= MAX_TRANSACTION_WAIT_NS + 50_000_000);

        comp.present_frame(&mut timeline, deadline_ns - 10_000_000, None);
        assert!(timeline.is_deferred());
        assert!(matches!(
            comp.stages[0].nodes[&window].sm.state(),
            WindowCompositorState::Preparing { .. }
        ));

        // The motion keeps its full duration instead of snapping to the end.
        comp.present_frame(&mut timeline, deadline_ns, None);
        assert!(!comp.has_pending_launch());
        assert!(timeline.is_active() && !timeline.is_deferred());
        assert!(comp.is_visible());
        assert!(matches!(
            comp.stages[0].nodes[&window].sm.state(),
            WindowCompositorState::Compositing { started_ns, .. } if started_ns == deadline_ns
        ));
        comp.cancel_and_hide();
    }
}

#[test]
fn pending_launch_guards_revocation_and_bounds_fallback() {
    use crate::render::compositor::diagnostics::RejectReason;
    use crate::render::compositor::validation::SafeEdgeBands;
    use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    let make_frame = |gpu: &crate::render::d3d11::D3d11Context,
                      gen_id: u64,
                      window: WindowId,
                      width: u32,
                      height: u32|
     -> ValidatedGpuFrame {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
        ValidatedGpuFrame {
            generation: gen_id,
            window,
            monitor_id: 0,
            frame_seq: 1,
            frame_token: 1,
            texture: tex.unwrap(),
            owner: std::sync::Arc::new(()),
            width,
            height,
            frame_qpc_100ns: 1000,
            capture_scale: SnapshotScale {
                dpi_x: 168,
                hdr_white_level: None,
            },
            dominant_bg_bgra: None,
            interior_edge_density: 1.0,
            dark_band_mask: (0, 0),
            content_hash: 1,
            layout: None,
        }
    };

    // 1. BoundsFallback (no texture) must NOT prematurely release an ordinary cold Grow!
    {
        let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
        let w1 = WindowId(1);
        let t1 = t0 + 30_000_000;
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: 12,
                window: w1,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None::<SafeEdgeBands>,
                interior_edge_density: 0.0,
                content_hash: 0,
                frame_ns: Some(t1),
                capture_startup_us: None,
                saw_transient: false,
                exposed_cells: None,
                readback_slot: None,
                frame_seq: 1,
                frame_token: 0,
                newest_received_seq: 1,
                client_paint_ms: None,
                reason: HandoffReason::BoundsFallback,
                is_shown: false,
            },
            None,
            t1,
        );
        assert!(
            !comp.try_launch_pending(&mut timeline, t1),
            "BoundsFallback without a staged texture must not release cold Grow early"
        );
        assert!(comp.has_pending_launch());
        comp.cancel_and_hide();
    }

    // 2. A revoked frame must not launch.
    {
        let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::MoveAndFollow);
        let w1 = WindowId(1);
        let t1 = t0 + 40_000_000;

        let full_frame = make_frame(&comp.dev.gpu, 12, w1, 128, 64);
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: 12,
                window: w1,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None::<SafeEdgeBands>,
                interior_edge_density: 1.0,
                content_hash: 8,
                frame_ns: Some(t1 + 10_000_000),
                capture_startup_us: Some(50),
                saw_transient: false,
                exposed_cells: Some(0),
                readback_slot: None,
                frame_seq: 2,
                frame_token: 2,
                newest_received_seq: 2,
                client_paint_ms: Some(10.0),
                reason: HandoffReason::ValidatedFrame,
                is_shown: false,
            },
            Some(full_frame),
            t1 + 10_000_000,
        );
        assert!(matches!(
            comp.pending_launch.as_ref().unwrap().entries[&(0, w1)].content,
            LaunchContent::Staged(_)
        ));
        comp.on_capture_event(
            CaptureEvent::ReadinessRevoked {
                generation: 12,
                window: w1,
                monitor_id: 0,
                frame_seq: 3,
                reason: RejectReason::DimensionsUnsettled,
            },
            None,
            t1 + 20_000_000,
        );
        let pending = comp.pending_launch.as_ref().unwrap();
        assert!(pending.entries[&(0, w1)].waiting());
        assert!(!comp.try_launch_pending(&mut timeline, t1 + 20_000_000));
        comp.cancel_and_hide();
    }
}

#[test]
fn warm_growth_starts_immediately_and_cold_retarget_waits_for_its_own_pixels() {
    let area = Rect::new(0, 0, 2880, 1800);
    let display = test_display("primary", true, area, 168, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
        .expect("compositor");

    let w1 = WindowId(1);
    let from = Rect::new(0, 0, 64, 64);
    let to = Rect::new(0, 0, 128, 64);
    let mut hwnds = HashMap::new();
    hwnds.insert(w1, 301);

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        window_easing: crate::config::Easing::Glide,
        reflow_or_swap_ms: 200,
        ..crate::config::MotionSection::DEFAULT
    });

    // 1. Warm cache hit (cached_dest = true) skips transaction wait (0ms delay).
    let t0 = origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(
        1,
        t0,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: w1,
            start: Pose::opaque(from),
            end: Pose::opaque(to),
            native_scale: true,
        }],
    );
    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = 1;
        let mut node = WindowNode::new(w1, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
        node.attached_to_scene = true;
        node.was_uncloaked = true;
        node.shape = TileTransitionShape::Grow {
            cached_dest: true,
            is_divider: false,
        };
        node.authoritative = AuthoritativeContent::CachedDestination;
        node.start_pose = Pose::opaque(from);
        node.current_pose = Pose::opaque(from);
        node.end_pose = Pose::opaque(to);
        node.source_frame = from;
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: t0,
        });
        stage.nodes.insert(w1, node);
    }
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], &[], |_, _, _, base| base);
    assert!(!comp.has_pending_launch());
    assert!(!timeline.is_deferred());
    // Warm cached_dest hits must not pay a redundant 1-refresh wait_for_resize_frame delay.
    assert_eq!(
        timeline.resize_timing().expect("timing").duration_ns,
        200_000_000
    );
    assert!(matches!(
        comp.stages[0].nodes[&w1].sm.state(),
        WindowCompositorState::Compositing { .. }
    ));
    comp.cancel_and_hide();
    timeline.cancel();

    // 2. A cold retarget cannot inherit readiness for the previous destination.
    let t1 = origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(
        2,
        t1,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: w1,
            start: Pose::opaque(from),
            end: Pose::opaque(to),
            native_scale: true,
        }],
    );
    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = 2;
        let node = stage.nodes.get_mut(&w1).unwrap();
        node.attached_to_scene = true;
        node.was_uncloaked = true;
        node.shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        node.authoritative = AuthoritativeContent::SourceSnapshot;
        node.has_validated_gpu_surface = false;
        node.start_pose = Pose::opaque(from);
        node.current_pose = Pose::opaque(from);
        node.end_pose = Pose::opaque(to);
        node.source_frame = from;
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: 2,
            now_ns: t1,
        });
    }
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], &[], |_, _, _, base| base);
    assert!(comp.has_pending_launch());
    assert!(timeline.is_deferred());

    // Retarget to generation 3 while still waiting.
    let t2 = t1 + 40_000_000;
    timeline.start_or_retarget(
        3,
        t2,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: w1,
            start: Pose::opaque(to),
            end: Pose::opaque(Rect::new(0, 0, 192, 64)),
            native_scale: true,
        }],
    );
    comp.pending_launch = None;
    {
        let stage = &mut comp.stages[0];
        stage.active_generation = 3;
        let node = stage.nodes.get_mut(&w1).unwrap();
        node.end_pose = Pose::opaque(Rect::new(0, 0, 192, 64));
        node.sm.apply(NodeEvent::Retarget {
            new_generation: 3,
            now_ns: t2,
            current_pose: Pose::opaque(from),
        });
    }
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], &[], |_, _, _, base| base);
    assert!(comp.has_pending_launch());
    assert!(timeline.is_deferred());
    assert!(matches!(
        comp.stages[0].nodes[&w1].sm.state(),
        WindowCompositorState::Preparing { generation: 3, .. }
    ));
    comp.cancel_and_hide();
}

fn stage_exit_fixture(comp: &mut HybridCompositor, window: WindowId, rect: Rect) {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };

    let surface = unsafe {
        comp.dev.dcomp.CreateSurface(
            1,
            1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )
    }
    .unwrap();
    let mut node = WindowNode::new(window, &comp.dev.gpu, &comp.dev.dcomp).unwrap();
    node.hwnd = 123;
    node.pid = 42;
    node.shape = TileTransitionShape::ConstantSize;
    node.end_pose = Pose::opaque(rect);
    node.current_pose = Pose::opaque(rect);
    node.source_frame = rect;
    node.configure_layers(
        &comp.dev.gpu,
        &comp.dev.dcomp,
        AuthoritativeContent::SourceSnapshot,
        Some(StillSource::GpuSurface(Rc::new(Picture::new(surface)))),
        (rect.width, rect.height),
        96,
        96,
        true,
        None,
        None,
        None,
        comp.stages[0].area,
        Pose::opaque(rect),
        Pose::opaque(rect),
        rect,
    )
    .unwrap();
    comp.stages[0].nodes.insert(window, node);
}

#[test]
fn closing_a_neighbor_expands_an_app_without_waiting_for_its_first_picture() {
    let area = Rect::new(0, 0, 1280, 720);
    let left = Rect::new(0, 0, 640, 720);
    let right = Rect::new(640, 0, 640, 720);
    let display = test_display("primary", true, area, 96, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let survivor = WindowId(1);
    let exit = WindowId(2);
    stage_exit_fixture(&mut comp, survivor, left);
    stage_exit_fixture(&mut comp, exit, right);
    comp.last_transition_kind = TransitionKind::ReflowOrSwap;
    let stage = &mut comp.stages[0];
    stage.visible = true;
    stage.active_generation = 12;
    let start = origin.elapsed().as_nanos() as u64;
    let mut targets = Vec::new();
    for id in [exit, survivor] {
        let node = stage.nodes.get_mut(&id).unwrap();
        node.was_uncloaked = true;
        node.source_dpi = 96;
        if id == exit {
            node.hwnd = 0;
            node.shape = TileTransitionShape::PopOut;
            node.end_pose = Pose::exit_popout(right);
        } else {
            node.engine_hint = ClientEngineHint::ChromiumElectron;
            node.shape = TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            };
            node.end_pose = Pose::opaque(area);
        }
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: 12,
            now_ns: start,
        });
        targets.push(TrackTarget {
            window: id,
            start: node.start_pose,
            end: node.end_pose,
            native_scale: id == survivor,
        });
    }
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 260,
        ..Default::default()
    });
    timeline.start_or_retarget(12, start, TransitionKind::ReflowOrSwap, &targets);
    let probes = comp.after_placement(
        &mut timeline,
        &HashMap::from([(survivor, 123)]),
        &[],
        &[],
        |_, _, _, base| base,
    );
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].window, survivor);
    assert_eq!(probes[0].not_before_ns, 0);
    // The survivor has not painted anything, but its old picture covers the tile.
    assert!(!comp.has_pending_launch() && !timeline.is_deferred());
    let state = |comp: &HybridCompositor, id| match comp.stages[0].nodes[&id].sm.state() {
        WindowCompositorState::Compositing {
            started_ns,
            deadline_ns,
            ..
        } => (started_ns, deadline_ns - started_ns),
        other => panic!("{id:?} is not moving: {other:?}"),
    };
    let (moving_ns, duration_ns) = state(&comp, survivor);
    assert_eq!(duration_ns, 260_000_000);
    assert_eq!(state(&comp, exit), (moving_ns, EXIT_DURATION_NS));
    let end_ns = moving_ns + duration_ns;

    // The app paints halfway. Its frame joins the motion without restarting it.
    let painted_ns = moving_ns + 130_000_000;
    let mut frame = make_frame(&comp.dev.gpu, 12, survivor, 1280, 720);
    frame.capture_scale.dpi_x = 96;
    comp.on_capture_event(
        CaptureEvent::FrameReady {
            generation: 12,
            window: survivor,
            monitor_id: 0,
            dominant_bg_bgra: None,
            edge_bands: None,
            interior_edge_density: 1.0,
            content_hash: 5,
            frame_ns: Some(painted_ns),
            capture_startup_us: Some(0),
            saw_transient: false,
            exposed_cells: Some(64),
            readback_slot: None,
            frame_seq: 1,
            frame_token: 1,
            newest_received_seq: 1,
            client_paint_ms: Some(100.0),
            reason: HandoffReason::ValidatedFrame,
            is_shown: false,
        },
        Some(frame),
        painted_ns,
    );
    let node = &comp.stages[0].nodes[&survivor];
    assert_eq!(
        node.authoritative,
        AuthoritativeContent::ValidatedDestination
    );
    assert_eq!(state(&comp, survivor), (moving_ns, duration_ns));
    assert_eq!(timeline.scheduled_end_ms(), Some(end_ns / 1_000_000));
    comp.cancel_and_hide();
}

/// Grows an Electron tile from half to full width right after its app was resized.
/// `prepare` can fill the picture cache and the learned paint times.
fn grow_electron(
    hwnd: isize,
    prepare: impl FnOnce(&mut HybridCompositor),
) -> (HybridCompositor, MotionTimeline) {
    let area = Rect::new(0, 0, 1280, 720);
    let half = Rect::new(640, 0, 640, 720);
    let display = test_display("primary", true, area, 96, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let window = WindowId(1);
    stage_exit_fixture(&mut comp, window, half);
    comp.last_transition_kind = TransitionKind::ReflowOrSwap;
    let start = origin.elapsed().as_nanos() as u64;
    let stage = &mut comp.stages[0];
    stage.visible = true;
    stage.active_generation = 12;
    let node = stage.nodes.get_mut(&window).unwrap();
    node.hwnd = hwnd;
    node.was_uncloaked = true;
    node.source_dpi = 96;
    node.engine_hint = ClientEngineHint::ChromiumElectron;
    node.shape = TileTransitionShape::Grow {
        cached_dest: false,
        is_divider: false,
    };
    node.end_pose = Pose::opaque(area);
    node.sm.apply(NodeEvent::BeginPrepare {
        generation: 12,
        now_ns: start,
    });
    let target = TrackTarget {
        window,
        start: node.start_pose,
        end: node.end_pose,
        native_scale: true,
    };
    prepare(&mut comp);
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 145,
        ..Default::default()
    });
    timeline.start_or_retarget(12, start, TransitionKind::ReflowOrSwap, &[target]);
    let probes = comp.after_placement(
        &mut timeline,
        &HashMap::from([(window, hwnd)]),
        &[],
        &[],
        |_, _, _, base| base,
    );
    assert_eq!(probes.len(), 1, "the live window is always checked");
    (comp, timeline)
}

fn painted_growth(comp: &HybridCompositor) -> (CaptureEvent, Option<ValidatedGpuFrame>) {
    let mut frame = make_frame(&comp.dev.gpu, 12, WindowId(1), 1280, 720);
    frame.capture_scale.dpi_x = 96;
    let event = CaptureEvent::ProvisionalFrame {
        generation: 12,
        window: WindowId(1),
        monitor_id: 0,
        dominant_bg_bgra: None,
        edge_bands: None,
        interior_edge_density: 1.0,
        content_hash: 5,
        frame_ns: None,
        frame_seq: 1,
        frame_token: 1,
        exposed_cells: Some(64),
        readback_slot: None,
    };
    (event, Some(frame))
}

fn duration_ms(comp: &HybridCompositor) -> u64 {
    match comp.stages[0].nodes[&WindowId(1)].sm.state() {
        WindowCompositorState::Compositing {
            started_ns,
            deadline_ns,
            ..
        } => (deadline_ns - started_ns) / 1_000_000,
        other => panic!("the tile is not moving: {other:?}"),
    }
}

/// The motion is the same for every app. Only the moment of its first picture differs.
#[test]
fn quick_and_slow_apps_move_alike_and_the_layout_joins_the_motion() {
    let window = WindowId(1);
    for known_paint_ns in [None, Some(30_000_000), Some(220_000_000)] {
        let (mut comp, timeline) = grow_electron(123, |comp| {
            if let Some(ns) = known_paint_ns {
                comp.paint_ns.insert(window, ns);
            }
        });
        assert_eq!(duration_ms(&comp), 145);
        let end = timeline.scheduled_end_ms().unwrap();
        let shown = |comp: &HybridCompositor| comp.stages[0].nodes[&window].authoritative;
        assert_eq!(shown(&comp), AuthoritativeContent::SourceSnapshot);

        let (event, frame) = painted_growth(&comp);
        comp.on_capture_event(event, frame, (end - 125) * 1_000_000);
        assert_eq!(shown(&comp), AuthoritativeContent::ValidatedDestination);
        assert_eq!(timeline.scheduled_end_ms(), Some(end));
        assert!(comp.paint_ns.contains_key(&window));
        comp.cancel_and_hide();
    }
}

/// Another press of a key that resizes the window. The tile goes on to `end`. The app is not
/// done with its last size, so the window keeps that.
fn press_again(
    comp: &mut HybridCompositor,
    timeline: &mut MotionTimeline,
    generation: u64,
    end: Rect,
) -> Vec<CaptureTarget> {
    let window = WindowId(1);
    let now_ns = comp.origin.elapsed().as_nanos() as u64;
    let stage = &mut comp.stages[0];
    stage.active_generation = generation;
    let node = stage.nodes.get_mut(&window).unwrap();
    let start = node.current_pose;
    (node.start_pose, node.end_pose) = (start, Pose::opaque(end));
    node.sm.apply(NodeEvent::Retarget {
        new_generation: generation,
        now_ns,
        current_pose: start,
    });
    let target = TrackTarget {
        window,
        start,
        end: node.end_pose,
        native_scale: true,
    };
    timeline.start_or_retarget(generation, now_ns, TransitionKind::ReflowOrSwap, &[target]);
    comp.after_placement(
        timeline,
        &HashMap::from([(window, node_hwnd(comp))]),
        &[],
        &[window],
        |_, _, _, base| base,
    )
}

fn node_hwnd(comp: &HybridCompositor) -> isize {
    comp.stages[0].nodes[&WindowId(1)].hwnd
}

/// The app paints one size at a time, and the tile shows each of them on its way.
#[test]
fn while_a_resize_key_is_down_an_app_gets_its_next_size_after_the_last_one() {
    let window = WindowId(1);
    let (mut comp, mut timeline) = grow_electron(123, |_| {});
    let now_ns = comp.origin.elapsed().as_nanos() as u64;
    assert_eq!(comp.busy_windows(now_ns), [window]);

    let end = Rect::new(80, 0, 1200, 720);
    let targets = press_again(&mut comp, &mut timeline, 13, end);
    assert!(targets.is_empty(), "the window has not moved");
    assert!(comp.busy_windows(now_ns).contains(&window));

    // The size that it got from the first press is a picture on the way by now.
    let (event, frame) = painted_growth(&comp);
    comp.on_capture_event(event, frame, now_ns + 20_000_000);
    let node = &comp.stages[0].nodes[&window];
    assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
    assert_eq!(node.source_content_size, (1280, 720));
    assert_eq!(node.end_pose.rect, end);
    assert!(
        !comp.busy_windows(now_ns).contains(&window),
        "it has painted"
    );

    // So the window gets the newest size.
    let hwnds = HashMap::from([(window, node_hwnd(&comp))]);
    let targets = comp.after_late_placement(13, &hwnds, &[window]);
    let sizes: Vec<_> = targets
        .iter()
        .map(|t| (t.generation, t.target_width, t.target_height))
        .collect();
    assert_eq!(sizes, [(13, 1200, 720)]);
    let now_ns = comp.origin.elapsed().as_nanos() as u64;
    assert!(comp.busy_windows(now_ns).contains(&window));
    // An app that does not paint, or not visibly, cannot hold it back for long.
    assert!(!comp.busy_windows(now_ns + 150_000_000).contains(&window));

    // A picture of the last size ends the motion like any other.
    let (event, frame) = painted_growth(&comp);
    comp.on_capture_event(event, frame, now_ns);
    assert!(
        comp.busy_windows(now_ns).contains(&window),
        "that is an older size"
    );
    comp.cancel_and_hide();
    assert!(comp.busy_windows(now_ns).is_empty());
}

/// A new size costs a picture of the moving tiles, however many apps get one.
#[test]
fn while_a_resize_key_is_down_all_apps_get_their_next_size_together() {
    const MS: u64 = 1_000_000;
    let mut repaints = pace::Repaints::default();
    let both = |generation| [1, 2].map(|id| (WindowId(id), generation)).into_iter();
    assert!(!repaints.is_too_early(1000 * MS), "nobody has got one");
    repaints.press(1000 * MS);
    repaints.begin(both(1), 1000 * MS);
    assert!(repaints.is_too_early(1010 * MS));

    // One is done quickly and waits for the other one.
    repaints.press(1033 * MS);
    repaints.note(WindowId(1), 1, Some(1030 * MS));
    assert!(repaints.is_too_early(1040 * MS));
    repaints.press(1066 * MS);
    repaints.note(WindowId(2), 1, Some(1060 * MS));
    assert!(repaints.is_too_early(1070 * MS), "that would be too often");
    repaints.press(1100 * MS);
    assert!(!repaints.is_too_early(1100 * MS));

    // The key is up. The last size does not have to wait for its time.
    repaints.begin(both(4), 1100 * MS);
    repaints.note(WindowId(1), 4, Some(1130 * MS));
    repaints.note(WindowId(2), 4, Some(1140 * MS));
    assert!(repaints.is_too_early(1149 * MS));
    assert!(!repaints.is_too_early(1150 * MS));
    // Usually somebody sees that.
    repaints.release();
    assert!(!repaints.is_too_early(1141 * MS));
}

/// A terminal has nothing new to show if a few more pixels fit no other letter.
#[test]
fn an_app_with_nothing_new_to_show_holds_the_others_back_as_long_as_it_usually_takes() {
    const MS: u64 = 1_000_000;
    let window = WindowId(1);
    let give = |repaints: &mut pace::Repaints, generation, ms| {
        repaints.begin([(window, generation)].into_iter(), ms * MS);
    };
    let waits_ms = |repaints: &pace::Repaints, from: u64| {
        (0..200).find(|ms| !repaints.is_too_early((from + ms) * MS))
    };
    let mut repaints = pace::Repaints::default();
    give(&mut repaints, 1, 1000);
    assert_eq!(waits_ms(&repaints, 1000), Some(150), "nobody knows it yet");
    // It took 20 ms, and somebody saw that later.
    repaints.note(window, 1, Some(1020 * MS));
    assert_eq!(waits_ms(&repaints, 1068), Some(0));
    give(&mut repaints, 2, 2000);
    assert_eq!(waits_ms(&repaints, 2000), Some(60));
    // The end of a motion without a picture says nothing about that.
    repaints.note(window, 2, None);
    give(&mut repaints, 3, 3000);
    assert_eq!(waits_ms(&repaints, 3000), Some(60));
    // The PC has other things to do. The app gets more time at once, and less only later.
    repaints.note(window, 3, Some(3055 * MS));
    give(&mut repaints, 4, 4000);
    assert_eq!(waits_ms(&repaints, 4000), Some(80));
    repaints.note(window, 4, Some(4015 * MS));
    give(&mut repaints, 5, 5000);
    assert_eq!(waits_ms(&repaints, 5000), Some(70));
    repaints.note(window, 5, Some(5300 * MS));
    give(&mut repaints, 6, 6000);
    assert_eq!(waits_ms(&repaints, 6000), Some(150));
    // Another place without another size.
    repaints.remove(window);
    assert_eq!(waits_ms(&repaints, 6000), Some(0));
}

/// A picture that is wider than the tile will be hides what the app has not cut yet.
#[test]
fn a_tile_that_gets_smaller_shows_a_size_once_it_has_come_down_to_it() {
    let (mut comp, mut timeline) = grow_electron(123, |_| {});
    let window = WindowId(1);
    let full = Rect::new(0, 0, 1280, 720);
    let node = comp.stages[0].nodes.get_mut(&window).unwrap();
    node.current_pose = Pose::opaque(full);
    let _ = press_again(&mut comp, &mut timeline, 13, Rect::new(0, 0, 640, 720));
    let start_ns = comp.stages[0].nodes[&window].motion_start_ns().unwrap();

    let (event, frame) = painted_growth(&comp);
    let mut frame = frame.unwrap();
    let small = make_frame(&comp.dev.gpu, 12, window, 1000, 720);
    (frame.texture, frame.width) = (small.texture, small.width);
    let shown = |comp: &HybridCompositor| comp.stages[0].nodes[&window].source_content_size.0;
    let before = shown(&comp);
    comp.on_capture_event(event, Some(frame), start_ns);
    assert_eq!(shown(&comp), before, "the tile is still wider");
    comp.show_waiting_frames(start_ns + 1_000_000);
    assert_eq!(shown(&comp), before);
    comp.show_waiting_frames(start_ns + 140_000_000);
    assert_eq!(shown(&comp), 1000);
    comp.cancel_and_hide();
}

#[test]
fn an_old_layout_of_the_new_size_shows_until_the_app_paints() {
    let window = WindowId(1);
    let hwnd = unsafe {
        windows::Win32::UI::WindowsAndMessaging::CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("an unchanged document"),
            Default::default(),
            0,
            0,
            10,
            10,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    let raw = hwnd.0 as isize;
    let (mut comp, _) = grow_electron(raw, |comp| {
        let full = Rect::new(0, 0, 1280, 720);
        let frame = make_frame(&comp.dev.gpu, 0, window, 1280, 720);
        let scale = comp.stages[0].scale;
        comp.pool
            .upload_validated(
                &comp.dev.gpu,
                &comp.dev.dcomp,
                window,
                raw,
                42,
                0,
                scale,
                full,
                full,
                &frame.texture,
                1280,
                720,
                1,
                0,
                None,
                None,
                None,
                None,
                1,
                query_window_title_hash(raw),
            )
            .unwrap();
        // The user has typed since, so the picture proves nothing any more.
        comp.pool.invalidate_user_content(window);
    });
    assert_eq!(duration_ms(&comp), 145);
    let node = &comp.stages[0].nodes[&window];
    assert_eq!(node.authoritative, AuthoritativeContent::CachedDestination);
    assert!(node.shows_old_layout && !node.has_validated_gpu_surface);
    assert_eq!(node.validated_ready_at_ns, None, "it proves nothing");
    let now_ns = node.blend_until_ns.unwrap();

    let (event, frame) = painted_growth(&comp);
    comp.on_capture_event(event, frame, now_ns);
    let node = &comp.stages[0].nodes[&window];
    assert_eq!(
        node.authoritative,
        AuthoritativeContent::ValidatedDestination
    );
    comp.cancel_and_hide();
    unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd).unwrap() };
}

#[test]
fn staged_exit_attaches_a_dead_hwnd_popout_and_purges_it_cleanly() {
    let area = Rect::new(0, 0, 640, 360);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let rect = Rect::new(0, 0, 320, 360);
    let window = WindowId(1);
    stage_exit_fixture(&mut comp, window, rect);

    let tile = crate::layout::TilePlacement {
        window,
        monitor: 0,
        workspace: 1,
        rect,
    };
    let handle = crate::model::HandleFingerprint { hwnd: 123, pid: 42 };
    assert!(!comp.stage_exit_source(&tile, crate::model::HandleFingerprint { pid: 43, ..handle }));
    assert!(comp.stages[0].nodes[&window].has_source_backing());
    assert!(comp.stage_exit_source(&tile, handle));
    assert_eq!(comp.pending_exits.len(), 1);
    assert!(!comp.stages[0].nodes[&window].has_source_backing());
    comp.remove_source(window, |_| {});
    assert!(!comp.stages[0].nodes.contains_key(&window));
    assert_eq!(comp.pending_exits.len(), 1);

    let target = TrackTarget {
        window,
        start: Pose::opaque(rect),
        end: Pose::exit_popout(rect),
        native_scale: false,
    };
    let now = Instant::now();
    let scale = comp.stages[0].scale;
    let other_hdr = SnapshotScale {
        hdr_white_level: if scale.hdr_white_level.is_some() {
            None
        } else {
            std::num::NonZeroU32::new(1500)
        },
        ..scale
    };
    assert!(!comp.pending_exits[0].matches(&target, 0, other_hdr, now));
    assert!(comp.pending_exits[0].matches(&target, 0, scale, now));
    assert!(!comp.pending_exits[0].matches(
        &target,
        0,
        SnapshotScale {
            dpi_x: 120,
            ..scale
        },
        now
    ));
    assert!(!comp.pending_exits[0].matches(
        &TrackTarget {
            window: WindowId(2),
            ..target
        },
        0,
        scale,
        now,
    ));

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 260,
        ..crate::config::MotionSection::DEFAULT
    });
    let t0 = comp.origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(1, t0, TransitionKind::ReflowOrSwap, &[target]);
    assert!(comp.prepare_transition(
        &mut timeline,
        t0,
        None,
        &[target],
        &HashMap::new(),
        None,
        TransitionKind::ReflowOrSwap,
        false,
    ));
    assert!(comp.pending_exits.is_empty());
    let node = &comp.stages[0].nodes[&window];
    assert_eq!(node.hwnd, 0);
    assert_eq!(node.shape, TileTransitionShape::PopOut);
    assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
    assert!(node.has_source_backing());
    assert!(node.attached_to_scene);
    assert!(comp.stages[0].visible);

    let captures =
        comp.after_placement(&mut timeline, &HashMap::new(), &[], &[], |_, _, _, base| {
            base
        });
    assert!(captures.is_empty());
    assert!(matches!(
        comp.stages[0].nodes[&window].sm.state(),
        WindowCompositorState::Compositing { .. }
    ));
    let end_ms = timeline.scheduled_end_ms().unwrap();
    comp.present_frame(&mut timeline, (end_ms + 1) * 1_000_000, None);
    assert!(!comp.stages[0].nodes.contains_key(&window));
    comp.tick_post_slide_hold((end_ms + 1) * 1_000_000 + stage::FADE_NS);
    assert!(!comp.stages[0].visible);
    assert!(comp.pending_exits.is_empty());
    comp.cancel_and_hide();
}

#[test]
fn mismatched_or_expired_pending_exit_skips_popout_without_a_placeholder() {
    let area = Rect::new(0, 0, 640, 360);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let rect = Rect::new(0, 0, 320, 360);
    let window = WindowId(1);
    stage_exit_fixture(&mut comp, window, rect);
    let tile = crate::layout::TilePlacement {
        window,
        monitor: 0,
        workspace: 1,
        rect,
    };
    let handle = crate::model::HandleFingerprint { hwnd: 123, pid: 42 };
    assert!(comp.stage_exit_source(&tile, handle));
    comp.remove_source(window, |_| {});

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 260,
        ..crate::config::MotionSection::DEFAULT
    });
    let mismatched_rect = Rect::new(12, 0, 320, 360);
    let mismatched = TrackTarget {
        window,
        start: Pose::opaque(mismatched_rect),
        end: Pose::exit_popout(mismatched_rect),
        native_scale: false,
    };
    let t0 = comp.origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(1, t0, TransitionKind::ReflowOrSwap, &[mismatched]);
    assert!(!comp.prepare_transition(
        &mut timeline,
        t0,
        None,
        &[mismatched],
        &HashMap::new(),
        None,
        TransitionKind::ReflowOrSwap,
        false,
    ));
    assert!(comp.stages[0].nodes.is_empty());
    assert_eq!(comp.pending_exits.len(), 1);

    comp.pending_exits[0].captured_at -= PENDING_EXIT_TTL;
    comp.expire_departures();
    assert!(comp.pending_exits.is_empty());

    let matching = TrackTarget {
        window,
        start: Pose::opaque(rect),
        end: Pose::exit_popout(rect),
        native_scale: false,
    };
    timeline.start_or_retarget(2, t0 + 1, TransitionKind::ReflowOrSwap, &[matching]);
    assert!(!comp.prepare_transition(
        &mut timeline,
        t0 + 1,
        None,
        &[matching],
        &HashMap::new(),
        None,
        TransitionKind::ReflowOrSwap,
        false,
    ));
    assert!(comp.stages[0].nodes.is_empty());
    assert!(!comp.stages[0].visible);
    timeline.cancel();
    comp.cancel_and_hide();
}

#[test]
fn workspace_slide_enrolls_resized_and_hidden_paint_windows_and_holds_until_validated() {
    let area = Rect::new(0, 0, 1280, 720);
    let third_a = Rect::new(0, 0, 420, 720);
    let half_a = Rect::new(0, 0, 640, 720);
    let half_b = Rect::new(640, 0, 640, 720);
    let display = test_display("primary", true, area, 96, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let win_a = WindowId(1);
    let win_b = WindowId(2);
    let win_unchanged = WindowId(3);
    stage_exit_fixture(&mut comp, win_a, third_a);
    stage_exit_fixture(&mut comp, win_b, half_b);
    stage_exit_fixture(&mut comp, win_unchanged, half_a);

    // Window B already matches half_b bounds, but was marked pending_hidden_paint.
    comp.mark_pending_hidden_paint(&[win_b]);
    let start = origin.elapsed().as_nanos() as u64;
    let slide_dur = 165_000_000u64;
    {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.is_workspace_slide = true;
        stage.active_generation = 7;

        let node_a = stage.nodes.get_mut(&win_a).unwrap();
        node_a.source_frame = third_a;
        node_a.end_pose = Pose::opaque(half_a);
        node_a.shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        node_a.engine_hint = ClientEngineHint::ChromiumElectron;
        node_a.source_dpi = 96;
        node_a.sm.apply(NodeEvent::BeginPrepare {
            generation: 7,
            now_ns: start,
        });
        node_a.sm.apply(NodeEvent::CommitMotion {
            generation: 7,
            started_ns: start,
            deadline_ns: start + slide_dur,
        });

        let node_b = stage.nodes.get_mut(&win_b).unwrap();
        node_b.source_frame = half_b;
        node_b.end_pose = Pose::opaque(half_b);
        node_b.shape = TileTransitionShape::ConstantSize;
        node_b.engine_hint = ClientEngineHint::ChromiumElectron;
        node_b.source_dpi = 96;
        node_b.sm.apply(NodeEvent::BeginPrepare {
            generation: 7,
            now_ns: start,
        });
        node_b.sm.apply(NodeEvent::CommitMotion {
            generation: 7,
            started_ns: start,
            deadline_ns: start + slide_dur,
        });

        let node_c = stage.nodes.get_mut(&win_unchanged).unwrap();
        node_c.source_frame = half_a;
        node_c.end_pose = Pose::opaque(half_a);
        node_c.shape = TileTransitionShape::ConstantSize;
        node_c.source_dpi = 96;
        node_c.sm.apply(NodeEvent::BeginPrepare {
            generation: 7,
            now_ns: start,
        });
        node_c.sm.apply(NodeEvent::CommitMotion {
            generation: 7,
            started_ns: start,
            deadline_ns: start + slide_dur,
        });
    }

    let mut timeline = MotionTimeline::with_capacity(3);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        workspace_switch_ms: 165,
        ..Default::default()
    });
    let tracks = [
        TrackTarget {
            window: win_a,
            start: Pose::opaque(half_a).shifted(1280, 0),
            end: Pose::opaque(half_a),
            native_scale: false,
        },
        TrackTarget {
            window: win_b,
            start: Pose::opaque(half_b).shifted(1280, 0),
            end: Pose::opaque(half_b),
            native_scale: false,
        },
        TrackTarget {
            window: win_unchanged,
            start: Pose::opaque(half_a).shifted(1280, 0),
            end: Pose::opaque(half_a),
            native_scale: false,
        },
    ];
    timeline.start_or_retarget(7, start, TransitionKind::WorkspaceSwitch, &tracks);

    let hwnds = HashMap::from([(win_a, 101), (win_b, 102), (win_unchanged, 103)]);
    let targets =
        comp.after_placement_workspace(area, &timeline, &hwnds, &[], |_, _, _, base| base);
    // Only the resized (win_a) and pending-hidden-paint (win_b) windows enroll.
    assert_eq!(targets.len(), 2);
    assert!(
        targets
            .iter()
            .any(|t| t.window == win_a && t.was_uncloaked_resize)
    );
    assert!(
        targets
            .iter()
            .any(|t| t.window == win_b && t.was_uncloaked_resize)
    );
    assert!(!targets.iter().any(|t| t.window == win_unchanged));
    assert!(comp.stages[0].nodes[&win_a].plan.is_some());
    assert!(comp.stages[0].nodes[&win_b].plan.is_some());
    assert!(comp.stages[0].nodes[&win_unchanged].plan.is_none());

    // Reaching slide end holds the stage covered in WaitingForNativeFrame.
    let end_ns = start + slide_dur + 5_000_000;
    comp.present_frame(&mut timeline, end_ns, Some(area));
    assert!(comp.stages[0].visible);
    assert!(comp.has_post_slide_hold());
    assert!(matches!(
        comp.stages[0].nodes[&win_a].sm.state(),
        WindowCompositorState::WaitingForNativeFrame { .. }
    ));
    assert!(matches!(
        comp.stages[0].nodes[&win_b].sm.state(),
        WindowCompositorState::WaitingForNativeFrame { .. }
    ));
    assert!(comp.pending_hidden_paint.contains_key(&win_b));

    // Stale FrameReady from an older generation must NOT clear pending_hidden_paint.
    comp.on_capture_event(
        CaptureEvent::FrameReady {
            generation: 6,
            window: win_b,
            monitor_id: 0,
            dominant_bg_bgra: None,
            edge_bands: None,
            interior_edge_density: 12.0,
            content_hash: 98,
            frame_ns: Some(end_ns),
            capture_startup_us: None,
            saw_transient: false,
            exposed_cells: Some(60),
            readback_slot: None,
            frame_seq: 1,
            frame_token: 0,
            newest_received_seq: 1,
            client_paint_ms: Some(120.0),
            reason: HandoffReason::ValidatedFrame,
            is_shown: false,
        },
        None,
        end_ns,
    );
    assert!(comp.pending_hidden_paint.contains_key(&win_b));

    // Validating win_a and win_b clears pending_hidden_paint and allows retirement.
    let ready_ns = end_ns + 40_000_000;
    for w in [win_a, win_b] {
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: 7,
                window: w,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 12.0,
                content_hash: 99,
                frame_ns: Some(ready_ns),
                capture_startup_us: None,
                saw_transient: false,
                exposed_cells: Some(60),
                readback_slot: None,
                frame_seq: 1,
                frame_token: 0,
                newest_received_seq: 1,
                client_paint_ms: Some(120.0),
                reason: HandoffReason::ValidatedFrame,
                is_shown: false,
            },
            None,
            ready_ns,
        );
    }
    assert!(!comp.pending_hidden_paint.contains_key(&win_b));
    comp.tick_post_slide_hold(ready_ns + 20_000_000);
    comp.tick_post_slide_hold(ready_ns + 20_000_000 + stage::FADE_NS);
    assert!(!comp.has_post_slide_hold());
    assert!(!comp.stages[0].visible);
    comp.cancel_and_hide();
}

#[test]
fn on_windows_hidden_tracks_unvalidated_growing_windows_for_next_reveal() {
    let area = Rect::new(0, 0, 1280, 720);
    let half = Rect::new(0, 0, 640, 720);
    let display = test_display("primary", true, area, 96, 120);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let win = WindowId(1);
    stage_exit_fixture(&mut comp, win, half);
    {
        let node = comp.stages[0].nodes.get_mut(&win).unwrap();
        node.shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        });
    }
    comp.on_windows_hidden(&[win]);
    assert!(comp.pending_hidden_paint.contains_key(&win));
    comp.remove_source(win, |_| {});
    assert!(!comp.pending_hidden_paint.contains_key(&win));
    comp.cancel_and_hide();
}

#[test]
fn interrupted_close_popout_starts_from_visible_mid_slide_pose() {
    let area = Rect::new(0, 0, 1280, 720);
    let dest = Rect::new(640, 0, 640, 720);
    let mid_slide = Pose::opaque(Rect::new(320, 0, 640, 720));
    let display = test_display("primary", true, area, 96, 60);
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let window = WindowId(1);
    stage_exit_fixture(&mut comp, window, dest);
    {
        let node = comp.stages[0].nodes.get_mut(&window).unwrap();
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        });
        node.current_pose = mid_slide;
    }
    let tile = crate::layout::TilePlacement {
        window,
        monitor: 0,
        workspace: 1,
        rect: dest,
    };
    let handle = crate::model::HandleFingerprint { hwnd: 123, pid: 42 };
    assert!(comp.stage_exit_source(&tile, handle));
    comp.remove_source(window, |_| {});

    // Close reflow builds its track from the model rect (`dest`), while the
    // PopOut must start from the visible `mid_slide` pose.
    let target = TrackTarget {
        window,
        start: Pose::opaque(dest),
        end: Pose::exit_popout(dest),
        native_scale: false,
    };
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 260,
        ..Default::default()
    });
    let t0 = comp.origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(2, t0, TransitionKind::ReflowOrSwap, &[target]);
    assert!(comp.prepare_transition(
        &mut timeline,
        t0,
        None,
        &[target],
        &HashMap::new(),
        None,
        TransitionKind::ReflowOrSwap,
        false,
    ));
    let node = &comp.stages[0].nodes[&window];
    assert_eq!(node.start_pose, mid_slide);
    assert_eq!(node.end_pose, Pose::exit_popout(mid_slide.rect));
    comp.cancel_and_hide();
}

#[test]
fn parse_hex_bgra_rejects_non_ascii_and_signed_inputs_without_panicking() {
    let fallback = [1, 2, 3, 255];
    assert_eq!(parse_hex_bgra("#ceb8f8", fallback), [0xf8, 0xb8, 0xce, 255]);
    assert_eq!(parse_hex_bgra("#aé123", fallback), fallback);
    assert_eq!(parse_hex_bgra("#+1abcd", fallback), fallback);
    assert_eq!(parse_hex_bgra("ceb8f8", fallback), fallback);
    assert_eq!(parse_hex_bgra("#12345", fallback), fallback);
}

#[test]
fn terminals_animate_without_waiting_for_a_verdict_on_dark_pixels() {
    use super::planning::{ResizeKind, StageLaunch, TERMINAL_EXTRA_NS};
    assert_eq!(
        ClientEngineHint::from_window_class("CASCADIA_HOSTING_WINDOW_CLASS"),
        ClientEngineHint::Terminal
    );
    let area = Rect::new(0, 0, 2880, 1800);
    let display = test_display("primary", true, area, 168, 120);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let launch = StageLaunch::new(&comp.stages[0], &comp.config, false, false);
    let mut node = WindowNode::new(WindowId(1), &comp.dev.gpu, &comp.dev.dcomp).unwrap();
    node.source_frame = Rect::new(119, 32, 1354, 1736);
    node.end_pose = Pose::opaque(Rect::new(119, 32, 2729, 858));
    node.shape = TileTransitionShape::Reshape { cached_dest: false };
    let (start_ns, duration_ns) = (10_000_000, 260_000_000);
    let mut hold_ns = |hint| {
        node.engine_hint = hint;
        let kind = ResizeKind::Placement {
            large_shrink: false,
        };
        let resize = launch.profile(&mut node, kind, &mut comp.diag, &|_, _, _, base| base);
        let plan = launch.handoff(&node, resize, start_ns, duration_ns);
        assert!(plan.wait_reason.is_some());
        plan.hard_deadline_ns - plan.slide_end_ns
    };
    assert_eq!(hold_ns(ClientEngineHint::Terminal), TERMINAL_EXTRA_NS);
    let native = hold_ns(ClientEngineHint::NativeFast);
    let electron = hold_ns(ClientEngineHint::ChromiumElectron);
    assert!(TERMINAL_EXTRA_NS < native && native < electron);
}

/// A plain window outside every display. The test decides what is on "screen".
fn far_window(rect: Rect) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, SW_SHOWNOACTIVATE, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_POPUP,
    };
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("a window that slides in"),
            WS_POPUP,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    }
}

#[test]
fn a_tile_that_keeps_its_size_stays_in_sight_while_a_key_resizes_the_others() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    // Otherwise the windows would be larger than asked for.
    let _ = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let area = Rect::new(20_000, 20_000, 640, 400);
    let origin = Instant::now();
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let upper = |height| Rect::new(20_000, 20_000, 320, height);
    let lower = |top| Rect::new(20_000, 20_000 + top, 320, 400 - top);
    let beside = Rect::new(20_320, 20_000, 320, 400);
    let rests = WindowId(3);
    let handles: HashMap<_, _> = [
        (WindowId(1), upper(200)),
        (WindowId(2), lower(200)),
        (rests, beside),
    ]
    .map(|(window, rect)| (window, far_window(rect).0 as isize))
    .into();
    let kind = TransitionKind::SmallAdjustment;
    let mut timeline = MotionTimeline::with_capacity(3);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        ..Default::default()
    });
    let mut last = None;
    // The key stays down, so the next step interrupts this one.
    for (generation, from) in [(1, 200), (2, 210)] {
        let to = from + 10;
        let targets = [
            (WindowId(1), upper(from), upper(to)),
            (WindowId(2), lower(from), lower(to)),
            (rests, beside, beside),
        ]
        .map(|(window, start, end)| TrackTarget {
            window,
            start: Pose::opaque(start),
            end: Pose::opaque(end),
            native_scale: true,
        });
        let now = origin.elapsed().as_nanos() as u64;
        comp.sync_composed(None, &mut timeline, now);
        timeline.start_or_retarget(generation, now, kind, &targets);
        assert!(comp.prepare_transition(
            &mut timeline,
            now,
            None,
            &targets,
            &handles,
            Some(WindowId(1)),
            kind,
            true,
        ));
        let nodes = &comp.stages[0].nodes;
        assert!(nodes.values().all(|node| node.attached_to_scene));
        assert_eq!(
            nodes[&rests].authoritative,
            AuthoritativeContent::LiveWindow
        );
        // A new live picture would be empty at first.
        let live = nodes[&rests].live.as_ref().unwrap().visual.clone();
        assert!(last.is_none_or(|last| last == live));
        last = Some(live);
        comp.after_placement(&mut timeline, &handles, &[], &[], |_, _, _, base| base);
        assert!(comp.stages[0].nodes[&rests].attached_to_scene);
    }
    comp.cancel_and_hide();
    for hwnd in handles.into_values() {
        let _ =
            unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(HWND(hwnd as *mut _)) };
    }
}

#[test]
fn a_workspace_that_slides_in_stays_on_its_display() {
    // The window comes from where the neighbor display is.
    let here = Rect::new(20_000, 20_000, 640, 360);
    let neighbor = Rect::new(20_640, 20_000, 640, 360);
    let displays = [
        test_display("here", true, here, 96, 60),
        test_display("neighbor", false, neighbor, 96, 60),
    ];
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&displays, origin, Default::default()).unwrap();
    let hwnd = far_window(here);
    let window = WindowId(1);
    let target = TrackTarget {
        window,
        start: Pose::opaque(here).shifted(here.width, 0),
        end: Pose::opaque(here),
        native_scale: false,
    };
    let kind = TransitionKind::MoveAndFollow;
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        ..Default::default()
    });
    let now = origin.elapsed().as_nanos() as u64;
    timeline.start_or_retarget(1, now, kind, &[target]);
    timeline.set_home(here);
    assert!(comp.prepare_transition(
        &mut timeline,
        now,
        None,
        &[target],
        &HashMap::from([(window, hwnd.0 as isize)]),
        Some(window),
        kind,
        false,
    ));
    let node = &comp.stages[0].nodes[&window];
    assert!(node.local_path.is_none(), "it is no monitor transfer");
    assert_eq!(node.start_pose.rect, neighbor);
    assert!(!comp.stages[1].visible);
    assert!(comp.stages[1].nodes.is_empty());

    // Nobody waits for a window that slides out.
    let leaver = TrackTarget {
        start: target.end,
        end: Pose::opaque(here).shifted(-here.width, 0),
        ..target
    };
    let now = origin.elapsed().as_nanos() as u64;
    timeline.cancel();
    timeline.start_or_retarget(2, now, kind, &[leaver]);
    timeline.set_home(here);
    let handles = HashMap::from([(window, hwnd.0 as isize)]);
    assert!(comp.prepare_transition(
        &mut timeline,
        now,
        None,
        &[leaver],
        &handles,
        None,
        kind,
        false,
    ));
    let watched = comp.after_placement(&mut timeline, &handles, &[window], &[], |_, _, _, b| b);
    assert!(watched.is_empty());
    let plan = comp.stages[0].nodes[&window].plan.unwrap();
    assert!(plan.wait_reason.is_none());
    comp.cancel_and_hide();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
}

/// Windows draws the old motion until it has the new one, so both have to agree on where the
/// tile is and when.
#[test]
fn an_interrupted_tile_goes_on_from_where_it_is_at_that_time() {
    let area = Rect::new(20_000, 20_000, 1280, 360);
    let origin = Instant::now();
    let display = test_display("one", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
    let window = WindowId(1);
    let first = Pose::opaque(Rect::new(area.x, area.y, 200, 200));
    let hwnd = far_window(first.rect);
    let handles = HashMap::from([(window, hwnd.0 as isize)]);
    let kind = TransitionKind::ReflowOrSwap;
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(crate::config::MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 400,
        ..Default::default()
    });
    let mut from = first;
    let mut old: Option<(Pose, Pose, crate::timeline::SlideTiming)> = None;
    for step in 1..=6 {
        let now = origin.elapsed().as_nanos() as u64;
        comp.sync_composed(None, &mut timeline, now);
        let target = TrackTarget {
            window,
            start: from,
            end: first.shifted(step * 150, 0),
            native_scale: false,
        };
        timeline.start_or_retarget(step as u64, now, kind, &[target]);
        assert!(comp.prepare_transition(
            &mut timeline,
            now,
            None,
            &[target],
            &handles,
            Some(window),
            kind,
            false,
        ));
        assert!(comp.launched.is_some(), "it moves before the window does");
        assert!(comp.goes_on_from_ns.is_none(), "Windows has the tiles");
        comp.after_placement(&mut timeline, &handles, &[], &[], |_, _, _, b| b);
        let start = comp.stages[0].nodes[&window].start_pose;
        let timing = timeline.track_resize_timing(window).unwrap();
        if let Some((a, b, old)) = old {
            let at = |ns: u64| {
                let t = ns.saturating_sub(old.start_ns) as f64 / old.duration_ns as f64;
                Pose::interpolate(a, b, old.sample(t.min(1.0))).rect.x
            };
            let place = at(timing.start_ns);
            assert!((start.rect.x - place).abs() <= 1, "{start:?} not {place}");
            assert!(place > a.rect.x, "it has moved meanwhile");
        }
        old = Some((start, target.end, timing));
        from = target.end;
        std::thread::sleep(Duration::from_millis(70));
    }
    comp.cancel_and_hide();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
}

/// Moves one tile on each of two displays, with a command of its own for each display.
fn two_displays_move(
    durations_ms: [u64; 2],
) -> (
    HybridCompositor,
    MotionTimeline,
    [windows::Win32::Foundation::HWND; 2],
    [u64; 2],
) {
    let areas = [20_000, 20_640].map(|x| Rect::new(x, 20_000, 640, 360));
    let displays = [
        test_display("one", true, areas[0], 96, 60),
        test_display("two", false, areas[1], 96, 60),
    ];
    let origin = Instant::now();
    let mut comp = HybridCompositor::new(&displays, origin, Default::default()).unwrap();
    let mut timeline = MotionTimeline::with_capacity(1);
    let kind = TransitionKind::ReflowOrSwap;
    let windows = areas.map(|area| far_window(Rect::new(area.x, area.y, 200, 200)));
    let handles: HashMap<_, _> = (1..)
        .map(WindowId)
        .zip(windows.map(|h| h.0 as isize))
        .collect();
    // The second display gets a command while a tile still moves on the first.
    for (i, area) in areas.into_iter().enumerate() {
        let start = Pose::opaque(Rect::new(area.x, area.y, 200, 200));
        let target = TrackTarget {
            window: WindowId(i as u32 + 1),
            start,
            end: start.shifted(300, 0),
            native_scale: false,
        };
        timeline.cancel();
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: durations_ms[i],
            ..Default::default()
        });
        let now = origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(i as u64 + 1, now, kind, &[target]);
        assert!(comp.prepare_transition(
            &mut timeline,
            now,
            None,
            &[target],
            &handles,
            None,
            kind,
            false,
        ));
        comp.after_placement(&mut timeline, &handles, &[], &[], |_, _, _, b| b);
    }
    let ends = [0, 1].map(|i| {
        let mut nodes = comp.stages[i].nodes.values();
        nodes.find_map(WindowNode::motion_end_ns).unwrap()
    });
    assert!(comp.stages[0].visible && comp.stages[1].visible);
    (comp, timeline, windows, ends)
}

#[test]
fn a_short_motion_does_not_end_a_longer_one_on_another_display() {
    let (mut comp, mut timeline, windows, [first, second]) = two_displays_move([2_000, 60]);
    assert!(second < first);
    let ends = |comp: &HybridCompositor| [0, 1].map(|i| comp.stages[i].has_post_slide_hold());
    for now in [second, first - 1] {
        comp.present_frame(&mut timeline, now, None);
        assert!(!ends(&comp)[0], "its tile still moves");
    }
    comp.present_frame(&mut timeline, first, None);
    assert!(ends(&comp)[0]);
    for hwnd in windows {
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
    }
}

#[test]
fn every_display_ends_its_own_motion() {
    let (mut comp, mut timeline, windows, [first, second]) = two_displays_move([180; 2]);
    assert!(first < second);
    assert!(comp.runs_elsewhere(2) && !comp.stages[0].runs(2));

    // Landed tiles may still wait for their app.
    let ends = |comp: &HybridCompositor| [0, 1].map(|i| comp.stages[i].has_post_slide_hold());
    comp.present_frame(&mut timeline, first - 1, None);
    assert_eq!(ends(&comp), [false, false]);
    comp.present_frame(&mut timeline, first, None);
    assert_eq!(ends(&comp), [true, false]);

    // Even a motion without a timeline comes to its end.
    timeline.cancel();
    comp.tick_post_slide_hold(second - 1);
    assert!(!ends(&comp)[1] && !comp.has_landed_tiles(second - 1));
    assert!(comp.has_landed_tiles(second));
    comp.tick_post_slide_hold(second);
    assert!(ends(&comp)[1]);
    for late_ms in [400, 500] {
        comp.tick_post_slide_hold(second + late_ms * 1_000_000);
    }
    assert!(!comp.is_visible());
    for hwnd in windows {
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
    }
}

#[test]
fn a_hidden_resize_counts_as_painted_after_a_while_but_is_still_checked() {
    let area = Rect::new(0, 0, 640, 360);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let (quick, slow, covered) = (WindowId(1), WindowId(2), WindowId(3));
    comp.paint_ns.insert(slow, 400_000_000);
    comp.mark_hidden_resize(&[quick, slow]);
    comp.mark_pending_hidden_paint(&[covered]);
    let now = comp.origin.elapsed().as_nanos() as u64;
    let left = |w| comp.pending_hidden_paint[&w].saturating_sub(now) / 1_000_000;
    assert!((400..=450).contains(&left(quick)));
    assert!((750..=800).contains(&left(slow)), "twice its usual time");
    assert_eq!(comp.pending_hidden_paint[&covered], NEVER_NS);
}

/// A hidden overlay that lost its tiles at once would flash the wallpaper.
#[test]
fn a_hidden_stage_keeps_its_tiles_until_it_has_left_the_screen() {
    let area = Rect::new(0, 0, 640, 360);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let window = WindowId(1);
    stage_exit_fixture(&mut comp, window, area);
    let begin = |comp: &mut HybridCompositor| {
        let stage = &mut comp.stages[0];
        stage.visible = true;
        let node = stage.nodes.get_mut(&window).unwrap();
        node.attached_to_scene = true;
        node.sm.apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        });
    };
    let keeps = |comp: &HybridCompositor| {
        let node = &comp.stages[0].nodes[&window];
        (node.attached_to_scene, node.has_source_backing())
    };
    begin(&mut comp);

    // The user clicked: the stage fades, and nothing jumps back meanwhile.
    comp.fade_out(1_000_000);
    assert!(comp.is_visible() && !comp.stages[0].has_active_nodes());
    comp.fade_out(20_000_000);
    comp.tick_post_slide_hold(1_000_000 + stage::FADE_NS - 1);
    assert!(comp.is_visible());
    let gone_ns = 1_000_000 + stage::FADE_NS;
    comp.tick_post_slide_hold(gone_ns);
    assert!(!comp.is_visible() && comp.is_leaving());
    assert_eq!(keeps(&comp), (true, true));

    comp.empty_hidden_stages(gone_ns + 30_000_000);
    assert_eq!(keeps(&comp), (true, true), "DWM may still show it");
    comp.empty_hidden_stages(gone_ns + 60_000_000);
    assert!(!comp.is_leaving());
    assert_eq!(keeps(&comp), (false, false));

    // A command that comes sooner clears the stage itself, with its own tiles.
    begin(&mut comp);
    comp.cancel_and_hide();
    assert!(comp.is_leaving() && !comp.is_visible());
    let mut timeline = MotionTimeline::with_capacity(1);
    comp.stages[0].begin_transition(&mut timeline, false);
    assert!(!comp.is_leaving());
    assert!(!keeps(&comp).0);
}

/// Its captures end once it is done, but the app may still change.
#[test]
fn a_finished_tile_follows_its_window_while_a_neighbor_waits() {
    let area = Rect::new(0, 0, 640, 360);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let (done, waits) = (WindowId(1), WindowId(2));
    stage_exit_fixture(&mut comp, done, Rect::new(0, 0, 320, 360));
    stage_exit_fixture(&mut comp, waits, Rect::new(320, 0, 320, 360));
    let app = unsafe {
        windows::Win32::UI::WindowsAndMessaging::CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("a finished app"),
            Default::default(),
            0,
            0,
            320,
            360,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    let stage = &mut comp.stages[0];
    stage.visible = true;
    stage
        .nodes
        .get_mut(&waits)
        .unwrap()
        .sm
        .apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        });
    let node = stage.nodes.get_mut(&done).unwrap();
    node.hwnd = app.0 as isize;
    for event in [
        NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        },
        NodeEvent::Recover {
            reason: RecoveryReason::EmergencyStop,
        },
        NodeEvent::RecoveryComplete,
    ] {
        node.sm.apply(event);
    }
    stage.active_generation = 1;
    stage.pending_reveal_handoffs.push((1, done));

    comp.retire_idle_stages(1);
    assert!(
        !comp.stages[0].nodes[&done].follows_window,
        "the app never proved that it has painted"
    );
    let node = comp.stages[0].nodes.get_mut(&done).unwrap();
    node.validated_reason = Some(HandoffReason::ValidatedFrame);
    comp.retire_idle_stages(2);
    let stage = &comp.stages[0];
    assert!(stage.visible && stage.dissolve_until_ns.is_none());
    assert!(stage.nodes[&done].follows_window);
    assert!(!stage.nodes[&waits].follows_window);

    // Its window turns out to be half painted. The good picture is still there.
    comp.on_capture_event(
        CaptureEvent::ReadinessRevoked {
            generation: 1,
            window: done,
            monitor_id: 0,
            frame_seq: 2,
            reason: crate::render::compositor::diagnostics::RejectReason::DarkBlankFill,
        },
        None,
        3,
    );
    let node = &comp.stages[0].nodes[&done];
    assert!(!node.follows_window && node.live.is_none());
    assert!(node.sm.is_active(), "it waits again");
    comp.cancel_and_hide();
    unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(app).unwrap() };
}

/// The session stops calling `present_frame` once the tiles have landed.
#[test]
fn a_late_layout_arrives_after_the_landing_and_the_end_waits_for_it() {
    const MS: u64 = 1_000_000;
    let window = WindowId(1);
    let (mut comp, mut timeline) = grow_electron(123, |_| {});
    let landed_ns = timeline.scheduled_end_ms().unwrap() * MS;
    comp.present_frame(&mut timeline, landed_ns + MS, None);
    assert!(!timeline.is_active() && comp.has_post_slide_hold());

    let (event, frame) = painted_growth(&comp);
    let came_ns = landed_ns + 40 * MS;
    comp.on_capture_event(event, frame, came_ns);
    let shown = |comp: &HybridCompositor| comp.stages[0].nodes[&window].authoritative;
    comp.tick_post_slide_hold(came_ns + 63 * MS);
    assert_eq!(shown(&comp), AuthoritativeContent::SourceSnapshot);
    comp.tick_post_slide_hold(came_ns + 65 * MS);
    assert_eq!(shown(&comp), AuthoritativeContent::ValidatedDestination);

    // The app confirms it meanwhile. The end does not cut the dissolve short.
    let node = comp.stages[0].nodes.get_mut(&window).unwrap();
    node.validated_ready_at_ns = Some(came_ns);
    node.validated_reason = Some(HandoffReason::ValidatedFrame);
    comp.tick_post_slide_hold(came_ns + 170 * MS);
    assert!(comp.stages[0].has_active_nodes());
    comp.tick_post_slide_hold(came_ns + 180 * MS);
    assert!(!comp.stages[0].has_active_nodes());
    comp.cancel_and_hide();
}

/// The end of the overlay is a dissolve itself. One more before it would double the wait.
#[test]
fn a_layout_confirmed_after_the_landing_appears_with_the_end_of_the_overlay() {
    const MS: u64 = 1_000_000;
    let window = WindowId(1);
    let (mut comp, mut timeline) = grow_electron(123, |_| {});
    let landed_ns = timeline.scheduled_end_ms().unwrap() * MS;
    comp.present_frame(&mut timeline, landed_ns + MS, None);
    let (_, mut frame) = painted_growth(&comp);
    frame.as_mut().unwrap().frame_seq = 1;
    let came_ns = landed_ns + 40 * MS;
    comp.on_capture_event(
        CaptureEvent::FrameReady {
            generation: 12,
            window,
            monitor_id: 0,
            dominant_bg_bgra: None,
            edge_bands: None,
            interior_edge_density: 1.0,
            content_hash: 5,
            frame_ns: Some(came_ns),
            capture_startup_us: None,
            saw_transient: false,
            exposed_cells: Some(64),
            readback_slot: None,
            frame_seq: 1,
            frame_token: 1,
            newest_received_seq: 1,
            client_paint_ms: None,
            reason: HandoffReason::ValidatedFrame,
            is_shown: false,
        },
        frame,
        came_ns,
    );
    let node = &comp.stages[0].nodes[&window];
    assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
    comp.tick_post_slide_hold(came_ns + 17 * MS);
    let stage = &comp.stages[0];
    assert!(!stage.has_active_nodes());
    assert!(stage.dissolve_until_ns.is_some(), "it leaves already");
    comp.cancel_and_hide();
}

/// A stream of new pictures may delay the end a little, but not forever.
#[test]
fn an_app_that_never_stops_painting_cannot_hold_the_overlay() {
    let window = WindowId(1);
    let (mut comp, _) = grow_electron(123, |_| {});
    let node = comp.stages[0].nodes.get_mut(&window).unwrap();
    let limit_ns = node.plan.unwrap().hard_deadline_ns;
    for i in 0..200 {
        node.blend_until_ns = Some(limit_ns.saturating_sub(1_000_000_000) + i * 33_000_000);
        node.keep_until_blended(12);
    }
    assert_eq!(node.plan.unwrap().hard_deadline_ns, limit_ns + 120_000_000);
    comp.cancel_and_hide();
}

#[test]
fn a_window_that_closes_while_the_overlay_leaves_goes_with_it() {
    let area = Rect::new(0, 0, 640, 360);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let window = WindowId(1);
    let fixture = |comp: &mut HybridCompositor| {
        stage_exit_fixture(comp, window, area);
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.nodes.get_mut(&window).unwrap().attached_to_scene = true;
    };
    let drawn = |comp: &HybridCompositor| {
        let node = comp.stages[0].nodes.get(&window);
        node.is_some_and(|n| n.attached_to_scene && n.has_source_backing())
    };
    // It closes during the fade, just after it, or in the middle of its own motion.
    for phase in 0..3 {
        fixture(&mut comp);
        match phase {
            0 => assert!(comp.fade_out(1)),
            1 => comp.cancel_and_hide(),
            _ => {
                let node = comp.stages[0].nodes.get_mut(&window).unwrap();
                node.sm.apply(NodeEvent::BeginPrepare {
                    generation: 1,
                    now_ns: 0,
                });
            }
        }
        comp.remove_source(window, |_| {});
        assert!(drawn(&comp), "phase {phase}");
        comp.cancel_and_hide();
        assert!(comp.is_leaving());
        comp.empty_hidden_stages(u64::MAX);
        assert!(comp.stages[0].nodes.is_empty(), "phase {phase}");
    }
    // A stage at rest has nothing to hide.
    fixture(&mut comp);
    comp.stages[0].visible = false;
    comp.remove_source(window, |_| {});
    assert!(comp.stages[0].nodes.is_empty());
}

#[test]
fn only_a_fullscreen_window_loses_its_frame() {
    let area = Rect::new(0, 40, 1920, 1040);
    let full = Rect::new(0, 0, 1920, 1080);
    let tile = Rect::new(8, 48, 1904, 1024);
    let away = |r: Rect| Rect::new(r.x - 1920, r.y, r.width, r.height);
    let mut known = EdgeFills::default();
    let mut framed = |rects| {
        let config = HybridCompositorConfig::default();
        let window = (WindowId(1), None, rects);
        let scale = SnapshotScale {
            dpi_x: 120,
            hdr_white_level: None,
        };
        prepare::frame_look(&mut known, &config, (scale, area), window, true).framed
    };
    assert!(framed([tile, tile]) && framed([away(tile), tile]) && framed([area, area]));
    // Its workspace slides in or out.
    assert!(!framed([full, away(full)]) && !framed([away(full), full]));
}

/// One tile has moved, and the picture of another window is in the store.
fn compositor_after_a_motion() -> HybridCompositor {
    let (mut comp, timeline) = grow_electron(123, |_| {});
    let (event, frame) = painted_growth(&comp);
    let now_ns = (timeline.scheduled_end_ms().unwrap() - 125) * 1_000_000;
    comp.on_capture_event(event, frame, now_ns);
    comp.cancel_and_hide();
    assert_eq!(comp.stages[0].nodes.len(), 1);
    let area = Rect::new(0, 0, 320, 192);
    let source = DisposableSurface::create(area, true).unwrap();
    let visible = [(WindowId(2), source.raw_handle(), area)];
    let target = comp.build_warm_cache_targets(&visible, 0, Occasion::Idle);
    finish_warm_capture(&mut comp, target[0]);
    assert_eq!(comp.pool_stats().active_entries, 1);
    comp
}

/// A bar that starts again takes its room on the display, and gives it back.
#[test]
fn other_room_for_windows_keeps_the_device_and_the_pictures() {
    let mut comp = compositor_after_a_motion();
    let (gpu, stored) = (comp.gpu_context(), comp.pool_stats());
    for left in [60, 0, 60] {
        let area = Rect::new(left, 0, 1280 - left, 720);
        let display = test_display("primary", true, area, 96, 120);
        let renewed = comp.rebuild(&[display]).unwrap();
        assert_eq!(comp.stages.len(), 1);
        assert_eq!(comp.stages[0].area, area);
        assert!(!comp.is_visible());
        // Without a graphics card, Windows can name another device than the one in use.
        if gpu.backend() == crate::render::d3d11::DriverBackend::Hardware {
            assert!(!renewed);
            assert_eq!(comp.gpu_context().device(), gpu.device());
            assert_eq!(comp.pool_stats(), stored);
        }
    }
}

/// Windows would keep 17 threads and 45 MB of every device that is not given back.
#[test]
fn a_device_that_is_given_up_leaves_nothing_behind() {
    let display = test_display("primary", true, Rect::new(0, 0, 1280, 720), 96, 120);
    let mut comp = compositor_after_a_motion();
    let old = comp.gpu_context();
    comp.renew_device(std::slice::from_ref(&display)).unwrap();
    assert_eq!(old.owners_left(), 0, "a new device was made");
    let last = comp.gpu_context();
    drop(comp);
    assert_eq!(last.owners_left(), 0, "the renderer has ended");
}

#[test]
fn the_wallpaper_follows_the_window_that_explorer_draws_it_in() {
    let display = test_display("primary", true, Rect::new(0, 0, 640, 480), 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let source = |comp: &HybridCompositor| comp.stages[0].wallpaper.as_ref().map(|w| w.source);
    let Some(now) = source(&comp) else {
        return; // Explorer does not run here.
    };
    let mut tile = WindowNode::new(WindowId(1), &comp.dev.gpu, &comp.dev.dcomp).unwrap();
    tile.see_through = (0.8, 0.8);
    comp.stages[0].nodes.insert(WindowId(1), tile);
    // A tile that passes others needs a piece of it. Returns whether that had to be made.
    let passes_others = |comp: &mut HybridCompositor| {
        use crate::render::compositor::window_node::SharedThumbHandle;
        use crate::render::compositor::window_node::glass::{Glass, Hides, Veil};
        let (dcomp, stage) = (&comp.dev.dcomp, &mut comp.stages[0]);
        let hides = Hides {
            start: 1.0,
            end: 1.0,
            passes: true,
        };
        let mut is_new = false;
        let glass = || {
            is_new = true;
            let picture = unsafe { dcomp.CreateVisual() }.unwrap();
            Glass::new(dcomp, (picture, SharedThumbHandle(0))).ok()
        };
        let (area, tile) = (stage.area, stage.nodes.get_mut(&WindowId(1)).unwrap());
        tile.hide_below(dcomp, area, (hides, Veil::default()), 0, glass)
            .unwrap();
        let glass = tile.glass_below().unwrap();
        let _ = unsafe { stage.tiles_layer.AddVisual(&glass.root, false, None) };
        is_new
    };
    assert!(passes_others(&mut comp));
    assert!(!passes_others(&mut comp), "it can stay");
    // As if Explorer had started again, or a display was added on the left.
    for old in [(now.0 + 8, now.1), (now.0, now.1.inset(100))] {
        comp.stages[0].wallpaper.as_mut().unwrap().source = old;
        comp.renew_wallpapers();
        assert_eq!(source(&comp), Some(now));
        assert!(passes_others(&mut comp), "the old one shows nothing");
    }
}

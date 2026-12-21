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
    compositor.build_warm_cache_targets(&[], now + 800_000_000);
    assert!(!compositor.cache_warm_due(now + 900_000_000));
}

#[test]
fn cross_monitor_capture_event_routes_to_entering_stage_in_both_display_orders() {
    use crate::render::compositor::handoff::TileTransitionShape;

    let enter = TileTransitionShape::MonitorEnter { cached_dest: false };
    let leave = TileTransitionShape::MonitorLeave;

    // Order A: Portrait (mon 0, MonitorLeave) enumerated BEFORE Primary (mon 1, MonitorEnter).
    // Previously find_map picked mon 0 and failed upload_validated with E_FAIL!
    let order_a = [(0, 42, true, leave), (1, 42, true, enter)];
    assert_eq!(select_capture_target_stage(&order_a, 1, 42), Some(1));
    // Even if a stale event arrives for the departing monitor, MonitorLeave is excluded.
    assert_eq!(select_capture_target_stage(&order_a, 0, 42), None);

    // Order B: Primary (mon 0, MonitorEnter) enumerated BEFORE Portrait (mon 1, MonitorLeave).
    let order_b = [(0, 42, true, enter), (1, 42, true, leave)];
    assert_eq!(select_capture_target_stage(&order_b, 0, 42), Some(0));
    assert_eq!(select_capture_target_stage(&order_b, 1, 42), None);
    // Stale generation never matches.
    assert_eq!(select_capture_target_stage(&order_b, 0, 41), None);
}

#[test]
fn cached_chromium_arrival_keeps_its_layout_until_native_reveal() {
    use crate::render::compositor::handoff::TileTransitionShape::MonitorEnter;
    use crate::render::compositor::scheduler::LocalTransferPath;
    use crate::render::compositor::validation::ClientEngineHint::*;
    use crate::render::compositor::window_node::AuthoritativeContent::{
        CachedDestination, SourceSnapshot, ValidatedDestination,
    };
    use crate::timeline::TransitionKind::MonitorTransfer;

    let keep_arrival_preview = |path, engine, content| {
        keep_arrival_preview(
            MonitorTransfer,
            path,
            MonitorEnter { cached_dest: true },
            engine,
            content,
        )
    };

    let area = Rect::new(0, 0, 2880, 1800);
    let portrait = Rect::new(-1012, 20, 992, 1880);
    let full = Rect::new(119, 32, 2729, 1736);
    let enter = LocalTransferPath::between(area, portrait, full);
    let leave = LocalTransferPath::between(area, full, portrait);
    assert!(keep_arrival_preview(
        enter,
        ChromiumElectron,
        CachedDestination
    ));
    // The outgoing image and a cold arrival still need their usual updates.
    assert!(!keep_arrival_preview(
        leave,
        ChromiumElectron,
        CachedDestination
    ));
    assert!(!keep_arrival_preview(
        enter,
        ChromiumElectron,
        SourceSnapshot
    ));
    assert!(!keep_arrival_preview(
        enter,
        ChromiumElectron,
        ValidatedDestination
    ));
    assert!(!keep_arrival_preview(enter, NativeFast, CachedDestination));
    assert!(!keep_arrival_preview(
        None,
        ChromiumElectron,
        CachedDestination
    ));
}

#[test]
fn cached_chromium_arrival_protects_workspace_split_and_return() {
    use crate::render::compositor::handoff::TileTransitionShape::{Grow, Shrink};
    use crate::render::compositor::validation::ClientEngineHint::{ChromiumElectron, NativeFast};
    use crate::render::compositor::window_node::AuthoritativeContent::{
        CachedDestination, LiveWindow, SourceSnapshot,
    };
    use crate::timeline::TransitionKind::{MoveAndFollow, ReflowOrSwap};

    let keep =
        |kind, shape, content| keep_arrival_preview(kind, None, shape, ChromiumElectron, content);
    let grow = Grow {
        cached_dest: true,
        is_divider: false,
    };
    let divider = Grow {
        cached_dest: true,
        is_divider: true,
    };
    for shape in [grow, Shrink] {
        assert!(keep(MoveAndFollow, shape, CachedDestination));
        assert!(!keep(MoveAndFollow, shape, SourceSnapshot));
        assert!(!keep(ReflowOrSwap, shape, CachedDestination));
    }
    assert!(!keep(MoveAndFollow, Shrink, LiveWindow));
    assert!(!keep(MoveAndFollow, divider, CachedDestination));
    assert!(!keep_arrival_preview(
        MoveAndFollow,
        None,
        grow,
        NativeFast,
        CachedDestination
    ));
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
    let mut node = WindowNode::new(key.window, &dev.gpu, &dev.dcomp, 0.0, [0; 4]).unwrap();
    assert!(departure.take_return(key, &mut node).is_none());
    departure.thumbnail = Some(StillSource::DwmFrozen {
        visual: unsafe { dev.dcomp.CreateVisual() }.unwrap(),
        _thumb: SharedThumbHandle(0),
    });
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
    departure.captured_at -= SOURCE_MAX_AGE;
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
            assert_eq!(Some(node.start_pose), visible);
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
            comp.after_placement(&mut timeline, &handles, &[], |_, _, _, base| base)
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
                let mut node =
                    WindowNode::new(t.window, &comp.dev.gpu, &comp.dev.dcomp, 14.0, [0; 4])
                        .unwrap();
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
fn frame_ready_presents_reshape_grow_enter_immediately_and_defers_shrink_to_landing() {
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
            let mut node =
                WindowNode::new(win, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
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

    // Now verify matching sequences: Reshape, Grow (including StaticQuiescence via
    // transient upload), and MonitorEnter cut immediately; Shrink holds in staged_shrink.
    for (idx, &(win, shape, _, to, is_shrink)) in cases.iter().enumerate() {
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
            },
            Some(frame),
            80_000_000,
        );

        let node = &comp.stages[0].nodes[&win];
        if is_shrink {
            assert!(
                !node.has_validated_gpu_surface,
                "Shrink should hold validated cut until landing"
            );
            assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
            assert!(node.staged_shrink.is_some());
        } else {
            assert!(
                node.has_validated_gpu_surface,
                "{shape:?} must present validated surface immediately in-place"
            );
            assert_eq!(
                node.authoritative,
                AuthoritativeContent::ValidatedDestination
            );
            assert!(node.staged_shrink.is_none());
        }
    }

    // At slide completion (t = 220ms), Shrink transitions to WaitingForNativeFrame
    // and cuts cleanly to the destination surface (using staged_shrink when not cached).
    comp.pool.clear();
    comp.stages[0]
        .nodes
        .get_mut(&WindowId(4))
        .unwrap()
        .validated_ready_at_ns = Some(300_000_000);
    comp.present_frame(&mut timeline, 220_000_000, None);
    let shrink_node = &comp.stages[0].nodes[&WindowId(4)];
    assert!(shrink_node.staged_shrink.is_none());
    assert!(shrink_node.has_validated_gpu_surface);
    assert_eq!(
        shrink_node.authoritative,
        AuthoritativeContent::ValidatedDestination
    );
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
            let mut node =
                WindowNode::new(w, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).expect("node");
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
    assert!(!comp.stages[0].visible);
    let committed = comp.take_committed_handoffs();
    assert!(committed.contains(&(gen_id, win_a, 0)));
    assert!(committed.contains(&(gen_id, win_b, 0)));
}

fn make_frame(gpu: &D3d11Context, gen_id: u64, win: WindowId, w: u32, h: u32) -> ValidatedGpuFrame {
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
    }
}

#[test]
fn invalidation_rejects_inflight_warm_snapshot_and_accepts_fresh_capture() {
    let area = Rect::new(0, 0, 320, 192);
    let display = test_display("primary", true, area, 96, 60);
    let mut comp = HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
    let source = DisposableSurface::create(area, true).unwrap();
    let window = WindowId(1);
    let visible = [(window, source.raw_handle(), area)];
    let finish = |comp: &mut HybridCompositor, target: CaptureTarget| {
        let width = target.target_width as u32;
        let height = target.target_height as u32;
        let mut frame = make_frame(&comp.dev.gpu, 0, window, width, height);
        frame.capture_scale = comp.stages[0].scale;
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
    };
    let old = comp.build_warm_cache_targets(&visible, 0).pop().unwrap();
    comp.invalidate_user_content(window);
    finish(&mut comp, old);
    assert_eq!(comp.pool_stats().uploads, 0);
    assert!(comp.pool.window_appearance_hint(window).0.is_none());
    let fresh = comp.build_warm_cache_targets(&visible, 1).pop().unwrap();
    finish(&mut comp, fresh);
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
            let mut node =
                WindowNode::new(win, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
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

    let targets = comp.after_placement(&mut timeline, &hwnds, &[w_hidden], |_, _, _, base| base);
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
        let mut node = WindowNode::new(w1, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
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
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
    assert!(comp.has_pending_launch());
    (comp, timeline, t0)
}

#[test]
fn wrong_monitor_and_stale_scale_frames_recycle_without_installing_a_surface() {
    let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
    let generation = timeline.generation();
    let window = WindowId(1);
    let now = t0 + 30_000_000;
    for (monitor_id, frame_monitor, dpi) in [(1, 1, 168), (0, 1, 168), (0, 0, 96)] {
        let mut frame = make_frame(&comp.dev.gpu, generation, window, 128, 64);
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
        assert!(
            comp.pending_launch
                .as_ref()
                .unwrap()
                .staged_surfaces
                .is_empty()
        );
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
        let mut node = WindowNode::new(w, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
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
    let expected = timeline.compositor_timing(Some(60)).unwrap();
    assert_ne!(
        expected.start_ns,
        timeline.compositor_timing(Some(144)).unwrap().start_ns
    );
    comp.commit_workspace_slide_animations(&mut timeline, left);
    assert_eq!(
        timeline.compositor_timing(None).unwrap().start_ns,
        expected.start_ns
    );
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
    pending
        .staged_surfaces
        .insert((0, WindowId(1)), (Rc::new(surface), (128, 64)));
    pending.waiting_windows.clear();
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
fn cold_workspace_growth_never_animates_a_missing_frame() {
    let (mut comp, mut timeline, start) = cold_growth_fixture(TransitionKind::MoveAndFollow);
    comp.present_frame(&mut timeline, start + 250_000_000, None);
    assert!(timeline.is_deferred());
    assert!(comp.is_visible());
    comp.present_frame(&mut timeline, start + 500_000_000, None);
    assert!(!timeline.is_active());
    assert!(!comp.is_visible());
    assert_eq!(comp.diagnostics_summary().timeout_handoffs, 1);
    assert_eq!(comp.take_committed_handoffs(), [(12, WindowId(1), 0)]);
}

#[test]
fn stalled_local_growth_reveals_native_at_deadline_without_animating_missing_pixels() {
    let (mut comp, mut timeline, _) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
    let w1 = WindowId(1);
    let deadline_ns = comp.pending_launch.as_ref().unwrap().deadline_ns;

    // Before the 220ms deadline, present_frame keeps the tile frozen at start_pose.
    comp.present_frame(&mut timeline, deadline_ns.saturating_sub(10_000_000), None);
    assert!(comp.has_pending_launch());
    assert!(timeline.is_deferred());
    assert!(matches!(
        comp.stages[0].nodes[&w1].sm.state(),
        WindowCompositorState::Preparing { .. }
    ));

    // At the cap the preview must retire without expanding the narrow snapshot.
    comp.present_frame(&mut timeline, deadline_ns, None);
    assert!(!comp.has_pending_launch());
    assert!(!timeline.is_deferred());
    assert!(!timeline.is_active());
    assert!(!comp.is_visible());
    assert_eq!(comp.diagnostics_summary().timeout_handoffs, 1);
}

#[test]
fn pending_launch_guards_revocation_bounds_fallback_and_undersized_painted_growth() {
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

    // 2. Undersized (127x64 for 128x64) surface must NOT release require_painted_growth!
    {
        let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::MoveAndFollow);
        let w1 = WindowId(1);
        let t1 = t0 + 40_000_000;
        let short_frame = make_frame(&comp.dev.gpu, 12, w1, 127, 64);
        comp.on_capture_event(
            CaptureEvent::ProvisionalFrame {
                generation: 12,
                window: w1,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None::<SafeEdgeBands>,
                interior_edge_density: 1.0,
                content_hash: 7,
                frame_ns: Some(t1),
                frame_seq: 1,
                frame_token: 1,
                exposed_cells: Some(0),
                readback_slot: None,
            },
            Some(short_frame),
            t1,
        );
        assert!(
            !comp.try_launch_pending(&mut timeline, t1),
            "127px frame for 128px destination must not release require_painted_growth"
        );
        assert!(comp.has_pending_launch());

        // 3. Complete 128x64 frame stages, then ReadinessRevoked must discard it and re-arm wait!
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
            },
            Some(full_frame),
            t1 + 10_000_000,
        );
        assert!(
            comp.pending_launch
                .as_ref()
                .unwrap()
                .staged_surfaces
                .contains_key(&(0, w1))
        );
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
        assert!(!pending.staged_surfaces.contains_key(&(0, w1)));
        assert!(pending.waiting_windows.contains(&(0, w1)));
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
        let mut node = WindowNode::new(w1, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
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
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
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
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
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
    let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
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

    let surface = Rc::new(unsafe {
        comp.dev
            .dcomp
            .CreateSurface(
                1,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
            .unwrap()
    });
    let mut node = WindowNode::new(window, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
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
        Some(StillSource::GpuSurface(surface)),
        (rect.width, rect.height),
        96,
        96,
        true,
        None,
        None,
        None,
        [0; 4],
        false,
        comp.stages[0].area,
        Pose::opaque(rect),
        Pose::opaque(rect),
        rect,
    )
    .unwrap();
    comp.stages[0].nodes.insert(window, node);
}

#[test]
fn cold_electron_close_runs_exit_once_and_waits_for_real_width() {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };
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
        |_, _, _, base| base,
    );
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].window, survivor);
    assert_eq!(probes[0].not_before_ns, 0);
    assert!(matches!(comp.stages[0].nodes[&exit].sm.state(),
        WindowCompositorState::Compositing { started_ns, deadline_ns, .. }
        if deadline_ns - started_ns == EXIT_DURATION_NS));
    // A real Electron capture reset to a blank surface at 328 ms.
    comp.present_frame(&mut timeline, start + 328_000_000, None);
    assert!(timeline.is_deferred() && comp.is_visible());
    assert!(!comp.stages[0].nodes.contains_key(&exit));
    assert_eq!(comp.stages[0].nodes[&survivor].current_pose.rect, left);
    let pending = comp.pending_launch.as_mut().unwrap();
    assert_eq!(pending.deadline_ns, start + ELECTRON_CLOSE_WAIT_NS);
    let surface = unsafe {
        comp.dev.dcomp.CreateSurface(
            1280,
            720,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )
    }
    .unwrap();
    pending
        .staged_surfaces
        .insert((0, survivor), (Rc::new(surface), (1280, 720)));
    pending.waiting_windows.clear();
    let ready = pending.deadline_ns + 1_000_000;
    assert_eq!(
        timeline.scheduled_end_ms(),
        Some(pending.deadline_ns / 1_000_000)
    );
    assert!(comp.try_launch_pending(&mut timeline, ready));
    assert!(!comp.stages[0].nodes.contains_key(&exit));
    assert!(
        comp.stages[0].nodes[&survivor]
            .validated_ready_at_ns
            .is_none()
    );
    let expected_duration = crate::timeline::compressed_cold_close_duration_ns(
        260_000_000,
        ready.saturating_sub(start),
    );
    assert_eq!(
        timeline.resize_timing().unwrap().duration_ns,
        expected_duration
    );
    assert_eq!(
        timeline.scheduled_end_ms(),
        Some((ready + expected_duration) / 1_000_000)
    );
    comp.cancel_and_hide();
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

    let captures = comp.after_placement(&mut timeline, &HashMap::new(), &[], |_, _, _, base| base);
    assert!(captures.is_empty());
    assert!(matches!(
        comp.stages[0].nodes[&window].sm.state(),
        WindowCompositorState::Compositing { .. }
    ));
    comp.present_frame(&mut timeline, t0 + 300_000_000, None);
    assert!(!comp.stages[0].nodes.contains_key(&window));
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
    assert!(comp.pending_hidden_paint.contains(&win_b));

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
        },
        None,
        end_ns,
    );
    assert!(comp.pending_hidden_paint.contains(&win_b));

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
            },
            None,
            ready_ns,
        );
    }
    assert!(!comp.pending_hidden_paint.contains(&win_b));
    comp.tick_post_slide_hold(ready_ns + 20_000_000);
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
    assert!(comp.pending_hidden_paint.contains(&win));
    comp.remove_source(win, |_| {});
    assert!(!comp.pending_hidden_paint.contains(&win));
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

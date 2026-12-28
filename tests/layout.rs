use std::fs;
use std::path::PathBuf;

use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::displays::{DisplayInfo, GapConfig};
use motionwm::layout::{
    Command, Direction, LOCAL_WORKSPACES, LayoutEngine, LayoutError, MonitorSpec, Rect,
    ReplayFixture, ResizeAxis, Visibility, WindowId, run_replay, scale_logical_px,
    verify_layout_invariants,
};
use motionwm::model::WorkspaceModel;

#[test]
fn replay_and_live_partitions_match_exact_pixel_boundaries() {
    // With a three-pixel gap, four tiles first allow gaps at span 14.
    for (span, gap, resize, extents) in [
        (3, 0, 0, vec![0, 1, 1, 1]),
        (13, 0, 0, vec![3, 3, 3, 4]),
        (14, 3, 0, vec![1, 1, 1, 2]),
        (104, 3, 25, vec![25, 76]),
        (207, 3, 0, [vec![10; 14], vec![11; 2]].concat()),
        (220, 3, 0, [vec![10; 15], vec![11; 2]].concat()),
    ] {
        let area = Rect::new(-300, 20, span, span);
        let spec = MonitorSpec {
            id: "test".into(),
            monitor_rect: area,
            work_rect: area,
            dpi: 96,
            inner_gap_logical_px: 3,
            outer_gap_logical_px: 0,
            initial_workspace: 1,
        };
        let mut replay = LayoutEngine::new(vec![spec.clone()], 0).unwrap();
        let mut live = WorkspaceModel::new(vec![spec], 0).unwrap();
        for id in 1..=extents.len() as u32 {
            let window = WindowId(id);
            replay
                .apply(
                    Command::Open {
                        window,
                        monitor: None,
                        workspace: None,
                    },
                    0,
                )
                .unwrap();
            live.open_window(window, None, None, None, None).unwrap();
        }
        if resize != 0 {
            replay
                .apply(
                    Command::Resize {
                        axis: ResizeAxis::Width,
                        delta_percent: resize,
                    },
                    1,
                )
                .unwrap();
            live.resize_focused(ResizeAxis::Width, resize).unwrap();
        }
        for vertical in [false, true] {
            if vertical {
                replay.apply(Command::ToggleSplitAxis, 2).unwrap();
                live.toggle_split_axis();
            }
            let mut actual = Vec::new();
            live.collect_visible_placements(&mut actual);
            assert_eq!(actual, replay.visible_placements());
            assert_eq!(actual.len(), extents.len());
            let mut offset = 0;
            for (tile, &extent) in actual.iter().zip(&extents) {
                let expected = if vertical {
                    Rect::new(area.x, area.y + offset, span, extent)
                } else {
                    Rect::new(area.x + offset, area.y, extent, span)
                };
                assert_eq!(tile.rect, expected);
                offset += extent + gap;
            }
        }
    }
}

#[test]
fn visibility_changes_hide_then_show_in_placement_order() {
    let mut replay = LayoutEngine::new(desktop_specs(), 1).unwrap();
    let mut live = WorkspaceModel::new(desktop_specs(), 1).unwrap();
    for (id, monitor, workspace) in [(5, 0, 2), (8, 1, 1), (3, 1, 1), (7, 1, 2), (2, 1, 2)] {
        let window = WindowId(id);
        replay
            .apply(
                Command::Open {
                    window,
                    monitor: Some(monitor),
                    workspace: Some(workspace),
                },
                0,
            )
            .unwrap();
        live.open_window(window, None, Some(monitor), Some(workspace), None)
            .unwrap();
    }
    let replay = replay
        .apply(
            Command::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            },
            1,
        )
        .unwrap();
    let live = CommandDispatcher::dispatch(
        &mut live,
        ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 1,
        },
        1,
    )
    .unwrap();
    assert_eq!(replay.visibility_changes, live.visibility_changes);
    use Visibility::{Hidden, Visible};
    assert_eq!(
        live.visibility_changes
            .iter()
            .map(|v| (v.window.0, v.before, v.after))
            .collect::<Vec<_>>(),
        [
            (7, Visible, Hidden),
            (2, Visible, Hidden),
            (8, Hidden, Visible),
            (3, Hidden, Visible)
        ]
    );
}

fn desktop_specs() -> Vec<MonitorSpec> {
    vec![
        MonitorSpec {
            id: "portrait".to_owned(),
            monitor_rect: Rect::new(-1080, 0, 1080, 1920),
            work_rect: Rect::from_ltrb(-1022, 10, -10, 1910),
            dpi: 120,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 2,
        },
        MonitorSpec {
            id: "primary".to_owned(),
            monitor_rect: Rect::new(0, 0, 2880, 1800),
            work_rect: Rect::from_ltrb(105, 18, 2862, 1782),
            dpi: 168,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 4,
        },
    ]
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

#[test]
fn dpi_gap_scaling_matches_desktop_reference() {
    // 125% (120 DPI): 12 -> 15 px, 8 -> 10 px
    assert_eq!(scale_logical_px(12, 120), 15);
    assert_eq!(scale_logical_px(8, 120), 10);

    // 175% (168 DPI): 12 -> 21 px, 8 -> 14 px
    assert_eq!(scale_logical_px(12, 168), 21);
    assert_eq!(scale_logical_px(8, 168), 14);

    let specs = desktop_specs();
    assert_eq!(specs[0].usable_rect(), Rect::new(-1012, 20, 992, 1880));
    assert_eq!(specs[1].usable_rect(), Rect::new(119, 32, 2729, 1736));
}

#[test]
fn replay_four_terminals_matches_reference_within_one_pixel() {
    let raw = fs::read_to_string(fixture_path("four-terminals.json")).expect("read fixture");
    let fixture = ReplayFixture::from_json_str(&raw).expect("parse fixture");
    let compiled = fixture.compile().expect("compile fixture");
    let report = run_replay(&compiled).expect("run replay");

    assert_eq!(report.error_count, 0, "mismatches: {:?}", report.steps);
    assert_eq!(report.steps.len(), 7);

    // Final survivor must fill exact primary usable rect (0 px delta).
    let last = report.steps.last().unwrap();
    assert_eq!(last.label, "remain1");
    assert_eq!(last.max_boundary_delta_px, Some(0));
    assert_eq!(last.transition.after.len(), 1);
    assert_eq!(
        last.transition.after[0].rect,
        Rect::new(119, 32, 2729, 1736)
    );
}

#[test]
fn close_in_reverse_order_leaves_last_survivor_filling_usable_area() {
    let mut engine = LayoutEngine::new(desktop_specs(), 1).unwrap();
    for id in 1..=4 {
        engine
            .apply(
                Command::Open {
                    window: WindowId(id),
                    monitor: None,
                    workspace: None,
                },
                id as u64,
            )
            .unwrap();
    }

    // Close A, B, C in forward order so D is the sole survivor.
    for id in 1..=3 {
        let t = engine
            .apply(
                Command::Close {
                    window: Some(WindowId(id)),
                },
                10 + id as u64,
            )
            .unwrap();
        assert!(verify_layout_invariants(&engine, &t).is_empty());
    }

    let visible = engine.visible_placements();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].window, WindowId(4));
    assert_eq!(visible[0].rect, Rect::new(119, 32, 2729, 1736));
}

#[test]
fn replay_move_and_follow_is_atomic_with_no_intermediate_blank_layout() {
    let raw = fs::read_to_string(fixture_path("move-and-follow.json")).expect("read fixture");
    let fixture = ReplayFixture::from_json_str(&raw).expect("parse fixture");
    let compiled = fixture.compile().expect("compile fixture");
    let report = run_replay(&compiled).expect("run replay");

    assert_eq!(report.error_count, 0, "mismatches: {:?}", report.steps);

    // Check atomic move-and-follow step primary 4 -> 2:
    // Window C was visible before and remains visible after (never hidden/blanked!).
    let step = &report.steps[3];
    assert_eq!(step.label, "move_follow_primary_4_to_2");
    let win_c = compiled
        .window_names
        .iter()
        .position(|n| n == "C")
        .map(|i| WindowId(i as u32 + 1))
        .unwrap();
    assert!(step.transition.before.iter().any(|p| p.window == win_c));
    assert!(step.transition.after.iter().any(|p| p.window == win_c));
    assert!(
        !step
            .transition
            .visibility_changes
            .iter()
            .any(|vc| vc.window == win_c),
        "carried tile should never disappear during atomic move-and-follow"
    );
    // Window B on primary ws4 became hidden when switching primary to ws2.
    let win_b = compiled
        .window_names
        .iter()
        .position(|n| n == "B")
        .map(|i| WindowId(i as u32 + 1))
        .unwrap();
    assert!(
        step.transition
            .visibility_changes
            .iter()
            .any(|vc| vc.window == win_b && vc.after == Visibility::Hidden)
    );
    // Portrait monitor stayed completely untouched on ws2 with window A.
    let win_a = compiled
        .window_names
        .iter()
        .position(|n| n == "A")
        .map(|i| WindowId(i as u32 + 1))
        .unwrap();
    assert!(
        step.transition
            .after
            .iter()
            .any(|p| p.window == win_a && p.monitor == 0 && p.workspace == 2)
    );
}

#[test]
fn negative_x_and_integer_remainders_exact_fill_no_overlap() {
    // Test 1..=12 tiles on both the negative-X portrait monitor and primary monitor.
    for monitor_idx in [0usize, 1usize] {
        let mut engine = LayoutEngine::new(desktop_specs(), monitor_idx).unwrap();
        let usable = engine.monitor_usable_rect(monitor_idx).unwrap();
        let gap = engine.monitor_inner_gap_px(monitor_idx).unwrap();

        for count in 1..=12u32 {
            let t = engine
                .apply(
                    Command::Open {
                        window: WindowId(count),
                        monitor: Some(monitor_idx),
                        workspace: Some(1),
                    },
                    count as u64,
                )
                .unwrap();

            let errors = verify_layout_invariants(&engine, &t);
            assert!(
                errors.is_empty(),
                "monitor {monitor_idx} n={count}: {errors:?}"
            );

            let mon_tiles: Vec<_> = t
                .after
                .iter()
                .filter(|p| p.monitor == monitor_idx)
                .collect();
            assert_eq!(mon_tiles.len(), count as usize);
            assert_eq!(mon_tiles.first().unwrap().rect.left(), usable.left());
            assert_eq!(mon_tiles.last().unwrap().rect.right(), usable.right());

            for pair in mon_tiles.windows(2) {
                assert_eq!(
                    pair[1].rect.left() - pair[0].rect.right(),
                    gap,
                    "inner gap mismatch for monitor {monitor_idx} n={count}"
                );
            }
        }
    }
}

#[test]
fn independent_monitor_workspaces_and_focus() {
    let mut engine = LayoutEngine::new(desktop_specs(), 1).unwrap();

    // Open A on portrait ws2, B on primary ws4.
    engine
        .apply(
            Command::Open {
                window: WindowId(1),
                monitor: Some(0),
                workspace: Some(2),
            },
            1,
        )
        .unwrap();
    engine
        .apply(
            Command::Open {
                window: WindowId(2),
                monitor: Some(1),
                workspace: Some(4),
            },
            2,
        )
        .unwrap();

    // Switch primary to empty ws1: portrait must stay on ws2 and keep A visible!
    let t = engine
        .apply(
            Command::SwitchWorkspace {
                monitor: Some(1),
                workspace: 1,
            },
            3,
        )
        .unwrap();
    assert_eq!(engine.active_workspace(0), Some(2));
    assert_eq!(engine.active_workspace(1), Some(1));
    assert_eq!(engine.focused_monitor(), 1);
    assert_eq!(engine.focused_window(), None);
    assert_eq!(t.after.len(), 1);
    assert_eq!(t.after[0].window, WindowId(1));

    // Focus left crosses from empty primary ws1 to portrait ws2 and focuses A.
    engine
        .apply(
            Command::FocusDirection {
                direction: Direction::Left,
            },
            4,
        )
        .unwrap();
    assert_eq!(engine.focused_monitor(), 0);
    assert_eq!(engine.focused_window(), Some(WindowId(1)));
    assert_eq!(engine.active_workspace(1), Some(1));

    // All 4 workspaces exist persistently on both monitors.
    for m in 0..2 {
        for ws in 1..=(LOCAL_WORKSPACES as u8) {
            assert!(engine.workspace_window_count(m, ws).is_some());
        }
    }
}

#[test]
fn swap_within_workspace_and_across_monitors() {
    let mut engine = LayoutEngine::new(desktop_specs(), 1).unwrap();
    engine
        .apply(
            Command::Open {
                window: WindowId(1),
                monitor: Some(1),
                workspace: Some(1),
            },
            1,
        )
        .unwrap();
    engine
        .apply(
            Command::Open {
                window: WindowId(2),
                monitor: Some(1),
                workspace: Some(1),
            },
            2,
        )
        .unwrap();

    // Focused is W2 on the right; swap left puts W2 on the left.
    let t = engine
        .apply(
            Command::SwapDirection {
                direction: Direction::Left,
            },
            3,
        )
        .unwrap();
    assert_eq!(t.after[0].window, WindowId(2));
    assert_eq!(t.after[1].window, WindowId(1));
    assert_eq!(t.focused_window_after, Some(WindowId(2)));

    // Swapping left again at the left edge transfers W2 to portrait monitor (negative X).
    let t2 = engine
        .apply(
            Command::SwapDirection {
                direction: Direction::Left,
            },
            4,
        )
        .unwrap();
    assert!(verify_layout_invariants(&engine, &t2).is_empty());
    assert_eq!(engine.focused_monitor(), 0);
    assert_eq!(engine.focused_window(), Some(WindowId(2)));
    let p_w2 = t2.after.iter().find(|p| p.window == WindowId(2)).unwrap();
    assert_eq!(p_w2.monitor, 0);
    assert_eq!(p_w2.rect, Rect::new(-1012, 20, 992, 1880));
    // W1 now fills all of primary usable area.
    let p_w1 = t2.after.iter().find(|p| p.window == WindowId(1)).unwrap();
    assert_eq!(p_w1.monitor, 1);
    assert_eq!(p_w1.rect, Rect::new(119, 32, 2729, 1736));
}

#[test]
fn resize_adjusts_proportions_and_preserves_invariants() {
    let mut engine = LayoutEngine::new(desktop_specs(), 1).unwrap();
    engine
        .apply(
            Command::Open {
                window: WindowId(1),
                monitor: Some(1),
                workspace: Some(1),
            },
            1,
        )
        .unwrap();
    engine
        .apply(
            Command::Open {
                window: WindowId(2),
                monitor: Some(1),
                workspace: Some(1),
            },
            2,
        )
        .unwrap();

    // Grow focused W2 by +10% width.
    let t = engine
        .apply(
            Command::Resize {
                axis: ResizeAxis::Width,
                delta_percent: 10,
            },
            3,
        )
        .unwrap();
    assert!(verify_layout_invariants(&engine, &t).is_empty());
    assert!(t.after[1].rect.width > t.after[0].rect.width);
    assert_eq!(t.after[0].rect.left(), 119);
    assert_eq!(t.after[1].rect.right(), 119 + 2729);
    assert_eq!(t.after[1].rect.left() - t.after[0].rect.right(), 21);

    // Extreme repeated shrink must clamp cleanly without collapsing or overlapping.
    for step in 0..40 {
        let t_shrink = engine
            .apply(
                Command::Resize {
                    axis: ResizeAxis::Width,
                    delta_percent: -10,
                },
                10 + step,
            )
            .unwrap();
        assert!(verify_layout_invariants(&engine, &t_shrink).is_empty());
        assert!(t_shrink.after[1].rect.width > 0);
    }

    // Toggle to vertical split and resize height.
    let t_vert = engine.apply(Command::ToggleSplitAxis, 100).unwrap();
    assert!(verify_layout_invariants(&engine, &t_vert).is_empty());
    assert_eq!(t_vert.after[0].rect.width, 2729);
    assert_eq!(t_vert.after[1].rect.width, 2729);
    assert_eq!(
        t_vert.after[1].rect.top() - t_vert.after[0].rect.bottom(),
        21
    );

    let t_h = engine
        .apply(
            Command::Resize {
                axis: ResizeAxis::Height,
                delta_percent: 10,
            },
            101,
        )
        .unwrap();
    assert!(verify_layout_invariants(&engine, &t_h).is_empty());
    assert!(t_h.after[1].rect.height > t_vert.after[1].rect.height);
    assert!(t_h.after[0].rect.height < t_vert.after[0].rect.height);
}

#[test]
fn eight_window_bench_fixture_replays_cleanly() {
    let raw = fs::read_to_string(fixture_path("eight-window-bench.json")).expect("read fixture");
    let fixture = ReplayFixture::from_json_str(&raw).expect("parse fixture");
    let compiled = fixture.compile().expect("compile fixture");
    let report = run_replay(&compiled).expect("run replay");

    assert_eq!(report.error_count, 0);
    assert_eq!(report.steps.len(), 27);
    assert!(report.steps.last().unwrap().transition.after.is_empty());
}

#[test]
fn error_conditions_are_reported_cleanly() {
    assert_eq!(
        LayoutEngine::new(Vec::new(), 0).unwrap_err(),
        LayoutError::NoMonitors
    );
    assert_eq!(
        LayoutEngine::new(desktop_specs(), 5).unwrap_err(),
        LayoutError::InvalidMonitor(5)
    );

    let mut engine = LayoutEngine::new(desktop_specs(), 1).unwrap();
    assert_eq!(
        engine
            .apply(
                Command::SwitchWorkspace {
                    monitor: None,
                    workspace: 0,
                },
                1,
            )
            .unwrap_err(),
        LayoutError::InvalidWorkspace(0)
    );
    assert_eq!(
        engine
            .apply(
                Command::SwitchWorkspace {
                    monitor: None,
                    workspace: 11,
                },
                2,
            )
            .unwrap_err(),
        LayoutError::InvalidWorkspace(11)
    );
    assert_eq!(
        engine
            .apply(Command::Close { window: None }, 3)
            .unwrap_err(),
        LayoutError::NoFocusedWindow
    );

    engine
        .apply(
            Command::Open {
                window: WindowId(1),
                monitor: None,
                workspace: None,
            },
            4,
        )
        .unwrap();
    assert_eq!(
        engine
            .apply(
                Command::Open {
                    window: WindowId(1),
                    monitor: None,
                    workspace: None,
                },
                5,
            )
            .unwrap_err(),
        LayoutError::DuplicateWindow(WindowId(1))
    );
}

#[test]
fn display_info_converts_to_monitor_spec() {
    let info = DisplayInfo {
        device_name: r"\\.\DISPLAY1".to_owned(),
        stable_id: "display-1".to_owned(),
        friendly_name: "Test Panel".to_owned(),
        is_primary: true,
        monitor_rect: Rect::new(0, 0, 2880, 1800),
        work_rect: Rect::from_ltrb(105, 18, 2862, 1782),
        dpi_x: 168,
        dpi_y: 168,
        scale_percent: 175,
        refresh_hz: Some(120),
        inner_gap_px: 21,
        outer_gap_px: 14,
        usable_rect_from_work_area: Rect::new(119, 32, 2729, 1736),
        local_workspaces: [1, 2, 3, 4],
    };
    let spec = info.to_monitor_spec(4, GapConfig::default());
    assert_eq!(spec.usable_rect(), Rect::new(119, 32, 2729, 1736));
    assert_eq!(spec.inner_gap_px(), 21);
    assert_eq!(spec.outer_gap_px(), 14);
}

#[test]
fn dynamic_workspaces_expand_on_demand_and_collapse_trailing_empty() {
    use motionwm::commands::{CommandDispatcher, ManagerCommand};
    use motionwm::compat_ws::BarStateSnapshot;
    use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, vk};
    use motionwm::model::{LayoutMode, WorkspaceModel};

    let mut model = WorkspaceModel::new(desktop_specs(), 1).unwrap();
    assert_eq!(model.open_workspace_count(0), 4);
    assert_eq!(model.open_workspace_count(1), 4);

    // Switching to workspace 8 expands monitor 1 to 8 open workspaces.
    model.switch_workspace(None, 8).unwrap();
    assert_eq!(model.open_workspace_count(1), 8);
    assert_eq!(model.active_workspace(1), Some(8));
    assert_eq!(model.open_workspace_count(0), 4);

    // Bar snapshot exposes dynamic workspaces with fixed stride 10 per monitor.
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    assert_eq!(snap.monitors[0].workspaces.len(), 4);
    assert_eq!(snap.monitors[1].workspaces.len(), 8);
    assert_eq!(snap.monitors[1].workspaces[0].name, "11");
    assert_eq!(snap.monitors[1].workspaces[7].name, "18");
    assert_eq!(snap.resolve_workspace_name("10"), Some((1, 10)));
    assert_eq!(snap.resolve_workspace_name("19"), Some((1, 9)));

    // Open a window on ws 6, then switch to ws 1 -> ws 7..8 collapse, ws 1..6 remain.
    model
        .open_window(WindowId(1), None, Some(1), Some(6), None)
        .unwrap();
    assert_eq!(model.open_workspace_count(1), 6);
    model.switch_workspace(Some(1), 1).unwrap();
    assert_eq!(model.open_workspace_count(1), 6);

    // Close the window on ws 6 -> trailing empty ws 5..6 collapse back to 4.
    model.close_window(Some(WindowId(1))).unwrap();
    assert_eq!(model.open_workspace_count(1), 4);

    // A minimized window on ws 7 prevents collapsing ws 7 when switching away.
    model
        .open_window(WindowId(2), None, Some(1), Some(7), None)
        .unwrap();
    model.minimize_window(WindowId(2)).unwrap();
    model.switch_workspace(Some(1), 1).unwrap();
    assert_eq!(model.open_workspace_count(1), 7);

    // Closing the minimized window collapses back to default 4.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        10,
    )
    .unwrap();
    assert_eq!(model.open_workspace_count(1), 4);

    // LayoutEngine also expands up to 10 and collapses trailing empty above 4.
    let mut engine = LayoutEngine::new(desktop_specs(), 1).unwrap();
    assert_eq!(engine.open_workspace_count(1), 4);
    engine
        .apply(
            Command::SwitchWorkspace {
                monitor: None,
                workspace: 10,
            },
            1,
        )
        .unwrap();
    assert_eq!(engine.open_workspace_count(1), 10);
    engine
        .apply(
            Command::SwitchWorkspace {
                monitor: None,
                workspace: 2,
            },
            2,
        )
        .unwrap();
    assert_eq!(engine.open_workspace_count(1), 4);

    // HotkeyRouter routes Win+1..9/0 and Win+Shift+1..9/0 to workspaces 1..=10.
    let mut router = HotkeyRouter::default();
    let expected_keys = [
        (vk::KEY_1, 1u8),
        (vk::KEY_2, 2),
        (vk::KEY_3, 3),
        (vk::KEY_4, 4),
        (vk::KEY_5, 5),
        (vk::KEY_6, 6),
        (vk::KEY_7, 7),
        (vk::KEY_8, 8),
        (vk::KEY_9, 9),
        (vk::KEY_0, 10),
    ];
    for (key, ws) in expected_keys {
        router.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: true,
        });
        assert_eq!(
            router.on_key(KeyEvent {
                vk: key,
                is_key_down: true,
            }),
            InputAction::Command(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: ws,
            })
        );
        router.on_key(KeyEvent {
            vk: key,
            is_key_down: false,
        });
        router.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: false,
        });

        router.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: true,
        });
        router.on_key(KeyEvent {
            vk: vk::LSHIFT,
            is_key_down: true,
        });
        assert_eq!(
            router.on_key(KeyEvent {
                vk: key,
                is_key_down: true,
            }),
            InputAction::Command(ManagerCommand::MoveAndFollow {
                window: None,
                monitor: None,
                workspace: ws,
            })
        );
        router.on_key(KeyEvent {
            vk: key,
            is_key_down: false,
        });
        router.on_key(KeyEvent {
            vk: vk::LSHIFT,
            is_key_down: false,
        });
        router.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: false,
        });
    }

    // Dynamic workspace gets configured default mode.
    model.configure_workspaces(4, 10, LayoutMode::Dwindle, &[LayoutMode::EqualColumns]);
    model.switch_workspace(Some(1), 6).unwrap();
    assert_eq!(model.workspace_layout_mode(1, 6), Some(LayoutMode::Dwindle));

    // Reloading max_workspaces down to 4 while monitor 0 holds ws 8 keeps unique bar names
    // via shared MAX_LOCAL_WORKSPACES stride and migrates safely if that monitor is removed.
    let mut reload_model = WorkspaceModel::new(desktop_specs(), 0).unwrap();
    reload_model
        .open_window(WindowId(10), None, Some(0), Some(8), None)
        .unwrap();
    reload_model
        .open_window(WindowId(11), None, Some(0), Some(7), None)
        .unwrap();
    reload_model.minimize_window(WindowId(11)).unwrap();
    reload_model.configure_workspaces(4, 4, LayoutMode::EqualColumns, &[]);
    assert_eq!(reload_model.max_workspaces(0), 8);
    assert_eq!(reload_model.max_workspaces(1), 4);
    let snap = BarStateSnapshot::from_model(&reload_model, false, &|_| None);
    assert_eq!(snap.resolve_workspace_name("5"), Some((0, 5)));
    assert_eq!(snap.resolve_workspace_name("11"), Some((1, 1)));
    assert_eq!(snap.monitors[1].workspaces[0].name, "11");

    // Removing monitor 0 raises fallback monitor 1 capacity and preserves both tiled and minimized windows.
    reload_model.remove_monitor(0).unwrap();
    assert!(reload_model.open_workspace_count(0) >= 8);
    reload_model.focus_window(WindowId(10)).unwrap();
    reload_model.focus_window(WindowId(11)).unwrap();
}

#[test]
fn rect_inset_edges_applies_margins_and_clamps_dimensions() {
    let r = Rect::new(10, 20, 200, 100);
    assert_eq!(r.inset_edges(5, 10, 15, 20), Rect::new(15, 30, 180, 70));
    assert_eq!(r.inset_edges(120, 0, 120, 0), Rect::new(130, 20, 0, 100));
    assert_eq!(r.inset_edges(0, 60, 0, 60), Rect::new(10, 80, 200, 0));
    assert_eq!(
        Rect::new(i32::MAX - 5, i32::MIN, 10, 10).inset_edges(20, 0, 20, 0),
        Rect::new(i32::MAX, i32::MIN, 0, 10)
    );
}

#[test]
fn config_reserved_margins_default_parse_and_validate() {
    use motionwm::config::MotionConfig;

    let default_cfg = MotionConfig::from_toml_str("").unwrap();
    assert_eq!(default_cfg.gaps.reserved_top_logical_px, 0);
    assert_eq!(default_cfg.gaps.reserved_right_logical_px, 0);
    assert_eq!(default_cfg.gaps.reserved_bottom_logical_px, 0);
    assert_eq!(default_cfg.gaps.reserved_left_logical_px, 0);
    assert!(!default_cfg.gap_config().has_reserved());

    let cfg = MotionConfig::from_toml_str(
        r#"
[gaps]
reserved_top_logical_px = 40
reserved_right_logical_px = 12
reserved_bottom_logical_px = 8
reserved_left_logical_px = 4
"#,
    )
    .unwrap();
    assert_eq!(cfg.gaps.reserved_px(120), (5, 50, 15, 10));
    assert_eq!(cfg.gap_config().reserved_px(168), (7, 70, 21, 14));
    assert!(cfg.gap_config().has_reserved());

    for field in [
        "reserved_top_logical_px",
        "reserved_right_logical_px",
        "reserved_bottom_logical_px",
        "reserved_left_logical_px",
    ] {
        let toml = format!("[gaps]\n{field} = 513\n");
        let err = MotionConfig::from_toml_str(&toml).unwrap_err();
        assert!(
            err.to_string().contains(field) && err.to_string().contains("512"),
            "unexpected error for {field}: {err}"
        );
    }
}

#[test]
fn reserved_margins_scale_per_dpi_hot_reload_without_drift_and_survive_smart_gaps() {
    use motionwm::config::MotionConfig;

    let specs = desktop_specs();
    let orig_work_0 = specs[0].work_rect;
    let orig_usable_0 = specs[0].usable_rect();
    let orig_work_1 = specs[1].work_rect;
    let orig_usable_1 = specs[1].usable_rect();

    let mut model = WorkspaceModel::new(specs, 1).unwrap();
    model
        .open_window(WindowId(1), None, Some(1), Some(4), None)
        .unwrap();

    let cfg_zero = MotionConfig::from_toml_str("").unwrap();
    let cfg_40 = MotionConfig::from_toml_str(
        r#"
[gaps]
reserved_top_logical_px = 40
"#,
    )
    .unwrap();
    let cfg_smart_40 = MotionConfig::from_toml_str(
        r#"
[layout]
smart_gaps = true

[gaps]
reserved_top_logical_px = 40
"#,
    )
    .unwrap();

    // 0 -> 40 scales 40 logical px to 50 px at 120 DPI (125%) and 70 px at 168 DPI (175%).
    model.configure_profiles(&cfg_40, false);
    assert_eq!(
        model.monitor_spec(0).unwrap().work_rect,
        Rect::from_ltrb(
            orig_work_0.left(),
            orig_work_0.top() + 50,
            orig_work_0.right(),
            orig_work_0.bottom()
        )
    );
    assert_eq!(
        model.monitor_usable_rect(0).unwrap(),
        Rect::new(-1012, 70, 992, 1830)
    );
    assert_eq!(
        model.monitor_spec(1).unwrap().work_rect,
        Rect::from_ltrb(
            orig_work_1.left(),
            orig_work_1.top() + 70,
            orig_work_1.right(),
            orig_work_1.bottom()
        )
    );
    assert_eq!(
        model.monitor_usable_rect(1).unwrap(),
        Rect::new(119, 102, 2729, 1666)
    );

    // smart_gaps removes outer gaps while preserving the reserved top bar margin.
    model.configure_profiles(&cfg_smart_40, false);
    let mut placements = Vec::new();
    model.collect_visible_placements(&mut placements);
    assert_eq!(placements.len(), 1);
    assert_eq!(placements[0].rect, model.monitor_spec(1).unwrap().work_rect);
    assert_eq!(placements[0].rect.top(), orig_work_1.top() + 70);

    // 40 -> 0 restores exact original OS work_rect and usable_rect with zero drift.
    model.configure_profiles(&cfg_zero, false);
    assert_eq!(model.monitor_spec(0).unwrap().work_rect, orig_work_0);
    assert_eq!(model.monitor_usable_rect(0).unwrap(), orig_usable_0);
    assert_eq!(model.monitor_spec(1).unwrap().work_rect, orig_work_1);
    assert_eq!(model.monitor_usable_rect(1).unwrap(), orig_usable_1);

    // DisplayInfo::with_reserved_margins matches MonitorSpec::work_rect so compositor
    // stages (and Win+O overview board.area matching) stay aligned with the model.
    model.configure_profiles(&cfg_40, false);
    let raw_display = DisplayInfo {
        device_name: r"\\.\DISPLAY1".to_owned(),
        stable_id: r"\\?\DISPLAY#TEST".to_owned(),
        friendly_name: "Test".to_owned(),
        is_primary: true,
        monitor_rect: Rect::new(0, 0, 2880, 1800),
        work_rect: orig_work_1,
        dpi_x: 168,
        dpi_y: 168,
        scale_percent: 175,
        refresh_hz: Some(120),
        inner_gap_px: 21,
        outer_gap_px: 14,
        usable_rect_from_work_area: orig_usable_1,
        local_workspaces: [1, 2, 3, 4],
    };
    let effective = raw_display.with_reserved_margins(cfg_40.gap_config());
    assert_eq!(
        effective.work_rect,
        model.monitor_spec(1).unwrap().work_rect
    );
    assert_eq!(
        effective.usable_rect_from_work_area,
        model.monitor_usable_rect(1).unwrap()
    );

    // Dynamic per-monitor bar insets apply independently per display and clear cleanly.
    model.set_bar_insets(&[(0, 0, 0, 0), (0, 70, 0, 0)]);
    model.configure_profiles(&cfg_zero, false);
    assert_eq!(model.monitor_spec(0).unwrap().work_rect, orig_work_0);
    assert_eq!(
        model.monitor_spec(1).unwrap().work_rect,
        Rect::from_ltrb(
            orig_work_1.left(),
            orig_work_1.top() + 70,
            orig_work_1.right(),
            orig_work_1.bottom()
        )
    );
    model.set_bar_insets(&[]);
    model.configure_profiles(&cfg_zero, false);
    assert_eq!(model.monitor_spec(1).unwrap().work_rect, orig_work_1);
    assert_eq!(model.monitor_usable_rect(1).unwrap(), orig_usable_1);

    // Oversized reservation (e.g. 512 logical px at 300% DPI = 1536 px on 1080 px display)
    // clamps cleanly while leaving room for the outer gap so usable tiling space stays non-empty.
    let small_work = Rect::new(0, 0, 1920, 1080);
    let clamped = small_work.reserve_edges(0, 1536, 0, 0);
    assert_eq!(clamped, Rect::new(0, 1079, 1920, 1));
    assert!(!clamped.is_empty());

    let clamped_with_gap = small_work.reserve_edges_for_gap(0, 1536, 0, 0, 24);
    assert_eq!(clamped_with_gap.height, 49);
    assert_eq!(clamped_with_gap.inset(24).height, 1);

    let high_dpi_display = motionwm::displays::DisplayInfo {
        device_name: "high-dpi".into(),
        stable_id: "high-dpi".into(),
        friendly_name: "High DPI".into(),
        is_primary: true,
        monitor_rect: small_work,
        work_rect: small_work,
        dpi_x: 288,
        dpi_y: 288,
        scale_percent: 300,
        refresh_hz: Some(60),
        inner_gap_px: 36,
        outer_gap_px: 24,
        usable_rect_from_work_area: small_work.inset(24),
        local_workspaces: [1, 2, 3, 4],
    };
    let max_cfg = MotionConfig::from_toml_str(
        "[gaps]\nouter_logical_px = 8\nreserved_top_logical_px = 512\n",
    )
    .unwrap();
    let eff_high_dpi = high_dpi_display.with_reserved_margins(max_cfg.gap_config());
    assert!(!eff_high_dpi.usable_rect_from_work_area.is_empty());
    assert_eq!(eff_high_dpi.usable_rect_from_work_area.height, 1);

    // Syncing raw OS work area + detected bar insets preserves dynamic bar space when
    // manual reserved_top_logical_px is later lowered to 0.
    model.configure_profiles(&cfg_40, false);
    model.sync_work_area_inputs(&[orig_work_0, orig_work_1], &[(0, 0, 0, 0), (0, 70, 0, 0)]);
    model.configure_profiles(&cfg_zero, false);
    assert_eq!(
        model.monitor_spec(1).unwrap().work_rect,
        Rect::from_ltrb(
            orig_work_1.left(),
            orig_work_1.top() + 70,
            orig_work_1.right(),
            orig_work_1.bottom()
        )
    );
}

#[test]
fn detect_bar_insets_handles_non_appbar_bars_appbars_pills_and_ignores_dialogs() {
    use motionwm::displays::detect_bar_insets;

    let primary = Rect::new(0, 0, 2880, 1800);
    let portrait = Rect::new(-1080, 0, 1080, 1920);

    // Non-AppBar Zebar top bars on both displays (including stray 1079x210 & 24x24 tray windows).
    let zebar_rects = [
        Rect::new(0, 0, 2880, 70),
        Rect::new(-1080, 0, 1080, 50),
        Rect::new(0, 0, 1079, 210), // < 50% of 2880 -> ignored
        Rect::new(0, 0, 24, 24),    // tray window -> ignored
    ];
    assert_eq!(detect_bar_insets(primary, 168, &zebar_rects), (0, 70, 0, 0));
    assert_eq!(
        detect_bar_insets(portrait, 120, &zebar_rects),
        (0, 50, 0, 0)
    );

    // AppBar (Caelestia left sidebar or docked Zebar) already excluded from rcWork -> zero extra inset!
    let caelestia_work = Rect::from_ltrb(105, 0, 2880, 1800);
    assert_eq!(
        detect_bar_insets(caelestia_work, 168, &[Rect::new(0, 0, 105, 1800)]),
        (0, 0, 0, 0)
    );
    let docked_zebar_work = Rect::from_ltrb(0, 70, 2880, 1800);
    assert_eq!(
        detect_bar_insets(docked_zebar_work, 168, &[Rect::new(0, 0, 2880, 70)]),
        (0, 0, 0, 0)
    );

    // Bottom bar, right sidebar, and floating pill bar with 10px top gap.
    assert_eq!(
        detect_bar_insets(primary, 168, &[Rect::new(0, 1730, 2880, 70)]),
        (0, 0, 0, 70)
    );
    assert_eq!(
        detect_bar_insets(primary, 168, &[Rect::new(2800, 0, 80, 1800)]),
        (0, 0, 80, 0)
    );
    assert_eq!(
        detect_bar_insets(primary, 168, &[Rect::new(200, 10, 2480, 60)]),
        (0, 70, 0, 0)
    );

    // Centered Settings dialog, tall window, or near-edge dialogs (> 96 logical px thick)
    // must never be treated as a bar.
    assert_eq!(
        detect_bar_insets(primary, 168, &[Rect::new(900, 400, 1000, 800)]),
        (0, 0, 0, 0)
    );
    assert_eq!(
        detect_bar_insets(primary, 168, &[Rect::new(0, 0, 2880, 600)]),
        (0, 0, 0, 0)
    );
    let fhd = Rect::new(0, 0, 1920, 1080);
    assert_eq!(
        detect_bar_insets(fhd, 96, &[Rect::new(400, 10, 1000, 150)]),
        (0, 0, 0, 0)
    );
    assert_eq!(
        detect_bar_insets(fhd, 96, &[Rect::new(10, 200, 150, 700)]),
        (0, 0, 0, 0)
    );
}

use std::time::Instant;

use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::layout::{Direction, MonitorSpec, Rect, ResizeAxis, WindowId};
use motionwm::model::{
    HandleFingerprint, LayoutMode, ModelError, WorkspaceModel, compare_shadow_state,
};
use motionwm::rules::{RuleEngine, WindowIdentity, WindowRule, WindowRuleAction};

fn dual_specs() -> Vec<MonitorSpec> {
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

#[test]
fn replay_4_to_2_to_4_and_rapid_alternating_moves_leave_other_monitor_untouched() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();

    // Open A on portrait ws2, B and C on primary ws4.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(HandleFingerprint {
                hwnd: 0x101,
                pid: 10,
            }),
            monitor: Some(0),
            workspace: Some(2),
            floating: None,
        },
        1,
    )
    .unwrap();
    for id in [2u32, 3u32] {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(HandleFingerprint {
                    hwnd: 0x100 + id as isize,
                    pid: 20,
                }),
                monitor: Some(1),
                workspace: Some(4),
                floating: None,
            },
            id as u64,
        )
        .unwrap();
    }

    // Rapid alternating move-and-follow: 4 -> 2 -> 4 -> 2 -> 4.
    for (step, target_ws) in [2u8, 4, 2, 4].into_iter().enumerate() {
        let t = CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::MoveAndFollow {
                window: Some(WindowId(3)),
                monitor: None,
                workspace: target_ws,
            },
            10 + step as u64,
        )
        .unwrap();
        // Carried tile W3 must ALWAYS remain visible in the final layout (zero blank state).
        assert!(
            t.after
                .iter()
                .any(|p| p.window == WindowId(3) && p.workspace == target_ws)
        );
        // Portrait monitor stays untouched on ws2 with W1.
        assert_eq!(model.active_workspace(0), Some(2));
        assert!(
            t.after
                .iter()
                .any(|p| p.window == WindowId(1) && p.monitor == 0)
        );
    }
}

#[test]
fn resize_can_improve_a_deficit_that_placement_already_fits() {
    let area = Rect::new(0, 0, 1200, 800);
    let mut model = WorkspaceModel::new(
        vec![MonitorSpec {
            monitor_rect: area,
            work_rect: area,
            dpi: 96,
            inner_gap_logical_px: 0,
            outer_gap_logical_px: 0,
            ..dual_specs().remove(1)
        }],
        0,
    )
    .unwrap();
    for id in [WindowId(1), WindowId(2)] {
        model.open_window(id, None, None, None, None).unwrap();
    }
    model.focus_window(WindowId(1)).unwrap();
    model.set_min_size(WindowId(2), Some((700, 400))).unwrap();
    model.resize_focused(ResizeAxis::Width, -2).unwrap();
    let mut placed = Vec::new();
    model.collect_visible_placements(&mut placed);
    assert!(
        placed
            .iter()
            .any(|p| p.window == WindowId(2) && p.rect.width >= 700)
    );
}

#[test]
fn minimum_size_refusal_handle_reuse_drag_and_monitor_removal() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    let fp1 = HandleFingerprint {
        hwnd: 0xAA01,
        pid: 100,
    };
    let fp2 = HandleFingerprint {
        hwnd: 0xAA02,
        pid: 101,
    };

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp1),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp2),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        2,
    )
    .unwrap();

    // Handle reuse detection rejects a different PID sharing the old HWND.
    let reused = HandleFingerprint {
        hwnd: 0xAA01,
        pid: 999,
    };
    assert!(matches!(
        model.verify_handle(WindowId(1), reused),
        Err(ModelError::HandleReused {
            window: WindowId(1),
            ..
        })
    ));

    // Minimum size refusal protects W1 from shrinking below 1300 px.
    model.set_min_size(WindowId(1), Some((1300, 400))).unwrap();
    let err = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 20,
        },
        3,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ModelError::MinSizeRefused {
            window: WindowId(1),
            ..
        }
    ));

    // User drag suppresses automatic resize/swap reflow until drag ends.
    let t_drag = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::BeginUserDrag {
            window: WindowId(2),
        },
        4,
    )
    .unwrap();
    assert!(t_drag.reflow_suppressed_by_drag);
    let t_sup = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwapDirection {
            direction: Direction::Left,
        },
        5,
    )
    .unwrap();
    assert!(t_sup.reflow_suppressed_by_drag);
    CommandDispatcher::dispatch(&mut model, ManagerCommand::EndUserDrag, 6).unwrap();

    // Open W3 on portrait monitor, then remove portrait monitor -> W3 migrates cleanly to primary!
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(3),
            handle: None,
            monitor: Some(0),
            workspace: Some(4),
            floating: None,
        },
        7,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::RemoveMonitor { monitor: 0 }, 8)
        .unwrap();
    assert_eq!(model.monitor_count(), 1);
    assert_eq!(model.window(WindowId(3)).unwrap().monitor, 0);
}

#[test]
fn rules_engine_excludes_shell_wincast_lab_and_validates_user_rules() {
    let engine = RuleEngine::default();
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            process_name: "caelestia-shell".to_owned(),
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            process_name: "Wincast".to_owned(),
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            process_name: "WindowsTerminal".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Tile
    );
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            process_name: "DialogApp".to_owned(),
            is_popup: true,
            is_resizable: false,
            ..Default::default()
        }),
        WindowRuleAction::Float {
            centered: true,
            topmost: true,
            pinned: false,
        }
    );

    // Invalid rule with no matchers must be rejected.
    let bad = WindowRule {
        name: "empty".to_owned(),
        process_equals: None,
        process_prefix: None,
        process_contains: None,
        class_equals: None,
        class_prefix: None,
        title_equals: None,
        title_contains: None,
        patterns: Default::default(),
        effects: Default::default(),
        action: WindowRuleAction::Ignore,
    };
    assert!(RuleEngine::with_builtin_defaults(vec![bad]).is_err());
}

#[test]
fn rules_float_fixed_size_apps_and_tile_resizable_popups() {
    let engine = RuleEngine::default();
    let mut app = WindowIdentity {
        process_name: "FixedSizeApp".into(),
        is_resizable: false,
        ..Default::default()
    };
    assert!(matches!(
        engine.evaluate(&app),
        WindowRuleAction::Float { .. }
    ));

    app.is_tool_window = true;
    assert_eq!(engine.evaluate(&app), WindowRuleAction::Ignore);
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            is_popup: true,
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Tile
    );
}

#[test]
fn tile_rule_overrides_fixed_size_default_but_cannot_capture_excluded_processes() {
    let engine = RuleEngine::with_builtin_defaults(vec![WindowRule {
        name: "tile-by-class".into(),
        process_equals: None,
        process_prefix: None,
        process_contains: None,
        class_equals: Some("TestWindow".into()),
        class_prefix: None,
        title_equals: None,
        title_contains: None,
        patterns: Default::default(),
        effects: Default::default(),
        action: WindowRuleAction::Tile,
    }])
    .unwrap();

    for (process, expected) in [
        ("FixedSizeApp", WindowRuleAction::Tile),
        ("reticle", WindowRuleAction::Ignore),
        ("LockApp", WindowRuleAction::Ignore),
        ("StartMenuExperienceHost", WindowRuleAction::Ignore),
    ] {
        let window = WindowIdentity {
            process_name: process.into(),
            class_name: "TestWindow".into(),
            is_resizable: false,
            ..Default::default()
        };
        assert_eq!(engine.evaluate(&window), expected, "{process}");
    }
}

#[test]
fn game_ignore_rules_exe_normalization_extra_matchers_and_inaccessible_fallback() {
    // Built-in Riot / League of Legends exclusions match canonical process stems and class.
    let engine = RuleEngine::default();
    for proc_name in [
        "League of Legends",
        "LeagueClientUx",
        "LeagueClient",
        "RiotClientUx",
    ] {
        assert_eq!(
            engine.evaluate(&WindowIdentity {
                process_name: proc_name.to_owned(),
                is_resizable: true,
                ..Default::default()
            }),
            WindowRuleAction::Ignore,
            "{proc_name} should be ignored by built-in rules"
        );
    }
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            process_name: "unknown".to_owned(),
            class_name: "RiotWindowClass".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );

    // Elevated / anti-cheat inaccessible processes default to Ignore.
    assert_eq!(
        engine.evaluate(&WindowIdentity {
            process_name: "ElevatedGame".to_owned(),
            is_resizable: true,
            process_inaccessible: true,
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );

    // Explicit user rules still take effect even when process_inaccessible is true,
    // and support .exe stripping, process_prefix, process_contains, and title_equals.
    let user_rules = vec![
        WindowRule {
            name: "float-elevated-tool".to_owned(),
            process_equals: Some("ElevatedTool.exe".to_owned()),
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Float {
                centered: true,
                topmost: false,
                pinned: false,
            },
        },
        WindowRule {
            name: "ignore-unreal-prefix".to_owned(),
            process_equals: None,
            process_prefix: Some("VALORANT-Win64".to_owned()),
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Ignore,
        },
        WindowRule {
            name: "ignore-shipping-contains".to_owned(),
            process_equals: None,
            process_prefix: None,
            process_contains: Some("Shipping.exe".to_owned()),
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Ignore,
        },
        WindowRule {
            name: "ignore-exact-title".to_owned(),
            process_equals: None,
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: Some("Game Launcher".to_owned()),
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Ignore,
        },
    ];
    let custom = RuleEngine::with_builtin_defaults(user_rules).unwrap();

    assert_eq!(
        custom.evaluate(&WindowIdentity {
            process_name: "ElevatedTool".to_owned(),
            process_inaccessible: true,
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Float {
            centered: true,
            topmost: false,
            pinned: false,
        }
    );
    // Windows refuses every change to the window of an administrator, so no rule can manage it.
    for process_inaccessible in [false, true] {
        let id = WindowIdentity {
            process_name: "ElevatedTool".to_owned(),
            process_inaccessible,
            out_of_reach: true,
            is_resizable: true,
            ..Default::default()
        };
        let decision = custom.decide(&id);
        assert_eq!(decision.action, WindowRuleAction::Ignore);
        assert_eq!(decision.reason, "runs as administrator");
    }
    assert_eq!(
        custom.evaluate(&WindowIdentity {
            process_name: "VALORANT-Win64-Shipping".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );
    // Double-extension stem (`tool.exe` from `tool.exe.exe`) is not double-stripped to `tool`.
    let tool_rules = RuleEngine::with_builtin_defaults(vec![WindowRule {
        name: "ignore-tool".to_owned(),
        process_equals: Some("tool.exe".to_owned()),
        process_prefix: None,
        process_contains: None,
        class_equals: None,
        class_prefix: None,
        title_equals: None,
        title_contains: None,
        patterns: Default::default(),
        effects: Default::default(),
        action: WindowRuleAction::Ignore,
    }])
    .unwrap();
    assert_eq!(
        tool_rules.evaluate(&WindowIdentity {
            process_name: "tool".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );
    assert_eq!(
        tool_rules.evaluate(&WindowIdentity {
            process_name: "tool.exe".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Tile
    );

    // Process matchers that become empty after `.exe` normalization must be rejected.
    for bad_rule in [
        WindowRule {
            name: "empty-eq".to_owned(),
            process_equals: Some(".exe".to_owned()),
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Ignore,
        },
        WindowRule {
            name: "empty-prefix".to_owned(),
            process_equals: None,
            process_prefix: Some(".EXE".to_owned()),
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Ignore,
        },
        WindowRule {
            name: "empty-contains".to_owned(),
            process_equals: None,
            process_prefix: None,
            process_contains: Some(" .exe ".to_owned()),
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Ignore,
        },
    ] {
        assert!(RuleEngine::with_builtin_defaults(vec![bad_rule]).is_err());
    }
    assert_eq!(
        custom.evaluate(&WindowIdentity {
            process_name: "MyGame-Win64-Shipping".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );
    assert_eq!(
        custom.evaluate(&WindowIdentity {
            process_name: "CustomApp".to_owned(),
            title: "game launcher".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Ignore
    );
    assert_eq!(
        custom.evaluate(&WindowIdentity {
            process_name: "CustomApp".to_owned(),
            title: "Game Launcher Settings".to_owned(),
            is_resizable: true,
            ..Default::default()
        }),
        WindowRuleAction::Tile
    );
}

#[test]
fn shadow_mode_and_dwindle_toggle_work_without_touching_other_workspaces() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SetLayoutMode {
            monitor: 1,
            workspace: 3,
            mode: LayoutMode::Dwindle,
        },
        1,
    )
    .unwrap();
    assert_eq!(model.workspace_layout_mode(1, 3), Some(LayoutMode::Dwindle));
    assert_eq!(
        model.workspace_layout_mode(1, 4),
        Some(LayoutMode::EqualColumns)
    );

    let t = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: None,
            monitor: Some(1),
            workspace: Some(3),
            floating: None,
        },
        2,
    )
    .unwrap();
    let mut observed = t.after.clone();
    assert!(compare_shadow_state(&t.after, &observed, 1).is_empty());

    // Shift observed rect by 10 px -> shadow comparator logs disagreement.
    observed[0].rect.width -= 10;
    let diffs = compare_shadow_state(&t.after, &observed, 1);
    assert_eq!(diffs.len(), 1);
}

#[test]
fn thirty_two_window_command_latency_under_budget() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    for id in 1..=32u32 {
        let mon = if id <= 16 { 1 } else { 0 };
        let ws = ((id - 1) % 4 + 1) as u8;
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: None,
                monitor: Some(mon),
                workspace: Some(ws),
                floating: None,
            },
            id as u64,
        )
        .unwrap();
    }

    let mut samples_ns = Vec::with_capacity(200);
    for i in 0..200u64 {
        let cmd = match i % 4 {
            0 => ManagerCommand::FocusDirection {
                direction: Direction::Left,
            },
            1 => ManagerCommand::SwapDirection {
                direction: Direction::Right,
            },
            2 => ManagerCommand::SwitchWorkspace {
                monitor: Some(1),
                workspace: ((i % 4) + 1) as u8,
            },
            _ => ManagerCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: 2,
            },
        };
        let t0 = Instant::now();
        let _ = CommandDispatcher::dispatch(&mut model, cmd, 100 + i);
        samples_ns.push(t0.elapsed().as_nanos() as u64);
    }
    samples_ns.sort_unstable();
    let p95 = samples_ns[(samples_ns.len() * 95).div_ceil(100) - 1];
    // Target: p95 <= 2 ms (2,000,000 ns) for 32 windows.
    assert!(
        p95 <= 2_000_000,
        "32-window command p95 {p95} ns exceeded 2 ms budget"
    );
}

#[test]
fn stack_survives_swap_select_send_and_hidden_closure() {
    use ManagerCommand as M;
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    for i in 1..=4 {
        model
            .open_window(WindowId(i), None, None, None, None)
            .unwrap();
    }
    model.stack(Direction::Left).unwrap();
    model.stack(Direction::Left).unwrap();
    assert_eq!(
        model.stack_members(WindowId(4)).unwrap(),
        [WindowId(4), WindowId(2)]
    );
    model.focus_window(WindowId(3)).unwrap();
    model.stack(Direction::Left).unwrap();
    assert_eq!(model.stack_members(WindowId(3)).unwrap().len(), 3);
    model.swap_direction(Direction::Left).unwrap();
    model.focus_window(WindowId(2)).unwrap();
    assert_eq!(model.stack_members(WindowId(4)).unwrap()[0], WindowId(2));
    model.close_window(Some(WindowId(3))).unwrap();
    let t = CommandDispatcher::dispatch(
        &mut model,
        M::SendToWorkspace {
            monitor: Some(0),
            workspace: 3,
        },
        1,
    )
    .unwrap();
    assert_eq!(t.focused_monitor_after, 1);
    assert_eq!(t.focused_window_after, Some(WindowId(4)));
    assert_eq!(t.after.len(), 2);
    assert_eq!(model.active_workspace(0), Some(2));
    assert!(model.stack_members(WindowId(4)).is_none());
    assert_eq!(model.recent_workspace(), None);
}

#[test]
fn previous_workspace_toggles_per_display_and_reopens_collapsed_slots() {
    let mut m = WorkspaceModel::new(dual_specs(), 1).unwrap();
    for (mon, n) in [(0, 6), (1, 9), (1, 4), (1, 4)] {
        m.switch_workspace(Some(mon), n).unwrap();
    }
    assert_eq!(m.open_workspace_count(1), 4);
    for n in [9, 4, 9] {
        CommandDispatcher::dispatch(&mut m, ManagerCommand::RecentWorkspace, 1).unwrap();
        assert_eq!(m.active_workspace(1), Some(n));
        assert_eq!(m.active_workspace(0), Some(6));
    }
    m.switch_workspace(Some(0), 6).unwrap();
    assert_eq!(m.recent_workspace(), Some(2));
}

#[test]
fn automatic_layout_counts_slots_and_respects_manual_override() {
    use ManagerCommand as M;
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    let cfg = motionwm::config::MotionConfig::from_toml_str(
        r#"
        [[auto_layouts]]
        workspace=4
        min_tiles=2
        mode="rows"
        [[auto_layouts]]
        workspace=4
        monitor=1
        min_tiles=3
        mode="vertical_stack"
    "#,
    )
    .unwrap();
    model.configure_auto_layouts(&cfg.auto_layouts);
    let mut apply = |command| {
        CommandDispatcher::dispatch(&mut model, command, 0).unwrap();
        model.workspace_layout_mode(1, 4).unwrap()
    };
    let open = |n| M::OpenWindow {
        window: WindowId(n),
        handle: None,
        monitor: None,
        workspace: None,
        floating: None,
    };
    assert_eq!(apply(open(1)), LayoutMode::EqualColumns);
    assert_eq!(apply(open(2)), LayoutMode::Rows);
    assert_eq!(apply(open(3)), LayoutMode::VerticalStack);
    assert_eq!(apply(M::Stack(Direction::Up)), LayoutMode::Rows);
    assert_eq!(apply(M::Layout(Some(LayoutMode::Grid))), LayoutMode::Grid);
    assert_eq!(apply(M::Unstack), LayoutMode::Grid);
    assert_eq!(apply(M::Layout(None)), LayoutMode::VerticalStack);
    assert_eq!(apply(M::CloseWindow { window: None }), LayoutMode::Rows);
    assert_eq!(
        apply(M::CloseWindow { window: None }),
        LayoutMode::EqualColumns
    );
}

#[test]
fn preselect_forces_one_split_and_ignores_floats() {
    for direction in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        let mut m = WorkspaceModel::new(dual_specs(), 1).unwrap();
        m.open_window(WindowId(1), None, None, None, None).unwrap();
        m.preselect(Some(direction));
        m.open_window(
            WindowId(2),
            None,
            None,
            None,
            Some(Rect::new(0, 0, 320, 200)),
        )
        .unwrap();
        m.open_window(WindowId(3), None, None, None, None).unwrap();
        let mut tiles = Vec::new();
        m.collect_visible_placements(&mut tiles);
        let tile = |n| tiles.iter().find(|t| t.window == WindowId(n)).unwrap().rect;
        let (a, b) = (tile(1), tile(3));
        assert!(match direction {
            Direction::Left => b.right() < a.left(),
            Direction::Right => a.right() < b.left(),
            Direction::Up => b.bottom() < a.top(),
            Direction::Down => a.bottom() < b.top(),
        });
        m.open_window(WindowId(4), None, None, None, None).unwrap();
        tiles.clear();
        m.collect_visible_placements(&mut tiles);
        let c = tiles.iter().find(|t| t.window == WindowId(4)).unwrap().rect;
        assert!(c.x > b.x || c.y > b.y);
    }
}

#[test]
fn route_is_explainable_and_preserves_fixed_size_and_shell_exclusions() {
    let cfg = motionwm::config::MotionConfig::from_toml_str(
        r#"
        [[rules]]
        name="tools"
        process_equals="demo.exe"
        action="route"
        workspace=3
        monitor=1

        [[rules]]
        name="fixed size"
        process_equals="dialog.exe"
        action="float"
        centered=false
        topmost=true
    "#,
    )
    .unwrap();
    let rules = cfg.build_rule_engine().unwrap();
    let mut id = WindowIdentity {
        process_name: "demo".into(),
        is_resizable: true,
        ..Default::default()
    };
    let (action, reason) = rules.explain(&id);
    assert_eq!(reason, "tools");
    assert_eq!(action.destination(0, 2), Some((1, 3)));
    assert_eq!(action.destination(0, 1), Some((0, 3)));
    id.is_resizable = false;
    let decision = rules.decide(&id);
    assert!(matches!(decision.action, WindowRuleAction::Float { .. }));
    assert_eq!(decision.reason, "fixed size");
    assert_eq!(decision.float_options(), None);
    let dialog = WindowIdentity {
        process_name: "dialog".into(),
        ..id.clone()
    };
    assert_eq!(
        rules.decide(&dialog).float_options(),
        Some((false, true, false))
    );
    id.is_tool_window = true;
    assert_eq!(rules.evaluate(&id), WindowRuleAction::Ignore);
    id.process_name = "Reticle".into();
    assert_eq!(rules.explain(&id).1, "builtin-reticle");
}

#[test]
fn search_shell_never_enters_tiling_while_settings_tiles_and_its_overlays_stay_ignored() {
    let rules = RuleEngine::default();
    for name in [
        "SearchHost",
        "ShellExperienceHost",
        "StartMenuExperienceHost",
        "ShellHost",
    ] {
        let id = WindowIdentity {
            process_name: name.into(),
            is_resizable: true,
            ..Default::default()
        };
        assert_eq!(rules.evaluate(&id), WindowRuleAction::Ignore);
    }

    let settings_window = WindowIdentity {
        process_name: "MotionWMSettings".into(),
        title: "MotionWM Settings".into(),
        is_resizable: true,
        is_tool_window: false,
        ..Default::default()
    };
    assert_eq!(rules.evaluate(&settings_window), WindowRuleAction::Tile);

    let bar_overlay = WindowIdentity {
        process_name: "MotionWMSettings".into(),
        is_resizable: false,
        is_tool_window: true,
        ..Default::default()
    };
    assert_eq!(rules.evaluate(&bar_overlay), WindowRuleAction::Ignore);

    // Even explicit user Tile / Float rules for MotionWMSettings cannot capture its tool overlays.
    for action in [
        WindowRuleAction::Tile,
        WindowRuleAction::Float {
            centered: true,
            topmost: false,
            pinned: false,
        },
    ] {
        let custom = RuleEngine::with_builtin_defaults(vec![WindowRule {
            name: "custom-settings".into(),
            process_equals: Some("MotionWMSettings".into()),
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action,
        }])
        .unwrap();
        assert_eq!(custom.evaluate(&settings_window), action);
        assert_eq!(custom.evaluate(&bar_overlay), WindowRuleAction::Ignore);
    }
}

#[test]
fn toggle_monocle_command_switches_layout_and_is_suppressed_during_drag() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    for id in [1u32, 2u32] {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: None,
                monitor: Some(1),
                workspace: Some(4),
                floating: None,
            },
            id as u64,
        )
        .unwrap();
    }
    assert_eq!(
        model.workspace_layout_mode(1, 4),
        Some(LayoutMode::EqualColumns)
    );

    let entered =
        CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleMonocle, 3).unwrap();
    assert!(!entered.reflow_suppressed_by_drag);
    assert_eq!(model.workspace_layout_mode(1, 4), Some(LayoutMode::Monocle));
    assert_eq!(entered.after.len(), 1);
    assert_eq!(entered.after[0].window, WindowId(2));
    assert_eq!(entered.after[0].rect, model.monitor_usable_rect(1).unwrap());

    let exited = CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleMonocle, 4).unwrap();
    assert!(!exited.reflow_suppressed_by_drag);
    assert_eq!(
        model.workspace_layout_mode(1, 4),
        Some(LayoutMode::EqualColumns)
    );
    assert_eq!(exited.after.len(), 2);

    // User drag suppresses ToggleMonocle until the drag ends.
    let drag = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::BeginUserDrag {
            window: WindowId(2),
        },
        5,
    )
    .unwrap();
    assert!(drag.reflow_suppressed_by_drag);
    let suppressed =
        CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleMonocle, 6).unwrap();
    assert!(suppressed.reflow_suppressed_by_drag);
    assert_eq!(
        model.workspace_layout_mode(1, 4),
        Some(LayoutMode::EqualColumns)
    );

    CommandDispatcher::dispatch(&mut model, ManagerCommand::EndUserDrag, 7).unwrap();
    let resumed =
        CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleMonocle, 8).unwrap();
    assert!(!resumed.reflow_suppressed_by_drag);
    assert_eq!(model.workspace_layout_mode(1, 4), Some(LayoutMode::Monocle));
    assert_eq!(resumed.after.len(), 1);
}

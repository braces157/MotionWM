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
            topmost: true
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
        action: WindowRuleAction::Ignore,
    };
    assert!(RuleEngine::with_builtin_defaults(vec![bad]).is_err());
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
            action: WindowRuleAction::Float {
                centered: true,
                topmost: false,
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
        }
    );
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
    // PLAN.md P04 target: p95 <= 2 ms (2,000,000 ns) for 32 windows.
    assert!(
        p95 <= 2_000_000,
        "32-window command p95 {p95} ns exceeded 2 ms budget"
    );
}

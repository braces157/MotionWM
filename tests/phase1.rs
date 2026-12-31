use std::collections::HashMap;

use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::compat_ws::{BarStateSnapshot, CompatCommand, parse_compat_command};
use motionwm::config::MotionConfig;
use motionwm::controller::Controller;
use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, vk};
use motionwm::layout::{
    Direction, MonitorSpec, Rect, ResizeAxis, TilePlacement, Visibility, WindowId,
};
use motionwm::model::{HandleFingerprint, LayoutMode, WindowMode, WorkspaceModel};
use motionwm::recovery::RecoveryJournal;
use motionwm::rules::{RuleEngine, WindowIdentity, WindowRuleAction};
use motionwm::win32::{HideMode, PlatformBackend, PlatformError};

fn monitor(id: &str, x: i32, width: i32, height: i32) -> MonitorSpec {
    MonitorSpec {
        id: id.into(),
        monitor_rect: Rect::new(x, 0, width, height),
        work_rect: Rect::new(x, 0, width, height),
        dpi: 96,
        inner_gap_logical_px: 10,
        outer_gap_logical_px: 10,
        initial_workspace: 1,
    }
}

fn fp(id: u32) -> HandleFingerprint {
    HandleFingerprint {
        hwnd: (0x1000 + id) as isize,
        pid: 4200 + id,
    }
}

fn visible(model: &WorkspaceModel) -> Vec<TilePlacement> {
    let mut out = Vec::new();
    model.collect_visible_placements(&mut out);
    out
}

#[derive(Default)]
struct MockBackend {
    bounds: HashMap<isize, Rect>,
    hidden: HashMap<isize, HideMode>,
    foreground: Option<isize>,
}

impl PlatformBackend for MockBackend {
    fn is_window_valid(&self, _fp: HandleFingerprint) -> bool {
        true
    }
    fn is_window_minimized(&self, _hwnd: isize) -> bool {
        false
    }
    fn is_window_maximized(&self, _hwnd: isize) -> bool {
        false
    }
    fn extended_frame_bounds(&self, hwnd: isize) -> Option<Rect> {
        self.bounds.get(&hwnd).copied()
    }
    fn set_bounds(&mut self, fp: HandleFingerprint, target: Rect) -> Result<(), PlatformError> {
        self.bounds.insert(fp.hwnd, target);
        Ok(())
    }
    fn set_cloaked(&mut self, fp: HandleFingerprint, cloaked: bool) -> Result<(), PlatformError> {
        if cloaked {
            self.hidden.insert(fp.hwnd, HideMode::Cloak);
        } else {
            self.hidden.remove(&fp.hwnd);
        }
        Ok(())
    }
    fn set_hidden_with_mode(
        &mut self,
        fp: HandleFingerprint,
        mode: HideMode,
    ) -> Result<(), PlatformError> {
        self.hidden.insert(fp.hwnd, mode);
        Ok(())
    }
    fn restore_visibility(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        self.hidden.remove(&fp.hwnd);
        Ok(())
    }
    fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        self.foreground = Some(fp.hwnd);
        Ok(())
    }
    fn foreground_hwnd(&self) -> Option<isize> {
        self.foreground
    }
}

fn test_controller(specs: Vec<MonitorSpec>) -> Controller<MockBackend> {
    let model = WorkspaceModel::new(specs, 0).unwrap();
    let journal = RecoveryJournal::in_memory();
    Controller::new(model, MockBackend::default(), journal)
}

#[test]
fn pinned_window_follows_workspace_switches_without_hiding_or_creating_niri_workspaces() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "niri"
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    model.follow_config(None, &cfg, true);

    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), Some(fp(2)), Some(0), Some(1), None)
        .unwrap();

    // Pin window 2: converts to floating topmost + pinned.
    let t = CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 1).unwrap();
    assert!(model.is_pinned(WindowId(2)));
    assert!(matches!(
        model.window(WindowId(2)).unwrap().mode,
        WindowMode::Floating {
            pinned: true,
            topmost: true,
            ..
        }
    ));
    assert_eq!(t.focused_window_after, Some(WindowId(2)));

    // Switch to trailing empty workspace 2 in Niri style: pinned window follows seamlessly
    // without a visibility drop and without causing workspace 3 to spawn.
    let ws_before = model.open_workspace_count(0);
    let sw = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        2,
    )
    .unwrap();
    assert_eq!(model.active_workspace(0), Some(2));
    assert_eq!(model.open_workspace_count(0), ws_before);
    assert_eq!(model.window(WindowId(2)).unwrap().workspace, 2);
    assert!(visible(&model).iter().any(|p| p.window == WindowId(2)));
    assert!(
        !sw.visibility_changes
            .iter()
            .any(|vc| vc.window == WindowId(2)),
        "pinned window should stay continuously visible across workspace switch"
    );

    // Unpinning a window originally pinned from tiling returns it to tiling on workspace 2;
    // switching back to 1 leaves it behind.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 3).unwrap();
    assert!(!model.is_pinned(WindowId(2)));
    assert_eq!(model.window(WindowId(2)).unwrap().mode, WindowMode::Tiling);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        4,
    )
    .unwrap();
    assert_eq!(model.window(WindowId(2)).unwrap().workspace, 2);
    assert!(!visible(&model).iter().any(|p| p.window == WindowId(2)));
}

#[test]
fn pinned_sole_window_in_niri_keeps_workspace_two_and_switches_via_win_down() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "niri"
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    model.follow_config(None, &cfg, true);

    // Only one window on a dynamic Niri monitor (fixed_workspaces = 0).
    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    assert_eq!(model.open_workspace_count(0), 2);

    // Pinning it must NOT collapse workspace 2 away, and Win+Down must switch to workspace 2
    // while carrying the pinned window and keeping focus on it without spawning workspace 3.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 1).unwrap();
    assert!(model.is_pinned(WindowId(1)));
    assert_eq!(model.open_workspace_count(0), 2);

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusDirection {
            direction: Direction::Down,
        },
        2,
    )
    .unwrap();
    assert_eq!(model.active_workspace(0), Some(2));
    assert_eq!(model.open_workspace_count(0), 2);
    assert_eq!(model.focused_window(), Some(WindowId(1)));
    assert_eq!(model.window(WindowId(1)).unwrap().workspace, 2);

    // Unpinning while focused on workspace 2 returns it to tiling immediately.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 3).unwrap();
    assert!(!model.is_pinned(WindowId(1)));
    assert_eq!(model.window(WindowId(1)).unwrap().mode, WindowMode::Tiling);
    assert_eq!(model.focused_window(), Some(WindowId(1)));
}

#[test]
fn pinned_float_stays_floating_on_unpin_and_pip_focus_follows_tiles() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "niri"
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    model.follow_config(None, &cfg, true);

    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), Some(fp(2)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(3), Some(fp(3)), Some(0), Some(2), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        1,
    )
    .unwrap();

    // Float window 2 first, then pin it -> unpinning must keep it floating.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        2,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFloating, 3).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 4).unwrap();
    assert!(model.is_pinned(WindowId(2)));

    // Switching with pinned window focused keeps focus on pinned window across ws2 so Win+Alt+P unpins it.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusDirection {
            direction: Direction::Down,
        },
        5,
    )
    .unwrap();
    assert_eq!(model.active_workspace(0), Some(2));
    assert_eq!(model.focused_window(), Some(WindowId(2)));

    // Switching back while a tiled window (not the pinned window) is focused gives focus to ws1's tile.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(3),
        },
        6,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusDirection {
            direction: Direction::Up,
        },
        7,
    )
    .unwrap();
    assert_eq!(model.active_workspace(0), Some(1));
    assert_eq!(model.focused_window(), Some(WindowId(1)));
    assert_eq!(model.window(WindowId(2)).unwrap().workspace, 1);

    // Unpinning the originally-floating window keeps it floating.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        8,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 9).unwrap();
    assert!(!model.is_pinned(WindowId(2)));
    assert!(matches!(
        model.window(WindowId(2)).unwrap().mode,
        WindowMode::Floating { pinned: false, .. }
    ));
}

#[test]
fn pinned_rule_and_bar_snapshot_metadata() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [[rules]]
        name = "pip"
        title_contains = "Picture in picture"
        action = "float"
        centered = false
        topmost = true
        pinned = true
        "#,
    )
    .unwrap();
    let engine = RuleEngine::with_builtin_defaults(cfg.rules.clone()).unwrap();
    let id = WindowIdentity {
        process_name: "firefox".into(),
        class_name: "MozillaWindowClass".into(),
        title: "Picture in picture".into(),
        is_resizable: true,
        ..Default::default()
    };
    let decision = engine.decide(&id);
    assert_eq!(
        decision.action,
        WindowRuleAction::Float {
            centered: false,
            topmost: true,
            pinned: true,
        }
    );
    assert_eq!(decision.float_options(), Some((false, true, true)));

    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 1).unwrap();
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let win_json = snap.window_json(WindowId(1)).unwrap();
    assert_eq!(win_json["isPinned"], true);
}

#[test]
fn deck_layout_tiles_master_plus_single_active_card_with_tabs_and_cycling() {
    let mut cfg = MotionConfig::default();
    cfg.gaps.outer_logical_px = 10;
    cfg.gaps.inner_logical_px = 10;
    cfg.layout.default_mode = LayoutMode::Deck;
    cfg.layout.deck_tabs = true;
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1220, 820)], 0).unwrap();
    model.follow_config(None, &cfg, true);

    for id in 1..=4 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }

    // Master (1) on left, most recently opened card (4) active on right; cards 2 & 3 hidden.
    let vis = visible(&model);
    assert_eq!(vis.len(), 2);
    let master = vis.iter().find(|p| p.window == WindowId(1)).unwrap().rect;
    let deck = vis.iter().find(|p| p.window == WindowId(4)).unwrap().rect;
    assert_eq!(master.x, 10);
    assert_eq!(master.height, 800);
    assert!(deck.x > master.right());
    // Tab bar height (26px at 96 DPI) is reserved above the deck card when 2+ cards exist.
    assert_eq!(deck.y, 10 + 26);
    assert_eq!(deck.height, 800 - 26);
    assert_eq!(
        model.tab_members(WindowId(4)),
        vec![WindowId(4), WindowId(2), WindowId(3)]
    );
    assert!(model.tab_members(WindowId(1)).is_empty());

    // Bar snapshot exposes Deck card stack for clickable tab bars.
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let deck_json = snap.window_json(WindowId(4)).unwrap();
    assert_eq!(
        deck_json["stack"],
        serde_json::json!(["win-4", "win-2", "win-3"])
    );
    assert_eq!(deck_json["stackBarHeight"], 26);

    // Focusing master keeps card 4 visible on the right!
    model.focus_direction(Direction::Left).unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(1)));
    let vis_after_left = visible(&model);
    assert!(vis_after_left.iter().any(|p| p.window == WindowId(4)));

    // CycleStack cycles the deck stack even while master is focused (4 -> 2 -> 3).
    model.cycle_stack(false).unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(2)));
    assert!(visible(&model).iter().any(|p| p.window == WindowId(2)));
    assert!(!visible(&model).iter().any(|p| p.window == WindowId(4)));

    // Directional Down inside deck cycles 2 -> 3; Left jumps to master; Move Left swaps into master.
    model.focus_direction(Direction::Down).unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(3)));
    model.move_direction(Direction::Left).unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(3)));
    let vis_swapped = visible(&model);
    assert_eq!(
        vis_swapped
            .iter()
            .find(|p| p.window == WindowId(3))
            .unwrap()
            .rect,
        master
    );
    // Horizontal resize adjusts master/deck split ratio.
    let before_w = vis_swapped
        .iter()
        .find(|p| p.window == WindowId(3))
        .unwrap()
        .rect
        .width;
    model.resize_focused(ResizeAxis::Width, 10).unwrap();
    let after_w = visible(&model)
        .iter()
        .find(|p| p.window == WindowId(3))
        .unwrap()
        .rect
        .width;
    assert!(after_w > before_w);
}

#[test]
fn unnamed_scratchpad_stash_toggle_cycle_and_recovery_hide_mode() {
    let mut ctrl = test_controller(vec![monitor("m0", 0, 1200, 800)]);
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp(1)),
            monitor: Some(0),
            workspace: Some(1),
            floating: None,
        },
        1,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp(2)),
            monitor: Some(0),
            workspace: Some(1),
            floating: None,
        },
        2,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(3),
            handle: Some(fp(3)),
            monitor: Some(0),
            workspace: Some(1),
            floating: None,
        },
        3,
    )
    .unwrap();

    // Stash windows 3 and 2 into unnamed scratchpad; controller must hide them with HideMode::Hide.
    let t1 = ctrl
        .execute_command(ManagerCommand::MoveToScratchpad, 4)
        .unwrap();
    assert!(
        t1.visibility_changes
            .iter()
            .any(|vc| { vc.window == WindowId(3) && vc.after == Visibility::Hidden })
    );
    assert_eq!(
        ctrl.backend().hidden.get(&fp(3).hwnd),
        Some(&HideMode::Hide)
    );
    assert!(ctrl.model().is_stashed_scratchpad(WindowId(3)));

    ctrl.execute_command(ManagerCommand::MoveToScratchpad, 5)
        .unwrap();
    assert_eq!(
        ctrl.backend().hidden.get(&fp(2).hwnd),
        Some(&HideMode::Hide)
    );
    assert_eq!(ctrl.model().unnamed_scratchpad_count(), 2);

    // Switch to workspace 2, pop scratchpad (window 3 appears floating on workspace 2).
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        6,
    )
    .unwrap();
    ctrl.execute_command(ManagerCommand::ToggleScratchpad { slot: None }, 7)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(3)));
    assert_eq!(ctrl.model().window(WindowId(3)).unwrap().workspace, 2);
    assert!(!ctrl.backend().hidden.contains_key(&fp(3).hwnd));

    // Cycle to the next stashed window (window 2 replaces window 3).
    ctrl.execute_command(ManagerCommand::CycleScratchpad { reverse: false }, 8)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(2)));
    assert_eq!(
        ctrl.backend().hidden.get(&fp(3).hwnd),
        Some(&HideMode::Hide)
    );
    assert!(!ctrl.backend().hidden.contains_key(&fp(2).hwnd));

    // Toggling while focused hides window 2 back into stash.
    ctrl.execute_command(ManagerCommand::ToggleScratchpad { slot: None }, 9)
        .unwrap();
    assert_eq!(
        ctrl.backend().hidden.get(&fp(2).hwnd),
        Some(&HideMode::Hide)
    );
    assert!(ctrl.model().is_stashed_scratchpad(WindowId(2)));

    // Clean exit / recovery restores ALL hidden scratchpad windows!
    let _ = ctrl.recover_windows();
    assert!(ctrl.backend().hidden.is_empty());
}

#[test]
fn named_scratchpad_config_binding_toggle_and_auto_hide() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 10
        outer_logical_px = 10

        [scratchpad]
        auto_hide_on_focus_loss = false

        [[scratchpads]]
        name = "term"
        process_equals = "WindowsTerminal"
        launch = 'wt.exe -w scratchpad'
        width = "60%"
        height = "50%"
        centered = true
        topmost = true
        auto_hide_on_focus_loss = true

        [bindings]
        "Win+Alt+N" = "toggle-scratchpad term"
        "#,
    )
    .unwrap();

    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1020, 820)], 0).unwrap();
    model.follow_config(None, &cfg, true);
    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), Some(fp(2)), Some(0), Some(1), None)
        .unwrap();

    // Bind window 2 as named scratchpad slot 0 ("term").
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::BindScratchpad {
            slot: 0,
            window: WindowId(2),
            show: true,
        },
        1,
    )
    .unwrap();
    assert_eq!(model.scratchpad_window(0), Some(WindowId(2)));
    assert_eq!(model.focused_window(), Some(WindowId(2)));
    let rect = visible(&model)
        .into_iter()
        .find(|p| p.window == WindowId(2))
        .unwrap()
        .rect;
    // Usable rect is 1000x800 -> 60%x50% = 600x400 centered at (210, 210).
    assert_eq!(rect, Rect::new(210, 210, 600, 400));

    // Clicking/focusing normal window 1 auto-hides "term" because auto_hide_on_focus_loss = true!
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        2,
    )
    .unwrap();
    assert!(model.is_stashed_scratchpad(WindowId(2)));
    assert!(!visible(&model).iter().any(|p| p.window == WindowId(2)));

    // Toggling slot 0 pulls it back onto workspace 2.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::ToggleScratchpad { slot: Some(0) },
        4,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(2)));
    assert!(!model.is_stashed_scratchpad(WindowId(2)));
    assert_eq!(model.window(WindowId(2)).unwrap().workspace, 2);

    // Invalid scratchpad name in [bindings] or unsafe .bat launch is rejected by validation.
    assert!(
        MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Win+Alt+N" = "toggle-scratchpad missing"
            "#
        )
        .is_err()
    );
    assert!(
        MotionConfig::from_toml_str(
            r#"
            [[scratchpads]]
            name = "bad"
            process_equals = "notepad"
            launch = "evil.bat"
            "#
        )
        .is_err()
    );
}

#[test]
fn special_overlay_workspace_tiles_above_normal_workspace_and_toggles_cleanly() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 10
        outer_logical_px = 10

        [scratchpad]
        special_width = "80%"
        special_height = "80%"
        special_mode = "equal_columns"
        "#,
    )
    .unwrap();
    let mut ctrl = test_controller(vec![
        monitor("m0", 0, 1020, 820),
        monitor("m1", 1020, 1020, 820),
    ]);
    ctrl.model_mut().follow_config(None, &cfg, true);

    for id in 1..=3 {
        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(fp(id)),
                monitor: Some(0),
                workspace: Some(1),
                floating: None,
            },
            u64::from(id),
        )
        .unwrap();
    }

    // Move windows 3 and 2 into special workspace (currently closed -> hidden with HideMode::Hide).
    ctrl.execute_command(ManagerCommand::MoveToSpecialWorkspace, 4)
        .unwrap();
    ctrl.execute_command(ManagerCommand::MoveToSpecialWorkspace, 5)
        .unwrap();
    assert_eq!(ctrl.model().special_workspace_count(), 2);
    assert_eq!(
        ctrl.backend().hidden.get(&fp(3).hwnd),
        Some(&HideMode::Hide)
    );
    assert_eq!(
        ctrl.backend().hidden.get(&fp(2).hwnd),
        Some(&HideMode::Hide)
    );
    // Window 1 remains tiled alone on workspace 1 underneath.
    assert_eq!(visible(ctrl.model()).len(), 1);

    // Toggle special workspace open on monitor 0: BOTH normal window 1 AND special windows 2 & 3 are visible!
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, 6)
        .unwrap();
    assert_eq!(ctrl.model().special_workspace_open_monitor(), Some(0));
    let vis = visible(ctrl.model());
    assert_eq!(vis.len(), 3);
    // Special area is 80% of 1000x800 = 800x640 centered at (110, 90).
    let r2 = vis.iter().find(|p| p.window == WindowId(2)).unwrap().rect;
    let r3 = vis.iter().find(|p| p.window == WindowId(3)).unwrap().rect;
    assert_eq!(r3.x, 110);
    assert_eq!(r3.y, 90);
    assert_eq!(r3.height, 640);
    assert_eq!(r2.right(), 910);
    assert!(r2.x > r3.right());

    // Toggle special workspace closed: windows 2 & 3 hide again, focus returns to normal window 1!
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, 7)
        .unwrap();
    assert_eq!(ctrl.model().special_workspace_open_monitor(), None);
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(1)));
    assert_eq!(
        ctrl.backend().hidden.get(&fp(2).hwnd),
        Some(&HideMode::Hide)
    );
    assert_eq!(
        ctrl.backend().hidden.get(&fp(3).hwnd),
        Some(&HideMode::Hide)
    );

    // Toggle open again, then move window 2 back out into the normal workspace.
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, 8)
        .unwrap();
    ctrl.execute_command(ManagerCommand::MoveToSpecialWorkspace, 9)
        .unwrap();
    assert_eq!(ctrl.model().special_workspace_count(), 1);
    assert!(!ctrl.model().is_in_special_workspace(WindowId(2)));

    // Crash recovery restores every hidden window cleanly.
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, 10)
        .unwrap();
    let _ = ctrl.recover_windows();
    assert!(ctrl.backend().hidden.is_empty());
}

#[test]
fn phase1_compat_commands_and_default_shortcuts_route_correctly() {
    assert_eq!(
        parse_compat_command(&["toggle-pin"]),
        Some(CompatCommand::TogglePin)
    );
    assert_eq!(
        parse_compat_command(&["layout", "deck"]),
        Some(CompatCommand::SetLayout(LayoutMode::Deck))
    );
    assert_eq!(
        parse_compat_command(&["toggle-scratchpad"]),
        Some(CompatCommand::ToggleScratchpad { name: None })
    );
    assert_eq!(
        parse_compat_command(&["toggle-scratchpad", "term"]),
        Some(CompatCommand::ToggleScratchpad {
            name: Some("term".into())
        })
    );
    assert_eq!(
        parse_compat_command(&["move-to-scratchpad"]),
        Some(CompatCommand::MoveToScratchpad)
    );
    assert_eq!(
        parse_compat_command(&["cycle-scratchpad", "previous"]),
        Some(CompatCommand::CycleScratchpad { reverse: true })
    );
    assert_eq!(
        parse_compat_command(&["toggle-special-workspace"]),
        Some(CompatCommand::ToggleSpecialWorkspace)
    );
    assert_eq!(
        parse_compat_command(&["move-to-special-workspace"]),
        Some(CompatCommand::MoveToSpecialWorkspace)
    );

    let mut router = HotkeyRouter::default();
    let press = |r: &mut HotkeyRouter, mods: &[u16], key: u16| -> InputAction {
        r.reset_modifiers();
        for &m in mods {
            r.on_key(KeyEvent {
                vk: m,
                is_key_down: true,
            });
        }
        r.on_key(KeyEvent {
            vk: key,
            is_key_down: true,
        })
    };
    assert_eq!(
        press(&mut router, &[vk::LWIN, vk::LALT], vk::KEY_P),
        InputAction::Command(ManagerCommand::TogglePin)
    );
    assert_eq!(
        press(&mut router, &[vk::LALT, vk::LSHIFT], vk::KEY_S),
        InputAction::Command(ManagerCommand::ToggleScratchpad { slot: None })
    );
    assert_eq!(
        press(&mut router, &[vk::LALT, vk::LSHIFT], vk::KEY_M),
        InputAction::Command(ManagerCommand::MoveToScratchpad)
    );
    assert_eq!(
        press(&mut router, &[vk::LWIN, vk::LALT], vk::SPACE),
        InputAction::Command(ManagerCommand::ToggleSpecialWorkspace)
    );
    assert_eq!(
        press(&mut router, &[vk::LWIN, vk::LALT, vk::LSHIFT], vk::SPACE),
        InputAction::Command(ManagerCommand::MoveToSpecialWorkspace)
    );
    assert_eq!(
        press(&mut router, &[vk::LWIN, vk::LALT], vk::KEY_D),
        InputAction::Command(ManagerCommand::Layout(Some(LayoutMode::Deck)))
    );
}

#[test]
fn special_workspace_fullscreen_minimize_and_move_preserve_ownership_without_crashing() {
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    for id in 1..=3 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    // Move window 2 into the special workspace first, then fullscreen normal window 1 beneath it,
    // then open the special workspace so normal window 1 stays fullscreen underneath.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToSpecialWorkspace, 2).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFullscreen, 4).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 5).unwrap();
    assert!(model.is_special_focused());
    assert_eq!(model.focused_window(), Some(WindowId(2)));

    // Pressing ToggleFullscreen inside the special workspace must fullscreen window 2 inside
    // special.workspace without recursing on normal window 1.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFullscreen, 6).unwrap();
    assert!(matches!(
        model.window(WindowId(2)).unwrap().mode,
        WindowMode::Fullscreen { .. }
    ));
    assert!(model.is_in_special_workspace(WindowId(2)));
    assert!(matches!(
        model.window(WindowId(1)).unwrap().mode,
        WindowMode::Fullscreen { .. }
    ));
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFullscreen, 7).unwrap();
    assert_eq!(model.window(WindowId(2)).unwrap().mode, WindowMode::Tiling);
    assert!(model.is_in_special_workspace(WindowId(2)));

    // Minimizing and restoring a special window keeps it inside the special workspace.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MinimizeWindow {
            window: WindowId(2),
        },
        8,
    )
    .unwrap();
    assert!(matches!(
        model.window(WindowId(2)).unwrap().mode,
        WindowMode::Minimized { .. }
    ));
    assert!(model.is_in_special_workspace(WindowId(2)));
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        9,
    )
    .unwrap();
    assert_eq!(model.window(WindowId(2)).unwrap().mode, WindowMode::Tiling);
    assert!(model.is_in_special_workspace(WindowId(2)));
    assert!(model.is_special_focused());

    // Sending a special window to workspace 2 detaches it cleanly from special.workspace.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MoveAndFollow {
            window: None,
            monitor: Some(0),
            workspace: 2,
        },
        10,
    )
    .unwrap();
    assert!(!model.is_in_special_workspace(WindowId(2)));
    assert_eq!(model.special_workspace_count(), 0);
    assert_eq!(model.window(WindowId(2)).unwrap().workspace, 2);
    assert_eq!(model.focused_window(), Some(WindowId(2)));
}

#[test]
fn move_workspace_excludes_special_windows_and_keeps_pin_and_native_fs_guards_consistent() {
    let mut model = WorkspaceModel::new(
        vec![monitor("m0", 0, 1200, 800), monitor("m1", 1200, 1200, 800)],
        0,
    )
    .unwrap();
    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), Some(fp(2)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(3), Some(fp(3)), Some(1), Some(1), None)
        .unwrap();

    // Move window 2 into special workspace and open on monitor 0.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToSpecialWorkspace, 2).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 3).unwrap();
    assert_eq!(model.special_workspace_open_monitor(), Some(0));

    // Swap monitor 0 and monitor 1 normal workspaces: special window 2 must stay on monitor 0.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveWorkspace { monitor: 1 }, 4)
        .unwrap();
    assert_eq!(model.window(WindowId(1)).unwrap().monitor, 1);
    assert_eq!(model.window(WindowId(3)).unwrap().monitor, 0);
    assert_eq!(model.window(WindowId(2)).unwrap().monitor, 0);
    assert_eq!(model.special_workspace_open_monitor(), Some(0));

    // Saved-pinned NativeFullscreen window must still block move_workspace.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        5,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 6).unwrap();
    model.set_native_fullscreen(WindowId(1), true).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveWorkspace { monitor: 0 }, 7)
        .unwrap();
    assert_eq!(
        model.window(WindowId(1)).unwrap().monitor,
        1,
        "native fullscreen saved-pinned window must block move_workspace"
    );
}

#[test]
fn carried_pins_stay_above_fullscreen_and_saved_pins_keep_workspace_alive() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        persistent_empty_workspaces = false
        local_workspaces_per_monitor = 1
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    model.follow_config(None, &cfg, true);

    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), Some(fp(2)), Some(0), Some(2), None)
        .unwrap();
    // Fullscreen window 1 on workspace 1.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFullscreen, 2).unwrap();

    // Pin window 2 on workspace 2, then switch to workspace 1 (which has fullscreen window 1).
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 4).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        5,
    )
    .unwrap();
    assert!(
        visible(&model).iter().any(|p| p.window == WindowId(2)),
        "carried pinned window must remain visible above destination fullscreen window"
    );
    assert_eq!(model.focused_window(), Some(WindowId(2)));

    // Move back to workspace 2, minimize saved-pinned window 2, then switch to workspace 1:
    // workspace 2 must stay alive so restoring window 2 does not panic.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        6,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MinimizeWindow {
            window: WindowId(2),
        },
        7,
    )
    .unwrap();
    // Bar snapshot still reports isPinned=true for minimized pinned window.
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    assert_eq!(snap.window_json(WindowId(2)).unwrap()["isPinned"], true);

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        8,
    )
    .unwrap();
    assert!(model.open_workspace_count(0) >= 2);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        9,
    )
    .unwrap();
    assert!(model.is_pinned(WindowId(2)));

    // MoveAndFollow on a tiled window sharing a workspace with a pinned float keeps focus on the moved window.
    model
        .open_window(WindowId(3), Some(fp(3)), Some(0), Some(2), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(3)),
            monitor: Some(0),
            workspace: 3,
        },
        10,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(3)));
}

#[test]
fn named_scratchpad_reload_remapping_sizing_recentering_autohide_and_slot_displacement() {
    let cfg1 = MotionConfig::from_toml_str(
        r#"
        [[scratchpads]]
        name = "term"
        process_equals = "wt"
        width = "600px"
        height = "400px"
        centered = false
        auto_hide_on_focus_loss = true

        [[scratchpads]]
        name = "music"
        process_equals = "spotify"
        centered = true
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(
        vec![monitor("m0", 0, 1200, 800), monitor("m1", 1200, 1200, 800)],
        0,
    )
    .unwrap();
    model.follow_config(None, &cfg1, true);

    model
        .open_window(
            WindowId(1),
            Some(fp(1)),
            Some(0),
            Some(1),
            Some(Rect::new(40, 50, 900, 700)),
        )
        .unwrap();
    model
        .open_window(
            WindowId(2),
            Some(fp(2)),
            Some(0),
            Some(1),
            Some(Rect::new(80, 90, 500, 350)),
        )
        .unwrap();

    // Bind slot 0 (term, centered=false, width=600px, height=400px): keeps saved (x, y) while applying dimensions.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::BindScratchpad {
            slot: 0,
            window: WindowId(1),
            show: true,
        },
        1,
    )
    .unwrap();
    let r1 = visible(&model)
        .into_iter()
        .find(|p| p.window == WindowId(1))
        .unwrap()
        .rect;
    assert_eq!((r1.x, r1.y, r1.width, r1.height), (40, 50, 600, 400));

    // Bind slot 1 (music, centered=true, no explicit width/height): showing it must auto-hide slot 0 (term).
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::BindScratchpad {
            slot: 1,
            window: WindowId(2),
            show: true,
        },
        2,
    )
    .unwrap();
    assert!(
        model.is_stashed_scratchpad(WindowId(1)),
        "showing scratchpad B must auto-hide scratchpad A when auto_hide_on_focus_loss is true"
    );

    // Summoning centered music scratchpad (implicit dimensions) on monitor 1 must recenter it onto monitor 1.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: 1,
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::ToggleScratchpad { slot: Some(1) },
        4,
    )
    .unwrap();
    let r2 = visible(&model)
        .into_iter()
        .find(|p| p.window == WindowId(2))
        .unwrap()
        .rect;
    assert!(
        r2.x >= 1200,
        "centered named scratchpad should recenter on target monitor 1, got {r2:?}"
    );
    assert_eq!((r2.width, r2.height), (500, 350));

    // Reorder rules in config: [music, term] -> bindings must follow rule names, not numeric indices.
    let cfg2 = MotionConfig::from_toml_str(
        r#"
        [[scratchpads]]
        name = "music"
        process_equals = "spotify"
        centered = true

        [[scratchpads]]
        name = "term"
        process_equals = "wt"
        width = "600px"
        height = "400px"
        centered = false
        auto_hide_on_focus_loss = true
        "#,
    )
    .unwrap();
    model.follow_config(None, &cfg2, true);
    assert_eq!(model.scratchpad_window(0), Some(WindowId(2)));
    assert_eq!(model.scratchpad_window(1), Some(WindowId(1)));

    // Replacing an occupied hidden slot (slot 1 = hidden term) must preserve displaced window in unnamed_stash.
    model
        .open_window(WindowId(3), Some(fp(3)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::BindScratchpad {
            slot: 1,
            window: WindowId(3),
            show: true,
        },
        5,
    )
    .unwrap();
    assert_eq!(model.scratchpad_window(1), Some(WindowId(3)));
    assert!(model.is_stashed_scratchpad(WindowId(1)));
    assert_eq!(model.unnamed_scratchpad_count(), 1);
}

#[test]
fn reverse_cycle_visits_all_scratchpads_and_special_workspace_deck_and_bar_json_work() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [scratchpad]
        special_mode = "deck"
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(
        vec![monitor("m0", 0, 1200, 800), monitor("m1", 1200, 1200, 800)],
        0,
    )
    .unwrap();
    model.follow_config(None, &cfg, true);

    for id in 1..=3 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
        CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToScratchpad, u64::from(id))
            .unwrap();
    }
    // Pop window 1, then reverse-cycle 3 times -> must visit 3, 2, 1 (never ping-ponging).
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::ToggleScratchpad { slot: None },
        10,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(1)));
    let mut seen = Vec::new();
    for step in 0..3 {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::CycleScratchpad { reverse: true },
            11 + step,
        )
        .unwrap();
        seen.push(model.focused_window().unwrap());
    }
    assert_eq!(seen, vec![WindowId(3), WindowId(2), WindowId(1)]);

    // Special workspace in Deck mode with 3 tiled windows + 1 float: Deck navigation, BarStateSnapshot,
    // and cross-monitor reopen relocation.
    for id in 10..=12 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::MoveToSpecialWorkspace,
            u64::from(id),
        )
        .unwrap();
    }
    model
        .open_window(
            WindowId(13),
            Some(fp(13)),
            Some(0),
            Some(1),
            Some(Rect::new(100, 100, 300, 200)),
        )
        .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToSpecialWorkspace, 20).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 21).unwrap();

    // Open special-workspace windows appear in BarStateSnapshot windows/focused/scratchpad_json.
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let sp_json = snap.scratchpad_json();
    assert_eq!(sp_json["scratchpadCount"], 3);
    assert_eq!(sp_json["specialWorkspaceOpen"], "mon-0");
    assert_eq!(sp_json["specialWorkspaceCount"], 4);
    assert!(snap.window_json(WindowId(13)).is_some());
    assert_eq!(snap.focused_json()["focused"]["id"], "win-13");

    // Focus Deck card 11 and cycle via FocusDirection(Down) & CycleStack inside special workspace.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(11),
        },
        22,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusDirection {
            direction: Direction::Down,
        },
        23,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(12)));
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CycleStack { reverse: false },
        24,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(11)));

    // Close on monitor 0, focus monitor 1, reopen -> floating member 13 relocates to monitor 1.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 25).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: 1,
        },
        26,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 27).unwrap();
    let r13 = visible(&model)
        .into_iter()
        .find(|p| p.window == WindowId(13))
        .unwrap()
        .rect;
    assert!(
        r13.x >= 1200,
        "reopened special workspace float must relocate onto monitor 1, got {r13:?}"
    );
}

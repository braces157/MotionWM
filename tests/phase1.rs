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

#[test]
fn phase1_round2_minor_review_regressions() {
    // 1. Cycling unnamed scratchpads when 3 scratchpads are already shown visits all 3 in both
    //    forward and reverse order without skipping any window.
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    model
        .open_window(WindowId(100), Some(fp(100)), Some(0), Some(1), None)
        .unwrap();
    for id in 1..=3 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
        CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToScratchpad, u64::from(id))
            .unwrap();
    }
    // Pop all 3 so unnamed_shown = [1, 2, 3] and unnamed_stash = [].
    for step in 0..3 {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::FocusWindow {
                window: WindowId(100),
            },
            10 + step * 2,
        )
        .unwrap();
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::ToggleScratchpad { slot: None },
            11 + step * 2,
        )
        .unwrap();
    }
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        20,
    )
    .unwrap();
    let mut forward = Vec::new();
    for step in 0..3 {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::CycleScratchpad { reverse: false },
            21 + step,
        )
        .unwrap();
        forward.push(model.focused_window().unwrap());
    }
    assert_eq!(forward, vec![WindowId(2), WindowId(3), WindowId(1)]);

    let mut backward = Vec::new();
    for step in 0..3 {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::CycleScratchpad { reverse: true },
            30 + step,
        )
        .unwrap();
        backward.push(model.focused_window().unwrap());
    }
    assert_eq!(backward, vec![WindowId(3), WindowId(2), WindowId(1)]);

    // 2. Normal Deck with >= 3 tiles enables has_any_stack() when deck_tabs is true (and disables
    //    it when deck_tabs is false). Special Deck with >= 3 tiles also enables has_any_stack(),
    //    reports stack_bar_height() > 0, and reserves that tab height in placement geometry.
    let cfg_deck = MotionConfig::from_toml_str(
        r#"
        [layout]
        deck_tabs = true

        [scratchpad]
        special_mode = "deck"
        "#,
    )
    .unwrap();
    let mut deck_model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    deck_model.follow_config(None, &cfg_deck, true);
    for id in 1..=3 {
        deck_model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    deck_model
        .set_workspace_layout_mode(0, 1, LayoutMode::Deck)
        .unwrap();
    assert!(
        deck_model.has_any_stack(),
        "normal Deck with 3 tiles and deck_tabs=true must report has_any_stack()"
    );
    let cfg_no_tabs = MotionConfig::from_toml_str(
        r#"
        [layout]
        deck_tabs = false
        "#,
    )
    .unwrap();
    deck_model.follow_config(None, &cfg_no_tabs, true);
    assert!(!deck_model.has_any_stack());

    // Special Deck tabs & placement reservation (while normal workspace has only 1 tile).
    let mut sp_deck = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    sp_deck.follow_config(None, &cfg_deck, true);
    sp_deck
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    for id in 2..=4 {
        sp_deck
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
        CommandDispatcher::dispatch(
            &mut sp_deck,
            ManagerCommand::MoveToSpecialWorkspace,
            u64::from(id),
        )
        .unwrap();
    }
    assert!(!sp_deck.has_any_stack(), "closed special Deck needs no bar");
    CommandDispatcher::dispatch(&mut sp_deck, ManagerCommand::ToggleSpecialWorkspace, 10).unwrap();
    assert!(
        sp_deck.has_any_stack(),
        "open special Deck with 3 tiles must report has_any_stack()"
    );
    let bar_h = sp_deck.stack_bar_height(WindowId(4));
    assert!(
        bar_h > 0,
        "special Deck active card must report positive stack_bar_height, got {bar_h}"
    );
    let placements = visible(&sp_deck);
    let master_rect = placements
        .iter()
        .find(|p| p.window == WindowId(2))
        .unwrap()
        .rect;
    let card_rect = placements
        .iter()
        .find(|p| p.window == WindowId(4))
        .unwrap()
        .rect;
    assert_eq!(
        card_rect.y - master_rect.y,
        bar_h,
        "special Deck card placement must reserve stack_bar_height above the card"
    );

    // 3. Normal fullscreen keeps existing pinned floats visible while hiding unpinned floats;
    //    pinned named scratchpad is exempt from auto_hide_on_focus_loss.
    let cfg_sp = MotionConfig::from_toml_str(
        r#"
        [[scratchpads]]
        name = "notes"
        process_equals = "notepad"
        auto_hide_on_focus_loss = true
        "#,
    )
    .unwrap();
    let mut fs_model = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    fs_model.follow_config(None, &cfg_sp, true);
    fs_model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    fs_model
        .open_window(
            WindowId(2),
            Some(fp(2)),
            Some(0),
            Some(1),
            Some(Rect::new(50, 50, 300, 200)),
        )
        .unwrap();
    fs_model
        .open_window(
            WindowId(3),
            Some(fp(3)),
            Some(0),
            Some(1),
            Some(Rect::new(100, 100, 320, 220)),
        )
        .unwrap();
    CommandDispatcher::dispatch(
        &mut fs_model,
        ManagerCommand::BindScratchpad {
            slot: 0,
            window: WindowId(3),
            show: true,
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut fs_model, ManagerCommand::TogglePin, 2).unwrap();
    assert!(fs_model.is_pinned(WindowId(3)));
    CommandDispatcher::dispatch(
        &mut fs_model,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        3,
    )
    .unwrap();
    assert!(
        !fs_model.is_stashed_scratchpad(WindowId(3)),
        "pinned named scratchpad must not auto-hide on focus loss"
    );
    CommandDispatcher::dispatch(&mut fs_model, ManagerCommand::ToggleFullscreen, 4).unwrap();
    let vis_ids: Vec<WindowId> = visible(&fs_model).into_iter().map(|p| p.window).collect();
    assert!(vis_ids.contains(&WindowId(1)));
    assert!(
        vis_ids.contains(&WindowId(3)),
        "existing pinned float must remain visible above fullscreen"
    );
    assert!(
        !vis_ids.contains(&WindowId(2)),
        "unpinned float must stay hidden behind fullscreen"
    );

    // 4. Special-workspace fullscreen interactions: ToggleFloating on fullscreen exits fullscreen,
    //    ToggleFloating on float above special fullscreen leaves special fullscreen, FocusWindow on
    //    hidden tiled member leaves special fullscreen, MoveToSpecialWorkspace into fullscreen
    //    container leaves destination fullscreen, and MoveDirection/SwapDirection act on special
    //    workspace without mutating normal scrolling workspace underneath.
    let cfg_scroll = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "niri"

        [scratchpad]
        special_mode = "equal_columns"
        "#,
    )
    .unwrap();
    let mut sp = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    sp.follow_config(None, &cfg_scroll, true);
    // Two normal scrolling windows: 1, 2.
    sp.open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    sp.open_window(WindowId(2), Some(fp(2)), Some(0), Some(1), None)
        .unwrap();
    let normal_before: Vec<(WindowId, Rect)> = visible(&sp)
        .into_iter()
        .map(|p| (p.window, p.rect))
        .collect();

    // Two tiled special windows (10, 11) + one floating special window (12).
    sp.open_window(WindowId(10), Some(fp(10)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::MoveToSpecialWorkspace, 1).unwrap();
    sp.open_window(WindowId(11), Some(fp(11)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::MoveToSpecialWorkspace, 2).unwrap();
    sp.open_window(
        WindowId(12),
        Some(fp(12)),
        Some(0),
        Some(1),
        Some(Rect::new(100, 100, 300, 200)),
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::MoveToSpecialWorkspace, 3).unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleSpecialWorkspace, 4).unwrap();

    // MoveDirection / SwapDirection while focused on special tile 10 swaps 10 & 11 inside special
    // without touching the normal scrolling workspace [1, 2] underneath.
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(10),
        },
        5,
    )
    .unwrap();
    let x10_before = visible(&sp)
        .into_iter()
        .find(|p| p.window == WindowId(10))
        .unwrap()
        .rect
        .x;
    let x11_before = visible(&sp)
        .into_iter()
        .find(|p| p.window == WindowId(11))
        .unwrap()
        .rect
        .x;
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::SwapDirection {
            direction: Direction::Right,
        },
        6,
    )
    .unwrap();
    let x10_after = visible(&sp)
        .into_iter()
        .find(|p| p.window == WindowId(10))
        .unwrap()
        .rect
        .x;
    let x11_after = visible(&sp)
        .into_iter()
        .find(|p| p.window == WindowId(11))
        .unwrap()
        .rect
        .x;
    assert_eq!((x10_after, x11_after), (x11_before, x10_before));

    // Fullscreen special tile 10, then ToggleFloating on it -> exits fullscreen into floating.
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFullscreen, 7).unwrap();
    assert!(matches!(
        sp.window(WindowId(10)).unwrap().mode,
        WindowMode::Fullscreen { .. }
    ));
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFloating, 8).unwrap();
    assert!(matches!(
        sp.window(WindowId(10)).unwrap().mode,
        WindowMode::Floating { .. }
    ));
    // Return 10 to tiling and fullscreen it again.
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFloating, 9).unwrap();
    assert_eq!(sp.window(WindowId(10)).unwrap().mode, WindowMode::Tiling);

    // Minimize float 12, fullscreen 10, restore 12 (above special fullscreen), then ToggleFloating
    // on 12 -> must leave 10's special fullscreen so 12 is visible in tiling!
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::MinimizeWindow {
            window: WindowId(12),
        },
        10,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(10),
        },
        11,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFullscreen, 12).unwrap();
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(12),
        },
        13,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFloating, 14).unwrap();
    assert_eq!(sp.window(WindowId(10)).unwrap().mode, WindowMode::Tiling);
    assert_eq!(sp.window(WindowId(12)).unwrap().mode, WindowMode::Tiling);
    assert!(visible(&sp).iter().any(|p| p.window == WindowId(12)));

    // Fullscreen 10 again, then FocusWindow on hidden tiled member 11 -> leaves special fullscreen!
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(10),
        },
        15,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFullscreen, 16).unwrap();
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(11),
        },
        17,
    )
    .unwrap();
    assert_eq!(sp.window(WindowId(10)).unwrap().mode, WindowMode::Tiling);
    assert!(visible(&sp).iter().any(|p| p.window == WindowId(11)));

    // Fullscreen 10 inside special, focus normal tile 2, MoveToSpecialWorkspace -> leaves special
    // fullscreen and keeps moved tile 2 visible.
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(10),
        },
        18,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFullscreen, 19).unwrap();
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        20,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::MoveToSpecialWorkspace, 21).unwrap();
    assert_eq!(sp.window(WindowId(10)).unwrap().mode, WindowMode::Tiling);
    assert!(sp.is_in_special_workspace(WindowId(2)));
    assert!(visible(&sp).iter().any(|p| p.window == WindowId(2)));

    // Fullscreen normal tile 1, then move tile 2 back out of special -> leaves normal fullscreen
    // so moved tile 2 is visible on the normal workspace.
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        22,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleFullscreen, 23).unwrap();
    assert!(matches!(
        sp.window(WindowId(1)).unwrap().mode,
        WindowMode::Fullscreen { .. }
    ));
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        24,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::MoveToSpecialWorkspace, 25).unwrap();
    assert_eq!(sp.window(WindowId(1)).unwrap().mode, WindowMode::Tiling);
    assert!(!sp.is_in_special_workspace(WindowId(2)));
    assert!(visible(&sp).iter().any(|p| p.window == WindowId(2)));

    // Close special overlay -> normal scrolling workspace still has [1, 2] in original order.
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::ToggleSpecialWorkspace, 26).unwrap();
    let normal_after: Vec<WindowId> = visible(&sp).into_iter().map(|p| p.window).collect();
    assert_eq!(
        normal_after,
        normal_before.iter().map(|(id, _)| *id).collect::<Vec<_>>()
    );
}

#[test]
fn phase1_round3_pin_stash_and_special_guards() {
    // 1. Cross-monitor send (follow=false) of an active floating pin lands on the destination
    //    monitor's active workspace instead of an inactive workspace that collapse_trailing_empty
    //    would truncate.
    let cfg_nonpersistent = MotionConfig::from_toml_str(
        r#"
        [layout]
        persistent_empty_workspaces = false
        local_workspaces_per_monitor = 1
        "#,
    )
    .unwrap();
    let mut m = WorkspaceModel::new(
        vec![monitor("m0", 0, 1200, 800), monitor("m1", 1200, 1200, 800)],
        0,
    )
    .unwrap();
    m.follow_config(None, &cfg_nonpersistent, true);
    m.open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    m.open_window(WindowId(2), Some(fp(2)), Some(1), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut m,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut m, ManagerCommand::TogglePin, 2).unwrap();
    assert!(m.is_pinned(WindowId(1)));
    CommandDispatcher::dispatch(
        &mut m,
        ManagerCommand::SendToWorkspace {
            monitor: Some(1),
            workspace: 2,
        },
        3,
    )
    .unwrap();
    assert_eq!(m.window(WindowId(1)).unwrap().monitor, 1);
    assert_eq!(m.window(WindowId(1)).unwrap().workspace, 1);
    assert!(visible(&m).iter().any(|p| p.window == WindowId(1)));
    CommandDispatcher::dispatch(
        &mut m,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        4,
    )
    .unwrap();
    assert_eq!(m.focused_window(), Some(WindowId(1)));

    // Saved-pinned fullscreen (and minimized) windows are NOT active floating pins, so a
    // non-following cross-monitor send must honor the requested destination workspace (2).
    m.open_window(WindowId(3), Some(fp(3)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut m,
        ManagerCommand::FocusWindow {
            window: WindowId(3),
        },
        5,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut m, ManagerCommand::TogglePin, 6).unwrap();
    CommandDispatcher::dispatch(&mut m, ManagerCommand::ToggleFullscreen, 7).unwrap();
    assert!(!m.is_pinned(WindowId(3)));
    assert!(m.has_pinned_state(WindowId(3)));
    CommandDispatcher::dispatch(
        &mut m,
        ManagerCommand::SendToWorkspace {
            monitor: Some(1),
            workspace: 2,
        },
        8,
    )
    .unwrap();
    assert_eq!(m.window(WindowId(3)).unwrap().monitor, 1);
    assert_eq!(
        m.window(WindowId(3)).unwrap().workspace,
        2,
        "saved-pinned fullscreen send must land on requested workspace 2, not active workspace 1"
    );
    assert!(matches!(
        m.window(WindowId(3)).unwrap().mode,
        WindowMode::Fullscreen {
            previous_was_floating: true,
            ..
        }
    ));
    CommandDispatcher::dispatch(
        &mut m,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: 2,
        },
        9,
    )
    .unwrap();
    assert!(visible(&m).iter().any(|p| p.window == WindowId(3)));

    // 2. Stashing the sole window on workspace 3 in Niri and switching to workspace 1 (shrinking
    //    the workspace list) must not panic in stack_members / tab_members / stack_bar_height.
    let cfg_niri = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "niri"
        "#,
    )
    .unwrap();
    let mut niri = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    niri.follow_config(None, &cfg_niri, true);
    niri.open_window(WindowId(10), Some(fp(10)), Some(0), Some(1), None)
        .unwrap();
    niri.open_window(WindowId(11), Some(fp(11)), Some(0), Some(2), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut niri,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 3,
        },
        1,
    )
    .unwrap();
    niri.open_window(WindowId(12), Some(fp(12)), Some(0), Some(3), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut niri, ManagerCommand::MoveToScratchpad, 2).unwrap();
    CommandDispatcher::dispatch(
        &mut niri,
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        3,
    )
    .unwrap();
    assert!(niri.stack_members(WindowId(12)).is_none());
    assert!(niri.tab_members(WindowId(12)).is_empty());
    assert_eq!(niri.stack_bar_height(WindowId(12)), 0);

    // 3. Move batching (MoveToSlot / linear_slot) is disabled while special focus is active so
    //    queued moves cannot mutate the normal workspace underneath.
    let mut batch_m = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    for id in 1..=3 {
        batch_m
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    let before_order: Vec<WindowId> = visible(&batch_m).into_iter().map(|p| p.window).collect();
    batch_m
        .open_window(WindowId(10), Some(fp(10)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut batch_m, ManagerCommand::MoveToSpecialWorkspace, 1).unwrap();
    CommandDispatcher::dispatch(&mut batch_m, ManagerCommand::ToggleSpecialWorkspace, 2).unwrap();
    CommandDispatcher::dispatch(&mut batch_m, ManagerCommand::MoveToSlot { slot: 2 }, 3).unwrap();
    CommandDispatcher::dispatch(&mut batch_m, ManagerCommand::ToggleSpecialWorkspace, 4).unwrap();
    let after_order: Vec<WindowId> = visible(&batch_m).into_iter().map(|p| p.window).collect();
    assert_eq!(after_order, before_order);

    // 4. Named scratchpad bind & toggle must not flip a minimized window to Floating without a
    //    native restore.
    let cfg_named = MotionConfig::from_toml_str(
        r#"
        [[scratchpads]]
        name = "music"
        process_equals = "spotify"
        "#,
    )
    .unwrap();
    let mut nm = WorkspaceModel::new(vec![monitor("m0", 0, 1200, 800)], 0).unwrap();
    nm.follow_config(None, &cfg_named, true);
    nm.open_window(WindowId(20), Some(fp(20)), Some(0), Some(1), None)
        .unwrap();
    nm.open_window(WindowId(21), Some(fp(21)), Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut nm,
        ManagerCommand::MinimizeWindow {
            window: WindowId(20),
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut nm,
        ManagerCommand::BindScratchpad {
            slot: 0,
            window: WindowId(20),
            show: true,
        },
        2,
    )
    .unwrap();
    assert!(matches!(
        nm.window(WindowId(20)).unwrap().mode,
        WindowMode::Minimized { .. }
    ));
    assert_eq!(nm.scratchpad_window(0), None);

    CommandDispatcher::dispatch(
        &mut nm,
        ManagerCommand::BindScratchpad {
            slot: 0,
            window: WindowId(21),
            show: true,
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut nm,
        ManagerCommand::MinimizeWindow {
            window: WindowId(21),
        },
        4,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut nm,
        ManagerCommand::ToggleScratchpad { slot: Some(0) },
        5,
    )
    .unwrap();
    assert!(matches!(
        nm.window(WindowId(21)).unwrap().mode,
        WindowMode::Minimized { .. }
    ));
}

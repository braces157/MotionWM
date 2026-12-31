use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::compat_ws::{CompatCommand, parse_compat_command};
use motionwm::config::{MotionConfig, SwitcherScope};
use motionwm::input::labels::{
    JumpSession, JumpStep, JumpTargetInput, assign_labels, collect_jump_targets,
};
use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, StartMask, SwitcherHold, vk};
use motionwm::layout::{Direction, MonitorSpec, Rect, WindowId};
use motionwm::model::{ColumnChange, HandleFingerprint, LayoutMode, WindowMode, WorkspaceModel};
use motionwm::switcher::{SwitcherHit, SwitcherLayout, SwitcherModel};

fn monitor(id: &str, x: i32, width: i32, height: i32, dpi: u32) -> MonitorSpec {
    MonitorSpec {
        id: id.into(),
        monitor_rect: Rect::new(x, 0, width, height),
        work_rect: Rect::new(x, 0, width, height - 40),
        dpi,
        inner_gap_logical_px: 12,
        outer_gap_logical_px: 8,
        initial_workspace: 1,
    }
}

fn fp(id: u32) -> HandleFingerprint {
    HandleFingerprint {
        hwnd: (0x3000 + id) as isize,
        pid: 7000 + id,
    }
}

fn down(k: u16) -> KeyEvent {
    KeyEvent {
        vk: k,
        is_key_down: true,
    }
}

fn up(k: u16) -> KeyEvent {
    KeyEvent {
        vk: k,
        is_key_down: false,
    }
}

#[test]
fn phase2_config_and_compat_commands_parse_and_validate() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [input]
        jump_labels = "ASDFJKL"
        overview_jump_labels = false
        jump_active_monitor_only = true

        [switcher]
        scope = "grouped"
        replace_alt_tab = true
        show_minimized = false
        show_thumbnails = true
        max_visible_cards = 9
        "#,
    )
    .unwrap();
    assert_eq!(cfg.input.normalized_jump_labels(), "asdfjkl");
    assert!(!cfg.input.overview_jump_labels);
    assert!(cfg.input.jump_active_monitor_only);
    assert_eq!(cfg.switcher.scope, SwitcherScope::Grouped);
    assert!(cfg.switcher.replace_alt_tab);
    assert!(!cfg.switcher.show_minimized);
    assert_eq!(cfg.switcher.max_visible_cards, 9);

    // Invalid jump_labels (too short, duplicate chars, non-alphanumeric) rejected.
    assert!(MotionConfig::from_toml_str("[input]\njump_labels = \"a\"").is_err());
    assert!(MotionConfig::from_toml_str("[input]\njump_labels = \"asda\"").is_err());
    assert!(MotionConfig::from_toml_str("[input]\njump_labels = \"asd!\"").is_err());
    // Out-of-range max_visible_cards rejected.
    assert!(MotionConfig::from_toml_str("[switcher]\nmax_visible_cards = 2").is_err());
    assert!(MotionConfig::from_toml_str("[switcher]\nmax_visible_cards = 13").is_err());

    // Compat commands parse all Phase 2 verbs and flag orders.
    assert_eq!(
        parse_compat_command(&["jump-window"]),
        Some(CompatCommand::JumpWindow)
    );
    assert_eq!(
        parse_compat_command(&["switcher"]),
        Some(CompatCommand::Switcher {
            reverse: false,
            scope: None
        })
    );
    assert_eq!(
        parse_compat_command(&["switcher", "--next"]),
        Some(CompatCommand::Switcher {
            reverse: false,
            scope: None
        })
    );
    assert_eq!(
        parse_compat_command(&["switcher", "--previous"]),
        Some(CompatCommand::Switcher {
            reverse: true,
            scope: None
        })
    );
    assert_eq!(
        parse_compat_command(&["switcher", "--prev", "--scope", "workspace"]),
        Some(CompatCommand::Switcher {
            reverse: true,
            scope: Some(SwitcherScope::Workspace)
        })
    );
    assert_eq!(
        parse_compat_command(&["switcher", "--scope", "grouped", "--next"]),
        Some(CompatCommand::Switcher {
            reverse: false,
            scope: Some(SwitcherScope::Grouped)
        })
    );
    assert_eq!(
        parse_compat_command(&["switcher", "--scope", "invalid"]),
        None
    );
}

#[test]
fn jump_labels_allocate_prefix_free_codes_and_update_overview_rects() {
    for count in [1, 4, 10, 19, 20, 35, 50] {
        let labels = assign_labels("asdfghjklqwertyuiop", count);
        assert_eq!(labels.len(), count);
        for (i, a) in labels.iter().enumerate() {
            for (j, b) in labels.iter().enumerate() {
                if i != j {
                    assert!(!b.starts_with(a.as_str()), "prefix collision: {a} vs {b}");
                }
            }
        }
    }

    let mut session = JumpSession::new(
        "asdf",
        vec![
            JumpTargetInput {
                window: WindowId(10),
                monitor: 0,
                monitor_origin: (0, 0),
                workspace: 1,
                rect: Rect::new(0, 0, 500, 400),
            },
            JumpTargetInput {
                window: WindowId(11),
                monitor: 0,
                monitor_origin: (0, 0),
                workspace: 1,
                rect: Rect::new(500, 0, 500, 400),
            },
            JumpTargetInput {
                window: WindowId(12),
                monitor: 0,
                monitor_origin: (0, 0),
                workspace: 1,
                rect: Rect::new(0, 400, 500, 400),
            },
            JumpTargetInput {
                window: WindowId(13),
                monitor: 0,
                monitor_origin: (0, 0),
                workspace: 1,
                rect: Rect::new(500, 400, 500, 400),
            },
            JumpTargetInput {
                window: WindowId(14),
                monitor: 1,
                monitor_origin: (1920, 0),
                workspace: 1,
                rect: Rect::new(1920, 0, 600, 500),
            },
        ],
        true,
    );
    assert!(session.from_overview());
    assert_eq!(session.feed_char('f'), JumpStep::Narrowed);
    // Live Overview zoom updates rectangles in-place without dropping prefix or labels.
    assert!(session.update_rects(&[
        (WindowId(10), 0, Rect::new(10, 10, 250, 200)),
        (WindowId(11), 0, Rect::new(260, 10, 250, 200)),
        (WindowId(12), 0, Rect::new(10, 210, 250, 200)),
        (WindowId(13), 0, Rect::new(260, 210, 250, 200)),
        (WindowId(14), 1, Rect::new(1930, 10, 300, 250)),
    ]));
    assert_eq!(session.prefix(), "f");
    assert_eq!(session.feed_char('s'), JumpStep::Matched(WindowId(14)));
}

#[test]
fn hotkey_router_handles_jump_mode_overview_labels_and_hold_release_switcher() {
    let mut router = HotkeyRouter::default();

    // 1. Default Alt+J triggers JumpWindow.
    assert_eq!(router.on_key(down(vk::LALT)), InputAction::PassThrough);
    assert_eq!(router.on_key(down(vk::KEY_J)), InputAction::JumpWindow);
    assert_eq!(router.on_key(up(vk::KEY_J)), InputAction::Consume);
    assert_eq!(router.on_key(up(vk::LALT)), InputAction::PassThrough);

    // 2. Desktop Jump Mode captures alphanumerics, Backspace, and Escape.
    router.set_jump_mode(true);
    assert_eq!(router.on_key(down(vk::KEY_F)), InputAction::JumpKey('f'));
    assert_eq!(router.on_key(up(vk::KEY_F)), InputAction::Consume);
    assert_eq!(router.on_key(down(0x08)), InputAction::JumpBackspace);
    assert_eq!(router.on_key(up(0x08)), InputAction::Consume);
    assert_eq!(router.on_key(down(vk::KEY_1)), InputAction::JumpKey('1'));
    assert_eq!(router.on_key(up(vk::KEY_1)), InputAction::Consume);
    assert_eq!(router.on_key(down(vk::ESCAPE)), InputAction::CancelJump);
    assert!(!router.in_jump_mode());
    assert_eq!(router.on_key(up(vk::ESCAPE)), InputAction::Consume);

    // 3. Overview Jump Mode emits JumpKey for letters while preserving arrow navigation & Escape.
    router.set_in_overview(true);
    router.set_overview_jump_labels(true);
    assert_eq!(router.on_key(down(0x41)), InputAction::JumpKey('a'));
    assert_eq!(router.on_key(up(0x41)), InputAction::Consume);
    assert_eq!(router.on_key(down(0x08)), InputAction::JumpBackspace);
    assert_eq!(router.on_key(up(0x08)), InputAction::Consume);
    assert_eq!(
        router.on_key(down(vk::RIGHT)),
        InputAction::Command(ManagerCommand::FocusDirection {
            direction: Direction::Right
        })
    );
    assert_eq!(router.on_key(up(vk::RIGHT)), InputAction::Consume);
    assert_eq!(router.on_key(down(vk::ESCAPE)), InputAction::LeaveOverview);
    assert!(!router.in_overview());
    assert_eq!(router.on_key(up(vk::ESCAPE)), InputAction::Consume);

    // 4. Live App Switcher hold-and-release via Alt+W: stepping, instance cycling, and
    //    committing cleanly on Alt release WITHOUT swallowing physical LAlt key-up.
    let (d_alt, i_alt) = router.route_input(down(vk::LALT));
    assert!(!d_alt.consume(false) && i_alt.is_none());
    let (d_w, i_w) = router.route_input(down(vk::KEY_W));
    assert!(d_w.consume(false));
    assert_eq!(
        i_w.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherStep {
            reverse: false,
            scope: None
        }]
    );
    assert_eq!(router.switcher_hold(), Some(SwitcherHold::Alt));
    let _ = router.route_input(up(vk::KEY_W));

    // Tap Backtick (`) to cycle grouped instance while holding Alt.
    let (_, i_inst) = router.route_input(down(vk::OEM_3));
    assert_eq!(
        i_inst.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherInstance { reverse: false }]
    );
    let _ = router.route_input(up(vk::OEM_3));

    // Release Alt: physical key-up MUST pass through (consume == false) AND emit SwitcherCommit!
    let (d_rel, i_rel) = router.route_input(up(vk::LALT));
    assert!(
        !d_rel.consume(false),
        "releasing Alt must pass physical Alt key-up to Windows so Alt never sticks"
    );
    assert_eq!(
        i_rel.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherCommit]
    );
    assert_eq!(router.switcher_hold(), None);

    // 5. Opt-in replace_alt_tab captures Alt+Tab / Alt+Shift+Tab and Escape cancels.
    let cfg_tab = MotionConfig::from_toml_str(
        r#"
        [switcher]
        replace_alt_tab = true
        [bindings]
        "Win+Tab" = "switcher --next --scope workspace"
        "#,
    )
    .unwrap();
    router.configure(&cfg_tab).unwrap();
    let _ = router.route_input(down(vk::LALT));
    let (d_tab, i_tab) = router.route_input(down(vk::TAB));
    assert!(d_tab.consume(false));
    assert_eq!(
        i_tab.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherStep {
            reverse: false,
            scope: None
        }]
    );
    let _ = router.route_input(up(vk::TAB));
    let (_, i_esc) = router.route_input(down(vk::ESCAPE));
    assert_eq!(
        i_esc.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherCancel]
    );
    assert_eq!(router.switcher_hold(), None);
    let _ = router.route_input(up(vk::ESCAPE));
    // Releasing Alt after Escape cancel must NOT emit SwitcherCommit.
    let (d_after_esc, i_after_esc) = router.route_input(up(vk::LALT));
    assert!(!d_after_esc.consume(false) && i_after_esc.is_none());

    // 6. Custom Win+Tab binding holds on Win, masks Start on release, and emits SwitcherCommit.
    let _ = router.route_input(down(vk::LWIN));
    let (d_wtab, i_wtab) = router.route_input(down(vk::TAB));
    assert_eq!(d_wtab.mask, StartMask::Chord);
    assert_eq!(
        i_wtab.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherStep {
            reverse: false,
            scope: Some(SwitcherScope::Workspace)
        }]
    );
    assert_eq!(router.switcher_hold(), Some(SwitcherHold::Win));
    let _ = router.route_input(up(vk::TAB));
    let (d_wrel, i_wrel) = router.route_input(up(vk::LWIN));
    assert_eq!(d_wrel.mask, StartMask::Release);
    assert_eq!(
        i_wrel.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherCommit]
    );
    assert_eq!(router.switcher_hold(), None);
}

#[test]
fn switcher_excludes_stashed_and_closed_special_and_scales_cleanly_at_high_dpi() {
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 2560, 1440, 144)], 0).unwrap();
    for id in 1..=5 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    // Stash window 2, move window 3 to closed special workspace, minimize window 4.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToScratchpad, 2).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(3),
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToSpecialWorkspace, 4).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MinimizeWindow {
            window: WindowId(4),
        },
        5,
    )
    .unwrap();

    let meta = |id: WindowId| {
        Some((
            0x3000 + id.0 as isize,
            format!("app{}", id.0),
            format!("Win {}", id.0),
        ))
    };

    // With show_minimized = true: includes 1, 4, 5; excludes stashed 2 and closed special 3.
    let sw_with_min = SwitcherModel::build(&model, SwitcherScope::All, true, 7, meta);
    let ids: Vec<WindowId> = sw_with_min
        .groups
        .iter()
        .map(|g| g.current().window)
        .collect();
    assert!(!ids.contains(&WindowId(2)));
    assert!(!ids.contains(&WindowId(3)));
    assert!(ids.contains(&WindowId(4)));
    assert_eq!(ids.len(), 3);

    // With show_minimized = false: excludes minimized 4 as well.
    let sw_no_min = SwitcherModel::build(&model, SwitcherScope::All, false, 7, meta);
    let ids_no_min: Vec<WindowId> = sw_no_min
        .groups
        .iter()
        .map(|g| g.current().window)
        .collect();
    assert!(!ids_no_min.contains(&WindowId(4)));
    assert_eq!(ids_no_min.len(), 2);

    // Open special workspace -> window 3 becomes eligible!
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 6).unwrap();
    let sw_open_sp = SwitcherModel::build(&model, SwitcherScope::All, true, 7, meta);
    let ids_open_sp: Vec<WindowId> = sw_open_sp
        .groups
        .iter()
        .map(|g| g.current().window)
        .collect();
    assert!(ids_open_sp.contains(&WindowId(3)));
    assert_eq!(
        sw_open_sp
            .groups
            .iter()
            .find(|g| g.current().window == WindowId(3))
            .unwrap()
            .current()
            .badge_text(),
        "SP"
    );

    // High-DPI layout stays centered inside work_rect and hit-tests every card cleanly.
    let work = Rect::new(0, 0, 2560, 1400);
    let layout = SwitcherLayout::compute(work, 144, &sw_open_sp, true);
    assert!(layout.panel.left() >= work.left() && layout.panel.right() <= work.right());
    assert!(layout.panel.top() >= work.top() && layout.panel.bottom() <= work.bottom());
    assert_eq!(layout.cards.len(), sw_open_sp.len());
    for (idx, card) in layout.cards.iter().enumerate() {
        let pt = (
            layout.panel.x + card.outer.x + card.outer.width / 2,
            layout.panel.y + card.outer.y + card.outer.height / 2,
        );
        assert_eq!(layout.hit_test(pt), SwitcherHit::Card(idx));
    }
    assert!(matches!(
        model.window(WindowId(4)).unwrap().mode,
        WindowMode::Minimized { .. }
    ));
}

#[test]
fn desktop_jump_includes_cut_off_scrolling_strip_columns_clipped_to_work_area() {
    // Wide left vertical bar (60px) triggers `clips_edge(Left)` -> hanging left column becomes
    // `Part::Picture` in Scrolling/Niri mode instead of `Part::Window`.
    let spec = MonitorSpec {
        id: "m0".into(),
        monitor_rect: Rect::new(0, 0, 1920, 1080),
        work_rect: Rect::new(60, 0, 1860, 1080),
        dpi: 96,
        inner_gap_logical_px: 12,
        outer_gap_logical_px: 8,
        initial_workspace: 1,
    };
    let mut model = WorkspaceModel::new(vec![spec.clone()], 0).unwrap();
    model
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    model
        .open_window(WindowId(1), Some(fp(1)), Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), Some(fp(2)), Some(0), Some(1), None)
        .unwrap();
    // Make the focused right column wider (2/3) so column 1 hangs past the left bar edge.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::Column(ColumnChange::NextWidth),
        1,
    )
    .unwrap();

    let strips = model.strips();
    assert!(
        strips.is_picture(WindowId(1)),
        "left column should be classified as a cut-off Part::Picture behind the wide left bar"
    );

    let targets = collect_jump_targets(&model, false);
    assert_eq!(
        targets.len(),
        2,
        "both visible columns must get jump badges"
    );
    let left_target = targets.iter().find(|t| t.window == WindowId(1)).unwrap();
    assert!(
        left_target.rect.left() >= spec.work_rect.left(),
        "cut-off badge rect must be clipped inside the visible work area"
    );
    let session = JumpSession::new("asdf", targets, false);
    let labels: Vec<(WindowId, &str)> = session
        .targets()
        .iter()
        .map(|t| (t.window, t.label.as_str()))
        .collect();
    assert_eq!(labels, vec![(WindowId(1), "a"), (WindowId(2), "s")]);
}

#[test]
fn switcher_preserves_window_aspect_ratios_and_wraps_balanced_multi_row_grid() {
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080, 96)], 0).unwrap();
    for id in 1..=6 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    let meta = |id: WindowId| {
        Some((
            0x3000 + id.0 as isize,
            format!("app{}", id.0),
            format!("Window {}", id.0),
        ))
    };
    let mut sw = SwitcherModel::build(&model, SwitcherScope::All, true, 8, meta);
    sw.set_window_sizes(|hwnd| match hwnd - 0x3000 {
        1 => Some((1600, 900)),
        2 => Some((800, 1000)),
        _ => Some((1280, 800)),
    });

    let work = Rect::new(0, 0, 1920, 1040);
    let layout = SwitcherLayout::compute(work, 96, &sw, true);
    assert_eq!(layout.cards.len(), 6);

    let c_wide = layout
        .cards
        .iter()
        .find(|c| sw.groups[c.group_index].current().window == WindowId(1))
        .unwrap();
    let c_tall = layout
        .cards
        .iter()
        .find(|c| sw.groups[c.group_index].current().window == WindowId(2))
        .unwrap();
    assert_eq!(c_wide.thumb.height, c_tall.thumb.height);
    assert!(
        c_wide.thumb.width > c_tall.thumb.width + 60,
        "wide window thumbnail should stay wider than tall split window"
    );

    let distinct_rows: std::collections::BTreeSet<i32> =
        layout.cards.iter().map(|c| c.outer.y).collect();
    assert_eq!(
        distinct_rows.len(),
        2,
        "6 large cards should wrap into 2 balanced rows"
    );
    for &row_y in &distinct_rows {
        assert_eq!(
            layout.cards.iter().filter(|c| c.outer.y == row_y).count(),
            3
        );
    }
    assert!(layout.panel.left() >= work.left() && layout.panel.right() <= work.right());
    assert!(layout.panel.top() >= work.top() && layout.panel.bottom() <= work.bottom());

    // Minimized windows always sort after active open windows so quick Alt-Tab toggles stay logical.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        10,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MinimizeWindow {
            window: WindowId(2),
        },
        11,
    )
    .unwrap();
    let sw_min = SwitcherModel::build(&model, SwitcherScope::All, true, 8, meta);
    assert_eq!(
        sw_min.groups.last().unwrap().current().window,
        WindowId(2),
        "minimized window should be ordered after all active open windows"
    );

    // 4 and 5 windows stay on ONE sleek horizontal row (no awkward 2-row empty wings).
    let sw_five = SwitcherModel::build(&model, SwitcherScope::All, false, 8, meta);
    assert_eq!(sw_five.len(), 5);
    let layout_five = SwitcherLayout::compute(work, 96, &sw_five, true);
    let rows_five: std::collections::BTreeSet<i32> =
        layout_five.cards.iter().map(|c| c.outer.y).collect();
    assert_eq!(rows_five.len(), 1, "5 windows should stay on one clean row");

    // Mixed wide + portrait 6-window layout minimizes pixel-width imbalance between rows.
    let mut sw_mixed = SwitcherModel::build(&model, SwitcherScope::All, true, 8, meta);
    sw_mixed.set_window_sizes(|hwnd| match hwnd - 0x3000 {
        1 | 3 => Some((1800, 1000)),
        _ => Some((850, 1040)),
    });
    let layout_mixed = SwitcherLayout::compute(work, 96, &sw_mixed, true);
    let mut row_bounds: std::collections::BTreeMap<i32, (i32, i32)> =
        std::collections::BTreeMap::new();
    for card in &layout_mixed.cards {
        row_bounds
            .entry(card.outer.y)
            .and_modify(|(l, r)| {
                *l = (*l).min(card.outer.left());
                *r = (*r).max(card.outer.right());
            })
            .or_insert((card.outer.left(), card.outer.right()));
    }
    let widths: Vec<i32> = row_bounds.values().map(|&(l, r)| r - l).collect();
    let max_rw = *widths.iter().max().unwrap();
    let min_rw = *widths.iter().min().unwrap();
    assert!(
        max_rw - min_rw < 180,
        "pixel-width-balanced rows should not leave huge empty wings: {widths:?}"
    );
}

#[test]
fn review_regressions_input_capture_jump_toggle_manual_overview_and_epoch_guard() {
    // 1. Shortcut sequence containing `switcher --next` establishes hold, stamps epoch, and
    //    commits cleanly on Alt release.
    let cfg = MotionConfig::from_toml_str(
        r#"
        [bindings]
        "Alt+W" = "switcher --next ; mode default"
        "Win+J" = "jump-window ; mode default"
        "#,
    )
    .unwrap();
    let mut router = HotkeyRouter::default();
    router.configure(&cfg).unwrap();

    let _ = router.route_input(down(vk::LALT));
    let (d_seq, i_seq) = router.route_input(down(vk::KEY_W));
    assert!(d_seq.consume(false));
    let seq_input = i_seq.expect("sequence binding must queue switcher actions");
    let epoch1 = seq_input
        .switcher_epoch()
        .expect("switcher sequence must carry a session epoch");
    assert_eq!(router.switcher_hold(), Some(SwitcherHold::Alt));
    let seq_actions: Vec<_> = seq_input.into_actions().collect();
    assert!(matches!(
        seq_actions.first(),
        Some(InputAction::SwitcherStep {
            reverse: false,
            scope: None
        })
    ));
    let _ = router.route_input(up(vk::KEY_W));

    // Repeated press of the sequence chord while switcher is open steps without re-running sequence.
    let (_, i_step2) = router.route_input(down(vk::KEY_W));
    assert_eq!(
        i_step2.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherStep {
            reverse: false,
            scope: None
        }]
    );
    let _ = router.route_input(up(vk::KEY_W));

    // Releasing Alt commits session 1 and stamps epoch 1.
    let (d_up, i_commit1) = router.route_input(up(vk::LALT));
    assert!(!d_up.consume(false));
    let commit1 = i_commit1.expect("releasing Alt must commit sequence-opened switcher");
    assert_eq!(commit1.switcher_epoch(), Some(epoch1));
    assert_eq!(
        commit1.into_actions().collect::<Vec<_>>(),
        vec![InputAction::SwitcherCommit]
    );
    assert_eq!(router.switcher_hold(), None);

    // 2. Stale commit from session 1 must NOT clear the hold of a newer session 2.
    let _ = router.route_input(down(vk::LALT));
    let (_, i_s2) = router.route_input(down(vk::KEY_W));
    let epoch2 = i_s2.unwrap().switcher_epoch().unwrap();
    assert_ne!(epoch1, epoch2);
    assert_eq!(router.switcher_hold(), Some(SwitcherHold::Alt));
    assert!(!router.clear_switcher_active_if(Some(epoch1)));
    assert_eq!(
        router.switcher_hold(),
        Some(SwitcherHold::Alt),
        "stale session 1 clear must preserve session 2 hold"
    );
    assert!(router.clear_switcher_active_if(Some(epoch2)));
    assert_eq!(router.switcher_hold(), None);
    let _ = router.route_input(up(vk::KEY_W));
    let _ = router.route_input(up(vk::LALT));

    // 3. Native Alt+Tab pass-through (`replace_alt_tab = false`) cancels active desktop Jump Mode
    //    via pending action while letting physical Tab pass through.
    router.set_jump_mode(true);
    let _ = router.route_input(down(vk::LALT));
    let (d_tab, i_tab) = router.route_input(down(vk::TAB));
    assert!(!d_tab.consume(false), "native Alt+Tab must pass through");
    assert!(!router.in_jump_mode());
    assert_eq!(
        i_tab.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::CancelJump]
    );
    let _ = router.route_input(up(vk::TAB));
    let _ = router.route_input(up(vk::LALT));

    // 4. Jump toggle shortcut toggles off active desktop Jump Mode while unmodified label keys
    //    and Escape still work normally.
    router.set_jump_mode(true);
    assert_eq!(router.on_key(down(vk::KEY_J)), InputAction::JumpKey('j'));
    assert_eq!(router.on_key(up(vk::KEY_J)), InputAction::Consume);
    // Custom Win+J jump binding toggles off Jump Mode.
    let _ = router.route_input(down(vk::LWIN));
    let (_, i_toggle) = router.route_input(down(vk::KEY_J));
    assert_eq!(
        i_toggle.unwrap().into_actions().collect::<Vec<_>>(),
        vec![InputAction::JumpWindow]
    );
    assert!(!router.in_jump_mode());
    let _ = router.route_input(up(vk::KEY_J));
    let _ = router.route_input(up(vk::LWIN));

    // Default Alt+J toggle also works when not rebound.
    let mut default_router = HotkeyRouter::default();
    default_router.set_jump_mode(true);
    let _ = default_router.route_input(down(vk::LALT));
    assert_eq!(
        default_router.on_key(down(vk::KEY_J)),
        InputAction::JumpWindow
    );
    assert!(!default_router.in_jump_mode());
    let _ = default_router.route_input(up(vk::KEY_J));
    let _ = default_router.route_input(up(vk::LALT));

    // 5. Manual Overview jump session captures labels even when `overview_jump_labels = false`.
    default_router.set_overview_jump_labels(false);
    default_router.set_in_overview(true);
    assert_eq!(default_router.on_key(down(0x41)), InputAction::Consume);
    assert_eq!(default_router.on_key(up(0x41)), InputAction::Consume);
    default_router.set_overview_jump_active(true);
    assert_eq!(default_router.on_key(down(0x41)), InputAction::JumpKey('a'));
    assert_eq!(default_router.on_key(up(0x41)), InputAction::Consume);
    assert_eq!(
        default_router.on_key(down(0x08)),
        InputAction::JumpBackspace
    );
    assert_eq!(default_router.on_key(up(0x08)), InputAction::Consume);
    assert_eq!(
        default_router.on_key(down(vk::ESCAPE)),
        InputAction::LeaveOverview
    );
    assert!(!default_router.overview_jump_active());
}

#[test]
fn review_regressions_switcher_retention_narrow_bounds_tabs_and_high_dpi_fit() {
    // 1. `retain_windows` preserves selected group identity when an earlier group closes, and
    //    reports changes when a grouped instance is removed while group count stays identical.
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080, 96)], 0).unwrap();
    for id in 1..=5 {
        model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    let meta = |id: WindowId| {
        let (proc_name, title) = match id.0 {
            1..=3 => ("code", format!("File {}", id.0)),
            4 => ("firefox", "Docs".into()),
            _ => ("wt", "Shell".into()),
        };
        Some((0x3000 + id.0 as isize, proc_name.into(), title))
    };

    // Flat scope: groups [5, 4, 3, 2, 1] -> select index 1 (window 4), close window 5 -> window 4
    // must remain selected at index 0!
    let mut flat = SwitcherModel::build(&model, SwitcherScope::All, true, 8, meta);
    let target_win = flat.groups[1].current().window;
    let removed_first = flat.groups[0].current().window;
    flat.select_group(1);
    assert!(flat.retain_windows(|id| id != removed_first));
    assert_eq!(flat.selected_entry().unwrap().window, target_win);
    assert_eq!(flat.selected, 0);
    assert!(!flat.retain_windows(|_| true));

    // Grouped scope: "code" has 3 instances [3, 2, 1]. Closing one instance keeps group count
    // unchanged, yet `retain_windows` MUST return true so thumbnails/tabs/count repaint.
    let mut grouped = SwitcherModel::build(&model, SwitcherScope::Grouped, true, 8, meta);
    let code_idx = grouped.groups.iter().position(|g| g.key == "code").unwrap();
    grouped.select_group(code_idx);
    grouped.select_instance(2); // select last instance of "code"
    let kept_inst = grouped.selected_entry().unwrap().window;
    let middle_inst = grouped.groups[code_idx].instances[1].window;
    let groups_before = grouped.len();
    assert!(grouped.retain_windows(|id| id != middle_inst));
    assert_eq!(grouped.len(), groups_before);
    assert_eq!(grouped.selected_entry().unwrap().window, kept_inst);
    assert_eq!(grouped.groups[code_idx].instances.len(), 2);

    // 2. Narrow work area (200px wide at 96 DPI) must NOT panic in thumbnail or compact mode.
    let narrow_work = Rect::new(0, 0, 200, 200);
    for thumbs in [true, false] {
        let layout = SwitcherLayout::compute(narrow_work, 96, &flat, thumbs);
        assert!(layout.panel.width <= narrow_work.width);
        assert!(layout.panel.height <= narrow_work.height);
        for card in &layout.cards {
            assert!(card.outer.left() >= 0 && card.outer.right() <= layout.panel.width);
            assert!(card.outer.top() >= 0 && card.outer.bottom() <= layout.panel.height);
        }
    }

    // 3. Compact mode with 1 grouped app having 6 instances: every tab must stay strictly inside
    //    `panel` and hit-test cleanly at both normal and narrow widths.
    let mut one_app = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080, 96)], 0).unwrap();
    for id in 1..=6 {
        one_app
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    let grouped_six = SwitcherModel::build(&one_app, SwitcherScope::Grouped, true, 8, |id| {
        Some((
            0x4000 + id.0 as isize,
            "code".into(),
            format!("Tab {}", id.0),
        ))
    });
    assert_eq!(grouped_six.len(), 1);
    assert_eq!(grouped_six.groups[0].instances.len(), 6);
    for work in [Rect::new(0, 0, 1920, 1040), Rect::new(0, 0, 300, 300)] {
        let layout = SwitcherLayout::compute(work, 96, &grouped_six, false);
        assert!(!layout.instances.is_empty());
        assert!(layout.panel.width <= work.width);
        assert!(layout.panel.height <= work.height);
        for tab in &layout.instances {
            assert!(
                tab.rect.left() >= 0 && tab.rect.right() <= layout.panel.width,
                "instance tab {tab:?} overflows panel width {} (work={work:?})",
                layout.panel.width
            );
            assert!(
                tab.rect.top() >= 0 && tab.rect.bottom() <= layout.panel.height,
                "instance tab {tab:?} overflows panel height {} (work={work:?})",
                layout.panel.height
            );
            let center = (
                layout.panel.x + tab.rect.x + tab.rect.width / 2,
                layout.panel.y + tab.rect.y + tab.rect.height / 2,
            );
            assert_eq!(
                layout.hit_test(center),
                SwitcherHit::Instance(tab.instance_index)
            );
        }
    }

    // 4. 7 cards on 1280x720 at 192 DPI (unknown window sizes): every selectable card must be
    //    reachable inside `layout.cards` and fit completely inside `panel` in BOTH modes.
    let mut seven_model = WorkspaceModel::new(vec![monitor("m0", 0, 1280, 760, 192)], 0).unwrap();
    for id in 1..=7 {
        seven_model
            .open_window(WindowId(id), Some(fp(id)), Some(0), Some(1), None)
            .unwrap();
    }
    let mut sw_seven = SwitcherModel::build(&seven_model, SwitcherScope::All, true, 8, |id| {
        Some((
            0x5000 + id.0 as isize,
            format!("app{}", id.0),
            format!("Win {}", id.0),
        ))
    });
    let tight_work = Rect::new(0, 0, 1280, 720);
    for thumbs in [true, false] {
        for sel in 0..7 {
            sw_seven.select_group(sel);
            let layout = SwitcherLayout::compute(tight_work, 192, &sw_seven, thumbs);
            assert!(layout.panel.width <= tight_work.width);
            assert!(layout.panel.height <= tight_work.height);
            assert!(
                layout.cards.iter().any(|c| c.group_index == sel),
                "selected card {sel} must be visible in layout (thumbs={thumbs})"
            );
            for card in &layout.cards {
                assert!(
                    card.outer.left() >= 0 && card.outer.right() <= layout.panel.width,
                    "card {:?} overflows width {} (thumbs={thumbs})",
                    card.outer,
                    layout.panel.width
                );
                assert!(
                    card.outer.top() >= 0 && card.outer.bottom() <= layout.panel.height,
                    "card {:?} overflows height {} (thumbs={thumbs})",
                    card.outer,
                    layout.panel.height
                );
            }
        }
    }
}

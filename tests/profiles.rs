use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::config::MotionConfig;
use motionwm::layout::{
    Direction, MonitorSpec, Rect, ResizeAxis, SplitAxis, TilePlacement, WindowId,
};
use motionwm::model::{LayoutMode, ModelError, WorkspaceModel};

fn setup(mode: LayoutMode, count: u32) -> WorkspaceModel {
    setup_with_neighbor(mode, count, Rect::new(-900, 0, 900, 1600))
}

fn setup_with_neighbor(mode: LayoutMode, count: u32, other: Rect) -> WorkspaceModel {
    let monitor = |id: &str, rect: Rect| MonitorSpec {
        id: id.into(),
        monitor_rect: rect,
        work_rect: rect,
        dpi: 96,
        inner_gap_logical_px: 10,
        outer_gap_logical_px: 5,
        initial_workspace: 1,
    };
    let mut model = WorkspaceModel::new(
        vec![
            monitor("neighbor", other),
            monitor("main", Rect::new(0, 0, 1220, 820)),
        ],
        1,
    )
    .unwrap();
    model
        .open_window(WindowId(99), None, Some(0), None, None)
        .unwrap();
    model.set_workspace_layout_mode(1, 1, mode).unwrap();
    for id in 1..=count {
        model
            .open_window(WindowId(id), None, Some(1), None, None)
            .unwrap();
    }
    model
}

fn placements(model: &WorkspaceModel) -> Vec<TilePlacement> {
    let mut out = Vec::new();
    model.collect_visible_placements(&mut out);
    out
}

fn tile(model: &WorkspaceModel, id: u32) -> Rect {
    placements(model)
        .into_iter()
        .find(|p| p.window == WindowId(id))
        .unwrap()
        .rect
}

#[test]
fn layout_names_cycle_and_toggle_in_the_current_workspace() {
    assert_eq!(
        serde_json::from_str::<LayoutMode>(r#""columns""#).unwrap(),
        LayoutMode::EqualColumns
    );
    let mut mode = LayoutMode::EqualColumns;
    for expected in LayoutMode::ALL {
        assert_eq!(mode, expected);
        assert_eq!(serde_json::to_value(mode).unwrap(), mode.as_str());
        assert_eq!(mode.cycle(false).cycle(true), mode);
        mode = mode.cycle(false);
    }
    assert_eq!(mode, LayoutMode::EqualColumns);
    let mut model = setup(LayoutMode::RightMainVerticalStack, 3);
    model.toggle_split_axis();
    assert_eq!(
        model.workspace_layout_mode(1, 1),
        Some(LayoutMode::BottomMainHorizontalStack)
    );
    assert_eq!(
        model.workspace_layout_mode(1, 2),
        Some(LayoutMode::EqualColumns)
    );
    assert_eq!(
        model.workspace_layout_mode(0, 1),
        Some(LayoutMode::EqualColumns)
    );
    model.toggle_split_axis();
    assert_eq!(
        model.workspace_layout_mode(1, 1).unwrap().axis(),
        SplitAxis::Horizontal
    );
}

#[test]
fn every_profile_fits_one_through_five_tiles_and_survives_closes() {
    for mode in LayoutMode::ALL {
        let mut model = setup(mode, 5);
        let usable = Rect::new(5, 5, 1210, 810);
        for count in (1..=5).rev() {
            let tiles: Vec<_> = placements(&model)
                .into_iter()
                .filter(|p| p.monitor == 1)
                .collect();
            assert_eq!(
                tiles.len(),
                match mode {
                    LayoutMode::Scrolling | LayoutMode::Deck | LayoutMode::VerticalDeck => {
                        count.min(2)
                    }
                    LayoutMode::Monocle => 1,
                    _ => count,
                }
            );
            for (i, t) in tiles.iter().enumerate() {
                let r = t.rect;
                assert!(
                    !r.is_empty()
                        && r.left() >= 5
                        && r.top() >= 5
                        && r.right() <= 1215
                        && r.bottom() <= 815
                );
                for other in &tiles[i + 1..] {
                    assert_ne!(t.window, other.window);
                    assert!(!r.overlaps(other.rect), "{mode:?}, {t:?}, {other:?}");
                }
            }
            if count == 1 || mode == LayoutMode::Monocle {
                assert_eq!(tiles[0].rect, usable);
            }
            model.close_window(None).unwrap();
        }
    }
}

#[test]
fn movement_splits_the_requested_edge_and_repeating_it_is_stable() {
    for (mode, direction, expected, main) in [
        (
            LayoutMode::EqualColumns,
            Direction::Up,
            LayoutMode::HorizontalStack,
            Rect::new(5, 5, 1210, 400),
        ),
        (
            LayoutMode::EqualColumns,
            Direction::Down,
            LayoutMode::BottomMainHorizontalStack,
            Rect::new(5, 415, 1210, 400),
        ),
        (
            LayoutMode::Rows,
            Direction::Left,
            LayoutMode::VerticalStack,
            Rect::new(5, 5, 600, 810),
        ),
        (
            LayoutMode::Rows,
            Direction::Right,
            LayoutMode::RightMainVerticalStack,
            Rect::new(615, 5, 600, 810),
        ),
    ] {
        // The edge must be free for promotion, with no adjacent display there.
        let mut model = if direction == Direction::Left {
            setup_with_neighbor(mode, 3, Rect::new(1220, 0, 900, 1600))
        } else {
            setup(mode, 3)
        };
        model.focus_window(WindowId(2)).unwrap();
        let left = tile(&model, 99);
        model.move_direction(direction).unwrap();
        let first = placements(&model);
        model.move_direction(direction).unwrap();
        assert_eq!(placements(&model), first);
        assert_eq!(tile(&model, 2), main);
        assert_eq!(tile(&model, 99), left);
        assert_eq!(model.focused_window(), Some(WindowId(2)));
        assert_eq!(model.workspace_layout_mode(1, 1), Some(expected));
        let a = tile(&model, 1);
        let b = tile(&model, 3);
        if main.width == 1210 {
            assert_eq!((a.width, a.height, b.x, b.y), (600, 400, 615, a.y));
        } else {
            assert_eq!((a.width, a.height, b.x, b.y), (600, 400, a.x, 415));
        }
    }
}

#[test]
fn focus_and_swap_follow_geometry_in_every_layout() {
    for mode in LayoutMode::ALL {
        let mut model = setup(mode, 4);
        model.focus_window(WindowId(1)).unwrap();
        if mode == LayoutMode::Monocle {
            let usable = Rect::new(5, 5, 1210, 810);
            assert_eq!(tile(&model, 1), usable);
            model.focus_direction(Direction::Right).unwrap();
            assert_eq!(model.focused_window(), Some(WindowId(2)), "{mode:?}");
            assert_eq!(tile(&model, 2), usable);
            model.focus_window(WindowId(1)).unwrap();
            model.swap_direction(Direction::Right).unwrap();
            assert_eq!(model.focused_window(), Some(WindowId(1)));
            assert_eq!(tile(&model, 1), usable);
            model.focus_direction(Direction::Left).unwrap();
            assert_eq!(model.focused_window(), Some(WindowId(2)), "{mode:?}");
            continue;
        }
        let origin = tile(&model, 1);
        let (direction, target) = match mode {
            LayoutMode::Rows => (Direction::Down, 2),
            LayoutMode::Grid | LayoutMode::Tgmix => (Direction::Down, 3),
            LayoutMode::VerticalGrid => (Direction::Right, 3),
            LayoutMode::HorizontalStack => (Direction::Down, 3),
            LayoutMode::BottomMainHorizontalStack => (Direction::Up, 3),
            LayoutMode::RightMainVerticalStack => (Direction::Left, 3),
            LayoutMode::VerticalStack => (Direction::Right, 3),
            LayoutMode::EqualColumns => (Direction::Right, 2),
            LayoutMode::Dwindle | LayoutMode::Scrolling | LayoutMode::Spiral => {
                (Direction::Right, 2)
            }
            LayoutMode::CenterTile => (Direction::Left, 2),
            LayoutMode::Deck => (Direction::Right, 4),
            LayoutMode::VerticalDeck => (Direction::Down, 4),
            LayoutMode::Monocle => unreachable!("handled above"),
        };
        let destination = tile(&model, target);
        model.focus_direction(direction).unwrap();
        assert_eq!(model.focused_window(), Some(WindowId(target)), "{mode:?}");
        model.focus_window(WindowId(1)).unwrap();
        model.swap_direction(direction).unwrap();
        assert_eq!(tile(&model, 1), destination, "{mode:?}");
        assert_eq!(tile(&model, target), origin);
        assert_eq!(model.focused_window(), Some(WindowId(1)));
    }
}

#[test]
fn plain_arrow_swaps_locally_and_only_transfers_across_a_facing_edge() {
    let mut model = setup(LayoutMode::Rows, 3);
    let old = tile(&model, 2);
    model.move_direction(Direction::Up).unwrap();
    assert_eq!(tile(&model, 3), old);
    assert_eq!(model.workspace_layout_mode(1, 1), Some(LayoutMode::Rows));
    let mut model = setup(LayoutMode::EqualColumns, 1);
    let before = placements(&model);
    for direction in [Direction::Up, Direction::Down, Direction::Right] {
        model.move_direction(direction).unwrap();
        assert_eq!(placements(&model), before);
    }
    model.focus_direction(Direction::Down).unwrap();
    model.swap_direction(Direction::Down).unwrap();
    assert_eq!(model.focused_monitor(), 1);
    model.move_direction(Direction::Left).unwrap();
    assert_eq!(model.focused_monitor(), 0);
    assert_eq!(model.window(WindowId(1)).unwrap().monitor, 0);
}

#[test]
fn stack_resize_grows_the_focused_side_and_enforces_minimums() {
    let mut model = setup(LayoutMode::VerticalStack, 3);
    model.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert_eq!(tile(&model, 1).width, 480);
    assert_eq!(tile(&model, 3).width, 720);
    model.resize_focused(ResizeAxis::Height, 10).unwrap();
    assert_eq!(tile(&model, 3).height, 480);
    model.focus_window(WindowId(1)).unwrap();
    model.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert_eq!(tile(&model, 1).width, 600);
    model.set_min_size(WindowId(2), Some((550, 250))).unwrap();
    let before = placements(&model);
    assert!(matches!(
        model.resize_focused(ResizeAxis::Width, 10),
        Err(ModelError::MinSizeRefused {
            window: WindowId(2),
            ..
        })
    ));
    assert_eq!(placements(&model), before);
}

#[test]
fn floating_window_moves_by_step_and_can_snap_at_100_percent_without_moving_its_sibling() {
    let mut model = setup(LayoutMode::Rows, 1);
    model
        .open_window(
            WindowId(2),
            None,
            None,
            None,
            Some(Rect::new(90, 100, 300, 200)),
        )
        .unwrap();
    let before = tile(&model, 1);
    // Usable rect on main is (5, 5, 1210, 810); default 5% step is 61x41 px.
    model.move_direction(Direction::Up).unwrap();
    model.move_direction(Direction::Right).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(151, 59, 300, 200));
    assert_eq!(tile(&model, 1), before);

    // Repeated moves clamp cleanly at the usable edge.
    model.move_direction(Direction::Up).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(151, 18, 300, 200));
    model.move_direction(Direction::Up).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(151, 5, 300, 200));
    model.move_direction(Direction::Up).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(151, 5, 300, 200));

    // Setting 100% restores edge-snapping in a single step, including for oversized floats.
    model.set_floating_move_step_percent(100);
    model.move_direction(Direction::Right).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(915, 5, 300, 200));
    assert_eq!(tile(&model, 1), before);

    model
        .open_window(
            WindowId(3),
            None,
            None,
            None,
            Some(Rect::new(5, 5, 2500, 200)),
        )
        .unwrap();
    // Usable x = 5..1215; float_to_edge keeps Left at 5 and snaps Right to 1215 - 2500 = -1285.
    model.move_direction(Direction::Left).unwrap();
    assert_eq!(tile(&model, 3).x, 5);
    model.move_direction(Direction::Right).unwrap();
    assert_eq!(tile(&model, 3).x, 1215 - 2500);
}

#[test]
fn floating_window_resizes_around_center_and_respects_bounds_and_minimums() {
    let mut model = setup(LayoutMode::EqualColumns, 1);
    model
        .open_window(
            WindowId(2),
            None,
            None,
            None,
            Some(Rect::new(410, 210, 400, 400)),
        )
        .unwrap();
    let sibling_before = tile(&model, 1);

    // Main usable rect is (5, 5, 1210, 810): 10% is 121x81 px.
    model.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(350, 210, 521, 400));
    model.resize_focused(ResizeAxis::Width, -10).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(410, 210, 400, 400));

    model.resize_focused(ResizeAxis::Height, 10).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(410, 170, 400, 481));
    model.resize_focused(ResizeAxis::Height, -10).unwrap();
    assert_eq!(tile(&model, 2), Rect::new(410, 210, 400, 400));
    assert_eq!(tile(&model, 1), sibling_before);

    // Respects native minimum size and clamps cleanly rather than refusing the partial step.
    model.set_min_size(WindowId(2), Some((360, 350))).unwrap();
    model.resize_focused(ResizeAxis::Width, -10).unwrap();
    assert_eq!(tile(&model, 2).width, 360);
    let at_min = tile(&model, 2);
    model.resize_focused(ResizeAxis::Width, -10).unwrap();
    assert_eq!(tile(&model, 2), at_min);

    // Growing near an edge keeps the window inside usable_rect without overflowing off-screen.
    model.set_floating_move_step_percent(100);
    model.move_direction(Direction::Left).unwrap();
    model.move_direction(Direction::Up).unwrap();
    assert_eq!((tile(&model, 2).x, tile(&model, 2).y), (5, 5));
    model.resize_focused(ResizeAxis::Width, 50).unwrap();
    assert_eq!(tile(&model, 2).x, 5);
    assert_eq!(tile(&model, 2).width, 360 + 605);
    model.resize_focused(ResizeAxis::Width, 50).unwrap();
    assert_eq!(tile(&model, 2).x, 5);
    assert_eq!(tile(&model, 2).width, 1210);
    assert_eq!(tile(&model, 1), sibling_before);

    // Tiny window below both floor and app minimum: shrinking stays a no-op, while growing
    // reaches at least the known app minimum instead of leaving an unreachable intermediate size.
    model
        .open_window(
            WindowId(3),
            None,
            None,
            None,
            Some(Rect::new(400, 300, 100, 70)),
        )
        .unwrap();
    model.set_min_size(WindowId(3), Some((260, 180))).unwrap();
    model.resize_focused(ResizeAxis::Width, -5).unwrap();
    model.resize_focused(ResizeAxis::Height, -5).unwrap();
    assert_eq!(tile(&model, 3), Rect::new(400, 300, 100, 70));
    // 5% of 1210 = 61 px (100 + 61 = 161 < 260), so growing clamps directly up to 260.
    model.resize_focused(ResizeAxis::Width, 5).unwrap();
    assert_eq!(tile(&model, 3).width, 260);
    // 5% of 810 = 41 px (70 + 41 = 111 < 180), so growing clamps directly up to 180.
    model.resize_focused(ResizeAxis::Height, 5).unwrap();
    assert_eq!(tile(&model, 3).height, 180);
}

#[test]
fn fresh_win_arrows_promote_columns_after_a_missed_arrow_release() {
    use motionwm::commands::CommandDispatcher;
    use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, vk};
    use motionwm::layout::ReplayFixture;

    let desktop = ReplayFixture::from_json_str(include_str!("fixtures/four-terminals.json"))
        .unwrap()
        .compile()
        .unwrap();
    let mut columns =
        WorkspaceModel::new(desktop.monitor_specs, desktop.initial_focused_monitor).unwrap();
    for (id, monitor) in [(1, 0), (2, 1), (3, 1)] {
        columns
            .open_window(WindowId(id), None, Some(monitor), None, None)
            .unwrap();
    }
    for (arrow, top) in [(vk::UP, true), (vk::DOWN, false)] {
        let mut model = columns.clone();
        let mut router = HotkeyRouter::default();
        let key = |vk, is_key_down| KeyEvent { vk, is_key_down };
        router.route(key(vk::LWIN, true));
        assert!(router.route(key(arrow, true)).consume(true));
        router.mask_delivered();
        router.route(key(vk::LWIN, false));
        // The arrow release went to another input desktop.
        router.sync_passed_keys(|_| false);
        router.route(key(vk::LWIN, true));
        router.sync_passed_keys(|vk| vk == vk::LWIN);
        let action = router.route(key(arrow, true)).action;
        let InputAction::Command(cmd) = action else {
            panic!("fresh Win+arrow lost to {action:?}");
        };
        CommandDispatcher::dispatch(&mut model, cmd, 0).unwrap();
        router.mask_delivered();
        router.route(key(vk::LWIN, true));
        assert_eq!(router.route(key(arrow, true)).action, InputAction::Consume);
        assert!(router.route(key(arrow, false)).consume(false));
        assert_eq!(tile(&model, 1), Rect::new(-1012, 20, 992, 1880));
        assert_eq!(tile(&model, 3).width, 2729);
        assert_eq!(tile(&model, 3).y < tile(&model, 2).y, top);
    }
}

#[test]
fn arrow_and_cycle_shortcuts_rearrange_only_the_active_workspace() {
    use motionwm::commands::{CommandDispatcher, ManagerCommand};
    use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, vk};
    let mut model = setup(LayoutMode::EqualColumns, 3);
    let mut router = HotkeyRouter::new(2);
    let mut key = |vk, is_key_down| router.on_key(KeyEvent { vk, is_key_down });
    assert_eq!(key(vk::LWIN, true), InputAction::PassThrough);
    for (button, expected) in [
        (
            vk::UP,
            ManagerCommand::MoveDirection {
                direction: Direction::Up,
            },
        ),
        (vk::OEM_6, ManagerCommand::CycleLayout { reverse: false }),
        (vk::OEM_4, ManagerCommand::CycleLayout { reverse: true }),
    ] {
        let InputAction::Command(cmd) = key(button, true) else {
            panic!("shortcut was not handled")
        };
        assert_eq!(cmd, expected);
        CommandDispatcher::dispatch(&mut model, cmd, 0).unwrap();
        key(button, false);
    }
    assert_eq!(key(vk::LWIN, false), InputAction::PassThrough);
    assert_eq!(
        model.workspace_layout_mode(1, 1),
        Some(LayoutMode::HorizontalStack)
    );
    assert_eq!(tile(&model, 3), Rect::new(5, 5, 1210, 400));
    assert_eq!(
        model.workspace_layout_mode(0, 1),
        Some(LayoutMode::EqualColumns)
    );
    assert_eq!(
        model.workspace_layout_mode(1, 2),
        Some(LayoutMode::EqualColumns)
    );
}

#[test]
fn workspace_layout_defaults_and_bar_commands_use_the_same_names() {
    use motionwm::compat_ws::{BarStateSnapshot, CompatCommand, parse_compat_command};
    use motionwm::config::MotionConfig;
    let cfg = MotionConfig::from_toml_str(
        r#"[layout]
default_mode = "grid"
workspace_modes = ["horizontal_stack", "rows", "grid", "dwindle"]"#,
    )
    .unwrap();
    assert_eq!(
        cfg.layout.modes(),
        [
            LayoutMode::HorizontalStack,
            LayoutMode::Rows,
            LayoutMode::Grid,
            LayoutMode::Dwindle
        ]
    );
    assert!(MotionConfig::from_toml_str("[layout]\nworkspace_modes = [\"rows\"]").is_err());
    for mode in LayoutMode::ALL {
        assert_eq!(
            parse_compat_command(&["layout", mode.as_str()]),
            Some(CompatCommand::SetLayout(mode))
        );
        let model = setup(mode, 3);
        let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
        assert_eq!(
            snap.workspaces_json()["workspaces"][4]["layout"],
            mode.as_str()
        );
        assert_eq!(
            snap.tiling_direction_json()["tilingDirection"],
            serde_json::to_value(mode.axis()).unwrap()
        );
    }
    assert_eq!(
        parse_compat_command(&["move", "--direction", "up"]),
        Some(CompatCommand::MoveDirection(Direction::Up))
    );
    assert_eq!(parse_compat_command(&["layout", "diagonal"]), None);
}

#[test]
fn native_alt_tab_remains_available_in_resize_mode() {
    use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, vk};
    let mut router = HotkeyRouter::new(2);
    for key in [vk::LALT, vk::LSHIFT, vk::KEY_E] {
        router.on_key(KeyEvent {
            vk: key,
            is_key_down: true,
        });
    }
    assert!(router.in_resize_mode());
    assert_eq!(
        router.on_key(KeyEvent {
            vk: 9,
            is_key_down: true
        }),
        InputAction::PassThrough
    );
    assert!(!router.in_resize_mode());
}

#[test]
fn selecting_a_sibling_behind_fullscreen_makes_it_visible() {
    let mut model = setup(LayoutMode::Rows, 2);
    model.toggle_fullscreen().unwrap();
    model.switch_workspace(Some(1), 2).unwrap();
    model.focus_window(WindowId(1)).unwrap();
    assert_eq!(model.active_workspace(1), Some(1));
    assert_eq!(model.focused_window(), Some(WindowId(1)));
    assert!(placements(&model).iter().any(|p| p.window == WindowId(1)));
}

#[test]
fn restoring_after_monitor_removal_uses_the_surviving_monitor() {
    let mut model = setup(LayoutMode::Rows, 2);
    model.minimize_window(WindowId(2)).unwrap();
    assert_eq!(model.remove_monitor(1).unwrap(), 2);
    model.focus_window(WindowId(2)).unwrap();
    assert_eq!(model.focused_monitor(), 0);
    assert!(tile(&model, 2).x < 0);
}

fn order(model: &WorkspaceModel, monitor: usize) -> Vec<u32> {
    placements(model)
        .iter()
        .filter(|p| p.monitor == monitor)
        .map(|p| p.window.0)
        .collect()
}

#[test]
fn arrows_cross_into_the_nearest_column_independent_of_previous_focus() {
    for shifted in [false, true] {
        let mut model = setup(LayoutMode::EqualColumns, 3);
        model.focus_window(WindowId(1)).unwrap();
        model.focus_window(WindowId(99)).unwrap();
        let step = |model: &mut WorkspaceModel, direction| {
            if shifted {
                model.swap_direction(direction)
            } else {
                model.move_direction(direction)
            }
            .unwrap()
        };
        step(&mut model, Direction::Right);
        assert_eq!(order(&model, 1), [99, 1, 2, 3]);
        assert!(order(&model, 0).is_empty());
        assert_eq!(model.focused_window(), Some(WindowId(99)));
        step(&mut model, Direction::Right);
        assert_eq!(order(&model, 1), [1, 99, 2, 3]);
        step(&mut model, Direction::Left);
        assert_eq!(order(&model, 1), [99, 1, 2, 3]);
        model
            .open_window(WindowId(4), None, Some(0), None, None)
            .unwrap();
        model
            .open_window(WindowId(5), None, Some(0), None, None)
            .unwrap();
        model.focus_window(WindowId(4)).unwrap();
        model.focus_window(WindowId(99)).unwrap();
        step(&mut model, Direction::Left);
        assert_eq!(order(&model, 0), [4, 5, 99]);
        assert_eq!(order(&model, 1), [1, 2, 3]);
        assert_eq!(model.focused_monitor(), 0);
        assert_eq!(model.focused_window(), Some(WindowId(99)));
    }
}

#[test]
fn vertical_transfers_choose_the_facing_row_and_keep_workspace_selection() {
    let mut model = setup_with_neighbor(LayoutMode::Rows, 3, Rect::new(0, -800, 1220, 800));
    model
        .set_workspace_layout_mode(0, 3, LayoutMode::Rows)
        .unwrap();
    for id in [4, 5] {
        model
            .open_window(WindowId(id), None, Some(0), Some(3), None)
            .unwrap();
    }
    model.focus_window(WindowId(1)).unwrap();
    model.move_direction(Direction::Up).unwrap();
    assert_eq!(order(&model, 0), [4, 5, 1]);
    assert_eq!(model.active_workspace(0), Some(3));
    assert_eq!(model.window(WindowId(1)).unwrap().workspace, 3);
    assert_eq!(model.workspace_layout_mode(0, 3), Some(LayoutMode::Rows));
    model.swap_direction(Direction::Down).unwrap();
    assert_eq!(order(&model, 1), [1, 2, 3]);
    assert_eq!(model.focused_monitor(), 1);
    assert_eq!(model.focused_window(), Some(WindowId(1)));
}

#[test]
fn entering_a_grid_uses_the_closest_row_at_the_near_edge() {
    let mut model = setup(LayoutMode::Grid, 3);
    model
        .set_workspace_layout_mode(0, 1, LayoutMode::Rows)
        .unwrap();
    model
        .open_window(WindowId(4), None, Some(0), None, None)
        .unwrap();
    model.focus_window(WindowId(4)).unwrap();
    model.move_direction(Direction::Right).unwrap();
    assert_eq!(order(&model, 1), [1, 2, 4, 3]);
    assert_eq!(tile(&model, 4).left(), 5);
    assert_eq!(tile(&model, 4).bottom(), 815);
    assert_eq!(model.workspace_layout_mode(1, 1), Some(LayoutMode::Grid));
}

#[test]
fn dropping_into_a_row_inserts_at_either_edge_or_swaps_in_the_middle() {
    let mut model = setup(LayoutMode::Rows, 3);
    model.resize_focused(ResizeAxis::Height, 10).unwrap();
    let before = [tile(&model, 1), tile(&model, 2), tile(&model, 3)];
    model.drop_tile(WindowId(3), 610, 0).unwrap();
    assert_eq!(order(&model, 1), [3, 1, 2]);
    assert_eq!(model.focused_window(), Some(WindowId(3)));
    assert_eq!(model.workspace_layout_mode(1, 1), Some(LayoutMode::Rows));
    assert_eq!([tile(&model, 3), tile(&model, 1), tile(&model, 2)], before);
    model.drop_tile(WindowId(3), 610, 814).unwrap();
    assert_eq!(order(&model, 1), [1, 2, 3]);
    let first = tile(&model, 1);
    model
        .drop_tile(WindowId(3), 610, first.y + first.height / 2)
        .unwrap();
    assert_eq!(order(&model, 1), [3, 2, 1]);
    assert_eq!([tile(&model, 3), tile(&model, 2), tile(&model, 1)], before);
    model
        .drop_tile(WindowId(1), 610, first.bottom() - 1)
        .unwrap();
    assert_eq!(order(&model, 1), [3, 1, 2]);
}

#[test]
fn edge_promotions_are_explicit_and_keep_other_tiles_in_order() {
    for (mode, x, y, expected, rect) in [
        (
            LayoutMode::EqualColumns,
            1100,
            0,
            LayoutMode::HorizontalStack,
            Rect::new(5, 5, 1210, 400),
        ),
        (
            LayoutMode::EqualColumns,
            500,
            819,
            LayoutMode::BottomMainHorizontalStack,
            Rect::new(5, 415, 1210, 400),
        ),
        (
            LayoutMode::Rows,
            0,
            300,
            LayoutMode::VerticalStack,
            Rect::new(5, 5, 600, 810),
        ),
        (
            LayoutMode::Rows,
            1219,
            300,
            LayoutMode::RightMainVerticalStack,
            Rect::new(615, 5, 600, 810),
        ),
    ] {
        let mut model = setup(mode, 3);
        let other = tile(&model, 99);
        model.drop_tile(WindowId(3), x, y).unwrap();
        assert_eq!(order(&model, 1), [3, 1, 2]);
        assert_eq!(tile(&model, 3), rect);
        assert_eq!(tile(&model, 99), other);
        assert_eq!(model.workspace_layout_mode(1, 1), Some(expected));
        assert_eq!(model.focused_window(), Some(WindowId(3)));
    }
}

#[test]
fn cross_monitor_drop_inserts_at_the_pointer_without_exchanging_windows() {
    let mut model = setup(LayoutMode::Rows, 2);
    model.drop_tile(WindowId(99), 600, 400).unwrap();
    assert_eq!(order(&model, 1), [1, 99, 2]);
    assert!(order(&model, 0).is_empty());
    assert_eq!(model.focused_window(), Some(WindowId(99)));
    assert_eq!(model.workspace_layout_mode(1, 1), Some(LayoutMode::Rows));
    model.drop_tile(WindowId(99), -410, 500).unwrap();
    assert_eq!(order(&model, 1), [1, 2]);
    assert_eq!(order(&model, 0), [99]);
    assert_eq!(model.focused_monitor(), 0);
    assert_eq!(model.focused_window(), Some(WindowId(99)));
}

#[test]
fn insertion_keeps_dwindle_splits_and_flat_slot_order_in_sync() {
    let mut model = setup(LayoutMode::Dwindle, 4);
    model.focus_window(WindowId(1)).unwrap();
    model.resize_focused(ResizeAxis::Width, 5).unwrap();
    let before: Vec<_> = placements(&model)
        .into_iter()
        .filter(|p| p.monitor == 1)
        .map(|p| p.rect)
        .collect();
    let first = before[0];
    model
        .drop_tile(WindowId(4), first.x + 3, first.y + first.height / 2)
        .unwrap();
    assert_eq!(model.workspace_layout_mode(1, 1), Some(LayoutMode::Dwindle));
    assert_eq!(order(&model, 1), [4, 1, 2, 3]);
    assert_eq!(model.focused_window(), Some(WindowId(4)));
    for (id, r) in [4, 1, 2, 3].into_iter().zip(before) {
        assert_eq!(tile(&model, id), r);
    }
    model
        .set_workspace_layout_mode(1, 1, LayoutMode::EqualColumns)
        .unwrap();
    assert_eq!(order(&model, 1), [4, 1, 2, 3]);
    let r = tile(&model, 2);
    model
        .drop_tile(WindowId(4), r.x + r.width / 2, r.y + r.height / 2)
        .unwrap();
    assert_eq!(order(&model, 1), [2, 1, 4, 3]);
    model
        .set_workspace_layout_mode(1, 1, LayoutMode::Dwindle)
        .unwrap();
    assert_eq!(order(&model, 1), [2, 1, 4, 3]);
    assert_eq!(model.focused_window(), Some(WindowId(4)));
}

#[test]
fn invalid_drops_and_local_singletons_leave_the_model_unchanged() {
    let mut model = setup(LayoutMode::EqualColumns, 1);
    let before = placements(&model);
    for (x, y) in [(1100, 0), (610, 500), (1500, 0), (0, 1500)] {
        model.drop_tile(WindowId(1), x, y).unwrap();
        assert_eq!(placements(&model), before);
    }
    model.set_paused(true);
    model.drop_tile(WindowId(1), -30, 50).unwrap();
    assert_eq!(placements(&model), before);
    model.set_paused(false);
    model
        .open_window(
            WindowId(2),
            None,
            Some(1),
            None,
            Some(Rect::new(30, 30, 400, 400)),
        )
        .unwrap();
    let before = placements(&model);
    model.drop_tile(WindowId(2), -30, 50).unwrap();
    model.drop_tile(WindowId(99), 150, 150).unwrap();
    assert_eq!(placements(&model), before);
    model.focus_window(WindowId(1)).unwrap();
    model.toggle_fullscreen().unwrap();
    let before = placements(&model);
    model.drop_tile(WindowId(99), 150, 150).unwrap();
    model.drop_tile(WindowId(1), -150, 150).unwrap();
    assert_eq!(placements(&model), before);
    model.switch_workspace(Some(0), 2).unwrap();
    let before = placements(&model);
    model.drop_tile(WindowId(99), 550, 550).unwrap();
    assert_eq!(placements(&model), before);
}

#[test]
fn scroll_focus_advances_at_edge_and_never_crosses_another_monitor_early() {
    let mut m = setup(LayoutMode::Scrolling, 5);
    let run = |model: &mut WorkspaceModel, command| {
        CommandDispatcher::dispatch(model, command, 0).unwrap();
    };
    let viewport = |model: &WorkspaceModel| {
        placements(model)
            .into_iter()
            .filter(|p| p.monitor == 1)
            .map(|p| p.window.0)
            .collect::<Vec<_>>()
    };
    let left = ManagerCommand::FocusDirection {
        direction: Direction::Left,
    };
    run(
        &mut m,
        ManagerCommand::FocusWindow {
            window: WindowId(5),
        },
    );
    for (id, visible) in [
        (5, [4, 5]),
        (4, [4, 5]),
        (3, [3, 4]),
        (2, [2, 3]),
        (1, [1, 2]),
    ] {
        assert_eq!(m.focused_window(), Some(WindowId(id)));
        assert_eq!(viewport(&m), visible);
        if id > 1 {
            run(&mut m, left);
        }
    }
    let right = ManagerCommand::SwapDirection {
        direction: Direction::Right,
    };
    run(&mut m, right);
    run(&mut m, right);
    assert_eq!(viewport(&m), [3, 1]);
    m.set_workspace_layout_mode(1, 1, LayoutMode::EqualColumns)
        .unwrap();
    assert_eq!(viewport(&m), [2, 3, 1, 4, 5]);
}

#[test]
fn save_load_preserves_weights_and_dwindle_geometry_after_replacing_a_member() {
    for mode in [
        LayoutMode::Dwindle,
        LayoutMode::EqualColumns,
        LayoutMode::VerticalStack,
    ] {
        let mut m = setup(mode, 3);
        m.focus_window(WindowId(1)).unwrap();
        m.resize_focused(ResizeAxis::Width, 8).unwrap();
        let a = tile(&m, 1);
        m.save_layout();
        m.resize_focused(ResizeAxis::Width, -5).unwrap();
        m.set_workspace_layout_mode(1, 1, LayoutMode::Grid).unwrap();
        m.load_layout();
        assert_eq!(tile(&m, 1), a);
        let before = placements(&m);
        m.close_window(Some(WindowId(3))).unwrap();
        m.focus_window(WindowId(2)).unwrap();
        m.open_window(WindowId(4), None, None, None, None).unwrap();
        m.load_layout();
        for t in before {
            let id = if t.window.0 == 3 { 4 } else { t.window.0 };
            assert_eq!(tile(&m, id), t.rect);
        }
    }
}

#[test]
fn move_entire_workspace_across_occupied_monitor_keeps_groups_and_minimized_members() {
    let mut m = setup(LayoutMode::EqualColumns, 4);
    m.minimize_window(WindowId(1)).unwrap();
    m.stack(Direction::Left).unwrap();
    let before = placements(&m);
    m.move_workspace(0).unwrap();
    assert_eq!(m.focused_monitor(), 0);
    for i in 1..=4 {
        assert_eq!(m.window(WindowId(i)).unwrap().monitor, 0);
    }
    assert_eq!(m.window(WindowId(99)).unwrap().monitor, 1);
    assert_eq!(
        m.stack_members(WindowId(3)).unwrap(),
        [WindowId(4), WindowId(3)]
    );
    m.move_workspace(1).unwrap();
    assert_eq!(before, placements(&m));
}

#[test]
fn smart_gaps_named_profiles_tabs_and_minimums_use_real_slots() {
    use motionwm::config::MotionConfig;
    let cfg = MotionConfig::from_toml_str(
        r#"
    [[workspaces]]
    name="code"
    monitor=1
    workspace=1
    smart_gaps=true
    inner_logical_px=10
    outer_logical_px=5
    "#,
    )
    .unwrap();
    let mut m = setup(LayoutMode::EqualColumns, 1);
    m.configure_profiles(&cfg, true);
    assert_eq!(m.workspace_name(1, 1), Some("code"));
    assert_eq!(tile(&m, 1), Rect::new(0, 0, 1220, 820));
    m.open_window(WindowId(2), None, None, None, None).unwrap();
    m.set_min_size(WindowId(2), Some((700, 210))).unwrap();
    assert_eq!(tile(&m, 2).width, 700);
    assert_eq!(tile(&m, 1).width, 500);
    assert_eq!(tile(&m, 1).right() + 10, tile(&m, 2).left());
    m.stack(Direction::Left).unwrap();
    assert_eq!(tile(&m, 2), Rect::new(0, 26, 1220, 794));
    m.cycle_stack(false).unwrap();
    assert_eq!(tile(&m, 1), Rect::new(0, 26, 1220, 794));
    m.configure_profiles(&cfg, false);
    assert_eq!(tile(&m, 1), Rect::new(0, 0, 1220, 820));
}

#[test]
fn regex_rules_combine_exclusions_and_reject_malformed_expressions() {
    use motionwm::{
        config::MotionConfig,
        rules::{WindowIdentity, WindowRuleAction},
    };
    let text = r#"
        [[rules]]
        name="test"
        process_regex='^(chrome|firefox)$'
        title_regex='picture.+picture'
        exclude_class_regex='^Chrome_Browser'
        action="float"
        centered=false
        topmost=false
    "#;
    let rules = MotionConfig::from_toml_str(text)
        .unwrap()
        .build_rule_engine()
        .unwrap();
    let mut id = WindowIdentity {
        title: "Picture-in-Picture".into(),
        process_name: "CHROME".into(),
        is_resizable: true,
        ..Default::default()
    };
    assert_eq!(
        rules.evaluate(&id),
        WindowRuleAction::Float {
            centered: false,
            topmost: false,
            pinned: false,
        }
    );
    id.class_name = "Chrome_Browser_window".into();
    assert_eq!(rules.evaluate(&id), WindowRuleAction::Tile);
    assert!(MotionConfig::from_toml_str(&text.replace("picture.+picture", "[")).is_err());
    assert!(MotionConfig::from_toml_str("[layout]\nscrolling_columns=0").is_err());
}

#[test]
fn an_app_returns_from_fullscreen_to_its_own_tile() {
    for mode in [
        LayoutMode::EqualColumns,
        LayoutMode::Dwindle,
        LayoutMode::Grid,
        LayoutMode::RightMainVerticalStack,
    ] {
        for id in 1..=4 {
            let mut model = setup(mode, 4);
            model.focus_window(WindowId(id)).unwrap();
            let before = placements(&model);
            model.toggle_fullscreen().unwrap();
            assert_eq!(tile(&model, id).height, 820, "{mode:?}");
            model.resize_focused(ResizeAxis::Width, 5).unwrap();
            model.toggle_fullscreen().unwrap();
            assert_eq!(placements(&model), before, "{mode:?} {id}");
        }
    }
}

#[test]
fn a_window_that_comes_to_a_fullscreen_app_is_shown_next_to_it() {
    let shown = |model: &WorkspaceModel| {
        let mut ids: Vec<_> = placements(model)
            .iter()
            .filter(|p| p.monitor == 1)
            .map(|p| p.window.0)
            .collect();
        ids.sort_unstable();
        ids
    };
    // It opens there.
    let mut model = setup(LayoutMode::EqualColumns, 2);
    model.toggle_fullscreen().unwrap();
    assert_eq!(shown(&model), [2]);
    model
        .open_window(WindowId(3), None, Some(1), None, None)
        .unwrap();
    assert_eq!(shown(&model), [1, 2, 3]);
    assert_eq!(model.focused_window(), Some(WindowId(3)));

    // It moves there and is a tile, or fills the display itself.
    for full in [false, true] {
        let mut model = setup(LayoutMode::EqualColumns, 2);
        model.toggle_fullscreen().unwrap();
        model.focus_window(WindowId(99)).unwrap();
        if full {
            model.toggle_fullscreen().unwrap();
        }
        model
            .move_and_follow(Some(WindowId(99)), Some(1), 1)
            .unwrap();
        assert_eq!(model.focused_window(), Some(WindowId(99)));
        if full {
            assert_eq!(shown(&model), [99]);
            model.toggle_fullscreen().unwrap();
        }
        assert_eq!(shown(&model), [1, 2, 99]);
    }

    // It is sent there in the background, and must not disturb.
    let mut model = setup(LayoutMode::EqualColumns, 2);
    model.toggle_fullscreen().unwrap();
    model.focus_window(WindowId(99)).unwrap();
    model.toggle_fullscreen().unwrap();
    let send = ManagerCommand::SendToWorkspace {
        monitor: Some(1),
        workspace: 1,
    };
    CommandDispatcher::dispatch(&mut model, send, 0).unwrap();
    assert_eq!(shown(&model), [2]);
    model.focus_window(WindowId(2)).unwrap();
    model.toggle_fullscreen().unwrap();
    assert_eq!(shown(&model), [1, 2, 99]);
}

#[test]
fn a_dialog_stays_above_its_fullscreen_app() {
    let mut model = setup(LayoutMode::EqualColumns, 2);
    model.toggle_fullscreen().unwrap();
    let dialog = Rect::new(300, 200, 400, 300);
    model
        .open_window(WindowId(3), None, Some(1), None, Some(dialog))
        .unwrap();
    assert_eq!(tile(&model, 3), dialog);
    assert_eq!(tile(&model, 2).height, 820);
    model.focus_window(WindowId(2)).unwrap();
    model.focus_window(WindowId(3)).unwrap();
    assert_eq!(tile(&model, 2).height, 820, "it still fills the display");
    // It leaves with the workspace, and comes back with it.
    model.switch_workspace(Some(1), 2).unwrap();
    assert!(!placements(&model).iter().any(|p| p.window == WindowId(3)));
    model.switch_workspace(Some(1), 1).unwrap();
    assert_eq!(tile(&model, 3), dialog);
    // As a tile, it needs a place of its own.
    let mut tiled = model.clone();
    tiled.toggle_floating().unwrap();
    assert_eq!(tiled.focused_window(), Some(WindowId(3)));
    assert_eq!(
        placements(&tiled).iter().filter(|p| p.monitor == 1).count(),
        3
    );
    model.close_window(Some(WindowId(3))).unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(2)));
    model.toggle_fullscreen().unwrap();
    assert_eq!(tile(&model, 1).width, tile(&model, 2).width);
}

#[test]
fn a_removed_display_brings_no_second_fullscreen_app() {
    let mut model = setup(LayoutMode::EqualColumns, 2);
    model.toggle_fullscreen().unwrap();
    model.focus_window(WindowId(99)).unwrap();
    model.toggle_fullscreen().unwrap();
    assert_eq!(model.remove_monitor(1).unwrap(), 2);
    assert_eq!(model.focused_window(), Some(WindowId(99)));
    assert_eq!(placements(&model).len(), 1);
    model.toggle_fullscreen().unwrap();
    assert_eq!(placements(&model).len(), 3);
}

mod dragged_edges {
    use super::*;
    use std::collections::HashMap;

    const SIDES: [Direction; 4] = [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ];
    /// What fits the buttons of a title bar.
    const SMALLEST: i32 = 140;

    fn edge(r: Rect, side: Direction) -> i32 {
        match side {
            Direction::Left => r.left(),
            Direction::Right => r.right(),
            Direction::Up => r.top(),
            Direction::Down => r.bottom(),
        }
    }

    fn tiles(model: &WorkspaceModel) -> HashMap<WindowId, Rect> {
        let tiles = placements(model).into_iter().filter(|p| p.monitor == 1);
        tiles.map(|p| (p.window, p.rect)).collect()
    }

    /// Whether the tiles fill the display with the same gap everywhere.
    fn is_tight(tiles: &HashMap<WindowId, Rect>) -> bool {
        let area = Rect::new(5, 5, 1210, 810);
        let grown = tiles
            .values()
            .map(|r| Rect::new(r.x - 5, r.y - 5, r.width + 10, r.height + 10));
        let grown: Vec<_> = grown.collect();
        let apart = |i: usize| grown[i + 1..].iter().all(|r| !r.overlaps(grown[i]));
        let covered: i32 = grown.iter().map(|r| r.width * r.height).sum();
        (0..grown.len()).all(apart)
            && covered == (area.width + 10) * (area.height + 10)
            && tiles.values().all(|r| {
                r.left() >= area.left()
                    && r.top() >= area.top()
                    && r.right() <= area.right()
                    && r.bottom() <= area.bottom()
            })
    }

    #[test]
    fn one_line_moves_and_everything_else_stays() {
        let mut state = 1u32;
        let mut upto = |sides: u32| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % sides
        };
        let (mut moved, mut stopped) = (0, 0);
        for (mode, count) in LayoutMode::ALL
            .iter()
            .flat_map(|m| (1..=6).map(move |n| (*m, n)))
            // A strip that is longer than the display moves along with the line.
            // Monocle has no split lines to drag.
            // CenterTile resizes symmetrically across both sides of the master pane, and
            // Spiral reflows all remaining nested leaves; both have dedicated checks below.
            .filter(|&(mode, count)| {
                !matches!(
                    mode,
                    LayoutMode::Monocle | LayoutMode::CenterTile | LayoutMode::Spiral
                ) && (mode != LayoutMode::Scrolling || count <= 2)
            })
        {
            let mut model = setup(mode, count);
            for step in 0..80 {
                let id = WindowId(1 + upto(count));
                let old = tiles(&model);
                let Some(&before) = old.get(&id) else {
                    // A column that is not on screen.
                    model.focus_window(id).unwrap();
                    continue;
                };
                let side = SIDES[upto(4) as usize];
                let from = edge(before, side);
                let to = from + upto(801) as i32 - 400;
                model.drag_edge(id, side, to);
                let new = tiles(&model);
                let after = new[&id];
                let place = format!("{mode:?} {count} step {step}: {id:?} {side:?} {from} to {to}");

                assert!(is_tight(&new), "{place}: {new:?}");
                for other in SIDES.into_iter().filter(|s| *s != side) {
                    assert_eq!(edge(after, other), edge(before, other), "{place} {other:?}");
                }
                let at = edge(after, side);
                assert!(
                    (from.min(to)..=from.max(to)).contains(&at),
                    "{place} is at {at}"
                );
                let along = |r: &Rect| match side {
                    Direction::Left | Direction::Right => r.width,
                    _ => r.height,
                };
                let is_neighbor = |id: &WindowId| {
                    let gap = if side == Direction::Left || side == Direction::Up {
                        -10
                    } else {
                        10
                    };
                    SIDES.iter().any(|s| {
                        matches!(s, Direction::Left | Direction::Right)
                            == matches!(side, Direction::Left | Direction::Right)
                            && [from, from + gap].contains(&edge(old[id], *s))
                    })
                };
                for (other, rect) in &new {
                    assert!(
                        along(rect) >= SMALLEST.min(along(&old[other])),
                        "{place} {other:?}"
                    );
                    let may_move = is_neighbor(other) || mode == LayoutMode::Dwindle;
                    assert!(may_move || rect == &old[other], "{place} moves {other:?}");
                }
                if at != from {
                    moved += 1;
                }
                if at != from && at != to {
                    stopped += 1;
                    let least = new.values().map(along).min().unwrap();
                    // A half of a split has at least a tenth of the space.
                    assert!(
                        least <= SMALLEST + 2 || mode == LayoutMode::Dwindle,
                        "{place}: {new:?}"
                    );
                }
                // All the way back, as if nothing had happened. A narrow column that has
                // got more space does not give it back.
                model.drag_edge(id, side, from);
                let back = tiles(&model);
                if old.values().all(|r| along(r) >= SMALLEST) {
                    assert_eq!(back[&id], before, "{place} and back");
                }
                model.drag_edge(id, side, to);
                assert_eq!(edge(tiles(&model)[&id], side), at, "{place} twice");
            }
        }
        assert!(
            moved > 900 && stopped > 100,
            "{moved} moved, {stopped} stopped"
        );
    }

    #[test]
    fn center_tile_and_spiral_drag_edges_stay_tight_and_bounded() {
        for mode in [LayoutMode::CenterTile, LayoutMode::Spiral] {
            for count in 1..=6 {
                let mut model = setup(mode, count);
                for id_num in 1..=count {
                    let id = WindowId(id_num);
                    for side in SIDES {
                        let old = tiles(&model);
                        let before = old[&id];
                        let from = edge(before, side);
                        let to = from
                            + if matches!(side, Direction::Right | Direction::Down) {
                                120
                            } else {
                                -120
                            };
                        model.drag_edge(id, side, to);
                        let new = tiles(&model);
                        let after = new[&id];
                        let place = format!("{mode:?} {count}: {id:?} {side:?} {from} to {to}");
                        assert!(is_tight(&new), "{place}: {new:?}");
                        let along = |r: &Rect| match side {
                            Direction::Left | Direction::Right => r.width,
                            _ => r.height,
                        };
                        for (other, rect) in &new {
                            assert!(
                                along(rect) >= SMALLEST.min(along(&old[other])),
                                "{place} {other:?}"
                            );
                        }
                        if mode == LayoutMode::Spiral {
                            for other_side in SIDES.into_iter().filter(|&s| s != side) {
                                assert_eq!(
                                    edge(after, other_side),
                                    edge(before, other_side),
                                    "{place} {other_side:?}"
                                );
                            }
                        }
                        model.drag_edge(id, side, from);
                        let restored = tiles(&model);
                        assert!(is_tight(&restored), "{place} restored");
                    }
                }
            }
        }

        // CenterTile resizes left and right columns symmetrically around center master.
        let mut center = setup(LayoutMode::CenterTile, 5);
        let right_before = tile(&center, 4);
        center.drag_edge(WindowId(1), Direction::Right, right_before.left() + 80);
        let left_after = tile(&center, 2);
        let right_after = tile(&center, 4);
        assert!(left_after.width.abs_diff(right_after.width) <= 1);
        assert!(right_after.width < right_before.width);
        // Vertical drag inside left stack does not move center or right columns.
        let c_mid = tile(&center, 1);
        let r_mid = tile(&center, 4);
        let l2_before = tile(&center, 2);
        center.drag_edge(WindowId(2), Direction::Down, l2_before.bottom() + 60);
        assert_eq!(tile(&center, 1), c_mid);
        assert_eq!(tile(&center, 4), r_mid);
        assert_eq!(tile(&center, 2).bottom(), l2_before.bottom() + 60);

        // Spiral main seam drag moves window 1's right edge while keeping its other 3 edges fixed.
        let mut spiral = setup(LayoutMode::Spiral, 5);
        let s1_before = tile(&spiral, 1);
        spiral.drag_edge(WindowId(1), Direction::Right, s1_before.right() + 100);
        let s1_after = tile(&spiral, 1);
        assert_eq!(s1_after.left(), s1_before.left());
        assert_eq!(s1_after.top(), s1_before.top());
        assert_eq!(s1_after.bottom(), s1_before.bottom());
        assert_eq!(s1_after.right(), s1_before.right() + 100);
    }

    #[test]
    fn a_line_stops_where_an_app_needs_the_space() {
        let mut model = setup(LayoutMode::EqualColumns, 3);
        model.set_min_size(WindowId(2), Some((300, 100))).unwrap();
        let third = tile(&model, 3);
        model.drag_edge(WindowId(1), Direction::Right, 700);
        assert_eq!(tile(&model, 2).width, 300);
        assert_eq!(tile(&model, 2).right(), third.left() - 10);
        assert_eq!(tile(&model, 3), third);
        // It comes back with the pointer, not before.
        model.drag_edge(WindowId(1), Direction::Right, 600);
        assert_eq!(tile(&model, 2).width, 300);
        model.drag_edge(WindowId(1), Direction::Right, 300);
        assert_eq!(tile(&model, 1).right(), 300);
    }

    #[test]
    fn the_other_side_of_a_nested_window_stays() {
        // 1 | (2 above (3 | 4))
        let mut model = setup(LayoutMode::Dwindle, 4);
        let (three, four) = (tile(&model, 3), tile(&model, 4));
        model.drag_edge(WindowId(3), Direction::Left, three.left() - 100);
        assert_eq!(tile(&model, 3).left(), three.left() - 100);
        assert_eq!(tile(&model, 3).right(), three.right());
        assert_eq!(tile(&model, 4), four);
        assert_eq!(tile(&model, 2).left(), three.left() - 100);
        assert_eq!(tile(&model, 1).right(), three.left() - 110);
    }

    #[test]
    fn stacked_tile_without_tab_reservation_drags_without_offset() {
        // With stack_bar_height = 48 (at 96 DPI), a stacked tile with pre-reservation height
        // H = 75 (48 < 75 <= 96) reserves 0 px for its tab bar. Dragging its top edge must not
        // apply a phantom -48 px offset when rebuilding slots.
        let mut config = motionwm::config::MotionConfig::default();
        config.layout.default_mode = LayoutMode::Dwindle;
        config.appearance.stack_tabs = true;
        config.appearance.stack_bar_height = 48;
        config.gaps.inner_logical_px = 0;
        config.gaps.outer_logical_px = 0;

        let spec = MonitorSpec {
            id: "0".to_owned(),
            monitor_rect: Rect::new(0, 0, 400, 300),
            work_rect: Rect::new(0, 0, 400, 300),
            dpi: 96,
            inner_gap_logical_px: 0,
            outer_gap_logical_px: 0,
            initial_workspace: 1,
        };
        let mut model = WorkspaceModel::new(vec![spec], 0).unwrap();
        model.configure_profiles(&config, true);
        model
            .set_workspace_layout_mode(0, 1, LayoutMode::Dwindle)
            .unwrap();
        // 1 (y=0..150, h=150) above (2 (y=150..225, h=75) above 3 (y=225..300, h=75)),
        // then split 2 horizontally with 4 and stack 4 onto 2 -> stacked row h=75 (reserved == 0).
        model
            .open_window(WindowId(1), None, Some(0), Some(1), None)
            .unwrap();
        model.preselect(Some(Direction::Down));
        model
            .open_window(WindowId(2), None, Some(0), Some(1), None)
            .unwrap();
        model.preselect(Some(Direction::Down));
        model
            .open_window(WindowId(3), None, Some(0), Some(1), None)
            .unwrap();
        model.focus_window(WindowId(2)).unwrap();
        model.preselect(Some(Direction::Right));
        model
            .open_window(WindowId(4), None, Some(0), Some(1), None)
            .unwrap();
        model.stack(Direction::Left).unwrap();
        let before = tile(&model, 4);
        assert_eq!(before.y, 150);
        assert_eq!(before.height, 75);

        // Drag the shared horizontal edge above 4 up by 10 px to y = 140 (shrinking 1 from
        // 150 to 140 >= 120). Must land at y = 140, not jump by -48 px.
        model.drag_edge(WindowId(4), Direction::Up, 140);
        let after = tile(&model, 4);
        assert_eq!(after.y, 140);
        assert_eq!(after.height, 85);
    }

    #[test]
    fn floating_and_fullscreen_windows_have_no_lines() {
        let mut model = setup(LayoutMode::EqualColumns, 3);
        model.focus_window(WindowId(2)).unwrap();
        model.toggle_fullscreen().unwrap();
        let before = placements(&model);
        model.drag_edge(WindowId(1), Direction::Right, 100);
        model.drag_edge(WindowId(2), Direction::Right, 100);
        assert_eq!(placements(&model), before);
        model.toggle_fullscreen().unwrap();
        model.toggle_floating().unwrap();
        let before = placements(&model);
        model.drag_edge(WindowId(2), Direction::Right, 100);
        assert_eq!(placements(&model), before);
        model.drag_edge(WindowId(1), Direction::Right, 300);
        assert_eq!(tile(&model, 3).left(), 310);
    }

    #[test]
    fn minimized_floating_window_restores_saved_geometry_instead_of_filling_screen() {
        use motionwm::model::WindowMode;

        let mut model = setup(LayoutMode::EqualColumns, 2);
        model.focus_window(WindowId(2)).unwrap();
        model.toggle_floating().unwrap();
        model.resize_focused(ResizeAxis::Width, -10).unwrap();
        model.move_direction(Direction::Left).unwrap();

        let saved_mode = model.window(WindowId(2)).unwrap().mode;
        let WindowMode::Floating {
            rect: expected_rect,
            centered: expected_centered,
            topmost: expected_topmost,
            pinned: expected_pinned,
        } = saved_mode
        else {
            panic!("expected floating window");
        };
        let usable = model.monitor_usable_rect(1).unwrap();
        assert_ne!(expected_rect, usable);

        // Minimize via taskbar event, then restore via focus_window (taskbar click / Alt+Tab).
        model.minimize_window(WindowId(2)).unwrap();
        assert!(matches!(
            model.window(WindowId(2)).unwrap().mode,
            WindowMode::Minimized {
                previous_was_floating: true,
                floating: Some(_),
            }
        ));
        model.focus_window(WindowId(2)).unwrap();
        assert_eq!(
            model.window(WindowId(2)).unwrap().mode,
            WindowMode::Floating {
                rect: expected_rect,
                centered: expected_centered,
                topmost: expected_topmost,
                pinned: expected_pinned,
            }
        );

        // Toggle back to tiled cleanly after restore.
        model.toggle_floating().unwrap();
        assert_eq!(model.window(WindowId(2)).unwrap().mode, WindowMode::Tiling);
    }

    #[test]
    fn fullscreen_floating_window_preserves_geometry_and_supports_toggle_floating() {
        use motionwm::model::WindowMode;

        let mut model = setup(LayoutMode::EqualColumns, 2);
        model.focus_window(WindowId(2)).unwrap();
        model.toggle_floating().unwrap();
        model.resize_focused(ResizeAxis::Width, 10).unwrap();
        model.move_direction(Direction::Right).unwrap();

        let saved_mode = model.window(WindowId(2)).unwrap().mode;
        assert!(matches!(saved_mode, WindowMode::Floating { .. }));

        // Entering and exiting manager fullscreen preserves the customized floating bounds.
        model.toggle_fullscreen().unwrap();
        assert!(matches!(
            model.window(WindowId(2)).unwrap().mode,
            WindowMode::Fullscreen {
                previous_was_floating: true,
                floating: Some(_),
                ..
            }
        ));
        model.toggle_fullscreen().unwrap();
        assert_eq!(model.window(WindowId(2)).unwrap().mode, saved_mode);

        // Minimizing from fullscreen preserves the saved floating bounds across restore.
        model.toggle_fullscreen().unwrap();
        model.minimize_window(WindowId(2)).unwrap();
        model.focus_window(WindowId(2)).unwrap();
        assert_eq!(model.window(WindowId(2)).unwrap().mode, saved_mode);

        // Alt+T (toggle_floating) directly from manager fullscreen exits fullscreen and re-tiles.
        model.toggle_fullscreen().unwrap();
        model.toggle_floating().unwrap();
        assert_eq!(model.window(WindowId(2)).unwrap().mode, WindowMode::Tiling);
        assert!(placements(&model).iter().any(|p| p.window == WindowId(1)));
        assert!(placements(&model).iter().any(|p| p.window == WindowId(2)));

        // And Alt+T from a tiled fullscreen window exits fullscreen and floats it.
        model.toggle_fullscreen().unwrap();
        model.toggle_floating().unwrap();
        assert!(matches!(
            model.window(WindowId(2)).unwrap().mode,
            WindowMode::Floating { .. }
        ));
    }

    #[test]
    fn fullscreen_float_collision_and_dpi_swap_preserve_float_and_clear_minimum() {
        use motionwm::model::WindowMode;

        let mut model = WorkspaceModel::new(
            vec![
                MonitorSpec {
                    id: "low".into(),
                    monitor_rect: Rect::new(0, 0, 1000, 800),
                    work_rect: Rect::new(0, 0, 1000, 800),
                    dpi: 96,
                    inner_gap_logical_px: 0,
                    outer_gap_logical_px: 0,
                    initial_workspace: 1,
                },
                MonitorSpec {
                    id: "high".into(),
                    monitor_rect: Rect::new(1000, 0, 1000, 800),
                    work_rect: Rect::new(1000, 0, 1000, 800),
                    dpi: 192,
                    inner_gap_logical_px: 0,
                    outer_gap_logical_px: 0,
                    initial_workspace: 1,
                },
            ],
            0,
        )
        .unwrap();

        let custom = Rect::new(150, 120, 500, 360);
        model
            .open_window(WindowId(1), None, Some(0), Some(1), Some(custom))
            .unwrap();
        model.set_min_size(WindowId(1), Some((400, 300))).unwrap();
        model.toggle_fullscreen().unwrap();

        // Swapping workspaces across DPI must invalidate the stale physical minimum on the
        // saved fullscreen float.
        model.move_workspace(1).unwrap();
        assert_eq!(model.window(WindowId(1)).unwrap().monitor, 1);
        assert_eq!(model.window(WindowId(1)).unwrap().min_size, None);

        // Put another fullscreen window on monitor 0, then remove monitor 1: the colliding
        // previously-floating fullscreen window must demote back to Floating with its relocated
        // saved size rather than converting to Tiling.
        model
            .open_window(WindowId(2), None, Some(0), Some(1), None)
            .unwrap();
        model.focus_window(WindowId(2)).unwrap();
        model.toggle_fullscreen().unwrap();
        model.set_min_size(WindowId(1), Some((800, 600))).unwrap();

        model.remove_monitor(1).unwrap();
        let migrated = model.window(WindowId(1)).unwrap();
        assert_eq!(migrated.monitor, 0);
        assert_eq!(migrated.min_size, None);
        assert!(matches!(
            migrated.mode,
            WindowMode::Floating { rect, .. } if rect == custom
        ));
    }
}

#[test]
fn unified_resize_step_and_px_use_tiled_vs_floating_config_and_dpi() {
    let config = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0

        [input]
        tiled_resize_step = "10%"
        floating_resize_step = "80px"
        floating_move_step = "60px"
        "#,
    )
    .unwrap();
    let specs = vec![MonitorSpec {
        id: "hidpi".into(),
        monitor_rect: Rect::new(0, 0, 1800, 1200),
        work_rect: Rect::new(0, 0, 1800, 1200),
        dpi: 144, // 1.5x scaling
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    }];
    let mut model = WorkspaceModel::new(specs, 0).unwrap();
    model.follow_config(None, &config, false);

    // Two tiled windows: EqualColumns starts at 900px each; +10% tiled_resize_step => +180px.
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    model.focus_window(WindowId(1)).unwrap();
    assert_eq!(tile(&model, 1).width, 900);
    model.resize_step_focused(ResizeAxis::Width, true).unwrap();
    assert_eq!(tile(&model, 1).width, 1080);

    // Explicit logical pixel delta on tiled window: 60 logical px * 1.5 = 90 physical px.
    model.resize_px_focused(ResizeAxis::Width, 60).unwrap();
    assert_eq!(tile(&model, 1).width, 1170);

    // Floating window: uses floating_resize_step (80 logical px * 1.5 = 120 physical px).
    model
        .open_window(
            WindowId(3),
            None,
            Some(0),
            Some(1),
            Some(Rect::new(600, 400, 500, 400)),
        )
        .unwrap();
    model.resize_step_focused(ResizeAxis::Width, true).unwrap();
    assert_eq!(tile(&model, 3), Rect::new(540, 400, 620, 400));

    // Floating move step in logical px: 60 * 1.5 = 90 physical px.
    model.move_direction(Direction::Right).unwrap();
    assert_eq!(tile(&model, 3).x, 630);
    model.move_direction(Direction::Down).unwrap();
    assert_eq!(tile(&model, 3).y, 490);

    // Hot-reload via follow_config immediately updates step config and 100% edge-snap.
    let updated = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0

        [input]
        floating_resize_step = "10%"
        floating_move_step = "100%"
        "#,
    )
    .unwrap();
    model.follow_config(Some(&config.layout), &updated, false);
    model.resize_step_focused(ResizeAxis::Width, true).unwrap();
    assert_eq!(tile(&model, 3).width, 620 + 180);
    model.move_direction(Direction::Right).unwrap();
    assert_eq!(tile(&model, 3).x, 1800 - 800);
}

#[test]
fn cycle_size_and_column_width_work_on_floating_and_all_tiled_layouts() {
    use motionwm::model::ColumnChange;

    let config = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0

        [input]
        tiled_resize_presets = ["30%", "50%", "70%"]
        floating_resize_presets = ["400px", "600px", "800px"]
        "#,
    )
    .unwrap();
    let spec = MonitorSpec {
        id: "primary".into(),
        monitor_rect: Rect::new(0, 0, 1200, 800),
        work_rect: Rect::new(0, 0, 1200, 800),
        dpi: 96,
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };

    // EqualColumns + Floating
    let mut model = WorkspaceModel::new(vec![spec.clone()], 0).unwrap();
    model.follow_config(None, &config, false);
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    model.focus_window(WindowId(1)).unwrap();
    assert_eq!(tile(&model, 1).width, 600); // 50%
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 1).width, 840); // 70%
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 1).width, 360); // wraps to 30%
    model.change_column(ColumnChange::NextWidth);
    assert_eq!(tile(&model, 1).width, 600); // Win+Alt+W works on EqualColumns too

    // Min-size rollback on tiled preset cycle.
    model.set_min_size(WindowId(1), Some((500, 100))).unwrap();
    assert!(model.cycle_size_focused(ResizeAxis::Width, true).is_err());
    assert_eq!(tile(&model, 1).width, 600);

    // Floating presets cycle around center, wrap, and respect min_size & clamping.
    model
        .open_window(
            WindowId(3),
            None,
            Some(0),
            Some(1),
            Some(Rect::new(400, 200, 400, 300)),
        )
        .unwrap();
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 3).width, 600);
    assert_eq!(tile(&model, 3).x, 300); // centered around x=600
    model.change_column(ColumnChange::NextWidth); // Win+Alt+W works on floating windows
    assert_eq!(tile(&model, 3).width, 800);
    assert_eq!(tile(&model, 3).x, 200);
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 3).width, 400); // wraps to 400px
    model.set_min_size(WindowId(3), Some((550, 100))).unwrap();
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 3).width, 550); // clamped 400px preset -> 550
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 3).width, 600);
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 3).width, 800);
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 3).width, 550); // wraps to clamped minimum

    // VerticalStack
    let mut stack = WorkspaceModel::new(vec![spec.clone()], 0).unwrap();
    stack.follow_config(None, &config, false);
    stack
        .set_workspace_layout_mode(0, 1, LayoutMode::VerticalStack)
        .unwrap();
    stack
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    stack
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    stack.focus_window(WindowId(1)).unwrap();
    let initial_w = tile(&stack, 1).width;
    stack.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&stack, 1).width, 840); // 70%
    assert_ne!(tile(&stack, 1).width, initial_w);
    stack.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&stack, 1).width, 360); // 30%

    // Dwindle
    let mut dwindle = WorkspaceModel::new(vec![spec.clone()], 0).unwrap();
    dwindle.follow_config(None, &config, false);
    dwindle
        .set_workspace_layout_mode(0, 1, LayoutMode::Dwindle)
        .unwrap();
    dwindle
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    dwindle
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    dwindle.focus_window(WindowId(1)).unwrap();
    dwindle
        .cycle_size_focused(ResizeAxis::Width, false)
        .unwrap();
    assert_eq!(tile(&dwindle, 1).width, 840);
    dwindle.cycle_size_focused(ResizeAxis::Width, true).unwrap();
    assert_eq!(tile(&dwindle, 1).width, 600);

    // Scrolling (uses tiled_resize_presets when set)
    let mut scrolling = WorkspaceModel::new(vec![spec], 0).unwrap();
    scrolling.follow_config(None, &config, false);
    scrolling
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    scrolling
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    scrolling
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    scrolling.focus_window(WindowId(1)).unwrap();
    scrolling
        .cycle_size_focused(ResizeAxis::Width, false)
        .unwrap();
    assert_eq!(tile(&scrolling, 1).width, 840);
    scrolling.change_column(ColumnChange::PreviousWidth);
    assert_eq!(tile(&scrolling, 1).width, 600);
}

#[test]
fn close_pixel_presets_and_oversized_min_size_do_not_skip_or_shrink() {
    // Closely-spaced pixel presets on a 4K display must step cleanly without skipping or wrapping early.
    let uhd = MonitorSpec {
        id: "uhd".into(),
        monitor_rect: Rect::new(0, 0, 3840, 2160),
        work_rect: Rect::new(0, 0, 3840, 2160),
        dpi: 96,
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };
    let config = MotionConfig::from_toml_str(
        r#"
        [input]
        floating_resize_presets = ["640px", "650px", "660px"]
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![uhd.clone()], 0).unwrap();
    model.follow_config(None, &config, false);
    model
        .open_window(
            WindowId(1),
            None,
            Some(0),
            Some(1),
            Some(Rect::new(100, 100, 640, 500)),
        )
        .unwrap();
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 1).width, 650);
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 1).width, 660);
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&model, 1).width, 640);

    // A floating window whose app minimum exceeds the display usable span must not be shrunk below app_min.
    let small = MonitorSpec {
        id: "small".into(),
        monitor_rect: Rect::new(0, 0, 1024, 728),
        work_rect: Rect::new(0, 0, 1024, 728),
        dpi: 96,
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };
    let mut small_model = WorkspaceModel::new(vec![small], 0).unwrap();
    small_model.follow_config(None, &config, false);
    small_model
        .open_window(
            WindowId(1),
            None,
            Some(0),
            Some(1),
            Some(Rect::new(0, 0, 640, 900)),
        )
        .unwrap();
    small_model
        .set_min_size(WindowId(1), Some((400, 900)))
        .unwrap();
    small_model
        .cycle_size_focused(ResizeAxis::Height, false)
        .unwrap();
    assert_eq!(tile(&small_model, 1).height, 900);

    // Distinct floating presets 1px apart must cycle without being dropped by tolerance.
    let adjacent_cfg = MotionConfig::from_toml_str(
        r#"
        [input]
        floating_resize_presets = ["640px", "641px", "642px"]
        "#,
    )
    .unwrap();
    let mut adj = WorkspaceModel::new(vec![uhd.clone()], 0).unwrap();
    adj.follow_config(None, &adjacent_cfg, false);
    adj.open_window(
        WindowId(1),
        None,
        Some(0),
        Some(1),
        Some(Rect::new(100, 100, 640, 500)),
    )
    .unwrap();
    adj.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&adj, 1).width, 641);
    adj.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&adj, 1).width, 642);
    adj.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&adj, 1).width, 640);

    // Scrolling strip pixel presets include the physical strip gap and don't skip close 4K presets.
    let gapped = MonitorSpec {
        id: "gapped".into(),
        monitor_rect: Rect::new(0, 0, 1200, 800),
        work_rect: Rect::new(0, 0, 1200, 800),
        dpi: 96,
        inner_gap_logical_px: 100,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };
    let strip_cfg = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 100
        outer_logical_px = 0
        [input]
        tiled_resize_presets = ["600px", "800px"]
        "#,
    )
    .unwrap();
    let mut strip = WorkspaceModel::new(vec![gapped.clone()], 0).unwrap();
    strip.follow_config(None, &strip_cfg, false);
    strip
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    strip
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    strip
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    strip.focus_window(WindowId(1)).unwrap();
    strip.cycle_size_focused(ResizeAxis::Width, false).unwrap();
    assert_eq!(tile(&strip, 1).width, 600);

    // EqualColumns pixel resize uses distributable span (subtracting inter-window gap).
    let mut eq = WorkspaceModel::new(vec![gapped], 0).unwrap();
    eq.follow_config(None, &strip_cfg, false);
    eq.set_workspace_layout_mode(0, 1, LayoutMode::EqualColumns)
        .unwrap();
    eq.open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    eq.open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    eq.focus_window(WindowId(1)).unwrap();
    let before_w = tile(&eq, 1).width;
    eq.resize_px_focused(ResizeAxis::Width, 100).unwrap();
    assert_eq!(tile(&eq, 1).width, before_w + 100);

    // 4K scrolling strip close pixel presets don't skip 650px under legacy 50bps tolerance.
    let strip_4k_cfg = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0
        [input]
        tiled_resize_presets = ["640px", "650px", "660px"]
        "#,
    )
    .unwrap();
    let mut strip_4k = WorkspaceModel::new(vec![uhd], 0).unwrap();
    strip_4k.follow_config(None, &strip_4k_cfg, false);
    strip_4k
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    strip_4k
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    strip_4k
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    strip_4k.focus_window(WindowId(1)).unwrap();
    strip_4k
        .cycle_size_focused(ResizeAxis::Width, false)
        .unwrap();
    assert_eq!(tile(&strip_4k, 1).width, 640);
    strip_4k
        .cycle_size_focused(ResizeAxis::Width, false)
        .unwrap();
    assert_eq!(tile(&strip_4k, 1).width, 650);
    strip_4k
        .cycle_size_focused(ResizeAxis::Width, false)
        .unwrap();
    assert_eq!(tile(&strip_4k, 1).width, 660);

    // Small total tile weights after closing a grown neighbor must not stall backward preset cycling.
    let small_weight_spec = MonitorSpec {
        id: "wide".into(),
        monitor_rect: Rect::new(0, 0, 3000, 1000),
        work_rect: Rect::new(0, 0, 3000, 1000),
        dpi: 96,
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };
    let small_weight_cfg = MotionConfig::from_toml_str(
        r#"
        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0
        [input]
        tiled_resize_presets = ["30%", "50%", "70%"]
        "#,
    )
    .unwrap();
    let mut sw = WorkspaceModel::new(vec![small_weight_spec], 0).unwrap();
    sw.follow_config(None, &small_weight_cfg, false);
    sw.set_workspace_layout_mode(0, 1, LayoutMode::EqualColumns)
        .unwrap();
    for id in 1..=3 {
        sw.open_window(WindowId(id), None, Some(0), Some(1), None)
            .unwrap();
    }
    sw.focus_window(WindowId(1)).unwrap();
    sw.resize_focused(ResizeAxis::Width, 50).unwrap();
    sw.resize_px_focused(ResizeAxis::Width, 350).unwrap();
    sw.close_window(Some(WindowId(1))).unwrap();
    sw.focus_window(WindowId(2)).unwrap();
    let before = tile(&sw, 2).width;
    sw.cycle_size_focused(ResizeAxis::Width, true).unwrap();
    assert!(
        tile(&sw, 2).width < before,
        "backward preset cycle must shrink from {before}, got {}",
        tile(&sw, 2).width
    );
}

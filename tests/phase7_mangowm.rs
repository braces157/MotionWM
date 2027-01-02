use std::collections::HashMap;

use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::compat_ws::{
    BarStateSnapshot, CompatCommand, appearance_json, parse_compat_command, query_snapshot_json,
};
use motionwm::config::{Easing, GestureKind, GestureTrigger, LayoutStyle, MotionConfig};
use motionwm::layout::{
    Direction, MonitorSpec, Rect, ResizeAxis, TilePlacement, Visibility, VisibilityChange, WindowId,
};
use motionwm::model::{HandleFingerprint, LayoutMode, WorkspaceModel};
use motionwm::rules::{RuleEffects, RuleEngine, WindowIdentity};
use motionwm::win32::gestures::{TouchContact, TouchpadBounds, TouchpadRecognizer};
use motionwm::win32::hooks::AppEnterEvent;
use motionwm::win32::swallow::{
    BROKERED_SWALLOW_WINDOW_MS, BrokeredSwallowContext, ProcessEntry, SwallowMatch,
    TerminalCandidate, find_brokered_swallow_target, find_swallow_ancestor,
    is_brokered_or_detached_child, is_default_terminal_process,
};

fn monitor(id: &str, width: i32, height: i32, inner: u32, outer: u32) -> MonitorSpec {
    MonitorSpec {
        id: id.into(),
        monitor_rect: Rect::new(0, 0, width, height),
        work_rect: Rect::new(0, 0, width, height),
        dpi: 96,
        inner_gap_logical_px: inner,
        outer_gap_logical_px: outer,
        initial_workspace: 1,
    }
}

fn single_monitor_mode(mode: LayoutMode, count: u32) -> WorkspaceModel {
    let mut model = WorkspaceModel::new(vec![monitor("main", 1200, 800, 10, 10)], 0).unwrap();
    model.set_workspace_layout_mode(0, 1, mode).unwrap();
    for id in 1..=count {
        model
            .open_window(WindowId(id), None, Some(0), Some(1), None)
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
        .unwrap_or_else(|| panic!("window {id} not visible"))
        .rect
}

fn assert_valid_non_overlapping(tiles: &[TilePlacement], usable: Rect, label: &str) {
    for (i, t) in tiles.iter().enumerate() {
        let r = t.rect;
        assert!(
            !r.is_empty()
                && r.left() >= usable.left()
                && r.top() >= usable.top()
                && r.right() <= usable.right()
                && r.bottom() <= usable.bottom(),
            "{label}: tile {:?} out of usable bounds {usable:?}: {r:?}",
            t.window
        );
        for other in &tiles[i + 1..] {
            assert_ne!(t.window, other.window, "{label}: duplicate {:?}", t.window);
            assert!(
                !r.overlaps(other.rect),
                "{label}: overlap between {t:?} and {other:?}"
            );
        }
    }
}

#[test]
fn new_layouts_metadata_and_toggled_duals() {
    assert_eq!(LayoutMode::ALL.len(), 16);
    assert_eq!(LayoutMode::ALL.last(), Some(&LayoutMode::Monocle));

    for (mode, name, is_deck, is_master_stack) in [
        (LayoutMode::CenterTile, "center_tile", false, false),
        (LayoutMode::Spiral, "spiral", false, false),
        (LayoutMode::VerticalDeck, "vertical_deck", true, false),
        (LayoutMode::VerticalGrid, "vertical_grid", false, false),
        (LayoutMode::Tgmix, "tgmix", false, false),
        (LayoutMode::Deck, "deck", true, false),
        (LayoutMode::VerticalStack, "vertical_stack", false, true),
        (LayoutMode::HorizontalStack, "horizontal_stack", false, true),
        (
            LayoutMode::RightMainVerticalStack,
            "right_main_vertical_stack",
            false,
            true,
        ),
        (
            LayoutMode::BottomMainHorizontalStack,
            "bottom_main_horizontal_stack",
            false,
            true,
        ),
    ] {
        assert_eq!(mode.as_str(), name);
        assert_eq!(mode.is_deck(), is_deck, "{mode:?}.is_deck()");
        assert_eq!(
            mode.is_master_stack(),
            is_master_stack,
            "{mode:?}.is_master_stack()"
        );
    }

    for (start, expected) in [
        (LayoutMode::Deck, LayoutMode::VerticalDeck),
        (LayoutMode::VerticalDeck, LayoutMode::Deck),
        (LayoutMode::Grid, LayoutMode::VerticalGrid),
        (LayoutMode::VerticalGrid, LayoutMode::Grid),
        (LayoutMode::CenterTile, LayoutMode::Rows),
        (LayoutMode::Spiral, LayoutMode::Rows),
        (LayoutMode::Tgmix, LayoutMode::Rows),
    ] {
        let mut model = single_monitor_mode(start, 2);
        model.toggle_split_axis();
        assert_eq!(
            model.workspace_layout_mode(0, 1),
            Some(expected),
            "{start:?}.toggled()"
        );
    }
}

#[test]
fn new_layouts_geometry_one_through_six_tiles() {
    let usable = Rect::new(10, 10, 1180, 780);
    let new_modes = [
        LayoutMode::CenterTile,
        LayoutMode::Spiral,
        LayoutMode::VerticalDeck,
        LayoutMode::VerticalGrid,
        LayoutMode::Tgmix,
    ];

    for mode in new_modes {
        for count in 1..=6 {
            let model = single_monitor_mode(mode, count);
            let tiles = placements(&model);
            let expected_visible = match mode {
                LayoutMode::VerticalDeck => count.min(2) as usize,
                _ => count as usize,
            };
            assert_eq!(tiles.len(), expected_visible, "{mode:?} count={count}");
            assert_valid_non_overlapping(&tiles, usable, &format!("{mode:?} count={count}"));
            if count == 1 {
                assert_eq!(tiles[0].rect, usable, "{mode:?} single tile");
            }
        }
    }

    // CenterTile: 3-column layout with master centered when count >= 3.
    let ct5 = single_monitor_mode(LayoutMode::CenterTile, 5);
    let c1 = tile(&ct5, 1);
    let c2 = tile(&ct5, 2);
    let c3 = tile(&ct5, 3);
    let c4 = tile(&ct5, 4);
    let c5 = tile(&ct5, 5);
    assert!(c2.right() < c1.left() && c1.right() < c4.left());
    assert_eq!(c2.x, c3.x);
    assert!(c2.bottom() < c3.top());
    assert_eq!(c4.x, c5.x);
    assert!(c4.bottom() < c5.top());
    assert_eq!(c1.height, usable.height);

    // Spiral: clockwise 4-way Fibonacci cuts (left -> top -> right -> bottom -> left -> right).
    let sp6 = single_monitor_mode(LayoutMode::Spiral, 6);
    let [s1, s2, s3, s4, s5, s6] = [1, 2, 3, 4, 5, 6].map(|id| tile(&sp6, id));
    assert!(s1.right() < s2.left() && s1.height == usable.height);
    assert!(s2.bottom() + 10 == s3.top() && s2.right() == s3.right());
    assert_eq!(s2.left(), s4.left());
    assert!(s4.right() < s3.left() && s4.bottom() == s3.bottom());
    assert_eq!(s5.top(), s2.bottom() + 10);
    assert!(s5.bottom() < s4.top() && s6.bottom() < s4.top());
    assert!(s5.right() < s6.left() && s6.right() == s4.right());

    // VerticalDeck: top master + bottom active deck card, tab bars, and cycle_stack.
    let mut vd = single_monitor_mode(LayoutMode::VerticalDeck, 4);
    let cfg = MotionConfig::from_toml_str(
        "[layout]\ndeck_tabs = true\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10\n",
    )
    .unwrap();
    vd.configure_profiles(&cfg, true);
    let top = tile(&vd, 1);
    let active_card = tile(&vd, 4);
    assert!(top.bottom() < active_card.top());
    assert_eq!(top.width, usable.width);
    assert_eq!(
        vd.tab_members(WindowId(4)),
        vec![WindowId(4), WindowId(2), WindowId(3)]
    );
    assert!(vd.stack_bar_height(WindowId(4)) > 0);
    assert!(vd.stack_bar_height(WindowId(1)) == 0);
    vd.focus_window(WindowId(4)).unwrap();
    vd.cycle_stack(false).unwrap();
    assert_eq!(vd.focused_window(), Some(WindowId(2)));
    assert_eq!(tile(&vd, 2), active_card);
    vd.cycle_stack(false).unwrap();
    assert_eq!(vd.focused_window(), Some(WindowId(3)));
    vd.cycle_stack(true).unwrap();
    assert_eq!(vd.focused_window(), Some(WindowId(2)));
    assert_eq!(placements(&vd).len(), 2);

    let no_tabs_cfg = MotionConfig::from_toml_str("[layout]\ndeck_tabs = false\n").unwrap();
    vd.configure_profiles(&no_tabs_cfg, true);
    assert!(vd.tab_members(WindowId(2)).is_empty());
    assert_eq!(vd.stack_bar_height(WindowId(2)), 0);

    // VerticalGrid: column-major layout (5 tiles -> col 0 has [1, 2, 3], col 1 has [4, 5]).
    let vg5 = single_monitor_mode(LayoutMode::VerticalGrid, 5);
    let [v1, v2, v3, v4, v5] = [1, 2, 3, 4, 5].map(|id| tile(&vg5, id));
    assert_eq!(v1.x, v2.x);
    assert_eq!(v2.x, v3.x);
    assert!(v1.bottom() < v2.top() && v2.bottom() < v3.top());
    assert_eq!(v4.x, v5.x);
    assert!(v4.bottom() < v5.top());
    assert!(v1.right() < v4.left());

    // Tgmix: master-stack at <= 3 tiles, Grid at >= 4 tiles.
    for count in 1..=3 {
        let tg = single_monitor_mode(LayoutMode::Tgmix, count);
        let vs = single_monitor_mode(LayoutMode::VerticalStack, count);
        assert_eq!(placements(&tg), placements(&vs), "Tgmix count={count}");
    }
    for count in 4..=6 {
        let tg = single_monitor_mode(LayoutMode::Tgmix, count);
        let gr = single_monitor_mode(LayoutMode::Grid, count);
        assert_eq!(placements(&tg), placements(&gr), "Tgmix count={count}");
    }
}

#[test]
fn new_layouts_keyboard_resize_and_edge_drag() {
    // CenterTile: width grows centered master symmetrically; height resizes right stack.
    let mut ct = single_monitor_mode(LayoutMode::CenterTile, 4);
    let c1_before = tile(&ct, 1);
    ct.focus_window(WindowId(1)).unwrap();
    ct.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert!(tile(&ct, 1).width > c1_before.width);
    let c3_before = tile(&ct, 3);
    ct.focus_window(WindowId(3)).unwrap();
    ct.resize_focused(ResizeAxis::Height, 10).unwrap();
    assert!(tile(&ct, 3).height > c3_before.height);
    let ct_drag_from = tile(&ct, 2).right();
    ct.drag_edge(WindowId(2), Direction::Right, ct_drag_from + 40);
    assert!(tile(&ct, 2).right() > ct_drag_from);

    // Spiral: width grows tile 1; dragging right edge moves seam.
    let mut sp = single_monitor_mode(LayoutMode::Spiral, 4);
    let s1_before = tile(&sp, 1);
    sp.focus_window(WindowId(1)).unwrap();
    sp.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert!(tile(&sp, 1).width > s1_before.width);
    let sp_from = tile(&sp, 1).right();
    sp.drag_edge(WindowId(1), Direction::Right, sp_from - 50);
    assert!(tile(&sp, 1).right() < sp_from);

    // VerticalDeck: height resizes master vs deck; dragging bottom edge moves seam.
    let mut vd = single_monitor_mode(LayoutMode::VerticalDeck, 3);
    let vd1_before = tile(&vd, 1);
    vd.focus_window(WindowId(1)).unwrap();
    vd.resize_focused(ResizeAxis::Height, 10).unwrap();
    assert!(tile(&vd, 1).height > vd1_before.height);
    let vd_from = tile(&vd, 1).bottom();
    vd.drag_edge(WindowId(1), Direction::Down, vd_from - 60);
    assert!(tile(&vd, 1).bottom() < vd_from);

    // VerticalGrid: height resizes row within column; dragging bottom edge moves seam.
    let mut vg = single_monitor_mode(LayoutMode::VerticalGrid, 4);
    let vg1_before = tile(&vg, 1);
    vg.focus_window(WindowId(1)).unwrap();
    vg.resize_focused(ResizeAxis::Height, 10).unwrap();
    assert!(tile(&vg, 1).height > vg1_before.height);
    let vg_from = tile(&vg, 1).bottom();
    vg.drag_edge(WindowId(1), Direction::Down, vg_from - 40);
    assert!(tile(&vg, 1).bottom() < vg_from);

    // Tgmix: width resizes master at 3 tiles and row column width at 4 tiles.
    let mut tg3 = single_monitor_mode(LayoutMode::Tgmix, 3);
    let t3_before = tile(&tg3, 1);
    tg3.focus_window(WindowId(1)).unwrap();
    tg3.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert!(tile(&tg3, 1).width > t3_before.width);
    let mut tg4 = single_monitor_mode(LayoutMode::Tgmix, 4);
    let t4_before = tile(&tg4, 1);
    tg4.focus_window(WindowId(1)).unwrap();
    tg4.resize_focused(ResizeAxis::Width, 10).unwrap();
    assert!(tile(&tg4, 1).width > t4_before.width);
    let tg_from = tile(&tg4, 1).right();
    tg4.drag_edge(WindowId(1), Direction::Right, tg_from - 50);
    assert!(tile(&tg4, 1).right() < tg_from);
}

#[test]
fn master_stack_config_validation_and_per_tag_overrides() {
    let defaults = MotionConfig::from_toml_str("").unwrap();
    assert_eq!(defaults.layout.default_nmaster, 1);
    assert_eq!(defaults.layout.default_mfact, 50);
    assert!(!defaults.layout.new_is_master);
    assert!(!defaults.layout.swallow_enabled);

    for valid in [
        "[layout]\ndefault_nmaster = 1\ndefault_mfact = 10",
        "[layout]\ndefault_nmaster = 8\ndefault_mfact = 90",
    ] {
        assert!(MotionConfig::from_toml_str(valid).is_ok(), "{valid}");
    }

    for invalid in [
        "[layout]\ndefault_nmaster = 0",
        "[layout]\ndefault_nmaster = 9",
        "[layout]\ndefault_mfact = 9",
        "[layout]\ndefault_mfact = 91",
        "[[workspaces]]\nname = \"w\"\nworkspace = 1\nnmaster = 0",
        "[[workspaces]]\nname = \"w\"\nworkspace = 1\nnmaster = 9",
        "[[workspaces]]\nname = \"w\"\nworkspace = 1\nmfact = 9",
        "[[workspaces]]\nname = \"w\"\nworkspace = 1\nmfact = 91",
        "[[tag_rules]]\ntag = 1\nnmaster = 0",
        "[[tag_rules]]\ntag = 1\nnmaster = 9",
        "[[tag_rules]]\ntag = 1\nmfact = 9",
        "[[tag_rules]]\ntag = 1\nmfact = 91",
    ] {
        assert!(
            MotionConfig::from_toml_str(invalid).is_err(),
            "expected error for:\n{invalid}"
        );
    }

    // Per-workspace override in Hyprland style.
    let ws_cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "hyprland"
        default_mode = "vertical_stack"
        default_nmaster = 1
        default_mfact = 50
        new_is_master = false

        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0

        [[workspaces]]
        name = "dev"
        monitor = 0
        workspace = 2
        nmaster = 2
        mfact = 65
        new_is_master = true
        "#,
    )
    .unwrap();
    let mut ws_model = WorkspaceModel::new(vec![monitor("m0", 1000, 800, 0, 0)], 0).unwrap();
    ws_model.follow_config(None, &ws_cfg, false);
    assert_eq!(ws_model.master_count(0), 1);
    ws_model.switch_workspace(Some(0), 2).unwrap();
    assert_eq!(ws_model.master_count(0), 2);
    for id in 1..=3 {
        ws_model
            .open_window(WindowId(id), None, Some(0), Some(2), None)
            .unwrap();
    }
    // new_is_master inserts 3, 2, 1 so masters are [3, 2] at 65% width (650 px).
    assert_eq!(tile(&ws_model, 3).width, 650);
    assert_eq!(tile(&ws_model, 2).width, 650);
    assert_eq!(tile(&ws_model, 1).width, 350);

    // Per-tag override in Tags style.
    let tag_cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "tags"
        default_mode = "vertical_stack"
        default_nmaster = 1
        default_mfact = 50

        [gaps]
        inner_logical_px = 0
        outer_logical_px = 0

        [[tag_rules]]
        tag = 2
        nmaster = 2
        mfact = 60
        new_is_master = true
        "#,
    )
    .unwrap();
    assert_eq!(tag_cfg.layout.style, LayoutStyle::Tags);
    let mut tag_model = WorkspaceModel::new(vec![monitor("m0", 1000, 800, 0, 0)], 0).unwrap();
    tag_model.follow_config(None, &tag_cfg, false);
    assert_eq!(tag_model.master_count(0), 1);
    tag_model.view_tag(Some(0), 2).unwrap();
    assert_eq!(tag_model.master_count(0), 2);
    for id in 1..=3 {
        tag_model
            .open_window(WindowId(id), None, Some(0), Some(2), None)
            .unwrap();
    }
    assert_eq!(tile(&tag_model, 3).width, 600);
    assert_eq!(tile(&tag_model, 2).width, 600);
    assert_eq!(tile(&tag_model, 1).width, 400);
}

#[test]
fn master_stack_runtime_commands_swap_master_and_save_load() {
    let mut model = single_monitor_mode(LayoutMode::VerticalStack, 4);
    assert_eq!(model.master_count(0), 1);

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::AdjustMasterCount { delta: 1 },
        1,
    )
    .unwrap();
    assert_eq!(model.master_count(0), 2);
    let m1 = tile(&model, 1);
    let m2 = tile(&model, 2);
    assert_eq!(m1.x, m2.x);
    assert!(m1.bottom() < m2.top());

    // swap_master with nmaster == 2: focused on slot 0 (1) swaps with first stack slot (3), not slot 1 (2).
    model.focus_window(WindowId(1)).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::SwapMaster, 2).unwrap();
    assert_eq!(tile(&model, 3), m1);
    assert_eq!(tile(&model, 2), m2);
    // Focused on second master (2) swaps with slot 0 (now 3).
    model.focus_window(WindowId(2)).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::SwapMaster, 3).unwrap();
    assert_eq!(tile(&model, 2), m1);
    assert_eq!(tile(&model, 3), m2);

    // save-layout / load-layout preserves nmaster.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::SaveLayout, 4).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::SetMasterCount { count: 4 }, 5)
        .unwrap();
    assert_eq!(model.master_count(0), 4);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::AdjustMasterCount { delta: 10 },
        6,
    )
    .unwrap();
    assert_eq!(model.master_count(0), 8);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::AdjustMasterCount { delta: -1 },
        7,
    )
    .unwrap();
    assert_eq!(model.master_count(0), 7);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::AdjustMasterCount { delta: -20 },
        8,
    )
    .unwrap();
    assert_eq!(model.master_count(0), 1);

    CommandDispatcher::dispatch(&mut model, ManagerCommand::LoadLayout, 9).unwrap();
    assert_eq!(model.master_count(0), 2);
    assert_eq!(tile(&model, 2), m1);
    assert_eq!(tile(&model, 3), m2);
}

#[test]
fn new_is_master_inserts_at_slot_zero_without_reordering_tag_union() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "tags"
        default_mode = "equal_columns"
        new_is_master = true
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("m0", 1200, 800, 0, 0)], 0).unwrap();
    model.follow_config(None, &cfg, false);

    // Open 1, 2, 3 on tag 1 -> slot order [3, 2, 1].
    for id in 1..=3 {
        model
            .open_window(WindowId(id), None, Some(0), Some(1), None)
            .unwrap();
    }
    let tag1_order: Vec<u32> = placements(&model).iter().map(|p| p.window.0).collect();
    assert_eq!(tag1_order, vec![3, 2, 1]);

    // Open 4, 5 on tag 2 -> slot order [5, 4].
    model.view_tag(Some(0), 2).unwrap();
    for id in 4..=5 {
        model
            .open_window(WindowId(id), None, Some(0), Some(2), None)
            .unwrap();
    }
    let tag2_order: Vec<u32> = placements(&model).iter().map(|p| p.window.0).collect();
    assert_eq!(tag2_order, vec![5, 4]);

    // Toggling tag 1 into view keeps tag 2's [5, 4] ahead of tag 1's [3, 2, 1] without reversing.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 1,
        },
        1,
    )
    .unwrap();
    let union_order: Vec<u32> = placements(&model).iter().map(|p| p.window.0).collect();
    assert_eq!(union_order, vec![5, 4, 3, 2, 1]);
}

#[test]
fn extended_rules_parse_validate_merge_and_initial_column_share() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [[rules]]
        name = "term-primary"
        process_equals = "wezterm-gui"
        action = "tile"
        opacity = 85
        no_border = true
        hide_title_bars = true
        width = "60%"
        height = "500px"
        scroller_proportion = 40
        start_fullscreen = true
        silent = true
        is_terminal = true

        [[rules]]
        name = "term-secondary"
        process_equals = "wezterm-gui"
        title_contains = "Overlay"
        action = "tile"
        opacity = 95
        hide_title_bars = false
        scroller_proportion = 75
        start_fake_fullscreen = true
        no_swallow = true
        "#,
    )
    .unwrap();
    let engine = RuleEngine::with_builtin_defaults(cfg.rules.clone()).unwrap();

    let id = WindowIdentity {
        process_name: "wezterm-gui".into(),
        title: "Overlay Shell".into(),
        is_resizable: true,
        ..Default::default()
    };
    let effects = engine.effects(&id);
    // First matching rule wins for Option fields; booleans OR across matching rules.
    assert_eq!(effects.opacity, Some(85));
    assert_eq!(effects.hide_title_bars, Some(true));
    assert_eq!(
        effects.width,
        Some(motionwm::config::SizeAmount::Percent(6_000))
    );
    assert_eq!(
        effects.height,
        Some(motionwm::config::SizeAmount::Pixels(500))
    );
    assert_eq!(effects.scroller_proportion.map(|p| p.share()), Some(4_000));
    assert!(effects.no_border);
    assert!(effects.start_fullscreen);
    assert!(effects.start_fake_fullscreen);
    assert!(effects.silent);
    assert!(effects.is_terminal);
    assert!(effects.no_swallow);
    assert_ne!(effects, RuleEffects::default());

    for valid in [
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nopacity=10\nscroller_proportion=10",
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nopacity=100\nscroller_proportion=100",
    ] {
        assert!(MotionConfig::from_toml_str(valid).is_ok(), "{valid}");
    }
    for invalid in [
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nopacity=9",
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nopacity=101",
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nscroller_proportion=9",
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nscroller_proportion=101",
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nwidth=\"0px\"",
        "[[rules]]\nname=\"r\"\nprocess_equals=\"a\"\naction=\"tile\"\nheight=\"101%\"",
    ] {
        assert!(
            MotionConfig::from_toml_str(invalid).is_err(),
            "expected error for:\n{invalid}"
        );
    }

    // set_initial_column_share sets scrolling column width directly (35% of 1000 = 350 px).
    let mut model = WorkspaceModel::new(vec![monitor("m0", 1000, 800, 0, 0)], 0).unwrap();
    model
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    model.set_initial_column_share(WindowId(1), 3_500);
    assert_eq!(tile(&model, 1).width, 350);
}

#[test]
fn fake_fullscreen_toggle_snapshot_and_close_cleanup() {
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 2);
    let rect_before = tile(&model, 2);
    assert!(!model.is_fake_fullscreen(WindowId(2)));
    assert!(model.set_fake_fullscreen(WindowId(999), true).is_err());

    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFakeFullscreen, 1).unwrap();
    assert!(model.is_fake_fullscreen(WindowId(2)));
    assert_eq!(tile(&model, 2), rect_before);

    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let windows = snap.windows_json();
    let list = windows["windows"].as_array().unwrap();
    let w1 = list.iter().find(|w| w["id"] == "win-1").unwrap();
    let w2 = list.iter().find(|w| w["id"] == "win-2").unwrap();
    assert_eq!(w1["isFakeFullscreen"], false);
    assert_eq!(w2["isFakeFullscreen"], true);

    // Toggle off via direct command.
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFakeFullscreen, 2).unwrap();
    assert!(!model.is_fake_fullscreen(WindowId(2)));

    // Enable via set_fake_fullscreen and confirm CloseWindow cleans up state.
    model.set_fake_fullscreen(WindowId(2), true).unwrap();
    assert!(model.is_fake_fullscreen(WindowId(2)));
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        3,
    )
    .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    assert!(!model.is_fake_fullscreen(WindowId(2)));
}

#[test]
fn swallow_replaces_slot_and_close_child_restores_exact_slot() {
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 2);
    let term_slot = tile(&model, 1);
    let neighbor_slot = tile(&model, 2);

    model
        .open_window(WindowId(3), None, Some(0), Some(1), None)
        .unwrap();
    let tr = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SwallowWindow {
            terminal: WindowId(1),
            child: WindowId(3),
        },
        1,
    )
    .unwrap();

    assert!(model.is_swallowed(WindowId(1)));
    assert_eq!(model.swallow_parent_of(WindowId(3)), Some(WindowId(1)));
    assert!(
        tr.visibility_changes.contains(&VisibilityChange {
            window: WindowId(1),
            before: Visibility::Visible,
            after: Visibility::Hidden,
        }),
        "expected Hide for terminal 1, got {:?}",
        tr.visibility_changes
    );
    assert_eq!(tile(&model, 3), term_slot);
    assert_eq!(tile(&model, 2), neighbor_slot);
    assert_eq!(placements(&model).len(), 2);

    let close_tr = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(3)),
        },
        2,
    )
    .unwrap();
    assert!(!model.is_swallowed(WindowId(1)));
    assert_eq!(model.swallow_parent_of(WindowId(3)), None);
    assert!(
        close_tr.visibility_changes.contains(&VisibilityChange {
            window: WindowId(1),
            before: Visibility::Hidden,
            after: Visibility::Visible,
        }),
        "expected Show for terminal 1, got {:?}",
        close_tr.visibility_changes
    );
    assert_eq!(close_tr.focused_window_after, Some(WindowId(1)));
    assert_eq!(tile(&model, 1), term_slot);
    assert_eq!(tile(&model, 2), neighbor_slot);
}

#[test]
fn swallow_chained_and_unswallow_all() {
    // Chained swallowing A (1) -> B (2) -> C (3), unwound by closing C then B.
    let usable = Rect::new(10, 10, 1180, 780);
    let mut chain = single_monitor_mode(LayoutMode::EqualColumns, 1);
    chain
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    chain.swallow_window(WindowId(1), WindowId(2)).unwrap();
    assert!(chain.is_swallowed(WindowId(1)));
    assert_eq!(chain.swallow_parent_of(WindowId(2)), Some(WindowId(1)));
    assert_eq!(tile(&chain, 2), usable);

    chain
        .open_window(WindowId(3), None, Some(0), Some(1), None)
        .unwrap();
    chain.swallow_window(WindowId(2), WindowId(3)).unwrap();
    assert!(chain.is_swallowed(WindowId(1)));
    assert!(chain.is_swallowed(WindowId(2)));
    assert_eq!(chain.swallow_parent_of(WindowId(3)), Some(WindowId(2)));
    assert_eq!(placements(&chain).len(), 1);
    assert_eq!(tile(&chain, 3), usable);

    chain.close_window(Some(WindowId(3))).unwrap();
    assert!(chain.is_swallowed(WindowId(1)));
    assert!(!chain.is_swallowed(WindowId(2)));
    assert_eq!(chain.focused_window(), Some(WindowId(2)));
    assert_eq!(tile(&chain, 2), usable);

    chain.close_window(Some(WindowId(2))).unwrap();
    assert!(!chain.is_swallowed(WindowId(1)));
    assert_eq!(chain.focused_window(), Some(WindowId(1)));
    assert_eq!(tile(&chain, 1), usable);

    // Independent pairs restored by unswallow_all().
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 0);
    model
        .open_window(WindowId(10), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(20), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(11), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(21), None, Some(0), Some(1), None)
        .unwrap();
    model.swallow_window(WindowId(10), WindowId(11)).unwrap();
    model.swallow_window(WindowId(20), WindowId(21)).unwrap();
    assert!(model.is_swallowed(WindowId(10)) && model.is_swallowed(WindowId(20)));

    let mut restored = model.unswallow_all();
    restored.sort_by_key(|w| w.0);
    assert_eq!(restored, vec![WindowId(10), WindowId(20)]);
    assert!(!model.is_swallowed(WindowId(10)));
    assert!(!model.is_swallowed(WindowId(20)));
    assert_eq!(model.swallow_parent_of(WindowId(11)), None);
    assert_eq!(model.swallow_parent_of(WindowId(21)), None);
    let visible_ids: Vec<u32> = placements(&model).iter().map(|p| p.window.0).collect();
    assert!(
        visible_ids.contains(&10)
            && visible_ids.contains(&11)
            && visible_ids.contains(&20)
            && visible_ids.contains(&21)
    );
}

#[test]
fn unswallow_in_tags_mode_migrates_tags_and_monitor_without_duplication() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "tags"
        default_mode = "equal_columns"
        "#,
    )
    .unwrap();
    let specs = vec![
        monitor("m0", 1200, 800, 0, 0),
        MonitorSpec {
            id: "m1".into(),
            monitor_rect: Rect::new(1200, 0, 1200, 800),
            work_rect: Rect::new(1200, 0, 1200, 800),
            dpi: 96,
            inner_gap_logical_px: 0,
            outer_gap_logical_px: 0,
            initial_workspace: 1,
        },
    ];
    let mut model = WorkspaceModel::new(specs, 0).unwrap();
    model.follow_config(None, &cfg, false);

    // Terminal 1 opens on monitor 0, tag 1; child 2 swallows it.
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    model.swallow_window(WindowId(1), WindowId(2)).unwrap();

    // Move child 2 to tag 2 and follow; close child 2 -> terminal 1 must live ONLY on tag 2.
    model
        .move_and_follow(Some(WindowId(2)), Some(0), 2)
        .unwrap();
    model.close_window(Some(WindowId(2))).unwrap();
    assert!(!model.is_swallowed(WindowId(1)));
    assert_eq!(
        model.window_tags(WindowId(1)).map(|m| m.to_vec()),
        Some(vec![2])
    );
    assert!(placements(&model).iter().any(|p| p.window == WindowId(1)));
    model.view_tag(Some(0), 1).unwrap();
    assert!(
        !placements(&model).iter().any(|p| p.window == WindowId(1)),
        "terminal 1 must not be duplicated onto stale tag 1"
    );

    // Now test cross-monitor move before unswallow_all().
    model.view_tag(Some(0), 2).unwrap();
    model
        .open_window(WindowId(3), None, Some(0), Some(2), None)
        .unwrap();
    model.swallow_window(WindowId(1), WindowId(3)).unwrap();
    model
        .move_and_follow(Some(WindowId(3)), Some(1), 3)
        .unwrap();
    let restored = model.unswallow_all();
    assert_eq!(restored, vec![WindowId(1)]);
    assert_eq!(
        model.window(WindowId(1)).map(|w| (w.monitor, w.workspace)),
        Some((1, 3))
    );
    assert_eq!(
        model.window_tags(WindowId(1)).map(|m| m.to_vec()),
        Some(vec![3])
    );
    // Monitor 0 tag 2 must no longer contain terminal 1.
    model.view_tag(Some(0), 2).unwrap();
    let m0_ids: Vec<WindowId> = placements(&model)
        .into_iter()
        .filter(|p| p.monitor == 0)
        .map(|p| p.window)
        .collect();
    assert!(!m0_ids.contains(&WindowId(1)));
}

#[test]
fn find_swallow_ancestor_multihop_and_pid_reuse_rejection() {
    assert!(is_default_terminal_process("WindowsTerminal.exe"));
    assert!(is_default_terminal_process("pwsh"));
    assert!(!is_default_terminal_process("mpv.exe"));

    let entry = |pid, parent_pid, exe_name: &str, creation_time| {
        (
            pid,
            ProcessEntry {
                pid,
                parent_pid,
                exe_name: exe_name.to_owned(),
                creation_time,
            },
        )
    };
    let procs: HashMap<u32, ProcessEntry> = [
        entry(10, 1, "WindowsTerminal.exe", 100),
        entry(20, 10, "OpenConsole.exe", 200),
        entry(30, 20, "pwsh.exe", 300),
        entry(40, 30, "mpv.exe", 400),
    ]
    .into_iter()
    .collect();
    let cand = [TerminalCandidate {
        window: WindowId(77),
        pid: 10,
        process_name: "WindowsTerminal.exe".to_owned(),
        creation_time: 100,
        explicit_terminal_rule: false,
    }];
    assert_eq!(find_swallow_ancestor(40, &procs, &cand), Some(WindowId(77)));

    // PID reuse: parent created after child must be rejected.
    let reused: HashMap<u32, ProcessEntry> = [
        entry(10, 1, "WindowsTerminal.exe", 500),
        entry(20, 10, "OpenConsole.exe", 200),
        entry(30, 20, "pwsh.exe", 300),
        entry(40, 30, "mpv.exe", 400),
    ]
    .into_iter()
    .collect();
    assert_eq!(find_swallow_ancestor(40, &reused, &cand), None);

    // Candidate window creation time newer than child also rejected.
    let newer_cand = [TerminalCandidate {
        window: WindowId(77),
        pid: 10,
        process_name: "WindowsTerminal.exe".to_owned(),
        creation_time: 900,
        explicit_terminal_rule: false,
    }];
    assert_eq!(find_swallow_ancestor(40, &procs, &newer_cand), None);

    // Custom non-default process only matches when explicit_terminal_rule = true.
    let custom_procs: HashMap<u32, ProcessEntry> = [
        entry(100, 1, "custom-shell.exe", 50),
        entry(200, 100, "zathura.exe", 100),
    ]
    .into_iter()
    .collect();
    let implicit = [TerminalCandidate {
        window: WindowId(9),
        pid: 100,
        process_name: "custom-shell.exe".to_owned(),
        creation_time: 50,
        explicit_terminal_rule: false,
    }];
    let explicit = [TerminalCandidate {
        explicit_terminal_rule: true,
        ..implicit[0].clone()
    }];
    assert_eq!(find_swallow_ancestor(200, &custom_procs, &implicit), None);
    assert_eq!(
        find_swallow_ancestor(200, &custom_procs, &explicit),
        Some(WindowId(9))
    );
}

#[test]
fn custom_cubic_bezier_parsing_validation_roundtrip_and_overshoot() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [motion]
        window_easing = "cubic-bezier(0.34, 1.56, 0.64, 1)"
        workspace_easing = "bezier(0.25, 0.1, 0.25, 1)"
        "#,
    )
    .unwrap();
    let spring = Easing::bezier(0.34, 1.56, 0.64, 1.0).unwrap();
    let ease = Easing::bezier(0.25, 0.1, 0.25, 1.0).unwrap();
    assert_eq!(cfg.motion.window_easing, spring);
    assert_eq!(cfg.motion.workspace_easing, ease);

    let array_cfg = MotionConfig::from_toml_str(
        r#"
        [motion]
        window_easing = [0.25, 0.1, 0.25, 1.0]
        "#,
    )
    .unwrap();
    assert_eq!(array_cfg.motion.window_easing, ease);

    // Serialization round-trip.
    let serialized = toml::to_string(&cfg.motion).unwrap();
    let reparsed: motionwm::config::MotionSection = toml::from_str(&serialized).unwrap();
    assert_eq!(reparsed.window_easing, spring);
    assert_eq!(reparsed.workspace_easing, ease);
    assert_eq!(Easing::parse_str(&spring.to_string()).unwrap(), spring);

    // Invalid curves rejected.
    for invalid in [
        r#"[motion]
window_easing = "cubic-bezier(-0.1, 0.0, 0.5, 1.0)""#,
        r#"[motion]
window_easing = "cubic-bezier(0.2, 0.0, 1.1, 1.0)""#,
        r#"[motion]
window_easing = "cubic-bezier(0.2, 3.1, 0.5, 1.0)""#,
        r#"[motion]
window_easing = "cubic-bezier(0.2, -2.1, 0.5, 1.0)""#,
        r#"[motion]
window_easing = [0.25, 0.1, 0.25]"#,
        r#"[motion]
window_easing = [0.25, 0.1, 0.25, 1.0, 0.5]"#,
    ] {
        assert!(
            MotionConfig::from_toml_str(invalid).is_err(),
            "expected error for:\n{invalid}"
        );
    }

    // Overshoot check on springy curve, boundedness on standard ease curve.
    assert_eq!(spring.sample(0.0), 0.0);
    assert_eq!(spring.sample(1.0), 1.0);
    let max_spring = (1..=20)
        .map(|i| spring.sample(i as f64 / 20.0))
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        max_spring > 1.05,
        "expected cubic-bezier(0.34, 1.56, 0.64, 1) to overshoot 1.0, got {max_spring}"
    );
    for i in 0..=20 {
        let v = ease.sample(i as f64 / 20.0);
        assert!((0.0..=1.0).contains(&v), "ease sample out of [0,1]: {v}");
    }
}

#[test]
fn exec_once_and_gestures_config_validation() {
    let valid = MotionConfig::from_toml_str(
        r#"
        exec_once = ["notepad.exe", "wt.exe -p PowerShell"]

        [gestures]
        enabled = true
        swipe_threshold_percent = 18
        cooldown_ms = 300

        [gestures.bindings]
        "3:left" = "focus --next-workspace"
        "3:right" = "focus --prev-workspace"
        "4:up" = "toggle-overview"
        "4:down" = "toggle-monocle"
        "3:pinch_in" = "inc-nmaster"
        "4:pinch_out" = "dec-nmaster"
        "#,
    )
    .unwrap();
    assert_eq!(valid.exec_once.len(), 2);
    assert!(valid.gestures.enabled);
    assert_eq!(valid.gestures.bindings.len(), 6);

    for invalid in [
        r#"exec_once = [""]"#,
        r#"exec_once = ["startup.bat"]"#,
        r#"exec_once = ["C:\\scripts\\init.cmd"]"#,
        r#"exec_once = ["a.exe ; b.exe"]"#,
        "[gestures]\nswipe_threshold_percent = 4",
        "[gestures]\nswipe_threshold_percent = 61",
        "[gestures]\ncooldown_ms = 49",
        "[gestures]\ncooldown_ms = 2001",
        "[gestures.bindings]\n\"2:left\" = \"toggle-monocle\"",
        "[gestures.bindings]\n\"5:right\" = \"toggle-monocle\"",
        "[gestures.bindings]\n\"3:diagonal\" = \"toggle-monocle\"",
        "[gestures.bindings]\n\"3:pinch_in\" = \"toggle-monocle\"\n\"3:pinch-in\" = \"toggle-overview\"",
        "[gestures.bindings]\n\"3:up\" = \"not-a-real-command\"",
    ] {
        assert!(
            MotionConfig::from_toml_str(invalid).is_err(),
            "expected error for:\n{invalid}"
        );
    }
}

#[test]
fn touchpad_recognizer_three_and_four_finger_swipes_and_pinches() {
    let bounds = TouchpadBounds::default();
    let mut rec = TouchpadRecognizer::new(18, 300);

    let line_h = |count: u32, cx: i32, cy: i32, spacing: i32| -> Vec<TouchContact> {
        let half = ((count as i32 - 1) * spacing) / 2;
        (0..count)
            .map(|i| TouchContact {
                id: i + 1,
                x: cx - half + i as i32 * spacing,
                y: cy,
            })
            .collect()
    };
    let ring = |count: u32, cx: i32, cy: i32, r: i32| -> Vec<TouchContact> {
        match count {
            3 => vec![
                TouchContact {
                    id: 1,
                    x: cx - r,
                    y: cy + r / 2,
                },
                TouchContact {
                    id: 2,
                    x: cx + r,
                    y: cy + r / 2,
                },
                TouchContact {
                    id: 3,
                    x: cx,
                    y: cy - r,
                },
            ],
            _ => vec![
                TouchContact {
                    id: 1,
                    x: cx - r,
                    y: cy,
                },
                TouchContact {
                    id: 2,
                    x: cx + r,
                    y: cy,
                },
                TouchContact {
                    id: 3,
                    x: cx,
                    y: cy - r,
                },
                TouchContact {
                    id: 4,
                    x: cx,
                    y: cy + r,
                },
            ],
        }
    };

    let mut now = 0u64;
    for fingers in [3u8, 4u8] {
        for (dx, dy, expected) in [
            (-250, 0, GestureKind::Left),
            (250, 0, GestureKind::Right),
            (0, -250, GestureKind::Up),
            (0, 250, GestureKind::Down),
        ] {
            now += 500;
            assert_eq!(
                rec.feed(now, bounds, &line_h(fingers as u32, 500, 500, 40)),
                None
            );
            now += 20;
            assert_eq!(
                rec.feed(now, bounds, &line_h(fingers as u32, 500 + dx, 500 + dy, 40)),
                Some(GestureTrigger {
                    fingers,
                    kind: expected,
                })
            );
            // Same stroke does not double-fire.
            now += 20;
            assert_eq!(
                rec.feed(now, bounds, &line_h(fingers as u32, 500 + dx, 500 + dy, 40)),
                None
            );
        }

        // Pinch out.
        now += 500;
        assert_eq!(
            rec.feed(now, bounds, &ring(fingers as u32, 500, 500, 80)),
            None
        );
        now += 20;
        assert_eq!(
            rec.feed(now, bounds, &ring(fingers as u32, 500, 500, 320)),
            Some(GestureTrigger {
                fingers,
                kind: GestureKind::PinchOut,
            })
        );

        // Pinch in.
        now += 500;
        assert_eq!(
            rec.feed(now, bounds, &ring(fingers as u32, 500, 500, 340)),
            None
        );
        now += 20;
        assert_eq!(
            rec.feed(now, bounds, &ring(fingers as u32, 500, 500, 90)),
            Some(GestureTrigger {
                fingers,
                kind: GestureKind::PinchIn,
            })
        );
    }

    // Cooldown suppresses a rapid second stroke after finger lift.
    rec.reset();
    now += 30;
    assert_eq!(rec.feed(now, bounds, &line_h(3, 300, 500, 40)), None);
    now += 20;
    assert_eq!(rec.feed(now, bounds, &line_h(3, 600, 500, 40)), None);

    // Two-finger and five-finger touches are ignored.
    now += 500;
    assert_eq!(rec.feed(now, bounds, &line_h(2, 300, 500, 40)), None);
    now += 20;
    assert_eq!(rec.feed(now, bounds, &line_h(2, 700, 500, 40)), None);
    now += 500;
    assert_eq!(rec.feed(now, bounds, &line_h(5, 300, 500, 40)), None);
    now += 20;
    assert_eq!(rec.feed(now, bounds, &line_h(5, 700, 500, 40)), None);
}

#[test]
fn query_snapshot_json_covers_all_targets_and_rejects_invalid() {
    let mut model = single_monitor_mode(LayoutMode::CenterTile, 2);
    model.set_fake_fullscreen(WindowId(2), true).unwrap();
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let cfg = MotionConfig::from_toml_str("").unwrap();

    for target in [
        "monitors",
        "all-monitors",
        "workspaces",
        "tags",
        "windows",
        "clients",
        "all-clients",
        "focused",
        "focusing-client",
        "version",
        "app-metadata",
        "appearance",
        "paused",
        "scratchpad",
        "tiling-direction",
        "binding-modes",
    ] {
        let value = query_snapshot_json(target, &snap, &cfg.appearance)
            .unwrap_or_else(|e| panic!("query {target} failed: {e}"));
        assert!(
            value.is_object(),
            "query {target} should return JSON object"
        );
    }

    assert_eq!(
        query_snapshot_json("workspaces", &snap, &cfg.appearance).unwrap(),
        query_snapshot_json("tags", &snap, &cfg.appearance).unwrap()
    );
    assert_eq!(
        query_snapshot_json("windows", &snap, &cfg.appearance).unwrap(),
        query_snapshot_json("clients", &snap, &cfg.appearance).unwrap()
    );
    assert_eq!(
        query_snapshot_json("focused", &snap, &cfg.appearance).unwrap(),
        query_snapshot_json("focusing-client", &snap, &cfg.appearance).unwrap()
    );
    assert_eq!(
        query_snapshot_json("version", &snap, &cfg.appearance).unwrap(),
        query_snapshot_json("app-metadata", &snap, &cfg.appearance).unwrap()
    );
    assert_eq!(
        query_snapshot_json("appearance", &snap, &cfg.appearance).unwrap(),
        appearance_json(&cfg.appearance)
    );
    assert_eq!(
        query_snapshot_json("focused", &snap, &cfg.appearance).unwrap()["focused"]["isFakeFullscreen"],
        true
    );
    assert!(query_snapshot_json("no-such-target", &snap, &cfg.appearance).is_err());
}

#[test]
fn parse_compat_command_mangowm_verbs() {
    assert_eq!(
        parse_compat_command(&["toggle-fake-fullscreen"]),
        Some(CompatCommand::Direct(ManagerCommand::ToggleFakeFullscreen))
    );
    assert_eq!(
        parse_compat_command(&["inc-nmaster"]),
        Some(CompatCommand::Direct(ManagerCommand::AdjustMasterCount {
            delta: 1,
        }))
    );
    assert_eq!(
        parse_compat_command(&["dec-nmaster"]),
        Some(CompatCommand::Direct(ManagerCommand::AdjustMasterCount {
            delta: -1,
        }))
    );
    assert_eq!(
        parse_compat_command(&["master", "--count", "+1"]),
        Some(CompatCommand::Direct(ManagerCommand::AdjustMasterCount {
            delta: 1,
        }))
    );
    assert_eq!(
        parse_compat_command(&["master", "--count", "-1"]),
        Some(CompatCommand::Direct(ManagerCommand::AdjustMasterCount {
            delta: -1,
        }))
    );
    assert_eq!(
        parse_compat_command(&["master", "--count", "+2"]),
        Some(CompatCommand::Direct(ManagerCommand::AdjustMasterCount {
            delta: 2,
        }))
    );
    assert_eq!(
        parse_compat_command(&["master", "--count", "3"]),
        Some(CompatCommand::Direct(ManagerCommand::SetMasterCount {
            count: 3,
        }))
    );
    for bad in ["0", "9", "+0", "-0", "abc"] {
        assert_eq!(
            parse_compat_command(&["master", "--count", bad]),
            None,
            "expected None for master --count {bad}"
        );
    }
}

#[test]
fn parse_compat_command_close_and_close_window_subject_rules() {
    assert_eq!(
        parse_compat_command(&["close"]),
        Some(CompatCommand::CloseWindow { window: None })
    );
    assert_eq!(
        parse_compat_command(&["close", "--window", "win-7"]),
        Some(CompatCommand::CloseWindow {
            window: Some(WindowId(7)),
        })
    );
    assert_eq!(parse_compat_command(&["close", "--window", "bad"]), None);
    assert!(
        !CompatCommand::CloseWindow {
            window: Some(WindowId(7)),
        }
        .targets_focused_container()
    );
    assert!(CompatCommand::CloseWindow { window: None }.targets_focused_container());
}

fn niri_model(columns: usize, width: i32, height: i32) -> WorkspaceModel {
    let cfg = MotionConfig::from_toml_str(&format!(
        r#"
        [layout]
        style = "niri"
        scrolling_columns = {columns}

        [gaps]
        inner_logical_px = 10
        outer_logical_px = 10
        "#
    ))
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("main", width, height, 10, 10)], 0).unwrap();
    model.follow_config(None, &cfg, false);
    model
}

fn proc_entry(pid: u32, parent_pid: u32, exe_name: &str, creation_time: u64) -> ProcessEntry {
    ProcessEntry {
        pid,
        parent_pid,
        exe_name: exe_name.to_owned(),
        creation_time,
    }
}

fn process_table(entries: impl IntoIterator<Item = ProcessEntry>) -> HashMap<u32, ProcessEntry> {
    entries.into_iter().map(|e| (e.pid, e)).collect()
}

fn term_candidate(
    window: u32,
    pid: u32,
    process_name: &str,
    creation_time: u64,
    explicit_terminal_rule: bool,
) -> TerminalCandidate {
    TerminalCandidate {
        window: WindowId(window),
        pid,
        process_name: process_name.to_owned(),
        creation_time,
        explicit_terminal_rule,
    }
}

fn brokered_ctx(terminal: WindowId) -> BrokeredSwallowContext {
    BrokeredSwallowContext {
        focused_terminal: terminal,
        terminal_hwnd: 1_000,
        child_hwnd: 2_000,
        prev_fg_hwnd: Some(1_000),
        prev_fg_pid: None,
        enter: Some(AppEnterEvent {
            hwnd: 1_000,
            tick_ms: 5_000,
            seq: 7,
        }),
        consumed_enter_seq: 6,
        now_tick_ms: 5_800,
        last_wm_tick_ms: 4_000,
        launcher_active: false,
    }
}

#[test]
fn open_swallowing_replaces_terminal_in_place_without_scrolling_niri_strip() {
    let mut model = niri_model(2, 1020, 820);
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();

    let w1_rect = tile(&model, 1);
    let w2_rect = tile(&model, 2);
    assert_eq!(placements(&model).len(), 2);

    let child_handle = HandleFingerprint { hwnd: 300, pid: 30 };
    let open_tr = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(3),
            handle: child_handle,
        },
        1,
    )
    .unwrap();

    assert_eq!(tile(&model, 1), w1_rect);
    assert_eq!(tile(&model, 3), w2_rect);
    assert!(!placements(&model).iter().any(|p| p.window == WindowId(2)));
    assert!(model.is_swallowed(WindowId(2)));
    assert_eq!(model.swallow_parent_of(WindowId(3)), Some(WindowId(2)));
    assert_eq!(model.focused_window(), Some(WindowId(3)));
    assert_eq!(
        model.window(WindowId(3)).and_then(|w| w.handle),
        Some(child_handle)
    );
    assert!(open_tr.visibility_changes.contains(&VisibilityChange {
        window: WindowId(2),
        before: Visibility::Visible,
        after: Visibility::Hidden,
    }));

    let close_tr = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(3)),
        },
        2,
    )
    .unwrap();

    assert_eq!(tile(&model, 1), w1_rect);
    assert_eq!(tile(&model, 2), w2_rect);
    assert!(!model.is_swallowed(WindowId(2)));
    assert_eq!(model.swallow_parent_of(WindowId(3)), None);
    assert_eq!(model.focused_window(), Some(WindowId(2)));
    assert!(close_tr.visibility_changes.contains(&VisibilityChange {
        window: WindowId(2),
        before: Visibility::Hidden,
        after: Visibility::Visible,
    }));
}

#[test]
fn open_swallowing_works_in_single_column_niri_monocle_and_deck() {
    // 1. Niri with scrolling_columns = 1 (single visible column).
    let mut niri = niri_model(1, 1020, 820);
    niri.open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    niri.open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    let niri_visible: Vec<WindowId> = placements(&niri).into_iter().map(|p| p.window).collect();
    assert_eq!(niri_visible, vec![WindowId(2)]);
    let niri_term_rect = tile(&niri, 2);

    CommandDispatcher::dispatch(
        &mut niri,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 300, pid: 30 },
        },
        1,
    )
    .unwrap();
    assert!(niri.is_swallowed(WindowId(2)));
    assert_eq!(niri.swallow_parent_of(WindowId(3)), Some(WindowId(2)));
    assert_eq!(
        placements(&niri)
            .into_iter()
            .map(|p| p.window)
            .collect::<Vec<_>>(),
        vec![WindowId(3)]
    );
    assert_eq!(tile(&niri, 3), niri_term_rect);
    assert_eq!(niri.focused_window(), Some(WindowId(3)));

    CommandDispatcher::dispatch(
        &mut niri,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(3)),
        },
        2,
    )
    .unwrap();
    assert!(!niri.is_swallowed(WindowId(2)));
    assert_eq!(niri.swallow_parent_of(WindowId(3)), None);
    assert_eq!(
        placements(&niri)
            .into_iter()
            .map(|p| p.window)
            .collect::<Vec<_>>(),
        vec![WindowId(2)]
    );
    assert_eq!(tile(&niri, 2), niri_term_rect);
    assert_eq!(niri.focused_window(), Some(WindowId(2)));

    // 2. Monocle mode.
    let mut monocle = single_monitor_mode(LayoutMode::Monocle, 2);
    let monocle_rect = tile(&monocle, 2);
    assert_eq!(placements(&monocle).len(), 1);

    CommandDispatcher::dispatch(
        &mut monocle,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 301, pid: 31 },
        },
        1,
    )
    .unwrap();
    assert!(monocle.is_swallowed(WindowId(2)));
    assert_eq!(monocle.swallow_parent_of(WindowId(3)), Some(WindowId(2)));
    assert_eq!(
        placements(&monocle)
            .into_iter()
            .map(|p| p.window)
            .collect::<Vec<_>>(),
        vec![WindowId(3)]
    );
    assert_eq!(tile(&monocle, 3), monocle_rect);
    assert_eq!(monocle.focused_window(), Some(WindowId(3)));

    CommandDispatcher::dispatch(
        &mut monocle,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(3)),
        },
        2,
    )
    .unwrap();
    assert!(!monocle.is_swallowed(WindowId(2)));
    assert_eq!(
        placements(&monocle)
            .into_iter()
            .map(|p| p.window)
            .collect::<Vec<_>>(),
        vec![WindowId(2)]
    );
    assert_eq!(tile(&monocle, 2), monocle_rect);
    assert_eq!(monocle.focused_window(), Some(WindowId(2)));

    // 3. Deck mode: swallow both active deck card and master pane.
    let mut deck = single_monitor_mode(LayoutMode::Deck, 3);
    let master_rect = tile(&deck, 1);
    let card_rect = tile(&deck, 3);
    assert_eq!(placements(&deck).len(), 2);

    // Swallow active deck card (W3 -> W4).
    CommandDispatcher::dispatch(
        &mut deck,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(3),
            window: WindowId(4),
            handle: HandleFingerprint { hwnd: 400, pid: 40 },
        },
        1,
    )
    .unwrap();
    assert!(deck.is_swallowed(WindowId(3)));
    assert_eq!(deck.swallow_parent_of(WindowId(4)), Some(WindowId(3)));
    assert_eq!(tile(&deck, 1), master_rect);
    assert_eq!(tile(&deck, 4), card_rect);
    assert!(!placements(&deck).iter().any(|p| p.window == WindowId(3)));
    assert_eq!(placements(&deck).len(), 2);
    assert_eq!(deck.focused_window(), Some(WindowId(4)));

    CommandDispatcher::dispatch(
        &mut deck,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(4)),
        },
        2,
    )
    .unwrap();
    assert!(!deck.is_swallowed(WindowId(3)));
    assert_eq!(tile(&deck, 1), master_rect);
    assert_eq!(tile(&deck, 3), card_rect);
    assert_eq!(deck.focused_window(), Some(WindowId(3)));

    // Swallow master pane (W1 -> W5).
    deck.focus_window(WindowId(1)).unwrap();
    assert_eq!(tile(&deck, 1), master_rect);
    assert_eq!(tile(&deck, 3), card_rect);

    CommandDispatcher::dispatch(
        &mut deck,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(1),
            window: WindowId(5),
            handle: HandleFingerprint { hwnd: 500, pid: 50 },
        },
        3,
    )
    .unwrap();
    assert!(deck.is_swallowed(WindowId(1)));
    assert_eq!(deck.swallow_parent_of(WindowId(5)), Some(WindowId(1)));
    assert_eq!(tile(&deck, 5), master_rect);
    assert_eq!(tile(&deck, 3), card_rect);
    assert!(!placements(&deck).iter().any(|p| p.window == WindowId(1)));
    assert_eq!(placements(&deck).len(), 2);
    assert_eq!(deck.focused_window(), Some(WindowId(5)));

    CommandDispatcher::dispatch(
        &mut deck,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(5)),
        },
        4,
    )
    .unwrap();
    assert!(!deck.is_swallowed(WindowId(1)));
    assert_eq!(tile(&deck, 1), master_rect);
    assert_eq!(tile(&deck, 3), card_rect);
    assert_eq!(deck.focused_window(), Some(WindowId(1)));
}

#[test]
fn open_swallowing_preserves_stack_membership_and_restores_on_close() {
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 2);
    assert_eq!(model.focused_window(), Some(WindowId(2)));
    model.stack(Direction::Left).unwrap();
    assert_eq!(
        model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    let stack_rect = tile(&model, 2);

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 300, pid: 30 },
        },
        1,
    )
    .unwrap();

    assert!(model.is_swallowed(WindowId(2)));
    assert_eq!(model.swallow_parent_of(WindowId(3)), Some(WindowId(2)));
    assert_eq!(model.stack_members(WindowId(2)), None);
    assert_eq!(
        model.stack_members(WindowId(3)),
        Some([WindowId(3), WindowId(1)].as_slice())
    );
    assert_eq!(
        model.stack_members(WindowId(1)),
        Some([WindowId(3), WindowId(1)].as_slice())
    );
    assert_eq!(tile(&model, 3), stack_rect);
    assert_eq!(model.focused_window(), Some(WindowId(3)));

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(3)),
        },
        2,
    )
    .unwrap();

    assert!(!model.is_swallowed(WindowId(2)));
    assert_eq!(model.swallow_parent_of(WindowId(3)), None);
    assert_eq!(
        model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(
        model.stack_members(WindowId(1)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(tile(&model, 2), stack_rect);
    assert_eq!(model.focused_window(), Some(WindowId(2)));
}

#[test]
fn open_swallowing_in_tags_mode_preserves_multi_tag_mask_and_restores_on_close() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "tags"
        default_mode = "equal_columns"
        "#,
    )
    .unwrap();
    let mut model = WorkspaceModel::new(vec![monitor("m0", 1200, 800, 0, 0)], 0).unwrap();
    model.follow_config(None, &cfg, false);

    let terminal = WindowId(1);
    let child = WindowId(2);
    let child_handle = HandleFingerprint { hwnd: 200, pid: 20 };

    model
        .open_window(terminal, None, Some(0), Some(1), None)
        .unwrap();
    assert_eq!(
        model.window_tags(terminal).map(|m| m.to_vec()),
        Some(vec![1])
    );

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::ToggleWindowTag {
            window: Some(terminal),
            tag: 2,
        },
        1,
    )
    .unwrap();
    assert_eq!(
        model.window_tags(terminal).map(|m| m.to_vec()),
        Some(vec![1, 2])
    );
    assert_eq!(model.window(terminal).map(|w| w.workspace), Some(1));

    // View tag 2 where the terminal's lowest tag is 1 while it is visible on tag 2.
    model.view_tag(Some(0), 2).unwrap();
    assert_eq!(model.tag_view_mask(0).map(|m| m.to_vec()), Some(vec![2]));
    assert_eq!(
        model.window_tags(terminal).map(|m| m.to_vec()),
        Some(vec![1, 2])
    );
    let term_rect = tile(&model, terminal.0);

    let open_tr = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child,
            handle: child_handle,
        },
        2,
    )
    .unwrap();

    assert!(model.is_swallowed(terminal));
    assert_eq!(model.swallow_parent_of(child), Some(terminal));
    assert_eq!(
        model.window_tags(child).map(|m| m.to_vec()),
        Some(vec![1, 2])
    );
    assert_eq!(
        model.window_tags(terminal).map(|m| m.to_vec()),
        Some(vec![1, 2])
    );
    assert_eq!(
        model.window(child).and_then(|w| w.handle),
        Some(child_handle)
    );
    assert_eq!(model.focused_window(), Some(child));
    assert!(!placements(&model).iter().any(|p| p.window == terminal));
    assert_eq!(tile(&model, child.0), term_rect);
    assert!(open_tr.visibility_changes.contains(&VisibilityChange {
        window: terminal,
        before: Visibility::Visible,
        after: Visibility::Hidden,
    }));

    // Both tag 1 and tag 2 show only the child while the terminal is swallowed.
    model.view_tag(Some(0), 1).unwrap();
    assert!(placements(&model).iter().any(|p| p.window == child));
    assert!(!placements(&model).iter().any(|p| p.window == terminal));
    model.view_tag(Some(0), 2).unwrap();
    assert!(placements(&model).iter().any(|p| p.window == child));
    assert!(!placements(&model).iter().any(|p| p.window == terminal));

    let close_tr = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(child),
        },
        3,
    )
    .unwrap();

    assert!(!model.is_swallowed(terminal));
    assert_eq!(model.swallow_parent_of(child), None);
    assert_eq!(
        model.window_tags(terminal).map(|m| m.to_vec()),
        Some(vec![1, 2])
    );
    assert_eq!(close_tr.focused_window_after, Some(terminal));
    assert_eq!(tile(&model, terminal.0), term_rect);
    assert!(close_tr.visibility_changes.contains(&VisibilityChange {
        window: terminal,
        before: Visibility::Hidden,
        after: Visibility::Visible,
    }));

    model.view_tag(Some(0), 1).unwrap();
    assert_eq!(tile(&model, terminal.0), term_rect);
}

#[test]
fn brokered_swallow_handles_windows11_msix_orphan_shims_and_single_instance_apps() {
    let terminal = WindowId(10);
    let candidates = [term_candidate(
        terminal.0,
        100,
        "WindowsTerminal.exe",
        500,
        false,
    )];
    let expected = Some(SwallowMatch::Brokered {
        terminal,
        enter_seq: 7,
    });
    let base_ctx = brokered_ctx(terminal);

    // Windows 11 MSIX activation: svchost.exe -> Notepad.exe.
    let msix_procs = process_table([
        proc_entry(10, 1, "svchost.exe", 100),
        proc_entry(200, 10, "Notepad.exe", 600),
    ]);
    assert!(is_brokered_or_detached_child(200, &msix_procs));
    let msix_match = find_brokered_swallow_target(200, &msix_procs, &candidates, &base_ctx);
    assert_eq!(msix_match, expected);
    assert_eq!(msix_match.unwrap().terminal(), terminal);
    assert_eq!(msix_match.unwrap().consumed_enter_seq(), Some(7));

    // Exited CLI shim orphan: Code.exe whose parent_pid is absent from the snapshot.
    let orphan_procs = process_table([proc_entry(201, 9999, "Code.exe", 610)]);
    assert!(is_brokered_or_detached_child(201, &orphan_procs));
    assert_eq!(
        find_brokered_swallow_target(201, &orphan_procs, &candidates, &base_ctx),
        expected
    );

    // Pre-existing single-instance explorer.exe whose creation_time precedes the terminal.
    let explorer_procs = process_table([proc_entry(202, 8888, "explorer.exe", 50)]);
    assert!(is_brokered_or_detached_child(202, &explorer_procs));
    assert_eq!(
        find_brokered_swallow_target(202, &explorer_procs, &candidates, &base_ctx),
        expected
    );

    // Windows already transferred foreground to child_hwnd before EVENT_OBJECT_SHOW.
    let child_focused_ctx = BrokeredSwallowContext {
        prev_fg_hwnd: Some(base_ctx.child_hwnd),
        ..base_ctx
    };
    assert_eq!(
        find_brokered_swallow_target(200, &msix_procs, &candidates, &child_focused_ctx),
        expected
    );

    // Windows 11 WinUI 3 / XAML helper HWND belonging to the same child_pid taking foreground
    // briefly before the main window shows is allowed; a different PID is rejected.
    let helper_fg_ctx = BrokeredSwallowContext {
        prev_fg_hwnd: Some(9_999),
        prev_fg_pid: Some(200),
        ..base_ctx
    };
    assert_eq!(
        find_brokered_swallow_target(200, &msix_procs, &candidates, &helper_fg_ctx),
        expected
    );
    let foreign_fg_ctx = BrokeredSwallowContext {
        prev_fg_hwnd: Some(9_999),
        prev_fg_pid: Some(777),
        ..base_ctx
    };
    assert_eq!(
        find_brokered_swallow_target(200, &msix_procs, &candidates, &foreign_fg_ctx),
        None
    );

    // Inclusive boundary: exact BROKERED_SWALLOW_WINDOW_MS and last_wm_tick_ms == enter.tick_ms.
    let enter = base_ctx.enter.unwrap();
    let boundary_ctx = BrokeredSwallowContext {
        now_tick_ms: enter.tick_ms + BROKERED_SWALLOW_WINDOW_MS,
        last_wm_tick_ms: enter.tick_ms,
        ..base_ctx
    };
    assert_eq!(
        find_brokered_swallow_target(200, &msix_procs, &candidates, &boundary_ctx),
        expected
    );
}

#[test]
fn brokered_swallow_rejects_launchers_hotkeys_stale_enter_self_pid_and_unrelated_parents() {
    let terminal = WindowId(10);
    let candidates = [term_candidate(
        terminal.0,
        100,
        "WindowsTerminal.exe",
        500,
        false,
    )];
    let msix_procs = process_table([
        proc_entry(10, 1, "svchost.exe", 100),
        proc_entry(200, 10, "Notepad.exe", 600),
    ]);
    let base_ctx = brokered_ctx(terminal);
    let enter = base_ctx.enter.unwrap();

    // launcher_active = true.
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                launcher_active: true,
                ..base_ctx
            },
        ),
        None
    );

    // WM hotkey/command fired after Enter (last_wm_tick_ms > enter.tick_ms).
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                last_wm_tick_ms: enter.tick_ms + 1,
                ..base_ctx
            },
        ),
        None
    );

    // Enter older than BROKERED_SWALLOW_WINDOW_MS.
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                now_tick_ms: enter.tick_ms + BROKERED_SWALLOW_WINDOW_MS + 1,
                ..base_ctx
            },
        ),
        None
    );

    // Clock inversion (now_tick_ms < enter.tick_ms).
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                now_tick_ms: enter.tick_ms - 1,
                ..base_ctx
            },
        ),
        None
    );

    // Already-consumed Enter sequence (enter.seq == consumed_enter_seq).
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                consumed_enter_seq: enter.seq,
                ..base_ctx
            },
        ),
        None
    );

    // Enter came from a different window (enter.hwnd != terminal_hwnd).
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                enter: Some(AppEnterEvent {
                    hwnd: base_ctx.terminal_hwnd + 1,
                    ..enter
                }),
                ..base_ctx
            },
        ),
        None
    );

    // Foreground belonged to an unrelated app (Start Menu / Wincast / other app).
    assert_eq!(
        find_brokered_swallow_target(
            200,
            &msix_procs,
            &candidates,
            &BrokeredSwallowContext {
                prev_fg_hwnd: Some(9_999),
                ..base_ctx
            },
        ),
        None
    );

    // Same terminal PID opening a second window (child_pid == terminal.pid).
    let same_pid_procs = process_table([
        proc_entry(10, 1, "svchost.exe", 100),
        proc_entry(100, 10, "WindowsTerminal.exe", 500),
    ]);
    assert_eq!(
        find_brokered_swallow_target(100, &same_pid_procs, &candidates, &base_ctx),
        None
    );

    // Unrelated living parent (Discord.exe -> DiscordNotification.exe).
    let discord_procs = process_table([
        proc_entry(300, 1, "Discord.exe", 400),
        proc_entry(301, 300, "DiscordNotification.exe", 600),
    ]);
    assert!(!is_brokered_or_detached_child(301, &discord_procs));
    assert_eq!(
        find_brokered_swallow_target(301, &discord_procs, &candidates, &base_ctx),
        None
    );
}

#[test]
fn shared_terminal_pid_prioritizes_focused_candidate_first() {
    let procs = process_table([
        proc_entry(100, 1, "WindowsTerminal.exe", 100),
        proc_entry(200, 100, "pwsh.exe", 200),
        proc_entry(300, 200, "mpv.exe", 300),
    ]);
    let focused_first = [
        term_candidate(2, 100, "WindowsTerminal.exe", 100, false),
        term_candidate(1, 100, "WindowsTerminal.exe", 100, false),
    ];
    assert_eq!(
        find_swallow_ancestor(300, &procs, &focused_first),
        Some(WindowId(2))
    );

    let other_first = [
        term_candidate(1, 100, "WindowsTerminal.exe", 100, false),
        term_candidate(2, 100, "WindowsTerminal.exe", 100, false),
    ];
    assert_eq!(
        find_swallow_ancestor(300, &procs, &other_first),
        Some(WindowId(1))
    );
}

#[cfg(windows)]
#[test]
fn ipc_query_and_command_named_pipe_round_trip() {
    use motionwm::ipc::{IpcRequest, IpcResponse, serve_one_request};

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pipe_query = format!(
        r"\\.\pipe\motionwm-phase7-query-{}-{nanos}",
        std::process::id()
    );
    let pipe_cmd = format!(
        r"\\.\pipe\motionwm-phase7-cmd-{}-{nanos}",
        std::process::id()
    );

    let model = single_monitor_mode(LayoutMode::CenterTile, 2);
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let cfg = MotionConfig::from_toml_str("").unwrap();
    let expected_data = query_snapshot_json("version", &snap, &cfg.appearance).unwrap();

    // Query round-trip returning ok_data.
    let q_pipe = pipe_query.clone();
    let q_data = expected_data.clone();
    let q_server = std::thread::spawn(move || {
        serve_one_request(&q_pipe, |req| match req {
            IpcRequest::Query { target } if target == "version" => {
                IpcResponse::ok_data("ok", q_data)
            }
            other => IpcResponse::err(format!("unexpected {other:?}")),
        })
    });
    let q_resp = wait_send_request(
        &pipe_query,
        &IpcRequest::Query {
            target: "version".into(),
        },
    );
    let q_seen = q_server.join().unwrap().unwrap();
    assert_eq!(
        q_seen,
        IpcRequest::Query {
            target: "version".into()
        }
    );
    assert!(q_resp.ok);
    assert_eq!(q_resp.data, Some(expected_data));

    // Command round-trip.
    let c_pipe = pipe_cmd.clone();
    let c_server = std::thread::spawn(move || {
        serve_one_request(&c_pipe, |req| match req {
            IpcRequest::Command { args } => {
                assert_eq!(
                    args,
                    &vec!["master".to_owned(), "--count".to_owned(), "+1".to_owned()]
                );
                IpcResponse::ok("applied")
            }
            other => IpcResponse::err(format!("unexpected {other:?}")),
        })
    });
    let c_resp = wait_send_request(
        &pipe_cmd,
        &IpcRequest::Command {
            args: vec!["master".into(), "--count".into(), "+1".into()],
        },
    );
    let c_seen = c_server.join().unwrap().unwrap();
    assert_eq!(
        c_seen,
        IpcRequest::Command {
            args: vec!["master".into(), "--count".into(), "+1".into()]
        }
    );
    assert!(c_resp.ok);
    assert_eq!(c_resp.message, "applied");
}

#[test]
fn later_created_workspaces_inherit_configured_nmaster_and_mfact() {
    let spec = monitor("main", 1200, 800, 10, 10);
    let mut cfg = MotionConfig::default();
    cfg.layout.default_mode = LayoutMode::VerticalStack;
    cfg.layout.default_nmaster = 2;
    cfg.layout.default_mfact = 65;
    cfg.layout.local_workspaces_per_monitor = 4;
    cfg.layout.max_workspaces_per_monitor = 8;

    let mut model = WorkspaceModel::new(vec![spec.clone()], 0).unwrap();
    model.follow_config(None, &cfg, false);

    // Switching to workspace 5 creates it dynamically after config load.
    model.switch_workspace(Some(0), 5).unwrap();
    for id in 1..=3 {
        model
            .open_window(WindowId(id), None, Some(0), Some(5), None)
            .unwrap();
    }
    let vis = placements(&model);
    assert_eq!(vis.len(), 3);
    // With nmaster = 2 and mfact = 65%, two windows share the left 65% master column and one
    // sits in the right 35% stack column.
    let min_x = vis.iter().map(|p| p.rect.x).min().unwrap();
    let masters: Vec<_> = vis.iter().filter(|p| p.rect.x == min_x).collect();
    let stack: Vec<_> = vis.iter().filter(|p| p.rect.x > min_x).collect();
    assert_eq!(masters.len(), 2, "workspace 5 must inherit nmaster = 2");
    assert_eq!(stack.len(), 1);
    let usable_w = spec.usable_rect().width;
    let gap = spec.inner_gap_px();
    let expected_master_w = ((i64::from(usable_w - gap) * 6500 + 5000) / 10_000) as i32;
    assert!(
        (masters[0].rect.width - expected_master_w).abs() <= 2,
        "workspace 5 must inherit mfact = 65% (got {}, expected ~{expected_master_w})",
        masters[0].rect.width
    );
}

#[test]
fn spiral_resize_modifies_only_selected_split_without_changing_other_splits() {
    let mut model = single_monitor_mode(LayoutMode::Spiral, 4);

    let w1_before = tile(&model, 1);
    let w2_before = tile(&model, 2);
    let w3_before = tile(&model, 3);
    let w4_before = tile(&model, 4);

    // Grow window 3's width (index 2, own horizontal split with window 4).
    model.focus_window(WindowId(3)).unwrap();
    model.resize_step_focused(ResizeAxis::Width, true).unwrap();

    let w1_after = tile(&model, 1);
    let w2_after = tile(&model, 2);
    let w3_after = tile(&model, 3);
    let w4_after = tile(&model, 4);

    assert_eq!(w1_after, w1_before, "window 1 must stay unchanged");
    assert_eq!(
        w2_after, w2_before,
        "window 2 height/rect must stay unchanged when resizing window 3"
    );
    assert!(w3_after.width > w3_before.width, "window 3 must grow wider");
    assert!(
        w4_after.width < w4_before.width,
        "window 4 must shrink to balance window 3"
    );
}

#[test]
fn center_tile_side_column_presets_use_individual_side_width() {
    let spec = monitor("main", 1200, 800, 10, 10);
    let mut cfg = MotionConfig::default();
    cfg.layout.default_mode = LayoutMode::CenterTile;
    cfg.input.tiled_resize_presets = Some(vec![
        motionwm::config::SizeAmount::Percent(2500),
        motionwm::config::SizeAmount::Percent(4000),
    ]);

    let mut model = WorkspaceModel::new(vec![spec.clone()], 0).unwrap();
    model.follow_config(None, &cfg, false);
    for id in 1..=3 {
        model
            .open_window(WindowId(id), None, Some(0), Some(1), None)
            .unwrap();
    }

    // Focus the left side column (index 1, WindowId(2)) and cycle up to the 40% preset.
    model.focus_window(WindowId(2)).unwrap();
    model.cycle_size_focused(ResizeAxis::Width, false).unwrap();

    let side = tile(&model, 2);
    let usable_w = spec.usable_rect().width;
    let gap = spec.inner_gap_px();
    let total_avail = usable_w - 2 * gap;
    let expected_40_pct = (total_avail * 40) / 100;
    assert!(
        (side.width - expected_40_pct).abs() <= 4,
        "focused side column should reach ~40% ({expected_40_pct}px), got {}px",
        side.width
    );
}

#[test]
fn routed_window_set_fullscreen_applies_without_taking_focus() {
    let mut model = WorkspaceModel::new(vec![monitor("main", 1200, 800, 10, 10)], 0).unwrap();
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(1)));

    // Route window 2 onto inactive workspace 2 without following focus, then apply SetFullscreen.
    let fp2 = HandleFingerprint { hwnd: 202, pid: 22 };
    let _ = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::RouteWindow {
            window: WindowId(2),
            handle: fp2,
            monitor: 0,
            workspace: 2,
        },
        1,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(1)));

    let _ = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SetFullscreen {
            window: WindowId(2),
            active: true,
        },
        2,
    )
    .unwrap();
    assert!(matches!(
        model.window(WindowId(2)).map(|w| w.mode),
        Some(motionwm::model::WindowMode::Fullscreen { .. })
    ));
    assert_eq!(
        model.focused_window(),
        Some(WindowId(1)),
        "background workspace fullscreen must not steal active focus"
    );

    // Also verify non-following RouteWindow onto the ACTIVE workspace honors SetFullscreen.
    let fp3 = HandleFingerprint { hwnd: 303, pid: 33 };
    let _ = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::RouteWindow {
            window: WindowId(3),
            handle: fp3,
            monitor: 0,
            workspace: 1,
        },
        3,
    )
    .unwrap();
    assert_eq!(model.focused_window(), Some(WindowId(1)));
    let _ = CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SetFullscreen {
            window: WindowId(3),
            active: true,
        },
        4,
    )
    .unwrap();
    assert!(matches!(
        model.window(WindowId(3)).map(|w| w.mode),
        Some(motionwm::model::WindowMode::Fullscreen { .. })
    ));
    assert_eq!(
        model.focused_window(),
        Some(WindowId(3)),
        "active-workspace fullscreen must own focus so an occluded tile is never left focused"
    );
}

#[test]
fn active_workspace_set_fullscreen_preserves_focused_pinned_float() {
    let mut model = WorkspaceModel::new(vec![monitor("main", 1200, 800, 10, 10)], 0).unwrap();
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w3 = WindowId(3);

    model.open_window(w1, None, Some(0), Some(1), None).unwrap();
    model
        .open_window(
            w2,
            None,
            Some(0),
            Some(1),
            Some(Rect::new(100, 100, 300, 200)),
        )
        .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::TogglePin, 1).unwrap();
    assert!(model.is_pinned(w2));
    assert_eq!(model.focused_window(), Some(w2));

    model.open_window(w3, None, Some(0), Some(1), None).unwrap();
    model.focus_window(w2).unwrap();
    assert_eq!(model.focused_window(), Some(w2));

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::SetFullscreen {
            window: w3,
            active: true,
        },
        2,
    )
    .unwrap();

    assert!(matches!(
        model.window(w3).map(|w| w.mode),
        Some(motionwm::model::WindowMode::Fullscreen { .. })
    ));
    assert_eq!(
        model.focused_window(),
        Some(w2),
        "pinned float visible above fullscreen must keep focus"
    );
    let visible: Vec<WindowId> = placements(&model).into_iter().map(|p| p.window).collect();
    assert!(visible.contains(&w2));
    assert!(visible.contains(&w3));
    assert!(!visible.contains(&w1));
}

#[test]
fn open_swallowing_clears_special_workspace_focus() {
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 0);
    let terminal = WindowId(1);
    let special = WindowId(2);
    let child = WindowId(3);

    model
        .open_window(terminal, None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(special, None, Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToSpecialWorkspace, 1).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 2).unwrap();
    assert!(model.is_special_focused());
    assert_eq!(model.focused_window(), Some(special));

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child,
            handle: HandleFingerprint { hwnd: 303, pid: 33 },
        },
        3,
    )
    .unwrap();

    assert!(!model.is_special_focused());
    assert_eq!(model.focused_window(), Some(child));
    assert_eq!(model.focus_mru().first(), Some(&child));
    assert!(model.is_swallowed(terminal));
    assert_eq!(model.swallow_parent_of(child), Some(terminal));
    assert!(placements(&model).iter().any(|p| p.window == child));
}

#[test]
fn open_swallowing_exits_existing_fullscreen_on_target_workspace() {
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 0);
    let terminal = WindowId(1);
    let fs_win = WindowId(2);
    let child = WindowId(3);

    model
        .open_window(terminal, None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(fs_win, None, Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleFullscreen, 1).unwrap();
    assert!(matches!(
        model.window(fs_win).map(|w| w.mode),
        Some(motionwm::model::WindowMode::Fullscreen { .. })
    ));
    assert_eq!(
        placements(&model)
            .into_iter()
            .map(|p| p.window)
            .collect::<Vec<_>>(),
        vec![fs_win]
    );

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child,
            handle: HandleFingerprint { hwnd: 303, pid: 33 },
        },
        2,
    )
    .unwrap();

    assert_eq!(
        model.window(fs_win).map(|w| w.mode),
        Some(motionwm::model::WindowMode::Tiling)
    );
    assert!(model.is_swallowed(terminal));
    assert_eq!(model.swallow_parent_of(child), Some(terminal));
    assert_eq!(model.focused_window(), Some(child));
    let visible: Vec<WindowId> = placements(&model).into_iter().map(|p| p.window).collect();
    assert!(visible.contains(&child));
    assert!(visible.contains(&fs_win));
    assert!(!visible.contains(&terminal));
}

#[test]
fn unswallow_restores_terminal_into_special_workspace_when_child_moved_there() {
    // 1. Standard workspace mode.
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 0);
    let terminal = WindowId(1);
    let child = WindowId(2);

    model
        .open_window(terminal, None, Some(0), Some(1), None)
        .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child,
            handle: HandleFingerprint { hwnd: 202, pid: 22 },
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::MoveToSpecialWorkspace, 2).unwrap();
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 3).unwrap();
    assert!(model.is_in_special_workspace(child));
    assert!(model.is_special_focused());
    assert!(placements(&model).iter().any(|p| p.window == child));

    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::CloseWindow {
            window: Some(child),
        },
        4,
    )
    .unwrap();

    assert!(!model.is_swallowed(terminal));
    assert!(model.is_in_special_workspace(terminal));
    assert!(model.is_special_focused());
    assert_eq!(model.focused_window(), Some(terminal));
    assert_eq!(
        placements(&model)
            .iter()
            .filter(|p| p.window == terminal)
            .count(),
        1
    );
    let area = model.special_area(0);
    let term_rect = tile(&model, terminal.0);
    assert!(
        term_rect.left() >= area.left()
            && term_rect.top() >= area.top()
            && term_rect.right() <= area.right()
            && term_rect.bottom() <= area.bottom(),
        "restored terminal should be placed inside special area {area:?}, got {term_rect:?}"
    );
    CommandDispatcher::dispatch(&mut model, ManagerCommand::ToggleSpecialWorkspace, 5).unwrap();
    assert!(
        !placements(&model).iter().any(|p| p.window == terminal),
        "terminal must not be duplicated onto the normal workspace"
    );

    // 2. Tag-mode variant: no stale normal-tag entry may leak onto the restored terminal.
    let cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "tags"
        default_mode = "equal_columns"
        "#,
    )
    .unwrap();
    let mut tag_model = WorkspaceModel::new(vec![monitor("m0", 1200, 800, 0, 0)], 0).unwrap();
    tag_model.follow_config(None, &cfg, false);

    tag_model
        .open_window(terminal, None, Some(0), Some(1), None)
        .unwrap();
    assert_eq!(
        tag_model.window_tags(terminal).map(|m| m.to_vec()),
        Some(vec![1])
    );
    CommandDispatcher::dispatch(
        &mut tag_model,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child,
            handle: HandleFingerprint { hwnd: 203, pid: 23 },
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut tag_model, ManagerCommand::MoveToSpecialWorkspace, 2).unwrap();
    CommandDispatcher::dispatch(&mut tag_model, ManagerCommand::ToggleSpecialWorkspace, 3).unwrap();
    assert!(tag_model.is_in_special_workspace(child));
    assert!(tag_model.is_special_focused());

    CommandDispatcher::dispatch(
        &mut tag_model,
        ManagerCommand::CloseWindow {
            window: Some(child),
        },
        4,
    )
    .unwrap();

    assert!(!tag_model.is_swallowed(terminal));
    assert!(tag_model.is_in_special_workspace(terminal));
    assert_eq!(
        tag_model.window_tags(terminal),
        None,
        "terminal restored into special workspace must not retain stale normal tags"
    );
    assert_eq!(
        placements(&tag_model)
            .iter()
            .filter(|p| p.window == terminal)
            .count(),
        1
    );
    CommandDispatcher::dispatch(&mut tag_model, ManagerCommand::ToggleSpecialWorkspace, 5).unwrap();
    assert!(
        !placements(&tag_model).iter().any(|p| p.window == terminal),
        "tag-mode terminal must not be duplicated onto normal tag 1"
    );
}

#[test]
fn scroller_proportion_and_unswallow_fallback_preserve_tiled_width() {
    // (a) set_initial_column_share in a non-scrolling layout uses basis points (3_500 = 35%)
    // and must survive both moving to a scrolling workspace and switching to Scrolling.
    let mut model = WorkspaceModel::new(vec![monitor("m0", 1000, 800, 0, 0)], 0).unwrap();
    model
        .set_workspace_layout_mode(0, 1, LayoutMode::VerticalStack)
        .unwrap();
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model.set_initial_column_share(WindowId(1), 3_500);

    model
        .set_workspace_layout_mode(0, 2, LayoutMode::Scrolling)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(2), None)
        .unwrap();
    model
        .move_and_follow(Some(WindowId(1)), Some(0), 2)
        .unwrap();
    assert_eq!(
        tile(&model, 1).width,
        350,
        "moving from VerticalStack to Scrolling must preserve set_initial_column_share"
    );

    model
        .set_workspace_layout_mode(0, 3, LayoutMode::VerticalStack)
        .unwrap();
    model
        .open_window(WindowId(3), None, Some(0), Some(3), None)
        .unwrap();
    model.set_initial_column_share(WindowId(3), 3_500);
    model
        .open_window(WindowId(4), None, Some(0), Some(3), None)
        .unwrap();
    model
        .set_workspace_layout_mode(0, 3, LayoutMode::Scrolling)
        .unwrap();
    model.focus_window(WindowId(3)).unwrap();
    assert_eq!(
        tile(&model, 3).width,
        350,
        "switching VerticalStack to Scrolling must reflect set_initial_column_share"
    );

    // (b) unswallow_for_child's !replaced fallback (child floated before close) and unswallow_all
    // must preserve a terminal's resized 70% column width in Scrolling mode.
    let mut scroll = WorkspaceModel::new(vec![monitor("m0", 1000, 800, 0, 0)], 0).unwrap();
    scroll
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    let terminal = WindowId(10);
    let neighbor = WindowId(11);
    let child1 = WindowId(12);
    let child2 = WindowId(13);

    scroll
        .open_window(terminal, None, Some(0), Some(1), None)
        .unwrap();
    scroll
        .open_window(neighbor, None, Some(0), Some(1), None)
        .unwrap();
    scroll.focus_window(terminal).unwrap();
    CommandDispatcher::dispatch(
        &mut scroll,
        ManagerCommand::Column(motionwm::model::ColumnChange::Width(70)),
        1,
    )
    .unwrap();
    assert_eq!(tile(&scroll, terminal.0).width, 700);

    CommandDispatcher::dispatch(
        &mut scroll,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child1,
            handle: HandleFingerprint { hwnd: 120, pid: 12 },
        },
        2,
    )
    .unwrap();
    assert!(scroll.is_swallowed(terminal));
    assert_eq!(tile(&scroll, child1.0).width, 700);

    CommandDispatcher::dispatch(&mut scroll, ManagerCommand::ToggleFloating, 3).unwrap();
    CommandDispatcher::dispatch(
        &mut scroll,
        ManagerCommand::CloseWindow {
            window: Some(child1),
        },
        4,
    )
    .unwrap();
    assert!(!scroll.is_swallowed(terminal));
    scroll.focus_window(terminal).unwrap();
    assert_eq!(
        tile(&scroll, terminal.0).width,
        700,
        "unswallow_for_child fallback must preserve terminal tiled_width"
    );

    CommandDispatcher::dispatch(
        &mut scroll,
        ManagerCommand::OpenSwallowing {
            terminal,
            window: child2,
            handle: HandleFingerprint { hwnd: 130, pid: 13 },
        },
        5,
    )
    .unwrap();
    assert!(scroll.is_swallowed(terminal));
    assert_eq!(tile(&scroll, child2.0).width, 700);

    let restored = scroll.unswallow_all();
    assert_eq!(restored, vec![terminal]);
    assert!(!scroll.is_swallowed(terminal));
    scroll.focus_window(terminal).unwrap();
    assert_eq!(
        tile(&scroll, terminal.0).width,
        700,
        "unswallow_all must preserve terminal tiled_width"
    );
}

#[test]
fn background_swallow_child_close_preserves_focus_and_deck_or_monocle_card() {
    // 1. EqualColumns: closing an unfocused swallowing child restores its terminal in-slot
    //    without stealing focus from the currently focused window.
    let mut eq = single_monitor_mode(LayoutMode::EqualColumns, 2);
    eq.focus_window(WindowId(1)).unwrap();
    CommandDispatcher::dispatch(
        &mut eq,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(1),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 501, pid: 50 },
        },
        1,
    )
    .unwrap();
    eq.focus_window(WindowId(2)).unwrap();
    assert_eq!(eq.focused_window(), Some(WindowId(2)));
    eq.close_window(Some(WindowId(3))).unwrap();
    assert!(!eq.is_swallowed(WindowId(1)));
    assert_eq!(
        eq.focused_window(),
        Some(WindowId(2)),
        "closing a background swallowing child must not steal focus"
    );

    // 2. Deck: closing an unfocused swallowing card keeps the currently viewed deck card active.
    let mut deck = single_monitor_mode(LayoutMode::Deck, 3);
    // Window 1 = master, Windows 2 & 3 = deck cards. Swallow terminal 2 with 4, then view card 3.
    deck.focus_window(WindowId(2)).unwrap();
    CommandDispatcher::dispatch(
        &mut deck,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(4),
            handle: HandleFingerprint { hwnd: 502, pid: 51 },
        },
        2,
    )
    .unwrap();
    deck.focus_window(WindowId(3)).unwrap();
    assert_eq!(deck.focused_window(), Some(WindowId(3)));
    deck.close_window(Some(WindowId(4))).unwrap();
    assert!(!deck.is_swallowed(WindowId(2)));
    assert_eq!(deck.focused_window(), Some(WindowId(3)));
    let deck_vis: Vec<WindowId> = placements(&deck).iter().map(|p| p.window).collect();
    assert!(
        deck_vis.contains(&WindowId(1)) && deck_vis.contains(&WindowId(3)),
        "Deck must keep master + active card 3 visible, got {deck_vis:?}"
    );
    assert!(
        !deck_vis.contains(&WindowId(2)),
        "restored background deck card must not replace the active card"
    );

    // 3. Monocle: closing an unfocused swallowing child (including floated fallback) keeps active card.
    let mut monocle = single_monitor_mode(LayoutMode::Monocle, 2);
    monocle.focus_window(WindowId(1)).unwrap();
    CommandDispatcher::dispatch(
        &mut monocle,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(1),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 503, pid: 52 },
        },
        3,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut monocle, ManagerCommand::ToggleFloating, 4).unwrap();
    monocle.focus_window(WindowId(2)).unwrap();
    assert_eq!(monocle.focused_window(), Some(WindowId(2)));
    monocle.close_window(Some(WindowId(3))).unwrap();
    assert!(!monocle.is_swallowed(WindowId(1)));
    assert_eq!(monocle.focused_window(), Some(WindowId(2)));
    let monocle_vis: Vec<WindowId> = placements(&monocle).iter().map(|p| p.window).collect();
    assert_eq!(monocle_vis, vec![WindowId(2)]);
}

#[test]
fn unswallow_all_unwinds_moved_chain_to_final_child_workspace() {
    // Chain A (1) -> B (2) -> C (3) on workspace 1, then move C to workspace 2 and unswallow_all().
    let mut model = single_monitor_mode(LayoutMode::EqualColumns, 1);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(1),
            window: WindowId(2),
            handle: HandleFingerprint { hwnd: 601, pid: 60 },
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 602, pid: 61 },
        },
        2,
    )
    .unwrap();
    assert!(model.is_swallowed(WindowId(1)) && model.is_swallowed(WindowId(2)));

    // Move final child C (3) to workspace 2 and switch there.
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(3)),
            monitor: Some(0),
            workspace: 2,
        },
        3,
    )
    .unwrap();
    assert_eq!(model.window(WindowId(3)).map(|w| w.workspace), Some(2));

    let restored = model.unswallow_all();
    assert_eq!(
        restored,
        vec![WindowId(2), WindowId(1)],
        "chain must unwind from final child C -> B -> A"
    );
    assert_eq!(model.window(WindowId(1)).map(|w| w.workspace), Some(2));
    assert_eq!(model.window(WindowId(2)).map(|w| w.workspace), Some(2));
    assert_eq!(model.window(WindowId(3)).map(|w| w.workspace), Some(2));
    let vis_ws2: Vec<u32> = placements(&model).iter().map(|p| p.window.0).collect();
    assert!(
        vis_ws2.contains(&1) && vis_ws2.contains(&2) && vis_ws2.contains(&3),
        "all members of moved chain must appear on workspace 2, got {vis_ws2:?}"
    );

    // Also verify moved chain into the special workspace restores all terminals into special.
    let mut sp = single_monitor_mode(LayoutMode::EqualColumns, 1);
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(1),
            window: WindowId(2),
            handle: HandleFingerprint { hwnd: 603, pid: 62 },
        },
        4,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut sp,
        ManagerCommand::OpenSwallowing {
            terminal: WindowId(2),
            window: WindowId(3),
            handle: HandleFingerprint { hwnd: 604, pid: 63 },
        },
        5,
    )
    .unwrap();
    CommandDispatcher::dispatch(&mut sp, ManagerCommand::MoveToSpecialWorkspace, 6).unwrap();
    assert!(sp.is_in_special_workspace(WindowId(3)));
    let sp_restored = sp.unswallow_all();
    assert_eq!(sp_restored, vec![WindowId(2), WindowId(1)]);
    assert!(sp.is_in_special_workspace(WindowId(1)));
    assert!(sp.is_in_special_workspace(WindowId(2)));
    assert!(sp.is_in_special_workspace(WindowId(3)));
}

#[cfg(windows)]
fn wait_send_request(
    pipe_name: &str,
    req: &motionwm::ipc::IpcRequest,
) -> motionwm::ipc::IpcResponse {
    let mut last_err = None;
    for _ in 0..50 {
        match motionwm::ipc::send_request(pipe_name, req) {
            Ok(resp) => return resp,
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    panic!("send_request failed on {pipe_name}: {last_err:?}");
}

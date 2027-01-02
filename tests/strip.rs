//! Workspaces that scroll, and the style of Niri.

use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::config::MotionConfig;
use motionwm::layout::{
    Direction, MonitorSpec, Rect, ResizeAxis, SplitAxis, TilePlacement, WindowId,
};
use motionwm::model::{
    ColumnChange, LayoutMode, ModelError, ModelTransition, WindowMode, WorkspaceModel,
};
use motionwm::timeline::intersect_rect;
use std::sync::Arc;

const NIRI: &str =
    "[layout]\nstyle = \"niri\"\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";
const HYPRLAND: &str =
    "[layout]\ndefault_mode = \"scrolling\"\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";

const TILES: &str = "[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";

fn spec(id: &str, monitor_rect: Rect) -> MonitorSpec {
    MonitorSpec {
        id: id.into(),
        monitor_rect,
        work_rect: monitor_rect,
        dpi: 96,
        inner_gap_logical_px: 10,
        outer_gap_logical_px: 10,
        initial_workspace: 1,
    }
}

/// A wide display. With 10 px of space around, two columns of 495 px and the gap between them
/// fill it.
fn wide() -> Rect {
    Rect::new(0, 0, 1020, 820)
}

struct Desk {
    model: WorkspaceModel,
    config: Arc<MotionConfig>,
    now: u64,
}

impl Desk {
    fn new(config: &str, displays: &[Rect]) -> Self {
        Self::with_bars(config, displays, 0)
    }

    /// A bar takes so many pixels on each side of every display.
    fn with_bars(config: &str, displays: &[Rect], bar: i32) -> Self {
        let specs = displays
            .iter()
            .enumerate()
            .map(|(i, &rect)| MonitorSpec {
                work_rect: rect.inset(bar),
                ..spec(&format!("d{i}"), rect)
            })
            .collect();
        let mut model = WorkspaceModel::new(specs, 0).unwrap();
        let config = MotionConfig::from_toml_str(config).unwrap();
        model.follow_config(None, &config, false);
        Self {
            model,
            config,
            now: 0,
        }
    }

    /// The user saves other settings.
    fn saves(&mut self, config: &str) {
        let before = std::mem::replace(
            &mut self.config,
            MotionConfig::from_toml_str(config).unwrap(),
        );
        self.model
            .follow_config(Some(&before.layout), &self.config, false);
    }

    fn niri(windows: u32) -> Self {
        let mut desk = Self::new(NIRI, &[wide()]);
        desk.open(1..=windows);
        desk
    }

    fn run(&mut self, command: ManagerCommand) -> ModelTransition {
        self.now += 1_000_000_000;
        CommandDispatcher::dispatch(&mut self.model, command, self.now).unwrap()
    }

    fn open(&mut self, ids: impl IntoIterator<Item = u32>) {
        for id in ids {
            self.run(ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: None,
                monitor: None,
                workspace: None,
                floating: None,
            });
        }
    }

    fn close(&mut self, id: u32) -> ModelTransition {
        self.run(ManagerCommand::CloseWindow {
            window: Some(WindowId(id)),
        })
    }

    fn focus(&mut self, id: u32) {
        self.run(ManagerCommand::FocusWindow {
            window: WindowId(id),
        });
    }

    fn step(&mut self, direction: Direction) -> u32 {
        self.run(ManagerCommand::FocusDirection { direction });
        self.focused()
    }

    fn focused(&self) -> u32 {
        self.model.focused_window().map_or(0, |w| w.0)
    }

    fn change(&mut self, change: ColumnChange) {
        self.run(ManagerCommand::Column(change));
    }

    /// Where a window of a shown strip is: x and width.
    fn at(&self, id: u32) -> (i32, i32) {
        let rect = self.rect(id);
        (rect.x, rect.width)
    }

    fn rect(&self, id: u32) -> Rect {
        let strips = self.model.strips();
        let tile = strips.tiles.iter().find(|t| t.window == WindowId(id));
        tile.unwrap_or_else(|| panic!("{id} is on no strip")).rect
    }

    fn visible(&self) -> Vec<TilePlacement> {
        let mut out = Vec::new();
        self.model.collect_visible_placements(&mut out);
        out
    }

    fn seen(&self) -> Vec<u32> {
        let mut ids: Vec<_> = self.visible().iter().map(|t| t.window.0).collect();
        ids.sort_unstable();
        ids
    }

    /// The order of the tiles on the strip of a display.
    fn order(&self, monitor: usize) -> Vec<u32> {
        let strips = self.model.strips();
        strips.on(monitor).map(|t| t.window.0).collect()
    }
}

use Direction::{Down, Left, Right, Up};

#[test]
fn a_new_window_never_resizes_the_others_and_the_view_follows_it() {
    let mut desk = Desk::niri(1);
    assert_eq!(desk.at(1), (10, 495), "one column keeps its width");
    desk.open([2]);
    assert_eq!([desk.at(1), desk.at(2)], [(10, 495), (515, 495)]);
    desk.open([3]);
    // The first one leaves the display. Its place is outside, wherever that is.
    assert_eq!([desk.at(2), desk.at(3)], [(10, 495), (515, 495)]);
    assert!(desk.rect(1).right() <= 0);
    assert_eq!(desk.at(1).1, 495);
    assert_eq!(desk.seen(), [2, 3]);
    // A window opens next to the focused one.
    desk.focus(2);
    desk.open([4]);
    assert_eq!(desk.order(0), [1, 2, 4, 3]);
    assert_eq!([desk.at(2), desk.at(4)], [(10, 495), (515, 495)]);
    assert_eq!(desk.seen(), [2, 4]);
}

#[test]
fn the_view_only_moves_when_the_focused_column_is_not_on_it() {
    let mut desk = Desk::niri(4);
    assert_eq!(desk.seen(), [3, 4]);
    assert_eq!(desk.step(Left), 3);
    assert_eq!(desk.at(3), (10, 495), "it was completely visible");
    assert_eq!(desk.step(Left), 2);
    assert_eq!([desk.at(2), desk.at(3)], [(10, 495), (515, 495)]);
    assert_eq!(desk.step(Right), 3);
    assert_eq!(desk.at(2), (10, 495));
    // The end of the strip is the end.
    for (direction, id) in [
        (Right, 4),
        (Right, 4),
        (Left, 3),
        (Left, 2),
        (Left, 1),
        (Left, 1),
    ] {
        assert_eq!(desk.step(direction), id);
    }
    assert_eq!(desk.at(1), (10, 495));
}

#[test]
fn the_wheel_moves_along_the_strip() {
    let mut desk = Desk::niri(5);
    let turn = |desk: &mut Desk, steps| {
        desk.run(ManagerCommand::ScrollStrip { monitor: 0, steps });
        desk.focused()
    };
    assert_eq!(turn(&mut desk, -1), 4);
    assert_eq!(turn(&mut desk, -2), 2);
    assert_eq!(turn(&mut desk, -9), 1);
    assert_eq!(turn(&mut desk, 3), 4);
    assert_eq!(turn(&mut desk, 9), 5);
}

#[test]
fn the_wheel_is_heard_only_where_it_moves_something() {
    let scrolls_and_steps = |desk: &Desk| {
        let areas = desk.model.wheel_areas();
        let areas = areas.iter().map(|a| (a.monitor, a.scrolls, a.steps));
        areas.collect::<Vec<_>>()
    };
    let mut desk = Desk::niri(0);
    assert_eq!(scrolls_and_steps(&desk), [(0, false, true)], "no column");
    desk.open(1..=2);
    assert_eq!(scrolls_and_steps(&desk), [(0, true, true)]);
    desk.run(ManagerCommand::ToggleFullscreen);
    assert_eq!(scrolls_and_steps(&desk), [(0, false, true)], "a game");
    desk.run(ManagerCommand::TogglePause);
    assert_eq!(scrolls_and_steps(&desk), []);

    let mut desk = Desk::new("", &[wide(), Rect::new(1020, 0, 1020, 620)]);
    desk.open(1..=2);
    assert_eq!(scrolls_and_steps(&desk), [], "nothing has changed there");
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Scrolling)));
    assert_eq!(scrolls_and_steps(&desk), [(0, true, false)]);
}

#[test]
fn closing_leaves_no_hole_and_goes_back_to_the_window_before() {
    let mut desk = Desk::niri(4);
    // 3 and 4 are visible. Without 4, the view shows 2 and 3.
    desk.close(4);
    assert_eq!(desk.focused(), 3);
    assert_eq!([desk.at(2), desk.at(3)], [(10, 495), (515, 495)]);
    // Something that closes outside of the display moves nothing on it.
    desk.close(1);
    assert_eq!([desk.at(2), desk.at(3)], [(10, 495), (515, 495)]);
    desk.close(2);
    assert_eq!(desk.at(3), (10, 495));
    desk.close(3);
    assert_eq!(desk.focused(), 0);
    assert!(desk.visible().is_empty());
}

#[test]
fn the_column_that_the_user_works_in_stays_when_one_before_it_closes() {
    let mut desk = Desk::niri(6);
    desk.focus(4);
    assert_eq!(desk.at(4), (10, 495));
    desk.focus(5);
    desk.close(2);
    assert_eq!([desk.at(4), desk.at(5)], [(10, 495), (515, 495)]);
    // A new window on another place of the strip must not move it either.
    assert_eq!(desk.order(0), [1, 3, 4, 5, 6]);
}

#[test]
fn windows_share_a_column() {
    let mut desk = Desk::niri(3);
    // 3 goes into the column of 2, below it.
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.order(0), [1, 2, 3]);
    assert_eq!(desk.rect(2), Rect::new(515, 10, 495, 395));
    assert_eq!(desk.rect(3), Rect::new(515, 415, 495, 395));
    assert_eq!(desk.at(1), (10, 495));
    assert_eq!(desk.step(Up), 2);
    assert_eq!(desk.step(Left), 1);
    // The column remembers where the user was.
    assert_eq!(desk.step(Right), 2);
    // A new window gets a column of its own behind it.
    desk.open([4]);
    assert_eq!(desk.order(0), [1, 2, 3, 4]);
    assert_eq!(desk.rect(4), Rect::new(515, 10, 495, 800));
    // It swaps its place within the column.
    desk.focus(3);
    desk.run(ManagerCommand::MoveDirection { direction: Up });
    assert_eq!(desk.order(0), [1, 3, 2, 4]);
    // And leaves the column again, to the right or to the left.
    desk.run(ManagerCommand::Stack(Right));
    assert_eq!(desk.order(0), [1, 2, 3, 4]);
    assert_eq!(desk.rect(3).height, 800);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.rect(3).height, 395);
    desk.run(ManagerCommand::Unstack);
    assert_eq!(desk.order(0), [1, 2, 3, 4]);
    assert_eq!(desk.rect(3).height, 800);
}

#[test]
fn in_niri_stacking_up_groups_a_column_as_tabs() {
    let mut desk = Desk::niri(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Up));
    assert_eq!(
        desk.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
}

#[test]
fn toggle_tabbed_folds_and_expands_a_column_while_keeping_width_and_order() {
    // Plain multi-window column surrounded by neighbors: [1, (2, 3, 4), 5].
    let mut desk = Desk::niri(5);
    desk.focus(3);
    desk.run(ManagerCommand::Stack(Left));
    desk.focus(4);
    desk.run(ManagerCommand::Stack(Left));
    desk.focus(3);
    desk.change(ColumnChange::Width(70));
    let before_at = desk.at(3);
    assert_eq!(desk.order(0), [1, 2, 3, 4, 5]);

    // Fold the whole column into one tabbed stack with focused window (3) at stack[0].
    desk.change(ColumnChange::ToggleTabbed);
    let members = desk
        .model
        .stack_members(WindowId(3))
        .expect("column should now be tabbed");
    assert_eq!(members[0], WindowId(3));
    let mut sorted = members.to_vec();
    sorted.sort_by_key(|w| w.0);
    assert_eq!(sorted, [WindowId(2), WindowId(3), WindowId(4)]);
    assert_eq!(desk.focused(), 3);
    assert_eq!(desk.at(3), before_at);
    assert_eq!(desk.rect(3).height, 800);
    assert_eq!(desk.order(0), [1, 3, 5]);

    // Switching to Dwindle afterwards keeps every visible tile valid.
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Dwindle)));
    assert_eq!(desk.seen(), [1, 3, 5]);
    for placement in desk.visible() {
        assert!(placement.rect.width > 0 && placement.rect.height > 0);
        assert_eq!(intersect_rect(placement.rect, wide()), Some(placement.rect));
    }
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Scrolling)));
    assert_eq!(desk.at(3), before_at);

    // Expanding turns all stack members back into separate vertical tiles in the same column.
    desk.change(ColumnChange::ToggleTabbed);
    for id in [2, 3, 4] {
        assert_eq!(desk.model.stack_members(WindowId(id)), None);
        assert_eq!(desk.at(id), before_at);
    }
    assert_eq!(desk.focused(), 3);
    let order = desk.order(0);
    assert_eq!(order.len(), 5);
    assert_eq!((order[0], order[4]), (1, 5));
    let ys: Vec<_> = order[1..4].iter().map(|&id| desk.rect(id).y).collect();
    assert!(
        ys.windows(2).all(|w| w[0] < w[1]),
        "tiles must stack vertically: {ys:?}"
    );
    let total_height: i32 = order[1..4].iter().map(|&id| desk.rect(id).height).sum();
    assert_eq!(total_height + 20, 800);

    // Toggling again re-tabs cleanly with focused window (3) at stack[0].
    desk.change(ColumnChange::ToggleTabbed);
    let retabbed = desk
        .model
        .stack_members(WindowId(3))
        .expect("column should be re-tabbed");
    assert_eq!(retabbed[0], WindowId(3));
    let mut sorted = retabbed.to_vec();
    sorted.sort_by_key(|w| w.0);
    assert_eq!(sorted, [WindowId(2), WindowId(3), WindowId(4)]);
    assert_eq!(desk.at(3), before_at);
    assert_eq!(desk.order(0), [1, 3, 5]);
}

#[test]
fn toggle_tabbed_folds_an_existing_sub_stack_inside_a_column() {
    let mut desk = Desk::niri(5);
    desk.focus(3);
    desk.run(ManagerCommand::Stack(Left));
    desk.focus(4);
    desk.run(ManagerCommand::Stack(Left));
    desk.focus(3);
    desk.change(ColumnChange::Width(65));
    let before_at = desk.at(3);

    // Form a sub-stack [3, 2] above unstacked tile 4 in the same column.
    desk.run(ManagerCommand::Stack(Up));
    assert_eq!(
        desk.model.stack_members(WindowId(3)),
        Some([WindowId(3), WindowId(2)].as_slice())
    );
    assert_eq!(desk.model.stack_members(WindowId(4)), None);

    // Focus 4 and toggle tabbed: folds [3, 2] and 4 into one tabbed stack with 4 at stack[0].
    desk.focus(4);
    desk.change(ColumnChange::ToggleTabbed);
    let members = desk
        .model
        .stack_members(WindowId(4))
        .expect("whole column should fold into one stack");
    assert_eq!(members[0], WindowId(4));
    let mut sorted = members.to_vec();
    sorted.sort_by_key(|w| w.0);
    assert_eq!(sorted, [WindowId(2), WindowId(3), WindowId(4)]);
    assert_eq!(desk.at(4), before_at);
    assert_eq!(desk.rect(4).height, 800);
    assert_eq!(desk.order(0), [1, 4, 5]);
}

#[test]
fn toggle_tabbed_works_on_hyprland_and_portrait_and_is_noop_otherwise() {
    // Hyprland scrolling workspace.
    let mut hypr = Desk::new(HYPRLAND, &[wide()]);
    hypr.open(1..=3);
    hypr.focus(2);
    hypr.run(ManagerCommand::Stack(Left));
    hypr.change(ColumnChange::ToggleTabbed);
    assert_eq!(
        hypr.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    hypr.change(ColumnChange::ToggleTabbed);
    assert_eq!(hypr.model.stack_members(WindowId(2)), None);
    assert_eq!(hypr.focused(), 2);

    // Portrait display (scrolling_direction = "down").
    let portrait_cfg = NIRI.replace("\"niri\"", "\"niri\"\nscrolling_direction = \"down\"");
    let mut portrait = Desk::new(&portrait_cfg, &[Rect::new(0, 0, 820, 1020)]);
    portrait.open(1..=3);
    portrait.focus(2);
    portrait.run(ManagerCommand::Stack(Down));
    let row_before = (portrait.rect(2).y, portrait.rect(2).height);
    portrait.change(ColumnChange::ToggleTabbed);
    let members = portrait
        .model
        .stack_members(WindowId(2))
        .expect("portrait row should become tabbed");
    assert_eq!(members[0], WindowId(2));
    assert_eq!(members.len(), 2);
    assert_eq!((portrait.rect(2).y, portrait.rect(2).height), row_before);
    assert_eq!(portrait.rect(2).width, 800);
    portrait.change(ColumnChange::ToggleTabbed);
    assert_eq!(portrait.model.stack_members(WindowId(2)), None);
    assert_eq!(portrait.rect(2).width, 395);
    assert_eq!(portrait.rect(3).width, 395);
    assert_eq!((portrait.rect(2).y, portrait.rect(2).height), row_before);

    // Single unstacked column is a no-op.
    let mut single = Desk::niri(2);
    let before = single.model.strips();
    single.change(ColumnChange::ToggleTabbed);
    assert_eq!(single.model.strips(), before);
    assert_eq!(single.model.stack_members(WindowId(2)), None);

    // Non-scrolling layout (EqualColumns) is a no-op.
    let mut equal = Desk::new(TILES, &[wide()]);
    equal.run(ManagerCommand::Layout(Some(LayoutMode::EqualColumns)));
    equal.open(1..=2);
    let before_visible = equal.visible();
    equal.change(ColumnChange::ToggleTabbed);
    assert_eq!(equal.visible(), before_visible);
    assert_eq!(equal.model.stack_members(WindowId(2)), None);

    // Active fullscreen is a no-op (both before and after tabbing).
    let mut fs = Desk::niri(2);
    fs.run(ManagerCommand::Stack(Left));
    fs.run(ManagerCommand::ToggleFullscreen);
    fs.change(ColumnChange::ToggleTabbed);
    assert_eq!(fs.model.stack_members(WindowId(2)), None);
    fs.run(ManagerCommand::ToggleFullscreen);
    fs.change(ColumnChange::ToggleTabbed);
    assert!(fs.model.stack_members(WindowId(2)).is_some());
    fs.run(ManagerCommand::ToggleFullscreen);
    fs.change(ColumnChange::ToggleTabbed);
    assert!(fs.model.stack_members(WindowId(2)).is_some());
}

#[test]
fn join_or_part_pulls_into_and_expels_from_tabbed_columns() {
    // Horizontal strip: pull right neighbor left into pure tabbed column [[2, 1], 3, 4].
    let mut desk = Desk::niri(4);
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::Width(60));
    desk.change(ColumnChange::ToggleTabbed);
    let stack_width = desk.at(2).1;
    assert_eq!(desk.order(0), [2, 3, 4]);

    desk.focus(3);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(
        desk.model.stack_members(WindowId(3)),
        Some([WindowId(3), WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(desk.focused(), 3);
    assert_eq!(desk.order(0), [3, 4]);
    assert_eq!(desk.at(3).1, stack_width);

    // Expel left from the 3-tab stack -> [3, [2, 1], 4].
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.focused(), 3);
    assert_eq!(desk.model.stack_members(WindowId(3)), None);
    assert_eq!(
        desk.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(desk.order(0), [3, 2, 4]);

    // Pull left neighbor (3) right back into the pure tabbed column [2, 1].
    desk.run(ManagerCommand::Stack(Right));
    assert_eq!(
        desk.model.stack_members(WindowId(3)),
        Some([WindowId(3), WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(desk.order(0), [3, 4]);
    assert_eq!(desk.at(3).1, stack_width);

    // Expel right from the 3-tab stack -> [[2, 1], 3, 4].
    desk.run(ManagerCommand::Stack(Right));
    assert_eq!(desk.focused(), 3);
    assert_eq!(desk.model.stack_members(WindowId(3)), None);
    assert_eq!(
        desk.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(desk.order(0), [2, 3, 4]);

    // Unstack detaches the focused tab into its own column and keeps focus on it.
    desk.focus(2);
    desk.run(ManagerCommand::Unstack);
    assert_eq!(desk.focused(), 2);
    assert_eq!(desk.model.stack_members(WindowId(2)), None);
    assert_eq!(desk.model.stack_members(WindowId(1)), None);
    assert_eq!(desk.order(0).len(), 4);
    assert_ne!(desk.rect(2).x, desk.rect(1).x);

    // Portrait strip: Up/Down pulls into and expels from a pure tabbed row.
    let portrait_cfg = NIRI.replace("\"niri\"", "\"niri\"\nscrolling_direction = \"down\"");
    let mut portrait = Desk::new(&portrait_cfg, &[Rect::new(0, 0, 820, 1020)]);
    portrait.open(1..=4);
    portrait.focus(2);
    portrait.run(ManagerCommand::Stack(Up));
    portrait.change(ColumnChange::Width(60));
    portrait.change(ColumnChange::ToggleTabbed);
    let row_height = portrait.rect(2).height;
    assert_eq!(portrait.order(0), [2, 3, 4]);

    portrait.focus(3);
    portrait.run(ManagerCommand::Stack(Up));
    assert_eq!(
        portrait.model.stack_members(WindowId(3)),
        Some([WindowId(3), WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(portrait.focused(), 3);
    assert_eq!(portrait.order(0), [3, 4]);
    assert_eq!(portrait.rect(3).height, row_height);

    // Expel down from tabbed row -> [[2, 1], 3, 4].
    portrait.run(ManagerCommand::Stack(Down));
    assert_eq!(portrait.focused(), 3);
    assert_eq!(portrait.model.stack_members(WindowId(3)), None);
    assert_eq!(
        portrait.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(portrait.order(0), [2, 3, 4]);

    // Expel up from remaining 2-tab row -> [2, 1, 3, 4].
    portrait.focus(2);
    portrait.run(ManagerCommand::Stack(Up));
    assert_eq!(portrait.focused(), 2);
    assert_eq!(portrait.model.stack_members(WindowId(2)), None);
    assert_eq!(portrait.model.stack_members(WindowId(1)), None);
    assert_eq!(portrait.order(0), [2, 1, 3, 4]);
}

#[test]
fn cycling_tabs_preserves_centering_anchor_and_history() {
    // 1. Centered tabbed column stays centered when cycling forward and backward.
    let mut desk = Desk::niri(4);
    desk.focus(3);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::ToggleTabbed);
    desk.change(ColumnChange::Center);
    let centered_at = desk.at(3);
    assert_eq!(centered_at, (10 + (1000 - 495) / 2, 495));

    desk.run(ManagerCommand::CycleStack { reverse: false });
    assert_eq!(desk.focused(), 2);
    assert_eq!(desk.at(2), centered_at);

    desk.run(ManagerCommand::CycleStack { reverse: true });
    assert_eq!(desk.focused(), 3);
    assert_eq!(desk.at(3), centered_at);

    // 2. Closing an earlier offscreen column after cycling tabs keeps the column anchored.
    let mut desk = Desk::niri(6);
    desk.focus(5);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::ToggleTabbed);
    desk.focus(6);
    desk.focus(5);
    assert_eq!([desk.at(5), desk.at(6)], [(10, 495), (515, 495)]);

    desk.run(ManagerCommand::CycleStack { reverse: false });
    assert_eq!(desk.focused(), 4);
    desk.close(2);
    assert_eq!([desk.at(4), desk.at(6)], [(10, 495), (515, 495)]);

    // Also stays anchored when focus has moved to the neighboring column.
    assert_eq!(desk.step(Right), 6);
    desk.close(1);
    assert_eq!([desk.at(4), desk.at(6)], [(10, 495), (515, 495)]);

    // 3. Leaving a tabbed column and stepping back remembers the active tab.
    assert_eq!(desk.step(Left), 4);
    desk.run(ManagerCommand::CycleStack { reverse: false });
    assert_eq!(desk.focused(), 5);
    assert_eq!(desk.step(Right), 6);
    assert_eq!(desk.step(Left), 5);
    assert_eq!(desk.step(Left), 3);
    assert_eq!(desk.step(Right), 5);

    // 4. Selecting an inactive stack member via FocusWindow preserves centering too.
    desk.change(ColumnChange::Center);
    let centered_x = desk.at(5);
    desk.focus(4);
    assert_eq!(desk.focused(), 4);
    assert_eq!(desk.at(4), centered_x);
}

#[test]
fn pulling_left_into_tabbed_column_keeps_viewport_anchored_and_handles_edge_cases() {
    // 1. On a >=5-column strip, pulling an unstacked window left into a pure tabbed column
    //    must keep the viewport anchored on the target column (matching normal join), rather
    //    than shifting left by one column width due to duplicate view.order entries.
    let mut desk = Desk::niri(6);
    // Columns: [1] [2] [3,4 tabbed] [5] [6]
    desk.focus(4);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::ToggleTabbed);
    desk.focus(5);
    let target_before = desk.at(4);
    assert_eq!(target_before, (10, 495));
    assert_eq!(desk.at(5), (515, 495));

    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.focused(), 5);
    assert_eq!(
        desk.model.stack_members(WindowId(5)),
        Some([WindowId(5), WindowId(4), WindowId(3)].as_slice())
    );
    assert_eq!(desk.at(5), target_before);
    assert_eq!(desk.at(6), (515, 495));

    // 2. Pulling into a tabbed column when only 2 slots remain on the strip (dwindle 2 -> 1 leaf).
    let mut two = Desk::niri(3);
    two.focus(2);
    two.run(ManagerCommand::Stack(Left));
    two.change(ColumnChange::ToggleTabbed);
    two.focus(3);
    two.run(ManagerCommand::Stack(Left));
    assert_eq!(two.focused(), 3);
    assert_eq!(
        two.model.stack_members(WindowId(3)),
        Some([WindowId(3), WindowId(2), WindowId(1)].as_slice())
    );
    two.model
        .set_workspace_layout_mode(0, 1, LayoutMode::Dwindle)
        .unwrap();
    let dwindle_tiles = two.visible();
    assert_eq!(dwindle_tiles.len(), 1);
    assert_eq!(dwindle_tiles[0].window, WindowId(3));
    assert_eq!(dwindle_tiles[0].rect, Rect::new(10, 10, 1000, 800));
    two.model
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();

    // Expelling from the sole tabbed column splits back into two columns and keeps centering.
    two.change(ColumnChange::Center);
    let centered_at = two.at(3);
    assert_eq!(centered_at, (10 + (1000 - 495) / 2, 495));
    two.run(ManagerCommand::Stack(Right));
    assert_eq!(two.focused(), 3);
    assert_eq!(two.at(3), centered_at);
    assert_eq!(two.model.stack_members(WindowId(3)), None);
    assert_eq!(
        two.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(two.order(0), [2, 3]);

    // Pulling a manually centered window into a tabbed column preserves its centering.
    let mut centered_pull = Desk::niri(6);
    centered_pull.focus(4);
    centered_pull.run(ManagerCommand::Stack(Left));
    centered_pull.change(ColumnChange::ToggleTabbed);
    centered_pull.focus(5);
    centered_pull.change(ColumnChange::Center);
    let centered_x = centered_pull.at(5);
    assert_eq!(centered_x, (10 + (1000 - 495) / 2, 495));
    centered_pull.run(ManagerCommand::Stack(Left));
    assert_eq!(centered_pull.focused(), 5);
    assert_eq!(centered_pull.at(5), centered_x);

    // Expelling a manually centered active tab keeps the expelled window centered.
    let mut centered_expel = Desk::niri(6);
    centered_expel.focus(4);
    centered_expel.run(ManagerCommand::Stack(Left));
    centered_expel.change(ColumnChange::ToggleTabbed);
    centered_expel.change(ColumnChange::Center);
    let centered_x = centered_expel.at(4);
    assert_eq!(centered_x, (10 + (1000 - 495) / 2, 495));
    centered_expel.run(ManagerCommand::Stack(Right));
    assert_eq!(centered_expel.focused(), 4);
    assert_eq!(centered_expel.at(4), centered_x);

    // 3. ToggleTabbed with a floating window focused is a no-op; folding a sub-stack while
    //    focused on the sub-stack leader merges all members cleanly.
    let mut mixed = Desk::niri(3);
    mixed.focus(2);
    mixed.run(ManagerCommand::Stack(Left));
    mixed.focus(3);
    mixed.run(ManagerCommand::Stack(Left));
    // Column 0 has vertical tiles [1, 2, 3]. Tab 2 up onto 1 -> column has [tabbed(2, 1), 3].
    mixed.focus(2);
    mixed.run(ManagerCommand::Stack(Up));
    assert_eq!(
        mixed.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    // Open a 4th window, float it, and verify ToggleTabbed while floating is a no-op.
    mixed.open([4]);
    mixed.run(ManagerCommand::ToggleFloating);
    mixed.change(ColumnChange::ToggleTabbed);
    assert_eq!(
        mixed.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    mixed.close(4);
    // Focus sub-stack leader (2) and fold the entire column [tabbed(2, 1), 3] into one stack.
    mixed.focus(2);
    mixed.change(ColumnChange::ToggleTabbed);
    assert_eq!(
        mixed.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1), WindowId(3)].as_slice())
    );
}

#[test]
fn a_column_moves_as_a_whole() {
    let mut desk = Desk::niri(4);
    desk.focus(3);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.order(0), [1, 2, 3, 4]);
    desk.run(ManagerCommand::MoveDirection { direction: Right });
    assert_eq!(desk.order(0), [1, 4, 2, 3]);
    assert_eq!(desk.at(2), desk.at(3));
    desk.run(ManagerCommand::MoveDirection { direction: Left });
    desk.run(ManagerCommand::SwapDirection { direction: Left });
    assert_eq!(desk.order(0), [2, 3, 1, 4]);
    // There is nothing beyond the end.
    let before = desk.model.strips();
    desk.run(ManagerCommand::MoveDirection { direction: Left });
    assert_eq!(desk.model.strips(), before);
}

#[test]
fn a_column_takes_other_widths() {
    let mut desk = Desk::niri(2);
    desk.change(ColumnChange::NextWidth);
    assert_eq!(desk.at(2).1, 663);
    // It has to be seen completely, so the other one makes room.
    assert_eq!(desk.at(2).0, 1010 - 663);
    assert_eq!(desk.at(1), (1010 - 663 - 10 - 495, 495));
    // Five steps, from a third to the whole display.
    for width in [831, 1000, 326, 495, 663] {
        desk.change(ColumnChange::NextWidth);
        assert_eq!(desk.at(2).1, width);
    }
    for width in [495, 326, 1000] {
        desk.change(ColumnChange::PreviousWidth);
        assert_eq!(desk.at(2).1, width);
    }
    // Then it has nothing to come back to, and gets the usual width.
    desk.change(ColumnChange::Fill);
    assert_eq!(desk.at(2), (515, 495));
    desk.change(ColumnChange::Fill);
    assert_eq!(desk.at(2), (10, 1000));
    desk.change(ColumnChange::Fill);
    assert_eq!(
        desk.at(2),
        (515, 495),
        "it comes back to its width and its place"
    );
    desk.change(ColumnChange::Width(25));
    assert_eq!(desk.at(2).1, 242);
    desk.run(ManagerCommand::Resize {
        axis: ResizeAxis::Width,
        delta_percent: 5,
    });
    assert_eq!(desk.at(2).1, 292);
    desk.change(ColumnChange::Center);
    assert_eq!(desk.at(2).0, 10 + (1000 - 292) / 2);
    desk.change(ColumnChange::Center);
    assert_eq!(desk.at(1).0, 10);
}

#[test]
fn a_column_resizes_the_height_of_its_tiles() {
    let mut desk = Desk::niri(2);
    desk.run(ManagerCommand::Stack(Left));
    let [top, bottom] = [desk.rect(1), desk.rect(2)];
    assert_eq!([top.height, bottom.height], [395, 395]);
    // The top tile keeps its top edge when it grows, and the bottom tile its bottom edge.
    for (id, delta, anchor) in [
        (1, 10, top.top()),
        (2, 10, bottom.bottom()),
        (1, -10, top.top()),
        (2, -10, bottom.bottom()),
    ] {
        desk.focus(id);
        let before = desk.rect(id);
        desk.run(ManagerCommand::Resize {
            axis: ResizeAxis::Height,
            delta_percent: delta,
        });
        let after = desk.rect(id);
        assert_eq!(
            after.height > before.height,
            delta > 0,
            "{id}: {before:?} {after:?}"
        );
        if id == 1 {
            assert_eq!(after.top(), anchor);
        } else {
            assert_eq!(after.bottom(), anchor);
        }
        let other = desk.rect(if id == 1 { 2 } else { 1 });
        assert_eq!(after.height + other.height, 790);
        assert_eq!([desk.rect(1).x, desk.rect(2).x], [top.x, top.x]);
    }
    // A tile that is alone in its column has no other height to share.
    desk.run(ManagerCommand::Stack(Right));
    let alone = desk.rect(2);
    desk.focus(2);
    desk.run(ManagerCommand::Resize {
        axis: ResizeAxis::Height,
        delta_percent: 10,
    });
    assert_eq!(desk.rect(2), alone);
}

#[test]
fn a_tile_keeps_its_minimum_height_in_a_column() {
    let mut desk = Desk::niri(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.run(ManagerCommand::LearnMinimum {
        window: WindowId(2),
        size: (1, 500),
    });
    assert_eq!([desk.rect(1).height, desk.rect(2).height], [290, 500]);
    // Growing the top cannot take any more from the bottom.
    desk.focus(1);
    let before = (desk.rect(1), desk.rect(2));
    let err = CommandDispatcher::dispatch(
        &mut desk.model,
        ManagerCommand::Resize {
            axis: ResizeAxis::Height,
            delta_percent: 10,
        },
        1,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ModelError::MinSizeRefused {
            window: WindowId(2),
            ..
        }
    ));
    assert_eq!((desk.rect(1), desk.rect(2)), before);
    // Growing the bottom is allowed, and its raw share comes closer to its minimum.
    desk.focus(2);
    desk.run(ManagerCommand::Resize {
        axis: ResizeAxis::Height,
        delta_percent: 10,
    });
    assert_eq!([desk.rect(1).height, desk.rect(2).height], [290, 500]);
}

#[test]
fn on_a_portrait_display_the_height_resizes_a_row_and_the_width_its_tiles() {
    let mut desk = Desk::new(NIRI, &[Rect::new(0, 0, 820, 1020)]);
    desk.open(1..=2);
    desk.focus(1);
    desk.run(ManagerCommand::Stack(Down));
    let [first, second] = [desk.rect(1), desk.rect(2)];
    assert_eq!([first.width, second.width], [395, 395]);
    assert_eq!([first.height, second.height], [495, 495]);
    desk.focus(1);
    desk.run(ManagerCommand::Resize {
        axis: ResizeAxis::Height,
        delta_percent: 10,
    });
    assert_eq!(desk.rect(1).height, 596);
    assert_eq!(desk.rect(2).height, 596);
    assert_eq!([desk.rect(1).width, desk.rect(2).width], [395, 395]);
    desk.run(ManagerCommand::Resize {
        axis: ResizeAxis::Width,
        delta_percent: 10,
    });
    assert!(desk.rect(1).width > 395);
    assert_eq!(desk.rect(1).height, 596);
}

#[test]
fn two_thirds_and_one_third_fill_the_display_together() {
    let mut desk = Desk::niri(2);
    desk.change(ColumnChange::PreviousWidth);
    desk.focus(1);
    desk.change(ColumnChange::NextWidth);
    let (first, second) = (desk.at(1), desk.at(2));
    assert_eq!(first.0, 10);
    assert_eq!(second.0, first.0 + first.1 + 10);
    assert!((1007..=1010).contains(&(second.0 + second.1)));
    // Three columns of a third fit as well.
    desk.change(ColumnChange::Width(33));
    desk.open([3]);
    desk.change(ColumnChange::PreviousWidth);
    assert_eq!(desk.seen(), [1, 2, 3]);
}

#[test]
fn a_column_at_a_free_edge_is_cut_off() {
    let mut desk = Desk::niri(3);
    desk.focus(1);
    desk.change(ColumnChange::Width(25));
    // 2 is complete, and 3 hangs over the edge.
    assert_eq!(
        [desk.at(1), desk.at(2), desk.at(3)],
        [(10, 242), (262, 495), (767, 495)]
    );
    assert_eq!(desk.seen(), [1, 2, 3]);
    assert!(desk.model.strips().pictures.is_empty());
}

/// A click on it has to hit what the user aimed at.
#[test]
fn a_cut_off_window_stays_below_the_mouse_until_the_button_is_up() {
    let mut desk = Desk::niri(3);
    desk.change(ColumnChange::NextWidth);
    // 2 hangs over the left edge.
    let [before, wide] = [desk.at(2), desk.at(3)];
    assert!(before.0 < 0 && desk.seen() == [2, 3]);
    let press = |desk: &mut Desk| {
        desk.model.hold_views(true);
        desk.focus(2);
        assert_eq!(desk.focused(), 2, "at once");
        assert_eq!([desk.at(2), desk.at(3)], [before, wide]);
    };
    let release = ManagerCommand::ScrollStrip {
        monitor: 0,
        steps: 0,
    };
    press(&mut desk);
    desk.run(release);
    assert!(!desk.model.holds_views());
    assert_eq!(desk.at(2), (10, 495));

    // A drag goes on with what one sees.
    desk.focus(3);
    assert_eq!([desk.at(2), desk.at(3)], [before, wide]);
    press(&mut desk);
    let window = WindowId(2);
    desk.run(ManagerCommand::BeginUserDrag { window });
    assert_eq!([desk.at(2), desk.at(3)], [before, wide]);
    let (x, y) = (wide.0 + wide.1 - 20, 400);
    desk.run(ManagerCommand::DropTile { x, y });
    assert_eq!(desk.order(0), [1, 3, 2]);
    assert!(!desk.model.holds_views());
    assert_eq!(desk.at(2), (515, 495));

    // Every other command brings the focused column in.
    let mut desk = Desk::niri(3);
    desk.change(ColumnChange::NextWidth);
    press(&mut desk);
    desk.change(ColumnChange::Width(40));
    assert_eq!(desk.at(2).0, 10);
}

#[test]
fn a_window_never_reaches_another_display() {
    let left = Rect::new(-500, 0, 500, 820);
    let mut desk = Desk::new(NIRI, &[wide(), left]);
    desk.open(1..=3);
    // The view shows 2 and 3. A wider 3 leaves a part of 2, at the edge to the other display.
    desk.change(ColumnChange::NextWidth);
    assert_eq!(desk.at(2), (1010 - 663 - 10 - 495, 495));
    let strips = desk.model.strips();
    assert!(strips.is_picture(WindowId(2)) && !strips.is_picture(WindowId(3)));
    assert_eq!(desk.seen(), [3]);
    // On the right side is no display.
    desk.focus(1);
    desk.change(ColumnChange::Width(25));
    assert_eq!(desk.seen(), [1, 2, 3]);
    assert!(desk.model.strips().pictures.is_empty());
}

/// One can see windows through the frame of some bars. A column that is hidden must not end
/// below it, or its last part would vanish at once.
#[test]
fn a_window_that_fills_the_display_is_no_picture_of_itself() {
    let mut desk = Desk::new(NIRI, &[wide(), Rect::new(1020, 0, 1020, 820)]);
    desk.open(1..=3);
    desk.focus(1);
    desk.run(ManagerCommand::Column(ColumnChange::Width(70)));
    let cut = WindowId(2);
    assert_eq!(desk.model.strips().pictures, [cut]);
    let fill = |active| ManagerCommand::SetNativeFullscreen {
        window: cut,
        active,
    };
    desk.run(fill(true));
    assert_eq!(tile(&desk, 2), wide());
    assert!(desk.model.strips().pictures.is_empty());
    desk.run(fill(false));
    assert_eq!(desk.model.strips().pictures, [cut]);
}

#[test]
fn a_strip_goes_on_below_the_frame_of_a_bar_at_its_free_end() {
    let [left, right] = [Rect::new(-500, 0, 500, 852), Rect::new(0, 0, 1052, 852)];
    let mut desk = Desk::with_bars(NIRI, &[right, left], 16);
    desk.open(1..=3);
    // The first one is hidden at the edge to the other display.
    assert_eq!(desk.at(2), (26, 495));
    assert_eq!(desk.at(1), (16 - 495, 495));
    assert_eq!(desk.seen(), [2, 3]);
    let area = right.inset(16);
    assert_eq!(
        desk.model.reaches(),
        [
            (area, Rect::from_ltrb(16, 16, 1052, 836)),
            // This one is a portrait display.
            (left.inset(16), Rect::from_ltrb(-484, 0, -16, 852)),
        ]
    );
    // The last one would begin at 1036, below the frame.
    desk.focus(1);
    assert_eq!(desk.at(3), (1052, 495));
    // One that hangs over the edge goes on there.
    desk.change(ColumnChange::Width(40));
    assert_eq!(desk.seen(), [1, 2, 3]);
    assert_eq!(desk.at(3), (26 + 394 + 10 + 495 + 10, 495));
    // Other layouts stay beside the bars.
    let mode = LayoutMode::EqualColumns;
    desk.run(ManagerCommand::SetLayoutMode {
        monitor: 0,
        workspace: 1,
        mode,
    });
    assert_eq!(desk.model.reaches()[0], (area, area));

    // Nobody sees through a wide bar, and the gaps between the columns stay even.
    let mut desk = Desk::with_bars(NIRI, &[Rect::new(0, 0, 1140, 940)], 60);
    desk.open(1..=3);
    desk.focus(1);
    assert_eq!(desk.at(3), (1080, 495));
    let area = Rect::new(60, 60, 1020, 820);
    assert_eq!(desk.model.reaches(), [(area, area)]);
    // A column hanging into a wide bar becomes a clipped picture instead of bleeding over it.
    desk.change(ColumnChange::Width(40));
    assert_eq!(desk.seen(), [1, 2]);
    assert_eq!(desk.model.strips().pictures, [WindowId(3)]);
}

#[test]
fn a_column_overflowing_into_a_wide_sidebar_is_clipped_at_the_work_area() {
    // Mirrors a 2880x1800 @ 175% display with a 105 px left shell bar and a left portrait monitor.
    let specs = vec![
        MonitorSpec {
            id: "d0".into(),
            monitor_rect: Rect::new(-1080, 0, 1080, 1920),
            work_rect: Rect::new(-1022, 10, 1012, 1900),
            dpi: 120,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 1,
        },
        MonitorSpec {
            id: "d1".into(),
            monitor_rect: Rect::new(0, 0, 2880, 1800),
            work_rect: Rect::new(105, 18, 2757, 1764),
            dpi: 168,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 1,
        },
    ];
    let config = MotionConfig::from_toml_str(
        "[layout]\nstyle = \"niri\"\nscrolling_direction = \"right\"\n\
         [gaps]\ninner_logical_px = 12\nouter_logical_px = 8",
    )
    .unwrap();
    let mut model = WorkspaceModel::new(specs, 1).unwrap();
    model.follow_config(None, &config, false);
    let mut desk = Desk {
        model,
        config,
        now: 1,
    };
    desk.open(1..=2);
    // Window 1's minimum width (1404) exceeds 50% (1354) by 50 px on the 2729 px usable area.
    // With two default-width columns (50% + 50% <= 100%), window 2 lends 50 px of slack so both
    // fit side-by-side on screen without scrolling (1404 + 21 + 1304 = 2729).
    desk.run(ManagerCommand::LearnMinimum {
        window: WindowId(1),
        size: (1404, 877),
    });
    assert_eq!(desk.focused(), 2);
    assert_eq!(desk.at(1), (119, 1404));
    assert_eq!(desk.at(2), (1544, 1304));
    assert!(desk.model.strips().pictures.is_empty());
    assert_eq!(desk.seen(), [1, 2]);
    // Explicitly cycling window 2 to 50% (Win+Alt+W) keeps total share <= 100%, so both still fit.
    desk.change(ColumnChange::Width(50));
    assert_eq!(desk.at(1), (119, 1404));
    assert_eq!(desk.at(2), (1544, 1304));
    assert!(desk.model.strips().pictures.is_empty());

    // Dragging the shared edge beside a minimum-expanded column preserves borrowed widths on the
    // initial zero-distance check and grows column 1 smoothly without overflowing the strip.
    let edge_before = desk.rect(1).right();
    desk.model.drag_edge(WindowId(1), Right, edge_before);
    assert_eq!(desk.at(1), (119, 1404));
    assert_eq!(desk.at(2), (1544, 1304));
    desk.model.drag_edge(WindowId(1), Right, edge_before + 40);
    assert_eq!(desk.at(1), (119, 1444));
    assert_eq!(desk.at(2), (1584, 1264));
    assert!(desk.model.strips().pictures.is_empty());
    // Restore column 1 and 2 to 50% before testing non-flexible overflow below.
    desk.focus(1);
    desk.change(ColumnChange::Width(50));
    desk.focus(2);
    desk.change(ColumnChange::Width(50));
    assert_eq!(desk.at(1), (119, 1404));
    assert_eq!(desk.at(2), (1544, 1304));

    // When window 2 also needs 1354 px (no slack to borrow), the pair overflows by 50 px,
    // pushing window 1's left edge to x = 69 (< 105, inside the shell sidebar) where it is
    // clipped cleanly as a picture instead of bleeding over the bar.
    desk.run(ManagerCommand::LearnMinimum {
        window: WindowId(2),
        size: (1354, 600),
    });
    assert_eq!(desk.at(1), (69, 1404));
    assert_eq!(desk.at(2), (1494, 1354));
    assert_eq!(desk.model.strips().pictures, [WindowId(1)]);
    assert_eq!(desk.seen(), [2]);
    // Focusing window 1 brings it fully inside the usable area as a live window again.
    desk.focus(1);
    assert_eq!(desk.at(1), (119, 1404));
    assert!(desk.model.strips().pictures.is_empty());
    assert_eq!(desk.seen(), [1, 2]);
}

#[test]
fn a_strip_goes_down_on_a_portrait_display() {
    let mut desk = Desk::new(NIRI, &[Rect::new(0, 0, 820, 1020)]);
    desk.open(1..=3);
    assert_eq!(desk.rect(2), Rect::new(10, 10, 800, 495));
    assert_eq!(desk.rect(3), Rect::new(10, 515, 800, 495));
    assert!(desk.rect(1).bottom() <= 0);
    // It ends there. The workspaces lie side by side.
    assert_eq!(desk.step(Down), 3);
    desk.run(ManagerCommand::MoveDirection { direction: Down });
    assert_eq!((desk.order(0), desk.focused()), (vec![1, 2, 3], 3));
    assert_eq!(desk.model.active_workspace(0), Some(1));
    assert_eq!(desk.step(Up), 2);
    // Side by side in a row.
    desk.run(ManagerCommand::Stack(Down));
    assert_eq!(desk.order(0), [1, 3, 2]);
    assert_eq!(desk.rect(3), Rect::new(10, 515, 395, 495));
    assert_eq!(desk.rect(2), Rect::new(415, 515, 395, 495));
    assert_eq!(desk.step(Left), 3);
    // The same display can scroll to the right.
    let mut desk = Desk::new(
        &NIRI.replace("\"niri\"", "\"niri\"\nscrolling_direction = \"right\""),
        &[Rect::new(0, 0, 820, 1020)],
    );
    desk.open(1..=3);
    assert_eq!(desk.rect(3), Rect::new(415, 10, 395, 1000));
}

#[test]
fn the_focused_column_can_always_stay_in_the_middle() {
    let config = NIRI.replace("\"niri\"", "\"niri\"\ncenter_focused_column = true");
    let mut desk = Desk::new(&config, &[wide()]);
    desk.open(1..=3);
    for id in [3, 2, 1] {
        desk.focus(id);
        assert_eq!(desk.at(id), (10 + (1000 - 495) / 2, 495));
    }
}

#[test]
fn in_the_style_of_hyprland_one_column_fills_the_display() {
    let mut desk = Desk::new(HYPRLAND, &[wide()]);
    desk.open([1]);
    assert_eq!(desk.at(1), (10, 1000));
    desk.open([2]);
    assert_eq!([desk.at(1), desk.at(2)], [(10, 495), (515, 495)]);
    desk.open([3]);
    assert_eq!(desk.seen(), [2, 3]);
    desk.close(3);
    desk.close(1);
    assert_eq!(desk.at(2), (10, 1000));
    assert_eq!(desk.model.open_workspace_count(0), 4);
}

#[test]
fn an_app_gets_the_space_that_it_needs() {
    let mut desk = Desk::niri(1);
    desk.run(ManagerCommand::LearnMinimum {
        window: WindowId(1),
        size: (700, 300),
    });
    assert_eq!(desk.at(1), (10, 700));
    let narrower = ManagerCommand::Resize {
        axis: ResizeAxis::Width,
        delta_percent: -5,
    };
    assert!(CommandDispatcher::dispatch(&mut desk.model, narrower, 1).is_err());
    desk.open([2]);
    // With two columns whose shares sum to <= 100% (even after cycling to 50%), window 2 lends
    // slack so both fit on screen.
    assert_eq!(desk.at(1), (10, 700));
    assert_eq!(desk.at(2), (720, 290));
    desk.change(ColumnChange::Width(50));
    assert_eq!(desk.at(1), (10, 700));
    assert_eq!(desk.at(2), (720, 290));
    // Once total shares exceed 100% (e.g. widening window 2 to 67%), the strip scrolls normally.
    desk.change(ColumnChange::Width(67));
    assert_eq!(desk.at(2), (344, 666));
    assert_eq!(desk.at(1), (344 - 10 - 700, 700));
    // Within a column as well.
    desk.run(ManagerCommand::LearnMinimum {
        window: WindowId(1),
        size: (200, 600),
    });
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!([desk.rect(1).height, desk.rect(2).height], [600, 190]);
}

#[test]
fn a_floating_window_leaves_the_strip_alone() {
    let mut desk = Desk::niri(4);
    desk.focus(2);
    let before = desk.at(3);
    desk.run(ManagerCommand::OpenWindow {
        window: WindowId(9),
        handle: None,
        monitor: None,
        workspace: None,
        floating: Some(Rect::new(300, 300, 200, 200)),
    });
    assert_eq!((desk.focused(), desk.at(3)), (9, before));
    // The wheel goes on from where the user was, and a new window opens there.
    desk.open([5]);
    assert_eq!(desk.order(0), [1, 2, 5, 3, 4]);
    desk.focus(9);
    desk.run(ManagerCommand::ScrollStrip {
        monitor: 0,
        steps: 1,
    });
    assert_eq!(desk.focused(), 3);
    desk.focus(9);
    desk.run(ManagerCommand::ToggleFloating);
    assert_eq!(desk.order(0), [1, 2, 5, 3, 9, 4]);
    desk.run(ManagerCommand::ToggleFloating);
    assert_eq!(desk.order(0), [1, 2, 5, 3, 4]);
    assert!(matches!(
        desk.model.window(WindowId(9)).unwrap().mode,
        WindowMode::Floating { .. }
    ));
}

#[test]
fn a_minimized_window_comes_back_next_to_the_focused_one() {
    let mut desk = Desk::niri(4);
    desk.run(ManagerCommand::MinimizeWindow {
        window: WindowId(4),
    });
    assert_eq!((desk.focused(), desk.order(0)), (3, vec![1, 2, 3]));
    desk.focus(1);
    desk.focus(4);
    assert_eq!(desk.order(0), [1, 4, 2, 3]);
}

#[test]
fn a_dropped_window_goes_to_the_nearest_side_of_a_tile() {
    let drop = |desk: &mut Desk, id: u32, x, y| {
        desk.run(ManagerCommand::BeginUserDrag {
            window: WindowId(id),
        });
        desk.run(ManagerCommand::DropTile { x, y });
    };
    let mut desk = Desk::niri(3);
    // 2 lies at 10..505, and 3 at 515..1010.
    drop(&mut desk, 3, 20, 400);
    assert_eq!(desk.order(0), [1, 3, 2]);
    drop(&mut desk, 3, 250, 795);
    assert_eq!(desk.order(0), [1, 3, 2], "on its own place");
    drop(&mut desk, 3, 700, 795);
    assert_eq!(desk.order(0), [1, 2, 3]);
    assert_eq!(desk.rect(2).x, desk.rect(3).x);
    assert!(desk.rect(2).y < desk.rect(3).y);
    let two = desk.rect(2);
    drop(&mut desk, 3, two.x + 100, two.y + 5);
    assert_eq!(desk.order(0), [1, 3, 2]);
}

#[test]
fn a_window_from_another_display_gets_its_place_on_the_strip() {
    let right = Rect::new(1020, 0, 1020, 820);
    let mut desk = Desk::new(NIRI, &[wide(), right]);
    desk.open(1..=3);
    desk.run(ManagerCommand::SwitchWorkspace {
        monitor: Some(1),
        workspace: 1,
    });
    desk.open(11..=13);
    desk.focus(3);
    // With a key it gets a column of its own at the near end of what is visible.
    desk.focus(11);
    desk.focus(3);
    desk.run(ManagerCommand::MoveDirection { direction: Right });
    assert_eq!(desk.order(0), [1, 2]);
    assert_eq!(desk.order(1), [3, 11, 12, 13]);
    assert_eq!(desk.model.window(WindowId(3)).unwrap().monitor, 1);
    assert_eq!(desk.rect(3), Rect::new(1030, 10, 495, 800));
    // Moving on, it passes the others one by one, and goes back at the end.
    desk.run(ManagerCommand::MoveDirection { direction: Left });
    assert_eq!(desk.order(0), [1, 2, 3]);
    // With the mouse it can go below another one.
    desk.run(ManagerCommand::BeginUserDrag {
        window: WindowId(3),
    });
    desk.run(ManagerCommand::DropTile { x: 1200, y: 790 });
    assert_eq!(desk.order(1), [11, 3, 12, 13]);
    assert_eq!(desk.rect(3).x, desk.rect(11).x);
}

#[test]
fn a_floating_window_steps_to_the_edge_and_then_to_the_next_display() {
    let portrait = Rect::new(-1000, 0, 1000, 1900);
    for (style, goes_on) in [(NIRI, true), (HYPRLAND, false)] {
        let mut desk = Desk::new(style, &[wide(), portrait]);
        desk.open([1]);
        desk.run(ManagerCommand::ToggleFloating);
        let mut moved = |direction| {
            desk.run(ManagerCommand::MoveDirection { direction });
            let window = desk.model.window(WindowId(1)).unwrap();
            let WindowMode::Floating { rect, .. } = window.mode else {
                panic!("{:?}", window.mode);
            };
            (window.monitor, rect.x, rect.right())
        };
        // Centered on wide() (usable x=10..1010, width=1000): x starts at 177, steps by 50 px.
        assert_eq!(moved(Left).1, 127);
        assert_eq!(moved(Left).1, 77);
        assert_eq!(moved(Left).1, 27);
        assert_eq!(moved(Left).1, 10);
        let next = moved(Left);
        if !goes_on {
            assert_eq!((next.0, next.1), (0, 10));
            continue;
        }
        // It comes in at the near side of portrait (usable x=-990..-10, width=980, step=49 px).
        assert_eq!((next.0, next.2), (1, -10));
        let mut cur = next;
        while cur.1 > -990 {
            let prev_x = cur.1;
            cur = moved(Left);
            assert_eq!(cur.0, 1);
            assert!(cur.1 < prev_x);
        }
        assert_eq!(cur.1, -990);
        assert_eq!(moved(Left), cur, "nothing comes after this display");
        while cur.2 < -10 {
            cur = moved(Right);
            assert_eq!(cur.0, 1);
        }
        assert_eq!(cur.2, -10);
        let back = moved(Right);
        assert_eq!((back.0, back.1), (0, 10));
    }
}

/// What the overview shows of a workspace, from left to right or from top to bottom.
fn on_board(desk: &Desk, monitor: usize, workspace: u8) -> Vec<(u32, Rect)> {
    let mut places = Vec::new();
    desk.model
        .collect_all_places(monitor, workspace, &mut places);
    places.sort_unstable_by_key(|p| (p.rect.x, p.rect.y));
    places.iter().map(|p| (p.window.0, p.rect)).collect()
}

#[test]
fn the_overview_shows_all_columns_and_the_workspaces_across_them() {
    let mut desk = Desk::niri(4);
    let x = |board: &[(u32, Rect)]| board.iter().map(|b| (b.0, b.1.x)).collect::<Vec<_>>();
    assert_eq!(desk.seen(), [3, 4]);
    let columns = [(1, -1000), (2, -495), (3, 10), (4, 515)];
    assert_eq!(x(&on_board(&desk, 0, 1)), columns);
    assert_eq!(desk.model.overview_axis(0), SplitAxis::Vertical);
    // It is the same from the next workspace, and there is nothing that does not exist.
    let step = |forward| ManagerCommand::StepWorkspace {
        monitor: None,
        forward,
        takes_window: false,
    };
    desk.run(step(true));
    assert_eq!(x(&on_board(&desk, 0, 1)), columns);
    assert!(on_board(&desk, 0, 2).is_empty() && on_board(&desk, 0, 7).is_empty());
    desk.run(step(false));
    // An arrow goes to a workspace where one sees no other window in that direction.
    let next = |desk: &Desk| [Left, Right, Up, Down].map(|d| desk.model.sees_workspace_next(d));
    assert_eq!(next(&desk), [false, false, true, true]);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(next(&desk), [false, false, false, true]);
    assert_eq!(desk.model.next_in_overview(0, true), Some(2));
    assert_eq!(desk.model.next_in_overview(0, false), None);
    // An app that fills the display hides the strip there as well.
    desk.run(ManagerCommand::ToggleFullscreen);
    assert_eq!(on_board(&desk, 0, 1).len(), 1);

    // On a portrait display, the strip goes down and the workspaces lie side by side.
    let mut desk = Desk::new(NIRI, &[Rect::new(0, 0, 820, 1020)]);
    desk.open(1..=3);
    assert_eq!(on_board(&desk, 0, 1).len(), 3);
    assert_eq!(desk.model.overview_axis(0), SplitAxis::Horizontal);
    assert_eq!(next(&desk), [true, true, false, false]);
}

#[test]
fn the_overview_of_tiles_ends_at_the_last_workspace() {
    let mut desk = Desk::new(TILES, &[wide()]);
    desk.open(1..=3);
    let count = desk.model.open_workspace_count(0) as u8;
    assert!(count > 1);
    assert_eq!(desk.model.overview_axis(0), SplitAxis::Horizontal);
    let sees = |desk: &Desk| [Left, Right, Up, Down].map(|d| desk.model.sees_workspace_next(d));
    desk.focus(2);
    assert_eq!(sees(&desk), [false; 4], "a window on both sides");
    desk.focus(3);
    assert_eq!(sees(&desk), [false, true, false, false]);
    // Everywhere else, the first one follows the last.
    assert_eq!(desk.model.next_in_overview(0, false), None);
    let last = ManagerCommand::SwitchWorkspace {
        monitor: None,
        workspace: count,
    };
    desk.run(last);
    assert_eq!(desk.model.next_in_overview(0, true), None);
    assert_eq!(desk.model.next_in_overview(0, false), Some(count - 1));
    assert_eq!(
        sees(&desk),
        [true, true, false, false],
        "an empty one has no window at all"
    );
    // One strip among the tiles turns them all, because it reaches to both sides.
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Scrolling)));
    assert_eq!(desk.model.overview_axis(0), SplitAxis::Vertical);
}

/// The user drops a window at a place of a workspace.
fn drops(desk: &mut Desk, id: u32, home: (usize, u8), at: (i32, i32)) {
    desk.run(ManagerCommand::DropOnWorkspace {
        window: WindowId(id),
        monitor: home.0,
        workspace: home.1,
        at,
        corner: (at.0 - 40, at.1 - 20),
    });
}

#[test]
fn a_window_dropped_in_the_overview_lands_where_the_pointer_was() {
    let mut desk = Desk::niri(3);
    let home = |desk: &Desk, id: u32| {
        let window = desk.model.window(WindowId(id)).unwrap();
        (window.monitor, window.workspace)
    };
    // To the empty one at the end. There is another one then.
    drops(&mut desk, 3, (0, 2), (900, 300));
    assert_eq!((home(&desk, 3), desk.focused()), ((0, 2), 3));
    assert_eq!(desk.model.active_workspace(0), Some(2));
    assert_eq!(desk.model.open_workspace_count(0), 3);
    assert_eq!(on_board(&desk, 0, 1).len(), 2);
    // To the left of the only column there, and then below the first of the two.
    drops(&mut desk, 2, (0, 2), (30, 300));
    assert_eq!(desk.order(0), [2, 3]);
    drops(&mut desk, 1, (0, 2), (250, 790));
    assert_eq!(desk.order(0), [2, 1, 3]);
    assert_eq!(desk.rect(1).x, desk.rect(2).x);
    assert!(desk.rect(1).y > desk.rect(2).y);
    // On its own workspace, it only changes its place.
    drops(&mut desk, 3, (0, 2), (15, 100));
    assert_eq!(desk.order(0), [3, 2, 1]);
    drops(&mut desk, 3, (0, 2), (15, 100));
    assert_eq!(desk.order(0), [3, 2, 1], "it is there already");
    // From there to a workspace that the display does not show at the moment.
    drops(&mut desk, 1, (0, 1), (500, 500));
    assert_eq!(home(&desk, 1), (0, 1));
    assert_eq!(desk.model.active_workspace(0), Some(1));
}

#[test]
fn a_window_can_be_dropped_next_to_a_column_beside_the_display() {
    // Another display is where the strip goes on.
    let mut desk = Desk::new(NIRI, &[wide(), Rect::new(1020, 0, 1020, 820)]);
    desk.open(1..=4);
    desk.focus(1);
    let last = on_board(&desk, 0, 1)[3];
    assert_eq!(last.0, 4);
    assert!(last.1.x > 1020);
    drops(&mut desk, 1, (0, 1), (last.1.right() - 5, 300));
    assert_eq!(desk.order(0), [2, 3, 4, 1]);
    assert_eq!(desk.model.window(WindowId(1)).unwrap().monitor, 0);
    // To the other display itself.
    drops(&mut desk, 1, (1, 1), (1500, 300));
    assert_eq!((desk.order(0), desk.order(1)), (vec![2, 3, 4], vec![1]));
    assert_eq!(desk.model.focused_monitor(), 1);
}

#[test]
fn tiles_floats_and_apps_that_fill_the_display_can_be_dropped_too() {
    let mut desk = Desk::new(TILES, &[wide()]);
    desk.open(1..=2);
    let to = |workspace| ManagerCommand::SwitchWorkspace {
        monitor: None,
        workspace,
    };
    desk.run(to(2));
    desk.open(3..=4);
    // Between the two tiles there.
    drops(&mut desk, 1, (0, 2), (500, 400));
    let x = |desk: &Desk| [3, 1, 4].map(|id| tile(desk, id).x);
    assert!(x(&desk).is_sorted(), "{:?}", x(&desk));
    // A float lands where one lets it go, in its own size.
    desk.run(ManagerCommand::ToggleFloating);
    let size = tile(&desk, 1).width;
    drops(&mut desk, 1, (0, 1), (300, 200));
    assert_eq!((tile(&desk, 1).x, tile(&desk, 1).y), (260, 180));
    assert_eq!(tile(&desk, 1).width, size);
    // At an edge, or on a column that lies beside the display, it comes onto that.
    for at in [(1000, 800), (2500, 300), (-900, 5)] {
        drops(&mut desk, 1, (0, 1), at);
        let rect = tile(&desk, 1);
        assert_eq!(rect.width, size);
        assert_eq!(intersect_rect(rect, wide()), Some(rect), "{at:?}");
    }
    // An app that fills the display makes way for the one that comes.
    desk.focus(3);
    desk.run(ManagerCommand::ToggleFullscreen);
    desk.focus(2);
    drops(&mut desk, 2, (0, 2), (500, 400));
    assert_eq!(desk.focused(), 2);
    assert_eq!(desk.seen(), [2, 3, 4]);
    // Nothing happens to a window that has just closed, or during a pause.
    desk.close(4);
    let before = desk.model.clone();
    drops(&mut desk, 4, (0, 1), (500, 400));
    desk.run(ManagerCommand::TogglePause);
    drops(&mut desk, 2, (0, 1), (500, 400));
    desk.run(ManagerCommand::TogglePause);
    assert_eq!(desk.seen(), [2, 3]);
    assert_eq!(desk.model.active_workspace(0), before.active_workspace(0));
}

fn tile(desk: &Desk, id: u32) -> Rect {
    let visible = desk.visible();
    let tile = visible.iter().find(|t| t.window == WindowId(id));
    tile.unwrap_or_else(|| panic!("nobody sees {id}")).rect
}

#[test]
fn the_line_between_two_columns_follows_the_mouse() {
    let drag = |desk: &mut Desk, id: u32, side, to| {
        let window = WindowId(id);
        desk.run(ManagerCommand::BeginUserDrag { window });
        desk.run(ManagerCommand::DragEdges {
            window,
            edges: [Some((side, to)), None],
        });
        desk.rect(id).edge_for_test(side)
    };
    // Both columns are on the display, with nothing outside. They share the space.
    let mut desk = Desk::niri(2);
    assert_eq!(drag(&mut desk, 1, Right, 405), 405);
    assert_eq!([desk.at(1), desk.at(2)], [(10, 395), (415, 595)]);
    assert_eq!(drag(&mut desk, 2, Left, 515), 515);
    assert_eq!([desk.at(1), desk.at(2)], [(10, 495), (515, 495)]);
    // The edge of the display is no line.
    assert!(!desk.model.has_line(WindowId(1), Left));
    assert!(!desk.model.has_line(WindowId(2), Right));
    desk.change(ColumnChange::Width(25));
    assert!(desk.model.has_line(WindowId(2), Right));
    assert_eq!(drag(&mut desk, 2, Right, 1005), 1005);
    assert_eq!([desk.at(1), desk.at(2)], [(10, 495), (515, 490)]);

    // With more on both sides, the strip moves.
    let mut desk = Desk::niri(5);
    desk.focus(3);
    desk.focus(2);
    desk.focus(3);
    assert_eq!([desk.at(2), desk.at(3)], [(10, 495), (515, 495)]);
    assert_eq!(drag(&mut desk, 3, Left, 415), 415);
    assert_eq!([desk.at(2), desk.at(3)], [(-90, 495), (415, 595)]);
    assert_eq!(drag(&mut desk, 3, Left, 615), 615);
    assert_eq!([desk.at(2), desk.at(3)], [(110, 495), (615, 395)]);
    assert_eq!(drag(&mut desk, 3, Right, 900), 900);
    assert_eq!([desk.at(3), desk.at(4)], [(615, 285), (910, 495)]);
    assert!(desk.model.has_line(WindowId(4), Left));
}

#[test]
fn the_line_within_a_column_moves_too() {
    let mut desk = Desk::niri(2);
    desk.run(ManagerCommand::Stack(Left));
    let window = WindowId(1);
    desk.run(ManagerCommand::BeginUserDrag { window });
    desk.run(ManagerCommand::DragEdges {
        window,
        edges: [None, Some((Down, 305))],
    });
    assert_eq!(desk.rect(1).bottom(), 305);
    assert_eq!(desk.rect(2), Rect::new(10, 315, 495, 495));
    desk.focus(2);
    desk.run(ManagerCommand::Resize {
        axis: ResizeAxis::Height,
        delta_percent: 10,
    });
    assert!(desk.rect(2).height > 560);
}

#[test]
fn there_is_always_one_more_empty_workspace() {
    let mut desk = Desk::niri(0);
    assert_eq!(desk.model.open_workspace_count(0), 1);
    desk.open([1]);
    assert_eq!(desk.model.open_workspace_count(0), 2);
    let down = ManagerCommand::StepWorkspace {
        monitor: None,
        forward: true,
        takes_window: false,
    };
    desk.run(down);
    assert_eq!(desk.model.active_workspace(0), Some(2));
    desk.run(down);
    assert_eq!(
        desk.model.active_workspace(0),
        Some(2),
        "that is the last one"
    );
    desk.open([2]);
    assert_eq!(desk.model.open_workspace_count(0), 3);
    // A number behind the last one means the last one.
    desk.run(ManagerCommand::SwitchWorkspace {
        monitor: None,
        workspace: 8,
    });
    assert_eq!(desk.model.active_workspace(0), Some(3));
    desk.open([3]);
    desk.run(ManagerCommand::MoveAndFollow {
        window: None,
        monitor: None,
        workspace: 9,
    });
    assert_eq!(desk.model.window(WindowId(3)).unwrap().workspace, 4);
    assert_eq!(desk.model.open_workspace_count(0), 5);
    // 3 is empty now, and goes away once nobody looks at it.
    assert!(desk.model.tidy_workspaces());
    assert!(!desk.model.tidy_workspaces());
    assert_eq!(desk.model.active_workspace(0), Some(3));
    assert_eq!(desk.model.window(WindowId(3)).unwrap().workspace, 3);
    assert_eq!(desk.model.open_workspace_count(0), 4);
    assert_eq!(
        desk.model.workspace_layout_mode(0, 4),
        Some(LayoutMode::Scrolling)
    );
}

#[test]
fn the_end_of_a_column_leads_to_the_next_workspace() {
    let mut desk = Desk::niri(1);
    assert_eq!(desk.step(Down), 0);
    assert_eq!(desk.model.active_workspace(0), Some(2));
    assert_eq!(desk.step(Down), 0);
    assert_eq!(desk.model.active_workspace(0), Some(2));
    assert_eq!(desk.step(Up), 1);
    // The window comes along.
    desk.run(ManagerCommand::MoveDirection { direction: Down });
    assert_eq!(
        (desk.focused(), desk.model.active_workspace(0)),
        (1, Some(2))
    );
    desk.model.tidy_workspaces();
    assert_eq!(desk.model.active_workspace(0), Some(1));
    // First it goes through the column.
    desk.open([2]);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.step(Up), 1);
    desk.run(ManagerCommand::MoveDirection { direction: Down });
    assert_eq!(desk.order(0), [2, 1]);
    desk.run(ManagerCommand::MoveDirection { direction: Down });
    assert_eq!(desk.model.active_workspace(0), Some(2));
    // A display in this direction comes first.
    let below = Rect::new(0, 820, 1020, 820);
    let mut desk = Desk::new(NIRI, &[wide(), below]);
    desk.open([1]);
    desk.step(Down);
    assert_eq!(desk.model.focused_monitor(), 1);
    assert_eq!(desk.model.active_workspace(0), Some(1));
}

#[test]
fn workspaces_with_a_name_or_a_rule_stay() {
    let config = format!(
        "{NIRI}\n[[workspaces]]\nname = \"code\"\nworkspace = 2\n[[rules]]\nname = \"chat\"\nprocess_equals = \"chat\"\naction = \"route\"\nworkspace = 3"
    );
    let mut desk = Desk::new(&config, &[wide()]);
    assert_eq!(desk.model.open_workspace_count(0), 3);
    desk.open([1]);
    assert!(!desk.model.tidy_workspaces());
    assert_eq!(desk.model.open_workspace_count(0), 3);
}

#[test]
fn the_layout_of_a_workspace_can_change_there_and_back() {
    let mut desk = Desk::niri(4);
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Right));
    desk.change(ColumnChange::Width(70));
    let before = desk.model.strips();
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Dwindle)));
    assert_eq!(desk.seen(), [1, 2, 3, 4]);
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Scrolling)));
    assert_eq!(desk.model.strips(), before);
}

#[test]
fn the_style_can_change_while_windows_are_open() {
    let switch = |workspace| ManagerCommand::SwitchWorkspace {
        monitor: None,
        workspace,
    };
    let mut desk = Desk::new(TILES, &[wide()]);
    let empty = desk.model.open_workspace_count(0);
    desk.open(1..=5);
    desk.run(switch(3));
    desk.open(6..=7);
    // One that the user has given another layout.
    desk.run(ManagerCommand::Layout(Some(LayoutMode::Rows)));
    desk.run(switch(1));
    desk.focus(2);
    assert_eq!(desk.seen(), [1, 2, 3, 4, 5]);
    let tiles: Vec<_> = desk.visible();

    desk.saves(NIRI);
    // Every tile is a column now, in the same order. The one with the focus is on the display.
    assert_eq!(desk.order(0), [1, 2, 3, 4, 5]);
    assert_eq!((desk.focused(), desk.seen()), (2, vec![1, 2]));
    assert_eq!([desk.at(1), desk.at(2)], [(10, 495), (515, 495)]);
    // The workspaces that nobody uses are gone, but for the one at the end.
    desk.model.tidy_workspaces();
    assert_eq!(desk.model.open_workspace_count(0), 3);
    desk.run(switch(2));
    assert_eq!((desk.order(0), desk.seen()), (vec![6, 7], vec![6, 7]));
    desk.run(switch(3));
    assert!(desk.seen().is_empty());
    desk.run(switch(1));

    // Saving the same settings again changes nothing. Another direction does.
    let strips = desk.model.strips();
    desk.saves(NIRI);
    assert_eq!(desk.model.strips(), strips);
    desk.saves(&NIRI.replace("\n[gaps]", "\nscrolling_direction = \"down\"\n[gaps]"));
    assert_eq!(desk.order(0), [1, 2, 3, 4, 5]);
    assert_eq!(desk.rect(2).width, 1000);

    desk.saves(TILES);
    assert_eq!(desk.focused(), 2);
    assert_eq!(desk.visible(), tiles, "they are back where they were");
    assert_eq!(desk.model.open_workspace_count(0), empty);
    desk.run(switch(2));
    assert_eq!(desk.seen(), [6, 7]);
}

#[test]
fn one_can_save_and_load_the_columns() {
    let mut desk = Desk::niri(3);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::Width(30));
    desk.run(ManagerCommand::SaveLayout);
    let saved = desk.model.strips();
    desk.run(ManagerCommand::Unstack);
    desk.change(ColumnChange::Width(60));
    desk.focus(3);
    desk.run(ManagerCommand::LoadLayout);
    assert_eq!(desk.model.strips(), saved);
}

#[test]
fn a_column_that_fills_the_display_needs_no_gaps() {
    let config = NIRI.replace("[gaps]", "scrolling_columns = 1\nsmart_gaps = true\n[gaps]");
    let mut desk = Desk::new(&config, &[wide()]);
    desk.open([1]);
    assert_eq!(desk.rect(1), wide());
    desk.open([2]);
    assert_eq!(desk.rect(2), wide().inset(10));
    desk.close(1);
    desk.run(ManagerCommand::Column(ColumnChange::Width(50)));
    assert_eq!(desk.at(2), (10, 495));
}

#[test]
fn a_saved_layout_stays_when_the_limit_gets_lower() {
    let mut desk = Desk::niri(1);
    let to = |workspace| ManagerCommand::SwitchWorkspace {
        monitor: None,
        workspace,
    };
    for id in 2..=4 {
        desk.run(to(id as u8));
        desk.open([id]);
    }
    desk.run(ManagerCommand::SaveLayout);
    desk.close(4);
    desk.run(to(1));
    assert_eq!(desk.model.open_workspace_count(0), 5);
    let limits = "local_workspaces_per_monitor = 2\nmax_workspaces_per_monitor = 2\n[gaps]";
    desk.saves(&NIRI.replace("[gaps]", limits));
    assert_eq!(
        desk.model.open_workspace_count(0),
        4,
        "without an empty one"
    );
}

#[test]
fn a_strip_survives_a_display_without_any_room() {
    for (config, display) in [
        (NIRI, wide()),
        (HYPRLAND, wide()),
        (NIRI, Rect::new(0, 0, 820, 1020)),
    ] {
        // A bar takes all of it, or the gaps do.
        for bar in [505, 510] {
            let mut desk = Desk::with_bars(config, &[display], bar);
            desk.open(1..=3);
            desk.step(Direction::Left);
            for change in [
                ColumnChange::NextWidth,
                ColumnChange::Fill,
                ColumnChange::Center,
                ColumnChange::Width(40),
            ] {
                desk.run(ManagerCommand::Column(change));
            }
            for direction in [
                Direction::Left,
                Direction::Right,
                Direction::Up,
                Direction::Down,
            ] {
                for command in [
                    ManagerCommand::MoveDirection { direction },
                    ManagerCommand::Stack(direction),
                    ManagerCommand::FocusDirection { direction },
                ] {
                    // It may refuse that.
                    let _ = CommandDispatcher::dispatch(&mut desk.model, command, 1);
                }
            }
            for window in 1..=3 {
                desk.focus(window);
            }
            desk.close(2);
            assert_eq!(desk.model.all_windows().count(), 2);
            assert!(desk.model.strips().tiles.is_empty(), "nobody sees them");
        }
    }
}

#[test]
fn the_config_is_checked() {
    for (toml, is_good) in [
        (
            "[layout]\nstyle = \"niri\"\ncolumn_widths = [25, 33.33, 50]",
            true,
        ),
        ("[layout]\ncolumn_widths = []", false),
        ("[layout]\ncolumn_widths = [50, 25]", false),
        ("[layout]\ncolumn_widths = [5]", false),
        ("[layout]\ncolumn_widths = [101]", false),
        ("[layout]\nstyle = \"sway\"", false),
        ("[layout]\nscrolling_direction = \"left\"", false),
        (
            "[layout]\nscrolling_direction = \"down\"\ncenter_focused_column = true",
            true,
        ),
        (
            "[[workspaces]]\nname = \"a\"\nworkspace = 1\nscrolling_direction = \"down\"",
            true,
        ),
    ] {
        assert_eq!(MotionConfig::from_toml_str(toml).is_ok(), is_good, "{toml}");
    }
    let config = MotionConfig::from_toml_str(NIRI).unwrap();
    let again = MotionConfig::from_toml_str(&toml::to_string(&*config).unwrap()).unwrap();
    assert_eq!(config, again);
}

trait Edge {
    fn edge_for_test(self, side: Direction) -> i32;
}

impl Edge for Rect {
    fn edge_for_test(self, side: Direction) -> i32 {
        match side {
            Left => self.left(),
            Right => self.right(),
            Up => self.top(),
            Down => self.bottom(),
        }
    }
}

/// Small and always the same. Good enough to try many things.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// `SEEDS` is for a longer run.
#[test]
fn whatever_happens_a_strip_stays_in_order() {
    let seeds = std::env::var("SEEDS").map_or(12, |seeds| seeds.parse().unwrap());
    let displays = [
        Rect::new(-1000, 0, 1000, 1900),
        Rect::new(0, 0, 2880, 1800),
        Rect::new(2880, 200, 1600, 900),
    ];
    for (style, seed) in [NIRI, HYPRLAND]
        .into_iter()
        .flat_map(|s| (1..=seeds).map(move |n| (s, n)))
    {
        let mut desk = Desk::new(style, &displays);
        let mut dice = Dice(seed * 7919);
        let mut next = 1;
        for step in 0..400 {
            let any: Vec<_> = desk.model.all_windows().map(|w| w.id).collect();
            let some = (!any.is_empty()).then(|| any[dice.roll(any.len() as u64) as usize]);
            let direction = [Left, Right, Up, Down][dice.roll(4) as usize];
            let monitor = dice.roll(3) as usize;
            // Now and then, the user saves other settings.
            if dice.roll(60) == 0 {
                desk.saves([NIRI, HYPRLAND, TILES][dice.roll(3) as usize]);
                check(
                    &desk,
                    &displays,
                    &format!("seed {seed}, step {step}: saves"),
                );
            }
            let command = match (dice.roll(21), some) {
                (0..=3, _) if any.len() < 14 => {
                    next += 1;
                    ManagerCommand::OpenWindow {
                        window: WindowId(next),
                        handle: None,
                        monitor: None,
                        workspace: None,
                        floating: (dice.roll(8) == 0).then_some(Rect::new(300, 300, 400, 300)),
                    }
                }
                (4 | 5, Some(window)) => ManagerCommand::CloseWindow {
                    window: Some(window),
                },
                (6, Some(window)) => ManagerCommand::FocusWindow { window },
                (7 | 8, _) => ManagerCommand::FocusDirection { direction },
                (9, Some(_)) if dice.roll(3) == 0 => ManagerCommand::SwapDirection { direction },
                (9, Some(_)) => ManagerCommand::MoveDirection { direction },
                (10 | 11, Some(_)) => ManagerCommand::Stack(direction),
                (12, Some(window)) => ManagerCommand::LearnMinimum {
                    window,
                    size: (dice.roll(900) as i32, dice.roll(700) as i32),
                },
                (13, _) => ManagerCommand::Column(match dice.roll(6) {
                    0 => ColumnChange::NextWidth,
                    1 => ColumnChange::PreviousWidth,
                    2 => ColumnChange::Fill,
                    3 => ColumnChange::Center,
                    4 => ColumnChange::ToggleTabbed,
                    _ => ColumnChange::Width(10 + dice.roll(91) as u8),
                }),
                (14, _) => ManagerCommand::ScrollStrip {
                    monitor,
                    steps: dice.roll(7) as i32 - 3,
                },
                (15, _) => ManagerCommand::StepWorkspace {
                    monitor: Some(monitor),
                    forward: dice.roll(2) == 0,
                    takes_window: some.is_some() && dice.roll(2) == 0,
                },
                (16, Some(window)) => {
                    let axis = dice.roll(2) == 0;
                    let side = if axis { [Left, Right] } else { [Up, Down] };
                    let to = dice.roll(3000) as i32 - 200;
                    ManagerCommand::DragEdges {
                        window,
                        edges: [Some((side[dice.roll(2) as usize], to)), None],
                    }
                }
                (17, Some(window)) => {
                    desk.run(ManagerCommand::BeginUserDrag { window });
                    ManagerCommand::DropTile {
                        x: dice.roll(5400) as i32 - 950,
                        y: dice.roll(900) as i32,
                    }
                }
                (18, Some(_)) => ManagerCommand::ToggleFloating,
                (19, Some(_)) => ManagerCommand::ToggleFullscreen,
                (20, Some(window)) => ManagerCommand::DropOnWorkspace {
                    window,
                    monitor,
                    workspace: 1 + dice.roll(4) as u8,
                    at: (dice.roll(5400) as i32 - 950, dice.roll(900) as i32),
                    corner: (dice.roll(2000) as i32, dice.roll(900) as i32),
                },
                _ => continue,
            };
            let before = desk.model.clone();
            let failed = CommandDispatcher::dispatch(&mut desk.model, command, step).is_err();
            if failed {
                desk.model = before.clone();
            }
            if dice.roll(6) == 0 {
                desk.model.tidy_workspaces();
            }
            check(
                &desk,
                &displays,
                &format!("seed {seed}, step {step}: {command:?}"),
            );
        }
    }
}

fn check(desk: &Desk, displays: &[Rect], what: &str) {
    let model = &desk.model;
    let strips = model.strips();
    let visible = desk.visible();
    for (monitor, &display) in displays.iter().enumerate() {
        let tiles: Vec<_> = strips.on(monitor).collect();
        let area = model.monitor_usable_rect(monitor).unwrap();
        for (i, tile) in tiles.iter().enumerate() {
            assert!(
                tile.rect.width > 0 && tile.rect.height > 0,
                "{what}: {tile:?}"
            );
            let is_seen = visible.iter().any(|t| t.window == tile.window);
            assert!(!(is_seen && strips.is_picture(tile.window)), "{what}");
            let waits = |t: &TilePlacement| {
                !strips.is_picture(t.window) && visible.iter().all(|v| v.window != t.window)
            };
            if !is_seen && !strips.is_picture(tile.window) {
                assert!(
                    !tile.rect.overlaps(display),
                    "{what}: {tile:?} lies on {display}"
                );
            }
            for other in &tiles[..i] {
                let Some(part) = intersect_rect(tile.rect, other.rect) else {
                    continue;
                };
                // The first one beside the display keeps clear of the edge, and can lie on a
                // bit of the next one there. Nobody sees any of them.
                let is_little = part.width.min(part.height) <= 16;
                assert!(
                    is_little && waits(tile) && waits(other),
                    "{what}: {tile:?} {other:?}"
                );
            }
        }
        for tile in visible.iter().filter(|t| t.monitor == monitor) {
            let is_tiled = model.window(tile.window).unwrap().mode == WindowMode::Tiling;
            for (m, other) in displays.iter().enumerate() {
                let reaches = m != monitor && tile.rect.overlaps(*other);
                assert!(
                    !is_tiled || !reaches,
                    "{what}: {tile:?} reaches display {m}"
                );
            }
        }
        // One sees the whole tile that has the focus.
        if model.focused_monitor() == monitor
            && let Some(focused) = model.focused_window()
            && let Some(tile) = tiles.iter().find(|t| t.window == focused)
        {
            let r = tile.rect;
            assert!(
                r.x >= area.x && r.y >= area.y && r.right() <= area.right(),
                "{what}: {r} in {area}"
            );
        }
    }
    // Every window is on a workspace that exists.
    for window in model.all_windows() {
        let count = model.open_workspace_count(window.monitor);
        assert!(usize::from(window.workspace) <= count, "{what}: {window:?}");
    }
}

#[test]
fn moving_between_workspaces_preserves_column_width() {
    // Niri allows moving into an empty workspace without fills_alone widening it.
    let mut empty = Desk::niri(2);
    let default = empty.rect(2).width;
    empty.change(ColumnChange::Width(70));
    let custom = empty.rect(2).width;
    assert_ne!(custom, default);
    empty.run(ManagerCommand::MoveAndFollow {
        window: None,
        monitor: None,
        workspace: 2,
    });
    assert_eq!(empty.model.window(WindowId(2)).unwrap().workspace, 2);
    assert_eq!(empty.rect(2).width, custom);
    empty.run(ManagerCommand::MoveAndFollow {
        window: None,
        monitor: None,
        workspace: 1,
    });
    assert_eq!(empty.rect(2).width, custom);
    assert_eq!(empty.rect(1).width, default);

    // Cover MoveAndFollow, SendToWorkspace, and DropOnWorkspace in both Niri and Hyprland
    // scrolling styles, keeping 2+ windows on workspace 2 so fills_alone cannot mask bugs.
    for style in [NIRI, HYPRLAND] {
        for how in 0..3 {
            let mut desk = Desk::new(style, &[wide()]);
            desk.open(1..=2);
            let default = desk.rect(2).width;
            desk.run(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 2,
            });
            desk.open([10, 11]);
            desk.run(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            });
            desk.focus(2);
            desk.change(ColumnChange::Width(70));
            let custom = desk.rect(2).width;
            assert_ne!(custom, default);

            match how {
                0 => {
                    desk.run(ManagerCommand::MoveAndFollow {
                        window: None,
                        monitor: None,
                        workspace: 2,
                    });
                }
                1 => {
                    desk.run(ManagerCommand::SendToWorkspace {
                        monitor: None,
                        workspace: 2,
                    });
                    desk.run(ManagerCommand::SwitchWorkspace {
                        monitor: None,
                        workspace: 2,
                    });
                }
                _ => {
                    drops(&mut desk, 2, (0, 2), (995, 410));
                    assert_eq!(desk.rect(2).height, 800);
                }
            }

            assert_eq!(desk.model.window(WindowId(2)).unwrap().workspace, 2);
            assert_eq!(desk.rect(2).width, custom, "how={how}");
            assert_eq!(desk.rect(10).width, default, "how={how}");
            assert_eq!(desk.rect(11).width, default, "how={how}");
        }
    }
}

#[test]
fn moving_across_monitors_preserves_column_width() {
    let right = Rect::new(1020, 0, 1020, 820);
    for style in [NIRI, HYPRLAND] {
        for how in 0..3 {
            let mut desk = Desk::new(style, &[wide(), right]);
            desk.open(1..=3);
            let default = desk.rect(2).width;
            desk.run(ManagerCommand::SwitchWorkspace {
                monitor: Some(1),
                workspace: 1,
            });
            desk.open([11, 12]);
            desk.run(ManagerCommand::SwitchWorkspace {
                monitor: Some(0),
                workspace: 1,
            });
            desk.focus(2);
            desk.change(ColumnChange::Width(70));
            let custom = desk.rect(2).width;
            assert_ne!(custom, default);

            match how {
                0 => {
                    desk.run(ManagerCommand::MoveAndFollow {
                        window: None,
                        monitor: Some(1),
                        workspace: 1,
                    });
                }
                1 => {
                    desk.run(ManagerCommand::SendToWorkspace {
                        monitor: Some(1),
                        workspace: 1,
                    });
                    desk.run(ManagerCommand::SwitchWorkspace {
                        monitor: Some(1),
                        workspace: 1,
                    });
                }
                _ => {
                    drops(&mut desk, 2, (1, 1), (2015, 410));
                    assert_eq!(desk.rect(2).height, 800);
                }
            }

            assert_eq!(desk.model.window(WindowId(2)).unwrap().monitor, 1);
            assert_eq!(desk.rect(2).width, custom, "how={how}");
            assert_eq!(desk.rect(1).width, default, "how={how}");
            assert_eq!(desk.rect(11).width, default, "how={how}");
            assert_eq!(desk.rect(12).width, default, "how={how}");
        }
    }
}

#[test]
fn expelling_from_vertical_column_preserves_column_width() {
    // Window 2 has custom width before joining default-width column 1.
    let mut desk = Desk::niri(3);
    let default = desk.rect(1).width;
    desk.focus(2);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(2).width;
    assert_ne!(custom, default);

    for expel in [
        ManagerCommand::Unstack,
        ManagerCommand::Stack(Right),
        ManagerCommand::Stack(Left),
    ] {
        desk.focus(2);
        desk.run(ManagerCommand::Stack(Left));
        assert_eq!(desk.rect(1).width, default);
        assert_eq!(desk.rect(2).width, default);
        desk.run(expel);
        assert_eq!(desk.rect(2).width, custom, "{expel:?}");
        assert_eq!(desk.rect(1).width, default, "{expel:?}");
    }

    // Joining right into column 3 and expelling left also restores window 2's width.
    let mut desk = Desk::niri(3);
    let default = desk.rect(3).width;
    desk.focus(2);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(2).width;
    assert_ne!(custom, default);
    desk.run(ManagerCommand::Stack(Right));
    assert_eq!(desk.rect(2).width, default);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.rect(2).width, custom);
    assert_eq!(desk.rect(3).width, default);

    // Resizing a stacked vertical column [1, 2] propagates to both windows when either is expelled.
    for (target, expel) in [
        (2, ManagerCommand::Unstack),
        (2, ManagerCommand::Stack(Right)),
        (1, ManagerCommand::Stack(Left)),
    ] {
        let mut desk = Desk::niri(3);
        let default = desk.rect(1).width;
        desk.focus(2);
        desk.run(ManagerCommand::Stack(Left));
        desk.change(ColumnChange::Width(70));
        let col_w = desk.rect(2).width;
        assert_ne!(col_w, default);

        desk.focus(target);
        desk.run(expel);
        assert_eq!(desk.rect(1).width, col_w, "target={target}, {expel:?}");
        assert_eq!(desk.rect(2).width, col_w, "target={target}, {expel:?}");
    }
}

#[test]
fn expelling_from_tabbed_column_preserves_column_width() {
    // Window 3 has custom width before joining a default-width tabbed column [2, 1].
    let mut desk = Desk::niri(4);
    let default = desk.rect(1).width;
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::ToggleTabbed);
    desk.focus(3);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(3).width;
    assert_ne!(custom, default);

    for (join, expel) in [
        (Left, ManagerCommand::Stack(Right)),
        (Left, ManagerCommand::Stack(Left)),
        (Right, ManagerCommand::Unstack),
    ] {
        desk.focus(3);
        desk.run(ManagerCommand::Stack(join));
        assert_eq!(
            desk.model.stack_members(WindowId(3)),
            Some([WindowId(3), WindowId(2), WindowId(1)].as_slice())
        );
        assert_eq!(desk.rect(3).width, default);
        desk.run(expel);
        assert_eq!(desk.model.stack_members(WindowId(3)), None);
        assert_eq!(
            desk.model.stack_members(WindowId(2)),
            Some([WindowId(2), WindowId(1)].as_slice())
        );
        assert_eq!(desk.rect(3).width, custom, "{expel:?}");
        assert_eq!(desk.rect(2).width, default, "{expel:?}");
    }

    // Tabbing via Stack(Up) after joining keeps the window's pre-stack width on expel.
    for expel in [ManagerCommand::Stack(Right), ManagerCommand::Unstack] {
        let mut desk = Desk::niri(3);
        let default = desk.rect(1).width;
        desk.focus(2);
        desk.change(ColumnChange::Width(70));
        let custom = desk.rect(2).width;
        assert_ne!(custom, default);
        desk.run(ManagerCommand::Stack(Left));
        desk.focus(2);
        desk.run(ManagerCommand::Stack(Up));
        assert_eq!(
            desk.model.stack_members(WindowId(2)),
            Some([WindowId(2), WindowId(1)].as_slice())
        );
        assert_eq!(desk.rect(2).width, default);
        desk.run(expel);
        assert_eq!(desk.model.stack_members(WindowId(2)), None);
        assert_eq!(desk.rect(2).width, custom, "{expel:?}");
        assert_eq!(desk.rect(1).width, default, "{expel:?}");
    }

    // Resizing a tabbed column [2, 1] preserves the new width for both windows on expel.
    for (cycle, expel) in [
        (false, ManagerCommand::Stack(Right)),
        (false, ManagerCommand::Stack(Left)),
        (false, ManagerCommand::Unstack),
        (true, ManagerCommand::Unstack),
    ] {
        let mut desk = Desk::niri(3);
        let default = desk.rect(1).width;
        desk.focus(2);
        desk.run(ManagerCommand::Stack(Left));
        desk.change(ColumnChange::ToggleTabbed);
        desk.change(ColumnChange::Width(70));
        let col_w = desk.rect(2).width;
        assert_ne!(col_w, default);

        if cycle {
            desk.run(ManagerCommand::CycleStack { reverse: false });
            assert_eq!(desk.focused(), 1);
        }
        desk.run(expel);
        assert_eq!(desk.rect(2).width, col_w, "cycle={cycle}, {expel:?}");
        assert_eq!(desk.rect(1).width, col_w, "cycle={cycle}, {expel:?}");
    }
}

#[test]
fn minimizing_and_unminimizing_preserves_column_width() {
    // Plain tiled window minimized via MinimizeWindow or ToggleMinimized and restored via FocusWindow.
    for style in [NIRI, HYPRLAND] {
        for use_toggle in [false, true] {
            let mut desk = Desk::new(style, &[wide()]);
            desk.open(1..=3);
            let default = desk.rect(1).width;
            desk.focus(2);
            desk.change(ColumnChange::Width(70));
            let custom = desk.rect(2).width;
            assert_ne!(custom, default);

            if use_toggle {
                desk.run(ManagerCommand::ToggleMinimized);
            } else {
                desk.run(ManagerCommand::MinimizeWindow {
                    window: WindowId(2),
                });
            }
            assert!(matches!(
                desk.model.window(WindowId(2)).unwrap().mode,
                WindowMode::Minimized { .. }
            ));

            desk.focus(2);
            assert_eq!(
                desk.model.window(WindowId(2)).unwrap().mode,
                WindowMode::Tiling
            );
            assert_eq!(desk.rect(2).width, custom, "toggle={use_toggle}");
        }
    }

    // Window minimized while Fullscreen (entered from tiled 70%) restores its 70% tiled width.
    let mut fs = Desk::niri(3);
    let default = fs.rect(1).width;
    fs.focus(2);
    fs.change(ColumnChange::Width(70));
    let custom = fs.rect(2).width;
    assert_ne!(custom, default);
    fs.run(ManagerCommand::ToggleFullscreen);
    assert!(matches!(
        fs.model.window(WindowId(2)).unwrap().mode,
        WindowMode::Fullscreen { .. }
    ));
    fs.run(ManagerCommand::MinimizeWindow {
        window: WindowId(2),
    });
    fs.focus(2);
    assert_eq!(
        fs.model.window(WindowId(2)).unwrap().mode,
        WindowMode::Tiling
    );
    assert_eq!(fs.rect(2).width, custom);

    // Window minimized while vertically stacked retains its pre-stack 70% width.
    let mut vstack = Desk::niri(3);
    let default = vstack.rect(1).width;
    vstack.focus(2);
    vstack.change(ColumnChange::Width(70));
    let custom = vstack.rect(2).width;
    assert_ne!(custom, default);
    vstack.run(ManagerCommand::Stack(Left));
    assert_eq!(vstack.rect(2).width, default);
    vstack.run(ManagerCommand::MinimizeWindow {
        window: WindowId(2),
    });
    assert_eq!(vstack.rect(1).width, default);
    vstack.focus(2);
    assert_eq!(vstack.rect(2).width, custom);
    assert_eq!(vstack.rect(1).width, default);

    // Window minimized while in a tabbed stack retains its pre-stack 70% width.
    let mut tabbed = Desk::niri(3);
    let default = tabbed.rect(1).width;
    tabbed.focus(2);
    tabbed.run(ManagerCommand::Stack(Left));
    tabbed.change(ColumnChange::ToggleTabbed);
    tabbed.focus(3);
    tabbed.change(ColumnChange::Width(70));
    let custom = tabbed.rect(3).width;
    assert_ne!(custom, default);
    tabbed.run(ManagerCommand::Stack(Left));
    assert_eq!(tabbed.rect(3).width, default);
    tabbed.run(ManagerCommand::MinimizeWindow {
        window: WindowId(3),
    });
    assert_eq!(tabbed.rect(2).width, default);
    tabbed.focus(3);
    assert_eq!(tabbed.rect(3).width, custom);
    assert_eq!(tabbed.rect(2).width, default);

    // Window moved to another workspace while minimized restores its 70% width there.
    for style in [NIRI, HYPRLAND] {
        let mut desk = Desk::new(style, &[wide()]);
        desk.open(1..=2);
        let default = desk.rect(1).width;
        desk.run(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 2,
        });
        desk.open([10, 11]);
        desk.run(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 1,
        });
        desk.focus(2);
        desk.change(ColumnChange::Width(70));
        let custom = desk.rect(2).width;
        assert_ne!(custom, default);
        desk.run(ManagerCommand::MinimizeWindow {
            window: WindowId(2),
        });
        desk.run(ManagerCommand::MoveAndFollow {
            window: Some(WindowId(2)),
            monitor: Some(0),
            workspace: 2,
        });
        assert_eq!(desk.model.window(WindowId(2)).unwrap().workspace, 2);
        assert!(matches!(
            desk.model.window(WindowId(2)).unwrap().mode,
            WindowMode::Minimized { .. }
        ));
        desk.focus(2);
        assert_eq!(
            desk.model.window(WindowId(2)).unwrap().mode,
            WindowMode::Tiling
        );
        assert_eq!(desk.rect(2).width, custom);
        assert_eq!(desk.rect(10).width, default);
        assert_eq!(desk.rect(11).width, default);
    }
}

#[test]
fn fill_state_survives_workspace_moves_and_minimize() {
    for style in [NIRI, HYPRLAND] {
        let mut desk = Desk::new(style, &[wide()]);
        desk.open(1..=2);
        let default = desk.rect(2).width;
        desk.run(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 2,
        });
        desk.open([10, 11]);
        desk.run(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 1,
        });
        desk.focus(2);
        desk.change(ColumnChange::Width(70));
        let custom = desk.rect(2).width;
        assert_ne!(custom, default);
        desk.change(ColumnChange::Fill);
        let filled = desk.rect(2).width;
        assert_eq!(filled, 1000);

        // MoveAndFollow into workspace 2 (3 windows) keeps filled state and underlying custom width.
        desk.run(ManagerCommand::MoveAndFollow {
            window: None,
            monitor: None,
            workspace: 2,
        });
        assert_eq!(desk.rect(2).width, filled);
        desk.change(ColumnChange::Fill);
        assert_eq!(desk.rect(2).width, custom);

        // Minimize/unminimize keeps filled state and underlying custom width.
        desk.change(ColumnChange::Fill);
        assert_eq!(desk.rect(2).width, filled);
        desk.run(ManagerCommand::MinimizeWindow {
            window: WindowId(2),
        });
        desk.focus(2);
        assert_eq!(desk.rect(2).width, filled);
        desk.change(ColumnChange::Fill);
        assert_eq!(desk.rect(2).width, custom);

        // SendToWorkspace back to workspace 1 (2 windows) also keeps filled state.
        desk.change(ColumnChange::Fill);
        desk.run(ManagerCommand::SendToWorkspace {
            monitor: None,
            workspace: 1,
        });
        desk.run(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 1,
        });
        assert_eq!(desk.rect(2).width, filled);
        desk.change(ColumnChange::Fill);
        assert_eq!(desk.rect(2).width, custom);
    }
}

#[test]
fn drag_edge_width_survives_workspace_move_and_minimize() {
    // Via BeginUserDrag + DragEdges (command dispatcher path).
    let mut desk = Desk::niri(3);
    let default = desk.rect(3).width;
    desk.run(ManagerCommand::BeginUserDrag {
        window: WindowId(3),
    });
    desk.run(ManagerCommand::DragEdges {
        window: WindowId(3),
        edges: [Some((Left, 415)), None],
    });
    let dragged = desk.rect(3).width;
    assert_eq!(dragged, 595);
    assert_ne!(dragged, default);
    desk.run(ManagerCommand::MoveAndFollow {
        window: None,
        monitor: None,
        workspace: 2,
    });
    assert_eq!(desk.rect(3).width, dragged);
    desk.run(ManagerCommand::MinimizeWindow {
        window: WindowId(3),
    });
    desk.focus(3);
    assert_eq!(desk.rect(3).width, dragged);

    // Via direct WorkspaceModel::drag_edge call.
    let mut desk = Desk::niri(3);
    let default = desk.rect(2).width;
    desk.focus(2);
    desk.model.drag_edge(WindowId(2), Right, 605);
    let dragged = desk.rect(2).width;
    assert_eq!(dragged, 595);
    assert_ne!(dragged, default);
    desk.run(ManagerCommand::MoveAndFollow {
        window: None,
        monitor: None,
        workspace: 2,
    });
    assert_eq!(desk.rect(2).width, dragged);
    desk.run(ManagerCommand::MinimizeWindow {
        window: WindowId(2),
    });
    desk.focus(2);
    assert_eq!(desk.rect(2).width, dragged);
}

#[test]
fn special_workspace_round_trip_preserves_column_width() {
    let scrolling_special = format!("{NIRI}\n[scratchpad]\nspecial_mode = \"scrolling\"");
    for config in [NIRI.to_string(), scrolling_special] {
        let mut desk = Desk::new(&config, &[wide()]);
        desk.open(1..=3);
        let default = desk.rect(1).width;
        // Put another window in special so scrolling special holds 2+ windows.
        desk.focus(3);
        desk.run(ManagerCommand::MoveToSpecialWorkspace);
        assert!(desk.model.is_in_special_workspace(WindowId(3)));

        desk.focus(2);
        desk.change(ColumnChange::Width(70));
        let custom = desk.rect(2).width;
        assert_ne!(custom, default);
        desk.run(ManagerCommand::MoveToSpecialWorkspace);
        assert!(desk.model.is_in_special_workspace(WindowId(2)));

        desk.run(ManagerCommand::ToggleSpecialWorkspace);
        desk.focus(2);
        assert!(desk.model.is_in_special_workspace(WindowId(2)));
        assert_eq!(desk.focused(), 2);
        desk.run(ManagerCommand::MoveToSpecialWorkspace);
        assert!(!desk.model.is_in_special_workspace(WindowId(2)));
        assert_eq!(desk.rect(2).width, custom);
        assert_eq!(desk.rect(1).width, default);
    }
}

#[test]
fn toggling_floating_preserves_column_width() {
    for style in [NIRI, HYPRLAND] {
        let mut desk = Desk::new(style, &[wide()]);
        desk.open(1..=2);
        let default = desk.rect(1).width;
        desk.focus(2);
        desk.change(ColumnChange::Width(70));
        let custom = desk.rect(2).width;
        assert_ne!(custom, default);

        desk.run(ManagerCommand::ToggleFloating);
        assert!(matches!(
            desk.model.window(WindowId(2)).unwrap().mode,
            WindowMode::Floating { .. }
        ));

        desk.run(ManagerCommand::ToggleFloating);
        assert_eq!(
            desk.model.window(WindowId(2)).unwrap().mode,
            WindowMode::Tiling
        );
        assert_eq!(desk.rect(2).width, custom);
        assert_eq!(desk.rect(1).width, default);
    }
}

#[test]
fn tag_mode_set_window_tag_preserves_column_width() {
    const TAGS_SCROLL: &str = "[layout]\nstyle = \"tags\"\ndefault_mode = \"scrolling\"\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";
    let mut desk = Desk::new(TAGS_SCROLL, &[wide()]);
    desk.open(1..=2);
    let default = desk.rect(1).width;
    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 2,
    });
    desk.open([10, 11]);
    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 1,
    });
    desk.focus(2);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(2).width;
    assert_ne!(custom, default);

    desk.run(ManagerCommand::SetWindowTag {
        monitor: None,
        tag: 2,
    });
    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 2,
    });
    assert!(desk.order(0).contains(&2));
    assert_eq!(desk.rect(2).width, custom);
    assert_eq!(desk.rect(10).width, default);
    assert_eq!(desk.rect(11).width, default);

    desk.focus(2);
    desk.run(ManagerCommand::SetWindowTag {
        monitor: None,
        tag: 1,
    });
    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 1,
    });
    assert!(desk.order(0).contains(&2));
    assert_eq!(desk.rect(2).width, custom);
    assert_eq!(desk.rect(1).width, default);
}

#[test]
fn load_layout_syncs_stacked_column_width() {
    let mut desk = Desk::niri(2);
    let default = desk.rect(1).width;
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::Width(70));
    let saved = desk.rect(2).width;
    assert_ne!(saved, default);

    desk.run(ManagerCommand::SaveLayout);
    desk.run(ManagerCommand::Unstack);
    desk.focus(1);
    desk.change(ColumnChange::Width(30));
    desk.focus(2);
    desk.change(ColumnChange::Width(40));
    assert_ne!(desk.rect(2).width, saved);

    desk.run(ManagerCommand::LoadLayout);
    assert_eq!(desk.rect(2).width, saved);
    desk.focus(2);
    desk.run(ManagerCommand::Unstack);
    assert_eq!(desk.rect(2).width, saved);
    assert_eq!(desk.rect(1).width, saved);
}

#[test]
fn multi_tag_view_keeps_pre_stack_width_of_non_primary_tag_window() {
    const TAGS_SCROLL: &str = "[layout]\nstyle = \"tags\"\ndefault_mode = \"scrolling\"\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";
    let mut desk = Desk::new(TAGS_SCROLL, &[wide()]);
    desk.open(1..=2);
    let default = desk.rect(1).width;
    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 2,
    });
    desk.open([10, 11, 12]);
    desk.focus(11);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(11).width;
    assert_ne!(custom, default);
    desk.run(ManagerCommand::Stack(Left));
    assert_eq!(desk.rect(11).width, default);

    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 1,
    });
    desk.run(ManagerCommand::ToggleViewTag {
        monitor: None,
        tag: 2,
    });
    assert_eq!(desk.rect(11).width, custom);

    desk.focus(11);
    desk.run(ManagerCommand::MinimizeWindow {
        window: WindowId(11),
    });
    desk.focus(11);
    assert_eq!(desk.rect(11).width, custom);
}

#[test]
fn removing_monitor_preserves_tabbed_stack_column_width() {
    let right = Rect::new(1020, 0, 1020, 820);
    let mut desk = Desk::new(NIRI, &[wide(), right]);
    desk.open(1..=2);
    let default = desk.rect(1).width;
    desk.run(ManagerCommand::SwitchWorkspace {
        monitor: Some(1),
        workspace: 1,
    });
    desk.open([10, 11]);
    desk.focus(11);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(11).width;
    assert_ne!(custom, default);

    // Join default-width 10 into 70% column 11, then tab with 10 active.
    desk.focus(10);
    desk.run(ManagerCommand::Stack(Right));
    desk.change(ColumnChange::ToggleTabbed);
    assert_eq!(desk.focused(), 10);
    assert_eq!(desk.rect(10).width, custom);

    desk.model.remove_monitor(1).unwrap();
    assert_eq!(desk.model.window(WindowId(10)).unwrap().monitor, 0);
    assert_eq!(
        desk.model.stack_members(WindowId(10)),
        Some([WindowId(10), WindowId(11)].as_slice())
    );
    assert_eq!(desk.rect(10).width, custom);
}

#[test]
fn load_layout_syncs_stacked_column_width_for_non_scrolling_preset() {
    let mut desk = Desk::niri(3);
    let default = desk.rect(1).width;
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::Width(70));
    let saved = desk.rect(2).width;
    assert_ne!(saved, default);

    desk.model
        .set_workspace_layout_mode(0, 1, LayoutMode::Grid)
        .unwrap();
    desk.run(ManagerCommand::SaveLayout);
    desk.model
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    desk.focus(2);
    desk.run(ManagerCommand::Unstack);
    desk.focus(1);
    desk.change(ColumnChange::Width(30));
    desk.focus(2);
    desk.change(ColumnChange::Width(40));

    desk.run(ManagerCommand::LoadLayout);
    desk.model
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    desk.focus(2);
    desk.run(ManagerCommand::Unstack);
    assert_eq!(desk.rect(2).width, saved);
    assert_eq!(desk.rect(1).width, saved);
}

#[test]
fn overview_drop_across_tags_captures_source_tag_width() {
    const TAGS_SCROLL: &str = "[layout]\nstyle = \"tags\"\ndefault_mode = \"scrolling\"\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";
    let mut desk = Desk::new(TAGS_SCROLL, &[wide()]);
    desk.open(1..=2);
    let default = desk.rect(1).width;

    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 2,
    });
    desk.open([10, 11]);
    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 3,
    });
    desk.open([20, 21]);

    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 1,
    });
    desk.focus(2);
    desk.run(ManagerCommand::ToggleWindowTag {
        window: None,
        tag: 2,
    });
    desk.change(ColumnChange::Width(70));
    let width_on_tag1 = desk.rect(2).width;
    assert_ne!(width_on_tag1, default);

    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 2,
    });
    desk.focus(2);
    desk.change(ColumnChange::Width(30));
    let width_on_tag2 = desk.rect(2).width;
    assert_ne!(width_on_tag2, width_on_tag1);

    desk.run(ManagerCommand::ViewTag {
        monitor: None,
        tag: 1,
    });
    assert_eq!(desk.rect(2).width, width_on_tag1);

    drops(&mut desk, 2, (0, 3), (995, 410));
    assert_eq!(desk.rect(2).width, width_on_tag1);
}

#[test]
fn dragging_intact_tabbed_column_preserves_live_width() {
    let mut desk = Desk::niri(3);
    let default = desk.rect(3).width;
    desk.focus(1);
    desk.change(ColumnChange::Width(70));
    let custom = desk.rect(1).width;
    assert_ne!(custom, default);

    // Join default-width window 2 into 70% column 1, then toggle tabbed with window 2 active.
    desk.focus(2);
    desk.run(ManagerCommand::Stack(Left));
    desk.change(ColumnChange::ToggleTabbed);
    assert_eq!(desk.focused(), 2);
    assert_eq!(desk.rect(2).width, custom);

    // Drag the intact tabbed column beside window 3 along the strip.
    let target = desk.rect(3);
    desk.run(ManagerCommand::BeginUserDrag {
        window: WindowId(2),
    });
    desk.run(ManagerCommand::DropTile {
        x: target.right() - 2,
        y: target.y + target.height / 2,
    });
    assert_eq!(
        desk.model.stack_members(WindowId(2)),
        Some([WindowId(2), WindowId(1)].as_slice())
    );
    assert_eq!(desk.rect(2).width, custom);
    assert_eq!(desk.rect(3).width, default);
}

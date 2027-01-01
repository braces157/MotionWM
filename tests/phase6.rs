use std::collections::HashMap;

use motionwm::commands::ManagerCommand;
use motionwm::compat_ws::{BarStateSnapshot, BarWindowMeta, CompatCommand, parse_compat_command};
use motionwm::config::{LayoutStyle, MotionConfig, MotionSection};
use motionwm::controller::Controller;
use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, vk};
use motionwm::layout::{MonitorSpec, Rect, ResizeAxis, WindowId};
use motionwm::model::{HandleFingerprint, LayoutMode, TagMask, WindowMode, WorkspaceModel};
use motionwm::recovery::RecoveryJournal;
use motionwm::rules::{RuleEngine, WindowIdentity, WindowRuleAction};
use motionwm::timeline::TransitionKind;
use motionwm::win32::{HideMode, PlatformBackend, PlatformError};

const VK_F4: u16 = 0x73;
const VK_F11: u16 = 0x7A;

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
        hwnd: (0x6000 + id) as isize,
        pid: 9200 + id,
    }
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
    fn set_bounds(&mut self, fp: HandleFingerprint, rect: Rect) -> Result<(), PlatformError> {
        self.bounds.insert(fp.hwnd, rect);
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
    fn set_cloaked(&mut self, fp: HandleFingerprint, cloaked: bool) -> Result<(), PlatformError> {
        if cloaked {
            self.hidden.insert(fp.hwnd, HideMode::Cloak);
        } else {
            self.hidden.remove(&fp.hwnd);
        }
        Ok(())
    }
    fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        self.foreground = Some(fp.hwnd);
        Ok(())
    }
    fn foreground_hwnd(&self) -> Option<isize> {
        self.foreground
    }
    fn focus_desktop(&mut self) {
        self.foreground = None;
    }
}

fn tag_controller(toml: &str, monitors: Vec<MonitorSpec>) -> Controller<MockBackend> {
    let cfg = MotionConfig::from_toml_str(toml).expect("valid config");
    let mut model = WorkspaceModel::new(monitors, 0).expect("valid model");
    model.follow_config(None, &cfg, false);
    let mut ctl = Controller::new(model, MockBackend::default(), RecoveryJournal::in_memory());
    let motion = MotionSection {
        enabled: true,
        ..MotionSection::default()
    };
    ctl.set_motion(motion);
    ctl
}

fn exec(
    ctl: &mut Controller<MockBackend>,
    command: ManagerCommand,
) -> (motionwm::model::ModelTransition, TransitionKind) {
    static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000_000);
    let now_ns = NOW.fetch_add(1_000_000_000, std::sync::atomic::Ordering::Relaxed);
    let mut kind = TransitionKind::ReflowOrSwap;
    let transition = ctl
        .execute_with_preview_meta(command, now_ns, |_, _, k, _| {
            kind = k;
        })
        .expect("command succeeds");
    (transition, kind)
}

fn visible_ids(model: &WorkspaceModel) -> Vec<WindowId> {
    let mut out = Vec::new();
    model.collect_visible_placements(&mut out);
    let mut ids: Vec<WindowId> = out.into_iter().map(|p| p.window).collect();
    ids.sort_by_key(|w| w.0);
    ids
}

fn press_chord(router: &mut HotkeyRouter, mods: &[u16], key: u16) -> InputAction {
    for &m in mods {
        let _ = router.on_key(KeyEvent {
            vk: m,
            is_key_down: true,
        });
    }
    let act = router.on_key(KeyEvent {
        vk: key,
        is_key_down: true,
    });
    let _ = router.on_key(KeyEvent {
        vk: key,
        is_key_down: false,
    });
    for &m in mods.iter().rev() {
        let _ = router.on_key(KeyEvent {
            vk: m,
            is_key_down: false,
        });
    }
    act
}

#[test]
fn phase6_tag_mask_bitmask_operations_and_invariants() {
    assert!(TagMask::single(0).is_none());
    assert!(TagMask::single(11).is_none());
    assert!(TagMask::from_bits(0).is_none());

    let t1 = TagMask::single(1).unwrap();
    let t3 = TagMask::single(3).unwrap();
    assert_eq!(t1.bits(), 0b0001);
    assert_eq!(t3.bits(), 0b0100);
    assert!(t1.is_single());
    assert_eq!(t1.count(), 1);
    assert_eq!(t1.first_tag(), 1);
    assert_eq!(t3.first_tag(), 3);

    let m = TagMask::from_tags(&[3, 1, 3, 5]).unwrap();
    assert_eq!(m.to_vec(), vec![1, 3, 5]);
    assert_eq!(m.count(), 3);
    assert!(!m.is_single());
    assert_eq!(m.first_tag(), 1);
    assert_eq!(m.highest_tag(), 5);
    assert!(m.contains(1));
    assert!(!m.contains(2));
    assert!(m.intersects(t3));
    assert!(!m.intersects(TagMask::single(2).unwrap()));

    // Non-empty toggle invariant.
    assert_eq!(t1.toggle_non_empty(1), t1);
    let t12 = t1.toggle_non_empty(2);
    assert_eq!(t12.to_vec(), vec![1, 2]);
    assert_eq!(t12.toggle_non_empty(2), t1);

    // Clamp drops out-of-range bits and falls back cleanly to tag 1 when all bits exceed count.
    assert_eq!(m.clamp_to_count(4).to_vec(), vec![1, 3]);
    assert_eq!(
        TagMask::single(8).unwrap().clamp_to_count(4).to_vec(),
        vec![1]
    );
    assert_eq!(TagMask::all(5).to_vec(), vec![1, 2, 3, 4, 5]);
}

#[test]
fn phase6_config_validation_tag_rules_and_route_tags() {
    let valid = r#"
[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 6

[[tag_rules]]
tag = 1
name = "code"
mode = "scrolling"
scrolling_columns = 2

[[tag_rules]]
tag = 2
name = "web"
mode = "dwindle"
smart_gaps = true
inner_logical_px = 6
outer_logical_px = 4

[[tag_rules]]
tag = 3
monitor = 0
name = "chat"
mode = "deck"

[[rules]]
name = "term-on-1-and-3"
process_equals = "WindowsTerminal"
action = "route_tags"
tags = [1, 3]

[tags.bindings]
"Win+Alt+0" = "view-all-tags"
"Win+Alt+9" = "toggle-view-tag 6"
"#;
    let cfg = MotionConfig::from_toml_str(valid).expect("valid tags config");
    assert_eq!(cfg.layout.style, LayoutStyle::Tags);
    assert_eq!(cfg.tag_rules.len(), 3);
    assert_eq!(cfg.rules.len(), 1);
    assert_eq!(
        cfg.rules[0].action,
        WindowRuleAction::RouteTags {
            tags: TagMask::from_tags(&[1, 3]).unwrap(),
            monitor: None,
        }
    );

    // Invalid configs must all be rejected cleanly.
    let invalid_cases = [
        // tag = 0
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 0\nmode = \"dwindle\"",
        // tag > max_workspaces_per_monitor
        "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 4\n[[tag_rules]]\ntag = 5\nmode = \"deck\"",
        // duplicate (monitor, tag)
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 2\nmode = \"dwindle\"\n[[tag_rules]]\ntag = 2\nmode = \"deck\"",
        // invalid scrolling_columns
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nscrolling_columns = 9",
        // invalid gap
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\ninner_logical_px = 200",
        // blank name
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nname = \"   \"",
        // route_tags missing tags
        "[layout]\nstyle = \"tags\"\n[[rules]]\nname = \"x\"\nprocess_equals = \"app\"\naction = \"route_tags\"",
        // route_tags empty tags
        "[layout]\nstyle = \"tags\"\n[[rules]]\nname = \"x\"\nprocess_equals = \"app\"\naction = \"route_tags\"\ntags = []",
        // route_tags out of max_workspaces_per_monitor range
        "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 4\n[[rules]]\nname = \"x\"\nprocess_equals = \"app\"\naction = \"route_tags\"\ntags = [1, 5]",
        // route_tags with tag 0
        "[layout]\nstyle = \"tags\"\n[[rules]]\nname = \"x\"\nprocess_equals = \"app\"\naction = \"route_tags\"\ntags = [0]",
        // route_tags with tag > 10
        "[layout]\nstyle = \"tags\"\n[[rules]]\nname = \"x\"\nprocess_equals = \"app\"\naction = \"route_tags\"\ntags = [11]",
        // out-of-range binding in [tags.bindings]
        "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 4\n[tags.bindings]\n\"Win+Alt+9\" = \"view-tag 5\"",
    ];
    for (idx, bad) in invalid_cases.iter().enumerate() {
        assert!(
            MotionConfig::from_toml_str(bad).is_err(),
            "invalid case #{idx} should fail validation:\n{bad}"
        );
    }
}

#[test]
fn phase6_per_tag_independent_layouts_gaps_and_names() {
    let toml = r#"
[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 1
name = "code"
mode = "scrolling"
scrolling_columns = 2

[[tag_rules]]
tag = 2
name = "web"
mode = "dwindle"
smart_gaps = true

[[tag_rules]]
tag = 3
name = "chat"
mode = "deck"
outer_logical_px = 24
"#;
    let mut ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);
    assert!(ctl.model().is_tag_mode(0));
    assert_eq!(ctl.model().open_workspace_count(0), 5);
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 1),
        Some(LayoutMode::Scrolling)
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 2),
        Some(LayoutMode::Dwindle)
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 3),
        Some(LayoutMode::Deck)
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 4),
        Some(LayoutMode::EqualColumns)
    );
    assert_eq!(ctl.model().workspace_name(0, 1), Some("code"));
    assert_eq!(ctl.model().workspace_name(0, 2), Some("web"));
    assert_eq!(ctl.model().workspace_name(0, 3), Some("chat"));

    // Open a single window on tag 2 (smart_gaps = true) -> fills entire work_rect!
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp(1)),
            monitor: Some(0),
            workspace: None,
            floating: None,
        },
    );
    assert_eq!(
        ctl.backend().bounds.get(&fp(1).hwnd).copied(),
        Some(Rect::new(0, 0, 1920, 1080))
    );

    // Switch to tag 3 (outer_logical_px = 24) and open a window -> respects 24px outer gap!
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp(2)),
            monitor: Some(0),
            workspace: None,
            floating: None,
        },
    );
    assert_eq!(
        ctl.backend().bounds.get(&fp(2).hwnd).copied(),
        Some(Rect::new(24, 24, 1920 - 48, 1080 - 48))
    );
}

#[test]
fn phase6_multi_tag_view_union_restores_canonical_layout_and_smart_transitions() {
    let toml = r#"
[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 2
mode = "dwindle"
"#;
    let mut ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);

    // Tag 1: open W1, W2 and resize W1 wider so tag 1 has custom slot weights.
    for id in 1..=2 {
        exec(
            &mut ctl,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(fp(id)),
                monitor: Some(0),
                workspace: None,
                floating: None,
            },
        );
    }
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 15,
        },
    );
    let tag1_w1_before = ctl.backend().bounds[&fp(1).hwnd];
    let tag1_w2_before = ctl.backend().bounds[&fp(2).hwnd];
    assert!(tag1_w1_before.width > tag1_w2_before.width);

    // Disjoint switch {1} -> {2} produces a workspace_switch slide!
    let view2 = ManagerCommand::ViewTag {
        monitor: Some(0),
        tag: 2,
    };
    assert!(
        view2.workspace_switch(ctl.model()).is_some(),
        "disjoint {{1}} -> {{2}} should classify as a workspace slide"
    );
    let (_, k_disjoint) = exec(&mut ctl, view2);
    assert_eq!(k_disjoint, TransitionKind::WorkspaceSwitch);
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::single(2));
    assert_eq!(ctl.model().primary_tag(0), Some(2));

    // Open W3 on tag 2.
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(3),
            handle: Some(fp(3)),
            monitor: Some(0),
            workspace: None,
            floating: None,
        },
    );
    assert_eq!(visible_ids(ctl.model()), vec![WindowId(3)]);

    // Switch back to tag 1 (disjoint {2} -> {1}) -> W1, W2 return at exact custom sizes!
    let view1 = ManagerCommand::ViewTag {
        monitor: Some(0),
        tag: 1,
    };
    assert!(view1.workspace_switch(ctl.model()).is_some());
    let (_, k_back) = exec(&mut ctl, view1);
    assert_eq!(k_back, TransitionKind::WorkspaceSwitch);
    assert_eq!(ctl.backend().bounds[&fp(1).hwnd], tag1_w1_before);
    assert_eq!(ctl.backend().bounds[&fp(2).hwnd], tag1_w2_before);

    // Overlapping toggle: {1} -> {1, 2} must be an in-place reflow (workspace_switch == None)!
    let toggle2 = ManagerCommand::ToggleViewTag {
        monitor: Some(0),
        tag: 2,
    };
    assert!(
        toggle2.workspace_switch(ctl.model()).is_none(),
        "overlapping {{1}} -> {{1, 2}} should reflow in place"
    );
    let (_, k_overlap_on) = exec(&mut ctl, toggle2);
    assert_eq!(k_overlap_on, TransitionKind::ReflowOrSwap);
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::from_tags(&[1, 2]));
    assert_eq!(ctl.model().primary_tag(0), Some(1));
    assert_eq!(
        visible_ids(ctl.model()),
        vec![WindowId(1), WindowId(2), WindowId(3)]
    );

    // All three visible tiles must be non-overlapping!
    let rects: Vec<Rect> = (1..=3).map(|i| ctl.backend().bounds[&fp(i).hwnd]).collect();
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let a = rects[i];
            let b = rects[j];
            let overlaps = a.left() < b.right()
                && b.left() < a.right()
                && a.top() < b.bottom()
                && b.top() < a.bottom();
            assert!(
                !overlaps,
                "combined view tiles must not overlap: {a:?} vs {b:?}"
            );
        }
    }

    // Overview canonical places still show Tag 1 = [W1, W2] and Tag 2 = [W3] separately!
    let mut tag1_places = Vec::new();
    ctl.model().collect_all_places(0, 1, &mut tag1_places);
    let mut tag1_ids: Vec<WindowId> = tag1_places.iter().map(|p| p.window).collect();
    tag1_ids.sort_by_key(|w| w.0);
    assert_eq!(tag1_ids, vec![WindowId(1), WindowId(2)]);

    let mut tag2_places = Vec::new();
    ctl.model().collect_all_places(0, 2, &mut tag2_places);
    assert_eq!(
        tag2_places.iter().map(|p| p.window).collect::<Vec<_>>(),
        vec![WindowId(3)]
    );

    // Toggle tag 2 OFF ({1, 2} -> {1}): overlapping reflow AND tag 1's untouched weights return!
    assert!(toggle2.workspace_switch(ctl.model()).is_none());
    let (_, k_overlap_off) = exec(&mut ctl, toggle2);
    assert_eq!(k_overlap_off, TransitionKind::ReflowOrSwap);
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::single(1));
    assert_eq!(visible_ids(ctl.model()), vec![WindowId(1), WindowId(2)]);
    assert_eq!(ctl.backend().bounds[&fp(1).hwnd], tag1_w1_before);
    assert_eq!(ctl.backend().bounds[&fp(2).hwnd], tag1_w2_before);

    // Toggling off the only active tag is a safe no-op!
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::single(1));

    // RecentTagView jumps back to {1, 2} (overlapping -> reflow)!
    assert!(
        ManagerCommand::RecentTagView
            .workspace_switch(ctl.model())
            .is_none()
    );
    let (_, k_recent) = exec(&mut ctl, ManagerCommand::RecentTagView);
    assert_eq!(k_recent, TransitionKind::ReflowOrSwap);
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::from_tags(&[1, 2]));
    assert_eq!(
        visible_ids(ctl.model()),
        vec![WindowId(1), WindowId(2), WindowId(3)]
    );

    // ViewAllTags shows all tags in place (overlapping -> reflow).
    let view_all = ManagerCommand::ViewAllTags { monitor: Some(0) };
    assert!(view_all.workspace_switch(ctl.model()).is_none());
    let (_, k_all) = exec(&mut ctl, view_all);
    assert_eq!(k_all, TransitionKind::ReflowOrSwap);
    assert_eq!(ctl.model().tag_view_mask(0), Some(TagMask::all(5)));
}

#[test]
fn phase6_multi_tag_window_assignment_sticky_and_lifecycle() {
    let toml = "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n";
    let mut ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);

    // Open W1 and W2 on tag 1.
    for id in 1..=2 {
        exec(
            &mut ctl,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(fp(id)),
                monitor: Some(0),
                workspace: None,
                floating: None,
            },
        );
    }

    // Focus W1 and also tag it onto tag 3 (`ToggleWindowTag`).
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ToggleWindowTag {
            window: None,
            tag: 3,
        },
    );
    assert_eq!(
        ctl.model().window_tags(WindowId(1)),
        TagMask::from_tags(&[1, 3])
    );

    // Switch to tag 3: W1 stays visible (NOT hidden!), W2 hides.
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert_eq!(visible_ids(ctl.model()), vec![WindowId(1)]);
    assert!(!ctl.backend().hidden.contains_key(&fp(1).hwnd));
    assert!(ctl.backend().hidden.contains_key(&fp(2).hwnd));

    // Overview sees W1 on BOTH tag 1 and tag 3, and NOT on tag 2.
    let mut p1 = Vec::new();
    let mut p2 = Vec::new();
    let mut p3 = Vec::new();
    ctl.model().collect_all_places(0, 1, &mut p1);
    ctl.model().collect_all_places(0, 2, &mut p2);
    ctl.model().collect_all_places(0, 3, &mut p3);
    assert!(p1.iter().any(|p| p.window == WindowId(1)));
    assert!(!p2.iter().any(|p| p.window == WindowId(1)));
    assert!(p3.iter().any(|p| p.window == WindowId(1)));

    // SetWindowTag(2) on W1 moves it to {2} without following (tag 3 becomes empty).
    exec(
        &mut ctl,
        ManagerCommand::SetWindowTag {
            monitor: None,
            tag: 2,
        },
    );
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::single(3));
    assert_eq!(ctl.model().window_tags(WindowId(1)), TagMask::single(2));
    assert!(visible_ids(ctl.model()).is_empty());

    // View tag 2 -> W1 is focused; refuse toggling off its only tag (2).
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ToggleWindowTag {
            window: None,
            tag: 2,
        },
    );
    assert_eq!(ctl.model().window_tags(WindowId(1)), TagMask::single(2));

    // SetWindowAllTags makes W1 visible on every tag!
    exec(&mut ctl, ManagerCommand::SetWindowAllTags);
    assert_eq!(ctl.model().window_tags(WindowId(1)), Some(TagMask::all(5)));
    for tag in 1..=5 {
        exec(
            &mut ctl,
            ManagerCommand::ViewTag {
                monitor: Some(0),
                tag,
            },
        );
        assert!(
            visible_ids(ctl.model()).contains(&WindowId(1)),
            "all-tagged W1 should be visible on tag {tag}"
        );
    }

    // Float W1 on tag 5 -> synced across tag 1 as well!
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(&mut ctl, ManagerCommand::ToggleFloating);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    assert!(matches!(
        ctl.model().window(WindowId(1)).map(|w| w.mode),
        Some(WindowMode::Floating { .. })
    ));

    // Closing W1 cleans it from every tag cleanly.
    exec(
        &mut ctl,
        ManagerCommand::CloseWindow {
            window: Some(WindowId(1)),
        },
    );
    assert_eq!(ctl.model().window_tags(WindowId(1)), None);
    for tag in 1..=5 {
        let mut places = Vec::new();
        ctl.model().collect_all_places(0, tag, &mut places);
        assert!(
            !places.iter().any(|p| p.window == WindowId(1)),
            "closed W1 must not linger on tag {tag}"
        );
    }
}

#[test]
fn phase6_route_tags_rule_and_non_tag_fallback() {
    let toml = r#"
[layout]
style = "tags"
max_workspaces_per_monitor = 5

[[rules]]
name = "multi-term"
process_equals = "WindowsTerminal"
action = "route_tags"
tags = [1, 3]
"#;
    let cfg = MotionConfig::from_toml_str(toml).unwrap();
    let rules = RuleEngine::with_builtin_defaults(cfg.rules.clone()).unwrap();

    let resizable = WindowIdentity {
        process_name: "WindowsTerminal".into(),
        class_name: "CASCADIA_HOSTING_WINDOW_CLASS".into(),
        title: "PowerShell".into(),
        is_resizable: true,
        is_tool_window: false,
        is_popup: false,
        out_of_reach: false,
        process_inaccessible: false,
    };
    let decision = rules.decide(&resizable);
    assert_eq!(
        decision.action,
        WindowRuleAction::RouteTags {
            tags: TagMask::from_tags(&[1, 3]).unwrap(),
            monitor: None,
        }
    );

    // Non-resizable windows downgrade cleanly to Float just like `route`.
    let fixed = WindowIdentity {
        is_resizable: false,
        ..resizable.clone()
    };
    assert!(matches!(
        rules.decide(&fixed).action,
        WindowRuleAction::Float { .. }
    ));

    // RouteWindowTags opens on {1, 3} in tag mode.
    let mut ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);
    exec(
        &mut ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(1),
            handle: fp(1),
            monitor: 0,
            tags: TagMask::from_tags(&[1, 3]).unwrap(),
        },
    );
    assert_eq!(
        ctl.model().window_tags(WindowId(1)),
        TagMask::from_tags(&[1, 3])
    );
    assert_eq!(visible_ids(ctl.model()), vec![WindowId(1)]);

    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    assert!(visible_ids(ctl.model()).is_empty());

    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert_eq!(visible_ids(ctl.model()), vec![WindowId(1)]);

    // In Hyprland mode, RouteWindowTags falls back cleanly to tags.first_tag() (workspace 2).
    let mut hypr = tag_controller(
        "[layout]\nstyle = \"hyprland\"\n",
        vec![monitor("M0", 0, 1920, 1080)],
    );
    exec(
        &mut hypr,
        ManagerCommand::RouteWindowTags {
            window: WindowId(1),
            handle: fp(1),
            monitor: 0,
            tags: TagMask::from_tags(&[2, 4]).unwrap(),
        },
    );
    assert_eq!(
        hypr.model().window(WindowId(1)).map(|w| w.workspace),
        Some(2)
    );
}

#[test]
fn phase6_bar_compat_projection_and_tag_commands() {
    let toml = "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 4\n";
    let mut ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);

    // W1 on {1, 2}, W2 on {3}.
    exec(
        &mut ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(1),
            handle: fp(1),
            monitor: 0,
            tags: TagMask::from_tags(&[1, 2]).unwrap(),
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(2),
            handle: fp(2),
            monitor: 0,
            tags: TagMask::single(3).unwrap(),
        },
    );

    // View {1, 3} with primary = 1, and focus W2 (which only belongs to tag 3!).
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );

    let snap = BarStateSnapshot::from_model(ctl.model(), false, &|id| {
        Some(BarWindowMeta {
            process_name: format!("app{}", id.0),
            class_name: "Test".into(),
            title: format!("Window {}", id.0),
        })
    });

    let mon_json = snap.monitor_json(0).unwrap();
    assert_eq!(mon_json["isTagMode"], true);
    assert_eq!(mon_json["tagMask"], 0b0101);
    assert_eq!(mon_json["primaryTag"], 1);

    let children = mon_json["children"].as_array().unwrap();
    assert_eq!(children.len(), 4);
    assert_eq!(children[0]["isDisplayed"], true);
    assert_eq!(children[0]["hasFocus"], true);
    assert_eq!(children[0]["tagBit"], 1);
    assert_eq!(children[1]["isDisplayed"], false);
    assert_eq!(children[1]["hasFocus"], false);
    assert_eq!(children[1]["tagBit"], 2);
    assert_eq!(children[2]["isDisplayed"], true);
    assert_eq!(children[2]["hasFocus"], false);
    assert_eq!(children[2]["tagBit"], 4);

    // W1 appears on both tag 1 and tag 2 with windowTagMask == 0b11,
    // while `windows_json()` deduplicates it to 2 total windows!
    assert_eq!(children[0]["children"][0]["windowTagMask"], 0b0011);
    assert_eq!(children[1]["children"][0]["windowTagMask"], 0b0011);
    assert_eq!(snap.windows_json()["windows"].as_array().unwrap().len(), 2);

    // `focused_json()` finds W2 uniquely even though W2 is on tag 3 while primary is tag 1!
    let focused = snap.focused_json();
    assert_eq!(focused["focused"]["id"], "win-2");
    assert_eq!(focused["focused"]["windowTagMask"], 0b0100);

    // Verify all GlazeWM/CLI tag command forms parse cleanly.
    assert_eq!(
        parse_compat_command(&["view-tag", "2"]),
        Some(CompatCommand::Direct(ManagerCommand::ViewTag {
            monitor: None,
            tag: 2,
        }))
    );
    assert_eq!(
        parse_compat_command(&["view-tag", "--tag", "3", "--monitor", "1"]),
        Some(CompatCommand::Direct(ManagerCommand::ViewTag {
            monitor: Some(1),
            tag: 3,
        }))
    );
    assert_eq!(
        parse_compat_command(&["view-tag", "all"]),
        Some(CompatCommand::Direct(ManagerCommand::ViewAllTags {
            monitor: None,
        }))
    );
    assert_eq!(
        parse_compat_command(&["view-all-tags", "--monitor", "0"]),
        Some(CompatCommand::Direct(ManagerCommand::ViewAllTags {
            monitor: Some(0),
        }))
    );
    assert_eq!(
        parse_compat_command(&["toggle-view-tag", "4"]),
        Some(CompatCommand::Direct(ManagerCommand::ToggleViewTag {
            monitor: None,
            tag: 4,
        }))
    );
    assert_eq!(
        parse_compat_command(&["set-window-tag", "2"]),
        Some(CompatCommand::Direct(ManagerCommand::SetWindowTag {
            monitor: None,
            tag: 2,
        }))
    );
    assert_eq!(
        parse_compat_command(&["set-window-tag", "all"]),
        Some(CompatCommand::Direct(ManagerCommand::SetWindowAllTags))
    );
    assert_eq!(
        parse_compat_command(&["set-window-all-tags"]),
        Some(CompatCommand::Direct(ManagerCommand::SetWindowAllTags))
    );
    assert_eq!(
        parse_compat_command(&["toggle-window-tag", "3"]),
        Some(CompatCommand::Direct(ManagerCommand::ToggleWindowTag {
            window: None,
            tag: 3,
        }))
    );
    assert_eq!(
        parse_compat_command(&["recent-tag-view"]),
        Some(CompatCommand::Direct(ManagerCommand::RecentTagView))
    );
    assert!(parse_compat_command(&["view-tag", "0"]).is_none());
    assert!(parse_compat_command(&["view-tag", "11"]).is_none());
}

#[test]
fn phase6_hot_reload_pin_scratchpad_and_multi_monitor_transfer() {
    let mut ctl = tag_controller(
        "[layout]\nstyle = \"hyprland\"\nmax_workspaces_per_monitor = 5\n",
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
    );

    // Open W1 on M0 WS 1, W2 on M0 WS 2.
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp(1)),
            monitor: Some(0),
            workspace: Some(1),
            floating: None,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::RouteWindow {
            window: WindowId(2),
            handle: fp(2),
            monitor: 0,
            workspace: 2,
        },
    );

    // Hot-reload Hyprland -> Tags: existing windows inherit their workspace as their tag!
    let tags_cfg =
        MotionConfig::from_toml_str("[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n")
            .unwrap();
    ctl.model_mut().follow_config(None, &tags_cfg, false);
    assert!(ctl.model().is_tag_mode(0));
    assert_eq!(ctl.model().window_tags(WindowId(1)), TagMask::single(1));
    assert_eq!(ctl.model().window_tags(WindowId(2)), TagMask::single(2));

    // Toggle multi-tag view {1, 2} and pin W1 -> stays visible on tag 3 too!
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(&mut ctl, ManagerCommand::TogglePin);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert!(visible_ids(ctl.model()).contains(&WindowId(1)));
    assert!(!visible_ids(ctl.model()).contains(&WindowId(2)));

    // Unpin W1 and stash W2 into scratchpad, then pop it back onto tag 3.
    exec(&mut ctl, ManagerCommand::TogglePin);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut ctl, ManagerCommand::MoveToScratchpad);
    assert!(ctl.model().is_scratchpad_hidden(WindowId(2)));
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    exec(&mut ctl, ManagerCommand::ToggleScratchpad { slot: None });
    assert!(visible_ids(ctl.model()).contains(&WindowId(2)));
    assert_eq!(ctl.model().window_tags(WindowId(2)), TagMask::single(3));

    // Cross-monitor MoveAndFollow transfers W2 cleanly to M1 tag 2!
    exec(
        &mut ctl,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(2)),
            monitor: Some(1),
            workspace: 2,
        },
    );
    assert_eq!(ctl.model().window(WindowId(2)).map(|w| w.monitor), Some(1));
    assert_eq!(ctl.model().window_tags(WindowId(2)), TagMask::single(2));
    assert_eq!(ctl.model().tag_view_mask(1), TagMask::single(2));

    // MoveWorkspace from a multi-tag view scrubs source monitor's background tags cleanly!
    exec(
        &mut ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(3),
            handle: fp(3),
            monitor: 0,
            tags: TagMask::single(2).unwrap(),
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(&mut ctl, ManagerCommand::MoveWorkspace { monitor: 1 });
    assert_eq!(ctl.model().window(WindowId(3)).map(|w| w.monitor), Some(1));
    let mut m0_tag2 = Vec::new();
    ctl.model().collect_all_places(0, 2, &mut m0_tag2);
    assert!(
        !m0_tag2.iter().any(|p| p.window == WindowId(3)),
        "move_workspace from multi-tag view must scrub moved windows from source monitor's other tags"
    );

    // Hot-reload Tags -> Niri -> Tags preserves all windows cleanly without panicking.
    let niri_cfg =
        MotionConfig::from_toml_str("[layout]\nstyle = \"niri\"\nmax_workspaces_per_monitor = 5\n")
            .unwrap();
    ctl.model_mut().follow_config(None, &niri_cfg, false);
    assert!(!ctl.model().is_tag_mode(0));
    assert!(ctl.model().window(WindowId(1)).is_some());
    assert!(ctl.model().window(WindowId(2)).is_some());

    ctl.model_mut().follow_config(None, &tags_cfg, false);
    assert!(ctl.model().is_tag_mode(0));
    assert!(ctl.model().window_tags(WindowId(1)).is_some());
    assert!(ctl.model().window_tags(WindowId(2)).is_some());
}

#[test]
fn phase6_default_tags_keybindings_overrides_and_win_ctrl_passthrough() {
    let toml = r#"
[layout]
style = "tags"

[bindings]
"Win+Alt+F11" = "view-tag 2"

[tags.bindings]
"Win+Alt+F11" = "toggle-view-tag 3"
"#;
    let cfg = MotionConfig::from_toml_str(toml).unwrap();
    let mut router = HotkeyRouter::default();
    router.configure(&cfg).unwrap();

    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::KEY_1),
        InputAction::Command(ManagerCommand::ViewTag {
            monitor: None,
            tag: 1,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::KEY_0),
        InputAction::Command(ManagerCommand::ViewAllTags { monitor: None })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LSHIFT], vk::KEY_2),
        InputAction::Command(ManagerCommand::SetWindowTag {
            monitor: None,
            tag: 2,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LSHIFT], vk::KEY_0),
        InputAction::Command(ManagerCommand::SetWindowAllTags)
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LCTRL], vk::KEY_3),
        InputAction::Command(ManagerCommand::ToggleViewTag {
            monitor: None,
            tag: 3,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LCTRL, vk::LSHIFT], vk::KEY_4),
        InputAction::Command(ManagerCommand::ToggleWindowTag {
            window: None,
            tag: 4,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LALT], vk::KEY_5),
        InputAction::Command(ManagerCommand::MoveAndFollow {
            window: None,
            monitor: None,
            workspace: 5,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], 0x08),
        InputAction::Command(ManagerCommand::RecentTagView)
    );

    // [tags.bindings] takes precedence over [bindings].
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LALT], VK_F11),
        InputAction::Command(ManagerCommand::ToggleViewTag {
            monitor: None,
            tag: 3,
        })
    );

    // Windows Virtual Desktops & unrelated Win+Ctrl chords MUST still pass through untouched!
    for key in [vk::LEFT, vk::RIGHT, vk::KEY_D, VK_F4, vk::KEY_0] {
        assert_eq!(
            press_chord(&mut router, &[vk::LWIN, vk::LCTRL], key),
            InputAction::PassThrough,
            "Win+Ctrl+0x{key:X} must pass through to Windows"
        );
    }

    // In Hyprland mode, Win+Ctrl+1..9 still passes through cleanly too.
    let hypr_cfg = MotionConfig::from_toml_str("[layout]\nstyle = \"hyprland\"\n").unwrap();
    router.configure(&hypr_cfg).unwrap();
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LCTRL], vk::KEY_1),
        InputAction::PassThrough
    );
}

#[test]
fn phase6_cli_check_config_validates_tags_and_modular_imports() {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("motionwm-phase6-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");

    let tags_file = dir.join("tags.toml");
    fs::write(
        &tags_file,
        r#"
[[tag_rules]]
tag = 1
name = "code"
mode = "scrolling"
scrolling_columns = 2

[[tag_rules]]
tag = 2
name = "web"
mode = "dwindle"
smart_gaps = true

[[rules]]
name = "term-multi"
process_equals = "WindowsTerminal"
action = "route_tags"
tags = [1, 2]
"#,
    )
    .expect("write imported tags.toml");

    let root_cfg = dir.join("config.toml");
    fs::write(
        &root_cfg,
        r#"
imports = ["tags.toml"]

[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 3
name = "chat"
mode = "deck"

[tags.bindings]
"Win+Grave" = "recent-tag-view"
"#,
    )
    .expect("write root config.toml");

    let bin = env!("CARGO_BIN_EXE_motionwm");
    let ok = Command::new(bin)
        .args(["check-config", "--path"])
        .arg(&root_cfg)
        .output()
        .expect("run motionwm check-config");
    assert!(
        ok.status.success(),
        "valid Phase 6 modular config must pass check-config: stdout={} stderr={}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );

    let bad_cfg = dir.join("bad.toml");
    fs::write(
        &bad_cfg,
        "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 4\n[[tag_rules]]\ntag = 6\nmode = \"deck\"\n",
    )
    .expect("write bad.toml");
    let bad = Command::new(bin)
        .args(["check-config", "--path"])
        .arg(&bad_cfg)
        .output()
        .expect("run motionwm check-config on bad config");
    assert!(
        !bad.status.success(),
        "out-of-range [[tag_rules]] tag must fail check-config"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn phase6_live_win32_hwnds_dwm_cloak_and_websocket_ipc_end_to_end() {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    use motionwm::compat_ws::CompatWsServer;
    use motionwm::lab::LAB_WINDOW_CLASS;
    use motionwm::win32::Win32Backend;
    use serde_json::Value;
    use tungstenite::{Message, client::IntoClientRequest, connect};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage,
        UnregisterClassW, WNDCLASSW, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::PCWSTR;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn pump_messages() {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    struct LiveTestWindows {
        class_wide: Vec<u16>,
        hinstance: HINSTANCE,
        hwnds: Vec<HWND>,
        registered_here: bool,
        prev_dpi: DPI_AWARENESS_CONTEXT,
    }

    impl LiveTestWindows {
        fn create(count: usize) -> Self {
            let prev_dpi =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            let class_wide: Vec<u16> = LAB_WINDOW_CLASS
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_wide.as_ptr()),
                ..Default::default()
            };
            let atom = unsafe { RegisterClassW(&wc) };
            let mut hwnds = Vec::with_capacity(count);
            for idx in 0..count {
                let title: Vec<u16> = format!("Phase6 Live Tag Test {}", idx + 1)
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let hwnd = unsafe {
                    CreateWindowExW(
                        WS_EX_NOACTIVATE,
                        PCWSTR(class_wide.as_ptr()),
                        PCWSTR(title.as_ptr()),
                        WS_OVERLAPPEDWINDOW,
                        80 + (idx as i32) * 40,
                        80 + (idx as i32) * 30,
                        360,
                        280,
                        None,
                        None,
                        Some(hinstance),
                        None,
                    )
                }
                .expect("CreateWindowExW for live Phase 6 test");
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                hwnds.push(hwnd);
            }
            pump_messages();
            Self {
                class_wide,
                hinstance,
                hwnds,
                registered_here: atom != 0,
                prev_dpi,
            }
        }
    }

    impl Drop for LiveTestWindows {
        fn drop(&mut self) {
            let mut backend = Win32Backend::new();
            let pid = std::process::id();
            for &hwnd in &self.hwnds {
                let fp = HandleFingerprint {
                    hwnd: hwnd.0 as isize,
                    pid,
                };
                let _ = backend.set_cloaked(fp, false);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            pump_messages();
            if self.registered_here {
                unsafe {
                    let _ =
                        UnregisterClassW(PCWSTR(self.class_wide.as_ptr()), Some(self.hinstance));
                }
            }
            if !self.prev_dpi.is_invalid() {
                unsafe {
                    let _ = SetThreadDpiAwarenessContext(self.prev_dpi);
                }
            }
        }
    }

    let live = LiveTestWindows::create(3);
    let pid = std::process::id();
    let fps: Vec<HandleFingerprint> = live
        .hwnds
        .iter()
        .map(|h| HandleFingerprint {
            hwnd: h.0 as isize,
            pid,
        })
        .collect();

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("motionwm-phase6-live-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create live temp dir");
    let journal_path = dir.join("recovery.json");

    let cfg_toml = r#"
[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 1
name = "code"
mode = "equal_columns"

[[tag_rules]]
tag = 2
name = "web"
mode = "dwindle"
smart_gaps = true

[[tag_rules]]
tag = 3
name = "chat"
mode = "deck"
outer_logical_px = 20
"#;
    let cfg = MotionConfig::from_toml_str(cfg_toml).unwrap();
    let area = Rect::new(60, 60, 900, 640);
    let mon = MonitorSpec {
        id: "LIVE-M0".into(),
        monitor_rect: area,
        work_rect: area,
        dpi: 96,
        inner_gap_logical_px: 10,
        outer_gap_logical_px: 10,
        initial_workspace: 1,
    };
    let mut model = WorkspaceModel::new(vec![mon], 0).unwrap();
    model.follow_config(None, &cfg, false);

    let journal = RecoveryJournal::with_file(journal_path.clone());
    let mut ctl = Controller::new(model, Win32Backend::new(), journal);
    let motion = MotionSection {
        enabled: false,
        ..MotionSection::default()
    };
    ctl.set_motion(motion);

    // Open W1 and W2 on Tag 1, W3 on Tag 2 using real Win32 HWNDs!
    ctl.execute_command(
        ManagerCommand::RouteWindowTags {
            window: WindowId(1),
            handle: fps[0],
            monitor: 0,
            tags: TagMask::single(1).unwrap(),
        },
        1,
    )
    .unwrap();
    ctl.execute_command(
        ManagerCommand::RouteWindowTags {
            window: WindowId(2),
            handle: fps[1],
            monitor: 0,
            tags: TagMask::single(1).unwrap(),
        },
        2,
    )
    .unwrap();
    ctl.execute_command(
        ManagerCommand::RouteWindowTags {
            window: WindowId(3),
            handle: fps[2],
            monitor: 0,
            tags: TagMask::single(2).unwrap(),
        },
        3,
    )
    .unwrap();
    pump_messages();

    // Real Win32 DWM cloak & OS frame verification on Tag 1!
    assert!(ctl.backend().is_uncloaked(fps[0].hwnd));
    assert!(ctl.backend().is_uncloaked(fps[1].hwnd));
    assert!(
        !ctl.backend().is_uncloaked(fps[2].hwnd),
        "W3 on inactive tag 2 must be DWM-cloaked on real Win32"
    );
    let w1_tag1_rect = ctl
        .backend()
        .extended_frame_bounds(fps[0].hwnd)
        .expect("real extended frame bounds for W1");
    let w2_tag1_rect = ctl
        .backend()
        .extended_frame_bounds(fps[1].hwnd)
        .expect("real extended frame bounds for W2");
    assert!(
        w1_tag1_rect.right() <= w2_tag1_rect.left(),
        "Tag 1 real Win32 tiles must not overlap: {w1_tag1_rect:?} vs {w2_tag1_rect:?}"
    );

    // Start real GlazeWM v3 WebSocket IPC server on an ephemeral loopback port!
    let make_snap = |model: &WorkspaceModel| {
        BarStateSnapshot::from_model(model, false, &|id| {
            Some(BarWindowMeta {
                process_name: "phase6_test".into(),
                class_name: LAB_WINDOW_CLASS.into(),
                title: format!("Phase6 Live Tag Test {}", id.0),
            })
        })
    };
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let server =
        CompatWsServer::start("127.0.0.1:0", make_snap(ctl.model()), Some(cmd_tx)).unwrap();
    let mut req = format!("ws://{}", server.local_addr())
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", server.session_token())
            .parse()
            .unwrap(),
    );
    let (mut ws, _) = connect(req).expect("connect to live CompatWsServer");
    let mut ws_send = |msg: &str| -> Value {
        ws.send(Message::Text(msg.into())).unwrap();
        let reply = ws.read().unwrap();
        let txt = reply.into_text().unwrap();
        let parsed: Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(parsed["success"], true, "ws call {msg:?} failed: {parsed}");
        parsed
    };

    let drain_ws = |ctl: &mut Controller<Win32Backend>, step: u64| {
        let cmd = cmd_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("receive queued CompatCommand");
        let CompatCommand::Direct(manager_cmd) = cmd else {
            panic!("expected direct tag command, got {cmd:?}");
        };
        ctl.execute_command(manager_cmd, step).unwrap();
        pump_messages();
        server.update_snapshot(make_snap(ctl.model()));
    };

    // 1. Live WebSocket `toggle-view-tag 2` -> {1, 2}: ALL 3 real HWNDs uncloaked & tiled!
    ws_send("command toggle-view-tag 2");
    drain_ws(&mut ctl, 10);
    let mons = ws_send("query monitors");
    let mon0 = &mons["data"]["monitors"][0];
    assert_eq!(mon0["isTagMode"], true);
    assert_eq!(mon0["tagMask"], 0b0011);
    assert_eq!(mon0["primaryTag"], 1);
    assert_eq!(mon0["children"][0]["isDisplayed"], true);
    assert_eq!(mon0["children"][1]["isDisplayed"], true);
    assert_eq!(mon0["children"][2]["isDisplayed"], false);
    for (idx, fp) in fps.iter().enumerate() {
        assert!(
            ctl.backend().is_uncloaked(fp.hwnd),
            "W{} must be DWM-uncloaked during combined {{1, 2}} view",
            idx + 1
        );
    }
    let combined_rects: Vec<Rect> = fps
        .iter()
        .map(|f| ctl.backend().extended_frame_bounds(f.hwnd).unwrap())
        .collect();
    for i in 0..combined_rects.len() {
        for j in (i + 1)..combined_rects.len() {
            let a = combined_rects[i];
            let b = combined_rects[j];
            let overlaps = a.left() < b.right()
                && b.left() < a.right()
                && a.top() < b.bottom()
                && b.top() < a.bottom();
            assert!(
                !overlaps,
                "combined {{1, 2}} real OS frames must not overlap: {a:?} vs {b:?}"
            );
        }
    }

    // 2. Live WebSocket `toggle-view-tag 2` OFF -> {1}: W3 cloaks in DWM, W1/W2 restore exact rects!
    ws_send("command toggle-view-tag 2");
    drain_ws(&mut ctl, 20);
    assert!(ctl.backend().is_uncloaked(fps[0].hwnd));
    assert!(ctl.backend().is_uncloaked(fps[1].hwnd));
    assert!(!ctl.backend().is_uncloaked(fps[2].hwnd));
    assert_eq!(
        ctl.backend().extended_frame_bounds(fps[0].hwnd).unwrap(),
        w1_tag1_rect
    );
    assert_eq!(
        ctl.backend().extended_frame_bounds(fps[1].hwnd).unwrap(),
        w2_tag1_rect
    );

    // 3. Focus W1, WebSocket `toggle-window-tag 3` -> W1 on {1, 3}, then `view-tag 3`:
    //    W1 stays uncloaked on tag 3 (20px outer gap Deck layout), W2 & W3 are DWM-cloaked!
    ctl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        25,
    )
    .unwrap();
    server.update_snapshot(make_snap(ctl.model()));
    ws_send("command toggle-window-tag 3");
    drain_ws(&mut ctl, 30);
    ws_send("command view-tag 3");
    drain_ws(&mut ctl, 40);
    assert!(ctl.backend().is_uncloaked(fps[0].hwnd));
    assert!(!ctl.backend().is_uncloaked(fps[1].hwnd));
    assert!(!ctl.backend().is_uncloaked(fps[2].hwnd));
    let w1_tag3_rect = ctl.backend().extended_frame_bounds(fps[0].hwnd).unwrap();
    let expected_tag3 = Rect::new(area.x + 20, area.y + 20, area.width - 40, area.height - 40);
    assert_eq!(
        w1_tag3_rect, expected_tag3,
        "Tag 3 custom outer_logical_px=20 must match real OS frame"
    );
    // Recovery journal on disk must record the DWM-cloaked windows!
    let journal_text = fs::read_to_string(&journal_path).expect("read on-disk recovery journal");
    assert!(
        journal_text.contains(&fps[1].hwnd.to_string())
            && journal_text.contains(&fps[2].hwnd.to_string()),
        "recovery journal must track cloaked real HWNDs"
    );

    // 4. WebSocket `view-all-tags` while primary is Tag 3 (Deck layout):
    //    tagMask == 0b11111 (31); W1 (master) & one right-stack card are uncloaked,
    //    and focusing the stacked card via WebSocket uncloaks it on real Win32!
    ws_send("command view-all-tags");
    drain_ws(&mut ctl, 50);
    let mons_all_deck = ws_send("query monitors");
    assert_eq!(mons_all_deck["data"]["monitors"][0]["tagMask"], 0b1_1111);
    assert_eq!(mons_all_deck["data"]["monitors"][0]["primaryTag"], 3);
    assert!(ctl.backend().is_uncloaked(fps[0].hwnd));
    let w2_shown = ctl.backend().is_uncloaked(fps[1].hwnd);
    let w3_shown = ctl.backend().is_uncloaked(fps[2].hwnd);
    assert_ne!(
        w2_shown, w3_shown,
        "Deck layout with 3 windows shows master + exactly one active right-stack card"
    );
    let (hidden_cmd, hidden_hwnd) = if w2_shown {
        ("command focus --window win-3", fps[2].hwnd)
    } else {
        ("command focus --window win-2", fps[1].hwnd)
    };
    ws_send(hidden_cmd);
    drain_ws(&mut ctl, 55);
    assert!(
        ctl.backend().is_uncloaked(hidden_hwnd),
        "focusing stacked card in Deck multi-tag view must uncloak it on real Win32"
    );

    // 5. WebSocket `recent-tag-view` -> jumps cleanly back to {3}!
    ws_send("command recent-tag-view");
    drain_ws(&mut ctl, 60);
    let mons_recent = ws_send("query monitors");
    assert_eq!(mons_recent["data"]["monitors"][0]["tagMask"], 0b0100);
    assert!(ctl.backend().is_uncloaked(fps[0].hwnd));
    assert!(!ctl.backend().is_uncloaked(fps[1].hwnd));
    assert!(!ctl.backend().is_uncloaked(fps[2].hwnd));

    // 6. Switch to Tag 1 (equal_columns) and `view-all-tags`: ALL 3 real HWNDs uncloaked simultaneously!
    ws_send("command view-tag 1");
    drain_ws(&mut ctl, 70);
    ws_send("command view-all-tags");
    drain_ws(&mut ctl, 80);
    let mons_all_cols = ws_send("query monitors");
    assert_eq!(mons_all_cols["data"]["monitors"][0]["tagMask"], 0b1_1111);
    assert_eq!(mons_all_cols["data"]["monitors"][0]["primaryTag"], 1);
    for (idx, fp) in fps.iter().enumerate() {
        assert!(
            ctl.backend().is_uncloaked(fp.hwnd),
            "W{} must be uncloaked in equal_columns view-all-tags",
            idx + 1
        );
    }

    drop(ws);
    drop(server);
    drop(ctl);
    drop(live);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn phase6_review_regressions_edge_cases() {
    let toml = r#"
[layout]
style = "tags"
default_mode = "equal_columns"
workspace_modes = ["rows", "dwindle", "deck", "equal_columns", "equal_columns"]
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 1
mode = "equal_columns"
smart_gaps = true
"#;
    let mut ctl = tag_controller(
        toml,
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
    );

    // 1. Routed window to tag 2 while viewing {1, 2} (primary 1) opens visible immediately!
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp(1)),
            monitor: Some(0),
            workspace: None,
            floating: None,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::RouteWindow {
            window: WindowId(2),
            handle: fp(2),
            monitor: 0,
            workspace: 2,
        },
    );
    assert!(
        visible_ids(ctl.model()).contains(&WindowId(2)),
        "routed app on displayed tag 2 must be visible in combined {{1, 2}} view"
    );
    assert_eq!(
        ctl.model().window(WindowId(2)).map(|w| w.workspace),
        Some(1)
    );

    // 2. Canonical Overview smart_gaps on tag 1 uses canonical single-tile ws (work_rect), not 2-tile combined ws!
    let mut canon_t1 = Vec::new();
    ctl.model().collect_all_places(0, 1, &mut canon_t1);
    assert_eq!(canon_t1.len(), 1);
    assert_eq!(
        canon_t1[0].rect,
        Rect::new(0, 0, 1920, 1080),
        "canonical single tile with smart_gaps=true fills display even during combined {{1, 2}} view"
    );

    // 3. toggle_split_axis in combined {1, 2} persists on primary tag 1 after leaving combined view!
    exec(&mut ctl, ManagerCommand::ToggleSplitAxis);
    let toggled_mode = ctl.model().workspace_layout_mode(0, 1);
    assert_eq!(toggled_mode, Some(LayoutMode::Rows));
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 1),
        Some(LayoutMode::Rows)
    );

    // 4. Secondary tag fullscreen tiled window stays fullscreen when toggled into combined view!
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut ctl, ManagerCommand::ToggleFullscreen);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    let mut vis_fs = Vec::new();
    ctl.model().collect_visible_placements(&mut vis_fs);
    assert_eq!(
        vis_fs
            .iter()
            .map(|p| (p.window, p.rect))
            .collect::<Vec<_>>(),
        vec![(WindowId(2), Rect::new(0, 0, 1920, 1080))],
        "secondary-tag tiled fullscreen window must stay fullscreen in combined view"
    );
    exec(&mut ctl, ManagerCommand::ToggleFullscreen);

    // 5. Special workspace window: visible in BarStateSnapshot in tag mode AND crosses monitors cleanly!
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut ctl, ManagerCommand::MoveToSpecialWorkspace);
    exec(&mut ctl, ManagerCommand::ToggleSpecialWorkspace);
    let sp_snap = BarStateSnapshot::from_model(ctl.model(), false, &|_| None);
    assert_eq!(
        sp_snap.focused_json()["focused"]["id"],
        "win-2",
        "open special-workspace window must appear focused in BarStateSnapshot"
    );
    exec(
        &mut ctl,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(2)),
            monitor: Some(1),
            workspace: 2,
        },
    );
    assert_eq!(ctl.model().window(WindowId(2)).map(|w| w.monitor), Some(1));
    assert_eq!(ctl.model().window_tags(WindowId(2)), TagMask::single(2));
    assert!(visible_ids(ctl.model()).contains(&WindowId(2)));

    // 6. Explicit MoveAndFollow above max_workspaces_per_monitor is rejected cleanly (no silent clamp!).
    let bad_move = ctl.execute_command(
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(2)),
            monitor: Some(1),
            workspace: 6,
        },
        999,
    );
    assert!(
        bad_move.is_err(),
        "explicit move above max_workspaces_per_monitor must error instead of clamping to tag 1"
    );
    assert_eq!(ctl.model().window_tags(WindowId(2)), TagMask::single(2));

    // 7. BarStateSnapshot tie-breaking consistency for unfocused multi-tag windows.
    exec(
        &mut ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(3),
            handle: fp(3),
            monitor: 0,
            tags: TagMask::from_tags(&[1, 2]).unwrap(),
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    let tie_snap = BarStateSnapshot::from_model(ctl.model(), false, &|_| None);
    let from_list = tie_snap.windows_json()["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == "win-3")
        .unwrap()["parentId"]
        .clone();
    let from_single = tie_snap.window_json(WindowId(3)).unwrap()["parentId"].clone();
    let from_ws = tie_snap.workspace_json_for_window(WindowId(3)).unwrap()["id"].clone();
    assert_eq!(from_list, from_single);
    assert_eq!(from_list, from_ws);

    // 8. Pinned window: FocusWindow predicts workspace_switch == None, and unpinning on tag 3 keeps tag 3!
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(&mut ctl, ManagerCommand::TogglePin);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert!(
        ManagerCommand::FocusWindow {
            window: WindowId(1)
        }
        .workspace_switch(ctl.model())
        .is_none(),
        "focusing pinned window on another tag must not predict a workspace slide"
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(&mut ctl, ManagerCommand::TogglePin); // unpin on tag 3!
    assert_eq!(ctl.model().window_tags(WindowId(1)), TagMask::single(3));
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    assert!(!visible_ids(ctl.model()).contains(&WindowId(1)));
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert!(visible_ids(ctl.model()).contains(&WindowId(1)));

    // 9. Focusing a stashed scratchpad in tag mode registers its tag assignment!
    exec(&mut ctl, ManagerCommand::MoveToScratchpad);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 4,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    assert_eq!(ctl.model().window_tags(WindowId(1)), TagMask::single(4));
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 4,
        },
    );
    assert!(visible_ids(ctl.model()).contains(&WindowId(1)));

    // 10. open_window(..., workspace = Some(2)) syncs view_mask & primary_tag so view_tag(1) works!
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(4),
            handle: Some(fp(4)),
            monitor: Some(0),
            workspace: Some(2),
            floating: None,
        },
    );
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::single(2));
    assert_eq!(ctl.model().primary_tag(0), Some(2));
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    assert_eq!(ctl.model().tag_view_mask(0), TagMask::single(1));

    // 11. Reload removing tag_rule while viewing {1, 2} restores workspace_modes[0] ("rows") on tag 1,
    //     and switching from combined {1, 2} directly to Niri resets tag 1 to Scrolling!
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    let prev_layout = MotionConfig::from_toml_str(toml).unwrap().layout.clone();
    let no_tag_rule_cfg = MotionConfig::from_toml_str(
        r#"
[layout]
style = "tags"
default_mode = "equal_columns"
workspace_modes = ["rows", "dwindle", "deck", "equal_columns", "equal_columns"]
max_workspaces_per_monitor = 5
"#,
    )
    .unwrap();
    ctl.model_mut()
        .follow_config(Some(&prev_layout), &no_tag_rule_cfg, false);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 1),
        Some(LayoutMode::Rows),
        "removing tag_rule while viewing {{1, 2}} must fall back to workspace_modes[0] (rows)"
    );

    // Combine {1, 2} again, then switch directly to Niri -> tag 1 must become Scrolling!
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    let niri_cfg = MotionConfig::from_toml_str("[layout]\nstyle = \"niri\"\n").unwrap();
    ctl.model_mut()
        .follow_config(Some(&no_tag_rule_cfg.layout), &niri_cfg, false);
    assert!(!ctl.model().is_tag_mode(0));
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 1),
        Some(LayoutMode::Scrolling),
        "leaving combined tag view into Niri must reset restored primary workspace to Scrolling"
    );

    // 12. remove_monitor preserves multi-tag assignments {1, 3} on fallback monitor!
    let tags_cfg =
        MotionConfig::from_toml_str("[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n")
            .unwrap();
    let mut rm_ctl = tag_controller(
        "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n",
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(10),
            handle: fp(10),
            monitor: 1,
            tags: TagMask::from_tags(&[1, 3]).unwrap(),
        },
    );
    rm_ctl.model_mut().remove_monitor(1).unwrap();
    assert_eq!(
        rm_ctl.model().window_tags(WindowId(10)),
        TagMask::from_tags(&[1, 3]),
        "remove_monitor must preserve multi-tag assignment on fallback monitor"
    );

    // 13. Reload clamping max_workspaces_per_monitor reconciles canonical tag 1 & rematerializes view!
    exec(
        &mut rm_ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(11),
            handle: fp(11),
            monitor: 0,
            tags: TagMask::single(5).unwrap(),
        },
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 5,
        },
    );
    let shrink_cfg = MotionConfig::from_toml_str(
        "[layout]\nstyle = \"tags\"\nlocal_workspaces_per_monitor = 3\nmax_workspaces_per_monitor = 3\n",
    )
    .unwrap();
    rm_ctl
        .model_mut()
        .follow_config(Some(&tags_cfg.layout), &shrink_cfg, false);
    assert_eq!(rm_ctl.model().window_tags(WindowId(11)), TagMask::single(1));
    let mut t1_after_clamp = Vec::new();
    rm_ctl.model().collect_all_places(0, 1, &mut t1_after_clamp);
    assert!(
        t1_after_clamp.iter().any(|p| p.window == WindowId(11)),
        "clamped window must appear in canonical tag 1 for Overview"
    );

    // 14. Default ViewTag digit recovers after a missed key-up (WorkspaceDigit parity)!
    let mut router = HotkeyRouter::default();
    router.configure(&tags_cfg).unwrap();
    let _ = router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::KEY_1,
            is_key_down: true,
        }),
        InputAction::Command(ManagerCommand::ViewTag {
            monitor: None,
            tag: 1,
        })
    );
    // Simulate missed KEY_1 key-up, then release LWIN and press Win+1 again!
    let _ = router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });
    let _ = router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::KEY_1,
            is_key_down: true,
        }),
        InputAction::Command(ManagerCommand::ViewTag {
            monitor: None,
            tag: 1,
        }),
        "default Win+1 ViewTag must recover cleanly after a missed digit key-up"
    );
}

#[test]
fn phase6_round2_review_regressions() {
    let toml = r#"
[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 1
mode = "scrolling"
scrolling_direction = "right"
"#;
    let mut ctl = tag_controller(
        toml,
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
    );

    // 1. TogglePin on a Fullscreen window with tags {1, 2} must NOT wipe its {1, 2} tags!
    exec(
        &mut ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(1),
            handle: fp(1),
            monitor: 0,
            tags: TagMask::from_tags(&[1, 2]).unwrap(),
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(&mut ctl, ManagerCommand::ToggleFullscreen);
    exec(&mut ctl, ManagerCommand::TogglePin);
    assert_eq!(
        ctl.model().window_tags(WindowId(1)),
        TagMask::from_tags(&[1, 2]),
        "no-op TogglePin on Fullscreen window must preserve multi-tag assignment"
    );

    // 2. leave_fullscreen (via focusing a second tile on tag 1) syncs demoted window across tag 2!
    exec(
        &mut ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp(2)),
            monitor: Some(0),
            workspace: None,
            floating: None,
        },
    );
    assert_eq!(
        ctl.model().window(WindowId(1)).map(|w| w.mode),
        Some(WindowMode::Tiling)
    );
    let mut tag2_places = Vec::new();
    ctl.model().collect_all_places(0, 2, &mut tag2_places);
    assert!(
        tag2_places
            .iter()
            .any(|p| p.window == WindowId(1) && p.rect != Rect::new(0, 0, 1920, 1080)),
        "demoting fullscreen W1 on tag 1 must clear its fullscreen marker on tag 2 too"
    );

    // 3. ToggleFloating on an active pinned window on tag 3 reassigns it to tag 3!
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut ctl, ManagerCommand::TogglePin);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut ctl, ManagerCommand::ToggleFloating); // active pin -> tiled on tag 3
    assert!(!ctl.model().is_pinned(WindowId(2)));
    assert_eq!(ctl.model().window_tags(WindowId(2)), TagMask::single(3));
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert!(visible_ids(ctl.model()).contains(&WindowId(2)));

    // 4. MoveAndFollow of a tiled window to a tag with a fullscreen window clears fullscreen!
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut ctl, ManagerCommand::ToggleFullscreen);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(1)),
            monitor: Some(0),
            workspace: 3,
        },
    );
    assert!(
        visible_ids(ctl.model()).contains(&WindowId(1)),
        "MoveAndFollow to a fullscreen tag must leave fullscreen so the moved tile is visible"
    );
    assert_eq!(ctl.model().focused_window(), Some(WindowId(1)));
    assert_eq!(
        ctl.model().window(WindowId(2)).map(|w| w.mode),
        Some(WindowMode::Tiling)
    );

    // 5. Cross-monitor non-following SetWindowTag of a pinned window carries it into dst live ws!
    exec(
        &mut ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    );
    exec(&mut ctl, ManagerCommand::TogglePin);
    exec(
        &mut ctl,
        ManagerCommand::SetWindowTag {
            monitor: Some(1),
            tag: 2, // M1 currently displays tag 1!
        },
    );
    assert_eq!(ctl.model().window(WindowId(1)).map(|w| w.monitor), Some(1));
    assert!(
        visible_ids(ctl.model()).contains(&WindowId(1)),
        "pinned window sent to M1 tag 2 while M1 views tag 1 must remain visible on M1"
    );

    // 6. Changed [[tag_rules]] mode overrides manual layout on that tag, while unchanged tags keep theirs!
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::SetLayoutMode {
            monitor: 0,
            workspace: 1,
            mode: LayoutMode::Rows,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::SetLayoutMode {
            monitor: 0,
            workspace: 2,
            mode: LayoutMode::Grid,
        },
    );
    exec(
        &mut ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    let prev_cfg = MotionConfig::from_toml_str(toml).unwrap();
    let changed_rule_cfg = MotionConfig::from_toml_str(
        r#"
[layout]
style = "tags"
default_mode = "equal_columns"
max_workspaces_per_monitor = 5

[[tag_rules]]
tag = 1
mode = "deck"
"#,
    )
    .unwrap();
    ctl.model_mut()
        .follow_config(Some(&prev_cfg.layout), &changed_rule_cfg, false);
    exec(
        &mut ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 1),
        Some(LayoutMode::Deck),
        "changed [[tag_rules]] mode must override manual layout on tag 1"
    );
    assert_eq!(
        ctl.model().workspace_layout_mode(0, 2),
        Some(LayoutMode::Grid),
        "unchanged tag 2 must preserve its manual Grid layout"
    );

    // Strip direction change while viewing {1, 2} refreshes saved_primary strip!
    let scroll_right = MotionConfig::from_toml_str(
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nmode = \"scrolling\"\nscrolling_direction = \"right\"\n",
    )
    .unwrap();
    let scroll_down = MotionConfig::from_toml_str(
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nmode = \"scrolling\"\nscrolling_direction = \"down\"\n",
    )
    .unwrap();
    let mut strip_ctl = tag_controller(
        "[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nmode = \"scrolling\"\nscrolling_direction = \"right\"\n",
        vec![monitor("M0", 0, 1920, 1080)],
    );
    for id in 1..=2 {
        exec(
            &mut strip_ctl,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(fp(id)),
                monitor: Some(0),
                workspace: None,
                floating: None,
            },
        );
    }
    exec(
        &mut strip_ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    strip_ctl
        .model_mut()
        .follow_config(Some(&scroll_right.layout), &scroll_down, false);
    let mut canon_down = Vec::new();
    strip_ctl.model().collect_all_places(0, 1, &mut canon_down);
    assert_eq!(canon_down.len(), 2);
    assert!(
        canon_down[0].rect.y != canon_down[1].rect.y
            && canon_down[0].rect.x == canon_down[1].rect.x,
        "reloading scrolling_direction=down while viewing {{1, 2}} must refresh canonical saved_primary strip: {canon_down:?}"
    );

    // 7. remove_monitor relocates a multi-tag floating window ONCE and scrubs stale copied slots!
    let mut rm_ctl = tag_controller(
        "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n",
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(20),
            handle: Some(fp(20)),
            monitor: Some(1),
            workspace: Some(1),
            floating: Some(Rect::new(2100, 120, 400, 300)),
        },
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::ToggleWindowTag {
            window: Some(WindowId(20)),
            tag: 3,
        },
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::RouteWindowTags {
            window: WindowId(21),
            handle: fp(21),
            monitor: 1,
            tags: TagMask::single(3).unwrap(),
        },
    );
    exec(
        &mut rm_ctl,
        ManagerCommand::ToggleViewTag {
            monitor: Some(1),
            tag: 3,
        },
    );
    rm_ctl.model_mut().remove_monitor(1).unwrap();
    let migrated_rect = match rm_ctl.model().window(WindowId(20)).map(|w| w.mode) {
        Some(WindowMode::Floating { rect, .. }) => rect,
        other => panic!("expected floating window 20, got {other:?}"),
    };
    assert_eq!(
        migrated_rect.x, 180,
        "multi-tag floating window must be relocated once (2100 -> 180), not twice (-> 0)"
    );
    let mut m0_tag1 = Vec::new();
    rm_ctl.model().collect_all_places(0, 1, &mut m0_tag1);
    assert!(
        !m0_tag1.iter().any(|p| p.window == WindowId(21)),
        "tag-3-only window copied from combined {{1, 3}} view must not linger on fallback tag 1"
    );
}

#[test]
fn phase6_round3_review_regressions() {
    let toml = "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n";

    // 1. Exchanging active workspaces between monitors must keep retained pin's original tag mask!
    let mut swap_ctl = tag_controller(
        toml,
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
    );
    exec(
        &mut swap_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp(1)),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(Rect::new(100, 100, 400, 300)),
        },
    );
    exec(&mut swap_ctl, ManagerCommand::TogglePin);
    exec(
        &mut swap_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    exec(
        &mut swap_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp(2)),
            monitor: Some(0),
            workspace: Some(3),
            floating: None,
        },
    );
    exec(
        &mut swap_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(3),
            handle: Some(fp(3)),
            monitor: Some(1),
            workspace: Some(1),
            floating: None,
        },
    );
    exec(
        &mut swap_ctl,
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
    );
    exec(&mut swap_ctl, ManagerCommand::MoveWorkspace { monitor: 1 });
    assert_eq!(
        swap_ctl.model().window(WindowId(1)).map(|w| w.monitor),
        Some(0)
    );
    assert!(swap_ctl.model().is_pinned(WindowId(1)));
    assert_eq!(
        swap_ctl.model().window_tags(WindowId(1)),
        TagMask::single(1),
        "retained pin on monitor 0 must keep its original tag {{1}} assignment after MoveWorkspace"
    );
    assert_eq!(
        swap_ctl.model().window(WindowId(2)).map(|w| w.monitor),
        Some(1)
    );
    assert_eq!(
        swap_ctl.model().window_tags(WindowId(2)),
        TagMask::single(1)
    );
    assert_eq!(
        swap_ctl.model().window(WindowId(3)).map(|w| w.monitor),
        Some(0)
    );
    assert_eq!(
        swap_ctl.model().window_tags(WindowId(3)),
        TagMask::single(3)
    );

    // 2. MoveAndFollow of an unpinned floating window onto a tag with a fullscreen window must
    // preserve fullscreen AND reveal the floating window above fullscreen!
    let mut float_ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);
    exec(
        &mut float_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(10),
            handle: Some(fp(10)),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(Rect::new(150, 150, 420, 320)),
        },
    );
    exec(
        &mut float_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut float_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(11),
            handle: Some(fp(11)),
            monitor: Some(0),
            workspace: Some(2),
            floating: None,
        },
    );
    exec(&mut float_ctl, ManagerCommand::ToggleFullscreen);
    exec(
        &mut float_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut float_ctl,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(10)),
            monitor: None,
            workspace: 2,
        },
    );
    assert!(
        matches!(
            float_ctl.model().window(WindowId(11)).map(|w| w.mode),
            Some(WindowMode::Fullscreen { .. })
        ),
        "destination fullscreen window must stay fullscreen when following a floating window"
    );
    let vis = visible_ids(float_ctl.model());
    assert!(
        vis.contains(&WindowId(10)),
        "followed floating window must be revealed above fullscreen, got {vis:?}"
    );
    assert_eq!(float_ctl.model().focused_window(), Some(WindowId(10)));

    // 3. MoveAndFollow of a fullscreen window A onto tag 2 already occupied by fullscreen window B
    // (tagged {2, 3}) with an active pinned float P must demote B across its tags, give A the
    // fullscreen slot, AND keep pinned float P visible above A without another tag switch!
    let mut fs_ctl = tag_controller(toml, vec![monitor("M0", 0, 1920, 1080)]);
    exec(
        &mut fs_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(19),
            handle: Some(fp(19)),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(Rect::new(80, 80, 320, 220)),
        },
    );
    exec(&mut fs_ctl, ManagerCommand::TogglePin);
    exec(
        &mut fs_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(20),
            handle: Some(fp(20)),
            monitor: Some(0),
            workspace: Some(1),
            floating: None,
        },
    );
    exec(&mut fs_ctl, ManagerCommand::ToggleFullscreen);
    exec(
        &mut fs_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(22),
            handle: Some(fp(22)),
            monitor: Some(0),
            workspace: Some(3),
            floating: None,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::OpenWindow {
            window: WindowId(21),
            handle: Some(fp(21)),
            monitor: Some(0),
            workspace: Some(2),
            floating: None,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::ToggleWindowTag {
            window: Some(WindowId(21)),
            tag: 3,
        },
    );
    exec(&mut fs_ctl, ManagerCommand::ToggleFullscreen);
    exec(
        &mut fs_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 1,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(20)),
            monitor: None,
            workspace: 2,
        },
    );
    assert!(
        matches!(
            fs_ctl.model().window(WindowId(20)).map(|w| w.mode),
            Some(WindowMode::Fullscreen { .. })
        ),
        "moved fullscreen window A must remain fullscreen"
    );
    assert_eq!(
        fs_ctl.model().window(WindowId(21)).map(|w| w.mode),
        Some(WindowMode::Tiling),
        "competing fullscreen window B must be demoted to tiling"
    );
    assert_eq!(fs_ctl.model().focused_window(), Some(WindowId(20)));
    let fs_vis = visible_ids(fs_ctl.model());
    assert_eq!(
        fs_vis,
        vec![WindowId(19), WindowId(20)],
        "moved fullscreen window A must own tag 2's fullscreen slot while keeping pinned float P visible: {fs_vis:?}"
    );
    // Verify B's demotion also synced to tag 3 (so pinned P, B, and sibling 22 are all visible!).
    exec(
        &mut fs_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 3,
        },
    );
    assert_eq!(
        fs_ctl.model().window(WindowId(21)).map(|w| w.mode),
        Some(WindowMode::Tiling)
    );
    assert_eq!(
        visible_ids(fs_ctl.model()),
        vec![WindowId(19), WindowId(21), WindowId(22)],
        "demoted window B must no longer occupy tag 3's fullscreen slot"
    );

    // 4. Guard: MoveAndFollow of fullscreen window A onto tag 2 when A ALREADY owns tag 2's
    // fullscreen slot (e.g. A was on {1, 2} and narrows to {2}) must NOT demote A!
    exec(
        &mut fs_ctl,
        ManagerCommand::ViewTag {
            monitor: Some(0),
            tag: 2,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::ToggleWindowTag {
            window: Some(WindowId(20)),
            tag: 1,
        },
    );
    exec(
        &mut fs_ctl,
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(20)),
            monitor: None,
            workspace: 2,
        },
    );
    assert!(
        matches!(
            fs_ctl.model().window(WindowId(20)).map(|w| w.mode),
            Some(WindowMode::Fullscreen { .. })
        ),
        "fullscreen window A already owning tag 2 must not be demoted"
    );
    assert_eq!(
        visible_ids(fs_ctl.model()),
        vec![WindowId(19), WindowId(20)]
    );
}

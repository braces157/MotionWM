use std::collections::HashMap;
use std::path::Path;

use motionwm::commands::ManagerCommand;
use motionwm::config::{AnimationStyle, BackdropStyle, Easing, MotionConfig, MotionSection};
use motionwm::controller::Controller;
use motionwm::layout::{Direction, MonitorSpec, Rect, WindowId};
use motionwm::model::{HandleFingerprint, WorkspaceModel};
use motionwm::recovery::RecoveryJournal;
use motionwm::rules::{RuleEffects, RuleEngine, WindowIdentity};
use motionwm::timeline::{EvaluatedTrack, Pose};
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
        hwnd: (0x3000 + id) as isize,
        pid: 6200 + id,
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

fn new_controller(motion: MotionSection) -> Controller<MockBackend> {
    let model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080)], 0).expect("model");
    let mut ctrl = Controller::new(model, MockBackend::default(), RecoveryJournal::in_memory());
    ctrl.set_motion(motion);
    ctrl
}

fn open_window(ctrl: &mut Controller<MockBackend>, id: u32, now_ns: u64) -> WindowId {
    let win = WindowId(id);
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: win,
            handle: Some(fp(id)),
            monitor: Some(0),
            workspace: None,
            floating: None,
        },
        now_ns,
    )
    .expect("open window");
    win
}

fn sample_start_and_end(
    ctrl: &mut Controller<MockBackend>,
    start_ns: u64,
) -> (Vec<EvaluatedTrack>, Vec<EvaluatedTrack>) {
    let mut start = Vec::new();
    let mut end = Vec::new();
    ctrl.timeline_mut().evaluate_frame(start_ns, &mut start);
    ctrl.timeline_mut()
        .evaluate_frame(start_ns + 5_000_000_000, &mut end);
    (start, end)
}

#[test]
fn phase3_config_defaults_and_example_stay_backward_compatible() {
    let cfg = MotionConfig::from_toml_str("").expect("empty config");
    assert!(!cfg.appearance.shadows_enabled);
    assert_eq!(cfg.appearance.shadow_radius, 18);
    assert_eq!(cfg.appearance.shadow_offset_x, 0);
    assert_eq!(cfg.appearance.shadow_offset_y, 6);
    assert_eq!(cfg.appearance.focused_shadow_hex, "#000000");
    assert_eq!(cfg.appearance.focused_shadow_opacity, 45);
    assert_eq!(cfg.appearance.unfocused_shadow_hex, "#000000");
    assert_eq!(cfg.appearance.unfocused_shadow_opacity, 25);
    assert_eq!(cfg.appearance.backdrop, BackdropStyle::None);

    assert_eq!(cfg.motion.open_style, AnimationStyle::PopIn);
    assert_eq!(cfg.motion.close_style, AnimationStyle::None);
    assert_eq!(cfg.motion.move_style, AnimationStyle::Slide);
    assert_eq!(cfg.motion.workspace_style, AnimationStyle::Slide);
    assert_eq!(cfg.motion.scratchpad_style, AnimationStyle::None);
    assert_eq!(cfg.motion.zoom_start_percent, 87);
    assert_eq!(cfg.motion.close_ms, 140);

    let example = MotionConfig::load_file(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/config.example.toml"
    )))
    .expect("load config.example.toml");
    assert_eq!(
        example.appearance.shadows_enabled,
        cfg.appearance.shadows_enabled
    );
    assert_eq!(
        example.appearance.shadow_radius,
        cfg.appearance.shadow_radius
    );
    assert_eq!(
        example.appearance.shadow_offset_x,
        cfg.appearance.shadow_offset_x
    );
    assert_eq!(
        example.appearance.shadow_offset_y,
        cfg.appearance.shadow_offset_y
    );
    assert_eq!(
        example.appearance.focused_shadow_opacity,
        cfg.appearance.focused_shadow_opacity
    );
    assert_eq!(
        example.appearance.unfocused_shadow_opacity,
        cfg.appearance.unfocused_shadow_opacity
    );
    assert_eq!(example.appearance.backdrop, cfg.appearance.backdrop);
    assert_eq!(example.motion.open_style, cfg.motion.open_style);
    assert_eq!(example.motion.close_style, cfg.motion.close_style);
    assert_eq!(example.motion.move_style, cfg.motion.move_style);
    assert_eq!(example.motion.workspace_style, cfg.motion.workspace_style);
    assert_eq!(example.motion.scratchpad_style, cfg.motion.scratchpad_style);
    assert_eq!(
        example.motion.zoom_start_percent,
        cfg.motion.zoom_start_percent
    );
    assert_eq!(example.motion.close_ms, cfg.motion.close_ms);
}

#[test]
fn phase3_config_parses_all_styles_and_validates_bounds() {
    let parsed = MotionConfig::from_toml_str(
        r##"
        [appearance]
        shadows_enabled = true
        shadow_radius = 64
        shadow_offset_x = -32
        shadow_offset_y = 32
        focused_shadow_hex = "#1a1b26"
        focused_shadow_opacity = 100
        unfocused_shadow_hex = "#11111b"
        unfocused_shadow_opacity = 0
        backdrop = "mica_alt"

        [motion]
        open_style = "pop_in"
        close_style = "fade"
        move_style = "zoom"
        workspace_style = "none"
        scratchpad_style = "slide"
        zoom_start_percent = 50
        close_ms = 2000
        "##,
    )
    .expect("valid boundary config");

    assert!(parsed.appearance.shadows_enabled);
    assert_eq!(parsed.appearance.shadow_radius, 64);
    assert_eq!(parsed.appearance.shadow_offset_x, -32);
    assert_eq!(parsed.appearance.shadow_offset_y, 32);
    assert_eq!(parsed.appearance.backdrop, BackdropStyle::MicaAlt);
    assert_eq!(parsed.motion.open_style, AnimationStyle::PopIn);
    assert_eq!(parsed.motion.close_style, AnimationStyle::Fade);
    assert_eq!(parsed.motion.move_style, AnimationStyle::Zoom);
    assert_eq!(parsed.motion.workspace_style, AnimationStyle::None);
    assert_eq!(parsed.motion.scratchpad_style, AnimationStyle::Slide);
    assert_eq!(parsed.motion.zoom_start_percent, 50);
    assert_eq!(parsed.motion.close_ms, 2000);

    for backdrop in ["none", "mica", "mica_alt", "acrylic", "legacy_blur"] {
        let toml = format!("[appearance]\nbackdrop = \"{backdrop}\"");
        let cfg = MotionConfig::from_toml_str(&toml).expect("valid backdrop");
        assert_eq!(cfg.appearance.backdrop.as_str(), backdrop);
    }

    for invalid in [
        "[appearance]\nshadow_radius = 3",
        "[appearance]\nshadow_radius = 65",
        "[appearance]\nshadow_offset_x = -33",
        "[appearance]\nshadow_offset_x = 33",
        "[appearance]\nshadow_offset_y = -33",
        "[appearance]\nshadow_offset_y = 33",
        "[appearance]\nfocused_shadow_opacity = 101",
        "[appearance]\nunfocused_shadow_opacity = 101",
        "[appearance]\nfocused_shadow_hex = \"#123\"",
        "[appearance]\nunfocused_shadow_hex = \"black\"",
        "[appearance]\nbackdrop = \"blur\"",
        "[motion]\nzoom_start_percent = 49",
        "[motion]\nzoom_start_percent = 100",
        "[motion]\nclose_ms = 2001",
        "[motion]\nopen_style = \"bounce\"",
    ] {
        assert!(
            MotionConfig::from_toml_str(invalid).is_err(),
            "expected config rejection for:\n{invalid}"
        );
    }
}

#[test]
fn phase3_rule_effects_merge_and_respect_ignore_and_out_of_reach() {
    let cfg = MotionConfig::from_toml_str(
        r#"
        [[rules]]
        name = "terminal-backdrop"
        process_equals = "WindowsTerminal"
        action = "tile"
        backdrop = "acrylic"
        animation_style = "fade"

        [[rules]]
        name = "terminal-popup-no-shadow"
        process_equals = "WindowsTerminal"
        title_contains = "Quake"
        action = "float"
        no_shadow = true
        no_anim = true

        [[rules]]
        name = "ignored-app"
        process_equals = "OverlayApp"
        action = "ignore"
        no_shadow = true
        backdrop = "mica"
        "#,
    )
    .expect("parse rules");

    let engine = RuleEngine::with_builtin_defaults(cfg.rules.clone()).expect("rule engine");
    let term_regular = WindowIdentity {
        process_name: "WindowsTerminal".into(),
        title: "PowerShell".into(),
        is_resizable: true,
        ..Default::default()
    };
    assert_eq!(
        engine.effects(&term_regular),
        RuleEffects {
            animation_style: Some(AnimationStyle::Fade),
            no_anim: false,
            no_shadow: false,
            backdrop: Some(BackdropStyle::Acrylic),
            ..RuleEffects::default()
        }
    );

    let term_quake = WindowIdentity {
        process_name: "WindowsTerminal".into(),
        title: "Quake Shell".into(),
        is_resizable: true,
        ..Default::default()
    };
    assert_eq!(
        engine.effects(&term_quake),
        RuleEffects {
            animation_style: Some(AnimationStyle::Fade),
            no_anim: true,
            no_shadow: true,
            backdrop: Some(BackdropStyle::Acrylic),
            ..RuleEffects::default()
        }
    );

    let ignored = WindowIdentity {
        process_name: "OverlayApp".into(),
        is_resizable: true,
        ..Default::default()
    };
    assert_eq!(engine.effects(&ignored), RuleEffects::default());

    let out_of_reach = WindowIdentity {
        process_name: "WindowsTerminal".into(),
        out_of_reach: true,
        is_resizable: true,
        ..Default::default()
    };
    assert_eq!(engine.effects(&out_of_reach), RuleEffects::default());
}

#[test]
fn pose_enter_and_exit_styles_produce_expected_geometry() {
    let area = Rect::new(0, 0, 1920, 1080);
    let right_tile = Rect::new(965, 10, 945, 1060);

    // Default 87% PopIn matches historical enter_popin pixel-for-pixel.
    assert_eq!(
        Pose::enter_for_style(right_tile, area, AnimationStyle::PopIn, 87, false),
        Some(Pose::enter_popin(right_tile))
    );

    // Zoom starts opaque at the requested scale percentage.
    let zoom_in = Pose::enter_for_style(right_tile, area, AnimationStyle::Zoom, 70, false)
        .expect("zoom pose");
    assert_eq!(zoom_in.alpha, 255);
    assert!(zoom_in.rect.width < right_tile.width && zoom_in.rect.height < right_tile.height);

    // Fade keeps the target rect unchanged and starts transparent.
    assert_eq!(
        Pose::enter_for_style(right_tile, area, AnimationStyle::Fade, 87, false),
        Some(Pose::new(right_tile, 0))
    );

    // Slide from nearest edge shifts right_tile to the right; from_top_edge drops from above.
    let slide_in = Pose::enter_for_style(right_tile, area, AnimationStyle::Slide, 87, false)
        .expect("slide pose");
    assert_eq!(slide_in.alpha, 0);
    assert!(slide_in.rect.x > right_tile.x);
    assert_eq!(slide_in.rect.y, right_tile.y);

    let top_slide = Pose::enter_for_style(right_tile, area, AnimationStyle::Slide, 87, true)
        .expect("top slide pose");
    assert_eq!(top_slide.alpha, 0);
    assert_eq!(top_slide.rect.x, right_tile.x);
    assert!(top_slide.rect.y < right_tile.y);

    assert_eq!(
        Pose::enter_for_style(right_tile, area, AnimationStyle::None, 87, false),
        None
    );
    assert_eq!(
        Pose::exit_for_style(right_tile, area, AnimationStyle::None, 87, false),
        None
    );

    // Exit styles always end transparent.
    for style in [
        AnimationStyle::PopIn,
        AnimationStyle::Zoom,
        AnimationStyle::Fade,
        AnimationStyle::Slide,
    ] {
        let exit = Pose::exit_for_style(right_tile, area, style, 80, false).expect("exit pose");
        assert_eq!(exit.alpha, 0, "style {style:?} must exit to alpha 0");
    }
}

#[test]
fn open_style_controls_new_window_entry_tracks() {
    for style in [
        AnimationStyle::PopIn,
        AnimationStyle::Zoom,
        AnimationStyle::Fade,
        AnimationStyle::Slide,
        AnimationStyle::None,
    ] {
        let mut motion = MotionSection::DEFAULT;
        motion.open_style = style;
        motion.zoom_start_percent = 75;
        let mut ctrl = new_controller(motion);

        let t0 = 10_000_000;
        let w1 = open_window(&mut ctrl, 1, t0);
        if style == AnimationStyle::None {
            assert!(
                !ctrl.timeline().is_active(),
                "open_style=none should not animate"
            );
            continue;
        }
        assert!(
            ctrl.timeline().is_active(),
            "open_style={style:?} should animate"
        );
        let (start, end) = sample_start_and_end(&mut ctrl, t0);
        let s = start
            .iter()
            .find(|t| t.window == w1)
            .expect("start open track");
        let e = end.iter().find(|t| t.window == w1).expect("end open track");
        assert_eq!(e.pose.alpha, 255);
        match style {
            AnimationStyle::PopIn => {
                assert_eq!(s.pose.alpha, 0);
                assert!(s.pose.rect.width < e.pose.rect.width);
            }
            AnimationStyle::Zoom => {
                assert_eq!(s.pose.alpha, 255);
                assert!(s.pose.rect.width < e.pose.rect.width);
            }
            AnimationStyle::Fade => {
                assert_eq!(s.pose.alpha, 0);
                assert_eq!(s.pose.rect, e.pose.rect);
            }
            AnimationStyle::Slide => {
                assert_eq!(s.pose.alpha, 0);
                assert_ne!(s.pose.rect, e.pose.rect);
                assert_eq!(s.pose.rect.width, e.pose.rect.width);
            }
            AnimationStyle::None => unreachable!(),
        }
    }
}

#[test]
fn workspace_style_and_legacy_glide_fallback_behave_as_configured() {
    // Fade workspace switch keeps rects in place and cross-fades leaving/entering windows.
    let mut motion = MotionSection::DEFAULT;
    motion.workspace_style = AnimationStyle::Fade;
    let mut ctrl = new_controller(motion);
    let w1 = open_window(&mut ctrl, 1, 10_000_000);
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        500_000_000,
    )
    .expect("switch to ws 2");
    let w2 = open_window(&mut ctrl, 2, 1_000_000_000);

    let t_switch = 2_000_000_000;
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        t_switch,
    )
    .expect("switch back to ws 1");
    assert!(ctrl.timeline().is_active());
    let (start, end) = sample_start_and_end(&mut ctrl, t_switch);
    let s_leave = start.iter().find(|t| t.window == w2).expect("leave start");
    let e_leave = end.iter().find(|t| t.window == w2).expect("leave end");
    let s_enter = start.iter().find(|t| t.window == w1).expect("enter start");
    let e_enter = end.iter().find(|t| t.window == w1).expect("enter end");
    assert_eq!(s_leave.pose.rect, e_leave.pose.rect);
    assert_eq!((s_leave.pose.alpha, e_leave.pose.alpha), (255, 0));
    assert_eq!(s_enter.pose.rect, e_enter.pose.rect);
    assert_eq!((s_enter.pose.alpha, e_enter.pose.alpha), (0, 255));

    // None skips workspace transition entirely.
    motion.workspace_style = AnimationStyle::None;
    ctrl.set_motion(motion);
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        8_000_000_000,
    )
    .expect("instant switch");
    assert!(!ctrl.timeline().is_active());

    // Legacy workspace_easing = "glide" with default workspace_style = "slide" preserves fade.
    let mut legacy_motion = MotionSection::DEFAULT;
    legacy_motion.workspace_easing = Easing::Glide;
    legacy_motion.workspace_style = AnimationStyle::Slide;
    let mut legacy_ctrl = new_controller(legacy_motion);
    let lw1 = open_window(&mut legacy_ctrl, 10, 10_000_000);
    let t_legacy = 500_000_000;
    legacy_ctrl
        .execute_command(
            ManagerCommand::SwitchWorkspace {
                monitor: Some(0),
                workspace: 2,
            },
            t_legacy,
        )
        .expect("legacy glide switch");
    assert!(legacy_ctrl.timeline().is_active());
    let (ls, le) = sample_start_and_end(&mut legacy_ctrl, t_legacy);
    let sl = ls.iter().find(|t| t.window == lw1).expect("glide start");
    let el = le.iter().find(|t| t.window == lw1).expect("glide end");
    assert_eq!(sl.pose.rect, el.pose.rect);
    assert_eq!((sl.pose.alpha, el.pose.alpha), (255, 0));
}

#[test]
fn move_style_controls_swap_and_reflow_tracks() {
    // Fade move_style fades swapped tiles in place at their destination rects.
    let mut motion = MotionSection::DEFAULT;
    motion.move_style = AnimationStyle::Fade;
    let mut ctrl = new_controller(motion);
    let w1 = open_window(&mut ctrl, 1, 10_000_000);
    let w2 = open_window(&mut ctrl, 2, 500_000_000);
    let t_swap = 1_000_000_000;
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Left,
        },
        t_swap,
    )
    .expect("swap tiles");
    assert!(ctrl.timeline().is_active());
    let (start, end) = sample_start_and_end(&mut ctrl, t_swap);
    for win in [w1, w2] {
        let s = start.iter().find(|t| t.window == win).expect("start track");
        let e = end.iter().find(|t| t.window == win).expect("end track");
        assert_eq!(s.pose.rect, e.pose.rect);
        assert_eq!((s.pose.alpha, e.pose.alpha), (0, 255));
    }

    // move_style = None disables reflow/swap animation completely.
    motion.move_style = AnimationStyle::None;
    ctrl.set_motion(motion);
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Right,
        },
        8_000_000_000,
    )
    .expect("instant swap");
    assert!(!ctrl.timeline().is_active());
}

#[test]
fn close_style_emits_frontmost_exit_track_and_respects_none() {
    // Default close_style = None emits no timeline when closing the sole window.
    let mut ctrl_none = new_controller(MotionSection::DEFAULT);
    let solo = open_window(&mut ctrl_none, 1, 10_000_000);
    ctrl_none
        .execute_command(
            ManagerCommand::CloseWindow { window: Some(solo) },
            500_000_000,
        )
        .expect("close solo");
    assert!(!ctrl_none.timeline().is_active());

    // Enabled close_style emits closing pop-out track painted in front (last track) of growing sibling.
    let mut motion = MotionSection::DEFAULT;
    motion.close_style = AnimationStyle::PopIn;
    motion.close_ms = 120;
    let mut ctrl = new_controller(motion);
    let w1 = open_window(&mut ctrl, 1, 10_000_000);
    let w2 = open_window(&mut ctrl, 2, 500_000_000);

    let t_close2 = 1_000_000_000;
    ctrl.execute_command(ManagerCommand::CloseWindow { window: Some(w2) }, t_close2)
        .expect("close w2");
    assert!(ctrl.timeline().is_active());
    let (start, end) = sample_start_and_end(&mut ctrl, t_close2);
    let s_last = start.last().expect("closing track last at start");
    let e_last = end.last().expect("closing track last at end");
    assert_eq!(s_last.window, w2);
    assert_eq!(e_last.window, w2);
    assert_eq!(s_last.pose.alpha, 255);
    assert_eq!(e_last.pose.alpha, 0);
    assert!(e_last.pose.rect.width < s_last.pose.rect.width);
    assert!(start.iter().any(|t| t.window == w1));

    // Closing the final remaining window uses close_ms directly.
    let t_close1 = 8_000_000_000;
    ctrl.execute_command(ManagerCommand::CloseWindow { window: Some(w1) }, t_close1)
        .expect("close w1");
    assert!(ctrl.timeline().is_active());
    let (s1, e1) = sample_start_and_end(&mut ctrl, t_close1);
    assert_eq!(s1.len(), 1);
    assert_eq!(s1[0].window, w1);
    assert_eq!(e1[0].pose.alpha, 0);
}

#[test]
fn scratchpad_style_toggles_between_instant_and_animated_overlay() {
    let mut motion = MotionSection::DEFAULT;
    // Default scratchpad_style = None stays instant.
    let mut ctrl = new_controller(motion);
    let w1 = open_window(&mut ctrl, 1, 10_000_000);
    let w2 = open_window(&mut ctrl, 2, 500_000_000);
    ctrl.execute_command(ManagerCommand::MoveToScratchpad, 1_000_000_000)
        .expect("move w2 to scratchpad");
    // Drain any reflow animation from removing w2 from tiling before toggling.
    let _ = sample_start_and_end(&mut ctrl, 1_000_000_000);

    ctrl.execute_command(
        ManagerCommand::ToggleScratchpad { slot: None },
        7_000_000_000,
    )
    .expect("instant reveal");
    assert!(!ctrl.timeline().is_active());
    ctrl.execute_command(
        ManagerCommand::ToggleScratchpad { slot: None },
        7_500_000_000,
    )
    .expect("instant hide");
    assert!(!ctrl.timeline().is_active());

    // Enabling scratchpad_style = Slide animates reveal from top edge while keeping w1 stationary.
    motion.scratchpad_style = AnimationStyle::Slide;
    ctrl.set_motion(motion);
    let t_reveal = 8_000_000_000;
    ctrl.execute_command(ManagerCommand::ToggleScratchpad { slot: None }, t_reveal)
        .expect("animated reveal");
    assert!(ctrl.timeline().is_active());
    let (rs, re) = sample_start_and_end(&mut ctrl, t_reveal);
    let bg_s = rs
        .iter()
        .find(|t| t.window == w1)
        .expect("stationary sibling start");
    let bg_e = re
        .iter()
        .find(|t| t.window == w1)
        .expect("stationary sibling end");
    assert_eq!(bg_s.pose, bg_e.pose);
    let rev_s = rs.iter().find(|t| t.window == w2).expect("reveal start");
    let rev_e = re.iter().find(|t| t.window == w2).expect("reveal end");
    assert_eq!(rev_s.pose.alpha, 0);
    assert_eq!(rev_e.pose.alpha, 255);
    assert!(rev_s.pose.rect.y < rev_e.pose.rect.y);

    // Hiding the scratchpad animates it back out with end.alpha == 0.
    let t_hide = 15_000_000_000;
    ctrl.execute_command(ManagerCommand::ToggleScratchpad { slot: None }, t_hide)
        .expect("animated hide");
    assert!(ctrl.timeline().is_active());
    let (hs, he) = sample_start_and_end(&mut ctrl, t_hide);
    let hide_s = hs.last().expect("hide start");
    let hide_e = he.last().expect("hide end");
    assert_eq!(hide_s.window, w2);
    assert_eq!(hide_e.window, w2);
    assert_eq!(hide_s.pose.alpha, 255);
    assert_eq!(hide_e.pose.alpha, 0);
    assert!(hide_e.pose.rect.y < hide_s.pose.rect.y);
}

#[test]
fn per_window_motion_overrides_bypass_or_override_global_styles() {
    let mut motion = MotionSection::DEFAULT;
    motion.open_style = AnimationStyle::Slide;
    motion.close_style = AnimationStyle::PopIn;
    let mut ctrl = new_controller(motion);

    // Window 1 has no_anim = true: neither open nor close animates.
    ctrl.set_window_motion_override(WindowId(1), None, true);
    let w1 = open_window(&mut ctrl, 1, 10_000_000);
    assert!(!ctrl.timeline().is_active());
    ctrl.execute_command(
        ManagerCommand::CloseWindow { window: Some(w1) },
        500_000_000,
    )
    .expect("close no_anim window");
    assert!(!ctrl.timeline().is_active());

    // Window 2 overrides global Slide with Fade on open.
    ctrl.set_window_motion_override(WindowId(2), Some(AnimationStyle::Fade), false);
    let t_open = 1_000_000_000;
    let w2 = open_window(&mut ctrl, 2, t_open);
    assert!(ctrl.timeline().is_active());
    let (s, e) = sample_start_and_end(&mut ctrl, t_open);
    let s2 = s.iter().find(|t| t.window == w2).expect("fade start");
    let e2 = e.iter().find(|t| t.window == w2).expect("fade end");
    assert_eq!(s2.pose.rect, e2.pose.rect);
    assert_eq!((s2.pose.alpha, e2.pose.alpha), (0, 255));
}

#[test]
fn special_workspace_zoom_workspace_and_all_close_and_move_styles_work() {
    // 1. Special workspace respects scratchpad_style = None (instant) vs Zoom / PopIn (animated).
    let mut motion = MotionSection::DEFAULT;
    let mut ctrl = new_controller(motion);
    let w1 = open_window(&mut ctrl, 1, 10_000_000);
    let w2 = open_window(&mut ctrl, 2, 500_000_000);
    ctrl.execute_command(ManagerCommand::MoveToSpecialWorkspace, 1_000_000_000)
        .expect("move w2 to special workspace");
    let _ = sample_start_and_end(&mut ctrl, 1_000_000_000);

    // Default scratchpad_style = None toggles special workspace instantaneously.
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, 7_000_000_000)
        .expect("instant open special");
    assert!(!ctrl.timeline().is_active());
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, 7_500_000_000)
        .expect("instant close special");
    assert!(!ctrl.timeline().is_active());

    // scratchpad_style = Zoom animates reveal (alpha 255 scaled) and hide (alpha 0 scaled)
    // while keeping background tile w1 stationary.
    motion.scratchpad_style = AnimationStyle::Zoom;
    motion.zoom_start_percent = 75;
    ctrl.set_motion(motion);
    let t_open = 8_000_000_000;
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, t_open)
        .expect("animated open special");
    assert!(ctrl.timeline().is_active());
    let (os, oe) = sample_start_and_end(&mut ctrl, t_open);
    let sp_s = os.iter().find(|t| t.window == w2).expect("special start");
    let sp_e = oe.iter().find(|t| t.window == w2).expect("special end");
    assert_eq!((sp_s.pose.alpha, sp_e.pose.alpha), (255, 255));
    assert!(sp_s.pose.rect.width < sp_e.pose.rect.width);
    let bg_s = os.iter().find(|t| t.window == w1).expect("bg start");
    let bg_e = oe.iter().find(|t| t.window == w1).expect("bg end");
    assert_eq!(bg_s.pose, bg_e.pose);

    let t_close = 15_000_000_000;
    ctrl.execute_command(ManagerCommand::ToggleSpecialWorkspace, t_close)
        .expect("animated close special");
    assert!(ctrl.timeline().is_active());
    let (cs, ce) = sample_start_and_end(&mut ctrl, t_close);
    let hide_s = cs.last().expect("special hide start");
    let hide_e = ce.last().expect("special hide end");
    assert_eq!(hide_s.window, w2);
    assert_eq!((hide_s.pose.alpha, hide_e.pose.alpha), (255, 0));
    assert!(hide_e.pose.rect.width < hide_s.pose.rect.width);

    // 2. workspace_style = Zoom and PopIn emit centered scaled enter/exit tracks.
    for style in [AnimationStyle::Zoom, AnimationStyle::PopIn] {
        let mut ws_motion = MotionSection::DEFAULT;
        ws_motion.workspace_style = style;
        ws_motion.zoom_start_percent = 80;
        let mut ws_ctrl = new_controller(ws_motion);
        let a = open_window(&mut ws_ctrl, 11, 10_000_000);
        ws_ctrl
            .execute_command(
                ManagerCommand::SwitchWorkspace {
                    monitor: Some(0),
                    workspace: 2,
                },
                500_000_000,
            )
            .expect("switch to ws 2");
        let b = open_window(&mut ws_ctrl, 12, 1_000_000_000);
        let t_sw = 2_000_000_000;
        ws_ctrl
            .execute_command(
                ManagerCommand::SwitchWorkspace {
                    monitor: Some(0),
                    workspace: 1,
                },
                t_sw,
            )
            .expect("switch back to ws 1");
        assert!(ws_ctrl.timeline().is_active());
        let (s, e) = sample_start_and_end(&mut ws_ctrl, t_sw);
        let out_s = s.iter().find(|t| t.window == b).expect("out start");
        let out_e = e.iter().find(|t| t.window == b).expect("out end");
        let in_s = s.iter().find(|t| t.window == a).expect("in start");
        let in_e = e.iter().find(|t| t.window == a).expect("in end");
        assert_eq!((out_s.pose.alpha, out_e.pose.alpha), (255, 0));
        assert!(out_e.pose.rect.width < out_s.pose.rect.width);
        let expected_in_alpha = if style == AnimationStyle::Zoom {
            255
        } else {
            0
        };
        assert_eq!((in_s.pose.alpha, in_e.pose.alpha), (expected_in_alpha, 255));
        assert!(in_s.pose.rect.width < in_e.pose.rect.width);
    }

    // 3. Normal move_style = Slide keeps native_scale = true on resizing existing tiles
    //    (matching placement invariants) and false on opening PopIn/Zoom tracks.
    let mut slide_ctrl = new_controller(MotionSection::DEFAULT);
    let s1 = open_window(&mut slide_ctrl, 21, 10_000_000);
    let t_open2 = 500_000_000;
    let s2 = open_window(&mut slide_ctrl, 22, t_open2);
    let (ss, _) = sample_start_and_end(&mut slide_ctrl, t_open2);
    assert!(
        ss.iter().find(|t| t.window == s1).unwrap().native_scale,
        "resizing existing sibling in Slide keeps native_scale=true"
    );
    assert!(
        !ss.iter().find(|t| t.window == s2).unwrap().native_scale,
        "opening PopIn tile keeps native_scale=false"
    );

    for close_style in [
        AnimationStyle::Fade,
        AnimationStyle::Zoom,
        AnimationStyle::Slide,
        AnimationStyle::PopIn,
    ] {
        let mut cm = MotionSection::DEFAULT;
        cm.close_style = close_style;
        cm.close_ms = 120;
        let mut cctrl = new_controller(cm);
        let w = open_window(&mut cctrl, 30, 10_000_000);
        let _ = sample_start_and_end(&mut cctrl, 10_000_000);
        let t_cl = 7_000_000_000;
        cctrl
            .execute_command(ManagerCommand::CloseWindow { window: Some(w) }, t_cl)
            .expect("close window");
        assert!(cctrl.timeline().is_active());
        let (cs, ce) = sample_start_and_end(&mut cctrl, t_cl);
        assert_eq!(cs[0].pose.alpha, 255);
        assert_eq!(ce[0].pose.alpha, 0);
        match close_style {
            AnimationStyle::Fade => assert_eq!(cs[0].pose.rect, ce[0].pose.rect),
            AnimationStyle::Zoom | AnimationStyle::PopIn => {
                assert!(ce[0].pose.rect.width < cs[0].pose.rect.width);
            }
            AnimationStyle::Slide => {
                assert_ne!(cs[0].pose.rect, ce[0].pose.rect);
                assert_eq!(cs[0].pose.rect.width, ce[0].pose.rect.width);
            }
            AnimationStyle::None => unreachable!(),
        }
    }
}

#[test]
fn review_regressions_workspace_scratchpad_close_ms_retarget_and_rule_precedence() {
    // 1. Winning specific Tile rule preserves its effects even if a later broader Ignore rule matches.
    let cfg = MotionConfig::from_toml_str(
        r#"
        [[rules]]
        name = "specific-tile-no-anim"
        process_equals = "MyApp"
        title_contains = "Editor"
        action = "tile"
        no_anim = true
        backdrop = "mica"

        [[rules]]
        name = "broader-ignore"
        process_equals = "MyApp"
        action = "ignore"
        "#,
    )
    .expect("parse rules");
    let engine = RuleEngine::with_builtin_defaults(cfg.rules.clone()).expect("engine");
    let editor = WindowIdentity {
        process_name: "MyApp".into(),
        title: "Editor Window".into(),
        is_resizable: true,
        ..Default::default()
    };
    assert_eq!(
        engine.effects(&editor),
        RuleEffects {
            animation_style: None,
            no_anim: true,
            no_shadow: false,
            backdrop: Some(BackdropStyle::Mica),
            ..RuleEffects::default()
        }
    );

    // 2. Per-window animation_style overrides scratchpad_style = "none".
    let mut sp_ctrl = new_controller(MotionSection::DEFAULT);
    let _bg = open_window(&mut sp_ctrl, 1, 10_000_000);
    let sp = open_window(&mut sp_ctrl, 2, 500_000_000);
    sp_ctrl.set_window_motion_override(sp, Some(AnimationStyle::Fade), false);
    sp_ctrl
        .execute_command(ManagerCommand::MoveToScratchpad, 1_000_000_000)
        .expect("stash");
    let _ = sample_start_and_end(&mut sp_ctrl, 1_000_000_000);
    let t_rev = 7_000_000_000;
    sp_ctrl
        .execute_command(ManagerCommand::ToggleScratchpad { slot: None }, t_rev)
        .expect("override reveal");
    assert!(sp_ctrl.timeline().is_active());
    let (rs, re) = sample_start_and_end(&mut sp_ctrl, t_rev);
    let sp_s = rs.iter().find(|t| t.window == sp).expect("sp start");
    let sp_e = re.iter().find(|t| t.window == sp).expect("sp end");
    assert_eq!((sp_s.pose.alpha, sp_e.pose.alpha), (0, 255));
    assert_eq!(sp_s.pose.rect, sp_e.pose.rect);

    // 3. Per-window no_anim skips outgoing/incoming animation on workspace switch, AND
    //    per-window animation_style animates even when workspace_style = "none".
    let mut ws_motion = MotionSection::DEFAULT;
    ws_motion.workspace_style = AnimationStyle::Slide;
    let mut ws_ctrl = new_controller(ws_motion);
    let w_noanim = open_window(&mut ws_ctrl, 10, 10_000_000);
    let w_normal = open_window(&mut ws_ctrl, 11, 500_000_000);
    ws_ctrl.set_window_motion_override(w_noanim, None, true);
    let t_ws1 = 2_000_000_000;
    ws_ctrl
        .execute_command(
            ManagerCommand::SwitchWorkspace {
                monitor: Some(0),
                workspace: 2,
            },
            t_ws1,
        )
        .expect("ws switch");
    assert!(ws_ctrl.timeline().is_active());
    let (ws_s, _) = sample_start_and_end(&mut ws_ctrl, t_ws1);
    assert!(
        !ws_s.iter().any(|t| t.window == w_noanim),
        "departing no_anim window must not slide out"
    );
    assert!(ws_s.iter().any(|t| t.window == w_normal));

    // workspace_style = None still animates a window with an explicit animation_style override.
    ws_motion.workspace_style = AnimationStyle::None;
    ws_ctrl.set_motion(ws_motion);
    ws_ctrl.set_window_motion_override(w_normal, Some(AnimationStyle::Fade), false);
    let t_ws2 = 8_000_000_000;
    ws_ctrl
        .execute_command(
            ManagerCommand::SwitchWorkspace {
                monitor: Some(0),
                workspace: 1,
            },
            t_ws2,
        )
        .expect("ws switch back with per-window Fade");
    assert!(ws_ctrl.timeline().is_active());
    let (ws2_s, ws2_e) = sample_start_and_end(&mut ws_ctrl, t_ws2);
    let f_s = ws2_s
        .iter()
        .find(|t| t.window == w_normal)
        .expect("fade start");
    let f_e = ws2_e
        .iter()
        .find(|t| t.window == w_normal)
        .expect("fade end");
    assert_eq!((f_s.pose.alpha, f_e.pose.alpha), (0, 255));
    let n_s = ws2_s
        .iter()
        .find(|t| t.window == w_noanim)
        .expect("snap start");
    let n_e = ws2_e
        .iter()
        .find(|t| t.window == w_noanim)
        .expect("snap end");
    assert_eq!(n_s.pose, n_e.pose);

    // 4. close_ms = 1000 governs the closing track independently from sibling reflow_or_swap_ms = 180.
    let mut cm = MotionSection::DEFAULT;
    cm.close_style = AnimationStyle::Fade;
    cm.close_ms = 1000;
    cm.reflow_or_swap_ms = 180;
    let mut close_ctrl = new_controller(cm);
    let sib = open_window(&mut close_ctrl, 20, 10_000_000);
    let doomed = open_window(&mut close_ctrl, 21, 500_000_000);
    let _ = sample_start_and_end(&mut close_ctrl, 500_000_000);
    let t_cl = 7_000_000_000;
    close_ctrl
        .execute_command(
            ManagerCommand::CloseWindow {
                window: Some(doomed),
            },
            t_cl,
        )
        .expect("close with sibling reflow");
    let mut mid = Vec::new();
    close_ctrl
        .timeline_mut()
        .evaluate_frame(t_cl + 300_000_000, &mut mid);
    // At 300ms: sibling already reached its full reflow width (180ms), while closing window is still fading (1000ms).
    let sib_mid = mid
        .iter()
        .find(|t| t.window == sib)
        .expect("sibling at 300ms");
    let doomed_mid = mid
        .iter()
        .find(|t| t.window == doomed)
        .expect("closing at 300ms");
    assert!(sib_mid.pose.rect.width >= 1890);
    assert!(
        doomed_mid.pose.alpha > 0 && doomed_mid.pose.alpha < 255,
        "closing track should still be mid-fade at 300ms of 1000ms: alpha={}",
        doomed_mid.pose.alpha
    );
    assert!(close_ctrl.timeline().is_active());
    let mut done = Vec::new();
    close_ctrl
        .timeline_mut()
        .evaluate_frame(t_cl + 1_100_000_000, &mut done);
    assert!(!close_ctrl.timeline().is_active());

    // 5. Mid-flight move_style = "none" cancels an in-flight opening animation cleanly,
    //    AND mixed retarget (open B while A is still opening) snaps A instantly to its new tile.
    let mut mm = MotionSection::DEFAULT;
    mm.open_style = AnimationStyle::PopIn;
    mm.move_style = AnimationStyle::None;
    let mut mix_ctrl = new_controller(mm);
    let a = open_window(&mut mix_ctrl, 30, 10_000_000);
    // Open B while A's opening animation is still running (at +40ms): A must snap instantly while B pops in.
    let t_open_b = 50_000_000;
    let b = open_window(&mut mix_ctrl, 31, t_open_b);
    assert!(mix_ctrl.timeline().is_active());
    let mut frame0 = Vec::new();
    mix_ctrl
        .timeline_mut()
        .evaluate_frame(t_open_b, &mut frame0);
    let a0 = frame0.iter().find(|t| t.window == a).expect("a at frame 0");
    let b0 = frame0.iter().find(|t| t.window == b).expect("b at frame 0");
    let mut frame_end = Vec::new();
    mix_ctrl
        .timeline_mut()
        .evaluate_frame(t_open_b + 5_000_000_000, &mut frame_end);
    let a_end = frame_end.iter().find(|t| t.window == a).expect("a at end");
    assert_eq!(
        a0.pose, a_end.pose,
        "move_style=none must snap A immediately during mixed retarget"
    );
    assert_eq!(b0.pose.alpha, 0, "B must still pop-in");

    // Open C then immediately swap left while C's opening animation is active: preview must cancel!
    let _c = open_window(&mut mix_ctrl, 32, 6_000_000_000);
    assert!(mix_ctrl.timeline().is_active());
    mix_ctrl
        .execute_command(
            ManagerCommand::MoveDirection {
                direction: Direction::Left,
            },
            6_040_000_000,
        )
        .expect("instant swap during open");
    assert!(
        !mix_ctrl.timeline().is_active(),
        "move_style=none must cancel any in-flight preview when all new tracks are instant"
    );
}

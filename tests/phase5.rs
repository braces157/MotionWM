use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use motionwm::commands::{ManagerCommand, MonitorAction, MonitorTarget};
use motionwm::compat_ws::{CompatCommand, parse_compat_command};
use motionwm::config::{MotionConfig, MotionSection};
use motionwm::controller::Controller;
use motionwm::input::{Grab, HotkeyRouter, InputAction, KeyEvent, vk};
use motionwm::layout::{Direction, MonitorSpec, Rect, WindowId};
use motionwm::model::{ColumnChange, HandleFingerprint, LayoutMode, WorkspaceModel};
use motionwm::recovery::RecoveryJournal;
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
        hwnd: (0x5000 + id) as isize,
        pid: 8200 + id,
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
    if !matches!(key, vk::WHEEL_UP..=vk::WHEEL_RIGHT) {
        let _ = router.on_key(KeyEvent {
            vk: key,
            is_key_down: false,
        });
    }
    for &m in mods.iter().rev() {
        let _ = router.on_key(KeyEvent {
            vk: m,
            is_key_down: false,
        });
    }
    act
}

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "motionwm-phase5-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, contents).expect("write file");
}

#[test]
fn phase5_mouse_buttons_and_non_win_wheel_bindings_route_cleanly() {
    let toml = r#"
[layout]
style = "niri"

[bindings]
"Win+MouseMiddle" = "close"
"Win+MouseBack" = "focus --recent-workspace"
"Win+MouseForward" = "toggle-overview"
"Alt+WheelUp" = "focus --prev-workspace"
"Alt+WheelDown" = "focus --next-workspace"
"Ctrl+Alt+WheelScrollUp" = "focus --prev-monitor"
"Ctrl+Alt+WheelScrollDown" = "focus --next-monitor"
"Ctrl+Shift+Alt+WheelUp" = "move --prev-workspace"
"Ctrl+Win+WheelUp" = "focus --direction left"
"Win+Alt+WheelDown" = "swap --direction right"
"Win+MouseLeft" = "unbind"
"Win+Shift+MouseRight" = "toggle-floating"
"#;
    let cfg = MotionConfig::from_toml_str(toml).expect("valid mouse/wheel config");
    let mut router = HotkeyRouter::default();
    router.configure(&cfg).expect("configure router");

    // Zero mouse hook demand when no modifiers are held.
    assert!(!router.binds_mouse_for(0));
    // Active for Win (1), Alt (4), Ctrl+Alt (12), Ctrl+Win (9), Win+Alt (5), Win+Shift (3).
    assert!(router.binds_mouse_for(1));
    assert!(router.binds_mouse_for(4));
    assert!(router.binds_mouse_for(12));
    assert!(router.binds_mouse_for(9));
    assert!(router.binds_mouse_for(5));
    assert!(router.binds_mouse_for(3));
    // Inactive for plain Shift (2) or plain Ctrl (8).
    assert!(!router.binds_mouse_for(2));
    assert!(!router.binds_mouse_for(8));

    // Middle, Back (XButton1), Forward (XButton2) with Win.
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::MBUTTON),
        InputAction::Command(ManagerCommand::CloseWindow { window: None })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::XBUTTON1),
        InputAction::Command(ManagerCommand::RecentWorkspace)
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::XBUTTON2),
        InputAction::ToggleOverview
    );

    // Non-Win wheel bindings (Issue #50 & #74 presets).
    assert_eq!(
        press_chord(&mut router, &[vk::LALT], vk::WHEEL_UP),
        InputAction::Command(ManagerCommand::StepWorkspace {
            monitor: None,
            forward: false,
            takes_window: false,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LCTRL, vk::LALT], vk::WHEEL_DOWN),
        InputAction::Command(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Step { forward: true },
            action: MonitorAction::Focus,
        })
    );
    // A second StepWorkspace wheel chord fires cleanly once past the 150 ms anti-overshoot pause.
    let mut step_router = HotkeyRouter::default();
    step_router.configure(&cfg).expect("configure step router");
    assert_eq!(
        press_chord(
            &mut step_router,
            &[vk::LCTRL, vk::LSHIFT, vk::LALT],
            vk::WHEEL_UP
        ),
        InputAction::Command(ManagerCommand::StepWorkspace {
            monitor: None,
            forward: false,
            takes_window: true,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LCTRL, vk::LWIN], vk::WHEEL_UP),
        InputAction::Command(ManagerCommand::FocusDirection {
            direction: Direction::Left
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN, vk::LALT], vk::WHEEL_DOWN),
        InputAction::Command(ManagerCommand::SwapDirection {
            direction: Direction::Right
        })
    );

    // Win+MouseLeft was explicitly unbound -> does not grab; Win+MouseRight still grabs!
    router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    assert!(!router.would_grab_button(vk::LBUTTON));
    assert!(router.would_grab_button(vk::RBUTTON));
    let sample_grab = Grab {
        window: 0x1234,
        at: (100, 100),
        resizes: false,
    };
    router.aim_at(Some(sample_grab));
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::LBUTTON,
            is_key_down: true
        }),
        InputAction::PassThrough
    );
    let resize_grab = Grab {
        window: 0x1234,
        at: (100, 100),
        resizes: true,
    };
    router.aim_at(Some(resize_grab));
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::RBUTTON,
            is_key_down: true
        }),
        InputAction::Grab(resize_grab)
    );
    assert!(router.owns_a_button());
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::RBUTTON,
            is_key_down: false
        }),
        InputAction::LetGo
    );
    router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });

    // Consumed middle-click holds ownership until release, then releases cleanly.
    router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    assert!(router.has_configured_button_binding(vk::MBUTTON));
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::MBUTTON,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::CloseWindow { window: None })
    );
    assert!(router.owns_a_button());
    assert!(router.owns_button(vk::MBUTTON));
    assert_eq!(
        router.on_key(KeyEvent {
            vk: vk::MBUTTON,
            is_key_down: false
        }),
        InputAction::Consume
    );
    assert!(!router.owns_a_button());
    router.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });

    // Mouse button bound to a resize command stays owned until release and emits Release.
    let resize_mouse_cfg = MotionConfig::from_toml_str(
        r#"
[bindings]
"Win+MouseMiddle" = "resize --width step"
"#,
    )
    .expect("valid mouse resize config");
    let mut resize_mouse = HotkeyRouter::default();
    resize_mouse.configure(&resize_mouse_cfg).unwrap();
    resize_mouse.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    assert_eq!(
        resize_mouse.on_key(KeyEvent {
            vk: vk::MBUTTON,
            is_key_down: true,
        }),
        InputAction::Command(motionwm::commands::ManagerCommand::ResizeStep {
            axis: motionwm::layout::ResizeAxis::Width,
            grow: true,
        })
    );
    assert!(resize_mouse.owns_button(vk::MBUTTON));
    assert!(resize_mouse.owns_a_button());
    assert_eq!(
        resize_mouse.on_key(KeyEvent {
            vk: vk::MBUTTON,
            is_key_down: false,
        }),
        InputAction::Release
    );
    assert!(!resize_mouse.owns_a_button());
    resize_mouse.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });

    // Modal mouse bindings only activate while inside the custom mode.
    let modal_toml = r#"
[bindings]
"Win+Alt+M" = "mode nav"

[modes.nav]
"WheelUp" = "focus --direction left"
"MouseBack" = "focus --recent-workspace"
"Escape" = "mode default"
"#;
    let modal_cfg = MotionConfig::from_toml_str(modal_toml).expect("valid modal mouse config");
    // Enter mode via route_input so FinishMode(ModeChange) is produced and applied.
    let mut modal_router = HotkeyRouter::default();
    modal_router.configure(&modal_cfg).unwrap();
    assert!(!modal_router.binds_mouse_for(0));
    modal_router.route_input(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    modal_router.route_input(KeyEvent {
        vk: vk::LALT,
        is_key_down: true,
    });
    let (decision, _) = modal_router.route_input(KeyEvent {
        vk: vk::KEY_M,
        is_key_down: true,
    });
    assert_eq!(decision.action, InputAction::Consume);
    assert_eq!(modal_router.mode_name(), Some("nav"));
    modal_router.route_input(KeyEvent {
        vk: vk::KEY_M,
        is_key_down: false,
    });
    modal_router.route_input(KeyEvent {
        vk: vk::LALT,
        is_key_down: false,
    });
    modal_router.route_input(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });
    assert!(modal_router.binds_mouse_for(0));
    assert_eq!(
        modal_router.on_key(KeyEvent {
            vk: vk::WHEEL_UP,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::FocusDirection {
            direction: Direction::Left
        })
    );
    assert_eq!(
        modal_router.on_key(KeyEvent {
            vk: vk::XBUTTON1,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::RecentWorkspace)
    );
    modal_router.forget_buttons();
    assert!(!modal_router.owns_a_button());
}

#[test]
fn phase5_issue50_and_issue74_key_tokens_and_commands_work_end_to_end() {
    // Issue #74: Grave / Tilde for Overview + column --maximize alias + monitor commands.
    assert_eq!(
        parse_compat_command(&["column", "--maximize"]),
        Some(CompatCommand::Direct(ManagerCommand::Column(
            ColumnChange::Fill
        )))
    );
    assert_eq!(
        parse_compat_command(&["swap-master"]),
        Some(CompatCommand::Direct(ManagerCommand::SwapMaster))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--monitor", "1"]),
        Some(CompatCommand::Direct(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Index(1),
            action: MonitorAction::Focus,
        }))
    );
    assert_eq!(
        parse_compat_command(&["move", "--monitor-direction", "right"]),
        Some(CompatCommand::Direct(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Direction(Direction::Right),
            action: MonitorAction::MoveAndFollow,
        }))
    );
    assert_eq!(
        parse_compat_command(&["send", "--prev-monitor"]),
        Some(CompatCommand::Direct(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Step { forward: false },
            action: MonitorAction::Send,
        }))
    );

    // Verify full Issues #50 & #74 custom binding set compiles and routes.
    let toml = r#"
[layout]
style = "niri"

[bindings]
"Win+Grave" = "toggle-overview"
"Win+Tab" = "toggle-overview"
"Ctrl+Alt+Left" = "focus --prev-workspace"
"Ctrl+Alt+Right" = "focus --next-workspace"
"Ctrl+Alt+Numpad1" = "focus --workspace 1"
"Ctrl+Alt+Numpad9" = "focus --workspace 9"
"Win+Shift+Left" = "move --monitor-direction left"
"Win+Shift+Right" = "move --monitor-direction right"
"Win+Left" = "focus --monitor-direction left"
"Win+Right" = "focus --monitor-direction right"
"Win+Up" = "column --maximize"
"Ctrl+Shift+Delete" = "close"
"Win+-" = "resize --width -step"
"Win+=" = "resize --width step"
"#;
    let cfg = MotionConfig::from_toml_str(toml).expect("valid #50/#74 preset");
    let mut router = HotkeyRouter::default();
    router.configure(&cfg).expect("configure");

    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::OEM_3),
        InputAction::ToggleOverview
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LCTRL, vk::LALT], vk::NUMPAD0 + 1),
        InputAction::Command(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 1,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LCTRL, vk::LALT], vk::NUMPAD9),
        InputAction::Command(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 9,
        })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LCTRL, vk::LSHIFT], vk::DELETE),
        InputAction::Command(ManagerCommand::CloseWindow { window: None })
    );
    assert_eq!(
        press_chord(&mut router, &[vk::LWIN], vk::UP),
        InputAction::Command(ManagerCommand::Column(ColumnChange::Fill))
    );

    // Default shortcuts: Alt+Comma/Period (focus prev/next monitor), Alt+Shift+Comma/Period
    // (move prev/next monitor), and Win+Alt+Enter (swap-master).
    let mut default_router = HotkeyRouter::default();
    assert_eq!(
        press_chord(&mut default_router, &[vk::LALT], vk::OEM_COMMA),
        InputAction::Command(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Step { forward: false },
            action: MonitorAction::Focus,
        })
    );
    assert_eq!(
        press_chord(&mut default_router, &[vk::LALT], vk::OEM_PERIOD),
        InputAction::Command(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Step { forward: true },
            action: MonitorAction::Focus,
        })
    );
    assert_eq!(
        press_chord(&mut default_router, &[vk::LALT, vk::LSHIFT], vk::OEM_PERIOD),
        InputAction::Command(ManagerCommand::TargetMonitor {
            target: MonitorTarget::Step { forward: true },
            action: MonitorAction::MoveAndFollow,
        })
    );
    assert_eq!(
        press_chord(&mut default_router, &[vk::LWIN, vk::LALT], vk::RETURN),
        InputAction::Command(ManagerCommand::SwapMaster)
    );

    // End-to-end 3-monitor Controller test: direct monitor focus, move-and-follow (skipping Niri
    // intermediate columns!), send without follow, and swap-master.
    let model = WorkspaceModel::new(
        vec![
            monitor("left", -1920, 1920, 1080),
            monitor("center", 0, 1920, 1080),
            monitor("right", 1920, 1920, 1080),
        ],
        1,
    )
    .expect("3-monitor model");
    let mut ctrl = Controller::new(model, MockBackend::default(), RecoveryJournal::in_memory());
    ctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    // Put center monitor in Niri scrolling mode with 3 columns, and switch right monitor to ws 2.
    ctrl.execute_command(
        ManagerCommand::SetLayoutMode {
            monitor: 1,
            workspace: 1,
            mode: LayoutMode::Scrolling,
        },
        10_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(2),
            workspace: 2,
        },
        20_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: 1,
        },
        30_000_000,
    )
    .unwrap();
    for id in 1..=3 {
        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(fp(id)),
                monitor: Some(1),
                workspace: Some(1),
                floating: None,
            },
            30_000_000 + u64::from(id) * 10_000_000,
        )
        .unwrap();
    }
    // Focus window 1 (leftmost column of 3 on center monitor) and jump directly to right monitor!
    ctrl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        70_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::TargetMonitor {
            target: MonitorTarget::Direction(Direction::Right),
            action: MonitorAction::MoveAndFollow,
        },
        80_000_000,
    )
    .unwrap();
    let w1 = ctrl.model().window(WindowId(1)).unwrap();
    assert_eq!(w1.monitor, 2, "must jump directly to right monitor");
    assert_eq!(w1.workspace, 2, "must land on right monitor's active ws 2");
    assert_eq!(ctrl.model().focused_monitor(), 2);
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(1)));

    // Send window 1 to left monitor (index 0) WITHOUT following focus.
    ctrl.execute_command(
        ManagerCommand::TargetMonitor {
            target: MonitorTarget::Index(0),
            action: MonitorAction::Send,
        },
        90_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().window(WindowId(1)).unwrap().monitor, 0);
    assert_eq!(
        ctrl.model().focused_monitor(),
        2,
        "send must not pull focus away from monitor 2"
    );

    // Focus previous monitor wraps 2 -> 1 (center).
    ctrl.execute_command(
        ManagerCommand::TargetMonitor {
            target: MonitorTarget::Step { forward: false },
            action: MonitorAction::Focus,
        },
        100_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().focused_monitor(), 1);

    // SwapMaster on center monitor (has windows 2 and 3): focus 3 and promote to master slot 0.
    ctrl.execute_command(
        ManagerCommand::SetLayoutMode {
            monitor: 1,
            workspace: 1,
            mode: LayoutMode::VerticalStack,
        },
        110_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(3),
        },
        120_000_000,
    )
    .unwrap();
    let rect_before_master = |c: &Controller<MockBackend>, id: WindowId| {
        let mut v = Vec::new();
        c.model().collect_visible_placements(&mut v);
        v.into_iter().find(|p| p.window == id).unwrap().rect
    };
    let slot0_rect = rect_before_master(&ctrl, WindowId(2));
    ctrl.execute_command(ManagerCommand::SwapMaster, 130_000_000)
        .unwrap();
    assert_eq!(rect_before_master(&ctrl, WindowId(3)), slot0_rect);
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(3)));
    // Calling SwapMaster again while already in master swaps cleanly back with slot 1.
    ctrl.execute_command(ManagerCommand::SwapMaster, 140_000_000)
        .unwrap();
    assert_eq!(rect_before_master(&ctrl, WindowId(2)), slot0_rect);
}

#[test]
fn phase5_modular_config_imports_merge_cycle_depth_and_cli_check_config() {
    let dir = temp_dir("imports");
    write(
        &dir.join("theme.toml"),
        r##"
[appearance]
focused_border_hex = "#112233"
shadows_enabled = true

[layout]
column_widths = [33.33, 50]
"##,
    );
    write(
        &dir.join("rules/01-browsers.toml"),
        r#"
[[rules]]
name = "rule-a"
process_equals = "Firefox"
action = "tile"
"#,
    );
    write(
        &dir.join("rules/02-tools.toml"),
        r#"
[[rules]]
name = "rule-b"
process_equals = "Taskmgr"
action = "float"
"#,
    );
    write(
        &dir.join("binds.toml"),
        r#"
[bindings]
"Win+MouseMiddle" = "close"
"Win+Grave" = "toggle-overview"
"#,
    );
    write(
        &dir.join("local.toml"),
        r##"
[appearance]
focused_border_hex = "#445566"

[bindings]
"Alt+WheelUp" = "focus --prev-workspace"
"##,
    );
    let root = dir.join("config.toml");
    write(
        &root,
        r##"
imports = ["theme.toml", "rules/*.toml", "binds.toml", "empty/*.toml"]
optional_imports = ["does-not-exist.toml", "local.toml"]

[appearance]
focused_border_hex = "#8fc4ff"

[layout]
column_widths = [50, 100]

[bindings]
"Win+Grave" = "jump-window"

[[rules]]
name = "rule-root"
process_equals = "Notepad"
action = "float"
"##,
    );

    let report = MotionConfig::check_file(&root).expect("modular config check succeeds");
    // Root wins on deep-merged table keys.
    assert_eq!(report.config.appearance.focused_border_hex, "#8fc4ff");
    // Imported non-overridden keys survive deep merge.
    assert!(report.config.appearance.shadows_enabled);
    // Scalar arrays are replaced by root.
    assert_eq!(report.config.layout.column_widths.len(), 2);
    // Bindings deep-merged across binds.toml + local.toml + root.
    assert_eq!(report.binding_count, 3);
    assert_eq!(report.mouse_binding_count, 2);
    assert_eq!(
        report.config.bindings.get("Win+Grave").map(String::as_str),
        Some("jump-window")
    );
    // [[rules]] concatenated in deterministic lexicographical import order, then root.
    let rule_names: Vec<&str> = report
        .config
        .rules
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(rule_names, vec!["rule-a", "rule-b", "rule-root"]);
    // 5 imported files loaded (theme, 01-browsers, 02-tools, binds, local); missing optional skipped.
    assert_eq!(report.imported_files.len(), 5);
    // Empty glob in required `imports` emitted a warning without failing.
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].contains("empty/*.toml"));

    // Real CLI subprocess checks: `check-config --path`, `check-config <file>`, `config-check <file>`.
    let bin = env!("CARGO_BIN_EXE_motionwm");
    for args in [
        vec!["check-config", "--path", root.to_str().unwrap()],
        vec!["check-config", root.to_str().unwrap()],
        vec!["config-check", root.to_str().unwrap()],
    ] {
        let out = Command::new(bin).args(&args).output().expect("run cli");
        assert!(
            out.status.success(),
            "args={args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stdout.contains("Config valid:"));
        assert!(stdout.contains("bindings=3 (mouse/wheel=2)"));
        assert!(stdout.contains("imports=5"));
        assert!(stderr.contains("warning:"));
    }

    // Self-skipping wildcard `imports = ["*.toml"]` in root directory does not cycle,
    // and validating a temp copy with `--root` preserves self-skipping without duplicating [[workspaces]].
    let glob_dir = temp_dir("self-glob");
    write(
        &glob_dir.join("extra.toml"),
        "[gaps]\ninner_logical_px = 16\n\n[[workspaces]]\nworkspace = 2\nname = \"work\"\n",
    );
    let glob_root = glob_dir.join("config.toml");
    let glob_text = "imports = [\"*.toml\"]\n";
    write(&glob_root, glob_text);
    let glob_report = MotionConfig::check_file(&glob_root).expect("self-skipping glob works");
    assert_eq!(glob_report.config.gaps.inner_logical_px, 16);
    assert_eq!(glob_report.imported_files.len(), 1);
    let glob_tmp = glob_dir.join("config.toml.deadbeef.tmp");
    write(&glob_tmp, glob_text);
    let tmp_report =
        MotionConfig::check_file_with_root(&glob_tmp, &glob_root).expect("temp check with root");
    assert_eq!(tmp_report.imported_files.len(), 1);
    assert_eq!(tmp_report.config.workspaces.len(), 1);
    let tmp_cli = Command::new(bin)
        .args([
            "check-config",
            "--root",
            glob_root.to_str().unwrap(),
            glob_tmp.to_str().unwrap(),
        ])
        .output()
        .expect("run check-config --root");
    assert!(
        tmp_cli.status.success(),
        "check-config --root failed: {}",
        String::from_utf8_lossy(&tmp_cli.stderr)
    );

    // Imported [app] and [updates] sections are rejected because MotionWMTray reads only root config.toml.
    let tray_dir = temp_dir("root-only-sections");
    write(
        &tray_dir.join("app.toml"),
        "[app]\nalways_run_as_admin = true\n",
    );
    write(
        &tray_dir.join("root_app.toml"),
        "imports = [\"app.toml\"]\n",
    );
    let app_err = MotionConfig::check_file(&tray_dir.join("root_app.toml"))
        .unwrap_err()
        .to_string();
    assert!(
        app_err.contains("[app]"),
        "expected [app] error, got: {app_err}"
    );
    write(
        &tray_dir.join("updates.toml"),
        "updates.auto_install = false\n",
    );
    write(
        &tray_dir.join("root_updates.toml"),
        "imports = [\"updates.toml\"]\n",
    );
    let upd_err = MotionConfig::check_file(&tray_dir.join("root_updates.toml"))
        .unwrap_err()
        .to_string();
    assert!(
        upd_err.contains("[updates]"),
        "expected [updates] error, got: {upd_err}"
    );
    let _ = fs::remove_dir_all(&tray_dir);

    // Cycle detection (a -> b -> a).
    let cyc_dir = temp_dir("cycle");
    write(&cyc_dir.join("a.toml"), "imports = [\"b.toml\"]\n");
    write(&cyc_dir.join("b.toml"), "imports = [\"a.toml\"]\n");
    let err = MotionConfig::check_file(&cyc_dir.join("a.toml"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("cycle"), "expected cycle error, got: {err}");

    // CLI exits non-zero on cycle error.
    let bad_out = Command::new(bin)
        .args(["check-config", cyc_dir.join("a.toml").to_str().unwrap()])
        .output()
        .expect("run bad cli");
    assert!(!bad_out.status.success());
    assert!(String::from_utf8_lossy(&bad_out.stderr).contains("cycle"));

    // Max nesting depth (> 8) rejected cleanly.
    let depth_dir = temp_dir("depth");
    for i in 0..=9 {
        let content = if i < 9 {
            format!("imports = [\"f{}.toml\"]\n", i + 1)
        } else {
            "[gaps]\ninner_logical_px = 8\n".to_owned()
        };
        write(&depth_dir.join(format!("f{i}.toml")), &content);
    }
    let depth_err = MotionConfig::check_file(&depth_dir.join("f0.toml"))
        .unwrap_err()
        .to_string();
    assert!(
        depth_err.contains("depth"),
        "expected depth error, got: {depth_err}"
    );

    // Missing literal import errors cleanly.
    let miss_dir = temp_dir("missing");
    write(&miss_dir.join("config.toml"), "imports = [\"nope.toml\"]\n");
    assert!(MotionConfig::check_file(&miss_dir.join("config.toml")).is_err());

    // String-only parsing rejects imports without a file path.
    assert!(MotionConfig::from_toml_str("imports = [\"theme.toml\"]\n").is_err());

    // Cleanup temp dirs.
    for d in [dir, glob_dir, cyc_dir, depth_dir, miss_dir] {
        let _ = fs::remove_dir_all(d);
    }
}

#[test]
fn phase5_issue66_and_niri_hyprland_parity_commands_work_end_to_end() {
    // 1. Parser & default shortcut routing for all 6 new commands.
    assert_eq!(
        parse_compat_command(&["send", "--next-workspace"]),
        Some(CompatCommand::Direct(ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: true,
        }))
    );
    assert_eq!(
        parse_compat_command(&["send", "--prev-workspace"]),
        Some(CompatCommand::Direct(ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: false,
        }))
    );
    assert_eq!(
        parse_compat_command(&["column", "--expand"]),
        Some(CompatCommand::Direct(ManagerCommand::Column(
            ColumnChange::Expand
        )))
    );
    assert_eq!(
        parse_compat_command(&["column", "--first"]),
        Some(CompatCommand::Direct(ManagerCommand::Column(
            ColumnChange::FocusFirst
        )))
    );
    assert_eq!(
        parse_compat_command(&["column", "--last"]),
        Some(CompatCommand::Direct(ManagerCommand::Column(
            ColumnChange::FocusLast
        )))
    );
    assert_eq!(
        parse_compat_command(&["column", "--move-first"]),
        Some(CompatCommand::Direct(ManagerCommand::Column(
            ColumnChange::MoveFirst
        )))
    );
    assert_eq!(
        parse_compat_command(&["column", "--move-last"]),
        Some(CompatCommand::Direct(ManagerCommand::Column(
            ColumnChange::MoveLast
        )))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--next"]),
        Some(CompatCommand::Direct(ManagerCommand::CycleFocus {
            reverse: false,
        }))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--prev"]),
        Some(CompatCommand::Direct(ManagerCommand::CycleFocus {
            reverse: true,
        }))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--previous"]),
        Some(CompatCommand::Direct(ManagerCommand::CycleFocus {
            reverse: true,
        }))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--recent-window"]),
        Some(CompatCommand::Direct(ManagerCommand::FocusRecentWindow))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--last-window"]),
        Some(CompatCommand::Direct(ManagerCommand::FocusRecentWindow))
    );
    assert_eq!(
        parse_compat_command(&["center-window"]),
        Some(CompatCommand::Direct(ManagerCommand::CenterFloating))
    );
    assert_eq!(
        parse_compat_command(&["center-floating"]),
        Some(CompatCommand::Direct(ManagerCommand::CenterFloating))
    );

    // Default Win+Alt+PageDown / Win+Alt+PageUp bindings route to SendStepWorkspace.
    let mut default_router = HotkeyRouter::default();
    assert_eq!(
        press_chord(&mut default_router, &[vk::LWIN, vk::LALT], vk::PAGE_DOWN),
        InputAction::Command(ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: true,
        })
    );
    assert_eq!(
        press_chord(&mut default_router, &[vk::LWIN, vk::LALT], vk::PAGE_UP),
        InputAction::Command(ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: false,
        })
    );

    // Custom config binding all 6 commands parses cleanly.
    let cfg = MotionConfig::from_toml_str(
        r#"
[layout]
style = "niri"

[bindings]
"Win+Alt+E" = "column --expand"
"Win+Home" = "column --first"
"Win+End" = "column --last"
"Win+Shift+Home" = "column --move-first"
"Win+Shift+End" = "column --move-last"
"Alt+N" = "focus --next"
"Alt+Shift+N" = "focus --prev"
"Alt+Grave" = "focus --recent-window"
"Win+Alt+C" = "center-window"
"Win+Alt+WheelDown" = "send --next-workspace"
"Win+Alt+WheelUp" = "send --prev-workspace"
"#,
    )
    .expect("valid parity bindings config");
    let mut custom_router = HotkeyRouter::default();
    custom_router.configure(&cfg).expect("configure");
    assert_eq!(
        press_chord(&mut custom_router, &[vk::LWIN], vk::HOME),
        InputAction::Command(ManagerCommand::Column(ColumnChange::FocusFirst))
    );
    assert_eq!(
        press_chord(&mut custom_router, &[vk::LWIN, vk::LALT], vk::WHEEL_DOWN),
        InputAction::Command(ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: true,
        })
    );

    // 2. Issue #66: send --next-workspace / send --prev-workspace (moves window without following).
    let mut model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080)], 0).unwrap();
    model
        .set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
        .unwrap();
    let mut ctrl = Controller::new(model, MockBackend::default(), RecoveryJournal::in_memory());
    ctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for (i, w) in [WindowId(1), WindowId(2), WindowId(3)]
        .into_iter()
        .enumerate()
    {
        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: w,
                handle: Some(fp(i as u32 + 1)),
                monitor: Some(0),
                workspace: Some(1),
                floating: None,
            },
            (i as u64 + 1) * 10_000_000,
        )
        .unwrap();
    }
    assert_eq!(ctrl.model().active_workspace(0), Some(1));
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(3)));

    // Send win-3 to next workspace (2) without leaving workspace 1.
    ctrl.execute_command(
        ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: true,
        },
        100_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().active_workspace(0), Some(1));
    assert_eq!(ctrl.model().window(WindowId(3)).unwrap().workspace, 2);
    assert_ne!(ctrl.model().focused_window(), Some(WindowId(3)));

    // Send win-2 backward from workspace 1 -> wraps to last workspace (4) in Hyprland mode.
    let focused_before = ctrl.model().focused_window().unwrap();
    ctrl.execute_command(
        ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: false,
        },
        110_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().active_workspace(0), Some(1));
    assert_eq!(ctrl.model().window(focused_before).unwrap().workspace, 4);

    // Move them back to workspace 1 for scrolling/focus tests.
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        120_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: false,
        },
        130_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().active_workspace(0), Some(2));
    assert_eq!(ctrl.model().window(WindowId(3)).unwrap().workspace, 1);
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 4,
        },
        140_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: true,
        },
        150_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().active_workspace(0), Some(4));
    assert_eq!(ctrl.model().window(focused_before).unwrap().workspace, 1);
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        },
        160_000_000,
    )
    .unwrap();

    // 3. column --first / --last / --move-first / --move-last on scrolling strip.
    // Workspace 1 has 3 columns on usable width 1900 (1920 - 2*10 outer gap), inner gap 10.
    ctrl.execute_command(
        ManagerCommand::Column(ColumnChange::FocusFirst),
        200_000_000,
    )
    .unwrap();
    let first_win = ctrl.model().focused_window().unwrap();
    ctrl.execute_command(ManagerCommand::Column(ColumnChange::FocusLast), 210_000_000)
        .unwrap();
    let last_win = ctrl.model().focused_window().unwrap();
    assert_ne!(first_win, last_win);

    // Move last column to first -> first column is now last_win!
    ctrl.execute_command(ManagerCommand::Column(ColumnChange::MoveFirst), 220_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(last_win));
    ctrl.execute_command(ManagerCommand::Column(ColumnChange::FocusLast), 230_000_000)
        .unwrap();
    let new_last = ctrl.model().focused_window().unwrap();
    assert_ne!(new_last, last_win);
    ctrl.execute_command(
        ManagerCommand::Column(ColumnChange::FocusFirst),
        240_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(last_win));

    // Move first column back to last -> last column is last_win again!
    ctrl.execute_command(ManagerCommand::Column(ColumnChange::MoveLast), 250_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(last_win));
    ctrl.execute_command(
        ManagerCommand::Column(ColumnChange::FocusFirst),
        260_000_000,
    )
    .unwrap();
    assert_ne!(ctrl.model().focused_window(), Some(last_win));
    ctrl.execute_command(ManagerCommand::Column(ColumnChange::FocusLast), 270_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(last_win));

    // 4. column --expand: pixel-exact fill without pushing visible neighbor off-screen.
    // Set two 30% columns on a clean scrolling workspace (workspace 3) and expand the 2nd.
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 3,
        },
        300_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::SetLayoutMode {
            monitor: 0,
            workspace: 3,
            mode: LayoutMode::Scrolling,
        },
        305_000_000,
    )
    .unwrap();
    for (i, w) in [WindowId(10), WindowId(11)].into_iter().enumerate() {
        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: w,
                handle: Some(fp(10 + i as u32)),
                monitor: Some(0),
                workspace: Some(3),
                floating: None,
            },
            310_000_000 + i as u64 * 10_000_000,
        )
        .unwrap();
        ctrl.execute_command(
            ManagerCommand::Column(ColumnChange::Width(30)),
            315_000_000 + i as u64 * 10_000_000,
        )
        .unwrap();
    }
    // Both win-10 and win-11 are 30% (~563px each) on usable width 1900px (gap 10px).
    // Expand win-11 -> win-10 stays fully visible at its width, win-11 fills the exact remainder!
    ctrl.execute_command(ManagerCommand::Column(ColumnChange::Expand), 340_000_000)
        .unwrap();
    let mut visible = Vec::new();
    ctrl.model().collect_visible_placements(&mut visible);
    let r10 = visible
        .iter()
        .find(|p| p.window == WindowId(10))
        .expect("win-10 still fully visible")
        .rect;
    let r11 = visible
        .iter()
        .find(|p| p.window == WindowId(11))
        .expect("win-11 expanded")
        .rect;
    assert_eq!(r10.x, 10);
    assert_eq!(r10.right() + 10, r11.x);
    assert_eq!(r10.width + 10 + r11.width, 1900);
    assert_eq!(r11.right(), 1910);

    // 4b. column --expand with center_focused_column = true keeps the visible neighbor unclipped!
    let mut centered_model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080)], 0).unwrap();
    let centered_cfg = MotionConfig::from_toml_str(
        "[layout]\nstyle = \"niri\"\ncenter_focused_column = true\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10\n",
    )
    .unwrap();
    centered_model.follow_config(None, &centered_cfg, false);
    let mut centered_ctrl = Controller::new(
        centered_model,
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    centered_ctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for (i, w) in [WindowId(40), WindowId(41)].into_iter().enumerate() {
        centered_ctrl
            .execute_command(
                ManagerCommand::OpenWindow {
                    window: w,
                    handle: Some(fp(40 + i as u32)),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                (i as u64 + 1) * 10_000_000,
            )
            .unwrap();
        centered_ctrl
            .execute_command(
                ManagerCommand::Column(ColumnChange::Width(30)),
                (i as u64 + 1) * 10_000_000 + 5_000_000,
            )
            .unwrap();
    }
    centered_ctrl
        .execute_command(ManagerCommand::Column(ColumnChange::Expand), 50_000_000)
        .unwrap();
    let mut cvis = Vec::new();
    centered_ctrl.model().collect_visible_placements(&mut cvis);
    let cr40 = cvis
        .iter()
        .find(|p| p.window == WindowId(40))
        .expect("win-40 must remain fully visible under center_focused_column=true")
        .rect;
    let cr41 = cvis
        .iter()
        .find(|p| p.window == WindowId(41))
        .expect("win-41 expanded")
        .rect;
    assert_eq!(cr40.x, 10, "left neighbor must not be clipped");
    assert_eq!(cr40.right() + 10, cr41.x);
    assert_eq!(cr40.width + 10 + cr41.width, 1900);
    assert_eq!(cr41.right(), 1910);

    // 4c. column --expand preserves visible right-hand siblings when scrolled ([400,200,200,400] on 1000px)
    // and never shrinks a column constrained by a neighbor's minimum size ([33%,33%,34%] + 500px min).
    let zero_gap = MonitorSpec {
        id: "z".into(),
        monitor_rect: Rect::new(0, 0, 1000, 800),
        work_rect: Rect::new(0, 0, 1000, 800),
        dpi: 96,
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };
    let mut zmodel = WorkspaceModel::new(vec![zero_gap.clone()], 0).unwrap();
    let zcfg = MotionConfig::from_toml_str(
        "[layout]\nstyle = \"niri\"\n[gaps]\ninner_logical_px = 0\nouter_logical_px = 0\n",
    )
    .unwrap();
    zmodel.follow_config(None, &zcfg, false);
    let mut zctrl = Controller::new(zmodel, MockBackend::default(), RecoveryJournal::in_memory());
    zctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for (id, pct) in [(50, 40), (51, 20), (52, 20), (53, 40)] {
        zctrl
            .execute_command(
                ManagerCommand::OpenWindow {
                    window: WindowId(id),
                    handle: Some(fp(id)),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                u64::from(id) * 10_000_000,
            )
            .unwrap();
        zctrl
            .execute_command(
                ManagerCommand::Column(ColumnChange::Width(pct)),
                u64::from(id) * 10_000_000 + 5_000_000,
            )
            .unwrap();
    }
    // Viewport is [200,1200] with win-53 focused; focusing win-51 keeps [200,1200] so 51, 52, 53 are visible.
    zctrl
        .execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(51),
            },
            600_000_000,
        )
        .unwrap();
    zctrl
        .execute_command(ManagerCommand::Column(ColumnChange::Expand), 610_000_000)
        .unwrap();
    let mut zvis = Vec::new();
    zctrl.model().collect_visible_placements(&mut zvis);
    let zr51 = zvis.iter().find(|p| p.window == WindowId(51)).unwrap().rect;
    let zr52 = zvis.iter().find(|p| p.window == WindowId(52)).unwrap().rect;
    let zr53 = zvis.iter().find(|p| p.window == WindowId(53)).unwrap().rect;
    assert_eq!(zr51, Rect::new(0, 0, 400, 800));
    assert_eq!(zr52, Rect::new(400, 0, 200, 800));
    assert_eq!(zr53, Rect::new(600, 0, 400, 800));

    // Minimum-size borrowing guard: expanding an already-constrained column must not shrink it.
    let mut mmodel = WorkspaceModel::new(vec![zero_gap], 0).unwrap();
    mmodel.follow_config(None, &zcfg, false);
    let mut mctrl = Controller::new(mmodel, MockBackend::default(), RecoveryJournal::in_memory());
    mctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for (id, pct) in [(60, 33), (61, 33), (62, 34)] {
        mctrl
            .execute_command(
                ManagerCommand::OpenWindow {
                    window: WindowId(id),
                    handle: Some(fp(id)),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                u64::from(id) * 10_000_000,
            )
            .unwrap();
        mctrl
            .execute_command(
                ManagerCommand::Column(ColumnChange::Width(pct)),
                u64::from(id) * 10_000_000 + 5_000_000,
            )
            .unwrap();
    }
    mctrl
        .execute_command(
            ManagerCommand::LearnMinimum {
                window: WindowId(60),
                size: (500, 200),
            },
            700_000_000,
        )
        .unwrap();
    mctrl
        .execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(61),
            },
            710_000_000,
        )
        .unwrap();
    let mut before_min = Vec::new();
    mctrl.model().collect_visible_placements(&mut before_min);
    let w61_before = before_min
        .iter()
        .find(|p| p.window == WindowId(61))
        .unwrap()
        .rect
        .width;
    mctrl
        .execute_command(ManagerCommand::Column(ColumnChange::Expand), 720_000_000)
        .unwrap();
    let mut after_min = Vec::new();
    mctrl.model().collect_visible_placements(&mut after_min);
    let w61_after = after_min
        .iter()
        .find(|p| p.window == WindowId(61))
        .unwrap()
        .rect
        .width;
    assert_eq!(
        w61_after, w61_before,
        "expanding a min-size-constrained column must not shrink it"
    );

    // 5. focus --next / focus --prev (cycles tiles + floats) and focus --recent-window (A <-> B).
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(12),
            handle: Some(fp(12)),
            monitor: Some(0),
            workspace: Some(3),
            floating: Some(Rect::new(40, 50, 600, 400)),
        },
        400_000_000,
    )
    .unwrap();
    // Workspace 3 now has tiles [10, 11] + float [12]; focused is 12.
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(12)));
    ctrl.execute_command(ManagerCommand::CycleFocus { reverse: false }, 410_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(10)));
    ctrl.execute_command(ManagerCommand::CycleFocus { reverse: false }, 420_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(11)));
    ctrl.execute_command(ManagerCommand::CycleFocus { reverse: false }, 430_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(12)));
    ctrl.execute_command(ManagerCommand::CycleFocus { reverse: true }, 440_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(11)));

    // Recent window toggles cleanly between 11 and 12 (the two most recently focused).
    ctrl.execute_command(ManagerCommand::FocusRecentWindow, 450_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(12)));
    ctrl.execute_command(ManagerCommand::FocusRecentWindow, 460_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(11)));

    // Also works in Monocle layout (where non-active tiles are hidden behind the active one).
    ctrl.execute_command(
        ManagerCommand::Layout(Some(LayoutMode::Monocle)),
        470_000_000,
    )
    .unwrap();
    ctrl.execute_command(ManagerCommand::CycleFocus { reverse: false }, 480_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(12)));
    ctrl.execute_command(ManagerCommand::CycleFocus { reverse: false }, 490_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(10)));

    // 6. center-window re-centers an off-center floating window while keeping its exact size.
    ctrl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(12),
        },
        500_000_000,
    )
    .unwrap();
    ctrl.execute_command(ManagerCommand::CenterFloating, 510_000_000)
        .unwrap();
    let mut after_center = Vec::new();
    ctrl.model().collect_visible_placements(&mut after_center);
    let centered_rect = after_center
        .iter()
        .find(|p| p.window == WindowId(12))
        .expect("win-12 visible")
        .rect;
    // Usable rect is (10, 10, 1900, 1060) -> centered (600x400) is at (10 + 650, 10 + 330) = (660, 340).
    assert_eq!(centered_rect, Rect::new(660, 340, 600, 400));

    // Calling center-window on a tiled window is a safe no-op.
    ctrl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(10),
        },
        520_000_000,
    )
    .unwrap();
    ctrl.execute_command(ManagerCommand::CenterFloating, 530_000_000)
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(10)));

    // 7. Edge cases: Niri-style send --prev-workspace boundary (no-op at ws 1) + trailing empty ws,
    // plus MoveFirst / MoveLast preserving a multi-tile stacked column intact.
    let mut niri_model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080)], 0).unwrap();
    let niri_cfg = MotionConfig::from_toml_str("[layout]\nstyle = \"niri\"\n").unwrap();
    niri_model.follow_config(None, &niri_cfg, false);
    let mut niri = Controller::new(
        niri_model,
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    niri.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for id in 20..=22 {
        niri.execute_command(
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: Some(fp(id)),
                monitor: Some(0),
                workspace: Some(1),
                floating: None,
            },
            u64::from(id) * 10_000_000,
        )
        .unwrap();
    }
    // Stack win-22 into win-21's column (so columns are [20] and [21, 22]), then move [21, 22] first!
    niri.execute_command(ManagerCommand::Stack(Direction::Left), 300_000_000)
        .unwrap();
    niri.execute_command(ManagerCommand::Column(ColumnChange::MoveFirst), 310_000_000)
        .unwrap();
    let mut stacked_pos = Vec::new();
    niri.model().collect_visible_placements(&mut stacked_pos);
    let r20 = stacked_pos
        .iter()
        .find(|p| p.window == WindowId(20))
        .unwrap()
        .rect;
    let r21 = stacked_pos
        .iter()
        .find(|p| p.window == WindowId(21))
        .unwrap()
        .rect;
    let r22 = stacked_pos
        .iter()
        .find(|p| p.window == WindowId(22))
        .unwrap()
        .rect;
    assert_eq!(
        r21.x, r22.x,
        "stacked column stayed vertically aligned after MoveFirst"
    );
    assert!(r21.x < r20.x, "stacked column moved before win-20");

    // In Niri style at workspace 1, send --prev-workspace is a clean no-op (no wrap).
    niri.execute_command(
        ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: false,
        },
        320_000_000,
    )
    .unwrap();
    assert_eq!(niri.model().active_workspace(0), Some(1));
    assert_eq!(niri.model().window(WindowId(22)).unwrap().workspace, 1);

    // send --next-workspace in Niri style sends to workspace 2 without following.
    niri.execute_command(
        ManagerCommand::SendStepWorkspace {
            monitor: None,
            forward: true,
        },
        330_000_000,
    )
    .unwrap();
    assert_eq!(niri.model().active_workspace(0), Some(1));
    assert_eq!(niri.model().window(WindowId(22)).unwrap().workspace, 2);

    // 8. Issue #50: maximize-to-edges (work_rect with 0 outer gaps, bars visible) and close-all.
    assert_eq!(
        parse_compat_command(&["maximize-to-edges"]),
        Some(CompatCommand::Direct(ManagerCommand::ToggleMaximizeEdges))
    );
    assert_eq!(
        parse_compat_command(&["toggle-maximize-edges"]),
        Some(CompatCommand::Direct(ManagerCommand::ToggleMaximizeEdges))
    );
    assert_eq!(
        parse_compat_command(&["close-all"]),
        Some(CompatCommand::Direct(ManagerCommand::CloseAll))
    );
    assert_eq!(
        parse_compat_command(&["close-workspace"]),
        Some(CompatCommand::Direct(ManagerCommand::CloseAll))
    );

    // Monitor with a 48px bottom taskbar (monitor_rect 1920x1080, work_rect 1920x1032, outer gap 10).
    let bar_spec = MonitorSpec {
        id: "bar-mon".into(),
        monitor_rect: Rect::new(0, 0, 1920, 1080),
        work_rect: Rect::new(0, 0, 1920, 1032),
        dpi: 96,
        inner_gap_logical_px: 10,
        outer_gap_logical_px: 10,
        initial_workspace: 1,
    };
    let bar_model = WorkspaceModel::new(vec![bar_spec], 0).unwrap();
    let mut bar_ctrl = Controller::new(
        bar_model,
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    bar_ctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for id in 30..=32 {
        bar_ctrl
            .execute_command(
                ManagerCommand::OpenWindow {
                    window: WindowId(id),
                    handle: Some(fp(id)),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                u64::from(id) * 10_000_000,
            )
            .unwrap();
    }
    // Pin win-32 so we can also prove close-all leaves pinned windows untouched.
    bar_ctrl
        .execute_command(ManagerCommand::TogglePin, 350_000_000)
        .unwrap();
    bar_ctrl
        .execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(30),
            },
            360_000_000,
        )
        .unwrap();

    // Maximize-to-edges fills work_rect (0,0,1920,1032) with zero outer gaps, keeping the 48px bar visible!
    bar_ctrl
        .execute_command(ManagerCommand::ToggleMaximizeEdges, 370_000_000)
        .unwrap();
    let mut vis = Vec::new();
    bar_ctrl.model().collect_visible_placements(&mut vis);
    let r30 = vis.iter().find(|p| p.window == WindowId(30)).unwrap().rect;
    assert_eq!(r30, Rect::new(0, 0, 1920, 1032));

    // Switching directly from maximize-to-edges to true fullscreen expands to monitor_rect (1920x1080).
    bar_ctrl
        .execute_command(ManagerCommand::ToggleFullscreen, 380_000_000)
        .unwrap();
    vis.clear();
    bar_ctrl.model().collect_visible_placements(&mut vis);
    let r30_full = vis.iter().find(|p| p.window == WindowId(30)).unwrap().rect;
    assert_eq!(r30_full, Rect::new(0, 0, 1920, 1080));

    // Toggling maximize-to-edges from true fullscreen switches back to work_rect; pressing it again exits.
    bar_ctrl
        .execute_command(ManagerCommand::ToggleMaximizeEdges, 390_000_000)
        .unwrap();
    vis.clear();
    bar_ctrl.model().collect_visible_placements(&mut vis);
    assert_eq!(
        vis.iter().find(|p| p.window == WindowId(30)).unwrap().rect,
        Rect::new(0, 0, 1920, 1032)
    );
    bar_ctrl
        .execute_command(ManagerCommand::ToggleMaximizeEdges, 400_000_000)
        .unwrap();
    vis.clear();
    bar_ctrl.model().collect_visible_placements(&mut vis);
    let r30_restored = vis.iter().find(|p| p.window == WindowId(30)).unwrap().rect;
    assert!(
        r30_restored.width < 1920 && r30_restored.x >= 10,
        "exiting maximize-to-edges restores normal tiled slot: {r30_restored:?}"
    );

    // close-all closes win-30 and win-31 on workspace 1 while keeping pinned win-32 alive —
    // even when pinned win-32 is currently in maximize-to-edges (pin preserved in SavedFloat).
    bar_ctrl
        .execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(32),
            },
            405_000_000,
        )
        .unwrap();
    bar_ctrl
        .execute_command(ManagerCommand::ToggleMaximizeEdges, 408_000_000)
        .unwrap();
    bar_ctrl
        .execute_command(ManagerCommand::CloseAll, 410_000_000)
        .unwrap();
    assert!(bar_ctrl.model().window(WindowId(30)).is_none());
    assert!(bar_ctrl.model().window(WindowId(31)).is_none());
    assert!(
        bar_ctrl.model().window(WindowId(32)).is_some(),
        "close-all must preserve pinned windows even while maximized-to-edges or fullscreen"
    );

    // 8b. focus --recent-window switches cleanly between members of a tabbed stack.
    let mut stack_ctrl = Controller::new(
        WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080)], 0).unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    stack_ctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for id in 80..=81 {
        stack_ctrl
            .execute_command(
                ManagerCommand::OpenWindow {
                    window: WindowId(id),
                    handle: Some(fp(id)),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                u64::from(id) * 10_000_000,
            )
            .unwrap();
    }
    stack_ctrl
        .execute_command(ManagerCommand::Stack(Direction::Left), 900_000_000)
        .unwrap();
    assert_eq!(stack_ctrl.model().focused_window(), Some(WindowId(81)));
    stack_ctrl
        .execute_command(ManagerCommand::CycleStack { reverse: false }, 910_000_000)
        .unwrap();
    assert_eq!(stack_ctrl.model().focused_window(), Some(WindowId(80)));
    stack_ctrl
        .execute_command(ManagerCommand::FocusRecentWindow, 920_000_000)
        .unwrap();
    assert_eq!(
        stack_ctrl.model().focused_window(),
        Some(WindowId(81)),
        "focus --recent-window must return to the previous stack member"
    );
    stack_ctrl
        .execute_command(ManagerCommand::FocusRecentWindow, 930_000_000)
        .unwrap();
    assert_eq!(stack_ctrl.model().focused_window(), Some(WindowId(80)));

    // 8c. column --expand respects workspace-specific [[workspaces]] inner_logical_px overrides.
    let ws_gap_mon = MonitorSpec {
        id: "wsgap".into(),
        monitor_rect: Rect::new(0, 0, 1000, 800),
        work_rect: Rect::new(0, 0, 1000, 800),
        dpi: 96,
        inner_gap_logical_px: 0,
        outer_gap_logical_px: 0,
        initial_workspace: 1,
    };
    let ws_gap_cfg = MotionConfig::from_toml_str(
        r#"
[layout]
style = "niri"

[gaps]
inner_logical_px = 0
outer_logical_px = 0

[[workspaces]]
workspace = 1
name = "wide-gap"
inner_logical_px = 100
"#,
    )
    .unwrap();
    let mut wgm = WorkspaceModel::new(vec![ws_gap_mon], 0).unwrap();
    wgm.follow_config(None, &ws_gap_cfg, false);
    let mut wgctrl = Controller::new(wgm, MockBackend::default(), RecoveryJournal::in_memory());
    wgctrl.set_motion(MotionSection {
        enabled: false,
        ..MotionSection::DEFAULT
    });
    for (id, pct) in [(90, 40), (91, 20), (92, 20), (93, 40)] {
        wgctrl
            .execute_command(
                ManagerCommand::OpenWindow {
                    window: WindowId(id),
                    handle: Some(fp(id)),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                u64::from(id) * 10_000_000,
            )
            .unwrap();
        wgctrl
            .execute_command(
                ManagerCommand::Column(ColumnChange::Width(pct)),
                u64::from(id) * 10_000_000 + 5_000_000,
            )
            .unwrap();
    }
    wgctrl
        .execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(91),
            },
            950_000_000,
        )
        .unwrap();
    wgctrl
        .execute_command(ManagerCommand::Column(ColumnChange::Expand), 960_000_000)
        .unwrap();
    let mut wgvis = Vec::new();
    wgctrl.model().collect_visible_placements(&mut wgvis);
    let r91 = wgvis
        .iter()
        .find(|p| p.window == WindowId(91))
        .unwrap()
        .rect;
    let r92 = wgvis
        .iter()
        .find(|p| p.window == WindowId(92))
        .unwrap()
        .rect;
    let r93 = wgvis
        .iter()
        .find(|p| p.window == WindowId(93))
        .unwrap()
        .rect;
    assert_eq!(r91.x, 0);
    assert_eq!(r91.right() + 100, r92.x);
    assert_eq!(r92.right() + 100, r93.x);
    assert_eq!(
        r93.right(),
        1000,
        "workspace-specific inner gap override must keep col 4 inside the 1000px viewport"
    );

    // 9. Focus commands (focus --next, focus --recent-window, column --first) auto-hide
    // visible unpinned scratchpads when auto_hide_on_focus_loss = true.
    let sp_cfg = MotionConfig::from_toml_str(
        r#"
[layout]
style = "niri"

[scratchpad]
auto_hide_on_focus_loss = true
"#,
    )
    .unwrap();
    let mut sp_model = WorkspaceModel::new(vec![monitor("m0", 0, 1920, 1080)], 0).unwrap();
    sp_model.follow_config(None, &sp_cfg, true);
    sp_model
        .open_window(WindowId(70), Some(fp(70)), Some(0), Some(1), None)
        .unwrap();
    sp_model
        .open_window(WindowId(71), Some(fp(71)), Some(0), Some(1), None)
        .unwrap();
    sp_model.move_to_scratchpad().unwrap();
    // Show scratchpad (focuses win-71), then focus --next -> hides win-71.
    sp_model.toggle_scratchpad(None).unwrap();
    assert_eq!(sp_model.focused_window(), Some(WindowId(71)));
    sp_model.cycle_focus_window(false).unwrap();
    assert_eq!(sp_model.focused_window(), Some(WindowId(70)));
    assert!(sp_model.is_stashed_scratchpad(WindowId(71)));
    // Show again, then focus --recent-window -> hides win-71.
    sp_model.toggle_scratchpad(None).unwrap();
    assert_eq!(sp_model.focused_window(), Some(WindowId(71)));
    sp_model.focus_recent_window().unwrap();
    assert_eq!(sp_model.focused_window(), Some(WindowId(70)));
    assert!(sp_model.is_stashed_scratchpad(WindowId(71)));
    // Show again, then column --first -> hides win-71.
    sp_model.toggle_scratchpad(None).unwrap();
    assert_eq!(sp_model.focused_window(), Some(WindowId(71)));
    sp_model.change_column(ColumnChange::FocusFirst);
    assert_eq!(sp_model.focused_window(), Some(WindowId(70)));
    assert!(sp_model.is_stashed_scratchpad(WindowId(71)));
}

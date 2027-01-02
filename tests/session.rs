use std::path::PathBuf;

use motionwm::commands::ManagerCommand;
use motionwm::config::{MotionConfig, RendererMode};
use motionwm::input::{HotkeyRouter, InputAction, KeyEvent, StartMask, vk};
use motionwm::ipc::{
    IpcError, IpcRequest, IpcResponse, SingleInstanceGuard, send_request, serve_one_request,
};
use motionwm::layout::{Direction, ResizeAxis};
use motionwm::model::LayoutMode;

#[test]
fn example_toml_config_parses_and_validates() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config.example.toml");
    let cfg = MotionConfig::load_file(&path).expect("load config.example.toml");
    assert_eq!(cfg.layout.default_mode, LayoutMode::EqualColumns);
    assert_eq!(cfg.gaps.inner_logical_px, 12);
    assert_eq!(cfg.gaps.outer_logical_px, 8);
    assert_eq!(cfg.input.bare_win_message, "Wincast_Toggle");
    assert_eq!(cfg.appearance.focused_border_hex, "#ceb8f8");
    assert_eq!(cfg.appearance.unfocused_border_hex, "#47434f");
    assert_eq!(cfg.motion.effective_renderer(), RendererMode::Hybrid);
    assert!(cfg.motion.uses_compositor_slides());
    let engine = cfg.build_rule_engine().expect("build rule engine");
    assert!(engine.rules().len() >= 7);
}

#[test]
fn renderer_mode_selection_validation_and_backward_compatibility() {
    // Omitted renderer + default compositor_slides=false -> legacy (non-compositor)
    let bare = MotionConfig::from_toml_str("[motion]").expect("bare motion");
    assert_eq!(bare.motion.effective_renderer(), RendererMode::Legacy);
    assert!(!bare.motion.uses_compositor_slides());

    // Omitted renderer + compositor_slides=true -> seamless upgrade to hybrid
    let legacy_slides =
        MotionConfig::from_toml_str("[motion]\ncompositor_slides = true").expect("slides");
    assert_eq!(
        legacy_slides.motion.effective_renderer(),
        RendererMode::Hybrid
    );
    assert!(legacy_slides.motion.uses_compositor_slides());

    // Explicit legacy selection stays legacy with compositor_slides honored
    let explicit_legacy =
        MotionConfig::from_toml_str("[motion]\nrenderer = \"legacy\"\ncompositor_slides = true")
            .expect("explicit legacy");
    assert_eq!(
        explicit_legacy.motion.effective_renderer(),
        RendererMode::Legacy
    );
    assert!(explicit_legacy.motion.uses_compositor_slides());

    // Explicit hybrid enables compositor_slides automatically even when omitted
    let explicit_hybrid =
        MotionConfig::from_toml_str("[motion]\nrenderer = \"hybrid\"\ngpu_memory_budget_mb = 256\nmax_cached_surfaces = 20\nmax_variants_per_window = 4\ncapture_retention_ms = 5000\nadaptive_repaint_protection = true\ndiagnostics = true")
            .expect("explicit hybrid");
    assert_eq!(
        explicit_hybrid.motion.effective_renderer(),
        RendererMode::Hybrid
    );
    assert!(explicit_hybrid.motion.uses_compositor_slides());
    assert_eq!(explicit_hybrid.motion.gpu_memory_budget_mb, Some(256));
    assert!(explicit_hybrid.motion.diagnostics);

    // Explicit native or enabled=false -> native with compositor slides disabled
    let native = MotionConfig::from_toml_str("[motion]\nrenderer = \"native\"").expect("native");
    assert_eq!(native.motion.effective_renderer(), RendererMode::Native);
    assert!(!native.motion.uses_compositor_slides());
    let disabled = MotionConfig::from_toml_str("[motion]\nenabled = false\nrenderer = \"hybrid\"")
        .expect("disabled");
    assert_eq!(disabled.motion.effective_renderer(), RendererMode::Native);
    assert!(!disabled.motion.uses_compositor_slides());

    // Invalid hybrid settings rejected cleanly
    for bad in [
        "renderer = \"unknown\"",
        "gpu_memory_budget_mb = 8",
        "gpu_memory_budget_mb = 2048",
        "max_cached_surfaces = 1",
        "max_cached_surfaces = 65",
        "max_variants_per_window = 0",
        "max_variants_per_window = 9",
        "capture_retention_ms = 60001",
        "border_ms = 2001",
        // Only Windows knows that.
        "windows_stands_still = true",
    ] {
        assert!(
            MotionConfig::from_toml_str(&format!("[motion]\n{bad}")).is_err(),
            "expected error for {bad}"
        );
    }
}

#[test]
fn win_up_and_win_down_chords_remain_reliable_across_repeated_presses() {
    let mut r = HotkeyRouter::new(2);
    for expected_dir in [
        (vk::UP, Direction::Up),
        (vk::DOWN, Direction::Down),
        (vk::UP, Direction::Up),
        (vk::DOWN, Direction::Down),
    ] {
        assert_eq!(
            r.on_key(KeyEvent {
                vk: vk::LWIN,
                is_key_down: true
            }),
            InputAction::PassThrough
        );
        assert_eq!(
            r.on_key(KeyEvent {
                vk: expected_dir.0,
                is_key_down: true
            }),
            InputAction::Command(ManagerCommand::MoveDirection {
                direction: expected_dir.1
            })
        );
        assert_eq!(
            r.on_key(KeyEvent {
                vk: expected_dir.0,
                is_key_down: false
            }),
            InputAction::Consume
        );
        assert_eq!(
            r.on_key(KeyEvent {
                vk: vk::LWIN,
                is_key_down: false
            }),
            InputAction::PassThrough
        );
    }
}

#[test]
fn invalid_toml_rules_and_values_are_rejected() {
    // Unknown field rejected by deny_unknown_fields.
    assert!(MotionConfig::from_toml_str("unknown_top_key = 123").is_err());

    // Invalid hex color rejected.
    assert!(
        MotionConfig::from_toml_str("[appearance]\nfocused_border_hex = \"not-a-color\"").is_err()
    );

    // Invalid rule without matchers rejected.
    let bad_rule = r#"
[[rules]]
name = "broken-rule"
action = "ignore"
"#;
    assert!(MotionConfig::from_toml_str(bad_rule).is_err());

    // Invalid resize step rejected.
    assert!(MotionConfig::from_toml_str("[input]\nresize_step_percent = 0").is_err());
}

#[test]
fn hotkey_router_preserves_bare_win_wincast_all_chords_and_resize_mode() {
    let mut r = HotkeyRouter::new(2);

    // Bare Left Win tap -> ToggleWincast.
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: true
        }),
        InputAction::PassThrough
    );
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: false
        }),
        InputAction::ToggleWincast
    );

    // Left Win + 3 -> SwitchWorkspace(3); releasing LWin MUST NOT trigger Wincast!
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: true
        }),
        InputAction::PassThrough
    );
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_3,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 3
        })
    );
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: false
        }),
        InputAction::PassThrough
    );

    // Left Win + Shift + 2 -> atomic MoveAndFollow(2).
    r.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: true,
    });
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_2,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::MoveAndFollow {
            window: None,
            monitor: None,
            workspace: 2
        })
    );
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: false,
    });
    r.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });

    // Left Win + H -> FocusDirection(Left).
    r.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_H,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::FocusDirection {
            direction: Direction::Left
        })
    );
    r.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });

    // Left Win + Shift + Right -> SwapDirection(Right).
    r.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: true,
    });
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: true,
    });
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::RIGHT,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::SwapDirection {
            direction: Direction::Right
        })
    );
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: false,
    });
    r.on_key(KeyEvent {
        vk: vk::LWIN,
        is_key_down: false,
    });

    // Alt + Shift + E enters resize mode; L grows width, Escape exits.
    r.on_key(KeyEvent {
        vk: vk::LALT,
        is_key_down: true,
    });
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: true,
    });
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_E,
            is_key_down: true
        }),
        InputAction::Consume
    );
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: false,
    });
    r.on_key(KeyEvent {
        vk: vk::LALT,
        is_key_down: false,
    });
    assert!(r.in_resize_mode());
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_L,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::ResizeStep {
            axis: ResizeAxis::Width,
            grow: true,
        })
    );
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::ESCAPE,
            is_key_down: true
        }),
        InputAction::Consume
    );
    assert!(!r.in_resize_mode());

    // Alt + P toggles pause, Alt + Shift + O reloads, Alt + Shift + Q exits.
    r.on_key(KeyEvent {
        vk: vk::LALT,
        is_key_down: true,
    });
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_P,
            is_key_down: true
        }),
        InputAction::Command(ManagerCommand::TogglePause)
    );
    r.on_key(KeyEvent {
        vk: vk::LSHIFT,
        is_key_down: true,
    });
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_O,
            is_key_down: true
        }),
        InputAction::ReloadConfig
    );
    assert_eq!(
        r.on_key(KeyEvent {
            vk: vk::KEY_Q,
            is_key_down: true
        }),
        InputAction::ExitManager
    );
}

#[cfg(windows)]
#[test]
fn duplicate_startup_guard_blocks_second_instance_until_released() {
    let mutex_name = format!("Local\\MotionWM_TestMutex_{}", std::process::id());
    let first = SingleInstanceGuard::acquire(&mutex_name).expect("first instance acquires mutex");
    assert_eq!(
        SingleInstanceGuard::acquire(&mutex_name).err(),
        Some(IpcError::AlreadyRunning)
    );
    drop(first);
    let _second =
        SingleInstanceGuard::acquire(&mutex_name).expect("mutex re-acquirable after clean drop");
}

#[cfg(windows)]
fn request_when_ready(pipe: &str, request: &IpcRequest) -> IpcResponse {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match send_request(pipe, request) {
            Err(IpcError::ConnectFailed(_)) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result.expect("IPC client roundtrip"),
        }
    }
}

#[cfg(windows)]
#[test]
fn local_named_pipe_ipc_roundtrip_long_request() {
    let pipe = format!(r"\\.\pipe\motionwm-test-long-{}", std::process::id());
    let server_pipe = pipe.clone();
    let request = IpcRequest::ReloadChecked {
        path: PathBuf::from("資料/".repeat(3000)).join("motionwm.toml"),
        sha256: "ab".repeat(32),
    };
    assert!(serde_json::to_vec(&request).unwrap().len() > 8192);
    let server = std::thread::spawn(move || {
        serve_one_request(&server_pipe, |_| IpcResponse::ok("received"))
    });
    assert_eq!(
        request_when_ready(&pipe, &request),
        IpcResponse::ok("received")
    );
    assert_eq!(server.join().unwrap().unwrap(), request);
}

#[cfg(windows)]
#[test]
fn local_named_pipe_ipc_roundtrip_status_and_stop() {
    let pipe_name = format!(r"\\.\pipe\motionwm-test-ipc-{}", std::process::id());
    let server_pipe = pipe_name.clone();
    let message = "running \u{2605}".repeat(3000);
    let expected = message.clone();

    let handle = std::thread::spawn(move || {
        serve_one_request(&server_pipe, |req| match req {
            IpcRequest::Status => IpcResponse {
                ok: true,
                message,
                paused: Some(false),
                generation: Some(42),
                managed_windows: Some(4),
                hidden_windows: Some(1),
                data: None,
            },
            _ => IpcResponse::err("unexpected"),
        })
    });

    let resp = request_when_ready(&pipe_name, &IpcRequest::Status);
    assert!(resp.ok);
    assert_eq!(resp.message, expected);
    assert_eq!(resp.generation, Some(42));
    assert_eq!(resp.managed_windows, Some(4));

    let received = handle.join().expect("join server").expect("server served");
    assert_eq!(received, IpcRequest::Status);
}

#[cfg(windows)]
#[test]
fn local_named_pipe_ipc_truncates_oversized_response_within_limit() {
    let pipe = format!(r"\\.\pipe\motionwm-test-oversized-{}", std::process::id());
    let server_pipe = pipe.clone();
    let oversized = format!("reload rejected: {}", "資料".repeat(250_000));
    assert!(oversized.len() > 1024 * 1024);

    let server = std::thread::spawn(move || {
        serve_one_request(&server_pipe, |_| IpcResponse::err(oversized))
    });

    let resp = request_when_ready(&pipe, &IpcRequest::Reload);
    assert!(!resp.ok);
    assert!(resp.message.starts_with("reload rejected: "));
    assert!(
        resp.message
            .ends_with("... [truncated to fit 1 MiB IPC limit]")
    );
    assert!(serde_json::to_vec(&resp).unwrap().len() <= 1024 * 1024);
    assert_eq!(server.join().unwrap().unwrap(), IpcRequest::Reload);
}

fn down(vk: u16) -> KeyEvent {
    KeyEvent {
        vk,
        is_key_down: true,
    }
}

fn up(vk: u16) -> KeyEvent {
    KeyEvent {
        vk,
        is_key_down: false,
    }
}

#[test]
fn windows_shortcuts_pass_as_complete_chords_including_during_resize() {
    for resizing in [false, true] {
        for chord in [
            vec![vk::LWIN, vk::KEY_V],
            vec![vk::LWIN, vk::TAB],
            vec![vk::LWIN, vk::KEY_E],
            vec![vk::LWIN, vk::LCTRL, vk::RIGHT],
            vec![vk::RCTRL, vk::LWIN, vk::LEFT],
            vec![vk::LWIN, vk::RALT, vk::KEY_Q],
            vec![vk::LSHIFT, vk::LWIN, vk::KEY_H],
            vec![vk::LWIN, vk::RSHIFT, vk::KEY_V],
            vec![vk::RWIN, vk::UP],
            vec![vk::RWIN, vk::LWIN, vk::KEY_Q],
            vec![vk::LWIN, vk::LSHIFT],
            vec![vk::LCTRL, vk::LWIN],
            vec![vk::LALT, vk::LWIN],
            vec![vk::LCTRL, vk::KEY_H],
        ] {
            for release_win_first in [false, true] {
                let mut router = HotkeyRouter::default();
                if resizing {
                    for event in [
                        down(vk::LALT),
                        down(vk::LSHIFT),
                        down(vk::KEY_E),
                        up(vk::KEY_E),
                        up(vk::LSHIFT),
                        up(vk::LALT),
                    ] {
                        router.route(event);
                    }
                    assert!(router.in_resize_mode());
                }
                let mut releases = chord.clone();
                if !release_win_first {
                    releases.reverse();
                }
                for event in chord
                    .iter()
                    .copied()
                    .map(down)
                    .chain([down(*chord.last().unwrap())])
                    .chain(releases.into_iter().map(up))
                {
                    let decision = router.route(event);
                    assert_eq!(
                        decision.action,
                        InputAction::PassThrough,
                        "{chord:?} {event:?}"
                    );
                    assert_eq!(decision.mask, StartMask::None);
                    assert!(!decision.consume(true));
                }
            }
        }
    }
}

#[test]
fn bare_win_balances_windows_release_even_if_sending_the_mask_fails() {
    let mut router = HotkeyRouter::default();
    for _ in 0..20 {
        assert!(!router.route(down(vk::LWIN)).consume(false));
        assert!(!router.route(down(vk::LWIN)).consume(false));
        let release = router.route(up(vk::LWIN));
        assert_eq!(release.action, InputAction::ToggleWincast);
        assert_eq!(release.mask, StartMask::Release);
        assert!(release.consume(true));
        assert!(!release.consume(false));
        assert_eq!(router.route(up(vk::LWIN)).action, InputAction::PassThrough);
    }
}

#[test]
fn reserved_chords_mask_once_consume_repeat_and_preserve_release_order() {
    for delivered in [false, true] {
        for win_first in [false, true] {
            let mut router = HotkeyRouter::default();
            assert!(!router.route(down(vk::LWIN)).consume(false));
            let first = router.route(down(vk::KEY_Q));
            assert_eq!(
                first.action,
                InputAction::Command(ManagerCommand::CloseWindow { window: None })
            );
            assert_eq!(first.mask, StartMask::Chord);
            assert!(first.consume(delivered));
            if delivered {
                router.mask_delivered();
            }
            assert_eq!(router.route(down(vk::KEY_Q)).action, InputAction::Consume);
            assert!(router.route(up(vk::KEY_Q)).consume(false));
            let next = router.route(down(vk::KEY_M));
            assert_eq!(
                next.action,
                InputAction::Command(ManagerCommand::ToggleMinimized)
            );
            assert_eq!(next.mask, StartMask::None);
            if !win_first {
                assert!(router.route(up(vk::KEY_M)).consume(false));
            }
            let release = router.route(up(vk::LWIN));
            assert_eq!(release.action, InputAction::PassThrough);
            assert_eq!(
                release.mask,
                if delivered {
                    StartMask::None
                } else {
                    StartMask::Release
                }
            );
            assert_eq!(release.consume(true), !delivered);
            assert!(!release.consume(false));
            if win_first {
                assert_eq!(router.route(down(vk::KEY_M)).action, InputAction::Consume);
                assert!(router.route(up(vk::KEY_M)).consume(false));
            }
            assert!(!router.route(down(vk::KEY_M)).consume(false));
            assert!(!router.route(up(vk::KEY_M)).consume(false));
        }
    }
}

#[test]
fn both_modifier_sides_and_previously_passed_repeats_keep_their_owner() {
    let mut router = HotkeyRouter::default();
    for event in [
        down(vk::LCTRL),
        down(vk::RCTRL),
        up(vk::LCTRL),
        down(vk::LWIN),
        down(vk::UP),
        up(vk::RCTRL),
        down(vk::UP),
        up(vk::UP),
    ] {
        assert!(!router.route(event).consume(false));
    }
    for event in [down(vk::LSHIFT), down(vk::RSHIFT), up(vk::LSHIFT)] {
        assert!(!router.route(event).consume(false));
    }
    assert_eq!(
        router.route(down(vk::UP)).action,
        InputAction::Command(ManagerCommand::SwapDirection {
            direction: Direction::Up
        })
    );
    router.mask_delivered();
    assert!(router.route(up(vk::UP)).consume(false));
    assert!(!router.route(up(vk::RSHIFT)).consume(false));
    assert!(!router.route(up(vk::LWIN)).consume(false));
}

#[test]
fn win_arrows_recover_after_resize_without_leaking_delayed_key_ups() {
    let mut router = HotkeyRouter::default();
    for event in [
        down(vk::LALT),
        down(vk::LSHIFT),
        down(vk::KEY_E),
        up(vk::KEY_E),
        up(vk::LSHIFT),
        up(vk::LALT),
        down(vk::UP),
        down(vk::DOWN),
        down(vk::ESCAPE),
        up(vk::ESCAPE),
    ] {
        router.route(event);
    }
    router.route(down(vk::LWIN));
    assert!(router.route(up(vk::UP)).consume(false));
    assert_eq!(
        router.route(down(vk::DOWN)).action,
        InputAction::Command(ManagerCommand::MoveDirection {
            direction: Direction::Down
        })
    );
    assert_eq!(router.route(down(vk::DOWN)).action, InputAction::Consume);
    assert!(router.route(up(vk::DOWN)).consume(false));
}

#[test]
fn stale_shift_and_win_after_snipping_shortcut_do_not_break_win_up_or_wincast() {
    let mut router = HotkeyRouter::default();
    // Simulate Win + Shift + S opening ScreenClippingHost, which swallows the key-ups.
    assert!(!router.route(down(vk::LWIN)).consume(false));
    assert!(!router.route(down(vk::LSHIFT)).consume(false));
    assert!(!router.route(down(0x53)).consume(false)); // 'S'

    // Later the user presses Win + Up without Shift held.
    router.sync_passed_keys(|_| false);
    assert!(!router.route(down(vk::LWIN)).consume(false));
    router.sync_passed_keys(|k| k == vk::LWIN);
    assert_eq!(
        router.route(down(vk::UP)).action,
        InputAction::Command(ManagerCommand::MoveDirection {
            direction: Direction::Up,
        })
    );
    router.mask_delivered();
    // Consumed UP stays consumed on key repeat even though GetAsyncKeyState reports it up.
    router.sync_passed_keys(|k| k == vk::LWIN);
    assert_eq!(router.route(down(vk::UP)).action, InputAction::Consume);
    assert!(router.route(up(vk::UP)).consume(false));
    assert!(!router.route(up(vk::LWIN)).consume(false));

    // A bare Left Win tap after a missed Win + Shift + S key-up still toggles Wincast.
    assert!(!router.route(down(vk::LWIN)).consume(false));
    assert!(!router.route(down(vk::LSHIFT)).consume(false));
    assert!(!router.route(down(0x53)).consume(false));
    router.sync_passed_keys(|_| false);
    assert!(!router.route(down(vk::LWIN)).consume(false));
    assert_eq!(
        router.route(up(vk::LWIN)).action,
        InputAction::ToggleWincast
    );
}

#[test]
fn hide_taskbar_config_and_default_shortcut_work() {
    let default_cfg = MotionConfig::default();
    assert!(!default_cfg.appearance.hide_taskbar);

    let enabled_cfg = MotionConfig::from_toml_str("[appearance]\nhide_taskbar = true")
        .expect("parse hide_taskbar");
    assert!(enabled_cfg.appearance.hide_taskbar);

    let mut router = HotkeyRouter::default();
    router.configure(&enabled_cfg).expect("configure router");
    assert!(!router.route(down(vk::LALT)).consume(false));
    assert!(!router.route(down(vk::LSHIFT)).consume(false));
    assert_eq!(
        router.route(down(vk::KEY_B)).action,
        InputAction::ToggleTaskbar
    );
    assert!(router.route(up(vk::KEY_B)).consume(false));
    assert!(!router.route(up(vk::LSHIFT)).consume(false));
    assert!(!router.route(up(vk::LALT)).consume(false));

    let json = serde_json::to_string(&IpcRequest::ToggleTaskbar).expect("serialize ToggleTaskbar");
    let decoded: IpcRequest = serde_json::from_str(&json).expect("deserialize ToggleTaskbar");
    assert_eq!(decoded, IpcRequest::ToggleTaskbar);
}

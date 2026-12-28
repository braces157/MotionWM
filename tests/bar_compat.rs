use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::{Message, connect};

use motionwm::commands::{CommandDispatcher, ManagerCommand};
use motionwm::compat_ws::{
    BarStateSnapshot, BarWindowMeta, CompatCommand, CompatWsServer, parse_compat_command,
};
use motionwm::layout::{MonitorSpec, Rect, WindowId};
use motionwm::model::{HandleFingerprint, WorkspaceModel};
use motionwm::rules::{RuleEngine, WindowIdentity, WindowRuleAction};
use motionwm::win32::parse_hex_color_colorref;

fn dual_specs() -> Vec<MonitorSpec> {
    vec![
        MonitorSpec {
            id: r"\\.\DISPLAY2".to_owned(),
            monitor_rect: Rect::new(-1080, 0, 1080, 1920),
            work_rect: Rect::from_ltrb(-1022, 10, -10, 1910),
            dpi: 120,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 2,
        },
        MonitorSpec {
            id: r"\\.\DISPLAY1".to_owned(),
            monitor_rect: Rect::new(0, 0, 2880, 1800),
            work_rect: Rect::from_ltrb(105, 18, 2862, 1782),
            dpi: 168,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 4,
        },
    ]
}

fn bar_request(url: &str, token: &str) -> tungstenite::handshake::client::Request {
    use tungstenite::client::IntoClientRequest;
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    request
}

fn ws_roundtrip(
    ws: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    cmd: &str,
) -> Value {
    ws.send(Message::Text(cmd.to_owned().into()))
        .expect("send ws command");
    let msg = ws.read().expect("read ws response");
    let text = msg.into_text().expect("text frame");
    serde_json::from_str(&text).expect("valid json response")
}

#[cfg(windows)]
#[test]
fn a_bar_without_header_support_needs_an_exact_executable_grant() {
    let model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    let snap = || BarStateSnapshot::from_model(&model, false, &|_| None);
    let exe = std::env::current_exe().unwrap();
    let start = |grant| {
        CompatWsServer::start_with_wake("127.0.0.1:0", snap(), None, &[grant], || {}).unwrap()
    };
    let wrong = start(exe.with_file_name("different.exe"));
    assert!(connect(format!("ws://{}", wrong.local_addr())).is_err());
    let granted = start(exe);
    let (mut client, _) = connect(format!("ws://{}", granted.local_addr())).unwrap();
    assert_eq!(
        ws_roundtrip(&mut client, "query workspaces")["success"],
        true
    );
    assert!(CompatWsServer::start("0.0.0.0:0", snap(), None).is_err());
    assert!(
        motionwm::config::MotionConfig::from_toml_str(
            "[bar_compat]\ntrusted_clients = ['bar.exe']"
        )
        .is_err()
    );
}

/// A bar that starts again loses its room on the display for a moment.
#[test]
fn the_server_knows_when_a_bar_has_quit() {
    let model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let server = CompatWsServer::start("127.0.0.1:0", snap, None).unwrap();
    let url = format!("ws://{}", server.local_addr());
    assert!(connect(&url).is_err(), "it is not trusted");
    let (mut bar, _) = connect(bar_request(&url, server.session_token())).unwrap();
    assert_eq!(ws_roundtrip(&mut bar, "query workspaces")["success"], true);
    assert_eq!(server.last_client_left(), None);
    // Its process ends without a word.
    drop(bar);
    let left = (0..200).find_map(|_| {
        std::thread::sleep(Duration::from_millis(10));
        server.last_client_left()
    });
    assert!(left.unwrap().elapsed() < Duration::from_secs(2));
}

#[test]
fn websocket_server_serves_yasb_caelestia_queries_events_and_commands() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(HandleFingerprint {
                hwnd: 0x4242,
                pid: 123,
            }),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        1,
    )
    .unwrap();

    let snap = BarStateSnapshot::from_model(&model, false, &|id| {
        (id == WindowId(1)).then(|| BarWindowMeta {
            process_name: "WindowsTerminal".to_owned(),
            class_name: "CASCADIA_HOSTING_WINDOW_CLASS".to_owned(),
            title: "Terminal".to_owned(),
        })
    });

    let (cmd_tx, cmd_rx) = mpsc::channel();
    // Ephemeral port 0 so this test NEVER collides with live GlazeWM on 6123!
    let server =
        CompatWsServer::start("127.0.0.1:0", snap, Some(cmd_tx)).expect("start compat ws server");
    let url = format!("ws://{}", server.local_addr());

    let (mut client, _) =
        connect(bar_request(&url, server.session_token())).expect("connect bar websocket client");

    for rejected in [connect(&url), connect(bar_request(&url, "wrong"))] {
        assert!(
            matches!(rejected,Err(tungstenite::Error::Http(response)) if response.status() == 401)
        );
    }
    assert!(cmd_rx.try_recv().is_err());

    // 1. Subscribe like YASB / Observer.cs.
    let sub_resp = ws_roundtrip(
        &mut client,
        "sub -e workspace_activated focus_changed binding_modes_changed pause_changed",
    );
    assert_eq!(sub_resp["success"], true);
    let sub_id = sub_resp["data"]["subscriptionId"]
        .as_str()
        .expect("subscriptionId")
        .to_owned();

    // 2. Query monitors (exact GlazeWM v3 tree shape).
    let mons = ws_roundtrip(&mut client, "query monitors");
    assert_eq!(mons["success"], true);
    assert_eq!(mons["data"]["monitors"].as_array().unwrap().len(), 2);
    assert_eq!(mons["data"]["monitors"][1]["deviceName"], r"\\.\DISPLAY1");
    assert_eq!(mons["data"]["monitors"][1]["workingRect"]["left"], 105);

    // 3. Query workspaces (8 workspaces with local displayName 1..4).
    let wss = ws_roundtrip(&mut client, "query workspaces");
    assert_eq!(wss["data"]["workspaces"].as_array().unwrap().len(), 8);

    // 4. Query focused, paused, binding-modes, tiling-direction, app-metadata.
    let focused = ws_roundtrip(&mut client, "query focused");
    assert_eq!(focused["data"]["focused"]["handle"], 0x4242);
    assert_eq!(ws_roundtrip(&mut client, "query paused")["data"], false);
    assert_eq!(
        ws_roundtrip(&mut client, "query tiling-direction")["data"]["tilingDirection"],
        "horizontal"
    );
    assert_eq!(
        ws_roundtrip(&mut client, "query binding-modes")["data"]["bindingModes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        ws_roundtrip(&mut client, "query app-metadata")["data"]["version"],
        concat!("motionwm-", env!("CARGO_PKG_VERSION"))
    );

    // 5. Bar click -> command focus --workspace 2 reaches runtime command channel.
    let click_resp = ws_roundtrip(&mut client, "command focus --workspace 2");
    assert_eq!(click_resp["success"], true);
    assert_eq!(
        cmd_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        CompatCommand::FocusWorkspace {
            name: "2".to_owned()
        }
    );

    // 6. Server-pushed event_subscription arrives at subscribed bar client.
    server.publish_event("workspace_activated", json!({ "workspace": "2" }));
    let push_msg = client.read().expect("read pushed event");
    let push_json: Value = serde_json::from_str(&push_msg.into_text().unwrap()).unwrap();
    assert_eq!(push_json["messageType"], "event_subscription");
    assert_eq!(push_json["subscriptionId"], sub_id);
    assert_eq!(push_json["data"]["eventType"], "workspace_activated");

    // 7. Unsubscribe cleanly.
    let unsub_resp = ws_roundtrip(&mut client, &format!("unsub --id {sub_id}"));
    assert_eq!(unsub_resp["success"], true);
    drop(client);
    drop(server);
}

#[test]
fn hex_border_color_converts_to_win32_bgr_colorref() {
    // #ceb8f8 -> R=0xce, G=0xb8, B=0xf8 -> COLORREF 0x00f8b8ce
    assert_eq!(parse_hex_color_colorref("#ceb8f8"), Some(0x00f8_b8ce));
    // #47434f -> R=0x47, G=0x43, B=0x4f -> COLORREF 0x004f4347
    assert_eq!(parse_hex_color_colorref("#47434f"), Some(0x004f_4347));
    assert_eq!(parse_hex_color_colorref("ceb8f8"), None);
    assert_eq!(parse_hex_color_colorref("#zzzzzz"), None);
    assert_eq!(parse_hex_color_colorref("#aé123"), None);
    assert_eq!(parse_hex_color_colorref("#+1abcd"), None);
}

#[test]
fn builtin_rules_exclude_yasb_and_zebar_bars() {
    let engine = RuleEngine::default();
    for bar_proc in ["yasb", "zebar", "caelestia-shell", "Wincast"] {
        assert_eq!(
            engine.evaluate(&WindowIdentity {
                process_name: bar_proc.to_owned(),
                ..Default::default()
            }),
            WindowRuleAction::Ignore,
            "bar process {bar_proc} must be ignored by default"
        );
    }
}

#[test]
fn compat_command_parser_covers_bar_actions() {
    assert_eq!(
        parse_compat_command(&["focus", "--workspace", "3"]),
        Some(CompatCommand::FocusWorkspace {
            name: "3".to_owned()
        })
    );
    assert_eq!(
        parse_compat_command(&["focus", "--next-workspace"]),
        Some(CompatCommand::Direct(ManagerCommand::StepWorkspace {
            monitor: None,
            forward: true,
            takes_window: false,
        }))
    );
    assert_eq!(
        parse_compat_command(&["focus", "--toggle-floating"]),
        Some(CompatCommand::Direct(ManagerCommand::ToggleFocusFloating))
    );
    assert_eq!(
        parse_compat_command(&["resize", "--width", "step"]),
        Some(CompatCommand::ResizeStep {
            axis: motionwm::layout::ResizeAxis::Width,
            grow: true,
        })
    );
    assert_eq!(
        parse_compat_command(&["resize", "--height", "-step"]),
        Some(CompatCommand::ResizeStep {
            axis: motionwm::layout::ResizeAxis::Height,
            grow: false,
        })
    );
    assert_eq!(
        parse_compat_command(&["toggle-tiling-direction"]),
        Some(CompatCommand::ToggleTilingDirection)
    );
    assert_eq!(
        parse_compat_command(&["wm-toggle-pause"]),
        Some(CompatCommand::TogglePause)
    );
    assert_eq!(
        parse_compat_command(&["toggle-overview"]),
        Some(CompatCommand::ToggleOverview)
    );
    assert_eq!(
        parse_compat_command(&["toggle-taskbar"]),
        Some(CompatCommand::ToggleTaskbar)
    );
    assert_eq!(parse_compat_command(&["unknown"]), None);
}

#[cfg(windows)]
#[test]
fn readonly_window_enumeration_succeeds_without_mutating_desktop() {
    let backend = motionwm::win32::Win32Backend::new();
    let windows = backend.enumerate_manageable_windows();
    // Read-only enumeration should succeed and never return invalid zero HWNDs.
    assert!(
        windows
            .iter()
            .all(|w| w.fingerprint.hwnd != 0 && w.fingerprint.pid != 0)
    );
}

#[test]
fn recording_controls_are_not_workspace_tiles() {
    let rules = RuleEngine::default();
    for (process, class) in [
        ("SnippingTool", "RecordingToolbar"),
        ("chrome", "tooltips_class32"),
    ] {
        assert_eq!(
            rules.evaluate(&WindowIdentity {
                process_name: process.into(),
                class_name: class.into(),
                is_popup: true,
                ..Default::default()
            }),
            WindowRuleAction::Ignore
        );
    }
}

#[test]
fn websocket_server_delivers_live_window_title_updates_to_bar_clients() {
    let mut model = WorkspaceModel::new(dual_specs(), 1).unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(HandleFingerprint {
                hwnd: 0x5101,
                pid: 201,
            }),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        1,
    )
    .unwrap();
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(HandleFingerprint {
                hwnd: 0x5102,
                pid: 202,
            }),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        2,
    )
    .unwrap();

    let snapshot_with_titles = |t1: &str, t2: &str| {
        BarStateSnapshot::from_model(&model, false, &|id| match id {
            WindowId(1) => Some(BarWindowMeta {
                process_name: "chrome".to_owned(),
                class_name: "Chrome_WidgetWin_1".to_owned(),
                title: t1.to_owned(),
            }),
            WindowId(2) => Some(BarWindowMeta {
                process_name: "Spotify".to_owned(),
                class_name: "Chrome_WidgetWin_1".to_owned(),
                title: t2.to_owned(),
            }),
            _ => None,
        })
    };

    let server = CompatWsServer::start(
        "127.0.0.1:0",
        snapshot_with_titles("New Tab - Google Chrome", "Spotify"),
        None,
    )
    .expect("start compat ws server");
    let url = format!("ws://{}", server.local_addr());
    let (mut client, _) =
        connect(bar_request(&url, server.session_token())).expect("connect bar client");

    let sub_resp = ws_roundtrip(&mut client, "sub -e focus_changed workspace_updated");
    assert_eq!(sub_resp["success"], true);

    let focused_before = ws_roundtrip(&mut client, "query focused");
    assert_eq!(focused_before["data"]["focused"]["title"], "Spotify");

    server.update_snapshot(snapshot_with_titles(
        "New Tab - Google Chrome",
        "Artist - New Track",
    ));
    server.publish_event("focus_changed", json!({}));

    let push1: Value = serde_json::from_str(
        &client
            .read()
            .expect("read focus_changed")
            .into_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(push1["messageType"], "event_subscription");
    assert_eq!(push1["data"]["eventType"], "focus_changed");

    let focused_after = ws_roundtrip(&mut client, "query focused");
    assert_eq!(
        focused_after["data"]["focused"]["title"],
        "Artist - New Track"
    );

    server.update_snapshot(snapshot_with_titles(
        "MotionWM PR - Google Chrome",
        "Artist - New Track",
    ));
    server.publish_event("workspace_updated", json!({}));

    let push2: Value = serde_json::from_str(
        &client
            .read()
            .expect("read workspace_updated")
            .into_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(push2["messageType"], "event_subscription");
    assert_eq!(push2["data"]["eventType"], "workspace_updated");

    let windows = ws_roundtrip(&mut client, "query windows");
    let win_list = windows["data"]["windows"].as_array().unwrap();
    assert_eq!(win_list.len(), 2);
    assert_eq!(win_list[0]["title"], "MotionWM PR - Google Chrome");
    assert_eq!(win_list[1]["title"], "Artist - New Track");
}

#[cfg(windows)]
#[test]
fn live_win32_window_title_and_cloak_state_reflect_real_hwnd_changes() {
    use motionwm::win32::{CloakState, PlatformBackend, Win32Backend};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;
    use windows::core::PCWSTR;

    let dummy = motionwm::win32::events::SystemEventWindow::create()
        .expect("create hidden dummy popup hwnd");
    let raw = dummy.raw_handle();
    let hwnd = HWND(raw as *mut _);
    let backend = Win32Backend::new();

    assert_eq!(Win32Backend::window_title(0), None);
    assert_eq!(backend.cloak_state(0), None);

    assert_eq!(Win32Backend::window_title(raw), Some(String::new()));

    for expected in ["Initial Tab - Chrome", "Updated Track — Spotify", ""] {
        let wide: Vec<u16> = expected.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { SetWindowTextW(hwnd, PCWSTR(wide.as_ptr())) }.expect("SetWindowTextW");
        assert_eq!(Win32Backend::window_title(raw).as_deref(), Some(expected));
    }

    assert_eq!(backend.cloak_state(raw), Some(CloakState::NONE));
    assert!(backend.is_uncloaked(raw));

    let cloak_on: u32 = 1;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&cloak_on as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .expect("enable DWMWA_CLOAK");
    assert_eq!(
        backend.cloak_state(raw),
        Some(CloakState {
            app: true,
            shell: false,
            inherited: false,
        })
    );
    assert!(!backend.is_uncloaked(raw));

    let cloak_off: u32 = 0;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&cloak_off as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .expect("disable DWMWA_CLOAK");
    assert_eq!(backend.cloak_state(raw), Some(CloakState::NONE));
    assert!(backend.is_uncloaked(raw));
}

#[test]
fn appearance_query_exposes_theme_stacked_borders_and_stack_bar_customization() {
    use motionwm::config::MotionConfig;
    use motionwm::layout::Direction;

    let mut config = MotionConfig::default();
    config.appearance.focused_border_hex = "#111111".into();
    config.appearance.unfocused_border_hex = "#222222".into();
    config.appearance.stacked_focused_border_hex = Some("#333333".into());
    config.appearance.light_focused_border_hex = Some("#444444".into());
    config.appearance.light_stacked_focused_border_hex = Some("#555555".into());
    config.appearance.border_width = 4;
    config.appearance.border_radius = Some(10);
    config.appearance.stack_bar_height = 34;
    config.appearance.stack_bar_bg_hex = "#101010".into();
    config.appearance.light_stack_bar_bg_hex = Some("#eeeeee".into());
    config.appearance.stack_bar_rounded = false;

    let mut model = WorkspaceModel::new(dual_specs(), 0).unwrap();
    model.configure_profiles(&config, true);
    model
        .open_window(WindowId(1), None, Some(0), Some(1), None)
        .unwrap();
    model
        .open_window(WindowId(2), None, Some(0), Some(1), None)
        .unwrap();
    model.stack(Direction::Left).unwrap();
    // Monitor 0 in `dual_specs()` is 120 DPI (125%), so 34 logical px -> 43 physical px.
    assert_eq!(model.stack_bar_height(WindowId(2)), 43);

    let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
    let server = CompatWsServer::start("127.0.0.1:0", snap, None).expect("start ws");
    server.set_appearance(&config.appearance);

    let url = format!("ws://{}", server.local_addr());
    let (mut client, _) = connect(bar_request(&url, server.session_token())).expect("connect");

    let dark = ws_roundtrip(&mut client, "query appearance");
    assert_eq!(dark["data"]["bordersEnabled"], true);
    assert_eq!(dark["data"]["borderWidth"], 4);
    assert_eq!(dark["data"]["borderRadius"], 10);
    assert_eq!(dark["data"]["isLightTheme"], false);
    assert_eq!(dark["data"]["focusedBorder"], "#111111");
    assert_eq!(dark["data"]["stackedFocusedBorder"], "#333333");
    assert_eq!(dark["data"]["stackBarHeight"], 34);
    assert_eq!(dark["data"]["stackBarBg"], "#101010");
    assert_eq!(dark["data"]["stackBarRounded"], false);

    config.appearance.windows_light_theme = true;
    server.set_appearance(&config.appearance);
    let light = ws_roundtrip(&mut client, "query appearance");
    assert_eq!(light["data"]["isLightTheme"], true);
    assert_eq!(light["data"]["focusedBorder"], "#444444");
    assert_eq!(light["data"]["stackedFocusedBorder"], "#555555");
    assert_eq!(light["data"]["stackBarBg"], "#eeeeee");
}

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

    let (mut client, _) = connect(&url).expect("connect bar websocket client");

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
        "motionwm-0.1.0"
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
        Some(CompatCommand::FocusNextWorkspace)
    );
    assert_eq!(
        parse_compat_command(&["toggle-tiling-direction"]),
        Some(CompatCommand::ToggleTilingDirection)
    );
    assert_eq!(
        parse_compat_command(&["wm-toggle-pause"]),
        Some(CompatCommand::TogglePause)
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

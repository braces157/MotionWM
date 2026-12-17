use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::handshake::server::{Request, Response};
use tungstenite::http::{StatusCode, header::AUTHORIZATION};
use tungstenite::{Message, accept_hdr};

#[cfg(windows)]
mod peer;

use crate::layout::{Direction, MAX_LOCAL_WORKSPACES, Rect, ResizeAxis, SplitAxis, WindowId};
use crate::model::{LayoutMode, WindowMode, WorkspaceModel};

/// Commands sent from external bars (YASB, Caelestia, Zebar, custom bars) over WebSocket.
#[derive(Clone, Eq, PartialEq, Debug)]
pub enum CompatCommand {
    Direct(crate::commands::ManagerCommand),
    SendToWorkspace {
        name: String,
    },
    FocusWorkspace {
        name: String,
    },
    FocusNextWorkspace,
    FocusPrevWorkspace,
    MoveToWorkspace {
        name: String,
    },
    ToggleTilingDirection,
    SetLayout(LayoutMode),
    CycleLayout {
        reverse: bool,
    },
    MoveDirection(Direction),
    FocusDirection(Direction),
    Resize {
        axis: ResizeAxis,
        delta_percent: i32,
    },
    ToggleFloating,
    ToggleFullscreen,
    ToggleMinimized,
    TogglePause,
    ReloadConfig,
    Redraw,
    Exit,
}

#[derive(Clone, Debug)]
pub struct BarWindowMeta {
    pub process_name: String,
    pub class_name: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct BarWindow {
    pub id: String,
    pub window_id: WindowId,
    pub handle: isize,
    pub rect: Rect,
    pub has_focus: bool,
    pub stack: Vec<String>,
    pub stack_bar_height: i32,
    pub is_visible: bool,
    pub state_type: &'static str,
    pub process_name: String,
    pub class_name: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct BarWorkspace {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub monitor_index: usize,
    pub local_index: u8,
    pub rect: Rect,
    pub is_displayed: bool,
    pub has_focus: bool,
    pub tiling_direction: &'static str,
    pub layout: LayoutMode,
    pub windows: Vec<BarWindow>,
}

#[derive(Clone, Debug)]
pub struct BarMonitor {
    pub id: String,
    pub device_name: String,
    pub monitor_rect: Rect,
    pub work_rect: Rect,
    pub scale_factor: f64,
    pub has_focus: bool,
    pub max_workspaces: usize,
    pub workspaces: Vec<BarWorkspace>,
}

/// Immutable snapshot of MotionWM state serialized for GlazeWM v3 compatible bars.
#[derive(Clone, Default, Debug)]
pub struct BarStateSnapshot {
    pub paused: bool,
    pub custom_mode: Option<String>,
    pub in_resize_mode: bool,
    pub monitors: Vec<BarMonitor>,
}

impl BarStateSnapshot {
    pub fn from_model(
        model: &WorkspaceModel,
        in_resize_mode: bool,
        meta_lookup: &dyn Fn(WindowId) -> Option<BarWindowMeta>,
    ) -> Self {
        let mut visible = Vec::new();
        model.collect_visible_placements(&mut visible);

        let focused_mon = model.focused_monitor();
        let focused_win = model.focused_window();
        let mut monitors = Vec::with_capacity(model.monitor_count());

        for m_idx in 0..model.monitor_count() {
            let Some(spec) = model.monitor_spec(m_idx) else {
                continue;
            };
            let usable = model.monitor_usable_rect(m_idx).unwrap_or(spec.work_rect);
            let active_ws = model.active_workspace(m_idx).unwrap_or(1);
            let open_ws = model.open_workspace_count(m_idx);
            let max_ws = model.max_workspaces(m_idx).max(1);
            let mut workspaces = Vec::with_capacity(open_ws);

            for ws_num in 1..=(open_ws as u8) {
                let is_displayed = active_ws == ws_num;
                let ws_has_focus = m_idx == focused_mon && is_displayed;
                let global_num = m_idx * MAX_LOCAL_WORKSPACES + ws_num as usize;

                let mut ws_windows = Vec::new();
                for managed in model.all_windows() {
                    if managed.monitor != m_idx || managed.workspace != ws_num {
                        continue;
                    }
                    let stack = model.stack_members(managed.id).unwrap_or_default();
                    let rect = visible
                        .iter()
                        .find(|p| p.window == stack.first().copied().unwrap_or(managed.id))
                        .map_or(usable, |p| p.rect);
                    let state_type = match managed.mode {
                        WindowMode::Tiling => "tiling",
                        WindowMode::Floating { .. } => "floating",
                        WindowMode::Fullscreen { .. } | WindowMode::NativeFullscreen { .. } => {
                            "fullscreen"
                        }
                        WindowMode::Minimized { .. } => "minimized",
                    };
                    let meta = meta_lookup(managed.id);
                    ws_windows.push(BarWindow {
                        id: format!("win-{}", managed.id.0),
                        window_id: managed.id,
                        handle: managed.handle.map_or(0, |h| h.hwnd),
                        rect,
                        has_focus: focused_win == Some(managed.id) && ws_has_focus,
                        stack_bar_height: model.stack_bar_height(managed.id),
                        is_visible: visible.iter().any(|p| p.window == managed.id),
                        stack: stack.iter().map(|id| format!("win-{}", id.0)).collect(),
                        state_type,
                        process_name: meta
                            .as_ref()
                            .map_or_else(String::new, |m| m.process_name.clone()),
                        class_name: meta
                            .as_ref()
                            .map_or_else(String::new, |m| m.class_name.clone()),
                        title: meta.map_or_else(String::new, |m| m.title),
                    });
                }
                ws_windows.sort_by_key(|w| w.window_id.0);

                let layout = model
                    .workspace_layout_mode(m_idx, ws_num)
                    .expect("valid workspace");
                workspaces.push(BarWorkspace {
                    id: format!("ws-{m_idx}-{ws_num}"),
                    name: global_num.to_string(),
                    display_name: model
                        .workspace_name(m_idx, ws_num)
                        .map_or_else(|| ws_num.to_string(), str::to_owned),
                    monitor_index: m_idx,
                    local_index: ws_num,
                    rect: usable,
                    is_displayed,
                    has_focus: ws_has_focus,
                    layout,
                    tiling_direction: match layout.axis() {
                        SplitAxis::Horizontal => "horizontal",
                        SplitAxis::Vertical => "vertical",
                    },
                    windows: ws_windows,
                });
            }

            monitors.push(BarMonitor {
                id: format!("mon-{m_idx}"),
                device_name: spec.id.clone(),
                monitor_rect: spec.monitor_rect,
                work_rect: spec.work_rect,
                scale_factor: (spec.dpi as f64) / 96.0,
                has_focus: m_idx == focused_mon,
                max_workspaces: max_ws,
                workspaces,
            });
        }

        Self {
            custom_mode: None,
            paused: model.is_paused(),
            in_resize_mode,
            monitors,
        }
    }

    pub fn monitors_json(&self) -> Value {
        let monitors: Vec<Value> = self.monitors.iter().map(monitor_to_json).collect();
        json!({ "monitors": monitors })
    }

    pub fn workspaces_json(&self) -> Value {
        let workspaces: Vec<Value> = self
            .monitors
            .iter()
            .flat_map(|m| m.workspaces.iter())
            .map(workspace_to_json)
            .collect();
        json!({ "workspaces": workspaces })
    }

    pub fn windows_json(&self) -> Value {
        let windows: Vec<Value> = self
            .monitors
            .iter()
            .flat_map(|m| m.workspaces.iter())
            .flat_map(|w| w.windows.iter())
            .map(window_to_json)
            .collect();
        json!({ "windows": windows })
    }

    pub fn focused_json(&self) -> Value {
        for m in &self.monitors {
            for ws in &m.workspaces {
                if let Some(win) = ws.windows.iter().find(|w| w.has_focus) {
                    return json!({ "focused": window_to_json(win) });
                }
            }
        }
        for m in &self.monitors {
            if let Some(ws) = m.workspaces.iter().find(|w| w.has_focus) {
                return json!({ "focused": workspace_to_json(ws) });
            }
        }
        json!({ "focused": Value::Null })
    }

    pub fn binding_modes_json(&self) -> Value {
        let modes = if self.in_resize_mode {
            vec![json!({
                "name": "resize",
                "displayName": "Resize"
            })]
        } else if let Some(name) = &self.custom_mode {
            vec![json!({"name":name,"displayName":name})]
        } else {
            Vec::new()
        };
        json!({ "bindingModes": modes })
    }

    pub fn tiling_direction_json(&self) -> Value {
        let dir = self
            .monitors
            .iter()
            .flat_map(|m| m.workspaces.iter())
            .find(|w| w.has_focus)
            .map_or("horizontal", |w| w.tiling_direction);
        json!({ "tilingDirection": dir })
    }

    /// Resolves a workspace `name` (either global stride-based name or local `1..=max`) to `(monitor_idx, local_ws)`.
    pub fn resolve_workspace_name(&self, name: &str) -> Option<(usize, u8)> {
        for m in &self.monitors {
            for ws in &m.workspaces {
                if ws.name == name {
                    return Some((ws.monitor_index, ws.local_index));
                }
            }
        }
        if let Ok(num) = name.parse::<usize>()
            && num >= 1
        {
            let focused_mon = self.monitors.iter().position(|m| m.has_focus).unwrap_or(0);
            let focused_max = self
                .monitors
                .get(focused_mon)
                .map_or(MAX_LOCAL_WORKSPACES, |m| m.max_workspaces);
            if num <= focused_max {
                return Some((focused_mon, num as u8));
            }
            for (m_idx, m) in self.monitors.iter().enumerate() {
                let base = m_idx * MAX_LOCAL_WORKSPACES;
                if num > base && num <= base + m.max_workspaces {
                    return Some((m_idx, (num - base) as u8));
                }
            }
        }
        None
    }
}

fn window_to_json(w: &BarWindow) -> Value {
    json!({
        "type": "window",
        "id": w.id,
        "handle": w.handle,
        "x": w.rect.x,
        "y": w.rect.y,
        "width": w.rect.width,
        "height": w.rect.height,
        "hasFocus": w.has_focus,
        "activeDrag": Value::Null,
        "state": { "type": w.state_type },
        "stack": w.stack, "isVisible":w.is_visible,"stackBarHeight":w.stack_bar_height,
        "isStackActive": w.stack.first().is_none_or(|id| id==&w.id),
        "processName": w.process_name,
        "className": w.class_name,
        "title": w.title,
    })
}

fn workspace_to_json(ws: &BarWorkspace) -> Value {
    let children: Vec<Value> = ws.windows.iter().map(window_to_json).collect();
    json!({
        "type": "workspace",
        "id": ws.id,
        "name": ws.name,
        "displayName": ws.display_name,
        "x": ws.rect.x,
        "y": ws.rect.y,
        "width": ws.rect.width,
        "height": ws.rect.height,
        "isDisplayed": ws.is_displayed,
        "hasFocus": ws.has_focus,
        "tilingDirection": ws.tiling_direction,
        "layout": ws.layout,
        "children": children,
    })
}

fn monitor_to_json(m: &BarMonitor) -> Value {
    let children: Vec<Value> = m.workspaces.iter().map(workspace_to_json).collect();
    json!({
        "type": "monitor",
        "id": m.id,
        "deviceName": m.device_name,
        "x": m.monitor_rect.x,
        "y": m.monitor_rect.y,
        "width": m.monitor_rect.width,
        "height": m.monitor_rect.height,
        "scaleFactor": m.scale_factor,
        "hasFocus": m.has_focus,
        "tilingSize": Value::Null,
        "workingRect": {
            "left": m.work_rect.left(),
            "top": m.work_rect.top(),
            "right": m.work_rect.right(),
            "bottom": m.work_rect.bottom(),
        },
        "children": children,
    })
}

struct Subscriber {
    subscription_id: String,
    events: HashSet<String>,
    tx: Sender<String>,
}

struct SharedHub {
    bearer: String,
    #[cfg(windows)]
    trusted_clients: Vec<std::path::PathBuf>,
    appearance: RwLock<Value>,
    snapshot: RwLock<BarStateSnapshot>,
    subscribers: Mutex<Vec<Subscriber>>,
    cmd_tx: Option<Sender<CompatCommand>>,
    wake: Box<dyn Fn() + Send + Sync>,
    next_sub_id: AtomicU64,
    shutdown: AtomicBool,
}

/// GlazeWM v3 compatible WebSocket IPC server for YASB, Caelestia, Zebar, and custom bars.
/// Runs strictly on background threads off the animation frame path.
pub struct CompatWsServer {
    local_addr: SocketAddr,
    hub: Arc<SharedHub>,
    accept_thread: Option<JoinHandle<()>>,
}

impl CompatWsServer {
    pub fn start(
        bind_addr: &str,
        initial_state: BarStateSnapshot,
        cmd_tx: Option<Sender<CompatCommand>>,
    ) -> Result<Self, String> {
        Self::start_with_wake(bind_addr, initial_state, cmd_tx, &[], || {})
    }

    pub fn start_with_wake(
        bind_addr: &str,
        initial_state: BarStateSnapshot,
        cmd_tx: Option<Sender<CompatCommand>>,
        trusted_clients: &[std::path::PathBuf],
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let bind_addr: SocketAddr = bind_addr
            .parse()
            .map_err(|_| "expected a loopback address")?;
        if !bind_addr.ip().is_loopback() {
            return Err("bar server requires a loopback address".into());
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| format!("bar session key: {e}"))?;
        let bearer = crate::hex_bytes(&key);
        #[cfg(not(windows))]
        if !trusted_clients.is_empty() {
            return Err("executable path grants require Windows".into());
        }
        let listener =
            TcpListener::bind(bind_addr).map_err(|e| format!("WebSocket bind {bind_addr}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("WebSocket local_addr: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;

        let hub = Arc::new(SharedHub {
            bearer,
            #[cfg(windows)]
            trusted_clients: trusted_clients.to_vec(),
            appearance: RwLock::new(Value::Null),
            snapshot: RwLock::new(initial_state),
            subscribers: Mutex::new(Vec::new()),
            cmd_tx,
            wake: Box::new(wake),
            next_sub_id: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
        });

        let accept_hub = Arc::clone(&hub);
        let accept_thread = thread::Builder::new()
            .name("motionwm-bar-ws-accept".to_owned())
            .spawn(move || {
                while !accept_hub.shutdown.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let client_hub = Arc::clone(&accept_hub);
                            let _ = thread::Builder::new()
                                .name("motionwm-bar-ws-client".to_owned())
                                .spawn(move || handle_client(stream, client_hub));
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("spawn ws accept thread: {e}"))?;

        Ok(Self {
            local_addr,
            hub,
            accept_thread: Some(accept_thread),
        })
    }

    /// Share only with the child bar process, never via the URL or command line.
    pub fn session_token(&self) -> &str {
        &self.hub.bearer
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn set_appearance(&self, a: &crate::config::AppearanceSection) {
        if let Ok(mut value) = self.hub.appearance.write() {
            *value = json!({"stackTabs":a.stack_tabs,"borderWidth":a.border_width,"focusedBorder":a.focused_border_hex,"unfocusedBorder":a.unfocused_border_hex});
        }
    }
    pub fn update_snapshot(&self, snapshot: BarStateSnapshot) {
        if let Ok(mut guard) = self.hub.snapshot.write() {
            *guard = snapshot;
        }
    }

    /// Broadcasts a GlazeWM-compatible `event_subscription` payload to all matching bar clients.
    pub fn publish_event(&self, event_type: &str, mut data: Value) {
        if let Some(obj) = data.as_object_mut() {
            obj.insert("eventType".to_owned(), Value::String(event_type.to_owned()));
        } else {
            data = json!({ "eventType": event_type });
        }

        if let Ok(mut subs) = self.hub.subscribers.lock() {
            subs.retain(|sub| {
                let interested = sub.events.contains("all") || sub.events.contains(event_type);
                if !interested {
                    return true;
                }
                let frame = json!({
                    "messageType": "event_subscription",
                    "subscriptionId": sub.subscription_id,
                    "data": data,
                    "error": Value::Null,
                    "success": true,
                })
                .to_string();
                sub.tx.send(frame).is_ok()
            });
        }
    }
}

impl Drop for CompatWsServer {
    fn drop(&mut self) {
        self.publish_event("application_exiting", json!({}));
        self.hub.shutdown.store(true, Ordering::Release);
        if let Ok(mut subs) = self.hub.subscribers.lock() {
            subs.clear();
        }
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn handle_client(stream: TcpStream, hub: Arc<SharedHub>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    #[cfg(windows)]
    let trusted_peer =
        !hub.trusted_clients.is_empty() && peer::trusted(&stream, &hub.trusted_clients);
    #[cfg(not(windows))]
    let trusted_peer = false;
    let authorize = |request: &Request, response: Response| {
        let authorized = request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.strip_prefix("Bearer "))
            .is_some_and(|token| token == hub.bearer);
        if authorized || trusted_peer {
            Ok(response)
        } else {
            Err(tungstenite::http::Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(None)
                .expect("valid unauthorized response"))
        }
    };
    let Ok(mut ws) = accept_hdr(stream, authorize) else {
        return;
    };

    let _ = ws
        .get_mut()
        .set_read_timeout(Some(Duration::from_millis(50)));
    let (tx, rx) = mpsc::channel::<String>();
    let mut owned_sub_ids: Vec<String> = Vec::new();

    while !hub.shutdown.load(Ordering::Acquire) {
        // Flush any queued subscription push events to this bar client.
        loop {
            match rx.try_recv() {
                Ok(payload) => {
                    if ws.send(Message::Text(payload.into())).is_err() {
                        cleanup_client_subs(&hub, &owned_sub_ids);
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    cleanup_client_subs(&hub, &owned_sub_ids);
                    return;
                }
            }
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                let response = process_client_message(text.trim(), &hub, &tx, &mut owned_sub_ids);
                if ws.send(Message::Text(response.into())).is_err() {
                    break;
                }
            }
            Ok(Message::Ping(payload)) => {
                if ws.send(Message::Pong(payload)).is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(ref io_err))
                if matches!(
                    io_err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }

    cleanup_client_subs(&hub, &owned_sub_ids);
}

fn cleanup_client_subs(hub: &SharedHub, sub_ids: &[String]) {
    if sub_ids.is_empty() {
        return;
    }
    if let Ok(mut subs) = hub.subscribers.lock() {
        subs.retain(|s| !sub_ids.contains(&s.subscription_id));
    }
}

fn process_client_message(
    raw: &str,
    hub: &SharedHub,
    tx: &Sender<String>,
    owned_sub_ids: &mut Vec<String>,
) -> String {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() {
        return client_error(raw, "empty message");
    }

    match tokens[0] {
        "sub" => {
            let mut events = HashSet::new();
            let mut i = 1;
            while i < tokens.len() {
                if tokens[i] == "-e" || tokens[i] == "--events" {
                    i += 1;
                    while i < tokens.len() && !tokens[i].starts_with('-') {
                        events.insert(tokens[i].to_owned());
                        i += 1;
                    }
                } else {
                    events.insert(tokens[i].to_owned());
                    i += 1;
                }
            }
            if events.is_empty() {
                events.insert("all".to_owned());
            }
            let sub_id = format!("sub-{}", hub.next_sub_id.fetch_add(1, Ordering::Relaxed));
            if let Ok(mut subs) = hub.subscribers.lock() {
                subs.push(Subscriber {
                    subscription_id: sub_id.clone(),
                    events,
                    tx: tx.clone(),
                });
            }
            owned_sub_ids.push(sub_id.clone());
            client_ok(raw, json!({ "subscriptionId": sub_id }))
        }
        "unsub" => {
            if let Some(pos) = tokens.iter().position(|&t| t == "--id")
                && let Some(&id) = tokens.get(pos + 1)
            {
                if !owned_sub_ids.iter().any(|s| s == id) {
                    return client_error(raw, "unknown subscription");
                }
                if let Ok(mut subs) = hub.subscribers.lock() {
                    subs.retain(|s| s.subscription_id != id);
                }
                owned_sub_ids.retain(|s| s != id);
                return client_ok(raw, Value::Null);
            }
            client_error(raw, "unsub requires --id <subscriptionId>")
        }
        "query" => {
            let Some(&what) = tokens.get(1) else {
                return client_error(raw, "query requires target");
            };
            let snap = hub
                .snapshot
                .read()
                .expect("bar snapshot lock poisoned")
                .clone();
            match what {
                "appearance" => client_ok(raw, hub.appearance.read().unwrap().clone()),
                "monitors" => client_ok(raw, snap.monitors_json()),
                "workspaces" => client_ok(raw, snap.workspaces_json()),
                "windows" => client_ok(raw, snap.windows_json()),
                "focused" => client_ok(raw, snap.focused_json()),
                "paused" => client_ok(raw, json!(snap.paused)),
                "tiling-direction" => client_ok(raw, snap.tiling_direction_json()),
                "binding-modes" => client_ok(raw, snap.binding_modes_json()),
                "app-metadata" => client_ok(raw, json!({ "version": "motionwm-0.1.0" })),
                other => client_error(raw, &format!("unsupported query '{other}'")),
            }
        }
        "command" | "c" => match parse_compat_command(&tokens[1..]) {
            Some(cmd) => {
                if let Some(sender) = &hub.cmd_tx {
                    if sender.send(cmd).is_err() {
                        return client_error(raw, "session shutting down");
                    }
                    (hub.wake)();
                }
                client_ok(raw, Value::Null)
            }
            None => client_error(raw, &format!("unsupported command '{raw}'")),
        },
        other => client_error(raw, &format!("unknown message verb '{other}'")),
    }
}

pub fn parse_compat_command(args: &[&str]) -> Option<CompatCommand> {
    use crate::commands::ManagerCommand as M;
    use CompatCommand::Direct;
    match args {
        ["move-workspace", "--monitor", n] => Some(Direct(M::MoveWorkspace {
            monitor: n.parse().ok()?,
        })),
        ["save-layout"] => Some(Direct(M::SaveLayout)),
        ["load-layout"] => Some(Direct(M::LoadLayout)),
        [
            verb @ ("send" | "move" | "focus"),
            "--workspace",
            n,
            "--monitor",
            m,
        ]
        | [
            verb @ ("send" | "move" | "focus"),
            "--monitor",
            m,
            "--workspace",
            n,
        ] => {
            let monitor = Some(m.parse().ok()?);
            let workspace = n
                .parse::<u8>()
                .ok()
                .filter(|&n| (1..=MAX_LOCAL_WORKSPACES).contains(&usize::from(n)))?;
            Some(Direct(match *verb {
                "send" => M::SendToWorkspace { monitor, workspace },
                "move" => M::MoveAndFollow {
                    window: None,
                    monitor,
                    workspace,
                },
                _ => M::SwitchWorkspace { monitor, workspace },
            }))
        }
        ["send", "--workspace", name] => Some(CompatCommand::SendToWorkspace {
            name: (*name).to_owned(),
        }),
        ["focus", "--window", id] => Some(Direct(M::FocusWindow {
            window: WindowId(id.strip_prefix("win-")?.parse().ok()?),
        })),
        ["focus", "--recent-workspace"] => Some(Direct(M::RecentWorkspace)),
        ["layout", "auto"] => Some(Direct(M::Layout(None))),
        ["stack", "--direction", dir] => {
            Some(Direct(M::Stack(serde_json::from_value(json!(dir)).ok()?)))
        }
        ["swap", "--direction", dir] => Some(Direct(M::SwapDirection {
            direction: serde_json::from_value(json!(dir)).ok()?,
        })),
        ["cycle-stack", "next" | "previous"] => Some(Direct(M::CycleStack {
            reverse: args[1] == "previous",
        })),
        ["unstack"] => Some(Direct(M::Unstack)),
        ["preselect", "cancel"] => Some(Direct(M::Preselect(None))),
        ["preselect", dir] => Some(Direct(M::Preselect(Some(
            serde_json::from_value(json!(dir)).ok()?,
        )))),
        ["focus", "--workspace", name] => Some(CompatCommand::FocusWorkspace {
            name: (*name).to_owned(),
        }),
        ["focus", "--next-workspace"] | ["focus", "--next-active-workspace"] => {
            Some(CompatCommand::FocusNextWorkspace)
        }
        ["focus", "--prev-workspace"] | ["focus", "--prev-active-workspace"] => {
            Some(CompatCommand::FocusPrevWorkspace)
        }
        ["move", "--workspace", name] => Some(CompatCommand::MoveToWorkspace {
            name: (*name).to_owned(),
        }),
        ["layout", "next" | "previous"] => Some(CompatCommand::CycleLayout {
            reverse: args[1] == "previous",
        }),
        ["layout", name] => serde_json::from_value(json!(name))
            .ok()
            .map(CompatCommand::SetLayout),
        ["move", "--direction", dir] => serde_json::from_value(json!(dir))
            .ok()
            .map(CompatCommand::MoveDirection),
        ["focus", "--direction", dir] => serde_json::from_value(json!(dir))
            .ok()
            .map(CompatCommand::FocusDirection),
        ["resize", "--width", raw] => {
            parse_resize_pct(raw).map(|delta_percent| CompatCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent,
            })
        }
        ["resize", "--height", raw] => {
            parse_resize_pct(raw).map(|delta_percent| CompatCommand::Resize {
                axis: ResizeAxis::Height,
                delta_percent,
            })
        }
        ["toggle-tiling-direction"] => Some(CompatCommand::ToggleTilingDirection),
        ["toggle-floating"] => Some(CompatCommand::ToggleFloating),
        ["toggle-fullscreen"] => Some(CompatCommand::ToggleFullscreen),
        ["toggle-minimized"] => Some(CompatCommand::ToggleMinimized),
        ["wm-toggle-pause"] => Some(CompatCommand::TogglePause),
        ["wm-reload-config"] => Some(CompatCommand::ReloadConfig),
        ["wm-redraw"] => Some(CompatCommand::Redraw),
        ["wm-exit"] => Some(CompatCommand::Exit),
        _ => None,
    }
}

fn parse_resize_pct(raw: &str) -> Option<i32> {
    let trimmed = raw.strip_suffix('%').unwrap_or(raw);
    let val: i32 = trimmed.parse().ok()?;
    (val != 0 && (-50..=50).contains(&val)).then_some(val)
}

fn client_ok(client_message: &str, data: Value) -> String {
    json!({
        "messageType": "client_response",
        "clientMessage": client_message,
        "data": data,
        "error": Value::Null,
        "success": true,
    })
    .to_string()
}

fn client_error(client_message: &str, error: &str) -> String {
    json!({
        "messageType": "client_response",
        "clientMessage": client_message,
        "data": Value::Null,
        "error": error,
        "success": false,
    })
    .to_string()
}

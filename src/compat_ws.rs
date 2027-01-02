use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::handshake::server::{Request, Response};
use tungstenite::http::{StatusCode, header::AUTHORIZATION};
use tungstenite::{Message, accept_hdr};

#[cfg(windows)]
mod peer;

use crate::layout::{Direction, MAX_LOCAL_WORKSPACES, Rect, ResizeAxis, SplitAxis, WindowId};
use crate::model::{ColumnChange, LayoutMode, WindowMode, WorkspaceModel};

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
    ResizePx {
        axis: ResizeAxis,
        delta_px: i32,
    },
    ResizeStep {
        axis: ResizeAxis,
        grow: bool,
    },
    CycleSize {
        axis: ResizeAxis,
        reverse: bool,
    },
    ToggleFloating,
    TogglePin,
    ToggleScratchpad {
        name: Option<String>,
    },
    MoveToScratchpad,
    CycleScratchpad {
        reverse: bool,
    },
    ToggleSpecialWorkspace,
    MoveToSpecialWorkspace,
    ToggleFullscreen,
    ToggleMinimized,
    TogglePause,
    ReloadConfig,
    ReloadApp,
    Redraw,
    /// All workspaces at once, or back to one.
    ToggleOverview,
    /// Open EasyMotion jump labels across visible windows.
    JumpWindow,
    /// Open or step the live App Switcher.
    Switcher {
        reverse: bool,
        scope: Option<crate::config::SwitcherScope>,
    },
    /// Show or hide the Windows taskbar.
    ToggleTaskbar,
    /// Gracefully close the focused window (`None`) or a specific managed window (`Some(id)`).
    CloseWindow {
        window: Option<WindowId>,
    },
    DisableBindingMode {
        name: String,
    },
    /// A focused-container command guarded by the subject container ID that was
    /// explicitly supplied via `--id` / `--subject-container-id` at receipt time.
    WithSubject {
        subject_id: String,
        command: Box<CompatCommand>,
    },
    Exit,
}

/// Verified host process identity for a connected external `trusted_clients` bar.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct BarHostId {
    pub pid: u32,
    pub creation_time: u64,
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
    pub parent_id: String,
    pub window_id: WindowId,
    pub handle: isize,
    pub rect: Rect,
    pub has_focus: bool,
    pub stack: Vec<String>,
    pub stack_bar_height: i32,
    pub is_visible: bool,
    pub is_pinned: bool,
    pub is_fake_fullscreen: bool,
    pub window_tag_mask: u16,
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
    pub tag_bit: u16,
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
    pub dpi: u32,
    pub scale_factor: f64,
    pub has_focus: bool,
    pub max_workspaces: usize,
    pub is_tag_mode: bool,
    pub tag_mask: u16,
    pub primary_tag: u8,
    pub workspaces: Vec<BarWorkspace>,
}

/// Immutable snapshot of MotionWM state serialized for GlazeWM v3 compatible bars.
#[derive(Clone, Default, Debug)]
pub struct BarStateSnapshot {
    pub paused: bool,
    pub custom_mode: Option<String>,
    pub in_resize_mode: bool,
    pub scratchpad_count: usize,
    pub special_workspace_open: Option<usize>,
    pub special_workspace_count: usize,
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
            let is_tag_mode = model.is_tag_mode(m_idx);
            let view_mask = model.tag_view_mask(m_idx);
            let primary_tag = model.primary_tag(m_idx).unwrap_or(active_ws);
            let tag_mask_bits = view_mask.map_or(1u16 << active_ws.saturating_sub(1), |m| m.bits());
            let mut workspaces = Vec::with_capacity(open_ws);

            for ws_num in 1..=(open_ws as u8) {
                let is_displayed = view_mask.map_or(active_ws == ws_num, |m| m.contains(ws_num));
                let ws_has_focus = m_idx == focused_mon
                    && if is_tag_mode {
                        primary_tag == ws_num
                    } else {
                        is_displayed
                    };
                let global_num = m_idx * MAX_LOCAL_WORKSPACES + ws_num as usize;
                let ws_id = format!("ws-{m_idx}-{ws_num}");

                let mut ws_windows = Vec::new();
                for managed in model.all_windows() {
                    if managed.monitor != m_idx || model.is_scratchpad_hidden(managed.id) {
                        continue;
                    }
                    let win_tags = model.window_tags(managed.id);
                    let in_special = model.is_in_special_workspace(managed.id);
                    let belongs = if is_tag_mode {
                        win_tags.is_some_and(|m| m.contains(ws_num))
                            || (model.is_pinned(managed.id) && ws_num == primary_tag)
                            || (in_special && managed.workspace == ws_num)
                    } else {
                        managed.workspace == ws_num
                    };
                    if !belongs {
                        continue;
                    }
                    let stack = model.tab_members(managed.id);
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
                    let win_has_focus = if focused_win == Some(managed.id) && m_idx == focused_mon {
                        if is_tag_mode {
                            if in_special {
                                ws_num == managed.workspace
                            } else if win_tags.is_some_and(|m| m.contains(primary_tag))
                                || model.is_pinned(managed.id)
                            {
                                ws_num == primary_tag
                            } else if let (Some(vm), Some(wt)) = (view_mask, win_tags) {
                                crate::model::TagMask::from_bits(vm.bits() & wt.bits())
                                    .is_some_and(|shared| shared.first_tag() == ws_num)
                            } else {
                                ws_has_focus
                            }
                        } else {
                            ws_has_focus
                        }
                    } else {
                        false
                    };
                    let window_tag_mask =
                        win_tags.map_or(1u16 << managed.workspace.saturating_sub(1), |m| m.bits());
                    let meta = meta_lookup(managed.id);
                    ws_windows.push(BarWindow {
                        id: format!("win-{}", managed.id.0),
                        parent_id: ws_id.clone(),
                        window_id: managed.id,
                        handle: managed.handle.map_or(0, |h| h.hwnd),
                        rect,
                        has_focus: win_has_focus,
                        stack_bar_height: model.stack_bar_height(managed.id),
                        is_visible: visible.iter().any(|p| p.window == managed.id),
                        is_pinned: model.has_pinned_state(managed.id),
                        is_fake_fullscreen: model.is_fake_fullscreen(managed.id),
                        window_tag_mask,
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
                    id: ws_id,
                    name: global_num.to_string(),
                    display_name: model
                        .workspace_name(m_idx, ws_num)
                        .map_or_else(|| ws_num.to_string(), str::to_owned),
                    monitor_index: m_idx,
                    local_index: ws_num,
                    tag_bit: 1u16 << ws_num.saturating_sub(1),
                    rect: usable,
                    is_displayed,
                    has_focus: ws_has_focus,
                    layout,
                    tiling_direction: match model.tiling_axis(m_idx, ws_num).unwrap_or_default() {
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
                dpi: spec.dpi,
                scale_factor: (spec.dpi as f64) / 96.0,
                has_focus: m_idx == focused_mon,
                max_workspaces: max_ws,
                is_tag_mode,
                tag_mask: tag_mask_bits,
                primary_tag,
                workspaces,
            });
        }

        Self {
            custom_mode: None,
            paused: model.is_paused(),
            in_resize_mode,
            scratchpad_count: model.unnamed_scratchpad_count(),
            special_workspace_open: model.special_workspace_open_monitor(),
            special_workspace_count: model.special_workspace_count(),
            monitors,
        }
    }

    pub fn monitors_json(&self) -> Value {
        let monitors: Vec<Value> = self.monitors.iter().map(monitor_to_json).collect();
        json!({ "monitors": monitors })
    }

    pub fn scratchpad_json(&self) -> Value {
        json!({
            "scratchpadCount": self.scratchpad_count,
            "specialWorkspaceOpen": self.special_workspace_open.map(|m| format!("mon-{m}")),
            "specialWorkspaceCount": self.special_workspace_count,
        })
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
        let mut best: Vec<(bool, bool, &BarWindow)> = Vec::new();
        for m in &self.monitors {
            for ws in &m.workspaces {
                for w in &ws.windows {
                    if let Some(existing) = best
                        .iter_mut()
                        .find(|(_, _, cur)| cur.window_id == w.window_id)
                    {
                        if (w.has_focus, ws.is_displayed) > (existing.0, existing.1) {
                            *existing = (w.has_focus, ws.is_displayed, w);
                        }
                    } else {
                        best.push((w.has_focus, ws.is_displayed, w));
                    }
                }
            }
        }
        let windows: Vec<Value> = best
            .into_iter()
            .map(|(_, _, w)| window_to_json(w))
            .collect();
        json!({ "windows": windows })
    }

    pub fn window_json(&self, window_id: WindowId) -> Option<Value> {
        self.monitors
            .iter()
            .flat_map(|m| m.workspaces.iter())
            .flat_map(|ws| {
                ws.windows
                    .iter()
                    .filter(|w| w.window_id == window_id)
                    .map(move |w| (w.has_focus, ws.is_displayed, w))
            })
            .reduce(|best, candidate| {
                if (candidate.0, candidate.1) > (best.0, best.1) {
                    candidate
                } else {
                    best
                }
            })
            .map(|(_, _, w)| window_to_json(w))
    }

    pub fn workspace_json_for_window(&self, window_id: WindowId) -> Option<Value> {
        self.monitors
            .iter()
            .flat_map(|m| m.workspaces.iter())
            .filter_map(|ws| {
                let win = ws.windows.iter().find(|w| w.window_id == window_id)?;
                Some((win.has_focus, ws.is_displayed, ws))
            })
            .reduce(|best, candidate| {
                if (candidate.0, candidate.1) > (best.0, best.1) {
                    candidate
                } else {
                    best
                }
            })
            .map(|(_, _, ws)| workspace_to_json(ws))
    }

    pub fn monitor_json(&self, monitor_index: usize) -> Option<Value> {
        self.monitors.get(monitor_index).map(monitor_to_json)
    }

    pub fn workspace_json(&self, monitor_index: usize, local_ws: u8) -> Option<Value> {
        self.monitors
            .get(monitor_index)?
            .workspaces
            .iter()
            .find(|ws| ws.local_index == local_ws)
            .map(workspace_to_json)
    }

    pub fn is_focused_container(&self, id: &str) -> bool {
        self.monitors.iter().any(|m| {
            (m.has_focus && m.id == id)
                || m.workspaces.iter().any(|ws| {
                    (ws.has_focus && ws.id == id)
                        || ws.windows.iter().any(|w| w.has_focus && w.id == id)
                })
        })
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

    pub fn focused_event_json(&self) -> Value {
        let focused = self
            .focused_json()
            .get_mut("focused")
            .map(Value::take)
            .unwrap_or(Value::Null);
        json!({ "focusedContainer": focused })
    }

    fn binding_modes_list(&self) -> Vec<Value> {
        if self.in_resize_mode {
            vec![json!({
                "name": "resize",
                "displayName": "Resize",
                "keybindings": [],
            })]
        } else if let Some(name) = &self.custom_mode {
            vec![json!({
                "name": name,
                "displayName": name,
                "keybindings": [],
            })]
        } else {
            Vec::new()
        }
    }

    pub fn binding_modes_json(&self) -> Value {
        json!({ "bindingModes": self.binding_modes_list() })
    }

    pub fn binding_modes_event_json(&self) -> Value {
        json!({ "newBindingModes": self.binding_modes_list() })
    }

    fn focused_workspace(&self) -> Option<&BarWorkspace> {
        self.monitors
            .iter()
            .flat_map(|m| m.workspaces.iter())
            .find(|w| w.has_focus)
    }

    fn focused_or_active_workspace(&self) -> Option<&BarWorkspace> {
        self.focused_workspace().or_else(|| {
            self.monitors
                .iter()
                .flat_map(|m| m.workspaces.iter())
                .find(|w| w.is_displayed)
        })
    }

    pub fn tiling_direction_json(&self) -> Value {
        let ws = self.focused_workspace();
        let dir = ws.map_or("horizontal", |w| w.tiling_direction);
        let container = ws.map_or(Value::Null, workspace_to_json);
        json!({
            "tilingDirection": dir,
            "directionContainer": container,
        })
    }

    pub fn tiling_direction_event_json(&self) -> Value {
        let ws = self.focused_workspace();
        let dir = ws.map_or("horizontal", |w| w.tiling_direction);
        let container = ws.map_or(Value::Null, workspace_to_json);
        json!({
            "newTilingDirection": dir,
            "directionContainer": container,
        })
    }

    pub fn event_payload(&self, event_type: &str) -> Value {
        match event_type {
            "binding_modes_changed" => self.binding_modes_event_json(),
            "tiling_direction_changed" => self.tiling_direction_event_json(),
            "focus_changed" | "focused_container_moved" => self.focused_event_json(),
            "pause_changed" => json!({ "isPaused": self.paused }),
            "workspace_activated" => json!({
                "activatedWorkspace": self
                    .focused_or_active_workspace()
                    .map_or(Value::Null, workspace_to_json),
            }),
            "workspace_updated" => json!({
                "updatedWorkspace": self
                    .focused_or_active_workspace()
                    .map_or(Value::Null, workspace_to_json),
            }),
            "monitor_updated" => json!({
                "updatedMonitor": self
                    .monitors
                    .iter()
                    .find(|m| m.has_focus)
                    .map_or(Value::Null, monitor_to_json),
            }),
            _ => json!({}),
        }
    }

    /// Resolves a workspace `name` (either global stride-based name, local `1..=max`, or custom display name) to `(monitor_idx, local_ws)`.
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
        for m in &self.monitors {
            for ws in &m.workspaces {
                if ws.display_name == name {
                    return Some((ws.monitor_index, ws.local_index));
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
        "parentId": w.parent_id,
        "handle": w.handle,
        "x": w.rect.x,
        "y": w.rect.y,
        "width": w.rect.width,
        "height": w.rect.height,
        "hasFocus": w.has_focus,
        "displayState": if w.is_visible { "shown" } else { "hidden" },
        "activeDrag": Value::Null,
        "state": { "type": w.state_type },
        "stack": w.stack, "isVisible":w.is_visible,"isPinned":w.is_pinned,"isFakeFullscreen":w.is_fake_fullscreen,"windowTagMask":w.window_tag_mask,"stackBarHeight":w.stack_bar_height,
        "isStackActive": w.stack.first().is_none_or(|id| id==&w.id),
        "processName": w.process_name,
        "className": w.class_name,
        "title": w.title,
    })
}

fn workspace_to_json(ws: &BarWorkspace) -> Value {
    let children: Vec<Value> = ws.windows.iter().map(window_to_json).collect();
    let mut child_focus_order: Vec<&str> = Vec::with_capacity(ws.windows.len());
    for w in &ws.windows {
        if w.has_focus {
            child_focus_order.push(&w.id);
        }
    }
    for w in &ws.windows {
        if !w.has_focus {
            child_focus_order.push(&w.id);
        }
    }
    json!({
        "type": "workspace",
        "id": ws.id,
        "parentId": format!("mon-{}", ws.monitor_index),
        "name": ws.name,
        "displayName": ws.display_name,
        "x": ws.rect.x,
        "y": ws.rect.y,
        "width": ws.rect.width,
        "height": ws.rect.height,
        "isDisplayed": ws.is_displayed,
        "hasFocus": ws.has_focus,
        "tagBit": ws.tag_bit,
        "tilingDirection": ws.tiling_direction,
        "layout": ws.layout,
        "childFocusOrder": child_focus_order,
        "children": children,
    })
}

fn monitor_to_json(m: &BarMonitor) -> Value {
    let children: Vec<Value> = m.workspaces.iter().map(workspace_to_json).collect();
    let mut child_focus_order: Vec<&str> = Vec::with_capacity(m.workspaces.len());
    for ws in &m.workspaces {
        if ws.has_focus {
            child_focus_order.push(&ws.id);
        }
    }
    for ws in &m.workspaces {
        if ws.is_displayed && !ws.has_focus {
            child_focus_order.push(&ws.id);
        }
    }
    for ws in &m.workspaces {
        if !ws.is_displayed && !ws.has_focus {
            child_focus_order.push(&ws.id);
        }
    }
    json!({
        "type": "monitor",
        "id": m.id,
        "parentId": "root",
        "handle": 0,
        "deviceName": m.device_name,
        "devicePath": Value::Null,
        "hardwareId": Value::Null,
        "dpi": m.dpi,
        "x": m.monitor_rect.x,
        "y": m.monitor_rect.y,
        "width": m.monitor_rect.width,
        "height": m.monitor_rect.height,
        "scaleFactor": m.scale_factor,
        "hasFocus": m.has_focus,
        "isTagMode": m.is_tag_mode,
        "tagMask": m.tag_mask,
        "primaryTag": m.primary_tag,
        "workingRect": {
            "left": m.work_rect.left(),
            "top": m.work_rect.top(),
            "right": m.work_rect.right(),
            "bottom": m.work_rect.bottom(),
        },
        "childFocusOrder": child_focus_order,
        "children": children,
    })
}

#[cfg(windows)]
mod events {
    use std::net::TcpStream;
    use std::os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Networking::WinSock::{
        FD_CLOSE, FD_READ, FD_WRITE, SOCKET, WSA_INFINITE, WSA_WAIT_FAILED, WSACloseEvent,
        WSACreateEvent, WSAEVENT, WSAEnumNetworkEvents, WSAEventSelect, WSANETWORKEVENTS,
        WSAWaitForMultipleEvents,
    };
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};

    pub(super) struct WakeEvent(OwnedHandle);

    impl WakeEvent {
        pub(super) fn new() -> windows::core::Result<Self> {
            // Transfer the newly created event to OwnedHandle for cross-thread use.
            unsafe {
                let handle = CreateEventW(None, true, false, None)?;
                Ok(Self(OwnedHandle::from_raw_handle(handle.0)))
            }
        }

        pub(super) fn signal(&self) {
            let _ = unsafe { SetEvent(HANDLE(self.0.as_raw_handle())) };
        }

        pub(super) fn reset(&self) {
            let _ = unsafe { ResetEvent(HANDLE(self.0.as_raw_handle())) };
        }
    }

    pub(super) struct SocketEvent {
        socket: SOCKET,
        event: WSAEVENT,
    }

    impl SocketEvent {
        // The guard must drop before the WebSocket that owns the socket.
        pub(super) fn register(stream: &TcpStream) -> Option<Self> {
            let guard = Self {
                socket: SOCKET(stream.as_raw_socket() as usize),
                event: unsafe { WSACreateEvent() }.ok()?,
            };
            // FD_WRITE resumes tungstenite's buffered writes after WouldBlock.
            let mask = (FD_READ | FD_CLOSE | FD_WRITE) as i32;
            (unsafe { WSAEventSelect(guard.socket, Some(guard.event), mask) } == 0).then_some(guard)
        }

        pub(super) fn wait(&self, wake: &WakeEvent, saw_close: &mut bool) -> bool {
            let mut events = WSANETWORKEVENTS::default();
            if unsafe { WSAEnumNetworkEvents(self.socket, self.event, &mut events) } != 0 {
                return false;
            }
            if events.lNetworkEvents & FD_CLOSE as i32 != 0 {
                *saw_close = true;
            }
            // Read again if data arrived between WouldBlock and clearing the event.
            if events.lNetworkEvents & (FD_READ | FD_WRITE) as i32 != 0 {
                return true;
            }
            if *saw_close {
                return false;
            }
            let handles = [HANDLE(self.event.0 as _), HANDLE(wake.0.as_raw_handle())];
            unsafe {
                WSAWaitForMultipleEvents(&handles, false, WSA_INFINITE, false).0 != WSA_WAIT_FAILED
            }
        }
    }

    impl Drop for SocketEvent {
        fn drop(&mut self) {
            unsafe {
                let _ = WSAEventSelect(self.socket, None, 0);
                let _ = WSACloseEvent(self.event);
            }
        }
    }
}

#[cfg(windows)]
use events::{SocketEvent, WakeEvent};

#[derive(Clone)]
struct Client {
    tx: Sender<String>,
    #[cfg(windows)]
    wake: Arc<WakeEvent>,
}

struct Subscriber {
    subscription_id: String,
    events: HashSet<String>,
    client: Client,
}

struct SharedHub {
    bearer: String,
    #[cfg(windows)]
    trusted_clients: Vec<std::path::PathBuf>,
    appearance: RwLock<Value>,
    snapshot: RwLock<Arc<BarStateSnapshot>>,
    #[cfg(windows)]
    clients: Mutex<Vec<Arc<WakeEvent>>>,
    subscribers: Mutex<Vec<Subscriber>>,
    cmd_tx: Option<Sender<CompatCommand>>,
    wake: Box<dyn Fn() + Send + Sync>,
    next_sub_id: AtomicU64,
    /// Host identities (PID + creation time) of connected external bar clients
    /// authorized via `trusted_clients`.
    external_hosts: Mutex<Vec<BarHostId>>,
    /// When the last client that quit did so.
    left_at: Mutex<Option<Instant>>,
    shutdown: AtomicBool,
}

/// GlazeWM v3 compatible WebSocket IPC server for YASB, Caelestia, Zebar, and custom bars.
/// Runs strictly on background threads off the animation frame path.
pub struct CompatWsServer {
    local_addr: SocketAddr,
    hub: Arc<SharedHub>,
    accept_thread: Option<JoinHandle<()>>,
}

/// Serializes `AppearanceSection` to the GlazeWM/MotionWM bar JSON shape.
pub fn appearance_json(a: &crate::config::AppearanceSection) -> Value {
    let bar = a.active_stack_bar_colors();
    let focused = a.active_border_hex(true, false);
    let unfocused = a.active_border_hex(false, false);
    let stacked_focused = a.active_border_hex(true, true);
    let stacked_unfocused = a.active_border_hex(false, true);
    json!({
        "bordersEnabled": a.borders_enabled,
        "focusedBorderEnabled": a.focused_border_enabled,
        "unfocusedBorderEnabled": a.unfocused_border_enabled,
        "stackTabs": a.stack_tabs,
        "borderWidth": a.border_width,
        "roundedCorners": a.rounded_corners,
        "borderRadius": a.effective_border_radius_logical_px(),
        "isLightTheme": a.windows_light_theme,
        "focusedBorder": focused,
        "unfocusedBorder": unfocused,
        "stackedFocusedBorder": stacked_focused,
        "stackedUnfocusedBorder": stacked_unfocused,
        "stackBarHeight": a.stack_bar_height,
        "stackBarBg": bar.bg,
        "stackBarActiveBg": bar.active_bg,
        "stackBarHoverBg": bar.hover_bg,
        "stackBarText": bar.text,
        "stackBarActiveText": bar.active_text,
        "stackBarIndicator": bar.indicator,
        "stackBarRounded": a.stack_bar_rounded,
    })
}

/// Evaluates a read-only query target (shared between GlazeWM v3 WebSocket and `motionwm query` CLI).
/// Supports standard GlazeWM targets plus MangoWM/`mmsg`-friendly aliases (`version`, `clients`,
/// `focusing-client`, `tags`).
pub fn query_snapshot_json(
    target: &str,
    snapshot: &BarStateSnapshot,
    appearance: &crate::config::AppearanceSection,
) -> Result<Value, String> {
    match target {
        "appearance" => Ok(appearance_json(appearance)),
        "monitors" | "all-monitors" => Ok(snapshot.monitors_json()),
        "workspaces" | "tags" => Ok(snapshot.workspaces_json()),
        "windows" | "clients" | "all-clients" => Ok(snapshot.windows_json()),
        "focused" | "focusing-client" => Ok(snapshot.focused_json()),
        "paused" => Ok(json!({ "paused": snapshot.paused })),
        "tiling-direction" => Ok(snapshot.tiling_direction_json()),
        "binding-modes" => Ok(snapshot.binding_modes_json()),
        "scratchpad" => Ok(snapshot.scratchpad_json()),
        "app-metadata" | "version" => Ok(json!({
            "version": concat!("motionwm-", env!("CARGO_PKG_VERSION")),
        })),
        other => Err(format!("unsupported query '{other}'")),
    }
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

        let hub = Arc::new(SharedHub {
            bearer,
            #[cfg(windows)]
            trusted_clients: trusted_clients.to_vec(),
            appearance: RwLock::new(Value::Null),
            snapshot: RwLock::new(Arc::new(initial_state)),
            #[cfg(windows)]
            clients: Mutex::new(Vec::new()),
            subscribers: Mutex::new(Vec::new()),
            cmd_tx,
            wake: Box::new(wake),
            next_sub_id: AtomicU64::new(1),
            external_hosts: Mutex::new(Vec::new()),
            left_at: Mutex::new(None),
            shutdown: AtomicBool::new(false),
        });

        let accept_hub = Arc::clone(&hub);
        let accept_thread = thread::Builder::new()
            .name("motionwm-bar-ws-accept".to_owned())
            .spawn(move || {
                while !accept_hub.shutdown.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            if accept_hub.shutdown.load(Ordering::Acquire) {
                                break;
                            }
                            let client_hub = Arc::clone(&accept_hub);
                            let _ = thread::Builder::new()
                                .name("motionwm-bar-ws-client".to_owned())
                                .spawn(move || handle_client(stream, client_hub));
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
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

    /// When a bar has quit or lost its connection, most recently.
    pub fn last_client_left(&self) -> Option<Instant> {
        *self.hub.left_at.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether at least one external `trusted_clients` bar is currently connected.
    pub fn has_external_client(&self) -> bool {
        !self
            .hub
            .external_hosts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    }

    /// Sorted, deduplicated host identities of currently connected `trusted_clients` bars.
    pub fn connected_bar_hosts(&self) -> Vec<BarHostId> {
        let mut hosts = self
            .hub
            .external_hosts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        hosts.sort_unstable();
        hosts.dedup();
        hosts
    }

    /// Sorted, deduplicated host PIDs of currently connected `trusted_clients` bars.
    pub fn connected_bar_pids(&self) -> Vec<u32> {
        let mut pids: Vec<u32> = self
            .connected_bar_hosts()
            .into_iter()
            .map(|h| h.pid)
            .collect();
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    pub fn set_appearance(&self, a: &crate::config::AppearanceSection) {
        if let Ok(mut value) = self.hub.appearance.write() {
            *value = appearance_json(a);
        }
    }
    pub fn update_snapshot(&self, snapshot: BarStateSnapshot) {
        if let Ok(mut guard) = self.hub.snapshot.write() {
            *guard = Arc::new(snapshot);
        }
    }

    /// Broadcasts a GlazeWM-compatible `event_subscription` payload to all matching bar clients.
    pub fn publish_event(&self, event_type: &str, mut data: Value) {
        if let Some(obj) = data.as_object_mut() {
            obj.insert("eventType".to_owned(), Value::String(event_type.to_owned()));
        } else {
            data = json!({ "eventType": event_type });
        }

        let recipients: Vec<_> = {
            let Ok(subs) = self.hub.subscribers.lock() else {
                return;
            };
            subs.iter()
                .filter(|sub| sub.events.contains("all") || sub.events.contains(event_type))
                .map(|sub| (sub.client.clone(), sub.subscription_id.clone()))
                .collect()
        };
        let mut dead_ids = Vec::new();
        for (client, id) in recipients {
            let frame = json!({
                "messageType": "event_subscription",
                "subscriptionId": id,
                "data": data,
                "error": Value::Null,
                "success": true,
            })
            .to_string();
            if client.tx.send(frame).is_ok() {
                #[cfg(windows)]
                client.wake.signal();
            } else {
                dead_ids.push(id);
            }
        }
        if !dead_ids.is_empty()
            && let Ok(mut subs) = self.hub.subscribers.lock()
        {
            subs.retain(|s| !dead_ids.contains(&s.subscription_id));
        }
    }
}

impl Drop for CompatWsServer {
    fn drop(&mut self) {
        self.publish_event("application_exiting", json!({}));
        self.hub.shutdown.store(true, Ordering::Release);
        #[cfg(windows)]
        if let Ok(clients) = self.hub.clients.lock() {
            for wake in clients.iter() {
                wake.signal();
            }
        }
        let woke = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(50)).is_ok();
        if let Ok(mut subs) = self.hub.subscribers.lock() {
            subs.clear();
        }
        if woke && let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

struct ExternalClientGuard {
    hub: Arc<SharedHub>,
    host: BarHostId,
}

impl ExternalClientGuard {
    fn enter(hub: Arc<SharedHub>, host: BarHostId) -> Self {
        hub.external_hosts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(host);
        (hub.wake)();
        Self { hub, host }
    }
}

impl Drop for ExternalClientGuard {
    fn drop(&mut self) {
        let mut hosts = self
            .hub
            .external_hosts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(pos) = hosts.iter().position(|&h| h == self.host) {
            hosts.swap_remove(pos);
        }
        drop(hosts);
        *self.hub.left_at.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
        (self.hub.wake)();
    }
}

fn handle_client(stream: TcpStream, hub: Arc<SharedHub>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    #[cfg(windows)]
    let trusted_host = if hub.trusted_clients.is_empty() {
        None
    } else {
        peer::trusted(&stream, &hub.trusted_clients)
    };
    #[cfg(not(windows))]
    let trusted_host: Option<BarHostId> = None;
    let external_host = std::cell::Cell::new(None);
    let authorize = |request: &Request, response: Response| {
        let authorized = request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.strip_prefix("Bearer "))
            .is_some_and(|token| token == hub.bearer);
        if authorized {
            Ok(response)
        } else if let Some(host) = trusted_host {
            external_host.set(Some(host));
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
    let _external_guard = external_host
        .get()
        .map(|host| ExternalClientGuard::enter(Arc::clone(&hub), host));

    let _ = ws.get_ref().set_nodelay(true);
    #[cfg(windows)]
    let Some(socket_event) = SocketEvent::register(ws.get_ref()) else {
        return;
    };
    #[cfg(windows)]
    let Ok(wake) = WakeEvent::new().map(Arc::new) else {
        return;
    };
    #[cfg(windows)]
    hub.clients
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Arc::clone(&wake));
    #[cfg(not(windows))]
    let _ = ws
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(50)));

    let (tx, rx) = mpsc::channel::<String>();
    let client = Client {
        tx,
        #[cfg(windows)]
        wake,
    };
    let mut owned_sub_ids = Vec::new();
    #[cfg(windows)]
    let mut saw_close = false;

    'client: loop {
        // Reset before draining. A concurrent send is either drained or leaves
        // the manual-reset event signaled through the next wait.
        #[cfg(windows)]
        client.wake.reset();
        for payload in rx.try_iter() {
            if write_failed(ws.send(Message::Text(payload.into()))) {
                break 'client;
            }
        }
        if hub.shutdown.load(Ordering::Acquire) || write_failed(ws.flush()) {
            break;
        }

        loop {
            let reply = match ws.read() {
                Ok(Message::Text(text)) => {
                    let response =
                        process_client_message(text.trim(), &hub, &client, &mut owned_sub_ids);
                    Some(Message::Text(response.into()))
                }
                Ok(Message::Ping(payload)) => Some(Message::Pong(payload)),
                Ok(Message::Close(_)) => {
                    let _ = ws.flush();
                    break 'client;
                }
                Ok(_) => None,
                Err(tungstenite::Error::Io(err))
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(_) => break 'client,
            };
            if let Some(message) = reply
                && write_failed(ws.send(message))
            {
                break 'client;
            }
            if hub.shutdown.load(Ordering::Acquire) || cfg!(not(windows)) {
                break;
            }
        }
        #[cfg(windows)]
        if !hub.shutdown.load(Ordering::Acquire) && !socket_event.wait(&client.wake, &mut saw_close)
        {
            break;
        }
    }

    #[cfg(windows)]
    hub.clients
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|wake| !Arc::ptr_eq(wake, &client.wake));
    cleanup_client_subs(&hub, &owned_sub_ids);
    *hub.left_at.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
}

// Tungstenite retains partially written frames until the next flush.
fn write_failed(result: tungstenite::Result<()>) -> bool {
    match result {
        Ok(()) => false,
        Err(tungstenite::Error::Io(err)) => err.kind() != std::io::ErrorKind::WouldBlock,
        Err(_) => true,
    }
}

fn cleanup_client_subs(hub: &SharedHub, sub_ids: &[String]) {
    if sub_ids.is_empty() {
        return;
    }
    if let Ok(mut subs) = hub.subscribers.lock() {
        subs.retain(|s| !sub_ids.contains(&s.subscription_id));
    }
}

fn split_ipc_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) if ch == '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            Some(_) => current.push(ch),
            None if ch.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_token = true;
            }
            None => {
                current.push(ch);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

fn process_client_message(
    raw: &str,
    hub: &SharedHub,
    client: &Client,
    owned_sub_ids: &mut Vec<String>,
) -> String {
    let owned_tokens = split_ipc_tokens(raw);
    let tokens: Vec<&str> = owned_tokens.iter().map(String::as_str).collect();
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
                    client: client.clone(),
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
            if what == "appearance" {
                return client_ok(raw, hub.appearance.read().unwrap().clone());
            }
            let snapshot = {
                let guard = hub.snapshot.read().expect("bar snapshot lock poisoned");
                Arc::clone(&guard)
            };
            match query_snapshot_json(
                what,
                &snapshot,
                &crate::config::AppearanceSection::default(),
            ) {
                Ok(data) => client_ok(raw, data),
                Err(msg) => client_error(raw, &msg),
            }
        }
        "command" | "c" => {
            let mut cmd_args = &tokens[1..];
            let mut subject_id: Option<&str> = None;
            if let ["--id" | "--subject-container-id", id, rest @ ..] = cmd_args {
                subject_id = Some(*id);
                cmd_args = rest;
            }
            match parse_compat_command(cmd_args) {
                Some(cmd) => {
                    let queued = if let Some(id) = subject_id
                        && cmd.targets_focused_container()
                    {
                        let snap = hub.snapshot.read().expect("bar snapshot lock poisoned");
                        if !snap.is_focused_container(id) {
                            return client_error(
                                raw,
                                &format!(
                                    "subject container '{id}' is not focused; targeting non-focused containers is not supported"
                                ),
                            );
                        }
                        CompatCommand::WithSubject {
                            subject_id: id.to_owned(),
                            command: Box::new(cmd),
                        }
                    } else {
                        cmd
                    };
                    if let Some(sender) = &hub.cmd_tx {
                        if sender.send(queued).is_err() {
                            return client_error(raw, "session shutting down");
                        }
                        (hub.wake)();
                    }
                    client_ok(raw, json!({ "subjectContainerId": subject_id }))
                }
                None => client_error(raw, &format!("unsupported command '{raw}'")),
            }
        }
        other => client_error(raw, &format!("unknown message verb '{other}'")),
    }
}

impl CompatCommand {
    /// Unwraps an explicit `--id` / `--subject-container-id` guard if present.
    pub fn into_subject_and_command(self) -> (Option<String>, Self) {
        match self {
            Self::WithSubject {
                subject_id,
                command,
            } => (Some(subject_id), *command),
            other => (None, other),
        }
    }

    /// Whether executing this command mutates or targets the currently focused container
    /// (rather than being global or explicitly targeting a workspace/window by name/id).
    pub fn targets_focused_container(&self) -> bool {
        use crate::commands::ManagerCommand as M;
        match self {
            Self::WithSubject { command, .. } => command.targets_focused_container(),
            other => !matches!(
                other,
                Self::FocusWorkspace { .. }
                    | Self::TogglePause
                    | Self::ReloadConfig
                    | Self::ReloadApp
                    | Self::Redraw
                    | Self::ToggleOverview
                    | Self::ToggleTaskbar
                    | Self::CloseWindow { window: Some(_) }
                    | Self::DisableBindingMode { .. }
                    | Self::Exit
                    | Self::Direct(
                        M::FocusWindow { .. }
                            | M::SwitchWorkspace { .. }
                            | M::RecentWorkspace
                            | M::ViewTag { .. }
                            | M::ViewAllTags { .. }
                            | M::ToggleViewTag { .. }
                            | M::RecentTagView
                            | M::StepWorkspace {
                                takes_window: false,
                                ..
                            }
                            | M::TargetMonitor {
                                action: crate::commands::MonitorAction::Focus,
                                ..
                            }
                            | M::SaveLayout
                            | M::LoadLayout,
                    )
            ),
        }
    }
}

pub fn parse_compat_command(args: &[&str]) -> Option<CompatCommand> {
    use crate::commands::ManagerCommand as M;
    use CompatCommand::Direct;
    match args {
        ["move-workspace", "--monitor", n] => Some(Direct(M::MoveWorkspace {
            monitor: n.parse().ok()?,
        })),
        [verb @ ("send" | "move" | "focus"), "--monitor", m] => {
            use crate::commands::{MonitorAction, MonitorTarget};
            let action = match *verb {
                "send" => MonitorAction::Send,
                "move" => MonitorAction::MoveAndFollow,
                _ => MonitorAction::Focus,
            };
            Some(Direct(M::TargetMonitor {
                target: MonitorTarget::Index(m.parse().ok()?),
                action,
            }))
        }
        [
            verb @ ("send" | "move" | "focus"),
            step @ ("--next-monitor" | "--prev-monitor" | "--previous-monitor"),
        ] => {
            use crate::commands::{MonitorAction, MonitorTarget};
            let action = match *verb {
                "send" => MonitorAction::Send,
                "move" => MonitorAction::MoveAndFollow,
                _ => MonitorAction::Focus,
            };
            Some(Direct(M::TargetMonitor {
                target: MonitorTarget::Step {
                    forward: *step == "--next-monitor",
                },
                action,
            }))
        }
        [
            verb @ ("send" | "move" | "focus"),
            "--monitor-direction",
            dir,
        ] => {
            use crate::commands::{MonitorAction, MonitorTarget};
            let action = match *verb {
                "send" => MonitorAction::Send,
                "move" => MonitorAction::MoveAndFollow,
                _ => MonitorAction::Focus,
            };
            Some(Direct(M::TargetMonitor {
                target: MonitorTarget::Direction(serde_json::from_value(json!(dir)).ok()?),
                action,
            }))
        }
        ["swap-master"] => Some(Direct(M::SwapMaster)),
        ["save-layout"] => Some(Direct(M::SaveLayout)),
        ["load-layout"] => Some(Direct(M::LoadLayout)),
        ["view-tag", "all"] | ["view-all-tags"] => Some(Direct(M::ViewAllTags { monitor: None })),
        ["view-tag", "all", "--monitor", m] | ["view-all-tags", "--monitor", m] => {
            Some(Direct(M::ViewAllTags {
                monitor: Some(m.parse().ok()?),
            }))
        }
        ["view-tag", n] | ["view-tag", "--tag", n] => Some(Direct(M::ViewTag {
            monitor: None,
            tag: parse_tag_number(n)?,
        })),
        ["view-tag", n, "--monitor", m]
        | ["view-tag", "--tag", n, "--monitor", m]
        | ["view-tag", "--monitor", m, "--tag", n] => Some(Direct(M::ViewTag {
            monitor: Some(m.parse().ok()?),
            tag: parse_tag_number(n)?,
        })),
        ["toggle-view-tag", n] | ["toggle-view-tag", "--tag", n] => {
            Some(Direct(M::ToggleViewTag {
                monitor: None,
                tag: parse_tag_number(n)?,
            }))
        }
        ["toggle-view-tag", n, "--monitor", m]
        | ["toggle-view-tag", "--tag", n, "--monitor", m]
        | ["toggle-view-tag", "--monitor", m, "--tag", n] => Some(Direct(M::ToggleViewTag {
            monitor: Some(m.parse().ok()?),
            tag: parse_tag_number(n)?,
        })),
        ["set-window-tag", "all"] | ["set-window-all-tags"] => Some(Direct(M::SetWindowAllTags)),
        ["set-window-tag", n] | ["set-window-tag", "--tag", n] => Some(Direct(M::SetWindowTag {
            monitor: None,
            tag: parse_tag_number(n)?,
        })),
        ["set-window-tag", n, "--monitor", m]
        | ["set-window-tag", "--tag", n, "--monitor", m]
        | ["set-window-tag", "--monitor", m, "--tag", n] => Some(Direct(M::SetWindowTag {
            monitor: Some(m.parse().ok()?),
            tag: parse_tag_number(n)?,
        })),
        ["toggle-window-tag", n] | ["toggle-window-tag", "--tag", n] => {
            Some(Direct(M::ToggleWindowTag {
                window: None,
                tag: parse_tag_number(n)?,
            }))
        }
        ["recent-tag-view"] => Some(Direct(M::RecentTagView)),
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
        ["focus", "--recent-window" | "--last-window"] => Some(Direct(M::FocusRecentWindow)),
        ["focus", "--next"] => Some(Direct(M::CycleFocus { reverse: false })),
        ["focus", "--prev" | "--previous"] => Some(Direct(M::CycleFocus { reverse: true })),
        ["focus", "--toggle-floating"] => Some(Direct(M::ToggleFocusFloating)),
        ["focus", "--next-floating"] => Some(Direct(M::CycleFloating { reverse: false })),
        ["focus", "--prev-floating"] => Some(Direct(M::CycleFloating { reverse: true })),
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
        [
            verb @ ("focus" | "move" | "send"),
            next @ ("--next-workspace"
            | "--next-active-workspace"
            | "--prev-workspace"
            | "--prev-active-workspace"),
        ] => Some(Direct(if *verb == "send" {
            M::SendStepWorkspace {
                monitor: None,
                forward: next.starts_with("--next"),
            }
        } else {
            M::StepWorkspace {
                monitor: None,
                forward: next.starts_with("--next"),
                takes_window: *verb == "move",
            }
        })),
        ["column", "--fill" | "--maximize"] => Some(Direct(M::Column(ColumnChange::Fill))),
        ["column", "--expand"] => Some(Direct(M::Column(ColumnChange::Expand))),
        ["column", "--center"] => Some(Direct(M::Column(ColumnChange::Center))),
        ["column", "--tabbed"] => Some(Direct(M::Column(ColumnChange::ToggleTabbed))),
        ["column", "--first"] => Some(Direct(M::Column(ColumnChange::FocusFirst))),
        ["column", "--last"] => Some(Direct(M::Column(ColumnChange::FocusLast))),
        ["column", "--move-first"] => Some(Direct(M::Column(ColumnChange::MoveFirst))),
        ["column", "--move-last"] => Some(Direct(M::Column(ColumnChange::MoveLast))),
        ["center-window" | "center-floating"] => Some(Direct(M::CenterFloating)),
        ["column", "--width", "next"] => Some(Direct(M::Column(ColumnChange::NextWidth))),
        ["column", "--width", "previous"] => Some(Direct(M::Column(ColumnChange::PreviousWidth))),
        ["column", "--width", raw] => {
            let percent: u8 = raw.strip_suffix('%').unwrap_or(raw).parse().ok()?;
            let change = ColumnChange::Width(percent);
            (10..=100)
                .contains(&percent)
                .then_some(Direct(M::Column(change)))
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
        ["resize", "--width", raw] => parse_resize_arg(ResizeAxis::Width, raw),
        ["resize", "--height", raw] => parse_resize_arg(ResizeAxis::Height, raw),
        ["toggle-tiling-direction"] => Some(CompatCommand::ToggleTilingDirection),
        ["toggle-monocle"] => Some(Direct(M::ToggleMonocle)),
        ["toggle-floating"] => Some(CompatCommand::ToggleFloating),
        ["toggle-pin"] => Some(CompatCommand::TogglePin),
        ["toggle-scratchpad"] => Some(CompatCommand::ToggleScratchpad { name: None }),
        ["toggle-scratchpad", name] => Some(CompatCommand::ToggleScratchpad {
            name: Some((*name).to_owned()),
        }),
        ["move-to-scratchpad"] => Some(CompatCommand::MoveToScratchpad),
        ["cycle-scratchpad", "next" | "previous"] => Some(CompatCommand::CycleScratchpad {
            reverse: args[1] == "previous",
        }),
        ["toggle-special-workspace"] => Some(CompatCommand::ToggleSpecialWorkspace),
        ["move-to-special-workspace"] => Some(CompatCommand::MoveToSpecialWorkspace),
        ["toggle-fullscreen"] => Some(CompatCommand::ToggleFullscreen),
        ["toggle-fake-fullscreen"] => Some(Direct(M::ToggleFakeFullscreen)),
        ["inc-nmaster"] => Some(Direct(M::AdjustMasterCount { delta: 1 })),
        ["dec-nmaster"] => Some(Direct(M::AdjustMasterCount { delta: -1 })),
        ["master", "--count", raw] => {
            if let Some(rest) = raw.strip_prefix('+') {
                let d: i8 = rest.parse().ok()?;
                (d > 0).then_some(Direct(M::AdjustMasterCount { delta: d }))
            } else if raw.starts_with('-') {
                let d: i8 = raw.parse().ok()?;
                (d < 0).then_some(Direct(M::AdjustMasterCount { delta: d }))
            } else {
                let n: u8 = raw.parse().ok()?;
                (1..=8)
                    .contains(&n)
                    .then_some(Direct(M::SetMasterCount { count: n }))
            }
        }
        ["toggle-maximize-edges" | "maximize-to-edges"] => Some(Direct(M::ToggleMaximizeEdges)),
        ["close"] => Some(CompatCommand::CloseWindow { window: None }),
        ["close", "--window", id] => Some(CompatCommand::CloseWindow {
            window: Some(WindowId(id.strip_prefix("win-")?.parse().ok()?)),
        }),
        ["close-all" | "close-workspace"] => Some(Direct(M::CloseAll)),
        ["toggle-minimized"] => Some(CompatCommand::ToggleMinimized),
        ["wm-disable-binding-mode", "--name", name] => Some(CompatCommand::DisableBindingMode {
            name: (*name).to_owned(),
        }),
        ["wm-toggle-pause"] => Some(CompatCommand::TogglePause),
        ["wm-reload-config"] => Some(CompatCommand::ReloadConfig),
        ["wm-reload-app"] => Some(CompatCommand::ReloadApp),
        ["wm-redraw"] => Some(CompatCommand::Redraw),
        ["toggle-overview"] => Some(CompatCommand::ToggleOverview),
        ["jump-window"] => Some(CompatCommand::JumpWindow),
        ["switcher"] => Some(CompatCommand::Switcher {
            reverse: false,
            scope: None,
        }),
        ["switcher", dir @ ("--next" | "--previous" | "--prev")] => Some(CompatCommand::Switcher {
            reverse: *dir != "--next",
            scope: None,
        }),
        ["switcher", "--scope", scope] => Some(CompatCommand::Switcher {
            reverse: false,
            scope: Some(parse_switcher_scope(scope)?),
        }),
        [
            "switcher",
            dir @ ("--next" | "--previous" | "--prev"),
            "--scope",
            scope,
        ]
        | [
            "switcher",
            "--scope",
            scope,
            dir @ ("--next" | "--previous" | "--prev"),
        ] => Some(CompatCommand::Switcher {
            reverse: *dir != "--next",
            scope: Some(parse_switcher_scope(scope)?),
        }),
        ["toggle-taskbar"] => Some(CompatCommand::ToggleTaskbar),
        ["wm-exit"] => Some(CompatCommand::Exit),
        _ => None,
    }
}

fn parse_tag_number(raw: &str) -> Option<u8> {
    raw.parse::<u8>()
        .ok()
        .filter(|&n| (1..=MAX_LOCAL_WORKSPACES).contains(&usize::from(n)))
}

fn parse_switcher_scope(raw: &str) -> Option<crate::config::SwitcherScope> {
    match raw.to_ascii_lowercase().as_str() {
        "all" => Some(crate::config::SwitcherScope::All),
        "monitor" => Some(crate::config::SwitcherScope::Monitor),
        "workspace" => Some(crate::config::SwitcherScope::Workspace),
        "grouped" => Some(crate::config::SwitcherScope::Grouped),
        _ => None,
    }
}

fn parse_resize_arg(axis: ResizeAxis, raw: &str) -> Option<CompatCommand> {
    match raw {
        "step" | "+step" => Some(CompatCommand::ResizeStep { axis, grow: true }),
        "-step" => Some(CompatCommand::ResizeStep { axis, grow: false }),
        "next" => Some(CompatCommand::CycleSize {
            axis,
            reverse: false,
        }),
        "previous" => Some(CompatCommand::CycleSize {
            axis,
            reverse: true,
        }),
        _ => {
            if let Some(delta_px) = parse_resize_px(raw) {
                Some(CompatCommand::ResizePx { axis, delta_px })
            } else {
                parse_resize_pct(raw).map(|delta_percent| CompatCommand::Resize {
                    axis,
                    delta_percent,
                })
            }
        }
    }
}

fn parse_resize_px(raw: &str) -> Option<i32> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 3 || !bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"px") {
        return None;
    }
    let num = &trimmed[..trimmed.len() - 2];
    let digits = num
        .strip_prefix('+')
        .or_else(|| num.strip_prefix('-'))
        .unwrap_or(num);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: i32 = num.parse().ok()?;
    (val != 0 && (-10_000..=10_000).contains(&val)).then_some(val)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::MonitorSpec;
    use std::time::Instant;
    use tungstenite::{WebSocket, client::IntoClientRequest};

    fn server() -> CompatWsServer {
        CompatWsServer::start("127.0.0.1:0", BarStateSnapshot::default(), None).unwrap()
    }

    fn connect(server: &CompatWsServer) -> WebSocket<TcpStream> {
        let mut request = format!("ws://{}", server.local_addr())
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            AUTHORIZATION,
            format!("Bearer {}", server.session_token())
                .parse()
                .unwrap(),
        );
        let stream = TcpStream::connect(server.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        tungstenite::client(request, stream).unwrap().0
    }

    fn receive(ws: &mut WebSocket<TcpStream>) -> Value {
        let frame = ws.read().unwrap();
        let response: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(response["success"], true);
        response
    }

    fn request(ws: &mut WebSocket<TcpStream>, text: &'static str) -> Value {
        ws.send(Message::Text(text.into())).unwrap();
        receive(ws)["data"].take()
    }

    #[cfg(windows)]
    #[test]
    fn pushes_wake_idle_subscriber() {
        let server = server();
        let mut ws = connect(&server);
        let sub = request(&mut ws, "sub -e workspace_updated");
        let mut total = Duration::ZERO;
        for seq in 0..4 {
            thread::sleep(Duration::from_millis(5));
            let start = Instant::now();
            server.publish_event("workspace_updated", json!({"seq": seq}));
            let event = receive(&mut ws);
            let elapsed = start.elapsed();
            total += elapsed;
            assert_eq!(event["subscriptionId"], sub["subscriptionId"]);
            assert_eq!(event["data"]["seq"], seq);
        }
        // A single push could happen to coincide with a polling deadline.
        assert!(total < Duration::from_millis(50), "{total:?}");
    }

    #[test]
    fn drop_wakes_listener_and_idle_clients() {
        let ends_at_once = |active: bool| {
            let server = server();
            let mut client = active.then(|| connect(&server));
            if let Some(ws) = &mut client {
                assert_eq!(request(ws, "query paused")["paused"], false);
            }
            let (tx, rx) = mpsc::channel();
            let start = Instant::now();
            thread::spawn(move || {
                drop(server);
                let _ = tx.send(());
            });
            rx.recv_timeout(Duration::from_secs(20)).unwrap();
            // An idle client would keep it for two seconds.
            let at_once = start.elapsed() < Duration::from_secs(1);
            if let Some(ws) = &mut client {
                assert!(ws.read().is_err());
            }
            at_once
        };
        // Other tests can keep the processor busy for so long that a try tells nothing.
        for active in [false, true] {
            assert!((0..5).any(|_| ends_at_once(active)));
        }
    }

    #[test]
    fn queries_see_replaced_snapshot() {
        let server = server();
        let mut ws = connect(&server);
        assert_eq!(request(&mut ws, "query paused")["paused"], false);
        let rect = Rect::new(0, 0, 1920, 1080);
        let spec = MonitorSpec {
            id: "primary".into(),
            monitor_rect: rect,
            work_rect: rect,
            dpi: 96,
            inner_gap_logical_px: 0,
            outer_gap_logical_px: 0,
            initial_workspace: 1,
        };
        let model = WorkspaceModel::new(vec![spec], 0).unwrap();
        let mut snapshot = BarStateSnapshot::from_model(&model, false, &|_| None);
        snapshot.paused = true;
        server.update_snapshot(snapshot);
        let monitors = request(&mut ws, "query monitors");
        let workspaces = request(&mut ws, "query workspaces");
        assert_eq!(monitors["monitors"][0]["deviceName"], "primary");
        assert_eq!(workspaces["workspaces"][0]["name"], "1");
        assert_eq!(
            monitors["monitors"][0]["children"],
            workspaces["workspaces"]
        );
        assert_eq!(request(&mut ws, "query paused")["paused"], true);
    }

    #[test]
    fn parse_resize_supports_step_pixels_percent_and_presets() {
        assert_eq!(
            parse_compat_command(&["resize", "--width", "step"]),
            Some(CompatCommand::ResizeStep {
                axis: ResizeAxis::Width,
                grow: true,
            })
        );
        assert_eq!(
            parse_compat_command(&["resize", "--height", "-step"]),
            Some(CompatCommand::ResizeStep {
                axis: ResizeAxis::Height,
                grow: false,
            })
        );
        assert_eq!(
            parse_compat_command(&["resize", "--width", "+100px"]),
            Some(CompatCommand::ResizePx {
                axis: ResizeAxis::Width,
                delta_px: 100,
            })
        );
        assert_eq!(
            parse_compat_command(&["resize", "--height", "-80PX"]),
            Some(CompatCommand::ResizePx {
                axis: ResizeAxis::Height,
                delta_px: -80,
            })
        );
        assert_eq!(
            parse_compat_command(&["resize", "--width", "next"]),
            Some(CompatCommand::CycleSize {
                axis: ResizeAxis::Width,
                reverse: false,
            })
        );
        assert_eq!(
            parse_compat_command(&["resize", "--height", "previous"]),
            Some(CompatCommand::CycleSize {
                axis: ResizeAxis::Height,
                reverse: true,
            })
        );
        assert_eq!(
            parse_compat_command(&["resize", "--width", "+5%"]),
            Some(CompatCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: 5,
            })
        );
        assert_eq!(
            parse_compat_command(&["column", "--tabbed"]),
            Some(CompatCommand::Direct(
                crate::commands::ManagerCommand::Column(ColumnChange::ToggleTabbed)
            ))
        );
        for bad in [
            "0px", "-0px", "10.5px", "10001px", "px", "+px", "-px", "€", "1€", "3％",
        ] {
            assert!(
                parse_compat_command(&["resize", "--width", bad]).is_none(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn parse_wm_reload_app_command() {
        assert_eq!(
            parse_compat_command(&["wm-reload-app"]),
            Some(CompatCommand::ReloadApp)
        );
        assert!(parse_compat_command(&["wm-reload-app", "extra"]).is_none());
    }
}

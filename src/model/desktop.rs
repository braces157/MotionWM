use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::{fs, io};

use super::*;

// WindowId is local to one run. Only the identity table crosses a process
// boundary, and only freshly discovered windows can receive a saved slot.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub(crate) struct Identity {
    pub handle: HandleFingerprint,
    pub started: u64,
    pub class: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Screen {
    key: String,
    area: Rect,
    active: usize,
    #[serde(default)]
    recent: Option<u8>,
    workspaces: Vec<AuthoritativeWorkspace>,
    modes: HashMap<WindowId, WindowMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag_state: Option<tags::TagMonitorState>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Session {
    version: u8,
    focused: String,
    screens: Vec<Screen>,
    identities: HashMap<WindowId, Identity>,
    #[serde(default)]
    scratchpads: scratchpad::ScratchpadState,
    #[serde(default)]
    scratchpad_modes: HashMap<WindowId, WindowMode>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    scratchpad_areas: HashMap<WindowId, Rect>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    named_scratchpad_names: std::collections::BTreeMap<u16, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    special_monitor_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned_from_tiling: Vec<WindowId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fake_fullscreen: Vec<WindowId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    swallowed: Vec<(WindowId, WindowId)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    focus_mru: Vec<WindowId>,
}

#[derive(Default)]
pub(crate) struct Disconnected {
    screens: HashMap<String, Screen>,
    fallback: HashMap<WindowId, (String, u8, WindowMode)>,
}

impl Session {
    pub fn capture(
        model: &WorkspaceModel,
        keys: &[String],
        identities: HashMap<WindowId, Identity>,
    ) -> Self {
        Self::capture_inner(model, keys, identities, false)
    }

    fn capture_inner(
        model: &WorkspaceModel,
        keys: &[String],
        identities: HashMap<WindowId, Identity>,
        include_minimized: bool,
    ) -> Self {
        let screens: Vec<Screen> = model
            .monitors
            .iter()
            .enumerate()
            .map(|(index, mon)| Screen {
                key: keys[index].clone(),
                area: mon.usable_rect,
                active: mon.active_workspace,
                recent: mon.recent,
                workspaces: mon.canonical_workspaces_for_session(),
                modes: model
                    .all_windows()
                    .filter(|w| w.monitor == index)
                    .map(|w| (w.id, w.mode))
                    .collect(),
                tag_state: mon.tag_state.as_ref().map(|ts| {
                    let live_focus = mon
                        .workspaces
                        .get(mon.active_workspace)
                        .and_then(|ws| ws.focused_window);
                    ts.snapshot_for_session(live_focus)
                }),
            })
            .collect();
        let scratchpad_modes = model
            .all_windows()
            .filter(|w| {
                (include_minimized || !matches!(w.mode, WindowMode::Minimized { .. }))
                    && (model.is_stashed_scratchpad(w.id) || model.is_in_special_workspace(w.id))
            })
            .map(|w| (w.id, w.mode))
            .collect();
        let scratchpad_areas = model
            .all_windows()
            .filter(|w| {
                (include_minimized || !matches!(w.mode, WindowMode::Minimized { .. }))
                    && (model.is_stashed_scratchpad(w.id) || model.is_in_special_workspace(w.id))
            })
            .filter_map(|w| {
                let area = if model.is_in_special_workspace(w.id) {
                    model.special_area(w.monitor)
                } else {
                    model.monitors.get(w.monitor)?.usable_rect
                };
                (!area.is_empty()).then_some((w.id, area))
            })
            .collect();
        let named_scratchpad_names = model
            .scratchpad
            .named
            .keys()
            .filter_map(|&slot| {
                model
                    .scratchpad_rules
                    .get(usize::from(slot))
                    .map(|rule| (slot, rule.name.clone()))
            })
            .collect();
        let special_monitor_key = model
            .scratchpad
            .special
            .open_on
            .and_then(|idx| keys.get(idx).cloned());
        let version = if screens.iter().any(|s| s.tag_state.is_some()) {
            2
        } else {
            1
        };
        let mut swallowed: Vec<(WindowId, WindowId)> = model
            .swallowed
            .iter()
            .map(|(&child, &term)| (child, term))
            .collect();
        swallowed.sort_unstable();
        Self {
            version,
            focused: keys[model.focused_monitor].clone(),
            screens,
            identities,
            scratchpads: model.scratchpad.clone(),
            scratchpad_modes,
            scratchpad_areas,
            named_scratchpad_names,
            special_monitor_key,
            pinned_from_tiling: model.pinned_from_tiling.clone(),
            fake_fullscreen: model.fake_fullscreen.iter().copied().collect(),
            swallowed,
            focus_mru: model.focus_mru.clone(),
        }
    }

    // Detached layouts retain their presets, but only the live session
    // may move a window back from a fallback workspace.
    pub fn with_detached(mut self, disconnected: &Disconnected) -> Self {
        for screen in disconnected.screens.values() {
            let mut saved = screen.clone();
            saved.modes.clear();
            if let Some(ts) = &mut saved.tag_state {
                ts.window_tags.clear();
                ts.focused_per_view.clear();
            }
            self.screens.push(saved);
        }
        self
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_vec(self)?;
        let result = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn load(path: &Path) -> Option<Self> {
        if fs::metadata(path).ok()?.len() > 4 * 1024 * 1024 {
            return None;
        }
        let session: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        matches!(session.version, 1 | 2).then_some(session)
    }

    /// Restore workspace metadata even on a fresh login. Only request
    /// foreground activation when a live window was actually restored.
    pub fn restore(
        self,
        model: &mut WorkspaceModel,
        keys: &[String],
        identities: HashMap<WindowId, Identity>,
        routed: &[WindowId],
        disconnected: &mut Disconnected,
    ) -> bool {
        let live: HashMap<_, _> = identities.into_iter().map(|(id, key)| (key, id)).collect();
        let ids: HashMap<_, _> = self
            .identities
            .iter()
            .filter_map(|(&old, key)| {
                let id = *live.get(key)?;
                (model.window(id)?.handle == Some(key.handle) && key.started != 0)
                    .then_some((old, id))
            })
            .collect();
        let detached: Vec<_> = self
            .screens
            .iter()
            .filter(|s| {
                !keys.contains(&s.key)
                    && s.active < s.workspaces.len()
                    && s.workspaces.len() <= MAX_LOCAL_WORKSPACES
            })
            .cloned()
            .collect();
        let mut next = model.clone();
        next.windows.clear();
        for monitor in &mut next.monitors {
            let count = monitor.workspaces.len();
            monitor.workspaces = (0..count).map(|i| monitor.new_workspace(i)).collect();
        }
        let mut saved_pins: HashMap<WindowId, (WindowMode, Rect, Option<usize>)> = HashMap::new();
        let mut saved_tag_masks: HashMap<WindowId, (TagMask, Option<usize>)> = HashMap::new();
        for screen in &self.screens {
            let target_mon = keys.iter().position(|k| k == &screen.key);
            for (&old_id, &mode) in &screen.modes {
                if mode.is_active_pin()
                    && let Some(&live_id) = ids.get(&old_id)
                {
                    saved_pins.insert(live_id, (mode, screen.area, target_mon));
                }
            }
            if let Some(ts) = &screen.tag_state {
                for (&old_id, &mask) in &ts.window_tags {
                    if screen.modes.contains_key(&old_id)
                        && let Some(&live_id) = ids.get(&old_id)
                    {
                        saved_tag_masks.insert(live_id, (mask, target_mon));
                    }
                }
            }
        }
        let fallback_unnamed_shown = self.scratchpads.unnamed_shown.clone();
        let fallback_unnamed_order = self.scratchpads.unnamed_order.clone();
        let fallback_named: Vec<_> = self
            .scratchpads
            .named
            .iter()
            .filter(|(_, state)| !state.hidden)
            .map(|(&slot, &state)| (slot, self.named_scratchpad_names.get(&slot).cloned(), state))
            .collect();
        let fallback_pinned_from_tiling = self.pinned_from_tiling.clone();
        let fallback_fake_fullscreen: Vec<WindowId> = self
            .fake_fullscreen
            .iter()
            .filter_map(|old| ids.get(old).copied())
            .collect();
        let fallback_focus_mru: Vec<WindowId> = self
            .focus_mru
            .iter()
            .filter_map(|old| ids.get(old).copied())
            .collect();
        if !self.populate(&mut next, keys, model, &ids, true) {
            return false;
        }
        let restored_windows = !next.windows.is_empty();
        if !restored_windows {
            next.focused_monitor = model.focused_monitor;
        }
        let mut extra: Vec<_> = model
            .all_windows()
            .filter(|w| !next.windows.contains_key(&w.id))
            .copied()
            .collect();
        extra.sort_by_key(|w| w.id);
        let mut rebuild_combined = HashSet::new();
        for mut w in extra {
            let mut index = w.monitor;
            let mut src_area = model.monitors[index].usable_rect;
            let mut above = w.mode.is_active_pin();
            let is_native_fs = matches!(w.mode, WindowMode::NativeFullscreen { .. });
            if !is_native_fs
                && let Some(&(saved_mode, saved_area, saved_mon)) = saved_pins.get(&w.id)
            {
                if let Some(m) = saved_mon {
                    index = m;
                }
                w.mode = saved_mode;
                w.min_size = None;
                if !saved_area.is_empty() {
                    src_area = saved_area;
                }
                above = true;
            }
            let saved_tags =
                if !is_native_fs && let Some(&(mask, saved_mon)) = saved_tag_masks.get(&w.id) {
                    if let Some(m) = saved_mon {
                        index = m;
                    }
                    next.is_tag_mode(index)
                        .then(|| mask.clamp_to_count(next.monitors[index].max_workspaces))
                } else {
                    None
                };
            let live_tags = saved_tags.or_else(|| {
                routed
                    .contains(&w.id)
                    .then(|| model.window_tags(w.id))
                    .flatten()
            });
            let target_ws = if w.mode.is_active_pin() {
                next.active_workspace(index).unwrap()
            } else if let Some(tags) = live_tags {
                tags.first_tag()
            } else if routed.contains(&w.id) {
                w.workspace
            } else {
                next.active_workspace(index).unwrap()
            };
            next.append_unmatched(w, index, target_ws, src_area, above, live_tags);
            if next
                .monitors
                .get(index)
                .and_then(|m| m.tag_state.as_ref())
                .is_some_and(|ts| ts.saved_primary.is_some())
            {
                rebuild_combined.insert(index);
            }
        }
        for index in rebuild_combined {
            if let Some((vm, pt)) = next.monitors[index]
                .tag_state
                .as_ref()
                .map(|ts| (ts.view_mask, ts.primary_tag))
            {
                let _ = next.apply_tag_view_inner(index, vm, pt, false, false);
            }
        }
        for index in 0..next.monitor_count() {
            if next.is_tag_mode(index) {
                next.sync_managed_workspaces(index);
            }
        }
        restore_fallback_scratchpads(
            &mut next,
            &ids,
            &fallback_unnamed_shown,
            &fallback_unnamed_order,
            &fallback_named,
            &fallback_pinned_from_tiling,
        );
        next.fake_fullscreen = fallback_fake_fullscreen
            .into_iter()
            .filter(|id| next.windows.contains_key(id))
            .collect();
        next.focus_mru = fallback_focus_mru
            .into_iter()
            .filter(|id| next.windows.contains_key(id))
            .collect();
        next.sync_focus_mru();
        for index in 0..next.monitor_count() {
            next.collapse_trailing_empty(index);
        }
        next.refresh_layouts();
        *model = next;
        for mut screen in detached {
            screen.modes.clear();
            if let Some(ts) = &mut screen.tag_state {
                ts.window_tags.clear();
                ts.focused_per_view.clear();
            }
            disconnected.screens.insert(screen.key.clone(), screen);
        }
        restored_windows
    }

    // 'next' has the new physical displays and configured workspace defaults.
    fn populate(
        self,
        next: &mut WorkspaceModel,
        keys: &[String],
        live: &WorkspaceModel,
        ids: &HashMap<WindowId, WindowId>,
        restart: bool,
    ) -> bool {
        for mon in &mut next.monitors {
            if let Some(ts) = mon.tag_state.as_mut() {
                ts.window_tags.clear();
                ts.focused_per_view.clear();
                ts.saved_primary = None;
            }
        }
        let mut assigned = HashSet::new();
        for screen in self.screens {
            let Some(index) = keys.iter().position(|k| k == &screen.key) else {
                continue;
            };
            if !assigned.insert(index)
                || screen.active >= screen.workspaces.len()
                || screen.workspaces.len() > MAX_LOCAL_WORKSPACES
                || (restart && screen.area.is_empty() && !screen.modes.is_empty())
            {
                return false;
            }
            let mon = &mut next.monitors[index];
            if !restart {
                let occupied = screen
                    .workspaces
                    .iter()
                    .rposition(|ws| {
                        !ws.equal_tiles.is_empty()
                            || !ws.floating.is_empty()
                            || ws.fullscreen.is_some()
                            || ws.preset.is_some()
                    })
                    .map_or(0, |i| i + 1);
                mon.max_workspaces = mon.max_workspaces.max(occupied).max(screen.active + 1);
            }
            let saved_tag_state = screen.tag_state;
            let count = screen.workspaces.len().min(mon.max_workspaces);
            mon.active_workspace = screen.active.min(count - 1);
            mon.recent = screen.recent.filter(|&n| {
                n > 0
                    && usize::from(n) <= mon.max_workspaces
                    && usize::from(n) != mon.active_workspace + 1
            });
            for (i, mut ws) in screen.workspaces.into_iter().take(count).enumerate() {
                let mut remap = HashMap::new();
                let members = ws
                    .equal_tiles
                    .iter()
                    .map(|tile| tile.id)
                    .chain(ws.stacks.iter().flat_map(|s| s.iter().skip(1).copied()))
                    .chain(ws.floating.iter().copied())
                    .chain(ws.fullscreen);
                for old in members {
                    let Some(&id) = ids.get(&old) else { continue };
                    let Some(mut win) = live.window(id).copied() else {
                        continue;
                    };
                    if next.windows.contains_key(&id) {
                        if mon.is_tag_mode()
                            && saved_tag_state.as_ref().is_some_and(|ts| {
                                ts.window_tags
                                    .get(&old)
                                    .is_some_and(|m| m.contains((i + 1) as u8))
                            })
                            && next.windows.get(&id).is_some_and(|w| w.monitor == index)
                        {
                            remap.insert(old, id);
                        }
                        continue;
                    }
                    let Some(mut mode) = screen.modes.get(&old).copied() else {
                        continue;
                    };
                    if restart {
                        // Native fullscreen and fixed-size exclusions are authoritative now.
                        if matches!(
                            mode,
                            WindowMode::NativeFullscreen { .. } | WindowMode::Minimized { .. }
                        ) || matches!(win.mode, WindowMode::NativeFullscreen { .. })
                            || matches!(win.mode, WindowMode::Floating { .. })
                                && !matches!(
                                    mode,
                                    WindowMode::Floating { .. }
                                        | WindowMode::Fullscreen {
                                            previous_was_floating: true,
                                            ..
                                        }
                                )
                        {
                            continue;
                        }
                        let saved_is_floating = matches!(mode, WindowMode::Floating { .. });
                        if let WindowMode::Floating { rect, .. }
                        | WindowMode::Fullscreen {
                            floating: Some(SavedFloat { rect, .. }),
                            ..
                        } = &mut mode
                        {
                            if rect.width <= 0
                                || rect.height <= 0
                                || rect.width > 65536
                                || rect.height > 65536
                            {
                                return false;
                            }
                            if saved_is_floating
                                && let WindowMode::Floating { rect: current, .. } = win.mode
                            {
                                rect.width = current.width;
                                rect.height = current.height;
                            }
                        }
                    }
                    let valid_slot = match mode {
                        WindowMode::Tiling
                        | WindowMode::NativeFullscreen {
                            previous: NativeFullscreenPrevious::Tiling,
                        } => ws.tiling_contains(old) || ws.stacks.iter().any(|s| s.contains(&old)),
                        WindowMode::Floating { .. }
                        | WindowMode::NativeFullscreen {
                            previous: NativeFullscreenPrevious::Floating { .. },
                        } => ws.floating.contains(&old),
                        WindowMode::Fullscreen { .. } => ws.fullscreen == Some(old),
                        WindowMode::Minimized { .. } => false,
                    };
                    if !valid_slot {
                        return false;
                    }
                    mode.relocate_float(screen.area, mon.usable_rect);
                    if mode.has_float()
                        && live
                            .monitors
                            .get(win.monitor)
                            .is_none_or(|old_mon| old_mon.spec.dpi != mon.spec.dpi)
                    {
                        win.min_size = None;
                    }
                    win.mode = mode;
                    win.monitor = index;
                    win.workspace = (i + 1) as u8;
                    next.windows.insert(id, win);
                    remap.insert(old, id);
                }
                let mut slots = remap.clone();
                let mut grouped = std::collections::HashSet::new();
                for stack in &mut ws.stacks {
                    let Some(&first) = stack.first() else {
                        return false;
                    };
                    if !ws.equal_tiles.iter().any(|t| t.id == first)
                        || stack.iter().any(|&id| !grouped.insert(id))
                        || stack
                            .iter()
                            .skip(1)
                            .any(|&id| ws.equal_tiles.iter().any(|t| t.id == id))
                    {
                        return false;
                    }
                    *stack = stack
                        .iter()
                        .filter_map(|id| remap.get(id).copied())
                        .collect();
                    if let Some(&next) = stack.first() {
                        slots.insert(first, next);
                    }
                }
                ws.stacks.retain(|s| s.len() > 1);
                ws.keep_tiles(|tile| {
                    let Some(&id) = slots.get(&tile.id) else {
                        return false;
                    };
                    tile.id = id;
                    tile.weight = tile.weight.max(MIN_TILE_WEIGHT);
                    true
                });
                ws.floating = ws
                    .floating
                    .iter()
                    .filter_map(|w| remap.get(w).copied())
                    .collect();
                ws.fullscreen = ws.fullscreen.and_then(|w| remap.get(&w).copied());
                let above = std::mem::take(&mut ws.above_fullscreen);
                if ws.fullscreen.is_some() {
                    let known = above.iter().filter_map(|w| remap.get(w).copied());
                    ws.above_fullscreen = known.collect();
                }
                ws.focused_window = ws.focused_window.and_then(|w| remap.get(&w).copied());
                ws.recent_focus = ws
                    .recent_focus
                    .iter()
                    .filter_map(|w| remap.get(w).copied())
                    .collect();
                ws.main_ratio_bps = ws
                    .main_ratio_bps
                    .clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS);
                ws.nmaster = ws.nmaster.clamp(1, 8);
                ws.dwindle.remap(&slots);
                if ws.equal_tiles.len()
                    + ws.stacks.iter().map(|s| s.len() - 1).sum::<usize>()
                    + ws.floating.len()
                    + usize::from(ws.fullscreen.is_some_and(|w| !ws.owns_slot(w)))
                    != remap.len()
                    || ws.dwindle.len() != ws.equal_tiles.len()
                    || ws.equal_tiles.iter().any(|t| !ws.dwindle.contains(t.id))
                {
                    return false;
                }
                ws.ensure_focus();
                ws.apply_default(mon.default_mode_for(i));
                if restart {
                    ws.seed_column_widths(&mut next.windows);
                }
                if i < mon.workspaces.len() {
                    mon.workspaces[i] = ws;
                } else {
                    mon.workspaces.push(ws);
                }
            }
            if mon.is_tag_mode() {
                if let Some(mut saved_ts) = saved_tag_state {
                    saved_ts.window_tags = saved_ts
                        .window_tags
                        .into_iter()
                        .filter_map(|(old, mask)| Some((*ids.get(&old)?, mask)))
                        .collect();
                    saved_ts.focused_per_view = saved_ts
                        .focused_per_view
                        .into_iter()
                        .filter_map(|(mask, old)| Some((mask, *ids.get(&old)?)))
                        .collect();
                    next.apply_restored_tag_state(index, saved_ts);
                } else {
                    next.monitors[index].tag_state = None;
                    next.enter_tag_mode(index);
                }
            }
        }
        if let Some(index) = keys.iter().position(|k| k == &self.focused) {
            next.focused_monitor = index;
        }
        // Restore scratchpads and special workspace membership when matching live windows exist.
        let focus_mon = next.focused_monitor;
        let focus_usable = next.monitors[focus_mon].usable_rect;
        let active_ws = (next.monitors[focus_mon].active_workspace + 1) as u8;
        let mut restored_sp = scratchpad::ScratchpadState::default();
        for old in self.scratchpads.unnamed_stash {
            if let Some(&id) = ids.get(&old)
                && !next.windows.contains_key(&id)
                && let Some(mut win) = live.window(id).copied()
            {
                if let Some(&mode) = self.scratchpad_modes.get(&old) {
                    win.mode = mode;
                }
                if let Some(&src_area) = self.scratchpad_areas.get(&old)
                    && src_area != focus_usable
                {
                    win.mode.relocate_float(src_area, focus_usable);
                }
                win.monitor = focus_mon;
                win.workspace = active_ws;
                next.windows.insert(id, win);
                restored_sp.unnamed_stash.push(id);
            }
        }
        for old in self.scratchpads.unnamed_shown {
            if let Some(&id) = ids.get(&old)
                && next.windows.contains_key(&id)
            {
                restored_sp.unnamed_shown.push(id);
            }
        }
        for old in self.scratchpads.unnamed_order {
            if let Some(&id) = ids.get(&old)
                && (restored_sp.unnamed_stash.contains(&id)
                    || restored_sp.unnamed_shown.contains(&id))
                && !restored_sp.unnamed_order.contains(&id)
            {
                restored_sp.unnamed_order.push(id);
            }
        }
        for (slot, mut state) in self.scratchpads.named {
            let Some(&id) = ids.get(&state.window) else {
                continue;
            };
            let target_slot = self
                .named_scratchpad_names
                .get(&slot)
                .and_then(|name| {
                    next.scratchpad_rules
                        .iter()
                        .position(|r| r.name.eq_ignore_ascii_case(name))
                        .map(|idx| idx as u16)
                })
                .or_else(|| {
                    (!self.named_scratchpad_names.contains_key(&slot)
                        && (next.scratchpad_rules.is_empty()
                            || usize::from(slot) < next.scratchpad_rules.len()))
                    .then_some(slot)
                });
            if state.hidden {
                if !next.windows.contains_key(&id)
                    && let Some(mut win) = live.window(id).copied()
                {
                    if let Some(&mode) = self.scratchpad_modes.get(&state.window) {
                        win.mode = mode;
                    }
                    if let Some(&src_area) = self.scratchpad_areas.get(&state.window)
                        && src_area != focus_usable
                    {
                        win.mode.relocate_float(src_area, focus_usable);
                        if let Some(saved_rect) = state.saved_rect {
                            state.saved_rect = Some(float_destination(
                                src_area,
                                focus_usable,
                                saved_rect,
                                saved_rect,
                            ));
                        }
                    }
                    win.monitor = focus_mon;
                    win.workspace = active_ws;
                    next.windows.insert(id, win);
                    if let Some(resolved_slot) = target_slot {
                        state.window = id;
                        restored_sp.named.insert(resolved_slot, state);
                    } else if !restored_sp.unnamed_stash.contains(&id) {
                        restored_sp.unnamed_stash.push(id);
                    }
                }
            } else if next.windows.contains_key(&id)
                && let Some(resolved_slot) = target_slot
            {
                state.window = id;
                restored_sp.named.insert(resolved_slot, state);
            }
        }
        let mut sp_ws = self.scratchpads.special.workspace;
        let sp_mon = match &self.special_monitor_key {
            Some(key) => keys
                .iter()
                .position(|k| k == key)
                .or_else(|| self.scratchpads.special.open_on.map(|_| focus_mon)),
            None => self
                .scratchpads
                .special
                .open_on
                .filter(|&m| m < next.monitors.len()),
        };
        let target_sp_mon = sp_mon.unwrap_or(focus_mon);
        let target_sp_area = next.special_area(target_sp_mon);
        let target_sp_ws = (next.monitors[target_sp_mon].active_workspace + 1) as u8;
        let mut sp_remap = HashMap::new();
        let sp_min_source: &[WindowId] = if restart {
            &[]
        } else {
            &self.scratchpads.special.minimized
        };
        let sp_members: Vec<WindowId> = sp_ws
            .equal_tiles
            .iter()
            .map(|t| t.id)
            .chain(sp_ws.stacks.iter().flat_map(|s| s.iter().skip(1).copied()))
            .chain(sp_ws.floating.iter().copied())
            .chain(sp_ws.fullscreen)
            .chain(sp_min_source.iter().copied())
            .collect();
        for old in sp_members {
            if let Some(&id) = ids.get(&old)
                && !next.windows.contains_key(&id)
                && let Some(mut win) = live.window(id).copied()
            {
                if let Some(&mode) = self.scratchpad_modes.get(&old) {
                    win.mode = mode;
                }
                if let Some(&src_area) = self.scratchpad_areas.get(&old)
                    && src_area != target_sp_area
                {
                    win.mode.relocate_float(src_area, target_sp_area);
                }
                win.monitor = target_sp_mon;
                win.workspace = target_sp_ws;
                next.windows.insert(id, win);
                sp_remap.insert(old, id);
            }
        }
        if !sp_remap.is_empty() {
            sp_ws.keep_tiles(|tile| {
                let Some(&id) = sp_remap.get(&tile.id) else {
                    return false;
                };
                tile.id = id;
                tile.weight = tile.weight.max(MIN_TILE_WEIGHT);
                true
            });
            sp_ws.stacks.clear();
            sp_ws.floating = sp_ws
                .floating
                .iter()
                .filter_map(|w| sp_remap.get(w).copied())
                .collect();
            sp_ws.fullscreen = sp_ws.fullscreen.and_then(|w| sp_remap.get(&w).copied());
            let above = std::mem::take(&mut sp_ws.above_fullscreen);
            if sp_ws.fullscreen.is_some() {
                sp_ws.above_fullscreen = above
                    .iter()
                    .filter_map(|w| sp_remap.get(w).copied())
                    .collect();
            }
            sp_ws.focused_window = sp_ws.focused_window.and_then(|w| sp_remap.get(&w).copied());
            sp_ws.recent_focus = sp_ws
                .recent_focus
                .iter()
                .filter_map(|w| sp_remap.get(w).copied())
                .collect();
            sp_ws.dwindle.remap(&sp_remap);
            sp_ws.ensure_focus();
            if restart {
                sp_ws.seed_column_widths(&mut next.windows);
            }
            let sp_min: Vec<WindowId> = sp_min_source
                .iter()
                .filter_map(|w| sp_remap.get(w).copied())
                .collect();
            let has_visible = !sp_ws.equal_tiles.is_empty()
                || !sp_ws.floating.is_empty()
                || sp_ws.fullscreen.is_some();
            restored_sp.special = scratchpad::SpecialWorkspaceState {
                open_on: sp_mon,
                focused: sp_mon.is_some() && has_visible && self.scratchpads.special.focused,
                workspace: sp_ws,
                minimized: sp_min,
            };
        }
        next.scratchpad = restored_sp;
        next.pinned_from_tiling = self
            .pinned_from_tiling
            .into_iter()
            .filter_map(|old| ids.get(&old).copied())
            .filter(|&id| next.has_pinned_state(id))
            .collect();
        restore_swallowed_pairs(next, &self.swallowed, ids, live);
        next.fake_fullscreen = self
            .fake_fullscreen
            .into_iter()
            .filter_map(|old| ids.get(&old).copied())
            .filter(|id| next.windows.contains_key(id))
            .collect();
        next.focus_mru = self
            .focus_mru
            .into_iter()
            .filter_map(|old| ids.get(&old).copied())
            .filter(|id| next.windows.contains_key(id))
            .collect();
        next.sync_focus_mru();
        true
    }
}

/// Reattaches `(child, swallowed_terminal)` pairs whose child already lives in `next`
/// (iterating to a fixed point so chained swallows `c -> mid -> term` attach in order).
fn restore_swallowed_pairs(
    next: &mut WorkspaceModel,
    pairs: &[(WindowId, WindowId)],
    ids: &HashMap<WindowId, WindowId>,
    live: &WorkspaceModel,
) {
    if pairs.is_empty() {
        return;
    }
    let mut progress = true;
    while progress {
        progress = false;
        for &(old_child, old_term) in pairs {
            let (Some(&new_child), Some(&new_term)) = (ids.get(&old_child), ids.get(&old_term))
            else {
                continue;
            };
            if new_child == new_term
                || next.swallowed.contains_key(&new_child)
                || next.windows.contains_key(&new_term)
            {
                continue;
            }
            let Some(child_win) = next.windows.get(&new_child).copied() else {
                continue;
            };
            let Some(mut term_win) = live.window(new_term).copied() else {
                continue;
            };
            term_win.monitor = child_win.monitor;
            term_win.workspace = child_win.workspace;
            term_win.mode = WindowMode::Tiling;
            next.windows.insert(new_term, term_win);
            next.swallowed.insert(new_child, new_term);
            if next.is_tag_mode(child_win.monitor) {
                let mask = live
                    .window_tags(new_term)
                    .map(|m| m.clamp_to_count(next.monitors[child_win.monitor].max_workspaces))
                    .or_else(|| next.window_tags(new_child))
                    .or_else(|| TagMask::single(child_win.workspace));
                if let Some(mask) = mask
                    && let Some(ts) = next.monitors[child_win.monitor].tag_state.as_mut()
                {
                    ts.window_tags.insert(new_term, mask);
                }
            }
            progress = true;
        }
    }
}

impl Disconnected {
    pub fn reconcile(
        &mut self,
        old: &WorkspaceModel,
        old_keys: &[String],
        mut next: WorkspaceModel,
        keys: &[String],
    ) -> Option<WorkspaceModel> {
        let primary = next.focused_monitor;
        let mut layout = Session::capture_inner(old, old_keys, HashMap::new(), true);
        let ids = old.all_windows().map(|w| (w.id, w.id)).collect();
        // Stage the new cache until the complete display set passes validation.
        let mut cached = self.screens.clone();
        for screen in cached.values_mut() {
            screen.modes.retain(|id, _| {
                let Some(w) = old.window(*id) else {
                    return false;
                };
                if old.is_stashed_scratchpad(*id)
                    || old.is_in_special_workspace(*id)
                    || old.is_swallowed(*id)
                {
                    return false;
                }
                self.fallback.get(id).is_some_and(|(key, workspace, mode)| {
                    *key == old_keys[w.monitor]
                        && *workspace == w.workspace
                        && (*mode == w.mode
                            || matches!(
                                (mode, w.mode),
                                (WindowMode::Floating { .. }, WindowMode::Floating { .. })
                            ))
                })
            });
        }
        let mut returning: Vec<_> = keys.iter().filter_map(|key| cached.remove(key)).collect();
        for mut screen in layout.screens {
            if keys.contains(&screen.key) {
                returning.push(screen);
            } else {
                // A second disconnect must not overwrite a window's original home.
                screen.modes.retain(|id, _| {
                    !cached.values().any(|s| s.modes.contains_key(id))
                        && !returning.iter().any(|s| s.modes.contains_key(id))
                });
                cached.insert(screen.key.clone(), screen);
            }
        }
        layout.screens = returning;
        if !layout.populate(&mut next, keys, old, &ids, false) {
            return None;
        }
        let mut extra: Vec<_> = old
            .all_windows()
            .filter(|w| !next.windows.contains_key(&w.id))
            .copied()
            .collect();
        extra.sort_by_key(|w| (w.monitor, w.workspace, w.id));
        let mut swallowed_pairs: Vec<(WindowId, WindowId)> = old
            .swallowed
            .iter()
            .map(|(&child, &term)| (child, term))
            .collect();
        swallowed_pairs.sort_unstable();
        let swallowed_terms: HashSet<WindowId> = old.swallowed.values().copied().collect();
        let mut deferred_swallowed = Vec::new();
        let mut rebuild_combined = HashSet::new();
        for mut w in extra {
            if swallowed_terms.contains(&w.id) {
                deferred_swallowed.push(w);
                continue;
            }
            let index = keys
                .iter()
                .position(|k| k == &old_keys[w.monitor])
                .unwrap_or(primary);
            let home = &old.monitors[w.monitor];
            if w.mode.has_float() && home.spec.dpi != next.monitors[index].spec.dpi {
                w.min_size = None;
            }
            let active_pin = w.mode.is_active_pin();
            let live_tags = old.window_tags(w.id).map(|m| {
                if next.is_tag_mode(index) {
                    m.clamp_to_count(next.monitors[index].max_workspaces)
                } else {
                    m
                }
            });
            let fallback_ws = if active_pin {
                next.active_workspace(index).unwrap()
            } else if let Some(tags) = live_tags {
                tags.first_tag()
            } else {
                w.workspace
            };
            let ws = home.workspaces.get(usize::from(w.workspace - 1));
            let above = active_pin || ws.is_some_and(|ws| ws.above_fullscreen.contains(&w.id));
            next.append_unmatched(w, index, fallback_ws, home.usable_rect, above, live_tags);
            if next
                .monitors
                .get(index)
                .and_then(|m| m.tag_state.as_ref())
                .is_some_and(|ts| ts.saved_primary.is_some())
            {
                rebuild_combined.insert(index);
            }
        }
        // Reattach swallowed terminals whose swallowing child landed via fallback placement;
        // only fall back to tiling a deferred terminal if its child no longer exists.
        restore_swallowed_pairs(&mut next, &swallowed_pairs, &ids, old);
        for w in deferred_swallowed {
            if next.windows.contains_key(&w.id) {
                continue;
            }
            let index = keys
                .iter()
                .position(|k| k == &old_keys[w.monitor])
                .unwrap_or(primary);
            let home = &old.monitors[w.monitor];
            let live_tags = old.window_tags(w.id).map(|m| {
                if next.is_tag_mode(index) {
                    m.clamp_to_count(next.monitors[index].max_workspaces)
                } else {
                    m
                }
            });
            let fallback_ws = live_tags.map_or(w.workspace, |t| t.first_tag());
            next.append_unmatched(w, index, fallback_ws, home.usable_rect, false, live_tags);
            if next
                .monitors
                .get(index)
                .and_then(|m| m.tag_state.as_ref())
                .is_some_and(|ts| ts.saved_primary.is_some())
            {
                rebuild_combined.insert(index);
            }
        }
        for index in rebuild_combined {
            if let Some((vm, pt)) = next.monitors[index]
                .tag_state
                .as_ref()
                .map(|ts| (ts.view_mask, ts.primary_tag))
            {
                let _ = next.apply_tag_view_inner(index, vm, pt, false, false);
            }
        }
        for index in 0..next.monitor_count() {
            if next.is_tag_mode(index) {
                next.sync_managed_workspaces(index);
            }
        }
        // Preserve shown unnamed and named scratchpad memberships for surviving windows that
        // landed via fallback placement from a disconnected monitor.
        let fallback_named: Vec<_> = old
            .scratchpad
            .named
            .iter()
            .filter(|(_, state)| !state.hidden)
            .map(|(&slot, &state)| {
                let name = old
                    .scratchpad_rules
                    .get(usize::from(slot))
                    .map(|r| r.name.clone());
                (slot, name, state)
            })
            .collect();
        restore_fallback_scratchpads(
            &mut next,
            &ids,
            &old.scratchpad.unnamed_shown,
            &old.scratchpad.unnamed_order,
            &fallback_named,
            &old.pinned_from_tiling,
        );
        next.fake_fullscreen = old
            .fake_fullscreen
            .iter()
            .copied()
            .filter(|id| next.windows.contains_key(id))
            .collect();
        next.focus_mru = old
            .focus_mru
            .iter()
            .copied()
            .filter(|id| next.windows.contains_key(id))
            .collect();
        if let Some(focused) = old.focused_window()
            && let Some(win) = next.window(focused).copied()
            && !matches!(win.mode, WindowMode::Minimized { .. })
        {
            next.focused_monitor = win.monitor;
            if !next.scratchpad.is_in_special(focused) {
                if next.is_tag_mode(win.monitor) {
                    let view_mask = next.tag_view_mask(win.monitor).unwrap();
                    let win_tags = next
                        .window_tags(focused)
                        .unwrap_or_else(|| TagMask::single(win.workspace).unwrap());
                    if !next.is_pinned(focused) && !win_tags.intersects(view_mask) {
                        let target_tag = win_tags.first_tag();
                        let _ = next.apply_tag_view_inner(
                            win.monitor,
                            TagMask::single(target_tag).unwrap(),
                            target_tag,
                            false,
                            false,
                        );
                    }
                } else {
                    next.monitors[win.monitor].active_workspace = usize::from(win.workspace - 1);
                }
                let mon = &mut next.monitors[win.monitor];
                let ws = &mut mon.workspaces[mon.active_workspace];
                ws.select_member(focused);
                let shown = Some(focused).filter(|&w| ws.shows(w));
                ws.set_focus(shown.or(ws.fullscreen));
            }
        }
        next.sync_focus_mru();
        next.paused = old.paused;
        next.generation = old.generation + 1;
        for index in 0..next.monitor_count() {
            next.collapse_trailing_empty(index);
        }
        next.refresh_layouts();
        self.fallback = cached
            .values()
            .flat_map(|s| s.modes.keys())
            .filter_map(|&id| {
                let w = next.window(id)?;
                Some((id, (keys[w.monitor].clone(), w.workspace, w.mode)))
            })
            .collect();
        self.screens = cached;
        Some(next)
    }
}

impl WorkspaceModel {
    fn append_unmatched(
        &mut self,
        mut win: ManagedWindow,
        monitor: usize,
        workspace: u8,
        from: Rect,
        above_fullscreen: bool,
        live_tags: Option<TagMask>,
    ) {
        let mon = &mut self.monitors[monitor];
        let workspace = workspace.min(mon.max_workspaces as u8);
        let i = mon
            .ensure_workspace(workspace)
            .expect("valid local workspace");
        let ws = &mut mon.workspaces[i];
        let prev = ws.focused_window;
        let prev_history = ws.recent_focus.clone();
        win.mode.relocate_float(from, mon.usable_rect);
        win.monitor = monitor;
        win.workspace = workspace;
        match win.mode {
            WindowMode::Minimized { .. } => {}
            WindowMode::Floating { .. }
            | WindowMode::NativeFullscreen {
                previous: NativeFullscreenPrevious::Floating { .. },
            } => {
                ws.floating.push(win.id);
                if above_fullscreen && ws.fullscreen.is_some() {
                    ws.above_fullscreen.push(win.id);
                }
            }
            WindowMode::Fullscreen { .. } if ws.fullscreen.is_none() => {
                ws.fullscreen = Some(win.id);
            }
            WindowMode::Fullscreen {
                previous_was_floating: true,
                floating,
                ..
            } => {
                win.mode = WindowMode::restore_float(floating, mon.usable_rect);
                ws.floating.push(win.id);
                if above_fullscreen {
                    ws.above_fullscreen.push(win.id);
                }
            }
            _ => {
                if matches!(win.mode, WindowMode::Fullscreen { .. }) {
                    win.mode = WindowMode::Tiling;
                }
                ws.focused_window = ws.equal_tiles.last().map(|tile| tile.id);
                ws.insert_tiled_with_width(
                    win.id,
                    mon.usable_rect,
                    mon.inner_gap_px,
                    win.tiled_width,
                )
                .expect("new member");
            }
        }
        let prev = prev.filter(|&w| ws.shows(w));
        let target = prev.or(ws.fullscreen);
        if target.is_some() {
            ws.recent_focus = prev_history;
        }
        ws.set_focus(target.or(Some(win.id)));
        ws.ensure_focus();
        let added_id = win.id;
        let added_ws = win.workspace;
        let is_pin = win.mode.is_active_pin();
        self.windows.insert(added_id, win);
        if self.is_tag_mode(monitor) {
            let max_ws = self.monitors[monitor].max_workspaces;
            let assigned = live_tags
                .map(|m| m.clamp_to_count(max_ws))
                .or_else(|| TagMask::single(added_ws));
            if let Some(mask) = assigned {
                if let Some(ts) = self.monitors[monitor].tag_state.as_mut() {
                    ts.window_tags.entry(added_id).or_insert(mask);
                }
                if !is_pin {
                    let is_multi = self.monitors[monitor]
                        .tag_state
                        .as_ref()
                        .is_some_and(|ts| ts.saved_primary.is_some());
                    let active_tag = (self.monitors[monitor].active_workspace + 1) as u8;
                    for tag in mask.iter() {
                        if !is_multi && tag == added_ws {
                            continue;
                        }
                        let include_pinned = !is_multi && tag == active_tag;
                        self.reconcile_canonical_tag(monitor, tag, include_pinned);
                    }
                }
            }
        }
    }
}

fn restore_fallback_scratchpads(
    next: &mut WorkspaceModel,
    ids: &HashMap<WindowId, WindowId>,
    unnamed_shown: &[WindowId],
    unnamed_order: &[WindowId],
    named: &[(u16, Option<String>, scratchpad::NamedSlotState)],
    pinned_from_tiling: &[WindowId],
) {
    for &old in unnamed_shown {
        if let Some(&id) = ids.get(&old)
            && next.windows.contains_key(&id)
            && !next.scratchpad.unnamed_shown.contains(&id)
        {
            next.scratchpad.unnamed_shown.push(id);
        }
    }
    let mut rebuilt_order = Vec::new();
    for &old in unnamed_order {
        if let Some(&id) = ids.get(&old)
            && (next.scratchpad.unnamed_stash.contains(&id)
                || next.scratchpad.unnamed_shown.contains(&id))
            && !rebuilt_order.contains(&id)
        {
            rebuilt_order.push(id);
        }
    }
    for &id in next
        .scratchpad
        .unnamed_shown
        .iter()
        .chain(&next.scratchpad.unnamed_stash)
    {
        if !rebuilt_order.contains(&id) {
            rebuilt_order.push(id);
        }
    }
    next.scratchpad.unnamed_order = rebuilt_order;
    for (slot, name, state) in named {
        let Some(&id) = ids.get(&state.window) else {
            continue;
        };
        let target_slot = name
            .as_deref()
            .and_then(|rule_name| {
                next.scratchpad_rules
                    .iter()
                    .position(|r| r.name.eq_ignore_ascii_case(rule_name))
                    .map(|idx| idx as u16)
            })
            .or_else(|| {
                (name.is_none()
                    && (next.scratchpad_rules.is_empty()
                        || usize::from(*slot) < next.scratchpad_rules.len()))
                .then_some(*slot)
            });
        let Some(resolved_slot) = target_slot else {
            continue;
        };
        if !next.scratchpad.named.contains_key(&resolved_slot)
            && let Some(win) = next.windows.get(&id)
        {
            let saved_rect = match win.mode {
                WindowMode::Floating { rect, .. } => Some(rect),
                _ => state.saved_rect,
            };
            next.scratchpad.named.insert(
                resolved_slot,
                scratchpad::NamedSlotState {
                    window: id,
                    hidden: false,
                    saved_rect,
                },
            );
        }
    }
    for &old in pinned_from_tiling {
        if let Some(&id) = ids.get(&old)
            && next.has_pinned_state(id)
            && !next.pinned_from_tiling.contains(&id)
        {
            next.pinned_from_tiling.push(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec(name: &str, x: i32, w: i32, h: i32, dpi: u32) -> MonitorSpec {
        MonitorSpec {
            id: name.into(),
            monitor_rect: Rect::new(x, 0, w, h),
            work_rect: Rect::new(x, 0, w, h - 40),
            dpi,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 1,
        }
    }

    fn screens() -> WorkspaceModel {
        WorkspaceModel::new(
            vec![
                spec("portrait", -1080, 1080, 1920, 120),
                spec("main", 0, 2880, 1800, 168),
            ],
            1,
        )
        .unwrap()
    }

    fn open(m: &mut WorkspaceModel, id: u32, mon: usize, ws: u8, rect: Option<Rect>) {
        m.open_window(
            WindowId(id),
            Some(HandleFingerprint {
                hwnd: 100 + id as isize,
                pid: 42,
            }),
            Some(mon),
            Some(ws),
            rect,
        )
        .unwrap();
    }

    fn keys() -> Vec<String> {
        vec!["portrait".into(), "main".into()]
    }
    fn visible(m: &WorkspaceModel) -> Vec<(WindowId, Rect)> {
        let mut v = vec![];
        m.collect_visible_placements(&mut v);
        v.into_iter().map(|p| (p.window, p.rect)).collect()
    }
    fn ids(m: &WorkspaceModel) -> HashMap<WindowId, Identity> {
        m.all_windows()
            .map(|w| {
                (
                    w.id,
                    Identity {
                        handle: w.handle.unwrap(),
                        started: 999,
                        class: "test".into(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn v1_layout_flags_round_trip_and_preserve_precedence() {
        use crate::config::MotionConfig;
        use LayoutMode::{Dwindle, EqualColumns, Grid, Rows, Scrolling};

        let mut original = screens();
        open(&mut original, 1, 0, 1, None);
        open(&mut original, 2, 1, 1, None);
        let rule = AutoLayout {
            monitor: None,
            workspace: 1,
            min_tiles: 1,
            mode: Grid,
        };
        original.configure_auto_layouts(&[rule]);
        original.set_workspace_layout_mode(1, 1, Dwindle).unwrap();
        let session = Session::capture(&original, &keys(), ids(&original));
        let wire = serde_json::to_value(session).unwrap();
        assert_eq!(wire["version"], 1);
        for (monitor, slot, manual, automatic) in [
            (0, 1, false, false),
            (0, 0, false, true),
            (1, 0, true, false),
        ] {
            let ws = &wire["screens"][monitor]["workspaces"][slot];
            assert_eq!(ws["manual_layout"], manual);
            assert_eq!(ws["automatic_layout"], automatic);
            assert!(ws.get("layout_source").is_none());
        }
        let saved: Session = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&saved).unwrap(), wire);

        let cfg = MotionConfig::from_toml_str(
            "[[workspaces]]\nname = 'main'\nworkspace = 1\nmode = 'rows'",
        )
        .unwrap();
        let mut live = screens();
        open(&mut live, 1, 0, 1, None);
        open(&mut live, 2, 1, 1, None);
        live.configure_profiles(&cfg, false);
        assert!(saved.restore(
            &mut live,
            &keys(),
            ids(&original),
            &[],
            &mut Disconnected::default()
        ));
        let modes = |m: &WorkspaceModel| [0, 1].map(|i| m.workspace_layout_mode(i, 1).unwrap());
        assert_eq!(modes(&live), [Rows, Dwindle]);
        assert_eq!(live.workspace_layout_mode(0, 2), Some(EqualColumns));
        let mut cfg = std::sync::Arc::try_unwrap(cfg).unwrap();
        cfg.workspaces[0].mode = Some(Scrolling);
        cfg.auto_layouts.push(rule);
        live.configure_profiles(&cfg, false);
        assert_eq!(modes(&live), [Grid, Dwindle]);
        live.move_workspace(0).unwrap();
        assert_eq!(modes(&live), [Dwindle, Scrolling]);
        live.refresh_layouts();
        assert_eq!(modes(&live), [Dwindle, Grid]);
        live.configure_auto_layouts(&[]);
        assert_eq!(modes(&live), [Dwindle, Scrolling]);
        live.reset_layout(0, 1);
        assert_eq!(modes(&live), [Scrolling, Scrolling]);
    }

    #[test]
    fn v1_missing_layout_flags_default_to_false() {
        let expected = serde_json::to_value(AuthoritativeWorkspace::default()).unwrap();
        let mut legacy = expected.clone();
        let fields = legacy.as_object_mut().unwrap();
        fields.remove("manual_layout");
        fields.remove("automatic_layout");
        let restored: AuthoritativeWorkspace = serde_json::from_value(legacy).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), expected);
    }

    #[test]
    fn a_session_from_before_the_strips_still_loads() {
        let mut m = screens();
        for id in 1..=3 {
            open(&mut m, id, 0, 1, None);
        }
        let session = Session::capture(&m, &keys(), ids(&m));
        let mut wire = serde_json::to_value(session).unwrap();
        for screen in wire["screens"].as_array_mut().unwrap() {
            for ws in screen["workspaces"].as_array_mut().unwrap() {
                ws["scroll_start"] = 1.into();
                for tile in ws["equal_tiles"].as_array_mut().unwrap() {
                    let tile = tile.as_object_mut().unwrap();
                    assert!(tile.remove("below").is_some() && tile.remove("width").is_some());
                }
            }
        }
        let saved: Session = serde_json::from_value(wire).unwrap();
        let mut live = screens();
        for id in [3, 1, 2] {
            open(&mut live, id, 0, 1, None);
        }
        let mut cache = Disconnected::default();
        assert!(saved.restore(&mut live, &keys(), ids(&m), &[], &mut cache));
        assert_eq!(visible(&live), visible(&m));
    }

    #[test]
    fn dragged_float_keeps_its_user_position_and_moves_to_the_active_workspace() {
        let mut m = screens();
        m.switch_workspace(Some(0), 3).unwrap();
        open(&mut m, 1, 1, 1, Some(Rect::new(300, 200, 720, 510)));
        let moved = Rect::new(-900, 270, 720, 510);
        m.record_float_drop(WindowId(1), moved);
        assert_eq!(m.window(WindowId(1)).unwrap().workspace, 3);
        assert_eq!(m.window(WindowId(1)).unwrap().monitor, 0);
        assert_eq!(visible(&m), [(WindowId(1), moved)]);
    }

    #[test]
    fn fixed_floats_stay_reachable_on_negative_origins_and_after_removal() {
        for path in 0..3 {
            let mut m = screens();
            open(&mut m, 1, 1, 1, Some(Rect::new(600, 300, 800, 600)));
            match path {
                0 => m.move_and_follow(None, Some(0), 2).unwrap(),
                1 => m.swap_direction(Direction::Left).unwrap(),
                _ => {
                    m.remove_monitor(1).unwrap();
                }
            }
            let rect = visible(&m)[0].1;
            assert_eq!((rect.width, rect.height), (800, 600));
            assert!(rect.left() >= -1080 && rect.right() <= 0);
            assert_eq!(m.window(WindowId(1)).unwrap().monitor, 0);
        }
    }

    #[test]
    fn empty_workspace_and_detached_preset_survive_a_clean_restart() {
        let mut m = screens();
        m.switch_workspace(Some(0), 8).unwrap();
        m.set_workspace_layout_mode(0, 8, LayoutMode::Rows).unwrap();
        m.save_layout();
        m.switch_workspace(Some(0), 2).unwrap();
        m.switch_workspace(Some(1), 3).unwrap();
        let single = || WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        let only = ["main".to_owned()];
        let mut cache = Disconnected::default();
        let single_model = cache.reconcile(&m, &keys(), single(), &only).unwrap();
        let saved = Session::capture(&single_model, &only, HashMap::new()).with_detached(&cache);
        let mut restarted = single();
        let mut cache = Disconnected::default();
        assert!(!saved.restore(&mut restarted, &only, HashMap::new(), &[], &mut cache));
        assert_eq!(restarted.active_workspace(0), Some(3));
        let mut back = cache
            .reconcile(&restarted, &only, screens(), &keys())
            .unwrap();
        back.switch_workspace(Some(0), 8).unwrap();
        back.set_workspace_layout_mode(0, 8, LayoutMode::Grid)
            .unwrap();
        back.load_layout();
        assert_eq!(back.workspace_layout_mode(0, 8), Some(LayoutMode::Rows));
    }

    #[test]
    fn hotplug_restores_survivors_and_respects_manual_moves_while_detached() {
        let mut m = screens();
        open(&mut m, 1, 1, 1, None);
        open(&mut m, 2, 0, 2, None);
        open(&mut m, 3, 0, 2, None);
        open(&mut m, 4, 0, 2, Some(Rect::new(-850, 310, 520, 400)));
        m.set_workspace_layout_mode(0, 2, LayoutMode::Rows).unwrap();
        let mut cache = Disconnected::default();
        let single = WorkspaceModel::new(vec![spec("changed", 0, 2880, 1800, 168)], 0).unwrap();
        let only = ["main".to_owned()];
        let mut detached = cache.reconcile(&m, &keys(), single, &only).unwrap();
        assert_eq!(detached.monitor_count(), 1);
        assert_eq!(detached.active_workspace(0), Some(2));
        assert_eq!(detached.focused_window(), Some(WindowId(4)));
        assert!(visible(&detached).iter().all(|(_, r)| r.left() >= 0));
        detached.close_window(Some(WindowId(3))).unwrap();
        detached
            .move_and_follow(Some(WindowId(2)), Some(0), 3)
            .unwrap();
        let m = cache
            .reconcile(&detached, &only, screens(), &keys())
            .unwrap();
        assert_eq!(m.window(WindowId(2)).unwrap().monitor, 1);
        assert_eq!(m.active_workspace(1), Some(3));
        assert_eq!(m.window(WindowId(4)).unwrap().monitor, 0);
        assert_eq!(m.active_workspace(0), Some(2));
        assert_eq!(m.workspace_layout_mode(0, 2), Some(LayoutMode::Rows));
        assert!(m.window(WindowId(3)).is_none());
        assert_eq!(m.all_windows().count(), 3);
        assert!(visible(&m).contains(&(WindowId(4), Rect::new(-850, 310, 520, 400))));
    }

    #[test]
    fn reordered_displays_use_new_dpi_work_areas_and_keep_focus() {
        let mut m = screens();
        open(&mut m, 1, 0, 3, None);
        open(&mut m, 2, 1, 2, None);
        let target = WorkspaceModel::new(
            vec![
                spec("display3", -2560, 2560, 1440, 144),
                spec("display1", 0, 1440, 2560, 192),
            ],
            0,
        )
        .unwrap();
        let m = Disconnected::default()
            .reconcile(&m, &keys(), target, &["main".into(), "portrait".into()])
            .unwrap();
        assert_eq!(m.focused_monitor(), 0);
        assert_eq!(m.active_workspace(1), Some(3));
        assert_eq!(m.window(WindowId(1)).unwrap().monitor, 1);
        assert_eq!(
            visible(&m)[0],
            (WindowId(2), Rect::new(-2548, 12, 2536, 1376))
        );
        assert_eq!(visible(&m)[1], (WindowId(1), Rect::new(16, 16, 1408, 2488)));
    }

    #[test]
    fn restart_keeps_stacks_and_promotes_survivors_in_place() {
        let mut m = screens();
        for i in 1..=3 {
            open(&mut m, i, 1, 1, None);
        }
        m.stack(Direction::Left).unwrap();
        m.set_workspace_layout_mode(1, 1, LayoutMode::Dwindle)
            .unwrap();
        let original = visible(&m);
        for count in [3, 2] {
            let mut fresh = screens();
            for i in 1..=count {
                open(&mut fresh, i, 1, 1, None);
            }
            let live = ids(&fresh);
            assert!(Session::capture(&m, &keys(), ids(&m)).restore(
                &mut fresh,
                &keys(),
                live,
                &[],
                &mut Disconnected::default()
            ));
            assert_eq!(
                visible(&fresh).iter().map(|p| p.1).collect::<Vec<_>>(),
                original.iter().map(|p| p.1).collect::<Vec<_>>()
            );
            if count == 3 {
                assert_eq!(
                    fresh.stack_members(WindowId(2)),
                    Some([WindowId(3), WindowId(2)].as_slice())
                );
                fresh.cycle_stack(false).unwrap();
                assert_eq!(fresh.focused_window(), Some(WindowId(2)));
            } else {
                assert!(fresh.stack_members(WindowId(2)).is_none());
            }
        }
    }

    #[test]
    fn saved_layout_round_trips_with_changed_discovery_order_and_partial_survival() {
        for layout in [
            LayoutMode::EqualColumns,
            LayoutMode::VerticalStack,
            LayoutMode::Dwindle,
        ] {
            let mut m = screens();
            open(&mut m, 1, 0, 3, Some(Rect::new(-820, 220, 520, 540)));
            open(&mut m, 2, 1, 1, None);
            for id in 3..=5 {
                open(&mut m, id, 1, 5, None);
            }
            m.set_workspace_layout_mode(1, 5, layout).unwrap();
            m.focus_window(WindowId(3)).unwrap();
            m.resize_focused(ResizeAxis::Width, 8).unwrap();
            let snap = Session::capture(&m, &keys(), ids(&m));
            let path = std::env::temp_dir().join(format!(
                "motionwm-restore-{}-{layout:?}.json",
                std::process::id()
            ));
            snap.save(&path).unwrap();
            snap.save(&path).unwrap();
            let mut fresh = screens();
            for id in (1..=5).rev() {
                fresh
                    .open_window(
                        WindowId(6 - id),
                        m.window(WindowId(id)).unwrap().handle,
                        Some(1),
                        Some(1),
                        None,
                    )
                    .unwrap();
            }
            let live = ids(&fresh);
            assert!(Session::load(&path).unwrap().restore(
                &mut fresh,
                &keys(),
                live,
                &[],
                &mut Disconnected::default()
            ));
            assert_eq!(fresh.active_workspace(0), Some(3));
            assert_eq!(fresh.active_workspace(1), Some(5));
            assert_eq!(fresh.focused_window(), Some(WindowId(3)));
            let expected: Vec<_> = visible(&m)
                .into_iter()
                .map(|(w, r)| (WindowId(6 - w.0), r))
                .collect();
            assert_eq!(visible(&fresh), expected);
            // A reused HWND and PID must not inherit an earlier process's hidden slot.
            let mut changed = screens();
            open(&mut changed, 2, 1, 1, None);
            open(&mut changed, 3, 1, 1, None);
            let mut live = ids(&changed);
            live.get_mut(&WindowId(2)).unwrap().started += 1;
            assert!(Session::load(&path).unwrap().restore(
                &mut changed,
                &keys(),
                live,
                &[],
                &mut Disconnected::default()
            ));
            assert_eq!(changed.window(WindowId(2)).unwrap().workspace, 5);
            assert_eq!(visible(&changed).len(), 2);
            assert_eq!(changed.all_windows().count(), 2);
            fs::write(&path, b"{broken").unwrap();
            assert!(Session::load(&path).is_none());
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn restored_focus_falls_back_to_the_first_tile_or_the_top_float() {
        let open_four = |m: &mut WorkspaceModel| {
            open(m, 1, 1, 1, None);
            open(m, 2, 1, 1, None);
            open(m, 3, 1, 1, Some(Rect::new(600, 300, 400, 300)));
            open(m, 4, 1, 1, Some(Rect::new(650, 350, 400, 300)));
        };
        // Focused float: there is no tile history, so the first tile is the target.
        let mut original = screens();
        open_four(&mut original);
        original.focus_window(WindowId(4)).unwrap();
        let wire =
            serde_json::to_value(Session::capture(&original, &keys(), ids(&original))).unwrap();
        assert!(
            wire["screens"][1]["workspaces"][0]
                .get("recent_focus")
                .is_none()
        );
        let saved: Session = serde_json::from_value(wire).unwrap();
        let mut fresh = screens();
        open_four(&mut fresh);
        let live = ids(&fresh);
        assert!(saved.restore(&mut fresh, &keys(), live, &[], &mut Disconnected::default()));
        assert_eq!(fresh.focused_window(), Some(WindowId(4)));
        fresh.toggle_focus_floating().unwrap();
        assert_eq!(fresh.focused_window(), Some(WindowId(1)));

        // Focused tile: without float history the last (top) float is the target.
        let mut original = screens();
        open_four(&mut original);
        original.focus_window(WindowId(1)).unwrap();
        let saved = Session::capture(&original, &keys(), ids(&original));
        let mut fresh = screens();
        open_four(&mut fresh);
        let live = ids(&fresh);
        assert!(saved.restore(&mut fresh, &keys(), live, &[], &mut Disconnected::default()));
        assert_eq!(fresh.focused_window(), Some(WindowId(1)));
        fresh.toggle_focus_floating().unwrap();
        assert_eq!(fresh.focused_window(), Some(WindowId(4)));
    }

    #[test]
    fn disconnect_reconcile_preserves_last_used_tile_in_focus_history() {
        let mut old = screens();
        // Surviving main monitor (index 1): tile 1, tile 2, and float 10.
        open(&mut old, 1, 1, 1, None);
        open(&mut old, 2, 1, 1, None);
        open(&mut old, 10, 1, 1, Some(Rect::new(600, 300, 400, 300)));
        // Disconnecting portrait monitor (index 0): tile 3.
        open(&mut old, 3, 0, 1, None);

        // User worked in tile 1, then switched focus to float 10.
        old.focus_window(WindowId(1)).unwrap();
        old.focus_window(WindowId(10)).unwrap();
        assert_eq!(old.focused_window(), Some(WindowId(10)));

        let next = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        let mut dis = Disconnected::default();
        let mut reconciled = dis
            .reconcile(&old, &keys(), next, &["main".into()])
            .unwrap();

        // Reconciled tile 3 was appended without taking user focus; toggling from float 10
        // must still return to tile 1, not tile 3.
        assert_eq!(reconciled.focused_window(), Some(WindowId(10)));
        reconciled.toggle_focus_floating().unwrap();
        assert_eq!(reconciled.focused_window(), Some(WindowId(1)));
    }

    #[test]
    fn disconnect_reconcile_keeps_restored_focused_window_at_focus_mru_head() {
        let mut old = screens();
        // Surviving main monitor (index 1): window B.
        open(&mut old, 2, 1, 1, None);
        // Disconnecting monitor (index 0): window A.
        open(&mut old, 1, 0, 1, None);

        // Focus B then A so A is focused on the monitor that disconnects and MRU is [A, B].
        old.focus_window(WindowId(2)).unwrap();
        old.focus_window(WindowId(1)).unwrap();
        assert_eq!(old.focused_window(), Some(WindowId(1)));
        assert_eq!(old.focus_mru(), &[WindowId(1), WindowId(2)]);

        let next = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        let mut dis = Disconnected::default();
        let reconciled = dis
            .reconcile(&old, &keys(), next, &["main".into()])
            .unwrap();

        assert_eq!(reconciled.focused_window(), Some(WindowId(1)));
        assert_eq!(
            reconciled.focus_mru(),
            &[WindowId(1), WindowId(2)],
            "focus_mru must stay synced with restored focus A so first Alt-Tab step picks B"
        );
    }

    #[test]
    fn session_restore_preserves_saved_focus_mru_for_disconnected_monitor_fallback_windows() {
        let mut original = screens();
        // Monitor 0 (will be disconnected on restart): windows A=1, B=2.
        open(&mut original, 1, 0, 1, None);
        open(&mut original, 2, 0, 1, None);
        // Monitor 1 (stays connected as "main"): window C=3.
        open(&mut original, 3, 1, 1, None);

        // Focus order A -> B -> C so saved focus_mru is [C, B, A].
        original.focus_window(WindowId(1)).unwrap();
        original.focus_window(WindowId(2)).unwrap();
        original.focus_window(WindowId(3)).unwrap();
        assert_eq!(
            original.focus_mru(),
            &[WindowId(3), WindowId(2), WindowId(1)]
        );

        let saved = Session::capture(&original, &keys(), ids(&original));

        // Restart with only "main" connected; all three windows are rediscovered on monitor 0.
        let mut restarted = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        for id in 1..=3 {
            let fp = original.window(WindowId(id)).unwrap().handle;
            restarted
                .open_window(WindowId(id), fp, Some(0), Some(1), None)
                .unwrap();
        }
        let live = ids(&restarted);
        let mut dis = Disconnected::default();
        assert!(saved.restore(&mut restarted, &["main".into()], live, &[], &mut dis,));
        assert_eq!(restarted.focused_window(), Some(WindowId(3)));
        assert_eq!(
            restarted.focus_mru(),
            &[WindowId(3), WindowId(2), WindowId(1)],
            "restored fallback windows from disconnected monitor must keep saved MRU order"
        );
    }

    #[test]
    fn legacy_minimized_and_fullscreen_modes_deserialize_without_saved_float() {
        let legacy_min: WindowMode =
            serde_json::from_str(r#"{"Minimized":{"previous_was_floating":true}}"#).unwrap();
        assert_eq!(
            legacy_min,
            WindowMode::Minimized {
                previous_was_floating: true,
                floating: None,
            }
        );
        let legacy_fs: WindowMode =
            serde_json::from_str(r#"{"Fullscreen":{"previous_was_floating":true}}"#).unwrap();
        assert_eq!(
            legacy_fs,
            WindowMode::Fullscreen {
                previous_was_floating: true,
                floating: None,
                to_edges: false,
            }
        );

        let usable = Rect::new(119, 32, 2729, 1736);
        let restored = WindowMode::restore_float(None, usable);
        assert_eq!(restored, WindowMode::centered_float(usable));
        if let WindowMode::Floating { rect, .. } = restored {
            assert!(rect.width < usable.width && rect.height < usable.height);
        } else {
            panic!("expected centered float fallback");
        }
    }

    #[test]
    fn restart_preserves_saved_float_dimensions_under_manager_fullscreen() {
        let mut original = screens();
        let custom = Rect::new(400, 200, 900, 600);
        open(&mut original, 1, 1, 1, Some(custom));
        original.toggle_fullscreen().unwrap();
        let saved = Session::capture(&original, &keys(), ids(&original));

        // On restart, a Float-rule window is rediscovered as Floating at its fullscreen size.
        let mut fresh = screens();
        let mon_rect = fresh.monitor_spec(1).unwrap().monitor_rect;
        open(&mut fresh, 1, 1, 1, Some(mon_rect));
        let live = ids(&fresh);
        assert!(saved.restore(&mut fresh, &keys(), live, &[], &mut Disconnected::default()));

        // Exiting manager fullscreen must restore the saved pre-fullscreen dimensions, not mon_rect.
        fresh.toggle_fullscreen().unwrap();
        assert!(matches!(
            fresh.window(WindowId(1)).unwrap().mode,
            WindowMode::Floating { rect, .. } if rect == custom
        ));
    }

    #[test]
    fn disconnect_reconcile_demotes_colliding_fullscreen_float_and_clears_dpi_minimum() {
        let mut old = screens();
        // Monitor 0 (96 DPI portrait) holds a customized float in manager fullscreen.
        let custom = Rect::new(-900, 200, 600, 400);
        open(&mut old, 1, 0, 1, Some(custom));
        old.set_min_size(WindowId(1), Some((400, 300))).unwrap();
        old.toggle_fullscreen().unwrap();
        // Surviving monitor 1 (168 DPI main) already has a fullscreen tiled window.
        open(&mut old, 2, 1, 1, None);
        old.focus_window(WindowId(2)).unwrap();
        old.toggle_fullscreen().unwrap();

        let next = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        let mut dis = Disconnected::default();
        let reconciled = dis
            .reconcile(&old, &keys(), next, &["main".into()])
            .unwrap();

        let migrated = reconciled.window(WindowId(1)).unwrap();
        assert_eq!(migrated.min_size, None);
        assert!(matches!(
            migrated.mode,
            WindowMode::Floating { rect, .. } if rect.width == custom.width && rect.height == custom.height
        ));
    }

    #[test]
    fn session_round_trips_pinned_scratchpads_and_special_workspace() {
        let mut original = screens();
        for id in 1..=5 {
            open(&mut original, id, 1, 1, None);
        }
        // 2 = pinned, 3 = unnamed stashed scratchpad, 4 = named scratchpad (hidden), 5 = special workspace.
        original.focus_window(WindowId(2)).unwrap();
        original.toggle_pin().unwrap();
        original.focus_window(WindowId(3)).unwrap();
        original.move_to_scratchpad().unwrap();
        original
            .bind_named_scratchpad(0, WindowId(4), false)
            .unwrap();
        original.focus_window(WindowId(5)).unwrap();
        original.move_to_special_workspace().unwrap();
        original.toggle_special_workspace().unwrap();

        let captured = Session::capture(&original, &keys(), ids(&original));
        let json = serde_json::to_vec(&captured).unwrap();
        let loaded: Session = serde_json::from_slice(&json).unwrap();

        // Rediscover windows with reversed IDs to prove identity remapping works end-to-end.
        let mut fresh = screens();
        for id in (1..=5).rev() {
            fresh
                .open_window(
                    WindowId(10 + id),
                    original.window(WindowId(id)).unwrap().handle,
                    Some(1),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        let live = ids(&fresh);
        assert!(loaded.restore(&mut fresh, &keys(), live, &[], &mut Disconnected::default()));

        assert!(fresh.is_pinned(WindowId(12)));
        assert!(fresh.is_stashed_scratchpad(WindowId(13)));
        assert_eq!(fresh.scratchpad_window(0), Some(WindowId(14)));
        assert!(fresh.is_stashed_scratchpad(WindowId(14)));
        assert!(fresh.is_in_special_workspace(WindowId(15)));
        assert_eq!(fresh.special_workspace_open_monitor(), Some(1));

        // Unpinning a restored window originally pinned from tiling returns it to tiling.
        fresh.focus_window(WindowId(12)).unwrap();
        fresh.toggle_pin().unwrap();
        assert!(!fresh.is_pinned(WindowId(12)));
        assert_eq!(fresh.window(WindowId(12)).unwrap().mode, WindowMode::Tiling);
    }

    #[test]
    fn session_restore_remaps_named_scratchpads_special_key_and_disconnected_monitor_rects() {
        let cfg1 = crate::config::MotionConfig::from_toml_str(
            r#"
            [[scratchpads]]
            name = "term"
            process_equals = "wt"
            centered = false

            [[scratchpads]]
            name = "music"
            process_equals = "spotify"
            centered = false
            "#,
        )
        .unwrap();
        let mut original = screens();
        original.follow_config(None, &cfg1, true);
        // Monitor 0 is "portrait" (x=-1080..0), monitor 1 is "main" (x=0..2880).
        open(&mut original, 1, 0, 1, Some(Rect::new(-900, 120, 400, 300)));
        open(&mut original, 2, 0, 1, Some(Rect::new(-860, 150, 420, 310)));
        open(&mut original, 3, 0, 1, None);
        original
            .bind_named_scratchpad(0, WindowId(1), false)
            .unwrap();
        original.focus_window(WindowId(2)).unwrap();
        original.move_to_scratchpad().unwrap();
        original.focus_window(WindowId(3)).unwrap();
        original.move_to_special_workspace().unwrap();
        original.toggle_special_workspace().unwrap();
        assert_eq!(original.special_workspace_open_monitor(), Some(0));

        let captured = Session::capture(&original, &keys(), ids(&original));
        let json = serde_json::to_vec(&captured).unwrap();
        let loaded: Session = serde_json::from_slice(&json).unwrap();

        // Swap monitor order [main, portrait] and swap rule order [music, term] on restore.
        let cfg2 = crate::config::MotionConfig::from_toml_str(
            r#"
            [[scratchpads]]
            name = "music"
            process_equals = "spotify"
            centered = false

            [[scratchpads]]
            name = "term"
            process_equals = "wt"
            centered = false
            "#,
        )
        .unwrap();
        let mut swapped = WorkspaceModel::new(
            vec![
                spec("main", 0, 2880, 1800, 168),
                spec("portrait", -1080, 1080, 1920, 120),
            ],
            0,
        )
        .unwrap();
        swapped.follow_config(None, &cfg2, true);
        for id in 1..=3 {
            swapped
                .open_window(
                    WindowId(20 + id),
                    original.window(WindowId(id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        let swapped_keys = vec!["main".to_owned(), "portrait".to_owned()];
        let live = ids(&swapped);
        assert!(loaded.restore(
            &mut swapped,
            &swapped_keys,
            live,
            &[],
            &mut Disconnected::default()
        ));
        // Special workspace stays on display key "portrait" (now index 1), and "term" remaps to slot 1.
        assert_eq!(swapped.special_workspace_open_monitor(), Some(1));
        assert_eq!(swapped.scratchpad_window(1), Some(WindowId(21)));

        // Now restore with "portrait" disconnected (only "main" connected): stashed scratchpad 22
        // and named scratchpad 21 must relocate from "portrait" (x < 0) onto "main" (x >= 0).
        let loaded_disc: Session = serde_json::from_slice(&json).unwrap();
        let mut single = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        single.follow_config(None, &cfg2, true);
        for id in 1..=3 {
            single
                .open_window(
                    WindowId(30 + id),
                    original.window(WindowId(id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        let single_keys = vec!["main".to_owned()];
        let live_single = ids(&single);
        assert!(loaded_disc.restore(
            &mut single,
            &single_keys,
            live_single,
            &[],
            &mut Disconnected::default()
        ));
        assert_eq!(single.special_workspace_open_monitor(), Some(0));
        if let WindowMode::Floating { rect, .. } = single.window(WindowId(32)).unwrap().mode {
            assert!(
                rect.x >= 0,
                "restored stashed scratchpad should relocate onto connected display, got {rect:?}"
            );
        } else {
            panic!("expected floating mode on restored scratchpad");
        }
        if let WindowMode::Floating { rect, .. } = single.window(WindowId(31)).unwrap().mode {
            assert!(
                rect.x >= 0,
                "restored named scratchpad should relocate onto connected display, got {rect:?}"
            );
        } else {
            panic!("expected floating mode on restored named scratchpad");
        }
    }

    #[test]
    fn reconcile_preserves_shown_scratchpads_special_minimized_and_normal_focus() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [[scratchpads]]
            name = "term"
            process_equals = "wt"
            "#,
        )
        .unwrap();
        let mut model = screens();
        model.follow_config(None, &cfg, true);

        // Monitor 0 ("portrait") will disconnect: put a shown unnamed scratchpad (1) and a shown
        // named scratchpad (2) on it.
        open(&mut model, 1, 0, 1, Some(Rect::new(-900, 100, 400, 300)));
        model.focus_window(WindowId(1)).unwrap();
        model.move_to_scratchpad().unwrap();
        model.toggle_scratchpad(None).unwrap();
        assert_eq!(model.focused_window(), Some(WindowId(1)));

        open(&mut model, 2, 0, 1, Some(Rect::new(-850, 150, 420, 320)));
        model.bind_named_scratchpad(0, WindowId(2), true).unwrap();

        // Monitor 1 ("main") stays connected: normal tile (10), special tile (11), and minimized
        // special window (12), with focus on special tile (11).
        open(&mut model, 10, 1, 1, None);
        open(&mut model, 11, 1, 1, None);
        open(&mut model, 12, 1, 1, None);
        model.focus_window(WindowId(11)).unwrap();
        model.move_to_special_workspace().unwrap();
        model.focus_window(WindowId(12)).unwrap();
        model.move_to_special_workspace().unwrap();
        model.toggle_special_workspace().unwrap();
        model.focus_window(WindowId(12)).unwrap();
        model.minimize_window(WindowId(12)).unwrap();
        model.focus_window(WindowId(11)).unwrap();
        assert_eq!(model.focused_window(), Some(WindowId(11)));

        // Disk JSON omits special.minimized (consistent with startup discovery skipping minimized windows).
        let wire = serde_json::to_value(Session::capture(&model, &keys(), ids(&model))).unwrap();
        assert!(
            wire["scratchpads"]["special"].get("minimized").is_none(),
            "special.minimized must not serialize to disk session.json"
        );

        // Live display hotplug disconnecting "portrait" keeps shown scratchpads, special.minimized,
        // and does not overwrite main WS 1 focus with special window 11.
        let mut single = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        single.follow_config(None, &cfg, true);
        let mut cache = Disconnected::default();
        let mut reconciled = cache
            .reconcile(&model, &keys(), single, &["main".to_owned()])
            .unwrap();
        assert!(
            reconciled.scratchpad.unnamed_shown.contains(&WindowId(1)),
            "shown unnamed scratchpad from disconnected monitor must remain in unnamed_shown"
        );
        assert!(
            reconciled.scratchpad.unnamed_order.contains(&WindowId(1)),
            "shown unnamed scratchpad from disconnected monitor must remain in unnamed_order"
        );
        assert_eq!(
            reconciled.scratchpad_window(0),
            Some(WindowId(2)),
            "shown named scratchpad from disconnected monitor must keep slot binding"
        );
        assert!(
            reconciled
                .scratchpad
                .special
                .minimized
                .contains(&WindowId(12)),
            "live hotplug reconcile must keep minimized special member in memory"
        );

        // Closing the last visible special window (11) must fall back to a live window on WS 1
        // (10), never to the removed special window ID (11).
        reconciled.close_window(Some(WindowId(11))).unwrap();
        assert_ne!(reconciled.focused_window(), Some(WindowId(11)));
        assert_eq!(reconciled.focused_window(), Some(WindowId(10)));
    }

    #[test]
    fn round3_reconcile_and_restore_edge_cases() {
        // 1. Live hotplug retains source area for minimized special floats (relocating custom size),
        //    rebuilds unnamed_order in exact saved order, places fallback pins on active WS, and
        //    excludes stashed floats from cached normal-workspace restoration on reconnect.
        let niri_cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [layout]
            style = "niri"
            "#,
        )
        .unwrap();
        let mut model = screens();
        model.follow_config(None, &niri_cfg, true);

        // Put a floating pin (1) on disconnected monitor 0 ("portrait") WS 3, and a normal tile (2)
        // on staying monitor 1 ("main") WS 1.
        open(&mut model, 2, 1, 1, None);
        model.switch_workspace(Some(0), 2).unwrap();
        open(&mut model, 30, 0, 2, None);
        model.switch_workspace(Some(0), 3).unwrap();
        open(&mut model, 1, 0, 3, Some(Rect::new(-900, 200, 420, 310)));
        model.focus_window(WindowId(1)).unwrap();
        model.toggle_pin().unwrap();
        assert!(model.is_pinned(WindowId(1)));

        // Minimized special float (3) on portrait with custom size 340x220.
        open(&mut model, 3, 0, 1, Some(Rect::new(-950, 240, 340, 220)));
        model.focus_window(WindowId(3)).unwrap();
        model.move_to_special_workspace().unwrap();
        model.switch_workspace(Some(0), 1).unwrap();
        model.toggle_special_workspace().unwrap();
        model.focus_window(WindowId(3)).unwrap();
        model.minimize_window(WindowId(3)).unwrap();

        // Unnamed scratchpads in order [10, 11, 12, 13]: show 10 & 12 on portrait, stash 11 & 13.
        for id in 10..=13 {
            open(&mut model, id, 0, 1, Some(Rect::new(-800, 100, 360, 260)));
            model.focus_window(WindowId(id)).unwrap();
            model.move_to_scratchpad().unwrap();
        }
        // Pop 10, focus 30 (normal), pop 11, hide 11, pop 12 -> 10 & 12 shown, 11 & 13 stashed.
        model.focus_window(WindowId(30)).unwrap();
        model.toggle_scratchpad(None).unwrap(); // pops 10
        model.focus_window(WindowId(30)).unwrap();
        model.toggle_scratchpad(None).unwrap(); // pops 11
        model.toggle_scratchpad(None).unwrap(); // hides 11 -> stash [12, 13, 11]
        model.focus_window(WindowId(30)).unwrap();
        model.toggle_scratchpad(None).unwrap(); // pops 12 -> shown [10, 12], stash [13, 11]
        // Also an ordinary float (40) on portrait that we will stash while portrait is detached.
        open(&mut model, 40, 0, 1, Some(Rect::new(-880, 300, 350, 250)));

        // Disconnect "portrait" (keep only "main").
        let mut single = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        single.follow_config(None, &niri_cfg, true);
        let mut cache = Disconnected::default();
        let mut reconciled = cache
            .reconcile(&model, &keys(), single, &["main".to_owned()])
            .unwrap();

        // Fallback floating pin (1) landed on main's active WS 1, stayed visible, and focusing it works.
        assert_eq!(reconciled.window(WindowId(1)).unwrap().workspace, 1);
        assert!(
            visible(&reconciled)
                .iter()
                .any(|(id, _)| *id == WindowId(1))
        );
        reconciled.focus_window(WindowId(1)).unwrap();

        // Saved traversal order [10, 11, 12, 13] preserved across fallback placement: cycling forward
        // from 10 must select 11 (not 12).
        assert_eq!(
            reconciled.scratchpad.unnamed_order,
            vec![WindowId(10), WindowId(11), WindowId(12), WindowId(13)]
        );
        reconciled.focus_window(WindowId(10)).unwrap();
        reconciled.cycle_scratchpad(false).unwrap();
        assert_eq!(reconciled.focused_window(), Some(WindowId(11)));

        // Minimized special float (3) relocated its SavedFloat onto main and preserves 340x220 size!
        if let WindowMode::Minimized {
            floating: Some(saved),
            ..
        } = reconciled.window(WindowId(3)).unwrap().mode
        {
            assert!(
                saved.rect.x >= 0,
                "minimized special float must relocate onto connected display, got {:?}",
                saved.rect
            );
            assert_eq!((saved.rect.width, saved.rect.height), (340, 220));
        } else {
            panic!("expected minimized floating mode on special window 3");
        }

        // Stash fallback float (40) while portrait is disconnected, then reconnect portrait ->
        // 40 must remain stashed (not pulled back onto portrait's normal workspace).
        reconciled.focus_window(WindowId(40)).unwrap();
        reconciled.move_to_scratchpad().unwrap();
        assert!(reconciled.is_stashed_scratchpad(WindowId(40)));
        let mut back_model = screens();
        back_model.follow_config(None, &niri_cfg, true);
        let reconnected = cache
            .reconcile(&reconciled, &["main".to_owned()], back_model, &keys())
            .unwrap();
        assert!(
            reconnected.is_stashed_scratchpad(WindowId(40)),
            "stashed fallback float must stay stashed after its original monitor reconnects"
        );

        // 2. Restart restore with absent monitor preserves pinned_from_tiling mode & unpin-to-tiling,
        //    and remaps special workspace above_fullscreen IDs.
        let mut orig = screens();
        open(&mut orig, 50, 0, 1, None);
        orig.focus_window(WindowId(50)).unwrap();
        orig.toggle_pin().unwrap(); // pinned from tiling on "portrait"
        open(&mut orig, 51, 1, 1, None);
        open(&mut orig, 52, 1, 1, Some(Rect::new(200, 200, 400, 300)));
        orig.focus_window(WindowId(51)).unwrap();
        orig.move_to_special_workspace().unwrap();
        orig.focus_window(WindowId(52)).unwrap();
        orig.move_to_special_workspace().unwrap();
        orig.toggle_special_workspace().unwrap();
        orig.focus_window(WindowId(52)).unwrap();
        orig.minimize_window(WindowId(52)).unwrap();
        orig.focus_window(WindowId(51)).unwrap();
        orig.toggle_fullscreen().unwrap();
        orig.focus_window(WindowId(52)).unwrap(); // restores 52 above special fullscreen 51!
        assert!(
            orig.scratchpad
                .special
                .workspace
                .above_fullscreen
                .contains(&WindowId(52))
        );

        let saved_json = serde_json::to_vec(&Session::capture(&orig, &keys(), ids(&orig))).unwrap();
        let loaded: Session = serde_json::from_slice(&saved_json).unwrap();
        // Restart with only "main" connected and new live WindowIds (150, 151, 152).
        let mut restarted = WorkspaceModel::new(vec![spec("main", 0, 2880, 1800, 168)], 0).unwrap();
        for (old_id, new_id) in [(50, 150), (51, 151), (52, 152)] {
            restarted
                .open_window(
                    WindowId(new_id),
                    orig.window(WindowId(old_id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        let live_ids = ids(&restarted);
        assert!(loaded.restore(
            &mut restarted,
            &["main".to_owned()],
            live_ids,
            &[],
            &mut Disconnected::default()
        ));
        // Special above_fullscreen remapped from 52 -> 152 so 152 stays visible above special fullscreen 151.
        assert_eq!(
            restarted.scratchpad.special.workspace.above_fullscreen,
            vec![WindowId(152)]
        );
        assert!(
            visible(&restarted)
                .iter()
                .any(|(id, _)| *id == WindowId(152))
        );
        // Window 150 (pinned from tiling on absent "portrait") retained its pin and unpins to Tiling.
        assert!(restarted.is_pinned(WindowId(150)));
        restarted.focus_window(WindowId(150)).unwrap();
        restarted.toggle_pin().unwrap();
        assert!(!restarted.is_pinned(WindowId(150)));
        assert_eq!(
            restarted.window(WindowId(150)).unwrap().mode,
            WindowMode::Tiling
        );
    }

    #[test]
    fn tag_mode_session_v2_roundtrip_and_v1_compat() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n",
        )
        .unwrap();
        let mut orig = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        orig.follow_config(None, &cfg, false);
        orig.open_with_tags(
            WindowId(1),
            Some(HandleFingerprint { hwnd: 101, pid: 11 }),
            Some(0),
            TagMask::from_tags(&[1, 3]).unwrap(),
            None,
            true,
        )
        .unwrap();
        orig.open_with_tags(
            WindowId(2),
            Some(HandleFingerprint { hwnd: 102, pid: 12 }),
            Some(0),
            TagMask::single(2).unwrap(),
            None,
            false,
        )
        .unwrap();
        orig.open_with_tags(
            WindowId(3),
            Some(HandleFingerprint { hwnd: 103, pid: 13 }),
            Some(0),
            TagMask::single(1).unwrap(),
            None,
            true,
        )
        .unwrap();
        orig.toggle_pin().unwrap(); // W3 pinned from tiling!
        orig.view_tag(Some(0), 3).unwrap();
        orig.view_tag(Some(0), 1).unwrap();
        orig.toggle_view_tag(Some(0), 2).unwrap();
        // Focus W2 (on tag 2) inside the combined {1, 2} view so live combined focus != tag 1 focus.
        orig.focus_window(WindowId(2)).unwrap();
        assert_eq!(orig.focused_window(), Some(WindowId(2)));

        let mon_keys = vec!["main".to_owned()];
        let session = Session::capture(&orig, &mon_keys, ids(&orig));
        assert_eq!(session.version, 2);
        let raw = serde_json::to_string(&session).unwrap();
        let loaded: Session = serde_json::from_str(&raw).unwrap();

        // Malformed TagMask values (0 or bits > 10) must fail deserialization cleanly.
        assert!(serde_json::from_str::<TagMask>("0").is_err());
        assert!(serde_json::from_str::<TagMask>("1024").is_err());
        assert_eq!(
            serde_json::from_str::<TagMask>("5").unwrap(),
            TagMask::from_tags(&[1, 3]).unwrap()
        );

        let mut restarted = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        restarted.follow_config(None, &cfg, false);
        for (old_id, new_id) in [(1, 10), (2, 20), (3, 30)] {
            restarted
                .open_window(
                    WindowId(new_id),
                    orig.window(WindowId(old_id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        // Also add an unmatched newly routed multi-tag window (40) on tags {2, 4}!
        restarted
            .open_with_tags(
                WindowId(40),
                Some(HandleFingerprint { hwnd: 104, pid: 14 }),
                Some(0),
                TagMask::from_tags(&[2, 4]).unwrap(),
                None,
                false,
            )
            .unwrap();
        let live_ids = ids(&restarted);
        assert!(loaded.restore(
            &mut restarted,
            &mon_keys,
            live_ids,
            &[WindowId(40)],
            &mut Disconnected::default()
        ));
        assert_eq!(restarted.tag_view_mask(0), TagMask::from_tags(&[1, 2]));
        assert_eq!(restarted.primary_tag(0), Some(1));
        assert_eq!(
            restarted.prev_tag_view(0),
            Some((TagMask::single(1).unwrap(), 1))
        );
        assert_eq!(restarted.focused_window(), Some(WindowId(20)));
        assert!(
            restarted.is_pinned(WindowId(30)),
            "pinned window must remain pinned across combined-view restart"
        );
        assert_eq!(
            restarted.window_tags(WindowId(10)),
            TagMask::from_tags(&[1, 3])
        );
        assert_eq!(restarted.window_tags(WindowId(20)), TagMask::single(2));
        assert_eq!(
            restarted.window_tags(WindowId(40)),
            TagMask::from_tags(&[2, 4]),
            "unmatched routed window must retain its full multi-tag mask"
        );
        let vis: Vec<WindowId> = visible(&restarted).into_iter().map(|(id, _)| id).collect();
        assert!(vis.contains(&WindowId(10)));
        assert!(vis.contains(&WindowId(20)));
        assert!(vis.contains(&WindowId(30)));
        assert!(
            vis.contains(&WindowId(40)),
            "unmatched routed window on displayed tag 2 must be visible in combined {{1, 2}} view"
        );

        // Restoring into a smaller tag limit (max = 2) clamps window_tags cleanly!
        let small_cfg = crate::config::MotionConfig::from_toml_str(
            "[layout]\nstyle = \"tags\"\nlocal_workspaces_per_monitor = 2\nmax_workspaces_per_monitor = 2\n",
        )
        .unwrap();
        let mut small = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        small.follow_config(None, &small_cfg, false);
        for (old_id, new_id) in [(1, 10), (2, 20)] {
            small
                .open_window(
                    WindowId(new_id),
                    orig.window(WindowId(old_id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        let small_loaded: Session = serde_json::from_str(&raw).unwrap();
        let small_live = ids(&small);
        assert!(small_loaded.restore(
            &mut small,
            &mon_keys,
            small_live,
            &[],
            &mut Disconnected::default()
        ));
        assert_eq!(
            small.window_tags(WindowId(10)),
            TagMask::single(1),
            "out-of-range tag 3 must be clamped to max_workspaces=2"
        );

        // Window saved ONLY on tags {3, 4} when limit drops to 2 (with active tag 2)
        // must clamp its saved assignment to {1} and land on tag 1, not active tag 2!
        let mut high_orig = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        high_orig.follow_config(None, &cfg, false);
        high_orig
            .open_with_tags(
                WindowId(50),
                Some(HandleFingerprint { hwnd: 501, pid: 51 }),
                Some(0),
                TagMask::from_tags(&[3, 4]).unwrap(),
                None,
                false,
            )
            .unwrap();
        high_orig
            .open_with_tags(
                WindowId(51),
                Some(HandleFingerprint { hwnd: 502, pid: 52 }),
                Some(0),
                TagMask::single(2).unwrap(),
                None,
                true,
            )
            .unwrap();
        high_orig.toggle_pin().unwrap(); // W51 saved pinned!
        high_orig
            .open_with_tags(
                WindowId(52),
                Some(HandleFingerprint { hwnd: 503, pid: 53 }),
                Some(0),
                TagMask::single(2).unwrap(),
                None,
                true,
            )
            .unwrap();
        high_orig.view_tag(Some(0), 2).unwrap();
        let high_raw =
            serde_json::to_string(&Session::capture(&high_orig, &mon_keys, ids(&high_orig)))
                .unwrap();
        let high_loaded: Session = serde_json::from_str(&high_raw).unwrap();

        let mut high_live = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        high_live.follow_config(None, &small_cfg, false);
        for (old_id, new_id) in [(50, 150), (51, 151), (52, 152)] {
            high_live
                .open_window(
                    WindowId(new_id),
                    high_orig.window(WindowId(old_id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        // Mark W151 as NativeFullscreen at discovery time -> must stay NativeFullscreen!
        high_live
            .set_native_fullscreen(WindowId(151), true)
            .unwrap();
        let high_ids = ids(&high_live);
        assert!(high_loaded.restore(
            &mut high_live,
            &mon_keys,
            high_ids,
            &[],
            &mut Disconnected::default()
        ));
        assert_eq!(
            high_live.window_tags(WindowId(150)),
            TagMask::single(1),
            "saved {{3, 4}} with max=2 must clamp to {{1}}, not active tag 2"
        );
        assert!(
            matches!(
                high_live.window(WindowId(151)).map(|w| w.mode),
                Some(WindowMode::NativeFullscreen { .. })
            ),
            "discovery-time NativeFullscreen must remain authoritative over saved pin"
        );

        // Disconnected::reconcile: (a) preserves surviving pinned window on single tag 1 when
        // a disconnected monitor drops a {1, 3} window with workspace=3; (b) rebuilds combined
        // view {1, 2} when a disconnected monitor drops a tag-2 window onto surviving monitor A.
        let mut dual = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        dual.follow_config(None, &cfg, false);
        dual.open_with_tags(
            WindowId(60),
            Some(HandleFingerprint { hwnd: 601, pid: 61 }),
            Some(0),
            TagMask::single(1).unwrap(),
            None,
            true,
        )
        .unwrap();
        dual.toggle_pin().unwrap(); // Pinned on surviving monitor "main" (tag 1)
        dual.open_with_tags(
            WindowId(61),
            Some(HandleFingerprint { hwnd: 602, pid: 62 }),
            Some(1),
            TagMask::from_tags(&[1, 3]).unwrap(),
            None,
            false,
        )
        .unwrap();
        dual.view_tag(Some(1), 3).unwrap(); // W61's managed.workspace == 3 on "side"
        let mut single_target =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        single_target.follow_config(None, &cfg, false);
        let mut cache = Disconnected::default();
        let rec = cache
            .reconcile(
                &dual,
                &["main".to_owned(), "side".to_owned()],
                single_target,
                &["main".to_owned()],
            )
            .unwrap();
        let rec_vis: Vec<WindowId> = visible(&rec).into_iter().map(|(id, _)| id).collect();
        assert!(
            rec_vis.contains(&WindowId(60)),
            "pinned window on surviving single tag 1 must not vanish on disconnect"
        );

        // Combined {1, 2} on surviving monitor "main" + tag-2 window from disconnected "side".
        let mut dual_comb = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        dual_comb.follow_config(None, &cfg, false);
        dual_comb
            .open_with_tags(
                WindowId(70),
                Some(HandleFingerprint { hwnd: 701, pid: 71 }),
                Some(0),
                TagMask::single(1).unwrap(),
                None,
                true,
            )
            .unwrap();
        dual_comb.toggle_view_tag(Some(0), 2).unwrap(); // "main" views {1, 2}
        dual_comb
            .open_with_tags(
                WindowId(71),
                Some(HandleFingerprint { hwnd: 702, pid: 72 }),
                Some(1),
                TagMask::single(2).unwrap(),
                None,
                false,
            )
            .unwrap();
        let mut comb_target =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        comb_target.follow_config(None, &cfg, false);
        let mut cache2 = Disconnected::default();
        let rec_comb = cache2
            .reconcile(
                &dual_comb,
                &["main".to_owned(), "side".to_owned()],
                comb_target,
                &["main".to_owned()],
            )
            .unwrap();
        let comb_vis: Vec<WindowId> = visible(&rec_comb).into_iter().map(|(id, _)| id).collect();
        assert!(
            comb_vis.contains(&WindowId(71)),
            "hotplug fallback window on displayed tag 2 must be visible in combined {{1, 2}} view"
        );

        // Legacy v1 session (saved from Hyprland with W1 on WS 1, W2 on WS 2) restores exact tags!
        let mut hypr = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        hypr.open_window(
            WindowId(1),
            Some(HandleFingerprint { hwnd: 201, pid: 21 }),
            Some(0),
            Some(1),
            None,
        )
        .unwrap();
        hypr.open_window(
            WindowId(2),
            Some(HandleFingerprint { hwnd: 202, pid: 22 }),
            Some(0),
            Some(2),
            None,
        )
        .unwrap();
        hypr.switch_workspace(Some(0), 2).unwrap();
        let v1_raw =
            serde_json::to_string(&Session::capture(&hypr, &mon_keys, ids(&hypr))).unwrap();
        let v1_session: Session = serde_json::from_str(&v1_raw).unwrap();
        assert_eq!(v1_session.version, 1);

        let mut restarted_v1 =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        restarted_v1.follow_config(None, &cfg, false);
        for (old_id, new_id) in [(1, 10), (2, 20)] {
            restarted_v1
                .open_window(
                    WindowId(new_id),
                    hypr.window(WindowId(old_id)).unwrap().handle,
                    Some(0),
                    Some(1),
                    None,
                )
                .unwrap();
        }
        let live_v1 = ids(&restarted_v1);
        assert!(v1_session.restore(
            &mut restarted_v1,
            &mon_keys,
            live_v1,
            &[],
            &mut Disconnected::default()
        ));
        assert_eq!(restarted_v1.primary_tag(0), Some(2));
        assert_eq!(restarted_v1.tag_view_mask(0), TagMask::single(2));
        assert_eq!(restarted_v1.window_tags(WindowId(10)), TagMask::single(1));
        assert_eq!(restarted_v1.window_tags(WindowId(20)), TagMask::single(2));
        assert_eq!(
            visible(&restarted_v1)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![WindowId(20)]
        );
        restarted_v1.view_tag(Some(0), 1).unwrap();
        assert_eq!(
            visible(&restarted_v1)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![WindowId(10)]
        );
    }

    #[test]
    fn tag_mode_round3_restore_and_hotplug_regressions() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n",
        )
        .unwrap();
        let mon_keys = vec!["main".to_owned()];

        // 1. NativeFullscreen app saved on tag 2 while tag 1 is active must NOT be moved back
        // to tag 2 and hidden on startup when discovered as NativeFullscreen.
        let mut live = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        live.follow_config(None, &cfg, false);
        live.open_with_tags(
            WindowId(1),
            Some(HandleFingerprint { hwnd: 501, pid: 51 }),
            Some(0),
            TagMask::single(1).unwrap(),
            None,
            true,
        )
        .unwrap();
        live.open_with_tags(
            WindowId(2),
            Some(HandleFingerprint { hwnd: 502, pid: 52 }),
            Some(0),
            TagMask::single(2).unwrap(),
            None,
            false,
        )
        .unwrap();
        let saved_nf = Session::capture(&live, &mon_keys, ids(&live));

        let mut restarted_nf =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        restarted_nf.follow_config(None, &cfg, false);
        restarted_nf
            .open_window(
                WindowId(11),
                Some(HandleFingerprint { hwnd: 501, pid: 51 }),
                Some(0),
                Some(1),
                None,
            )
            .unwrap();
        restarted_nf
            .open_window(
                WindowId(12),
                Some(HandleFingerprint { hwnd: 502, pid: 52 }),
                Some(0),
                Some(1),
                None,
            )
            .unwrap();
        restarted_nf
            .set_native_fullscreen(WindowId(12), true)
            .unwrap();
        let live_nf = ids(&restarted_nf);
        assert!(saved_nf.restore(
            &mut restarted_nf,
            &mon_keys,
            live_nf,
            &[],
            &mut Disconnected::default()
        ));
        assert_eq!(restarted_nf.primary_tag(0), Some(1));
        assert_eq!(
            restarted_nf.window_tags(WindowId(12)),
            TagMask::single(1),
            "NativeFullscreen window must stay on active tag 1 instead of being hidden on saved tag 2"
        );
        let nf_vis: Vec<WindowId> = visible(&restarted_nf)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(
            nf_vis.contains(&WindowId(12)),
            "NativeFullscreen window must remain visible at startup: {nf_vis:?}"
        );

        // 2. Active pin assigned to tag 3 while capturing combined view {1, 2} must stay placed
        // on the active view AND preserve its stored {3} tag assignment on both Session::restore
        // and Disconnected::reconcile.
        let mut pinned_comb =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        pinned_comb.follow_config(None, &cfg, false);
        pinned_comb
            .open_with_tags(
                WindowId(21),
                Some(HandleFingerprint { hwnd: 601, pid: 61 }),
                Some(0),
                TagMask::single(1).unwrap(),
                None,
                true,
            )
            .unwrap();
        pinned_comb
            .open_with_tags(
                WindowId(22),
                Some(HandleFingerprint { hwnd: 602, pid: 62 }),
                Some(0),
                TagMask::single(3).unwrap(),
                Some(Rect::new(100, 100, 400, 300)),
                true,
            )
            .unwrap();
        pinned_comb.toggle_pin().unwrap();
        pinned_comb.view_tag(Some(0), 1).unwrap();
        pinned_comb.toggle_view_tag(Some(0), 2).unwrap();
        assert_eq!(pinned_comb.window_tags(WindowId(22)), TagMask::single(3));

        let saved_pin_comb = Session::capture(&pinned_comb, &mon_keys, ids(&pinned_comb));
        let mut restarted_pin =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        restarted_pin.follow_config(None, &cfg, false);
        restarted_pin
            .open_window(
                WindowId(31),
                Some(HandleFingerprint { hwnd: 601, pid: 61 }),
                Some(0),
                Some(1),
                None,
            )
            .unwrap();
        restarted_pin
            .open_window(
                WindowId(32),
                Some(HandleFingerprint { hwnd: 602, pid: 62 }),
                Some(0),
                Some(1),
                Some(Rect::new(100, 100, 400, 300)),
            )
            .unwrap();
        let live_pin = ids(&restarted_pin);
        assert!(saved_pin_comb.restore(
            &mut restarted_pin,
            &mon_keys,
            live_pin,
            &[],
            &mut Disconnected::default()
        ));
        assert!(restarted_pin.is_pinned(WindowId(32)));
        assert_eq!(
            restarted_pin.window_tags(WindowId(32)),
            TagMask::single(3),
            "Session::restore must preserve pinned window's stored tag 3 assignment in combined view {{1, 2}}"
        );
        let pin_vis: Vec<WindowId> = visible(&restarted_pin)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(pin_vis.contains(&WindowId(32)));

        // Hotplug fallback on surviving monitor viewing {1, 2} with pinned window assigned to tag 3.
        let mut dual_pin = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        dual_pin.follow_config(None, &cfg, false);
        dual_pin
            .open_with_tags(
                WindowId(41),
                Some(HandleFingerprint { hwnd: 701, pid: 71 }),
                Some(0),
                TagMask::single(1).unwrap(),
                None,
                true,
            )
            .unwrap();
        dual_pin
            .open_with_tags(
                WindowId(42),
                Some(HandleFingerprint { hwnd: 702, pid: 72 }),
                Some(0),
                TagMask::single(3).unwrap(),
                Some(Rect::new(120, 120, 400, 300)),
                true,
            )
            .unwrap();
        dual_pin.toggle_pin().unwrap();
        dual_pin.view_tag(Some(0), 1).unwrap();
        dual_pin.toggle_view_tag(Some(0), 2).unwrap();
        let mut hotplug_target =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        hotplug_target.follow_config(None, &cfg, false);
        let mut disc_cache = Disconnected::default();
        let rec_pin = disc_cache
            .reconcile(
                &dual_pin,
                &["main".to_owned(), "side".to_owned()],
                hotplug_target,
                &["main".to_owned()],
            )
            .unwrap();
        assert!(rec_pin.is_pinned(WindowId(42)));
        assert_eq!(
            rec_pin.window_tags(WindowId(42)),
            TagMask::single(3),
            "Disconnected::reconcile must preserve pinned window's stored tag 3 assignment"
        );
        let rec_pin_vis: Vec<WindowId> = visible(&rec_pin).into_iter().map(|(id, _)| id).collect();
        assert!(rec_pin_vis.contains(&WindowId(42)));
    }

    #[test]
    fn tag_mode_round4_detached_pin_and_combined_fallback_regressions() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            "[layout]\nstyle = \"tags\"\nmax_workspaces_per_monitor = 5\n",
        )
        .unwrap();

        // 1. Detached screen metadata must NOT override a live retagged pin's tag mask or monitor!
        let mut dual = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        dual.follow_config(None, &cfg, false);
        dual.open_with_tags(
            WindowId(1),
            Some(HandleFingerprint { hwnd: 801, pid: 81 }),
            Some(0),
            TagMask::single(1).unwrap(),
            None,
            true,
        )
        .unwrap();
        dual.open_with_tags(
            WindowId(2),
            Some(HandleFingerprint { hwnd: 802, pid: 82 }),
            Some(1),
            TagMask::single(3).unwrap(),
            Some(Rect::new(2050, 120, 400, 300)),
            true,
        )
        .unwrap();
        dual.toggle_pin().unwrap();
        assert_eq!(dual.window_tags(WindowId(2)), TagMask::single(3));

        // Disconnect "side"; pin falls back onto "main", then user retags pin to tag 2 and views {1, 2}.
        let mut single_target =
            WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        single_target.follow_config(None, &cfg, false);
        let mut disc = Disconnected::default();
        let mut after_disc = disc
            .reconcile(
                &dual,
                &["main".to_owned(), "side".to_owned()],
                single_target,
                &["main".to_owned()],
            )
            .unwrap();
        after_disc.focus_window(WindowId(2)).unwrap();
        after_disc.set_window_tag(None, 2).unwrap();
        assert_eq!(after_disc.window_tags(WindowId(2)), TagMask::single(2));
        after_disc.view_tag(Some(0), 1).unwrap();
        after_disc.toggle_view_tag(Some(0), 2).unwrap();

        let saved_with_det = Session::capture(&after_disc, &["main".to_owned()], ids(&after_disc))
            .with_detached(&disc);
        let mut restarted = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        restarted.follow_config(None, &cfg, false);
        restarted
            .open_window(
                WindowId(11),
                Some(HandleFingerprint { hwnd: 801, pid: 81 }),
                Some(0),
                Some(1),
                None,
            )
            .unwrap();
        restarted
            .open_window(
                WindowId(12),
                Some(HandleFingerprint { hwnd: 802, pid: 82 }),
                Some(0),
                Some(1),
                Some(Rect::new(150, 120, 400, 300)),
            )
            .unwrap();
        let live_ids = ids(&restarted);
        assert!(saved_with_det.restore(
            &mut restarted,
            &["main".to_owned(), "side".to_owned()],
            live_ids,
            &[],
            &mut Disconnected::default()
        ));
        assert!(restarted.is_pinned(WindowId(12)));
        assert_eq!(
            restarted.window(WindowId(12)).map(|w| w.monitor),
            Some(0),
            "detached screen must not steal retagged pin back to side monitor"
        );
        assert_eq!(
            restarted.window_tags(WindowId(12)),
            TagMask::single(2),
            "detached screen tag metadata must not overwrite live pin tag mask {{2}}"
        );

        // 2. Non-pin fallback from a combined source view {1, 2} (primary 1) onto a single-tag
        // destination viewing tag 1 must place tag-2-only window W on tag 2 (hidden from tag 1)
        // and synchronize managed.workspace for multi-tag windows!
        let mut comb_src = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        comb_src.follow_config(None, &cfg, false);
        comb_src
            .open_with_tags(
                WindowId(21),
                Some(HandleFingerprint { hwnd: 901, pid: 91 }),
                Some(0),
                TagMask::single(1).unwrap(),
                None,
                true,
            )
            .unwrap();
        comb_src
            .open_with_tags(
                WindowId(22),
                Some(HandleFingerprint { hwnd: 902, pid: 92 }),
                Some(1),
                TagMask::single(2).unwrap(),
                None,
                false,
            )
            .unwrap();
        // View {1, 2} on "side" with primary tag 1 -> sync sets WindowId(22).workspace = 1!
        comb_src.view_tag(Some(1), 1).unwrap();
        comb_src.toggle_view_tag(Some(1), 2).unwrap();
        assert_eq!(comb_src.window(WindowId(22)).map(|w| w.workspace), Some(1));
        assert_eq!(comb_src.window_tags(WindowId(22)), TagMask::single(2));
        // Also add a multi-tag {1, 3} window on "side" while main stays on tag 1.
        comb_src
            .open_with_tags(
                WindowId(23),
                Some(HandleFingerprint { hwnd: 903, pid: 93 }),
                Some(1),
                TagMask::from_tags(&[1, 3]).unwrap(),
                None,
                false,
            )
            .unwrap();
        comb_src.focus_window(WindowId(21)).unwrap();

        let mut main_only = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        main_only.follow_config(None, &cfg, false);
        let mut disc2 = Disconnected::default();
        let rec = disc2
            .reconcile(
                &comb_src,
                &["main".to_owned(), "side".to_owned()],
                main_only,
                &["main".to_owned()],
            )
            .unwrap();
        let vis_ids: Vec<WindowId> = visible(&rec).into_iter().map(|(id, _)| id).collect();
        assert!(
            !vis_ids.contains(&WindowId(22)),
            "tag-2-only fallback window from combined {{1, 2}} source must stay hidden on single-tag 1 destination: {vis_ids:?}"
        );
        assert!(vis_ids.contains(&WindowId(21)));
        assert!(vis_ids.contains(&WindowId(23)));
        assert_eq!(rec.window_tags(WindowId(22)), TagMask::single(2));
        assert_eq!(rec.window(WindowId(22)).map(|w| w.workspace), Some(2));
        assert_eq!(rec.window(WindowId(23)).map(|w| w.workspace), Some(1));
    }

    #[test]
    fn display_rebuild_preserves_swallowed_terminal_and_restores_on_close() {
        let mut old = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        let term = WindowId(1);
        let child = WindowId(2);
        let term_fp = HandleFingerprint { hwnd: 901, pid: 91 };
        let child_fp = HandleFingerprint { hwnd: 902, pid: 92 };
        old.open_window(term, Some(term_fp), Some(1), Some(1), None)
            .unwrap();
        old.open_swallowing(term, child, Some(child_fp)).unwrap();
        assert!(old.is_swallowed(term));

        // 1. Live DPI / work-area change on the same displays preserves swallowing.
        let dpi_next = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 144),
                spec("side", 1920, 1920, 1080, 144),
            ],
            0,
        )
        .unwrap();
        let mut disc = Disconnected::default();
        let after_dpi = disc
            .reconcile(
                &old,
                &["main".to_owned(), "side".to_owned()],
                dpi_next,
                &["main".to_owned(), "side".to_owned()],
            )
            .unwrap();
        assert!(
            after_dpi.is_swallowed(term),
            "swallowed terminal must remain swallowed after DPI/work-area rebuild"
        );
        let vis_after_dpi: Vec<WindowId> =
            visible(&after_dpi).into_iter().map(|(id, _)| id).collect();
        assert!(vis_after_dpi.contains(&child));
        assert!(
            !vis_after_dpi.contains(&term),
            "swallowed terminal must not reappear beside child: {vis_after_dpi:?}"
        );

        // 2. Disconnecting the side monitor moves child to main and keeps terminal swallowed.
        let single_next = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 144)], 0).unwrap();
        let mut after_disc = disc
            .reconcile(
                &after_dpi,
                &["main".to_owned(), "side".to_owned()],
                single_next,
                &["main".to_owned()],
            )
            .unwrap();
        assert!(
            after_disc.is_swallowed(term),
            "swallowed terminal must follow child across monitor disconnect"
        );
        let vis_after_disc: Vec<WindowId> =
            visible(&after_disc).into_iter().map(|(id, _)| id).collect();
        assert_eq!(vis_after_disc, vec![child]);

        // 3. Closing child restores the terminal cleanly into its slot.
        after_disc.close_window(Some(child)).unwrap();
        assert!(!after_disc.is_swallowed(term));
        let vis_restored: Vec<WindowId> =
            visible(&after_disc).into_iter().map(|(id, _)| id).collect();
        assert_eq!(vis_restored, vec![term]);
    }

    #[test]
    fn restart_seeds_saved_column_widths_even_when_saved_workspace_is_non_scrolling() {
        let cfg: crate::config::MotionConfig =
            toml::from_str("[layout]\nstyle = \"niri\"\n").unwrap();
        let mut original = WorkspaceModel::new(vec![spec("main", 0, 1000, 800, 96)], 0).unwrap();
        original.follow_config(None, &cfg, false);
        open(&mut original, 1, 0, 1, None);
        open(&mut original, 2, 0, 1, None);
        open(&mut original, 3, 0, 1, None);

        original.focus_window(WindowId(2)).unwrap();
        original.stack(Direction::Left).unwrap();
        original.change_column(ColumnChange::Width(70));
        let custom = original
            .strips()
            .tiles
            .iter()
            .find(|t| t.window == WindowId(2))
            .unwrap()
            .rect
            .width;

        original
            .set_workspace_layout_mode(0, 1, LayoutMode::Grid)
            .unwrap();
        let session = Session::capture(&original, &["main".to_owned()], ids(&original));

        let mut live = WorkspaceModel::new(vec![spec("main", 0, 1000, 800, 96)], 0).unwrap();
        live.follow_config(None, &cfg, false);
        open(&mut live, 1, 0, 1, None);
        open(&mut live, 2, 0, 1, None);
        open(&mut live, 3, 0, 1, None);

        let live_ids = ids(&live);
        assert!(session.restore(
            &mut live,
            &["main".to_owned()],
            live_ids,
            &[],
            &mut Disconnected::default(),
        ));
        live.set_workspace_layout_mode(0, 1, LayoutMode::Scrolling)
            .unwrap();
        live.focus_window(WindowId(2)).unwrap();
        live.unstack().unwrap();

        let width_of = |id| {
            live.strips()
                .tiles
                .iter()
                .find(|t| t.window == id)
                .unwrap()
                .rect
                .width
        };
        assert_eq!(width_of(WindowId(1)), custom);
        assert_eq!(width_of(WindowId(2)), custom);
    }

    #[test]
    fn display_rebuild_and_disconnect_preserve_fake_fullscreen_for_swallowed_and_fallback_windows()
    {
        let mut old = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        let term = WindowId(1);
        let child = WindowId(2);
        let fallback_win = WindowId(3);
        let main_win = WindowId(4);
        let term_fp = HandleFingerprint { hwnd: 921, pid: 93 };
        let child_fp = HandleFingerprint { hwnd: 922, pid: 94 };
        let fallback_fp = HandleFingerprint { hwnd: 923, pid: 95 };
        let main_fp = HandleFingerprint { hwnd: 924, pid: 96 };
        old.open_window(main_win, Some(main_fp), Some(0), Some(1), None)
            .unwrap();
        old.open_window(term, Some(term_fp), Some(1), Some(1), None)
            .unwrap();
        old.open_swallowing(term, child, Some(child_fp)).unwrap();
        old.open_window(fallback_win, Some(fallback_fp), Some(1), Some(1), None)
            .unwrap();
        old.set_fake_fullscreen(term, true).unwrap();
        old.set_fake_fullscreen(fallback_win, true).unwrap();
        assert!(old.is_fake_fullscreen(term));
        assert!(old.is_fake_fullscreen(fallback_win));

        // 1. DPI/work-area rebuild preserves fake-fullscreen on the swallowed terminal and sibling.
        let dpi_next = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 144),
                spec("side", 1920, 1920, 1080, 144),
            ],
            0,
        )
        .unwrap();
        let mut disc = Disconnected::default();
        let after_dpi = disc
            .reconcile(
                &old,
                &["main".to_owned(), "side".to_owned()],
                dpi_next,
                &["main".to_owned(), "side".to_owned()],
            )
            .unwrap();
        assert!(after_dpi.is_swallowed(term));
        assert!(after_dpi.is_fake_fullscreen(term));
        assert!(after_dpi.is_fake_fullscreen(fallback_win));

        // 2. Disconnecting the side monitor preserves fake-fullscreen for swallowed and fallback windows.
        let single_next = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 144)], 0).unwrap();
        let mut after_disc = disc
            .reconcile(
                &after_dpi,
                &["main".to_owned(), "side".to_owned()],
                single_next,
                &["main".to_owned()],
            )
            .unwrap();
        assert!(after_disc.is_swallowed(term));
        assert!(after_disc.is_fake_fullscreen(term));
        assert!(after_disc.is_fake_fullscreen(fallback_win));
        after_disc.close_window(Some(child)).unwrap();
        assert!(!after_disc.is_swallowed(term));
        assert!(after_disc.is_fake_fullscreen(term));

        // 3. Session::restore preserves fake-fullscreen for windows placed via fallback when side is absent.
        let snap = Session::capture(&old, &["main".to_owned(), "side".to_owned()], ids(&old));
        let mut restored = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        restored
            .open_window(main_win, Some(main_fp), Some(0), Some(1), None)
            .unwrap();
        restored
            .open_window(term, Some(term_fp), Some(0), Some(1), None)
            .unwrap();
        restored
            .open_window(child, Some(child_fp), Some(0), Some(1), None)
            .unwrap();
        restored
            .open_window(fallback_win, Some(fallback_fp), Some(0), Some(1), None)
            .unwrap();
        let restored_ids = ids(&restored);
        assert!(snap.restore(
            &mut restored,
            &["main".to_owned()],
            restored_ids,
            &[],
            &mut Disconnected::default(),
        ));
        assert!(restored.is_fake_fullscreen(term));
        assert!(restored.is_fake_fullscreen(fallback_win));
    }

    #[test]
    fn monitor_reconnect_keeps_terminal_swallowed_when_swallowed_while_disconnected() {
        let mut old = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        let term = WindowId(1);
        let mid = WindowId(2);
        let child = WindowId(3);
        let term_fp = HandleFingerprint { hwnd: 931, pid: 96 };
        let mid_fp = HandleFingerprint { hwnd: 932, pid: 97 };
        let child_fp = HandleFingerprint { hwnd: 933, pid: 98 };
        old.open_window(term, Some(term_fp), Some(1), Some(1), None)
            .unwrap();

        let single_next = WorkspaceModel::new(vec![spec("main", 0, 1920, 1080, 96)], 0).unwrap();
        let mut disc = Disconnected::default();
        let mut after_disc = disc
            .reconcile(
                &old,
                &["main".to_owned(), "side".to_owned()],
                single_next,
                &["main".to_owned()],
            )
            .unwrap();
        assert_eq!(after_disc.window(term).map(|w| w.monitor), Some(0));

        // Chained swallow on main while side is disconnected: child -> mid -> term.
        after_disc.open_swallowing(term, mid, Some(mid_fp)).unwrap();
        after_disc
            .open_swallowing(mid, child, Some(child_fp))
            .unwrap();
        assert!(after_disc.is_swallowed(term));
        assert!(after_disc.is_swallowed(mid));

        // Reconnecting side must not restore term from cached screen placement or break the chain.
        let both_next = WorkspaceModel::new(
            vec![
                spec("main", 0, 1920, 1080, 96),
                spec("side", 1920, 1920, 1080, 96),
            ],
            0,
        )
        .unwrap();
        let mut reconnected = disc
            .reconcile(
                &after_disc,
                &["main".to_owned()],
                both_next,
                &["main".to_owned(), "side".to_owned()],
            )
            .unwrap();
        assert!(reconnected.is_swallowed(term));
        assert!(reconnected.is_swallowed(mid));
        assert_eq!(reconnected.swallow_parent_of(child), Some(mid));
        assert_eq!(reconnected.swallow_parent_of(mid), Some(term));
        let vis_ids: Vec<WindowId> = visible(&reconnected)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(vis_ids, vec![child]);

        reconnected.close_window(Some(child)).unwrap();
        assert!(!reconnected.is_swallowed(mid));
        assert!(reconnected.is_swallowed(term));
        let vis_mid: Vec<WindowId> = visible(&reconnected)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(vis_mid, vec![mid]);

        reconnected.close_window(Some(mid)).unwrap();
        assert!(!reconnected.is_swallowed(term));
        let vis_term: Vec<WindowId> = visible(&reconnected)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(vis_term, vec![term]);
    }
}

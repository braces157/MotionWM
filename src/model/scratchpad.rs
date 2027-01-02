use std::collections::BTreeMap;

use super::*;
use crate::config::{ScratchpadRule, ScratchpadSection};

/// State of a single configured named scratchpad slot (`[[scratchpads]]`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct NamedSlotState {
    pub(crate) window: WindowId,
    pub(crate) hidden: bool,
    #[serde(default)]
    pub(crate) saved_rect: Option<Rect>,
}

/// Overlay workspace summoned on top of whichever monitor is focused.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct SpecialWorkspaceState {
    #[serde(default)]
    pub(crate) open_on: Option<usize>,
    /// True while keyboard focus lives inside the open special workspace rather than beneath it.
    #[serde(default)]
    pub(crate) focused: bool,
    #[serde(default)]
    pub(crate) workspace: AuthoritativeWorkspace,
    /// Minimized windows whose home is the special overlay workspace.
    /// Kept in-memory across live display hotplugs; skipped on disk because startup discovery
    /// intentionally ignores minimized windows.
    #[serde(skip)]
    pub(crate) minimized: Vec<WindowId>,
}

/// Pure workspace-model state for unnamed scratchpads, named scratchpads, and the special overlay workspace.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ScratchpadState {
    #[serde(default)]
    pub(crate) unnamed_stash: Vec<WindowId>,
    #[serde(default)]
    pub(crate) unnamed_shown: Vec<WindowId>,
    /// Stable traversal ring across both shown and stashed unnamed scratchpads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) unnamed_order: Vec<WindowId>,
    #[serde(default)]
    pub(crate) named: BTreeMap<u16, NamedSlotState>,
    #[serde(default)]
    pub(crate) special: SpecialWorkspaceState,
}

impl ScratchpadState {
    pub(crate) fn is_stashed(&self, id: WindowId) -> bool {
        self.unnamed_stash.contains(&id)
            || self
                .named
                .values()
                .any(|slot| slot.window == id && slot.hidden)
    }

    pub(crate) fn has_visible_special(&self) -> bool {
        !self.special.workspace.equal_tiles.is_empty()
            || !self.special.workspace.floating.is_empty()
            || self.special.workspace.fullscreen.is_some()
    }

    pub(crate) fn is_in_special(&self, id: WindowId) -> bool {
        self.special.workspace.owns_slot(id)
            || self.special.workspace.floating.contains(&id)
            || self.special.workspace.fullscreen == Some(id)
            || self.special.minimized.contains(&id)
    }

    pub(crate) fn is_special_empty(&self) -> bool {
        !self.has_visible_special() && self.special.minimized.is_empty()
    }

    pub(crate) fn named_slot_of(&self, id: WindowId) -> Option<u16> {
        self.named
            .iter()
            .find_map(|(&slot, state)| (state.window == id).then_some(slot))
    }

    pub(crate) fn forget(&mut self, id: WindowId) -> bool {
        let mut touched = false;
        let prev_stash = self.unnamed_stash.len();
        self.unnamed_stash.retain(|&w| w != id);
        touched |= self.unnamed_stash.len() != prev_stash;

        let prev_shown = self.unnamed_shown.len();
        self.unnamed_shown.retain(|&w| w != id);
        touched |= self.unnamed_shown.len() != prev_shown;

        let prev_order = self.unnamed_order.len();
        self.unnamed_order.retain(|&w| w != id);
        touched |= self.unnamed_order.len() != prev_order;

        if let Some(slot) = self.named_slot_of(id) {
            self.named.remove(&slot);
            touched = true;
        }

        if self.is_in_special(id) {
            let ws = &mut self.special.workspace;
            ws.remove_tiled(id);
            ws.floating.retain(|&w| w != id);
            ws.forget_fullscreen(id);
            ws.recent_focus.retain(|&w| w != id);
            ws.ensure_focus();
            self.special.minimized.retain(|&w| w != id);
            if self.is_special_empty() {
                self.special.open_on = None;
                self.special.focused = false;
            } else if !self.has_visible_special() {
                self.special.focused = false;
            }
            touched = true;
        }
        touched
    }
}

impl WorkspaceModel {
    pub fn configure_scratchpads(&mut self, section: &ScratchpadSection, rules: &[ScratchpadRule]) {
        let mode_changed = self.scratchpad_config.special_mode != section.special_mode;
        let old_names: Vec<String> = self
            .scratchpad_rules
            .iter()
            .map(|r| r.name.clone())
            .collect();
        self.scratchpad_config = section.clone();
        self.scratchpad_rules = rules.to_vec();
        if mode_changed || self.scratchpad.special.workspace.layout_source != LayoutSource::Manual {
            self.scratchpad
                .special
                .workspace
                .apply_default(section.special_mode);
        }
        let previous = std::mem::take(&mut self.scratchpad.named);
        for (old_slot, state) in previous {
            let new_slot = old_names
                .get(usize::from(old_slot))
                .and_then(|old_name| {
                    rules
                        .iter()
                        .position(|r| r.name.eq_ignore_ascii_case(old_name))
                })
                .or_else(|| {
                    (old_names.is_empty() && usize::from(old_slot) < rules.len())
                        .then_some(usize::from(old_slot))
                })
                .map(|idx| idx as u16);
            if let Some(slot) = new_slot {
                self.scratchpad.named.insert(slot, state);
            } else if state.hidden
                && self.windows.contains_key(&state.window)
                && !self.scratchpad.unnamed_stash.contains(&state.window)
            {
                self.scratchpad.unnamed_stash.push(state.window);
                if !self.scratchpad.unnamed_order.contains(&state.window) {
                    self.scratchpad.unnamed_order.push(state.window);
                }
            }
        }
    }

    pub fn is_stashed_scratchpad(&self, id: WindowId) -> bool {
        self.scratchpad.is_stashed(id)
    }

    pub fn is_named_scratchpad(&self, id: WindowId) -> bool {
        self.scratchpad.named_slot_of(id).is_some()
    }

    pub fn is_in_special_workspace(&self, id: WindowId) -> bool {
        self.scratchpad.is_in_special(id)
    }

    pub fn is_in_open_special(&self, id: WindowId) -> bool {
        self.scratchpad.special.open_on.is_some()
            && self.scratchpad.is_in_special(id)
            && !self.scratchpad.special.minimized.contains(&id)
    }

    pub fn is_in_closed_special(&self, id: WindowId) -> bool {
        self.scratchpad.special.open_on.is_none() && self.scratchpad.is_in_special(id)
    }

    pub fn is_scratchpad_hidden(&self, id: WindowId) -> bool {
        self.is_stashed_scratchpad(id) || self.is_in_closed_special(id)
    }

    pub fn special_workspace_open_monitor(&self) -> Option<usize> {
        self.scratchpad.special.open_on
    }

    pub fn is_special_focused(&self) -> bool {
        self.scratchpad.special.open_on == Some(self.focused_monitor)
            && self.scratchpad.special.focused
            && self.scratchpad.special.workspace.focused_window.is_some()
    }

    pub fn scratchpad_window(&self, slot: u16) -> Option<WindowId> {
        self.scratchpad.named.get(&slot).map(|s| s.window)
    }

    pub fn unnamed_scratchpad_count(&self) -> usize {
        self.scratchpad.unnamed_stash.len() + self.scratchpad.unnamed_shown.len()
    }

    pub fn special_workspace_count(&self) -> usize {
        let ws = &self.scratchpad.special.workspace;
        ws.equal_tiles.len()
            + ws.floating.len()
            + usize::from(ws.fullscreen.is_some() && !ws.owns_slot(ws.fullscreen.unwrap()))
            + self.scratchpad.special.minimized.len()
            + ws.stacks
                .iter()
                .map(|s| s.len().saturating_sub(1))
                .sum::<usize>()
    }

    /// Computes the centered overlay area for the special workspace on `monitor`.
    pub fn special_area(&self, monitor: usize) -> Rect {
        let Some(mon) = self.monitors.get(monitor) else {
            return Rect::new(0, 0, 0, 0);
        };
        self.scratchpad_config
            .special_area(mon.usable_rect, mon.spec.dpi)
    }

    pub(super) fn append_special_placements(&self, monitor: usize, out: &mut Vec<TilePlacement>) {
        if self.scratchpad.special.open_on != Some(monitor) {
            return;
        }
        let mon = &self.monitors[monitor];
        let ws_num = (mon.active_workspace + 1) as u8;
        let ws = &self.scratchpad.special.workspace;
        let area = self.special_area(monitor);
        if area.is_empty() {
            return;
        }
        if let Some(fs_id) = ws.fullscreen {
            let rect = if matches!(
                self.windows.get(&fs_id).map(|w| w.mode),
                Some(WindowMode::Fullscreen { to_edges: true, .. })
            ) {
                mon.spec.work_rect
            } else {
                mon.spec.monitor_rect
            };
            out.push(TilePlacement {
                window: fs_id,
                monitor,
                workspace: ws_num,
                rect,
            });
        } else {
            let mut tiles = Vec::with_capacity(ws.equal_tiles.len());
            ws.emit_tiles(
                &self.windows,
                (monitor, mon.active_workspace),
                area,
                mon.inner_gap_px,
                &mut tiles,
            );
            self.fit_native_minima(&mut tiles, ws);
            let reserve_tabs = mon.has_tab_bars(ws);
            for mut tile in tiles {
                if self.fills_screen(tile.window) {
                    tile.rect = mon.spec.monitor_rect;
                } else if reserve_tabs {
                    let h = mon.reserved_tab_height(ws, &tile);
                    tile.rect.y += h;
                    tile.rect.height -= h;
                }
                out.push(tile);
            }
        }
        for &fl_id in ws.floating.iter().filter(|&&id| ws.shows(id)) {
            if let Some(managed) = self.windows.get(&fl_id) {
                let rect = match managed.mode {
                    WindowMode::Floating { rect, .. } => rect,
                    WindowMode::NativeFullscreen { .. } => mon.spec.monitor_rect,
                    _ => continue,
                };
                out.push(TilePlacement {
                    window: fl_id,
                    monitor,
                    workspace: ws_num,
                    rect,
                });
            }
        }
    }

    /// Removes `id` from whichever normal workspace or special workspace currently contains it.
    fn detach_from_workspace(&mut self, id: WindowId) {
        if let Some(managed) = self.windows.get(&id).copied() {
            if self.is_tag_mode(managed.monitor) {
                self.remove_window_from_all_tags(managed.monitor, id);
            } else {
                let ws_idx = (managed.workspace - 1) as usize;
                if let Some(mon) = self.monitors.get_mut(managed.monitor)
                    && let Some(ws) = mon.workspaces.get_mut(ws_idx)
                {
                    ws.record_sole_tile_width(&mut self.windows, id);
                    ws.remove_tiled(id);
                    ws.floating.retain(|&w| w != id);
                    ws.forget_fullscreen(id);
                    ws.recent_focus.retain(|&w| w != id);
                    ws.ensure_focus();
                }
            }
        }
        if self.scratchpad.is_in_special(id) {
            let ws = &mut self.scratchpad.special.workspace;
            ws.record_sole_tile_width(&mut self.windows, id);
            ws.remove_tiled(id);
            ws.floating.retain(|&w| w != id);
            ws.forget_fullscreen(id);
            ws.recent_focus.retain(|&w| w != id);
            ws.ensure_focus();
            self.scratchpad.special.minimized.retain(|&w| w != id);
            if self.scratchpad.is_special_empty() {
                self.scratchpad.special.open_on = None;
                self.scratchpad.special.focused = false;
            } else if !self.scratchpad.has_visible_special() {
                self.scratchpad.special.focused = false;
            }
        }
    }

    fn default_scratchpad_rect(&self, monitor: usize, existing: Option<Rect>) -> Rect {
        let usable = self.monitors[monitor].usable_rect;
        if let Some(rect) = existing
            && !rect.is_empty()
        {
            return rect;
        }
        match WindowMode::centered_float(usable) {
            WindowMode::Floating { rect, .. } => rect,
            _ => usable,
        }
    }

    fn named_scratchpad_rect(
        &self,
        slot: u16,
        monitor: usize,
        saved: Option<Rect>,
    ) -> (Rect, bool, bool) {
        let mon = &self.monitors[monitor];
        let usable = mon.usable_rect;
        let rule = self.scratchpad_rules.get(usize::from(slot));
        let centered = rule.is_none_or(|r| r.centered);
        let topmost = rule.is_none_or(|r| r.topmost);
        let valid_saved = saved.filter(|r| !r.is_empty());
        let rect = if let Some(rule) = rule {
            let resolved = rule.resolved_rect(usable, mon.spec.dpi);
            let width = if rule.width.is_some() {
                resolved.width
            } else if let Some(s) = valid_saved {
                s.width.min(usable.width.max(1))
            } else {
                resolved.width
            };
            let height = if rule.height.is_some() {
                resolved.height
            } else if let Some(s) = valid_saved {
                s.height.min(usable.height.max(1))
            } else {
                resolved.height
            };
            if centered {
                Rect::new(
                    usable.x + (usable.width - width) / 2,
                    usable.y + (usable.height - height) / 2,
                    width,
                    height,
                )
            } else if let Some(s) = valid_saved {
                Rect::new(s.x, s.y, width, height)
            } else {
                resolved
            }
        } else if let Some(s) = valid_saved {
            let width = s.width.min(usable.width.max(1));
            let height = s.height.min(usable.height.max(1));
            Rect::new(
                usable.x + (usable.width - width) / 2,
                usable.y + (usable.height - height) / 2,
                width,
                height,
            )
        } else {
            self.default_scratchpad_rect(monitor, None)
        };
        (rect, centered, topmost)
    }

    pub(super) fn show_floating_on_active(
        &mut self,
        id: WindowId,
        rect: Rect,
        centered: bool,
        topmost: bool,
    ) {
        let target_mon = self.focused_monitor;
        let ws_idx = self.monitors[target_mon].active_workspace;
        let ws_num = (ws_idx + 1) as u8;
        self.scratchpad.special.focused = false;
        let ws = &mut self.monitors[target_mon].workspaces[ws_idx];
        ws.floating.retain(|&w| w != id);
        ws.push_float(id, true);
        ws.set_focus(Some(id));
        if let Some(win) = self.windows.get_mut(&id) {
            win.monitor = target_mon;
            win.workspace = ws_num;
            win.mode = WindowMode::Floating {
                rect,
                centered,
                topmost,
                pinned: false,
            };
        }
        if let Some(ts) = self.monitors[target_mon].tag_state.as_mut()
            && let Some(mask) = TagMask::single(ws_num)
        {
            ts.window_tags.insert(id, mask);
        }
        if self.monitors[target_mon]
            .tag_state
            .as_ref()
            .is_some_and(|ts| ts.saved_primary.is_some())
        {
            self.reconcile_canonical_tag(target_mon, ws_num, false);
        }
        self.auto_hide_scratchpads_except(Some(id));
    }

    /// Moves the currently focused window into the Sway-style unnamed scratchpad stash.
    /// If the focused window belongs to a named scratchpad slot, hides that slot cleanly.
    pub fn move_to_scratchpad(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if matches!(managed.mode, WindowMode::NativeFullscreen { .. }) {
            return Ok(());
        }

        if let Some(slot) = self.scratchpad.named_slot_of(id) {
            let current_rect = match managed.mode {
                WindowMode::Floating { rect, .. } => Some(rect),
                _ => None,
            };
            self.detach_from_workspace(id);
            if let Some(state) = self.scratchpad.named.get_mut(&slot) {
                state.hidden = true;
                if current_rect.is_some() {
                    state.saved_rect = current_rect;
                }
            }
            self.collapse_trailing_empty(managed.monitor);
            return Ok(());
        }

        let rect = match managed.mode {
            WindowMode::Floating { rect, .. } => rect,
            WindowMode::Fullscreen {
                floating: Some(saved),
                ..
            } => saved.rect,
            _ => self.default_scratchpad_rect(managed.monitor, None),
        };
        let (centered, topmost) = match managed.mode {
            WindowMode::Floating {
                centered, topmost, ..
            } => (centered, topmost),
            _ => (true, true),
        };

        self.detach_from_workspace(id);
        self.pinned_from_tiling.retain(|&w| w != id);
        self.scratchpad.unnamed_shown.retain(|&w| w != id);
        self.scratchpad.unnamed_stash.retain(|&w| w != id);
        self.scratchpad.unnamed_stash.push(id);
        if !self.scratchpad.unnamed_order.contains(&id) {
            self.scratchpad.unnamed_order.push(id);
        }
        if let Some(win) = self.windows.get_mut(&id) {
            win.mode = WindowMode::Floating {
                rect,
                centered,
                topmost,
                pinned: false,
            };
        }
        self.collapse_trailing_empty(managed.monitor);
        Ok(())
    }

    /// Binds an existing managed window to named scratchpad `slot`.
    pub fn bind_named_scratchpad(
        &mut self,
        slot: u16,
        window: WindowId,
        show: bool,
    ) -> Result<(), ModelError> {
        let managed = *self
            .windows
            .get(&window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        if matches!(
            managed.mode,
            WindowMode::Minimized { .. } | WindowMode::NativeFullscreen { .. }
        ) {
            return Ok(());
        }
        let target_mon = self.focused_monitor;
        let existing_rect = match managed.mode {
            WindowMode::Floating { rect, .. } => Some(rect),
            _ => None,
        };
        let (rect, centered, topmost) = self.named_scratchpad_rect(slot, target_mon, existing_rect);

        self.detach_from_workspace(window);
        self.pinned_from_tiling.retain(|&w| w != window);
        self.scratchpad.unnamed_stash.retain(|&w| w != window);
        self.scratchpad.unnamed_shown.retain(|&w| w != window);
        self.scratchpad.unnamed_order.retain(|&w| w != window);
        if let Some(old_slot) = self.scratchpad.named_slot_of(window)
            && old_slot != slot
        {
            self.scratchpad.named.remove(&old_slot);
        }
        if let Some(displaced) = self.scratchpad.named.insert(
            slot,
            NamedSlotState {
                window,
                hidden: !show,
                saved_rect: Some(rect),
            },
        ) && displaced.window != window
            && displaced.hidden
            && self.windows.contains_key(&displaced.window)
            && !self.scratchpad.unnamed_stash.contains(&displaced.window)
        {
            self.scratchpad.unnamed_stash.push(displaced.window);
            if !self.scratchpad.unnamed_order.contains(&displaced.window) {
                self.scratchpad.unnamed_order.push(displaced.window);
            }
        }
        if show {
            self.show_floating_on_active(window, rect, centered, topmost);
        } else if let Some(win) = self.windows.get_mut(&window) {
            win.mode = WindowMode::Floating {
                rect,
                centered,
                topmost,
                pinned: false,
            };
        }
        self.collapse_trailing_empty(managed.monitor);
        Ok(())
    }

    /// Toggles either the Sway-style unnamed scratchpad (`slot == None`) or a named scratchpad
    /// (`slot == Some(idx)`). Returns `Ok(false)` when a named scratchpad has no bound window yet
    /// so the live runtime can adopt an existing matching window or spawn its configured `launch`.
    pub fn toggle_scratchpad(&mut self, slot: Option<u16>) -> Result<bool, ModelError> {
        match slot {
            None => self.toggle_unnamed_scratchpad().map(|()| true),
            Some(idx) => self.toggle_named_scratchpad(idx),
        }
    }

    fn toggle_unnamed_scratchpad(&mut self) -> Result<(), ModelError> {
        let target_mon = self.focused_monitor;
        let active_ws = (self.monitors[target_mon].active_workspace + 1) as u8;

        // If the currently focused window is an active unnamed scratchpad, hide it back into stash.
        if let Some(focused) = self.focused_window()
            && self.scratchpad.unnamed_shown.contains(&focused)
        {
            self.hide_unnamed_window(focused);
            return Ok(());
        }

        // Otherwise pop the next stashed window onto the active workspace.
        while let Some(id) = self.scratchpad.unnamed_stash.first().copied() {
            self.scratchpad.unnamed_stash.remove(0);
            if !self.windows.contains_key(&id) {
                continue;
            }
            let src_mon = self.windows[&id].monitor;
            let (mut rect, centered, topmost) = match self.windows[&id].mode {
                WindowMode::Floating {
                    rect,
                    centered,
                    topmost,
                    ..
                } => (rect, centered, topmost),
                _ => (self.default_scratchpad_rect(target_mon, None), true, true),
            };
            if src_mon != target_mon {
                rect = float_destination(
                    self.monitors[src_mon].usable_rect,
                    self.monitors[target_mon].usable_rect,
                    rect,
                    rect,
                );
            }
            self.scratchpad.unnamed_shown.push(id);
            self.show_floating_on_active(id, rect, centered, topmost);
            return Ok(());
        }

        // If stash is empty but an unnamed scratchpad is shown on another workspace or unfocused, pull & focus it.
        if let Some(id) = self.scratchpad.unnamed_shown.last().copied()
            && let Some(win) = self.windows.get(&id).copied()
        {
            if win.monitor == target_mon && win.workspace == active_ws {
                self.focus_window(id)?;
            } else {
                let mut rect = match win.mode {
                    WindowMode::Floating { rect, .. } => rect,
                    _ => self.default_scratchpad_rect(target_mon, None),
                };
                if win.monitor != target_mon {
                    rect = float_destination(
                        self.monitors[win.monitor].usable_rect,
                        self.monitors[target_mon].usable_rect,
                        rect,
                        rect,
                    );
                }
                let (centered, topmost) = match win.mode {
                    WindowMode::Floating {
                        centered, topmost, ..
                    } => (centered, topmost),
                    _ => (true, true),
                };
                self.detach_from_workspace(id);
                self.show_floating_on_active(id, rect, centered, topmost);
            }
        }
        Ok(())
    }

    fn hide_unnamed_window(&mut self, id: WindowId) {
        let Some(managed) = self.windows.get(&id).copied() else {
            return;
        };
        self.detach_from_workspace(id);
        self.scratchpad.unnamed_shown.retain(|&w| w != id);
        if !self.scratchpad.unnamed_stash.contains(&id) {
            self.scratchpad.unnamed_stash.push(id);
        }
        self.collapse_trailing_empty(managed.monitor);
    }

    fn toggle_named_scratchpad(&mut self, slot: u16) -> Result<bool, ModelError> {
        let Some(state) = self.scratchpad.named.get(&slot).copied() else {
            return Ok(false);
        };
        let Some(managed) = self.windows.get(&state.window).copied() else {
            self.scratchpad.named.remove(&slot);
            return Ok(false);
        };
        if matches!(
            managed.mode,
            WindowMode::Minimized { .. } | WindowMode::NativeFullscreen { .. }
        ) {
            return Ok(true);
        }
        let target_mon = self.focused_monitor;
        let active_ws = (self.monitors[target_mon].active_workspace + 1) as u8;
        let is_focused_here = !state.hidden
            && managed.monitor == target_mon
            && managed.workspace == active_ws
            && self.focused_window() == Some(state.window);

        if is_focused_here {
            let current_rect = match managed.mode {
                WindowMode::Floating { rect, .. } => Some(rect),
                _ => state.saved_rect,
            };
            self.detach_from_workspace(state.window);
            if let Some(entry) = self.scratchpad.named.get_mut(&slot) {
                entry.hidden = true;
                entry.saved_rect = current_rect;
            }
            self.collapse_trailing_empty(managed.monitor);
            return Ok(true);
        }

        let mut saved = match managed.mode {
            WindowMode::Floating { rect, .. } if !rect.is_empty() => Some(rect),
            _ => state.saved_rect,
        };
        let centered_rule = self
            .scratchpad_rules
            .get(usize::from(slot))
            .is_none_or(|r| r.centered);
        if !centered_rule
            && let Some(prev) = saved
            && managed.monitor != target_mon
        {
            saved = Some(float_destination(
                self.monitors[managed.monitor].usable_rect,
                self.monitors[target_mon].usable_rect,
                prev,
                prev,
            ));
        }
        let (rect, centered, topmost) = self.named_scratchpad_rect(slot, target_mon, saved);
        self.detach_from_workspace(state.window);
        if let Some(entry) = self.scratchpad.named.get_mut(&slot) {
            entry.hidden = false;
            entry.saved_rect = Some(rect);
        }
        self.show_floating_on_active(state.window, rect, centered, topmost);
        self.collapse_trailing_empty(managed.monitor);
        Ok(true)
    }

    /// Rotates through unnamed scratchpad windows in a stable ring covering both shown and
    /// stashed members, stashing the active one and pulling the next in `reverse` or forward order.
    pub fn cycle_scratchpad(&mut self, reverse: bool) -> Result<(), ModelError> {
        self.scratchpad
            .unnamed_shown
            .retain(|id| self.windows.contains_key(id));
        self.scratchpad
            .unnamed_stash
            .retain(|id| self.windows.contains_key(id));
        let mut present: Vec<WindowId> = self
            .scratchpad
            .unnamed_shown
            .iter()
            .chain(&self.scratchpad.unnamed_stash)
            .copied()
            .collect();
        present.sort_by_key(|id| id.0);
        present.dedup();
        self.scratchpad
            .unnamed_order
            .retain(|id| present.contains(id));
        for &id in self
            .scratchpad
            .unnamed_shown
            .iter()
            .chain(&self.scratchpad.unnamed_stash)
        {
            if !self.scratchpad.unnamed_order.contains(&id) {
                self.scratchpad.unnamed_order.push(id);
            }
        }
        let order = self.scratchpad.unnamed_order.clone();
        if order.is_empty() {
            return Ok(());
        }
        let active_shown = self
            .focused_window()
            .filter(|id| self.scratchpad.unnamed_shown.contains(id))
            .or_else(|| self.scratchpad.unnamed_shown.last().copied());
        if order.len() == 1 {
            if let Some(id) = active_shown {
                self.focus_window(id)?;
            } else {
                self.toggle_unnamed_scratchpad()?;
            }
            return Ok(());
        }
        let target = if let Some(current) = active_shown {
            let idx = order.iter().position(|&w| w == current).unwrap_or(0);
            let next_idx = if reverse {
                (idx + order.len() - 1) % order.len()
            } else {
                (idx + 1) % order.len()
            };
            let next_id = order[next_idx];
            self.hide_unnamed_window(current);
            next_id
        } else if reverse {
            *order.last().unwrap()
        } else {
            order[0]
        };
        self.scratchpad.unnamed_stash.retain(|&w| w != target);
        self.scratchpad.unnamed_shown.retain(|&w| w != target);
        let target_mon = self.focused_monitor;
        let src_mon = self.windows[&target].monitor;
        let (mut rect, centered, topmost) = match self.windows[&target].mode {
            WindowMode::Floating {
                rect,
                centered,
                topmost,
                ..
            } => (rect, centered, topmost),
            _ => (self.default_scratchpad_rect(target_mon, None), true, true),
        };
        if src_mon != target_mon {
            rect = float_destination(
                self.monitors[src_mon].usable_rect,
                self.monitors[target_mon].usable_rect,
                rect,
                rect,
            );
        }
        self.detach_from_workspace(target);
        self.scratchpad.unnamed_shown.push(target);
        self.show_floating_on_active(target, rect, centered, topmost);
        Ok(())
    }

    /// Toggles the special overlay workspace on the currently focused monitor.
    pub fn toggle_special_workspace(&mut self) -> Result<(), ModelError> {
        let target_mon = self.focused_monitor;
        if self.scratchpad.special.open_on == Some(target_mon) {
            self.scratchpad.special.open_on = None;
            self.scratchpad.special.focused = false;
            let mon = &mut self.monitors[target_mon];
            mon.workspaces[mon.active_workspace].ensure_focus();
            let next_focus = self.focused_window();
            self.auto_hide_scratchpads_except(next_focus);
            return Ok(());
        }
        let prev_mon = self.scratchpad.special.open_on;
        self.scratchpad.special.open_on = Some(target_mon);
        self.scratchpad.special.focused = self.scratchpad.has_visible_special();
        let active_ws = (self.monitors[target_mon].active_workspace + 1) as u8;
        let dst_area = self.special_area(target_mon);
        let members: Vec<WindowId> = self.special_window_ids();
        for id in members {
            if let Some(win) = self.windows.get_mut(&id) {
                let src_mon = prev_mon.unwrap_or(win.monitor);
                if src_mon != target_mon
                    && let Some(mon) = self.monitors.get(src_mon)
                {
                    let src_area = self
                        .scratchpad_config
                        .special_area(mon.usable_rect, mon.spec.dpi);
                    win.mode.relocate_float(src_area, dst_area);
                }
                win.monitor = target_mon;
                win.workspace = active_ws;
            }
        }
        self.scratchpad.special.workspace.ensure_focus();
        let next_focus = self.focused_window();
        self.auto_hide_scratchpads_except(next_focus);
        Ok(())
    }

    /// Moves the focused window into the special overlay workspace, or back out to the active
    /// normal workspace if it is already inside the special overlay workspace.
    pub fn move_to_special_workspace(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if matches!(managed.mode, WindowMode::NativeFullscreen { .. }) {
            return Ok(());
        }
        let target_mon = self.focused_monitor;
        let ws_idx = self.monitors[target_mon].active_workspace;
        let ws_num = (ws_idx + 1) as u8;

        // Already inside special workspace -> move back out to active normal workspace.
        if self.scratchpad.is_in_special(id) {
            self.detach_from_workspace(id);
            let saved_width = self.saved_tiled_width(id);
            let usable = self.monitors[target_mon].usable_rect;
            let gap = self.monitors[target_mon].inner_gap_px;
            if !matches!(managed.mode, WindowMode::Floating { .. }) {
                self.leave_fullscreen(target_mon, ws_idx)?;
            }
            let ws = &mut self.monitors[target_mon].workspaces[ws_idx];
            match managed.mode {
                WindowMode::Floating { .. } => {
                    ws.push_float(id, true);
                    ws.set_focus(Some(id));
                }
                _ => {
                    ws.insert_tiled_with_width(id, usable, gap, saved_width)?;
                    if let Some(win) = self.windows.get_mut(&id) {
                        win.mode = WindowMode::Tiling;
                    }
                }
            }
            if let Some(win) = self.windows.get_mut(&id) {
                win.monitor = target_mon;
                win.workspace = ws_num;
            }
            if let Some(ts) = self.monitors[target_mon].tag_state.as_mut()
                && let Some(mask) = TagMask::single(ws_num)
            {
                ts.window_tags.insert(id, mask);
            }
            if self.monitors[target_mon]
                .tag_state
                .as_ref()
                .is_some_and(|ts| ts.saved_primary.is_some())
            {
                self.reconcile_canonical_tag(target_mon, ws_num, false);
            }
            self.scratchpad.special.focused = false;
            self.collapse_trailing_empty(target_mon);
            return Ok(());
        }

        // Move from normal workspace (or unnamed scratchpad) into special workspace.
        self.detach_from_workspace(id);
        let saved_width = self.saved_tiled_width(id);
        self.pinned_from_tiling.retain(|&w| w != id);
        self.scratchpad.unnamed_stash.retain(|&w| w != id);
        self.scratchpad.unnamed_shown.retain(|&w| w != id);
        self.scratchpad.unnamed_order.retain(|&w| w != id);
        if let Some(slot) = self.scratchpad.named_slot_of(id) {
            self.scratchpad.named.remove(&slot);
        }

        let overlay_mon = self.scratchpad.special.open_on.unwrap_or(target_mon);
        let overlay_ws = (self.monitors[overlay_mon].active_workspace + 1) as u8;
        let special_area = self.special_area(overlay_mon);
        let gap = self.monitors[overlay_mon].inner_gap_px;
        if !matches!(managed.mode, WindowMode::Floating { .. }) {
            self.leave_special_fullscreen(special_area, gap)?;
        }
        let src_usable = self.monitors[managed.monitor].usable_rect;
        let special_ws = &mut self.scratchpad.special.workspace;
        match managed.mode {
            WindowMode::Floating {
                mut rect,
                centered,
                topmost,
                ..
            } => {
                if managed.monitor != overlay_mon {
                    rect = float_destination(src_usable, special_area, rect, rect);
                }
                special_ws.push_float(id, true);
                special_ws.set_focus(Some(id));
                if let Some(win) = self.windows.get_mut(&id) {
                    win.mode = WindowMode::Floating {
                        rect,
                        centered,
                        topmost,
                        pinned: false,
                    };
                }
            }
            _ => {
                special_ws.insert_tiled_with_width(id, special_area, gap, saved_width)?;
                if let Some(win) = self.windows.get_mut(&id) {
                    win.mode = WindowMode::Tiling;
                }
            }
        }
        if let Some(win) = self.windows.get_mut(&id) {
            win.monitor = overlay_mon;
            win.workspace = overlay_ws;
        }
        if self.scratchpad.special.open_on == Some(self.focused_monitor) {
            self.scratchpad.special.focused = true;
        }
        self.collapse_trailing_empty(managed.monitor);
        Ok(())
    }

    pub(super) fn special_window_ids(&self) -> Vec<WindowId> {
        let ws = &self.scratchpad.special.workspace;
        let mut ids: Vec<WindowId> = ws
            .equal_tiles
            .iter()
            .map(|t| t.id)
            .chain(ws.stacks.iter().flat_map(|s| s.iter().skip(1).copied()))
            .chain(ws.floating.iter().copied())
            .chain(ws.fullscreen)
            .chain(self.scratchpad.special.minimized.iter().copied())
            .collect();
        ids.sort_by_key(|id| id.0);
        ids.dedup();
        ids
    }

    /// Synchronizes special-workspace window workspace indices after a monitor workspace switch
    /// so `managed.workspace` stays aligned with the active workspace underneath it.
    pub(super) fn sync_special_workspace_number(&mut self, monitor: usize) {
        if self.scratchpad.special.open_on != Some(monitor) {
            return;
        }
        let ws_num = (self.monitors[monitor].active_workspace + 1) as u8;
        for id in self.special_window_ids() {
            if let Some(win) = self.windows.get_mut(&id) {
                win.monitor = monitor;
                win.workspace = ws_num;
            }
        }
    }

    /// Auto-hides visible scratchpads configured with `auto_hide_on_focus_loss` when focus moves
    /// to another window `new_focus`.
    pub(super) fn auto_hide_scratchpads_except(&mut self, new_focus: Option<WindowId>) {
        let named_to_hide: Vec<u16> = self
            .scratchpad
            .named
            .iter()
            .filter_map(|(&slot, state)| {
                if state.hidden || Some(state.window) == new_focus || self.is_pinned(state.window) {
                    return None;
                }
                let auto_hide = self
                    .scratchpad_rules
                    .get(usize::from(slot))
                    .and_then(|r| r.auto_hide_on_focus_loss)
                    .unwrap_or(self.scratchpad_config.auto_hide_on_focus_loss);
                auto_hide.then_some(slot)
            })
            .collect();
        for slot in named_to_hide {
            if let Some(state) = self.scratchpad.named.get(&slot).copied() {
                let current_rect = self.windows.get(&state.window).and_then(|w| match w.mode {
                    WindowMode::Floating { rect, .. } => Some(rect),
                    _ => None,
                });
                self.detach_from_workspace(state.window);
                if let Some(entry) = self.scratchpad.named.get_mut(&slot) {
                    entry.hidden = true;
                    if current_rect.is_some() {
                        entry.saved_rect = current_rect;
                    }
                }
            }
        }

        if self.scratchpad_config.auto_hide_on_focus_loss {
            let unnamed_to_hide: Vec<WindowId> = self
                .scratchpad
                .unnamed_shown
                .iter()
                .copied()
                .filter(|&id| Some(id) != new_focus)
                .collect();
            for id in unnamed_to_hide {
                self.hide_unnamed_window(id);
            }
        }
    }

    /// Handles monitor removal for scratchpad and special workspace membership.
    pub(super) fn migrate_scratchpads_on_monitor_remove(
        &mut self,
        removed_idx: usize,
        fallback_idx: usize,
        removed_usable: Rect,
        fallback_usable: Rect,
    ) {
        if let Some(open) = self.scratchpad.special.open_on {
            if open == removed_idx {
                self.scratchpad.special.open_on = Some(fallback_idx);
            } else if open > removed_idx {
                self.scratchpad.special.open_on = Some(open - 1);
            }
        }
        let fallback_ws = (self.monitors[fallback_idx].active_workspace + 1) as u8;
        let special_ids = self.special_window_ids();
        let stashed_ids: Vec<WindowId> = self
            .scratchpad
            .unnamed_stash
            .iter()
            .copied()
            .chain(
                self.scratchpad
                    .named
                    .values()
                    .filter(|s| s.hidden)
                    .map(|s| s.window),
            )
            .chain(special_ids)
            .collect();
        for id in stashed_ids {
            if let Some(win) = self.windows.get_mut(&id) {
                if win.monitor == removed_idx {
                    win.mode.relocate_float(removed_usable, fallback_usable);
                    if win.mode.has_float() {
                        win.min_size = None;
                    }
                    win.monitor = fallback_idx;
                    win.workspace = fallback_ws;
                } else if win.monitor > removed_idx {
                    win.monitor -= 1;
                }
            }
        }
    }
}

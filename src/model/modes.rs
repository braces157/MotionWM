use super::*;

impl WindowMode {
    pub(super) fn is_active_pin(&self) -> bool {
        matches!(self, Self::Floating { pinned: true, .. })
    }

    pub(super) fn has_pinned_state(&self) -> bool {
        matches!(
            self,
            Self::Floating { pinned: true, .. }
                | Self::Fullscreen {
                    floating: Some(SavedFloat { pinned: true, .. }),
                    ..
                }
                | Self::Minimized {
                    floating: Some(SavedFloat { pinned: true, .. }),
                    ..
                }
                | Self::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating { pinned: true, .. }
                }
        )
    }

    pub(super) fn has_float(&self) -> bool {
        matches!(
            self,
            Self::Floating { .. }
                | Self::Fullscreen {
                    previous_was_floating: true,
                    ..
                }
                | Self::Minimized {
                    previous_was_floating: true,
                    ..
                }
                | Self::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating { .. }
                }
        )
    }

    pub(super) fn relocate_float(&mut self, from: Rect, to: Rect) {
        let rect = match self {
            Self::Floating { rect, .. }
            | Self::NativeFullscreen {
                previous: NativeFullscreenPrevious::Floating { rect, .. },
            }
            | Self::Fullscreen {
                floating: Some(SavedFloat { rect, .. }),
                ..
            }
            | Self::Minimized {
                floating: Some(SavedFloat { rect, .. }),
                ..
            } => rect,
            _ => return,
        };
        *rect = float_destination(from, to, *rect, *rect);
    }

    pub(super) fn restore_float(saved: Option<SavedFloat>, usable: Rect) -> Self {
        if let Some(saved) = saved {
            if !saved.rect.is_empty() && (usable.is_empty() || saved.rect.overlaps(usable)) {
                return Self::Floating {
                    rect: saved.rect,
                    centered: saved.centered,
                    topmost: saved.topmost,
                    pinned: saved.pinned,
                };
            }
            let mut fallback = Self::centered_float(usable);
            if let Self::Floating {
                topmost, pinned, ..
            } = &mut fallback
            {
                *pinned = saved.pinned;
                *topmost = saved.topmost || saved.pinned;
            }
            return fallback;
        }
        Self::centered_float(usable)
    }

    pub(super) fn centered_float(usable: Rect) -> Self {
        let width = (usable.width * 2 / 3).max(320).min(usable.width);
        let height = (usable.height * 2 / 3).max(240).min(usable.height);
        Self::Floating {
            rect: Rect::new(
                usable.x + (usable.width - width) / 2,
                usable.y + (usable.height - height) / 2,
                width,
                height,
            ),
            centered: true,
            topmost: true,
            pinned: false,
        }
    }
}

impl WorkspaceModel {
    #[cfg(windows)]
    pub(crate) fn float_flags(&mut self, id: WindowId, (center, above, pin): (bool, bool, bool)) {
        if let Some(ManagedWindow {
            mode:
                WindowMode::Floating {
                    centered,
                    topmost,
                    pinned,
                    ..
                },
            ..
        }) = self.windows.get_mut(&id)
        {
            *centered = center;
            *topmost = above || pin;
            *pinned = pin;
        }
    }

    /// Applies initial `centered`/`topmost` rule options without clobbering a user's `pinned` toggle.
    #[cfg(windows)]
    pub(crate) fn sync_float_rule_flags(&mut self, id: WindowId, (center, above): (bool, bool)) {
        if let Some(ManagedWindow {
            mode:
                WindowMode::Floating {
                    centered,
                    topmost,
                    pinned,
                    ..
                },
            ..
        }) = self.windows.get_mut(&id)
        {
            *centered = center;
            *topmost = above || *pinned;
        }
    }

    /// Whether this window stays visible across all workspaces on its monitor.
    pub fn is_pinned(&self, id: WindowId) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|w| w.mode.is_active_pin())
    }

    /// Whether this window is pinned or preserves a pinned flag across minimize/fullscreen.
    pub fn has_pinned_state(&self, id: WindowId) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|w| w.mode.has_pinned_state())
    }

    /// Re-centers the focused floating window inside the monitor's usable work area (or the
    /// special overlay area when focused in the special workspace), preserving its current size.
    pub fn center_focused_floating(&mut self) -> Result<(), ModelError> {
        if self.paused {
            return Ok(());
        }
        let Some(id) = self.focused_window() else {
            return Ok(());
        };
        let Some(managed) = self.windows.get(&id).copied() else {
            return Ok(());
        };
        let WindowMode::Floating {
            rect,
            topmost,
            pinned,
            ..
        } = managed.mode
        else {
            return Ok(());
        };
        let area = if self.is_in_special_workspace(id) {
            self.special_area(managed.monitor)
        } else {
            self.monitors[managed.monitor].usable_rect
        };
        if area.is_empty() {
            return Ok(());
        }
        let next_mode = if rect.is_empty() {
            let mut fallback = WindowMode::centered_float(area);
            if let WindowMode::Floating {
                topmost: t,
                pinned: p,
                ..
            } = &mut fallback
            {
                *t = topmost;
                *p = pinned;
            }
            fallback
        } else {
            let x = area.x + (area.width - rect.width) / 2;
            let y = (area.y + (area.height - rect.height) / 2).max(area.y);
            WindowMode::Floating {
                rect: Rect::new(x, y, rect.width, rect.height),
                centered: true,
                topmost,
                pinned,
            }
        };
        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = next_mode;
        }
        Ok(())
    }

    /// Toggles global pinning on the focused window. Tiled windows float first so they can stay
    /// visible across workspace switches and return to tiling when unpinned; already-floating
    /// windows stay floating on the active workspace when unpinned.
    pub fn toggle_pin(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        if !self.windows.contains_key(&id) {
            return Err(LayoutError::WindowNotFound(id).into());
        }
        if self.is_in_special_workspace(id) {
            self.move_to_special_workspace()?;
        }
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let ws_idx = (managed.workspace - 1) as usize;
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;

        match managed.mode {
            WindowMode::Tiling => {
                let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];
                ws.record_sole_tile_width(&mut self.windows, id);
                ws.remove_tiled(id);
                ws.push_float(id, true);
                ws.set_focus(Some(id));
                let mut mode = WindowMode::centered_float(usable);
                if let WindowMode::Floating {
                    pinned, topmost, ..
                } = &mut mode
                {
                    *pinned = true;
                    *topmost = true;
                }
                if let Some(entry) = self.windows.get_mut(&id) {
                    entry.mode = mode;
                }
                if !self.pinned_from_tiling.contains(&id) {
                    self.pinned_from_tiling.push(id);
                }
                self.scratchpad.unnamed_shown.retain(|&w| w != id);
                self.scratchpad.unnamed_order.retain(|&w| w != id);
            }
            WindowMode::Floating {
                rect,
                centered,
                topmost,
                pinned,
            } => {
                let next_pinned = !pinned;
                let was_tiled = self.pinned_from_tiling.contains(&id);
                if !next_pinned && was_tiled {
                    self.pinned_from_tiling.retain(|&w| w != id);
                    self.leave_fullscreen(managed.monitor, ws_idx)?;
                    let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];
                    ws.floating.retain(|&w| w != id);
                    ws.insert_tiled_with_width(id, usable, gap, managed.tiled_width)?;
                    ws.set_focus(Some(id));
                    if let Some(entry) = self.windows.get_mut(&id) {
                        entry.mode = WindowMode::Tiling;
                    }
                } else {
                    if !next_pinned {
                        self.pinned_from_tiling.retain(|&w| w != id);
                    }
                    if let Some(entry) = self.windows.get_mut(&id) {
                        entry.mode = WindowMode::Floating {
                            rect,
                            centered,
                            topmost: topmost || next_pinned,
                            pinned: next_pinned,
                        };
                    }
                    if next_pinned {
                        self.scratchpad.unnamed_shown.retain(|&w| w != id);
                        self.scratchpad.unnamed_order.retain(|&w| w != id);
                    }
                }
            }
            _ => {}
        }
        if managed.mode.is_active_pin() && !self.is_pinned(id) {
            self.reassign_unpinned_tag(managed.monitor, id, (ws_idx + 1) as u8);
        }
        self.sync_window_across_tags(managed.monitor, id);
        self.collapse_trailing_empty(managed.monitor);
        Ok(())
    }

    fn reassign_unpinned_tag(&mut self, monitor: usize, id: WindowId, current_tag: u8) {
        if !self.is_tag_mode(monitor) {
            return;
        }
        let old_mask = self.window_tags(id);
        if let Some(new_mask) = TagMask::single(current_tag)
            && let Some(ts) = self.monitors[monitor].tag_state.as_mut()
        {
            ts.window_tags.insert(id, new_mask);
        }
        if let Some(old) = old_mask {
            for tag in old.iter().filter(|&t| t != current_tag) {
                self.reconcile_canonical_tag(monitor, tag, false);
            }
        }
    }

    /// Whether this window floats above all normal tiles (topmost floats or open special workspace).
    pub(crate) fn is_on_top(&self, id: WindowId) -> bool {
        let mode = self.windows.get(&id).map(|w| w.mode);
        matches!(mode, Some(WindowMode::Floating { topmost: true, .. }))
            || self.is_in_open_special(id)
    }

    pub(crate) fn accept_float_bounds(&mut self, id: WindowId, bounds: Rect) -> bool {
        let Some(win) = self.windows.get_mut(&id) else {
            return false;
        };
        if let WindowMode::Floating { rect, .. } = &mut win.mode
            && !bounds.is_empty()
            && bounds.overlaps(self.monitors[win.monitor].spec.monitor_rect)
        {
            *rect = bounds;
            return true;
        }
        false
    }

    #[cfg(any(windows, test))]
    pub(crate) fn record_float_drop(&mut self, id: WindowId, bounds: Rect) {
        if bounds.is_empty()
            || !matches!(
                self.window(id).map(|w| w.mode),
                Some(WindowMode::Floating { .. })
            )
        {
            return;
        }
        let x = bounds.x + bounds.width / 2;
        let y = bounds.y + bounds.height / 2;
        if let Some(dest) = self.monitor_at(x, y)
            && self.windows[&id].monitor != dest
        {
            let ws = (self.monitors[dest].active_workspace + 1) as u8;
            let _ = self.move_and_follow(Some(id), Some(dest), ws);
        }
        if let Some(ManagedWindow {
            mode: WindowMode::Floating { rect, centered, .. },
            ..
        }) = self.windows.get_mut(&id)
        {
            *rect = bounds;
            *centered = false;
        }
    }

    pub fn toggle_floating(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if self.is_in_special_workspace(id) {
            let area = self.special_area(managed.monitor);
            let gap = self.monitors[managed.monitor].inner_gap_px;
            if matches!(managed.mode, WindowMode::Floating { .. }) {
                self.leave_special_fullscreen(area, gap)?;
            }
            let ws = &mut self.scratchpad.special.workspace;
            let new_mode = match managed.mode {
                WindowMode::Tiling => {
                    ws.record_sole_tile_width(&mut self.windows, id);
                    ws.remove_tiled(id);
                    ws.floating.push(id);
                    ws.focused_window = Some(id);
                    WindowMode::centered_float(area)
                }
                WindowMode::Floating { .. } => {
                    ws.floating.retain(|&w| w != id);
                    ws.insert_tiled_with_width(id, area, gap, managed.tiled_width)?;
                    WindowMode::Tiling
                }
                WindowMode::Fullscreen {
                    previous_was_floating,
                    floating,
                    ..
                } => {
                    ws.forget_fullscreen(id);
                    if previous_was_floating {
                        if !ws.owns_slot(id) {
                            ws.insert_tiled_with_width(id, area, gap, managed.tiled_width)?;
                        }
                        WindowMode::Tiling
                    } else {
                        ws.record_sole_tile_width(&mut self.windows, id);
                        ws.remove_tiled(id);
                        ws.floating.push(id);
                        ws.focused_window = Some(id);
                        WindowMode::restore_float(floating, area)
                    }
                }
                other => other,
            };
            ws.set_focus(Some(id));
            if let Some(entry) = self.windows.get_mut(&id) {
                entry.mode = new_mode;
            }
            return Ok(());
        }
        let ws_idx = (managed.workspace - 1) as usize;
        if matches!(
            managed.mode,
            WindowMode::Floating { .. }
                | WindowMode::Fullscreen {
                    previous_was_floating: true,
                    ..
                }
        ) {
            if matches!(managed.mode, WindowMode::Floating { .. }) {
                self.leave_fullscreen(managed.monitor, ws_idx)?;
            }
            self.pinned_from_tiling.retain(|&w| w != id);
            self.scratchpad.unnamed_shown.retain(|&w| w != id);
            self.scratchpad.unnamed_order.retain(|&w| w != id);
        }
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Tiling => {
                ws.record_sole_tile_width(&mut self.windows, id);
                ws.remove_tiled(id);
                ws.floating.push(id);
                ws.focused_window = Some(id);
                WindowMode::centered_float(usable)
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.insert_tiled_with_width(id, usable, gap, managed.tiled_width)?;
                WindowMode::Tiling
            }
            WindowMode::Fullscreen {
                previous_was_floating,
                floating,
                ..
            } => {
                ws.forget_fullscreen(id);
                if previous_was_floating {
                    if !ws.owns_slot(id) {
                        ws.insert_tiled_with_width(id, usable, gap, managed.tiled_width)?;
                    }
                    WindowMode::Tiling
                } else {
                    ws.record_sole_tile_width(&mut self.windows, id);
                    ws.remove_tiled(id);
                    ws.floating.push(id);
                    ws.focused_window = Some(id);
                    WindowMode::restore_float(floating, usable)
                }
            }
            other => other,
        };
        ws.set_focus(Some(id));

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        if managed.mode.is_active_pin() && !self.is_pinned(id) {
            self.reassign_unpinned_tag(managed.monitor, id, (ws_idx + 1) as u8);
        }
        self.sync_window_across_tags(managed.monitor, id);
        Ok(())
    }

    pub fn toggle_fullscreen(&mut self) -> Result<(), ModelError> {
        self.toggle_fullscreen_mode(false)
    }

    /// Toggles maximizing the focused window to the monitor work area edges (zero outer gaps,
    /// keeping taskbar/bars visible), matching Niri's `maximize-window-to-edges`.
    pub fn toggle_maximize_edges(&mut self) -> Result<(), ModelError> {
        self.toggle_fullscreen_mode(true)
    }

    fn toggle_fullscreen_mode(&mut self, to_edges: bool) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        self.toggle_fullscreen_for_window(id, to_edges)
    }

    /// Explicitly enters or exits managed fullscreen for a specific window on its workspace
    /// without switching monitors or active workspaces. On that workspace, focus moves to the
    /// fullscreen window to maintain visibility unless the previously focused window stays
    /// visible above fullscreen (e.g., a pinned float).
    pub fn set_window_fullscreen(&mut self, id: WindowId, active: bool) -> Result<(), ModelError> {
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let is_fs = matches!(managed.mode, WindowMode::Fullscreen { .. });
        if is_fs == active {
            return Ok(());
        }
        self.toggle_fullscreen_for_window(id, false)
    }

    fn toggle_fullscreen_for_window(
        &mut self,
        id: WindowId,
        to_edges: bool,
    ) -> Result<(), ModelError> {
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if self.is_in_special_workspace(id) {
            let area = self.special_area(managed.monitor);
            let gap = self.monitors[managed.monitor].inner_gap_px;
            if matches!(
                managed.mode,
                WindowMode::Floating { .. } | WindowMode::Tiling
            ) {
                self.leave_special_fullscreen(area, gap)?;
            }
            let ws = &mut self.scratchpad.special.workspace;
            let new_mode = Self::apply_fullscreen_toggle(ws, managed, area, gap, to_edges, false)?;
            ws.set_focus(Some(id));
            if let Some(entry) = self.windows.get_mut(&id) {
                entry.mode = new_mode;
            }
            return Ok(());
        }
        let ws_idx = (managed.workspace - 1) as usize;
        if matches!(
            managed.mode,
            WindowMode::Floating { .. } | WindowMode::Tiling
        ) {
            self.leave_fullscreen(managed.monitor, ws_idx)?;
        }
        let pinned_others: Vec<WindowId> = self.monitors[managed.monitor].workspaces[ws_idx]
            .floating
            .iter()
            .copied()
            .filter(|&w| w != id && self.is_pinned(w))
            .collect();
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];
        let prev_focus = ws.focused_window;

        let new_mode = Self::apply_fullscreen_toggle(ws, managed, usable, gap, to_edges, false)?;
        if matches!(new_mode, WindowMode::Fullscreen { .. }) {
            for pin in pinned_others {
                if !ws.above_fullscreen.contains(&pin) {
                    ws.above_fullscreen.push(pin);
                }
            }
            if prev_focus.is_some_and(|w| w != id && ws.above_fullscreen.contains(&w)) {
                ws.set_focus(prev_focus);
            } else {
                ws.set_focus(Some(id));
            }
        } else {
            ws.set_focus(Some(id));
        }

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        self.sync_window_across_tags(managed.monitor, id);
        Ok(())
    }

    fn apply_fullscreen_toggle(
        ws: &mut AuthoritativeWorkspace,
        managed: ManagedWindow,
        usable: Rect,
        gap: i32,
        to_edges: bool,
        exit_only: bool,
    ) -> Result<WindowMode, ModelError> {
        let id = managed.id;
        let new_mode = match managed.mode {
            WindowMode::Fullscreen {
                previous_was_floating,
                floating,
                to_edges: current_edges,
            } => {
                if !exit_only && current_edges != to_edges {
                    ws.fullscreen = Some(id);
                    ws.focused_window = Some(id);
                    WindowMode::Fullscreen {
                        previous_was_floating,
                        floating,
                        to_edges,
                    }
                } else {
                    ws.forget_fullscreen(id);
                    if previous_was_floating {
                        ws.floating.push(id);
                        WindowMode::restore_float(floating, usable)
                    } else {
                        // Sessions saved by older versions do not keep the tile.
                        if !ws.owns_slot(id) {
                            ws.insert_tiled_with_width(id, usable, gap, managed.tiled_width)?;
                        }
                        WindowMode::Tiling
                    }
                }
            }
            WindowMode::Floating {
                rect,
                centered,
                topmost,
                pinned,
            } => {
                ws.floating.retain(|&w| w != id);
                ws.fullscreen = Some(id);
                ws.above_fullscreen.clear();
                ws.focused_window = Some(id);
                WindowMode::Fullscreen {
                    previous_was_floating: true,
                    floating: Some(SavedFloat {
                        rect,
                        centered,
                        topmost,
                        pinned,
                    }),
                    to_edges,
                }
            }
            WindowMode::Tiling => {
                ws.fullscreen = Some(id);
                ws.above_fullscreen.clear();
                ws.focused_window = Some(id);
                WindowMode::Fullscreen {
                    previous_was_floating: false,
                    floating: None,
                    to_edges,
                }
            }
            WindowMode::NativeFullscreen { .. } | WindowMode::Minimized { .. } => managed.mode,
        };
        Ok(new_mode)
    }

    /// Returns all active (non-minimized, non-pinned) windows belonging to the currently active
    /// workspace (or the special workspace when it is focused), in deterministic order for `close-all`.
    pub fn active_workspace_closable_windows(&self) -> Vec<WindowId> {
        let special = self.is_special_focused();
        let ws = if special {
            &self.scratchpad.special.workspace
        } else {
            let mon = &self.monitors[self.focused_monitor];
            &mon.workspaces[mon.active_workspace]
        };
        let mut out = Vec::new();
        let mut push_unique = |id: WindowId| {
            if (special || !self.has_pinned_state(id)) && !out.contains(&id) {
                out.push(id);
            }
        };
        if let Some(fs) = ws.fullscreen {
            push_unique(fs);
        }
        for tile in &ws.equal_tiles {
            push_unique(tile.id);
        }
        for stack in &ws.stacks {
            for &id in stack {
                push_unique(id);
            }
        }
        for &id in &ws.floating {
            push_unique(id);
        }
        out
    }

    pub(super) fn leave_special_fullscreen(
        &mut self,
        area: Rect,
        gap: i32,
    ) -> Result<(), ModelError> {
        let Some(full) = self.scratchpad.special.workspace.fullscreen else {
            return Ok(());
        };
        let Some(managed) = self.windows.get(&full).copied() else {
            self.scratchpad.special.workspace.forget_fullscreen(full);
            return Ok(());
        };
        let focused = self.scratchpad.special.workspace.focused_window;
        let ws = &mut self.scratchpad.special.workspace;
        let new_mode = Self::apply_fullscreen_toggle(ws, managed, area, gap, false, true)?;
        ws.set_focus(focused.or(Some(full)));
        if let Some(entry) = self.windows.get_mut(&full) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    /// Puts the app that fills this workspace back into its tile without relying on global focus.
    pub(super) fn leave_fullscreen(
        &mut self,
        monitor: usize,
        ws_idx: usize,
    ) -> Result<(), ModelError> {
        let Some(full) = self.monitors[monitor].workspaces[ws_idx].fullscreen else {
            return Ok(());
        };
        let Some(managed) = self.windows.get(&full).copied() else {
            self.monitors[monitor].workspaces[ws_idx].forget_fullscreen(full);
            return Ok(());
        };
        let focused = self.monitors[monitor].workspaces[ws_idx].focused_window;
        let usable = self.monitors[monitor].usable_rect;
        let gap = self.monitors[monitor].inner_gap_px;
        let ws = &mut self.monitors[monitor].workspaces[ws_idx];
        let new_mode = Self::apply_fullscreen_toggle(ws, managed, usable, gap, false, true)?;
        ws.set_focus(focused.or(Some(full)));
        if let Some(entry) = self.windows.get_mut(&full) {
            entry.mode = new_mode;
        }
        self.sync_window_across_tags(monitor, full);
        Ok(())
    }

    pub fn set_native_fullscreen(
        &mut self,
        window: WindowId,
        active: bool,
    ) -> Result<bool, ModelError> {
        let managed = self
            .windows
            .get_mut(&window)
            .ok_or(LayoutError::WindowNotFound(window))?;
        let next_mode = if active {
            match managed.mode {
                WindowMode::Tiling => WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Tiling,
                },
                WindowMode::Floating {
                    rect,
                    centered,
                    topmost,
                    pinned,
                } => WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating {
                        rect,
                        centered,
                        topmost,
                        pinned,
                    },
                },
                WindowMode::NativeFullscreen { .. }
                | WindowMode::Fullscreen { .. }
                | WindowMode::Minimized { .. } => return Ok(false),
            }
        } else {
            match managed.mode {
                WindowMode::NativeFullscreen { previous } => match previous {
                    NativeFullscreenPrevious::Tiling => WindowMode::Tiling,
                    NativeFullscreenPrevious::Floating {
                        rect,
                        centered,
                        topmost,
                        pinned,
                    } => WindowMode::Floating {
                        rect,
                        centered,
                        topmost,
                        pinned,
                    },
                },
                _ => return Ok(false),
            }
        };
        managed.mode = next_mode;
        Ok(true)
    }

    pub fn toggle_minimized(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        self.toggle_minimized_window(id)
    }

    pub fn minimize_window(&mut self, id: WindowId) -> Result<(), ModelError> {
        if matches!(
            self.window(id).map(|w| w.mode),
            Some(WindowMode::Minimized { .. })
        ) {
            return Ok(());
        }
        self.toggle_minimized_window(id)
    }

    /// Follows what the user did in the taskbar.
    pub(crate) fn set_minimized(
        &mut self,
        id: WindowId,
        minimized: bool,
    ) -> Result<(), ModelError> {
        let mode = self.window(id).map(|w| w.mode);
        if minimized == matches!(mode, Some(WindowMode::Minimized { .. })) {
            return Ok(());
        }
        self.toggle_minimized_window(id)
    }

    pub(super) fn toggle_minimized_window(&mut self, id: WindowId) -> Result<(), ModelError> {
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let returns_to_tile = matches!(
            managed.mode,
            WindowMode::Minimized {
                previous_was_floating: false,
                ..
            }
        );
        if self.is_in_special_workspace(id) {
            let area = self.special_area(managed.monitor);
            let gap = self.monitors[managed.monitor].inner_gap_px;
            if returns_to_tile {
                self.leave_special_fullscreen(area, gap)?;
            }
            let ws = &mut self.scratchpad.special.workspace;
            ws.record_sole_tile_width(&mut self.windows, id);
            let saved_width = self
                .windows
                .get(&id)
                .map_or(ColumnWidth::default(), |w| w.tiled_width);
            let new_mode =
                Self::apply_minimize_toggle(ws, id, managed.mode, area, gap, saved_width)?;
            if matches!(new_mode, WindowMode::Minimized { .. }) {
                if !self.scratchpad.special.minimized.contains(&id) {
                    self.scratchpad.special.minimized.push(id);
                }
                if !self.scratchpad.has_visible_special() {
                    self.scratchpad.special.focused = false;
                }
            } else {
                self.scratchpad.special.minimized.retain(|&w| w != id);
                if self.scratchpad.special.open_on == Some(managed.monitor) {
                    self.scratchpad.special.focused = true;
                }
            }
            if let Some(entry) = self.windows.get_mut(&id) {
                entry.mode = new_mode;
            }
            return Ok(());
        }

        let ws_idx = (managed.workspace - 1) as usize;
        if returns_to_tile {
            self.leave_fullscreen(managed.monitor, ws_idx)?;
        }
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];
        ws.record_sole_tile_width(&mut self.windows, id);
        let saved_width = self
            .windows
            .get(&id)
            .map_or(ColumnWidth::default(), |w| w.tiled_width);

        let new_mode = Self::apply_minimize_toggle(ws, id, managed.mode, usable, gap, saved_width)?;

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        self.sync_window_across_tags(managed.monitor, id);
        Ok(())
    }

    fn apply_minimize_toggle(
        ws: &mut AuthoritativeWorkspace,
        id: WindowId,
        mode: WindowMode,
        usable: Rect,
        gap: i32,
        saved_width: ColumnWidth,
    ) -> Result<WindowMode, ModelError> {
        let new_mode = match mode {
            WindowMode::Minimized {
                previous_was_floating,
                floating,
            } => {
                if previous_was_floating {
                    ws.push_float(id, true);
                    ws.set_focus(Some(id));
                    WindowMode::restore_float(floating, usable)
                } else {
                    ws.insert_tiled_with_width(id, usable, gap, saved_width)?;
                    WindowMode::Tiling
                }
            }
            WindowMode::Floating {
                rect,
                centered,
                topmost,
                pinned,
            } => {
                ws.floating.retain(|&w| w != id);
                ws.forget_fullscreen(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating: true,
                    floating: Some(SavedFloat {
                        rect,
                        centered,
                        topmost,
                        pinned,
                    }),
                }
            }
            WindowMode::Tiling => {
                ws.remove_tiled(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating: false,
                    floating: None,
                }
            }
            WindowMode::Fullscreen {
                previous_was_floating,
                floating,
                ..
            } => {
                ws.remove_tiled(id);
                ws.forget_fullscreen(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating,
                    floating,
                }
            }
            WindowMode::NativeFullscreen { previous } => {
                let (previous_was_floating, floating) = match previous {
                    NativeFullscreenPrevious::Tiling => {
                        ws.remove_tiled(id);
                        (false, None)
                    }
                    NativeFullscreenPrevious::Floating {
                        rect,
                        centered,
                        topmost,
                        pinned,
                    } => {
                        ws.floating.retain(|&w| w != id);
                        (
                            true,
                            Some(SavedFloat {
                                rect,
                                centered,
                                topmost,
                                pinned,
                            }),
                        )
                    }
                };
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating,
                    floating,
                }
            }
        };
        Ok(new_mode)
    }

    pub fn toggle_split_axis(&mut self) {
        let mon_idx = self.focused_monitor;
        let ws_idx = self.monitors[mon_idx].active_workspace;
        let next = self.monitors[mon_idx].workspaces[ws_idx].mode.toggled();
        let _ = self.set_workspace_layout_mode(mon_idx, (ws_idx + 1) as u8, next);
    }
}

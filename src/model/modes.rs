use super::*;

impl WindowMode {
    pub(super) fn relocate_float(&mut self, from: Rect, to: Rect) {
        let rect = match self {
            Self::Floating { rect, .. }
            | Self::NativeFullscreen {
                previous: NativeFullscreenPrevious::Floating { rect, .. },
            } => rect,
            _ => return,
        };
        *rect = float_destination(from, to, *rect, *rect);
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
        }
    }
}

impl WorkspaceModel {
    #[cfg(windows)]
    pub(crate) fn float_flags(&mut self, id: WindowId, (center, above): (bool, bool)) {
        if let Some(ManagedWindow {
            mode: WindowMode::Floating {
                centered, topmost, ..
            },
            ..
        }) = self.windows.get_mut(&id)
        {
            *centered = center;
            *topmost = above;
        }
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
        if let Some(dest) = self
            .monitors
            .iter()
            .position(|mon| movement::contains_point(mon.spec.monitor_rect, x, y))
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
        let ws_idx = (managed.workspace - 1) as usize;
        if matches!(managed.mode, WindowMode::Floating { .. }) {
            self.leave_fullscreen(managed.monitor, ws_idx)?;
        }
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Tiling => {
                ws.remove_tiled(id);
                ws.floating.push(id);
                ws.focused_window = Some(id);
                WindowMode::centered_float(usable)
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.insert_tiled(id, usable, gap)?;
                WindowMode::Tiling
            }
            other => other,
        };

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    pub fn toggle_fullscreen(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let ws_idx = (managed.workspace - 1) as usize;
        if matches!(
            managed.mode,
            WindowMode::Floating { .. } | WindowMode::Tiling
        ) {
            self.leave_fullscreen(managed.monitor, ws_idx)?;
        }
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Fullscreen {
                previous_was_floating,
            } => {
                ws.forget_fullscreen(id);
                if previous_was_floating {
                    ws.floating.push(id);
                    WindowMode::centered_float(usable)
                } else {
                    // Sessions saved by older versions do not keep the tile.
                    if !ws.owns_slot(id) {
                        ws.insert_tiled(id, usable, gap)?;
                    }
                    WindowMode::Tiling
                }
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.fullscreen = Some(id);
                ws.above_fullscreen.clear();
                ws.focused_window = Some(id);
                WindowMode::Fullscreen {
                    previous_was_floating: true,
                }
            }
            WindowMode::Tiling => {
                ws.fullscreen = Some(id);
                ws.above_fullscreen.clear();
                ws.focused_window = Some(id);
                WindowMode::Fullscreen {
                    previous_was_floating: false,
                }
            }
            WindowMode::NativeFullscreen { .. } | WindowMode::Minimized { .. } => managed.mode,
        };

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    /// Puts the app that fills this workspace back into its tile.
    pub(super) fn leave_fullscreen(
        &mut self,
        monitor: usize,
        ws_idx: usize,
    ) -> Result<(), ModelError> {
        let mon = &mut self.monitors[monitor];
        let ws = &mut mon.workspaces[ws_idx];
        let Some(full) = ws.fullscreen else {
            return Ok(());
        };
        let focused = ws.focused_window;
        let seen = (self.focused_monitor, mon.active_workspace);
        ws.focused_window = Some(full);
        mon.active_workspace = ws_idx;
        self.focused_monitor = monitor;
        let result = self.toggle_fullscreen();
        self.focused_monitor = seen.0;
        self.monitors[monitor].active_workspace = seen.1;
        self.monitors[monitor].workspaces[ws_idx].focused_window = focused.or(Some(full));
        result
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
                } => WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating {
                        rect,
                        centered,
                        topmost,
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
                    } => WindowMode::Floating {
                        rect,
                        centered,
                        topmost,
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
        let ws_idx = (managed.workspace - 1) as usize;
        let returns_to_tile = WindowMode::Minimized {
            previous_was_floating: false,
        };
        if managed.mode == returns_to_tile {
            self.leave_fullscreen(managed.monitor, ws_idx)?;
        }
        let usable = self.monitors[managed.monitor].usable_rect;
        let gap = self.monitors[managed.monitor].inner_gap_px;
        let ws = &mut self.monitors[managed.monitor].workspaces[ws_idx];

        let new_mode = match managed.mode {
            WindowMode::Minimized {
                previous_was_floating,
            } => {
                if previous_was_floating {
                    ws.push_float(id, true);
                    ws.focused_window = Some(id);
                    WindowMode::Floating {
                        rect: usable,
                        centered: true,
                        topmost: true,
                    }
                } else {
                    ws.insert_tiled(id, usable, gap)?;
                    WindowMode::Tiling
                }
            }
            WindowMode::Floating { .. } => {
                ws.floating.retain(|&w| w != id);
                ws.forget_fullscreen(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating: true,
                }
            }
            WindowMode::Tiling => {
                ws.remove_tiled(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating: false,
                }
            }
            WindowMode::Fullscreen {
                previous_was_floating,
            } => {
                ws.remove_tiled(id);
                ws.forget_fullscreen(id);
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating,
                }
            }
            WindowMode::NativeFullscreen { previous } => {
                let previous_was_floating = match previous {
                    NativeFullscreenPrevious::Tiling => {
                        ws.remove_tiled(id);
                        false
                    }
                    NativeFullscreenPrevious::Floating { .. } => {
                        ws.floating.retain(|&w| w != id);
                        true
                    }
                };
                ws.ensure_focus();
                WindowMode::Minimized {
                    previous_was_floating,
                }
            }
        };

        if let Some(entry) = self.windows.get_mut(&id) {
            entry.mode = new_mode;
        }
        Ok(())
    }

    pub fn toggle_split_axis(&mut self) {
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        ws.set_manual(ws.mode.toggled());
    }
}

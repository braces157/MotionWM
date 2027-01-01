//! Live desktop and Overview EasyMotion jump-label lifecycle.

use super::*;
use crate::config::parse_hex_rgb;
use crate::input::labels::{JumpSession, JumpStep, JumpTargetInput, collect_jump_targets};
use crate::win32::jump_overlay::JumpOverlays;

#[derive(Default)]
pub(super) struct JumpRuntime {
    session: Option<JumpSession>,
    overlays: JumpOverlays,
    /// Explicitly triggered Overview jump session (`Alt+J` while `overview_jump_labels = false`).
    overview_manual: bool,
}

impl JumpRuntime {
    pub(super) fn is_active(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn is_desktop_active(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.from_overview())
    }
}

impl LiveSession {
    fn jump_accent_rgb(&self) -> [u8; 3] {
        self.config
            .appearance
            .active_border_hex(true, false)
            .and_then(parse_hex_rgb)
            .or_else(|| parse_hex_rgb(&self.config.appearance.focused_border_hex))
            .unwrap_or([0x89, 0xB4, 0xFA])
    }

    fn monitor_descriptors(&self) -> Vec<(usize, Rect, u32)> {
        let model = self.controller.model();
        (0..model.monitor_count())
            .filter_map(|idx| {
                let spec = model.monitor_spec(idx)?;
                Some((idx, spec.work_rect, spec.dpi))
            })
            .collect()
    }

    fn sync_jump_overlays(&mut self) {
        let Some(session) = &self.jump.session else {
            self.jump.overlays.hide_all();
            self.renderer.clear_overview_jump_badges();
            return;
        };
        let badges = session.badges();
        let accent = self.jump_accent_rgb();
        let dark = !self.config.appearance.windows_light_theme;
        if session.from_overview() {
            // Overview badges live directly inside the DirectComposition scene graph so they move
            // atomically with each tile at native GPU vsync with zero frame lag.
            self.jump.overlays.hide_all();
            self.renderer
                .set_overview_jump_badges(&badges, accent, dark);
            return;
        }
        self.renderer.clear_overview_jump_badges();
        let monitors = self.monitor_descriptors();
        self.jump.overlays.sync(&monitors, &badges, accent, dark);
    }

    /// Starts desktop Jump Mode across visible windows (or refreshes Overview labels if open).
    pub(super) fn start_jump_window(&mut self) {
        if self.controller.model().is_paused()
            || self.controller.model().dragging_window().is_some()
        {
            return;
        }
        self.cancel_switcher();
        if self.overview.is_open() {
            if self.jump.overview_manual {
                self.cancel_jump();
            } else {
                self.sync_overview_jump(true);
            }
            return;
        }
        // Toggle off if already in desktop Jump Mode.
        if self.jump.is_desktop_active() {
            self.cancel_jump();
            return;
        }
        let inputs = collect_jump_targets(
            self.controller.model(),
            self.config.input.jump_active_monitor_only,
        );

        let session = JumpSession::new(&self.config.input.normalized_jump_labels(), inputs, false);
        if session.is_empty() {
            self.cancel_jump();
            return;
        }
        self.jump.session = Some(session);
        KeyboardHookGuard::set_jump_mode(true);
        self.sync_jump_overlays();
    }

    /// Creates or updates Overview jump labels over the currently visible Overview panes.
    pub(super) fn sync_overview_jump(&mut self, force: bool) {
        if force && self.overview.is_open() {
            self.jump.overview_manual = true;
        }
        let enabled = self.overview.is_open()
            && (self.config.input.overview_jump_labels || self.jump.overview_manual);
        if !enabled {
            if self
                .jump
                .session
                .as_ref()
                .is_some_and(JumpSession::from_overview)
                || self.jump.overview_manual
            {
                self.cancel_jump();
            }
            return;
        }
        let panes = self.renderer.overview_pane_rects();
        let model = self.controller.model();
        let resolved: Vec<JumpTargetInput> = panes
            .into_iter()
            .filter_map(|(window, area, workspace, rect)| {
                let mon_idx = (0..model.monitor_count())
                    .find(|&i| model.monitor_spec(i).is_some_and(|s| s.work_rect == area))?;
                let spec = model.monitor_spec(mon_idx)?;
                Some(JumpTargetInput {
                    window,
                    monitor: mon_idx,
                    monitor_origin: (spec.monitor_rect.x, spec.monitor_rect.y),
                    workspace,
                    rect,
                })
            })
            .collect();

        if resolved.is_empty() {
            if self
                .jump
                .session
                .as_ref()
                .is_some_and(JumpSession::from_overview)
                || self.jump.overview_manual
            {
                self.cancel_jump();
            }
            return;
        }

        if self.jump.overview_manual {
            KeyboardHookGuard::set_overview_jump_active(true);
        }

        // Preserve assigned labels and typed prefix when the set of visible panes is unchanged.
        let same_windows = self.jump.session.as_ref().is_some_and(|s| {
            s.from_overview()
                && s.targets().len() == resolved.len()
                && resolved
                    .iter()
                    .all(|r| s.targets().iter().any(|t| t.window == r.window))
        });
        if same_windows {
            let live_rects: Vec<(WindowId, usize, Rect)> = resolved
                .iter()
                .map(|r| (r.window, r.monitor, r.rect))
                .collect();
            let changed = self
                .jump
                .session
                .as_mut()
                .is_some_and(|s| s.update_rects(&live_rects));
            if changed {
                self.sync_jump_overlays();
            }
            return;
        }

        let session = JumpSession::new(&self.config.input.normalized_jump_labels(), resolved, true);
        self.jump.session = (!session.is_empty()).then_some(session);
        self.sync_jump_overlays();
    }

    pub(super) fn handle_jump_key(&mut self, ch: char, now_ns: u64) {
        let Some(step) = self.jump.session.as_mut().map(|s| s.feed_char(ch)) else {
            return;
        };
        match step {
            JumpStep::Matched(target) => {
                let was_overview = self
                    .jump
                    .session
                    .as_ref()
                    .is_some_and(JumpSession::from_overview);
                self.cancel_jump();
                let ok = self
                    .execute_and_animate(ManagerCommand::FocusWindow { window: target }, now_ns);
                if was_overview {
                    self.leave_overview_for(if ok {
                        OverviewExit::Activate
                    } else {
                        OverviewExit::Dismiss
                    });
                }
            }
            JumpStep::Narrowed => {
                self.sync_jump_overlays();
            }
            JumpStep::NoMatch => {}
        }
    }

    pub(super) fn handle_jump_backspace(&mut self) {
        if self
            .jump
            .session
            .as_mut()
            .is_some_and(JumpSession::backspace)
        {
            self.sync_jump_overlays();
        }
    }

    pub(super) fn cancel_jump(&mut self) {
        self.jump.session = None;
        self.jump.overview_manual = false;
        self.jump.overlays.hide_all();
        self.renderer.clear_overview_jump_badges();
        KeyboardHookGuard::set_jump_mode(false);
        KeyboardHookGuard::set_overview_jump_active(false);
    }

    fn sync_desktop_jump(&mut self) {
        let inputs = collect_jump_targets(
            self.controller.model(),
            self.config.input.jump_active_monitor_only,
        );
        if inputs.is_empty() {
            self.cancel_jump();
            return;
        }

        // If no new windows appeared (only geometry reflow and/or background closures), update
        // surviving rects in-place and drop closed windows while keeping surviving labels intact.
        let no_new_windows = self.jump.session.as_ref().is_some_and(|s| {
            !s.from_overview()
                && inputs
                    .iter()
                    .all(|r| s.targets().iter().any(|t| t.window == r.window))
        });
        if no_new_windows {
            let live_rects: Vec<(WindowId, usize, Rect)> = inputs
                .iter()
                .map(|r| (r.window, r.monitor, r.rect))
                .collect();
            let changed = self
                .jump
                .session
                .as_mut()
                .is_some_and(|s| s.update_rects(&live_rects));
            if self.jump.session.as_ref().is_none_or(JumpSession::is_empty) {
                self.cancel_jump();
            } else if changed {
                self.sync_jump_overlays();
            }
            return;
        }

        // A new window appeared on the desktop: rebuild targets cleanly so every tile is labeled.
        let session = JumpSession::new(&self.config.input.normalized_jump_labels(), inputs, false);
        if session.is_empty() {
            self.cancel_jump();
            return;
        }
        self.jump.session = Some(session);
        self.sync_jump_overlays();
    }

    pub(super) fn run_jump(&mut self) {
        if !self.jump.is_active() {
            return;
        }
        if self.controller.model().is_paused() {
            self.cancel_jump();
            return;
        }
        if self.jump.is_desktop_active() {
            if mouse_pressed() {
                self.cancel_jump();
                return;
            }
            self.sync_desktop_jump();
        }
    }
}

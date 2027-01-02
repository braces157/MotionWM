//! Live GNOME-style App Switcher runtime integration (Hybrid DComp + Native layered fallback).

use super::*;
use crate::config::{SwitcherScope, parse_hex_rgb};
use crate::input::SwitcherHold;
use crate::switcher::{SwitcherHit, SwitcherLayout, SwitcherModel};
use crate::win32::overlay_paint::{IconCache, paint_switcher_surface};
use crate::win32::switcher_overlay::{SwitcherLayeredOverlay, take_switcher_clicks};

/// Tracks active and already-closed App Switcher session epochs so delayed keyboard steps
/// from an older or click-closed session cannot overwrite a newer session's epoch or reopen a
/// closed popup, while still allowing valid fast taps (`Step(E)` + `Commit(E)` queued together).
#[derive(Default, Copy, Clone, Eq, PartialEq, Debug)]
struct SwitcherEpochState {
    active: Option<u64>,
    closed_through: u64,
}

impl SwitcherEpochState {
    fn active(&self) -> Option<u64> {
        self.active
    }

    fn can_accept_step(&self, epoch: Option<u64>) -> bool {
        let Some(e) = epoch else {
            return true;
        };
        if e <= self.closed_through {
            return false;
        }
        self.active.is_none_or(|cur| e >= cur)
    }

    fn accept_step(&mut self, epoch: Option<u64>) -> bool {
        if !self.can_accept_step(epoch) {
            return false;
        }
        if let Some(e) = epoch {
            if let Some(cur) = self.active
                && e > cur
            {
                self.closed_through = self.closed_through.max(cur);
            }
            self.active = Some(e);
        }
        true
    }

    fn open_from_ipc(&mut self, epoch: Option<u64>) {
        if let Some(cur) = self.active {
            self.closed_through = self.closed_through.max(cur);
        }
        self.active = epoch;
    }

    fn mark_aborted_step(&mut self, epoch: Option<u64>) {
        if let Some(e) = epoch {
            self.closed_through = self.closed_through.max(e);
        }
    }

    /// Returns `Some(clear_epoch)` if the close applies to the active (or idle) switcher,
    /// or `None` if `epoch` belongs to a different session than the currently open one.
    fn accept_close(&mut self, epoch: Option<u64>) -> Option<Option<u64>> {
        if let Some(e) = epoch {
            if let Some(cur) = self.active
                && e != cur
            {
                if e < cur {
                    self.closed_through = self.closed_through.max(e);
                }
                return None;
            }
            self.closed_through = self.closed_through.max(e);
        }
        let clear_epoch = self.active.take().or(epoch);
        if let Some(c) = clear_epoch {
            self.closed_through = self.closed_through.max(c);
        }
        Some(clear_epoch)
    }
}

#[derive(Default)]
pub(super) struct SwitcherRuntime {
    model: Option<SwitcherModel>,
    layout: Option<SwitcherLayout>,
    epochs: SwitcherEpochState,
    rendered_icon_revision: u64,
    monitor_work: Rect,
    dpi: u32,
    layered: SwitcherLayeredOverlay,
    icons: IconCache,
}

impl SwitcherRuntime {
    pub(super) fn is_open(&self) -> bool {
        self.model.is_some()
    }
}

impl LiveSession {
    fn switcher_accent_rgb(&self) -> [u8; 3] {
        self.config
            .appearance
            .active_border_hex(true, false)
            .and_then(parse_hex_rgb)
            .or_else(|| parse_hex_rgb(&self.config.appearance.focused_border_hex))
            .unwrap_or([0x89, 0xB4, 0xFA])
    }

    /// Opens the live App Switcher (if closed) and steps selection forward or backward.
    pub(super) fn switcher_step(
        &mut self,
        reverse: bool,
        scope_override: Option<SwitcherScope>,
        from_ipc: bool,
        epoch: Option<u64>,
    ) {
        if !from_ipc && !self.switcher.epochs.can_accept_step(epoch) {
            return;
        }
        if self.controller.model().is_paused()
            || self.controller.model().dragging_window().is_some()
        {
            if !self.switcher.is_open() {
                self.switcher.epochs.mark_aborted_step(epoch);
                KeyboardHookGuard::clear_switcher_active_if(epoch);
            }
            return;
        }
        self.cancel_jump();
        if self.overview.is_open() {
            self.leave_overview_for(OverviewExit::Yield);
        }

        if let Some(model) = self.switcher.model.as_mut() {
            if !from_ipc {
                let _ = self.switcher.epochs.accept_step(epoch);
            }
            model.step(reverse);
            self.render_switcher();
            return;
        }

        let scope = scope_override.unwrap_or(self.config.switcher.scope);
        let wm = self.controller.model();
        let focused_mon = wm.focused_monitor();
        let Some(spec) = wm.monitor_spec(focused_mon) else {
            self.switcher.epochs.mark_aborted_step(epoch);
            KeyboardHookGuard::clear_switcher_active_if(epoch);
            return;
        };
        let mut switcher_model = SwitcherModel::build(
            wm,
            scope,
            self.config.switcher.show_minimized,
            self.config.switcher.max_visible_cards,
            |id| {
                let meta = self.windows.get(id)?;
                Some((
                    meta.fingerprint.hwnd,
                    meta.bar_meta.process_name.clone(),
                    meta.bar_meta.title.clone(),
                ))
            },
        );
        if switcher_model.is_empty() {
            self.switcher.epochs.mark_aborted_step(epoch);
            KeyboardHookGuard::clear_switcher_active_if(epoch);
            return;
        }
        let backend = self.controller.backend();
        switcher_model.set_window_sizes(|hwnd| {
            let rect = backend
                .extended_frame_bounds(hwnd)
                .or_else(|| Win32Backend::raw_window_rect(hwnd))?;
            Some((rect.width, rect.height))
        });
        if switcher_model.len() >= 2 {
            switcher_model.step(reverse);
        }
        self.switcher.monitor_work = spec.work_rect;
        self.switcher.dpi = spec.dpi;
        self.switcher.model = Some(switcher_model);
        if from_ipc {
            let ipc_epoch = KeyboardHookGuard::set_switcher_active(Some(SwitcherHold::Free));
            self.switcher.epochs.open_from_ipc(ipc_epoch);
        } else {
            let _ = self.switcher.epochs.accept_step(epoch);
        }
        let _ = take_switcher_clicks();
        self.render_switcher();
    }

    pub(super) fn abort_switcher_sequence(&mut self, epoch: Option<u64>) {
        let Some(epoch) = epoch else {
            return;
        };
        if !self.switcher.is_open() || self.switcher.epochs.active() != Some(epoch) {
            self.switcher.epochs.mark_aborted_step(Some(epoch));
            KeyboardHookGuard::clear_switcher_active_if(Some(epoch));
        }
    }

    pub(super) fn switcher_step_instance(&mut self, reverse: bool) {
        let Some(model) = self.switcher.model.as_mut() else {
            return;
        };
        if model.step_instance(reverse) {
            self.render_switcher();
        }
    }

    pub(super) fn switcher_commit(&mut self, now_ns: u64, epoch: Option<u64>) {
        let target = if epoch.is_none()
            || self.switcher.epochs.active().is_none()
            || epoch == self.switcher.epochs.active()
        {
            self.switcher
                .model
                .as_ref()
                .and_then(SwitcherModel::selected_entry)
                .map(|e| (e.window, e.hwnd, e.is_minimized))
        } else {
            None
        };
        let Some(clear_epoch) = self.switcher.epochs.accept_close(epoch) else {
            KeyboardHookGuard::clear_switcher_active_if(epoch);
            return;
        };
        self.close_switcher_ui(clear_epoch);
        let Some((window, hwnd, is_minimized)) = target else {
            return;
        };
        if is_minimized {
            use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync};
            let _ = unsafe { ShowWindowAsync(HWND(hwnd as *mut _), SW_RESTORE) };
        }
        self.execute_and_animate(ManagerCommand::FocusWindow { window }, now_ns);
    }

    pub(super) fn cancel_switcher(&mut self) {
        self.cancel_switcher_for(self.switcher.epochs.active());
    }

    pub(super) fn cancel_switcher_for(&mut self, epoch: Option<u64>) {
        let Some(clear_epoch) = self.switcher.epochs.accept_close(epoch) else {
            KeyboardHookGuard::clear_switcher_active_if(epoch);
            return;
        };
        self.close_switcher_ui(clear_epoch);
    }

    fn close_switcher_ui(&mut self, clear_epoch: Option<u64>) {
        self.switcher.model = None;
        self.switcher.layout = None;
        self.renderer.hide_switcher();
        self.switcher.layered.hide();
        KeyboardHookGuard::clear_switcher_active_if(clear_epoch);
        let _ = take_switcher_clicks();
    }

    pub(super) fn render_switcher(&mut self) {
        let Some(model) = self.switcher.model.clone() else {
            self.renderer.hide_switcher();
            self.switcher.layered.hide();
            return;
        };
        let _ = self.switcher.icons.poll_ready();
        let icon_rev = self.switcher.icons.revision();
        let want_thumbs = self.config.switcher.show_thumbnails;
        let accent = self.switcher_accent_rgb();
        let dark = !self.config.appearance.windows_light_theme;
        let dpi = self.switcher.dpi;
        let work = self.switcher.monitor_work;

        let dcomp_layout = SwitcherLayout::compute(work, dpi, &model, want_thumbs);
        let used_dcomp = self.renderer.show_switcher(
            &dcomp_layout,
            &model,
            dpi,
            want_thumbs,
            accent,
            dark,
            &mut self.switcher.icons,
        );
        if used_dcomp {
            self.switcher.layered.hide();
            self.switcher.layout = Some(dcomp_layout);
            self.switcher.rendered_icon_revision = icon_rev;
        } else {
            // Native fallback: compact card layout (no DWM live thumbnails).
            let native_layout = SwitcherLayout::compute(work, dpi, &model, false);
            let pixels = paint_switcher_surface(
                &native_layout,
                &model,
                dpi,
                accent,
                dark,
                false,
                false,
                true,
                &mut self.switcher.icons,
            );
            if self.switcher.layered.present(native_layout.panel, &pixels) {
                self.switcher.layout = Some(native_layout);
                self.switcher.rendered_icon_revision = icon_rev;
            } else {
                self.cancel_switcher();
            }
        }
    }

    /// Processes any queued clicks on the visible App Switcher window before keyboard commit
    /// actions run so clicking a card and immediately releasing Alt always selects the clicked
    /// card rather than committing the previous selection.
    pub(super) fn process_switcher_clicks(&mut self, now_ns: u64) -> bool {
        if !self.switcher.is_open() {
            return false;
        }
        let mut handled_click = false;
        for click in take_switcher_clicks() {
            handled_click = true;
            if click.cancel {
                self.cancel_switcher();
                return true;
            }
            let Some(layout) = self.switcher.layout.clone() else {
                continue;
            };
            match layout.hit_test(click.at) {
                SwitcherHit::Card(idx) => {
                    if let Some(m) = self.switcher.model.as_mut() {
                        m.select_group(idx);
                    }
                    self.switcher_commit(now_ns, self.switcher.epochs.active());
                    return true;
                }
                SwitcherHit::Instance(idx) => {
                    if let Some(m) = self.switcher.model.as_mut() {
                        m.select_instance(idx);
                    }
                    self.switcher_commit(now_ns, self.switcher.epochs.active());
                    return true;
                }
                SwitcherHit::Outside => {
                    self.cancel_switcher();
                    return true;
                }
                SwitcherHit::PanelBackground => {}
            }
        }
        handled_click
    }

    pub(super) fn run_switcher(&mut self, now_ns: u64) {
        if !self.switcher.is_open() {
            return;
        }
        if self.controller.model().is_paused() {
            self.cancel_switcher();
            return;
        }
        let changed =
            self.switcher.model.as_mut().is_some_and(|m| {
                m.retain_windows(|id| self.controller.model().window(id).is_some())
            });
        let _ = self.switcher.icons.poll_ready();
        let icons_updated = self.switcher.icons.revision() != self.switcher.rendered_icon_revision;
        if self
            .switcher
            .model
            .as_ref()
            .is_none_or(SwitcherModel::is_empty)
        {
            self.cancel_switcher();
            return;
        }
        if changed || icons_updated {
            self.render_switcher();
        }
        let handled_click = self.process_switcher_clicks(now_ns);
        if !handled_click
            && self.switcher.is_open()
            && mouse_pressed()
            && let Some(pt) = cursor_position()
            && self
                .switcher
                .layout
                .as_ref()
                .is_some_and(|l| !l.panel.contains(pt))
        {
            self.cancel_switcher();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SwitcherEpochState;

    #[test]
    fn epoch_state_rejects_older_steps_over_newer_ipc_and_closed_click_epochs() {
        // 1. Delayed keyboard Step(E) after IPC opened E+1 must NOT downgrade epoch E+1.
        let mut state = SwitcherEpochState::default();
        state.open_from_ipc(Some(5));
        assert!(!state.can_accept_step(Some(4)));
        assert!(!state.accept_step(Some(4)));
        assert_eq!(state.active(), Some(5));
        assert_eq!(state.accept_close(Some(5)), Some(Some(5)));
        assert_eq!(state.active(), None);

        // 2. Click closes open epoch 6; delayed Step(6) must be rejected and NOT reopen.
        assert!(state.accept_step(Some(6)));
        assert_eq!(state.active(), Some(6));
        assert_eq!(state.accept_close(Some(6)), Some(Some(6)));
        assert!(!state.can_accept_step(Some(6)));
        assert!(!state.accept_step(Some(6)));
        assert_eq!(state.active(), None);

        // 3. Valid fast tap for new epoch 7 (Step(7) + Commit(7)) still opens and commits cleanly.
        assert!(state.accept_step(Some(7)));
        assert_eq!(state.active(), Some(7));
        assert_eq!(state.accept_close(Some(7)), Some(Some(7)));
        assert_eq!(state.active(), None);

        // 4. Stale Commit(7) cannot close newer open epoch 8.
        assert!(state.accept_step(Some(8)));
        assert_eq!(state.accept_close(Some(7)), None);
        assert_eq!(state.active(), Some(8));
    }
}

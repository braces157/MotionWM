//! Tries again when a window did not appear or disappear with its workspace.
//!
//! The model has moved on by then, and later commands only touch windows whose place
//! changes. Without this, such a window would stay on every workspace, or on none.

use std::collections::HashMap;

use super::Controller;
use crate::layout::{TilePlacement, WindowId};
use crate::model::{HandleFingerprint, WindowMode};
use crate::win32::{PlatformBackend, PlatformError};

/// The wait doubles every time. After about ten seconds, it stays at five.
const FIRST_RETRY_MS: u64 = 40;
const QUICK_TRIES: u32 = 7;

struct Retry {
    fp: HandleFingerprint,
    tries: u32,
    due_ms: u64,
    reveal: bool,
}

#[derive(Default)]
pub(super) struct Misplaced(HashMap<WindowId, Retry>);

impl Misplaced {
    /// Whether a window is likely to answer soon. Some never do, such as those of an
    /// administrator, and are only looked at now and then.
    pub fn is_urgent(&self) -> bool {
        self.0.values().any(|retry| retry.tries < QUICK_TRIES)
    }

    pub fn has_urgent_reveal(&self) -> bool {
        self.0
            .values()
            .any(|retry| retry.reveal && retry.tries < QUICK_TRIES)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn remove(&mut self, window: WindowId) {
        self.0.remove(&window);
    }

    pub fn note(&mut self, window: WindowId, fp: HandleFingerprint, now_ms: u64) {
        let due_ms = now_ms.saturating_add(FIRST_RETRY_MS);
        self.0.insert(
            window,
            Retry {
                fp,
                tries: 0,
                due_ms,
                reveal: false,
            },
        );
    }

    pub fn note_reveal(&mut self, window: WindowId, fp: HandleFingerprint, now_ms: u64) {
        let due_ms = now_ms.saturating_add(FIRST_RETRY_MS);
        self.0.insert(
            window,
            Retry {
                fp,
                tries: 0,
                due_ms,
                reveal: true,
            },
        );
    }

    fn due(&self, now_ms: u64) -> Vec<(WindowId, HandleFingerprint)> {
        self.0
            .iter()
            .filter(|(_, retry)| now_ms >= retry.due_ms)
            .map(|(&id, retry)| (id, retry.fp))
            .collect()
    }

    fn due_reveals(&self, now_ms: u64) -> Vec<(WindowId, HandleFingerprint)> {
        self.0
            .iter()
            .filter(|(_, retry)| retry.reveal && now_ms >= retry.due_ms)
            .map(|(&id, retry)| (id, retry.fp))
            .collect()
    }

    fn again(&mut self, window: WindowId, now_ms: u64) {
        if let Some(retry) = self.0.get_mut(&window) {
            retry.tries = (retry.tries + 1).min(QUICK_TRIES);
            retry.due_ms = now_ms.saturating_add(FIRST_RETRY_MS << retry.tries);
        }
    }
}

impl<B: PlatformBackend> Controller<B> {
    /// Looks after all windows of hidden workspaces. A new Explorer can show windows that
    /// the last one has hidden for the manager.
    pub fn check_hidden(&mut self, now_ms: u64) {
        let mut visible = Vec::new();
        self.model.collect_visible_placements(&mut visible);
        for managed in self.model.all_windows() {
            if let Some(fp) = managed.handle
                && (if matches!(managed.mode, WindowMode::Minimized { .. }) {
                    self.should_hide_minimized(managed.id)
                } else {
                    !visible.iter().any(|p| p.window == managed.id)
                })
            {
                self.misplaced.note(managed.id, fp, now_ms);
            }
        }
    }

    pub(super) fn poll_misplaced(&mut self, now_ms: u64) {
        let due = self.misplaced.due(now_ms);
        if due.is_empty() {
            return;
        }
        let mut visible = Vec::new();
        self.model.collect_visible_placements(&mut visible);
        for (window, fp) in due {
            if self.put_right(window, fp, &visible) {
                self.misplaced.remove(window);
            } else {
                self.misplaced.again(window, now_ms);
            }
        }
    }

    pub(super) fn poll_misplaced_reveals(&mut self, now_ms: u64) {
        let due = self.misplaced.due_reveals(now_ms);
        if due.is_empty() {
            return;
        }
        for (window, fp) in due {
            let done = if !self.backend.is_window_valid(fp) {
                self.recovery.record_visible(fp);
                true
            } else {
                self.show_again(window, fp)
            };
            if done {
                self.misplaced.remove(window);
            } else {
                self.misplaced.again(window, now_ms);
            }
        }
    }

    /// Returns true once there is nothing left to do.
    fn put_right(
        &mut self,
        window: WindowId,
        fp: HandleFingerprint,
        visible: &[TilePlacement],
    ) -> bool {
        if !self.backend.is_window_valid(fp) {
            self.recovery.record_visible(fp);
            return true;
        }
        // The user finds a minimized window in the taskbar. One that is no longer managed
        // belongs to nobody else.
        let hides = self.model.window(window).is_some_and(|w| {
            if matches!(w.mode, WindowMode::Minimized { .. }) {
                self.should_hide_minimized(window)
            } else {
                !visible.iter().any(|p| p.window == window)
            }
        });
        if hides {
            self.hide_again(window, fp)
        } else if self.late.contains(window) {
            // A motion stands in for it, and shows it at its end.
            true
        } else {
            self.show_again(window, fp)
        }
    }

    fn show_again(&mut self, window: WindowId, fp: HandleFingerprint) -> bool {
        if !self.recovery.contains(fp) {
            return true;
        }
        if self.backend.set_cloaked(fp, false).is_err() {
            return false;
        }
        self.recovery.record_visible(fp);
        // It could not take the focus while it was hidden.
        if !self.model.is_paused()
            && self.model.focused_window() == Some(window)
            && self.backend.foreground_hwnd() != Some(fp.hwnd)
        {
            let _ = self.backend.focus_window(fp);
        }
        true
    }

    fn hide_again(&mut self, window: WindowId, fp: HandleFingerprint) -> bool {
        if self.hidden_by_app(fp) {
            return true;
        }
        let Ok(added) = self.recovery.record_hidden_batch(std::iter::once(fp)) else {
            return false;
        };
        match self
            .backend
            .set_hidden_with_mode(fp, self.hide_mode_for(window))
        {
            Ok(()) => true,
            // It can still disappear later, so the journal has to know it.
            Err(PlatformError::NoAnswer(_)) => false,
            Err(_) => {
                self.recovery.record_visible_batch(&added);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::ManagerCommand;
    use crate::layout::{MonitorSpec, Rect};
    use crate::model::WorkspaceModel;
    use crate::recovery::RecoveryJournal;
    use crate::win32::HideMode;

    #[derive(Default)]
    struct MockVisibilityBackend {
        fail_reveal: bool,
        fail_hide: bool,
        fg: Option<isize>,
        reveal_calls: Vec<HandleFingerprint>,
        hide_calls: Vec<HandleFingerprint>,
        focus_calls: Vec<HandleFingerprint>,
    }

    impl PlatformBackend for MockVisibilityBackend {
        fn is_window_valid(&self, _fp: HandleFingerprint) -> bool {
            true
        }

        fn is_window_minimized(&self, _hwnd: isize) -> bool {
            false
        }

        fn is_window_maximized(&self, _hwnd: isize) -> bool {
            false
        }

        fn extended_frame_bounds(&self, _hwnd: isize) -> Option<Rect> {
            None
        }

        fn set_bounds(&mut self, _fp: HandleFingerprint, _r: Rect) -> Result<(), PlatformError> {
            Ok(())
        }

        fn set_cloaked(
            &mut self,
            fp: HandleFingerprint,
            cloaked: bool,
        ) -> Result<(), PlatformError> {
            if cloaked {
                self.hide_calls.push(fp);
                if self.fail_hide {
                    return Err(PlatformError::NoAnswer(fp.hwnd));
                }
            } else {
                self.reveal_calls.push(fp);
                if self.fail_reveal {
                    return Err(PlatformError::NoAnswer(fp.hwnd));
                }
            }
            Ok(())
        }

        fn set_hidden_with_mode(
            &mut self,
            fp: HandleFingerprint,
            _mode: HideMode,
        ) -> Result<(), PlatformError> {
            self.set_cloaked(fp, true)
        }

        fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
            self.focus_calls.push(fp);
            Ok(())
        }

        fn foreground_hwnd(&self) -> Option<isize> {
            self.fg
        }
    }

    fn single_monitor_model() -> WorkspaceModel {
        let area = Rect::new(0, 0, 1200, 800);
        WorkspaceModel::new(
            vec![MonitorSpec {
                id: "primary".into(),
                monitor_rect: area,
                work_rect: area,
                dpi: 96,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 8,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap()
    }

    #[test]
    fn paused_settle_retries_only_reveals_without_stealing_focus_and_skips_hides() {
        let fp_term = HandleFingerprint { hwnd: 101, pid: 1 };
        let fp_child = HandleFingerprint { hwnd: 102, pid: 2 };
        let fp_other = HandleFingerprint { hwnd: 103, pid: 3 };
        let fp_focused = HandleFingerprint { hwnd: 104, pid: 4 };

        let mut ctrl = Controller::new(
            single_monitor_model(),
            MockVisibilityBackend::default(),
            RecoveryJournal::in_memory(),
        );

        for (id, fp) in [(WindowId(1), fp_term), (WindowId(3), fp_other)] {
            ctrl.execute_command(
                ManagerCommand::OpenWindow {
                    window: id,
                    handle: Some(fp),
                    monitor: Some(0),
                    workspace: Some(1),
                    floating: None,
                },
                10_000_000,
            )
            .unwrap();
        }
        ctrl.execute_command(
            ManagerCommand::OpenSwallowing {
                terminal: WindowId(1),
                window: WindowId(2),
                handle: fp_child,
            },
            20_000_000,
        )
        .unwrap();
        assert!(ctrl.recovery().contains(fp_term));

        // Switch away from workspace 1 while hide fails with NoAnswer so hide retries are queued.
        ctrl.backend_mut().fail_hide = true;
        ctrl.execute_command(
            ManagerCommand::SwitchWorkspace {
                monitor: Some(0),
                workspace: 2,
            },
            100_000_000,
        )
        .unwrap();
        ctrl.backend_mut().fail_hide = false;
        assert!(ctrl.recovery().contains(fp_child));
        assert!(ctrl.recovery().contains(fp_other));

        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: WindowId(4),
                handle: Some(fp_focused),
                monitor: Some(0),
                workspace: Some(2),
                floating: None,
            },
            150_000_000,
        )
        .unwrap();
        assert_eq!(ctrl.model().focused_window(), Some(WindowId(4)));

        // Enter pause while reveals return NoAnswer: unswallowed inactive terminal gets reveal retry.
        ctrl.backend_mut().fail_reveal = true;
        ctrl.execute_command(ManagerCommand::TogglePause, 200_000_000)
            .unwrap();
        assert!(ctrl.model().is_paused());
        assert!(ctrl.recovery().contains(fp_term));

        // Also queue a reveal retry for the focused window while paused to confirm focus is untouched.
        ctrl.recovery
            .record_hidden_batch(std::iter::once(fp_focused))
            .unwrap();
        ctrl.release(WindowId(4), fp_focused, 200);
        assert!(ctrl.has_pending_settle());

        ctrl.backend_mut().fail_reveal = false;
        ctrl.backend_mut().fg = Some(999);
        ctrl.backend_mut().reveal_calls.clear();
        ctrl.backend_mut().hide_calls.clear();
        ctrl.backend_mut().focus_calls.clear();

        // Not due yet.
        ctrl.poll_settle_checks(200 + FIRST_RETRY_MS - 1);
        assert!(ctrl.backend().reveal_calls.is_empty());
        assert!(ctrl.backend().hide_calls.is_empty());
        assert!(ctrl.backend().focus_calls.is_empty());

        // Due: reveals both inactive unswallowed terminal and focused window, skips hides and focus.
        ctrl.poll_settle_checks(200 + FIRST_RETRY_MS);
        assert_eq!(ctrl.backend().reveal_calls.len(), 2);
        assert!(ctrl.backend().reveal_calls.contains(&fp_term));
        assert!(ctrl.backend().reveal_calls.contains(&fp_focused));
        assert!(!ctrl.recovery().contains(fp_term));
        assert!(!ctrl.recovery().contains(fp_focused));
        assert!(ctrl.backend().hide_calls.is_empty());
        assert!(ctrl.backend().focus_calls.is_empty());
        assert!(ctrl.recovery().contains(fp_child));
        assert!(ctrl.recovery().contains(fp_other));
        assert!(!ctrl.has_pending_settle());
    }
}

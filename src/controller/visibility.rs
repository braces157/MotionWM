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
}

#[derive(Default)]
pub(super) struct Misplaced(HashMap<WindowId, Retry>);

impl Misplaced {
    /// Whether a window is likely to answer soon. Some never do, such as those of an
    /// administrator, and are only looked at now and then.
    pub fn is_urgent(&self) -> bool {
        self.0.values().any(|retry| retry.tries < QUICK_TRIES)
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
        if self.model.focused_window() == Some(window)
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

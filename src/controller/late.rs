//! Windows that a motion stands in for until it is nearly over.
//!
//! A window that shows up costs Windows a refresh when the graphics card is busy, for
//! example while the screen is recorded. The first four refreshes of a motion cover half of
//! its way, so three windows that show up at its start make it stand still and then jump.
//! The overlay has live pictures of hidden windows too, so the real ones can wait until the
//! tiles are almost at rest. They get the keyboard at once. One that the next command hides
//! again never shows up, and its app has nothing to do.

use super::Controller;
use crate::layout::{Rect, WindowId};
use crate::model::{HandleFingerprint, WindowMode};
use crate::win32::{PlatformBackend, PlatformError};

/// A window shows up this long before its motion ends. Its tile has less than a hundredth
/// of the way left by then, and Windows has drawn it before the overlay leaves.
const BEFORE_END_MS: u64 = 40;

struct LateWindow {
    window: WindowId,
    fp: HandleFingerprint,
    /// The motion that stands in for it.
    generation: u64,
}

#[derive(Default)]
pub(super) struct LateWindows(Vec<LateWindow>);

impl LateWindows {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn contains(&self, window: WindowId) -> bool {
        self.0.iter().any(|late| late.window == window)
    }

    pub fn windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.0.iter().map(|late| late.window)
    }

    /// Another motion stands in for a window from now on.
    pub fn renew(&mut self, window: WindowId, generation: u64) {
        for late in self.0.iter_mut().filter(|late| late.window == window) {
            late.generation = generation;
        }
    }

    pub fn add(&mut self, window: WindowId, fp: HandleFingerprint, generation: u64) {
        self.forget(|id| id == window);
        self.0.push(LateWindow {
            window,
            fp,
            generation,
        });
    }

    /// Leaves windows hidden.
    pub fn forget(&mut self, gone: impl Fn(WindowId) -> bool) {
        self.0.retain(|late| !gone(late.window));
    }
}

impl<B: PlatformBackend> Controller<B> {
    /// Whether the overlay can stand in for a hidden window that belongs at `place`. One
    /// that still has to paint another size needs the time of the motion for that, and the
    /// one that the user drags is wherever the mouse is.
    pub(super) fn can_wait(
        &self,
        window: WindowId,
        fp: HandleFingerprint,
        place: Rect,
        generation: u64,
    ) -> bool {
        let timeline = self.timeline();
        timeline.generation() == generation
            && timeline.stands_in_for(window)
            && self.model.dragging_window() != Some(window)
            && self.backend.owns_shell_cloak(fp)
            && !self.hidden_by_app(fp)
            && self
                .backend
                .extended_frame_bounds(fp.hwnd)
                .is_some_and(|frame| frame.has_size_of(place))
            && self
                .model
                .window(window)
                .is_some_and(|w| !matches!(w.mode, WindowMode::NativeFullscreen { .. }))
    }

    /// Shows the windows whose motion is nearly over or gone. Call it before the overlay
    /// presents a frame, because that can be its last one.
    pub fn show_late_windows(&mut self, now_ns: u64) {
        let now_ms = now_ns / 1_000_000;
        let mut due = Vec::new();
        for late in &self.late.0 {
            let mut motions = self.previews.iter().map(|p| &p.timeline);
            let end = motions
                .find(|t| t.generation() == late.generation && t.stands_in_for(late.window))
                .and_then(|t| t.scheduled_end_ms());
            if end.is_none_or(|end| now_ms.saturating_add(BEFORE_END_MS) >= end) {
                due.push(late.window);
            }
        }
        if !due.is_empty() {
            self.show_now(|id| due.contains(&id), now_ms);
        }
    }

    /// Immediately reveals a single late window if the overlay is still standing in for it.
    pub fn reveal_late_window(&mut self, window: WindowId, now_ms: u64) {
        if self.late.contains(window) {
            self.show_now(|id| id == window, now_ms);
        }
    }

    /// Shows late windows without waiting for the end of their motion.
    pub(super) fn show_now(&mut self, wanted: impl Fn(WindowId) -> bool, now_ms: u64) {
        let late: Vec<_> = self.late.0.extract_if(.., |l| wanted(l.window)).collect();
        let mut shown = Vec::with_capacity(late.len());
        for LateWindow { window, fp, .. } in late {
            match self.backend.set_cloaked(fp, false) {
                Ok(()) => shown.push(fp),
                Err(_) => self.misplaced.note(window, fp, now_ms),
            }
            // Clicks went through it until now, so the desktop can have the keyboard.
            if self.model.focused_window() == Some(window) && self.backend.is_keyboard_lost() {
                self.stay_below_overlay(fp);
                let _ = self.backend.focus_window(fp);
            }
        }
        if !shown.is_empty() {
            self.recovery.record_visible_batch(&shown);
        }
    }

    /// Windows raises a window that gets the keyboard. If that one is always on top, it would
    /// lie above the overlay, at its place, while the overlay shows it on its way there.
    fn stay_below_overlay(&mut self, fp: HandleFingerprint) {
        if self.has_active_previews() {
            self.backend.step_down(fp);
        }
    }

    /// Gives a window the keyboard, also while the overlay still stands in for it.
    pub(crate) fn request_focus(
        &mut self,
        window: WindowId,
        now_ms: u64,
    ) -> Result<(), PlatformError> {
        let Some(fp) = self.model.window(window).and_then(|w| w.handle) else {
            return Ok(());
        };
        self.stay_below_overlay(fp);
        if self.late.contains(window) {
            if self.backend.focus_hidden(fp).is_ok() {
                return Ok(());
            }
            self.show_now(|id| id == window, now_ms);
        }
        self.backend.focus_window(fp)
    }
}

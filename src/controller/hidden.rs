//! Gives windows on a hidden workspace their new size before the user comes back.
//!
//! When an app moves to another workspace, the windows it leaves behind take over its
//! space. Resizing them on return would show their old layout first. Chromium keeps
//! painting a cloaked window, but only while no other window covers it, so each of these
//! windows goes to the top of the window order while it is hidden, paints its new size
//! there, and then goes back to where it was. Clicks pass through a cloaked
//! window, and it covers nothing.
//!
//! Alt + Tab lists windows in their order, so they go back at once when it opens. Their
//! previews are on screen from then on, and Chromium can be told to paint those.

use std::collections::HashMap;

use super::Controller;
use crate::layout::{Rect, TilePlacement, Visibility, WindowId};
use crate::model::{HandleFingerprint, ModelTransition, WindowMode};
use crate::win32::{PlatformBackend, RaisedWindow};

/// The motion on screen has landed by then, and the app the user looks at had the
/// processor to itself. A quick move back finds the old size untouched.
const RESIZE_AFTER_MOTION_MS: u64 = 50;

/// How long a hidden window stays on top to paint. Heavy Electron apps need 300 ms.
const PAINT_MS: u64 = 900;

struct HiddenTile {
    window: WindowId,
    fp: HandleFingerprint,
    /// Where it goes back to. `None` once it is there.
    raised: Option<RaisedWindow>,
    /// An earlier request for another size may still reach it, so its size proves nothing.
    unsettled: bool,
}

/// The windows one command hid, from the top of the window order to the bottom.
struct HiddenBatch {
    tiles: Vec<HiddenTile>,
    resized: bool,
    /// The windows are back in their old order and paint for their previews.
    previewed: bool,
    due_ms: u64,
    /// Another window that comes to the front covers them again.
    foreground: Option<isize>,
    /// Alt was already down, so it belongs to the command.
    alt_held: bool,
}

/// What [`Controller::poll_hidden_tiles`] did.
#[derive(Default)]
pub struct HiddenProgress {
    /// Windows that just got a new size and can paint it.
    pub resized: Vec<WindowId>,
    /// Windows that lost that chance before they were done.
    pub unpainted: Vec<WindowId>,
}

#[derive(Default)]
pub(super) struct HiddenWork {
    batches: Vec<HiddenBatch>,
    /// The size each window was last asked for while hidden. One that refuses it is
    /// not asked again until the user has seen it.
    asked: HashMap<WindowId, Rect>,
    /// Sizes on their way to windows that the current command shows.
    superseded: HashMap<WindowId, Rect>,
    /// Windows the current command hides before their last resize has been checked.
    pub(super) unsettled: Vec<WindowId>,
    /// Chromium windows paint although others cover them.
    covered_awake: bool,
}

impl HiddenWork {
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// Whether an earlier request for another size could still reach the window.
    pub fn overrides(&self, window: WindowId, rect: Rect) -> bool {
        self.superseded.get(&window).is_some_and(|&r| r != rect)
    }

    /// Takes windows out in the order they were stacked in. Siblings can lie below the
    /// same window, so the order of the layout would swap them.
    fn take(&mut self, wanted: impl Fn(WindowId) -> bool) -> Vec<HiddenTile> {
        let mut taken = Vec::new();
        for batch in &mut self.batches {
            taken.extend(batch.tiles.extract_if(.., |t| wanted(t.window)));
        }
        self.batches.retain(|b| !b.tiles.is_empty());
        taken
    }
}

impl<B: PlatformBackend> Controller<B> {
    /// Stops working on every window that `transition` shows. Each one goes back to its
    /// place in the window order first, or it would cover a floating window.
    pub(super) fn show_hidden_tiles(&mut self, transition: &ModelTransition) {
        self.hidden_work.superseded.clear();
        self.hidden_work.unsettled.clear();
        for tile in &transition.after {
            if let Some(rect) = self.hidden_work.asked.remove(&tile.window) {
                self.hidden_work.superseded.insert(tile.window, rect);
            }
        }
        let shows = |id| transition.after.iter().any(|p| p.window == id);
        let mut shown = self.hidden_work.take(shows);
        self.lower_tiles(&mut shown);
    }

    /// Forgets a window that closes, or that the user minimizes.
    pub(super) fn retire_hidden_tile(&mut self, window: WindowId) {
        self.hidden_work.asked.remove(&window);
        let mut tiles = self.hidden_work.take(|id| id == window);
        self.lower_tiles(&mut tiles);
    }

    pub(super) fn drop_hidden_work(&mut self) {
        self.wake_covered(false);
        let work = std::mem::take(&mut self.hidden_work);
        for mut batch in work.batches {
            self.lower_tiles(&mut batch.tiles);
        }
    }

    fn wake_covered(&mut self, on: bool) {
        if self.hidden_work.covered_awake != on {
            self.hidden_work.covered_awake = on;
            self.backend.wake_covered(on);
        }
    }

    fn lower_tiles(&mut self, tiles: &mut [HiddenTile]) {
        let raised: Vec<_> = tiles
            .iter_mut()
            .filter_map(|t| t.raised.take())
            .filter(|r| self.stays_hidden(r.fp))
            .collect();
        if !raised.is_empty() {
            self.backend.lower_hidden(&raised);
        }
    }

    /// Queues the hidden tiles that have another size than their workspace gives them.
    /// Only a command that hides a window makes Chromium look at the window order again.
    pub(super) fn queue_hidden_tiles(
        &mut self,
        transition: &ModelTransition,
        now_ms: u64,
        motion_ms: u64,
    ) {
        let hides = transition
            .visibility_changes
            .iter()
            .any(|c| c.after == Visibility::Hidden);
        let focused = transition.focused_window_after;
        let fullscreen = focused
            .and_then(|id| self.model.window(id))
            .is_some_and(|w| matches!(w.mode, WindowMode::NativeFullscreen { .. }));
        if !hides || fullscreen || self.model.is_paused() {
            return;
        }
        let mut stale = Vec::new();
        let mut placements = Vec::new();
        for monitor in 0..self.model.monitor_count() {
            for workspace in 1..=self.model.open_workspace_count(monitor) as u8 {
                if self.model.active_workspace(monitor) == Some(workspace) {
                    continue;
                }
                self.model
                    .collect_workspace_placements(monitor, workspace, &mut placements);
                stale.extend(placements.iter().filter_map(|p| self.stale_tile(p)));
            }
        }
        if stale.is_empty() {
            return;
        }
        // A window that is still on top from an earlier command must not remember that.
        let mut again = self
            .hidden_work
            .take(|id| stale.iter().any(|&(window, _)| window == id));
        let known: Vec<_> = again.iter().filter_map(|t| t.raised.clone()).collect();
        let unsettled: Vec<_> = again.iter().filter(|t| t.unsettled).map(|t| t.fp).collect();
        self.lower_tiles(&mut again);
        let handles: Vec<_> = stale.iter().map(|&(_, fp)| fp).collect();
        let mut tiles = Vec::new();
        for mut raised in self.backend.raise_hidden(&handles) {
            if let Some(earlier) = known.iter().find(|k| k.fp == raised.fp) {
                raised.above.clone_from(&earlier.above);
            }
            if let Some(&(window, _)) = stale.iter().find(|&&(_, fp)| fp == raised.fp) {
                tiles.push(HiddenTile {
                    window,
                    fp: raised.fp,
                    unsettled: self.hidden_work.unsettled.contains(&window)
                        || unsettled.contains(&raised.fp),
                    raised: Some(raised),
                });
            }
        }
        if tiles.is_empty() {
            return;
        }
        self.hidden_work.batches.push(HiddenBatch {
            tiles,
            resized: false,
            previewed: false,
            due_ms: now_ms.saturating_add(motion_ms + RESIZE_AFTER_MOTION_MS),
            foreground: self.backend.foreground_hwnd(),
            alt_held: self.backend.holds_alt(),
        });
    }

    fn stale_tile(&self, placement: &TilePlacement) -> Option<(WindowId, HandleFingerprint)> {
        let window = placement.window;
        let managed = self.model.window(window)?;
        let fp = managed.handle?;
        let area = self.model.monitor_spec(placement.monitor)?.work_rect;
        let frame = self.backend.extended_frame_bounds(fp.hwnd)?;
        let stale = managed.mode == WindowMode::Tiling
            && self.model.dragging_window() != Some(window)
            && self.hidden_work.asked.get(&window) != Some(&placement.rect)
            && (!Self::bounds_match(placement.rect, frame)
                || self.hidden_work.unsettled.contains(&window))
            // Another display can have another scale. That change needs its own checks.
            && frame.overlaps(area)
            && self.stays_hidden(fp)
            && !self.backend.is_window_minimized(fp.hwnd)
            && !self.backend.is_window_maximized(fp.hwnd);
        stale.then_some((window, fp))
    }

    /// The place its hidden workspace gives a window now. The layout can have changed
    /// since the window was queued.
    fn hidden_place(&self, tile: &HiddenTile) -> Option<Rect> {
        let managed = self.model.window(tile.window)?;
        let hidden = managed.handle == Some(tile.fp)
            && managed.mode == WindowMode::Tiling
            && self.model.active_workspace(managed.monitor) != Some(managed.workspace)
            && self.stays_hidden(tile.fp);
        if !hidden {
            return None;
        }
        let mut placements = Vec::new();
        self.model.collect_workspace_placements(
            managed.monitor,
            managed.workspace,
            &mut placements,
        );
        let place = placements.iter().find(|p| p.window == tile.window)?;
        Some(place.rect)
    }

    /// Windows can show a window before the manager knows about it, for example Alt + Tab.
    fn stays_hidden(&self, fp: HandleFingerprint) -> bool {
        self.backend.is_window_valid(fp)
            && self.recovery.contains(fp)
            && self.backend.owns_shell_cloak(fp)
            && !self.backend.is_uncloaked(fp.hwnd)
    }

    /// Continues with the queued windows, and keeps all previews up to date while the
    /// user looks at them.
    pub fn poll_hidden_tiles(&mut self, now_ms: u64) -> HiddenProgress {
        let previews_open = self.backend.previews_open();
        let progress = if self.hidden_work.is_empty() {
            HiddenProgress::default()
        } else {
            self.continue_hidden_work(now_ms, previews_open)
        };
        let previewed = self.hidden_work.batches.iter().any(|b| b.previewed);
        self.wake_covered(previews_open || previewed);
        progress
    }

    fn continue_hidden_work(&mut self, now_ms: u64, previews_open: bool) -> HiddenProgress {
        let mut progress = HiddenProgress::default();
        let alt = self.backend.holds_alt();
        let foreground = self.backend.foreground_hwnd();
        let mut batches = std::mem::take(&mut self.hidden_work.batches);
        batches.retain_mut(|batch| {
            // The switcher opens a moment after Alt and must find the old order and the
            // new sizes.
            let opens = !batch.previewed && (previews_open || (alt && !batch.alt_held));
            batch.alt_held &= alt;
            if opens {
                batch.previewed = true;
                self.lower_tiles(&mut batch.tiles);
                if !batch.resized && !self.model.is_paused() {
                    self.resize_hidden(batch);
                }
                batch.due_ms = now_ms.saturating_add(PAINT_MS);
                // An app that ignores the call paints once the user comes back.
                progress
                    .unpainted
                    .extend(batch.tiles.iter().map(|t| t.window));
                return true;
            }
            if !batch.previewed && foreground != batch.foreground {
                batch.foreground = foreground;
                let handles: Vec<_> = batch.tiles.iter().map(|t| t.fp).collect();
                let raised = self.backend.raise_hidden(&handles);
                if batch.resized {
                    // Whatever they have painted so far, they get the whole time again.
                    batch.due_ms = now_ms.saturating_add(PAINT_MS);
                    let again = |t: &&HiddenTile| raised.iter().any(|r| r.fp == t.fp);
                    let tiles = batch.tiles.iter().filter(again);
                    progress.resized.extend(tiles.map(|t| t.window));
                }
            }
            if now_ms < batch.due_ms {
                return true;
            }
            if !batch.resized && !self.model.is_paused() {
                progress.resized.extend(self.resize_hidden(batch));
                batch.due_ms = now_ms.saturating_add(PAINT_MS);
                return true;
            }
            self.lower_tiles(&mut batch.tiles);
            false
        });
        self.hidden_work.batches = batches;
        progress
    }

    /// Returns the windows that got their new size.
    fn resize_hidden(&mut self, batch: &mut HiddenBatch) -> Vec<WindowId> {
        let mut resized = Vec::new();
        for tile in &mut batch.tiles {
            let Some(rect) = self.hidden_place(tile) else {
                continue;
            };
            let fits =
                !tile.unsettled && self.backend.extended_frame_bounds(tile.fp.hwnd) == Some(rect);
            // If Windows declines, the next command that hides something tries again.
            if fits || self.backend.set_bounds(tile.fp, rect).is_ok() {
                tile.unsettled = false;
                self.hidden_work.asked.insert(tile.window, rect);
                resized.push(tile.window);
            }
        }
        batch.resized = true;
        resized
    }
}

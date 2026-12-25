//! The overlay gets ready before a new window shows up.
//!
//! Windows shows a new window at the place where its app has put it, for a frame or two,
//! until its tile covers it. So the overlay comes first. It shows the resting windows as
//! they are, and the new one opens behind it.

use super::stage::live_thumbnail;
use super::*;

/// How long an overlay that nobody needed keeps its tiles.
const KEEP_NS: u64 = 10_000_000_000;
/// Windows shows a new window after about 50 ms, and has zoomed it in 245 ms later.
const ZOOM_NS: u64 = 320_000_000;

/// The state of an overlay that waits for a new window.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) enum StandBy {
    /// Its tiles are ready, and it is hidden.
    Ready { focused: Option<WindowId> },
    /// It lies above the windows, at the latest until then.
    Shown { until_ns: u64 },
}

/// A window that has not shown up yet.
#[derive(Copy, Clone)]
pub(super) struct Made {
    at_ns: u64,
    zooms: bool,
}

impl MonitorStage {
    pub(super) fn stands_by(&self) -> bool {
        matches!(self.stand_by, Some(StandBy::Shown { .. }))
    }
}

impl HybridCompositor {
    /// Whether tiles are on screen that do not look like their windows.
    pub(super) fn is_busy(&self) -> bool {
        self.stages.iter().any(|s| s.visible && !s.stands_by())
    }

    /// Builds the tiles of windows that rest on a display. The overlay stays hidden until
    /// [`Self::raise_stand_by`]. Returns false if it cannot look like the display does now.
    pub fn stand_by(
        &mut self,
        area: Rect,
        windows: &[(WindowId, isize, Rect)],
        focused: Option<WindowId>,
        now_ns: u64,
    ) -> bool {
        let mut stages = self.stages.iter_mut();
        let Some(stage) = stages.find(|s| s.area == area && !s.visible) else {
            return false;
        };
        stage.renew_wallpaper(&self.dev);
        // Without a wallpaper, the overlay would not hide anything between the tiles.
        if stage.wallpaper.is_none() {
            return false;
        }
        stage.clear_tiles();
        let backend = Win32Backend::new();
        let mut built = true;
        for &(window, hwnd, rect) in windows {
            let seen = backend.extended_frame_bounds(hwnd);
            let rests = seen == Some(rect) && backend.is_uncloaked(hwnd);
            let (true, Some(pid)) = (rests, Win32Backend::current_pid(hwnd)) else {
                built = false;
                break;
            };
            let node = match stage.nodes.entry(window) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    match WindowNode::new(window, &self.dev.gpu, &self.dev.dcomp) {
                        Ok(node) => entry.insert(node),
                        Err(_) => {
                            built = false;
                            break;
                        }
                    }
                }
            };
            let look = super::prepare::frame_look(
                &mut self.edge_fills,
                &self.config,
                (stage.scale, stage.area),
                (window, Some(hwnd), [rect; 2]),
                focused == Some(window),
            );
            let opacity = f32::from(Win32Backend::opacity(hwnd)) / 255.0;
            node.hwnd = hwnd;
            node.pid = pid;
            node.shape = TileTransitionShape::ConstantSize;
            node.local_path = None;
            node.see_through = (opacity, opacity);
            node.was_uncloaked = true;
            node.source_dpi = stage.scale.dpi_x;
            node.end_pose = Pose::opaque(rect);
            let dest = HWND(stage.surface.raw_handle() as *mut _);
            let live = live_thumbnail(&self.dev, dest, node);
            built = live.is_some()
                && node
                    .set_frame(&self.dev.gpu, &self.dev.dcomp, &mut self.frame_skins, look)
                    .is_ok()
                && node
                    .configure_layers(
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        AuthoritativeContent::LiveWindow,
                        None,
                        (rect.width, rect.height),
                        stage.scale.dpi_x,
                        stage.scale.dpi_x,
                        false,
                        live,
                        None,
                        None,
                        stage.area,
                        Pose::opaque(rect),
                        Pose::opaque(rect),
                        rect,
                    )
                    .is_ok()
                && unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) }.is_ok();
            if !built {
                break;
            }
            node.attached_to_scene = true;
        }
        if built {
            stage.finish_attachment(&self.dev, focused, now_ns);
            stage.stand_by = Some(StandBy::Ready { focused });
        }
        stage.empty_at_ns = Some(now_ns.saturating_add(if built { KEEP_NS } else { 0 }));
        let _ = unsafe { self.dev.dcomp.Commit() };
        self.stood_by_at_ns = self.origin.elapsed().as_nanos() as u64;
        built
    }

    /// Puts the overlay above the windows, if its tiles are ready and still right. The next
    /// command on this display goes on from there. Without one, it leaves at `until_ns`.
    pub fn raise_stand_by(&mut self, area: Rect, focused: Option<WindowId>, until_ns: u64) -> bool {
        let Some(stage) = self.stages.iter_mut().find(|s| s.area == area) else {
            return false;
        };
        match stage.stand_by {
            Some(StandBy::Shown { until_ns: before }) => {
                let until_ns = before.max(until_ns);
                stage.stand_by = Some(StandBy::Shown { until_ns });
                return true;
            }
            Some(StandBy::Ready { focused: before }) if before == focused => {}
            _ => return false,
        }
        // DWM needs a moment for new pictures. Without them, the overlay would be empty.
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        if now_ns.saturating_sub(self.stood_by_at_ns) < 2 * MAX_LATCH_NS
            && unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_err()
        {
            return false;
        }
        stage.show_below_caelestia();
        stage.empty_at_ns = None;
        stage.stand_by = Some(StandBy::Shown { until_ns });
        true
    }

    /// Whether the overlay lies above this display.
    pub fn covers(&self, area: Rect) -> bool {
        self.stages.iter().any(|s| s.area == area && s.visible)
    }

    /// An app has made this window. Windows will zoom it in when it shows up, or not.
    pub fn expect_window(&mut self, hwnd: isize, zooms: bool, now_ns: u64) {
        self.expected
            .retain(|_, made| now_ns.saturating_sub(made.at_ns) < EXPECTED_NS);
        let at_ns = now_ns;
        self.expected
            .entry(hwnd)
            .and_modify(|made| made.zooms = zooms)
            .or_insert(Made { at_ns, zooms });
    }

    /// What is known about a window that has just shown up.
    pub(super) fn opening(&self, hwnd: isize, now_ns: u64) -> Opening {
        let made = self.expected.get(&hwnd);
        let age_ns = made.map(|made| now_ns.saturating_sub(made.at_ns));
        Opening {
            had_page: age_ns.is_none_or(|age| age > FIRST_PAGE_NS),
            zoomed_ns: if made.is_none_or(|made| made.zooms) {
                now_ns.saturating_add(ZOOM_NS)
            } else {
                0
            },
        }
    }
}

/// One refresh of a 60 Hz display.
const MAX_LATCH_NS: u64 = 16_700_000;

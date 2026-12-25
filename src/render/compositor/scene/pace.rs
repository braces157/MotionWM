//! Follows which apps still paint the size that they have. While a key that resizes them
//! stays down, their next size waits for that, and their tiles show what they paint on the
//! way. See `controller::pace`.
//!
//! When an app sets up its picture in a new size, the graphics chip does nothing else for
//! about 10 ms, and Windows leaves out one picture of the moving tiles. Several apps at the
//! same time cost only one picture together. So all of them get their next size at once.

use super::planning::StageLaunch;
use super::*;

/// An app that takes longer gets its next size anyway.
const LONGEST_PAINT_NS: u64 = 150 * 1_000_000;
/// Some apps show nothing new after a small change. One that is quiet for longer than usual is
/// done and does not hold the others back. The last size of a row should not come much later
/// than its tile.
const SHORTEST_PAINT_NS: u64 = 60 * 1_000_000;
const LATER_THAN_USUAL_NS: u64 = 25 * 1_000_000;
/// While the key is down, they get a new size at most this often.
const BETWEEN_SIZES_NS: u64 = 100 * 1_000_000;
/// If no press has come for so long, the key is up, even if nobody has seen that.
const BETWEEN_PRESSES_NS: u64 = 50 * 1_000_000;

struct Repaint {
    /// The motion that gave the app this size.
    generation: u64,
    given_ns: u64,
    painted: bool,
}

/// The last size of every app, and whether it has painted that.
#[derive(Default)]
pub(super) struct Repaints {
    sizes: HashMap<WindowId, Repaint>,
    /// How long every app has taken lately.
    usual_ns: HashMap<WindowId, u64>,
    pressed_ns: Option<u64>,
}

impl Repaints {
    /// The user has moved the border between tiles.
    pub fn press(&mut self, now_ns: u64) {
        self.pressed_ns = Some(now_ns);
    }

    /// The key is up, so only one more size comes. The sooner it does, the more of the change
    /// that the app makes for it is hidden by the end of the motion.
    pub fn release(&mut self) {
        self.pressed_ns = None;
    }

    /// Whether it is too early for another size, for all of them.
    pub fn is_too_early(&self, now_ns: u64) -> bool {
        let within = |from_ns: Option<u64>, length_ns| {
            from_ns.is_some_and(|ns| now_ns < ns.saturating_add(length_ns))
        };
        let last_ns = self.sizes.values().map(|r| r.given_ns).max();
        let is_busy = |(window, r): (&WindowId, &Repaint)| {
            let longest_ns = self.usual_ns.get(window).map_or(LONGEST_PAINT_NS, |ns| {
                (ns + LATER_THAN_USUAL_NS).clamp(SHORTEST_PAINT_NS, LONGEST_PAINT_NS)
            });
            !r.painted && within(Some(r.given_ns), longest_ns)
        };
        within(self.pressed_ns, BETWEEN_PRESSES_NS) && within(last_ns, BETWEEN_SIZES_NS)
            || self.sizes.iter().any(is_busy)
    }

    /// These windows have got a size, each from the motion of a generation.
    pub fn begin(&mut self, windows: impl Iterator<Item = (WindowId, u64)>, now_ns: u64) {
        self.sizes.extend(windows.map(|(window, generation)| {
            let repaint = Repaint {
                generation,
                given_ns: now_ns,
                painted: false,
            };
            (window, repaint)
        }));
    }

    /// The app is done with the size that it got from this motion. It has painted that at the
    /// given time, if anybody has seen it. Returns whether that is the last one that it got.
    pub fn note(&mut self, window: WindowId, generation: u64, painted_ns: Option<u64>) -> bool {
        match self.sizes.get_mut(&window) {
            Some(repaint) if repaint.generation == generation => {
                if let Some(ns) = painted_ns.filter(|_| !repaint.painted) {
                    let took = ns.saturating_sub(repaint.given_ns);
                    let usual = self.usual_ns.entry(window).or_insert(took);
                    // One quick picture does not make an app quick.
                    *usual = took.max((*usual * 3 + took) / 4);
                }
                repaint.painted = true;
                true
            }
            _ => false,
        }
    }

    /// The window has got another place, but its app does not have to paint for that.
    pub fn remove(&mut self, window: WindowId) {
        self.sizes.remove(&window);
    }

    /// The window has gone.
    pub fn forget(&mut self, window: WindowId) {
        self.remove(window);
        self.usual_ns.remove(&window);
    }

    pub fn clear(&mut self) {
        self.sizes.clear();
        self.usual_ns.clear();
    }
}

impl HybridCompositor {
    /// The user has let go of a key that moves the border between tiles.
    pub fn release_key(&mut self) {
        self.repaints.release();
    }

    /// The windows that should not get another size yet, because their apps or others still
    /// paint the last one behind their tiles.
    pub fn busy_windows(&self, now_ns: u64) -> Vec<WindowId> {
        if self.is_visible() && self.repaints.is_too_early(now_ns) {
            self.repaints.sizes.keys().copied().collect()
        } else {
            Vec::new()
        }
    }

    /// Whether another command has sent the tiles of this display somewhere else since.
    pub(super) fn is_passed(&self, monitor_id: u32, generation: u64) -> bool {
        let stage = self.stages.get(monitor_id as usize);
        stage.is_some_and(|s| s.active_generation > generation)
    }

    /// Follows windows that got the places of their tiles only now. `after_placement` has
    /// left them out.
    pub fn after_late_placement(
        &mut self,
        generation: u64,
        hwnd_by_window: &HashMap<WindowId, isize>,
        placed: &[WindowId],
    ) -> Vec<CaptureTarget> {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let mut targets = Vec::new();
        for stage in self.stages.iter_mut().filter(|s| s.runs(generation)) {
            let launch = StageLaunch::new(stage, &self.config, false, false);
            for &window in placed {
                let (Some(node), Some(&hwnd)) =
                    (stage.nodes.get_mut(&window), hwnd_by_window.get(&window))
                else {
                    continue;
                };
                if !node.sm.is_active() {
                    continue;
                }
                self.diag.mark_native_placed(generation, window, now_ns);
                node.placed_ns = Some(now_ns);
                // Its app gets as much time as it would have had from the start.
                let late_ns = now_ns.saturating_sub(node.motion_start_ns().unwrap_or(now_ns));
                let Some(plan) = node.plan.as_mut().filter(|p| p.wait_reason.is_some()) else {
                    continue;
                };
                plan.hard_deadline_ns = plan.hard_deadline_ns.saturating_add(late_ns);
                let plan = *plan;
                node.sm.apply(NodeEvent::ExtendWaitDeadline {
                    generation,
                    min_deadline_ns: plan.hard_deadline_ns,
                });
                let epoch = self.pool.content_epoch(window);
                targets.push(launch.capture_target(node, hwnd, epoch, plan, false));
            }
        }
        let last_ns = targets.iter().map(|t| t.deadline_ns).max();
        for target in &mut targets {
            target.monitor_deadline_ns = last_ns.map_or(0, |ns| ns.saturating_add(200_000_000));
        }
        let resized = targets.iter().map(|t| (t.window, t.generation));
        self.repaints.begin(resized, now_ns);
        targets
    }

    /// The app has painted a size that its tile only passes on its way. That is newer than
    /// what the tile shows.
    pub(super) fn offer_passing_size(
        &mut self,
        window: WindowId,
        frame: &ValidatedGpuFrame,
        content_hash: u64,
        now_ns: u64,
    ) {
        let node = self
            .stages
            .get_mut(frame.monitor_id as usize)
            .filter(|s| s.visible && s.scale == frame.capture_scale)
            .and_then(|s| s.nodes.get_mut(&window))
            .filter(|n| n.sm.is_active());
        let Some(node) = node else {
            return;
        };
        let size = (frame.width as i32, frame.height as i32);
        let picture = self.pool.create_provisional_surface(
            &self.dev.gpu,
            &self.dev.dcomp,
            Rect::new(0, 0, size.0, size.1),
            &frame.texture,
            frame.width,
            frame.height,
        );
        let Ok(picture) = picture else {
            return;
        };
        picture.set_layout(frame.layout.clone());
        node.last_content_hash = Some(content_hash);
        node.offer_passing_size(picture, size);
        capture_events::learn_and_fill(&self.dev, &mut self.edge_fills, node, frame, false);
        if self.show_waiting_frames(now_ns) {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }
}

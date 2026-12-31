use super::planning::{ResizeKind, StageLaunch};
use super::stage::live_thumbnail;
use super::*;
use crate::render::compositor::scheduler::win_sched::{Begin, FirstFrame};

fn is_large_chromium_shrink(node: &WindowNode) -> bool {
    let from = node.source_frame;
    let to = node.end_pose.rect;
    node.shape == TileTransitionShape::Shrink
        && node.engine_hint == ClientEngineHint::ChromiumElectron
        && (from.width.saturating_sub(to.width) > 300
            || from.height.saturating_sub(to.height) > 300)
}

/// Starts dissolving toward a cached picture of the tile's new size, so a
/// layout the app has shown before arrives together with the motion.
#[allow(clippy::too_many_arguments)]
fn show_cached_destination(
    dev: &SharedCompositorDevice,
    pool: &mut GpuTexturePool,
    edge_fills: &mut EdgeFills,
    diag: &mut DiagnosticsRecorder,
    origin: Instant,
    (generation, monitor_id, scale): (u64, u32, SnapshotScale),
    node: &mut WindowNode,
    now_ns: u64,
) {
    if node.authoritative != AuthoritativeContent::SourceSnapshot
        || !node.was_uncloaked
        || node.local_path.is_some()
        || !matches!(
            node.shape,
            TileTransitionShape::Grow { .. }
                | TileTransitionShape::Shrink
                | TileTransitionShape::Reshape { .. }
        )
    {
        return;
    }
    let Some(held) = HybridCompositor::earlier_layout(pool, node, scale) else {
        let end = node.end_pose.rect;
        let why = pool.why_unknown(node.window, (end.width, end.height), scale);
        diag.note_unknown_look(generation, node.window, monitor_id, why);
        return;
    };
    let size = held.size;
    let title = query_window_title_hash(node.hwnd);
    if node
        .show_frame(&dev.dcomp, held, true, origin, node.swap_after_ns)
        .is_ok()
    {
        let looks = (&dev.gpu, &dev.dcomp);
        if let Some(fill) = edge_fills.find_or_guess(looks, node.window, title, size, (true, true))
        {
            let _ = node.fill_gaps(&dev.dcomp, size, &fill);
        }
        diag.mark_dest_replaced(generation, node.window, monitor_id, now_ns, size);
        diag.set_authoritative_layer(
            generation,
            node.window,
            monitor_id,
            node.authoritative.as_str(),
        );
    }
}

pub(super) fn attach_cloaked_live_thumbnail(
    dev: &SharedCompositorDevice,
    dest_hwnd: HWND,
    node: &mut WindowNode,
) {
    if node.was_uncloaked || node.live.is_some() {
        return;
    }
    node.live = live_thumbnail(dev, dest_hwnd, node);
}

enum Placement {
    /// The tiles move already.
    Running,
    Deferred {
        deadline_ns: u64,
    },
}

/// How long a tile takes. One that leaves hurries.
fn tile_timing(timeline: &MotionTimeline, node: &WindowNode, base: SlideTiming) -> SlideTiming {
    let mut timing = timeline.track_resize_timing(node.window).unwrap_or(base);
    if is_dead_popout_node(node) && !node.popout_above {
        timing.duration_ns = timing.duration_ns.min(EXIT_DURATION_NS);
    }
    timing
}

/// A motion that began with its first frame. Nobody has asked yet when that was.
pub(super) struct Unseen {
    generation: u64,
    first: FirstFrame,
    ahead_ns: u64,
}

/// One refresh of a 60 Hz display.
const MAX_START_LEAD_NS: u64 = 16_700_000;
/// Half of this is the first step of a motion on a display with this refresh rate.
pub(super) fn lead_ns(hz: Option<u32>) -> u64 {
    hz.filter(|&hz| hz > 1).map_or(MAX_START_LEAD_NS, |hz| {
        (1_000_000_000 / u64::from(hz)).min(MAX_START_LEAD_NS)
    })
}

/// How long a motion waits for colors that are still being read.
const LAUNCH_READ_LIMIT: Duration = Duration::from_millis(6);

impl HybridCompositor {
    /// Called immediately AFTER `Controller` applies final native Win32 bounds & uncloaking.
    /// Commits GPU animations across all monitors in ONE atomic `Commit()` and returns the
    /// `CaptureTarget`s for asynchronous WGC + GPU compute validation. The motion never
    /// waits for an app that has an image on screen. Only a tile with nothing to show
    /// holds the commit, for at most [`MAX_TRANSACTION_WAIT_NS`]. The `waiting` windows still
    /// have their old places, see [`Self::after_late_placement`].
    pub fn after_placement(
        &mut self,
        timeline: &mut MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
        hidden_windows: &[WindowId],
        waiting: &[WindowId],
        adaptive_extra_fn: impl Fn(u32, TransitionCategory, ClientEngineHint, u64) -> u64,
    ) -> Vec<CaptureTarget> {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        self.step("placed");
        let generation = timeline.generation();
        if !self.stages.iter().any(|s| s.runs(generation)) {
            return Vec::new();
        }

        let is_monitor_transfer = self.last_transition_kind == TransitionKind::MonitorTransfer;
        let recent_reversal = (is_monitor_transfer && self.last_transition_was_rapid_transfer)
            || self.last_transition_was_rapid_reversal;

        let launched = self
            .launched
            .take()
            .filter(|(generation, _)| *generation == timeline.generation())
            .map(|(_, timing)| timing);
        let mut entries = match launched {
            Some(_) => HashMap::new(),
            None => self.missing_images(timeline, hwnd_by_window, hidden_windows),
        };
        let (base_timing, placement) = if entries.is_empty() {
            let Some(base_timing) = launched.or_else(|| self.launch_tiles(timeline)) else {
                return Vec::new();
            };
            self.learn_start(timeline, true);
            let base_timing = timeline.resize_timing().unwrap_or(base_timing);
            self.diag.step("moves", base_timing.start_ns);
            (base_timing, Placement::Running)
        } else {
            let base_timing = timeline.resize_timing().expect("checked resize_timing");
            let deadline_ns = now_ns.saturating_add(MAX_TRANSACTION_WAIT_NS);
            (base_timing, Placement::Deferred { deadline_ns })
        };

        let mut capture_targets = Vec::new();

        for stage in &mut self.stages {
            if !stage.runs(generation) {
                continue;
            }
            let launch =
                StageLaunch::new(stage, &self.config, is_monitor_transfer, recent_reversal);
            let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
            let stage_targets_start = capture_targets.len();
            let mut stage_max_hard_deadline_ns = 0u64;

            for node in stage.nodes.values_mut() {
                if !node.sm.is_active() {
                    continue;
                }
                let waits = waiting.contains(&node.window);
                if !waits {
                    self.diag
                        .mark_native_placed(stage.active_generation, node.window, now_ns);
                    node.placed_ns = Some(now_ns);
                    self.repaints.remove(node.window);
                }
                attach_cloaked_live_thumbnail(&self.dev, dest_hwnd, node);

                let tile_timing = tile_timing(timeline, node, base_timing);
                let layout_ns = arrival::layout_ns(tile_timing);
                node.swap_after_ns = match placement {
                    Placement::Running => layout_ns,
                    // The launch shows the picture that it waits for.
                    Placement::Deferred { .. } if node.shape == TileTransitionShape::Shrink => {
                        NEVER_NS
                    }
                    Placement::Deferred { .. } => 0,
                };
                let large_shrink = is_large_chromium_shrink(node);
                let resize = launch.profile(
                    node,
                    ResizeKind::Placement { large_shrink },
                    &mut self.diag,
                    &adaptive_extra_fn,
                );
                let plan = match placement {
                    Placement::Running => {
                        let plan = launch.handoff(
                            node,
                            resize,
                            tile_timing.start_ns,
                            tile_timing.duration_ns,
                        );
                        node.plan = Some(plan);
                        node.sm.apply(NodeEvent::CommitMotion {
                            generation: stage.active_generation,
                            started_ns: tile_timing.start_ns,
                            deadline_ns: plan.slide_end_ns,
                        });
                        plan
                    }
                    Placement::Deferred { deadline_ns } => {
                        entries
                            .entry((stage.monitor_id, node.window))
                            .or_default()
                            .plan = Some(resize);
                        let probe =
                            launch.handoff(node, resize, deadline_ns, tile_timing.duration_ns);
                        HandoffPlan {
                            probe_not_before_ns: 0,
                            hard_deadline_ns: probe.hard_deadline_ns.max(
                                deadline_ns
                                    .saturating_add(tile_timing.duration_ns)
                                    .saturating_add(resize.adaptive_extra),
                            ),
                            ..probe
                        }
                    }
                };
                // Nobody sees how a window looks once it has slid out of the display.
                let leaves = !stage.area.overlaps(node.end_pose.rect);
                if leaves && let Some(plan) = &mut node.plan {
                    plan.wait_reason = None;
                    plan.hard_deadline_ns = plan.slide_end_ns;
                    continue;
                }
                stage_max_hard_deadline_ns = stage_max_hard_deadline_ns.max(plan.hard_deadline_ns);
                // Enqueue asynchronous WGC + GPU compute shader validation for every tile
                // that exposes new pixels OR needs settled GPU cache population.
                let needs_probe = plan.wait_reason.is_some()
                    || (self.config.gpu_surface_cache
                        && matches!(node.shape, TileTransitionShape::Shrink));
                if needs_probe
                    && !hidden_windows.contains(&node.window)
                    && let Some(&hwnd) = hwnd_by_window.get(&node.window)
                {
                    // Until its first frame arrives, too.
                    node.page_is_old = node.engine_hint == ClientEngineHint::ChromiumElectron;
                    if waits {
                        continue;
                    }
                    capture_targets.push(launch.capture_target(
                        node,
                        hwnd,
                        self.pool.content_epoch(node.window),
                        plan,
                        resize.was_uncloaked_resize,
                    ));
                }
            }
            let stage_monitor_deadline = stage_max_hard_deadline_ns.saturating_add(200_000_000);
            for target in &mut capture_targets[stage_targets_start..] {
                target.monitor_deadline_ns = stage_monitor_deadline;
            }
        }
        let resized = capture_targets.iter().map(|t| (t.window, t.generation));
        self.repaints.begin(resized, now_ns);
        if let Placement::Deferred { deadline_ns } = placement {
            timeline.defer_launch(deadline_ns);
            self.pending_launch = Some(PendingLaunch {
                generation: timeline.generation(),
                deadline_ns,
                entries,
                is_monitor_transfer,
                recent_reversal,
            });
            return capture_targets;
        }

        if unsafe { self.dev.dcomp.Commit() }.is_ok() {
            self.diag
                .report_start(timeline.generation(), self.last_transition_kind);
            capture_targets
        } else {
            self.diag.record_device_error();
            self.use_static_fallback(timeline.generation());
            Vec::new()
        }
    }

    /// Starts the motion as soon as every tile has its picture, unless one has none.
    /// The windows get their places behind it, and nobody has to wait for that.
    pub(super) fn launch_before_placement(
        &mut self,
        timeline: &mut MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
    ) {
        self.launched = None;
        if self.can_launch(timeline, hwnd_by_window) {
            self.launched = self
                .launch_tiles(timeline)
                .map(|timing| (timeline.generation(), timing));
        }
    }

    pub(super) fn can_launch(
        &self,
        timeline: &MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
    ) -> bool {
        self.stages.iter().any(|s| s.runs(timeline.generation()))
            && timeline.resize_timing().is_some()
            && self
                .missing_images(timeline, hwnd_by_window, &[])
                .is_empty()
    }

    /// Commits the animations of every tile on all displays at once.
    fn launch_tiles(&mut self, timeline: &mut MotionTimeline) -> Option<SlideTiming> {
        let Some((base_timing, begin)) = self.immediate_timing(timeline) else {
            self.use_static_fallback(timeline.generation());
            return None;
        };
        let mut commit_ok = true;
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        for stage in &mut self.stages {
            if !stage.runs(timeline.generation()) {
                continue;
            }
            for node in stage.nodes.values_mut().filter(|n| n.sm.is_active()) {
                let timing = tile_timing(timeline, node, base_timing);
                commit_ok &= node
                    .commit_gpu_animations(
                        &self.dev.dcomp,
                        stage.area,
                        node.start_pose,
                        node.end_pose,
                        timing,
                        begin,
                    )
                    .is_ok();
                // It comes along with the motion. Windows would draw its first frame a little
                // ahead of the tile now and then if it came later.
                if self.config.gpu_surface_cache {
                    node.swap_after_ns = arrival::layout_ns(timing);
                    show_cached_destination(
                        &self.dev,
                        &mut self.pool,
                        &mut self.edge_fills,
                        &mut self.diag,
                        self.origin,
                        (stage.active_generation, stage.monitor_id, stage.scale),
                        node,
                        now_ns,
                    );
                }
            }
            commit_ok &= stage.move_others(&self.dev.dcomp).is_ok();
        }
        if !commit_ok || self.commit_start(timeline.generation(), begin).is_err() {
            self.diag.record_device_error();
            self.use_static_fallback(timeline.generation());
            return None;
        }
        timeline.commit_slide_timing(base_timing);
        self.step("committed");
        Some(base_timing)
    }

    /// Tiles that would expose new pixels with no image to cover them.
    fn missing_images(
        &self,
        timeline: &MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
        hidden_windows: &[WindowId],
    ) -> HashMap<(u32, WindowId), LaunchEntry> {
        let mut entries = HashMap::new();
        if !self.config.gpu_surface_cache
            || !(timeline.is_fresh_start()
                || self.last_transition_kind == TransitionKind::ReflowOrSwap)
            || self.last_transition_was_divider
            || timeline.resize_timing().is_none()
        {
            return entries;
        }
        for stage in &self.stages {
            if !stage.runs(timeline.generation()) {
                continue;
            }
            for node in stage.nodes.values() {
                if node.sm.is_active()
                    && node.shape.exposes_new_pixels()
                    && !node.has_source_backing()
                    && !node.is_showing_cached_destination()
                    && !node.has_validated_gpu_surface
                    && node.authoritative != AuthoritativeContent::LiveWindow
                    && !hidden_windows.contains(&node.window)
                    && hwnd_by_window.contains_key(&node.window)
                    // One that slides in has the way to paint.
                    && stage.area.overlaps(node.start_pose.rect)
                {
                    entries.insert(
                        (stage.monitor_id, node.window),
                        LaunchEntry {
                            required: true,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        entries
    }

    fn immediate_timing(&mut self, timeline: &mut MotionTimeline) -> Option<(SlideTiming, Begin)> {
        // The colors behind the edges are usually known. A first-time read began before
        // DWM brought up the overlay, so it is about to arrive, and it can still do so later.
        self.edge_fills.wait(LAUNCH_READ_LIMIT);
        self.fill_arrived_edges();
        self.edge_fills.expire_at(Instant::now());
        let is_fresh = timeline.is_fresh_start() && !self.interrupts;
        let running = self.stages.iter().filter(|s| s.runs(timeline.generation()));
        let slowest_hz = running.filter_map(|s| s.refresh_hz).min();
        if is_fresh {
            self.start_when_seen(timeline, slowest_hz);
        } else {
            self.continue_from_screen(timeline);
        }
        let base_timing = timeline.resize_timing()?;
        let begin = self.begin_of(base_timing, is_fresh.then_some(slowest_hz))?;
        Some((base_timing, begin))
    }

    /// Setup already spent part of the duration, and the overlay shows up with a frame that
    /// Windows has not begun yet. A fast curve would skip a third of the way by then. So the
    /// clock starts with the first frame the user can see. This is about when that comes,
    /// [`Self::learn_start`] knows better later.
    pub(super) fn start_when_seen(&self, timeline: &mut MotionTimeline, hz: Option<u32>) {
        let lead_ns = lead_ns(hz);
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let next_ns = win_sched::next_start_ns(&self.dev.dcomp, self.origin);
        let next_ns = next_ns.unwrap_or(now_ns.saturating_add(lead_ns / 2));
        let shown_ns = if self.appears {
            self.stage_shown_ns.saturating_add(lead_ns)
        } else {
            0
        };
        timeline.start_when_visible(shown_ns.max(next_ns));
    }

    /// When the curves of a motion begin. A fresh one on a display with this refresh rate
    /// begins with its first frame, however long that takes, and each time with the same step.
    pub(super) fn begin_of(
        &self,
        timing: SlideTiming,
        fresh: Option<Option<u32>>,
    ) -> Option<Begin> {
        if let Some(hz) = fresh
            && FirstFrame::last_begun().is_some()
        {
            let ahead_ns = (lead_ns(hz) / 2).min(timing.duration_ns / 4);
            return Some(Begin::FirstFrame { ahead_ns });
        }
        let begin_qpc = win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, timing.start_ns);
        begin_qpc.map(Begin::At).ok()
    }

    /// Hands in the curves of a motion.
    pub(super) fn commit_start(&mut self, generation: u64, begin: Begin) -> Result<()> {
        self.unseen = None;
        let Begin::FirstFrame { ahead_ns } = begin else {
            return unsafe { self.dev.dcomp.Commit() };
        };
        let first = FirstFrame::of_commit(&self.dev.dcomp)?;
        self.unseen = first.map(|first| Unseen {
            generation,
            first,
            ahead_ns,
        });
        Ok(())
    }

    /// Windows shows the first frame of a motion when it gets to it, which takes a while if
    /// the graphics card is busy. The curves begin with that frame, and this sets the clock of
    /// the motion by it.
    pub(super) fn learn_start(&mut self, timeline: &mut MotionTimeline, waits: bool) {
        let ours = |u: &mut Unseen| u.generation == timeline.generation();
        let Some(unseen) = self.unseen.take_if(ours) else {
            return;
        };
        let shown_qpc = unseen.first.shows_qpc().or_else(|| {
            let has_begun = waits && unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_ok();
            unseen.first.shows_qpc().filter(|_| has_begun)
        });
        let seen = shown_qpc.and_then(|qpc| win_sched::before(self.origin, qpc, unseen.ahead_ns));
        if seen.is_none() && !waits {
            self.unseen = Some(unseen);
            return;
        }
        // If Windows does not tell, the time that was expected has to do.
        let expected = || {
            let start_ns = timeline.start_ns();
            let begin_qpc = win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, start_ns);
            Some((start_ns, begin_qpc.ok()?))
        };
        let Some((start_ns, begin_qpc)) = seen.or_else(expected) else {
            return;
        };
        timeline.has_begun(start_ns);
        for stage in &mut self.stages {
            if stage.active_generation == unseen.generation {
                stage.have_begun(start_ns, begin_qpc);
            }
        }
    }

    /// The new motion begins where the old one is in that frame, and Windows gets it with
    /// the tiles. If they have come alone, they stand still from the moment they are on
    /// screen until their curve is there, and would jump ahead by that time without this.
    pub(super) fn continue_from_screen(&mut self, timeline: &mut MotionTimeline) {
        let on_screen = || win_sched::last_composed_ns(&self.dev.dcomp, self.origin);
        if let Some(frame_ns) = self.goes_on_from_ns.take().or_else(on_screen) {
            timeline.advance_start_to(frame_ns);
        }
    }

    fn use_static_fallback(&mut self, generation: u64) {
        for stage in &mut self.stages {
            if stage.runs(generation) {
                stage.static_fallback = true;
            }
        }
    }

    pub fn try_launch_pending(&mut self, timeline: &mut MotionTimeline, now_ns: u64) -> bool {
        let Some(pending) = &self.pending_launch else {
            return false;
        };
        // Another display can have a motion of its own.
        if timeline.generation() != pending.generation
            || now_ns < pending.deadline_ns && !pending.ready()
        {
            return false;
        }
        let mut pending = self.pending_launch.take().unwrap();
        if !timeline.is_active() {
            return false;
        }

        timeline.launch_deferred(now_ns);
        let Some(base_timing) = timeline.resize_timing() else {
            self.use_static_fallback(timeline.generation());
            return false;
        };
        let Some(begin) = self.begin_of(base_timing, None) else {
            self.use_static_fallback(timeline.generation());
            return false;
        };

        let mut commit_ok = true;
        for stage in &mut self.stages {
            if !stage.runs(timeline.generation()) {
                continue;
            }
            let launch = StageLaunch::new(
                stage,
                &self.config,
                pending.is_monitor_transfer,
                pending.recent_reversal,
            );
            for node in stage.nodes.values_mut() {
                if !node.sm.is_active() {
                    continue;
                }
                let entry = pending
                    .entries
                    .remove(&(stage.monitor_id, node.window))
                    .unwrap_or_default();
                let tile_timing = tile_timing(timeline, node, base_timing);
                if node.shape == TileTransitionShape::Shrink {
                    node.swap_after_ns = arrival::layout_ns(tile_timing);
                }
                if !matches!(node.shape, TileTransitionShape::MonitorLeave)
                    && let LaunchContent::Staged((surf, size)) = entry.content
                    && node
                        .present_validated_gpu_surface(
                            &self.dev.dcomp,
                            surf,
                            size,
                            self.origin,
                            now_ns,
                        )
                        .is_ok()
                {
                    self.diag.mark_dest_replaced(
                        stage.active_generation,
                        node.window,
                        stage.monitor_id,
                        now_ns,
                        size,
                    );
                    self.diag.set_authoritative_layer(
                        stage.active_generation,
                        node.window,
                        stage.monitor_id,
                        node.authoritative.as_str(),
                    );
                }

                let applied = node.commit_gpu_animations(
                    &self.dev.dcomp,
                    stage.area,
                    node.start_pose,
                    node.end_pose,
                    tile_timing,
                    begin,
                );
                if applied.is_err() {
                    commit_ok = false;
                    break;
                }

                let resize = entry.plan.unwrap_or_else(|| ResizePlan {
                    effective_shape: node.shape,
                    category: node.category,
                    adaptive_extra: 180 * 1_000_000,
                    is_reversed_growth: should_guard_reversed_growth(
                        pending.recent_reversal,
                        node.shape,
                    ),
                    was_uncloaked_resize: false,
                });
                node.category = resize.category;
                let plan =
                    launch.handoff(node, resize, tile_timing.start_ns, tile_timing.duration_ns);
                node.plan = Some(plan);
                if node.validated_reason.is_some() {
                    node.validated_ready_at_ns =
                        Some(plan.release_time_with_visual_commit(now_ns, Some(now_ns), 0));
                }
                node.sm.apply(NodeEvent::CommitMotion {
                    generation: stage.active_generation,
                    started_ns: tile_timing.start_ns,
                    deadline_ns: plan.slide_end_ns,
                });
            }
            commit_ok &= stage.move_others(&self.dev.dcomp).is_ok();
            if !commit_ok {
                break;
            }
        }

        if commit_ok && unsafe { self.dev.dcomp.Commit() }.is_ok() {
            timeline.commit_slide_timing(base_timing);
            true
        } else {
            self.diag.record_device_error();
            self.use_static_fallback(timeline.generation());
            false
        }
    }
}

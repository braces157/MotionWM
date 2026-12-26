use super::launch::{MAX_START_LEAD_NS, attach_cloaked_live_thumbnail};
use super::planning::{ResizeKind, StageLaunch};
use super::*;

impl HybridCompositor {
    pub(super) fn commit_workspace_slide_animations(
        &mut self,
        timeline: &mut MotionTimeline,
        area: Rect,
    ) {
        // Each monitor owns a timeline. Starting a slide on one display
        // must not restart a slide on another display at a different Hz.
        let Some(at) = self.stages.iter().position(|s| {
            s.area == area
                && s.is_workspace_slide
                && s.active_generation == timeline.generation()
                && s.has_active_nodes()
        }) else {
            return;
        };
        let goes_on = !timeline.is_fresh_start() || self.interrupts;
        if goes_on {
            self.continue_from_screen(timeline);
        }
        let stage = &mut self.stages[at];
        // Like every other motion, a slide starts with the first frame the user can see.
        // Otherwise it would begin in the middle of the way.
        if !goes_on {
            let refresh_ns = stage
                .refresh_hz
                .filter(|&hz| hz > 1)
                .map_or(0, |hz| 1_000_000_000 / u64::from(hz));
            let lead_ns = refresh_ns.min(MAX_START_LEAD_NS);
            let now_ns = self.origin.elapsed().as_nanos() as u64;
            let shown_ns = self.stage_shown_ns.saturating_add(lead_ns);
            timeline.start_when_visible(shown_ns.max(now_ns.saturating_add(lead_ns / 2)));
        }
        let Some(timing) = timeline.compositor_timing(stage.refresh_hz) else {
            stage.static_fallback = true;
            return;
        };
        let Ok(begin_qpc) = win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, timing.start_ns)
        else {
            stage.static_fallback = true;
            return;
        };
        let deadline_ns = timing.start_ns.saturating_add(timing.duration_ns);
        for node in stage.nodes.values_mut().filter(|node| node.sm.is_active()) {
            if node
                .commit_gpu_animations(
                    &self.dev.dcomp,
                    stage.area,
                    node.start_pose,
                    node.end_pose,
                    timing,
                    begin_qpc,
                )
                .is_ok()
            {
                node.sm.apply(NodeEvent::CommitMotion {
                    generation: stage.active_generation,
                    started_ns: timing.start_ns,
                    deadline_ns,
                });
            } else {
                stage.static_fallback = true;
            }
        }
        if unsafe { self.dev.dcomp.Commit() }.is_ok() {
            timeline.commit_slide_timing(timing);
        } else {
            stage.static_fallback = true;
        }
    }

    /// Enrolls incoming workspace-slide tiles whose size changed while hidden
    /// (or that were marked pending-paint) into WGC validation and post-slide
    /// hold without disturbing the already-committed workspace GPU slide.
    pub fn after_placement_workspace(
        &mut self,
        workspace_area: Rect,
        timeline: &MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
        hidden_windows: &[WindowId],
        adaptive_extra_fn: impl Fn(u32, TransitionCategory, ClientEngineHint, u64) -> u64,
    ) -> Vec<CaptureTarget> {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let Some(stage) = self.stages.iter_mut().find(|s| {
            s.visible && s.is_workspace_slide && s.area == workspace_area && s.has_active_nodes()
        }) else {
            return Vec::new();
        };

        let launch = StageLaunch::new(stage, &self.config, false, false);
        let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
        let fallback_timing = timeline.compositor_timing(stage.refresh_hz);
        let mut capture_targets = Vec::new();
        let mut stage_max_hard_deadline_ns = 0u64;

        for node in stage.nodes.values_mut() {
            if !node.sm.is_active()
                || hidden_windows.contains(&node.window)
                || !workspace_area.overlaps(node.end_pose.rect)
            {
                continue;
            }
            let pending_paint = self.pending_hidden_paint.contains_key(&node.window);
            if !node.shape.exposes_new_pixels() && !pending_paint {
                continue;
            }
            let Some(&hwnd) = hwnd_by_window.get(&node.window) else {
                continue;
            };
            self.diag
                .mark_native_placed(stage.active_generation, node.window, now_ns);
            attach_cloaked_live_thumbnail(&self.dev, dest_hwnd, node);

            let (started_ns, duration_ns) = match node.sm.state() {
                WindowCompositorState::Compositing {
                    started_ns,
                    deadline_ns,
                    ..
                } => (started_ns, deadline_ns.saturating_sub(started_ns)),
                _ => match fallback_timing {
                    Some(t) => (t.start_ns, t.duration_ns),
                    None => (now_ns, 0),
                },
            };
            let resize = launch.profile(
                node,
                ResizeKind::Workspace,
                &mut self.diag,
                &adaptive_extra_fn,
            );
            let plan = launch.handoff(node, resize, started_ns, duration_ns);
            node.plan = Some(plan);
            stage_max_hard_deadline_ns = stage_max_hard_deadline_ns.max(plan.hard_deadline_ns);
            if plan.wait_reason.is_some() {
                node.page_is_old = node.engine_hint == ClientEngineHint::ChromiumElectron;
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
        for target in &mut capture_targets {
            target.monitor_deadline_ns = stage_monitor_deadline;
        }
        let resized = capture_targets.iter().map(|t| (t.window, t.generation));
        self.repaints.begin(resized, now_ns);
        capture_targets
    }
}

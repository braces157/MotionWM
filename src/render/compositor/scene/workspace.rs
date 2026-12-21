use super::launch::{attach_cloaked_live_thumbnail, compute_base_extra_ns};
use super::*;

impl HybridCompositor {
    pub(super) fn commit_workspace_slide_animations(
        &mut self,
        timeline: &mut MotionTimeline,
        area: Rect,
    ) {
        // Each monitor owns a timeline. Starting a slide on one display
        // must not restart a slide on another display at a different Hz.
        let Some(stage) = self.stages.iter_mut().find(|s| {
            s.area == area
                && s.is_workspace_slide
                && s.active_generation == timeline.generation()
                && s.has_active_nodes()
        }) else {
            return;
        };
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

        let frame_period_ns = monitor_frame_period_ns(stage.refresh_hz);
        let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
        let fallback_timing = timeline.compositor_timing(stage.refresh_hz);
        let mut capture_targets = Vec::new();
        let mut stage_max_hard_deadline_ns = 0u64;

        for node in stage.nodes.values_mut() {
            if !node.sm.is_active() || hidden_windows.contains(&node.window) {
                continue;
            }
            let pending_paint = self.pending_hidden_paint.contains(&node.window);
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
            let effective_shape = if node.shape.exposes_new_pixels() {
                node.shape
            } else {
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                }
            };
            let dpi_changed = node.source_dpi != 0 && node.source_dpi != stage.scale.dpi_x;
            let extreme_growth = node.end_pose.rect.width
                > node.source_frame.width.saturating_mul(2)
                || node.end_pose.rect.height > node.source_frame.height.saturating_mul(2);
            let base_extra = compute_base_extra_ns(false, dpi_changed, false, extreme_growth, true);
            let category = classify_transition_category(
                effective_shape,
                node.source_frame,
                node.end_pose.rect,
                false,
                false,
                dpi_changed,
                true,
            );
            node.category = category;
            let adaptive_extra =
                adaptive_extra_fn(node.pid, category, node.engine_hint, base_extra);
            self.diag.set_transition_profile(
                stage.active_generation,
                node.window,
                stage.monitor_id,
                category,
                node.engine_hint,
                node.source_dpi,
                stage.scale.dpi_x,
                (node.source_frame.width, node.source_frame.height),
                (node.end_pose.rect.width, node.end_pose.rect.height),
            );
            let plan = HandoffPlan::build(
                effective_shape,
                started_ns,
                duration_ns,
                frame_period_ns,
                node.source_frame,
                node.end_pose.rect,
                false,
                false,
                adaptive_extra,
            );
            node.plan = Some(plan);
            stage_max_hard_deadline_ns = stage_max_hard_deadline_ns.max(plan.hard_deadline_ns);
            if plan.wait_reason.is_some() {
                capture_targets.push(CaptureTarget {
                    generation: stage.active_generation,
                    content_epoch: self.pool.content_epoch(node.window),
                    window: node.window,
                    hwnd,
                    pid: node.pid,
                    old_width: node.source_frame.width,
                    old_height: node.source_frame.height,
                    target_width: node.end_pose.rect.width,
                    target_height: node.end_pose.rect.height,
                    not_before_ns: plan.probe_not_before_ns,
                    is_reversed_growth: false,
                    previous_content_hash: node.last_content_hash,
                    deadline_ns: plan.hard_deadline_ns,
                    monitor_deadline_ns: 0,
                    adaptive_protection: self.config.adaptive_repaint_protection,
                    was_uncloaked_resize: true,
                    source_dpi: node.source_dpi,
                    target_dpi: stage.scale.dpi_x,
                    monitor_id: stage.monitor_id,
                    hdr_white_level: stage.scale.hdr_white_level,
                    cache_only: false,
                    pair: PairCapture::None,
                    category,
                    engine_hint: node.engine_hint,
                });
            }
        }

        let stage_monitor_deadline = stage_max_hard_deadline_ns.saturating_add(200_000_000);
        for target in &mut capture_targets {
            target.monitor_deadline_ns = stage_monitor_deadline;
        }
        capture_targets
    }
}

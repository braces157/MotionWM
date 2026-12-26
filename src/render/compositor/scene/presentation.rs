use super::capture_events::reveal_new_window;
use super::stand_by::StandBy;
use super::*;
use crate::render::compositor::state::WaitReason;

/// Room for the last frame of a dissolve to reach the screen.
const BLEND_GRACE_NS: u64 = 25_000_000;

/// A motion whose own clock is gone ends this long after it has landed.
const STRAY_NS: u64 = 100_000_000;

/// When the tiles of a stage are told that their motion is over.
#[derive(Copy, Clone)]
enum Ends {
    Now,
    /// This long after they have landed.
    AfterLanding(u64),
}

pub(super) enum RevealSource {
    Motion(u32),
    Capture(u32),
}

// Eligibility is revocable until retire_idle_stages hides the last sibling.
pub(super) fn queue_native_reveal(
    pending: &mut Vec<(u64, WindowId)>,
    diag: &mut DiagnosticsRecorder,
    source: RevealSource,
    generation: u64,
    window: WindowId,
    now_ns: u64,
    reason: HandoffReason,
) {
    if !pending.contains(&(generation, window)) {
        pending.push((generation, window));
    }
    let monitor_id = match source {
        RevealSource::Motion(id) | RevealSource::Capture(id) => id,
    };
    diag.mark_retired_on_monitor(generation, window, Some(monitor_id), now_ns, reason);
    if diag.is_enabled() {
        let at_ms = now_ns as f64 / 1e6;
        match source {
            RevealSource::Motion(_) => eprintln!(
                "[hybrid] retire gen={generation} win={} at_ms={at_ms:.1} reason={reason:?}",
                window.0
            ),
            RevealSource::Capture(_) => eprintln!(
                "[hybrid] retire gen={generation} win={} mon={monitor_id} at_ms={at_ms:.1} reason={reason:?}",
                window.0
            ),
        }
    }
}

impl HybridCompositor {
    /// Evaluates one frame tick on the compositor clock, advancing static fallback
    /// poses if needed, checking deadlines, verifying native alignment before handoff,
    /// and hiding completed stages cleanly.
    pub fn present_frame(
        &mut self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
        workspace_area: Option<Rect>,
    ) {
        if workspace_area.is_none() {
            self.try_launch_pending(timeline, now_ns);
            self.fill_arrived_edges();
        }
        let status = timeline.evaluate_frame(now_ns, &mut self.frame_buf);
        let mut dirty = self.show_waiting_frames(now_ns);

        // Static fallback pose updates (only if GPU animation commit failed).
        if matches!(status, FrameStatus::Active { .. }) {
            let progress = timeline.window_progress();
            for stage in &mut self.stages {
                if workspace_area.is_some_and(|a| a != stage.area) || !stage.static_fallback {
                    continue;
                }
                for track in &self.frame_buf {
                    if let Some(node) = stage.nodes.get_mut(&track.window)
                        && node.sm.is_active()
                    {
                        let pose = match node.local_path {
                            Some(path) => Pose::new(path.sample(progress), track.pose.alpha),
                            None => track.pose,
                        };
                        if node
                            .apply_static_pose(&self.dev.dcomp, stage.area, pose)
                            .is_ok()
                        {
                            dirty = true;
                        }
                    }
                }
            }
        }

        // The timeline moves the stages of its own command. Another display can still show
        // an earlier one, and that one ends when its own tiles have landed, even if this
        // command is over sooner.
        let over = !matches!(status, FrameStatus::Active { .. });
        let generation = timeline.generation();
        let moves = |stage: &MonitorStage| {
            let mut ends = stage.nodes.values().filter_map(WindowNode::motion_end_ns);
            ends.any(|end| now_ns < end)
        };
        dirty |= self.end_motions(now_ns, |stage| {
            let ours = match workspace_area {
                Some(area) => stage.is_workspace_slide && stage.area == area,
                None => !stage.is_workspace_slide,
            };
            match ours {
                true if over && (stage.active_generation == generation || !moves(stage)) => {
                    Ends::Now
                }
                true if stage.active_generation != generation => Ends::AfterLanding(0),
                _ => Ends::AfterLanding(STRAY_NS),
            }
        });
        dirty |= self.poll_holds_inner(now_ns);
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        self.retire_idle_stages(now_ns);
    }

    /// Tells tiles that their motion is over. Each one leaves the overlay then, or waits
    /// for its app.
    fn end_motions(&mut self, now_ns: u64, ends: impl Fn(&MonitorStage) -> Ends) -> bool {
        let mut dirty = false;
        let backend = Win32Backend::new();
        for stage in self.stages.iter_mut().filter(|s| s.visible) {
            let ends = ends(stage);
            let gen_id = stage.active_generation;
            let mut dead_popouts = Vec::new();
            for node in stage.nodes.values_mut() {
                let landed = |late: u64| {
                    let end = node.motion_end_ns();
                    end.is_some_and(|end| now_ns >= end.saturating_add(late))
                };
                let is_due = match ends {
                    Ends::Now => true,
                    Ends::AfterLanding(late) => landed(late),
                };
                if !is_due
                    || !matches!(
                        node.sm.state(),
                        WindowCompositorState::Compositing { .. }
                            | WindowCompositorState::Preparing { .. }
                    )
                {
                    continue;
                }
                // Ensure current pose reflects arrived endpoint for any subsequent reversal.
                node.current_pose = node.end_pose;
                let mut validated_and_aligned = false;
                let blending = node.blend_until_ns.filter(|&end| now_ns < end);
                let changing = node.is_changing(now_ns);
                let wait_opt = node.plan.and_then(|p| {
                    let Some(reason) = p.wait_reason else {
                        // Nothing to validate, but let the new picture settle.
                        let end = blending?;
                        node.validated_ready_at_ns = Some(end);
                        return Some((
                            end.saturating_add(BLEND_GRACE_NS),
                            WaitReason::ExposedRegionPaint,
                        ));
                    };
                    // Require both presentation grace AND native alignment before handoff!
                    let ready_now = !changing
                        && node.validated_ready_at_ns.is_some_and(|t| now_ns >= t)
                        && !matches!(
                            check_native_alignment(
                                backend.extended_frame_bounds(node.hwnd),
                                Win32Backend::raw_window_rect(node.hwnd),
                                node.end_pose.rect,
                            ),
                            NativeAlignment::NotSettled { .. }
                        );
                    if ready_now {
                        validated_and_aligned = true;
                        None
                    } else {
                        Some((p.hard_deadline_ns, reason))
                    }
                });
                let fade_ns = if wait_opt.is_none() {
                    let r = node
                        .validated_reason
                        .unwrap_or(HandoffReason::MotionCompleted);
                    node.plan.map_or(0, |p| {
                        p.fade_duration_ns(node.shape, node.has_validated_gpu_surface, r)
                    })
                } else {
                    0
                };

                // If node was still Preparing (static fallback), promote to Compositing first.
                if matches!(node.sm.state(), WindowCompositorState::Preparing { .. }) {
                    node.sm.apply(NodeEvent::CommitMotion {
                        generation: gen_id,
                        started_ns: now_ns,
                        deadline_ns: now_ns,
                    });
                }
                if validated_and_aligned {
                    let r = node
                        .validated_reason
                        .unwrap_or(HandoffReason::ValidatedFrame);
                    node.sm.apply(NodeEvent::FrameValidated {
                        generation: gen_id,
                        now_ns,
                        fade_ns: 0,
                        reason: r,
                    });
                }

                match node.sm.apply(NodeEvent::MotionDeadlineReached {
                    generation: gen_id,
                    now_ns,
                    wait_if_unready: wait_opt,
                    handoff_fade_ns: fade_ns,
                }) {
                    NodeAction::BeginHandoff {
                        started_ns,
                        fade_ns,
                        ..
                    } => {
                        let _ = node.begin_handoff_fade(
                            &self.dev.dcomp,
                            self.origin,
                            started_ns,
                            fade_ns,
                        );
                        dirty = true;
                    }
                    NodeAction::RevealNativeAndIdle { generation, reason } => {
                        if is_dead_popout_node(node) {
                            dead_popouts.push(node.window);
                        } else {
                            queue_native_reveal(
                                &mut stage.pending_reveal_handoffs,
                                &mut self.diag,
                                RevealSource::Motion(stage.monitor_id),
                                generation,
                                node.window,
                                now_ns,
                                reason,
                            );
                        }
                    }
                    _ => {}
                }
            }
            for window in dead_popouts {
                if let Some(node) = stage.nodes.remove(&window)
                    && node.attached_to_scene
                {
                    let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                    dirty = true;
                }
            }
        }
        dirty
    }

    /// Changes shrinking tiles to the layouts that waited for them to become small. The
    /// tile of a new window whose app takes too long gets the window itself.
    pub(super) fn show_waiting_frames(&mut self, now_ns: u64) -> bool {
        let mut dirty = false;
        for stage in self.stages.iter_mut().filter(|s| s.visible) {
            let generation = stage.active_generation;
            let dest = HWND(stage.surface.raw_handle() as *mut _);
            for node in stage.nodes.values_mut().filter(|n| n.sm.is_active()) {
                let limit = node.placed_ns.map(|at| at.saturating_add(BARE_LIMIT_NS));
                let limit = limit.map(|limit| limit.max(node.opening.zoomed_ns));
                if node.is_bare() && limit.is_some_and(|limit| now_ns >= limit) {
                    dirty |=
                        reveal_new_window(&self.dev, dest, node, self.origin, generation, now_ns);
                    continue;
                }
                let passing = node.show_passing_size(&self.dev.dcomp, now_ns);
                let waiting = node.show_waiting_frame(&self.dev.dcomp, self.origin, now_ns);
                if waiting.is_some() {
                    node.keep_until_blended(generation);
                }
                for size in [passing, waiting].into_iter().flatten() {
                    let title = query_window_title_hash(node.hwnd);
                    if let Some(fill) = self.edge_fills.find_or_guess(
                        (&self.dev.gpu, &self.dev.dcomp),
                        node.window,
                        title,
                        size,
                        (true, true),
                    ) {
                        let _ = node.fill_gaps(&self.dev.dcomp, size, &fill);
                    }
                    dirty = true;
                }
            }
        }
        dirty
    }

    /// Shows background colors that were still being read when the motion began.
    pub(super) fn fill_arrived_edges(&mut self) {
        let mut dirty = false;
        self.edge_fills.receive(&self.dev.gpu);
        for w in self.edge_fills.arrived() {
            let size = (w.frame.width, w.frame.height);
            let Some(fill) = self.edge_fills.find(
                &self.dev.gpu,
                &self.dev.dcomp,
                w.window,
                w.title,
                size,
                w.axes,
            ) else {
                continue;
            };
            for stage in &self.stages {
                if let Some(node) = stage.nodes.get(&w.window)
                    && stage.visible
                {
                    dirty |= node.fill_gaps(&self.dev.dcomp, size, &fill).is_ok();
                }
            }
        }
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    /// Polls active post-slide holds and handoff fades after motion finishes.
    pub fn tick_post_slide_hold(&mut self, now_ns: u64) {
        // The motion is over, but an app that was late still brings its layout.
        let mut dirty = self.show_waiting_frames(now_ns);
        dirty |= self.end_motions(now_ns, |_| Ends::AfterLanding(0));
        dirty |= self.poll_holds_inner(now_ns);
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        self.retire_idle_stages(now_ns);
    }

    fn poll_holds_inner(&mut self, now_ns: u64) -> bool {
        let mut dirty = false;
        let backend = Win32Backend::new();

        for stage in &mut self.stages {
            if !stage.visible {
                continue;
            }
            let gen_id = stage.active_generation;
            for node in stage.nodes.values_mut() {
                // Check if a WaitingForNativeFrame node had already validated earlier
                // and now passed its presentation grace + native alignment check!
                if matches!(
                    node.sm.state(),
                    WindowCompositorState::WaitingForNativeFrame { .. }
                ) && !node.is_changing(now_ns)
                    && let Some(ready_at) = node.validated_ready_at_ns
                    && now_ns >= ready_at
                {
                    let align = check_native_alignment(
                        backend.extended_frame_bounds(node.hwnd),
                        Win32Backend::raw_window_rect(node.hwnd),
                        node.end_pose.rect,
                    );
                    if !matches!(align, NativeAlignment::NotSettled { .. }) {
                        let reason = node
                            .validated_reason
                            .unwrap_or(HandoffReason::ValidatedFrame);
                        let fade_ns = node.plan.map_or(0, |p| {
                            p.fade_duration_ns(node.shape, node.has_validated_gpu_surface, reason)
                        });
                        match node.sm.apply(NodeEvent::FrameValidated {
                            generation: gen_id,
                            now_ns,
                            fade_ns,
                            reason,
                        }) {
                            NodeAction::BeginHandoff {
                                started_ns,
                                fade_ns,
                                ..
                            } => {
                                let _ = node.begin_handoff_fade(
                                    &self.dev.dcomp,
                                    self.origin,
                                    started_ns,
                                    fade_ns,
                                );
                                dirty = true;
                            }
                            NodeAction::RevealNativeAndIdle { generation, reason }
                                if !is_dead_popout_node(node) =>
                            {
                                queue_native_reveal(
                                    &mut stage.pending_reveal_handoffs,
                                    &mut self.diag,
                                    RevealSource::Motion(stage.monitor_id),
                                    generation,
                                    node.window,
                                    now_ns,
                                    reason,
                                );
                            }
                            _ => {}
                        }
                        continue;
                    }
                }

                // Otherwise advance bounded timeout / handoff fade completion.
                match node.sm.apply(NodeEvent::Tick {
                    now_ns,
                    timeout_fade_ns: 0,
                }) {
                    NodeAction::RevealNativeAndIdle { generation, reason }
                        if !is_dead_popout_node(node) =>
                    {
                        queue_native_reveal(
                            &mut stage.pending_reveal_handoffs,
                            &mut self.diag,
                            RevealSource::Motion(stage.monitor_id),
                            generation,
                            node.window,
                            now_ns,
                            reason,
                        );
                    }
                    NodeAction::BeginHandoff {
                        started_ns,
                        fade_ns,
                        ..
                    } => {
                        let _ = node.begin_handoff_fade(
                            &self.dev.dcomp,
                            self.origin,
                            started_ns,
                            fade_ns,
                        );
                        dirty = true;
                    }
                    _ => {}
                }
            }
        }
        dirty
    }

    pub(super) fn retire_idle_stages(&mut self, now_ns: u64) {
        let mut dirty = false;
        let mut hidden = false;
        let mut revealed: Vec<(u64, WindowId, u32)> = Vec::new();
        for stage in self.stages.iter_mut().filter(|s| s.visible) {
            if stage.zooms(now_ns) || stage.has_active_nodes() {
                dirty |= stage.follow_finished(&self.dev, self.origin, now_ns);
                continue;
            }
            if let Some(StandBy::Shown { until_ns }) = stage.stand_by
                && now_ns < until_ns
            {
                continue;
            }
            let fading = stage.dissolve_until_ns.is_some();
            if stage.dissolve(&self.dev.dcomp, self.origin, now_ns) {
                dirty |= !fading;
                continue;
            }
            let departure = stage.departure.take().and_then(|mut d| {
                let node = stage.nodes.get_mut(&d.key.window)?;
                d.thumbnail = Some(node.take_departing_thumbnail()?);
                Some(d)
            });
            for (gen_id, win_id) in stage.pending_reveal_handoffs.drain(..) {
                revealed.push((gen_id, win_id, stage.monitor_id));
            }
            stage.hide_and_idle_all(now_ns);
            stage.departure = departure;
            hidden = true;
        }
        if dirty || hidden {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        if hidden {
            self.retired_handoffs.extend(revealed);
            if !self.is_visible() {
                self.idle_gpu_trim_due = Some(Instant::now() + Duration::from_secs(8));
            }
        }
    }
}

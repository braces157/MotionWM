use super::*;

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
        }
        let status = timeline.evaluate_frame(now_ns, &mut self.frame_buf);
        let mut dirty = false;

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

        // When timeline completes, notify every active node on matching stages.
        if !matches!(status, FrameStatus::Active { .. }) {
            let backend = Win32Backend::new();
            for stage in &mut self.stages {
                let matches_stage = match workspace_area {
                    Some(area) => stage.is_workspace_slide && stage.area == area,
                    None => !stage.is_workspace_slide,
                };
                if !stage.visible || !matches_stage {
                    continue;
                }
                let gen_id = stage.active_generation;
                let mut dead_popouts = Vec::new();
                for node in stage.nodes.values_mut() {
                    if !matches!(
                        node.sm.state(),
                        WindowCompositorState::Compositing { .. }
                            | WindowCompositorState::Preparing { .. }
                    ) {
                        continue;
                    }
                    // Ensure current pose reflects arrived endpoint for any subsequent reversal.
                    node.current_pose = node.end_pose;
                    let mut validated_and_aligned = false;
                    let wait_opt = node.plan.and_then(|p| {
                        let reason = p.wait_reason?;
                        // Require both presentation grace AND native alignment before handoff!
                        let ready_now = node.validated_ready_at_ns.is_some_and(|t| now_ns >= t)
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
                        NodeAction::EnterWait { .. }
                            if self.config.gpu_surface_cache
                                && !node.is_showing_cached_destination() =>
                        {
                            let end = node.end_pose.rect;
                            let landing =
                                shrink_landing(node.shape, node.staged_shrink.take(), || {
                                    // Recheck content epoch, title and DPI at the actual cut.
                                    self.pool
                                        .lookup_detailed(
                                            node.window,
                                            end.width,
                                            end.height,
                                            stage.scale,
                                            DESTINATION_CACHE_MAX_AGE,
                                            query_window_title_hash(node.hwnd),
                                        )
                                        .ok()
                                        .map(|(meta, surface)| {
                                            (
                                                surface,
                                                (
                                                    meta.content_width as i32,
                                                    meta.content_height as i32,
                                                ),
                                            )
                                        })
                                });
                            if let Some((kind, (surface, size))) = landing
                                && node.present_validated_gpu_surface(surface, size).is_ok()
                            {
                                // Selecting a preview never authorizes native handoff.
                                node.authoritative = kind;
                                node.has_validated_gpu_surface =
                                    kind == AuthoritativeContent::ValidatedDestination;
                                self.diag.mark_dest_replaced(
                                    gen_id,
                                    node.window,
                                    stage.monitor_id,
                                    now_ns,
                                    size,
                                );
                                self.diag.set_authoritative_layer(
                                    gen_id,
                                    node.window,
                                    stage.monitor_id,
                                    kind.as_str(),
                                );
                                dirty = true;
                            }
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
                        NodeAction::RevealNativeAndIdle { generation, reason } => {
                            if is_dead_popout_node(node) {
                                dead_popouts.push(node.window);
                            } else {
                                if !stage
                                    .pending_reveal_handoffs
                                    .contains(&(generation, node.window))
                                {
                                    stage
                                        .pending_reveal_handoffs
                                        .push((generation, node.window));
                                }
                                self.diag.mark_retired_on_monitor(
                                    generation,
                                    node.window,
                                    Some(stage.monitor_id),
                                    now_ns,
                                    reason,
                                );
                                if self.config.diagnostics {
                                    eprintln!(
                                        "[hybrid] retire gen={generation} win={} at_ms={:.1} reason={reason:?}",
                                        node.window.0,
                                        now_ns as f64 / 1e6
                                    );
                                }
                                // Keep painted visual intact until `retire_idle_stages` hides the stage.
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
        }

        dirty |= self.poll_holds_inner(now_ns);
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        self.retire_idle_stages();
    }

    /// Polls active post-slide holds and handoff fades after motion finishes.
    pub fn tick_post_slide_hold(&mut self, now_ns: u64) {
        let dirty = self.poll_holds_inner(now_ns);
        if dirty {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        self.retire_idle_stages();
    }

    fn poll_holds_inner(&mut self, now_ns: u64) -> bool {
        let mut dirty = false;
        let backend = Win32Backend::new();

        for stage in &mut self.stages {
            if !stage.visible {
                continue;
            }
            let gen_id = stage.active_generation;
            if self
                .pending_launch
                .as_ref()
                .is_some_and(|p| p.mode == LaunchMode::CloseReflow && p.generation == gen_id)
            {
                // A close can finish before the survivor is ready to expand.
                // Remove only that immutable exit visual. The other nodes still
                // own the stage and their capture subscriptions.
                stage.nodes.retain(|_, node| {
                    let WindowCompositorState::Compositing {
                        generation,
                        deadline_ns,
                        ..
                    } = node.sm.state()
                    else {
                        return true;
                    };
                    if !is_dead_popout_node(node) || generation != gen_id || now_ns < deadline_ns {
                        return true;
                    }
                    if node.attached_to_scene {
                        let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                        dirty = true;
                    }
                    false
                });
            }
            for node in stage.nodes.values_mut() {
                // Check if a WaitingForNativeFrame node had already validated earlier
                // and now passed its presentation grace + native alignment check!
                if matches!(
                    node.sm.state(),
                    WindowCompositorState::WaitingForNativeFrame { .. }
                ) && let Some(ready_at) = node.validated_ready_at_ns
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
                                if !stage
                                    .pending_reveal_handoffs
                                    .contains(&(generation, node.window))
                                {
                                    stage
                                        .pending_reveal_handoffs
                                        .push((generation, node.window));
                                }
                                self.diag.mark_retired_on_monitor(
                                    generation,
                                    node.window,
                                    Some(stage.monitor_id),
                                    now_ns,
                                    reason,
                                );
                                if self.config.diagnostics {
                                    eprintln!(
                                        "[hybrid] retire gen={generation} win={} at_ms={:.1} reason={reason:?}",
                                        node.window.0,
                                        now_ns as f64 / 1e6
                                    );
                                }
                                // Keep painted visual intact until `retire_idle_stages` hides the stage.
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
                        if !stage
                            .pending_reveal_handoffs
                            .contains(&(generation, node.window))
                        {
                            stage
                                .pending_reveal_handoffs
                                .push((generation, node.window));
                        }
                        self.diag.mark_retired_on_monitor(
                            generation,
                            node.window,
                            Some(stage.monitor_id),
                            now_ns,
                            reason,
                        );
                        if self.config.diagnostics {
                            eprintln!(
                                "[hybrid] retire gen={generation} win={} at_ms={:.1} reason={reason:?}",
                                node.window.0,
                                now_ns as f64 / 1e6
                            );
                        }
                        // Keep painted visual intact until `retire_idle_stages` hides the stage.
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

    pub(super) fn retire_idle_stages(&mut self) {
        let mut committed_cleanup = false;
        let mut revealed: Vec<(u64, WindowId, u32)> = Vec::new();
        for stage in &mut self.stages {
            if stage.visible && !stage.has_active_nodes() {
                let departure = stage.departure.take().and_then(|mut d| {
                    let node = stage.nodes.get_mut(&d.key.window)?;
                    d.thumbnail = Some(node.take_departing_thumbnail()?);
                    Some(d)
                });
                for (gen_id, win_id) in stage.pending_reveal_handoffs.drain(..) {
                    revealed.push((gen_id, win_id, stage.monitor_id));
                }
                stage.hide_and_idle_all();
                stage.departure = departure;
                committed_cleanup = true;
            }
        }
        if committed_cleanup {
            let _ = unsafe { self.dev.dcomp.Commit() };
            self.retired_handoffs.extend(revealed);
            if !self.is_visible() {
                self.idle_gpu_trim_due = Some(Instant::now() + Duration::from_secs(8));
            }
        }
    }
}

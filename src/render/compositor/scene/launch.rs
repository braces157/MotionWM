use super::planning::{ResizeKind, StageLaunch};
use super::*;

pub(super) fn needs_painted_growth(
    kind: TransitionKind,
    timeline: &MotionTimeline,
    node: &WindowNode,
) -> bool {
    if kind != TransitionKind::MoveAndFollow
        || timeline.track_count() != 1
        || node.local_path.is_some()
        || !node.was_uncloaked
        || (node.source_dpi != 0 && node.source_dpi != node.target_dpi)
        || !matches!(
            node.shape,
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false
            }
        )
        || node.authoritative != AuthoritativeContent::SourceSnapshot
    {
        return false;
    }
    let (width, height) = node.effective_source_span();
    width < node.end_pose.rect.width || height < node.end_pose.rect.height
}

fn is_large_chromium_shrink(node: &WindowNode) -> bool {
    let from = node.source_frame;
    let to = node.end_pose.rect;
    node.shape == TileTransitionShape::Shrink
        && node.engine_hint == ClientEngineHint::ChromiumElectron
        && (from.width.saturating_sub(to.width) > 300
            || from.height.saturating_sub(to.height) > 300)
}

fn cached_shrink_surface(
    pool: &mut GpuTexturePool,
    node: &WindowNode,
    scale: SnapshotScale,
) -> Option<Rc<IDCompositionSurface>> {
    let end = node.end_pose.rect;
    pool.lookup_detailed(
        node.window,
        end.width,
        end.height,
        scale,
        DESTINATION_CACHE_MAX_AGE,
        query_window_title_hash(node.hwnd),
    )
    .ok()
    .map(|(_, surface)| surface)
}

pub(super) fn attach_cloaked_live_thumbnail(
    dev: &SharedCompositorDevice,
    dest_hwnd: HWND,
    node: &mut WindowNode,
) {
    if node.was_uncloaked || node.live.is_some() {
        return;
    }
    let backend = Win32Backend::new();
    if let (Some(raw), Some(ext)) = (
        Win32Backend::raw_window_rect(node.hwnd),
        backend.extended_frame_bounds(node.hwnd),
    ) {
        let pad_l = (ext.x - raw.x).max(0);
        let pad_t = (ext.y - raw.y).max(0);
        if let Ok((vis, thumb)) = dev.create_shared_thumbnail(
            dest_hwnd,
            HWND(node.hwnd as *mut _),
            Rect::new(
                pad_l,
                pad_t,
                node.end_pose.rect.width,
                node.end_pose.rect.height,
            ),
            node.end_pose.rect.width,
            node.end_pose.rect.height,
            false,
        ) {
            node.live = Some(LiveThumbVisual {
                hwnd: node.hwnd,
                visual: vis,
                _thumb: thumb,
                origin: (pad_l, pad_t),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn schedule_large_shrink_if_eligible(
    dev: &SharedCompositorDevice,
    pool: &mut GpuTexturePool,
    diag: &mut DiagnosticsRecorder,
    gpu_surface_cache: bool,
    last_transition_kind: TransitionKind,
    stage_monitor_id: u32,
    scale: SnapshotScale,
    stage_generation: u64,
    node: &mut WindowNode,
    large_shrink: bool,
    begin_qpc: i64,
    duration_ns: u64,
) -> bool {
    if !large_shrink || duration_ns == 0 || !gpu_surface_cache || !node.has_source_backing() {
        return false;
    }
    let surface = cached_shrink_surface(pool, node, scale);
    let live_ok = last_transition_kind == TransitionKind::MoveAndFollow
        && node.source_dpi == scale.dpi_x
        && node.live.is_some();
    let use_live = surface.is_none() && live_ok;
    if (surface.is_some() || use_live)
        && node
            .schedule_shrink_cut(&dev.dcomp, begin_qpc, duration_ns, surface)
            .is_ok()
    {
        diag.set_authoritative_layer(
            stage_generation,
            node.window,
            stage_monitor_id,
            node.authoritative.as_str(),
        );
        return use_live;
    }
    false
}

enum Placement {
    Immediate {
        begin_qpc: i64,
    },
    Deferred {
        probe_start_ns: u64,
        deadline_ns: u64,
        cold_close: bool,
    },
}

impl HybridCompositor {
    /// Called immediately AFTER `Controller` applies final native Win32 bounds & uncloaking.
    /// Commits GPU animations across all monitors in ONE atomic `Commit()` (or enters a
    /// capped resize transaction wait for cold Grow/Reshape/MonitorEnter transitions) and
    /// returns the list of `CaptureTarget`s for asynchronous WGC + GPU compute validation.
    pub fn after_placement(
        &mut self,
        timeline: &mut MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
        hidden_windows: &[WindowId],
        adaptive_extra_fn: impl Fn(u32, TransitionCategory, ClientEngineHint, u64) -> u64,
    ) -> Vec<CaptureTarget> {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let any_non_ws = self
            .stages
            .iter()
            .any(|s| s.visible && !s.is_workspace_slide && s.has_active_nodes());
        if !any_non_ws {
            return Vec::new();
        }

        let is_monitor_transfer = self.last_transition_kind == TransitionKind::MonitorTransfer;
        let recent_reversal = (is_monitor_transfer && self.last_transition_was_rapid_transfer)
            || self.last_transition_was_rapid_reversal;

        let mut entries = HashMap::new();
        let (mode, cold_close) = self.launch_requirements(
            timeline,
            hwnd_by_window,
            hidden_windows,
            recent_reversal,
            &mut entries,
        );
        let (base_timing, placement) =
            if entries.values().any(|entry| entry.required) || mode == LaunchMode::LocalReshape {
                let base_timing = timeline.resize_timing().expect("checked resize_timing");
                let probe_start_ns = if cold_close {
                    base_timing.start_ns.saturating_add(ELECTRON_CLOSE_WAIT_NS)
                } else {
                    now_ns.saturating_add(MAX_TRANSACTION_WAIT_NS)
                };
                let deadline_ns =
                    if matches!(mode, LaunchMode::LocalReshape | LaunchMode::PaintedGrowth) {
                        let grace_ms = WATCHDOG_OVERDUE_GRACE_MS.saturating_sub(50);
                        base_timing
                            .start_ns
                            .saturating_add(base_timing.duration_ns)
                            .saturating_add(grace_ms * 1_000_000)
                    } else {
                        probe_start_ns
                    };
                (
                    base_timing,
                    Placement::Deferred {
                        probe_start_ns,
                        deadline_ns,
                        cold_close,
                    },
                )
            } else if let Some((base_timing, begin_qpc)) = self.immediate_timing(timeline, now_ns) {
                (base_timing, Placement::Immediate { begin_qpc })
            } else {
                self.use_static_fallback();
                return Vec::new();
            };

        let mut capture_targets = Vec::new();
        let mut exit_started = false;
        let mut commit_ok = true;

        for stage in &mut self.stages {
            if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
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
                self.diag
                    .mark_native_placed(stage.active_generation, node.window, now_ns);
                attach_cloaked_live_thumbnail(&self.dev, dest_hwnd, node);

                let mut tile_timing = timeline
                    .track_resize_timing(node.window)
                    .unwrap_or(base_timing);
                // This snapshot is immutable and its HWND is gone. It can
                // leave while WGC checks the survivors' new pixels.
                if mode == LaunchMode::CloseReflow && is_dead_popout_node(node) {
                    tile_timing.start_ns = now_ns;
                    tile_timing.duration_ns = tile_timing.duration_ns.min(EXIT_DURATION_NS);
                    let scheduled = win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, now_ns)
                        .and_then(|begin| {
                            node.commit_gpu_animations(
                                &self.dev.dcomp,
                                stage.area,
                                node.start_pose,
                                node.end_pose,
                                tile_timing,
                                begin,
                            )
                        });
                    if scheduled.is_err() {
                        self.diag.record_device_error();
                        timeline.cancel();
                        self.cancel_and_hide();
                        return Vec::new();
                    }
                    node.sm.apply(NodeEvent::CommitMotion {
                        generation: stage.active_generation,
                        started_ns: now_ns,
                        deadline_ns: now_ns.saturating_add(tile_timing.duration_ns),
                    });
                    exit_started = true;
                    continue;
                }
                let begin_qpc = match placement {
                    Placement::Immediate { begin_qpc } => {
                        if is_dead_popout_node(node) {
                            tile_timing.duration_ns = tile_timing.duration_ns.min(EXIT_DURATION_NS);
                        }
                        if node
                            .commit_gpu_animations(
                                &self.dev.dcomp,
                                stage.area,
                                node.start_pose,
                                node.end_pose,
                                tile_timing,
                                begin_qpc,
                            )
                            .is_err()
                        {
                            commit_ok = false;
                            break;
                        }

                        Some(begin_qpc)
                    }
                    Placement::Deferred { .. } => None,
                };
                let large_shrink = is_large_chromium_shrink(node);
                let live_shrink = begin_qpc.is_some_and(|begin_qpc| {
                    schedule_large_shrink_if_eligible(
                        &self.dev,
                        &mut self.pool,
                        &mut self.diag,
                        self.config.gpu_surface_cache,
                        self.last_transition_kind,
                        stage.monitor_id,
                        stage.scale,
                        stage.active_generation,
                        node,
                        large_shrink,
                        begin_qpc,
                        tile_timing.duration_ns,
                    )
                });
                let resize = launch.profile(
                    node,
                    ResizeKind::Placement {
                        large_shrink,
                        live_shrink,
                    },
                    &mut self.diag,
                    &adaptive_extra_fn,
                );
                let plan = match placement {
                    Placement::Immediate { .. } => {
                        let plan = launch.handoff(
                            node,
                            resize,
                            tile_timing.start_ns,
                            tile_timing.duration_ns,
                        );
                        node.plan = Some(plan);
                        if live_shrink {
                            self.warm_after_shrink_ns = Some(plan.slide_end_ns.saturating_add(
                                crate::render::compositor::handoff::BASE_TRANSFER_EXTRA_NS,
                            ));
                        }
                        node.sm.apply(NodeEvent::CommitMotion {
                            generation: stage.active_generation,
                            started_ns: tile_timing.start_ns,
                            deadline_ns: plan.slide_end_ns,
                        });
                        plan
                    }
                    Placement::Deferred {
                        probe_start_ns,
                        deadline_ns,
                        ..
                    } => {
                        entries
                            .entry((stage.monitor_id, node.window))
                            .or_default()
                            .plan = Some(resize);
                        let probe =
                            launch.handoff(node, resize, probe_start_ns, tile_timing.duration_ns);
                        if mode != LaunchMode::Normal {
                            node.plan = Some(HandoffPlan {
                                slide_end_ns: deadline_ns,
                                hard_deadline_ns: deadline_ns,
                                ..probe
                            });
                        }
                        // Start capture immediately and cover the full deferred probe window.
                        HandoffPlan {
                            probe_not_before_ns: 0,
                            hard_deadline_ns: probe.hard_deadline_ns.max(
                                probe_start_ns
                                    .saturating_add(tile_timing.duration_ns)
                                    .saturating_add(resize.adaptive_extra),
                            ),
                            ..probe
                        }
                    }
                };
                stage_max_hard_deadline_ns = stage_max_hard_deadline_ns.max(plan.hard_deadline_ns);
                // Enqueue asynchronous WGC + GPU compute shader validation for every tile
                // that exposes new pixels OR needs settled GPU cache population.
                let needs_probe = plan.wait_reason.is_some()
                    || (self.config.gpu_surface_cache
                        && matches!(node.shape, TileTransitionShape::Shrink));
                if needs_probe
                    && !live_shrink
                    && !hidden_windows.contains(&node.window)
                    && let Some(&hwnd) = hwnd_by_window.get(&node.window)
                {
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
        if let Placement::Deferred {
            deadline_ns,
            cold_close,
            ..
        } = placement
        {
            if exit_started && unsafe { self.dev.dcomp.Commit() }.is_err() {
                self.diag.record_device_error();
                timeline.cancel();
                self.cancel_and_hide();
                return Vec::new();
            }
            timeline.defer_launch(cold_close.then_some(deadline_ns));
            let pending = PendingLaunch {
                generation: timeline.generation(),
                deadline_ns,
                mode,
                entries,
                is_monitor_transfer,
                recent_reversal,
            };
            let ready = mode == LaunchMode::LocalReshape && pending.ready();
            self.pending_launch = Some(pending);
            if ready {
                self.try_launch_pending(timeline, now_ns);
            }
            return capture_targets;
        }

        if commit_ok && unsafe { self.dev.dcomp.Commit() }.is_ok() {
            timeline.commit_slide_timing(base_timing);
            capture_targets
        } else {
            self.diag.record_device_error();
            self.use_static_fallback();
            Vec::new()
        }
    }

    fn launch_requirements(
        &mut self,
        timeline: &MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
        hidden_windows: &[WindowId],
        recent_reversal: bool,
        entries: &mut HashMap<(u32, WindowId), LaunchEntry>,
    ) -> (LaunchMode, bool) {
        let local_reflow = self.last_transition_kind == TransitionKind::ReflowOrSwap;
        let mut mode = LaunchMode::Normal;
        let mut slow_browser_growth = false;
        if !self.config.gpu_surface_cache
            || !(timeline.is_fresh_start() || local_reflow)
            || self.last_transition_was_divider
            || timeline.resize_timing().is_none()
        {
            return (mode, false);
        }
        for stage in &self.stages {
            if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
                continue;
            }
            for node in stage.nodes.values() {
                if !node.sm.is_active()
                    || hidden_windows.contains(&node.window)
                    || !hwnd_by_window.contains_key(&node.window)
                    || node.is_showing_cached_destination()
                    || node.has_validated_gpu_surface
                {
                    continue;
                }
                let key = (stage.monitor_id, node.window);
                if !matches!(
                    node.shape,
                    TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: false,
                    } | TileTransitionShape::Reshape { cached_dest: false }
                        | TileTransitionShape::MonitorEnter { cached_dest: false }
                ) {
                    continue;
                }
                let entry = entries.entry(key).or_default();
                if needs_painted_growth(self.last_transition_kind, timeline, node) {
                    mode = LaunchMode::PaintedGrowth;
                } else if local_reflow && node.local_path.is_none() && node.was_uncloaked {
                    if matches!(node.shape, TileTransitionShape::Reshape { .. }) {
                        mode = LaunchMode::LocalReshape;
                        let end = node.end_pose.rect;
                        if let Ok((meta, surface)) = self.pool.lookup_detailed(
                            node.window,
                            end.width,
                            end.height,
                            stage.scale,
                            DESTINATION_CACHE_MAX_AGE,
                            query_window_title_hash(node.hwnd),
                        ) {
                            let size = (meta.content_width as i32, meta.content_height as i32);
                            if covers_destination(size, end) {
                                entry.content = LaunchContent::Staged((surface, size));
                            }
                        }
                        if node.has_reflow_backdrop() {
                            // Keep the source eligible even if the cached
                            // destination gets revoked before launch.
                            continue;
                        }
                    } else if matches!(node.shape, TileTransitionShape::Grow { .. }) {
                        if mode == LaunchMode::Normal {
                            mode = LaunchMode::CoveredReflow;
                        }
                        slow_browser_growth |= node.engine_hint
                            == ClientEngineHint::ChromiumElectron
                            && node.source_dpi == stage.scale.dpi_x
                            && node.authoritative == AuthoritativeContent::SourceSnapshot
                            && node.has_source_backing()
                            && classify_transition_category(
                                node.shape,
                                node.source_frame,
                                node.end_pose.rect,
                                false,
                                recent_reversal,
                                false,
                                false,
                            ) == TransitionCategory::SplitToFull;
                    }
                }
                entry.required = true;
            }
        }
        if mode == LaunchMode::CoveredReflow {
            let has_attached_popout = self.stages.iter().any(|s| {
                s.visible
                    && !s.is_workspace_slide
                    && s.nodes
                        .values()
                        .any(|n| n.sm.is_active() && is_dead_popout_node(n))
            });
            if timeline.is_fresh_start()
                && (has_attached_popout || slow_browser_growth)
                && timeline.slide_targets().any(|t| is_popout_target(&t))
            {
                mode = LaunchMode::CloseReflow;
            }
        }
        (mode, mode == LaunchMode::CloseReflow && slow_browser_growth)
    }

    fn immediate_timing(
        &self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
    ) -> Option<(crate::timeline::SlideTiming, i64)> {
        // Overlay setup and DWM synchronization can take a substantial
        // part of a short swap. Start its clock when the visual is ready.
        if self.last_transition_kind == TransitionKind::ReflowOrSwap
            && timeline.is_fresh_start()
            && self
                .stages
                .iter()
                .filter(|s| s.visible && !s.is_workspace_slide)
                .flat_map(|s| s.nodes.values())
                .filter(|n| n.sm.is_active())
                .all(|n| n.shape == TileTransitionShape::ConstantSize)
        {
            timeline.start_ready_swap(now_ns);
        }
        // If any tile needs a cold snapshot frame before moving, delay start by 1 refresh
        // without moving the completion deadline.
        let fresh_start = timeline.needs_start_frame();
        let slowest_hz = self
            .stages
            .iter()
            .filter(|s| {
                s.visible
                    && !s.is_workspace_slide
                    && s.nodes.values().any(|n| {
                        n.sm.is_active()
                            && ((!n.is_showing_cached_destination()
                                && n.shape.exposes_new_pixels())
                                || (fresh_start && n.needs_snapshot_sync))
                    })
            })
            .filter_map(|s| s.refresh_hz)
            .filter(|&hz| hz > 1)
            .min();
        if let Some(hz) = slowest_hz {
            timeline.wait_for_resize_frame(now_ns, hz);
        }

        let base_timing = timeline.resize_timing()?;
        let begin_qpc =
            win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, base_timing.start_ns).ok()?;
        Some((base_timing, begin_qpc))
    }

    fn use_static_fallback(&mut self) {
        for stage in &mut self.stages {
            if stage.visible && !stage.is_workspace_slide {
                stage.static_fallback = true;
            }
        }
    }

    pub fn try_launch_pending(&mut self, timeline: &mut MotionTimeline, now_ns: u64) -> bool {
        let Some(pending) = &self.pending_launch else {
            return false;
        };
        if now_ns < pending.deadline_ns && !pending.ready() {
            return false;
        }
        let mut pending = self.pending_launch.take().unwrap();
        if !timeline.is_active() || timeline.generation() != pending.generation {
            return false;
        }

        let strict = pending.mode != LaunchMode::Normal;
        let reshape = pending.mode == LaunchMode::LocalReshape;
        // A close can receive its final staged image on the tick that
        // crosses the cutoff. Only a missing image should force a snap.
        let close_ready = pending.mode == LaunchMode::CloseReflow && pending.ready();
        if strict && now_ns >= pending.deadline_ns && !close_ready {
            timeline.cancel();
            return false;
        }
        if pending.mode == LaunchMode::CloseReflow
            && let Some(started_ns) = timeline.deferred_started_ns()
            && let Some(timing) = timeline.resize_timing()
        {
            let wait_ns = now_ns.saturating_sub(started_ns);
            let compressed =
                crate::timeline::compressed_cold_close_duration_ns(timing.duration_ns, wait_ns);
            timeline.launch_deferred_with_duration(now_ns, compressed);
        } else {
            timeline.launch_deferred(now_ns);
        }
        if reshape {
            timeline.use_native_reflow();
        }
        let Some(base_timing) = timeline.resize_timing() else {
            self.use_static_fallback();
            return false;
        };
        let Ok(begin_qpc) =
            win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, base_timing.start_ns)
        else {
            if strict {
                timeline.cancel();
                return false;
            }
            self.use_static_fallback();
            return false;
        };

        let mut commit_ok = true;
        for stage in &mut self.stages {
            if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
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
                if is_dead_popout_node(node)
                    && matches!(node.sm.state(), WindowCompositorState::Compositing { .. })
                {
                    // Recommitting from the initial pose would resurrect the exit.
                    continue;
                }
                let entry = pending
                    .entries
                    .remove(&(stage.monitor_id, node.window))
                    .unwrap_or_default();
                let native_reflow = reshape
                    && matches!(node.shape, TileTransitionShape::Reshape { .. })
                    && node.has_reflow_backdrop();
                let mut tile_timing = timeline
                    .track_resize_timing(node.window)
                    .unwrap_or(base_timing);
                if is_dead_popout_node(node) {
                    tile_timing.duration_ns = tile_timing.duration_ns.min(EXIT_DURATION_NS);
                }
                if !matches!(node.shape, TileTransitionShape::MonitorLeave)
                    && let LaunchContent::Staged((surf, size)) = entry.content
                    && (if native_reflow {
                        node.schedule_reshape(&self.dev.dcomp, surf, size, tile_timing, begin_qpc)
                    } else {
                        node.present_validated_gpu_surface(surf, size)
                    })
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
                } else if strict && entry.required {
                    timeline.cancel();
                    return false;
                }

                let applied = node.commit_gpu_animations(
                    &self.dev.dcomp,
                    stage.area,
                    node.start_pose,
                    node.end_pose,
                    tile_timing,
                    begin_qpc,
                );
                if applied.is_err() {
                    commit_ok = false;
                    break;
                }

                let mut resize = entry.plan.unwrap_or_else(|| ResizePlan {
                    effective_shape: node.shape,
                    category: node.category,
                    adaptive_extra: 180 * 1_000_000,
                    is_reversed_growth: should_guard_reversed_growth(
                        pending.recent_reversal,
                        node.shape,
                    ),
                    large_shrink: is_large_chromium_shrink(node),
                    was_uncloaked_resize: false,
                });
                node.category = resize.category;
                let live_shrink = !reshape
                    && schedule_large_shrink_if_eligible(
                        &self.dev,
                        &mut self.pool,
                        &mut self.diag,
                        self.config.gpu_surface_cache,
                        self.last_transition_kind,
                        stage.monitor_id,
                        stage.scale,
                        stage.active_generation,
                        node,
                        resize.large_shrink,
                        begin_qpc,
                        tile_timing.duration_ns,
                    );
                if live_shrink {
                    resize.effective_shape = node.shape;
                }
                let plan =
                    launch.handoff(node, resize, tile_timing.start_ns, tile_timing.duration_ns);
                node.plan = Some(plan);
                if live_shrink {
                    self.warm_after_shrink_ns = Some(plan.slide_end_ns.saturating_add(
                        crate::render::compositor::handoff::BASE_TRANSFER_EXTRA_NS,
                    ));
                }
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
            if !commit_ok {
                break;
            }
        }

        if commit_ok && unsafe { self.dev.dcomp.Commit() }.is_ok() {
            timeline.commit_slide_timing(base_timing);
            true
        } else {
            self.diag.record_device_error();
            if strict {
                timeline.cancel();
                self.cancel_and_hide();
                return false;
            }
            self.use_static_fallback();
            false
        }
    }
}

use super::launch::needs_painted_growth;
use super::*;

impl HybridCompositor {
    /// Prepares all affected monitor stages and persistent `WindowNode`s BEFORE
    /// real Win32 bounds or cloaking change.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_transition(
        &mut self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
        workspace_area: Option<Rect>,
        targets: &[TrackTarget],
        hwnd_by_window: &HashMap<WindowId, isize>,
        focused_window: Option<WindowId>,
        kind: TransitionKind,
        divider: bool,
    ) -> bool {
        if self.dev.gpu.check_device_healthy().is_err() {
            self.diag.record_device_error();
            self.cancel_and_hide();
            return false;
        }
        self.pool.expire();
        self.purge_expired_pending_exits(Instant::now());
        self.last_transition_kind = kind;
        self.last_transition_was_divider = divider;
        let interrupted_wait = self.pending_launch.take().is_some();
        self.warm_after_shrink_ns = None;
        let generation = timeline.generation();
        let backend = Win32Backend::new();

        let is_monitor_transfer = workspace_area.is_none()
            && self.stages.len() > 1
            && targets.iter().any(|t| {
                self.stages
                    .iter()
                    .any(|s| s.area.overlaps(t.start.rect) != s.area.overlaps(t.end.rect))
            });
        let recent_transfer = is_monitor_transfer
            && self
                .last_transfer_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(750));
        self.last_transition_was_rapid_transfer = recent_transfer;
        if is_monitor_transfer {
            self.last_transfer_at = Some(Instant::now());
        }
        let recent_same_monitor_reversal = workspace_area.is_none()
            && !divider
            && self
                .last_resize_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(750))
            && detect_same_monitor_reversal(&self.last_resize_windows, targets);
        self.last_transition_was_rapid_reversal = recent_same_monitor_reversal;
        if workspace_area.is_none() && !divider {
            let resized: Vec<(WindowId, Rect, Rect)> = targets
                .iter()
                .filter(|t| {
                    (t.end.rect.width - t.start.rect.width).abs() > 2
                        || (t.end.rect.height - t.start.rect.height).abs() > 2
                })
                .map(|t| (t.window, t.start.rect, t.end.rect))
                .collect();
            if !resized.is_empty() {
                self.last_resize_at = Some(Instant::now());
                self.last_resize_windows = resized;
            }
        }

        let mut any_prepared = false;
        let mut any_needs_snapshot_sync = false;
        let levels = crate::render::compositor::color::hdr_white_levels();
        for stage in &mut self.stages {
            let next_hdr = levels.get(&stage.device_name).copied();
            if stage.scale.hdr_white_level != next_hdr {
                stage.scale.hdr_white_level = next_hdr;
                stage.departure = None;
                self.last_warm_attempt.clear();
            }
        }
        for stage in &mut self.stages {
            let affected = workspace_area.map_or_else(
                || {
                    targets.iter().any(|t| {
                        intersect_rect(t.start.rect, stage.area).is_some()
                            || intersect_rect(t.end.rect, stage.area).is_some()
                    })
                },
                |area| area == stage.area,
            );

            if !affected {
                if (workspace_area.is_none() || !stage.is_workspace_slide)
                    && (stage.visible
                        || stage.has_active_nodes()
                        || stage.departure.is_some()
                        || !stage.pending_reveal_handoffs.is_empty())
                {
                    stage.hide_and_idle_all();
                }
                continue;
            }

            let mut previous_departure = stage.departure.take();
            let stage_had_active = stage.has_active_nodes();
            stage.is_workspace_slide = workspace_area.is_some();
            stage.active_generation = generation;
            stage.static_fallback = false;
            if stage.is_workspace_slide {
                timeline.set_slide_refresh(stage.refresh_hz);
            }

            // Clear tile container child order so we re-attach active tiles in exact z-order
            // (focused window last = on top). Existing WindowNodes stay alive & warm!
            let _ = unsafe { stage.tiles_layer.RemoveAllVisuals() };
            for node in stage.nodes.values_mut() {
                node.attached_to_scene = false;
            }
            stage.nodes.retain(|_, node| !is_dead_popout_node(node));

            let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
            let corner_radius =
                window_corner_radius_px(stage.scale.dpi_x, self.config.rounded_corners);
            let mut attached_count = 0usize;
            let now_instant = Instant::now();

            for &target in targets {
                if !stage.is_workspace_slide && is_popout_target(&target) {
                    let Some(index) = self.pending_exits.iter().position(|exit| {
                        exit.matches(&target, stage.monitor_id, stage.scale, now_instant)
                    }) else {
                        continue;
                    };
                    let exit = self.pending_exits.remove(index);
                    let border_bgra = if focused_window == Some(target.window) {
                        self.config.focused_border_bgra
                    } else {
                        self.config.unfocused_border_bgra
                    };
                    let mut node = match WindowNode::new(
                        target.window,
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        corner_radius,
                        border_bgra,
                    ) {
                        Ok(node) => node,
                        Err(_) => continue,
                    };
                    node.hwnd = 0;
                    node.pid = 0;
                    node.shape = TileTransitionShape::PopOut;
                    node.local_path = None;
                    node.source_dpi = exit.scale.dpi_x;
                    node.engine_hint = ClientEngineHint::Unknown;
                    node.was_uncloaked = true;
                    node.category = TransitionCategory::SmallAdjustment;
                    let start_pose = exit.start_pose.unwrap_or(target.start);
                    let end_pose = if exit.start_pose.is_some() {
                        Pose::exit_popout(start_pose.rect)
                    } else {
                        target.end
                    };
                    let source_frame = start_pose.rect;
                    if node
                        .configure_layers(
                            &self.dev.gpu,
                            &self.dev.dcomp,
                            AuthoritativeContent::SourceSnapshot,
                            Some(exit.source),
                            exit.source_content_size,
                            exit.scale.dpi_x,
                            stage.scale.dpi_x,
                            true,
                            None,
                            None,
                            None,
                            border_bgra,
                            false,
                            stage.area,
                            start_pose,
                            end_pose,
                            source_frame,
                        )
                        .is_err()
                    {
                        continue;
                    }
                    node.sm
                        .apply(NodeEvent::BeginPrepare { generation, now_ns });
                    if unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) }.is_ok() {
                        node.attached_to_scene = true;
                        attached_count += 1;
                        let content_size = exit.source_content_size;
                        stage.nodes.insert(target.window, node);
                        self.diag.begin_transition(
                            generation,
                            target.window,
                            kind,
                            now_ns,
                            true,
                            false,
                        );
                        self.diag.set_transition_context(
                            generation,
                            target.window,
                            stage.monitor_id,
                            None,
                        );
                        self.diag.set_render_strategy(
                            generation,
                            target.window,
                            stage.monitor_id,
                            "PopOutRetained",
                            "RetainedSource",
                            "None",
                            "Skipped",
                            content_size,
                            (0, 0),
                            (1.0, 1.0),
                        );
                        self.diag.set_authoritative_layer(
                            generation,
                            target.window,
                            stage.monitor_id,
                            AuthoritativeContent::SourceSnapshot.as_str(),
                        );
                    }
                    continue;
                }
                let Some(&hwnd) = hwnd_by_window.get(&target.window) else {
                    continue;
                };
                if !stage.is_workspace_slide
                    && !stage.area.overlaps(target.start.rect)
                    && !stage.area.overlaps(target.end.rect)
                {
                    continue;
                }
                let Some(pid) = Win32Backend::current_pid(hwnd) else {
                    continue;
                };
                let raw = Win32Backend::raw_window_rect(hwnd);
                let ext_frame = backend.extended_frame_bounds(hwnd);
                let was_uncloaked = backend.is_uncloaked(hwnd);
                let source_frame = ext_frame
                    .filter(|r| !r.is_empty())
                    .unwrap_or(target.start.rect);

                self.pool.advance_generation(target.window, generation);

                let border_bgra = if focused_window == Some(target.window) {
                    self.config.focused_border_bgra
                } else {
                    self.config.unfocused_border_bgra
                };

                // Reuse persistent WindowNode or allocate once.
                let node = match stage.nodes.entry(target.window) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        match WindowNode::new(
                            target.window,
                            &self.dev.gpu,
                            &self.dev.dcomp,
                            corner_radius,
                            border_bgra,
                        ) {
                            Ok(node) => entry.insert(node),
                            Err(_) => continue,
                        }
                    }
                };
                let was_active = node.sm.is_active();
                let is_interrupted = was_active || stage_had_active || recent_transfer;

                // Compute display-local path for cross-monitor transfers, preserving
                // actual mid-flight pose on interruption.
                let local_path = if !stage.is_workspace_slide && target.native_scale {
                    LocalTransferPath::between(stage.area, target.start.rect, target.end.rect)
                } else {
                    None
                };
                let (mut start_pose, end_pose) = match local_path {
                    Some(mut path) => {
                        if was_active && node.local_path.is_some() {
                            path.start = node.current_pose.rect;
                        }
                        node.local_path = Some(path);
                        (
                            Pose::new(path.start, target.start.alpha),
                            Pose::new(path.end, target.end.alpha),
                        )
                    }
                    None => {
                        node.local_path = None;
                        let timeline_start = timeline
                            .slide_targets()
                            .find(|t| t.window == target.window)
                            .map_or(target.start, |t| t.start);
                        (timeline_start, target.end)
                    }
                };
                if was_active && !stage.is_workspace_slide && local_path.is_none() {
                    // Preserve visual pose on interruption (avoid snapping back to resting rect).
                    if !node.current_pose.rect.is_empty() {
                        start_pose = node.current_pose;
                    }
                }

                let is_enter = local_path.is_some_and(|p| !p.leaving);
                let is_leave = local_path.is_some_and(|p| p.leaving);
                let is_popout = start_pose.alpha > end_pose.alpha
                    && end_pose.alpha == 0
                    && !stage.is_workspace_slide;
                let is_popin = start_pose.alpha < end_pose.alpha && !stage.is_workspace_slide;
                let local_reflow = kind == TransitionKind::ReflowOrSwap
                    && self.config.gpu_surface_cache
                    && was_uncloaked
                    && local_path.is_none()
                    && !divider
                    && !is_popin;
                // The HWND may already have the next layout while the prior
                // image is still visible behind a moving clip.
                let before_cut = node.before_reshape_cut(now_ns) && node.has_reflow_backdrop();
                let retain_source = local_reflow
                    && was_active
                    && node.hwnd == hwnd
                    && node.pid == pid
                    && node.has_source_backing()
                    && (before_cut
                        || (interrupted_wait
                            && node.authoritative == AuthoritativeContent::SourceSnapshot
                            && covers_destination(node.effective_source_span(), start_pose.rect)));
                let source_frame = if retain_source {
                    node.source_frame
                } else {
                    source_frame
                };

                // Check GPU texture pool for a fresh, non-stale cached destination texture
                // AND capture the exact lookup result for diagnostics.
                let needs_hidden_paint =
                    stage.is_workspace_slide && self.pending_hidden_paint.contains(&target.window);
                let mut initial_shape = TileTransitionShape::classify(
                    source_frame,
                    end_pose.rect,
                    is_enter,
                    is_leave,
                    is_popin,
                    is_popout,
                    divider,
                    false,
                );
                if needs_hidden_paint && initial_shape == TileTransitionShape::ConstantSize {
                    initial_shape = TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: false,
                    };
                }
                // Keep the old layout for the first frame of a local reshape.
                let live_move = local_reflow && initial_shape == TileTransitionShape::ConstantSize;
                let defer_destination = (retain_source && before_cut)
                    || (local_reflow
                        && matches!(initial_shape, TileTransitionShape::Reshape { .. }));
                let current_title_hash = if live_move {
                    0
                } else {
                    query_window_title_hash(hwnd)
                };
                let mut cache_age_ms: Option<u64> = None;
                let mut dest_tex_size = (0i32, 0i32);
                let mut cached_dest_bg: Option<[u8; 4]> = None;
                let mut cached_dest_edge_bands = None;
                let (cached_dest, dest_lookup_label) = if !self.config.gpu_surface_cache {
                    (None, CacheMissReason::Disabled.as_str())
                } else if !live_move
                    && !defer_destination
                    && !is_leave
                    && !is_popin
                    && !divider
                    && (!stage.is_workspace_slide || initial_shape.exposes_new_pixels())
                {
                    match self.pool.lookup_detailed(
                        target.window,
                        end_pose.rect.width,
                        end_pose.rect.height,
                        stage.scale,
                        DESTINATION_CACHE_MAX_AGE,
                        current_title_hash,
                    ) {
                        Ok((meta, surf)) => {
                            cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                            dest_tex_size = (meta.content_width as i32, meta.content_height as i32);
                            cached_dest_bg = meta.dominant_bg_bgra;
                            cached_dest_edge_bands = meta.edge_bands;
                            (Some(surf), "Hit")
                        }
                        Err(reason) => (None, reason.as_str()),
                    }
                } else {
                    (None, "Skipped")
                };

                let return_key = ReturnKey {
                    window: target.window,
                    hwnd,
                    pid,
                    title: current_title_hash,
                    epoch: self.pool.content_epoch(target.window),
                    size: (end_pose.rect.width, end_pose.rect.height),
                    dpi: stage.scale.dpi_x,
                };
                let workspace_return = kind == TransitionKind::MoveAndFollow
                    && local_path.is_none()
                    && !is_popin
                    && !divider
                    && end_pose.rect.width >= source_frame.width
                    && end_pose.rect.height >= source_frame.height;
                let returned = if (is_enter || workspace_return)
                    && cached_dest.is_none()
                    && was_uncloaked
                    && let Some(departure) = &mut previous_departure
                    && let Some(image) = departure.take_return(return_key, node)
                {
                    cache_age_ms = Some(departure.captured_at.elapsed().as_millis() as u64);
                    Some(image)
                } else {
                    None
                };
                let has_destination = cached_dest.is_some() || returned.is_some();
                let mut shape = if has_destination {
                    TileTransitionShape::classify(
                        source_frame,
                        end_pose.rect,
                        is_enter,
                        is_leave,
                        is_popin,
                        is_popout,
                        divider,
                        true,
                    )
                } else {
                    initial_shape
                };
                let source_dpi = source_surface_dpi(
                    HWND(hwnd as *mut _),
                    stage.scale.dpi_x,
                    local_path.is_none()
                        && stage.area.overlaps(source_frame)
                        && stage.area.overlaps(end_pose.rect),
                );
                let engine_hint = query_client_engine_hint(hwnd);
                // A restored sibling can be shrinking too. Preserve its true
                // shape only for a local, cold Chromium split. Growth, DPI
                // changes and transfers still require repaint protection.
                let cold_split = self.last_transition_kind == TransitionKind::MoveAndFollow
                    && shape == TileTransitionShape::Shrink
                    && cached_dest.is_none()
                    && source_dpi == stage.scale.dpi_x
                    && engine_hint == ClientEngineHint::ChromiumElectron
                    && (source_frame.width.saturating_sub(end_pose.rect.width) > 300
                        || source_frame.height.saturating_sub(end_pose.rect.height) > 300);
                let workspace_hidden_resize = stage.is_workspace_slide
                    && (needs_hidden_paint
                        || (!was_uncloaked
                            && restore_resizes_client(
                                source_frame,
                                end_pose.rect,
                                source_dpi == stage.scale.dpi_x,
                            )));
                if (workspace_hidden_resize
                    || (!was_uncloaked
                        && !stage.is_workspace_slide
                        && restore_resizes_client(
                            source_frame,
                            end_pose.rect,
                            local_path.is_none() && source_dpi == stage.scale.dpi_x,
                        )))
                    && !cold_split
                {
                    shape = TileTransitionShape::Grow {
                        cached_dest: cached_dest.is_some(),
                        is_divider: false,
                    };
                }
                let reuse_live = live_move
                    && was_active
                    && node.shape == TileTransitionShape::ConstantSize
                    && node.authoritative == AuthoritativeContent::LiveWindow
                    && node.hwnd == hwnd
                    && node.pid == pid
                    && node.source_dpi == source_dpi
                    && node.source_frame.width.max(node.end_pose.rect.width)
                        == source_frame.width.max(end_pose.rect.width)
                    && node.source_frame.height.max(node.end_pose.rect.height)
                        == source_frame.height.max(end_pose.rect.height);
                // Preserve unfinished repaint protection if a workspace switch
                // interrupts a still-unvalidated growing/reshaping tile.
                if was_active
                    && stage.is_workspace_slide
                    && !shape.exposes_new_pixels()
                    && (node.shape.exposes_new_pixels()
                        || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                    && node.validated_reason.is_none()
                {
                    self.pending_hidden_paint.insert(target.window);
                }
                node.hwnd = hwnd;
                node.pid = pid;
                node.shape = shape;
                node.source_dpi = source_dpi;
                node.engine_hint = engine_hint;
                node.was_uncloaked = was_uncloaked;

                // Drive explicit state machine
                let ev = if was_active {
                    NodeEvent::Retarget {
                        new_generation: generation,
                        now_ns,
                        current_pose: start_pose,
                    }
                } else {
                    NodeEvent::BeginPrepare { generation, now_ns }
                };
                node.sm.apply(ev);
                // Handoff deadlines belong to the old generation. A workspace
                // slide has no after_placement pass to replace a stale resize plan.
                node.plan = None;

                // Reuse the image still on screen when another command interrupts a resize.
                if (divider || (retain_source && cached_dest.is_none()))
                    && was_active
                    && node.has_source_backing()
                    && node
                        .retarget_source_poses(
                            &self.dev.gpu,
                            &self.dev.dcomp,
                            border_bgra,
                            stage.area,
                            start_pose,
                            end_pose,
                        )
                        .is_ok()
                {
                    if retain_source && node.preserve_source_edges().is_err() {
                        self.cancel_and_hide();
                        return false;
                    }
                    if unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) }.is_ok() {
                        node.attached_to_scene = true;
                        attached_count += 1;
                    }
                    self.diag
                        .begin_transition(generation, target.window, kind, now_ns, true, true);
                    self.diag.set_transition_context(
                        generation,
                        target.window,
                        stage.monitor_id,
                        cache_age_ms,
                    );
                    self.diag.set_render_strategy(
                        generation,
                        target.window,
                        stage.monitor_id,
                        if divider {
                            "DividerFastRetarget"
                        } else {
                            "ReflowRetarget"
                        },
                        "RetainedSource",
                        "None",
                        dest_lookup_label,
                        node.source_content_size,
                        (0, 0),
                        crate::render::compositor::window_node::compute_source_content_scale(
                            node.source_backing_dpi,
                            node.target_dpi,
                        ),
                    );
                    continue;
                }

                let (mut bg_hint, mut edge_bands_hint, _) =
                    self.pool.window_appearance_hint(target.window);

                // Single-authoritative-content selection:
                // At any visible instant, a WindowNode displays AT MOST ONE application
                // layout texture — NEVER pasting a narrow source layout on top of a wider
                // destination layout (eliminates duplicated controls, double buttons, and
                // internal seams on both same-monitor and mixed-DPI transitions!).
                //
                // 1. Warm cache (`cached_dest = Some`, fresh, matching title_hash & content_epoch):
                //    For Grow, Reshape, and MonitorEnter, use `cached_dest` as the SOLE
                //    authoritative texture (`AuthoritativeContent::CachedDestination`,
                //    strict 1.00x1.00 scale) inside the animated rounded clip.
                // 2. Pure Shrink: retain the complete wider `SourceSnapshot` (`1.00x1.00`)
                //    clipping smoothly until landed, then atomically cut to destination.
                // 3. Cold/stale cache (`cached_dest = None`): keep `SourceSnapshot` at
                //    strict 1.00x1.00 (or uniform DPI scale on mixed-DPI) over Layer 0
                //    `SafeEdgeBands`, then atomically replace it as a single complete unit
                //    the instant the first valid provisional or confirmed destination frame arrives.
                let mut source_backing: Option<StillSource> = None;
                let mut source_backing_kind: &'static str = "None";
                let mut source_content_size = (source_frame.width, source_frame.height);
                let mut source_backing_dpi = if source_dpi != 0 {
                    source_dpi
                } else {
                    stage.scale.dpi_x
                };
                let mut source_covers_end = false;
                let mut authoritative_content = AuthoritativeContent::None;
                let mut needs_sync = false;
                let mut cache_hit = has_destination;

                let pad_l = raw.map_or(0, |r| (source_frame.x - r.x).max(0));
                let pad_t = raw.map_or(0, |r| (source_frame.y - r.y).max(0));

                let src_ar = source_frame.width.max(1) as f32 / source_frame.height.max(1) as f32;
                let end_ar = end_pose.rect.width.max(1) as f32 / end_pose.rect.height.max(1) as f32;
                let extreme_aspect = (src_ar / end_ar).max(end_ar / src_ar) >= 2.2;
                let dpi_differs = source_dpi != 0 && source_dpi != stage.scale.dpi_x;

                let use_cached_dest_as_authoritative = cached_dest.is_some()
                    && (!was_uncloaked
                        || matches!(
                            shape,
                            TileTransitionShape::Grow { .. }
                                | TileTransitionShape::Reshape { .. }
                                | TileTransitionShape::MonitorEnter { .. }
                        ));

                let destination = returned.or_else(|| {
                    cached_dest
                        .filter(|_| use_cached_dest_as_authoritative)
                        .map(StillSource::GpuSurface)
                });
                if let Some(dest) = destination {
                    source_backing_kind = match dest {
                        StillSource::GpuSurface(_) => "CachedDest",
                        StillSource::DwmFrozen { .. } => "FrozenReturn",
                    };
                    source_backing = Some(dest);
                    source_content_size = (end_pose.rect.width, end_pose.rect.height);
                    source_backing_dpi = stage.scale.dpi_x;
                    source_covers_end = true;
                    authoritative_content = AuthoritativeContent::CachedDestination;
                    if cached_dest_bg.is_some() {
                        bg_hint = cached_dest_bg;
                    }
                    if cached_dest_edge_bands.is_some() {
                        edge_bands_hint = cached_dest_edge_bands;
                    }
                } else if !matches!(
                    shape,
                    TileTransitionShape::ConstantSize | TileTransitionShape::PopIn
                ) {
                    // On extreme cross-aspect mixed-DPI Enter (e.g. a narrow 320px portrait
                    // sliver returning to a 2729px landscape monitor), prefer a fresh
                    // non-stale target-DPI aspect-matched surface when available.
                    let aspect_match = if self.config.gpu_surface_cache
                        && !divider
                        && is_enter
                        && dpi_differs
                        && extreme_aspect
                    {
                        self.pool.best_aspect_match(
                            target.window,
                            end_pose.rect.width,
                            end_pose.rect.height,
                            stage.scale,
                            DESTINATION_CACHE_MAX_AGE,
                        )
                    } else {
                        None
                    };
                    if let Some((meta, surf)) = aspect_match {
                        let cand_ar =
                            meta.content_width.max(1) as f32 / meta.content_height.max(1) as f32;
                        let cand_diff = (cand_ar / end_ar).max(end_ar / cand_ar);
                        let src_diff = (src_ar / end_ar).max(end_ar / src_ar);
                        let title_ok = current_title_hash == 0
                            || meta.title_hash == 0
                            || meta.title_hash == current_title_hash;
                        let same_target_dpi = meta.scale.dpi_x == stage.scale.dpi_x;
                        let (src_sx, src_sy) =
                            compute_source_content_scale(source_dpi, stage.scale.dpi_x);
                        let src_eff_w = ((source_frame.width.max(1) as f32) * src_sx)
                            .min(end_pose.rect.width.max(1) as f32);
                        let src_eff_h = ((source_frame.height.max(1) as f32) * src_sy)
                            .min(end_pose.rect.height.max(1) as f32);
                        let cand_eff_w = (meta.content_width.max(1) as f32)
                            .min(end_pose.rect.width.max(1) as f32);
                        let cand_eff_h = (meta.content_height.max(1) as f32)
                            .min(end_pose.rect.height.max(1) as f32);
                        let covers_more = cand_eff_w * cand_eff_h > src_eff_w * src_eff_h
                            && cand_eff_w + 4.0 >= src_eff_w;
                        if title_ok && same_target_dpi && covers_more && cand_diff * 1.25 < src_diff
                        {
                            source_backing = Some(StillSource::GpuSurface(surf));
                            source_backing_kind = "AspectCache";
                            source_content_size =
                                (meta.content_width as i32, meta.content_height as i32);
                            source_backing_dpi = meta.scale.dpi_x;
                            authoritative_content = AuthoritativeContent::SourceSnapshot;
                            cache_hit = true;
                            cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                        }
                    }

                    if source_backing.is_none() {
                        // Try very fresh (< 2s) non-stale GPU snapshot of source_frame to
                        // skip WaitForCommitCompletion while guaranteeing current content!
                        let lookup_dpi = if source_dpi != 0 {
                            source_dpi
                        } else {
                            stage.scale.dpi_x
                        };
                        let source_max_age = if !was_uncloaked {
                            DEFAULT_POOL_TTL
                        } else if stage.is_workspace_slide {
                            DESTINATION_CACHE_MAX_AGE
                        } else {
                            SOURCE_MAX_AGE
                        };
                        if self.config.gpu_surface_cache
                            && !divider
                            && let Ok((meta, src_surf)) = self.pool.lookup_detailed(
                                target.window,
                                source_frame.width,
                                source_frame.height,
                                SnapshotScale {
                                    dpi_x: lookup_dpi,
                                    hdr_white_level: stage.scale.hdr_white_level,
                                },
                                source_max_age,
                                current_title_hash,
                            )
                        {
                            source_backing = Some(StillSource::GpuSurface(src_surf));
                            source_backing_kind = "GpuSource";
                            source_content_size =
                                (meta.content_width as i32, meta.content_height as i32);
                            source_backing_dpi = meta.scale.dpi_x;
                            authoritative_content = AuthoritativeContent::SourceSnapshot;
                            cache_hit = true;
                            cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                        } else if was_uncloaked
                            && let Ok((vis, thumb)) = self.dev.create_shared_thumbnail(
                                dest_hwnd,
                                HWND(hwnd as *mut _),
                                Rect::new(pad_l, pad_t, source_frame.width, source_frame.height),
                                source_frame.width,
                                source_frame.height,
                                true,
                            )
                        {
                            source_backing = Some(StillSource::DwmFrozen {
                                visual: vis,
                                _thumb: thumb,
                            });
                            source_backing_kind = "DwmFrozen";
                            source_content_size = (source_frame.width, source_frame.height);
                            source_backing_dpi = lookup_dpi;
                            authoritative_content = AuthoritativeContent::SourceSnapshot;
                            needs_sync = true;
                            if self.config.gpu_surface_cache
                                && (is_leave
                                    || (kind == TransitionKind::MoveAndFollow
                                        && shape == TileTransitionShape::Shrink))
                                && !was_active
                                && source_dpi == stage.scale.dpi_x
                                && current_title_hash != 0
                                && engine_hint == ClientEngineHint::ChromiumElectron
                            {
                                stage.departure = Some(Departure {
                                    key: ReturnKey {
                                        size: source_content_size,
                                        ..return_key
                                    },
                                    captured_at: Instant::now(),
                                    thumbnail: None,
                                });
                            }
                        } else if self.config.gpu_surface_cache
                            && let Some((meta, lkg)) = self.pool.best_aspect_match(
                                target.window,
                                end_pose.rect.width,
                                end_pose.rect.height,
                                stage.scale,
                                DESTINATION_CACHE_MAX_AGE,
                            )
                            && (current_title_hash == 0
                                || meta.title_hash == 0
                                || meta.title_hash == current_title_hash)
                        {
                            source_backing = Some(StillSource::GpuSurface(lkg));
                            source_backing_kind = "AspectCache";
                            source_content_size =
                                (meta.content_width as i32, meta.content_height as i32);
                            source_backing_dpi = meta.scale.dpi_x;
                            authoritative_content = AuthoritativeContent::SourceSnapshot;
                            cache_hit = true;
                            cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                        }
                    }
                }

                // A growing tile with a frozen source switches directly to the
                // captured destination. Only shrinking tiles use a live cut.
                let covered_growth = workspace_return
                    && source_backing.is_some()
                    && matches!(shape, TileTransitionShape::Grow { .. });
                let live_visual = if reuse_live
                    && node
                        .live
                        .as_ref()
                        .is_some_and(|live| live.origin == (pad_l, pad_t))
                {
                    node.live.take()
                } else if !(is_leave
                    || divider
                    || covered_growth
                    || local_reflow && shape.exposes_new_pixels())
                {
                    let live_w = if matches!(
                        shape,
                        TileTransitionShape::ConstantSize | TileTransitionShape::PopIn
                    ) {
                        source_frame.width.max(end_pose.rect.width)
                    } else {
                        end_pose.rect.width
                    };
                    let live_h = if matches!(
                        shape,
                        TileTransitionShape::ConstantSize | TileTransitionShape::PopIn
                    ) {
                        source_frame.height.max(end_pose.rect.height)
                    } else {
                        end_pose.rect.height
                    };
                    self.dev
                        .create_shared_thumbnail(
                            dest_hwnd,
                            HWND(hwnd as *mut _),
                            Rect::new(pad_l, pad_t, live_w, live_h),
                            live_w,
                            live_h,
                            false,
                        )
                        .ok()
                        .map(|(visual, thumb)| LiveThumbVisual {
                            hwnd,
                            visual,
                            _thumb: thumb,
                            origin: (pad_l, pad_t),
                        })
                } else {
                    None
                };

                // Guard against publishing an empty preview tile when shared-thumbnail
                // creation fails on a ConstantSize/PopIn/MonitorLeave move with no backing.
                if local_reflow && shape.exposes_new_pixels() && source_backing.is_none() {
                    self.cancel_and_hide();
                    return false;
                }
                if source_backing.is_none()
                    && live_visual.is_none()
                    && !(stage.is_workspace_slide && shape.exposes_new_pixels())
                {
                    node.reset_to_idle();
                    node.sm.apply(NodeEvent::Recover {
                        reason: RecoveryReason::EmergencyStop,
                    });
                    node.sm.apply(NodeEvent::RecoveryComplete);
                    continue;
                }

                // Show animated border overlay on Grow, Shrink, Reshape, Divider, or Enter
                // so moving right/bottom edges always keep consistent focused/unfocused borders!
                let show_border = matches!(
                    shape,
                    TileTransitionShape::Grow { .. }
                        | TileTransitionShape::Shrink
                        | TileTransitionShape::Reshape { .. }
                        | TileTransitionShape::MonitorEnter { .. }
                );

                // Single-authoritative-content invariant: never paste a second destination
                // layout behind `source_layer`. Layer 0 shows seam-matched SafeEdgeBands
                // only for cold/shrinking gutters.
                let dest_backing_kind: &'static str = if source_covers_end {
                    "AuthoritativeDest"
                } else if shape.exposes_new_pixels() {
                    if edge_bands_hint.is_some() {
                        "SafeBands"
                    } else {
                        "SolidBackdrop"
                    }
                } else {
                    "None"
                };

                node.needs_snapshot_sync = needs_sync;
                any_needs_snapshot_sync |= needs_sync;

                if node
                    .configure_layers(
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        authoritative_content,
                        source_backing,
                        source_content_size,
                        source_backing_dpi,
                        stage.scale.dpi_x,
                        source_covers_end,
                        live_visual,
                        bg_hint,
                        edge_bands_hint,
                        border_bgra,
                        show_border,
                        stage.area,
                        start_pose,
                        end_pose,
                        source_frame,
                    )
                    .is_err()
                {
                    node.reset_to_idle();
                    continue;
                }

                if self.config.gpu_surface_cache
                    && timeline.resize_timing().is_some()
                    && ((local_reflow && node.shape.exposes_new_pixels())
                        || (timeline.is_fresh_start()
                            && needs_painted_growth(kind, timeline, node)))
                    && node.preserve_source_edges().is_err()
                {
                    self.diag.record_device_error();
                    self.cancel_and_hide();
                    return false;
                }
                let applied_scale = node.applied_source_scale();
                let render_strategy: &'static str = match shape {
                    TileTransitionShape::ConstantSize
                    | TileTransitionShape::PopIn
                    | TileTransitionShape::PopOut
                    | TileTransitionShape::MonitorLeave => "DirectLive",
                    TileTransitionShape::Shrink => "NativeCropShrink",
                    TileTransitionShape::Grow { .. }
                    | TileTransitionShape::Reshape { .. }
                    | TileTransitionShape::MonitorEnter { .. } => {
                        if (applied_scale.0 - 1.0).abs() > 1e-3 {
                            "UniformDpiSource"
                        } else if node.is_showing_cached_destination() {
                            "SingleAuthDestClip"
                        } else {
                            "SingleAuthSourceBands"
                        }
                    }
                };

                if unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) }.is_ok() {
                    node.attached_to_scene = true;
                    attached_count += 1;
                }

                self.diag.begin_transition(
                    generation,
                    target.window,
                    kind,
                    now_ns,
                    cache_hit,
                    is_interrupted,
                );
                self.diag.set_transition_context(
                    generation,
                    target.window,
                    stage.monitor_id,
                    cache_age_ms,
                );
                self.diag.set_render_strategy(
                    generation,
                    target.window,
                    stage.monitor_id,
                    render_strategy,
                    source_backing_kind,
                    dest_backing_kind,
                    dest_lookup_label,
                    source_content_size,
                    dest_tex_size,
                    applied_scale,
                );
                self.diag.set_authoritative_layer(
                    generation,
                    target.window,
                    stage.monitor_id,
                    node.authoritative.as_str(),
                );
            }

            if let Some(fw) = focused_window
                && let Some(node) = stage.nodes.get(&fw)
                && node.attached_to_scene
            {
                let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                let _ = unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) };
            }

            // Idle any nodes on this stage that are no longer part of this transition.
            for node in stage.nodes.values_mut() {
                if !node.attached_to_scene && node.sm.is_active() {
                    node.reset_to_idle();
                    node.sm.apply(NodeEvent::Recover {
                        reason: RecoveryReason::EmergencyStop,
                    });
                    node.sm.apply(NodeEvent::RecoveryComplete);
                }
            }

            if attached_count > 0 {
                any_prepared = true;
            } else {
                stage.hide_and_idle_all();
            }
        }

        if !any_prepared {
            return false;
        }

        // Single atomic device-wide commit for initial poses across ALL monitors!
        if unsafe { self.dev.dcomp.Commit() }.is_err() {
            self.diag.record_device_error();
            self.cancel_and_hide();
            return false;
        }

        // The hidden stage's last commit has wallpaper but no tiles.
        // Even cache hits need the new tree latched before ShowWindow.
        let workspace_needs_latch = kind == TransitionKind::WorkspaceSwitch
            && self.stages.iter().any(|s| {
                s.is_workspace_slide
                    && s.active_generation == generation
                    && s.nodes
                        .values()
                        .any(|n| n.attached_to_scene && n.shape.exposes_new_pixels())
            });
        if (matches!(
            kind,
            TransitionKind::ReflowOrSwap
                | TransitionKind::MonitorTransfer
                | TransitionKind::MoveAndFollow
        ) && !divider
            && self
                .stages
                .iter()
                .any(|s| !s.visible && s.nodes.values().any(|n| n.attached_to_scene)))
            || workspace_needs_latch
        {
            if unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_err() {
                self.diag.record_device_error();
                self.cancel_and_hide();
                return false;
            }
            any_needs_snapshot_sync = false;
        }

        // Show all affected overlay surfaces (below Caelestia Shell) BEFORE SetWindowPos.
        for stage in &mut self.stages {
            if stage.active_generation == generation && stage.has_active_nodes() {
                stage.show_below_caelestia();
                for node in stage.nodes.values() {
                    if node.sm.is_active() {
                        self.diag
                            .mark_first_visible(generation, node.window, now_ns);
                    }
                }
            }
        }

        // Other cold thumbnails still have to latch before SetWindowPos.
        if any_needs_snapshot_sync && workspace_area.is_none() {
            let _ = unsafe { self.dev.dcomp.WaitForCommitCompletion() };
        }

        // For workspace slides, commit GPU slide/fade animations immediately now.
        if let Some(area) = workspace_area {
            self.commit_workspace_slide_animations(timeline, area);
        }

        true
    }
}

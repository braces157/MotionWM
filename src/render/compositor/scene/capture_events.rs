use super::*;

impl HybridCompositor {
    /// Processes an asynchronous event from [`HybridCaptureManager`].
    /// Returns the captured D3D11 texture for recycling if this frame was its
    /// sole remaining owner.
    pub fn on_capture_event(
        &mut self,
        event: CaptureEvent,
        captured: Option<ValidatedGpuFrame>,
        now_ns: u64,
    ) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        self.on_capture_event_inner(event, captured.as_ref(), now_ns);
        captured.and_then(ValidatedGpuFrame::into_unique_texture)
    }

    fn on_capture_event_inner(
        &mut self,
        event: CaptureEvent,
        captured: Option<&ValidatedGpuFrame>,
        now_ns: u64,
    ) {
        let event_monitor_id = match event {
            CaptureEvent::FrameRejected { monitor_id, .. }
            | CaptureEvent::ProvisionalFrame { monitor_id, .. }
            | CaptureEvent::ReadinessRevoked { monitor_id, .. }
            | CaptureEvent::FrameReady { monitor_id, .. } => monitor_id,
            CaptureEvent::CacheSnapshotReady { monitor_id, .. } => monitor_id,
        };
        let captured = captured.filter(|frame| {
            frame.monitor_id == event_monitor_id
                && self
                    .stages
                    .get(event_monitor_id as usize)
                    .is_some_and(|stage| frame.capture_scale == stage.scale)
        });
        match event {
            CaptureEvent::FrameRejected {
                generation,
                window,
                monitor_id,
                reason,
            } => {
                self.diag
                    .record_rejection_on_monitor(generation, window, Some(monitor_id), reason);
            }
            CaptureEvent::ProvisionalFrame {
                generation,
                window,
                monitor_id,
                dominant_bg_bgra,
                edge_bands,
                interior_edge_density,
                content_hash,
                frame_ns: _,
                frame_seq,
                frame_token: _,
                exposed_cells,
                readback_slot,
            } => {
                self.diag
                    .mark_provisional_frame(generation, window, monitor_id, now_ns, frame_seq);
                let target_stage_idx = {
                    let candidates: Vec<(u32, u64, bool, TileTransitionShape)> = self
                        .stages
                        .iter()
                        .map(|s| {
                            let (active, shape) = s
                                .nodes
                                .get(&window)
                                .map_or((false, TileTransitionShape::ConstantSize), |n| {
                                    (n.sm.is_active(), n.shape)
                                });
                            (s.monitor_id, s.active_generation, active, shape)
                        })
                        .collect();
                    select_capture_target_stage(&candidates, monitor_id, generation)
                };
                if target_stage_idx.is_some_and(|idx| {
                    let stage = &self.stages[idx];
                    stage.nodes.get(&window).is_some_and(|n| {
                        keep_arrival_preview(
                            self.last_transition_kind,
                            n.local_path,
                            n.shape,
                            n.engine_hint,
                            n.authoritative,
                        )
                    })
                }) {
                    self.diag.record_validation_detail(
                        generation,
                        window,
                        monitor_id,
                        exposed_cells,
                        readback_slot,
                        None,
                    );
                    return;
                }
                self.pool.update_window_appearance(
                    window,
                    dominant_bg_bgra,
                    edge_bands,
                    interior_edge_density,
                );
                // Unconfirmed textures can fill a cold preview but never enter the cache.
                let wants_provisional_surface = target_stage_idx
                    .and_then(|idx| self.stages.get(idx))
                    .and_then(|s| s.nodes.get(&window))
                    .is_some_and(|n| {
                        if !n.sm.is_active()
                            || (n.shape == TileTransitionShape::Shrink
                                && n.is_showing_cached_destination())
                        {
                            return false;
                        }
                        let needs_dest = n.shape.exposes_new_pixels()
                            || n.plan.is_some_and(|p| p.wait_reason.is_some());
                        if !needs_dest {
                            return false;
                        }
                        // Replace cold SourceSnapshot immediately (even while sliding!) or
                        // refresh live destination once already displaying Validated/Cached.
                        (!n.has_validated_gpu_surface && n.staged_shrink.is_none())
                            || n.last_content_hash != Some(content_hash)
                    });
                let mut uploaded_surface = None;
                let mut prov_tex_size = (0i32, 0i32);
                let mut upload_ok: Option<bool> = None;
                if wants_provisional_surface
                    && self.config.gpu_surface_cache
                    && let Some(frame) = captured
                    && frame.generation == generation
                    && frame.monitor_id == monitor_id
                    && let Some(stage_idx) = target_stage_idx
                {
                    let s = &self.stages[stage_idx];
                    if let Some(n) = s.nodes.get(&window) {
                        if let Ok(surf) = self.pool.create_provisional_surface(
                            &self.dev.gpu,
                            &self.dev.dcomp,
                            n.end_pose.rect,
                            &frame.texture,
                            frame.width,
                            frame.height,
                        ) {
                            prov_tex_size = (frame.width as i32, frame.height as i32);
                            uploaded_surface = Some(surf);
                            upload_ok = Some(true);
                        } else {
                            upload_ok = Some(false);
                        }
                    }
                }
                self.diag.record_validation_detail(
                    generation,
                    window,
                    monitor_id,
                    exposed_cells,
                    readback_slot,
                    upload_ok,
                );
                let mut dirty = false;
                if let Some(stage_idx) = target_stage_idx
                    && let Some(stage) = self.stages.get_mut(stage_idx)
                    && let Some(node) = stage.nodes.get_mut(&window)
                    && node.sm.is_active()
                {
                    node.last_content_hash = Some(content_hash);
                    if let Some(bg) = dominant_bg_bgra {
                        dirty |= matches!(node.set_backdrop_color(&self.dev.gpu, bg), Ok(true));
                    }
                    if let Some(bands) = edge_bands {
                        dirty |= matches!(node.set_edge_bands(&self.dev.gpu, bands), Ok(true));
                    }
                    if let Some(pending) = self
                        .pending_launch
                        .as_mut()
                        .filter(|p| p.generation == generation)
                    {
                        if let Some(surf) = uploaded_surface {
                            let key = (stage.monitor_id, window);
                            let full_coverage = pending.mode == LaunchMode::Normal
                                || covers_destination(prov_tex_size, node.end_pose.rect);
                            if full_coverage
                                && (pending.waiting_windows.contains(&key)
                                    || (pending.staged_surfaces.contains_key(&key)
                                        && node.validated_reason.is_none()))
                            {
                                pending.staged_surfaces.insert(key, (surf, prov_tex_size));
                                pending.waiting_windows.retain(|&k| k != key);
                            }
                        }
                    } else if let Some(ref surf) = uploaded_surface
                        && (node.shape.exposes_new_pixels()
                            || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                    {
                        let in_wait = matches!(
                            node.sm.state(),
                            WindowCompositorState::WaitingForNativeFrame { .. }
                        );
                        if plan_atomic_destination_replacement(node.shape, in_wait).is_none() {
                            node.staged_shrink = Some((surf.clone(), prov_tex_size));
                        } else if node
                            .present_validated_gpu_surface(surf.clone(), prov_tex_size)
                            .is_ok()
                        {
                            self.diag.mark_dest_replaced(
                                generation,
                                window,
                                monitor_id,
                                now_ns,
                                prov_tex_size,
                            );
                            self.diag.set_authoritative_layer(
                                generation,
                                window,
                                monitor_id,
                                node.authoritative.as_str(),
                            );
                            dirty = true;
                        }
                    }
                }
                if dirty {
                    let _ = unsafe { self.dev.dcomp.Commit() };
                }
            }
            CaptureEvent::ReadinessRevoked {
                generation,
                window,
                monitor_id,
                frame_seq,
                reason,
            } => {
                self.diag
                    .record_revocation(generation, window, monitor_id, frame_seq, reason);
                let target_stage_idx = {
                    let candidates: Vec<(u32, u64, bool, TileTransitionShape)> = self
                        .stages
                        .iter()
                        .map(|s| {
                            let pending_reveal = s.visible
                                && s.pending_reveal_handoffs
                                    .iter()
                                    .any(|&(g, w)| g == generation && w == window);
                            let (active, shape) = s
                                .nodes
                                .get(&window)
                                .map_or((false, TileTransitionShape::ConstantSize), |n| {
                                    (n.sm.is_active() || pending_reveal, n.shape)
                                });
                            (s.monitor_id, s.active_generation, active, shape)
                        })
                        .collect();
                    select_capture_target_stage(&candidates, monitor_id, generation)
                };
                if let Some(stage_idx) = target_stage_idx
                    && let Some(stage) = self.stages.get_mut(stage_idx)
                    && let Some(node) = stage.nodes.get_mut(&window)
                {
                    let was_pending_reveal = stage
                        .pending_reveal_handoffs
                        .iter()
                        .any(|&(g, w)| g == generation && w == window);
                    if node.sm.is_active() || was_pending_reveal {
                        // Revoke handoff authorization while keeping any already-visible
                        // Layer 4 GPU texture on screen; discard unpresented pending_launch
                        // staged surfaces so launch never installs a revoked texture.
                        node.validated_ready_at_ns = None;
                        node.validated_reason = None;
                        node.staged_shrink = None;
                        if let Some(pending) = self
                            .pending_launch
                            .as_mut()
                            .filter(|p| p.generation == generation)
                        {
                            let key = (stage.monitor_id, window);
                            pending.staged_surfaces.remove(&key);
                            if pending.required_wait_keys.contains(&key)
                                && !pending.waiting_windows.contains(&key)
                            {
                                pending.waiting_windows.push(key);
                            }
                        }
                        if was_pending_reveal {
                            stage
                                .pending_reveal_handoffs
                                .retain(|&(g, w)| !(g == generation && w == window));
                            let (slide_end_ns, hard_deadline_ns, wait_reason) = node
                                    .plan
                                    .map_or(
                                        (
                                            now_ns,
                                            now_ns.saturating_add(480_000_000),
                                            crate::render::compositor::state::WaitReason::ExposedRegionPaint,
                                        ),
                                        |p| {
                                            (
                                                p.slide_end_ns,
                                                p.hard_deadline_ns
                                                    .max(now_ns.saturating_add(64_000_000)),
                                                p.wait_reason.unwrap_or(
                                                    crate::render::compositor::state::WaitReason::ExposedRegionPaint,
                                                ),
                                            )
                                        },
                                    );
                            node.sm.rearm_wait_after_revoke(
                                generation,
                                slide_end_ns,
                                hard_deadline_ns,
                                wait_reason,
                            );
                        } else {
                            node.sm.apply(NodeEvent::RevokeReadiness { generation });
                        }
                        if self.config.diagnostics {
                            eprintln!(
                                "[hybrid] revoke gen={generation} win={} mon={monitor_id} seq={frame_seq} reason={reason:?}",
                                window.0
                            );
                        }
                    }
                }
            }
            CaptureEvent::CacheSnapshotReady {
                window,
                content_epoch,
                hwnd,
                pid,
                monitor_id,
                dpi_x,
                width,
                height,
                frame_seq: _,
                frame_token: _,
                dominant_bg_bgra,
                edge_bands,
                interior_edge_density,
                content_hash,
            } => {
                if !self.config.gpu_surface_cache
                    || self.is_visible()
                    || content_epoch != self.pool.content_epoch(window)
                {
                    return;
                }
                let Some(frame) = captured else {
                    return;
                };
                let backend = Win32Backend::new();
                let Some(ext) = backend.extended_frame_bounds(hwnd) else {
                    return;
                };
                if !backend.is_uncloaked(hwnd)
                    || (ext.width as u32).abs_diff(width) > 2
                    || (ext.height as u32).abs_diff(height) > 2
                {
                    return;
                }
                let Some(stage) = self.stages.get(monitor_id as usize) else {
                    return;
                };
                if stage.scale.dpi_x != dpi_x || frame.monitor_id != monitor_id {
                    return;
                }
                let scale = stage.scale;
                let title_hash = query_window_title_hash(hwnd);
                self.pool.check_content_drift_and_bump_epoch(
                    window,
                    frame.width,
                    frame.height,
                    scale,
                    title_hash,
                    dominant_bg_bgra,
                    interior_edge_density,
                );
                if !self
                    .pool
                    .can_admit_cache_only(window, frame.width, frame.height, scale)
                {
                    return;
                }
                let raw_bounds = Win32Backend::raw_window_rect(hwnd).unwrap_or(ext);
                let min_gen = self.pool.min_generation(window);
                if self
                    .pool
                    .upload_validated(
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        window,
                        hwnd,
                        pid,
                        monitor_id,
                        scale,
                        raw_bounds,
                        ext,
                        &frame.texture,
                        frame.width,
                        frame.height,
                        frame.frame_qpc_100ns,
                        min_gen,
                        dominant_bg_bgra,
                        edge_bands,
                        Some(interior_edge_density),
                        Some(frame.dark_band_mask),
                        content_hash,
                        title_hash,
                    )
                    .is_ok()
                {
                    let _ = unsafe { self.dev.dcomp.Commit() };
                    self.idle_gpu_trim_due = Some(Instant::now() + Duration::from_secs(5));
                }
                self.diag.update_resources(self.pool.stats().total_bytes, 0);
            }
            CaptureEvent::FrameReady {
                generation,
                window,
                monitor_id,
                dominant_bg_bgra,
                edge_bands,
                interior_edge_density,
                content_hash,
                frame_ns,
                capture_startup_us,
                saw_transient: _,
                exposed_cells,
                readback_slot,
                frame_seq,
                frame_token: _,
                newest_received_seq,
                client_paint_ms,
                reason,
            } => {
                let is_bounds_fallback = reason == HandoffReason::BoundsFallback;
                if !is_bounds_fallback {
                    self.diag.mark_confirmed_repaint_on_monitor(
                        generation,
                        window,
                        Some(monitor_id),
                        now_ns,
                        capture_startup_us,
                    );
                    self.diag.record_frame_sequence(
                        generation,
                        window,
                        monitor_id,
                        frame_seq,
                        newest_received_seq,
                        client_paint_ms,
                    );
                    self.pool.update_window_appearance(
                        window,
                        dominant_bg_bgra,
                        edge_bands,
                        interior_edge_density,
                    );
                }

                // Route strictly to the destination monitor stage that owns this capture
                // target (never a departing MonitorLeave stage on another display).
                let target_stage_idx = {
                    let candidates: Vec<(u32, u64, bool, TileTransitionShape)> = self
                        .stages
                        .iter()
                        .map(|s| {
                            let (active, shape) = s
                                .nodes
                                .get(&window)
                                .map_or((false, TileTransitionShape::ConstantSize), |n| {
                                    (n.sm.is_active(), n.shape)
                                });
                            (s.monitor_id, s.active_generation, active, shape)
                        })
                        .collect();
                    select_capture_target_stage(&candidates, monitor_id, generation)
                };

                // Upload strictly validated GPU textures into the immutable GpuTexturePool!
                // NEVER insert a `StaticQuiescence` (SuspectFlat) or `BoundsFallback` frame
                // into the persistent destination cache — a delayed mixed-DPI Chromium partial
                // paint must never poison subsequent warm transitions.
                let mut uploaded_surface = None;
                let mut uploaded_tex_size = (0i32, 0i32);
                let mut upload_ok: Option<bool> = None;
                let evictions_before = self.pool.stats().evictions;
                if reason == HandoffReason::ValidatedFrame
                    && self.config.gpu_surface_cache
                    && let Some(frame) = captured
                    && frame.generation == generation
                    && frame.monitor_id == monitor_id
                    && let Some(stage_idx) = target_stage_idx
                {
                    let s = &self.stages[stage_idx];
                    if let Some(n) = s.nodes.get(&window) {
                        let (mon_id, scale, hwnd, pid, end_rect) =
                            (s.monitor_id, s.scale, n.hwnd, n.pid, n.end_pose.rect);
                        let dpi_x = scale.dpi_x;
                        let raw_bounds = Win32Backend::raw_window_rect(hwnd).unwrap_or(end_rect);
                        let title_hash = query_window_title_hash(hwnd);
                        match self.pool.upload_validated(
                            &self.dev.gpu,
                            &self.dev.dcomp,
                            window,
                            hwnd,
                            pid,
                            mon_id,
                            scale,
                            raw_bounds,
                            end_rect,
                            &frame.texture,
                            frame.width,
                            frame.height,
                            frame.frame_qpc_100ns,
                            generation,
                            dominant_bg_bgra,
                            edge_bands,
                            Some(interior_edge_density),
                            Some(frame.dark_band_mask),
                            content_hash,
                            title_hash,
                        ) {
                            Ok(surf) => {
                                uploaded_tex_size = (frame.width as i32, frame.height as i32);
                                uploaded_surface = Some(surf);
                                upload_ok = Some(true);
                                if self.pool.stats().evictions > evictions_before
                                    && let Some(ev_reason) = self.pool.last_evict_reason()
                                {
                                    self.diag.record_cache_eviction(
                                        generation,
                                        window,
                                        monitor_id,
                                        ev_reason.as_str(),
                                    );
                                }
                            }
                            Err(err) => {
                                upload_ok = Some(false);
                                if self.config.diagnostics {
                                    eprintln!(
                                        "[hybrid-diag] upload_failed gen={generation} win={} mon={mon_id} dpi={dpi_x} frame={}x{} expected={}x{} err={err}",
                                        window.0,
                                        frame.width,
                                        frame.height,
                                        end_rect.width,
                                        end_rect.height,
                                    );
                                }
                            }
                        }
                    }
                } else if reason == HandoffReason::StaticQuiescence
                    && self.config.gpu_surface_cache
                    && let Some(frame) = captured
                    && frame.generation == generation
                    && frame.monitor_id == monitor_id
                    && frame.frame_seq == frame_seq
                    && let Some(stage_idx) = target_stage_idx
                {
                    // Upload a transient surface for StaticQuiescence (never inserting into
                    // the persistent LRU cache) so static dark-theme apps present their
                    // settled frame cleanly on Layer 4 before overlay handoff.
                    let s = &self.stages[stage_idx];
                    if let Some(n) = s.nodes.get(&window) {
                        match self.pool.create_provisional_surface(
                            &self.dev.gpu,
                            &self.dev.dcomp,
                            n.end_pose.rect,
                            &frame.texture,
                            frame.width,
                            frame.height,
                        ) {
                            Ok(surf) => {
                                uploaded_tex_size = (frame.width as i32, frame.height as i32);
                                uploaded_surface = Some(surf);
                                upload_ok = Some(true);
                            }
                            Err(_) => {
                                upload_ok = Some(false);
                            }
                        }
                    }
                }

                self.diag.record_validation_detail(
                    generation,
                    window,
                    monitor_id,
                    exposed_cells,
                    readback_slot,
                    upload_ok,
                );

                let mut dirty = false;
                let backend = Win32Backend::new();

                if let Some(stage_idx) = target_stage_idx
                    && let Some(stage) = self.stages.get_mut(stage_idx)
                    && let Some(node) = stage.nodes.get_mut(&window)
                    && node.sm.is_active()
                {
                    let keep_preview = keep_arrival_preview(
                        self.last_transition_kind,
                        node.local_path,
                        node.shape,
                        node.engine_hint,
                        node.authoritative,
                    );
                    if !is_bounds_fallback {
                        self.pending_hidden_paint.remove(&window);
                        node.last_content_hash = Some(content_hash);
                    }
                    if !is_bounds_fallback && !keep_preview {
                        if let Some(bg) = dominant_bg_bgra {
                            dirty |= matches!(node.set_backdrop_color(&self.dev.gpu, bg), Ok(true));
                        }
                        if let Some(bands) = edge_bands {
                            dirty |= matches!(node.set_edge_bands(&self.dev.gpu, bands), Ok(true));
                        }
                    }

                    // Cache and validate the new frame even when the existing
                    // preview should go directly to native presentation.
                    let uploaded_surface = uploaded_surface.filter(|_| !keep_preview);

                    if let Some(pending) = self
                        .pending_launch
                        .as_mut()
                        .filter(|p| p.generation == generation)
                    {
                        let key = (stage.monitor_id, window);
                        if let Some(surf) = uploaded_surface {
                            if node.shape == TileTransitionShape::Shrink {
                                node.staged_shrink = Some((surf, uploaded_tex_size));
                            } else if pending.mode == LaunchMode::Normal
                                || covers_destination(uploaded_tex_size, node.end_pose.rect)
                            {
                                pending
                                    .staged_surfaces
                                    .insert(key, (surf, uploaded_tex_size));
                            }
                        }
                        let ready_to_release = pending.staged_surfaces.contains_key(&key)
                            || (pending.mode == LaunchMode::Normal
                                && (keep_preview || node.shape == TileTransitionShape::Shrink));
                        if ready_to_release {
                            pending.waiting_windows.retain(|&k| k != key);
                        }
                        node.validated_ready_at_ns = Some(now_ns);
                        node.validated_reason = Some(reason);
                    } else {
                        let in_wait = matches!(
                            node.sm.state(),
                            WindowCompositorState::WaitingForNativeFrame { .. }
                        );

                        if let Some(ref surf) = uploaded_surface
                            && node.plan.is_some_and(|p| p.wait_reason.is_some())
                            && plan_atomic_destination_replacement(node.shape, in_wait).is_none()
                        {
                            node.staged_shrink = Some((surf.clone(), uploaded_tex_size));
                        }
                        if let Some(ref surf) = uploaded_surface
                            && (node.shape.exposes_new_pixels()
                                || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                            && plan_atomic_destination_replacement(node.shape, in_wait).is_some()
                            && node
                                .present_validated_gpu_surface(surf.clone(), uploaded_tex_size)
                                .is_ok()
                        {
                            self.diag.mark_dest_replaced(
                                generation,
                                window,
                                monitor_id,
                                now_ns,
                                uploaded_tex_size,
                            );
                            self.diag.set_authoritative_layer(
                                generation,
                                window,
                                monitor_id,
                                node.authoritative.as_str(),
                            );
                            dirty = true;
                        }

                        let release_at = node.plan.map_or(now_ns, |p| {
                            p.release_time_with_visual_commit(now_ns, frame_ns, 0)
                        });
                        node.validated_ready_at_ns = Some(release_at);
                        node.validated_reason = Some(reason);

                        // If already in WaitingForNativeFrame and alignment + release_at satisfied
                        // (only true on direct aligned cuts; never when a visual blend was just started),
                        // begin synchronized handoff right now!
                        if in_wait && now_ns >= release_at {
                            let align = check_native_alignment(
                                backend.extended_frame_bounds(node.hwnd),
                                Win32Backend::raw_window_rect(node.hwnd),
                                node.end_pose.rect,
                            );
                            if !matches!(align, NativeAlignment::NotSettled { .. }) {
                                let fade_ns = node.plan.map_or(0, |p| {
                                    p.fade_duration_ns(
                                        node.shape,
                                        node.has_validated_gpu_surface,
                                        reason,
                                    )
                                });
                                match node.sm.apply(NodeEvent::FrameValidated {
                                    generation,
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
                                    NodeAction::RevealNativeAndIdle { generation, reason } => {
                                        if !stage
                                            .pending_reveal_handoffs
                                            .contains(&(generation, window))
                                        {
                                            stage
                                                .pending_reveal_handoffs
                                                .push((generation, window));
                                        }
                                        self.diag.mark_retired_on_monitor(
                                            generation,
                                            window,
                                            Some(monitor_id),
                                            now_ns,
                                            reason,
                                        );
                                        if self.config.diagnostics {
                                            eprintln!(
                                                "[hybrid] retire gen={generation} win={} mon={monitor_id} at_ms={:.1} reason={reason:?}",
                                                window.0,
                                                now_ns as f64 / 1e6
                                            );
                                        }
                                        // Keep this node's final painted visual alive on the stage
                                        // until ALL sibling nodes on this monitor finish so we never
                                        // expose wallpaper over a completed tile while a neighbor waits.
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }

                if dirty {
                    let _ = unsafe { self.dev.dcomp.Commit() };
                }
                self.retire_idle_stages();
                self.diag.update_resources(self.pool.stats().total_bytes, 0);
            }
        }
    }
}

use super::presentation::{RevealSource, queue_native_reveal};
use super::stage::live_thumbnail;
use super::*;
use crate::render::compositor::diagnostics::RejectReason;
use crate::render::compositor::validation::SafeEdgeBands;

struct CaptureNode<'a> {
    node: &'a mut WindowNode,
    /// The overlay that shows the tile.
    dest: HWND,
    reveals: &'a mut Vec<(u64, WindowId)>,
    was_pending_reveal: bool,
    scale: SnapshotScale,
}

/// Puts the page's background behind the edges of the app's new picture, for a tile that
/// is still larger than it. The next motion starts from a `confirmed` picture, so its
/// edges are read again, which takes a moment. Those of another size stand in until then.
pub(super) fn learn_and_fill(
    dev: &SharedCompositorDevice,
    fills: &mut EdgeFills,
    node: &WindowNode,
    frame: &ValidatedGpuFrame,
    confirmed: bool,
) {
    let size = (frame.width as i32, frame.height as i32);
    let title = query_window_title_hash(node.hwnd);
    // A picture of a size that the tile only passes is smaller than its end, too.
    let (start, end) = (node.start_pose.rect, node.end_pose.rect);
    let larger =
        start.width.max(end.width - 2) > size.0 || start.height.max(end.height - 2) > size.1;
    let from = captured_edges(node.window, node.hwnd, title, size, node.target_dpi);
    let known = fills.knows(&from);
    if larger {
        let looks = (&dev.gpu, &dev.dcomp);
        let fill = fills.find_or_guess(looks, node.window, title, size, (true, true));
        if let Some(fill) = fill {
            let _ = node.fill_gaps(&dev.dcomp, size, &fill);
        }
    }
    if confirmed || (larger && !known) {
        fills.send(&dev.gpu, &frame.texture, from);
    }
}

fn captured_edges(
    window: WindowId,
    hwnd: isize,
    title: u64,
    (width, height): (i32, i32),
    dpi: u32,
) -> Wanted {
    Wanted {
        window,
        hwnd,
        title,
        frame: Rect::new(0, 0, width, height),
        dpi,
        axes: (true, true),
        bars: true,
    }
}

impl MonitorStage {
    fn capture_node(
        &mut self,
        monitor_id: u32,
        generation: u64,
        window: WindowId,
        revoke: bool,
    ) -> Option<CaptureNode<'_>> {
        let node = self.nodes.get_mut(&window)?;
        // A stage that already fades out over the native windows stays on course.
        let was_pending_reveal = revoke
            && self.dissolve_until_ns.is_none()
            && self.pending_reveal_handoffs.contains(&(generation, window));
        let eligible = node.sm.is_active() || (self.visible && was_pending_reveal);
        if !accepts_capture(
            (self.monitor_id, self.active_generation),
            (monitor_id, generation),
            eligible,
            node.shape,
        ) {
            return None;
        }
        Some(CaptureNode {
            node,
            dest: HWND(self.surface.raw_handle() as *mut _),
            reveals: &mut self.pending_reveal_handoffs,
            was_pending_reveal,
            scale: self.scale,
        })
    }
}

/// The app has painted its new window, so the window itself fades in. From then on the tile
/// shows what the app does without any delay. False if a picture has to do instead.
pub(super) fn reveal_new_window(
    dev: &SharedCompositorDevice,
    dest: HWND,
    node: &mut WindowNode,
    origin: Instant,
    generation: u64,
    now_ns: u64,
) -> bool {
    let Some(live) = live_thumbnail(dev, dest, node) else {
        return false;
    };
    let revealed = node.follow_window(&dev.dcomp, live, origin, now_ns).is_ok();
    if revealed {
        node.keep_until_blended(generation);
    }
    revealed
}

impl HybridCompositor {
    /// Gives the area around a picture its colors. Returns whether anything changed.
    fn note_colors(
        dev: &SharedCompositorDevice,
        app_colors: &mut app_color::AppColors,
        node: &mut WindowNode,
        background: Option<[u8; 4]>,
        bands: Option<SafeEdgeBands>,
    ) -> bool {
        let mut changed = false;
        if let Some(bgra) = background {
            app_colors.learn(node, bgra, node.is_bare());
            // The first look of a new app fades in over the color that is there.
            changed |=
                !node.is_bare() && matches!(node.set_backdrop_color(&dev.gpu, bgra), Ok(true));
        }
        if let Some(bands) = bands {
            changed |= matches!(node.set_edge_bands(&dev.gpu, bands), Ok(true));
        }
        changed
    }

    /// Processes an asynchronous event from the `HybridCaptureManager`.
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
        let (monitor_id, owner) = match event {
            CaptureEvent::ProvisionalFrame {
                monitor_id,
                generation,
                window,
                ..
            }
            | CaptureEvent::ReadinessRevoked {
                monitor_id,
                generation,
                window,
                ..
            }
            | CaptureEvent::FrameReady {
                monitor_id,
                generation,
                window,
                ..
            } => (monitor_id, Some((generation, window))),
            CaptureEvent::FrameRejected { monitor_id, .. }
            | CaptureEvent::CacheSnapshotReady { monitor_id, .. } => (monitor_id, None),
        };
        let (picture_hash, painted_ns) = match event {
            CaptureEvent::ProvisionalFrame {
                content_hash,
                frame_ns,
                ..
            } => (Some(content_hash), frame_ns),
            CaptureEvent::FrameReady {
                content_hash,
                frame_ns,
                reason,
                ..
            } => {
                // All others only say that nothing new has come for a while.
                let is_new = reason == HandoffReason::ValidatedFrame;
                (Some(content_hash), frame_ns.filter(|_| is_new))
            }
            _ => (None, None),
        };
        if let (Some(hash), Some((generation, window))) = (picture_hash, owner)
            && self.repaints.note(window, generation, painted_ns)
            && self.is_passed(monitor_id, generation)
        {
            // The tile is on its way to another size by now.
            if let Some(frame) = captured.filter(|frame| frame.monitor_id == monitor_id) {
                self.offer_passing_size(window, frame, hash, now_ns);
            }
            return;
        }
        // build_all enumerates displays in stage order. Cache snapshots have
        // no active node, and only revocation can reach an idle pending reveal.
        let stage = self.stages.get_mut(monitor_id as usize);
        let captured = captured.filter(|frame| {
            frame.monitor_id == monitor_id
                && stage
                    .as_ref()
                    .is_some_and(|s| frame.capture_scale == s.scale)
                && owner.is_none_or(|(generation, _)| frame.generation == generation)
        });
        let target = stage.and_then(|stage| {
            let (generation, window) = owner?;
            stage.capture_node(
                monitor_id,
                generation,
                window,
                matches!(event, CaptureEvent::ReadinessRevoked { .. }),
            )
        });
        // Rejected textures do not suppress event diagnostics or readiness metadata.
        match event {
            CaptureEvent::FrameRejected {
                generation,
                window,
                monitor_id,
                reason,
            } => {
                if let Some(stage) = self.stages.get_mut(monitor_id as usize)
                    && stage.active_generation == generation
                    && let Some(node) = stage.nodes.get_mut(&window)
                {
                    // Other reasons say nothing about the page.
                    match reason {
                        RejectReason::OldPage => node.page_is_old = true,
                        RejectReason::AwaitingStabilityDwell
                        | RejectReason::AwaitingReversalGuard => node.page_is_old = false,
                        _ => {}
                    }
                }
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
                if target.as_ref().is_some_and(|target| {
                    let n = &target.node;
                    !n.shows_old_layout
                        && keep_arrival_preview(n.local_path, n.engine_hint, n.authoritative)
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
                let wants_provisional_surface = target.as_ref().is_some_and(|target| {
                    let n = &target.node;
                    let needs_dest = n.shape.exposes_new_pixels()
                        || n.shape == TileTransitionShape::Shrink
                        || n.plan.is_some_and(|p| p.wait_reason.is_some());
                    // Show the app as soon as it has painted, even while the
                    // tile moves, and follow it from then on.
                    needs_dest
                        // A confirmed tile at rest is about to show the window itself.
                        && !(n.validated_reason.is_some() && n.rests(now_ns))
                        && !n.follows_window
                        && (!n.has_validated_gpu_surface
                            || n.last_content_hash != Some(content_hash))
                });
                let mut target = target;
                if wants_provisional_surface
                    && let Some(target) = target.as_mut()
                    && target.node.is_bare()
                    && now_ns >= target.node.opening.zoomed_ns
                {
                    let bg = dominant_bg_bgra;
                    Self::note_colors(&self.dev, &mut self.app_colors, target.node, bg, None);
                    let (dest, node) = (target.dest, &mut *target.node);
                    if reveal_new_window(&self.dev, dest, node, self.origin, generation, now_ns) {
                        node.page_is_old = false;
                        let _ = unsafe { self.dev.dcomp.Commit() };
                        return;
                    }
                }
                let mut uploaded_surface = None;
                let mut prov_tex_size = (0i32, 0i32);
                let mut upload_ok: Option<bool> = None;
                if wants_provisional_surface
                    && self.config.gpu_surface_cache
                    && let Some(frame) = captured
                    && let Some(target) = target.as_ref()
                {
                    let n = &target.node;
                    if let Ok(surf) = self.pool.create_provisional_surface(
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        n.end_pose.rect,
                        &frame.texture,
                        frame.width,
                        frame.height,
                    ) {
                        surf.set_layout(frame.layout.clone());
                        prov_tex_size = (frame.width as i32, frame.height as i32);
                        uploaded_surface = Some(surf);
                        upload_ok = Some(true);
                    } else {
                        upload_ok = Some(false);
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
                if let Some(CaptureNode { node, .. }) = target {
                    node.page_is_old = false;
                    if uploaded_surface.is_some() {
                        node.last_content_hash = Some(content_hash);
                        Self::note_paint(&mut self.paint_ns, node, now_ns);
                    }
                    dirty |= Self::note_colors(
                        &self.dev,
                        &mut self.app_colors,
                        node,
                        dominant_bg_bgra,
                        edge_bands,
                    );
                    if let Some(pending) = self
                        .pending_launch
                        .as_mut()
                        .filter(|p| p.generation == generation)
                    {
                        if let Some(surf) = uploaded_surface
                            && let Some(entry) = pending.entries.get_mut(&(monitor_id, window))
                            && (entry.waiting()
                                || (matches!(entry.content, LaunchContent::Staged(_))
                                    && node.validated_reason.is_none()))
                        {
                            entry.content = LaunchContent::Staged((surf, prov_tex_size));
                        }
                    } else if let Some(ref surf) = uploaded_surface
                        && node
                            .show_frame(
                                &self.dev.dcomp,
                                SizedFrame {
                                    surface: surf.clone(),
                                    size: prov_tex_size,
                                    earlier: None,
                                },
                                false,
                                self.origin,
                                now_ns,
                            )
                            .is_ok()
                    {
                        node.keep_until_blended(generation);
                        if let Some(frame) = captured {
                            learn_and_fill(&self.dev, &mut self.edge_fills, node, frame, false);
                        }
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
                if let Some(CaptureNode {
                    node,
                    reveals,
                    was_pending_reveal,
                    ..
                }) = target
                {
                    // Revoke handoff authorization while keeping any already-visible
                    // Layer 4 GPU texture on screen; discard unpresented pending_launch
                    // staged surfaces so launch never installs a revoked texture.
                    node.validated_ready_at_ns = None;
                    node.validated_reason = None;
                    node.page_is_old = reason != RejectReason::AwaitingStabilityDwell;
                    if node.unfollow_window() {
                        let _ = unsafe { self.dev.dcomp.Commit() };
                    }
                    node.drop_waiting_frame();
                    if let Some(pending) = self
                        .pending_launch
                        .as_mut()
                        .filter(|p| p.generation == generation)
                        && let Some(entry) = pending.entries.get_mut(&(monitor_id, window))
                    {
                        entry.content = LaunchContent::Missing;
                    }
                    if was_pending_reveal {
                        reveals.retain(|&(g, w)| !(g == generation && w == window));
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
                    || self.is_busy()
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
                let scale = frame.capture_scale;
                if scale.dpi_x != dpi_x {
                    return;
                }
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
                if !self.pool.can_admit_cache_only(
                    window,
                    frame.width,
                    frame.height,
                    scale,
                    frame.bytes_per_pixel(),
                ) {
                    return;
                }
                let raw_bounds = Win32Backend::raw_window_rect(hwnd).unwrap_or(ext);
                let min_gen = self.pool.min_generation(window);
                let uploaded = self.pool.upload_validated(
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
                );
                if let Ok(picture) = uploaded {
                    picture.set_layout(frame.layout.clone());
                    let size = (frame.width as i32, frame.height as i32);
                    let from = captured_edges(window, hwnd, title_hash, size, dpi_x);
                    self.edge_fills.send(&self.dev.gpu, &frame.texture, from);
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
                frame_token,
                newest_received_seq,
                client_paint_ms,
                is_shown,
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
                    && let Some(target) = target.as_ref()
                {
                    let n = &target.node;
                    let (mon_id, scale, hwnd, pid, end_rect) =
                        (monitor_id, target.scale, n.hwnd, n.pid, n.end_pose.rect);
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
                            surf.set_layout(frame.layout.clone());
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
                } else if reason == HandoffReason::StaticQuiescence
                    && self.config.gpu_surface_cache
                    && let Some(frame) = captured
                    && frame.frame_seq == frame_seq
                    && let Some(target) = target.as_ref()
                {
                    // Upload a transient surface for StaticQuiescence (never inserting into
                    // the persistent LRU cache) so static dark-theme apps present their
                    // settled frame cleanly on Layer 4 before overlay handoff.
                    let n = &target.node;
                    match self.pool.create_provisional_surface(
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        n.end_pose.rect,
                        &frame.texture,
                        frame.width,
                        frame.height,
                    ) {
                        Ok(surf) => {
                            surf.set_layout(frame.layout.clone());
                            uploaded_tex_size = (frame.width as i32, frame.height as i32);
                            uploaded_surface = Some(surf);
                            upload_ok = Some(true);
                        }
                        Err(_) => {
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

                if is_shown
                    && frame_token == 0
                    && let Some(target) = target.as_ref()
                    && target.node.is_showing_cached_destination()
                {
                    // The app looks like its stored picture, so the next motion can start
                    // from that.
                    let n = &target.node;
                    let size = (n.end_pose.rect.width, n.end_pose.rect.height);
                    let title = query_window_title_hash(n.hwnd);
                    self.pool.confirm(window, size, target.scale, title);
                }

                let mut dirty = false;
                let backend = Win32Backend::new();

                if let Some(CaptureNode {
                    node,
                    dest,
                    reveals,
                    ..
                }) = target
                {
                    node.page_is_old = false;
                    let keep_preview = !node.shows_old_layout
                        && keep_arrival_preview(
                            node.local_path,
                            node.engine_hint,
                            node.authoritative,
                        );
                    // The app is done, whatever it shows. Without a picture there is no other
                    // way to get it onto the tile.
                    if node.is_bare() && now_ns >= node.opening.zoomed_ns {
                        if let Some(bgra) = dominant_bg_bgra {
                            self.app_colors.learn(node, bgra, true);
                        }
                        dirty |= reveal_new_window(
                            &self.dev,
                            dest,
                            node,
                            self.origin,
                            generation,
                            now_ns,
                        );
                    }
                    // The same picture again would only make the end wait for a dissolve.
                    let shown = node.follows_window
                        || node.has_validated_gpu_surface
                            && !node.has_waiting_frame()
                            && (is_shown || node.last_content_hash == Some(content_hash));
                    if !is_bounds_fallback {
                        self.pending_hidden_paint.remove(&window);
                        Self::note_paint(&mut self.paint_ns, node, now_ns);
                        node.last_content_hash = Some(content_hash);
                    }
                    if !is_bounds_fallback && !keep_preview {
                        dirty |= Self::note_colors(
                            &self.dev,
                            &mut self.app_colors,
                            node,
                            dominant_bg_bgra,
                            edge_bands,
                        );
                    }

                    // Cache and validate the new frame even when the existing
                    // preview should go directly to native presentation.
                    let uploaded_surface = uploaded_surface.filter(|_| !keep_preview);

                    if let Some(pending) = self
                        .pending_launch
                        .as_mut()
                        .filter(|p| p.generation == generation)
                    {
                        let entry = pending.entries.entry((monitor_id, window)).or_default();
                        if let Some(surf) = uploaded_surface {
                            if node.shape == TileTransitionShape::Shrink {
                                // It waits until the tile is small enough.
                                let frame = SizedFrame {
                                    surface: surf,
                                    size: uploaded_tex_size,
                                    earlier: None,
                                };
                                let _ = node.show_frame(
                                    &self.dev.dcomp,
                                    frame,
                                    true,
                                    self.origin,
                                    now_ns,
                                );
                            } else {
                                entry.content = LaunchContent::Staged((surf, uploaded_tex_size));
                            }
                        }
                        if entry.waiting()
                            && (keep_preview || node.shape == TileTransitionShape::Shrink)
                        {
                            entry.content = LaunchContent::Preview;
                        }
                        node.validated_ready_at_ns = Some(now_ns);
                        node.validated_reason = Some(reason);
                    } else {
                        let in_wait = matches!(
                            node.sm.state(),
                            WindowCompositorState::WaitingForNativeFrame { .. }
                        );

                        // Once the tile has landed, the overlay fades to the window right
                        // away. Another picture before that would only delay it.
                        let fades_to_window = node.has_landed(now_ns) && !is_bounds_fallback;
                        if fades_to_window {
                            node.drop_waiting_frame();
                            node.last_content_hash = Some(content_hash);
                        }

                        if let Some(ref surf) = uploaded_surface
                            && !shown
                            && !fades_to_window
                            && (node.shape.exposes_new_pixels()
                                || node.shape == TileTransitionShape::Shrink
                                || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                            && node
                                .show_frame(
                                    &self.dev.dcomp,
                                    SizedFrame {
                                        surface: surf.clone(),
                                        size: uploaded_tex_size,
                                        earlier: None,
                                    },
                                    true,
                                    self.origin,
                                    now_ns,
                                )
                                .is_ok()
                        {
                            node.keep_until_blended(generation);
                            if let Some(frame) = captured {
                                learn_and_fill(&self.dev, &mut self.edge_fills, node, frame, true);
                            }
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
                        let release_at = release_at.max(node.blend_until_ns.unwrap_or(0));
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
                                        queue_native_reveal(
                                            reveals,
                                            &mut self.diag,
                                            RevealSource::Capture(monitor_id),
                                            generation,
                                            window,
                                            now_ns,
                                            reason,
                                        );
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
                self.retire_idle_stages(now_ns);
                self.diag.update_resources(self.pool.stats().total_bytes, 0);
            }
        }
    }
}

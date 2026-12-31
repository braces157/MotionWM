use super::others::Looks;
use super::*;
use crate::render::compositor::validation::shows_through;
use crate::win32::order::WindowOrder;

/// A window that leaves may have a fresh picture, which is there at once.
/// When the HWND is already destroyed (closing animation), falls back to the latest retained
/// GPU snapshot of matching size/scale since live DWM freeze is impossible.
fn fresh_leaver(
    pool: &mut GpuTexturePool,
    stage: &MonitorStage,
    target: &TrackTarget,
    hwnd: isize,
) -> Option<Leaver> {
    let rect = target.start.rect;
    let size = (rect.width, rect.height);
    let alive =
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(hwnd as *mut _))) }
            .as_bool();
    let (meta, picture) = if alive {
        let title = query_window_title_hash(hwnd);
        pool.lookup_detailed(
            target.window,
            size.0,
            size.1,
            stage.scale,
            SOURCE_MAX_AGE,
            title,
        )
        .ok()?
    } else {
        pool.lookup_latest_for_close(target.window, size.0, size.1, stage.scale)?
    };
    let size = (meta.content_width as i32, meta.content_height as i32);
    let is_it = meta.hwnd == hwnd && meta.monitor_id == stage.monitor_id;
    (is_it && fills_tile(size, rect)).then(|| Leaver {
        source: StillSource::GpuSurface(picture),
        size,
        see_through: f32::from(Win32Backend::opacity(hwnd)) / 255.0,
    })
}

/// Whether another motion moves the tile right now.
fn is_on_its_way(stage: &MonitorStage, target: &TrackTarget) -> bool {
    let node = stage.nodes.get(&target.window);
    node.is_some_and(|n| n.sm.is_active() && n.current_pose.rect != target.start.rect)
}

/// Freezes a window that is about to be hidden with its workspace.
fn freeze_leaver(
    dev: &SharedCompositorDevice,
    stage: &MonitorStage,
    target: &TrackTarget,
    hwnd: isize,
) -> Option<Leaver> {
    let backend = Win32Backend::new();
    let rect = target.start.rect;
    let raw = Win32Backend::raw_window_rect(hwnd)?;
    let seen = backend.extended_frame_bounds(hwnd)?;
    let size = (seen.width, seen.height);
    if !backend.is_uncloaked(hwnd) || !stage.area.overlaps(rect) || !fills_tile(size, rect) {
        return None;
    }
    let bands = dev
        .freeze_window(
            HWND(stage.surface.raw_handle() as *mut _),
            HWND(hwnd as *mut _),
            ((seen.x - raw.x).max(0), (seen.y - raw.y).max(0)),
            size,
            Margins::default(),
            Known::default(),
        )
        .ok()?;
    Some(Leaver {
        source: StillSource::DwmFrozen(bands),
        size,
        see_through: f32::from(Win32Backend::opacity(hwnd)) / 255.0,
    })
}

/// How Windows draws the frame of this window.
pub(super) fn frame_look(
    known: &mut EdgeFills,
    config: &HybridCompositorConfig,
    (scale, area): (SnapshotScale, Rect),
    (window, hwnd, rects): (WindowId, Option<isize>, [Rect; 2]),
    active: bool,
) -> FrameLook {
    let display_dpi = scale.dpi_x;
    // A window on its way to a display of another scale gets the frame it had there. Some
    // windows keep the one they were opened with.
    let corner = known.corner(window, display_dpi);
    // It covers the bar too, and gets neither border nor round corners.
    let fullscreen = rects
        .iter()
        .any(|&r| r != area && intersect_rect(r, area) == Some(area));
    let dark = known.is_dark(window, hwnd);
    let hdr_page = scale.hdr_white_level.map(|white| {
        let seen = known.corner_light(window, display_dpi, white.get() as f32 / 1000.0);
        // Most pages are about as bright as their title bar.
        let light = seen.unwrap_or([if dark { 0.0 } else { 1.0 }; 3]);
        light.map(|light| (light.sqrt() * 16.0).round() as u8)
    });
    let stacked = known.is_stacked(window);
    FrameLook {
        dpi: match corner {
            Some(Corner::Round { dpi }) => dpi,
            _ => display_dpi,
        },
        framed: !fullscreen && hwnd.is_none_or(has_frame),
        rounded: config.rounded_corners && corner != Some(Corner::Square),
        small: false,
        dark,
        active,
        border_bgra: match (active, stacked) {
            (true, true) => config.stacked_focused_border_bgra,
            (true, false) => config.focused_border_bgra,
            (false, true) => config.stacked_unfocused_border_bgra,
            (false, false) => config.unfocused_border_bgra,
        },
        hdr_page,
        is_glass: known.shows_through(window)
            || hwnd.is_some_and(|hwnd| Win32Backend::opacity(hwnd) < 255),
    }
}

/// False for a window that DWM leaves without border and shadow, like one with its own
/// region.
fn has_frame(hwnd: isize) -> bool {
    let mut drawn = BOOL::default();
    let asked = unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_NCRENDERING_ENABLED,
            (&raw mut drawn).cast(),
            size_of::<BOOL>() as u32,
        )
    };
    asked.is_err() || drawn.as_bool()
}

impl HybridCompositor {
    /// Reads the edges of windows that are about to resize, while they still rest
    /// on screen. Their pictures are cut to fit the scroll and status bars, so
    /// the first motion of a window waits until those are measured.
    fn read_unknown_edges(
        &mut self,
        targets: &[TrackTarget],
        hwnd_by_window: &HashMap<WindowId, isize>,
    ) {
        let backend = Win32Backend::new();
        let mut unknown = Vec::new();
        let mut limit = Duration::ZERO;
        for target in targets {
            let (from, to) = (target.start, target.end);
            let covered =
                |s: &MonitorStage| s.visible && !s.stands_by() && s.area.overlaps(from.rect);
            // Windows that come or go show no picture that would have to be continued.
            let (true, Some(&hwnd)) = (
                from.alpha == to.alpha && !self.stages.iter().any(covered),
                hwnd_by_window.get(&target.window),
            ) else {
                continue;
            };
            // A column can reach out of the screen, where nobody can read anything.
            let is_whole = |r: Rect| {
                self.stages
                    .iter()
                    .any(|s| intersect_rect(r, s.screen) == Some(r))
            };
            let Some(frame) = backend
                .extended_frame_bounds(hwnd)
                .filter(|&r| !r.is_empty() && is_whole(r) && backend.is_uncloaked(hwnd))
            else {
                continue;
            };
            let dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) };
            let rescales = self
                .stages
                .iter()
                .any(|s| s.area.overlaps(to.rect) && s.scale.dpi_x != dpi);
            let moves =
                |a: i32, b: i32, now: i32| rescales || b.abs_diff(now) > 1 || a.abs_diff(now) > 1;
            let axes = (
                moves(from.rect.width, to.rect.width, frame.width),
                moves(from.rect.height, to.rect.height, frame.height),
            );
            let wanted = Wanted {
                window: target.window,
                hwnd,
                title: query_window_title_hash(hwnd),
                frame,
                dpi,
                axes,
                bars: true,
                is_new: self.edge_fills.is_new(target.window),
            };
            if axes == (false, false)
                || self.edge_fills.knows(&wanted)
                || self.edge_fills.prefers_guess(&wanted)
            {
                continue;
            }
            if self.edge_fills.bars(target.window).is_none() {
                limit = EDGE_READ_LIMIT;
            }
            unknown.push(wanted);
        }
        self.edge_fills.read_screen(unknown);
        self.edge_fills.wait(limit);
    }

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
        self.last_transition_kind = kind;
        self.last_transition_was_divider = divider;
        if divider {
            self.repaints.press(now_ns);
        }
        if workspace_area.is_none() {
            self.pending_launch = None;
        }
        self.launched = None;
        let generation = timeline.generation();
        let backend = Win32Backend::new();

        // A window that slides in or out crosses the neighbor display's coordinates. So does a
        // tile that comes in along its strip, or leaves the display there.
        let home = workspace_area.or(timeline.home());
        let homes: Vec<_> = targets
            .iter()
            .map(|t| home.or_else(|| timeline.strip_of(t.window)))
            .collect();
        let home_of = |target: &TrackTarget| {
            let at = targets.iter().position(|t| t.window == target.window);
            at.and_then(|i| homes[i])
        };
        let is_monitor_transfer = self.stages.len() > 1
            && targets.iter().filter(|t| home_of(t).is_none()).any(|t| {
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

        self.diag.step("command", now_ns);
        self.edge_fills.receive(&self.dev.gpu);
        if workspace_area.is_none() {
            self.read_unknown_edges(targets, hwnd_by_window);
        }
        self.step("edges");
        self.raise_ready(home, targets, now_ns);
        let openings: HashMap<isize, Opening> = targets
            .iter()
            .filter(|t| t.start.alpha < t.end.alpha)
            .filter_map(|t| hwnd_by_window.get(&t.window))
            .map(|&hwnd| (hwnd, self.opening(hwnd, now_ns)))
            .collect();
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
        let mut order = WindowOrder::now();
        let moving = targets.iter().filter(|t| t.start != t.end);
        let moving = moving.filter_map(|t| hwnd_by_window.get(&t.window));
        let moving: Vec<_> = moving.copied().collect();
        let expected = &self.expected;
        let edges = self.edge_windows();
        let is_known = |hwnd| {
            hwnd_by_window.values().any(|&h| h == hwnd)
                || expected.contains_key(&hwnd)
                || edges.contains(&hwnd)
        };
        for stage in &mut self.stages {
            let area = stage.area;
            let passes = |target: &TrackTarget| match home_of(target) {
                Some(home) => home == area,
                None => area.overlaps(target.start.rect) || area.overlaps(target.end.rect),
            };
            let affected = match home {
                Some(home) => home == area,
                None => targets.iter().any(passes),
            };
            // Nobody sees the tiles behind a game or a video. They must not show up above it.
            let covered = affected && home.is_none() && order.hides(&moving, stage.screen);
            if covered {
                let ends_here = |t: &&TrackTarget| match home_of(t) {
                    Some(home) => home == area,
                    None => area.overlaps(t.end.rect),
                };
                for target in targets.iter().filter(ends_here) {
                    timeline.leave_out(target.window);
                }
            }

            if !affected || covered {
                // A display finishes its own motion.
                if !stage.visible
                    && !stage.is_workspace_slide
                    && (stage.has_active_nodes()
                        || stage.departure.is_some()
                        || !stage.pending_reveal_handoffs.is_empty())
                {
                    stage.hide_and_idle_all(now_ns);
                }
                continue;
            }
            if let Some(pending) = &mut self.pending_launch {
                pending
                    .entries
                    .retain(|&(monitor, _), _| monitor != stage.monitor_id);
            }

            let mut previous_departure = stage.departure.take();
            let stage_had_active = stage.has_active_nodes();
            let stood_by = stage.stands_by();
            stage.begin_transition(timeline, workspace_area.is_some());
            stage.stood_by = stood_by;
            stage.renew_wallpaper(&self.dev);

            let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
            let mut attached_count = 0usize;

            for &target in targets {
                self.edge_fills
                    .set_stacked_state(target.window, timeline.is_stacked(target.window));
                let hwnd = hwnd_by_window.get(&target.window).copied();
                let active = focused_window == Some(target.window);
                let mut look = frame_look(
                    &mut self.edge_fills,
                    &self.config,
                    (stage.scale, stage.area),
                    // One of them lies outside the display while a workspace slides.
                    (target.window, hwnd, [target.start.rect, target.end.rect]),
                    active,
                );

                if !stage.is_workspace_slide && is_popout_target(&target) {
                    let mut target = target;
                    if target.end.rect == target.start.rect {
                        if is_covered(&target, targets, |t| t.start) {
                            continue;
                        }
                        // The others grow over it, and it has to be there until they have.
                        if is_covered(&target, targets, |t| t.end) {
                            target.end = target.start;
                        }
                    }
                    // One that is still on its way would jump to where it was going.
                    let Some(&hwnd) = hwnd_by_window
                        .get(&target.window)
                        .filter(|_| !is_on_its_way(stage, &target))
                    else {
                        continue;
                    };
                    let leaver = fresh_leaver(&mut self.pool, stage, &target, hwnd).or_else(|| {
                        any_needs_snapshot_sync = true;
                        freeze_leaver(&self.dev, stage, &target, hwnd)
                    });
                    let Some(leaver) = leaver else {
                        continue;
                    };
                    let content_size = leaver.size;
                    let above_tiles = kind != TransitionKind::MoveAndFollow;
                    if stage
                        .attach_leaver(
                            &self.dev,
                            target,
                            leaver,
                            &mut self.frame_skins,
                            (look, above_tiles),
                            now_ns,
                        )
                        .is_ok()
                    {
                        attached_count += 1;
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
                // It moves along its strip, like a workspace that slides.
                let scrolls = home.is_none() && home_of(&target).is_some();
                let belongs = stage.is_workspace_slide
                    || if scrolls {
                        passes(&target)
                    } else {
                        stage.area.overlaps(target.start.rect)
                            || stage.area.overlaps(target.end.rect)
                    };
                // It is on its way to another display, where the next command moves it.
                let still_leaving = stage
                    .nodes
                    .get(&target.window)
                    .filter(|n| !belongs && n.sm.is_active())
                    .and_then(|n| Some((n.local_path?, n.current_pose.rect)))
                    .filter(|(path, now)| path.leaving && stage.area.overlaps(*now))
                    .map(|(path, start)| LocalTransferPath { start, ..path });
                if !belongs && still_leaving.is_none() {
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

                // Reuse persistent WindowNode or allocate once.
                let node = match stage.nodes.entry(target.window) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        match WindowNode::new(target.window, &self.dev.gpu, &self.dev.dcomp) {
                            Ok(node) => entry.insert(node),
                            Err(_) => continue,
                        }
                    }
                };
                let was_active = node.sm.is_active();
                // Pictures of a window are opaque, whatever Windows does with it on screen.
                let shown = if was_active {
                    node.see_through_at(now_ns)
                } else {
                    f32::from(Win32Backend::opacity(hwnd)) / 255.0
                };
                let gets_hidden = target.end.alpha == 0
                    || ((stage.is_workspace_slide || scrolls)
                        && !stage.area.overlaps(target.end.rect));
                node.see_through = (
                    shown,
                    if gets_hidden {
                        shown
                    } else {
                        let percent = if active {
                            self.config.focused_opacity
                        } else {
                            self.config.unfocused_opacity
                        };
                        f32::from(Win32Backend::planned_opacity(hwnd, percent)) / 255.0
                    },
                );
                node.is_opaque = self.pool.is_opaque(target.window);
                node.page_alpha = self.pool.page_alpha(target.window);
                node.is_on_top = timeline.is_on_top(target.window);
                let is_interrupted = was_active || stage_had_active || recent_transfer;

                // Compute display-local path for cross-monitor transfers, preserving
                // actual mid-flight pose on interruption.
                let local_path = if !stage.is_workspace_slide && target.native_scale && !scrolls {
                    LocalTransferPath::between(stage.area, target.start.rect, target.end.rect)
                } else {
                    None
                };
                let local_path = still_leaving.or(local_path);
                let (mut start_pose, end_pose) = match local_path {
                    Some(mut path) => {
                        if was_active && (path.leaving || node.local_path.is_some()) {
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
                if was_active
                    && !stage.is_workspace_slide
                    && local_path.is_none()
                    && !timeline.is_instant(target.window)
                {
                    // Preserve visual pose on interruption (avoid snapping back to resting rect).
                    if !node.current_pose.rect.is_empty() {
                        start_pose = node.current_pose;
                    }
                }

                let is_enter = local_path.is_some_and(|p| !p.leaving);
                let is_leave = local_path.is_some_and(|p| p.leaving);
                let ws_zoom = stage.is_workspace_slide
                    && (start_pose.rect.width != end_pose.rect.width
                        || start_pose.rect.height != end_pose.rect.height)
                    && (timeline.is_zoom_in(target.window)
                        || start_pose.alpha < end_pose.alpha
                        || (start_pose.alpha > end_pose.alpha && end_pose.alpha == 0));
                let is_popout = start_pose.alpha > end_pose.alpha
                    && end_pose.alpha == 0
                    && (!stage.is_workspace_slide || ws_zoom);
                let is_zoom_in = timeline.is_zoom_in(target.window)
                    && (start_pose.rect.width != end_pose.rect.width
                        || start_pose.rect.height != end_pose.rect.height);
                let is_popin = (start_pose.alpha < end_pose.alpha
                    && (!stage.is_workspace_slide || ws_zoom))
                    || (is_zoom_in && (!stage.is_workspace_slide || ws_zoom));
                let local_reflow = kind == TransitionKind::ReflowOrSwap
                    && self.config.gpu_surface_cache
                    && was_uncloaked
                    && local_path.is_none()
                    && !divider
                    && !is_popin;
                // The window behind an interrupted tile may still be painting the
                // size it had for a moment. Its image on screen is complete. A window that
                // slides out in the middle of a resize keeps it to the end.
                let slides_out = stage.is_workspace_slide && !stage.area.overlaps(end_pose.rect);
                let interrupted_still = was_active
                    && was_uncloaked
                    && (!stage.is_workspace_slide || slides_out)
                    && node.hwnd == hwnd
                    && node.pid == pid;
                let unpainted = interrupted_still
                    && !stage.is_workspace_slide
                    && node.validated_reason.is_none()
                    && !matches!(
                        node.authoritative,
                        AuthoritativeContent::LiveWindow | AuthoritativeContent::None
                    );

                // Check GPU texture pool for a fresh, non-stale cached destination texture
                // AND capture the exact lookup result for diagnostics.
                let slides_in = stage.is_workspace_slide
                    || (scrolls && !was_uncloaked)
                    || !stage.area.overlaps(start_pose.rect);
                let needs_hidden_paint = slides_in
                    && self
                        .pending_hidden_paint
                        .get(&target.window)
                        .is_some_and(|&painted_ns| now_ns < painted_ns);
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
                // A hand can move an edge by a single pixel. The window itself would show that
                // at once, and its tile a little later.
                let (starts, ends) = (start_pose.rect, end_pose.rect);
                let is_small_step =
                    divider && (starts.width, starts.height) != (ends.width, ends.height);
                if (needs_hidden_paint || is_small_step || (unpainted && local_path.is_none()))
                    && initial_shape == TileTransitionShape::ConstantSize
                {
                    initial_shape = TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: divider,
                    };
                }
                // A local reflow starts on the image already on screen. A cached
                // layout dissolves in over it at launch.
                // A window that makes room while its workspace slides in starts larger than
                // its next layout, so that layout has to be fitted to the tile.
                let makes_room = !was_uncloaked
                    && !stage.is_workspace_slide
                    && (start_pose.rect.width != end_pose.rect.width
                        || start_pose.rect.height != end_pose.rect.height);
                // Next to the tiles that a key resizes, one that keeps its size is still there.
                // On a strip, that can be one that comes in from outside of the display.
                let rests = divider && (was_uncloaked || scrolls) && local_path.is_none();
                let live_move =
                    (local_reflow || rests) && initial_shape == TileTransitionShape::ConstantSize;
                // Every tile on screen starts from there, however well its next layout is
                // known. Otherwise the same command would look different each time.
                let stays_on_screen = was_uncloaked
                    && local_path.is_none()
                    && !stage.is_workspace_slide
                    && !divider
                    && !is_popin
                    && initial_shape != TileTransitionShape::ConstantSize;
                let defer_destination = self.config.gpu_surface_cache && stays_on_screen;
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
                    && !makes_room
                    && (!(stage.is_workspace_slide || scrolls)
                        || initial_shape.exposes_new_pixels())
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
                let knows_layout = defer_destination
                    && self
                        .pool
                        .lookup_layout(
                            target.window,
                            (end_pose.rect.width, end_pose.rect.height),
                            stage.scale,
                            current_title_hash,
                        )
                        .is_some();
                let returned = if (is_enter || workspace_return)
                    && cached_dest.is_none()
                    && !knows_layout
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
                // A new live picture is empty in its first frame. A slide that is interrupted
                // keeps the one it has, or its tiles would blink.
                let slides_on = (stage.is_workspace_slide || scrolls)
                    && initial_shape == TileTransitionShape::ConstantSize;
                let reuse_live = (live_move || slides_on)
                    && (was_active || stood_by)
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
                    self.pending_hidden_paint.insert(target.window, NEVER_NS);
                }
                let was_shown = was_active && node.hwnd == hwnd;
                // The overlay shows the window itself, so that picture only has to stop.
                let was_live = (was_shown || stood_by && node.hwnd == hwnd)
                    && node.pid == pid
                    && node.authoritative == AuthoritativeContent::LiveWindow;
                node.hwnd = hwnd;
                node.pid = pid;
                node.opening = openings.get(&hwnd).copied().unwrap_or_default();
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

                let (mut bg_hint, mut edge_bands_hint, _) =
                    self.pool.window_appearance_hint(target.window);

                // What the tile shows in its first frame:
                //
                // 1. On screen: what was there. The app's last layout at the new size, if
                //    there is one, dissolves in over it at launch.
                // 2. Hidden, or from another display: its layout at the new size, or an
                //    older picture that stands in for it.
                //
                // Every picture keeps its native scale (or one uniform DPI scale) and is
                // fitted to the tile. See `docs/motion.md`.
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
                // DWM pays for every frozen slice, so cover only an axis that moves.
                // A window that leaves for another display keeps its size on the way out.
                let least = if divider { 1 } else { 2 };
                let resizes = |now: i32, lengths: [i32; 2]| {
                    let mut lengths = lengths.iter();
                    !is_leave && lengths.any(|l| dpi_differs || l.abs_diff(now) >= least)
                };
                let resized_axes = (
                    resizes(
                        source_frame.width,
                        [start_pose.rect.width, end_pose.rect.width],
                    ),
                    resizes(
                        source_frame.height,
                        [start_pose.rect.height, end_pose.rect.height],
                    ),
                );
                node.edge_bars = self
                    .edge_fills
                    .bars(target.window)
                    .cloned()
                    .unwrap_or_default();
                // A new window gets its final size at once. What it shows until it has
                // painted that would be cut off or half empty, and jump a moment later. Or
                // the zoom of Windows would show inside of the tile. So its tile has only a
                // color for that long.
                let starts_bare = self.config.gpu_surface_cache
                    && was_uncloaked
                    && shape == TileTransitionShape::PopIn
                    && (node.opening.zoomed_ns > 0
                        || !node.opening.had_page
                        || source_frame.width.abs_diff(end_pose.rect.width) > 2
                        || source_frame.height.abs_diff(end_pose.rect.height) > 2);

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
                        StillSource::DwmFrozen(_) => "FrozenReturn",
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
                } else if interrupted_still
                    && !live_move
                    && let Some(carried) = node.take_visible_still()
                {
                    source_backing = Some(carried.still);
                    source_backing_kind = "Carried";
                    source_content_size = carried.size;
                    source_backing_dpi = carried.dpi;
                    authoritative_content = AuthoritativeContent::SourceSnapshot;
                } else if shape == TileTransitionShape::PopIn && was_uncloaked {
                    let id = (target.window, hwnd, pid);
                    let color = self.app_colors.of_new_window(id, look.dark);
                    bg_hint = Some(color);
                    look.is_glass |= shows_through(color[3]);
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

                    // A hidden window cannot be frozen. An old picture is better than
                    // holding every tile until it has painted.
                    if source_backing.is_none()
                        && self.config.gpu_surface_cache
                        && !was_uncloaked
                        && local_path.is_none()
                        && let Some((meta, old)) = self.pool.lookup_hidden(
                            target.window,
                            (end_pose.rect.width, end_pose.rect.height),
                            (source_frame.width, source_frame.height),
                            stage.scale,
                            current_title_hash,
                        )
                        && meta.hwnd == hwnd
                    {
                        source_backing = Some(StillSource::GpuSurface(old));
                        source_backing_kind = "OldLayout";
                        source_content_size =
                            (meta.content_width as i32, meta.content_height as i32);
                        source_backing_dpi = meta.scale.dpi_x;
                        authoritative_content = AuthoritativeContent::SourceSnapshot;
                        cache_hit = true;
                        cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                    }

                    // If the page is known at both sizes, both pictures move the same way from
                    // the start.
                    if source_backing.is_none()
                        && was_uncloaked
                        && self.config.gpu_surface_cache
                        && (source_dpi == 0 || source_dpi == stage.scale.dpi_x)
                    {
                        let mut layout_of = |rect: Rect| {
                            let size = (rect.width, rect.height);
                            let (window, title) = (target.window, current_title_hash);
                            let found = self.pool.lookup_layout(window, size, stage.scale, title);
                            let (_, picture) = found.filter(|(meta, _)| meta.hwnd == hwnd)?;
                            picture.layout()
                        };
                        if let Some(next) = layout_of(end_pose.rect)
                            && let Some(now) = layout_of(source_frame)
                        {
                            node.foresee(&now, &next);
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
                            && let size = (source_frame.width, source_frame.height)
                            // Its bars hardly change, even while the user works in it.
                            && let looks = self
                                .pool
                                .lookup_layout(
                                    target.window,
                                    size,
                                    stage.scale,
                                    current_title_hash,
                                )
                                .filter(|(meta, _)| {
                                    meta.hwnd == hwnd
                                        && meta.pid == pid
                                        && lookup_dpi == stage.scale.dpi_x
                                        && (meta.content_width, meta.content_height)
                                            == (size.0 as u32, size.1 as u32)
                                })
                            && let known = (Known {
                                fill: self.edge_fills.find_or_guess(
                                    (&self.dev.gpu, &self.dev.dcomp),
                                    target.window,
                                    current_title_hash,
                                    size,
                                    resized_axes,
                                ),
                                is_current: looks
                                    .as_ref()
                                    .is_some_and(|(meta, _)| meta.content_epoch >= return_key.epoch),
                                bars: looks.map(|(_, bars)| bars),
                            })
                            // Only what moves has to be frozen, if the rest is known.
                            && let cut = known
                                .bars
                                .as_ref()
                                .filter(|_| known.is_current)
                                .and_then(|bars| {
                                    let ends = (start_pose.rect, end_pose.rect);
                                    node.cut_between(bars, size, ends, (1.0, 1.0))
                                })
                            && let margins =
                                Margins::new(size, lookup_dpi, node.edge_bars.of(size))
                                    .see_through(shows_through(node.page_alpha))
                                    .around(cut.as_ref(), size)
                                    .only(resized_axes)
                            // A new picture would be empty in its first frame.
                            && let Some(bands) = was_live
                                .then(|| self.dev.freeze_live(node, size, margins, known.clone()))
                                .flatten()
                                .or_else(|| {
                                    let pad = (pad_l, pad_t);
                                    let source = HWND(hwnd as *mut _);
                                    self.dev
                                        .freeze_window(
                                            dest_hwnd, source, pad, size, margins, known,
                                        )
                                        .ok()
                                })
                        {
                            source_backing = Some(StillSource::DwmFrozen(bands));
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
                        } else if was_shown
                            && !was_uncloaked
                            && let Some(carried) = node.take_visible_still()
                        {
                            source_backing = Some(carried.still);
                            source_backing_kind = "Carried";
                            source_content_size = carried.size;
                            source_backing_dpi = carried.dpi;
                            authoritative_content = AuthoritativeContent::SourceSnapshot;
                        } else if was_shown
                            && !was_uncloaked
                            && let size = (source_frame.width, source_frame.height)
                            && let known = (Known {
                                fill: self.edge_fills.find_or_guess(
                                    (&self.dev.gpu, &self.dev.dcomp),
                                    target.window,
                                    current_title_hash,
                                    size,
                                    resized_axes,
                                ),
                                ..Known::default()
                            })
                            && let Some(bands) = self.dev.freeze_live(
                                node,
                                size,
                                Margins::new(size, lookup_dpi, None)
                                    .see_through(shows_through(node.page_alpha))
                                    .only(resized_axes),
                                known,
                            )
                        {
                            source_backing = Some(StillSource::DwmFrozen(bands));
                            source_backing_kind = "FrozenLive";
                            source_content_size = size;
                            source_backing_dpi = lookup_dpi;
                            authoritative_content = AuthoritativeContent::SourceSnapshot;
                            needs_sync = true;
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
                let reuse_live = reuse_live
                    && node
                        .live
                        .as_ref()
                        .is_some_and(|live| live.origin == (pad_l, pad_t));
                node.has_new_live = !reuse_live;
                let live_visual = if reuse_live {
                    node.live.take()
                } else if !(is_leave
                    || divider && !live_move
                    || covered_growth
                    || starts_bare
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

                // Without any picture, an old page in the app's own window is still better
                // than an empty tile that slides in, or that turns around on its way out.
                if source_backing.is_none() && !was_uncloaked && (slides_in || was_active) {
                    authoritative_content = AuthoritativeContent::LiveWindow;
                }

                // Guard against publishing an empty preview tile when shared-thumbnail
                // creation fails on a ConstantSize/PopIn/MonitorLeave move with no backing.
                if local_reflow && shape.exposes_new_pixels() && source_backing.is_none() {
                    self.cancel_and_hide();
                    return false;
                }
                if source_backing.is_none()
                    && live_visual.is_none()
                    && !starts_bare
                    && !(stage.is_workspace_slide && shape.exposes_new_pixels())
                {
                    node.reset_to_idle();
                    node.sm.apply(NodeEvent::Recover {
                        reason: RecoveryReason::EmergencyStop,
                    });
                    node.sm.apply(NodeEvent::RecoveryComplete);
                    timeline.leave_out(target.window);
                    continue;
                }

                // Layer 0 shows sampled colors only for a tile without any image.
                let dest_backing_kind: &'static str = if source_covers_end {
                    "AuthoritativeDest"
                } else if source_backing.is_some() {
                    "FittedSource"
                } else if starts_bare {
                    "AppColor"
                } else if shape.exposes_new_pixels() {
                    if edge_bands_hint.is_some() {
                        "SafeBands"
                    } else {
                        "SolidBackdrop"
                    }
                } else {
                    "None"
                };

                if bg_hint.is_none() && shape.exposes_new_pixels() {
                    // Another window has covered it all the time.
                    let id = (target.window, hwnd, pid);
                    bg_hint = Some(self.app_colors.of_new_window(id, look.dark));
                }

                node.needs_snapshot_sync = needs_sync;
                any_needs_snapshot_sync |= needs_sync;

                if node
                    .set_frame(&self.dev.gpu, &self.dev.dcomp, &mut self.frame_skins, look)
                    .is_err()
                    || node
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
                            stage.area,
                            start_pose,
                            end_pose,
                            source_frame,
                        )
                        .is_err()
                {
                    node.reset_to_idle();
                    timeline.leave_out(target.window);
                    continue;
                }

                if source_backing_kind != "None" {
                    // Even a guess is better than text that repeats up to the edge.
                    let fill = self.edge_fills.find_or_guess(
                        (&self.dev.gpu, &self.dev.dcomp),
                        target.window,
                        current_title_hash,
                        source_content_size,
                        resized_axes,
                    );
                    if let Some(fill) = fill {
                        let _ = node.fill_gaps(&self.dev.dcomp, source_content_size, &fill);
                    }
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
                            "SingleAuthSourceFit"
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

            if attached_count > 0 {
                let looks = Looks {
                    known: &mut self.edge_fills,
                    skins: &mut self.frame_skins,
                    config: &self.config,
                };
                stage.attach_others(&self.dev, looks, &mut order, is_known);
            }
            stage.finish_attachment(&self.dev, &order, focused_window, now_ns);
            if attached_count > 0 {
                any_prepared = true;
            } else {
                stage.hide_and_idle_all(now_ns);
            }
        }

        if !any_prepared {
            return false;
        }
        self.step("tree");
        self.commit_prepared_stages(
            timeline,
            now_ns,
            workspace_area,
            hwnd_by_window,
            any_needs_snapshot_sync,
        )
    }

    pub(super) fn step(&mut self, name: &'static str) {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        self.diag.step(name, now_ns);
    }
}

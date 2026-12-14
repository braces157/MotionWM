#[cfg(windows)]
use super::d3d11::D3d11Context;
#[cfg(windows)]
use super::gpu_cache::GpuSurfaceCache;
#[cfg(windows)]
use super::readiness::{CapturedFrame, ProbeTarget, RedrawReady};
#[cfg(windows)]
use super::shared_slide::{
    ResizeScene, ScenePhase, SharedSlide, SlideDevice, Still, TileMotion, monitor_frame_period_ns,
    trace_handoff_enabled, window_corner_radius_px,
};
use std::collections::HashMap;
use std::time::Instant;

use crate::displays::DisplayInfo;
use crate::lab::DisposableSurface;
use crate::layout::{Rect, WindowId};
use crate::render::composition::DwmThumbnail;
use crate::timeline::{
    EvaluatedTrack, FrameStatus, MotionTimeline, Pose, TrackTarget, intersect_rect,
};

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct LocalPath {
    start: Rect,
    end: Rect,
}

#[cfg(any(windows, test))]
impl LocalPath {
    // A transfer has two views of the same window, each at its own display's
    // pixel size. Slide them through the facing edges on the same clock.
    fn transfer(area: Rect, from: Rect, to: Rect) -> Option<Self> {
        let (local, remote, leaving) = match (area.overlaps(from), area.overlaps(to)) {
            (true, false) => (from, to, true),
            (false, true) => (to, from, false),
            _ => return None,
        };
        let mut outside = local;
        if remote.right() <= area.left() {
            outside.x = area.left() - local.width;
        } else if remote.left() >= area.right() {
            outside.x = area.right();
        } else if remote.bottom() <= area.top() {
            outside.y = area.top() - local.height;
        } else {
            outside.y = area.bottom();
        }
        let (start, end) = if leaving {
            (local, outside)
        } else {
            (outside, local)
        };
        Some(Self { start, end })
    }

    fn at(self, progress: f64) -> Rect {
        Pose::interpolate(Pose::opaque(self.start), Pose::opaque(self.end), progress).rect
    }
}

#[cfg(any(windows, test))]
fn should_submit_monitor_frame(
    last_submit_ns: u64,
    now_ns: u64,
    refresh_hz: Option<u32>,
    force: bool,
) -> bool {
    if force || last_submit_ns == 0 {
        return true;
    }
    let Some(hz) = refresh_hz.filter(|&hz| hz > 1) else {
        return true;
    };
    let min_interval_ns = (1_000_000_000u64 / u64::from(hz)) * 85 / 100;
    now_ns.saturating_sub(last_submit_ns) >= min_interval_ns
}

#[cfg(windows)]
struct WindowPreview {
    live: Option<DwmThumbnail>,
    path: Option<LocalPath>,
    current: Rect,
}

#[cfg(windows)]
impl WindowPreview {
    fn finish_path(&mut self) {
        if let Some(path) = self.path.take() {
            self.current = path.end;
        }
    }

    fn prepare(&mut self, area: Rect, target: TrackTarget) {
        let from = target.start.rect;
        let to = target.end.rect;
        let interrupted = self.path.is_some();
        self.path = if target.native_scale {
            LocalPath::transfer(area, from, to)
        } else {
            None
        };
        if interrupted && let Some(path) = &mut self.path {
            path.start = self.current;
        }
    }
}

#[cfg(windows)]
struct MonitorOverlay {
    area: Rect,
    dpi_x: u32,
    refresh_hz: Option<u32>,
    last_submit_ns: u64,
    skipped_dirty: bool,
    surface: DisposableSurface,
    desktop_bg: Option<DwmThumbnail>,
    thumbnails: HashMap<WindowId, WindowPreview>,
    workspace_slide: bool,
    shared: Option<SharedSlide>,
    resize: Option<ResizeScene>,
    retiring: Option<ResizeScene>,
    still_cache: HashMap<WindowId, Still>,
}

#[cfg(windows)]
impl MonitorOverlay {
    fn hide(&mut self) {
        self.surface.hide();
        if let Some(scene) = &mut self.resize {
            scene.drain_cacheable_stills(&mut self.still_cache);
        }
        self.shared = None;
        self.resize = None;
        self.retiring = None;
        self.thumbnails.clear();
        self.desktop_bg = None;
        self.workspace_slide = false;
        self.last_submit_ns = 0;
        self.skipped_dirty = false;
    }

    fn show(&self) {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, WS_EX_TOPMOST,
        };
        use windows::core::w;

        // Retargeting an existing animation must not raise it over the shell.
        if self.surface.is_native_visible() {
            return;
        }
        let mut previous = None;
        while let Ok(visual) = unsafe {
            FindWindowExW(
                None,
                previous,
                w!("CaelestiaShellWnd"),
                w!("CaelestiaVisual"),
            )
        } {
            previous = Some(visual);
            let mut bounds = RECT::default();
            if !crate::lab::is_native_hwnd_visible(visual.0 as isize)
                || unsafe { GetWindowLongW(visual, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 == 0
                || unsafe { GetWindowRect(visual, &mut bounds) }.is_err()
                || bounds.left > self.area.left()
                || bounds.top > self.area.top()
                || bounds.right < self.area.right()
                || bounds.bottom < self.area.bottom()
            {
                continue;
            }
            // Keep the preview in the topmost band, just below this monitor's rounded frame.
            if unsafe {
                SetWindowPos(
                    HWND(self.surface.raw_handle() as *mut _),
                    Some(visual),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                )
            }
            .is_ok()
            {
                return;
            }
            break;
        }
        self.surface.show_no_activate();
    }
}

/// Live per-monitor animated preview presenter using click-through nonactivating overlays,
/// stationary Explorer desktop thumbnails, persistent GPU texture caching, and native-scale
/// cropped live window thumbnails.
#[cfg(windows)]
pub struct OverlayPresenter {
    overlays: Vec<MonitorOverlay>,
    frame_buf: Vec<EvaluatedTrack>,
    slide_device: Option<SlideDevice>,
    gpu_cache: GpuSurfaceCache,
    gpu_surface_cache_enabled: bool,
    rounded_corners: bool,
    last_transfer_at: Option<Instant>,
    origin: Instant,
    primary_hz: Option<u32>,
}

#[cfg(windows)]
impl OverlayPresenter {
    pub fn new(
        displays: &[DisplayInfo],
        origin: Instant,
        compositor_slides: bool,
        gpu_surface_cache_enabled: bool,
        rounded_corners: bool,
    ) -> Self {
        let mut overlays = Vec::with_capacity(displays.len());
        for display in displays {
            let area = display.work_rect;
            if let Ok(surface) = DisposableSurface::create(area, true) {
                overlays.push(MonitorOverlay {
                    area,
                    dpi_x: display.dpi_x,
                    refresh_hz: display.refresh_hz,
                    last_submit_ns: 0,
                    skipped_dirty: false,
                    surface,
                    desktop_bg: None,
                    thumbnails: HashMap::new(),
                    workspace_slide: false,
                    shared: None,
                    resize: None,
                    retiring: None,
                    still_cache: HashMap::new(),
                });
            }
        }
        let mut presenter = Self {
            overlays,
            frame_buf: Vec::with_capacity(32),
            slide_device: None,
            gpu_cache: GpuSurfaceCache::default(),
            gpu_surface_cache_enabled,
            rounded_corners,
            last_transfer_at: None,
            origin,
            primary_hz: displays
                .iter()
                .find(|display| display.is_primary)
                .and_then(|display| display.refresh_hz),
        };
        presenter.set_compositor_slides(compositor_slides);
        presenter
    }

    pub fn gpu_context(&self) -> Option<D3d11Context> {
        self.slide_device.as_ref().map(SlideDevice::gpu_context)
    }

    pub fn set_gpu_surface_cache(&mut self, enabled: bool) {
        if !enabled {
            self.gpu_cache.clear();
        }
        self.gpu_surface_cache_enabled = enabled;
    }

    pub fn set_rounded_corners(&mut self, rounded_corners: bool) {
        self.rounded_corners = rounded_corners;
    }

    pub fn set_compositor_slides(&mut self, enabled: bool) {
        if !enabled {
            self.gpu_cache.clear();
            for overlay in &mut self.overlays {
                overlay.still_cache.clear();
            }
        }
        self.slide_device = if enabled {
            SlideDevice::new(self.origin)
                .map_err(SlideDevice::fallback)
                .ok()
        } else {
            None
        };
    }

    /// A native slide may have advanced since the last UI thread callback.
    pub fn sync_composed(
        &mut self,
        area: Option<Rect>,
        timeline: &mut MotionTimeline,
        now_ns: u64,
    ) {
        if self.overlays.iter().any(|overlay| {
            (overlay.shared.is_some()
                || overlay
                    .resize
                    .as_ref()
                    .is_some_and(|scene| scene.phase.is_animating()))
                && match area {
                    Some(rect) => overlay.workspace_slide && overlay.area == rect,
                    None => !overlay.workspace_slide,
                }
        }) && let Some(last_ns) = self
            .slide_device
            .as_ref()
            .and_then(SlideDevice::last_frame_ns)
        {
            timeline.sync_composed_pose(now_ns, last_ns);
            // Transfer paths are display-local and differ from the model's
            // virtual-desktop track. Reverse from each display's painted pose.
            if area.is_none() {
                for overlay in &mut self.overlays {
                    if overlay
                        .resize
                        .as_ref()
                        .is_some_and(|scene| scene.phase.is_animating())
                    {
                        for (&window, preview) in &mut overlay.thumbnails {
                            if let Some(path) = preview.path {
                                preview.current = path.at(timeline.track_progress(window));
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.overlays.iter().any(|overlay| {
            overlay.desktop_bg.is_some() || overlay.shared.is_some() || overlay.resize.is_some()
        })
    }

    pub fn has_post_slide_hold(&self) -> bool {
        self.overlays.iter().any(|overlay| {
            overlay
                .resize
                .as_ref()
                .is_some_and(ResizeScene::has_post_slide_hold)
        })
    }

    pub fn tick_post_slide_hold(&mut self, now_ns: u64) {
        self.poll_handoffs(now_ns);
        self.hide_completed_previews();
    }

    fn hide_completed_previews(&mut self) {
        for overlay in &mut self.overlays {
            if !overlay
                .resize
                .as_ref()
                .is_some_and(ResizeScene::has_post_slide_hold)
            {
                if trace_handoff_enabled() && overlay.resize.is_some() {
                    let generation = overlay.resize.as_ref().map_or(0, |s| s.generation);
                    eprintln!(
                        "[handoff] hide gen={} area={:?} at_ms={:.1} gpu_cache={:?}",
                        generation,
                        overlay.area,
                        self.origin.elapsed().as_secs_f64() * 1e3,
                        self.gpu_cache.stats()
                    );
                }
                overlay.hide();
            }
        }
    }

    fn commit_resize_scenes(&mut self, timeline: &mut MotionTimeline) -> Option<u64> {
        let (Some(device), Some(timing)) = (&self.slide_device, timeline.resize_timing()) else {
            for overlay in &mut self.overlays {
                if let Some(scene) = &mut overlay.resize {
                    scene.phase = ScenePhase::StaticFallback;
                }
            }
            return None;
        };
        // Commit all monitor paths together after the initial stills and real
        // placements are ready. Do not re-submit their COM properties per tick.
        let schedule = (|| -> windows::core::Result<()> {
            let begin = device.begin_time(timing)?;
            for overlay in &mut self.overlays {
                let Some(scene) = &mut overlay.resize else {
                    continue;
                };
                for track in timeline.slide_targets() {
                    if let Some(preview) = overlay.thumbnails.get(&track.window) {
                        let end = preview.path.map_or(track.end.rect, |path| path.end);
                        let tile_timing =
                            timeline.track_resize_timing(track.window).unwrap_or(timing);
                        device.animate_tile(
                            scene,
                            track.window,
                            preview.current,
                            end,
                            tile_timing,
                            begin,
                        )?;
                    }
                }
            }
            device.commit()
        })();
        if let Err(err) = schedule {
            SlideDevice::fallback(err);
            for overlay in &mut self.overlays {
                if let Some(scene) = &mut overlay.resize {
                    scene.phase = ScenePhase::StaticFallback;
                }
            }
            // Replace any partially assigned animations with static values.
            let now_ns = self.origin.elapsed().as_nanos() as u64;
            let _ = timeline.evaluate_frame(now_ns, &mut self.frame_buf);
            self.submit_dirty_tracks(None, timeline, now_ns, true);
            None
        } else {
            timeline.commit_slide_timing(timing);
            for overlay in &mut self.overlays {
                if let Some(scene) = &mut overlay.resize {
                    scene.phase = ScenePhase::Animating;
                }
            }
            Some(timing.start_ns.saturating_add(timing.duration_ns))
        }
    }

    pub fn after_placement(
        &mut self,
        timeline: &mut MotionTimeline,
        hwnd_by_window: &HashMap<WindowId, isize>,
    ) -> Vec<ProbeTarget> {
        if !self.overlays.iter().any(|o| o.resize.is_some()) {
            return Vec::new();
        }
        // Freeze the source before starting the first visible frame.
        let fresh_start = timeline.needs_start_frame();
        let slowest = self
            .overlays
            .iter()
            .filter(|overlay| {
                overlay.resize.as_ref().is_some_and(|scene| {
                    scene.waiting_for_pixels || (fresh_start && scene.needs_snapshot())
                })
            })
            .filter_map(|overlay| overlay.refresh_hz)
            .filter(|&hz| hz > 1)
            .min();
        if let Some(hz) = slowest {
            let placed = self.origin.elapsed().as_nanos() as u64;
            timeline.wait_for_resize_frame(placed, hz);
        }
        let Some(deadline_ns) = self.commit_resize_scenes(timeline) else {
            return Vec::new();
        };
        let mut targets = Vec::new();
        for overlay in &self.overlays {
            if let Some(scene) = &overlay.resize {
                targets.extend(scene.probe_targets(hwnd_by_window, deadline_ns));
            }
        }
        targets
    }

    pub fn on_redraw_ready(
        &mut self,
        ready: RedrawReady,
        captured: Option<CapturedFrame>,
        now_ns: u64,
    ) {
        let Some(device) = &self.slide_device else {
            return;
        };
        if self.gpu_surface_cache_enabled
            && let Some(frame) = captured
            && frame.generation == ready.generation
            && let Some((target_rect, dpi_x)) = self.overlays.iter().find_map(|overlay| {
                overlay
                    .resize
                    .as_ref()
                    .filter(|scene| {
                        scene.phase.is_animating() && scene.generation == ready.generation
                    })
                    .and_then(|scene| scene.tile_end_rect(ready.window))
                    .map(|rect| (rect, overlay.dpi_x))
            })
        {
            let _ = self.gpu_cache.upload_from_texture(
                &device.gpu_context(),
                device.dcomp(),
                ready.window,
                target_rect,
                dpi_x,
                &frame.texture,
                frame.width,
                frame.height,
                frame.frame_qpc_100ns,
            );
        }
        let mut dirty = false;
        for overlay in &mut self.overlays {
            let Some(scene) = overlay.resize.as_mut() else {
                continue;
            };
            if !scene.phase.is_animating() || scene.generation != ready.generation {
                continue;
            }
            match device.mark_tile_ready(scene, ready, now_ns) {
                Ok(changed) => dirty |= changed,
                Err(err) => {
                    SlideDevice::fallback(err);
                    overlay.hide();
                }
            }
        }
        if dirty && let Err(err) = device.commit() {
            SlideDevice::fallback(err);
        }
    }

    pub fn poll_handoffs(&mut self, now_ns: u64) {
        let Some(device) = &self.slide_device else {
            return;
        };
        let mut dirty = false;
        for overlay in &mut self.overlays {
            let Some(scene) = overlay.resize.as_mut() else {
                continue;
            };
            if !scene.phase.is_animating() {
                continue;
            }
            match device.poll_scene_handoffs(scene, now_ns) {
                Ok(changed) => dirty |= changed,
                Err(err) => {
                    SlideDevice::fallback(err);
                    overlay.hide();
                }
            }
        }
        if dirty && let Err(err) = device.commit() {
            SlideDevice::fallback(err);
        }
    }

    pub fn overlay_handles(&self) -> Vec<isize> {
        self.overlays
            .iter()
            .map(|o| o.surface.raw_handle())
            .collect()
    }

    /// Rebuilds overlay surfaces after a monitor hotplug or DPI change.
    pub fn rebuild(
        &mut self,
        displays: &[DisplayInfo],
        compositor_slides: bool,
        gpu_surface_cache_enabled: bool,
        rounded_corners: bool,
    ) {
        *self = Self::new(
            displays,
            self.origin,
            compositor_slides,
            gpu_surface_cache_enabled,
            rounded_corners,
        );
    }

    /// Prepares stationary desktop thumbnails and window thumbnails BEFORE real window bounds move.
    pub fn prepare_transition(
        &mut self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
        workspace_area: Option<Rect>,
        targets: &[TrackTarget],
        hwnd_by_window: &HashMap<WindowId, isize>,
        divider: bool,
    ) -> bool {
        let is_monitor_transfer = workspace_area.is_none()
            && self.overlays.len() > 1
            && targets.iter().any(|t| {
                self.overlays
                    .iter()
                    .any(|o| o.area.overlaps(t.start.rect) != o.area.overlaps(t.end.rect))
            });
        let recent_transfer = is_monitor_transfer
            && self
                .last_transfer_at
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(750));
        if is_monitor_transfer {
            self.last_transfer_at = Some(Instant::now());
        }
        // Keep failed or incompatible shared roots alive until the legacy frame is ready.
        let mut retiring = Vec::new();
        for overlay in &mut self.overlays {
            // Off-screen slide endpoints can fall inside the neighboring monitor.
            let affected = workspace_area.map_or_else(
                || {
                    targets.iter().any(|t| {
                        intersect_rect(t.start.rect, overlay.area).is_some()
                            || intersect_rect(t.end.rect, overlay.area).is_some()
                    })
                },
                |area| area == overlay.area,
            );
            if !affected {
                if workspace_area.is_none() || !overlay.workspace_slide {
                    overlay.hide();
                }
                continue;
            }
            let interrupted_swap = overlay.shared.is_some() && !overlay.workspace_slide;
            overlay.workspace_slide = workspace_area.is_some();
            if overlay.workspace_slide {
                overlay.resize = None;
                timeline.set_slide_refresh(overlay.refresh_hz);
            }
            if divider
                && let Some(scene) = &mut overlay.resize
                && scene.retarget_divider(timeline.generation(), targets)
            {
                overlay.last_submit_ns = 0;
                continue;
            }
            let timing = if overlay.workspace_slide {
                timeline.compositor_timing(self.primary_hz)
            } else {
                timeline.swap_timing(overlay.area, overlay.refresh_hz, interrupted_swap)
            };
            if let Some(device) = &self.slide_device
                && let Some(timing) = timing
                && overlay.desktop_bg.is_none()
                && overlay.resize.is_none()
            {
                match device.start(
                    overlay.surface.raw_handle(),
                    overlay.area,
                    timeline,
                    hwnd_by_window,
                    timing,
                    &mut overlay.shared,
                ) {
                    Ok(true) => {
                        timeline.commit_slide_timing(timing);
                        continue;
                    }
                    Ok(false) => {}
                    Err(err) => SlideDevice::fallback(err),
                }
            }
            overlay.last_submit_ns = 0;
            overlay.skipped_dirty = false;
            overlay
                .thumbnails
                .retain(|id, _| targets.iter().any(|t| t.window == *id));
            let dest = overlay.surface.raw_handle();
            let mut scene = if !overlay.workspace_slide
                && targets.iter().any(|t| t.native_scale || t.start != t.end)
                && let Some(device) = &self.slide_device
            {
                device
                    .resize_scene(
                        dest,
                        overlay.area,
                        timeline.generation(),
                        overlay.dpi_x,
                        monitor_frame_period_ns(overlay.refresh_hz),
                        window_corner_radius_px(overlay.dpi_x, self.rounded_corners),
                        recent_transfer,
                        overlay.resize.as_ref(),
                        overlay.shared.as_ref(),
                    )
                    .map_err(SlideDevice::fallback)
                    .ok()
            } else {
                None
            };
            if let Some(slide) = overlay.shared.take() {
                retiring.push(slide);
            }
            for &target in targets {
                let Some(&source) = hwnd_by_window.get(&target.window) else {
                    continue;
                };
                if !overlay.workspace_slide
                    && !overlay.area.overlaps(target.start.rect)
                    && !overlay.area.overlaps(target.end.rect)
                {
                    overlay.thumbnails.remove(&target.window);
                    continue;
                }
                let preview = overlay
                    .thumbnails
                    .entry(target.window)
                    .or_insert(WindowPreview {
                        live: None,
                        path: None,
                        current: target.start.rect,
                    });
                preview.prepare(overlay.area, target);
                if interrupted_swap
                    && let Some(path) = &mut preview.path
                    && !overlay.area.overlaps(path.end)
                    && let Some(rendered) =
                        timeline.slide_targets().find(|t| t.window == target.window)
                {
                    path.start = rendered.start.rect;
                }
                if let Some(tree) = &mut scene
                    && let Some(device) = &self.slide_device
                {
                    let motion = match preview.path {
                        None if divider && target.native_scale => TileMotion::Divider,
                        None => TileMotion::Resize,
                        Some(path) if overlay.area.overlaps(path.end) => TileMotion::Enter,
                        Some(_) => TileMotion::Leave,
                    };
                    let start_pose = timeline
                        .slide_targets()
                        .find(|t| t.window == target.window)
                        .map_or(target.start, |t| t.start);
                    if let Err(err) = device.attach_tile(
                        tree,
                        overlay.resize.as_mut(),
                        &mut overlay.still_cache,
                        self.gpu_surface_cache_enabled
                            .then_some(&mut self.gpu_cache),
                        source,
                        target.window,
                        start_pose,
                        target.end,
                        motion,
                    ) {
                        SlideDevice::fallback(err);
                        scene = None;
                    }
                }
            }
            if scene.is_some() {
                overlay.desktop_bg = None;
                for preview in overlay.thumbnails.values_mut() {
                    preview.live = None;
                }
                // Keep the old DWM handles alive until the new composition
                // tree has been committed. Unregistering first flashes wallpaper.
                overlay.retiring = overlay.resize.take();
            } else {
                overlay.retiring = None;
                if overlay.desktop_bg.is_none() {
                    overlay.desktop_bg =
                        DwmThumbnail::register_stationary_desktop(dest, overlay.area)
                            .ok()
                            .flatten();
                }
                for target in targets {
                    if let Some(preview) = overlay.thumbnails.get_mut(&target.window)
                        && preview.live.is_none()
                        && let Some(&hwnd) = hwnd_by_window.get(&target.window)
                    {
                        preview.live = DwmThumbnail::register(dest, hwnd).ok();
                    }
                }
                if overlay
                    .thumbnails
                    .values()
                    .any(|preview| preview.live.is_none())
                {
                    overlay.hide();
                    continue;
                }
            }
            overlay.resize = scene;
        }

        self.present_frame(timeline, now_ns, workspace_area);
        if !timeline.is_active() {
            return false;
        }
        let mut prepared = false;
        for overlay in &mut self.overlays {
            if workspace_area.is_some_and(|area| area != overlay.area) {
                continue;
            }
            if overlay.shared.is_none()
                && overlay.resize.is_none()
                && (overlay.thumbnails.is_empty() || overlay.desktop_bg.is_none())
            {
                overlay.hide();
            } else {
                overlay.show();
                prepared = true;
            }
        }
        // Freeze the wide/tall source before placement replaces its client
        // surface. Both displays share one device, so wait just once.
        if workspace_area.is_none()
            && self.overlays.iter().any(|overlay| {
                overlay
                    .resize
                    .as_ref()
                    .is_some_and(ResizeScene::needs_snapshot)
            })
            && let Some(device) = &self.slide_device
            && let Err(err) = device.finish_snapshot()
        {
            eprintln!("MotionWM could not confirm the resize snapshot: {err}");
        }
        prepared
    }

    /// Evaluates one frame at shared monotonic timestamp `now_ns`, updating only dirty thumbnails.
    pub fn present_frame(
        &mut self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
        workspace_area: Option<Rect>,
    ) {
        let status = timeline.evaluate_frame(now_ns, &mut self.frame_buf);
        if let FrameStatus::Active { dirty_count } = status {
            self.poll_handoffs(now_ns);
            if self.overlays.iter().any(|overlay| {
                workspace_area.is_none_or(|area| area == overlay.area)
                    && (overlay
                        .resize
                        .as_ref()
                        .is_some_and(|scene| matches!(scene.phase, ScenePhase::StaticFallback))
                        || ((dirty_count > 0 || overlay.skipped_dirty)
                            && overlay.desktop_bg.is_some()))
            }) {
                self.submit_dirty_tracks(workspace_area, timeline, now_ns, false);
            }
        }
        if !matches!(status, FrameStatus::Active { .. }) {
            self.poll_handoffs(now_ns);
            if workspace_area.is_some() {
                self.hide_preview(workspace_area);
            } else {
                // DComp advances without updating WindowPreview on every tick.
                // A repaint hold can keep these objects alive after the slide.
                for overlay in &mut self.overlays {
                    if overlay
                        .resize
                        .as_ref()
                        .is_some_and(ResizeScene::has_post_slide_hold)
                    {
                        for preview in overlay.thumbnails.values_mut() {
                            preview.finish_path();
                        }
                    }
                }
                self.hide_completed_previews();
            }
        }
    }

    fn submit_dirty_tracks(
        &mut self,
        workspace_area: Option<Rect>,
        timeline: &MotionTimeline,
        now_ns: u64,
        force: bool,
    ) {
        let progress = timeline.window_progress();
        let duration = timeline
            .resize_timing()
            .map_or(0, |timing| timing.duration_ns);
        let any_dirty = self.frame_buf.iter().any(|track| track.dirty);
        let mut staged = false;
        for overlay in &mut self.overlays {
            if workspace_area.is_some_and(|area| area != overlay.area) {
                continue;
            }
            if overlay.shared.is_some()
                || overlay
                    .resize
                    .as_ref()
                    .is_some_and(|scene| !matches!(scene.phase, ScenePhase::StaticFallback))
            {
                continue;
            }
            if !should_submit_monitor_frame(
                overlay.last_submit_ns,
                now_ns,
                overlay.refresh_hz,
                force,
            ) {
                if any_dirty {
                    overlay.skipped_dirty = true;
                }
                continue;
            }
            let flush_skipped = overlay.skipped_dirty;
            let mut failed = false;
            for track in &self.frame_buf {
                // A late image handoff may still be fading after rounding
                // has stopped the last few pixels of movement.
                if !track.dirty && !flush_skipped && overlay.resize.is_none() {
                    continue;
                }
                if let Some(thumb) = overlay.thumbnails.get_mut(&track.window) {
                    thumb.current = thumb.path.map_or(track.pose.rect, |path| path.at(progress));
                    if let Some(scene) = &mut overlay.resize {
                        if let Err(err) = scene.position(
                            track.window,
                            thumb.current,
                            track.pose.alpha,
                            now_ns,
                            duration,
                        ) {
                            SlideDevice::fallback(err);
                            overlay.hide();
                            failed = true;
                            break;
                        }
                    } else if let Some(live) = &thumb.live {
                        let _ = live.present(
                            thumb.current,
                            overlay.area,
                            track.pose.alpha,
                            track.native_scale,
                        );
                    }
                }
            }
            if failed {
                continue;
            }
            if let Some(scene) = &overlay.resize {
                if let Err(err) = scene.stage_root() {
                    SlideDevice::fallback(err);
                    overlay.hide();
                    continue;
                }
                staged = true;
            }
            overlay.last_submit_ns = now_ns.max(1);
            overlay.skipped_dirty = false;
        }
        // Commit is device-wide. A reversal reparents a frozen visual from
        // the old tree, so both displays need their new roots before either
        // can publish the detach. Keep the outgoing handles until then.
        if staged && let Some(device) = &self.slide_device {
            let result = device.commit();
            for overlay in &mut self.overlays {
                if workspace_area.is_none_or(|area| area == overlay.area)
                    && overlay
                        .resize
                        .as_ref()
                        .is_some_and(|scene| matches!(scene.phase, ScenePhase::StaticFallback))
                {
                    if result.is_err() {
                        overlay.hide();
                    } else {
                        overlay.retiring = None;
                    }
                }
            }
            if let Err(err) = result {
                SlideDevice::fallback(err);
            }
        }
    }

    /// Immediately removes a disappeared window's thumbnail without dropping active siblings.
    pub fn remove_source(&mut self, window: WindowId, mut cancel: impl FnMut(Rect)) {
        self.gpu_cache.remove_window(window);
        for overlay in &mut self.overlays {
            overlay.still_cache.remove(&window);
            if let Some(slide) = &mut overlay.shared {
                if !matches!(slide.remove_source(window), Ok(true)) {
                    cancel(overlay.area);
                    overlay.hide();
                }
            } else if overlay.thumbnails.remove(&window).is_some()
                && (overlay.thumbnails.is_empty() || overlay.resize.is_some())
            {
                overlay.hide();
            }
        }
    }

    pub fn hide_preview(&mut self, workspace_area: Option<Rect>) {
        for overlay in &mut self.overlays {
            if workspace_area.is_none_or(|area| area == overlay.area) {
                overlay.hide();
            }
        }
    }

    /// Immediately hides all overlays and releases all DWM thumbnails (including desktop background).
    pub fn cancel_and_hide(&mut self) {
        self.hide_preview(None);
    }
}

#[cfg(windows)]
impl Drop for OverlayPresenter {
    fn drop(&mut self) {
        self.cancel_and_hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn reverse_during_repaint_starts_at_the_arrived_tile() {
        let primary = Rect::new(105, 18, 2757, 1764);
        let portrait = Rect::new(-1022, 10, 1012, 1900);
        let a = Rect::new(119, 32, 1354, 1736);
        let b = Rect::new(-1012, 20, 992, 1880);
        for area in [primary, portrait] {
            let incoming = LocalPath::transfer(area, a, b).unwrap();
            let mut preview = WindowPreview {
                live: None,
                path: Some(incoming),
                current: incoming.start,
            };
            preview.finish_path();
            preview.prepare(
                area,
                TrackTarget {
                    window: WindowId(1),
                    start: crate::timeline::Pose::opaque(b),
                    end: crate::timeline::Pose::opaque(a),
                    native_scale: true,
                },
            );
            let back = preview.path.unwrap();
            assert_eq!(back.start, incoming.end);
            assert_eq!(back.end, incoming.start);
            assert_ne!(back.start, back.end);
        }
    }

    #[test]
    fn mixed_dpi_transfer_keeps_both_views_full_height_and_against_the_seam() {
        let portrait = Rect::new(-1022, 10, 1012, 1900);
        let primary = Rect::new(105, 18, 2757, 1764);
        let small = Rect::new(-509, 20, 489, 1880);
        let large = Rect::new(119, 32, 2729, 1736);
        let exit = LocalPath::transfer(primary, large, small).unwrap();
        let enter = LocalPath::transfer(portrait, large, small).unwrap();
        assert_eq!(exit.at(0.0), large);
        assert_eq!(enter.at(1.0), small);
        assert!(!primary.overlaps(exit.at(1.0)));
        assert!(!portrait.overlaps(enter.at(0.0)));
        for n in 1..100 {
            let p = n as f64 / 100.;
            assert_eq!(exit.at(p).height, large.height);
            assert_eq!(enter.at(p).height, small.height);
            let sibling = LocalPath {
                start: Rect::new(-1012, 20, 992, 1880),
                end: Rect::new(-1012, 20, 488, 1880),
            }
            .at(p);
            assert!((10..=15).contains(&(enter.at(p).x - sibling.right())));
        }
        assert_eq!(
            LocalPath::transfer(primary, small, large).unwrap().start,
            exit.end
        );
        assert!(LocalPath::transfer(primary, large, large).is_none());
    }

    #[test]
    fn vertical_entry_and_reversal_keep_the_current_screen_pose() {
        let area = Rect::new(0, 0, 1600, 900);
        let tile = Rect::new(10, 10, 1580, 880);
        let above = Rect::new(10, -1090, 1800, 1080);
        let from_above = LocalPath::transfer(area, above, tile).unwrap();
        assert_eq!(from_above.start.bottom(), area.top());
        let current = from_above.at(0.4);
        let mut back = LocalPath::transfer(area, tile, above).unwrap();
        back.start = current;
        assert_eq!(back.at(0.), current);
        assert!(!back.at(1.).overlaps(area));
    }

    #[test]
    fn legacy_fallback_paces_each_monitor_to_its_own_refresh_cadence() {
        // First frame (last_submit_ns == 0) and forced frames always submit.
        assert!(should_submit_monitor_frame(
            0,
            1_000_000_000,
            Some(60),
            false
        ));
        assert!(should_submit_monitor_frame(
            1_000_000_000,
            1_001_000_000,
            Some(60),
            true
        ));
        // Unknown or degenerate refresh rates do not throttle.
        assert!(should_submit_monitor_frame(
            1_000_000_000,
            1_001_000_000,
            None,
            false
        ));
        assert!(should_submit_monitor_frame(
            1_000_000_000,
            1_001_000_000,
            Some(1),
            false
        ));

        // Drive both a 120 Hz and a 60 Hz display on a shared 120 Hz clock.
        let step_120hz = 1_000_000_000u64 / 120;
        let base_ns = 1_000_000_000u64;
        let mut last_120 = 0u64;
        let mut last_60 = 0u64;
        let mut submits_120 = 0u32;
        let mut submits_60 = 0u32;

        for tick in 0..12 {
            let now_ns = base_ns + tick * step_120hz;
            if should_submit_monitor_frame(last_120, now_ns, Some(120), false) {
                last_120 = now_ns;
                submits_120 += 1;
            }
            if should_submit_monitor_frame(last_60, now_ns, Some(60), false) {
                last_60 = now_ns;
                submits_60 += 1;
            }
        }

        assert_eq!(submits_120, 12);
        assert_eq!(submits_60, 6);
    }
}

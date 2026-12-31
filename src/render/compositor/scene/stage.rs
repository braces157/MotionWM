use super::*;
use crate::render::compositor::scheduler::win_sched::Fade;
use crate::render::compositor::window_node::{
    fill_1x1_surface,
    glass::{Glass, Passing, Veil},
};
use crate::win32::order::WindowOrder;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_LAYER,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM};

type CreateSharedFn = unsafe extern "system" fn(
    HWND,
    HWND,
    u32,
    *mut DWM_THUMBNAIL_PROPERTIES,
    *mut c_void,
    *mut *mut c_void,
    *mut isize,
) -> HRESULT;

/// How long the overlay takes to fade out over the real windows. They look the same
/// except for a few pixels of the shadow, or an app's last-minute change.
pub(super) const FADE_NS: u64 = 45_000_000;
/// The overlay's tiles stay until it has left the screen, which takes DWM a frame.
/// Without them it would show the bare wallpaper for that long.
const LEAVE_NS: u64 = 50_000_000;
/// DWM has noticed by then that it is gone, also on a display with 60 Hz.
const NOTICED: Duration = Duration::from_millis(25);

const DWM_TNP_FREEZE: u32 = 0x0010_0000;
const DWM_TNP_ENABLE3D: u32 = 0x0400_0000;

pub(super) struct SharedCompositorDevice {
    pub(super) gpu: D3d11Context,
    pub(super) dcomp: IDCompositionDesktopDevice,
    create_shared: Option<CreateSharedFn>,
}

impl Drop for SharedCompositorDevice {
    /// DirectComposition keeps a visual that had content, and the whole device with it,
    /// until the next commit after the visual is gone. So everything that was made with the
    /// device has to go first.
    fn drop(&mut self) {
        let _ = unsafe { self.dcomp.Commit() };
    }
}

impl SharedCompositorDevice {
    pub(super) fn new() -> Result<Self> {
        let gpu = D3d11Context::new().map_err(|_| E_FAIL)?;
        let dcomp: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }?;
        let create_shared = Some(load_shared_thumbnail_fn().ok_or(E_FAIL)?);
        Ok(Self {
            gpu,
            dcomp,
            create_shared,
        })
    }

    pub(super) fn create_shared_thumbnail(
        &self,
        dest: HWND,
        source: HWND,
        crop: Rect,
        width: i32,
        height: i32,
        frozen: bool,
    ) -> Result<(IDCompositionVisual2, SharedThumbHandle)> {
        let Some(create_fn) = self.create_shared else {
            return Err(E_FAIL.into());
        };
        let mut props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE
                | DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_ENABLE3D
                | if frozen { DWM_TNP_FREEZE } else { 0 },
            rcSource: RECT {
                left: crop.x,
                top: crop.y,
                right: crop.right(),
                bottom: crop.bottom(),
            },
            rcDestination: RECT {
                left: 0,
                top: 0,
                right: width.max(1),
                bottom: height.max(1),
            },
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
        };
        let mut thumb = SharedThumbHandle(0);
        let mut raw = std::ptr::null_mut();
        let hr = unsafe {
            create_fn(
                dest,
                source,
                0,
                &mut props,
                self.dcomp.as_raw(),
                &mut raw,
                &mut thumb.0,
            )
        };
        hr.ok()?;
        if raw.is_null() || thumb.0 == 0 {
            return Err(E_FAIL.into());
        }
        let unknown = unsafe { IUnknown::from_raw(raw) };
        Ok((unknown.cast()?, thumb))
    }

    /// Freezes the visible frame of a window. `pad` is the frame's offset inside
    /// the window's raw bounds.
    pub(super) fn freeze_window(
        &self,
        dest: HWND,
        source: HWND,
        pad: (i32, i32),
        size: (i32, i32),
        margins: Margins,
        known: Known,
    ) -> Result<FrozenBands> {
        FrozenBands::capture(&self.dcomp, size, margins, known, |piece| {
            let part = piece.part;
            let (w, h) = (part.width, part.height);
            let crop = Rect::new(pad.0 + part.x, pad.1 + part.y, w, h);
            let (visual, thumb) = self.create_shared_thumbnail(dest, source, crop, w, h, true)?;
            piece.alone().cut(&self.dcomp, &visual)?;
            Ok((visual, thumb))
        })
    }

    /// Freezes the live picture that a tile has on screen. A hidden window can only be
    /// frozen this way: a new picture of it would be empty at first.
    pub(super) fn freeze_live(
        &self,
        node: &mut WindowNode,
        size: (i32, i32),
        margins: Margins,
        known: Known,
    ) -> Option<FrozenBands> {
        // It has to show the whole window.
        let shows_all = [node.source_frame, node.end_pose.rect]
            .iter()
            .all(|r| size.0.abs_diff(r.width) <= 1 && size.1.abs_diff(r.height) <= 1);
        if node.authoritative != AuthoritativeContent::LiveWindow || !shows_all {
            return None;
        }
        let live = node.live.take()?;
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_FREEZE,
            ..Default::default()
        };
        if unsafe { DwmUpdateThumbnailProperties(live._thumb.0, &props) }.is_err() {
            node.live = Some(live);
            return None;
        }
        let mut frozen = Some((live.visual, live._thumb));
        FrozenBands::capture(&self.dcomp, size, margins, known, |piece| {
            let (visual, thumb) = frozen.take().ok_or(E_FAIL)?;
            piece.cut(&self.dcomp, &visual)?;
            Ok((visual, thumb))
        })
        .ok()
    }
}

fn load_shared_thumbnail_fn() -> Option<CreateSharedFn> {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    unsafe { RtlGetVersion(&mut version) }.ok().ok()?;
    if !cfg!(target_arch = "x86_64") || version.dwBuildNumber < 22000 {
        return None;
    }
    let dwm = unsafe { GetModuleHandleW(w!("dwmapi.dll")) }.ok()?;
    let proc = unsafe { GetProcAddress(dwm, PCSTR(147usize as *const u8)) }?;
    Some(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateSharedFn>(proc)
    })
}

/// The desktop behind the tiles.
pub(super) struct Wallpaper {
    /// The window that Explorer draws it in, and its place.
    pub(super) source: (isize, Rect),
    floor: IDCompositionVisual2,
    picture: IDCompositionVisual2,
    _thumb: SharedThumbHandle,
}

/// Explorer's window for the wallpaper, and its place.
pub(super) fn desktop_window() -> Option<(isize, Rect)> {
    let shell = Win32Backend::shell_window();
    let bounds = (shell != 0).then(|| Win32Backend::new().extended_frame_bounds(shell));
    Some((shell, bounds??))
}

impl MonitorStage {
    pub(super) fn build_all(
        displays: &[DisplayInfo],
        dev: &SharedCompositorDevice,
    ) -> Result<Vec<Self>> {
        let levels = crate::render::compositor::color::hdr_white_levels();
        displays
            .iter()
            .enumerate()
            .map(|(index, display)| {
                let scale = SnapshotScale {
                    dpi_x: display.dpi_x,
                    hdr_white_level: levels.get(&display.device_name).copied(),
                };
                Self::new(index as u32, display, scale, dev)
            })
            .collect()
    }

    fn new(
        monitor_id: u32,
        display: &DisplayInfo,
        scale: SnapshotScale,
        dev: &SharedCompositorDevice,
    ) -> Result<Self> {
        let area = display.work_rect;
        let surface = DisposableSurface::create_dcomp(area).map_err(|_| E_FAIL)?;
        let dest_hwnd = HWND(surface.raw_handle() as *mut _);
        let target = unsafe { dev.dcomp.CreateTargetForHwnd(dest_hwnd, true)? };
        let root_visual = unsafe { dev.dcomp.CreateVisual()? };
        let tiles_layer = unsafe { dev.dcomp.CreateVisual()? };
        unsafe {
            root_visual.AddVisual(&tiles_layer, false, None)?;
            // Fade the wallpaper and the tiles as one picture.
            root_visual.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
            target.SetRoot(&root_visual)?;
        }

        let mut stage = Self {
            monitor_id,
            device_name: display.device_name.clone(),
            area,
            place: area,
            screen: display.monitor_rect,
            scale,
            refresh_hz: display.refresh_hz,
            surface,
            _target: target,
            root_visual,
            wallpaper: None,
            tiles_layer,
            nodes: HashMap::with_capacity(8),
            departure: None,
            pending_reveal_handoffs: Vec::with_capacity(4),
            active_generation: 0,
            is_workspace_slide: false,
            visible: false,
            static_fallback: false,
            dissolve_until_ns: None,
            empty_at_ns: None,
            left_at: None,
            stand_by: None,
            stood_by: false,
            others: Vec::new(),
            #[cfg(test)]
            backdrop: None,
        };
        stage.renew_wallpaper(dev);
        Ok(stage)
    }

    /// Explorer draws the desktop in a new window when it has started again, and in a larger
    /// one after a display was added. The old picture would be empty, or in the wrong place.
    pub(super) fn renew_wallpaper(&mut self, dev: &SharedCompositorDevice) {
        let source = desktop_window();
        if self.wallpaper.as_ref().map(|w| w.source) == source {
            return;
        }
        self.drop_wallpaper();
        let dest = HWND(self.surface.raw_handle() as *mut _);
        self.wallpaper = source.and_then(|source| {
            let (picture, thumb) = Self::register_wallpaper(dev, dest, source, self.place)?;
            let floor = Self::floor(dev, self.place).ok()?;
            let (x, y) = (self.place.x - self.area.x, self.place.y - self.area.y);
            // Each goes below all others.
            for visual in [&picture, &floor] {
                unsafe {
                    visual.SetOffsetX2(x as f32).ok()?;
                    visual.SetOffsetY2(y as f32).ok()?;
                    self.root_visual.AddVisual(visual, true, None).ok()?;
                }
            }
            Some(Wallpaper {
                source,
                floor,
                picture,
                _thumb: thumb,
            })
        });
    }

    fn drop_wallpaper(&mut self) {
        if let Some(old) = self.wallpaper.take() {
            for visual in [&old.floor, &old.picture] {
                let _ = unsafe { self.root_visual.RemoveVisual(visual) };
            }
        }
        for node in self.nodes.values_mut() {
            node.drop_glass(&self.tiles_layer);
        }
    }

    /// Covers more than the area for windows, or only that again. A column can hang over the
    /// edge there, and one may see it through a bar. Returns whether something has changed.
    pub(super) fn cover(&mut self, dev: &SharedCompositorDevice, place: Rect) -> bool {
        let is_seen = self.visible || self.left_at.is_some_and(|at| at.elapsed() < NOTICED);
        if self.place == place || is_seen || !self.surface.move_to(place) {
            return false;
        }
        self.place = place;
        let (x, y) = (self.area.x - place.x, self.area.y - place.y);
        let _ = unsafe { self.root_visual.SetOffsetX2(x as f32) };
        let _ = unsafe { self.root_visual.SetOffsetY2(y as f32) };
        self.drop_wallpaper();
        self.renew_wallpaper(dev);
        true
    }

    /// An opaque layer below the wallpaper. DWM cannot tell that the wallpaper hides the
    /// windows under the overlay, and would draw all of them in every frame of a motion.
    fn floor(dev: &SharedCompositorDevice, area: Rect) -> Result<IDCompositionVisual2> {
        unsafe {
            let color = dev.dcomp.CreateSurface(
                1,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_IGNORE,
            )?;
            fill_1x1_surface(&dev.gpu, &color, [0, 0, 0, 255])?;
            let size = dev.dcomp.CreateScaleTransform()?;
            size.SetScaleX2(area.width as f32)?;
            size.SetScaleY2(area.height as f32)?;
            let floor = dev.dcomp.CreateVisual()?;
            floor.SetContent(&color)?;
            floor.SetTransform(&size)?;
            floor.SetBitmapInterpolationMode(
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            )?;
            Ok(floor)
        }
    }

    pub(super) fn register_wallpaper(
        dev: &SharedCompositorDevice,
        dest_hwnd: HWND,
        (shell, bounds): (isize, Rect),
        area: Rect,
    ) -> Option<(IDCompositionVisual2, SharedThumbHandle)> {
        let crop = compute_desktop_background_crop(bounds, area)?;
        dev.create_shared_thumbnail(
            dest_hwnd,
            HWND(shell as *mut _),
            crop.source_crop,
            area.width,
            area.height,
            false,
        )
        .ok()
    }

    pub(super) fn begin_transition(
        &mut self,
        timeline: &mut MotionTimeline,
        is_workspace_slide: bool,
    ) {
        self.is_workspace_slide = is_workspace_slide;
        self.active_generation = timeline.generation();
        if self.is_workspace_slide {
            timeline.set_slide_refresh(self.refresh_hz);
        }
        if self.dissolve_until_ns.is_some() {
            // The windows below look the same by now.
            self.leave();
        }
        self.clear_tiles();
    }

    fn leave(&mut self) {
        self.surface.hide();
        if std::mem::take(&mut self.visible) {
            self.left_at = Some(Instant::now());
        }
    }

    /// Makes room for the tiles of the next motion, which come in exact z-order (focused
    /// window last = on top). Existing WindowNodes stay alive & warm!
    pub(super) fn clear_tiles(&mut self) {
        // Its new pictures are empty in their first frame. If it is back before DWM has noticed
        // that it was gone, that frame is on screen.
        if self.left_at.take().is_some_and(|at| at.elapsed() < NOTICED) {
            let _ = unsafe { DwmFlush() };
        }
        self.static_fallback = false;
        self.stand_by = None;
        self.empty();
        self.end_dissolve();
        let _ = unsafe { self.tiles_layer.RemoveAllVisuals() };
        for node in self.nodes.values_mut() {
            node.attached_to_scene = false;
        }
        self.nodes.retain(|_, node| !is_dead_popout_node(node));
    }

    pub(super) fn attach_leaver(
        &mut self,
        dev: &SharedCompositorDevice,
        target: TrackTarget,
        leaver: Leaver,
        skins: &mut FrameSkins,
        (look, above_tiles): (FrameLook, bool),
        now_ns: u64,
    ) -> Result<()> {
        let generation = self.active_generation;
        let mut node = WindowNode::new(target.window, &dev.gpu, &dev.dcomp)?;
        node.set_frame(&dev.gpu, &dev.dcomp, skins, look)?;
        node.hwnd = 0;
        node.pid = 0;
        node.shape = TileTransitionShape::PopOut;
        node.popout_above = above_tiles;
        node.local_path = None;
        node.source_dpi = self.scale.dpi_x;
        node.engine_hint = ClientEngineHint::Unknown;
        node.was_uncloaked = true;
        node.category = TransitionCategory::SmallAdjustment;
        node.see_through = (leaver.see_through, leaver.see_through);
        node.configure_layers(
            &dev.gpu,
            &dev.dcomp,
            AuthoritativeContent::SourceSnapshot,
            Some(leaver.source),
            leaver.size,
            self.scale.dpi_x,
            self.scale.dpi_x,
            true,
            None,
            None,
            None,
            self.area,
            target.start,
            target.end,
            target.start.rect,
        )?;
        node.sm
            .apply(NodeEvent::BeginPrepare { generation, now_ns });
        unsafe { self.tiles_layer.AddVisual(&node.group, false, None)? };
        node.attached_to_scene = true;
        self.nodes.insert(target.window, node);
        Ok(())
    }

    pub(super) fn finish_attachment(
        &mut self,
        dev: &SharedCompositorDevice,
        order: &WindowOrder,
        focused_window: Option<WindowId>,
        now_ns: u64,
    ) {
        // Windows cast their shadows on the ones below them. In the wrong order the
        // shading would jump when the overlay goes away. The focused app passes in front, and
        // the others uncover what the new layout has room for. Floating windows do the same
        // above all of them.
        const BEHIND: u8 = 0;
        const FLOATS: u8 = 4;
        const OTHER: u8 = 16;
        let tiles = self.nodes.values_mut().filter(|n| n.attached_to_scene);
        let others = self.others.iter_mut().map(|other| {
            let level = if other.is_behind { BEHIND } else { OTHER };
            (level, &mut other.node)
        });
        let mut tiles: Vec<(u8, &mut WindowNode)> = tiles
            .map(|node| {
                let level = match focused_window == Some(node.window) {
                    true => 4,
                    false if is_dead_popout_node(node) && node.popout_above => 5,
                    false if is_dead_popout_node(node) => 1,
                    false if node.arrives() => 2,
                    false => 3,
                };
                (level + if node.is_on_top { FLOATS } else { 0 }, node)
            })
            .chain(others)
            .collect();
        order.sort(&mut tiles, |(_, node)| node.hwnd);
        // A dialog stays above all tiles that it lies on.
        let mut highest = 0;
        for (level, _) in &mut tiles {
            *level = if *level == OTHER { highest } else { *level };
            highest = highest.max(*level);
        }
        tiles.sort_by_key(|&(level, _)| level);
        let tiles: Vec<_> = tiles.into_iter().map(|(_, node)| node).collect();
        let ways: Vec<Passing> = tiles.iter().map(|node| node.passing()).collect();
        let (area, layer) = (self.area, &self.tiles_layer);
        let dest = HWND(self.surface.raw_handle() as *mut _);
        for (i, node) in tiles.into_iter().enumerate() {
            let glass = || {
                let wallpaper = Self::register_wallpaper(dev, dest, desktop_window()?, area)?;
                Glass::new(&dev.dcomp, wallpaper).ok()
            };
            let (way, below) = (ways[i], &ways[..i]);
            let hidden = (way.hides(below), Veil::new(way, below));
            let _ = node.hide_below(&dev.dcomp, area, hidden, now_ns, glass);
            let _ = node.show_frame_around(&dev.dcomp, now_ns);
            if ways.len() == 1 {
                continue;
            }
            unsafe {
                let _ = layer.RemoveVisual(&node.group);
                if let Some(glass) = node.glass_below() {
                    let _ = layer.AddVisual(&glass.root, false, None);
                }
                let _ = layer.AddVisual(&node.group, false, None);
            }
        }

        // Idle any nodes on this stage that are no longer part of this transition.
        for node in self.nodes.values_mut() {
            if !node.attached_to_scene {
                node.reset_to_idle();
                node.sm.apply(NodeEvent::Recover {
                    reason: RecoveryReason::EmergencyStop,
                });
                node.sm.apply(NodeEvent::RecoveryComplete);
            }
        }
    }

    pub(super) fn has_active_nodes(&self) -> bool {
        self.nodes.values().any(|n| n.sm.is_active())
    }

    /// Whether the motion of this generation moves tiles here, other than a slide.
    pub(super) fn runs(&self, generation: u64) -> bool {
        self.visible
            && !self.is_workspace_slide
            && self.active_generation == generation
            && self.has_active_nodes()
    }

    pub(super) fn has_post_slide_hold(&self) -> bool {
        self.dissolve_until_ns.is_some()
            || self.stands_by()
            || self.nodes.values().any(|n| {
                n.sm.is_holding_post_slide()
                    || self.visible && n.attached_to_scene && n.opening.zoomed_ns > 0
            })
    }

    /// Fades the stage out over the native windows, which look the same by now.
    /// Returns `true` while the stage has to stay visible.
    pub(super) fn dissolve(
        &mut self,
        dcomp: &IDCompositionDesktopDevice,
        origin: Instant,
        now_ns: u64,
    ) -> bool {
        if let Some(until) = self.dissolve_until_ns {
            return now_ns < until;
        }
        let faded = win_sched::begin_qpc_at(dcomp, origin, now_ns)
            .and_then(|begin| win_sched::opacity_ease(dcomp, Fade::at(begin, FADE_NS), (1.0, 0.0)))
            .and_then(|fade| unsafe { self.root_visual.SetEffect(&fade) });
        if faded.is_ok() {
            self.dissolve_until_ns = Some(now_ns.saturating_add(FADE_NS));
        }
        faded.is_ok()
    }

    fn end_dissolve(&mut self) {
        self.dissolve_until_ns = None;
        let _ = unsafe { self.root_visual.SetEffect(None) };
    }

    /// Takes the stage off the screen. Its pictures stay for [`LEAVE_NS`], see
    /// [`Self::empty`].
    pub(super) fn hide_and_idle_all(&mut self, now_ns: u64) {
        self.departure = None;
        self.stand_by = None;
        self.pending_reveal_handoffs.clear();
        self.leave();
        self.is_workspace_slide = false;
        self.static_fallback = false;
        self.dissolve_until_ns = None;
        self.empty_at_ns = Some(now_ns.saturating_add(LEAVE_NS));
        self.finish_all_nodes();
    }

    pub(super) fn finish_all_nodes(&mut self) {
        for node in self.nodes.values_mut() {
            node.sm.apply(NodeEvent::Recover {
                reason: RecoveryReason::EmergencyStop,
            });
            node.sm.apply(NodeEvent::RecoveryComplete);
        }
    }

    /// Whether Windows still zooms in a new window behind its tile.
    pub(super) fn zooms(&mut self, now_ns: u64) -> bool {
        let mut zooms = false;
        for node in self.nodes.values_mut().filter(|n| n.attached_to_scene) {
            if now_ns >= node.opening.zoomed_ns {
                node.opening.zoomed_ns = 0;
            }
            zooms |= node.opening.zoomed_ns > 0;
        }
        zooms
    }

    /// Lets tiles that are done follow their windows while a slower neighbor keeps the
    /// stage on screen. Their captures end here, and the app may still change.
    pub(super) fn follow_finished(
        &mut self,
        dev: &SharedCompositorDevice,
        origin: Instant,
        now_ns: u64,
    ) -> bool {
        let mut changed = false;
        let dest = HWND(self.surface.raw_handle() as *mut _);
        for &(_, window) in &self.pending_reveal_handoffs {
            let Some(node) = self.nodes.get_mut(&window) else {
                continue;
            };
            if node.sm.is_active()
                || node.follows_window
                || node.validated_reason.is_none()
                || now_ns < node.opening.zoomed_ns
            {
                continue;
            }
            if let Some(live) = live_thumbnail(dev, dest, node) {
                changed |= node.follow_window(&dev.dcomp, live, origin, now_ns).is_ok();
            }
        }
        changed
    }

    /// Removes the tiles of a hidden stage and frees their pictures. The next
    /// transition does it too, in the same commit that brings its own tiles.
    pub(super) fn empty(&mut self) -> bool {
        if self.empty_at_ns.take().is_none() {
            return false;
        }
        self.stand_by = None;
        self.end_dissolve();
        let _ = unsafe { self.tiles_layer.RemoveAllVisuals() };
        for node in self.nodes.values_mut() {
            node.attached_to_scene = false;
            node.reset_to_idle();
        }
        self.nodes.retain(|_, node| !is_dead_popout_node(node));
        self.others.clear();
        true
    }
}

impl Drop for MonitorStage {
    fn drop(&mut self) {
        self.hide_and_idle_all(0);
        self.empty();
        let _ = unsafe { self._target.SetRoot(None) };
    }
}

impl HybridCompositor {
    pub(super) fn commit_prepared_stages(
        &mut self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
        workspace_area: Option<Rect>,
        hwnd_by_window: &HashMap<WindowId, isize>,
        any_needs_snapshot_sync: bool,
    ) -> bool {
        let generation = timeline.generation();
        let kind = self.last_transition_kind;
        let seen_ns = self.continue_from_place_on_screen(timeline);
        let replaces_live = self.stages.iter().any(|s| {
            let mut tiles = s.nodes.values().filter(|n| n.sm.is_active());
            s.active_generation == generation
                && s.visible
                && tiles.any(|n| n.replaces_live_window())
        });

        // The hidden stage's last commit has wallpaper but no tiles, and a new live
        // picture is empty in its first frame. So the new tree is latched before
        // ShowWindow, even for cache hits.
        let workspace_needs_latch = kind == TransitionKind::WorkspaceSwitch
            && self.stages.iter().any(|s| {
                s.is_workspace_slide
                    && s.active_generation == generation
                    && s.nodes.values().any(|n| {
                        n.attached_to_scene && (!s.visible || n.shape.exposes_new_pixels())
                    })
            });
        let first_shown = kind != TransitionKind::WorkspaceSwitch
            && self.stages.iter().any(|s| {
                s.active_generation == generation
                    && !s.visible
                    && s.nodes.values().any(|n| n.attached_to_scene)
            });
        // Tiles that look like their windows can stay until all others are there.
        let lacks_live = self.stages.iter().any(|s| {
            s.active_generation == generation
                && s.stood_by
                && s.nodes
                    .values()
                    .any(|n| n.attached_to_scene && n.shows_new_live())
        });
        let needs_latch = first_shown || workspace_needs_latch || lacks_live;
        let is_on_screen = self
            .stages
            .iter()
            .filter(|s| s.active_generation == generation && s.has_active_nodes())
            .all(|s| s.visible);
        // Windows can draw a picture between two commits. A tile in motion would stand still
        // in it and leap after that, so it gets its new place together with the motion.
        // Whatever shows up first needs the tree before that.
        let at_once = self.interrupts
            && is_on_screen
            && !needs_latch
            && (workspace_area.is_some() || self.can_launch(timeline, hwnd_by_window));
        self.goes_on_from_ns = at_once.then_some(seen_ns);
        // Single atomic device-wide commit for initial poses across ALL monitors!
        if self.goes_on_from_ns.is_none() && unsafe { self.dev.dcomp.Commit() }.is_err() {
            self.diag.record_device_error();
            self.cancel_and_hide();
            return false;
        }
        if needs_latch && unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_err() {
            self.diag.record_device_error();
            self.cancel_and_hide();
            return false;
        }

        self.step("latched");

        // Show all affected overlays BEFORE SetWindowPos.
        self.appears = false;
        for stage in &mut self.stages {
            if stage.active_generation == generation && stage.has_active_nodes() {
                self.appears |= !stage.visible;
                stage.show();
                for node in stage.nodes.values() {
                    if node.sm.is_active() {
                        self.diag
                            .mark_first_visible(generation, node.window, now_ns);
                    }
                }
            }
        }

        self.stage_shown_ns = self.origin.elapsed().as_nanos() as u64;
        self.step("shown");

        let Some(area) = workspace_area else {
            // The tiles set off now, because every picture that Windows freezes costs a
            // refresh.
            self.launch_before_placement(timeline, hwnd_by_window);
            self.commit_if_left_out();
            // DWM takes a frozen picture when it first draws it, not when asked. An app
            // that resizes before that ends up in the picture with its next frame.
            let is_frozen = any_needs_snapshot_sync && unsafe { DwmFlush() }.is_ok();
            // Windows places a window at once, but takes over new tiles only when the GPU has
            // finished their pictures. In between, a live tile would show the new size.
            if (replaces_live || any_needs_snapshot_sync && !is_frozen)
                && unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_ok()
            {
                for stage in &mut self.stages {
                    let nodes = stage.nodes.values_mut();
                    nodes.for_each(WindowNode::live_window_has_gone);
                }
            }
            self.step("frozen");
            return true;
        };
        self.commit_workspace_slide_animations(timeline, area);
        self.commit_if_left_out();
        true
    }

    /// Hands in tiles whose motion could not start with them after all.
    fn commit_if_left_out(&mut self) {
        if self.goes_on_from_ns.take().is_some() {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }
}

impl HybridCompositor {
    /// The command took the place of every tile, but building the new tree can last
    /// longer than a frame, and the interrupted motion goes on in the meantime. Without
    /// this, the tiles would jump back by that time. Returns the time that they go on from.
    fn continue_from_place_on_screen(&mut self, timeline: &mut MotionTimeline) -> u64 {
        let generation = timeline.generation();
        // A tile that moves already must not wait for one that appears elsewhere.
        self.interrupts = self
            .stages
            .iter()
            .filter(|s| s.active_generation == generation && s.visible)
            .any(|s| s.nodes.values().any(WindowNode::interrupts_motion));
        // The new motion begins with the command at the earliest. The last frame can be older
        // than that, and from there the tiles would hesitate. While the graphics card is busy,
        // it is so old that its time tells nothing.
        let frame_ns = win_sched::last_composed_ns(&self.dev.dcomp, self.origin);
        let from_ns = timeline.start_ns().max(frame_ns.unwrap_or(0));
        for stage in &mut self.stages {
            if stage.active_generation != generation || !stage.visible {
                continue;
            }
            let mut shift = (0, 0);
            let mut shifts = Vec::new();
            let mut arriving = Vec::new();
            for node in stage.nodes.values_mut().filter(|n| n.sm.is_active()) {
                let Some(rect) = node.take_place_on_screen(from_ns) else {
                    arriving.push(node);
                    continue;
                };
                let start = node.start_pose.rect;
                shift = (rect.x - start.x, rect.y - start.y);
                shifts.push((node.window, shift));
                if rect != node.start_pose.rect
                    && node.start_pose.alpha == 255
                    && let Ok(pose) = node.restart_from(&self.dev.dcomp, stage.area, rect)
                {
                    timeline.move_start(node.window, pose);
                }
            }
            // A workspace that follows another one keeps its distance to it, and so does a tile
            // that comes in along a strip.
            for node in arriving {
                let leader = timeline.leader_of(node.window);
                let (dx, dy) = if stage.is_workspace_slide {
                    shift
                } else {
                    let ours = shifts.iter().find(|(window, _)| Some(*window) == leader);
                    ours.map_or((0, 0), |&(_, shift)| shift)
                };
                if (dx, dy) != (0, 0) {
                    let rect = node.start_pose.shifted(dx, dy).rect;
                    if let Ok(pose) = node.restart_from(&self.dev.dcomp, stage.area, rect) {
                        timeline.move_start(node.window, pose);
                    }
                }
            }
        }
        from_ns
    }
}

/// The window itself, cut to its place at the end of the motion.
pub(super) fn live_thumbnail(
    dev: &SharedCompositorDevice,
    dest: HWND,
    node: &WindowNode,
) -> Option<LiveThumbVisual> {
    let raw = Win32Backend::raw_window_rect(node.hwnd)?;
    let seen = Win32Backend::new().extended_frame_bounds(node.hwnd)?;
    let origin = ((seen.x - raw.x).max(0), (seen.y - raw.y).max(0));
    let end = node.end_pose.rect;
    let (visual, thumb) = dev
        .create_shared_thumbnail(
            dest,
            HWND(node.hwnd as *mut _),
            Rect::new(origin.0, origin.1, end.width, end.height),
            end.width,
            end.height,
            false,
        )
        .ok()?;
    Some(LiveThumbVisual {
        hwnd: node.hwnd,
        visual,
        _thumb: thumb,
        origin,
    })
}

use super::*;

type CreateSharedFn = unsafe extern "system" fn(
    HWND,
    HWND,
    u32,
    *mut DWM_THUMBNAIL_PROPERTIES,
    *mut c_void,
    *mut *mut c_void,
    *mut isize,
) -> HRESULT;

const DWM_TNP_FREEZE: u32 = 0x0010_0000;
const DWM_TNP_ENABLE3D: u32 = 0x0400_0000;

pub(super) struct SharedCompositorDevice {
    pub(super) gpu: D3d11Context,
    pub(super) dcomp: IDCompositionDesktopDevice,
    create_shared: Option<CreateSharedFn>,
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

        let wallpaper = Self::register_wallpaper(dev, dest_hwnd, area);
        unsafe {
            if let Some((ref wp_vis, _)) = wallpaper {
                root_visual.AddVisual(wp_vis, false, None)?;
            }
            root_visual.AddVisual(&tiles_layer, false, None)?;
            target.SetRoot(&root_visual)?;
        }

        Ok(Self {
            monitor_id,
            device_name: display.device_name.clone(),
            area,
            scale,
            refresh_hz: display.refresh_hz,
            surface,
            _target: target,
            _root_visual: root_visual,
            _wallpaper: wallpaper,
            tiles_layer,
            nodes: HashMap::with_capacity(8),
            departure: None,
            pending_reveal_handoffs: Vec::with_capacity(4),
            active_generation: 0,
            is_workspace_slide: false,
            visible: false,
            static_fallback: false,
        })
    }

    fn register_wallpaper(
        dev: &SharedCompositorDevice,
        dest_hwnd: HWND,
        area: Rect,
    ) -> Option<(IDCompositionVisual2, SharedThumbHandle)> {
        let shell = unsafe { GetShellWindow() };
        if shell.0.is_null() {
            return None;
        }
        let bounds = Win32Backend::new().extended_frame_bounds(shell.0 as isize)?;
        let crop = compute_desktop_background_crop(bounds, area)?;
        dev.create_shared_thumbnail(
            dest_hwnd,
            shell,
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
        self.static_fallback = false;
        if self.is_workspace_slide {
            timeline.set_slide_refresh(self.refresh_hz);
        }

        // Clear tile container child order so we re-attach active tiles in exact z-order
        // (focused window last = on top). Existing WindowNodes stay alive & warm!
        let _ = unsafe { self.tiles_layer.RemoveAllVisuals() };
        for node in self.nodes.values_mut() {
            node.attached_to_scene = false;
        }
        self.nodes.retain(|_, node| !is_dead_popout_node(node));
    }

    pub(super) fn attach_retained_exit(
        &mut self,
        dev: &SharedCompositorDevice,
        target: TrackTarget,
        exit: PendingExit,
        corner_radius: f32,
        border_bgra: [u8; 4],
        now_ns: u64,
    ) -> Result<()> {
        let generation = self.active_generation;
        let mut node = WindowNode::new(
            target.window,
            &dev.gpu,
            &dev.dcomp,
            corner_radius,
            border_bgra,
        )?;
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
        node.configure_layers(
            &dev.gpu,
            &dev.dcomp,
            AuthoritativeContent::SourceSnapshot,
            Some(exit.source),
            exit.source_content_size,
            exit.scale.dpi_x,
            self.scale.dpi_x,
            true,
            None,
            None,
            None,
            border_bgra,
            false,
            self.area,
            start_pose,
            end_pose,
            source_frame,
        )?;
        node.sm
            .apply(NodeEvent::BeginPrepare { generation, now_ns });
        unsafe { self.tiles_layer.AddVisual(&node.group, false, None)? };
        node.attached_to_scene = true;
        self.nodes.insert(target.window, node);
        Ok(())
    }

    pub(super) fn finish_attachment(&mut self, focused_window: Option<WindowId>) {
        if let Some(fw) = focused_window
            && let Some(node) = self.nodes.get(&fw)
            && node.attached_to_scene
        {
            let _ = unsafe { self.tiles_layer.RemoveVisual(&node.group) };
            let _ = unsafe { self.tiles_layer.AddVisual(&node.group, false, None) };
        }

        // Idle any nodes on this stage that are no longer part of this transition.
        for node in self.nodes.values_mut() {
            if !node.attached_to_scene && node.sm.is_active() {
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

    pub(super) fn has_post_slide_hold(&self) -> bool {
        self.nodes.values().any(|n| n.sm.is_holding_post_slide())
    }

    pub(super) fn show_below_caelestia(&mut self) {
        if self.visible && self.surface.is_native_visible() {
            return;
        }
        self.visible = true;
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

    pub(super) fn hide_and_idle_all(&mut self) {
        self.departure = None;
        self.pending_reveal_handoffs.clear();
        self.surface.hide();
        self.visible = false;
        self.is_workspace_slide = false;
        self.static_fallback = false;
        let _ = unsafe { self.tiles_layer.RemoveAllVisuals() };
        for node in self.nodes.values_mut() {
            node.attached_to_scene = false;
            node.reset_to_idle();
            node.sm.apply(NodeEvent::Recover {
                reason: RecoveryReason::EmergencyStop,
            });
            node.sm.apply(NodeEvent::RecoveryComplete);
        }
        self.nodes.retain(|_, node| !is_dead_popout_node(node));
    }
}

impl Drop for MonitorStage {
    fn drop(&mut self) {
        self.hide_and_idle_all();
        let _ = unsafe { self._target.SetRoot(None) };
    }
}

impl HybridCompositor {
    pub(super) fn commit_prepared_stages(
        &mut self,
        timeline: &mut MotionTimeline,
        now_ns: u64,
        workspace_area: Option<Rect>,
        mut any_needs_snapshot_sync: bool,
    ) -> bool {
        let generation = timeline.generation();
        let kind = self.last_transition_kind;
        let divider = self.last_transition_was_divider;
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

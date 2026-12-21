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

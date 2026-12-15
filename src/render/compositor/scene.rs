//! Persistent multi-monitor Hybrid GPU Compositor Scene Graph.
//!
//! Owns one shared `D3d11Context`, one shared `IDCompositionDesktopDevice`,
//! persistent per-monitor `MonitorStage`s (reusing `IDCompositionTarget`,
//! stationary Explorer wallpaper visuals, and `WindowNode`s across commands),
//! and the unified `GpuTexturePool`.
//!
//! Every transition commits across all affected monitors in a SINGLE atomic
//! `IDCompositionDesktopDevice::Commit()` call.

#[cfg(windows)]
mod win_scene {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionSurface,
        IDCompositionTarget, IDCompositionVisual2,
    };
    use windows::Win32::Graphics::Dwm::{
        DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
        DWM_TNP_VISIBLE,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetShellWindow, GetWindowLongW, GetWindowRect,
        GetWindowTextW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
        WS_EX_TOPMOST,
    };
    use windows::core::{HRESULT, IUnknown, Interface, PCSTR, Result, w};

    use crate::displays::DisplayInfo;
    use crate::lab::DisposableSurface;
    use crate::layout::{Rect, WindowId};
    use crate::render::compositor::capture::{
        CaptureEvent, CaptureTarget, PairCapture, ValidatedGpuFrame,
    };
    use crate::render::compositor::diagnostics::{DiagnosticsRecorder, DiagnosticsSummary};
    use crate::render::compositor::handoff::{
        HandoffPlan, NativeAlignment, TileTransitionShape, check_native_alignment,
    };
    use crate::render::compositor::scheduler::{
        LocalTransferPath, ReshapeMotion, is_pair_reshape, monitor_frame_period_ns, reshape_crop,
        win_sched, window_corner_radius_px,
    };
    use crate::render::compositor::state::{
        HandoffReason, NodeAction, NodeEvent, RecoveryReason, WindowCompositorState,
    };
    use crate::render::compositor::texture_pool::{
        CacheMissReason, DESTINATION_CACHE_MAX_AGE, GpuTexturePool, TexturePoolConfig,
        TexturePoolStats, WARM_CACHE_REFRESH_AGE,
    };
    use crate::render::compositor::validation::{ClientEngineHint, TransitionCategory};
    use crate::render::compositor::window_node::{
        AuthoritativeContent, LiveThumbVisual, SharedThumbHandle, StillSource, WindowNode,
        compute_source_content_scale, fill_1x1_surface, plan_atomic_destination_replacement,
        shrink_landing,
    };
    use crate::render::d3d11::D3d11Context;
    use crate::timeline::{
        EvaluatedTrack, FrameStatus, MotionTimeline, Pose, SlideTiming, TrackTarget,
        TransitionKind, compute_desktop_background_crop, intersect_rect,
    };
    use crate::win32::{PlatformBackend, Win32Backend};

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

    /// Selects the unique monitor stage that owns a capture event for `(monitor_id, generation)`,
    /// strictly excluding `MonitorLeave` nodes so cross-monitor transfers never route to the
    /// departing monitor regardless of display enumeration order.
    pub(crate) fn select_capture_target_stage(
        candidates: &[(u32, u64, bool, TileTransitionShape)],
        monitor_id: u32,
        generation: u64,
    ) -> Option<usize> {
        candidates.iter().position(|&(mon, gen_id, active, shape)| {
            mon == monitor_id
                && gen_id == generation
                && active
                && !matches!(shape, TileTransitionShape::MonitorLeave)
        })
    }

    /// A destination-size Chromium capture can still contain a temporary scroll
    /// position. Keep the complete cached layout until the native window takes over.
    pub(super) fn keep_arrival_preview(
        kind: TransitionKind,
        path: Option<LocalTransferPath>,
        shape: TileTransitionShape,
        engine: ClientEngineHint,
        content: AuthoritativeContent,
    ) -> bool {
        if engine != ClientEngineHint::ChromiumElectron
            || content != AuthoritativeContent::CachedDestination
        {
            return false;
        }
        if let Some(path) = path {
            return !path.leaving;
        }
        kind == TransitionKind::MoveAndFollow
            && matches!(
                shape,
                TileTransitionShape::Shrink
                    | TileTransitionShape::Grow {
                        is_divider: false,
                        ..
                    }
            )
    }

    /// Computes whether a growing/entering transition requires rapid-reversal protection,
    /// decoupled from destination-cache hit/miss state so cache eviction never weakens protection.
    pub(crate) fn should_guard_reversed_growth(
        recent_reversal: bool,
        shape: TileTransitionShape,
    ) -> bool {
        recent_reversal
            && !matches!(
                shape,
                TileTransitionShape::Grow {
                    is_divider: true,
                    ..
                }
            )
            && shape.exposes_new_pixels()
    }

    /// Queries the Win32 window class name without reading private titles to seed
    /// `ClientEngineHint` (e.g. `Chrome_WidgetWin_*` -> `ChromiumElectron`).
    fn query_client_engine_hint(hwnd: isize) -> ClientEngineHint {
        if hwnd == 0 {
            return ClientEngineHint::Unknown;
        }
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) };
        if len <= 0 {
            return ClientEngineHint::Unknown;
        }
        let class_name = String::from_utf16_lossy(&buf[..len as usize]);
        ClientEngineHint::from_window_class(&class_name)
    }

    /// Computes a non-reversible 64-bit FNV-1a hash of the window title to detect browser
    /// tab switches and document switches immediately without storing or logging any text.
    pub fn query_window_title_hash(hwnd: isize) -> u64 {
        if hwnd == 0 {
            return 0;
        }
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(HWND(hwnd as *mut _), &mut buf) };
        if len <= 0 {
            return 0;
        }
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &unit in &buf[..len as usize] {
            hash ^= u64::from(unit);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash.max(1)
    }

    /// Classifies a tile transition into a dedicated repaint-profile category so small
    /// adjustments never pollute mixed-DPI or rapid-reversal paint histories.
    pub(crate) fn classify_transition_category(
        shape: TileTransitionShape,
        source_frame: Rect,
        end_rect: Rect,
        is_monitor_transfer: bool,
        is_reversed_growth: bool,
        dpi_changed: bool,
        was_uncloaked_resize: bool,
    ) -> TransitionCategory {
        if is_reversed_growth {
            TransitionCategory::RapidReversal
        } else if dpi_changed || is_monitor_transfer {
            TransitionCategory::MonitorDpiTransfer
        } else if was_uncloaked_resize {
            TransitionCategory::WorkspaceRestore
        } else if matches!(shape, TileTransitionShape::Reshape { .. }) {
            TransitionCategory::LayoutReshape
        } else if matches!(
            shape,
            TileTransitionShape::Grow {
                is_divider: true,
                ..
            }
        ) {
            TransitionCategory::SmallAdjustment
        } else if matches!(shape, TileTransitionShape::Grow { .. })
            && (end_rect.width.saturating_sub(source_frame.width) > 300
                || end_rect.height.saturating_sub(source_frame.height) > 300)
        {
            TransitionCategory::SplitToFull
        } else {
            TransitionCategory::SmallAdjustment
        }
    }

    /// Runtime settings for [`HybridCompositor`].
    #[derive(Copy, Clone, Debug)]
    pub struct HybridCompositorConfig {
        pub gpu_surface_cache: bool,
        pub rounded_corners: bool,
        pub focused_border_bgra: [u8; 4],
        pub unfocused_border_bgra: [u8; 4],
        pub adaptive_repaint_protection: bool,
        pub pool: TexturePoolConfig,
        pub diagnostics: bool,
    }

    impl Default for HybridCompositorConfig {
        fn default() -> Self {
            Self {
                gpu_surface_cache: true,
                rounded_corners: true,
                focused_border_bgra: [0xF8, 0xB8, 0xCE, 0xFF], // #ceb8f8 in BGRA
                unfocused_border_bgra: [0x4F, 0x43, 0x47, 0xFF], // #47434f in BGRA
                adaptive_repaint_protection: true,
                pool: TexturePoolConfig::default(),
                diagnostics: false,
            }
        }
    }

    /// Parses `#RRGGBB` into `[B, G, R, 255]`.
    pub fn parse_hex_bgra(hex: &str, fallback: [u8; 4]) -> [u8; 4] {
        let Some(s) = hex.strip_prefix('#') else {
            return fallback;
        };
        if s.len() != 6 {
            return fallback;
        }
        let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[0..2], 16),
            u8::from_str_radix(&s[2..4], 16),
            u8::from_str_radix(&s[4..6], 16),
        ) else {
            return fallback;
        };
        [b, g, r, 255]
    }

    struct SharedCompositorDevice {
        gpu: D3d11Context,
        dcomp: IDCompositionDesktopDevice,
        create_shared: Option<CreateSharedFn>,
    }

    impl SharedCompositorDevice {
        fn new() -> Result<Self> {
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

        fn create_shared_thumbnail(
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
        if !cfg!(target_arch = "x86_64") || version.dwBuildNumber != 26300 {
            return None;
        }
        let dwm = unsafe { GetModuleHandleW(w!("dwmapi.dll")) }.ok()?;
        let proc = unsafe { GetProcAddress(dwm, PCSTR(147usize as *const u8)) }?;
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateSharedFn>(proc)
        })
    }

    // A frozen DWM visual belongs to its original stage. Only the immediately
    // following transfer may reuse it, with the same freshness bound as GpuSource.
    const RESHAPE_SWAP_PROGRESS: f64 = 0.86;
    const SOURCE_MAX_AGE: Duration = Duration::from_secs(2);

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct ReturnKey {
        window: WindowId,
        hwnd: isize,
        pid: u32,
        title: u64,
        epoch: u64,
        size: (i32, i32),
        dpi: u32,
    }

    struct Departure {
        key: ReturnKey,
        captured_at: Instant,
        // An interrupted split still owns this image on the WindowNode.
        thumbnail: Option<StillSource>,
    }

    impl Departure {
        fn matches(&self, key: ReturnKey) -> bool {
            self.key == key && self.captured_at.elapsed() < SOURCE_MAX_AGE
        }

        fn take_return(&mut self, key: ReturnKey, node: &mut WindowNode) -> Option<StillSource> {
            if !self.matches(key) {
                return None;
            }
            self.thumbnail.take().or_else(|| {
                if node.shape == TileTransitionShape::Shrink {
                    node.take_departing_thumbnail()
                } else {
                    None
                }
            })
        }
    }

    #[test]
    fn arrival_requires_a_matching_retired_thumbnail() {
        let key = ReturnKey {
            window: WindowId(1),
            hwnd: 123,
            pid: 42,
            title: 77,
            epoch: 2,
            size: (2729, 1736),
            dpi: 168,
        };
        let mut departure = Departure {
            key,
            captured_at: Instant::now(),
            thumbnail: None,
        };
        let dev = SharedCompositorDevice::new().unwrap();
        let mut node = WindowNode::new(key.window, &dev.gpu, &dev.dcomp, 0.0, [0; 4]).unwrap();
        assert!(departure.take_return(key, &mut node).is_none());
        departure.thumbnail = Some(StillSource::DwmFrozen {
            visual: unsafe { dev.dcomp.CreateVisual() }.unwrap(),
            _thumb: SharedThumbHandle(0),
        });
        assert!(departure.matches(key));
        for other in [
            ReturnKey {
                window: WindowId(2),
                ..key
            },
            ReturnKey { hwnd: 456, ..key },
            ReturnKey { pid: 73, ..key },
            ReturnKey { title: 88, ..key },
            ReturnKey { epoch: 3, ..key },
            ReturnKey {
                size: (992, 1880),
                ..key
            },
            ReturnKey { dpi: 120, ..key },
        ] {
            assert!(!departure.matches(other));
        }
        departure.captured_at -= SOURCE_MAX_AGE;
        assert!(!departure.matches(key));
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
        dpi: u32,
    ) -> Option<std::rc::Rc<IDCompositionSurface>> {
        let end = node.end_pose.rect;
        pool.lookup_detailed(
            node.window,
            end.width,
            end.height,
            dpi,
            DESTINATION_CACHE_MAX_AGE,
            query_window_title_hash(node.hwnd),
        )
        .ok()
        .map(|(_, surface)| surface)
    }

    #[derive(Clone, Copy)]
    enum TransferMotion {
        Waiting(SlideTiming),
        Moving(SlideTiming),
    }

    impl TransferMotion {
        fn progress(self, now: u64) -> f64 {
            match self {
                Self::Waiting(_) => 0.,
                Self::Moving(t) => ReshapeMotion::progress(t, now),
            }
        }
    }

    /// Persistent DirectComposition visual stage owned for a single physical monitor.
    struct MonitorStage {
        monitor_id: u32,
        area: Rect,
        dpi_x: u32,
        refresh_hz: Option<u32>,
        surface: DisposableSurface,
        _target: IDCompositionTarget,
        root_visual: IDCompositionVisual2,
        _wallpaper: Option<(IDCompositionVisual2, SharedThumbHandle)>,
        tiles_layer: IDCompositionVisual2,
        pair_reshape: bool,
        transfer_motion: Option<TransferMotion>,
        outgoing_neighbor: Option<(WindowId, SharedThumbHandle)>,
        shade: IDCompositionVisual2,
        nodes: HashMap<WindowId, WindowNode>,
        departure: Option<Departure>,
        /// Nodes on this stage that became eligible to reveal native content while a sibling
        /// still keeps the stage visible. Drained into `retired_handoffs` ONLY when the stage
        /// actually hides and exposes native windows, keeping pre-handoff monitoring active.
        pending_reveal_handoffs: Vec<(u64, WindowId)>,
        active_generation: u64,
        is_workspace_slide: bool,
        visible: bool,
        static_fallback: bool,
    }

    impl MonitorStage {
        fn new(
            monitor_id: u32,
            display: &DisplayInfo,
            dev: &SharedCompositorDevice,
        ) -> Result<Self> {
            let area = display.work_rect;
            let surface = DisposableSurface::create(area, true).map_err(|_| E_FAIL)?;
            let dest_hwnd = HWND(surface.raw_handle() as *mut _);
            let target = unsafe { dev.dcomp.CreateTargetForHwnd(dest_hwnd, true)? };
            let root_visual = unsafe { dev.dcomp.CreateVisual()? };
            let tiles_layer = unsafe { dev.dcomp.CreateVisual()? };

            let wallpaper = Self::register_wallpaper(dev, dest_hwnd, area);
            let shade = unsafe {
                use windows::Win32::Graphics::DirectComposition::DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
                };
                let fill = dev.dcomp.CreateSurface(
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?;
                fill_1x1_surface(&dev.gpu, &fill, [28, 19, 16, 255])?;
                let shade = dev.dcomp.CreateVisual()?;
                let scale = dev.dcomp.CreateScaleTransform()?;
                scale.SetScaleX2(area.width as f32)?;
                scale.SetScaleY2(area.height as f32)?;
                shade.SetContent(&fill)?;
                shade.SetTransform(&scale)?;
                shade.SetBitmapInterpolationMode(
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                )?;
                shade
            };
            unsafe {
                if let Some((ref wp_vis, _)) = wallpaper {
                    root_visual.AddVisual(wp_vis, false, None)?;
                }
                root_visual.AddVisual(&tiles_layer, false, None)?;
                target.SetRoot(&root_visual)?;
            }

            Ok(Self {
                monitor_id,
                area,
                dpi_x: display.dpi_x,
                refresh_hz: display.refresh_hz,
                surface,
                _target: target,
                root_visual,
                _wallpaper: wallpaper,
                tiles_layer,
                pair_reshape: false,
                transfer_motion: None,
                outgoing_neighbor: None,
                shade,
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

        fn has_active_nodes(&self) -> bool {
            self.nodes.values().any(|n| n.sm.is_active())
        }

        fn has_post_slide_hold(&self) -> bool {
            self.transfer_motion.is_some()
                || self
                    .nodes
                    .values()
                    .any(|n| n.sm.is_holding_post_slide() || n.reshape_motion.is_some())
        }

        fn shade_gaps(
            &self,
            device: &IDCompositionDesktopDevice,
            qpc: i64,
            duration_ns: u64,
            phase: Option<ReshapeMotion>,
        ) -> Result<()> {
            let d = duration_ns.max(1) as f64 * 1e-9;
            let ramp = (d * 0.18) as f32;
            let dim = 0.88;
            unsafe {
                let fx = device.CreateEffectGroup()?;
                let curve = device.CreateAnimation()?;
                curve.SetAbsoluteBeginTime(qpc)?;
                let opening = matches!(phase, Some(ReshapeMotion::Opening { .. }));
                let closing = matches!(phase, Some(ReshapeMotion::Closing(_)));
                if !opening {
                    curve.AddCubic(0., 0., dim / ramp, 0., 0.)?;
                    curve.AddCubic(d * 0.18, dim, 0., 0., 0.)?;
                } else {
                    curve.AddCubic(0., dim, 0., 0., 0.)?;
                }
                if !closing {
                    curve.AddCubic(d * 0.82, dim, -dim / ramp, 0., 0.)?;
                }
                curve.End(d, if closing { dim } else { 0. })?;
                fx.SetOpacity(&curve)?;
                self.shade.SetEffect(&fx)?;
                if !opening {
                    self.root_visual
                        .AddVisual(&self.shade, false, &self.tiles_layer)?;
                }
            }
            Ok(())
        }

        fn retain_neighbor(
            &mut self,
            dev: &SharedCompositorDevice,
            visible: &[WindowId],
            handles: &HashMap<WindowId, isize>,
        ) -> Result<()> {
            let Some(tile) = self
                .nodes
                .values()
                .find(|n| n.attached_to_scene && n.needs_transfer_coverage())
            else {
                return Ok(());
            };
            let backend = Win32Backend::new();
            for &id in visible {
                if id == tile.window {
                    continue;
                }
                let Some(&hwnd) = handles.get(&id) else {
                    continue;
                };
                let Some(pid) = Win32Backend::current_pid(hwnd) else {
                    continue;
                };
                if !backend.is_revealed(crate::model::HandleFingerprint { hwnd, pid }) {
                    continue;
                }
                let Some(frame) = backend.extended_frame_bounds(hwnd) else {
                    continue;
                };
                if frame.is_empty()
                    || frame.overlaps(tile.start_pose.rect)
                    || intersect_rect(frame, tile.end_pose.rect) != Some(frame)
                {
                    continue;
                }
                let raw = Win32Backend::raw_window_rect(hwnd).unwrap_or(frame);
                let (image, handle) = dev.create_shared_thumbnail(
                    HWND(self.surface.raw_handle() as *mut _),
                    HWND(hwnd as *mut _),
                    Rect::new(
                        (frame.x - raw.x).max(0),
                        (frame.y - raw.y).max(0),
                        frame.width,
                        frame.height,
                    ),
                    frame.width,
                    frame.height,
                    true,
                )?;
                unsafe {
                    let slot = dev.dcomp.CreateVisual()?;
                    slot.SetOffsetX2((frame.x - self.area.x) as f32)?;
                    slot.SetOffsetY2((frame.y - self.area.y) as f32)?;
                    slot.AddVisual(&image, false, None)?;
                    self.tiles_layer.AddVisual(&slot, true, None)?;
                }
                self.outgoing_neighbor = Some((id, handle));
                break;
            }
            Ok(())
        }

        fn advance_transfer(
            &mut self,
            dev: &SharedCompositorDevice,
            pool: &mut GpuTexturePool,
            origin: Instant,
            now: u64,
        ) -> Result<bool> {
            let mut timing = match self.transfer_motion {
                None => return Ok(false),
                Some(TransferMotion::Moving(t)) => {
                    if now < t.start_ns.saturating_add(t.duration_ns) {
                        return Ok(false);
                    }
                    self.transfer_motion = None;
                    let mut dirty = false;
                    for node in self.nodes.values_mut().filter(|n| n.attached_to_scene) {
                        if node.shape == TileTransitionShape::Shrink
                            && let Some((surface, size)) = node.staged_shrink.take()
                        {
                            node.present_validated_gpu_surface(surface, size)?;
                            dirty = true;
                        }
                    }
                    return Ok(dirty);
                }
                Some(TransferMotion::Waiting(t)) => t,
            };
            let mut waiting = false;
            for node in self.nodes.values().filter(|n| n.attached_to_scene) {
                if node.needs_transfer_coverage() && node.pending_destination.is_none() {
                    if !node.sm.is_active() {
                        self.transfer_motion = None;
                        return Ok(false);
                    }
                    waiting = true;
                }
            }
            if waiting {
                return Ok(false);
            }
            let elapsed = now.saturating_sub(timing.start_ns);
            timing.start_ns = timing.start_ns.max(now);
            timing.duration_ns = timing
                .duration_ns
                .saturating_sub(elapsed)
                .max(timing.duration_ns.min(140_000_000));
            let qpc = win_sched::begin_qpc_at(&dev.dcomp, origin, timing.start_ns)?;
            for n in self.nodes.values_mut().filter(|n| n.attached_to_scene) {
                if n.needs_transfer_coverage() {
                    n.show_destination()?;
                }
                n.commit_gpu_animations(
                    &dev.dcomp,
                    self.area,
                    n.start_pose,
                    n.end_pose,
                    timing,
                    qpc,
                )?;
                if n.shape == TileTransitionShape::Shrink {
                    let staged = n.staged_shrink.take().map(|(s, _)| s);
                    let landing = shrink_landing(n.shape, staged, || {
                        if is_large_chromium_shrink(n) {
                            cached_shrink_surface(pool, n, self.dpi_x)
                        } else {
                            None
                        }
                    });
                    if let Some((_, surface)) = landing {
                        n.schedule_shrink_cut(&dev.dcomp, qpc, timing.duration_ns, Some(surface))?;
                    }
                }
            }
            self.transfer_motion = Some(TransferMotion::Moving(timing));
            Ok(true)
        }

        fn advance_reshape(
            &mut self,
            dev: &SharedCompositorDevice,
            origin: Instant,
            now: u64,
        ) -> Result<bool> {
            let mut opening = None;
            let mut waiting = false;
            let mut begin = None;
            for node in self.nodes.values_mut().filter(|n| n.attached_to_scene) {
                match node.reshape_motion {
                    Some(motion @ ReshapeMotion::Closing(mut timing)) => {
                        let split = ReshapeMotion::progress(timing.with_reshape_axis(true), now);
                        if split < RESHAPE_SWAP_PROGRESS
                            || (node.pending_destination.is_none() && node.sm.is_active())
                        {
                            waiting = true;
                            continue;
                        }
                        let end = node.plan.map_or(now, |plan| plan.slide_end_ns);
                        timing.start_ns = now;
                        timing.duration_ns = end
                            .saturating_sub(now)
                            .max(timing.duration_ns.min(123_000_000));
                        let qpc = if let Some(t) = begin {
                            t
                        } else {
                            let t = win_sched::begin_qpc_at(&dev.dcomp, origin, now)?;
                            begin = Some(t);
                            t
                        };
                        node.show_destination()?;
                        let crop = motion.sample(node.start_pose, node.end_pose, now);
                        node.commit_gpu_animations(
                            &dev.dcomp,
                            self.area,
                            crop,
                            node.end_pose,
                            timing,
                            qpc,
                        )?;
                        let phase = ReshapeMotion::Opening { timing, turn: crop };
                        node.reshape_motion = Some(phase);
                        opening = Some((qpc, timing.duration_ns, phase));
                    }
                    Some(ReshapeMotion::Opening { timing, .. })
                        if now >= timing.start_ns + timing.duration_ns =>
                    {
                        node.reshape_motion = None;
                    }
                    _ => {}
                }
            }
            if !waiting && let Some((qpc, duration, phase)) = opening {
                let _ = self.shade_gaps(&dev.dcomp, qpc, duration, Some(phase));
            }
            Ok(opening.is_some())
        }

        fn show_below_caelestia(&mut self) {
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

        fn hide_and_idle_all(&mut self) {
            self.departure = None;
            self.pending_reveal_handoffs.clear();
            self.surface.hide();
            self.pair_reshape = false;
            self.transfer_motion = None;
            self.outgoing_neighbor = None;
            let _ = unsafe { self.root_visual.RemoveVisual(&self.shade) };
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
        }
    }

    impl Drop for MonitorStage {
        fn drop(&mut self) {
            self.hide_and_idle_all();
            let _ = unsafe { self._target.SetRoot(None) };
        }
    }

    /// Persistent multi-monitor Hybrid GPU Compositor.
    pub struct HybridCompositor {
        dev: SharedCompositorDevice,
        stages: Vec<MonitorStage>,
        pool: GpuTexturePool,
        diag: DiagnosticsRecorder,
        config: HybridCompositorConfig,
        origin: Instant,
        primary_hz: Option<u32>,
        frame_buf: Vec<EvaluatedTrack>,
        visible_windows: Vec<WindowId>,
        last_transfer_at: Option<Instant>,
        last_transition_was_rapid_transfer: bool,
        last_transition_kind: TransitionKind,
        /// Per-(window, width, height, dpi) warm-attempt throttle so moving a window to a
        /// brand-new dimension (e.g. split -> full) is never locked out by an earlier size!
        last_warm_attempt: HashMap<(WindowId, i32, i32, u32), Instant>,
        warm_after_shrink_ns: Option<u64>,
        retired_handoffs: Vec<(u64, WindowId, u32)>,
    }

    impl HybridCompositor {
        pub fn new(
            displays: &[DisplayInfo],
            origin: Instant,
            config: HybridCompositorConfig,
        ) -> Result<Self> {
            let dev = SharedCompositorDevice::new()?;
            let mut stages = Vec::with_capacity(displays.len());
            for (idx, display) in displays.iter().enumerate() {
                stages.push(MonitorStage::new(idx as u32, display, &dev)?);
            }
            let _ = unsafe { dev.dcomp.Commit() };
            let primary_hz = displays
                .iter()
                .find(|d| d.is_primary)
                .and_then(|d| d.refresh_hz);

            Ok(Self {
                dev,
                stages,
                pool: GpuTexturePool::new(config.pool),
                diag: DiagnosticsRecorder::new(config.diagnostics),
                config,
                origin,
                primary_hz,
                frame_buf: Vec::with_capacity(32),
                visible_windows: Vec::new(),
                last_transfer_at: None,
                last_transition_was_rapid_transfer: false,
                last_transition_kind: TransitionKind::ReflowOrSwap,
                last_warm_attempt: HashMap::with_capacity(16),
                warm_after_shrink_ns: None,
                retired_handoffs: Vec::with_capacity(8),
            })
        }

        /// Drains `(generation, window, monitor_id)` tuples for nodes whose native handoff
        /// just committed so [`HybridCaptureManager`] can transition them out of active
        /// pre-handoff monitoring.
        pub fn take_committed_handoffs(&mut self) -> Vec<(u64, WindowId, u32)> {
            std::mem::take(&mut self.retired_handoffs)
        }

        pub fn gpu_context(&self) -> D3d11Context {
            self.dev.gpu.clone()
        }

        pub fn pool_stats(&self) -> TexturePoolStats {
            self.pool.stats()
        }

        pub fn diagnostics_summary(&self) -> DiagnosticsSummary {
            self.diag.summary()
        }

        pub fn update_capture_session_count(&mut self, active_sessions: usize) {
            self.diag
                .update_resources(self.pool.stats().total_bytes, active_sessions);
        }

        pub fn reconfigure(&mut self, config: HybridCompositorConfig) {
            for stage in &mut self.stages {
                stage.departure = None;
            }
            let rounded_changed = self.config.rounded_corners != config.rounded_corners;
            if !config.gpu_surface_cache {
                self.pool.clear();
            } else {
                self.pool.reconfigure(config.pool);
            }
            self.diag.set_enabled(config.diagnostics);
            self.config = config;
            if rounded_changed {
                for stage in &mut self.stages {
                    let r = window_corner_radius_px(stage.dpi_x, config.rounded_corners);
                    for node in stage.nodes.values() {
                        let _ = node.set_corner_radius(r);
                    }
                }
            }
        }

        pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
            self.visible_windows.clear();
            self.visible_windows.extend_from_slice(visible);
            self.pool.set_visible_windows(visible);
        }

        pub fn invalidate_user_content(&mut self, window: WindowId) {
            self.pool.invalidate_user_content(window);
            self.forget_departure(window);
            self.last_warm_attempt
                .retain(|(w, _, _, _), _| *w != window);
        }

        fn forget_departure(&mut self, window: WindowId) {
            for stage in &mut self.stages {
                if stage
                    .departure
                    .as_ref()
                    .is_some_and(|d| d.key.window == window)
                {
                    stage.departure = None;
                }
            }
        }

        pub(crate) fn expire_departures(&mut self) {
            for stage in &mut self.stages {
                if stage
                    .departure
                    .as_ref()
                    .is_some_and(|d| d.captured_at.elapsed() >= SOURCE_MAX_AGE)
                {
                    stage.departure = None;
                }
            }
        }

        pub fn overlay_handles(&self) -> Vec<isize> {
            self.stages.iter().map(|s| s.surface.raw_handle()).collect()
        }

        pub fn is_visible(&self) -> bool {
            self.stages.iter().any(|s| s.visible)
        }

        pub fn has_post_slide_hold(&self) -> bool {
            self.stages.iter().any(MonitorStage::has_post_slide_hold)
        }

        /// Samples the DirectComposition compositor clock so interruptions start
        /// from the exact currently presented frame pose on every monitor.
        pub fn sync_composed(
            &mut self,
            area: Option<Rect>,
            timeline: &mut MotionTimeline,
            now_ns: u64,
        ) {
            let any_active = self.stages.iter().any(|s| {
                s.visible
                    && (s.has_active_nodes() || s.has_post_slide_hold())
                    && match area {
                        Some(rect) => s.is_workspace_slide && s.area == rect,
                        None => !s.is_workspace_slide,
                    }
            });
            if !any_active {
                return;
            }
            let Some(last_ns) = win_sched::last_composed_ns(&self.dev.dcomp, self.origin) else {
                return;
            };
            timeline.sync_composed_pose(now_ns, last_ns);
            if area.is_none() {
                for stage in &mut self.stages {
                    if !stage.visible || stage.is_workspace_slide {
                        continue;
                    }
                    for (&win, node) in &mut stage.nodes {
                        if let Some(motion) = stage.transfer_motion
                            && node.attached_to_scene
                        {
                            node.current_pose = Pose::interpolate(
                                node.start_pose,
                                node.end_pose,
                                motion.progress(last_ns),
                            );
                            continue;
                        }
                        if !node.sm.is_active() && node.reshape_motion.is_none() {
                            continue;
                        }
                        if let Some(motion) = node.reshape_motion {
                            node.current_pose =
                                motion.sample(node.start_pose, node.end_pose, last_ns);
                        } else if let Some(path) = node.local_path {
                            node.current_pose = Pose::new(
                                path.sample(
                                    node.arrival_progress(last_ns)
                                        .unwrap_or_else(|| timeline.track_progress(win)),
                                ),
                                node.current_pose.alpha,
                            );
                        } else if let Some(track) =
                            timeline.slide_targets().find(|t| t.window == win)
                        {
                            let p = timeline.track_progress(win);
                            node.current_pose = Pose::interpolate(track.start, track.end, p);
                        }
                    }
                }
            }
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

            let mut any_prepared = false;
            let mut any_needs_snapshot_sync = false;
            let mut retired_neighbors = Vec::new();
            for stage in &mut self.stages {
                let mut previous_departure = stage.departure.take();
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
                    if workspace_area.is_none() || !stage.is_workspace_slide {
                        stage.hide_and_idle_all();
                    }
                    continue;
                }

                if let Some(old) = stage.outgoing_neighbor.take() {
                    retired_neighbors.push(old);
                }
                let interrupted_tiles = stage.transfer_motion.take().map(|_| {
                    stage
                        .nodes
                        .values()
                        .filter(|n| n.attached_to_scene)
                        .map(|n| n.window)
                        .collect::<Vec<_>>()
                });
                let stage_had_active = stage.has_active_nodes() || interrupted_tiles.is_some();
                let _ = unsafe { stage.root_visual.RemoveVisual(&stage.shade) };
                stage.pair_reshape = kind == TransitionKind::ReflowOrSwap
                    && !divider
                    && workspace_area.is_none()
                    && self.config.gpu_surface_cache
                    && is_pair_reshape(stage.area, targets, focused_window);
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

                let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
                let corner_radius =
                    window_corner_radius_px(stage.dpi_x, self.config.rounded_corners);
                let mut attached_count = 0usize;

                for &target in targets {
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
                    let was_active = node.sm.is_active()
                        || node.reshape_motion.is_some()
                        || interrupted_tiles
                            .as_ref()
                            .is_some_and(|ids| ids.contains(&node.window));
                    node.reshape_motion = None;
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
                    let is_popin = start_pose.alpha != end_pose.alpha && !stage.is_workspace_slide;

                    // Check GPU texture pool for a fresh, non-stale cached destination texture
                    // AND capture the exact lookup result for diagnostics.
                    let current_title_hash = query_window_title_hash(hwnd);
                    let mut cache_age_ms: Option<u64> = None;
                    let mut dest_tex_size = (0i32, 0i32);
                    let mut cached_dest_bg: Option<[u8; 4]> = None;
                    let mut cached_dest_edge_bands = None;
                    node.cached_destination_seam = None;
                    let (cached_dest, dest_lookup_label) = if !self.config.gpu_surface_cache {
                        (None, CacheMissReason::Disabled.as_str())
                    } else if !is_leave && !is_popin && !divider && !stage.is_workspace_slide {
                        match self.pool.lookup_detailed(
                            target.window,
                            end_pose.rect.width,
                            end_pose.rect.height,
                            stage.dpi_x,
                            DESTINATION_CACHE_MAX_AGE,
                            current_title_hash,
                        ) {
                            Ok((meta, surf)) => {
                                cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                                dest_tex_size =
                                    (meta.content_width as i32, meta.content_height as i32);
                                cached_dest_bg = meta.dominant_bg_bgra;
                                cached_dest_edge_bands = meta.edge_bands;
                                if meta.content_width as i32 == end_pose.rect.width
                                    && meta.content_height as i32 == end_pose.rect.height
                                {
                                    node.cached_destination_seam = Some((
                                        meta.baseline_edge_density,
                                        meta.dark_band_mask.0,
                                        meta.dark_band_mask.1,
                                    ));
                                }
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
                        dpi: stage.dpi_x,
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
                    let mut shape = TileTransitionShape::classify(
                        source_frame,
                        end_pose.rect,
                        is_enter,
                        is_leave,
                        is_popin,
                        divider,
                        has_destination,
                    );
                    let source_dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) };
                    let engine_hint = query_client_engine_hint(hwnd);
                    // A restored sibling can be shrinking too. Preserve its true
                    // shape only for a local, cold Chromium split. Growth, DPI
                    // changes and transfers still require repaint protection.
                    let cold_split = self.last_transition_kind == TransitionKind::MoveAndFollow
                        && shape == TileTransitionShape::Shrink
                        && cached_dest.is_none()
                        && source_dpi == stage.dpi_x
                        && engine_hint == ClientEngineHint::ChromiumElectron
                        && (source_frame.width.saturating_sub(end_pose.rect.width) > 300
                            || source_frame.height.saturating_sub(end_pose.rect.height) > 300);
                    if !was_uncloaked
                        && !stage.is_workspace_slide
                        && source_frame != end_pose.rect
                        && !cold_split
                    {
                        shape = TileTransitionShape::Grow {
                            cached_dest: cached_dest.is_some(),
                            is_divider: false,
                        };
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

                    // Fast-path continuous divider repeats (every 40-50 ms): preserve the
                    // crisp pre-burst source snapshot without recapturing half-painted frames
                    // or stalling on WaitForCommitCompletion.
                    if divider
                        && was_active
                        && node.has_source_backing()
                        && node
                            .retarget_divider_poses(
                                &self.dev.gpu,
                                &self.dev.dcomp,
                                border_bgra,
                                stage.area,
                                start_pose,
                                end_pose,
                            )
                            .is_ok()
                    {
                        if unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) }.is_ok()
                        {
                            node.attached_to_scene = true;
                            attached_count += 1;
                        }
                        self.diag.begin_transition(
                            generation,
                            target.window,
                            kind,
                            now_ns,
                            true,
                            true,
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
                            "DividerFastRetarget",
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
                        stage.dpi_x
                    };
                    let mut source_covers_end = false;
                    let mut authoritative_content = AuthoritativeContent::None;
                    let mut needs_sync = false;
                    let mut cache_hit = has_destination;

                    let pad_l = raw.map_or(0, |r| (source_frame.x - r.x).max(0));
                    let pad_t = raw.map_or(0, |r| (source_frame.y - r.y).max(0));

                    let src_ar =
                        source_frame.width.max(1) as f32 / source_frame.height.max(1) as f32;
                    let end_ar =
                        end_pose.rect.width.max(1) as f32 / end_pose.rect.height.max(1) as f32;
                    let extreme_aspect = (src_ar / end_ar).max(end_ar / src_ar) >= 2.2;
                    let dpi_differs = source_dpi != 0 && source_dpi != stage.dpi_x;

                    let use_cached_dest_as_authoritative = cached_dest.is_some()
                        && (!was_uncloaked
                            || matches!(
                                shape,
                                TileTransitionShape::Grow { .. }
                                    | TileTransitionShape::Reshape { .. }
                                    | TileTransitionShape::MonitorEnter { .. }
                            ));

                    if kind == TransitionKind::MoveAndFollow
                        && !divider
                        && self.config.gpu_surface_cache
                        && local_path.is_none()
                        && was_uncloaked
                        && source_dpi == stage.dpi_x
                        && matches!(shape, TileTransitionShape::Reshape { .. })
                        && source_frame.max_boundary_delta(start_pose.rect) <= 2
                        && start_pose.rect.overlaps(end_pose.rect)
                    {
                        stage.pair_reshape = true;
                    }
                    let (pending_destination, cached_dest) = if stage.pair_reshape
                        && matches!(shape, TileTransitionShape::Reshape { .. })
                        && source_frame.max_boundary_delta(start_pose.rect) <= 2
                        && was_uncloaked
                        && source_dpi == stage.dpi_x
                    {
                        (cached_dest, None)
                    } else {
                        (None, cached_dest)
                    };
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
                        source_backing_dpi = stage.dpi_x;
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
                                stage.dpi_x,
                                DESTINATION_CACHE_MAX_AGE,
                            )
                        } else {
                            None
                        };
                        if let Some((meta, surf)) = aspect_match {
                            let cand_ar = meta.content_width.max(1) as f32
                                / meta.content_height.max(1) as f32;
                            let cand_diff = (cand_ar / end_ar).max(end_ar / cand_ar);
                            let src_diff = (src_ar / end_ar).max(end_ar / src_ar);
                            let title_ok = current_title_hash == 0
                                || meta.title_hash == 0
                                || meta.title_hash == current_title_hash;
                            let same_target_dpi = meta.dpi_x == stage.dpi_x;
                            let (src_sx, src_sy) =
                                compute_source_content_scale(source_dpi, stage.dpi_x);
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
                            if title_ok
                                && same_target_dpi
                                && covers_more
                                && cand_diff * 1.25 < src_diff
                            {
                                source_backing = Some(StillSource::GpuSurface(surf));
                                source_backing_kind = "AspectCache";
                                source_content_size =
                                    (meta.content_width as i32, meta.content_height as i32);
                                source_backing_dpi = meta.dpi_x;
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
                                stage.dpi_x
                            };
                            if self.config.gpu_surface_cache
                                && !divider
                                && let Ok((meta, src_surf)) = self.pool.lookup_detailed(
                                    target.window,
                                    source_frame.width,
                                    source_frame.height,
                                    lookup_dpi,
                                    SOURCE_MAX_AGE,
                                    current_title_hash,
                                )
                            {
                                source_backing = Some(StillSource::GpuSurface(src_surf));
                                source_backing_kind = "GpuSource";
                                source_content_size =
                                    (meta.content_width as i32, meta.content_height as i32);
                                source_backing_dpi = meta.dpi_x;
                                authoritative_content = AuthoritativeContent::SourceSnapshot;
                                cache_hit = true;
                                cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                            } else if was_uncloaked
                                && let Ok((vis, thumb)) = self.dev.create_shared_thumbnail(
                                    dest_hwnd,
                                    HWND(hwnd as *mut _),
                                    Rect::new(
                                        pad_l,
                                        pad_t,
                                        source_frame.width,
                                        source_frame.height,
                                    ),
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
                                    && source_dpi == stage.dpi_x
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
                                    stage.dpi_x,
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
                                source_backing_dpi = meta.dpi_x;
                                authoritative_content = AuthoritativeContent::SourceSnapshot;
                                cache_hit = true;
                                cache_age_ms = Some(meta.captured_at.elapsed().as_millis() as u64);
                            }
                        }
                    }

                    // Live DWM shared visual (used directly on ConstantSize/PopIn/WorkspaceSlide,
                    // and hidden-gated behind validated GPU/source layers on Shrink/Grow/Reshape).
                    let live_visual = if !is_leave && !divider {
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
                    if source_backing.is_none() && live_visual.is_none() {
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
                            stage.dpi_x,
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

                    node.pending_destination = pending_destination
                        .map(|surface| (AuthoritativeContent::CachedDestination, surface));
                    let applied_scale = node.applied_source_scale();
                    let render_strategy: &'static str = match shape {
                        TileTransitionShape::ConstantSize
                        | TileTransitionShape::PopIn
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
                    if !node.attached_to_scene
                        && (node.sm.is_active() || node.reshape_motion.is_some())
                    {
                        node.reset_to_idle();
                        node.sm.apply(NodeEvent::Recover {
                            reason: RecoveryReason::EmergencyStop,
                        });
                        node.sm.apply(NodeEvent::RecoveryComplete);
                    }
                }

                if attached_count > 0 {
                    any_prepared = true;
                    if attached_count == 1 && kind == TransitionKind::MoveAndFollow {
                        let _ =
                            stage.retain_neighbor(&self.dev, &self.visible_windows, hwnd_by_window);
                    }
                    stage.pair_reshape &=
                        attached_count == 2 || kind == TransitionKind::MoveAndFollow;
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
            if matches!(
                kind,
                TransitionKind::ReflowOrSwap
                    | TransitionKind::MonitorTransfer
                    | TransitionKind::MoveAndFollow
            ) && !divider
                && self.stages.iter().any(|s| {
                    !s.visible
                        && (s.outgoing_neighbor.is_some()
                            || s.nodes.values().filter(|n| n.attached_to_scene).count() == 2)
                })
            {
                let _ = unsafe { self.dev.dcomp.WaitForCommitCompletion() };
                any_needs_snapshot_sync = false;
            }

            // Show all affected overlay surfaces (below Caelestia Shell) BEFORE SetWindowPos.
            for stage in &mut self.stages {
                if stage.has_active_nodes() {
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
            if workspace_area.is_some() {
                let _ = self.commit_workspace_slide_animations(timeline);
            }

            true
        }

        fn commit_workspace_slide_animations(&mut self, timeline: &mut MotionTimeline) -> bool {
            let Some(timing) = timeline.compositor_timing(self.primary_hz) else {
                for stage in &mut self.stages {
                    if stage.is_workspace_slide && stage.has_active_nodes() {
                        stage.static_fallback = true;
                    }
                }
                return false;
            };
            let Ok(begin_qpc) =
                win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, timing.start_ns)
            else {
                for stage in &mut self.stages {
                    if stage.is_workspace_slide && stage.has_active_nodes() {
                        stage.static_fallback = true;
                    }
                }
                return false;
            };
            let deadline_ns = timing.start_ns.saturating_add(timing.duration_ns);
            for stage in &mut self.stages {
                if !stage.is_workspace_slide || !stage.has_active_nodes() {
                    continue;
                }
                for node in stage.nodes.values_mut() {
                    if !node.sm.is_active() {
                        continue;
                    }
                    if node
                        .commit_gpu_animations(
                            &self.dev.dcomp,
                            stage.area,
                            node.start_pose,
                            node.end_pose,
                            timing,
                            begin_qpc,
                        )
                        .is_ok()
                    {
                        node.sm.apply(NodeEvent::CommitMotion {
                            generation: stage.active_generation,
                            started_ns: timing.start_ns,
                            deadline_ns,
                        });
                    } else {
                        stage.static_fallback = true;
                    }
                }
            }
            if unsafe { self.dev.dcomp.Commit() }.is_ok() {
                timeline.commit_slide_timing(timing);
                true
            } else {
                for stage in &mut self.stages {
                    if stage.is_workspace_slide && stage.has_active_nodes() {
                        stage.static_fallback = true;
                    }
                }
                false
            }
        }

        /// Called immediately AFTER `Controller` applies final native Win32 bounds & uncloaking.
        /// Commits GPU animations across all monitors in ONE atomic `Commit()` and returns
        /// the list of `CaptureTarget`s for asynchronous WGC + GPU compute shader validation.
        pub fn after_placement(
            &mut self,
            timeline: &mut MotionTimeline,
            hwnd_by_window: &HashMap<WindowId, isize>,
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
                                && (n.shape.exposes_new_pixels()
                                    || (fresh_start && n.needs_snapshot_sync))
                        })
                })
                .filter_map(|s| s.refresh_hz)
                .filter(|&hz| hz > 1)
                .min();
            if let Some(hz) = slowest_hz {
                timeline.wait_for_resize_frame(now_ns, hz);
            }

            let Some(base_timing) = timeline.resize_timing() else {
                for stage in &mut self.stages {
                    if stage.visible && !stage.is_workspace_slide {
                        stage.static_fallback = true;
                    }
                }
                return Vec::new();
            };

            let Ok(begin_qpc) =
                win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, base_timing.start_ns)
            else {
                for stage in &mut self.stages {
                    if stage.visible && !stage.is_workspace_slide {
                        stage.static_fallback = true;
                    }
                }
                return Vec::new();
            };

            let is_monitor_transfer = self.last_transition_kind == TransitionKind::MonitorTransfer;
            let recent_reversal = is_monitor_transfer && self.last_transition_was_rapid_transfer;

            let mut capture_targets = Vec::new();
            let mut commit_ok = true;

            for stage in &mut self.stages {
                if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
                    continue;
                }
                let reshape_tile = |n: &WindowNode| {
                    matches!(n.shape, TileTransitionShape::Reshape { .. })
                        && n.was_uncloaked
                        && n.source_dpi == stage.dpi_x
                        && n.has_source_backing()
                        && n.start_pose.rect.overlaps(n.end_pose.rect)
                        && n.source_frame.max_boundary_delta(n.start_pose.rect) <= 2
                };
                let reshape_motion = if stage.pair_reshape
                    && stage
                        .nodes
                        .values()
                        .any(|n| n.attached_to_scene && reshape_tile(n))
                {
                    let mut closing = base_timing;
                    if stage.nodes.values().any(|n| {
                        n.attached_to_scene && reshape_tile(n) && n.pending_destination.is_none()
                    }) {
                        closing.duration_ns = closing
                            .duration_ns
                            .saturating_add((closing.duration_ns / 2).min(160_000_000));
                    }
                    Some(ReshapeMotion::Closing(closing))
                } else {
                    None
                };
                if stage.pair_reshape && reshape_motion.is_none() {
                    for node in stage
                        .nodes
                        .values_mut()
                        .filter(|n| n.attached_to_scene && n.pending_destination.is_some())
                    {
                        let _ = node.show_destination();
                    }
                }
                if (self.last_transition_kind == TransitionKind::ReflowOrSwap
                    || reshape_motion.is_some())
                    && stage.nodes.values().filter(|n| n.attached_to_scene).count() == 2
                    && !is_monitor_transfer
                    && (reshape_motion.is_some()
                        || stage
                            .nodes
                            .values()
                            .filter(|n| n.attached_to_scene)
                            .all(|n| n.shape == TileTransitionShape::ConstantSize))
                {
                    let _ = stage.shade_gaps(
                        &self.dev.dcomp,
                        begin_qpc,
                        base_timing.duration_ns,
                        reshape_motion,
                    );
                }
                let stage_capture_start = capture_targets.len();
                let frame_period_ns = monitor_frame_period_ns(stage.refresh_hz);
                let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
                let solo_transfer = is_monitor_transfer
                    && self.config.gpu_surface_cache
                    && stage.nodes.values().filter(|n| n.attached_to_scene).count() == 1;

                let tiles = stage.nodes.values().filter(|n| n.attached_to_scene);
                if (is_monitor_transfer
                    || self.last_transition_kind == TransitionKind::MoveAndFollow
                    || (self.last_transition_kind == TransitionKind::ReflowOrSwap
                        && tiles.clone().count() == 1))
                    && self.config.gpu_surface_cache
                    && !solo_transfer
                    && tiles.clone().any(|n| n.needs_transfer_coverage())
                    && tiles.clone().all(|n| {
                        !matches!(
                            n.shape,
                            TileTransitionShape::Reshape { .. } | TileTransitionShape::PopIn
                        )
                    })
                {
                    stage.transfer_motion = Some(TransferMotion::Waiting(base_timing));
                }

                for node in stage.nodes.values_mut() {
                    if !node.sm.is_active() {
                        continue;
                    }
                    self.diag
                        .mark_native_placed(stage.active_generation, node.window, now_ns);

                    // If this node was cloaked before placement (e.g. MoveAndFollow returning to an
                    // occupied workspace like `move_ws7_split`!), attach its live thumbnail now that
                    // the window has been uncloaked, and validate its repaint!
                    if !node.was_uncloaked && node.live.is_none() {
                        let backend = Win32Backend::new();
                        if let (Some(raw), Some(ext)) = (
                            Win32Backend::raw_window_rect(node.hwnd),
                            backend.extended_frame_bounds(node.hwnd),
                        ) {
                            let pad_l = (ext.x - raw.x).max(0);
                            let pad_t = (ext.y - raw.y).max(0);
                            if let Ok((vis, thumb)) = self.dev.create_shared_thumbnail(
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

                    let tile_timing = timeline
                        .track_resize_timing(node.window)
                        .unwrap_or(base_timing);

                    node.reshape_motion = reshape_motion.filter(|_| reshape_tile(node));
                    let (goal, motion_timing) = match node.reshape_motion {
                        Some(ReshapeMotion::Closing(t)) => {
                            (reshape_crop(node.start_pose.rect, node.end_pose.rect), t)
                        }
                        _ => (node.end_pose, tile_timing),
                    };
                    if stage.transfer_motion.is_none()
                        && node
                            .commit_gpu_animations(
                                &self.dev.dcomp,
                                stage.area,
                                node.start_pose,
                                goal,
                                motion_timing,
                                begin_qpc,
                            )
                            .is_err()
                    {
                        commit_ok = false;
                        break;
                    }

                    let is_reversed_growth =
                        should_guard_reversed_growth(recent_reversal, node.shape);

                    let dpi_changed = node.source_dpi != 0 && node.source_dpi != stage.dpi_x;
                    let extreme_growth = node.end_pose.rect.width
                        > node.source_frame.width.saturating_mul(2)
                        || node.end_pose.rect.height > node.source_frame.height.saturating_mul(2);
                    // Guard reflow unless a live thumbnail can follow the app directly.
                    let was_uncloaked_resize =
                        !node.was_uncloaked && node.source_frame != node.end_pose.rect;
                    let large_shrink = is_large_chromium_shrink(node);
                    let mut live_shrink = false;
                    if large_shrink
                        && stage.transfer_motion.is_none()
                        && tile_timing.duration_ns > 0
                        && self.config.gpu_surface_cache
                        && node.has_source_backing()
                    {
                        let surface = cached_shrink_surface(&mut self.pool, node, stage.dpi_x);
                        let live_ok = self.last_transition_kind == TransitionKind::MoveAndFollow
                            && node.source_dpi == stage.dpi_x
                            && node.live.is_some();
                        let use_live = surface.is_none() && live_ok;
                        if (surface.is_some() || use_live)
                            && node
                                .schedule_shrink_cut(
                                    &self.dev.dcomp,
                                    begin_qpc,
                                    tile_timing.duration_ns,
                                    surface,
                                )
                                .is_ok()
                        {
                            live_shrink = use_live;
                            self.diag.set_authoritative_layer(
                                stage.active_generation,
                                node.window,
                                stage.monitor_id,
                                node.authoritative.as_str(),
                            );
                        }
                    }
                    // A live view already follows the native surface. Waiting for a
                    // separate readback cannot improve it. Warm the cache at rest.
                    let needs_reflow_guard = (was_uncloaked_resize || large_shrink) && !live_shrink;
                    let base_extra = if is_reversed_growth {
                        480 * 1_000_000
                    } else if dpi_changed || (is_monitor_transfer && extreme_growth) {
                        // First-time mixed-DPI or >2x monitor transfer needs headroom for
                        // WM_DPICHANGED + Chromium re-layout even before EWMA profiling warms up.
                        520 * 1_000_000
                    } else if is_monitor_transfer {
                        320 * 1_000_000
                    } else if needs_reflow_guard {
                        280 * 1_000_000
                    } else {
                        180 * 1_000_000
                    };
                    let effective_shape = if needs_reflow_guard {
                        TileTransitionShape::Grow {
                            cached_dest: false,
                            is_divider: false,
                        }
                    } else {
                        node.shape
                    };
                    let category = classify_transition_category(
                        effective_shape,
                        node.source_frame,
                        node.end_pose.rect,
                        is_monitor_transfer,
                        is_reversed_growth,
                        dpi_changed,
                        needs_reflow_guard,
                    );
                    node.category = category;
                    let adaptive_extra =
                        adaptive_extra_fn(node.pid, category, node.engine_hint, base_extra);
                    self.diag.set_transition_profile(
                        stage.active_generation,
                        node.window,
                        stage.monitor_id,
                        category,
                        node.engine_hint,
                        node.source_dpi,
                        stage.dpi_x,
                        (node.source_frame.width, node.source_frame.height),
                        (node.end_pose.rect.width, node.end_pose.rect.height),
                    );

                    let plan = HandoffPlan::build(
                        effective_shape,
                        tile_timing.start_ns,
                        tile_timing.duration_ns,
                        frame_period_ns,
                        node.source_frame,
                        node.end_pose.rect,
                        is_monitor_transfer,
                        is_reversed_growth,
                        adaptive_extra,
                    );

                    node.plan = Some(plan);
                    if solo_transfer && dpi_changed && !recent_reversal {
                        node.defer_cold_arrival(
                            &self.dev.dcomp,
                            self.origin,
                            stage.area,
                            tile_timing,
                        );
                    }
                    if live_shrink {
                        // Bounds settle before Chromium repaints. A cache-only
                        // capture at slide end can save the crop as a valid layout.
                        self.warm_after_shrink_ns = Some(plan.slide_end_ns.saturating_add(
                            crate::render::compositor::handoff::BASE_TRANSFER_EXTRA_NS,
                        ));
                    }
                    node.sm.apply(NodeEvent::CommitMotion {
                        generation: stage.active_generation,
                        started_ns: tile_timing.start_ns,
                        deadline_ns: plan.slide_end_ns,
                    });

                    // Enqueue asynchronous WGC + GPU compute shader validation for every tile
                    // that exposes new pixels OR needs settled GPU cache population.
                    let needs_probe = plan.wait_reason.is_some()
                        || (self.config.gpu_surface_cache
                            && matches!(node.shape, TileTransitionShape::Shrink));
                    if needs_probe
                        && !live_shrink
                        && let Some(&hwnd) = hwnd_by_window.get(&node.window)
                    {
                        capture_targets.push(CaptureTarget {
                            generation: stage.active_generation,
                            window: node.window,
                            hwnd,
                            pid: node.pid,
                            old_width: node.source_frame.width,
                            old_height: node.source_frame.height,
                            target_width: node.end_pose.rect.width,
                            target_height: node.end_pose.rect.height,
                            not_before_ns: plan.probe_not_before_ns,
                            is_reversed_growth: plan.is_reversed_growth,
                            previous_content_hash: node.last_content_hash,
                            deadline_ns: plan.hard_deadline_ns,
                            monitor_deadline_ns: 0,
                            adaptive_protection: self.config.adaptive_repaint_protection,
                            was_uncloaked_resize,
                            source_dpi: node.source_dpi,
                            target_dpi: stage.dpi_x,
                            monitor_id: stage.monitor_id,
                            cache_only: false,
                            pair: if stage.transfer_motion.is_some()
                                && node.needs_transfer_coverage()
                            {
                                PairCapture::Transfer {
                                    source_span: node.effective_source_span(),
                                }
                            } else if !is_reversed_growth
                                && !dpi_changed
                                && !is_monitor_transfer
                                && matches!(node.shape, TileTransitionShape::Reshape { .. })
                                && stage.pair_reshape
                            {
                                if node.is_showing_cached_destination()
                                    || node.pending_destination.is_some()
                                {
                                    let (edges, dark_cols, dark_rows) =
                                        node.cached_destination_seam.unwrap_or((0.0, 0, 0));
                                    PairCapture::Cached {
                                        edge_density_bits: edges.to_bits(),
                                        dark_cols,
                                        dark_rows,
                                    }
                                } else {
                                    PairCapture::Cold
                                }
                            } else {
                                PairCapture::None
                            },
                            category,
                            engine_hint: node.engine_hint,
                        });
                    }
                }
                if stage.pair_reshape || stage.transfer_motion.is_some() {
                    let deadline = capture_targets[stage_capture_start..]
                        .iter()
                        .map(|t| t.deadline_ns)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(200_000_000);
                    for t in &mut capture_targets[stage_capture_start..] {
                        t.monitor_deadline_ns = t.monitor_deadline_ns.max(deadline);
                    }
                }
            }
            if commit_ok && unsafe { self.dev.dcomp.Commit() }.is_ok() {
                timeline.commit_slide_timing(base_timing);
                capture_targets
            } else {
                self.diag.record_device_error();
                for stage in &mut self.stages {
                    if stage.visible && !stage.is_workspace_slide {
                        stage.static_fallback = true;
                    }
                }
                Vec::new()
            }
        }

        pub(crate) fn shrink_cache_due(&self, now_ns: u64) -> bool {
            self.warm_after_shrink_ns.is_some_and(|at| now_ns >= at)
        }

        /// Builds low-priority background `cache_only` capture targets for currently resting
        /// visible windows that lack a fresh GPU snapshot at their current size and DPI.
        /// Ensures moving a resting window away and back (e.g. primary -> portrait -> primary)
        /// hits the GPU cache immediately with crisp native-DPI content.
        pub fn build_warm_cache_targets(
            &mut self,
            visible: &[(WindowId, isize, Rect)],
            now_ns: u64,
        ) -> Vec<CaptureTarget> {
            if self.is_visible() || self.warm_after_shrink_ns.is_some_and(|at| now_ns < at) {
                return Vec::new();
            }
            self.warm_after_shrink_ns = None;
            if !self.config.gpu_surface_cache {
                return Vec::new();
            }
            self.pool.expire();
            let backend = Win32Backend::new();
            let now = Instant::now();
            let mut targets = Vec::new();
            for &(window, hwnd, rect) in visible {
                if hwnd == 0 || !backend.is_uncloaked(hwnd) {
                    continue;
                }
                let Some(ext) = backend.extended_frame_bounds(hwnd) else {
                    continue;
                };
                if ext.width <= 0 || ext.height <= 0 {
                    continue;
                }
                let Some(stage) = self
                    .stages
                    .iter()
                    .find(|s| s.area.overlaps(ext) || s.area.overlaps(rect))
                else {
                    continue;
                };
                let warm_key = (window, ext.width, ext.height, stage.dpi_x);
                if self
                    .last_warm_attempt
                    .get(&warm_key)
                    .is_some_and(|t| now.saturating_duration_since(*t) < Duration::from_secs(3))
                {
                    continue;
                }
                if self.pool.has_fresh_snapshot(
                    window,
                    ext.width,
                    ext.height,
                    stage.dpi_x,
                    WARM_CACHE_REFRESH_AGE,
                ) {
                    continue;
                }
                let Some(pid) = Win32Backend::current_pid(hwnd) else {
                    continue;
                };
                self.last_warm_attempt.insert(warm_key, now);
                targets.push(CaptureTarget {
                    generation: 0,
                    window,
                    hwnd,
                    pid,
                    old_width: ext.width,
                    old_height: ext.height,
                    target_width: ext.width,
                    target_height: ext.height,
                    not_before_ns: now_ns,
                    is_reversed_growth: false,
                    previous_content_hash: None,
                    deadline_ns: now_ns.saturating_add(1_500 * 1_000_000),
                    monitor_deadline_ns: 0,
                    adaptive_protection: false,
                    was_uncloaked_resize: false,
                    source_dpi: stage.dpi_x,
                    target_dpi: stage.dpi_x,
                    monitor_id: stage.monitor_id,
                    cache_only: true,
                    pair: PairCapture::None,
                    category: TransitionCategory::SmallAdjustment,
                    engine_hint: query_client_engine_hint(hwnd),
                });
            }
            targets
        }

        /// Processes an asynchronous event from [`HybridCaptureManager`].
        pub fn on_capture_event(
            &mut self,
            event: CaptureEvent,
            captured: Option<ValidatedGpuFrame>,
            now_ns: u64,
        ) {
            match event {
                CaptureEvent::FrameRejected {
                    generation,
                    window,
                    monitor_id,
                    reason,
                } => {
                    self.diag.record_rejection_on_monitor(
                        generation,
                        window,
                        Some(monitor_id),
                        reason,
                    );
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
                        let candidates: Vec<(u32, u64, bool, TileTransitionShape)> =
                            self.stages
                                .iter()
                                .map(|s| {
                                    let (active, shape) =
                                        s.nodes.get(&window).map_or(
                                            (false, TileTransitionShape::ConstantSize),
                                            |n| (n.sm.is_active(), n.shape),
                                        );
                                    (s.monitor_id, s.active_generation, active, shape)
                                })
                                .collect();
                        select_capture_target_stage(&candidates, monitor_id, generation)
                    };
                    if target_stage_idx.is_some_and(|idx| {
                        let stage = &self.stages[idx];
                        stage.nodes.get(&window).is_some_and(|n| {
                            (stage.pair_reshape
                                && (n.pending_destination.is_some()
                                    || n.is_showing_cached_destination()
                                    || n.has_validated_gpu_surface))
                                || keep_arrival_preview(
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
                            let _ = node.set_backdrop_color(&self.dev.gpu, bg);
                            dirty = true;
                        }
                        if let Some(bands) = edge_bands {
                            let _ = node.set_edge_bands(&self.dev.gpu, bands);
                            dirty = true;
                        }
                        if let Some(ref surf) = uploaded_surface
                            && (node.shape.exposes_new_pixels()
                                || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                        {
                            let in_wait = matches!(
                                node.sm.state(),
                                WindowCompositorState::WaitingForNativeFrame { .. }
                            );
                            if matches!(node.reshape_motion, Some(ReshapeMotion::Closing(_)))
                                || (matches!(
                                    stage.transfer_motion,
                                    Some(TransferMotion::Waiting(_))
                                ) && node.needs_transfer_coverage())
                            {
                                node.pending_destination = Some((
                                    AuthoritativeContent::ValidatedDestination,
                                    surf.clone(),
                                ));
                            } else if (stage.transfer_motion.is_some()
                                && node.shape == TileTransitionShape::Shrink)
                                || plan_atomic_destination_replacement(node.shape, in_wait)
                                    .is_none()
                            {
                                node.staged_shrink = Some((surf.clone(), prov_tex_size));
                            } else if node
                                .present_validated_gpu_surface(surf.clone(), prov_tex_size)
                                .is_ok()
                            {
                                // A full-size provisional texture can still be at the
                                // old scroll offset. Only FrameReady starts a deferred slide.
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
                    if target_stage_idx.is_some_and(|i| self.stages[i].transfer_motion.is_some()) {
                        self.retire_idle_stages();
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
                        let candidates: Vec<(u32, u64, bool, TileTransitionShape)> =
                            self.stages
                                .iter()
                                .map(|s| {
                                    let pending_reveal = s.visible
                                        && s.pending_reveal_handoffs
                                            .iter()
                                            .any(|&(g, w)| g == generation && w == window);
                                    let (active, shape) =
                                        s.nodes.get(&window).map_or(
                                            (false, TileTransitionShape::ConstantSize),
                                            |n| (n.sm.is_active() || pending_reveal, n.shape),
                                        );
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
                            // Revoke handoff authorization while keeping the immutable valid
                            // Layer 4 GPU texture visible on screen!
                            node.validated_ready_at_ns = None;
                            node.validated_reason = None;
                            node.staged_shrink = None;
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
                    if !self.config.gpu_surface_cache || self.is_visible() {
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
                    let title_hash = query_window_title_hash(hwnd);
                    self.pool.check_content_drift_and_bump_epoch(
                        window,
                        frame.width,
                        frame.height,
                        dpi_x,
                        title_hash,
                        dominant_bg_bgra,
                        interior_edge_density,
                    );
                    let raw_bounds = Win32Backend::raw_window_rect(hwnd).unwrap_or(ext);
                    let min_gen = self.pool.min_generation(window);
                    let _ = self.pool.upload_validated(
                        &self.dev.gpu,
                        &self.dev.dcomp,
                        window,
                        hwnd,
                        pid,
                        monitor_id,
                        dpi_x,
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
                        let candidates: Vec<(u32, u64, bool, TileTransitionShape)> =
                            self.stages
                                .iter()
                                .map(|s| {
                                    let (active, shape) =
                                        s.nodes.get(&window).map_or(
                                            (false, TileTransitionShape::ConstantSize),
                                            |n| (n.sm.is_active(), n.shape),
                                        );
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
                            let (mon_id, dpi_x, hwnd, pid, end_rect) =
                                (s.monitor_id, s.dpi_x, n.hwnd, n.pid, n.end_pose.rect);
                            let raw_bounds =
                                Win32Backend::raw_window_rect(hwnd).unwrap_or(end_rect);
                            let title_hash = query_window_title_hash(hwnd);
                            match self.pool.upload_validated(
                                &self.dev.gpu,
                                &self.dev.dcomp,
                                window,
                                hwnd,
                                pid,
                                mon_id,
                                dpi_x,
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
                        let closing =
                            matches!(node.reshape_motion, Some(ReshapeMotion::Closing(_)))
                                || (matches!(
                                    stage.transfer_motion,
                                    Some(TransferMotion::Waiting(_))
                                ) && node.needs_transfer_coverage());
                        if closing && let Some(surf) = &uploaded_surface {
                            node.pending_destination =
                                Some((AuthoritativeContent::ValidatedDestination, surf.clone()));
                        }
                        let delayed_shrink = stage.transfer_motion.is_some()
                            && node.shape == TileTransitionShape::Shrink;
                        if delayed_shrink && let Some(surf) = &uploaded_surface {
                            node.staged_shrink = Some((surf.clone(), uploaded_tex_size));
                        }
                        let keep_preview = closing
                            || delayed_shrink
                            || (stage.pair_reshape && node.is_showing_cached_destination())
                            || keep_arrival_preview(
                                self.last_transition_kind,
                                node.local_path,
                                node.shape,
                                node.engine_hint,
                                node.authoritative,
                            );
                        if !is_bounds_fallback {
                            node.last_content_hash = Some(content_hash);
                        }
                        if !is_bounds_fallback && !keep_preview {
                            if let Some(bg) = dominant_bg_bgra {
                                let _ = node.set_backdrop_color(&self.dev.gpu, bg);
                                dirty = true;
                            }
                            if let Some(bands) = edge_bands {
                                let _ = node.set_edge_bands(&self.dev.gpu, bands);
                                dirty = true;
                            }
                        }

                        // Cache and validate the new frame even when the existing
                        // preview should go directly to native presentation.
                        let uploaded_surface = uploaded_surface.filter(|_| !keep_preview);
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

                        dirty |= node.start_cold_arrival(
                            &self.dev.dcomp,
                            self.origin,
                            stage.area,
                            now_ns,
                        );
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

                    if dirty {
                        let _ = unsafe { self.dev.dcomp.Commit() };
                    }
                    self.retire_idle_stages();
                    self.diag.update_resources(self.pool.stats().total_bytes, 0);
                }
            }
        }

        /// Evaluates one frame tick on the compositor clock, advancing static fallback
        /// poses if needed, checking deadlines, verifying native alignment before handoff,
        /// and hiding completed stages cleanly.
        pub fn present_frame(
            &mut self,
            timeline: &mut MotionTimeline,
            now_ns: u64,
            workspace_area: Option<Rect>,
        ) {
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
                                    && stage.transfer_motion.is_none()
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
                                                stage.dpi_x,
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
                                p.fade_duration_ns(
                                    node.shape,
                                    node.has_validated_gpu_surface,
                                    reason,
                                )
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
                                NodeAction::RevealNativeAndIdle { generation, reason } => {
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
                        NodeAction::RevealNativeAndIdle { generation, reason } => {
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

        fn retire_idle_stages(&mut self) {
            let mut committed_cleanup = false;
            let mut revealed: Vec<(u64, WindowId, u32)> = Vec::new();
            for stage in &mut self.stages {
                if stage.visible && stage.transfer_motion.is_some() {
                    match stage.advance_transfer(
                        &self.dev,
                        &mut self.pool,
                        self.origin,
                        self.origin.elapsed().as_nanos() as u64,
                    ) {
                        Ok(dirty) => committed_cleanup |= dirty,
                        Err(_) => {
                            stage.transfer_motion = None;
                            for n in stage.nodes.values_mut().filter(|n| n.attached_to_scene) {
                                let _ =
                                    n.apply_static_pose(&self.dev.dcomp, stage.area, n.end_pose);
                            }
                            committed_cleanup = true;
                        }
                    }
                    if stage.transfer_motion.is_some() {
                        continue;
                    }
                }
                if stage.visible && stage.pair_reshape {
                    match stage.advance_reshape(
                        &self.dev,
                        self.origin,
                        self.origin.elapsed().as_nanos() as u64,
                    ) {
                        Ok(dirty) => committed_cleanup |= dirty,
                        Err(_) => {
                            stage.pair_reshape = false;
                            for node in stage.nodes.values_mut().filter(|n| n.attached_to_scene) {
                                node.reshape_motion = None;
                                let _ = node.apply_static_pose(
                                    &self.dev.dcomp,
                                    stage.area,
                                    node.end_pose,
                                );
                            }
                            committed_cleanup = true;
                        }
                    }
                    if stage.nodes.values().any(|n| n.reshape_motion.is_some()) {
                        continue;
                    }
                }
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
            }
        }

        /// Safely removes a closed or minimized window without flashing active siblings.
        pub fn remove_source(&mut self, window: WindowId, mut cancel: impl FnMut(Rect)) {
            self.forget_departure(window);
            self.pool.remove_window(window);
            let mut dirty = false;
            for stage in &mut self.stages {
                if stage
                    .outgoing_neighbor
                    .as_ref()
                    .is_some_and(|(id, _)| *id == window)
                {
                    stage.outgoing_neighbor = None;
                }
                if let Some(mut node) = stage.nodes.remove(&window) {
                    if node.attached_to_scene {
                        let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                        dirty = true;
                    }
                    node.reset_to_idle();
                    if !stage.has_active_nodes() && stage.visible {
                        cancel(stage.area);
                        stage.hide_and_idle_all();
                        dirty = true;
                    }
                }
            }
            if dirty {
                let _ = unsafe { self.dev.dcomp.Commit() };
            }
        }

        pub fn hide_preview(&mut self, workspace_area: Option<Rect>) {
            let mut dirty = false;
            for stage in &mut self.stages {
                if workspace_area.is_none_or(|a| a == stage.area) {
                    stage.departure = None;
                    if stage.visible {
                        stage.hide_and_idle_all();
                        dirty = true;
                    }
                }
            }
            if dirty {
                let _ = unsafe { self.dev.dcomp.Commit() };
            }
        }

        pub fn cancel_and_hide(&mut self) {
            self.hide_preview(None);
        }

        pub fn rebuild(&mut self, displays: &[DisplayInfo]) -> Result<()> {
            self.cancel_and_hide();
            self.pool.clear();
            let dev = SharedCompositorDevice::new()?;
            let mut stages = Vec::with_capacity(displays.len());
            for (idx, d) in displays.iter().enumerate() {
                stages.push(MonitorStage::new(idx as u32, d, &dev)?);
            }
            let _ = unsafe { dev.dcomp.Commit() };
            self.dev = dev;
            self.stages = stages;
            self.primary_hz = displays
                .iter()
                .find(|d| d.is_primary)
                .and_then(|d| d.refresh_hz);
            Ok(())
        }
    }

    impl Drop for HybridCompositor {
        fn drop(&mut self) {
            self.cancel_and_hide();
            self.pool.clear();
        }
    }

    #[cfg(test)]
    fn waiting_transfer() -> (SharedCompositorDevice, MonitorStage, TrackTarget) {
        let area = Rect::new(105, 18, 2757, 1764);
        let display = super::tests::test_display("primary", true, area, 168, 120);
        let dev = SharedCompositorDevice::new().unwrap();
        let mut stage = MonitorStage::new(0, &display, &dev).unwrap();
        let start = Rect::new(1494, 32, 1354, 1736);
        let end = Rect::new(119, 32, 2729, 1736);
        let id = WindowId(1);
        let target = TrackTarget {
            window: id,
            start: Pose::opaque(start),
            end: Pose::opaque(end),
            native_scale: true,
        };
        let mut timeline = MotionTimeline::with_capacity(2);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            monitor_transfer_ms: 320,
            ..crate::config::MotionSection::DEFAULT
        });
        timeline.start_or_retarget(1, 0, TransitionKind::MonitorTransfer, &[target]);
        let timing = timeline.resize_timing().unwrap();
        let mut tile = WindowNode::new(id, &dev.gpu, &dev.dcomp, 0., [0; 4]).unwrap();
        tile.attached_to_scene = true;
        tile.shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        let still = StillSource::DwmFrozen {
            visual: unsafe { dev.dcomp.CreateVisual() }.unwrap(),
            _thumb: SharedThumbHandle(0),
        };
        tile.configure_layers(
            &dev.gpu,
            &dev.dcomp,
            AuthoritativeContent::SourceSnapshot,
            Some(still),
            (start.width, start.height),
            168,
            168,
            false,
            None,
            None,
            None,
            [0; 4],
            false,
            area,
            target.start,
            target.end,
            start,
        )
        .unwrap();
        tile.sm.apply(NodeEvent::BeginPrepare {
            generation: 1,
            now_ns: 0,
        });
        stage.nodes.insert(id, tile);
        stage.transfer_motion = Some(TransferMotion::Waiting(timing));
        (dev, stage, target)
    }

    #[cfg(test)]
    fn stage_growing_preview(dev: &SharedCompositorDevice, node: &mut WindowNode) {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
        };
        let end = node.end_pose.rect;
        let surface = unsafe {
            dev.dcomp.CreateSurface(
                end.width as u32,
                end.height as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
        }
        .unwrap();
        node.pending_destination = Some((
            AuthoritativeContent::ValidatedDestination,
            std::rc::Rc::new(surface),
        ));
    }

    #[test]
    fn transfer_timeout_keeps_the_frozen_source_without_starting_another_animation() {
        use crate::render::compositor::state::WaitReason;
        let (dev, mut stage, target) = waiting_transfer();
        let node = stage.nodes.get_mut(&target.window).unwrap();
        node.live = Some(LiveThumbVisual {
            hwnd: 0,
            visual: unsafe { dev.dcomp.CreateVisual() }.unwrap(),
            _thumb: SharedThumbHandle(0),
            origin: (0, 0),
        });
        node.sm.apply(NodeEvent::CommitMotion {
            generation: 1,
            started_ns: 0,
            deadline_ns: 320_000_000,
        });
        node.sm.apply(NodeEvent::MotionDeadlineReached {
            generation: 1,
            now_ns: 320_000_000,
            wait_if_unready: Some((580_000_000, WaitReason::ExposedRegionPaint)),
            handoff_fade_ns: 0,
        });
        let now = 580_000_000;
        assert!(matches!(
            node.sm.apply(NodeEvent::Tick {
                now_ns: now,
                timeout_fade_ns: 0
            }),
            NodeAction::RevealNativeAndIdle {
                reason: HandoffReason::BoundedTimeout,
                ..
            }
        ));
        let mut pool = GpuTexturePool::new(TexturePoolConfig::default());
        assert!(
            !stage
                .advance_transfer(&dev, &mut pool, Instant::now(), now)
                .unwrap()
        );
        assert!(stage.transfer_motion.is_none());
        assert_eq!(
            stage.nodes[&target.window].authoritative,
            AuthoritativeContent::SourceSnapshot
        );
        assert!(!stage.has_post_slide_hold());
    }

    #[test]
    fn deferred_shrink_uses_a_cached_cut_then_presents_a_late_frame_at_landing() {
        use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        let (dev, mut stage, target) = waiting_transfer();
        let mut pool = GpuTexturePool::new(TexturePoolConfig::default());
        let id = WindowId(2);
        let mut shrink = WindowNode::new(id, &dev.gpu, &dev.dcomp, 0., [0; 4]).unwrap();
        shrink.attached_to_scene = true;
        shrink.shape = TileTransitionShape::Shrink;
        shrink.engine_hint = ClientEngineHint::ChromiumElectron;
        let end = Rect::new(119, 32, 64, 64);
        shrink.start_pose = Pose::opaque(Rect::new(119, 32, 640, 64));
        shrink.source_frame = shrink.start_pose.rect;
        shrink.end_pose = Pose::opaque(end);
        stage.nodes.insert(id, shrink);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 64,
            Height: 64,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let mut tex = None;
        unsafe {
            dev.gpu
                .device()
                .CreateTexture2D(&desc, None, Some(&mut tex))
        }
        .unwrap();
        let tex = tex.unwrap();
        pool.upload_validated(
            &dev.gpu,
            &dev.dcomp,
            id,
            0,
            1,
            0,
            stage.dpi_x,
            end,
            end,
            &tex,
            64,
            64,
            1,
            1,
            None,
            None,
            None,
            None,
            1,
            0,
        )
        .unwrap();
        let now = 450_000_000;
        let origin = Instant::now();
        let grow = stage.nodes.get_mut(&target.window).unwrap();
        stage_growing_preview(&dev, grow);
        assert!(
            stage
                .advance_transfer(&dev, &mut pool, origin, now)
                .unwrap()
        );
        assert!(stage.nodes[&id].is_showing_cached_destination());
        let late = pool
            .create_provisional_surface(&dev.gpu, &dev.dcomp, end, &tex, 64, 64)
            .unwrap();
        stage.nodes.get_mut(&id).unwrap().staged_shrink = Some((late, (64, 64)));
        assert!(
            !stage
                .advance_transfer(&dev, &mut pool, origin, now + 70_000_000)
                .unwrap()
        );
        assert!(stage.nodes[&id].is_showing_cached_destination());
        assert!(
            stage
                .advance_transfer(&dev, &mut pool, origin, now + 140_000_000)
                .unwrap()
        );
        assert!(stage.nodes[&id].staged_shrink.is_none());
        assert!(stage.nodes[&id].has_validated_gpu_surface);
        assert!(stage.nodes[&id].validated_ready_at_ns.is_none());
    }

    #[test]
    fn cold_transfer_keeps_the_original_split_until_the_preview_covers_the_growth() {
        let (dev, mut stage, target) = waiting_transfer();
        let origin = Instant::now();
        let id = target.window;
        let late = 450_000_000;
        let mut pool = GpuTexturePool::new(TexturePoolConfig::default());
        assert!(
            !stage
                .advance_transfer(&dev, &mut pool, origin, late)
                .unwrap()
        );
        assert_eq!(stage.transfer_motion.unwrap().progress(late), 0.);
        assert_eq!(stage.nodes[&id].current_pose, target.start);
        stage_growing_preview(&dev, stage.nodes.get_mut(&id).unwrap());
        assert!(
            stage
                .advance_transfer(&dev, &mut pool, origin, late)
                .unwrap()
        );
        assert!(stage.nodes[&id].has_validated_gpu_surface);
        assert!(stage.nodes[&id].validated_ready_at_ns.is_none());
        let motion = stage.transfer_motion.unwrap();
        assert_eq!(motion.progress(late), 0.);
        let mid = motion.progress(late + 70_000_000);
        assert!(mid > 0. && mid < 1.);
        assert_eq!(motion.progress(late + 140_000_000), 1.);
        assert!(
            !stage
                .advance_transfer(&dev, &mut pool, origin, late + 140_000_000)
                .unwrap()
        );
        assert!(stage.transfer_motion.is_none());
    }

    #[test]
    fn interrupted_reshape_matches_gpu_axis_curves_before_and_after_turn() {
        use crate::config::Easing;
        for easing in [Easing::Smooth, Easing::Glide] {
            let mut timeline = MotionTimeline::with_capacity(1);
            timeline.set_motion(crate::config::MotionSection {
                compositor_slides: true,
                window_easing: easing,
                reflow_or_swap_ms: 320,
                ..crate::config::MotionSection::DEFAULT
            });
            let from = Pose::opaque(Rect::new(800, 0, 800, 1000));
            let to = Pose::opaque(Rect::new(0, 500, 1600, 500));
            let target = TrackTarget {
                window: WindowId(1),
                start: from,
                end: to,
                native_scale: true,
            };
            timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[target]);
            let mut timing = timeline.resize_timing().unwrap();
            let mid = timing.start_ns + timing.duration_ns / 2;
            let close = ReshapeMotion::Closing(timing);
            let turn = close.sample(from, to, mid);
            let shrink = timing.with_reshape_axis(true).sample(0.5);
            assert_eq!(
                turn,
                Pose::interpolate(from, reshape_crop(from.rect, to.rect), shrink)
            );
            timing.start_ns = mid;
            let open = ReshapeMotion::Opening { timing, turn };
            assert_eq!(open.sample(from, to, mid), turn);
            let next = open.sample(from, to, mid + timing.duration_ns / 2);
            let grow = timing.with_reshape_axis(false).sample(0.5);
            assert_eq!(
                next.rect.left(),
                Pose::interpolate(turn, to, grow).rect.left()
            );
            assert_eq!(
                next.rect.top(),
                Pose::interpolate(turn, to, shrink).rect.top()
            );
        }
    }

    #[test]
    fn row_and_column_changes_preserve_the_shared_corner_and_never_wrap() {
        let left = Rect::new(119, 32, 1354, 1736);
        let right = Rect::new(1494, 32, 1354, 1736);
        let top = Rect::new(119, 32, 2729, 858);
        let bottom = Rect::new(119, 911, 2729, 857);
        let mut timeline = MotionTimeline::with_capacity(2);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            window_easing: crate::config::Easing::Glide,
            reflow_or_swap_ms: 330,
            ..crate::config::MotionSection::DEFAULT
        });
        for (a, b) in [(left, top), (left, bottom), (right, top), (right, bottom)] {
            for (start, end) in [(a, b), (b, a)] {
                let from = Pose::opaque(start);
                let to = Pose::opaque(end);
                let target = TrackTarget {
                    window: WindowId(1),
                    start: from,
                    end: to,
                    native_scale: true,
                };
                timeline.cancel();
                timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[target]);
                let mut timing = timeline.resize_timing().unwrap();
                let closing = ReshapeMotion::Closing(timing);
                let turn = timing.start_ns + timing.duration_ns * 2 / 3;
                let last = closing.sample(from, to, turn);
                timing.start_ns = turn;
                timing.duration_ns /= 3;
                let opening = ReshapeMotion::Opening { timing, turn: last };
                assert_eq!(last, opening.sample(from, to, turn));
                let mut prev = start;
                for now in (0..=turn + timing.duration_ns + 1_000_000).step_by(1_000_000) {
                    let motion = if now < turn { closing } else { opening };
                    let cur = motion.sample(from, to, now).rect;
                    let edges = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()];
                    for ((x, y), z) in edges(prev).into_iter().zip(edges(cur)).zip(edges(end)) {
                        assert!(
                            y >= x.min(z) && y <= x.max(z),
                            "{start:?} {end:?} {prev:?} {cur:?}"
                        );
                    }
                    prev = cur;
                }
                assert_eq!(prev, end);
            }
        }
    }

    #[test]
    fn sibling_stage_defers_handoff_commit_and_rearms_on_revoke_until_stage_hides() {
        use crate::render::compositor::diagnostics::RejectReason;
        use crate::render::compositor::state::WaitReason;

        let work = Rect::new(0, 0, 2880, 1800);
        let display = DisplayInfo {
            device_name: "DISPLAY1".to_owned(),
            stable_id: "DISPLAY1".to_owned(),
            friendly_name: "Primary".to_owned(),
            is_primary: true,
            monitor_rect: work,
            work_rect: work,
            dpi_x: 168,
            dpi_y: 168,
            scale_percent: 175,
            refresh_hz: Some(120),
            inner_gap_px: 12,
            outer_gap_px: 8,
            usable_rect_from_work_area: work,
            local_workspaces: [5, 6, 7, 8],
        };
        let mut comp = HybridCompositor::new(
            &[display],
            Instant::now(),
            HybridCompositorConfig::default(),
        )
        .expect("compositor");
        let gen_id = 42u64;
        let win_a = WindowId(1);
        let win_b = WindowId(2);
        let plan = HandoffPlan::build(
            TileTransitionShape::Grow {
                cached_dest: true,
                is_divider: false,
            },
            0,
            200_000_000,
            8_333_333,
            Rect::new(0, 0, 1400, 1800),
            Rect::new(0, 0, 2880, 1800),
            false,
            true,
            500_000_000,
        );
        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = gen_id;
            for w in [win_a, win_b] {
                let mut node =
                    WindowNode::new(w, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).expect("node");
                node.plan = Some(plan);
                node.sm.apply(NodeEvent::BeginPrepare {
                    generation: gen_id,
                    now_ns: 0,
                });
                node.sm.apply(NodeEvent::CommitMotion {
                    generation: gen_id,
                    started_ns: 0,
                    deadline_ns: plan.slide_end_ns,
                });
                node.sm.apply(NodeEvent::MotionDeadlineReached {
                    generation: gen_id,
                    now_ns: plan.slide_end_ns,
                    wait_if_unready: Some((plan.hard_deadline_ns, WaitReason::ReversalStability)),
                    handoff_fade_ns: 0,
                });
                stage.nodes.insert(w, node);
            }
            // Tile A validates and passes its presentation grace while sibling B still waits!
            let node_a = stage.nodes.get_mut(&win_a).unwrap();
            node_a.validated_ready_at_ns = Some(210_000_000);
            node_a.validated_reason = Some(HandoffReason::ValidatedFrame);
        }

        // Poll holds at 250ms: tile A becomes Idle (pending reveal) while sibling B stays waiting.
        comp.tick_post_slide_hold(250_000_000);
        assert!(
            comp.take_committed_handoffs().is_empty(),
            "committed handoff must NOT be reported to capture while sibling B holds the stage"
        );
        assert!(comp.stages[0].visible);
        assert!(
            comp.stages[0]
                .pending_reveal_handoffs
                .contains(&(gen_id, win_a))
        );

        // Now capture revokes readiness on tile A BEFORE native reveal!
        comp.on_capture_event(
            CaptureEvent::ReadinessRevoked {
                generation: gen_id,
                window: win_a,
                monitor_id: 0,
                frame_seq: 9,
                reason: RejectReason::DarkBlankFill,
            },
            None,
            260_000_000,
        );
        assert!(
            !comp.stages[0]
                .pending_reveal_handoffs
                .contains(&(gen_id, win_a)),
            "revoked pending-reveal tile must be removed from pending_reveal_handoffs"
        );
        assert!(
            comp.stages[0].nodes[&win_a].sm.is_active(),
            "revoked tile A must re-arm WaitingForNativeFrame so stage cannot hide prematurely"
        );

        // Sibling B finishes at 280ms; stage MUST remain visible because A was re-armed!
        {
            let node_b = comp.stages[0].nodes.get_mut(&win_b).unwrap();
            node_b.validated_ready_at_ns = Some(270_000_000);
            node_b.validated_reason = Some(HandoffReason::ValidatedFrame);
        }
        comp.tick_post_slide_hold(280_000_000);
        assert!(comp.stages[0].visible);
        assert!(comp.take_committed_handoffs().is_empty());

        // Tile A re-validates at 300ms: stage now hides and commits BOTH handoffs together!
        {
            let node_a = comp.stages[0].nodes.get_mut(&win_a).unwrap();
            node_a.validated_ready_at_ns = Some(295_000_000);
            node_a.validated_reason = Some(HandoffReason::ValidatedFrame);
        }
        comp.tick_post_slide_hold(300_000_000);
        assert!(!comp.stages[0].visible);
        let committed = comp.take_committed_handoffs();
        assert!(committed.contains(&(gen_id, win_a, 0)));
        assert!(committed.contains(&(gen_id, win_b, 0)));
    }
}

#[cfg(windows)]
pub use win_scene::{
    HybridCompositor, HybridCompositorConfig, parse_hex_bgra, query_window_title_hash,
};

#[cfg(all(windows, test))]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::displays::DisplayInfo;
    use crate::layout::{Rect, WindowId};

    pub(super) fn test_display(
        id: &str,
        primary: bool,
        work: Rect,
        dpi: u32,
        hz: u32,
    ) -> DisplayInfo {
        DisplayInfo {
            device_name: id.to_owned(),
            stable_id: id.to_owned(),
            friendly_name: "Test Display".to_owned(),
            is_primary: primary,
            monitor_rect: work,
            work_rect: work,
            dpi_x: dpi,
            dpi_y: dpi,
            scale_percent: (dpi * 100) / 96,
            refresh_hz: Some(hz),
            inner_gap_px: 12,
            outer_gap_px: 8,
            usable_rect_from_work_area: work,
            local_workspaces: [1, 2, 3, 4],
        }
    }

    #[test]
    fn hybrid_compositor_initializes_multi_monitor_stages_and_reconfigures_cleanly() {
        let displays = vec![
            test_display(
                "\\\\.\\DISPLAY2",
                false,
                Rect::new(-1022, 10, 1012, 1900),
                120,
                60,
            ),
            test_display(
                "\\\\.\\DISPLAY1",
                true,
                Rect::new(105, 18, 2757, 1764),
                168,
                120,
            ),
        ];
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&displays, origin, HybridCompositorConfig::default())
            .expect("init hybrid compositor on D3D11 + DirectComposition");
        assert!(!comp.is_visible());
        assert!(!comp.has_post_slide_hold());
        assert_eq!(comp.overlay_handles().len(), 2);
        assert_eq!(comp.pool_stats().active_entries, 0);

        comp.set_visible_windows(&[WindowId(1), WindowId(2)]);
        let next_cfg = HybridCompositorConfig {
            rounded_corners: false,
            diagnostics: true,
            ..HybridCompositorConfig::default()
        };
        comp.reconfigure(next_cfg);
        comp.remove_source(WindowId(999), |_| {});
        comp.cancel_and_hide();
        assert!(!comp.is_visible());
        drop(comp);
    }

    #[test]
    fn cross_monitor_capture_event_routes_to_entering_stage_in_both_display_orders() {
        use crate::render::compositor::handoff::TileTransitionShape;

        let enter = TileTransitionShape::MonitorEnter { cached_dest: false };
        let leave = TileTransitionShape::MonitorLeave;

        // Order A: Portrait (mon 0, MonitorLeave) enumerated BEFORE Primary (mon 1, MonitorEnter).
        // Previously find_map picked mon 0 and failed upload_validated with E_FAIL!
        let order_a = [(0, 42, true, leave), (1, 42, true, enter)];
        assert_eq!(
            win_scene::select_capture_target_stage(&order_a, 1, 42),
            Some(1)
        );
        // Even if a stale event arrives for the departing monitor, MonitorLeave is excluded.
        assert_eq!(
            win_scene::select_capture_target_stage(&order_a, 0, 42),
            None
        );

        // Order B: Primary (mon 0, MonitorEnter) enumerated BEFORE Portrait (mon 1, MonitorLeave).
        let order_b = [(0, 42, true, enter), (1, 42, true, leave)];
        assert_eq!(
            win_scene::select_capture_target_stage(&order_b, 0, 42),
            Some(0)
        );
        assert_eq!(
            win_scene::select_capture_target_stage(&order_b, 1, 42),
            None
        );
        // Stale generation never matches.
        assert_eq!(
            win_scene::select_capture_target_stage(&order_b, 0, 41),
            None
        );
    }

    #[test]
    fn cached_chromium_arrival_keeps_its_layout_until_native_reveal() {
        use crate::render::compositor::handoff::TileTransitionShape::MonitorEnter;
        use crate::render::compositor::scheduler::LocalTransferPath;
        use crate::render::compositor::validation::ClientEngineHint::*;
        use crate::render::compositor::window_node::AuthoritativeContent::{
            CachedDestination, SourceSnapshot, ValidatedDestination,
        };
        use crate::timeline::TransitionKind::MonitorTransfer;

        let keep_arrival_preview = |path, engine, content| {
            win_scene::keep_arrival_preview(
                MonitorTransfer,
                path,
                MonitorEnter { cached_dest: true },
                engine,
                content,
            )
        };

        let area = Rect::new(0, 0, 2880, 1800);
        let portrait = Rect::new(-1012, 20, 992, 1880);
        let full = Rect::new(119, 32, 2729, 1736);
        let enter = LocalTransferPath::between(area, portrait, full);
        let leave = LocalTransferPath::between(area, full, portrait);
        assert!(keep_arrival_preview(
            enter,
            ChromiumElectron,
            CachedDestination
        ));
        // The outgoing image and a cold arrival still need their usual updates.
        assert!(!keep_arrival_preview(
            leave,
            ChromiumElectron,
            CachedDestination
        ));
        assert!(!keep_arrival_preview(
            enter,
            ChromiumElectron,
            SourceSnapshot
        ));
        assert!(!keep_arrival_preview(
            enter,
            ChromiumElectron,
            ValidatedDestination
        ));
        assert!(!keep_arrival_preview(enter, NativeFast, CachedDestination));
        assert!(!keep_arrival_preview(
            None,
            ChromiumElectron,
            CachedDestination
        ));
    }

    #[test]
    fn cached_chromium_arrival_protects_workspace_split_and_return() {
        use crate::render::compositor::handoff::TileTransitionShape::{Grow, Shrink};
        use crate::render::compositor::validation::ClientEngineHint::{
            ChromiumElectron, NativeFast,
        };
        use crate::render::compositor::window_node::AuthoritativeContent::{
            CachedDestination, LiveWindow, SourceSnapshot,
        };
        use crate::timeline::TransitionKind::{MoveAndFollow, ReflowOrSwap};

        let keep = |kind, shape, content| {
            win_scene::keep_arrival_preview(kind, None, shape, ChromiumElectron, content)
        };
        let grow = Grow {
            cached_dest: true,
            is_divider: false,
        };
        let divider = Grow {
            cached_dest: true,
            is_divider: true,
        };
        for shape in [grow, Shrink] {
            assert!(keep(MoveAndFollow, shape, CachedDestination));
            assert!(!keep(MoveAndFollow, shape, SourceSnapshot));
            assert!(!keep(ReflowOrSwap, shape, CachedDestination));
        }
        assert!(!keep(MoveAndFollow, Shrink, LiveWindow));
        assert!(!keep(MoveAndFollow, divider, CachedDestination));
        assert!(!win_scene::keep_arrival_preview(
            MoveAndFollow,
            None,
            grow,
            NativeFast,
            CachedDestination
        ));
    }

    #[test]
    fn reversal_growth_guard_does_not_depend_on_destination_cache_hit() {
        use crate::render::compositor::handoff::TileTransitionShape;

        assert!(win_scene::should_guard_reversed_growth(
            true,
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            }
        ));
        assert!(win_scene::should_guard_reversed_growth(
            true,
            TileTransitionShape::MonitorEnter { cached_dest: false }
        ));
        assert!(win_scene::should_guard_reversed_growth(
            true,
            TileTransitionShape::Reshape { cached_dest: false }
        ));
        // Divider nudges and non-growing shapes are unaffected.
        assert!(!win_scene::should_guard_reversed_growth(
            true,
            TileTransitionShape::Grow {
                cached_dest: true,
                is_divider: true,
            }
        ));
        assert!(!win_scene::should_guard_reversed_growth(
            true,
            TileTransitionShape::Shrink
        ));
        assert!(!win_scene::should_guard_reversed_growth(
            false,
            TileTransitionShape::MonitorEnter { cached_dest: true }
        ));
    }
}

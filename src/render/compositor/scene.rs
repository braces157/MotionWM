//! Persistent multi-monitor Hybrid GPU Compositor Scene Graph.
//!
//! Owns one shared `D3d11Context`, one shared `IDCompositionDesktopDevice`,
//! persistent per-monitor `MonitorStage`s (reusing `IDCompositionTarget`,
//! stationary Explorer wallpaper visuals, and `WindowNode`s across commands),
//! and the unified `GpuTexturePool`.
//!
//! Shared geometry commits atomically across displays. A retained exit may
//! start separately while surviving windows prepare their new surfaces.

#[cfg(windows)]
mod win_scene {
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::rc::Rc;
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
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE, GetAwarenessFromDpiAwarenessContext,
        GetDpiForWindow, GetWindowDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetShellWindow, GetWindowLongW, GetWindowRect,
        GetWindowTextW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
        WS_EX_TOPMOST,
    };
    use windows::core::{HRESULT, IUnknown, Interface, PCSTR, Result, w};

    use crate::displays::DisplayInfo;
    use crate::lab::{DisposableSurface, WATCHDOG_OVERDUE_GRACE_MS};
    use crate::layout::{Rect, WindowId};
    use crate::render::compositor::capture::{
        CaptureEvent, CaptureTarget, PairCapture, ValidatedGpuFrame,
    };
    use crate::render::compositor::diagnostics::{DiagnosticsRecorder, DiagnosticsSummary};
    use crate::render::compositor::handoff::{
        HandoffPlan, NativeAlignment, TileTransitionShape, check_native_alignment,
    };
    use crate::render::compositor::scheduler::{
        LocalTransferPath, monitor_frame_period_ns, win_sched, window_corner_radius_px,
    };
    use crate::render::compositor::state::{
        HandoffReason, NodeAction, NodeEvent, RecoveryReason, WindowCompositorState,
    };
    use crate::render::compositor::texture_pool::{
        CacheMissReason, DEFAULT_POOL_TTL, DESTINATION_CACHE_MAX_AGE, GpuTexturePool,
        SnapshotScale, TexturePoolConfig, TexturePoolStats, WARM_CACHE_REFRESH_AGE,
    };
    use crate::render::compositor::validation::{ClientEngineHint, TransitionCategory};
    use crate::render::compositor::window_node::{
        AuthoritativeContent, LiveThumbVisual, SharedThumbHandle, StillSource, WindowNode,
        compute_source_content_scale, plan_atomic_destination_replacement, shrink_landing,
    };
    use crate::render::d3d11::D3d11Context;
    use crate::timeline::{
        EvaluatedTrack, FrameStatus, MotionTimeline, Pose, TrackTarget, TransitionKind,
        compute_desktop_background_crop, intersect_rect,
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

    pub const MAX_TRANSACTION_WAIT_NS: u64 = 220 * 1_000_000;
    // T3 can submit a blank reset after 300 ms and its first painted frame
    // around 500 ms. This is a ceiling, never a minimum dwell.
    const ELECTRON_CLOSE_WAIT_NS: u64 = 720_000_000;
    const EXIT_DURATION_NS: u64 = 180_000_000;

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

    /// Returns `true` when any resized target reverses a window's width or height
    /// direction relative to the previous recent resize transition (e.g. rapid same-monitor
    /// `Split -> Full -> Split` or `Columns -> Rows -> Columns`).
    pub(crate) fn detect_same_monitor_reversal(
        prev_resizes: &[(WindowId, Rect, Rect)],
        targets: &[TrackTarget],
    ) -> bool {
        targets.iter().any(|t| {
            let cur_dw = t.end.rect.width - t.start.rect.width;
            let cur_dh = t.end.rect.height - t.start.rect.height;
            prev_resizes.iter().any(|&(win, prev_start, prev_end)| {
                if win != t.window {
                    return false;
                }
                let prev_dw = prev_end.width - prev_start.width;
                let prev_dh = prev_end.height - prev_start.height;
                (prev_dw > 2 && cur_dw < -2)
                    || (prev_dw < -2 && cur_dw > 2)
                    || (prev_dh > 2 && cur_dh < -2)
                    || (prev_dh < -2 && cur_dh > 2)
            })
        })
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
        if !cfg!(target_arch = "x86_64") || version.dwBuildNumber < 22000 {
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
    const SOURCE_MAX_AGE: Duration = Duration::from_secs(2);
    // A closing window's validated still is only useful for the reflow command
    // that follows its removal. Keep the pending slot small and short-lived.
    pub(crate) const PENDING_EXIT_MAX: usize = 4;
    pub(crate) const PENDING_EXIT_TTL: Duration = Duration::from_millis(500);
    const PENDING_EXIT_SIZE_TOLERANCE_PX: i32 = 2;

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

    /// Validated still retained from a closing window until the close reflow
    /// can attach it to an ephemeral dead-HWND PopOut node.
    struct PendingExit {
        window: WindowId,
        monitor_id: u32,
        scale: SnapshotScale,
        tile_rect: Rect,
        start_pose: Option<Pose>,
        source_content_size: (i32, i32),
        source: StillSource,
        captured_at: Instant,
    }

    impl PendingExit {
        fn matches(
            &self,
            target: &TrackTarget,
            monitor_id: u32,
            scale: SnapshotScale,
            now: Instant,
        ) -> bool {
            self.window == target.window
                && self.monitor_id == monitor_id
                && self.scale == scale
                && self.tile_rect == target.start.rect
                && pending_exit_size_matches(self.source_content_size, target.start.rect)
                && now.saturating_duration_since(self.captured_at) < PENDING_EXIT_TTL
        }
    }

    fn pending_exit_size_matches(size: (i32, i32), rect: Rect) -> bool {
        size.0 > 0
            && size.1 > 0
            && rect.width > 0
            && rect.height > 0
            && (size.0 - rect.width).abs() <= PENDING_EXIT_SIZE_TOLERANCE_PX
            && (size.1 - rect.height).abs() <= PENDING_EXIT_SIZE_TOLERANCE_PX
    }

    fn is_popout_target(target: &TrackTarget) -> bool {
        target.start.alpha > target.end.alpha && target.end.alpha == 0
    }

    fn is_dead_popout_node(node: &WindowNode) -> bool {
        node.shape == TileTransitionShape::PopOut && node.hwnd == 0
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

    fn source_surface_dpi(hwnd: HWND, stage_dpi: u32, same_monitor: bool) -> u32 {
        let reported = unsafe { GetDpiForWindow(hwnd) };
        if same_monitor
            && reported != stage_dpi
            && matches!(
                unsafe { GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)) },
                DPI_AWARENESS_UNAWARE | DPI_AWARENESS_SYSTEM_AWARE
            )
        {
            stage_dpi
        } else {
            reported
        }
    }

    #[test]
    fn virtualized_window_uses_physical_display_pixels_for_local_resize() {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_UNAWARE, SetThreadDpiAwarenessContext,
        };
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE) };
        let source = DisposableSurface::create(Rect::new(0, 0, 350, 216), true);
        unsafe { SetThreadDpiAwarenessContext(previous) };
        let source = source.unwrap();
        let hwnd = HWND(source.raw_handle() as *mut _);
        assert_eq!(unsafe { GetDpiForWindow(hwnd) }, 96);
        assert_eq!(source_surface_dpi(hwnd, 120, true), 120);
        assert_eq!(source_surface_dpi(hwnd, 168, false), 96);
    }

    fn needs_painted_growth(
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

    // A quick return may put the retained split on the opposite side. Moving
    // an unchanged client on one display does not require another paint.
    fn restore_resizes_client(source: Rect, end: Rect, same_display_scale: bool) -> bool {
        source != end
            && (!same_display_scale || source.width != end.width || source.height != end.height)
    }

    #[test]
    fn retained_split_can_change_sides_without_repainting() {
        let left = Rect::new(119, 32, 1354, 1736);
        let right = Rect::new(1494, 32, 1354, 1736);
        assert!(!restore_resizes_client(left, right, true));
        assert!(restore_resizes_client(left, right, false));
        assert!(restore_resizes_client(
            left,
            Rect::new(119, 32, 2729, 1736),
            true
        ));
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

    fn attach_cloaked_live_thumbnail(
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

    fn compute_base_extra_ns(
        is_reversed_growth: bool,
        dpi_changed: bool,
        is_monitor_transfer: bool,
        extreme_growth: bool,
        needs_reflow_guard: bool,
    ) -> u64 {
        if is_reversed_growth {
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
        }
    }

    type StagedSurface = (Rc<IDCompositionSurface>, (i32, i32));

    #[derive(Copy, Clone, Debug)]
    struct DeferredNodeLaunch {
        effective_shape: TileTransitionShape,
        category: TransitionCategory,
        adaptive_extra: u64,
        is_reversed_growth: bool,
        large_shrink: bool,
    }

    fn covers_destination(tex_size: (i32, i32), end: Rect) -> bool {
        tex_size.0 >= end.width && tex_size.1 >= end.height
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LaunchMode {
        Normal,
        PaintedGrowth,
        CoveredReflow,
        CloseReflow,
        LocalReshape,
    }

    struct PendingLaunch {
        generation: u64,
        deadline_ns: u64,
        mode: LaunchMode,
        waiting_windows: Vec<(u32, WindowId)>,
        required_wait_keys: Vec<(u32, WindowId)>,
        staged_surfaces: HashMap<(u32, WindowId), StagedSurface>,
        deferred_plans: HashMap<(u32, WindowId), DeferredNodeLaunch>,
        is_monitor_transfer: bool,
        recent_reversal: bool,
    }

    /// Persistent DirectComposition visual stage owned for a single physical monitor.
    struct MonitorStage {
        monitor_id: u32,
        device_name: String,
        area: Rect,
        scale: SnapshotScale,
        refresh_hz: Option<u32>,
        surface: DisposableSurface,
        _target: IDCompositionTarget,
        _root_visual: IDCompositionVisual2,
        _wallpaper: Option<(IDCompositionVisual2, SharedThumbHandle)>,
        tiles_layer: IDCompositionVisual2,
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
        fn build_all(displays: &[DisplayInfo], dev: &SharedCompositorDevice) -> Result<Vec<Self>> {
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

        fn has_active_nodes(&self) -> bool {
            self.nodes.values().any(|n| n.sm.is_active())
        }

        fn has_post_slide_hold(&self) -> bool {
            self.nodes.values().any(|n| n.sm.is_holding_post_slide())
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

    /// Persistent multi-monitor Hybrid GPU Compositor.
    pub struct HybridCompositor {
        dev: SharedCompositorDevice,
        stages: Vec<MonitorStage>,
        pool: GpuTexturePool,
        diag: DiagnosticsRecorder,
        config: HybridCompositorConfig,
        origin: Instant,
        frame_buf: Vec<EvaluatedTrack>,
        last_transfer_at: Option<Instant>,
        last_transition_was_rapid_transfer: bool,
        last_resize_at: Option<Instant>,
        last_resize_windows: Vec<(WindowId, Rect, Rect)>,
        last_transition_was_rapid_reversal: bool,
        last_transition_was_divider: bool,
        last_transition_kind: TransitionKind,
        pending_launch: Option<PendingLaunch>,
        pending_exits: Vec<PendingExit>,
        /// Windows resized while hidden or cloaked mid-repaint that must pass WGC
        /// validation on their next workspace reveal instead of using raw DirectLive.
        pending_hidden_paint: HashSet<WindowId>,
        /// Per-(window, width, height, scale) warm-attempt throttle so moving a window to a
        /// brand-new dimension (e.g. split -> full) is never locked out by an earlier size!
        last_warm_attempt: HashMap<(WindowId, i32, i32, SnapshotScale), Instant>,
        warm_after_shrink_ns: Option<u64>,
        warm_after_content_change_ns: Option<u64>,
        last_idle_trim: Instant,
        idle_gpu_trim_due: Option<Instant>,
        retired_handoffs: Vec<(u64, WindowId, u32)>,
    }

    impl HybridCompositor {
        pub fn new(
            displays: &[DisplayInfo],
            origin: Instant,
            config: HybridCompositorConfig,
        ) -> Result<Self> {
            let dev = SharedCompositorDevice::new()?;
            let stages = MonitorStage::build_all(displays, &dev)?;
            let _ = unsafe { dev.dcomp.Commit() };

            let mut pool = GpuTexturePool::new(config.pool);
            pool.set_cache_enabled(config.gpu_surface_cache);
            Ok(Self {
                dev,
                stages,
                pool,
                diag: DiagnosticsRecorder::new(config.diagnostics),
                config,
                origin,
                frame_buf: Vec::with_capacity(32),
                last_transfer_at: None,
                last_transition_was_rapid_transfer: false,
                last_resize_at: None,
                last_resize_windows: Vec::new(),
                last_transition_was_rapid_reversal: false,
                last_transition_was_divider: false,
                last_transition_kind: TransitionKind::ReflowOrSwap,
                pending_launch: None,
                pending_exits: Vec::with_capacity(PENDING_EXIT_MAX),
                pending_hidden_paint: HashSet::with_capacity(8),
                last_warm_attempt: HashMap::with_capacity(16),
                warm_after_shrink_ns: None,
                warm_after_content_change_ns: None,
                last_idle_trim: Instant::now(),
                idle_gpu_trim_due: Some(Instant::now() + Duration::from_secs(8)),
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
            let levels = crate::render::compositor::color::hdr_white_levels();
            for stage in &mut self.stages {
                let next_hdr = levels.get(&stage.device_name).copied();
                if stage.scale.hdr_white_level != next_hdr {
                    stage.scale.hdr_white_level = next_hdr;
                    self.last_warm_attempt.clear();
                }
                stage.departure = None;
            }
            self.pending_exits.clear();
            let rounded_changed = self.config.rounded_corners != config.rounded_corners;
            self.pool.set_cache_enabled(config.gpu_surface_cache);
            if !config.gpu_surface_cache {
                self.warm_after_content_change_ns = None;
            } else {
                self.pool.reconfigure(config.pool);
            }
            self.diag.set_enabled(config.diagnostics);
            self.config = config;
            if rounded_changed {
                for stage in &mut self.stages {
                    let r = window_corner_radius_px(stage.scale.dpi_x, config.rounded_corners);
                    for node in stage.nodes.values() {
                        let _ = node.set_corner_radius(r);
                    }
                }
            }
        }

        pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
            self.pool.set_visible_windows(visible);
        }

        pub fn mark_pending_hidden_paint(&mut self, windows: &[WindowId]) {
            for &window in windows {
                self.pending_hidden_paint.insert(window);
            }
        }

        /// Marks any window being cloaked while still waiting on an unvalidated
        /// repaint so its next workspace switch protects and validates it.
        pub fn on_windows_hidden(&mut self, windows: &[WindowId]) {
            for &window in windows {
                let unvalidated = self.stages.iter().any(|stage| {
                    stage.nodes.get(&window).is_some_and(|node| {
                        node.sm.is_active()
                            && (node.shape.exposes_new_pixels()
                                || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                            && node.validated_reason.is_none()
                    })
                });
                if unvalidated {
                    self.pending_hidden_paint.insert(window);
                }
            }
        }

        pub fn invalidate_user_content(&mut self, window: WindowId) {
            self.pool.invalidate_user_content(window);
            if self.config.gpu_surface_cache {
                let now_ns = self.origin.elapsed().as_nanos() as u64;
                self.warm_after_content_change_ns = Some(now_ns.saturating_add(800_000_000));
            }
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
            let now = Instant::now();
            if !self.is_visible() {
                if now.saturating_duration_since(self.last_idle_trim) >= Duration::from_secs(5) {
                    self.last_idle_trim = now;
                    if self.pool.trim_idle() > 0 {
                        let _ = unsafe { self.dev.dcomp.Commit() };
                        self.dev.gpu.flush();
                    }
                }
                if self.idle_gpu_trim_due.is_some_and(|at| now >= at) {
                    self.idle_gpu_trim_due = None;
                    self.pool.trim_idle();
                    let _ = unsafe { self.dev.dcomp.Commit() };
                    self.dev.gpu.trim_gpu_memory();
                }
            }
            for stage in &mut self.stages {
                if stage
                    .departure
                    .as_ref()
                    .is_some_and(|d| d.captured_at.elapsed() >= SOURCE_MAX_AGE)
                {
                    stage.departure = None;
                }
            }
            self.pending_exits
                .retain(|exit| now.saturating_duration_since(exit.captured_at) < PENDING_EXIT_TTL);
        }

        fn purge_expired_pending_exits(&mut self, now: Instant) {
            self.pending_exits
                .retain(|exit| now.saturating_duration_since(exit.captured_at) < PENDING_EXIT_TTL);
        }

        /// A resting window can have an idle capture without ever having had
        /// a scene node. Use its last visible placement, even after HWND destruction.
        pub(crate) fn stage_exit_source(
            &mut self,
            tile: &crate::layout::TilePlacement,
            handle: crate::model::HandleFingerprint,
        ) -> bool {
            let now = Instant::now();
            self.purge_expired_pending_exits(now);
            let Some(stage) = self.stages.get_mut(tile.monitor) else {
                return false;
            };
            let window = tile.window;
            let rect = tile.rect;
            if rect.is_empty() || !stage.area.overlaps(rect) {
                return false;
            }

            let interrupted_pose = stage.nodes.get(&window).and_then(|node| {
                (node.sm.is_active()
                    && node.hwnd == handle.hwnd
                    && node.pid == handle.pid
                    && !node.current_pose.rect.is_empty()
                    && node.current_pose.alpha > 0)
                    .then_some(node.current_pose)
            });
            let pooled = if self.config.gpu_surface_cache {
                self.pool
                    .lookup_detailed(
                        window,
                        rect.width,
                        rect.height,
                        stage.scale,
                        DESTINATION_CACHE_MAX_AGE,
                        query_window_title_hash(handle.hwnd),
                    )
                    .ok()
                    .and_then(|(meta, surface)| {
                        let size = (meta.content_width as i32, meta.content_height as i32);
                        (meta.hwnd == handle.hwnd
                            && meta.pid == handle.pid
                            && meta.monitor_id == stage.monitor_id
                            && pending_exit_size_matches(size, rect))
                        .then_some((StillSource::GpuSurface(surface), size))
                    })
            } else {
                None
            };
            let candidate = pooled.or_else(|| {
                stage.nodes.get_mut(&window).and_then(|node| {
                    if node.hwnd != handle.hwnd
                        || node.pid != handle.pid
                        || node.end_pose.rect != rect
                        || !node.has_validated_source_backing()
                    {
                        return None;
                    }
                    let (source, size, dpi, _) = node.take_source_backing_for_exit()?;
                    (dpi == stage.scale.dpi_x && pending_exit_size_matches(size, rect))
                        .then_some((source, size))
                })
            });
            let Some((source, source_content_size)) = candidate else {
                return false;
            };
            if self.pending_exits.len() >= PENDING_EXIT_MAX {
                self.pending_exits.remove(0);
            }
            self.pending_exits.push(PendingExit {
                window,
                monitor_id: stage.monitor_id,
                scale: stage.scale,
                tile_rect: rect,
                start_pose: interrupted_pose,
                source_content_size,
                source,
                captured_at: now,
            });
            true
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

        /// True if any visible stage has an active node (compositing or waiting)
        /// with a pending repaint validation plan.
        pub fn has_active_validation_plans(&self) -> bool {
            self.stages.iter().any(|stage| {
                stage.visible
                    && stage.nodes.values().any(|node| {
                        node.sm.is_active() && node.plan.is_some_and(|p| p.wait_reason.is_some())
                    })
            })
        }

        pub fn has_pending_launch(&self) -> bool {
            self.pending_launch.is_some()
        }

        /// Samples the DirectComposition compositor clock so interruptions start
        /// from the exact currently presented frame pose on every monitor.
        pub fn sync_composed(
            &mut self,
            area: Option<Rect>,
            timeline: &mut MotionTimeline,
            now_ns: u64,
        ) {
            if timeline.is_deferred() {
                return;
            }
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
                        if !node.sm.is_active() {
                            continue;
                        }
                        node.last_composed_ns = Some(last_ns);
                        let p = timeline.track_progress(win);
                        if let Some(path) = node.local_path {
                            node.current_pose = Pose::new(path.sample(p), node.current_pose.alpha);
                        } else if let Some(pose) = timeline.track_pose(win) {
                            node.current_pose = pose;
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
                        if unsafe { stage.tiles_layer.AddVisual(&node.group, false, None) }.is_ok()
                        {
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
                                && covers_destination(
                                    node.effective_source_span(),
                                    start_pose.rect,
                                )));
                    let source_frame = if retain_source {
                        node.source_frame
                    } else {
                        source_frame
                    };

                    // Check GPU texture pool for a fresh, non-stale cached destination texture
                    // AND capture the exact lookup result for diagnostics.
                    let needs_hidden_paint = stage.is_workspace_slide
                        && self.pending_hidden_paint.contains(&target.window);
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
                    let live_move =
                        local_reflow && initial_shape == TileTransitionShape::ConstantSize;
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
                                dest_tex_size =
                                    (meta.content_width as i32, meta.content_height as i32);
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

                    let src_ar =
                        source_frame.width.max(1) as f32 / source_frame.height.max(1) as f32;
                    let end_ar =
                        end_pose.rect.width.max(1) as f32 / end_pose.rect.height.max(1) as f32;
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
                            let cand_ar = meta.content_width.max(1) as f32
                                / meta.content_height.max(1) as f32;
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
                            if title_ok
                                && same_target_dpi
                                && covers_more
                                && cand_diff * 1.25 < src_diff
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

        fn commit_workspace_slide_animations(&mut self, timeline: &mut MotionTimeline, area: Rect) {
            // Each monitor owns a timeline. Starting a slide on one display
            // must not restart a slide on another display at a different Hz.
            let Some(stage) = self.stages.iter_mut().find(|s| {
                s.area == area
                    && s.is_workspace_slide
                    && s.active_generation == timeline.generation()
                    && s.has_active_nodes()
            }) else {
                return;
            };
            let Some(timing) = timeline.compositor_timing(stage.refresh_hz) else {
                stage.static_fallback = true;
                return;
            };
            let Ok(begin_qpc) =
                win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, timing.start_ns)
            else {
                stage.static_fallback = true;
                return;
            };
            let deadline_ns = timing.start_ns.saturating_add(timing.duration_ns);
            for node in stage.nodes.values_mut().filter(|node| node.sm.is_active()) {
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
            if unsafe { self.dev.dcomp.Commit() }.is_ok() {
                timeline.commit_slide_timing(timing);
            } else {
                stage.static_fallback = true;
            }
        }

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

            let mut waiting_windows = Vec::new();
            let local_reflow = self.last_transition_kind == TransitionKind::ReflowOrSwap;
            let mut mode = LaunchMode::Normal;
            let mut slow_browser_growth = false;
            let mut staged_surfaces = HashMap::new();
            if self.config.gpu_surface_cache
                && (timeline.is_fresh_start() || local_reflow)
                && !self.last_transition_was_divider
                && timeline.resize_timing().is_some()
            {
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
                        if matches!(
                            node.shape,
                            TileTransitionShape::Grow {
                                cached_dest: false,
                                is_divider: false,
                            } | TileTransitionShape::Reshape { cached_dest: false }
                                | TileTransitionShape::MonitorEnter { cached_dest: false }
                        ) && !waiting_windows.contains(&key)
                        {
                            if needs_painted_growth(self.last_transition_kind, timeline, node) {
                                mode = LaunchMode::PaintedGrowth;
                            } else if local_reflow
                                && node.local_path.is_none()
                                && node.was_uncloaked
                            {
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
                                        let size =
                                            (meta.content_width as i32, meta.content_height as i32);
                                        if covers_destination(size, end) {
                                            staged_surfaces.insert(key, (surface, size));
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
                                        && node.authoritative
                                            == AuthoritativeContent::SourceSnapshot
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
                            waiting_windows.push(key);
                        }
                    }
                }
            }

            if !waiting_windows.is_empty() || mode == LaunchMode::LocalReshape {
                let has_attached_popout = self.stages.iter().any(|s| {
                    s.visible
                        && !s.is_workspace_slide
                        && s.nodes
                            .values()
                            .any(|n| n.sm.is_active() && is_dead_popout_node(n))
                });
                if mode == LaunchMode::CoveredReflow
                    && timeline.is_fresh_start()
                    && (has_attached_popout || slow_browser_growth)
                    && timeline.slide_targets().any(|t| is_popout_target(&t))
                {
                    mode = LaunchMode::CloseReflow;
                }
                let base_timing = timeline.resize_timing().expect("checked resize_timing");
                let cold_close = mode == LaunchMode::CloseReflow && slow_browser_growth;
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
                let mut deferred_plans = HashMap::new();
                let mut capture_targets = Vec::new();
                let mut exit_started = false;

                for stage in &mut self.stages {
                    if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
                        continue;
                    }
                    let frame_period_ns = monitor_frame_period_ns(stage.refresh_hz);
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
                            let scheduled =
                                win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, now_ns)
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
                        let is_reversed_growth =
                            should_guard_reversed_growth(recent_reversal, node.shape);
                        let dpi_changed =
                            node.source_dpi != 0 && node.source_dpi != stage.scale.dpi_x;
                        let extreme_growth = node.end_pose.rect.width
                            > node.source_frame.width.saturating_mul(2)
                            || node.end_pose.rect.height
                                > node.source_frame.height.saturating_mul(2);
                        let was_uncloaked_resize = !node.was_uncloaked
                            && restore_resizes_client(
                                node.source_frame,
                                node.end_pose.rect,
                                node.local_path.is_none() && node.source_dpi == stage.scale.dpi_x,
                            );
                        let large_shrink = is_large_chromium_shrink(node);
                        let needs_reflow_guard = was_uncloaked_resize || large_shrink;
                        let base_extra = compute_base_extra_ns(
                            is_reversed_growth,
                            dpi_changed,
                            is_monitor_transfer,
                            extreme_growth,
                            needs_reflow_guard,
                        );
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
                            stage.scale.dpi_x,
                            (node.source_frame.width, node.source_frame.height),
                            (node.end_pose.rect.width, node.end_pose.rect.height),
                        );

                        deferred_plans.insert(
                            (stage.monitor_id, node.window),
                            DeferredNodeLaunch {
                                effective_shape,
                                category,
                                adaptive_extra,
                                is_reversed_growth,
                                large_shrink,
                            },
                        );

                        let probe_plan = HandoffPlan::build(
                            effective_shape,
                            probe_start_ns,
                            tile_timing.duration_ns,
                            frame_period_ns,
                            node.source_frame,
                            node.end_pose.rect,
                            is_monitor_transfer,
                            is_reversed_growth,
                            adaptive_extra,
                        );
                        let target_deadline_ns = probe_plan.hard_deadline_ns.max(
                            probe_start_ns
                                .saturating_add(tile_timing.duration_ns)
                                .saturating_add(adaptive_extra),
                        );
                        if mode != LaunchMode::Normal {
                            node.plan = Some(HandoffPlan {
                                slide_end_ns: deadline_ns,
                                hard_deadline_ns: deadline_ns,
                                ..probe_plan
                            });
                        }
                        stage_max_hard_deadline_ns =
                            stage_max_hard_deadline_ns.max(target_deadline_ns);

                        let needs_probe = probe_plan.wait_reason.is_some()
                            || (self.config.gpu_surface_cache
                                && matches!(node.shape, TileTransitionShape::Shrink));
                        if needs_probe
                            && !hidden_windows.contains(&node.window)
                            && let Some(&hwnd) = hwnd_by_window.get(&node.window)
                        {
                            capture_targets.push(CaptureTarget {
                                generation: stage.active_generation,
                                content_epoch: self.pool.content_epoch(node.window),
                                window: node.window,
                                hwnd,
                                pid: node.pid,
                                old_width: node.source_frame.width,
                                old_height: node.source_frame.height,
                                target_width: node.end_pose.rect.width,
                                target_height: node.end_pose.rect.height,
                                not_before_ns: 0,
                                is_reversed_growth: probe_plan.is_reversed_growth,
                                previous_content_hash: node.last_content_hash,
                                deadline_ns: target_deadline_ns,
                                monitor_deadline_ns: 0,
                                adaptive_protection: self.config.adaptive_repaint_protection,
                                was_uncloaked_resize,
                                source_dpi: node.source_dpi,
                                target_dpi: stage.scale.dpi_x,
                                monitor_id: stage.monitor_id,
                                hdr_white_level: stage.scale.hdr_white_level,
                                cache_only: false,
                                pair: PairCapture::None,
                                category,
                                engine_hint: node.engine_hint,
                            });
                        }
                    }

                    let stage_monitor_deadline =
                        stage_max_hard_deadline_ns.saturating_add(200_000_000);
                    for target in &mut capture_targets[stage_targets_start..] {
                        target.monitor_deadline_ns = stage_monitor_deadline;
                    }
                }

                if exit_started && unsafe { self.dev.dcomp.Commit() }.is_err() {
                    self.diag.record_device_error();
                    timeline.cancel();
                    self.cancel_and_hide();
                    return Vec::new();
                }
                timeline.defer_launch(cold_close.then_some(deadline_ns));
                let required_wait_keys = waiting_windows.clone();
                waiting_windows.retain(|key| !staged_surfaces.contains_key(key));
                let ready = mode == LaunchMode::LocalReshape && waiting_windows.is_empty();
                self.pending_launch = Some(PendingLaunch {
                    generation: timeline.generation(),
                    deadline_ns,
                    mode,
                    waiting_windows,
                    required_wait_keys,
                    staged_surfaces,
                    deferred_plans,
                    is_monitor_transfer,
                    recent_reversal,
                });
                if ready {
                    self.try_launch_pending(timeline, now_ns);
                }
                return capture_targets;
            }

            // Overlay setup and DWM synchronization can take a substantial
            // part of a short swap. Start its clock when the visual is ready.
            if local_reflow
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

            let mut capture_targets = Vec::new();
            let mut commit_ok = true;

            for stage in &mut self.stages {
                if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
                    continue;
                }
                let frame_period_ns = monitor_frame_period_ns(stage.refresh_hz);
                let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
                let stage_targets_start = capture_targets.len();
                let mut stage_max_hard_deadline_ns = 0u64;

                for node in stage.nodes.values_mut() {
                    if !node.sm.is_active() {
                        continue;
                    }
                    self.diag
                        .mark_native_placed(stage.active_generation, node.window, now_ns);

                    // If this node was cloaked before placement (e.g. MoveAndFollow returning to an
                    // occupied workspace like `move_ws7_split`!), attach its live thumbnail now that
                    // the window has been uncloaked, and validate its repaint!
                    attach_cloaked_live_thumbnail(&self.dev, dest_hwnd, node);

                    let mut tile_timing = timeline
                        .track_resize_timing(node.window)
                        .unwrap_or(base_timing);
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

                    let is_reversed_growth =
                        should_guard_reversed_growth(recent_reversal, node.shape);

                    let dpi_changed = node.source_dpi != 0 && node.source_dpi != stage.scale.dpi_x;
                    let extreme_growth = node.end_pose.rect.width
                        > node.source_frame.width.saturating_mul(2)
                        || node.end_pose.rect.height > node.source_frame.height.saturating_mul(2);
                    // Guard reflow unless a live thumbnail can follow the app directly.
                    let was_uncloaked_resize = !node.was_uncloaked
                        && restore_resizes_client(
                            node.source_frame,
                            node.end_pose.rect,
                            node.local_path.is_none() && node.source_dpi == stage.scale.dpi_x,
                        );
                    let large_shrink = is_large_chromium_shrink(node);
                    let live_shrink = schedule_large_shrink_if_eligible(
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
                    );
                    // A live view already follows the native surface. Waiting for a
                    // separate readback cannot improve it. Warm the cache at rest.
                    let needs_reflow_guard = (was_uncloaked_resize || large_shrink) && !live_shrink;
                    let base_extra = compute_base_extra_ns(
                        is_reversed_growth,
                        dpi_changed,
                        is_monitor_transfer,
                        extreme_growth,
                        needs_reflow_guard,
                    );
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
                        stage.scale.dpi_x,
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
                    stage_max_hard_deadline_ns =
                        stage_max_hard_deadline_ns.max(plan.hard_deadline_ns);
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
                        && !hidden_windows.contains(&node.window)
                        && let Some(&hwnd) = hwnd_by_window.get(&node.window)
                    {
                        capture_targets.push(CaptureTarget {
                            generation: stage.active_generation,
                            content_epoch: self.pool.content_epoch(node.window),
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
                            target_dpi: stage.scale.dpi_x,
                            monitor_id: stage.monitor_id,
                            hdr_white_level: stage.scale.hdr_white_level,
                            cache_only: false,
                            pair: PairCapture::None,
                            category,
                            engine_hint: node.engine_hint,
                        });
                    }
                }
                let stage_monitor_deadline = stage_max_hard_deadline_ns.saturating_add(200_000_000);
                for target in &mut capture_targets[stage_targets_start..] {
                    target.monitor_deadline_ns = stage_monitor_deadline;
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

        /// Enrolls incoming workspace-slide tiles whose size changed while hidden
        /// (or that were marked pending-paint) into WGC validation and post-slide
        /// hold without disturbing the already-committed workspace GPU slide.
        pub fn after_placement_workspace(
            &mut self,
            workspace_area: Rect,
            timeline: &MotionTimeline,
            hwnd_by_window: &HashMap<WindowId, isize>,
            hidden_windows: &[WindowId],
            adaptive_extra_fn: impl Fn(u32, TransitionCategory, ClientEngineHint, u64) -> u64,
        ) -> Vec<CaptureTarget> {
            let now_ns = self.origin.elapsed().as_nanos() as u64;
            let Some(stage) = self.stages.iter_mut().find(|s| {
                s.visible
                    && s.is_workspace_slide
                    && s.area == workspace_area
                    && s.has_active_nodes()
            }) else {
                return Vec::new();
            };

            let frame_period_ns = monitor_frame_period_ns(stage.refresh_hz);
            let dest_hwnd = HWND(stage.surface.raw_handle() as *mut _);
            let fallback_timing = timeline.compositor_timing(stage.refresh_hz);
            let mut capture_targets = Vec::new();
            let mut stage_max_hard_deadline_ns = 0u64;

            for node in stage.nodes.values_mut() {
                if !node.sm.is_active() || hidden_windows.contains(&node.window) {
                    continue;
                }
                let pending_paint = self.pending_hidden_paint.contains(&node.window);
                if !node.shape.exposes_new_pixels() && !pending_paint {
                    continue;
                }
                let Some(&hwnd) = hwnd_by_window.get(&node.window) else {
                    continue;
                };
                self.diag
                    .mark_native_placed(stage.active_generation, node.window, now_ns);
                attach_cloaked_live_thumbnail(&self.dev, dest_hwnd, node);

                let (started_ns, duration_ns) = match node.sm.state() {
                    WindowCompositorState::Compositing {
                        started_ns,
                        deadline_ns,
                        ..
                    } => (started_ns, deadline_ns.saturating_sub(started_ns)),
                    _ => match fallback_timing {
                        Some(t) => (t.start_ns, t.duration_ns),
                        None => (now_ns, 0),
                    },
                };
                let effective_shape = if node.shape.exposes_new_pixels() {
                    node.shape
                } else {
                    TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: false,
                    }
                };
                let dpi_changed = node.source_dpi != 0 && node.source_dpi != stage.scale.dpi_x;
                let extreme_growth = node.end_pose.rect.width
                    > node.source_frame.width.saturating_mul(2)
                    || node.end_pose.rect.height > node.source_frame.height.saturating_mul(2);
                let base_extra =
                    compute_base_extra_ns(false, dpi_changed, false, extreme_growth, true);
                let category = classify_transition_category(
                    effective_shape,
                    node.source_frame,
                    node.end_pose.rect,
                    false,
                    false,
                    dpi_changed,
                    true,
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
                    stage.scale.dpi_x,
                    (node.source_frame.width, node.source_frame.height),
                    (node.end_pose.rect.width, node.end_pose.rect.height),
                );
                let plan = HandoffPlan::build(
                    effective_shape,
                    started_ns,
                    duration_ns,
                    frame_period_ns,
                    node.source_frame,
                    node.end_pose.rect,
                    false,
                    false,
                    adaptive_extra,
                );
                node.plan = Some(plan);
                stage_max_hard_deadline_ns = stage_max_hard_deadline_ns.max(plan.hard_deadline_ns);
                if plan.wait_reason.is_some() {
                    capture_targets.push(CaptureTarget {
                        generation: stage.active_generation,
                        content_epoch: self.pool.content_epoch(node.window),
                        window: node.window,
                        hwnd,
                        pid: node.pid,
                        old_width: node.source_frame.width,
                        old_height: node.source_frame.height,
                        target_width: node.end_pose.rect.width,
                        target_height: node.end_pose.rect.height,
                        not_before_ns: plan.probe_not_before_ns,
                        is_reversed_growth: false,
                        previous_content_hash: node.last_content_hash,
                        deadline_ns: plan.hard_deadline_ns,
                        monitor_deadline_ns: 0,
                        adaptive_protection: self.config.adaptive_repaint_protection,
                        was_uncloaked_resize: true,
                        source_dpi: node.source_dpi,
                        target_dpi: stage.scale.dpi_x,
                        monitor_id: stage.monitor_id,
                        hdr_white_level: stage.scale.hdr_white_level,
                        cache_only: false,
                        pair: PairCapture::None,
                        category,
                        engine_hint: node.engine_hint,
                    });
                }
            }

            let stage_monitor_deadline = stage_max_hard_deadline_ns.saturating_add(200_000_000);
            for target in &mut capture_targets {
                target.monitor_deadline_ns = stage_monitor_deadline;
            }
            capture_targets
        }

        pub fn try_launch_pending(&mut self, timeline: &mut MotionTimeline, now_ns: u64) -> bool {
            let Some(pending) = &self.pending_launch else {
                return false;
            };
            if now_ns < pending.deadline_ns && !pending.waiting_windows.is_empty() {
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
            let close_ready =
                pending.mode == LaunchMode::CloseReflow && pending.waiting_windows.is_empty();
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
                for stage in &mut self.stages {
                    if stage.visible && !stage.is_workspace_slide {
                        stage.static_fallback = true;
                    }
                }
                return false;
            };
            let Ok(begin_qpc) =
                win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, base_timing.start_ns)
            else {
                if strict {
                    timeline.cancel();
                    return false;
                }
                for stage in &mut self.stages {
                    if stage.visible && !stage.is_workspace_slide {
                        stage.static_fallback = true;
                    }
                }
                return false;
            };

            let mut commit_ok = true;
            for stage in &mut self.stages {
                if !stage.visible || stage.is_workspace_slide || !stage.has_active_nodes() {
                    continue;
                }
                let frame_period_ns = monitor_frame_period_ns(stage.refresh_hz);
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
                    let key = (stage.monitor_id, node.window);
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
                        && let Some((surf, size)) = pending.staged_surfaces.remove(&key)
                        && (if native_reflow {
                            node.schedule_reshape(
                                &self.dev.dcomp,
                                surf,
                                size,
                                tile_timing,
                                begin_qpc,
                            )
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
                    } else if strict && pending.required_wait_keys.contains(&key) {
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

                    let (mut effective_shape, adaptive_extra, is_reversed_growth, large_shrink) =
                        match pending.deferred_plans.remove(&key) {
                            Some(d) => {
                                node.category = d.category;
                                (
                                    d.effective_shape,
                                    d.adaptive_extra,
                                    d.is_reversed_growth,
                                    d.large_shrink,
                                )
                            }
                            None => (
                                node.shape,
                                180 * 1_000_000,
                                should_guard_reversed_growth(pending.recent_reversal, node.shape),
                                is_large_chromium_shrink(node),
                            ),
                        };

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
                            large_shrink,
                            begin_qpc,
                            tile_timing.duration_ns,
                        );
                    if live_shrink {
                        effective_shape = node.shape;
                    }

                    let plan = HandoffPlan::build(
                        effective_shape,
                        tile_timing.start_ns,
                        tile_timing.duration_ns,
                        frame_period_ns,
                        node.source_frame,
                        node.end_pose.rect,
                        pending.is_monitor_transfer,
                        is_reversed_growth,
                        adaptive_extra,
                    );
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
                for stage in &mut self.stages {
                    if stage.visible && !stage.is_workspace_slide {
                        stage.static_fallback = true;
                    }
                }
                false
            }
        }

        pub(crate) fn cache_warm_due(&self, now_ns: u64) -> bool {
            self.warm_after_shrink_ns
                .or(self.warm_after_content_change_ns)
                .is_some_and(|at| now_ns >= at)
        }

        pub(crate) fn can_warm_cache(&self) -> bool {
            self.config.gpu_surface_cache && !self.is_visible()
        }

        fn warm_cache_recent(
            &self,
            window: WindowId,
            rect: Rect,
            scale: SnapshotScale,
            now: Instant,
        ) -> bool {
            self.last_warm_attempt
                .get(&(window, rect.width, rect.height, scale))
                .is_some_and(|t| now.saturating_duration_since(*t) < Duration::from_secs(3))
                || self.pool.has_fresh_snapshot(
                    window,
                    rect.width,
                    rect.height,
                    scale,
                    WARM_CACHE_REFRESH_AGE,
                )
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
            if self
                .warm_after_content_change_ns
                .is_some_and(|at| now_ns >= at)
            {
                self.warm_after_content_change_ns = None;
            }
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
                let warm_key = (window, ext.width, ext.height, stage.scale);
                if self.warm_cache_recent(window, ext, stage.scale, now) {
                    continue;
                }
                let Some(pid) = Win32Backend::current_pid(hwnd) else {
                    continue;
                };
                self.last_warm_attempt.insert(warm_key, now);
                targets.push(CaptureTarget {
                    generation: 0,
                    content_epoch: self.pool.content_epoch(window),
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
                    source_dpi: stage.scale.dpi_x,
                    target_dpi: stage.scale.dpi_x,
                    monitor_id: stage.monitor_id,
                    hdr_white_level: stage.scale.hdr_white_level,
                    cache_only: true,
                    pair: PairCapture::None,
                    category: TransitionCategory::SmallAdjustment,
                    engine_hint: query_client_engine_hint(hwnd),
                });
            }
            targets
        }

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
                            let (mon_id, scale, hwnd, pid, end_rect) =
                                (s.monitor_id, s.scale, n.hwnd, n.pid, n.end_pose.rect);
                            let dpi_x = scale.dpi_x;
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
                                dirty |=
                                    matches!(node.set_backdrop_color(&self.dev.gpu, bg), Ok(true));
                            }
                            if let Some(bands) = edge_bands {
                                dirty |=
                                    matches!(node.set_edge_bands(&self.dev.gpu, bands), Ok(true));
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
                                && plan_atomic_destination_replacement(node.shape, in_wait)
                                    .is_none()
                            {
                                node.staged_shrink = Some((surf.clone(), uploaded_tex_size));
                            }
                            if let Some(ref surf) = uploaded_surface
                                && (node.shape.exposes_new_pixels()
                                    || node.plan.is_some_and(|p| p.wait_reason.is_some()))
                                && plan_atomic_destination_replacement(node.shape, in_wait)
                                    .is_some()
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

        /// Evaluates one frame tick on the compositor clock, advancing static fallback
        /// poses if needed, checking deadlines, verifying native alignment before handoff,
        /// and hiding completed stages cleanly.
        pub fn present_frame(
            &mut self,
            timeline: &mut MotionTimeline,
            now_ns: u64,
            workspace_area: Option<Rect>,
        ) {
            if workspace_area.is_none() {
                self.try_launch_pending(timeline, now_ns);
            }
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
                    let mut dead_popouts = Vec::new();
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
                                                stage.scale,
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
                                if is_dead_popout_node(node) {
                                    dead_popouts.push(node.window);
                                } else {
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
                            }
                            _ => {}
                        }
                    }
                    for window in dead_popouts {
                        if let Some(node) = stage.nodes.remove(&window)
                            && node.attached_to_scene
                        {
                            let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                            dirty = true;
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
                if self
                    .pending_launch
                    .as_ref()
                    .is_some_and(|p| p.mode == LaunchMode::CloseReflow && p.generation == gen_id)
                {
                    // A close can finish before the survivor is ready to expand.
                    // Remove only that immutable exit visual. The other nodes still
                    // own the stage and their capture subscriptions.
                    stage.nodes.retain(|_, node| {
                        let WindowCompositorState::Compositing {
                            generation,
                            deadline_ns,
                            ..
                        } = node.sm.state()
                        else {
                            return true;
                        };
                        if !is_dead_popout_node(node)
                            || generation != gen_id
                            || now_ns < deadline_ns
                        {
                            return true;
                        }
                        if node.attached_to_scene {
                            let _ = unsafe { stage.tiles_layer.RemoveVisual(&node.group) };
                            dirty = true;
                        }
                        false
                    });
                }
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
                                NodeAction::RevealNativeAndIdle { generation, reason }
                                    if !is_dead_popout_node(node) =>
                                {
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
                        NodeAction::RevealNativeAndIdle { generation, reason }
                            if !is_dead_popout_node(node) =>
                        {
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
                if !self.is_visible() {
                    self.idle_gpu_trim_due = Some(Instant::now() + Duration::from_secs(8));
                }
            }
        }

        /// Safely removes a closed or minimized window without flashing active siblings.
        pub fn remove_source(&mut self, window: WindowId, mut cancel: impl FnMut(Rect)) {
            self.forget_departure(window);
            self.pending_hidden_paint.remove(&window);
            self.pool.remove_window(window);
            if let Some(pending) = &mut self.pending_launch {
                pending.waiting_windows.retain(|&(_, w)| w != window);
                pending.required_wait_keys.retain(|&(_, w)| w != window);
                pending.staged_surfaces.retain(|&(_, w), _| w != window);
                pending.deferred_plans.retain(|&(_, w), _| w != window);
            }
            let mut dirty = false;
            for stage in &mut self.stages {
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
            if !self
                .stages
                .iter()
                .any(|s| s.visible && !s.is_workspace_slide && s.has_active_nodes())
            {
                self.pending_launch = None;
            }
            if dirty {
                let _ = unsafe { self.dev.dcomp.Commit() };
            }
        }

        pub fn hide_preview(&mut self, workspace_area: Option<Rect>) {
            if workspace_area.is_none() {
                self.pending_launch = None;
                self.pending_exits.clear();
            }
            let mut dirty = false;
            for stage in &mut self.stages {
                if workspace_area.is_none_or(|a| a == stage.area) {
                    stage.departure = None;
                    self.pending_exits
                        .retain(|exit| exit.monitor_id != stage.monitor_id);
                    if stage.visible {
                        if !stage.is_workspace_slide {
                            self.pending_launch = None;
                        }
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
            self.pending_launch = None;
            self.hide_preview(None);
        }

        pub fn rebuild(&mut self, displays: &[DisplayInfo]) -> Result<()> {
            self.pending_launch = None;
            self.pending_hidden_paint.clear();
            self.cancel_and_hide();
            self.pool.clear();
            let dev = SharedCompositorDevice::new()?;
            let stages = MonitorStage::build_all(displays, &dev)?;
            let _ = unsafe { dev.dcomp.Commit() };
            self.dev = dev;
            self.stages = stages;

            Ok(())
        }
    }

    impl Drop for HybridCompositor {
        fn drop(&mut self) {
            self.cancel_and_hide();
            self.pool.clear();
        }
    }

    #[test]
    #[ignore = "uses a nonactivating window and compositor overlay on a Windows desktop"]
    fn interrupted_move_keeps_the_live_visual_and_composed_pose() {
        let area = Rect::new(240, 120, 640, 220);
        let mut display = crate::displays::inspect_displays(Default::default())
            .unwrap()
            .displays
            .into_iter()
            .find(|d| d.is_primary)
            .unwrap();
        display.work_rect = area;
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
        let left = Rect::new(240, 120, 300, 220);
        let right = Rect::new(580, 120, 300, 220);
        let source = DisposableSurface::create(left, true).unwrap();
        source.show_no_activate();
        let window = WindowId(1);
        let handles = HashMap::from([(window, source.raw_handle())]);
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 180,
            ..Default::default()
        });
        let kind = TransitionKind::ReflowOrSwap;
        let mut previous = None;
        for (generation, from, to) in [(1, left, right), (2, right, left)] {
            let targets = [TrackTarget {
                window,
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: false,
            }];
            let now = origin.elapsed().as_nanos() as u64;
            comp.sync_composed(None, &mut timeline, now);
            let visible = comp.stages[0]
                .nodes
                .get(&window)
                .map(|node| node.current_pose);
            timeline.start_or_retarget(generation, now, kind, &targets);
            assert!(comp.prepare_transition(
                &mut timeline,
                now,
                None,
                &targets,
                &handles,
                Some(window),
                kind,
                false
            ));
            let node = &comp.stages[0].nodes[&window];
            assert_eq!(
                node.shape,
                TileTransitionShape::ConstantSize,
                "{:?} to {:?}",
                node.source_frame,
                to
            );
            let visual = node.live.as_ref().unwrap().visual.clone();
            if let Some(first) = previous {
                assert_eq!(first, visual);
                assert_eq!(Some(node.start_pose), visible);
                assert!(node.start_pose.rect.x > left.x && node.start_pose.rect.x < right.x);
            }
            previous = Some(visual);
            unsafe {
                SetWindowPos(
                    HWND(source.raw_handle() as *mut _),
                    None,
                    to.x,
                    to.y,
                    to.width,
                    to.height,
                    SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
                )
                .unwrap();
            }
            assert!(
                comp.after_placement(&mut timeline, &handles, &[], |_, _, _, base| base)
                    .is_empty()
            );
            assert!(!comp.has_pending_launch());
            std::thread::sleep(std::time::Duration::from_millis(55));
            comp.present_frame(&mut timeline, origin.elapsed().as_nanos() as u64, None);
        }
        comp.cancel_and_hide();
        source.hide();
    }

    #[test]
    fn reshape_and_three_tile_layout_changes_animate_directly_and_retarget_from_current_pose() {
        let area = Rect::new(105, 18, 2757, 1764);
        let display = super::tests::test_display("primary", true, area, 168, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
            .expect("compositor");

        type TileSpec = (u32, Rect, Rect);
        let cases: &[(&str, &[TileSpec])] = &[
            (
                "two_tile_columns_to_rows",
                &[
                    (
                        1,
                        Rect::new(119, 32, 1354, 1736),
                        Rect::new(119, 32, 2729, 858),
                    ),
                    (
                        2,
                        Rect::new(1494, 32, 1354, 1736),
                        Rect::new(119, 911, 2729, 857),
                    ),
                ],
            ),
            (
                "three_tile_layout_change",
                &[
                    (
                        1,
                        Rect::new(119, 32, 1354, 1736),
                        Rect::new(119, 32, 900, 1736),
                    ),
                    (
                        2,
                        Rect::new(1494, 32, 1354, 858),
                        Rect::new(1031, 32, 900, 1736),
                    ),
                    (
                        3,
                        Rect::new(1494, 911, 1354, 857),
                        Rect::new(1943, 32, 905, 1736),
                    ),
                ],
            ),
        ];

        for &(label, tiles) in cases {
            let mut timeline = MotionTimeline::with_capacity(tiles.len());
            timeline.set_motion(crate::config::MotionSection {
                compositor_slides: true,
                window_easing: crate::config::Easing::Smooth,
                reflow_or_swap_ms: 300,
                ..crate::config::MotionSection::DEFAULT
            });
            let targets: Vec<TrackTarget> = tiles
                .iter()
                .map(|&(id, from, to)| TrackTarget {
                    window: WindowId(id),
                    start: Pose::opaque(from),
                    end: Pose::opaque(to),
                    native_scale: from.width != to.width || from.height != to.height,
                })
                .collect();
            timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &targets);
            let base_timing = timeline.resize_timing().unwrap();
            let begin_qpc =
                win_sched::begin_qpc_at(&comp.dev.dcomp, origin, base_timing.start_ns).unwrap();

            {
                let stage = &mut comp.stages[0];
                stage.visible = true;
                stage.active_generation = 1;
                stage.nodes.clear();
                for &t in &targets {
                    let mut node =
                        WindowNode::new(t.window, &comp.dev.gpu, &comp.dev.dcomp, 14.0, [0; 4])
                            .unwrap();
                    node.attached_to_scene = true;
                    node.shape = TileTransitionShape::classify(
                        t.start.rect,
                        t.end.rect,
                        false,
                        false,
                        false,
                        false,
                        false,
                        false,
                    );
                    node.start_pose = t.start;
                    node.current_pose = t.start;
                    node.end_pose = t.end;
                    node.source_frame = t.start.rect;
                    node.sm.apply(NodeEvent::BeginPrepare {
                        generation: 1,
                        now_ns: 0,
                    });
                    let tile_timing = timeline
                        .track_resize_timing(t.window)
                        .unwrap_or(base_timing);
                    node.commit_gpu_animations(
                        &comp.dev.dcomp,
                        stage.area,
                        node.start_pose,
                        node.end_pose,
                        tile_timing,
                        begin_qpc,
                    )
                    .unwrap();
                    node.sm.apply(NodeEvent::CommitMotion {
                        generation: 1,
                        started_ns: tile_timing.start_ns,
                        deadline_ns: tile_timing.start_ns + tile_timing.duration_ns,
                    });
                    stage.nodes.insert(t.window, node);
                }
            }
            timeline.commit_slide_timing(base_timing);
            assert!(
                !comp.has_post_slide_hold(),
                "{label}: active tiles should slide directly without waiting holds"
            );

            // Sample mid-flight at 50%: every tile moves directly from start_pose to end_pose
            // on one shared curve with zero intermediate intersection-box collapse.
            let mid_ns = base_timing.start_ns + base_timing.duration_ns / 2;
            timeline.sync_composed_pose(mid_ns, mid_ns);
            let mut mid_poses = Vec::new();
            for &t in &targets {
                let p = timeline.track_progress(t.window);
                assert!(p > 0.1 && p < 0.9, "{label}: unexpected mid progress {p}");
                let expected = Pose::interpolate(t.start, t.end, p);
                let node = comp.stages[0].nodes.get_mut(&t.window).unwrap();
                node.current_pose = expected;
                if let Some(overlap) = intersect_rect(t.start.rect, t.end.rect)
                    && t.start.rect.width != t.end.rect.width
                    && t.start.rect.height != t.end.rect.height
                {
                    assert!(
                        expected.rect.width > overlap.width
                            || expected.rect.height > overlap.height,
                        "{label}: tile {:?} collapsed into intersection crop {overlap:?}",
                        t.window
                    );
                }
                for (cur, a, b) in [
                    (expected.rect.left(), t.start.rect.left(), t.end.rect.left()),
                    (expected.rect.top(), t.start.rect.top(), t.end.rect.top()),
                    (
                        expected.rect.right(),
                        t.start.rect.right(),
                        t.end.rect.right(),
                    ),
                    (
                        expected.rect.bottom(),
                        t.start.rect.bottom(),
                        t.end.rect.bottom(),
                    ),
                ] {
                    assert!(
                        cur >= a.min(b) && cur <= a.max(b),
                        "{label}: edge out of monotonic bounds"
                    );
                }
                mid_poses.push((t.window, expected, t.start));
            }

            // Mid-flight interruption reversing back to start_pose must retarget seamlessly from
            // current_pose without snapping back to the original start_pose.
            let reverse_targets: Vec<TrackTarget> = mid_poses
                .iter()
                .map(|&(win, cur, orig_start)| TrackTarget {
                    window: win,
                    start: cur,
                    end: orig_start,
                    native_scale: cur.rect.width != orig_start.rect.width
                        || cur.rect.height != orig_start.rect.height,
                })
                .collect();
            timeline.start_or_retarget(2, mid_ns, TransitionKind::ReflowOrSwap, &reverse_targets);
            let retarget_timing = timeline.resize_timing().unwrap();
            let retarget_qpc =
                win_sched::begin_qpc_at(&comp.dev.dcomp, origin, retarget_timing.start_ns).unwrap();
            for &rt in &reverse_targets {
                let node = comp.stages[0].nodes.get_mut(&rt.window).unwrap();
                let prev_mid = node.current_pose;
                node.sm.apply(NodeEvent::Retarget {
                    new_generation: 2,
                    now_ns: mid_ns,
                    current_pose: prev_mid,
                });
                node.start_pose = prev_mid;
                node.end_pose = rt.end;
                let tile_timing = timeline
                    .track_resize_timing(rt.window)
                    .unwrap_or(retarget_timing);
                node.commit_gpu_animations(
                    &comp.dev.dcomp,
                    area,
                    node.start_pose,
                    node.end_pose,
                    tile_timing,
                    retarget_qpc,
                )
                .unwrap();
                assert_eq!(node.start_pose, prev_mid);
                assert_eq!(node.current_pose, prev_mid);
            }
            comp.cancel_and_hide();
        }
    }

    #[test]
    fn frame_ready_presents_reshape_grow_enter_immediately_and_defers_shrink_to_landing() {
        use crate::render::compositor::validation::SafeEdgeBands;
        use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let area = Rect::new(0, 0, 2880, 1800);
        let display = super::tests::test_display("primary", true, area, 168, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
            .expect("compositor");

        let make_frame = |gpu: &D3d11Context, gen_id: u64, w: u32, h: u32| -> ValidatedGpuFrame {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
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
            unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
            ValidatedGpuFrame {
                generation: gen_id,
                window: WindowId(0),
                monitor_id: 0,
                frame_seq: 1,
                frame_token: 1,
                texture: tex.unwrap(),
                owner: std::sync::Arc::new(()),
                width: w,
                height: h,
                frame_qpc_100ns: 1,
                capture_scale: SnapshotScale {
                    dpi_x: 168,
                    hdr_white_level: None,
                },
                dominant_bg_bgra: None,
                interior_edge_density: 1.0,
                dark_band_mask: (0, 0),
                content_hash: 1,
            }
        };

        let gen_id = 7u64;
        let cases = [
            (
                WindowId(1),
                TileTransitionShape::Reshape { cached_dest: false },
                Rect::new(0, 0, 64, 128),
                Rect::new(0, 0, 128, 64),
                false,
            ),
            (
                WindowId(2),
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                },
                Rect::new(0, 0, 64, 64),
                Rect::new(0, 0, 128, 64),
                false,
            ),
            (
                WindowId(3),
                TileTransitionShape::MonitorEnter { cached_dest: false },
                Rect::new(-128, 0, 128, 64),
                Rect::new(0, 0, 128, 64),
                false,
            ),
            (
                WindowId(4),
                TileTransitionShape::Shrink,
                Rect::new(0, 0, 128, 64),
                Rect::new(0, 0, 64, 64),
                true,
            ),
        ];

        let mut timeline = MotionTimeline::with_capacity(cases.len());
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 200,
            ..crate::config::MotionSection::DEFAULT
        });
        let targets: Vec<TrackTarget> = cases
            .iter()
            .map(|&(win, _, from, to, _)| TrackTarget {
                window: win,
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: true,
            })
            .collect();
        timeline.start_or_retarget(gen_id, 0, TransitionKind::ReflowOrSwap, &targets);

        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = gen_id;
            for &(win, shape, from, to, is_shrink) in &cases {
                let mut node =
                    WindowNode::new(win, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
                node.attached_to_scene = true;
                node.shape = shape;
                node.authoritative = AuthoritativeContent::SourceSnapshot;
                node.start_pose = Pose::opaque(from);
                node.current_pose = Pose::opaque(from);
                node.end_pose = Pose::opaque(to);
                node.source_frame = from;
                let plan_shape = if is_shrink {
                    TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: false,
                    }
                } else {
                    shape
                };
                let plan = HandoffPlan::build(
                    plan_shape,
                    0,
                    200_000_000,
                    8_333_333,
                    from,
                    to,
                    false,
                    false,
                    400_000_000,
                );
                node.plan = Some(plan);
                node.sm.apply(NodeEvent::BeginPrepare {
                    generation: gen_id,
                    now_ns: 0,
                });
                node.sm.apply(NodeEvent::CommitMotion {
                    generation: gen_id,
                    started_ns: 0,
                    deadline_ns: 200_000_000,
                });
                stage.nodes.insert(win, node);
            }
        }

        // Mid-slide FrameReady (t = 80ms):
        // First verify a mismatched StaticQuiescence texture sequence is NOT uploaded to Layer 4.
        {
            let (win, _, _, to, _) = cases[1];
            let mut stale_frame =
                make_frame(&comp.dev.gpu, gen_id, to.width as u32, to.height as u32);
            stale_frame.window = win;
            stale_frame.frame_seq = 1;
            comp.on_capture_event(
                CaptureEvent::FrameReady {
                    generation: gen_id,
                    window: win,
                    monitor_id: 0,
                    dominant_bg_bgra: None,
                    edge_bands: None::<SafeEdgeBands>,
                    interior_edge_density: 1.0,
                    content_hash: 777,
                    frame_ns: Some(70_000_000),
                    capture_startup_us: Some(100),
                    saw_transient: false,
                    exposed_cells: Some(0),
                    readback_slot: None,
                    frame_seq: 2,
                    frame_token: 2,
                    newest_received_seq: 2,
                    client_paint_ms: Some(10.0),
                    reason: HandoffReason::StaticQuiescence,
                },
                Some(stale_frame),
                70_000_000,
            );
            let node = &comp.stages[0].nodes[&win];
            assert!(
                !node.has_validated_gpu_surface,
                "StaticQuiescence must not upload a texture whose frame_seq differs from frame_seq"
            );
            assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
        }

        // Now verify matching sequences: Reshape, Grow (including StaticQuiescence via
        // transient upload), and MonitorEnter cut immediately; Shrink holds in staged_shrink.
        for (idx, &(win, shape, _, to, is_shrink)) in cases.iter().enumerate() {
            let mut frame = make_frame(&comp.dev.gpu, gen_id, to.width as u32, to.height as u32);
            frame.window = win;
            frame.frame_seq = 3;
            let reason = if idx == 1 {
                HandoffReason::StaticQuiescence
            } else {
                HandoffReason::ValidatedFrame
            };
            comp.on_capture_event(
                CaptureEvent::FrameReady {
                    generation: gen_id,
                    window: win,
                    monitor_id: 0,
                    dominant_bg_bgra: None,
                    edge_bands: None::<SafeEdgeBands>,
                    interior_edge_density: 1.0,
                    content_hash: u64::from(win.0),
                    frame_ns: Some(80_000_000),
                    capture_startup_us: Some(100),
                    saw_transient: false,
                    exposed_cells: Some(0),
                    readback_slot: None,
                    frame_seq: 3,
                    frame_token: 3,
                    newest_received_seq: 3,
                    client_paint_ms: Some(10.0),
                    reason,
                },
                Some(frame),
                80_000_000,
            );

            let node = &comp.stages[0].nodes[&win];
            if is_shrink {
                assert!(
                    !node.has_validated_gpu_surface,
                    "Shrink should hold validated cut until landing"
                );
                assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
                assert!(node.staged_shrink.is_some());
            } else {
                assert!(
                    node.has_validated_gpu_surface,
                    "{shape:?} must present validated surface immediately in-place"
                );
                assert_eq!(
                    node.authoritative,
                    AuthoritativeContent::ValidatedDestination
                );
                assert!(node.staged_shrink.is_none());
            }
        }

        // At slide completion (t = 220ms), Shrink transitions to WaitingForNativeFrame
        // and cuts cleanly to the destination surface (using staged_shrink when not cached).
        comp.pool.clear();
        comp.stages[0]
            .nodes
            .get_mut(&WindowId(4))
            .unwrap()
            .validated_ready_at_ns = Some(300_000_000);
        comp.present_frame(&mut timeline, 220_000_000, None);
        let shrink_node = &comp.stages[0].nodes[&WindowId(4)];
        assert!(shrink_node.staged_shrink.is_none());
        assert!(shrink_node.has_validated_gpu_surface);
        assert_eq!(
            shrink_node.authoritative,
            AuthoritativeContent::ValidatedDestination
        );
        comp.cancel_and_hide();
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

    #[cfg(test)]
    fn make_frame(
        gpu: &D3d11Context,
        gen_id: u64,
        win: WindowId,
        w: u32,
        h: u32,
    ) -> ValidatedGpuFrame {
        use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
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
        unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
        ValidatedGpuFrame {
            generation: gen_id,
            window: win,
            monitor_id: 0,
            frame_seq: 1,
            frame_token: 1,
            texture: tex.unwrap(),
            owner: std::sync::Arc::new(()),
            width: w,
            height: h,
            frame_qpc_100ns: 1,
            capture_scale: SnapshotScale {
                dpi_x: 168,
                hdr_white_level: None,
            },
            dominant_bg_bgra: None,
            interior_edge_density: 1.0,
            dark_band_mask: (0, 0),
            content_hash: u64::from(win.0),
        }
    }

    #[test]
    fn invalidation_rejects_inflight_warm_snapshot_and_accepts_fresh_capture() {
        let area = Rect::new(0, 0, 320, 192);
        let display = super::tests::test_display("primary", true, area, 96, 60);
        let mut comp =
            HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
        let source = DisposableSurface::create(area, true).unwrap();
        let window = WindowId(1);
        let visible = [(window, source.raw_handle(), area)];
        let finish = |comp: &mut HybridCompositor, target: CaptureTarget| {
            let width = target.target_width as u32;
            let height = target.target_height as u32;
            let mut frame = make_frame(&comp.dev.gpu, 0, window, width, height);
            frame.capture_scale = comp.stages[0].scale;
            comp.on_capture_event(
                CaptureEvent::CacheSnapshotReady {
                    window,
                    content_epoch: target.content_epoch,
                    hwnd: target.hwnd,
                    pid: target.pid,
                    monitor_id: target.monitor_id,
                    dpi_x: target.target_dpi,
                    width,
                    height,
                    frame_seq: frame.frame_seq,
                    frame_token: frame.frame_token,
                    dominant_bg_bgra: Some([45, 46, 47, 255]),
                    edge_bands: None,
                    interior_edge_density: 1.0,
                    content_hash: frame.content_hash,
                },
                Some(frame),
                0,
            );
        };
        let old = comp.build_warm_cache_targets(&visible, 0).pop().unwrap();
        comp.invalidate_user_content(window);
        finish(&mut comp, old);
        assert_eq!(comp.pool_stats().uploads, 0);
        assert!(comp.pool.window_appearance_hint(window).0.is_none());
        let fresh = comp.build_warm_cache_targets(&visible, 1).pop().unwrap();
        finish(&mut comp, fresh);
        assert_eq!(comp.pool_stats().uploads, 1);
        assert!(comp.pool.has_fresh_snapshot(
            window,
            fresh.target_width,
            fresh.target_height,
            comp.stages[0].scale,
            WARM_CACHE_REFRESH_AGE
        ));
    }

    fn two_window_wait_with_first_frame() -> (HybridCompositor, MotionTimeline, u64) {
        let area = Rect::new(0, 0, 2880, 1800);
        let display = super::tests::test_display("primary", true, area, 168, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
            .expect("compositor");

        let gen_id = 11u64;
        let w1 = WindowId(1);
        let w2 = WindowId(2);
        let w_hidden = WindowId(3);
        let from1 = Rect::new(0, 0, 64, 64);
        let to1 = Rect::new(0, 0, 128, 64);
        let from2 = Rect::new(64, 0, 64, 128);
        let to2 = Rect::new(0, 64, 128, 64);

        let mut timeline = MotionTimeline::with_capacity(3);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            window_easing: crate::config::Easing::Glide,
            reflow_or_swap_ms: 200,
            ..crate::config::MotionSection::DEFAULT
        });
        let t0 = origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(
            gen_id,
            t0,
            TransitionKind::ReflowOrSwap,
            &[
                TrackTarget {
                    window: w1,
                    start: Pose::opaque(from1),
                    end: Pose::opaque(to1),
                    native_scale: true,
                },
                TrackTarget {
                    window: w2,
                    start: Pose::opaque(from2),
                    end: Pose::opaque(to2),
                    native_scale: true,
                },
                TrackTarget {
                    window: w_hidden,
                    start: Pose::opaque(from1),
                    end: Pose::opaque(to1),
                    native_scale: true,
                },
            ],
        );

        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = gen_id;
            for (win, shape, from, to) in [
                (
                    w1,
                    TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: false,
                    },
                    from1,
                    to1,
                ),
                (
                    w2,
                    TileTransitionShape::Reshape { cached_dest: false },
                    from2,
                    to2,
                ),
                (
                    w_hidden,
                    TileTransitionShape::Grow {
                        cached_dest: false,
                        is_divider: false,
                    },
                    from1,
                    to1,
                ),
            ] {
                let mut node =
                    WindowNode::new(win, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
                node.attached_to_scene = true;
                node.was_uncloaked = true;
                node.shape = shape;
                node.authoritative = AuthoritativeContent::SourceSnapshot;
                node.start_pose = Pose::opaque(from);
                node.current_pose = Pose::opaque(from);
                node.end_pose = Pose::opaque(to);
                node.source_frame = from;
                node.sm.apply(NodeEvent::BeginPrepare {
                    generation: gen_id,
                    now_ns: t0,
                });
                stage.nodes.insert(win, node);
            }
        }

        let mut hwnds = HashMap::new();
        hwnds.insert(w1, 101);
        hwnds.insert(w2, 102);
        hwnds.insert(w_hidden, 103);

        let targets =
            comp.after_placement(&mut timeline, &hwnds, &[w_hidden], |_, _, _, base| base);
        assert!(comp.has_pending_launch());
        assert!(timeline.is_deferred());
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|t| t.not_before_ns == 0));
        assert!(targets.iter().all(|t| t.window != w_hidden));
        assert!(matches!(
            comp.stages[0].nodes[&w1].sm.state(),
            WindowCompositorState::Preparing { .. }
        ));
        assert!(matches!(
            comp.stages[0].nodes[&w2].sm.state(),
            WindowCompositorState::Preparing { .. }
        ));

        let t1 = t0 + 30_000_000;
        assert!(!comp.try_launch_pending(&mut timeline, t1));

        // Tile 1 delivers a ProvisionalFrame while Tile 2 is still painting:
        // Tile 1 must be staged without presenting early!
        let f1 = make_frame(
            &comp.dev.gpu,
            gen_id,
            w1,
            to1.width as u32,
            to1.height as u32,
        );
        comp.on_capture_event(
            CaptureEvent::ProvisionalFrame {
                generation: gen_id,
                window: w1,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 1.0,
                content_hash: 11,
                frame_ns: Some(t1),
                frame_seq: 1,
                frame_token: 1,
                exposed_cells: Some(0),
                readback_slot: None,
            },
            Some(f1),
            t1,
        );
        assert!(comp.has_pending_launch());
        assert!(!comp.stages[0].nodes[&w1].has_validated_gpu_surface);
        assert_eq!(
            comp.stages[0].nodes[&w1].authoritative,
            AuthoritativeContent::SourceSnapshot
        );
        assert!(!comp.try_launch_pending(&mut timeline, t1));

        (comp, timeline, t0)
    }

    #[test]
    fn removing_required_window_launches_staged_sibling_once() {
        let (mut comp, mut timeline, t0) = two_window_wait_with_first_frame();
        let launch = t0 + 40_000_000;
        assert!(!comp.try_launch_pending(&mut timeline, launch));
        comp.remove_source(WindowId(2), |_| panic!("sibling stage must stay visible"));
        assert!(!comp.stages[0].nodes.contains_key(&WindowId(2)));
        assert!(comp.try_launch_pending(&mut timeline, launch));
        assert!(!comp.has_pending_launch());
        assert!(!timeline.is_deferred());
        assert!(!comp.try_launch_pending(&mut timeline, launch + 1));
        let node = &comp.stages[0].nodes[&WindowId(1)];
        assert!(node.has_validated_gpu_surface);
        assert!(matches!(
            node.sm.state(),
            WindowCompositorState::Compositing { started_ns, .. } if started_ns == launch
        ));
        comp.cancel_and_hide();
    }

    #[test]
    fn cold_grow_enters_transaction_wait_stages_painted_frames_and_launches_atomically_when_ready()
    {
        use crate::render::compositor::validation::SafeEdgeBands;
        let (mut comp, mut timeline, t0) = two_window_wait_with_first_frame();
        let gen_id = timeline.generation();
        let (w1, w2) = (WindowId(1), WindowId(2));
        let from1 = comp.stages[0].nodes[&w1].start_pose.rect;
        let from2 = comp.stages[0].nodes[&w2].start_pose.rect;
        let to2 = comp.stages[0].nodes[&w2].end_pose.rect;
        // Tile 2 delivers FrameReady (ValidatedFrame): still staged until atomic launch!
        let t2 = t0 + 55_000_000;
        let f2 = make_frame(
            &comp.dev.gpu,
            gen_id,
            w2,
            to2.width as u32,
            to2.height as u32,
        );
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: gen_id,
                window: w2,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None::<SafeEdgeBands>,
                interior_edge_density: 1.0,
                content_hash: 22,
                frame_ns: Some(t2),
                capture_startup_us: Some(50),
                saw_transient: false,
                exposed_cells: Some(0),
                readback_slot: None,
                frame_seq: 1,
                frame_token: 2,
                newest_received_seq: 1,
                client_paint_ms: Some(12.0),
                reason: HandoffReason::ValidatedFrame,
            },
            Some(f2),
            t2,
        );
        assert!(comp.has_pending_launch());
        assert!(!comp.stages[0].nodes[&w2].has_validated_gpu_surface);

        let launch = t2;
        let mut frames = Vec::new();
        assert!(comp.try_launch_pending(&mut timeline, launch));
        assert!(!comp.has_pending_launch());
        assert!(timeline.is_active());
        timeline.evaluate_frame(launch + 50_000_000, &mut frames);
        let expanded = frames.iter().find(|t| t.window == w2).unwrap().pose.rect;
        assert!(expanded.height < from2.height && expanded.height > to2.height);
        assert!(expanded.width > from2.width && expanded.width < to2.width);
        let node1 = &comp.stages[0].nodes[&w1];
        let node2 = &comp.stages[0].nodes[&w2];
        assert!(node1.has_validated_gpu_surface);
        assert_eq!(
            node1.authoritative,
            AuthoritativeContent::ValidatedDestination
        );
        assert!(node1.validated_ready_at_ns.is_none());
        assert!(matches!(
            node1.sm.state(),
            WindowCompositorState::Compositing { started_ns, .. } if started_ns == launch
        ));

        assert!(node2.has_validated_gpu_surface);
        assert_eq!(
            node2.authoritative,
            AuthoritativeContent::ValidatedDestination
        );
        let plan2 = node2.plan.expect("plan2");
        assert_eq!(node1.current_pose.rect, from1);
        assert_eq!(node2.current_pose.rect, from2);
        assert_eq!(plan2.slide_end_ns, launch + 200_000_000);
        assert_eq!(node2.validated_ready_at_ns, Some(plan2.slide_end_ns));
        assert!(matches!(
            node2.sm.state(),
            WindowCompositorState::Compositing { started_ns, .. } if started_ns == launch
        ));

        comp.cancel_and_hide();
    }

    #[cfg(test)]
    fn cold_growth_fixture(kind: TransitionKind) -> (HybridCompositor, MotionTimeline, u64) {
        let area = Rect::new(0, 0, 2880, 1800);
        let display = super::tests::test_display("primary", true, area, 168, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
            .expect("compositor");

        let gen_id = 12u64;
        let w1 = WindowId(1);
        let from = Rect::new(0, 0, 64, 64);
        let to = Rect::new(0, 0, 128, 64);
        comp.last_transition_kind = kind;

        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            window_easing: crate::config::Easing::Glide,
            move_and_follow_ms: 180,
            reflow_or_swap_ms: 200,
            ..crate::config::MotionSection::DEFAULT
        });
        let t0 = origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(
            gen_id,
            t0,
            kind,
            &[TrackTarget {
                window: w1,
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: true,
            }],
        );
        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = gen_id;
            let mut node =
                WindowNode::new(w1, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
            node.attached_to_scene = true;
            node.was_uncloaked = true;
            node.shape = TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            };
            node.authoritative = AuthoritativeContent::SourceSnapshot;
            node.start_pose = Pose::opaque(from);
            node.current_pose = Pose::opaque(from);
            node.end_pose = Pose::opaque(to);
            node.source_frame = from;
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: gen_id,
                now_ns: t0,
            });
            stage.nodes.insert(w1, node);
        }

        let mut hwnds = HashMap::new();
        hwnds.insert(w1, 201);
        let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
        assert!(comp.has_pending_launch());
        (comp, timeline, t0)
    }

    #[test]
    fn wrong_monitor_and_stale_scale_frames_recycle_without_installing_a_surface() {
        let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
        let generation = timeline.generation();
        let window = WindowId(1);
        let now = t0 + 30_000_000;
        for (monitor_id, frame_monitor, dpi) in [(1, 1, 168), (0, 1, 168), (0, 0, 96)] {
            let mut frame = make_frame(&comp.dev.gpu, generation, window, 128, 64);
            frame.monitor_id = frame_monitor;
            frame.capture_scale.dpi_x = dpi;
            let texture = frame.texture.clone();
            let recycled = comp.on_capture_event(
                CaptureEvent::FrameReady {
                    generation,
                    window,
                    monitor_id,
                    dominant_bg_bgra: None,
                    edge_bands: None,
                    interior_edge_density: 1.0,
                    content_hash: 42,
                    frame_ns: Some(now),
                    capture_startup_us: None,
                    saw_transient: false,
                    exposed_cells: Some(0),
                    readback_slot: None,
                    frame_seq: 1,
                    frame_token: 1,
                    newest_received_seq: 1,
                    client_paint_ms: None,
                    reason: HandoffReason::ValidatedFrame,
                },
                Some(frame),
                now,
            );
            assert_eq!(recycled, Some(texture));
            assert_eq!(comp.pool_stats().uploads, 0);
            assert!(!comp.try_launch_pending(&mut timeline, now));
            let node = &comp.stages[0].nodes[&window];
            assert!(!node.has_validated_gpu_surface);
            assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
            assert!(
                comp.pending_launch
                    .as_ref()
                    .unwrap()
                    .staged_surfaces
                    .is_empty()
            );
        }
        comp.cancel_and_hide();
    }

    #[test]
    fn secondary_slide_keeps_primary_motion_and_uses_its_own_refresh() {
        let left = Rect::new(-800, 0, 800, 600);
        let right = Rect::new(0, 0, 1200, 800);
        let screens = [
            super::tests::test_display("left", false, left, 120, 60),
            super::tests::test_display("right", true, right, 168, 144),
        ];
        let origin = Instant::now();
        let mut comp =
            HybridCompositor::new(&screens, origin, HybridCompositorConfig::default()).unwrap();
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            workspace_switch_ms: 400,
            ..Default::default()
        });
        let now = origin.elapsed().as_nanos() as u64;
        for (i, stage) in comp.stages.iter_mut().enumerate() {
            let w = WindowId(i as u32 + 1);
            stage.active_generation = 2 - i as u64;
            stage.is_workspace_slide = true;
            let mut node = WindowNode::new(w, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
            node.start_pose = Pose::opaque(stage.area);
            node.end_pose = node.start_pose.shifted(300, 0);
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: stage.active_generation,
                now_ns: now,
            });
            if i == 0 {
                timeline.start_or_retarget(
                    2,
                    now,
                    TransitionKind::WorkspaceSwitch,
                    &[TrackTarget {
                        window: w,
                        start: node.start_pose,
                        end: node.end_pose,
                        native_scale: false,
                    }],
                );
                timeline.set_slide_refresh(stage.refresh_hz);
            }
            stage.nodes.insert(w, node);
        }
        let other = comp.stages[1].nodes[&WindowId(2)].sm.state();
        let expected = timeline.compositor_timing(Some(60)).unwrap();
        assert_ne!(
            expected.start_ns,
            timeline.compositor_timing(Some(144)).unwrap().start_ns
        );
        comp.commit_workspace_slide_animations(&mut timeline, left);
        assert_eq!(
            timeline.compositor_timing(None).unwrap().start_ns,
            expected.start_ns
        );
        assert_eq!(comp.stages[1].nodes[&WindowId(2)].sm.state(), other);
        assert!(!comp.stages[1].static_fallback);
    }

    #[test]
    fn late_workspace_frame_gets_the_full_configured_motion() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
        };

        let (mut comp, mut timeline, start) = cold_growth_fixture(TransitionKind::MoveAndFollow);
        let ready = start + 400_000_000;
        let surface = unsafe {
            comp.dev.dcomp.CreateSurface(
                128,
                64,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
        }
        .unwrap();
        let pending = comp.pending_launch.as_mut().unwrap();
        pending
            .staged_surfaces
            .insert((0, WindowId(1)), (Rc::new(surface), (128, 64)));
        pending.waiting_windows.clear();
        assert!(comp.try_launch_pending(&mut timeline, ready));
        let mut tracks = Vec::new();
        timeline.evaluate_frame(ready + 90_000_000, &mut tracks);
        assert!((65..128).contains(&tracks[0].pose.rect.width));
        assert!(timeline.is_active());
        timeline.evaluate_frame(ready + 180_000_000, &mut tracks);
        assert_eq!(tracks[0].pose.rect.width, 128);
        assert!(!timeline.is_active());
    }

    #[test]
    fn cold_workspace_growth_never_animates_a_missing_frame() {
        let (mut comp, mut timeline, start) = cold_growth_fixture(TransitionKind::MoveAndFollow);
        comp.present_frame(&mut timeline, start + 250_000_000, None);
        assert!(timeline.is_deferred());
        assert!(comp.is_visible());
        comp.present_frame(&mut timeline, start + 500_000_000, None);
        assert!(!timeline.is_active());
        assert!(!comp.is_visible());
        assert_eq!(comp.diagnostics_summary().timeout_handoffs, 1);
        assert_eq!(comp.take_committed_handoffs(), [(12, WindowId(1), 0)]);
    }

    #[test]
    fn stalled_local_growth_reveals_native_at_deadline_without_animating_missing_pixels() {
        let (mut comp, mut timeline, _) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
        let w1 = WindowId(1);
        let deadline_ns = comp.pending_launch.as_ref().unwrap().deadline_ns;

        // Before the 220ms deadline, present_frame keeps the tile frozen at start_pose.
        comp.present_frame(&mut timeline, deadline_ns.saturating_sub(10_000_000), None);
        assert!(comp.has_pending_launch());
        assert!(timeline.is_deferred());
        assert!(matches!(
            comp.stages[0].nodes[&w1].sm.state(),
            WindowCompositorState::Preparing { .. }
        ));

        // At the cap the preview must retire without expanding the narrow snapshot.
        comp.present_frame(&mut timeline, deadline_ns, None);
        assert!(!comp.has_pending_launch());
        assert!(!timeline.is_deferred());
        assert!(!timeline.is_active());
        assert!(!comp.is_visible());
        assert_eq!(comp.diagnostics_summary().timeout_handoffs, 1);
    }

    #[test]
    fn pending_launch_guards_revocation_bounds_fallback_and_undersized_painted_growth() {
        use crate::render::compositor::diagnostics::RejectReason;
        use crate::render::compositor::validation::SafeEdgeBands;
        use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let make_frame = |gpu: &crate::render::d3d11::D3d11Context,
                          gen_id: u64,
                          window: WindowId,
                          width: u32,
                          height: u32|
         -> ValidatedGpuFrame {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
            ValidatedGpuFrame {
                generation: gen_id,
                window,
                monitor_id: 0,
                frame_seq: 1,
                frame_token: 1,
                texture: tex.unwrap(),
                owner: std::sync::Arc::new(()),
                width,
                height,
                frame_qpc_100ns: 1000,
                capture_scale: SnapshotScale {
                    dpi_x: 168,
                    hdr_white_level: None,
                },
                dominant_bg_bgra: None,
                interior_edge_density: 1.0,
                dark_band_mask: (0, 0),
                content_hash: 1,
            }
        };

        // 1. BoundsFallback (no texture) must NOT prematurely release an ordinary cold Grow!
        {
            let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::ReflowOrSwap);
            let w1 = WindowId(1);
            let t1 = t0 + 30_000_000;
            comp.on_capture_event(
                CaptureEvent::FrameReady {
                    generation: 12,
                    window: w1,
                    monitor_id: 0,
                    dominant_bg_bgra: None,
                    edge_bands: None::<SafeEdgeBands>,
                    interior_edge_density: 0.0,
                    content_hash: 0,
                    frame_ns: Some(t1),
                    capture_startup_us: None,
                    saw_transient: false,
                    exposed_cells: None,
                    readback_slot: None,
                    frame_seq: 1,
                    frame_token: 0,
                    newest_received_seq: 1,
                    client_paint_ms: None,
                    reason: HandoffReason::BoundsFallback,
                },
                None,
                t1,
            );
            assert!(
                !comp.try_launch_pending(&mut timeline, t1),
                "BoundsFallback without a staged texture must not release cold Grow early"
            );
            assert!(comp.has_pending_launch());
            comp.cancel_and_hide();
        }

        // 2. Undersized (127x64 for 128x64) surface must NOT release require_painted_growth!
        {
            let (mut comp, mut timeline, t0) = cold_growth_fixture(TransitionKind::MoveAndFollow);
            let w1 = WindowId(1);
            let t1 = t0 + 40_000_000;
            let short_frame = make_frame(&comp.dev.gpu, 12, w1, 127, 64);
            comp.on_capture_event(
                CaptureEvent::ProvisionalFrame {
                    generation: 12,
                    window: w1,
                    monitor_id: 0,
                    dominant_bg_bgra: None,
                    edge_bands: None::<SafeEdgeBands>,
                    interior_edge_density: 1.0,
                    content_hash: 7,
                    frame_ns: Some(t1),
                    frame_seq: 1,
                    frame_token: 1,
                    exposed_cells: Some(0),
                    readback_slot: None,
                },
                Some(short_frame),
                t1,
            );
            assert!(
                !comp.try_launch_pending(&mut timeline, t1),
                "127px frame for 128px destination must not release require_painted_growth"
            );
            assert!(comp.has_pending_launch());

            // 3. Complete 128x64 frame stages, then ReadinessRevoked must discard it and re-arm wait!
            let full_frame = make_frame(&comp.dev.gpu, 12, w1, 128, 64);
            comp.on_capture_event(
                CaptureEvent::FrameReady {
                    generation: 12,
                    window: w1,
                    monitor_id: 0,
                    dominant_bg_bgra: None,
                    edge_bands: None::<SafeEdgeBands>,
                    interior_edge_density: 1.0,
                    content_hash: 8,
                    frame_ns: Some(t1 + 10_000_000),
                    capture_startup_us: Some(50),
                    saw_transient: false,
                    exposed_cells: Some(0),
                    readback_slot: None,
                    frame_seq: 2,
                    frame_token: 2,
                    newest_received_seq: 2,
                    client_paint_ms: Some(10.0),
                    reason: HandoffReason::ValidatedFrame,
                },
                Some(full_frame),
                t1 + 10_000_000,
            );
            assert!(
                comp.pending_launch
                    .as_ref()
                    .unwrap()
                    .staged_surfaces
                    .contains_key(&(0, w1))
            );
            comp.on_capture_event(
                CaptureEvent::ReadinessRevoked {
                    generation: 12,
                    window: w1,
                    monitor_id: 0,
                    frame_seq: 3,
                    reason: RejectReason::DimensionsUnsettled,
                },
                None,
                t1 + 20_000_000,
            );
            let pending = comp.pending_launch.as_ref().unwrap();
            assert!(!pending.staged_surfaces.contains_key(&(0, w1)));
            assert!(pending.waiting_windows.contains(&(0, w1)));
            assert!(!comp.try_launch_pending(&mut timeline, t1 + 20_000_000));
            comp.cancel_and_hide();
        }
    }

    #[test]
    fn warm_growth_starts_immediately_and_cold_retarget_waits_for_its_own_pixels() {
        let area = Rect::new(0, 0, 2880, 1800);
        let display = super::tests::test_display("primary", true, area, 168, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, HybridCompositorConfig::default())
            .expect("compositor");

        let w1 = WindowId(1);
        let from = Rect::new(0, 0, 64, 64);
        let to = Rect::new(0, 0, 128, 64);
        let mut hwnds = HashMap::new();
        hwnds.insert(w1, 301);

        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            window_easing: crate::config::Easing::Glide,
            reflow_or_swap_ms: 200,
            ..crate::config::MotionSection::DEFAULT
        });

        // 1. Warm cache hit (cached_dest = true) skips transaction wait (0ms delay).
        let t0 = origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(
            1,
            t0,
            TransitionKind::ReflowOrSwap,
            &[TrackTarget {
                window: w1,
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: true,
            }],
        );
        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = 1;
            let mut node =
                WindowNode::new(w1, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
            node.attached_to_scene = true;
            node.was_uncloaked = true;
            node.shape = TileTransitionShape::Grow {
                cached_dest: true,
                is_divider: false,
            };
            node.authoritative = AuthoritativeContent::CachedDestination;
            node.start_pose = Pose::opaque(from);
            node.current_pose = Pose::opaque(from);
            node.end_pose = Pose::opaque(to);
            node.source_frame = from;
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: 1,
                now_ns: t0,
            });
            stage.nodes.insert(w1, node);
        }
        let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
        assert!(!comp.has_pending_launch());
        assert!(!timeline.is_deferred());
        // Warm cached_dest hits must not pay a redundant 1-refresh wait_for_resize_frame delay.
        assert_eq!(
            timeline.resize_timing().expect("timing").duration_ns,
            200_000_000
        );
        assert!(matches!(
            comp.stages[0].nodes[&w1].sm.state(),
            WindowCompositorState::Compositing { .. }
        ));
        comp.cancel_and_hide();
        timeline.cancel();

        // 2. A cold retarget cannot inherit readiness for the previous destination.
        let t1 = origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(
            2,
            t1,
            TransitionKind::ReflowOrSwap,
            &[TrackTarget {
                window: w1,
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: true,
            }],
        );
        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.active_generation = 2;
            let node = stage.nodes.get_mut(&w1).unwrap();
            node.attached_to_scene = true;
            node.was_uncloaked = true;
            node.shape = TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            };
            node.authoritative = AuthoritativeContent::SourceSnapshot;
            node.has_validated_gpu_surface = false;
            node.start_pose = Pose::opaque(from);
            node.current_pose = Pose::opaque(from);
            node.end_pose = Pose::opaque(to);
            node.source_frame = from;
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: 2,
                now_ns: t1,
            });
        }
        let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
        assert!(comp.has_pending_launch());
        assert!(timeline.is_deferred());

        // Retarget to generation 3 while still waiting.
        let t2 = t1 + 40_000_000;
        timeline.start_or_retarget(
            3,
            t2,
            TransitionKind::ReflowOrSwap,
            &[TrackTarget {
                window: w1,
                start: Pose::opaque(to),
                end: Pose::opaque(Rect::new(0, 0, 192, 64)),
                native_scale: true,
            }],
        );
        comp.pending_launch = None;
        {
            let stage = &mut comp.stages[0];
            stage.active_generation = 3;
            let node = stage.nodes.get_mut(&w1).unwrap();
            node.end_pose = Pose::opaque(Rect::new(0, 0, 192, 64));
            node.sm.apply(NodeEvent::Retarget {
                new_generation: 3,
                now_ns: t2,
                current_pose: Pose::opaque(from),
            });
        }
        let _ = comp.after_placement(&mut timeline, &hwnds, &[], |_, _, _, base| base);
        assert!(comp.has_pending_launch());
        assert!(timeline.is_deferred());
        assert!(matches!(
            comp.stages[0].nodes[&w1].sm.state(),
            WindowCompositorState::Preparing { generation: 3, .. }
        ));
        comp.cancel_and_hide();
    }

    #[cfg(test)]
    fn stage_exit_fixture(comp: &mut HybridCompositor, window: WindowId, rect: Rect) {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
        };

        let surface = Rc::new(unsafe {
            comp.dev
                .dcomp
                .CreateSurface(
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .unwrap()
        });
        let mut node =
            WindowNode::new(window, &comp.dev.gpu, &comp.dev.dcomp, 0.0, [0; 4]).unwrap();
        node.hwnd = 123;
        node.pid = 42;
        node.shape = TileTransitionShape::ConstantSize;
        node.end_pose = Pose::opaque(rect);
        node.current_pose = Pose::opaque(rect);
        node.source_frame = rect;
        node.configure_layers(
            &comp.dev.gpu,
            &comp.dev.dcomp,
            AuthoritativeContent::SourceSnapshot,
            Some(StillSource::GpuSurface(surface)),
            (rect.width, rect.height),
            96,
            96,
            true,
            None,
            None,
            None,
            [0; 4],
            false,
            comp.stages[0].area,
            Pose::opaque(rect),
            Pose::opaque(rect),
            rect,
        )
        .unwrap();
        comp.stages[0].nodes.insert(window, node);
    }

    #[test]
    fn cold_electron_close_runs_exit_once_and_waits_for_real_width() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
        };
        let area = Rect::new(0, 0, 1280, 720);
        let left = Rect::new(0, 0, 640, 720);
        let right = Rect::new(640, 0, 640, 720);
        let display = super::tests::test_display("primary", true, area, 96, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
        let survivor = WindowId(1);
        let exit = WindowId(2);
        stage_exit_fixture(&mut comp, survivor, left);
        stage_exit_fixture(&mut comp, exit, right);
        comp.last_transition_kind = TransitionKind::ReflowOrSwap;
        let stage = &mut comp.stages[0];
        stage.visible = true;
        stage.active_generation = 12;
        let start = origin.elapsed().as_nanos() as u64;
        let mut targets = Vec::new();
        for id in [exit, survivor] {
            let node = stage.nodes.get_mut(&id).unwrap();
            node.was_uncloaked = true;
            node.source_dpi = 96;
            if id == exit {
                node.hwnd = 0;
                node.shape = TileTransitionShape::PopOut;
                node.end_pose = Pose::exit_popout(right);
            } else {
                node.engine_hint = ClientEngineHint::ChromiumElectron;
                node.shape = TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                };
                node.end_pose = Pose::opaque(area);
            }
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: 12,
                now_ns: start,
            });
            targets.push(TrackTarget {
                window: id,
                start: node.start_pose,
                end: node.end_pose,
                native_scale: id == survivor,
            });
        }
        let mut timeline = MotionTimeline::with_capacity(2);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..Default::default()
        });
        timeline.start_or_retarget(12, start, TransitionKind::ReflowOrSwap, &targets);
        let probes = comp.after_placement(
            &mut timeline,
            &HashMap::from([(survivor, 123)]),
            &[],
            |_, _, _, base| base,
        );
        assert_eq!(probes.len(), 1);
        assert_eq!(probes[0].window, survivor);
        assert_eq!(probes[0].not_before_ns, 0);
        assert!(matches!(comp.stages[0].nodes[&exit].sm.state(),
            WindowCompositorState::Compositing { started_ns, deadline_ns, .. }
            if deadline_ns - started_ns == EXIT_DURATION_NS));
        // A real Electron capture reset to a blank surface at 328 ms.
        comp.present_frame(&mut timeline, start + 328_000_000, None);
        assert!(timeline.is_deferred() && comp.is_visible());
        assert!(!comp.stages[0].nodes.contains_key(&exit));
        assert_eq!(comp.stages[0].nodes[&survivor].current_pose.rect, left);
        let pending = comp.pending_launch.as_mut().unwrap();
        assert_eq!(pending.deadline_ns, start + ELECTRON_CLOSE_WAIT_NS);
        let surface = unsafe {
            comp.dev.dcomp.CreateSurface(
                1280,
                720,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
        }
        .unwrap();
        pending
            .staged_surfaces
            .insert((0, survivor), (Rc::new(surface), (1280, 720)));
        pending.waiting_windows.clear();
        let ready = pending.deadline_ns + 1_000_000;
        assert_eq!(
            timeline.scheduled_end_ms(),
            Some(pending.deadline_ns / 1_000_000)
        );
        assert!(comp.try_launch_pending(&mut timeline, ready));
        assert!(!comp.stages[0].nodes.contains_key(&exit));
        assert!(
            comp.stages[0].nodes[&survivor]
                .validated_ready_at_ns
                .is_none()
        );
        let expected_duration = crate::timeline::compressed_cold_close_duration_ns(
            260_000_000,
            ready.saturating_sub(start),
        );
        assert_eq!(
            timeline.resize_timing().unwrap().duration_ns,
            expected_duration
        );
        assert_eq!(
            timeline.scheduled_end_ms(),
            Some((ready + expected_duration) / 1_000_000)
        );
        comp.cancel_and_hide();
    }

    #[test]
    fn staged_exit_attaches_a_dead_hwnd_popout_and_purges_it_cleanly() {
        let area = Rect::new(0, 0, 640, 360);
        let display = super::tests::test_display("primary", true, area, 96, 60);
        let mut comp =
            HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
        let rect = Rect::new(0, 0, 320, 360);
        let window = WindowId(1);
        stage_exit_fixture(&mut comp, window, rect);

        let tile = crate::layout::TilePlacement {
            window,
            monitor: 0,
            workspace: 1,
            rect,
        };
        let handle = crate::model::HandleFingerprint { hwnd: 123, pid: 42 };
        assert!(
            !comp.stage_exit_source(&tile, crate::model::HandleFingerprint { pid: 43, ..handle })
        );
        assert!(comp.stages[0].nodes[&window].has_source_backing());
        assert!(comp.stage_exit_source(&tile, handle));
        assert_eq!(comp.pending_exits.len(), 1);
        assert!(!comp.stages[0].nodes[&window].has_source_backing());
        comp.remove_source(window, |_| {});
        assert!(!comp.stages[0].nodes.contains_key(&window));
        assert_eq!(comp.pending_exits.len(), 1);

        let target = TrackTarget {
            window,
            start: Pose::opaque(rect),
            end: Pose::exit_popout(rect),
            native_scale: false,
        };
        let now = Instant::now();
        let scale = comp.stages[0].scale;
        let other_hdr = SnapshotScale {
            hdr_white_level: if scale.hdr_white_level.is_some() {
                None
            } else {
                std::num::NonZeroU32::new(1500)
            },
            ..scale
        };
        assert!(!comp.pending_exits[0].matches(&target, 0, other_hdr, now));
        assert!(comp.pending_exits[0].matches(&target, 0, scale, now));
        assert!(!comp.pending_exits[0].matches(
            &target,
            0,
            SnapshotScale {
                dpi_x: 120,
                ..scale
            },
            now
        ));
        assert!(!comp.pending_exits[0].matches(
            &TrackTarget {
                window: WindowId(2),
                ..target
            },
            0,
            scale,
            now,
        ));

        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..crate::config::MotionSection::DEFAULT
        });
        let t0 = comp.origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(1, t0, TransitionKind::ReflowOrSwap, &[target]);
        assert!(comp.prepare_transition(
            &mut timeline,
            t0,
            None,
            &[target],
            &HashMap::new(),
            None,
            TransitionKind::ReflowOrSwap,
            false,
        ));
        assert!(comp.pending_exits.is_empty());
        let node = &comp.stages[0].nodes[&window];
        assert_eq!(node.hwnd, 0);
        assert_eq!(node.shape, TileTransitionShape::PopOut);
        assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
        assert!(node.has_source_backing());
        assert!(node.attached_to_scene);
        assert!(comp.stages[0].visible);

        let captures =
            comp.after_placement(&mut timeline, &HashMap::new(), &[], |_, _, _, base| base);
        assert!(captures.is_empty());
        assert!(matches!(
            comp.stages[0].nodes[&window].sm.state(),
            WindowCompositorState::Compositing { .. }
        ));
        comp.present_frame(&mut timeline, t0 + 300_000_000, None);
        assert!(!comp.stages[0].nodes.contains_key(&window));
        assert!(!comp.stages[0].visible);
        assert!(comp.pending_exits.is_empty());
        comp.cancel_and_hide();
    }

    #[test]
    fn mismatched_or_expired_pending_exit_skips_popout_without_a_placeholder() {
        let area = Rect::new(0, 0, 640, 360);
        let display = super::tests::test_display("primary", true, area, 96, 60);
        let mut comp =
            HybridCompositor::new(&[display], Instant::now(), Default::default()).unwrap();
        let rect = Rect::new(0, 0, 320, 360);
        let window = WindowId(1);
        stage_exit_fixture(&mut comp, window, rect);
        let tile = crate::layout::TilePlacement {
            window,
            monitor: 0,
            workspace: 1,
            rect,
        };
        let handle = crate::model::HandleFingerprint { hwnd: 123, pid: 42 };
        assert!(comp.stage_exit_source(&tile, handle));
        comp.remove_source(window, |_| {});

        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..crate::config::MotionSection::DEFAULT
        });
        let mismatched_rect = Rect::new(12, 0, 320, 360);
        let mismatched = TrackTarget {
            window,
            start: Pose::opaque(mismatched_rect),
            end: Pose::exit_popout(mismatched_rect),
            native_scale: false,
        };
        let t0 = comp.origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(1, t0, TransitionKind::ReflowOrSwap, &[mismatched]);
        assert!(!comp.prepare_transition(
            &mut timeline,
            t0,
            None,
            &[mismatched],
            &HashMap::new(),
            None,
            TransitionKind::ReflowOrSwap,
            false,
        ));
        assert!(comp.stages[0].nodes.is_empty());
        assert_eq!(comp.pending_exits.len(), 1);

        comp.pending_exits[0].captured_at -= PENDING_EXIT_TTL;
        comp.expire_departures();
        assert!(comp.pending_exits.is_empty());

        let matching = TrackTarget {
            window,
            start: Pose::opaque(rect),
            end: Pose::exit_popout(rect),
            native_scale: false,
        };
        timeline.start_or_retarget(2, t0 + 1, TransitionKind::ReflowOrSwap, &[matching]);
        assert!(!comp.prepare_transition(
            &mut timeline,
            t0 + 1,
            None,
            &[matching],
            &HashMap::new(),
            None,
            TransitionKind::ReflowOrSwap,
            false,
        ));
        assert!(comp.stages[0].nodes.is_empty());
        assert!(!comp.stages[0].visible);
        timeline.cancel();
        comp.cancel_and_hide();
    }

    #[test]
    fn workspace_slide_enrolls_resized_and_hidden_paint_windows_and_holds_until_validated() {
        let area = Rect::new(0, 0, 1280, 720);
        let third_a = Rect::new(0, 0, 420, 720);
        let half_a = Rect::new(0, 0, 640, 720);
        let half_b = Rect::new(640, 0, 640, 720);
        let display = super::tests::test_display("primary", true, area, 96, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
        let win_a = WindowId(1);
        let win_b = WindowId(2);
        let win_unchanged = WindowId(3);
        stage_exit_fixture(&mut comp, win_a, third_a);
        stage_exit_fixture(&mut comp, win_b, half_b);
        stage_exit_fixture(&mut comp, win_unchanged, half_a);

        // Window B already matches half_b bounds, but was marked pending_hidden_paint.
        comp.mark_pending_hidden_paint(&[win_b]);
        let start = origin.elapsed().as_nanos() as u64;
        let slide_dur = 165_000_000u64;
        {
            let stage = &mut comp.stages[0];
            stage.visible = true;
            stage.is_workspace_slide = true;
            stage.active_generation = 7;

            let node_a = stage.nodes.get_mut(&win_a).unwrap();
            node_a.source_frame = third_a;
            node_a.end_pose = Pose::opaque(half_a);
            node_a.shape = TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            };
            node_a.engine_hint = ClientEngineHint::ChromiumElectron;
            node_a.source_dpi = 96;
            node_a.sm.apply(NodeEvent::BeginPrepare {
                generation: 7,
                now_ns: start,
            });
            node_a.sm.apply(NodeEvent::CommitMotion {
                generation: 7,
                started_ns: start,
                deadline_ns: start + slide_dur,
            });

            let node_b = stage.nodes.get_mut(&win_b).unwrap();
            node_b.source_frame = half_b;
            node_b.end_pose = Pose::opaque(half_b);
            node_b.shape = TileTransitionShape::ConstantSize;
            node_b.engine_hint = ClientEngineHint::ChromiumElectron;
            node_b.source_dpi = 96;
            node_b.sm.apply(NodeEvent::BeginPrepare {
                generation: 7,
                now_ns: start,
            });
            node_b.sm.apply(NodeEvent::CommitMotion {
                generation: 7,
                started_ns: start,
                deadline_ns: start + slide_dur,
            });

            let node_c = stage.nodes.get_mut(&win_unchanged).unwrap();
            node_c.source_frame = half_a;
            node_c.end_pose = Pose::opaque(half_a);
            node_c.shape = TileTransitionShape::ConstantSize;
            node_c.source_dpi = 96;
            node_c.sm.apply(NodeEvent::BeginPrepare {
                generation: 7,
                now_ns: start,
            });
            node_c.sm.apply(NodeEvent::CommitMotion {
                generation: 7,
                started_ns: start,
                deadline_ns: start + slide_dur,
            });
        }

        let mut timeline = MotionTimeline::with_capacity(3);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            workspace_switch_ms: 165,
            ..Default::default()
        });
        let tracks = [
            TrackTarget {
                window: win_a,
                start: Pose::opaque(half_a).shifted(1280, 0),
                end: Pose::opaque(half_a),
                native_scale: false,
            },
            TrackTarget {
                window: win_b,
                start: Pose::opaque(half_b).shifted(1280, 0),
                end: Pose::opaque(half_b),
                native_scale: false,
            },
            TrackTarget {
                window: win_unchanged,
                start: Pose::opaque(half_a).shifted(1280, 0),
                end: Pose::opaque(half_a),
                native_scale: false,
            },
        ];
        timeline.start_or_retarget(7, start, TransitionKind::WorkspaceSwitch, &tracks);

        let hwnds = HashMap::from([(win_a, 101), (win_b, 102), (win_unchanged, 103)]);
        let targets =
            comp.after_placement_workspace(area, &timeline, &hwnds, &[], |_, _, _, base| base);
        // Only the resized (win_a) and pending-hidden-paint (win_b) windows enroll.
        assert_eq!(targets.len(), 2);
        assert!(
            targets
                .iter()
                .any(|t| t.window == win_a && t.was_uncloaked_resize)
        );
        assert!(
            targets
                .iter()
                .any(|t| t.window == win_b && t.was_uncloaked_resize)
        );
        assert!(!targets.iter().any(|t| t.window == win_unchanged));
        assert!(comp.stages[0].nodes[&win_a].plan.is_some());
        assert!(comp.stages[0].nodes[&win_b].plan.is_some());
        assert!(comp.stages[0].nodes[&win_unchanged].plan.is_none());

        // Reaching slide end holds the stage covered in WaitingForNativeFrame.
        let end_ns = start + slide_dur + 5_000_000;
        comp.present_frame(&mut timeline, end_ns, Some(area));
        assert!(comp.stages[0].visible);
        assert!(comp.has_post_slide_hold());
        assert!(matches!(
            comp.stages[0].nodes[&win_a].sm.state(),
            WindowCompositorState::WaitingForNativeFrame { .. }
        ));
        assert!(matches!(
            comp.stages[0].nodes[&win_b].sm.state(),
            WindowCompositorState::WaitingForNativeFrame { .. }
        ));
        assert!(comp.pending_hidden_paint.contains(&win_b));

        // Stale FrameReady from an older generation must NOT clear pending_hidden_paint.
        comp.on_capture_event(
            CaptureEvent::FrameReady {
                generation: 6,
                window: win_b,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 12.0,
                content_hash: 98,
                frame_ns: Some(end_ns),
                capture_startup_us: None,
                saw_transient: false,
                exposed_cells: Some(60),
                readback_slot: None,
                frame_seq: 1,
                frame_token: 0,
                newest_received_seq: 1,
                client_paint_ms: Some(120.0),
                reason: HandoffReason::ValidatedFrame,
            },
            None,
            end_ns,
        );
        assert!(comp.pending_hidden_paint.contains(&win_b));

        // Validating win_a and win_b clears pending_hidden_paint and allows retirement.
        let ready_ns = end_ns + 40_000_000;
        for w in [win_a, win_b] {
            comp.on_capture_event(
                CaptureEvent::FrameReady {
                    generation: 7,
                    window: w,
                    monitor_id: 0,
                    dominant_bg_bgra: None,
                    edge_bands: None,
                    interior_edge_density: 12.0,
                    content_hash: 99,
                    frame_ns: Some(ready_ns),
                    capture_startup_us: None,
                    saw_transient: false,
                    exposed_cells: Some(60),
                    readback_slot: None,
                    frame_seq: 1,
                    frame_token: 0,
                    newest_received_seq: 1,
                    client_paint_ms: Some(120.0),
                    reason: HandoffReason::ValidatedFrame,
                },
                None,
                ready_ns,
            );
        }
        assert!(!comp.pending_hidden_paint.contains(&win_b));
        comp.tick_post_slide_hold(ready_ns + 20_000_000);
        assert!(!comp.has_post_slide_hold());
        assert!(!comp.stages[0].visible);
        comp.cancel_and_hide();
    }

    #[test]
    fn on_windows_hidden_tracks_unvalidated_growing_windows_for_next_reveal() {
        let area = Rect::new(0, 0, 1280, 720);
        let half = Rect::new(0, 0, 640, 720);
        let display = super::tests::test_display("primary", true, area, 96, 120);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
        let win = WindowId(1);
        stage_exit_fixture(&mut comp, win, half);
        {
            let node = comp.stages[0].nodes.get_mut(&win).unwrap();
            node.shape = TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            };
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: 1,
                now_ns: 0,
            });
        }
        comp.on_windows_hidden(&[win]);
        assert!(comp.pending_hidden_paint.contains(&win));
        comp.remove_source(win, |_| {});
        assert!(!comp.pending_hidden_paint.contains(&win));
        comp.cancel_and_hide();
    }

    #[test]
    fn interrupted_close_popout_starts_from_visible_mid_slide_pose() {
        let area = Rect::new(0, 0, 1280, 720);
        let dest = Rect::new(640, 0, 640, 720);
        let mid_slide = Pose::opaque(Rect::new(320, 0, 640, 720));
        let display = super::tests::test_display("primary", true, area, 96, 60);
        let origin = Instant::now();
        let mut comp = HybridCompositor::new(&[display], origin, Default::default()).unwrap();
        let window = WindowId(1);
        stage_exit_fixture(&mut comp, window, dest);
        {
            let node = comp.stages[0].nodes.get_mut(&window).unwrap();
            node.sm.apply(NodeEvent::BeginPrepare {
                generation: 1,
                now_ns: 0,
            });
            node.current_pose = mid_slide;
        }
        let tile = crate::layout::TilePlacement {
            window,
            monitor: 0,
            workspace: 1,
            rect: dest,
        };
        let handle = crate::model::HandleFingerprint { hwnd: 123, pid: 42 };
        assert!(comp.stage_exit_source(&tile, handle));
        comp.remove_source(window, |_| {});

        // Close reflow builds its track from the model rect (`dest`), while the
        // PopOut must start from the visible `mid_slide` pose.
        let target = TrackTarget {
            window,
            start: Pose::opaque(dest),
            end: Pose::exit_popout(dest),
            native_scale: false,
        };
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..Default::default()
        });
        let t0 = comp.origin.elapsed().as_nanos() as u64;
        timeline.start_or_retarget(2, t0, TransitionKind::ReflowOrSwap, &[target]);
        assert!(comp.prepare_transition(
            &mut timeline,
            t0,
            None,
            &[target],
            &HashMap::new(),
            None,
            TransitionKind::ReflowOrSwap,
            false,
        ));
        let node = &comp.stages[0].nodes[&window];
        assert_eq!(node.start_pose, mid_slide);
        assert_eq!(node.end_pose, Pose::exit_popout(mid_slide.rect));
        comp.cancel_and_hide();
    }
}

#[cfg(windows)]
pub use win_scene::{
    HybridCompositor, HybridCompositorConfig, MAX_TRANSACTION_WAIT_NS, parse_hex_bgra,
    query_window_title_hash,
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
    fn content_invalidation_schedules_one_idle_warm_without_followup_input() {
        let origin = Instant::now();
        let display = test_display("primary", true, Rect::new(0, 0, 640, 480), 96, 60);
        let mut compositor =
            HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
        compositor.invalidate_user_content(WindowId(1));
        let now = origin.elapsed().as_nanos() as u64;
        assert!(!compositor.cache_warm_due(now));
        assert!(compositor.cache_warm_due(now + 800_000_000));
        compositor.build_warm_cache_targets(&[], now + 800_000_000);
        assert!(!compositor.cache_warm_due(now + 900_000_000));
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

    #[test]
    fn same_monitor_reversal_detects_opposite_resize_directions() {
        use crate::timeline::{Pose, TrackTarget};

        let split = Rect::new(0, 0, 1354, 1736);
        let full = Rect::new(0, 0, 2729, 1736);
        let row = Rect::new(0, 0, 2729, 858);
        let prev = vec![(WindowId(1), split, full)];

        // Full -> Split reverses Split -> Full.
        assert!(win_scene::detect_same_monitor_reversal(
            &prev,
            &[TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(full),
                end: Pose::opaque(split),
                native_scale: true,
            }]
        ));
        // Columns -> Rows -> Columns reverses both axes.
        assert!(win_scene::detect_same_monitor_reversal(
            &[(WindowId(1), split, row)],
            &[TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(row),
                end: Pose::opaque(split),
                native_scale: true,
            }]
        ));
        // Constant-size move or unrelated window is not a reversal.
        assert!(!win_scene::detect_same_monitor_reversal(
            &prev,
            &[TrackTarget {
                window: WindowId(1),
                start: Pose::opaque(full),
                end: Pose::opaque(full),
                native_scale: true,
            }]
        ));
        assert!(!win_scene::detect_same_monitor_reversal(
            &prev,
            &[TrackTarget {
                window: WindowId(2),
                start: Pose::opaque(full),
                end: Pose::opaque(split),
                native_scale: true,
            }]
        ));
    }
}

//! MotionWM Hybrid GPU Compositor.
//!
//! Coordinates persistent DirectComposition visual nodes, immutable-while-displayed
//! D3D11/WGC GPU texture snapshots, GPU compute-shader frame validation, adaptive
//! per-application repaint protection, continuous retargeting, and synchronized
//! native handoff.

pub mod capture;
#[cfg(windows)]
mod color;
pub mod diagnostics;
mod edge_fill;
pub mod handoff;
pub mod scene;
pub mod scheduler;
pub mod state;
pub mod texture_pool;
pub mod validation;
pub mod window_node;

#[cfg(windows)]
mod active {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};
    use std::time::Instant;

    use crate::config::{MotionConfig, RendererMode};
    use crate::displays::DisplayInfo;

    use crate::layout::{Rect, WindowId};
    use crate::render::compositor::capture::{
        CaptureEvent, CapturePoolConfig, HybridCaptureManager,
    };
    use crate::render::compositor::scene::{
        Board, CutOff, Hit, HybridCompositor, HybridCompositorConfig, Occasion, parse_hex_bgra,
    };
    use crate::render::compositor::texture_pool::TexturePoolConfig;
    use crate::render::overlay::OverlayPresenter;
    use crate::render::readiness::{RedrawProbe, RedrawReady};
    use crate::timeline::{MotionTimeline, TrackTarget, TransitionKind};

    fn diagnostics_enabled(config: &MotionConfig) -> bool {
        config.motion.diagnostics
            || std::env::var_os("MOTIONWM_DIAGNOSTICS").is_some_and(|v| v != "0" && !v.is_empty())
    }

    /// A test must not touch the user's files.
    fn data_file(name: &str) -> Option<PathBuf> {
        let data = std::env::var_os("LOCALAPPDATA").filter(|_| !cfg!(test))?;
        Some(PathBuf::from(data).join("MotionWM").join(name))
    }

    /// The tray starts the engine without a console, so the numbers also go to a file.
    fn log_diagnostics(compositor: &mut HybridCompositor, config: &MotionConfig) {
        if diagnostics_enabled(config)
            && let Some(file) = data_file("motion.log")
        {
            compositor.log_diagnostics(&file);
        }
    }

    /// Graphics memory is usually the same as the memory of the PC, so a small one gets fewer
    /// pictures of its windows.
    fn picture_budget_mb(config: &MotionConfig) -> u32 {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        config.motion.gpu_memory_budget_mb.unwrap_or_else(|| {
            let mut status = MEMORYSTATUSEX {
                dwLength: size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            let known = unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok();
            let percent = status.ullTotalPhys / (100 * 1024 * 1024);
            if known {
                percent.clamp(64, 160) as u32
            } else {
                64
            }
        })
    }

    fn hybrid_compositor_config(config: &MotionConfig) -> HybridCompositorConfig {
        let defaults = HybridCompositorConfig::default();
        let focused_border_bgra = match config.appearance.active_border_hex(true, false) {
            Some(hex) => parse_hex_bgra(hex, defaults.focused_border_bgra),
            None => [0, 0, 0, 0],
        };
        let unfocused_border_bgra = match config.appearance.active_border_hex(false, false) {
            Some(hex) => parse_hex_bgra(hex, defaults.unfocused_border_bgra),
            None => [0, 0, 0, 0],
        };
        let stacked_focused_border_bgra = match config.appearance.active_border_hex(true, true) {
            Some(hex) => parse_hex_bgra(hex, focused_border_bgra),
            None => [0, 0, 0, 0],
        };
        let stacked_unfocused_border_bgra = match config.appearance.active_border_hex(false, true) {
            Some(hex) => parse_hex_bgra(hex, unfocused_border_bgra),
            None => [0, 0, 0, 0],
        };
        let overview_workspace_border_bgra = match config.overview.effective_workspace_border_hex()
        {
            Some(hex) => {
                let [b, g, r, _] = parse_hex_bgra(hex, [0xFF, 0xFF, 0xFF, 0xFF]);
                let alpha =
                    ((u16::from(config.overview.workspace_border_opacity) * 255 + 50) / 100) as u8;
                [b, g, r, alpha]
            }
            None => [0, 0, 0, 0],
        };
        HybridCompositorConfig {
            gpu_surface_cache: config.motion.gpu_surface_cache,
            rounded_corners: config.appearance.rounded_corners,
            border_radius_logical_px: config.appearance.effective_border_radius_logical_px(),
            focused_border_bgra,
            unfocused_border_bgra,
            stacked_focused_border_bgra,
            stacked_unfocused_border_bgra,
            overview_focused_border_width: config
                .overview
                .effective_focused_border_width_logical_px(&config.appearance),
            overview_workspace_border_width: config.overview.workspace_border_width,
            overview_workspace_border_bgra,
            overview_background_blur: config.overview.background_blur,
            overview_background_blur_radius: config.overview.background_blur_radius,
            overview_show_workspace_names: config.overview.show_workspace_names,
            focused_opacity: config.appearance.focused_opacity,
            unfocused_opacity: config.appearance.unfocused_opacity,
            adaptive_repaint_protection: config.motion.adaptive_repaint_protection,
            pool: TexturePoolConfig {
                max_surfaces: config.motion.max_cached_surfaces,
                max_bytes: picture_budget_mb(config) as usize * 1024 * 1024,
                max_variants_per_window: config.motion.max_variants_per_window,
                ..TexturePoolConfig::default()
            },
            diagnostics: diagnostics_enabled(config),
        }
    }

    fn capture_pool_config(config: &MotionConfig) -> CapturePoolConfig {
        CapturePoolConfig {
            max_warm_sessions: 2,
            warm_retention_ms: config.motion.capture_retention_ms,
        }
    }

    fn notify_committed_handoffs(
        compositor: &mut HybridCompositor,
        capture: &HybridCaptureManager,
    ) {
        let handoffs = compositor.take_committed_handoffs();
        #[cfg(test)]
        let (handoffs, capture) = tests::observe(handoffs, capture);
        for (generation, window, monitor) in handoffs {
            capture.notify_handoff_committed(generation, window, monitor);
        }
    }

    /// Unified presenter abstracting `hybrid`, `legacy`, and `native` renderer modes
    /// with live hot-reload switching and safe automatic fallback.
    pub enum ActiveRenderer {
        Native {
            origin: Instant,
            wake: Arc<dyn Fn() + Send + Sync>,
        },
        Legacy {
            origin: Instant,
            wake: Arc<dyn Fn() + Send + Sync>,
            overlays: Box<OverlayPresenter>,
            redraw_probe: RedrawProbe,
            ready_rx: Receiver<RedrawReady>,
        },
        Hybrid {
            origin: Instant,
            wake: Arc<dyn Fn() + Send + Sync>,
            compositor: Box<HybridCompositor>,
            capture: HybridCaptureManager,
            event_rx: Receiver<CaptureEvent>,
        },
    }

    impl ActiveRenderer {
        pub fn new(
            displays: &[DisplayInfo],
            origin: Instant,
            config: &MotionConfig,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            match config.motion.effective_renderer() {
                RendererMode::Native => Self::Native { origin, wake },
                RendererMode::Legacy => Self::build_legacy(displays, origin, config, wake),
                RendererMode::Hybrid => {
                    match Self::try_build_hybrid(displays, origin, config, Arc::clone(&wake)) {
                        Ok(renderer) => renderer,
                        Err(err) => {
                            eprintln!(
                                "MotionWM hybrid compositor unavailable ({err}); falling back to legacy renderer"
                            );
                            Self::build_legacy(displays, origin, config, wake)
                        }
                    }
                }
            }
        }

        fn build_legacy(
            displays: &[DisplayInfo],
            origin: Instant,
            config: &MotionConfig,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            let overlays = OverlayPresenter::new(
                displays,
                origin,
                config.motion.uses_compositor_slides(),
                config.motion.gpu_surface_cache,
                config.appearance.rounded_corners,
            );
            let (ready_tx, ready_rx) = mpsc::channel::<RedrawReady>();
            let wake_cb = Arc::clone(&wake);
            let redraw_probe =
                RedrawProbe::spawn_with_gpu(origin, overlays.gpu_context(), move |ready| {
                    let _ = ready_tx.send(ready);
                    wake_cb();
                });
            Self::Legacy {
                origin,
                wake,
                overlays: Box::new(overlays),
                redraw_probe,
                ready_rx,
            }
        }

        fn try_build_hybrid(
            displays: &[DisplayInfo],
            origin: Instant,
            config: &MotionConfig,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> windows::core::Result<Self> {
            let comp_cfg = hybrid_compositor_config(config);
            let mut compositor = HybridCompositor::new(displays, origin, comp_cfg)?;
            log_diagnostics(&mut compositor, config);
            if let Some(file) = data_file("app-colors.json") {
                compositor.keep_app_colors(&file);
            }
            let (event_tx, event_rx) = mpsc::channel::<CaptureEvent>();
            let wake_cb = Arc::clone(&wake);
            let capture = HybridCaptureManager::spawn(
                origin,
                Some(compositor.gpu_context()),
                capture_pool_config(config),
                move |event| {
                    let _ = event_tx.send(event);
                    wake_cb();
                },
            );
            Ok(Self::Hybrid {
                origin,
                wake,
                compositor: Box::new(compositor),
                capture,
                event_rx,
            })
        }

        pub fn mode(&self) -> RendererMode {
            match self {
                Self::Native { .. } => RendererMode::Native,
                Self::Legacy { .. } => RendererMode::Legacy,
                Self::Hybrid { .. } => RendererMode::Hybrid,
            }
        }

        /// Reconfigures in place or switches renderer backend cleanly on config reload.
        pub fn reconfigure_or_switch(&mut self, displays: &[DisplayInfo], config: &MotionConfig) {
            let desired = config.motion.effective_renderer();
            if self.mode() != desired {
                self.cancel_and_hide();
                self.clear_capture();
                let (origin, wake) = match self {
                    Self::Native { origin, wake }
                    | Self::Legacy { origin, wake, .. }
                    | Self::Hybrid { origin, wake, .. } => (*origin, Arc::clone(wake)),
                };
                *self = Self::new(displays, origin, config, wake);
                return;
            }
            match self {
                Self::Native { .. } => {}
                Self::Legacy { overlays, .. } => {
                    overlays.set_compositor_slides(config.motion.uses_compositor_slides());
                    overlays.set_gpu_surface_cache(config.motion.gpu_surface_cache);
                    overlays.set_rounded_corners(config.appearance.rounded_corners);
                }
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    compositor.reconfigure(hybrid_compositor_config(config));
                    log_diagnostics(compositor, config);
                    capture.reconfigure(capture_pool_config(config));
                }
            }
        }

        pub fn rebuild(&mut self, displays: &[DisplayInfo], config: &MotionConfig) {
            match self {
                Self::Native { .. } => {}
                // It can stand in for the other one, which may work again.
                Self::Legacy { origin, wake, .. } => {
                    let (origin, wake) = (*origin, Arc::clone(wake));
                    *self = Self::new(displays, origin, config, wake);
                }
                Self::Hybrid {
                    origin,
                    wake,
                    compositor,
                    capture,
                    event_rx,
                } => {
                    capture.clear();
                    match compositor.rebuild(displays) {
                        Ok(false) => {}
                        Ok(true) => {
                            // Recreate the capture worker and event channel on the replacement D3D11
                            // device so capture textures and compositor surfaces never span devices
                            // and queued frames from the retired device are discarded cleanly.
                            let (new_tx, new_rx) = mpsc::channel::<CaptureEvent>();
                            let wake_cb = Arc::clone(wake);
                            *capture = HybridCaptureManager::spawn(
                                *origin,
                                Some(compositor.gpu_context()),
                                capture_pool_config(config),
                                move |event| {
                                    let _ = new_tx.send(event);
                                    wake_cb();
                                },
                            );
                            *event_rx = new_rx;
                        }
                        Err(err) => {
                            eprintln!(
                                "MotionWM hybrid rebuild failed ({err}); falling back to legacy renderer"
                            );
                            let (orig, wk) = (*origin, Arc::clone(wake));
                            *self = Self::build_legacy(displays, orig, config, wk);
                        }
                    }
                }
            }
        }

        /// See [`HybridCompositor::has_lost_device`].
        pub fn has_lost_device(&self) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.has_lost_device())
        }

        /// See [`HybridCompositor::renew_wallpapers`].
        pub fn renew_wallpapers(&mut self) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.renew_wallpapers();
            }
        }

        /// Whether this is the renderer that the user wants, on the graphics card in use.
        pub fn is_current(&self, config: &MotionConfig) -> bool {
            self.mode() == config.motion.effective_renderer()
                && match self {
                    Self::Hybrid { compositor, .. } => compositor.has_current_device(),
                    Self::Native { .. } | Self::Legacy { .. } => true,
                }
        }

        pub fn is_visible(&self) -> bool {
            match self {
                Self::Native { .. } => false,
                Self::Legacy { overlays, .. } => overlays.is_visible(),
                Self::Hybrid { compositor, .. } => compositor.is_visible(),
            }
        }

        pub fn is_actively_visible(&self) -> bool {
            match self {
                Self::Native { .. } => false,
                Self::Legacy { overlays, .. } => overlays.is_visible(),
                Self::Hybrid { compositor, .. } => compositor.is_actively_visible(),
            }
        }

        pub fn can_warm_cache(&self) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.can_warm_cache())
        }

        /// Whether tiles stay on screen after their motion.
        pub fn has_post_slide_hold(&self) -> bool {
            match self {
                Self::Native { .. } => false,
                Self::Legacy { overlays, .. } => overlays.has_post_slide_hold(),
                Self::Hybrid {
                    compositor, origin, ..
                } => {
                    let now_ns = origin.elapsed().as_nanos() as u64;
                    compositor.has_post_slide_hold() || compositor.has_landed_tiles(now_ns)
                }
            }
        }

        pub fn has_active_validation_plans(&self) -> bool {
            match self {
                Self::Native { .. } => false,
                Self::Legacy { overlays, .. } => overlays.has_post_slide_hold(),
                Self::Hybrid { compositor, .. } => compositor.has_active_validation_plans(),
            }
        }

        /// Puts an overlay above a display that shows the windows there as they are, so that
        /// a new one can open behind it, including windows that are `away` (such as a strip
        /// column cut off at an edge). Returns false if that is not possible.
        pub fn stand_by(
            &mut self,
            area: Rect,
            windows: &[(WindowId, isize, Rect)],
            away: &[(WindowId, isize, Option<Rect>)],
            focused: Option<WindowId>,
            now_ns: u64,
            until_ns: u64,
        ) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return false;
            };
            compositor.stand_by(area, windows, away, focused, now_ns)
                && compositor.raise_stand_by(area, until_ns)
        }

        /// Builds the tiles of the windows on a display as they are, for a motion that may
        /// come soon, and of those that are `away` on other workspaces or outside of the
        /// display. Nobody sees them until then.
        pub fn get_ready(
            &mut self,
            area: Rect,
            windows: &[(WindowId, isize, Rect)],
            away: &[(WindowId, isize, Option<Rect>)],
            focused: Option<WindowId>,
            now_ns: u64,
        ) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return false;
            };
            compositor.stand_by(area, windows, away, focused, now_ns)
        }

        /// Keeps that overlay for longer.
        pub fn extend_stand_by(&mut self, area: Rect, until_ns: u64) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.raise_stand_by(area, until_ns);
            }
        }

        /// Whether the overlay lies above this display.
        pub fn covers(&self, area: Rect) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.covers(area))
        }

        /// An app has made this window. Windows will zoom it in when it shows up, or not.
        pub fn expect_window(&mut self, hwnd: isize, zooms: bool, now_ns: u64) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.expect_window(hwnd, zooms, now_ns);
            }
        }

        /// Shows pictures of the windows that are cut off at the edge of a display, below all
        /// `tiles`.
        pub fn show_cut_offs(&mut self, wanted: &[CutOff], tiles: &[isize]) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.show_cut_offs(wanted, tiles);
            }
        }

        /// See [`HybridCompositor::open_overview`].
        pub fn open_overview(&mut self, boards: &[Board], duration_ns: u64) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return false;
            };
            compositor.open_overview(boards, duration_ns)
        }

        /// See [`HybridCompositor::follow_overview`].
        pub fn follow_overview(&mut self, boards: &[Board], duration_ns: u64) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.follow_overview(boards, duration_ns);
            }
        }

        /// See [`HybridCompositor::close_overview`].
        pub fn close_overview(&mut self, duration_ns: u64) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.close_overview(duration_ns);
            }
        }

        /// See [`HybridCompositor::tick_overview`].
        pub fn tick_overview(&mut self) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return false;
            };
            compositor.tick_overview()
        }

        /// See [`HybridCompositor::is_overview_back`].
        pub fn is_overview_back(&self) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return true;
            };
            compositor.is_overview_back()
        }

        /// See [`HybridCompositor::is_overview_unseen`].
        pub fn is_overview_unseen(&self) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.is_overview_unseen())
        }

        /// See [`HybridCompositor::drop_overview`].
        pub fn drop_overview(&mut self) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.drop_overview();
            }
        }

        /// See [`HybridCompositor::hit_overview`].
        pub fn hit_overview(&self, at: (i32, i32)) -> Option<Hit> {
            let Self::Hybrid { compositor, .. } = self else {
                return None;
            };
            compositor.hit_overview(at)
        }

        /// See [`HybridCompositor::overview_pane_rects`].
        pub fn overview_pane_rects(&self) -> Vec<(WindowId, Rect, u8, Rect)> {
            let Self::Hybrid { compositor, .. } = self else {
                return Vec::new();
            };
            compositor.overview_pane_rects()
        }

        /// See [`HybridCompositor::set_overview_jump_badges`].
        pub fn set_overview_jump_badges(
            &mut self,
            badges: &[crate::input::labels::JumpBadge],
            accent_rgb: [u8; 3],
            dark_theme: bool,
        ) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return false;
            };
            compositor.set_overview_jump_badges(badges, accent_rgb, dark_theme)
        }

        /// See [`HybridCompositor::clear_overview_jump_badges`].
        pub fn clear_overview_jump_badges(&mut self) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.clear_overview_jump_badges();
            }
        }

        /// Renders the live DirectComposition App Switcher when Hybrid compositor is active.
        #[allow(clippy::too_many_arguments)]
        pub fn show_switcher(
            &mut self,
            layout: &crate::switcher::SwitcherLayout,
            model: &crate::switcher::SwitcherModel,
            dpi: u32,
            show_thumbnails: bool,
            accent_rgb: [u8; 3],
            dark_theme: bool,
            icons: &mut crate::win32::overlay_paint::IconCache,
        ) -> bool {
            let Self::Hybrid { compositor, .. } = self else {
                return false;
            };
            compositor.show_switcher(
                layout,
                model,
                dpi,
                show_thumbnails,
                accent_rgb,
                dark_theme,
                icons,
            )
        }

        pub fn hide_switcher(&mut self) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.hide_switcher();
            }
        }

        pub fn is_switcher_visible(&self) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.is_switcher_visible())
        }

        /// See [`HybridCompositor::cover`].
        pub fn cover(&mut self, places: &[(Rect, Rect)]) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.cover(places);
            }
        }

        pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.set_visible_windows(visible);
            }
        }

        pub fn set_stacked_windows(&mut self, stacked: std::collections::HashSet<WindowId>) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.set_stacked_windows(stacked);
            }
        }

        pub fn invalidate_user_content(&mut self, window: WindowId) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.invalidate_user_content(window);
            }
        }

        pub fn warm_visible_windows(
            &mut self,
            visible: &[(WindowId, isize, Rect)],
            now_ns: u64,
            occasion: Occasion,
        ) {
            if let Self::Hybrid {
                compositor,
                capture,
                ..
            } = self
            {
                let targets = compositor.build_warm_cache_targets(visible, now_ns, occasion);
                if !targets.is_empty() {
                    capture.warm_cache(targets);
                }
            }
        }

        /// Whether a motion of these windows would have to wait for Windows.
        pub fn lacks_pictures(&self, visible: &[(WindowId, isize, Rect)]) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.lacks_pictures(visible))
        }

        pub fn sync_composed(
            &mut self,
            area: Option<Rect>,
            timeline: &mut MotionTimeline,
            now_ns: u64,
        ) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { overlays, .. } => overlays.sync_composed(area, timeline, now_ns),
                Self::Hybrid { compositor, .. } => compositor.sync_composed(area, timeline, now_ns),
            }
        }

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
            match self {
                Self::Native { .. } => false,
                Self::Legacy { overlays, .. } => overlays.prepare_transition(
                    timeline,
                    now_ns,
                    workspace_area,
                    targets,
                    hwnd_by_window,
                    divider,
                ),
                Self::Hybrid { compositor, .. } => compositor.prepare_transition(
                    timeline,
                    now_ns,
                    workspace_area,
                    targets,
                    hwnd_by_window,
                    focused_window,
                    kind,
                    divider,
                ),
            }
        }

        pub fn after_placement(
            &mut self,
            generation: u64,
            timeline: &mut MotionTimeline,
            workspace_area: Option<Rect>,
            hwnd_by_window: &HashMap<WindowId, isize>,
            hidden_windows: &[WindowId],
            waiting: &[WindowId],
        ) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy {
                    overlays,
                    redraw_probe,
                    ..
                } => {
                    if workspace_area.is_some() {
                        redraw_probe.finish();
                        return;
                    }
                    let mut probe_targets = overlays.after_placement(timeline, hwnd_by_window);
                    probe_targets.retain(|t| !hidden_windows.contains(&t.window));
                    if !probe_targets.is_empty() {
                        redraw_probe.track(generation, probe_targets);
                    } else {
                        redraw_probe.finish();
                    }
                }
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    let mut capture_targets = if let Some(area) = workspace_area {
                        compositor.after_placement_workspace(
                            area,
                            timeline,
                            hwnd_by_window,
                            hidden_windows,
                            |pid, category, engine_hint, base| {
                                capture.set_client_engine_hint(pid, engine_hint);
                                capture.category_adaptive_extra_ns(pid, category, base)
                            },
                        )
                    } else {
                        compositor.after_placement(
                            timeline,
                            hwnd_by_window,
                            hidden_windows,
                            waiting,
                            |pid, category, engine_hint, base| {
                                capture.set_client_engine_hint(pid, engine_hint);
                                capture.category_adaptive_extra_ns(pid, category, base)
                            },
                        )
                    };
                    capture_targets.retain(|t| !hidden_windows.contains(&t.window));
                    if !waiting.is_empty() {
                        // Their apps still paint what they got before.
                        capture.track_windows(generation, capture_targets);
                    } else if !capture_targets.is_empty() {
                        if workspace_area.is_some() {
                            capture.track_monitor(
                                generation,
                                capture_targets[0].monitor_id,
                                capture_targets,
                            );
                        } else if compositor.runs_elsewhere(generation) {
                            while let Some(monitor) = capture_targets.last().map(|t| t.monitor_id) {
                                let here = capture_targets
                                    .extract_if(.., |t| t.monitor_id == monitor)
                                    .collect();
                                capture.track_monitor(generation, monitor, here);
                            }
                        } else {
                            capture.track(generation, capture_targets);
                        }
                    } else if workspace_area.is_none() && !compositor.runs_elsewhere(generation)
                        || !compositor.has_active_validation_plans()
                    {
                        capture.finish();
                    }
                    compositor.update_capture_session_count(capture.active_session_count());
                }
            }
        }

        /// See [`HybridCompositor::release_key`].
        pub fn release_key(&mut self) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.release_key();
            }
        }

        /// See [`HybridCompositor::busy_windows`].
        pub fn busy_windows(&self, now_ns: u64) -> Vec<WindowId> {
            match self {
                Self::Hybrid { compositor, .. } => compositor.busy_windows(now_ns),
                Self::Native { .. } | Self::Legacy { .. } => Vec::new(),
            }
        }

        /// See [`HybridCompositor::after_late_placement`].
        pub fn after_late_placement(
            &mut self,
            generation: u64,
            hwnd_by_window: &HashMap<WindowId, isize>,
            placed: &[WindowId],
        ) {
            if let Self::Hybrid {
                compositor,
                capture,
                ..
            } = self
            {
                let targets = compositor.after_late_placement(generation, hwnd_by_window, placed);
                capture.track_windows(generation, targets);
                compositor.update_capture_session_count(capture.active_session_count());
            }
        }

        /// Drains asynchronous frame-readiness events from the background capture worker.
        /// Returns `true` if at least one event was processed.
        pub fn drain_capture_events(&mut self) -> bool {
            match self {
                Self::Native { .. } => false,
                Self::Legacy {
                    origin,
                    overlays,
                    redraw_probe,
                    ready_rx,
                    ..
                } => {
                    let mut got = false;
                    while let Ok(ready) = ready_rx.try_recv() {
                        got = true;
                        let captured =
                            redraw_probe.take_captured_frame(ready.window, ready.generation);
                        overlays.on_redraw_ready(
                            ready,
                            captured,
                            origin.elapsed().as_nanos() as u64,
                        );
                    }
                    got
                }
                Self::Hybrid {
                    origin,
                    compositor,
                    capture,
                    event_rx,
                    ..
                } => {
                    let mut got = false;
                    while let Ok(event) = event_rx.try_recv() {
                        got = true;
                        let captured = match event {
                            CaptureEvent::FrameReady { frame_token, .. }
                            | CaptureEvent::ProvisionalFrame { frame_token, .. }
                            | CaptureEvent::CacheSnapshotReady { frame_token, .. } => {
                                capture.take_validated_frame(frame_token)
                            }
                            CaptureEvent::FrameRejected { .. }
                            | CaptureEvent::ReadinessRevoked { .. } => None,
                        };
                        let recycled = compositor.on_capture_event(
                            event,
                            captured,
                            origin.elapsed().as_nanos() as u64,
                        );
                        if let Some(texture) = recycled {
                            capture.recycle_texture(texture);
                        }
                    }
                    notify_committed_handoffs(compositor, capture);
                    if got {
                        compositor.update_capture_session_count(capture.active_session_count());
                    }
                    got
                }
            }
        }

        pub fn try_launch_pending(&mut self, timeline: &mut MotionTimeline, now_ns: u64) -> bool {
            match self {
                Self::Hybrid { compositor, .. } => compositor.try_launch_pending(timeline, now_ns),
                Self::Native { .. } | Self::Legacy { .. } => false,
            }
        }

        pub fn present_frame(
            &mut self,
            timeline: &mut MotionTimeline,
            now_ns: u64,
            workspace_area: Option<Rect>,
        ) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { overlays, .. } => {
                    overlays.present_frame(timeline, now_ns, workspace_area)
                }
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    compositor.present_frame(timeline, now_ns, workspace_area);
                    notify_committed_handoffs(compositor, capture);
                }
            }
        }

        pub fn tick_post_slide_hold(&mut self, now_ns: u64) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { overlays, .. } => overlays.tick_post_slide_hold(now_ns),
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    compositor.tick_post_slide_hold(now_ns);
                    notify_committed_handoffs(compositor, capture);
                }
            }
        }

        pub fn forget_closed_cache(&mut self, window: WindowId) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { redraw_probe, .. } => {
                    redraw_probe.evict_window(window);
                }
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    compositor.forget_closed_cache(window);
                    capture.forget_window(window);
                }
            }
        }

        pub fn remove_source(&mut self, window: WindowId, cancel: impl FnMut(Rect)) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy {
                    overlays,
                    redraw_probe,
                    ..
                } => {
                    overlays.remove_source(window, cancel);
                    redraw_probe.evict_window(window);
                }
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    compositor.remove_source(window, cancel);
                    capture.forget_window(window);
                }
            }
        }

        pub fn mark_pending_hidden_paint(&mut self, windows: &[WindowId]) {
            if windows.is_empty() {
                return;
            }
            if let Self::Hybrid { compositor, .. } = self {
                compositor.mark_pending_hidden_paint(windows);
            }
        }

        /// See [`HybridCompositor::mark_hidden_resize`].
        pub fn mark_hidden_resize(&mut self, windows: &[WindowId]) {
            if let Self::Hybrid { compositor, .. } = self
                && !windows.is_empty()
            {
                compositor.mark_hidden_resize(windows);
            }
        }

        pub fn evict_hidden_windows(&mut self, windows: &[WindowId]) {
            if windows.is_empty() {
                return;
            }
            match self {
                Self::Native { .. } => {}
                Self::Legacy { redraw_probe, .. } => {
                    for &w in windows {
                        redraw_probe.evict_window(w);
                    }
                }
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    compositor.on_windows_hidden(windows);
                    capture.evict_windows(windows);
                }
            }
        }

        pub fn hide_preview(&mut self, workspace_area: Option<Rect>) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { overlays, .. } => overlays.hide_preview(workspace_area),
                Self::Hybrid { compositor, .. } => compositor.hide_preview(workspace_area),
            }
        }

        /// See [`HybridCompositor::fade_out`].
        pub fn fade_out(&mut self, now_ns: u64) -> bool {
            match self {
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    let leaves = compositor.fade_out(now_ns);
                    notify_committed_handoffs(compositor, capture);
                    leaves
                }
                _ => {
                    self.cancel_and_hide();
                    true
                }
            }
        }

        /// See [`HybridCompositor::empty_hidden_stages`].
        pub fn empty_hidden_stages(&mut self, now_ns: u64) {
            if let Self::Hybrid { compositor, .. } = self {
                compositor.empty_hidden_stages(now_ns);
            }
        }

        /// True while an overlay that was just hidden still holds its pictures.
        pub fn is_leaving(&self) -> bool {
            matches!(self, Self::Hybrid { compositor, .. } if compositor.is_leaving())
        }

        pub fn cancel_and_hide(&mut self) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { overlays, .. } => overlays.cancel_and_hide(),
                Self::Hybrid { compositor, .. } => compositor.cancel_and_hide(),
            }
        }

        pub fn clear_capture(&mut self) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { redraw_probe, .. } => redraw_probe.clear(),
                Self::Hybrid { capture, .. } => capture.clear(),
            }
        }

        pub fn finish_capture(&mut self) {
            match self {
                Self::Native { .. } => {}
                Self::Legacy { redraw_probe, .. } => redraw_probe.finish(),
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    capture.finish();
                    compositor.update_capture_session_count(capture.active_session_count());
                }
            }
        }

        pub fn status_detail(&self) -> String {
            match self {
                Self::Native { .. } => "renderer=native".to_owned(),
                Self::Legacy { .. } => "renderer=legacy".to_owned(),
                Self::Hybrid {
                    compositor,
                    capture,
                    ..
                } => {
                    let pool = compositor.pool_stats();
                    let diag = compositor.diagnostics_summary();
                    format!(
                        "renderer=hybrid, vram_mib={:.1}, cached={}, cache_hits={}, cache_misses={}, sessions={}, timeouts={}, fallbacks={}, revoked={}",
                        pool.total_bytes as f64 / (1024.0 * 1024.0),
                        pool.active_entries,
                        pool.hits,
                        pool.misses,
                        capture.active_session_count(),
                        diag.timeout_handoffs,
                        diag.fallback_count,
                        diag.revoked_readiness_count,
                    )
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;

        type Handoff = (u64, WindowId, u32);

        thread_local! {
            static PENDING: RefCell<Vec<Handoff>> = const { RefCell::new(Vec::new()) };
            static NOTIFIED: RefCell<Vec<Handoff>> = const { RefCell::new(Vec::new()) };
        }

        pub(super) fn observe(
            mut handoffs: Vec<Handoff>,
            capture: &HybridCaptureManager,
        ) -> (Vec<Handoff>, CaptureSpy<'_>) {
            PENDING.with_borrow_mut(|pending| handoffs.append(pending));
            (handoffs, CaptureSpy(capture))
        }

        pub(super) struct CaptureSpy<'a>(&'a HybridCaptureManager);

        impl CaptureSpy<'_> {
            pub(super) fn notify_handoff_committed(
                &self,
                generation: u64,
                window: WindowId,
                monitor: u32,
            ) {
                self.0.notify_handoff_committed(generation, window, monitor);
                NOTIFIED.with_borrow_mut(|sent| sent.push((generation, window, monitor)));
            }
        }

        #[test]
        fn each_hybrid_entry_point_forwards_committed_handoffs_once() {
            let mut renderer = ActiveRenderer::try_build_hybrid(
                &[],
                Instant::now(),
                &MotionConfig::default(),
                Arc::new(|| {}),
            )
            .unwrap();
            let mut timeline = MotionTimeline::with_capacity(0);
            for generation in 1..=3 {
                let batch = [(generation, WindowId(4), 0), (generation, WindowId(5), 1)];
                PENDING.set(batch.to_vec());
                match generation {
                    1 => assert!(!renderer.drain_capture_events()),
                    2 => renderer.present_frame(&mut timeline, 0, None),
                    _ => renderer.tick_post_slide_hold(0),
                }
                assert_eq!(NOTIFIED.take(), batch);
                assert!(!renderer.drain_capture_events());
                renderer.present_frame(&mut timeline, 0, None);
                renderer.tick_post_slide_hold(0);
                assert!(NOTIFIED.take().is_empty());
            }
        }

        #[test]
        fn hybrid_compositor_config_zeroes_disabled_border_states() {
            let mut config = MotionConfig::default();
            config.appearance.focused_border_hex = "#112233".into();
            config.appearance.unfocused_border_hex = "#445566".into();
            config.appearance.stacked_focused_border_hex = Some("#778899".into());
            config.appearance.stacked_unfocused_border_hex = Some("#aabbcc".into());
            config.appearance.unfocused_border_enabled = false;

            let hc = hybrid_compositor_config(&config);
            assert_eq!(hc.focused_border_bgra, [0x33, 0x22, 0x11, 0xFF]);
            assert_eq!(hc.stacked_focused_border_bgra, [0x99, 0x88, 0x77, 0xFF]);
            assert_eq!(hc.unfocused_border_bgra, [0, 0, 0, 0]);
            assert_eq!(hc.stacked_unfocused_border_bgra, [0, 0, 0, 0]);

            config.appearance.unfocused_border_enabled = true;
            config.appearance.focused_border_enabled = false;
            let hc = hybrid_compositor_config(&config);
            assert_eq!(hc.focused_border_bgra, [0, 0, 0, 0]);
            assert_eq!(hc.stacked_focused_border_bgra, [0, 0, 0, 0]);
            assert_eq!(hc.unfocused_border_bgra, [0x66, 0x55, 0x44, 0xFF]);
            assert_eq!(hc.stacked_unfocused_border_bgra, [0xCC, 0xBB, 0xAA, 0xFF]);

            config.appearance.focused_border_enabled = true;
            config.appearance.unfocused_border_hex = "none".into();
            config.appearance.stacked_unfocused_border_hex = None;
            let hc = hybrid_compositor_config(&config);
            assert_eq!(hc.unfocused_border_bgra, [0, 0, 0, 0]);
            assert_eq!(hc.stacked_unfocused_border_bgra, [0, 0, 0, 0]);
        }

        #[test]
        fn a_renderer_that_ends_leaves_no_device_behind() {
            let displays = crate::displays::inspect_displays(Default::default())
                .unwrap()
                .displays;
            let mut config = MotionConfig::default();
            config.motion.renderer = Some(RendererMode::Hybrid);
            for legacy in [false, true] {
                let (origin, wake) = (Instant::now(), Arc::new(|| {}));
                let mut renderer = if legacy {
                    ActiveRenderer::build_legacy(&displays, origin, &config, wake)
                } else {
                    ActiveRenderer::try_build_hybrid(&displays, origin, &config, wake).unwrap()
                };
                let device = |renderer: &ActiveRenderer| match renderer {
                    ActiveRenderer::Hybrid { compositor, .. } => compositor.gpu_context(),
                    ActiveRenderer::Legacy { overlays, .. } => overlays.gpu_context().unwrap(),
                    ActiveRenderer::Native { .. } => unreachable!(),
                };
                let first = device(&renderer);
                renderer.rebuild(&displays, &config);
                let last = device(&renderer);
                assert_eq!(renderer.mode(), RendererMode::Hybrid);
                if first.device() != last.device() {
                    assert_eq!(first.owners_left(), 0, "a new device, legacy: {legacy}");
                } else {
                    drop(first);
                }
                drop(renderer);
                assert_eq!(last.owners_left(), 0, "the end, legacy: {legacy}");
            }
        }
    }
}

#[cfg(windows)]
pub use active::ActiveRenderer;

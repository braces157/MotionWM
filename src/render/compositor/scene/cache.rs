use super::*;

/// Why resting windows get their picture taken.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Occasion {
    /// Nothing happens. An older picture is good enough.
    Idle,
    /// The user holds a command key. A tile can start from a picture of right now, and
    /// Windows does not have to freeze the window first, which delays the motion.
    CommandAhead,
}

/// Pressing the command key again and again takes no new pictures for this long.
const COMMAND_PICTURE_AGE: Duration = Duration::from_millis(300);

impl HybridCompositor {
    pub(crate) fn cache_warm_due(&self, now_ns: u64) -> bool {
        self.warm_after_content_change_ns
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
        occasion: Occasion,
    ) -> bool {
        let (retry, age) = match occasion {
            Occasion::Idle => (Duration::from_secs(3), WARM_CACHE_REFRESH_AGE),
            Occasion::CommandAhead => (COMMAND_PICTURE_AGE, COMMAND_PICTURE_AGE),
        };
        self.last_warm_attempt
            .get(&(window, rect.width, rect.height, scale))
            .is_some_and(|t| now.saturating_duration_since(*t) < retry)
            || self
                .pool
                .has_fresh_snapshot(window, rect.width, rect.height, scale, age)
    }

    /// Builds low-priority background `cache_only` capture targets for currently resting
    /// visible windows that lack a fresh GPU snapshot at their current size and DPI.
    /// Ensures moving a resting window away and back (e.g. primary -> portrait -> primary)
    /// hits the GPU cache immediately with crisp native-DPI content.
    pub fn build_warm_cache_targets(
        &mut self,
        visible: &[(WindowId, isize, Rect)],
        now_ns: u64,
        occasion: Occasion,
    ) -> Vec<CaptureTarget> {
        if self.is_visible() {
            return Vec::new();
        }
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
        let mut unread = Vec::new();
        // Readings that nobody waited for.
        let _ = self.edge_fills.arrived();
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
            let dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) };
            let wanted = Wanted {
                window,
                hwnd,
                title: query_window_title_hash(hwnd),
                frame: ext,
                dpi,
                axes: (true, true),
                bars: true,
            };
            // Every window gets its own frame around its tile, so look at it once.
            let mut unknown = self.edge_fills.wants_corner(window, dpi);
            let Some(stage) = self
                .stages
                .iter()
                .find(|s| s.area.overlaps(ext) || s.area.overlaps(rect))
            else {
                continue;
            };
            for active in [false, true] {
                let look = super::prepare::frame_look(
                    &mut self.edge_fills,
                    &self.config,
                    (stage.scale, stage.area),
                    (window, Some(hwnd), [ext; 2]),
                    active,
                );
                self.frame_skins
                    .prepare(&self.dev.gpu, &self.dev.dcomp, look);
            }
            let warm_key = (window, ext.width, ext.height, stage.scale);
            let recent = self.warm_cache_recent(window, ext, stage.scale, now, occasion);
            // A capture brings the edges too, but the next resize may come sooner.
            unknown |= !recent && !self.edge_fills.knows(&wanted);
            if unknown {
                unread.push(wanted);
            }
            if recent {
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
                category: TransitionCategory::SmallAdjustment,
                engine_hint: query_client_engine_hint(hwnd),
                shows_layout: false,
                layout_is_old: false,
                is_new: false,
                had_page: false,
            });
        }
        self.edge_fills.read_screen(unread);
        targets
    }
}

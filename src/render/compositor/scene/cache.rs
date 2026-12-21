use super::*;

impl HybridCompositor {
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
}

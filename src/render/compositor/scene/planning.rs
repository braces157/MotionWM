use super::*;

pub(super) struct StageLaunch {
    generation: u64,
    monitor_id: u32,
    scale: SnapshotScale,
    frame_period_ns: u64,
    is_monitor_transfer: bool,
    recent_reversal: bool,
    adaptive_protection: bool,
}

pub(super) enum ResizeKind {
    Workspace,
    Placement { large_shrink: bool },
}

impl StageLaunch {
    pub(super) fn new(
        stage: &MonitorStage,
        config: &HybridCompositorConfig,
        is_monitor_transfer: bool,
        recent_reversal: bool,
    ) -> Self {
        Self {
            generation: stage.active_generation,
            monitor_id: stage.monitor_id,
            scale: stage.scale,
            frame_period_ns: monitor_frame_period_ns(stage.refresh_hz),
            is_monitor_transfer,
            recent_reversal,
            adaptive_protection: config.adaptive_repaint_protection,
        }
    }

    pub(super) fn profile(
        &self,
        node: &mut WindowNode,
        kind: ResizeKind,
        diag: &mut DiagnosticsRecorder,
        adaptive_extra_fn: &impl Fn(u32, TransitionCategory, ClientEngineHint, u64) -> u64,
    ) -> ResizePlan {
        let dpi_changed = node.source_dpi != 0 && node.source_dpi != self.scale.dpi_x;
        let extreme_growth = node.end_pose.rect.width > node.source_frame.width.saturating_mul(2)
            || node.end_pose.rect.height > node.source_frame.height.saturating_mul(2);
        let is_reversed_growth = should_guard_reversed_growth(self.recent_reversal, node.shape);
        let (was_uncloaked_resize, needs_reflow_guard) = match kind {
            ResizeKind::Workspace => (true, true),
            ResizeKind::Placement { large_shrink } => {
                let restored = !node.was_uncloaked
                    && restore_resizes_client(
                        node.source_frame,
                        node.end_pose.rect,
                        node.local_path.is_none() && node.source_dpi == self.scale.dpi_x,
                    );
                let covered_popin = node.shape == TileTransitionShape::PopIn
                    && (node.has_source_backing() || node.is_bare());
                // A live view already follows the native surface.
                (restored, restored || large_shrink || covered_popin)
            }
        };
        let effective_shape = if needs_reflow_guard
            && !(matches!(kind, ResizeKind::Workspace) && node.shape.exposes_new_pixels())
        {
            TileTransitionShape::Grow {
                cached_dest: false,
                is_divider: false,
            }
        } else {
            node.shape
        };
        let base_extra = compute_base_extra_ns(
            is_reversed_growth,
            dpi_changed,
            self.is_monitor_transfer,
            extreme_growth,
            needs_reflow_guard,
        )
        .max(if is_large_chromium_growth(node) {
            CHROMIUM_FIRST_PAINT_EXTRA_NS
        } else {
            0
        });
        let category = classify_transition_category(
            effective_shape,
            node.source_frame,
            node.end_pose.rect,
            self.is_monitor_transfer,
            is_reversed_growth,
            dpi_changed,
            needs_reflow_guard,
        );
        node.category = category;
        let adaptive_extra = adaptive_extra_fn(node.pid, category, node.engine_hint, base_extra);
        diag.set_transition_profile(
            self.generation,
            node.window,
            self.monitor_id,
            category,
            node.engine_hint,
            node.source_dpi,
            self.scale.dpi_x,
            (node.source_frame.width, node.source_frame.height),
            (node.end_pose.rect.width, node.end_pose.rect.height),
        );

        ResizePlan {
            effective_shape,
            category,
            adaptive_extra,
            is_reversed_growth,
            was_uncloaked_resize,
        }
    }

    pub(super) fn handoff(
        &self,
        node: &WindowNode,
        resize: ResizePlan,
        start_ns: u64,
        duration_ns: u64,
    ) -> HandoffPlan {
        let mut plan = HandoffPlan::build(
            resize.effective_shape,
            start_ns,
            duration_ns,
            self.frame_period_ns,
            node.source_frame,
            node.end_pose.rect,
            self.is_monitor_transfer,
            resize.is_reversed_growth,
            resize.adaptive_extra,
        );
        if node.engine_hint == ClientEngineHint::ChromiumElectron && plan.wait_reason.is_some() {
            // The tile shows a complete picture and follows the app, so waiting is free.
            plan.hard_deadline_ns = plan
                .hard_deadline_ns
                .max(start_ns.saturating_add(CHROMIUM_LIMIT_NS));
        }
        if node.engine_hint == ClientEngineHint::Terminal {
            // Never hold the tile for a verdict on pixels that may stay dark.
            plan.hard_deadline_ns = plan
                .hard_deadline_ns
                .min(plan.slide_end_ns.saturating_add(TERMINAL_EXTRA_NS));
        }
        plan
    }

    pub(super) fn capture_target(
        &self,
        node: &WindowNode,
        hwnd: isize,
        content_epoch: u64,
        plan: HandoffPlan,
        was_uncloaked_resize: bool,
    ) -> CaptureTarget {
        CaptureTarget {
            generation: self.generation,
            content_epoch,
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
            adaptive_protection: self.adaptive_protection,
            was_uncloaked_resize,
            source_dpi: node.source_dpi,
            target_dpi: self.scale.dpi_x,
            monitor_id: self.monitor_id,
            hdr_white_level: self.scale.hdr_white_level,
            cache_only: false,
            category: node.category,
            engine_hint: node.engine_hint,
            shows_layout: node.is_showing_cached_destination(),
            layout_is_old: node.shows_old_layout,
            is_new: node.is_bare(),
            had_page: node.opening.had_page,
        }
    }
}

/// Windows Terminal has painted its new size well before a transition lands.
pub(super) const TERMINAL_EXTRA_NS: u64 = 60 * 1_000_000;

/// The latest that an Electron app's tile gives up, for every kind of resize.
const CHROMIUM_LIMIT_NS: u64 = 900 * 1_000_000;

/// Electron can submit a blank frame 300 ms after a resize and paint its first
/// real one around 500 ms. The tile already shows a complete picture, so waiting
/// costs little. Apps that prove faster get a shorter limit from their profile.
const CHROMIUM_FIRST_PAINT_EXTRA_NS: u64 = 460 * 1_000_000;

fn is_large_chromium_growth(node: &WindowNode) -> bool {
    let (from, to) = (node.source_frame, node.end_pose.rect);
    node.engine_hint == ClientEngineHint::ChromiumElectron
        && (node.shape.exposes_new_pixels() || node.shape == TileTransitionShape::PopIn)
        && (to.width.saturating_sub(from.width) > 300
            || to.height.saturating_sub(from.height) > 300)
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

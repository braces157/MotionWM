//! Optional zero-overhead rendering diagnostics and telemetry ring buffer.
//!
//! When disabled (`enabled == false`), every recording call is an inline branch
//! that performs zero allocations and zero formatting. When enabled (via
//! `[motion] diagnostics = true` or `MOTIONWM_DIAGNOSTICS=1`), records full
//! per-transition lifecycle milestones without storing any private application
//! titles or pixel buffers.

use std::collections::VecDeque;

use crate::layout::WindowId;
use crate::render::compositor::state::{HandoffReason, RecoveryReason};
use crate::timeline::TransitionKind;

const DEFAULT_RING_CAPACITY: usize = 256;

/// Reason an incoming WGC frame was rejected by the frame validator.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum RejectReason {
    StaleGeneration,
    StaleTimestamp,
    DuplicateTimestamp,
    EmptyContentSize,
    DimensionsUnsettled,
    UnpaintedAlpha,
    DarkBlankFill,
    FlatUnpaintedPane,
    PartialQuadrantBlank,
    AwaitingStabilityDwell,
    AwaitingReversalGuard,
    GpuReadbackPending,
}

/// Complete timeline and resource record for one window transition.
#[derive(Clone, Debug)]
pub struct TransitionRecord {
    pub generation: u64,
    pub window: WindowId,
    pub transition_kind: TransitionKind,
    pub input_ns: u64,
    pub first_visible_ns: Option<u64>,
    pub native_placed_ns: Option<u64>,
    pub capture_startup_us: Option<u64>,
    pub cache_hit: bool,
    pub first_valid_frame_ns: Option<u64>,
    pub rejected_counts: u32,
    pub last_reject_reason: Option<RejectReason>,
    pub confirmed_repaint_ns: Option<u64>,
    pub retired_ns: Option<u64>,
    pub handoff_reason: Option<HandoffReason>,
    pub fallback_reason: Option<&'static str>,
    pub recovery_reason: Option<RecoveryReason>,
    pub interrupted: bool,
    pub vram_bytes: usize,
    pub active_capture_sessions: usize,
}

/// Aggregate counters exported for live telemetry and status queries.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct DiagnosticsSummary {
    pub total_transitions: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub validated_handoffs: u64,
    pub timeout_handoffs: u64,
    pub interrupted_transitions: u64,
    pub rejected_frames: u64,
    pub fallback_count: u64,
    pub device_errors: u64,
    pub current_vram_bytes: usize,
    pub active_capture_sessions: usize,
}

/// Bounded ring-buffer diagnostics recorder for the hybrid compositor.
pub struct DiagnosticsRecorder {
    enabled: bool,
    capacity: usize,
    records: VecDeque<TransitionRecord>,
    summary: DiagnosticsSummary,
}

impl Default for DiagnosticsRecorder {
    fn default() -> Self {
        Self::new(false)
    }
}

impl DiagnosticsRecorder {
    pub fn new(enabled: bool) -> Self {
        let env_enabled = std::env::var("MOTIONWM_DIAGNOSTICS")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let enabled = enabled || env_enabled;
        Self {
            enabled,
            capacity: DEFAULT_RING_CAPACITY,
            records: VecDeque::with_capacity(if enabled { 64 } else { 0 }),
            summary: DiagnosticsSummary::default(),
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.records.clear();
        }
    }

    pub fn summary(&self) -> DiagnosticsSummary {
        self.summary
    }

    pub fn records(&self) -> &VecDeque<TransitionRecord> {
        &self.records
    }

    pub fn update_resources(&mut self, vram_bytes: usize, active_capture_sessions: usize) {
        self.summary.current_vram_bytes = vram_bytes;
        self.summary.active_capture_sessions = active_capture_sessions;
    }

    pub fn record_device_error(&mut self) {
        self.summary.device_errors = self.summary.device_errors.saturating_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn begin_transition(
        &mut self,
        generation: u64,
        window: WindowId,
        transition_kind: TransitionKind,
        input_ns: u64,
        cache_hit: bool,
        interrupted: bool,
    ) {
        self.summary.total_transitions = self.summary.total_transitions.saturating_add(1);
        if cache_hit {
            self.summary.cache_hits = self.summary.cache_hits.saturating_add(1);
        } else {
            self.summary.cache_misses = self.summary.cache_misses.saturating_add(1);
        }
        if interrupted {
            self.summary.interrupted_transitions =
                self.summary.interrupted_transitions.saturating_add(1);
        }
        if !self.enabled {
            return;
        }
        if self.records.len() >= self.capacity {
            self.records.pop_front();
        }
        self.records.push_back(TransitionRecord {
            generation,
            window,
            transition_kind,
            input_ns,
            first_visible_ns: None,
            native_placed_ns: None,
            capture_startup_us: None,
            cache_hit,
            first_valid_frame_ns: None,
            rejected_counts: 0,
            last_reject_reason: None,
            confirmed_repaint_ns: None,
            retired_ns: None,
            handoff_reason: None,
            fallback_reason: None,
            recovery_reason: None,
            interrupted,
            vram_bytes: self.summary.current_vram_bytes,
            active_capture_sessions: self.summary.active_capture_sessions,
        });
    }

    pub fn mark_first_visible(&mut self, generation: u64, window: WindowId, now_ns: u64) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.first_visible_ns.get_or_insert(now_ns);
        }
    }

    pub fn mark_native_placed(&mut self, generation: u64, window: WindowId, now_ns: u64) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.native_placed_ns.get_or_insert(now_ns);
        }
    }

    pub fn record_rejection(&mut self, generation: u64, window: WindowId, reason: RejectReason) {
        self.summary.rejected_frames = self.summary.rejected_frames.saturating_add(1);
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.rejected_counts = rec.rejected_counts.saturating_add(1);
            rec.last_reject_reason = Some(reason);
        }
    }

    pub fn mark_confirmed_repaint(
        &mut self,
        generation: u64,
        window: WindowId,
        now_ns: u64,
        capture_startup_us: Option<u64>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.first_valid_frame_ns.get_or_insert(now_ns);
            rec.confirmed_repaint_ns = Some(now_ns);
            if capture_startup_us.is_some() {
                rec.capture_startup_us = capture_startup_us;
            }
        }
    }

    pub fn mark_retired(
        &mut self,
        generation: u64,
        window: WindowId,
        now_ns: u64,
        reason: HandoffReason,
    ) {
        match reason {
            HandoffReason::ValidatedFrame | HandoffReason::StaticQuiescence => {
                self.summary.validated_handoffs = self.summary.validated_handoffs.saturating_add(1);
            }
            HandoffReason::BoundedTimeout => {
                self.summary.timeout_handoffs = self.summary.timeout_handoffs.saturating_add(1);
            }
            HandoffReason::MotionCompleted => {}
        }
        if !self.enabled {
            return;
        }
        let vram_bytes = self.summary.current_vram_bytes;
        let active_capture_sessions = self.summary.active_capture_sessions;
        if let Some(rec) = self.find_mut(generation, window) {
            rec.retired_ns = Some(now_ns);
            rec.handoff_reason = Some(reason);
            rec.vram_bytes = vram_bytes;
            rec.active_capture_sessions = active_capture_sessions;
            eprintln!(
                "[hybrid-diag] gen={} win={} kind={:?} hit={} int={} rej={}({:?}) confirm_ms={:?} retire_ms={:.1} reason={:?} vram_mb={:.1}",
                rec.generation,
                rec.window.0,
                rec.transition_kind,
                rec.cache_hit,
                rec.interrupted,
                rec.rejected_counts,
                rec.last_reject_reason,
                rec.confirmed_repaint_ns
                    .map(|ns| ((ns.saturating_sub(rec.input_ns)) as f64 / 1e5).round() / 10.0),
                now_ns.saturating_sub(rec.input_ns) as f64 / 1e6,
                reason,
                rec.vram_bytes as f64 / (1024.0 * 1024.0),
            );
        }
    }

    pub fn record_fallback(&mut self, generation: u64, window: WindowId, reason: &'static str) {
        self.summary.fallback_count = self.summary.fallback_count.saturating_add(1);
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.fallback_reason = Some(reason);
        }
    }

    pub fn record_recovery(&mut self, generation: u64, window: WindowId, reason: RecoveryReason) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.recovery_reason = Some(reason);
        }
    }

    fn find_mut(&mut self, generation: u64, window: WindowId) -> Option<&mut TransitionRecord> {
        self.records
            .iter_mut()
            .rev()
            .find(|r| r.generation == generation && r.window == window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_diagnostics_keeps_zero_ring_records_while_tracking_lightweight_counters() {
        let mut diag = DiagnosticsRecorder::new(false);
        diag.begin_transition(
            1,
            WindowId(2),
            TransitionKind::MonitorTransfer,
            100,
            true,
            false,
        );
        diag.record_rejection(1, WindowId(2), RejectReason::FlatUnpaintedPane);
        diag.mark_retired(1, WindowId(2), 350, HandoffReason::ValidatedFrame);
        assert!(diag.records().is_empty());
        let s = diag.summary();
        assert_eq!(s.total_transitions, 1);
        assert_eq!(s.cache_hits, 1);
        assert_eq!(s.rejected_frames, 1);
        assert_eq!(s.validated_handoffs, 1);
    }

    #[test]
    fn enabled_diagnostics_records_bounded_history_and_milestones() {
        let mut diag = DiagnosticsRecorder::new(true);
        diag.update_resources(48 * 1024 * 1024, 3);
        diag.begin_transition(
            7,
            WindowId(3),
            TransitionKind::ReflowOrSwap,
            1_000,
            false,
            true,
        );
        diag.mark_first_visible(7, WindowId(3), 1_008_000);
        diag.mark_native_placed(7, WindowId(3), 1_015_000);
        diag.record_rejection(7, WindowId(3), RejectReason::PartialQuadrantBlank);
        diag.mark_confirmed_repaint(7, WindowId(3), 1_190_000, Some(420));
        diag.mark_retired(7, WindowId(3), 1_210_000, HandoffReason::ValidatedFrame);

        assert_eq!(diag.records().len(), 1);
        let rec = &diag.records()[0];
        assert_eq!(rec.generation, 7);
        assert!(rec.interrupted);
        assert_eq!(rec.rejected_counts, 1);
        assert_eq!(
            rec.last_reject_reason,
            Some(RejectReason::PartialQuadrantBlank)
        );
        assert_eq!(rec.capture_startup_us, Some(420));
        assert_eq!(rec.handoff_reason, Some(HandoffReason::ValidatedFrame));
    }
}

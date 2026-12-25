//! Optional zero-overhead rendering diagnostics and telemetry ring buffer.
//!
//! When disabled (`enabled == false`), every recording call is an inline branch
//! that performs zero allocations and zero formatting. When enabled (via
//! `[motion] diagnostics = true` or `MOTIONWM_DIAGNOSTICS=1`), records full
//! per-transition lifecycle milestones without storing any private application
//! titles or pixel buffers.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::layout::WindowId;
use crate::render::compositor::state::{HandoffReason, RecoveryReason};
use crate::render::compositor::validation::{ClientEngineHint, TransitionCategory};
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
    /// Chromium shows its old page at the new size.
    OldPage,
}

/// Complete timeline and resource record for one window transition.
#[derive(Clone, Debug)]
pub struct TransitionRecord {
    pub generation: u64,
    pub window: WindowId,
    pub monitor_id: u32,
    pub transition_kind: TransitionKind,
    pub category: Option<TransitionCategory>,
    pub engine_hint: Option<ClientEngineHint>,
    pub source_dpi: u32,
    pub target_dpi: u32,
    pub source_size: (i32, i32),
    pub target_size: (i32, i32),
    pub source_tex_size: (i32, i32),
    pub dest_tex_size: (i32, i32),
    pub render_strategy: Option<&'static str>,
    pub authoritative_layer: Option<&'static str>,
    pub source_backing_kind: Option<&'static str>,
    pub dest_backing_kind: Option<&'static str>,
    pub cache_lookup: Option<&'static str>,
    pub cache_evict_reason: Option<&'static str>,
    pub applied_scale: (f32, f32),
    pub max_non_uniform_scale: f32,
    pub input_ns: u64,
    pub first_visible_ns: Option<u64>,
    pub native_placed_ns: Option<u64>,
    pub capture_startup_us: Option<u64>,
    pub cache_hit: bool,
    pub cache_age_ms: Option<u64>,
    pub first_provisional_ns: Option<u64>,
    pub first_valid_frame_ns: Option<u64>,
    pub dest_replace_ns: Option<u64>,
    pub rejected_counts: u32,
    pub revoked_counts: u32,
    pub last_reject_reason: Option<RejectReason>,
    pub confirmed_repaint_ns: Option<u64>,
    pub blend_committed_ns: Option<u64>,
    pub blend_duration_ns: u64,
    pub last_frame_seq: u64,
    pub newest_received_seq: u64,
    pub client_paint_ms: Option<f64>,
    pub exposed_cells: Option<usize>,
    pub readback_slot: Option<(usize, u64)>,
    pub upload_ok: Option<bool>,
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
    pub revoked_readiness_count: u64,
    pub fallback_count: u64,
    pub device_errors: u64,
    pub current_vram_bytes: usize,
    pub active_capture_sessions: usize,
}

struct Log {
    file: File,
    path: PathBuf,
    size: u64,
}

/// Bounded ring-buffer diagnostics recorder for the hybrid compositor.
pub struct DiagnosticsRecorder {
    enabled: bool,
    capacity: usize,
    records: VecDeque<TransitionRecord>,
    summary: DiagnosticsSummary,
    log: Option<Log>,
    /// What happened between a command and its first moving frame, and when.
    steps: Vec<(&'static str, u64)>,
}

/// Holds the details of several hundred transitions, but no window titles.
const LOG_LIMIT: u64 = 1024 * 1024;

impl Default for DiagnosticsRecorder {
    fn default() -> Self {
        Self::new(false)
    }
}

impl DiagnosticsRecorder {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            capacity: DEFAULT_RING_CAPACITY,
            records: VecDeque::with_capacity(if enabled { 64 } else { 0 }),
            summary: DiagnosticsSummary::default(),
            log: None,
            steps: Vec::new(),
        }
    }

    /// Also writes everything to a file, and starts a new one when it gets large.
    pub fn log_to(&mut self, path: &Path) {
        let large = path.metadata().is_ok_and(|m| m.len() > LOG_LIMIT);
        let mut options = File::options();
        options.create(true);
        if large {
            options.write(true).truncate(true);
        } else {
            options.append(true);
        }
        self.log = path
            .parent()
            .and_then(|dir| std::fs::create_dir_all(dir).ok())
            .and_then(|()| options.open(path).ok())
            .map(|file| Log {
                size: file.metadata().map_or(0, |m| m.len()),
                file,
                path: path.to_owned(),
            });
    }

    pub fn say(&mut self, line: std::fmt::Arguments) {
        eprintln!("{line}");
        let Some(log) = &mut self.log else {
            return;
        };
        let line = format!("{line}\n");
        let _ = log.file.write_all(line.as_bytes());
        log.size += line.len() as u64;
        if log.size > LOG_LIMIT {
            let path = std::mem::take(&mut log.path);
            self.log_to(&path);
        }
    }

    /// Reports what happened to windows on a hidden workspace.
    pub fn report_hidden(&mut self, what: &str, windows: &[WindowId]) {
        if self.enabled {
            for window in windows {
                self.say(format_args!("[hybrid-diag] hidden win={} {what}", window.0));
            }
        }
    }

    /// Marks a step on the way from the command to the first moving frame.
    pub fn step(&mut self, name: &'static str, at_ns: u64) {
        if self.enabled {
            if name == "command" {
                self.steps.clear();
            }
            self.steps.push((name, at_ns));
        }
    }

    /// Reports the steps so far.
    pub fn report_start(&mut self, generation: u64, kind: TransitionKind) {
        let steps = std::mem::take(&mut self.steps);
        let Some(&(_, from)) = steps.first().filter(|_| self.enabled) else {
            return;
        };
        let steps: Vec<_> = steps[1..]
            .iter()
            .map(|(name, at)| format!("{name} {:.1}", at.saturating_sub(from) as f64 / 1e6))
            .collect();
        self.say(format_args!(
            "[hybrid-diag] start gen={generation} kind={kind:?} ms: {}",
            steps.join(", ")
        ));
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
            monitor_id: 0,
            transition_kind,
            category: None,
            engine_hint: None,
            source_dpi: 0,
            target_dpi: 0,
            source_size: (0, 0),
            target_size: (0, 0),
            source_tex_size: (0, 0),
            dest_tex_size: (0, 0),
            render_strategy: None,
            authoritative_layer: None,
            source_backing_kind: None,
            dest_backing_kind: None,
            cache_lookup: None,
            cache_evict_reason: None,
            applied_scale: (1.0, 1.0),
            max_non_uniform_scale: 1.0,
            input_ns,
            first_visible_ns: None,
            native_placed_ns: None,
            capture_startup_us: None,
            cache_hit,
            cache_age_ms: None,
            first_provisional_ns: None,
            first_valid_frame_ns: None,
            dest_replace_ns: None,
            rejected_counts: 0,
            revoked_counts: 0,
            last_reject_reason: None,
            confirmed_repaint_ns: None,
            blend_committed_ns: None,
            blend_duration_ns: 0,
            last_frame_seq: 0,
            newest_received_seq: 0,
            client_paint_ms: None,
            exposed_cells: None,
            readback_slot: None,
            upload_ok: None,
            retired_ns: None,
            handoff_reason: None,
            fallback_reason: None,
            recovery_reason: None,
            interrupted,
            vram_bytes: self.summary.current_vram_bytes,
            active_capture_sessions: self.summary.active_capture_sessions,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_transition_profile(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        category: TransitionCategory,
        engine_hint: ClientEngineHint,
        source_dpi: u32,
        target_dpi: u32,
        source_size: (i32, i32),
        target_size: (i32, i32),
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.category = Some(category);
            rec.engine_hint = Some(engine_hint);
            rec.source_dpi = source_dpi;
            rec.target_dpi = target_dpi;
            rec.source_size = source_size;
            rec.target_size = target_size;
        }
    }

    /// A tile has to wait for its app, because no picture of its next size is there.
    pub fn note_unknown_look(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        why: &'static str,
    ) {
        if self.enabled
            && let Some(rec) = self.find_mut_mon(generation, window, monitor_id)
        {
            rec.cache_lookup = Some(why);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_render_strategy(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        strategy: &'static str,
        source_backing_kind: &'static str,
        dest_backing_kind: &'static str,
        cache_lookup: &'static str,
        source_tex_size: (i32, i32),
        dest_tex_size: (i32, i32),
        applied_scale: (f32, f32),
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.render_strategy = Some(strategy);
            rec.source_backing_kind = Some(source_backing_kind);
            rec.dest_backing_kind = Some(dest_backing_kind);
            rec.cache_lookup = Some(cache_lookup);
            rec.source_tex_size = source_tex_size;
            rec.dest_tex_size = dest_tex_size;
            rec.applied_scale = applied_scale;
            let sx = applied_scale.0.max(0.01);
            let sy = applied_scale.1.max(0.01);
            let non_uniform = (sx / sy).max(sy / sx);
            rec.max_non_uniform_scale = rec.max_non_uniform_scale.max(non_uniform);
        }
    }

    pub fn set_authoritative_layer(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        layer: &'static str,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.authoritative_layer = Some(layer);
        }
    }

    pub fn mark_dest_replaced(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        now_ns: u64,
        dest_tex_size: (i32, i32),
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.dest_replace_ns.get_or_insert(now_ns);
            if dest_tex_size.0 > 0 && dest_tex_size.1 > 0 {
                rec.dest_tex_size = dest_tex_size;
            }
        }
    }

    pub fn record_cache_eviction(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        reason: &'static str,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.cache_evict_reason = Some(reason);
        }
    }

    pub fn mark_provisional_frame(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        now_ns: u64,
        frame_seq: u64,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.first_provisional_ns.get_or_insert(now_ns);
            rec.last_frame_seq = rec.last_frame_seq.max(frame_seq);
        }
    }

    pub fn record_revocation(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        frame_seq: u64,
        reason: RejectReason,
    ) {
        self.summary.revoked_readiness_count =
            self.summary.revoked_readiness_count.saturating_add(1);
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.revoked_counts = rec.revoked_counts.saturating_add(1);
            rec.last_reject_reason = Some(reason);
            rec.newest_received_seq = rec.newest_received_seq.max(frame_seq);
        }
    }

    pub fn record_visual_blend(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        committed_ns: u64,
        blend_duration_ns: u64,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.blend_committed_ns = Some(committed_ns);
            rec.blend_duration_ns = blend_duration_ns;
        }
    }

    pub fn record_frame_sequence(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        frame_seq: u64,
        newest_received_seq: u64,
        client_paint_ms: Option<f64>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            rec.last_frame_seq = frame_seq;
            rec.newest_received_seq = newest_received_seq;
            if client_paint_ms.is_some() {
                rec.client_paint_ms = client_paint_ms;
            }
        }
    }

    pub fn set_transition_context(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        cache_age_ms: Option<u64>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut(generation, window) {
            rec.monitor_id = monitor_id;
            rec.cache_age_ms = cache_age_ms;
        }
    }

    pub fn record_validation_detail(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
        exposed_cells: Option<usize>,
        readback_slot: Option<(usize, u64)>,
        upload_ok: Option<bool>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(rec) = self.find_mut_mon(generation, window, monitor_id) {
            if exposed_cells.is_some() {
                rec.exposed_cells = exposed_cells;
            }
            if readback_slot.is_some() {
                rec.readback_slot = readback_slot;
            }
            if upload_ok.is_some() {
                rec.upload_ok = upload_ok;
            }
        }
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
        self.record_rejection_on_monitor(generation, window, None, reason);
    }

    pub fn record_rejection_on_monitor(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: Option<u32>,
        reason: RejectReason,
    ) {
        self.summary.rejected_frames = self.summary.rejected_frames.saturating_add(1);
        if !self.enabled {
            return;
        }
        let rec = match monitor_id {
            Some(mon) => self.find_mut_mon(generation, window, mon),
            None => self.find_mut(generation, window),
        };
        if let Some(rec) = rec {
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
        self.mark_confirmed_repaint_on_monitor(
            generation,
            window,
            None,
            now_ns,
            capture_startup_us,
        );
    }

    pub fn mark_confirmed_repaint_on_monitor(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: Option<u32>,
        now_ns: u64,
        capture_startup_us: Option<u64>,
    ) {
        if !self.enabled {
            return;
        }
        let rec = match monitor_id {
            Some(mon) => self.find_mut_mon(generation, window, mon),
            None => self.find_mut(generation, window),
        };
        if let Some(rec) = rec {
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
        self.mark_retired_on_monitor(generation, window, None, now_ns, reason);
    }

    pub fn mark_retired_on_monitor(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: Option<u32>,
        now_ns: u64,
        reason: HandoffReason,
    ) {
        match reason {
            HandoffReason::ValidatedFrame | HandoffReason::StaticQuiescence => {
                self.summary.validated_handoffs = self.summary.validated_handoffs.saturating_add(1);
            }
            HandoffReason::BoundsFallback => {
                self.summary.fallback_count = self.summary.fallback_count.saturating_add(1);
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
        let rec = match monitor_id {
            Some(mon) => self.find_mut_mon(generation, window, mon),
            None => self.find_mut(generation, window),
        };
        if let Some(rec) = rec {
            rec.retired_ns = Some(now_ns);
            rec.handoff_reason = Some(reason);
            if reason == HandoffReason::BoundsFallback {
                rec.fallback_reason.get_or_insert("bounds_fallback");
            }
            rec.vram_bytes = vram_bytes;
            rec.active_capture_sessions = active_capture_sessions;
            let line = format!(
                "[hybrid-diag] gen={} win={} mon={} kind={:?} cat={:?} eng={:?} dpi={}->{} sz={}x{}->{}x{} tex={}x{}->{}x{} strat={} auth={} src={} dst={} lookup={} evict={:?} scale={:.2}x{:.2} nu={:.2} hit={} age_ms={:?} int={} rej={}({:?}) rev={} seq={}/{} paint_ms={:?} prov_ms={:?} repl_ms={:?} blend_ms={:?} exp={:?} slot={:?} upload={:?} confirm_ms={:?} retire_ms={:.1} reason={:?} vram_mb={:.1}",
                rec.generation,
                rec.window.0,
                rec.monitor_id,
                rec.transition_kind,
                rec.category,
                rec.engine_hint,
                rec.source_dpi,
                rec.target_dpi,
                rec.source_size.0,
                rec.source_size.1,
                rec.target_size.0,
                rec.target_size.1,
                rec.source_tex_size.0,
                rec.source_tex_size.1,
                rec.dest_tex_size.0,
                rec.dest_tex_size.1,
                rec.render_strategy.unwrap_or("-"),
                rec.authoritative_layer.unwrap_or("-"),
                rec.source_backing_kind.unwrap_or("-"),
                rec.dest_backing_kind.unwrap_or("-"),
                rec.cache_lookup.unwrap_or("-"),
                rec.cache_evict_reason,
                rec.applied_scale.0,
                rec.applied_scale.1,
                rec.max_non_uniform_scale,
                rec.cache_hit,
                rec.cache_age_ms,
                rec.interrupted,
                rec.rejected_counts,
                rec.last_reject_reason,
                rec.revoked_counts,
                rec.last_frame_seq,
                rec.newest_received_seq,
                rec.client_paint_ms.map(|m| (m * 10.0).round() / 10.0),
                rec.first_provisional_ns
                    .map(|ns| ((ns.saturating_sub(rec.input_ns)) as f64 / 1e5).round() / 10.0),
                rec.dest_replace_ns
                    .map(|ns| ((ns.saturating_sub(rec.input_ns)) as f64 / 1e5).round() / 10.0),
                rec.blend_committed_ns.map(|b| {
                    (
                        ((b.saturating_sub(rec.input_ns)) as f64 / 1e5).round() / 10.0,
                        rec.blend_duration_ns / 1_000_000,
                    )
                }),
                rec.exposed_cells,
                rec.readback_slot,
                rec.upload_ok,
                rec.confirmed_repaint_ns
                    .map(|ns| ((ns.saturating_sub(rec.input_ns)) as f64 / 1e5).round() / 10.0),
                now_ns.saturating_sub(rec.input_ns) as f64 / 1e6,
                reason,
                rec.vram_bytes as f64 / (1024.0 * 1024.0),
            );
            self.say(format_args!("{line}"));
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

    fn find_mut_mon(
        &mut self,
        generation: u64,
        window: WindowId,
        monitor_id: u32,
    ) -> Option<&mut TransitionRecord> {
        if let Some(idx) = self.records.iter().rposition(|r| {
            r.generation == generation && r.window == window && r.monitor_id == monitor_id
        }) {
            return self.records.get_mut(idx);
        }
        self.find_mut(generation, window)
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
    fn a_log_that_grows_too_large_starts_over() {
        let name = format!("motionwm-log-{}.log", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        let mut diag = DiagnosticsRecorder::new(true);
        diag.log_to(&path);
        let size = || path.metadata().unwrap().len();
        let line = "x".repeat(LOG_LIMIT as usize / 4);
        for _ in 0..3 {
            diag.say(format_args!("{line}"));
        }
        assert!(size() > LOG_LIMIT / 2);
        diag.say(format_args!("{line}"));
        diag.say(format_args!("the next motion"));
        let log = std::fs::read_to_string(&path).unwrap();
        assert_eq!(log, "the next motion\n");
        drop(diag);
        std::fs::remove_file(&path).unwrap();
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

        diag.begin_transition(
            8,
            WindowId(4),
            TransitionKind::ReflowOrSwap,
            2_000,
            false,
            false,
        );
        diag.mark_retired(8, WindowId(4), 2_050_000, HandoffReason::BoundsFallback);
        assert_eq!(diag.summary().validated_handoffs, 1);
        assert_eq!(diag.summary().fallback_count, 1);
    }
}

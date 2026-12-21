//! Sequencing, paint evidence and confirmation deadlines for a single capture.
use super::{AppRepaintProfiler, ClientEngineHint};

/// Disposition of a completed asynchronous GPU readback relative to newer WGC frames.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) enum CompletionDisposition {
    /// Superseded by a newer invalidating frame or already-completed higher sequence.
    Obsolete,
    /// Validated cleanly, but a newer valid-size frame is already queued for validation.
    /// May be used ONLY as a provisional visual texture; MUST NOT authorize native handoff.
    ProvisionalOnly,
    /// Matches the latest received frame with no newer unvalidated frame pending.
    Current,
}

/// Monotonic sequence tracker guaranteeing bounded 1-slot frame coalescing without
/// losing newer frames or allowing stale readbacks to authorize handoff.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct FrameSequencer {
    newest_received_seq: u64,
    newest_submitted_seq: u64,
    newest_completed_seq: u64,
    newest_invalidating_seq: u64,
    pending_valid_seq: Option<u64>,
}

impl FrameSequencer {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn newest_received_seq(&self) -> u64 {
        self.newest_received_seq
    }

    #[cfg(test)]
    pub(crate) fn newest_submitted_seq(&self) -> u64 {
        self.newest_submitted_seq
    }

    #[cfg(test)]
    pub(crate) fn newest_completed_seq(&self) -> u64 {
        self.newest_completed_seq
    }

    #[cfg(test)]
    pub(crate) fn newest_invalidating_seq(&self) -> u64 {
        self.newest_invalidating_seq
    }

    pub(crate) fn has_pending_frame(&self) -> bool {
        self.pending_valid_seq.is_some()
    }

    pub(crate) fn on_frame_received(&mut self, invalidating: bool) -> u64 {
        self.newest_received_seq = self.newest_received_seq.saturating_add(1);
        let seq = self.newest_received_seq;
        if invalidating {
            self.newest_invalidating_seq = seq;
            self.pending_valid_seq = None;
        } else {
            self.pending_valid_seq = Some(seq);
        }
        seq
    }

    pub(crate) fn on_external_invalidation(&mut self) -> u64 {
        self.on_frame_received(true)
    }

    pub(crate) fn is_obsolete(&self, seq: u64) -> bool {
        seq <= self.newest_invalidating_seq || seq < self.newest_completed_seq
    }

    pub(crate) fn mark_submitted(&mut self, seq: u64) {
        if self.pending_valid_seq == Some(seq) {
            self.pending_valid_seq = None;
        }
        self.newest_submitted_seq = self.newest_submitted_seq.max(seq);
    }

    pub(crate) fn restore_pending_after_slot_busy(&mut self, seq: u64) {
        if seq > self.newest_invalidating_seq && self.pending_valid_seq.is_none_or(|p| seq > p) {
            self.pending_valid_seq = Some(seq);
        }
    }

    pub(crate) fn on_validation_completed(&mut self, seq: u64) -> CompletionDisposition {
        if self.is_obsolete(seq) {
            return CompletionDisposition::Obsolete;
        }
        self.newest_completed_seq = self.newest_completed_seq.max(seq);
        if self.pending_valid_seq.is_some_and(|p| p > seq) {
            CompletionDisposition::ProvisionalOnly
        } else {
            CompletionDisposition::Current
        }
    }

    /// Returns `true` only when `seq` is still the latest frame received, no newer
    /// invalidation occurred, and neither an in-flight readback nor a newer queued
    /// frame is waiting to be validated.
    pub(crate) fn is_quiescent_with_latest(&self, seq: u64, has_in_flight: bool) -> bool {
        !has_in_flight
            && self.pending_valid_seq.is_none()
            && seq > self.newest_invalidating_seq
            && seq == self.newest_received_seq
    }
}

/// Unified confirmation requirements ensuring rapid reversals can NEVER bypass mixed-DPI
/// stability checks and multi-stage clients never drop to 32 ms after an unstable frame.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) struct ConfirmationRequirements {
    pub needs_reversal_guard: bool,
    pub needs_stability_peak: bool,
    pub min_elapsed_100ns: i64,
    pub dwell_100ns: i64,
    pub max_hold_100ns: i64,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct ResizeFacts {
    pub pid: u32,
    pub adaptive_protection: bool,
    pub is_reversed_growth: bool,
    pub dpi_changed: bool,
    pub large_change: bool,
    pub large_shrink: bool,
    pub was_uncloaked_resize: bool,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct PaintEvidence {
    pub saw_transient: bool,
    pub saw_blank_pane: bool,
    pub content_changed: bool,
    pub saw_reflow_delta: bool,
}

pub(crate) fn compute_confirmation_requirements(
    prof: &AppRepaintProfiler,
    resize: ResizeFacts,
    evidence: PaintEvidence,
) -> ConfirmationRequirements {
    let ResizeFacts {
        pid,
        adaptive_protection,
        is_reversed_growth,
        dpi_changed,
        large_change,
        large_shrink,
        was_uncloaked_resize,
    } = resize;
    let PaintEvidence {
        saw_transient,
        saw_blank_pane,
        content_changed,
        saw_reflow_delta,
    } = evidence;
    let is_multi_stage = prof.is_multi_stage_app(pid);
    let rev_guard = if is_reversed_growth {
        prof.reversal_guard_100ns(pid, adaptive_protection, saw_transient, content_changed)
    } else {
        0
    };
    let rev_dwell = if is_reversed_growth {
        let ms: i64 = if is_multi_stage || saw_blank_pane {
            65
        } else if saw_transient {
            40
        } else {
            55
        };
        ms * 10_000
    } else {
        0
    };

    // A size-correct Chromium frame can be a crop of the old swap chain.
    // Reuse the app's repaint guard until we observe the layout change.
    let waiting_for_reflow = adaptive_protection
        && large_shrink
        && !saw_reflow_delta
        && prof.stats(pid).engine_hint == ClientEngineHint::ChromiumElectron;
    let needs_stability_peak = adaptive_protection
        && (waiting_for_reflow
            || dpi_changed
            || ((large_change || was_uncloaked_resize) && (saw_blank_pane || is_multi_stage)));
    let (stab_dwell, stab_min_elapsed) = if needs_stability_peak {
        prof.stability_window_100ns(
            pid,
            saw_blank_pane,
            large_change,
            was_uncloaked_resize,
            dpi_changed,
            saw_reflow_delta,
        )
    } else {
        (0, 0)
    };

    let shrink_guard = if waiting_for_reflow {
        prof.reversal_guard_100ns(pid, true, false, content_changed)
    } else {
        0
    };
    let min_elapsed_100ns = rev_guard.max(stab_min_elapsed).max(shrink_guard);
    let dwell_100ns = rev_dwell.max(stab_dwell);
    let max_hold_ms: i64 = if dpi_changed || (is_reversed_growth && is_multi_stage) {
        460
    } else if large_change && is_multi_stage {
        210
    } else {
        180
    };
    ConfirmationRequirements {
        needs_reversal_guard: is_reversed_growth,
        needs_stability_peak,
        min_elapsed_100ns,
        dwell_100ns,
        max_hold_100ns: max_hold_ms * 10_000,
    }
}

#[cfg(windows)]
pub(super) use state::*;

#[cfg(windows)]
mod state {
    use super::super::worker::EntryPhase;
    use super::super::{
        CaptureShared, CaptureTarget, ClientEngineHint, ConfirmationRequirements, FrameSequencer,
        HandoffReason, PaintEvidence, PairCapture, RejectReason, ResizeFacts, SafeEdgeBands,
        TransitionCategory, ValidatedGpuFrame, cold_pair_needs_preview,
        compute_confirmation_requirements, margin_settled,
    };
    use crate::render::compositor::validation::{
        FrameAnalysis, FrameVerdict, StructuralPeak, evaluate_frame_analysis,
    };
    use crate::render::win_capture::qpc_100ns;

    pub(in super::super) struct Check<'a> {
        pub target: &'a CaptureTarget,
        pub shared: &'a CaptureShared,
        pub origin_qpc: Option<i64>,
        pub startup_us: Option<u64>,
        pub newest_received_seq: u64,
    }

    impl Check<'_> {
        fn requirements(&self, evidence: PaintEvidence) -> ConfirmationRequirements {
            let t = self.target;
            let large_change = (t.target_width - t.old_width).abs() > 300
                || (t.target_height - t.old_height).abs() > 300;
            let facts = ResizeFacts {
                pid: t.pid,
                adaptive_protection: t.adaptive_protection,
                is_reversed_growth: t.is_reversed_growth,
                dpi_changed: t.source_dpi != 0 && t.target_dpi != 0 && t.source_dpi != t.target_dpi,
                large_change,
                large_shrink: large_change && t.is_shrink(),
                was_uncloaked_resize: t.was_uncloaked_resize,
            };
            let prof = self
                .shared
                .profiler
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            compute_confirmation_requirements(&prof, facts, evidence)
        }

        fn paint_ms(&self, qpc: i64) -> Option<f64> {
            self.origin_qpc
                .map(|sub| qpc.saturating_sub(sub).max(0) as f64 / 10_000.0)
        }

        fn ready(
            &self,
            frame: Frame,
            evidence: PaintEvidence,
            reason: HandoffReason,
        ) -> PollResult {
            PollResult::Ready {
                frame,
                capture_startup_us: self.startup_us,
                saw_transient: evidence.saw_transient,
                saw_blank_pane: evidence.saw_blank_pane,
                newest_received_seq: self.newest_received_seq,
                reason,
            }
        }
    }

    /// Metadata travels with the texture, including when a candidate outlives its readback.
    #[derive(Default)]
    pub(in super::super) struct Frame {
        pub dominant_bg_bgra: Option<[u8; 4]>,
        pub edge_bands: Option<SafeEdgeBands>,
        pub interior_edge_density: f32,
        pub content_hash: u64,
        pub frame_ns: Option<u64>,
        pub frame_seq: u64,
        pub exposed_cells: Option<usize>,
        pub readback_slot: Option<(usize, u64)>,
        pub observed_transparent: bool,
        pub client_paint_ms: Option<f64>,
        pub captured: Option<ValidatedGpuFrame>,
    }

    pub(in super::super) enum PollResult {
        Pending,
        Rejected(RejectReason),
        Provisional(Frame),
        Revoked {
            frame_seq: u64,
            reason: RejectReason,
        },
        Ready {
            frame: Frame,
            capture_startup_us: Option<u64>,
            saw_transient: bool,
            saw_blank_pane: bool,
            newest_received_seq: u64,
            reason: HandoffReason,
        },
    }

    #[derive(Default)]
    enum Candidate {
        #[default]
        None,
        Quiescent(Quiescence),
        Confirming(Confirmation),
    }

    struct Quiescence {
        painted_margin_since: Option<i64>,
        emitted_preview: bool,
        first_qpc_100ns: i64,
        exposed_hash: u64,
        frame: Frame,
    }

    struct Confirmation {
        started_qpc_100ns: i64,
        first_stable_qpc_100ns: i64,
        peak: StructuralPeak,
        evidence: PaintEvidence,
        frame: Frame,
    }

    impl Confirmation {
        fn due(
            &self,
            reqs: ConfirmationRequirements,
            origin: Option<i64>,
            now: i64,
            grew: bool,
        ) -> bool {
            let elapsed = reqs.min_elapsed_100ns == 0
                || origin.is_none_or(|sub| now.saturating_sub(sub) >= reqs.min_elapsed_100ns);
            let stable =
                !grew && now.saturating_sub(self.first_stable_qpc_100ns) >= reqs.dwell_100ns;
            let held = now.saturating_sub(self.started_qpc_100ns) >= reqs.max_hold_100ns;
            elapsed && (stable || held)
        }

        fn observe(&mut self, sample: &Sample, mut frame: Frame, track_growth: bool) -> bool {
            let grew = track_growth && self.peak.observe_growth(&sample.analysis);
            if grew {
                self.first_stable_qpc_100ns = sample.qpc;
                self.evidence.saw_reflow_delta = true;
            }
            frame.client_paint_ms = self.frame.client_paint_ms;
            if frame.captured.is_none() {
                frame.captured = self.frame.captured.take();
            }
            self.frame = frame;
            grew
        }
    }

    #[derive(Default)]
    pub(in super::super) struct PaintState {
        candidate: Candidate,
        saw_transient: bool,
        saw_blank_pane: bool,
        first_valid_qpc_100ns: Option<i64>,
        emitted_provisional: bool,
    }

    pub(in super::super) struct Sample {
        pub analysis: FrameAnalysis,
        pub frame_seq: u64,
        pub qpc: i64,
        pub frame_ns: Option<u64>,
        pub slot: (usize, u64),
        pub exact_size: bool,
    }

    impl Sample {
        fn frame(&self, captured: Option<ValidatedGpuFrame>) -> Frame {
            Frame {
                dominant_bg_bgra: self.analysis.dominant_interior_bgra,
                edge_bands: self.analysis.edge_bands,
                interior_edge_density: self.analysis.interior_edge_density,
                content_hash: self.analysis.content_hash,
                frame_ns: self.frame_ns,
                frame_seq: self.frame_seq,
                exposed_cells: Some(self.analysis.exposed_cells),
                readback_slot: Some(self.slot),
                observed_transparent: self.analysis.unexposed_opaque_ratio < 0.90,
                client_paint_ms: None,
                captured,
            }
        }
    }

    impl PaintState {
        pub fn invalidate(&mut self, transient: bool) {
            self.saw_transient |= transient;
            self.first_valid_qpc_100ns = None;
            self.emitted_provisional = false;
            self.candidate = Candidate::None;
        }

        pub fn take_confirming_frame(&mut self) -> Option<Frame> {
            if !matches!(self.candidate, Candidate::Confirming(_)) {
                return None;
            }
            let Candidate::Confirming(done) = std::mem::take(&mut self.candidate) else {
                unreachable!()
            };
            Some(done.frame)
        }

        fn finish_if_due(&mut self, check: &Check<'_>, now: i64, grew: bool) -> Option<PollResult> {
            let Candidate::Confirming(conf) = &self.candidate else {
                return None;
            };
            let evidence = conf.evidence;
            if !conf.due(check.requirements(evidence), check.origin_qpc, now, grew) {
                return None;
            }
            Some(check.ready(
                self.take_confirming_frame()?,
                evidence,
                HandoffReason::ValidatedFrame,
            ))
        }

        // The caller drains the frame pool and all pending GPU work before checking time.
        pub fn on_timer(
            &mut self,
            check: &Check<'_>,
            seq: &FrameSequencer,
            now: i64,
        ) -> Option<PollResult> {
            match &self.candidate {
                Candidate::Confirming(c)
                    if seq.is_quiescent_with_latest(c.frame.frame_seq, false) =>
                {
                    self.finish_if_due(check, now, false)
                }
                Candidate::Quiescent(q)
                    if seq.is_quiescent_with_latest(q.frame.frame_seq, false) =>
                {
                    let wait = check
                        .shared
                        .profiler
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .flat_pane_quiescence_for_category_100ns(
                            check.target.pid,
                            check.target.category,
                        );
                    if now.saturating_sub(q.first_qpc_100ns) < wait
                        && !margin_settled(q.painted_margin_since, now)
                    {
                        return None;
                    }
                    let Candidate::Quiescent(done) = std::mem::take(&mut self.candidate) else {
                        unreachable!()
                    };
                    Some(check.ready(done.frame, self.evidence(), HandoffReason::StaticQuiescence))
                }
                _ => None,
            }
        }

        fn evidence(&self) -> PaintEvidence {
            PaintEvidence {
                saw_transient: self.saw_transient,
                saw_blank_pane: self.saw_blank_pane,
                ..Default::default()
            }
        }

        pub fn on_frame(
            &mut self,
            check: &Check<'_>,
            sample: Sample,
            provisional_only: bool,
            phase: EntryPhase,
            mut copy: impl FnMut() -> Option<ValidatedGpuFrame>,
        ) -> PollResult {
            let target = check.target;
            let shared = check.shared;
            let monitoring = !matches!(phase, EntryPhase::Validating);
            let exact_size = sample.exact_size;
            let analysis = sample.analysis;

            let (baseline_edges, is_transparent) = {
                let prof = shared.profiler.lock().unwrap_or_else(|p| p.into_inner());
                let st = prof.stats(target.pid);
                (st.baseline_edge_density, st.is_transparent)
            };

            let observed_transparent = analysis.unexposed_opaque_ratio < 0.90;

            let mut verdict = evaluate_frame_analysis(&analysis, baseline_edges, is_transparent);
            // A one-pixel difference in the old split can move the seam probe
            // onto a dark line on a fully painted page. Require a fresh exact
            // destination reference and matching structure before starting dwell.
            let matched_seam = matches!(
                target.pair,
                PairCapture::Cached {
                    edge_density_bits,
                    dark_cols,
                    dark_rows,
                } if exact_size
                    && !observed_transparent
                    && !is_transparent
                    && analysis.matches_cached_seam(
                        f32::from_bits(edge_density_bits),
                        dark_cols,
                        dark_rows,
                    )
            );
            let opaque_browser = !target.cache_only
                && exact_size
                && !is_transparent
                && !observed_transparent
                && target.engine_hint == ClientEngineHint::ChromiumElectron;
            let local_reshape = opaque_browser
                && target.source_dpi == target.target_dpi
                && matches!(
                    target.category,
                    TransitionCategory::LayoutReshape | TransitionCategory::RapidReversal
                );
            let painted_tall = local_reshape
                && target.old_width > target.target_width
                && target.old_height < target.target_height
                && analysis.painted_tall_browser_preview();
            if (matched_seam || painted_tall)
                && verdict == FrameVerdict::Rejected(RejectReason::DarkBlankFill)
            {
                verdict = FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill);
            }
            let horizontal_transfer = opaque_browser
                && matches!(target.pair, PairCapture::Transfer { .. })
                && target.source_dpi == target.target_dpi
                && target.old_height == target.target_height;
            match verdict {
                FrameVerdict::Rejected(reason) => {
                    self.invalidate(true);
                    self.saw_blank_pane = true;
                    if !monitoring
                        && horizontal_transfer
                        && reason == RejectReason::DarkBlankFill
                        && analysis.painted_oled_preview()
                        && let Some(frame) = copy()
                    {
                        return PollResult::Provisional(sample.frame(Some(frame)));
                    }
                    if monitoring {
                        PollResult::Revoked {
                            frame_seq: sample.frame_seq,
                            reason,
                        }
                    } else {
                        PollResult::Rejected(reason)
                    }
                }
                FrameVerdict::SuspectFlat(reason) => {
                    // An already accepted flat margin is allowed to stay flat during monitoring.
                    if phase.confirmed_via_quiescence() {
                        return PollResult::Pending;
                    }
                    self.saw_blank_pane = true;
                    if monitoring {
                        self.invalidate(false);
                        return PollResult::Revoked {
                            frame_seq: sample.frame_seq,
                            reason,
                        };
                    }
                    self.first_valid_qpc_100ns = None;
                    self.emitted_provisional = false;
                    let (previous, prev_emitted) = match &self.candidate {
                        Candidate::Quiescent(q) => (q.painted_margin_since, q.emitted_preview),
                        _ => {
                            self.candidate = Candidate::None;
                            (None, false)
                        }
                    };
                    let paired_margin =
                        matches!(target.pair, PairCapture::Cold | PairCapture::Cached { .. })
                            && exact_size
                            && !observed_transparent
                            && !is_transparent
                            && (analysis.painted_margin_preview() || matched_seam);
                    let painted_wide = opaque_browser && analysis.painted_wide_browser_preview();
                    let reshape_margin = painted_tall
                        || (local_reshape
                            && painted_wide
                            && target.old_width < target.target_width
                            && target.old_height > target.target_height);
                    let painted_margin_since = (reason == RejectReason::DarkBlankFill
                        && (paired_margin || reshape_margin))
                        .then_some(previous.unwrap_or(sample.qpc));
                    let browser_preview = reason == RejectReason::DarkBlankFill
                        && (painted_tall
                            || painted_wide
                            || ((horizontal_transfer
                                || (opaque_browser && target.local_horizontal_growth()))
                                && analysis.painted_horizontal_preview()));
                    let emitted_preview =
                        prev_emitted && (painted_margin_since.is_some() || browser_preview);
                    let needs_preview =
                        cold_pair_needs_preview(target.pair, emitted_preview, painted_margin_since)
                            || (browser_preview && !emitted_preview);

                    let captured =
                        if exact_size && (target.pair == PairCapture::None || needs_preview) {
                            copy()
                        } else {
                            None
                        };
                    let mut frame = sample.frame(captured);
                    frame.client_paint_ms = check.paint_ms(sample.qpc);
                    let mut first_qpc_100ns = sample.qpc;
                    if let Candidate::Quiescent(q) = &mut self.candidate
                        && q.exposed_hash == analysis.exposed_hash
                    {
                        // Keep the first sample's visual baseline and paint time while the strip is unchanged.
                        first_qpc_100ns = q.first_qpc_100ns;
                        frame.dominant_bg_bgra = q.frame.dominant_bg_bgra;
                        frame.edge_bands = q.frame.edge_bands;
                        frame.interior_edge_density = q.frame.interior_edge_density;
                        frame.observed_transparent = q.frame.observed_transparent;
                        frame.client_paint_ms = q.frame.client_paint_ms;
                        if frame.captured.is_none() {
                            frame.captured = q.frame.captured.take();
                        }
                    }
                    let preview = if needs_preview {
                        frame.captured.take()
                    } else {
                        None
                    };
                    self.candidate = Candidate::Quiescent(Quiescence {
                        painted_margin_since,
                        emitted_preview: emitted_preview || preview.is_some(),
                        first_qpc_100ns,
                        exposed_hash: analysis.exposed_hash,
                        frame,
                    });
                    if let Some(texture) = preview
                        && let Candidate::Quiescent(q) = &self.candidate
                    {
                        let mut frame = sample.frame(Some(texture));
                        frame.dominant_bg_bgra = q.frame.dominant_bg_bgra;
                        frame.edge_bands = q.frame.edge_bands;
                        frame.interior_edge_density = q.frame.interior_edge_density;
                        return PollResult::Provisional(frame);
                    }
                    PollResult::Rejected(reason)
                }
                FrameVerdict::Valid => {
                    if matches!(self.candidate, Candidate::Quiescent(_)) {
                        self.candidate = Candidate::None;
                    }
                    let cached = matches!(target.pair, PairCapture::Cached { .. });
                    let captured = if exact_size && !(cached && provisional_only && !monitoring) {
                        copy()
                    } else {
                        None
                    };
                    if monitoring {
                        return if captured.is_some() {
                            PollResult::Provisional(sample.frame(captured))
                        } else {
                            PollResult::Pending
                        };
                    }
                    self.valid(check, &sample, captured, provisional_only, qpc_100ns)
                }
            }
        }

        pub fn valid(
            &mut self,
            check: &Check<'_>,
            sample: &Sample,
            captured: Option<ValidatedGpuFrame>,
            provisional_only: bool,
            clock: impl FnOnce() -> Option<i64>,
        ) -> PollResult {
            let target = check.target;
            let first = *self.first_valid_qpc_100ns.get_or_insert(sample.qpc);
            let mut frame = sample.frame(captured);
            frame.client_paint_ms = check.paint_ms(first);
            let evidence = PaintEvidence {
                content_changed: target
                    .previous_content_hash
                    .is_some_and(|prev| prev != frame.content_hash),
                ..self.evidence()
            };
            let start = |frame| {
                Candidate::Confirming(Confirmation {
                    started_qpc_100ns: sample.qpc,
                    first_stable_qpc_100ns: sample.qpc,
                    peak: StructuralPeak::from_analysis(&sample.analysis),
                    evidence,
                    frame,
                })
            };
            if provisional_only {
                // Track growth even on reversal-only probes. The event owns this
                // texture, and only a current frame can accumulate content changes.
                let mut timing = sample.frame(None);
                timing.client_paint_ms = frame.client_paint_ms;
                if let Candidate::Confirming(c) = &mut self.candidate {
                    c.observe(sample, timing, true);
                } else if !target.cache_only {
                    let reqs = check.requirements(evidence);
                    if reqs.needs_reversal_guard || reqs.needs_stability_peak {
                        self.candidate = start(timing);
                    }
                }
                return PollResult::Provisional(frame);
            }
            if target.cache_only {
                return check.ready(
                    frame,
                    PaintEvidence::default(),
                    HandoffReason::ValidatedFrame,
                );
            }
            let base = check.requirements(evidence);
            if !base.needs_reversal_guard && !base.needs_stability_peak {
                self.candidate = Candidate::None;
                return check.ready(frame, evidence, HandoffReason::ValidatedFrame);
            }
            let now = clock().unwrap_or(sample.qpc);
            if let Candidate::Confirming(c) = &mut self.candidate {
                c.evidence.content_changed |= evidence.content_changed;
                let grew = c.observe(sample, frame, base.needs_stability_peak);
                if let Some(ready) = self.finish_if_due(check, now, grew) {
                    return ready;
                }
            } else {
                // A first current snapshot can share its immutable texture with the preview.
                let preview = if !matches!(target.pair, PairCapture::Cached { .. })
                    && !self.emitted_provisional
                {
                    frame.captured.clone()
                } else {
                    None
                };
                self.candidate = start(frame);
                if preview.is_some() {
                    self.emitted_provisional = true;
                    return PollResult::Provisional(sample.frame(preview));
                }
            }
            PollResult::Rejected(if base.needs_reversal_guard {
                RejectReason::AwaitingReversalGuard
            } else {
                RejectReason::AwaitingStabilityDwell
            })
        }
    }
}

// Drain and validate WGC samples before consulting the static-window timer.
#[cfg(windows)]
use super::{
    CaptureContext, CaptureShared, CaptureTarget, InFlightReadback, RejectReason, WgcSession,
    frame_is_invalidating_size, is_inflight_stale_after_invalidation, worker::EntryPhase,
};
#[cfg(windows)]
use crate::render::{
    compositor::validation::{ResizeGridResult, analyze_resize_grid},
    win_capture::{FrameGuard, bounds_settled, qpc_100ns},
};
#[cfg(windows)]
use std::time::Instant;
#[cfg(windows)]
use windows::{
    Graphics::SizeInt32,
    Win32::{Foundation::HWND, UI::HiDpi::GetDpiForWindow},
};

#[cfg(windows)]
impl WgcSession {
    pub(super) fn poll(
        &mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        origin: Instant,
        shared: &CaptureShared,
        grid_buf: &mut ResizeGridResult,
        phase: EntryPhase,
    ) -> PollResult {
        let monitoring = !matches!(phase, EntryPhase::Validating);
        // 1. Drain newly arrived WGC frames into our bounded 1-slot coalesced buffer
        //    (`self.pending_frame`) with monotonic sequence IDs. Invalidating frames
        //    immediately invalidate stale in-flight readbacks; valid-size frames NEVER
        //    cancel an active in-flight readback (preventing starvation at 120 Hz) and
        //    are NEVER dropped when an older readback returns early!
        let mut revoked_in_drain: Option<(u64, RejectReason)> = None;
        let mut rejected_in_drain: Option<RejectReason> = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            let f_qpc = frame.SystemRelativeTime().ok().map(|t| t.duration);
            let is_post_submit = target.cache_only
                || self
                    .submitted_100ns
                    .is_none_or(|sub| f_qpc.is_some_and(|t| t > sub));
            if !is_post_submit {
                rejected_in_drain.get_or_insert(RejectReason::StaleTimestamp);
                continue;
            }
            if f_qpc.is_some() && f_qpc == self.last_seen_frame_qpc_100ns {
                continue;
            }
            self.last_seen_frame_qpc_100ns = f_qpc;

            let (invalidating, reject_reason) = match frame.ContentSize() {
                Ok(sz) => {
                    if sz.Width > self.pool_size.Width || sz.Height > self.pool_size.Height {
                        let next = SizeInt32 {
                            Width: sz.Width.max(self.pool_size.Width),
                            Height: sz.Height.max(self.pool_size.Height),
                        };
                        if self
                            .pool
                            .Recreate(&ctx.winrt_device, self.pool_format, 2, next)
                            .is_ok()
                        {
                            self.pool_size = next;
                        }
                    }
                    if sz.Width <= 0 || sz.Height <= 0 {
                        (true, RejectReason::EmptyContentSize)
                    } else if frame_is_invalidating_size(
                        sz.Width,
                        sz.Height,
                        target.old_width,
                        target.old_height,
                        target.target_width,
                        target.target_height,
                    ) {
                        (true, RejectReason::DimensionsUnsettled)
                    } else {
                        (false, RejectReason::DimensionsUnsettled)
                    }
                }
                Err(_) => (true, RejectReason::EmptyContentSize),
            };

            let seq = self.sequencer.on_frame_received(invalidating);
            if invalidating {
                self.record_invalidation(
                    &mut ctx.validator,
                    f_qpc.or_else(qpc_100ns),
                    reject_reason == RejectReason::DimensionsUnsettled,
                );
                if monitoring {
                    revoked_in_drain = Some((seq, reject_reason));
                } else {
                    rejected_in_drain = Some(reject_reason);
                }
            } else {
                // Valid-size frame coalesces cleanly into the 1-slot pending buffer.
                self.pending_frame = Some((seq, FrameGuard(frame)));
            }
        }

        let dpi_changed = !target.cache_only
            && target.source_dpi != 0
            && target.target_dpi != 0
            && target.source_dpi != target.target_dpi;
        if dpi_changed {
            let cur_dpi = unsafe { GetDpiForWindow(HWND(target.hwnd as *mut _)) };
            if cur_dpi != 0 && cur_dpi != target.target_dpi {
                let seq = self.sequencer.on_external_invalidation();
                self.record_invalidation(&mut ctx.validator, qpc_100ns(), true);
                return if monitoring {
                    PollResult::Revoked {
                        frame_seq: seq,
                        reason: RejectReason::DimensionsUnsettled,
                    }
                } else {
                    PollResult::Rejected(RejectReason::DimensionsUnsettled)
                };
            }
        }

        if let Some((seq, reason)) = revoked_in_drain {
            // If a valid-size newer frame also arrived after the invalidating frame in
            // the same drain, kick off its validation immediately while revoking readiness!
            self.kick_pending_async(ctx, target, origin);
            return PollResult::Revoked {
                frame_seq: seq,
                reason,
            };
        }

        // 2. Poll any still-valid in-flight GPU readback WITHOUT discarding `pending_frame`.
        if let Some(inflight) = self.in_flight.take() {
            if self.sequencer.is_obsolete(inflight.frame_seq)
                || is_inflight_stale_after_invalidation(
                    inflight.frame_qpc,
                    self.last_invalidation_qpc_100ns,
                )
            {
                ctx.validator.discard_ticket(inflight.ticket);
            } else {
                match ctx
                    .validator
                    .try_read_resize_grid(inflight.ticket, true, grid_buf)
                {
                    Ok(true) => {
                        let disp = self.sequencer.on_validation_completed(inflight.frame_seq);

                        if disp != super::CompletionDisposition::Obsolete {
                            let provisional = disp == CompletionDisposition::ProvisionalOnly;
                            let result = self.process_completed_grid(
                                ctx,
                                target,
                                shared,
                                grid_buf,
                                &inflight,
                                provisional,
                                phase,
                            );
                            if provisional {
                                // Submit the queued frame even when returning an event.
                                self.kick_pending_async(ctx, target, origin);
                            }
                            if !matches!(result, PollResult::Pending) {
                                return result;
                            }
                        }
                    }
                    Ok(false) => {
                        // GPU still working — keep waiting without blocking and preserve
                        // `self.pending_frame` so continuous 120 Hz frames never starve.
                        self.in_flight = Some(inflight);
                        return PollResult::Pending;
                    }
                    Err(()) => {}
                }
            }
        }

        // 3. Submit the newest pending WGC frame when no GPU readback is currently in flight.
        if self.in_flight.is_none() && self.pending_frame.is_some() {
            match self.dispatch_pending_frame(ctx, target, origin) {
                Ok(Some(inflight)) => {
                    match ctx
                        .validator
                        .try_read_resize_grid(inflight.ticket, true, grid_buf)
                    {
                        Ok(true) => {
                            let disp = self.sequencer.on_validation_completed(inflight.frame_seq);
                            if disp != super::CompletionDisposition::Obsolete {
                                let provisional_only =
                                    disp == CompletionDisposition::ProvisionalOnly;
                                return self.process_completed_grid(
                                    ctx,
                                    target,
                                    shared,
                                    grid_buf,
                                    &inflight,
                                    provisional_only,
                                    phase,
                                );
                            }
                        }
                        Ok(false) => {
                            self.in_flight = Some(inflight);
                            return PollResult::Pending;
                        }
                        Err(()) => return PollResult::Pending,
                    }
                }
                Ok(None) => return PollResult::Pending,
                Err((seq, reason)) => {
                    return if monitoring {
                        PollResult::Revoked {
                            frame_seq: seq,
                            reason,
                        }
                    } else {
                        PollResult::Rejected(reason)
                    };
                }
            }
        }

        if let Some(reason) = rejected_in_drain
            && reason != RejectReason::StaleTimestamp
        {
            return PollResult::Rejected(reason);
        }

        // 4. Static-window timer checks: ONLY fire when NOT monitoring, NO GPU readback
        //    is in flight, NO newer unvalidated frame is pending, and the pending candidate
        //    still matches `newest_received_seq`!
        if !monitoring
            && self.in_flight.is_none()
            && !self.sequencer.has_pending_frame()
            && let Some(now_qpc) = qpc_100ns()
        {
            let check = self.check(target, shared);
            if let Some(ready) = self.paint.on_timer(&check, &self.sequencer, now_qpc) {
                return ready;
            }
        }

        if let Some(reason) = rejected_in_drain {
            return PollResult::Rejected(reason);
        }

        PollResult::Pending
    }

    #[allow(clippy::too_many_arguments)]
    fn process_completed_grid(
        &mut self,
        ctx: &mut CaptureContext,
        target: &CaptureTarget,
        shared: &CaptureShared,
        grid_buf: &ResizeGridResult,
        inflight: &InFlightReadback,
        provisional_only: bool,
        phase: EntryPhase,
    ) -> PollResult {
        let (width, height) = target.validation_span();
        let analysis = analyze_resize_grid(
            grid_buf,
            width,
            height,
            target.target_width,
            target.target_height,
        );

        let sample = Sample {
            analysis,
            frame_seq: inflight.frame_seq,
            qpc: inflight.frame_qpc,
            frame_ns: inflight.frame_ns,
            slot: (inflight.ticket.slot, inflight.ticket.version),
            exact_size: bounds_settled(
                inflight.valid_w as i32,
                inflight.valid_h as i32,
                target.target_width,
                target.target_height,
            ),
        };
        let check = self.check(target, shared);
        self.paint
            .on_frame(&check, sample, provisional_only, phase, || {
                if !phase.needs_snapshot_copy() {
                    return None;
                }
                ctx.copy_validated_snapshot(shared, target, inflight, &analysis)
            })
    }

    fn check<'a>(&self, target: &'a CaptureTarget, shared: &'a CaptureShared) -> Check<'a> {
        Check {
            target,
            shared,
            origin_qpc: self.submitted_100ns.or(self.opened_qpc_100ns),
            startup_us: self.startup_us,
            newest_received_seq: self.sequencer.newest_received_seq(),
        }
    }
}

//! Sequencing, paint evidence and confirmation deadlines for a single capture.
use super::{AppRepaintProfiler, ClientEngineHint, CompletionDisposition};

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
    /// The page itself was seen to change, which needs no further proof.
    pub laid_out: bool,
}

/// A page that has changed may move once more, usually within two frames.
const LAYOUT_QUIET_MS: i64 = 48;
/// Text that keeps coming in, a video or a list that scrolls must not hold the tile.
const LAYOUT_HOLD_MS: i64 = 120;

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
        laid_out,
    } = evidence;
    // A frame of the size before has other dimensions, and one that only looks like it has
    // the old page. So a new page is proof enough, even right after a reversal.
    if laid_out {
        return ConfirmationRequirements {
            needs_reversal_guard: false,
            needs_stability_peak: true,
            min_elapsed_100ns: 0,
            dwell_100ns: LAYOUT_QUIET_MS * 10_000,
            max_hold_100ns: LAYOUT_HOLD_MS * 10_000,
        };
    }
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
        CaptureShared, CaptureTarget, ConfirmationRequirements, FrameSequencer, HandoffReason,
        PaintEvidence, RejectReason, ResizeFacts, SafeEdgeBands, ValidatedGpuFrame,
        compute_confirmation_requirements,
    };
    use super::LAYOUT_QUIET_MS;
    use crate::render::compositor::validation::{
        ClientEngineHint, FrameAnalysis, FrameVerdict, PageMap, PageState, PageTracker,
        StructuralPeak, evaluate_frame_analysis,
    };

    pub(in super::super) struct ConfirmationContext<'a> {
        pub target: &'a CaptureTarget,
        pub shared: &'a CaptureShared,
        pub origin_qpc: Option<i64>,
        pub startup_us: Option<u64>,
        pub newest_received_seq: u64,
    }

    impl ConfirmationContext<'_> {
        /// How long an unchanged window counts as not painted yet. A busy Electron app
        /// can show a blank page, or its old page cut off, for this long. The tile
        /// looks right meanwhile, so waiting is free, while giving up is not.
        fn unpainted_100ns(&self) -> i64 {
            let target = self.target;
            if target.cache_only || target.engine_hint != ClientEngineHint::ChromiumElectron {
                return 0;
            }
            self.shared.profiler().unpainted_limit_ms(target.pid) * 10_000
        }

        fn requirements(&self, evidence: PaintEvidence) -> ConfirmationRequirements {
            let t = self.target;
            let large_change = (t.target_width - t.old_width).abs() > 300
                || (t.target_height - t.old_height).abs() > 300;
            let facts = ResizeFacts {
                pid: t.pid,
                adaptive_protection: t.adaptive_protection,
                is_reversed_growth: t.is_reversed_growth,
                dpi_changed: t.dpi_changed(),
                large_change,
                // Electron shows its old page cut off after any shrink.
                large_shrink: t.is_shrink()
                    && (large_change
                        || (t.engine_hint == ClientEngineHint::ChromiumElectron
                            && (t.target_width, t.target_height) != (t.old_width, t.old_height))),
                was_uncloaked_resize: t.was_uncloaked_resize,
            };
            let mut reqs = {
                let prof = self.shared.profiler();
                compute_confirmation_requirements(&prof, facts, evidence)
            };
            if facts.large_shrink && !evidence.saw_reflow_delta {
                reqs.min_elapsed_100ns = reqs.min_elapsed_100ns.max(self.unpainted_100ns());
            }
            reqs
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
    #[derive(Clone, Default)]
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
        pub page: Option<PageMap>,
        /// The tile shows this page already, up to a spinner or a caret.
        pub is_shown: bool,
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
        /// Chromium still shows its old page.
        OldPage(OldPage),
    }

    struct OldPage {
        since_qpc_100ns: i64,
        /// How long after the resize the app gets to change it.
        limit_100ns: i64,
        /// The last frame, if a part of it looks new, and when it came.
        partly_new: Option<(i64, Frame)>,
    }

    /// The overlay gives up on an app after 900 ms. This leaves time for its last fade.
    const UNFINISHED_100NS: i64 = 850 * 10_000;
    /// The tile of a new window has nothing to show meanwhile, so what the app has after
    /// this time has to do.
    const NEW_PAGE_100NS: i64 = 130 * 10_000;

    struct Quiescence {
        first_qpc_100ns: i64,
        exposed_hash: u64,
        painted: bool,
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
        fn new(sample: &Sample, evidence: PaintEvidence, frame: Frame) -> Self {
            Self {
                started_qpc_100ns: sample.qpc,
                first_stable_qpc_100ns: sample.qpc,
                peak: StructuralPeak::from_analysis(&sample.analysis),
                evidence,
                frame,
            }
        }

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
            // A page is compared as a whole, so spinners and carets do not count.
            let grew = match (&self.frame.page, &sample.page) {
                (Some(before), Some(now)) => !now.is_same_layout(before),
                _ => track_growth && self.peak.observe_growth(&sample.analysis),
            };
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

    /// A shrunk app whose page has not changed for this long keeps its layout.
    const SAME_LAYOUT_100NS: i64 = 90 * 10_000;

    #[derive(Default)]
    pub(in super::super) struct PaintState {
        candidate: Candidate,
        saw_transient: bool,
        saw_blank_pane: bool,
        first_valid_qpc_100ns: Option<i64>,
        /// The picture the tile shows, and its page.
        shown_hash: Option<u64>,
        shown_page: Option<PageMap>,
        /// The app shows a page for the new size, and not its old one cut off.
        reflowed: bool,
        /// The page tracker has seen that.
        laid_out: bool,
        /// A layout that was accepted has changed again.
        doubted: bool,
        page: PageTracker,
    }

    pub(in super::super) struct Sample {
        pub analysis: FrameAnalysis,
        pub page: Option<PageMap>,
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
                page: self.page.clone(),
                is_shown: false,
            }
        }
    }

    impl PaintState {
        /// Follows a window whose page is known from earlier captures.
        pub fn following(page: PageTracker) -> Self {
            Self {
                page,
                ..Self::default()
            }
        }

        pub fn invalidate(&mut self, transient: bool) {
            self.saw_transient |= transient;
            self.first_valid_qpc_100ns = None;
            self.shown_hash = None;
            self.shown_page = None;
            self.candidate = Candidate::None;
        }

        /// Whether the tile should show this frame now. An old page cut off at the
        /// new size looks worse than the old picture that already covers the tile.
        fn wants_to_show(
            &mut self,
            target: &CaptureTarget,
            sample: &Sample,
            is_transparent: bool,
        ) -> bool {
            if target.cache_only
                || !sample.exact_size
                || self.shown_hash == Some(sample.analysis.content_hash)
            {
                return false;
            }
            if self.laid_out && sample.page.is_some() {
                // The tile already shows a layout for this size. Replace it only once,
                // when the app has settled on another one.
                return !target.shows_layout
                    && self.is_news(sample)
                    && sample.analysis.is_opaque(is_transparent);
            }
            !target.first_frame_may_be_cut_off() && sample.analysis.shows_app_layout(is_transparent)
        }

        /// Whether the page looks different from the one on the tile. A spinner is no
        /// reason to draw the tile again.
        fn is_news(&self, sample: &Sample) -> bool {
            match (&self.shown_page, &sample.page) {
                (Some(shown), Some(page)) => !page.is_same_layout(shown),
                _ => true,
            }
        }

        /// Follows the page of a Chromium window. `None` for all others.
        fn judge(&mut self, target: &CaptureTarget, sample: &Sample) -> Option<PageState> {
            let page = sample.page.as_ref()?;
            if !target.compares_pages() || !sample.exact_size {
                return None;
            }
            let old = (target.old_width, target.old_height);
            if target.is_new {
                return Some(self.page.judge_new(page, old, target.had_page));
            }
            // Without a resize, only a page that is known from before tells anything. The
            // app may have finished long ago. The same goes for a page of another scale.
            if (!target.resizes() || target.dpi_changed()) && !self.page.recognizes(page) {
                return None;
            }
            // Less than one cell cannot change a layout, so the old page is the new one.
            if target.resizes()
                && target.changes_less_than(page.cell_px())
                && self.page.shows_page_of(page, old)
            {
                return Some(PageState::Known);
            }
            Some(self.page.judge_at(page, old, target.target_height))
        }

        /// Chromium shows its old page at the new size. The tile looks better, so nobody
        /// gets to see this frame, and it proves nothing.
        fn on_old_page(
            &mut self,
            sample: &Sample,
            phase: EntryPhase,
            limit_100ns: i64,
            partly_new: Option<Frame>,
        ) -> PollResult {
            let reason = RejectReason::OldPage;
            match phase {
                EntryPhase::PostHandoffWatch { .. } => PollResult::Pending,
                EntryPhase::MonitoringUntilHandoff { .. } => {
                    self.invalidate(false);
                    PollResult::Revoked {
                        frame_seq: sample.frame_seq,
                        reason,
                    }
                }
                EntryPhase::Validating => {
                    self.first_valid_qpc_100ns = None;
                    let since_qpc_100ns = match &self.candidate {
                        Candidate::OldPage(old) => old.since_qpc_100ns,
                        _ => sample.qpc,
                    };
                    self.candidate = Candidate::OldPage(OldPage {
                        since_qpc_100ns,
                        limit_100ns,
                        partly_new: partly_new.map(|frame| (sample.qpc, frame)),
                    });
                    PollResult::Rejected(reason)
                }
            }
        }

        pub fn take_confirming_frame(&mut self) -> Option<Frame> {
            let Candidate::Confirming(conf) = &mut self.candidate else {
                return None;
            };
            let frame = std::mem::take(&mut conf.frame);
            self.candidate = Candidate::None;
            Some(frame)
        }

        fn finish_if_due(
            &mut self,
            check: &ConfirmationContext<'_>,
            now: i64,
            grew: bool,
        ) -> Option<PollResult> {
            let Candidate::Confirming(conf) = &self.candidate else {
                return None;
            };
            let evidence = conf.evidence;
            if !conf.due(check.requirements(evidence), check.origin_qpc, now, grew) {
                return None;
            }
            let mut frame = self.take_confirming_frame()?;
            if let (Some(page), Some(shown)) = (&frame.page, &self.shown_page) {
                frame.is_shown = page.is_same_layout(shown);
            }
            self.shown_page.clone_from(&frame.page);
            Some(check.ready(frame, evidence, HandoffReason::ValidatedFrame))
        }

        // The caller drains the frame pool and all pending GPU work before checking time.
        pub fn on_timer(
            &mut self,
            check: &ConfirmationContext<'_>,
            seq: &FrameSequencer,
            now: i64,
        ) -> Option<PollResult> {
            match &mut self.candidate {
                Candidate::Confirming(c)
                    if seq.is_quiescent_with_latest(c.frame.frame_seq, false) =>
                {
                    let unchanged = now.saturating_sub(c.first_stable_qpc_100ns);
                    if check.target.first_frame_may_be_cut_off()
                        && unchanged >= SAME_LAYOUT_100NS.max(check.unpainted_100ns())
                    {
                        c.evidence.saw_reflow_delta = true;
                        self.reflowed = true;
                    }
                    self.finish_if_due(check, now, false)
                }
                Candidate::Quiescent(q)
                    if seq.is_quiescent_with_latest(q.frame.frame_seq, false) =>
                {
                    let (pid, category) = (check.target.pid, check.target.category);
                    let mut wait = {
                        let prof = check.shared.profiler();
                        prof.flat_pane_quiescence_for_category_100ns(pid, category)
                    };
                    // An empty page looks like one that the app has not painted yet.
                    if !q.painted {
                        wait = wait.max(check.unpainted_100ns());
                    }
                    if now.saturating_sub(q.first_qpc_100ns) < wait {
                        return None;
                    }
                    let frame = std::mem::take(&mut q.frame);
                    self.candidate = Candidate::None;
                    Some(check.ready(frame, self.evidence(), HandoffReason::StaticQuiescence))
                }
                Candidate::OldPage(old) => {
                    let resized = check.origin_qpc.unwrap_or(old.since_qpc_100ns);
                    let limit_100ns = old.limit_100ns;
                    // An animation in the old page would have gone on by now. So this is what
                    // the app has made of the new size, maybe not for the last time.
                    let is_quiet = |new: &mut (i64, Frame)| {
                        seq.is_quiescent_with_latest(new.1.frame_seq, false)
                            && now.saturating_sub(new.0) >= LAYOUT_QUIET_MS * 10_000
                    };
                    if let Some((_, frame)) = old.partly_new.take_if(is_quiet)
                        && !check.target.shows_layout
                        && self.shown_hash != Some(frame.content_hash)
                        && let Some(shown) = self.preview(frame)
                    {
                        return Some(shown);
                    }
                    // Some pages look the same at every size. Then the tile looks like
                    // the window, and there is nothing to show.
                    if now.saturating_sub(resized) < limit_100ns {
                        return None;
                    }
                    self.candidate = Candidate::None;
                    let evidence = self.evidence();
                    let frame = Frame::default();
                    Some(check.ready(frame, evidence, HandoffReason::StaticQuiescence))
                }
                _ => None,
            }
        }

        /// Begins to wait until the app is quiet.
        fn confirming(
            &mut self,
            check: &ConfirmationContext<'_>,
            sample: &Sample,
            captured: Option<ValidatedGpuFrame>,
        ) -> Candidate {
            self.first_valid_qpc_100ns = Some(sample.qpc);
            let mut frame = sample.frame(captured);
            frame.client_paint_ms = check.paint_ms(sample.qpc);
            let evidence = self.evidence_of(check.target, &frame);
            Candidate::Confirming(Confirmation::new(sample, evidence, frame))
        }

        fn evidence_of(&self, target: &CaptureTarget, frame: &Frame) -> PaintEvidence {
            PaintEvidence {
                content_changed: target
                    .previous_content_hash
                    .is_some_and(|prev| prev != frame.content_hash),
                ..self.evidence()
            }
        }

        fn evidence(&self) -> PaintEvidence {
            PaintEvidence {
                saw_transient: self.saw_transient,
                saw_blank_pane: self.saw_blank_pane,
                saw_reflow_delta: self.reflowed,
                laid_out: self.laid_out,
                ..Default::default()
            }
        }

        pub fn on_frame(
            &mut self,
            check: &ConfirmationContext<'_>,
            sample: Sample,
            provisional_only: bool,
            phase: EntryPhase,
            clock: impl FnOnce() -> Option<i64>,
            copy: impl FnOnce() -> Option<ValidatedGpuFrame>,
        ) -> PollResult {
            let target = check.target;
            let shared = check.shared;
            let monitoring = !matches!(phase, EntryPhase::Validating);
            let exact_size = sample.exact_size;
            let analysis = sample.analysis;
            let page = self.judge(target, &sample);
            let (baseline_edges, is_transparent) = {
                let prof = shared.profiler();
                let st = prof.stats(target.pid);
                (st.baseline_edge_density, st.is_transparent)
            };
            // Later on, the tile or the window itself shows what the app has made of it.
            let page = match page {
                Some(PageState::PartlyNew) if monitoring => Some(PageState::New),
                page => page,
            };
            match page {
                Some(PageState::Empty) => return self.on_old_page(&sample, phase, i64::MAX, None),
                Some(
                    state @ (PageState::Unfinished | PageState::Unchanged | PageState::PartlyNew),
                ) => {
                    // The app cannot be done if the new part of its window is empty, or if
                    // it had another layout at this size before.
                    let unfinished = state == PageState::Unfinished || target.shows_layout;
                    let limit_100ns = if target.is_new {
                        NEW_PAGE_100NS
                    } else if unfinished {
                        UNFINISHED_100NS
                    } else {
                        check.unpainted_100ns()
                    };
                    let is_last = state == PageState::PartlyNew && !provisional_only;
                    let partly_new = is_last.then(|| {
                        let mut frame = sample.frame(copy());
                        frame.client_paint_ms = check.paint_ms(sample.qpc);
                        frame
                    });
                    return self.on_old_page(&sample, phase, limit_100ns, partly_new);
                }
                Some(_) if matches!(phase, EntryPhase::MonitoringUntilHandoff { .. }) => {
                    if !self.is_news(&sample) {
                        return PollResult::Pending;
                    }
                    let other = |shown| {
                        let page = sample.page.as_ref();
                        page.is_some_and(|page| page.is_other_page(shown))
                    };
                    if !self.doubted && self.shown_page.as_ref().is_some_and(other) {
                        // The app was not done after all. Wait until this layout is quiet
                        // too, but only once: some pages never are.
                        self.doubted = true;
                        self.laid_out = true;
                        self.reflowed = true;
                        let captured = if exact_size { copy() } else { None };
                        self.candidate = self.confirming(check, &sample, captured);
                        return PollResult::Revoked {
                            frame_seq: sample.frame_seq,
                            reason: RejectReason::AwaitingStabilityDwell,
                        };
                    }
                    self.shown_page.clone_from(&sample.page);
                }
                Some(state) if matches!(phase, EntryPhase::PostHandoffWatch { .. }) => {
                    // Only a settled layout may be stored for the next motion.
                    let settled = state == PageState::Known || !self.is_news(&sample);
                    if provisional_only || !settled {
                        return PollResult::Pending;
                    }
                }
                // The page alone does not tell a flat part from one that is still empty.
                Some(PageState::Known)
                    if !monitoring
                        && !provisional_only
                        && !target.is_reversed_growth
                        && !analysis.has_hole(is_transparent) =>
                {
                    self.reflowed = true;
                    self.shown_page.clone_from(&sample.page);
                    self.candidate = Candidate::None;
                    let is_shown = target.shows_layout && !target.layout_is_old;
                    let captured = if is_shown { None } else { copy() };
                    let mut frame = sample.frame(captured);
                    frame.client_paint_ms = check.paint_ms(sample.qpc);
                    frame.is_shown = is_shown;
                    let evidence = self.evidence();
                    return check.ready(frame, evidence, HandoffReason::ValidatedFrame);
                }
                _ => {}
            }
            let laid_out = page.is_some();
            self.laid_out |= laid_out;
            self.reflowed |= laid_out;

            let show = self.wants_to_show(target, &sample, is_transparent);
            let painted = exact_size && (laid_out || analysis.shows_app_layout(is_transparent));
            let mut verdict = evaluate_frame_analysis(&analysis, baseline_edges, is_transparent);
            // The page has reached the new area. What is dark or flat there belongs to it.
            if laid_out
                && matches!(
                    verdict,
                    FrameVerdict::Rejected(RejectReason::DarkBlankFill)
                        | FrameVerdict::SuspectFlat(
                            RejectReason::DarkBlankFill | RejectReason::FlatUnpaintedPane
                        )
                )
            {
                verdict = FrameVerdict::Valid;
            }
            // Dark pages have dark margins, and can stay that way for good. Give
            // them time to settle instead of rejecting every frame.
            if verdict == FrameVerdict::Rejected(RejectReason::DarkBlankFill)
                && !target.cache_only
                && (painted || (analysis.exposed_blank && analysis.dark_band_in_page))
            {
                verdict = FrameVerdict::SuspectFlat(RejectReason::DarkBlankFill);
            }
            // A light page that is still blank passes for a finished one.
            if verdict == FrameVerdict::Valid
                && !painted
                && analysis.exposed_blank
                && check.unpainted_100ns() > 0
            {
                verdict = FrameVerdict::SuspectFlat(RejectReason::FlatUnpaintedPane);
            }
            match verdict {
                FrameVerdict::Rejected(reason) => {
                    self.invalidate(true);
                    self.saw_blank_pane = true;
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
                    if monitoring && painted {
                        // After the handoff only strictly valid frames may be cached.
                        return if matches!(phase, EntryPhase::PostHandoffWatch { .. }) {
                            PollResult::Pending
                        } else {
                            Self::refresh(&sample, copy())
                        };
                    }
                    // An already accepted flat margin is allowed to stay flat during monitoring.
                    if phase.confirmed_via_quiescence() {
                        return PollResult::Pending;
                    }
                    self.saw_blank_pane |= !painted;
                    if monitoring {
                        self.invalidate(false);
                        return PollResult::Revoked {
                            frame_seq: sample.frame_seq,
                            reason,
                        };
                    }
                    self.first_valid_qpc_100ns = None;
                    if !matches!(self.candidate, Candidate::Quiescent(_)) {
                        self.candidate = Candidate::None;
                    }

                    let captured = if exact_size { copy() } else { None };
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
                    let preview = show.then(|| frame.clone());
                    self.candidate = Candidate::Quiescent(Quiescence {
                        first_qpc_100ns,
                        exposed_hash: analysis.exposed_hash,
                        painted: painted && (self.reflowed || !target.first_frame_may_be_cut_off()),
                        frame,
                    });
                    preview
                        .and_then(|frame| self.preview(frame))
                        .unwrap_or(PollResult::Rejected(reason))
                }
                FrameVerdict::Valid => {
                    if matches!(self.candidate, Candidate::Quiescent(_)) {
                        self.candidate = Candidate::None;
                    }
                    let captured = if exact_size { copy() } else { None };
                    if monitoring {
                        return Self::refresh(&sample, captured);
                    }
                    self.valid(check, &sample, captured, show, provisional_only, clock)
                }
            }
        }

        /// Keeps a tile that already shows the app up to date.
        fn refresh(sample: &Sample, captured: Option<ValidatedGpuFrame>) -> PollResult {
            if captured.is_some() {
                PollResult::Provisional(sample.frame(captured))
            } else {
                PollResult::Pending
            }
        }

        /// Shares the frame's immutable texture with the tile. Return the result, because
        /// from now on the tile counts as showing this frame.
        fn preview(&mut self, frame: Frame) -> Option<PollResult> {
            frame.captured.as_ref()?;
            self.shown_hash = Some(frame.content_hash);
            self.shown_page = frame.page.clone();
            Some(PollResult::Provisional(frame))
        }

        pub fn valid(
            &mut self,
            check: &ConfirmationContext<'_>,
            sample: &Sample,
            captured: Option<ValidatedGpuFrame>,
            show: bool,
            provisional_only: bool,
            clock: impl FnOnce() -> Option<i64>,
        ) -> PollResult {
            let target = check.target;
            let first = *self.first_valid_qpc_100ns.get_or_insert(sample.qpc);
            let mut frame = sample.frame(captured);
            frame.client_paint_ms = check.paint_ms(first);
            let evidence = self.evidence_of(target, &frame);
            let start = |frame| Candidate::Confirming(Confirmation::new(sample, evidence, frame));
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
                return show
                    .then(|| self.preview(frame))
                    .flatten()
                    .unwrap_or(PollResult::Pending);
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
            let preview = show.then(|| frame.clone());
            if let Candidate::Confirming(c) = &mut self.candidate {
                c.evidence.content_changed |= evidence.content_changed;
                c.evidence.saw_reflow_delta |= evidence.saw_reflow_delta;
                let grew = c.observe(sample, frame, base.needs_stability_peak);
                if let Some(ready) = self.finish_if_due(check, now, grew) {
                    return ready;
                }
            } else {
                self.candidate = start(frame);
            }
            if let Some(shown) = preview.and_then(|frame| self.preview(frame)) {
                return shown;
            }
            PollResult::Rejected(if base.needs_reversal_guard {
                RejectReason::AwaitingReversalGuard
            } else {
                RejectReason::AwaitingStabilityDwell
            })
        }
    }
}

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

        if !target.cache_only && target.dpi_changed() {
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

                        if disp != CompletionDisposition::Obsolete {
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
                            if disp != CompletionDisposition::Obsolete {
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
        let analysis = analyze_resize_grid(
            grid_buf,
            target.old_width,
            target.old_height,
            target.target_width,
            target.target_height,
        );

        let sample = Sample {
            analysis,
            page: grid_buf.page.clone(),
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
            .on_frame(&check, sample, provisional_only, phase, qpc_100ns, || {
                if !phase.needs_snapshot_copy() {
                    return None;
                }
                ctx.copy_validated_snapshot(shared, target, inflight, &analysis, grid_buf)
            })
    }

    fn check<'a>(
        &self,
        target: &'a CaptureTarget,
        shared: &'a CaptureShared,
    ) -> ConfirmationContext<'a> {
        ConfirmationContext {
            target,
            shared,
            origin_qpc: self.submitted_100ns.or(self.opened_qpc_100ns),
            startup_us: self.startup_us,
            newest_received_seq: self.sequencer.newest_received_seq(),
        }
    }
}

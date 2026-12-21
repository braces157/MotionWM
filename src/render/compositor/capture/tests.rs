use std::sync::mpsc;
use std::time::Duration;

use super::*;

#[test]
fn capture_retention_defaults_match() {
    let config = CapturePoolConfig::default();
    assert_eq!(config.max_warm_sessions, 2);
    assert_eq!(config.warm_retention_ms, 3_000);
    assert_eq!(
        crate::config::MotionSection::default().capture_retention_ms,
        config.warm_retention_ms
    );
}

#[test]
fn stale_inflight_readback_is_invalidated_by_newer_narrow_or_unsettled_frame() {
    // Growth 1354 -> 2729: frame at 1354x1736 is invalidating, frame at 2729x1736 is settled.
    assert!(frame_is_invalidating_size(
        1354, 1736, 1354, 1736, 2729, 1736
    ));
    assert!(!frame_is_invalidating_size(
        2729, 1736, 1354, 1736, 2729, 1736
    ));
    // Shrink 2729 -> 1354: stale oversized 2729x1736 frame is invalidating!
    assert!(frame_is_invalidating_size(
        2729, 1736, 2729, 1736, 1354, 1736
    ));
    assert!(!frame_is_invalidating_size(
        1354, 1736, 2729, 1736, 1354, 1736
    ));
    // Reshape 1354x1736 -> 2729x858: intermediate oversized 2729x1736 frame MUST be rejected!
    assert!(frame_is_invalidating_size(
        2729, 1736, 1354, 1736, 2729, 858
    ));
    assert!(!frame_is_invalidating_size(
        2729, 858, 1354, 1736, 2729, 858
    ));
    // Empty size is always invalidating.
    assert!(frame_is_invalidating_size(0, 1736, 1354, 1736, 2729, 1736));

    // Frame A dispatched at qpc=1000, then narrow frame B arrives at qpc=1050:
    // A's readback MUST be rejected as stale, while a later frame C at qpc=1100 survives.
    assert!(!is_inflight_stale_after_invalidation(1000, None));
    assert!(is_inflight_stale_after_invalidation(1000, Some(1050)));
    assert!(is_inflight_stale_after_invalidation(1050, Some(1050)));
    assert!(!is_inflight_stale_after_invalidation(1100, Some(1050)));
}

#[cfg(windows)]
#[test]
fn hybrid_capture_manager_spawns_evicts_and_drops_cleanly() {
    let origin = Instant::now();
    let (tx, _rx) = mpsc::channel();
    let mgr = HybridCaptureManager::spawn(origin, None, CapturePoolConfig::default(), move |ev| {
        let _ = tx.send(ev);
    });
    assert_eq!(mgr.active_session_count(), 0);
    mgr.evict_windows(&[WindowId(1)]);
    mgr.clear();
    let t0 = Instant::now();
    drop(mgr);
    assert!(t0.elapsed() < Duration::from_secs(2));
}

#[test]
fn frame_sequencer_never_authorizes_older_frame_when_newer_same_size_frame_is_pending() {
    // Reproduces Issue C (Scenario 1): good frame #1 in flight while blank same-size
    // frame #2 arrives -> #1 MUST resolve as ProvisionalOnly (never Current/Ready),
    // and #2 stays preserved so it gets validated next!
    let mut seq = FrameSequencer::default();
    let s1 = seq.on_frame_received(false);
    assert_eq!(s1, 1);
    seq.mark_submitted(s1);
    assert_eq!(seq.newest_submitted_seq(), 1);
    assert!(!seq.has_pending_frame());

    // Newer same-size frame #2 arrives before #1 finishes GPU readback:
    let s2 = seq.on_frame_received(false);
    assert_eq!(s2, 2);
    assert!(seq.has_pending_frame());

    // #1 finishes readback: MUST NOT authorize handoff (ProvisionalOnly)!
    assert_eq!(
        seq.on_validation_completed(s1),
        CompletionDisposition::ProvisionalOnly
    );
    assert_eq!(seq.newest_completed_seq(), 1);
    assert!(!seq.is_quiescent_with_latest(s1, false));
    // #2 is STILL pending (never dropped)!
    assert!(seq.has_pending_frame());

    // #2 is submitted and finishes readback with no newer frame -> Current!
    seq.mark_submitted(s2);
    assert_eq!(
        seq.on_validation_completed(s2),
        CompletionDisposition::Current
    );
    assert!(seq.is_quiescent_with_latest(s2, false));
}

#[test]
fn frame_sequencer_preserves_static_final_valid_frame_and_coalesces_120hz_without_starvation() {
    // Reproduces Issue C (Scenario 2): blank frame #1 in flight, static app's final
    // valid frame #2 arrives, #1 completes Rejected -> #2 is NEVER dropped!
    let mut seq = FrameSequencer::default();
    let s1 = seq.on_frame_received(false);
    seq.mark_submitted(s1);
    let s2 = seq.on_frame_received(false);
    // Even if #1 completes (and will be Rejected), #2 stays queued for immediate submit.
    assert_eq!(
        seq.on_validation_completed(s1),
        CompletionDisposition::ProvisionalOnly
    );
    assert!(seq.has_pending_frame());
    seq.mark_submitted(s2);
    assert_eq!(
        seq.on_validation_completed(s2),
        CompletionDisposition::Current
    );
    assert!(seq.is_quiescent_with_latest(s2, false));

    // Continuous 120 Hz stream: frames #3..#8 arrive while #3 is in flight.
    // Coalesces boundedly into 1 pending slot (#8), lets #3 finish without starving,
    // then validates #8!
    let s3 = seq.on_frame_received(false);
    seq.mark_submitted(s3);
    for expected in 4..=8 {
        assert_eq!(seq.on_frame_received(false), expected);
    }
    assert!(seq.has_pending_frame());
    assert_eq!(
        seq.on_validation_completed(s3),
        CompletionDisposition::ProvisionalOnly
    );
    seq.mark_submitted(8);
    assert_eq!(
        seq.on_validation_completed(8),
        CompletionDisposition::Current
    );

    // Slot saturation restores pending cleanly, and invalidating frame obsoletes older seq.
    let s9 = seq.on_frame_received(false);
    seq.mark_submitted(s9);
    seq.restore_pending_after_slot_busy(s9);
    assert!(seq.has_pending_frame());
    let s10_inv = seq.on_frame_received(true);
    assert_eq!(seq.newest_invalidating_seq(), s10_inv);
    assert!(!seq.has_pending_frame());
    assert_eq!(
        seq.on_validation_completed(s9),
        CompletionDisposition::Obsolete
    );
}

#[test]
fn a_large_chromium_crop_cannot_confirm_on_the_first_quiet_frame() {
    let mut prof = AppRepaintProfiler::default();
    prof.set_client_engine_hint(10, ClientEngineHint::ChromiumElectron);
    let requirements = |shrink, reflow| {
        compute_confirmation_requirements(
            &prof,
            ResizeFacts {
                pid: 10,
                adaptive_protection: true,
                large_change: true,
                large_shrink: shrink,
                ..Default::default()
            },
            PaintEvidence {
                content_changed: true,
                saw_reflow_delta: reflow,
                ..Default::default()
            },
        )
    };
    // The wide layout was still clipped at 300 ms despite valid bounds at 46 ms.
    assert!(requirements(true, false).min_elapsed_100ns > 300 * 10_000);
    assert_eq!(requirements(true, true).min_elapsed_100ns, 0);
    assert_eq!(requirements(false, false).min_elapsed_100ns, 0);
}

#[test]
fn rapid_reversal_never_bypasses_mixed_dpi_stability_and_keeps_fast_native_path() {
    let mut prof = AppRepaintProfiler::default();
    prof.set_client_engine_hint(10, ClientEngineHint::ChromiumElectron);
    for _ in 0..3 {
        prof.record_settled_frame(10, 400.0, 5.0, true, true);
    }
    prof.set_client_engine_hint(20, ClientEngineHint::NativeFast);
    for _ in 0..3 {
        prof.record_paint_sample(
            20,
            TransitionCategory::SmallAdjustment,
            28.0,
            5.0,
            false,
            false,
            false,
        );
    }

    // Electron rapid reversal + mixed DPI after transient: MUST require BOTH reversal
    // guard AND mixed-DPI stability peak, NEVER dropping to 32 ms!
    let req_electron_rev_dpi = compute_confirmation_requirements(
        &prof,
        ResizeFacts {
            pid: 10,
            adaptive_protection: true,
            is_reversed_growth: true,
            dpi_changed: true,
            large_change: true,
            ..Default::default()
        },
        PaintEvidence {
            saw_transient: true,
            saw_blank_pane: true,
            content_changed: true,
            ..Default::default()
        },
    );
    assert!(req_electron_rev_dpi.needs_reversal_guard);
    assert!(req_electron_rev_dpi.needs_stability_peak);
    assert!(
        req_electron_rev_dpi.min_elapsed_100ns >= 360 * 10_000,
        "min_elapsed={} ms",
        req_electron_rev_dpi.min_elapsed_100ns / 10_000
    );
    assert!(
        req_electron_rev_dpi.dwell_100ns >= 115 * 10_000,
        "dwell={} ms",
        req_electron_rev_dpi.dwell_100ns / 10_000
    );

    // Fast native app same-DPI non-reversed adjustment: zero extra hold!
    let req_native_fast = compute_confirmation_requirements(
        &prof,
        ResizeFacts {
            pid: 20,
            adaptive_protection: true,
            ..Default::default()
        },
        PaintEvidence {
            content_changed: true,
            ..Default::default()
        },
    );
    assert!(!req_native_fast.needs_reversal_guard);
    assert!(!req_native_fast.needs_stability_peak);
    assert_eq!(req_native_fast.min_elapsed_100ns, 0);
    assert_eq!(req_native_fast.dwell_100ns, 0);

    // High-risk monitoring stays enabled for Chromium/DPI/reversals and off for fast native.
    let mut target = CaptureTarget {
        generation: 1,
        content_epoch: 0,
        window: WindowId(1),
        hwnd: 1,
        pid: 20,
        old_width: 1354,
        old_height: 1736,
        target_width: 1408,
        target_height: 1736,
        not_before_ns: 0,
        is_reversed_growth: false,
        previous_content_hash: None,
        deadline_ns: 1_000_000_000,
        monitor_deadline_ns: 0,
        adaptive_protection: true,
        was_uncloaked_resize: false,
        source_dpi: 168,
        target_dpi: 168,
        monitor_id: 0,
        hdr_white_level: None,
        cache_only: false,
        pair: PairCapture::None,
        category: TransitionCategory::SmallAdjustment,
        engine_hint: ClientEngineHint::NativeFast,
    };
    assert!(!should_monitor_until_handoff(&target, false));
    target.engine_hint = ClientEngineHint::ChromiumElectron;
    assert!(should_monitor_until_handoff(&target, false));
    target.engine_hint = ClientEngineHint::NativeFast;
    target.target_dpi = 120;
    assert!(should_monitor_until_handoff(&target, false));
}

#[cfg(windows)]
#[test]
fn covered_margin_waits_for_continuous_evidence() {
    let first = 1_000_000;
    assert!(!margin_settled(None, first + 5_000_000));
    assert!(!margin_settled(Some(first), first + 890_000));
    assert!(margin_settled(Some(first), first + 900_000));
    assert!(!margin_settled(Some(first + 880_000), first + 900_000));

    // Failed copy keeps emitted_preview false so the next covered frame retries.
    assert!(cold_pair_needs_preview(
        PairCapture::Cold,
        false,
        Some(first)
    ));
    assert!(!cold_pair_needs_preview(
        PairCapture::Cold,
        true,
        Some(first)
    ));
    assert!(!cold_pair_needs_preview(PairCapture::Cold, false, None));
    assert!(!cold_pair_needs_preview(
        PairCapture::None,
        false,
        Some(first)
    ));
}

#[cfg(windows)]
#[test]
fn transfer_validates_exposed_strips_even_when_native_size_shrinks() {
    use crate::render::compositor::validation::{
        FrameVerdict, GRID_CELLS, ResizeGridResult, STRIP_CELLS, TileCell, analyze_resize_grid,
        evaluate_frame_analysis,
    };
    let mut target = CaptureTarget {
        generation: 1,
        content_epoch: 0,
        window: WindowId(1),
        hwnd: 1,
        pid: 20,
        old_width: 1200,
        old_height: 1000,
        target_width: 900,
        target_height: 750,
        not_before_ns: 0,
        is_reversed_growth: false,
        previous_content_hash: None,
        deadline_ns: 590_000_000,
        monitor_deadline_ns: 0,
        adaptive_protection: true,
        was_uncloaked_resize: false,
        source_dpi: 192,
        target_dpi: 96,
        monitor_id: 0,
        hdr_white_level: None,
        cache_only: false,
        pair: PairCapture::Transfer {
            source_span: (600, 500),
        },
        category: TransitionCategory::MonitorDpiTransfer,
        engine_hint: ClientEngineHint::ChromiumElectron,
    };
    let rich = TileCell::from_stats(36, 36, 12, 48, [70, 90, 110, 255], 20, 180, 40);
    let black = TileCell::from_stats(36, 0, 0, 0, [0, 0, 0, 255], 0, 0, 0);
    let grid = ResizeGridResult {
        full: [rich; GRID_CELLS],
        has_right_strip: true,
        right_strip: [black; STRIP_CELLS],
        ..Default::default()
    };
    assert!(target.is_shrink());
    let (w, h) = target.validation_span();
    assert_eq!((w, h), (600, 500));
    let analysis = analyze_resize_grid(&grid, w, h, target.target_width, target.target_height);
    assert_eq!(analysis.worst_band_non_black_ratio, 0.);
    assert!(matches!(
        evaluate_frame_analysis(&analysis, 4., false),
        FrameVerdict::Rejected(_)
    ));
    target.pair = PairCapture::None;
    assert_eq!(target.validation_span(), (1200, 1000));
}

#[cfg(windows)]
#[test]
fn resting_reshape_recaptures_only_the_final_size_in_the_same_content_epoch() {
    let mut target = CaptureTarget {
        generation: 1,
        content_epoch: 7,
        window: WindowId(1),
        hwnd: 1,
        pid: 20,
        old_width: 1354,
        old_height: 1736,
        target_width: 2729,
        target_height: 858,
        not_before_ns: 0,
        is_reversed_growth: false,
        previous_content_hash: None,
        deadline_ns: 590_000_000,
        monitor_deadline_ns: 0,
        adaptive_protection: true,
        was_uncloaked_resize: false,
        source_dpi: 168,
        target_dpi: 168,
        monitor_id: 0,
        hdr_white_level: None,
        cache_only: false,
        pair: PairCapture::Cold,
        category: TransitionCategory::LayoutReshape,
        engine_hint: ClientEngineHint::ChromiumElectron,
    };
    let now = 700_000_000;
    assert!(target.resting_after_reshape(now).is_none());
    target.pair = PairCapture::None;
    let idle = target.resting_after_reshape(now).unwrap();
    assert_eq!(idle.validation_span(), (2729, 858));
    assert_eq!(idle.content_epoch, 7);
    assert!(idle.cache_only && idle.generation == 0 && idle.deadline_ns > now);
    assert!(idle.resting_after_reshape(now).is_none());
    target.source_dpi = 120;
    assert!(target.resting_after_reshape(now).is_none());
}

#[cfg(windows)]
#[test]
fn monitor_deadline_honors_paired_reveal_tail_with_bounded_fallback() {
    let mut target = CaptureTarget {
        generation: 1,
        content_epoch: 0,
        window: WindowId(1),
        hwnd: 1,
        pid: 20,
        old_width: 1354,
        old_height: 1736,
        target_width: 2729,
        target_height: 858,
        not_before_ns: 0,
        is_reversed_growth: false,
        previous_content_hash: None,
        deadline_ns: 590_000_000,
        monitor_deadline_ns: 0,
        adaptive_protection: true,
        was_uncloaked_resize: false,
        source_dpi: 168,
        target_dpi: 168,
        monitor_id: 0,
        hdr_white_level: None,
        cache_only: false,
        pair: PairCapture::Cold,
        category: TransitionCategory::LayoutReshape,
        engine_hint: ClientEngineHint::ChromiumElectron,
    };
    assert_eq!(target.effective_monitor_deadline_ns(), 790_000_000);
    target.monitor_deadline_ns = 1_240_000_000;
    assert_eq!(target.effective_monitor_deadline_ns(), 1_240_000_000);
}

#[cfg(windows)]
#[test]
fn same_frame_seq_provisional_and_ready_each_receive_own_texture() {
    let gpu = crate::render::d3d11::D3d11Context::new().expect("D3D11 device");
    let mgr = HybridCaptureManager::spawn(
        Instant::now(),
        Some(gpu.clone()),
        CapturePoolConfig::default(),
        |_| {},
    );
    // Simulate ProvisionalFrame and FrameReady sharing the EXACT same (window, gen, mon, seq)
    // both queued before the UI drains either event.
    {
        let mut frames = mgr.shared.validated_frames.lock().unwrap();
        frames.push(snapshot(&gpu));
        frames.push(ValidatedGpuFrame {
            generation: 7,
            window: WindowId(3),
            monitor_id: 1,
            frame_seq: 5,
            frame_token: 102,
            texture: make_tex(&gpu, 200),
            owner: Arc::new(()),
            width: 200,
            height: 64,
            frame_qpc_100ns: 2000,
            capture_scale: SnapshotScale {
                dpi_x: 96,
                hdr_white_level: None,
            },
            dominant_bg_bgra: None,
            interior_edge_density: 1.5,
            dark_band_mask: (0, 0),
            content_hash: 0xBB,
        });
    }

    // Token 0 (no attached texture) must NOT steal either queued texture!
    assert!(mgr.take_validated_frame(0).is_none());
    let prov = mgr.take_validated_frame(101).expect("provisional texture");
    assert_eq!(prov.width, 100);
    assert_eq!(prov.content_hash, 0xAA);
    let ready = mgr.take_validated_frame(102).expect("ready texture");
    assert_eq!(ready.width, 200);
    assert_eq!(ready.content_hash, 0xBB);
    assert!(mgr.take_validated_frame(102).is_none());
}

#[cfg(windows)]
#[test]
fn monitor_scoped_submission_does_not_supersede_other_monitors_target_setup() {
    let shared = test_shared();
    // Monitor 1 submits a scoped workspace update while monitor 0 is still opening targets.
    {
        let mut guard = shared.state.lock().unwrap();
        guard.batch_seq = 2;
        guard.replace_all = false;
        guard.replace_monitors.push(1);
    }
    assert!(!worker::is_target_superseded(&shared, 1, 0, WindowId(10)));
    assert!(worker::is_target_superseded(&shared, 1, 1, WindowId(20)));

    // Evicting a specific window supersedes only that window.
    {
        let mut guard = shared.state.lock().unwrap();
        guard.evict_windows.push(WindowId(10));
    }
    assert!(worker::is_target_superseded(&shared, 1, 0, WindowId(10)));
    assert!(!worker::is_target_superseded(&shared, 1, 0, WindowId(11)));

    // Whole-batch replacement supersedes every monitor.
    {
        let mut guard = shared.state.lock().unwrap();
        guard.replace_all = true;
        guard.replace_monitors.clear();
    }
    assert!(worker::is_target_superseded(&shared, 1, 0, WindowId(11)));
}

#[cfg(windows)]
fn test_shared() -> Arc<CaptureShared> {
    let shared = CaptureShared::new(CapturePoolConfig::default());
    shared.commands().batch_seq = 1;
    shared
}

#[cfg(windows)]
fn mixed_dpi_target() -> CaptureTarget {
    let mut target = CaptureTarget {
        generation: 1,
        content_epoch: 0,
        window: WindowId(1),
        hwnd: 1,
        pid: 20,
        old_width: 1354,
        old_height: 1736,
        target_width: 1408,
        target_height: 1736,
        not_before_ns: 0,
        is_reversed_growth: false,
        previous_content_hash: None,
        deadline_ns: 1_000_000_000,
        monitor_deadline_ns: 0,
        adaptive_protection: true,
        was_uncloaked_resize: false,
        source_dpi: 168,
        target_dpi: 168,
        monitor_id: 0,
        hdr_white_level: None,
        cache_only: false,
        pair: PairCapture::None,
        category: TransitionCategory::SmallAdjustment,
        engine_hint: ClientEngineHint::NativeFast,
    };

    target.target_dpi = 192;
    target
}

#[cfg(windows)]
fn stable_sample() -> confirm::Sample {
    use crate::render::compositor::validation::{ResizeGridResult, analyze_resize_grid};
    let mut analysis = analyze_resize_grid(&ResizeGridResult::default(), 100, 100, 200, 100);
    analysis.content_hash = 123;
    confirm::Sample {
        analysis,
        frame_seq: 1,
        qpc: 100 * 10_000,
        frame_ns: Some(100_000_000),
        slot: (1, 2),
        exact_size: true,
    }
}

#[cfg(windows)]
fn completed_frame() -> FrameSequencer {
    let mut seq = FrameSequencer::default();
    let frame = seq.on_frame_received(false);
    seq.mark_submitted(frame);
    seq.on_validation_completed(frame);
    seq
}

#[cfg(windows)]
#[test]
fn timer_and_arrival_confirm_identical_evidence_at_the_same_deadline() {
    use confirm::{ConfirmationContext, PaintState, PollResult};
    let shared = test_shared();
    let target = mixed_dpi_target();
    let seq = completed_frame();
    let sample = stable_sample();
    for (origin, now, expected) in [
        (Some(0), 379, false),
        (Some(0), 380, true),
        (None, 214, false),
        (None, 215, true),
    ] {
        let check = ConfirmationContext {
            target: &target,
            shared: &shared,
            origin_qpc: origin,
            startup_us: Some(42),
            newest_received_seq: 1,
        };
        let mut timer = PaintState::default();
        let mut arrival = PaintState::default();
        let now = now * 10_000;
        for state in [&mut timer, &mut arrival] {
            assert!(matches!(
                state.valid(&check, &sample, None, false, || None),
                PollResult::Rejected(RejectReason::AwaitingStabilityDwell)
            ));
        }
        let timed = timer.on_timer(&check, &seq, now);
        let arrived = arrival.valid(&check, &sample, None, false, || Some(now));
        if !expected {
            assert!(timed.is_none());
            assert!(matches!(
                arrived,
                PollResult::Rejected(RejectReason::AwaitingStabilityDwell)
            ));
            continue;
        }
        for result in [timed.unwrap(), arrived] {
            let PollResult::Ready {
                frame,
                capture_startup_us: Some(42),
                newest_received_seq: 1,
                saw_transient: false,
                saw_blank_pane: false,
                reason: HandoffReason::ValidatedFrame,
            } = result
            else {
                panic!("expected validated frame")
            };
            assert_eq!(frame.frame_seq, 1);
            assert_eq!(frame.content_hash, 123);
            assert_eq!(frame.frame_ns, Some(100_000_000));
            assert_eq!(frame.readback_slot, Some((1, 2)));
            assert_eq!(frame.client_paint_ms, origin.map(|_| 100.0));
        }
        assert!(timer.on_timer(&check, &seq, now).is_none());
    }
}

#[cfg(windows)]
#[test]
fn invalidation_during_stability_dwell_discards_the_candidate() {
    use confirm::{ConfirmationContext, PaintState, PollResult};
    let shared = test_shared();
    let target = mixed_dpi_target();
    let check = ConfirmationContext {
        target: &target,
        shared: &shared,
        origin_qpc: None,
        startup_us: None,
        newest_received_seq: 1,
    };
    let mut paint = PaintState::default();
    let mut seq = completed_frame();
    let mut sample = stable_sample();
    assert!(matches!(
        paint.valid(&check, &sample, None, false, || None),
        PollResult::Rejected(RejectReason::AwaitingStabilityDwell)
    ));
    seq.on_external_invalidation();
    paint.invalidate(true);
    assert!(paint.on_timer(&check, &seq, 500 * 10_000).is_none());
    sample.frame_seq = seq.on_frame_received(false);
    seq.mark_submitted(sample.frame_seq);
    seq.on_validation_completed(sample.frame_seq);
    sample.qpc = 500 * 10_000;
    assert!(matches!(
        paint.valid(&check, &sample, None, false, || None),
        PollResult::Rejected(RejectReason::AwaitingStabilityDwell)
    ));
    assert!(paint.on_timer(&check, &seq, 615 * 10_000 - 1).is_none());
    let check = ConfirmationContext {
        newest_received_seq: sample.frame_seq,
        ..check
    };
    assert!(matches!(
        paint.on_timer(&check, &seq, 615 * 10_000),
        Some(PollResult::Ready {
            saw_transient: true,
            ..
        })
    ));
}

#[cfg(windows)]
#[test]
fn structural_growth_restarts_dwell_but_does_not_extend_max_hold() {
    use confirm::{ConfirmationContext, PaintState, PollResult};
    let target = mixed_dpi_target();
    let shared = test_shared();
    let check = ConfirmationContext {
        target: &target,
        shared: &shared,
        origin_qpc: Some(0),
        startup_us: None,
        newest_received_seq: 1,
    };
    for (now, ready) in [(559, false), (560, true)] {
        let mut sample = stable_sample();
        let mut paint = PaintState::default();
        paint.valid(&check, &sample, None, false, || None);
        sample.analysis.interior_edge_density += 10.0;
        sample.qpc = now * 10_000;
        let result = paint.valid(&check, &sample, None, false, || None);
        assert_eq!(matches!(result, PollResult::Ready { .. }), ready);
    }
}

#[cfg(windows)]
fn make_tex(
    gpu: &crate::render::d3d11::D3d11Context,
    w: u32,
) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
    use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: 64,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: 0,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.expect("tex");
    tex.unwrap()
}

#[cfg(windows)]
fn snapshot(gpu: &crate::render::d3d11::D3d11Context) -> ValidatedGpuFrame {
    ValidatedGpuFrame {
        generation: 7,
        window: WindowId(3),
        monitor_id: 1,
        frame_seq: 5,
        frame_token: 101,
        texture: make_tex(gpu, 100),
        owner: Arc::new(()),
        width: 100,
        height: 64,
        frame_qpc_100ns: 1000,
        capture_scale: SnapshotScale {
            dpi_x: 96,
            hdr_white_level: None,
        },
        dominant_bg_bgra: None,
        interior_edge_density: 1.0,
        dark_band_mask: (0, 0),
        content_hash: 0xAA,
    }
}

#[cfg(windows)]
fn test_snapshot() -> ValidatedGpuFrame {
    snapshot(&crate::render::d3d11::D3d11Context::new().expect("D3D11 device"))
}

#[cfg(windows)]
mod worker_tests {
    use super::super::confirm::{Frame, PollResult};
    use super::super::worker::Step;
    use super::super::worker::{
        ActiveEntry, EntryPhase, Tracker, WarmPool, Worker, frame_pool_bytes,
    };
    use super::*;
    #[test]
    fn batch_replaced_immediately_before_cache_publication_consumes_refresh_without_publishing() {
        let shared = test_shared();
        let mut events = Vec::new();
        let mut sink = |e| events.push(e);
        let mut worker = Worker::new(Arc::clone(&shared), Instant::now(), None, &mut sink);
        worker.active_batch_seq = 1;
        let target = mixed_dpi_target();
        worker.active.push(ActiveEntry {
            target,
            started_at: Instant::now(),
            phase: EntryPhase::Validating.after_handoff(Instant::now()),
            tracker: Tracker::Fallback {
                ticks_remaining: None,
            },
        });
        let snapshot = test_snapshot();
        let frame = || Frame {
            captured: Some(snapshot.clone()),
            content_hash: 123,
            ..Default::default()
        };
        assert!(worker.active[0].phase.needs_snapshot_copy());
        shared.state.lock().unwrap().batch_seq = 2;
        worker.handle_poll_result(0, 0, 0.0, PollResult::Provisional(frame()));
        assert!(!worker.active[0].phase.needs_snapshot_copy());
        assert_eq!(worker.next_cache_seq, 2);
        assert!(shared.validated_frames.lock().unwrap().is_empty());
        worker.active_batch_seq = 2;
        worker.handle_poll_result(0, 0, 0.0, PollResult::Provisional(frame()));
        assert_eq!(worker.next_cache_seq, 2);
        worker.active[0].phase = EntryPhase::Validating.after_handoff(Instant::now());
        worker.handle_poll_result(0, 0, 0.0, PollResult::Provisional(frame()));
        worker.handle_poll_result(0, 0, 0.0, PollResult::Provisional(frame()));
        assert_eq!(worker.next_cache_seq, 3);
        assert!(matches!(
            events.as_slice(),
            [CaptureEvent::CacheSnapshotReady {
                frame_seq: 2,
                frame_token: 1,
                content_hash: 123,
                ..
            }]
        ));
        let frames = shared.validated_frames.lock().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].generation, 0);
        assert_eq!(frames[0].frame_seq, 2);
    }

    #[test]
    fn cancelled_cache_only_ready_preserves_the_entry_and_sequence() {
        let shared = test_shared();
        let mut events = Vec::new();
        let mut sink = |event| events.push(event);
        let mut worker = Worker::new(Arc::clone(&shared), Instant::now(), None, &mut sink);
        worker.active_batch_seq = 1;
        let target = CaptureTarget {
            cache_only: true,
            ..mixed_dpi_target()
        };
        worker.active.push(ActiveEntry {
            target,
            started_at: Instant::now(),
            phase: EntryPhase::Validating,
            tracker: Tracker::Fallback {
                ticks_remaining: None,
            },
        });
        let snapshot = test_snapshot();
        let ready = || PollResult::Ready {
            frame: Frame {
                captured: Some(snapshot.clone()),
                ..Default::default()
            },
            capture_startup_us: None,
            saw_transient: false,
            saw_blank_pane: false,
            newest_received_seq: 1,
            reason: HandoffReason::ValidatedFrame,
        };
        shared.commands().batch_seq = 2;
        assert!(matches!(
            worker.handle_poll_result(0, 0, 0.0, ready()),
            Step::Superseded
        ));
        assert!(matches!(worker.active[0].phase, EntryPhase::Validating));
        assert_eq!(worker.next_cache_seq, 1);
        assert!(shared.validated_frames.lock().unwrap().is_empty());
        worker.active_batch_seq = 2;
        assert!(matches!(
            worker.handle_poll_result(0, 0, 0.0, ready()),
            Step::Removed
        ));
        assert!(worker.active.is_empty());
        assert!(matches!(
            events.as_slice(),
            [CaptureEvent::CacheSnapshotReady {
                frame_seq: 1,
                frame_token: 1,
                ..
            }]
        ));
    }

    #[test]
    fn warm_pool_limits_two_buffers_and_evicts_oldest_first() {
        let size = SizeInt32 {
            Width: 2048,
            Height: 1024,
        };
        let sdr = frame_pool_bytes(size, DirectXPixelFormat::B8G8R8A8UIntNormalized);
        let hdr = frame_pool_bytes(size, DirectXPixelFormat::R16G16B16A16Float);
        assert_eq!(sdr, 16 * 1024 * 1024);
        assert_eq!(hdr, 2 * sdr);
        let mut queue = VecDeque::from([sdr, hdr]);
        assert!(make_room(&mut queue, 8, hdr, |n| *n));
        assert_eq!(queue, [hdr]);
        assert!(make_room(&mut queue, 8, hdr + 1, |n| *n));
        assert!(queue.is_empty());
        queue.extend([sdr, sdr]);
        assert!(!make_room(&mut queue, 8, POOL_BYTE_LIMIT + 1, |n| *n));
        assert_eq!(queue.len(), 2);
        assert!(make_room(&mut queue, 8, sdr, |n| *n));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn zero_retention_preserves_post_handoff_watch_and_copy_policy() {
        let warm = WarmPool::new(CapturePoolConfig {
            warm_retention_ms: 0,
            ..Default::default()
        });
        let now = Instant::now();
        let watching = EntryPhase::MonitoringUntilHandoff {
            last_content_hash: 1,
            confirmed_via_quiescence: true,
        };
        assert!(watching.needs_snapshot_copy());
        let passive = watching.after_handoff(now);
        assert!(!passive.needs_snapshot_copy());
        assert!(
            matches!(passive.after_handoff(now + Duration::from_millis(25)),
        EntryPhase::PostHandoffWatch { until, confirmed_via_quiescence: true, .. }
        if until == now + Duration::from_millis(350))
        );
        let timeout = EntryPhase::Validating.after_handoff(now);
        assert!(timeout.needs_snapshot_copy());
        assert!(matches!(timeout, EntryPhase::PostHandoffWatch { until, .. }
        if until == now + Duration::from_millis(350)));
        assert!(warm.park_until(now + Duration::from_millis(350)).is_none());
        assert_eq!(
            WarmPool::new(CapturePoolConfig::default()).park_until(now),
            Some(now + Duration::from_secs(3))
        );
    }
}

#[cfg(windows)]
#[test]
fn provisional_growth_restarts_reversal_dwell_without_retaining_the_preview_texture() {
    use confirm::{ConfirmationContext, PaintState, PollResult};
    let target = CaptureTarget {
        is_reversed_growth: true,
        adaptive_protection: false,
        ..mixed_dpi_target()
    };
    let shared = test_shared();
    let check = ConfirmationContext {
        target: &target,
        shared: &shared,
        origin_qpc: None,
        startup_us: None,
        newest_received_seq: 3,
    };
    for provisional in [true, false] {
        let mut state = PaintState::default();
        let mut sample = stable_sample();
        state.valid(&check, &sample, None, false, || None);
        sample.frame_seq = 2;
        sample.qpc = 155 * 10_000;
        sample.analysis.interior_edge_density += 10.0;
        let result = state.valid(&check, &sample, Some(test_snapshot()), provisional, || None);
        if !provisional {
            // Current reversal-only frames do not track a structural peak.
            assert!(matches!(result, PollResult::Ready { .. }));
            continue;
        }
        let PollResult::Provisional(frame) = result else {
            panic!("queued frame should only preview")
        };
        assert!(frame.captured.unwrap().into_unique_texture().is_some());
        sample.frame_seq = 3;
        sample.qpc = 210 * 10_000 - 1;
        assert!(matches!(
            state.valid(&check, &sample, None, false, || None),
            PollResult::Rejected(RejectReason::AwaitingReversalGuard)
        ));
        sample.qpc += 1;
        let PollResult::Ready { frame, .. } = state.valid(&check, &sample, None, false, || None)
        else {
            panic!("reversal dwell should have elapsed")
        };
        assert!(frame.captured.is_none());
    }
}

#[cfg(windows)]
#[test]
fn evict_windows_prunes_pending_targets_before_worker_consumption() {
    let shared = test_shared();
    let evicted = WindowId(7);
    let kept = WindowId(8);
    {
        let mut guard = shared.commands();
        guard.targets.push(CaptureTarget {
            window: evicted,
            ..mixed_dpi_target()
        });
        guard.targets.push(CaptureTarget {
            window: kept,
            ..mixed_dpi_target()
        });
        guard.warm_targets.push(CaptureTarget {
            window: evicted,
            cache_only: true,
            ..mixed_dpi_target()
        });
        guard.warm_targets.push(CaptureTarget {
            window: kept,
            cache_only: true,
            ..mixed_dpi_target()
        });
    }
    let mgr = HybridCaptureManager {
        shared: Arc::clone(&shared),
        #[cfg(windows)]
        worker: None,
    };
    mgr.evict_windows(&[evicted]);
    let guard = shared.commands();
    assert_eq!(guard.evict_windows, vec![evicted]);
    assert_eq!(
        guard.targets.iter().map(|t| t.window).collect::<Vec<_>>(),
        vec![kept]
    );
    assert_eq!(
        guard
            .warm_targets
            .iter()
            .map(|t| t.window)
            .collect::<Vec<_>>(),
        vec![kept]
    );
}

#[cfg(windows)]
#[test]
fn evict_windows_pruning_last_target_still_replaces_superseded_active_entries() {
    use super::worker::{ActiveEntry, EntryPhase, Tracker, Worker};

    let shared = test_shared();
    let mut events = Vec::new();
    let mut sink = |event| events.push(event);
    let mut worker = Worker::new(Arc::clone(&shared), Instant::now(), None, &mut sink);
    let mgr = HybridCaptureManager {
        shared: Arc::clone(&shared),
        worker: None,
    };

    let old_mon0 = CaptureTarget {
        window: WindowId(1),
        monitor_id: 0,
        ..mixed_dpi_target()
    };
    let old_mon1 = CaptureTarget {
        window: WindowId(2),
        monitor_id: 1,
        ..mixed_dpi_target()
    };
    let entry = |target| ActiveEntry {
        target,
        started_at: Instant::now(),
        phase: EntryPhase::Validating,
        tracker: Tracker::Fallback {
            ticks_remaining: None,
        },
    };

    // Monitor-scoped replacement pruned to empty still retires only that monitor.
    worker.active.push(entry(old_mon0));
    worker.active.push(entry(old_mon1));
    let doomed_mon0 = CaptureTarget {
        window: WindowId(3),
        monitor_id: 0,
        ..mixed_dpi_target()
    };
    mgr.track_monitor(2, 0, vec![doomed_mon0]);
    mgr.evict_windows(&[doomed_mon0.window]);
    let batch = {
        let mut guard = shared.commands();
        std::mem::take(&mut *guard)
    };
    worker.apply_batch(batch);
    assert_eq!(
        worker
            .active
            .iter()
            .map(|e| e.target.window)
            .collect::<Vec<_>>(),
        vec![old_mon1.window]
    );

    // Whole-batch replacement pruned to empty still retires remaining active entries.
    let doomed_all = CaptureTarget {
        window: WindowId(4),
        monitor_id: 1,
        ..mixed_dpi_target()
    };
    mgr.track(3, vec![doomed_all]);
    mgr.evict_windows(&[doomed_all.window]);
    let batch = {
        let mut guard = shared.commands();
        std::mem::take(&mut *guard)
    };
    worker.apply_batch(batch);
    assert!(worker.active.is_empty());

    // finish() clears pending replacement flags so it does not override PostHandoffWatch.
    mgr.track(4, vec![doomed_all]);
    mgr.finish();
    let guard = shared.commands();
    assert!(guard.finish_active);
    assert!(!guard.replace_all);
    assert!(guard.replace_monitors.is_empty());
}

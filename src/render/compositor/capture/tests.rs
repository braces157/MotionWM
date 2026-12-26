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
        category: TransitionCategory::SmallAdjustment,
        engine_hint: ClientEngineHint::NativeFast,
        shows_layout: false,
        layout_is_old: false,
        is_new: false,
        had_page: false,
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
        category: TransitionCategory::LayoutReshape,
        engine_hint: ClientEngineHint::ChromiumElectron,
        shows_layout: false,
        layout_is_old: false,
        is_new: false,
        had_page: false,
    };
    let now = 700_000_000;
    let idle = target.resting_after_reshape(now).unwrap();
    assert_eq!((idle.old_width, idle.old_height), (2729, 858));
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
        category: TransitionCategory::LayoutReshape,
        engine_hint: ClientEngineHint::ChromiumElectron,
        shows_layout: false,
        layout_is_old: false,
        is_new: false,
        had_page: false,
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
            layout: None,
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
        category: TransitionCategory::SmallAdjustment,
        engine_hint: ClientEngineHint::NativeFast,
        shows_layout: false,
        layout_is_old: false,
        is_new: false,
        had_page: false,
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
        page: None,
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
                state.valid(&check, &sample, None, true, false, || None),
                PollResult::Rejected(RejectReason::AwaitingStabilityDwell)
            ));
        }
        let timed = timer.on_timer(&check, &seq, now);
        let arrived = arrival.valid(&check, &sample, None, true, false, || Some(now));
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
        paint.valid(&check, &sample, None, true, false, || None),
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
        paint.valid(&check, &sample, None, true, false, || None),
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
        paint.valid(&check, &sample, None, true, false, || None);
        sample.analysis.interior_edge_density += 10.0;
        sample.qpc = now * 10_000;
        let result = paint.valid(&check, &sample, None, true, false, || None);
        assert_eq!(matches!(result, PollResult::Ready { .. }), ready);
    }
}

#[cfg(windows)]
fn make_tex(
    gpu: &crate::render::d3d11::D3d11Context,
    w: u32,
) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
    make_tex_sized(gpu, w, 64)
}

#[cfg(windows)]
fn make_tex_sized(
    gpu: &crate::render::d3d11::D3d11Context,
    w: u32,
    h: u32,
) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
    use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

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
        layout: None,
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

    fn replace_everything(shared: &CaptureShared) {
        let mut state = shared.commands();
        state.batch_seq = 2;
        state.replace_all = true;
    }

    /// Its app paints nothing else, so the result would not come again.
    #[test]
    fn a_window_that_is_done_does_not_wait_for_a_request_about_another_one() {
        let shared = test_shared();
        let mut events = Vec::new();
        let mut sink = |event| events.push(event);
        let mut worker = Worker::new(Arc::clone(&shared), Instant::now(), None, &mut sink);
        worker.active_batch_seq = 1;
        let window = mixed_dpi_target().window;
        worker.active.push(ActiveEntry {
            target: mixed_dpi_target(),
            started_at: Instant::now(),
            phase: EntryPhase::Validating,
            tracker: Tracker::Fallback {
                ticks_remaining: None,
            },
        });
        let frame = |content_hash| Frame {
            content_hash,
            ..Default::default()
        };
        let ready = || PollResult::Ready {
            frame: frame(3),
            capture_startup_us: None,
            saw_transient: false,
            saw_blank_pane: false,
            newest_received_seq: 1,
            reason: HandoffReason::ValidatedFrame,
        };
        {
            let mut state = shared.commands();
            state.batch_seq = 2;
            state.replace_windows.push(WindowId(window.0 + 1));
        }
        let mut handle = |result| worker.handle_poll_result(0, 0, 0.0, result);
        assert!(matches!(
            handle(PollResult::Rejected(RejectReason::AwaitingStabilityDwell)),
            Step::Next
        ));
        assert!(matches!(
            handle(PollResult::Provisional(frame(2))),
            Step::Next
        ));
        shared.commands().replace_windows.push(window);
        assert!(matches!(handle(ready()), Step::Superseded));
        shared.commands().replace_windows.pop();
        assert!(matches!(handle(ready()), Step::Removed));
        assert!(matches!(
            events.as_slice(),
            [
                CaptureEvent::FrameRejected { .. },
                CaptureEvent::ProvisionalFrame { .. },
                CaptureEvent::FrameReady { .. },
            ]
        ));
    }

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
        replace_everything(&shared);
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
        replace_everything(&shared);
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
        state.valid(&check, &sample, None, true, false, || None);
        sample.frame_seq = 2;
        sample.qpc = 155 * 10_000;
        sample.analysis.interior_edge_density += 10.0;
        let result = state.valid(
            &check,
            &sample,
            Some(test_snapshot()),
            true,
            provisional,
            || None,
        );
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
            state.valid(&check, &sample, None, true, false, || None),
            PollResult::Rejected(RejectReason::AwaitingReversalGuard)
        ));
        sample.qpc += 1;
        let PollResult::Ready { frame, .. } =
            state.valid(&check, &sample, None, true, false, || None)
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

#[cfg(windows)]
#[test]
fn an_app_that_still_paints_keeps_its_capture_when_another_one_gets_its_next_size() {
    use super::worker::{ActiveEntry, EntryPhase, Tracker, Worker};

    let shared = test_shared();
    let mut sink = |_| {};
    let mut worker = Worker::new(Arc::clone(&shared), Instant::now(), None, &mut sink);
    let mgr = HybridCaptureManager {
        shared: Arc::clone(&shared),
        worker: None,
    };
    // Nobody waits for such a target any more, so none of them opens a capture.
    let target = |id| CaptureTarget {
        window: WindowId(id),
        generation: 1,
        deadline_ns: 0,
        ..mixed_dpi_target()
    };
    let active = |worker: &Worker<'_, _>| -> Vec<_> {
        let entries = worker.active.iter();
        entries.map(|e| e.target.window.0).collect()
    };
    for id in [1, 2, 3] {
        worker.active.push(ActiveEntry {
            target: target(id),
            started_at: Instant::now(),
            phase: EntryPhase::Validating,
            tracker: Tracker::Fallback {
                ticks_remaining: None,
            },
        });
    }
    let seq = shared.commands().batch_seq;
    mgr.track_windows(2, vec![target(1)]);
    assert!(worker::is_target_superseded(&shared, seq, 0, WindowId(1)));
    assert!(!worker::is_target_superseded(&shared, seq, 0, WindowId(2)));
    // Another one follows before the worker has seen the first.
    mgr.track_windows(2, vec![target(3)]);
    let batch = std::mem::take(&mut *shared.commands());
    let ids: Vec<_> = batch.targets.iter().map(|t| t.window.0).collect();
    assert_eq!(ids, [1, 3]);
    worker.apply_batch(batch);
    assert_eq!(active(&worker), [2]);

    // A command that gives all of them new sizes ends the rest.
    mgr.track(3, vec![target(1)]);
    mgr.track_windows(3, vec![target(3)]);
    let batch = std::mem::take(&mut *shared.commands());
    assert_eq!(batch.targets.len(), 2);
    worker.apply_batch(batch);
    assert!(worker.active.is_empty());
}

/// A painted frame of a dark page at the new size. Its margins are as dark as an
/// unpainted window, so the strict verdict never accepts it.
#[cfg(windows)]
fn dark_page(hash: u64, page: Option<PageMap>) -> confirm::Sample {
    let mut sample = stable_sample();
    let a = &mut sample.analysis;
    a.exposed_cells = 60;
    a.exposed_opaque_ratio = 1.0;
    a.unexposed_opaque_ratio = 1.0;
    a.worst_band_opaque_ratio = 1.0;
    a.exposed_non_black_ratio = 1.0;
    a.worst_band_non_black_ratio = 1.0;
    a.worst_band_dark_flat_ratio = 1.0;
    a.worst_band_dark_bgr = Some([30; 3]);
    a.worst_band_is_seam = true;
    a.dark_band_in_page = true;
    a.exposed_blank = false;
    a.content_hash = hash;
    sample.page = page;
    sample
}

/// A Chromium window that changed its width, and what its worker has seen of it.
#[cfg(windows)]
struct Resize {
    shared: Arc<CaptureShared>,
    target: CaptureTarget,
    paint: confirm::PaintState,
    phase: worker::EntryPhase,
}

#[cfg(windows)]
impl Resize {
    fn new(from: i32, to: i32) -> Self {
        let shared = test_shared();
        shared
            .profiler()
            .set_client_engine_hint(20, ClientEngineHint::ChromiumElectron);
        Self {
            shared,
            target: CaptureTarget {
                old_width: from,
                target_width: to,
                target_dpi: 168,
                category: TransitionCategory::SplitToFull,
                engine_hint: ClientEngineHint::ChromiumElectron,
                ..mixed_dpi_target()
            },
            paint: confirm::PaintState::default(),
            phase: worker::EntryPhase::Validating,
        }
    }

    fn check(&self) -> confirm::ConfirmationContext<'_> {
        confirm::ConfirmationContext {
            target: &self.target,
            shared: &self.shared,
            origin_qpc: Some(0),
            startup_us: None,
            newest_received_seq: 1,
        }
    }

    fn frame(&mut self, ms: i64, mut sample: confirm::Sample) -> confirm::PollResult {
        sample.qpc = ms * 10_000;
        let mut paint = std::mem::take(&mut self.paint);
        let result = paint.on_frame(
            &self.check(),
            sample,
            false,
            self.phase,
            || Some(ms * 10_000),
            || Some(test_snapshot()),
        );
        self.paint = paint;
        result
    }

    /// When the app counts as done if no other frame comes.
    fn done_ms(&mut self, from: i64) -> Option<i64> {
        let mut paint = std::mem::take(&mut self.paint);
        let done = (from..1_000).find(|ms| {
            let ready = paint.on_timer(&self.check(), &completed_frame(), ms * 10_000);
            matches!(ready, Some(confirm::PollResult::Ready { .. }))
        });
        self.paint = paint;
        done
    }
}

#[cfg(windows)]
#[test]
fn a_dark_page_is_shown_at_once_and_settles_without_a_strictly_valid_frame() {
    use confirm::PollResult;
    // Without a compute shader, nothing is known about the page.
    let mut resize = Resize::new(1354, 2729);
    let mut blank = dark_page(1, None);
    blank.analysis.exposed_blank = true;
    assert!(matches!(resize.frame(0, blank), PollResult::Rejected(_)));
    let PollResult::Provisional(shown) = resize.frame(0, dark_page(2, None)) else {
        panic!("a painted page must not wait for the strict verdict")
    };
    assert_eq!(shown.content_hash, 2);
    // The same picture again is no news. A changed one is.
    let again = resize.frame(0, dark_page(2, None));
    assert!(matches!(again, PollResult::Rejected(_)));
    let changed = resize.frame(0, dark_page(3, None));
    assert!(matches!(changed, PollResult::Provisional(_)));
    assert_eq!(resize.done_ms(100), Some(160));
}

/// A window of this width in pixels whose page is laid out for another one.
#[cfg(windows)]
fn laid_out(width: i32, page_width: i32) -> Option<PageMap> {
    use crate::render::compositor::validation::page_tests::page;
    Some(page(width as u32 / 16, 60, page_width as u32 / 16))
}

#[cfg(windows)]
#[test]
fn chromium_is_done_when_its_page_is_and_not_when_its_frame_is() {
    use confirm::PollResult;
    for (from, to) in [(1354, 2729), (2729, 1354)] {
        let mut resize = Resize::new(from, to);
        for (i, ms) in [10, 60, 150, 240].into_iter().enumerate() {
            // Spinners and hover effects change the picture all the time.
            let old = dark_page(i as u64, laid_out(to, from));
            let result = resize.frame(ms, old);
            assert!(
                matches!(result, PollResult::Rejected(RejectReason::OldPage)),
                "{from} -> {to} at {ms} ms"
            );
        }
        let new = resize.frame(280, dark_page(9, laid_out(to, to)));
        assert!(matches!(new, PollResult::Provisional(_)), "shown at once");
        assert_eq!(resize.done_ms(281), Some(328), "quiet for 48 ms");
    }
}

#[cfg(windows)]
#[test]
fn a_layout_from_the_last_visit_is_done_at_once_and_replaced_only_once() {
    use crate::render::compositor::validation::PageTracker;
    use confirm::{PaintState, PollResult};
    let mut resize = Resize::new(1354, 2729);
    resize.target.shows_layout = true;
    let last_visit = laid_out(2729, 2729);
    resize.paint = PaintState::following(PageTracker::new(Vec::new(), last_visit.clone()));
    let old = resize.frame(30, dark_page(1, laid_out(2729, 1354)));
    assert!(matches!(old, PollResult::Rejected(RejectReason::OldPage)));
    let PollResult::Ready { frame, reason, .. } = resize.frame(90, dark_page(2, last_visit)) else {
        panic!("the tile shows exactly this")
    };
    assert_eq!(reason, HandoffReason::ValidatedFrame);
    assert!(frame.captured.is_none(), "nothing new to show");
    // The user has typed since that visit. A few words can differ, so the tile and the
    // next motion get the app's own picture.
    resize.target.layout_is_old = true;
    resize.paint = PaintState::following(PageTracker::new(Vec::new(), laid_out(2729, 2729)));
    let page = laid_out(2729, 2729);
    let PollResult::Ready { frame, .. } = resize.frame(90, dark_page(2, page)) else {
        panic!("the layout is still the same")
    };
    assert!(frame.captured.is_some() && !frame.is_shown);
    resize.target.layout_is_old = false;
    // If the old page comes back, the app was not done.
    resize.phase = worker::EntryPhase::MonitoringUntilHandoff {
        last_content_hash: 2,
        confirmed_via_quiescence: false,
    };
    let back = resize.frame(100, dark_page(3, laid_out(2729, 1354)));
    assert!(matches!(back, PollResult::Revoked { .. }));

    // The app has other text now. It scrolls into place in two steps.
    resize.paint = PaintState::following(PageTracker::new(Vec::new(), laid_out(2729, 2000)));
    resize.phase = worker::EntryPhase::Validating;
    let shown = |r| matches!(r, PollResult::Provisional(_));
    assert!(!shown(resize.frame(90, dark_page(4, laid_out(2729, 2400)))));
    assert!(!shown(
        resize.frame(120, dark_page(5, laid_out(2729, 2729)))
    ));
    assert_eq!(resize.done_ms(121), Some(168), "after the second step");
}

/// The page alone does not show a hole, because a flat part of it looks the same.
#[cfg(windows)]
#[test]
fn a_known_layout_with_an_empty_part_is_not_done() {
    use crate::render::compositor::validation::PageTracker;
    use confirm::{PaintState, PollResult};
    let mut resize = Resize::new(1354, 2729);
    let known = laid_out(2729, 1354);
    resize.paint = PaintState::following(PageTracker::new(Vec::new(), known.clone()));
    let mut empty = dark_page(1, known.clone());
    empty.analysis.exposed_opaque_ratio = 0.0;
    empty.analysis.worst_band_opaque_ratio = 0.0;
    assert!(matches!(
        resize.frame(60, empty),
        PollResult::Rejected(RejectReason::UnpaintedAlpha)
    ));
    let painted = resize.frame(90, dark_page(2, known));
    assert!(matches!(painted, PollResult::Ready { .. }));
}

/// The tile shows the frame before the last one, so it still needs the last one.
#[cfg(windows)]
#[test]
fn a_page_that_moves_until_the_time_is_up_is_shown_as_it_is_then() {
    use confirm::PollResult;
    let mut resize = Resize::new(1354, 2729);
    let _ = resize.frame(30, dark_page(1, laid_out(2729, 1354)));
    for (ms, hash, width) in [(60, 2, 2000), (100, 3, 2200), (140, 4, 2400)] {
        let shown = resize.frame(ms, dark_page(hash, laid_out(2729, width)));
        assert!(matches!(shown, PollResult::Provisional(_)), "at {ms} ms");
    }
    let last = resize.frame(181, dark_page(5, laid_out(2729, 2729)));
    let PollResult::Ready { frame, .. } = last else {
        panic!("nobody waits longer than 120 ms")
    };
    assert_eq!(frame.content_hash, 5);
    assert!(frame.captured.is_some() && !frame.is_shown);
}

#[cfg(windows)]
#[test]
fn an_accepted_app_that_changes_again_has_to_be_quiet_again() {
    use confirm::PollResult;
    let mut resize = Resize::new(1354, 2729);
    let _ = resize.frame(30, dark_page(1, laid_out(2729, 1354)));
    let _ = resize.frame(60, dark_page(2, laid_out(2729, 2200)));
    assert_eq!(resize.done_ms(61), Some(108));
    resize.phase = worker::EntryPhase::MonitoringUntilHandoff {
        last_content_hash: 2,
        confirmed_via_quiescence: false,
    };
    // A spinner is no reason to wait.
    let spinner = resize.frame(150, dark_page(3, laid_out(2729, 2200)));
    assert!(matches!(spinner, PollResult::Pending));
    let wrapped = resize.frame(160, dark_page(4, laid_out(2729, 2729)));
    assert!(matches!(wrapped, PollResult::Revoked { .. }));
    resize.phase = worker::EntryPhase::Validating;
    assert_eq!(resize.done_ms(161), Some(208));
}

/// A finished page in which a video has this share of the rows.
#[cfg(windows)]
fn with_video(width: i32, rows: u32, frame: u32) -> Option<PageMap> {
    use crate::render::compositor::validation::page_tests::window;
    Some(window(width as u32 / 16, 60, |x, y| {
        let text = 60 + ((y * 90 + x) * 37 % 150) as u8;
        match y {
            10.. if y < 10 + rows => ((frame * 41 % 70) as u8, (150 + (x * y * frame) % 100) as u8),
            _ if y % 2 == 1 => (20, 20),
            _ => (20, text),
        }
    }))
}

#[cfg(windows)]
#[test]
fn a_page_that_never_rests_holds_the_tile_only_once_more() {
    use confirm::PollResult;
    let accepted = worker::EntryPhase::MonitoringUntilHandoff {
        last_content_hash: 0,
        confirmed_via_quiescence: false,
    };
    // A video in the page is shown, and no reason to doubt the layout.
    let mut resize = Resize::new(1354, 2729);
    let _ = resize.frame(10, dark_page(1, laid_out(2729, 1354)));
    let _ = resize.frame(60, dark_page(2, with_video(2729, 12, 1)));
    assert!(resize.done_ms(61).is_some());
    resize.phase = accepted;
    for n in 2..8 {
        let next = resize.frame(
            150 + i64::from(n),
            dark_page(9 + u64::from(n), with_video(2729, 12, n)),
        );
        assert!(matches!(next, PollResult::Provisional(_)), "frame {n}");
    }
    // One that fills the window looks like a new page every time.
    let mut resize = Resize::new(1354, 2729);
    let _ = resize.frame(10, dark_page(1, laid_out(2729, 1354)));
    let _ = resize.frame(60, dark_page(2, with_video(2729, 50, 1)));
    assert!(resize.done_ms(61).is_some());
    let mut revoked = 0;
    for n in 2..8 {
        resize.phase = accepted;
        let next = resize.frame(
            150 + i64::from(n),
            dark_page(9 + u64::from(n), with_video(2729, 50, n)),
        );
        revoked += u32::from(matches!(next, PollResult::Revoked { .. }));
    }
    assert_eq!(revoked, 1);
}

#[cfg(windows)]
#[test]
fn the_watch_after_a_motion_stores_only_a_settled_layout() {
    use confirm::PollResult;
    let mut resize = Resize::new(1354, 2729);
    let _ = resize.frame(10, dark_page(1, laid_out(2729, 1354)));
    let _ = resize.frame(60, dark_page(2, laid_out(2729, 2729)));
    assert!(resize.done_ms(61).is_some());
    resize.phase = resize.phase.after_handoff(Instant::now());
    let other = resize.frame(200, dark_page(3, laid_out(2729, 2200)));
    assert!(matches!(other, PollResult::Pending), "still moving");
    let same = resize.frame(210, dark_page(4, laid_out(2729, 2729)));
    assert!(matches!(same, PollResult::Provisional(_)));
}

#[cfg(windows)]
#[test]
fn a_new_part_that_stays_empty_is_never_taken_for_the_layout() {
    let mut resize = Resize::new(1354, 2729);
    for _ in 0..4 {
        let mut known = resize.shared.profiler();
        known.record_settled_frame(resize.target.pid, 60.0, 1.0, false, false);
    }
    let _ = resize.frame(20, dark_page(1, laid_out(2729, 1354)));
    assert_eq!(
        resize.done_ms(21),
        Some(850),
        "even if the app is usually quick"
    );
}

#[cfg(windows)]
#[test]
fn a_window_that_returns_before_it_has_painted_is_recognized() {
    use confirm::PollResult;
    let mut resize = Resize::new(1354, 2729);
    // It got this size while it was hidden.
    let page = |target: &CaptureTarget, w, page_w| {
        let sized = CaptureTarget {
            target_width: w,
            ..*target
        };
        (sized, laid_out(w, page_w).unwrap())
    };
    resize.target.source_dpi = 96;
    resize.target.target_dpi = 96;
    let (painted, last_page) = page(&resize.target, 1354, 1354);
    resize.shared.pages().remember(&painted, last_page, true);
    resize.target.old_width = 2729;
    let tracker = resize.shared.pages().tracker(&resize.target);
    resize.paint = confirm::PaintState::following(tracker);
    let old = resize.frame(20, dark_page(1, laid_out(2729, 1354)));
    assert!(matches!(old, PollResult::Rejected(RejectReason::OldPage)));
    let new = resize.frame(90, dark_page(2, laid_out(2729, 2729)));
    assert!(!matches!(new, PollResult::Rejected(RejectReason::OldPage)));
}

/// A key stays down, and every size replaces the last one before the app is quiet.
#[cfg(windows)]
#[test]
fn a_page_that_was_only_passed_is_old_at_the_next_size() {
    use crate::render::compositor::validation::PageState;
    use confirm::PollResult;
    let mut resize = Resize::new(1354, 2000);
    resize.target.source_dpi = 96;
    resize.target.target_dpi = 96;
    let passed = laid_out(2000, 2000).unwrap();
    let target = resize.target;
    resize
        .shared
        .pages()
        .remember(&target, passed.clone(), false);
    let known = |resize: &Resize| resize.shared.pages().tracker(&resize.target);
    let mut again = known(&resize);
    assert_ne!(
        again.judge(&passed, (1354, 960)),
        PageState::Known,
        "it could still have moved"
    );

    resize.target.old_width = 2000;
    resize.target.target_width = 2729;
    resize.paint = confirm::PaintState::following(known(&resize));
    let old = resize.frame(20, dark_page(1, laid_out(2729, 2000)));
    assert!(matches!(old, PollResult::Rejected(RejectReason::OldPage)));
    let new = resize.frame(60, dark_page(2, laid_out(2729, 2729)));
    assert!(matches!(new, PollResult::Provisional(_)));

    // Only the last of these pages counts. Every settled one stays.
    let sized = |width| CaptureTarget {
        target_width: width,
        ..target
    };
    let page = |width| laid_out(width, width).unwrap();
    let mut pages = resize.shared.pages();
    pages.remember(&sized(900), page(900), true);
    pages.remember(&sized(1000), page(1000), false);
    pages.remember(&sized(1100), page(1100), false);
    pages.remember(&sized(900), page(900), false);
    let sizes: Vec<_> = pages.0[&target.window]
        .iter()
        .map(|k| (k.size.0, k.settled))
        .collect();
    assert_eq!(sizes, [(900, false), (900, true)]);
    pages.remember(&sized(900), page(900), true);
    assert_eq!(pages.0[&target.window].len(), 1);
}

/// Most of a chat looks the same at every size, and only its narrow column wraps again.
#[cfg(windows)]
#[test]
fn a_part_that_has_changed_is_shown_once_it_is_quiet() {
    use crate::render::compositor::validation::page_tests::chat;
    use confirm::PollResult;
    let begin = || {
        let mut resize = Resize::new(512, 544);
        resize.target.source_dpi = 96;
        resize.target.target_dpi = 96;
        resize.target.old_height = 960;
        resize.target.target_height = 960;
        let last = CaptureTarget {
            target_width: 512,
            ..resize.target
        };
        let mut pages = resize.shared.pages();
        pages.remember(&last, chat(32, 32, |_, _| None), true);
        let tracker = pages.tracker(&resize.target);
        drop(pages);
        resize.paint = confirm::PaintState::following(tracker);
        resize
    };
    let shown_ms = |resize: &mut Resize, from: i64| {
        let mut paint = std::mem::take(&mut resize.paint);
        let shown = (from..240).find(|ms| {
            let next = paint.on_timer(&resize.check(), &completed_frame(), ms * 10_000);
            matches!(next, Some(PollResult::Provisional(_)))
        });
        resize.paint = paint;
        shown
    };
    let is_old =
        |result: &PollResult| matches!(result, PollResult::Rejected(RejectReason::OldPage));

    // The old page, and then the new one.
    let mut resize = begin();
    let old = resize.frame(10, dark_page(1, Some(chat(34, 32, |_, _| None))));
    assert!(is_old(&old));
    let new = resize.frame(30, dark_page(2, Some(chat(34, 34, |_, _| None))));
    assert!(is_old(&new), "it could be an animation");
    assert_eq!(shown_ms(&mut resize, 31), Some(78));
    assert_eq!(shown_ms(&mut resize, 79), None, "only once");
    assert_eq!(resize.done_ms(80), Some(600), "the app still has its time");

    // A picture in the old page that moves.
    let mut resize = begin();
    for n in 0..12 {
        let moves = move |x: u32, y: u32| {
            let inside = (8..16).contains(&x) && (20..28).contains(&y);
            inside.then_some((0, 60 + ((x + y * n) * 41 % 190) as u8))
        };
        let ms = 10 + i64::from(n) * 33;
        let frame = resize.frame(ms, dark_page(3 + u64::from(n), Some(chat(34, 32, moves))));
        assert!(is_old(&frame), "{n}");
        let mut paint = std::mem::take(&mut resize.paint);
        for later in ms..ms + 33 {
            let next = paint.on_timer(&resize.check(), &completed_frame(), later * 10_000);
            assert!(next.is_none(), "{n}");
        }
        resize.paint = paint;
    }
}

#[cfg(windows)]
#[test]
fn a_page_that_looks_the_same_at_every_size_gives_up_waiting() {
    let mut resize = Resize::new(2729, 1354);
    let _ = resize.frame(20, dark_page(1, laid_out(1354, 1354)));
    assert_eq!(resize.done_ms(21), Some(600));
    for _ in 0..4 {
        let mut known = resize.shared.profiler();
        known.record_settled_frame(resize.target.pid, 60.0, 1.0, false, false);
    }
    let _ = resize.frame(20, dark_page(1, laid_out(1354, 1354)));
    assert_eq!(resize.done_ms(21), Some(250), "a quick app");
}

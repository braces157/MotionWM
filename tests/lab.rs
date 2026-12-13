use motionwm::lab::{
    DismissReason, LAB_TRANSFER_DURATION_MS, LabLifecycleState, LifecycleAction, PreviewLifecycle,
    VisibilitySample, VisibilitySummary, WATCHDOG_OVERDUE_GRACE_MS, nonactivating_test_patch,
};
use motionwm::layout::Rect;

#[test]
fn lifecycle_start_retarget_and_obsolete_callback_rejection() {
    let mut lc = PreviewLifecycle::new();
    assert_eq!(lc.state(), LabLifecycleState::Idle);

    // Start transition gen 1 (duration 240 ms)
    let a1 = lc.start_or_retarget(1_000, LAB_TRANSFER_DURATION_MS, &[101, 102]);
    assert_eq!(a1, LifecycleAction::ShowPreview { generation: 1 });
    assert!(lc.is_visible());

    // Retarget mid-flight at 1_080 ms -> gen 2
    let a2 = lc.start_or_retarget(1_080, LAB_TRANSFER_DURATION_MS, &[101, 102]);
    assert_eq!(a2, LifecycleAction::UpdatePreview { generation: 2 });
    assert_eq!(lc.generation(), 2);

    // Obsolete completion callback from gen 1 MUST NOT dismiss gen 2!
    assert_eq!(lc.on_complete_callback(1), LifecycleAction::NoOp);
    assert_eq!(lc.on_deadline_check(1, 2_000), LifecycleAction::NoOp);
    assert!(lc.is_visible());

    // Matching completion callback for gen 2 cleanly hides preview.
    assert_eq!(
        lc.on_complete_callback(2),
        LifecycleAction::HidePreview {
            generation: 2,
            reason: DismissReason::Completed
        }
    );
    assert!(!lc.is_visible());
}

#[test]
fn lifecycle_source_disappearance_cancel_and_shutdown() {
    let mut lc = PreviewLifecycle::new();
    lc.start_or_retarget(0, 240, &[10, 20]);

    // Removing one source keeps preview alive for remaining source.
    assert_eq!(
        lc.on_source_disappeared(10),
        LifecycleAction::UpdatePreview { generation: 1 }
    );
    assert_eq!(lc.active_sources(), &[20]);

    // Removing final source immediately dismisses preview.
    assert_eq!(
        lc.on_source_disappeared(20),
        LifecycleAction::HidePreview {
            generation: 1,
            reason: DismissReason::SourcesGone
        }
    );
    assert!(!lc.is_visible());

    // Cancel active preview immediately.
    lc.start_or_retarget(500, 240, &[30]);
    assert_eq!(
        lc.cancel(),
        LifecycleAction::HidePreview {
            generation: 2,
            reason: DismissReason::Cancelled
        }
    );

    // Shutdown dismisses active preview and refuses subsequent starts.
    lc.start_or_retarget(900, 240, &[40]);
    assert_eq!(
        lc.shutdown(),
        LifecycleAction::HidePreview {
            generation: 3,
            reason: DismissReason::Shutdown
        }
    );
    assert_eq!(lc.state(), LabLifecycleState::Shutdown);
    assert_eq!(
        lc.start_or_retarget(1_000, 240, &[50]),
        LifecycleAction::NoOp
    );
}

#[test]
fn lifecycle_watchdog_kills_stalled_preview_at_exact_grace_limit() {
    let mut lc = PreviewLifecycle::new();
    lc.start_or_retarget(1_000, LAB_TRANSFER_DURATION_MS, &[77]);

    // Scheduled end is 1_240 ms; watchdog fires at 1_240 + 350 = 1_590 ms.
    assert_eq!(lc.poll_watchdog(1_589), LifecycleAction::NoOp);
    assert!(lc.is_visible());

    assert_eq!(
        lc.poll_watchdog(1_000 + LAB_TRANSFER_DURATION_MS + WATCHDOG_OVERDUE_GRACE_MS),
        LifecycleAction::ForceWatchdogKill {
            generation: 1,
            overdue_ms: WATCHDOG_OVERDUE_GRACE_MS,
        }
    );
    assert!(!lc.is_visible());
}

#[test]
fn nonactivating_test_patch_fits_inside_negative_x_and_primary_monitors() {
    let portrait = Rect::new(-1012, 20, 992, 1880);
    let primary = Rect::new(119, 32, 2729, 1736);

    for usable in [portrait, primary] {
        let patch = nonactivating_test_patch(usable);
        assert!(!patch.is_empty());
        assert!(patch.left() >= usable.left());
        assert!(patch.top() >= usable.top());
        assert!(patch.right() <= usable.right());
        assert!(patch.bottom() <= usable.bottom());
    }
}

#[test]
fn visibility_summary_tracks_responsive_and_stalled_spans() {
    let samples = vec![
        VisibilitySample {
            elapsed_ms: 0,
            any_visible: false,
            visible_count: 0,
        },
        VisibilitySample {
            elapsed_ms: 10,
            any_visible: true,
            visible_count: 2,
        },
        VisibilitySample {
            elapsed_ms: 250,
            any_visible: true,
            visible_count: 2,
        },
        VisibilitySample {
            elapsed_ms: 260,
            any_visible: false,
            visible_count: 0,
        },
    ];
    let summary = VisibilitySummary::from_samples(samples);
    assert_eq!(summary.first_visible_ms, Some(10));
    assert_eq!(summary.last_visible_ms, Some(250));
    assert_eq!(summary.observed_visible_span_ms(), Some(240));
    assert_eq!(summary.max_continuous_visible_ms, 240);
}

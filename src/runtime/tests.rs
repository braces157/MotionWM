use super::*;

#[test]
fn hover_highlight_moves_border_without_changing_focus_and_throttles() {
    let mut hover = HoverHighlight::default();
    let focused = Some(WindowId(1));

    // Initial highlight is the focused window.
    assert_eq!(hover.highlighted(focused, true), Some(WindowId(1)));
    assert_eq!(hover.highlighted(focused, false), Some(WindowId(1)));

    // Hovering unfocused window B moves highlight from A to B.
    assert_eq!(
        hover.update((200, 150), Some(WindowId(2)), focused, 10),
        Some((Some(WindowId(1)), Some(WindowId(2))))
    );
    assert_eq!(hover.highlighted(focused, true), Some(WindowId(2)));
    // Disabling hover_highlight immediately falls back to focused window A.
    assert_eq!(hover.highlighted(focused, false), Some(WindowId(1)));

    // Within 16 ms throttle window, update is ignored without discarding cursor change.
    assert_eq!(
        hover.update((400, 150), Some(WindowId(3)), focused, 20),
        None
    );
    assert_eq!(hover.wait_ms(20, 250), 6);
    assert_eq!(hover.highlighted(focused, true), Some(WindowId(2)));

    // At >= 16 ms, moving to window C moves highlight from B to C.
    assert_eq!(
        hover.update((400, 150), Some(WindowId(3)), focused, 26),
        Some((Some(WindowId(2)), Some(WindowId(3))))
    );
    assert_eq!(hover.highlighted(focused, true), Some(WindowId(3)));

    // Unchanged cursor produces no redundant decoration update.
    assert_eq!(
        hover.update((400, 150), Some(WindowId(3)), focused, 60),
        None
    );

    // Moving onto focused window A returns highlight from C back to A.
    assert_eq!(
        hover.update((50, 150), Some(WindowId(1)), focused, 80),
        Some((Some(WindowId(3)), Some(WindowId(1))))
    );
    assert_eq!(hover.hovered(), None);
    assert_eq!(hover.highlighted(focused, true), Some(WindowId(1)));

    // Hovering B then moving to empty space (None) returns highlight to focused A.
    assert_eq!(
        hover.update((220, 150), Some(WindowId(2)), focused, 100),
        Some((Some(WindowId(1)), Some(WindowId(2))))
    );
    assert_eq!(
        hover.update((0, 0), None, focused, 120),
        Some((Some(WindowId(2)), Some(WindowId(1))))
    );

    // Clearing on keyboard focus change drops hover and cached cursor cleanly without mutating focus.
    assert_eq!(
        hover.update((225, 150), Some(WindowId(2)), focused, 140),
        Some((Some(WindowId(1)), Some(WindowId(2))))
    );
    assert_eq!(hover.clear(), Some(WindowId(2)));
    assert_eq!(hover.clear(), None);
    assert_eq!(hover.highlighted(focused, true), Some(WindowId(1)));
    // Returning to the same pixel after clear() re-highlights once the throttle expires.
    assert_eq!(
        hover.update((225, 150), Some(WindowId(2)), focused, 160),
        Some((Some(WindowId(1)), Some(WindowId(2))))
    );
}

#[cfg(windows)]
mod live {
    use super::*;
    use crate::win32::PlatformError;
    const FP: HandleFingerprint = HandleFingerprint { hwnd: 41, pid: 22 };

    #[derive(Default)]
    struct PlacementBackend {
        bounds: Option<Rect>,
        reject: bool,
    }

    impl PlatformBackend for PlacementBackend {
        fn is_window_valid(&self, fp: HandleFingerprint) -> bool {
            fp == FP
        }

        fn is_window_minimized(&self, _: isize) -> bool {
            false
        }

        fn is_window_maximized(&self, _: isize) -> bool {
            false
        }

        fn extended_frame_bounds(&self, _: isize) -> Option<Rect> {
            self.bounds
        }

        fn set_bounds(&mut self, fp: HandleFingerprint, target: Rect) -> Result<(), PlatformError> {
            if self.reject {
                return Err(PlatformError::AccessDenied(fp.hwnd));
            }
            self.bounds = Some(target);
            Ok(())
        }

        fn set_cloaked(&mut self, _: HandleFingerprint, _: bool) -> Result<(), PlatformError> {
            Ok(())
        }

        fn focus_window(&mut self, _: HandleFingerprint) -> Result<(), PlatformError> {
            Ok(())
        }

        fn foreground_hwnd(&self) -> Option<isize> {
            None
        }
    }

    fn empty_model() -> WorkspaceModel {
        let area = Rect::new(0, 0, 1200, 800);
        WorkspaceModel::new(
            vec![crate::layout::MonitorSpec {
                id: "primary".into(),
                monitor_rect: area,
                work_rect: area,
                dpi: 96,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 8,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap()
    }

    fn rejecting_desktop() -> (Controller<PlacementBackend>, WorkspaceModel) {
        let controller = Controller::new(
            empty_model(),
            PlacementBackend {
                reject: true,
                ..Default::default()
            },
            RecoveryJournal::in_memory(),
        );
        let mut next = empty_model();
        next.open_window(WindowId(1), Some(FP), None, None, None)
            .unwrap();
        (controller, next)
    }

    #[test]
    fn failed_install_commits_model_before_reporting_placement_error() {
        let (mut controller, next) = rejecting_desktop();
        assert!(matches!(
            controller.install_desktop(next, MotionConfig::default().motion, 0, false),
            Err(crate::controller::ControllerError::Platform(
                PlatformError::AccessDenied(41)
            ))
        ));
        assert_eq!(controller.model().focused_window(), Some(WindowId(1)));
        assert_eq!(controller.model().generation(), 1);
        assert!(controller.has_pending_settle());
        assert_eq!(controller.backend().bounds, None);
    }

    #[test]
    fn same_display_retry_preserves_intervening_command_after_failed_install() {
        let (mut controller, next) = rejecting_desktop();
        let mut desktop = DesktopState::default();
        let motion = MotionConfig::default().motion;
        assert!(
            desktop
                .install(&mut controller, next, motion, 10_000_000, false)
                .is_err()
        );
        assert!(desktop.placement_pending);
        assert_eq!(desktop.refresh_at, Some(1010));
        controller.backend_mut().reject = false;
        let change = controller
            .execute_command(ManagerCommand::ToggleFullscreen, 20_000_000)
            .unwrap();
        let expected = change.after[0].rect;
        controller.backend_mut().bounds = None;
        let retry = refreshed_model(
            controller.model(),
            &desktop.displays,
            empty_model(),
            &desktop.displays,
            &mut desktop.disconnected,
        )
        .unwrap();
        let due = desktop.refresh_at.unwrap();
        assert!(!desktop.take_due_refresh(due - 1, controller.model()));
        assert!(desktop.take_due_refresh(due, controller.model()));
        desktop
            .install(&mut controller, retry, motion, due * 1_000_000, false)
            .unwrap();
        assert!(!desktop.placement_pending);
        assert_eq!(desktop.refresh_at, None);
        assert_eq!(controller.model().generation(), change.generation + 1);
        assert_eq!(controller.backend().bounds, Some(expected));
        assert!(matches!(
            controller.model().window(WindowId(1)).unwrap().mode,
            WindowMode::Fullscreen { .. }
        ));
    }

    #[test]
    fn overlapping_checked_reloads_only_confirm_the_matching_revision_once() {
        use sha2::{Digest, Sha256};
        let path =
            std::env::temp_dir().join(format!("motionwm-overlap-{}.toml", std::process::id()));
        let (tx, rx) = mpsc::channel();
        let queue = |bytes: &str| {
            let (reply, rx) = mpsc::channel();
            let req = IpcRequest::ReloadChecked {
                path: path.clone(),
                sha256: crate::hex_bytes(&Sha256::digest(bytes.as_bytes())),
            };
            tx.send(IpcCommand::Request { req, reply }).unwrap();
            rx
        };
        let first = queue("# one");
        let second = queue("# two");
        let mut desktop = DesktopState::default();
        let accept = |bytes: &str, target: Rect, desktop: &mut DesktopState| {
            std::fs::write(&path, bytes).unwrap();
            let outcome = drain_requests(&rx, false, |req| {
                reload_config(Some(&path), req).unwrap();
                IpcResponse::ok("accepted")
            });
            assert!(outcome.reloaded);
            desktop.supersede_reload();
            desktop.defer_reload(outcome.reload_reply.unwrap(), 0, vec![(FP, target)]);
        };
        let a = Rect::new(0, 0, 600, 600);
        let b = Rect::new(0, 0, 1200, 600);
        accept("# one", a, &mut desktop);
        assert!(first.try_recv().is_err());
        accept("# two", b, &mut desktop);
        let old = first.try_recv().unwrap();
        assert!(!old.ok && old.message.contains("Superseded"));
        desktop.settle_reload(10, |_| Some(a), || Ok(()));
        assert!(second.try_recv().is_err());
        desktop.settle_reload(20, |_| Some(b), || Ok(()));
        desktop.settle_reload(30, |_| Some(b), || Ok(()));
        assert!(second.try_recv().unwrap().ok);
        for replies in [first, second] {
            assert!(matches!(
                replies.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn checked_reload_cannot_succeed_if_keyboard_exits_during_placement() {
        let (reply, rx) = mpsc::channel();
        let mut desktop = DesktopState::default();
        let target = Rect::new(0, 0, 600, 600);
        desktop.defer_reload(reply, 0, vec![(FP, target)]);
        desktop.settle_reload(10, |_| Some(target), || Err("keyboard worker exited"));
        let response = rx.try_recv().unwrap();
        assert!(!response.ok);
        assert!(response.message.contains("keyboard"));
        assert!(desktop.pending_reload.is_none());
    }

    #[test]
    fn command_focus_and_bar_decisions_are_independent() {
        use crate::layout::Direction::Left;
        use ManagerCommand::*;
        use TransitionKind::{ReflowOrSwap, SmallAdjustment};
        let window = WindowId(1);
        let mut model = empty_model();
        model
            .open_window(window, Some(FP), None, None, None)
            .unwrap();
        let mut t =
            crate::commands::CommandDispatcher::dispatch(&mut model, FocusWindow { window }, 0)
                .unwrap();
        let route = RouteWindow {
            window,
            handle: FP,
            monitor: 0,
            workspace: 1,
        };
        let drop = DropTile { x: 1, y: 2 };
        // Each pair gives the expected decision with unchanged and changed focus.
        let never = [false, false];
        let always = [true, true];
        let on_change = [false, true];
        let update = "workspace_updated";
        let moved = "focused_container_moved";
        let activated = "workspace_activated";
        let focus = "focus_changed";
        let switch = SwitchWorkspace {
            monitor: None,
            workspace: 1,
        };
        let send = SendToWorkspace {
            monitor: None,
            workspace: 1,
        };
        let follow = MoveAndFollow {
            window: None,
            monitor: None,
            workspace: 1,
        };
        let close = CloseWindow {
            window: Some(window),
        };
        for (command, os, desktop, suppress, event) in [
            (FocusWindow { window }, always, false, never, focus),
            (Stack(Left), always, false, never, update),
            (Unstack, always, false, never, update),
            (drop, always, false, on_change, update),
            (switch, always, true, always, activated),
            (RecentWorkspace, always, true, always, activated),
            (MoveWorkspace { monitor: 0 }, always, true, always, moved),
            (send, always, true, always, moved),
            (follow, always, false, always, moved),
            (CycleStack { reverse: false }, always, false, always, update),
            (route, always, true, always, update),
            (
                FocusDirection { direction: Left },
                always,
                false,
                on_change,
                focus,
            ),
            (
                MoveDirection { direction: Left },
                always,
                false,
                on_change,
                moved,
            ),
            (
                SwapDirection { direction: Left },
                always,
                false,
                on_change,
                moved,
            ),
            (MoveToSlot { slot: 0 }, always, false, on_change, moved),
            (ToggleFloating, always, false, on_change, update),
            (ToggleFullscreen, always, false, on_change, update),
            (ToggleMinimized, always, false, on_change, update),
            (close, on_change, false, on_change, update),
            (
                MinimizeWindow { window },
                on_change,
                false,
                on_change,
                update,
            ),
            (TogglePause, never, false, never, "pause_changed"),
            (
                ToggleSplitAxis,
                never,
                false,
                never,
                "tiling_direction_changed",
            ),
            (EndUserDrag, never, false, never, update),
        ] {
            for focus_changed in [false, true] {
                t.focused_window_before = (!focus_changed).then_some(window);
                let policy = FocusPolicy::after(command, &t);
                let idx = usize::from(focus_changed);
                assert_eq!(
                    policy.placement(ReflowOrSwap, || Some(FP.hwnd)),
                    (os[idx], desktop),
                    "{command:?}"
                );
                assert_eq!(
                    policy.suppress_foreground(false),
                    suppress[idx],
                    "{command:?}"
                );
                let (extra, primary) = bar_events(command, &t, Some(window), true, false);
                assert_eq!(primary, event, "{command:?}");
                assert_eq!(
                    extra[0],
                    matches!(command, FocusWindow { .. }).then_some("workspace_activated")
                );
                assert_eq!(
                    extra[2],
                    (focus_changed
                        && (event == "focused_container_moved"
                            || matches!(command, CycleStack { .. })))
                    .then_some("focus_changed")
                );
            }
        }
        assert_eq!(
            FocusPolicy::after(route, &t).placement(ReflowOrSwap, || None),
            (false, true)
        );
        assert!(!FocusPolicy::after(route, &t).suppress_foreground(true));
        assert_eq!(
            FocusPolicy::after(drop, &t).placement(SmallAdjustment, || None),
            (false, false)
        );
        t.focused_window_before = t.focused_window_after;
        t.focused_monitor_before = 1;
        let removal = FocusPolicy::after(close, &t);
        assert_eq!(removal.placement(ReflowOrSwap, || None), (false, false));
        assert!(removal.suppress_foreground(false));
        t.after[0].rect.x += 20;
        assert_eq!(
            bar_events(drop, &t, Some(window), false, false).1,
            "workspace_updated"
        );
        t.after[0].monitor += 1;
        assert_eq!(
            bar_events(drop, &t, Some(window), false, true),
            (
                [
                    None,
                    Some("tiling_direction_changed"),
                    Some("focus_changed")
                ],
                "focused_container_moved"
            )
        );
    }

    #[test]
    fn checked_reload_requires_the_active_file_and_exact_revision() {
        let path =
            std::env::temp_dir().join(format!("motionwm-reload-{}.toml", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let req = IpcRequest::ReloadChecked {
            path: path.clone(),
            sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
        };
        assert!(reload_config(None, &req).is_err());
        assert!(
            reload_config(Some(Path::new("other.toml")), &req)
                .unwrap_err()
                .contains("different")
        );
        assert!(reload_config(Some(&path), &req).is_ok());
        std::fs::write(&path, "# another revision").unwrap();
        assert!(
            reload_config(Some(&path), &req)
                .unwrap_err()
                .contains("changed")
        );
        assert!(reload_config(Some(&path), &IpcRequest::Reload).is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reload_waits_until_windows_reports_the_requested_frame() {
        let fp = HandleFingerprint { hwnd: 41, pid: 22 };
        let target = Rect::new(0, 0, 1200, 600);
        let check = PendingReload {
            reply: mpsc::channel().0,
            targets: vec![(fp, target)],
            deadline_ms: 1200,
        };
        assert!(
            check
                .result(40, |_| Some(Rect::new(0, 0, 600, 600)))
                .is_none()
        );
        assert!(check.result(100, |_| Some(target)).unwrap().ok);
        assert!(!check.result(1200, |_| None).unwrap().ok);
    }

    #[test]
    fn reload_fails_when_placement_needs_a_retry() {
        let error =
            crate::controller::ControllerError::Journal(std::io::ErrorKind::PermissionDenied);
        let response = reload_response(Some(error));
        assert!(!response.ok);
        assert!(response.message.contains("retry"));
        assert!(reload_response(None).ok);
    }

    #[test]
    fn queued_local_moves_match_individual_moves_and_stop_before_an_edge_or_other_action() {
        use crate::commands::{CommandDispatcher, ManagerCommand as M};
        use crate::layout::{Direction::*, MonitorSpec};
        let area = Rect::new(0, 0, 1200, 800);
        let mut m = WorkspaceModel::new(
            vec![MonitorSpec {
                id: "primary".into(),
                monitor_rect: area,
                work_rect: area,
                dpi: 96,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 8,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap();
        for n in 1..=4 {
            m.open_window(WindowId(n), None, None, None, None).unwrap();
        }
        let left = M::MoveDirection { direction: Left };
        let right = M::SwapDirection { direction: Right };
        let up = M::MoveDirection { direction: Up };
        for (burst, remaining) in [
            (vec![left, left, right, left, left, left], vec![left]),
            (vec![left, right, up], vec![up]),
            (
                vec![left, left, M::ToggleFloating, right],
                vec![M::ToggleFloating, right],
            ),
            (vec![right, left], vec![left]),
        ] {
            let mut serial = m.clone();
            let mut batched = m.clone();
            let mut queue = burst.iter().copied().skip(1).peekable();
            let cmd = batch_moves(&m, burst[0], &mut queue, |m| Some(*m));
            assert_eq!(queue.collect::<Vec<_>>(), remaining);
            let mut expected = Vec::new();
            for &action in &burst[..burst.len() - remaining.len()] {
                expected = CommandDispatcher::dispatch(&mut serial, action, 0)
                    .unwrap()
                    .after;
            }
            let actual = CommandDispatcher::dispatch(&mut batched, cmd, 0).unwrap();
            assert_eq!(actual.after, expected);
            assert_eq!(actual.focused_window_after, serial.focused_window());
        }
    }

    #[test]
    fn queued_arrows_and_workspace_switches_start_at_dispatch_even_in_the_same_loop() {
        let origin = Instant::now() - Duration::from_millis(43);
        let direction = crate::layout::Direction::Right;
        for command in [
            ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 2,
            },
            ManagerCommand::MoveDirection { direction },
            ManagerCommand::SwapDirection { direction },
            ManagerCommand::FocusDirection { direction },
        ] {
            assert!(command_start_ns(command, 0, origin) >= 43_000_000);
        }
    }

    #[test]
    fn resize_queued_during_preview_setup_gets_its_own_deadline() {
        use crate::layout::ResizeAxis;
        use crate::timeline::{FrameStatus, MotionTimeline, Pose, TrackTarget, TransitionKind};

        let mut timeline = MotionTimeline::with_capacity(1);
        let kind = TransitionKind::SmallAdjustment;
        let step = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(119, 32, 1246, 1736)),
            end: Pose::opaque(Rect::new(119, 32, 1300, 1736)),
            native_scale: true,
        };
        timeline.start_or_retarget(1, 0, kind, &[step]);
        // The next repeat arrives while the same input queue is draining.
        let origin = Instant::now() - Duration::from_millis(43);
        let resize = ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 2,
        };
        let start = command_start_ns(resize, 0, origin);
        timeline.start_or_retarget(
            2,
            start,
            kind,
            &[TrackTarget {
                start: step.end,
                end: Pose::opaque(Rect::new(119, 32, 1354, 1736)),
                ..step
            }],
        );
        let mut frames = Vec::new();
        let first_deadline = kind.duration_ns();
        let status = timeline.evaluate_frame(first_deadline, &mut frames);
        assert!(
            matches!(status, FrameStatus::Active { .. }),
            "{status:?} at the previous deadline"
        );
        assert!(matches!(
            timeline.evaluate_frame(start + first_deadline, &mut frames),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frames[0].pose.rect.width, 1354);
    }

    #[test]
    fn only_terminal_reshapes_bypass_capture() {
        use crate::timeline::Pose;
        let mut app = registered(1);
        app.bar_meta.process_name = "WindowsTerminal".into();
        let mut windows = WindowRegistry::new();
        windows
            .hwnd_by_win
            .extend([(WindowId(1), 42), (WindowId(2), 43)]);
        windows.by_hwnd.extend([(42, app), (43, registered(2))]);
        let mut target = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(0, 0, 2700, 565)),
            end: Pose::opaque(Rect::new(0, 0, 896, 1736)),
            native_scale: true,
        };
        let reflow = TransitionKind::ReflowOrSwap;
        let command = ManagerCommand::Layout(None);
        assert!(native_terminal_reshape(
            command,
            reflow,
            &[target],
            &windows
        ));
        assert!(!native_terminal_reshape(
            command,
            TransitionKind::MonitorTransfer,
            &[target],
            &windows
        ));
        windows.by_hwnd.get_mut(&43).unwrap().bar_meta.process_name = "chrome".into();
        let browser = TrackTarget {
            window: WindowId(2),
            ..target
        };
        assert!(!native_terminal_reshape(
            command,
            reflow,
            &[target, browser],
            &windows
        ));
        target.start = Pose::opaque(Rect::new(0, 0, 895, 1736));
        target.end = Pose::opaque(Rect::new(0, 0, 1354, 1736));
        for action in [
            ManagerCommand::Stack(crate::layout::Direction::Left),
            ManagerCommand::SendToWorkspace {
                monitor: None,
                workspace: 4,
            },
        ] {
            assert!(native_terminal_reshape(action, reflow, &[target], &windows));
            assert!(!native_terminal_reshape(
                action,
                reflow,
                &[target, browser],
                &windows
            ));
        }
        target.start = Pose::opaque(Rect::new(0, 0, 2700, 565));
        target.end = Pose::opaque(Rect::new(0, 580, 2700, 565));
        assert!(!native_terminal_reshape(
            command,
            reflow,
            &[target],
            &windows
        ));
    }

    fn registered(window: u32) -> ManagedMeta {
        ManagedMeta {
            window_id: WindowId(window),
            fingerprint: HandleFingerprint { hwnd: 42, pid: 7 },
            drag_pointer: None,
            identity_at_open: WindowIdentity::default(),
            float_options: None,
            had_caption: true,
            bar_meta: BarWindowMeta {
                process_name: String::new(),
                class_name: String::new(),
                title: String::new(),
            },
        }
    }

    #[test]
    fn bars_follow_stack_demand_across_workspaces() {
        use crate::layout::{Direction, MonitorSpec};
        let area = Rect::new(0, 0, 1200, 800);
        let mut m = WorkspaceModel::new(
            vec![MonitorSpec {
                id: "primary".into(),
                monitor_rect: area,
                work_rect: area,
                dpi: 96,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 8,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap();
        let mut config = MotionConfig::default();
        config.appearance.border_width = 0;
        config.appearance.stack_tabs = true;
        for id in 1..=2 {
            m.open_window(WindowId(id), None, None, None, None).unwrap();
        }
        assert!(!model_needs_bars(&m, &config));
        m.stack(Direction::Left).unwrap();
        assert!(model_needs_bars(&m, &config));
        m.switch_workspace(None, 2).unwrap();
        assert!(model_needs_bars(&m, &config));
        config.appearance.stack_tabs = false;
        assert!(!model_needs_bars(&m, &config));
        m.switch_workspace(None, 1).unwrap();
        m.unstack().unwrap();
        assert!(!m.has_any_stack());
        config.appearance.border_width = 2;
        assert!(model_needs_bars(&m, &config));
    }

    #[test]
    fn change_bursts_preserve_last_occurrences_and_event_boundaries() {
        use SystemEvent::*;
        let (tx, rx) = mpsc::channel();
        let mut pending = PendingHides::default();
        let managed = HashMap::new();
        let loc = LocationChanged { hwnd: 1 };
        let other = LocationChanged { hwnd: 2 };
        let title = WindowTitleChanged { hwnd: 1 };
        for barrier in [
            WindowShown { hwnd: 1 },
            WindowDestroyed { hwnd: 1 },
            ForegroundChanged { hwnd: 1 },
            MoveSizeStart { hwnd: 1 },
            MoveSizeEnd { hwnd: 1 },
        ] {
            for event in [loc, title, other, title, loc, barrier, loc, loc, title] {
                tx.send(event).unwrap();
            }
            for event in [other, title, loc, barrier, loc, title] {
                assert_eq!(pending.next_event(&rx, &managed, 0), Some(event));
            }
            assert_eq!(pending.next_event(&rx, &managed, 0), None);
        }
    }

    #[test]
    fn hides_are_coalesced_and_rechecked_after_immediate_events() {
        let (tx, rx) = mpsc::channel();
        let managed = HashMap::from([(42, registered(1))]);
        let mut pending = PendingHides::default();
        let hide = SystemEvent::WindowHidden { hwnd: 42 };
        let show = SystemEvent::WindowShown { hwnd: 42 };
        let uncloak = SystemEvent::WindowUncloaked { hwnd: 42 };
        for event in [
            SystemEvent::WindowHidden { hwnd: 17 },
            hide,
            hide,
            show,
            uncloak,
        ] {
            tx.send(event).unwrap();
        }
        assert_eq!(pending.next_event(&rx, &managed, 0), Some(show));
        assert_eq!(pending.next_event(&rx, &managed, 0), Some(uncloak));
        assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS - 1), None);
        assert_eq!(pending.wait_ms(HIDE_GRACE_MS - 1, 250), 1);
        assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), Some(hide));
        assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), None);
        assert_eq!(pending.wait_ms(HIDE_GRACE_MS, 250), 250);
    }

    #[test]
    fn delayed_hide_never_detaches_a_reopened_or_destroyed_source() {
        for replacement in [None, Some(registered(2))] {
            let (tx, rx) = mpsc::channel();
            let mut managed = HashMap::from([(42, registered(1))]);
            let mut pending = PendingHides::default();
            tx.send(SystemEvent::WindowHidden { hwnd: 42 }).unwrap();
            assert_eq!(pending.next_event(&rx, &managed, 0), None);
            managed.remove(&42);
            if let Some(meta) = replacement {
                managed.insert(42, meta);
            }
            assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), None);
            assert_eq!(pending.wait_ms(HIDE_GRACE_MS, 250), 250);
        }
    }

    #[test]
    fn pending_focus_suppresses_stale_monitor_fallback_and_resolves_on_target() {
        let mut pf = PendingFocus::new(Some(200), Some(WindowId(2)), 1_000);
        assert_eq!(
            pf.poll(Some(100), 1_005, false),
            FocusPollAction::IgnoreStale
        );
        assert_eq!(
            pf.poll(Some(100), 1_020, false),
            FocusPollAction::IgnoreStale
        );
        assert_eq!(pf.poll(Some(200), 1_030, false), FocusPollAction::Resolved);

        let mut empty = PendingFocus::new(None, None, 2_000);
        assert_eq!(
            empty.poll(Some(100), 2_010, false),
            FocusPollAction::IgnoreStale
        );
        assert_eq!(empty.poll(None, 2_015, false), FocusPollAction::Resolved);
    }

    #[test]
    fn pending_focus_bypasses_immediately_on_mouse_click() {
        let mut pf = PendingFocus::new(Some(200), Some(WindowId(2)), 1_000);
        assert_eq!(pf.poll(Some(100), 1_005, true), FocusPollAction::Expired);
        assert_eq!(pf.poll(Some(200), 1_005, true), FocusPollAction::Expired);
    }

    #[test]
    fn pending_focus_retries_once_and_expires_cleanly() {
        let mut pf = PendingFocus::new(Some(200), Some(WindowId(2)), 1_000);
        assert_eq!(
            pf.poll(Some(100), 1_000 + FOCUS_RETRY_MS - 1, false),
            FocusPollAction::IgnoreStale
        );
        assert_eq!(
            pf.poll(Some(100), 1_000 + FOCUS_RETRY_MS, false),
            FocusPollAction::Retry
        );
        assert_eq!(
            pf.poll(Some(100), 1_000 + FOCUS_RETRY_MS + 1, false),
            FocusPollAction::IgnoreStale
        );
        assert_eq!(
            pf.poll(Some(100), 1_000 + FOCUS_GRACE_MS - 1, false),
            FocusPollAction::IgnoreStale
        );
        assert_eq!(
            pf.poll(Some(100), 1_000 + FOCUS_GRACE_MS, false),
            FocusPollAction::Expired
        );
    }

    #[test]
    fn pending_decorations_reasserts_on_schedule_and_goes_idle() {
        let mut pending = PendingDecorations::default();
        let mut due = Vec::new();
        assert_eq!(pending.wait_ms(1_000, 250), 250);

        pending.schedule(WindowId(7), 1_000);
        assert_eq!(
            pending.wait_ms(1_000, 250),
            DECORATION_REASSERT_DELAYS_MS[0] as u32
        );

        pending.drain_due(1_000 + DECORATION_REASSERT_DELAYS_MS[0] - 1, &mut due);
        assert!(due.is_empty());

        for &delay in &DECORATION_REASSERT_DELAYS_MS {
            pending.drain_due(1_000 + delay, &mut due);
            assert_eq!(due, vec![WindowId(7)]);
        }

        // Once every checkpoint completes, wait_ms returns the idle wait.
        assert_eq!(pending.wait_ms(2_000, 250), 250);
        pending.drain_due(5_000, &mut due);
        assert!(due.is_empty());
    }

    #[test]
    fn pending_decorations_coalesces_missed_steps_and_reschedules_cleanly() {
        let mut pending = PendingDecorations::default();
        let mut due = Vec::new();

        pending.schedule(WindowId(3), 1_000);
        // Jumping past the first two delays emits the window once and keeps remaining steps.
        pending.drain_due(1_000 + DECORATION_REASSERT_DELAYS_MS[1] + 5, &mut due);
        assert_eq!(due, vec![WindowId(3)]);
        assert_eq!(
            pending.wait_ms(1_000 + DECORATION_REASSERT_DELAYS_MS[1] + 5, 250),
            (DECORATION_REASSERT_DELAYS_MS[2] - (DECORATION_REASSERT_DELAYS_MS[1] + 5)) as u32
        );

        // Re-focusing resets the schedule from the new timestamp.
        pending.schedule(WindowId(3), 1_200);
        assert_eq!(
            pending.wait_ms(1_200, 250),
            DECORATION_REASSERT_DELAYS_MS[0] as u32
        );

        // Removing an unmanaged window cancels pending work immediately.
        pending.remove(WindowId(3));
        assert_eq!(pending.wait_ms(1_200, 250), 250);
    }

    #[test]
    fn hotkey_input_during_suppression_does_not_invalidate_cache_after_window_ends() {
        let mut last_seen = 1_000u32;
        let mut last_key_seq = 10u64;

        // WM hotkey press + release happen during the 350ms suppression window
        // (passed_key_seq does NOT advance because the hook consumed the hotkey).
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            1_100,
            10,
            false,
            true
        ));
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            1_160,
            10,
            false,
            true
        ));
        assert_eq!(last_seen, 1_160);

        // Once the suppression window ends with no new input, cache MUST remain valid!
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            1_160,
            10,
            true,
            true
        ));

        // Pass-through app keystroke (e.g. Page Down 100ms after preview closes)
        // increments passed_key_seq and MUST invalidate even during suppression!
        assert!(poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            1_260,
            11,
            false,
            true
        ));
        assert_eq!(last_key_seq, 11);

        // Plain pointer hover without click must NOT invalidate.
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            1_800,
            11,
            true,
            false
        ));
        assert_eq!(last_seen, 1_800);

        // Real mouse click or scroll outside suppression DOES invalidate once.
        assert!(poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            2_000,
            11,
            true,
            true
        ));
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            2_000,
            11,
            true,
            true
        ));
    }
}

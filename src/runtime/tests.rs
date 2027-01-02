use super::*;
use crate::commands::CommandDispatcher;
use crate::model::ColumnChange;

#[test]
fn a_step_back_of_the_wheel_is_a_command_of_its_own() {
    let turn = |steps| ManagerCommand::ScrollStrip { monitor: 0, steps };
    let mut queue = [1, 1, -1, -1, 1].map(turn).into_iter().peekable();
    let mut commands = Vec::new();
    while let Some(first) = queue.next() {
        commands.push(add_up_steps(first, &mut queue, |&next| Some(next)));
    }
    assert_eq!(commands, [2, -2, 1].map(turn));
}

fn desk(config: &str, windows: u32) -> WorkspaceModel {
    let config = MotionConfig::from_toml_str(config).unwrap();
    let area = Rect::new(0, 0, 1020, 820);
    let mut model = WorkspaceModel::new(
        vec![crate::layout::MonitorSpec {
            id: "primary".into(),
            monitor_rect: area,
            work_rect: area,
            dpi: 96,
            inner_gap_logical_px: 10,
            outer_gap_logical_px: 10,
            initial_workspace: 1,
        }],
        0,
    )
    .unwrap();
    model.follow_config(None, &config, false);
    for id in 1..=windows {
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(id),
                handle: None,
                monitor: None,
                workspace: None,
                floating: None,
            },
            1_000_000_000 * u64::from(id),
        )
        .unwrap();
    }
    model
}

fn follow() -> CursorFollow {
    CursorFollow {
        mouse_follows_focus: true,
        mouse_pressed: false,
        paused: false,
        overview_shown: false,
    }
}

const NIRI_DESK: &str =
    "[layout]\nstyle = \"niri\"\n[gaps]\ninner_logical_px = 10\nouter_logical_px = 10";

#[test]
fn centering_a_column_moves_the_pointer_to_the_focused_window() {
    let mut model = desk(NIRI_DESK, 3);
    let command = ManagerCommand::Column(ColumnChange::Center);
    let old_focus = model.focused_window();
    let before = focused_place(&model, old_focus);
    CommandDispatcher::dispatch(&mut model, command, 9_000_000_000).unwrap();
    let new_focus = model.focused_window();
    let after = focused_place(&model, new_focus);
    assert_eq!(old_focus, new_focus, "centering keeps the focus");
    assert_ne!(before, after, "the focused column moves to the middle");
    let after = after.unwrap();
    assert_eq!(
        cursor_follow_target(follow(), command, old_focus, new_focus, before, Some(after)),
        Some((
            (after.center_x_2x() / 2) as i32,
            (after.center_y_2x() / 2) as i32,
        ))
    );
}

#[test]
fn centering_without_moving_the_column_leaves_the_pointer_alone() {
    let command = ManagerCommand::Column(ColumnChange::Center);

    // A column that already fills the display stays where it is.
    let mut model = desk(NIRI_DESK, 1);
    CommandDispatcher::dispatch(
        &mut model,
        ManagerCommand::Column(ColumnChange::Fill),
        5_000_000_000,
    )
    .unwrap();
    let focus = model.focused_window();
    let before = focused_place(&model, focus);
    CommandDispatcher::dispatch(&mut model, command, 6_000_000_000).unwrap();
    let after = focused_place(&model, model.focused_window());
    assert_eq!(before, after);
    assert_eq!(
        cursor_follow_target(follow(), command, focus, focus, before, after),
        None
    );

    // A workspace that does not scroll ignores the command.
    let mut model = desk("", 2);
    let focus = model.focused_window();
    let before = focused_place(&model, focus);
    CommandDispatcher::dispatch(&mut model, command, 9_000_000_000).unwrap();
    let after = focused_place(&model, model.focused_window());
    assert_eq!(before, after);
    assert_eq!(
        cursor_follow_target(follow(), command, focus, focus, before, after),
        None
    );
}

#[test]
fn the_pointer_stays_when_the_mouse_is_down_paused_or_in_the_overview() {
    let command = ManagerCommand::Column(ColumnChange::Center);
    let focus = Some(WindowId(1));
    let before = Some(Rect::new(10, 10, 400, 600));
    let rect = Rect::new(300, 10, 400, 600);
    let after = Some(rect);
    let target = Some((
        (rect.center_x_2x() / 2) as i32,
        (rect.center_y_2x() / 2) as i32,
    ));
    assert_eq!(
        cursor_follow_target(follow(), command, focus, focus, before, after),
        target
    );
    for blocked in [
        CursorFollow {
            mouse_pressed: true,
            ..follow()
        },
        CursorFollow {
            paused: true,
            ..follow()
        },
        CursorFollow {
            overview_shown: true,
            ..follow()
        },
        CursorFollow {
            mouse_follows_focus: false,
            ..follow()
        },
    ] {
        assert_eq!(
            cursor_follow_target(blocked, command, focus, focus, before, after),
            None
        );
    }
}

#[test]
fn the_pointer_follows_focus_changes_and_moves_but_not_the_wheel() {
    use crate::layout::Direction;
    let focus = Some(WindowId(1));
    let other = Some(WindowId(2));
    let before = Some(Rect::new(10, 10, 400, 600));
    let rect = Rect::new(300, 10, 400, 600);
    let after = Some(rect);
    let target = Some((
        (rect.center_x_2x() / 2) as i32,
        (rect.center_y_2x() / 2) as i32,
    ));
    let direction = Direction::Right;
    assert_eq!(
        cursor_follow_target(
            follow(),
            ManagerCommand::FocusDirection { direction },
            focus,
            other,
            None,
            after
        ),
        target
    );
    assert_eq!(
        cursor_follow_target(
            follow(),
            ManagerCommand::MoveDirection { direction },
            focus,
            focus,
            before,
            after
        ),
        target
    );
    assert_eq!(
        cursor_follow_target(
            follow(),
            ManagerCommand::ScrollStrip {
                monitor: 0,
                steps: 1
            },
            focus,
            other,
            before,
            after
        ),
        None
    );
    // Resizing a column moves its window, but only the middle command recenters the pointer.
    assert_eq!(
        cursor_follow_target(
            follow(),
            ManagerCommand::Column(ColumnChange::Width(40)),
            focus,
            focus,
            before,
            after
        ),
        None
    );
}

#[test]
fn a_rule_that_needs_the_number_of_a_workspace_changes_the_layout() {
    let config = |text: &str| MotionConfig::from_toml_str(text).unwrap();
    let rule = |action: &str| {
        let head = "[[rules]]\nname = \"mail\"\ntitle_equals = \"Mail\"\n";
        config(&format!("{head}action = {action}"))
    };
    let (none, floats) = (config(""), rule("\"float\""));
    assert!(!changes_layout(&none, &floats, 2));
    let routed = rule("\"route\"\nworkspace = 3\nmonitor = 1");
    assert!(changes_layout(&floats, &routed, 2));
    assert!(!changes_layout(&floats, &routed, 1), "no such display");
    let gaps = config("[gaps]\ninner_logical_px = 3");
    assert!(changes_layout(&none, &gaps, 2));
    let tag_a = config("[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nmode = \"scrolling\"");
    let tag_b = config("[layout]\nstyle = \"tags\"\n[[tag_rules]]\ntag = 1\nmode = \"deck\"");
    assert!(changes_layout(&tag_a, &tag_b, 2));
}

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
    use crate::timeline::TransitionKind;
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
            controller.install_desktop(
                next,
                MotionConfig::default().motion,
                0,
                false,
                |_, _, _, _| {}
            ),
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
                .install(
                    &mut controller,
                    next,
                    motion,
                    10_000_000,
                    false,
                    |_, _, _, _| {}
                )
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
        assert!(!desktop.take_due_refresh(due - 1, controller.model(), false));
        // A motion that runs gets the time to end.
        assert!(!desktop.take_due_refresh(due + 999, controller.model(), true));
        assert!(desktop.is_refresh_due(due + 1000, controller.model(), true));
        assert!(desktop.take_due_refresh(due, controller.model(), false));
        let now_ns = due * 1_000_000;
        desktop
            .install(
                &mut controller,
                retry,
                motion,
                now_ns,
                false,
                |_, _, _, _| {},
            )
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
    fn windows_glide_into_other_room_as_long_as_the_display_is_the_same() {
        let desktop = |screen: Rect, room: Rect, outer_gap| {
            let mut spec = empty_model().monitor_spec(0).unwrap().clone();
            (spec.monitor_rect, spec.work_rect) = (screen, room);
            spec.outer_gap_logical_px = outer_gap;
            let mut model = WorkspaceModel::new(vec![spec], 0).unwrap();
            model
                .open_window(WindowId(1), Some(FP), None, None, None)
                .unwrap();
            model
        };
        let mut controller = rejecting_desktop().0;
        controller.backend_mut().reject = false;
        let start = Rect::new(30, 40, 500, 400);
        controller.backend_mut().bounds = Some(start);
        let mut now_ns = 0;
        let mut install = |model: WorkspaceModel, motion| {
            now_ns += 1_000_000_000;
            let mut way = None;
            let prepare = |timeline: &mut MotionTimeline, tracks: &[TrackTarget], kind, _| {
                assert!(timeline.is_active() && kind == TransitionKind::ReflowOrSwap);
                way = Some((tracks[0].start.rect, tracks[0].end.rect));
            };
            let placed = controller.install_desktop(model, motion, now_ns, false, prepare);
            placed.unwrap();
            assert_eq!(controller.has_active_previews(), way.is_some());
            (way, controller.backend().bounds.unwrap())
        };
        let on = MotionConfig::default().motion;
        let off = crate::config::MotionSection {
            enabled: false,
            ..on
        };
        let screen = Rect::new(0, 0, 1200, 800);
        let below_bar = Rect::new(0, 60, 1200, 740);
        let [all, less, tight] = [
            screen.inset(8),
            below_bar.inset(8),
            Rect::new(4, 64, 1192, 732),
        ];
        assert_eq!(
            install(desktop(screen, screen, 8), on),
            (Some((start, all)), all)
        );
        // Nothing changes.
        assert_eq!(install(desktop(screen, screen, 8), on), (None, all));
        // A bar comes, and then the user wants other gaps.
        let glides = |from, to| (Some((from, to)), to);
        assert_eq!(
            install(desktop(screen, below_bar, 8), on),
            glides(all, less)
        );
        assert_eq!(
            install(desktop(screen, below_bar, 4), on),
            glides(less, tight)
        );
        // Windows moves everything itself when the display is another one.
        let small = Rect::new(0, 0, 1000, 700);
        let other = small.inset(8);
        assert_eq!(install(desktop(small, small, 8), on), (None, other));
        // Without animations, and while the user moves windows alone, they jump.
        let room = Rect::new(0, 50, 1000, 650);
        assert_eq!(install(desktop(small, room, 8), off), (None, room.inset(8)));
        let mut paused = desktop(small, small, 8);
        paused.set_paused(true);
        assert_eq!(install(paused, on), (None, other));
    }

    /// Two displays with this much room for windows.
    fn room(left: [i32; 4], main: [i32; 4]) -> Vec<DisplayInfo> {
        let rect = |[x, y, w, h]: [i32; 4]| Rect::new(x, y, w, h);
        let screens = [[-1080, 0, 1080, 1920], [0, 0, 2880, 1800]];
        let displays = [left, main].into_iter().zip(screens);
        let display = |(room, screen): ([i32; 4], [i32; 4])| DisplayInfo {
            device_name: format!("display at {}", screen[0]),
            stable_id: String::new(),
            friendly_name: String::new(),
            is_primary: screen[0] == 0,
            monitor_rect: rect(screen),
            work_rect: rect(room),
            dpi_x: 96,
            dpi_y: 96,
            scale_percent: 100,
            refresh_hz: Some(60),
            inner_gap_px: 12,
            outer_gap_px: 8,
            usable_rect_from_work_area: rect(room).inset(8),
            local_workspaces: [1, 2, 3, 4],
        };
        displays.map(display).collect()
    }

    const LEFT: [i32; 4] = [-1022, 10, 1012, 1900];
    const MAIN: [i32; 4] = [105, 18, 2757, 1764];
    const ALL_LEFT: [i32; 4] = [-1080, 0, 1080, 1920];
    const ALL_MAIN: [i32; 4] = [0, 0, 2880, 1800];

    /// What Windows reported while a bar started again, and the milliseconds in between.
    fn bar_restart() -> [(u64, Vec<DisplayInfo>); 7] {
        [
            (0, room(LEFT, [0, 18, 2862, 1764])),
            (384, room(LEFT, ALL_MAIN)),
            (394, room(ALL_LEFT, ALL_MAIN)),
            (1_394, room(ALL_LEFT, [105, 0, 2775, 1800])),
            (1_803, room(ALL_LEFT, MAIN)),
            (1_846, room([-1022, 0, 1022, 1920], MAIN)),
            (2_392, room(LEFT, MAIN)),
        ]
    }

    #[test]
    fn windows_use_the_room_of_a_bar_once_it_is_known_to_stay_away() {
        let mut desktop = DesktopState {
            displays: room(LEFT, MAIN),
            ..Default::default()
        };
        // It gives all of its room back before its process ends.
        let quit_ms = 7_950;
        let quit = Some(quit_ms);
        for (after_ms, displays) in &bar_restart()[..6] {
            desktop.noticed_ms = 7_408 + after_ms;
            let now_ms = desktop.noticed_ms + 150;
            let known = quit.filter(|&ms| ms < now_ms);
            let waits = desktop.bar_returns_by(displays, known, now_ms);
            let until_ms = known.map_or(desktop.noticed_ms + 700, |ms| ms + 4_000);
            assert_eq!(waits, Some(until_ms), "after {after_ms} ms");
        }

        // It does not come back.
        let free = room(ALL_LEFT, ALL_MAIN);
        desktop.noticed_ms = 7_802;
        assert_eq!(desktop.bar_returns_by(&free, quit, 11_949), Some(11_950));
        assert_eq!(desktop.bar_returns_by(&free, quit, 11_950), None);
        // It only hides, or another program made room.
        assert_eq!(desktop.bar_returns_by(&free, None, 8_501), Some(8_502));
        assert_eq!(desktop.bar_returns_by(&free, None, 8_502), None);
        // Explorer takes the room of all bars away when it starts.
        desktop.shell_changed_ms = Some(8_000);
        assert_eq!(desktop.bar_returns_by(&free, None, 8_502), Some(12_000));
        // Windows would lie below a bar that takes more room than before.
        for taken in [[165, 18, 2697, 1764], [0, 60, 2880, 1740]] {
            let displays = room(LEFT, taken);
            assert_eq!(desktop.bar_returns_by(&displays, quit, 8_150), None);
        }
        // Other changes of a display cannot wait.
        assert_eq!(desktop.bar_returns_by(&free[1..], quit, 8_150), None);
        let mut scaled = free.clone();
        scaled[1].dpi_x = 120;
        assert_eq!(desktop.bar_returns_by(&scaled, quit, 8_150), None);
    }

    #[test]
    fn a_script_that_keeps_asking_does_not_hold_up_the_windows() {
        let mut desktop = DesktopState {
            displays: room(LEFT, MAIN),
            ..Default::default()
        };
        let free = room(ALL_LEFT, ALL_MAIN);
        // Twice, because the first time must not count for the second one.
        for start_ms in [20_000, 90_000] {
            let waits = |now_ms: &u64| {
                desktop.noticed_ms = now_ms - 200;
                let left_ms = Some(now_ms - 100);
                desktop.bar_returns_by(&free, left_ms, *now_ms).is_some()
            };
            let times = (start_ms..).step_by(1_000);
            assert_eq!(times.take_while(waits).count(), 5);
        }
        // Once the bar is back, the next time is a new one.
        desktop.noticed_ms = 100_000;
        let (quit, again) = (Some(100_000), Some(104_500));
        let back = room(LEFT, MAIN);
        assert_eq!(desktop.bar_returns_by(&free, quit, 100_150), Some(104_000));
        assert_eq!(desktop.bar_returns_by(&back, quit, 102_400), None);
        assert_eq!(desktop.bar_returns_by(&free, again, 104_650), Some(108_500));
    }

    /// A session without windows, hooks and shortcuts.
    fn quiet_session(displays: Vec<DisplayInfo>, server: CompatWsServer) -> LiveSession {
        let mut config = MotionConfig::default();
        config.motion.renderer = Some(crate::config::RendererMode::Hybrid);
        let rules = RuleEngine::with_builtin_defaults(Vec::new()).unwrap();
        let mut session = test_session::bare(displays, config, rules);
        session.bars.server = Some(server);
        session
    }

    #[test]
    fn a_bar_that_starts_again_changes_nothing() {
        use tungstenite::client::IntoClientRequest;
        let config = MotionConfig::default();
        let model = desktop_model(&room(LEFT, MAIN), &config).unwrap();
        let state = BarStateSnapshot::from_model(&model, false, &|_| None);
        let server = CompatWsServer::start("127.0.0.1:0", state, None).unwrap();
        let mut request = format!("ws://{}", server.local_addr())
            .into_client_request()
            .unwrap();
        let token = format!("Bearer {}", server.session_token());
        request
            .headers_mut()
            .insert("Authorization", token.parse().unwrap());
        let mut bar = Some(tungstenite::connect(request).unwrap().0);

        let mut session = quiet_session(room(LEFT, MAIN), server);
        let overlays = |session: &LiveSession| match &session.renderer {
            ActiveRenderer::Hybrid { compositor, .. } => compositor.overlay_handles(),
            other => panic!("{:?}", other.mode()),
        };
        let first = overlays(&session);
        assert_eq!(first.len(), 2);
        let (tx, rx) = mpsc::channel();
        let elapsed = |session: &LiveSession| session.origin.elapsed().as_nanos() as u64;
        for (i, (_, displays)) in bar_restart().into_iter().enumerate() {
            if i == 3 {
                drop(bar.take());
                thread::sleep(Duration::from_millis(100));
            }
            tx.send(SystemEvent::DisplayChanged).unwrap();
            let now_ns = elapsed(&session);
            session.system_events(&rx, now_ns);
            session.follow_displays(displays, now_ns);
            assert_eq!(session.desktop.displays, room(LEFT, MAIN), "step {i}");
        }
        assert_eq!(session.controller.model().generation(), 0);
        assert_eq!(overlays(&session), first);

        // This time it stays away. The overlays follow, on the same graphics device.
        let free = room(ALL_LEFT, ALL_MAIN);
        let now_ns = elapsed(&session);
        session.follow_displays(free.clone(), now_ns);
        assert_ne!(session.desktop.displays, free);
        let later_ns = session.desktop.refresh_at.unwrap() * 1_000_000;
        assert!(later_ns > now_ns + 3_000_000_000);
        session.follow_displays(free.clone(), later_ns);
        assert_eq!(session.desktop.displays, free);
        assert_ne!(overlays(&session), first);
        assert!(session.controller.model().generation() > 0);
        // A bar that needs room gets it at once.
        session.follow_displays(room(LEFT, MAIN), later_ns + 1);
        assert_eq!(session.desktop.displays, room(LEFT, MAIN));
    }

    #[test]
    fn the_renderer_that_the_user_wants_gets_a_few_more_tries() {
        use crate::config::RendererMode;
        let config = MotionConfig::default();
        let displays = room(LEFT, MAIN);
        let model = desktop_model(&displays, &config).unwrap();
        let state = BarStateSnapshot::from_model(&model, false, &|_| None);
        let server = CompatWsServer::start("127.0.0.1:0", state, None).unwrap();
        let mut session = quiet_session(displays.clone(), server);
        let mut other = config.clone();
        other.motion.renderer = Some(RendererMode::Legacy);
        let stand_in = || ActiveRenderer::new(&displays, Instant::now(), &other, Arc::new(|| {}));
        let waits = |session: &mut LiveSession, now_ms| {
            session.desktop.refresh_at = None;
            session.follow_graphics_driver(now_ms);
            session.desktop.refresh_at.map(|at| at - now_ms)
        };
        // It never worked on this PC, so nobody waits for it.
        let works = std::mem::replace(&mut session.renderer, stand_in());
        assert_eq!(waits(&mut session, 5_000), None);
        // It did, and then the driver took longer to start again.
        session.renderer = works;
        assert_eq!(waits(&mut session, 6_000), None);
        for _ in 0..2 {
            session.renderer = stand_in();
            let all = [1_000, 2_000, 4_000, 8_000, 16_000].map(Some);
            for wait in all.into_iter().chain([None, None]) {
                assert_eq!(waits(&mut session, 7_000), wait);
            }
            // Something else is due before.
            session.desktop.refresh_at = Some(9_000);
            session.follow_graphics_driver(8_000);
            assert_eq!(session.desktop.refresh_at, Some(9_000));
            // One of the tries works, although nothing about the displays has changed.
            session.follow_displays(displays.clone(), 9_000_000_000);
            assert_eq!(session.renderer.mode(), RendererMode::Hybrid);
        }
        assert_eq!(waits(&mut session, 10_000), None);
        // The user wants the other one.
        session.config = Arc::new(other.clone());
        session.renderer = stand_in();
        assert_eq!(waits(&mut session, 11_000), None);
    }

    #[test]
    fn nothing_moves_while_windows_has_its_animations_switched_off() {
        use crate::config::RendererMode;
        let displays = room(LEFT, MAIN);
        let model = desktop_model(&displays, &MotionConfig::default()).unwrap();
        let state = BarStateSnapshot::from_model(&model, false, &|_| None);
        let server = CompatWsServer::start("127.0.0.1:0", state, None).unwrap();
        let mut session = quiet_session(displays, server);
        for (animates, mode) in [(false, RendererMode::Native), (true, RendererMode::Hybrid)] {
            session.follow_animations(animates);
            assert_eq!(session.renderer.mode(), mode);
            assert_eq!(session.config.motion.is_on(), animates);
            assert_eq!(session.config.motion.border_fade().is_zero(), !animates);
        }
        // Some want them anyway.
        Arc::make_mut(&mut session.config).motion.follow_windows = false;
        session.follow_animations(false);
        assert_eq!(session.renderer.mode(), RendererMode::Hybrid);
    }

    #[test]
    fn a_new_explorer_is_watched_for_a_while() {
        let config = MotionConfig::default();
        let model = desktop_model(&room(LEFT, MAIN), &config).unwrap();
        let state = BarStateSnapshot::from_model(&model, false, &|_| None);
        let server = CompatWsServer::start("127.0.0.1:0", state, None).unwrap();
        let mut session = quiet_session(room(LEFT, MAIN), server);
        let shell = session.desktop.shell;
        session.follow_explorer(shell, 5_000);
        assert_eq!(session.desktop.refresh_at, None);
        session.follow_explorer(shell + 8, 6_000);
        assert_eq!(session.desktop.refresh_at, Some(10_000));
        session.desktop.refresh_at = None;
        session.follow_explorer(shell + 8, 10_000);
        assert_eq!(session.desktop.refresh_at, None);
        assert_eq!(session.desktop.shell_changed_ms, None);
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
            (ToggleFocusFloating, on_change, false, on_change, focus),
            (
                CycleFloating { reverse: false },
                on_change,
                false,
                on_change,
                focus,
            ),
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

        for command in [
            TogglePin,
            ToggleScratchpad { slot: None },
            ToggleScratchpad { slot: Some(0) },
            MoveToScratchpad,
            CycleScratchpad { reverse: false },
            BindScratchpad {
                slot: 0,
                window,
                show: true,
            },
            ToggleSpecialWorkspace,
            MoveToSpecialWorkspace,
        ] {
            t.focused_monitor_before = 0;
            t.focused_monitor_after = 0;
            t.focused_window_before = Some(window);
            t.focused_window_after = Some(window);
            let (extra_same, primary_same) = bar_events(command, &t, Some(window), false, false);
            assert_eq!(primary_same, update, "{command:?}");
            assert_eq!(extra_same[2], None, "{command:?}");

            t.focused_window_before = None;
            let (extra_diff, primary_diff) = bar_events(command, &t, Some(window), false, false);
            assert_eq!(primary_diff, update, "{command:?}");
            assert_eq!(extra_diff[2], Some("focus_changed"), "{command:?}");
        }

        let cfg1 = MotionConfig::from_toml_str(
            r#"
            [[scratchpads]]
            name = "term"
            process_equals = "wt"
            launch = "wt.exe"

            [[scratchpads]]
            name = "notes"
            process_equals = "notepad"
            launch = "notepad.exe"
            "#,
        )
        .unwrap();
        let cfg2 = MotionConfig::from_toml_str(
            r#"
            [[scratchpads]]
            name = "notes"
            process_equals = "notepad"
            launch = "notepad.exe"

            [[scratchpads]]
            name = "term"
            process_equals = "wt"
            launch = "pwsh.exe"
            "#,
        )
        .unwrap();
        let mut pending = vec![("term".to_owned(), 10_000), ("notes".to_owned(), 10_000)];
        super::reload::prune_pending_scratchpads(
            &mut pending,
            &cfg1.scratchpads,
            &cfg2.scratchpads,
        );
        assert_eq!(
            pending,
            vec![("notes".to_owned(), 10_000)],
            "reordered unchanged rule stays pending by name while modified launch clears immediately"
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
    fn checked_reload_expands_modular_imports() {
        use sha2::{Digest, Sha256};

        let dir =
            std::env::temp_dir().join(format!("motionwm-reload-imports-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("gaps.toml");
        let root = dir.join("config.toml");
        std::fs::write(&child, "[gaps]\ninner_logical_px = 18\n").unwrap();
        let root_text = "imports = [\"gaps.toml\"]\n";
        std::fs::write(&root, root_text).unwrap();
        let req = IpcRequest::ReloadChecked {
            path: root.clone(),
            sha256: crate::hex_bytes(&Sha256::digest(root_text.as_bytes())),
        };
        let prepared = reload_config(Some(&root), &req).expect("checked reload resolves imports");
        assert_eq!(prepared.config.gaps.inner_logical_px, 18);
        let _ = std::fs::remove_dir_all(dir);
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

    fn registered(window: u32) -> ManagedMeta {
        ManagedMeta {
            window_id: WindowId(window),
            fingerprint: HandleFingerprint { hwnd: 42, pid: 7 },
            process_creation_time: 0,
            drag_pointer: None,
            identity_at_open: WindowIdentity::default(),
            float_options: None,
            rule_effects: crate::rules::RuleEffects::default(),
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
        // Native border overlays run inside the engine and do not need the bars helper.
        config.appearance.border_width = 2;
        assert!(!model_needs_bars(&m, &config));
    }

    #[test]
    fn windows_theme_switch_updates_appearance_state_without_mutating_saved_colors() {
        let mut config = Arc::new(MotionConfig::default());
        {
            let a = &mut Arc::make_mut(&mut config).appearance;
            a.focused_border_hex = "#112233".into();
            a.light_focused_border_hex = Some("#445566".into());
        }
        assert!(!config.appearance.windows_light_theme);
        assert_eq!(
            config.appearance.active_border_hex(true, false),
            Some("#112233")
        );
        assert!(follow_windows_theme(&mut config, true));
        assert!(!follow_windows_theme(&mut config, true));
        assert_eq!(
            config.appearance.active_border_hex(true, false),
            Some("#445566")
        );
        assert!(follow_windows_theme(&mut config, false));
        assert_eq!(
            config.appearance.active_border_hex(true, false),
            Some("#112233")
        );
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
        let unmanaged_hide = SystemEvent::WindowHidden { hwnd: 17 };
        let hide = SystemEvent::WindowHidden { hwnd: 42 };
        let show = SystemEvent::WindowShown { hwnd: 42 };
        let uncloak = SystemEvent::WindowUncloaked { hwnd: 42 };
        for event in [unmanaged_hide, hide, hide, show, uncloak] {
            tx.send(event).unwrap();
        }
        // Unmanaged hides (e.g. a connected bar hiding/cloaking) are forwarded immediately,
        // while managed hides are coalesced and deferred for HIDE_GRACE_MS.
        assert_eq!(pending.next_event(&rx, &managed, 0), Some(unmanaged_hide));
        assert_eq!(pending.next_event(&rx, &managed, 0), Some(show));
        assert_eq!(pending.next_event(&rx, &managed, 0), Some(uncloak));
        assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS - 1), None);
        assert_eq!(pending.wait_ms(HIDE_GRACE_MS - 1, 250), 1);
        assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), Some(hide));
        assert_eq!(pending.next_event(&rx, &managed, HIDE_GRACE_MS), None);
        assert_eq!(pending.wait_ms(HIDE_GRACE_MS, 250), 250);
    }

    fn two_monitors() -> WorkspaceModel {
        let specs = vec![
            crate::layout::MonitorSpec {
                id: "left".into(),
                monitor_rect: Rect::new(-1080, 0, 1080, 1920),
                work_rect: Rect::new(-1080, 0, 1080, 1920),
                dpi: 120,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 10,
                initial_workspace: 1,
            },
            crate::layout::MonitorSpec {
                id: "right".into(),
                monitor_rect: Rect::new(0, 0, 2880, 1800),
                work_rect: Rect::new(0, 0, 2880, 1800),
                dpi: 168,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 10,
                initial_workspace: 1,
            },
        ];
        WorkspaceModel::new(specs, 1).unwrap()
    }

    #[test]
    fn queued_subject_command_is_rejected_after_live_focus_changes() {
        let mut model = two_monitors();
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(1),
                handle: Some(HandleFingerprint { hwnd: 101, pid: 1 }),
                monitor: Some(0),
                workspace: Some(1),
                floating: None,
            },
            1,
        )
        .unwrap();
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(2),
                handle: Some(HandleFingerprint { hwnd: 102, pid: 1 }),
                monitor: Some(0),
                workspace: Some(1),
                floating: None,
            },
            2,
        )
        .unwrap();
        // Focus win-1 when the client submits both commands against the stale snapshot.
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::FocusWindow {
                window: WindowId(1),
            },
            3,
        )
        .unwrap();
        assert!(events::matches_live_focused_container(&model, "win-1"));

        let queued = [
            CompatCommand::Direct(ManagerCommand::FocusWindow {
                window: WindowId(2),
            }),
            CompatCommand::WithSubject {
                subject_id: "win-1".to_owned(),
                command: Box::new(CompatCommand::ToggleFloating),
            },
        ];
        // Command 1 moves focus to win-2.
        let (subj1, cmd1) = queued[0].clone().into_subject_and_command();
        assert!(subj1.is_none());
        if let CompatCommand::Direct(mc) = cmd1 {
            CommandDispatcher::dispatch(&mut model, mc, 4).unwrap();
        }
        assert_eq!(model.focused_window(), Some(WindowId(2)));

        // Command 2 was scoped to win-1; live revalidation must reject it so win-2 stays tiled.
        let (subj2, _cmd2) = queued[1].clone().into_subject_and_command();
        assert_eq!(subj2.as_deref(), Some("win-1"));
        assert!(!events::matches_live_focused_container(
            &model,
            subj2.as_deref().unwrap()
        ));
        assert!(matches!(
            model.window(WindowId(2)).unwrap().mode,
            WindowMode::Tiling
        ));
    }

    #[test]
    fn background_monitor_close_emits_affected_workspace_not_focused() {
        let mut model = two_monitors();
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(1),
                handle: Some(HandleFingerprint { hwnd: 201, pid: 1 }),
                monitor: Some(0),
                workspace: Some(2),
                floating: None,
            },
            1,
        )
        .unwrap();
        CommandDispatcher::dispatch(
            &mut model,
            ManagerCommand::OpenWindow {
                window: WindowId(2),
                handle: Some(HandleFingerprint { hwnd: 202, pid: 1 }),
                monitor: Some(1),
                workspace: Some(3),
                floating: None,
            },
            2,
        )
        .unwrap();
        assert_eq!(model.focused_monitor(), 1);
        assert_eq!(model.focused_window(), Some(WindowId(2)));

        let float_refusing = ManagerCommand::FloatRefusing {
            window: WindowId(1),
            actual: Rect::new(-1000, 100, 500, 500),
        };
        assert_eq!(
            events::workspaces_affected_before(float_refusing, &model),
            vec![(0, 2)]
        );
        assert_eq!(
            events::affected_workspaces_for(float_refusing, &[], &model),
            vec![(0, 2)]
        );

        let close = ManagerCommand::CloseWindow {
            window: Some(WindowId(1)),
        };
        let before = events::workspaces_affected_before(close, &model);
        assert_eq!(before, vec![(0, 2)]);
        CommandDispatcher::dispatch(&mut model, close, 3).unwrap();
        let affected = events::affected_workspaces_for(close, &before, &model);
        assert_eq!(affected, vec![(0, 2)]);

        let snap = BarStateSnapshot::from_model(&model, false, &|_| None);
        let payloads = events::primary_event_payloads(&snap, "workspace_updated", &affected);
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["updatedWorkspace"]["id"], "ws-0-2");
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
            0,
            10,
            false,
            true
        ));
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            1_160,
            0,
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
            0,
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
            0,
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
            0,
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
            0,
            11,
            true,
            true
        ));
        assert!(!poll_idle_user_input(
            &mut last_seen,
            &mut last_key_seq,
            2_000,
            0,
            11,
            true,
            true
        ));

        // Holding Win or Shift for the next command is no work in the app. A click is.
        for (tick, key, acted) in [
            (9_000, 9_000, false),
            (9_120, 9_110, false),
            (9_900, 9_110, true),
        ] {
            let seen =
                poll_idle_user_input(&mut last_seen, &mut last_key_seq, tick, key, 11, true, true);
            assert_eq!(seen, acted, "at {tick}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn effective_backdrop_clears_for_managed_and_native_fullscreen_and_removed_windows() {
        let mut model = WorkspaceModel::new(
            vec![crate::layout::MonitorSpec {
                id: "m0".into(),
                monitor_rect: Rect::new(0, 0, 1920, 1080),
                work_rect: Rect::new(0, 0, 1920, 1080),
                dpi: 96,
                inner_gap_logical_px: 10,
                outer_gap_logical_px: 8,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap();
        let w = WindowId(1);
        model.open_window(w, None, None, None, None).unwrap();
        let mut meta = registered(1);
        meta.rule_effects.backdrop = Some(crate::config::BackdropStyle::Acrylic);
        let appearance = MotionConfig::default().appearance;

        assert_eq!(
            effective_backdrop_for_window(&model, w, meta.rule_effects.backdrop, &appearance),
            crate::config::BackdropStyle::Acrylic
        );

        // Managed fullscreen suppresses backdrop.
        model.toggle_fullscreen().unwrap();
        assert_eq!(
            effective_backdrop_for_window(&model, w, meta.rule_effects.backdrop, &appearance),
            crate::config::BackdropStyle::None
        );
        model.toggle_fullscreen().unwrap();
        assert_eq!(
            effective_backdrop_for_window(&model, w, meta.rule_effects.backdrop, &appearance),
            crate::config::BackdropStyle::Acrylic
        );

        // Native fullscreen suppresses backdrop.
        model.set_native_fullscreen(w, true).unwrap();
        assert_eq!(
            effective_backdrop_for_window(&model, w, meta.rule_effects.backdrop, &appearance),
            crate::config::BackdropStyle::None
        );
        model.set_native_fullscreen(w, false).unwrap();

        // Removed window (closing/unmanaging) suppresses backdrop so close callbacks cannot reapply.
        model.close_window(Some(w)).unwrap();
        assert_eq!(
            effective_backdrop_for_window(&model, w, meta.rule_effects.backdrop, &appearance),
            crate::config::BackdropStyle::None
        );

        // A closed window still momentarily present in hwnd_by_win with IsWindowVisible == false
        // must NOT trigger finish_placement's SWP_HIDEWINDOW preview cancellation, whereas a
        // still-managed window hidden via SWP_HIDEWINDOW still triggers it.
        let w2 = WindowId(2);
        model.open_window(w2, None, None, None, None).unwrap();
        let hwnd_by_win = HashMap::from([(w, 0x1001isize), (w2, 0x1002isize)]);
        let closed_change = vec![crate::layout::VisibilityChange {
            window: w,
            before: crate::layout::Visibility::Visible,
            after: crate::layout::Visibility::Hidden,
        }];
        assert!(!session::has_invisible_hidden_managed_window(
            &model,
            &hwnd_by_win,
            &closed_change,
            |_| false,
        ));
        let managed_change = vec![crate::layout::VisibilityChange {
            window: w2,
            before: crate::layout::Visibility::Visible,
            after: crate::layout::Visibility::Hidden,
        }];
        assert!(session::has_invisible_hidden_managed_window(
            &model,
            &hwnd_by_win,
            &managed_change,
            |_| false,
        ));
    }

    #[cfg(windows)]
    #[test]
    fn unmanage_window_with_close_style_keeps_closing_preview_active() {
        let mut config = MotionConfig::default();
        config.motion.renderer = Some(crate::config::RendererMode::Hybrid);
        config.motion.follow_windows = false;
        config.motion.close_style = crate::config::AnimationStyle::Fade;
        config.motion.close_ms = 200;
        let mut session = test_session::far_session_with(9, config, 1);
        let area = session.area();
        let app1 = test_session::App::normal(Rect::new(area.x, area.y, 420, 260));
        let app2 = test_session::App::normal(Rect::new(area.x + 20, area.y + 20, 420, 260));
        assert_eq!(session.opens(&app1), WindowMode::Tiling);
        assert_eq!(session.opens(&app2), WindowMode::Tiling);
        // Settle the opening animation before testing the close path.
        session.controller.cancel_previews();
        session.renderer.cancel_and_hide();

        // Destroy app2 so IsWindowVisible(hwnd2) == false (the destroyed-window close path).
        let hwnd2 = app2.id();
        drop(app2);
        let now_ns = session.now();
        session.unmanage_window(hwnd2, false, now_ns);

        assert!(
            !session.windows.by_hwnd.contains_key(&hwnd2),
            "closed window must be removed from registry"
        );
        assert!(
            session.controller.has_active_previews() && session.controller.timeline().is_active(),
            "finish_placement must not cancel the closing/reflow preview for a closed window"
        );
    }

    #[cfg(windows)]
    #[test]
    fn taskbar_created_and_power_resume_schedule_refresh_and_preserve_resume_cleanup() {
        let mut config = MotionConfig::default();
        config.motion.renderer = Some(crate::config::RendererMode::Hybrid);
        config.motion.follow_windows = false;
        let mut session = test_session::far_session_with(10, config, 1);
        let area = session.area();
        let app1 = test_session::App::normal(Rect::new(area.x, area.y, 420, 260));
        let app2 = test_session::App::normal(Rect::new(area.x + 20, area.y + 20, 420, 260));
        assert_eq!(session.opens(&app1), WindowMode::Tiling);
        assert_eq!(session.opens(&app2), WindowMode::Tiling);
        assert!(
            session.controller.has_active_previews(),
            "test setup must start an active preview before sending system events"
        );
        let (tx, rx) = mpsc::channel();

        // TaskbarCreated schedules the 150 ms desktop refresh without running suspend/resume teardown.
        tx.send(SystemEvent::TaskbarCreated).unwrap();
        session.system_events(&rx, 1_000 * 1_000_000);
        assert_eq!(session.desktop.noticed_ms, 1_000);
        assert_eq!(session.desktop.refresh_at, Some(1_150));
        assert!(
            session.controller.has_active_previews(),
            "TaskbarCreated must preserve active previews"
        );

        // PowerResume schedules the 150 ms desktop refresh and runs resume cleanup.
        tx.send(SystemEvent::PowerResume).unwrap();
        session.system_events(&rx, 2_000 * 1_000_000);
        assert_eq!(session.desktop.noticed_ms, 2_000);
        assert_eq!(session.desktop.refresh_at, Some(2_150));
        assert!(
            !session.controller.has_active_previews(),
            "PowerResume must cancel active previews"
        );
    }
}

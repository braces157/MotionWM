use std::collections::HashMap;
use std::sync::Arc;

use motionwm::commands::ManagerCommand;
use motionwm::controller::{
    Controller, ExternalWindowEvent, NORMAL_SETTLE_DELAY_MS, SettleAction, TRANSFER_SETTLE_DELAY_MS,
};
use motionwm::layout::{MonitorSpec, Rect, ResizeAxis, WindowId};
use motionwm::model::{HandleFingerprint, WorkspaceModel};
use motionwm::recovery::RecoveryJournal;
use motionwm::timeline::{EvaluatedTrack, Pose, TransitionKind};
use motionwm::win32::{CloakState, HideMode, PlatformBackend, PlatformError, RaisedWindow};

#[derive(Clone, Debug)]
struct MockWindow {
    pid: u32,
    bounds: Rect,
    app_cloaked: bool,
    shell_cloaked: bool,
    owns_shell_cloak: bool,
    switcher_hidden: bool,
    hidden: bool,
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
    set_bounds_calls: usize,
    set_float_bounds_calls: usize,
    refuse_resize_override: Option<Rect>,
}

#[derive(Default)]
struct MockBackend {
    minimums: HashMap<isize, (i32, i32)>,
    fixed_size: bool,
    windows: HashMap<isize, MockWindow>,
    foreground: Option<isize>,
    desktop_focus_calls: usize,
    event_log: Vec<String>,
    reject_visibility: bool,
    reject_bounds: bool,
    denied_handles: Vec<isize>,
    /// Apps that are too busy to hide or show their windows.
    busy_handles: Vec<isize>,
    journal_path: Option<std::path::PathBuf>,
    visibility_log: Vec<(isize, bool, usize)>,
    changes: std::rc::Rc<std::cell::Cell<usize>>,
    alt: bool,
    switcher: bool,
    /// The layout lists hidden windows from the bottom of the window order to the top.
    reversed_order: bool,
    /// How often covered windows were woken, and whether they are awake.
    woken: (usize, bool),
    /// Windows gives the keyboard only to a window that it shows.
    refuses_hidden_focus: bool,
}

impl MockBackend {
    fn register(&mut self, fp: HandleFingerprint, initial: Rect) {
        self.windows.insert(
            fp.hwnd,
            MockWindow {
                pid: fp.pid,
                bounds: initial,
                app_cloaked: false,
                shell_cloaked: false,
                owns_shell_cloak: false,
                switcher_hidden: false,
                hidden: false,
                minimized: false,
                maximized: false,
                fullscreen: false,
                set_bounds_calls: 0,
                set_float_bounds_calls: 0,
                refuse_resize_override: None,
            },
        );
    }
}

impl PlatformBackend for MockBackend {
    fn fixed_size(&self, _: isize) -> bool {
        self.fixed_size
    }
    fn is_window_valid(&self, fp: HandleFingerprint) -> bool {
        self.windows.get(&fp.hwnd).is_some_and(|w| w.pid == fp.pid)
    }

    fn is_window_minimized(&self, hwnd: isize) -> bool {
        self.windows.get(&hwnd).is_some_and(|w| w.minimized)
    }

    fn is_window_hidden(&self, hwnd: isize) -> bool {
        self.windows.get(&hwnd).is_some_and(|w| w.hidden)
    }

    fn cloak_state(&self, hwnd: isize) -> Option<CloakState> {
        self.windows.get(&hwnd).map(|w| CloakState {
            app: w.app_cloaked,
            shell: w.shell_cloaked,
            inherited: false,
        })
    }

    fn owns_shell_cloak(&self, fp: HandleFingerprint) -> bool {
        self.windows
            .get(&fp.hwnd)
            .is_some_and(|w| w.pid == fp.pid && w.owns_shell_cloak)
    }

    fn is_hidden_from_switcher(&self, fp: HandleFingerprint) -> bool {
        self.windows
            .get(&fp.hwnd)
            .is_some_and(|w| w.pid == fp.pid && w.switcher_hidden)
    }

    fn is_window_maximized(&self, hwnd: isize) -> bool {
        self.windows.get(&hwnd).is_some_and(|w| w.maximized)
    }

    fn is_window_fullscreen(&self, hwnd: isize, _monitor_rect: Rect, _work_rect: Rect) -> bool {
        self.windows.get(&hwnd).is_some_and(|w| w.fullscreen)
    }

    fn extended_frame_bounds(&self, hwnd: isize) -> Option<Rect> {
        self.windows.get(&hwnd).map(|w| w.bounds)
    }

    fn minimum_size(&self, fp: HandleFingerprint) -> Option<(i32, i32)> {
        self.minimums.get(&fp.hwnd).copied()
    }

    fn set_bounds(
        &mut self,
        fp: HandleFingerprint,
        target_extended: Rect,
    ) -> Result<(), PlatformError> {
        let Some(w) = self.windows.get_mut(&fp.hwnd) else {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        };
        if w.pid != fp.pid {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if self.reject_bounds {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        w.set_bounds_calls += 1;
        w.maximized = false;
        self.event_log.push(format!("bounds:{}", fp.hwnd));
        self.changes.set(self.changes.get() + 1);
        w.bounds = w.refuse_resize_override.unwrap_or(target_extended);
        Ok(())
    }

    fn set_float_bounds(
        &mut self,
        fp: HandleFingerprint,
        target: Rect,
    ) -> Result<(), PlatformError> {
        let Some(w) = self.windows.get_mut(&fp.hwnd) else {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        };
        if w.pid != fp.pid {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if self.reject_bounds {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        w.set_bounds_calls += 1;
        w.set_float_bounds_calls += 1;
        self.event_log.push(format!("float_bounds:{}", fp.hwnd));
        self.changes.set(self.changes.get() + 1);
        let applied = if self.fixed_size {
            Rect::new(target.x, target.y, w.bounds.width, w.bounds.height)
        } else {
            target
        };
        w.bounds = w.refuse_resize_override.unwrap_or(applied);
        Ok(())
    }

    fn set_cloaked(&mut self, fp: HandleFingerprint, cloaked: bool) -> Result<(), PlatformError> {
        self.event_log.push(format!("cloak:{}:{cloaked}", fp.hwnd));
        if let Some(path) = &self.journal_path {
            let disk = RecoveryJournal::with_file(path.clone());
            self.visibility_log
                .push((fp.hwnd, cloaked, disk.hidden_count()));
        }
        if self.reject_visibility || self.denied_handles.contains(&fp.hwnd) {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        if self.busy_handles.contains(&fp.hwnd) {
            return Err(PlatformError::NoAnswer(fp.hwnd));
        }
        self.changes.set(self.changes.get() + 1);
        let Some(w) = self.windows.get_mut(&fp.hwnd) else {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        };
        if w.pid != fp.pid {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        if cloaked {
            w.switcher_hidden = false;
            w.shell_cloaked = true;
            w.owns_shell_cloak = true;
        } else if w.owns_shell_cloak {
            w.switcher_hidden = false;
            w.shell_cloaked = false;
            w.owns_shell_cloak = false;
        } else {
            w.switcher_hidden = false;
            w.shell_cloaked = false;
            w.hidden = false;
        }
        Ok(())
    }

    fn set_hidden_with_mode(
        &mut self,
        fp: HandleFingerprint,
        mode: HideMode,
    ) -> Result<(), PlatformError> {
        let label = match mode {
            HideMode::Cloak => "cloak",
            HideMode::Hide => "hide",
        };
        self.event_log.push(format!("{label}:{}:true", fp.hwnd));
        if let Some(path) = &self.journal_path {
            let disk = RecoveryJournal::with_file(path.clone());
            self.visibility_log
                .push((fp.hwnd, true, disk.hidden_count()));
        }
        if self.reject_visibility || self.denied_handles.contains(&fp.hwnd) {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        if self.busy_handles.contains(&fp.hwnd) {
            return Err(PlatformError::NoAnswer(fp.hwnd));
        }
        self.changes.set(self.changes.get() + 1);
        let Some(w) = self.windows.get_mut(&fp.hwnd) else {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        };
        if w.pid != fp.pid {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        match mode {
            HideMode::Cloak => {
                w.switcher_hidden = false;
                w.hidden = false;
                w.shell_cloaked = true;
                w.owns_shell_cloak = true;
            }
            HideMode::Hide => {
                w.switcher_hidden = true;
                if !w.minimized {
                    w.shell_cloaked = true;
                    w.owns_shell_cloak = true;
                }
            }
        }
        Ok(())
    }

    fn raise_hidden(&mut self, windows: &[HandleFingerprint]) -> Vec<RaisedWindow> {
        for fp in windows {
            assert!(self.windows[&fp.hwnd].shell_cloaked, "only hidden windows");
            self.event_log.push(format!("raise:{}", fp.hwnd));
        }
        let above: Vec<_> = self.foreground.into_iter().collect();
        let mut raised: Vec<_> = windows
            .iter()
            .map(|&fp| RaisedWindow {
                fp,
                above: above.clone(),
            })
            .collect();
        if self.reversed_order {
            raised.reverse();
        }
        raised
    }

    fn lower_hidden(&mut self, windows: &[RaisedWindow]) {
        for RaisedWindow { fp, above } in windows {
            assert!(self.windows[&fp.hwnd].shell_cloaked, "only hidden windows");
            self.event_log
                .push(format!("lower:{}:{}", fp.hwnd, above.first().unwrap_or(&0)));
        }
    }

    fn holds_alt(&self) -> bool {
        self.alt
    }

    fn previews_open(&self) -> bool {
        self.switcher
    }

    fn wake_covered(&mut self, on: bool) {
        self.woken = (self.woken.0 + usize::from(on), on);
    }

    fn step_down(&mut self, fp: HandleFingerprint) {
        self.event_log.push(format!("step_down:{}", fp.hwnd));
    }

    fn focus_window(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        if !self.is_window_valid(fp) {
            return Err(PlatformError::HandleInvalidOrReused(fp));
        }
        self.foreground = Some(fp.hwnd);
        self.event_log.push(format!("focus:{}", fp.hwnd));
        Ok(())
    }

    fn focus_hidden(&mut self, fp: HandleFingerprint) -> Result<(), PlatformError> {
        assert!(self.windows[&fp.hwnd].shell_cloaked, "only hidden windows");
        if self.refuses_hidden_focus {
            return Err(PlatformError::AccessDenied(fp.hwnd));
        }
        self.focus_window(fp)
    }

    fn foreground_hwnd(&self) -> Option<isize> {
        self.foreground
    }

    fn focus_desktop(&mut self) {
        self.desktop_focus_calls += 1;
        self.foreground = None;
        self.event_log.push("focus_desktop".to_string());
    }
}

fn open(ctrl: &mut Controller<MockBackend>, id: u32, monitor: usize, now: u64) {
    let fp = HandleFingerprint {
        hwnd: id as isize,
        pid: id,
    };
    ctrl.backend_mut().register(fp, Rect::new(0, 0, 640, 480));
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(id),
            handle: Some(fp),
            monitor: Some(monitor),
            workspace: None,
            floating: None,
        },
        now,
    )
    .unwrap();
}

fn controller() -> Controller<MockBackend> {
    Controller::new(
        WorkspaceModel::new(specs(), 1).unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    )
}

#[test]
fn placement_reports_native_bounds_failure_to_the_caller() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.backend_mut().reject_bounds = true;
    let result = ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: None,
            monitor: Some(1),
            workspace: None,
            floating: None,
        },
        1,
    );
    assert!(matches!(
        result,
        Err(motionwm::controller::ControllerError::Platform(
            PlatformError::AccessDenied(1)
        ))
    ));
}

fn switch(workspace: u8) -> ManagerCommand {
    ManagerCommand::SwitchWorkspace {
        monitor: Some(1),
        workspace,
    }
}

const WIDER: ManagerCommand = ManagerCommand::Resize {
    axis: ResizeAxis::Width,
    delta_percent: 2,
};

/// Two windows next to each other, and the places that they and their tiles have.
fn pair() -> Controller<MockBackend> {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    ctrl
}

fn tiles(ctrl: &Controller<MockBackend>) -> [Rect; 2] {
    let mut places = Vec::new();
    ctrl.model().collect_visible_placements(&mut places);
    [1, 2].map(|id| places.iter().find(|p| p.window.0 == id).unwrap().rect)
}

fn frames(ctrl: &Controller<MockBackend>) -> [Rect; 2] {
    [1, 2].map(|hwnd| ctrl.backend().windows[&hwnd].bounds)
}

#[test]
fn an_app_gets_its_next_size_once_it_has_painted_the_last_one() {
    let (one, two) = (WindowId(1), WindowId(2));
    let mut ctrl = pair();
    ctrl.execute_command(WIDER, 1_000_000_000).unwrap();
    let first = tiles(&ctrl);
    assert_eq!(frames(&ctrl), first);

    // The key stays down, and both apps still paint. Only their tiles go on.
    for ms in [1_033, 1_066, 1_100] {
        ctrl.let_paint(vec![one, two]);
        let before = tiles(&ctrl);
        ctrl.execute_command(WIDER, ms * 1_000_000).unwrap();
        assert_ne!(tiles(&ctrl), before);
        assert_eq!(frames(&ctrl), first);
    }
    assert_eq!(ctrl.waiting_windows(), [one, two]);
    assert_eq!(ctrl.place_waiting(|_| false, 1_110), []);

    // Each one goes right to the newest size when it is done.
    let newest = tiles(&ctrl);
    assert_eq!(ctrl.place_waiting(|id| id == two, 1_120), [two]);
    assert_eq!(frames(&ctrl), [first[0], newest[1]]);
    // The next press reaches the one that waits and has painted by now.
    ctrl.let_paint(vec![two]);
    ctrl.execute_command(WIDER, 1_133_000_000).unwrap();
    assert_eq!(frames(&ctrl), [tiles(&ctrl)[0], newest[1]]);
    assert_eq!(ctrl.place_waiting(|_| true, 1_150), [two]);
    assert_eq!(frames(&ctrl), tiles(&ctrl));
    assert!(ctrl.waiting_windows().is_empty());

    // Nobody has to wait for a check of the last size.
    let checks = ctrl.poll_settle_checks(1_150 + NORMAL_SETTLE_DELAY_MS);
    assert!(
        checks
            .iter()
            .all(|c| matches!(c, SettleAction::Matched { .. }))
    );
    assert_eq!(checks.len(), 2);
}

#[test]
fn a_key_that_stays_down_moves_the_tiles_off_gently() {
    let mut moved = [0; 3];
    for (distance, repeats) in moved.iter_mut().zip([false, true, false]) {
        let mut ctrl = pair();
        // Only the press right after it counts.
        ctrl.expect_more();
        ctrl.execute_command(WIDER, 1_000_000_000).unwrap();
        if repeats {
            ctrl.expect_more();
        }
        let from = tiles(&ctrl)[1].x;
        ctrl.execute_command(WIDER, 1_500_000_000).unwrap();
        let to = tiles(&ctrl)[1].x;
        let mut frame = Vec::new();
        ctrl.timeline_mut()
            .evaluate_frame(1_508_333_333, &mut frame);
        let tile = frame.iter().find(|t| t.window.0 == 2).unwrap();
        assert!((to - from).abs() > 20);
        *distance = 100 * (tile.pose.rect.x - from) / (to - from);
    }
    // In the first picture at 120 Hz a tap covers a third of the way at once.
    assert!(moved[0] > 25 && moved[1] < 15, "{moved:?}");
    assert_eq!(moved[0], moved[2]);
}

#[test]
fn a_window_that_returns_to_the_size_it_still_has_waits_for_nothing() {
    let mut ctrl = pair();
    let narrower = ManagerCommand::Resize {
        axis: ResizeAxis::Width,
        delta_percent: -2,
    };
    ctrl.execute_command(WIDER, 1_000_000_000).unwrap();
    let first = tiles(&ctrl);
    for (command, ms) in [(WIDER, 1_033), (narrower, 1_066)] {
        ctrl.let_paint(vec![WindowId(1), WindowId(2)]);
        ctrl.execute_command(command, ms * 1_000_000).unwrap();
    }
    assert_eq!(tiles(&ctrl), first);
    ctrl.place_waiting(|_| true, 1_100);
    assert_eq!(frames(&ctrl), first);
    assert!(ctrl.waiting_windows().is_empty());
}

#[test]
fn every_other_command_finds_all_windows_in_their_places() {
    let hold = || {
        let mut ctrl = pair();
        ctrl.execute_command(WIDER, 1_000_000_000).unwrap();
        ctrl.let_paint(vec![WindowId(1), WindowId(2)]);
        ctrl.execute_command(WIDER, 1_033_000_000).unwrap();
        assert_ne!(frames(&ctrl), tiles(&ctrl));
        ctrl
    };
    for command in [
        switch(2),
        ManagerCommand::TogglePause,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
    ] {
        let mut ctrl = hold();
        let places = tiles(&ctrl);
        // Whoever says that somebody is busy means the resize before.
        ctrl.let_paint(vec![WindowId(1), WindowId(2)]);
        ctrl.execute_command(command, 1_050_000_000).unwrap();
        assert_eq!(frames(&ctrl), places, "{command:?}");
        assert!(ctrl.waiting_windows().is_empty());
    }

    // One that is gone gets nothing any more, and the other one takes its place.
    let mut ctrl = hold();
    let calls = ctrl.backend().windows[&2].set_bounds_calls;
    ctrl.backend_mut().windows.get_mut(&2).unwrap().minimized = true;
    let minimize = ManagerCommand::MinimizeWindow {
        window: WindowId(2),
    };
    ctrl.execute_command(minimize, 1_050_000_000).unwrap();
    assert_eq!(ctrl.backend().windows[&2].set_bounds_calls, calls);
    let mut places = Vec::new();
    ctrl.model().collect_visible_placements(&mut places);
    assert_eq!(frames(&ctrl)[0], places[0].rect);
    assert!(ctrl.waiting_windows().is_empty());
}

fn concurrent_slides() -> Controller<MockBackend> {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 0, 500_000_000);
    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 3,
        },
        1_100_000_000,
    )
    .unwrap();
    ctrl
}

fn sample_slides(ctrl: &mut Controller<MockBackend>, time_ms: u64) -> [Option<Pose>; 2] {
    let mut poses = [None; 2];
    let mut frame = Vec::new();
    let displays = specs();
    ctrl.for_each_preview(|area, timeline| {
        timeline.evaluate_frame(time_ms * 1_000_000, &mut frame);
        assert_eq!(frame.len(), 1);
        let index = 2 - frame[0].window.0 as usize;
        assert_eq!(area, Some(displays[index].work_rect));
        assert!(poses[index].replace(frame[0].pose).is_none());
    });
    poses
}

#[test]
fn glide_workspace_fades_in_place_and_reverses_from_the_visible_opacity() {
    use motionwm::config::{Easing, MotionSection};
    let mut ctrl = controller();
    ctrl.set_motion(MotionSection {
        workspace_easing: Easing::Glide,
        workspace_switch_ms: 220,
        ..MotionSection::DEFAULT
    });
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    let midway = sample_slides(&mut ctrl, 1100)[1].unwrap();
    let bounds = Rect::new(119, 32, 2729, 1736);
    assert_eq!(midway.rect, bounds);
    assert!((1..255).contains(&midway.alpha));
    ctrl.execute_command(switch(4), 1_101_000_000).unwrap();
    assert_eq!(sample_slides(&mut ctrl, 1101)[1], Some(midway));
    assert_eq!(
        sample_slides(&mut ctrl, 1321)[1],
        Some(Pose::opaque(bounds))
    );
}

#[test]
fn workspace_slides_finish_at_their_own_deadlines() {
    let mut ctrl = concurrent_slides();
    let initial = sample_slides(&mut ctrl, 1100);
    let later = sample_slides(&mut ctrl, 1140);
    for i in 0..2 {
        assert!(later[i].unwrap().rect.x > initial[i].unwrap().rect.x);
    }
    let duration = motionwm::timeline::TransitionKind::WorkspaceSwitch.duration_ms();
    let first_end = sample_slides(&mut ctrl, 1000 + duration);
    assert_eq!(first_end[1].unwrap().rect.x, 119 + 2757);
    let second_end = sample_slides(&mut ctrl, 1100 + duration);
    assert!(second_end[1].is_none());
    assert_eq!(second_end[0].unwrap().rect.x, -1012 + 1012);
    assert_eq!(sample_slides(&mut ctrl, 1200 + duration), [None; 2]);
}

#[test]
fn reversing_the_first_slide_preserves_both_last_poses_and_the_second_deadline() {
    let mut ctrl = concurrent_slides();
    let before = sample_slides(&mut ctrl, 1150);
    ctrl.execute_command(switch(4), 1_151_000_000).unwrap();
    let after = sample_slides(&mut ctrl, 1151);
    assert_eq!(after[1], before[1]);
    let later = sample_slides(&mut ctrl, 1200);
    assert!(later[1].unwrap().rect.x < before[1].unwrap().rect.x);
    assert!(later[0].unwrap().rect.x > before[0].unwrap().rect.x);
    let duration = motionwm::timeline::TransitionKind::WorkspaceSwitch.duration_ms();
    sample_slides(&mut ctrl, 1100 + duration);
    let end = sample_slides(&mut ctrl, 1151 + duration);
    assert_eq!(end[0], None);
    assert_eq!(
        end[1].unwrap(),
        Pose::opaque(Rect::new(119, 32, 2729, 1736))
    );
}

#[test]
fn watchdog_and_source_removal_retire_only_their_own_monitor() {
    let mut ctrl = concurrent_slides();
    let deadline = 1000
        + motionwm::timeline::TransitionKind::WorkspaceSwitch.duration_ms()
        + motionwm::lab::WATCHDOG_OVERDUE_GRACE_MS;
    let mut expired = Vec::new();
    ctrl.poll_watchdogs(deadline, |area| expired.push(area));
    assert_eq!(expired, [Some(specs()[1].work_rect)]);
    let survivor = sample_slides(&mut ctrl, deadline);
    assert!(survivor[0].is_some() && survivor[1].is_none());
    let mut ctrl = concurrent_slides();
    ctrl.handle_external_event(
        ExternalWindowEvent::Destroyed {
            window: WindowId(1),
        },
        1150,
    );
    let after = sample_slides(&mut ctrl, 1151);
    assert!(after[0].is_some() && after[1].is_none());
    ctrl.emergency_stop_and_restore();
    assert_eq!(sample_slides(&mut ctrl, 1160), [None; 2]);
}

#[test]
fn a_failed_preview_is_local_and_a_reflow_ends_only_the_slide_on_its_display() {
    let mut ctrl = concurrent_slides();
    ctrl.execute_with_preview(switch(4), 1_150_000_000, |timeline, _| timeline.cancel())
        .unwrap();
    let frame = sample_slides(&mut ctrl, 1160);
    assert!(frame[0].is_some() && frame[1].is_none());
    ctrl.execute_command(switch(2), 1_180_000_000).unwrap();
    assert!(sample_slides(&mut ctrl, 1190).iter().all(Option::is_some));
    open(&mut ctrl, 3, 1, 1_200_000_000);
    let mut frames = Vec::new();
    ctrl.for_each_preview(|area, _| frames.push(area));
    assert_eq!(frames, [None, Some(specs()[0].work_rect)]);
    ctrl.cancel_previews();
    assert_eq!(sample_slides(&mut ctrl, 1220), [None; 2]);
}

#[test]
fn a_command_on_one_display_lets_the_other_finish_its_motion() {
    let place = |ctrl: &mut Controller<MockBackend>, id: u32, at_ms: u64| {
        let mut frame = Vec::new();
        ctrl.for_each_preview(|area, timeline| {
            if area.is_none() {
                timeline.evaluate_frame(at_ms * 1_000_000, &mut frame);
            }
        });
        let tile = frame.iter().find(|t| t.window == WindowId(id));
        tile.map(|t| t.pose)
    };
    let start = || {
        let mut ctrl = controller();
        for (at, (id, monitor)) in [(1, 1), (2, 1), (3, 0)].into_iter().enumerate() {
            open(&mut ctrl, id, monitor, at as u64 * 1_000_000_000);
        }
        // Two tiles make room on the primary display.
        open(&mut ctrl, 4, 1, 4_000_000_000);
        let midway = place(&mut ctrl, 1, 4_050).unwrap();
        (ctrl, midway)
    };
    // Another tile opens on the portrait display.
    let (mut ctrl, midway) = start();
    open(&mut ctrl, 5, 0, 4_050_000_000);
    assert_eq!(place(&mut ctrl, 1, 4_050), Some(midway));
    assert!(place(&mut ctrl, 5, 4_050).is_some());
    let mut visible = Vec::new();
    ctrl.model().collect_visible_placements(&mut visible);
    let rest = visible
        .iter()
        .find(|p| p.window == WindowId(1))
        .unwrap()
        .rect;
    assert_ne!(midway.rect, rest);
    assert_eq!(place(&mut ctrl, 1, 4_900), Some(Pose::opaque(rest)));

    // Its workspace changes: that slide has a clock of its own.
    let (mut ctrl, midway) = start();
    let slide = ManagerCommand::SwitchWorkspace {
        monitor: Some(0),
        workspace: 3,
    };
    ctrl.execute_command(slide, 4_050_000_000).unwrap();
    assert_eq!(place(&mut ctrl, 1, 4_050), Some(midway));
    // On the same display, the slide takes over.
    ctrl.execute_command(switch(2), 4_060_000_000).unwrap();
    assert_eq!(place(&mut ctrl, 1, 4_060), None);
}

#[test]
fn a_tile_that_fills_the_display_grows_over_its_neighbor() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 1_000_000_000);
    let mut before = Vec::new();
    ctrl.model().collect_visible_placements(&mut before);
    let rest = before
        .iter()
        .find(|p| p.window == WindowId(1))
        .unwrap()
        .rect;
    let full = ManagerCommand::ToggleFullscreen;
    ctrl.execute_with_preview(full, 2_000_000_000, |_, tracks| {
        // Back to front.
        let windows: Vec<_> = tracks.iter().map(|t| t.window.0).collect();
        assert_eq!(windows, [1, 2]);
        assert_eq!(tracks[0].start, Pose::opaque(rest));
        assert_eq!(tracks[0].end, Pose::opaque(rest));
    })
    .unwrap();
    assert!(ctrl.backend().windows[&1].shell_cloaked);
}

#[test]
fn live_recovery_releases_both_slides_and_accepts_future_switches() {
    let mut ctrl = concurrent_slides();
    assert!(ctrl.has_active_previews());
    assert_eq!(ctrl.recover_windows().restored, 2);
    assert!(!ctrl.has_active_previews());
    ctrl.execute_command(switch(4), 1_200_000_000).unwrap();
    let frame = sample_slides(&mut ctrl, 1210);
    assert!(frame[0].is_none() && frame[1].is_some());
}

#[test]
fn removing_the_first_monitor_retains_the_other_displays_slide_area() {
    let mut ctrl = concurrent_slides();
    ctrl.execute_command(ManagerCommand::RemoveMonitor { monitor: 0 }, 1_150_000_000)
        .unwrap();
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 4,
        },
        1_170_000_000,
    )
    .unwrap();
    let mut areas = Vec::new();
    ctrl.for_each_preview(|area, _| areas.push(area));
    assert_eq!(areas, [Some(specs()[1].work_rect)]);
}

#[test]
fn slide_to_empty_and_reverse_keeps_the_visible_pose_on_one_monitor() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 0, 500_000_000);
    let origin = Pose::opaque(Rect::new(119, 32, 2729, 1736));
    let mut frame = Vec::new();
    let mut prepared = false;
    let changes = ctrl.backend().changes.clone();
    let before = changes.get();
    ctrl.execute_with_preview(switch(2), 1_000_000_000, |timeline, targets| {
        assert_eq!(changes.get(), before);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].window, WindowId(1));
        assert_eq!(targets[0].start, origin);
        assert_eq!(targets[0].end, origin.shifted(2757, 0));
        timeline.evaluate_frame(1_000_000_000, &mut frame);
        assert_eq!(frame[0].pose, origin);
        prepared = true;
    })
    .unwrap();
    assert!(prepared && ctrl.backend().windows[&1].shell_cloaked);
    ctrl.timeline_mut()
        .evaluate_frame(1_100_000_000, &mut frame);
    let halfway = frame[0].pose;
    assert!((120..2876).contains(&halfway.rect.x));
    ctrl.execute_command(switch(4), 1_100_000_000).unwrap();
    ctrl.timeline_mut()
        .evaluate_frame(1_100_000_000, &mut frame);
    assert_eq!(frame[0].pose, halfway);
    ctrl.timeline_mut()
        .evaluate_frame(1_600_000_000, &mut frame);
    assert_eq!(frame[0].pose, origin);
    assert!(!ctrl.backend().windows[&1].shell_cloaked);
    ctrl.execute_with_preview(switch(4), 1_700_000_000, |_, _| {
        panic!("unchanged workspace")
    })
    .unwrap();
}

#[test]
fn switching_between_populated_workspaces_moves_both_tiles_by_the_same_distance() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(3), 500_000_000).unwrap();
    open(&mut ctrl, 2, 1, 1_100_000_000);
    ctrl.execute_command(switch(4), 1_600_000_000).unwrap();
    let mut frame = Vec::new();
    ctrl.timeline_mut()
        .evaluate_frame(1_725_000_000, &mut frame);
    assert_eq!(frame.len(), 2);
    let incoming = frame
        .iter()
        .find(|f| f.window == WindowId(1))
        .unwrap()
        .pose
        .rect;
    let outgoing = frame
        .iter()
        .find(|f| f.window == WindowId(2))
        .unwrap()
        .pose
        .rect;
    assert!(outgoing.x < 119 && incoming.x > 119);
    assert_eq!(incoming.x - outgoing.x, 2757);
}

#[test]
fn closing_a_tile_prepares_the_survivor_before_it_expands_and_forgets_hidden_sources() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    let changes = ctrl.backend().changes.clone();
    let before = changes.get();
    ctrl.backend_mut().windows.remove(&2);
    let close = |id| ManagerCommand::CloseWindow {
        window: Some(WindowId(id)),
    };
    let mut prepared = false;
    ctrl.execute_with_preview(close(2), 1_000_000_000, |_, targets| {
        assert_eq!(changes.get(), before);
        // Windows fades the other one out.
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].window, WindowId(1));
        assert_eq!(targets[0].start.rect.width, 1354);
        assert_eq!(targets[0].end.rect.width, 2729);
        assert!(targets[0].native_scale);
        prepared = true;
    })
    .unwrap();
    assert!(prepared);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
    ctrl.execute_command(switch(2), 1_500_000_000).unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    ctrl.execute_command(ManagerCommand::TogglePause, 1_525_000_000)
        .unwrap();
    ctrl.execute_command(close(1), 1_550_000_000).unwrap();
    assert!(ctrl.model().window(WindowId(1)).is_none());
    assert_eq!(ctrl.recovery().hidden_count(), 0);
    assert_eq!(ctrl.timeline().track_count(), 0);
    ctrl.execute_command(ManagerCommand::TogglePause, 1_575_000_000)
        .unwrap();
    assert!(ctrl.poll_settle_checks(2000).is_empty());
}

#[test]
fn failed_visibility_changes_preserve_only_real_recovery_obligations() {
    use motionwm::controller::ControllerError;
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.backend_mut().reject_visibility = true;
    assert!(matches!(
        ctrl.execute_command(switch(2), 500_000_000),
        Err(ControllerError::Platform(PlatformError::AccessDenied(1)))
    ));
    assert_eq!(ctrl.recovery().hidden_count(), 0);
    ctrl.backend_mut().reject_visibility = false;
    ctrl.execute_command(switch(4), 1_000_000_000).unwrap();
    ctrl.execute_command(switch(2), 1_500_000_000).unwrap();
    ctrl.backend_mut().reject_visibility = true;
    assert!(matches!(
        ctrl.execute_command(switch(4), 2_000_000_000),
        Err(ControllerError::Platform(PlatformError::AccessDenied(1)))
    ));
    assert_eq!(ctrl.recovery().hidden_count(), 1);
}

fn specs() -> Vec<MonitorSpec> {
    vec![
        MonitorSpec {
            id: "portrait".to_owned(),
            monitor_rect: Rect::new(-1080, 0, 1080, 1920),
            work_rect: Rect::from_ltrb(-1022, 10, -10, 1910),
            dpi: 120,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 4,
        },
        MonitorSpec {
            id: "primary".to_owned(),
            monitor_rect: Rect::new(0, 0, 2880, 1800),
            work_rect: Rect::from_ltrb(105, 18, 2862, 1782),
            dpi: 168,
            inner_gap_logical_px: 12,
            outer_gap_logical_px: 8,
            initial_workspace: 4,
        },
    ]
}

#[test]
fn dropping_a_tile_uses_the_dragged_id_and_animates_the_observed_frame() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    let left = ctrl.backend().windows[&1].bounds;
    let right = ctrl.backend().windows[&2].bounds;
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(2)));
    ctrl.execute_command(
        ManagerCommand::BeginUserDrag {
            window: WindowId(1),
        },
        1_000_000_000,
    )
    .unwrap();
    let released = Rect::new(1220, 102, left.width, left.height);
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = released;
    let before = ctrl.backend().changes.get();
    let mut preview = false;
    ctrl.execute_with_preview(
        ManagerCommand::DropTile { x: 2100, y: 700 },
        1_300_000_000,
        |_, tracks| {
            preview = true;
            assert_eq!(tracks.len(), 2);
            let dragged = tracks.iter().find(|t| t.window == WindowId(1)).unwrap();
            assert_eq!(dragged.start.rect, released);
            assert_eq!(dragged.end.rect, right);
        },
    )
    .unwrap();
    assert!(preview);
    assert_eq!(ctrl.model().dragging_window(), None);
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(1)));
    assert_eq!(ctrl.backend().foreground, Some(1));
    assert_eq!(ctrl.backend().windows[&1].bounds, right);
    assert_eq!(ctrl.backend().windows[&2].bounds, left);
    assert_eq!(ctrl.backend().changes.get(), before + 2);
    assert_release_duration(&mut ctrl, motionwm::timeline::TransitionKind::ReflowOrSwap);
}

fn assert_release_duration(
    ctrl: &mut Controller<MockBackend>,
    expected: motionwm::timeline::TransitionKind,
) {
    use motionwm::timeline::FrameStatus;
    let mut frame = Vec::new();
    let end = (1300 + expected.duration_ms()) * 1_000_000;
    assert!(matches!(
        ctrl.timeline_mut().evaluate_frame(end - 1, &mut frame),
        FrameStatus::Active { .. }
    ));
    assert!(matches!(
        ctrl.timeline_mut().evaluate_frame(end, &mut frame),
        FrameStatus::Completed { .. }
    ));
}

#[test]
fn narrowing_the_portrait_tile_preserves_its_left_edge_during_transfer_and_reversal() {
    use motionwm::layout::Direction;
    let mut ctrl = controller();
    open(&mut ctrl, 1, 0, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    let mut frames = Vec::new();
    for (direction, start) in [
        (Direction::Left, 1_000_000_000),
        (Direction::Right, 1_090_000_000),
    ] {
        ctrl.execute_command(ManagerCommand::MoveDirection { direction }, start)
            .unwrap();
        for ms in (0..90).step_by(8) {
            ctrl.timeline_mut()
                .evaluate_frame(start + ms * 1_000_000, &mut frames);
            let fixed = frames.iter().find(|f| f.window == WindowId(1)).unwrap();
            assert!(fixed.native_scale);
            assert_eq!(fixed.pose.rect.x, -1012);
            assert_eq!(fixed.pose.rect.height, 1880);
            assert!((488..=992).contains(&fixed.pose.rect.width));
        }
    }
    assert_eq!(
        ctrl.backend().windows[&1].bounds,
        Rect::new(-1012, 20, 992, 1880)
    );
    assert_eq!(
        ctrl.backend().windows[&2].bounds,
        Rect::new(119, 32, 2729, 1736)
    );
}

#[test]
fn drop_and_plain_arrow_cross_to_the_other_dpi_with_transfer_timing() {
    use motionwm::layout::Direction;
    for pointer in [true, false] {
        let mut ctrl = controller();
        open(&mut ctrl, 1, 0, 0);
        ctrl.backend_mut().foreground = Some(1);
        let mut released = ctrl.backend().windows[&1].bounds;
        let command = if pointer {
            ctrl.execute_command(
                ManagerCommand::BeginUserDrag {
                    window: WindowId(1),
                },
                1_000_000_000,
            )
            .unwrap();
            released = Rect::new(220, 90, 1389, 2632);
            ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = released;
            ManagerCommand::DropTile { x: 600, y: 140 }
        } else {
            ManagerCommand::MoveDirection {
                direction: Direction::Right,
            }
        };
        let mut preview = false;
        ctrl.execute_with_preview(command, 1_300_000_000, |_, tracks| {
            preview = true;
            assert!(tracks[0].native_scale);
            assert_eq!(tracks[0].start.rect, released);
        })
        .unwrap();
        assert!(preview);
        assert_eq!(ctrl.model().focused_monitor(), 1);
        assert_eq!(
            ctrl.backend().windows[&1].bounds,
            Rect::new(119, 32, 2729, 1736)
        );
        assert_release_duration(
            &mut ctrl,
            motionwm::timeline::TransitionKind::MonitorTransfer,
        );
        ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds.width -= 4;
        assert!(matches!(
            ctrl.poll_settle_checks(1300 + TRANSFER_SETTLE_DELAY_MS)
                .as_slice(),
            [SettleAction::Corrected { .. }]
        ));
    }
}

/// Takes a tile into the hand and lets go of it with this frame and the pointer there.
fn carry(ctrl: &mut Controller<MockBackend>, id: u32, released: Rect, (x, y): (i32, i32)) {
    let window = WindowId(id);
    ctrl.execute_command(ManagerCommand::BeginUserDrag { window }, 300_000_000_000)
        .unwrap();
    let app = ctrl.backend_mut().windows.get_mut(&(id as isize)).unwrap();
    app.bounds = released;
    ctrl.execute_command(ManagerCommand::DropTile { x, y }, 301_000_000_000)
        .unwrap();
}

/// On a display with another scale, an app takes the size that it wants. It does not get as
/// narrow as Windows asks for, or a terminal shows whole letters.
#[test]
fn a_tile_goes_to_another_display_whatever_size_its_app_takes_there() {
    let pair = || {
        let mut ctrl = controller();
        open(&mut ctrl, 1, 1, 0);
        open(&mut ctrl, 2, 1, 1_000_000_000);
        ctrl
    };
    let place = |ctrl: &Controller<MockBackend>, id: u32| {
        let home = ctrl.model().window(WindowId(id)).unwrap().monitor;
        (home, ctrl.backend().windows[&(id as isize)].bounds)
    };
    let [first, second] = [1, 2].map(|id| place(&pair(), id).1);
    assert_eq!((second.width, second.height), (1354, 1736));
    let whole = Rect::new(119, 32, 2729, 1736);
    let portrait = Rect::new(-1012, 20, 992, 1880);
    for (what, width, height) in [
        ("as Windows scales it", 967, 1240),
        ("not as narrow", 1004, 1240),
        ("whole letters", 951, 1226),
        ("where Windows snaps it", 540, 1920),
    ] {
        let mut ctrl = pair();
        let released = Rect::new(-1060, 0, width, height);
        carry(&mut ctrl, 2, released, (-700, 15));
        assert_eq!(place(&ctrl, 2), (0, portrait), "{what}");
        assert_eq!(place(&ctrl, 1), (1, whole), "{what}");
        assert_eq!(ctrl.model().focused_monitor(), 0, "{what}");
        // And back again.
        let released = Rect::new(400, 90, width * 3 / 2, height * 3 / 2);
        carry(&mut ctrl, 2, released, (2600, 105));
        assert_eq!(place(&ctrl, 2), (1, second), "{what}");
        assert_eq!(place(&ctrl, 1), (1, first), "{what}");
    }
    // The pointer decides, also when most of the window hangs over the other display.
    let mut ctrl = pair();
    carry(&mut ctrl, 2, Rect::new(-680, 90, 1004, 1240), (200, 105));
    assert_eq!(
        [place(&ctrl, 2), place(&ctrl, 1)],
        [(1, first), (1, second)]
    );
    // On its own display, another size means that Windows has snapped it.
    let mut ctrl = pair();
    carry(&mut ctrl, 2, Rect::new(0, 0, 1440, 1800), (1, 900));
    assert_eq!(
        [place(&ctrl, 1), place(&ctrl, 2)],
        [(1, first), (1, second)]
    );
}

#[test]
fn canceled_or_resized_drag_cannot_swap_with_an_unrelated_pointer_target() {
    for case in [
        "cancel",
        "resize",
        "keyboard",
        "same slot",
        "maximized",
        "hidden",
        "cloaked",
        "paused",
        "floating",
    ] {
        let mut ctrl = controller();
        open(&mut ctrl, 1, 1, 0);
        open(&mut ctrl, 2, 1, 500_000_000);
        if case == "floating" {
            ctrl.execute_command(ManagerCommand::ToggleFloating, 550_000_000)
                .unwrap();
        }
        let original = ctrl.backend().windows[&2].bounds;
        let peer = ctrl.backend().windows[&1].bounds;
        let before = ctrl.backend().changes.get();
        ctrl.execute_command(
            ManagerCommand::BeginUserDrag {
                window: WindowId(2),
            },
            1_000_000_000,
        )
        .unwrap();
        let app = ctrl.backend_mut().windows.get_mut(&2).unwrap();
        if case != "cancel" {
            app.bounds.x -= 200;
        }
        match case {
            "resize" => app.bounds.width += 200,
            "maximized" => app.maximized = true,
            "hidden" => app.hidden = true,
            "cloaked" => app.shell_cloaked = true,
            "paused" => ctrl.model_mut().set_paused(true),
            _ => {}
        }
        let cmd = match case {
            "keyboard" => ManagerCommand::EndUserDrag,
            "same slot" => ManagerCommand::DropTile { x: 2150, y: 470 },
            _ => ManagerCommand::DropTile { x: 730, y: 470 },
        };
        ctrl.execute_command(cmd, 1_300_000_000).unwrap();
        assert_eq!(ctrl.model().dragging_window(), None);
        if case == "resize" {
            // The line between them is where the user has put it.
            let (mut wider, mut narrower) = (original, peer);
            wider.x -= 200;
            wider.width += 200;
            narrower.width -= 200;
            assert_eq!(ctrl.backend().windows[&2].bounds, wider);
            assert_eq!(ctrl.backend().windows[&1].bounds, narrower);
            assert_release_duration(&mut ctrl, motionwm::timeline::TransitionKind::ReflowOrSwap);
            continue;
        }
        assert_eq!(ctrl.backend().windows[&1].bounds, peer, "{case}");
        if matches!(case, "keyboard" | "same slot") {
            assert_eq!(ctrl.backend().windows[&2].bounds, original, "{case}");
            assert_release_duration(
                &mut ctrl,
                motionwm::timeline::TransitionKind::SmallAdjustment,
            );
        } else {
            assert_eq!(ctrl.backend().changes.get(), before, "{case}");
        }
    }
}

#[test]
fn a_corner_moves_both_lines_and_the_edge_of_the_display_none() {
    use motionwm::model::LayoutMode;
    let mut ctrl = controller();
    let workspace = ctrl.model().active_workspace(1).unwrap();
    ctrl.model_mut()
        .set_workspace_layout_mode(1, workspace, LayoutMode::VerticalStack)
        .unwrap();
    for id in 1..=3 {
        open(&mut ctrl, id, 1, u64::from(id) * 500_000_000);
    }
    let bounds = |ctrl: &Controller<MockBackend>, id: isize| ctrl.backend().windows[&id].bounds;
    let [main, upper, lower] = [1, 2, 3].map(|id| bounds(&ctrl, id));
    let mut drag = |now_ms: u64, change: fn(&mut Rect)| {
        let window = WindowId(2);
        ctrl.execute_command(ManagerCommand::BeginUserDrag { window }, now_ms * 1_000_000)
            .unwrap();
        change(&mut ctrl.backend_mut().windows.get_mut(&2).unwrap().bounds);
        let release = ManagerCommand::DropTile { x: 900, y: 900 };
        ctrl.execute_command(release, (now_ms + 300) * 1_000_000)
            .unwrap();
        [1, 2, 3].map(|id| bounds(&ctrl, id))
    };
    // The lower left corner goes up and to the left.
    let after = drag(3000, |r| {
        r.x -= 120;
        r.width += 120;
        r.height -= 150;
    });
    assert_eq!(after[0].right(), main.right() - 120);
    let corner = (after[1].left(), after[1].bottom());
    assert_eq!(corner, (upper.left() - 120, upper.bottom() - 150));
    assert_eq!(
        (after[2].left(), after[2].top()),
        (lower.left() - 120, lower.top() - 150)
    );
    assert_eq!(
        (after[2].right(), after[2].bottom()),
        (lower.right(), lower.bottom())
    );
    // Nothing is beyond the upper right corner. The tile takes its window back.
    let again = drag(5000, |r| {
        r.y += 80;
        r.width -= 90;
        r.height -= 80;
    });
    assert_eq!(again, after);
}

#[test]
fn native_drag_waits_for_release_then_snaps_once_from_observed_frame() {
    for observed in [
        Rect::new(-1045, 147, 2729, 1736),
        Rect::new(119, 32, 900, 720),
    ] {
        let mut ctrl = controller();
        open(&mut ctrl, 2, 0, 0);
        open(&mut ctrl, 1, 1, 1_000_000_000);
        let window = WindowId(1);
        let target = ctrl.backend().windows[&1].bounds;
        let peer = ctrl.backend().windows[&2].bounds;
        ctrl.backend_mut().foreground = Some(2);
        ctrl.execute_command(ManagerCommand::BeginUserDrag { window }, 1_020_000_000)
            .unwrap();
        ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = observed;
        ctrl.handle_external_event(ExternalWindowEvent::LateAppResize { window }, 1030);
        assert!(ctrl.poll_settle_checks(1300).is_empty());
        assert_eq!(ctrl.backend().windows[&1].bounds, observed);
        let mut frame = Vec::new();
        let mut prepared = false;
        let changes = ctrl.backend().changes.clone();
        let before = changes.get();
        let transition = ctrl
            .execute_with_preview(
                ManagerCommand::EndUserDrag,
                1_310_000_000,
                |timeline, targets| {
                    assert_eq!(changes.get(), before);
                    assert_eq!(targets.len(), 1);
                    assert_eq!(targets[0].start, Pose::opaque(observed));
                    assert_eq!(targets[0].end, Pose::opaque(target));
                    timeline.evaluate_frame(1_310_000_000, &mut frame);
                    assert_eq!(frame[0].pose, Pose::opaque(observed));
                    prepared = true;
                },
            )
            .unwrap();
        assert!(prepared);
        assert_eq!(
            transition
                .before
                .iter()
                .find(|p| p.window == window)
                .unwrap()
                .rect,
            observed
        );
        assert_eq!(ctrl.backend().windows[&1].bounds, target);
        assert_eq!(ctrl.backend().windows[&2].bounds, peer);
        assert_eq!(ctrl.backend().foreground, Some(2));
        assert_eq!(changes.get(), before + 1);
        let duration = motionwm::timeline::TransitionKind::SmallAdjustment.duration_ms();
        ctrl.timeline_mut()
            .evaluate_frame((1310 + duration) * 1_000_000, &mut frame);
        assert_eq!(frame[0].pose, Pose::opaque(target));
        assert!(!ctrl.timeline().is_active());
    }
}

#[test]
fn native_release_ignores_non_tiles_hidden_and_unavailable_windows() {
    for case in [
        "floating",
        "hidden",
        "paused",
        "minimized",
        "maximized",
        "reused",
        "already matched",
    ] {
        let mut ctrl = controller();
        open(&mut ctrl, 1, 1, 0);
        if case == "floating" {
            ctrl.execute_command(ManagerCommand::ToggleFloating, 400_000_000)
                .unwrap();
        }
        ctrl.execute_command(
            ManagerCommand::BeginUserDrag {
                window: WindowId(1),
            },
            500_000_000,
        )
        .unwrap();
        match case {
            "hidden" => {
                ctrl.execute_command(switch(2), 600_000_000).unwrap();
            }
            "paused" => ctrl.model_mut().set_paused(true),
            "minimized" => ctrl.backend_mut().windows.get_mut(&1).unwrap().minimized = true,
            "maximized" => ctrl.backend_mut().windows.get_mut(&1).unwrap().maximized = true,
            "reused" => ctrl.backend_mut().windows.get_mut(&1).unwrap().pid = 999,
            _ => {}
        }
        if case != "already matched" {
            ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds.x = -1045;
        }
        let before = ctrl.backend().changes.get();
        ctrl.execute_with_preview(ManagerCommand::EndUserDrag, 800_000_000, |_, _| {
            panic!("unexpected preview for {case}")
        })
        .unwrap();
        assert_eq!(ctrl.model().dragging_window(), None);
        ctrl.poll_settle_checks(1200);
        assert_eq!(ctrl.backend().changes.get(), before, "{case}");
    }
}

#[test]
fn late_move_or_resize_gets_one_correction_and_two_pixels_are_tolerated_after_it() {
    for delta in [
        [3, 0, 0, 0],
        [0, -3, 0, 0],
        [0, 0, 3, 0],
        [0, 0, 0, -3],
        [2, -2, 2, -2],
    ] {
        let mut ctrl = controller();
        open(&mut ctrl, 1, 1, 0);
        ctrl.poll_settle_checks(500);
        let target = ctrl.backend().windows[&1].bounds;
        let observed = Rect::new(
            target.x + delta[0],
            target.y + delta[1],
            target.width + delta[2],
            target.height + delta[3],
        );
        let native = ctrl.backend_mut().windows.get_mut(&1).unwrap();
        native.bounds = observed;
        native.refuse_resize_override = Some(observed);
        let event = ExternalWindowEvent::LateAppResize {
            window: WindowId(1),
        };
        ctrl.handle_external_event(event, 600);
        let actions = ctrl.poll_settle_checks(600 + NORMAL_SETTLE_DELAY_MS);
        assert!(
            matches!(actions.as_slice(), [SettleAction::Corrected { .. }]),
            "{delta:?}"
        );
        ctrl.handle_external_event(event, 601 + NORMAL_SETTLE_DELAY_MS);
        let next = ctrl.poll_settle_checks(601 + 2 * NORMAL_SETTLE_DELAY_MS);
        if delta[0] == 2 {
            assert!(matches!(next.as_slice(), [SettleAction::Matched { .. }]));
        } else {
            assert!(matches!(
                next.as_slice(),
                [SettleAction::SkippedAlreadyCorrected { .. }]
            ));
        }
        assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, 2);
    }
}

#[test]
fn a_window_that_is_one_pixel_off_goes_back_to_its_tile() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.poll_settle_checks(500);
    let target = ctrl.backend().windows[&1].bounds;
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds.x += 1;
    let event = ExternalWindowEvent::LateAppResize {
        window: WindowId(1),
    };
    ctrl.handle_external_event(event, 600);
    ctrl.poll_settle_checks(600 + NORMAL_SETTLE_DELAY_MS);
    assert_eq!(ctrl.backend().windows[&1].bounds, target);
}

#[test]
fn after_a_pause_every_window_is_back_in_its_place() {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    for id in 1..=3 {
        open(&mut ctrl, id, 1, 100_000_000);
    }
    ctrl.execute_command(ManagerCommand::TogglePause, 1_000_000_000)
        .unwrap();
    ctrl.backend_mut().windows.remove(&2);
    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        1_100_000_000,
    )
    .unwrap();
    // The user puts a window somewhere else.
    ctrl.backend_mut().windows.get_mut(&3).unwrap().bounds = Rect::new(5, 5, 300, 200);
    ctrl.execute_command(ManagerCommand::TogglePause, 2_000_000_000)
        .unwrap();
    let mut tiles = Vec::new();
    ctrl.model().collect_visible_placements(&mut tiles);
    assert_eq!(tiles.len(), 2);
    for tile in tiles {
        let native = &ctrl.backend().windows[&(tile.window.0 as isize)];
        assert_eq!(native.bounds, tile.rect);
        assert!(!native.shell_cloaked);
    }
}

/// They start where the user has left them.
#[test]
fn after_a_pause_windows_glide_to_their_places() {
    let mut ctrl = two_workspaces();
    let mut tiles = Vec::new();
    ctrl.model().collect_visible_placements(&mut tiles);
    let place = |id| {
        tiles
            .iter()
            .find(|t| t.window == WindowId(id))
            .unwrap()
            .rect
    };
    let (first, second) = (place(1), place(2));
    let moved = Rect::new(second.x - 90, second.y + 40, 300, 200);
    let other_display = ctrl.model().monitor_spec(0).unwrap().work_rect;
    let mut now_ms = 10_000;
    for (at, tracks) in [
        (second, vec![]),
        (moved, vec![(1, first, first), (2, moved, second)]),
        // It would have to cross both displays.
        (other_display, vec![(1, first, first), (2, second, second)]),
    ] {
        let pause = ManagerCommand::TogglePause;
        assert!(tracks_of(&mut ctrl, pause, now_ms).is_empty());
        ctrl.backend_mut().windows.get_mut(&2).unwrap().bounds = at;
        assert_eq!(tracks_of(&mut ctrl, pause, now_ms + 500), tracks, "{at:?}");
        assert_eq!(ctrl.has_active_previews(), !tracks.is_empty());
        assert_eq!(ctrl.backend().windows[&2].bounds, second);
        assert!(ctrl.backend().windows[&3].shell_cloaked);
        now_ms += 5_000;
        ctrl.cancel_previews();
    }
}

#[test]
fn what_the_taskbar_did_during_a_pause_counts_afterwards() {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    for id in 1..=3 {
        open(&mut ctrl, id, 1, 100_000_000);
    }
    let minimize = |id| ManagerCommand::MinimizeWindow {
        window: WindowId(id),
    };
    ctrl.execute_command(minimize(1), 500_000_000).unwrap();
    ctrl.backend_mut().windows.get_mut(&1).unwrap().minimized = true;
    ctrl.execute_command(ManagerCommand::TogglePause, 1_000_000_000)
        .unwrap();
    // One comes back, another one goes.
    ctrl.backend_mut().windows.get_mut(&1).unwrap().minimized = false;
    ctrl.backend_mut().windows.get_mut(&2).unwrap().minimized = true;
    ctrl.execute_command(minimize(2), 1_100_000_000).unwrap();
    ctrl.execute_command(ManagerCommand::TogglePause, 2_000_000_000)
        .unwrap();
    let mut tiles = Vec::new();
    ctrl.model().collect_visible_placements(&mut tiles);
    let mut ids: Vec<_> = tiles.iter().map(|t| t.window.0).collect();
    ids.sort_unstable();
    assert_eq!(ids, [1, 3]);
    for tile in tiles {
        let native = &ctrl.backend().windows[&(tile.window.0 as isize)];
        assert_eq!(native.bounds, tile.rect);
    }
}

#[test]
fn a_tile_restored_during_a_pause_is_not_hidden_behind_a_fullscreen_app() {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    for id in 1..=2 {
        open(&mut ctrl, id, 1, 100_000_000);
    }
    let minimize = ManagerCommand::MinimizeWindow {
        window: WindowId(1),
    };
    ctrl.execute_command(minimize, 500_000_000).unwrap();
    ctrl.backend_mut().windows.get_mut(&1).unwrap().minimized = true;
    ctrl.execute_command(ManagerCommand::ToggleFullscreen, 1_000_000_000)
        .unwrap();
    ctrl.execute_command(ManagerCommand::TogglePause, 1_500_000_000)
        .unwrap();
    ctrl.backend_mut().windows.get_mut(&1).unwrap().minimized = false;
    ctrl.execute_command(ManagerCommand::TogglePause, 2_000_000_000)
        .unwrap();
    let mut tiles = Vec::new();
    ctrl.model().collect_visible_placements(&mut tiles);
    assert_eq!(tiles.len(), 2, "both apps share the display");
    for tile in tiles {
        let native = &ctrl.backend().windows[&(tile.window.0 as isize)];
        assert_eq!(native.bounds, tile.rect);
        assert!(!native.shell_cloaked);
    }
}

#[test]
fn a_hidden_window_that_leaves_its_workspace_does_not_stay_hidden() {
    for close in [true, false] {
        let mut ctrl = controller();
        ctrl.execute_command(switch(2), 0).unwrap();
        open(&mut ctrl, 1, 1, 100_000_000);
        ctrl.execute_command(switch(4), 1_000_000_000).unwrap();
        ctrl.backend_mut().denied_handles.push(1);
        let window = WindowId(1);
        let command = if close {
            ManagerCommand::CloseWindow {
                window: Some(window),
            }
        } else {
            ManagerCommand::MinimizeWindow { window }
        };
        ctrl.execute_command(command, 2_000_000_000).unwrap();
        assert_eq!(ctrl.recovery().hidden_count(), 1);
        ctrl.backend_mut().denied_handles.clear();
        ctrl.poll_settle_checks(2_050);
        assert!(!ctrl.backend().windows[&1].shell_cloaked);
        assert_eq!(ctrl.recovery().hidden_count(), 0);
    }
}

#[test]
fn windows_that_a_new_explorer_shows_are_hidden_again() {
    let mut ctrl = controller();
    for (id, workspace) in [(1, 2), (2, 2), (3, 4)] {
        let now_ns = u64::from(id) * 1_000_000_000;
        ctrl.execute_command(switch(workspace), now_ns).unwrap();
        open(&mut ctrl, id, 1, now_ns + 100_000_000);
    }
    let cloaked = |ctrl: &Controller<MockBackend>| {
        [1, 2, 3].map(|hwnd| ctrl.backend().windows[&hwnd].shell_cloaked)
    };
    assert_eq!(cloaked(&ctrl), [true, true, false]);
    ctrl.poll_settle_checks(9_000);
    ctrl.backend_mut()
        .windows
        .get_mut(&2)
        .unwrap()
        .shell_cloaked = false;
    // Nobody looks for it on every frame.
    ctrl.poll_settle_checks(10_000);
    assert_eq!(cloaked(&ctrl), [true, false, false]);
    ctrl.check_hidden(10_000);
    ctrl.poll_settle_checks(10_050);
    assert_eq!(cloaked(&ctrl), [true, true, false]);
    assert_eq!(ctrl.recovery().hidden_count(), 2);
    assert!(!ctrl.has_pending_settle());
}

#[test]
fn a_window_that_could_not_be_hidden_is_hidden_a_moment_later() {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    open(&mut ctrl, 1, 1, 100_000_000);
    ctrl.backend_mut().denied_handles.push(1);
    assert!(ctrl.execute_command(switch(4), 1_000_000_000).is_err());
    assert!(!ctrl.backend().windows[&1].shell_cloaked);
    assert_eq!(ctrl.recovery().hidden_count(), 0);
    assert!(ctrl.has_pending_settle());
    ctrl.poll_settle_checks(1_050);
    assert_eq!(ctrl.recovery().hidden_count(), 0);

    ctrl.backend_mut().denied_handles.clear();
    ctrl.poll_settle_checks(1_200);
    assert!(ctrl.backend().windows[&1].shell_cloaked);
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    ctrl.poll_settle_checks(60_000);
    assert!(!ctrl.has_pending_settle());

    // It does not answer for a long time. Asking often would be a waste.
    ctrl.backend_mut().denied_handles.push(1);
    assert!(ctrl.execute_command(switch(2), 61_000_000_000).is_err());
    for now in (61_000..90_000).step_by(12) {
        ctrl.poll_settle_checks(now);
    }
    assert!(!ctrl.has_pending_settle());
    assert_eq!(ctrl.recovery().hidden_count(), 1, "a restart can show it");
    ctrl.backend_mut().denied_handles.clear();
    ctrl.poll_settle_checks(96_000);
    assert!(!ctrl.backend().windows[&1].shell_cloaked);
}

#[test]
fn a_busy_app_does_not_fail_the_command_and_keeps_its_record() {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    open(&mut ctrl, 1, 1, 100_000_000);
    ctrl.backend_mut().busy_handles.push(1);
    ctrl.execute_command(switch(4), 1_000_000_000).unwrap();
    // It disappears once it answers, and a crash before that must not lose it.
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    ctrl.execute_command(switch(2), 1_020_000_000).unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    ctrl.backend_mut().busy_handles.clear();
    ctrl.poll_settle_checks(1_100);
    assert!(!ctrl.backend().windows[&1].shell_cloaked);
    assert_eq!(ctrl.recovery().hidden_count(), 0);
    assert_eq!(ctrl.backend().foreground, Some(1), "it has the focus now");
}

#[test]
fn siblings_go_back_below_the_others_in_their_own_order() {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    for id in 1..=3 {
        open(&mut ctrl, id, 1, 100_000_000);
    }
    ctrl.execute_command(follow(3, 4), 1_000_000_000).unwrap();
    // The app that is lower on the screen can be higher in the window order.
    let raised = |ctrl: &Controller<MockBackend>, what: &str| -> Vec<String> {
        let log = &ctrl.backend().event_log;
        let of = |e: &String| Some(e.strip_prefix(what)?.split(':').next()?.to_owned());
        log.iter().filter_map(of).collect()
    };
    ctrl.backend_mut().reversed_order = true;
    ctrl.execute_command(follow(3, 2), 1_010_000_000).unwrap();
    assert_eq!(raised(&ctrl, "lower:"), raised(&ctrl, "raise:"));

    ctrl.backend_mut().event_log.clear();
    ctrl.execute_command(follow(3, 4), 2_000_000_000).unwrap();
    ctrl.execute_command(follow(3, 2), 2_010_000_000).unwrap();
    let order = raised(&ctrl, "lower:");
    assert_eq!(order, ["2", "1"], "{:?}", ctrl.backend().event_log);
}

#[test]
fn a_tray_hide_reflows_the_survivor_and_the_same_handle_can_reopen() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    let fp = ctrl.model().window(WindowId(2)).unwrap().handle.unwrap();
    ctrl.backend_mut().windows.get_mut(&2).unwrap().hidden = true;
    assert!(ctrl.should_unmanage_hidden(fp));
    // A switch can arrive before the deferred hide check. Do not claim or reveal this window.
    ctrl.execute_command(switch(3), 1_000_000_000).unwrap();
    assert!(!ctrl.recovery().contains(fp));
    ctrl.execute_command(switch(4), 1_500_000_000).unwrap();
    assert!(ctrl.backend().windows[&2].hidden);
    let mut prepared = false;
    ctrl.execute_with_preview(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        2_000_000_000,
        |_, tracks| {
            prepared = true;
            assert_eq!(tracks.len(), 1);
            assert_eq!(tracks[0].window, WindowId(1));
            assert_eq!(tracks[0].end.rect.width, 2729);
        },
    )
    .unwrap();
    assert!(prepared && ctrl.backend().windows[&2].hidden);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
    assert!(ctrl.model().window(WindowId(2)).is_none());
    ctrl.backend_mut().windows.get_mut(&2).unwrap().hidden = false;
    assert!(!ctrl.should_unmanage_hidden(fp));
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(3),
            handle: Some(fp),
            monitor: Some(1),
            workspace: None,
            floating: None,
        },
        2_500_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().all_windows().count(), 2);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);
    assert_eq!(ctrl.model().window(WindowId(3)).unwrap().handle, Some(fp));
}

#[test]
fn workspace_fallback_must_still_reveal_a_natively_hidden_tile() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    let fp = ctrl.model().window(WindowId(1)).unwrap().handle.unwrap();
    ctrl.execute_command(switch(3), 500_000_000).unwrap();
    let app = ctrl.backend_mut().windows.get_mut(&1).unwrap();
    app.hidden = true;
    app.shell_cloaked = false;
    app.owns_shell_cloak = false;
    assert!(!ctrl.should_unmanage_hidden(fp));
    ctrl.execute_command(switch(4), 1_000_000_000).unwrap();
    assert!(!ctrl.backend().windows[&1].hidden);
    assert!(!ctrl.should_unmanage_hidden(fp));
    assert_eq!(ctrl.recovery().hidden_count(), 0);
}

#[test]
fn minimize_and_virtual_desktop_hides_preserve_membership() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    let fp = ctrl.model().window(WindowId(1)).unwrap().handle.unwrap();
    for (hidden, minimized, app_cloaked, shell_cloaked) in [
        (false, true, false, false),
        (true, false, false, true),
        (false, false, false, true),
        (false, false, true, true),
        (false, false, false, false),
    ] {
        let app = ctrl.backend_mut().windows.get_mut(&1).unwrap();
        app.hidden = hidden;
        app.minimized = minimized;
        app.app_cloaked = app_cloaked;
        app.shell_cloaked = shell_cloaked;
        app.owns_shell_cloak = false;
        assert!(
            !ctrl.should_unmanage_hidden(fp),
            "case hidden={hidden} minimized={minimized} app_cloaked={app_cloaked} shell_cloaked={shell_cloaked}"
        );
    }
}

#[test]
fn app_cloaked_and_cloak_only_tray_hides_unmanage_and_reflow_siblings() {
    for (hidden, app_cloaked) in [(true, true), (false, true)] {
        let mut ctrl = controller();
        open(&mut ctrl, 1, 1, 0);
        open(&mut ctrl, 2, 1, 500_000_000);
        let fp = ctrl.model().window(WindowId(2)).unwrap().handle.unwrap();
        let app = ctrl.backend_mut().windows.get_mut(&2).unwrap();
        app.hidden = hidden;
        app.app_cloaked = app_cloaked;
        assert!(
            ctrl.should_unmanage_hidden(fp),
            "expected tray hide unmanage for hidden={hidden} app_cloaked={app_cloaked}"
        );
        ctrl.execute_command(
            ManagerCommand::CloseWindow {
                window: Some(WindowId(2)),
            },
            1_000_000_000,
        )
        .unwrap();
        assert!(ctrl.model().window(WindowId(2)).is_none());
        assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
    }
}

#[test]
fn minimize_to_tray_hides_unmanage_unlike_taskbar_minimize() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    let fp = ctrl.model().window(WindowId(1)).unwrap().handle.unwrap();

    let app = ctrl.backend_mut().windows.get_mut(&1).unwrap();
    app.hidden = false;
    app.minimized = true;
    app.app_cloaked = false;
    assert!(!ctrl.should_unmanage_hidden(fp));

    ctrl.backend_mut().windows.get_mut(&1).unwrap().hidden = true;
    assert!(ctrl.should_unmanage_hidden(fp));
}

#[test]
fn inactive_workspace_tray_hide_releases_shell_cloak_without_unhiding_app() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    let fp2 = ctrl.model().window(WindowId(2)).unwrap().handle.unwrap();

    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    assert!(ctrl.recovery().contains(fp2));
    assert!(ctrl.backend().owns_shell_cloak(fp2));
    assert!(ctrl.backend().windows[&2].shell_cloaked);

    let app = ctrl.backend_mut().windows.get_mut(&2).unwrap();
    app.hidden = true;
    app.app_cloaked = true;
    assert!(ctrl.should_unmanage_hidden(fp2));

    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        1_500_000_000,
    )
    .unwrap();
    assert!(ctrl.model().window(WindowId(2)).is_none());
    assert!(!ctrl.recovery().contains(fp2));
    assert!(!ctrl.backend().owns_shell_cloak(fp2));
    assert!(!ctrl.backend().windows[&2].shell_cloaked);
    assert!(
        ctrl.backend().windows[&2].hidden,
        "releasing shell cloak must not unhide an app-hidden tray window"
    );
    assert!(ctrl.backend().windows[&2].app_cloaked);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);
    ctrl.execute_command(switch(4), 2_000_000_000).unwrap();
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
}

#[test]
fn failed_cloak_release_on_close_or_minimize_preserves_hidden_bounds_and_recovery_record() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    let fp2 = ctrl.model().window(WindowId(2)).unwrap().handle.unwrap();
    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    assert!(ctrl.recovery().contains(fp2));
    ctrl.backend_mut().denied_handles.push(2);

    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        1_500_000_000,
    )
    .unwrap();
    assert!(ctrl.model().window(WindowId(2)).is_none());
    assert!(ctrl.recovery().contains(fp2));
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);
    ctrl.execute_command(switch(4), 2_000_000_000).unwrap();
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);

    let mut min_ctrl = controller();
    open(&mut min_ctrl, 1, 1, 0);
    open(&mut min_ctrl, 2, 1, 500_000_000);
    let min_fp2 = min_ctrl
        .model()
        .window(WindowId(2))
        .unwrap()
        .handle
        .unwrap();
    min_ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    assert!(min_ctrl.recovery().contains(min_fp2));
    min_ctrl.backend_mut().denied_handles.push(2);

    min_ctrl
        .execute_command(
            ManagerCommand::MinimizeWindow {
                window: WindowId(2),
            },
            1_500_000_000,
        )
        .unwrap();
    assert!(matches!(
        min_ctrl.model().window(WindowId(2)).unwrap().mode,
        motionwm::model::WindowMode::Minimized { .. }
    ));
    assert!(min_ctrl.recovery().contains(min_fp2));
    assert_eq!(min_ctrl.backend().windows[&1].bounds.width, 1354);
    min_ctrl.execute_command(switch(4), 2_000_000_000).unwrap();
    assert_eq!(min_ctrl.backend().windows[&1].bounds.width, 2729);
}

#[test]
fn foreign_virtual_desktop_cloak_preserves_membership_even_when_hidden_or_app_cloaked() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    let fp = ctrl.model().window(WindowId(1)).unwrap().handle.unwrap();
    for (hidden, app_cloaked) in [(true, false), (false, true), (true, true)] {
        let app = ctrl.backend_mut().windows.get_mut(&1).unwrap();
        app.shell_cloaked = true;
        app.owns_shell_cloak = false;
        app.hidden = hidden;
        app.app_cloaked = app_cloaked;
        assert!(
            !ctrl.should_unmanage_hidden(fp),
            "foreign shell cloak must preserve membership for hidden={hidden} app_cloaked={app_cloaked}"
        );
    }
}

#[test]
fn single_placement_per_command_never_resizes_on_animation_frames() {
    let mut backend = MockBackend::default();
    let fp1 = HandleFingerprint {
        hwnd: 0x1001,
        pid: 500,
    };
    backend.register(fp1, Rect::new(0, 0, 800, 600));

    let model = WorkspaceModel::new(specs(), 1).unwrap();
    let mut ctrl = Controller::new(model, backend, RecoveryJournal::in_memory());

    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp1),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        0,
    )
    .unwrap();

    // Real window resized ONCE for the command.
    assert_eq!(ctrl.backend().windows[&fp1.hwnd].set_bounds_calls, 1);

    // Tick 40 animation frames across 330 ms: ZERO additional SetWindowPos resizes!
    let mut frame: Vec<EvaluatedTrack> = Vec::with_capacity(8);
    for i in 1..=40u64 {
        let _ = ctrl
            .timeline_mut()
            .evaluate_frame(i * 8_333_333, &mut frame);
    }
    assert_eq!(ctrl.backend().windows[&fp1.hwnd].set_bounds_calls, 1);
}

#[test]
fn late_narrow_restore_and_cross_monitor_dpi_error_recover_with_one_bounded_correction() {
    let mut backend = MockBackend::default();
    let fp1 = HandleFingerprint {
        hwnd: 0x2001,
        pid: 600,
    };
    backend.register(fp1, Rect::new(119, 32, 2729, 1736));

    let model = WorkspaceModel::new(specs(), 1).unwrap();
    let mut ctrl = Controller::new(model, backend, RecoveryJournal::in_memory());

    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp1),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        0,
    )
    .unwrap();

    // Simulate the documented lateRestore bug: terminal snaps itself to 807 px narrow!
    ctrl.backend_mut()
        .windows
        .get_mut(&fp1.hwnd)
        .unwrap()
        .bounds = Rect::new(1500, 18, 807, 1790);
    ctrl.handle_external_event(
        ExternalWindowEvent::LateAppResize {
            window: WindowId(1),
        },
        100,
    );

    // After NORMAL_SETTLE_DELAY_MS, controller applies ONE bounded correction -> 2729x1736!
    let actions = ctrl.poll_settle_checks(100 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        actions.as_slice(),
        [SettleAction::Corrected {
            window: WindowId(1),
            ..
        }]
    ));
    assert_eq!(
        ctrl.backend().windows[&fp1.hwnd].bounds,
        Rect::new(119, 32, 2729, 1736)
    );

    // Even if a misbehaving app stubbornly stays undersized, controller MUST NOT loop!
    ctrl.backend_mut()
        .windows
        .get_mut(&fp1.hwnd)
        .unwrap()
        .refuse_resize_override = Some(Rect::new(1500, 18, 807, 1790));
    ctrl.backend_mut()
        .windows
        .get_mut(&fp1.hwnd)
        .unwrap()
        .bounds = Rect::new(1500, 18, 807, 1790);
    let actions2 = ctrl.poll_settle_checks(100 + NORMAL_SETTLE_DELAY_MS * 2);
    assert!(matches!(
        actions2.as_slice(),
        [SettleAction::SkippedAlreadyCorrected {
            window: WindowId(1)
        }]
    ));

    // Cross-monitor DPI transfer error (4 px width, 2 px height): recovers after 105 ms!
    ctrl.backend_mut()
        .windows
        .get_mut(&fp1.hwnd)
        .unwrap()
        .refuse_resize_override = None;
    ctrl.execute_command(
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(1)),
            monitor: Some(0),
            workspace: 4,
        },
        1_000_000_000, // 1000 ms
    )
    .unwrap();
    // Simulate DPI mismatch of 4 px width on portrait monitor.
    ctrl.backend_mut()
        .windows
        .get_mut(&fp1.hwnd)
        .unwrap()
        .bounds = Rect::new(-1012, 20, 988, 1878);
    let transfer_actions = ctrl.poll_settle_checks(1_000 + TRANSFER_SETTLE_DELAY_MS);
    assert!(matches!(
        transfer_actions.as_slice(),
        [SettleAction::Corrected {
            window: WindowId(1),
            ..
        }]
    ));
    assert_eq!(
        ctrl.backend().windows[&fp1.hwnd].bounds,
        Rect::new(-1012, 20, 992, 1880)
    );
}

#[test]
fn handle_reuse_stale_events_lost_source_and_double_crash_recovery() {
    let journal_path = std::env::temp_dir()
        .join("MotionWM-test-recovery")
        .join(format!("journal-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&journal_path);

    let mut backend = MockBackend::default();
    let fp1 = HandleFingerprint {
        hwnd: 0x3001,
        pid: 700,
    };
    let fp2 = HandleFingerprint {
        hwnd: 0x3002,
        pid: 701,
    };
    backend.register(fp1, Rect::new(119, 32, 2729, 1736));
    backend.register(fp2, Rect::new(119, 32, 2729, 1736));

    let model = WorkspaceModel::new(specs(), 1).unwrap();
    let mut ctrl = Controller::new(
        model,
        backend,
        RecoveryJournal::with_file(journal_path.clone()),
    );

    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp1),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        0,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp2),
            monitor: Some(1),
            workspace: Some(4),
            floating: None,
        },
        1_000_000,
    )
    .unwrap();

    // Switch primary to empty ws2 -> both W1 and W2 get cloaked and recorded in persisted journal.
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: 2,
        },
        2_000_000,
    )
    .unwrap();
    assert!(ctrl.backend().windows[&fp1.hwnd].shell_cloaked);
    assert!(ctrl.backend().windows[&fp2.hwnd].shell_cloaked);
    assert_eq!(ctrl.recovery().hidden_count(), 2);

    // Simulate OS reusing fp2's HWND for an unrelated process PID 9999!
    ctrl.backend_mut().windows.get_mut(&fp2.hwnd).unwrap().pid = 9999;

    // Stale event is ignored safely.
    ctrl.handle_external_event(
        ExternalWindowEvent::StaleNotification {
            event_generation: 1,
            window: WindowId(1),
        },
        50,
    );

    // Simulate a separate recovery process reading the persisted journal after a crash!
    let external_journal = RecoveryJournal::with_file(journal_path.clone());
    assert_eq!(external_journal.hidden_count(), 2);
    let rep1 = external_journal.restore_all(ctrl.backend_mut());
    // W1 restored cleanly; reused fp2 skipped without writing to PID 9999!
    assert_eq!(rep1.restored, 1);
    assert_eq!(rep1.skipped_stale, 1);
    assert!(!ctrl.backend().windows[&fp1.hwnd].shell_cloaked);

    // Double recovery is idempotent and leaves zero errors.
    let rep2 = external_journal.restore_all(ctrl.backend_mut());
    assert_eq!(rep2.attempted, 0);
    assert_eq!(rep2.failed, 0);

    // Destroyed source mid-transition removes track cleanly.
    ctrl.handle_external_event(
        ExternalWindowEvent::Destroyed {
            window: WindowId(1),
        },
        100,
    );
    assert!(ctrl.model().window(WindowId(1)).is_none());

    let _ = std::fs::remove_file(&journal_path);
}

#[test]
fn reversing_between_ticks_starts_at_the_last_displayed_position() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    let mut frame = Vec::new();
    ctrl.timeline_mut()
        .evaluate_frame(1_080_000_000, &mut frame);
    let last = frame[0].pose;
    ctrl.execute_command(switch(4), 1_094_000_000).unwrap();
    ctrl.timeline_mut()
        .evaluate_frame(1_094_000_000, &mut frame);
    assert_eq!(frame[0].pose, last);
}

#[test]
fn returning_to_an_unchanged_tile_does_not_resize_it_again() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    ctrl.execute_command(switch(4), 2_000_000_000).unwrap();
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, 1);
    ctrl.execute_command(switch(2), 3_000_000_000).unwrap();
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds.width = 807;
    ctrl.execute_command(switch(4), 4_000_000_000).unwrap();
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
}

#[test]
fn workspace_batch_records_every_hide_before_mutating_and_retires_after_reveals() {
    let path =
        std::env::temp_dir().join(format!("motionwm-workspaces-{}.json", std::process::id()));
    let journal = RecoveryJournal::with_file(path.clone());
    let mut ctrl = Controller::new(
        WorkspaceModel::new(specs(), 1).unwrap(),
        MockBackend::default(),
        journal.clone(),
    );
    for id in 1..=3 {
        open(&mut ctrl, id, 1, 0);
    }
    ctrl.execute_command(switch(3), 500_000_000).unwrap();
    for id in 4..=6 {
        open(&mut ctrl, id, 1, 1_000_000_000);
    }
    ctrl.backend_mut().journal_path = Some(path.clone());
    ctrl.backend_mut().denied_handles = vec![5, 2];
    assert!(ctrl.execute_command(switch(4), 1_500_000_000).is_err());
    let calls = &ctrl.backend().visibility_log;
    assert_eq!(calls.len(), 6);
    assert!(calls[..3].iter().all(|&(_, hide, _)| !hide));
    assert!(calls[3..].iter().all(|&(_, hide, _)| hide));
    assert!(calls.iter().all(|&(_, _, count)| count == 6), "{calls:?}");
    let finger = |hwnd| HandleFingerprint {
        hwnd,
        pid: hwnd as u32,
    };
    let disk = RecoveryJournal::with_file(path.clone());
    for record in [&journal, &disk] {
        assert_eq!(record.hidden_count(), 3);
        for hwnd in [2, 4, 6] {
            assert!(record.contains(finger(hwnd)));
        }
    }
    // A failed reveal left #2 cloaked. A later failed hide cannot retire that obligation.
    assert!(ctrl.execute_command(switch(2), 2_000_000_000).is_err());
    assert!(journal.contains(finger(2)));
    ctrl.backend_mut().denied_handles.clear();
    ctrl.backend_mut().windows.get_mut(&6).unwrap().pid = 999;
    let watchdog = journal.restore_snapshot(ctrl.backend_mut());
    assert_eq!((watchdog.restored, watchdog.skipped_stale), (4, 1));
    assert_eq!(journal.hidden_count(), 5);
    let disk = RecoveryJournal::with_file(path.clone());
    assert_eq!(disk.hidden_count(), 5);
    assert!(disk.contains(finger(2)));
    assert!(ctrl.backend().windows[&6].shell_cloaked);
    let report = disk.restore_all(ctrl.backend_mut());
    assert_eq!((report.restored, report.skipped_stale), (4, 1));
    assert_eq!(RecoveryJournal::with_file(path.clone()).hidden_count(), 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
#[cfg(windows)]
fn denied_journal_replace_preserves_existing_obligations_and_aborts_every_hide() {
    use std::os::windows::fs::OpenOptionsExt;
    let path = std::env::temp_dir().join(format!("motionwm-denied-{}.json", std::process::id()));
    let journal = RecoveryJournal::with_file(path.clone());
    let mut ctrl = Controller::new(
        WorkspaceModel::new(specs(), 1).unwrap(),
        MockBackend::default(),
        journal.clone(),
    );
    for id in 1..=3 {
        open(&mut ctrl, id, 1, 0);
    }
    let previous = HandleFingerprint { hwnd: 2, pid: 2 };
    journal.record_hidden(previous).unwrap();
    // Keep the old file readable but deny replacement, as a temporarily locked journal would.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    journal.record_hidden(previous).unwrap();
    ctrl.backend_mut().journal_path = Some(path.clone());
    assert!(ctrl.execute_command(switch(2), 500_000_000).is_err());
    assert!(ctrl.backend().visibility_log.is_empty());
    for record in [journal, RecoveryJournal::with_file(path.clone())] {
        assert_eq!(record.hidden_count(), 1);
        assert!(record.contains(previous));
    }
    drop(lock);
    std::fs::remove_file(path.with_extension("json.tmp")).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cannot_hide_if_recovery_record_cannot_be_written() {
    let invalid_path = std::env::current_exe().unwrap().join("journal.json");
    let mut ctrl = Controller::new(
        WorkspaceModel::new(specs(), 1).unwrap(),
        MockBackend::default(),
        RecoveryJournal::with_file(invalid_path),
    );
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 0);
    open(&mut ctrl, 3, 1, 0);
    let result = ctrl.execute_command(switch(2), 1_000_000_000);
    assert!(
        ctrl.backend().windows.values().all(|w| !w.shell_cloaked),
        "unrecorded window was hidden"
    );
    assert!(result.is_err());
    assert_eq!(ctrl.recovery().hidden_count(), 0);
}

#[test]
fn a_minimized_window_leaving_management_must_remain_reachable() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(2), 500_000_000).unwrap();
    ctrl.backend_mut().windows.get_mut(&1).unwrap().minimized = true;
    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(1)),
        },
        600_000_000,
    )
    .unwrap();
    assert!(
        !ctrl.backend().windows[&1].shell_cloaked,
        "minimized window remained cloaked"
    );
    assert_eq!(ctrl.recovery().hidden_count(), 0);
}

#[test]
fn a_third_workspace_does_not_drop_the_still_visible_first_tile() {
    use motionwm::config::{Easing, MotionSection};

    let mut ctrl = controller();
    // This visibility bound was measured against the legacy ease-out curve
    // over a 500 ms workspace switch; keep that curve explicit here.
    ctrl.set_motion(MotionSection {
        workspace_easing: Easing::EaseOut,
        workspace_switch_ms: 500,
        ..MotionSection::DEFAULT
    });
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(3), 1_000_000_000).unwrap();
    open(&mut ctrl, 2, 1, 2_000_000_000);
    ctrl.execute_command(switch(2), 3_000_000_000).unwrap();
    open(&mut ctrl, 3, 1, 4_000_000_000);
    ctrl.execute_command(switch(4), 5_000_000_000).unwrap();
    ctrl.execute_command(switch(3), 6_000_000_000).unwrap();
    let mut frame = Vec::new();
    ctrl.timeline_mut()
        .evaluate_frame(6_100_000_000, &mut frame);
    let visible: Vec<_> = frame.iter().map(|t| (t.window, t.pose)).collect();
    ctrl.execute_command(switch(2), 6_105_000_000).unwrap();
    ctrl.timeline_mut()
        .evaluate_frame(6_105_000_000, &mut frame);
    for (id, pose) in visible {
        assert_eq!(
            frame.iter().find(|t| t.window == id).map(|t| t.pose),
            Some(pose)
        );
    }
    ctrl.timeline_mut()
        .evaluate_frame(6_155_000_000, &mut frame);
    let x = |id| {
        frame
            .iter()
            .find(|t| t.window == WindowId(id))
            .unwrap()
            .pose
            .rect
            .x
    };
    assert_eq!(x(1) - x(2), 2757);
    assert_eq!(x(2) - x(3), 2757);
    let first = frame.iter().find(|t| t.window == WindowId(1)).unwrap().pose;
    assert!(first.rect.left() < 2862);
    ctrl.execute_command(switch(3), 6_160_000_000).unwrap();
    ctrl.timeline_mut()
        .evaluate_frame(6_160_000_000, &mut frame);
    assert_eq!(
        frame
            .iter()
            .find(|t| t.window == WindowId(1))
            .map(|t| t.pose),
        Some(first)
    );
}

#[test]
fn watchdog_reveal_does_not_consume_a_hide_in_progress() {
    let mut backend = MockBackend::default();
    let journal = RecoveryJournal::in_memory();
    let fp = HandleFingerprint {
        hwnd: 1001,
        pid: 700,
    };
    backend.register(fp, Rect::new(0, 0, 640, 480));
    journal.record_hidden(fp).unwrap();
    journal.restore_snapshot(&mut backend);
    assert_eq!(journal.hidden_count(), 1);
    backend.set_cloaked(fp, true).unwrap();
    assert_eq!(journal.restore_all(&mut backend).restored, 1);
    assert!(!backend.windows[&fp.hwnd].shell_cloaked);
    assert_eq!(journal.hidden_count(), 0);
}

#[test]
fn selecting_a_hidden_app_activates_its_workspace_and_exact_tile() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 0, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    open(&mut ctrl, 3, 1, 1_000_000_000);
    ctrl.execute_command(switch(2), 1_500_000_000).unwrap();
    open(&mut ctrl, 4, 1, 2_100_000_000);
    // Windows has already revealed the selected app, but its sibling is still cloaked.
    ctrl.backend_mut()
        .windows
        .get_mut(&2)
        .unwrap()
        .shell_cloaked = false;
    ctrl.backend_mut().foreground = Some(2);
    let mut preview = false;
    ctrl.execute_with_preview(
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        3_000_000_000,
        |_, tracks| {
            preview = true;
            assert_eq!(
                tracks.len(),
                3,
                "slide needs both incoming tiles and the departing tile"
            );
            assert!(tracks.iter().all(|t| t.start.rect.x - t.end.rect.x == 2757));
        },
    )
    .unwrap();
    assert!(preview);
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(2)));
    assert_eq!(ctrl.model().active_workspace(1), Some(4));
    assert_eq!(ctrl.model().active_workspace(0), Some(4));
    assert!(ctrl.backend().windows[&4].shell_cloaked);
    for hwnd in [1, 2, 3] {
        assert!(!ctrl.backend().windows[&hwnd].shell_cloaked);
    }
    assert_eq!(ctrl.recovery().hidden_count(), 1);
}

#[test]
fn minimized_tile_returns_to_its_original_workspace_without_being_cloaked() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    ctrl.execute_command(
        ManagerCommand::MinimizeWindow {
            window: WindowId(1),
        },
        1_000_000_000,
    )
    .unwrap();
    assert!(!ctrl.backend().windows[&1].shell_cloaked);
    assert_eq!(ctrl.recovery().hidden_count(), 0);
    ctrl.execute_command(switch(2), 1_500_000_000).unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    let t = ctrl
        .execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(1),
            },
            2_000_000_000,
        )
        .unwrap();
    assert_eq!(t.after.len(), 2);
    assert_eq!(ctrl.model().active_workspace(1), Some(4));
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(1)));
    assert_eq!(ctrl.recovery().hidden_count(), 0);
}

#[test]
fn configured_event_durations_share_their_deadlines_with_the_watchdog() {
    use motionwm::config::MotionConfig;
    use motionwm::lab::{LabLifecycleState, WATCHDOG_OVERDUE_GRACE_MS};
    use motionwm::layout::{Direction, ResizeAxis};
    use motionwm::timeline::FrameStatus;

    fn check(ctrl: &mut Controller<MockBackend>, start_ms: u64, duration_ms: u64) {
        let end_ms = start_ms + duration_ms;
        let LabLifecycleState::Active {
            scheduled_end_ms,
            watchdog_deadline_ms,
            ..
        } = ctrl.lifecycle().state()
        else {
            panic!("expected active preview at {start_ms} ms");
        };
        assert_eq!(scheduled_end_ms, end_ms);
        assert_eq!(watchdog_deadline_ms, end_ms + WATCHDOG_OVERDUE_GRACE_MS);
        let mut frame = Vec::new();
        let tl = ctrl.timeline_mut();
        assert!(matches!(
            tl.evaluate_frame(end_ms * 1_000_000 - 1, &mut frame),
            FrameStatus::Active { .. }
        ));
        assert!(matches!(
            tl.evaluate_frame(end_ms * 1_000_000, &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert!(!frame.is_empty());
    }

    let config = MotionConfig::from_toml_str(
        r#"
        [motion]
        workspace_switch_ms = 641
        move_and_follow_ms = 242
        monitor_transfer_ms = 343
        open_ms = 444
        small_adjustment_ms = 145
        reflow_or_swap_ms = 546
    "#,
    )
    .unwrap();
    let mut ctrl = controller();
    ctrl.set_motion(config.motion);
    open(&mut ctrl, 1, 1, 0);
    check(&mut ctrl, 0, 444);
    open(&mut ctrl, 2, 1, 1_000_000_000);
    ctrl.execute_command(
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 5,
        },
        2_000_000_000,
    )
    .unwrap();
    check(&mut ctrl, 2000, 145);
    ctrl.execute_command(
        ManagerCommand::SwapDirection {
            direction: Direction::Left,
        },
        3_000_000_000,
    )
    .unwrap();
    check(&mut ctrl, 3000, 546);
    ctrl.execute_command(
        ManagerCommand::MoveAndFollow {
            window: None,
            monitor: None,
            workspace: 3,
        },
        4_000_000_000,
    )
    .unwrap();
    check(&mut ctrl, 4000, 242);
    ctrl.execute_command(switch(4), 5_000_000_000).unwrap();
    check(&mut ctrl, 5000, 641);
    ctrl.execute_command(
        ManagerCommand::MoveAndFollow {
            window: None,
            monitor: Some(0),
            workspace: 4,
        },
        6_000_000_000,
    )
    .unwrap();
    check(&mut ctrl, 6000, 343);
    ctrl.execute_command(
        ManagerCommand::SwapDirection {
            direction: Direction::Right,
        },
        7_000_000_000,
    )
    .unwrap();
    check(&mut ctrl, 7000, 343);
}

#[test]
fn instant_commands_and_disabled_reloads_release_active_previews_and_keep_placement() {
    use motionwm::config::MotionSection;
    use motionwm::lab::WATCHDOG_OVERDUE_GRACE_MS;
    let mut ctrl = controller();
    let motion = MotionSection {
        workspace_switch_ms: 0,
        open_ms: 1000,
        ..MotionSection::default()
    };
    ctrl.set_motion(motion);
    open(&mut ctrl, 1, 1, 0);
    assert!(ctrl.timeline().is_active());
    ctrl.execute_with_preview(switch(2), 50_000_000, |_, _| {
        panic!("instant switch prepared previews")
    })
    .unwrap();
    assert!(!ctrl.timeline().is_active() && !ctrl.lifecycle().is_visible());
    assert!(ctrl.backend().windows[&1].shell_cloaked);
    open(&mut ctrl, 2, 1, 100_000_000);
    ctrl.set_motion(motion);
    assert!(
        ctrl.timeline().is_active(),
        "unrelated reload restarted motion"
    );
    ctrl.set_motion(MotionSection {
        enabled: false,
        ..motion
    });
    assert!(!ctrl.timeline().is_active() && !ctrl.lifecycle().is_visible());
    open(&mut ctrl, 3, 1, 150_000_000);
    assert!(!ctrl.timeline().is_active() && !ctrl.lifecycle().is_visible());
    assert_eq!(ctrl.backend().windows[&2].bounds.width, 1354);
    ctrl.poll_watchdogs(2000, |_| panic!("inactive watchdog fired"));
    ctrl.set_motion(MotionSection {
        workspace_switch_ms: 1200,
        ..motion
    });
    ctrl.execute_command(switch(4), 3_000_000_000).unwrap();
    let deadline = 4200 + WATCHDOG_OVERDUE_GRACE_MS;
    ctrl.poll_watchdogs(deadline - 1, |_| panic!("early watchdog"));
    let mut expired = Vec::new();
    ctrl.poll_watchdogs(deadline, |area| expired.push(area));
    assert_eq!(expired, [Some(specs()[1].work_rect)]);
    assert!(!ctrl.timeline().is_active() && !ctrl.lifecycle().is_visible());
}

#[test]
fn swaps_move_each_app_once_with_focus_above_and_reverse_in_place() {
    use motionwm::layout::Direction;
    use motionwm::model::LayoutMode;
    for (mode, direction, reverse) in [
        (LayoutMode::EqualColumns, Direction::Left, Direction::Right),
        (LayoutMode::Rows, Direction::Up, Direction::Down),
    ] {
        let mut ctrl = controller();
        ctrl.model_mut()
            .set_workspace_layout_mode(1, 4, mode)
            .unwrap();
        open(&mut ctrl, 1, 1, 0);
        open(&mut ctrl, 2, 1, 500_000_000);
        let first = ctrl.backend().windows[&1].bounds;
        let second = ctrl.backend().windows[&2].bounds;
        let at = 1_000_000_000;
        ctrl.execute_command(ManagerCommand::MoveDirection { direction }, at)
            .unwrap();
        let mut frames = Vec::new();
        let mut poses = |ctrl: &mut Controller<MockBackend>, t| {
            ctrl.timeline_mut().evaluate_frame(t, &mut frames);
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0].window, WindowId(1));
            assert_eq!(frames[1].window, WindowId(2));
            [frames[0].pose.rect, frames[1].pose.rect]
        };
        assert_eq!(poses(&mut ctrl, at), [first, second]);
        let interrupted = at + 60_000_000;
        let current = poses(&mut ctrl, interrupted);
        assert!(current[0].overlaps(current[1]));
        let coordinate = |r: Rect| if mode == LayoutMode::Rows { r.y } else { r.x };
        for r in current {
            assert!(coordinate(first) < coordinate(r) && coordinate(r) < coordinate(second));
        }
        ctrl.execute_command(
            ManagerCommand::MoveDirection { direction: reverse },
            interrupted,
        )
        .unwrap();
        assert_eq!(poses(&mut ctrl, interrupted), current);
        let returning = poses(&mut ctrl, interrupted + 40_000_000);
        assert!(coordinate(returning[0]) < coordinate(current[0]));
        assert!(coordinate(returning[1]) > coordinate(current[1]));
        assert_eq!(poses(&mut ctrl, interrupted + 500_000_000), [first, second]);
    }
}

fn move_out_of_split() -> Controller<MockBackend> {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    open(&mut ctrl, 1, 1, 100_000_000);
    open(&mut ctrl, 2, 1, 200_000_000);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);
    assert_eq!(ctrl.backend().windows[&2].bounds.width, 1354);

    ctrl.execute_command(
        ManagerCommand::MoveAndFollow {
            window: Some(WindowId(2)),
            monitor: None,
            workspace: 4,
        },
        1_000_000_000,
    )
    .unwrap();
    assert!(ctrl.backend().windows[&1].shell_cloaked);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);
    ctrl
}

fn follow(window: u32, workspace: u8) -> ManagerCommand {
    ManagerCommand::MoveAndFollow {
        window: Some(WindowId(window)),
        monitor: None,
        workspace,
    }
}

#[test]
fn a_window_left_behind_paints_its_new_size_on_top_while_it_is_hidden() {
    let mut ctrl = move_out_of_split();
    assert!(ctrl.has_hidden_work());
    // The motion on screen comes first.
    assert!(ctrl.poll_hidden_tiles(1140).resized.is_empty());
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);

    assert_eq!(ctrl.poll_hidden_tiles(1260).resized, [WindowId(1)]);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
    ctrl.poll_hidden_tiles(2000);
    assert!(ctrl.has_hidden_work(), "it still has time to paint");
    let done = ctrl.poll_hidden_tiles(2200);
    assert!(done.unpainted.is_empty());
    assert!(!ctrl.has_hidden_work());

    let log = &ctrl.backend().event_log;
    let from = log.iter().position(|e| e == "cloak:1:true").unwrap();
    assert_eq!(
        log[from..],
        ["cloak:1:true", "raise:1", "bounds:1", "lower:1:2"]
    );

    // Coming back finds nothing left to do.
    let calls = ctrl.backend().windows[&1].set_bounds_calls;
    ctrl.execute_command(switch(2), 9_000_000_000).unwrap();
    let survivor = &ctrl.backend().windows[&1];
    assert!(!survivor.shell_cloaked);
    assert_eq!(survivor.set_bounds_calls, calls);
}

/// All windows have another size after a bar has closed, for example. That looks like the end
/// of a pause.
#[test]
fn hidden_windows_get_their_size_once_the_others_have_theirs() {
    let mut ctrl = two_workspaces();
    let place = ctrl.backend().windows[&3].bounds;
    ctrl.execute_command(ManagerCommand::TogglePause, 10_000_000_000)
        .unwrap();
    let old = Rect::new(place.x, place.y + 60, place.width, place.height - 60);
    ctrl.backend_mut().windows.get_mut(&3).unwrap().bounds = old;
    ctrl.backend_mut().windows.get_mut(&2).unwrap().bounds.y += 60;
    ctrl.execute_command(ManagerCommand::TogglePause, 11_000_000_000)
        .unwrap();
    // The motion on screen comes first.
    let end_ms = 11_000 + motionwm::config::MotionSection::DEFAULT.reflow_or_swap_ms;
    assert!(ctrl.poll_hidden_tiles(end_ms).resized.is_empty());
    assert_eq!(ctrl.backend().windows[&3].bounds, old);
    let resized = ctrl.poll_hidden_tiles(end_ms + 60).resized;
    assert_eq!(resized, [WindowId(3)]);
    assert_eq!(ctrl.backend().windows[&3].bounds, place);
    assert!(ctrl.backend().windows[&3].shell_cloaked);
}

#[test]
fn a_hidden_resize_that_windows_declined_is_tried_again() {
    let mut ctrl = move_out_of_split();
    ctrl.backend_mut().reject_bounds = true;
    assert!(ctrl.poll_hidden_tiles(1260).resized.is_empty());
    ctrl.poll_hidden_tiles(3000);
    ctrl.backend_mut().reject_bounds = false;
    ctrl.poll_settle_checks(3000);
    ctrl.execute_command(switch(3), 4_000_000_000).unwrap();
    assert_eq!(ctrl.poll_hidden_tiles(5000).resized, [WindowId(1)]);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
}

#[test]
fn a_late_resize_does_not_reach_a_window_that_is_hidden_again() {
    let mut ctrl = move_out_of_split();
    ctrl.poll_hidden_tiles(1260);
    ctrl.poll_hidden_tiles(3000);
    ctrl.execute_command(follow(2, 2), 4_000_000_000).unwrap();
    // The app has not answered to its new half yet, so it still looks right.
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds.width = 2729;
    ctrl.execute_command(follow(2, 4), 4_050_000_000).unwrap();
    let calls = ctrl.backend().windows[&1].set_bounds_calls;
    ctrl.poll_hidden_tiles(5000);
    let survivor = &ctrl.backend().windows[&1];
    assert!(survivor.shell_cloaked);
    assert_eq!(survivor.set_bounds_calls, calls + 1, "the last word counts");
}

#[test]
fn a_quick_move_back_finds_the_old_split_untouched() {
    let mut ctrl = move_out_of_split();
    let calls = ctrl.backend().windows[&1].set_bounds_calls;
    ctrl.poll_hidden_tiles(1120);
    ctrl.execute_command(follow(2, 2), 1_120_000_000).unwrap();
    assert!(!ctrl.has_hidden_work());
    ctrl.poll_hidden_tiles(3000);
    ctrl.poll_settle_checks(3000);
    let survivor = &ctrl.backend().windows[&1];
    assert!(!survivor.shell_cloaked);
    assert_eq!(survivor.bounds.width, 1354);
    assert_eq!(survivor.set_bounds_calls, calls);
}

#[test]
fn a_window_that_comes_back_while_it_paints_is_in_its_place_before_it_shows() {
    let mut ctrl = move_out_of_split();
    ctrl.poll_hidden_tiles(1260);
    // The resize may still be on its way, so the old size must be asked for again.
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds.width = 1354;
    let calls = ctrl.backend().windows[&1].set_bounds_calls;
    ctrl.execute_command(follow(2, 2), 1_300_000_000).unwrap();
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, calls + 1);
    ctrl.poll_hidden_tiles(5000);
    let log = &ctrl.backend().event_log;
    let when = |what: &str| log.iter().rposition(|e| e.starts_with(what)).unwrap();
    assert!(when("lower:1") < when("cloak:1:false"), "{log:?}");

    // Explorer can show a window before the manager hears of it.
    let mut ctrl = move_out_of_split();
    ctrl.backend_mut()
        .windows
        .get_mut(&1)
        .unwrap()
        .shell_cloaked = false;
    assert!(ctrl.poll_hidden_tiles(1260).resized.is_empty());
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 1354);
}

#[test]
fn the_window_order_is_back_before_alt_tab_opens() {
    let mut ctrl = move_out_of_split();
    ctrl.poll_hidden_tiles(1260);
    ctrl.backend_mut().alt = true;
    assert_eq!(ctrl.poll_hidden_tiles(1300).unpainted, [WindowId(1)]);
    assert_eq!(ctrl.backend().event_log.last().unwrap(), "lower:1:2");
}

#[test]
fn a_window_goes_on_painting_for_its_preview_in_alt_tab() {
    let mut ctrl = move_out_of_split();
    ctrl.poll_hidden_tiles(1260);
    assert_eq!(ctrl.backend().woken, (0, false), "on top it paints anyway");
    ctrl.backend_mut().alt = true;
    ctrl.poll_hidden_tiles(1300);
    assert_eq!(ctrl.backend().woken, (1, true));

    // The switcher comes to the front and goes away again. The order stays as it is.
    ctrl.backend_mut().switcher = true;
    ctrl.backend_mut().foreground = Some(99);
    ctrl.poll_hidden_tiles(1400);
    ctrl.backend_mut().alt = false;
    ctrl.backend_mut().switcher = false;
    ctrl.backend_mut().foreground = Some(77);
    ctrl.poll_hidden_tiles(1500);
    assert_eq!(ctrl.backend().event_log.last().unwrap(), "lower:1:2");
    assert_eq!(ctrl.backend().woken, (1, true), "it may not be done yet");
    ctrl.poll_hidden_tiles(2200);
    assert_eq!(ctrl.backend().woken, (1, false));
    assert!(!ctrl.has_hidden_work());
    assert_eq!(ctrl.backend().event_log.last().unwrap(), "lower:1:2");
}

#[test]
fn alt_tab_right_after_a_move_shows_the_new_size() {
    let mut ctrl = move_out_of_split();
    ctrl.backend_mut().alt = true;
    ctrl.poll_hidden_tiles(1080);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
    let log = &ctrl.backend().event_log;
    assert_eq!(log[log.len() - 2..], ["lower:1:2", "bounds:1"]);
    assert_eq!(ctrl.backend().woken, (1, true));

    // The app comes back in the middle of it.
    ctrl.execute_command(follow(2, 2), 1_200_000_000).unwrap();
    ctrl.poll_hidden_tiles(1220);
    assert!(!ctrl.has_hidden_work());
    assert_eq!(ctrl.backend().woken, (1, false));
}

#[test]
fn every_preview_is_up_to_date_while_the_switcher_is_open() {
    let mut ctrl = controller();
    ctrl.poll_hidden_tiles(100);
    ctrl.backend_mut().switcher = true;
    ctrl.poll_hidden_tiles(200);
    ctrl.poll_hidden_tiles(5000);
    assert_eq!(ctrl.backend().woken, (1, true));
    ctrl.backend_mut().switcher = false;
    ctrl.poll_hidden_tiles(5100);
    assert_eq!(ctrl.backend().woken, (1, false));

    // Chromium must not go on painting covered windows after the manager has stopped.
    ctrl.backend_mut().switcher = true;
    ctrl.poll_hidden_tiles(5200);
    ctrl.emergency_stop_and_restore();
    assert_eq!(ctrl.backend().woken, (2, false));
}

#[test]
fn a_hidden_window_that_refuses_its_size_is_asked_once() {
    let mut ctrl = move_out_of_split();
    let old = ctrl.backend().windows[&1].bounds;
    ctrl.backend_mut()
        .windows
        .get_mut(&1)
        .unwrap()
        .refuse_resize_override = Some(old);
    ctrl.poll_hidden_tiles(1260);
    ctrl.poll_hidden_tiles(3000);
    ctrl.poll_settle_checks(3000);
    let calls = ctrl.backend().windows[&1].set_bounds_calls;
    ctrl.execute_command(switch(3), 4_000_000_000).unwrap();
    assert!(!ctrl.has_hidden_work());
    ctrl.poll_hidden_tiles(9000);
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, calls);
}

/// Workspace 4 is on screen. Window 2 was just sent from it to window 1 on workspace 2.
fn sent_away() -> Controller<MockBackend> {
    let mut ctrl = controller();
    ctrl.execute_command(switch(2), 0).unwrap();
    open(&mut ctrl, 1, 1, 100_000_000);
    ctrl.execute_command(switch(4), 1_000_000_000).unwrap();
    open(&mut ctrl, 2, 1, 2_000_000_000);
    open(&mut ctrl, 3, 1, 2_500_000_000);
    ctrl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(2),
        },
        2_600_000_000,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::SendToWorkspace {
            monitor: Some(1),
            workspace: 2,
        },
        3_000_000_000,
    )
    .unwrap();
    assert!(ctrl.backend().windows[&2].shell_cloaked);
    ctrl
}

#[test]
fn an_app_sent_away_gets_its_place_while_hidden() {
    let mut ctrl = sent_away();
    ctrl.poll_hidden_tiles(4000);
    for id in [1, 2] {
        assert_eq!(ctrl.backend().windows[&id].bounds.width, 1354);
    }
}

#[test]
fn a_hidden_window_gets_the_place_it_has_when_its_turn_comes() {
    let mut ctrl = sent_away();
    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        3_050_000_000,
    )
    .unwrap();
    ctrl.poll_hidden_tiles(4000);
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 2729);
}

#[test]
fn a_hidden_window_that_gets_covered_starts_over() {
    let mut ctrl = move_out_of_split();
    ctrl.poll_hidden_tiles(1260);
    // The user clicks another app before this one has painted.
    ctrl.backend_mut().foreground = Some(77);
    assert_eq!(ctrl.poll_hidden_tiles(1400).resized, [WindowId(1)]);
    assert_eq!(ctrl.backend().event_log.last().unwrap(), "raise:1");
    assert!(ctrl.poll_hidden_tiles(2200).resized.is_empty());
    assert!(ctrl.has_hidden_work());
    ctrl.poll_hidden_tiles(2300);
    // It goes back to where it was before the first time.
    assert_eq!(ctrl.backend().event_log.last().unwrap(), "lower:1:2");
}

#[test]
fn a_window_hidden_before_its_last_resize_arrived_is_checked_later() {
    let mut ctrl = two_workspaces();
    let full = ctrl.backend().windows[&3].bounds;
    ctrl.execute_command(follow(2, 4), 10_000_000_000).unwrap();
    let half = ctrl.backend().windows[&3].bounds;
    // The busy app still reports its old size when it is hidden again.
    let set = |ctrl: &mut Controller<MockBackend>, rect| {
        ctrl.backend_mut().windows.get_mut(&3).unwrap().bounds = rect;
    };
    set(&mut ctrl, full);
    ctrl.execute_command(follow(2, 2), 10_100_000_000).unwrap();
    assert!(ctrl.has_hidden_work());
    set(&mut ctrl, half);
    ctrl.poll_hidden_tiles(11_000);
    assert_eq!(ctrl.backend().windows[&3].bounds, full);
}

#[test]
fn recovery_puts_the_window_order_back() {
    let mut ctrl = move_out_of_split();
    ctrl.recover_windows();
    let log = &ctrl.backend().event_log;
    let when = |what: &str| log.iter().rposition(|e| e.starts_with(what)).unwrap();
    assert!(when("lower:1") < when("cloak:1:false"), "{log:?}");
    assert!(!ctrl.has_hidden_work());
}

fn hybrid_controller() -> Controller<MockBackend> {
    let mut ctrl = controller();
    ctrl.set_motion(motionwm::config::MotionSection {
        compositor_slides: true,
        ..motionwm::config::MotionSection::DEFAULT
    });
    ctrl
}

/// The tracks of `command` as window, start and end.
fn tracks_of(
    ctrl: &mut Controller<MockBackend>,
    command: ManagerCommand,
    now_ms: u64,
) -> Vec<(u32, Rect, Rect)> {
    let mut seen = Vec::new();
    ctrl.execute_with_preview(command, now_ms * 1_000_000, |timeline, tracks| {
        // A window that is already moving starts from where it is.
        let mut frame = Vec::new();
        timeline.evaluate_frame(now_ms * 1_000_000, &mut frame);
        seen = tracks
            .iter()
            .map(|t| {
                let pose = frame.iter().find(|f| f.window == t.window).unwrap().pose;
                assert_eq!((pose.alpha, t.end.alpha), (255, 255));
                (t.window.0, pose.rect, t.end.rect)
            })
            .collect();
    })
    .unwrap();
    seen
}

/// Workspace 2 holds 1 and 2 side by side, workspace 4 holds 3 alone.
fn two_workspaces() -> Controller<MockBackend> {
    let mut ctrl = hybrid_controller();
    ctrl.execute_command(switch(4), 0).unwrap();
    open(&mut ctrl, 3, 1, 1_000_000_000);
    ctrl.execute_command(switch(2), 2_000_000_000).unwrap();
    open(&mut ctrl, 1, 1, 3_000_000_000);
    open(&mut ctrl, 2, 1, 4_000_000_000);
    ctrl
}

#[test]
fn both_workspaces_slide_while_the_app_goes_straight_to_its_place() {
    let mut ctrl = two_workspaces();
    let at = |ctrl: &Controller<MockBackend>, id| ctrl.backend().windows[&id].bounds;
    let (left, moving, resident) = (at(&ctrl, 1), at(&ctrl, 2), at(&ctrl, 3));
    let width = specs()[1].work_rect.width;
    let shifted = |r: Rect, dx| Rect::new(r.x + dx, r.y, r.width, r.height);

    let tracks = tracks_of(&mut ctrl, follow(2, 4), 10_000);
    let (makes_room, placed) = (at(&ctrl, 3), at(&ctrl, 2));
    assert!(makes_room.width < resident.width);
    assert_eq!(
        tracks,
        [
            (1, left, shifted(left, -width)),
            // It arrives at the size the user left it with and makes room on the way.
            (3, shifted(resident, width), makes_room),
            (2, moving, placed),
        ]
    );

    // And back the other way.
    ctrl.poll_hidden_tiles(11_000);
    ctrl.poll_hidden_tiles(12_000);
    let tracks = tracks_of(&mut ctrl, follow(2, 2), 20_000);
    assert_eq!(tracks[0], (3, makes_room, shifted(makes_room, width)));
    assert_eq!(tracks[1].0, 1);
    assert_eq!(tracks[1].1.x, left.x - width);
    assert_eq!(tracks[1].1.width, resident.width, "it had taken the space");
    assert_eq!(tracks[1].2, left);
}

#[test]
fn a_second_move_takes_over_every_window_that_is_still_on_screen() {
    let mut ctrl = two_workspaces();
    tracks_of(&mut ctrl, follow(2, 4), 10_000);
    let mut frame = Vec::new();
    ctrl.timeline_mut()
        .evaluate_frame(10_020_000_000, &mut frame);
    let on_screen = |id| {
        let seen = frame.iter().find(|f| f.window == WindowId(id)).unwrap();
        seen.pose.rect
    };
    let was = [1, 2, 3].map(on_screen);

    let area = specs()[1].work_rect;
    for command in [follow(2, 1), switch(2), switch(1)] {
        let mut ctrl = two_workspaces();
        tracks_of(&mut ctrl, follow(2, 4), 10_000);
        ctrl.timeline_mut()
            .evaluate_frame(10_020_000_000, &mut Vec::new());
        let tracks = tracks_of(&mut ctrl, command, 10_020);
        for (id, rect) in [1, 2, 3].into_iter().zip(was) {
            let track = tracks.iter().find(|t| t.0 == id);
            let &(_, start, end) = track.expect("every window keeps moving");
            assert_eq!(start, rect, "{command:?}: window {id} jumped");
            let stays = ctrl
                .model()
                .window(WindowId(id))
                .is_some_and(|w| ctrl.model().active_workspace(1) == Some(w.workspace));
            assert_eq!(end.overlaps(area), stays, "{command:?}: window {id}");
        }
    }
}

/// Workspace 2 is on screen, and everything on it has come to rest.
fn resting_workspaces() -> Controller<MockBackend> {
    let mut ctrl = two_workspaces();
    ctrl.show_late_windows(9_000_000_000);
    ctrl.cancel_previews();
    ctrl.backend_mut().event_log.clear();
    assert_eq!(hidden(&ctrl), [3]);
    ctrl
}

fn hidden(ctrl: &Controller<MockBackend>) -> Vec<isize> {
    let windows = ctrl.backend().windows.iter();
    let mut hidden: Vec<_> = windows
        .filter(|(_, w)| w.shell_cloaked)
        .map(|(&hwnd, _)| hwnd)
        .collect();
    hidden.sort_unstable();
    hidden
}

fn was_shown(ctrl: &Controller<MockBackend>, id: isize) -> bool {
    let reveal = format!("cloak:{id}:false");
    ctrl.backend().event_log.contains(&reveal)
}

#[test]
fn a_workspace_slides_in_without_its_windows_until_it_is_nearly_there() {
    let mut ctrl = resting_workspaces();
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    // The overlay shows it, and it has the keyboard already.
    assert_eq!(hidden(&ctrl), [1, 2, 3]);
    assert_eq!(ctrl.backend().foreground, Some(3));
    let hidden_count = ctrl.recovery().hidden_count();
    assert_eq!(hidden_count, 3, "a crash now must not lose it");

    let end = 10_000 + TransitionKind::WorkspaceSwitch.duration_ms();
    ctrl.show_late_windows((end - 41) * 1_000_000);
    assert_eq!(hidden(&ctrl), [1, 2, 3]);
    ctrl.show_late_windows((end - 40) * 1_000_000);
    assert_eq!(hidden(&ctrl), [1, 2]);
    assert_eq!(ctrl.recovery().hidden_count(), 2);
    assert_eq!(ctrl.backend().foreground, Some(3));
}

#[test]
fn a_workspace_that_is_only_passed_by_never_shows_its_windows() {
    let mut ctrl = resting_workspaces();
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    ctrl.execute_command(switch(2), 10_060_000_000).unwrap();
    assert_eq!(ctrl.backend().foreground, Some(2));
    let end = 10_060 + TransitionKind::WorkspaceSwitch.duration_ms();
    ctrl.show_late_windows(end * 1_000_000);
    assert_eq!(hidden(&ctrl), [3]);
    assert!(!was_shown(&ctrl, 3), "{:?}", ctrl.backend().event_log);
    assert_eq!(ctrl.recovery().hidden_count(), 1);
}

#[test]
fn a_late_window_shows_up_before_anything_else_happens_to_it() {
    // Another app opens next to it.
    let mut ctrl = resting_workspaces();
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    let whole = ctrl.backend().windows[&3].bounds;
    open(&mut ctrl, 5, 1, 10_020_000_000);
    assert_eq!(hidden(&ctrl), [1, 2]);
    assert!(ctrl.backend().windows[&3].bounds.width < whole.width);

    // The overlay is gone.
    let mut ctrl = resting_workspaces();
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    ctrl.cancel_previews();
    ctrl.show_late_windows(10_001_000_000);
    assert_eq!(hidden(&ctrl), [1, 2]);

    // The app has closed it.
    let mut ctrl = resting_workspaces();
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    let close = ManagerCommand::CloseWindow {
        window: Some(WindowId(3)),
    };
    ctrl.backend_mut().windows.remove(&3);
    ctrl.execute_command(close, 10_020_000_000).unwrap();
    ctrl.show_late_windows(11_000_000_000);
    assert!(!was_shown(&ctrl, 3));
}

#[test]
fn a_window_shows_up_at_once_if_it_has_to_resize_or_cannot_have_the_keyboard_hidden() {
    let mut ctrl = resting_workspaces();
    ctrl.backend_mut().windows.get_mut(&3).unwrap().bounds.width -= 300;
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    assert_eq!(hidden(&ctrl), [1, 2], "its app has to paint");

    let mut ctrl = resting_workspaces();
    ctrl.backend_mut().refuses_hidden_focus = true;
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    assert_eq!(hidden(&ctrl), [1, 2]);
    assert_eq!(ctrl.backend().foreground, Some(3));
    assert_eq!(ctrl.recovery().hidden_count(), 2);
}

/// Windows raises the one that gets the keyboard, and one that is always on top would go
/// above the overlay.
#[test]
fn a_window_steps_down_before_it_gets_the_keyboard_during_a_motion() {
    let mut ctrl = resting_workspaces();
    ctrl.backend_mut().event_log.clear();
    ctrl.execute_command(switch(4), 10_000_000_000).unwrap();
    let log = &ctrl.backend().event_log;
    let at = |event: &str| log.iter().position(|e| e == event);
    assert!(
        at("step_down:3").unwrap() < at("focus:3").unwrap(),
        "{log:?}"
    );

    // Nothing moves here, so it can stay where it is.
    let mut ctrl = pair();
    ctrl.cancel_previews();
    ctrl.backend_mut().event_log.clear();
    let window = WindowId(1);
    ctrl.execute_command(ManagerCommand::FocusWindow { window }, 10_000_000_000)
        .unwrap();
    assert_eq!(ctrl.backend().event_log, ["focus:1"]);
}

#[test]
fn a_window_shows_up_at_once_if_the_overlay_has_no_tile_for_it() {
    for (left_out, still_hidden) in [(3, vec![1, 2]), (2, vec![1, 2, 3])] {
        let mut ctrl = resting_workspaces();
        ctrl.execute_with_preview(switch(4), 10_000_000_000, |timeline, _| {
            timeline.leave_out(WindowId(left_out));
        })
        .unwrap();
        assert_eq!(hidden(&ctrl), still_hidden, "without a tile for {left_out}");
    }
}

#[test]
fn a_window_that_a_layout_hides_stays_below_the_others_until_they_cover_it() {
    use motionwm::model::LayoutMode;
    let mut ctrl = hybrid_controller();
    for id in 1..=4 {
        open(&mut ctrl, id, 1, u64::from(id) * 1_000_000_000);
    }
    let mut tracks_of = |command, now_ns| {
        let mut seen = Vec::new();
        ctrl.execute_with_preview(command, now_ns, |_, tracks| seen = tracks.to_vec())
            .unwrap();
        (seen, hidden(&ctrl))
    };
    let scrolling = ManagerCommand::Layout(Some(LayoutMode::Scrolling));
    let (seen, gone) = tracks_of(scrolling, 6_000_000_000);
    assert_eq!((seen.len(), gone.len()), (4, 2));
    // They come first, which is below the others.
    let (leavers, others) = seen.split_at(2);
    for track in leavers {
        assert!(gone.contains(&(track.window.0 as isize)));
        assert_eq!(track.start, Pose::opaque(track.end.rect));
        assert_eq!(track.end.alpha, 0);
    }
    assert!(others.iter().all(|t| t.end.alpha == 255));

    // Windows moves a minimized window to the taskbar.
    tracks_of(ManagerCommand::Layout(None), 7_000_000_000);
    let minimize = ManagerCommand::MinimizeWindow {
        window: WindowId(1),
    };
    let (seen, _) = tracks_of(minimize, 8_000_000_000);
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen.iter().all(|t| t.window != WindowId(1)));
}

fn assert_resize_under_preview(
    ctrl: &mut Controller<MockBackend>,
    command: ManagerCommand,
    now_ns: u64,
    incoming: &[isize],
    width: i32,
) {
    ctrl.backend_mut().event_log.clear();
    // Every native bounds or cloak mutation increments this shared counter.
    let changes = ctrl.backend().changes.clone();
    let before = changes.get();
    let mut prepared = false;
    ctrl.execute_with_preview(command, now_ns, |_, tracks| {
        assert_eq!(changes.get(), before);
        for &id in incoming {
            assert!(tracks.iter().any(|t| t.window == WindowId(id as u32)));
        }
        prepared = true;
    })
    .unwrap();
    assert!(prepared);
    let events = &ctrl.backend().event_log;
    let first_reveal = events.iter().position(|e| e.ends_with(":false")).unwrap();
    for &id in incoming {
        let resize = format!("bounds:{id}");
        assert!(events[..first_reveal].contains(&resize), "{events:?}");
        assert_eq!(events.iter().filter(|e| **e == resize).count(), 1);
        assert!(events.contains(&format!("cloak:{id}:false")));
        assert_eq!(ctrl.backend().windows[&id].bounds.width, width);
        assert!(!ctrl.backend().windows[&id].shell_cloaked);
    }
}

#[test]
fn focusing_a_hidden_survivor_resizes_it_between_preview_and_reveal() {
    let mut ctrl = move_out_of_split();
    assert_resize_under_preview(
        &mut ctrl,
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        1_100_000_000,
        &[1],
        2729,
    );
}

#[test]
fn an_early_switch_resizes_the_survivor_between_preview_and_reveal() {
    let mut ctrl = move_out_of_split();
    assert_resize_under_preview(&mut ctrl, switch(2), 1_100_000_000, &[1], 2729);
}

#[test]
fn three_tiles_keep_painted_thirds_until_focus_or_switch_prepares_the_new_split() {
    for command in [
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        switch(1),
    ] {
        let mut ctrl = controller();
        ctrl.execute_command(switch(1), 0).unwrap();
        for id in 1..=3 {
            open(&mut ctrl, id, 1, u64::from(id) * 100_000_000);
        }
        let original = [1, 2].map(|id| ctrl.backend().windows[&id].clone());
        ctrl.execute_command(
            ManagerCommand::MoveAndFollow {
                window: Some(WindowId(3)),
                monitor: None,
                workspace: 2,
            },
            1_000_000_000,
        )
        .unwrap();
        for tick in [1000, 1500, 2000] {
            ctrl.poll_settle_checks(tick);
            for (id, old) in [1, 2].into_iter().zip(&original) {
                let survivor = &ctrl.backend().windows[&id];
                assert!(survivor.shell_cloaked);
                assert!((895..=896).contains(&old.bounds.width), "{old:?}");
                assert_eq!(survivor.bounds, old.bounds);
                assert_eq!(survivor.set_bounds_calls, old.set_bounds_calls);
            }
        }
        if matches!(command, ManagerCommand::FocusWindow { .. }) {
            // Explorer may reveal the selected app before the foreground event.
            ctrl.backend_mut()
                .windows
                .get_mut(&1)
                .unwrap()
                .shell_cloaked = false;
            ctrl.backend_mut().foreground = Some(1);
        }
        assert_resize_under_preview(&mut ctrl, command, 2_100_000_000, &[1, 2], 1354);
    }
}

#[test]
fn monitor_removal_reports_hidden_resizes_once() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 0, 0);
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        500_000_000,
    )
    .unwrap();
    ctrl.execute_command(switch(2), 700_000_000).unwrap();
    let calls = ctrl.backend().windows[&1].set_bounds_calls;
    ctrl.execute_command(ManagerCommand::RemoveMonitor { monitor: 0 }, 1_000_000_000)
        .unwrap();
    assert!(ctrl.backend().windows[&1].shell_cloaked);
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, calls + 1);
    assert_eq!(ctrl.take_hidden_resized_windows(), [WindowId(1)]);
    assert!(ctrl.take_hidden_resized_windows().is_empty());
}

#[test]
fn workspace_switch_reveals_and_focuses_incoming_before_cloaking_outgoing() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(switch(2), 500_000_000).unwrap();
    open(&mut ctrl, 2, 1, 1_000_000_000);
    ctrl.backend_mut().foreground = Some(2);
    ctrl.backend_mut().event_log.clear();

    ctrl.execute_command(switch(4), 1_500_000_000).unwrap();
    assert_eq!(ctrl.backend().foreground, Some(1));
    let log = &ctrl.backend().event_log;
    let reveal_idx = log
        .iter()
        .position(|e| e == "cloak:1:false")
        .expect("incoming uncloak");
    let focus_idx = log
        .iter()
        .position(|e| e == "focus:1")
        .expect("incoming focus");
    let cloak_idx = log
        .iter()
        .position(|e| e == "cloak:2:true")
        .expect("outgoing cloak");
    assert!(
        reveal_idx < focus_idx,
        "expected reveal before focus: {log:?}"
    );
    assert!(
        focus_idx < cloak_idx,
        "expected focus before cloak: {log:?}"
    );
}

#[test]
fn switching_to_empty_workspace_focuses_desktop_before_cloaking_outgoing() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 0, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    ctrl.backend_mut().foreground = Some(2);
    ctrl.backend_mut().event_log.clear();

    ctrl.execute_command(switch(2), 1_000_000_000).unwrap();
    assert_eq!(ctrl.backend().desktop_focus_calls, 1);
    assert_eq!(ctrl.backend().foreground, None);
    let log = &ctrl.backend().event_log;
    let desktop_idx = log
        .iter()
        .position(|e| e == "focus_desktop")
        .expect("desktop focus");
    let cloak_idx = log
        .iter()
        .position(|e| e == "cloak:2:true")
        .expect("outgoing cloak");
    assert!(
        desktop_idx < cloak_idx,
        "expected focus_desktop before cloak: {log:?}"
    );
}

#[test]
fn closing_or_minimizing_focused_window_focuses_surviving_sibling() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 500_000_000);
    ctrl.backend_mut().foreground = Some(2);

    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(2)),
        },
        1_000_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(1)));
    assert_eq!(ctrl.backend().foreground, Some(1));

    open(&mut ctrl, 3, 1, 1_500_000_000);
    ctrl.backend_mut().foreground = Some(3);
    ctrl.execute_command(
        ManagerCommand::MinimizeWindow {
            window: WindowId(3),
        },
        2_000_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(1)));
    assert_eq!(ctrl.backend().foreground, Some(1));

    // Closing an unfocused window on another monitor must not steal foreground.
    open(&mut ctrl, 4, 0, 2_500_000_000);
    ctrl.backend_mut().foreground = Some(4);
    ctrl.execute_command(
        ManagerCommand::CloseWindow {
            window: Some(WindowId(1)),
        },
        3_000_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.backend().foreground, Some(4));
}

#[test]
fn windows_scaled_dialog_uses_its_new_size_to_preserve_relative_position() {
    let mut ctrl = controller();
    ctrl.backend_mut().fixed_size = true;
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(ManagerCommand::ToggleFloating, 500_000_000)
        .unwrap();
    ctrl.execute_command(
        ManagerCommand::SwapDirection {
            direction: motionwm::layout::Direction::Left,
        },
        1_000_000_000,
    )
    .unwrap();
    assert!(!ctrl.has_active_previews());
    let w = ctrl.backend_mut().windows.get_mut(&1).unwrap();
    w.bounds.width = 600;
    w.bounds.height = 720;
    ctrl.poll_settle_checks(1040);
    let rect = ctrl.backend().windows[&1].bounds;
    assert_eq!(rect.width, 600);
    assert_eq!(rect.height, 720);
    assert!(
        rect.x.abs_diff(-816) <= 1 && rect.y.abs_diff(600) <= 2,
        "{rect:?}"
    );
    let mut placements = vec![];
    ctrl.model().collect_visible_placements(&mut placements);
    assert_eq!(placements[0].rect, rect);
}

#[test]
fn fixed_float_transfer_corrects_frame_padding_once_then_accepts_the_native_size() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    ctrl.execute_command(ManagerCommand::ToggleFloating, 500_000_000)
        .unwrap();
    ctrl.execute_command(
        ManagerCommand::SwapDirection {
            direction: motionwm::layout::Direction::Left,
        },
        1_000_000_000,
    )
    .unwrap();
    let target = ctrl.backend().windows[&1].bounds;
    assert!(target.x < 0);
    let actual = Rect::new(target.x - 3, target.y, target.width + 6, target.height + 3);
    let w = ctrl.backend_mut().windows.get_mut(&1).unwrap();
    w.bounds = actual;
    w.refuse_resize_override = Some(actual);
    let calls = w.set_bounds_calls;
    assert!(matches!(
        ctrl.poll_settle_checks(1040).as_slice(),
        [SettleAction::Corrected { .. }]
    ));
    assert!(matches!(
        ctrl.poll_settle_checks(1350).as_slice(),
        [SettleAction::FloatAdjusted { .. }]
    ));
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, calls + 1);
    let mut placements = vec![];
    ctrl.model().collect_visible_placements(&mut placements);
    assert_eq!(placements[0].rect, actual);
    assert!(ctrl.poll_settle_checks(2000).is_empty());
}

#[test]
fn delayed_transfer_refits_the_destination_before_testing_for_refusal() {
    use motionwm::layout::Direction;
    let mut ctrl = controller();
    open(&mut ctrl, 2, 0, 0);
    open(&mut ctrl, 1, 1, 0);
    ctrl.poll_settle_checks(500);
    let source = ctrl.backend().windows[&1].bounds;
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Left,
        },
        1_000_000_000,
    )
    .unwrap();
    let target = ctrl.backend().windows[&1].bounds;
    assert!(target.width < 650);
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = source;
    ctrl.poll_settle_checks(1040);
    ctrl.backend_mut().minimums.insert(1, (650, 200));
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds =
        Rect::new(target.x, target.y, 650, target.height);
    let actions = ctrl.poll_settle_checks(1080);
    assert!(actions.contains(&SettleAction::LayoutAdjusted {
        window: WindowId(1)
    }));
    assert_eq!(ctrl.backend().windows[&1].bounds.width, 650);
    assert_eq!(ctrl.backend().windows[&2].bounds.width, 327);
    assert!(
        ctrl.poll_settle_checks(1500)
            .iter()
            .all(|a| matches!(a, SettleAction::Matched { .. }))
    );
}

#[test]
fn transfer_still_on_source_monitor_does_not_spend_the_dpi_correction() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    let original = ctrl.backend().windows[&1].bounds;
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: motionwm::layout::Direction::Left,
        },
        1_000_000_000,
    )
    .unwrap();
    let target = ctrl.backend().windows[&1].bounds;
    assert_eq!(target, Rect::new(-1012, 20, 992, 1880));
    // The asynchronous placement is still queued on the other UI thread.
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = original;
    assert!(ctrl.poll_settle_checks(1040).is_empty());
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = Rect::new(-1014, 20, 996, 1882);
    assert!(matches!(
        ctrl.poll_settle_checks(1070).as_slice(),
        [SettleAction::Corrected { .. }]
    ));
    assert_eq!(ctrl.backend().windows[&1].bounds, target);
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = original;
    assert!(matches!(
        ctrl.poll_settle_checks(1400).as_slice(),
        [SettleAction::SkippedAlreadyCorrected { .. }]
    ));
}

#[test]
fn cross_monitor_transfer_corrects_dpi_drift_promptly_on_late_resize_and_recheck() {
    use motionwm::layout::Direction;
    let mut ctrl = controller();
    open(&mut ctrl, 1, 0, 0);

    // Move from portrait (monitor 0) to primary (monitor 1) at t = 1000 ms.
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Right,
        },
        1_000_000_000,
    )
    .unwrap();
    let target = Rect::new(119, 32, 2729, 1736);
    assert_eq!(ctrl.backend().windows[&1].bounds, target);

    // Simulate WM_DPICHANGED shrinking the window at t = 1015 ms and emitting LateAppResize.
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = Rect::new(119, 32, 1389, 1736);
    ctrl.handle_external_event(
        ExternalWindowEvent::LateAppResize {
            window: WindowId(1),
        },
        1_015,
    );
    // Correction triggers promptly at 1015 + 16 = 1031 ms (before TRANSFER_SETTLE_DELAY_MS = 40 ms).
    assert!(matches!(
        ctrl.poll_settle_checks(1_031).as_slice(),
        [SettleAction::Corrected {
            window: WindowId(1),
            ..
        }]
    ));
    assert_eq!(ctrl.backend().windows[&1].bounds, target);

    // Second transfer: initial 40 ms check matches before WM_DPICHANGED arrives,
    // so it re-arms once and still catches late drift at +75 ms.
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Left,
        },
        2_000_000_000,
    )
    .unwrap();
    let portrait = Rect::new(-1012, 20, 992, 1880);
    assert!(matches!(
        ctrl.poll_settle_checks(2_000 + TRANSFER_SETTLE_DELAY_MS)
            .as_slice(),
        [SettleAction::Matched {
            window: WindowId(1),
        }]
    ));
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = Rect::new(-1012, 20, 1400, 1880);
    assert!(matches!(
        ctrl.poll_settle_checks(2_000 + TRANSFER_SETTLE_DELAY_MS + 75)
            .as_slice(),
        [SettleAction::Corrected {
            window: WindowId(1),
            ..
        }]
    ));
    assert_eq!(ctrl.backend().windows[&1].bounds, portrait);
}

#[test]
fn native_fullscreen_preserves_tile_slot_skips_bounds_keeps_siblings_and_restores_on_exit() {
    use motionwm::layout::ResizeAxis;
    use motionwm::model::{LayoutMode, WindowMode};

    let mut ctrl = controller();
    let initial_ws = ctrl.model().active_workspace(1).unwrap();
    // Open two windows on primary monitor (monitor 1) in Dwindle layout and resize W1.
    ctrl.execute_command(
        ManagerCommand::SetLayoutMode {
            monitor: 1,
            workspace: initial_ws,
            mode: LayoutMode::Dwindle,
        },
        10,
    )
    .unwrap();
    open(&mut ctrl, 1, 1, 20);
    open(&mut ctrl, 2, 1, 30);
    ctrl.execute_command(
        ManagerCommand::FocusWindow {
            window: WindowId(1),
        },
        40,
    )
    .unwrap();
    ctrl.execute_command(
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 10,
        },
        50,
    )
    .unwrap();

    let w1_tile_before = ctrl.backend().windows[&1].bounds;
    let w2_tile_before = ctrl.backend().windows[&2].bounds;
    assert_ne!(w1_tile_before, w2_tile_before);

    // Chrome (W1) enters native fullscreen (e.g. YouTube fullscreen / F11).
    let monitor_rect = ctrl.model().monitor_spec(1).unwrap().monitor_rect;
    ctrl.backend_mut().windows.get_mut(&1).unwrap().bounds = monitor_rect;
    let w1_calls_before = ctrl.backend().windows[&1].set_bounds_calls;
    let w2_calls_before = ctrl.backend().windows[&2].set_bounds_calls;

    let t_enter = ctrl
        .execute_command(
            ManagerCommand::SetNativeFullscreen {
                window: WindowId(1),
                active: true,
            },
            100_000_000,
        )
        .unwrap();

    // Entering native fullscreen must not call set_bounds on W1, must not cloak W2, and must not animate.
    assert!(matches!(
        ctrl.model().window(WindowId(1)).unwrap().mode,
        WindowMode::NativeFullscreen { .. }
    ));
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, w1_calls_before);
    assert_eq!(ctrl.backend().windows[&2].set_bounds_calls, w2_calls_before);
    assert!(!ctrl.backend().windows[&2].shell_cloaked);
    assert!(t_enter.visibility_changes.is_empty());
    assert!(!ctrl.has_active_previews());

    // LateAppResize and poll_settle_checks must never shrink a NativeFullscreen window.
    ctrl.handle_external_event(
        ExternalWindowEvent::LateAppResize {
            window: WindowId(1),
        },
        150,
    );
    let actions = ctrl.poll_settle_checks(150 + NORMAL_SETTLE_DELAY_MS + 10);
    assert!(
        !actions.iter().any(|a| matches!(
            a,
            SettleAction::Corrected {
                window: WindowId(1),
                ..
            } | SettleAction::Matched {
                window: WindowId(1)
            } | SettleAction::SkippedMode {
                window: WindowId(1)
            }
        )),
        "native fullscreen window must not remain in settle_queue: {actions:?}"
    );
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, w1_calls_before);
    assert_eq!(ctrl.backend().windows[&1].bounds, monitor_rect);

    // Switching to workspace 2 cloaks W1 and W2 cleanly; switching back uncloaks without calling set_bounds on W1.
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: 2,
        },
        200_000_000,
    )
    .unwrap();
    assert!(ctrl.backend().windows[&1].shell_cloaked);
    assert!(ctrl.backend().windows[&2].shell_cloaked);

    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(1),
            workspace: initial_ws,
        },
        300_000_000,
    )
    .unwrap();
    assert!(!ctrl.backend().windows[&1].shell_cloaked);
    assert!(!ctrl.backend().windows[&2].shell_cloaked);
    assert_eq!(ctrl.backend().windows[&1].set_bounds_calls, w1_calls_before);
    assert_eq!(ctrl.backend().windows[&1].bounds, monitor_rect);

    // Exiting native fullscreen restores W1's exact resized Dwindle tile slot without disturbing W2.
    ctrl.execute_command(
        ManagerCommand::SetNativeFullscreen {
            window: WindowId(1),
            active: false,
        },
        400_000_000,
    )
    .unwrap();
    assert_eq!(
        ctrl.model().window(WindowId(1)).unwrap().mode,
        WindowMode::Tiling
    );
    assert_eq!(ctrl.backend().windows[&1].bounds, w1_tile_before);
    assert_eq!(ctrl.backend().windows[&2].bounds, w2_tile_before);
    assert_eq!(
        ctrl.backend().windows[&1].set_bounds_calls,
        w1_calls_before + 1
    );
    assert!(!ctrl.has_active_previews());
}

#[test]
fn a_background_route_preserves_unmanaged_foreground() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 1);
    let fp = HandleFingerprint { hwnd: 2, pid: 2 };
    ctrl.backend_mut().register(fp, Rect::new(0, 0, 400, 300));
    ctrl.backend_mut().foreground = Some(999);
    ctrl.execute_command(
        ManagerCommand::RouteWindow {
            window: WindowId(2),
            handle: fp,
            monitor: 1,
            workspace: 2,
        },
        2,
    )
    .unwrap();
    assert!(ctrl.recovery().contains(fp));
    assert_eq!(ctrl.backend().foreground, Some(999));
}

#[test]
fn send_and_route_journal_even_a_window_never_visible_in_the_model() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 1);
    let original = ctrl.model().active_workspace(1).unwrap();
    let other = if original == 2 { 3 } else { 2 };
    let fp = HandleFingerprint { hwnd: 2, pid: 2 };
    ctrl.backend_mut().register(fp, Rect::new(0, 0, 400, 300));
    ctrl.backend_mut().foreground = Some(2);
    ctrl.execute_command(
        ManagerCommand::RouteWindow {
            window: WindowId(2),
            handle: fp,
            monitor: 1,
            workspace: other,
        },
        2,
    )
    .unwrap();
    assert_eq!(ctrl.backend().foreground, Some(1));
    assert!(ctrl.recovery().contains(fp));
    assert_eq!(ctrl.model().active_workspace(1), Some(original));
    ctrl.execute_command(
        ManagerCommand::SendToWorkspace {
            monitor: None,
            workspace: other,
        },
        3,
    )
    .unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 2);
    assert_eq!(ctrl.backend().foreground, None);
    ctrl.execute_command(switch(other), 4).unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 0);
    assert_eq!(ctrl.backend().foreground, Some(1));
    ctrl.execute_command(ManagerCommand::RecentWorkspace, 5)
        .unwrap();
    assert_eq!(ctrl.model().active_workspace(1), Some(original));
    assert_eq!(ctrl.backend().foreground, None);
}

#[test]
fn cycling_stack_transfers_the_recovery_obligation() {
    use motionwm::layout::Direction;
    let mut ctrl = controller();
    for id in 1..=3 {
        open(&mut ctrl, id, 1, id as u64);
    }
    ctrl.execute_command(ManagerCommand::Stack(Direction::Left), 4)
        .unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    assert!(
        ctrl.recovery()
            .contains(HandleFingerprint { hwnd: 2, pid: 2 })
    );
    let t = ctrl
        .execute_command(ManagerCommand::CycleStack { reverse: false }, 5)
        .unwrap();
    assert_eq!(t.before[1].rect, t.after[1].rect);
    assert!(!ctrl.timeline().is_active());
    assert_eq!(ctrl.backend().foreground, Some(2));
    assert_eq!(ctrl.recovery().hidden_count(), 1);
    assert!(
        ctrl.recovery()
            .contains(HandleFingerprint { hwnd: 3, pid: 3 })
    );
    ctrl.execute_command(ManagerCommand::Unstack, 6).unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 0);
}

#[test]
fn scrolling_cloaks_only_columns_outside_viewport_and_releases_them_on_exit() {
    use motionwm::{layout::Direction, model::LayoutMode};
    let mut ctrl = controller();
    ctrl.execute_command(ManagerCommand::Layout(Some(LayoutMode::Scrolling)), 1)
        .unwrap();
    for n in 1..=5 {
        open(&mut ctrl, n, 1, 100 * u64::from(n));
    }
    assert_eq!(ctrl.recovery().hidden_count(), 3);
    for n in (1..=4).rev() {
        ctrl.execute_command(
            ManagerCommand::FocusDirection {
                direction: Direction::Left,
            },
            800,
        )
        .unwrap();
        assert_eq!(ctrl.backend().foreground, Some(n));
        assert_eq!(ctrl.recovery().hidden_count(), 3);
        assert!(!ctrl.recovery().contains(HandleFingerprint {
            hwnd: n,
            pid: n as u32
        }));
    }
    ctrl.execute_command(ManagerCommand::Layout(None), 900)
        .unwrap();
    assert_eq!(ctrl.recovery().hidden_count(), 0);
}

#[test]
fn scrolling_one_column_uses_three_unique_tracks_on_one_monitor() {
    use motionwm::{layout::Direction, model::LayoutMode};
    let mut ctrl = controller();
    ctrl.execute_command(ManagerCommand::Layout(Some(LayoutMode::Scrolling)), 1)
        .unwrap();
    for n in 1..=4 {
        open(&mut ctrl, n, 1, 100 * u64::from(n));
    }
    let left = ManagerCommand::FocusDirection {
        direction: Direction::Left,
    };
    ctrl.execute_command(left, 1_000_000_000).unwrap();
    let mut ids = Vec::new();
    ctrl.execute_with_preview_meta(left, 2_000_000_000, |_, tracks, _, _| {
        for t in tracks {
            ids.push(t.window.0);
            assert!(t.start.rect.x < t.end.rect.x);
        }
    })
    .unwrap();
    ids.sort_unstable();
    assert_eq!(ids, [2, 3, 4]);
}

#[test]
fn a_repeated_oversize_refusal_floats_only_the_app_that_ignored_the_retry() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 1);
    open(&mut ctrl, 2, 1, 2);
    let id = WindowId(1);
    let actual = ctrl.backend().windows[&1].bounds;
    let actual = Rect::new(actual.x, actual.y, actual.width + 100, actual.height);
    ctrl.model_mut().set_min_size(id, Some((200, 200))).unwrap();
    let win = ctrl.backend_mut().windows.get_mut(&1).unwrap();
    win.bounds = actual;
    win.refuse_resize_override = Some(actual);
    let first = ctrl.poll_settle_checks(1000);
    assert!(
        first
            .iter()
            .any(|a| matches!(a,SettleAction::Corrected{window,..} if *window==id))
    );
    assert_eq!(
        ctrl.poll_settle_checks(2000),
        [SettleAction::RefusedSize {
            window: id,
            observed: actual
        }]
    );
    let t = ctrl
        .execute_command(
            ManagerCommand::FloatRefusing { window: id, actual },
            2_100_000_000,
        )
        .unwrap();
    assert_eq!(ctrl.model().focused_window(), Some(WindowId(2)));
    assert!(
        matches!(ctrl.model().window(id).unwrap().mode,motionwm::model::WindowMode::Floating{rect,..} if rect==actual)
    );
    assert_eq!(
        t.after
            .iter()
            .find(|t| t.window == WindowId(2))
            .unwrap()
            .rect,
        ctrl.model().monitor_usable_rect(1).unwrap()
    );
    assert!(
        !ctrl
            .poll_settle_checks(3000)
            .iter()
            .any(|s| matches!(s, SettleAction::RefusedSize { .. }))
    );
}

#[test]
fn position_swap_uses_short_timing_without_shortening_resize_or_open() {
    use motionwm::config::MotionSection;
    use motionwm::layout::Direction;
    use motionwm::model::LayoutMode;
    let mut c = controller();
    let settings = MotionSection {
        swap_ms: Some(110),
        reflow_or_swap_ms: 180,
        open_ms: 170,
        ..Default::default()
    };
    c.set_motion(settings);
    open(&mut c, 1, 1, 0);
    open(&mut c, 2, 1, 1_000_000_000);
    let ends_at = |c: &mut Controller<MockBackend>, ms: u64| {
        let mut frame = Vec::new();
        c.timeline_mut()
            .evaluate_frame(ms * 1_000_000 - 1, &mut frame);
        assert!(c.timeline().is_active());
        c.timeline_mut().evaluate_frame(ms * 1_000_000, &mut frame);
        assert!(!c.timeline().is_active());
    };
    ends_at(&mut c, 1170);
    c.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Left,
        },
        2_000_000_000,
    )
    .unwrap();
    ends_at(&mut c, 2110);
    c.execute_command(
        ManagerCommand::Layout(Some(LayoutMode::Rows)),
        3_000_000_000,
    )
    .unwrap();
    ends_at(&mut c, 3180);
    c.set_motion(MotionSection {
        swap_ms: Some(0),
        ..settings
    });
    c.execute_command(
        ManagerCommand::SwapDirection {
            direction: Direction::Down,
        },
        4_000_000_000,
    )
    .unwrap();
    assert!(!c.timeline().is_active());
    assert!(motionwm::config::MotionConfig::from_toml_str("[motion]\nswap_ms=2001").is_err());
}

#[test]
fn queued_swap_updates_only_the_final_changed_slots() {
    let mut c = controller();
    for id in 1..=4 {
        open(&mut c, id, 1, u64::from(id) * 1_000_000_000);
    }
    let before: Vec<_> = (1..=4)
        .map(|id| c.backend().windows[&id].set_bounds_calls)
        .collect();
    let t = c
        .execute_command(ManagerCommand::MoveToSlot { slot: 1 }, 6_000_000_000)
        .unwrap();
    assert_eq!(
        t.after.iter().map(|p| p.window.0).collect::<Vec<_>>(),
        [1, 4, 2, 3]
    );
    let delta: Vec<_> = (1..=4)
        .map(|id| c.backend().windows[&id].set_bounds_calls - before[id as usize - 1])
        .collect();
    assert_eq!(delta, [0, 1, 1, 1]);
}

mod busy_day {
    use super::*;
    use motionwm::config::{MotionConfig, MotionSection};
    use motionwm::layout::Direction;
    use motionwm::model::{ColumnChange, LayoutMode, WindowMode};

    /// Numbers that look random, but are the same in every run.
    struct Dice(u32);

    impl Dice {
        fn upto(&mut self, sides: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 % sides
        }

        fn of<T: Copy>(&mut self, all: &[T]) -> T {
            all[self.upto(all.len() as u32) as usize]
        }
    }

    /// A user in a hurry, with apps that open, close and paint whenever they like.
    struct Day {
        dice: Dice,
        ctrl: Controller<MockBackend>,
        config: Arc<MotionConfig>,
        motion: MotionSection,
        /// When an app has moved its window on its own.
        moved_ms: HashMap<WindowId, u64>,
        /// All workspaces are on screen at once, so nothing moves on the desktop below them.
        in_overview: bool,
        now_ms: u64,
        opened: u32,
    }

    impl Day {
        fn new(seed: u32) -> Self {
            // Every second user likes the style of Niri.
            let (mut ctrl, config) = if seed % 2 == 1 {
                (strips::niri(), strips::settings("niri", "auto"))
            } else {
                (controller(), MotionConfig::from_toml_str("").unwrap())
            };
            let mut dice = Dice(seed * 7919 + 1);
            let motion = MotionSection {
                compositor_slides: dice.upto(4) > 0,
                ..Default::default()
            };
            ctrl.set_motion(motion);
            Self {
                dice,
                ctrl,
                config,
                motion,
                moved_ms: HashMap::new(),
                in_overview: false,
                now_ms: 1_000,
                opened: 0,
            }
        }

        /// The user tries another style.
        fn saves_settings(&mut self) {
            let style = self.dice.of(&["niri", "hyprland"]);
            let direction = self.dice.of(&["auto", "right", "down"]);
            let config = strips::settings(style, direction);
            let before = std::mem::replace(&mut self.config, config);
            let mut model = self.ctrl.model().clone();
            model.follow_config(Some(&before.layout), &self.config, false);
            self.ctrl.cancel_previews();
            let now_ns = self.now_ms * 1_000_000;
            self.ctrl
                .install_desktop(model, self.motion, now_ns, false, |_, _, _, _| {})
                .unwrap();
        }

        fn toggles_overview(&mut self) {
            if !self.in_overview {
                self.ctrl.cancel_previews();
            }
            self.in_overview = !self.in_overview;
            self.ctrl.set_motion(MotionSection {
                enabled: self.motion.enabled && !self.in_overview,
                ..self.motion
            });
        }

        /// With the mouse, onto any workspace.
        fn drops_in_overview(&mut self, window: WindowId) {
            let x = self.dice.upto(4500) as i32 - 1200;
            let y = self.dice.upto(2000) as i32 - 100;
            let monitor = self.dice.upto(2) as usize;
            let workspace = 1 + self.dice.upto(4) as u8;
            self.give(ManagerCommand::DropOnWorkspace {
                window,
                monitor,
                workspace,
                at: (x, y),
                corner: (x - 60, y - 30),
            });
        }

        fn give(&mut self, command: ManagerCommand) {
            // Many of them make no sense at the moment.
            let _ = self.ctrl.execute_command(command, self.now_ms * 1_000_000);
        }

        fn windows(&self) -> Vec<WindowId> {
            let mut windows: Vec<_> = self.ctrl.model().all_windows().map(|w| w.id).collect();
            windows.sort_unstable_by_key(|id| id.0);
            windows
        }

        fn app(&mut self, window: WindowId) -> &mut MockWindow {
            let windows = &mut self.ctrl.backend_mut().windows;
            windows.get_mut(&(window.0 as isize)).unwrap()
        }

        fn opens(&mut self) {
            self.opened += 1;
            let fp = HandleFingerprint {
                hwnd: self.opened as isize,
                pid: self.opened,
            };
            let own = Rect::new(self.dice.upto(900) as i32, 90, 640, 480);
            self.ctrl.backend_mut().register(fp, own);
            if self.dice.upto(4) == 0 {
                let least = (self.dice.of(&[300, 900]), self.dice.of(&[200, 700]));
                self.ctrl.backend_mut().minimums.insert(fp.hwnd, least);
            }
            let monitor = self.dice.of(&[None, Some(0), Some(1)]);
            let floating = (self.dice.upto(8) == 0).then_some(own);
            self.give(ManagerCommand::OpenWindow {
                window: WindowId(self.opened),
                handle: Some(fp),
                monitor,
                workspace: None,
                floating,
            });
        }

        /// What Windows and the apps do on their own.
        fn happens_to(&mut self, window: WindowId) {
            match self.dice.upto(7) {
                0 | 1 => {
                    self.ctrl.backend_mut().windows.remove(&(window.0 as isize));
                    self.ctrl.handle_external_event(
                        ExternalWindowEvent::Destroyed { window },
                        self.now_ms,
                    );
                }
                2 => {
                    self.app(window).minimized = true;
                    self.give(ManagerCommand::MinimizeWindow { window });
                }
                3 => {
                    self.app(window).minimized = false;
                    self.give(ManagerCommand::FocusWindow { window });
                }
                4 => {
                    // One that insists on its place keeps it, so each one tries it only once.
                    let last_ms = self.moved_ms.insert(window, self.now_ms);
                    if last_ms.is_some_and(|ms| self.now_ms < ms + 1_000) {
                        return;
                    }
                    self.app(window).bounds.x += 30;
                    self.ctrl.handle_external_event(
                        ExternalWindowEvent::LateAppResize { window },
                        self.now_ms,
                    );
                }
                5 => {
                    let active = self.dice.upto(2) == 0;
                    self.give(ManagerCommand::SetNativeFullscreen { window, active });
                }
                _ => {
                    if self.ctrl.model().dragging_window().is_some() {
                        return;
                    }
                    self.give(ManagerCommand::BeginUserDrag { window });
                    let by = self.dice.of(&[0, 200, -900]);
                    let resizes = self.dice.upto(2) == 0;
                    if self.ctrl.model().dragging_window() == Some(window) {
                        let bounds = &mut self.app(window).bounds;
                        if resizes {
                            bounds.width = (bounds.width + by).max(200);
                        } else {
                            bounds.x += by;
                        }
                    }
                }
            }
        }

        /// Now and then, the window in the hand has got there, and its app takes its own size.
        fn arrives(&mut self, (x, y): (i32, i32)) {
            let size = [
                None,
                Some((967, 1240)),
                Some((1004, 1240)),
                Some((540, 1920)),
            ];
            if let Some((width, height)) = self.dice.of(&size)
                && let Some(window) = self.ctrl.model().dragging_window()
            {
                self.app(window).bounds = Rect::new(x - width / 3, y - 15, width, height);
            }
        }

        fn presses_a_key(&mut self) {
            let direction = self.dice.of(&[
                Direction::Left,
                Direction::Right,
                Direction::Up,
                Direction::Down,
            ]);
            let monitor = self.dice.of(&[None, Some(0), Some(1)]);
            let workspace = 1 + self.dice.upto(4) as u8;
            let axis = self.dice.of(&[ResizeAxis::Width, ResizeAxis::Height]);
            let delta_percent = self.dice.of(&[-10, -2, 2, 10]);
            let reverse = self.dice.upto(2) == 0;
            let mode = self.dice.of(&[
                LayoutMode::EqualColumns,
                LayoutMode::Rows,
                LayoutMode::Grid,
                LayoutMode::VerticalStack,
                LayoutMode::RightMainVerticalStack,
                LayoutMode::Dwindle,
                LayoutMode::Scrolling,
            ]);
            let follow = ManagerCommand::MoveAndFollow {
                window: None,
                monitor,
                workspace,
            };
            let wheel = ManagerCommand::ScrollStrip {
                monitor: monitor.unwrap_or(1),
                steps: self.dice.of(&[-3, -1, 1, 2]),
            };
            let step = ManagerCommand::StepWorkspace {
                monitor,
                forward: reverse,
                takes_window: self.dice.upto(3) == 0,
            };
            let change = self.dice.of(&[
                ColumnChange::NextWidth,
                ColumnChange::PreviousWidth,
                ColumnChange::Fill,
                ColumnChange::Center,
                ColumnChange::Width(35),
                ColumnChange::ToggleTabbed,
            ]);
            let command = self.dice.of(&[
                wheel,
                wheel,
                step,
                step,
                ManagerCommand::Column(change),
                ManagerCommand::FocusDirection { direction },
                ManagerCommand::MoveDirection { direction },
                ManagerCommand::SwapDirection { direction },
                ManagerCommand::Resize {
                    axis,
                    delta_percent,
                },
                ManagerCommand::Resize {
                    axis,
                    delta_percent,
                },
                ManagerCommand::SwitchWorkspace { monitor, workspace },
                ManagerCommand::SwitchWorkspace { monitor, workspace },
                follow,
                follow,
                ManagerCommand::SendToWorkspace { monitor, workspace },
                ManagerCommand::RecentWorkspace,
                ManagerCommand::ToggleFloating,
                ManagerCommand::ToggleFullscreen,
                ManagerCommand::ToggleSplitAxis,
                ManagerCommand::CycleLayout { reverse },
                ManagerCommand::Layout(Some(mode)),
                ManagerCommand::Stack(direction),
                ManagerCommand::CycleStack { reverse },
                ManagerCommand::Unstack,
                ManagerCommand::Preselect(Some(direction)),
                ManagerCommand::TogglePause,
                ManagerCommand::MoveWorkspace {
                    monitor: monitor.unwrap_or(0),
                },
            ]);
            // A key that stays down.
            let times = self.dice.of(&[1, 1, 1, 4]);
            for _ in 0..times {
                if times > 1 {
                    self.ctrl.expect_more();
                    let busy = self.windows().into_iter().filter(|w| w.0 % 2 == 0);
                    self.ctrl.let_paint(busy.collect());
                }
                self.give(command);
                self.now_ms += 16;
            }
        }

        /// What the loop does in between.
        fn turn(&mut self) {
            let (now_ms, now_ns) = (self.now_ms, self.now_ms * 1_000_000);
            let mut frame = Vec::new();
            self.ctrl.for_each_preview(|_, timeline| {
                timeline.evaluate_frame(now_ns, &mut frame);
            });
            self.ctrl
                .place_waiting(|id| now_ms % 3 == u64::from(id.0 % 3), now_ms);
            let refused = self.ctrl.poll_settle_checks(now_ms).into_iter();
            let refused = refused.filter_map(|action| match action {
                SettleAction::RefusedSize { window, observed } => Some((window, observed)),
                _ => None,
            });
            for (window, actual) in refused.collect::<Vec<_>>() {
                self.give(ManagerCommand::FloatRefusing { window, actual });
            }
            self.ctrl.poll_hidden_tiles(now_ms);
            self.ctrl.check_hidden(now_ms);
            self.ctrl.show_late_windows(now_ns);
            self.ctrl.poll_watchdogs(now_ms, |_| {});
            if !self.ctrl.has_active_previews() {
                self.ctrl.model_mut().tidy_workspaces();
            }
        }

        /// Everybody goes home, and all windows come to rest.
        fn ends(&mut self) {
            if self.ctrl.model().dragging_window().is_some() {
                self.give(ManagerCommand::EndUserDrag);
            }
            if self.ctrl.model().is_paused() {
                self.give(ManagerCommand::TogglePause);
            }
            for _ in 0..400 {
                self.now_ms += 12;
                self.turn();
            }
            self.ctrl.place_waiting(|_| true, self.now_ms);
        }
    }

    /// `DAYS` and `FIRST` are for a longer run.
    #[test]
    fn a_busy_day_leaves_every_window_where_it_belongs() {
        let days = std::env::var("DAYS").map_or(150, |days| days.parse().unwrap());
        let first = std::env::var("FIRST").map_or(0, |first| first.parse().unwrap());
        for seed in first..first + days {
            let mut day = Day::new(seed);
            for _ in 0..90 {
                day.now_ms += day.dice.of(&[2, 8, 16, 33, 90, 250, 700]);
                let windows = day.windows();
                match day.dice.upto(10) {
                    0..=2 if windows.len() < 9 => day.opens(),
                    3 if !windows.is_empty() => {
                        let window = day.dice.of(&windows);
                        day.happens_to(window);
                    }
                    4 if day.ctrl.model().dragging_window().is_some() => {
                        let (x, y) = (
                            day.dice.upto(3900) as i32 - 1050,
                            day.dice.upto(1800) as i32,
                        );
                        day.arrives((x, y));
                        day.give(ManagerCommand::DropTile { x, y });
                    }
                    5 if day.dice.upto(12) == 0 => day.saves_settings(),
                    6 if day.dice.upto(5) == 0 => day.toggles_overview(),
                    7 if day.in_overview && !windows.is_empty() => {
                        let window = day.dice.of(&windows);
                        day.drops_in_overview(window);
                    }
                    _ => day.presses_a_key(),
                }
                day.turn();
            }
            day.ends();

            let mut places = Vec::new();
            day.ctrl.model().collect_visible_placements(&mut places);
            for window in day.windows() {
                let managed = *day.ctrl.model().window(window).unwrap();
                let app = day.ctrl.backend().windows[&(window.0 as isize)].clone();
                let place = places.iter().find(|p| p.window == window);
                let is_minimized = matches!(managed.mode, WindowMode::Minimized { .. });
                if !is_minimized {
                    assert_eq!(
                        app.shell_cloaked,
                        place.is_none(),
                        "{seed}: {managed:?} {app:?}"
                    );
                }
                if let Some(place) = place
                    && managed.mode == WindowMode::Tiling
                    && !app.minimized
                {
                    assert_eq!(app.bounds, place.rect, "{seed}: {managed:?}");
                }
            }
            day.ctrl.emergency_stop_and_restore();
            let mut apps = day.ctrl.backend().windows.values();
            assert!(apps.all(|app| !app.shell_cloaked && !app.hidden), "{seed}");
        }
    }
}

/// Displays that scroll.
mod strips {
    use super::*;
    use motionwm::config::{MotionConfig, MotionSection};
    use motionwm::layout::Direction;
    use motionwm::timeline::TrackTarget;

    pub fn settings(style: &str, direction: &str) -> Arc<MotionConfig> {
        let gaps = "[gaps]\ninner_logical_px = 12\nouter_logical_px = 8";
        let layout = format!("style = \"{style}\"\nscrolling_direction = \"{direction}\"");
        MotionConfig::from_toml_str(&format!("[layout]\n{layout}\n{gaps}")).unwrap()
    }

    /// The primary display scrolls to the right, the portrait one next to it scrolls down.
    pub fn niri() -> Controller<MockBackend> {
        let config = settings("niri", "auto");
        let mut specs = specs();
        for spec in &mut specs {
            spec.initial_workspace = 1;
        }
        let mut model = WorkspaceModel::new(specs, 1).unwrap();
        model.follow_config(None, &config, false);
        let mut ctrl = Controller::new(model, MockBackend::default(), RecoveryJournal::in_memory());
        ctrl.set_motion(MotionSection {
            compositor_slides: true,
            ..MotionSection::DEFAULT
        });
        ctrl
    }

    /// `count` columns on the primary display, at rest.
    fn columns(count: u32) -> Controller<MockBackend> {
        let mut ctrl = niri();
        for id in 1..=count {
            open(&mut ctrl, id, 1, u64::from(id) * 1_000_000_000);
        }
        rest(&mut ctrl, 100_000);
        ctrl
    }

    fn rest(ctrl: &mut Controller<MockBackend>, now_ms: u64) {
        ctrl.show_late_windows(now_ms * 1_000_000);
        ctrl.cancel_previews();
        ctrl.poll_settle_checks(now_ms);
        ctrl.backend_mut().event_log.clear();
    }

    /// The tracks of a command, from the back to the front.
    fn motion_of(
        ctrl: &mut Controller<MockBackend>,
        command: ManagerCommand,
        now_ms: u64,
    ) -> Vec<TrackTarget> {
        let mut seen = Vec::new();
        ctrl.execute_with_preview(command, now_ms * 1_000_000, |_, tracks| {
            seen = tracks.to_vec();
        })
        .unwrap();
        seen
    }

    fn scroll(steps: i32) -> ManagerCommand {
        ManagerCommand::ScrollStrip { monitor: 1, steps }
    }

    fn ids(tracks: &[TrackTarget]) -> Vec<u32> {
        let mut ids: Vec<_> = tracks.iter().map(|t| t.window.0).collect();
        ids.sort_unstable();
        ids
    }

    fn of(tracks: &[TrackTarget], id: u32) -> (Rect, Rect) {
        let track = tracks.iter().find(|t| t.window == WindowId(id)).unwrap();
        (track.start.rect, track.end.rect)
    }

    /// Where the windows are on screen at some moment, from left to right.
    fn frame_at(ctrl: &mut Controller<MockBackend>, now_ms: u64) -> Vec<(u32, Rect)> {
        let mut frame = Vec::new();
        ctrl.for_each_preview(|_, timeline| {
            let mut tracks = Vec::new();
            timeline.evaluate_frame(now_ms * 1_000_000, &mut tracks);
            frame.extend(tracks);
        });
        let mut frame: Vec<_> = frame.iter().map(|t| (t.window.0, t.pose.rect)).collect();
        frame.sort_by_key(|(_, rect)| rect.x);
        frame
    }

    const AREA: Rect = Rect::from_ltrb(105, 18, 2862, 1782);
    const GAP: i32 = 21;
    /// A column would begin so far below the frame around the display if it comes next. It
    /// waits outside of that instead, and so its way is a bit longer.
    const BELOW_FRAME: i32 = 2880 - (2862 - 14 + GAP);

    #[test]
    fn a_strip_moves_as_one_piece_and_no_window_gets_another_size() {
        let mut ctrl = columns(4);
        assert_eq!(hidden(&ctrl), [1, 2]);
        ctrl.execute_command(scroll(-1), 200_000_000_000).unwrap();
        rest(&mut ctrl, 201_000);
        let calls = |ctrl: &Controller<MockBackend>, id| ctrl.backend().windows[&id].bounds;
        let before = [2, 3, 4].map(|id| calls(&ctrl, id));

        let tracks = motion_of(&mut ctrl, scroll(-1), 210_000);
        assert_eq!(ids(&tracks), [2, 3, 4]);
        let way = of(&tracks, 3).1.x - of(&tracks, 3).0.x;
        assert_eq!(way, before[1].width + GAP);
        for track in &tracks {
            let more = i32::from(track.window == WindowId(4)) * BELOW_FRAME;
            assert_eq!(track.end.rect.x - track.start.rect.x, way + more);
            assert_eq!(track.start.rect.width, track.end.rect.width);
            assert!(!track.native_scale);
        }
        // One comes in from outside, and one leaves.
        assert!(!of(&tracks, 2).0.overlaps(AREA));
        assert!(!of(&tracks, 4).1.overlaps(AREA));
        // The one that leaves disappears at once, and the other one waits for the end.
        assert_eq!(hidden(&ctrl), [1, 2, 4]);
        assert_eq!(calls(&ctrl, 2), of(&tracks, 2).1);
        assert_eq!(ctrl.backend().foreground, Some(2));
        for id in [2, 3, 4] {
            assert!(ctrl.timeline().is_active());
            assert_eq!(calls(&ctrl, id).width, before[id as usize - 2].width);
        }
        ctrl.show_late_windows(211_000_000_000);
        assert_eq!(hidden(&ctrl), [1, 4]);
    }

    #[test]
    fn columns_keep_their_distance_when_the_user_scrolls_on_in_the_middle() {
        for steps in [
            vec![-1, -1, -1],
            vec![-2, -1, 2],
            vec![-1, 1, -3],
            vec![-3, 3],
        ] {
            let mut ctrl = columns(7);
            ctrl.execute_command(scroll(-1), 150_000_000_000).unwrap();
            let mut now = 200_000;
            for &step in &steps {
                motion_of(&mut ctrl, scroll(step), now);
                for _ in 0..4 {
                    now += 12;
                    let frame = frame_at(&mut ctrl, now);
                    for pair in frame.windows(2) {
                        let [(left, a), (right, b)] = pair else {
                            unreachable!()
                        };
                        assert_eq!(*right, left + 1, "{steps:?}: {frame:?}");
                        let gap = b.x - a.right();
                        let gaps = GAP - 1 - BELOW_FRAME..=GAP + 1 + BELOW_FRAME;
                        assert!(gaps.contains(&gap), "{steps:?}: {frame:?}");
                    }
                    // Nothing is missing on the display.
                    let (first, last) = (frame[0].1, frame[frame.len() - 1].1);
                    assert!(first.x <= AREA.x + GAP, "{steps:?} {now}: {frame:?}");
                    assert!(
                        last.right() >= AREA.right() - GAP,
                        "{steps:?} {now}: {frame:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_window_that_only_passes_by_never_shows_up() {
        let mut ctrl = columns(7);
        for (i, now) in (0..5).map(|i| (i, 200_000 + 30 * i)) {
            ctrl.execute_command(scroll(-1), now * 1_000_000).unwrap();
            frame_at(&mut ctrl, now + 20);
            ctrl.show_late_windows((now + 20) * 1_000_000);
            assert_eq!(ctrl.backend().foreground, Some(6 - i as isize));
        }
        // 5 and 6 were visible at first. 3 and 4 came and went.
        for id in [3, 4] {
            assert!(!was_shown(&ctrl, id), "{id}");
        }
        ctrl.show_late_windows(201_000_000_000);
        assert_eq!(hidden(&ctrl), [1, 4, 5, 6, 7]);
    }

    #[test]
    fn a_new_column_comes_along_with_the_one_before_it() {
        let mut ctrl = columns(2);
        let fp = HandleFingerprint { hwnd: 3, pid: 3 };
        ctrl.backend_mut().register(fp, Rect::new(0, 0, 640, 480));
        let command = ManagerCommand::OpenWindow {
            window: WindowId(3),
            handle: Some(fp),
            monitor: Some(1),
            workspace: None,
            floating: None,
        };
        let tracks = motion_of(&mut ctrl, command, 200_000);
        assert_eq!(ids(&tracks), [1, 2, 3]);
        let way = of(&tracks, 2).0.x - of(&tracks, 2).1.x;
        let new = tracks.iter().find(|t| t.window == WindowId(3)).unwrap();
        assert_eq!(new.start.alpha, 0);
        let pop_in = Pose::enter_popin(new.end.rect).rect;
        assert_eq!(new.start.rect.x - pop_in.x, way);
        // Without a scroll, it opens in place.
        let mut ctrl = columns(1);
        let fp = HandleFingerprint { hwnd: 2, pid: 2 };
        ctrl.backend_mut().register(fp, Rect::new(0, 0, 640, 480));
        let command = ManagerCommand::OpenWindow {
            window: WindowId(2),
            handle: Some(fp),
            monitor: Some(1),
            workspace: None,
            floating: None,
        };
        let tracks = motion_of(&mut ctrl, command, 200_000);
        let new = tracks.iter().find(|t| t.window == WindowId(2)).unwrap();
        assert_eq!(new.start, Pose::enter_popin(new.end.rect));
    }

    #[test]
    fn nothing_starts_when_the_focus_moves_and_the_strip_does_not() {
        let mut ctrl = columns(4);
        let tracks = motion_of(&mut ctrl, scroll(-1), 200_000);
        assert!(tracks.is_empty());
        assert!(!ctrl.has_active_previews());
        assert_eq!(ctrl.backend().foreground, Some(3));
        // An app that closes outside of the display changes nothing on it.
        ctrl.backend_mut().windows.remove(&1);
        let close = ManagerCommand::CloseWindow {
            window: Some(WindowId(1)),
        };
        assert!(motion_of(&mut ctrl, close, 201_000).is_empty());
    }

    #[test]
    fn a_column_goes_to_another_display_whatever_size_its_app_takes_there() {
        let mut ctrl = columns(3);
        let width = ctrl.backend().windows[&3].bounds.width;
        assert_eq!(width, 1354);
        carry(&mut ctrl, 3, Rect::new(-1040, 200, 1004, 1240), (-560, 215));
        let home =
            |ctrl: &Controller<MockBackend>, id| ctrl.model().window(WindowId(id)).unwrap().monitor;
        assert_eq!([1, 2, 3].map(|id| home(&ctrl, id)), [1, 1, 0]);
        // Its strip goes down there, and a new column takes half of the display.
        let there = ctrl.backend().windows[&3].bounds;
        assert_eq!((there.x, there.y, there.width), (-1012, 20, 992));
        assert!((930..=934).contains(&there.height), "{there:?}");
        // The others keep their size.
        assert_eq!(ctrl.backend().windows[&2].bounds.width, width);
    }

    #[test]
    fn a_column_that_needs_more_room_pushes_no_window_onto_the_next_display() {
        let mut ctrl = niri();
        open(&mut ctrl, 1, 1, 1_000_000_000);
        open(&mut ctrl, 2, 0, 2_000_000_000);
        rest(&mut ctrl, 100_000);
        // Two columns fit on the primary display. Window 1 already needs 1200 px, and window 2
        // turns out to need 1800 px once placed there (1200 + 21 + 1800 > 2729). The strip follows
        // window 2 to the right and clips window 1 as a picture instead of pushing it onto the
        // portrait display.
        ctrl.execute_command(
            ManagerCommand::LearnMinimum {
                window: WindowId(1),
                size: (1200, 300),
            },
            150_000_000_000,
        )
        .unwrap();
        ctrl.backend_mut().minimums.insert(2, (1800, 300));
        let send = ManagerCommand::SendToWorkspace {
            monitor: Some(1),
            workspace: 1,
        };
        ctrl.execute_command(send, 200_000_000_000).unwrap();
        assert!(ctrl.model().strips().pictures.is_empty());
        assert!(hidden(&ctrl).is_empty());
        for now_ms in (200_000..201_000).step_by(20) {
            ctrl.poll_settle_checks(now_ms);
        }
        assert_eq!(ctrl.backend().windows[&2].bounds.width, 1800);
        assert_eq!(ctrl.model().strips().pictures, [WindowId(1)]);
        assert_eq!(hidden(&ctrl), [1], "one only sees its picture");
    }

    #[test]
    fn a_tile_of_a_strip_belongs_to_one_display() {
        let mut ctrl = columns(4);
        // Wide columns leave a part of the one before them, at the edge to the portrait display.
        ctrl.execute_command(
            ManagerCommand::Column(motionwm::model::ColumnChange::NextWidth),
            200_000_000_000,
        )
        .unwrap();
        let strips = ctrl.model().strips();
        assert_eq!(strips.pictures, [WindowId(3)]);
        assert_eq!(hidden(&ctrl), [1, 2, 3]);
        rest(&mut ctrl, 201_000);
        let focus = ManagerCommand::FocusDirection {
            direction: Direction::Left,
        };
        let tracks = motion_of(&mut ctrl, focus, 210_000);
        let portrait = specs()[0].monitor_rect;
        assert!(of(&tracks, 3).0.overlaps(portrait));
        assert!(
            of(&tracks, 3).0.overlaps(AREA),
            "one sees it from the start"
        );
        assert_eq!(hidden(&ctrl), [1, 2, 3], "until the end of the motion");
        ctrl.show_late_windows(211_000_000_000);
        assert_eq!(hidden(&ctrl), [1, 2]);
    }

    #[test]
    fn workspaces_lie_below_each_other() {
        let mut ctrl = columns(2);
        let step = |forward| ManagerCommand::StepWorkspace {
            monitor: Some(1),
            forward,
            takes_window: false,
        };
        let tracks = motion_of(&mut ctrl, step(true), 200_000);
        assert_eq!(ids(&tracks), [1, 2]);
        for track in &tracks {
            assert_eq!(track.start.rect.x, track.end.rect.x);
            assert_eq!(track.end.rect.y - track.start.rect.y, -AREA.height);
        }
        rest(&mut ctrl, 201_000);
        open(&mut ctrl, 3, 1, 202_000_000_000);
        rest(&mut ctrl, 203_000);
        // An app takes the user along to the next one.
        let takes = ManagerCommand::StepWorkspace {
            monitor: Some(1),
            forward: false,
            takes_window: true,
        };
        let tracks = motion_of(&mut ctrl, takes, 210_000);
        // It opens a column behind 2, and 1 has no room any more.
        assert_eq!(ids(&tracks), [2, 3]);
        assert_eq!(of(&tracks, 2).0.y - of(&tracks, 2).1.y, -AREA.height);
        let (from, to) = of(&tracks, 3);
        assert!(from.overlaps(AREA) && to.overlaps(AREA));
        // On the portrait display they lie side by side, because its strips go down.
        ctrl.execute_command(
            ManagerCommand::SwitchWorkspace {
                monitor: Some(0),
                workspace: 1,
            },
            220_000_000_000,
        )
        .unwrap();
        open(&mut ctrl, 9, 0, 221_000_000_000);
        rest(&mut ctrl, 222_000);
        let down = ManagerCommand::StepWorkspace {
            monitor: Some(0),
            forward: true,
            takes_window: false,
        };
        let tracks = motion_of(&mut ctrl, down, 230_000);
        let (from, to) = of(&tracks, 9);
        assert_eq!((from.y, from.x - to.x), (to.y, specs()[0].work_rect.width));
    }

    #[test]
    fn a_strip_that_reaches_out_of_the_display_moves_further_with_its_workspace() {
        let mut ctrl = hybrid_controller();
        ctrl.execute_command(switch(1), 0).unwrap();
        let mode = motionwm::model::LayoutMode::Scrolling;
        ctrl.execute_command(ManagerCommand::Layout(Some(mode)), 1)
            .unwrap();
        for id in 1..=3 {
            open(&mut ctrl, id, 1, u64::from(id) * 1_000_000_000);
        }
        for (window, percent) in [(1, 30), (2, 50)] {
            let window = WindowId(window);
            for command in [
                ManagerCommand::FocusWindow { window },
                ManagerCommand::Column(motionwm::model::ColumnChange::Width(percent)),
            ] {
                ctrl.execute_command(command, 10_000_000_000).unwrap();
            }
        }
        ctrl.execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(1),
            },
            20_000_000_000,
        )
        .unwrap();
        rest(&mut ctrl, 30_000);
        let tracks = motion_of(&mut ctrl, switch(2), 40_000);
        let (from, to) = of(&tracks, 3);
        assert!(from.right() > AREA.right() && from.x < AREA.right());
        assert_eq!(from.x - to.x, AREA.width + from.right() - AREA.right());
        assert!(!to.overlaps(AREA));
        assert_eq!(of(&tracks, 1).0.x - of(&tracks, 1).1.x, from.x - to.x);
    }

    #[test]
    fn a_motion_on_another_display_lets_a_strip_go_on() {
        let mut ctrl = columns(6);
        open(&mut ctrl, 11, 0, 150_000_000_000);
        open(&mut ctrl, 12, 0, 151_000_000_000);
        rest(&mut ctrl, 160_000);
        ctrl.execute_command(
            ManagerCommand::FocusWindow {
                window: WindowId(6),
            },
            170_000_000_000,
        )
        .unwrap();
        rest(&mut ctrl, 180_000);
        motion_of(&mut ctrl, scroll(-3), 200_000);
        frame_at(&mut ctrl, 200_020);
        let tracks = motion_of(
            &mut ctrl,
            ManagerCommand::CloseWindow {
                window: Some(WindowId(11)),
            },
            200_024,
        );
        for id in [3, 4, 5, 6] {
            assert!(ids(&tracks).contains(&id), "{id}: {tracks:?}");
        }
    }

    #[test]
    fn floating_move_and_resize_keep_stationary_strip_tiles_in_tracks() {
        // 3 columns on monitor 1 (1 is scrolled off-screen, 2 and 3 are visible) plus
        // an untouched tile (11) on monitor 0 and a floating window (20) on monitor 1.
        let mut ctrl = columns(3);
        open(&mut ctrl, 11, 0, 150_000_000_000);
        let float_fp = HandleFingerprint { hwnd: 20, pid: 20 };
        let float_rect = Rect::new(500, 300, 1200, 900);
        ctrl.backend_mut().register(float_fp, float_rect);
        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: WindowId(20),
                handle: Some(float_fp),
                monitor: Some(1),
                workspace: Some(1),
                floating: Some(float_rect),
            },
            160_000_000_000,
        )
        .unwrap();
        rest(&mut ctrl, 180_000);

        let moved = motion_of(
            &mut ctrl,
            ManagerCommand::MoveDirection {
                direction: Direction::Right,
            },
            200_000,
        );
        // Visible strip tiles (2, 3) must stay in tracks so the compositor does not paint
        // bare wallpaper behind the moving floating window (20), while off-screen tile (1)
        // and the untouched monitor's tile (11) stay excluded.
        assert!(ids(&moved).contains(&20), "{moved:?}");
        assert!(ids(&moved).contains(&2), "{moved:?}");
        assert!(ids(&moved).contains(&3), "{moved:?}");
        assert!(!ids(&moved).contains(&1), "{moved:?}");
        assert!(!ids(&moved).contains(&11), "{moved:?}");
        rest(&mut ctrl, 210_000);

        let resized = motion_of(
            &mut ctrl,
            ManagerCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: 5,
            },
            220_000,
        );
        assert!(ids(&resized).contains(&20), "{resized:?}");
        assert!(ids(&resized).contains(&2), "{resized:?}");
        assert!(ids(&resized).contains(&3), "{resized:?}");
        assert!(!ids(&resized).contains(&1), "{resized:?}");
        assert!(!ids(&resized).contains(&11), "{resized:?}");
        rest(&mut ctrl, 230_000);

        // Unminimizing the float must also keep visible strip tiles in tracks even though
        // the restored float receives stationary opaque start/end poses.
        ctrl.execute_command(
            ManagerCommand::MinimizeWindow {
                window: WindowId(20),
            },
            240_000_000_000,
        )
        .unwrap();
        rest(&mut ctrl, 250_000);
        let restored = motion_of(
            &mut ctrl,
            ManagerCommand::FocusWindow {
                window: WindowId(20),
            },
            260_000,
        );
        assert!(ids(&restored).contains(&20), "{restored:?}");
        assert!(ids(&restored).contains(&2), "{restored:?}");
        assert!(ids(&restored).contains(&3), "{restored:?}");
        assert!(!ids(&restored).contains(&1), "{restored:?}");
        assert!(!ids(&restored).contains(&11), "{restored:?}");
    }

    #[test]
    fn cross_monitor_float_transfer_keeps_source_and_intermediate_strip_tiles() {
        let mut config = MotionConfig::default();
        config.layout.style = motionwm::config::LayoutStyle::Niri;
        let monitor = |id: &str, x: i32| MonitorSpec {
            id: id.into(),
            monitor_rect: Rect::new(x, 0, 1000, 800),
            work_rect: Rect::new(x, 0, 1000, 800),
            dpi: 96,
            inner_gap_logical_px: 0,
            outer_gap_logical_px: 0,
            initial_workspace: 1,
        };
        let mut model = WorkspaceModel::new(
            vec![
                monitor("left", 0),
                monitor("mid", 1000),
                monitor("right", 2000),
            ],
            0,
        )
        .unwrap();
        model.configure_profiles(&config, true);
        let mut ctrl = Controller::new(model, MockBackend::default(), RecoveryJournal::in_memory());
        for (id, mon) in [(1, 0), (2, 1), (3, 2)] {
            open(&mut ctrl, id, mon, u64::from(id) * 1_000_000_000);
        }
        let float_fp = HandleFingerprint { hwnd: 20, pid: 20 };
        let float_rect = Rect::new(150, 150, 500, 400);
        ctrl.backend_mut().register(float_fp, float_rect);
        ctrl.execute_command(
            ManagerCommand::OpenWindow {
                window: WindowId(20),
                handle: Some(float_fp),
                monitor: Some(0),
                workspace: Some(1),
                floating: Some(float_rect),
            },
            10_000_000_000,
        )
        .unwrap();
        rest(&mut ctrl, 20_000);

        let tracks = motion_of(
            &mut ctrl,
            ManagerCommand::MoveAndFollow {
                window: Some(WindowId(20)),
                monitor: Some(2),
                workspace: 1,
            },
            30_000,
        );
        for expected in [1, 2, 3, 20] {
            assert!(
                ids(&tracks).contains(&expected),
                "missing window {expected} from {tracks:?}"
            );
        }
    }
}

#[test]
fn controller_keyboard_floating_move_and_resize_respect_fixed_size_and_minimums() {
    use motionwm::layout::Direction;

    let mut ctrl = Controller::new(
        WorkspaceModel::new(
            vec![MonitorSpec {
                id: "m0".into(),
                monitor_rect: Rect::new(0, 0, 1000, 800),
                work_rect: Rect::new(0, 0, 1000, 800),
                dpi: 96,
                inner_gap_logical_px: 0,
                outer_gap_logical_px: 0,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    let fp = HandleFingerprint { hwnd: 401, pid: 40 };
    let initial = Rect::new(300, 200, 400, 300);
    ctrl.backend_mut().register(fp, initial);
    ctrl.backend_mut().minimums.insert(fp.hwnd, (380, 260));
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(initial),
        },
        0,
    )
    .unwrap();

    // Same-monitor floating keyboard move uses SmallAdjustment and steps by 5% (50 px).
    let mut moved_kind = None;
    let moved = ctrl
        .execute_with_preview_meta(
            ManagerCommand::MoveDirection {
                direction: Direction::Right,
            },
            1_000_000,
            |_, _, kind, _| moved_kind = Some(kind),
        )
        .unwrap();
    assert_eq!(moved_kind, Some(TransitionKind::SmallAdjustment));
    assert_eq!(moved.after[0].rect, Rect::new(350, 200, 400, 300));

    // Resizing lazily queries backend minimum_size and clamps cleanly to 380 px.
    let resized = ctrl
        .execute_command(
            ManagerCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: -5,
            },
            2_000_000,
        )
        .unwrap();
    assert_eq!(resized.after[0].rect.width, 380);
    assert_eq!(
        ctrl.model().window(WindowId(1)).unwrap().min_size,
        Some((380, 260))
    );

    // Fixed-size floating windows ignore keyboard resize requests without touching the backend.
    ctrl.backend_mut().fixed_size = true;
    let calls_before = ctrl.backend().windows[&fp.hwnd].set_bounds_calls;
    let fixed = ctrl
        .execute_command(
            ManagerCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: 10,
            },
            3_000_000,
        )
        .unwrap();
    assert_eq!(fixed.before, fixed.after);
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_bounds_calls,
        calls_before
    );
}

#[test]
fn floating_same_monitor_settle_retries_once_then_reconciles_and_idle_late_resize_stays_skipped() {
    use motionwm::layout::Direction;

    let mut ctrl = Controller::new(
        WorkspaceModel::new(
            vec![MonitorSpec {
                id: "m0".into(),
                monitor_rect: Rect::new(0, 0, 1000, 800),
                work_rect: Rect::new(0, 0, 1000, 800),
                dpi: 96,
                inner_gap_logical_px: 0,
                outer_gap_logical_px: 0,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    let fp = HandleFingerprint { hwnd: 402, pid: 40 };
    let initial = Rect::new(300, 200, 400, 300);
    ctrl.backend_mut().register(fp, initial);
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(initial),
        },
        0,
    )
    .unwrap();
    ctrl.poll_settle_checks(500);

    // Simulate an app that clamps keyboard resize to width 370 (while model asks for 350).
    let clamped = Rect::new(325, 200, 370, 300);
    ctrl.backend_mut()
        .windows
        .get_mut(&fp.hwnd)
        .unwrap()
        .refuse_resize_override = Some(clamped);
    ctrl.execute_command(
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: -5,
        },
        1_000_000_000,
    )
    .unwrap();
    let retry = ctrl.poll_settle_checks(1_000 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(retry.as_slice(), [SettleAction::Corrected { .. }]));
    let reconcile = ctrl.poll_settle_checks(1_000 + 2 * NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        reconcile.as_slice(),
        [SettleAction::FloatAdjusted {
            window: WindowId(1)
        }]
    ));
    let mut visible = Vec::new();
    ctrl.model().collect_visible_placements(&mut visible);
    assert_eq!(visible[0].rect, clamped);

    // A spontaneous LateAppResize on an idle float stays skipped and does not snap the app back.
    let self_resized = Rect::new(310, 190, 420, 340);
    let w = ctrl.backend_mut().windows.get_mut(&fp.hwnd).unwrap();
    w.refuse_resize_override = None;
    w.bounds = self_resized;
    let calls_before = w.set_bounds_calls;
    ctrl.handle_external_event(
        ExternalWindowEvent::LateAppResize {
            window: WindowId(1),
        },
        2_000,
    );
    let idle = ctrl.poll_settle_checks(2_000 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        idle.as_slice(),
        [SettleAction::SkippedMode {
            window: WindowId(1)
        }]
    ));
    assert_eq!(ctrl.backend().windows[&fp.hwnd].bounds, self_resized);
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_bounds_calls,
        calls_before
    );

    // Same-monitor pure move on a fixed-size float uses set_float_bounds (SWP_NOSIZE) on both
    // initial placement and bounded retry.
    ctrl.backend_mut().fixed_size = true;
    ctrl.backend_mut().windows.get_mut(&fp.hwnd).unwrap().bounds = clamped;
    let float_calls_before = ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls;
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Right,
        },
        3_000_000_000,
    )
    .unwrap();
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls,
        float_calls_before + 1
    );
    ctrl.backend_mut()
        .windows
        .get_mut(&fp.hwnd)
        .unwrap()
        .bounds
        .x -= 10;
    let move_retry = ctrl.poll_settle_checks(3_000 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        move_retry.as_slice(),
        [SettleAction::Corrected { .. }]
    ));
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls,
        float_calls_before + 2
    );
}

#[test]
fn fixed_size_float_restores_dimensions_when_exiting_manager_fullscreen() {
    let mut ctrl = Controller::new(
        WorkspaceModel::new(
            vec![MonitorSpec {
                id: "m0".into(),
                monitor_rect: Rect::new(0, 0, 1000, 800),
                work_rect: Rect::new(0, 0, 1000, 800),
                dpi: 96,
                inner_gap_logical_px: 0,
                outer_gap_logical_px: 0,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    ctrl.backend_mut().fixed_size = true;
    let fp = HandleFingerprint { hwnd: 403, pid: 40 };
    let initial = Rect::new(200, 150, 400, 300);
    ctrl.backend_mut().register(fp, initial);
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(initial),
        },
        0,
    )
    .unwrap();
    ctrl.execute_command(ManagerCommand::ToggleFullscreen, 1_000_000_000)
        .unwrap();
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].bounds,
        Rect::new(0, 0, 1000, 800)
    );
    let float_calls_before = ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls;
    let exited = ctrl
        .execute_command(ManagerCommand::ToggleFullscreen, 2_000_000_000)
        .unwrap();
    let expected = exited.after[0].rect;
    assert!(expected.width < 1000 && expected.height < 800);
    assert_eq!(ctrl.backend().windows[&fp.hwnd].bounds, expected);
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls,
        float_calls_before
    );
}

#[test]
fn maximized_floating_window_unmaximizes_on_keyboard_move_and_resize() {
    use motionwm::layout::Direction;

    let mut ctrl = Controller::new(
        WorkspaceModel::new(
            vec![MonitorSpec {
                id: "m0".into(),
                monitor_rect: Rect::new(0, 0, 1000, 800),
                work_rect: Rect::new(0, 0, 1000, 800),
                dpi: 96,
                inner_gap_logical_px: 0,
                outer_gap_logical_px: 0,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    let fp = HandleFingerprint { hwnd: 404, pid: 40 };
    let initial = Rect::new(250, 200, 400, 300);
    ctrl.backend_mut().register(fp, initial);
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(initial),
        },
        0,
    )
    .unwrap();
    ctrl.poll_settle_checks(500);

    // Maximized float moved via keyboard must restore via set_bounds (not set_float_bounds).
    ctrl.backend_mut()
        .windows
        .get_mut(&fp.hwnd)
        .unwrap()
        .maximized = true;
    let float_calls_before = ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls;
    ctrl.execute_command(
        ManagerCommand::MoveDirection {
            direction: Direction::Right,
        },
        1_000_000_000,
    )
    .unwrap();
    assert!(!ctrl.backend().windows[&fp.hwnd].maximized);
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].bounds,
        Rect::new(300, 200, 400, 300)
    );
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_float_bounds_calls,
        float_calls_before
    );
    let settle_move = ctrl.poll_settle_checks(1_000 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        settle_move.as_slice(),
        [SettleAction::Matched {
            window: WindowId(1)
        }]
    ));

    // Maximized float resized via keyboard also restores via set_bounds and settles.
    ctrl.backend_mut()
        .windows
        .get_mut(&fp.hwnd)
        .unwrap()
        .maximized = true;
    ctrl.execute_command(
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 10,
        },
        2_000_000_000,
    )
    .unwrap();
    assert!(!ctrl.backend().windows[&fp.hwnd].maximized);
    assert_eq!(ctrl.backend().windows[&fp.hwnd].bounds.width, 500);
    let settle_resize = ctrl.poll_settle_checks(2_000 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        settle_resize.as_slice(),
        [SettleAction::Matched {
            window: WindowId(1)
        }]
    ));
}

#[test]
fn floating_resize_refreshes_minimum_after_mixed_dpi_transfer() {
    use motionwm::layout::Direction;

    let mut ctrl = Controller::new(
        WorkspaceModel::new(
            vec![
                MonitorSpec {
                    id: "low_dpi".into(),
                    monitor_rect: Rect::new(0, 0, 1000, 800),
                    work_rect: Rect::new(0, 0, 1000, 800),
                    dpi: 96,
                    inner_gap_logical_px: 0,
                    outer_gap_logical_px: 0,
                    initial_workspace: 1,
                },
                MonitorSpec {
                    id: "high_dpi".into(),
                    monitor_rect: Rect::new(1000, 0, 2000, 1600),
                    work_rect: Rect::new(1000, 0, 2000, 1600),
                    dpi: 192,
                    inner_gap_logical_px: 0,
                    outer_gap_logical_px: 0,
                    initial_workspace: 1,
                },
            ],
            0,
        )
        .unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    let fp = HandleFingerprint { hwnd: 405, pid: 40 };
    let initial = Rect::new(150, 100, 700, 500);
    ctrl.backend_mut().register(fp, initial);
    ctrl.backend_mut().minimums.insert(fp.hwnd, (300, 200));
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(initial),
        },
        0,
    )
    .unwrap();

    // Cache the 96-DPI minimum on monitor 0.
    ctrl.execute_command(
        ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: -5,
        },
        1_000_000_000,
    )
    .unwrap();
    assert_eq!(
        ctrl.model().window(WindowId(1)).unwrap().min_size,
        Some((300, 200))
    );

    // Transfer to the 192-DPI monitor; cached physical minimum must be invalidated.
    ctrl.execute_command(
        ManagerCommand::SwapDirection {
            direction: Direction::Right,
        },
        2_000_000_000,
    )
    .unwrap();
    assert_eq!(ctrl.model().window(WindowId(1)).unwrap().monitor, 1);
    assert_eq!(ctrl.model().window(WindowId(1)).unwrap().min_size, None);

    // Backend now reports the scaled 192-DPI minimum (600x400); shrinking enforces 600, not 300.
    ctrl.backend_mut().minimums.insert(fp.hwnd, (600, 400));
    let resized = ctrl
        .execute_command(
            ManagerCommand::Resize {
                axis: ResizeAxis::Width,
                delta_percent: -10,
            },
            3_000_000_000,
        )
        .unwrap();
    assert_eq!(
        ctrl.model().window(WindowId(1)).unwrap().min_size,
        Some((600, 400))
    );
    assert_eq!(resized.after[0].rect.width, 600);
}

#[test]
fn settle_skips_correction_when_app_enters_native_fullscreen_after_exit_clears() {
    let mut ctrl = Controller::new(
        WorkspaceModel::new(
            vec![MonitorSpec {
                id: "m0".into(),
                monitor_rect: Rect::new(0, 0, 1000, 800),
                work_rect: Rect::new(0, 0, 1000, 760),
                dpi: 96,
                inner_gap_logical_px: 0,
                outer_gap_logical_px: 0,
                initial_workspace: 1,
            }],
            0,
        )
        .unwrap(),
        MockBackend::default(),
        RecoveryJournal::in_memory(),
    );
    let fp = HandleFingerprint { hwnd: 406, pid: 40 };
    let initial = Rect::new(150, 100, 600, 400);
    ctrl.backend_mut().register(fp, initial);
    ctrl.execute_command(
        ManagerCommand::OpenWindow {
            window: WindowId(1),
            handle: Some(fp),
            monitor: Some(0),
            workspace: Some(1),
            floating: Some(initial),
        },
        0,
    )
    .unwrap();
    ctrl.poll_settle_checks(500);

    // Enter then exit manager fullscreen: settle marks `exiting_fullscreen = true`.
    ctrl.execute_command(ManagerCommand::ToggleFullscreen, 1_000_000_000)
        .unwrap();
    ctrl.execute_command(ManagerCommand::ToggleFullscreen, 2_000_000_000)
        .unwrap();
    assert!(ctrl.is_exiting_fullscreen(WindowId(1)));

    // Once the native frame shrinks out of fullscreen, LocationChanged clears the flag;
    // if the app then enters genuine F11 native fullscreen before the settle check fires,
    // poll_settle_checks must skip rather than shrinking the app back.
    ctrl.clear_exiting_fullscreen(WindowId(1));
    assert!(!ctrl.is_exiting_fullscreen(WindowId(1)));
    let calls_before = ctrl.backend().windows[&fp.hwnd].set_bounds_calls;
    {
        let win = ctrl.backend_mut().windows.get_mut(&fp.hwnd).unwrap();
        win.bounds = Rect::new(0, 0, 1000, 800);
        win.fullscreen = true;
    }
    let actions = ctrl.poll_settle_checks(2_000 + NORMAL_SETTLE_DELAY_MS);
    assert!(matches!(
        actions.as_slice(),
        [SettleAction::SkippedMode {
            window: WindowId(1)
        }]
    ));
    assert_eq!(
        ctrl.backend().windows[&fp.hwnd].set_bounds_calls,
        calls_before
    );
}

#[test]
fn hide_inactive_workspace_windows_hides_normal_minimized_and_stacked_tabs_and_restores_on_return()
{
    let mut ctrl = controller();
    ctrl.set_hide_inactive_workspace_windows(true);

    // Monitor 0, workspace 4 (initial active): stacked pair (2 active, 1 hidden tab) + minimized window (3).
    // Monitor 1, workspace 4 (initial active): normal window (4) + minimized window (5) stay visible while monitor 0 switches.
    open(&mut ctrl, 1, 0, 0);
    open(&mut ctrl, 2, 0, 100_000_000);
    ctrl.execute_command(
        ManagerCommand::Stack(motionwm::layout::Direction::Left),
        200_000_000,
    )
    .unwrap();
    // Window 1 is hidden behind window 2 in the stack on active workspace 4: must stay shell-cloaked & visible in switchers.
    assert!(ctrl.backend().windows[&1].shell_cloaked);
    assert!(!ctrl.backend().windows[&1].switcher_hidden);
    assert!(!ctrl.backend().windows[&1].hidden);

    open(&mut ctrl, 3, 0, 300_000_000);
    ctrl.backend_mut().windows.get_mut(&3).unwrap().minimized = true;
    ctrl.execute_command(
        ManagerCommand::MinimizeWindow {
            window: WindowId(3),
        },
        350_000_000,
    )
    .unwrap();
    assert!(!ctrl.backend().windows[&3].switcher_hidden);

    // Open windows on monitor 1's active workspace 4.
    open(&mut ctrl, 4, 1, 400_000_000);
    open(&mut ctrl, 5, 1, 450_000_000);
    ctrl.backend_mut().windows.get_mut(&5).unwrap().minimized = true;
    ctrl.execute_command(
        ManagerCommand::MinimizeWindow {
            window: WindowId(5),
        },
        500_000_000,
    )
    .unwrap();

    // Switch monitor 0 to workspace 2.
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        },
        600_000_000,
    )
    .unwrap();

    // Monitor 0 workspace 4 windows (normal 2, stacked tab 1, minimized 3) are ALL hidden from switchers
    // while keeping WS_VISIBLE (hidden == false) so Overview DWM thumbnails stay live.
    for hwnd in [1, 2, 3] {
        let w = &ctrl.backend().windows[&hwnd];
        assert!(
            w.switcher_hidden,
            "window {hwnd} should be hidden from taskbar and Alt+Tab"
        );
        assert!(
            !w.hidden,
            "window {hwnd} must keep WS_VISIBLE so Overview thumbnails stay live"
        );
        if hwnd == 3 {
            assert!(w.minimized && !w.shell_cloaked);
        } else {
            assert!(w.shell_cloaked && w.owns_shell_cloak);
        }
        assert!(ctrl.recovery().contains(HandleFingerprint {
            hwnd,
            pid: hwnd as u32
        }));
    }
    // Monitor 1 active workspace 4 windows (normal 4 and minimized 5) stay untouched.
    assert!(
        !ctrl.backend().windows[&4].switcher_hidden && !ctrl.backend().windows[&4].shell_cloaked
    );
    assert!(
        !ctrl.backend().windows[&5].switcher_hidden && !ctrl.backend().windows[&5].shell_cloaked
    );

    // Switch monitor 0 back to workspace 4.
    ctrl.execute_command(
        ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 4,
        },
        700_000_000,
    )
    .unwrap();

    // Active tab (2) and minimized window (3) are revealed; stacked inactive tab (1) stays shell-cloaked in switchers.
    assert!(
        !ctrl.backend().windows[&2].switcher_hidden && !ctrl.backend().windows[&2].shell_cloaked
    );
    assert!(
        !ctrl.backend().windows[&3].switcher_hidden
            && !ctrl.backend().windows[&3].shell_cloaked
            && ctrl.backend().windows[&3].minimized
    );
    assert!(
        ctrl.backend().windows[&1].shell_cloaked && !ctrl.backend().windows[&1].switcher_hidden
    );
    assert!(
        !ctrl
            .recovery()
            .contains(HandleFingerprint { hwnd: 2, pid: 2 })
    );
    assert!(
        !ctrl
            .recovery()
            .contains(HandleFingerprint { hwnd: 3, pid: 3 })
    );
    assert!(
        ctrl.recovery()
            .contains(HandleFingerprint { hwnd: 1, pid: 1 })
    );
}

#[test]
fn sync_inactive_window_hiding_toggles_between_cloak_and_hide_live_and_recovery_restores_all() {
    let mut ctrl = controller();
    open(&mut ctrl, 1, 1, 0);
    open(&mut ctrl, 2, 1, 100_000_000);
    ctrl.backend_mut().windows.get_mut(&2).unwrap().minimized = true;
    ctrl.execute_command(
        ManagerCommand::MinimizeWindow {
            window: WindowId(2),
        },
        150_000_000,
    )
    .unwrap();

    // Switch to workspace 2 while option is OFF: window 1 is shell-cloaked, minimized 2 stays visible on taskbar.
    ctrl.execute_command(switch(2), 200_000_000).unwrap();
    assert!(
        ctrl.backend().windows[&1].shell_cloaked && !ctrl.backend().windows[&1].switcher_hidden
    );
    assert!(!ctrl.backend().windows[&2].switcher_hidden);

    // Live-enable hide_inactive_workspace_windows: 1 stays shell-cloaked + switcher-hidden, minimized 2 hides from switchers.
    ctrl.set_hide_inactive_workspace_windows(true);
    ctrl.sync_inactive_window_hiding(300);
    assert!(
        ctrl.backend().windows[&1].shell_cloaked
            && ctrl.backend().windows[&1].switcher_hidden
            && !ctrl.backend().windows[&1].hidden
    );
    assert!(
        ctrl.backend().windows[&2].switcher_hidden
            && ctrl.backend().windows[&2].minimized
            && !ctrl.backend().windows[&2].hidden
    );
    assert!(
        ctrl.recovery()
            .contains(HandleFingerprint { hwnd: 2, pid: 2 })
    );

    // Live-disable hide_inactive_workspace_windows: 1 returns to switchers (still cloaked), minimized 2 returns to taskbar.
    ctrl.set_hide_inactive_workspace_windows(false);
    ctrl.sync_inactive_window_hiding(400);
    assert!(
        ctrl.backend().windows[&1].shell_cloaked && !ctrl.backend().windows[&1].switcher_hidden
    );
    assert!(!ctrl.backend().windows[&2].switcher_hidden && ctrl.backend().windows[&2].minimized);
    assert!(
        !ctrl
            .recovery()
            .contains(HandleFingerprint { hwnd: 2, pid: 2 })
    );

    // Re-enable and verify emergency recovery restores both normal and minimized windows.
    ctrl.set_hide_inactive_workspace_windows(true);
    ctrl.sync_inactive_window_hiding(500);
    assert!(
        ctrl.backend().windows[&1].switcher_hidden && ctrl.backend().windows[&2].switcher_hidden
    );
    let report = ctrl.recover_windows();
    assert_eq!(report.restored, 2);
    assert!(
        !ctrl.backend().windows[&1].switcher_hidden
            && !ctrl.backend().windows[&1].shell_cloaked
            && !ctrl.backend().windows[&2].switcher_hidden
    );
    assert!(ctrl.backend().windows[&2].minimized);
}

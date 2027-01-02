//! The overview: all workspaces of every display at once, smaller.
//!
//! Below it, the desktop stays as it is, and every command works as usual. Only their motions
//! are off, because nobody would see them. The overview shows what they have changed, and in
//! the end it comes back to the workspace that the display shows by then.

use super::*;
use crate::config::MotionSection;
use crate::render::compositor::scene::{Board, Held, Hit, Pane};
use crate::win32::load::is_click;
use crate::win32::overview_window::{Press, Touch, take_touches};

/// How long it takes to get there, and back again.
const ZOOM: Duration = Duration::from_millis(260);
/// How long the workspaces and the windows on them move after a command.
const MOVE: Duration = Duration::from_millis(200);
/// How often to look for windows that have changed on their own.
const LOOK: Duration = Duration::from_millis(100);
/// Windows does not tell when a picture of it has got a new frame.
const FRAME_MS: u32 = 8;

/// How long to ignore transient OS foreground handoffs after a window closes in overview.
const CLOSE_GRACE: Duration = Duration::from_millis(600);

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) enum OverviewExit {
    /// User explicitly activated a window or workspace from overview (click or jump label).
    Activate,
    /// User dismissed overview via Enter, Esc, ToggleOverview, or clicking empty background.
    Dismiss,
    /// Overview stepped aside for an external app, newly opened window, or app switcher.
    Yield,
}

/// Where the pointer goes when leaving workspace overview with `mouse_follows_focus` enabled.
/// Explicit activation (click / jump) always recenters onto the focused window's full-size rect;
/// dismissal (Enter / Esc / ToggleOverview) recenters only if focus or placement changed while
/// in overview; yielding to an external app or switcher never steals the pointer.
pub(super) fn overview_exit_cursor_target(
    follow: CursorFollow,
    exit: OverviewExit,
    entered_focus: Option<WindowId>,
    entered_place: Option<Rect>,
    current_focus: Option<WindowId>,
    current_place: Option<Rect>,
) -> Option<(i32, i32)> {
    if !follow.mouse_follows_focus || follow.mouse_pressed || follow.paused {
        return None;
    }
    let should_recenter = match exit {
        OverviewExit::Activate => true,
        OverviewExit::Dismiss => current_focus != entered_focus || current_place != entered_place,
        OverviewExit::Yield => false,
    };
    if !should_recenter {
        return None;
    }
    let _ = current_focus?;
    let rect = current_place?;
    Some((
        (rect.center_x_2x() / 2) as i32,
        (rect.center_y_2x() / 2) as i32,
    ))
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
enum Phase {
    #[default]
    Closed,
    Open,
    /// It comes back to the display.
    Closing,
    /// It looks like the display and fades away.
    Back,
}

#[derive(Default)]
pub(super) struct Overview {
    phase: Phase,
    /// Where the mouse button went down, on the desktop and among the workspaces.
    pressed: Option<((i32, i32), Hit)>,
    /// The window that the mouse takes along.
    held: Option<Held>,
    looked_at: Option<Instant>,
    /// Focused window and placement when overview opened.
    entered_focus: Option<WindowId>,
    entered_place: Option<Rect>,
    /// Suppresses accidental overview exits from Windows' foreground handoff while a window
    /// closes inside overview.
    closing_grace_until: Option<Instant>,
    /// Most recently unmanaged HWND while overview is open, so a momentarily stale foreground
    /// handle for that closing window is not mistaken for an external unmanaged app.
    last_unmanaged_hwnd: Option<isize>,
}

impl Overview {
    pub(super) fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    pub(super) fn note_closing(&mut self) {
        self.closing_grace_until = Some(Instant::now() + CLOSE_GRACE);
    }

    pub(super) fn note_unmanaged(&mut self, hwnd: isize) {
        self.last_unmanaged_hwnd = Some(hwnd);
        self.note_closing();
    }

    pub(super) fn is_last_unmanaged(&self, hwnd: isize) -> bool {
        self.last_unmanaged_hwnd == Some(hwnd)
    }

    pub(super) fn is_closing_grace_active(&self) -> bool {
        self.closing_grace_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub(super) fn forget_held(&mut self, window: WindowId) {
        if self.held.is_some_and(|held| held.pane.window == window) {
            self.held = None;
        }
    }

    /// Whether it still covers the displays.
    pub(super) fn is_shown(&self) -> bool {
        self.phase != Phase::Closed
    }

    /// Whether one would see it if a window came in front of it for a moment.
    pub(super) fn is_in_use(&self) -> bool {
        matches!(self.phase, Phase::Open | Phase::Closing)
    }

    /// Whether a mouse button is down on it.
    pub(super) fn is_touched(&self) -> bool {
        self.pressed.is_some() || self.held.is_some()
    }

    /// Windows does not remember for long when a motion has begun.
    pub(super) fn wait_ms(&self, wait_ms: u32, is_unseen: bool) -> u32 {
        match self.phase {
            Phase::Closed => wait_ms,
            Phase::Open if !is_unseen => wait_ms.min(LOOK.as_millis() as u32),
            _ => wait_ms.min(FRAME_MS),
        }
    }
}

const fn ns(duration: Duration) -> u64 {
    duration.as_nanos() as u64
}

impl LiveSession {
    /// All workspaces with their windows.
    pub(super) fn boards(&self) -> Vec<Board> {
        let model = self.controller.model();
        let backend = self.controller.backend();
        let is_there = |window| {
            let handle = model.window(window).and_then(|w| w.handle);
            handle.is_some_and(|handle| backend.is_window_valid(handle))
        };
        let held = self.overview.held;
        let held = held.filter(|held| is_there(held.pane.window));
        let mut places = Vec::new();
        let mut panes_of = |monitor, workspace| {
            model.collect_all_places(monitor, workspace, &mut places);
            let is_held = |window| held.is_some_and(|held| held.pane.window == window);
            let panes = places
                .iter()
                .filter(|p| !is_held(p.window) && is_there(p.window));
            let panes = panes.filter_map(|place| {
                Some(Pane {
                    window: place.window,
                    hwnd: *self.windows.hwnd_by_win.get(&place.window)?,
                    place: place.rect,
                    floats: model.is_on_top(place.window),
                })
            });
            panes.collect()
        };
        let boards = (0..model.monitor_count()).filter_map(|monitor| {
            let count = model.open_workspace_count(monitor) as u8;
            let spec = model.monitor_spec(monitor)?;
            let area = spec.work_rect;
            let dpi_x = spec.dpi;
            let show_names = self.config.overview.show_workspace_names;
            let workspace_names = if show_names {
                (1..=count)
                    .map(|n| {
                        model
                            .workspace_name(monitor, n)
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned)
                    })
                    .collect()
            } else {
                vec![None; usize::from(count)]
            };
            let card_pad_world = crate::render::compositor::scene::overview_card_pad_world(
                dpi_x,
                self.config.overview.workspace_padding,
            );
            let label_gap_world = if show_names {
                crate::render::compositor::scene::overview_label_gap_world(dpi_x)
            } else {
                0
            };
            Some(Board {
                area,
                axis: model.overview_axis(monitor),
                active: usize::from(model.active_workspace(monitor)?) - 1,
                workspaces: (1..=count).map(|n| panes_of(monitor, n)).collect(),
                workspace_names,
                card_pad_world,
                label_gap_world,
                focused: match held {
                    Some(held) => Some(held.pane.window),
                    None => model
                        .focused_window()
                        .filter(|_| model.focused_monitor() == monitor),
                },
                held,
            })
        });
        boards.collect()
    }

    pub(super) fn toggle_overview(&mut self, now_ns: u64) {
        if self.overview.is_open() {
            self.leave_overview_for(OverviewExit::Dismiss);
        } else {
            self.enter_overview(now_ns);
        }
    }

    fn enter_overview(&mut self, now_ns: u64) {
        let model = self.controller.model();
        if model.is_paused() || model.dragging_window().is_some() {
            return;
        }
        // Windows keeps the keys of an administrator's window from us. That would get them
        // below the overview, where nobody sees it.
        let foreground = self.controller.backend().foreground_hwnd();
        let foreground = foreground.and_then(Win32Backend::current_pid);
        if foreground.is_some_and(Win32Backend::is_out_of_reach) {
            return;
        }
        if !self.overview.is_shown() {
            self.cancel_jump();
            self.cancel_switcher();
            self.end_drags(now_ns);
            self.clear_hover_highlight(now_ns / 1_000_000);
            self.stop_motion();
        }
        let boards = self.boards();
        if !self.renderer.open_overview(&boards, ns(ZOOM)) {
            return;
        }
        self.overview.phase = Phase::Open;
        self.overview.entered_focus = self.controller.model().focused_window();
        self.overview.entered_place =
            focused_place(self.controller.model(), self.overview.entered_focus);
        self.overview.closing_grace_until = None;
        self.overview.last_unmanaged_hwnd = None;
        self.lower_floats();
        let _ = take_touches();
        self.controller.set_motion(MotionSection {
            enabled: false,
            ..self.config.motion
        });
        KeyboardHookGuard::set_in_overview(true);
        self.sync_overview_jump(false);
    }

    pub(super) fn leave_overview_for(&mut self, exit: OverviewExit) {
        if !self.overview.is_open() {
            return;
        }
        let entered_focus = self.overview.entered_focus;
        let entered_place = self.overview.entered_place;
        self.cancel_jump();
        self.overview.pressed = None;
        self.overview.held = None;
        self.overview.closing_grace_until = None;
        self.overview.last_unmanaged_hwnd = None;
        self.follow_overview();
        self.renderer.close_overview(ns(ZOOM));
        self.overview.phase = Phase::Closing;
        KeyboardHookGuard::set_in_overview(false);

        let current_focus = self.controller.model().focused_window();
        if matches!(exit, OverviewExit::Activate | OverviewExit::Dismiss)
            && !self.controller.model().is_paused()
            && let Some(id) = current_focus
            && let Some(&target_hwnd) = self.windows.hwnd_by_win.get(&id)
            && self.controller.backend().foreground_hwnd() != Some(target_hwnd)
        {
            let now_ms = self.origin.elapsed().as_millis() as u64;
            let _ = self.controller.request_focus(id, now_ms);
            self.focus.pending = Some(PendingFocus::new(Some(target_hwnd), Some(id), now_ms));
            let current_fg = self.controller.backend().foreground_hwnd();
            self.set_last_foreground(current_fg);
        }
        let current_place = focused_place(self.controller.model(), current_focus);
        if let Some((x, y)) = overview_exit_cursor_target(
            CursorFollow {
                mouse_follows_focus: self.config.layout.mouse_follows_focus,
                mouse_pressed: mouse_pressed(),
                paused: self.controller.model().is_paused(),
                overview_shown: false,
            },
            exit,
            entered_focus,
            entered_place,
            current_focus,
            current_place,
        ) {
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y) };
            let _ = take_mouse_moved();
            self.focus.hover.clear();
            self.focus.hover_dirty = false;
        }
    }

    /// Returns a focused/last-foreground managed HWND that is already destroyed so
    /// `sync_foreground` can unmanage it cleanly without mistaking Windows' teardown
    /// foreground handoff for an external app activation. Live hidden windows stay on
    /// the normal `HIDE_GRACE_MS` debounce path.
    pub(super) fn overview_closed_focused_hwnd(&self) -> Option<isize> {
        let mut candidates = [None; 2];
        let mut len = 0;
        if let Some(id) = self.controller.model().focused_window()
            && let Some(&hwnd) = self.windows.hwnd_by_win.get(&id)
        {
            candidates[len] = Some(hwnd);
            len += 1;
        }
        if let Some(hwnd) = self.focus.last_foreground
            && candidates[..len] != [Some(hwnd)]
        {
            candidates[len] = Some(hwnd);
            len += 1;
        }
        candidates[..len].iter().flatten().copied().find(|&hwnd| {
            self.windows
                .by_hwnd
                .get(&hwnd)
                .is_some_and(|meta| !self.controller.backend().is_window_valid(meta.fingerprint))
        })
    }

    /// Another window has come to the front, and that was no command. Its user cannot see it
    /// below the overview or navigation overlays.
    pub(super) fn make_way_for(&mut self, foreground: Option<isize>) {
        // This is also the case on an empty workspace.
        if self.controller.backend().is_keyboard_lost() {
            return;
        }
        let direct_managed =
            foreground.is_some_and(|hwnd| self.windows.by_hwnd.contains_key(&hwnd));
        let app = foreground.map(Win32Backend::root_owner);
        let app = app.and_then(|hwnd| self.windows.by_hwnd.get(&hwnd));
        let focused = self.controller.model().focused_window();
        let owned_dialog_during_close =
            self.overview.is_closing_grace_active() && app.is_some() && !direct_managed;
        if owned_dialog_during_close || app.is_none_or(|app| focused != Some(app.window_id)) {
            if self.overview.is_open()
                && !(self.overview.is_closing_grace_active()
                    && (direct_managed
                        || foreground.is_some_and(crate::win32::taskbar::is_taskbar_window)))
            {
                self.leave_overview_for(OverviewExit::Yield);
            }
            if self.jump.is_desktop_active() {
                self.cancel_jump();
            }
            if self.switcher.is_open() {
                self.cancel_switcher();
            }
        }
    }

    /// What a command stands for while one sees all workspaces: an arrow goes on to the next
    /// one if no window lies there. After the last one comes nothing.
    pub(super) fn in_overview(&self, command: ManagerCommand) -> Option<ManagerCommand> {
        let model = self.controller.model();
        let is_open = self.overview.is_open();
        let to = |monitor: Option<usize>, forward| {
            let monitor = monitor.unwrap_or_else(|| model.focused_monitor());
            Some((Some(monitor), model.next_in_overview(monitor, forward)?))
        };
        match command {
            ManagerCommand::FocusDirection { direction }
                if is_open && model.sees_workspace_next(direction) =>
            {
                // Without one, the next display may lie there.
                let next = to(None, direction.along().1);
                Some(next.map_or(command, |(monitor, workspace)| {
                    ManagerCommand::SwitchWorkspace { monitor, workspace }
                }))
            }
            ManagerCommand::StepWorkspace {
                monitor,
                forward,
                takes_window,
            } if is_open => {
                let (monitor, workspace) = to(monitor, forward)?;
                Some(if takes_window {
                    ManagerCommand::MoveAndFollow {
                        window: None,
                        monitor,
                        workspace,
                    }
                } else {
                    ManagerCommand::SwitchWorkspace { monitor, workspace }
                })
            }
            ManagerCommand::SendStepWorkspace { monitor, forward } if is_open => {
                let (monitor, workspace) = to(monitor, forward)?;
                Some(ManagerCommand::SendToWorkspace { monitor, workspace })
            }
            _ => Some(command),
        }
    }

    /// Takes it away at once.
    pub(super) fn end_overview(&mut self) {
        if self.overview.is_shown() {
            self.renderer.drop_overview();
            self.overview_is_gone();
        }
    }

    fn overview_is_gone(&mut self) {
        self.cancel_jump();
        self.overview = Overview::default();
        self.check_floats(self.origin.elapsed().as_millis() as u64);
        self.controller.set_motion(self.config.motion);
        KeyboardHookGuard::set_in_overview(false);
    }

    /// Shows what is on the workspaces now.
    pub(super) fn follow_overview(&mut self) {
        if self.overview.is_shown() {
            let boards = self.boards();
            self.renderer.follow_overview(&boards, ns(MOVE));
            self.overview.looked_at = Some(Instant::now());
        }
    }

    /// Every turn of the loop.
    pub(super) fn run_overview(&mut self, now_ns: u64) {
        if !self.overview.is_shown() {
            return;
        }
        if KeyboardHookGuard::has_left_overview() {
            self.leave_overview_for(OverviewExit::Dismiss);
        }
        for touch in take_touches() {
            self.touch_overview(touch, now_ns);
        }
        let is_due = |at: Instant| at.elapsed() >= LOOK;
        if self.overview.looked_at.is_none_or(is_due) {
            self.follow_overview();
        }
        let is_there = self.renderer.tick_overview();
        if self.overview.phase == Phase::Closing && self.renderer.is_overview_back() {
            self.overview.phase = Phase::Back;
            self.check_floats(now_ns / 1_000_000);
        }
        if self.overview.is_open() {
            self.sync_overview_jump(false);
        }
        if !is_there {
            self.overview_is_gone();
        }
    }

    /// Windows puts a window in front that gets the focus, and one that is always on top would
    /// come in front of the overview. So they are normal windows for now.
    fn lower_floats(&mut self) {
        let model = self.controller.model();
        let floats = model.all_windows().filter(|w| model.is_on_top(w.id));
        let floats: Vec<_> = floats.filter_map(|w| w.handle).collect();
        for float in floats {
            self.controller.backend_mut().lower(float);
        }
    }

    /// The left button of the mouse. A click goes to a window or a workspace. A window follows
    /// the mouse to another place, also on another workspace or display.
    pub(super) fn touch_overview(&mut self, touch: Touch, now_ns: u64) {
        if !self.overview.is_open() {
            return;
        }
        match touch.press {
            Press::Down => {
                let hit = self.renderer.hit_overview(touch.at);
                self.overview.pressed = hit.map(|hit| (touch.at, hit));
            }
            Press::Held => {
                let begins = self.overview.held.is_none();
                if begins && let Some((from, hit)) = self.overview.pressed {
                    self.overview.held = (!is_click(from, touch.at))
                        .then(|| self.pick_up(hit))
                        .flatten();
                }
                if let Some(held) = &mut self.overview.held {
                    held.at = touch.at;
                    self.follow_overview();
                }
            }
            Press::Lost => {
                self.overview.pressed = None;
                if self.overview.held.take().is_some() {
                    self.follow_overview();
                }
            }
            Press::Up => {
                let pressed = self.overview.pressed.take();
                if let Some(held) = self.overview.held.take() {
                    self.drop_held(held, touch.at, now_ns);
                } else if let Some((_, hit)) = pressed {
                    self.choose(hit, now_ns);
                }
            }
        }
    }

    /// The window at this place, if there is one that the mouse can take along.
    fn pick_up(&self, hit: Hit) -> Option<Held> {
        let window = hit.window?;
        let boards = self.boards();
        let mut panes = boards.iter().flat_map(|b| b.workspaces.iter().flatten());
        let pane = *panes.find(|pane| pane.window == window)?;
        let (grip, at) = (hit.grip, hit.at);
        Some(Held { pane, grip, at })
    }

    fn drop_held(&mut self, held: Held, at: (i32, i32), now_ns: u64) {
        let hit = self.renderer.hit_overview(at);
        if let Some(hit) = hit
            && let Some(workspace) = hit.workspace
            && let Some(monitor) = self.display_at(hit)
        {
            let ctrl_down = unsafe {
                windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(i32::from(
                    crate::input::vk::CTRL,
                )) < 0
            };
            let same_monitor = self
                .controller
                .model()
                .window(held.pane.window)
                .is_some_and(|w| w.monitor == monitor);
            let command =
                if ctrl_down && same_monitor && self.controller.model().is_tag_mode(monitor) {
                    ManagerCommand::ToggleWindowTag {
                        window: Some(held.pane.window),
                        tag: workspace as u8 + 1,
                    }
                } else {
                    ManagerCommand::DropOnWorkspace {
                        window: held.pane.window,
                        monitor,
                        workspace: workspace as u8 + 1,
                        at: hit.at,
                        corner: (hit.at.0 - held.grip.0, hit.at.1 - held.grip.1),
                    }
                };
            self.execute_and_animate(command, now_ns);
        }
        // Where the others are, or back to its old place.
        self.follow_overview();
    }

    fn display_at(&self, hit: Hit) -> Option<usize> {
        let model = self.controller.model();
        let is_here = |i: &usize| {
            let spec = model.monitor_spec(*i);
            spec.is_some_and(|spec| spec.work_rect == hit.area)
        };
        (0..model.monitor_count()).find(is_here)
    }

    /// Goes to what the user has clicked on.
    fn choose(&mut self, hit: Hit, now_ns: u64) {
        let monitor = self.display_at(hit);
        let command = match (hit.window, hit.workspace) {
            (Some(window), _) => Some(ManagerCommand::FocusWindow { window }),
            (None, Some(workspace)) => Some(ManagerCommand::SwitchWorkspace {
                monitor,
                workspace: workspace as u8 + 1,
            }),
            (None, None) => None,
        };
        let exit = if let Some(command) = command
            && self.execute_and_animate(command, now_ns)
        {
            OverviewExit::Activate
        } else {
            OverviewExit::Dismiss
        };
        self.leave_overview_for(exit);
    }
}

#[cfg(test)]
mod tests {
    use super::test_session::*;
    use super::*;
    use crate::layout::Direction;

    fn desk(test: i32, windows: usize) -> (LiveSession, Vec<App>) {
        let mut session = far_session(test);
        let area = session.area();
        let apps = (0..windows).map(|_| App::normal(Rect::new(area.x, area.y, 420, 260)));
        let apps: Vec<_> = apps.collect();
        for app in &apps {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        (session, apps)
    }

    #[test]
    fn an_arrow_goes_on_to_the_next_workspace_only_in_the_overview() {
        let (mut session, _apps) = desk(12, 2);
        let arrow = |direction| ManagerCommand::FocusDirection { direction };
        let step = |forward, takes_window| ManagerCommand::StepWorkspace {
            monitor: None,
            forward,
            takes_window,
        };
        let to = |workspace| ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace,
        };
        for command in [arrow(Direction::Right), step(false, false)] {
            assert_eq!(session.in_overview(command), Some(command));
        }
        session.overview.phase = Phase::Open;
        let ask = |session: &LiveSession, command| session.in_overview(command);
        // The second window has the focus. The first one is to the left of it.
        let left = arrow(Direction::Left);
        assert_eq!(ask(&session, left), Some(left));
        assert_eq!(ask(&session, arrow(Direction::Right)), Some(to(2)));
        assert_eq!(
            ask(&session, arrow(Direction::Up)),
            Some(arrow(Direction::Up))
        );
        assert_eq!(ask(&session, step(true, false)), Some(to(2)));
        assert_eq!(
            ask(&session, step(true, true)),
            Some(ManagerCommand::MoveAndFollow {
                window: None,
                monitor: Some(0),
                workspace: 2,
            })
        );
        // There is nothing before the first one, and the next display can lie there.
        assert_eq!(ask(&session, step(false, false)), None);
        let now = session.now();
        session.execute_and_animate(left, now);
        assert_eq!(ask(&session, left), Some(left));
        session.overview.phase = Phase::Closed;
    }

    #[test]
    fn it_makes_way_for_another_app_that_comes_to_the_front() {
        let (mut session, apps) = desk(13, 2);
        let stranger = App::normal(apps[0].rect());
        for (hwnd, stays) in [
            // The focused window, and the one before it.
            (Some(apps[1].id()), true),
            (Some(apps[0].id()), false),
            (Some(stranger.id()), false),
        ] {
            session.overview.phase = Phase::Open;
            session.make_way_for(hwnd);
            // Nobody has the keyboard in some places where these tests run.
            let is_lost = session.controller.backend().is_keyboard_lost();
            assert_eq!(session.overview.is_open(), stays || is_lost, "{hwnd:?}");
        }
        // It is gone as soon as the renderer has nothing to show.
        session.overview.phase = Phase::Closing;
        let now = session.now();
        session.run_overview(now);
        assert!(!session.overview.is_shown());
    }

    #[test]
    fn the_main_loop_sleeps_while_floats_wait_below_it() {
        let (mut session, _apps) = desk(15, 1);
        session.check_floats(5);
        assert_eq!(session.float_wait_ms(5, 100), 0);
        session.overview.phase = Phase::Open;
        assert_eq!(session.float_wait_ms(5, 100), 100);
        session.overview.phase = Phase::Closed;
    }

    #[test]
    fn nothing_opens_during_a_pause() {
        let (mut session, _apps) = desk(14, 1);
        let now = session.now();
        session.execute_and_animate(ManagerCommand::TogglePause, now);
        session.toggle_overview(now);
        assert!(!session.overview.is_shown());
    }

    #[test]
    fn overview_exit_recenters_cursor_when_activated_or_changed() {
        let follow = CursorFollow {
            mouse_follows_focus: true,
            mouse_pressed: false,
            paused: false,
            overview_shown: false,
        };
        let r1 = Rect::new(0, 0, 800, 600);
        let r2 = Rect::new(800, 0, 800, 600);
        let center = |r: Rect| ((r.center_x_2x() / 2) as i32, (r.center_y_2x() / 2) as i32);

        // Explicit click/jump activation recenters even if the same window stayed focused
        // (because the mouse clicked a scaled overview thumbnail).
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Activate,
                Some(WindowId(1)),
                Some(r1),
                Some(WindowId(1)),
                Some(r1),
            ),
            Some(center(r1))
        );
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Activate,
                Some(WindowId(1)),
                Some(r1),
                Some(WindowId(2)),
                Some(r2),
            ),
            Some(center(r2))
        );
        // Empty workspace has no window to recenter onto.
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Activate,
                Some(WindowId(1)),
                Some(r1),
                None,
                None,
            ),
            None
        );

        // Dismissing (Enter / Esc / Win+O) recenters when focus or placement changed in overview,
        // and leaves the pointer alone on an unchanged cancel.
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Dismiss,
                Some(WindowId(1)),
                Some(r1),
                Some(WindowId(1)),
                Some(r1),
            ),
            None
        );
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Dismiss,
                Some(WindowId(1)),
                Some(r1),
                Some(WindowId(2)),
                Some(r2),
            ),
            Some(center(r2))
        );
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Dismiss,
                Some(WindowId(1)),
                Some(r1),
                Some(WindowId(1)),
                Some(r2),
            ),
            Some(center(r2))
        );

        // Yielding to an external app / switcher never steals the pointer.
        assert_eq!(
            overview_exit_cursor_target(
                follow,
                OverviewExit::Yield,
                Some(WindowId(1)),
                Some(r1),
                Some(WindowId(2)),
                Some(r2),
            ),
            None
        );

        // Respects mouse_follows_focus = false, mouse_pressed, and paused.
        for blocked in [
            CursorFollow {
                mouse_follows_focus: false,
                ..follow
            },
            CursorFollow {
                mouse_pressed: true,
                ..follow
            },
            CursorFollow {
                paused: true,
                ..follow
            },
        ] {
            assert_eq!(
                overview_exit_cursor_target(
                    blocked,
                    OverviewExit::Activate,
                    Some(WindowId(1)),
                    Some(r1),
                    Some(WindowId(2)),
                    Some(r2),
                ),
                None
            );
        }
    }

    #[test]
    fn closing_windows_in_overview_keeps_overview_open() {
        let (mut session, mut apps) = desk(16, 3);
        let stranger = App::normal(apps[0].rect());
        session.overview.phase = Phase::Open;
        let first_id = session.windows.by_hwnd[&apps[0].id()].window_id;
        let second_id = session.windows.by_hwnd[&apps[1].id()].window_id;
        let third_id = session.windows.by_hwnd[&apps[2].id()].window_id;
        assert_eq!(session.controller.model().focused_window(), Some(third_id));

        // 1. Destroy the focused window BEFORE system_events runs (simulating OS foreground
        // handoff to a surviving window before WindowDestroyed is processed).
        let closed_hwnd = apps[2].id();
        drop(apps.pop().unwrap());
        let now = session.now();
        let _ = session.sync_foreground(now);
        assert!(
            session.overview.is_open(),
            "closing a window in overview must keep overview open"
        );
        assert!(!session.windows.by_hwnd.contains_key(&closed_hwnd));
        assert_eq!(session.controller.model().focused_window(), Some(second_id));
        assert!(session.overview.is_closing_grace_active());

        // 2. While close grace is active, an OS handoff to a DIFFERENT managed window keeps
        // overview open, while an unmanaged stranger app still makes overview step aside.
        assert_ne!(session.controller.model().focused_window(), Some(first_id));
        session.make_way_for(Some(apps[0].id()));
        assert!(
            session.overview.is_open(),
            "managed-window foreground handoff during close grace must keep overview open"
        );
        session.make_way_for(Some(stranger.id()));
        let is_lost = session.controller.backend().is_keyboard_lost();
        assert_eq!(session.overview.is_open(), is_lost);
        // Remove the unmanaged stranger before testing normal empty-workspace close, so Windows
        // does not legitimately hand foreground to `stranger` when the last managed window closes.
        drop(stranger);

        // 3. Re-open overview and close the remaining windows until the workspace is empty ->
        // overview must stay open even on an empty workspace (when no external unmanaged app
        // steals foreground).
        session.overview.phase = Phase::Open;
        drop(apps.pop().unwrap());
        let now = session.now();
        let _ = session.sync_foreground(now);
        assert!(session.overview.is_open());
        assert_eq!(session.controller.model().focused_window(), Some(first_id));

        // Park OS foreground on the desktop before dropping the last isolated test window so an
        // unrelated host desktop window outside `far_session` does not legitimately take foreground.
        session.controller.backend_mut().focus_desktop();
        drop(apps.pop().unwrap());
        let now = session.now();
        let _ = session.sync_foreground(now);
        if !session.is_unmanaged_foreground(session.controller.backend().foreground_hwnd()) {
            assert!(
                session.overview.is_open(),
                "closing the last window on a workspace in overview must keep overview open"
            );
        }
        assert_eq!(session.controller.model().focused_window(), None);
        session.overview.phase = Phase::Closed;
    }

    #[test]
    fn overview_close_preserves_hide_debounce_and_yields_for_dialogs_and_unmanaged_apps() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow,
            WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;

        let (mut session, mut apps) = desk(17, 2);
        let first_hwnd = apps[0].id();
        let second_hwnd = apps[1].id();
        session.overview.phase = Phase::Open;

        // 1. Live window that briefly clears WS_VISIBLE must NOT be immediately reaped
        // (preserves HIDE_GRACE_MS debounce).
        let _ = unsafe { ShowWindow(HWND(second_hwnd as *mut _), SW_HIDE) };
        assert_eq!(
            session.overview_closed_focused_hwnd(),
            None,
            "live hidden window must remain on the HIDE_GRACE_MS debounce path"
        );
        let _ = unsafe { ShowWindow(HWND(second_hwnd as *mut _), SW_SHOWNOACTIVATE) };

        // 2. Owned dialog (e.g. unsaved-changes Save prompt) of a non-highlighted or highlighted
        // managed window must make overview yield even during active close grace.
        let non_focused_dialog = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("SavePrompt"),
                WS_POPUP,
                apps[0].rect().x,
                apps[0].rect().y,
                200,
                100,
                Some(HWND(first_hwnd as *mut _)),
                None,
                None,
                None,
            )
            .expect("owned dialog")
        };
        let focused_dialog = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("SavePromptFocused"),
                WS_POPUP,
                apps[1].rect().x,
                apps[1].rect().y,
                200,
                100,
                Some(HWND(second_hwnd as *mut _)),
                None,
                None,
                None,
            )
            .expect("focused owned dialog")
        };
        let is_lost = session.controller.backend().is_keyboard_lost();
        for dialog in [non_focused_dialog, focused_dialog] {
            session.overview.phase = Phase::Open;
            session.overview.note_closing();
            session.make_way_for(Some(dialog.0 as isize));
            assert_eq!(
                session.overview.is_open(),
                is_lost,
                "owned Save prompt dialog must exit overview even during close grace"
            );
        }
        let _ = unsafe { DestroyWindow(non_focused_dialog) };
        let _ = unsafe { DestroyWindow(focused_dialog) };

        // 3. Managed-window foreground handoff during close grace does NOT record `last_foreground`
        // so that after grace expires the discrepancy still reconciles.
        session.overview.phase = Phase::Open;
        session.overview.note_closing();
        session.focus.last_foreground = Some(second_hwnd);
        session.focus.pending = None;
        let last_before = session.focus.last_foreground;
        // Direct managed window check during grace keeps overview open without updating last_fg.
        session.make_way_for(Some(first_hwnd));
        assert!(session.overview.is_open());
        assert_eq!(session.focus.last_foreground, last_before);

        // 4. If an unmanaged app holds foreground as the last overview window closes, reaping
        // must NOT steal focus with `focus_desktop()` and must still yield overview.
        let now = session.now();
        session.unmanage_window(second_hwnd, false, now);
        drop(apps.pop().unwrap());
        let current_fg = session.controller.backend().foreground_hwnd();
        if session.is_unmanaged_foreground(current_fg) {
            session.overview.phase = Phase::Open;
            session.overview.note_closing();
            session.focus.last_foreground = Some(first_hwnd);
            session.focus.pending = None;
            drop(apps.pop().unwrap());
            let now = session.now();
            let _ = session.sync_foreground(now);
            assert!(
                !session.overview.is_open(),
                "overview must yield when an unmanaged app holds foreground across a reap"
            );
            assert_eq!(
                session.controller.backend().foreground_hwnd(),
                current_fg,
                "focus_desktop must not steal keyboard focus from an unmanaged foreground app"
            );
        }
        session.overview.phase = Phase::Closed;
    }
}

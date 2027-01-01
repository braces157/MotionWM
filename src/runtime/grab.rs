//! Moves and resizes windows while the user holds Win and a mouse button, like in Hyprland.
//!
//! A tile that is resized takes its neighbors along, see [`edges`]. Any other window follows
//! the mouse itself. MotionWM treats that like a drag of Windows, so a tile finds its new
//! place in the same way.

use super::*;
use crate::input::Grab;
use crate::layout::Direction;
use crate::win32::grip::{Grip, Sides};
use crate::win32::hooks::{end_hold, forget_buttons, holds_window};
use crate::win32::load::{Load, is_click};

pub(super) struct Carried {
    hwnd: isize,
    /// Where the button went down.
    from: (i32, i32),
    grip: Grip,
}

/// The sides of a window that are next to a point.
fn sides_next_to(frame: Rect, (x, y): (i32, i32)) -> [Direction; 2] {
    let is_left = i64::from(x) * 2 < frame.center_x_2x();
    let is_above = i64::from(y) * 2 < frame.center_y_2x();
    [
        if is_left {
            Direction::Left
        } else {
            Direction::Right
        },
        if is_above {
            Direction::Up
        } else {
            Direction::Down
        },
    ]
}

impl LiveSession {
    /// Keeps the hook for the mouse up to date about the windows that one can take hold of, and
    /// about the displays where the wheel moves something.
    pub(super) fn offer_windows(&mut self) {
        let model = self.controller.model();
        let displays = if self.overview.is_open() {
            model.overview_wheel_areas()
        } else {
            model.wheel_areas()
        };
        if self.wheel_areas != displays {
            KeyboardHookGuard::offer_displays(displays.clone());
            self.wheel_areas = displays;
        }
        let offer = (model.generation(), self.windows.by_hwnd.len());
        if std::mem::replace(&mut self.offered, offer) == offer {
            return;
        }
        let is_free = |id: WindowId| {
            let mode = model.window(id).map(|w| w.mode);
            matches!(mode, Some(WindowMode::Tiling | WindowMode::Floating { .. }))
                && !model.is_paused()
        };
        let windows = self.windows.hwnd_by_win.iter();
        let windows = windows.filter(|(id, _)| is_free(**id));
        KeyboardHookGuard::offer_windows(windows.map(|(_, &hwnd)| hwnd).collect());
    }

    /// The user has pressed a mouse button on a window while Win was down.
    pub(super) fn grab(&mut self, grab: Grab, now_ns: u64) {
        self.put_down(now_ns);
        self.drop_edge();
        self.take_hold(grab, now_ns);
        if self.carried.is_none() && self.edge_drag.is_none() {
            end_hold();
        }
    }

    fn take_hold(&mut self, grab: Grab, now_ns: u64) {
        self.clear_hover_highlight(now_ns / 1_000_000);
        let hwnd = grab.window;
        let backend = self.controller.backend();
        let Some(pid) = Win32Backend::current_pid(hwnd) else {
            return;
        };
        let fingerprint = HandleFingerprint { hwnd, pid };
        if self.controller.model().is_paused() || !backend.is_revealed(fingerprint) {
            return;
        }
        // Nobody can move the window of an administrator. Once it has the focus, Windows would
        // also hide the release of Win, and Start would open.
        if Win32Backend::is_out_of_reach(pid) {
            return;
        }
        let window = self.windows.by_hwnd.get(&hwnd).map(|meta| meta.window_id);
        match window {
            Some(window) => {
                self.hold_strip_of(window);
                self.execute_and_animate(ManagerCommand::FocusWindow { window }, now_ns);
            }
            // A dialog.
            None => {
                let _ = self.controller.backend_mut().focus_window(fingerprint);
            }
        }
        // It can be over before it gets here.
        if !holds_window() || self.controller.backend().is_window_maximized(hwnd) {
            return;
        }
        let load = if grab.resizes {
            self.sides_to_drag(window, fingerprint, grab.at)
                .and_then(|sides| {
                    let follows = window.is_some_and(|window| {
                        self.is_tile(window) && self.grab_sides(window, hwnd, sides, grab.at)
                    });
                    let least = (!follows).then(|| self.least_size(fingerprint))?;
                    Some(Load::by_sides(hwnd, grab.at, sides, least))
                })
        } else {
            Some(Load::whole(hwnd, grab.at))
        };
        if let Some(load) = load {
            self.carry(load, hwnd, grab.at, now_ns);
        }
    }

    fn is_tile(&self, window: WindowId) -> bool {
        let window = self.controller.model().window(window);
        window.is_some_and(|w| w.mode == WindowMode::Tiling)
    }

    /// Which sides of a window follow the mouse from here. At the edge of the display, a tile
    /// has nothing that it could push away. So its other side does.
    fn sides_to_drag(
        &self,
        window: Option<WindowId>,
        fingerprint: HandleFingerprint,
        at: (i32, i32),
    ) -> Option<Sides> {
        let backend = self.controller.backend();
        let frame = backend.extended_frame_bounds(fingerprint.hwnd)?;
        let next = sides_next_to(frame, at);
        let sides = match window.filter(|&window| self.is_tile(window)) {
            Some(window) => {
                let model = self.controller.model();
                next.map(|side| {
                    let mut sides = [side, side.opposite()].into_iter();
                    sides.find(|&side| model.has_line(window, side))
                })
            }
            None if backend.fixed_size(fingerprint.hwnd) => [None, None],
            None => next.map(Some),
        };
        (sides != [None, None]).then_some(sides)
    }

    /// With the invisible frame around it.
    fn least_size(&self, fingerprint: HandleFingerprint) -> (i32, i32) {
        let backend = self.controller.backend();
        let hwnd = fingerprint.hwnd;
        let around = Win32Backend::raw_window_rect(hwnd)
            .zip(backend.extended_frame_bounds(hwnd))
            .map_or((0, 0), |(outer, frame)| {
                (outer.width - frame.width, outer.height - frame.height)
            });
        let (width, height) = backend.minimum_size(fingerprint).unwrap_or((120, 80));
        (width + around.0, height + around.1)
    }

    fn carry(&mut self, load: Load, hwnd: isize, from: (i32, i32), now_ns: u64) {
        self.begin_native_drag(hwnd, now_ns);
        if let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd) {
            if self.controller.model().dragging_window() != Some(meta.window_id) {
                return;
            }
            meta.drag_pointer = Some(from);
        }
        match Grip::carry(load, holds_window) {
            Some(grip) => self.carried = Some(Carried { hwnd, from, grip }),
            None => self.end_native_drag(hwnd, now_ns),
        }
    }

    /// Looks whether the user still holds something with Win and the mouse.
    pub(super) fn watch_carried(&mut self, now_ns: u64) {
        // The release can go to another desktop, for example that of a password prompt.
        if cursor_position().is_none() {
            forget_buttons();
        }
        let Some(carried) = &self.carried else {
            return;
        };
        if !self.can_follow_mouse(carried.hwnd) {
            self.end_drags(now_ns);
        } else if !holds_window() {
            self.put_down(now_ns);
        }
    }

    /// An app can close, hide, minimize or maximize its window at any time, and Win + D
    /// minimizes all of them.
    fn can_follow_mouse(&self, hwnd: isize) -> bool {
        let backend = self.controller.backend();
        !self.controller.model().is_paused()
            && Win32Backend::current_pid(hwnd)
                .is_some_and(|pid| backend.is_revealed(HandleFingerprint { hwnd, pid }))
            && !backend.is_window_maximized(hwnd)
    }

    /// Ends every drag, although the button can still be down. The window does not change
    /// places with the tile below the pointer then.
    pub(super) fn end_drags(&mut self, now_ns: u64) -> Option<WindowId> {
        if self.carried.is_none() && self.edge_drag.is_none() {
            return None;
        }
        // First, because the user can take hold of something else at any time after that.
        end_hold();
        self.drop_edge();
        let hwnd = self.carried.as_ref()?.hwnd;
        if let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd) {
            meta.drag_pointer = None;
        }
        self.put_down(now_ns)
    }

    /// Leaves the window where it is, if there is one. A tile goes to its place.
    pub(super) fn put_down(&mut self, now_ns: u64) -> Option<WindowId> {
        let Carried { hwnd, from, grip } = self.carried.take()?;
        grip.finish();
        self.check_floats(now_ns / 1_000_000);
        if let Some(meta) = self.windows.by_hwnd.get_mut(&hwnd)
            && cursor_position().is_none_or(|at| is_click(from, at))
        {
            meta.drag_pointer = None;
        }
        self.end_native_drag(hwnd, now_ns);
        self.windows.by_hwnd.get(&hwnd).map(|meta| meta.window_id)
    }

    /// A command comes while a window or an edge follows the mouse. The window comes along to
    /// another workspace. Everything else happens after the drag, because the tiles can change
    /// their places, and an edge would jump to where it was before.
    pub(super) fn take_along(&mut self, command: ManagerCommand, now_ns: u64) -> ManagerCommand {
        match (self.end_drags(now_ns), command) {
            (Some(window), ManagerCommand::SwitchWorkspace { monitor, workspace })
            | (
                Some(window),
                ManagerCommand::ViewTag {
                    monitor,
                    tag: workspace,
                },
            ) => ManagerCommand::MoveAndFollow {
                window: Some(window),
                monitor,
                workspace,
            },
            _ => command,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_session::*;
    use super::*;
    use Direction::{Down, Left, Right, Up};

    fn window(session: &LiveSession, app: &App) -> WindowId {
        session.windows.by_hwnd[&app.id()].window_id
    }

    /// Two columns, and what is at one point of their windows.
    fn desk(test: i32) -> (LiveSession, [App; 2]) {
        let mut session = far_session(test);
        let area = session.area();
        let apps = [(); 2].map(|()| App::normal(Rect::new(area.x, area.y, 420, 260)));
        for app in &apps {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        (session, apps)
    }

    #[test]
    fn the_sides_next_to_the_mouse_follow_it() {
        let (mut session, [left, right]) = desk(4);
        let sides = |session: &LiveSession, app: &App, x, y| {
            let hwnd = app.id();
            let pid = std::process::id();
            let frame = app.rect();
            let at = (
                frame.x + frame.width * x / 10,
                frame.y + frame.height * y / 10,
            );
            let window = session.windows.by_hwnd.get(&hwnd).map(|m| m.window_id);
            session.sides_to_drag(window, HandleFingerprint { hwnd, pid }, at)
        };
        // Only the line between the two can move, wherever the mouse is.
        for (x, y) in [(1, 1), (9, 1), (1, 9), (9, 9)] {
            assert_eq!(sides(&session, &left, x, y), Some([Some(Right), None]));
            assert_eq!(sides(&session, &right, x, y), Some([Some(Left), None]));
        }
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        let corner = |x, y| sides(&session, &right, x, y).unwrap();
        assert_eq!(corner(1, 1), [Some(Left), Some(Up)]);
        assert_eq!(corner(9, 1), [Some(Right), Some(Up)]);
        assert_eq!(corner(1, 9), [Some(Left), Some(Down)]);
        assert_eq!(corner(9, 9), [Some(Right), Some(Down)]);
        // The other one fills the display now.
        assert_eq!(sides(&session, &left, 9, 5), None);
        // A dialog without a frame for that has no sides either.
        let dialog = App::normal(left.rect());
        dialog.bare_at(left.rect());
        assert_eq!(sides(&session, &dialog, 9, 5), None);
    }

    #[test]
    fn nobody_holds_a_window_that_is_not_on_the_desktop() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongPtrW, SW_HIDE, SetWindowLongPtrW, ShowWindow, WS_MAXIMIZE,
            WS_MINIMIZE,
        };
        let (session, [left, right]) = desk(6);
        let is_there = |app: &App| session.can_follow_mouse(app.id());
        assert!(is_there(&left) && is_there(&right));
        let hwnd = HWND(left.id() as *mut _);
        // Without the animation of Windows.
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
        for other in [WS_MINIMIZE, WS_MAXIMIZE] {
            unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, style | other.0 as isize) };
            assert!(!is_there(&left));
        }
        unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, style) };
        assert!(is_there(&left));
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        assert!(!is_there(&left));
        let id = right.id();
        drop(right);
        assert!(!session.can_follow_mouse(id));
    }

    #[test]
    fn a_window_in_the_hand_comes_along_to_another_workspace() {
        let (mut session, [left, _right]) = desk(5);
        let id = window(&session, &left);
        let hold = |session: &mut LiveSession| {
            let now = session.now();
            session.begin_native_drag(left.id(), now);
            let model = session.controller.model();
            assert_eq!(model.dragging_window(), Some(id));
            let load = Load::whole(left.id(), (0, 0));
            let grip = Grip::carry(load, || false).unwrap();
            let hwnd = left.id();
            let from = (0, 0);
            session.carried = Some(Carried { hwnd, from, grip });
        };
        let switch = ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 2,
        };
        assert_eq!(session.take_along(switch, session.now()), switch);
        hold(&mut session);
        let now = session.now();
        let command = session.take_along(switch, now);
        let along = ManagerCommand::MoveAndFollow {
            window: Some(id),
            monitor: None,
            workspace: 2,
        };
        assert_eq!(command, along);
        let model = session.controller.model();
        assert!(session.carried.is_none() && model.dragging_window().is_none());

        // Another key only ends the drag.
        hold(&mut session);
        let close = ManagerCommand::ToggleFloating;
        assert_eq!(session.take_along(close, now), close);
        let model = session.controller.model();
        assert!(session.carried.is_none() && model.dragging_window().is_none());
    }
}

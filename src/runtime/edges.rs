//! Lets the neighbors follow while the user drags one side of a tile with the mouse.
//!
//! Windows would resize only the window that the user has grabbed, and show its app at work.
//! So MotionWM takes the drag over right after it has begun. From then on, all tiles glide
//! after the pointer like they do after a resize key that stays down, and the apps get
//! their sizes as fast as they can paint them.

use super::session::{is_drag_button_down, warm_visible_cache};
use super::*;
use crate::commands::DraggedEdges;
use crate::config::RendererMode;
use crate::win32::grip::{Grip, Sides, end_native_drag, sides_at};
use crate::win32::hooks::{end_hold, holds_window};

/// The tiles get another goal at most this often. They glide from one to the next.
const STEP_NS: u64 = 16_000_000;
/// An app that has not let go of its window by then never does.
const HAND_OVER_NS: u64 = 250_000_000;

#[derive(Copy, Clone)]
pub(super) struct Mouse {
    pub at: (i32, i32),
    pub is_down: bool,
}

impl Mouse {
    /// `None` while the pointer is on another desktop, for example that of a password prompt.
    pub fn now() -> Option<Self> {
        Some(Self {
            at: cursor_position()?,
            is_down: is_drag_button_down(),
        })
    }
}

/// Who moves the sides of the tile.
enum Hand {
    /// Windows, since this time. Its drag began with the window at this place.
    Windows { asked_ns: u64, frame: Rect },
    /// MotionWM. There is no grip if it could not be made.
    Ours { _grip: Option<Grip> },
}

pub(super) struct EdgeDrag {
    window: WindowId,
    hwnd: isize,
    /// Where the sides were when the pointer was at `from`.
    edges: DraggedEdges,
    from: (i32, i32),
    /// Where the tiles go already.
    at: (i32, i32),
    next_ns: u64,
    hand: Hand,
}

impl EdgeDrag {
    fn sides(&self) -> Sides {
        self.edges.map(|edge| edge.map(|(side, _)| side))
    }

    fn command(&self) -> ManagerCommand {
        let moved = [self.at.0 - self.from.0, self.at.1 - self.from.1];
        let [x, y] = self.edges;
        ManagerCommand::DragEdges {
            window: self.window,
            edges: [
                x.map(|(side, place)| (side, place + moved[0])),
                y.map(|(side, place)| (side, place + moved[1])),
            ],
        }
    }
}

impl LiveSession {
    /// The user has pressed the button on a window, which begins to follow the mouse. Returns
    /// whether that was a side between two tiles. Windows is asked to drop its drag then.
    pub(super) fn grab_edge(&mut self, hwnd: isize) -> bool {
        let Some(mouse) = Mouse::now().filter(|m| m.is_down) else {
            return false;
        };
        let Some(meta) = self.windows.by_hwnd.get(&hwnd) else {
            return false;
        };
        let backend = self.controller.backend();
        let Some(frame) = backend
            .extended_frame_bounds(hwnd)
            .filter(|_| backend.is_revealed(meta.fingerprint))
        else {
            return false;
        };
        let window = meta.window_id;
        if !self.can_follow_edges()
            || !self.begin_edge_drag(window, hwnd, sides_at(hwnd, mouse.at), mouse.at)
        {
            return false;
        }
        if !end_native_drag(hwnd) {
            self.edge_drag = None;
            return false;
        }
        if let Some(drag) = &mut self.edge_drag {
            let asked_ns = self.origin.elapsed().as_nanos() as u64;
            drag.hand = Hand::Windows { asked_ns, frame };
        }
        self.prepare_edge();
        true
    }

    /// Win and a mouse button do the same from inside of a tile. No app knows about that, so
    /// these sides follow at once.
    pub(super) fn grab_sides(
        &mut self,
        window: WindowId,
        hwnd: isize,
        sides: Sides,
        at: (i32, i32),
    ) -> bool {
        if !self.can_follow_edges() || !self.begin_edge_drag(window, hwnd, sides, at) {
            return false;
        }
        if let Some(drag) = &mut self.edge_drag {
            let _grip = Grip::new(0, sides, holds_window);
            drag.hand = Hand::Ours { _grip };
        }
        self.prepare_edge();
        true
    }

    /// The tiles start sooner if everything is there by then.
    fn prepare_edge(&mut self) {
        self.activity.last_wm_tick = unsafe { GetTickCount64() };
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        warm_visible_cache(
            self.controller.model(),
            &self.windows.hwnd_by_win,
            &mut self.renderer,
            now_ns,
            Occasion::CommandAhead,
        );
        self.get_ready(now_ns);
    }

    /// Without an overlay, the apps would have to keep up with the mouse.
    fn can_follow_edges(&self) -> bool {
        self.config.motion.is_on()
            && self.config.motion.small_adjustment_ms > 0
            && self.renderer.mode() == RendererMode::Hybrid
            && !self.controller.model().is_paused()
    }

    /// Notes where the sides of a tile are. False if no tile lies behind them.
    pub(super) fn begin_edge_drag(
        &mut self,
        window: WindowId,
        hwnd: isize,
        sides: Sides,
        from: (i32, i32),
    ) -> bool {
        let model = self.controller.model();
        let mut tiles = Vec::new();
        model.collect_visible_placements(&mut tiles);
        let Some(tile) = tiles.iter().find(|t| t.window == window) else {
            return false;
        };
        let edges = sides.map(|side| {
            let side = side.filter(|&side| model.has_line(window, side))?;
            Some((side, tile.rect.edge(side)))
        });
        if edges == [None, None] {
            return false;
        }
        self.edge_drag = Some(EdgeDrag {
            window,
            hwnd,
            edges,
            from,
            at: from,
            next_ns: 0,
            hand: Hand::Ours { _grip: None },
        });
        true
    }

    /// Windows has dropped its drag of this window. Returns whether MotionWM goes on with it.
    pub(super) fn take_edge(&mut self, hwnd: isize) -> bool {
        let Some(drag) = self.edge_drag.as_mut().filter(|d| d.hwnd == hwnd) else {
            return false;
        };
        if matches!(drag.hand, Hand::Windows { .. }) {
            let _grip = Grip::new(hwnd, drag.sides(), is_drag_button_down);
            drag.hand = Hand::Ours { _grip };
        }
        true
    }

    /// Lets the tiles glide to where the pointer is now. Without a `mouse`, nobody knows what
    /// becomes of its button, so the drag is over.
    pub(super) fn follow_edge(&mut self, mouse: Option<Mouse>) {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let can_follow = self.can_follow_edges();
        let Some(drag) = &mut self.edge_drag else {
            return;
        };
        let model = self.controller.model();
        let is_there = model.window(drag.window).is_some_and(|w| {
            w.mode == WindowMode::Tiling && model.active_workspace(w.monitor) == Some(w.workspace)
        });
        let Some(mouse) = mouse.filter(|_| can_follow && is_there) else {
            self.let_go_of_edge();
            return;
        };
        if let Hand::Windows { asked_ns, frame } = drag.hand {
            if now_ns >= asked_ns.saturating_add(HAND_OVER_NS) {
                let hwnd = drag.hwnd;
                self.drop_edge();
                if mouse.is_down {
                    // Then the tile takes what Windows makes of its window in the end.
                    self.begin_native_drag(hwnd, now_ns);
                    self.controller.set_drag_start(frame);
                }
            }
            return;
        }
        if mouse.at != drag.at && (!mouse.is_down || now_ns >= drag.next_ns) {
            drag.at = mouse.at;
            drag.next_ns = now_ns + STEP_NS;
            let command = drag.command();
            self.activity.last_wm_tick = unsafe { GetTickCount64() };
            self.controller.follow_mouse();
            self.execute_and_animate(command, now_ns);
        }
        if !mouse.is_down {
            self.drop_edge();
        }
    }

    /// Ends the drag, although the button can still be down.
    pub(super) fn let_go_of_edge(&mut self) {
        if self.edge_drag.is_some() {
            end_hold();
            self.drop_edge();
        }
    }

    /// Ends the drag. The tiles stay where they are, or go where they were sent last.
    pub(super) fn drop_edge(&mut self) {
        if self.edge_drag.take().is_some() {
            self.renderer.release_key();
            self.tell_bars("workspace_updated");
        }
    }

    /// When the loop has to look at the mouse again.
    pub(super) fn edge_wait_ms(&self, wait_ms: u32) -> u32 {
        let Some(drag) = &self.edge_drag else {
            return wait_ms;
        };
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let left_ms = drag.next_ns.saturating_sub(now_ns).div_ceil(1_000_000) as u32;
        // Its release can go to another desktop, for example that of a password prompt.
        let longest_ms = (STEP_NS / 1_000_000) as u32;
        wait_ms.min(if left_ms > 0 { left_ms } else { longest_ms })
    }
}

#[cfg(test)]
mod tests {
    use super::test_session::*;
    use super::*;
    use crate::layout::Direction;

    /// Two tiles, and where the line between them is.
    fn desk() -> (Turn, LiveSession, [App; 2], (i32, i32)) {
        let (turn, mut session) = session("tile");
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let apps = [(); 2].map(|()| App::normal(place));
        for app in &apps {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        session.turn_for(700);
        let line = apps[0].rect().right();
        (turn, session, apps, (line, area.y + 200))
    }

    impl LiveSession {
        fn holds(&mut self, app: &App, at: (i32, i32)) -> WindowId {
            let window = self.windows.by_hwnd[&app.id()].window_id;
            let sides = [Some(Direction::Right), None];
            assert!(self.begin_edge_drag(window, app.id(), sides, at));
            window
        }

        /// Where the right side of a tile goes.
        fn goal(&self, window: WindowId) -> i32 {
            let mut tiles = Vec::new();
            self.controller
                .model()
                .collect_visible_placements(&mut tiles);
            let tile = tiles.iter().find(|t| t.window == window);
            tile.unwrap().rect.right()
        }
    }

    /// The tile has another neighbor then, or none on this side.
    #[test]
    fn a_shortcut_ends_the_drag() {
        let (_turn, mut session, apps, (line, y)) = desk();
        let mouse = |by: i32| {
            let at = (line + by, y);
            Some(Mouse { at, is_down: true })
        };
        let window = session.holds(&apps[0], (line, y));
        let now = session.now();
        session.execute_and_animate(ManagerCommand::FocusWindow { window }, now);
        session.follow_edge(mouse(-60));
        let swap = ManagerCommand::SwapDirection {
            direction: Direction::Right,
        };
        let now = session.now();
        assert_eq!(session.take_along(swap, now), swap);
        assert!(session.edge_drag.is_none());
        session.execute_and_animate(swap, now);
        let goal = session.goal(window);
        assert!(goal > line, "it is the right one now");
        session.follow_edge(mouse(-90));
        assert_eq!(session.goal(window), goal);
    }

    #[test]
    fn a_drag_ends_where_the_mouse_was_seen_last() {
        let (_turn, mut session, apps, (line, y)) = desk();
        let mouse = |by: i32, is_down| {
            let at = (line + by, y);
            Some(Mouse { at, is_down })
        };
        let window = session.holds(&apps[0], (line, y));
        session.follow_edge(mouse(-60, true));
        assert_eq!(session.goal(window), line - 60);
        // A password prompt has the mouse now. Its button comes up over there.
        session.follow_edge(None);
        assert!(session.edge_drag.is_none());
        session.follow_edge(mouse(150, false));
        assert_eq!(session.goal(window), line - 60);

        // The app does not let go of its window, but the user has.
        let frame = apps[0].rect();
        let by_windows = |session: &mut LiveSession| {
            session.holds(&apps[0], (line - 60, y));
            let asked_ns = 0;
            session.edge_drag.as_mut().unwrap().hand = Hand::Windows { asked_ns, frame };
        };
        by_windows(&mut session);
        session.follow_edge(mouse(150, false));
        assert!(session.edge_drag.is_none());
        assert_eq!(session.controller.model().dragging_window(), None);
        assert_eq!(session.goal(window), line - 60);
        // Now both hold on to it.
        by_windows(&mut session);
        session.follow_edge(mouse(-20, true));
        assert_eq!(session.controller.model().dragging_window(), Some(window));
        session.controller.model_mut().end_user_drag();

        // The tile has gone to another workspace.
        session.turn_for(400);
        session.holds(&apps[0], (line - 60, y));
        let away = ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 2,
        };
        session.execute_and_animate(away, session.now());
        session.follow_edge(mouse(150, false));
        assert!(session.edge_drag.is_none());
        let back = ManagerCommand::SwitchWorkspace {
            monitor: Some(0),
            workspace: 1,
        };
        session.execute_and_animate(back, session.now());
        assert_eq!(session.goal(window), line - 60);
    }
}

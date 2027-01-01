//! The wheel of the mouse as keys. Windows only tells how far it has turned.

use super::*;
use crate::layout::Rect;

/// How far a wheel turns until one can feel it. Touchpads and fine wheels tell smaller parts.
const NOTCH: i32 = 120;
/// A part of a step is forgotten after that time.
const FORGET_MS: u32 = 500;
/// One turn of the wheel would rush past several workspaces.
const WORKSPACE_PAUSE: Duration = Duration::from_millis(150);

/// What the wheel does above a display while Left Win is down.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct WheelArea {
    pub monitor: usize,
    pub area: Rect,
    /// It moves along the strip of the workspace.
    pub scrolls: bool,
    /// With Shift, it goes to the next workspace.
    pub steps: bool,
}

/// How far the wheel has turned since its last step.
#[derive(Debug, Default)]
pub struct Wheel {
    key: u16,
    turned: i32,
    at_ms: u32,
}

impl Wheel {
    /// The key that this direction stands for.
    pub fn key(sideways: bool, delta: i32) -> u16 {
        match (sideways, delta > 0) {
            (false, true) => vk::WHEEL_UP,
            (false, false) => vk::WHEEL_DOWN,
            (true, false) => vk::WHEEL_LEFT,
            (true, true) => vk::WHEEL_RIGHT,
        }
    }

    /// That key, and how often it goes down.
    pub fn turn(&mut self, sideways: bool, delta: i32, at_ms: u32) -> (u16, i32) {
        let key = Self::key(sideways, delta);
        if key != self.key || at_ms.wrapping_sub(self.at_ms) > FORGET_MS {
            self.turned = 0;
        }
        self.key = key;
        self.at_ms = at_ms;
        self.turned += delta.abs();
        let steps = self.turned / NOTCH;
        self.turned %= NOTCH;
        (key, steps)
    }
}

impl HotkeyRouter {
    /// The wheel is a key like all others, but it turns above a display. Tell that first.
    pub fn turn_over(&mut self, display: Option<WheelArea>) {
        self.below_wheel = display;
    }

    /// Whether the wheel belongs to MotionWM now. The app below does not hear of it then.
    pub fn owns_wheel(&self, key: u16) -> bool {
        if self.switcher_hold.is_some() || self.jump_mode || self.is_held(vk::RWIN) {
            return false;
        }
        let held = self.modifiers();
        self.is_bound(key, held)
            .unwrap_or_else(|| self.turn(key, held).is_some())
    }

    /// MotionWM takes a turn of the wheel. Even a part of a step is no tap on Win. Like for a
    /// button, only the release of Win keeps Start closed.
    pub fn begin_turn(&mut self) {
        if self.win_down() {
            self.win = WinGesture::MaskPending;
        }
    }

    /// Whether a shortcut of the user needs the wheel.
    pub fn binds_wheel(&self) -> bool {
        self.bindings.keys().any(vk::is_wheel)
    }

    /// What the wheel does by default.
    pub(super) fn turn(&self, key: u16, held: Modifiers) -> Option<ManagerCommand> {
        let display = self.below_wheel?;
        let forward = matches!(key, vk::WHEEL_DOWN | vk::WHEEL_RIGHT);
        let is_overview = self.in_overview && !self.win_down();
        if !(self.win_down() || is_overview) || held.alt || held.ctrl {
            return None;
        }
        // There, one sees all columns, and the next workspace is what one looks for.
        let is_sideways = matches!(key, vk::WHEEL_LEFT | vk::WHEEL_RIGHT);
        let steps = held.shift != (is_overview && !is_sideways);
        if steps {
            display.steps.then_some(ManagerCommand::StepWorkspace {
                monitor: Some(display.monitor),
                forward,
                takes_window: false,
            })
        } else {
            display.scrolls.then_some(ManagerCommand::ScrollStrip {
                monitor: display.monitor,
                steps: if forward { 1 } else { -1 },
            })
        }
    }

    /// Whether the wheel may go on to another workspace again.
    pub(super) fn may_step(&mut self, now: Instant) -> bool {
        let is_early = |last| now.saturating_duration_since(last) < WORKSPACE_PAUSE;
        if self.wheel_stepped.is_some_and(is_early) {
            return false;
        }
        self.wheel_stepped = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_parts_add_up_to_steps() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.turn(false, -120, 0), (vk::WHEEL_DOWN, 1));
        assert_eq!(wheel.turn(false, -360, 10), (vk::WHEEL_DOWN, 3));
        for i in 1..=10 {
            let steps = i32::from(i % 4 == 0);
            assert_eq!(wheel.turn(false, 30, 20), (vk::WHEEL_UP, steps));
        }
        // Another direction, or a pause, begins with a whole step.
        assert_eq!(wheel.turn(false, -100, 30), (vk::WHEEL_DOWN, 0));
        assert_eq!(wheel.turn(false, 100, 40), (vk::WHEEL_UP, 0));
        assert_eq!(wheel.turn(false, 100, 600), (vk::WHEEL_UP, 0));
        assert_eq!(wheel.turn(false, 20, 700), (vk::WHEEL_UP, 1));
        assert_eq!(wheel.turn(true, 240, 710), (vk::WHEEL_RIGHT, 2));
        assert_eq!(wheel.turn(true, -120, 720), (vk::WHEEL_LEFT, 1));
    }

    #[test]
    fn it_scrolls_with_win_and_changes_workspaces_with_shift() {
        let mut router = HotkeyRouter::default();
        let start = Instant::now();
        let display = WheelArea {
            monitor: 1,
            area: Rect::new(0, 0, 100, 100),
            scrolls: true,
            steps: true,
        };
        let step = |forward| {
            InputAction::Command(ManagerCommand::StepWorkspace {
                monitor: Some(1),
                forward,
                takes_window: false,
            })
        };
        let scroll =
            |steps| InputAction::Command(ManagerCommand::ScrollStrip { monitor: 1, steps });
        let turn = |router: &mut HotkeyRouter, vk, display, ms| {
            router.turn_over(display);
            let owned = router.owns_wheel(vk);
            let is_key_down = true;
            let now = start + Duration::from_millis(ms);
            let decision = router.route_at(KeyEvent { vk, is_key_down }, now);
            assert_eq!(owned, decision.action != InputAction::PassThrough);
            decision
        };
        let press = |router: &mut HotkeyRouter, vk, is_key_down| {
            router.on_key(KeyEvent { vk, is_key_down });
        };
        let all = Some(display);
        assert_eq!(
            turn(&mut router, vk::WHEEL_DOWN, all, 0).action,
            InputAction::PassThrough
        );
        press(&mut router, vk::LWIN, true);
        for (key, steps) in [
            (vk::WHEEL_DOWN, 1),
            (vk::WHEEL_DOWN, 1),
            (vk::WHEEL_UP, -1),
            (vk::WHEEL_LEFT, -1),
            (vk::WHEEL_RIGHT, 1),
        ] {
            assert_eq!(turn(&mut router, key, all, 0).action, scroll(steps));
        }
        for display in [
            None,
            all.map(|d| WheelArea {
                scrolls: false,
                ..d
            }),
        ] {
            let passed = turn(&mut router, vk::WHEEL_DOWN, display, 0);
            assert_eq!(passed.action, InputAction::PassThrough);
        }
        press(&mut router, vk::LSHIFT, true);
        for (key, ms, action) in [
            (vk::WHEEL_DOWN, 0, step(true)),
            (vk::WHEEL_DOWN, 60, InputAction::Consume),
            (vk::WHEEL_DOWN, 149, InputAction::Consume),
            (vk::WHEEL_UP, 150, step(false)),
        ] {
            assert_eq!(turn(&mut router, key, all, ms).action, action);
        }
        let still = all.map(|d| WheelArea { steps: false, ..d });
        let passed = turn(&mut router, vk::WHEEL_DOWN, still, 900);
        assert_eq!(passed.action, InputAction::PassThrough);
        press(&mut router, vk::LSHIFT, false);
        press(&mut router, vk::LCTRL, true);
        let zoomed = turn(&mut router, vk::WHEEL_DOWN, all, 900);
        assert_eq!(zoomed.action, InputAction::PassThrough);
    }

    #[test]
    fn in_the_overview_it_goes_to_the_next_workspace_without_win() {
        let mut router = HotkeyRouter::default();
        let display = WheelArea {
            monitor: 1,
            area: Rect::new(0, 0, 100, 100),
            scrolls: true,
            steps: true,
        };
        router.turn_over(Some(display));
        assert!(!router.owns_wheel(vk::WHEEL_DOWN));
        router.set_in_overview(true);
        let step = |forward| {
            Some(ManagerCommand::StepWorkspace {
                monitor: Some(1),
                forward,
                takes_window: false,
            })
        };
        let scroll = |steps| Some(ManagerCommand::ScrollStrip { monitor: 1, steps });
        let turn = |router: &HotkeyRouter, vk| router.turn(vk, router.modifiers());
        assert_eq!(turn(&router, vk::WHEEL_DOWN), step(true));
        assert_eq!(turn(&router, vk::WHEEL_UP), step(false));
        // Along the columns, like in a wide page.
        assert_eq!(turn(&router, vk::WHEEL_RIGHT), scroll(1));
        router.on_key(KeyEvent {
            vk: vk::LSHIFT,
            is_key_down: true,
        });
        assert_eq!(turn(&router, vk::WHEEL_UP), scroll(-1));
        // With Win, it does the same as everywhere.
        router.on_key(KeyEvent {
            vk: vk::LWIN,
            is_key_down: true,
        });
        assert_eq!(turn(&router, vk::WHEEL_DOWN), step(true));
        router.on_key(KeyEvent {
            vk: vk::LSHIFT,
            is_key_down: false,
        });
        assert_eq!(turn(&router, vk::WHEEL_DOWN), scroll(1));
    }

    #[test]
    fn start_stays_closed_after_a_turn_and_the_next_tap_opens_the_launcher() {
        let mut router = HotkeyRouter::default();
        let key =
            |router: &mut HotkeyRouter, vk, is_key_down| router.route(KeyEvent { vk, is_key_down });
        let display = WheelArea {
            monitor: 0,
            area: Rect::new(0, 0, 100, 100),
            scrolls: true,
            steps: false,
        };
        key(&mut router, vk::LWIN, true);
        router.turn_over(Some(display));
        let turn = key(&mut router, vk::WHEEL_UP, true);
        assert!(turn.consume(false) && turn.mask == StartMask::None);
        let release = key(&mut router, vk::LWIN, false);
        assert_eq!(release.action, InputAction::PassThrough);
        assert_eq!(release.mask, StartMask::Release);
        // Nobody ever sees the release of a wheel.
        key(&mut router, vk::LWIN, true);
        let tap = key(&mut router, vk::LWIN, false);
        assert_eq!(tap.action, InputAction::ToggleWincast);
    }
}

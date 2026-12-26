//! One size at a time for apps while a key that resizes them stays down.
//!
//! The tiles follow every press. An app cannot do that: most take longer to lay out and
//! paint a size than the 33 ms until the next one. If it got all of them, it would be late
//! with each, and its tile would show an old picture until the key is up. So an app gets its
//! next size once it has painted the last one, and always the newest. Its tile shows every
//! size that it has painted. Wayland compositors do the same.

use super::Controller;
use crate::commands::ManagerCommand;
use crate::layout::WindowId;
use crate::timeline::TransitionKind;
use crate::win32::PlatformBackend;

/// How long the steps of such a key take at least. Windows can take over the next step two
/// or three pictures late, and the last one must not slow down before that.
const REPEATED_STEP_MS: u64 = 110;

#[derive(Default)]
pub(super) struct Pace {
    /// Windows whose apps still paint. This counts for one command.
    busy: Vec<WindowId>,
    /// Windows that belong to another place by now.
    waiting: Vec<WindowId>,
    /// Whether the key stays down. This counts for one command too.
    repeats: bool,
}

impl Pace {
    /// The windows that wait during the next command. It must be a resize.
    pub fn take_busy(&mut self) -> Vec<WindowId> {
        std::mem::take(&mut self.busy)
    }

    pub fn set_busy(&mut self, busy: Vec<WindowId>) {
        self.busy = busy;
    }

    pub fn take_repeats(&mut self) -> bool {
        std::mem::take(&mut self.repeats)
    }

    pub fn is_waiting(&self, window: WindowId) -> bool {
        self.waiting.contains(&window)
    }

    /// Whether a window has to wait for its new place. If not, it gets that now.
    pub fn holds_back(&mut self, window: WindowId) -> bool {
        let busy = self.busy.contains(&window);
        self.forget(window);
        if busy {
            self.waiting.push(window);
        }
        busy
    }

    pub fn forget(&mut self, window: WindowId) {
        self.waiting.retain(|&w| w != window);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// How long a step takes, if one alone takes `ms`. Without motion it stays that way.
pub(super) fn step_ms(ms: u64, repeats: bool) -> u64 {
    if repeats && ms > 0 {
        ms.max(REPEATED_STEP_MS)
    } else {
        ms
    }
}

impl<B: PlatformBackend> Controller<B> {
    /// Lets the apps of these windows finish what they paint. If the next command is a
    /// resize, their windows keep their size until [`Self::place_waiting`].
    pub fn let_paint(&mut self, busy: Vec<WindowId>) {
        self.pace.set_busy(busy);
    }

    /// The key of the next command stays down, so the same one follows again and again.
    pub fn expect_more(&mut self) {
        self.pace.repeats = true;
    }

    /// The windows that do not have the size of their tiles yet.
    pub fn waiting_windows(&self) -> &[WindowId] {
        &self.pace.waiting
    }

    /// A window that this command takes out of its tile does not get the place there any more.
    pub fn forget_waiting(&mut self, command: ManagerCommand) {
        if let ManagerCommand::CloseWindow {
            window: Some(window),
        }
        | ManagerCommand::MinimizeWindow { window }
        | ManagerCommand::BeginUserDrag { window }
        | ManagerCommand::SetNativeFullscreen {
            window,
            active: true,
        } = command
        {
            self.pace.forget(window);
        }
    }

    /// Gives those of them that are `ready` the places that they have in the layout now.
    /// Returns them.
    pub fn place_waiting(
        &mut self,
        ready: impl Fn(WindowId) -> bool,
        now_ms: u64,
    ) -> Vec<WindowId> {
        let waiting = self.pace.waiting.extract_if(.., |&mut w| ready(w));
        let due: Vec<_> = waiting.collect();
        if due.is_empty() {
            return due;
        }
        let mut places = Vec::new();
        self.model.collect_visible_placements(&mut places);
        places.retain(|p| due.contains(&p.window));
        // A window that declines is checked again like after every command.
        let _ = self.place_visible(&[], &places, TransitionKind::ReflowOrSwap, now_ms);
        places.iter().map(|p| p.window).collect()
    }
}

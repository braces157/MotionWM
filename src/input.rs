mod bindings;
mod sequence;
use crate::commands::ManagerCommand;
use crate::layout::{Direction, ResizeAxis};
pub(crate) use bindings::Bindings;
pub use bindings::ModeChange;
pub use sequence::KeyboardInput;
use std::time::{Duration, Instant};

/// Win32 virtual key codes used by the native keyboard router.
pub mod vk {
    pub const LWIN: u16 = 0x5B;
    pub const RWIN: u16 = 0x5C;
    pub const SHIFT: u16 = 0x10;
    pub const LSHIFT: u16 = 0xA0;
    pub const RSHIFT: u16 = 0xA1;
    pub const CTRL: u16 = 0x11;
    pub const LCTRL: u16 = 0xA2;
    pub const RCTRL: u16 = 0xA3;
    pub const ALT: u16 = 0x12;
    pub const LALT: u16 = 0xA4;
    pub const RALT: u16 = 0xA5;
    pub const TAB: u16 = 0x09;
    pub const ESCAPE: u16 = 0x1B;
    pub const RETURN: u16 = 0x0D;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const KEY_0: u16 = 0x30;
    pub const KEY_1: u16 = 0x31;
    pub const KEY_2: u16 = 0x32;
    pub const KEY_3: u16 = 0x33;
    pub const KEY_4: u16 = 0x34;
    pub const KEY_5: u16 = 0x35;
    pub const KEY_6: u16 = 0x36;
    pub const KEY_7: u16 = 0x37;
    pub const KEY_8: u16 = 0x38;
    pub const KEY_9: u16 = 0x39;
    pub const KEY_E: u16 = 0x45;
    pub const KEY_F: u16 = 0x46;
    pub const KEY_H: u16 = 0x48;
    pub const KEY_J: u16 = 0x4A;
    pub const KEY_K: u16 = 0x4B;
    pub const KEY_L: u16 = 0x4C;
    pub const KEY_M: u16 = 0x4D;
    pub const KEY_O: u16 = 0x4F;
    pub const KEY_P: u16 = 0x50;
    pub const KEY_Q: u16 = 0x51;
    pub const KEY_R: u16 = 0x52;
    pub const KEY_T: u16 = 0x54;
    pub const KEY_V: u16 = 0x56;
    pub const KEY_X: u16 = 0x58;
    pub const OEM_4: u16 = 0xDB; // [
    pub const OEM_6: u16 = 0xDD; // ]
    pub const OEM_PLUS: u16 = 0xBB;
    pub const OEM_MINUS: u16 = 0xBD;

    pub(super) fn is_modifier(key: u16) -> bool {
        matches!(
            key,
            LWIN | RWIN | CTRL | LCTRL | RCTRL | SHIFT | LSHIFT | RSHIFT | ALT | LALT | RALT
        )
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct KeyEvent {
    pub vk: u16,
    pub is_key_down: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum InputAction {
    /// Pass keystroke through untouched to Windows / focused app.
    PassThrough,
    /// Consume keystroke silently (e.g., modifier state transition).
    Consume,
    /// Bare Left Win tapped alone -> toggle Wincast via `RegisterWindowMessageW("Wincast_Toggle")`.
    ToggleWincast,
    /// Dispatch a workspace/window manager command.
    Command(ManagerCommand),
    /// The same command once more from a key that stays down.
    Repeat(ManagerCommand),
    /// A key that repeats its command is up again.
    Release,
    /// Request redraw (Alt + Shift + R).
    Redraw,
    /// Reload TOML configuration (Alt + Shift + O).
    ReloadConfig,
    /// Exit MotionWM cleanly and restore all hidden windows (Alt + Shift + Q).
    ExitManager,
    /// Last step of a local binding, delivered only after its earlier actions.
    FinishMode(ModeChange),
}

/// Mask Start only when MotionWM owns the shortcut. Windows always sees Left Win down.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StartMask {
    None,
    Chord,
    Release,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KeyDecision {
    pub action: InputAction,
    pub mask: StartMask,
}

impl KeyDecision {
    /// Windows sees the modifiers of a WM chord even when we own its key.
    pub(crate) fn is_app_key_press(self, ev: KeyEvent) -> bool {
        self.action == InputAction::PassThrough && ev.is_key_down && !vk::is_modifier(ev.vk)
    }

    fn plain(action: InputAction) -> Self {
        Self {
            action,
            mask: StartMask::None,
        }
    }

    /// Never swallow a physical Win up unless its replacement was queued.
    pub fn consume(self, mask_sent: bool) -> bool {
        match self.mask {
            StartMask::Release => mask_sent,
            _ => self.action != InputAction::PassThrough,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum WinGesture {
    Up,
    Bare,
    Used,
    MaskPending,
    Masked,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum KeyState {
    Up,
    Passed,
    Consumed,
    Resize,
    WorkspaceDigit,
    PreviousGesture,
}

/// Remember which side owned each key down until its matching release.
#[derive(Clone, Debug)]
pub struct HotkeyRouter {
    bindings: Bindings,
    pending_binding: Option<KeyboardInput>,
    mode_epoch: u64,
    custom_mode: Option<usize>,
    win: WinGesture,
    keys: [KeyState; 256],
    resize_mode: bool,
    resize_step_percent: i32,
    held_direction: Option<(u16, InputAction, Instant)>,
}

impl Default for HotkeyRouter {
    fn default() -> Self {
        Self::new(2)
    }
}

impl HotkeyRouter {
    pub fn new(resize_step_percent: i32) -> Self {
        Self {
            bindings: Bindings::default(),
            pending_binding: None,
            mode_epoch: 0,
            custom_mode: None,
            win: WinGesture::Up,
            keys: [KeyState::Up; 256],
            resize_mode: false,
            resize_step_percent: resize_step_percent.clamp(1, 25),
            held_direction: None,
        }
    }

    pub fn custom_mode_id(&self) -> (bool, Option<usize>) {
        (self.resize_mode, self.custom_mode)
    }
    pub fn in_resize_mode(&self) -> bool {
        self.resize_mode
    }

    pub fn set_resize_step_percent(&mut self, step: i32) {
        self.resize_step_percent = step.clamp(1, 25);
    }

    pub fn reset_modifiers(&mut self) {
        let bindings = std::mem::take(&mut self.bindings);
        let epoch = self.mode_epoch;
        *self = Self::new(self.resize_step_percent);
        self.mode_epoch = epoch.wrapping_add(1);
        self.bindings = bindings;
    }

    pub fn win_down(&self) -> bool {
        self.win != WinGesture::Up
    }

    pub fn mask_delivered(&mut self) {
        if self.win == WinGesture::MaskPending {
            self.win = WinGesture::Masked;
        }
    }

    /// Reconciles `Passed` keys and `LWIN` against physical OS key state so
    /// key-ups missed during elevated windows, UAC prompts, lock screens, or
    /// `ScreenClippingHost` (`Win + Shift + S`) cannot leave modifiers stuck.
    /// Consumed and resize keys are untouched because Windows does not update
    /// `GetAsyncKeyState` for keys swallowed by `WH_KEYBOARD_LL`.
    pub fn sync_passed_keys(&mut self, is_physically_down: impl Fn(u16) -> bool) {
        if self.win_down() && !is_physically_down(vk::LWIN) {
            self.win = WinGesture::Up;
            self.held_direction = None;
        }
        for (vk_idx, state) in self.keys.iter_mut().enumerate() {
            if *state == KeyState::Passed && !is_physically_down(vk_idx as u16) {
                *state = KeyState::Up;
            }
        }
    }

    pub fn on_key(&mut self, ev: KeyEvent) -> InputAction {
        self.route(ev).action
    }

    pub fn route(&mut self, ev: KeyEvent) -> KeyDecision {
        self.route_at(ev, Instant::now())
    }

    /// Freeze the selected binding before releasing the hook lock. A later
    /// reload cannot redirect an already queued key press to another program.
    pub fn route_input(&mut self, ev: KeyEvent) -> (KeyDecision, Option<KeyboardInput>) {
        let decision = self.route(ev);
        let input = match decision.action {
            InputAction::PassThrough => None,
            InputAction::Consume => self.pending_binding.take(),
            action => Some(KeyboardInput::single(action)),
        };
        (decision, input)
    }

    fn route_at(&mut self, ev: KeyEvent, now: Instant) -> KeyDecision {
        self.pending_binding = None;
        let pass = KeyDecision::plain(InputAction::PassThrough);
        if !ev.is_key_down
            && (ev.vk == vk::LWIN
                || (matches!(ev.vk, vk::SHIFT | vk::LSHIFT | vk::RSHIFT)
                    && ![vk::SHIFT, vk::LSHIFT, vk::RSHIFT].iter().any(|&key| {
                        key != ev.vk && self.keys[usize::from(key)] == KeyState::Passed
                    }))
                || self.held_direction.is_some_and(|(key, _, _)| key == ev.vk))
        {
            self.held_direction = None;
        }
        if ev.vk == vk::LWIN {
            if ev.is_key_down {
                if !self.win_down() {
                    // Swallowed keys have no OS key state to reconcile. A
                    // fresh Win gesture may reuse one after a missed release,
                    // but a delayed key-up still belongs to MotionWM.
                    for arrow in [vk::LEFT, vk::RIGHT, vk::UP, vk::DOWN] {
                        let state = &mut self.keys[usize::from(arrow)];
                        if matches!(state, KeyState::Consumed | KeyState::Resize) {
                            *state = KeyState::PreviousGesture;
                        }
                    }
                    for state in &mut self.keys[usize::from(vk::KEY_0)..=usize::from(vk::KEY_9)] {
                        if *state == KeyState::WorkspaceDigit {
                            *state = KeyState::PreviousGesture;
                        }
                    }
                    self.win = if self.keys.iter().all(|&key| key == KeyState::Up) {
                        WinGesture::Bare
                    } else {
                        WinGesture::Used
                    };
                }
                return pass;
            }
            return match std::mem::replace(&mut self.win, WinGesture::Up) {
                WinGesture::Bare => KeyDecision {
                    action: InputAction::ToggleWincast,
                    mask: StartMask::Release,
                },
                WinGesture::MaskPending => KeyDecision {
                    action: InputAction::PassThrough,
                    // The chord mask failed. Queue the retry and release as a
                    // single ordered batch, passing the real up on failure.
                    mask: StartMask::Release,
                },
                _ => pass,
            };
        }

        if self.win == WinGesture::Bare {
            self.win = WinGesture::Used;
        }
        let index = usize::from(ev.vk);
        let Some(&state) = self.keys.get(index) else {
            return pass;
        };
        if !ev.is_key_down {
            self.keys[index] = KeyState::Up;
            return match state {
                KeyState::Resize => KeyDecision::plain(InputAction::Release),
                KeyState::Consumed | KeyState::WorkspaceDigit | KeyState::PreviousGesture => {
                    KeyDecision::plain(InputAction::Consume)
                }
                _ => pass,
            };
        }

        match state {
            KeyState::Passed => return pass,
            KeyState::Consumed => {
                // Only OS repeats of the original chord may advance a held direction.
                if let Some((key, action, last)) = self.held_direction
                    && key == ev.vk
                    && now.saturating_duration_since(last) >= Duration::from_millis(90)
                    && self.binding(key) == action
                {
                    self.held_direction = Some((key, action, now));
                    return KeyDecision::plain(action);
                }
                return KeyDecision::plain(InputAction::Consume);
            }
            KeyState::Resize => {
                return KeyDecision::plain(match self.binding(ev.vk) {
                    InputAction::Command(command @ ManagerCommand::Resize { .. }) => {
                        InputAction::Repeat(command)
                    }
                    _ => InputAction::Consume,
                });
            }
            KeyState::WorkspaceDigit => return KeyDecision::plain(InputAction::Consume),
            KeyState::PreviousGesture
                if !self.win_down()
                    || (vk_to_local_workspace(ev.vk).is_some()
                        && !self.is_workspace_digit(ev.vk)) =>
            {
                return KeyDecision::plain(InputAction::Consume);
            }
            KeyState::Up | KeyState::PreviousGesture => {}
        }

        let action = self.binding(ev.vk);
        self.held_direction = match action {
            InputAction::Command(
                ManagerCommand::MoveDirection { .. }
                | ManagerCommand::SwapDirection { .. }
                | ManagerCommand::FocusDirection { .. },
            ) => Some((ev.vk, action, now)),
            _ => None,
        };
        self.keys[index] = match action {
            InputAction::PassThrough => KeyState::Passed,
            InputAction::Command(ManagerCommand::Resize { .. }) => KeyState::Resize,
            InputAction::Command(ManagerCommand::SwitchWorkspace { .. })
                if self.win_down() && self.is_workspace_digit(ev.vk) =>
            {
                KeyState::WorkspaceDigit
            }
            _ => KeyState::Consumed,
        };
        if action != InputAction::PassThrough && self.win == WinGesture::Used {
            self.win = WinGesture::MaskPending;
            KeyDecision {
                action,
                mask: StartMask::Chord,
            }
        } else {
            KeyDecision::plain(action)
        }
    }

    fn binding(&mut self, key: u16) -> InputAction {
        let held = |vk: u16| self.keys[usize::from(vk)] == KeyState::Passed;
        let shift = held(vk::SHIFT) || held(vk::LSHIFT) || held(vk::RSHIFT);
        let alt = held(vk::ALT) || held(vk::LALT) || held(vk::RALT);
        if alt && key == vk::TAB {
            self.change_mode(bindings::Mode::Custom(None));
            return InputAction::PassThrough;
        }
        let ctrl = held(vk::CTRL) || held(vk::LCTRL) || held(vk::RCTRL);
        if held(vk::RWIN) || vk::is_modifier(key) {
            return InputAction::PassThrough;
        }

        if let Some(a) = self.configured(key, shift, alt, ctrl) {
            return a;
        }
        if ctrl {
            return InputAction::PassThrough;
        }
        if self.win_down() {
            if alt {
                if let Some(direction) = vk_arrow_direction(key) {
                    return InputAction::Command(if shift {
                        ManagerCommand::Preselect(Some(direction))
                    } else {
                        ManagerCommand::Stack(direction)
                    });
                }
                if !shift {
                    if let Some(workspace) = vk_to_local_workspace(key) {
                        return InputAction::Command(ManagerCommand::SendToWorkspace {
                            monitor: None,
                            workspace,
                        });
                    }
                    if matches!(key, vk::OEM_4 | vk::OEM_6) {
                        return InputAction::Command(ManagerCommand::CycleStack {
                            reverse: key == vk::OEM_4,
                        });
                    }
                    if key == 0x53 {
                        return InputAction::Command(ManagerCommand::Layout(Some(
                            crate::model::LayoutMode::Scrolling,
                        )));
                    }
                    if key == 0x55 {
                        return InputAction::Command(ManagerCommand::Unstack);
                    }
                }
                return InputAction::PassThrough;
            }
            if let Some(ws) = vk_to_local_workspace(key) {
                return if shift {
                    InputAction::Command(ManagerCommand::MoveAndFollow {
                        window: None,
                        monitor: None,
                        workspace: ws,
                    })
                } else {
                    InputAction::Command(ManagerCommand::SwitchWorkspace {
                        monitor: None,
                        workspace: ws,
                    })
                };
            }

            if let Some(direction) = vk_arrow_direction(key) {
                return InputAction::Command(if shift {
                    ManagerCommand::SwapDirection { direction }
                } else {
                    ManagerCommand::MoveDirection { direction }
                });
            }

            if !shift {
                if let Some(dir) = vk_hjkl_direction(key) {
                    return InputAction::Command(ManagerCommand::FocusDirection { direction: dir });
                }
                match key {
                    8 => return InputAction::Command(ManagerCommand::RecentWorkspace),
                    vk::OEM_4 | vk::OEM_6 => {
                        return InputAction::Command(ManagerCommand::CycleLayout {
                            reverse: key == vk::OEM_4,
                        });
                    }
                    vk::KEY_Q => {
                        return InputAction::Command(ManagerCommand::CloseWindow { window: None });
                    }
                    vk::KEY_M => {
                        return InputAction::Command(ManagerCommand::ToggleMinimized);
                    }
                    _ => {}
                }
            }
            return InputAction::PassThrough;
        }

        // Resize mode (Alt + Shift + E): H/J/K/L or arrows resize; Esc/Enter exits.
        if self.resize_mode && !shift && !alt {
            let step = self.resize_step_percent;
            return match key {
                vk::ESCAPE | vk::RETURN => {
                    self.change_mode(bindings::Mode::Custom(None));
                    InputAction::Consume
                }
                vk::KEY_H | vk::LEFT => InputAction::Command(ManagerCommand::Resize {
                    axis: ResizeAxis::Width,
                    delta_percent: -step,
                }),
                vk::KEY_L | vk::RIGHT => InputAction::Command(ManagerCommand::Resize {
                    axis: ResizeAxis::Width,
                    delta_percent: step,
                }),
                vk::KEY_K | vk::UP => InputAction::Command(ManagerCommand::Resize {
                    axis: ResizeAxis::Height,
                    delta_percent: step,
                }),
                vk::KEY_J | vk::DOWN => InputAction::Command(ManagerCommand::Resize {
                    axis: ResizeAxis::Height,
                    delta_percent: -step,
                }),
                _ => InputAction::Consume,
            };
        }

        // Alt / Alt+Shift chords.
        if alt {
            let step = self.resize_step_percent;
            if shift {
                return match key {
                    vk::KEY_F => InputAction::Command(ManagerCommand::ToggleFullscreen),
                    vk::OEM_PLUS => InputAction::Command(ManagerCommand::Resize {
                        axis: ResizeAxis::Height,
                        delta_percent: step,
                    }),
                    vk::OEM_MINUS => InputAction::Command(ManagerCommand::Resize {
                        axis: ResizeAxis::Height,
                        delta_percent: -step,
                    }),
                    vk::KEY_E => {
                        self.change_mode(bindings::Mode::Resize);
                        InputAction::Consume
                    }
                    vk::KEY_R => InputAction::Redraw,
                    vk::KEY_O => InputAction::ReloadConfig,
                    vk::KEY_Q => InputAction::ExitManager,
                    _ => InputAction::PassThrough,
                };
            }
            return match key {
                vk::KEY_T => InputAction::Command(ManagerCommand::ToggleFloating),
                vk::KEY_X => InputAction::Command(ManagerCommand::ToggleSplitAxis),
                vk::KEY_P => InputAction::Command(ManagerCommand::TogglePause),
                vk::OEM_PLUS => InputAction::Command(ManagerCommand::Resize {
                    axis: ResizeAxis::Width,
                    delta_percent: step,
                }),
                vk::OEM_MINUS => InputAction::Command(ManagerCommand::Resize {
                    axis: ResizeAxis::Width,
                    delta_percent: -step,
                }),
                _ => InputAction::PassThrough,
            };
        }

        InputAction::PassThrough
    }
}

fn vk_to_local_workspace(key: u16) -> Option<u8> {
    match key {
        vk::KEY_1 => Some(1),
        vk::KEY_2 => Some(2),
        vk::KEY_3 => Some(3),
        vk::KEY_4 => Some(4),
        vk::KEY_5 => Some(5),
        vk::KEY_6 => Some(6),
        vk::KEY_7 => Some(7),
        vk::KEY_8 => Some(8),
        vk::KEY_9 => Some(9),
        vk::KEY_0 => Some(10),
        _ => None,
    }
}

fn vk_hjkl_direction(key: u16) -> Option<Direction> {
    match key {
        vk::KEY_H => Some(Direction::Left),
        vk::KEY_J => Some(Direction::Down),
        vk::KEY_K => Some(Direction::Up),
        vk::KEY_L => Some(Direction::Right),
        _ => None,
    }
}

fn vk_arrow_direction(key: u16) -> Option<Direction> {
    match key {
        vk::LEFT => Some(Direction::Left),
        vk::DOWN => Some(Direction::Down),
        vk::UP => Some(Direction::Up),
        vk::RIGHT => Some(Direction::Right),
        _ => None,
    }
}

/// The launcher and its hidden message receiver belong to the same process.
#[cfg(windows)]
pub(crate) fn wincast_receiver() -> Result<windows::Win32::Foundation::HWND, String> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, HWND_MESSAGE};
    use windows::core::w;
    unsafe {
        FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            w!("WincastMessageWindow"),
            w!("Wincast"),
        )
    }
    .map_err(|err| format!("Wincast message window unavailable: {err}"))
}

#[cfg(windows)]
pub fn broadcast_wincast_toggle(message_name: &str) -> Result<(), String> {
    broadcast_wincast_toggle_cached(message_name, &mut None)
}

#[cfg(windows)]
pub(crate) fn broadcast_wincast_toggle_cached(
    name: &str,
    cache: &mut Option<(String, u32)>,
) -> Result<(), String> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, RegisterWindowMessageW};
    use windows::core::HSTRING;

    let msg = match cache {
        Some((key, id)) if key == name => *id,
        _ => {
            let id = unsafe { RegisterWindowMessageW(&HSTRING::from(name)) };
            if id == 0 {
                return Err(format!("RegisterWindowMessageW('{name}') failed"));
            }
            *cache = Some((name.to_owned(), id));
            id
        }
    };
    let hwnd = wincast_receiver()?;
    unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)) }
        .map_err(|e| format!("Wincast toggle failed: {e}"))
}

/// Queries the current cursor position in physical pixels for cursor-monitor launcher routing.
#[cfg(windows)]
pub fn cursor_position() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt) }.ok()?;
    Some((pt.x, pt.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_passed_app_presses_advance_activity() {
        let mut router = HotkeyRouter::default();
        let mut activity = 0;
        for (vk, is_key_down, expected) in [
            (vk::LWIN, true, 0),
            (vk::KEY_H, true, 0),
            (vk::KEY_H, false, 0),
            (vk::LWIN, false, 0),
            (vk::LWIN, true, 0),
            (vk::LWIN, false, 0),
            (vk::LSHIFT, true, 0),
            (vk::KEY_H, true, 1),
            (vk::KEY_H, false, 1),
            (vk::LSHIFT, false, 1),
        ] {
            let ev = KeyEvent { vk, is_key_down };
            let (decision, _) = router.route_input(ev);
            activity += u64::from(decision.is_app_key_press(ev));
            assert_eq!(activity, expected, "{ev:?}");
        }
    }

    #[test]
    fn held_directions_repeat_at_a_bounded_rate_and_taps_are_immediate() {
        for (key, shifted, command) in [
            (
                vk::RIGHT,
                false,
                ManagerCommand::MoveDirection {
                    direction: Direction::Right,
                },
            ),
            (
                vk::LEFT,
                true,
                ManagerCommand::SwapDirection {
                    direction: Direction::Left,
                },
            ),
            (
                vk::KEY_J,
                false,
                ManagerCommand::FocusDirection {
                    direction: Direction::Down,
                },
            ),
        ] {
            let mut router = HotkeyRouter::default();
            let start = Instant::now();
            let mut send = |vk, is_key_down, ms| {
                router.route_at(
                    KeyEvent { vk, is_key_down },
                    start + Duration::from_millis(ms),
                )
            };
            send(vk::LWIN, true, 0);
            if shifted {
                send(vk::LSHIFT, true, 0);
                send(vk::RSHIFT, true, 0);
            }
            let action = InputAction::Command(command);
            assert_eq!(send(key, true, 0).action, action);
            if shifted {
                send(vk::RSHIFT, false, 50);
            }
            assert_eq!(send(key, true, 300), KeyDecision::plain(action));
            assert_eq!(send(key, true, 330).action, InputAction::Consume);
            assert_eq!(send(key, true, 400).action, action);
            assert_eq!(send(key, false, 401).action, InputAction::Consume);
            assert_eq!(send(key, true, 402).action, action);
            send(if shifted { vk::LSHIFT } else { vk::LWIN }, false, 410);
            assert_eq!(send(key, true, 700).action, InputAction::Consume);
            assert_eq!(send(key, false, 720).action, InputAction::Consume);
        }
    }

    #[test]
    fn a_resize_key_that_stays_down_repeats_and_a_second_tap_does_not() {
        let mut router = HotkeyRouter::default();
        let mut key = |vk, is_key_down| router.on_key(KeyEvent { vk, is_key_down });
        let wider = ManagerCommand::Resize {
            axis: ResizeAxis::Width,
            delta_percent: 2,
        };
        key(vk::LALT, true);
        for _ in 0..2 {
            assert_eq!(key(vk::OEM_PLUS, true), InputAction::Command(wider));
            assert_eq!(key(vk::OEM_PLUS, true), InputAction::Repeat(wider));
            assert_eq!(key(vk::OEM_PLUS, true), InputAction::Repeat(wider));
            assert_eq!(key(vk::OEM_PLUS, false), InputAction::Release);
        }
        key(vk::OEM_PLUS, true);
        key(vk::LALT, false);
        assert_eq!(key(vk::OEM_PLUS, true), InputAction::Consume);
        assert_eq!(key(vk::OEM_PLUS, false), InputAction::Release);
        assert_eq!(
            key(vk::OEM_PLUS, false),
            InputAction::PassThrough,
            "only once"
        );
        assert_eq!(
            KeyboardInput::single(InputAction::Repeat(wider)).single_command(),
            Some(wider)
        );
    }

    #[test]
    fn a_new_win_press_can_reuse_a_workspace_digit_after_a_missed_release() {
        let mut router = HotkeyRouter::default();
        let mut key = |vk, is_key_down| router.on_key(KeyEvent { vk, is_key_down });
        let switch = InputAction::Command(ManagerCommand::SwitchWorkspace {
            monitor: None,
            workspace: 2,
        });
        key(vk::LWIN, true);
        assert_eq!(key(vk::KEY_2, true), switch);
        assert_eq!(key(vk::KEY_2, true), InputAction::Consume);
        key(vk::LWIN, false);
        // No 2-up arrived. Holding the digit alone must not switch again.
        assert_eq!(key(vk::KEY_2, true), InputAction::Consume);
        key(vk::LWIN, true);
        assert_eq!(key(vk::KEY_2, true), switch);
        assert_eq!(key(vk::KEY_2, false), InputAction::Consume);
        key(vk::LWIN, false);
        assert_eq!(key(vk::KEY_2, true), InputAction::PassThrough);
    }

    #[test]
    fn a_held_workspace_digit_cannot_move_a_window_on_the_next_win_shift_chord() {
        let mut router = HotkeyRouter::default();
        let mut key = |vk, is_key_down| router.on_key(KeyEvent { vk, is_key_down });
        key(vk::LWIN, true);
        key(vk::KEY_1, true);
        key(vk::LWIN, false);
        key(vk::LWIN, true);
        key(vk::LSHIFT, true);
        assert_eq!(key(vk::KEY_1, true), InputAction::Consume);
        assert_eq!(key(vk::KEY_1, false), InputAction::Consume);
        assert!(matches!(
            key(vk::KEY_1, true),
            InputAction::Command(ManagerCommand::MoveAndFollow { .. })
        ));
    }

    #[test]
    fn holding_close_never_repeats() {
        let mut router = HotkeyRouter::default();
        let now = Instant::now();
        let down = |vk| KeyEvent {
            vk,
            is_key_down: true,
        };
        router.route_at(down(vk::LWIN), now);
        assert!(matches!(
            router.route_at(down(vk::KEY_Q), now).action,
            InputAction::Command(ManagerCommand::CloseWindow { .. })
        ));
        assert_eq!(
            router
                .route_at(down(vk::KEY_Q), now + Duration::from_secs(2))
                .action,
            InputAction::Consume
        );
    }
}

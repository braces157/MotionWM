mod bindings;
pub mod labels;
mod sequence;
mod wheel;
use crate::commands::ManagerCommand;
use crate::layout::{Direction, ResizeAxis};
use crate::model::ColumnChange;
pub(crate) use bindings::Bindings;
pub use bindings::ModeChange;
pub use sequence::KeyboardInput;
pub(crate) use sequence::parse_launch_command;
use std::time::{Duration, Instant};
pub use wheel::{Wheel, WheelArea};

/// Win32 virtual key codes used by the native keyboard router.
pub mod vk {
    pub const LBUTTON: u16 = 0x01;
    pub const RBUTTON: u16 = 0x02;
    pub const MBUTTON: u16 = 0x04;
    pub const XBUTTON1: u16 = 0x05;
    pub const XBUTTON2: u16 = 0x06;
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
    pub const SPACE: u16 = 0x20;
    pub const PAGE_UP: u16 = 0x21;
    pub const PAGE_DOWN: u16 = 0x22;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const INSERT: u16 = 0x2D;
    pub const DELETE: u16 = 0x2E;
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
    pub const KEY_B: u16 = 0x42;
    pub const KEY_C: u16 = 0x43;
    pub const KEY_D: u16 = 0x44;
    pub const KEY_E: u16 = 0x45;
    pub const KEY_F: u16 = 0x46;
    pub const KEY_H: u16 = 0x48;
    pub const KEY_I: u16 = 0x49;
    pub const KEY_J: u16 = 0x4A;
    pub const KEY_K: u16 = 0x4B;
    pub const KEY_L: u16 = 0x4C;
    pub const KEY_M: u16 = 0x4D;
    pub const KEY_O: u16 = 0x4F;
    pub const KEY_P: u16 = 0x50;
    pub const KEY_Q: u16 = 0x51;
    pub const KEY_R: u16 = 0x52;
    pub const KEY_S: u16 = 0x53;
    pub const KEY_T: u16 = 0x54;
    pub const KEY_U: u16 = 0x55;
    pub const KEY_V: u16 = 0x56;
    pub const KEY_W: u16 = 0x57;
    pub const KEY_X: u16 = 0x58;
    pub const NUMPAD0: u16 = 0x60;
    pub const NUMPAD9: u16 = 0x69;
    pub const OEM_1: u16 = 0xBA; // ; / :
    pub const OEM_PLUS: u16 = 0xBB; // = / +
    pub const OEM_COMMA: u16 = 0xBC; // , / <
    pub const OEM_MINUS: u16 = 0xBD; // - / _
    pub const OEM_PERIOD: u16 = 0xBE; // . / >
    pub const OEM_2: u16 = 0xBF; // / / ?
    pub const OEM_3: u16 = 0xC0; // ` / ~
    pub const OEM_4: u16 = 0xDB; // [
    pub const OEM_5: u16 = 0xDC; // \
    pub const OEM_6: u16 = 0xDD; // ]
    pub const OEM_7: u16 = 0xDE; // ' / "
    pub const PACKET: u16 = 0xE7;
    // No keyboard has these. They stand for one step of the wheel of the mouse.
    pub const WHEEL_UP: u16 = 0x97;
    pub const WHEEL_DOWN: u16 = 0x98;
    pub const WHEEL_LEFT: u16 = 0x99;
    pub const WHEEL_RIGHT: u16 = 0x9A;

    /// Virtual keys that can safely be tracked in hook/router state.
    /// Excludes `0` (`GetAsyncKeyState(0)` permanently reports down on Win11),
    /// `VK_PACKET` (`0xE7`, synthesized by IMEs like EVKey64), and `>= 0xFF`.
    pub fn is_trackable(key: u16) -> bool {
        key != 0 && key != PACKET && key < 0xFF
    }

    /// Of the mouse.
    pub(crate) fn is_button(key: u16) -> bool {
        matches!(key, LBUTTON | RBUTTON | MBUTTON | XBUTTON1 | XBUTTON2)
    }

    pub(crate) fn is_wheel(key: u16) -> bool {
        matches!(key, WHEEL_UP..=WHEEL_RIGHT)
    }

    /// Whether it writes something, or moves within a text. Print Screen and the media keys do
    /// not.
    pub(super) fn types(key: u16) -> bool {
        matches!(
            key,
            0x08 | TAB
                | 0x20..=0x2B
                | 0x2D..=0x5A
                | 0x60..=0x6F
                | 0xBA..=0xC0
                | OEM_4..=0xE6
        )
    }

    pub(crate) fn is_modifier(key: u16) -> bool {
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

/// Somebody holds Win and presses a mouse button on a window, like in Hyprland.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Grab {
    pub window: isize,
    pub at: (i32, i32),
    /// The right button changes the size of the window. The left one takes it along.
    pub resizes: bool,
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
    /// The mouse takes hold of a window.
    Grab(Grab),
    /// The mouse button of that is up again.
    LetGo,
    /// Request redraw (Alt + Shift + R).
    Redraw,
    /// Show all workspaces at once, or go back to one (Win + O).
    ToggleOverview,
    /// Go back to one, if they are still there (Escape or Enter).
    LeaveOverview,
    /// Start desktop EasyMotion jump-label mode (Alt + J).
    JumpWindow,
    /// One alphanumeric label key pressed while Jump Mode or Overview jump labels are active.
    JumpKey(char),
    /// Backspace pressed while Jump Mode or Overview jump labels are active.
    JumpBackspace,
    /// Escape pressed while desktop Jump Mode is active.
    CancelJump,
    /// Open or step the live App Switcher (Alt + W / Alt + Shift + W / optional Alt + Tab).
    SwitcherStep {
        reverse: bool,
        scope: Option<crate::config::SwitcherScope>,
    },
    /// Cycle instances inside the currently selected grouped App Switcher card.
    SwitcherInstance { reverse: bool },
    /// Commit the currently selected App Switcher target (modifier release / Enter / Space).
    SwitcherCommit,
    /// Cancel the App Switcher without changing focus (Escape).
    SwitcherCancel,
    /// Show or hide the Windows taskbar (Alt + Shift + B).
    ToggleTaskbar,
    /// Reload TOML configuration (Alt + Shift + O).
    ReloadConfig,
    /// Restart the MotionWM tray and tiling session (`wm-reload-app`).
    ReloadApp,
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
    Grab,
    WorkspaceDigit,
    PreviousGesture,
}

/// Which modifiers are down, besides Win.
#[derive(Copy, Clone, Debug)]
struct Modifiers {
    shift: bool,
    alt: bool,
    ctrl: bool,
}

/// Which modifier is holding an interactive App Switcher session open.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SwitcherHold {
    Alt,
    Win,
    /// Opened without a held modifier (e.g. IPC or bare key); commits on Enter/click.
    Free,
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
    /// Whether Win and a mouse button take hold of windows.
    grabs_windows: bool,
    /// Active layout style: Hyprland (numbered workspaces), Niri (scrollable column strip),
    /// or Tags (dwm/MangoWM multi-tag bitmask views).
    style: crate::config::LayoutStyle,
    /// What the mouse button that goes down next would take hold of.
    aim: Option<Grab>,
    /// The display that the wheel turns above.
    below_wheel: Option<WheelArea>,
    /// When the wheel has last gone to another workspace.
    wheel_stepped: Option<Instant>,
    /// Whether bare Left Win taps are intercepted and routed to the launcher.
    bare_win_enabled: bool,
    /// The displays show all of their workspaces. Some keys and the wheel work without Win then.
    in_overview: bool,
    /// Whether letter/digit keys inside Overview emit `JumpKey` for EasyMotion labels.
    overview_jump_labels: bool,
    /// Explicitly triggered Overview jump session (e.g. `Alt+J` while `overview_jump_labels = false`).
    overview_jump_active: bool,
    /// Desktop EasyMotion jump-label capture mode (`Alt+J`).
    jump_mode: bool,
    /// Monotonic session counter guarding `switcher_hold` against stale runtime commits/cancels.
    switcher_epoch: u64,
    /// Active live App Switcher session and the modifier whose release commits it.
    switcher_hold: Option<SwitcherHold>,
    /// Opt-in: capture `Alt+Tab` / `Alt+Shift+Tab` for MotionWM's App Switcher.
    replace_alt_tab: bool,
}

impl Default for HotkeyRouter {
    fn default() -> Self {
        Self::new(2)
    }
}

const MOUSE_BUTTONS: [u16; 5] = [
    vk::LBUTTON,
    vk::RBUTTON,
    vk::MBUTTON,
    vk::XBUTTON1,
    vk::XBUTTON2,
];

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
            grabs_windows: true,
            style: crate::config::LayoutStyle::Hyprland,
            aim: None,
            below_wheel: None,
            wheel_stepped: None,
            bare_win_enabled: true,
            in_overview: false,
            overview_jump_labels: true,
            overview_jump_active: false,
            jump_mode: false,
            switcher_epoch: 0,
            switcher_hold: None,
            replace_alt_tab: false,
        }
    }

    pub fn set_bare_win_enabled(&mut self, on: bool) {
        self.bare_win_enabled = on;
    }

    pub fn bare_win_enabled(&self) -> bool {
        self.bare_win_enabled
    }

    pub fn set_in_overview(&mut self, on: bool) {
        self.in_overview = on;
        if !on {
            self.overview_jump_active = false;
        }
    }

    pub fn in_overview(&self) -> bool {
        self.in_overview
    }

    pub fn set_overview_jump_active(&mut self, on: bool) {
        self.overview_jump_active = on;
    }

    pub fn overview_jump_active(&self) -> bool {
        self.overview_jump_active
    }

    pub fn set_jump_mode(&mut self, on: bool) {
        self.jump_mode = on;
    }

    pub fn in_jump_mode(&self) -> bool {
        self.jump_mode
    }

    pub fn set_switcher_active(&mut self, hold: Option<SwitcherHold>) -> u64 {
        if hold.is_some() {
            self.switcher_epoch = self.switcher_epoch.wrapping_add(1);
        }
        self.switcher_hold = hold;
        self.switcher_epoch
    }

    /// Clears `switcher_hold` only when `expected_epoch` matches the active session (or is `None`),
    /// preventing a stale commit/cancel from dropping a newer session's hold.
    pub fn clear_switcher_active_if(&mut self, expected_epoch: Option<u64>) -> bool {
        if expected_epoch.is_none_or(|e| e == self.switcher_epoch) {
            self.switcher_hold = None;
            true
        } else {
            false
        }
    }

    pub fn switcher_epoch(&self) -> u64 {
        self.switcher_epoch
    }

    pub fn switcher_hold(&self) -> Option<SwitcherHold> {
        self.switcher_hold
    }

    pub fn set_overview_jump_labels(&mut self, on: bool) {
        self.overview_jump_labels = on;
    }

    pub fn set_replace_alt_tab(&mut self, on: bool) {
        self.replace_alt_tab = on;
    }

    pub fn set_grabs_windows(&mut self, on: bool) {
        self.grabs_windows = on;
    }

    pub fn grabs_windows(&self) -> bool {
        self.grabs_windows
    }

    /// Whether a mouse button holds a window.
    pub fn holds_window(&self) -> bool {
        let is_grab = |&button: &u16| self.keys[usize::from(button)] == KeyState::Grab;
        [vk::LBUTTON, vk::RBUTTON].iter().any(is_grab)
    }

    /// The drag is over, but the button is still down. Its release belongs to nobody then, and
    /// the other button to the apps again.
    pub fn end_hold(&mut self) {
        for button in [vk::LBUTTON, vk::RBUTTON] {
            let state = &mut self.keys[usize::from(button)];
            if *state == KeyState::Grab {
                *state = KeyState::Consumed;
            }
        }
    }

    /// Nobody will see the release of the buttons.
    pub fn forget_buttons(&mut self) {
        for button in MOUSE_BUTTONS {
            self.keys[usize::from(button)] = KeyState::Up;
        }
    }

    pub fn owns_a_button(&self) -> bool {
        MOUSE_BUTTONS.iter().any(|&button| self.owns_button(button))
    }

    /// Whether a configured mouse button or wheel shortcut is active for `mods` in the current mode.
    pub fn binds_mouse_for(&self, mods: u8) -> bool {
        self.switcher_hold.is_none()
            && !self.jump_mode
            && !self.is_held(vk::RWIN)
            && self.bindings.binds_mouse_for(self.custom_mode, mods)
    }

    /// Whether pressing `button` with the current modifiers would match an active
    /// configured mouse binding (excluding `unbind` / `PassThrough`).
    pub fn has_configured_button_binding(&self, button: u16) -> bool {
        if !vk::is_button(button)
            || self.switcher_hold.is_some()
            || self.jump_mode
            || self.is_held(vk::RWIN)
        {
            return false;
        }
        self.is_bound(button, self.modifiers()) == Some(true)
    }

    /// Whether pressing `button` with the current modifiers has any configured entry
    /// (including explicit `unbind`, so `Win+MouseLeft = "unbind"` still marks `Win` as used).
    pub fn has_configured_button_entry(&self, button: u16) -> bool {
        if !vk::is_button(button)
            || self.switcher_hold.is_some()
            || self.jump_mode
            || self.is_held(vk::RWIN)
        {
            return false;
        }
        self.is_bound(button, self.modifiers()).is_some()
    }

    /// Whether pressing `button` with the current modifiers would initiate a default `Win+drag`
    /// grab rather than triggering a custom mouse binding or passing through.
    pub fn would_grab_button(&self, button: u16) -> bool {
        if !matches!(button, vk::LBUTTON | vk::RBUTTON)
            || !self.grabs_windows
            || self.holds_window()
            || self.switcher_hold.is_some()
            || self.jump_mode
            || self.is_held(vk::RWIN)
        {
            return false;
        }
        let held = self.modifiers();
        self.win_down()
            && !held.shift
            && !held.alt
            && !held.ctrl
            && self.is_bound(button, held).is_none()
    }

    /// Whether the release of this mouse button belongs to MotionWM.
    pub fn owns_button(&self, button: u16) -> bool {
        matches!(
            self.keys[usize::from(button)],
            KeyState::Grab | KeyState::Consumed | KeyState::Resize
        )
    }

    /// A mouse button is a key like all others, but it goes down on a window. Tell that first.
    pub fn aim_at(&mut self, window: Option<Grab>) {
        self.aim = window;
    }

    pub fn custom_mode_id(&self) -> (bool, Option<usize>) {
        (self.resize_mode, self.custom_mode)
    }
    pub fn in_resize_mode(&self) -> bool {
        self.resize_mode
    }

    pub fn disable_binding_mode(&mut self, name: &str) -> bool {
        if (self.resize_mode && name.eq_ignore_ascii_case("resize"))
            || self
                .mode_name()
                .is_some_and(|m| m.eq_ignore_ascii_case(name))
        {
            self.change_mode(bindings::Mode::Custom(None));
            true
        } else {
            false
        }
    }

    pub fn set_resize_step_percent(&mut self, step: i32) {
        self.resize_step_percent = step.clamp(1, 25);
    }

    pub fn reset_modifiers(&mut self) {
        let bindings = std::mem::take(&mut self.bindings);
        let epoch = self.mode_epoch;
        let switcher_epoch = self.switcher_epoch;
        let grabs_windows = self.grabs_windows;
        let style = self.style;
        let bare_win_enabled = self.bare_win_enabled;
        let in_overview = self.in_overview;
        let overview_jump_labels = self.overview_jump_labels;
        let overview_jump_active = self.overview_jump_active;
        let replace_alt_tab = self.replace_alt_tab;
        *self = Self::new(self.resize_step_percent);
        self.mode_epoch = epoch.wrapping_add(1);
        self.switcher_epoch = switcher_epoch.wrapping_add(1);
        self.bindings = bindings;
        self.grabs_windows = grabs_windows;
        self.style = style;
        self.bare_win_enabled = bare_win_enabled;
        self.in_overview = in_overview;
        self.overview_jump_labels = overview_jump_labels;
        self.overview_jump_active = overview_jump_active;
        self.replace_alt_tab = replace_alt_tab;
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
        self.sync_win_key(is_physically_down(vk::LWIN));
        self.sync_non_win_passed_keys(is_physically_down);
    }

    pub(crate) fn sync_win_key(&mut self, win_is_down: bool) {
        if self.win_down() && !win_is_down {
            self.win = WinGesture::Up;
            self.held_direction = None;
        }
    }

    pub(crate) fn sync_non_win_passed_keys(&mut self, is_physically_down: impl Fn(u16) -> bool) {
        for (vk_idx, state) in self.keys.iter_mut().enumerate() {
            let key = vk_idx as u16;
            if *state == KeyState::Passed && (!vk::is_trackable(key) || !is_physically_down(key)) {
                *state = KeyState::Up;
            }
        }
    }

    pub(crate) fn is_alt_held(&self) -> bool {
        [vk::ALT, vk::LALT, vk::RALT]
            .into_iter()
            .any(|key| self.is_held(key))
    }

    /// Whether `key` resolves to a non-destructive `Win` chord under the
    /// currently held modifiers, so a hook-observed `LWIN` hold can survive
    /// without an OS `GetAsyncKeyState(LWIN)` snapshot (while never risking an
    /// accidental close, exit, or custom launch from a stale press).
    pub(crate) fn is_safe_held_win_chord(&self, key: u16) -> bool {
        if !self.win_down()
            || self.is_held(vk::RWIN)
            || vk::is_modifier(key)
            || vk::is_button(key)
            || vk::is_wheel(key)
        {
            return false;
        }
        let held = self.modifiers();
        if held.alt && key == vk::TAB {
            return false;
        }
        if let Some(safe) = self.configured_win_chord_is_safe(key, held) {
            return safe;
        }
        !matches!(
            self.default_win_binding(key, held),
            InputAction::PassThrough
                | InputAction::ExitManager
                | InputAction::Command(
                    ManagerCommand::CloseWindow { .. } | ManagerCommand::CloseAll,
                )
        )
    }

    /// Reconciles all tracked key states across a UIPI focus boundary where an
    /// elevated window (e.g., Wincast or Task Manager) may have hidden key-ups.
    pub fn reconcile_after_uipi(&mut self, is_physically_down: impl Fn(u16) -> bool) {
        if self.win_down() && !is_physically_down(vk::LWIN) {
            self.win = WinGesture::Up;
            self.held_direction = None;
        }
        // First reconcile Win and non-consumed keys so modifiers reflect physical state.
        for (vk_idx, state) in self.keys.iter_mut().enumerate() {
            let key = vk_idx as u16;
            match *state {
                KeyState::Up | KeyState::Consumed => {}
                KeyState::Grab => {
                    if !is_physically_down(key) {
                        *state = KeyState::Up;
                    }
                }
                KeyState::Passed => {
                    if !vk::is_trackable(key) || !is_physically_down(key) {
                        *state = KeyState::Up;
                    }
                }
                KeyState::Resize | KeyState::WorkspaceDigit | KeyState::PreviousGesture => {
                    *state = KeyState::Up;
                }
            }
        }
        // Windows does not update GetAsyncKeyState for keys swallowed by WH_KEYBOARD_LL.
        // Preserve Consumed while the key is physically down OR its current chord would
        // still consume/re-trigger on OS repeat; clear it once the chord's modifiers are up.
        for vk_idx in 0..self.keys.len() {
            if self.keys[vk_idx] == KeyState::Consumed {
                let key = vk_idx as u16;
                if !is_physically_down(key) && !self.would_consume(key) {
                    self.keys[vk_idx] = KeyState::Up;
                }
            }
        }
        if self
            .held_direction
            .is_some_and(|(key, _, _)| self.keys[usize::from(key)] == KeyState::Up)
        {
            self.held_direction = None;
        }
    }

    /// Clears transient modal state and reconciles held/Win keys against physical OS
    /// state during a `WH_KEYBOARD_LL` reinstall, preserving repeat suppression for
    /// swallowed chords that remain physically held.
    pub fn reconcile_for_reinstall(&mut self, is_physically_down: impl Fn(u16) -> bool) {
        self.pending_binding = None;
        self.aim = None;
        self.below_wheel = None;
        self.wheel_stepped = None;
        self.held_direction = None;
        self.resize_mode = false;
        self.custom_mode = None;
        self.mode_epoch = self.mode_epoch.wrapping_add(1);
        self.jump_mode = false;
        if self.switcher_hold.take().is_some() {
            self.switcher_epoch = self.switcher_epoch.wrapping_add(1);
        }
        if self.win_down() && !is_physically_down(vk::LWIN) {
            self.win = WinGesture::Up;
        }
        for (vk_idx, state) in self.keys.iter_mut().enumerate() {
            let key = vk_idx as u16;
            match *state {
                KeyState::Grab if !is_physically_down(key) => *state = KeyState::Up,
                KeyState::Passed if !vk::is_trackable(key) || !is_physically_down(key) => {
                    *state = KeyState::Up;
                }
                _ => {}
            }
        }
        for vk_idx in 0..self.keys.len() {
            let key = vk_idx as u16;
            match self.keys[vk_idx] {
                KeyState::Consumed | KeyState::Resize => {
                    if !is_physically_down(key) && !self.would_consume(key) {
                        self.keys[vk_idx] = KeyState::Up;
                    }
                }
                KeyState::WorkspaceDigit | KeyState::PreviousGesture => {
                    if !self.win_down() && !is_physically_down(key) {
                        self.keys[vk_idx] = KeyState::Up;
                    }
                }
                KeyState::Up | KeyState::Passed | KeyState::Grab => {}
            }
        }
    }

    /// Pure read-only check of whether pressing `key` with the current modifiers/mode
    /// would match a consuming binding rather than passing through to applications.
    fn would_consume(&self, key: u16) -> bool {
        let held = self.modifiers();
        let Modifiers { shift, alt, ctrl } = held;
        if (alt && key == vk::TAB && !self.replace_alt_tab && self.switcher_hold.is_none())
            || self.is_held(vk::RWIN)
            || vk::is_modifier(key)
            || vk::is_button(key)
            || vk::is_wheel(key)
        {
            return false;
        }
        if self.jump_mode || self.switcher_hold.is_some() {
            return true;
        }
        if let Some(bound) = self.is_bound(key, held) {
            return bound;
        }
        let no_mods = !self.win_down() && !shift && !alt && !ctrl;
        if self.custom_mode.is_some() && no_mods {
            return true;
        }
        if self.win_down() {
            return self.default_win_binding(key, held) != InputAction::PassThrough;
        }
        if ctrl {
            return false;
        }
        if self.resize_mode && !shift && !alt {
            return true;
        }
        if alt {
            if key == vk::TAB && self.replace_alt_tab {
                return true;
            }
            return if shift {
                matches!(
                    key,
                    vk::KEY_F
                        | vk::KEY_T
                        | vk::KEY_S
                        | vk::KEY_M
                        | vk::KEY_W
                        | vk::OEM_PLUS
                        | vk::OEM_MINUS
                        | vk::OEM_COMMA
                        | vk::OEM_PERIOD
                        | vk::KEY_E
                        | vk::KEY_B
                        | vk::KEY_R
                        | vk::KEY_O
                        | vk::KEY_Q
                )
            } else {
                matches!(
                    key,
                    vk::KEY_T
                        | vk::KEY_X
                        | vk::KEY_P
                        | vk::KEY_J
                        | vk::KEY_W
                        | vk::OEM_PLUS
                        | vk::OEM_MINUS
                        | vk::OEM_COMMA
                        | vk::OEM_PERIOD
                )
            };
        }
        if self.in_overview {
            return overview_key(
                key,
                shift,
                self.overview_jump_labels || self.overview_jump_active,
            ) != InputAction::PassThrough;
        }
        false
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
            InputAction::PassThrough | InputAction::Consume => {
                self.pending_binding.take().map(|p| {
                    if p.contains_switcher_lifecycle() {
                        p.with_switcher_epoch(Some(self.switcher_epoch))
                    } else {
                        p
                    }
                })
            }
            action => {
                let single = KeyboardInput::single(action);
                Some(if single.contains_switcher_lifecycle() {
                    single.with_switcher_epoch(Some(self.switcher_epoch))
                } else {
                    single
                })
            }
        };
        (decision, input)
    }

    fn route_at(&mut self, ev: KeyEvent, now: Instant) -> KeyDecision {
        self.pending_binding = None;
        let pass = KeyDecision::plain(InputAction::PassThrough);
        if !vk::is_trackable(ev.vk) {
            return pass;
        }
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
            let prev_win = std::mem::replace(&mut self.win, WinGesture::Up);
            if self.switcher_hold == Some(SwitcherHold::Win) {
                self.switcher_hold = None;
                self.pending_binding = Some(KeyboardInput::single(InputAction::SwitcherCommit));
                return match prev_win {
                    WinGesture::MaskPending => KeyDecision {
                        action: InputAction::PassThrough,
                        mask: StartMask::Release,
                    },
                    _ => pass,
                };
            }
            return match prev_win {
                WinGesture::Bare => {
                    // Start or the launcher gets the next keys, even before it is there.
                    self.in_overview = false;
                    self.overview_jump_active = false;
                    let was_jump = std::mem::take(&mut self.jump_mode);
                    if self.bare_win_enabled {
                        KeyDecision {
                            action: InputAction::ToggleWincast,
                            mask: StartMask::Release,
                        }
                    } else {
                        if was_jump {
                            self.pending_binding =
                                Some(KeyboardInput::single(InputAction::CancelJump));
                        }
                        pass
                    }
                }
                WinGesture::MaskPending => KeyDecision {
                    action: InputAction::PassThrough,
                    // The chord mask failed, or the mouse holds a window. Queue the retry
                    // and release as a single ordered batch, passing the real up on failure.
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
            if matches!(ev.vk, vk::ALT | vk::LALT | vk::RALT)
                && self.switcher_hold == Some(SwitcherHold::Alt)
                && !self.is_alt_held()
            {
                self.switcher_hold = None;
                self.pending_binding = Some(KeyboardInput::single(InputAction::SwitcherCommit));
            }
            return match state {
                KeyState::Resize => KeyDecision::plain(InputAction::Release),
                KeyState::Grab => KeyDecision::plain(InputAction::LetGo),
                KeyState::Consumed | KeyState::WorkspaceDigit | KeyState::PreviousGesture => {
                    KeyDecision::plain(InputAction::Consume)
                }
                _ => pass,
            };
        }

        match state {
            // A button does not repeat. If it goes down again, nobody has seen its release.
            _ if vk::is_button(ev.vk) => self.keys[index] = KeyState::Up,
            _ if vk::is_wheel(ev.vk) => return self.turn_wheel(ev.vk, now),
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
                    InputAction::Command(
                        command @ (ManagerCommand::Resize { .. }
                        | ManagerCommand::ResizeStep { .. }
                        | ManagerCommand::ResizePx { .. }),
                    ) => InputAction::Repeat(command),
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
            KeyState::Up | KeyState::PreviousGesture | KeyState::Grab => {}
        }

        let action = self.binding(ev.vk);
        let starts_switcher = matches!(action, InputAction::SwitcherStep { .. })
            || self
                .pending_binding
                .as_ref()
                .is_some_and(|p| p.switcher_step_action().is_some());
        if starts_switcher && self.switcher_hold.is_none() {
            self.switcher_epoch = self.switcher_epoch.wrapping_add(1);
            self.switcher_hold = Some(if self.is_alt_held() {
                SwitcherHold::Alt
            } else if self.win_down() {
                SwitcherHold::Win
            } else {
                SwitcherHold::Free
            });
        }
        self.held_direction = match action {
            InputAction::Command(
                ManagerCommand::MoveDirection { .. }
                | ManagerCommand::SwapDirection { .. }
                | ManagerCommand::FocusDirection { .. },
            )
            | InputAction::SwitcherStep { .. }
            | InputAction::SwitcherInstance { .. } => Some((ev.vk, action, now)),
            _ => None,
        };
        self.keys[index] = match action {
            InputAction::PassThrough => KeyState::Passed,
            InputAction::Command(
                ManagerCommand::Resize { .. }
                | ManagerCommand::ResizeStep { .. }
                | ManagerCommand::ResizePx { .. },
            ) => KeyState::Resize,
            InputAction::Grab(_) => KeyState::Grab,
            InputAction::Command(
                ManagerCommand::SwitchWorkspace { .. } | ManagerCommand::ViewTag { .. },
            ) if self.win_down() && self.is_workspace_digit(ev.vk) => KeyState::WorkspaceDigit,
            _ => KeyState::Consumed,
        };
        if matches!(action, InputAction::Grab(_)) {
            // Left Win repeats during the drag, because no other key goes down. For Windows, it
            // would be alone again after each of them. So only its release keeps Start closed.
            self.win = WinGesture::MaskPending;
            KeyDecision::plain(action)
        } else if action != InputAction::PassThrough && self.win == WinGesture::Used {
            self.win = WinGesture::MaskPending;
            KeyDecision {
                action,
                mask: StartMask::Chord,
            }
        } else {
            KeyDecision::plain(action)
        }
    }

    /// One step of the wheel. It is over at once, and nobody sees a release.
    fn turn_wheel(&mut self, key: u16, now: Instant) -> KeyDecision {
        let mut action = self.binding(key);
        if matches!(
            action,
            InputAction::Command(
                ManagerCommand::StepWorkspace { .. } | ManagerCommand::SendStepWorkspace { .. }
            )
        ) && !self.may_step(now)
        {
            action = InputAction::Consume;
        }
        if action != InputAction::PassThrough {
            self.begin_turn();
        }
        KeyDecision::plain(action)
    }

    pub(crate) fn is_held(&self, key: u16) -> bool {
        self.keys[usize::from(key)] == KeyState::Passed
    }

    fn modifiers(&self) -> Modifiers {
        let any = |keys: [u16; 3]| keys.into_iter().any(|key| self.is_held(key));
        Modifiers {
            shift: any([vk::SHIFT, vk::LSHIFT, vk::RSHIFT]),
            alt: any([vk::ALT, vk::LALT, vk::RALT]),
            ctrl: any([vk::CTRL, vk::LCTRL, vk::RCTRL]),
        }
    }

    fn binding(&mut self, key: u16) -> InputAction {
        let held = self.modifiers();
        let Modifiers { shift, alt, ctrl } = held;
        if alt && key == vk::TAB {
            if self.replace_alt_tab || self.switcher_hold.is_some() {
                self.jump_mode = false;
                return InputAction::SwitcherStep {
                    reverse: shift,
                    scope: None,
                };
            }
            self.change_mode(bindings::Mode::Custom(None));
            if self.jump_mode {
                self.jump_mode = false;
                self.pending_binding = Some(KeyboardInput::single(InputAction::CancelJump));
            }
            return InputAction::PassThrough;
        }
        if self.is_held(vk::RWIN) || vk::is_modifier(key) {
            return InputAction::PassThrough;
        }
        if vk::is_button(key) {
            let aim = self.aim.take();
            // One hand is enough. The app must not notice another button while dragging.
            if self.holds_window() {
                return InputAction::Consume;
            }
            if self.switcher_hold.is_some() || self.jump_mode {
                return InputAction::PassThrough;
            }
            if let Some(a) = self.configured(key, held) {
                return a;
            }
            let is_plain_win = self.win_down() && !shift && !alt && !ctrl;
            return match aim {
                Some(grab)
                    if is_plain_win
                        && self.grabs_windows
                        && matches!(key, vk::LBUTTON | vk::RBUTTON) =>
                {
                    InputAction::Grab(grab)
                }
                _ => InputAction::PassThrough,
            };
        }

        // Interactive live App Switcher capture takes priority over normal chords.
        if self.switcher_hold.is_some() {
            if alt && shift && !ctrl && !self.win_down() && key == vk::KEY_Q {
                self.switcher_hold = None;
                return InputAction::ExitManager;
            }
            if let Some(a) = self.configured_switcher_step(key, held) {
                return a;
            }
            return match key {
                vk::ESCAPE => {
                    self.switcher_hold = None;
                    InputAction::SwitcherCancel
                }
                vk::RETURN | vk::SPACE => {
                    self.switcher_hold = None;
                    InputAction::SwitcherCommit
                }
                vk::TAB | vk::KEY_W => InputAction::SwitcherStep {
                    reverse: shift,
                    scope: None,
                },
                vk::RIGHT | vk::KEY_L => InputAction::SwitcherStep {
                    reverse: false,
                    scope: None,
                },
                vk::LEFT | vk::KEY_H => InputAction::SwitcherStep {
                    reverse: true,
                    scope: None,
                },
                vk::DOWN | vk::KEY_J => InputAction::SwitcherInstance { reverse: false },
                vk::UP | vk::KEY_K => InputAction::SwitcherInstance { reverse: true },
                vk::OEM_3 => InputAction::SwitcherInstance { reverse: shift },
                _ => InputAction::Consume,
            };
        }

        // Desktop EasyMotion Jump Mode capture takes priority over normal typing.
        if self.jump_mode {
            if alt && shift && !ctrl && !self.win_down() && key == vk::KEY_Q {
                self.jump_mode = false;
                return InputAction::ExitManager;
            }
            if key == vk::ESCAPE {
                self.jump_mode = false;
                return InputAction::CancelJump;
            }
            if key == 0x08 {
                return InputAction::JumpBackspace;
            }
            if !alt
                && !ctrl
                && !self.win_down()
                && let Some(ch) = vk_to_label_char(key)
            {
                return InputAction::JumpKey(ch);
            }
            if self.is_jump_toggle(key, held) {
                self.jump_mode = false;
                return InputAction::JumpWindow;
            }
            return InputAction::Consume;
        }

        if let Some(a) = self.configured(key, held) {
            return a;
        }
        if vk::is_wheel(key) {
            let turn = self.turn(key, held);
            return turn.map_or(InputAction::PassThrough, InputAction::Command);
        }
        if self.win_down() {
            return self.default_win_binding(key, held);
        }
        if ctrl {
            return InputAction::PassThrough;
        }

        // Resize mode (Alt + Shift + E): H/J/K/L or arrows resize; Esc/Enter exits.
        if self.resize_mode && !shift && !alt {
            return match key {
                vk::ESCAPE | vk::RETURN => {
                    self.change_mode(bindings::Mode::Custom(None));
                    InputAction::Consume
                }
                vk::KEY_H | vk::LEFT => InputAction::Command(ManagerCommand::ResizeStep {
                    axis: ResizeAxis::Width,
                    grow: false,
                }),
                vk::KEY_L | vk::RIGHT => InputAction::Command(ManagerCommand::ResizeStep {
                    axis: ResizeAxis::Width,
                    grow: true,
                }),
                vk::KEY_K | vk::UP => InputAction::Command(ManagerCommand::ResizeStep {
                    axis: ResizeAxis::Height,
                    grow: true,
                }),
                vk::KEY_J | vk::DOWN => InputAction::Command(ManagerCommand::ResizeStep {
                    axis: ResizeAxis::Height,
                    grow: false,
                }),
                _ => InputAction::Consume,
            };
        }

        // Alt / Alt+Shift chords.
        if alt {
            if shift {
                return match key {
                    vk::KEY_F => InputAction::Command(ManagerCommand::ToggleFullscreen),
                    vk::KEY_T => InputAction::Command(ManagerCommand::ToggleFocusFloating),
                    vk::KEY_S => {
                        InputAction::Command(ManagerCommand::ToggleScratchpad { slot: None })
                    }
                    vk::KEY_M => InputAction::Command(ManagerCommand::MoveToScratchpad),
                    vk::KEY_W => InputAction::SwitcherStep {
                        reverse: true,
                        scope: None,
                    },
                    vk::OEM_PLUS => InputAction::Command(ManagerCommand::ResizeStep {
                        axis: ResizeAxis::Height,
                        grow: true,
                    }),
                    vk::OEM_MINUS => InputAction::Command(ManagerCommand::ResizeStep {
                        axis: ResizeAxis::Height,
                        grow: false,
                    }),
                    vk::OEM_COMMA | vk::OEM_PERIOD => {
                        InputAction::Command(ManagerCommand::TargetMonitor {
                            target: crate::commands::MonitorTarget::Step {
                                forward: key == vk::OEM_PERIOD,
                            },
                            action: crate::commands::MonitorAction::MoveAndFollow,
                        })
                    }
                    vk::KEY_E => {
                        self.change_mode(bindings::Mode::Resize);
                        InputAction::Consume
                    }
                    vk::KEY_B => InputAction::ToggleTaskbar,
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
                vk::KEY_J => InputAction::JumpWindow,
                vk::KEY_W => InputAction::SwitcherStep {
                    reverse: false,
                    scope: None,
                },
                vk::OEM_PLUS => InputAction::Command(ManagerCommand::ResizeStep {
                    axis: ResizeAxis::Width,
                    grow: true,
                }),
                vk::OEM_MINUS => InputAction::Command(ManagerCommand::ResizeStep {
                    axis: ResizeAxis::Width,
                    grow: false,
                }),
                vk::OEM_COMMA | vk::OEM_PERIOD => {
                    InputAction::Command(ManagerCommand::TargetMonitor {
                        target: crate::commands::MonitorTarget::Step {
                            forward: key == vk::OEM_PERIOD,
                        },
                        action: crate::commands::MonitorAction::Focus,
                    })
                }
                _ => InputAction::PassThrough,
            };
        }

        if self.in_overview {
            let action = overview_key(
                key,
                shift,
                self.overview_jump_labels || self.overview_jump_active,
            );
            // The next keys are for the app again, even before the overview is gone.
            if action == InputAction::LeaveOverview {
                self.in_overview = false;
                self.overview_jump_active = false;
            }
            return action;
        }

        InputAction::PassThrough
    }

    fn is_jump_toggle(&self, key: u16, held: Modifiers) -> bool {
        if let Some(is_toggle) = self.configured_jump_toggle(key, held) {
            return is_toggle;
        }
        held.alt && !held.shift && !held.ctrl && !self.win_down() && key == vk::KEY_J
    }

    fn default_win_binding(&self, key: u16, held: Modifiers) -> InputAction {
        let Modifiers { shift, alt, ctrl } = held;
        let niri_style = self.style == crate::config::LayoutStyle::Niri;
        let tags_style = self.style == crate::config::LayoutStyle::Tags;
        if ctrl {
            if !alt
                && tags_style
                && key != vk::KEY_0
                && let Some(tag) = vk_to_local_workspace(key)
            {
                return InputAction::Command(if shift {
                    ManagerCommand::ToggleWindowTag { window: None, tag }
                } else {
                    ManagerCommand::ToggleViewTag { monitor: None, tag }
                });
            }
            return InputAction::PassThrough;
        }
        if alt {
            let column = match key {
                vk::KEY_W if shift => Some(ColumnChange::PreviousWidth),
                vk::KEY_W => Some(ColumnChange::NextWidth),
                vk::KEY_F if !shift => Some(ColumnChange::Fill),
                vk::KEY_C if !shift => Some(ColumnChange::Center),
                vk::KEY_T if !shift => Some(ColumnChange::ToggleTabbed),
                _ => None,
            };
            if let Some(change) = column {
                return InputAction::Command(ManagerCommand::Column(change));
            }
            if let Some(direction) = vk_arrow_direction(key) {
                return InputAction::Command(if shift {
                    ManagerCommand::Preselect(Some(direction))
                } else {
                    ManagerCommand::Stack(direction)
                });
            }
            if !shift {
                if let Some(workspace) = vk_to_local_workspace(key) {
                    return InputAction::Command(if tags_style {
                        ManagerCommand::MoveAndFollow {
                            window: None,
                            monitor: None,
                            workspace,
                        }
                    } else {
                        ManagerCommand::SendToWorkspace {
                            monitor: None,
                            workspace,
                        }
                    });
                }
                if matches!(key, vk::OEM_4 | vk::OEM_6) {
                    return InputAction::Command(ManagerCommand::CycleStack {
                        reverse: key == vk::OEM_4,
                    });
                }
                if key == vk::KEY_S {
                    return InputAction::Command(ManagerCommand::Layout(Some(
                        crate::model::LayoutMode::Scrolling,
                    )));
                }
                if key == vk::KEY_D && !niri_style {
                    return InputAction::Command(ManagerCommand::Layout(Some(
                        crate::model::LayoutMode::Deck,
                    )));
                }
                if key == vk::KEY_M && !niri_style {
                    return InputAction::Command(ManagerCommand::ToggleMonocle);
                }
                if key == vk::KEY_U {
                    return InputAction::Command(ManagerCommand::Unstack);
                }
                if key == vk::KEY_P {
                    return InputAction::Command(ManagerCommand::TogglePin);
                }
                if key == vk::SPACE {
                    return InputAction::Command(ManagerCommand::ToggleSpecialWorkspace);
                }
                if key == vk::RETURN {
                    return InputAction::Command(ManagerCommand::SwapMaster);
                }
                if key == vk::KEY_I && !niri_style {
                    return InputAction::Command(ManagerCommand::AdjustMasterCount { delta: 1 });
                }
                if matches!(key, vk::PAGE_UP | vk::PAGE_DOWN) {
                    return InputAction::Command(ManagerCommand::SendStepWorkspace {
                        monitor: None,
                        forward: key == vk::PAGE_DOWN,
                    });
                }
            }
            if shift && key == vk::KEY_F {
                return InputAction::Command(ManagerCommand::ToggleFakeFullscreen);
            }
            if shift && key == vk::KEY_I && !niri_style {
                return InputAction::Command(ManagerCommand::AdjustMasterCount { delta: -1 });
            }
            if shift && key == vk::SPACE {
                return InputAction::Command(ManagerCommand::MoveToSpecialWorkspace);
            }
            return InputAction::PassThrough;
        }
        if tags_style && key == vk::KEY_0 {
            return InputAction::Command(if shift {
                ManagerCommand::SetWindowAllTags
            } else {
                ManagerCommand::ViewAllTags { monitor: None }
            });
        }
        if let Some(ws) = vk_to_local_workspace(key) {
            if tags_style {
                return InputAction::Command(if shift {
                    ManagerCommand::SetWindowTag {
                        monitor: None,
                        tag: ws,
                    }
                } else {
                    ManagerCommand::ViewTag {
                        monitor: None,
                        tag: ws,
                    }
                });
            }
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

        if matches!(key, vk::PAGE_UP | vk::PAGE_DOWN) {
            return InputAction::Command(ManagerCommand::StepWorkspace {
                monitor: None,
                forward: key == vk::PAGE_DOWN,
                takes_window: shift,
            });
        }

        if let Some(direction) = vk_arrow_direction(key) {
            return InputAction::Command(match (niri_style, shift) {
                (true, false) => ManagerCommand::FocusDirection { direction },
                (true, true) | (false, false) => ManagerCommand::MoveDirection { direction },
                (false, true) => ManagerCommand::SwapDirection { direction },
            });
        }

        if !shift {
            if let Some(dir) = vk_hjkl_direction(key) {
                return InputAction::Command(ManagerCommand::FocusDirection { direction: dir });
            }
            match key {
                8 => {
                    return InputAction::Command(if tags_style {
                        ManagerCommand::RecentTagView
                    } else {
                        ManagerCommand::RecentWorkspace
                    });
                }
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
                vk::KEY_O => return InputAction::ToggleOverview,
                _ => {}
            }
        }
        if shift && niri_style {
            match key {
                vk::OEM_PLUS => {
                    return InputAction::Command(ManagerCommand::ResizeStep {
                        axis: ResizeAxis::Height,
                        grow: true,
                    });
                }
                vk::OEM_MINUS => {
                    return InputAction::Command(ManagerCommand::ResizeStep {
                        axis: ResizeAxis::Height,
                        grow: false,
                    });
                }
                _ => {}
            }
        }
        InputAction::PassThrough
    }
}

/// What the keys do alone while the displays show all of their workspaces.
fn overview_key(key: u16, shift: bool, jump_labels: bool) -> InputAction {
    if let Some(direction) = vk_arrow_direction(key).filter(|_| !shift) {
        return InputAction::Command(ManagerCommand::FocusDirection { direction });
    }
    match key {
        vk::ESCAPE | vk::RETURN => InputAction::LeaveOverview,
        vk::PAGE_UP | vk::PAGE_DOWN if !shift => {
            InputAction::Command(ManagerCommand::StepWorkspace {
                monitor: None,
                forward: key == vk::PAGE_DOWN,
                takes_window: false,
            })
        }
        0x08 if jump_labels => InputAction::JumpBackspace,
        _ if jump_labels && !shift => vk_to_label_char(key)
            .map(InputAction::JumpKey)
            .unwrap_or_else(|| {
                if vk::types(key) {
                    InputAction::Consume
                } else {
                    InputAction::PassThrough
                }
            }),
        _ if vk::types(key) => InputAction::Consume,
        _ => InputAction::PassThrough,
    }
}

fn vk_to_label_char(key: u16) -> Option<char> {
    match key {
        0x30..=0x39 => Some((b'0' + (key - 0x30) as u8) as char),
        0x41..=0x5A => Some((b'a' + (key - 0x41) as u8) as char),
        _ => None,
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
    fn in_the_overview_some_keys_work_alone_and_no_app_hears_the_others() {
        let mut router = HotkeyRouter::default();
        let key = |router: &mut HotkeyRouter, vk, is_key_down| {
            router.on_key(KeyEvent { vk, is_key_down })
        };
        let tap = |router: &mut HotkeyRouter, vk| {
            let action = key(router, vk, true);
            let release = key(router, vk, false);
            let is_ours = action != InputAction::PassThrough;
            assert_eq!(release != InputAction::PassThrough, is_ours, "{vk:#x}");
            action
        };
        let focus = |direction| InputAction::Command(ManagerCommand::FocusDirection { direction });
        let step = |forward| {
            InputAction::Command(ManagerCommand::StepWorkspace {
                monitor: None,
                forward,
                takes_window: false,
            })
        };
        const A: u16 = 0x41;
        const PRINT_SCREEN: u16 = 0x2C;
        const VOLUME_UP: u16 = 0xAF;
        for vk in [vk::LEFT, vk::ESCAPE, vk::RETURN, vk::PAGE_DOWN, A] {
            assert_eq!(tap(&mut router, vk), InputAction::PassThrough);
        }
        key(&mut router, vk::LWIN, true);
        assert_eq!(tap(&mut router, vk::KEY_O), InputAction::ToggleOverview);
        key(&mut router, vk::LWIN, false);

        router.set_in_overview(true);
        for (vk, action) in [
            (vk::LEFT, focus(Direction::Left)),
            (vk::DOWN, focus(Direction::Down)),
            (vk::PAGE_UP, step(false)),
            (vk::PAGE_DOWN, step(true)),
            (A, InputAction::JumpKey('a')),
            (vk::KEY_5, InputAction::JumpKey('5')),
            (vk::OEM_PLUS, InputAction::Consume),
            (PRINT_SCREEN, InputAction::PassThrough),
            (VOLUME_UP, InputAction::PassThrough),
        ] {
            assert_eq!(tap(&mut router, vk), action, "{vk:#x}");
        }
        router.set_overview_jump_labels(false);
        assert_eq!(tap(&mut router, A), InputAction::Consume);
        assert_eq!(tap(&mut router, vk::KEY_5), InputAction::Consume);
        router.set_overview_jump_labels(true);
        // The next keys are for the app again, even before the overview is gone. A second
        // Escape must not open it again.
        for vk in [vk::ESCAPE, vk::RETURN] {
            assert_eq!(tap(&mut router, vk), InputAction::LeaveOverview);
            for next in [vk::ESCAPE, vk::RETURN, A] {
                assert_eq!(tap(&mut router, next), InputAction::PassThrough);
            }
            router.set_in_overview(true);
        }
        // Everything with a modifier works as usual.
        key(&mut router, vk::LSHIFT, true);
        assert_eq!(tap(&mut router, A), InputAction::Consume);
        assert_eq!(tap(&mut router, vk::LEFT), InputAction::Consume);
        key(&mut router, vk::LSHIFT, false);
        for (modifier, vk) in [(vk::LCTRL, A), (vk::LALT, vk::TAB)] {
            key(&mut router, modifier, true);
            assert_eq!(tap(&mut router, vk), InputAction::PassThrough);
            key(&mut router, modifier, false);
        }
        key(&mut router, vk::LWIN, true);
        assert_eq!(
            tap(&mut router, vk::LEFT),
            InputAction::Command(ManagerCommand::MoveDirection {
                direction: Direction::Left
            })
        );
        key(&mut router, vk::LWIN, false);
        // A reload or a lost release does not end it.
        router.reset_modifiers();
        assert!(router.in_overview());
        // But what somebody types after a tap on Win is for the launcher or Start.
        key(&mut router, vk::LWIN, true);
        let tapped = key(&mut router, vk::LWIN, false);
        assert_eq!(tapped, InputAction::ToggleWincast);
        assert_eq!(tap(&mut router, A), InputAction::PassThrough);
        assert!(!router.in_overview());
    }

    #[test]
    fn a_resize_key_that_stays_down_repeats_and_a_second_tap_does_not() {
        let mut router = HotkeyRouter::default();
        let mut key = |vk, is_key_down| router.on_key(KeyEvent { vk, is_key_down });
        let wider = ManagerCommand::ResizeStep {
            axis: ResizeAxis::Width,
            grow: true,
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

    #[test]
    fn disabled_bare_win_passes_taps_through_while_preserving_win_chords() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            "[input]\nbare_win_message = \"\"\n[bindings]\n\"Win+Shift+F\" = \"toggle-fullscreen\"",
        )
        .expect("config with disabled bare_win_message");
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).expect("configure router");
        assert!(!router.bare_win_enabled());

        let down = |vk| KeyEvent {
            vk,
            is_key_down: true,
        };
        let up = |vk| KeyEvent {
            vk,
            is_key_down: false,
        };

        // Bare Left Win down/up passes straight through with no Start mask.
        let win_down = router.route(down(vk::LWIN));
        assert_eq!(win_down.action, InputAction::PassThrough);
        assert_eq!(win_down.mask, StartMask::None);
        assert!(!win_down.consume(true));

        let win_up = router.route(up(vk::LWIN));
        assert_eq!(win_up.action, InputAction::PassThrough);
        assert_eq!(win_up.mask, StartMask::None);
        assert!(!win_up.consume(true));
        assert!(!win_up.consume(false));

        // Win+1 still switches workspace and masks Start on the chord.
        assert_eq!(
            router.route(down(vk::LWIN)).action,
            InputAction::PassThrough
        );
        let ws1 = router.route(down(vk::KEY_1));
        assert_eq!(
            ws1.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );
        assert_eq!(ws1.mask, StartMask::Chord);
        assert!(ws1.consume(true));
        router.mask_delivered();
        assert_eq!(router.route(up(vk::KEY_1)).action, InputAction::Consume);
        assert_eq!(router.route(up(vk::LWIN)).action, InputAction::PassThrough);

        // Win+Shift+F custom binding still works.
        router.route(down(vk::LWIN));
        router.route(down(vk::LSHIFT));
        let fs = router.route(down(vk::KEY_F));
        assert_eq!(
            fs.action,
            InputAction::Command(ManagerCommand::ToggleFullscreen)
        );
        assert_eq!(fs.mask, StartMask::Chord);
        router.mask_delivered();
        assert_eq!(router.route(up(vk::KEY_F)).action, InputAction::Consume);
        router.route(up(vk::LSHIFT));
        router.route(up(vk::LWIN));

        // Resetting modifiers preserves bare_win_enabled = false.
        router.reset_modifiers();
        assert!(!router.bare_win_enabled());
        router.route(down(vk::LWIN));
        let after_reset = router.route(up(vk::LWIN));
        assert_eq!(after_reset.action, InputAction::PassThrough);
        assert_eq!(after_reset.mask, StartMask::None);
    }

    #[test]
    fn non_trackable_vks_never_poison_held_keys_or_bare_win() {
        let mut router = HotkeyRouter::default();
        let down = |vk| KeyEvent {
            vk,
            is_key_down: true,
        };
        let up = |vk| KeyEvent {
            vk,
            is_key_down: false,
        };

        for bad_vk in [0u16, vk::PACKET, 0xFF, 0x100] {
            let decision = router.route(down(bad_vk));
            assert_eq!(decision.action, InputAction::PassThrough);
            assert_eq!(decision.mask, StartMask::None);
        }

        // Simulate Windows 11 where GetAsyncKeyState(0) permanently returns < 0.
        router.sync_passed_keys(|k| k == 0 || k == vk::PACKET);

        // Bare Win still works cleanly even if bad VKs arrive before or during the tap.
        router.route(down(vk::LWIN));
        assert_eq!(router.route(down(0)).action, InputAction::PassThrough);
        assert_eq!(
            router.route(down(vk::PACKET)).action,
            InputAction::PassThrough
        );
        let release = router.route(up(vk::LWIN));
        assert_eq!(release.action, InputAction::ToggleWincast);
        assert_eq!(release.mask, StartMask::Release);
    }

    #[test]
    fn uipi_reconcile_preserves_held_consumed_key_against_repeat_relaunch() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Ctrl+X" = "launch notepad.exe"
            "#,
        )
        .expect("custom launch binding");
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();
        let down = |vk| KeyEvent {
            vk,
            is_key_down: true,
        };
        let up = |vk| KeyEvent {
            vk,
            is_key_down: false,
        };

        router.route(down(vk::LCTRL));
        let (first, first_input) = router.route_input(down(vk::KEY_X));
        assert_eq!(first.action, InputAction::Consume);
        assert!(first_input.is_some());

        // Focus crosses an elevated window while Ctrl+X remain physically held.
        // Because WH_KEYBOARD_LL swallowed X, GetAsyncKeyState(X) reports false!
        router.reconcile_after_uipi(|k| k == vk::LCTRL);

        // OS key repeat must stay suppressed until X is released.
        let (repeat, repeat_input) = router.route_input(down(vk::KEY_X));
        assert_eq!(repeat.action, InputAction::Consume);
        assert!(repeat_input.is_none());

        // Releasing X clears Consumed so a fresh Ctrl+X press launches again.
        assert_eq!(router.route(up(vk::KEY_X)).action, InputAction::Consume);
        let (again, again_input) = router.route_input(down(vk::KEY_X));
        assert_eq!(again.action, InputAction::Consume);
        assert!(again_input.is_some());

        // If Ctrl and X were both released while elevated, reconciliation clears X
        // so plain typing passes through without swallowing the first letter.
        router.reconcile_after_uipi(|_| false);
        assert_eq!(
            router.route(down(vk::KEY_X)).action,
            InputAction::PassThrough
        );
        router.route(up(vk::KEY_X));
    }

    #[test]
    fn reconcile_for_reinstall_clears_switcher_repeat_state_while_preserving_release_suppression() {
        let mut router = HotkeyRouter::default();
        let start = Instant::now();
        let send = |router: &mut HotkeyRouter, vk, is_key_down, ms| {
            router.route_at(
                KeyEvent { vk, is_key_down },
                start + Duration::from_millis(ms),
            )
        };

        // Open App Switcher with Alt+W (sets switcher_hold = Some(Alt) and held_direction).
        send(&mut router, vk::LALT, true, 0);
        assert_eq!(
            send(&mut router, vk::KEY_W, true, 10).action,
            InputAction::SwitcherStep {
                reverse: false,
                scope: None,
            }
        );
        assert_eq!(router.switcher_hold(), Some(SwitcherHold::Alt));
        let epoch_before = router.switcher_epoch();

        // Hook reinstall runs while Alt+W is still physically held.
        router.reconcile_for_reinstall(|k| k == vk::LALT);
        assert_eq!(router.switcher_hold(), None);
        assert_ne!(router.switcher_epoch(), epoch_before);

        // OS repeat of W past the 90 ms repeat gate must stay consumed and NEVER emit
        // SwitcherStep (which would reopen the switcher without switcher_hold).
        let repeat = send(&mut router, vk::KEY_W, true, 200);
        assert_eq!(repeat.action, InputAction::Consume);
        assert_eq!(router.switcher_hold(), None);

        // Releasing W clears the consumed key; a fresh Alt+W press cleanly reopens
        // the switcher with Alt release-to-commit intact.
        assert_eq!(
            send(&mut router, vk::KEY_W, false, 210).action,
            InputAction::Consume
        );
        assert_eq!(
            send(&mut router, vk::KEY_W, true, 220).action,
            InputAction::SwitcherStep {
                reverse: false,
                scope: None,
            }
        );
        assert_eq!(router.switcher_hold(), Some(SwitcherHold::Alt));
        send(&mut router, vk::KEY_W, false, 230);
        let alt_up = send(&mut router, vk::LALT, false, 240);
        assert_eq!(alt_up.action, InputAction::PassThrough);
        assert_eq!(router.switcher_hold(), None);
        assert_eq!(
            router
                .pending_binding
                .take()
                .expect("releasing Alt must commit reopened switcher")
                .into_actions()
                .collect::<Vec<_>>(),
            vec![InputAction::SwitcherCommit]
        );
    }
}

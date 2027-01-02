use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
#[cfg(windows)]
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
};

use crate::commands::ManagerCommand;
use crate::input::{
    Grab, HotkeyRouter, InputAction, KeyDecision, KeyEvent, KeyboardInput, StartMask, Wheel,
    WheelArea, vk,
};

// Only the first quick chord may use an unconfirmed Win press for actions
// other than switching workspaces (in particular, closing a window).
const WIN_SNAPSHOT_GRACE_MS: u32 = 100;

#[derive(Default)]
struct LeftWin {
    last_hook: Option<(u32, bool)>,
    raw_down_at: Option<u32>,
    confirmed_at: Option<u32>,
    first: bool,
}

/// Timestamps of hook-observed non-LWin modifier key-downs so a lagging
/// `GetAsyncKeyState` snapshot cannot wipe a freshly-pressed modifier before a
/// fast 3-key chord (`Win+Alt+*`, `Win+Shift+*`, etc.) resolves.
#[derive(Default)]
struct HeldModifiers {
    down_at: [Option<u32>; 10],
}

impl HeldModifiers {
    const KEYS: [(usize, u16); 10] = [
        (0, vk::RWIN),
        (1, vk::SHIFT),
        (2, vk::LSHIFT),
        (3, vk::RSHIFT),
        (4, vk::CTRL),
        (5, vk::LCTRL),
        (6, vk::RCTRL),
        (7, vk::ALT),
        (8, vk::LALT),
        (9, vk::RALT),
    ];

    fn slot(key: u16) -> Option<usize> {
        match key {
            vk::RWIN => Some(0),
            vk::SHIFT => Some(1),
            vk::LSHIFT => Some(2),
            vk::RSHIFT => Some(3),
            vk::CTRL => Some(4),
            vk::LCTRL => Some(5),
            vk::RCTRL => Some(6),
            vk::ALT => Some(7),
            vk::LALT => Some(8),
            vk::RALT => Some(9),
            _ => None,
        }
    }

    fn record(&mut self, key: u16, is_key_down: bool, time: u32) {
        if let Some(i) = Self::slot(key) {
            self.down_at[i] = is_key_down.then_some(time);
        }
    }

    fn is_fresh(&self, key: u16, now: u32) -> bool {
        Self::slot(key)
            .and_then(|i| self.down_at[i])
            .is_some_and(|t| now.wrapping_sub(t) <= WIN_SNAPSHOT_GRACE_MS)
    }

    fn prune(&mut self, is_held: impl Fn(u16) -> bool) {
        for &(slot, key) in &Self::KEYS {
            if !is_held(key) {
                self.down_at[slot] = None;
            }
        }
    }
}

struct HookState {
    router: HotkeyRouter,
    tx: Sender<KeyboardInput>,
    win: LeftWin,
    modifiers: HeldModifiers,
    /// True when LAlt inside `router` was synthesized from `LLKHF_ALTDOWN`
    /// rather than observed from a physical LAlt key-down.
    inferred_alt: bool,
    /// Monotonic generation bumped on every physical LWin press so stale
    /// in-flight synthetic LWin-up injections from an earlier tap are swallowed.
    win_press_gen: u32,
    /// Count of MotionWM's own synthetic Win-up events currently in flight.
    pending_synthetic_win_up: u32,
    ui_thread: u32,
    /// It has the hooks, and looks after each message whether it still needs that for the mouse.
    hook_thread: u32,
    workspace_keys_queued: u64,
    /// Win and a mouse button take hold of these.
    windows: Vec<isize>,
    /// Where Win and the wheel do something.
    displays: Vec<WheelArea>,
    wheel: Wheel,
}

static KEYBOARD_STATE: Mutex<Option<HookState>> = Mutex::new(None);
static HOLDS_WINDOW: AtomicBool = AtomicBool::new(false);

/// Whether the user holds a window with Win and a mouse button. Windows does not know about
/// the button, because no app is supposed to see it.
pub fn holds_window() -> bool {
    HOLDS_WINDOW.load(Ordering::Acquire)
}

/// Nobody will see the release of the button.
pub fn forget_buttons() {
    let_go(HotkeyRouter::forget_buttons);
}

/// The drag is over, although the button is still down. Without this, MotionWM would take all
/// other clicks until it comes up.
pub fn end_hold() {
    let_go(HotkeyRouter::end_hold);
}

fn let_go(change: fn(&mut HotkeyRouter)) {
    // The invisible window above the desktop only goes with this, whatever has happened.
    let mut guard = KEYBOARD_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    HOLDS_WINDOW.store(false, Ordering::Release);
    let Some(state) = guard.as_mut() else {
        return;
    };
    let owned = state.router.owns_a_button();
    change(&mut state.router);
    #[cfg(windows)]
    if owned && !state.router.owns_a_button() {
        wake(state.hook_thread);
    }
}

#[cfg(windows)]
fn wake(thread: u32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};
    let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
}

static PASSED_APP_KEY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Monotonic sequence incremented on every non-hotkey keystroke passed through to the app.
pub fn passed_app_key_seq() -> u64 {
    PASSED_APP_KEY_SEQ.load(Ordering::Relaxed)
}

/// Snapshot of the most recent unmodified physical `Enter` passed through to a foreground app.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AppEnterEvent {
    pub hwnd: isize,
    pub tick_ms: u64,
    pub seq: u64,
}

static PASSED_APP_ENTER_SEQ: AtomicU64 = AtomicU64::new(0);
static LAST_APP_ENTER: Mutex<Option<AppEnterEvent>> = Mutex::new(None);

/// Returns the most recent unmodified physical `Enter` passed through to a foreground app, if not
/// invalidated by a subsequent Win/hotkey action.
pub fn last_app_enter() -> Option<AppEnterEvent> {
    LAST_APP_ENTER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .copied()
}

/// Clears any recorded foreground-app `Enter` event (e.g. when a WM command or launcher fires).
pub fn clear_app_enter() {
    *LAST_APP_ENTER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

#[cfg(windows)]
fn record_app_enter() {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow};
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return;
    }
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    let hwnd = if root.0.is_null() { fg.0 } else { root.0 } as isize;
    if hwnd == 0 {
        return;
    }
    let tick_ms = unsafe { GetTickCount64() };
    let seq = PASSED_APP_ENTER_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    *LAST_APP_ENTER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(AppEnterEvent { hwnd, tick_ms, seq });
}

static COMMAND_KEY_SEQ: AtomicU64 = AtomicU64::new(0);

static COMMAND_KEY_TIME: AtomicU32 = AtomicU32::new(0);

/// When the last key of a command went down or up, on the clock of `GetTickCount`.
pub fn command_key_time_ms() -> u32 {
    COMMAND_KEY_TIME.load(Ordering::Relaxed)
}

#[cfg(windows)]
pub fn is_command_key_down() -> bool {
    is_key_physically_down(vk::LWIN) || is_key_physically_down(vk::LALT)
}

/// Goes up when Left Win or Left Alt goes down, usually a moment before a command.
pub fn command_key_seq() -> u64 {
    COMMAND_KEY_SEQ.load(Ordering::Relaxed)
}

#[cfg(all(windows, test))]
pub(crate) fn hold_window() {
    HOLDS_WINDOW.store(true, Ordering::Release);
}

#[cfg(windows)]
const MASK_KEY: u16 = 0xE8; // Unassigned VK. Suppress the Start menu without invoking a command.
#[cfg(any(windows, test))]
const MASK_TAG: usize = 0x4D574D4B;
/// Wincast tags its `SendInput` `Win+*` chord replays with ASCII `"WINC"`.
const WINCAST_REPLAY_TAG: usize = 0x5749_4E43;
const STALE_LL_HOOK_THRESHOLD_MS: u64 = 500;
const REINSTALL_COOLDOWN_MS: u64 = 2_000;
#[cfg(windows)]
const WM_REINSTALL_KEYBOARD_HOOK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

static LAST_LL_HOOK_TICK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_REINSTALL_TICK_MS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static REINSTALL_PENDING: AtomicBool = AtomicBool::new(false);
#[cfg(target_pointer_width = "64")]
const RELEASE_TAG_PREFIX: usize = 0x4D57_5755_0000_0000;
#[cfg(target_pointer_width = "64")]
const RELEASE_TAG_MASK: usize = 0xFFFF_FFFF_0000_0000;
#[cfg(target_pointer_width = "64")]
const RELEASE_GEN_MASK: usize = 0x0000_0000_FFFF_FFFF;
#[cfg(not(target_pointer_width = "64"))]
const RELEASE_TAG_PREFIX: usize = 0x4D57_5000;
#[cfg(not(target_pointer_width = "64"))]
const RELEASE_TAG_MASK: usize = 0xFFFF_F000;
#[cfg(not(target_pointer_width = "64"))]
const RELEASE_GEN_MASK: usize = 0x0000_0FFF;
/// Tests press the keys of the user with it.
#[cfg(all(windows, test))]
pub(crate) const TEST_TAG: usize = 0x4D575454;

fn release_tag(generation: u32) -> usize {
    RELEASE_TAG_PREFIX | ((generation as usize) & RELEASE_GEN_MASK)
}

fn decode_release_tag(tag: usize) -> Option<u32> {
    ((tag & RELEASE_TAG_MASK) == RELEASE_TAG_PREFIX).then_some((tag & RELEASE_GEN_MASK) as u32)
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum InjectedAction {
    /// Route through the normal key path (physical key, Wincast chord replay key-down, or test key).
    Route,
    /// MotionWM's own synthetic Win-up tagged with `release_tag(gen)`.
    SyntheticWinUp(u32),
    /// Ignore and pass through to the next hook.
    Ignore,
}

fn classify_injected(ev: KeyEvent, injected: bool, tag: usize) -> InjectedAction {
    #[cfg(all(windows, test))]
    if injected && tag == TEST_TAG {
        return InjectedAction::Route;
    }
    if !injected || (ev.is_key_down && tag == WINCAST_REPLAY_TAG) {
        InjectedAction::Route
    } else if let Some(injected_gen) = decode_release_tag(tag) {
        InjectedAction::SyntheticWinUp(injected_gen)
    } else {
        InjectedAction::Ignore
    }
}

fn encode_tick_ms(ms: u64) -> u64 {
    ms.max(1)
}

fn decode_tick_ms(raw: u64) -> Option<u64> {
    (raw != 0).then_some(raw)
}

#[cfg(windows)]
fn record_ll_hook_tick() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    let now_ms = encode_tick_ms(unsafe { GetTickCount64() });
    LAST_LL_HOOK_TICK_MS.store(now_ms, Ordering::Release);
    now_ms
}

/// Returns `true` when a physical non-Win key-down arrives via Raw Input (`WM_INPUT`)
/// more than `STALE_LL_HOOK_THRESHOLD_MS` after the last `WH_KEYBOARD_LL` callback
/// and outside the `REINSTALL_COOLDOWN_MS` rate-limit window.
fn should_reinstall_stale_hook(
    vkey: u16,
    is_key_down: bool,
    now_ms: u64,
    last_ll_tick_ms: Option<u64>,
    last_reinstall_tick_ms: Option<u64>,
) -> bool {
    if !is_key_down || !vk::is_trackable(vkey) || matches!(vkey, vk::LWIN | vk::RWIN) {
        return false;
    }
    let Some(last_ll) = last_ll_tick_ms else {
        return false;
    };
    if now_ms.saturating_sub(last_ll) <= STALE_LL_HOOK_THRESHOLD_MS {
        return false;
    }
    last_reinstall_tick_ms.is_none_or(|prev| now_ms.saturating_sub(prev) >= REINSTALL_COOLDOWN_MS)
}

/// Called from `WM_INPUT` (`RIM_TYPEKEYBOARD`) on physical non-Win key-downs.
/// Requests a rate-limited zero-gap hook reinstall when Windows silently evicted `WH_KEYBOARD_LL`.
#[cfg(windows)]
pub(super) fn note_raw_key_down(vkey: u16) {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    let now_ms = unsafe { GetTickCount64() };
    let last_ll = decode_tick_ms(LAST_LL_HOOK_TICK_MS.load(Ordering::Acquire));
    let last_reinstall_raw = LAST_REINSTALL_TICK_MS.load(Ordering::Acquire);
    let last_reinstall = decode_tick_ms(last_reinstall_raw);
    if !should_reinstall_stale_hook(vkey, true, now_ms, last_ll, last_reinstall) {
        return;
    }
    let encoded_now = encode_tick_ms(now_ms);
    if LAST_REINSTALL_TICK_MS
        .compare_exchange(
            last_reinstall_raw,
            encoded_now,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
    {
        KeyboardHookGuard::reinstall_keyboard_hook();
    }
}

/// A lone Left Win tap belongs to the launcher. Without one, it opens Start as usual.
fn start_mask(decision: KeyDecision, has_launcher: impl Fn() -> bool) -> StartMask {
    if decision.action == InputAction::ToggleWincast && !has_launcher() {
        StartMask::None
    } else {
        decision.mask
    }
}

#[cfg(windows)]
fn send_start_mask(mask: StartMask, release_gen: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        SendInput, VIRTUAL_KEY,
    };
    let count = match mask {
        StartMask::None => return false,
        StartMask::Chord => 2,
        StartMask::Release => 3,
    };
    let key = |vk, scan, flags, tag| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                dwExtraInfo: tag,
                time: 0,
            },
        },
    };
    let inputs = [
        key(MASK_KEY, 0, Default::default(), MASK_TAG),
        key(MASK_KEY, 0, KEYEVENTF_KEYUP, MASK_TAG),
        key(
            vk::LWIN,
            vk::LWIN,
            KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
            release_tag(release_gen),
        ),
    ];
    let sent = unsafe { SendInput(&inputs[..count], size_of::<INPUT>() as i32) } as usize;
    if sent == 1 {
        // A partial send left the mask down. The physical Win release still passes.
        unsafe { SendInput(&inputs[1..2], size_of::<INPUT>() as i32) };
    }
    sent == count
}

#[cfg(windows)]
fn is_key_physically_down(vk: u16) -> bool {
    if !vk::is_trackable(vk) {
        return false;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

impl LeftWin {
    fn raw(&mut self, down: bool, time: u32) {
        // Hook calls can overtake queued WM_INPUT. A delayed packet from
        // the previous tap must neither revive it nor cancel the next tap.
        if self.last_hook.is_some_and(|(t, held)| {
            let delta = time.wrapping_sub(t) as i32;
            // With tied timestamps, an up after this press's raw down
            // completes the pair. An unmatched up can belong to the last tap.
            delta < 0 || (delta == 0 && held != down && (down || self.raw_down_at.is_none()))
        }) {
            return;
        }
        self.raw_down_at = down.then_some(time);
        if !down {
            self.confirmed_at = None;
            self.first = false;
        }
    }

    fn raw_down_fresh(&self, now: u32) -> bool {
        self.raw_down_at.is_some_and(|t| {
            let delta = now.wrapping_sub(t) as i32;
            delta.unsigned_abs() <= WIN_SNAPSHOT_GRACE_MS
        })
    }

    fn clear_held(&mut self) {
        self.raw_down_at = None;
        self.confirmed_at = None;
        self.first = false;
        if let Some((t, true)) = self.last_hook {
            self.last_hook = Some((t, false));
        }
    }

    fn clear_held_at(&mut self, now: u32) {
        self.clear_held();
        // Preserve (or advance to `now`) the stale-packet timestamp guard so
        // pre-reset WM_INPUT Left Win key-downs still queued on the hook thread
        // cannot revive a released Win press after reinstall.
        let guard_time = match self.last_hook {
            Some((t, _)) => {
                let ahead = t.wrapping_sub(now) as i32;
                if ahead > 0 && ahead <= 1_000 { t } else { now }
            }
            None => now,
        };
        self.last_hook = Some((guard_time, false));
    }
}

#[cfg(windows)]
pub(super) fn raw_left_win(down: bool, time: u32) {
    if let Ok(mut guard) = KEYBOARD_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        state.win.raw(down, time);
    }
}

impl HookState {
    fn begin_synthetic_win_up(&mut self) -> u32 {
        self.pending_synthetic_win_up = self.pending_synthetic_win_up.saturating_add(1);
        self.win_press_gen
    }

    fn cancel_synthetic_win_up(&mut self) {
        self.pending_synthetic_win_up = self.pending_synthetic_win_up.saturating_sub(1);
    }

    // A rapid second Win press can precede our queued synthetic Win release.
    // Swallow stale synthetic Win-up events so win32k never sees an unmasked
    // release during Tap 2 and MotionWM keeps its Tap 2 hold state intact.
    fn handle_synthetic_win_up(&mut self, ev: KeyEvent, injected_gen: u32) -> bool {
        if !matches!(ev.vk, vk::LWIN | vk::RWIN) || ev.is_key_down {
            return false;
        }
        self.pending_synthetic_win_up = self.pending_synthetic_win_up.saturating_sub(1);
        let current_gen = self.win_press_gen & (RELEASE_GEN_MASK as u32);
        injected_gen != current_gen
            || self.router.win_down()
            || self.router.is_held(vk::RWIN)
            || self.win.raw_down_at.is_some()
    }

    fn clear_stale_state_at(&mut self, now: u32, is_down: impl Fn(u16) -> bool) -> bool {
        let old_mode = self.router.custom_mode_id();
        let had_jump = self.router.in_jump_mode();
        let had_switcher_epoch = self
            .router
            .switcher_hold()
            .map(|_| self.router.switcher_epoch());
        if !is_down(vk::LWIN) {
            self.win.clear_held_at(now);
        }
        if self.inferred_alt && !is_down(vk::LALT) && !is_down(vk::RALT) {
            self.inferred_alt = false;
        }
        let inferred_alt = self.inferred_alt;
        self.router.reconcile_for_reinstall(|key| match key {
            vk::LALT => is_down(vk::LALT) || (inferred_alt && is_down(vk::RALT)),
            _ => is_down(key),
        });
        self.modifiers.prune(|key| self.router.is_held(key));
        self.pending_synthetic_win_up = 0;
        self.wheel = Wheel::default();
        let mut wake_ui = old_mode != self.router.custom_mode_id();
        if had_jump {
            let _ = self.tx.send(KeyboardInput::single(InputAction::CancelJump));
            wake_ui = true;
        }
        if let Some(epoch) = had_switcher_epoch {
            let _ = self.tx.send(
                KeyboardInput::single(InputAction::SwitcherCancel).with_switcher_epoch(Some(epoch)),
            );
            wake_ui = true;
        }
        wake_ui
    }

    #[cfg(test)]
    fn clear_stale_state(&mut self) -> bool {
        self.clear_stale_state_at(0, |_| false)
    }

    #[cfg(test)]
    fn route_injected_key(
        &mut self,
        ev: KeyEvent,
        time: u32,
        injected: bool,
        alt_down: bool,
        tag: usize,
        is_down: impl Fn(u16) -> bool,
    ) -> Option<(KeyDecision, Option<KeyboardInput>)> {
        if !vk::is_trackable(ev.vk) {
            return None;
        }
        match classify_injected(ev, injected, tag) {
            InjectedAction::Ignore => None,
            InjectedAction::SyntheticWinUp(injected_gen) => {
                let action = if self.handle_synthetic_win_up(ev, injected_gen) {
                    InputAction::Consume
                } else {
                    InputAction::PassThrough
                };
                Some((
                    KeyDecision {
                        action,
                        mask: StartMask::None,
                    },
                    None,
                ))
            }
            InjectedAction::Route => {
                Some(self.route_physical_with_flags(ev, time, alt_down, is_down))
            }
        }
    }

    fn reconcile_uipi_at(&mut self, time: u32, is_down: impl Fn(u16) -> bool) {
        let win_physically_down = is_down(vk::LWIN);
        if !win_physically_down {
            self.win.clear_held();
        }
        if self.inferred_alt && !is_down(vk::LALT) {
            self.inferred_alt = false;
        }
        self.router.reconcile_after_uipi(|key| match key {
            vk::LWIN => win_physically_down,
            _ if vk::is_modifier(key) => is_down(key) || self.modifiers.is_fresh(key, time),
            _ => is_down(key),
        });
        self.modifiers.prune(|key| self.router.is_held(key));
    }

    #[cfg(test)]
    fn reconcile_uipi(&mut self, is_down: impl Fn(u16) -> bool) {
        self.reconcile_uipi_at(0, is_down);
    }

    fn route_physical(
        &mut self,
        ev: KeyEvent,
        time: u32,
        is_down: impl Fn(u16) -> bool,
    ) -> (KeyDecision, Option<KeyboardInput>) {
        self.route_physical_with_flags(ev, time, false, is_down)
    }

    fn route_physical_with_flags(
        &mut self,
        ev: KeyEvent,
        time: u32,
        alt_down: bool,
        is_down: impl Fn(u16) -> bool,
    ) -> (KeyDecision, Option<KeyboardInput>) {
        if !vk::is_trackable(ev.vk) {
            return (
                KeyDecision {
                    action: InputAction::PassThrough,
                    mask: StartMask::None,
                },
                None,
            );
        }
        if ev.is_key_down && ev.vk == vk::LWIN {
            self.win_press_gen = self.win_press_gen.wrapping_add(1);
        }
        if ev.is_key_down && ev.vk == vk::LALT {
            self.inferred_alt = false;
        }
        let mut inferred_alt_input = None;
        if ev.vk == vk::LWIN {
            self.win.last_hook = Some((time, ev.is_key_down));
            if !ev.is_key_down {
                self.win.raw_down_at = None;
                self.win.confirmed_at = None;
                self.win.first = false;
            }
        } else if !ev.is_key_down {
            self.modifiers.record(ev.vk, false, time);
            if self.inferred_alt && matches!(ev.vk, vk::ALT | vk::LALT | vk::RALT) {
                self.inferred_alt = false;
                if ev.vk != vk::LALT {
                    let (_, synthetic_input) = self.router.route_input(KeyEvent {
                        vk: vk::LALT,
                        is_key_down: false,
                    });
                    inferred_alt_input = synthetic_input;
                }
            }
        }
        if ev.is_key_down {
            if !alt_down && self.inferred_alt {
                self.inferred_alt = false;
            }
            // Reconcile non-LWin keys first while giving freshly-pressed
            // modifiers a grace window (Windows updates GetAsyncKeyState after
            // WH_KEYBOARD_LL returns) and honoring LLKHF_ALTDOWN for Alt.
            self.router.sync_non_win_passed_keys(|key| match key {
                vk::ALT | vk::LALT | vk::RALT => {
                    alt_down || is_down(key) || self.modifiers.is_fresh(key, time)
                }
                _ if vk::is_modifier(key) => is_down(key) || self.modifiers.is_fresh(key, time),
                _ => is_down(key),
            });
            self.modifiers.prune(|key| self.router.is_held(key));
            if alt_down
                && !matches!(ev.vk, vk::ALT | vk::LALT | vk::RALT)
                && !self.router.is_alt_held()
            {
                let _ = self.router.route_input(KeyEvent {
                    vk: vk::LALT,
                    is_key_down: true,
                });
                self.inferred_alt = true;
            }

            let win_down = self.win.raw_down_fresh(time) || is_down(vk::LWIN);
            let is_modifier = vk::is_modifier(ev.vk);
            let safe_win_chord = !is_modifier && self.router.is_safe_held_win_chord(ev.vk);
            let hook_held = matches!(self.win.last_hook, Some((_, true)));
            // A hook-observed LWin hold stays valid across intermediate
            // modifiers and non-destructive Win chords until hook/raw release
            // or an unrelated key; destructive actions (e.g. Win+Q close)
            // still require OS confirmation beyond the initial grace window.
            let keep_win = ev.vk != vk::LWIN
                && self.win.confirmed_at.is_some_and(|t| {
                    let recent = time.wrapping_sub(t) <= WIN_SNAPSHOT_GRACE_MS;
                    (recent && self.win.first)
                        || ((is_modifier || safe_win_chord) && (recent || hook_held))
                });
            self.router.sync_win_key(win_down || keep_win);
            if ev.vk != vk::LWIN && !self.router.win_down() && !win_down {
                self.win.clear_held();
            }
            if ev.vk == vk::LWIN {
                self.win.confirmed_at = Some(time);
                self.win.first = !self.router.win_down();
            } else if is_modifier {
                self.modifiers.record(ev.vk, true, time);
                if win_down {
                    self.win.confirmed_at = Some(time);
                }
            } else {
                self.win.first = false;
                if !safe_win_chord {
                    self.win.confirmed_at = None;
                } else if win_down {
                    self.win.confirmed_at = Some(time);
                }
            }
            // Another hook can swallow Left Win's key-down but pass the chord key.
            if ev.vk != vk::LWIN && !self.router.win_down() && win_down {
                self.win_press_gen = self.win_press_gen.wrapping_add(1);
                let _ = self.router.route_input(KeyEvent {
                    vk: vk::LWIN,
                    is_key_down: true,
                });
            }
        }
        let (decision, input) = self.router.route_input(ev);
        (decision, input.or(inferred_alt_input))
    }

    fn reconcile_modifiers(&mut self, time: u32, is_down: impl Fn(u16) -> bool) {
        self.router.sync_non_win_passed_keys(|key| match key {
            _ if vk::is_modifier(key) => is_down(key) || self.modifiers.is_fresh(key, time),
            _ => is_down(key),
        });
        self.modifiers.prune(|key| self.router.is_held(key));
    }

    /// Whether the next click could take hold of a window, match a mouse shortcut,
    /// or let the wheel move something.
    fn wants_mouse(&self, now: u32, is_down: impl Fn(u16) -> bool) -> bool {
        // Windows notes the key only after the hook, and nobody may have seen its release.
        let is_new = |(time, down)| down && now.wrapping_sub(time) <= WIN_SNAPSHOT_GRACE_MS;
        let win_active =
            self.router.win_down() && (self.win.last_hook.is_some_and(is_new) || is_down(vk::LWIN));
        let mod_active = |keys: [u16; 3]| {
            keys.into_iter()
                .any(|k| self.router.is_held(k) && (self.modifiers.is_fresh(k, now) || is_down(k)))
        };
        let held_mask = u8::from(win_active)
            | (u8::from(mod_active([vk::SHIFT, vk::LSHIFT, vk::RSHIFT])) << 1)
            | (u8::from(mod_active([vk::ALT, vk::LALT, vk::RALT])) << 2)
            | (u8::from(mod_active([vk::CTRL, vk::LCTRL, vk::RCTRL])) << 3);

        self.router.owns_a_button()
            || self.router.in_overview()
            || (win_active && (self.router.grabs_windows() || !self.displays.is_empty()))
            || self.router.binds_mouse_for(held_mask)
    }

    /// The wheel turns. Returns the key that this stands for and how often it goes down, unless
    /// the turn belongs to the app below.
    fn turn_wheel(
        &mut self,
        (sideways, turned): (bool, i32),
        at: (i32, i32),
        time: u32,
    ) -> Option<(u16, i32)> {
        let below = self.displays.iter().find(|d| d.area.contains(at));
        self.router.turn_over(below.copied());
        if !self.router.owns_wheel(Wheel::key(sideways, turned)) {
            // What an app has got does not count for the next step.
            self.wheel = Wheel::default();
            return None;
        }
        self.router.begin_turn();
        Some(self.wheel.turn(sideways, turned, time))
    }
}

/// Which window a mouse button takes hold of: one that has a place on the desktop, or a
/// dialog of one.
#[cfg(windows)]
fn window_to_grab(windows: &[isize], (x, y): (i32, i32)) -> Option<isize> {
    use super::Win32Backend;
    let hwnd = Win32Backend::window_at_point(x, y)?;
    let is_dialog = || {
        Win32Backend::window_has_caption(hwnd) && windows.contains(&Win32Backend::root_owner(hwnd))
    };
    (windows.contains(&hwnd) || is_dialog()).then_some(hwnd)
}

/// A mouse button went down or up while the user holds Win or a window. Returns whether it
/// belongs to MotionWM, so that nobody else hears of it.
#[cfg(windows)]
pub(super) fn route_button(ev: KeyEvent, at: (i32, i32), time: u32) -> bool {
    let Ok(mut guard) = KEYBOARD_STATE.lock() else {
        return false;
    };
    let Some(state) = guard.as_mut() else {
        return false;
    };
    if !ev.is_key_down {
        if !state.router.owns_button(ev.vk) {
            return false;
        }
    } else if !state.wants_mouse(time, is_key_physically_down) {
        return false;
    } else if !state.router.holds_window() {
        state.reconcile_modifiers(time, is_key_physically_down);
        if state.router.would_grab_button(ev.vk) {
            let Some(window) = window_to_grab(&state.windows, at) else {
                return false;
            };
            let resizes = ev.vk == vk::RBUTTON;
            let grab = Grab {
                window,
                at,
                resizes,
            };
            state.router.aim_at(Some(grab));
        } else if state.router.has_configured_button_entry(ev.vk) {
            state.router.aim_at(None);
        } else {
            return false;
        }
    }
    let answer = state.route_physical(ev, time, is_key_physically_down);
    HOLDS_WINDOW.store(state.router.holds_window(), Ordering::Release);
    let is_ours = pass_on(guard, answer, false);
    if is_ours {
        // This is no click into an app.
        COMMAND_KEY_TIME.store(time, Ordering::Relaxed);
    }
    is_ours
}

/// The wheel turns while the user holds Win or a window. Returns whether that belongs to
/// MotionWM, so that no app scrolls.
#[cfg(windows)]
pub(super) fn route_wheel(sideways: bool, turned: i32, at: (i32, i32), time: u32) -> bool {
    let turn = KEYBOARD_STATE.lock().ok().and_then(|mut guard| {
        let state = guard.as_mut()?;
        let is_heard = turned != 0 && state.wants_mouse(time, is_key_physically_down);
        is_heard.then(|| state.turn_wheel((sideways, turned), at, time))?
    });
    let Some((vk, steps)) = turn else {
        return false;
    };
    let mut is_ours = true;
    for _ in 0..steps {
        let Ok(mut guard) = KEYBOARD_STATE.lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        let is_key_down = true;
        let step = KeyEvent { vk, is_key_down };
        let answer = state.route_physical(step, time, is_key_physically_down);
        is_ours &= pass_on(guard, answer, false);
    }
    if is_ours {
        // Nobody scrolls in an app.
        COMMAND_KEY_TIME.store(time, Ordering::Relaxed);
    }
    is_ours
}

/// Whether the hook for the mouse has something to do.
#[cfg(windows)]
fn wants_mouse() -> bool {
    use windows::Win32::System::SystemInformation::GetTickCount;
    KEYBOARD_STATE.lock().is_ok_and(|state| {
        let now = unsafe { GetTickCount() };
        let state = state.as_ref();
        state.is_some_and(|s| s.wants_mouse(now, is_key_physically_down))
    })
}

#[cfg(windows)]
fn route_key(ev: KeyEvent, time: u32, injected: bool, alt_down: bool, tag: usize) -> bool {
    if !vk::is_trackable(ev.vk) {
        return false;
    }
    match classify_injected(ev, injected, tag) {
        InjectedAction::Ignore => return false,
        InjectedAction::SyntheticWinUp(injected_gen) => {
            let Ok(mut guard) = KEYBOARD_STATE.lock() else {
                return false;
            };
            let Some(state) = guard.as_mut() else {
                return false;
            };
            return state.handle_synthetic_win_up(ev, injected_gen);
        }
        InjectedAction::Route => {}
    }
    let Ok(mut guard) = KEYBOARD_STATE.lock() else {
        return false;
    };
    let Some(state) = guard.as_mut() else {
        return false;
    };
    let old_mode = state.router.custom_mode_id();
    let (decision, input) =
        state.route_physical_with_flags(ev, time, alt_down, is_key_physically_down);
    if decision.is_app_key_press(ev) {
        PASSED_APP_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
        if ev.vk == vk::RETURN
            && !alt_down
            && !state.router.win_down()
            && !state.router.is_alt_held()
            && !is_key_physically_down(vk::CTRL)
            && !is_key_physically_down(vk::LCTRL)
            && !is_key_physically_down(vk::RCTRL)
            && !is_key_physically_down(vk::SHIFT)
            && !is_key_physically_down(vk::LSHIFT)
            && !is_key_physically_down(vk::RSHIFT)
        {
            record_app_enter();
        }
    }
    if input.is_some()
        || (ev.is_key_down && matches!(ev.vk, vk::LWIN | vk::RWIN))
        || decision.action == InputAction::ToggleWincast
    {
        clear_app_enter();
    }
    let mut wake = old_mode != state.router.custom_mode_id();
    // With another modifier, the user may scroll or click in the app.
    if matches!(ev.vk, vk::LWIN | vk::LALT)
        || alt_down
        || state.router.win_down()
        || state.router.is_alt_held()
        || is_command_key_down()
    {
        COMMAND_KEY_TIME.store(time, Ordering::Relaxed);
    }
    // While a key repeats, it already counts as down.
    if ev.is_key_down && matches!(ev.vk, vk::LWIN | vk::LALT) && !is_key_physically_down(ev.vk) {
        COMMAND_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
        wake = true;
    }
    pass_on(guard, (decision, input), wake)
}

/// Hands a command to the session and keeps Start closed if the shortcut is ours. Returns
/// whether Windows must not see the key.
#[cfg(windows)]
fn pass_on(
    mut guard: MutexGuard<'_, Option<HookState>>,
    (decision, input): (KeyDecision, Option<KeyboardInput>),
    mut wakes: bool,
) -> bool {
    let Some(state) = guard.as_mut() else {
        return false;
    };
    let ui_thread = state.ui_thread;
    let is_toggle = decision.action == InputAction::ToggleWincast;
    let deferred_toggle = if is_toggle {
        input
    } else {
        if let Some(input) = input {
            let switch = matches!(
                input.single_command(),
                Some(ManagerCommand::SwitchWorkspace { .. })
            );
            if state.tx.send(input).is_ok() && switch {
                state.workspace_keys_queued += 1;
            }
            wakes = true;
        }
        None
    };
    // SendInput can reenter this callback. Record the pending synthetic release
    // and generation before dropping the lock, and inject the Start mask before
    // dispatching ToggleWincast so an elevated launcher cannot steal foreground
    // ahead of our SendInput call.
    let gesture = state.win.last_hook;
    let release_gen = (decision.mask == StartMask::Release).then(|| state.begin_synthetic_win_up());
    drop(guard);
    let mask = start_mask(decision, || crate::input::wincast_receiver().is_ok());
    let sent = send_start_mask(mask, release_gen.unwrap_or(0));
    let cancel_release = release_gen.is_some() && !sent;
    let mark_chord = sent && decision.mask == StartMask::Chord;
    let send_toggle = sent && deferred_toggle.is_some();
    if (cancel_release || mark_chord || send_toggle)
        && let Ok(mut guard) = KEYBOARD_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        if cancel_release {
            state.cancel_synthetic_win_up();
        }
        if mark_chord && state.win.last_hook == gesture {
            state.router.mask_delivered();
        }
        if send_toggle
            && let Some(toggle_input) = deferred_toggle
            && state.tx.send(toggle_input).is_ok()
        {
            wakes = true;
        }
    }
    if wakes {
        wake(ui_thread);
    }
    decision.consume(sent)
}

#[cfg(windows)]
fn clear_stale_state_on_reinstall() {
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount() };
    let wake_ui = {
        let mut guard = KEYBOARD_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(state) = guard.as_mut() else {
            HOLDS_WINDOW.store(false, Ordering::Release);
            return;
        };
        let wake_ui = state.clear_stale_state_at(now, is_key_physically_down);
        HOLDS_WINDOW.store(state.router.holds_window(), Ordering::Release);
        wake_ui.then_some(state.ui_thread)
    };
    if let Some(ui_thread) = wake_ui {
        wake(ui_thread);
    }
}

#[cfg(windows)]
struct KeyboardStop(OwnedHandle);

#[cfg(windows)]
impl KeyboardStop {
    fn new() -> Result<Self, String> {
        use windows::Win32::System::Threading::CreateEventW;
        let handle = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("keyboard stop event: {e}"))?;
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    fn signal(&self) -> windows::core::Result<()> {
        use windows::Win32::{Foundation::HANDLE, System::Threading::SetEvent};
        unsafe { SetEvent(HANDLE(self.0.as_raw_handle())) }
    }

    #[cfg(test)]
    fn pump(&self) -> Result<(), String> {
        self.pump_with(|| {})
    }

    fn pump_with(&self, mut on_reinstall: impl FnMut()) -> Result<(), String> {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::INFINITE;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT, WM_QUIT,
        };
        let handles = [HANDLE(self.0.as_raw_handle())];
        let mut msg = MSG::default();
        loop {
            // Stop has priority over a busy message queue. A failed wait also
            // ends the worker so the session can restore the desktop.
            let result = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if result == WAIT_OBJECT_0 {
                return Ok(());
            }
            if result.0 != WAIT_OBJECT_0.0 + 1 {
                return Err(format!(
                    "keyboard wait failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    return Err("keyboard worker received an unexpected quit message".into());
                }
                if msg.hwnd.0.is_null() && msg.message == WM_REINSTALL_KEYBOARD_HOOK {
                    on_reinstall();
                } else {
                    unsafe { DispatchMessageW(&msg) };
                }
            }
            // The hook for the keys runs while this thread looks for messages.
            super::mouse::listen(wants_mouse());
        }
    }
}

/// RAII guard for a live Win32 `WH_KEYBOARD_LL` global keyboard hook routing through `HotkeyRouter`.
/// ONLY installed inside an explicit `motionwm session --opt-in` run.
#[cfg(windows)]
pub struct KeyboardHookGuard {
    stop: Arc<KeyboardStop>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl KeyboardHookGuard {
    pub fn install(resize_step_percent: i32, tx: Sender<KeyboardInput>) -> Result<Self, String> {
        Self::start(HotkeyRouter::new(resize_step_percent), tx)
    }

    pub(crate) fn start(router: HotkeyRouter, tx: Sender<KeyboardInput>) -> Result<Self, String> {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        let ui_thread = unsafe { GetCurrentThreadId() };
        let stop = Arc::new(KeyboardStop::new()?);
        let worker_stop = Arc::clone(&stop);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("motionwm-keyboard".into())
            .spawn(move || {
                let state = HookState {
                    router,
                    tx,
                    ui_thread,
                    hook_thread: unsafe { GetCurrentThreadId() },
                    win: LeftWin::default(),
                    modifiers: HeldModifiers::default(),
                    inferred_alt: false,
                    win_press_gen: 0,
                    pending_synthetic_win_up: 0,
                    workspace_keys_queued: 0,
                    windows: Vec::new(),
                    displays: Vec::new(),
                    wheel: Wheel::default(),
                };
                if let Err(err) = Self::run(state, &ready, &worker_stop) {
                    let _ = ready.send(Err(err));
                }
            })
            .map_err(|err| format!("keyboard thread: {err}"))?;
        match started.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                worker: Some(worker),
            }),
            err => {
                let _ = worker.join();
                Err(match err {
                    Ok(Err(msg)) => msg,
                    _ => "keyboard thread exited during startup".into(),
                })
            }
        }
    }

    fn run(
        state: HookState,
        ready: &std::sync::mpsc::SyncSender<Result<(), String>>,
        stop: &KeyboardStop,
    ) -> Result<(), String> {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CallNextHookEx, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        };

        unsafe extern "system" fn ll_keyboard_proc(
            code: i32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            record_ll_hook_tick();
            if code >= 0 && lparam.0 != 0 {
                let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
                let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                let up = matches!(wparam.0 as u32, WM_KEYUP | WM_SYSKEYUP);
                if (down || up)
                    && kb.vkCode > 0
                    && kb.vkCode < 0xFF
                    && kb.vkCode != u32::from(vk::PACKET)
                    && route_key(
                        KeyEvent {
                            vk: kb.vkCode as u16,
                            is_key_down: down,
                        },
                        kb.time,
                        kb.flags.0 & LLKHF_INJECTED.0 != 0,
                        kb.flags.0 & LLKHF_ALTDOWN.0 != 0,
                        kb.dwExtraInfo,
                    )
                {
                    return LRESULT(1);
                }
            }
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }

        // Prioritize the keyboard hook thread so Windows does not silently
        // evict WH_KEYBOARD_LL on LowLevelHooksTimeout under transient CPU load.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };

        // The worker owns both the hook and the raw input message queue.
        let _sink = super::events::SystemEventWindow::keyboard_sink()?;
        let hook_thread = state.hook_thread;
        let mut hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
                .map_err(|e| format!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"))?;
        record_ll_hook_tick();
        LAST_REINSTALL_TICK_MS.store(0, Ordering::Release);
        REINSTALL_PENDING.store(false, Ordering::Release);
        *KEYBOARD_STATE.lock().expect("keyboard state lock") = Some(state);
        HOOK_THREAD_ID.store(hook_thread, Ordering::Release);
        let outcome = if ready.send(Ok(())).is_ok() {
            stop.pump_with(|| {
                REINSTALL_PENDING.store(false, Ordering::Release);
                // Zero-gap reinstall: install the replacement hook before unhooking the old one.
                match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
                {
                    Ok(new_hook) => {
                        let old_hook = std::mem::replace(&mut hook, new_hook);
                        let _ = unsafe { UnhookWindowsHookEx(old_hook) };
                        let now_ms = record_ll_hook_tick();
                        LAST_REINSTALL_TICK_MS.store(now_ms, Ordering::Release);
                        clear_stale_state_on_reinstall();
                    }
                    Err(err) => {
                        eprintln!("SetWindowsHookExW(WH_KEYBOARD_LL) reinstall failed: {err}");
                    }
                }
            })
        } else {
            Ok(())
        };
        HOOK_THREAD_ID.store(0, Ordering::Release);
        REINSTALL_PENDING.store(false, Ordering::Release);
        LAST_LL_HOOK_TICK_MS.store(0, Ordering::Release);
        LAST_REINSTALL_TICK_MS.store(0, Ordering::Release);
        if let Ok(mut guard) = KEYBOARD_STATE.lock() {
            *guard = None;
        }
        HOLDS_WINDOW.store(false, Ordering::Release);
        super::mouse::listen(false);
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        if let Err(err) = outcome {
            eprintln!("{err}");
        }
        Ok(())
    }

    /// Posts a coalesced zero-gap `WH_KEYBOARD_LL` reinstall request to the hook thread.
    pub(crate) fn reinstall_keyboard_hook() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        let thread = HOOK_THREAD_ID.load(Ordering::Acquire);
        if thread == 0 {
            return;
        }
        if REINSTALL_PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        if unsafe { PostThreadMessageW(thread, WM_REINSTALL_KEYBOARD_HOOK, WPARAM(0), LPARAM(0)) }
            .is_err()
        {
            REINSTALL_PENDING.store(false, Ordering::Release);
        }
    }

    /// Reconciles stale Win and held-key state across a UIPI focus transition
    /// (e.g., entering or leaving an elevated launcher or Task Manager).
    pub(crate) fn reconcile_uipi() {
        let Ok(mut guard) = KEYBOARD_STATE.lock() else {
            return;
        };
        let Some(state) = guard.as_mut() else {
            return;
        };
        let owned_before = state.router.owns_a_button();
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount() };
        state.reconcile_uipi_at(now, is_key_physically_down);
        HOLDS_WINDOW.store(state.router.holds_window(), Ordering::Release);
        if owned_before && !state.router.owns_a_button() {
            wake(state.hook_thread);
        }
    }

    pub(crate) fn workspace_keys_queued() -> u64 {
        KEYBOARD_STATE
            .lock()
            .ok()
            .and_then(|state| state.as_ref().map(|s| s.workspace_keys_queued))
            .unwrap_or_default()
    }

    /// Tells which windows Win and a mouse button take hold of.
    pub(crate) fn offer_windows(windows: Vec<isize>) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.windows = windows;
        }
    }

    /// Tells above which displays Win and the wheel do something.
    pub(crate) fn offer_displays(displays: Vec<WheelArea>) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.displays = displays;
        }
    }

    /// The displays show all of their workspaces from now on, or no longer.
    pub(crate) fn set_in_overview(on: bool) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.set_in_overview(on);
            wake(state.hook_thread);
        }
    }

    /// Enables or disables explicitly requested Overview jump-label capture in the keyboard hook.
    pub(crate) fn set_overview_jump_active(on: bool) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.set_overview_jump_active(on);
            wake(state.hook_thread);
        }
    }

    /// Enables or disables desktop EasyMotion jump-label key capture in the keyboard hook.
    pub(crate) fn set_jump_mode(on: bool) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.set_jump_mode(on);
            wake(state.hook_thread);
        }
    }

    /// Synchronizes live App Switcher capture state in the keyboard hook.
    pub(crate) fn set_switcher_active(hold: Option<crate::input::SwitcherHold>) -> Option<u64> {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            let epoch = state.router.set_switcher_active(hold);
            wake(state.hook_thread);
            return Some(epoch);
        }
        None
    }

    /// Clears App Switcher capture state only when the active session matches `expected_epoch`.
    pub(crate) fn clear_switcher_active_if(expected_epoch: Option<u64>) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
            && state.router.clear_switcher_active_if(expected_epoch)
        {
            wake(state.hook_thread);
        }
    }

    /// Whether a key has ended the overview, because the next ones belong to another app.
    pub(crate) fn has_left_overview() -> bool {
        KEYBOARD_STATE.lock().is_ok_and(|state| {
            let router = state.as_ref().map(|s| &s.router);
            router.is_some_and(|router| !router.in_overview())
        })
    }

    pub fn finish_mode(change: crate::input::ModeChange) {
        if let Ok(mut guard) = KEYBOARD_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.router.finish_mode(change);
            wake(state.hook_thread);
        }
    }

    pub fn disable_binding_mode(name: &str) -> bool {
        let Ok(mut guard) = KEYBOARD_STATE.lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        let changed = state.router.disable_binding_mode(name);
        if changed {
            wake(state.hook_thread);
        }
        changed
    }

    pub fn mode_epoch() -> Option<u64> {
        let guard = KEYBOARD_STATE.lock().ok()?;
        let state = guard.as_ref()?;
        Some(state.router.mode_epoch())
    }

    pub fn mode_snapshot() -> ((bool, Option<usize>), Option<String>) {
        let Ok(guard) = KEYBOARD_STATE.lock() else {
            return Default::default();
        };
        let Some(state) = guard.as_ref() else {
            return Default::default();
        };
        (
            state.router.custom_mode_id(),
            state.router.mode_name().map(str::to_owned),
        )
    }

    fn with_running_router(&self, f: impl FnOnce(&mut HotkeyRouter)) -> Result<(), &'static str> {
        let mut guard = KEYBOARD_STATE.lock().map_err(|_| Self::UNAVAILABLE)?;
        let state = guard.as_mut().ok_or(Self::UNAVAILABLE)?;
        if self
            .worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished())
        {
            return Err(Self::UNAVAILABLE);
        }
        f(&mut state.router);
        Ok(())
    }

    pub(crate) fn check_running(&self) -> Result<(), &'static str> {
        self.with_running_router(|_| {})
    }

    const UNAVAILABLE: &'static str =
        "Keyboard worker unavailable. Restart MotionWM to apply shortcuts.";

    pub fn configure(&self, cfg: &crate::config::MotionConfig) -> Result<(), String> {
        let bindings = crate::input::Bindings::compile(cfg)?;
        self.install_bindings(cfg, bindings).map_err(String::from)
    }

    pub(crate) fn install_bindings(
        &self,
        cfg: &crate::config::MotionConfig,
        bindings: crate::input::Bindings,
    ) -> Result<(), &'static str> {
        let mut guard = KEYBOARD_STATE.lock().map_err(|_| Self::UNAVAILABLE)?;
        let state = guard.as_mut().ok_or(Self::UNAVAILABLE)?;
        if self
            .worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished())
        {
            return Err(Self::UNAVAILABLE);
        }
        state.router.install_bindings(cfg, bindings);
        wake(state.hook_thread);
        Ok(())
    }

    pub(crate) fn request_stop(&self) {
        if let Err(err) = self.stop.signal() {
            eprintln!("Could not signal keyboard shutdown: {err}");
        }
    }
}

#[cfg(windows)]
impl Drop for KeyboardHookGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take()
            && (worker.is_finished() || self.stop.signal().is_ok())
        {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::ManagerCommand;

    fn hook() -> HookState {
        HookState {
            router: HotkeyRouter::default(),
            tx: std::sync::mpsc::channel().0,
            win: LeftWin::default(),
            modifiers: HeldModifiers::default(),
            inferred_alt: false,
            win_press_gen: 0,
            pending_synthetic_win_up: 0,
            ui_thread: 0,
            hook_thread: 0,
            workspace_keys_queued: 0,
            windows: Vec::new(),
            displays: Vec::new(),
            wheel: Wheel::default(),
        }
    }

    const SOME_WINDOW: Grab = Grab {
        window: 7,
        at: (40, 50),
        resizes: false,
    };

    /// What becomes of a button that goes down above a window.
    fn click(state: &mut HookState, button: u16, time: u32) -> KeyDecision {
        state.router.aim_at(Some(Grab {
            resizes: button == vk::RBUTTON,
            ..SOME_WINDOW
        }));
        let has_win = state.router.win_down();
        let is_down = |key| has_win && key == vk::LWIN;
        let (decision, _) = state.route_physical(down(button), time, is_down);
        decision
    }

    #[test]
    fn win_and_a_mouse_button_take_hold_of_a_window_and_start_stays_closed() {
        for button in [vk::LBUTTON, vk::RBUTTON] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            let press = click(&mut state, button, 140);
            let resizes = button == vk::RBUTTON;
            let grab = Grab {
                resizes,
                ..SOME_WINDOW
            };
            assert_eq!(press.action, InputAction::Grab(grab));
            assert!(press.consume(false) && state.router.holds_window());

            // One hand is enough, and no app hears of the other one.
            let other = vk::LBUTTON + vk::RBUTTON - button;
            assert_eq!(click(&mut state, other, 160).action, InputAction::Consume);
            let (release, _) = state.route_physical(up(other), 170, |_| false);
            assert_eq!(release.action, InputAction::Consume);

            // The user lets go of Win first. It has repeated until now.
            for time in [600, 633, 666] {
                let (repeat, _) = state.route_physical(down(vk::LWIN), time, |_| true);
                assert_eq!(repeat.action, InputAction::PassThrough);
            }
            let (win, _) = state.route_physical(up(vk::LWIN), 700, |_| false);
            assert_eq!(win.action, InputAction::PassThrough);
            assert_eq!(win.mask, StartMask::Release);
            assert!(win.consume(true) && !win.consume(false));
            assert!(state.wants_mouse(5_000, |_| false));
            let (release, input) = state.route_physical(up(button), 5_000, |_| false);
            assert_eq!(release.action, InputAction::LetGo);
            assert!(release.consume(false) && input.is_some());
            assert!(!state.router.holds_window() && !state.wants_mouse(5_001, |_| false));

            // Now it is a click like all others.
            assert_eq!(
                click(&mut state, button, 5_100).action,
                InputAction::PassThrough
            );
        }
    }

    /// It has a window that closes, or the user has pressed a shortcut.
    #[test]
    fn a_drag_that_is_over_before_the_button_comes_up_takes_no_other_click() {
        for button in [vk::LBUTTON, vk::RBUTTON] {
            let other = vk::LBUTTON + vk::RBUTTON - button;
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            click(&mut state, button, 140);
            state.router.end_hold();
            assert!(!state.router.holds_window());
            state.route_physical(up(vk::LWIN), 200, |_| false);

            assert_eq!(
                click(&mut state, other, 300).action,
                InputAction::PassThrough
            );
            assert!(!state.router.owns_button(other), "nor its release");
            // Its own release is still no click into an app.
            assert!(state.wants_mouse(5_000, |_| false));
            let (release, _) = state.route_physical(up(button), 5_000, |_| false);
            assert_eq!(release.action, InputAction::Consume);
            assert!(!state.wants_mouse(5_001, |_| false));
        }
    }

    #[test]
    fn other_clicks_stay_with_the_app() {
        for modifier in [vk::LSHIFT, vk::LCTRL, vk::LALT] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            state.route_physical(down(modifier), 110, |_| false);
            let is_down = |key| key == modifier || key == vk::LWIN;
            state.router.aim_at(Some(SOME_WINDOW));
            let (press, _) = state.route_physical(down(vk::LBUTTON), 140, is_down);
            assert!(!press.consume(true), "with {modifier}");
            assert!(!state.router.owns_button(vk::LBUTTON));
        }
        let mut state = hook();
        state.router.set_grabs_windows(false);
        state.route_physical(down(vk::LWIN), 100, |_| false);
        assert!(!state.wants_mouse(110, |_| true), "it is switched off");
        assert!(!click(&mut state, vk::LBUTTON, 140).consume(true));
    }

    #[test]
    fn a_press_is_a_new_one_if_nobody_has_seen_the_last_release() {
        for forgets in [true, false] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            click(&mut state, vk::LBUTTON, 140);
            if forgets {
                state.router.forget_buttons();
                assert!(!state.wants_mouse(9_000, |_| false));
            }
            let press = click(&mut state, vk::LBUTTON, 9_100);
            assert!(matches!(press.action, InputAction::Grab(_)));
        }
    }

    #[test]
    fn the_mouse_is_heard_only_while_win_is_down() {
        let mut state = hook();
        assert!(!state.wants_mouse(90, |_| false));
        state.route_physical(down(vk::LWIN), 100, |_| false);
        // Windows notes the key a moment later.
        assert!(state.wants_mouse(101, |_| false));
        assert!(state.wants_mouse(9_000, |key| key == vk::LWIN));
        assert!(!state.wants_mouse(9_000, |_| false), "a missed release");
        state.route_physical(up(vk::LWIN), 9_100, |_| false);
        assert!(!state.wants_mouse(9_101, |_| true));
    }

    #[test]
    fn the_wheel_belongs_to_the_strip_below_it() {
        use crate::layout::Rect;
        let mut state = hook();
        state.router.set_grabs_windows(false);
        state.displays = vec![WheelArea {
            monitor: 1,
            area: Rect::new(100, 0, 100, 100),
            scrolls: true,
            steps: false,
        }];
        let turn = |state: &mut HookState, turned, x| state.turn_wheel((false, turned), (x, 5), 9);
        assert!(!state.wants_mouse(90, |_| false));
        state.route_physical(down(vk::LWIN), 100, |_| false);
        assert!(state.wants_mouse(110, |_| false), "only for the wheel");
        assert_eq!(turn(&mut state, -120, 150), Some((vk::WHEEL_DOWN, 1)));
        assert_eq!(turn(&mut state, 120, 99), None, "another display");
        // Not even a part of a step is a tap on Win, so Start stays closed.
        for (x, after) in [
            (99, InputAction::ToggleWincast),
            (150, InputAction::PassThrough),
        ] {
            state.route_physical(up(vk::LWIN), 101, |_| false);
            state.route_physical(down(vk::LWIN), 102, |_| false);
            turn(&mut state, 40, x);
            let (release, _) = state.route_physical(up(vk::LWIN), 103, |_| false);
            assert_eq!(release.action, after, "above {x}");
            state.route_physical(down(vk::LWIN), 104, |_| false);
        }
        // Two halves make a step, but not if an app has got something in between.
        for (between, steps) in [(None, 1), (Some(99), 0)] {
            state.wheel = Wheel::default();
            turn(&mut state, 60, 150);
            if let Some(x) = between {
                assert_eq!(turn(&mut state, 60, x), None);
            }
            assert_eq!(turn(&mut state, 60, 150), Some((vk::WHEEL_UP, steps)));
        }
        assert_eq!(turn(&mut state, 120, 200), None);
        state.displays.clear();
        assert!(!state.wants_mouse(110, |_| true));

        // A shortcut of the user works everywhere.
        let keys = "[bindings]\n\"Win+WheelUp\" = \"focus --next-workspace\"";
        let config = crate::config::MotionConfig::from_toml_str(keys).unwrap();
        state.router.configure(&config).unwrap();
        state.router.set_grabs_windows(false);
        assert!(state.wants_mouse(110, |_| true));
        assert_eq!(turn(&mut state, 120, 0), Some((vk::WHEEL_UP, 1)));
        assert_eq!(turn(&mut state, -120, 0), None);
    }

    #[test]
    fn mouse_hook_activates_only_for_matching_non_win_modifiers_and_consumed_buttons() {
        let mut state = hook();
        let cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [input]
            drag_with_win = false

            [bindings]
            "Alt+WheelUp" = "focus --prev-workspace"
            "Ctrl+Alt+MouseBack" = "focus --recent-workspace"
            "#,
        )
        .unwrap();
        state.router.configure(&cfg).unwrap();

        // Idle: mouse hook stays off.
        assert!(!state.wants_mouse(100, |_| false));

        // Plain Alt activates mouse hook (matches Alt+WheelUp).
        state.route_physical(down(vk::LALT), 100, |_| false);
        assert!(state.wants_mouse(110, |k| k == vk::LALT));
        // Missed Alt release over UIPI does not leave the mouse hook stuck after grace window.
        assert!(!state.wants_mouse(9_000, |_| false));
        assert_eq!(
            state.turn_wheel((false, 120), (0, 0), 120),
            Some((vk::WHEEL_UP, 1))
        );

        // Ctrl+Alt activates Ctrl+Alt+MouseBack; releasing modifiers while XButton1 is still held
        // keeps wants_mouse true until XButton1 is released.
        state.route_physical(down(vk::LCTRL), 130, |k| k == vk::LALT || k == vk::LCTRL);
        assert!(state.wants_mouse(140, |k| k == vk::LALT || k == vk::LCTRL));
        let (press, _) =
            state.route_physical(down(vk::XBUTTON1), 150, |k| k == vk::LALT || k == vk::LCTRL);
        assert!(press.consume(true));
        assert!(state.router.owns_button(vk::XBUTTON1));

        state.route_physical(up(vk::LCTRL), 160, |k| k == vk::LALT);
        state.route_physical(up(vk::LALT), 170, |_| false);
        assert!(state.wants_mouse(5_000, |_| false));
        let (release, _) = state.route_physical(up(vk::XBUTTON1), 5_000, |_| false);
        assert_eq!(release.action, InputAction::Consume);
        assert!(!state.router.owns_a_button());
        assert!(!state.wants_mouse(5_001, |_| false));
    }

    #[test]
    fn mouse_button_preflight_reconciles_stale_modifiers_and_marks_unbound_win_click_used() {
        // 1. Missed Shift release while Win stays held recovers Win-drag on click preflight.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |k| k == vk::LWIN);
        state.route_physical(down(vk::LSHIFT), 110, |k| k == vk::LWIN || k == vk::LSHIFT);
        assert!(!state.router.would_grab_button(vk::LBUTTON));
        // Past the grace window, Shift is physically up while Win stays held.
        state.reconcile_modifiers(500, |k| k == vk::LWIN);
        assert!(state.router.would_grab_button(vk::LBUTTON));

        // 2. Explicit `"Win+MouseLeft" = "unbind"` has a configured entry, forwards the click
        // without consuming, and transitions Win from Bare to Used so release won't open Wincast.
        let mut unbind_state = hook();
        let cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Win+MouseLeft" = "unbind"
            "#,
        )
        .unwrap();
        unbind_state.router.configure(&cfg).unwrap();
        unbind_state.route_physical(down(vk::LWIN), 100, |k| k == vk::LWIN);
        assert!(!unbind_state.router.would_grab_button(vk::LBUTTON));
        assert!(unbind_state.router.has_configured_button_entry(vk::LBUTTON));
        let (click, _) = unbind_state.route_physical(down(vk::LBUTTON), 120, |k| k == vk::LWIN);
        assert_eq!(click.action, InputAction::PassThrough);
        let (win_up, _) = unbind_state.route_physical(up(vk::LWIN), 150, |_| false);
        assert_eq!(win_up.action, InputAction::PassThrough);
    }

    #[test]
    fn a_lone_win_tap_opens_start_unless_a_launcher_runs() {
        let mut router = HotkeyRouter::default();
        router.route(down(vk::LWIN));
        let tap = router.route(up(vk::LWIN));
        assert_eq!(start_mask(tap, || true), StartMask::Release);
        assert_eq!(start_mask(tap, || false), StartMask::None);
        // Windows gets the release, so Start opens.
        assert!(!tap.consume(false));

        // A shortcut never opens Start.
        router.route(down(vk::LWIN));
        let chord = router.route(down(vk::KEY_1));
        assert_eq!(start_mask(chord, || false), StartMask::Chord);
    }

    fn down(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            is_key_down: true,
        }
    }

    fn up(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            is_key_down: false,
        }
    }

    #[cfg(windows)]
    #[test]
    fn keyboard_stop_wakes_the_worker_without_a_quit_message() {
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
        let stop = Arc::new(KeyboardStop::new().unwrap());
        let worker_stop = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
            tx.send("ready").unwrap();
            worker_stop.pump().unwrap();
            tx.send("stopped").unwrap();
        });
        let timeout = Duration::from_secs(3);
        assert_eq!(rx.recv_timeout(timeout).unwrap(), "ready");
        stop.signal().unwrap();
        assert_eq!(rx.recv_timeout(timeout).unwrap(), "stopped");
        worker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn unexpected_keyboard_quit_is_not_a_requested_stop() {
        use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
        let worker = std::thread::spawn(|| {
            let stop = KeyboardStop::new().unwrap();
            unsafe { PostQuitMessage(0) };
            stop.pump()
        });
        assert!(worker.join().unwrap().unwrap_err().contains("quit"));
    }

    #[cfg(windows)]
    #[test]
    fn missing_keyboard_router_rejects_binding_installation() {
        let guard = KeyboardHookGuard {
            stop: Arc::new(KeyboardStop::new().unwrap()),
            worker: Some(std::thread::spawn(|| {})),
        };
        assert!(guard.check_running().is_err());
        assert!(
            guard
                .configure(&crate::config::MotionConfig::default())
                .is_err()
        );
    }

    #[test]
    fn failed_chord_mask_retries_in_order_without_releasing_the_next_win_press() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        let (first, _) = state.route_physical(down(vk::KEY_1), 110, |_| false);
        assert_eq!(first.mask, StartMask::Chord);
        // The first SendInput failed. Only swallow Win-up on a complete retry.
        state.route_physical(up(vk::KEY_1), 120, |_| false);
        let (release, _) = state.route_physical(up(vk::LWIN), 130, |_| false);
        assert_eq!(release.mask, StartMask::Release);
        assert!(!release.consume(false));
        assert!(release.consume(true));
        let release_gen = state.begin_synthetic_win_up();
        assert!(!state.handle_synthetic_win_up(up(vk::LWIN), release_gen));
        let stale_gen = state.begin_synthetic_win_up();
        state.route_physical(down(vk::LWIN), 140, |_| false);
        assert!(state.handle_synthetic_win_up(up(vk::LWIN), stale_gen));
        let (_, input) = state.route_physical(down(vk::KEY_2), 150, |_| false);
        assert!(matches!(
            input.unwrap().single_command(),
            Some(ManagerCommand::SwitchWorkspace { workspace: 2, .. })
        ));
    }

    #[test]
    fn rapid_separate_win_taps_ignore_previous_raw_release() {
        let mut state = hook();
        let mut t = u32::MAX - 60;
        for i in 0..300u16 {
            let key = vk::KEY_1 + i % 3;
            state.route_physical(down(vk::LWIN), t, |_| false);
            // The previous Win-up reaches the raw queue after the next hook down.
            state.win.raw(false, t.wrapping_sub(5));
            let (decision, input) = state.route_physical(down(key), t.wrapping_add(12), |_| false);
            assert_eq!(decision.mask, StartMask::Chord);
            assert_eq!(
                input.unwrap().single_command(),
                Some(ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: 1 + (i % 3) as u8,
                })
            );
            // SendInput accepted the pair, but no injected callback is needed.
            state.router.mask_delivered();
            let (a, b) = if i % 2 == 0 {
                (key, vk::LWIN)
            } else {
                (vk::LWIN, key)
            };
            for (k, delta) in [(a, 20), (b, 25)] {
                let (result, input) = state.route_physical(up(k), t.wrapping_add(delta), |_| false);
                assert_eq!(result.consume(true), k == key);
                assert_ne!(result.mask, StartMask::Release);
                assert!(input.is_none());
            }
            t = t.wrapping_add(30);
        }
    }

    #[test]
    fn delayed_raw_down_cannot_resurrect_released_win() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(up(vk::LWIN), 110, |_| false);
        state.win.raw(true, 100);
        let (decision, _) = state.route_physical(down(vk::KEY_Q), 115, |_| false);
        assert_eq!(decision.action, InputAction::PassThrough);
    }

    #[test]
    fn same_tick_raw_up_after_raw_down_cancels_win_even_if_hook_up_is_missing() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.win.raw(true, 100);
        state.win.raw(false, 100);
        let (decision, input) = state.route_physical(down(vk::KEY_Q), 300, |_| false);
        assert_eq!(decision.action, InputAction::PassThrough);
        assert!(input.is_none());
    }

    #[test]
    fn previous_raw_up_tied_with_new_hook_down_does_not_cancel_the_new_tap() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 90, |_| false);
        state.win.raw(true, 90);
        state.route_physical(up(vk::LWIN), 100, |_| false);
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.win.raw(false, 100);
        let (decision, _) = state.route_physical(down(vk::KEY_2), 110, |_| false);
        assert!(matches!(
            decision.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace { workspace: 2, .. })
        ));
    }

    #[test]
    fn held_win_keeps_workspace_digits_after_the_first_chord_grace() {
        for press_again in [false, true] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            let (first, _) = state.route_physical(down(vk::KEY_1), 115, |_| false);
            assert!(first.consume(true));
            state.router.mask_delivered();
            state.route_physical(up(vk::KEY_1), 135, |_| false);
            if press_again {
                state.route_physical(up(vk::LWIN), 140, |_| false);
                state.route_physical(down(vk::LWIN), 165, |_| false);
                state.win.raw(false, 140);
            }
            // No release of the current Win press. The raw and asynchronous
            // snapshots are both unavailable when the next digit arrives.
            let (second, input) = state.route_physical(down(vk::KEY_2), 1100, |_| false);
            assert!(second.consume(true), "press_again={press_again}");
            assert_eq!(
                input.unwrap().single_command(),
                Some(ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: 2,
                })
            );
            state.route_physical(up(vk::KEY_2), 1110, |_| false);
            state.route_physical(up(vk::LWIN), 1120, |_| false);
            let (plain, _) = state.route_physical(down(vk::KEY_2), 1121, |_| false);
            assert_eq!(plain.action, InputAction::PassThrough);
        }
    }

    #[test]
    fn a_held_win_without_a_snapshot_cannot_recover_custom_or_released_digits() {
        let mut state = hook();
        let cfg = crate::config::PreparedConfig::from_toml_str("[bindings]\n\"Win+2\" = \"close\"")
            .unwrap();
        state.router.install_bindings(&cfg.config, cfg.bindings);
        state.route_physical(down(vk::LWIN), 100, |_| false);
        let (custom, _) = state.route_physical(down(vk::KEY_2), 900, |_| false);
        assert_eq!(custom.action, InputAction::PassThrough);

        for raw_release in [true, false] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            state.route_physical(down(vk::KEY_1), 140, |_| false);
            state.route_physical(up(vk::KEY_1), 150, |_| false);
            if raw_release {
                state.win.raw(false, 180);
            } else {
                // An unrelated key ends recovery if the release was missed.
                state.route_physical(down(vk::KEY_V), 230, |_| false);
                state.route_physical(up(vk::KEY_V), 240, |_| false);
            }
            let (plain, _) = state.route_physical(down(vk::KEY_2), 900, |_| false);
            assert_eq!(plain.action, InputAction::PassThrough);
        }
    }

    #[test]
    fn quick_workspace_digits_survive_a_delayed_win_snapshot() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        for (i, key) in [vk::KEY_1, vk::KEY_2, vk::KEY_3].into_iter().enumerate() {
            let time = 115 + i as u32 * 30;
            let (decision, input) = state.route_physical(down(key), time, |_| false);
            assert!(decision.consume(true), "lost digit {key}");
            assert_eq!(
                input.unwrap().single_command(),
                Some(ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: i as u8 + 1,
                })
            );
            state.router.mask_delivered();
            assert!(
                state
                    .route_physical(up(key), time + 10, |_| false)
                    .0
                    .consume(true)
            );
        }
        state.route_physical(up(vk::LWIN), 190, |_| false);
        assert_eq!(
            state
                .route_physical(down(vk::KEY_1), 191, |_| false)
                .0
                .action,
            InputAction::PassThrough
        );
    }

    #[test]
    fn first_win_chord_survives_late_async_and_raw_state() {
        for (key, expected) in [
            (vk::KEY_Q, ManagerCommand::CloseWindow { window: None }),
            (
                vk::KEY_1,
                ManagerCommand::SwitchWorkspace {
                    monitor: None,
                    workspace: 1,
                },
            ),
        ] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            let (decision, input) = state.route_physical(down(key), 130, |_| false);
            assert_eq!(decision.action, InputAction::Command(expected));
            assert!(decision.consume(true));
            assert_eq!(input.unwrap().single_command(), Some(expected));
            state.router.mask_delivered();
            let (repeat, input) = state.route_physical(down(key), 400, |k| k == vk::LWIN);
            assert_eq!(repeat.action, InputAction::Consume);
            assert!(input.is_none());
        }
    }

    #[test]
    fn quick_unassigned_and_right_win_chords_stay_with_windows() {
        for (modifier, key) in [(vk::LWIN, vk::KEY_V), (vk::RWIN, vk::KEY_Q)] {
            let mut state = hook();
            state.route_physical(down(modifier), 100, |_| false);
            let (decision, input) =
                state.route_physical(down(key), 120, |k| k == vk::RWIN && k == modifier);
            assert_eq!(decision.action, InputAction::PassThrough);
            assert_eq!(decision.mask, StartMask::None);
            assert!(input.is_none());
        }
    }

    #[test]
    fn plain_q_after_either_release_or_a_stale_press_is_never_close() {
        for (hook_up, raw_releases, elapsed) in [
            (true, 0, 30),
            (false, 1, 30),
            (false, 0, WIN_SNAPSHOT_GRACE_MS + 1),
        ] {
            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            if raw_releases == 1 {
                state.win.raw(false, 120);
            }
            if hook_up {
                let up = KeyEvent {
                    vk: vk::LWIN,
                    is_key_down: false,
                };
                state.route_physical(up, 120, |_| false);
            }
            let (decision, input) = state.route_physical(down(vk::KEY_Q), 100 + elapsed, |_| false);
            assert_eq!(decision.action, InputAction::PassThrough);
            assert!(input.is_none());
        }
    }

    #[test]
    fn unconfirmed_workspace_burst_cannot_close_a_window() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), u32::MAX - 10, |_| false);
        let (first, _) = state.route_physical(down(vk::KEY_1), 5, |_| false);
        assert!(first.consume(true));
        let (next, _) = state.route_physical(down(vk::KEY_Q), 15, |_| false);
        assert_eq!(next.action, InputAction::PassThrough);
    }

    #[test]
    fn missed_win_down_still_recovers_from_either_signal() {
        for (raw, asynchronous) in [(true, false), (false, true)] {
            let mut state = hook();
            state.win.raw(raw, 180);
            let (decision, _) =
                state.route_physical(down(vk::KEY_1), 200, |vk| asynchronous && vk == vk::LWIN);
            assert!(matches!(
                decision.action,
                InputAction::Command(ManagerCommand::SwitchWorkspace { workspace: 1, .. })
            ));
        }
    }

    #[test]
    fn fast_double_tap_swallows_stale_synthetic_win_up_and_preserves_tap_2_state() {
        let mut state = hook();

        // Tap 1: Win DOWN passes through (no mask), Win UP queues synthetic Win UP.
        let (down1, _) = state.route_physical(down(vk::LWIN), 100, |_| false);
        assert_eq!(down1.action, InputAction::PassThrough);
        assert_eq!(down1.mask, StartMask::None);
        let (up1, _) = state.route_physical(up(vk::LWIN), 120, |_| false);
        assert_eq!(up1.action, InputAction::ToggleWincast);
        assert_eq!(up1.mask, StartMask::Release);
        let tap1_gen = state.begin_synthetic_win_up();
        let tap1_tag = release_tag(tap1_gen);
        assert_eq!(decode_release_tag(tap1_tag), Some(tap1_gen));
        assert_eq!(state.pending_synthetic_win_up, 1);

        // Tap 2 starts BEFORE Tap 1's synthetic Win UP finishes traveling the hook chain.
        let (down2, _) = state.route_physical(down(vk::LWIN), 130, |_| false);
        assert_eq!(down2.action, InputAction::PassThrough);
        assert_eq!(down2.mask, StartMask::None);
        assert!(state.router.win_down());

        // Tap 1's stale synthetic Win UP arrives mid-Tap-2 -> MUST be swallowed
        // and MUST NOT reset MotionWM's hold state.
        let decoded = decode_release_tag(tap1_tag).unwrap();
        assert!(state.handle_synthetic_win_up(up(vk::LWIN), decoded));
        assert_eq!(state.pending_synthetic_win_up, 0);
        assert!(state.router.win_down());

        // Tap 2 finishes cleanly and its own synthetic Win UP passes through.
        let (up2, _) = state.route_physical(up(vk::LWIN), 150, |_| false);
        assert_eq!(up2.action, InputAction::ToggleWincast);
        assert_eq!(up2.mask, StartMask::Release);
        let tap2_gen = state.begin_synthetic_win_up();
        assert!(!state.handle_synthetic_win_up(up(vk::LWIN), tap2_gen));
        assert_eq!(state.pending_synthetic_win_up, 0);
    }

    #[test]
    fn ultra_fast_double_tap_and_rwin_tap_swallow_stale_synthetic_win_up() {
        // Case 1: Tap 2 presses AND releases before Tap 1's synthetic Win UP arrives.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(up(vk::LWIN), 110, |_| false);
        let tap1_gen = state.begin_synthetic_win_up();

        state.route_physical(down(vk::LWIN), 115, |_| false);
        state.route_physical(up(vk::LWIN), 120, |_| false);
        let tap2_gen = state.begin_synthetic_win_up();
        assert_eq!(state.pending_synthetic_win_up, 2);
        assert!(!state.router.win_down());

        // Even though Tap 2 already ended, Tap 1's synthetic Win UP is stale -> swallowed.
        assert!(state.handle_synthetic_win_up(up(vk::LWIN), tap1_gen));
        // Tap 2's fresh synthetic Win UP passes through to win32k.
        assert!(!state.handle_synthetic_win_up(up(vk::LWIN), tap2_gen));
        assert_eq!(state.pending_synthetic_win_up, 0);

        // Case 2: Physical RWin DOWN arrives before Tap 1's synthetic Win UP.
        state.route_physical(down(vk::LWIN), 200, |_| false);
        state.route_physical(up(vk::LWIN), 210, |_| false);
        let tap3_gen = state.begin_synthetic_win_up();
        state.route_physical(down(vk::RWIN), 215, |_| false);
        assert!(state.handle_synthetic_win_up(up(vk::LWIN), tap3_gen));

        // Case 2b: RWin presses AND releases before LWin's synthetic UP arrives.
        // Because neither Win key remains held, Windows must still receive LWin's release.
        state.route_physical(up(vk::RWIN), 220, |_| false);
        state.route_physical(down(vk::LWIN), 250, |_| false);
        state.route_physical(up(vk::LWIN), 260, |_| false);
        let tap4_gen = state.begin_synthetic_win_up();
        state.route_physical(down(vk::RWIN), 265, |_| false);
        state.route_physical(up(vk::RWIN), 270, |_| false);
        assert!(!state.handle_synthetic_win_up(up(vk::LWIN), tap4_gen));

        // Case 3: Dropped earlier synthetic Win UP never causes a later fresh release to be swallowed.
        state.route_physical(down(vk::LWIN), 300, |_| false);
        state.route_physical(up(vk::LWIN), 310, |_| false);
        let _dropped_gen = state.begin_synthetic_win_up();
        state.route_physical(down(vk::LWIN), 400, |_| false);
        state.route_physical(up(vk::LWIN), 410, |_| false);
        let fresh_gen = state.begin_synthetic_win_up();
        assert!(!state.handle_synthetic_win_up(up(vk::LWIN), fresh_gen));
    }

    #[test]
    fn non_trackable_vks_are_ignored_in_hook_even_when_vk0_reports_physically_down() {
        let mut state = hook();
        // Windows 11 GetAsyncKeyState(0) permanently returns -32768 (< 0).
        let is_down = |k: u16| k == 0 || k == vk::PACKET;

        for bad_vk in [0u16, vk::PACKET, 0xFF, 0x100] {
            let (d, input) = state.route_physical(down(bad_vk), 100, is_down);
            assert_eq!(d.action, InputAction::PassThrough);
            assert_eq!(d.mask, StartMask::None);
            assert!(input.is_none());
        }

        // Bare Win tap still triggers cleanly despite vk 0 / 0xE7 before and during the tap.
        state.route_physical(down(vk::LWIN), 110, is_down);
        state.route_physical(down(0), 115, is_down);
        state.route_physical(down(vk::PACKET), 116, is_down);
        let (release, input) = state.route_physical(up(vk::LWIN), 120, is_down);
        assert_eq!(release.action, InputAction::ToggleWincast);
        assert_eq!(release.mask, StartMask::Release);
        assert!(input.is_some());
    }

    #[test]
    fn disabled_bare_win_in_hook_passes_bare_win_untouched_and_keeps_chords() {
        let cfg = crate::config::MotionConfig::from_toml_str("[input]\nbare_win_message = \"\"")
            .expect("empty bare_win_message config");
        let mut state = hook();
        state.router.configure(&cfg).unwrap();

        let (d_down, i_down) = state.route_physical(down(vk::LWIN), 100, |_| false);
        assert_eq!(d_down.action, InputAction::PassThrough);
        assert_eq!(d_down.mask, StartMask::None);
        assert!(i_down.is_none());

        let (d_up, i_up) = state.route_physical(up(vk::LWIN), 120, |_| false);
        assert_eq!(d_up.action, InputAction::PassThrough);
        assert_eq!(d_up.mask, StartMask::None);
        assert!(!d_up.consume(true));
        assert!(i_up.is_none());

        // Win+1 chord still works and masks Start.
        state.route_physical(down(vk::LWIN), 200, |_| false);
        let (d_ws1, i_ws1) = state.route_physical(down(vk::KEY_1), 215, |_| false);
        assert_eq!(d_ws1.mask, StartMask::Chord);
        assert!(d_ws1.consume(true));
        assert_eq!(
            i_ws1.unwrap().single_command(),
            Some(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );
        state.router.mask_delivered();
        assert!(
            state
                .route_physical(up(vk::KEY_1), 225, |_| false)
                .0
                .consume(true)
        );
        assert_eq!(
            state.route_physical(up(vk::LWIN), 235, |_| false).0.action,
            InputAction::PassThrough
        );
    }

    #[test]
    fn uipi_focus_transition_reconciles_stale_win_and_held_keys_without_breaking_chords() {
        let mut state = hook();
        // User presses Win + Shift (raw input also records LWin down), then an elevated
        // window (Wincast / Task Manager) takes focus and UIPI hides the releases.
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.win.raw(true, 100);
        state.route_physical(down(vk::LSHIFT), 110, |k| k == vk::LWIN);
        assert!(state.router.win_down());

        // UIPI transition reconciles stale Win + raw_down_at + Shift.
        state.reconcile_uipi(|_| false);
        assert!(!state.router.win_down());
        assert!(state.win.raw_down_at.is_none());

        // Plain Q or 1 after returning to a Medium-IL window does NOT close or switch workspaces.
        let (plain_q, _) = state.route_physical(down(vk::KEY_Q), 150, |_| false);
        assert_eq!(plain_q.action, InputAction::PassThrough);
        state.route_physical(up(vk::KEY_Q), 160, |_| false);
        let (plain_1, _) = state.route_physical(down(vk::KEY_1), 170, |_| false);
        assert_eq!(plain_1.action, InputAction::PassThrough);
        state.route_physical(up(vk::KEY_1), 180, |_| false);

        // Subsequent Win+1 chord works cleanly (and Shift is NOT stuck!).
        state.route_physical(down(vk::LWIN), 200, |_| false);
        let (chord, input) = state.route_physical(down(vk::KEY_1), 210, |k| k == vk::LWIN);
        assert_eq!(
            chord.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );
        assert_eq!(
            input.unwrap().single_command(),
            Some(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );
        state.router.mask_delivered();
        state.route_physical(up(vk::KEY_1), 220, |k| k == vk::LWIN);
        state.route_physical(up(vk::LWIN), 230, |_| false);

        // Even without an explicit UIPI callback, a stale raw LWin press expires cleanly
        // after the grace window so plain Q never closes a window.
        state.route_physical(down(vk::LWIN), 500, |_| false);
        state.win.raw(true, 500);
        let (after_grace, _) =
            state.route_physical(down(vk::KEY_Q), 500 + WIN_SNAPSHOT_GRACE_MS + 1, |_| false);
        assert_eq!(after_grace.action, InputAction::PassThrough);
        assert!(!state.router.win_down());
        assert!(state.win.raw_down_at.is_none());
    }

    #[test]
    fn fast_three_key_win_chords_survive_lagging_async_modifier_state() {
        use crate::layout::Direction;
        use crate::model::ColumnChange;

        // Win -> Shift -> W (Niri custom binding) with lagging GetAsyncKeyState.
        let cfg = crate::config::MotionConfig::from_toml_str(
            "[layout]\nstyle = \"niri\"\n[niri.bindings]\n\"Win+Shift+W\" = \"column --width next\"\n\"Win+Shift+F\" = \"column --fill\"",
        )
        .unwrap();
        let mut state = hook();
        state.router.configure(&cfg).unwrap();

        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(down(vk::LSHIFT), 115, |_| false);
        let (decision, input) = state.route_physical(down(vk::KEY_W), 130, |_| false);
        assert_eq!(
            decision.action,
            InputAction::Command(ManagerCommand::Column(ColumnChange::NextWidth))
        );
        assert_eq!(decision.mask, StartMask::Chord);
        assert_eq!(
            input.unwrap().single_command(),
            Some(ManagerCommand::Column(ColumnChange::NextWidth))
        );
        state.router.mask_delivered();
        state.route_physical(up(vk::KEY_W), 140, |_| false);
        state.route_physical(up(vk::LSHIFT), 150, |_| false);
        state.route_physical(up(vk::LWIN), 160, |_| false);

        // Win -> Alt -> W and Win -> Alt -> Left with lagging GetAsyncKeyState.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 200, |_| false);
        state.route_physical(down(vk::LALT), 215, |_| false);
        let (w_dec, _) = state.route_physical(down(vk::KEY_W), 230, |_| false);
        assert_eq!(
            w_dec.action,
            InputAction::Command(ManagerCommand::Column(ColumnChange::NextWidth))
        );
        assert_eq!(w_dec.mask, StartMask::Chord);
        state.router.mask_delivered();
        state.route_physical(up(vk::KEY_W), 240, |_| false);
        let (left_dec, _) = state.route_physical(down(vk::LEFT), 255, |_| false);
        assert_eq!(
            left_dec.action,
            InputAction::Command(ManagerCommand::Stack(Direction::Left))
        );
        state.route_physical(up(vk::LEFT), 265, |_| false);
        state.route_physical(up(vk::LALT), 275, |_| false);
        state.route_physical(up(vk::LWIN), 285, |_| false);

        // LLKHF_ALTDOWN also preserves Alt beyond the grace window when GetAsyncKeyState lags.
        state.route_physical(down(vk::LWIN), 400, |_| false);
        state.route_physical(down(vk::LALT), 410, |_| false);
        let (alt_flag_dec, _) =
            state.route_physical_with_flags(down(vk::LEFT), 700, true, |_| false);
        assert_eq!(
            alt_flag_dec.action,
            InputAction::Command(ManagerCommand::Stack(Direction::Left))
        );
    }

    #[test]
    fn held_win_past_grace_keeps_alt_shift_and_arrow_chords_without_snapshot() {
        use crate::layout::Direction;
        use crate::model::ColumnChange;

        // Win held > WIN_SNAPSHOT_GRACE_MS, then Alt + W / Left while is_down returns false.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(down(vk::LALT), 500, |_| false);
        let (w_dec, _) = state.route_physical(down(vk::KEY_W), 530, |_| false);
        assert_eq!(
            w_dec.action,
            InputAction::Command(ManagerCommand::Column(ColumnChange::NextWidth))
        );
        state.router.mask_delivered();
        state.route_physical(up(vk::KEY_W), 540, |_| false);
        let (left_dec, _) = state.route_physical(down(vk::LEFT), 560, |_| false);
        assert_eq!(
            left_dec.action,
            InputAction::Command(ManagerCommand::Stack(Direction::Left))
        );
        state.route_physical(up(vk::LEFT), 570, |_| false);
        state.route_physical(up(vk::LALT), 580, |_| false);
        state.route_physical(up(vk::LWIN), 590, |_| false);

        // Win held > WIN_SNAPSHOT_GRACE_MS, then Shift + Left (SwapDirection) and plain Left.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(down(vk::LSHIFT), 500, |_| false);
        let (swap_dec, _) = state.route_physical(down(vk::LEFT), 530, |_| false);
        assert_eq!(
            swap_dec.action,
            InputAction::Command(ManagerCommand::SwapDirection {
                direction: Direction::Left,
            })
        );
        state.router.mask_delivered();
        state.route_physical(up(vk::LEFT), 540, |_| false);
        state.route_physical(up(vk::LSHIFT), 550, |_| false);

        let (move_dec, _) = state.route_physical(down(vk::RIGHT), 700, |_| false);
        assert_eq!(
            move_dec.action,
            InputAction::Command(ManagerCommand::MoveDirection {
                direction: Direction::Right,
            })
        );
        state.route_physical(up(vk::RIGHT), 710, |_| false);
        state.route_physical(up(vk::LWIN), 720, |_| false);

        // A genuinely stale Shift (no hook UP, past grace window) IS still pruned.
        let mut state = hook();
        state.route_physical(down(vk::LSHIFT), 100, |_| false);
        state.route_physical(down(vk::LWIN), 500, |_| false);
        let (ws1, _) = state.route_physical(down(vk::KEY_1), 520, |_| false);
        assert_eq!(
            ws1.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );
    }

    #[test]
    fn reconcile_uipi_preserves_fresh_modifier_press_before_snapshot_updates() {
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |k| k == vk::LWIN);
        state.route_physical(down(vk::LSHIFT), 120, |k| k == vk::LWIN);

        // UIPI reconciliation fires before GetAsyncKeyState reflects the fresh Shift press.
        state.reconcile_uipi_at(130, |k| k == vk::LWIN);

        let (moved, _) = state.route_physical(down(vk::KEY_2), 140, |k| k == vk::LWIN);
        assert_eq!(
            moved.action,
            InputAction::Command(ManagerCommand::MoveAndFollow {
                window: None,
                monitor: None,
                workspace: 2,
            })
        );

        // Past the grace window, a stale Shift IS pruned on reconciliation.
        state.reconcile_uipi_at(400, |k| k == vk::LWIN);
        let (switched, _) = state.route_physical(down(vk::KEY_3), 410, |k| k == vk::LWIN);
        assert_eq!(
            switched.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 3,
            })
        );
    }

    #[test]
    fn inferred_alt_clears_on_ralt_release_without_clearing_real_lalt() {
        let mut state = hook();

        // Right Alt was already held before hook start: V arrives with LLKHF_ALTDOWN.
        state.route_physical_with_flags(down(vk::KEY_V), 100, true, |_| false);
        state.route_physical(up(vk::KEY_V), 110, |_| false);
        state.route_physical(up(vk::RALT), 120, |_| false);

        // Pressing T within 100 ms without LLKHF_ALTDOWN must pass through (not ToggleFloating).
        let (plain_t, _) = state.route_physical_with_flags(down(vk::KEY_T), 140, false, |_| false);
        assert_eq!(plain_t.action, InputAction::PassThrough);
        state.route_physical(up(vk::KEY_T), 150, |_| false);

        // Conversely, a genuinely held Left Alt must NOT be cleared by releasing Right Alt.
        state.route_physical(down(vk::LALT), 200, |k| k == vk::LALT);
        state.route_physical(up(vk::RALT), 210, |k| k == vk::LALT);
        let (alt_t, _) =
            state.route_physical_with_flags(down(vk::KEY_T), 220, true, |k| k == vk::LALT);
        assert_eq!(
            alt_t.action,
            InputAction::Command(ManagerCommand::ToggleFloating)
        );
    }

    #[test]
    fn inferred_alt_ralt_release_delivers_single_switcher_commit() {
        let mut state = hook();
        // Right Alt was already held before hook startup: Alt+W arrives with LLKHF_ALTDOWN.
        let (d_w, i_w) =
            state.route_physical_with_flags(down(vk::KEY_W), 100, true, |k| k == vk::RALT);
        assert!(d_w.consume(false));
        assert_eq!(
            i_w.unwrap().into_actions().collect::<Vec<_>>(),
            vec![InputAction::SwitcherStep {
                reverse: false,
                scope: None
            }]
        );
        state.route_physical(up(vk::KEY_W), 110, |k| k == vk::RALT);

        // Releasing Right Alt clears the inferred Left Alt and MUST forward the single commit.
        let (d_rel, i_rel) = state.route_physical(up(vk::RALT), 120, |_| false);
        assert!(!d_rel.consume(false));
        assert_eq!(
            i_rel
                .expect("releasing inferred Right Alt must emit SwitcherCommit")
                .into_actions()
                .collect::<Vec<_>>(),
            vec![InputAction::SwitcherCommit]
        );
        assert_eq!(state.router.switcher_hold(), None);
    }

    #[test]
    fn reconcile_uipi_preserves_swallowed_consumed_key_when_snapshot_reports_up() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Ctrl+X" = "launch notepad.exe"
            "#,
        )
        .expect("custom launch binding");
        let mut state = hook();
        state.router.configure(&cfg).unwrap();

        state.route_physical(down(vk::LCTRL), 100, |k| k == vk::LCTRL);
        let (first, first_input) = state.route_physical(down(vk::KEY_X), 110, |k| k == vk::LCTRL);
        assert_eq!(first.action, InputAction::Consume);
        assert!(first_input.is_some());

        // Swallowed X reports up in GetAsyncKeyState while Ctrl stays physically down.
        state.reconcile_uipi_at(150, |k| k == vk::LCTRL);
        let (repeat, repeat_input) = state.route_physical(down(vk::KEY_X), 160, |k| k == vk::LCTRL);
        assert_eq!(repeat.action, InputAction::Consume);
        assert!(repeat_input.is_none());

        // Once Ctrl is also up on a UIPI transition, stale X is cleared so plain X passes through.
        state.reconcile_uipi_at(400, |_| false);
        let (plain_x, _) = state.route_physical(down(vk::KEY_X), 410, |_| false);
        assert_eq!(plain_x.action, InputAction::PassThrough);
    }

    #[test]
    fn phase1_chords_route_cleanly_across_modifier_orders_and_altdown() {
        let mut state = hook();
        let mut t = 100;

        // Win + Alt + P -> TogglePin (LWIN first, then LALT, then P with LLKHF_ALTDOWN).
        state.route_physical_with_flags(down(vk::LWIN), t, false, |k| k == vk::LWIN);
        t += 20;
        state.route_physical_with_flags(down(vk::LALT), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT)
        });
        t += 20;
        let (pin, _) = state.route_physical_with_flags(down(vk::KEY_P), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT)
        });
        assert_eq!(pin.action, InputAction::Command(ManagerCommand::TogglePin));
        for k in [vk::KEY_P, vk::LALT, vk::LWIN] {
            t += 10;
            state.route_physical(up(k), t, |_| false);
        }

        // Alt + Shift + M -> MoveToScratchpad, Alt + Shift + S -> ToggleScratchpad.
        for (vk_key, expected) in [
            (vk::KEY_M, ManagerCommand::MoveToScratchpad),
            (vk::KEY_S, ManagerCommand::ToggleScratchpad { slot: None }),
        ] {
            t += 50;
            state.route_physical_with_flags(down(vk::LALT), t, true, |k| k == vk::LALT);
            t += 15;
            state.route_physical_with_flags(down(vk::LSHIFT), t, true, |k| {
                matches!(k, vk::LALT | vk::LSHIFT)
            });
            t += 15;
            let (dec, _) = state.route_physical_with_flags(down(vk_key), t, true, |k| {
                matches!(k, vk::LALT | vk::LSHIFT)
            });
            assert_eq!(dec.action, InputAction::Command(expected));
            for k in [vk_key, vk::LSHIFT, vk::LALT] {
                t += 10;
                state.route_physical(up(k), t, |_| false);
            }
        }

        // Win + Alt + Space -> ToggleSpecialWorkspace; Win + Alt + Shift + Space -> MoveToSpecialWorkspace.
        t += 50;
        state.route_physical_with_flags(down(vk::LWIN), t, false, |k| k == vk::LWIN);
        t += 15;
        state.route_physical_with_flags(down(vk::LALT), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT)
        });
        t += 15;
        let (sp_toggle, _) = state.route_physical_with_flags(down(vk::SPACE), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT)
        });
        assert_eq!(
            sp_toggle.action,
            InputAction::Command(ManagerCommand::ToggleSpecialWorkspace)
        );
        t += 10;
        state.route_physical_with_flags(up(vk::SPACE), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT)
        });
        t += 15;
        state.route_physical_with_flags(down(vk::LSHIFT), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT | vk::LSHIFT)
        });
        t += 15;
        let (sp_move, _) = state.route_physical_with_flags(down(vk::SPACE), t, true, |k| {
            matches!(k, vk::LWIN | vk::LALT | vk::LSHIFT)
        });
        assert_eq!(
            sp_move.action,
            InputAction::Command(ManagerCommand::MoveToSpecialWorkspace)
        );
    }

    #[test]
    fn classify_injected_routes_wincast_key_down_and_rejects_key_up_zero_and_mask_tags() {
        for tag in [0, MASK_TAG, WINCAST_REPLAY_TAG] {
            assert_eq!(
                classify_injected(down(vk::LWIN), false, tag),
                InjectedAction::Route
            );
            assert_eq!(
                classify_injected(up(vk::LWIN), false, tag),
                InjectedAction::Route
            );
        }

        for key in [vk::LWIN, vk::KEY_O, vk::KEY_1, vk::KEY_Q, vk::KEY_W] {
            assert_eq!(
                classify_injected(down(key), true, WINCAST_REPLAY_TAG),
                InjectedAction::Route
            );
            assert_eq!(
                classify_injected(up(key), true, WINCAST_REPLAY_TAG),
                InjectedAction::Ignore
            );
        }

        for tag in [0, MASK_TAG] {
            assert_eq!(
                classify_injected(down(vk::LWIN), true, tag),
                InjectedAction::Ignore
            );
            assert_eq!(
                classify_injected(up(vk::LWIN), true, tag),
                InjectedAction::Ignore
            );
            assert_eq!(
                classify_injected(down(vk::KEY_Q), true, tag),
                InjectedAction::Ignore
            );
            assert_eq!(
                classify_injected(up(vk::KEY_Q), true, tag),
                InjectedAction::Ignore
            );
        }

        for generation in [0, 42, 0x0ABC] {
            assert_eq!(
                classify_injected(up(vk::LWIN), true, release_tag(generation)),
                InjectedAction::SyntheticWinUp(generation)
            );
        }
    }

    #[test]
    fn wincast_replay_routes_first_win_chords_without_snapshot_and_cleans_up_on_physical_release() {
        use crate::model::ColumnChange;

        for (chord_injected, chord_tag) in [(false, 0), (true, WINCAST_REPLAY_TAG)] {
            // Win+O -> ToggleOverview.
            let mut state = hook();
            let (win_dec, win_in) = state
                .route_injected_key(down(vk::LWIN), 100, true, false, WINCAST_REPLAY_TAG, |_| {
                    false
                })
                .expect("Wincast LWIN down must route");
            assert_eq!(win_dec.action, InputAction::PassThrough);
            assert_eq!(win_dec.mask, StartMask::None);
            assert!(win_in.is_none());

            let (dec, input) = state
                .route_injected_key(
                    down(vk::KEY_O),
                    115,
                    chord_injected,
                    false,
                    chord_tag,
                    |_| false,
                )
                .expect("Win+O chord key must route");
            assert_eq!(dec.action, InputAction::ToggleOverview);
            assert_eq!(dec.mask, StartMask::Chord);
            assert!(dec.consume(true));
            assert_eq!(
                input.unwrap().into_actions().collect::<Vec<_>>(),
                vec![InputAction::ToggleOverview]
            );
            state.router.mask_delivered();
            let (up_o, _) = state
                .route_injected_key(up(vk::KEY_O), 125, false, false, 0, |_| false)
                .unwrap();
            assert_eq!(up_o.action, InputAction::Consume);
            let (up_win, up_win_in) = state
                .route_injected_key(up(vk::LWIN), 135, false, false, 0, |_| false)
                .unwrap();
            assert_eq!(up_win.action, InputAction::PassThrough);
            assert_eq!(up_win.mask, StartMask::None);
            assert!(up_win_in.is_none());
            assert!(!state.router.win_down());
            assert!(state.win.confirmed_at.is_none());
            assert_eq!(state.win.last_hook, Some((135, false)));
            assert_eq!(
                state
                    .route_physical(down(vk::KEY_O), 145, |_| false)
                    .0
                    .action,
                InputAction::PassThrough
            );

            // Win+1 -> SwitchWorkspace { workspace: 1 }, Win+Q -> CloseWindow.
            for (key, expected) in [
                (
                    vk::KEY_1,
                    ManagerCommand::SwitchWorkspace {
                        monitor: None,
                        workspace: 1,
                    },
                ),
                (vk::KEY_Q, ManagerCommand::CloseWindow { window: None }),
            ] {
                let mut state = hook();
                state
                    .route_injected_key(
                        down(vk::LWIN),
                        100,
                        true,
                        false,
                        WINCAST_REPLAY_TAG,
                        |_| false,
                    )
                    .expect("Wincast LWIN down must route");
                let (dec, input) = state
                    .route_injected_key(down(key), 115, chord_injected, false, chord_tag, |_| false)
                    .expect("Win chord key must route");
                assert_eq!(dec.action, InputAction::Command(expected));
                assert_eq!(dec.mask, StartMask::Chord);
                assert!(dec.consume(true));
                assert_eq!(input.unwrap().single_command(), Some(expected));
                state.router.mask_delivered();
                let (up_key, _) = state
                    .route_injected_key(up(key), 125, false, false, 0, |_| false)
                    .unwrap();
                assert_eq!(up_key.action, InputAction::Consume);
                let (up_win, up_win_in) = state
                    .route_injected_key(up(vk::LWIN), 135, false, false, 0, |_| false)
                    .unwrap();
                assert_eq!(up_win.action, InputAction::PassThrough);
                assert_eq!(up_win.mask, StartMask::None);
                assert!(up_win_in.is_none());
                assert!(!state.router.win_down());
                assert!(state.win.confirmed_at.is_none());
                assert_eq!(state.win.last_hook, Some((135, false)));
                assert_eq!(
                    state.route_physical(down(key), 145, |_| false).0.action,
                    InputAction::PassThrough
                );
            }

            // Win+Alt+W -> Column(NextWidth).
            let mut state = hook();
            state
                .route_injected_key(down(vk::LWIN), 100, true, false, WINCAST_REPLAY_TAG, |_| {
                    false
                })
                .expect("Wincast LWIN down must route");
            let (alt_dec, _) = state
                .route_injected_key(down(vk::LALT), 110, chord_injected, true, chord_tag, |_| {
                    false
                })
                .expect("Win+Alt chord LALT must route");
            assert_eq!(alt_dec.action, InputAction::PassThrough);
            let expected = ManagerCommand::Column(ColumnChange::NextWidth);
            let (w_dec, w_in) = state
                .route_injected_key(
                    down(vk::KEY_W),
                    120,
                    chord_injected,
                    true,
                    chord_tag,
                    |_| false,
                )
                .expect("Win+Alt+W chord key must route");
            assert_eq!(w_dec.action, InputAction::Command(expected));
            assert_eq!(w_dec.mask, StartMask::Chord);
            assert!(w_dec.consume(true));
            assert_eq!(w_in.unwrap().single_command(), Some(expected));
            state.router.mask_delivered();
            let (up_w, _) = state
                .route_injected_key(up(vk::KEY_W), 130, false, true, 0, |_| false)
                .unwrap();
            assert_eq!(up_w.action, InputAction::Consume);
            let (up_alt, _) = state
                .route_injected_key(up(vk::LALT), 140, false, false, 0, |_| false)
                .unwrap();
            assert_eq!(up_alt.action, InputAction::PassThrough);
            let (up_win, up_win_in) = state
                .route_injected_key(up(vk::LWIN), 150, false, false, 0, |_| false)
                .unwrap();
            assert_eq!(up_win.action, InputAction::PassThrough);
            assert_eq!(up_win.mask, StartMask::None);
            assert!(up_win_in.is_none());
            assert!(!state.router.win_down());
            assert!(!state.router.is_alt_held());
            assert!(state.win.confirmed_at.is_none());
            assert_eq!(state.win.last_hook, Some((150, false)));
            assert_eq!(
                state
                    .route_physical(down(vk::KEY_W), 160, |_| false)
                    .0
                    .action,
                InputAction::PassThrough
            );
        }
    }

    #[test]
    fn wincast_replay_rejects_injected_key_up_and_untrusted_injected_key_downs() {
        // Injected key-up with WINCAST_REPLAY_TAG is ignored and preserves held Win without ToggleWincast.
        let mut state = hook();
        state
            .route_injected_key(down(vk::LWIN), 100, true, false, WINCAST_REPLAY_TAG, |_| {
                false
            })
            .expect("Wincast LWIN down must route");
        assert!(
            state
                .route_injected_key(up(vk::LWIN), 110, true, false, WINCAST_REPLAY_TAG, |_| {
                    false
                })
                .is_none()
        );
        assert!(state.router.win_down());
        assert_eq!(state.win.last_hook, Some((100, true)));
        assert_eq!(state.win.confirmed_at, Some(100));
        assert!(
            state
                .route_injected_key(up(vk::KEY_1), 115, true, false, WINCAST_REPLAY_TAG, |_| {
                    false
                })
                .is_none()
        );
        let (ws1, ws1_in) = state
            .route_injected_key(down(vk::KEY_1), 120, false, false, 0, |_| false)
            .unwrap();
        assert_eq!(
            ws1.action,
            InputAction::Command(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );
        assert_eq!(
            ws1_in.unwrap().single_command(),
            Some(ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 1,
            })
        );

        // Injected key-down with tag == 0 or tag == MASK_TAG is rejected without mutating state.
        for tag in [0, MASK_TAG] {
            let mut state = hook();
            assert!(
                state
                    .route_injected_key(down(vk::LWIN), 100, true, false, tag, |_| false)
                    .is_none()
            );
            assert!(!state.router.win_down());
            assert!(state.win.last_hook.is_none());
            assert!(state.win.confirmed_at.is_none());
            assert_eq!(state.win_press_gen, 0);
            assert_eq!(
                state
                    .route_physical(down(vk::KEY_1), 110, |_| false)
                    .0
                    .action,
                InputAction::PassThrough
            );

            let mut state = hook();
            state.route_physical(down(vk::LWIN), 100, |_| false);
            assert!(
                state
                    .route_injected_key(down(vk::KEY_Q), 110, true, false, tag, |_| true)
                    .is_none()
            );
            assert!(state.win.first);
            assert_eq!(state.win.confirmed_at, Some(100));
        }
    }

    #[test]
    fn should_reinstall_stale_hook_respects_threshold_keys_and_cooldown() {
        // Stale physical non-Win key-downs (> 500 ms), including low uptime.
        assert!(should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            1_501,
            Some(1_000),
            None
        ));
        assert!(should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            600,
            Some(50),
            None
        ));

        // Exact threshold boundary (500 ms), below threshold, and clock skew.
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            1_500,
            Some(1_000),
            None
        ));
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            1_499,
            Some(1_000),
            None
        ));
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            1_000,
            Some(1_000),
            None
        ));
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            900,
            Some(1_000),
            None
        ));

        // Win keys, key-ups, non-trackable VKs, and missing last LL tick never trigger reinstall.
        assert!(!should_reinstall_stale_hook(
            vk::LWIN,
            true,
            5_000,
            Some(1_000),
            None
        ));
        assert!(!should_reinstall_stale_hook(
            vk::RWIN,
            true,
            5_000,
            Some(1_000),
            None
        ));
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            false,
            5_000,
            Some(1_000),
            None
        ));
        for bad_vk in [0u16, vk::PACKET, 0xFF, 0x100] {
            assert!(!should_reinstall_stale_hook(
                bad_vk,
                true,
                5_000,
                Some(1_000),
                None
            ));
        }
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            5_000,
            None,
            None
        ));

        // Cooldown rate-limit (2_000 ms).
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            3_999,
            Some(1_000),
            Some(2_000)
        ));
        assert!(should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            4_000,
            Some(1_000),
            Some(2_000)
        ));
        assert!(!should_reinstall_stale_hook(
            vk::KEY_Q,
            true,
            1_900,
            Some(1_000),
            Some(2_000)
        ));
    }

    #[test]
    fn clear_stale_state_resets_transient_state_keeps_bindings_and_reports_mode_exit() {
        let cfg = crate::config::MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Win+2" = "close"
            "Ctrl+Alt+T" = "mode tabs"
            [modes.tabs]
            "j" = "cycle-stack next"
            "#,
        )
        .unwrap();
        let mut state = hook();
        state.router.configure(&cfg).unwrap();

        // Normal mode: dirty Win, modifier, inferred_alt, and pending_synthetic_win_up.
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.win.raw(true, 100);
        state.route_physical(down(vk::LSHIFT), 110, |k| k == vk::LWIN);
        state.inferred_alt = true;
        state.pending_synthetic_win_up = 2;
        let gen_before = state.win_press_gen;
        assert!(state.router.win_down());
        assert!(state.win.raw_down_at.is_some());
        assert!(state.modifiers.down_at.iter().any(Option::is_some));

        assert!(!state.clear_stale_state_at(115, |_| false));
        assert!(!state.router.win_down());
        assert!(!state.router.is_held(vk::LSHIFT));
        assert_eq!(state.win.last_hook, Some((115, false)));
        assert!(state.win.raw_down_at.is_none());
        assert!(state.win.confirmed_at.is_none());
        assert!(!state.win.first);
        assert!(state.modifiers.down_at.iter().all(Option::is_none));
        assert!(!state.inferred_alt);
        assert_eq!(state.pending_synthetic_win_up, 0);
        // Preserving win_press_gen allows an in-flight synthetic Win-up from before
        // reinstall to reach win32k instead of leaving LWIN logically stuck down.
        assert_eq!(state.win_press_gen, gen_before);
        assert!(!state.handle_synthetic_win_up(up(vk::LWIN), gen_before));

        // Stale plain Q passes through; configured Win+2 binding still works on a fresh press.
        let (plain_q, input_q) = state.route_physical(down(vk::KEY_Q), 120, |_| false);
        assert_eq!(plain_q.action, InputAction::PassThrough);
        assert!(input_q.is_none());

        state.route_physical(down(vk::LWIN), 200, |_| false);
        let (win2, win2_in) = state.route_physical(down(vk::KEY_2), 210, |k| k == vk::LWIN);
        assert_eq!(
            win2.action,
            InputAction::Command(ManagerCommand::CloseWindow { window: None })
        );
        assert_eq!(
            win2_in.unwrap().single_command(),
            Some(ManagerCommand::CloseWindow { window: None })
        );
        state.router.mask_delivered();
        state.route_physical(up(vk::KEY_2), 220, |k| k == vk::LWIN);
        state.route_physical(up(vk::LWIN), 230, |_| false);

        // Active resize mode -> returns true and clears mode.
        state.route_physical_with_flags(down(vk::LALT), 300, true, |_| false);
        state.route_physical_with_flags(down(vk::LSHIFT), 310, true, |k| k == vk::LALT);
        state.route_physical_with_flags(down(vk::KEY_E), 320, true, |k| {
            matches!(k, vk::LALT | vk::LSHIFT)
        });
        assert!(state.router.in_resize_mode());
        assert!(state.clear_stale_state());
        assert!(!state.router.in_resize_mode());
        assert_eq!(state.router.custom_mode_id(), (false, None));

        // Active custom mode -> returns true, clears mode, and preserves configured bindings.
        state.route_physical_with_flags(down(vk::LCTRL), 400, false, |_| false);
        state.route_physical_with_flags(down(vk::LALT), 410, true, |k| k == vk::LCTRL);
        state.route_physical_with_flags(down(vk::KEY_T), 420, true, |k| {
            matches!(k, vk::LCTRL | vk::LALT)
        });
        assert_eq!(state.router.mode_name(), Some("tabs"));
        assert!(state.clear_stale_state());
        assert_eq!(state.router.mode_name(), None);
        assert_eq!(state.router.custom_mode_id(), (false, None));

        state.route_physical(down(vk::LWIN), 500, |_| false);
        let (win2_after_mode, _) = state.route_physical(down(vk::KEY_2), 510, |k| k == vk::LWIN);
        assert_eq!(
            win2_after_mode.action,
            InputAction::Command(ManagerCommand::CloseWindow { window: None })
        );
    }

    #[test]
    fn clear_stale_state_notifies_ui_to_dismiss_active_jump_and_switcher_overlays() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = HookState { tx, ..hook() };

        // Active Jump Mode -> emits CancelJump and wakes UI.
        state.router.set_jump_mode(true);
        assert!(state.clear_stale_state());
        assert!(!state.router.in_jump_mode());
        let jump_msg = rx.try_recv().expect("CancelJump must be queued");
        assert_eq!(
            jump_msg.into_actions().collect::<Vec<_>>(),
            vec![InputAction::CancelJump]
        );
        assert!(rx.try_recv().is_err());

        // Active App Switcher -> emits SwitcherCancel tagged with the active session epoch and wakes UI.
        let epoch = state
            .router
            .set_switcher_active(Some(crate::input::SwitcherHold::Alt));
        assert!(state.clear_stale_state());
        assert_eq!(state.router.switcher_hold(), None);
        assert_ne!(state.router.switcher_epoch(), epoch);
        let switcher_msg = rx.try_recv().expect("SwitcherCancel must be queued");
        assert_eq!(switcher_msg.switcher_epoch(), Some(epoch));
        assert_eq!(
            switcher_msg.into_actions().collect::<Vec<_>>(),
            vec![InputAction::SwitcherCancel]
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn reinstall_preserves_held_close_repeat_suppression_and_rejects_delayed_raw_win_down() {
        // 1. Holding Win+Q across a hook reinstall must not fire a second CloseWindow on repeat.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        let (first, first_in) = state.route_physical(down(vk::KEY_Q), 110, |k| k == vk::LWIN);
        assert_eq!(
            first.action,
            InputAction::Command(ManagerCommand::CloseWindow { window: None })
        );
        assert!(first_in.is_some());
        state.router.mask_delivered();

        // Reinstall runs while LWIN and swallowed Q are still physically held.
        assert!(!state.clear_stale_state_at(150, |k| k == vk::LWIN));
        assert!(state.router.win_down());

        // OS key-repeat of Q must be suppressed (no second CloseWindow).
        let (repeat, repeat_in) = state.route_physical(down(vk::KEY_Q), 180, |k| k == vk::LWIN);
        assert_eq!(repeat.action, InputAction::Consume);
        assert!(repeat_in.is_none());

        // Releasing Q and LWIN returns to normal pass-through.
        assert_eq!(
            state
                .route_physical(up(vk::KEY_Q), 200, |k| k == vk::LWIN)
                .0
                .action,
            InputAction::Consume
        );
        assert_eq!(
            state.route_physical(up(vk::LWIN), 210, |_| false).0.action,
            InputAction::PassThrough
        );
        assert_eq!(
            state
                .route_physical(down(vk::KEY_Q), 220, |_| false)
                .0
                .action,
            InputAction::PassThrough
        );

        // 2. A queued pre-reset WM_INPUT LWIN key-down cannot revive Win after reinstall.
        let mut state = hook();
        state.route_physical(down(vk::LWIN), 100, |_| false);
        state.route_physical(up(vk::LWIN), 110, |_| false);
        assert!(!state.clear_stale_state_at(115, |_| false));
        // Delayed raw LWIN down stamped 100 arrives after reinstall -> must be rejected.
        state.win.raw(true, 100);
        assert!(state.win.raw_down_at.is_none());
        let (plain_q, plain_q_in) = state.route_physical(down(vk::KEY_Q), 120, |_| false);
        assert_eq!(plain_q.action, InputAction::PassThrough);
        assert!(plain_q_in.is_none());

        // 3. Holding RALT+W (inferred_alt via LLKHF_ALTDOWN) across reinstall cancels
        // the switcher and keeps W repeat suppressed instead of reopening it.
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = HookState { tx, ..hook() };
        let (first_w, _) =
            state.route_physical_with_flags(down(vk::KEY_W), 100, true, |k| k == vk::RALT);
        assert!(matches!(first_w.action, InputAction::SwitcherStep { .. }));
        assert!(state.inferred_alt);
        assert!(state.clear_stale_state_at(150, |k| k == vk::RALT));
        assert!(state.inferred_alt);
        assert_eq!(state.router.switcher_hold(), None);
        assert_eq!(
            rx.try_recv()
                .expect("SwitcherCancel must be queued")
                .into_actions()
                .collect::<Vec<_>>(),
            vec![InputAction::SwitcherCancel]
        );
        let (repeat_w, repeat_w_in) =
            state.route_physical_with_flags(down(vk::KEY_W), 260, true, |k| k == vk::RALT);
        assert_eq!(repeat_w.action, InputAction::Consume);
        assert!(repeat_w_in.is_none());
        assert_eq!(state.router.switcher_hold(), None);
    }

    #[cfg(windows)]
    #[test]
    fn keyboard_stop_pump_with_invokes_reinstall_callback() {
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
        };

        let stop = Arc::new(KeyboardStop::new().unwrap());
        let worker_stop = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (reinstall_tx, reinstall_rx) = mpsc::channel();
        let count = Arc::new(AtomicU32::new(0));
        let worker_count = Arc::clone(&count);
        let worker = std::thread::spawn(move || {
            let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
            let tid = unsafe { GetCurrentThreadId() };
            ready_tx.send(tid).unwrap();
            worker_stop
                .pump_with(|| {
                    let n = worker_count.fetch_add(1, Ordering::SeqCst) + 1;
                    reinstall_tx.send(n).unwrap();
                })
                .unwrap();
        });

        let timeout = Duration::from_secs(3);
        let tid = ready_rx.recv_timeout(timeout).unwrap();
        unsafe {
            PostThreadMessageW(tid, WM_REINSTALL_KEYBOARD_HOOK, WPARAM(0), LPARAM(0)).unwrap();
        }
        assert_eq!(reinstall_rx.recv_timeout(timeout).unwrap(), 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        stop.signal().unwrap();
        worker.join().unwrap();
    }
}

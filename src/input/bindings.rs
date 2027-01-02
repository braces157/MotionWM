use super::sequence::{Step, launch_step, tokenize};
use super::*;
use crate::compat_ws::{CompatCommand as C, parse_compat_command};
use crate::config::{LayoutStyle, MotionConfig};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
enum Action {
    Send(InputAction),
    Sequence(KeyboardInput),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeChange {
    epoch: Option<u64>,
    mode: Mode,
}

impl ModeChange {
    fn unconditional(mode: Mode) -> Self {
        Self { epoch: None, mode }
    }

    pub(super) fn epoch(&self) -> Option<u64> {
        self.epoch
    }

    pub fn with_epoch_if_none(&mut self, epoch: u64) {
        if self.epoch.is_none() {
            self.epoch = Some(epoch);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Custom(Option<usize>),
    Resize,
}

#[derive(Debug, Clone)]
struct Binding {
    action: Action,
    end_mode: Option<Mode>,
}

/// By mode, modifiers and key.
type Entries = BTreeMap<(Option<usize>, u8, u16), Binding>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Bindings {
    names: Vec<String>,
    entries: Entries,
}

fn chord(text: &str, modal: bool) -> Option<(u8, u16)> {
    let normalized = text.to_ascii_lowercase();
    let mut parts = normalized.split('+').map(str::trim);
    let key = parts.next_back()?;
    let mut mods = 0;
    for m in parts {
        let flag = match m {
            "win" => 1,
            "shift" => 2,
            "alt" => 4,
            "ctrl" => 8,
            _ => return None,
        };
        if mods & flag != 0 {
            return None;
        }
        mods |= flag;
    }
    let code = match key {
        "left" => vk::LEFT,
        "right" => vk::RIGHT,
        "up" => vk::UP,
        "down" => vk::DOWN,
        "enter" | "return" => vk::RETURN,
        "escape" | "esc" => vk::ESCAPE,
        "space" => vk::SPACE,
        "tab" => vk::TAB,
        "backspace" => 8,
        "insert" | "ins" => vk::INSERT,
        "delete" | "del" => vk::DELETE,
        "home" => vk::HOME,
        "end" => vk::END,
        "pageup" => vk::PAGE_UP,
        "pagedown" => vk::PAGE_DOWN,
        "mouseleft" | "mousel" => vk::LBUTTON,
        "mouseright" | "mouser" => vk::RBUTTON,
        "mousemiddle" | "mousem" => vk::MBUTTON,
        "mouseback" | "xbutton1" | "mouse4" => vk::XBUTTON1,
        "mouseforward" | "xbutton2" | "mouse5" => vk::XBUTTON2,
        "wheelup" | "wheelscrollup" => vk::WHEEL_UP,
        "wheeldown" | "wheelscrolldown" => vk::WHEEL_DOWN,
        "wheelleft" | "wheelscrollleft" => vk::WHEEL_LEFT,
        "wheelright" | "wheelscrollright" => vk::WHEEL_RIGHT,
        "`" | "grave" | "tilde" | "~" => vk::OEM_3,
        "[" => vk::OEM_4,
        "]" => vk::OEM_6,
        "-" | "minus" => vk::OEM_MINUS,
        "=" | "equal" | "plus" => vk::OEM_PLUS,
        "," | "comma" => vk::OEM_COMMA,
        "." | "period" => vk::OEM_PERIOD,
        "/" | "slash" => vk::OEM_2,
        ";" | "semicolon" => vk::OEM_1,
        "'" | "quote" | "apostrophe" => vk::OEM_7,
        "\\" | "backslash" => vk::OEM_5,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
            k.as_bytes()[0].to_ascii_uppercase() as u16
        }
        k if k.starts_with("numpad") || k.starts_with("num") => {
            let digits = k.strip_prefix("numpad").or_else(|| k.strip_prefix("num"))?;
            if digits.len() == 1 && digits.as_bytes()[0].is_ascii_digit() {
                vk::NUMPAD0 + u16::from(digits.as_bytes()[0] - b'0')
            } else {
                return None;
            }
        }
        k => {
            0x6f + k
                .strip_prefix('f')?
                .parse::<u16>()
                .ok()
                .filter(|n| (1..=24).contains(n))?
        }
    };
    if (!modal && mods & 13 == 0)
        || (code == vk::TAB && mods & 4 != 0)
        || (mods == 6 && code == vk::KEY_Q)
    {
        return None;
    }
    Some((mods, code))
}

impl Bindings {
    pub(super) fn keys(&self) -> impl Iterator<Item = u16> {
        self.entries.keys().map(|&(_, _, key)| key)
    }

    pub(crate) fn count(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn mouse_count(&self) -> usize {
        self.entries
            .keys()
            .filter(|&&(_, _, key)| vk::is_button(key) || vk::is_wheel(key))
            .count()
    }

    pub(super) fn binds_mouse_for(&self, mode: Option<usize>, mods: u8) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        const MOUSE_KEYS: [u16; 9] = [
            vk::LBUTTON,
            vk::RBUTTON,
            vk::MBUTTON,
            vk::XBUTTON1,
            vk::XBUTTON2,
            vk::WHEEL_UP,
            vk::WHEEL_DOWN,
            vk::WHEEL_LEFT,
            vk::WHEEL_RIGHT,
        ];
        MOUSE_KEYS.into_iter().any(|key| {
            self.find(mode, mods, key)
                .is_some_and(|b| !matches!(b.action, Action::Send(InputAction::PassThrough)))
        })
    }

    fn find(&self, mode: Option<usize>, mods: u8, key: u16) -> Option<&Binding> {
        let of_mode = self.entries.get(&(mode, mods, key));
        of_mode.or_else(|| self.entries.get(&(None, mods, key)))
    }

    pub(crate) fn compile(cfg: &MotionConfig) -> Result<Self, String> {
        let mut result = Self {
            names: cfg.modes.keys().cloned().collect(),
            ..Self::default()
        };
        if result.names.iter().any(|s| {
            s.is_empty()
                || s.contains(char::is_whitespace)
                || matches!(s.as_str(), "default" | "resize")
        }) {
            return Err("invalid or reserved mode name".into());
        }
        let mut entries = result.read(None, &cfg.bindings, cfg)?;
        for (i, table) in cfg.modes.values().enumerate() {
            entries.extend(result.read(Some(i), table, cfg)?);
        }
        // What the user sets for one style counts more. A mistake shows with the other one, too.
        let styles = [
            (LayoutStyle::Hyprland, &cfg.hyprland),
            (LayoutStyle::Niri, &cfg.niri),
            (LayoutStyle::Tags, &cfg.tags),
        ];
        for (style, section) in styles {
            let own = result.read(None, &section.bindings, cfg)?;
            if style == cfg.layout.style {
                entries.extend(own);
            }
        }
        result.entries = entries;
        Ok(result)
    }

    fn read(
        &self,
        mode: Option<usize>,
        table: &BTreeMap<String, String>,
        cfg: &MotionConfig,
    ) -> Result<Entries, String> {
        let mut entries = Entries::new();
        for (key, command) in table {
            let (mods, code) = chord(key, mode.is_some())
                .ok_or_else(|| format!("invalid or reserved binding {key:?}"))?;
            let action = self
                .parse(command, cfg)
                .ok_or_else(|| format!("invalid command for binding {key:?}"))?;
            if entries.insert((mode, mods, code), action).is_some() {
                return Err(format!("duplicate binding {key:?}"));
            }
        }
        Ok(entries)
    }

    /// Validates whether `text` parses as a valid single or chained binding command.
    pub fn can_parse_action(&self, text: &str, cfg: &MotionConfig) -> bool {
        self.parse(text, cfg).is_some()
    }

    /// Compiles a binding command string into an executable `KeyboardInput` (used by touchpad gestures).
    pub fn compile_action(&self, text: &str, cfg: &MotionConfig) -> Option<KeyboardInput> {
        let binding = self.parse(text, cfg)?;
        let end_mode = binding.end_mode.map(ModeChange::unconditional);
        match (binding.action, end_mode) {
            (Action::Send(InputAction::Consume), Some(mode)) => {
                Some(KeyboardInput::sequence(Vec::new()).with_end_mode(Some(mode)))
            }
            (Action::Send(action), Some(mode)) => Some(
                KeyboardInput::sequence(vec![Step::Dispatch(action)]).with_end_mode(Some(mode)),
            ),
            (Action::Send(action), None) => Some(KeyboardInput::single(action)),
            (Action::Sequence(seq), end) => Some(seq.with_end_mode(end)),
        }
    }

    fn parse(&self, text: &str, cfg: &MotionConfig) -> Option<Binding> {
        let commands = tokenize(text)?;
        let mut steps = Vec::new();
        let mut end_mode = None;
        for (i, words) in commands.iter().enumerate() {
            let last = i + 1 == commands.len();
            let args: Vec<_> = words.iter().map(String::as_str).collect();
            match args.as_slice() {
                ["mode", name] if last => {
                    end_mode = Some(match *name {
                        "default" => Mode::Custom(None),
                        "resize" => Mode::Resize,
                        _ => Mode::Custom(Some(self.names.iter().position(|s| s == name)?)),
                    });
                }
                ["unbind"] if commands.len() == 1 => {
                    steps.push(Step::Dispatch(InputAction::PassThrough))
                }
                ["launch", program, ..] => steps.push(launch_step(program, &words[2..])?),
                ["wm-reload-config"] if !last => return None,
                ["wm-reload-app"] if !last => return None,
                _ => steps.push(Step::Dispatch(Self::dispatch_action(&args, cfg)?)),
            }
        }
        let action = match steps.as_slice() {
            [] => Action::Send(InputAction::Consume),
            [Step::Dispatch(action)] if end_mode.is_none() => Action::Send(*action),
            _ => Action::Sequence(KeyboardInput::sequence(steps)),
        };
        Some(Binding { action, end_mode })
    }

    fn dispatch_action(args: &[&str], cfg: &MotionConfig) -> Option<InputAction> {
        use ManagerCommand as M;
        let max = cfg.layout.max_workspaces_per_monitor;
        let command = match args {
            ["close"] => M::CloseWindow { window: None },
            ["focus" | "send" | "move", "--workspace", n] => {
                let (monitor, workspace) = if let Ok(number) = n.parse::<u8>() {
                    (None, number)
                } else if let Some(profile) = cfg.workspaces.iter().find(|p| p.name == *n) {
                    (profile.monitor, profile.workspace)
                } else {
                    let tag_rule = cfg
                        .tag_rules
                        .iter()
                        .find(|t| t.name.as_deref() == Some(*n))?;
                    (tag_rule.monitor, tag_rule.tag)
                };
                if !(1..=max).contains(&usize::from(workspace)) {
                    return None;
                }
                match args[0] {
                    "focus" => M::SwitchWorkspace { monitor, workspace },
                    "send" => M::SendToWorkspace { monitor, workspace },
                    _ => M::MoveAndFollow {
                        window: None,
                        monitor,
                        workspace,
                    },
                }
            }
            _ => match parse_compat_command(args)? {
                C::Direct(M::FocusWindow { .. }) => return None,
                C::Direct(
                    M::SendToWorkspace { workspace, .. }
                    | M::MoveAndFollow { workspace, .. }
                    | M::SwitchWorkspace { workspace, .. }
                    | M::ViewTag { tag: workspace, .. }
                    | M::ToggleViewTag { tag: workspace, .. }
                    | M::SetWindowTag { tag: workspace, .. }
                    | M::ToggleWindowTag { tag: workspace, .. },
                ) if usize::from(workspace) > max => return None,
                C::Direct(m) => m,
                C::ToggleTilingDirection => M::ToggleSplitAxis,
                C::SetLayout(m) => M::Layout(Some(m)),
                C::CycleLayout { reverse } => M::CycleLayout { reverse },
                C::MoveDirection(direction) => M::MoveDirection { direction },
                C::FocusDirection(direction) => M::FocusDirection { direction },
                C::Resize {
                    axis,
                    delta_percent,
                } => M::Resize {
                    axis,
                    delta_percent,
                },
                C::ResizePx { axis, delta_px } => M::ResizePx { axis, delta_px },
                C::ResizeStep { axis, grow } => M::ResizeStep { axis, grow },
                C::CycleSize { axis, reverse } => M::CycleSize { axis, reverse },
                C::ToggleFloating => M::ToggleFloating,
                C::TogglePin => M::TogglePin,
                C::ToggleScratchpad { name: None } => M::ToggleScratchpad { slot: None },
                C::ToggleScratchpad { name: Some(name) } => {
                    let slot = cfg
                        .scratchpads
                        .iter()
                        .position(|s| s.name.eq_ignore_ascii_case(&name))?
                        as u16;
                    M::ToggleScratchpad { slot: Some(slot) }
                }
                C::MoveToScratchpad => M::MoveToScratchpad,
                C::CycleScratchpad { reverse } => M::CycleScratchpad { reverse },
                C::ToggleSpecialWorkspace => M::ToggleSpecialWorkspace,
                C::MoveToSpecialWorkspace => M::MoveToSpecialWorkspace,
                C::ToggleFullscreen => M::ToggleFullscreen,
                C::ToggleMinimized => M::ToggleMinimized,
                C::TogglePause => M::TogglePause,
                C::ReloadConfig => return Some(InputAction::ReloadConfig),
                C::ReloadApp => return Some(InputAction::ReloadApp),
                C::Redraw => return Some(InputAction::Redraw),
                C::ToggleOverview => return Some(InputAction::ToggleOverview),
                C::JumpWindow => return Some(InputAction::JumpWindow),
                C::Switcher { reverse, scope } => {
                    return Some(InputAction::SwitcherStep { reverse, scope });
                }
                C::ToggleTaskbar => return Some(InputAction::ToggleTaskbar),
                _ => return None,
            },
        };
        Some(InputAction::Command(command))
    }
}

impl HotkeyRouter {
    /// Only recover default, unmodified Win+digit.
    /// A custom binding can launch a program or close a window.
    pub(crate) fn is_workspace_digit(&self, key: u16) -> bool {
        matches!(key, vk::KEY_0..=vk::KEY_9)
            && self.custom_mode.is_none()
            && !self.bindings.entries.contains_key(&(None, 1, key))
            && self
                .keys
                .iter()
                .enumerate()
                .all(|(key, &state)| state != KeyState::Passed || !vk::is_modifier(key as u16))
    }

    pub fn configure(&mut self, cfg: &MotionConfig) -> Result<(), String> {
        self.install_bindings(cfg, Bindings::compile(cfg)?);
        Ok(())
    }

    pub(crate) fn install_bindings(&mut self, cfg: &MotionConfig, bindings: Bindings) {
        self.bindings = bindings;
        self.pending_binding = None;
        self.set_resize_step_percent(cfg.input.resize_step_percent);
        self.set_grabs_windows(cfg.input.drag_with_win);
        self.set_bare_win_enabled(cfg.input.effective_bare_win_message().is_some());
        self.set_overview_jump_labels(cfg.input.overview_jump_labels);
        self.set_replace_alt_tab(cfg.switcher.replace_alt_tab);
        self.style = cfg.layout.style;
        self.change_mode(Mode::Custom(None));
        self.jump_mode = false;
        self.overview_jump_active = false;
        self.switcher_epoch = self.switcher_epoch.wrapping_add(1);
        self.switcher_hold = None;
        self.held_direction = None;
    }
    pub(super) fn change_mode(&mut self, mode: Mode) {
        self.mode_epoch = self.mode_epoch.wrapping_add(1);
        self.resize_mode = matches!(mode, Mode::Resize);
        self.custom_mode = match mode {
            Mode::Custom(id) => id,
            Mode::Resize => None,
        };
    }

    pub fn finish_mode(&mut self, change: ModeChange) {
        // A reload, Escape, or a newer mode switch supersedes queued keyboard sequences.
        let epoch_ok = change.epoch.is_none_or(|epoch| self.mode_epoch == epoch);
        let mode_valid = match change.mode {
            Mode::Custom(Some(id)) => id < self.bindings.names.len(),
            Mode::Custom(None) | Mode::Resize => true,
        };
        if epoch_ok && mode_valid {
            self.change_mode(change.mode);
        }
    }

    pub fn mode_epoch(&self) -> u64 {
        self.mode_epoch
    }

    pub fn mode_name(&self) -> Option<&str> {
        if self.resize_mode {
            Some("resize")
        } else {
            self.custom_mode.map(|i| self.bindings.names[i].as_str())
        }
    }

    /// The modifiers of a chord as one number.
    fn mods(&self, held: Modifiers) -> u8 {
        u8::from(self.win_down())
            | (u8::from(held.shift) << 1)
            | (u8::from(held.alt) << 2)
            | (u8::from(held.ctrl) << 3)
    }

    /// Whether a shortcut of the user takes this key, or gives it to the apps.
    pub(super) fn is_bound(&self, key: u16, held: Modifiers) -> Option<bool> {
        let binding = self.bindings.find(self.custom_mode, self.mods(held), key)?;
        let passes = matches!(binding.action, Action::Send(InputAction::PassThrough));
        Some(!passes)
    }

    /// Returns `Some(true)` if a configured binding matches this Win chord and is
    /// safe to recover without an OS snapshot (excludes PassThrough, CloseWindow,
    /// ExitManager, and custom multi-step/launch sequences).
    pub(super) fn configured_win_chord_is_safe(&self, key: u16, held: Modifiers) -> Option<bool> {
        let binding = self.bindings.find(self.custom_mode, self.mods(held), key)?;
        Some(match &binding.action {
            Action::Send(action) => !matches!(
                action,
                InputAction::PassThrough
                    | InputAction::ExitManager
                    | InputAction::Command(
                        ManagerCommand::CloseWindow { .. } | ManagerCommand::CloseAll,
                    )
            ),
            Action::Sequence(_) => false,
        })
    }

    /// Read-only lookup for a configured switcher binding (never mutates mode or sequences).
    pub(super) fn configured_switcher_step(
        &self,
        key: u16,
        held: Modifiers,
    ) -> Option<InputAction> {
        let binding = self.bindings.find(self.custom_mode, self.mods(held), key)?;
        match &binding.action {
            Action::Send(a @ InputAction::SwitcherStep { .. }) => Some(*a),
            Action::Sequence(steps) => steps.switcher_step_action(),
            _ => None,
        }
    }

    /// Read-only lookup for whether a configured binding toggles Jump Mode.
    pub(super) fn configured_jump_toggle(&self, key: u16, held: Modifiers) -> Option<bool> {
        let binding = self.bindings.find(self.custom_mode, self.mods(held), key)?;
        Some(match &binding.action {
            Action::Send(InputAction::JumpWindow) => true,
            Action::Sequence(steps) => steps.contains_jump_window(),
            _ => false,
        })
    }

    pub(super) fn configured(&mut self, key: u16, held: Modifiers) -> Option<InputAction> {
        let mods = self.mods(held);
        if self.custom_mode.is_some() && mods == 0 && key == vk::ESCAPE {
            self.change_mode(Mode::Custom(None));
            return Some(InputAction::Consume);
        }
        let Some(binding) = self.bindings.find(self.custom_mode, mods, key) else {
            return (self.custom_mode.is_some() && mods == 0).then_some(InputAction::Consume);
        };
        // An OS repeat re-checks a held direction after modifiers change.
        // Never dispatch a newly matching launch or mode change on that path.
        let first_press = matches!(
            self.keys[usize::from(key)],
            KeyState::Up | KeyState::PreviousGesture
        );
        match &binding.action {
            Action::Send(action) => {
                let action = *action;
                if first_press && let Some(mode) = binding.end_mode {
                    self.change_mode(mode);
                }
                Some(action)
            }
            Action::Sequence(steps) => {
                if first_press {
                    let end = binding.end_mode.map(|mode| ModeChange {
                        mode,
                        epoch: Some(self.mode_epoch),
                    });
                    self.pending_binding = Some(steps.clone().with_end_mode(end));
                }
                Some(InputAction::Consume)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ManagerCommand as M;
    fn key(router: &mut HotkeyRouter, vk: u16, is_key_down: bool) -> InputAction {
        router.on_key(KeyEvent { vk, is_key_down })
    }
    #[test]
    fn modes_and_reload_keep_release_ownership() {
        let prepared = crate::config::PreparedConfig::from_toml_str(
            r#"
            [bindings]
            "Win+Q" = "unbind"
            "Ctrl+Alt+T" = "mode tabs"
            [modes.tabs]
            "j" = "cycle-stack next"
            "s" = "send --workspace 3"
        "#,
        )
        .unwrap();
        let mut r = HotkeyRouter::default();
        r.install_bindings(&prepared.config, prepared.bindings);
        key(&mut r, vk::LWIN, true);
        assert_eq!(key(&mut r, vk::KEY_Q, true), InputAction::PassThrough);
        r.reset_modifiers();
        key(&mut r, vk::LCTRL, true);
        key(&mut r, vk::LALT, true);
        assert_eq!(key(&mut r, vk::KEY_T, true), InputAction::Consume);
        for k in [vk::LCTRL, vk::LALT, vk::KEY_T] {
            key(&mut r, k, false);
        }
        assert_eq!(r.mode_name(), Some("tabs"));
        assert_eq!(
            key(&mut r, vk::KEY_J, true),
            InputAction::Command(M::CycleStack { reverse: false })
        );
        assert_eq!(key(&mut r, vk::KEY_J, true), InputAction::Consume);
        r.configure(&MotionConfig::default()).unwrap();
        assert_eq!(r.mode_name(), None);
        assert_eq!(key(&mut r, vk::KEY_J, false), InputAction::Consume);
        assert_eq!(key(&mut r, vk::KEY_J, true), InputAction::PassThrough);
    }
    /// What a shortcut does, and whether the arrows resize after it.
    fn press(config: &str, keys: &str) -> (InputAction, bool) {
        let mut r = HotkeyRouter::default();
        let config = MotionConfig::from_toml_str(config).unwrap();
        r.configure(&config).unwrap();
        r.reset_modifiers();
        let (mods, code) = chord(keys, false).unwrap();
        let modifiers = [vk::LWIN, vk::LSHIFT, vk::LALT, vk::LCTRL];
        for (i, vk) in modifiers.into_iter().enumerate() {
            if mods & (1 << i) != 0 {
                key(&mut r, vk, true);
            }
        }
        (key(&mut r, code, true), r.in_resize_mode())
    }

    /// The Settings read the same list.
    #[test]
    fn the_settings_show_what_the_shortcuts_do() {
        let list = include_str!("../../desktop/ui/shortcuts.txt");
        let mut seen = std::collections::BTreeSet::new();
        for line in list.lines().filter(|line| !line.starts_with('#')) {
            let part: Vec<_> = line.split(" | ").collect();
            let [style, keys, command, _] = part[..] else {
                panic!("{line:?}");
            };
            for name in ["hyprland", "niri", "tags"] {
                if style != "both" && !style.split(',').any(|s| s == name) {
                    continue;
                }
                for step in [2, 5] {
                    let usual = format!(
                        "[input]\nresize_step_percent = {step}\n[layout]\nstyle = \"{name}\"\n"
                    );
                    let own = format!("{usual}[{name}.bindings]\n\"Ctrl+Alt+F12\" = \"{command}\"");
                    let does = press(&usual, keys);
                    assert_ne!(does, (InputAction::PassThrough, false), "{line}");
                    assert_eq!(does, press(&own, "Ctrl+Alt+F12"), "{line}");
                }
                assert!(
                    seen.insert((name, chord(keys, false))),
                    "{line} comes twice"
                );
            }
        }
        assert!(seen.len() > 60);
    }

    #[test]
    fn the_arrows_go_to_a_window_in_the_style_of_niri_only() {
        let direction = Direction::Left;
        let [goes, moves, swaps] = [
            M::FocusDirection { direction },
            M::MoveDirection { direction },
            M::SwapDirection { direction },
        ]
        .map(|command| (InputAction::Command(command), false));
        for (style, plain, shift) in [("niri", goes, moves), ("hyprland", moves, swaps)] {
            let config = format!("[layout]\nstyle = \"{style}\"");
            assert_eq!(press(&config, "Win+Left"), plain);
            assert_eq!(press(&config, "Win+Shift+Left"), shift);
            assert_eq!(press(&config, "Win+H"), goes);
        }
    }

    #[test]
    fn the_resize_chords_work_in_both_styles_and_niri_has_its_own_height_keys() {
        let step = |axis, grow| (InputAction::Command(M::ResizeStep { axis, grow }), false);
        for style in ["niri", "hyprland"] {
            let config = format!("[layout]\nstyle = \"{style}\"");
            assert_eq!(press(&config, "Alt+Plus"), step(ResizeAxis::Width, true));
            assert_eq!(press(&config, "Alt+Minus"), step(ResizeAxis::Width, false));
            assert_eq!(
                press(&config, "Alt+Shift+Plus"),
                step(ResizeAxis::Height, true)
            );
            assert_eq!(
                press(&config, "Alt+Shift+Minus"),
                step(ResizeAxis::Height, false)
            );
        }
        let niri = "[layout]\nstyle = \"niri\"";
        assert_eq!(
            press(niri, "Win+Shift+Plus"),
            step(ResizeAxis::Height, true)
        );
        assert_eq!(
            press(niri, "Win+Shift+Minus"),
            step(ResizeAxis::Height, false)
        );
        // Win + Alt + Up and Down still group vertically in the style of Niri.
        for (keys, direction) in [
            ("Win+Alt+Up", Direction::Up),
            ("Win+Alt+Down", Direction::Down),
        ] {
            assert_eq!(
                press(niri, keys),
                (InputAction::Command(M::Stack(direction)), false)
            );
        }
        let hyprland = "[layout]\nstyle = \"hyprland\"";
        assert_eq!(
            press(hyprland, "Win+Shift+Plus"),
            (InputAction::PassThrough, false)
        );
        assert_eq!(
            press(hyprland, "Win+Shift+Minus"),
            (InputAction::PassThrough, false)
        );
        // Win and Plus or Minus alone stay with Windows, which zooms with them.
        for keys in ["Win+Plus", "Win+Minus"] {
            assert_eq!(press(niri, keys), (InputAction::PassThrough, false));
        }
        // The steps follow input.resize_step_percent, including when rebound via Settings commands.
        let config = format!(
            "[input]\nresize_step_percent = 5\n{niri}\n[niri.bindings]\n\
             \"Ctrl+Alt+F11\" = \"resize --height step\"\n\
             \"Ctrl+Alt+F12\" = \"resize --height -step\"\n\
             \"Ctrl+Alt+F9\" = \"resize --width +step\"\n\
             \"Ctrl+Alt+F10\" = \"resize --width -step\"\n"
        );
        assert_eq!(
            press(&config, "Win+Shift+Plus"),
            step(ResizeAxis::Height, true)
        );
        assert_eq!(
            press(&config, "Alt+Shift+Minus"),
            step(ResizeAxis::Height, false)
        );
        assert_eq!(
            press(&config, "Ctrl+Alt+F11"),
            step(ResizeAxis::Height, true)
        );
        assert_eq!(
            press(&config, "Ctrl+Alt+F12"),
            step(ResizeAxis::Height, false)
        );
        assert_eq!(press(&config, "Ctrl+Alt+F9"), step(ResizeAxis::Width, true));
        assert_eq!(
            press(&config, "Ctrl+Alt+F10"),
            step(ResizeAxis::Width, false)
        );
        // An out-of-range resize_step_percent is rejected cleanly without overflow on -step.
        let overflow = "[input]\nresize_step_percent = -2147483648\n[bindings]\n\"Alt+Minus\" = \"resize --width -step\"\n";
        assert!(MotionConfig::from_toml_str(overflow).is_err());
    }

    #[test]
    fn each_style_can_have_shortcuts_of_its_own() {
        let own = r#"
            [bindings]
            "Win+Z" = "close"
            "Win+Y" = "close"
            [niri.bindings]
            "Win+Y" = "toggle-overview"
            "Win+L" = "unbind"
            [hyprland.bindings]
            "Win+Left" = "focus --direction left"
        "#;
        let close = (InputAction::Command(M::CloseWindow { window: None }), false);
        let focus = |direction| {
            let command = M::FocusDirection { direction };
            (InputAction::Command(command), false)
        };
        let of = |style| format!("{own}[layout]\nstyle = \"{style}\"");
        let [niri, hyprland] = ["niri", "hyprland"].map(of);
        assert_eq!(press(&niri, "Win+Z"), close);
        assert_eq!(press(&niri, "Win+Y"), (InputAction::ToggleOverview, false));
        assert_eq!(press(&niri, "Win+L"), (InputAction::PassThrough, false));
        assert_eq!(press(&hyprland, "Win+Y"), close);
        assert_eq!(press(&hyprland, "Win+L"), focus(Direction::Right));
        assert_eq!(press(&hyprland, "Win+Left"), focus(Direction::Left));
        // A mistake shows at once, and not only after a change of the style.
        for (style, line) in [
            ("niri", r#""Win+Y" = "nothing""#),
            ("hyprland", r#""Y" = "close""#),
        ] {
            let wrong = format!("[{style}.bindings]\n{line}");
            assert!(MotionConfig::from_toml_str(&wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn default_chords_target_focused_monitor() {
        for (vk, command) in [
            (
                vk::KEY_3,
                M::SendToWorkspace {
                    monitor: None,
                    workspace: 3,
                },
            ),
            (vk::LEFT, M::Stack(Direction::Left)),
            (vk::OEM_6, M::CycleStack { reverse: false }),
            (0x55, M::Unstack),
            (vk::KEY_W, M::Column(ColumnChange::NextWidth)),
            (vk::KEY_F, M::Column(ColumnChange::Fill)),
            (vk::KEY_C, M::Column(ColumnChange::Center)),
        ] {
            let mut r = HotkeyRouter::default();
            key(&mut r, vk::LWIN, true);
            key(&mut r, vk::LALT, true);
            assert_eq!(key(&mut r, vk, true), InputAction::Command(command));
            assert_eq!(key(&mut r, vk, false), InputAction::Consume);
        }
    }

    #[test]
    fn alt_shift_t_switches_focus_between_tiled_and_floating_windows() {
        let command = (InputAction::Command(M::ToggleFocusFloating), false);
        for config in [
            "[layout]".to_owned(),
            "[layout]\nstyle = \"hyprland\"".to_owned(),
            "[layout]\nstyle = \"niri\"".to_owned(),
        ] {
            assert_eq!(press(&config, "Alt+Shift+T"), command, "{config}");
        }
        let own = "[bindings]\n\"Ctrl+Alt+F12\" = \"focus --toggle-floating\"";
        assert_eq!(press(own, "Ctrl+Alt+F12"), command);
        // Alt+T still floats or tiles the focused window.
        assert_eq!(
            press("[layout]", "Alt+T"),
            (InputAction::Command(M::ToggleFloating), false)
        );
    }

    #[test]
    fn page_keys_and_the_wheel_can_do_what_the_user_wants() {
        let step = |forward, takes_window| {
            InputAction::Command(M::StepWorkspace {
                monitor: None,
                forward,
                takes_window,
            })
        };
        let mut r = HotkeyRouter::default();
        key(&mut r, vk::LWIN, true);
        for (vk, forward) in [(vk::PAGE_UP, false), (vk::PAGE_DOWN, true)] {
            assert_eq!(key(&mut r, vk, true), step(forward, false));
            assert_eq!(key(&mut r, vk, true), InputAction::Consume, "once");
            key(&mut r, vk, false);
        }
        key(&mut r, vk::LSHIFT, true);
        assert_eq!(key(&mut r, vk::PAGE_DOWN, true), step(true, true));
        key(&mut r, vk::PAGE_DOWN, false);
        key(&mut r, vk::LSHIFT, false);
        let text = r#"
            [bindings]
            "Win+PageDown" = "column --width 40%"
            "Win+WheelDown" = "move --next-workspace"
            "Win+WheelLeft" = "column --width previous"
        "#;
        let config = MotionConfig::from_toml_str(text).unwrap();
        r.configure(&config).unwrap();
        for (vk, action) in [
            (
                vk::PAGE_DOWN,
                InputAction::Command(M::Column(ColumnChange::Width(40))),
            ),
            (vk::WHEEL_DOWN, step(true, true)),
            (
                vk::WHEEL_LEFT,
                InputAction::Command(M::Column(ColumnChange::PreviousWidth)),
            ),
            (vk::WHEEL_UP, InputAction::PassThrough),
        ] {
            assert_eq!(key(&mut r, vk, true), action);
        }
    }

    #[test]
    fn reject_bad_bindings_before_reload() {
        for text in [
            r#""A"="close""#,
            r#""Alt+Tab"="close""#,
            r#""Win+Q"="mode missing""#,
            r#""Win+Q"="send --workspace 11""#,
            r#""Win+Q"="close"
        "win+q"="unbind""#,
            r#""Win+Q"="unknown""#,
            r#""Shift+WheelUp"="close""#,
            r#""MouseMiddle"="close""#,
            r#""Win+MouseBack"="close"
        "win+xbutton1"="unbind""#,
            r#""Win+Q"="column --width 5%""#,
        ] {
            assert!(MotionConfig::from_toml_str(&format!("[bindings]\n{text}")).is_err());
        }
    }

    #[test]
    fn unified_resize_bindings_emit_step_px_and_cycle_commands() {
        let cfg = r#"
            [bindings]
            "Win+Alt+Plus" = "resize --width step"
            "Win+Alt+Minus" = "resize --width -step"
            "Win+Alt+L" = "resize --width +120px"
            "Win+Alt+H" = "resize --width -120px"
            "Win+Alt+P" = "resize --width next"
            "Win+Alt+O" = "resize --height previous"
        "#;
        assert_eq!(
            press(cfg, "Win+Alt+Plus"),
            (
                InputAction::Command(M::ResizeStep {
                    axis: ResizeAxis::Width,
                    grow: true,
                }),
                false
            )
        );
        assert_eq!(
            press(cfg, "Win+Alt+Minus"),
            (
                InputAction::Command(M::ResizeStep {
                    axis: ResizeAxis::Width,
                    grow: false,
                }),
                false
            )
        );
        assert_eq!(
            press(cfg, "Win+Alt+L"),
            (
                InputAction::Command(M::ResizePx {
                    axis: ResizeAxis::Width,
                    delta_px: 120,
                }),
                false
            )
        );
        assert_eq!(
            press(cfg, "Win+Alt+H"),
            (
                InputAction::Command(M::ResizePx {
                    axis: ResizeAxis::Width,
                    delta_px: -120,
                }),
                false
            )
        );
        assert_eq!(
            press(cfg, "Win+Alt+P"),
            (
                InputAction::Command(M::CycleSize {
                    axis: ResizeAxis::Width,
                    reverse: false,
                }),
                false
            )
        );
        assert_eq!(
            press(cfg, "Win+Alt+O"),
            (
                InputAction::Command(M::CycleSize {
                    axis: ResizeAxis::Height,
                    reverse: true,
                }),
                false
            )
        );
    }

    #[test]
    fn toggle_monocle_hotkey_is_hyprland_only_while_cycle_layout_works_in_both_styles() {
        let hyprland = "[layout]\nstyle = \"hyprland\"";
        let niri = "[layout]\nstyle = \"niri\"";
        assert_eq!(
            press(hyprland, "Win+Alt+M"),
            (InputAction::Command(M::ToggleMonocle), false)
        );
        assert_eq!(press(niri, "Win+Alt+M"), (InputAction::PassThrough, false));
        for config in [hyprland, niri] {
            assert_eq!(
                press(config, "Win+]"),
                (
                    InputAction::Command(M::CycleLayout { reverse: false }),
                    false
                ),
                "{config}"
            );
            assert_eq!(
                press(config, "Win+["),
                (
                    InputAction::Command(M::CycleLayout { reverse: true }),
                    false
                ),
                "{config}"
            );
        }
    }

    #[test]
    fn wm_reload_app_binds_cleanly_and_rejects_trailing_commands() {
        let cfg = r#"
            [bindings]
            "Win+Alt+F12" = "wm-reload-app"
        "#;
        assert_eq!(press(cfg, "Win+Alt+F12"), (InputAction::ReloadApp, false));

        let chained_tail = r#"
            [bindings]
            "Win+Alt+F12" = "wm-reload-app ; redraw"
        "#;
        assert!(MotionConfig::from_toml_str(chained_tail).is_err());

        let chained_extra = r#"
            [bindings]
            "Win+Alt+F12" = "wm-reload-app ; launch wt"
        "#;
        assert!(MotionConfig::from_toml_str(chained_extra).is_err());
    }

    #[test]
    fn compile_action_preserves_standalone_and_chained_mode_changes() {
        let cfg = MotionConfig::default();
        let compiled = Bindings::compile(&cfg).unwrap();
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();

        let standalone = compiled
            .compile_action("mode resize", &cfg)
            .expect("standalone mode action compiles");
        let actions: Vec<_> = standalone.into_actions().collect();
        assert_eq!(actions.len(), 1);
        let InputAction::FinishMode(change) = actions[0] else {
            panic!("expected FinishMode, got {:?}", actions[0]);
        };
        router.finish_mode(change);
        assert_eq!(router.mode_name(), Some("resize"));

        let chained = compiled
            .compile_action("focus --direction left; mode default", &cfg)
            .expect("chained mode action compiles");
        let actions: Vec<_> = chained.into_actions().collect();
        assert_eq!(actions.len(), 2);
        assert_eq!(
            actions[0],
            InputAction::Command(M::FocusDirection {
                direction: Direction::Left
            })
        );
        let InputAction::FinishMode(back) = actions[1] else {
            panic!("expected trailing FinishMode, got {:?}", actions[1]);
        };
        router.finish_mode(back);
        assert_eq!(router.mode_name(), None);
    }

    #[test]
    fn gesture_mode_change_stamped_with_mode_epoch_respects_escape_and_other_mode_changes() {
        let cfg = MotionConfig::from_toml_str(
            r#"
            [modes.tools]
            "j" = "cycle-stack next"
            [modes.tabs]
            "j" = "cycle-stack previous"
        "#,
        )
        .unwrap();
        let compiled = Bindings::compile(&cfg).unwrap();
        let tools_idx = compiled
            .names
            .iter()
            .position(|name| name == "tools")
            .expect("tools mode index");
        let make_gesture = || {
            compiled
                .compile_action("launch wt.exe; mode tabs", &cfg)
                .expect("gesture launch + mode action compiles")
        };
        let finish_from = |input: KeyboardInput| -> ModeChange {
            let actions: Vec<_> = input.dispatch_for_test(|_, _| true).collect();
            assert_eq!(actions.len(), 1);
            let InputAction::FinishMode(change) = actions[0] else {
                panic!("expected trailing FinishMode, got {:?}", actions[0]);
            };
            change
        };

        // 1. Escape bumping mode_epoch prevents a delayed gesture from entering tabs.
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();
        router.change_mode(Mode::Custom(Some(tools_idx)));
        let mut gesture = make_gesture();
        assert!(gesture.needs_mode_epoch());
        let initial_epoch = router.mode_epoch();
        gesture.stamp_mode_epoch_if_none(initial_epoch);
        assert!(!gesture.needs_mode_epoch());
        // Re-stamping must preserve the first captured epoch.
        gesture.stamp_mode_epoch_if_none(initial_epoch.wrapping_add(99));
        assert_eq!(key(&mut router, vk::ESCAPE, true), InputAction::Consume);
        assert_eq!(router.mode_name(), None);
        router.finish_mode(finish_from(gesture));
        assert_eq!(router.mode_name(), None);

        // 2. Another mode change bumping mode_epoch also rejects the stale gesture.
        let mut gesture = make_gesture();
        gesture.stamp_mode_epoch_if_none(router.mode_epoch());
        router.change_mode(Mode::Resize);
        assert_eq!(router.mode_name(), Some("resize"));
        router.finish_mode(finish_from(gesture));
        assert_eq!(router.mode_name(), Some("resize"));

        // 3. When mode_epoch is unchanged, the stamped gesture enters tabs.
        let mut gesture = make_gesture();
        gesture.stamp_mode_epoch_if_none(router.mode_epoch());
        router.finish_mode(finish_from(gesture));
        assert_eq!(router.mode_name(), Some("tabs"));
    }
}

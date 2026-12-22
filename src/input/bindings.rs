use super::sequence::{Step, launch_step, tokenize};
use super::*;
use crate::compat_ws::{CompatCommand as C, parse_compat_command};
use crate::config::MotionConfig;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
enum Action {
    Send(InputAction),
    Sequence(KeyboardInput),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeChange {
    epoch: u64,
    mode: Mode,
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

#[derive(Clone, Debug, Default)]
pub(crate) struct Bindings {
    names: Vec<String>,
    entries: BTreeMap<(Option<usize>, u8, u16), Binding>,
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
        "enter" => vk::RETURN,
        "space" => 32,
        "tab" => vk::TAB,
        "backspace" => 8,
        "[" => vk::OEM_4,
        "]" => vk::OEM_6,
        "minus" => vk::OEM_MINUS,
        "plus" => vk::OEM_PLUS,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
            k.as_bytes()[0].to_ascii_uppercase() as u16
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
        for (mode, table) in std::iter::once((None, &cfg.bindings))
            .chain(cfg.modes.values().enumerate().map(|(i, v)| (Some(i), v)))
        {
            for (key, command) in table {
                let (mods, code) = chord(key, mode.is_some())
                    .ok_or_else(|| format!("invalid or reserved binding {key:?}"))?;
                let action = result
                    .parse(command, cfg)
                    .ok_or_else(|| format!("invalid command for binding {key:?}"))?;
                if result.entries.insert((mode, mods, code), action).is_some() {
                    return Err(format!("duplicate binding {key:?}"));
                }
            }
        }
        Ok(result)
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
                } else {
                    let profile = cfg.workspaces.iter().find(|p| p.name == *n)?;
                    (profile.monitor, profile.workspace)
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
                    | M::SwitchWorkspace { workspace, .. },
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
                C::ToggleFloating => M::ToggleFloating,
                C::ToggleFullscreen => M::ToggleFullscreen,
                C::ToggleMinimized => M::ToggleMinimized,
                C::TogglePause => M::TogglePause,
                C::ReloadConfig => return Some(InputAction::ReloadConfig),
                C::Redraw => return Some(InputAction::Redraw),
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
        self.change_mode(Mode::Custom(None));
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
        // A reload, Escape, or a newer mode switch supersedes queued input.
        if self.mode_epoch == change.epoch {
            self.change_mode(change.mode);
        }
    }

    pub fn mode_name(&self) -> Option<&str> {
        if self.resize_mode {
            Some("resize")
        } else {
            self.custom_mode.map(|i| self.bindings.names[i].as_str())
        }
    }
    pub(super) fn configured(
        &mut self,
        key: u16,
        shift: bool,
        alt: bool,
        ctrl: bool,
    ) -> Option<InputAction> {
        let mods = u8::from(self.win_down())
            | (u8::from(shift) << 1)
            | (u8::from(alt) << 2)
            | (u8::from(ctrl) << 3);
        if self.custom_mode.is_some() && mods == 0 && key == vk::ESCAPE {
            self.change_mode(Mode::Custom(None));
            return Some(InputAction::Consume);
        }
        let binding = self
            .bindings
            .entries
            .get(&(self.custom_mode, mods, key))
            .or_else(|| self.bindings.entries.get(&(None, mods, key)));
        let Some(binding) = binding else {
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
                        epoch: self.mode_epoch,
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
        ] {
            let mut r = HotkeyRouter::default();
            key(&mut r, vk::LWIN, true);
            key(&mut r, vk::LALT, true);
            assert_eq!(key(&mut r, vk, true), InputAction::Command(command));
            assert_eq!(key(&mut r, vk, false), InputAction::Consume);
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
        ] {
            assert!(MotionConfig::from_toml_str(&format!("[bindings]\n{text}")).is_err());
        }
    }
}

use super::InputAction;
use std::process::Command;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Dispatch(InputAction),
    Launch { program: String, args: Vec<String> },
}

#[derive(Clone, Debug)]
enum Batch {
    Single(InputAction),
    Sequence(Arc<[Step]>),
}

/// Only trusted, local hotkeys can produce a batch containing a launch.
#[derive(Clone, Debug)]
pub struct KeyboardInput(Batch, Option<super::ModeChange>, Option<u64>);

impl KeyboardInput {
    pub(crate) fn single(action: InputAction) -> Self {
        Self(Batch::Single(action), None, None)
    }

    pub(super) fn sequence(steps: Vec<Step>) -> Self {
        Self(Batch::Sequence(steps.into()), None, None)
    }

    pub(super) fn with_end_mode(mut self, mode: Option<super::ModeChange>) -> Self {
        self.1 = mode;
        self
    }

    pub(crate) fn with_switcher_epoch(mut self, epoch: Option<u64>) -> Self {
        self.2 = epoch;
        self
    }

    pub fn switcher_epoch(&self) -> Option<u64> {
        self.2
    }

    pub fn needs_mode_epoch(&self) -> bool {
        self.1.is_some_and(|mode| mode.epoch().is_none())
            || match &self.0 {
                Batch::Single(InputAction::FinishMode(mode)) => mode.epoch().is_none(),
                Batch::Sequence(steps) => steps.iter().any(|step| {
                    matches!(
                        step,
                        Step::Dispatch(InputAction::FinishMode(mode)) if mode.epoch().is_none()
                    )
                }),
                _ => false,
            }
    }

    pub fn stamp_mode_epoch_if_none(&mut self, epoch: u64) {
        if let Some(mode) = self.1.as_mut() {
            mode.with_epoch_if_none(epoch);
        }
        match &mut self.0 {
            Batch::Single(InputAction::FinishMode(mode)) => mode.with_epoch_if_none(epoch),
            Batch::Sequence(steps)
                if steps.iter().any(|step| {
                    matches!(
                        step,
                        Step::Dispatch(InputAction::FinishMode(mode)) if mode.epoch().is_none()
                    )
                }) =>
            {
                let mut cloned = steps.to_vec();
                for step in &mut cloned {
                    if let Step::Dispatch(InputAction::FinishMode(mode)) = step {
                        mode.with_epoch_if_none(epoch);
                    }
                }
                self.0 = Batch::Sequence(cloned.into());
            }
            _ => {}
        }
    }

    pub fn has_switcher_step(&self) -> bool {
        self.switcher_step_action().is_some()
    }

    pub(super) fn switcher_step_action(&self) -> Option<InputAction> {
        match &self.0 {
            Batch::Single(a @ InputAction::SwitcherStep { .. }) => Some(*a),
            Batch::Sequence(steps) => steps.iter().find_map(|step| match step {
                Step::Dispatch(a @ InputAction::SwitcherStep { .. }) => Some(*a),
                _ => None,
            }),
            _ => None,
        }
    }

    pub(super) fn contains_switcher_lifecycle(&self) -> bool {
        let is_lifecycle = |a: &InputAction| {
            matches!(
                a,
                InputAction::SwitcherStep { .. }
                    | InputAction::SwitcherCommit
                    | InputAction::SwitcherCancel
            )
        };
        match &self.0 {
            Batch::Single(a) => is_lifecycle(a),
            Batch::Sequence(steps) => steps
                .iter()
                .any(|step| matches!(step, Step::Dispatch(a) if is_lifecycle(a))),
        }
    }

    pub(super) fn contains_jump_window(&self) -> bool {
        match &self.0 {
            Batch::Single(InputAction::JumpWindow) => true,
            Batch::Sequence(steps) => steps
                .iter()
                .any(|step| matches!(step, Step::Dispatch(InputAction::JumpWindow))),
            _ => false,
        }
    }

    /// Peeking must never run a launch or look through a sequence boundary.
    pub(crate) fn single_command(&self) -> Option<super::ManagerCommand> {
        match self.0 {
            Batch::Single(InputAction::Command(cmd) | InputAction::Repeat(cmd)) => Some(cmd),
            _ => None,
        }
    }

    /// Iterate on the receiver thread. An earlier workspace change finishes
    /// dispatch before the next call starts the process. Never wait for exit.
    pub fn into_actions(self) -> impl Iterator<Item = InputAction> {
        self.dispatch(|program, args| {
            if let Err(err) = Command::new(program).args(args).spawn() {
                eprintln!("MotionWM could not launch {program:?}: {err}");
                return false;
            }
            true
        })
    }

    #[cfg(test)]
    pub(super) fn dispatch_for_test(
        self,
        launch: impl FnMut(&str, &[String]) -> bool,
    ) -> impl Iterator<Item = InputAction> {
        self.dispatch(launch)
    }

    fn dispatch(
        self,
        mut launch: impl FnMut(&str, &[String]) -> bool,
    ) -> impl Iterator<Item = InputAction> {
        let mut index = 0;
        let mut end = self.1;
        std::iter::from_fn(move || {
            loop {
                let i = index;
                index += 1;
                match &self.0 {
                    Batch::Single(action) => return (i == 0).then_some(*action),
                    Batch::Sequence(steps) => match steps.get(i) {
                        Some(Step::Dispatch(action)) => return Some(*action),
                        Some(Step::Launch { program, args }) => {
                            if !launch(program, args) {
                                end = None;
                                index = steps.len();
                                return None;
                            }
                        }
                        None => return end.take().map(InputAction::FinishMode),
                    },
                }
            }
        })
    }
}

// Double quotes group arguments and protect semicolons. Backslashes in
// Windows paths are literal. Two quotes inside a quoted value insert one.
pub(super) fn tokenize(text: &str) -> Option<Vec<Vec<String>>> {
    const MAX_STEPS: usize = 16;
    let mut commands = Vec::new();
    let mut args = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut has_word = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\0' => return None,
            '"' => {
                if quoted && chars.next_if_eq(&'"').is_some() {
                    word.push('"');
                } else {
                    quoted = !quoted;
                }
                has_word = true;
            }
            c if !quoted && (c == ';' || c.is_whitespace()) => {
                if has_word {
                    args.push(std::mem::take(&mut word));
                    has_word = false;
                }
                if c == ';' {
                    if args.is_empty() || commands.len() >= MAX_STEPS - 1 {
                        return None;
                    }
                    commands.push(std::mem::take(&mut args));
                }
            }
            _ => {
                word.push(c);
                has_word = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if has_word {
        args.push(word);
    }
    if args.is_empty() {
        return None;
    }
    commands.push(args);
    Some(commands)
}

pub(crate) fn parse_launch_command(text: &str) -> Option<(String, Vec<String>)> {
    let mut commands = tokenize(text)?;
    if commands.len() != 1 {
        return None;
    }
    let words = commands.pop()?;
    let program = words.first()?;
    let Step::Launch { program, args } = launch_step(program, &words[1..])? else {
        return None;
    };
    Some((program, args))
}

pub(super) fn launch_step(program: &str, args: &[String]) -> Option<Step> {
    // Windows can silently route .bat and .cmd files through cmd.exe.
    // Accept only native executable names, with an optional .exe suffix.
    let name = program.rsplit(['/', '\\']).next()?;
    if name.is_empty()
        || name.trim() != name
        || name.contains(['"', ':'])
        || name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| stem.is_empty() || !ext.eq_ignore_ascii_case("exe"))
    {
        return None;
    }
    Some(Step::Launch {
        program: program.to_owned(),
        args: args.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::{HotkeyRouter, KeyEvent, StartMask, vk};
    use super::*;
    use crate::commands::ManagerCommand as M;
    use crate::compat_ws::parse_compat_command;
    use crate::config::MotionConfig;
    use std::cell::Cell;

    fn down(vk: u16) -> KeyEvent {
        KeyEvent {
            vk,
            is_key_down: true,
        }
    }

    #[test]
    fn queued_launch_uses_original_program_and_preserves_command_order() {
        let cfg = MotionConfig::from_toml_str(r#"
            [[workspaces]]
            name = "term"
            monitor = 1
            workspace = 3
            [bindings]
            "Win+T" = 'focus --workspace term ; launch "C:\Tools with spaces\wt.exe" --title "test ; ""ok""" "" & ; save-layout'
        "#).unwrap();
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();
        router.route_input(down(vk::LWIN));
        let (decision, input) = router.route_input(down(vk::KEY_T));
        assert_eq!(decision.mask, StartMask::Chord);
        assert!(decision.consume(true));
        assert!(router.route_input(down(vk::KEY_T)).1.is_none());
        router.configure(&MotionConfig::default()).unwrap();
        let up = KeyEvent {
            vk: vk::KEY_T,
            is_key_down: false,
        };
        assert!(router.route_input(up).0.consume(false));
        let mut failed = input.clone().unwrap().dispatch(|_, _| false);
        assert!(matches!(
            failed.next(),
            Some(InputAction::Command(M::SwitchWorkspace { .. }))
        ));
        assert_eq!(failed.next(), None);
        let launched = Cell::new(false);
        let mut actions = input.unwrap().dispatch(|program, args| {
            assert!(!launched.replace(true));
            assert_eq!(program, r"C:\Tools with spaces\wt.exe");
            assert_eq!(args, ["--title", "test ; \"ok\"", "", "&"]);
            true
        });
        assert_eq!(
            actions.next(),
            Some(InputAction::Command(M::SwitchWorkspace {
                monitor: Some(1),
                workspace: 3
            }))
        );
        assert!(!launched.get());
        assert_eq!(actions.next(), Some(InputAction::Command(M::SaveLayout)));
        assert!(launched.get());
        assert_eq!(actions.next(), None);
    }

    #[test]
    fn aborted_switcher_sequence_reports_expected_step_without_emitting_it() {
        let cfg = MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Ctrl+X" = "launch nonexistent.exe ; switcher --next"
        "#,
        )
        .unwrap();
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();
        router.route_input(down(vk::LCTRL));
        let (_, input) = router.route_input(down(vk::KEY_X));
        let input = input.expect("sequence must queue");
        assert!(input.has_switcher_step());
        let epoch = input.switcher_epoch().expect("epoch must be stamped");
        assert!(router.switcher_hold().is_some());
        // Failed launch stops sequence before SwitcherStep; caller clears matching epoch capture.
        let emitted: Vec<_> = input.dispatch(|_, _| false).collect();
        assert!(emitted.is_empty());
        assert!(router.clear_switcher_active_if(Some(epoch)));
        assert_eq!(router.switcher_hold(), None);
    }

    #[test]
    fn mode_binding_dispatches_chain_once_and_exits() {
        let cfg = MotionConfig::from_toml_str(
            r#"
            [[workspaces]]
            name = "work"
            workspace = 2
            [bindings]
            "Alt+T" = "mode tools"
            [modes.tools]
            t = "send --workspace work;move-workspace --monitor 0;load-layout;mode default"
        "#,
        )
        .unwrap();
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();
        for vk in [vk::LALT, vk::KEY_T] {
            assert!(router.route_input(down(vk)).1.is_none());
        }
        assert_eq!(router.mode_name(), Some("tools"));
        for vk in [vk::KEY_T, vk::LALT] {
            router.route_input(KeyEvent {
                vk,
                is_key_down: false,
            });
        }
        let (_, input) = router.route_input(down(vk::KEY_T));
        assert!(router.route_input(down(vk::KEY_T)).1.is_none());
        assert_eq!(router.mode_name(), Some("tools"));
        let mut actions = input.unwrap().into_actions().collect::<Vec<_>>();
        let Some(InputAction::FinishMode(change)) = actions.pop() else {
            panic!("missing terminal mode")
        };
        assert_eq!(
            actions,
            [
                InputAction::Command(M::SendToWorkspace {
                    monitor: None,
                    workspace: 2
                }),
                InputAction::Command(M::MoveWorkspace { monitor: 0 }),
                InputAction::Command(M::LoadLayout),
            ]
        );
        let mut reloaded = router.clone();
        reloaded.configure(&cfg).unwrap();
        reloaded.change_mode(super::super::bindings::Mode::Custom(Some(0)));
        reloaded.finish_mode(change);
        assert_eq!(reloaded.mode_name(), Some("tools"));
        router.finish_mode(change);
        assert_eq!(router.mode_name(), None);
    }

    #[test]
    fn repeat_cannot_activate_newly_matching_launch() {
        let cfg = MotionConfig::from_toml_str(
            r#"
            [bindings]
            "Win+Shift+H" = "launch wt"
        "#,
        )
        .unwrap();
        let mut router = HotkeyRouter::default();
        router.configure(&cfg).unwrap();
        let start = std::time::Instant::now();
        router.route_at(down(vk::LWIN), start);
        router.route_at(down(vk::KEY_H), start);
        router.route_at(down(vk::LSHIFT), start);
        let decision = router.route_at(
            down(vk::KEY_H),
            start + std::time::Duration::from_millis(200),
        );
        assert_eq!(decision.action, InputAction::Consume);
        assert!(router.pending_binding.is_none());
    }

    #[test]
    fn invalid_sequences_are_rejected_before_reload() {
        assert!(parse_compat_command(&["launch", "wt.exe"]).is_none());
        let mut cfg = MotionConfig::default();
        for command in [
            "launch",
            "launch \"\"",
            "launch run.BaT",
            "launch run.cmd",
            "launch run.cmd.",
            "launch \"unterminated",
            "launch wt ;",
            "launch wt\0",
            ";launch wt",
            "unbind ; launch wt",
            "mode default ; launch wt",
            "launch wt ; wm-exit",
            "wm-reload-config ; launch wt",
            "launch wt ; unbind",
            "focus --window win-5",
            "focus --workspace unavailable ; launch wt",
        ] {
            cfg.bindings.insert("Win+T".into(), command.into());
            assert!(cfg.validate().is_err(), "{command:?}");
        }
        cfg.bindings
            .insert("Win+T".into(), ["launch wt"; 16].join(";"));
        cfg.validate().unwrap();
        cfg.bindings
            .insert("Win+T".into(), ["launch wt"; 17].join(";"));
        assert!(cfg.validate().is_err());
    }
}

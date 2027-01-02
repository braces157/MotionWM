use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::{AnimationStyle, BackdropStyle, ColumnPercent, SizeAmount};
use crate::lab::LAB_WINDOW_CLASS;
use crate::model::tags::{TagMask, tag_mask_list};

#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct WindowIdentity {
    pub process_name: String,
    pub class_name: String,
    pub title: String,
    pub is_tool_window: bool,
    pub is_popup: bool,
    pub is_resizable: bool,
    pub process_inaccessible: bool,
    /// It runs as administrator and MotionWM does not, so Windows refuses every change.
    pub out_of_reach: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WindowRuleAction {
    Ignore,
    Float {
        #[serde(default = "default_true")]
        centered: bool,
        #[serde(default = "default_true")]
        topmost: bool,
        #[serde(default)]
        pinned: bool,
    },
    Tile,
    Route {
        workspace: u8,
        #[serde(default)]
        monitor: Option<usize>,
    },
    /// Assign a window to one or more tags in `style = "tags"` (falls back to `tags.first_tag()` in other styles).
    RouteTags {
        #[serde(with = "tag_mask_list")]
        tags: TagMask,
        #[serde(default)]
        monitor: Option<usize>,
    },
}

const fn default_true() -> bool {
    true
}

// Compile once, when the file is read. Title-change callbacks only match.
#[derive(Clone, Debug)]
pub struct Pattern(regex::Regex);
impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}
impl Eq for Pattern {}
impl Serialize for Pattern {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.as_str())
    }
}
impl<'de> Deserialize<'de> for Pattern {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        if text.trim().is_empty() {
            return Err(serde::de::Error::custom("empty rule regex"));
        }
        regex::RegexBuilder::new(&text)
            .case_insensitive(true)
            .size_limit(2 * 1024 * 1024)
            .build()
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct Patterns {
    pub process_regex: Option<Pattern>,
    pub class_regex: Option<Pattern>,
    pub title_regex: Option<Pattern>,
    pub exclude_process_regex: Option<Pattern>,
    pub exclude_class_regex: Option<Pattern>,
    pub exclude_title_regex: Option<Pattern>,
}
impl Patterns {
    fn matches(&self, id: &WindowIdentity) -> bool {
        [
            (
                &self.process_regex,
                &self.exclude_process_regex,
                &id.process_name,
            ),
            (&self.class_regex, &self.exclude_class_regex, &id.class_name),
            (&self.title_regex, &self.exclude_title_regex, &id.title),
        ]
        .iter()
        .all(|(include, exclude, value)| {
            include.as_ref().is_none_or(|p| p.0.is_match(value))
                && exclude.as_ref().is_none_or(|p| !p.0.is_match(value))
        })
    }
}

/// Optional per-window motion, appearance, geometry, and behavior overrides attached to `[[rules]]`.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RuleEffects {
    #[serde(default)]
    pub animation_style: Option<AnimationStyle>,
    #[serde(default)]
    pub no_anim: bool,
    #[serde(default)]
    pub no_shadow: bool,
    #[serde(default)]
    pub no_border: bool,
    #[serde(default)]
    pub backdrop: Option<BackdropStyle>,
    /// Per-window opacity percentage (`10..=100`), overriding global focused/unfocused opacity.
    #[serde(default)]
    pub opacity: Option<u8>,
    /// Per-window title-bar hiding override (`Some(true)` hides, `Some(false)` keeps visible).
    #[serde(default)]
    pub hide_title_bars: Option<bool>,
    /// Initial floating window width (`%` of usable display or logical `px`).
    #[serde(default)]
    pub width: Option<SizeAmount>,
    /// Initial floating window height (`%` of usable display or logical `px`).
    #[serde(default)]
    pub height: Option<SizeAmount>,
    /// Initial column width proportion when tiled in a scrolling / Niri strip (`10..=100`%).
    #[serde(default)]
    pub scroller_proportion: Option<ColumnPercent>,
    /// Start this window in MotionWM fullscreen on open.
    #[serde(default)]
    pub start_fullscreen: bool,
    /// Start this window in borderless-in-tile fake fullscreen on open.
    #[serde(default)]
    pub start_fake_fullscreen: bool,
    /// Route to another workspace/tag silently without switching view or stealing focus.
    #[serde(default)]
    pub silent: bool,
    /// Mark this window as a terminal eligible for swallowing child GUI windows.
    #[serde(default)]
    pub is_terminal: bool,
    /// Prevent this window from swallowing its parent terminal.
    #[serde(default)]
    pub no_swallow: bool,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct WindowRule {
    #[serde(flatten)]
    pub patterns: Patterns,
    pub name: String,
    #[serde(default)]
    pub process_equals: Option<String>,
    #[serde(default)]
    pub process_prefix: Option<String>,
    #[serde(default)]
    pub process_contains: Option<String>,
    #[serde(default)]
    pub class_equals: Option<String>,
    #[serde(default)]
    pub class_prefix: Option<String>,
    #[serde(default)]
    pub title_equals: Option<String>,
    #[serde(default)]
    pub title_contains: Option<String>,
    #[serde(flatten, default)]
    pub effects: RuleEffects,
    #[serde(flatten)]
    pub action: WindowRuleAction,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum RuleError {
    EmptyName,
    NoMatchers(String),
    EmptyMatcherValue(String),
}

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(f, "window rule name must not be empty"),
            Self::NoMatchers(name) => {
                write!(f, "window rule '{name}' must specify at least one matcher")
            }
            Self::EmptyMatcherValue(name) => {
                write!(f, "window rule '{name}' contains an empty matcher string")
            }
        }
    }
}

impl std::error::Error for RuleError {}

fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

pub(crate) struct MatcherFields<'a> {
    pub name: &'a str,
    pub process_equals: Option<&'a str>,
    pub process_prefix: Option<&'a str>,
    pub process_contains: Option<&'a str>,
    pub class_equals: Option<&'a str>,
    pub class_prefix: Option<&'a str>,
    pub title_equals: Option<&'a str>,
    pub title_contains: Option<&'a str>,
    pub patterns: &'a Patterns,
}

pub(crate) fn validate_matcher_fields(m: &MatcherFields<'_>) -> Result<(), RuleError> {
    if m.name.trim().is_empty() {
        return Err(RuleError::EmptyName);
    }
    let matchers = [
        m.process_equals,
        m.process_prefix,
        m.process_contains,
        m.class_equals,
        m.class_prefix,
        m.title_equals,
        m.title_contains,
    ];
    if matchers.iter().all(Option::is_none)
        && m.patterns.process_regex.is_none()
        && m.patterns.class_regex.is_none()
        && m.patterns.title_regex.is_none()
    {
        return Err(RuleError::NoMatchers(m.name.to_owned()));
    }
    if matchers.iter().flatten().any(|v| v.trim().is_empty()) {
        return Err(RuleError::EmptyMatcherValue(m.name.to_owned()));
    }
    let process_matchers = [m.process_equals, m.process_prefix, m.process_contains];
    if process_matchers
        .iter()
        .flatten()
        .any(|v| strip_exe_suffix(v.trim()).trim().is_empty())
    {
        return Err(RuleError::EmptyMatcherValue(m.name.to_owned()));
    }
    Ok(())
}

pub(crate) fn matches_matcher_fields(m: &MatcherFields<'_>, id: &WindowIdentity) -> bool {
    let proc_stem = id.process_name.as_str();
    if let Some(proc_eq) = m.process_equals
        && !proc_stem.eq_ignore_ascii_case(strip_exe_suffix(proc_eq))
    {
        return false;
    }
    if let Some(proc_prefix) = m.process_prefix
        && !proc_stem
            .to_ascii_lowercase()
            .starts_with(&strip_exe_suffix(proc_prefix).to_ascii_lowercase())
    {
        return false;
    }
    if let Some(proc_needle) = m.process_contains
        && !proc_stem
            .to_ascii_lowercase()
            .contains(&strip_exe_suffix(proc_needle).to_ascii_lowercase())
    {
        return false;
    }
    if let Some(class_eq) = m.class_equals
        && !id.class_name.eq_ignore_ascii_case(class_eq)
    {
        return false;
    }
    if let Some(prefix) = m.class_prefix
        && !id
            .class_name
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
    {
        return false;
    }
    if let Some(title_eq) = m.title_equals
        && !id.title.eq_ignore_ascii_case(title_eq)
    {
        return false;
    }
    if let Some(needle) = m.title_contains
        && !id
            .title
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
    {
        return false;
    }
    m.patterns.matches(id)
}

impl WindowRule {
    fn matcher_fields(&self) -> MatcherFields<'_> {
        MatcherFields {
            name: &self.name,
            process_equals: self.process_equals.as_deref(),
            process_prefix: self.process_prefix.as_deref(),
            process_contains: self.process_contains.as_deref(),
            class_equals: self.class_equals.as_deref(),
            class_prefix: self.class_prefix.as_deref(),
            title_equals: self.title_equals.as_deref(),
            title_contains: self.title_contains.as_deref(),
            patterns: &self.patterns,
        }
    }

    fn ignore_process(name: &str, process: &str) -> Self {
        Self {
            name: name.to_owned(),
            process_equals: Some(process.to_owned()),
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Patterns::default(),
            effects: RuleEffects::default(),
            action: WindowRuleAction::Ignore,
        }
    }

    fn ignore_class(name: &str, class: &str) -> Self {
        Self {
            name: name.to_owned(),
            process_equals: None,
            process_prefix: None,
            process_contains: None,
            class_equals: Some(class.to_owned()),
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Patterns::default(),
            effects: RuleEffects::default(),
            action: WindowRuleAction::Ignore,
        }
    }

    pub fn validate(&self) -> Result<(), RuleError> {
        validate_matcher_fields(&self.matcher_fields())
    }

    pub fn matches(&self, id: &WindowIdentity) -> bool {
        matches_matcher_fields(&self.matcher_fields(), id)
    }
}

#[derive(Clone, Debug)]
pub struct RuleEngine {
    rules: Vec<WindowRule>,
}

#[derive(Clone, Copy, Debug)]
pub struct RuleDecision<'a> {
    pub action: WindowRuleAction,
    pub reason: &'a str,
    matched_rule: bool,
}

impl RuleDecision<'_> {
    fn fallback(action: WindowRuleAction, reason: &'static str) -> Self {
        Self {
            action,
            reason,
            matched_rule: false,
        }
    }

    /// Fixed-size windows keep their original placement unless a float rule won.
    pub fn float_options(self) -> Option<(bool, bool, bool)> {
        match self.action {
            WindowRuleAction::Float {
                centered,
                topmost,
                pinned,
            } if self.matched_rule => Some((centered, topmost, pinned)),
            _ => None,
        }
    }
}

impl Default for RuleEngine {
    fn default() -> Self {
        Self::with_builtin_defaults(Vec::new()).expect("builtin rules are valid")
    }
}

impl RuleEngine {
    pub fn with_builtin_defaults(user_rules: Vec<WindowRule>) -> Result<Self, RuleError> {
        for r in &user_rules {
            r.validate()?;
        }

        let mut rules = vec![
            // Always exclude MotionWM's own disposable visual lab surfaces.
            WindowRule::ignore_class("builtin-motionwm-lab", LAB_WINDOW_CLASS),
            // Keep Caelestia shell, Wincast launcher, and core Windows shell surfaces outside tiling.
            WindowRule::ignore_process("builtin-caelestia-shell", "caelestia-shell"),
            WindowRule::ignore_process("builtin-wincast", "Wincast"),
            WindowRule::ignore_process("builtin-reticle", "Reticle"),
            WindowRule::ignore_process("builtin-lock-screen", "LockApp"),
            WindowRule::ignore_process("builtin-start-menu", "StartMenuExperienceHost"),
            WindowRule::ignore_process("builtin-search", "SearchHost"),
            WindowRule::ignore_process("builtin-shell", "ShellExperienceHost"),
            WindowRule::ignore_process("builtin-shell-host", "ShellHost"),
            WindowRule::ignore_process("builtin-yasb", "yasb"),
            WindowRule::ignore_process("builtin-zebar", "zebar"),
            WindowRule::ignore_class("builtin-shell-tray", "Shell_TrayWnd"),
            WindowRule::ignore_class("builtin-shell-secondary-tray", "Shell_SecondaryTrayWnd"),
            WindowRule::ignore_class("builtin-progman", "Progman"),
            // Riot / League of Legends game and client surfaces.
            WindowRule::ignore_class("builtin-riot-window", "RiotWindowClass"),
            WindowRule::ignore_process("builtin-league-of-legends", "League of Legends"),
            WindowRule::ignore_process("builtin-league-client-ux", "LeagueClientUx"),
            WindowRule::ignore_process("builtin-league-client", "LeagueClient"),
            WindowRule::ignore_process("builtin-riot-client-ux", "RiotClientUx"),
        ];

        // User rules take precedence after built-in shell safety exclusions.
        rules.extend(user_rules);
        Ok(Self { rules })
    }

    pub fn rules(&self) -> &[WindowRule] {
        &self.rules
    }

    pub fn evaluate(&self, id: &WindowIdentity) -> WindowRuleAction {
        self.decide(id).action
    }

    pub fn explain(&self, id: &WindowIdentity) -> (WindowRuleAction, &str) {
        let decision = self.decide(id);
        (decision.action, decision.reason)
    }

    /// Resolves per-window motion/shadow/backdrop overrides across matching rules.
    /// Excludes windows whose effective `decide()` action is `Ignore` (including `out_of_reach`
    /// and system overlays) while preserving effects when a higher-priority non-`Ignore` rule
    /// wins over a later broader `Ignore` rule.
    pub fn effects(&self, id: &WindowIdentity) -> RuleEffects {
        if matches!(self.decide(id).action, WindowRuleAction::Ignore) {
            return RuleEffects::default();
        }
        let mut out = RuleEffects::default();
        for rule in &self.rules {
            if !rule.matches(id) || matches!(rule.action, WindowRuleAction::Ignore) {
                continue;
            }
            if out.animation_style.is_none() {
                out.animation_style = rule.effects.animation_style;
            }
            if out.backdrop.is_none() {
                out.backdrop = rule.effects.backdrop;
            }
            if out.opacity.is_none() {
                out.opacity = rule.effects.opacity;
            }
            if out.hide_title_bars.is_none() {
                out.hide_title_bars = rule.effects.hide_title_bars;
            }
            if out.width.is_none() {
                out.width = rule.effects.width;
            }
            if out.height.is_none() {
                out.height = rule.effects.height;
            }
            if out.scroller_proportion.is_none() {
                out.scroller_proportion = rule.effects.scroller_proportion;
            }
            out.no_anim |= rule.effects.no_anim;
            out.no_shadow |= rule.effects.no_shadow;
            out.no_border |= rule.effects.no_border;
            out.start_fullscreen |= rule.effects.start_fullscreen;
            out.start_fake_fullscreen |= rule.effects.start_fake_fullscreen;
            out.silent |= rule.effects.silent;
            out.is_terminal |= rule.effects.is_terminal;
            out.no_swallow |= rule.effects.no_swallow;
        }
        out
    }

    pub fn decide(&self, id: &WindowIdentity) -> RuleDecision<'_> {
        use WindowRuleAction::*;
        if id.process_name.eq_ignore_ascii_case("SnippingTool")
            || id.class_name.eq_ignore_ascii_case("tooltips_class32")
            || (id.is_tool_window
                && strip_exe_suffix(&id.process_name).eq_ignore_ascii_case("MotionWMSettings"))
        {
            return RuleDecision::fallback(Ignore, "system overlay");
        }
        // No rule can change that.
        if id.out_of_reach {
            return RuleDecision::fallback(Ignore, "runs as administrator");
        }
        for rule in &self.rules {
            if rule.matches(id) {
                if matches!(rule.action, Route { .. } | RouteTags { .. })
                    && (!id.is_resizable || id.is_tool_window || id.process_inaccessible)
                {
                    break;
                }
                return RuleDecision {
                    action: rule.action,
                    reason: &rule.name,
                    matched_rule: true,
                };
            }
        }
        if id.process_inaccessible {
            return RuleDecision::fallback(Ignore, "inaccessible process");
        }
        if id.is_tool_window {
            return RuleDecision::fallback(Ignore, "tool or non-activating window");
        }
        if !id.is_resizable {
            return RuleDecision::fallback(
                Float {
                    centered: true,
                    topmost: true,
                    pinned: false,
                },
                "fixed size",
            );
        }
        RuleDecision::fallback(Tile, "default")
    }
}

impl WindowRuleAction {
    pub fn destination(self, source: usize, monitor_count: usize) -> Option<(usize, u8)> {
        match self {
            Self::Route { monitor, workspace } => Some((
                monitor.filter(|&n| n < monitor_count).unwrap_or(source),
                workspace,
            )),
            Self::RouteTags { monitor, tags } => Some((
                monitor.filter(|&n| n < monitor_count).unwrap_or(source),
                tags.first_tag(),
            )),
            _ => None,
        }
    }

    pub fn tag_destination(self, source: usize, monitor_count: usize) -> Option<(usize, TagMask)> {
        if let Self::RouteTags { monitor, tags } = self {
            Some((
                monitor.filter(|&n| n < monitor_count).unwrap_or(source),
                tags,
            ))
        } else {
            None
        }
    }
}

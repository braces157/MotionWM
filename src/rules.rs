use std::fmt;

use serde::{Deserialize, Serialize};

use crate::lab::LAB_WINDOW_CLASS;

#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct WindowIdentity {
    pub process_name: String,
    pub class_name: String,
    pub title: String,
    pub is_tool_window: bool,
    pub is_popup: bool,
    pub is_resizable: bool,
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
    },
    Tile,
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct WindowRule {
    pub name: String,
    #[serde(default)]
    pub process_equals: Option<String>,
    #[serde(default)]
    pub class_equals: Option<String>,
    #[serde(default)]
    pub class_prefix: Option<String>,
    #[serde(default)]
    pub title_contains: Option<String>,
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

impl WindowRule {
    pub fn validate(&self) -> Result<(), RuleError> {
        if self.name.trim().is_empty() {
            return Err(RuleError::EmptyName);
        }
        let matchers = [
            self.process_equals.as_deref(),
            self.class_equals.as_deref(),
            self.class_prefix.as_deref(),
            self.title_contains.as_deref(),
        ];
        if matchers.iter().all(Option::is_none) {
            return Err(RuleError::NoMatchers(self.name.clone()));
        }
        if matchers.iter().flatten().any(|v| v.trim().is_empty()) {
            return Err(RuleError::EmptyMatcherValue(self.name.clone()));
        }
        Ok(())
    }

    pub fn matches(&self, id: &WindowIdentity) -> bool {
        if let Some(proc_eq) = &self.process_equals
            && !id.process_name.eq_ignore_ascii_case(proc_eq)
        {
            return false;
        }
        if let Some(class_eq) = &self.class_equals
            && !id.class_name.eq_ignore_ascii_case(class_eq)
        {
            return false;
        }
        if let Some(prefix) = &self.class_prefix
            && !id
                .class_name
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
        {
            return false;
        }
        if let Some(needle) = &self.title_contains
            && !id
                .title
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase())
        {
            return false;
        }
        true
    }
}

#[derive(Clone, Debug)]
pub struct RuleEngine {
    rules: Vec<WindowRule>,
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
            WindowRule {
                name: "builtin-motionwm-lab".to_owned(),
                process_equals: None,
                class_equals: Some(LAB_WINDOW_CLASS.to_owned()),
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
            // Keep Caelestia shell, Wincast launcher, and core Windows shell surfaces outside tiling.
            WindowRule {
                name: "builtin-caelestia-shell".to_owned(),
                process_equals: Some("caelestia-shell".to_owned()),
                class_equals: None,
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
            WindowRule {
                name: "builtin-wincast".to_owned(),
                process_equals: Some("Wincast".to_owned()),
                class_equals: None,
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
            WindowRule {
                name: "builtin-yasb".to_owned(),
                process_equals: Some("yasb".to_owned()),
                class_equals: None,
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
            WindowRule {
                name: "builtin-zebar".to_owned(),
                process_equals: Some("zebar".to_owned()),
                class_equals: None,
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
            WindowRule {
                name: "builtin-shell-tray".to_owned(),
                process_equals: None,
                class_equals: Some("Shell_TrayWnd".to_owned()),
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
            WindowRule {
                name: "builtin-progman".to_owned(),
                process_equals: None,
                class_equals: Some("Progman".to_owned()),
                class_prefix: None,
                title_contains: None,
                action: WindowRuleAction::Ignore,
            },
        ];

        // User rules take precedence after built-in shell safety exclusions.
        rules.extend(user_rules);
        Ok(Self { rules })
    }

    pub fn rules(&self) -> &[WindowRule] {
        &self.rules
    }

    pub fn evaluate(&self, id: &WindowIdentity) -> WindowRuleAction {
        if id.process_name.eq_ignore_ascii_case("SnippingTool")
            || id.class_name.eq_ignore_ascii_case("tooltips_class32")
        {
            return WindowRuleAction::Ignore;
        }
        for rule in &self.rules {
            if rule.matches(id) {
                return rule.action;
            }
        }
        // Non-resizable transient popups & tool windows stay outside the tiling tree.
        if id.is_tool_window {
            return WindowRuleAction::Ignore;
        }
        if id.is_popup && !id.is_resizable {
            return WindowRuleAction::Float {
                centered: true,
                topmost: true,
            };
        }
        WindowRuleAction::Tile
    }
}

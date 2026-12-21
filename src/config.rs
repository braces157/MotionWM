use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::displays::GapConfig;
use crate::input::Bindings;
use crate::layout::{
    DEFAULT_INNER_GAP_LOGICAL_PX, DEFAULT_OUTER_GAP_LOGICAL_PX, LOCAL_WORKSPACES,
    MAX_LOCAL_WORKSPACES,
};
use crate::model::LayoutMode;
use crate::rules::{RuleEngine, RuleError, WindowRule};

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct GapsSection {
    #[serde(default = "default_inner")]
    pub inner_logical_px: u32,
    #[serde(default = "default_outer")]
    pub outer_logical_px: u32,
}

const fn default_inner() -> u32 {
    DEFAULT_INNER_GAP_LOGICAL_PX
}

const fn default_outer() -> u32 {
    DEFAULT_OUTER_GAP_LOGICAL_PX
}

impl Default for GapsSection {
    fn default() -> Self {
        Self {
            inner_logical_px: DEFAULT_INNER_GAP_LOGICAL_PX,
            outer_logical_px: DEFAULT_OUTER_GAP_LOGICAL_PX,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct AppearanceSection {
    #[serde(default = "default_focused_border")]
    pub focused_border_hex: String,
    #[serde(default = "default_unfocused_border")]
    pub unfocused_border_hex: String,
    #[serde(default = "default_true")]
    pub rounded_corners: bool,
    #[serde(default = "default_true")]
    pub hover_highlight: bool,
    #[serde(default = "default_true")]
    pub stack_tabs: bool,
    #[serde(default)]
    pub border_width: u8,
    #[serde(default = "opaque")]
    pub focused_opacity: u8,
    #[serde(default = "opaque")]
    pub unfocused_opacity: u8,
    #[serde(default)]
    pub hide_title_bars: bool,
}

const fn opaque() -> u8 {
    100
}
fn default_focused_border() -> String {
    "#ceb8f8".to_owned()
}

fn default_unfocused_border() -> String {
    "#47434f".to_owned()
}

const fn default_true() -> bool {
    true
}

impl Default for AppearanceSection {
    fn default() -> Self {
        Self {
            focused_border_hex: default_focused_border(),
            unfocused_border_hex: default_unfocused_border(),
            rounded_corners: true,
            hover_highlight: true,
            stack_tabs: true,
            border_width: 0,
            focused_opacity: 100,
            unfocused_opacity: 100,
            hide_title_bars: false,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    #[default]
    EaseOut,
    Balanced,
    Smooth,
    Linear,
    Glide,
    Hyprland,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererMode {
    Native,
    Legacy,
    Hybrid,
}

impl RendererMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Legacy => "legacy",
            Self::Hybrid => "hybrid",
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MotionSection {
    pub enabled: bool,
    pub renderer: Option<RendererMode>,
    pub compositor_slides: bool,
    pub gpu_surface_cache: bool,
    pub gpu_memory_budget_mb: u32,
    pub max_cached_surfaces: usize,
    pub max_variants_per_window: usize,
    pub capture_retention_ms: u64,
    pub adaptive_repaint_protection: bool,
    pub diagnostics: bool,
    pub workspace_easing: Easing,
    pub window_easing: Easing,
    pub workspace_switch_ms: u64,
    pub move_and_follow_ms: u64,
    pub monitor_transfer_ms: u64,
    pub open_ms: u64,
    pub small_adjustment_ms: u64,
    pub reflow_or_swap_ms: u64,
    /// Same-size swaps only. Omit to inherit reflow_or_swap_ms.
    pub swap_ms: Option<u64>,
}

impl MotionSection {
    pub const DEFAULT: Self = Self {
        enabled: true,
        renderer: None,
        compositor_slides: false,
        gpu_surface_cache: true,
        gpu_memory_budget_mb: 160,
        max_cached_surfaces: 20,
        max_variants_per_window: 6,
        capture_retention_ms: 3_000,
        adaptive_repaint_protection: true,
        diagnostics: false,
        // Hyprland reference preset measured from the supplied clip and kept
        // in lockstep with config.example.toml: easeOutQuart 1 - (1 - t)^4.
        workspace_easing: Easing::Hyprland,
        window_easing: Easing::Hyprland,
        workspace_switch_ms: 240,
        move_and_follow_ms: 200,
        monitor_transfer_ms: 300,
        open_ms: 230,
        small_adjustment_ms: 95,
        reflow_or_swap_ms: 260,
        swap_ms: None,
    };

    /// Resolves the active renderer preserving backward compatibility for
    /// existing configs that omit `renderer`.
    pub const fn effective_renderer(&self) -> RendererMode {
        if !self.enabled {
            return RendererMode::Native;
        }
        match self.renderer {
            Some(mode) => mode,
            None => {
                if self.compositor_slides {
                    RendererMode::Hybrid
                } else {
                    RendererMode::Legacy
                }
            }
        }
    }

    /// True when DirectComposition compositor-clock timing should be used.
    pub const fn uses_compositor_slides(&self) -> bool {
        if !self.enabled {
            return false;
        }
        match self.renderer {
            Some(RendererMode::Native) => false,
            Some(RendererMode::Hybrid) => true,
            Some(RendererMode::Legacy) | None => self.compositor_slides,
        }
    }
}

impl Default for MotionSection {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct InputSection {
    #[serde(default = "default_wincast_msg")]
    pub bare_win_message: String,
    #[serde(default = "default_true")]
    pub route_launcher_to_cursor_monitor: bool,
    #[serde(default = "default_resize_step")]
    pub resize_step_percent: i32,
}

fn default_wincast_msg() -> String {
    "Wincast_Toggle".to_owned()
}

const fn default_resize_step() -> i32 {
    2
}

impl Default for InputSection {
    fn default() -> Self {
        Self {
            bare_win_message: default_wincast_msg(),
            route_launcher_to_cursor_monitor: true,
            resize_step_percent: default_resize_step(),
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LayoutSection {
    #[serde(default)]
    pub default_mode: LayoutMode,
    #[serde(default)]
    pub workspace_modes: Option<Vec<LayoutMode>>,
    #[serde(default = "default_workspaces")]
    pub local_workspaces_per_monitor: usize,
    #[serde(default = "default_max_workspaces")]
    pub max_workspaces_per_monitor: usize,
    #[serde(default = "default_true")]
    pub persistent_empty_workspaces: bool,
    #[serde(default)]
    pub focus_follows_cursor: bool,
    #[serde(default)]
    pub mouse_follows_focus: bool,
    #[serde(default)]
    pub smart_gaps: bool,
    #[serde(default = "default_columns")]
    pub scrolling_columns: usize,
}

const fn default_columns() -> usize {
    2
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceProfile {
    pub name: String,
    pub monitor: Option<usize>,
    pub workspace: u8,
    pub mode: Option<LayoutMode>,
    pub smart_gaps: Option<bool>,
    pub scrolling_columns: Option<usize>,
    pub inner_logical_px: Option<u32>,
    pub outer_logical_px: Option<u32>,
}

const fn default_workspaces() -> usize {
    LOCAL_WORKSPACES
}

const fn default_max_workspaces() -> usize {
    MAX_LOCAL_WORKSPACES
}

impl LayoutSection {
    pub fn modes(&self) -> Vec<LayoutMode> {
        self.workspace_modes
            .clone()
            .unwrap_or_else(|| vec![self.default_mode; self.local_workspaces_per_monitor])
    }

    pub fn mode_for_workspace(&self, workspace: u8) -> LayoutMode {
        let idx = usize::from(workspace.saturating_sub(1));
        self.workspace_modes
            .as_ref()
            .and_then(|modes| modes.get(idx).copied())
            .unwrap_or(self.default_mode)
    }
}

impl Default for LayoutSection {
    fn default() -> Self {
        Self {
            default_mode: LayoutMode::EqualColumns,
            workspace_modes: None,
            local_workspaces_per_monitor: LOCAL_WORKSPACES,
            max_workspaces_per_monitor: MAX_LOCAL_WORKSPACES,
            persistent_empty_workspaces: true,
            focus_follows_cursor: false,
            mouse_follows_focus: false,
            smart_gaps: false,
            scrolling_columns: default_columns(),
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct BarCompatSection {
    /// Exposes a GlazeWM v3 compatible WebSocket IPC endpoint so YASB, Caelestia,
    /// Zebar, and custom bars display workspaces, focus, and tiling direction live.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_bar_compat_bind")]
    pub bind_addr: String,
    /// Exact executable paths for local bars without bearer header support.
    #[serde(default)]
    pub trusted_clients: Vec<std::path::PathBuf>,
}

fn default_bar_compat_bind() -> String {
    "127.0.0.1:6123".to_owned()
}

impl Default for BarCompatSection {
    fn default() -> Self {
        Self {
            enabled: true,
            bind_addr: default_bar_compat_bind(),
            trusted_clients: Vec::new(),
        }
    }
}

/// Top-level immutable MotionWM configuration loaded from TOML outside the frame loop.
#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionConfig {
    #[serde(default)]
    pub workspaces: Vec<WorkspaceProfile>,
    #[serde(default)]
    pub bindings: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub modes: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub layout: LayoutSection,
    #[serde(default)]
    pub gaps: GapsSection,
    #[serde(default)]
    pub appearance: AppearanceSection,
    #[serde(default)]
    pub motion: MotionSection,
    #[serde(default)]
    pub input: InputSection,
    #[serde(default)]
    pub bar_compat: BarCompatSection,
    #[serde(default)]
    pub rules: Vec<WindowRule>,
    #[serde(default)]
    pub auto_layouts: Vec<crate::model::AutoLayout>,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum ConfigError {
    Io(String),
    Parse(String),
    Validation(String),
    Rule(RuleError),
}

impl From<RuleError> for ConfigError {
    fn from(e: RuleError) -> Self {
        Self::Rule(e)
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "config I/O error: {msg}"),
            Self::Parse(msg) => write!(f, "config TOML parse error: {msg}"),
            Self::Validation(msg) => write!(f, "config validation error: {msg}"),
            Self::Rule(e) => write!(f, "invalid window rule: {e}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// The live session installs the same rules and bindings that passed validation.
#[derive(Debug)]
pub(crate) struct PreparedConfig {
    pub config: Arc<MotionConfig>,
    pub rules: RuleEngine,
    pub bindings: Bindings,
}

impl PreparedConfig {
    pub fn new(config: MotionConfig) -> Result<Self, ConfigError> {
        let (rules, bindings) = config.compile()?;
        Ok(Self {
            config: Arc::new(config),
            rules,
            bindings,
        })
    }

    pub fn from_toml_str(input: &str) -> Result<Self, ConfigError> {
        Self::new(toml::from_str(input).map_err(|e| ConfigError::Parse(e.to_string()))?)
    }

    pub fn load_file(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path)
            .map_err(|e| ConfigError::Io(format!("{}: {e}", path.display())))?;
        Self::from_toml_str(&raw)
    }
}

impl MotionConfig {
    pub fn from_toml_str(input: &str) -> Result<Arc<Self>, ConfigError> {
        Ok(PreparedConfig::from_toml_str(input)?.config)
    }

    pub fn load_file(path: &Path) -> Result<Arc<Self>, ConfigError> {
        Ok(PreparedConfig::load_file(path)?.config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.compile().map(|_| ())
    }

    fn compile(&self) -> Result<(RuleEngine, Bindings), ConfigError> {
        if self.bar_compat.enabled
            && !self
                .bar_compat
                .bind_addr
                .parse::<std::net::SocketAddr>()
                .is_ok_and(|addr| addr.ip().is_loopback())
        {
            return Err(ConfigError::Validation(
                "bar_compat.bind_addr must be a loopback IP and port".into(),
            ));
        }
        if self
            .bar_compat
            .trusted_clients
            .iter()
            .any(|path| !path.is_absolute())
        {
            return Err(ConfigError::Validation(
                "bar_compat.trusted_clients requires absolute executable paths".into(),
            ));
        }
        if !(1..=MAX_LOCAL_WORKSPACES).contains(&self.layout.local_workspaces_per_monitor) {
            return Err(ConfigError::Validation(format!(
                "local_workspaces_per_monitor must be in 1..={MAX_LOCAL_WORKSPACES} (got {})",
                self.layout.local_workspaces_per_monitor
            )));
        }
        if !(self.layout.local_workspaces_per_monitor..=MAX_LOCAL_WORKSPACES)
            .contains(&self.layout.max_workspaces_per_monitor)
        {
            return Err(ConfigError::Validation(format!(
                "max_workspaces_per_monitor must be in {}..={MAX_LOCAL_WORKSPACES} (got {})",
                self.layout.local_workspaces_per_monitor, self.layout.max_workspaces_per_monitor
            )));
        }
        if let Some(ref modes) = self.layout.workspace_modes
            && !(self.layout.local_workspaces_per_monitor..=self.layout.max_workspaces_per_monitor)
                .contains(&modes.len())
        {
            return Err(ConfigError::Validation(format!(
                "layout.workspace_modes length must be in {}..={} (got {})",
                self.layout.local_workspaces_per_monitor,
                self.layout.max_workspaces_per_monitor,
                modes.len()
            )));
        }
        if self.appearance.border_width > 12
            || [
                self.appearance.focused_opacity,
                self.appearance.unfocused_opacity,
            ]
            .iter()
            .any(|n| !(10..=100).contains(n))
        {
            return Err(ConfigError::Validation(
                "border width must be 0..12 and opacity 10..100".into(),
            ));
        }
        if !(1..=8).contains(&self.layout.scrolling_columns) {
            return Err(ConfigError::Validation(
                "scrolling_columns must be 1..8".into(),
            ));
        }
        let mut names = std::collections::HashSet::new();
        let mut locations = std::collections::HashSet::new();
        for p in &self.workspaces {
            if p.name.is_empty()
                || p.name.contains(char::is_whitespace)
                || p.name.parse::<usize>().is_ok()
                || !names.insert(p.name.as_str())
                || !locations.insert((p.monitor, p.workspace))
                || !(1..=self.layout.max_workspaces_per_monitor).contains(&usize::from(p.workspace))
                || p.scrolling_columns.is_some_and(|n| !(1..=8).contains(&n))
                || p.inner_logical_px.unwrap_or(0) > 128
                || p.outer_logical_px.unwrap_or(0) > 128
            {
                return Err(ConfigError::Validation(format!(
                    "invalid or duplicate workspace {}",
                    p.name
                )));
            }
        }
        let bindings = Bindings::compile(self).map_err(ConfigError::Validation)?;
        let mut seen = std::collections::HashSet::new();
        for r in &self.auto_layouts {
            if !(1..=self.layout.max_workspaces_per_monitor).contains(&usize::from(r.workspace))
                || r.min_tiles == 0
                || !seen.insert((r.monitor, r.workspace, r.min_tiles))
            {
                return Err(ConfigError::Validation(format!(
                    "invalid or duplicate auto_layouts entry {r:?}"
                )));
            }
        }
        if self.gaps.inner_logical_px > 128 || self.gaps.outer_logical_px > 128 {
            return Err(ConfigError::Validation(
                "logical gap values must be <= 128 px".to_owned(),
            ));
        }
        if !(1..=25).contains(&self.input.resize_step_percent) {
            return Err(ConfigError::Validation(
                "input.resize_step_percent must be in 1..=25".to_owned(),
            ));
        }
        if self.input.bare_win_message.trim().is_empty() {
            return Err(ConfigError::Validation(
                "input.bare_win_message must not be empty".to_owned(),
            ));
        }
        for (label, hex) in [
            ("focused_border_hex", &self.appearance.focused_border_hex),
            (
                "unfocused_border_hex",
                &self.appearance.unfocused_border_hex,
            ),
        ] {
            if !is_valid_hex_color(hex) {
                return Err(ConfigError::Validation(format!(
                    "appearance.{label} must be #RRGGBB (got '{hex}')"
                )));
            }
        }
        if !(16..=1024).contains(&self.motion.gpu_memory_budget_mb) {
            return Err(ConfigError::Validation(format!(
                "motion.gpu_memory_budget_mb must be in 16..=1024 (got {})",
                self.motion.gpu_memory_budget_mb
            )));
        }
        if !(2..=64).contains(&self.motion.max_cached_surfaces) {
            return Err(ConfigError::Validation(format!(
                "motion.max_cached_surfaces must be in 2..=64 (got {})",
                self.motion.max_cached_surfaces
            )));
        }
        if !(1..=8).contains(&self.motion.max_variants_per_window) {
            return Err(ConfigError::Validation(format!(
                "motion.max_variants_per_window must be in 1..=8 (got {})",
                self.motion.max_variants_per_window
            )));
        }
        if self.motion.capture_retention_ms > 60_000 {
            return Err(ConfigError::Validation(format!(
                "motion.capture_retention_ms must be <= 60000 ms (got {})",
                self.motion.capture_retention_ms
            )));
        }
        for (name, ms) in [
            ("workspace_switch_ms", self.motion.workspace_switch_ms),
            ("move_and_follow_ms", self.motion.move_and_follow_ms),
            ("monitor_transfer_ms", self.motion.monitor_transfer_ms),
            ("open_ms", self.motion.open_ms),
            ("small_adjustment_ms", self.motion.small_adjustment_ms),
            ("reflow_or_swap_ms", self.motion.reflow_or_swap_ms),
            ("swap_ms", self.motion.swap_ms.unwrap_or_default()),
        ] {
            if ms > 2_000 {
                return Err(ConfigError::Validation(format!(
                    "motion.{name} must be <= 2000 ms (got {ms})"
                )));
            }
        }
        for rule in &self.rules {
            if let crate::rules::WindowRuleAction::Route { workspace, .. } = rule.action
                && !(1..=self.layout.max_workspaces_per_monitor).contains(&usize::from(workspace))
            {
                return Err(ConfigError::Validation(format!(
                    "invalid route workspace in {}",
                    rule.name
                )));
            }
        }
        // Validate every user rule cleanly before accepting config swap.
        Ok((self.build_rule_engine()?, bindings))
    }

    pub fn gap_config(&self) -> GapConfig {
        GapConfig {
            inner_logical_px: self.gaps.inner_logical_px,
            outer_logical_px: self.gaps.outer_logical_px,
        }
    }

    pub fn build_rule_engine(&self) -> Result<RuleEngine, RuleError> {
        RuleEngine::with_builtin_defaults(self.rules.clone())
    }
}

pub(crate) fn is_valid_hex_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

pub(crate) fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    if !is_valid_hex_color(s) {
        return None;
    }
    let r = u8::from_str_radix(&s[1..3], 16).ok()?;
    let g = u8::from_str_radix(&s[3..5], 16).ok()?;
    let b = u8::from_str_radix(&s[5..7], 16).ok()?;
    Some([r, g, b])
}

use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::displays::GapConfig;
use crate::input::Bindings;
use crate::layout::{
    DEFAULT_INNER_GAP_LOGICAL_PX, DEFAULT_OUTER_GAP_LOGICAL_PX, LOCAL_WORKSPACES,
    MAX_LOCAL_WORKSPACES, Rect, SplitAxis, scale_logical_px,
};
use crate::model::LayoutMode;
use crate::rules::{RuleEngine, RuleError, WindowRule};

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct GapsSection {
    #[serde(default = "default_inner")]
    pub inner_logical_px: u32,
    #[serde(default = "default_outer")]
    pub outer_logical_px: u32,
    #[serde(default)]
    pub reserved_top_logical_px: u32,
    #[serde(default)]
    pub reserved_right_logical_px: u32,
    #[serde(default)]
    pub reserved_bottom_logical_px: u32,
    #[serde(default)]
    pub reserved_left_logical_px: u32,
}

impl GapsSection {
    /// Returns per-edge reserved margins scaled to physical pixels as `(left, top, right, bottom)`.
    pub fn reserved_px(&self, dpi: u32) -> (i32, i32, i32, i32) {
        (
            scale_logical_px(self.reserved_left_logical_px, dpi),
            scale_logical_px(self.reserved_top_logical_px, dpi),
            scale_logical_px(self.reserved_right_logical_px, dpi),
            scale_logical_px(self.reserved_bottom_logical_px, dpi),
        )
    }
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
            reserved_top_logical_px: 0,
            reserved_right_logical_px: 0,
            reserved_bottom_logical_px: 0,
            reserved_left_logical_px: 0,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct AppearanceSection {
    #[serde(default = "default_true")]
    pub borders_enabled: bool,
    #[serde(default = "default_focused_border")]
    pub focused_border_hex: String,
    #[serde(default = "default_unfocused_border")]
    pub unfocused_border_hex: String,
    /// Optional border colors for grouped (stacked) windows. Fall back to normal borders when omitted.
    #[serde(default)]
    pub stacked_focused_border_hex: Option<String>,
    #[serde(default)]
    pub stacked_unfocused_border_hex: Option<String>,
    /// Optional border colors used automatically when Windows is in light mode.
    #[serde(default)]
    pub light_focused_border_hex: Option<String>,
    #[serde(default)]
    pub light_unfocused_border_hex: Option<String>,
    #[serde(default)]
    pub light_stacked_focused_border_hex: Option<String>,
    #[serde(default)]
    pub light_stacked_unfocused_border_hex: Option<String>,
    #[serde(default = "default_true")]
    pub rounded_corners: bool,
    #[serde(default = "default_true")]
    pub hover_highlight: bool,
    #[serde(default = "default_true")]
    pub stack_tabs: bool,
    /// Height of the stacked window tab bar in logical pixels (18..=48, default 26).
    #[serde(default = "default_stack_bar_height")]
    pub stack_bar_height: u8,
    #[serde(default = "default_stack_bar_bg")]
    pub stack_bar_bg_hex: String,
    #[serde(default = "default_stack_bar_active_bg")]
    pub stack_bar_active_bg_hex: String,
    #[serde(default = "default_stack_bar_hover_bg")]
    pub stack_bar_hover_bg_hex: String,
    #[serde(default = "default_stack_bar_text")]
    pub stack_bar_text_hex: String,
    #[serde(default)]
    pub stack_bar_active_text_hex: Option<String>,
    #[serde(default)]
    pub stack_bar_indicator_hex: Option<String>,
    #[serde(default = "default_true")]
    pub stack_bar_rounded: bool,
    /// Optional Windows light-mode overrides for stacked bar colors.
    #[serde(default)]
    pub light_stack_bar_bg_hex: Option<String>,
    #[serde(default)]
    pub light_stack_bar_active_bg_hex: Option<String>,
    #[serde(default)]
    pub light_stack_bar_hover_bg_hex: Option<String>,
    #[serde(default)]
    pub light_stack_bar_text_hex: Option<String>,
    #[serde(default)]
    pub border_width: u8,
    /// Optional corner radius (0..=24 logical px) for custom border overlays.
    /// When omitted, follows `rounded_corners` (8 px when true, 0 when false).
    #[serde(default)]
    pub border_radius: Option<u8>,
    #[serde(default = "opaque")]
    pub focused_opacity: u8,
    #[serde(default = "opaque")]
    pub unfocused_opacity: u8,
    #[serde(default)]
    pub hide_title_bars: bool,
    #[serde(default)]
    pub hide_taskbar: bool,
    /// Detected live from Windows (`AppsUseLightTheme`). Not read from the file.
    #[serde(skip)]
    pub windows_light_theme: bool,
}

/// Native Windows 11 DWM corner clipping style matching the user's corner and radius config.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum WindowCornerStyle {
    Square,
    RoundSmall,
    Round,
}

/// Resolved stacked tab bar colors for the active OS theme.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct StackBarColors<'a> {
    pub bg: &'a str,
    pub active_bg: &'a str,
    pub hover_bg: &'a str,
    pub text: &'a str,
    pub active_text: &'a str,
    pub indicator: Option<&'a str>,
}

const fn opaque() -> u8 {
    100
}
const fn default_stack_bar_height() -> u8 {
    26
}
fn default_focused_border() -> String {
    "#ceb8f8".to_owned()
}

fn default_unfocused_border() -> String {
    "#47434f".to_owned()
}

fn default_stack_bar_bg() -> String {
    "#0f172a".to_owned()
}

fn default_stack_bar_active_bg() -> String {
    "#25354d".to_owned()
}

fn default_stack_bar_hover_bg() -> String {
    "#364662".to_owned()
}

fn default_stack_bar_text() -> String {
    "#ffffff".to_owned()
}

const fn default_true() -> bool {
    true
}

impl AppearanceSection {
    /// Resolves the active border hex color for a window, accounting for borders being
    /// disabled, Windows light/dark theme, grouped (stacked) membership, and focus/hover.
    pub fn effective_border_hex(
        &self,
        highlighted: bool,
        stacked: bool,
        is_light: bool,
    ) -> Option<&str> {
        if !self.borders_enabled {
            return None;
        }
        let base = if highlighted {
            if is_light {
                self.light_focused_border_hex
                    .as_deref()
                    .unwrap_or(&self.focused_border_hex)
            } else {
                &self.focused_border_hex
            }
        } else if is_light {
            self.light_unfocused_border_hex
                .as_deref()
                .unwrap_or(&self.unfocused_border_hex)
        } else {
            &self.unfocused_border_hex
        };
        if !stacked {
            return Some(base);
        }
        let grouped = if highlighted {
            if is_light {
                self.light_stacked_focused_border_hex
                    .as_deref()
                    .or(self.stacked_focused_border_hex.as_deref())
            } else {
                self.stacked_focused_border_hex.as_deref()
            }
        } else if is_light {
            self.light_stacked_unfocused_border_hex
                .as_deref()
                .or(self.stacked_unfocused_border_hex.as_deref())
        } else {
            self.stacked_unfocused_border_hex.as_deref()
        };
        Some(grouped.unwrap_or(base))
    }

    /// Resolves the active border color using the detected Windows light/dark theme.
    pub fn active_border_hex(&self, highlighted: bool, stacked: bool) -> Option<&str> {
        self.effective_border_hex(highlighted, stacked, self.windows_light_theme)
    }

    /// Resolved stacked tab bar colors using the detected Windows light/dark theme.
    pub fn active_stack_bar_colors(&self) -> StackBarColors<'_> {
        self.effective_stack_bar_colors(self.windows_light_theme)
    }

    /// Corner radius in logical pixels for custom border overlays.
    pub const fn effective_border_radius_logical_px(&self) -> u8 {
        match self.border_radius {
            Some(r) => r,
            None if self.rounded_corners => 8,
            None => 0,
        }
    }

    /// Native Windows 11 DWM corner preference so the window's clipped corner matches the
    /// configured border radius instead of leaving an 8 px curved gap behind a sharper border.
    pub const fn effective_window_corner_style(&self) -> WindowCornerStyle {
        if !self.rounded_corners {
            return WindowCornerStyle::Square;
        }
        if !self.borders_enabled {
            return WindowCornerStyle::Round;
        }
        match self.border_radius {
            Some(0) => WindowCornerStyle::Square,
            Some(1..=5) => WindowCornerStyle::RoundSmall,
            None | Some(6..) => WindowCornerStyle::Round,
        }
    }

    /// Resolved stacked tab bar colors for the active Windows theme.
    pub fn effective_stack_bar_colors(&self, is_light: bool) -> StackBarColors<'_> {
        let bg = if is_light {
            self.light_stack_bar_bg_hex
                .as_deref()
                .unwrap_or(&self.stack_bar_bg_hex)
        } else {
            &self.stack_bar_bg_hex
        };
        let active_bg = if is_light {
            self.light_stack_bar_active_bg_hex
                .as_deref()
                .unwrap_or(&self.stack_bar_active_bg_hex)
        } else {
            &self.stack_bar_active_bg_hex
        };
        let hover_bg = if is_light {
            self.light_stack_bar_hover_bg_hex
                .as_deref()
                .unwrap_or(&self.stack_bar_hover_bg_hex)
        } else {
            &self.stack_bar_hover_bg_hex
        };
        let text = if is_light {
            self.light_stack_bar_text_hex
                .as_deref()
                .unwrap_or(&self.stack_bar_text_hex)
        } else {
            &self.stack_bar_text_hex
        };
        let active_text = self.stack_bar_active_text_hex.as_deref().unwrap_or(text);
        let indicator = self.stack_bar_indicator_hex.as_deref();
        StackBarColors {
            bg,
            active_bg,
            hover_bg,
            text,
            active_text,
            indicator,
        }
    }
}

impl Default for AppearanceSection {
    fn default() -> Self {
        Self {
            borders_enabled: true,
            focused_border_hex: default_focused_border(),
            unfocused_border_hex: default_unfocused_border(),
            stacked_focused_border_hex: None,
            stacked_unfocused_border_hex: None,
            light_focused_border_hex: None,
            light_unfocused_border_hex: None,
            light_stacked_focused_border_hex: None,
            light_stacked_unfocused_border_hex: None,
            rounded_corners: true,
            hover_highlight: true,
            stack_tabs: true,
            stack_bar_height: default_stack_bar_height(),
            stack_bar_bg_hex: default_stack_bar_bg(),
            stack_bar_active_bg_hex: default_stack_bar_active_bg(),
            stack_bar_hover_bg_hex: default_stack_bar_hover_bg(),
            stack_bar_text_hex: default_stack_bar_text(),
            stack_bar_active_text_hex: None,
            stack_bar_indicator_hex: None,
            stack_bar_rounded: true,
            light_stack_bar_bg_hex: None,
            light_stack_bar_active_bg_hex: None,
            light_stack_bar_hover_bg_hex: None,
            light_stack_bar_text_hex: None,
            border_width: 0,
            border_radius: None,
            focused_opacity: 100,
            unfocused_opacity: 100,
            hide_title_bars: false,
            hide_taskbar: false,
            windows_light_theme: false,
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
    /// Nothing moves while "Animation effects" is off in the settings of Windows.
    pub follow_windows: bool,
    /// It is off right now, and that counts. Not in the file.
    #[serde(skip)]
    pub windows_stands_still: bool,
    pub renderer: Option<RendererMode>,
    pub compositor_slides: bool,
    pub gpu_surface_cache: bool,
    /// For pictures of windows. Omit for 1 % of the memory of the PC, from 64 to 160 MB.
    pub gpu_memory_budget_mb: Option<u32>,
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
    /// How long the border of a window takes to its new color when the focus moves on.
    pub border_ms: u64,
}

impl MotionSection {
    pub const DEFAULT: Self = Self {
        enabled: true,
        follow_windows: true,
        windows_stands_still: false,
        renderer: None,
        compositor_slides: false,
        gpu_surface_cache: true,
        gpu_memory_budget_mb: None,
        max_cached_surfaces: 20,
        max_variants_per_window: 6,
        capture_retention_ms: 3_000,
        adaptive_repaint_protection: true,
        diagnostics: false,
        // Hyprland reference preset measured from the supplied clip and kept
        // in lockstep with config.example.toml: easeOutQuart 1 - (1 - t)^4.
        workspace_easing: Easing::Hyprland,
        window_easing: Easing::Hyprland,
        workspace_switch_ms: 165,
        move_and_follow_ms: 145,
        monitor_transfer_ms: 220,
        open_ms: 170,
        small_adjustment_ms: 75,
        reflow_or_swap_ms: 180,
        swap_ms: None,
        border_ms: 250,
    };

    /// Whether windows move at all, or jump to their places.
    pub const fn is_on(&self) -> bool {
        self.enabled && !self.windows_stands_still
    }

    /// Resolves the active renderer preserving backward compatibility for
    /// existing configs that omit `renderer`.
    pub const fn effective_renderer(&self) -> RendererMode {
        if !self.is_on() {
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

    /// How long a border fades. It does not without animations.
    pub const fn border_fade(&self) -> Duration {
        match self.effective_renderer() {
            RendererMode::Native => Duration::ZERO,
            RendererMode::Legacy | RendererMode::Hybrid => Duration::from_millis(self.border_ms),
        }
    }

    /// True when DirectComposition compositor-clock timing should be used.
    pub const fn uses_compositor_slides(&self) -> bool {
        if !self.is_on() {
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
    /// Percentage of the display usable area moved per keyboard step for floating windows (1..=100).
    #[serde(default = "default_floating_move_step")]
    pub floating_move_step_percent: i32,
    /// Win and a mouse button move and resize windows from anywhere inside them.
    #[serde(default = "default_true")]
    pub drag_with_win: bool,
}

fn default_wincast_msg() -> String {
    "Wincast_Toggle".to_owned()
}

const fn default_resize_step() -> i32 {
    2
}

const fn default_floating_move_step() -> i32 {
    crate::model::DEFAULT_FLOATING_MOVE_STEP_PERCENT
}

impl Default for InputSection {
    fn default() -> Self {
        Self {
            bare_win_message: default_wincast_msg(),
            route_launcher_to_cursor_monitor: true,
            resize_step_percent: default_resize_step(),
            floating_move_step_percent: default_floating_move_step(),
            drag_with_win: true,
        }
    }
}

/// Automatic update checks of the tray.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdatesSection {
    /// Checks GitHub Releases when the tray starts.
    pub check_on_startup: bool,
}

impl Default for UpdatesSection {
    fn default() -> Self {
        Self {
            check_on_startup: true,
        }
    }
}

/// How the desktop as a whole behaves.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutStyle {
    /// Tiles share the display. Workspaces have fixed numbers and lie next to each other.
    #[default]
    Hyprland,
    /// Every workspace is a strip of columns that keep their width. Workspaces lie below each
    /// other, and there is always one more that is empty.
    Niri,
}

/// Where the next column of a strip goes.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollingDirection {
    /// To the right, and down on a portrait display.
    #[default]
    Auto,
    Right,
    Down,
}

impl ScrollingDirection {
    pub const fn axis(self, display: Rect) -> SplitAxis {
        match self {
            Self::Right => SplitAxis::Horizontal,
            Self::Down => SplitAxis::Vertical,
            Self::Auto if display.height > display.width => SplitAxis::Vertical,
            Self::Auto => SplitAxis::Horizontal,
        }
    }
}

/// The width of a column in percent of the display, down to hundredths.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct ColumnPercent(u16);

impl ColumnPercent {
    /// In parts of 10 000.
    pub const fn share(self) -> u16 {
        self.0
    }
}

impl TryFrom<f64> for ColumnPercent {
    type Error = String;

    fn try_from(percent: f64) -> Result<Self, String> {
        if (10.0..=100.0).contains(&percent) {
            Ok(Self((percent * 100.0).round() as u16))
        } else {
            Err(format!("a column takes 10 to 100 percent (got {percent})"))
        }
    }
}

impl From<ColumnPercent> for f64 {
    fn from(width: ColumnPercent) -> Self {
        Self::from(width.0) / 100.0
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LayoutSection {
    #[serde(default)]
    pub style: LayoutStyle,
    /// Does not count with the style of Niri.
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
    /// So many new columns fit on the display.
    #[serde(default = "default_columns")]
    pub scrolling_columns: usize,
    #[serde(default)]
    pub scrolling_direction: ScrollingDirection,
    /// Keeps the focused column in the middle of the display.
    #[serde(default)]
    pub center_focused_column: bool,
    /// The widths that a column takes one after the other, from narrow to wide.
    #[serde(default = "default_widths")]
    pub column_widths: Vec<ColumnPercent>,
}

const fn default_columns() -> usize {
    2
}

fn default_widths() -> Vec<ColumnPercent> {
    [3_333, 5_000, 6_667, 8_333, 10_000]
        .map(ColumnPercent)
        .to_vec()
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
    pub scrolling_direction: Option<ScrollingDirection>,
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
    /// The layout of a workspace for which the file has none of its own.
    pub fn common_mode(&self) -> LayoutMode {
        match self.style {
            LayoutStyle::Hyprland => self.default_mode,
            LayoutStyle::Niri => LayoutMode::Scrolling,
        }
    }

    pub fn modes(&self) -> Vec<LayoutMode> {
        self.workspace_modes
            .clone()
            .unwrap_or_else(|| vec![self.common_mode(); self.local_workspaces_per_monitor])
    }

    pub fn mode_for_workspace(&self, workspace: u8) -> LayoutMode {
        let idx = usize::from(workspace.saturating_sub(1));
        self.workspace_modes
            .as_ref()
            .and_then(|modes| modes.get(idx).copied())
            .unwrap_or_else(|| self.common_mode())
    }
}

impl Default for LayoutSection {
    fn default() -> Self {
        Self {
            style: LayoutStyle::Hyprland,
            default_mode: LayoutMode::EqualColumns,
            workspace_modes: None,
            local_workspaces_per_monitor: LOCAL_WORKSPACES,
            max_workspaces_per_monitor: MAX_LOCAL_WORKSPACES,
            persistent_empty_workspaces: true,
            focus_follows_cursor: false,
            mouse_follows_focus: false,
            smart_gaps: false,
            scrolling_columns: default_columns(),
            scrolling_direction: ScrollingDirection::Auto,
            center_focused_column: false,
            column_widths: default_widths(),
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

/// What only counts with one of the styles.
#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleSection {
    #[serde(default)]
    pub bindings: std::collections::BTreeMap<String, String>,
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
    pub hyprland: StyleSection,
    #[serde(default)]
    pub niri: StyleSection,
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
    pub updates: UpdatesSection,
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
        if self.appearance.border_radius.is_some_and(|r| r > 24) {
            return Err(ConfigError::Validation(
                "appearance.border_radius must be in 0..=24".into(),
            ));
        }
        if !(18..=48).contains(&self.appearance.stack_bar_height) {
            return Err(ConfigError::Validation(format!(
                "appearance.stack_bar_height must be in 18..=48 (got {})",
                self.appearance.stack_bar_height
            )));
        }
        if !(1..=8).contains(&self.layout.scrolling_columns) {
            return Err(ConfigError::Validation(
                "scrolling_columns must be 1..8".into(),
            ));
        }
        let widths = &self.layout.column_widths;
        if !(1..=16).contains(&widths.len()) || !widths.is_sorted_by(|a, b| a.0 < b.0) {
            return Err(ConfigError::Validation(
                "column_widths must have 1..16 widths, from narrow to wide".into(),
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
        if !(1..=25).contains(&self.input.resize_step_percent) {
            return Err(ConfigError::Validation(
                "input.resize_step_percent must be in 1..=25".to_owned(),
            ));
        }
        if !(1..=100).contains(&self.input.floating_move_step_percent) {
            return Err(ConfigError::Validation(
                "input.floating_move_step_percent must be in 1..=100".to_owned(),
            ));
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
        for (name, value) in [
            ("reserved_top_logical_px", self.gaps.reserved_top_logical_px),
            (
                "reserved_right_logical_px",
                self.gaps.reserved_right_logical_px,
            ),
            (
                "reserved_bottom_logical_px",
                self.gaps.reserved_bottom_logical_px,
            ),
            (
                "reserved_left_logical_px",
                self.gaps.reserved_left_logical_px,
            ),
        ] {
            if value > 512 {
                return Err(ConfigError::Validation(format!(
                    "gaps.{name} must be <= 512 px (got {value})"
                )));
            }
        }
        if self.input.bare_win_message.trim().is_empty() {
            return Err(ConfigError::Validation(
                "input.bare_win_message must not be empty".to_owned(),
            ));
        }
        for (label, hex) in [
            (
                "focused_border_hex",
                Some(self.appearance.focused_border_hex.as_str()),
            ),
            (
                "unfocused_border_hex",
                Some(self.appearance.unfocused_border_hex.as_str()),
            ),
            (
                "stacked_focused_border_hex",
                self.appearance.stacked_focused_border_hex.as_deref(),
            ),
            (
                "stacked_unfocused_border_hex",
                self.appearance.stacked_unfocused_border_hex.as_deref(),
            ),
            (
                "light_focused_border_hex",
                self.appearance.light_focused_border_hex.as_deref(),
            ),
            (
                "light_unfocused_border_hex",
                self.appearance.light_unfocused_border_hex.as_deref(),
            ),
            (
                "light_stacked_focused_border_hex",
                self.appearance.light_stacked_focused_border_hex.as_deref(),
            ),
            (
                "light_stacked_unfocused_border_hex",
                self.appearance
                    .light_stacked_unfocused_border_hex
                    .as_deref(),
            ),
            (
                "stack_bar_bg_hex",
                Some(self.appearance.stack_bar_bg_hex.as_str()),
            ),
            (
                "stack_bar_active_bg_hex",
                Some(self.appearance.stack_bar_active_bg_hex.as_str()),
            ),
            (
                "stack_bar_hover_bg_hex",
                Some(self.appearance.stack_bar_hover_bg_hex.as_str()),
            ),
            (
                "stack_bar_text_hex",
                Some(self.appearance.stack_bar_text_hex.as_str()),
            ),
            (
                "stack_bar_active_text_hex",
                self.appearance.stack_bar_active_text_hex.as_deref(),
            ),
            (
                "stack_bar_indicator_hex",
                self.appearance.stack_bar_indicator_hex.as_deref(),
            ),
            (
                "light_stack_bar_bg_hex",
                self.appearance.light_stack_bar_bg_hex.as_deref(),
            ),
            (
                "light_stack_bar_active_bg_hex",
                self.appearance.light_stack_bar_active_bg_hex.as_deref(),
            ),
            (
                "light_stack_bar_hover_bg_hex",
                self.appearance.light_stack_bar_hover_bg_hex.as_deref(),
            ),
            (
                "light_stack_bar_text_hex",
                self.appearance.light_stack_bar_text_hex.as_deref(),
            ),
        ] {
            if let Some(hex) = hex
                && !is_valid_hex_color(hex)
            {
                return Err(ConfigError::Validation(format!(
                    "appearance.{label} must be #RRGGBB (got '{hex}')"
                )));
            }
        }
        if let Some(mb) = self.motion.gpu_memory_budget_mb
            && !(16..=1024).contains(&mb)
        {
            return Err(ConfigError::Validation(format!(
                "motion.gpu_memory_budget_mb must be in 16..=1024 (got {mb})"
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
            ("border_ms", self.motion.border_ms),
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

    /// So many workspaces of a display have a number that something in the file refers to.
    pub fn fixed_workspaces(&self, display: usize) -> usize {
        let profiles = self.workspaces.iter().map(|p| (p.monitor, p.workspace));
        let layouts = self.auto_layouts.iter().map(|r| (r.monitor, r.workspace));
        let routes = self.rules.iter().filter_map(|rule| match rule.action {
            crate::rules::WindowRuleAction::Route { workspace, monitor } => {
                Some((monitor, workspace))
            }
            _ => None,
        });
        profiles
            .chain(layouts)
            .chain(routes)
            .filter(|(monitor, _)| monitor.is_none_or(|m| m == display))
            .map(|(_, workspace)| usize::from(workspace))
            .max()
            .unwrap_or(0)
    }

    pub fn gap_config(&self) -> GapConfig {
        GapConfig {
            inner_logical_px: self.gaps.inner_logical_px,
            outer_logical_px: self.gaps.outer_logical_px,
            reserved_top_logical_px: self.gaps.reserved_top_logical_px,
            reserved_right_logical_px: self.gaps.reserved_right_logical_px,
            reserved_bottom_logical_px: self.gaps.reserved_bottom_logical_px,
            reserved_left_logical_px: self.gaps.reserved_left_logical_px,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_border_hex_resolves_disabled_light_and_stacked_fallbacks() {
        let mut a = AppearanceSection {
            focused_border_hex: "#111111".into(),
            unfocused_border_hex: "#222222".into(),
            stacked_focused_border_hex: Some("#333333".into()),
            stacked_unfocused_border_hex: Some("#444444".into()),
            light_focused_border_hex: Some("#555555".into()),
            light_unfocused_border_hex: Some("#666666".into()),
            light_stacked_focused_border_hex: Some("#777777".into()),
            light_stacked_unfocused_border_hex: None,
            ..Default::default()
        };

        assert_eq!(a.effective_border_hex(true, false, false), Some("#111111"));
        assert_eq!(a.effective_border_hex(false, false, false), Some("#222222"));
        assert_eq!(a.effective_border_hex(true, true, false), Some("#333333"));
        assert_eq!(a.effective_border_hex(false, true, false), Some("#444444"));
        assert_eq!(a.effective_border_hex(true, false, true), Some("#555555"));
        assert_eq!(a.effective_border_hex(false, false, true), Some("#666666"));
        assert_eq!(a.effective_border_hex(true, true, true), Some("#777777"));
        // Falls back to dark stacked unfocused when light stacked unfocused is omitted.
        assert_eq!(a.effective_border_hex(false, true, true), Some("#444444"));

        // Falls back to light normal unfocused when both stacked unfocused colors are omitted.
        a.stacked_unfocused_border_hex = None;
        assert_eq!(a.effective_border_hex(false, true, true), Some("#666666"));

        // Disabling borders turns every variant into None.
        a.borders_enabled = false;
        assert_eq!(a.effective_border_hex(true, false, false), None);
        assert_eq!(a.effective_border_hex(true, true, true), None);
    }

    #[test]
    fn border_radius_and_stack_bar_validation() {
        let mut a = AppearanceSection::default();
        assert_eq!(a.effective_border_radius_logical_px(), 8);
        assert_eq!(a.effective_window_corner_style(), WindowCornerStyle::Round);
        a.border_radius = Some(3);
        assert_eq!(
            a.effective_window_corner_style(),
            WindowCornerStyle::RoundSmall
        );
        a.border_radius = Some(0);
        assert_eq!(a.effective_window_corner_style(), WindowCornerStyle::Square);
        a.border_radius = None;
        a.rounded_corners = false;
        assert_eq!(a.effective_border_radius_logical_px(), 0);
        assert_eq!(a.effective_window_corner_style(), WindowCornerStyle::Square);
        a.border_radius = Some(14);
        assert_eq!(a.effective_border_radius_logical_px(), 14);
        assert_eq!(a.effective_window_corner_style(), WindowCornerStyle::Square);

        let bad_radius = MotionConfig::from_toml_str("[appearance]\nborder_radius = 25");
        assert!(bad_radius.is_err());

        let bad_height = MotionConfig::from_toml_str("[appearance]\nstack_bar_height = 10");
        assert!(bad_height.is_err());

        let bad_light =
            MotionConfig::from_toml_str("[appearance]\nlight_focused_border_hex = \"nope\"");
        assert!(bad_light.is_err());

        let ok = MotionConfig::from_toml_str(
            "[appearance]\nborders_enabled = false\nborder_radius = 10\nstack_bar_height = 30\nlight_focused_border_hex = \"#1e66f5\"\nstacked_focused_border_hex = \"#f9e2af\"\n",
        )
        .unwrap();
        assert!(!ok.appearance.borders_enabled);
        assert_eq!(ok.appearance.border_radius, Some(10));
        assert_eq!(ok.appearance.stack_bar_height, 30);
    }

    #[test]
    fn updates_section_defaults_to_checks_and_rejects_unknown_fields() {
        let default = MotionConfig::from_toml_str("").expect("empty config parses");
        assert!(default.updates.check_on_startup);

        let disabled = MotionConfig::from_toml_str("[updates]\ncheck_on_startup = false")
            .expect("explicit false parses");
        assert!(!disabled.updates.check_on_startup);

        assert!(MotionConfig::from_toml_str("[updates]\nunknown_option = true").is_err());
    }

    #[test]
    fn floating_move_step_percent_defaults_and_validates_bounds() {
        let default = MotionConfig::from_toml_str("").expect("empty config parses");
        assert_eq!(default.input.floating_move_step_percent, 5);

        for valid in [1, 5, 100] {
            let parsed = MotionConfig::from_toml_str(&format!(
                "[input]\nfloating_move_step_percent = {valid}"
            ))
            .expect("valid floating_move_step_percent parses");
            assert_eq!(parsed.input.floating_move_step_percent, valid);
        }

        for invalid in [0, -5, 101] {
            assert!(
                MotionConfig::from_toml_str(&format!(
                    "[input]\nfloating_move_step_percent = {invalid}"
                ))
                .is_err()
            );
        }
    }
}

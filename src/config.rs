use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::displays::GapConfig;
use crate::input::{Bindings, parse_launch_command};
use crate::layout::{
    DEFAULT_INNER_GAP_LOGICAL_PX, DEFAULT_OUTER_GAP_LOGICAL_PX, LOCAL_WORKSPACES,
    MAX_LOCAL_WORKSPACES, Rect, SplitAxis, scale_logical_px,
};
use crate::model::LayoutMode;
use crate::rules::{
    MatcherFields, Patterns, RuleEngine, RuleError, WindowIdentity, WindowRule,
    matches_matcher_fields, validate_matcher_fields,
};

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
    #[serde(default = "default_true")]
    pub focused_border_enabled: bool,
    #[serde(default = "default_true")]
    pub unfocused_border_enabled: bool,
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
    /// Hide windows on inactive workspaces (including minimized windows) from the
    /// Windows taskbar and Alt+Tab while preserving live Overview thumbnails.
    #[serde(default)]
    pub hide_inactive_workspace_windows: bool,
    /// Enable custom click-through drop shadows beneath visible windows.
    #[serde(default)]
    pub shadows_enabled: bool,
    /// Drop shadow blur radius in logical pixels (4..=64, default 18).
    #[serde(default = "default_shadow_radius")]
    pub shadow_radius: u8,
    /// Drop shadow horizontal offset in logical pixels (-32..=32, default 0).
    #[serde(default)]
    pub shadow_offset_x: i8,
    /// Drop shadow vertical offset in logical pixels (-32..=32, default 6).
    #[serde(default = "default_shadow_offset_y")]
    pub shadow_offset_y: i8,
    /// Focused window drop shadow color (`#RRGGBB`, default `#000000`).
    #[serde(default = "default_shadow_hex")]
    pub focused_shadow_hex: String,
    /// Focused window drop shadow opacity percentage (0..=100, default 45).
    #[serde(default = "default_focused_shadow_opacity")]
    pub focused_shadow_opacity: u8,
    /// Unfocused window drop shadow color (`#RRGGBB`, default `#000000`).
    #[serde(default = "default_shadow_hex")]
    pub unfocused_shadow_hex: String,
    /// Unfocused window drop shadow opacity percentage (0..=100, default 25).
    #[serde(default = "default_unfocused_shadow_opacity")]
    pub unfocused_shadow_opacity: u8,
    /// Optional opt-in Windows DWM system backdrop blur applied to managed windows.
    #[serde(default)]
    pub backdrop: BackdropStyle,
    /// Detected live from Windows (`AppsUseLightTheme`). Not read from the file.
    #[serde(skip)]
    pub windows_light_theme: bool,
}

/// Per-event transition animation style for opening, closing, moving, workspace switches, and
/// scratchpad reveals.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationStyle {
    #[default]
    Slide,
    Zoom,
    Fade,
    #[serde(rename = "popin", alias = "pop_in")]
    PopIn,
    None,
}

impl AnimationStyle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slide => "slide",
            Self::Zoom => "zoom",
            Self::Fade => "fade",
            Self::PopIn => "popin",
            Self::None => "none",
        }
    }
}

/// Optional opt-in Windows DWM backdrop blur mode (works best on terminals and alpha-aware apps).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackdropStyle {
    #[default]
    None,
    Mica,
    MicaAlt,
    Acrylic,
    LegacyBlur,
}

impl BackdropStyle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Mica => "mica",
            Self::MicaAlt => "mica_alt",
            Self::Acrylic => "acrylic",
            Self::LegacyBlur => "legacy_blur",
        }
    }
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
    "#0a0e16".to_owned()
}

fn default_stack_bar_active_bg() -> String {
    "#0e131d".to_owned()
}

fn default_stack_bar_hover_bg() -> String {
    "#191d25".to_owned()
}

fn default_stack_bar_text() -> String {
    "#a3acbe".to_owned()
}

const fn default_true() -> bool {
    true
}
const fn default_shadow_radius() -> u8 {
    18
}
const fn default_shadow_offset_y() -> i8 {
    6
}
const fn default_focused_shadow_opacity() -> u8 {
    45
}
const fn default_unfocused_shadow_opacity() -> u8 {
    25
}
fn default_shadow_hex() -> String {
    "#000000".to_owned()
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
        if !self.borders_enabled
            || (highlighted && !self.focused_border_enabled)
            || (!highlighted && !self.unfocused_border_enabled)
        {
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
        let selected = if !stacked {
            base
        } else {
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
            grouped.unwrap_or(base)
        };
        (!is_disabled_border_value(selected)).then_some(selected)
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

    /// True when at least one focused border state is enabled and has a color.
    pub fn has_focused_border(&self) -> bool {
        self.active_border_hex(true, false).is_some()
            || self.active_border_hex(true, true).is_some()
    }

    /// True when at least one border state (focused or unfocused, normal or stacked) is active.
    pub fn has_any_border(&self) -> bool {
        self.has_focused_border()
            || self.active_border_hex(false, false).is_some()
            || self.active_border_hex(false, true).is_some()
    }

    /// Hover highlighting only applies when a focused border color exists; otherwise hovering an
    /// unfocused window would hide its border and invert highlighting onto the focused window.
    pub fn hover_highlight_active(&self) -> bool {
        self.hover_highlight && self.has_focused_border()
    }

    /// Native Windows 11 DWM corner preference so the window's clipped corner matches the
    /// configured border radius instead of leaving an 8 px curved gap behind a sharper border.
    pub fn effective_window_corner_style(&self) -> WindowCornerStyle {
        if !self.rounded_corners {
            return WindowCornerStyle::Square;
        }
        if !self.has_any_border() {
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
            focused_border_enabled: true,
            unfocused_border_enabled: true,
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
            hide_inactive_workspace_windows: false,
            shadows_enabled: false,
            shadow_radius: default_shadow_radius(),
            shadow_offset_x: 0,
            shadow_offset_y: default_shadow_offset_y(),
            focused_shadow_hex: default_shadow_hex(),
            focused_shadow_opacity: default_focused_shadow_opacity(),
            unfocused_shadow_hex: default_shadow_hex(),
            unfocused_shadow_opacity: default_unfocused_shadow_opacity(),
            backdrop: BackdropStyle::None,
            windows_light_theme: false,
        }
    }
}

const fn default_overview_workspace_padding() -> u8 {
    6
}

const fn default_overview_workspace_border_width() -> u8 {
    1
}

fn default_overview_workspace_border_hex() -> String {
    "#ffffff".into()
}

const fn default_overview_workspace_border_opacity() -> u8 {
    28
}

const fn default_overview_background_blur_radius() -> u8 {
    20
}

/// Appearance and layout customization for the live workspace overview.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OverviewSection {
    /// Optional focused window border thickness in overview in screen logical pixels (0..=12).
    /// When omitted (`None`), follows `[appearance].border_width` (1 px when native `0`).
    /// Set `0` to hide the extra focused border ring in overview.
    pub focused_border_width: Option<u8>,
    /// Visual padding around each workspace's visible screen area in screen logical pixels (0..=48).
    pub workspace_padding: u8,
    /// Border thickness around each workspace's visible screen area frame in screen logical pixels
    /// (0..=8). Set `0` to hide the frame border.
    pub workspace_border_width: u8,
    /// Color of the workspace frame border (`#RRGGBB` or `"none"`).
    pub workspace_border_hex: String,
    /// Opacity percentage of the active workspace frame border (0..=100).
    pub workspace_border_opacity: u8,
    /// Blur the dimmed desktop wallpaper behind workspace cards.
    pub background_blur: bool,
    /// Gaussian blur standard deviation in logical pixels for the overview background (0..=64).
    pub background_blur_radius: u8,
    /// Show the configured workspace or tag name beneath each workspace card when set.
    pub show_workspace_names: bool,
}

impl Default for OverviewSection {
    fn default() -> Self {
        Self {
            focused_border_width: None,
            workspace_padding: default_overview_workspace_padding(),
            workspace_border_width: default_overview_workspace_border_width(),
            workspace_border_hex: default_overview_workspace_border_hex(),
            workspace_border_opacity: default_overview_workspace_border_opacity(),
            background_blur: true,
            background_blur_radius: default_overview_background_blur_radius(),
            show_workspace_names: true,
        }
    }
}

impl OverviewSection {
    /// Effective focused window border thickness in overview in screen logical pixels.
    /// `0` disables the extra focused border ring in overview.
    pub const fn effective_focused_border_width_logical_px(
        &self,
        appearance: &AppearanceSection,
    ) -> u8 {
        match self.focused_border_width {
            Some(width) => width,
            None if appearance.border_width == 0 => 1,
            None => appearance.border_width,
        }
    }

    /// Effective workspace frame border hex color, or `None` when disabled via `0` width,
    /// `0` opacity, `"none"`, or empty string.
    pub fn effective_workspace_border_hex(&self) -> Option<&str> {
        if self.workspace_border_width == 0
            || self.workspace_border_opacity == 0
            || is_disabled_border_value(&self.workspace_border_hex)
        {
            return None;
        }
        Some(&self.workspace_border_hex)
    }
}

/// Default master window count for master-stack / center-tile / deck layouts.
pub const DEFAULT_NMASTER: u8 = 1;
/// Default master area percentage (`10..=90`, default `50`).
pub const DEFAULT_MFACT_PERCENT: u8 = 50;
/// Quantization scale for custom CSS cubic-bezier control points (`10_000 = 1.0`).
pub const BEZIER_SCALE: f64 = 10_000.0;

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum Easing {
    #[default]
    EaseOut,
    Balanced,
    Smooth,
    Linear,
    Glide,
    Hyprland,
    /// Custom CSS `cubic-bezier(x1, y1, x2, y2)` quantized to 1/10,000 units.
    /// `x1, x2` are in `0..=10_000` (`0.0..=1.0`); `y1, y2` are in `-20_000..=30_000` (`-2.0..=3.0`).
    Bezier {
        x1: u16,
        y1: i32,
        x2: u16,
        y2: i32,
    },
}

impl Easing {
    /// Builds a validated custom cubic-bezier easing from floating-point control points.
    pub fn bezier(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Self, String> {
        if ![x1, y1, x2, y2].iter().all(|v| v.is_finite()) {
            return Err("cubic-bezier control points must be finite numbers".into());
        }
        if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
            return Err(format!(
                "cubic-bezier x1 and x2 must be in 0.0..=1.0 (got x1={x1}, x2={x2})"
            ));
        }
        if !(-2.0..=3.0).contains(&y1) || !(-2.0..=3.0).contains(&y2) {
            return Err(format!(
                "cubic-bezier y1 and y2 must be in -2.0..=3.0 (got y1={y1}, y2={y2})"
            ));
        }
        Ok(Self::Bezier {
            x1: (x1 * BEZIER_SCALE).round().clamp(0.0, BEZIER_SCALE) as u16,
            y1: (y1 * BEZIER_SCALE)
                .round()
                .clamp(-2.0 * BEZIER_SCALE, 3.0 * BEZIER_SCALE) as i32,
            x2: (x2 * BEZIER_SCALE).round().clamp(0.0, BEZIER_SCALE) as u16,
            y2: (y2 * BEZIER_SCALE)
                .round()
                .clamp(-2.0 * BEZIER_SCALE, 3.0 * BEZIER_SCALE) as i32,
        })
    }

    /// Returns `(x1, y1, x2, y2)` control points if this is a custom `Bezier` curve.
    pub fn bezier_points(self) -> Option<(f64, f64, f64, f64)> {
        match self {
            Self::Bezier { x1, y1, x2, y2 } => Some((
                f64::from(x1) / BEZIER_SCALE,
                f64::from(y1) / BEZIER_SCALE,
                f64::from(x2) / BEZIER_SCALE,
                f64::from(y2) / BEZIER_SCALE,
            )),
            _ => None,
        }
    }

    /// Parses a named preset or CSS `cubic-bezier(x1, y1, x2, y2)` / `bezier(x1, y1, x2, y2)`.
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "ease_out" => return Ok(Self::EaseOut),
            "balanced" => return Ok(Self::Balanced),
            "smooth" => return Ok(Self::Smooth),
            "linear" => return Ok(Self::Linear),
            "glide" => return Ok(Self::Glide),
            "hyprland" => return Ok(Self::Hyprland),
            _ => {}
        }
        let lower = trimmed.to_ascii_lowercase();
        let inner = lower
            .strip_prefix("cubic-bezier(")
            .or_else(|| lower.strip_prefix("cubic_bezier("))
            .or_else(|| lower.strip_prefix("bezier("))
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| {
                format!(
                    "unknown easing {raw:?}; expected ease_out, balanced, smooth, linear, glide, hyprland, or cubic-bezier(x1, y1, x2, y2)"
                )
            })?;
        let parts: Vec<f64> = inner
            .split(',')
            .map(|p| {
                p.trim()
                    .parse::<f64>()
                    .map_err(|_| format!("invalid cubic-bezier number {p:?} in {raw:?}"))
            })
            .collect::<Result<_, _>>()?;
        if parts.len() != 4 {
            return Err(format!(
                "cubic-bezier requires exactly 4 numbers (got {} in {raw:?})",
                parts.len()
            ));
        }
        Self::bezier(parts[0], parts[1], parts[2], parts[3])
    }
}

fn fmt_bezier_coord(scaled: i32) -> String {
    let val = f64::from(scaled) / BEZIER_SCALE;
    let s = format!("{val:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

impl fmt::Display for Easing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EaseOut => f.write_str("ease_out"),
            Self::Balanced => f.write_str("balanced"),
            Self::Smooth => f.write_str("smooth"),
            Self::Linear => f.write_str("linear"),
            Self::Glide => f.write_str("glide"),
            Self::Hyprland => f.write_str("hyprland"),
            Self::Bezier { x1, y1, x2, y2 } => write!(
                f,
                "cubic-bezier({}, {}, {}, {})",
                fmt_bezier_coord(i32::from(x1)),
                fmt_bezier_coord(y1),
                fmt_bezier_coord(i32::from(x2)),
                fmt_bezier_coord(y2),
            ),
        }
    }
}

impl Serialize for Easing {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Easing {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EasingVisitor;

        impl<'de> serde::de::Visitor<'de> for EasingVisitor {
            type Value = Easing;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an easing name, \"cubic-bezier(x1, y1, x2, y2)\", or [x1, y1, x2, y2]")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Easing::parse_str(value).map_err(E::custom)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut vals = Vec::with_capacity(4);
                while let Some(v) = seq.next_element::<f64>()? {
                    vals.push(v);
                }
                if vals.len() != 4 {
                    return Err(serde::de::Error::custom(format!(
                        "cubic-bezier array requires exactly 4 numbers (got {})",
                        vals.len()
                    )));
                }
                Easing::bezier(vals[0], vals[1], vals[2], vals[3]).map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_any(EasingVisitor)
    }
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
    /// Animation style for newly opened windows (`popin`, `slide`, `zoom`, `fade`, `none`).
    pub open_style: AnimationStyle,
    /// Animation style for closing windows using retained GPU surfaces (`none` uses Windows' fade).
    pub close_style: AnimationStyle,
    /// Animation style for window reflows, swaps, and moves (`slide`, `zoom`, `fade`, `popin`, `none`).
    pub move_style: AnimationStyle,
    /// Animation style for workspace switches (`slide`, `fade`, `zoom`, `popin`, `none`).
    pub workspace_style: AnimationStyle,
    /// Animation style for scratchpad and special-workspace toggles (`none`, `popin`, `slide`, `zoom`, `fade`).
    pub scratchpad_style: AnimationStyle,
    /// Starting scale percentage for `zoom` and `popin` styles (`50..=99`, default `87`).
    pub zoom_start_percent: u8,
    pub workspace_switch_ms: u64,
    pub move_and_follow_ms: u64,
    pub monitor_transfer_ms: u64,
    pub open_ms: u64,
    /// Duration in milliseconds for GPU closing animations when `close_style != "none"`.
    pub close_ms: u64,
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
        open_style: AnimationStyle::PopIn,
        close_style: AnimationStyle::None,
        move_style: AnimationStyle::Slide,
        workspace_style: AnimationStyle::Slide,
        scratchpad_style: AnimationStyle::None,
        zoom_start_percent: 87,
        workspace_switch_ms: 165,
        move_and_follow_ms: 145,
        monitor_transfer_ms: 220,
        open_ms: 170,
        close_ms: 140,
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

/// A configurable resize or move size expressed as either a percentage of the usable display
/// span (in basis points, `1..=10_000` for `0.01%..=100%`) or logical pixels scaled by monitor DPI.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SizeAmount {
    /// Percentage of the display usable span in basis points (`1..=10_000` for `0.01%..=100%`).
    Percent(u16),
    /// Logical pixels, scaled at runtime via `scale_logical_px`.
    Pixels(u32),
}

pub const DEFAULT_TILED_RESIZE_PRESETS: [SizeAmount; 3] = [
    SizeAmount::Percent(3_333),
    SizeAmount::Percent(5_000),
    SizeAmount::Percent(6_667),
];

pub const DEFAULT_FLOATING_RESIZE_PRESETS: [SizeAmount; 4] = [
    SizeAmount::Percent(3_333),
    SizeAmount::Percent(5_000),
    SizeAmount::Percent(6_667),
    SizeAmount::Percent(8_333),
];

impl SizeAmount {
    pub const fn is_full_percent(self) -> bool {
        matches!(self, Self::Percent(10_000))
    }

    /// Converts this size amount to physical pixels against `usable_span` at `dpi`.
    pub fn to_px(self, usable_span: i32, dpi: u32) -> i32 {
        match self {
            Self::Percent(bps) => {
                if usable_span <= 0 {
                    0
                } else {
                    ((i64::from(usable_span) * i64::from(bps) + 5_000) / 10_000).max(1) as i32
                }
            }
            Self::Pixels(px) => scale_logical_px(px, dpi).max(1),
        }
    }

    /// Converts this size amount to basis points (`1..=10_000`) of `usable_span` at `dpi`.
    pub fn to_bps(self, usable_span: i32, dpi: u32) -> i32 {
        match self {
            Self::Percent(bps) => i32::from(bps),
            Self::Pixels(px) => {
                if usable_span <= 0 {
                    0
                } else {
                    let phys = scale_logical_px(px, dpi);
                    ((i64::from(phys) * 10_000 + i64::from(usable_span) / 2)
                        / i64::from(usable_span))
                    .clamp(1, 10_000) as i32
                }
            }
        }
    }

    fn from_percent_f64(percent: f64) -> Result<Self, String> {
        if !percent.is_finite() || percent <= 0.0 || percent > 100.0 {
            return Err(format!("percentage must be > 0 and <= 100 (got {percent})"));
        }
        let bps = (percent * 100.0).round() as u32;
        if !(1..=10_000).contains(&bps) {
            return Err(format!(
                "percentage must be between 0.01% and 100% (got {percent})"
            ));
        }
        Ok(Self::Percent(bps as u16))
    }

    /// Parses strings like `"33%"`, `"33.33%"`, or `"400px"` (case-insensitive).
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(num) = trimmed.strip_suffix('%') {
            let val: f64 = num
                .trim()
                .parse()
                .map_err(|_| format!("invalid percentage size {raw:?}"))?;
            return Self::from_percent_f64(val);
        }
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"px") {
            let num = trimmed[..trimmed.len() - 2].trim();
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!(
                    "pixel size must be a positive integer like \"400px\" (got {raw:?})"
                ));
            }
            let px: u32 = num
                .parse()
                .map_err(|_| format!("invalid pixel size {raw:?}"))?;
            if !(1..=10_000).contains(&px) {
                return Err(format!("pixel size must be in 1..=10000 px (got {px}px)"));
            }
            return Ok(Self::Pixels(px));
        }
        Err(format!(
            "expected a percentage (33, 33.33, \"33%\") or pixel size (\"400px\"), got {raw:?}"
        ))
    }

    fn validate_step(self, label: &str, max_bps: u16) -> Result<(), ConfigError> {
        match self {
            Self::Percent(bps) if (1..=max_bps).contains(&bps) => Ok(()),
            Self::Percent(bps) => Err(ConfigError::Validation(format!(
                "{label} percentage must be > 0% and <= {}% (got {}%)",
                f64::from(max_bps) / 100.0,
                f64::from(bps) / 100.0
            ))),
            Self::Pixels(px) if (1..=10_000).contains(&px) => Ok(()),
            Self::Pixels(px) => Err(ConfigError::Validation(format!(
                "{label} pixels must be in 1..=10000 (got {px})"
            ))),
        }
    }
}

impl fmt::Display for SizeAmount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Percent(bps) => {
                if bps % 100 == 0 {
                    write!(f, "{}%", bps / 100)
                } else {
                    let s = format!("{:.2}", f64::from(bps) / 100.0);
                    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
                    write!(f, "{trimmed}%")
                }
            }
            Self::Pixels(px) => write!(f, "{px}px"),
        }
    }
}

impl Serialize for SizeAmount {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SizeAmount {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SizeAmountVisitor;

        impl serde::de::Visitor<'_> for SizeAmountVisitor {
            type Value = SizeAmount;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a percentage number (33, 33.33) or string (\"33%\", \"400px\")")
            }

            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                SizeAmount::from_percent_f64(value as f64).map_err(E::custom)
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                SizeAmount::from_percent_f64(value as f64).map_err(E::custom)
            }

            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
                SizeAmount::from_percent_f64(value).map_err(E::custom)
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                SizeAmount::parse_str(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_any(SizeAmountVisitor)
    }
}

/// Resolved resize and move step/preset configuration used by `WorkspaceModel`.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct SizeConfig {
    pub tiled_resize_step: SizeAmount,
    pub floating_resize_step: SizeAmount,
    pub floating_move_step: SizeAmount,
    pub tiled_resize_presets: Option<Vec<SizeAmount>>,
    pub floating_resize_presets: Option<Vec<SizeAmount>>,
}

impl Default for SizeConfig {
    fn default() -> Self {
        Self {
            tiled_resize_step: SizeAmount::Percent((default_resize_step() as u16) * 100),
            floating_resize_step: SizeAmount::Percent((default_resize_step() as u16) * 100),
            floating_move_step: SizeAmount::Percent((default_floating_move_step() as u16) * 100),
            tiled_resize_presets: None,
            floating_resize_presets: None,
        }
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
    /// Optional resize step for tiled windows (`%` or `px`). Falls back to `resize_step_percent`.
    #[serde(default)]
    pub tiled_resize_step: Option<SizeAmount>,
    /// Optional resize step for floating windows (`%` or `px`). Falls back to `tiled_resize_step`, then `resize_step_percent`.
    #[serde(default)]
    pub floating_resize_step: Option<SizeAmount>,
    /// Optional keyboard move step for floating windows (`%` or `px`). Falls back to `floating_move_step_percent`.
    #[serde(default)]
    pub floating_move_step: Option<SizeAmount>,
    /// Optional ordered preset list for cycling tiled window sizes (`%` or `px`).
    #[serde(default)]
    pub tiled_resize_presets: Option<Vec<SizeAmount>>,
    /// Optional ordered preset list for cycling floating window sizes (`%` or `px`).
    #[serde(default)]
    pub floating_resize_presets: Option<Vec<SizeAmount>>,
    /// Win and a mouse button move and resize windows from anywhere inside them.
    #[serde(default = "default_true")]
    pub drag_with_win: bool,
    /// Alphabet used for EasyMotion jump-label keys (2..=36 unique ASCII alphanumerics).
    #[serde(default = "default_jump_labels")]
    pub jump_labels: String,
    /// Overlay jump labels automatically while Overview (`Win+O`) is open.
    #[serde(default = "default_true")]
    pub overview_jump_labels: bool,
    /// Restrict desktop Jump Mode (`Alt+J`) to windows on the focused monitor only.
    #[serde(default)]
    pub jump_active_monitor_only: bool,
}

impl InputSection {
    pub fn effective_tiled_resize_step(&self) -> SizeAmount {
        self.tiled_resize_step.unwrap_or_else(|| {
            SizeAmount::Percent((self.resize_step_percent.clamp(1, 25) as u16) * 100)
        })
    }

    pub fn effective_floating_resize_step(&self) -> SizeAmount {
        self.floating_resize_step
            .unwrap_or_else(|| self.effective_tiled_resize_step())
    }

    pub fn effective_floating_move_step(&self) -> SizeAmount {
        self.floating_move_step.unwrap_or_else(|| {
            SizeAmount::Percent((self.floating_move_step_percent.clamp(1, 100) as u16) * 100)
        })
    }

    pub fn size_config(&self) -> SizeConfig {
        SizeConfig {
            tiled_resize_step: self.effective_tiled_resize_step(),
            floating_resize_step: self.effective_floating_resize_step(),
            floating_move_step: self.effective_floating_move_step(),
            tiled_resize_presets: self.tiled_resize_presets.clone(),
            floating_resize_presets: self.floating_resize_presets.clone(),
        }
    }
}

fn default_wincast_msg() -> String {
    "Wincast_Toggle".to_owned()
}

pub const DEFAULT_JUMP_LABELS: &str = "asdfghjklqwertyuiop";

fn default_jump_labels() -> String {
    DEFAULT_JUMP_LABELS.to_owned()
}

const fn default_resize_step() -> i32 {
    2
}

const fn default_floating_move_step() -> i32 {
    crate::model::DEFAULT_FLOATING_MOVE_STEP_PERCENT
}

impl InputSection {
    /// Returns the configured bare-Win launcher message, or `None` when disabled
    /// (empty or whitespace-only).
    pub fn effective_bare_win_message(&self) -> Option<&str> {
        let message = self.bare_win_message.trim();
        (!message.is_empty()).then_some(message)
    }

    /// Lowercased, trimmed jump-label alphabet.
    pub fn normalized_jump_labels(&self) -> String {
        self.jump_labels.trim().to_ascii_lowercase()
    }
}

impl Default for InputSection {
    fn default() -> Self {
        Self {
            bare_win_message: default_wincast_msg(),
            route_launcher_to_cursor_monitor: true,
            resize_step_percent: default_resize_step(),
            floating_move_step_percent: default_floating_move_step(),
            tiled_resize_step: None,
            floating_resize_step: None,
            floating_move_step: None,
            tiled_resize_presets: None,
            floating_resize_presets: None,
            drag_with_win: true,
            jump_labels: default_jump_labels(),
            overview_jump_labels: true,
            jump_active_monitor_only: false,
        }
    }
}

/// Filtering and grouping behavior of the live App Switcher.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitcherScope {
    #[default]
    All,
    Monitor,
    Workspace,
    Grouped,
}

const fn default_switcher_max_cards() -> usize {
    7
}

/// Configuration for the custom GNOME-style live App Switcher (`[switcher]`).
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SwitcherSection {
    pub scope: SwitcherScope,
    /// Opt-in: capture `Alt+Tab` / `Alt+Shift+Tab` for MotionWM's switcher instead of Windows.
    pub replace_alt_tab: bool,
    /// Include minimized windows in the switcher list.
    pub show_minimized: bool,
    /// Render live DWM thumbnails inside switcher cards when Hybrid compositor is active.
    pub show_thumbnails: bool,
    /// Maximum number of cards visible at once in the horizontal switcher strip (`3..=12`).
    pub max_visible_cards: usize,
}

impl Default for SwitcherSection {
    fn default() -> Self {
        Self {
            scope: SwitcherScope::All,
            replace_alt_tab: false,
            show_minimized: true,
            show_thumbnails: true,
            max_visible_cards: default_switcher_max_cards(),
        }
    }
}

/// Application-level tray and launch preferences.
#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppSection {
    /// Relaunches MotionWM with administrator privileges so it can manage
    /// and capture shortcuts in elevated windows.
    pub always_run_as_admin: bool,
}

/// Automatic update checks and installs of the tray.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdatesSection {
    /// Checks GitHub Releases when the tray starts and periodically while running.
    pub check_on_startup: bool,
    /// Automatically downloads, verifies, and installs newer releases on installed copies.
    pub auto_install: bool,
}

impl Default for UpdatesSection {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            auto_install: true,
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
    /// dwm / MangoWM-style bitmask tags: view one or multiple tags at once and assign windows
    /// to multiple tags simultaneously, with per-tag layouts and gap overrides.
    Tags,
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
    /// Show clickable stack tabs above the deck stack pane in `deck` / `vertical_deck` layouts.
    #[serde(default = "default_true")]
    pub deck_tabs: bool,
    /// Default number of master windows in master-stack, center-tile, and deck layouts (`1..=8`).
    #[serde(default = "default_nmaster")]
    pub default_nmaster: u8,
    /// Default master pane size percentage (`10..=90`, default `50`).
    #[serde(default = "default_mfact")]
    pub default_mfact: u8,
    /// Insert newly opened tiled windows into the master slot (index 0) instead of after focus.
    #[serde(default)]
    pub new_is_master: bool,
    /// Opt-in terminal swallowing: hide a managed terminal when it spawns a GUI child window.
    #[serde(default)]
    pub swallow_enabled: bool,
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

const fn default_nmaster() -> u8 {
    DEFAULT_NMASTER
}

const fn default_mfact() -> u8 {
    DEFAULT_MFACT_PERCENT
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
    #[serde(default)]
    pub nmaster: Option<u8>,
    #[serde(default)]
    pub mfact: Option<u8>,
    #[serde(default)]
    pub new_is_master: Option<bool>,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagRule {
    pub tag: u8,
    #[serde(default)]
    pub monitor: Option<usize>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub mode: Option<LayoutMode>,
    #[serde(default)]
    pub smart_gaps: Option<bool>,
    #[serde(default)]
    pub scrolling_columns: Option<usize>,
    #[serde(default)]
    pub scrolling_direction: Option<ScrollingDirection>,
    #[serde(default)]
    pub inner_logical_px: Option<u32>,
    #[serde(default)]
    pub outer_logical_px: Option<u32>,
    #[serde(default)]
    pub nmaster: Option<u8>,
    #[serde(default)]
    pub mfact: Option<u8>,
    #[serde(default)]
    pub new_is_master: Option<bool>,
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
            LayoutStyle::Hyprland | LayoutStyle::Tags => self.default_mode,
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
            deck_tabs: true,
            default_nmaster: DEFAULT_NMASTER,
            default_mfact: DEFAULT_MFACT_PERCENT,
            new_is_master: false,
            swallow_enabled: false,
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

/// Settings for the special overlay workspace and scratchpad drawers.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScratchpadSection {
    /// Width of the special overlay workspace (`%` of usable width or `px`).
    pub special_width: SizeAmount,
    /// Height of the special overlay workspace (`%` of usable height or `px`).
    pub special_height: SizeAmount,
    /// Default layout mode inside the special overlay workspace.
    pub special_mode: LayoutMode,
    /// Hide popped-out scratchpads automatically when focus moves to another window.
    pub auto_hide_on_focus_loss: bool,
}

impl Default for ScratchpadSection {
    fn default() -> Self {
        Self {
            special_width: SizeAmount::Percent(8_800),
            special_height: SizeAmount::Percent(8_800),
            special_mode: LayoutMode::EqualColumns,
            auto_hide_on_focus_loss: false,
        }
    }
}

impl ScratchpadSection {
    /// Computes the centered overlay workspace area inside a monitor's usable rect.
    pub fn special_area(&self, usable: Rect, dpi: u32) -> Rect {
        if usable.is_empty() {
            return usable;
        }
        let width = self
            .special_width
            .to_px(usable.width, dpi)
            .clamp(1, usable.width);
        let height = self
            .special_height
            .to_px(usable.height, dpi)
            .clamp(1, usable.height);
        Rect::new(
            usable.x + (usable.width - width) / 2,
            usable.y + (usable.height - height) / 2,
            width,
            height,
        )
    }
}

/// Named scratchpad definition matched by process, class, or title, with optional auto-launch.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchpadRule {
    pub name: String,
    #[serde(flatten)]
    pub patterns: Patterns,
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
    /// Optional native executable command line launched when toggling an absent scratchpad.
    #[serde(default)]
    pub launch: Option<String>,
    #[serde(default)]
    pub width: Option<SizeAmount>,
    #[serde(default)]
    pub height: Option<SizeAmount>,
    #[serde(default = "default_true")]
    pub centered: bool,
    #[serde(default = "default_true")]
    pub topmost: bool,
    #[serde(default)]
    pub auto_hide_on_focus_loss: Option<bool>,
}

impl ScratchpadRule {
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

    pub fn matches(&self, id: &WindowIdentity) -> bool {
        matches_matcher_fields(&self.matcher_fields(), id)
    }

    pub fn launch_parts(&self) -> Option<(String, Vec<String>)> {
        self.launch.as_deref().and_then(parse_launch_command)
    }

    pub fn resolved_rect(&self, usable: Rect, dpi: u32) -> Rect {
        let default_w = (usable.width * 2 / 3).max(320).min(usable.width);
        let default_h = (usable.height * 2 / 3).max(240).min(usable.height);
        let width = self.width.map_or(default_w, |w| {
            w.to_px(usable.width, dpi).clamp(160, usable.width.max(160))
        });
        let height = self.height.map_or(default_h, |h| {
            h.to_px(usable.height, dpi)
                .clamp(120, usable.height.max(120))
        });
        Rect::new(
            usable.x + (usable.width - width).max(0) / 2,
            usable.y + (usable.height - height).max(0) / 2,
            width.min(usable.width.max(1)),
            height.min(usable.height.max(1)),
        )
    }
}

/// Recognized multi-finger touchpad gesture trigger (fingers + direction).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Serialize, Deserialize)]
pub struct GestureTrigger {
    pub fingers: u8,
    pub kind: GestureKind,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GestureKind {
    Left,
    Right,
    Up,
    Down,
    PinchIn,
    PinchOut,
}

impl GestureTrigger {
    /// Parses keys like `"3:left"`, `"4:right"`, `"3:up"`, `"3:down"`, `"3:pinch_in"`, `"4:pinch_out"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let (fingers_str, dir_str) = raw.trim().split_once(':')?;
        let fingers: u8 = fingers_str.trim().parse().ok()?;
        if !(3..=4).contains(&fingers) {
            return None;
        }
        let kind = match dir_str.trim().to_ascii_lowercase().as_str() {
            "left" => GestureKind::Left,
            "right" => GestureKind::Right,
            "up" => GestureKind::Up,
            "down" => GestureKind::Down,
            "pinch_in" | "pinch-in" => GestureKind::PinchIn,
            "pinch_out" | "pinch-out" => GestureKind::PinchOut,
            _ => return None,
        };
        Some(Self { fingers, kind })
    }
}

const fn default_gesture_threshold() -> u8 {
    18
}

const fn default_gesture_cooldown_ms() -> u64 {
    300
}

/// Precision Touchpad multi-finger gesture bindings (`[gestures]`).
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GesturesSection {
    /// Enable Windows Precision Touchpad multi-finger gesture recognition (opt-in).
    pub enabled: bool,
    /// Minimum centroid swipe distance as a percentage of touchpad span (`5..=60`, default `18`).
    pub swipe_threshold_percent: u8,
    /// Cooldown between recognized gestures in milliseconds (`50..=2000`, default `300`).
    pub cooldown_ms: u64,
    /// Mapping from `<3|4>:<left|right|up|down|pinch_in|pinch_out>` to any MotionWM binding command.
    pub bindings: std::collections::BTreeMap<String, String>,
}

impl Default for GesturesSection {
    fn default() -> Self {
        Self {
            enabled: false,
            swipe_threshold_percent: default_gesture_threshold(),
            cooldown_ms: default_gesture_cooldown_ms(),
            bindings: std::collections::BTreeMap::new(),
        }
    }
}

/// Top-level immutable MotionWM configuration loaded from TOML outside the frame loop.
#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionConfig {
    /// Additional TOML config files or globs merged before this file (missing literal paths fail).
    #[serde(default)]
    pub imports: Vec<String>,
    /// Optional TOML config files or globs merged before this file (missing paths are skipped).
    #[serde(default)]
    pub optional_imports: Vec<String>,
    /// Native executable commands launched once when a live MotionWM session starts (never re-run on reload).
    #[serde(default)]
    pub exec_once: Vec<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceProfile>,
    #[serde(default)]
    pub tag_rules: Vec<TagRule>,
    #[serde(default)]
    pub bindings: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub hyprland: StyleSection,
    #[serde(default)]
    pub niri: StyleSection,
    #[serde(default)]
    pub tags: StyleSection,
    #[serde(default)]
    pub modes: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub layout: LayoutSection,
    #[serde(default)]
    pub gaps: GapsSection,
    #[serde(default)]
    pub appearance: AppearanceSection,
    #[serde(default)]
    pub overview: OverviewSection,
    #[serde(default)]
    pub motion: MotionSection,
    #[serde(default)]
    pub input: InputSection,
    #[serde(default)]
    pub gestures: GesturesSection,
    #[serde(default)]
    pub switcher: SwitcherSection,
    #[serde(default)]
    pub scratchpad: ScratchpadSection,
    #[serde(default)]
    pub scratchpads: Vec<ScratchpadRule>,
    #[serde(default)]
    pub bar_compat: BarCompatSection,
    #[serde(default)]
    pub app: AppSection,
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

/// Detailed summary returned by [`MotionConfig::check_file`].
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct ConfigCheckReport {
    pub config: Arc<MotionConfig>,
    pub imported_files: Vec<PathBuf>,
    pub warnings: Vec<String>,
    pub binding_count: usize,
    pub mouse_binding_count: usize,
}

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
        let cfg: MotionConfig =
            toml::from_str(input).map_err(|e| ConfigError::Parse(e.to_string()))?;
        if !cfg.imports.is_empty() || !cfg.optional_imports.is_empty() {
            return Err(ConfigError::Validation(
                "config 'imports' and 'optional_imports' require loading from a file path".into(),
            ));
        }
        Self::new(cfg)
    }

    pub fn from_toml_str_with_base(
        input: &str,
        root_path: &Path,
    ) -> Result<(Self, crate::config_imports::ConfigImportSummary), ConfigError> {
        let (merged, summary) =
            crate::config_imports::load_merged_toml_with_root(root_path, input)?;
        let cfg: MotionConfig = merged
            .try_into()
            .map_err(|e| ConfigError::Parse(format!("{}: {e}", root_path.display())))?;
        Ok((Self::new(cfg)?, summary))
    }

    pub fn load_file_with_report(
        path: &Path,
    ) -> Result<(Self, crate::config_imports::ConfigImportSummary), ConfigError> {
        let (merged, summary) = crate::config_imports::load_merged_toml_file(path)?;
        let cfg: MotionConfig = merged
            .try_into()
            .map_err(|e| ConfigError::Parse(format!("{}: {e}", path.display())))?;
        Ok((Self::new(cfg)?, summary))
    }

    pub fn load_file(path: &Path) -> Result<Self, ConfigError> {
        let (prepared, summary) = Self::load_file_with_report(path)?;
        for warning in &summary.warnings {
            eprintln!("MotionWM config warning: {warning}");
        }
        Ok(prepared)
    }
}

impl MotionConfig {
    pub fn from_toml_str(input: &str) -> Result<Arc<Self>, ConfigError> {
        Ok(PreparedConfig::from_toml_str(input)?.config)
    }

    pub fn load_file(path: &Path) -> Result<Arc<Self>, ConfigError> {
        Ok(PreparedConfig::load_file(path)?.config)
    }

    /// Loads, expands modular imports, validates, and returns a detailed check report.
    pub fn check_file(path: &Path) -> Result<ConfigCheckReport, ConfigError> {
        Self::check_file_with_root(path, path)
    }

    /// Reads TOML from `path`, expands modular imports relative to `root_path` (using `root_path`
    /// as the root identity for self-skipping globs and cycle checks), and validates the result.
    pub fn check_file_with_root(
        path: &Path,
        root_path: &Path,
    ) -> Result<ConfigCheckReport, ConfigError> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Io(format!("{}: {e}", path.display())))?;
        let (prepared, summary) = PreparedConfig::from_toml_str_with_base(&raw, root_path)?;
        Ok(ConfigCheckReport {
            config: prepared.config,
            imported_files: summary.imported_files,
            warnings: summary.warnings,
            binding_count: prepared.bindings.count(),
            mouse_binding_count: prepared.bindings.mouse_count(),
        })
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
        if self.overview.focused_border_width.is_some_and(|w| w > 12) {
            return Err(ConfigError::Validation(
                "overview.focused_border_width must be in 0..=12".into(),
            ));
        }
        if self.overview.workspace_padding > 48 {
            return Err(ConfigError::Validation(format!(
                "overview.workspace_padding must be in 0..=48 (got {})",
                self.overview.workspace_padding
            )));
        }
        if self.overview.workspace_border_width > 8 {
            return Err(ConfigError::Validation(format!(
                "overview.workspace_border_width must be in 0..=8 (got {})",
                self.overview.workspace_border_width
            )));
        }
        if self.overview.workspace_border_opacity > 100 {
            return Err(ConfigError::Validation(format!(
                "overview.workspace_border_opacity must be in 0..=100 (got {})",
                self.overview.workspace_border_opacity
            )));
        }
        if !is_valid_border_hex_or_none(&self.overview.workspace_border_hex) {
            return Err(ConfigError::Validation(format!(
                "overview.workspace_border_hex must be #RRGGBB or \"none\" (got '{}')",
                self.overview.workspace_border_hex
            )));
        }
        if self.overview.background_blur_radius > 64 {
            return Err(ConfigError::Validation(format!(
                "overview.background_blur_radius must be in 0..=64 (got {})",
                self.overview.background_blur_radius
            )));
        }
        if !(18..=48).contains(&self.appearance.stack_bar_height) {
            return Err(ConfigError::Validation(format!(
                "appearance.stack_bar_height must be in 18..=48 (got {})",
                self.appearance.stack_bar_height
            )));
        }
        if !(4..=64).contains(&self.appearance.shadow_radius) {
            return Err(ConfigError::Validation(format!(
                "appearance.shadow_radius must be in 4..=64 (got {})",
                self.appearance.shadow_radius
            )));
        }
        if !(-32..=32).contains(&self.appearance.shadow_offset_x) {
            return Err(ConfigError::Validation(format!(
                "appearance.shadow_offset_x must be in -32..=32 (got {})",
                self.appearance.shadow_offset_x
            )));
        }
        if !(-32..=32).contains(&self.appearance.shadow_offset_y) {
            return Err(ConfigError::Validation(format!(
                "appearance.shadow_offset_y must be in -32..=32 (got {})",
                self.appearance.shadow_offset_y
            )));
        }
        for (label, opacity) in [
            (
                "focused_shadow_opacity",
                self.appearance.focused_shadow_opacity,
            ),
            (
                "unfocused_shadow_opacity",
                self.appearance.unfocused_shadow_opacity,
            ),
        ] {
            if opacity > 100 {
                return Err(ConfigError::Validation(format!(
                    "appearance.{label} must be in 0..=100 (got {opacity})"
                )));
            }
        }
        for (label, hex) in [
            (
                "focused_shadow_hex",
                self.appearance.focused_shadow_hex.as_str(),
            ),
            (
                "unfocused_shadow_hex",
                self.appearance.unfocused_shadow_hex.as_str(),
            ),
        ] {
            if !is_valid_hex_color(hex) {
                return Err(ConfigError::Validation(format!(
                    "appearance.{label} must be #RRGGBB (got '{hex}')"
                )));
            }
        }
        if !(1..=8).contains(&self.layout.default_nmaster) {
            return Err(ConfigError::Validation(format!(
                "layout.default_nmaster must be in 1..=8 (got {})",
                self.layout.default_nmaster
            )));
        }
        if !(10..=90).contains(&self.layout.default_mfact) {
            return Err(ConfigError::Validation(format!(
                "layout.default_mfact must be in 10..=90 (got {})",
                self.layout.default_mfact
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
                || p.nmaster.is_some_and(|n| !(1..=8).contains(&n))
                || p.mfact.is_some_and(|m| !(10..=90).contains(&m))
            {
                return Err(ConfigError::Validation(format!(
                    "invalid or duplicate workspace {}",
                    p.name
                )));
            }
        }
        let mut tag_locations = std::collections::HashSet::new();
        for tr in &self.tag_rules {
            if !tag_locations.insert((tr.monitor, tr.tag))
                || !(1..=self.layout.max_workspaces_per_monitor).contains(&usize::from(tr.tag))
                || tr.scrolling_columns.is_some_and(|n| !(1..=8).contains(&n))
                || tr.inner_logical_px.unwrap_or(0) > 128
                || tr.outer_logical_px.unwrap_or(0) > 128
                || tr.nmaster.is_some_and(|n| !(1..=8).contains(&n))
                || tr.mfact.is_some_and(|m| !(10..=90).contains(&m))
                || tr.name.as_deref().is_some_and(|n| n.trim().is_empty())
            {
                return Err(ConfigError::Validation(format!(
                    "invalid or duplicate tag_rule for tag {}",
                    tr.tag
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
        if let Some(step) = self.input.tiled_resize_step {
            step.validate_step("input.tiled_resize_step", 5_000)?;
        }
        if let Some(step) = self.input.floating_resize_step {
            step.validate_step("input.floating_resize_step", 5_000)?;
        }
        if let Some(step) = self.input.floating_move_step {
            step.validate_step("input.floating_move_step", 10_000)?;
        }
        for (label, list) in [
            (
                "input.tiled_resize_presets",
                &self.input.tiled_resize_presets,
            ),
            (
                "input.floating_resize_presets",
                &self.input.floating_resize_presets,
            ),
        ] {
            if let Some(presets) = list {
                if !(1..=16).contains(&presets.len()) {
                    return Err(ConfigError::Validation(format!(
                        "{label} must have 1..=16 entries (got {})",
                        presets.len()
                    )));
                }
                for item in presets {
                    item.validate_step(label, 10_000)?;
                }
            }
        }
        for (label, amount) in [
            ("scratchpad.special_width", self.scratchpad.special_width),
            ("scratchpad.special_height", self.scratchpad.special_height),
        ] {
            amount.validate_step(label, 10_000)?;
            match amount {
                SizeAmount::Percent(bps) if bps < 1_000 => {
                    return Err(ConfigError::Validation(format!(
                        "{label} must be at least 10%"
                    )));
                }
                SizeAmount::Pixels(px) if px < 100 => {
                    return Err(ConfigError::Validation(format!(
                        "{label} must be at least 100px"
                    )));
                }
                _ => {}
            }
        }
        if self.scratchpads.len() > 64 {
            return Err(ConfigError::Validation(format!(
                "scratchpads supports at most 64 entries (got {})",
                self.scratchpads.len()
            )));
        }
        let mut scratchpad_names = std::collections::HashSet::new();
        for sp in &self.scratchpads {
            if sp.name.is_empty()
                || sp.name.contains(char::is_whitespace)
                || sp.name.eq_ignore_ascii_case("unnamed")
                || !scratchpad_names.insert(sp.name.to_ascii_lowercase())
            {
                return Err(ConfigError::Validation(format!(
                    "invalid or duplicate scratchpad name {:?}",
                    sp.name
                )));
            }
            validate_matcher_fields(&sp.matcher_fields())?;
            if let Some(w) = sp.width {
                w.validate_step("scratchpads.width", 10_000)?;
            }
            if let Some(h) = sp.height {
                h.validate_step("scratchpads.height", 10_000)?;
            }
            if let Some(cmd) = &sp.launch
                && parse_launch_command(cmd).is_none()
            {
                return Err(ConfigError::Validation(format!(
                    "invalid scratchpad launch command for {:?}: must be a single native executable",
                    sp.name
                )));
            }
        }
        if !(3..=12).contains(&self.switcher.max_visible_cards) {
            return Err(ConfigError::Validation(format!(
                "switcher.max_visible_cards must be between 3 and 12 (got {})",
                self.switcher.max_visible_cards
            )));
        }
        let jump_alphabet = self.input.normalized_jump_labels();
        if !(2..=36).contains(&jump_alphabet.len())
            || !jump_alphabet.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err(ConfigError::Validation(format!(
                "input.jump_labels must contain 2..=36 ASCII alphanumeric characters (got {:?})",
                self.input.jump_labels
            )));
        }
        {
            let mut seen_chars = std::collections::HashSet::new();
            for ch in jump_alphabet.chars() {
                if !seen_chars.insert(ch) {
                    return Err(ConfigError::Validation(format!(
                        "input.jump_labels must not contain duplicate character {ch:?}"
                    )));
                }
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
        ] {
            if let Some(hex) = hex
                && !is_valid_border_hex_or_none(hex)
            {
                return Err(ConfigError::Validation(format!(
                    "appearance.{label} must be #RRGGBB or \"none\" (got '{hex}')"
                )));
            }
        }
        for (label, hex) in [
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
        if !(50..=99).contains(&self.motion.zoom_start_percent) {
            return Err(ConfigError::Validation(format!(
                "motion.zoom_start_percent must be in 50..=99 (got {})",
                self.motion.zoom_start_percent
            )));
        }
        for (name, ms) in [
            ("workspace_switch_ms", self.motion.workspace_switch_ms),
            ("move_and_follow_ms", self.motion.move_and_follow_ms),
            ("monitor_transfer_ms", self.motion.monitor_transfer_ms),
            ("open_ms", self.motion.open_ms),
            ("close_ms", self.motion.close_ms),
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
        for cmd in &self.exec_once {
            if parse_launch_command(cmd).is_none() {
                return Err(ConfigError::Validation(format!(
                    "exec_once entry {cmd:?} must be a valid native executable command"
                )));
            }
        }
        if !(5..=60).contains(&self.gestures.swipe_threshold_percent) {
            return Err(ConfigError::Validation(format!(
                "gestures.swipe_threshold_percent must be in 5..=60 (got {})",
                self.gestures.swipe_threshold_percent
            )));
        }
        if !(50..=2_000).contains(&self.gestures.cooldown_ms) {
            return Err(ConfigError::Validation(format!(
                "gestures.cooldown_ms must be in 50..=2000 (got {})",
                self.gestures.cooldown_ms
            )));
        }
        let mut seen_gestures = std::collections::HashSet::new();
        for (raw_key, command) in &self.gestures.bindings {
            let trigger = GestureTrigger::parse(raw_key).ok_or_else(|| {
                ConfigError::Validation(format!(
                    "invalid gesture trigger {raw_key:?}; expected <3|4>:<left|right|up|down|pinch_in|pinch_out>"
                ))
            })?;
            if !seen_gestures.insert(trigger) {
                return Err(ConfigError::Validation(format!(
                    "duplicate gesture binding for {raw_key:?}"
                )));
            }
            if !bindings.can_parse_action(command, self) {
                return Err(ConfigError::Validation(format!(
                    "invalid command {command:?} for gesture {raw_key:?}"
                )));
            }
        }
        for rule in &self.rules {
            if let Some(opacity) = rule.effects.opacity
                && !(10..=100).contains(&opacity)
            {
                return Err(ConfigError::Validation(format!(
                    "rule '{}' opacity must be in 10..=100 (got {opacity})",
                    rule.name
                )));
            }
            if let Some(w) = rule.effects.width {
                w.validate_step(&format!("rules['{}'].width", rule.name), 10_000)?;
            }
            if let Some(h) = rule.effects.height {
                h.validate_step(&format!("rules['{}'].height", rule.name), 10_000)?;
            }
            match rule.action {
                crate::rules::WindowRuleAction::Route { workspace, .. }
                    if !(1..=self.layout.max_workspaces_per_monitor)
                        .contains(&usize::from(workspace)) =>
                {
                    return Err(ConfigError::Validation(format!(
                        "invalid route workspace in {}",
                        rule.name
                    )));
                }
                crate::rules::WindowRuleAction::RouteTags { tags, .. }
                    if usize::from(tags.highest_tag()) > self.layout.max_workspaces_per_monitor =>
                {
                    return Err(ConfigError::Validation(format!(
                        "invalid route_tags tag in {} (exceeds max_workspaces_per_monitor={})",
                        rule.name, self.layout.max_workspaces_per_monitor
                    )));
                }
                _ => {}
            }
        }
        // Validate every user rule cleanly before accepting config swap.
        Ok((self.build_rule_engine()?, bindings))
    }

    /// So many workspaces of a display have a number that something in the file refers to.
    pub fn fixed_workspaces(&self, display: usize) -> usize {
        let profiles = self.workspaces.iter().map(|p| (p.monitor, p.workspace));
        let tag_rules = self.tag_rules.iter().map(|t| (t.monitor, t.tag));
        let layouts = self.auto_layouts.iter().map(|r| (r.monitor, r.workspace));
        let routes = self.rules.iter().filter_map(|rule| match rule.action {
            crate::rules::WindowRuleAction::Route { workspace, monitor } => {
                Some((monitor, workspace))
            }
            crate::rules::WindowRuleAction::RouteTags { tags, monitor } => {
                Some((monitor, tags.highest_tag()))
            }
            _ => None,
        });
        profiles
            .chain(tag_rules)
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

pub(crate) fn is_disabled_border_value(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none")
}

pub(crate) fn is_valid_border_hex_or_none(s: &str) -> bool {
    is_disabled_border_value(s) || is_valid_hex_color(s)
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
    fn per_state_border_toggles_and_none_values() {
        let defaults = MotionConfig::from_toml_str("").unwrap();
        assert!(defaults.appearance.focused_border_enabled);
        assert!(defaults.appearance.unfocused_border_enabled);

        let unfocused_off = MotionConfig::from_toml_str(
            r##"
            [appearance]
            unfocused_border_enabled = false
            focused_border_hex = "#112233"
            unfocused_border_hex = "#445566"
            stacked_focused_border_hex = "#778899"
            stacked_unfocused_border_hex = "#aabbcc"
            light_focused_border_hex = "#ddeeff"
            light_unfocused_border_hex = "#111111"
            light_stacked_unfocused_border_hex = "#222222"
            "##,
        )
        .unwrap();
        let a = &unfocused_off.appearance;
        assert_eq!(a.effective_border_hex(true, false, false), Some("#112233"));
        assert_eq!(a.effective_border_hex(true, true, false), Some("#778899"));
        assert_eq!(a.effective_border_hex(true, false, true), Some("#ddeeff"));
        assert_eq!(a.effective_border_hex(false, false, false), None);
        assert_eq!(a.effective_border_hex(false, true, false), None);
        assert_eq!(a.effective_border_hex(false, false, true), None);
        assert_eq!(a.effective_border_hex(false, true, true), None);

        let focused_off = MotionConfig::from_toml_str(
            r##"
            [appearance]
            focused_border_enabled = false
            focused_border_hex = "#112233"
            unfocused_border_hex = "#445566"
            stacked_focused_border_hex = "#778899"
            stacked_unfocused_border_hex = "#aabbcc"
            "##,
        )
        .unwrap();
        let a = &focused_off.appearance;
        assert_eq!(a.effective_border_hex(true, false, false), None);
        assert_eq!(a.effective_border_hex(true, true, false), None);
        assert_eq!(a.effective_border_hex(true, false, true), None);
        assert_eq!(a.effective_border_hex(false, false, false), Some("#445566"));
        assert_eq!(a.effective_border_hex(false, true, false), Some("#aabbcc"));

        // Explicit "none" (case-insensitive, trimmed) and "" disable without falling back.
        let none_overrides = MotionConfig::from_toml_str(
            r##"
            [appearance]
            focused_border_hex = " NONE "
            unfocused_border_hex = "#222222"
            stacked_unfocused_border_hex = "none"
            light_unfocused_border_hex = ""
            light_stacked_unfocused_border_hex = "   "
            "##,
        )
        .unwrap();
        let a = &none_overrides.appearance;
        assert_eq!(a.effective_border_hex(true, false, false), None);
        assert_eq!(a.effective_border_hex(true, true, false), None);
        assert_eq!(a.effective_border_hex(false, false, false), Some("#222222"));
        // Explicit "none" on stacked unfocused does NOT fall back to unfocused_border_hex.
        assert_eq!(a.effective_border_hex(false, true, false), None);
        // Explicit "" on light unfocused does NOT fall back to dark unfocused_border_hex.
        assert_eq!(a.effective_border_hex(false, false, true), None);
        // Explicit "   " on light stacked unfocused does NOT fall back to dark/normal.
        assert_eq!(a.effective_border_hex(false, true, true), None);

        // Explicit "none" on light_stacked_unfocused overrides a configured dark stacked color.
        let light_stacked_none = MotionConfig::from_toml_str(
            r##"
            [appearance]
            unfocused_border_hex = "#222222"
            stacked_unfocused_border_hex = "#444444"
            light_unfocused_border_hex = "#666666"
            light_stacked_unfocused_border_hex = "None"
            "##,
        )
        .unwrap();
        let a = &light_stacked_none.appearance;
        assert_eq!(a.effective_border_hex(false, true, false), Some("#444444"));
        assert_eq!(a.effective_border_hex(false, true, true), None);

        // Invalid hex strings remain rejected for border fields, and "none" is rejected for bar colors.
        for bad in [
            "[appearance]\nfocused_border_hex = \"#123\"",
            "[appearance]\nunfocused_border_hex = \"red\"",
            "[appearance]\nstacked_unfocused_border_hex = \"#gggggg\"",
            "[appearance]\nstack_bar_bg_hex = \"none\"",
        ] {
            assert!(
                MotionConfig::from_toml_str(bad).is_err(),
                "expected err for {bad}"
            );
        }

        // Corner style treats all-"none" borders the same as disabled toggles, and hover
        // highlighting is disabled when no focused border is active.
        let all_none = MotionConfig::from_toml_str(
            r##"
            [appearance]
            border_radius = 0
            focused_border_hex = "none"
            unfocused_border_hex = ""
            "##,
        )
        .unwrap();
        assert!(!all_none.appearance.has_any_border());
        assert!(!all_none.appearance.hover_highlight_active());
        assert_eq!(
            all_none.appearance.effective_window_corner_style(),
            WindowCornerStyle::Round
        );
        assert!(!focused_off.appearance.hover_highlight_active());
        assert!(unfocused_off.appearance.hover_highlight_active());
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
    fn app_section_defaults_parses_and_rejects_unknown_fields() {
        let default = MotionConfig::from_toml_str("").expect("empty config parses");
        assert!(!default.app.always_run_as_admin);

        let enabled = MotionConfig::from_toml_str("[app]\nalways_run_as_admin = true")
            .expect("explicit true parses");
        assert!(enabled.app.always_run_as_admin);

        let disabled = MotionConfig::from_toml_str("[app]\nalways_run_as_admin = false")
            .expect("explicit false parses");
        assert!(!disabled.app.always_run_as_admin);

        assert!(MotionConfig::from_toml_str("[app]\nunknown_option = true").is_err());
    }

    #[test]
    fn updates_section_defaults_to_checks_and_rejects_unknown_fields() {
        let default = MotionConfig::from_toml_str("").expect("empty config parses");
        assert!(default.updates.check_on_startup);
        assert!(default.updates.auto_install);
        assert!(!default.appearance.hide_inactive_workspace_windows);

        let hide_inactive =
            MotionConfig::from_toml_str("[appearance]\nhide_inactive_workspace_windows = true")
                .expect("hide_inactive_workspace_windows true parses");
        assert!(hide_inactive.appearance.hide_inactive_workspace_windows);

        let disabled = MotionConfig::from_toml_str(
            "[updates]\ncheck_on_startup = false\nauto_install = false",
        )
        .expect("explicit false parses");
        assert!(!disabled.updates.check_on_startup);
        assert!(!disabled.updates.auto_install);

        let notify_only = MotionConfig::from_toml_str("[updates]\nauto_install = false")
            .expect("auto_install false parses");
        assert!(notify_only.updates.check_on_startup);
        assert!(!notify_only.updates.auto_install);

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

    #[test]
    fn size_amount_parses_serializes_and_validates_all_formats() {
        let cfg = MotionConfig::from_toml_str(
            r#"
            [input]
            resize_step_percent = 3
            floating_move_step_percent = 7
            tiled_resize_step = 2.5
            floating_resize_step = "80px"
            floating_move_step = "64PX"
            tiled_resize_presets = [33, "50%", "66.67%", "800px"]
            floating_resize_presets = ["40%", 60, "960px"]
            "#,
        )
        .expect("valid size amounts parse");

        assert_eq!(cfg.input.tiled_resize_step, Some(SizeAmount::Percent(250)));
        assert_eq!(cfg.input.floating_resize_step, Some(SizeAmount::Pixels(80)));
        assert_eq!(cfg.input.floating_move_step, Some(SizeAmount::Pixels(64)));
        assert_eq!(
            cfg.input.tiled_resize_presets.as_deref(),
            Some(
                [
                    SizeAmount::Percent(3_300),
                    SizeAmount::Percent(5_000),
                    SizeAmount::Percent(6_667),
                    SizeAmount::Pixels(800),
                ]
                .as_slice()
            )
        );
        assert_eq!(
            cfg.input.floating_resize_presets.as_deref(),
            Some(
                [
                    SizeAmount::Percent(4_000),
                    SizeAmount::Percent(6_000),
                    SizeAmount::Pixels(960),
                ]
                .as_slice()
            )
        );

        // Display / JSON round-trip preserves unit and precision.
        assert_eq!(SizeAmount::Percent(3_300).to_string(), "33%");
        assert_eq!(SizeAmount::Percent(3_350).to_string(), "33.5%");
        assert_eq!(SizeAmount::Percent(3_333).to_string(), "33.33%");
        assert_eq!(SizeAmount::Pixels(400).to_string(), "400px");
        let serialized = toml::to_string(&cfg.input).expect("input serializes");
        let reparsed: InputSection = toml::from_str(&serialized).expect("input round-trips");
        assert_eq!(reparsed, cfg.input);

        // Backward-compatible fallbacks.
        let legacy = MotionConfig::from_toml_str(
            "[input]\nresize_step_percent = 4\nfloating_move_step_percent = 9",
        )
        .unwrap();
        assert_eq!(
            legacy.input.effective_tiled_resize_step(),
            SizeAmount::Percent(400)
        );
        assert_eq!(
            legacy.input.effective_floating_resize_step(),
            SizeAmount::Percent(400)
        );
        assert_eq!(
            legacy.input.effective_floating_move_step(),
            SizeAmount::Percent(900)
        );

        let tiled_only =
            MotionConfig::from_toml_str("[input]\ntiled_resize_step = \"5%\"").unwrap();
        assert_eq!(
            tiled_only.input.effective_floating_resize_step(),
            SizeAmount::Percent(500)
        );

        // Invalid values and bounds are rejected.
        for bad in [
            r#"tiled_resize_step = 0"#,
            r#"tiled_resize_step = -2"#,
            r#"tiled_resize_step = 51"#,
            r#"tiled_resize_step = "0%""#,
            r#"tiled_resize_step = "51%""#,
            r#"tiled_resize_step = "0px""#,
            r#"tiled_resize_step = "-10px""#,
            r#"tiled_resize_step = "10.5px""#,
            r#"tiled_resize_step = "10001px""#,
            r#"tiled_resize_step = "abc""#,
            r#"tiled_resize_step = "3％""#,
            r#"tiled_resize_step = "1é""#,
            r#"tiled_resize_step = "€""#,
            r#"floating_resize_step = "55%""#,
            r#"floating_move_step = "101%""#,
            r#"tiled_resize_presets = []"#,
            r#"floating_resize_presets = []"#,
            r#"tiled_resize_presets = [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17]"#,
            r#"floating_resize_presets = ["101%"]"#,
            r#"floating_resize_presets = ["0px"]"#,
        ] {
            assert!(
                MotionConfig::from_toml_str(&format!("[input]\n{bad}")).is_err(),
                "expected error for {bad}"
            );
        }
    }

    #[test]
    fn empty_bare_win_message_disables_interception_while_preserving_launcher_routing() {
        let default = MotionConfig::from_toml_str("").expect("default config parses");
        assert_eq!(
            default.input.effective_bare_win_message(),
            Some("Wincast_Toggle")
        );
        assert!(default.input.route_launcher_to_cursor_monitor);

        for raw in ["", "   "] {
            let parsed = MotionConfig::from_toml_str(&format!(
                "[input]\nbare_win_message = \"{raw}\"\nroute_launcher_to_cursor_monitor = true"
            ))
            .expect("empty bare_win_message should be accepted as opt-out");
            assert_eq!(parsed.input.effective_bare_win_message(), None);
            assert!(parsed.input.route_launcher_to_cursor_monitor);
        }
    }
}

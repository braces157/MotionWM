//! GPU-painted live preview canvases and shared display/metadata catalogs.

mod layout;
mod motion;
mod surfaces;

use gpui::{
    Bounds, ColorSpace, Window, linear_color_stop, linear_gradient, point, px, quad, rgb, rgba,
    size,
};
use motionwm::config::{BackdropStyle, Easing};
use motionwm::displays::DisplayInfo;
use motionwm::layout::Rect;
use motionwm::model::LayoutMode;

pub use layout::{layout_hero_canvas, layout_mini_canvas};
pub use motion::{curve_plot_canvas, feel_card_canvas, motion_hero_canvas};
pub use surfaces::{material_card_canvas, surfaces_hero_canvas};

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum MotionEvent {
    Open,
    Close,
    Swap,
    Move,
    Workspace,
    Scratchpad,
    Border,
}

impl MotionEvent {
    pub const ALL: [Self; 7] = [
        Self::Open,
        Self::Close,
        Self::Swap,
        Self::Move,
        Self::Workspace,
        Self::Scratchpad,
        Self::Border,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Close => "Close",
            Self::Swap => "Swap",
            Self::Move => "Move",
            Self::Workspace => "Workspace",
            Self::Scratchpad => "Scratchpad",
            Self::Border => "Focus",
        }
    }
}

pub const ALL_EASINGS: [Easing; 6] = [
    Easing::Hyprland,
    Easing::Balanced,
    Easing::EaseOut,
    Easing::Smooth,
    Easing::Glide,
    Easing::Linear,
];

pub const ALL_BACKDROPS: [BackdropStyle; 5] = [
    BackdropStyle::None,
    BackdropStyle::Mica,
    BackdropStyle::MicaAlt,
    BackdropStyle::Acrylic,
    BackdropStyle::LegacyBlur,
];

pub fn easing_label(e: Easing) -> &'static str {
    match e {
        Easing::Hyprland => "Hyprland",
        Easing::Balanced => "Balanced",
        Easing::EaseOut => "Ease Out",
        Easing::Smooth => "Smooth",
        Easing::Glide => "Glide",
        Easing::Linear => "Linear",
        Easing::Bezier { .. } => "Custom Bezier",
    }
}

pub fn easing_note(e: Easing) -> String {
    match e {
        Easing::Hyprland => "Snappy default".to_owned(),
        Easing::Balanced => "Gentle start".to_owned(),
        Easing::EaseOut => "Classic settle".to_owned(),
        Easing::Smooth => "Soft cubic".to_owned(),
        Easing::Glide => "Cross-fade WS".to_owned(),
        Easing::Linear => "Constant speed".to_owned(),
        Easing::Bezier { .. } => e.to_string(),
    }
}

pub fn layout_mode_label(m: LayoutMode) -> &'static str {
    match m {
        LayoutMode::EqualColumns => "Columns",
        LayoutMode::Rows => "Rows",
        LayoutMode::Grid => "Grid",
        LayoutMode::VerticalStack => "Left stack",
        LayoutMode::HorizontalStack => "Top stack",
        LayoutMode::RightMainVerticalStack => "Right stack",
        LayoutMode::BottomMainHorizontalStack => "Bottom stack",
        LayoutMode::Dwindle => "Dwindle",
        LayoutMode::Scrolling => "Scrolling",
        LayoutMode::Deck => "Deck",
        LayoutMode::CenterTile => "Center tile",
        LayoutMode::Spiral => "Spiral",
        LayoutMode::VerticalDeck => "Vertical deck",
        LayoutMode::VerticalGrid => "Vertical grid",
        LayoutMode::Tgmix => "Tgmix",
        LayoutMode::Monocle => "Monocle",
    }
}

pub fn layout_mode_sub(m: LayoutMode) -> &'static str {
    match m {
        LayoutMode::EqualColumns => "Equal vertical strips",
        LayoutMode::Rows => "Equal horizontal bands",
        LayoutMode::Grid => "Balanced 2×2 matrix",
        LayoutMode::VerticalStack => "Main left, stack right",
        LayoutMode::HorizontalStack => "Main top, row bottom",
        LayoutMode::RightMainVerticalStack => "Main right, stack left",
        LayoutMode::BottomMainHorizontalStack => "Main bottom, row top",
        LayoutMode::Dwindle => "Spiral binary splits",
        LayoutMode::Scrolling => "Niri column strip",
        LayoutMode::Deck => "Main + stacked cards",
        LayoutMode::CenterTile => "Main center, dual stacks",
        LayoutMode::Spiral => "Rotating inward splits",
        LayoutMode::VerticalDeck => "Main top + stacked cards",
        LayoutMode::VerticalGrid => "Column-major matrix",
        LayoutMode::Tgmix => "Stack ≤3, grid for 4+",
        LayoutMode::Monocle => "One full tile",
    }
}

pub fn backdrop_label(b: BackdropStyle) -> &'static str {
    match b {
        BackdropStyle::None => "Solid",
        BackdropStyle::Mica => "Mica",
        BackdropStyle::MicaAlt => "Mica Alt",
        BackdropStyle::Acrylic => "Acrylic",
        BackdropStyle::LegacyBlur => "Frosted",
    }
}

pub fn backdrop_sub(b: BackdropStyle) -> &'static str {
    match b {
        BackdropStyle::None => "No blur",
        BackdropStyle::Mica => "Subtle wallpaper tint",
        BackdropStyle::MicaAlt => "Deeper tabbed tint",
        BackdropStyle::Acrylic => "Rich frosted glass",
        BackdropStyle::LegacyBlur => "Classic DWM blur",
    }
}

/// Returns normalized `(x, y, w, h)` rects inside `[0, 1]` for all 16 MotionWM `LayoutMode`s.
pub fn layout_preview_rects(mode: LayoutMode, single: bool) -> Vec<(f32, f32, f32, f32)> {
    if single {
        return vec![(0.0, 0.0, 1.0, 1.0)];
    }
    match mode {
        LayoutMode::EqualColumns => vec![
            (0.0, 0.0, 1.0 / 3.0, 1.0),
            (1.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
            (2.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
        ],
        LayoutMode::Rows => vec![
            (0.0, 0.0, 1.0, 1.0 / 3.0),
            (0.0, 1.0 / 3.0, 1.0, 1.0 / 3.0),
            (0.0, 2.0 / 3.0, 1.0, 1.0 / 3.0),
        ],
        LayoutMode::Grid => vec![
            (0.0, 0.0, 0.5, 0.5),
            (0.5, 0.0, 0.5, 0.5),
            (0.0, 0.5, 0.5, 0.5),
            (0.5, 0.5, 0.5, 0.5),
        ],
        LayoutMode::VerticalStack => vec![
            (0.0, 0.0, 0.58, 1.0),
            (0.58, 0.0, 0.42, 0.5),
            (0.58, 0.5, 0.42, 0.5),
        ],
        LayoutMode::HorizontalStack => vec![
            (0.0, 0.0, 1.0, 0.56),
            (0.0, 0.56, 0.5, 0.44),
            (0.5, 0.56, 0.5, 0.44),
        ],
        LayoutMode::RightMainVerticalStack => vec![
            (0.42, 0.0, 0.58, 1.0),
            (0.0, 0.0, 0.42, 0.5),
            (0.0, 0.5, 0.42, 0.5),
        ],
        LayoutMode::BottomMainHorizontalStack => vec![
            (0.0, 0.44, 1.0, 0.56),
            (0.0, 0.0, 0.5, 0.44),
            (0.5, 0.0, 0.5, 0.44),
        ],
        LayoutMode::Dwindle => vec![
            (0.0, 0.0, 0.55, 1.0),
            (0.55, 0.0, 0.45, 0.55),
            (0.55, 0.55, 0.25, 0.45),
            (0.80, 0.55, 0.20, 0.45),
        ],
        LayoutMode::Scrolling => vec![
            (0.0, 0.0, 0.44, 1.0),
            (0.44, 0.0, 0.44, 1.0),
            (0.88, 0.0, 0.24, 1.0),
        ],
        LayoutMode::Deck => vec![(0.0, 0.0, 0.56, 1.0), (0.56, 0.0, 0.44, 1.0)],
        LayoutMode::CenterTile => vec![
            (0.25, 0.0, 0.50, 1.0),
            (0.0, 0.0, 0.25, 1.0),
            (0.75, 0.0, 0.25, 0.5),
            (0.75, 0.5, 0.25, 0.5),
        ],
        LayoutMode::Spiral => vec![
            (0.0, 0.0, 0.55, 1.0),
            (0.55, 0.0, 0.45, 0.52),
            (0.775, 0.52, 0.225, 0.48),
            (0.55, 0.76, 0.225, 0.24),
            (0.55, 0.52, 0.225, 0.24),
        ],
        LayoutMode::VerticalDeck => vec![(0.0, 0.0, 1.0, 0.56), (0.0, 0.56, 1.0, 0.44)],
        LayoutMode::VerticalGrid => vec![
            (0.0, 0.0, 0.5, 1.0 / 3.0),
            (0.0, 1.0 / 3.0, 0.5, 1.0 / 3.0),
            (0.0, 2.0 / 3.0, 0.5, 1.0 / 3.0),
            (0.5, 0.0, 0.5, 0.5),
            (0.5, 0.5, 0.5, 0.5),
        ],
        LayoutMode::Tgmix => vec![
            (0.0, 0.0, 1.0 / 3.0, 0.5),
            (1.0 / 3.0, 0.0, 1.0 / 3.0, 0.5),
            (2.0 / 3.0, 0.0, 1.0 / 3.0, 0.5),
            (0.0, 0.5, 0.5, 0.5),
            (0.5, 0.5, 0.5, 0.5),
        ],
        LayoutMode::Monocle => vec![(0.0, 0.0, 1.0, 1.0)],
    }
}

/// Paints the left obsidian split-fade scrim used behind hero banner titles and curve plots.
pub(super) fn paint_hero_scrim(
    window: &mut Window,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    solid_frac: f32,
    fade_frac: f32,
) {
    window.paint_quad(quad(
        Bounds {
            origin: point(px(x0), px(y0)),
            size: size(px(w * solid_frac), px(h)),
        },
        px(0.0),
        rgb(0x08080a),
        px(0.0),
        rgba(0x00000000),
        Default::default(),
    ));
    window.paint_quad(quad(
        Bounds {
            origin: point(px(x0 + w * (solid_frac - 0.01)), px(y0)),
            size: size(px(w * fade_frac), px(h)),
        },
        px(0.0),
        linear_gradient(
            90.0,
            linear_color_stop(rgb(0x08080a), 0.0),
            linear_color_stop(rgba(0x08080a00), 1.0),
        )
        .color_space(ColorSpace::Srgb),
        px(0.0),
        rgba(0x00000000),
        Default::default(),
    ));
}

/// Fallback display geometry when headless or `inspect_displays` returns no monitors.
pub fn fallback_displays() -> Vec<DisplayInfo> {
    vec![
        DisplayInfo {
            device_name: r"\\.\DISPLAY1".to_owned(),
            stable_id: "demo-1".to_owned(),
            friendly_name: "Primary Display".to_owned(),
            is_primary: true,
            monitor_rect: Rect::new(0, 0, 2560, 1440),
            work_rect: Rect::new(0, 0, 2560, 1392),
            dpi_x: 120,
            dpi_y: 120,
            scale_percent: 125,
            refresh_hz: Some(144),
            inner_gap_px: 15,
            outer_gap_px: 10,
            usable_rect_from_work_area: Rect::new(10, 10, 2540, 1372),
            local_workspaces: [1, 2, 3, 4],
        },
        DisplayInfo {
            device_name: r"\\.\DISPLAY2".to_owned(),
            stable_id: "demo-2".to_owned(),
            friendly_name: "Secondary Display".to_owned(),
            is_primary: false,
            monitor_rect: Rect::new(2560, 180, 1920, 1080),
            work_rect: Rect::new(2560, 180, 1920, 1032),
            dpi_x: 96,
            dpi_y: 96,
            scale_percent: 100,
            refresh_hz: Some(165),
            inner_gap_px: 12,
            outer_gap_px: 8,
            usable_rect_from_work_area: Rect::new(2568, 188, 1904, 1016),
            local_workspaces: [5, 6, 7, 8],
        },
    ]
}

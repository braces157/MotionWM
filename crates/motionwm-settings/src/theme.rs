//! Obsidian (dark) and Paper (light) theme tokens and color helpers.

use gpui::{Hsla, ParentElement, Rgba, Styled, div, px, rgb, rgba};

/// Color palette mirroring the Obsidian (dark) and Paper (light) tokens from
/// `motionwm-studio-prototype.html`.
#[derive(Copy, Clone, Debug)]
pub struct Theme {
    pub is_light: bool,
    pub bg: Hsla,
    pub bg_side: Hsla,
    pub bg_card: Hsla,
    pub bg_card_hi: Hsla,
    pub bg_pill: Hsla,
    pub seg_on: Hsla,
    pub line: Hsla,
    pub line_hi: Hsla,
    pub ink: Hsla,
    pub ink_2: Hsla,
    pub ink_3: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub accent_ink: Hsla,
    pub ghost: Hsla,
    pub ghost_soft: Hsla,
    pub ok: Hsla,
    pub ok_soft: Hsla,
    pub err: Hsla,
    pub err_soft: Hsla,
    pub bar_bg: Hsla,
    pub bar_line: Hsla,
    pub frame_corner: Hsla,
    pub frame_fill: Hsla,
    pub brand_anchor: Hsla,
    pub brand_active: Hsla,
    pub switch_off: Hsla,
    pub knob: Hsla,
    pub key_bg: Hsla,
    pub key_border: Hsla,
    pub tick: Hsla,
    pub mono_family: &'static str,
    pub ui_family: &'static str,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            is_light: false,
            bg: rgb(0x111113).into(),
            bg_side: rgb(0x0c0c0e).into(),
            bg_card: rgb(0x18181b).into(),
            bg_card_hi: rgb(0x202024).into(),
            bg_pill: rgb(0x1b1b1e).into(),
            seg_on: rgb(0x2c2c31).into(),
            line: rgba(0xffffff11).into(),
            line_hi: rgba(0xffffff1c).into(),
            ink: rgb(0xededef).into(),
            ink_2: rgb(0xa6a6b0).into(),
            ink_3: rgb(0x85858f).into(),
            accent: rgb(0x4cc2ff).into(),
            accent_soft: rgba(0x4cc2ff24).into(),
            accent_ink: rgb(0x7cd3ff).into(),
            ghost: rgb(0xfbbf24).into(),
            ghost_soft: rgba(0xfbbf241f).into(),
            ok: rgb(0x3dd68c).into(),
            ok_soft: rgba(0x3dd68c1a).into(),
            err: rgb(0xf87171).into(),
            err_soft: rgba(0xf871711f).into(),
            bar_bg: rgba(0x18181be8).into(),
            bar_line: rgba(0xffffff1d).into(),
            frame_corner: rgba(0xffffffc7).into(),
            frame_fill: rgba(0xffffff09).into(),
            brand_anchor: rgb(0xf8fafc).into(),
            brand_active: rgb(0x4cc2ff).into(),
            switch_off: rgb(0x2a2a30).into(),
            knob: rgb(0xf4f4f5).into(),
            key_bg: rgb(0x1d1d22).into(),
            key_border: rgba(0xffffff1a).into(),
            tick: rgba(0xffffff17).into(),
            mono_family: "Cascadia Code",
            ui_family: "Segoe UI",
        }
    }

    pub fn light() -> Self {
        Self {
            is_light: true,
            bg: rgb(0xffffff).into(),
            bg_side: rgb(0xf7f7f8).into(),
            bg_card: rgb(0xffffff).into(),
            bg_card_hi: rgb(0xf3f4f6).into(),
            bg_pill: rgb(0xf0f1f3).into(),
            seg_on: rgb(0xffffff).into(),
            line: rgba(0x00000013).into(),
            line_hi: rgba(0x00000021).into(),
            ink: rgb(0x18181b).into(),
            ink_2: rgb(0x4b4b55).into(),
            ink_3: rgb(0x686872).into(),
            accent: rgb(0x0078d4).into(),
            accent_soft: rgba(0x0078d41a).into(),
            accent_ink: rgb(0x005fa8).into(),
            ghost: rgb(0xb45309).into(),
            ghost_soft: rgba(0xb4530917).into(),
            ok: rgb(0x15803d).into(),
            ok_soft: rgba(0x15803d14).into(),
            err: rgb(0xb91c1c).into(),
            err_soft: rgba(0xb91c1c17).into(),
            bar_bg: rgba(0xffffffeb).into(),
            bar_line: rgba(0x0000001c).into(),
            frame_corner: rgba(0x000000b8).into(),
            frame_fill: rgba(0x00000008).into(),
            brand_anchor: rgb(0x0f172a).into(),
            brand_active: rgb(0x0078d4).into(),
            switch_off: rgb(0xd4d4d8).into(),
            knob: rgb(0xffffff).into(),
            key_bg: rgb(0xf4f4f6).into(),
            key_border: rgba(0x0000001a).into(),
            tick: rgba(0x00000021).into(),
            mono_family: "Cascadia Code",
            ui_family: "Segoe UI",
        }
    }

    pub fn for_mode(is_light: bool) -> Self {
        if is_light {
            Self::light()
        } else {
            Self::dark()
        }
    }
}

/// Parses `#RRGGBB` into an `Hsla` color, returning `None` if malformed.
pub fn parse_hex_color(hex: &str) -> Option<Hsla> {
    let trimmed = hex.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let r = u8::from_str_radix(&trimmed[1..3], 16).ok()?;
    let g = u8::from_str_radix(&trimmed[3..5], 16).ok()?;
    let b = u8::from_str_radix(&trimmed[5..7], 16).ok()?;
    Some(
        Rgba {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: 1.0,
        }
        .into(),
    )
}

pub fn with_alpha(mut color: Hsla, alpha: f32) -> Hsla {
    color.a = alpha.clamp(0.0, 1.0);
    color
}

/// Draws the signature corner-bracket focus frame (`nav-ind`) with animated corner length.
pub fn corner_frame_sized(t: &Theme, corner_len: f32, opacity: f32) -> gpui::Div {
    let l = px(corner_len.clamp(5.0, 18.0));
    let w = px(1.5);
    let c = with_alpha(t.frame_corner, t.frame_corner.a * opacity.clamp(0.0, 1.0));
    let base = div()
        .absolute()
        .inset_0()
        .rounded(px(3.0))
        .bg(with_alpha(
            t.frame_fill,
            t.frame_fill.a * opacity.clamp(0.0, 1.0),
        ))
        .border_1()
        .border_color(with_alpha(c, 0.07));
    base
        // Top-left
        .child(div().absolute().top_0().left_0().w(l).h(w).bg(c))
        .child(div().absolute().top_0().left_0().w(w).h(l).bg(c))
        // Top-right
        .child(div().absolute().top_0().right_0().w(l).h(w).bg(c))
        .child(div().absolute().top_0().right_0().w(w).h(l).bg(c))
        // Bottom-left
        .child(div().absolute().bottom_0().left_0().w(l).h(w).bg(c))
        .child(div().absolute().bottom_0().left_0().w(w).h(l).bg(c))
        // Bottom-right
        .child(div().absolute().bottom_0().right_0().w(l).h(w).bg(c))
        .child(div().absolute().bottom_0().right_0().w(w).h(l).bg(c))
}

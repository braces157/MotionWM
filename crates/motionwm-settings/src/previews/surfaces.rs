//! Live animated Surfaces hero preview and backdrop material thumbnail cards.

use gpui::{
    Bounds, Canvas, ColorSpace, Hsla, canvas, linear_color_stop, linear_gradient, point, px, quad,
    rgb, rgba, size,
};
use motionwm::config::BackdropStyle;

use super::paint_hero_scrim;
use crate::anim::{lerp_f32, lerp_hsla};
use crate::theme::{parse_hex_color, with_alpha};

#[allow(clippy::too_many_arguments)]
pub fn surfaces_hero_canvas(
    backdrop: BackdropStyle,
    focused_border_hex: Option<&str>,
    unfocused_border_hex: Option<&str>,
    border_width: f32,
    radius: f32,
    focused_opacity: f32,
    unfocused_opacity: f32,
    shadows_enabled: bool,
    shadow_offset_x: i8,
    shadow_offset_y: i8,
    focused_shadow_opacity: f32,
    unfocused_shadow_opacity: f32,
    stack_tabs: bool,
    hide_title_bars: bool,
    focus_left_blend: f32,
) -> Canvas<()> {
    let f_col = focused_border_hex.and_then(parse_hex_color);
    let u_col = unfocused_border_hex.and_then(parse_hex_color);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);

            window.paint_quad(quad(
                bounds,
                px(0.0),
                linear_gradient(
                    130.0,
                    linear_color_stop(rgb(0x0b1020), 0.0),
                    linear_color_stop(rgb(0x16294b), 1.0),
                )
                .color_space(ColorSpace::Oklab),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(x0 + w * 0.42), px(y0 + 10.0)),
                    size: size(px(190.0), px(150.0)),
                },
                px(99.0),
                rgba(0x4cc2ff2c),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(x0 + w * 0.68), px(y0 + h * 0.32)),
                    size: size(px(210.0), px(150.0)),
                },
                px(99.0),
                rgba(0xceb8f830),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));

            let tint_base: Hsla = match backdrop {
                BackdropStyle::None => rgb(0x16171d).into(),
                BackdropStyle::Mica => rgb(0x1e2230).into(),
                BackdropStyle::MicaAlt => rgb(0x1a1d28).into(),
                BackdropStyle::Acrylic => rgb(0x232d42).into(),
                BackdropStyle::LegacyBlur => rgb(0x262936).into(),
            };

            let sx = x0 + w * 0.34;
            let sw = w * 0.61;
            let gap = 14.0;
            let ww = (sw - gap) * 0.5;
            let wh = h - 54.0;
            let wy = y0 + 27.0;

            for i in 0..2 {
                let focus_amt = if i == 0 {
                    focus_left_blend
                } else {
                    1.0 - focus_left_blend
                };
                let wx = sx + i as f32 * (ww + gap);
                let op = lerp_f32(unfocused_opacity, focused_opacity, focus_amt) / 100.0;
                let sh_op = lerp_f32(unfocused_shadow_opacity, focused_shadow_opacity, focus_amt);
                if shadows_enabled && sh_op > 0.5 {
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(
                                px(wx + shadow_offset_x as f32 * 0.7),
                                px(wy + shadow_offset_y as f32 * 0.7),
                            ),
                            size: size(px(ww), px(wh)),
                        },
                        px(radius),
                        with_alpha(rgb(0x000000).into(), (sh_op / 100.0) * 0.75),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                }
                let f_eff = f_col.unwrap_or_else(|| rgba(0x00000000).into());
                let u_eff = u_col.unwrap_or_else(|| rgba(0x00000000).into());
                let border_col = lerp_hsla(u_eff, f_eff, focus_amt);
                let bw = if (f_col.is_none() && u_col.is_none()) || border_col.a < 0.01 {
                    0.0
                } else if border_width < 0.5 {
                    lerp_f32(1.0, 1.5, focus_amt)
                } else {
                    border_width.min(6.0)
                };
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(wx), px(wy)),
                        size: size(px(ww), px(wh)),
                    },
                    px(radius),
                    with_alpha(
                        tint_base,
                        op * if backdrop == BackdropStyle::None {
                            0.96
                        } else {
                            0.80
                        },
                    ),
                    px(bw),
                    border_col,
                    Default::default(),
                ));
                if stack_tabs && i == 1 {
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(wx + 6.0), px(wy + 6.0)),
                            size: size(px(ww - 12.0), px(20.0)),
                        },
                        px(5.0),
                        rgba(0x0a0e16ff),
                        px(1.0),
                        rgba(0x242f45ff),
                        Default::default(),
                    ));
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(wx + 8.0), px(wy + 8.0)),
                            size: size(px((ww - 16.0) * 0.45), px(16.0)),
                        },
                        px(4.0),
                        rgba(0x0e131dff),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                } else if !hide_title_bars {
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(wx + 12.0), px(wy + 12.0)),
                            size: size(px(64.0), px(5.0)),
                        },
                        px(2.5),
                        rgba(0xffffff44),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                }
            }

            paint_hero_scrim(window, x0, y0, w, h, 0.29, 0.12);
        },
    )
}

pub fn material_card_canvas(b: BackdropStyle, _active: bool) -> Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);

            window.paint_quad(quad(
                bounds,
                px(0.0),
                linear_gradient(
                    135.0,
                    linear_color_stop(rgb(0x0e182e), 0.0),
                    linear_color_stop(rgb(0x281e46), 1.0),
                )
                .color_space(ColorSpace::Oklab),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(x0 + w * 0.18), px(y0 + 4.0)),
                    size: size(px(w * 0.56), px(h * 0.72)),
                },
                px(99.0),
                rgba(0x4cc2ff50),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));
            let (tint, op) = match b {
                BackdropStyle::None => (rgb(0x18181b), 0.98),
                BackdropStyle::Mica => (rgb(0x1d2332), 0.74),
                BackdropStyle::MicaAlt => (rgb(0x151924), 0.68),
                BackdropStyle::Acrylic => (rgb(0x222c44), 0.52),
                BackdropStyle::LegacyBlur => (rgb(0x282d3d), 0.58),
            };
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(x0 + 10.0), px(y0 + 10.0)),
                    size: size(px((w - 20.0).max(8.0)), px((h - 20.0).max(8.0))),
                },
                px(6.0),
                with_alpha(tint.into(), op),
                px(1.0),
                rgba(0xffffff28),
                Default::default(),
            ));
        },
    )
}

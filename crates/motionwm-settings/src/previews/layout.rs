//! Live animated Layout wireframe hero (with fading amber calipers) and mini cards.

use gpui::{Bounds, Canvas, Hsla, canvas, point, px, quad, rgb, rgba, size};
use motionwm::model::LayoutMode;

use super::{layout_preview_rects, paint_hero_scrim};
use crate::theme::{Theme, parse_hex_color, with_alpha};

#[allow(clippy::too_many_arguments)]
pub fn layout_hero_canvas(
    rects: Vec<(f32, f32, f32, f32)>,
    mode: LayoutMode,
    inner_px: f32,
    outer_px: f32,
    smart_gaps: bool,
    single_window: bool,
    vertical: bool,
    deck_tabs: bool,
    caliper_alpha: f32,
    accent_hex: &str,
) -> Canvas<()> {
    let accent = parse_hex_color(accent_hex).unwrap_or_else(|| rgb(0xceb8f8).into());
    let amber: Hsla = rgb(0xfbbf24).into();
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
                rgb(0x08080a),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));

            let area_x = x0 + w * 0.34;
            let area_w = w * 0.62;
            let mon_h = h - 38.0;
            let mon_w = if vertical {
                (mon_h * 9.0 / 16.0).min(area_w)
            } else {
                (mon_h * 16.0 / 9.0).min(area_w)
            };
            let mx = area_x + (area_w - mon_w) * 0.5;
            let my = y0 + (h - mon_h) * 0.5 - 4.0;
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(mx), px(my)),
                    size: size(px(mon_w), px(mon_h)),
                },
                px(8.0),
                rgb(0x101218),
                px(1.2),
                rgba(0xffffff22),
                Default::default(),
            ));

            let eff_outer = if single_window && smart_gaps {
                0.0
            } else {
                (outer_px * 0.45).clamp(0.0, 26.0)
            };
            let eff_inner = if single_window && smart_gaps {
                0.0
            } else {
                (inner_px * 0.45).clamp(0.0, 24.0)
            };
            let (ux, uy) = (mx + eff_outer, my + eff_outer);
            let uw = (mon_w - eff_outer * 2.0).max(20.0);
            let uh = (mon_h - eff_outer * 2.0).max(20.0);
            let half_in = eff_inner * 0.5;

            for (i, (rx, ry, rw, rh)) in rects.into_iter().enumerate() {
                if rw <= 0.02 || rh <= 0.02 {
                    continue;
                }
                // Apply inner gaps only on shared interior edges, never around outer display edges.
                let pad_l = if rx <= 0.001 { 0.0 } else { half_in };
                let pad_t = if ry <= 0.001 { 0.0 } else { half_in };
                let pad_r = if rx + rw >= 0.999 { 0.0 } else { half_in };
                let pad_b = if ry + rh >= 0.999 { 0.0 } else { half_in };
                let tx = ux + rx * uw + pad_l;
                let ty = uy + ry * uh + pad_t;
                let tw = (rw * uw - pad_l - pad_r).max(2.0);
                let th = (rh * uh - pad_t - pad_b).max(2.0);
                let clipped_w = tw.min((mx + mon_w - eff_outer - tx).max(0.0));
                if clipped_w < 3.0 {
                    continue;
                }
                let focused = i == 0;
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(tx), px(ty)),
                        size: size(px(clipped_w), th.into()),
                    },
                    px(5.0),
                    if focused {
                        with_alpha(accent, 0.14)
                    } else {
                        rgba(0xffffff0a).into()
                    },
                    px(if focused { 1.4 } else { 1.0 }),
                    if focused {
                        accent
                    } else {
                        rgba(0xffffff1c).into()
                    },
                    Default::default(),
                ));
                if mode == LayoutMode::Deck && deck_tabs && i == 1 && clipped_w > 54.0 {
                    for tab in 0..3 {
                        window.paint_quad(quad(
                            Bounds {
                                origin: point(px(tx + 4.0 + tab as f32 * 24.0), px(ty + 4.0)),
                                size: size(px(20.0), px(8.0)),
                            },
                            px(2.5),
                            if tab == 0 {
                                with_alpha(accent, 0.55)
                            } else {
                                rgba(0xffffff18).into()
                            },
                            px(0.0),
                            rgba(0x00000000),
                            Default::default(),
                        ));
                    }
                }
            }

            let c_alpha = (0.35 + caliper_alpha * 0.65).clamp(0.0, 1.0);
            if eff_outer >= 2.0 {
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(mx + 1.0), px(my + mon_h * 0.5 - 1.0)),
                        size: size(px(eff_outer - 2.0), px(2.0)),
                    },
                    px(0.0),
                    with_alpha(amber, c_alpha),
                    px(0.0),
                    rgba(0x00000000),
                    Default::default(),
                ));
            }
            if eff_inner >= 2.0 && !single_window {
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(mx + mon_w * 0.5 - eff_inner * 0.5), px(my + 10.0)),
                        size: size(px(eff_inner), px(2.0)),
                    },
                    px(0.0),
                    with_alpha(amber, c_alpha),
                    px(0.0),
                    rgba(0x00000000),
                    Default::default(),
                ));
            }

            paint_hero_scrim(window, x0, y0, w, h, 0.30, 0.12);
        },
    )
}

pub fn layout_mini_canvas(mode: LayoutMode, active: bool, t: &Theme) -> Canvas<()> {
    let accent = t.accent;
    let base_fg = t.ink_2;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let x0 = f32::from(bounds.origin.x) + 6.0;
            let y0 = f32::from(bounds.origin.y) + 6.0;
            let w = (f32::from(bounds.size.width) - 12.0).max(8.0);
            let h = (f32::from(bounds.size.height) - 12.0).max(8.0);
            let gap = 3.0;
            for (i, (rx, ry, rw, rh)) in layout_preview_rects(mode, false).into_iter().enumerate() {
                let tx = x0 + rx * w + gap * 0.5;
                let ty = y0 + ry * h + gap * 0.5;
                let tw = (rw * w - gap).min((x0 + w - tx).max(0.0)).max(2.0);
                let th = (rh * h - gap).max(2.0);
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(tx), px(ty)),
                        size: size(px(tw), px(th)),
                    },
                    px(3.0),
                    if active && i == 0 {
                        with_alpha(accent, 0.35)
                    } else {
                        with_alpha(base_fg, 0.14)
                    },
                    px(1.0),
                    if active && i == 0 {
                        accent
                    } else {
                        with_alpha(base_fg, 0.28)
                    },
                    Default::default(),
                ));
            }
        },
    )
}

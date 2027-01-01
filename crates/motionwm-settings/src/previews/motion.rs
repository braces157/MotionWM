//! Motion hero stage (using real `motionwm::timeline::Pose`), curve oscilloscope, and feel cards.

use gpui::{
    App, Bounds, Canvas, ColorSpace, ContentMask, DispatchPhase, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Window, canvas, linear_color_stop,
    linear_gradient, point, px, quad, rgb, rgba, size,
};
use motionwm::config::{AnimationStyle, Easing};
use motionwm::layout::Rect;
use motionwm::timeline::Pose;

use super::{MotionEvent, paint_hero_scrim};
use crate::anim::{lerp_f32, lerp_hsla};
use crate::theme::{Theme, parse_hex_color, with_alpha};

fn frect_to_rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(
        x.round() as i32,
        y.round() as i32,
        w.round().max(1.0) as i32,
        h.round().max(1.0) as i32,
    )
}

fn enter_pose_real(
    target: Rect,
    area: Rect,
    style: AnimationStyle,
    zoom_start_percent: u8,
    from_top_edge: bool,
    progress: f64,
) -> Pose {
    match Pose::enter_for_style(target, area, style, zoom_start_percent, from_top_edge) {
        Some(start) => Pose::interpolate(start, Pose::opaque(target), progress),
        None => Pose::opaque(target),
    }
}

fn exit_pose_real(
    target: Rect,
    area: Rect,
    style: AnimationStyle,
    zoom_start_percent: u8,
    to_top_edge: bool,
    progress: f64,
) -> Pose {
    match Pose::exit_for_style(target, area, style, zoom_start_percent, to_top_edge) {
        Some(end) => Pose::interpolate(Pose::opaque(target), end, progress),
        None => Pose::new(target, 0),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn motion_hero_canvas(
    event: MotionEvent,
    enabled: bool,
    duration_ms: u64,
    easing: Easing,
    ghost_curve: Option<Easing>,
    style: AnimationStyle,
    zoom_start_percent: u8,
    progress_t: f64,
    focused_hex: &str,
    unfocused_hex: &str,
    border_width: u8,
    focused_opacity: u8,
    unfocused_opacity: u8,
) -> Canvas<()> {
    let f_col = parse_hex_color(focused_hex).unwrap_or_else(|| rgb(0xceb8f8).into());
    let u_col = parse_hex_color(unfocused_hex).unwrap_or_else(|| rgb(0x47434f).into());
    let cyan: Hsla = rgb(0x4cc2ff).into();
    let indigo: Hsla = rgb(0x5263ff).into();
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
            window.paint_quad(quad(
                Bounds {
                    origin: point(px(x0 + w * 0.24), px(y0)),
                    size: size(px(w * 0.76), px(h)),
                },
                px(0.0),
                linear_gradient(
                    135.0,
                    linear_color_stop(with_alpha(cyan, 0.14), 0.0),
                    linear_color_stop(with_alpha(indigo, 0.22), 1.0),
                )
                .color_space(ColorSpace::Oklab),
                px(0.0),
                rgba(0x00000000),
                Default::default(),
            ));

            let drift = (progress_t as f32) * 0.55;
            for (amp, phase, alpha, col) in [
                (24.0f32, 0.0f32, 0.24f32, cyan),
                (18.0f32, 1.3f32, 0.18f32, f_col),
                (13.0f32, 2.5f32, 0.14f32, indigo),
            ] {
                let mut pb = PathBuilder::stroke(px(1.8));
                for i in 0..=40 {
                    let u = i as f32 / 40.0;
                    let px_x = x0 + w * (0.28 + u * 0.74);
                    let px_y =
                        y0 + h * 0.56 + (u * 5.2 + phase + drift).sin() * amp - (u - 0.5) * 26.0;
                    if i == 0 {
                        pb.move_to(point(px(px_x), px(px_y)));
                    } else {
                        pb.line_to(point(px(px_x), px(px_y)));
                    }
                }
                if let Ok(path) = pb.build() {
                    window.paint_path(path, with_alpha(col, alpha));
                }
            }

            let sx = x0 + w * 0.39;
            let sy = y0 + 18.0;
            let sw = (w * 0.58).max(150.0);
            let sh = (h - 66.0).max(90.0);
            let area = frect_to_rect(sx, sy, sw, sh);

            let live = enabled && duration_ms > 0;
            let p = if live {
                easing.sample(progress_t.clamp(0.0, 1.0))
            } else {
                1.0
            };
            let p_ghost = live
                .then(|| ghost_curve.map(|g| g.sample(progress_t.clamp(0.0, 1.0))))
                .flatten();
            let f_op = (focused_opacity.clamp(10, 100) as f32) / 100.0;
            let u_op = (unfocused_opacity.clamp(10, 100) as f32) / 100.0;
            let bw_foc = if border_width == 0 {
                1.6
            } else {
                border_width.min(6) as f32
            };

            let paint_tile = |window: &mut Window,
                              r: Rect,
                              alpha: f32,
                              focused: bool,
                              border_override: Option<Hsla>,
                              ghost: bool,
                              accent_bar: f32| {
                let a = alpha.clamp(0.0, 1.0);
                if a <= 0.01 || r.width < 4 || r.height < 4 {
                    return;
                }
                let (rx, ry, rw, rh) = (r.x as f32, r.y as f32, r.width as f32, r.height as f32);
                let wb = Bounds {
                    origin: point(px(rx), px(ry)),
                    size: size(px(rw), px(rh)),
                };
                if ghost {
                    window.paint_quad(quad(
                        wb,
                        px(8.0),
                        with_alpha(amber, a * 0.08),
                        px(1.4),
                        with_alpha(amber, a * 0.85),
                        Default::default(),
                    ));
                    return;
                }
                let bcol = border_override.unwrap_or(if focused {
                    f_col
                } else {
                    with_alpha(u_col, 0.9)
                });
                window.paint_quad(quad(
                    wb,
                    px(8.0),
                    with_alpha(rgb(0x13151b).into(), a * if focused { 0.90 } else { 0.78 }),
                    px(if focused { bw_foc } else { 1.0 }),
                    with_alpha(bcol, a),
                    Default::default(),
                ));
                if rh > 24.0 {
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(rx + 1.0), px(ry + 19.0)),
                            size: size(px((rw - 2.0).max(0.0)), px(1.0)),
                        },
                        px(0.0),
                        with_alpha(rgb(0xffffff).into(), a * 0.07),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(rx + 9.0), px(ry + 7.0)),
                            size: size(px(5.0), px(5.0)),
                        },
                        px(99.0),
                        with_alpha(
                            if focused { f_col } else { rgb(0xffffff).into() },
                            a * if focused { 0.9 } else { 0.28 },
                        ),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(rx + 18.0), px(ry + 7.5)),
                            size: size(px((rw * accent_bar).clamp(16.0, 62.0)), px(4.0)),
                        },
                        px(2.0),
                        with_alpha(rgb(0xffffff).into(), a * if focused { 0.50 } else { 0.22 }),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                }
                for row in 0..3 {
                    let ly = ry + 28.0 + row as f32 * 11.0;
                    if ly + 5.0 > ry + rh - 8.0 {
                        break;
                    }
                    let lw = rw * (0.68 - row as f32 * 0.16);
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(rx + 10.0), px(ly)),
                            size: size(px(lw.max(10.0)), px(3.5)),
                        },
                        px(1.8),
                        with_alpha(rgb(0xffffff).into(), a * if focused { 0.14 } else { 0.08 }),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                }
            };

            let gap = 10.0f32;
            let lw = (sw - gap) * 0.5;
            let rw = sw - gap - lw;
            let hh = (sh - gap) * 0.5;
            let slot_l = frect_to_rect(sx, sy, lw, sh);
            let slot_rf = frect_to_rect(sx + lw + gap, sy, rw, sh);
            let slot_rt = frect_to_rect(sx + lw + gap, sy, rw, hh);
            let slot_rb = frect_to_rect(sx + lw + gap, sy + hh + gap, rw, hh);

            window.with_content_mask(
                Some(ContentMask {
                    bounds: Bounds {
                        origin: point(px(sx - 8.0), px(y0)),
                        size: size(px(sw + 18.0), px(h - 44.0)),
                    },
                }),
                |window| match event {
                    MotionEvent::Open => {
                        paint_tile(window, slot_l, u_op, false, None, false, 0.28);
                        let browser =
                            Pose::interpolate(Pose::opaque(slot_rf), Pose::opaque(slot_rt), p);
                        paint_tile(window, browser.rect, u_op, false, None, false, 0.34);
                        if let Some(pg) = p_ghost
                            && progress_t < 0.99
                        {
                            let gp = enter_pose_real(
                                slot_rb,
                                area,
                                style,
                                zoom_start_percent,
                                false,
                                pg,
                            );
                            paint_tile(
                                window,
                                gp.rect,
                                (gp.alpha as f32 / 255.0).max(0.28),
                                true,
                                None,
                                true,
                                0.36,
                            );
                        }
                        let np =
                            enter_pose_real(slot_rb, area, style, zoom_start_percent, false, p);
                        paint_tile(
                            window,
                            np.rect,
                            (np.alpha as f32 / 255.0) * f_op,
                            true,
                            None,
                            false,
                            0.38,
                        );
                    }
                    MotionEvent::Close => {
                        paint_tile(window, slot_l, u_op, false, None, false, 0.28);
                        let browser =
                            Pose::interpolate(Pose::opaque(slot_rt), Pose::opaque(slot_rf), p);
                        paint_tile(window, browser.rect, f_op, true, None, false, 0.34);
                        if let Some(pg) = p_ghost
                            && progress_t < 0.99
                        {
                            let gp =
                                exit_pose_real(slot_rb, area, style, zoom_start_percent, false, pg);
                            paint_tile(
                                window,
                                gp.rect,
                                gp.alpha as f32 / 255.0,
                                false,
                                None,
                                true,
                                0.36,
                            );
                        }
                        let ep = exit_pose_real(slot_rb, area, style, zoom_start_percent, false, p);
                        paint_tile(
                            window,
                            ep.rect,
                            (ep.alpha as f32 / 255.0) * u_op,
                            false,
                            None,
                            false,
                            0.38,
                        );
                    }
                    MotionEvent::Swap => {
                        let move_pose = |before, after, prog| match style {
                            AnimationStyle::Slide => {
                                Pose::interpolate(Pose::opaque(before), Pose::opaque(after), prog)
                            }
                            AnimationStyle::None => Pose::opaque(after),
                            AnimationStyle::Fade => {
                                Pose::interpolate(Pose::new(after, 0), Pose::opaque(after), prog)
                            }
                            AnimationStyle::Zoom => Pose::interpolate(
                                Pose::scaled_from_center(after, zoom_start_percent, 255),
                                Pose::opaque(after),
                                prog,
                            ),
                            AnimationStyle::PopIn => Pose::interpolate(
                                Pose::scaled_from_center(after, zoom_start_percent, 0),
                                Pose::opaque(after),
                                prog,
                            ),
                        };
                        if let Some(pg) = p_ghost
                            && progress_t < 0.99
                            && style != AnimationStyle::None
                        {
                            let gp = move_pose(slot_l, slot_rf, pg);
                            paint_tile(
                                window,
                                gp.rect,
                                (gp.alpha as f32 / 255.0) * 0.85,
                                true,
                                None,
                                true,
                                0.38,
                            );
                        }
                        let b = move_pose(slot_rf, slot_l, p);
                        let a = move_pose(slot_l, slot_rf, p);
                        paint_tile(
                            window,
                            b.rect,
                            (b.alpha as f32 / 255.0) * u_op,
                            false,
                            None,
                            false,
                            0.34,
                        );
                        paint_tile(
                            window,
                            a.rect,
                            (a.alpha as f32 / 255.0) * f_op,
                            true,
                            None,
                            false,
                            0.38,
                        );
                    }
                    MotionEvent::Move => {
                        let move_pose = |before, after, prog| match style {
                            AnimationStyle::Slide => {
                                Pose::interpolate(Pose::opaque(before), Pose::opaque(after), prog)
                            }
                            AnimationStyle::None => Pose::opaque(after),
                            AnimationStyle::Fade => {
                                Pose::interpolate(Pose::new(after, 0), Pose::opaque(after), prog)
                            }
                            AnimationStyle::Zoom => Pose::interpolate(
                                Pose::scaled_from_center(after, zoom_start_percent, 255),
                                Pose::opaque(after),
                                prog,
                            ),
                            AnimationStyle::PopIn => Pose::interpolate(
                                Pose::scaled_from_center(after, zoom_start_percent, 0),
                                Pose::opaque(after),
                                prog,
                            ),
                        };
                        let narrow_l = frect_to_rect(sx, sy, sw * 0.36, sh);
                        let wide_r = frect_to_rect(sx + sw * 0.36 + gap, sy, sw * 0.64 - gap, sh);
                        if let Some(pg) = p_ghost
                            && progress_t < 0.99
                            && style != AnimationStyle::None
                        {
                            let gp = move_pose(slot_rf, wide_r, pg);
                            paint_tile(
                                window,
                                gp.rect,
                                (gp.alpha as f32 / 255.0) * 0.85,
                                true,
                                None,
                                true,
                                0.38,
                            );
                        }
                        let l_pose = move_pose(slot_l, narrow_l, p);
                        let r_pose = move_pose(slot_rf, wide_r, p);
                        paint_tile(
                            window,
                            l_pose.rect,
                            (l_pose.alpha as f32 / 255.0) * u_op,
                            false,
                            None,
                            false,
                            0.30,
                        );
                        paint_tile(
                            window,
                            r_pose.rect,
                            (r_pose.alpha as f32 / 255.0) * f_op,
                            true,
                            None,
                            false,
                            0.38,
                        );
                    }
                    MotionEvent::Workspace => {
                        // Match `src/timeline/mod.rs::workspace_style`: legacy `glide` overrides `slide` to `fade`.
                        let eff_style = if style == AnimationStyle::Slide && easing == Easing::Glide
                        {
                            AnimationStyle::Fade
                        } else {
                            style
                        };
                        let fade_only = eff_style == AnimationStyle::Fade;
                        let snap = eff_style == AnimationStyle::None;
                        let pf = if snap { 1.0 } else { p as f32 };
                        let span = sw + 24.0;
                        let dx_out = if eff_style == AnimationStyle::Slide {
                            -span * pf
                        } else {
                            0.0
                        };
                        let dx_in = if eff_style == AnimationStyle::Slide {
                            span * (1.0 - pf)
                        } else {
                            0.0
                        };
                        let a_out = if snap {
                            0.0
                        } else if fade_only
                            || matches!(eff_style, AnimationStyle::Zoom | AnimationStyle::PopIn)
                        {
                            1.0 - pf
                        } else {
                            0.90
                        };
                        let a_in = if snap {
                            1.0
                        } else if fade_only || eff_style == AnimationStyle::PopIn {
                            pf
                        } else {
                            1.0
                        };
                        let ws_rect = |base: motionwm::layout::Rect, dx: f32, is_out: bool| {
                            if matches!(eff_style, AnimationStyle::Zoom | AnimationStyle::PopIn)
                                && !snap
                            {
                                let start_p = if is_out {
                                    Pose::opaque(base)
                                } else {
                                    Pose::scaled_from_center(base, zoom_start_percent, 0)
                                };
                                let end_p = if is_out {
                                    Pose::scaled_from_center(base, zoom_start_percent, 0)
                                } else {
                                    Pose::opaque(base)
                                };
                                Pose::interpolate(start_p, end_p, pf as f64).rect
                            } else {
                                Pose::opaque(base).shifted(dx.round() as i32, 0).rect
                            }
                        };
                        if let Some(pg) = p_ghost
                            && progress_t < 0.99
                            && eff_style == AnimationStyle::Slide
                        {
                            let g_dx = (span * (1.0 - pg as f32)).round() as i32;
                            paint_tile(
                                window,
                                Pose::opaque(slot_l).shifted(g_dx, 0).rect,
                                0.82,
                                true,
                                None,
                                true,
                                0.32,
                            );
                        }
                        if a_out > 0.01 {
                            paint_tile(
                                window,
                                ws_rect(slot_l, dx_out, true),
                                a_out * u_op,
                                false,
                                None,
                                false,
                                0.28,
                            );
                            paint_tile(
                                window,
                                ws_rect(slot_rf, dx_out, true),
                                a_out * u_op,
                                false,
                                None,
                                false,
                                0.34,
                            );
                        }
                        paint_tile(
                            window,
                            ws_rect(slot_l, dx_in, false),
                            a_in * f_op,
                            true,
                            None,
                            false,
                            0.36,
                        );
                        paint_tile(
                            window,
                            ws_rect(slot_rt, dx_in, false),
                            a_in * u_op,
                            false,
                            None,
                            false,
                            0.28,
                        );
                        paint_tile(
                            window,
                            ws_rect(slot_rb, dx_in, false),
                            a_in * u_op,
                            false,
                            None,
                            false,
                            0.28,
                        );
                    }
                    MotionEvent::Scratchpad => {
                        paint_tile(window, slot_l, 0.45 * u_op, false, None, false, 0.28);
                        paint_tile(window, slot_rf, 0.45 * u_op, false, None, false, 0.34);
                        let pt =
                            frect_to_rect(sx + sw * 0.12, sy + sh * 0.08, sw * 0.76, sh * 0.84);
                        if let Some(pg) = p_ghost
                            && progress_t < 0.99
                        {
                            let gp = enter_pose_real(pt, area, style, zoom_start_percent, true, pg);
                            paint_tile(
                                window,
                                gp.rect,
                                (gp.alpha as f32 / 255.0).max(0.28),
                                true,
                                None,
                                true,
                                0.40,
                            );
                        }
                        let sp = enter_pose_real(pt, area, style, zoom_start_percent, true, p);
                        paint_tile(
                            window,
                            sp.rect,
                            (sp.alpha as f32 / 255.0) * f_op,
                            true,
                            None,
                            false,
                            0.40,
                        );
                    }
                    MotionEvent::Border => {
                        let pf = if live {
                            Easing::Hyprland.sample(progress_t.clamp(0.0, 1.0)) as f32
                        } else {
                            1.0
                        };
                        paint_tile(
                            window,
                            slot_l,
                            lerp_f32(f_op, u_op, pf),
                            true,
                            Some(lerp_hsla(f_col, u_col, pf)),
                            false,
                            0.30,
                        );
                        paint_tile(
                            window,
                            slot_rf,
                            lerp_f32(u_op, f_op, pf),
                            true,
                            Some(lerp_hsla(u_col, f_col, pf)),
                            false,
                            0.36,
                        );
                    }
                },
            );

            paint_hero_scrim(window, x0, y0, w, h, 0.365, 0.12);
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn curve_plot_canvas(
    easing: Easing,
    ghost: Option<Easing>,
    progress_t: f64,
    accent: Hsla,
    show_grid: bool,
    scrubbing: bool,
    on_scrub_state: Option<impl Fn(bool, &mut Window, &mut App) + Clone + 'static>,
    on_scrub: Option<impl Fn(f64, &mut Window, &mut App) + Clone + 'static>,
) -> Canvas<()> {
    let amber: Hsla = rgb(0xfbbf24).into();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let (pad_x, pad_y) = (5.0, 6.0);
            let pw = (w - pad_x * 2.0).max(1.0);
            let ph = (h - pad_y * 2.0).max(1.0);

            if show_grid {
                for i in 0..=4 {
                    let gx = x0 + pad_x + pw * (i as f32 / 4.0);
                    let gy = y0 + pad_y + ph * (i as f32 / 4.0);
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(gx), px(y0 + pad_y)),
                            size: size(px(1.0), px(ph)),
                        },
                        px(0.0),
                        rgba(0xffffff12),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(x0 + pad_x), px(gy)),
                            size: size(px(pw), px(1.0)),
                        },
                        px(0.0),
                        rgba(0xffffff12),
                        px(0.0),
                        rgba(0x00000000),
                        Default::default(),
                    ));
                }
            }

            let mut diag = PathBuilder::stroke(px(1.0));
            diag.move_to(point(px(x0 + pad_x), px(y0 + pad_y + ph)));
            diag.line_to(point(px(x0 + pad_x + pw), px(y0 + pad_y)));
            if let Ok(path) = diag.build() {
                window.paint_path(path, rgba(0xffffff1a));
            }

            if let Some(g) = ghost {
                let mut gpb = PathBuilder::stroke(px(1.5));
                for i in 0..=48 {
                    let t = i as f64 / 48.0;
                    let pt = point(
                        px(x0 + pad_x + pw * t as f32),
                        px(y0 + pad_y + ph * (1.0 - g.sample(t) as f32)),
                    );
                    if i == 0 {
                        gpb.move_to(pt);
                    } else {
                        gpb.line_to(pt);
                    }
                }
                if let Ok(path) = gpb.build() {
                    window.paint_path(path, with_alpha(amber, 0.78));
                }
            }

            let mut base_pb = PathBuilder::stroke(px(1.5));
            for i in 0..=56 {
                let t = i as f64 / 56.0;
                let pt = point(
                    px(x0 + pad_x + pw * t as f32),
                    px(y0 + pad_y + ph * (1.0 - easing.sample(t) as f32)),
                );
                if i == 0 {
                    base_pb.move_to(pt);
                } else {
                    base_pb.line_to(pt);
                }
            }
            if let Ok(path) = base_pb.build() {
                window.paint_path(path, rgba(0xffffff32));
            }

            let pt = progress_t.clamp(0.0, 1.0);
            let play_x = x0 + pad_x + pw * pt as f32;
            let clip_w = if show_grid { (play_x - x0).max(0.0) } else { w };
            window.with_content_mask(
                Some(ContentMask {
                    bounds: Bounds {
                        origin: point(px(x0), px(y0)),
                        size: size(px(clip_w), px(h)),
                    },
                }),
                |window| {
                    if show_grid {
                        let mut fill_pb = PathBuilder::fill();
                        fill_pb.move_to(point(px(x0 + pad_x), px(y0 + pad_y + ph)));
                        for i in 0..=56 {
                            let t = i as f64 / 56.0;
                            fill_pb.line_to(point(
                                px(x0 + pad_x + pw * t as f32),
                                px(y0 + pad_y + ph * (1.0 - easing.sample(t) as f32)),
                            ));
                        }
                        fill_pb.line_to(point(px(x0 + pad_x + pw), px(y0 + pad_y + ph)));
                        fill_pb.close();
                        if let Ok(path) = fill_pb.build() {
                            window.paint_path(
                                path,
                                linear_gradient(
                                    180.0,
                                    linear_color_stop(with_alpha(accent, 0.24), 0.0),
                                    linear_color_stop(with_alpha(accent, 0.0), 1.0),
                                )
                                .color_space(ColorSpace::Srgb),
                            );
                        }
                    }

                    let mut glow = PathBuilder::stroke(px(5.0));
                    let mut main_pb = PathBuilder::stroke(px(2.1));
                    for i in 0..=56 {
                        let t = i as f64 / 56.0;
                        let p = point(
                            px(x0 + pad_x + pw * t as f32),
                            px(y0 + pad_y + ph * (1.0 - easing.sample(t) as f32)),
                        );
                        if i == 0 {
                            glow.move_to(p);
                            main_pb.move_to(p);
                        } else {
                            glow.line_to(p);
                            main_pb.line_to(p);
                        }
                    }
                    if let Ok(path) = glow.build() {
                        window.paint_path(path, with_alpha(accent, 0.24));
                    }
                    if let Ok(path) = main_pb.build() {
                        window.paint_path(path, accent);
                    }
                },
            );

            if show_grid {
                let dy = y0 + pad_y + ph * (1.0 - easing.sample(pt) as f32);
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(play_x - 0.5), px(dy)),
                        size: size(px(1.0), px((y0 + pad_y + ph - dy).max(0.0))),
                    },
                    px(0.0),
                    rgba(0xffffff60),
                    px(0.0),
                    rgba(0x00000000),
                    Default::default(),
                ));
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(play_x - 4.0), px(dy - 4.0)),
                        size: size(px(8.0), px(8.0)),
                    },
                    px(99.0),
                    rgb(0xffffff),
                    px(1.6),
                    accent,
                    Default::default(),
                ));
            }

            if let (Some(st_cb), Some(val_cb)) = (on_scrub_state.clone(), on_scrub.clone()) {
                let map_t = move |mx: Pixels| -> f64 {
                    ((f32::from(mx) - (x0 + pad_x)) / pw).clamp(0.0, 1.0) as f64
                };
                let st_d = st_cb.clone();
                let v_d = val_cb.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && ev.button == MouseButton::Left
                        && bounds.contains(&ev.position)
                    {
                        st_d(true, window, cx);
                        v_d(map_t(ev.position.x), window, cx);
                    }
                });
                if scrubbing {
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            val_cb(map_t(ev.position.x), window, cx);
                        }
                    });
                    window.on_mouse_event(move |_ev: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            st_cb(false, window, cx);
                        }
                    });
                }
            }
        },
    )
}

pub fn feel_card_canvas(easing: Easing, enabled: bool, t: &Theme) -> Canvas<()> {
    let accent = t.accent;
    let card_fg: Hsla = if t.is_light {
        rgb(0x18181b).into()
    } else {
        rgb(0xededef).into()
    };
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let (box_w, box_h) = (w * 0.34, h * 0.56);
            let (start_x, end_x) = (x0 + 14.0, x0 + w - box_w - 14.0);
            let cy = y0 + (h - box_h) * 0.5;

            if !enabled {
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(end_x), px(cy)),
                        size: size(px(box_w), px(box_h)),
                    },
                    px(6.0),
                    with_alpha(accent, 0.16),
                    px(1.4),
                    accent,
                    Default::default(),
                ));
                return;
            }
            for step in [0.18f64, 0.42, 0.68, 1.0] {
                let gx = start_x + (end_x - start_x) * easing.sample(step) as f32;
                let alpha = (step as f32) * (step as f32);
                let col = if step >= 0.99 { accent } else { card_fg };
                window.paint_quad(quad(
                    Bounds {
                        origin: point(px(gx), px(cy)),
                        size: size(px(box_w), px(box_h)),
                    },
                    px(6.0),
                    with_alpha(col, alpha * 0.18),
                    px(if step >= 0.99 { 1.4 } else { 1.0 }),
                    with_alpha(col, alpha * 0.65),
                    Default::default(),
                ));
            }
        },
    )
}

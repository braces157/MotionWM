//! Surfaces tab: live backdrop/border/shadow hero, 5 DWM materials, core controls, and drawers.

mod drawers;

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgb, rgba,
};
use motionwm::config::BackdropStyle;

use crate::app::SettingsApp;
use crate::form::{hero_shell, hex_color_row, slider_row, toggle_row};
use crate::previews::{
    ALL_BACKDROPS, backdrop_label, backdrop_sub, material_card_canvas, surfaces_hero_canvas,
};
use crate::theme::{Theme, parse_hex_color, with_alpha};
use crate::widgets::{
    BannerKind, btn_primary, helper_bar, page_head, quiet_list, sec_head, sec_note,
};

const QUICK_SWATCHES: [(&str, &str); 6] = [
    ("#ceb8f8", "Lavender (Default)"),
    ("#4CC2FF", "Sky"),
    ("#0078D4", "Windows Blue"),
    ("#34D399", "Mint"),
    ("#FBBF24", "Amber"),
    ("#FB7185", "Rose"),
];

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let cfg = app.store.config.clone();
    let a = &cfg.appearance;

    let mut swatches = div().flex().flex_row().items_center().gap(px(7.0));
    for (idx, &(hex, _)) in QUICK_SWATCHES.iter().enumerate() {
        let active = a.focused_border_hex.eq_ignore_ascii_case(hex);
        let e_sw = ent.clone();
        swatches = swatches.child(
            div()
                .id(("sw-dot", idx))
                .size(px(20.0))
                .rounded(px(99.0))
                .bg(parse_hex_color(hex).unwrap_or(t.accent))
                .border_2()
                .border_color(if active {
                    t.ink
                } else {
                    rgba(0xffffff28).into()
                })
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    e_sw.update(cx, |this, cx| {
                        this.store.config.appearance.focused_border_hex = hex.to_owned();
                        cx.notify();
                    });
                }),
        );
    }

    let radius = a.effective_border_radius_logical_px();
    let now = Instant::now();
    let target_sh_op = if a.shadows_enabled {
        a.focused_shadow_opacity as f32
    } else {
        0.0
    };
    app.surface_anim.sync(
        app.surf_focused_left,
        if cfg.motion.enabled {
            cfg.motion.border_ms
        } else {
            0
        },
        a.focused_opacity,
        a.unfocused_opacity,
        radius,
        a.border_width,
        target_sh_op,
        now,
    );
    let anim_sh_op = app.surface_anim.shadow_op_tw.sample(now);

    let e_hero = ent.clone();
    let hero_meta = format!(
        "{} · {} px radius · {}% / {}%",
        if a.border_width == 0 {
            "Native border".to_owned()
        } else {
            format!("{} px border", a.border_width)
        },
        radius,
        a.focused_opacity,
        a.unfocused_opacity
    );
    let hero = hero_shell(212.0, t)
        .id("surf-hero")
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            e_hero.update(cx, |this, cx| {
                this.surf_focused_left = !this.surf_focused_left;
                cx.notify();
            });
        })
        .child(
            surfaces_hero_canvas(
                a.backdrop,
                a.effective_border_hex(true, false, false),
                a.effective_border_hex(false, false, false),
                app.surface_anim.border_w_tw.sample(now),
                app.surface_anim.radius_tw.sample(now),
                app.surface_anim.f_op_tw.sample(now),
                app.surface_anim.u_op_tw.sample(now),
                a.shadows_enabled || anim_sh_op > 0.5,
                a.shadow_offset_x,
                a.shadow_offset_y,
                anim_sh_op,
                if a.shadows_enabled {
                    a.unfocused_shadow_opacity as f32
                } else {
                    0.0
                },
                a.stack_tabs,
                a.hide_title_bars,
                app.surface_anim.focus_tw.sample(now),
            )
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .top(px(18.0))
                .bottom(px(56.0))
                .left(px(20.0))
                .w(px(210.0))
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(0xffffff))
                                .child(backdrop_label(a.backdrop)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgba(0xffffffa0))
                                .child(hero_meta),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgba(0xffffff8a))
                        .child("Click preview to move focus between windows."),
                ),
        );

    let mut mat_grid = div().flex().flex_row().gap(px(10.0)).w_full();
    for (idx, &b) in ALL_BACKDROPS.iter().enumerate() {
        let active = a.backdrop == b;
        let e_b = ent.clone();
        mat_grid = mat_grid.child(
            div()
                .id(("mat-card", idx))
                .flex_1()
                .min_w_0()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(if active {
                    with_alpha(t.accent, if t.is_light { 0.08 } else { 0.11 })
                } else {
                    t.bg_card
                })
                .border_1()
                .border_color(if active { t.accent } else { t.line_hi })
                .flex()
                .flex_col()
                .gap(px(6.0))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    e_b.update(cx, |this, cx| {
                        this.store.config.appearance.backdrop = b;
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .w_full()
                        .h(px(48.0))
                        .rounded(px(6.0))
                        .overflow_hidden()
                        .child(material_card_canvas(b, active).size_full()),
                )
                .child(
                    div()
                        .text_size(px(12.2))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(backdrop_label(b)),
                )
                .child(
                    div()
                        .text_size(px(10.8))
                        .text_color(t.ink_3)
                        .child(backdrop_sub(b)),
                ),
        );
    }

    let show_glass_tip =
        a.backdrop != BackdropStyle::None && a.focused_opacity == 100 && a.unfocused_opacity == 100;
    let e_glass = ent;
    let glass_banner = show_glass_tip.then(|| {
        helper_bar(
            BannerKind::Info,
            format!(
                "Windows are solid right now (100% opacity). Lower opacity to actually see {} blur through them.",
                backdrop_label(a.backdrop)
            ),
            Some(
                btn_primary("try-glass", "Try glass look (92% / 80%)", true, t, move |_, cx| {
                    e_glass.update(cx, |this, cx| {
                        this.store.config.appearance.focused_opacity = 92;
                        this.store.config.appearance.unfocused_opacity = 80;
                        cx.notify();
                    });
                })
                .into_any_element(),
            ),
            t,
        )
    });

    let f_hex = hex_color_row(
        app,
        "s-fhex",
        "Focused border color",
        "Repo default is Lavender (#ceb8f8)",
        a.focused_border_hex.clone(),
        "#ceb8f8",
        t,
        window,
        cx,
        |s, v| s.focused_border_hex = v,
    );
    let u_hex = hex_color_row(
        app,
        "s-uhex",
        "Unfocused border color",
        "Default is muted plum-gray (#47434f)",
        a.unfocused_border_hex.clone(),
        "#47434f",
        t,
        window,
        cx,
        |s, v| s.unfocused_border_hex = v,
    );

    let core = quiet_list(
        vec![
            toggle_row(
                app,
                "s-be",
                "Show window borders",
                "Turn off to disable all custom and accent borders",
                a.borders_enabled,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.borders_enabled =
                        !this.store.config.appearance.borders_enabled;
                },
            ),
            toggle_row(
                app,
                "s-fbe",
                "Focused window border",
                "Highlight the window you are actively using",
                a.focused_border_enabled,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.focused_border_enabled =
                        !this.store.config.appearance.focused_border_enabled;
                },
            ),
            f_hex,
            toggle_row(
                app,
                "s-ube",
                "Unfocused window borders",
                "Subtle outline on background windows",
                a.unfocused_border_enabled,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.unfocused_border_enabled =
                        !this.store.config.appearance.unfocused_border_enabled;
                },
            ),
            u_hex,
            slider_row(
                app,
                "s-bw",
                "Border thickness",
                "0 keeps native Windows border; 1–12 draws crisp custom borders",
                a.border_width as f64,
                0.0,
                12.0,
                1.0,
                "px",
                156.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.appearance.border_width = v.round() as u8;
                },
            ),
            toggle_row(
                app,
                "s-rc",
                "Rounded window corners",
                "Matches Windows 11 rounded corners instead of sharp squares",
                a.rounded_corners,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.rounded_corners =
                        !this.store.config.appearance.rounded_corners;
                },
            ),
            toggle_row(
                app,
                "s-cr",
                "Custom corner radius",
                "Override the default 8 px border corner curve",
                a.border_radius.is_some(),
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.border_radius =
                        if this.store.config.appearance.border_radius.is_some() {
                            None
                        } else {
                            Some(8)
                        };
                },
            ),
            slider_row(
                app,
                "s-br",
                "Corner radius",
                "0–24 logical px (used when Custom corner radius is on)",
                radius as f64,
                0.0,
                24.0,
                1.0,
                "px",
                156.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.appearance.border_radius = Some(v.round() as u8);
                },
            ),
            toggle_row(
                app,
                "s-hh",
                "Highlight tile under mouse",
                "Subtly lights up the border as you hover over windows",
                a.hover_highlight,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.hover_highlight =
                        !this.store.config.appearance.hover_highlight;
                },
            ),
            slider_row(
                app,
                "s-fo",
                "Active window opacity",
                "Lower below 100% to let wallpaper & glass blur show through",
                a.focused_opacity as f64,
                10.0,
                100.0,
                1.0,
                "%",
                156.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.appearance.focused_opacity = v.round() as u8;
                },
            ),
            slider_row(
                app,
                "s-uo",
                "Inactive window opacity",
                "Dim background windows slightly so your focus pops",
                a.unfocused_opacity as f64,
                10.0,
                100.0,
                1.0,
                "%",
                156.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.appearance.unfocused_opacity = v.round() as u8;
                },
            ),
            toggle_row(
                app,
                "s-htb",
                "Hide title bars on tiled apps",
                "Gain extra vertical space (floating windows keep theirs)",
                a.hide_title_bars,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.hide_title_bars =
                        !this.store.config.appearance.hide_title_bars;
                },
            ),
            toggle_row(
                app,
                "s-htask",
                "Hide Windows taskbar",
                "Hide taskbar while MotionWM runs (toggle with Alt+Shift+B)",
                a.hide_taskbar,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.hide_taskbar =
                        !this.store.config.appearance.hide_taskbar;
                },
            ),
            toggle_row(
                app,
                "s-hiw",
                "Hide other workspaces from taskbar & Alt+Tab",
                "Keeps taskbar strictly scoped to the workspace you are on",
                a.hide_inactive_workspace_windows,
                t,
                cx,
                |this, _| {
                    this.store.config.appearance.hide_inactive_workspace_windows =
                        !this.store.config.appearance.hide_inactive_workspace_windows;
                },
            ),
        ],
        t,
    );

    let d_shadows = drawers::shadows_drawer(app, t, window, cx);
    let d_stack = drawers::stack_bars_drawer(app, t, window, cx);
    let d_alt = drawers::alt_borders_drawer(app, t, window, cx);
    let d_bars = drawers::bar_compat_drawer(app, t, window, cx);
    let d_overview = drawers::overview_drawer(app, t, window, cx);

    let mut page = div()
        .flex()
        .flex_col()
        .gap(px(22.0))
        .child(page_head(
            "Surfaces",
            "Window glass, borders, corners, shadows, stacked tab bars, and status bar access.",
            Some(swatches.into_any_element()),
            t,
        ))
        .child(hero)
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "Window backdrop material",
                    Some(sec_note("All 5 Windows 11 DWM materials", t).into_any_element()),
                    t,
                ))
                .child(mat_grid),
        );
    if let Some(tip) = glass_banner {
        page = page.child(tip);
    }
    page.child(core)
        .child(d_shadows)
        .child(d_stack)
        .child(d_alt)
        .child(d_bars)
        .child(d_overview)
        .into_any_element()
}

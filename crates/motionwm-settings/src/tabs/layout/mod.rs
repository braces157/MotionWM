//! Layout tab: Hyprland/Niri/Tags switcher, live morphing wireframe hero, 16 layouts, and drawers.

mod drawers;

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use motionwm::config::LayoutStyle;
use motionwm::model::LayoutMode;

use crate::app::SettingsApp;
use crate::form::{hero_glass_chip, hero_shell, slider_row, toggle_row};
use crate::previews::{
    layout_hero_canvas, layout_mini_canvas, layout_mode_label, layout_mode_sub,
    layout_preview_rects,
};
use crate::theme::{Theme, with_alpha};
use crate::widgets::{
    BannerKind, helper_bar, page_head, quiet_list, sec_head, sec_note, segmented_bar,
};

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let cfg = app.store.config.clone();
    let l = &cfg.layout;
    let g = &cfg.gaps;

    let e_wm = ent.clone();
    let wm_seg = segmented_bar(
        "wm-style",
        &[
            (LayoutStyle::Hyprland, "Hyprland"),
            (LayoutStyle::Niri, "Niri Strip"),
            (LayoutStyle::Tags, "Tags"),
        ],
        l.style,
        t,
        move |val, _, cx| {
            e_wm.update(cx, |this, cx| {
                this.store.config.layout.style = val;
                cx.notify();
            });
        },
    );

    let explainer = match l.style {
        LayoutStyle::Hyprland => {
            "Hyprland style: Tiles split automatically inside fixed numbered workspaces (1–10). Press Win + [ / ] to cycle layout anytime."
        }
        LayoutStyle::Niri => {
            "Niri Strip style: Every workspace is a sideways strip of columns that keep their width. Scroll smoothly left/right; one spare empty workspace always stays below."
        }
        LayoutStyle::Tags => {
            "Tags style: Classic dwm / MangoWM bitmask tags (1–9). View multiple tags at once (Win + Ctrl + 1..9), pin one app to several tags, or override layouts per tag below."
        }
    };

    let (single, vertical) = (app.layout_single, app.layout_vertical);
    let effective_mode = if l.style == LayoutStyle::Niri {
        LayoutMode::Scrolling
    } else {
        l.default_mode
    };
    let now = Instant::now();
    let anim_dur = if cfg.motion.enabled {
        cfg.motion.reflow_or_swap_ms.max(80) as f32
    } else {
        0.0
    };
    app.layout_anim.sync(
        layout_preview_rects(effective_mode, single),
        g.inner_logical_px,
        g.outer_logical_px,
        (effective_mode as u8, single, vertical),
        cfg.motion.window_easing,
        anim_dur,
        now,
    );

    let e_single = ent.clone();
    let e_orient = ent.clone();
    let hero = hero_shell(212.0, t)
        .child(
            layout_hero_canvas(
                app.layout_anim.sample_rects(cfg.motion.window_easing, now),
                effective_mode,
                app.layout_anim.inner_tw.sample(now),
                app.layout_anim.outer_tw.sample(now),
                l.smart_gaps,
                single,
                vertical,
                l.deck_tabs,
                app.layout_anim.caliper_alpha(now),
                &cfg.appearance.focused_border_hex,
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
                                .child(layout_mode_label(effective_mode)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(gpui::rgba(0xffffffa0))
                                .child(format!(
                                    "{} px inner · {} px outer",
                                    g.inner_logical_px, g.outer_logical_px
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(gpui::rgba(0xffffff8a))
                        .child("Drag gap sliders to measure spacing live."),
                ),
        )
        .child(
            div()
                .absolute()
                .right(px(14.0))
                .bottom(px(13.0))
                .flex()
                .flex_row()
                .gap(px(6.0))
                .child(hero_glass_chip(
                    "l-single",
                    "1 window",
                    single,
                    false,
                    move |_, cx| {
                        e_single.update(cx, |this, cx| {
                            this.layout_single = !this.layout_single;
                            cx.notify();
                        });
                    },
                ))
                .child(hero_glass_chip(
                    "l-orient",
                    if vertical { "9:16" } else { "16:9" },
                    vertical,
                    true,
                    move |_, cx| {
                        e_orient.update(cx, |this, cx| {
                            this.layout_vertical = !this.layout_vertical;
                            cx.notify();
                        });
                    },
                )),
        );

    let mut grid = div().flex().flex_col().gap(px(10.0)).w_full();
    for (row_idx, chunk) in LayoutMode::ALL.chunks(4).enumerate() {
        let mut row = div().flex().flex_row().gap(px(10.0)).w_full();
        for (col_idx, &mode) in chunk.iter().enumerate() {
            let active = mode == l.default_mode;
            let e_m = ent.clone();
            row = row.child(
                div()
                    .id(("layout-card", row_idx * 4 + col_idx))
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
                        e_m.update(cx, |this, cx| {
                            this.store.config.layout.default_mode = mode;
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .h(px(52.0))
                            .rounded(px(6.0))
                            .bg(if t.is_light {
                                rgb(0xf4f4f6)
                            } else {
                                rgb(0x0f0f13)
                            })
                            .child(layout_mini_canvas(mode, active, t).size_full()),
                    )
                    .child(
                        div()
                            .text_size(px(12.2))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(layout_mode_label(mode)),
                    )
                    .child(
                        div()
                            .text_size(px(10.8))
                            .text_color(t.ink_3)
                            .child(layout_mode_sub(mode)),
                    ),
            );
        }
        grid = grid.child(row);
    }

    let core = quiet_list(
        vec![
            slider_row(
                app,
                "g-inner",
                "Inner gap",
                "Space between neighboring windows (scales with display DPI, 0–128 px)",
                g.inner_logical_px as f64,
                0.0,
                128.0,
                1.0,
                "px",
                168.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.gaps.inner_logical_px = v.round() as u32;
                },
            ),
            slider_row(
                app,
                "g-outer",
                "Outer margin",
                "Space between windows and screen edges (0–128 px)",
                g.outer_logical_px as f64,
                0.0,
                128.0,
                1.0,
                "px",
                168.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.gaps.outer_logical_px = v.round() as u32;
                },
            ),
            toggle_row(
                app,
                "l-sg",
                "Smart gaps",
                "Remove gaps automatically when only one window is open",
                l.smart_gaps,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.smart_gaps = !this.store.config.layout.smart_gaps;
                },
            ),
            toggle_row(
                app,
                "l-dt",
                "Show tabs in Deck layout",
                "Clickable card tabs above the stack pane in Deck & Vertical Deck modes",
                l.deck_tabs,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.deck_tabs = !this.store.config.layout.deck_tabs;
                },
            ),
        ],
        t,
    );

    let d_master = drawers::master_stack_drawer(app, t, cx);
    let d_scroll = drawers::scroll_drawer(app, t, window, cx);
    let d_ws = drawers::workspaces_drawer(app, t, cx);
    let d_bars = drawers::reserved_bars_drawer(app, t, cx);
    let d_sp = drawers::scratchpads_drawer(app, t, window, cx);
    let d_adv = drawers::advanced_tables_drawer(app, t, cx);

    div()
        .flex()
        .flex_col()
        .gap(px(22.0))
        .child(page_head(
            "Layout",
            "Choose how windows arrange themselves and how much room sits between them.",
            Some(wm_seg.into_any_element()),
            t,
        ))
        .child(helper_bar(BannerKind::Info, explainer, None, t))
        .child(hero)
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "Arrangement",
                    Some(
                        sec_note("All 16 MotionWM layouts · default for new workspaces", t)
                            .into_any_element(),
                    ),
                    t,
                ))
                .child(grid),
        )
        .child(core)
        .child(d_master)
        .child(d_scroll)
        .child(d_ws)
        .child(d_bars)
        .child(d_sp)
        .child(d_adv)
        .into_any_element()
}

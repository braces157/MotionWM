//! Window chrome: sidebar navigation, custom titlebar, floating save bar, and toast.

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, WindowControlArea, div, px, rgb, rgba, svg,
};

use crate::anim::Tween;
use crate::app::{SettingsApp, Tab};
use crate::theme::{Theme, corner_frame_sized, with_alpha};
use crate::widgets::{btn_ghost, btn_primary};

pub fn render_sidebar(app: &SettingsApp, t: &Theme, cx: &mut Context<SettingsApp>) -> AnyElement {
    let ent = cx.entity();
    let (d_motion, d_layout, d_surf, d_input, d_sc, d_rules, d_about) = app.store.dirty_sections();
    let any_dirty = app.store.is_dirty();
    let mon_count = app.displays.len();
    let rule_count = app.store.config.rules.len();
    let sc_count = app
        .default_shortcuts
        .iter()
        .filter(|e| e.scope.applies_to(app.sc_style))
        .count();

    let group_hdr = |label: &'static str| {
        div()
            .h(px(32.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .pt(px(12.0))
            .pb(px(4.0))
            .child(
                div()
                    .font_family(t.mono_family)
                    .text_size(px(10.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink_3)
                    .child(label),
            )
            .child(div().flex_1().h(px(1.0)).bg(t.line))
    };

    let now = Instant::now();
    let ind_y = app.nav_y_tw.sample(now);
    let corner_len = app.nav_corner_tw.sample(now);

    let nav_item = |tab: Tab, dirty: bool, count: Option<usize>| {
        let active = app.active_tab == tab;
        let e_nav = ent.clone();
        let hover_ink = t.ink;
        let mut btn = div()
            .id(("nav", tab as usize))
            .relative()
            .h(px(34.0))
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(11.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .text_size(px(13.2))
            .font_weight(if active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .text_color(if active { t.ink } else { t.ink_2 })
            .hover(move |s| s.text_color(hover_ink))
            .on_click(move |_, _, cx| {
                e_nav.update(cx, |this, cx| {
                    this.switch_tab(tab);
                    cx.notify();
                });
            })
            .child(
                svg()
                    .path(tab.icon())
                    .size(px(17.0))
                    .flex_shrink_0()
                    .text_color(if active { t.ink } else { t.ink_2 }),
            )
            .child(div().flex_1().child(tab.label()));
        if let Some(n) = count {
            btn = btn.child(
                div()
                    .font_family(t.mono_family)
                    .text_size(px(10.8))
                    .text_color(if active { t.ink_2 } else { t.ink_3 })
                    .child(n.to_string()),
            );
        }
        if dirty {
            btn = btn.child(
                div()
                    .absolute()
                    .left(px(24.0))
                    .top(px(6.0))
                    .size(px(6.0))
                    .rounded(px(99.0))
                    .bg(t.accent),
            );
        }
        btn
    };

    let e_pal = ent.clone();
    let pf = app.palette_focus.clone();
    let e_dark = ent.clone();
    let e_light = ent.clone();
    let file_label = app
        .store
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml")
        .to_owned();

    div()
        .w(px(228.0))
        .h_full()
        .flex_shrink_0()
        .bg(t.bg_side)
        .border_r_1()
        .border_color(t.line)
        .px(px(12.0))
        .pt(px(18.0))
        .pb(px(12.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .window_control_area(WindowControlArea::Drag)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .h(px(28.0))
                .child(
                    div()
                        .relative()
                        .w(px(104.0))
                        .h(px(28.0))
                        .child(
                            svg()
                                .path("brand/horiz_anchor.svg")
                                .w(px(104.0))
                                .h(px(28.0))
                                .text_color(t.brand_anchor),
                        )
                        .child(
                            svg()
                                .path("brand/horiz_active.svg")
                                .absolute()
                                .inset_0()
                                .w(px(104.0))
                                .h(px(28.0))
                                .text_color(t.brand_active),
                        ),
                )
                .child(
                    div()
                        .font_family(t.mono_family)
                        .text_size(px(10.0))
                        .text_color(t.ink_3)
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(t.line_hi)
                        .child(env!("CARGO_PKG_VERSION")),
                ),
        )
        .child(
            div()
                .id("open-pal")
                .h(px(32.0))
                .px(px(10.0))
                .rounded(px(8.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .cursor_pointer()
                .text_color(t.ink_3)
                .hover(|s| s.opacity(0.92))
                .on_click(move |_, window, cx| {
                    pf.focus(window, cx);
                    e_pal.update(cx, |this, cx| {
                        this.palette_open = true;
                        this.palette_query.clear();
                        this.palette_sel = 0;
                        this.palette_tw = Tween {
                            from: 0.0,
                            to: 1.0,
                            start: Instant::now(),
                            dur_ms: 170.0,
                            overshoot: false,
                        };
                        cx.notify();
                    });
                })
                .child(
                    svg()
                        .path("icons/search.svg")
                        .size(px(13.5))
                        .text_color(t.ink_3),
                )
                .child(div().flex_1().text_size(px(12.5)).child("Search"))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(t.ink_3)
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(t.line_hi)
                        .child("Ctrl K"),
                ),
        )
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .absolute()
                        .top(px(ind_y))
                        .left_0()
                        .right_0()
                        .h(px(34.0))
                        .child(corner_frame_sized(t, corner_len, 1.0)),
                )
                .child(group_hdr("STYLE"))
                .child(nav_item(Tab::Motion, d_motion, None))
                .child(nav_item(Tab::Layout, d_layout, None))
                .child(nav_item(Tab::Surfaces, d_surf, None))
                .child(group_hdr("DESKTOP"))
                .child(nav_item(Tab::Displays, false, Some(mon_count)))
                .child(nav_item(Tab::Input, d_input, None))
                .child(nav_item(Tab::Shortcuts, d_sc, Some(sc_count)))
                .child(nav_item(Tab::Rules, d_rules, Some(rule_count)))
                .child(nav_item(Tab::Toml, false, None))
                .child(group_hdr("SYSTEM"))
                .child(nav_item(Tab::About, d_about, None)),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .pt(px(10.0))
                .px(px(4.0))
                .border_t_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .min_w_0()
                        .child(div().size(px(6.0)).rounded(px(99.0)).flex_shrink_0().bg(
                            if app.store.parse_error.is_some() {
                                t.err
                            } else if any_dirty {
                                t.accent
                            } else {
                                t.ok
                            },
                        ))
                        .child(
                            div()
                                .font_family(t.mono_family)
                                .text_size(px(11.0))
                                .text_color(t.ink_3)
                                .child(file_label),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .p(px(2.0))
                        .rounded(px(7.0))
                        .bg(t.bg_pill)
                        .border_1()
                        .border_color(t.line)
                        .gap(px(2.0))
                        .child(
                            div()
                                .id("theme-dark")
                                .w(px(24.0))
                                .h(px(20.0))
                                .rounded(px(5.0))
                                .bg(if !app.is_light {
                                    t.seg_on
                                } else {
                                    rgba(0x00000000).into()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    e_dark.update(cx, |this, cx| {
                                        this.is_light = false;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    svg()
                                        .path("icons/moon.svg")
                                        .size(px(11.5))
                                        .text_color(if !app.is_light { t.ink } else { t.ink_3 }),
                                ),
                        )
                        .child(
                            div()
                                .id("theme-light")
                                .w(px(24.0))
                                .h(px(20.0))
                                .rounded(px(5.0))
                                .bg(if app.is_light {
                                    t.seg_on
                                } else {
                                    rgba(0x00000000).into()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    e_light.update(cx, |this, cx| {
                                        this.is_light = true;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    svg()
                                        .path("icons/sun.svg")
                                        .size(px(11.5))
                                        .text_color(if app.is_light { t.ink } else { t.ink_3 }),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

pub fn render_titlebar(active_tab: Tab, t: &Theme) -> AnyElement {
    let caption = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .child(
            div()
                .id("win-min")
                .window_control_area(WindowControlArea::Min)
                .w(px(44.0))
                .h(px(34.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.ink_3)
                .hover(|s| s.bg(t.bg_card_hi))
                .on_click(|_, window, _| window.minimize_window())
                .child(
                    svg()
                        .path("icons/win_min.svg")
                        .size(px(10.0))
                        .text_color(t.ink_3),
                ),
        )
        .child(
            div()
                .id("win-max")
                .window_control_area(WindowControlArea::Max)
                .w(px(44.0))
                .h(px(34.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.ink_3)
                .hover(|s| s.bg(t.bg_card_hi))
                .on_click(|_, window, _| window.zoom_window())
                .child(
                    svg()
                        .path("icons/win_max.svg")
                        .size(px(10.0))
                        .text_color(t.ink_3),
                ),
        )
        .child(
            div()
                .id("win-close")
                .window_control_area(WindowControlArea::Close)
                .w(px(44.0))
                .h(px(34.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.ink_3)
                .hover(|s| s.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff)))
                .on_click(|_, window, _| window.remove_window())
                .child(
                    svg()
                        .path("icons/win_close.svg")
                        .size(px(10.0))
                        .text_color(t.ink_3),
                ),
        );

    div()
        .w_full()
        .h(px(34.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .pl(px(32.0))
        .child(
            div()
                .window_control_area(WindowControlArea::Drag)
                .flex_1()
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .text_size(px(12.0))
                .child(div().text_color(t.ink_3).child("Settings"))
                .child(div().text_color(with_alpha(t.ink_3, 0.5)).child("/"))
                .child(div().text_color(t.ink_2).child(active_tab.label())),
        )
        .child(caption)
        .into_any_element()
}

pub fn render_save_bar(
    dirty_count: usize,
    save_p: f32,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
) -> Option<AnyElement> {
    if dirty_count == 0 && save_p <= 0.01 {
        return None;
    }
    let ent = cx.entity();
    let e_diff = ent.clone();
    let e_val = ent.clone();
    let e_rev = ent.clone();
    let e_save = ent;
    Some(
        div()
            .absolute()
            .bottom(px(8.0 + save_p * 10.0))
            .left(px(0.0))
            .right(px(0.0))
            .opacity(save_p)
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(11.0))
                    .bg(t.bar_bg)
                    .border_1()
                    .border_color(t.bar_line)
                    .child(div().size(px(6.0)).rounded(px(99.0)).bg(t.accent))
                    .child(
                        div()
                            .text_size(px(12.2))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .pr(px(6.0))
                            .child(if dirty_count == 1 {
                                "1 changed line".to_owned()
                            } else {
                                format!("{dirty_count} changed lines")
                            }),
                    )
                    .child(btn_ghost("fs-diff", "Diff", true, t, move |_, cx| {
                        e_diff.update(cx, |this, cx| {
                            this.switch_tab(Tab::Toml);
                            this.toml_diff_mode = true;
                            cx.notify();
                        });
                    }))
                    .child(btn_ghost("fs-val", "Validate", true, t, move |_, cx| {
                        e_val.update(cx, |this, cx| {
                            this.run_validate(cx);
                            cx.notify();
                        });
                    }))
                    .child(btn_ghost("fs-rev", "Revert", true, t, move |_, cx| {
                        e_rev.update(cx, |this, cx| {
                            this.store.revert();
                            this.sync_drafts_from_config();
                            this.toml_validation = None;
                            this.toast("Reverted unsaved changes", false, cx);
                            cx.notify();
                        });
                    }))
                    .child(btn_primary(
                        "fs-save",
                        "Save & apply",
                        true,
                        t,
                        move |_, cx| {
                            e_save.update(cx, |this, cx| {
                                this.save_now(cx);
                                cx.notify();
                            });
                        },
                    )),
            )
            .into_any_element(),
    )
}

pub fn render_toast(
    app: &SettingsApp,
    dirty_count: usize,
    toast_p: f32,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
) -> Option<AnyElement> {
    let (msg, is_err, _) = app.toast_state.as_ref()?;
    let e_toast = cx.entity();
    Some(
        div()
            .id("toast-pill")
            .absolute()
            .bottom(px(
                (if dirty_count > 0 { 62.0 } else { 12.0 }) + toast_p * 8.0
            ))
            .right(px(24.0))
            .opacity(toast_p)
            .px(px(14.0))
            .py(px(9.0))
            .rounded(px(9.0))
            .bg(if *is_err { t.err_soft } else { t.bg_card_hi })
            .border_1()
            .border_color(if *is_err {
                with_alpha(t.err, 0.45)
            } else {
                t.line_hi
            })
            .text_size(px(12.2))
            .text_color(if *is_err { t.err } else { t.ink })
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                e_toast.update(cx, |this, cx| {
                    this.toast_state = None;
                    cx.notify();
                });
            })
            .child(msg.clone())
            .into_any_element(),
    )
}

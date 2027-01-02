//! Motion tab: real `Pose` hero stage, Quick Feel presets, easing curve picker, and drawers.

mod drawers;
mod hero;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgb, svg,
};
use motionwm::config::{AnimationStyle, Easing};

use crate::app::SettingsApp;
use crate::form::{slider_row, toggle_row};
use crate::previews::{
    ALL_EASINGS, MotionEvent, curve_plot_canvas, easing_label, easing_note, feel_card_canvas,
};
use crate::theme::{Theme, with_alpha};
use crate::widgets::{
    btn_ghost, page_head, quiet_list, sec_head, sec_note, segmented_bar, tag_pill, text_input_box,
};

pub(super) const STYLE_OPTS: [(AnimationStyle, &str); 5] = [
    (AnimationStyle::PopIn, "Pop-in"),
    (AnimationStyle::Zoom, "Zoom"),
    (AnimationStyle::Slide, "Slide"),
    (AnimationStyle::Fade, "Fade"),
    (AnimationStyle::None, "None"),
];

struct FeelPreset {
    id: &'static str,
    name: &'static str,
    sub: &'static str,
    enabled: bool,
    easing: Easing,
    open_ms: u64,
    close_ms: u64,
    reflow_ms: u64,
    swap_ms: u64,
    ws_ms: u64,
    move_follow_ms: u64,
    mon_ms: u64,
    small_ms: u64,
    border_ms: u64,
    open_style: AnimationStyle,
    close_style: AnimationStyle,
    move_style: AnimationStyle,
    ws_style: AnimationStyle,
    sp_style: AnimationStyle,
    zoom_pct: u8,
}

const FEELS: [FeelPreset; 4] = [
    FeelPreset {
        id: "balanced",
        name: "Balanced",
        sub: "Repo default · 170 ms",
        enabled: true,
        easing: Easing::Hyprland,
        open_ms: 170,
        close_ms: 140,
        reflow_ms: 180,
        swap_ms: 165,
        ws_ms: 165,
        move_follow_ms: 145,
        mon_ms: 220,
        small_ms: 75,
        border_ms: 250,
        open_style: AnimationStyle::PopIn,
        close_style: AnimationStyle::None,
        move_style: AnimationStyle::Slide,
        ws_style: AnimationStyle::Slide,
        sp_style: AnimationStyle::None,
        zoom_pct: 87,
    },
    FeelPreset {
        id: "snappy",
        name: "Snappy",
        sub: "Fast & crisp · 130 ms",
        enabled: true,
        easing: Easing::EaseOut,
        open_ms: 130,
        close_ms: 110,
        reflow_ms: 135,
        swap_ms: 120,
        ws_ms: 130,
        move_follow_ms: 120,
        mon_ms: 180,
        small_ms: 60,
        border_ms: 160,
        open_style: AnimationStyle::PopIn,
        close_style: AnimationStyle::Fade,
        move_style: AnimationStyle::Slide,
        ws_style: AnimationStyle::Slide,
        sp_style: AnimationStyle::PopIn,
        zoom_pct: 90,
    },
    FeelPreset {
        id: "fluid",
        name: "Fluid",
        sub: "Soft & gliding · 240 ms",
        enabled: true,
        easing: Easing::Glide,
        open_ms: 240,
        close_ms: 190,
        reflow_ms: 240,
        swap_ms: 220,
        ws_ms: 250,
        move_follow_ms: 210,
        mon_ms: 280,
        small_ms: 110,
        border_ms: 280,
        open_style: AnimationStyle::PopIn,
        close_style: AnimationStyle::Fade,
        move_style: AnimationStyle::Slide,
        ws_style: AnimationStyle::Fade,
        sp_style: AnimationStyle::Slide,
        zoom_pct: 82,
    },
    FeelPreset {
        id: "off",
        name: "Off",
        sub: "Instant · 0 ms",
        enabled: false,
        easing: Easing::Linear,
        open_ms: 0,
        close_ms: 0,
        reflow_ms: 0,
        swap_ms: 0,
        ws_ms: 0,
        move_follow_ms: 0,
        mon_ms: 0,
        small_ms: 0,
        border_ms: 0,
        open_style: AnimationStyle::None,
        close_style: AnimationStyle::None,
        move_style: AnimationStyle::None,
        ws_style: AnimationStyle::None,
        sp_style: AnimationStyle::None,
        zoom_pct: 87,
    },
];

pub fn active_event_style(app: &SettingsApp) -> Option<AnimationStyle> {
    let m = &app.store.config.motion;
    match app.motion_event {
        MotionEvent::Open => Some(m.open_style),
        MotionEvent::Close => Some(m.close_style),
        MotionEvent::Swap | MotionEvent::Move => Some(m.move_style),
        MotionEvent::Workspace => Some(m.workspace_style),
        MotionEvent::Scratchpad => Some(m.scratchpad_style),
        MotionEvent::Border => None,
    }
}

pub fn active_event_dur(app: &SettingsApp) -> u64 {
    let m = &app.store.config.motion;
    match app.motion_event {
        MotionEvent::Open | MotionEvent::Scratchpad => m.open_ms,
        MotionEvent::Close => m.close_ms,
        MotionEvent::Swap => m.swap_ms.unwrap_or(m.reflow_or_swap_ms),
        MotionEvent::Move => m.reflow_or_swap_ms,
        MotionEvent::Workspace => m.workspace_switch_ms,
        MotionEvent::Border => m.border_ms,
    }
}

pub(super) fn active_event_easing(app: &SettingsApp) -> Easing {
    match app.motion_event {
        MotionEvent::Workspace => app.store.config.motion.workspace_easing,
        MotionEvent::Border => Easing::Hyprland,
        _ => app.store.config.motion.window_easing,
    }
}

pub(super) fn style_name(s: AnimationStyle) -> &'static str {
    match s {
        AnimationStyle::PopIn => "Pop-in",
        AnimationStyle::Zoom => "Zoom",
        AnimationStyle::Slide => "Slide",
        AnimationStyle::Fade => "Fade",
        AnimationStyle::None => "None",
    }
}

fn feel_matches(app: &SettingsApp, f: &FeelPreset) -> bool {
    let m = &app.store.config.motion;
    if !f.enabled {
        return !m.enabled;
    }
    m.enabled
        && m.window_easing == f.easing
        && m.workspace_easing == f.easing
        && m.open_ms == f.open_ms
        && m.close_ms == f.close_ms
        && m.reflow_or_swap_ms == f.reflow_ms
        && m.swap_ms == Some(f.swap_ms)
        && m.workspace_switch_ms == f.ws_ms
        && m.move_and_follow_ms == f.move_follow_ms
        && m.monitor_transfer_ms == f.mon_ms
        && m.small_adjustment_ms == f.small_ms
        && m.border_ms == f.border_ms
        && m.open_style == f.open_style
        && m.close_style == f.close_style
        && m.move_style == f.move_style
        && m.workspace_style == f.ws_style
        && m.scratchpad_style == f.sp_style
        && m.zoom_start_percent == f.zoom_pct
}

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let cur_event = app.motion_event;
    let cur_style = active_event_style(app);
    let cur_dur = active_event_dur(app);
    let m = app.store.config.motion;

    let style_seg = cur_style.map(|st| {
        let e = ent.clone();
        segmented_bar("evt-style", &STYLE_OPTS, st, t, move |val, _, cx| {
            e.update(cx, |this, cx| {
                let mm = &mut this.store.config.motion;
                match this.motion_event {
                    MotionEvent::Open => mm.open_style = val,
                    MotionEvent::Close => mm.close_style = val,
                    MotionEvent::Swap | MotionEvent::Move => mm.move_style = val,
                    MotionEvent::Workspace => mm.workspace_style = val,
                    MotionEvent::Scratchpad => mm.scratchpad_style = val,
                    MotionEvent::Border => {}
                }
                this.replay_motion(cx);
            });
        })
        .into_any_element()
    });

    let hero = hero::render_hero(app, t, cx);

    let mut feel_grid = div().flex().flex_row().gap(px(12.0)).w_full();
    for (idx, preset) in FEELS.iter().enumerate() {
        let active = feel_matches(app, preset);
        let e_f = ent.clone();
        let pid = preset.id;
        feel_grid = feel_grid.child(
            div()
                .id(("feel-card", idx))
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    if let Some(p) = FEELS.iter().find(|f| f.id == pid) {
                        e_f.update(cx, |this, cx| {
                            let mm = &mut this.store.config.motion;
                            mm.enabled = p.enabled;
                            if p.enabled {
                                mm.window_easing = p.easing;
                                mm.workspace_easing = p.easing;
                                mm.open_ms = p.open_ms;
                                mm.close_ms = p.close_ms;
                                mm.reflow_or_swap_ms = p.reflow_ms;
                                mm.swap_ms = Some(p.swap_ms);
                                mm.workspace_switch_ms = p.ws_ms;
                                mm.move_and_follow_ms = p.move_follow_ms;
                                mm.monitor_transfer_ms = p.mon_ms;
                                mm.small_adjustment_ms = p.small_ms;
                                mm.border_ms = p.border_ms;
                                mm.open_style = p.open_style;
                                mm.close_style = p.close_style;
                                mm.move_style = p.move_style;
                                mm.workspace_style = p.ws_style;
                                mm.scratchpad_style = p.sp_style;
                                mm.zoom_start_percent = p.zoom_pct;
                            }
                            this.replay_motion(cx);
                        });
                    }
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(76.0))
                        .rounded(px(10.0))
                        .bg(t.bg_card)
                        .border_1()
                        .border_color(if active { t.accent } else { t.line_hi })
                        .overflow_hidden()
                        .child(feel_card_canvas(preset.easing, preset.enabled, t).size_full())
                        .child(if active {
                            div()
                                .absolute()
                                .top(px(8.0))
                                .right(px(8.0))
                                .size(px(15.0))
                                .rounded(px(99.0))
                                .bg(t.accent)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    svg()
                                        .path("icons/check.svg")
                                        .size(px(9.5))
                                        .text_color(rgb(0x04121c)),
                                )
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(preset.name),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(t.ink_3)
                                .child(preset.sub),
                        ),
                ),
        );
    }

    let target_ws = app.ease_target_workspace;
    let e_et = ent.clone();
    let et_seg = segmented_bar(
        "ease-target",
        &[(false, "Windows"), (true, "Workspaces")],
        target_ws,
        t,
        move |val, _, cx| {
            e_et.update(cx, |this, cx| {
                this.ease_target_workspace = val;
                let active = if val {
                    this.store.config.motion.workspace_easing
                } else {
                    this.store.config.motion.window_easing
                };
                this.custom_bezier_draft = active
                    .bezier_points()
                    .map(|_| active.to_string())
                    .unwrap_or_default();
                cx.notify();
            });
        },
    );
    let selected_curve = if target_ws {
        m.workspace_easing
    } else {
        m.window_easing
    };
    let mut curve_grid = div().flex().flex_col().gap(px(10.0)).w_full();
    for (row_idx, chunk) in ALL_EASINGS.chunks(3).enumerate() {
        let mut row = div().flex().flex_row().gap(px(10.0)).w_full();
        for (col_idx, &e) in chunk.iter().enumerate() {
            let active = e == selected_curve;
            let e_c = ent.clone();
            row = row.child(
                div()
                    .id(("curve-card", row_idx * 3 + col_idx))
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
                        e_c.update(cx, |this, cx| {
                            if this.ease_target_workspace {
                                this.store.config.motion.workspace_easing = e;
                            } else {
                                this.store.config.motion.window_easing = e;
                            }
                            this.replay_motion(cx);
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .h(px(44.0))
                            .rounded(px(6.0))
                            .bg(if t.is_light {
                                rgb(0x111116)
                            } else {
                                rgb(0x0b0b0e)
                            })
                            .child(
                                curve_plot_canvas(
                                    e,
                                    None,
                                    1.0,
                                    t.accent,
                                    false,
                                    false,
                                    None::<fn(bool, &mut Window, &mut gpui::App)>,
                                    None::<fn(f64, &mut Window, &mut gpui::App)>,
                                )
                                .size_full(),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.2))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(easing_label(e)),
                    )
                    .child(
                        div()
                            .text_size(px(10.8))
                            .text_color(t.ink_3)
                            .child(easing_note(e)),
                    ),
            );
        }
        curve_grid = curve_grid.child(row);
    }

    let bz_fh = app.focus_for("m_custom_bezier", cx);
    let bz_foc = bz_fh.is_focused(window);
    let bz_draft = app.custom_bezier_draft.clone();
    let bz_active = selected_curve.bezier_points().is_some();
    let (bz_status_msg, bz_is_err) = if bz_draft.trim().is_empty() {
        (
            bz_active.then(|| format!("Active: {selected_curve}")),
            false,
        )
    } else {
        match Easing::parse_str(&bz_draft) {
            Ok(parsed) => (Some(format!("Valid: {parsed}")), false),
            Err(err) => (Some(err), true),
        }
    };
    let e_bz_ed = ent.clone();
    let e_bz_sub = ent.clone();
    let e_bz_apply = ent.clone();
    let e_bz_foc = bz_fh.clone();
    let custom_bezier_card = div()
        .mt(px(10.0))
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(if bz_active {
            with_alpha(t.accent, if t.is_light { 0.08 } else { 0.11 })
        } else {
            t.bg_card
        })
        .border_1()
        .border_color(if bz_active { t.accent } else { t.line_hi })
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(12.2))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("Custom CSS cubic-bezier"),
                        )
                        .child(if bz_active {
                            tag_pill("Active", true, t).into_any_element()
                        } else {
                            div().into_any_element()
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(text_input_box(
                            "m-bezier-in",
                            &bz_fh,
                            bz_foc,
                            &bz_draft,
                            "cubic-bezier(0.22, 1, 0.36, 1)",
                            true,
                            Some(270.0),
                            t,
                            move |next, _, cx| {
                                e_bz_ed.update(cx, |this, cx| {
                                    this.custom_bezier_draft = next;
                                    cx.notify();
                                });
                            },
                            move |val, _, cx| {
                                e_bz_sub.update(cx, |this, cx| match Easing::parse_str(&val) {
                                    Ok(parsed) => {
                                        if this.ease_target_workspace {
                                            this.store.config.motion.workspace_easing = parsed;
                                        } else {
                                            this.store.config.motion.window_easing = parsed;
                                        }
                                        this.custom_bezier_draft = parsed.to_string();
                                        this.replay_motion(cx);
                                    }
                                    Err(err) => {
                                        this.toast(err, true, cx);
                                        cx.notify();
                                    }
                                });
                            },
                            move |w, cx| e_bz_foc.focus(w, cx),
                        ))
                        .child(btn_ghost(
                            "m-bezier-apply",
                            "Apply",
                            true,
                            t,
                            move |_, cx| {
                                e_bz_apply.update(cx, |this, cx| {
                                    let val = this.custom_bezier_draft.clone();
                                    match Easing::parse_str(&val) {
                                        Ok(parsed) => {
                                            if this.ease_target_workspace {
                                                this.store.config.motion.workspace_easing = parsed;
                                            } else {
                                                this.store.config.motion.window_easing = parsed;
                                            }
                                            this.custom_bezier_draft = parsed.to_string();
                                            this.replay_motion(cx);
                                        }
                                        Err(err) => {
                                            this.toast(err, true, cx);
                                            cx.notify();
                                        }
                                    }
                                });
                            },
                        )),
                ),
        )
        .child(
            div()
                .font_family(t.mono_family)
                .text_size(px(11.0))
                .text_color(if bz_is_err { t.err } else { t.ink_3 })
                .child(bz_status_msg.unwrap_or_else(|| {
                    "x1, x2 in 0.0..=1.0 · y1, y2 in -2.0..=3.0 (overshoot supported)".to_owned()
                })),
        );

    let core = quiet_list(
        vec![
            toggle_row(
                app,
                "m-enabled",
                "Animate windows",
                "Turn off for instant placement everywhere",
                m.enabled,
                t,
                cx,
                |this, cx| {
                    this.store.config.motion.enabled = !this.store.config.motion.enabled;
                    this.replay_motion(cx);
                },
            ),
            toggle_row(
                app,
                "m-follow",
                "Follow Windows animation setting",
                "Automatically skip animations if Windows visual effects are off",
                m.follow_windows,
                t,
                cx,
                |this, _| {
                    this.store.config.motion.follow_windows =
                        !this.store.config.motion.follow_windows;
                },
            ),
            slider_row(
                app,
                "m-evt-dur",
                format!("{} duration", cur_event.label()),
                "Set to 0 ms to skip this specific animation",
                cur_dur as f64,
                0.0,
                2000.0,
                5.0,
                "ms",
                168.0,
                t,
                cx,
                |this, v, _| {
                    let ms = v.round() as u64;
                    let mm = &mut this.store.config.motion;
                    match this.motion_event {
                        MotionEvent::Open | MotionEvent::Scratchpad => mm.open_ms = ms,
                        MotionEvent::Close => mm.close_ms = ms,
                        MotionEvent::Swap => mm.swap_ms = Some(ms),
                        MotionEvent::Move => mm.reflow_or_swap_ms = ms,
                        MotionEvent::Workspace => mm.workspace_switch_ms = ms,
                        MotionEvent::Border => mm.border_ms = ms,
                    }
                },
            ),
            slider_row(
                app,
                "m-zoom-pct",
                "Pop-in & zoom start size",
                "How small a window starts before growing into place (50–99%)",
                m.zoom_start_percent as f64,
                50.0,
                99.0,
                1.0,
                "%",
                168.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.motion.zoom_start_percent = v.round().clamp(50.0, 99.0) as u8;
                },
            ),
        ],
        t,
    );

    let drawer_time = drawers::timings_drawer(app, t, cx);
    let drawer_gpu = drawers::gpu_drawer(app, t, cx);

    div()
        .flex()
        .flex_col()
        .gap(px(22.0))
        .child(page_head(
            "Motion",
            "Pick a feel, tweak how fast windows move, or preview every event live.",
            style_seg,
            t,
        ))
        .child(hero)
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "Quick feel",
                    Some(sec_note("Sets curve, style, and speed together", t).into_any_element()),
                    t,
                ))
                .child(feel_grid),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head("Easing curve", Some(et_seg.into_any_element()), t))
                .child(curve_grid)
                .child(custom_bezier_card)
                .child(
                    div()
                        .mt(px(6.0))
                        .text_size(px(12.0))
                        .text_color(t.ink_3)
                        .child(if target_ws {
                            "Controls speed shape when switching between workspaces or tags."
                        } else {
                            "Controls speed shape for open, close, move, swap, and scratchpad."
                        }),
                ),
        )
        .child(core)
        .child(drawer_time)
        .child(drawer_gpu)
        .into_any_element()
}

//! Motion hero banner: animated stage, interactive curve scrubber, and event dock.

use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgb, rgba, svg,
};
use motionwm::config::{AnimationStyle, Easing};

use super::{active_event_dur, active_event_easing, active_event_style, style_name};
use crate::app::SettingsApp;
use crate::form::{hero_glass_chip, hero_shell};
use crate::previews::{MotionEvent, curve_plot_canvas, easing_label, motion_hero_canvas};
use crate::theme::Theme;

pub fn render_hero(app: &SettingsApp, t: &Theme, cx: &mut Context<SettingsApp>) -> AnyElement {
    let ent = cx.entity();
    let cur_event = app.motion_event;
    let cur_style = active_event_style(app);
    let cur_dur = active_event_dur(app);
    let cur_easing = active_event_easing(app);
    let m = app.store.config.motion;
    let a = &app.store.config.appearance;
    let ghost = app.ghost_curve;
    let anim_t = app.anim_t;
    let scrubbing = app.curve_scrubbing;
    let slow = (app.motion_speed - 0.35).abs() < 0.05;
    let live_anim = m.enabled && cur_dur > 0;

    let live_pct = if live_anim {
        (cur_easing.sample(anim_t.clamp(0.0, 1.0)) * 100.0).round() as u32
    } else {
        100
    };
    let live_ms = if live_anim {
        (anim_t.clamp(0.0, 1.0) * cur_dur as f64).round() as u64
    } else {
        0
    };

    let mut ninety_ms = cur_dur;
    for i in 1..=100 {
        let tf = i as f64 / 100.0;
        if cur_easing.sample(tf) >= 0.9 {
            ninety_ms = ((cur_dur as f64) * tf).round() as u64;
            break;
        }
    }
    let hero_meta = if !live_anim {
        format!("{} · Instant (0 ms)", cur_event.label())
    } else {
        match cur_style {
            Some(st) => format!(
                "{} · {} · {} ms · 90% in {} ms",
                cur_event.label(),
                style_name(st),
                cur_dur,
                ninety_ms
            ),
            None => format!("{} · {} ms", cur_event.label(), cur_dur),
        }
    };

    let mut evt_dock = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(1.0))
        .p(px(2.0))
        .rounded(px(9.0))
        .bg(rgba(0x0c0c0fc9))
        .border_1()
        .border_color(rgba(0xffffff1e));
    for (idx, &ev) in MotionEvent::ALL.iter().enumerate() {
        let is_on = ev == cur_event;
        let e_ev = ent.clone();
        evt_dock = evt_dock.child(
            div()
                .id(("evt-dock", idx))
                .h(px(23.0))
                .px(px(6.5))
                .rounded(px(6.5))
                .flex()
                .items_center()
                .text_size(px(11.0))
                .font_weight(if is_on {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .bg(if is_on {
                    rgba(0xffffff29)
                } else {
                    rgba(0x00000000)
                })
                .text_color(if is_on {
                    rgb(0xffffff)
                } else {
                    rgba(0xffffffb0)
                })
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(0xffffff)))
                .on_click(move |_, _, cx| {
                    e_ev.update(cx, |this, cx| {
                        this.motion_event = ev;
                        this.replay_motion(cx);
                    });
                })
                .child(match ev {
                    MotionEvent::Workspace => "Space",
                    MotionEvent::Scratchpad => "Pad",
                    _ => ev.label(),
                }),
        );
    }

    let e_stage = ent.clone();
    let e_replay = ent.clone();
    let e_slow = ent.clone();
    let e_ghost = ent.clone();
    let e_scrub_st = ent.clone();
    let e_scrub = ent;

    hero_shell(226.0, t)
        .child(
            div()
                .id("motion-stage-hit")
                .size_full()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    e_stage.update(cx, |this, cx| this.replay_motion(cx));
                })
                .child(
                    motion_hero_canvas(
                        cur_event,
                        m.enabled,
                        cur_dur,
                        cur_easing,
                        ghost,
                        cur_style.unwrap_or(AnimationStyle::Fade),
                        m.zoom_start_percent,
                        anim_t,
                        &a.focused_border_hex,
                        &a.unfocused_border_hex,
                        a.border_width,
                        a.focused_opacity,
                        a.unfocused_opacity,
                    )
                    .size_full(),
                ),
        )
        .child(
            div()
                .absolute()
                .top(px(18.0))
                .bottom(px(56.0))
                .left(px(18.0))
                .w(px(206.0))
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
                                .child(if live_anim {
                                    easing_label(cur_easing)
                                } else {
                                    "Instant"
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.2))
                                .text_color(rgba(0xffffff9e))
                                .child(hero_meta),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_end()
                        .gap(px(6.0))
                        .child(
                            div().w(px(162.0)).h(px(78.0)).cursor_ew_resize().child(
                                curve_plot_canvas(
                                    cur_easing,
                                    ghost,
                                    if live_anim { anim_t } else { 1.0 },
                                    rgb(0x4cc2ff).into(),
                                    true,
                                    scrubbing,
                                    Some(move |is_on: bool, _: &mut Window, cx: &mut App| {
                                        e_scrub_st.update(cx, |this, cx| {
                                            this.curve_scrubbing = is_on;
                                            if is_on {
                                                this.anim_running = false;
                                            }
                                            cx.notify();
                                        });
                                    }),
                                    Some(move |val: f64, _: &mut Window, cx: &mut App| {
                                        e_scrub.update(cx, |this, cx| {
                                            this.anim_t = val;
                                            this.anim_running = false;
                                            cx.notify();
                                        });
                                    }),
                                )
                                .size_full(),
                            ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .justify_between()
                                .h(px(70.0))
                                .font_family(t.mono_family)
                                .text_size(px(9.8))
                                .child(
                                    div()
                                        .text_color(rgba(0xffffffe0))
                                        .child(format!("{live_pct}%")),
                                )
                                .child(
                                    div()
                                        .text_color(rgba(0xffffff78))
                                        .child(format!("{live_ms}ms")),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .absolute()
                .left(px(14.0))
                .right(px(12.0))
                .bottom(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id("replay-btn")
                                .h(px(27.0))
                                .px(px(10.0))
                                .rounded(px(7.0))
                                .bg(rgb(0xf4f4f5))
                                .text_color(rgb(0x09090b))
                                .text_size(px(11.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(0xffffff)))
                                .on_click(move |_, _, cx| {
                                    e_replay.update(cx, |this, cx| this.replay_motion(cx));
                                })
                                .child(
                                    svg()
                                        .path("icons/play.svg")
                                        .size(px(9.0))
                                        .text_color(rgb(0x09090b)),
                                )
                                .child("Replay"),
                        )
                        .child(hero_glass_chip(
                            "slow-btn",
                            "0.35×",
                            slow,
                            false,
                            move |_, cx| {
                                e_slow.update(cx, |this, cx| {
                                    this.motion_speed = if (this.motion_speed - 0.35).abs() < 0.05 {
                                        1.0
                                    } else {
                                        0.35
                                    };
                                    this.replay_motion(cx);
                                });
                            },
                        ))
                        .child(hero_glass_chip(
                            "ghost-btn",
                            match ghost {
                                None => "A/B".to_owned(),
                                Some(g) => format!("vs {}", easing_label(g)),
                            },
                            ghost.is_some(),
                            true,
                            move |_, cx| {
                                e_ghost.update(cx, |this, cx| {
                                    this.ghost_curve = match this.ghost_curve {
                                        None => Some(Easing::Linear),
                                        Some(Easing::Linear) => Some(Easing::Balanced),
                                        Some(Easing::Balanced) => Some(Easing::EaseOut),
                                        Some(Easing::EaseOut) => Some(Easing::Smooth),
                                        Some(Easing::Smooth) => Some(Easing::Glide),
                                        Some(Easing::Glide) => Some(Easing::Hyprland),
                                        Some(Easing::Hyprland) | Some(Easing::Bezier { .. }) => {
                                            None
                                        }
                                    };
                                    cx.notify();
                                });
                            },
                        )),
                )
                .child(evt_dock),
        )
        .into_any_element()
}

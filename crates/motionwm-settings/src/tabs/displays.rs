//! Displays tab: responsive multi-monitor stage, Identify overlay, and per-display info cards.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, relative,
};

use crate::app::SettingsApp;
use crate::theme::{Theme, with_alpha};
use crate::widgets::{
    BannerKind, btn_ghost, helper_bar, page_head, quiet_list, quiet_row, sec_head, tag_pill,
};

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    _window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let displays = app.displays.clone();
    let live = app.displays_live;
    let sel_idx = app.mon_sel.min(displays.len().saturating_sub(1));
    let identify_on = app.identify_until.is_some_and(|u| u > Instant::now());

    // Compute bounding box to scale monitors proportionally at ANY window width
    let min_x = displays
        .iter()
        .map(|d| d.monitor_rect.left())
        .min()
        .unwrap_or(0) as f32;
    let min_y = displays
        .iter()
        .map(|d| d.monitor_rect.top())
        .min()
        .unwrap_or(0) as f32;
    let max_x = displays
        .iter()
        .map(|d| d.monitor_rect.right())
        .max()
        .unwrap_or(2560) as f32;
    let max_y = displays
        .iter()
        .map(|d| d.monitor_rect.bottom())
        .max()
        .unwrap_or(1440) as f32;
    let span_w = (max_x - min_x).max(1.0);
    let span_h = (max_y - min_y).max(1.0);
    let stage_h = 232.0f32;

    let mut stage_inner = div().relative().size_full();
    for (idx, d) in displays.iter().enumerate() {
        let fx = ((d.monitor_rect.left() as f32 - min_x) / span_w).clamp(0.0, 1.0);
        let fy = ((d.monitor_rect.top() as f32 - min_y) / span_h).clamp(0.0, 1.0);
        let fw = (d.monitor_rect.width as f32 / span_w).clamp(0.08, 1.0);
        let fh = (d.monitor_rect.height as f32 / span_h).clamp(0.18, 1.0);
        let is_sel = idx == sel_idx;
        let e_sel = ent.clone();

        stage_inner = stage_inner.child(
            div()
                .absolute()
                .left(relative(fx))
                .top(relative(fy))
                .w(relative(fw))
                .h(relative(fh))
                .p(px(5.0))
                .child(
                    div()
                        .id(("mon-box", idx))
                        .size_full()
                        .rounded(px(9.0))
                        .bg(if is_sel {
                            with_alpha(t.accent, if t.is_light { 0.12 } else { 0.16 })
                        } else {
                            t.bg_pill
                        })
                        .border_2()
                        .border_color(if is_sel { t.accent } else { t.line_hi })
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(3.0))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            e_sel.update(cx, |this, cx| {
                                this.mon_sel = idx;
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(px(if identify_on { 34.0 } else { 20.0 }))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(if is_sel || identify_on {
                                    t.accent_ink
                                } else {
                                    t.ink
                                })
                                .child(format!("{}", idx + 1)),
                        )
                        .child(if identify_on {
                            div().into_any_element()
                        } else {
                            div()
                                .font_family(t.mono_family)
                                .text_size(px(10.5))
                                .text_color(t.ink_2)
                                .child(format!(
                                    "{}×{}",
                                    d.monitor_rect.width, d.monitor_rect.height
                                ))
                                .into_any_element()
                        }),
                ),
        );
    }

    let stage = div()
        .w_full()
        .h(px(stage_h))
        .p(px(22.0))
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .overflow_hidden()
        .child(stage_inner);

    let ent_id = ent.clone();
    let ent_ref = ent.clone();
    let header_actions = div()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .child(btn_ghost(
            "mon-refresh",
            "Refresh",
            false,
            t,
            move |_, cx| {
                ent_ref.update(cx, |this, cx| {
                    this.refresh_displays();
                    this.toast("Refreshed display geometry", false, cx);
                    cx.notify();
                });
            },
        ))
        .child(btn_ghost(
            "mon-identify",
            "Identify",
            false,
            t,
            move |_, cx| {
                ent_id.update(cx, |this, cx| {
                    this.identify_until = Some(Instant::now() + Duration::from_secs(2));
                    crate::identify::show_identify_overlays(&this.displays, 2000);
                    cx.spawn(async move |weak, cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = weak.update(cx, |this, cx| {
                            this.identify_until = None;
                            cx.notify();
                        });
                    })
                    .detach();
                    cx.notify();
                });
            },
        ));

    let sel = displays.get(sel_idx);
    let detail_el = if let Some(d) = sel {
        let hz = d.refresh_hz.map_or("—".to_owned(), |h| format!("{h} Hz"));
        let gaps = &app.store.config.gaps;
        let scaled_in = (gaps.inner_logical_px as f32 * d.dpi_x as f32 / 96.0).round() as i32;
        let scaled_out = (gaps.outer_logical_px as f32 * d.dpi_x as f32 / 96.0).round() as i32;
        let ws_list = d
            .local_workspaces
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");

        div()
            .flex()
            .flex_col()
            .child(sec_head(
                format!("Display {} — {}", sel_idx + 1, d.friendly_name),
                Some(
                    if d.is_primary {
                        tag_pill("Primary", true, t)
                    } else {
                        tag_pill("Secondary", false, t)
                    }
                    .into_any_element(),
                ),
                t,
            ))
            .child(quiet_list(
                vec![
                    quiet_row(
                        "Device & coordinates",
                        "Physical Windows desktop rectangle (rcMonitor)",
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(12.0))
                            .text_color(t.ink)
                            .child(format!(
                                "{} · ({}, {})",
                                d.device_name,
                                d.monitor_rect.left(),
                                d.monitor_rect.top()
                            )),
                        t,
                    )
                    .into_any_element(),
                    quiet_row(
                        "Resolution & refresh rate",
                        "Active monitor mode reported by Win32",
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(12.0))
                            .text_color(t.ink)
                            .child(format!(
                                "{}×{} @ {hz}",
                                d.monitor_rect.width, d.monitor_rect.height
                            )),
                        t,
                    )
                    .into_any_element(),
                    quiet_row(
                        "DPI scaling",
                        "MotionWM scales your logical gaps automatically per monitor",
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(12.0))
                            .text_color(t.ink)
                            .child(format!("{}% ({} DPI)", d.scale_percent, d.dpi_x)),
                        t,
                    )
                    .into_any_element(),
                    quiet_row(
                        "Effective gaps on this display",
                        "Derived from [gaps] inner / outer logical pixels",
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(12.0))
                            .text_color(t.accent_ink)
                            .child(format!("{scaled_in} px inner · {scaled_out} px outer")),
                        t,
                    )
                    .into_any_element(),
                    quiet_row(
                        "Assigned local workspaces",
                        "Use Layout → Tag rules / Named workspaces to customize per monitor",
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(12.0))
                            .text_color(t.ink)
                            .child(ws_list),
                        t,
                    )
                    .into_any_element(),
                    quiet_row(
                        "Usable work area",
                        "Excludes taskbar / AppBars and outer gap margin",
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(11.5))
                            .text_color(t.ink_2)
                            .child(format!(
                                "{}×{} px",
                                (d.work_rect.width - scaled_out * 2).max(0),
                                (d.work_rect.height - scaled_out * 2).max(0)
                            )),
                        t,
                    )
                    .into_any_element(),
                ],
                t,
            ))
            .into_any_element()
    } else {
        div()
            .text_color(t.ink_3)
            .child("No displays detected.")
            .into_any_element()
    };

    let mut page = div().flex().flex_col().gap(px(22.0)).child(page_head(
        "Displays",
        "Live Win32 monitor layout, DPI scaling, effective pixel gaps, and workspace slots.",
        Some(header_actions.into_any_element()),
        t,
    ));
    if !live {
        page = page.child(helper_bar(
            BannerKind::Warn,
            "Showing fallback demo display layout (live inspect_displays returned no monitors).",
            None,
            t,
        ));
    }
    page.child(stage)
        .child(detail_el)
        .child(div().text_size(px(11.5)).text_color(t.ink_3).child(format!(
            "Connected to motionwm::displays::inspect_displays ({} monitor(s) · {}).",
            displays.len(),
            if live { "live Win32" } else { "demo" }
        )))
        .into_any_element()
}

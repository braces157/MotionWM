//! Shared UI primitives: buttons, badges, cards, drawers, segmented bars,
//! animated toggle switches, ruler sliders, and inline text inputs.

use gpui::{
    AnyElement, App, Div, ElementId, FocusHandle, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, rgb, rgba, svg,
};

use crate::theme::{Theme, parse_hex_color, with_alpha};

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum BannerKind {
    Info,
    Warn,
    Ok,
    Err,
}

pub fn page_head(
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    right: Option<AnyElement>,
    t: &Theme,
) -> Div {
    let mut row = div()
        .flex()
        .flex_row()
        .items_end()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .min_w_0()
                .child(
                    div()
                        .text_size(px(24.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .line_height(px(28.0))
                        .text_color(t.ink)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(t.ink_2)
                        .child(sub.into()),
                ),
        );
    if let Some(el) = right {
        row = row.child(el);
    }
    row
}

pub fn sec_head(title: impl Into<SharedString>, right: Option<AnyElement>, t: &Theme) -> Div {
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(2.0))
        .mb(px(10.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .child(title.into()),
        );
    if let Some(el) = right {
        row = row.child(el);
    }
    row
}

pub fn sec_note(text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .text_size(px(12.0))
        .text_color(t.ink_3)
        .child(text.into())
}

pub fn quiet_list(rows: Vec<AnyElement>, t: &Theme) -> Div {
    let mut box_el = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .overflow_hidden();
    let count = rows.len();
    for (idx, row) in rows.into_iter().enumerate() {
        let mut wrap = div().w_full().child(row);
        if idx + 1 < count {
            wrap = wrap.border_b_1().border_color(t.line);
        }
        box_el = box_el.child(wrap);
    }
    box_el
}

pub fn quiet_row(
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    right: impl IntoElement,
    t: &Theme,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .min_h(px(52.0))
        .px(px(16.0))
        .py(px(10.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(t.ink_3)
                        .line_height(px(16.0))
                        .child(sub.into()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_shrink_0()
                .child(right),
        )
}

pub fn helper_bar(
    kind: BannerKind,
    text: impl Into<SharedString>,
    action: Option<AnyElement>,
    t: &Theme,
) -> Div {
    let (bg, border, icon_color, icon_path, txt_color) = match kind {
        BannerKind::Info => (
            t.accent_soft,
            with_alpha(t.accent, 0.30),
            t.accent_ink,
            "icons/info.svg",
            t.ink_2,
        ),
        BannerKind::Warn => (
            t.ghost_soft,
            with_alpha(t.ghost, 0.35),
            t.ghost,
            "icons/warn.svg",
            t.ink,
        ),
        BannerKind::Ok => (
            t.ok_soft,
            with_alpha(t.ok, 0.35),
            t.ok,
            "icons/check.svg",
            t.ink,
        ),
        BannerKind::Err => (
            t.err_soft,
            with_alpha(t.err, 0.35),
            t.err,
            "icons/warn.svg",
            t.ink,
        ),
    };
    let mut bar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(10.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(
            svg()
                .path(icon_path)
                .size(px(15.0))
                .flex_shrink_0()
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.2))
                .text_color(txt_color)
                .line_height(px(17.0))
                .child(text.into()),
        );
    if let Some(el) = action {
        bar = bar.child(el);
    }
    bar
}

/// Smoothly animated toggle switch where `progress` glides from `0.0` (off) to `1.0` (on).
pub fn toggle_switch_animated(
    id: impl Into<ElementId>,
    progress: f32,
    t: &Theme,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let p = progress.clamp(0.0, 1.0);
    let track_bg = crate::anim::lerp_hsla(t.switch_off, t.accent, p);
    let border_col = crate::anim::lerp_hsla(t.line_hi, with_alpha(t.accent, 0.45), p);
    let on_knob: Hsla = if t.is_light {
        t.knob
    } else {
        rgb(0x04121c).into()
    };
    let knob_bg = crate::anim::lerp_hsla(t.knob, on_knob, p);
    let knob_left = crate::anim::lerp_f32(2.0, 18.0, p);
    div()
        .id(id.into())
        .relative()
        .w(px(36.0))
        .h(px(20.0))
        .rounded(px(99.0))
        .bg(track_bg)
        .border_1()
        .border_color(border_col)
        .cursor_pointer()
        .flex_shrink_0()
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            div()
                .absolute()
                .top(px(2.0))
                .left(px(knob_left))
                .size(px(14.0))
                .rounded(px(99.0))
                .bg(knob_bg),
        )
}

pub fn btn_primary(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    small: bool,
    t: &Theme,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let fg: Hsla = if t.is_light {
        rgb(0xffffff).into()
    } else {
        rgb(0x04121c).into()
    };
    let bg = t.accent;
    div()
        .id(id.into())
        .h(if small { px(26.0) } else { px(31.0) })
        .px(if small { px(11.0) } else { px(14.0) })
        .rounded(px(7.0))
        .bg(bg)
        .text_color(fg)
        .text_size(px(12.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .cursor_pointer()
        .hover(move |s| s.opacity(0.92))
        .active(|s| s.opacity(0.82))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label.into())
}

pub fn btn_ghost(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    small: bool,
    t: &Theme,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover_bg = t.bg_card_hi;
    div()
        .id(id.into())
        .h(if small { px(26.0) } else { px(31.0) })
        .px(if small { px(10.0) } else { px(12.0) })
        .rounded(px(7.0))
        .bg(t.bg_pill)
        .border_1()
        .border_color(t.line_hi)
        .text_color(t.ink_2)
        .text_size(px(12.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(|s| s.opacity(0.85))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label.into())
}

pub fn btn_danger(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    small: bool,
    t: &Theme,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id.into())
        .h(if small { px(24.0) } else { px(30.0) })
        .px(if small { px(9.0) } else { px(12.0) })
        .rounded(px(7.0))
        .bg(t.err_soft)
        .border_1()
        .border_color(with_alpha(t.err, 0.35))
        .text_color(t.err)
        .text_size(px(11.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.opacity(0.88))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label.into())
}

pub fn tag_pill(text: impl Into<SharedString>, accent: bool, t: &Theme) -> Div {
    let (bg, border, fg) = if accent {
        (t.accent_soft, with_alpha(t.accent, 0.35), t.accent_ink)
    } else {
        (t.bg_pill, t.line_hi, t.ink_3)
    };
    div()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .child(text.into())
}

pub fn kbd_badge(text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(4.5))
        .bg(t.key_bg)
        .border_1()
        .border_color(t.key_border)
        .font_family(t.mono_family)
        .text_size(px(11.0))
        .text_color(t.ink)
        .child(text.into())
}

pub fn segmented_bar<T: Copy + Eq + 'static>(
    id_prefix: &'static str,
    options: &[(T, &'static str)],
    active: T,
    t: &Theme,
    on_pick: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let mut bar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(1.0))
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(t.bg_pill)
        .border_1()
        .border_color(t.line)
        .flex_shrink_0();
    for (idx, &(val, label)) in options.iter().enumerate() {
        let is_on = val == active;
        let cb = on_pick.clone();
        let hover_col = t.ink;
        let btn = div()
            .id((id_prefix, idx))
            .h(px(24.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.0))
            .font_weight(if is_on {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .bg(if is_on {
                t.seg_on
            } else {
                rgba(0x00000000).into()
            })
            .border_1()
            .border_color(if is_on {
                let c: Hsla = if t.is_light {
                    rgba(0x00000014).into()
                } else {
                    rgba(0xffffff14).into()
                };
                c
            } else {
                let c: Hsla = rgba(0x00000000).into();
                c
            })
            .text_color(if is_on { t.ink } else { t.ink_2 })
            .cursor_pointer()
            .hover(move |s| s.text_color(hover_col))
            .on_click(move |_, window, cx| cb(val, window, cx))
            .child(label);
        bar = bar.child(btn);
    }
    bar
}

/// Bounds-accurate ruler-tick slider that supports exact click AND drag anywhere along the track.
#[allow(clippy::too_many_arguments)]
pub fn ruler_slider_interactive(
    id_prefix: &'static str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    unit: &'static str,
    width_px: f32,
    t: &Theme,
    is_dragging: bool,
    on_drag_state: impl Fn(bool, &mut Window, &mut App) + Clone + 'static,
    on_change: impl Fn(f64, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let clamped = value.clamp(min, max);
    let pct = if (max - min).abs() < f64::EPSILON {
        0.0
    } else {
        ((clamped - min) / (max - min)).clamp(0.0, 1.0) as f32
    };
    let fill_w = (width_px * pct).clamp(0.0, width_px);
    let thumb_left = (fill_w - 5.0).clamp(0.0, (width_px - 10.0).max(0.0));
    let dec_val = (clamped - step).clamp(min, max);
    let inc_val = (clamped + step).clamp(min, max);

    let cb_dec = on_change.clone();
    let cb_inc = on_change.clone();
    let cb_down = on_change.clone();
    let cb_move = on_change;
    let ds_down = on_drag_state.clone();
    let ds_up = on_drag_state;

    let display = if step >= 1.0 {
        if unit.is_empty() {
            format!("{}", clamped.round() as i64)
        } else {
            format!("{} {unit}", clamped.round() as i64)
        }
    } else if unit.is_empty() {
        format!("{clamped:.2}")
    } else {
        format!("{clamped:.2} {unit}")
    };

    let map_x = move |x: Pixels, origin_x: Pixels, w: Pixels| -> f64 {
        let wf = f32::from(w).max(1.0);
        let frac = ((f32::from(x) - f32::from(origin_x)) / wf).clamp(0.0, 1.0) as f64;
        let raw = min + frac * (max - min);
        let snapped = ((raw - min) / step).round() * step + min;
        snapped.clamp(min, max)
    };

    let mut visual_track = div()
        .relative()
        .w(px(width_px))
        .h(px(24.0))
        .rounded(px(6.0))
        .bg(t.bg_pill)
        .border_1()
        .border_color(if is_dragging { t.accent } else { t.line })
        .overflow_hidden()
        .cursor_ew_resize()
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(fill_w))
                .bg(with_alpha(t.accent, if t.is_light { 0.24 } else { 0.28 })),
        );

    for i in 1..10 {
        visual_track = visual_track.child(
            div()
                .absolute()
                .left(px(width_px * (i as f32 / 10.0)))
                .top(px(if i == 5 { 4.0 } else { 7.0 }))
                .bottom(px(if i == 5 { 4.0 } else { 7.0 }))
                .w(px(1.0))
                .bg(t.tick),
        );
    }

    visual_track = visual_track
        .child(
            div()
                .absolute()
                .top(px(3.0))
                .bottom(px(3.0))
                .left(px(thumb_left))
                .w(px(10.0))
                .rounded(px(3.5))
                .bg(t.accent)
                .border_1()
                .border_color(rgba(0xffffff80)),
        )
        .child(
            gpui::canvas(
                |bounds, _, _| bounds,
                move |bounds, _, window, _cx| {
                    let cb_d = cb_down.clone();
                    let cb_m = cb_move.clone();
                    let ds_d = ds_down.clone();
                    let ds_u = ds_up.clone();
                    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase == gpui::DispatchPhase::Bubble
                            && ev.button == MouseButton::Left
                            && bounds.contains(&ev.position)
                        {
                            let v = map_x(ev.position.x, bounds.origin.x, bounds.size.width);
                            ds_d(true, window, cx);
                            cb_d(v, window, cx);
                        }
                    });
                    if is_dragging {
                        let ds_m = ds_up.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                            if phase == gpui::DispatchPhase::Bubble {
                                if ev.pressed_button == Some(MouseButton::Left) {
                                    let v =
                                        map_x(ev.position.x, bounds.origin.x, bounds.size.width);
                                    cb_m(v, window, cx);
                                } else {
                                    ds_m(false, window, cx);
                                }
                            }
                        });
                        window.on_mouse_event(
                            move |_ev: &gpui::MouseUpEvent, phase, window, cx| {
                                if phase == gpui::DispatchPhase::Bubble {
                                    ds_u(false, window, cx);
                                }
                            },
                        );
                    }
                },
            )
            .absolute()
            .inset_0(),
        );

    let hover_bg = t.bg_card_hi;
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(
            div()
                .id((id_prefix, 10usize))
                .size(px(22.0))
                .rounded(px(5.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(t.ink_2)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| cb_dec(dec_val, window, cx))
                .child("−"),
        )
        .child(visual_track)
        .child(
            div()
                .id((id_prefix, 11usize))
                .size(px(22.0))
                .rounded(px(5.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(t.ink_2)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| cb_inc(inc_val, window, cx))
                .child("+"),
        )
        .child(
            div()
                .min_w(px(62.0))
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .font_family(t.mono_family)
                .text_size(px(11.5))
                .text_color(t.ink)
                .flex()
                .justify_end()
                .child(display),
        )
}

#[allow(clippy::too_many_arguments)]
pub fn more_drawer(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    tag: impl Into<SharedString>,
    open: bool,
    body: AnyElement,
    t: &Theme,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let hover_bg = t.bg_card_hi;
    let mut wrap = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .overflow_hidden();

    let head = div()
        .id(id.into())
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(13.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| on_toggle(window, cx))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(t.ink_3)
                        .child(sub.into()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_shrink_0()
                .child(tag_pill(tag.into(), false, t))
                .child(
                    svg()
                        .path(if open {
                            "icons/chev_down.svg"
                        } else {
                            "icons/chev_right.svg"
                        })
                        .size(px(14.0))
                        .text_color(t.ink_3),
                ),
        );

    wrap = wrap.child(head);
    if open {
        wrap = wrap.child(
            div()
                .border_t_1()
                .border_color(t.line)
                .px(px(14.0))
                .py(px(14.0))
                .child(body),
        );
    }
    wrap
}

/// Visual color chip + editable hex box trigger.
pub fn color_swatch(hex: &str, size_px: f32, t: &Theme) -> Div {
    let col = parse_hex_color(hex).unwrap_or(t.ink_3);
    div()
        .size(px(size_px))
        .rounded(px(5.0))
        .bg(col)
        .border_1()
        .border_color(t.line_hi)
        .flex_shrink_0()
}

/// Clean single-line editable text box driven by a caller-owned `FocusHandle` and `String`.
#[allow(clippy::too_many_arguments)]
pub fn text_input_box(
    id: impl Into<ElementId>,
    focus: &FocusHandle,
    focused: bool,
    value: &str,
    placeholder: &str,
    mono: bool,
    width_px: Option<f32>,
    t: &Theme,
    on_edit: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    on_submit: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    on_focus_click: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static INPUT_CURSORS: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
    }
    let char_to_byte = |s: &str, char_idx: usize| -> usize {
        s.char_indices().nth(char_idx).map_or(s.len(), |(b, _)| b)
    };
    let eid = id.into();
    let cursor_key = format!("{eid:?}");
    let total_chars = value.chars().count();
    let cursor_pos = INPUT_CURSORS.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(cursor_key.clone()).or_insert(total_chars);
        *entry = (*entry).min(total_chars);
        *entry
    });

    let cur_key = value.to_owned();
    let ck_key = cursor_key.clone();
    let has_val = !value.is_empty();
    let mut bx = div()
        .id(eid)
        .track_focus(focus)
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(t.bg_pill)
        .border_1()
        .border_color(if focused { t.accent } else { t.line_hi })
        .flex()
        .flex_row()
        .items_center()
        .cursor_text()
        .overflow_hidden()
        .on_click(move |_, window, cx| on_focus_click(window, cx))
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let ks = &ev.keystroke;
            let key = ks.key.as_str();
            let mut next = cur_key.clone();
            let len_chars = next.chars().count();
            let pos = INPUT_CURSORS.with(|m| {
                m.borrow()
                    .get(&ck_key)
                    .copied()
                    .unwrap_or(len_chars)
                    .min(len_chars)
            });
            let set_pos = |p: usize| {
                INPUT_CURSORS.with(|m| {
                    m.borrow_mut().insert(ck_key.clone(), p);
                });
            };
            if ks.modifiers.control && key.eq_ignore_ascii_case("v") {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    let cleaned = text.replace(['\r', '\n'], " ");
                    let byte = char_to_byte(&next, pos);
                    next.insert_str(byte, &cleaned);
                    set_pos(pos + cleaned.chars().count());
                    on_edit(next, window, cx);
                    cx.stop_propagation();
                }
                return;
            }
            if ks.modifiers.control && key.eq_ignore_ascii_case("u") {
                next.clear();
                set_pos(0);
                on_edit(next, window, cx);
                cx.stop_propagation();
                return;
            }
            match key {
                "left" => {
                    if pos > 0 {
                        set_pos(pos - 1);
                        window.request_animation_frame();
                    }
                    cx.stop_propagation();
                }
                "right" => {
                    if pos < len_chars {
                        set_pos(pos + 1);
                        window.request_animation_frame();
                    }
                    cx.stop_propagation();
                }
                "home" => {
                    set_pos(0);
                    window.request_animation_frame();
                    cx.stop_propagation();
                }
                "end" => {
                    set_pos(len_chars);
                    window.request_animation_frame();
                    cx.stop_propagation();
                }
                "backspace" => {
                    if pos > 0 {
                        let start = char_to_byte(&next, pos - 1);
                        let end = char_to_byte(&next, pos);
                        next.replace_range(start..end, "");
                        set_pos(pos - 1);
                        on_edit(next, window, cx);
                    }
                    cx.stop_propagation();
                }
                "delete" => {
                    if pos < len_chars {
                        let start = char_to_byte(&next, pos);
                        let end = char_to_byte(&next, pos + 1);
                        next.replace_range(start..end, "");
                        on_edit(next, window, cx);
                    }
                    cx.stop_propagation();
                }
                "enter" => {
                    on_submit(next, window, cx);
                    cx.stop_propagation();
                }
                "space" => {
                    let byte = char_to_byte(&next, pos);
                    next.insert(byte, ' ');
                    set_pos(pos + 1);
                    on_edit(next, window, cx);
                    cx.stop_propagation();
                }
                _ if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform => {
                    if let Some(ch) = ks.key_char.as_deref() {
                        if !ch.is_empty() && ch.chars().all(|c| !c.is_control()) {
                            let byte = char_to_byte(&next, pos);
                            next.insert_str(byte, ch);
                            set_pos(pos + ch.chars().count());
                            on_edit(next, window, cx);
                            cx.stop_propagation();
                        }
                    } else if key.chars().count() == 1 {
                        let ch = if ks.modifiers.shift {
                            key.to_ascii_uppercase()
                        } else {
                            key.to_owned()
                        };
                        let byte = char_to_byte(&next, pos);
                        next.insert_str(byte, &ch);
                        set_pos(pos + ch.chars().count());
                        on_edit(next, window, cx);
                        cx.stop_propagation();
                    }
                }
                _ => {}
            }
        });

    if let Some(w) = width_px {
        bx = bx.w(px(w));
    } else {
        bx = bx.flex_1().min_w(px(120.0));
    }

    let mut content = div()
        .flex()
        .flex_row()
        .items_center()
        .text_size(px(12.0))
        .text_color(if has_val { t.ink } else { t.ink_3 })
        .whitespace_nowrap();
    if mono {
        content = content.font_family(t.mono_family);
    }

    if !has_val {
        if focused {
            content = content.child(div().mr(px(1.5)).w(px(1.5)).h(px(14.0)).bg(t.accent));
        }
        content = content.child(placeholder.to_owned());
    } else {
        // Keep the insertion point inside the visible viewport when text exceeds box width.
        let ch_w = if mono { 7.3 } else { 6.6 };
        let max_vis = ((width_px.unwrap_or(280.0) - 22.0) / ch_w).max(6.0) as usize;
        let win_start = if total_chars <= max_vis {
            0
        } else if cursor_pos >= max_vis {
            (cursor_pos + 1).saturating_sub(max_vis)
        } else {
            0
        };
        let chars: Vec<char> = value.chars().collect();
        let vis_end = (win_start + max_vis).min(chars.len());
        let caret = cursor_pos.clamp(win_start, vis_end);
        let before: String = chars[win_start..caret].iter().collect();
        let after: String = chars[caret..vis_end].iter().collect();
        if !before.is_empty() {
            content = content.child(before);
        }
        if focused {
            content = content.child(div().w(px(1.5)).h(px(14.0)).bg(t.accent));
        }
        if !after.is_empty() {
            content = content.child(after);
        }
    }
    bx.child(content)
}

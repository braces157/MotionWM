//! Typed form-row builders that wire `SettingsApp` entity updates, focus handles,
//! and animated toggles/sliders in one call so tab views stay short and readable.

use gpui::{
    AnyElement, App, Context, Div, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px, rgb, rgba,
};

use crate::app::SettingsApp;
use crate::theme::Theme;
use crate::widgets::{
    color_swatch, quiet_row, ruler_slider_interactive, sec_note, text_input_box,
    toggle_switch_state,
};

/// Animated boolean setting row backed by `SettingsApp`'s toggle animation map.
#[allow(clippy::too_many_arguments)]
pub fn toggle_row(
    app: &mut SettingsApp,
    id: &'static str,
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    checked: bool,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
    on_toggle: impl Fn(&mut SettingsApp, &mut Context<SettingsApp>) + 'static,
) -> AnyElement {
    toggle_row_state(app, id, title, sub, checked, false, t, cx, on_toggle)
}

/// Animated boolean setting row with optional disabled state (muted, non-interactive).
#[allow(clippy::too_many_arguments)]
pub fn toggle_row_state(
    app: &mut SettingsApp,
    id: &'static str,
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
    on_toggle: impl Fn(&mut SettingsApp, &mut Context<SettingsApp>) + 'static,
) -> AnyElement {
    let progress = app.anim_toggle(id, checked, cx);
    let ent = cx.entity();
    quiet_row(
        title,
        sub,
        toggle_switch_state(id, progress, disabled, t, move |_, cx| {
            ent.update(cx, |this, cx| {
                on_toggle(this, cx);
                cx.notify();
            });
        }),
        t,
    )
    .into_any_element()
}

/// Interactive ruler-tick slider row with click, drag, and `-` / `+` stepping.
#[allow(clippy::too_many_arguments)]
pub fn slider_row(
    app: &SettingsApp,
    id: &'static str,
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    unit: &'static str,
    width_px: f32,
    t: &Theme,
    cx: &Context<SettingsApp>,
    on_change: impl Fn(&mut SettingsApp, f64, &mut Context<SettingsApp>) + Clone + 'static,
) -> AnyElement {
    let ed = cx.entity();
    let ec = cx.entity();
    let dragging = app.active_slider == Some(id);
    quiet_row(
        title,
        sub,
        ruler_slider_interactive(
            id,
            value,
            min,
            max,
            step,
            unit,
            width_px,
            t,
            dragging,
            move |active, _, cx| {
                ed.update(cx, |this, cx| {
                    this.active_slider = active.then_some(id);
                    cx.notify();
                });
            },
            move |v, _, cx| {
                ec.update(cx, |this, cx| {
                    on_change(this, v, cx);
                    cx.notify();
                });
            },
        ),
        t,
    )
    .into_any_element()
}

/// Single-line editable text box row wired to `SettingsApp`'s focus-handle cache.
#[allow(clippy::too_many_arguments)]
pub fn text_row(
    app: &mut SettingsApp,
    id: &'static str,
    title: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    value: &str,
    placeholder: &str,
    mono: bool,
    width_px: Option<f32>,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
    on_edit: impl Fn(&mut SettingsApp, String) + Clone + 'static,
) -> AnyElement {
    let fh: FocusHandle = app.focus_for(id, cx);
    let focused = fh.is_focused(window);
    let e_ed = cx.entity();
    let e_f = fh.clone();
    quiet_row(
        title,
        sub,
        text_input_box(
            id,
            &fh,
            focused,
            value,
            placeholder,
            mono,
            width_px,
            t,
            move |next, _, cx| {
                e_ed.update(cx, |this, cx| {
                    on_edit(this, next);
                    cx.notify();
                });
            },
            |_, _, _| {},
            move |w, cx| e_f.focus(w, cx),
        ),
        t,
    )
    .into_any_element()
}

/// Hex color row with a live color swatch beside an editable monospace `#RRGGBB` input.
#[allow(clippy::too_many_arguments)]
pub fn hex_color_row(
    app: &mut SettingsApp,
    id: &'static str,
    title: &'static str,
    sub: &'static str,
    value: String,
    placeholder: &'static str,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
    on_edit: fn(&mut motionwm::config::AppearanceSection, String),
) -> AnyElement {
    hex_color_row_inner(
        app,
        id,
        title,
        sub,
        value,
        placeholder,
        t,
        window,
        cx,
        move |this, next| on_edit(&mut this.store.config.appearance, next),
    )
}

/// Hex color row targeting any field on `MotionConfig` (live swatch + monospace input).
#[allow(clippy::too_many_arguments)]
pub fn config_hex_color_row(
    app: &mut SettingsApp,
    id: &'static str,
    title: &'static str,
    sub: &'static str,
    value: String,
    placeholder: &'static str,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
    on_edit: fn(&mut motionwm::config::MotionConfig, String),
) -> AnyElement {
    hex_color_row_inner(
        app,
        id,
        title,
        sub,
        value,
        placeholder,
        t,
        window,
        cx,
        move |this, next| on_edit(&mut this.store.config, next),
    )
}

#[allow(clippy::too_many_arguments)]
fn hex_color_row_inner(
    app: &mut SettingsApp,
    id: &'static str,
    title: &'static str,
    sub: &'static str,
    value: String,
    placeholder: &'static str,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
    on_edit: impl Fn(&mut SettingsApp, String) + Clone + 'static,
) -> AnyElement {
    let fh = app.focus_for(id, cx);
    let focused = fh.is_focused(window);
    let e_ed = cx.entity();
    let e_f = fh.clone();
    quiet_row(
        title,
        sub,
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(color_swatch(&value, 22.0, t))
            .child(text_input_box(
                id,
                &fh,
                focused,
                &value,
                placeholder,
                true,
                Some(112.0),
                t,
                move |next, _, cx| {
                    e_ed.update(cx, |this, cx| {
                        on_edit(this, next);
                        cx.notify();
                    });
                },
                |_, _, _| {},
                move |w, cx| e_f.focus(w, cx),
            )),
        t,
    )
    .into_any_element()
}

/// Removable monospace chip strip shared by column widths and resize preset lists.
pub fn chip_strip(
    id_prefix: &'static str,
    labels: Vec<String>,
    empty_note: &'static str,
    t: &Theme,
    on_remove: impl Fn(usize, &mut App) + Clone + 'static,
) -> Div {
    let mut row = div().flex().flex_row().flex_wrap().gap(px(6.0));
    if labels.is_empty() {
        return row.child(sec_note(empty_note, t));
    }
    for (idx, label) in labels.into_iter().enumerate() {
        let rm = on_remove.clone();
        row = row.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line_hi)
                .font_family(t.mono_family)
                .text_size(px(11.5))
                .text_color(t.ink)
                .child(label)
                .child(
                    div()
                        .id((id_prefix, idx))
                        .cursor_pointer()
                        .text_color(t.ink_3)
                        .hover(|s| s.text_color(rgb(0xf87171)))
                        .on_click(move |_, _, cx| rm(idx, cx))
                        .child("×"),
                ),
        );
    }
    row
}

/// Shared dark obsidian rounded hero shell used by Motion, Layout, and Surfaces.
pub fn hero_shell(height_px: f32, t: &Theme) -> Div {
    div()
        .relative()
        .w_full()
        .h(px(height_px))
        .rounded(px(12.0))
        .bg(rgb(0x08080a))
        .border_1()
        .border_color(if t.is_light {
            rgba(0x00000020)
        } else {
            rgba(0xffffff15)
        })
        .overflow_hidden()
}

/// Translucent pill chip placed inside dark hero preview stages.
pub fn hero_glass_chip(
    id: &'static str,
    label: impl Into<SharedString>,
    active: bool,
    amber: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (border, bg, fg) = if !active {
        (rgba(0xffffff24), rgba(0xffffff14), rgba(0xffffffdc))
    } else if amber {
        (rgba(0xfbbf2494), rgba(0xfbbf242e), rgb(0xfef08a))
    } else {
        (rgba(0x4cc2ff94), rgba(0x4cc2ff33), rgb(0xcbefff))
    };
    div()
        .id(id)
        .h(px(27.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.2))
        .font_weight(gpui::FontWeight::MEDIUM)
        .flex()
        .items_center()
        .cursor_pointer()
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label.into())
}

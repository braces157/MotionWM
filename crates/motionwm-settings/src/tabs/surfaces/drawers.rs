//! Collapsible Surfaces drawers: shadows, stacked tab bars, alternate borders, and `[bar_compat]`.

use std::path::PathBuf;

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px};

use crate::app::SettingsApp;
use crate::form::{config_hex_color_row, hex_color_row, slider_row, text_row, toggle_row};
use crate::theme::Theme;
use crate::widgets::{
    btn_danger, btn_ghost, more_drawer, quiet_list, sec_head, sec_note, text_input_box,
};

pub fn overview_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let o = app.store.config.overview.clone();
    let eff_fbw = o.effective_focused_border_width_logical_px(&app.store.config.appearance);
    let frame_hex = config_hex_color_row(
        app,
        "ov-bhex",
        "Workspace frame border color",
        "Frame border color (#RRGGBB or none)",
        o.workspace_border_hex,
        "#ffffff",
        t,
        window,
        cx,
        |cfg, v| cfg.overview.workspace_border_hex = v,
    );
    let ent = cx.entity();

    more_drawer(
        "drawer-overview",
        "Workspace overview",
        "Focused border thickness, visible screen padding & frame, blur, and workspace names",
        "8 options",
        app.drawer_overview,
        quiet_list(
            vec![
                toggle_row(
                    app,
                    "ov-fbw-on",
                    "Custom focused border thickness",
                    "Override desktop border thickness in overview (off follows appearance.border_width)",
                    o.focused_border_width.is_some(),
                    t,
                    cx,
                    |this, _| {
                        this.store.config.overview.focused_border_width =
                            if this.store.config.overview.focused_border_width.is_some() {
                                None
                            } else {
                                Some(this.store.config.appearance.border_width.max(1))
                            };
                    },
                ),
                slider_row(
                    app,
                    "ov-fbw",
                    "Overview focused border",
                    "0 hides extra focus ring; 1–12 logical px (used when custom thickness is on)",
                    eff_fbw as f64,
                    0.0,
                    12.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.overview.focused_border_width = Some(v.round() as u8);
                    },
                ),
                slider_row(
                    app,
                    "ov-pad",
                    "Visible screen area padding",
                    "Padding around each workspace frame in logical px (0–48)",
                    o.workspace_padding as f64,
                    0.0,
                    48.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.overview.workspace_padding = v.round() as u8;
                    },
                ),
                slider_row(
                    app,
                    "ov-bw",
                    "Workspace frame border width",
                    "0 hides the frame outline; 1–8 logical px",
                    o.workspace_border_width as f64,
                    0.0,
                    8.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.overview.workspace_border_width = v.round() as u8;
                    },
                ),
                frame_hex,
                slider_row(
                    app,
                    "ov-bop",
                    "Workspace frame border opacity",
                    "Opacity of the active workspace frame border (0–100%)",
                    o.workspace_border_opacity as f64,
                    0.0,
                    100.0,
                    1.0,
                    "%",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.overview.workspace_border_opacity = v.round() as u8;
                    },
                ),
                toggle_row(
                    app,
                    "ov-blur",
                    "Blur overview background",
                    "Blur the dimmed desktop wallpaper behind workspace cards",
                    o.background_blur,
                    t,
                    cx,
                    |this, _| {
                        this.store.config.overview.background_blur =
                            !this.store.config.overview.background_blur;
                    },
                ),
                slider_row(
                    app,
                    "ov-br",
                    "Background blur radius",
                    "Gaussian blur radius in logical px (0–64)",
                    o.background_blur_radius as f64,
                    0.0,
                    64.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.overview.background_blur_radius = v.round() as u8;
                    },
                ),
                toggle_row(
                    app,
                    "ov-names",
                    "Show workspace names",
                    "Display configured workspace or tag names beneath each workspace card",
                    o.show_workspace_names,
                    t,
                    cx,
                    |this, _| {
                        this.store.config.overview.show_workspace_names =
                            !this.store.config.overview.show_workspace_names;
                    },
                ),
            ],
            t,
        )
        .into_any_element(),
        t,
        move |_, cx| {
            ent.update(cx, |this, cx| {
                this.drawer_overview = !this.drawer_overview;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn shadows_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let a = app.store.config.appearance.clone();
    let fsh = hex_color_row(
        app,
        "s-fsh",
        "Focused shadow color",
        "Tint behind active window",
        a.focused_shadow_hex,
        "#000000",
        t,
        window,
        cx,
        |s, v| s.focused_shadow_hex = v,
    );
    let ush = hex_color_row(
        app,
        "s-ush",
        "Unfocused shadow color",
        "Tint behind inactive windows",
        a.unfocused_shadow_hex,
        "#000000",
        t,
        window,
        cx,
        |s, v| s.unfocused_shadow_hex = v,
    );
    let ent = cx.entity();

    more_drawer(
        "drawer-shadows",
        "Drop shadows",
        "Soft shadows drawn under tiled windows (works even with border width 0)",
        if a.shadows_enabled { "On" } else { "Off" },
        app.drawer_shadows,
        quiet_list(
            vec![
                toggle_row(
                    app,
                    "s-sh-on",
                    "Enable soft drop shadows",
                    "Renders beneath managed windows",
                    a.shadows_enabled,
                    t,
                    cx,
                    |this, _| {
                        this.store.config.appearance.shadows_enabled =
                            !this.store.config.appearance.shadows_enabled;
                    },
                ),
                slider_row(
                    app,
                    "s-sr",
                    "Shadow blur radius",
                    "Softness spread (4–64 px)",
                    a.shadow_radius as f64,
                    4.0,
                    64.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.appearance.shadow_radius = v.round() as u8;
                    },
                ),
                slider_row(
                    app,
                    "s-sx",
                    "Horizontal offset",
                    "Shift left (−) or right (+)",
                    a.shadow_offset_x as f64,
                    -32.0,
                    32.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.appearance.shadow_offset_x = v.round() as i8;
                    },
                ),
                slider_row(
                    app,
                    "s-sy",
                    "Vertical offset",
                    "Shift up (−) or down (+)",
                    a.shadow_offset_y as f64,
                    -32.0,
                    32.0,
                    1.0,
                    "px",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.appearance.shadow_offset_y = v.round() as i8;
                    },
                ),
                fsh,
                slider_row(
                    app,
                    "s-fso",
                    "Focused shadow strength",
                    "Default 45%",
                    a.focused_shadow_opacity as f64,
                    0.0,
                    100.0,
                    1.0,
                    "%",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.appearance.focused_shadow_opacity = v.round() as u8;
                    },
                ),
                ush,
                slider_row(
                    app,
                    "s-uso",
                    "Unfocused shadow strength",
                    "Default 25%",
                    a.unfocused_shadow_opacity as f64,
                    0.0,
                    100.0,
                    1.0,
                    "%",
                    148.0,
                    t,
                    cx,
                    |this, v, _| {
                        this.store.config.appearance.unfocused_shadow_opacity = v.round() as u8;
                    },
                ),
            ],
            t,
        )
        .into_any_element(),
        t,
        move |_, cx| {
            ent.update(cx, |this, cx| {
                this.drawer_shadows = !this.drawer_shadows;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn stack_bars_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let a = app.store.config.appearance.clone();
    let rows = vec![
        toggle_row(
            app,
            "sb-on",
            "Show tabs for stacked groups",
            "Clickable tab bar above grouped apps",
            a.stack_tabs,
            t,
            cx,
            |this, _| {
                this.store.config.appearance.stack_tabs = !this.store.config.appearance.stack_tabs;
            },
        ),
        slider_row(
            app,
            "sb-h",
            "Tab bar height",
            "Default 26 logical px (18–48)",
            a.stack_bar_height as f64,
            18.0,
            48.0,
            1.0,
            "px",
            148.0,
            t,
            cx,
            |this, v, _| {
                this.store.config.appearance.stack_bar_height = v.round() as u8;
            },
        ),
        toggle_row(
            app,
            "sb-rnd",
            "Rounded tab bar corners",
            "Soften the tab strip edges",
            a.stack_bar_rounded,
            t,
            cx,
            |this, _| {
                this.store.config.appearance.stack_bar_rounded =
                    !this.store.config.appearance.stack_bar_rounded;
            },
        ),
        hex_color_row(
            app,
            "sb-bg",
            "Tab bar background",
            "Inactive tab fill",
            a.stack_bar_bg_hex,
            "#0a0e16",
            t,
            window,
            cx,
            |s, v| s.stack_bar_bg_hex = v,
        ),
        hex_color_row(
            app,
            "sb-abg",
            "Active tab background",
            "Selected tab fill",
            a.stack_bar_active_bg_hex,
            "#0e131d",
            t,
            window,
            cx,
            |s, v| s.stack_bar_active_bg_hex = v,
        ),
        hex_color_row(
            app,
            "sb-hbg",
            "Hover tab background",
            "Fill while hovering a tab",
            a.stack_bar_hover_bg_hex,
            "#191d25",
            t,
            window,
            cx,
            |s, v| s.stack_bar_hover_bg_hex = v,
        ),
        hex_color_row(
            app,
            "sb-txt",
            "Tab text color",
            "Title text inside tabs",
            a.stack_bar_text_hex,
            "#a3acbe",
            t,
            window,
            cx,
            |s, v| s.stack_bar_text_hex = v,
        ),
        hex_color_row(
            app,
            "sb-atxt",
            "Active tab text (optional)",
            "Leave empty to reuse tab text",
            a.stack_bar_active_text_hex.unwrap_or_default(),
            "#f0f3f8",
            t,
            window,
            cx,
            |s, v| s.stack_bar_active_text_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "sb-ind",
            "Active tab indicator (optional)",
            "Highlight line under active tab",
            a.stack_bar_indicator_hex.unwrap_or_default(),
            "#ceb8f8",
            t,
            window,
            cx,
            |s, v| s.stack_bar_indicator_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "sb-lbg",
            "Light mode tab background",
            "Optional Windows Light override",
            a.light_stack_bar_bg_hex.unwrap_or_default(),
            "#eff1f5",
            t,
            window,
            cx,
            |s, v| s.light_stack_bar_bg_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "sb-labg",
            "Light mode active tab",
            "Optional Windows Light override",
            a.light_stack_bar_active_bg_hex.unwrap_or_default(),
            "#dce0e8",
            t,
            window,
            cx,
            |s, v| s.light_stack_bar_active_bg_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "sb-lhbg",
            "Light mode hover tab",
            "Optional Windows Light override",
            a.light_stack_bar_hover_bg_hex.unwrap_or_default(),
            "#ccd0da",
            t,
            window,
            cx,
            |s, v| s.light_stack_bar_hover_bg_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "sb-ltxt",
            "Light mode tab text",
            "Optional Windows Light override",
            a.light_stack_bar_text_hex.unwrap_or_default(),
            "#4c4f69",
            t,
            window,
            cx,
            |s, v| s.light_stack_bar_text_hex = (!v.trim().is_empty()).then_some(v),
        ),
    ];

    let ent = cx.entity();
    more_drawer(
        "drawer-stack-bars",
        "Stacked group tab bars",
        "Clickable tabs above grouped apps, height, rounding, dark & Windows Light colors",
        "13 options",
        app.drawer_stack_bars,
        quiet_list(rows, t).into_any_element(),
        t,
        move |_, cx| {
            ent.update(cx, |this, cx| {
                this.drawer_stack_bars = !this.drawer_stack_bars;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn alt_borders_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let a = app.store.config.appearance.clone();
    let rows = vec![
        hex_color_row(
            app,
            "ab-sf",
            "Stacked focused border",
            "Leave empty to inherit focused color",
            a.stacked_focused_border_hex.unwrap_or_default(),
            "#f9e2af",
            t,
            window,
            cx,
            |s, v| s.stacked_focused_border_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "ab-su",
            "Stacked unfocused border",
            "Leave empty to inherit unfocused color",
            a.stacked_unfocused_border_hex.unwrap_or_default(),
            "#585b70",
            t,
            window,
            cx,
            |s, v| s.stacked_unfocused_border_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "ab-lf",
            "Light mode focused border",
            "Used when Windows is in Light mode",
            a.light_focused_border_hex.unwrap_or_default(),
            "#1e66f5",
            t,
            window,
            cx,
            |s, v| s.light_focused_border_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "ab-lu",
            "Light mode unfocused border",
            "Used when Windows is in Light mode",
            a.light_unfocused_border_hex.unwrap_or_default(),
            "#acb0be",
            t,
            window,
            cx,
            |s, v| s.light_unfocused_border_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "ab-lsf",
            "Light stacked focused border",
            "Optional override",
            a.light_stacked_focused_border_hex.unwrap_or_default(),
            "#df8e1d",
            t,
            window,
            cx,
            |s, v| s.light_stacked_focused_border_hex = (!v.trim().is_empty()).then_some(v),
        ),
        hex_color_row(
            app,
            "ab-lsu",
            "Light stacked unfocused border",
            "Optional override",
            a.light_stacked_unfocused_border_hex.unwrap_or_default(),
            "#bcc0cc",
            t,
            window,
            cx,
            |s, v| s.light_stacked_unfocused_border_hex = (!v.trim().is_empty()).then_some(v),
        ),
    ];

    let ent = cx.entity();
    more_drawer(
        "drawer-alt-borders",
        "Grouped & Windows Light-mode borders",
        "Optional separate border colors for stacked groups or when Windows is in Light mode",
        "6 colors",
        app.drawer_alt_borders,
        quiet_list(rows, t).into_any_element(),
        t,
        move |_, cx| {
            ent.update(cx, |this, cx| {
                this.drawer_alt_borders = !this.drawer_alt_borders;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn bar_compat_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let bc = app.store.config.bar_compat.clone();
    let ent = cx.entity();
    let tc_fh = app.focus_for("tc_add", cx);
    let tc_foc = tc_fh.is_focused(window);
    let (e_tc_ed, e_tc_f, e_tc_add) = (ent.clone(), tc_fh.clone(), ent.clone());

    let mut tc_list = div().flex().flex_col().gap(px(5.0));
    if bc.trusted_clients.is_empty() {
        tc_list = tc_list.child(sec_note(
            "No external bar executables trusted yet (e.g. C:\\Program Files\\glzr.io\\Zebar\\zebar.exe).",
            t,
        ));
    } else {
        for (i, path) in bc.trusted_clients.iter().enumerate() {
            let e_rm = ent.clone();
            tc_list = tc_list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .bg(t.bg_pill)
                    .border_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(11.5))
                            .text_color(t.ink)
                            .child(path.display().to_string()),
                    )
                    .child(btn_danger(("tc-rm", i), "Remove", true, t, move |_, cx| {
                        e_rm.update(cx, |this, cx| {
                            this.store.config.bar_compat.trusted_clients.remove(i);
                            cx.notify();
                        });
                    })),
            );
        }
    }

    let core = quiet_list(
        vec![
            toggle_row(
                app,
                "bc-en",
                "Enable external bar server",
                "Restart MotionWM after changing this section",
                bc.enabled,
                t,
                cx,
                |this, _| {
                    this.store.config.bar_compat.enabled = !this.store.config.bar_compat.enabled;
                },
            ),
            text_row(
                app,
                "bc-addr",
                "Server address",
                "Local loopback IP and port",
                &bc.bind_addr,
                "127.0.0.1:6123",
                true,
                Some(168.0),
                t,
                window,
                cx,
                |this, v| {
                    this.store.config.bar_compat.bind_addr = v;
                },
            ),
        ],
        t,
    );

    let e_tog = ent;
    more_drawer(
        "drawer-bar-compat",
        "External status bars (Zebar, YASB, Caelestia)",
        "GlazeWM v3 compatible WebSocket server and trusted executable paths",
        if bc.enabled { "On" } else { "Off" },
        app.drawer_bar_compat,
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(core)
            .child(sec_head("Trusted bar executables", None, t))
            .child(tc_list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(text_input_box(
                        "tc-in",
                        &tc_fh,
                        tc_foc,
                        &app.new_trusted_client,
                        r"C:\Program Files\glzr.io\Zebar\zebar.exe",
                        true,
                        None,
                        t,
                        move |v, _, cx| {
                            e_tc_ed.update(cx, |this, cx| {
                                this.new_trusted_client = v;
                                cx.notify();
                            });
                        },
                        |_, _, _| {},
                        move |w, cx| e_tc_f.focus(w, cx),
                    ))
                    .child(btn_ghost("tc-add", "Add path", true, t, move |_, cx| {
                        e_tc_add.update(cx, |this, cx| {
                            let p = this.new_trusted_client.trim().to_owned();
                            if !p.is_empty() {
                                this.store
                                    .config
                                    .bar_compat
                                    .trusted_clients
                                    .push(PathBuf::from(p));
                                this.new_trusted_client.clear();
                            }
                            cx.notify();
                        });
                    })),
            )
            .into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_bar_compat = !this.drawer_bar_compat;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

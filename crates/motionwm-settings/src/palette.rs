//! Command palette index and `Ctrl+K` overlay view.

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgba,
};

use crate::app::{SettingsApp, Tab};
use crate::theme::Theme;
use crate::widgets::text_input_box;

pub struct PaletteEntry {
    pub title: &'static str,
    pub sub: &'static str,
    pub tab: Tab,
    pub open_drawer: Option<&'static str>,
}

pub const PALETTE_INDEX: &[PaletteEntry] = &[
    PaletteEntry {
        title: "Motion — Quick feel & curves",
        sub: "Balanced, Snappy, Fluid, Off presets",
        tab: Tab::Motion,
        open_drawer: None,
    },
    PaletteEntry {
        title: "All animation speeds & styles",
        sub: "Open, close, move, swap, scratchpad, border ms",
        tab: Tab::Motion,
        open_drawer: Some("motion_time"),
    },
    PaletteEntry {
        title: "Renderer & GPU performance",
        sub: "Hybrid GPU, texture cache, diagnostics",
        tab: Tab::Motion,
        open_drawer: Some("motion_gpu"),
    },
    PaletteEntry {
        title: "Layout style & 16 arrangements",
        sub: "Hyprland, Niri Strip, Tags, gaps",
        tab: Tab::Layout,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Master-stack & swallowing",
        sub: "default_nmaster, default_mfact, new_is_master, swallow_enabled",
        tab: Tab::Layout,
        open_drawer: Some("layout_master"),
    },
    PaletteEntry {
        title: "Scrolling strip & column widths",
        sub: "scrolling_columns, center_focused_column, stops",
        tab: Tab::Layout,
        open_drawer: Some("layout_scroll"),
    },
    PaletteEntry {
        title: "Workspaces, tags & starting layouts",
        sub: "local/max workspaces, workspace_modes",
        tab: Tab::Layout,
        open_drawer: Some("layout_ws"),
    },
    PaletteEntry {
        title: "Reserved screen space for status bars",
        sub: "Top, bottom, left, right margins (0–512 px)",
        tab: Tab::Layout,
        open_drawer: Some("layout_bars"),
    },
    PaletteEntry {
        title: "Special overlay & named scratchpads",
        sub: "Win+Alt+Space size & [[scratchpads]]",
        tab: Tab::Layout,
        open_drawer: Some("scratchpads"),
    },
    PaletteEntry {
        title: "Tag rules, named workspaces & auto-layouts",
        sub: "[[tag_rules]], [[workspaces]], [[auto_layouts]]",
        tab: Tab::Layout,
        open_drawer: Some("adv_tables"),
    },
    PaletteEntry {
        title: "Surfaces — Backdrops & borders",
        sub: "Mica, Mica Alt, Acrylic, Frosted, opacity",
        tab: Tab::Surfaces,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Drop shadows",
        sub: "shadows_enabled, blur radius, offsets, opacity",
        tab: Tab::Surfaces,
        open_drawer: Some("shadows"),
    },
    PaletteEntry {
        title: "Stacked group tab bars",
        sub: "stack_tabs, height, dark & light colors",
        tab: Tab::Surfaces,
        open_drawer: Some("stack_bars"),
    },
    PaletteEntry {
        title: "Grouped & Windows Light-mode borders",
        sub: "stacked & light border hex overrides",
        tab: Tab::Surfaces,
        open_drawer: Some("alt_borders"),
    },
    PaletteEntry {
        title: "External status bars (Zebar, YASB, Caelestia)",
        sub: "bar_compat WebSocket & trusted_clients",
        tab: Tab::Surfaces,
        open_drawer: Some("bar_compat"),
    },
    PaletteEntry {
        title: "Workspace overview",
        sub: "Focused border, visible screen padding, background blur, workspace names",
        tab: Tab::Surfaces,
        open_drawer: Some("overview"),
    },
    PaletteEntry {
        title: "Displays — Monitors & DPI",
        sub: "Live geometry, scaling, effective gaps",
        tab: Tab::Displays,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Input & Switcher",
        sub: "Mouse focus, Win+drag, steps, Alt+Tab, Jump labels",
        tab: Tab::Input,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Touchpad gestures",
        sub: "[gestures] multi-finger swipe & pinch bindings",
        tab: Tab::Input,
        open_drawer: Some("gestures"),
    },
    PaletteEntry {
        title: "Startup commands (exec_once)",
        sub: "Native executables launched once on session start",
        tab: Tab::Input,
        open_drawer: Some("exec_once"),
    },
    PaletteEntry {
        title: "Shortcuts — bindings & heat-map",
        sub: "Click to rebind, conflict detection, custom binds",
        tab: Tab::Shortcuts,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Window Rules — Float, ignore, route",
        sub: "6 presets, live tester, reorder, effects",
        tab: Tab::Rules,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Config TOML — Full file & pending diff",
        sub: "Validate, copy, reset defaults",
        tab: Tab::Toml,
        open_drawer: None,
    },
    PaletteEntry {
        title: "Split config files (imports)",
        sub: "imports & optional_imports",
        tab: Tab::Toml,
        open_drawer: Some("imports"),
    },
    PaletteEntry {
        title: "About — Version, Startup, Admin, Updates",
        sub: "Reload MotionWM & quick-start cheat sheet",
        tab: Tab::About,
        open_drawer: None,
    },
];

pub fn render_palette(
    app: &SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let q = app.palette_query.trim().to_ascii_lowercase();
    let matches: Vec<&PaletteEntry> = PALETTE_INDEX
        .iter()
        .filter(|e| {
            q.is_empty()
                || e.title.to_ascii_lowercase().contains(&q)
                || e.sub.to_ascii_lowercase().contains(&q)
        })
        .collect();
    let sel = if matches.is_empty() {
        0
    } else {
        app.palette_sel.min(matches.len() - 1)
    };

    let e_bg = ent.clone();
    let e_ed = ent.clone();
    let e_sub = ent.clone();
    let pf = app.palette_focus.clone();
    let matches_titles: Vec<&'static str> = matches.iter().map(|m| m.title).collect();

    let mut list = div()
        .id("pal-list")
        .track_scroll(&app.palette_scroll)
        .flex()
        .flex_col()
        .max_h(px(340.0))
        .overflow_y_scroll()
        .p(px(6.0))
        .gap(px(2.0));
    let rf_pick = app.root_focus.clone();
    for (idx, entry) in matches.iter().enumerate() {
        let active = idx == sel;
        let e_pick = ent.clone();
        let rf_p = rf_pick.clone();
        let title = entry.title;
        list = list.child(
            div()
                .id(("pal-item", idx))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(7.0))
                .bg(if active {
                    t.accent_soft
                } else {
                    rgba(0x00000000).into()
                })
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    if let Some(found) = PALETTE_INDEX.iter().find(|p| p.title == title) {
                        rf_p.focus(window, cx);
                        e_pick.update(cx, |this, cx| {
                            this.jump_to_palette(found);
                            cx.notify();
                        });
                    }
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(if active { t.accent_ink } else { t.ink })
                                .child(entry.title),
                        )
                        .child(
                            div()
                                .font_family(t.mono_family)
                                .text_size(px(10.5))
                                .text_color(t.ink_3)
                                .child(entry.tab.label()),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.3))
                        .text_color(t.ink_3)
                        .child(entry.sub),
                ),
        );
    }

    let rf_bg = app.root_focus.clone();
    let rf_ed = app.root_focus.clone();
    let rf_sub = app.root_focus.clone();
    let match_len = matches_titles.len();
    let e_nav = ent.clone();
    let e_esc = ent.clone();

    div()
        .id("pal-bg")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .items_start()
        .justify_center()
        .pt(px(96.0))
        .on_click(move |_, window, cx| {
            rf_bg.focus(window, cx);
            e_bg.update(cx, |this, cx| {
                this.palette_open = false;
                cx.notify();
            });
        })
        .on_key_down(
            move |ev: &gpui::KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "down" => {
                    e_nav.update(cx, |this, cx| {
                        if match_len > 0 {
                            this.palette_sel = (this.palette_sel + 1) % match_len;
                            this.palette_scroll.scroll_to_item(this.palette_sel);
                            cx.notify();
                        }
                    });
                    cx.stop_propagation();
                }
                "up" => {
                    e_nav.update(cx, |this, cx| {
                        if match_len > 0 {
                            this.palette_sel = (this.palette_sel + match_len - 1) % match_len;
                            this.palette_scroll.scroll_to_item(this.palette_sel);
                            cx.notify();
                        }
                    });
                    cx.stop_propagation();
                }
                "escape" => {
                    rf_ed.focus(window, cx);
                    e_esc.update(cx, |this, cx| {
                        this.palette_open = false;
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
                _ => {}
            },
        )
        .child(
            div()
                .id("pal-box")
                .w(px(540.0))
                .rounded(px(12.0))
                .bg(t.bg_card)
                .border_1()
                .border_color(t.line_hi)
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .p(px(12.0))
                        .border_b_1()
                        .border_color(t.line)
                        .child(text_input_box(
                            "pal-in",
                            &app.palette_focus,
                            app.palette_focus.is_focused(window),
                            &app.palette_query,
                            "Jump to any setting, drawer, material, layout, or tab...",
                            false,
                            None,
                            t,
                            move |v, _, cx| {
                                e_ed.update(cx, |this, cx| {
                                    this.palette_query = v;
                                    this.palette_sel = 0;
                                    this.palette_scroll.scroll_to_item(0);
                                    cx.notify();
                                });
                            },
                            move |_, window, cx| {
                                if let Some(title) = matches_titles.get(sel).copied()
                                    && let Some(found) =
                                        PALETTE_INDEX.iter().find(|p| p.title == title)
                                {
                                    rf_sub.focus(window, cx);
                                    e_sub.update(cx, |this, cx| {
                                        this.jump_to_palette(found);
                                        cx.notify();
                                    });
                                }
                            },
                            move |w, cx| pf.focus(w, cx),
                        )),
                )
                .child(list),
        )
        .into_any_element()
}

//! Collapsible Layout drawers: master-stack & swallowing, scrolling strip, workspaces/tags, bar margins, scratchpads, and tables.

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px};
use motionwm::config::{
    ColumnPercent, GapsSection, ScratchpadRule, ScrollingDirection, SizeAmount, TagRule,
    WorkspaceProfile,
};
use motionwm::model::{AutoLayout, LayoutMode};

use crate::app::SettingsApp;
use crate::form::{chip_strip, slider_row, text_row, toggle_row};
use crate::previews::layout_mode_label;
use crate::theme::Theme;
use crate::widgets::{
    btn_danger, btn_ghost, btn_primary, more_drawer, quiet_list, quiet_row, sec_head, sec_note,
    segmented_bar, tag_pill, text_input_box,
};

pub fn master_stack_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let l = app.store.config.layout.clone();
    let ent = cx.entity();
    let body = quiet_list(
        vec![
            slider_row(
                app,
                "l-nmaster",
                "Default master count",
                "Master windows in master-stack, center-tile, and deck layouts (1–8)",
                l.default_nmaster as f64,
                1.0,
                8.0,
                1.0,
                "",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.layout.default_nmaster = v.round().clamp(1.0, 8.0) as u8;
                },
            ),
            slider_row(
                app,
                "l-mfact",
                "Default master split",
                "Master area size percentage before resizing (10–90%)",
                l.default_mfact as f64,
                10.0,
                90.0,
                1.0,
                "%",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.layout.default_mfact = v.round().clamp(10.0, 90.0) as u8;
                },
            ),
            toggle_row(
                app,
                "l-new-master",
                "Insert new tiles as master",
                "Place newly opened tiled windows in slot 0 instead of after focus",
                l.new_is_master,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.new_is_master =
                        !this.store.config.layout.new_is_master;
                },
            ),
            toggle_row(
                app,
                "l-swallow",
                "Terminal swallowing",
                "Hide a managed terminal while a GUI child window it launched is open",
                l.swallow_enabled,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.swallow_enabled =
                        !this.store.config.layout.swallow_enabled;
                },
            ),
        ],
        t,
    );

    more_drawer(
        "drawer-layout-master",
        "Master-stack & swallowing",
        "Default master count, master split ratio, insertion order, and terminal swallowing",
        "4 options",
        app.drawer_layout_master,
        body.into_any_element(),
        t,
        move |_, cx| {
            ent.update(cx, |this, cx| {
                this.drawer_layout_master = !this.drawer_layout_master;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn scroll_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let l = app.store.config.layout.clone();
    let ent = cx.entity();
    let e_sd = ent.clone();
    let e_rm = ent.clone();
    let e_cw_ed = ent.clone();
    let e_cw_sub = ent.clone();
    let e_cw_add = ent.clone();
    let e_cw_rst = ent.clone();

    let col_fh = app.focus_for("col_width_add", cx);
    let col_foc = col_fh.is_focused(window);
    let e_cw_foc = col_fh.clone();
    let labels = l
        .column_widths
        .iter()
        .map(|w| format!("{:.2}%", f64::from(*w)))
        .collect();
    let chips = chip_strip(
        "cw-rm",
        labels,
        "At least one width required",
        t,
        move |idx, cx| {
            e_rm.update(cx, |this, cx| {
                if this.store.config.layout.column_widths.len() > 1 {
                    this.store.config.layout.column_widths.remove(idx);
                    cx.notify();
                }
            });
        },
    );

    let body = quiet_list(
        vec![
            slider_row(
                app,
                "l-sc-cols",
                "Columns on screen",
                "How many new columns fit across the display (1–8)",
                l.scrolling_columns as f64,
                1.0,
                8.0,
                1.0,
                "",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.layout.scrolling_columns = v.round() as usize;
                },
            ),
            quiet_row(
                "Scroll direction",
                "Auto scrolls down on portrait displays and right on landscape",
                segmented_bar(
                    "l-scroll-dir",
                    &[
                        (ScrollingDirection::Auto, "Auto"),
                        (ScrollingDirection::Right, "Right"),
                        (ScrollingDirection::Down, "Down"),
                    ],
                    l.scrolling_direction,
                    t,
                    move |v, _, cx| {
                        e_sd.update(cx, |this, cx| {
                            this.store.config.layout.scrolling_direction = v;
                            cx.notify();
                        });
                    },
                ),
                t,
            )
            .into_any_element(),
            toggle_row(
                app,
                "l-center-col",
                "Keep active column centered",
                "Always slides the focused column to the middle of the screen",
                l.center_focused_column,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.center_focused_column =
                        !this.store.config.layout.center_focused_column;
                },
            ),
            div()
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child("Width stops (Win+Alt+W)"),
                )
                .child(chips)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(text_input_box(
                            "cw-input",
                            &col_fh,
                            col_foc,
                            &app.new_col_width,
                            "e.g. 50 (10–100%)",
                            true,
                            Some(160.0),
                            t,
                            move |next, _, cx| {
                                e_cw_ed.update(cx, |this, cx| {
                                    this.new_col_width = next;
                                    cx.notify();
                                });
                            },
                            move |val, _, cx| {
                                e_cw_sub.update(cx, |this, cx| {
                                    this.add_column_width(&val, cx);
                                    cx.notify();
                                });
                            },
                            move |w, cx| e_cw_foc.focus(w, cx),
                        ))
                        .child(btn_ghost("cw-add", "Add", true, t, move |_, cx| {
                            e_cw_add.update(cx, |this, cx| {
                                let v = this.new_col_width.clone();
                                this.add_column_width(&v, cx);
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost("cw-rst", "Reset stops", true, t, move |_, cx| {
                            e_cw_rst.update(cx, |this, cx| {
                                this.store.config.layout.column_widths =
                                    [33.33, 50.0, 66.67, 83.33, 100.0]
                                        .into_iter()
                                        .filter_map(|v| ColumnPercent::try_from(v).ok())
                                        .collect();
                                cx.notify();
                            });
                        })),
                )
                .into_any_element(),
        ],
        t,
    );

    let e_tog = ent;
    more_drawer(
        "drawer-layout-scroll",
        "Scrolling strip & column widths",
        "Settings for Niri style and workspaces using the Scrolling layout",
        "4 options",
        app.drawer_layout_scroll,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_layout_scroll = !this.drawer_layout_scroll;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn workspaces_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let l = app.store.config.layout.clone();
    let ent = cx.entity();

    let mut rows = vec![
        slider_row(
            app,
            "l-loc-ws",
            "Starting workspaces per monitor",
            "How many workspaces exist at startup (1–10)",
            l.local_workspaces_per_monitor as f64,
            1.0,
            10.0,
            1.0,
            "",
            136.0,
            t,
            cx,
            |this, v, _| {
                let n = v.round().clamp(1.0, 10.0) as usize;
                let lay = &mut this.store.config.layout;
                lay.local_workspaces_per_monitor = n;
                lay.max_workspaces_per_monitor = lay.max_workspaces_per_monitor.max(n);
                if let Some(modes) = &mut lay.workspace_modes
                    && modes.len() < n
                {
                    modes.resize(n, lay.default_mode);
                }
            },
        ),
        slider_row(
            app,
            "l-max-ws",
            "Max workspaces (or tags) per monitor",
            "Upper limit per display (1–10)",
            l.max_workspaces_per_monitor as f64,
            1.0,
            10.0,
            1.0,
            "",
            136.0,
            t,
            cx,
            |this, v, cx| {
                let n = v.round().clamp(1.0, 10.0) as usize;
                let max_ref_ws = this
                    .store
                    .config
                    .workspaces
                    .iter()
                    .map(|p| usize::from(p.workspace))
                    .chain(
                        this.store
                            .config
                            .tag_rules
                            .iter()
                            .map(|r| usize::from(r.tag)),
                    )
                    .chain(
                        this.store
                            .config
                            .auto_layouts
                            .iter()
                            .map(|a| usize::from(a.workspace)),
                    )
                    .chain(
                        this.store
                            .config
                            .rules
                            .iter()
                            .filter_map(|r| match r.action {
                                motionwm::rules::WindowRuleAction::Route { workspace, .. } => {
                                    Some(usize::from(workspace))
                                }
                                motionwm::rules::WindowRuleAction::RouteTags { tags, .. } => {
                                    Some(usize::from(tags.highest_tag()))
                                }
                                _ => None,
                            }),
                    )
                    .max()
                    .unwrap_or(0);
                if n < max_ref_ws {
                    this.toast(
                        format!(
                            "Workspace/tag {max_ref_ws} is still referenced below — remove it first"
                        ),
                        true,
                        cx,
                    );
                    return;
                }
                let lay = &mut this.store.config.layout;
                lay.max_workspaces_per_monitor = n;
                lay.local_workspaces_per_monitor = lay.local_workspaces_per_monitor.min(n);
                if let Some(modes) = &mut lay.workspace_modes
                    && modes.len() > n
                {
                    modes.truncate(n);
                }
            },
        ),
        toggle_row(
            app,
            "l-pew",
            "Keep empty workspaces",
            "Stay open even after you close the last window in them",
            l.persistent_empty_workspaces,
            t,
            cx,
            |this, _| {
                this.store.config.layout.persistent_empty_workspaces =
                    !this.store.config.layout.persistent_empty_workspaces;
            },
        ),
        toggle_row(
            app,
            "l-wsm-on",
            "Per-workspace starting layouts",
            "Optionally assign each workspace a different default layout",
            l.workspace_modes.is_some(),
            t,
            cx,
            |this, _| {
                let lay = &mut this.store.config.layout;
                lay.workspace_modes = if lay.workspace_modes.is_some() {
                    None
                } else {
                    Some(vec![lay.default_mode; lay.local_workspaces_per_monitor])
                };
            },
        ),
    ];

    if let Some(modes) = &l.workspace_modes {
        for (i, &mode) in modes.iter().enumerate() {
            let e_cy = ent.clone();
            rows.push(
                quiet_row(
                    format!("Workspace {} starting layout", i + 1),
                    "Click to cycle through all 16 layouts",
                    btn_ghost(
                        ("ws-mode-cyc", i),
                        layout_mode_label(mode),
                        true,
                        t,
                        move |_, cx| {
                            e_cy.update(cx, |this, cx| {
                                if let Some(ms) = &mut this.store.config.layout.workspace_modes
                                    && let Some(slot) = ms.get_mut(i)
                                {
                                    *slot = slot.cycle(false);
                                }
                                cx.notify();
                            });
                        },
                    ),
                    t,
                )
                .into_any_element(),
            );
        }
    }

    let e_tog = ent;
    more_drawer(
        "drawer-layout-ws",
        "Workspaces, tags & starting layouts",
        "How many workspaces/tags each monitor gets, plus optional per-workspace starting layouts",
        "4 options",
        app.drawer_layout_ws,
        quiet_list(rows, t).into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_layout_ws = !this.drawer_layout_ws;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn reserved_bars_drawer(
    app: &SettingsApp,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let g = &app.store.config.gaps;
    let ent = cx.entity();
    let edge =
        |id: &'static str, title: &'static str, val: u32, apply: fn(&mut GapsSection, u32)| {
            slider_row(
                app,
                id,
                title,
                "DPI-scaled logical px (0–512)",
                val as f64,
                0.0,
                512.0,
                1.0,
                "px",
                160.0,
                t,
                cx,
                move |this, v, _| {
                    apply(&mut this.store.config.gaps, v.round() as u32);
                },
            )
        };
    more_drawer(
        "drawer-layout-bars",
        "Reserved screen space for status bars",
        "Manual padding (0–512 px) for bars that do not auto-connect (Zebar/YASB/Caelestia auto-reserve)",
        "4 edges",
        app.drawer_layout_bars,
        quiet_list(
            vec![
                edge("res-top", "Top bar margin", g.reserved_top_logical_px, |s, v| s.reserved_top_logical_px = v),
                edge("res-bot", "Bottom bar margin", g.reserved_bottom_logical_px, |s, v| s.reserved_bottom_logical_px = v),
                edge("res-left", "Left bar margin", g.reserved_left_logical_px, |s, v| s.reserved_left_logical_px = v),
                edge("res-right", "Right bar margin", g.reserved_right_logical_px, |s, v| s.reserved_right_logical_px = v),
            ],
            t,
        )
        .into_any_element(),
        t,
        move |_, cx| {
            ent.update(cx, |this, cx| {
                this.drawer_layout_bars = !this.drawer_layout_bars;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn scratchpads_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let sp = app.store.config.scratchpad.clone();
    let list = app.store.config.scratchpads.clone();
    let ent = cx.entity();
    let e_mode = ent.clone();
    let e_add = ent.clone();

    let mut items = div().flex().flex_col().gap(px(6.0));
    if list.is_empty() {
        items = items.child(sec_note(
            "No named scratchpads yet. Add one below (e.g. term / WindowsTerminal).",
            t,
        ));
    } else {
        for (idx, item) in list.iter().enumerate() {
            let e_rm = ent.clone();
            items = items.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(t.bg_pill)
                    .border_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(tag_pill(item.name.clone(), true, t))
                            .child(
                                div()
                                    .font_family(t.mono_family)
                                    .text_size(px(11.5))
                                    .text_color(t.ink_2)
                                    .child(
                                        item.process_equals
                                            .clone()
                                            .unwrap_or_else(|| "custom".to_owned()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.ink_3)
                                    .child(item.launch.clone().unwrap_or_default()),
                            ),
                    )
                    .child(btn_danger(
                        ("sp-rm", idx),
                        "Remove",
                        true,
                        t,
                        move |_, cx| {
                            e_rm.update(cx, |this, cx| {
                                this.store.config.scratchpads.remove(idx);
                                cx.notify();
                            });
                        },
                    )),
            );
        }
    }

    let spn_fh = app.focus_for("new_sp_name", cx);
    let spp_fh = app.focus_for("new_sp_proc", cx);
    let spl_fh = app.focus_for("new_sp_launch", cx);
    let (e_spn, e_spp, e_spl) = (ent.clone(), ent.clone(), ent.clone());
    let (e_spn_f, e_spp_f, e_spl_f) = (spn_fh.clone(), spp_fh.clone(), spl_fh.clone());

    let core = quiet_list(
        vec![
            quiet_row(
                "Special overlay layout",
                "Click to cycle tiling layout inside Win+Alt+Space overlay",
                btn_ghost(
                    "sp-mode",
                    layout_mode_label(sp.special_mode),
                    true,
                    t,
                    move |_, cx| {
                        e_mode.update(cx, |this, cx| {
                            this.store.config.scratchpad.special_mode =
                                this.store.config.scratchpad.special_mode.cycle(false);
                            cx.notify();
                        });
                    },
                ),
                t,
            )
            .into_any_element(),
            text_row(
                app,
                "sp-w",
                "Overlay width",
                "Percent (88%) or logical px (1200px)",
                &app.sp_width_draft.clone(),
                "88%",
                true,
                Some(120.0),
                t,
                window,
                cx,
                |this, v| {
                    this.sp_width_draft = v.clone();
                    if let Ok(amt) = SizeAmount::parse_str(&v) {
                        this.store.config.scratchpad.special_width = amt;
                    }
                },
            ),
            text_row(
                app,
                "sp-h",
                "Overlay height",
                "Percent (88%) or logical px (800px)",
                &app.sp_height_draft.clone(),
                "88%",
                true,
                Some(120.0),
                t,
                window,
                cx,
                |this, v| {
                    this.sp_height_draft = v.clone();
                    if let Ok(amt) = SizeAmount::parse_str(&v) {
                        this.store.config.scratchpad.special_height = amt;
                    }
                },
            ),
            toggle_row(
                app,
                "sp-autohide",
                "Hide when clicking away",
                "Automatically stash scratchpads when focus moves elsewhere",
                sp.auto_hide_on_focus_loss,
                t,
                cx,
                |this, _| {
                    this.store.config.scratchpad.auto_hide_on_focus_loss =
                        !this.store.config.scratchpad.auto_hide_on_focus_loss;
                },
            ),
        ],
        t,
    );

    let body = div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(core)
        .child(sec_head("Named scratchpads ([[scratchpads]])", None, t))
        .child(items)
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(text_input_box(
                    "new-sp-name",
                    &spn_fh,
                    spn_fh.is_focused(window),
                    &app.new_sp_name,
                    "name (e.g. term)",
                    true,
                    Some(130.0),
                    t,
                    move |v, _, cx| {
                        e_spn.update(cx, |this, cx| {
                            this.new_sp_name = v;
                            cx.notify();
                        });
                    },
                    |_, _, _| {},
                    move |w, cx| e_spn_f.focus(w, cx),
                ))
                .child(text_input_box(
                    "new-sp-proc",
                    &spp_fh,
                    spp_fh.is_focused(window),
                    &app.new_sp_proc,
                    "process_equals",
                    true,
                    Some(150.0),
                    t,
                    move |v, _, cx| {
                        e_spp.update(cx, |this, cx| {
                            this.new_sp_proc = v;
                            cx.notify();
                        });
                    },
                    |_, _, _| {},
                    move |w, cx| e_spp_f.focus(w, cx),
                ))
                .child(text_input_box(
                    "new-sp-launch",
                    &spl_fh,
                    spl_fh.is_focused(window),
                    &app.new_sp_launch,
                    "optional launch cmd",
                    true,
                    None,
                    t,
                    move |v, _, cx| {
                        e_spl.update(cx, |this, cx| {
                            this.new_sp_launch = v;
                            cx.notify();
                        });
                    },
                    |_, _, _| {},
                    move |w, cx| e_spl_f.focus(w, cx),
                ))
                .child(btn_primary("sp-add", "+ Add", true, t, move |_, cx| {
                    e_add.update(cx, |this, cx| {
                        let name = this.new_sp_name.trim().to_owned();
                        let proc_eq = this.new_sp_proc.trim().to_owned();
                        if name.is_empty() || proc_eq.is_empty() {
                            this.toast("Enter a name and process_equals first", true, cx);
                        } else if name.eq_ignore_ascii_case("unnamed")
                            || name.chars().any(char::is_whitespace)
                        {
                            this.toast(
                                "Scratchpad name cannot contain spaces or be 'unnamed'",
                                true,
                                cx,
                            );
                        } else if this
                            .store
                            .config
                            .scratchpads
                            .iter()
                            .any(|s| s.name.eq_ignore_ascii_case(&name))
                        {
                            this.toast(format!("Scratchpad '{name}' already exists"), true, cx);
                        } else {
                            let launch = (!this.new_sp_launch.trim().is_empty())
                                .then(|| this.new_sp_launch.trim().to_owned());
                            this.store.config.scratchpads.push(ScratchpadRule {
                                name,
                                patterns: Default::default(),
                                process_equals: Some(proc_eq),
                                process_prefix: None,
                                process_contains: None,
                                class_equals: None,
                                class_prefix: None,
                                title_equals: None,
                                title_contains: None,
                                launch,
                                width: Some(SizeAmount::Percent(7500)),
                                height: Some(SizeAmount::Percent(7000)),
                                centered: true,
                                topmost: true,
                                auto_hide_on_focus_loss: None,
                            });
                            this.new_sp_name.clear();
                            this.new_sp_proc.clear();
                            this.new_sp_launch.clear();
                            this.toast("Added scratchpad", false, cx);
                        }
                        cx.notify();
                    });
                })),
        );

    let e_tog = ent;
    more_drawer(
        "drawer-sp",
        "Special overlay & named scratchpads",
        "Configure Win+Alt+Space overlay size/layout and dropdown apps toggled with Alt+Shift+S",
        format!("{} named", list.len()),
        app.drawer_scratchpads,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_scratchpads = !this.drawer_scratchpads;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn advanced_tables_drawer(
    app: &SettingsApp,
    t: &Theme,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let cfg = &app.store.config;
    let default_mode = cfg.layout.default_mode;
    let ent = cx.entity();

    let mut tr_rows = div().flex().flex_col().gap(px(5.0));
    for (i, tr) in cfg.tag_rules.iter().enumerate() {
        let e_rm = ent.clone();
        let e_m = ent.clone();
        let e_nm = ent.clone();
        let e_mf = ent.clone();
        let e_nim = ent.clone();
        let nm_lbl = tr
            .nmaster
            .map_or_else(|| "Master: auto".to_owned(), |n| format!("Master: {n}"));
        let mf_lbl = tr
            .mfact
            .map_or_else(|| "Split: auto".to_owned(), |m| format!("Split: {m}%"));
        let nim_lbl = match tr.new_is_master {
            None => "New: auto",
            Some(true) => "New: master",
            Some(false) => "New: stack",
        };
        tr_rows = tr_rows.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(tag_pill(format!("Tag {}", tr.tag), true, t))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.ink)
                                .child(tr.name.clone().unwrap_or_else(|| "unnamed".to_owned())),
                        )
                        .child(btn_ghost(
                            ("tr-mode", i),
                            layout_mode_label(tr.mode.unwrap_or(default_mode)),
                            true,
                            t,
                            move |_, cx| {
                                e_m.update(cx, |this, cx| {
                                    let def = this.store.config.layout.default_mode;
                                    if let Some(row) = this.store.config.tag_rules.get_mut(i) {
                                        row.mode = Some(row.mode.unwrap_or(def).cycle(false));
                                    }
                                    cx.notify();
                                });
                            },
                        ))
                        .child(btn_ghost(("tr-nm", i), nm_lbl, true, t, move |_, cx| {
                            e_nm.update(cx, |this, cx| {
                                if let Some(row) = this.store.config.tag_rules.get_mut(i) {
                                    row.nmaster = match row.nmaster {
                                        None => Some(1),
                                        Some(n) if n < 8 => Some(n + 1),
                                        Some(_) => None,
                                    };
                                }
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost(("tr-mf", i), mf_lbl, true, t, move |_, cx| {
                            e_mf.update(cx, |this, cx| {
                                if let Some(row) = this.store.config.tag_rules.get_mut(i) {
                                    row.mfact = match row.mfact {
                                        None => Some(10),
                                        Some(m) if m < 90 => Some(((m / 10) + 1) * 10),
                                        Some(_) => None,
                                    };
                                }
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost(("tr-nim", i), nim_lbl, true, t, move |_, cx| {
                            e_nim.update(cx, |this, cx| {
                                if let Some(row) = this.store.config.tag_rules.get_mut(i) {
                                    row.new_is_master = match row.new_is_master {
                                        None => Some(true),
                                        Some(true) => Some(false),
                                        Some(false) => None,
                                    };
                                }
                                cx.notify();
                            });
                        })),
                )
                .child(btn_danger(("tr-rm", i), "Remove", true, t, move |_, cx| {
                    e_rm.update(cx, |this, cx| {
                        this.store.config.tag_rules.remove(i);
                        cx.notify();
                    });
                })),
        );
    }

    let mut ws_rows = div().flex().flex_col().gap(px(5.0));
    for (i, ws) in cfg.workspaces.iter().enumerate() {
        let (e_m, e_nm, e_mf, e_nim, e_rm) = (
            ent.clone(),
            ent.clone(),
            ent.clone(),
            ent.clone(),
            ent.clone(),
        );
        let nm_lbl = ws
            .nmaster
            .map_or_else(|| "Master: auto".to_owned(), |n| format!("Master: {n}"));
        let mf_lbl = ws
            .mfact
            .map_or_else(|| "Split: auto".to_owned(), |m| format!("Split: {m}%"));
        let nim_lbl = match ws.new_is_master {
            None => "New: auto",
            Some(true) => "New: master",
            Some(false) => "New: stack",
        };
        ws_rows = ws_rows.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(tag_pill(ws.name.clone(), true, t))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.ink_2)
                                .child(format!("WS {}", ws.workspace)),
                        )
                        .child(btn_ghost(
                            ("nws-mode", i),
                            layout_mode_label(ws.mode.unwrap_or(default_mode)),
                            true,
                            t,
                            move |_, cx| {
                                e_m.update(cx, |this, cx| {
                                    let def = this.store.config.layout.default_mode;
                                    if let Some(row) = this.store.config.workspaces.get_mut(i) {
                                        row.mode = Some(row.mode.unwrap_or(def).cycle(false));
                                    }
                                    cx.notify();
                                });
                            },
                        ))
                        .child(btn_ghost(("nws-nm", i), nm_lbl, true, t, move |_, cx| {
                            e_nm.update(cx, |this, cx| {
                                if let Some(row) = this.store.config.workspaces.get_mut(i) {
                                    row.nmaster = match row.nmaster {
                                        None => Some(1),
                                        Some(n) if n < 8 => Some(n + 1),
                                        Some(_) => None,
                                    };
                                }
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost(("nws-mf", i), mf_lbl, true, t, move |_, cx| {
                            e_mf.update(cx, |this, cx| {
                                if let Some(row) = this.store.config.workspaces.get_mut(i) {
                                    row.mfact = match row.mfact {
                                        None => Some(10),
                                        Some(m) if m < 90 => Some(((m / 10) + 1) * 10),
                                        Some(_) => None,
                                    };
                                }
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost(("nws-nim", i), nim_lbl, true, t, move |_, cx| {
                            e_nim.update(cx, |this, cx| {
                                if let Some(row) = this.store.config.workspaces.get_mut(i) {
                                    row.new_is_master = match row.new_is_master {
                                        None => Some(true),
                                        Some(true) => Some(false),
                                        Some(false) => None,
                                    };
                                }
                                cx.notify();
                            });
                        })),
                )
                .child(btn_danger(
                    ("nws-rm", i),
                    "Remove",
                    true,
                    t,
                    move |_, cx| {
                        e_rm.update(cx, |this, cx| {
                            this.store.config.workspaces.remove(i);
                            cx.notify();
                        });
                    },
                )),
        );
    }

    let mut al_rows = div().flex().flex_col().gap(px(5.0));
    for (i, al) in cfg.auto_layouts.iter().enumerate() {
        let e_rm = ent.clone();
        al_rows = al_rows.child(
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
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(tag_pill(
                            format!("WS {} · ≥{} tiles", al.workspace, al.min_tiles),
                            true,
                            t,
                        ))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.ink)
                                .child(layout_mode_label(al.mode)),
                        ),
                )
                .child(btn_danger(("al-rm", i), "Remove", true, t, move |_, cx| {
                    e_rm.update(cx, |this, cx| {
                        this.store.config.auto_layouts.remove(i);
                        cx.notify();
                    });
                })),
        );
    }

    let (e_tr, e_ws, e_al, e_tog) = (ent.clone(), ent.clone(), ent.clone(), ent);
    let body = div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(sec_head(
                    "Tag rules ([[tag_rules]])",
                    Some(
                        btn_ghost("add-tr", "+ Add tag rule", true, t, move |_, cx| {
                            e_tr.update(cx, |this, cx| {
                                let max_ws =
                                    this.store.config.layout.max_workspaces_per_monitor as u8;
                                let Some(next_tag) = (1..=max_ws).find(|tag| {
                                    !this
                                        .store
                                        .config
                                        .tag_rules
                                        .iter()
                                        .any(|r| r.monitor.is_none() && r.tag == *tag)
                                }) else {
                                    this.toast(
                                        "Every tag up to the maximum already has a rule",
                                        true,
                                        cx,
                                    );
                                    return;
                                };
                                this.store.config.tag_rules.push(TagRule {
                                    tag: next_tag,
                                    monitor: None,
                                    name: Some(format!("tag{next_tag}")),
                                    mode: Some(LayoutMode::Scrolling),
                                    smart_gaps: None,
                                    scrolling_columns: None,
                                    scrolling_direction: None,
                                    inner_logical_px: None,
                                    outer_logical_px: None,
                                    nmaster: None,
                                    mfact: None,
                                    new_is_master: None,
                                });
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    ),
                    t,
                ))
                .child(tr_rows),
        )
        .child(
            div()
                .border_t_1()
                .border_color(t.line)
                .pt(px(12.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(sec_head(
                    "Named workspaces ([[workspaces]])",
                    Some(
                        btn_ghost("add-ws", "+ Add workspace", true, t, move |_, cx| {
                            e_ws.update(cx, |this, cx| {
                                let max_ws =
                                    this.store.config.layout.max_workspaces_per_monitor as u8;
                                let Some(next_ws) = (1..=max_ws).find(|w| {
                                    !this
                                        .store
                                        .config
                                        .workspaces
                                        .iter()
                                        .any(|p| p.monitor.is_none() && p.workspace == *w)
                                }) else {
                                    this.toast(
                                        "Every workspace up to the maximum already exists",
                                        true,
                                        cx,
                                    );
                                    return;
                                };
                                let mut name_idx = usize::from(next_ws);
                                let name = loop {
                                    let cand = format!("ws{name_idx}");
                                    if !this
                                        .store
                                        .config
                                        .workspaces
                                        .iter()
                                        .any(|p| p.name.eq_ignore_ascii_case(&cand))
                                    {
                                        break cand;
                                    }
                                    name_idx += 1;
                                };
                                this.store.config.workspaces.push(WorkspaceProfile {
                                    name,
                                    monitor: None,
                                    workspace: next_ws,
                                    mode: Some(LayoutMode::Scrolling),
                                    smart_gaps: None,
                                    scrolling_columns: None,
                                    scrolling_direction: None,
                                    inner_logical_px: None,
                                    outer_logical_px: None,
                                    nmaster: None,
                                    mfact: None,
                                    new_is_master: None,
                                });
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    ),
                    t,
                ))
                .child(ws_rows),
        )
        .child(
            div()
                .border_t_1()
                .border_color(t.line)
                .pt(px(12.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(sec_head(
                    "Auto-layouts by window count ([[auto_layouts]])",
                    Some(
                        btn_ghost("add-al", "+ Add auto-layout", true, t, move |_, cx| {
                            e_al.update(cx, |this, cx| {
                                let mut min_tiles: usize = 2;
                                while this.store.config.auto_layouts.iter().any(|a| {
                                    a.monitor.is_none()
                                        && a.workspace == 1
                                        && a.min_tiles == min_tiles
                                }) {
                                    min_tiles += 1;
                                }
                                this.store.config.auto_layouts.push(AutoLayout {
                                    monitor: None,
                                    workspace: 1,
                                    min_tiles,
                                    mode: LayoutMode::VerticalStack,
                                });
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    ),
                    t,
                ))
                .child(al_rows),
        );

    more_drawer(
        "drawer-adv-tables",
        "Tag rules, named workspaces & auto-layouts",
        "Per-tag layouts for Tags mode, named workspaces for shortcuts, and automatic layout switches",
        "3 tables",
        app.drawer_adv_tables,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_adv_tables = !this.drawer_adv_tables;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

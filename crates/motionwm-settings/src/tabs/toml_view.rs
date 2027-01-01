//! Config (`config.toml`) tab: live diff/full preview, validation, copy/reset, and import lists.

use gpui::{
    AnyElement, ClipboardItem, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgba,
};

use crate::app::SettingsApp;
use crate::store::DiffKind;
use crate::theme::{Theme, with_alpha};
use crate::widgets::{
    BannerKind, btn_danger, btn_ghost, helper_bar, more_drawer, page_head, sec_head, sec_note,
    segmented_bar, text_input_box,
};

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let diff_mode = app.toml_diff_mode;
    let e_seg = ent.clone();
    let seg = segmented_bar(
        "toml-mode",
        &[(false, "Full file"), (true, "Pending diff")],
        diff_mode,
        t,
        move |v, _, cx| {
            e_seg.update(cx, |this, cx| {
                this.toml_diff_mode = v;
                cx.notify();
            });
        },
    );

    let full_toml = app.cached_full_toml.clone();
    let diff_lines = if diff_mode {
        app.cached_diff_lines.clone()
    } else {
        Vec::new()
    };

    let mut code_body = div().flex().flex_col().w_full().py(px(8.0));
    if diff_mode {
        if diff_lines.is_empty() {
            code_body = code_body.child(
                div()
                    .px(px(16.0))
                    .py(px(22.0))
                    .font_family(t.mono_family)
                    .text_size(px(12.0))
                    .text_color(t.ink_3)
                    .child("No pending changes — your settings match config.toml."),
            );
        } else {
            for line in &diff_lines {
                let (bg, fg, prefix, no_txt) = match line.kind {
                    DiffKind::Context => (
                        rgba(0x00000000).into(),
                        t.ink_2,
                        " ",
                        line.new_no.map(|n| n.to_string()).unwrap_or_default(),
                    ),
                    DiffKind::Removed => (
                        with_alpha(t.err, 0.14),
                        t.err,
                        "−",
                        line.old_no.map(|n| n.to_string()).unwrap_or_default(),
                    ),
                    DiffKind::Added => (
                        with_alpha(t.ok, 0.13),
                        t.ok,
                        "+",
                        line.new_no.map(|n| n.to_string()).unwrap_or_default(),
                    ),
                };
                code_body = code_body.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .py(px(1.5))
                        .bg(bg)
                        .font_family(t.mono_family)
                        .text_size(px(11.5))
                        .line_height(px(17.5))
                        .child(
                            div()
                                .w(px(30.0))
                                .flex()
                                .justify_end()
                                .text_color(t.ink_3)
                                .child(no_txt),
                        )
                        .child(div().w(px(10.0)).text_color(fg).child(prefix))
                        .child(
                            div()
                                .text_color(fg)
                                .whitespace_nowrap()
                                .child(line.text.clone()),
                        ),
                );
            }
        }
    } else {
        for (idx, line) in full_toml.lines().enumerate() {
            let trimmed = line.trim_start();
            let line_col = if trimmed.starts_with('#') {
                t.ink_3
            } else if trimmed.starts_with('[') {
                t.accent_ink
            } else {
                t.ink
            };
            code_body = code_body.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .px(px(12.0))
                    .py(px(1.0))
                    .font_family(t.mono_family)
                    .text_size(px(11.5))
                    .line_height(px(17.0))
                    .child(
                        div()
                            .w(px(32.0))
                            .flex()
                            .justify_end()
                            .text_color(t.ink_3)
                            .child(format!("{}", idx + 1)),
                    )
                    .child(
                        div()
                            .text_color(line_col)
                            .whitespace_nowrap()
                            .child(line.to_owned()),
                    ),
            );
        }
    }

    let e_val = ent.clone();
    let e_copy = ent.clone();
    let e_rst = ent.clone();
    let full_for_copy = full_toml.clone();

    let code_card = div()
        .flex()
        .flex_col()
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .px(px(14.0))
                .py(px(9.0))
                .bg(t.bg_pill)
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .min_w_0()
                        .child(
                            div()
                                .font_family(t.mono_family)
                                .text_size(px(12.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("config.toml"),
                        )
                        .child(
                            div()
                                .font_family(t.mono_family)
                                .text_size(px(11.0))
                                .text_color(t.ink_3)
                                .child(app.store.path.display().to_string()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .child(btn_ghost("t-val", "Validate", true, t, move |_, cx| {
                            e_val.update(cx, |this, cx| {
                                this.run_validate(cx);
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost("t-copy", "Copy", true, t, move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(full_for_copy.clone()));
                            e_copy.update(cx, |this, cx| {
                                this.toast("Copied TOML to clipboard", false, cx);
                                cx.notify();
                            });
                        }))
                        .child(btn_ghost(
                            "t-rst",
                            "Reset defaults",
                            true,
                            t,
                            move |_, cx| {
                                e_rst.update(cx, |this, cx| {
                                    this.store.reset_to_defaults();
                                    this.sync_drafts_from_config();
                                    this.toml_validation = None;
                                    this.toast(
                                        "Loaded MotionWM defaults (not saved yet)",
                                        false,
                                        cx,
                                    );
                                    cx.notify();
                                });
                            },
                        )),
                ),
        )
        .child(
            div()
                .id("toml-scroll")
                .max_h(px(460.0))
                .overflow_y_scroll()
                .child(code_body),
        );

    // ── Imports drawer ──
    let imp_count = app.store.config.imports.len() + app.store.config.optional_imports.len();
    let imp_fh = app.focus_for("imp_add", cx);
    let oimp_fh = app.focus_for("oimp_add", cx);
    let e_imp_ed = ent.clone();
    let e_oimp_ed = ent.clone();
    let e_imp_f = imp_fh.clone();
    let e_oimp_f = oimp_fh.clone();
    let e_imp_add = ent.clone();
    let e_oimp_add = ent.clone();

    let mut imp_list = div().flex().flex_col().gap(px(5.0));
    for (i, p) in app.store.config.imports.iter().enumerate() {
        let e_rm = ent.clone();
        imp_list = imp_list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .child(
                    div()
                        .font_family(t.mono_family)
                        .text_size(px(11.5))
                        .text_color(t.ink)
                        .child(p.clone()),
                )
                .child(btn_danger(
                    ("imp-rm", i),
                    "Remove",
                    true,
                    t,
                    move |_, cx| {
                        e_rm.update(cx, |this, cx| {
                            this.store.config.imports.remove(i);
                            cx.notify();
                        });
                    },
                )),
        );
    }

    let mut oimp_list = div().flex().flex_col().gap(px(5.0));
    for (i, p) in app.store.config.optional_imports.iter().enumerate() {
        let e_rm = ent.clone();
        oimp_list = oimp_list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(t.bg_pill)
                .border_1()
                .border_color(t.line)
                .child(
                    div()
                        .font_family(t.mono_family)
                        .text_size(px(11.5))
                        .text_color(t.ink)
                        .child(p.clone()),
                )
                .child(btn_danger(
                    ("oimp-rm", i),
                    "Remove",
                    true,
                    t,
                    move |_, cx| {
                        e_rm.update(cx, |this, cx| {
                            this.store.config.optional_imports.remove(i);
                            cx.notify();
                        });
                    },
                )),
        );
    }

    let e_dr = ent.clone();
    let drawer_imp = more_drawer(
        "drawer-imports",
        "Split config files (imports / optional_imports)",
        "Load extra TOML files like theme.toml or rules/*.toml before overrides in config.toml",
        format!("{imp_count} files"),
        app.drawer_imports,
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(sec_head(
                "Required imports",
                Some(sec_note("Missing literal paths error on check-config", t).into_any_element()),
                t,
            ))
            .child(imp_list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(text_input_box(
                        "imp-in",
                        &imp_fh,
                        imp_fh.is_focused(window),
                        &app.new_import,
                        "e.g. theme.toml or rules/*.toml",
                        true,
                        None,
                        t,
                        move |v, _, cx| {
                            e_imp_ed.update(cx, |this, cx| {
                                this.new_import = v;
                                cx.notify();
                            });
                        },
                        |_, _, _| {},
                        move |w, cx| {
                            e_imp_f.focus(w, cx);
                        },
                    ))
                    .child(btn_ghost("imp-add", "Add", true, t, move |_, cx| {
                        e_imp_add.update(cx, |this, cx| {
                            let s = this.new_import.trim().to_owned();
                            if !s.is_empty() {
                                this.store.config.imports.push(s);
                                this.new_import.clear();
                            }
                            cx.notify();
                        });
                    })),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(t.line)
                    .pt(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(sec_head(
                        "Optional imports",
                        Some(sec_note("Missing paths are skipped silently", t).into_any_element()),
                        t,
                    ))
                    .child(oimp_list)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(text_input_box(
                                "oimp-in",
                                &oimp_fh,
                                oimp_fh.is_focused(window),
                                &app.new_opt_import,
                                "e.g. local.toml",
                                true,
                                None,
                                t,
                                move |v, _, cx| {
                                    e_oimp_ed.update(cx, |this, cx| {
                                        this.new_opt_import = v;
                                        cx.notify();
                                    });
                                },
                                |_, _, _| {},
                                move |w, cx| {
                                    e_oimp_f.focus(w, cx);
                                },
                            ))
                            .child(btn_ghost("oimp-add", "Add", true, t, move |_, cx| {
                                e_oimp_add.update(cx, |this, cx| {
                                    let s = this.new_opt_import.trim().to_owned();
                                    if !s.is_empty() {
                                        this.store.config.optional_imports.push(s);
                                        this.new_opt_import.clear();
                                    }
                                    cx.notify();
                                });
                            })),
                    ),
            )
            .into_any_element(),
        t,
        move |_, cx| {
            e_dr.update(cx, |this, cx| {
                this.drawer_imports = !this.drawer_imports;
                cx.notify();
            });
        },
    );

    let mut page = div()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(page_head(
            "Config",
            "Live preview of every setting, rule, shortcut, and import — saved atomically with config.toml.bak.",
            Some(seg.into_any_element()),
            t,
        ));
    if let Some(err) = &app.store.parse_error {
        let e_rl = ent.clone();
        page = page.child(helper_bar(
            BannerKind::Err,
            format!("Existing config.toml failed to parse: {err}. Saving is blocked to preserve your file — fix or move it, then reload."),
            Some(
                btn_ghost("t-reload-broken", "Reload from disk", true, t, move |_, cx| {
                    e_rl.update(cx, |this, cx| {
                        this.store.reload_from_disk();
                        this.toml_validation = None;
                        this.sync_drafts_from_config();
                        this.toast("Reloaded config.toml from disk", false, cx);
                        cx.notify();
                    });
                })
                .into_any_element(),
            ),
            t,
        ));
    }
    if let Some(res) = &app.toml_validation {
        match res {
            Ok(msg) => page = page.child(helper_bar(BannerKind::Ok, msg.clone(), None, t)),
            Err(msg) => {
                let action = if msg.contains("changed on disk")
                    || msg.contains("created on disk")
                    || msg.contains("deleted on disk")
                {
                    let e_rl = ent.clone();
                    Some(
                        btn_ghost(
                            "t-reload-disk",
                            "Reload from disk",
                            true,
                            t,
                            move |_, cx| {
                                e_rl.update(cx, |this, cx| {
                                    this.store.reload_from_disk();
                                    this.sync_drafts_from_config();
                                    this.toml_validation = None;
                                    this.toast("Reloaded config.toml from disk", false, cx);
                                    cx.notify();
                                });
                            },
                        )
                        .into_any_element(),
                    )
                } else {
                    None
                };
                page = page.child(helper_bar(BannerKind::Err, msg.clone(), action, t));
            }
        }
    }
    page.child(code_card).child(drawer_imp).into_any_element()
}

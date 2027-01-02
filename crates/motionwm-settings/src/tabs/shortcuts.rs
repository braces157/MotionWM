//! Shortcuts tab: searchable catalog, keyboard heatmap, live key capture,
//! conflict banner, and custom bind editor.

use std::collections::HashSet;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use motionwm::config::LayoutStyle;

use crate::app::SettingsApp;
use crate::shortcuts_data::{
    KB_ROWS, ShortcutCat, add_custom_binding, chord_tokens, custom_bindings_with_resolved,
    find_conflict_with_resolved, rebind_shortcut_from, resolve_shortcuts_with_state,
    table_for_style_mut,
};
use crate::theme::{Theme, with_alpha};
use crate::widgets::{
    BannerKind, btn_danger, btn_ghost, btn_primary, helper_bar, kbd_badge, page_head, quiet_list,
    segmented_bar, tag_pill, text_input_box,
};

fn format_recorded_chord(ev: &KeyDownEvent) -> Option<String> {
    let ks = &ev.keystroke;
    let raw_key = ks.key.as_str();
    let lower = raw_key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "shift" | "control" | "ctrl" | "alt" | "super" | "meta" | "win" | "lwin" | "rwin"
    ) {
        return None;
    }
    let mut parts = Vec::new();
    if ks.modifiers.platform {
        parts.push("Win".to_owned());
    }
    if ks.modifiers.control {
        parts.push("Ctrl".to_owned());
    }
    if ks.modifiers.alt {
        parts.push("Alt".to_owned());
    }
    if ks.modifiers.shift {
        parts.push("Shift".to_owned());
    }
    if !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt {
        return None;
    }
    let key_name = match lower.as_str() {
        "left" => "Left".to_owned(),
        "right" => "Right".to_owned(),
        "up" => "Up".to_owned(),
        "down" => "Down".to_owned(),
        "enter" | "return" => "Enter".to_owned(),
        "space" => "Space".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        "tab" => "Tab".to_owned(),
        "," | "comma" => "Comma".to_owned(),
        "." | "period" => "Period".to_owned(),
        "`" | "grave" => "Grave".to_owned(),
        "=" | "plus" => "Plus".to_owned(),
        "-" | "minus" => "Minus".to_owned(),
        "[" => "[".to_owned(),
        "]" => "]".to_owned(),
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => {
            let mut c = other.chars();
            let first = c.next()?;
            first.to_ascii_uppercase().to_string() + c.as_str()
        }
    };
    parts.push(key_name);
    Some(parts.join("+"))
}

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let sc_style = app.sc_style;
    let sc_cat = app.sc_cat;
    let query = app.sc_query.trim().to_ascii_lowercase();
    let rec_id = app.sc_recording;

    let ent_st = ent.clone();
    let style_seg = segmented_bar(
        "sc-style",
        &[
            (LayoutStyle::Hyprland, "Hyprland"),
            (LayoutStyle::Niri, "Niri"),
            (LayoutStyle::Tags, "Tags"),
        ],
        sc_style,
        t,
        move |val, _, cx| {
            ent_st.update(cx, |this, cx| {
                this.sc_style = val;
                this.stop_shortcut_capture();
                this.sc_conflict = None;
                this.sc_row_chords.clear();
                this.sc_cleared_rows.clear();
                cx.notify();
            });
        },
    );

    // Gather effective shortcuts for active style & compute heat-map key usage
    let applicable: Vec<_> = app
        .default_shortcuts
        .iter()
        .filter(|e| e.scope.applies_to(sc_style))
        .cloned()
        .collect();
    let resolved = resolve_shortcuts_with_state(
        &app.store.config,
        sc_style,
        &app.default_shortcuts,
        &app.sc_row_chords,
        &app.sc_cleared_rows,
    );
    let mut used_tokens: HashSet<String> = HashSet::new();
    let mut hot_tokens: HashSet<String> = HashSet::new();
    for entry in &applicable {
        if let Some(keys) = resolved.get(&entry.id).and_then(Option::as_deref) {
            let toks = chord_tokens(keys);
            if app.sc_hovered == Some(entry.id) {
                for tk in &toks {
                    hot_tokens.insert(tk.clone());
                }
            }
            for tk in toks {
                used_tokens.insert(tk);
            }
        }
    }

    // ── Physical Keyboard Heat-Map ──
    let mut kb_el = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .p(px(14.0))
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .mb(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink_2)
                        .child(format!("Keys in use ({})", applicable.len())),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .text_size(px(11.0))
                        .text_color(t.ink_3)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .size(px(8.0))
                                        .rounded(px(2.0))
                                        .bg(t.accent_soft)
                                        .border_1()
                                        .border_color(with_alpha(t.accent, 0.5)),
                                )
                                .child("Bound"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(div().size(px(8.0)).rounded(px(2.0)).bg(t.accent))
                                .child("Hovered"),
                        ),
                ),
        );

    for row in KB_ROWS {
        let mut r_el = div().flex().flex_row().gap(px(4.0)).w_full();
        for &(lbl, weight) in *row {
            let is_hot = hot_tokens.contains(lbl);
            let is_used = used_tokens.contains(lbl);
            let (bg, border, fg) = if is_hot {
                (
                    t.accent,
                    t.accent,
                    if t.is_light {
                        rgb(0xffffff).into()
                    } else {
                        rgb(0x04121c).into()
                    },
                )
            } else if is_used {
                (t.accent_soft, with_alpha(t.accent, 0.35), t.accent_ink)
            } else {
                (t.key_bg, t.key_border, t.ink_3)
            };
            r_el = r_el.child(
                div()
                    .flex_basis(px(0.0))
                    .flex_grow(weight)
                    .min_w(px(24.0 * weight))
                    .h(px(28.0))
                    .rounded(px(5.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .font_family(t.mono_family)
                    .text_size(px(10.0))
                    .font_weight(if is_hot {
                        gpui::FontWeight::BOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .text_color(fg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(lbl),
            );
        }
        kb_el = kb_el.child(r_el);
    }

    // ── Conflict Banner ──
    let conflict_el = app
        .sc_conflict
        .clone()
        .map(|(entry_id, new_keys, conflict_desc)| {
            let e_cancel = ent.clone();
            let e_replace = ent.clone();
            helper_bar(
                BannerKind::Warn,
                format!("'{new_keys}' is already bound to: {conflict_desc}. Replace it?"),
                Some(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .child(btn_ghost(
                            "sc-cf-cancel",
                            "Cancel",
                            true,
                            t,
                            move |_, cx| {
                                e_cancel.update(cx, |this, cx| {
                                    this.sc_conflict = None;
                                    cx.notify();
                                });
                            },
                        ))
                        .child(btn_primary(
                            "sc-cf-rep",
                            "Replace existing",
                            true,
                            t,
                            move |_, cx| {
                                e_replace.update(cx, |this, cx| {
                                    let style = this.sc_style;
                                    if let Some(target) = this
                                        .default_shortcuts
                                        .iter()
                                        .find(|e| e.id == entry_id)
                                        .cloned()
                                    {
                                        // Unbind the conflicting default shortcut using the displayed stateful map
                                        let norm = crate::shortcuts_data::norm_chord(&new_keys);
                                        let cur_res = resolve_shortcuts_with_state(
                                            &this.store.config,
                                            style,
                                            &this.default_shortcuts,
                                            &this.sc_row_chords,
                                            &this.sc_cleared_rows,
                                        );
                                        let conflicts: Vec<_> = this
                                            .default_shortcuts
                                            .iter()
                                            .filter(|e| {
                                                e.scope.applies_to(style) && e.id != entry_id
                                            })
                                            .filter(|e| {
                                                cur_res
                                                    .get(&e.id)
                                                    .and_then(Option::as_deref)
                                                    .is_some_and(|k| {
                                                        crate::shortcuts_data::norm_chord(k) == norm
                                                    })
                                            })
                                            .cloned()
                                            .collect();
                                        for c in conflicts {
                                            let c_prev =
                                                cur_res.get(&c.id).and_then(Option::as_deref);
                                            rebind_shortcut_from(
                                                &mut this.store.config,
                                                style,
                                                &this.default_shortcuts,
                                                &c,
                                                c_prev,
                                                None,
                                            );
                                            this.sc_row_chords.remove(&c.id);
                                            this.sc_cleared_rows.insert(c.id);
                                        }
                                        let t_prev =
                                            cur_res.get(&target.id).and_then(Option::as_deref);
                                        rebind_shortcut_from(
                                            &mut this.store.config,
                                            style,
                                            &this.default_shortcuts,
                                            &target,
                                            t_prev,
                                            Some(&new_keys),
                                        );
                                        this.sc_cleared_rows.remove(&target.id);
                                        this.sc_row_chords.insert(target.id, new_keys.clone());
                                        this.toast(format!("Rebound to {new_keys}"), false, cx);
                                    }
                                    this.sc_conflict = None;
                                    cx.notify();
                                });
                            },
                        ))
                        .into_any_element(),
                ),
                t,
            )
        });

    // ── Toolbar: filter + category + + Custom bind ──
    let flt_fh = app.focus_for("sc_filter", cx);
    let e_flt_ed = ent.clone();
    let e_flt_f = flt_fh.clone();
    let e_cat = ent.clone();
    let e_ck_tog = ent.clone();
    let cat_opts: Vec<_> = ShortcutCat::ALL.iter().map(|c| (*c, c.label())).collect();

    let toolbar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .flex_wrap()
        .child(text_input_box(
            "sc-filter",
            &flt_fh,
            flt_fh.is_focused(window),
            &app.sc_query,
            "Filter shortcuts (focus, resize, scratchpad, tag, wheel)...",
            false,
            None,
            t,
            move |v, _, cx| {
                e_flt_ed.update(cx, |this, cx| {
                    this.sc_query = v;
                    cx.notify();
                });
            },
            |_, _, _| {},
            move |w, cx| {
                e_flt_f.focus(w, cx);
            },
        ))
        .child(segmented_bar(
            "sc-cat",
            &cat_opts,
            sc_cat,
            t,
            move |c, _, cx| {
                e_cat.update(cx, |this, cx| {
                    this.sc_cat = c;
                    cx.notify();
                });
            },
        ))
        .child(btn_ghost(
            "sc-ck-btn",
            "+ Custom bind",
            false,
            t,
            move |_, cx| {
                e_ck_tog.update(cx, |this, cx| {
                    this.sc_custom_open = !this.sc_custom_open;
                    cx.notify();
                });
            },
        ));

    // ── Custom Bind Drawer ──
    let custom_drawer = if app.sc_custom_open {
        let ck_k_fh = app.focus_for("ck_keys", cx);
        let ck_c_fh = app.focus_for("ck_cmd", cx);
        let e_ck_k = ent.clone();
        let e_ck_c = ent.clone();
        let e_ck_kf = ck_k_fh.clone();
        let e_ck_cf = ck_c_fh.clone();
        let e_ck_sc = ent.clone();
        let e_ck_add = ent.clone();
        let e_ck_can = ent.clone();

        let examples = [
            ("Alt+Grave", "focus --recent-window"),
            ("Win+MouseMiddle", "close"),
            ("Ctrl+Alt+WheelDown", "focus --next-workspace"),
            ("Win+Alt+D", "mode panes"),
        ];
        let mut ex_row = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, (k, c)) in examples.into_iter().enumerate() {
            let e_ex = ent.clone();
            ex_row = ex_row.child(btn_ghost(("ck-ex", idx), k, true, t, move |_, cx| {
                e_ex.update(cx, |this, cx| {
                    this.ck_keys = k.to_owned();
                    this.ck_cmd = c.to_owned();
                    cx.notify();
                });
            }));
        }

        Some(
            div()
                .p(px(14.0))
                .rounded(px(12.0))
                .bg(t.bg_card)
                .border_1()
                .border_color(t.line_hi)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(text_input_box(
                            "ck-keys",
                            &ck_k_fh,
                            ck_k_fh.is_focused(window),
                            &app.ck_keys,
                            "Win+MouseMiddle / Ctrl+Alt+WheelUp",
                            true,
                            Some(250.0),
                            t,
                            move |v, _, cx| {
                                e_ck_k.update(cx, |this, cx| {
                                    this.ck_keys = v;
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_ck_kf.focus(w, cx);
                            },
                        ))
                        .child(text_input_box(
                            "ck-cmd",
                            &ck_c_fh,
                            ck_c_fh.is_focused(window),
                            &app.ck_cmd,
                            "focus --next-workspace",
                            true,
                            None,
                            t,
                            move |v, _, cx| {
                                e_ck_c.update(cx, |this, cx| {
                                    this.ck_cmd = v;
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_ck_cf.focus(w, cx);
                            },
                        ))
                        .child(segmented_bar(
                            "ck-scope",
                            &[(0u8, "All"), (1, "Hypr"), (2, "Niri"), (3, "Tags")],
                            app.ck_scope,
                            t,
                            move |v, _, cx| {
                                e_ck_sc.update(cx, |this, cx| {
                                    this.ck_scope = v;
                                    cx.notify();
                                });
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(ex_row)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(btn_ghost("ck-can", "Cancel", true, t, move |_, cx| {
                                    e_ck_can.update(cx, |this, cx| {
                                        this.sc_custom_open = false;
                                        cx.notify();
                                    });
                                }))
                                .child(btn_primary(
                                    "ck-add",
                                    "Add shortcut",
                                    true,
                                    t,
                                    move |_, cx| {
                                        e_ck_add.update(cx, |this, cx| {
                                            let scope = match this.ck_scope {
                                                0 => None,
                                                1 => Some(LayoutStyle::Hyprland),
                                                2 => Some(LayoutStyle::Niri),
                                                _ => Some(LayoutStyle::Tags),
                                            };
                                            match add_custom_binding(
                                                &mut this.store.config,
                                                scope,
                                                &this.ck_keys,
                                                &this.ck_cmd,
                                            ) {
                                                Ok(()) => {
                                                    if scope.is_none() || scope == Some(this.sc_style) {
                                                        let norm_k =
                                                            crate::shortcuts_data::norm_chord(
                                                                &this.ck_keys,
                                                            );
                                                        let cmd_trim = this.ck_cmd.trim().to_owned();
                                                        let style = this.sc_style;
                                                        this.sc_cleared_rows.retain(|id| {
                                                            !this.default_shortcuts.iter().any(|e| {
                                                                e.id == *id
                                                                    && e.scope.applies_to(style)
                                                                    && crate::shortcuts_data::norm_chord(
                                                                        &e.default_keys,
                                                                    ) == norm_k
                                                                    && e.cmd == cmd_trim
                                                            })
                                                        });
                                                    }
                                                    this.ck_keys.clear();
                                                    this.ck_cmd.clear();
                                                    this.sc_custom_open = false;
                                                    this.toast("Custom shortcut added", false, cx);
                                                }
                                                Err(err) => {
                                                    this.toast(err, true, cx);
                                                }
                                            }
                                            cx.notify();
                                        });
                                    },
                                )),
                        ),
                ),
        )
    } else {
        None
    };

    // ── Shortcut List (all 105 verbatim entries + custom binds) ──
    let mut rows: Vec<AnyElement> = Vec::new();
    let rec_fh = app.focus_for("sc_rec_capture", cx);

    // Custom bindings first when present
    for (idx, (k, v, tbl)) in custom_bindings_with_resolved(
        &app.store.config,
        sc_style,
        &app.default_shortcuts,
        &resolved,
    )
    .into_iter()
    .enumerate()
    {
        if !query.is_empty()
            && !k.to_ascii_lowercase().contains(&query)
            && !v.to_ascii_lowercase().contains(&query)
        {
            continue;
        }
        let e_rm = ent.clone();
        let k_rm = k.clone();
        let is_global = tbl == "[bindings]";
        rows.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(9.0))
                .child(
                    div().flex().flex_col().gap(px(2.0)).child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(tag_pill(tbl, true, t))
                            .child(
                                div()
                                    .font_family(t.mono_family)
                                    .text_size(px(12.0))
                                    .text_color(t.ink)
                                    .child(v),
                            ),
                    ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(kbd_badge(k, t))
                        .child(btn_danger(
                            ("sc-cust-rm", idx),
                            "Remove",
                            true,
                            t,
                            move |_, cx| {
                                e_rm.update(cx, |this, cx| {
                                    if is_global {
                                        this.store.config.bindings.remove(&k_rm);
                                    } else {
                                        table_for_style_mut(&mut this.store.config, this.sc_style)
                                            .remove(&k_rm);
                                    }
                                    let norm_rm = crate::shortcuts_data::norm_chord(&k_rm);
                                    let style = this.sc_style;
                                    this.sc_cleared_rows.retain(|id| {
                                        !this.default_shortcuts.iter().any(|e| {
                                            e.id == *id
                                                && e.scope.applies_to(style)
                                                && crate::shortcuts_data::norm_chord(
                                                    &e.default_keys,
                                                ) == norm_rm
                                        })
                                    });
                                    cx.notify();
                                });
                            },
                        )),
                )
                .into_any_element(),
        );
    }

    for entry in &applicable {
        if sc_cat != ShortcutCat::All && entry.cat != sc_cat {
            continue;
        }
        let eff = resolved.get(&entry.id).cloned().flatten();
        let eff_str = eff.clone().unwrap_or_else(|| "Unbound".to_owned());
        if !query.is_empty()
            && !entry.desc.to_ascii_lowercase().contains(&query)
            && !entry.cmd.to_ascii_lowercase().contains(&query)
            && !eff_str.to_ascii_lowercase().contains(&query)
        {
            continue;
        }
        let is_rec = rec_id == Some(entry.id);
        let is_changed = eff.as_deref() != Some(entry.default_keys.as_str());
        let eid = entry.id;
        let e_hov = ent.clone();
        let e_click = ent.clone();
        let e_rst = ent.clone();
        let e_key = ent.clone();
        let rf = rec_fh.clone();
        let hover_bg = t.bg_card_hi;

        let mut key_btn = div()
            .id(("sc-rec", eid))
            .px(px(9.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(if is_rec {
                t.accent_soft
            } else if eff.is_none() {
                t.err_soft
            } else {
                t.key_bg
            })
            .border_1()
            .border_color(if is_rec {
                t.accent
            } else if eff.is_none() {
                with_alpha(t.err, 0.35)
            } else {
                t.key_border
            })
            .font_family(t.mono_family)
            .text_size(px(11.5))
            .text_color(if is_rec {
                t.accent_ink
            } else if eff.is_none() {
                t.err
            } else {
                t.ink
            })
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                rf.focus(window, cx);
                e_click.update(cx, |this, cx| {
                    this.start_shortcut_capture(eid, cx);
                    cx.notify();
                });
            })
            .child(if is_rec {
                app.sc_hint
                    .unwrap_or("Press keys… (Esc / Backspace)")
                    .to_owned()
            } else {
                eff_str
            });

        if is_rec && app.sc_capture.is_none() {
            key_btn = key_btn
                .track_focus(&rec_fh)
                .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                    let k = ev.keystroke.key.as_str();
                    if k.eq_ignore_ascii_case("escape") {
                        e_key.update(cx, |this, cx| {
                            this.sc_recording = None;
                            cx.notify();
                        });
                        cx.stop_propagation();
                        return;
                    }
                    let no_mods = !ev.keystroke.modifiers.control
                        && !ev.keystroke.modifiers.alt
                        && !ev.keystroke.modifiers.shift
                        && !ev.keystroke.modifiers.platform;
                    if no_mods
                        && (k.eq_ignore_ascii_case("backspace") || k.eq_ignore_ascii_case("delete"))
                    {
                        e_key.update(cx, |this, cx| {
                            if let Some(target) =
                                this.default_shortcuts.iter().find(|e| e.id == eid).cloned()
                            {
                                let cur_res = resolve_shortcuts_with_state(
                                    &this.store.config,
                                    this.sc_style,
                                    &this.default_shortcuts,
                                    &this.sc_row_chords,
                                    &this.sc_cleared_rows,
                                );
                                let prev = cur_res.get(&target.id).and_then(Option::as_deref);
                                rebind_shortcut_from(
                                    &mut this.store.config,
                                    this.sc_style,
                                    &this.default_shortcuts,
                                    &target,
                                    prev,
                                    None,
                                );
                                this.sc_row_chords.remove(&target.id);
                                this.sc_cleared_rows.insert(target.id);
                                this.toast("Shortcut unbound", false, cx);
                            }
                            this.stop_shortcut_capture();
                            cx.notify();
                        });
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(chord) = format_recorded_chord(ev) {
                        e_key.update(cx, |this, cx| {
                            if let Some(target) =
                                this.default_shortcuts.iter().find(|e| e.id == eid).cloned()
                            {
                                let cur_res = resolve_shortcuts_with_state(
                                    &this.store.config,
                                    this.sc_style,
                                    &this.default_shortcuts,
                                    &this.sc_row_chords,
                                    &this.sc_cleared_rows,
                                );
                                if let Some((_, desc)) = find_conflict_with_resolved(
                                    &this.store.config,
                                    this.sc_style,
                                    &this.default_shortcuts,
                                    &cur_res,
                                    &chord,
                                    target.id,
                                ) {
                                    this.sc_conflict = Some((eid, chord, desc));
                                } else {
                                    let prev = cur_res.get(&target.id).and_then(Option::as_deref);
                                    rebind_shortcut_from(
                                        &mut this.store.config,
                                        this.sc_style,
                                        &this.default_shortcuts,
                                        &target,
                                        prev,
                                        Some(&chord),
                                    );
                                    this.sc_cleared_rows.remove(&target.id);
                                    this.sc_row_chords.insert(target.id, chord.clone());
                                    this.toast(format!("Bound to {chord}"), false, cx);
                                }
                            }
                            this.stop_shortcut_capture();
                            cx.notify();
                        });
                        cx.stop_propagation();
                    } else if ev.keystroke.modifiers.shift {
                        e_key.update(cx, |this, cx| {
                            this.sc_hint = Some("Include Win, Ctrl, or Alt");
                            cx.notify();
                        });
                    }
                });
        }

        let mut right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(key_btn);
        if is_changed {
            right = right.child(btn_ghost(
                ("sc-rst", eid),
                "Reset",
                true,
                t,
                move |_, cx| {
                    e_rst.update(cx, |this, cx| {
                        if let Some(target) =
                            this.default_shortcuts.iter().find(|e| e.id == eid).cloned()
                        {
                            let def = target.default_keys.clone();
                            let cur_res = resolve_shortcuts_with_state(
                                &this.store.config,
                                this.sc_style,
                                &this.default_shortcuts,
                                &this.sc_row_chords,
                                &this.sc_cleared_rows,
                            );
                            let prev = cur_res.get(&target.id).and_then(Option::as_deref);
                            rebind_shortcut_from(
                                &mut this.store.config,
                                this.sc_style,
                                &this.default_shortcuts,
                                &target,
                                prev,
                                Some(&def),
                            );
                            this.sc_cleared_rows.remove(&target.id);
                            this.sc_row_chords.remove(&target.id);
                        }
                        cx.notify();
                    });
                },
            ));
        }

        rows.push(
            div()
                .id(("sc-row", eid))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(16.0))
                .py(px(9.0))
                .hover(move |s| s.bg(hover_bg))
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        e_hov.update(cx, |this, cx| {
                            if this.sc_hovered != Some(eid) {
                                this.sc_hovered = Some(eid);
                                cx.notify();
                            }
                        });
                    }
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_size(px(12.8))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(entry.desc.clone()),
                        )
                        .child(
                            div()
                                .font_family(t.mono_family)
                                .text_size(px(10.8))
                                .text_color(t.ink_3)
                                .child(format!("{} · {}", entry.cmd, entry.scope.label())),
                        ),
                )
                .child(right)
                .into_any_element(),
        );
    }

    let mut page = div()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(page_head(
            "Shortcuts",
            "Click any binding and press your new keys. Backspace removes it, Escape cancels.",
            Some(style_seg.into_any_element()),
            t,
        ))
        .child(kb_el);
    if let Some(cf) = conflict_el {
        page = page.child(cf);
    }
    page = page.child(toolbar);
    if let Some(dr) = custom_drawer {
        page = page.child(dr);
    }
    page.child(quiet_list(rows, t))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(t.ink_3)
                .child(format!(
                    "All {} verbatim entries loaded from desktop/ui/shortcuts.txt. Mouse wheel & modal combos work via + Custom bind.",
                    app.default_shortcuts.len()
                )),
        )
        .into_any_element()
}

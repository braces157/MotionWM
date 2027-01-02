//! Window Rules tab: rule presets, live `RuleEngine` tester, reorderable rule list, and inline editor.

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px};
use motionwm::config::{AnimationStyle, BackdropStyle, ColumnPercent, SizeAmount};
use motionwm::model::TagMask;
use motionwm::rules::{RuleEffects, RuleEngine, WindowIdentity, WindowRule, WindowRuleAction};

use crate::app::SettingsApp;
use crate::theme::Theme;
use crate::widgets::{
    BannerKind, btn_danger, btn_ghost, btn_primary, helper_bar, page_head, quiet_list, sec_head,
    sec_note, segmented_bar, tag_pill, text_input_box, toggle_switch_animated,
};

fn action_badge(a: WindowRuleAction) -> String {
    match a {
        WindowRuleAction::Ignore => "ignore".to_owned(),
        WindowRuleAction::Float { .. } => "float".to_owned(),
        WindowRuleAction::Tile => "tile".to_owned(),
        WindowRuleAction::Route { workspace, .. } => format!("WS {workspace}"),
        WindowRuleAction::RouteTags { tags, .. } => {
            let nums: Vec<String> = (1..=10)
                .filter(|n| tags.contains(*n))
                .map(|n| n.to_string())
                .collect();
            format!("tags {}", nums.join(","))
        }
    }
}

fn fmt_col_percent(c: ColumnPercent) -> String {
    let s = format!("{:.2}", f64::from(c));
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed}%")
}

fn rule_summary(r: &WindowRule) -> String {
    let mut parts = Vec::new();
    if let Some(v) = &r.process_equals {
        parts.push(format!("process={v}"));
    }
    if let Some(v) = &r.process_prefix {
        parts.push(format!("process_prefix={v}"));
    }
    if let Some(v) = &r.process_contains {
        parts.push(format!("process_contains={v}"));
    }
    if let Some(v) = &r.class_equals {
        parts.push(format!("class={v}"));
    }
    if let Some(v) = &r.title_contains {
        parts.push(format!("title~{v}"));
    }
    let ef = &r.effects;
    if ef.no_border {
        parts.push("no_border".to_owned());
    }
    if let Some(op) = ef.opacity {
        parts.push(format!("opacity={op}%"));
    }
    if let Some(hide) = ef.hide_title_bars {
        parts.push(if hide {
            "hide_title=on".to_owned()
        } else {
            "hide_title=off".to_owned()
        });
    }
    if let Some(w) = ef.width {
        parts.push(format!("width={w}"));
    }
    if let Some(h) = ef.height {
        parts.push(format!("height={h}"));
    }
    if let Some(cp) = ef.scroller_proportion {
        parts.push(format!("col={}", fmt_col_percent(cp)));
    }
    if ef.start_fullscreen {
        parts.push("fullscreen".to_owned());
    }
    if ef.start_fake_fullscreen {
        parts.push("fake_fs".to_owned());
    }
    if ef.silent {
        parts.push("silent".to_owned());
    }
    if ef.is_terminal {
        parts.push("terminal".to_owned());
    }
    if ef.no_swallow {
        parts.push("no_swallow".to_owned());
    }
    if parts.is_empty() {
        "custom matcher".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn effect_toggle(
    id: (&'static str, usize),
    label: &'static str,
    progress: f32,
    t: &Theme,
    ent: gpui::Entity<SettingsApp>,
    idx: usize,
    toggle_fn: fn(&mut RuleEffects),
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .text_size(px(11.5))
        .text_color(t.ink_2)
        .child(label)
        .child(toggle_switch_animated(id, progress, t, move |_, cx| {
            ent.update(cx, |this, cx| {
                if let Some(r) = this.store.config.rules.get_mut(idx) {
                    toggle_fn(&mut r.effects);
                }
                cx.notify();
            });
        }))
        .into_any_element()
}

fn blank_rule(name: &str) -> WindowRule {
    WindowRule {
        patterns: Default::default(),
        name: name.to_owned(),
        process_equals: Some("AppName".to_owned()),
        process_prefix: None,
        process_contains: None,
        class_equals: None,
        class_prefix: None,
        title_equals: None,
        title_contains: None,
        effects: RuleEffects::default(),
        action: WindowRuleAction::Float {
            centered: true,
            topmost: true,
            pinned: false,
        },
    }
}

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let e_add = ent.clone();
    let add_btn = btn_primary("r-add", "+ Add rule", false, t, move |_, cx| {
        e_add.update(cx, |this, cx| {
            let idx = this.store.config.rules.len();
            this.store
                .config
                .rules
                .push(blank_rule(&format!("rule-{}", idx + 1)));
            this.rule_edit_idx = Some(idx);
            this.sync_rule_drafts();
            cx.notify();
        });
    });

    // ── 6 Beginner 1-Click Presets ──
    let max_ws_preset = app.store.config.layout.max_workspaces_per_monitor.max(1);
    let max_ws_u8 = max_ws_preset.min(10) as u8;
    let disc_ws = 3u8.min(max_ws_u8);
    let spot_ws = 4u8.min(max_ws_u8);
    let term_tags_label = if max_ws_u8 >= 2 {
        "Terminal on Tags 1 & 2"
    } else {
        "Terminal on Tag 1"
    };
    let presets = [
        (format!("Discord → WS {disc_ws}"), "discord"),
        ("Chrome PiP on top".to_owned(), "pip"),
        (format!("Spotify WS {spot_ws} · no shadow"), "spotify"),
        ("VS Code · Mica glass".to_owned(), "code"),
        (term_tags_label.to_owned(), "termtags"),
        ("Ignore Valorant".to_owned(), "valorant"),
    ];
    let mut preset_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(sec_note("One-click presets:", t));
    for (idx, (label, id)) in presets.into_iter().enumerate() {
        let e_p = ent.clone();
        let lbl_toast = label.clone();
        preset_row = preset_row.child(btn_ghost(("r-pre", idx), label, true, t, move |_, cx| {
            let lbl_toast = lbl_toast.clone();
            e_p.update(cx, |this, cx| {
                let mut r = blank_rule(id);
                match id {
                    "discord" => {
                        r.name = "discord-ws3".to_owned();
                        r.process_equals = Some("Discord".to_owned());
                        r.action = WindowRuleAction::Route {
                            workspace: disc_ws,
                            monitor: None,
                        };
                    }
                    "pip" => {
                        r.name = "chrome-pip".to_owned();
                        r.process_equals = Some("chrome".to_owned());
                        r.title_contains = Some("Picture-in-picture".to_owned());
                        r.action = WindowRuleAction::Float {
                            centered: false,
                            topmost: true,
                            pinned: true,
                        };
                    }
                    "spotify" => {
                        r.name = "spotify-ws4".to_owned();
                        r.process_equals = Some("Spotify".to_owned());
                        r.effects.no_shadow = true;
                        r.action = WindowRuleAction::Route {
                            workspace: spot_ws,
                            monitor: None,
                        };
                    }
                    "code" => {
                        r.name = "vscode-mica".to_owned();
                        r.process_equals = Some("Code".to_owned());
                        r.effects.backdrop = Some(BackdropStyle::Mica);
                        r.action = WindowRuleAction::Tile;
                    }
                    "termtags" => {
                        r.name = "terminal-tags".to_owned();
                        r.process_equals = Some("WindowsTerminal".to_owned());
                        let tag_list: Vec<u8> = [1u8, 2u8]
                            .into_iter()
                            .filter(|&tg| tg <= max_ws_u8)
                            .collect();
                        let mask =
                            TagMask::from_tags(if tag_list.is_empty() { &[1] } else { &tag_list })
                                .unwrap();
                        r.action = WindowRuleAction::RouteTags {
                            tags: mask,
                            monitor: None,
                        };
                    }
                    _ => {
                        r.name = "ignore-valorant".to_owned();
                        r.process_equals = None;
                        r.process_prefix = Some("VALORANT-Win64".to_owned());
                        r.action = WindowRuleAction::Ignore;
                    }
                }
                this.store.config.rules.push(r);
                this.toast(format!("Added preset: {lbl_toast}"), false, cx);
                cx.notify();
            });
        }));
    }

    // ── Live Rule Tester (powered by real `motionwm::rules::RuleEngine`!) ──
    let tp_fh = app.focus_for("r_test_proc", cx);
    let tt_fh = app.focus_for("r_test_title", cx);
    let e_tp = ent.clone();
    let e_tt = ent.clone();
    let e_tpf = tp_fh.clone();
    let e_ttf = tt_fh.clone();
    let e_samp = ent.clone();

    let test_verdict = match RuleEngine::with_builtin_defaults(app.store.config.rules.clone()) {
        Ok(engine) => {
            let raw_proc = app.rule_test_proc.trim();
            let norm_proc = raw_proc
                .strip_suffix(".exe")
                .or_else(|| raw_proc.strip_suffix(".EXE"))
                .unwrap_or(raw_proc)
                .to_ascii_lowercase();
            let id = WindowIdentity {
                process_name: norm_proc,
                title: app.rule_test_title.trim().to_owned(),
                is_resizable: true,
                ..Default::default()
            };
            let (act, reason) = engine.explain(&id);
            format!("→ {} ({reason})", action_badge(act))
        }
        Err(e) => format!("Invalid rule: {e}"),
    };

    let tester = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(t.ink_2)
                .child("Test a window"),
        )
        .child(text_input_box(
            "r-tp",
            &tp_fh,
            tp_fh.is_focused(window),
            &app.rule_test_proc,
            "Process (e.g. Taskmgr)",
            true,
            Some(160.0),
            t,
            move |v, _, cx| {
                e_tp.update(cx, |this, cx| {
                    this.rule_test_proc = v;
                    cx.notify();
                });
            },
            |_, _, _| {},
            move |w, cx| {
                e_tpf.focus(w, cx);
            },
        ))
        .child(text_input_box(
            "r-tt",
            &tt_fh,
            tt_fh.is_focused(window),
            &app.rule_test_title,
            "Title (optional)",
            false,
            Some(160.0),
            t,
            move |v, _, cx| {
                e_tt.update(cx, |this, cx| {
                    this.rule_test_title = v;
                    cx.notify();
                });
            },
            |_, _, _| {},
            move |w, cx| {
                e_ttf.focus(w, cx);
            },
        ))
        .child(btn_ghost("r-samp", "Sample", true, t, move |_, cx| {
            e_samp.update(cx, |this, cx| {
                let next = match this.rule_test_proc.as_str() {
                    "Taskmgr" => ("Discord", ""),
                    "Discord" => ("chrome", "Picture-in-picture"),
                    "chrome" => ("Wincast", ""),
                    _ => ("Taskmgr", ""),
                };
                this.rule_test_proc = next.0.to_owned();
                this.rule_test_title = next.1.to_owned();
                cx.notify();
            });
        }))
        .child(tag_pill(test_verdict, true, t));

    // ── Rule List with Up/Down Reorder + Inline Editor ──
    let rule_count = app.store.config.rules.len();
    let rules_snapshot = app.store.config.rules.clone();
    let edit_idx = app.rule_edit_idx;
    let mut rows: Vec<AnyElement> = Vec::new();
    for (idx, rule) in rules_snapshot.iter().enumerate() {
        let is_editing = edit_idx == Some(idx);
        let e_tog = ent.clone();
        let e_up = ent.clone();
        let e_dn = ent.clone();
        let e_rm = ent.clone();

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(16.0))
            .py(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .font_family(t.mono_family)
                                    .text_size(px(11.0))
                                    .text_color(t.ink_3)
                                    .child(format!("#{}", idx + 1)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(rule.name.clone()),
                            )
                            .child(tag_pill(action_badge(rule.action), true, t)),
                    )
                    .child(
                        div()
                            .font_family(t.mono_family)
                            .text_size(px(11.0))
                            .text_color(t.ink_3)
                            .child(rule_summary(rule)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(if idx > 0 {
                        btn_ghost(("r-up", idx), "↑", true, t, move |_, cx| {
                            e_up.update(cx, |this, cx| {
                                this.store.config.rules.swap(idx, idx - 1);
                                this.rule_edit_idx = match this.rule_edit_idx {
                                    Some(e) if e == idx => Some(idx - 1),
                                    Some(e) if e == idx - 1 => Some(idx),
                                    other => other,
                                };
                                cx.notify();
                            });
                        })
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(if idx + 1 < rule_count {
                        btn_ghost(("r-dn", idx), "↓", true, t, move |_, cx| {
                            e_dn.update(cx, |this, cx| {
                                this.store.config.rules.swap(idx, idx + 1);
                                this.rule_edit_idx = match this.rule_edit_idx {
                                    Some(e) if e == idx => Some(idx + 1),
                                    Some(e) if e == idx + 1 => Some(idx),
                                    other => other,
                                };
                                cx.notify();
                            });
                        })
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(btn_ghost(
                        ("r-ed", idx),
                        if is_editing { "Done" } else { "Edit" },
                        true,
                        t,
                        move |_, cx| {
                            e_tog.update(cx, |this, cx| {
                                this.rule_edit_idx = if this.rule_edit_idx == Some(idx) {
                                    None
                                } else {
                                    Some(idx)
                                };
                                this.sync_rule_drafts();
                                cx.notify();
                            });
                        },
                    ))
                    .child(btn_danger(
                        ("r-rm", idx),
                        "Delete",
                        true,
                        t,
                        move |_, cx| {
                            e_rm.update(cx, |this, cx| {
                                this.store.config.rules.remove(idx);
                                this.rule_edit_idx = match this.rule_edit_idx {
                                    Some(e) if e == idx => None,
                                    Some(e) if e > idx => Some(e - 1),
                                    other => other,
                                };
                                this.sync_rule_drafts();
                                cx.notify();
                            });
                        },
                    )),
            );

        let mut card = div().flex().flex_col().child(header);
        if is_editing {
            let p_na = app.anim_toggle(&format!("re-na-{idx}"), rule.effects.no_anim, cx);
            let p_ns = app.anim_toggle(&format!("re-ns-{idx}"), rule.effects.no_shadow, cx);
            let p_nb = app.anim_toggle(&format!("re-nb-{idx}"), rule.effects.no_border, cx);
            let p_si = app.anim_toggle(&format!("re-si-{idx}"), rule.effects.silent, cx);
            let p_fs = app.anim_toggle(&format!("re-fs-{idx}"), rule.effects.start_fullscreen, cx);
            let p_ff = app.anim_toggle(
                &format!("re-ff-{idx}"),
                rule.effects.start_fake_fullscreen,
                cx,
            );
            let p_tm = app.anim_toggle(&format!("re-tm-{idx}"), rule.effects.is_terminal, cx);
            let p_nsl = app.anim_toggle(&format!("re-nsl-{idx}"), rule.effects.no_swallow, cx);
            let n_fh = app.focus_for(&format!("re_name_{idx}"), cx);
            let p_fh = app.focus_for(&format!("re_proc_{idx}"), cx);
            let ti_fh = app.focus_for(&format!("re_title_{idx}"), cx);
            let w_fh = app.focus_for(&format!("re_width_{idx}"), cx);
            let h_fh = app.focus_for(&format!("re_height_{idx}"), cx);
            let e_n = ent.clone();
            let e_p = ent.clone();
            let e_ti = ent.clone();
            let e_nf = n_fh.clone();
            let e_pf = p_fh.clone();
            let e_tif = ti_fh.clone();
            let e_wf = w_fh.clone();
            let e_hf = h_fh.clone();
            let e_w = ent.clone();
            let e_h = ent.clone();
            let e_act = ent.clone();
            let e_bd = ent.clone();
            let e_an = ent.clone();
            let e_op_dn = ent.clone();
            let e_op_up = ent.clone();
            let e_op_clr = ent.clone();
            let e_tb = ent.clone();
            let e_cp_dn = ent.clone();
            let e_cp_up = ent.clone();
            let e_cp_clr = ent.clone();
            let w_draft = app.rule_width_draft.clone();
            let h_draft = app.rule_height_draft.clone();
            let act_idx = match rule.action {
                WindowRuleAction::Float { .. } => 0u8,
                WindowRuleAction::Tile => 1,
                WindowRuleAction::Ignore => 2,
                WindowRuleAction::Route { .. } => 3,
                WindowRuleAction::RouteTags { .. } => 4,
            };

            let act_opts_row = match rule.action {
                WindowRuleAction::Float {
                    centered,
                    topmost,
                    pinned,
                } => {
                    let e_fc = ent.clone();
                    let e_ft = ent.clone();
                    let e_fp = ent.clone();
                    Some(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(btn_ghost(
                                ("re-fc", idx),
                                if centered {
                                    "Centered: on"
                                } else {
                                    "Centered: off"
                                },
                                true,
                                t,
                                move |_, cx| {
                                    e_fc.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx)
                                            && let WindowRuleAction::Float { centered, .. } =
                                                &mut r.action
                                        {
                                            *centered = !*centered;
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(btn_ghost(
                                ("re-ft", idx),
                                if topmost {
                                    "Topmost: on"
                                } else {
                                    "Topmost: off"
                                },
                                true,
                                t,
                                move |_, cx| {
                                    e_ft.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx)
                                            && let WindowRuleAction::Float { topmost, .. } =
                                                &mut r.action
                                        {
                                            *topmost = !*topmost;
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(btn_ghost(
                                ("re-fp", idx),
                                if pinned { "Pinned: on" } else { "Pinned: off" },
                                true,
                                t,
                                move |_, cx| {
                                    e_fp.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx)
                                            && let WindowRuleAction::Float { pinned, .. } =
                                                &mut r.action
                                        {
                                            *pinned = !*pinned;
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                            .into_any_element(),
                    )
                }
                WindowRuleAction::Route {
                    workspace,
                    ref monitor,
                } => {
                    let e_wm = ent.clone();
                    let e_wp = ent.clone();
                    let e_mon = ent.clone();
                    let max_ws = app.store.config.layout.max_workspaces_per_monitor;
                    let mon_label = monitor.map_or_else(|| "Any".to_owned(), |m| format!("#{m}"));
                    let mon_choices: Vec<Option<usize>> = std::iter::once(None)
                        .chain((0..app.displays.len()).map(Some))
                        .collect();
                    let cur_mon = *monitor;
                    Some(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(t.ink_2)
                                    .child(format!("Workspace {workspace}")),
                            )
                            .child(btn_ghost(("re-wm", idx), "−", true, t, move |_, cx| {
                                e_wm.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx)
                                        && let WindowRuleAction::Route { workspace, .. } =
                                            &mut r.action
                                        && *workspace > 1
                                    {
                                        *workspace -= 1;
                                    }
                                    cx.notify();
                                });
                            }))
                            .child(btn_ghost(("re-wp", idx), "+", true, t, move |_, cx| {
                                e_wp.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx)
                                        && let WindowRuleAction::Route { workspace, .. } =
                                            &mut r.action
                                        && usize::from(*workspace) < max_ws
                                    {
                                        *workspace += 1;
                                    }
                                    cx.notify();
                                });
                            }))
                            .child(btn_ghost(
                                ("re-rmon", idx),
                                format!("Monitor: {mon_label}"),
                                true,
                                t,
                                move |_, cx| {
                                    e_mon.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx)
                                            && let WindowRuleAction::Route { monitor, .. } =
                                                &mut r.action
                                        {
                                            let pos = mon_choices
                                                .iter()
                                                .position(|m| m == &cur_mon)
                                                .unwrap_or(0);
                                            *monitor = mon_choices[(pos + 1) % mon_choices.len()];
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                            .into_any_element(),
                    )
                }
                WindowRuleAction::RouteTags { tags, ref monitor } => {
                    let max_ws = app.store.config.layout.max_workspaces_per_monitor.min(10) as u8;
                    let mon_label = monitor.map_or_else(|| "Any".to_owned(), |m| format!("#{m}"));
                    let mon_choices: Vec<Option<usize>> = std::iter::once(None)
                        .chain((0..app.displays.len()).map(Some))
                        .collect();
                    let cur_mon = *monitor;
                    let e_mon = ent.clone();
                    let mut row = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .child(div().text_size(px(11.5)).text_color(t.ink_2).child("Tags:"));
                    for n in 1..=10u8 {
                        let on = tags.contains(n);
                        let over_limit = n > max_ws;
                        let e_tg = ent.clone();
                        row = row.child(if on {
                            btn_primary(
                                ("re-tg", idx * 16 + usize::from(n)),
                                n.to_string(),
                                true,
                                t,
                                move |_, cx| {
                                    e_tg.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx)
                                            && let WindowRuleAction::RouteTags { tags, .. } =
                                                &mut r.action
                                        {
                                            let mut next: Vec<u8> = (1..=10u8)
                                                .filter(|k| tags.contains(*k) && *k != n)
                                                .collect();
                                            if next.is_empty() {
                                                next.push(n);
                                            }
                                            if let Some(m) = TagMask::from_tags(&next) {
                                                *tags = m;
                                            }
                                        }
                                        cx.notify();
                                    });
                                },
                            )
                            .into_any_element()
                        } else if over_limit {
                            div()
                                .h(px(26.0))
                                .px(px(9.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(t.line)
                                .text_size(px(11.5))
                                .text_color(t.ink_3)
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.4)
                                .child(n.to_string())
                                .into_any_element()
                        } else {
                            btn_ghost(
                                ("re-tg", idx * 16 + usize::from(n)),
                                n.to_string(),
                                true,
                                t,
                                move |_, cx| {
                                    e_tg.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx)
                                            && let WindowRuleAction::RouteTags { tags, .. } =
                                                &mut r.action
                                        {
                                            let next: Vec<u8> = (1..=10u8)
                                                .filter(|k| tags.contains(*k) || *k == n)
                                                .collect();
                                            if let Some(m) = TagMask::from_tags(&next) {
                                                *tags = m;
                                            }
                                        }
                                        cx.notify();
                                    });
                                },
                            )
                            .into_any_element()
                        });
                    }
                    row = row.child(btn_ghost(
                        ("re-tmon", idx),
                        format!("Monitor: {mon_label}"),
                        true,
                        t,
                        move |_, cx| {
                            e_mon.update(cx, |this, cx| {
                                if let Some(r) = this.store.config.rules.get_mut(idx)
                                    && let WindowRuleAction::RouteTags { monitor, .. } =
                                        &mut r.action
                                {
                                    let pos =
                                        mon_choices.iter().position(|m| m == &cur_mon).unwrap_or(0);
                                    *monitor = mon_choices[(pos + 1) % mon_choices.len()];
                                }
                                cx.notify();
                            });
                        },
                    ));
                    Some(row.into_any_element())
                }
                _ => None,
            };

            let mut editor_body = div()
                .px(px(16.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(t.line)
                .bg(t.bg_pill)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(text_input_box(
                            ("re-n", idx),
                            &n_fh,
                            n_fh.is_focused(window),
                            &rule.name,
                            "rule-name",
                            true,
                            Some(180.0),
                            t,
                            move |v, _, cx| {
                                e_n.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        r.name = v;
                                    }
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_nf.focus(w, cx);
                            },
                        ))
                        .child(text_input_box(
                            ("re-p", idx),
                            &p_fh,
                            p_fh.is_focused(window),
                            rule.process_equals.as_deref().unwrap_or(""),
                            "process_equals",
                            true,
                            Some(180.0),
                            t,
                            move |v, _, cx| {
                                e_p.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        r.process_equals = (!v.trim().is_empty()).then_some(v);
                                    }
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_pf.focus(w, cx);
                            },
                        ))
                        .child(text_input_box(
                            ("re-t", idx),
                            &ti_fh,
                            ti_fh.is_focused(window),
                            rule.title_contains.as_deref().unwrap_or(""),
                            "title_contains (optional)",
                            false,
                            None,
                            t,
                            move |v, _, cx| {
                                e_ti.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        r.title_contains = (!v.trim().is_empty()).then_some(v);
                                    }
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_tif.focus(w, cx);
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(10.0))
                        .child(segmented_bar(
                            "re-act",
                            &[
                                (0u8, "Float"),
                                (1, "Tile"),
                                (2, "Ignore"),
                                (3, "Route"),
                                (4, "Tags"),
                            ],
                            act_idx,
                            t,
                            move |a, _, cx| {
                                e_act.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        let cur_idx = match r.action {
                                            WindowRuleAction::Float { .. } => 0u8,
                                            WindowRuleAction::Tile => 1,
                                            WindowRuleAction::Ignore => 2,
                                            WindowRuleAction::Route { .. } => 3,
                                            WindowRuleAction::RouteTags { .. } => 4,
                                        };
                                        if a != cur_idx {
                                            r.action = match a {
                                                0 => WindowRuleAction::Float {
                                                    centered: true,
                                                    topmost: true,
                                                    pinned: false,
                                                },
                                                1 => WindowRuleAction::Tile,
                                                2 => WindowRuleAction::Ignore,
                                                3 => WindowRuleAction::Route {
                                                    workspace: 3u8.min(max_ws_u8),
                                                    monitor: None,
                                                },
                                                _ => {
                                                    let tag_list: Vec<u8> = [1u8, 2u8]
                                                        .into_iter()
                                                        .filter(|&tg| tg <= max_ws_u8)
                                                        .collect();
                                                    WindowRuleAction::RouteTags {
                                                        tags: TagMask::from_tags(
                                                            if tag_list.is_empty() {
                                                                &[1]
                                                            } else {
                                                                &tag_list
                                                            },
                                                        )
                                                        .unwrap(),
                                                        monitor: None,
                                                    }
                                                }
                                            };
                                        }
                                    }
                                    cx.notify();
                                });
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(12.0))
                                .child(effect_toggle(
                                    ("re-na", idx),
                                    "No anim",
                                    p_na,
                                    t,
                                    ent.clone(),
                                    idx,
                                    |ef| ef.no_anim = !ef.no_anim,
                                ))
                                .child(effect_toggle(
                                    ("re-ns", idx),
                                    "No shadow",
                                    p_ns,
                                    t,
                                    ent.clone(),
                                    idx,
                                    |ef| ef.no_shadow = !ef.no_shadow,
                                ))
                                .child(btn_ghost(
                                    ("re-bd", idx),
                                    format!(
                                        "Backdrop: {}",
                                        rule.effects
                                            .backdrop
                                            .map_or("default", BackdropStyle::as_str)
                                    ),
                                    true,
                                    t,
                                    move |_, cx| {
                                        e_bd.update(cx, |this, cx| {
                                            if let Some(r) = this.store.config.rules.get_mut(idx) {
                                                r.effects.backdrop = match r.effects.backdrop {
                                                    None => Some(BackdropStyle::Mica),
                                                    Some(BackdropStyle::Mica) => {
                                                        Some(BackdropStyle::MicaAlt)
                                                    }
                                                    Some(BackdropStyle::MicaAlt) => {
                                                        Some(BackdropStyle::Acrylic)
                                                    }
                                                    Some(BackdropStyle::Acrylic) => {
                                                        Some(BackdropStyle::LegacyBlur)
                                                    }
                                                    Some(BackdropStyle::LegacyBlur) => {
                                                        Some(BackdropStyle::None)
                                                    }
                                                    Some(BackdropStyle::None) => None,
                                                };
                                            }
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(btn_ghost(
                                    ("re-an", idx),
                                    format!(
                                        "Style: {}",
                                        rule.effects
                                            .animation_style
                                            .map_or("default", AnimationStyle::as_str)
                                    ),
                                    true,
                                    t,
                                    move |_, cx| {
                                        e_an.update(cx, |this, cx| {
                                            if let Some(r) = this.store.config.rules.get_mut(idx) {
                                                r.effects.animation_style =
                                                    match r.effects.animation_style {
                                                        None => Some(AnimationStyle::PopIn),
                                                        Some(AnimationStyle::PopIn) => {
                                                            Some(AnimationStyle::Zoom)
                                                        }
                                                        Some(AnimationStyle::Zoom) => {
                                                            Some(AnimationStyle::Slide)
                                                        }
                                                        Some(AnimationStyle::Slide) => {
                                                            Some(AnimationStyle::Fade)
                                                        }
                                                        Some(AnimationStyle::Fade) => {
                                                            Some(AnimationStyle::None)
                                                        }
                                                        Some(AnimationStyle::None) => None,
                                                    };
                                            }
                                            cx.notify();
                                        });
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(12.0))
                        .child(effect_toggle(
                            ("re-nb", idx),
                            "No border",
                            p_nb,
                            t,
                            ent.clone(),
                            idx,
                            |ef| ef.no_border = !ef.no_border,
                        ))
                        .child(effect_toggle(
                            ("re-si", idx),
                            "Silent",
                            p_si,
                            t,
                            ent.clone(),
                            idx,
                            |ef| ef.silent = !ef.silent,
                        ))
                        .child(effect_toggle(
                            ("re-fs", idx),
                            "Fullscreen",
                            p_fs,
                            t,
                            ent.clone(),
                            idx,
                            |ef| ef.start_fullscreen = !ef.start_fullscreen,
                        ))
                        .child(effect_toggle(
                            ("re-ff", idx),
                            "Fake FS",
                            p_ff,
                            t,
                            ent.clone(),
                            idx,
                            |ef| ef.start_fake_fullscreen = !ef.start_fake_fullscreen,
                        ))
                        .child(effect_toggle(
                            ("re-tm", idx),
                            "Terminal",
                            p_tm,
                            t,
                            ent.clone(),
                            idx,
                            |ef| ef.is_terminal = !ef.is_terminal,
                        ))
                        .child(effect_toggle(
                            ("re-nsl", idx),
                            "No swallow",
                            p_nsl,
                            t,
                            ent.clone(),
                            idx,
                            |ef| ef.no_swallow = !ef.no_swallow,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(t.ink_2)
                                        .child("Opacity:"),
                                )
                                .child(btn_ghost(
                                    ("re-op-dn", idx),
                                    "−5",
                                    true,
                                    t,
                                    move |_, cx| {
                                        e_op_dn.update(cx, |this, cx| {
                                            if let Some(r) = this.store.config.rules.get_mut(idx) {
                                                let next = r.effects.opacity.map_or(90, |v| {
                                                    v.saturating_sub(5).clamp(10, 100)
                                                });
                                                r.effects.opacity = Some(next);
                                            }
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(
                                    div()
                                        .min_w(px(50.0))
                                        .px(px(6.0))
                                        .py(px(3.0))
                                        .rounded(px(5.0))
                                        .bg(t.bg_card)
                                        .border_1()
                                        .border_color(t.line)
                                        .font_family(t.mono_family)
                                        .text_size(px(11.0))
                                        .text_color(t.ink)
                                        .flex()
                                        .justify_center()
                                        .child(rule.effects.opacity.map_or_else(
                                            || "auto".to_owned(),
                                            |v| format!("{v}%"),
                                        )),
                                )
                                .child(btn_ghost(("re-op-up", idx), "+5", true, t, move |_, cx| {
                                    e_op_up.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx) {
                                            let next = r.effects.opacity.map_or(100, |v| {
                                                v.saturating_add(5).clamp(10, 100)
                                            });
                                            r.effects.opacity = Some(next);
                                        }
                                        cx.notify();
                                    });
                                }))
                                .child(if rule.effects.opacity.is_some() {
                                    btn_ghost(("re-op-clr", idx), "Reset", true, t, move |_, cx| {
                                        e_op_clr.update(cx, |this, cx| {
                                            if let Some(r) = this.store.config.rules.get_mut(idx) {
                                                r.effects.opacity = None;
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .into_any_element()
                                } else {
                                    div().into_any_element()
                                }),
                        )
                        .child(btn_ghost(
                            ("re-tb", idx),
                            format!(
                                "Title bar: {}",
                                match rule.effects.hide_title_bars {
                                    None => "default",
                                    Some(true) => "hide",
                                    Some(false) => "show",
                                }
                            ),
                            true,
                            t,
                            move |_, cx| {
                                e_tb.update(cx, |this, cx| {
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        r.effects.hide_title_bars = match r.effects.hide_title_bars
                                        {
                                            None => Some(true),
                                            Some(true) => Some(false),
                                            Some(false) => None,
                                        };
                                    }
                                    cx.notify();
                                });
                            },
                        ))
                        .child(text_input_box(
                            ("re-w", idx),
                            &w_fh,
                            w_fh.is_focused(window),
                            &w_draft,
                            "width (60% / 960px)",
                            true,
                            Some(142.0),
                            t,
                            move |v, _, cx| {
                                e_w.update(cx, |this, cx| {
                                    this.rule_width_draft = v.clone();
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        let trimmed = v.trim();
                                        if trimmed.is_empty() {
                                            r.effects.width = None;
                                        } else if let Ok(amt) = SizeAmount::parse_str(trimmed) {
                                            r.effects.width = Some(amt);
                                        }
                                    }
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_wf.focus(w, cx);
                            },
                        ))
                        .child(text_input_box(
                            ("re-h", idx),
                            &h_fh,
                            h_fh.is_focused(window),
                            &h_draft,
                            "height (70% / 720px)",
                            true,
                            Some(146.0),
                            t,
                            move |v, _, cx| {
                                e_h.update(cx, |this, cx| {
                                    this.rule_height_draft = v.clone();
                                    if let Some(r) = this.store.config.rules.get_mut(idx) {
                                        let trimmed = v.trim();
                                        if trimmed.is_empty() {
                                            r.effects.height = None;
                                        } else if let Ok(amt) = SizeAmount::parse_str(trimmed) {
                                            r.effects.height = Some(amt);
                                        }
                                    }
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| {
                                e_hf.focus(w, cx);
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(t.ink_2)
                                        .child("Column:"),
                                )
                                .child(btn_ghost(
                                    ("re-cp-dn", idx),
                                    "−5",
                                    true,
                                    t,
                                    move |_, cx| {
                                        e_cp_dn.update(cx, |this, cx| {
                                            if let Some(r) = this.store.config.rules.get_mut(idx) {
                                                let cur = r
                                                    .effects
                                                    .scroller_proportion
                                                    .map_or(55.0, f64::from);
                                                r.effects.scroller_proportion =
                                                    ColumnPercent::try_from(
                                                        (cur - 5.0).clamp(10.0, 100.0),
                                                    )
                                                    .ok();
                                            }
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(
                                    div()
                                        .min_w(px(50.0))
                                        .px(px(6.0))
                                        .py(px(3.0))
                                        .rounded(px(5.0))
                                        .bg(t.bg_card)
                                        .border_1()
                                        .border_color(t.line)
                                        .font_family(t.mono_family)
                                        .text_size(px(11.0))
                                        .text_color(t.ink)
                                        .flex()
                                        .justify_center()
                                        .child(
                                            rule.effects
                                                .scroller_proportion
                                                .map_or_else(|| "auto".to_owned(), fmt_col_percent),
                                        ),
                                )
                                .child(btn_ghost(("re-cp-up", idx), "+5", true, t, move |_, cx| {
                                    e_cp_up.update(cx, |this, cx| {
                                        if let Some(r) = this.store.config.rules.get_mut(idx) {
                                            let cur = r
                                                .effects
                                                .scroller_proportion
                                                .map_or(45.0, f64::from);
                                            r.effects.scroller_proportion =
                                                ColumnPercent::try_from(
                                                    (cur + 5.0).clamp(10.0, 100.0),
                                                )
                                                .ok();
                                        }
                                        cx.notify();
                                    });
                                }))
                                .child(if rule.effects.scroller_proportion.is_some() {
                                    btn_ghost(("re-cp-clr", idx), "Reset", true, t, move |_, cx| {
                                        e_cp_clr.update(cx, |this, cx| {
                                            if let Some(r) = this.store.config.rules.get_mut(idx) {
                                                r.effects.scroller_proportion = None;
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .into_any_element()
                                } else {
                                    div().into_any_element()
                                }),
                        ),
                );
            if let Some(opts) = act_opts_row {
                editor_body = editor_body.child(opts);
            }
            card = card.child(editor_body);
        }
        rows.push(card.into_any_element());
    }

    div()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(page_head(
            "Window Rules",
            "Rules run top to bottom. Use ↑ / ↓ to reorder — the first match wins.",
            Some(add_btn.into_any_element()),
            t,
        ))
        .child(preset_row)
        .child(tester)
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(format!("Active rules ({rule_count})"), None, t))
                .child(quiet_list(rows, t)),
        )
        .child(helper_bar(
            BannerKind::Info,
            "Built-in safety rules automatically ignore Caelestia, Wincast, League of Legends / Riot, YASB, Zebar, and MotionWM overlays before your rules run. Trailing .exe is stripped automatically.",
            None,
            t,
        ))
        .into_any_element()
}

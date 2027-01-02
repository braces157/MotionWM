//! Input & Switcher tab: mouse focus, Win-drag, resize/move steps and presets,
//! Alt+Tab App Switcher options, launcher routing, EasyMotion jump labels,
//! Precision Touchpad gestures, and `exec_once` startup commands.

use std::collections::BTreeMap;

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px};
use motionwm::config::{GestureTrigger, GesturesSection, MotionConfig, SizeAmount, SwitcherScope};

use crate::app::SettingsApp;
use crate::form::{chip_strip, slider_row, text_row, toggle_row};
use crate::theme::Theme;
use crate::widgets::{
    btn_danger, btn_ghost, btn_primary, more_drawer, page_head, quiet_list, quiet_row, sec_head,
    sec_note, segmented_bar, tag_pill, text_input_box,
};

fn parse_optional_size(raw: &str, slot: &mut Option<SizeAmount>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        *slot = None;
    } else if let Ok(amt) = SizeAmount::parse_str(trimmed) {
        *slot = Some(amt);
    }
}

struct PresetEditorSpec<'a> {
    title: &'static str,
    rm_prefix: &'static str,
    input_id: &'static str,
    add_id: &'static str,
    placeholder: &'static str,
    hint: &'static str,
    presets: &'a Option<Vec<SizeAmount>>,
    draft: &'a str,
    is_tiled: bool,
}

fn preset_editor_row(
    spec: PresetEditorSpec<'_>,
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let PresetEditorSpec {
        title,
        rm_prefix,
        input_id,
        add_id,
        placeholder,
        hint,
        presets,
        draft,
        is_tiled,
    } = spec;
    let ent = cx.entity();
    let e_rm = ent.clone();
    let e_ed = ent.clone();
    let e_add = ent;
    let fh = app.focus_for(input_id, cx);
    let e_f = fh.clone();

    let labels: Vec<String> = presets
        .as_ref()
        .map(|items| items.iter().map(ToString::to_string).collect())
        .unwrap_or_default();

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
                .child(title),
        )
        .child(chip_strip(
            rm_prefix,
            labels,
            "Built-in defaults",
            t,
            move |idx, cx| {
                e_rm.update(cx, |this, cx| {
                    let slot = if is_tiled {
                        &mut this.store.config.input.tiled_resize_presets
                    } else {
                        &mut this.store.config.input.floating_resize_presets
                    };
                    if let Some(vec) = slot {
                        vec.remove(idx);
                        if vec.is_empty() {
                            *slot = None;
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
                .gap(px(8.0))
                .child(text_input_box(
                    input_id,
                    &fh,
                    fh.is_focused(window),
                    draft,
                    placeholder,
                    true,
                    Some(160.0),
                    t,
                    move |v, _, cx| {
                        e_ed.update(cx, |this, cx| {
                            if is_tiled {
                                this.new_tiled_preset = v;
                            } else {
                                this.new_float_preset = v;
                            }
                            cx.notify();
                        });
                    },
                    |_, _, _| {},
                    move |w, cx| e_f.focus(w, cx),
                ))
                .child(btn_ghost(add_id, "Add preset", true, t, move |_, cx| {
                    e_add.update(cx, |this, cx| {
                        let raw = if is_tiled {
                            this.new_tiled_preset.trim().to_owned()
                        } else {
                            this.new_float_preset.trim().to_owned()
                        };
                        match SizeAmount::parse_str(&raw) {
                            Ok(amt) => {
                                let slot = if is_tiled {
                                    &mut this.store.config.input.tiled_resize_presets
                                } else {
                                    &mut this.store.config.input.floating_resize_presets
                                };
                                slot.get_or_insert_with(Vec::new).push(amt);
                                if is_tiled {
                                    this.new_tiled_preset.clear();
                                } else {
                                    this.new_float_preset.clear();
                                }
                            }
                            Err(_) => this.toast(hint, true, cx),
                        }
                        cx.notify();
                    });
                })),
        )
        .into_any_element()
}

fn add_gesture_binding(this: &mut SettingsApp, cx: &mut Context<SettingsApp>) {
    let trig = this.new_gesture_trigger.trim().to_owned();
    let cmd = this.new_gesture_cmd.trim().to_owned();
    let Some(parsed) = GestureTrigger::parse(&trig) else {
        this.toast(
            "Invalid trigger — use <3|4>:<left|right|up|down|pinch_in|pinch_out>",
            true,
            cx,
        );
        return;
    };
    if cmd.is_empty() {
        this.toast("Enter a MotionWM command for this gesture", true, cx);
        return;
    }
    if this
        .store
        .config
        .gestures
        .bindings
        .keys()
        .any(|k| GestureTrigger::parse(k) == Some(parsed))
    {
        this.toast(format!("Gesture '{trig}' is already bound"), true, cx);
        return;
    }
    let candidate = MotionConfig {
        layout: this.store.config.layout.clone(),
        workspaces: this.store.config.workspaces.clone(),
        tag_rules: this.store.config.tag_rules.clone(),
        scratchpads: this.store.config.scratchpads.clone(),
        modes: this.store.config.modes.clone(),
        gestures: GesturesSection {
            bindings: BTreeMap::from([(trig.clone(), cmd.clone())]),
            ..Default::default()
        },
        ..Default::default()
    };
    if let Err(err) = candidate.validate() {
        this.toast(err.to_string(), true, cx);
        return;
    }
    this.store.config.gestures.bindings.insert(trig, cmd);
    this.new_gesture_trigger.clear();
    this.new_gesture_cmd.clear();
    this.toast("Added gesture binding", false, cx);
}

fn add_exec_once_command(this: &mut SettingsApp, cx: &mut Context<SettingsApp>) {
    let cmd = this.new_exec_once.trim().to_owned();
    if cmd.is_empty() {
        this.toast("Enter a native executable command first", true, cx);
        return;
    }
    // Reuse MotionConfig::validate() so exec_once goes through motionwm's canonical
    // `parse_launch_command` without duplicating or diverging from runtime validation.
    let candidate = MotionConfig {
        exec_once: vec![cmd.clone()],
        ..Default::default()
    };
    if let Err(err) = candidate.validate() {
        this.toast(err.to_string(), true, cx);
        return;
    }
    this.store.config.exec_once.push(cmd);
    this.new_exec_once.clear();
    this.toast("Added startup command", false, cx);
}

fn gestures_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let g = app.store.config.gestures.clone();
    let ent = cx.entity();
    let gt_fh = app.focus_for("new_gesture_trigger", cx);
    let gc_fh = app.focus_for("new_gesture_cmd", cx);
    let (e_gt, e_gc, e_sub, e_add, e_tog) = (
        ent.clone(),
        ent.clone(),
        ent.clone(),
        ent.clone(),
        ent.clone(),
    );
    let (gt_f, gc_f) = (gt_fh.clone(), gc_fh.clone());

    let mut bind_rows = div().flex().flex_col().gap(px(6.0));
    if g.bindings.is_empty() {
        bind_rows = bind_rows.child(sec_note(
            "No gesture bindings yet. Add one like 3:left → focus --next-workspace.",
            t,
        ));
    } else {
        for (idx, (trig, cmd)) in g.bindings.iter().enumerate() {
            let e_rm = ent.clone();
            let trig_rm = trig.clone();
            bind_rows = bind_rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(7.0))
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
                            .min_w_0()
                            .flex_1()
                            .child(tag_pill(trig.clone(), true, t))
                            .child(
                                div()
                                    .font_family(t.mono_family)
                                    .text_size(px(11.5))
                                    .text_color(t.ink_2)
                                    .child(cmd.clone()),
                            ),
                    )
                    .child(btn_danger(
                        ("g-rm", idx),
                        "Remove",
                        true,
                        t,
                        move |_, cx| {
                            e_rm.update(cx, |this, cx| {
                                this.store.config.gestures.bindings.remove(&trig_rm);
                                cx.notify();
                            });
                        },
                    )),
            );
        }
    }

    let core = quiet_list(
        vec![
            toggle_row(
                app,
                "g-en",
                "Enable touchpad gestures",
                "Opt-in Windows Precision Touchpad multi-finger swipes and pinches",
                g.enabled,
                t,
                cx,
                |this, _| {
                    this.store.config.gestures.enabled = !this.store.config.gestures.enabled;
                },
            ),
            slider_row(
                app,
                "g-thr",
                "Swipe threshold",
                "Minimum centroid swipe distance across touchpad span (5–60%)",
                g.swipe_threshold_percent as f64,
                5.0,
                60.0,
                1.0,
                "%",
                152.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.gestures.swipe_threshold_percent =
                        v.round().clamp(5.0, 60.0) as u8;
                },
            ),
            slider_row(
                app,
                "g-cd",
                "Gesture cooldown",
                "Minimum delay between recognized gestures (50–2000 ms)",
                g.cooldown_ms as f64,
                50.0,
                2000.0,
                10.0,
                "ms",
                152.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.gestures.cooldown_ms = v.round().clamp(50.0, 2000.0) as u64;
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
        .child(sec_head(
            "Gesture bindings ([gestures.bindings])",
            Some(sec_note("<3|4>:<left|right|up|down|pinch_in|pinch_out>", t).into_any_element()),
            t,
        ))
        .child(bind_rows)
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(text_input_box(
                    "g-trig",
                    &gt_fh,
                    gt_fh.is_focused(window),
                    &app.new_gesture_trigger,
                    "3:left",
                    true,
                    Some(120.0),
                    t,
                    move |v, _, cx| {
                        e_gt.update(cx, |this, cx| {
                            this.new_gesture_trigger = v;
                            cx.notify();
                        });
                    },
                    |_, _, _| {},
                    move |w, cx| gt_f.focus(w, cx),
                ))
                .child(text_input_box(
                    "g-cmd",
                    &gc_fh,
                    gc_fh.is_focused(window),
                    &app.new_gesture_cmd,
                    "MotionWM command (e.g. focus --next-workspace)",
                    true,
                    None,
                    t,
                    move |v, _, cx| {
                        e_gc.update(cx, |this, cx| {
                            this.new_gesture_cmd = v;
                            cx.notify();
                        });
                    },
                    move |_, _, cx| {
                        e_sub.update(cx, |this, cx| {
                            add_gesture_binding(this, cx);
                            cx.notify();
                        });
                    },
                    move |w, cx| gc_f.focus(w, cx),
                ))
                .child(btn_primary("g-add", "+ Add", true, t, move |_, cx| {
                    e_add.update(cx, |this, cx| {
                        add_gesture_binding(this, cx);
                        cx.notify();
                    });
                })),
        );

    more_drawer(
        "drawer-gestures",
        "Touchpad gestures ([gestures])",
        "Multi-finger swipe & pinch triggers mapped to any MotionWM command",
        format!("{} binds", g.bindings.len()),
        app.drawer_gestures,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_gestures = !this.drawer_gestures;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn exec_once_drawer(
    app: &mut SettingsApp,
    t: &Theme,
    window: &Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let eo = app.store.config.exec_once.clone();
    let ent = cx.entity();
    let eo_fh = app.focus_for("new_exec_once", cx);
    let (e_ed, e_sub, e_add, e_tog) = (ent.clone(), ent.clone(), ent.clone(), ent.clone());
    let eo_f = eo_fh.clone();

    let mut rows = div().flex().flex_col().gap(px(6.0));
    if eo.is_empty() {
        rows = rows.child(sec_note(
            "No startup commands yet. Add a native executable command below.",
            t,
        ));
    } else {
        for (idx, cmd) in eo.iter().enumerate() {
            let e_rm = ent.clone();
            rows = rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(7.0))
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
                            .min_w_0()
                            .flex_1()
                            .child(tag_pill(format!("#{}", idx + 1), false, t))
                            .child(
                                div()
                                    .font_family(t.mono_family)
                                    .text_size(px(11.5))
                                    .text_color(t.ink_2)
                                    .child(cmd.clone()),
                            ),
                    )
                    .child(btn_danger(
                        ("eo-rm", idx),
                        "Remove",
                        true,
                        t,
                        move |_, cx| {
                            e_rm.update(cx, |this, cx| {
                                this.store.config.exec_once.remove(idx);
                                cx.notify();
                            });
                        },
                    )),
            );
        }
    }

    let body = div().flex().flex_col().gap(px(10.0)).child(rows).child(
        div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .child(text_input_box(
                "eo-in",
                &eo_fh,
                eo_fh.is_focused(window),
                &app.new_exec_once,
                r#"wt.exe --maximized or "C:\Tools\app.exe""#,
                true,
                None,
                t,
                move |v, _, cx| {
                    e_ed.update(cx, |this, cx| {
                        this.new_exec_once = v;
                        cx.notify();
                    });
                },
                move |_, _, cx| {
                    e_sub.update(cx, |this, cx| {
                        add_exec_once_command(this, cx);
                        cx.notify();
                    });
                },
                move |w, cx| eo_f.focus(w, cx),
            ))
            .child(btn_primary("eo-add", "+ Add", true, t, move |_, cx| {
                e_add.update(cx, |this, cx| {
                    add_exec_once_command(this, cx);
                    cx.notify();
                });
            })),
    );

    more_drawer(
        "drawer-exec-once",
        "Startup commands (exec_once)",
        "Native executables launched once when MotionWM starts (never re-run on config reload)",
        format!("{} cmds", eo.len()),
        app.drawer_exec_once,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_exec_once = !this.drawer_exec_once;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let cfg = app.store.config.clone();
    let l = &cfg.layout;
    let inp = &cfg.input;
    let sw = &cfg.switcher;

    let focus_card = quiet_list(
        vec![
            toggle_row(
                app,
                "i-ffc",
                "Focus follows mouse",
                "Automatically activate whichever window your cursor touches",
                l.focus_follows_cursor,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.focus_follows_cursor =
                        !this.store.config.layout.focus_follows_cursor;
                },
            ),
            toggle_row(
                app,
                "i-mff",
                "Move mouse to focused window",
                "Centers the cursor inside the new window when switching with keys",
                l.mouse_follows_focus,
                t,
                cx,
                |this, _| {
                    this.store.config.layout.mouse_follows_focus =
                        !this.store.config.layout.mouse_follows_focus;
                },
            ),
            toggle_row(
                app,
                "i-drag",
                "Hold Left Win + drag windows",
                "Drag anywhere inside a window: left button moves, right button resizes",
                inp.drag_with_win,
                t,
                cx,
                |this, _| {
                    this.store.config.input.drag_with_win = !this.store.config.input.drag_with_win;
                },
            ),
        ],
        t,
    );

    let tiled_draft = app.new_tiled_preset.clone();
    let float_draft = app.new_float_preset.clone();
    let step_tiled_draft = app.step_tiled_draft.clone();
    let step_float_draft = app.step_float_draft.clone();
    let step_move_draft = app.step_move_draft.clone();
    let steps_card = quiet_list(
        vec![
            slider_row(
                app,
                "i-rs",
                "Keyboard resize step",
                "How much wider/narrower Alt+= / Alt+- makes a tile (1–25%)",
                inp.resize_step_percent as f64,
                1.0,
                25.0,
                1.0,
                "%",
                152.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.input.resize_step_percent = v.round() as i32;
                },
            ),
            slider_row(
                app,
                "i-fm",
                "Floating move step",
                "100% snaps floating windows straight to the display edge",
                inp.floating_move_step_percent as f64,
                1.0,
                100.0,
                1.0,
                "%",
                152.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.input.floating_move_step_percent = v.round() as i32;
                },
            ),
            text_row(
                app,
                "i-trs",
                "Custom tiled resize step",
                "Optional override accepting % or logical px (e.g. 40px)",
                &step_tiled_draft,
                "Use % above",
                true,
                Some(140.0),
                t,
                window,
                cx,
                |this, v| {
                    this.step_tiled_draft = v.clone();
                    parse_optional_size(&v, &mut this.store.config.input.tiled_resize_step);
                },
            ),
            text_row(
                app,
                "i-frs",
                "Custom floating resize step",
                "Falls back to tiled step when blank (e.g. 80px)",
                &step_float_draft,
                "Same as tiled",
                true,
                Some(140.0),
                t,
                window,
                cx,
                |this, v| {
                    this.step_float_draft = v.clone();
                    parse_optional_size(&v, &mut this.store.config.input.floating_resize_step);
                },
            ),
            text_row(
                app,
                "i-fms",
                "Custom floating move step",
                "Accepts % or logical px (e.g. 64px)",
                &step_move_draft,
                "Use % above",
                true,
                Some(140.0),
                t,
                window,
                cx,
                |this, v| {
                    this.step_move_draft = v.clone();
                    parse_optional_size(&v, &mut this.store.config.input.floating_move_step);
                },
            ),
            preset_editor_row(
                PresetEditorSpec {
                    title: "Tiled resize presets (Win+Alt+W)",
                    rm_prefix: "tp-rm",
                    input_id: "tp-in",
                    add_id: "tp-add",
                    placeholder: "e.g. 33% or 960px",
                    hint: "Use e.g. 33% or 960px",
                    presets: &inp.tiled_resize_presets,
                    draft: &tiled_draft,
                    is_tiled: true,
                },
                app,
                t,
                window,
                cx,
            ),
            preset_editor_row(
                PresetEditorSpec {
                    title: "Floating resize presets",
                    rm_prefix: "fp-rm",
                    input_id: "fp-in",
                    add_id: "fp-add",
                    placeholder: "e.g. 60% or 1280px",
                    hint: "Use e.g. 60% or 1280px",
                    presets: &inp.floating_resize_presets,
                    draft: &float_draft,
                    is_tiled: false,
                },
                app,
                t,
                window,
                cx,
            ),
        ],
        t,
    );

    let e_sw_sc = ent.clone();
    let switcher_card = quiet_list(
        vec![
            quiet_row(
                "Which windows appear",
                "Grouped bundles multiple windows from the same app together",
                segmented_bar(
                    "sw-scope",
                    &[
                        (SwitcherScope::All, "All"),
                        (SwitcherScope::Monitor, "Monitor"),
                        (SwitcherScope::Workspace, "Workspace"),
                        (SwitcherScope::Grouped, "Grouped"),
                    ],
                    sw.scope,
                    t,
                    move |v, _, cx| {
                        e_sw_sc.update(cx, |this, cx| {
                            this.store.config.switcher.scope = v;
                            cx.notify();
                        });
                    },
                ),
                t,
            )
            .into_any_element(),
            toggle_row(
                app,
                "sw-at",
                "Replace Windows Alt+Tab",
                "Intercepts Alt+Tab to show MotionWM's live App Switcher instead",
                sw.replace_alt_tab,
                t,
                cx,
                |this, _| {
                    this.store.config.switcher.replace_alt_tab =
                        !this.store.config.switcher.replace_alt_tab;
                },
            ),
            toggle_row(
                app,
                "sw-min",
                "Show minimized windows",
                "Include minimized apps in the switcher strip",
                sw.show_minimized,
                t,
                cx,
                |this, _| {
                    this.store.config.switcher.show_minimized =
                        !this.store.config.switcher.show_minimized;
                },
            ),
            toggle_row(
                app,
                "sw-th",
                "Live window thumbnails",
                "Uses DWM previews when Hybrid renderer is active",
                sw.show_thumbnails,
                t,
                cx,
                |this, _| {
                    this.store.config.switcher.show_thumbnails =
                        !this.store.config.switcher.show_thumbnails;
                },
            ),
            slider_row(
                app,
                "sw-mc",
                "Visible cards in strip",
                "Maximum cards shown side by side (3–12)",
                sw.max_visible_cards as f64,
                3.0,
                12.0,
                1.0,
                "",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.switcher.max_visible_cards = v.round() as usize;
                },
            ),
        ],
        t,
    );

    let jl_fh = app.focus_for("i-jl", cx);
    let e_jl_ed = ent;
    let e_jl_f = jl_fh.clone();
    let mut jump_badges = div().flex().flex_row().flex_wrap().gap(px(4.0));
    for ch in inp.jump_labels.chars().take(20) {
        jump_badges = jump_badges.child(
            div()
                .min_w(px(20.0))
                .h(px(20.0))
                .px(px(5.0))
                .rounded(px(4.5))
                .bg(t.accent_soft)
                .border_1()
                .border_color(t.accent)
                .font_family(t.mono_family)
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(t.accent_ink)
                .flex()
                .items_center()
                .justify_center()
                .child(ch.to_ascii_uppercase().to_string()),
        );
    }

    let launch_card = quiet_list(
        vec![
            toggle_row(
                app,
                "i-rl",
                "Open launcher on pointer monitor",
                "Routes your launcher to whichever screen your mouse is on",
                inp.route_launcher_to_cursor_monitor,
                t,
                cx,
                |this, _| {
                    this.store.config.input.route_launcher_to_cursor_monitor =
                        !this.store.config.input.route_launcher_to_cursor_monitor;
                },
            ),
            text_row(
                app,
                "i-bwm",
                "Bare Left Win tap message",
                "Sent when tapping Left Win alone (leave blank to keep normal Start menu)",
                &inp.bare_win_message,
                "Wincast_Toggle (blank disables)",
                true,
                Some(190.0),
                t,
                window,
                cx,
                |this, v| {
                    this.store.config.input.bare_win_message = v;
                },
            ),
            div()
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(t.ink)
                                        .child("Jump label keys (Alt+J)"),
                                )
                                .child(div().text_size(px(11.5)).text_color(t.ink_3).child(
                                    "2–36 unique ASCII letters/digits flashed over windows",
                                )),
                        )
                        .child(text_input_box(
                            "i-jl",
                            &jl_fh,
                            jl_fh.is_focused(window),
                            &inp.jump_labels,
                            "asdfghjklqwertyuiop",
                            true,
                            Some(200.0),
                            t,
                            move |v, _, cx| {
                                e_jl_ed.update(cx, |this, cx| {
                                    this.store.config.input.jump_labels = v;
                                    cx.notify();
                                });
                            },
                            |_, _, _| {},
                            move |w, cx| e_jl_f.focus(w, cx),
                        )),
                )
                .child(jump_badges)
                .into_any_element(),
            toggle_row(
                app,
                "i-ojl",
                "Show jump labels in Overview",
                "Overlay quick-jump letters inside Win+O Overview",
                inp.overview_jump_labels,
                t,
                cx,
                |this, _| {
                    this.store.config.input.overview_jump_labels =
                        !this.store.config.input.overview_jump_labels;
                },
            ),
            toggle_row(
                app,
                "i-jam",
                "Current monitor only",
                "Restrict Alt+J labels to the display you are focused on",
                inp.jump_active_monitor_only,
                t,
                cx,
                |this, _| {
                    this.store.config.input.jump_active_monitor_only =
                        !this.store.config.input.jump_active_monitor_only;
                },
            ),
        ],
        t,
    );

    let d_gestures = gestures_drawer(app, t, window, cx);
    let d_exec_once = exec_once_drawer(app, t, window, cx);

    div()
        .flex()
        .flex_col()
        .gap(px(22.0))
        .child(page_head(
            "Input & Switcher",
            "Mouse focus, Win-drag, resize speeds, launcher routing, jump labels, gestures, startup apps, and live App Switcher.",
            None,
            t,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "Mouse & focus",
                    Some(sec_note("How your pointer interacts with tiled windows", t).into_any_element()),
                    t,
                ))
                .child(focus_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "Resize & move step sizes",
                    Some(sec_note("Accepts percentages (5%) or pixels (80px)", t).into_any_element()),
                    t,
                ))
                .child(steps_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "App Switcher (Alt+W)",
                    Some(sec_note("Live strip of running windows", t).into_any_element()),
                    t,
                ))
                .child(switcher_card),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "Launcher & EasyMotion jump labels",
                    Some(sec_note("Alt+J jumps straight to any visible window", t).into_any_element()),
                    t,
                ))
                .child(launch_card),
        )
        .child(d_gestures)
        .child(d_exec_once)
        .into_any_element()
}

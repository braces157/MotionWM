//! About tab: version header, tray/startup/update toggles, config file path, and quick-start shortcuts.

use gpui::{
    AnyElement, ClipboardItem, Context, IntoElement, ParentElement, Styled, Window, div, px, svg,
};

use crate::app::SettingsApp;
use crate::form::toggle_row_state;
use crate::startup::set_startup_enabled;
use crate::store::{open_config_folder, open_url, trigger_tray_reload};
use crate::theme::Theme;
use crate::widgets::{
    btn_ghost, btn_primary, kbd_badge, page_head, quiet_list, quiet_row, sec_head, sec_note,
};

pub fn render(
    app: &mut SettingsApp,
    t: &Theme,
    _window: &mut Window,
    cx: &mut Context<SettingsApp>,
) -> AnyElement {
    let ent = cx.entity();
    let cfg = &app.store.config;
    let e_rel = ent.clone();
    let e_gh = ent.clone();
    let e_dl = ent.clone();
    let e_cp = ent.clone();
    let e_open = ent.clone();
    let path_str = app.store.path.display().to_string();
    let path_for_copy = path_str.clone();
    let path_for_open = app.store.path.clone();

    let hero = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(16.0))
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(t.bg_card)
        .border_1()
        .border_color(t.line_hi)
        .child(
            div()
                .relative()
                .size(px(46.0))
                .flex_shrink_0()
                .child(
                    svg()
                        .path("brand/sym_anchor.svg")
                        .size(px(46.0))
                        .text_color(t.brand_anchor),
                )
                .child(
                    svg()
                        .path("brand/sym_active.svg")
                        .absolute()
                        .inset_0()
                        .size(px(46.0))
                        .text_color(t.brand_active),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(17.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(format!("MotionWM {}", env!("CARGO_PKG_VERSION"))),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(t.ink_2)
                        .child("Windows 11 x64 · Direct3D 11 · GPL-3.0-only"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .gap(px(8.0))
                .child(btn_ghost("ab-gh", "GitHub", false, t, move |_, cx| {
                    open_url("https://github.com/braces157/MotionWM");
                    e_gh.update(cx, |this, cx| {
                        this.toast("Opened GitHub repository", false, cx);
                        cx.notify();
                    });
                }))
                .child(btn_primary("ab-rel", "Releases", false, t, move |_, cx| {
                    open_url("https://github.com/braces157/MotionWM/releases");
                    e_dl.update(cx, |this, cx| {
                        this.toast("Opened GitHub Releases", false, cx);
                        cx.notify();
                    });
                })),
        );

    let startup_on = app.startup_enabled.unwrap_or(false);
    let startup_busy = app.startup_enabled.is_none() && app.startup_error.is_none();
    let startup_sub = if let Some(err) = app.startup_error.clone() {
        err
    } else if app.startup_enabled.is_none() {
        "Checking Windows startup registration…".to_owned()
    } else {
        "Launches MotionWMTray at sign-in (uses a scheduled task when administrator mode is saved)"
            .to_owned()
    };
    let adm_on = cfg.app.always_run_as_admin;
    let upd_on = cfg.updates.check_on_startup;
    let auto_on = cfg.updates.auto_install;
    let core = quiet_list(
        vec![
            toggle_row_state(
                app,
                "ab-startup",
                "Start with Windows",
                startup_sub.as_str(),
                startup_on,
                startup_busy,
                t,
                cx,
                move |this, cx| {
                    if let Some(err) = this.startup_error.clone() {
                        this.toast(err, true, cx);
                        this.refresh_startup_async(cx);
                        return;
                    }
                    let Some(cur_state) = this.startup_enabled else {
                        this.toast(
                            "Still checking Windows startup status — try again in a moment",
                            false,
                            cx,
                        );
                        return;
                    };
                    if this.store.config.app.always_run_as_admin
                        != this.store.baseline.app.always_run_as_admin
                    {
                        this.toast(
                            "Save your administrator setting first before changing Startup",
                            true,
                            cx,
                        );
                        return;
                    }
                    let want_admin = this.store.config.app.always_run_as_admin;
                    match set_startup_enabled(!cur_state, want_admin) {
                        Ok(msg) => {
                            this.toast(msg, false, cx);
                            this.refresh_startup_async(cx);
                        }
                        Err(err) => this.toast(err, true, cx),
                    }
                },
            ),
            toggle_row_state(
                app,
                "ab-adm",
                "Always open as administrator",
                "Required to manage & capture shortcuts inside elevated apps like Task Manager",
                adm_on,
                false,
                t,
                cx,
                |this, _| {
                    this.store.config.app.always_run_as_admin =
                        !this.store.config.app.always_run_as_admin;
                },
            ),
            toggle_row_state(
                app,
                "ab-upd",
                "Check for updates automatically",
                "Checks GitHub Releases when MotionWMTray starts and periodically while running",
                upd_on,
                false,
                t,
                cx,
                |this, _| {
                    this.store.config.updates.check_on_startup =
                        !this.store.config.updates.check_on_startup;
                },
            ),
            toggle_row_state(
                app,
                "ab-auto",
                "Install updates automatically",
                "Downloads, verifies SHA-256 checksums, and updates installed copies",
                auto_on,
                false,
                t,
                cx,
                |this, _| {
                    this.store.config.updates.auto_install =
                        !this.store.config.updates.auto_install;
                },
            ),
        ],
        t,
    );

    let file_row = quiet_list(
        vec![
            quiet_row(
                "Active config file",
                path_str,
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .child(btn_ghost("ab-cp", "Copy path", true, t, move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path_for_copy.clone()));
                        e_cp.update(cx, |this, cx| {
                            this.toast("Copied config path", false, cx);
                            cx.notify();
                        });
                    }))
                    .child(btn_ghost(
                        "ab-open",
                        "Open folder",
                        true,
                        t,
                        move |_, cx| {
                            open_config_folder(&path_for_open);
                            e_open.update(cx, |this, cx| {
                                this.toast("Opened config folder", false, cx);
                                cx.notify();
                            });
                        },
                    )),
                t,
            )
            .into_any_element(),
        ],
        t,
    );

    let cheat_items = [
        ("Overview & drag windows", "Win + O"),
        ("Jump to any window", "Alt + J"),
        ("Toggle scratchpad", "Alt + Shift + S"),
        ("Live App Switcher", "Alt + W"),
        ("Reload config.toml", "Alt + Shift + O"),
        ("Stop & restore windows", "Alt + Shift + Q"),
    ];
    let mut cheat_grid = div().flex().flex_col().gap(px(10.0)).w_full();
    for chunk in cheat_items.chunks(2) {
        let mut row = div().flex().flex_row().gap(px(10.0)).w_full();
        for &(desc, keys) in chunk {
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.line_hi)
                    .child(div().text_size(px(12.2)).text_color(t.ink_2).child(desc))
                    .child(div().flex_shrink_0().child(kbd_badge(keys, t))),
            );
        }
        cheat_grid = cheat_grid.child(row);
    }

    div()
        .flex()
        .flex_col()
        .gap(px(22.0))
        .child(page_head(
            "About",
            "Version info, Windows startup, administrator mode, and automatic updates.",
            Some(
                btn_ghost(
                    "ab-reload-app",
                    "Reload MotionWM",
                    false,
                    t,
                    move |_, cx| {
                        e_rel.update(cx, |this, cx| {
                            match trigger_tray_reload() {
                                Ok(msg) => this.toast(msg, false, cx),
                                Err(err) => this.toast(err, true, cx),
                            }
                            cx.notify();
                        });
                    },
                )
                .into_any_element(),
            ),
            t,
        ))
        .child(hero)
        .child(core)
        .child(file_row)
        .child(
            div()
                .flex()
                .flex_col()
                .child(sec_head(
                    "5-second quick start",
                    Some(
                        sec_note("The only 6 shortcuts you need on day one", t).into_any_element(),
                    ),
                    t,
                ))
                .child(cheat_grid),
        )
        .into_any_element()
}

//! Collapsible Motion drawers: per-event timings/styles and renderer/GPU options.

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div, px};
use motionwm::config::{AnimationStyle, MotionSection, RendererMode};

use super::STYLE_OPTS;
use crate::app::SettingsApp;
use crate::form::{slider_row, toggle_row};
use crate::theme::Theme;
use crate::widgets::{btn_ghost, more_drawer, quiet_list, quiet_row, segmented_bar};

pub fn timings_drawer(app: &SettingsApp, t: &Theme, cx: &mut Context<SettingsApp>) -> AnyElement {
    let m = app.store.config.motion;
    let ent = cx.entity();

    let style_row = |id: &'static str,
                     title: &'static str,
                     sub: &'static str,
                     cur: AnimationStyle,
                     apply: fn(&mut MotionSection, AnimationStyle)| {
        let e = ent.clone();
        quiet_row(
            title,
            sub,
            segmented_bar(id, &STYLE_OPTS, cur, t, move |v, _, cx| {
                e.update(cx, |this, cx| {
                    apply(&mut this.store.config.motion, v);
                    cx.notify();
                });
            }),
            t,
        )
        .into_any_element()
    };

    let ms = |id: &'static str,
              title: &'static str,
              sub: &'static str,
              val: u64,
              apply: fn(&mut MotionSection, u64)| {
        slider_row(
            app,
            id,
            title,
            sub,
            val as f64,
            0.0,
            2000.0,
            5.0,
            "ms",
            148.0,
            t,
            cx,
            move |this, v, _| apply(&mut this.store.config.motion, v.round() as u64),
        )
    };

    let body = quiet_list(
        vec![
            style_row(
                "st-open",
                "Open window style",
                "How newly launched windows enter",
                m.open_style,
                |s, v| s.open_style = v,
            ),
            style_row(
                "st-close",
                "Close window style",
                "How closing windows disappear",
                m.close_style,
                |s, v| s.close_style = v,
            ),
            style_row(
                "st-move",
                "Move & reflow style",
                "How existing tiles move on layout change",
                m.move_style,
                |s, v| s.move_style = v,
            ),
            style_row(
                "st-ws",
                "Workspace switch style",
                "How switching workspaces transitions",
                m.workspace_style,
                |s, v| s.workspace_style = v,
            ),
            style_row(
                "st-sp",
                "Scratchpad style",
                "Used by Alt+Shift+S and Win+Alt+Space",
                m.scratchpad_style,
                |s, v| s.scratchpad_style = v,
            ),
            ms(
                "ms-open",
                "Open window",
                "Default 170 ms",
                m.open_ms,
                |s, v| s.open_ms = v,
            ),
            ms(
                "ms-close",
                "Close window",
                "Duration when close style ≠ None (default 140 ms)",
                m.close_ms,
                |s, v| s.close_ms = v,
            ),
            ms(
                "ms-reflow",
                "Reflow or layout change",
                "Default 180 ms",
                m.reflow_or_swap_ms,
                |s, v| s.reflow_or_swap_ms = v,
            ),
            ms(
                "ms-swap",
                "Same-size swap",
                "Defaults to reflow duration when unset",
                m.swap_ms.unwrap_or(m.reflow_or_swap_ms),
                |s, v| s.swap_ms = Some(v),
            ),
            ms(
                "ms-ws",
                "Switch workspace",
                "Default 165 ms",
                m.workspace_switch_ms,
                |s, v| s.workspace_switch_ms = v,
            ),
            ms(
                "ms-mf",
                "Move window & follow",
                "Default 145 ms",
                m.move_and_follow_ms,
                |s, v| s.move_and_follow_ms = v,
            ),
            ms(
                "ms-mon",
                "Move across displays",
                "Mixed-DPI repaint grace (default 220 ms)",
                m.monitor_transfer_ms,
                |s, v| s.monitor_transfer_ms = v,
            ),
            ms(
                "ms-sm",
                "Small resize & float nudge",
                "Default 75 ms",
                m.small_adjustment_ms,
                |s, v| s.small_adjustment_ms = v,
            ),
            ms(
                "ms-brd",
                "Focus border color fade",
                "Default 250 ms",
                m.border_ms,
                |s, v| s.border_ms = v,
            ),
        ],
        t,
    );

    let e_tog = ent;
    more_drawer(
        "drawer-motion-time",
        "All animation speeds & styles",
        "Fine-tune every single event: close, reflow, same-size swap, move across monitors, and border fade",
        "14 options",
        app.drawer_motion_time,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_motion_time = !this.drawer_motion_time;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

pub fn gpu_drawer(app: &mut SettingsApp, t: &Theme, cx: &mut Context<SettingsApp>) -> AnyElement {
    let m = app.store.config.motion;
    let ent = cx.entity();
    let e_rend = ent.clone();
    let e_dn = ent.clone();
    let e_up = ent.clone();
    let e_auto = ent.clone();

    let body = quiet_list(
        vec![
            quiet_row(
                "Animation engine",
                "Hybrid GPU is fastest; Native disables transition overlays",
                segmented_bar(
                    "m-rend",
                    &[
                        (RendererMode::Hybrid, "Hybrid GPU"),
                        (RendererMode::Legacy, "Legacy DWM"),
                        (RendererMode::Native, "Native"),
                    ],
                    m.renderer.unwrap_or(if m.compositor_slides {
                        RendererMode::Hybrid
                    } else {
                        RendererMode::Legacy
                    }),
                    t,
                    move |v, _, cx| {
                        e_rend.update(cx, |this, cx| {
                            this.store.config.motion.renderer = Some(v);
                            if v == RendererMode::Native {
                                this.toast("Native engine disables transition overlays", false, cx);
                            }
                            cx.notify();
                        });
                    },
                ),
                t,
            )
            .into_any_element(),
            toggle_row(
                app,
                "m-cs",
                "Compositor-clock slides",
                "Sync legacy overlay timing with Windows DWM refresh",
                m.compositor_slides,
                t,
                cx,
                |this, _| {
                    this.store.config.motion.compositor_slides =
                        !this.store.config.motion.compositor_slides;
                },
            ),
            toggle_row(
                app,
                "m-gsc",
                "Cache GPU window textures",
                "Keep WGC window snapshots in VRAM for instant fluid motion",
                m.gpu_surface_cache,
                t,
                cx,
                |this, _| {
                    this.store.config.motion.gpu_surface_cache =
                        !this.store.config.motion.gpu_surface_cache;
                },
            ),
            toggle_row(
                app,
                "m-arp",
                "Adaptive repaint protection",
                "Prevents white flashes while slow apps finish resizing",
                m.adaptive_repaint_protection,
                t,
                cx,
                |this, _| {
                    this.store.config.motion.adaptive_repaint_protection =
                        !this.store.config.motion.adaptive_repaint_protection;
                },
            ),
            quiet_row(
                "GPU memory budget (MB)",
                "Auto uses 1% of RAM (64–160 MB). Manual range: 16–1024 MB",
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(btn_ghost("m-bud-dn", "−16", true, t, move |_, cx| {
                        e_dn.update(cx, |this, cx| {
                            let cur = this.store.config.motion.gpu_memory_budget_mb.unwrap_or(160);
                            this.store.config.motion.gpu_memory_budget_mb =
                                Some(cur.saturating_sub(16).max(16));
                            cx.notify();
                        });
                    }))
                    .child(
                        div()
                            .min_w(px(68.0))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .bg(t.bg_pill)
                            .border_1()
                            .border_color(t.line)
                            .font_family(t.mono_family)
                            .text_size(px(11.5))
                            .text_color(t.ink)
                            .flex()
                            .justify_center()
                            .child(
                                m.gpu_memory_budget_mb
                                    .map_or_else(|| "Auto".to_owned(), |mb| format!("{mb} MB")),
                            ),
                    )
                    .child(btn_ghost("m-bud-up", "+16", true, t, move |_, cx| {
                        e_up.update(cx, |this, cx| {
                            let cur = this.store.config.motion.gpu_memory_budget_mb.unwrap_or(160);
                            this.store.config.motion.gpu_memory_budget_mb =
                                Some((cur + 16).min(1024));
                            cx.notify();
                        });
                    }))
                    .child(btn_ghost("m-bud-auto", "Auto", true, t, move |_, cx| {
                        e_auto.update(cx, |this, cx| {
                            this.store.config.motion.gpu_memory_budget_mb = None;
                            cx.notify();
                        });
                    })),
                t,
            )
            .into_any_element(),
            slider_row(
                app,
                "m-mcs",
                "Max cached surfaces",
                "Window snapshots kept warm in GPU memory (2–64)",
                m.max_cached_surfaces as f64,
                2.0,
                64.0,
                1.0,
                "",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.motion.max_cached_surfaces = v.round() as usize;
                },
            ),
            slider_row(
                app,
                "m-mv",
                "Max cached sizes per window",
                "Recent resolutions kept ready during rapid resizes (1–8)",
                m.max_variants_per_window as f64,
                1.0,
                8.0,
                1.0,
                "",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.motion.max_variants_per_window = v.round() as usize;
                },
            ),
            slider_row(
                app,
                "m-ret",
                "Capture retention",
                "How long unused textures stay cached before freeing (ms)",
                m.capture_retention_ms as f64,
                250.0,
                60_000.0,
                250.0,
                "ms",
                136.0,
                t,
                cx,
                |this, v, _| {
                    this.store.config.motion.capture_retention_ms = v.round() as u64;
                },
            ),
            toggle_row(
                app,
                "m-diag",
                "Diagnostics logging",
                "Extra validation telemetry when debugging frame drops",
                m.diagnostics,
                t,
                cx,
                |this, _| {
                    this.store.config.motion.diagnostics = !this.store.config.motion.diagnostics;
                },
            ),
        ],
        t,
    );

    let e_tog = ent;
    more_drawer(
        "drawer-motion-gpu",
        "Renderer & GPU performance",
        "Hybrid DirectComposition engine, texture caching, repaint protection, and diagnostics",
        "9 options",
        app.drawer_motion_gpu,
        body.into_any_element(),
        t,
        move |_, cx| {
            e_tog.update(cx, |this, cx| {
                this.drawer_motion_gpu = !this.drawer_motion_gpu;
                cx.notify();
            });
        },
    )
    .into_any_element()
}

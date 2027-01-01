//! Pure-Rust GPUI Settings studio for MotionWM.
//!
//! Launches standalone with frameless Windows chrome and accepts an optional
//! `--config <path>` override so test runs never touch the live user config.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod app;
mod assets;
mod chrome;
mod form;
mod palette;
mod previews;
mod shortcuts_data;
mod store;
mod tabs;
mod theme;
mod widgets;

use std::env;
use std::path::PathBuf;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::app::SettingsApp;
use crate::assets::SettingsAssets;
use crate::store::default_config_path;

fn parse_config_arg() -> PathBuf {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config"
            && let Some(path) = args.next()
        {
            return PathBuf::from(path);
        }
    }
    default_config_path()
}

fn main() {
    let config_path = parse_config_arg();
    application()
        .with_assets(SettingsAssets)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1160.0), px(790.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("MotionWM Settings".into()),
                        appears_transparent: true,
                        traffic_light_position: None,
                    }),
                    window_min_size: Some(size(px(860.0), px(620.0))),
                    ..Default::default()
                },
                move |_window, cx| cx.new(|cx| SettingsApp::new(config_path.clone(), cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

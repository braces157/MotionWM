//! Pure-Rust GPUI Settings studio for MotionWM.
//!
//! Launches standalone with frameless Windows chrome, takes the shared
//! `Local\MotionWM_Settings` single-instance lock (pass `--allow-multi` to run
//! side by side), and accepts `--config <path>` to target a specific TOML file.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod app;
mod assets;
mod chrome;
mod form;
mod identify;
mod instance;
mod key_capture;
mod palette;
mod previews;
mod shortcuts_data;
mod startup;
mod store;
mod tabs;
mod theme;
mod widgets;

use std::env;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::app::SettingsApp;
use crate::assets::SettingsAssets;
use crate::instance::{InstanceLock, acquire};
use crate::store::default_config_path;

struct CliArgs {
    config_path: PathBuf,
    allow_multi: bool,
}

fn parse_args() -> CliArgs {
    let mut config_path = default_config_path();
    let mut allow_multi = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config"
            && let Some(path) = args.next()
        {
            config_path = PathBuf::from(path);
        } else if arg == "--allow-multi" {
            allow_multi = true;
        }
    }
    CliArgs {
        config_path,
        allow_multi,
    }
}

fn main() {
    let cli = parse_args();
    let guard = match acquire(cli.allow_multi) {
        InstanceLock::Primary(guard) => Arc::new(guard),
        InstanceLock::SecondaryNotified => return,
    };

    let config_path = cli.config_path;
    application()
        .with_assets(SettingsAssets)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1160.0), px(790.0)), cx);
            let guard = Arc::clone(&guard);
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
                move |window, cx| {
                    let guard = Arc::clone(&guard);
                    let app = cx.new(|cx| SettingsApp::new(config_path.clone(), guard, cx));
                    let root_focus = app.read(cx).root_focus.clone();
                    root_focus.focus(window, cx);
                    app
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

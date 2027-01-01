# `motionwm-settings`

Pure-Rust [GPUI](https://github.com/zed-industries/gpui) (`0.3.0`) Settings studio for MotionWM on Windows 11. It links directly against the root `motionwm` crate so config types, easing curves, layout modes, backdrop styles, window rules, and IPC reload stay in sync with `motionwm.exe` while leaving the existing C# WinForms Settings app (`desktop/`) untouched.

## Safe Test Launch

Pass `--config <path>` to test without modifying your live `%APPDATA%\MotionWM\config.toml`:

```powershell
cargo build --release -p motionwm-settings
.\target\release\motionwm-settings.exe --config "$env:TEMP\motionwm-test.toml"
```

Omitting `--config` opens `%APPDATA%\MotionWM\config.toml`. This crate does not acquire the WinForms Settings single-instance mutex (`Local\MotionWM_Settings`), so both apps can run side by side while testing.

## Persistence & Reload

- Loads the root TOML file directly (does not flatten `imports`) and preserves invalid files instead of overwriting them.
- Validates through `MotionConfig::check_file_with_root` using a sibling temp file so relative `imports` resolve correctly.
- Backs up existing config files to `config.toml.bak` before saving.
- Writes atomically via a sibling `.config.toml.gpui-*.tmp` file and Win32 `MoveFileExW` (`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`).
- Sends `IpcRequest::ReloadChecked` with the written SHA-256 hash to the running MotionWM pipe, and exposes `signal_tray_reload` from the About tab.

## Module Map

```text
src/
├── main.rs            # Entry point, --config arg, transparent frameless WindowOptions
├── app.rs             # SettingsApp state, actions, animations tick, root Render
├── chrome.rs          # Sidebar (animated corner-bracket nav), titlebar, Save Bar, Toast
├── palette.rs         # Ctrl+K command/setting search index and modal view
├── form.rs            # Shared toggle/slider/text/hex/chip/hero builders
├── widgets.rs         # Low-level primitives (buttons, cards, drawers, sliders, inputs)
├── anim.rs            # Tweens, ToggleAnims, LayoutAnimState, SurfaceAnimState
├── theme.rs           # Obsidian (dark) and Paper (light) tokens and color helpers
├── assets.rs          # Embedded monochrome icons and two-tone MotionWM brand SVGs
├── store.rs           # Load, validate, diff, atomic write, ReloadChecked IPC, shell actions
├── shortcuts_data.rs  # Verbatim loader for desktop/ui/shortcuts.txt (102 entries) + conflicts
├── previews/
│   ├── mod.rs         # Shared preview enums, labels, layout geometry, scrim, fallback displays
│   ├── motion.rs      # Real motionwm::timeline::Pose hero, curve scrub plot, Quick Feel cards
│   ├── layout.rs      # Morphing layout hero with amber calipers + 11 mini wireframes
│   └── surfaces.rs    # Morphing surfaces hero + 5 backdrop Material cards
└── tabs/
    ├── mod.rs
    ├── motion/        # mod.rs, hero.rs, drawers.rs
    ├── layout/        # mod.rs, drawers.rs
    ├── surfaces/      # mod.rs, drawers.rs
    ├── displays.rs    # Responsive multi-monitor stage + 2s Identify overlay
    ├── input.rs       # Focus, Win-drag, resize steps/presets, App Switcher, jump labels
    ├── shortcuts.rs   # Searchable catalog, heatmap, key capture, conflict banner, custom bind
    ├── rules.rs       # 1-click presets, live RuleEngine tester, reorderable list & editor
    ├── toml_view.rs   # Live diff / full TOML view, validation, copy/reset, imports
    └── about.rs       # Version header, read-only Startup indicator, updates, quick start
```

## Checks

Run from the workspace root:

```powershell
cargo fmt -p motionwm-settings
cargo clippy -p motionwm-settings --all-targets
cargo test -p motionwm-settings
cargo build --release -p motionwm-settings
```

## Current Test-Build Limitations

- Shortcut capture uses GPUI window key events only (no global `WH_KEYBOARD_LL` hook yet), so system-intercepted chords like `Win+*` or `Alt+Tab` cannot be captured in-app.
- **Start with Windows** is a read-only indicator in this test build (`is_startup_enabled`); toggle it in the tray/WinForms Settings.
- Window Rules reorder with `↑` / `↓` buttons rather than pointer drag-and-drop, and Displays supports click-to-select + `Identify` rather than dragging monitor positions.

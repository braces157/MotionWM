# `motionwm-settings`

Pure-Rust [GPUI](https://github.com/zed-industries/gpui) (`0.3.0`) Settings studio for MotionWM on Windows 11. It links directly against the root `motionwm` crate so config types, easing curves, layout modes, backdrop styles, window rules, and IPC reload stay in sync with `motionwm.exe`.

`MotionWMTray.exe` prefers `motionwm-settings.exe` when present alongside it (falling back to `MotionWMSettings.exe`). `MotionWMSettings.exe` remains installed because `motionwm.exe` uses it with `--bars` to host stacked group tab bars.

## Launch Options

```powershell
cargo build --release -p motionwm-settings
.\target\release\motionwm-settings.exe --config "$env:TEMP\motionwm-test.toml" --allow-multi
```

- `--config <path>` targets a specific file (defaults to `%APPDATA%\MotionWM\config.toml`).
- `--allow-multi` bypasses the shared `Local\MotionWM_Settings` single-instance mutex so you can run a test copy beside an open Settings window. Without it, a second launch signals `Local\MotionWM_ShowSettings` to surface the existing window.

## Persistence & Reload

- Loads the root TOML file directly (does not flatten `imports`) and preserves invalid files instead of overwriting them.
- Patches only changed keys via `toml_edit` so untouched comments, inline comments, key order, and formatting stay intact.
- Refuses to overwrite if the file changed on disk outside Settings (shows **Reload from disk**).
- Validates through `MotionConfig::check_file_with_root` using a sibling temp file so relative `imports` resolve correctly.
- Writes `config.toml.bak` atomically and surfaces backup errors before replacing `config.toml` atomically via Win32 `MoveFileExW` (`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`).
- Sends `IpcRequest::ReloadChecked` with the written SHA-256 hash to the running MotionWM pipe, and exposes `signal_tray_reload` from the About tab.

## Desktop Integration

- **Shortcut capture (`key_capture.rs`):** installs a scoped `WH_KEYBOARD_LL` hook on a dedicated thread only while recording, intercepts `Win+*` chords and matching key-ups, ignores Right Win, rejects `Alt+Tab` / `Alt+Shift+Q` and Shift-only chords, unbinds on bare `Backspace`/`Delete`, and auto-unhooks on `Escape`, focus loss, or drop.
- **Start with Windows (`startup.rs`):** reads `Startup\MotionWM.lnk`, `StartupApproved`, and scheduled task `MotionWM - <SID>`, creates/removes the shortcut via COM (`IShellLinkW` + `IPersistFile`), and delegates elevated task registration to `MotionWMTray.exe --install-startup-task`.
- **Single-instance (`instance.rs`):** shares `Local\MotionWM_Settings` and `Local\MotionWM_ShowSettings` with `desktop/ui/Program.cs`, `AutoUpdater`, and `setup.iss`.

## Module Map

```text
src/
├── main.rs            # Entry point, CLI flags (--config, --allow-multi), WindowOptions
├── app.rs             # SettingsApp state, actions, capture polling, animations tick, Render
├── chrome.rs          # Sidebar (animated corner-bracket nav), titlebar, Save Bar, Toast
├── palette.rs         # Ctrl+K command/setting search index and modal view
├── form.rs            # Shared toggle/slider/text/hex/chip/hero builders
├── widgets.rs         # Low-level primitives (buttons, cards, drawers, sliders, inputs)
├── anim.rs            # Tweens, ToggleAnims, LayoutAnimState, SurfaceAnimState
├── theme.rs           # Obsidian (dark) and Paper (light) tokens and color helpers
├── assets.rs          # Embedded monochrome icons and two-tone MotionWM brand SVGs
├── store.rs           # toml_edit patching, validation, diff, external-change check, atomic save, IPC
├── instance.rs        # Shared Local\MotionWM_Settings mutex + wake event watcher
├── key_capture.rs     # Scoped WH_KEYBOARD_LL thread for live shortcut recording
├── startup.rs         # Startup\MotionWM.lnk + StartupApproved + scheduled task helper
├── shortcuts_data.rs  # Verbatim loader for desktop/ui/shortcuts.txt (105 entries) + conflicts
├── previews/          # mod.rs, motion.rs, layout.rs, surfaces.rs
└── tabs/              # motion/, layout/, surfaces/, displays, input, shortcuts, rules, toml_view, about
```

## Checks

```powershell
cargo fmt -p motionwm-settings
cargo clippy -p motionwm-settings --all-targets -- -D warnings
cargo test -p motionwm-settings
cargo build --release -p motionwm-settings
```

## Remaining Limitations

- `desktop/package.ps1` does not yet bundle `motionwm-settings.exe` into the release ZIP/installer (pending a `+crt-static` packaging check for GPUI).
- Stacked group tab bars (`--bars`) remain hosted by `MotionWMSettings.exe`.
- Window Rules reorder with `↑` / `↓` buttons rather than pointer drag-and-drop, and Displays supports click-to-select + `Identify` rather than dragging monitor positions.

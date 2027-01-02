# Contributing to MotionWM

Thanks for your interest in contributing to MotionWM! Follow these rules so changes stay safe for users' desktops and easy to review.

## Prerequisites

- **OS:** Windows 11, x64 (build 22000 or newer)
- **Toolchain:** [Git](https://git-scm.com/download/win), [stable Rust](https://rustup.rs/) (`x86_64-pc-windows-msvc`), and [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with **Desktop development with C++** and a Windows SDK
- **Desktop helpers:** Built-in Windows .NET Framework 4.x compiler (`csc.exe`) for `MotionWMTray.exe` and `MotionWMSettings.exe`

## Workflow & Pull Request Rules

1. **Branch from `main`** using a descriptive branch name (for example `feat/my-feature`, `fix/my-bug`, or `docs/update-guide`). Do not push directly to `main`.
2. **Keep PRs focused** on one feature or fix. Open an issue first before starting large architectural changes or breaking config/IPC changes.
3. **Commit messages:** Use clear, concise conventional prefixes (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`).
4. **Privacy:** Remove private window titles, usernames, tokens, and personal messages from logs, screenshots, and recordings before attaching them to issues or PRs.
5. **Licensing:** By submitting a PR, you agree that your contribution is licensed under `GPL-3.0-only` (see [LICENSE](LICENSE)).

## Engineering & Desktop Safety Rules

- **Always restore OS state:** Any mutation to windows, styles, borders, hooks, overlays, or Windows shell surfaces (such as the taskbar) must be cleanly reversed on normal exit (`Alt + Shift + Q` / `motionwm stop`), emergency stop, and crash recovery (`motionwm recover` via `RecoveryJournal`). Never leave user windows or shell UI stuck hidden.
- **Keep config, Settings UI, and shortcuts in sync:**
  - New TOML options in [src/config.rs](src/config.rs) must preserve backward compatibility (`#[serde(default)]`), be documented in [config.example.toml](config.example.toml), and be exposed in the GPUI Settings studio under [crates/motionwm-settings](crates/motionwm-settings). The legacy WinForms [desktop/ui/Settings.cs](desktop/ui/Settings.cs) fallback is frozen for new options; only update it when changing defaults of options it already exposes (verified by `tests/settings.rs`).
  - New default shortcuts in [src/input.rs](src/input.rs) and [src/input/bindings.rs](src/input/bindings.rs) must be added to [desktop/ui/shortcuts.txt](desktop/ui/shortcuts.txt) (verified by `the_settings_show_what_the_shortcuts_do`).
- **Keep the animation path fast:** Do not put config parsing, file I/O, or blocking Win32 calls inside the animation frame loop.
- **Follow Rust lints:** `unsafe_op_in_unsafe_fn` and `unused_must_use` are denied in [Cargo.toml](Cargo.toml). Keep `unsafe` blocks narrow and documented, and avoid `dbg!`, `todo!`, or `unimplemented!`.
- **Add tests:** Include unit or integration tests for new logic, config parsing, bindings, IPC, or recovery paths.

## Required Checks Before Opening a PR

Run these checks from the repository root and confirm they pass:

```powershell
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
```

Note that `cargo test --locked` runs live Win32 and compositor tests that briefly spawn real windows on the active desktop; interactive capture/foreground tests skipped in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) can fail locally if elevated or overlapping windows interfere with them.

If you changed anything under `crates/motionwm-settings/`, `src/config.rs`, or `desktop/ui/shortcuts.txt`, also check the GPUI Settings crate:

```powershell
cargo clippy --locked -p motionwm-settings --all-targets -- -D warnings
cargo test --locked -p motionwm-settings
```

If you changed anything under `desktop/`, `config.example.toml`, config defaults, or shortcuts, also build and test the desktop helpers:

```powershell
cargo build --release --locked --bin motionwm
.\desktop\test-settings.ps1
.\desktop\build-tray.ps1
.\desktop\build-settings.ps1
```

## Live Desktop Verification

For changes that touch tiling, motion, input hooks, or Win32 shell behavior:

1. Exit any running MotionWM tray instance (right-click the tray icon → **Exit**) before running the full installer (`.\desktop\install.ps1`). If you only want to update the engine (`.\desktop\install.ps1 -EngineOnly`), stopping tiling with **Alt + Shift + Q** is enough.
2. Build and install locally with `cargo build --release --locked --bin motionwm` followed by `.\desktop\install.ps1` (or run `.\target\release\motionwm.exe session --opt-in` directly).
3. Verify the feature on your desktop, confirm **Alt + Shift + Q** restores everything cleanly, and mention what you tested in your PR description (include Windows build, refresh rate, and scaling for motion changes).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/svg/motionwm-horizontal-dark.svg">
    <img src="assets/brand/svg/motionwm-horizontal-color.svg" alt="MotionWM" width="360">
  </picture>
</p>

<p align="center"><strong>A tiling window manager for Windows 11, written in Rust.</strong></p>

MotionWM gives each monitor four workspaces with independent layouts. Keep a grid on one workspace, a main pane with a stack on another, and switch between them without moving the windows on your other monitor.

With three apps side by side, press **Left Win + Up** to give the focused app the top half of the screen if there’s no monitor above. The other two apps share the bottom half. Drag a title bar to the center of another tile to swap them, or drop it near an edge to reorder them.

> [!IMPORTANT]
> MotionWM is experimental. A live session moves windows, hides inactive workspaces and handles global shortcuts. **Alt + Shift + Q** exits the session. Read the [recovery guide](docs/rollback.md) before your first run.

## Build and try a layout

Use Windows 11 x64, [Git](https://git-scm.com/download/win), [stable Rust](https://rustup.rs/) with the MSVC toolchain, and [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the **Desktop development with C++** workload and a Windows SDK.

Run these commands in PowerShell. The replay uses a four-window fixture and leaves your desktop alone.

```powershell
git clone https://github.com/braces157/MotionWM.git
cd MotionWM
cargo build --release --locked --bin motionwm
.\target\release\motionwm.exe config-check .\config.example.toml
.\target\release\motionwm.exe replay .\tests\fixtures\four-terminals.json
```

A successful replay reports seven steps and zero errors.

## Install the Windows tray app

Build the release above, then exit any running MotionWM session. Disable competing window managers and shortcut helpers at sign-in.

```powershell
.\desktop\install.ps1 -StartWithWindows
```

Open **MotionWM** from Start. You can close the terminal and your editor. Right-click the MotionWM icon in the system tray to pause tiling, edit or reload the configuration, or exit. Clear **Start with Windows** to disable automatic launch at sign-in. To install without enabling automatic launch, omit `-StartWithWindows`.

The installer copies the app to `%LOCALAPPDATA%\Programs\MotionWM`. It creates `%APPDATA%\MotionWM\config.toml` from the example on first install. Updates preserve this file.

Choose **Stop tiling** to restore your windows while keeping Left Win available for Wincast. Choose **Start tiling** or reopen MotionWM from Start to resume. Choose **Exit** to close the tray and release the shortcut.

You can build the Rust engine while the installed copy runs. To update only the engine, choose **Stop tiling**, run `.\desktop\install.ps1 -EngineOnly`, then choose **Start tiling**. For a full tray update, choose **Exit** and run the original install command.

## Start a live session in a terminal

Exit other tiling managers and any helpers that handle the same shortcuts. Copy the [example configuration](config.example.toml) once, then edit your local copy.

```powershell
Copy-Item .\config.example.toml .\config.toml
.\target\release\motionwm.exe session --opt-in --config .\config.toml
```

Leave the terminal open. To stop from a second PowerShell window in the project directory, run `.\target\release\motionwm.exe stop`. Starting a session leaves your Windows startup settings unchanged.

## Everyday shortcuts

Use the **left** Windows key for MotionWM. Right Win keeps its Windows behavior.

| Shortcut | Action |
| --- | --- |
| Win + 1–4 | Switch to a workspace on this monitor |
| Win + Shift + 1–4 | Move the focused window to that workspace and follow it |
| Win + H / J / K / L | Focus left / down / up / right |
| Win + arrow | Move the tile or cross to the adjacent monitor |
| Win + [ / ] | Cycle through the eight layouts |
| Alt + T | Toggle floating |
| Alt + Shift + E | Enter resize mode. Use arrows, then Escape to finish |
| Alt + P | Pause or resume tiling |
| Alt + Shift + O | Reload the configuration |
| Alt + Shift + Q | Stop tiling and restore windows |

**Alt + Tab** follows the selected app to its workspace. **Win + V** and **Win + Tab** stay available to Windows. A bare Left Win tap targets the optional Wincast launcher. Use Right Win to open Start.

See [tiling profiles and drag controls](docs/tiling-profiles.md) for the full layout list and workspace defaults.

## Motion and integrations

- **Animations.** Set durations and easing in `[motion]`. The example enables experimental DirectComposition previews on Windows 11 x64 builds 22000 and later when the shared-thumbnail interface is available. We tested build 26300. An app that redraws slowly can briefly show an unpainted edge during expansion. See [animation settings](docs/motion.md).
- **Status bars.** The example enables a subset of the GlazeWM WebSocket protocol for bars such as YASB, Caelestia and Zebar. The endpoint at `ws://127.0.0.1:6123` exposes window metadata and accepts control commands. Keep it on loopback. If you don’t use a bar, set `enabled = false` in `[bar_compat]` before starting the session.

## Development

Run these checks from the project root. They don’t require a live session.

```powershell
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
```

For motion issues, include the Windows build, display refresh rates, scaling percentages, active layout and exact steps. Remove private window titles and messages from recordings before sharing them.

## License

Choose either the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE).

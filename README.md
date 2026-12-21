<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/svg/motionwm-horizontal-dark.svg">
    <img src="assets/brand/svg/motionwm-horizontal-color.svg" alt="MotionWM" width="360">
  </picture>
</p>

<p align="center"><strong>A tiling window manager for Windows 11, written in Rust.</strong></p>

MotionWM starts each monitor with four independent workspaces and opens more on demand. Keep a grid on one workspace, a main pane with a stack on another, and switch between them without moving the windows on your other monitor.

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

Open **MotionWM** from Start. You can close the terminal and your editor. Right-click the MotionWM icon and choose **Settings** to change layouts, appearance, animation timing and input. The tray also offers pause, reload and exit. Clear **Start with Windows** to disable automatic launch at sign-in. To install without enabling automatic launch, omit `-StartWithWindows`.

The installer copies the app to `%LOCALAPPDATA%\Programs\MotionWM`. It creates `%APPDATA%\MotionWM\config.toml` from the example on first install. Updates preserve this file.

Choose **Stop tiling** to restore your windows while keeping Left Win available for Wincast. Choose **Start tiling** or reopen MotionWM from Start to resume. Choose **Exit** to close the tray and release the shortcut.

### Restarting and changing displays

On a clean stop, MotionWM saves the current workspace on each display, tile order, split sizes, floating positions and focus. The tray installation stores this in `%APPDATA%\MotionWM\config.session.json` beside the configuration. For a fresh layout, stop tiling, rename the session file, then start tiling again. The session contains window identifiers and layout data. It omits window titles and screenshots.

MotionWM restores matching windows that are still open. It checks the window handle, process ID, process start time and window class. It skips closed or minimized apps and does not launch programs. On a display disconnect, MotionWM moves windows to the primary display. If the display returns during the same session, MotionWM returns surviving windows that stayed on their fallback workspace. It uses the display's hardware ID when available.

You can build the Rust engine while the installed copy runs. To update only the engine, choose **Stop tiling**, run `.\desktop\install.ps1 -EngineOnly`, then choose **Start tiling**. For a full tray update, choose **Exit** and run the original install command.

## Start a live session in a terminal

Exit other tiling managers and any helpers that handle the same shortcuts. Copy the [example configuration](config.example.toml) once, then edit your local copy.

```powershell
Copy-Item .\config.example.toml .\config.toml
.\target\release\motionwm.exe session --opt-in --config .\config.toml
```

Leave the terminal open. To stop from a second PowerShell window in the project directory, run `.\target\release\motionwm.exe stop`. Starting a session leaves your Windows startup settings unchanged.

When shortcuts must work while an elevated app such as Task Manager has focus, install the tray and keyboard hook with an elevated logon task. This requires one UAC prompt and keeps the task limited to the current user session.

```powershell
.\desktop\install.ps1 -StartWithWindows -RunAsAdmin
```

## Everyday shortcuts

Use the **left** Windows key for MotionWM. Right Win keeps its Windows behavior.

| Shortcut | Action |
| --- | --- |
| Win + 1–9 / 0 | Switch to a workspace on this monitor |
| Win + Shift + 1–9 / 0 | Move the focused window to that workspace and follow it |
| Win + Alt + 1–9 / 0 | Send the focused window and stay here |
| Win + Backspace | Return to the last workspace on this monitor |
| Win + Alt + arrow | Group the focused window with its neighbor |
| Win + Alt + [ / ] | Show the previous or next window in the group |
| Win + Alt + U | Give the current group member its own tile |
| Win + Alt + Shift + arrow | Choose the next split direction and switch to Dwindle |
| Win + H / J / K / L | Focus left / down / up / right |
| Win + arrow | Move the tile or cross to the adjacent monitor |
| Win + Alt + S | Use scrolling columns on this workspace |
| Win + [ / ] | Cycle through the nine layouts |
| Alt + T | Toggle floating |
| Alt + Shift + E | Enter resize mode. Use arrows, then Escape to finish |
| Alt + P | Pause or resume tiling |
| Alt + Shift + O | Reload the configuration |
| Alt + Shift + Q | Stop tiling and restore windows |

**Alt + Tab** follows the selected app to its workspace. **Win + V** and **Win + Tab** stay available to Windows. A bare Left Win tap targets the optional Wincast launcher. Use Right Win to open Start.

The **0** key selects workspace 10. The default starts with four workspaces per monitor and opens more on demand. See [workspace controls](docs/workspace-controls.md) for custom shortcuts, modes, app rules, automatic layouts and live rule inspection.

See [tiling profiles and drag controls](docs/tiling-profiles.md) for the full layout list and workspace defaults.

## Motion and integrations

- **Animations.** Set durations and easing in `[motion]`. The example enables experimental DirectComposition previews on Windows 11 x64 builds 22000 and later when the shared-thumbnail interface is available. We tested build 26300. An app that redraws slowly can briefly show an unpainted edge during expansion. See [animation settings](docs/motion.md).
- **Status bars.** MotionWM listens on `ws://127.0.0.1:6123` by default. The built-in stack bar connects automatically. To use Caelestia, YASB, Zebar or another Windows bar, add its exact executable path to `trusted_clients` under `[bar_compat]` and restart MotionWM. Only grant access to apps you trust. They can read window titles, move windows, overwrite saved layouts and exit MotionWM. Set `enabled = false` to disable the listener.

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

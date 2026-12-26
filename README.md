<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/svg/motionwm-horizontal-dark.svg">
  <img src="assets/brand/svg/motionwm-horizontal-color.svg" alt="MotionWM" width="380">
</picture>

**A tiling window manager for Windows 11 with fluid motion.**

[![Release](https://img.shields.io/github/v/release/braces157/MotionWM?color=4cc2ff&label=release)](https://github.com/braces157/MotionWM/releases/latest)
[![Windows 11](https://img.shields.io/badge/Windows%2011-x64-0078d4)](#requirements)
[![Rust](https://img.shields.io/badge/built%20with-Rust-b7410e)](#build-from-source)
[![License](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-8a8cab)](#license)

[Download](https://github.com/braces157/MotionWM/releases/latest) · [Shortcuts](#shortcuts) · [Configuration](#configuration) · [Documentation](#documentation)

<img src="docs/media/demo.webp" alt="Three apps tile themselves, cycle through layouts, resize, move to another workspace and float, each with a smooth animation" width="100%">

<sub>MotionWM's engine at 60 fps with demo apps. The windows are see-through because <code>focused_opacity</code> is 92 and <code>unfocused_opacity</code> is 76.</sub>

</div>

## Why MotionWM

Open an app and it takes its place. Close it and the others fill the space. You move, resize and switch from the keyboard, and every window glides to where it goes.

- **Motion that keeps up.** Windows start moving within a few frames, even if an app needs half a second to redraw. A picture of the app covers the tile until then. Press the next shortcut whenever you like: windows turn around from where they are.
- **Workspaces per display.** Every monitor has its own workspaces, four to start with and up to ten. Switching one leaves the others alone.
- **Nine layouts.** Columns, rows, grid, four main-and-stack variants, dwindle and scrolling columns. Each workspace remembers its own.
- **Mouse works too.** Drag a title bar onto another tile to swap them, or near an edge to choose a new place.
- **Groups and floating windows.** Put several apps in one tile with tabs, or float one above the rest.
- **App rules.** Send an app to a workspace, float it, or leave it alone, by process, class or title.
- **Your windows come back.** After a restart, open apps return to their workspace, order and size. If a session ends badly, the next start brings hidden windows back.
- **Bring your own bar.** Works with bars that speak the GlazeWM protocol, such as YASB, Zebar and Caelestia. Restart the bar whenever you like, your windows stay in place.

## Install

1. Download **`MotionWM-x.y.z-x64-setup.exe`** from the [latest release](https://github.com/braces157/MotionWM/releases/latest) and run it. It installs for your account only and needs no administrator rights.
2. Exit other tiling window managers, such as GlazeWM or komorebi.
3. Start **MotionWM** from the Start menu. Your open windows tile right away.

> [!IMPORTANT]
> **Alt + Shift + Q** stops tiling and brings every window back. You can also right-click the MotionWM icon in the tray and choose **Stop tiling** or **Exit**.

The installer is not signed yet, so Windows SmartScreen may warn you. To check your download, compare its SHA-256 with `SHA256SUMS.txt` in the release:

```powershell
Get-FileHash .\MotionWM-*-setup.exe
```

Prefer no installer? Unpack the ZIP anywhere and run `MotionWMTray.exe`. To update, run the new installer. It closes MotionWM first and keeps your settings. To remove it, use **Settings → Apps** in Windows.

## Shortcuts

Use the **left** Windows key. The right one keeps its Windows behavior.

| Keys | What happens |
| --- | --- |
| <kbd>Win</kbd> + <kbd>1</kbd> … <kbd>9</kbd>, <kbd>0</kbd> | Switch to a workspace on this monitor |
| <kbd>Win</kbd> + <kbd>Shift</kbd> + <kbd>1</kbd> … <kbd>0</kbd> | Take the focused app there |
| <kbd>Win</kbd> + <kbd>Alt</kbd> + <kbd>1</kbd> … <kbd>0</kbd> | Send it there and stay |
| <kbd>Win</kbd> + <kbd>Backspace</kbd> | Go back to the last workspace |
| <kbd>Win</kbd> + <kbd>H</kbd> <kbd>J</kbd> <kbd>K</kbd> <kbd>L</kbd> | Focus left, down, up, right |
| <kbd>Win</kbd> + arrow | Move the app, or cross to the next monitor |
| <kbd>Win</kbd> + <kbd>[</kbd> <kbd>]</kbd> | Cycle through the layouts |
| <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>E</kbd> | Resize with the arrow keys, <kbd>Esc</kbd> to finish |
| <kbd>Alt</kbd> + <kbd>T</kbd> | Float or tile the app |
| <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>F</kbd> | Fill the display and back |
| <kbd>Win</kbd> + <kbd>Alt</kbd> + arrow | Group the app with its neighbor |
| <kbd>Win</kbd> + <kbd>Alt</kbd> + <kbd>S</kbd> | Scrolling columns on this workspace |
| <kbd>Alt</kbd> + <kbd>P</kbd> | Pause or resume tiling |
| <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>Q</kbd> | Stop tiling and restore all windows |

<kbd>Alt</kbd> + <kbd>Tab</kbd> follows the app you pick to its workspace. <kbd>Win</kbd> + <kbd>V</kbd>, <kbd>Win</kbd> + <kbd>Tab</kbd> and other Windows shortcuts stay as they are. You can change or remove every shortcut in the [configuration](docs/workspace-controls.md#customize-the-configuration).

## Configuration

Right-click the tray icon and choose **Settings**. Changes apply while you work.

<p align="center"><img src="docs/media/settings.png" alt="The Settings window with the layout page" width="640"></p>

Everything lives in one file, `%APPDATA%\MotionWM\config.toml`. **Alt + Shift + O** reloads it. For a look like the demo:

```toml
[gaps]
inner_logical_px = 12
outer_logical_px = 8

[appearance]
focused_border_hex = "#ceb8f8"
focused_opacity = 92
unfocused_opacity = 76

[[rules]]
name = "chat-on-3"
process_equals = "Discord"
action = "route"
workspace = 3
```

The [example configuration](config.example.toml) explains every option.

## Requirements

- Windows 11, x64, build 22000 or newer. Tested on build 26300.
- A graphics driver with Direct3D 11.

MotionWM is young. A few things to know:

- The animations use a Windows preview interface that Microsoft does not document. If a Windows update removes it, windows still tile, without this motion.
- Shortcuts do not reach MotionWM while a program that runs as administrator has the focus. [Run MotionWM elevated](docs/install.md#shortcuts-in-elevated-apps) if you need that.
- See-through windows cost more graphics power. On a large HDR display with integrated graphics, their motion is less smooth.
- Dialogs, small helper windows and videos in the corner disappear for a moment while tiles move.

## Documentation

| Guide | About |
| --- | --- |
| [Layouts and dragging](docs/tiling-profiles.md) | All nine layouts, starting layouts, moving tiles with the mouse |
| [Workspace controls](docs/workspace-controls.md) | Groups, scrolling, rules, custom shortcuts and modes |
| [Motion](docs/motion.md) | Durations, easing, and how the animations work |
| [Installing and starting](docs/install.md) | Source install, start at sign-in, status bars, what a restart restores |
| [Recovery](docs/rollback.md) | Stop MotionWM and get hidden windows back |
| [Changelog](CHANGELOG.md) | What is new in each version |

## Build from source

You need [Git](https://git-scm.com/download/win), [stable Rust](https://rustup.rs/) with the MSVC toolchain, and [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with **Desktop development with C++** and a Windows SDK.

```powershell
git clone https://github.com/braces157/MotionWM.git
cd MotionWM
cargo build --release --locked --bin motionwm
.\desktop\install.ps1 -StartWithWindows
```

These checks need no live session:

```powershell
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
```

`.\desktop\package.ps1` builds the installer, the ZIP and their checksums with [Inno Setup 6](https://jrsoftware.org/isinfo.php).

When you report a motion problem, include the Windows build, refresh rates, scaling, the layout and the exact steps. Remove private window titles and messages from recordings first.

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), whichever you prefer.

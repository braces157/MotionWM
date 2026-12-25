# Installing and starting

The [installer](https://github.com/braces157/MotionWM/releases/latest) is the easiest way. This page covers everything else.

## What the installer does

It copies MotionWM to `%LOCALAPPDATA%\Programs\MotionWM`, adds a Start menu entry, and starts it at sign-in if you leave that box checked. The first start creates `%APPDATA%\MotionWM\config.toml` from the example. Updates keep this file, and so does removing MotionWM.

MotionWM also keeps the colors of your apps in `%LOCALAPPDATA%\MotionWM`, and the [motion log](motion.md#see-what-happens) if you turn it on. You can delete that folder at any time.

An update or removal first asks the running copy to restore your windows and exit. If MotionWM runs as administrator or was built before 0.1.0, that is not possible. Choose **Exit** in the tray yourself, then run the installer again.

## Install from source

Build the release, exit any running session, then run:

```powershell
.\desktop\install.ps1 -StartWithWindows
```

Leave out `-StartWithWindows` to start MotionWM yourself. You can build while the installed copy runs. To replace only the engine, choose **Stop tiling** in the tray, run `.\desktop\install.ps1 -EngineOnly`, then choose **Start tiling**.

## Shortcuts in elevated apps

Windows hides key presses from normal programs while an elevated app, such as Task Manager, has the focus. A source install can start MotionWM as administrator through a scheduled task for your account. It asks for permission once.

```powershell
.\desktop\install.ps1 -StartWithWindows -RunAsAdmin
```

The installer and the uninstaller leave this task alone, because only an administrator can remove it. If you want to get rid of it, [delete it yourself](rollback.md#disable-automatic-startup).

## The tray icon

- **Stop tiling** restores your windows and keeps the icon. **Start tiling** resumes.
- **Settings** changes layouts, appearance, motion and input.
- **Start with Windows** turns the automatic start on and off.
- **Exit** closes everything.

A lone tap on Left Win opens Start. If you use the Wincast launcher, it opens that instead.

## What a restart restores

On a clean stop, MotionWM saves the workspace of each display, tile order, split sizes, floating positions and focus in `%APPDATA%\MotionWM\config.session.json`. The file holds window identifiers and layout data, no titles or screenshots. For a fresh layout, stop tiling, rename the file and start again.

Only windows that are still open return to their place. MotionWM checks the window handle, process, start time and window class, and it starts no programs.

When you disconnect a display, its windows move to the primary display. If it returns during the same session, the windows that stayed on their fallback workspace go back.

## Status bars

MotionWM speaks the GlazeWM v3 protocol on `ws://127.0.0.1:6123`. Add the exact path of your bar's program to `trusted_clients` and restart MotionWM:

```toml
[bar_compat]
trusted_clients = ['C:\Program Files\MyBar\MyBar.exe']
```

Only add programs you trust. They can read window titles, move windows, overwrite saved layouts and exit MotionWM. Set `enabled = false` to turn the listener off.

You can restart the bar at any time. The windows wait for it and [stay in place](motion.md#when-a-bar-explorer-or-the-graphics-driver-starts-again). If it does not come back, they use its room after about 4 seconds.

## Without the tray

Run a session in a terminal with your own configuration. Your Windows startup settings stay as they are.

```powershell
Copy-Item .\config.example.toml .\config.toml
.\target\release\motionwm.exe session --opt-in --config .\config.toml
```

Stop it with **Alt + Shift + Q**, or with `motionwm.exe stop` in another terminal.

To try the layout engine without touching your desktop, replay a recorded one:

```powershell
.\target\release\motionwm.exe replay .\tests\fixtures\four-terminals.json
```

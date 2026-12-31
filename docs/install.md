# Installing and starting

The [installer](https://github.com/braces157/MotionWM/releases/latest) is the easiest way. This page covers everything else.

## What the installer does

It copies MotionWM to `%LOCALAPPDATA%\Programs\MotionWM`, adds a Start menu entry, and starts it at sign-in if you leave that box checked. The first start creates `%APPDATA%\MotionWM\config.toml` from the example. Updates keep this file, and so does removing MotionWM.

MotionWM also keeps the colors of your apps in `%LOCALAPPDATA%\MotionWM`, and the [motion log](motion.md#see-what-happens) if you turn it on. You can delete that folder at any time.

An update or removal first asks the running copy to restore your windows and exit. If MotionWM runs as administrator or was built before 0.1.0, that is not possible. Choose **Exit** in the tray yourself, then run the installer again.

To go back to an older version, run its installer. An older version does not start if the configuration has something that it does not know. Before you go back to 0.2.6 or earlier, remove `auto_install` from `[updates]` and `hide_inactive_workspace_windows` from `[appearance]`. Before you go back to 0.2.5 or earlier, also remove `[app]`. Before you go back to 0.2.2 or earlier, remove `[updates]`. Before you go back to 0.1.2, also remove `[hyprland.bindings]` and `[niri.bindings]`, and shortcuts for commands that came with 0.2.0.

## Updates

MotionWM checks GitHub Releases shortly after the tray starts and periodically while running (every 4 hours). You can also check at any time with **Check for updates** in the tray menu.

On an installed copy, when a newer release with an installer and `SHA256SUMS.txt` is found, MotionWM automatically downloads the installer, verifies its SHA-256 checksum, and runs the silent installer to close MotionWM, replace the files, and start the tray again. This works both normally and when running as administrator for your user account (preserving administrator privileges without a UAC prompt). If **MotionWM Settings** is open, automatic installation waits until you close it.

For a portable ZIP copy (or an elevated copy installed under a different Windows user profile), clicking the notification or choosing **Download update** opens the release page on GitHub so you can download the new ZIP. Choose **Exit** in the tray menu and close Settings if it is open, then unpack the new ZIP over your existing copy and start `MotionWMTray.exe` again. Your configuration in `%APPDATA%\MotionWM` stays as it is.

To keep update notifications without installing automatically, clear **Install updates automatically** under **Settings → About** (or set `auto_install = false`). To turn automatic checks off completely, clear **Check for updates automatically** (or set `check_on_startup = false`) in `%APPDATA%\MotionWM\config.toml`:

```toml
[updates]
check_on_startup = false
auto_install = false
```

You can still update by hand at any time by running the installer from the release page.

## Install from source

Build the release, exit any running session, then run:

```powershell
.\desktop\install.ps1 -StartWithWindows
```

Leave out `-StartWithWindows` to start MotionWM yourself. You can build while the installed copy runs. To replace only the engine, choose **Stop tiling** in the tray, run `.\desktop\install.ps1 -EngineOnly`, then choose **Start tiling**.

## Shortcuts in elevated apps

Windows hides key presses from normal programs while an elevated app, such as Task Manager, has the focus. Normal programs cannot move its windows either, so **Win** and the mouse do nothing there. MotionWM leaves these windows out of the layout, even if a rule names them. A source install can start MotionWM as administrator through a scheduled task for your account. It asks for permission once.

```powershell
.\desktop\install.ps1 -StartWithWindows -RunAsAdmin
```

The installer and the uninstaller leave this task alone, because only an administrator can remove it. If you want to get rid of it, [delete it yourself](rollback.md#disable-automatic-startup).

You can also turn on **Always open as administrator** from the tray menu or under **Settings → About**, or set this in `%APPDATA%\MotionWM\config.toml`:

```toml
[app]
always_run_as_admin = true
```

When enabled, MotionWM relaunches itself with administrator privileges (and uses the elevated startup task when **Start with Windows** is turned on). Reload the app after changing the setting.

## The tray icon

- **Stop tiling** restores your windows and keeps the icon. **Start tiling** resumes.
- **Reload app** restarts the MotionWM tray and tiling session cleanly.
- **Always open as administrator** toggles launching MotionWM elevated so it can manage and capture shortcuts in elevated windows.
- **Settings** changes layouts, appearance, motion, input and shortcuts.
- **Start with Windows** turns the automatic start on and off.
- **Exit** closes everything.

A lone tap on Left Win opens Start. If you use the Wincast launcher, it opens that instead.

## What a restart restores

On a clean stop, MotionWM saves the workspace of each display, tile order, split sizes, floating positions and focus in `%APPDATA%\MotionWM\config.session.json`. The file holds window identifiers and layout data, no titles or screenshots. For a fresh layout, stop tiling, rename the file and start again.

Only windows that are still open return to their place. MotionWM checks the window handle, process, start time and window class, and it starts no programs.

When you disconnect a display, its windows move to the primary display. If it returns during the same session, the windows that stayed on their fallback workspace go back.

## Status bars

MotionWM speaks the GlazeWM v3 protocol on `ws://127.0.0.1:6123`. Add the full path of your bar's executable to `trusted_clients` and restart MotionWM:

```toml
[bar_compat]
trusted_clients = ['C:\Program Files\glzr.io\Zebar\zebar.exe']
```

WebView2-hosted bars such as Zebar are verified through their Microsoft Edge WebView2 process tree, so you only need the bar's own executable path. Only add programs you trust. They can read window titles, move windows, overwrite saved layouts and exit MotionWM. Set `enabled = false` to turn the listener off.

Bars that register a Windows AppBar (such as Caelestia, or Zebar with `dockToEdge.enabled = true`) shrink the desktop work area automatically. Connected non-AppBar bars (such as Zebar's default `with-glazewm` preset) are also measured and reserved dynamically per display while they run — and their space is reclaimed automatically when closed or when switching to a different bar.

For standalone bars that do not connect over `bar_compat`, you can still set static edge margins in `[gaps]`:

```toml
[gaps]
reserved_top_logical_px = 40
```

Reserved margins scale with each display's DPI and stay reserved even when `smart_gaps = true`.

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

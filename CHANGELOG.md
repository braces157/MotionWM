# Changelog

## 0.2.8

> **Prep release for 0.3.0.** This release ships the full set of MangoWM/Niri/Hyprland workflow features, Windows 10 support, and visual upgrades ahead of the upcoming `0.3.0` milestone so everything can be tested and stabilized before `0.3.0`.

New:

- **Bitmask Tag Mode (`style = "tags"`):** dwm/MangoWM-style tag workflow with multi-tag views (**Win + Ctrl + 1–9**, **Win + 0** view all, **Win + Backspace** previous view), multi-tag window assignment (**Win + Ctrl + Shift + 1–9**, **Win + Shift + 0** sticky), per-tag layouts via `[[tag_rules]]`, `route_tags` window rules, Overview **Ctrl + Drop** tag toggling, and GlazeWM v3 multi-tag bar projection.
- **Pinned windows, Deck layout, Scratchpads & Special workspace:** pin floating windows across workspaces/tags, use the master + stacked-deck layout (`deck`), stash/cycle unnamed and named scratchpads, and toggle a dedicated special overlay workspace.
- **EasyMotion jump labels & live App Switcher:** jump directly to any visible window with **Alt + J** (and optional labels inside Overview), and switch windows with live DWM thumbnails via **Alt + W** (with optional **Alt + Tab** replacement in `[switcher]`).
- **Per-event animation styles, soft drop shadows & DWM frosted-glass backdrops:** configure `open_style`, `close_style`, `move_style`, `workspace_style`, and `scratchpad_style`, render soft drop shadows beneath managed windows, and opt into `mica`, `mica_alt`, `acrylic`, or `legacy_blur` backdrops globally or per-app via `[[rules]]`.
- **Mouse/wheel bindings, modular config imports & CLI validation:** bind mouse/wheel actions in `[bindings]`, split configuration across files via `imports = [...]`, validate configs with `motionwm check-config`, and use expanded Niri/Hyprland commands (`close-all`, `focus --recent`, `center-floating`, `move-to-slot`, and directional column/workspace helpers).
- **Windows 10 support:** added compatibility for Windows 10 (build 19045) alongside Windows 11.

Fixed:

- **Workspace Overview (`Win + O`):** activating or navigating to a window from Overview now recenters the pointer when `layout.mouse_follows_focus = true`, and closing windows inside Overview keeps Overview open (while still yielding for Save prompts or external apps).
- **Backdrop compatibility (`legacy_blur`):** stopped applying `ACCENT_ENABLE_BLURBEHIND` directly onto managed application HWNDs so WinForms/GDI apps (including **MotionWM Settings**) remain opaque and readable while translucent windows continue to render clean behind-window blur.
- **Keyboard hook reliability:** accepted `WINCAST_REPLAY_TAG` replays and added automatic `WH_KEYBOARD_LL` hook recovery.

## 0.2.7

New:

- Added **Hide inactive workspace windows from taskbar and Alt+Tab** (`[appearance] hide_inactive_workspace_windows = true`, opt-in, off by default) in **Settings → Appearance** to remove windows on inactive workspaces — including minimized windows, stacked tabs, and off-screen scrolling columns — from the Windows taskbar and Alt+Tab while preserving live `Win + O` Overview and workspace-transition thumbnails.
- Added a **Settings → About** page showing the installed version, license, repository link, and centralized startup/admin/update toggles (**Start with Windows**, **Always open as administrator**, **Check for updates**, and **Install updates automatically**).
- Automatic background update installation (`[updates] auto_install = true`, default `true`) with periodic checks every 4 hours, SHA-256 verification, and elevated update support when MotionWM is running as administrator (launching the silent installer with `/SILENT /NORESTART /RESTARTTRAY=1` and restarting cleanly without requiring an extra manual tray click).

Fixed:

- Improved update handoff reliability when running as administrator: the updater launches the silent installer, which signals the running tray with `--exit` and waits for binaries to be released before replacing files and restarting.

## 0.2.6

New:

- Added **Reload app** in the tray menu, CLI (`motionwm reload-app`), and bindings/IPC (`wm-reload-app`) to cleanly restart the MotionWM tray and tiling session.
- Added **Always open as administrator** in the tray menu, **Settings → Input**, and config (`[app] always_run_as_admin = true`) to relaunch MotionWM elevated (and reconcile the elevated startup task when **Start with Windows** is enabled) so it can manage and capture shortcuts in elevated windows such as Task Manager.
- Added tabbed columns and stacking in Niri / scrolling layouts: press **Win + Alt + T** (`column --tabbed`) to toggle a multi-window column between vertical tiles and a tabbed stack, **Win + Alt + Up / Down** (**Win + Alt + Left / Right** on portrait displays) to group adjacent tiles within a column into tabs, **Win + Alt + [ / ]** to switch tabs, **Win + Alt + Left / Right** (**Win + Alt + Up / Down** on portrait displays) to pull or expel tabs, and **Win + Alt + U** to detach the active tab.

Changed:

- Switched the project license to **GPL-3.0-only**.

Fixed:

- Restricted monocle mode to Hyprland style so layout cycling skips `monocle` in Niri style and `toggle-monocle` only exits if a workspace is already in monocle.
- Preserved dialog center alignment across even and odd window and tile sizes when restoring a dialog to its own size.

## 0.2.5

New:

- Added **Monocle** layout mode (`layout monocle`, `default_mode = "monocle"`) and per-workspace toggle via **Win + Alt + M** (`toggle-monocle`), keeping bars and outer gaps visible (`smart_gaps = true` removes outer gaps), cycling with **Win + H/J/K/L** or **Win + Alt + [ / ]**, and restoring previous layout proportions, Dwindle splits, stacks, and auto-layout provenance losslessly when toggled off.
- Configurable percentage and DPI-scaled pixel resize/move steps and size presets (`input.tiled_resize_step`, `input.floating_resize_step`, `input.floating_move_step`, `input.tiled_resize_presets`, `input.floating_resize_presets`), plus live default placeholders in **MotionWM Settings**.
- Individual border state toggles (`appearance.focused_border_enabled`, `appearance.unfocused_border_enabled`, or `"none"` color values) so focused and unfocused borders can be enabled or disabled independently.

Fixed:

- Switching focus between floating windows now works cleanly via directional focus and `focus --next-floating` / `focus --prev-floating`, including overlapping and co-centered floats, while raising the target window above sibling floats.
- Hardened `WH_KEYBOARD_LL` modifier and bare-Win tracking across UIPI/elevated-window focus boundaries so swallowed keys and modifiers stay reconciled cleanly.

## 0.2.4

New:

- Floating windows can now be moved in steps via keyboard (`input.floating_move_step_percent`, default `5%`; `100%` snaps to the edge) and resized around their center with **Alt + =/-**, **Alt + Shift + =/-**, or **Alt + Shift + E** resize mode.

Fixed:

- WinUI 3 / Windows App SDK apps (such as Apple Music) no longer crash (`0xc000027b`) on launch while MotionWM is running; tiling is deferred until `EVENT_OBJECT_SHOW`.
- Eliminated Alt+Tab workspace-switch flashes and click/Alt+Tab border flicker by holding a brief cover overlay after Alt+Tab/Task View closes and aligning flush native border overlays at the bottom of `WS_EX_TOPMOST` for uncovered tiled windows (demoting them when covered by non-topmost windows or intersecting popups).
- Preserved scrolling-strip background windows during transitions, kept floating window geometry (`rect`, `centered`, `topmost`) across fullscreen, minimize, and restore cycles, and fixed toggling floating on fullscreen windows without re-triggering native fullscreen while shrinking.

## 0.2.3

New:

- Automatic update checks on startup (`[updates] check_on_startup = true`) and SHA-256 verified silent installer updates directly from the **MotionWM** tray menu.
- Zebar support and expanded GlazeWM v3 WebSocket IPC compatibility: WebView2 host-process verification for `bar_compat.trusted_clients`, dynamic per-monitor margin reservation for connected non-AppBar bars (automatically reclaimed on exit), manual `[gaps] reserved_*_logical_px` margins, and **Settings → Appearance** controls for trusted status bars.
- Native rounded window borders (`appearance.borders_enabled`, `appearance.border_width`, `appearance.border_radius`), automatic Windows light/dark theme border colors (`light_*`), distinct stacked window border colors (`stacked_*`), and stacked tab bar customization (`stack_bar_height`, `stack_bar_rounded`, background/active/hover/text colors).
- Hover tooltips across **MotionWM Settings** pages, controls, tabs, and footer actions.

Fixed:

- **MotionWM Settings** is now managed by MotionWM (while `--bars` overlays remain excluded), opens centered inside the active cursor display's working area, enables **Save & apply** immediately while typing numbers, preserves scroll position on in-page toggles, and avoids WinForms flicker on tab switch, scroll, resize, and save.
- Custom native border overlays are outset outside window frames so clicking inside an app never covers or flickers the border, without cross-thread input-queue coupling.
- In Niri scrolling columns, columns whose shares sum to `<= 100%` (including two 50% columns on displays narrowed by a wide shell sidebar) borrow slack from sibling columns when one app has a slightly larger minimum width so both fit side-by-side without scrolling.

## 0.2.2

New:

- Built-in Windows taskbar hiding across all displays via `appearance.hide_taskbar` and **Alt + Shift + B** (`toggle-taskbar`), restoring the taskbar automatically on pause or exit.
- **Alt + Shift + T** (`focus --toggle-floating`) switches focus between the tiled and floating layers, remembering the most recently focused window on each layer.
- Keyboard resize shortcuts are shown in **Settings → Shortcuts**: **Alt + =** / **Alt + -** for width, **Alt + Shift + =/+** / **Alt + Shift + -** for height, and **Win + Shift + =/+** / **Win + Shift + -** for height in the style of Niri. Step commands (`resize --width step`, `resize --height -step`) follow `input.resize_step_percent`.

Fixed:

- With `layout.mouse_follows_focus` enabled, **Win + Alt + C** (`column --center`) moves the pointer to the focused window when centering moves its column.
- Maximized windows are un-maximized before tiling placement so they no longer get stuck or misaligned.
- Scrolling-strip columns that overhang into a wide shell sidebar or bar (or an adjacent display's bar edge) are clipped cleanly at the work area instead of bleeding behind or over the shell.
- Cut-off scrolling-strip columns stay visible on the stand-by overlay when a new window opens.

## 0.2.1

Fixed:

- MotionWM starts while an app that runs as administrator is open, such as Task Manager. It leaves the windows of such apps alone, whatever the rules say, unless it runs as administrator too. Before, one of them could keep it from starting.

## 0.2.0

MotionWM has a second style now: a strip of columns that scrolls, like in Niri. Choose it under **Settings → Layout**. Nothing changes if you do not. And in both styles, **Win + O** shows all workspaces at once.

New:

- With `style = "niri"`, every window opens in its own column, and no other window changes its size. The display scrolls to the column that you work in. Columns can have different widths, and several windows above each other. [Scrolling columns](docs/scrolling.md) explains the shortcuts.
- **Win** and the mouse wheel go along the columns. With **Shift**, they go to the next workspace.
- Workspaces of that style lie below each other, and there is always one more that is empty.
- In that style, **Win + arrow** goes from window to window, and **Win + Shift + arrow** moves the app. The style of Hyprland keeps its shortcuts.
- **Win + Alt + W** gives a column the next of five widths, from a third of the display to all of it.
- A column that does not fit shows the part that does. Next to another display, that is a live picture that ends at the edge. A click brings the column in.
- On a portrait display, the columns go down. `scrolling_direction` changes that.
- **Win + O** shows [all workspaces](docs/workspace-controls.md#see-all-workspaces) of every display, smaller and with live windows. Go to one with the arrows, the mouse wheel or a click, and drag windows from one workspace to another.
- **Settings → Shortcuts** shows what the keys do. Click a shortcut and press other keys to change it. Each style has shortcuts of its own, in the file under `[hyprland.bindings]` and `[niri.bindings]`.
- **Win + Page Up** and **Win + Page Down** go to the previous and the next workspace in both styles. With **Shift**, the app comes along.
- New commands for shortcuts and bars: `column --width`, `column --fill`, `column --center`, `move --next-workspace`, `move --prev-workspace` and `toggle-overview`. Shortcuts can use Page Up, Page Down and the mouse wheel.

Changed:

- The **scrolling** layout works like that in both styles. Before, all of its columns had the same width, and only whole columns moved.

Fixed:

- An app that you drag to a display with another scale stays there. Before, some apps went back, because they do not get as small as Windows asks for.

## 0.1.2

Animations need less of the graphics card and of memory now, and more of the desktop moves instead of jumping. New: move and resize windows with **Win** and the mouse, like in Hyprland.

New:

- Hold **Left Win** and drag from anywhere inside a window: the left mouse button moves it, the right one resizes it. The app does not notice the click, and Start stays closed. `drag_with_win = false` turns it off.
- Drag the edge between two tiles with the mouse, and the neighbors follow while you drag.
- The color of the border fades when the focus moves to another window. `border_ms` sets how long that takes.
- Floating windows stay above the tiles, also when you click on a tile. Set `topmost = false` in a rule if you do not want that.
- Dialogs stay visible while the tiles below them move, and so do widgets on the desktop. Before, they were gone until the motion had ended.
- Windows glide to their places when MotionWM starts, after a pause, after a reload with other gaps, and when a bar takes or gives back room.
- MotionWM follows the **Animation effects** switch in the settings of Windows. `follow_windows = false` animates anyway.
- Nothing is drawn above a game or a video that fills the display.

Lighter:

- On a large HDR display, motion takes about a quarter to a half less time on the graphics card. That depends on the motion, and on how fast the memory runs at that moment. On an ordinary display, it takes up to a quarter less.
- Pictures of windows take half of the memory on HDR displays, and MotionWM keeps no more than it needs. After hours of work it uses as much as at the start.
- The tray icon needs 3 MB instead of 29 MB.

Smoother:

- Motions start twice as fast. MotionWM builds the tiles when **Left Win** or **Left Alt** goes down, so the first moving frame appears after 28 ms on average instead of 55 ms at 60 Hz.
- Every motion starts with the same first step, also while another program keeps the graphics card busy. Before, it could start with a jump of up to two thirds of the way.
- An app that is not done yet no longer shows empty or grey parts. This was visible most of all in Chrome and Electron apps at 125 %.
- Status bars, scroll bars and window buttons stay on the moving edge after every resize.
- A tile no longer goes back to an older picture while you resize it.
- Several quick commands in a row no longer flash, and an interrupted motion keeps its speed.
- Tiles stay in one piece when one motion follows right after another. Before, their edge could stay behind for a moment as a line across the app, most of all on a busy PC. A second close button and a thin line no longer flash up in a window that gets smaller.
- All windows of a motion start together, also right after a pause or the start.
- Covered windows start in their own colors.
- Transparent terminals and other see-through apps stay as transparent in motion as they are at rest. Before, they turned dark for a moment.

Fixed:

- After an app had closed, MotionWM could lose its live pictures, or hang when you stopped it.
- MotionWM could crash in the capture code of Windows, rarely and after an app had closed.
- After a crash, windows get back their title bars and opacity as well, not only hidden windows. The tray, `motionwm recover` and the next start all do that. Apps that are busy get more time to answer when MotionWM stops.

## 0.1.1

Update if you use a status bar or more than one display, or if you leave MotionWM running for days: 0.1.0 never gives some of its memory back.

- MotionWM no longer grows in memory. Every change of a display left about 45 MB and 17 threads behind, which includes each time a bar started again. After a day of work on a bar, that added up to 10 GB.
- Windows stay in place while a bar or Explorer starts again.
- Windows of hidden workspaces stay hidden after Explorer has started again.
- Animations return after the graphics driver has started again, for example because of an update.
- Apps open in one step, in their own color from the first picture, and the page fades in.
- Content moves like in the app itself: centered pages stay in the middle, chats and players stay at the lower edge.
- MotionWM notices sooner that an app is done. In the demo, the last visible change comes after 167 ms instead of 317 ms, and after 183 ms instead of 900 ms in the slowest case.
- Resizing with a held key flows from step to step, and all apps get their next size together.
- See-through windows no longer show the text of the window below while they pass over it.
- Fewer flashes: at the first step of a resize, when a tile is pressed again, and when windows are left behind.
- Settings shows the right durations for options that are not in your configuration file.
- The ZIP unpacks with every program, and `sha256sum -c` accepts `SHA256SUMS.txt`.

## 0.1.0

The first release with an installer.

- Tiling with nine layouts, per-display workspaces, groups, floating windows, app rules and custom shortcuts.
- Animations that start within a few frames and continue from where windows are when you interrupt them. Each display finishes its own motion.
- Settings window, tray icon, and a configuration file that reloads while you work.
- Windows return to their place after a restart, and hidden windows after a crash.

Fixed on the way to this release:

- See-through windows stay see-through while they move, and the opacity settings now work for browsers and Electron apps.
- Motion needs less graphics power, because Windows no longer draws the windows that the animation covers.
- A lone tap on Left Win opens Start when no launcher runs.
- The switches in Settings no longer have black corners.

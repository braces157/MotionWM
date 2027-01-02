# Tiling profiles and window shortcuts

Use the **left Windows key** for MotionWM shortcuts. Each workspace on each monitor keeps its own profile during the session. These are the shortcuts of the style of Hyprland. With the [style of Niri](scrolling.md#shortcuts), **Win + arrow** goes from window to window, and **Win + Shift + arrow** moves the app.

| Shortcut | Effect |
| --- | --- |
| Left Win alone | Open Start, or toggle Wincast while it runs. |
| Win + V | Open Windows Clipboard History. |
| Win + Tab | Open Windows Task View. |
| Win + Ctrl + Left or Right | Switch Windows virtual desktops. |
| Win + ] | Select the next profile on this workspace. |
| Win + [ | Select the previous profile. |
| Win + Alt + M | Toggle monocle mode on this workspace, and back (Hyprland style only). |
| Win + arrow | Swap with the next tile, cross to the adjacent display, or create a main pane at a free edge. |
| Win + Shift + arrow | Swap with a neighboring tile, or transfer to a monitor across that edge. |
| Win + H, J, K, L | Focus left, down, up, or right. |
| Win + Page Up or Page Down | Go to the previous or the next workspace. With Shift, the app comes along. |
| Alt + X | Switch columns and rows, or rotate a stack. Grid, Dwindle, Scrolling, and Monocle switch to rows. |
| Alt + Tab | Use the Windows switcher. MotionWM follows the selected managed app to its workspace. |

Left Win passes through to Windows. MotionWM handles its assigned shortcuts and suppresses the Start menu for a managed shortcut, and for a lone tap while Wincast runs. Unassigned Win combinations stay available to Windows, including in resize mode. Right Win retains its native behavior.

## Move a tile with the keyboard

**Win + arrow** swaps the focused app with its neighbor first. At a display boundary, the app enters the nearest side of the next display. For example, **Win + Right** from the left display puts the app in the leftmost column of the right display. Focus follows the app. **Win + Shift + arrow** uses the same rule and stops at the outer edge of the desktop.

With three apps side by side and no display above, **Win + Up** gives the focused app the top half. The other two share the bottom half. A floating window moves by `floating_move_step_percent` (5% of the usable area by default; set `100` to snap straight to the edge) and can be resized around its center with **Alt + =/-**, **Alt + Shift + =/-**, or **Alt + Shift + E** resize mode.

## Rearrange tiles with the mouse

Hold **Left Win** and drag the app with the left mouse button, from anywhere inside its window. Or drag its title bar. Release the button where you want the app.

- To move the third row to the top, drop it in the top quarter of the first row. The order changes from **1, 2, 3** to **3, 1, 2**. The bottom quarter inserts after a row. For columns, use the left or right quarter.
- To swap two apps, drop one in the center of the other. Swapping the third and first gives **3, 2, 1**.
- To give one column a full-width pane, drop it near the top or bottom of the work area. For rows, use the left or right edge. Aim just inside the work area to avoid Windows Snap.
- To move an app to another display, release it over the desired position on that display. The other apps stay on their displays.

A lone tile returns to its assigned size and position when you drop it on the same display. Press **Alt + T** to float an app and move it freely.

## Resize tiles with the mouse

Hold **Left Win** and drag with the right mouse button, from anywhere inside a tile. The edges next to the pointer follow it. Or drag the edge between two tiles, or the corner of a tile. The neighbors follow while you drag. If animations are turned off, they follow when you let go.

- Only the edge that you drag moves. In **Dwindle**, the tiles behind the neighbor share what it gets or loses.
- An edge stops where an app or its tile would get too small.
- The edge of the display and the lines between the rows of a **Grid** cannot move. The window goes back to its tile when you let go.

## Closing a window

An app can close its window, hide in the notification area, or decline a close request. MotionWM frees the tile after the window closes or stays hidden for 50 ms. A brief hide during a redraw keeps the tile. Reopening a tray window makes it eligible for tiling again. Minimized windows keep their workspace assignment.

## Profile order

| Configuration value | Arrangement |
| --- | --- |
| `equal_columns` | Side by side. This is the default. |
| `rows` | One full-width tile per row. |
| `grid` | A grid whose last row fills the available width. |
| `vertical_stack` | Main tile on the left, remaining tiles stacked on the right. |
| `horizontal_stack` | Main tile on top, remaining tiles side by side below. |
| `right_main_vertical_stack` | Main tile on the right. |
| `bottom_main_horizontal_stack` | Main tile at the bottom. |
| `dwindle` | Nested splits around the focused tile. |
| `scrolling` | A strip of [columns that keep their width](scrolling.md). The display scrolls along it. |
| `deck` | Master pane(s) on the left with a peeking/tabbed card stack on the right. |
| `center_tile` | Main pane(s) centered between left and right vertical stacks (falls back to main left and stack right with two tiles). |
| `spiral` | Recursive clockwise spiral splits (`left`, `top`, `right`, `bottom`). |
| `vertical_deck` | Master pane(s) on top with a peeking/tabbed card stack below. |
| `vertical_grid` | Column-major grid filling vertically before adding columns. |
| `tgmix` | Hybrid layout: master-and-stack for up to three tiles, switching automatically to `grid` for four or more. |
| `monocle` | Every tiled window fills the work area; only the active one is shown (Hyprland style; skipped by layout cycling in Niri style, where `toggle-monocle` only exits if already active). |

## Starting profiles

Set `default_mode` in the [configuration](../config.example.toml) to choose one starting profile. With `style = "niri"`, that is always `scrolling`. `[layout]` also supports `default_nmaster` (`1`–`8`, default `1`), `default_mfact` (`10`–`90`, default `50`), `new_is_master` (`false`), and opt-in terminal swallowing via `swallow_enabled` (`false`). Adjust the active workspace's master count at runtime with `inc-nmaster`, `dec-nmaster`, or `master --count +1|-1|N`. To assign different profiles to the initial workspaces on each monitor, add `workspace_modes` to the existing `[layout]` section with one entry per configured slot (between `local_workspaces_per_monitor` and `max_workspaces_per_monitor`). The entries apply in order on each monitor and override `default_mode`.

```toml
workspace_modes = ["equal_columns", "grid", "vertical_stack", "dwindle"]
```

Press **Alt + Shift + O** to reload. Only slots whose configured profile changed reset to their new default. Cycling manually leaves the configuration file unchanged.

Run `motionwm status` to see the focused workspace's profile, or use `motionwm query [--compact] <target>`, `motionwm command <args...>` (alias `c`), and `motionwm msg <query|get|command|c|-d|...>` from scripts. Bar clients can read `layout` in `query workspaces` and send `command layout grid`, `command layout next`, `command layout previous`, or `command move --direction up` over the configured WebSocket.

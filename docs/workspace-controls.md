# Workspace controls

Use Left Win for MotionWM. Right Win remains available to Windows. Workspaces are numbered 1 through 10 on each monitor, with 0 on the keyboard selecting 10. Configured limits still apply.

## Move a window and keep working

With Chrome and T3 on workspace 1, focus T3 and press **Win + Alt + 2**. Chrome fills workspace 1 and keeps focus. Press **Win + 2** to visit T3, then **Win + Backspace** to go back. Each monitor remembers its own previous workspace. **Win + Shift + 2** still moves and follows.

You can also carry a window there: hold **Left Win** and the left mouse button on it, then press the number.

## See all workspaces

Press **Win + O**. Every display moves back and shows all of its workspaces, with live pictures of their windows. Press **Win + O**, **Enter** or **Escape** to go on with the workspace in the middle.

| Keys and mouse | What happens |
| --- | --- |
| Arrows | Focus a window there. Past the last one, they go on to the next workspace |
| Page Up, Page Down, or the mouse wheel | Go to the previous or the next workspace |
| Shift + mouse wheel | Go along the columns, if the workspace [scrolls](scrolling.md) |
| Click on a window or a workspace | Go there |
| Drag a window | Put it at another place, also on another workspace or display |

All other shortcuts work as usual, and you see what they do. **Win + Shift + 2** takes the focused window to workspace 2, for example. Letters and digits alone do nothing meanwhile, so nothing you type goes to an app that you cannot see.

The overview closes when you tap Win for Start, and when an app opens or comes to the front. It needs the animations and the `hybrid` renderer. A bar can open and close it with the command `toggle-overview`. It does not open while an app that runs as administrator has the focus, unless MotionWM does too.

Customize the overview appearance under `[overview]` in `config.toml` (defaults shown):

| Option | Default | Effect |
| --- | --- | --- |
| `focused_border_width` | unset | Focused window border thickness in screen logical px (`0..=12`); follows `[appearance].border_width` (or `1` when native `0`), set `0` to hide |
| `workspace_padding` | `6` | Visual padding around each workspace's visible screen area in screen logical px (`0..=48`) |
| `workspace_border_width` | `1` | Frame border thickness around each workspace card in screen logical px (`0..=8`; `0` hides it) |
| `workspace_border_hex` | `"#ffffff"` | Workspace frame border color (`#RRGGBB` or `"none"`) |
| `workspace_border_opacity` | `28` | Active workspace frame border opacity percentage (`0..=100`) |
| `background_blur` | `true` | Blur the dimmed desktop wallpaper behind workspace cards |
| `background_blur_radius` | `20` | Gaussian blur standard deviation in logical px (`0..=64`) |
| `show_workspace_names` | `true` | Show the configured workspace (`[[workspaces]]`) or tag (`[[tag_rules]]`) name beneath each card when set |

## Use the whole display

**Alt + Shift + F** lets the focused app fill the display, and puts it back into its own tile. Its place and size in the layout stay reserved. A window that opens or moves there with the focus ends the fullscreen, so you see both. A dialog that opens stays above the app instead. A window you send there in the background waits behind it. Bind `toggle-fake-fullscreen` for borderless-in-tile fake fullscreen (or set `start_fake_fullscreen = true` in a rule).

## Share one tile

Press **Win + Alt + Left** to join the focused window to its left neighbor. The focused window stays on top. Use **Win + Alt + [** and **Win + Alt + ]** to cycle, or **Win + Alt + U** to separate the current member. Only one member owns the tile. Its weight and split position stay the same when you cycle. Moving a member to another workspace, floating it, minimizing it or closing it promotes the next member.

The desktop installation shows a clickable tab strip above each group. Selecting a tab gives its window focus. The strip reserves 26 logical pixels and follows monitor scaling. Set `stack_tabs = false` in `[appearance]` to give that space back. Keyboard cycling works independently of the bar. A clean session restart restores surviving members.

In scrolling/Niri workspaces, **Win + Alt + T** (`column --tabbed`) toggles a multi-window column between split tiles and a tabbed stack, and **Win + Alt + Up / Down** (**Win + Alt + Left / Right** on portrait displays) tabs tiles within a column.

## Use scrolling columns

Press **Win + Alt + S** to turn the current workspace into a strip of columns, and **Win + ]** to go on to the next layout. Two columns fit on the display by default. When the focus moves on, the display scrolls along the strip. A new window never changes the size of the others, except for one that was alone and filled the display. [Scrolling columns](scrolling.md) has all shortcuts for that, and tells how to use it everywhere, like in Niri.

## Monocle mode

In Hyprland style, press **Win + Alt + M** (`toggle-monocle`) to switch the current workspace to `monocle` mode, and press it again to return to its previous layout. You can also set it explicitly with `layout monocle` or cycle to it with **Win + [** / **Win + ]**. In Niri style, layout cycling skips `monocle`, `toggle-monocle` only exits if a workspace is already in monocle, and **Win + Alt + F** (`column --fill`) fills the display instead.

Every tiled window fills the usable work area, respecting bars and outer gaps (`smart_gaps = true` removes outer gaps). Only the active tiled window is visible. Cycle with **Win + H/J/K/L** (wrapping around or crossing to an adjacent monitor at edges) or **Win + Alt + [** / **Win + Alt + ]**. Floating windows stay on top without hiding the active monocle tile. Switching out preserves tile weights, Dwindle splits, and stacks. Unlike **Alt + Shift + F** fullscreen, monocle keeps bars and outer gaps visible.

## dwm/MangoWM tag mode

Set `style = "tags"` under `[layout]` to replace exclusive numbered workspaces with bitmask tags (1 through `max_workspaces_per_monitor`). Every window belongs to a non-empty set of tags, and each monitor views a non-empty set of tags at once.

| Keys | Command | Effect |
| --- | --- | --- |
| **Win + 1…9** | `view-tag N` | View tag `N` exclusively (slides when disjoint) |
| **Win + 0** | `view-all-tags` | View all tags simultaneously (in-place reflow) |
| **Win + Ctrl + 1…9** | `toggle-view-tag N` | Toggle tag `N` into or out of the active view without clearing the last viewed tag |
| **Win + Shift + 1…9** | `set-window-tag N` | Assign the focused window exclusively to tag `N` (stays on current view) |
| **Win + Shift + 0** | `set-window-all-tags` | Show the focused window on every tag |
| **Win + Ctrl + Shift + 1…9** | `toggle-window-tag N` | Add or remove tag `N` on the focused window |
| **Win + Alt + 1…9** | `move --workspace N` | Move the focused window to tag `N` and follow |
| **Win + Backspace** | `recent-tag-view` | Flip back to the previous tag mask |

Configure per-tag layouts, names, and gaps with `[[tag_rules]]`, and route apps onto multiple tags with `action = "route_tags"`:

```toml
[layout]
style = "tags"
default_mode = "equal_columns"

[[tag_rules]]
tag = 1
name = "code"
mode = "scrolling"

[[tag_rules]]
tag = 2
name = "web"
mode = "dwindle"
smart_gaps = true

[[rules]]
name = "term-on-1-and-2"
process_equals = "WindowsTerminal"
action = "route_tags"
tags = [1, 2]
```

Switching between disjoint tag sets (e.g. `{1}` → `{2}`) plays a workspace slide, while overlapping toggles (`{1}` ↔ `{1, 2}`) reflow visible tiles in place and restore the primary tag's untouched layout when returning to single-tag view. In Overview (**Win + O**), dragging a window onto a tag sets its tag exclusively, and holding **Ctrl** while dropping toggles that tag on the window. Connected GlazeWM v3 bars automatically highlight all active tags via `isDisplayed` and also receive additive `isTagMode`, `tagMask`, `primaryTag`, `tagBit`, and `windowTagMask` JSON fields.

## Give a workspace a name and a layout

The following example names local workspace 3 on monitor 1. The first display is monitor 0. Leave out `monitor` for a profile shared by all monitors. Set `scrolling_columns` from 1 through 8. With `smart_gaps` enabled a single visible tile fills the work area. Floats do not count as tiles. `scrolling_direction` can be `auto`, `right` or `down`.

```toml
[[workspaces]]
name = "dev"
workspace = 3
monitor = 1
mode = "scrolling"
scrolling_columns = 2
smart_gaps = true
inner_logical_px = 10
outer_logical_px = 8
nmaster = 1
mfact = 55
new_is_master = false
```

Both `[[workspaces]]` and `[[tag_rules]]` also accept optional `nmaster` (`1`–`8`), `mfact` (`10`–`90`), and `new_is_master` overrides, falling back to `[layout]` defaults when omitted.

The profile supplies defaults. A manual layout takes priority until `layout auto`. The bar keeps its numbered workspace IDs and uses the name as the display label. Commands can target the name even before the workspace has opened.

## Move a workspace and save proportions

`move-workspace --monitor 0` exchanges the current workspace contents with the active slot on monitor 0. Focus follows your windows. The destination’s apps move to the old slot, including any groups and minimized members. Workspace numbers and profile names stay with their displays. Native fullscreen or a live drag prevents the exchange.

`save-layout` stores the active layout, slot weights, main split and Dwindle tree on this workspace. `load-layout` restores the proportions with the current occupants. If the tile count changed, only the mode and main split are restored. A new save replaces the previous preset. Clean shutdown persists it with the session.

## Choose a split

**Win + Alt + Shift + arrow** selects Dwindle for this workspace and places the next tile on the chosen side of the focused tile. Floating windows leave the selection pending. On an empty workspace, the first tile supplies the starting point. The next one consumes the selection. Use `preselect cancel` to clear a pending direction. Use `layout auto` to resume the configured layout.

## Customize the configuration

Open **MotionWM → Settings** in the tray. **Save & apply** validates the file and saves the previous contents to `config.toml.bak`. If another editor changed the file, reload it before saving. Settings blocks writes and replacements while it saves and waits for MotionWM to confirm the revision.

The engine checks the active file path and the SHA-256 digest of the saved bytes. For layout changes, it also checks the window bounds reported by Windows. If confirmation fails, Settings reports **Saved to disk** and shows the reason. Changes to `[bar_compat]` require a restart.

Use the TOML editor for multiline strings, quoted table names and quoted or dotted settings keys. The optional examples at the end of [config.example.toml](../config.example.toml) can be copied into your config. Check changes with `motionwm config-check <path>` and use **Alt + Shift + O** to reload. Invalid bindings or rules reject the new configuration and leave the previous one active.

- **App routing** uses the first matching rule. Set `action = "route"`, a local `workspace` number, and optionally a zero-based `monitor`. Omit the monitor to use the window’s display. If the selected monitor is missing, the source display is used. A matching saved placement takes priority on restart. Routing runs at discovery. Moving an app afterward is allowed. Fixed-size windows keep floating and native fullscreen stays under Windows control.
- **Automatic layouts** use `[[auto_layouts]]` entries. Each specifies `workspace`, `min_tiles`, `mode` and optionally `monitor`. The highest matching threshold wins. At equal thresholds, the monitor-specific entry wins. A group counts as one tile. Below all thresholds, the configured workspace layout applies. Picking a layout manually overrides these rules until `layout auto`.
- **Pointer focus** follows the cursor over managed windows when `focus_follows_cursor = true` in `[layout]`. It is off by default. **Empty workspaces** keep the configured starting count by default. With `persistent_empty_workspaces = false`, trailing unused workspaces collapse down to the active or highest occupied number, with a minimum of one. With the [style of Niri](scrolling.md#workspaces), there is always one empty workspace at the end instead.
- **Shortcuts** can differ between the three styles. **Settings → Shortcuts** shows those of the style that you choose at the top. Click one and press the new keys. Backspace takes the shortcut away, and Escape leaves it as it was. If the keys already do something else, that loses them. The file has a list for each style, `[hyprland.bindings]`, `[niri.bindings]`, and `[tags.bindings]`. They count more than `[bindings]`, which is for all styles.
- **Bindings** use chords such as `"Win+Alt+D" = "mode panes"` under one of these. Use `unbind` to pass a shortcut to Windows. Global bindings require at least one of Win, Ctrl or Alt. Shift is optional. Keys include letters, digits, `Numpad0`–`Numpad9`, arrows, `F1`–`F24`, `Grave` (`` ` `` / `~`), brackets, punctuation (`Comma`, `Period`, `Slash`, `Semicolon`, `Quote`, `Backslash`), `Plus`/`Equal`, `Minus`, `Enter`, `Tab`, `Space`, `Backspace`, `Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, mouse buttons (`MouseLeft`, `MouseRight`, `MouseMiddle`, `MouseBack`/`XButton1`, `MouseForward`/`XButton2`), and wheel directions (`WheelUp`, `WheelDown`, `WheelLeft`, `WheelRight`).
- **Modular imports** let you split `config.toml` across files using top-level `imports = ["theme.toml", "rules/*.toml"]` (errors on missing literal files, warns on empty globs) and `optional_imports = ["local.toml"]` (skips missing files silently). Tables deep-merge and scalar keys/arrays in the root `config.toml` override imported values; `[[rules]]`/`[[workspaces]]`/`[[scratchpads]]`/`[[auto_layouts]]` and top-level `exec_once` concatenate in import order (imported entries before root entries — because app routing is first-match-wins, a root rule comes after matching imported rules unless you clear them with `rules = []`, and an explicit `exec_once = []` clears inherited startup commands). `[app]` and `[updates]` must remain in the root `config.toml`. Validate everything with `motionwm check-config [--path <file>]`.
- **Startup commands and touchpad gestures** support top-level `exec_once = [...]` (native executables launched once at session start, never re-run on reload) and opt-in `[gestures]` (`enabled = false`, `swipe_threshold_percent = 18` in `5`–`60`, `cooldown_ms = 300` in `50`–`2000`, with `[gestures.bindings]` mapping `<3|4>:<left|right|up|down|pinch_in|pinch_out>` to binding commands).
- **Modes** use tables such as `[modes.panes]`. Single keys are allowed here. Escape and Alt + Tab leave the mode. Unmapped plain keys are consumed while in a mode. Use `mode default` to exit or `mode resize` for built-in resizing. Alt + Tab and the emergency exit **Alt + Shift + Q** are reserved.

## Appearance and window compatibility

Under `[appearance]`, a `border_width` of 0 keeps Windows borders. Values from 1 to 12 draw a custom frame in logical pixels. Custom frames and tabs use the installed helper and require the bar server on a numeric loopback address. The helper reconnects after a quick restart. A standalone engine build can add it by running `./desktop/build-settings.ps1` after building the release binary.

`focused_opacity` and `unfocused_opacity` accept percentages from 10 through 100. A window keeps its opacity while it moves, and fades between the two values when the focus changes with a motion. Apps that control the opacity of their own window keep it. `hide_title_bars` applies to standard resizable captioned tiles. Apps drawing their own title bars can look different. `hide_taskbar = true` hides the Windows taskbar on all displays while MotionWM runs and gives its space to tiles; **Alt + Shift + B** (`toggle-taskbar`) or `motionwm taskbar` toggles it while running, and exiting or running `motionwm recover` after stopping/crashing restores it. These settings default to opaque windows with normal titles and a visible taskbar. Use `mouse_follows_focus = true` under `[layout]` to move the pointer after keyboard navigation.

MotionWM queries minimum sizes with a bounded wait. Equal columns, scrolling and rows redistribute space when a minimum can be met. Manual resizing respects known minimums. If an eligible app still exceeds the assigned size after correction, MotionWM can float that window at its actual size. A slow or inaccessible app may provide no usable minimum.

Rule patterns use case-insensitive Rust regexes. Supply `process_regex`, `class_regex` or `title_regex` alongside optional `exclude_process_regex`, `exclude_class_regex` or `exclude_title_regex`. All positive matchers must match. Any exclusion skips that rule. At least one positive matcher is required. For example, a video popup can float without moving your browser.

```toml
[[rules]]
name = "video-overlay"
process_regex = '^(chrome|firefox)$'
title_regex = 'picture.in.picture'
exclude_title_regex = 'settings'
action = "float"
centered = false
topmost = true
```

A floating window stays above all tiles, also when you click on one of them. That is the default for windows that you float with a shortcut as well. With `topmost = false`, a tile that you click on comes to the front.

Rules also accept optional per-window effect overrides: `animation_style`, `no_anim`, `no_shadow`, `no_border`, `backdrop`, `opacity` (`10`–`100`), `hide_title_bars` (`true`/`false`), `width` and `height` (initial floating size in `%` or logical `px`), `scroller_proportion` (`10`–`100`% initial scrolling column width), `start_fullscreen`, `start_fake_fullscreen`, `silent` (route without switching view or stealing focus), `is_terminal`, and `no_swallow` (used with `swallow_enabled = true` in `[layout]`).

## Launch and chain commands

Add these entries to your `[bindings]` table with the `dev` profile above.

```toml
[bindings]
"Win+Alt+T" = 'focus --workspace dev ; launch wt.exe -w new'
"Win+Alt+F5" = "save-layout"
"Win+Alt+F6" = "load-layout"
"Win+Alt+F7" = "move-workspace --monitor 0"
"Win+Alt+F8" = "move-workspace --monitor 1"
```

Separate up to 16 commands with semicolons. Use double quotes around paths with spaces. `launch` starts a native executable directly, without waiting for its window. Mode changes and config reload belong at the end. `unbind` stands alone. Launching programs and chaining are local hotkey features. Only load bindings from sources you trust.

## Inspect and control from the CLI

Run `motionwm explain` for the foreground window or `motionwm explain 0x12345` for a specific native handle. Decimal handles work too. The response includes process, class, resizability, matched rule, current mode, monitor and local workspace when managed. Window titles are omitted. An unmanaged hidden or owned window may be excluded before rule matching.

You can also script a live session directly with `motionwm query [--compact] <target>`, `motionwm command <args...>` (alias `c`), and the `mmsg`-style alias `motionwm msg <query|get|command|c|-d|status|reload|reload-app|pause|taskbar|stop|recover|explain>`.

## Bar and binding commands

Use the commands below as binding values. On the bar WebSocket, prefix them with `command `. Bindings use local workspace numbers. Bars can use the global workspace name from `query workspaces` or pass an explicit monitor and local number, such as `command send --monitor 1 --workspace 3`.

| Command | Effect |
| --- | --- |
| `focus --workspace 3`, `focus --recent-workspace` | Switch workspace |
| `focus --next`, `focus --prev` | Cycle focus across all focusable windows (tiled and floating) on the active workspace |
| `focus --recent-window` (or `focus --last-window`) | Toggle focus back to the previously focused window on the active workspace |
| `focus --toggle-floating` | Switch focus between the tiled and floating windows |
| `focus --next-floating`, `focus --prev-floating` | Cycle focus across the floating windows on the active workspace |
| `focus --next-workspace`, `focus --prev-workspace` | Go to the next or the previous workspace |
| `move --workspace 3`, `send --workspace 3` | Move with or without following |
| `move --next-workspace`, `move --prev-workspace` | Take the window to the next or the previous workspace |
| `send --next-workspace`, `send --prev-workspace` | Send the window to the next or the previous workspace without following |
| `focus --direction left`, `move --direction left`, `swap --direction left` | Navigate, move or swap (from a float, directional focus checks other floats first, including overlapping and co-centered ones) |
| `focus --monitor 0`, `focus --next-monitor`, `focus --prev-monitor`, `focus --monitor-direction left` | Focus another monitor's active workspace directly |
| `move --monitor 0`, `move --next-monitor`, `move --prev-monitor`, `move --monitor-direction right` | Move the focused window directly to another monitor's active workspace and follow |
| `send --monitor 0`, `send --next-monitor`, `send --prev-monitor`, `send --monitor-direction right` | Send the focused window directly to another monitor's active workspace without following |
| `swap-master` | Swap the focused tiled window with the master (first) slot |
| `inc-nmaster`, `dec-nmaster`, `master --count +1\|-1\|N` | Increase, decrease, or set the active workspace's master window count (`1`–`8`) |
| `toggle-fake-fullscreen` | Toggle borderless-in-tile fake fullscreen for the focused window |
| `stack --direction left`, `cycle-stack next`, `cycle-stack previous`, `unstack` | Manage a group |
| `preselect up`, `preselect cancel` | Choose or cancel the next split |
| `layout grid`, `layout next`, `layout previous`, `layout auto` | Select a layout or resume automatic selection |
| `resize --width 5`, `resize --height -5`, `resize --height step`, `resize --width +100px` | Adjust tiled or floating window size in percentage points, DPI-scaled logical pixels, or by `tiled_resize_step` / `floating_resize_step` (fallback `resize_step_percent`) |
| `resize --width next`, `resize --width previous`, `resize --height next`, `resize --height previous` | Cycle tiled or floating window size through `tiled_resize_presets` / `floating_resize_presets` |
| `column --width next`, `column --width 40%`, `column --fill` (or `column --maximize`), `column --expand`, `column --center`, `column --tabbed` | Change a [scrolling column](scrolling.md); `expand` grows into remaining viewport space without pushing visible neighbors off-screen; `next`/`previous` also cycle floating widths and non-scrolling tiled presets when configured |
| `column --first`, `column --last`, `column --move-first`, `column --move-last` | Focus or move the focused column to the first or last position on a scrolling strip |
| `center-window` (or `center-floating`) | Re-center the focused floating window inside the monitor's usable work area |
| `toggle-maximize-edges` (or `maximize-to-edges`) | Maximize the focused window to the monitor work area edges (zero outer gaps, keeping taskbar/bars visible) and back |
| `close-all` (or `close-workspace`) | Close all active (non-pinned) windows on the active workspace (or focused special workspace) |
| `toggle-monocle` | Toggle [monocle mode](#monocle-mode) on the active workspace in Hyprland style; in Niri style, exits monocle only if already active |
| `view-tag 2`, `view-all-tags`, `toggle-view-tag 3`, `recent-tag-view` | View a single tag, view all tags, toggle a tag into/out of the active view, or toggle the previous tag view (`style = "tags"`; `view-tag`, `view-all-tags`, and `toggle-view-tag` accept optional `--monitor N`) |
| `set-window-tag 2`, `set-window-all-tags`, `toggle-window-tag 3` | Assign the focused window to one tag, all tags, or toggle an additional tag on it (`style = "tags"`) |
| `toggle-overview` | [See all workspaces](#see-all-workspaces), or go back |

Directions accept left, right, up and down. Bindings also support `toggle-floating`, `toggle-fullscreen`, `toggle-minimized`, `toggle-tiling-direction`, `close`, `wm-toggle-pause`, `wm-redraw` and `wm-reload-config`. The bar accepts `save-layout`, `load-layout`, `move-workspace --monitor 0` and `focus --window win-7`. Window IDs are session-local.

Each window in `query windows` has a `stack` array of window IDs in cycling order, active first. Ungrouped windows have an empty array. Use `isStackActive` to tell which group member owns the slot. Use `isVisible` for the current viewport and `stackBarHeight` for the reserved height in physical pixels. `query binding-modes` reports the current custom or resize mode.

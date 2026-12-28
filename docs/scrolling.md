# Scrolling columns

Every workspace can be a strip of columns that is longer than the display. A new window opens in its own column next to the focused one, and no other window changes its size. The display scrolls along the strip to where you work. If you know [Niri](https://github.com/YaLTeR/niri), this is for you.

## Turn it on

Open **Settings → Layout** in the tray, choose **Niri** as the style, and save. Or set it in the [configuration](../config.example.toml):

```toml
[layout]
style = "niri"
```

Then every workspace scrolls, and workspaces work [another way](#workspaces). The style `hyprland` is the default. With it, **Win + Alt + S** turns a single workspace into scrolling columns, and **Win + ]** goes on to the next layout.

## Shortcuts

| Keys | What happens |
| --- | --- |
| Win + Left, Right | Go to the column on the left or right |
| Win + Up, Down | Go to the window above or below in the same column |
| Win + H, J, K, L | The same as Win and the arrows: left, down, up, right |
| Win + Shift + Left, Right | Move the column |
| Win + Shift + Up, Down | Move the window within its column |
| Win + mouse wheel | Go along the strip |
| Win + Alt + Left, Right | Put the window into the next column, or take it out of a column that it shares |
| Win + Alt + W | Give the column the next width, and with Shift the one before |
| Win + Alt + F | Let the column take the whole display, and back |
| Win + Alt + C | Put the column in the middle |
| Alt + =, - | Give the focused column more or less width (unshifted `=/+` key, named `Plus` in bindings) |
| Alt + Shift + =/+, - | Make the focused window taller or shorter in its column |
| Win + Shift + =/+, - | The same height resize, with Win |
| Alt + Shift + E | Resize with the arrow keys |

These are the shortcuts of the style of Niri. In a single scrolling workspace of the other style, the arrows work like in its other layouts: **Win + arrow** moves the column, and **Win + H, J, K, L** go from window to window. [**Settings → Shortcuts**](workspace-controls.md#customize-the-configuration) changes the keys of each style.

On a portrait display, the strip goes down. Its columns are rows there, so up and down follow the strip, and left and right stay within a row.

The mouse works too. Hold **Left Win** and drag a window to another place on the strip, or drag the line between two columns. A click on a window that is only partly on the display brings it in once you release the button.

## Widths

`scrolling_columns = 2` gives a new column half of the display. **Win + Alt + W** goes through `column_widths`:

```toml
[layout]
scrolling_columns = 2
column_widths = [33.33, 50, 66.67, 83.33, 100]
```

These are percent of the display, from narrow to wide. After the last one comes the first one again. An app that needs more space gets it. With the style of Niri, a column keeps its width when it is alone. In a single scrolling workspace of the other style, it fills the display then.

`center_focused_column = true` keeps the focused column in the middle of the display. `scrolling_direction` can be `right`, `down`, or `auto` for down on a portrait display and right on all others. You can set `scrolling_columns` and `scrolling_direction` for a single workspace under `[[workspaces]]`, too.

## Workspaces

With the style of Niri, workspaces lie below each other, and there is always one more that is empty. Open a window there, and the next one appears. An empty workspace that you leave goes away, unless it has a name or a rule in the configuration.

| Keys | What happens |
| --- | --- |
| Win + Page Down, Page Up | Go to the workspace below or above |
| Win + Shift + Page Down, Page Up | Take the window there |
| Win + Shift + mouse wheel | Go to the workspace below or above |
| Win + Down, Up | The same, from the last or the first window of a column |
| Win + Shift + Down, Up | Take the window there, from the end of its column |
| Win + 1 … 9, 0 | Go to a workspace by its number, or to the last one |
| Win + O | [See all workspaces](workspace-controls.md#see-all-workspaces) with everything on their strips |

On a portrait display, up and down follow the strip. So the workspaces lie side by side there, and you reach them with Page Down, Page Up, the wheel or their numbers.

## More than one display

Each display has its own strip and its own workspaces. A strip never goes on to the next display. At its end, **Win + Right** goes to the display on the right, and **Win + Shift + Right** takes the window there. A floating window moves in steps of `floating_move_step_percent` (5% by default) to the edge of its display first, and from there to the next one; the resize shortcuts resize it around its center. You can also drag a window to the other display. It goes to where the pointer is when you let go.

Windows cannot show one half of a window with the scale of one display and the other half with another. So at an edge next to another display, you see a live picture of a column that does not fit. It ends at the edge, and a click on it brings the column in. At all other edges, the window itself goes on past the edge. The picture needs the animations and the `hybrid` renderer. Without them, that place stays empty until you go to the column.

## Commands

Use these in `[bindings]`, or send them from a bar. See [Workspace controls](workspace-controls.md#bar-and-binding-commands).

| Command | Effect |
| --- | --- |
| `column --width next`, `column --width previous`, `column --width 40%` | Change the width of the focused column |
| `column --fill`, `column --center` | Let it take the whole display, or put it in the middle |
| `resize --width 5`, `resize --height -5`, `resize --height step` | Resize the focused column or window in percentage points or by `resize_step_percent` |
| `focus --next-workspace`, `focus --prev-workspace` | Go to the next or the previous workspace |
| `move --next-workspace`, `move --prev-workspace` | Take the focused window there |

The wheel can have other shortcuts. It is called `wheelup`, `wheeldown`, `wheelleft` and `wheelright`, always together with Win:

```toml
[bindings]
"Win+Ctrl+WheelDown" = "column --width next"
"Win+Ctrl+WheelUp" = "column --width previous"
```

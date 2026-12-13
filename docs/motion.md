# Animation settings

Edit the existing `[motion]` section in the [configuration](../config.example.toml). Press **Alt + Shift + O** to reload. MotionWM keeps the previous settings if the new values are invalid. Changing motion settings during a transition dismisses the preview and leaves the apps in their assigned positions.

| Setting | Default | Applies to |
| --- | --- | --- |
| `workspace_switch_ms` | 500 | Workspace shortcuts, bar switches, and Alt + Tab to an app on another workspace |
| `move_and_follow_ms` | 220 | Moving an app to another workspace on the same display |
| `monitor_transfer_ms` | 240 | Moving an app to another display |
| `open_ms` | 330 | Opening an app |
| `small_adjustment_ms` | 105 | Keyboard resize and return after dragging a tiled app |
| `reflow_or_swap_ms` | 310 | Rearranging tiles, changing profiles, and expanding the remaining tiles after a close |

Durations accept whole milliseconds from 0 through 2000. Set an individual duration to `0` for instant placement, or use `enabled = false` to disable every preview.

`workspace_easing` controls workspace slides. `window_easing` controls the other transitions. The example configuration uses `"balanced"` for both and sets monitor transfers to 520 ms to allow for a redraw at the new DPI. If omitted, the easing settings default to `"ease_out"` and transfers take 240 ms. You can also select `"smooth"` for a cubic curve or `"linear"` for constant speed.

During a second switch, MotionWM starts at the last submitted position. It carries the previous speed into a continued slide and starts a reversal at low speed. The windows on that workspace use one curve to keep their spacing. Each display finishes its own workspace slide. A new tiling operation or monitor transfer can interrupt both.

## Compositor slides

The example configuration sets `compositor_slides = true`. On Windows 11 x64 build 26300, DirectComposition animates the live windows together over a stationary desktop. MotionWM uses the compositor's latest frame time when you interrupt the slide. Both directions keep the configured completion deadline.

This mode uses an undocumented Windows shared-thumbnail interface. MotionWM checks the Windows build and interface availability before using it. Other builds, unsupported transitions, and failed setup use standard DWM thumbnails. To use standard thumbnails everywhere, set `compositor_slides = false` and press **Alt + Shift + O**. Configurations that omit the setting keep standard thumbnails.

## Resizing and moving tiles

On the supported Windows build, `compositor_slides` also schedules resizing on DirectComposition. Both monitors use the same start time for the moving edges and the image inside each tile. If you reverse a move, MotionWM starts from the last composed position on each display.

When a tile grows or enters a display, MotionWM reveals the live app at its destination pixel size through a moving clip. With `"balanced"` easing, transfers and expanding layouts start gradually to give the app time to repaint. A slow app can still show an unpainted edge. If you reverse a transfer, MotionWM can reuse the original image at the destination size while the app redraws.

A shrinking tile keeps its previous image until near the end. When one axis grows and the other shrinks, as when a column becomes a row, neither image fills the intermediate rectangle at native size. MotionWM briefly scales and crops the images, switches to the live image within 92 ms and returns it to normal size as the tile settles.

When two apps swap, they move directly between their positions. The focused app passes in front. You can see the desktop behind the windows as they cross. Equal-size swaps run on the compositor clock and can reverse mid-move. During a monitor transfer, each display draws the moving window at its own size. The standard thumbnail fallback keeps the top left corner fixed and scales the preview if the source has too few pixels.

To resize the focused pane in a stack or a row, press **Alt + Shift + E**. Press **Up** to increase its height or **Down** to decrease it. Press **Escape** to exit resize mode. **Win + Up** and **Win + Down** [move tiles](tiling-profiles.md#move-a-tile-with-the-keyboard).

## Dragging a tiled window

The window follows the pointer while you drag. [Rearranging tiles](tiling-profiles.md#rearrange-tiles-with-the-mouse) uses `reflow_or_swap_ms` on the same display and `monitor_transfer_ms` across displays. If the tile stays in place, the window returns from the release position using `small_adjustment_ms`.

# Animation settings

Edit the existing `[motion]` section in the [configuration](../config.example.toml). Press **Alt + Shift + O** to reload. MotionWM keeps the previous settings if the new values are invalid. Changing motion settings during a transition dismisses the preview and leaves the apps in their assigned positions.

| Setting | Default | Applies to |
| --- | --- | --- |
| `renderer` | Omitted: `"legacy"` (or `"hybrid"` when `compositor_slides = true`); example sets `"hybrid"` | `"hybrid"` (persistent GPU compositor), `"legacy"` (previous overlay presenter), or `"native"` (instant placement) |
| `gpu_surface_cache` | `true` | Caches validated WGC textures in bounded DirectComposition GPU surfaces across transitions |
| `gpu_memory_budget_mb` | `160` | Maximum VRAM budget (MiB, `16..=1024`) for cached GPU window surfaces |
| `max_cached_surfaces` | `20` | Maximum cached GPU surfaces (`2..=64`) before priority LRU eviction |
| `max_variants_per_window` | `6` | Maximum cached size/DPI variants per window (`1..=8`) |
| `capture_retention_ms` | `3000` | How long to keep up to two idle transition sessions for reuse within a 64 MiB combined frame-pool budget (or one oversized session above 64 MiB, clearing other parked sessions). Background captures close after their snapshot. Set `0` to disable reuse while preserving the 350 ms post-handoff watch (`0..=60000` ms). |
| `adaptive_repaint_protection` | `true` | Enables per-process adaptive repaint profiling, reversal stale-frame guards, and multi-stage stability confirmation |
| `diagnostics` | `false` | Writes the timing of every motion to stderr and to `%LOCALAPPDATA%\MotionWM\motion.log` (also with `MOTIONWM_DIAGNOSTICS=1`) |
| `workspace_switch_ms` | 165 | Workspace shortcuts, bar switches, and Alt + Tab to an app on another workspace |
| `move_and_follow_ms` | 145 | Moving an app to another workspace on the same display |
| `monitor_transfer_ms` | 220 | Moving an app to another display |
| `open_ms` | 170 | Opening an app |
| `small_adjustment_ms` | 75 | Keyboard resize and return after dragging a tiled app |
| `swap_ms` | Inherits `reflow_or_swap_ms`; example sets 165 | Same-size tile exchanges on one workspace. A one-pixel rounding difference is allowed. |
| `reflow_or_swap_ms` | 180 | Rearranging tiles, changing profiles, and expanding the remaining tiles after a close |

Durations accept whole milliseconds from 0 through 2000. Set an individual duration to `0` for instant placement, or use `enabled = false` (or `renderer = "native"`) to disable every preview.

## Hybrid GPU compositor

`renderer = "hybrid"` uses a persistent multi-monitor DirectComposition scene graph with a bounded GPU surface cache and off-UI-thread Windows Graphics Capture validation.

- **Persistent visuals and rounded borders**: Each participating window reuses its DirectComposition visuals across commands, keeping rounded corners and native-thickness focus borders during grows, shrinks, reshapes, and cross-monitor transfers while staying below shell overlays such as Caelestia Shell.
- **Immediate motion**: A tile starts moving on the next frames, even if the app needs half a second to repaint. A picture covers the tile at every size until then (see [Resizing and moving tiles](#resizing-and-moving-tiles)).
- **Frame validation**: Captured frames are checked on the GPU before handoff, rejecting transparent edges, blank resize gutters, flat unpainted panes, and partial paints, with adaptive stability confirmation for slower multi-stage apps and fast release for responsive native windows.
- **Synchronized multi-monitor handoff**: All monitor stages commit atomically, keeping completed tiles covered while siblings finish repainting so stationary backgrounds do not flash between neighbors.
- **Hot reload and rollback**: Change `renderer` to `"legacy"` or `"native"` in your config and press **Alt + Shift + O** (or run `motionwm reload`) to switch renderers live without restarting. If Direct3D 11, DirectComposition, or shared thumbnails fail to initialize, MotionWM falls back automatically to `"legacy"`. Existing configuration files without `renderer` remain backward compatible.

`workspace_easing` controls workspace slides. `window_easing` controls the other transitions. Both default to `"hyprland"`, matching the example configuration and the measured reference clip: easeOutQuart, `1 - (1 - t)^4`, for a fast start with a controlled settle. You can also select `"glide"` (which crosses tiles directly and fades workspaces in place), `"ease_out"`, `"balanced"`, `"smooth"` for a cubic curve, or `"linear"` for constant speed. Existing configurations that set an easing keep that curve.

During a second switch, MotionWM starts at the last submitted position. It carries the previous speed into a continued slide and starts a reversal at low speed. The windows on that workspace use one curve to keep their spacing. Each display finishes its own motion, slides and rearranged tiles alike, whatever happens on the other one. A tile that is on its way to another display keeps leaving, even if a new command already moves it over there.

## Compositor slides

The example configuration sets `compositor_slides = true`. On Windows 11 x64 builds 22000 and later, MotionWM tries to animate live windows together over a stationary desktop using DirectComposition. We tested this on build 26300. MotionWM uses the compositor's latest frame time when you interrupt the slide. Both directions keep the configured completion deadline.

This mode uses an undocumented Windows shared-thumbnail interface. MotionWM checks the Windows build and interface availability before using it. MotionWM falls back to standard DWM thumbnails if the interface is unavailable, the transition is unsupported or setup fails. To use standard thumbnails everywhere (including when `config.example.toml` sets `renderer = "hybrid"`), set `renderer = "legacy"` and `compositor_slides = false`, then press **Alt + Shift + O**. Configurations that omit both settings keep standard thumbnails.

## Resizing and moving tiles

On the supported Windows build, `compositor_slides` also schedules resizing on DirectComposition. Both monitors use the same start time for the moving edges and the image inside each tile. If you reverse a move, MotionWM starts from the last composed position on each display.

The motion is the same every time. It starts at once, at full speed, and takes the configured duration, however quick or slow the app is. Only the content of the tile depends on the app.

A Win32 app leaves the new part of its window blank until it repaints. An Electron app usually needs 30 to 100 milliseconds, and a busy one several hundred. The hybrid renderer covers that time with a picture. Every tile takes the same steps:

1. **It starts from what was on screen.** Nothing jumps while the tile still stands.
2. **It changes to the new layout while it is fastest.** 12 % into the motion, the app's last layout at the new size dissolves in within 33 ms. All tiles do this at the same moment, because one that grows and its neighbor that shrinks belong together. Some of the text can be out of date until the app has painted. MotionWM keeps these pictures in graphics memory for up to 30 minutes, within `gpu_memory_budget_mb`, and uses one only while the window has the same title.
3. **If the window never had this size**, the tile extends the edges of the app's last frame, as Hyprland does, and changes once the app has painted.

This is how a tile extends a frame that is too small for it:

- The image keeps its native size, so text never stretches.
- The caption buttons, the scroll bar and the status bar stay attached to the moving edges, so they are already in place when the app paints them. The scroll bar is measured below the toolbar.
- The rest shows the app's plain background. The title bar, the page and the status bar continue in their own colors. A photo behind the page continues as a soft blend of its colors. Text, chat bubbles and code blocks end where they end. MotionWM learns these colors from idle captures. For a window it has not captured yet, it reads a thin strip of the window from the screen just before the motion, which can delay the start by about 20 ms.

### When an app is done

Chromium and Electron draw a resized window in two steps. The browser process puts the toolbar and the caption buttons in place at once. The page follows when its own process has laid it out again. In between, the window shows the old page, cut off or next to a strip in one flat color, while its spinners keep turning. Such a frame has the right size and changes all the time, so neither tells whether the app is done. MotionWM looks at the page instead. It keeps a small fingerprint of every page at fixed distances from the top left corner, where Chromium leaves the old page, and compares it across window sizes (`validation/page.rs`):

| The frame | What happens |
| --- | --- |
| New area is one flat color, or the page is still the old one | Nobody sees it. The tile keeps its picture, and the frame is never stored. |
| Same layout as the last time at this size | The app is done. The overlay leaves right after the motion. |
| Same page in a lower window, but a status bar or an input field has moved up to the new bottom edge | The app is done. A page that was only cut off still shows its old rows there. |
| Another layout | It dissolves in as soon as it is there, even while the tile moves. A tile that already shows an earlier layout changes once, when the app has been quiet for 48 ms. Text that keeps coming in, or a video, delays that by 120 ms at most. After the landing, the overlay itself fades to the new layout. |
| Two flat colors in the new area, or a page that is less than one text cell larger | Chromium fills a part of the new area first, so the tile keeps its picture. A page that hardly changes its size keeps its layout, so the app is done. |

The overlay stays above the app until then, for growing and shrinking windows alike. You do not see this, because both show the same picture. For Chromium and Electron, the limit is at least 900 ms after the motion starts. An app that stays unpainted longer than that can show its own blank area. While a slower neighbor keeps the overlay on screen, a finished tile shows its live window. When you click or type in an app, the overlay leaves at once, or up to 400 ms after the start if the page is not laid out yet and could not show an answer.

At the end, the whole overlay fades out over the real windows within 45 ms. Nothing changes on screen, for three reasons:

- **Border and shadow.** Each tile draws the border, the round corners and the shadow that Windows draws around its window. Windows has four shadows, for dark and light title bars and for active and inactive windows. The numbers in `window_node/frame.rs` were fitted to all four at 125 % and 175 %. MotionWM looks at the corner of every window once while nothing moves, because an app that changed displays can keep the frame it was opened with.
- **Order.** The tiles lie in the same order as the real windows, so every shadow falls on the same neighbor.
- **Two steps.** The overlay disappears first, and its pictures are freed 50 ms later. If both happened at once, Windows could show the bare wallpaper for one frame.

### From the key to the first moving frame

A tile needs a picture of what is on screen before its window may change. Without one, Windows has to freeze the window first. It freezes two pictures at once and then only one per refresh, so every window is frozen in one piece. Its title bar buttons and its scroll bar come from the last picture of the window at that size. So MotionWM takes fresh pictures of the visible windows when **Left Win** or **Left Alt** goes down, usually 100 to 300 ms before the command. A picture may be up to 700 ms old. If the key stays down, MotionWM takes new ones every half second, six times at most. Typing, clicking or scrolling in an app outdates its picture. The keys of a command do not.

Filmed at 60 Hz, the first moving frame appears after about 30 ms with such a picture. Without one, it takes 20 to 50 ms for two windows and 80 ms at most for six. The motion starts as soon as the pictures are there. The windows get their new places and sizes behind it, and nothing waits for that. The clock of every motion, workspace slides included, starts with the first frame that the overlay can show, so no part of the motion is skipped.

A new window that opens larger than its tile needs no colors around it, so MotionWM does not read any from the screen and the pop-in starts right away.

An interrupted motion goes on until the new one is ready. Every tile then continues from the place where it is at that moment, even if you switch the workspace in the middle of a resize.

### HDR displays

A capture on an HDR display holds half floats. MotionWM stores ordinary windows as 8-bit pictures, which keep every color, take half the memory, and look right in recordings that read the screen as SDR. A window with brighter or more colorful content, or one that is transparent inside, keeps the half floats.

### See what happens

Set `diagnostics = true` to write the timing of every motion to `%LOCALAPPDATA%\MotionWM\motion.log`: the steps before the first moving frame, which picture each tile started from, when its app was done, and why the overlay left. The file holds window sizes and times, but no titles, and starts over at 1 MB.

### Other cases

A new window that opens at a different size than its tile uses the same cover, so the pop-in never shows the unpainted part. Windows Terminal repaints quickly, but its dark background can look like a blank frame. MotionWM releases it 60 ms after the motion ends without waiting for the check.

When you interrupt a transition, the tile continues from the image and the speed on screen. When you switch between rows and columns on one display, all four edges follow the same progress curve. An edge shared by the old and new bounds stays fixed.

When a tile closes, it can fade out if a fresh image of it exists, while the remaining tiles expand at once.

When an app goes full screen, the other windows stay in place below it until it covers them.

### Moving an app to another workspace

When you move an app to another workspace on the same display, both workspaces slide like they do in a normal switch, and the app goes straight to its new place on top of them. The windows that already live there arrive at the size you left them with and make room on the way. Everything uses `move_and_follow_ms`. With `workspace_easing = "glide"`, the windows left behind fade out in place instead. A second command during the motion starts from where every window is, and windows that are still leaving keep going.

The windows left behind take over the free space while they are hidden, so you come back to a finished layout:

1. MotionWM hides them and puts them on top of the window order. An Electron app stops painting once other windows cover it, and a hidden window covers nothing and lets clicks through.
2. They get their new size 50 ms after the motion ends. If you move the app back before that, nothing has changed.
3. After 900 ms, they return below the windows they were under. If another app comes to the front before they are done, they start over.

**Alt + Tab** lists windows in their order, so they return at once when you press **Alt**, and get their new size if they do not have it yet. Their previews are on screen from then on, but Chromium only knows the switcher of Windows 10 and would leave them half painted. MotionWM therefore shows an invisible window with the class name of that switcher (`MultitaskingViewFrame`) for 900 ms, and for as long as the switcher is open. Every covered Chromium window paints during that time, so all previews are up to date.

When you return, the workspace slides in with the live windows, and a capture confirms them before the overlay goes away. If you return sooner than an app can paint, its last picture slides in and the real layout replaces it. A window that is not responding, stays on top of others, or is hidden without the Windows shell keeps its old size until you return. The same applies when a window closes on a workspace you are not looking at.

When two apps swap, they move directly between their positions. The focused app passes in front. You can see the desktop behind the windows as they cross. A fresh equal-size swap starts its clock once the overlay is ready. You can reverse it mid-move. During a monitor transfer, each display draws the moving window at its own size. The standard thumbnail fallback keeps the top left corner fixed and scales the preview if the source has too few pixels.

To resize the focused pane in a stack or a row, press **Alt + Shift + E**. Press **Up** to increase its height or **Down** to decrease it. Press **Escape** to exit resize mode. **Win + Up** and **Win + Down** [move tiles](tiling-profiles.md#move-a-tile-with-the-keyboard).

## Dragging a tiled window

The window follows the pointer while you drag. [Rearranging tiles](tiling-profiles.md#rearrange-tiles-with-the-mouse) uses `reflow_or_swap_ms` on the same display and `monitor_transfer_ms` across displays. If the tile stays in place, the window returns from the release position using `small_adjustment_ms`.

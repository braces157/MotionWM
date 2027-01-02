# Animation settings

Edit the existing `[motion]` section in the [configuration](../config.example.toml). Press **Alt + Shift + O** to reload. MotionWM keeps the previous settings if the new values are invalid. Changing motion settings during a transition dismisses the preview and leaves the apps in their assigned positions.

| Setting | Default | Applies to |
| --- | --- | --- |
| `follow_windows` | `true` | Windows jump to their places while **Animation effects** is off in the settings of Windows (**Accessibility → Visual effects**). Set `false` to see the animations anyway |
| `renderer` | Omitted: `"legacy"` (or `"hybrid"` when `compositor_slides = true`); example sets `"hybrid"` | `"hybrid"` (persistent GPU compositor), `"legacy"` (previous overlay presenter), or `"native"` (instant placement) |
| `gpu_surface_cache` | `true` | Caches validated WGC textures in bounded DirectComposition GPU surfaces across transitions |
| `gpu_memory_budget_mb` | 1 % of the PC's memory, `64` to `160` | Maximum VRAM budget (MiB, `16..=1024`) for cached GPU window surfaces |
| `max_cached_surfaces` | `20` | Maximum cached GPU surfaces (`2..=64`) before priority LRU eviction |
| `max_variants_per_window` | `6` | Maximum cached size/DPI variants per window (`1..=8`) |
| `capture_retention_ms` | `3000` | How long to keep up to two idle transition sessions for reuse within a 64 MiB combined frame-pool budget (or one oversized session above 64 MiB, clearing other parked sessions). Background captures close after their snapshot. Set `0` to disable reuse while preserving the 350 ms post-handoff watch (`0..=60000` ms). |
| `adaptive_repaint_protection` | `true` | Enables per-process adaptive repaint profiling, reversal stale-frame guards, and multi-stage stability confirmation |
| `diagnostics` | `false` | Writes the timing of every motion to stderr and to `%LOCALAPPDATA%\MotionWM\motion.log` (also with `MOTIONWM_DIAGNOSTICS=1`) |
| `workspace_switch_ms` | 165 | Workspace shortcuts, bar switches, and Alt + Tab to an app on another workspace |
| `move_and_follow_ms` | 145 | Moving an app to another workspace on the same display |
| `monitor_transfer_ms` | 220 | Moving an app to another display |
| `open_ms` | 170 | Opening an app |
| `small_adjustment_ms` | 75 | Keyboard resize, keyboard floating window moves, and return after dragging a tiled app. The steps of a key that stays down take at least 110 ms, so that they [run into each other](#while-a-resize-key-stays-down). |
| `swap_ms` | Inherits `reflow_or_swap_ms`; example sets 165 | Same-size tile exchanges on one workspace. A one-pixel rounding difference is allowed. |
| `reflow_or_swap_ms` | 180 | Rearranging tiles, changing profiles, and expanding the remaining tiles after a close. Also when a bar takes or gives back room, after a pause, after a reload with other gaps, and when MotionWM starts |
| `border_ms` | 250 | The color of the borders when the focus moves to another window |

Durations accept whole milliseconds from 0 through 2000. Set an individual duration to `0` for instant placement, or use `enabled = false` (or `renderer = "native"`) to disable every preview.

## Hybrid GPU compositor

`renderer = "hybrid"` uses a persistent multi-monitor DirectComposition scene graph with a bounded GPU surface cache and off-UI-thread Windows Graphics Capture validation.

- **Persistent visuals and rounded borders**: Each participating window reuses its DirectComposition visuals across commands, keeping rounded corners and native-thickness focus borders during grows, shrinks, reshapes, and cross-monitor transfers while staying below shell overlays such as Caelestia Shell.
- **Immediate motion**: A tile starts moving on the next frames, even if the app needs half a second to repaint. A picture covers the tile at every size until then (see [Resizing and moving tiles](#resizing-and-moving-tiles)).
- **Frame validation**: Captured frames are checked on the GPU before handoff, rejecting transparent edges, blank resize gutters, flat unpainted panes, and partial paints, with adaptive stability confirmation for slower multi-stage apps and fast release for responsive native windows.
- **Synchronized multi-monitor handoff**: All monitor stages commit atomically, keeping completed tiles covered while siblings finish repainting so stationary backgrounds do not flash between neighbors.
- **Hot reload and rollback**: Change `renderer` to `"legacy"` or `"native"` in your config and press **Alt + Shift + O** (or run `motionwm reload`) to switch renderers live without restarting. If Direct3D 11, DirectComposition, or shared thumbnails fail to initialize, MotionWM falls back automatically to `"legacy"`. Existing configuration files without `renderer` remain backward compatible.

`workspace_easing` controls workspace slides. `window_easing` controls the other transitions. Both default to `"hyprland"`, matching the example configuration and the measured reference clip: easeOutQuart, `1 - (1 - t)^4`, for a fast start with a controlled settle. You can also select `"glide"` (which crosses tiles directly and fades workspaces in place), `"ease_out"`, `"balanced"`, `"smooth"` for a cubic curve, `"linear"` for constant speed, or a custom CSS curve as `"cubic-bezier(x1, y1, x2, y2)"` (also accepted as a TOML array `[x1, y1, x2, y2]`, with `x1`/`x2` in `0.0..=1.0` and `y1`/`y2` in `-2.0..=3.0`). Existing configurations that set an easing keep that curve.

During a second switch, MotionWM starts at the last submitted position. It carries the previous speed into a continued slide and starts a reversal at low speed. Either way, the slide comes to rest softly. The windows on that workspace use one curve to keep their spacing. Each display finishes its own motion, slides and rearranged tiles alike, whatever happens on the other one. A tile that is on its way to another display keeps leaving, even if a new command already moves it over there.

## Compositor slides

The example configuration sets `compositor_slides = true`. On Windows 11 x64 builds 22000 and later, MotionWM tries to animate live windows together over a stationary desktop using DirectComposition. We tested this on build 26300. MotionWM uses the compositor's latest frame time when you interrupt the slide. Both directions keep the configured completion deadline.

This mode uses an undocumented Windows shared-thumbnail interface. MotionWM checks the Windows build and interface availability before using it. MotionWM falls back to standard DWM thumbnails if the interface is unavailable, the transition is unsupported or setup fails. To use standard thumbnails everywhere (including when `config.example.toml` sets `renderer = "hybrid"`), set `renderer = "legacy"` and `compositor_slides = false`, then press **Alt + Shift + O**. Configurations that omit both settings keep standard thumbnails.

## Resizing and moving tiles

On the supported Windows build, `compositor_slides` also schedules resizing on DirectComposition. Both monitors use the same start time for the moving edges and the image inside each tile. If you reverse a move, MotionWM starts from the last composed position on each display.

The motion is the same every time. It starts at once, at full speed, and takes the configured duration, however quick or slow the app is. Only the content of the tile depends on the app.

A Win32 app leaves the new part of its window blank until it repaints. An Electron app usually needs 30 to 100 milliseconds, and a busy one several hundred. The hybrid renderer covers that time with a picture. Every tile takes the same steps:

1. **It starts from what was on screen.** Nothing jumps while the tile still stands.
2. **It changes to the new layout while it is fastest.** 12 % into the motion, the app's last layout at the new size dissolves in within 33 ms. Windows gets it in one piece with the motion, because a picture that comes later can be a frame ahead of its tile. All tiles do this at the same moment, because one that grows and its neighbor that shrinks belong together. Some of the text can be out of date until the app has painted. MotionWM keeps these pictures in graphics memory for up to 30 minutes, within `gpu_memory_budget_mb`, and uses one only while the window has the same title. Only its letters count, so a number of unread messages or the star of an unsaved file makes no difference.
3. **If the window never had this size**, the tile extends the edges of the app's last frame, as Hyprland does, and changes once the app has painted.

This is how a tile extends a frame that is too small for it:

- The image keeps its native size, so text never stretches.
- The caption buttons, the scroll bar and the status bar stay attached to the moving edges, so they are already in place when the app paints them. MotionWM measures all three in the picture, also the buttons that an app draws itself. The scroll bar has a thumb or a track of its own color. A strip at the bottom is a status bar only if something is written in it and the page does not go on beside it.
- The rest shows the app's plain background. The title bar, the page and the status bar continue in their own colors, as they are right beside the edge. A photo behind the page continues as a soft blend of its colors. Text, chat bubbles and code blocks end where they end. MotionWM learns these colors from idle captures. For a window it has not captured yet, it reads a thin strip of the window from the screen just before the motion, which can delay the start by about 20 ms. If other windows cover that strip, a small piece of what you see of the window has to do.

### Content moves like in the app

An app does not keep everything in its top left corner. An article or the cover of an album stays in the middle, so it moves by half of what the window grows. The messages of a chat move with the lower edge. A picture that kept all of that in place would jump once the app has painted. So the content of the picture moves the same way while the tile does:

- **In the middle.** Content with the same space on both sides stays in the middle of the window, or of the part next to a side bar (`validation/page/middle.rs`). Text that fills a narrow window begins to move once the window is wide enough for it. In a low window, a cover can reach up into the title bar. It still moves in one piece.
- **At the lower edge.** The messages of a chat, the field below them, a terminal below an editor and the bar of a player keep their distance from the lower edge. The title bar above them and the lists next to them stay (`validation/page/hang.rs`). When rows of tiles become columns, the width changes as well, and the text wraps elsewhere. The field is found by its height then, because nothing below its upper line changes (`validation/page/across.rs`). It moves down and across at once.
- **Measured.** If pictures of both sizes are known, comparing them tells how far the content moves, whatever rule the app has for it (`validation/page/shift.rs`). MotionWM remembers that for the next time, and for other sizes of that window (`window_node/content.rs`).

If a new picture takes over in the middle of a motion, both go on together, so you never see the same text at two places. In a tile that already stands, the change is all that moves. There it takes 110 ms, which looks like the page settles and not like a blink.

### When an app is done

Chromium and Electron draw a resized window in two steps. The browser process puts the toolbar and the caption buttons in place at once. The page follows when its own process has laid it out again. In between, the window shows the old page, cut off or next to a strip in one flat color, while its spinners keep turning. Such a frame has the right size and changes all the time, so neither tells whether the app is done. MotionWM looks at the page instead. It keeps a small fingerprint of every page at fixed distances from the top left corner, where Chromium leaves the old page, and compares it across window sizes (`validation/page.rs`):

| The frame | What happens |
| --- | --- |
| New area is one flat color, or the page is still the old one | Nobody sees it. The tile keeps its picture, and the frame is never stored. |
| Same layout as the last time at this size | The app is done. The overlay leaves right after the motion. |
| Same page in a lower window, but a status bar or an input field has moved up to the new bottom edge | The app is done. A page that was only cut off still shows its old rows there. |
| Same page, but lines that were cut off go on behind the old edge | The app is done. An editor or a terminal shows more of its long lines, and is the same otherwise. |
| Same page, but a part of it looks different | That is the new layout if it stays like this, and an animation in the old page if it goes on. So the tile changes once nothing has moved for 48 ms. |
| Another layout | It dissolves in as soon as it is there, even while the tile moves. A tile that already shows an earlier layout changes once, when the app has been quiet for 48 ms. Text that keeps coming in, or a video, delays that by 120 ms at most. After the landing, the overlay itself fades to the new layout. |
| Two flat colors in the new area | Chromium fills a part of the new area first, so the tile keeps its picture. |
| A window that has changed by less than one text cell | The page keeps its layout then. The app is done once the scroll bar, or whatever else is at the edge that moves, has come along. If there is nothing at that edge, it is done at once. |

The overlay stays above the app until then, for growing and shrinking windows alike. You do not see this, because both show the same picture. For Chromium and Electron, the limit is at least 900 ms after the motion starts. An app that stays unpainted longer than that can show its own blank area. While a slower neighbor keeps the overlay on screen, a finished tile shows its live window. When you click or type in an app, the overlay leaves at once, or up to 400 ms after the start if the page is not laid out yet and could not show an answer.

At the end, the whole overlay fades out over the real windows within 45 ms. Nothing changes on screen, for three reasons:

- **Border and shadow.** Each tile draws the border, the round corners and the shadow that Windows draws around its window. Windows has four shadows, for dark and light title bars and for active and inactive windows. The numbers in `window_node/frame.rs` were fitted to all four at 125 % and 175 %. Windows draws a shadow once, around a small window, and stretches it for larger ones. MotionWM does the same. It looks at the corner of every window once while nothing moves, because an app that changed displays can keep the frame it was opened with.
- **Order.** The tiles lie in the same order as the real windows, so every shadow falls on the same neighbor.
- **Two steps.** The overlay disappears first, and its pictures are freed 50 ms later. If both happened at once, Windows could show the bare wallpaper for one frame.

### From the key to the first moving frame

MotionWM gets ready when **Left Win** or **Left Alt** goes down, usually 100 to 300 ms before the command:

- **Pictures.** A tile needs a picture of what is on screen before its window may change. Without one, Windows has to freeze the window first. It freezes two pictures at once and then only one per refresh, so every window is frozen in one piece. Its title bar buttons and its scroll bar come from the last picture of the window at that size. So MotionWM takes fresh pictures of the visible windows. A picture may be up to 700 ms old. If the key stays down, MotionWM takes new ones every half second, six times at most. Typing, clicking or scrolling in an app outdates its picture. The keys of a command do not.
- **Tiles.** Windows needs one or two refreshes until a new tile can show. So MotionWM builds the tiles of all visible windows ahead, and those of the windows on other workspaces next to them, in an overlay that stays hidden. If the display still looks the same when the command comes, the overlay shows up at once. The same windows have to be there, in the same order and at the same places, and the same one has to be active. Tiles that nobody needs go after ten seconds. They cost 2 to 3 ms of work for 15 windows, and nothing while they wait.

Filmed at 60 Hz, the first moving frame appears 13 ms after a command from the keyboard on average, and 20 ms after one without a key ahead, for example from a bar. While another program keeps the graphics card busy, these are about 35 and 80 ms. The windows get their new places and sizes behind the tiles. A window whose live picture was on screen until then waits a few milliseconds, until the graphics card has replaced that picture. Otherwise its new size would show for a frame. The overlay shows up once all of its tiles are built, and an overlay that is already there gets the new tiles and their motion in one piece.

Nobody knows ahead when Windows gets to the first frame of a motion. While the graphics card is busy, that can take 70 ms, and a motion with a fixed start would have up to two thirds of its way behind it by then. So the curves of a motion have no start time, and Windows begins them with the first frame that shows them. That frame is half a refresh into the motion, so the first step is the same each time. Afterwards, MotionWM asks Windows when that frame was, and sets its own clock by it (`scene/launch.rs`). An interrupted motion does not need this. It goes on from a place on its way, and Windows draws the old motion until it has the new one.

A hidden window that shows up costs Windows a refresh when the graphics card is busy. The first four refreshes cover half of the way, so this would make the motion stand still and then jump. The overlay shows live pictures of hidden windows as well, so the real ones show up 40 ms before the end, when the tiles are almost at rest. They get the keyboard at once.

Some motions have no key that announces them: the first one when MotionWM starts, after a pause, and when a bar gives back its room. The windows stand still for up to 80 ms then, until MotionWM has a picture of each, and start together.

An interrupted motion goes on until the new one is ready. Every tile then continues from the place where it is at that moment, even if you switch the workspace in the middle of a resize.

Every motion moves new DirectComposition objects (`window_node/place.rs`). Windows can lose a curve that comes in the moment in which the last one on the same property ends. In films, up to 5 % of such steps left the edge of a tile behind while its picture went on.

### While a resize key stays down

Windows repeats such a key about 30 times a second. An app cannot lay out and paint a new size that often. If it got all of them, it would be late with each, and its tile would show an old picture until you let go. So the tiles follow every press, and the apps follow as fast as they can:

- **The tiles** start softly, and every step flows into the next one.
- **The apps** get their next size together, and always the newest one. That happens at most every 100 ms, and only once all of them have painted the last one. MotionWM waits for an app 25 ms longer than it usually takes, but never longer than 150 ms.
- **The pictures** of the sizes on the way take over at once, without a dissolve, because the next one follows soon.
- **When you let go**, the apps get their last size as soon as they have painted the one before, with the same limit.

A tile that keeps its size shows its live window all the time. The same goes for the [edge between two tiles](#dragging-the-edge-between-two-tiles) when you drag it with the mouse.

### Opening an app

Windows shows a new window where its app has put it, and zooms it in for a quarter of a second. If MotionWM only started then, you would see the window at two places. So it gets ready before:

1. **The app makes its window**, usually 10 to 100 ms before it shows it. The hidden window gets the size of its tile, so its first page is already right. Then the overlay goes up. It shows the other windows as they are, so nothing changes on screen.
2. **The app shows its window** behind the overlay, without the zoom of Windows. The tile appears in the color of the app, and the others make room for it at once. MotionWM remembers that color from the last time the app has opened, in `%LOCALAPPDATA%\MotionWM\app-colors.json`. The first time, it is dark or light like the title bar of the window or the setting of Windows.
3. **The app paints its first page**, and the window itself fades in within 80 ms. If that takes longer than 300 ms, you see the window as it is.

Some windows show up without a warning. Windows zooms these in as usual, and their tile shows only the color until that is over. If a window turns out to be none for a tile, it goes back to where its app has put it, and MotionWM leaves the next one of that app alone until it shows up.

### Windows that are not tiles

- **Dialogs** and other windows that belong to an app keep their place while the tiles below them move. The overlay shows them live, with their border and shadow. They go along when their app moves to another workspace.
- **What lies behind the tiles**, like a clock or other widgets on the desktop, stays where it is as well. The overlay shows it live, unless the tiles cover all of it before and after the motion.
- **Floating windows** stay above all tiles, also when you click on a tile. Windows keeps them there, just below the bar, menus and a video in the corner. A dialog of a tile still opens above them. They make way for an app in full screen, and for a window that MotionWM leaves alone, like a game, once you bring it to the front. With `topmost = false` in its [rule](workspace-controls.md#appearance-and-window-compatibility), a floating window can go behind the tiles.
- **Windows that are always on top** by themselves, like a bar or a video in the corner, lie above the overlay, so nothing happens to them.
- **A game or a video that fills the display** hides the tiles. If they move behind it, for example because another app closes, there is no overlay on that display, and you see nothing of it.

### See-through windows

With an opacity below 100, you see the wallpaper through a window. While tiles pass each other, you would also read the text of the lower one through the text of the upper one. So the upper one brings its own piece of the wallpaper along, which stands still while the tile moves over it. It does that only while there is another tile below it. A floating window keeps showing what is below it.

Some apps are see-through by themselves, like a terminal with a transparent background. They look the same in motion as at rest:

- **One picture takes over from another.** Two of them on top of each other would let less light through, and the window would turn dark for a moment. So the old one fades just as fast as the new one comes in, and you see the same amount of wallpaper all the time.
- **The new part of a tile** is as see-through as the page beside it. The pieces of the picture that move with the edges never overlap.
- **The shadow** ends at the outline of the window, like the one of Windows. Otherwise you would see it through the page.
- **A new window** opens see-through as well, because MotionWM remembers the color of the app together with its transparency.

### HDR displays

A capture on an HDR display holds half floats. MotionWM stores ordinary windows as 8-bit pictures, which keep every color, take half the memory, and look right in recordings that read the screen as SDR. A window with brighter or more colorful content, or one that is transparent inside, keeps the half floats.

### See what happens

Set `diagnostics = true` to write the timing of every motion to `%LOCALAPPDATA%\MotionWM\motion.log`: the steps before the first moving frame, which picture each tile started from, why there was none of its next size, when its app was done, and why the overlay left. The file holds window sizes and times, but no titles, and starts over at 1 MB.

### Other cases

Windows Terminal repaints quickly, but its dark background can look like a blank frame. MotionWM releases it 60 ms after the motion ends without waiting for the check.

When you interrupt a transition, the tile continues from the image and the speed on screen. When you switch between rows and columns on one display, all four edges follow the same progress curve. An edge shared by the old and new bounds stays fixed.

When a tile closes, Windows itself fades it out within a fifth of a second, above everything else, while the remaining tiles expand at once. A window without a title bar goes at once, also with `hide_title_bars`. Some layouts have no place for every window. One that has to go stays where it is, below the others, until they have grown over it. One that comes back is there from the start, and the others uncover it.

When an app goes full screen, the other windows stay in place below it until it covers them.

### When a bar, Explorer or the graphics driver starts again

A bar that quits gives its room on the display back in several steps, and takes it again when it returns. The windows would follow each of these steps. They wait until nothing has changed for 700 ms, and for 4 seconds after a bar that was connected to MotionWM has quit, but never longer than 5 seconds in total. If the bar is back by then, no window moves. Otherwise they glide into the free room together. They glide out of the way of a bar that needs more room without waiting, or once a motion that is already going on has ended. The windows of hidden workspaces get their new size right after that, so they are ready when you switch to them.

Explorer takes away the room of all bars when it starts, so the windows wait for them as well. The new Explorer can show windows of hidden workspaces. MotionWM hides them again, and takes the wallpaper behind the tiles from the new Explorer.

The overlays follow every change of a display within a few milliseconds and keep the stored pictures of all windows. Only after the graphics driver has stopped or another graphics card has taken over does MotionWM start with a new graphics device, which takes about 50 ms. Until then, windows move without an animation.

### Moving an app to another workspace

When you move an app to another workspace on the same display, both workspaces slide like they do in a normal switch, and the app goes straight to its new place on top of them. The windows that already live there arrive at the size you left them with and make room on the way. Everything uses `move_and_follow_ms`. With `workspace_easing = "glide"`, the windows left behind stay in place instead, and the app grows over them. If it does not cover one of them, that window fades out. A second command during the motion starts from where every window is, and windows that are still leaving keep going.

The windows left behind take over the free space while they are hidden, so you come back to a finished layout:

1. MotionWM hides them and puts them on top of the window order. An Electron app stops painting once other windows cover it, and a hidden window covers nothing and lets clicks through.
2. They get their new size 50 ms after the motion ends. If you move the app back before that, nothing has changed.
3. After 900 ms, they return below the windows they were under. If another app comes to the front before they are done, they start over.

**Alt + Tab** lists windows in their order, so they return at once when you press **Alt**, and get their new size if they do not have it yet. Their previews are on screen from then on, but Chromium only knows the switcher of Windows 10 and would leave them half painted. MotionWM therefore shows an invisible window with the class name of that switcher (`MultitaskingViewFrame`) for 900 ms, and for as long as the switcher is open. Every covered Chromium window paints during that time, so all previews are up to date.

When you return, the workspace slides in with the live windows, and a capture confirms them before the overlay goes away. If you return sooner than an app can paint, its last picture slides in and the real layout replaces it. A window that is not responding, stays on top of others, or is hidden without the Windows shell keeps its old size until you return. The same applies when a window closes on a workspace you are not looking at.

When two apps swap, they move directly between their positions. The focused app passes in front. You can see the desktop behind the windows as they cross. A fresh equal-size swap starts its clock once the overlay is ready. You can reverse it mid-move. During a monitor transfer, each display draws the moving window at its own size. The standard thumbnail fallback keeps the top left corner fixed and scales the preview if the source has too few pixels.

To resize the focused pane in a stack or a row, press **Alt + Shift + E**. Press **Up** to increase its height or **Down** to decrease it. Press **Escape** to exit resize mode. In layouts that support horizontal resizing (not `rows`), **Alt + =** (the unshifted `=/+` key, named `Plus` in bindings) and **Alt + -** change width without the mode; **Alt + Shift + =/+** and **Alt + Shift + -** change height. **Win + Up** and **Win + Down** [move tiles](tiling-profiles.md#move-a-tile-with-the-keyboard).

### Columns on a strip

[Scrolling columns](scrolling.md) move as one piece. A column that comes in keeps its distance to the next one, also if you scroll on in the middle of a motion. Windows outside of the display are hidden and already have their size, so nothing has to resize when they come in. Those that only pass by stay hidden.

- At an edge next to another display, a window would show up there as well, with another scale. So it stays hidden, and one window per display shows a live picture of the part that belongs here. The same code draws this picture and the tiles in motion, so nothing changes when a motion ends.
- Some bars draw a thin frame around the display, and one can see through it. At the free ends of a strip, the overlay goes on below a frame of up to 16 logical pixels.
- A mouse button that goes down on a column at the edge gives its window the focus. The strip only scrolls once the button is up, or the click would miss.

### The overview

**Win + O** shows [all workspaces](workspace-controls.md#see-all-workspaces) within 260 ms, and goes back just as fast. Press it again whenever you like: everything turns around from where it is.

- One window per display shows live pictures of all windows, also of those on hidden workspaces. At first it looks like the display itself. Then Windows moves all of it back as one picture, so your apps draw nothing for that, and neither does MotionWM.
- Below it, your windows are where they always are. A shortcut changes them at once, without a motion of their own, and the overview moves the pictures within 200 ms.
- Floating windows are not always on top meanwhile. Windows would put one in front of the overview when it gets the focus.

## Dragging a tiled window

The window follows the pointer while you drag. [Rearranging tiles](tiling-profiles.md#rearrange-tiles-with-the-mouse) uses `reflow_or_swap_ms` on the same display and `monitor_transfer_ms` across displays. If the tile stays in place, the window returns from the release position using `small_adjustment_ms`.

## Win and the mouse

With **Left Win** down, the left mouse button moves a window and the right one resizes it, from anywhere inside (`runtime/grab.rs`). No app hears of these clicks:

- **A hook takes the button** before Windows gives it to an app (`win32/mouse.rs`). Every movement of the mouse has to wait for such a hook, so it exists only while Left Win is down or a window is held. Start stays closed when Left Win goes up again.
- **An invisible window** lies above everything until the button is up, like for the [edges](#dragging-the-edge-between-two-tiles). It keeps the arrows of the pointer, and no app below it reacts to the mouse.
- **The window follows** on a thread of its own (`win32/load.rs`), with a new place every 4 ms at most. A busy app gets the next one only after the last, or it would fall behind more and more. On a display with another scale, the window changes its size. It stays at the edge until it can keep that size on the other side, or it would change back and forth.
- **A tile that is resized** takes its neighbors along, in the same way as with its edge. At the edge of the display, its other side moves.
- **A shortcut** ends the drag first, and so does a command from a bar. With **Win + number**, the window comes along to the other workspace.
- **It ends by itself** when the window closes, hides, minimizes or maximizes, with a pause or a reload, and when a password prompt or the lock screen takes the mouse. From then on, all clicks belong to the apps again.
- **Windows of an administrator** stay where they are, unless MotionWM runs as administrator too.

`drag_with_win = false` under `[input]` turns it off. There is no hook for the mouse then.

## Dragging the edge between two tiles

When you [drag an edge or a corner](tiling-profiles.md#resize-tiles-with-the-mouse), all tiles behind it follow. Windows would resize only the window that you have grabbed, and show its app at work. So MotionWM ends the drag of Windows right after it has begun, about 15 ms after you press the button, and goes on by itself:

- **The tiles** get a new goal at most every 16 ms and glide from one to the next. The edge stays 20 to 30 ms behind the pointer.
- **The apps** get their sizes like they do [while a resize key stays down](#while-a-resize-key-stays-down). A picture that comes too late is left out if the one on screen fits the tile better by then.
- **The pointer** keeps its arrows, because an invisible window lies below it until you let go. No app notices the pointer above it.

If an app holds on to its window for more than 250 ms, Windows finishes the drag, and the tiles follow when you let go. The same happens while animations are turned off, and with the other renderers.

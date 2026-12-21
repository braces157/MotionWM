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
| `diagnostics` | `false` | Optional transition telemetry ring buffer and stderr logging (also toggleable via `MOTIONWM_DIAGNOSTICS=1`) |
| `workspace_switch_ms` | 240 | Workspace shortcuts, bar switches, and Alt + Tab to an app on another workspace |
| `move_and_follow_ms` | 200 | Moving an app to another workspace on the same display |
| `monitor_transfer_ms` | 300 | Moving an app to another display |
| `open_ms` | 230 | Opening an app |
| `small_adjustment_ms` | 95 | Keyboard resize and return after dragging a tiled app |
| `swap_ms` | Inherits `reflow_or_swap_ms` | Same-size tile exchanges on one workspace. A one-pixel rounding difference is allowed. |
| `reflow_or_swap_ms` | 260 | Rearranging tiles, changing profiles, and expanding the remaining tiles after a close |

Durations accept whole milliseconds from 0 through 2000. Set an individual duration to `0` for instant placement, or use `enabled = false` (or `renderer = "native"`) to disable every preview.

## Hybrid GPU compositor

`renderer = "hybrid"` uses a persistent multi-monitor DirectComposition scene graph (`src/render/compositor/`) backed by a shared Direct3D 11 device, a bounded LRU `GpuTexturePool`, an off-UI-thread Windows Graphics Capture manager, and a Direct3D 11 `cs_5_0` compute shader frame validator.

- **Persistent visual nodes and rounded borders**: Each participating window reuses its DirectComposition visual hierarchy across commands, maintaining consistent rounded-corner clipping and native-thickness focused/unfocused border frames during grows, shrinks, reshapes, and cross-monitor transfers while staying below shell overlays such as Caelestia Shell.
- **Multi-stage frame validation**: Captured WGC textures are analyzed on the GPU in a 16×16 tile grid (9,216 pixels/frame) with non-blocking double-buffered `D3D11_MAP_FLAG_DO_NOT_WAIT` readback. The validator rejects `alpha == 0` edges, dark/tinted blank resize gutters (outlier-proof against scrollbars and chrome rings), flat unpainted panes, and quadrant-level partial paints, while applying adaptive per-process stability confirmation for multi-stage Chromium/Electron apps and fast release for responsive native windows.
- **Synchronized multi-monitor handoff**: All monitor stages commit in a single `IDCompositionDevice::Commit()`. Completed tiles remain covered while siblings finish repainting so stationary stage backgrounds never flash between neighboring tiles.
- **Hot reload and rollback**: Change `renderer` to `"legacy"` or `"native"` in your config and press **Alt + Shift + O** (or run `motionwm reload`) to switch renderers live without restarting. If Direct3D 11, DirectComposition, or shared thumbnails fail to initialize, MotionWM falls back automatically to `"legacy"`. Existing configuration files without `renderer` remain backward compatible.

`workspace_easing` controls workspace slides. `window_easing` controls the other transitions. Both default to `"hyprland"`, matching the example configuration and the measured reference clip: easeOutQuart, `1 - (1 - t)^4`, for a fast start with a controlled settle. You can also select `"glide"` (which crosses tiles directly and fades workspaces in place), `"ease_out"`, `"balanced"`, `"smooth"` for a cubic curve, or `"linear"` for constant speed. Existing configurations that set an easing keep that curve.

During a second switch, MotionWM starts at the last submitted position. It carries the previous speed into a continued slide and starts a reversal at low speed. The windows on that workspace use one curve to keep their spacing. Each display finishes its own workspace slide. A new tiling operation or monitor transfer can interrupt both.

## Compositor slides

The example configuration sets `compositor_slides = true`. On Windows 11 x64 builds 22000 and later, MotionWM tries to animate live windows together over a stationary desktop using DirectComposition. We tested this on build 26300. MotionWM uses the compositor's latest frame time when you interrupt the slide. Both directions keep the configured completion deadline.

This mode uses an undocumented Windows shared-thumbnail interface. MotionWM checks the Windows build and interface availability before using it. MotionWM falls back to standard DWM thumbnails if the interface is unavailable, the transition is unsupported or setup fails. To use standard thumbnails everywhere (including when `config.example.toml` sets `renderer = "hybrid"`), set `renderer = "legacy"` and `compositor_slides = false`, then press **Alt + Shift + O**. Configurations that omit both settings keep standard thumbnails.

## Resizing and moving tiles

On the supported Windows build, `compositor_slides` also schedules resizing on DirectComposition. Both monitors use the same start time for the moving edges and the image inside each tile. If you reverse a move, MotionWM starts from the last composed position on each display.

When a tile grows or enters a display, MotionWM reveals the live app at its destination pixel size through a moving clip. With `"balanced"` easing, transfers and expanding layouts start gradually to give the app time to repaint. A slow app can still show an unpainted edge. If you reverse a transfer, MotionWM can reuse the original image at the destination size while the app redraws.

A shrinking tile keeps its previous image until near the end. When you switch between rows and columns on one display, all four edges follow the same progress curve. An edge shared by the old and new bounds stays fixed. The hybrid renderer can use sampled background colors during a reshape. Text stays at native size.

When a tile closes, MotionWM keeps the other windows’ capture sessions available. If a fresh image of the closing tile exists, it can fade out while the surviving app repaints. On a cold expansion, MotionWM holds the old image at its original size until a painted frame covers the new bounds. A preview can start the animation, but native handoff still requires separate checks.

After a close, the surviving tiles animate from the first usable frame—keeping the full configured reflow duration on fast/warm closes and compressing smoothly to a shorter visible sweep after long cold Chromium/Electron paint waits. A large, cold Chromium or Electron expansion with a source snapshot can wait up to 720 ms for pixels. The watchdog tracks that fixed cutoff until movement starts. Other ordinary local expansions retain the 220 ms limit. If the wait expires, the overlay retires and the app may snap to its final size.

When moving a window off a workspace with multiple remaining tiles, hidden survivors keep their painted bounds while cloaked instead of resizing off-screen. On workspace return (including Alt + Tab), MotionWM latches the workspace overlay before resizing and uncloaking them, and validates resized tiles through WGC before retiring the stage.

When two apps swap, they move directly between their positions. The focused app passes in front. You can see the desktop behind the windows as they cross. A fresh equal-size swap starts its clock once the overlay is ready. You can reverse it mid-move. During a monitor transfer, each display draws the moving window at its own size. The standard thumbnail fallback keeps the top left corner fixed and scales the preview if the source has too few pixels.

To resize the focused pane in a stack or a row, press **Alt + Shift + E**. Press **Up** to increase its height or **Down** to decrease it. Press **Escape** to exit resize mode. **Win + Up** and **Win + Down** [move tiles](tiling-profiles.md#move-a-tile-with-the-keyboard).

## Dragging a tiled window

The window follows the pointer while you drag. [Rearranging tiles](tiling-profiles.md#rearrange-tiles-with-the-mouse) uses `reflow_or_swap_ms` on the same display and `monitor_transfer_ms` across displays. If the tile stays in place, the window returns from the release position using `small_adjustment_ms`.

# Changelog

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

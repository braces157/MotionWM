# Changelog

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

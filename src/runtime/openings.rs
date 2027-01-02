//! Windows that apps have made and not shown yet.
//!
//! Windows shows a new window as soon as its app asks for that, at the place and in the
//! size that the app has chosen. By then it is too late to hide it. But most apps make the
//! window 10 to 100 ms earlier. In that time it gets its tile, so its first page has the
//! right size, and the overlay goes up in front of it.

use std::collections::HashSet;
use std::sync::mpsc::TryRecvError;

use super::*;
use crate::layout::TilePlacement;
use crate::win32::DiscoveredWindow;

/// The overlay waits this long for a new window to show up.
const COVER_NS: u64 = 300_000_000;
/// Grace window after Alt+Tab / Task View closes so Windows cannot flash an
/// uncloaked window from another workspace before the workspace slide starts.
const SWITCHER_COVER_NS: u64 = 250_000_000;
/// How long it stays after that, until the motion takes over.
const TAKE_OVER_NS: u64 = 150_000_000;
/// After this time, Windows may fade and zoom the window again when it closes.
const OPEN_MS: u64 = 1_000;
/// An app that has not shown a window by then has other plans for it.
const GIVE_UP_MS: u64 = 60_000;
/// An app that is still starting can take a while to answer.
const ANSWER_MS: u32 = 800;
/// Each of them takes a part of a millisecond, whenever the command key goes down.
const MOST_AWAY: usize = 12;

struct Opening {
    fingerprint: HandleFingerprint,
    app: (String, String),
    made_ms: u64,
    shown: Option<(WindowId, u64)>,
    /// Where the app had put it, and the tile that it got instead.
    moved: Option<(Rect, Rect)>,
    /// The display where it opens, and the overlay with it.
    monitor: Option<usize>,
    /// How small it can get.
    minimum: Option<Receiver<Option<(i32, i32)>>>,
    /// Early Tier 1 terminal ancestor captured at `EVENT_OBJECT_CREATE` before short-lived
    /// App Execution Alias / CLI shim parents exit.
    early_swallow: Option<WindowId>,
    /// Windows does not zoom it in, because the overlay is there.
    still: bool,
}

#[derive(Default)]
pub(super) struct Openings {
    windows: HashMap<isize, Opening>,
    /// Apps that have shown a window which does not belong into a tile, although it looked
    /// like that. Their next ones open where they want.
    odd: HashSet<(String, String)>,
}

impl Opening {
    /// Where a window belongs that got a tile by mistake and is at `now`. `None` if its app has
    /// given it another size since.
    fn own_place(&self, now: Rect) -> Option<Rect> {
        let (from, tile) = self.moved?;
        // A busy app has not even followed so far.
        if now == tile || now == from {
            return Some(from);
        }
        // The app has only moved it, for example to the middle of another window.
        let is_as_large = (now.width, now.height) == (tile.width, tile.height);
        is_as_large.then(|| {
            Rect::new(
                now.x + now.width / 2 - from.width / 2,
                now.y + now.height / 2 - from.height / 2,
                from.width,
                from.height,
            )
        })
    }

    /// Puts a window back that nobody has seen so far. Its app may show it much later, and
    /// then it opens where the app has put it.
    fn give_back(&self, backend: &mut Win32Backend) {
        let fingerprint = self.fingerprint;
        let hwnd = fingerprint.hwnd;
        if self.still {
            Win32Backend::allow_transitions(hwnd, true);
        }
        if self.shown.is_none()
            && backend.is_window_valid(fingerprint)
            && backend.is_window_hidden(hwnd)
            && let Some(now) = backend.extended_frame_bounds(hwnd)
            && let Some(place) = self.own_place(now)
        {
            let _ = backend.set_bounds(fingerprint, place);
        }
    }
}

impl Openings {
    /// Leaves all of them to Windows and their apps.
    pub(super) fn release(&mut self, backend: &mut Win32Backend) {
        for (_, opening) in self.windows.drain() {
            opening.give_back(backend);
        }
    }
}

fn app_of(win: &DiscoveredWindow) -> (String, String) {
    let identity = &win.identity;
    (identity.process_name.clone(), identity.class_name.clone())
}

/// WinUI 3 / Windows App SDK top-level windows (e.g. Apple Music) finish XAML host
/// initialization inside `Window.Activate()` right before showing. Mutating bounds or
/// sending `WM_GETMINMAXINFO` on `EVENT_OBJECT_CREATE` can trigger `0xc000027b` inside
/// `Microsoft.UI.Xaml.dll`, so defer tiling until `EVENT_OBJECT_SHOW`.
fn is_deferred_opening_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("WinUIDesktopWin32WindowClass")
}

/// Asks a window how small it can get. Its app may be busy, so nobody waits here.
fn ask_minimum_size(fp: HandleFingerprint) -> Option<Receiver<Option<(i32, i32)>>> {
    let (tx, rx) = mpsc::channel();
    let ask = move || {
        let _ = tx.send(Win32Backend::new().ask_minimum_size(fp, ANSWER_MS));
    };
    let thread = thread::Builder::new().name("motionwm-minimum-size".to_owned());
    thread.spawn(ask).ok().map(|_| rx)
}

impl LiveSession {
    /// The command that brings a new window to its place. Nothing for one that the rules
    /// leave alone.
    pub(super) fn opening_command(
        &self,
        window: WindowId,
        win: &DiscoveredWindow,
    ) -> Option<ManagerCommand> {
        let model = self.controller.model();
        let decision = self.rules.decide(&win.identity);
        if matches!(decision.action, WindowRuleAction::Ignore) {
            return None;
        }
        let monitor = monitor_for_rect(model, win.rect);
        let source = monitor.unwrap_or_else(|| model.focused_monitor());
        if let Some((monitor, tags)) = decision
            .action
            .tag_destination(source, model.monitor_count())
        {
            return Some(ManagerCommand::RouteWindowTags {
                window,
                handle: win.fingerprint,
                monitor,
                tags,
            });
        }
        let destination = decision.action.destination(source, model.monitor_count());
        let effects = self.rules.effects(&win.identity);
        let dpi = monitor
            .and_then(|i| model.monitor_spec(i))
            .map_or(96, |s| s.dpi);
        Some(match destination {
            Some((monitor, workspace)) => ManagerCommand::RouteWindow {
                window,
                handle: win.fingerprint,
                monitor,
                workspace,
            },
            None => ManagerCommand::OpenWindow {
                window,
                handle: Some(win.fingerprint),
                monitor,
                workspace: None,
                floating: float_bounds(
                    decision.action,
                    win.rect,
                    monitor
                        .and_then(|i| model.monitor_usable_rect(i))
                        .unwrap_or(win.rect),
                    dpi,
                    decision.float_options(),
                    effects,
                ),
            },
        })
    }

    /// An app has made a window. Gets everything ready before it shows.
    pub(super) fn window_created(&mut self, hwnd: isize, now_ns: u64) {
        let backend = self.controller.backend();
        if self.controller.model().is_paused()
            || self.controller.model().dragging_window().is_some()
            || !self.config.motion.uses_compositor_slides()
            || self.config.motion.open_ms == 0
            || self.windows.by_hwnd.contains_key(&hwnd)
            || !backend.is_window_hidden(hwnd)
        {
            return;
        }
        let Some(win) = backend.describe_window(hwnd) else {
            return;
        };
        if is_deferred_opening_class(&win.identity.class_name) {
            return;
        }
        // A game that fills the display belongs there, and not into a tile.
        let focused = self.controller.model().focused_monitor();
        if is_managed_window_fullscreen(&self.controller, hwnd, focused) {
            return;
        }
        let Some(command) = self.opening_command(self.windows.next_id(), &win) else {
            return;
        };
        let fingerprint = win.fingerprint;
        let rule_effects = self.rules.effects(&win.identity);
        let early_swallow = self.probe_early_swallow_terminal(
            command,
            fingerprint.pid,
            &win.identity.process_name,
            &rule_effects,
        );
        let tile = if let Some(term) = early_swallow {
            focused_place(self.controller.model(), Some(term))
        } else {
            self.controller
                .tile_for_new(command)
                .filter(|_| !self.openings.odd.contains(&app_of(&win)))
        };
        if tile.is_none() && rule_effects.silent {
            return;
        }
        let moved = tile.filter(|&tile| {
            let placed = self.controller.backend_mut().set_bounds(fingerprint, tile);
            placed.is_ok()
        });
        let place = moved.unwrap_or(win.rect);
        let monitor = monitor_for_rect(self.controller.model(), place);
        let mut opening = Opening {
            fingerprint,
            app: app_of(&win),
            made_ms: now_ns / 1_000_000,
            shown: None,
            moved: moved.map(|tile| (win.rect, tile)),
            monitor,
            minimum: tile.and_then(|_| ask_minimum_size(fingerprint)),
            early_swallow,
            still: false,
        };
        if monitor.is_some_and(|m| self.cover_display(m, now_ns)) {
            // In this order, because the window would be there at once.
            Win32Backend::allow_transitions(hwnd, false);
            opening.still = true;
            let hidden = self.controller.backend().is_window_hidden(hwnd);
            self.renderer.expect_window(hwnd, !hidden, now_ns);
        }
        self.openings.windows.insert(hwnd, opening);
    }

    /// The windows that one sees in their tiles on a display. `None` if one fills it.
    fn resting_tiles(&self, monitor: usize) -> Option<Vec<(WindowId, isize, Rect)>> {
        let model = self.controller.model();
        let mut tiles = Vec::new();
        model.collect_visible_placements(&mut tiles);
        tiles.retain(|p| p.monitor == monitor);
        let fills = |p: &TilePlacement| {
            let mode = model.window(p.window).map(|w| w.mode);
            matches!(mode, Some(WindowMode::NativeFullscreen { .. }))
        };
        if tiles.iter().any(fills) {
            return None;
        }
        let tiles = tiles.iter().filter_map(|p| {
            let hwnd = *self.windows.hwnd_by_win.get(&p.window)?;
            Some((p.window, hwnd, p.rect))
        });
        Some(tiles.collect())
    }

    /// Something may move soon. It starts with the next frame if the overlays only have to
    /// show up.
    pub(super) fn get_ready(&mut self, now_ns: u64) {
        let model = self.controller.model();
        let focused = model.focused_window();
        let displays = 0..model.monitor_count();
        let areas: Vec<_> = displays
            .filter_map(|m| Some((m, model.monitor_spec(m)?.work_rect)))
            .collect();
        for (monitor, area) in areas {
            if !self.renderer.covers(area)
                && let Some(windows) = self.resting_tiles(monitor)
            {
                let away = self.windows_away(monitor);
                self.renderer
                    .get_ready(area, &windows, &away, focused, now_ns);
            }
        }
    }

    /// The windows of a display that nobody sees: those further along its strip, and then those
    /// on other workspaces. One that is cut off at an edge comes with its place there.
    fn windows_away(&self, monitor: usize) -> Vec<(WindowId, isize, Option<Rect>)> {
        let model = self.controller.model();
        let active = model.active_workspace(monitor);
        let is_away = |id: WindowId| {
            model.window(id).is_some_and(|w| {
                w.monitor == monitor
                    && Some(w.workspace) != active
                    && matches!(w.mode, WindowMode::Tiling | WindowMode::Floating { .. })
            })
        };
        let mut seen = Vec::new();
        model.collect_visible_placements(&mut seen);
        let strips = model.strips();
        let mut hidden: Vec<_> = strips.on(monitor).collect();
        hidden.retain(|t| !seen.iter().any(|p| p.window == t.window));
        hidden.sort_by_key(|t| !strips.is_picture(t.window));
        let along = hidden.iter().filter_map(|t| {
            let hwnd = *self.windows.hwnd_by_win.get(&t.window)?;
            let place = strips.is_picture(t.window).then_some(t.rect);
            Some((t.window, hwnd, place))
        });
        let all = self.windows.hwnd_by_win.iter();
        let elsewhere = all.filter(|(id, _)| is_away(**id));
        let elsewhere = elsewhere.map(|(&id, &hwnd)| (id, hwnd, None));
        along.chain(elsewhere).take(MOST_AWAY).collect()
    }

    /// Puts an overlay above a display that looks like it.
    fn cover_display(&mut self, monitor: usize, now_ns: u64) -> bool {
        self.cover_display_until(monitor, now_ns, COVER_NS)
    }

    fn cover_display_until(&mut self, monitor: usize, now_ns: u64, duration_ns: u64) -> bool {
        let model = self.controller.model();
        let Some(area) = model.monitor_spec(monitor).map(|s| s.work_rect) else {
            return false;
        };
        if self.overview.is_shown() {
            return true;
        }
        let until_ns = now_ns.saturating_add(duration_ns);
        if self.renderer.covers(area) {
            self.renderer.extend_stand_by(area, until_ns);
            return true;
        }
        let focused = model.focused_window();
        let Some(windows) = self.resting_tiles(monitor) else {
            return false;
        };
        if self.renderer.can_warm_cache() {
            // The motion starts sooner from pictures that are ready by then.
            let foreground = self.controller.backend().foreground_hwnd();
            self.note_user_input(foreground, false, now_ns);
            warm_visible_cache(
                self.controller.model(),
                &self.windows.hwnd_by_win,
                &mut self.renderer,
                now_ns,
                Occasion::CommandAhead,
            );
        }
        let away = self.windows_away(monitor);
        self.renderer
            .stand_by(area, &windows, &away, focused, now_ns, until_ns)
    }

    /// Keeps monitors that have hidden workspaces/columns covered with a live standby
    /// overlay while Alt+Tab / Task View is open. When the user picks a cloaked window on
    /// another workspace, Windows uncloaks it before emitting `EVENT_SYSTEM_FOREGROUND`;
    /// covering the display ahead of time hides that uncloak behind the standby overlay so
    /// the workspace slide starts cleanly without a double-exposed flash.
    pub(super) fn cover_for_switcher(&mut self, now_ns: u64) {
        if !self.controller.backend().previews_open() {
            return;
        }
        self.cover_displays_with_away(now_ns);
    }

    fn cover_displays_with_away(&mut self, now_ns: u64) {
        if self.controller.model().is_paused()
            || !self.config.motion.uses_compositor_slides()
            || self.overview.is_shown()
            || self.controller.model().dragging_window().is_some()
            || self.edge_drag.is_some()
            || self.controller.has_active_previews()
        {
            return;
        }
        let mut covered_any = false;
        let monitor_count = self.controller.model().monitor_count();
        for monitor in 0..monitor_count {
            if self.windows_away(monitor).is_empty() {
                continue;
            }
            if self.cover_display_until(monitor, now_ns, SWITCHER_COVER_NS) {
                covered_any = true;
            }
        }
        if covered_any {
            self.controller.backend_mut().hide_border_overlays();
        }
    }

    /// Returns and clears any early Tier 1 terminal ancestor captured at `window_created`.
    pub(super) fn take_early_swallow(&mut self, hwnd: isize) -> Option<WindowId> {
        self.openings
            .windows
            .get_mut(&hwnd)
            .and_then(|opening| opening.early_swallow.take())
    }

    /// A window has shown up. Returns where it was before it got its tile, if that was a
    /// mistake.
    pub(super) fn opening_shows(&mut self, win: &DiscoveredWindow, now_ns: u64) -> Option<Rect> {
        let hwnd = win.fingerprint.hwnd;
        let opening = self.openings.windows.get(&hwnd)?;
        if opening.fingerprint != win.fingerprint {
            self.openings.windows.remove(&hwnd);
            return None;
        }
        if opening.still
            && let Some(area) = opening
                .monitor
                .and_then(|m| Some(self.controller.model().monitor_spec(m)?.work_rect))
        {
            let until_ns = now_ns.saturating_add(TAKE_OVER_NS);
            self.renderer.extend_stand_by(area, until_ns);
        }
        let place = opening.own_place(win.rect)?;
        let is_paused = self.controller.model().is_paused();
        let action = self.rules.evaluate(&win.identity);
        let belongs = matches!(
            action,
            WindowRuleAction::Tile
                | WindowRuleAction::Route { .. }
                | WindowRuleAction::RouteTags { .. }
        );
        if belongs && !is_paused {
            return None;
        }
        if !belongs {
            self.openings.odd.insert(app_of(win));
        }
        let backend = self.controller.backend_mut();
        let _ = backend.set_bounds(win.fingerprint, place);
        Some(place)
    }

    /// A window has shown up that is not one of its own, like a dialog. Some of them get their
    /// owner only after they were made.
    pub(super) fn opening_has_owner(&mut self, hwnd: isize) {
        let backend = self.controller.backend_mut();
        let is_dialog = |opening: &Opening| {
            backend.is_revealed(opening.fingerprint) && backend.describe_window(hwnd).is_none()
        };
        if !self.openings.windows.get(&hwnd).is_some_and(is_dialog) {
            return;
        }
        let Some(opening) = self.openings.windows.remove(&hwnd) else {
            return;
        };
        if opening.still {
            Win32Backend::allow_transitions(hwnd, true);
        }
        let now = backend.extended_frame_bounds(hwnd);
        if let Some(place) = now.and_then(|now| opening.own_place(now)) {
            let _ = backend.set_bounds(opening.fingerprint, place);
            self.openings.odd.insert(opening.app);
        }
    }

    /// Whether a window that shows up is as large as the tile that it got before. If that
    /// fills the display, the window does it only for this reason.
    pub(super) fn fills_its_tile(&self, win: &DiscoveredWindow) -> bool {
        let opening = self.openings.windows.get(&win.fingerprint.hwnd);
        opening
            .filter(|o| o.fingerprint == win.fingerprint)
            .and_then(|o| o.moved)
            .is_some_and(|(_, tile)| win.rect == tile)
    }

    /// Runs the command that opens a window, with what is known about it already.
    pub(super) fn open_window(&mut self, hwnd: isize, command: ManagerCommand, now_ns: u64) {
        let (window, monitor) = match command {
            ManagerCommand::OpenWindow {
                window, monitor, ..
            } => (window, monitor),
            ManagerCommand::OpenSwallowing {
                terminal, window, ..
            } => (
                window,
                self.controller.model().window(terminal).map(|w| w.monitor),
            ),
            ManagerCommand::RouteWindow {
                window, monitor, ..
            }
            | ManagerCommand::RouteWindowTags {
                window, monitor, ..
            } => (window, Some(monitor)),
            _ => return,
        };
        let mut known = None;
        if let Some(opening) = self.openings.windows.get_mut(&hwnd) {
            opening.shown = Some((window, now_ns / 1_000_000));
            // The answer is in pixels of the display where it was asked.
            let minimum = opening.minimum.take_if(|_| opening.monitor == monitor);
            if let Some(answer) = minimum {
                let size = answer.try_recv();
                // It can still come later, see `poll_openings`.
                if size == Err(TryRecvError::Empty) {
                    opening.minimum = Some(answer);
                }
                known = Some((opening.fingerprint, size.unwrap_or(None)));
            } else {
                opening.minimum = None;
            }
        }
        if let Some((fp, size)) = known {
            self.controller
                .backend_mut()
                .remember_minimum_size(fp, size);
        }
        self.execute_and_animate(command, now_ns);
        if let Some((fp, _)) = known {
            self.controller.backend_mut().forget_minimum_size(fp);
        }
    }

    /// Whatever is left to do for new windows, before and after they show up.
    pub(super) fn poll_openings(&mut self, now_ns: u64) {
        if self.openings.windows.is_empty() {
            return;
        }
        let now_ms = now_ns / 1_000_000;
        let mut answers = Vec::new();
        let is_overview = self.overview.is_shown();
        self.openings.windows.retain(|&hwnd, opening| {
            if !self
                .controller
                .backend()
                .is_window_valid(opening.fingerprint)
            {
                return false;
            }
            let Some((window, shown_ms)) = opening.shown else {
                let covered = opening
                    .monitor
                    .and_then(|m| self.controller.model().monitor_spec(m))
                    .is_some_and(|spec| is_overview || self.renderer.covers(spec.work_rect));
                // Without the overlay, the soft start of Windows is better than none.
                if opening.still && !covered {
                    Win32Backend::allow_transitions(hwnd, true);
                    self.renderer.expect_window(hwnd, true, now_ns);
                    opening.still = false;
                }
                let waits = now_ms < opening.made_ms.saturating_add(GIVE_UP_MS);
                if !waits {
                    opening.give_back(self.controller.backend_mut());
                }
                return waits;
            };
            if let Some(answer) = opening.minimum.as_ref().and_then(|a| a.try_recv().ok()) {
                opening.minimum = None;
                answers.extend(answer.map(|size| (window, opening.monitor, size)));
            }
            let open = now_ms >= shown_ms.saturating_add(OPEN_MS);
            if open && opening.still {
                Win32Backend::allow_transitions(hwnd, true);
            }
            !open
        });
        for (window, monitor, size) in answers {
            // The answer is in pixels of the display where it was asked.
            let lives_on = self.controller.model().window(window).map(|w| w.monitor);
            if lives_on == monitor {
                self.learn_minimum(window, size, now_ns);
            }
        }
    }

    /// Makes room for a window that cannot get as small as its tile.
    fn learn_minimum(&mut self, window: WindowId, size: (i32, i32), now_ns: u64) {
        let mut tiles = Vec::new();
        self.controller
            .model()
            .collect_visible_placements(&mut tiles);
        let tile = tiles.iter().find(|p| p.window == window);
        if tile.is_some_and(|p| p.rect.width < size.0 || p.rect.height < size.1) {
            self.execute_and_animate(ManagerCommand::LearnMinimum { window, size }, now_ns);
        } else {
            let _ = self.controller.model_mut().set_min_size(window, Some(size));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_session::*;
    use super::*;
    use crate::layout::Direction;

    #[test]
    fn a_new_window_gets_its_tile_and_an_overlay_before_it_shows() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let own = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let first = App::new(own);
        first.show();
        session.window_shown(first.id(), false, session.now());
        session.turn_for(1_200);
        assert_eq!(session.controller.model().all_windows().count(), 1);

        let second = App::new(own);
        session.window_created(second.id(), session.now());
        assert!(session.renderer.covers(area));
        assert!(session.openings.windows[&second.id()].still);
        let tile = second.rect();
        assert!(area.right() - tile.right() < 40 && tile.width < area.width / 2);
        assert_eq!(session.controller.model().all_windows().count(), 1);

        second.show();
        session.window_shown(second.id(), false, session.now());
        assert_eq!(session.controller.model().all_windows().count(), 2);
        assert!(session.renderer.covers(area));
        assert_eq!(second.rect(), tile);
        assert!(first.rect().right() < tile.x);
        session.turn_for(1_200);
        assert!(session.openings.windows.is_empty());
        assert!(!session.renderer.covers(area));
    }

    #[test]
    fn no_overlay_goes_above_a_game_or_a_video() {
        let (_turn, mut session) = session_beside();
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let (tile, video) = (App::normal(place), App::normal(place));
        for app in [&tile, &video] {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        session.turn_for(900);
        // The windows in front of all others, from the lowest to the highest.
        let covers = |session: &mut LiveSession, front: &[&App]| {
            for app in front {
                app.come_to_front();
            }
            let new = App::new(place);
            session.window_created(new.id(), session.now());
            let covers = session.renderer.covers(area);
            session.turn_for(500);
            assert!(!session.renderer.covers(area));
            covers
        };
        assert!(covers(&mut session, &[&video, &tile]));
        let game = App::backdrop(area);
        game.show();
        assert!(
            !covers(&mut session, &[&tile, &game]),
            "MotionWM leaves it alone"
        );
        let pinned = App::new(place);
        session.opens(&pinned);
        session.turn_for(900);
        assert!(
            !covers(&mut session, &[&tile, &game]),
            "a window that is always on top lies in front of it"
        );
        session.unmanage_window(pinned.id(), false, session.now());
        drop(pinned);
        session.turn_for(900);
        let note = App::backdrop(Rect::new(area.x, area.y, 60, 60));
        note.show();
        assert!(
            !covers(&mut session, &[&tile, &game, &note]),
            "something small lies in front of it"
        );
        assert!(
            covers(&mut session, &[&game, &tile]),
            "it lies behind a tile"
        );
        let window = session.windows.by_hwnd[&video.id()].window_id;
        let full = |active| ManagerCommand::SetNativeFullscreen { window, active };
        video.bare_at(area);
        session.execute_and_animate(full(true), session.now());
        assert!(
            !covers(&mut session, &[&tile, &video]),
            "a tile in full screen"
        );
    }

    /// Whether the tiles of a display could show up right now.
    fn is_ready(session: &LiveSession, area: Rect) -> bool {
        let ActiveRenderer::Hybrid { compositor, .. } = &session.renderer else {
            return false;
        };
        compositor.is_ready(area)
    }

    #[test]
    fn tiles_are_ready_for_a_command_until_something_changes() {
        let (_turn, mut session) = session_beside();
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let (left, right) = (App::normal(place), App::normal(place));
        for app in [&left, &right] {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        session.turn_for(900);
        left.come_to_front();
        right.come_to_front();
        let gets_ready = |session: &mut LiveSession| {
            session.get_ready(session.now());
            assert!(!session.renderer.covers(area), "nobody sees them yet");
            is_ready(session, area)
        };
        assert!(!is_ready(&session, area));
        assert!(gets_ready(&mut session));
        let note = App::backdrop(Rect::new(area.x + 20, area.y + 20, 80, 80));
        note.show();
        note.come_to_front();
        assert!(!is_ready(&session, area), "something lies above them");
        assert!(gets_ready(&mut session));
        note.move_to(Rect::new(area.x + 40, area.y + 20, 80, 80));
        assert!(!is_ready(&session, area), "it has moved");
        assert!(gets_ready(&mut session));
        drop(note);
        assert!(!is_ready(&session, area), "it has gone");
        assert!(gets_ready(&mut session));
        left.come_to_front();
        assert!(!is_ready(&session, area), "another window lies in front");
        assert!(gets_ready(&mut session));

        // Whoever thinks about the second key for longer gets new ones with the next press.
        let ActiveRenderer::Hybrid { compositor, .. } = &mut session.renderer else {
            unreachable!();
        };
        let now = session.origin.elapsed().as_nanos() as u64;
        compositor.empty_hidden_stages(now + 9_000_000_000);
        assert!(compositor.is_ready(area) && !compositor.is_leaving());
        compositor.empty_hidden_stages(now + 11_000_000_000);
        assert!(!compositor.is_ready(area));
        assert!(gets_ready(&mut session));
    }

    #[test]
    fn only_the_display_where_something_moves_shows_its_tiles() {
        let (_turn, mut session) = session_of_two();
        let area = |session: &LiveSession, monitor| {
            let spec = session.controller.model().monitor_spec(monitor);
            spec.unwrap().work_rect
        };
        let areas = [0, 1].map(|monitor| area(&session, monitor));
        let place = |area: Rect| Rect::new(area.x + 60, area.y + 100, 300, 260);
        let apps = [areas[0], areas[0], areas[1]].map(|area| App::normal(place(area)));
        for app in &apps {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        let window = session.windows.by_hwnd[&apps[0].id()].window_id;
        let model = session.controller.model_mut();
        model.focus_window(window).unwrap();
        let swap = |session: &mut LiveSession, direction| {
            let swap = ManagerCommand::SwapDirection { direction };
            session.execute_and_animate(swap, session.now());
        };
        // From here on, the user works on the first display.
        swap(&mut session, Direction::Right);
        // On a busy PC, the overlay needs longer to leave.
        assert!((0..20).any(|_| {
            session.turn_for(300);
            session.get_ready(session.now());
            areas.iter().all(|&area| is_ready(&session, area))
        }));
        swap(&mut session, Direction::Left);
        assert!(session.renderer.covers(areas[0]));
        assert!(!session.renderer.covers(areas[1]));
        assert!(is_ready(&session, areas[1]));
        session.turn_for(900);
        assert!(!areas.iter().any(|&area| session.renderer.covers(area)));
    }

    #[test]
    fn the_overlay_does_not_wait_forever_for_a_window() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let hidden = App::new(Rect::new(area.x + 200, area.y + 100, 420, 260));
        session.window_created(hidden.id(), session.now());
        assert!(session.renderer.covers(area));
        session.turn_for(500);
        assert!(!session.renderer.covers(area));
        assert!(!session.openings.windows[&hidden.id()].still);
        // It still becomes a tile whenever it shows up.
        hidden.show();
        session.window_shown(hidden.id(), false, session.now());
        assert_eq!(session.controller.model().all_windows().count(), 1);
        drop(hidden);
        session.poll_openings(session.now());
        assert!(session.openings.windows.is_empty());
    }

    #[test]
    fn a_window_that_fills_the_display_by_itself_gets_no_tile() {
        let (_turn, mut session) = session_without_gaps();
        let area = session.area();
        let game = App::without_caption(area);
        let before = game.rect();
        session.window_created(game.id(), session.now());
        assert!(session.openings.windows.is_empty() && !session.renderer.covers(area));
        assert_eq!(game.rect(), before);
        assert!(matches!(
            session.opens(&game),
            WindowMode::NativeFullscreen { .. }
        ));
    }

    #[test]
    fn a_window_that_fills_the_display_with_its_tile_is_a_tile() {
        let (_turn, mut session) = session_without_gaps();
        let area = session.area();
        let app = App::without_caption(Rect::new(area.x + 200, area.y + 100, 420, 260));
        session.window_created(app.id(), session.now());
        assert_eq!(app.rect(), area, "there is nothing next to it");
        assert_eq!(session.opens(&app), WindowMode::Tiling);
        // So the next one gets a part of its room.
        let next = App::without_caption(Rect::new(area.x + 200, area.y + 100, 420, 260));
        session.window_created(next.id(), session.now());
        assert_eq!(session.opens(&next), WindowMode::Tiling);
        assert!(app.rect().right() <= next.rect().x);
    }

    #[test]
    fn a_window_that_nobody_gets_to_see_goes_back() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let hidden = App::new(place);
        let before = hidden.rect();
        let moved = |session: &mut LiveSession| {
            session.window_created(hidden.id(), session.now());
            assert_ne!(hidden.rect(), before);
        };
        moved(&mut session);
        let later =
            |ms: u64| session.openings.windows[&hidden.id()].made_ms * 1_000_000 + ms * 1_000_000;
        let (almost, over) = (later(GIVE_UP_MS - 1), later(GIVE_UP_MS));
        session.poll_openings(almost);
        assert_ne!(hidden.rect(), before);
        session.poll_openings(over);
        assert_eq!(hidden.rect(), before, "its app has other plans");

        moved(&mut session);
        session.openings.release(session.controller.backend_mut());
        assert_eq!(hidden.rect(), before, "the session ends");

        // It has gone somewhere else since.
        moved(&mut session);
        let own = Rect::new(place.x + 30, place.y, 500, 200);
        let fingerprint = session.openings.windows[&hidden.id()].fingerprint;
        let backend = session.controller.backend_mut();
        backend.set_bounds(fingerprint, own).unwrap();
        session.openings.release(session.controller.backend_mut());
        assert_eq!(hidden.rect(), own);
    }

    #[test]
    fn a_window_that_shows_up_during_a_pause_opens_where_its_app_wants() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let app = App::new(place);
        let before = app.rect();
        session.window_created(app.id(), session.now());
        assert_ne!(app.rect(), before);
        session.execute_and_animate(ManagerCommand::TogglePause, session.now());
        app.show();
        session.window_shown(app.id(), false, session.now());
        assert_eq!(app.rect(), before);
        // That does not make it one that never belongs into a tile.
        assert!(session.openings.odd.is_empty());
    }

    #[test]
    fn how_small_a_window_can_get_only_counts_on_the_display_where_it_was_asked() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let app = App::new(Rect::new(area.x + 200, area.y + 100, 420, 260));
        session.window_created(app.id(), session.now());
        assert_eq!(session.opens(&app), WindowMode::Tiling);
        let id = session.windows.by_hwnd[&app.id()].window_id;
        let mut answer = |monitor, size| {
            let (tx, rx) = mpsc::channel();
            tx.send(Some(size)).unwrap();
            let opening = session.openings.windows.get_mut(&app.id()).unwrap();
            (opening.monitor, opening.minimum) = (Some(monitor), Some(rx));
            session.poll_openings(session.now());
            session.controller.model().window(id).unwrap().min_size
        };
        assert_eq!(answer(0, (300, 200)), Some((300, 200)));
        assert_eq!(answer(1, (500, 400)), Some((300, 200)));
    }

    /// A key that resizes tiles was down, and the app has not painted the last size yet.
    #[test]
    fn a_window_that_leaves_its_tile_does_not_get_the_size_it_waits_for() {
        let leaves: [fn(WindowId) -> ManagerCommand; 2] = [
            |window| ManagerCommand::MinimizeWindow { window },
            |window| ManagerCommand::CloseWindow {
                window: Some(window),
            },
        ];
        for leaves in leaves {
            let (_turn, mut session) = session("tile");
            let area = session.area();
            let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
            let apps = [App::new(place), App::new(place)];
            for app in &apps {
                session.opens(app);
            }
            session.turn_for(400);
            let ids = apps
                .each_ref()
                .map(|app| session.windows.by_hwnd[&app.id()].window_id);
            let before = apps.each_ref().map(App::rect);
            session.controller.let_paint(ids.to_vec());
            let wider = ManagerCommand::Resize {
                axis: crate::layout::ResizeAxis::Width,
                delta_percent: 10,
            };
            let now = session.now();
            session.controller.execute_command(wider, now).unwrap();
            assert_eq!(session.controller.waiting_windows().len(), 2);
            assert_eq!(apps.each_ref().map(App::rect), before);
            session.execute_and_animate(leaves(ids[1]), session.now());
            assert_eq!(apps[1].rect(), before[1], "nobody has asked it to change");
            assert!(apps[0].rect().width > before[0].width + before[1].width);
        }
    }

    #[test]
    fn a_window_that_turns_out_to_be_no_tile_goes_back() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let first = App::new(place);
        let before = first.rect();
        session.window_created(first.id(), session.now());
        assert_ne!(first.rect(), before);
        // By now, its title has told what it is.
        session.rules = rules("ignore");
        first.show();
        session.window_shown(first.id(), false, session.now());
        assert_eq!(first.rect(), before);
        assert_eq!(session.controller.model().all_windows().count(), 0);
        // The next one of this app keeps its place from the beginning.
        session.rules = rules("tile");
        let second = App::new(place);
        session.window_created(second.id(), session.now());
        assert_eq!(second.rect(), before);
    }

    #[test]
    fn a_dialog_that_gets_its_owner_late_opens_in_its_own_size() {
        for is_centered in [false, true] {
            let (_turn, mut session) = session("tile");
            let area = session.area();
            let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
            let (main, dialog) = (App::new(area), App::new(place));
            let before = dialog.rect();
            session.window_created(dialog.id(), session.now());
            let tile = dialog.rect();
            assert!(tile.width > before.width && tile.height > before.height);
            dialog.belongs_to(&main);
            if is_centered {
                let fingerprint = session.openings.windows[&dialog.id()].fingerprint;
                let moved = Rect::new(tile.x + 60, tile.y - 20, tile.width, tile.height);
                let backend = session.controller.backend_mut();
                backend.set_bounds(fingerprint, moved).unwrap();
            }
            dialog.show();
            session.window_shown(dialog.id(), false, session.now());
            let now = dialog.rect();
            assert_eq!((now.width, now.height), (before.width, before.height));
            let middle = |r: Rect| (r.x + r.width / 2, r.y + r.height / 2);
            let expected = match is_centered {
                true => (middle(tile).0 + 60, middle(tile).1 - 20),
                false => middle(before),
            };
            assert_eq!(middle(now), expected);
            assert_eq!(session.controller.model().all_windows().count(), 0);
            assert!(session.openings.windows.is_empty());
            // The next one of this app keeps its place from the beginning.
            let next = App::new(place);
            session.window_created(next.id(), session.now());
            assert_eq!(next.rect(), before);
        }
    }

    #[test]
    fn winui3_windows_defer_pre_show_opening_until_shown() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SW_SHOWNOACTIVATE,
            ShowWindow, WNDCLASSW, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        assert!(is_deferred_opening_class("WinUIDesktopWin32WindowClass"));
        assert!(is_deferred_opening_class("winuidesktopwin32windowclass"));
        assert!(!is_deferred_opening_class("Chrome_WidgetWin_1"));

        let (_turn, mut session) = session("tile");
        let area = session.area();
        let own = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let first = App::new(own);
        first.show();
        session.window_shown(first.id(), false, session.now());
        session.turn_for(1_200);
        let rule_toml = "[[rules]]\nname = \"winui-test\"\nclass_equals = \"WinUIDesktopWin32WindowClass\"\naction = \"tile\"\n";
        let extra = MotionConfig::from_toml_str(rule_toml).unwrap();
        session.rules = RuleEngine::with_builtin_defaults(extra.rules.clone()).unwrap();

        unsafe extern "system" fn test_wnd_proc(
            hwnd: windows::Win32::Foundation::HWND,
            msg: u32,
            wp: windows::Win32::Foundation::WPARAM,
            lp: windows::Win32::Foundation::LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let class = w!("WinUIDesktopWin32WindowClass");
        let instance: windows::Win32::Foundation::HINSTANCE =
            unsafe { GetModuleHandleW(None) }.unwrap().into();
        let _ = unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(test_wnd_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            })
        };
        let hwnd = unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("Apple Music"),
                WS_OVERLAPPEDWINDOW,
                own.x,
                own.y,
                own.width,
                own.height,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .unwrap();
        let raw = hwnd.0 as isize;
        let before = Win32Backend::raw_window_rect(raw).unwrap();

        // Pre-show EVENT_OBJECT_CREATE must not touch bounds, cover the display, or track opening.
        session.window_created(raw, session.now());
        assert!(!session.openings.windows.contains_key(&raw));
        assert!(!session.renderer.covers(area));
        assert_eq!(Win32Backend::raw_window_rect(raw), Some(before));

        // Once shown, the window is managed and tiled normally.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        session.window_shown(raw, false, session.now());
        assert_eq!(session.controller.model().all_windows().count(), 2);
        session.turn_for(1_200);

        session.unmanage_window(raw, false, session.now());
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn switcher_cover_only_covers_displays_with_hidden_windows() {
        let (_turn, mut session) = session("tile");
        let area = session.area();
        let place = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let first = App::new(place);
        first.show();
        session.window_shown(first.id(), false, session.now());
        session.turn_for(1_200);

        // No hidden workspaces or off-screen columns -> switcher cover leaves display uncovered.
        session.cover_displays_with_away(session.now());
        assert!(!session.renderer.covers(area));

        // Switch to workspace 2 so `first` becomes an away window on workspace 1, open `second`.
        assert!(session.execute_and_animate(
            ManagerCommand::SwitchWorkspace {
                monitor: None,
                workspace: 2,
            },
            session.now(),
        ));
        session.turn_for(1_200);
        let second = App::new(place);
        second.show();
        session.window_shown(second.id(), false, session.now());
        session.turn_for(1_200);

        // Now workspace 1 has a hidden window -> switcher cover raises standby overlay.
        session.cover_displays_with_away(session.now());
        assert!(session.renderer.covers(area));

        // Once the grace window expires without a workspace switch, the overlay retires cleanly.
        session.turn_for(500);
        assert!(!session.renderer.covers(area));
    }

    #[test]
    fn own_place_preserves_center_across_even_and_odd_sizes() {
        let middle = |r: Rect| (r.x + r.width / 2, r.y + r.height / 2);
        // Includes the 100% DPI 1080p case where DWM's 7px bottom frame makes a 260px dialog
        // 253px tall (odd) inside an even-height tile.
        let cases = [
            (Rect::new(280, 592, 406, 253), Rect::new(88, 500, 884, 544)),
            (Rect::new(280, 592, 405, 254), Rect::new(88, 500, 884, 544)),
            (Rect::new(280, 592, 405, 253), Rect::new(88, 500, 885, 545)),
            (Rect::new(280, 592, 406, 254), Rect::new(88, 500, 885, 545)),
            (Rect::new(280, 592, 406, 254), Rect::new(88, 500, 884, 544)),
        ];
        for (from, tile) in cases {
            let opening = Opening {
                fingerprint: HandleFingerprint { hwnd: 1, pid: 1 },
                app: (String::new(), String::new()),
                made_ms: 0,
                shown: None,
                moved: Some((from, tile)),
                monitor: Some(0),
                minimum: None,
                early_swallow: None,
                still: false,
            };
            let moved = Rect::new(tile.x + 60, tile.y - 20, tile.width, tile.height);
            let restored = opening.own_place(moved).unwrap();
            assert_eq!((restored.width, restored.height), (from.width, from.height));
            assert_eq!(middle(restored), middle(moved));
        }
    }
}

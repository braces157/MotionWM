//! Keeps floating windows above the tiles, also when the user clicks on a tile.
//!
//! Windows has them always on top, below a bar, a menu or a video in the corner. Once the user
//! brings a window to the front that MotionWM leaves alone, like a game, or an app in full
//! screen, they lie below that one. A dialog of a tile joins them, or they would hide it.

use super::*;
use crate::win32::order::{FloatLayer, WindowOrder};

/// Each app moves its own windows, so nobody knows when they have arrived.
const LOOK_AGAIN_MS: u64 = 40;
const LOOKS: u8 = 4;

#[derive(Default)]
pub(super) struct Floats {
    /// Where they belong on each display.
    layers: Vec<(Rect, FloatLayer)>,
    /// Dialogs of tiles that have joined them.
    dialogs: Vec<HandleFingerprint>,
    /// When to look at the order of the windows, and how often if some have to move.
    due: Option<(u64, u8)>,
}

/// What a normal window is for the floating ones.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Kind {
    /// One of them, or its dialog.
    Float,
    Tile,
    DialogOfTile,
    /// They have to make way for it, or for the window that it belongs to.
    Stranger(isize),
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Place {
    AboveTiles,
    Below(isize),
}

/// Where the floating windows of a display belong. `active` is the window there that the user
/// works in, if it is a normal one.
fn place(active: Option<Kind>, are_lifted: bool, front: impl FnOnce() -> Option<Kind>) -> Place {
    // Someone who works on another display does not want them above a game on this one.
    let decides = if active.is_none() && !are_lifted {
        front()
    } else {
        active
    };
    match decides {
        Some(Kind::Stranger(window)) => Place::Below(window),
        _ => Place::AboveTiles,
    }
}

impl Floats {
    fn wait_ms(&self, now_ms: u64, limit: u32) -> u32 {
        self.due.map_or(limit, |(at, _)| {
            at.saturating_sub(now_ms).min(u64::from(limit)) as u32
        })
    }

    fn layer(&mut self, area: Rect) -> Option<&FloatLayer> {
        if !self.layers.iter().any(|(at, _)| *at == area) {
            self.layers.push((area, FloatLayer::new(area)?));
        }
        let mut layers = self.layers.iter();
        layers.find(|(at, _)| *at == area).map(|(_, layer)| layer)
    }
}

impl LiveSession {
    /// The order of the windows may be another one now.
    pub(super) fn check_floats(&mut self, now_ms: u64) {
        self.floats.due = Some((now_ms, LOOKS));
    }

    /// The overlay and the overview show all windows in the right order. They get there once
    /// that is gone, because each one lies above everything else for a moment.
    fn are_floats_covered(&self) -> bool {
        self.renderer.is_visible() || self.overview.is_in_use()
    }

    /// How long the main loop can sleep until it has to look after them.
    pub(super) fn float_wait_ms(&self, now_ms: u64, limit: u32) -> u32 {
        if self.are_floats_covered() {
            limit
        } else {
            self.floats.wait_ms(now_ms, limit)
        }
    }

    pub(super) fn keep_floats_on_top(&mut self, now_ms: u64) {
        let is_covered = self.are_floats_covered();
        let due = self.floats.due.filter(|&(at, _)| now_ms >= at);
        let Some((_, looks)) = due.filter(|_| !is_covered) else {
            return;
        };
        let moved = self.arrange_floats(self.controller.backend().foreground_hwnd());
        self.floats.due = (moved && looks > 1).then_some((now_ms + LOOK_AGAIN_MS, looks - 1));
    }

    /// Returns whether a window had to move.
    fn arrange_floats(&mut self, foreground: Option<isize>) -> bool {
        let model = self.controller.model();
        let mut floats: Vec<(usize, HandleFingerprint)> = model
            .all_windows()
            .filter(|w| model.is_on_top(w.id) && !model.is_paused())
            .filter_map(|w| Some((w.monitor, w.handle?)))
            .filter(|(_, fp)| self.controller.backend().is_window_valid(*fp))
            .collect();
        let areas: Vec<Rect> = (0..model.monitor_count())
            .filter_map(|i| model.monitor_spec(i).map(|spec| spec.monitor_rect))
            .collect();
        self.floats.layers.retain(|(at, _)| areas.contains(at));
        let mut moved = false;
        for (monitor, &area) in areas.iter().enumerate() {
            moved |= self.arrange_display(&mut floats, foreground, monitor, area);
        }
        // What does not float any more, and dialogs without a floating window below them.
        let wanted = |fp: &HandleFingerprint| floats.iter().any(|(_, float)| float == fp);
        self.floats.dialogs.retain(|fp| wanted(fp));
        let backend = self.controller.backend_mut();
        for fp in backend.lifted().into_iter().filter(|fp| !wanted(fp)) {
            backend.put_back(fp);
            moved = true;
        }
        moved
    }

    /// Dialogs that have joined the `floats` are part of them afterwards.
    fn arrange_display(
        &mut self,
        floats: &mut Vec<(usize, HandleFingerprint)>,
        foreground: Option<isize>,
        monitor: usize,
        area: Rect,
    ) -> bool {
        let here = |&&(at, _): &&(usize, HandleFingerprint)| at == monitor;
        let here: Vec<_> = floats.iter().filter(here).map(|&(_, fp)| fp).collect();
        let backend = self.controller.backend();
        let (mut seen, mut hidden): (Vec<_>, Vec<_>) =
            here.into_iter().partition(|&fp| backend.is_revealed(fp));
        if seen.is_empty() && hidden.is_empty() {
            return false;
        }
        let mut order = WindowOrder::now();
        let handles: Vec<_> = seen.iter().map(|fp| fp.hwnd).collect();
        let kind = |hwnd| self.kind(hwnd, &handles, area);
        let is_normal =
            |h: &isize| !Win32Backend::is_topmost(*h) && Win32Backend::is_seen(*h, area);
        let active = foreground.filter(is_normal).map(|h| (h, kind(h)));
        let are_lifted = handles.iter().all(|&h| Win32Backend::is_topmost(h));
        let place = place(active.map(|(_, kind)| kind), are_lifted, || {
            order.front(area, &handles).map(kind)
        });

        // A dialog that is new, and those that have joined before.
        let rect_of = Win32Backend::raw_window_rect;
        let lies_on_one = |h: isize| {
            let rect = rect_of(h);
            let mut below = handles.iter().filter_map(|&float| rect_of(float));
            rect.is_some_and(|r| below.any(|float| float.overlaps(r)))
        };
        let joins = active
            .filter(|&(h, kind)| kind == Kind::DialogOfTile && lies_on_one(h))
            .and_then(|(hwnd, _)| {
                let pid = Win32Backend::current_pid(hwnd)?;
                Some(HandleFingerprint { hwnd, pid })
            })
            .filter(|fp| !self.floats.dialogs.contains(fp));
        let stays = |fp: &HandleFingerprint| {
            backend.is_window_valid(*fp)
                && Win32Backend::is_seen(fp.hwnd, area)
                && !handles.is_empty()
                // It always lies above its own app.
                && place != Place::Below(Win32Backend::root_owner(fp.hwnd))
        };
        let dialogs = self.floats.dialogs.iter().copied().chain(joins);
        let dialogs: Vec<_> = dialogs.filter(stays).collect();
        seen.extend(&dialogs);
        floats.extend(dialogs.into_iter().map(|fp| (monitor, fp)));
        self.floats.dialogs.extend(joins);

        order.sort(&mut hidden, |fp| fp.hwnd);
        order.sort(&mut seen, |fp| fp.hwnd);
        let owner = foreground.map(Win32Backend::root_owner);
        let used = |fp: &HandleFingerprint| Some(fp.hwnd) == foreground || Some(fp.hwnd) == owner;
        seen.sort_by_key(used);
        let mut moved = false;
        if let Place::Below(cover) = place {
            let handles: Vec<_> = seen.iter().map(|fp| fp.hwnd).collect();
            let misplaced = order.misplaced(&handles, cover, false).len();
            let places = order.same_place(cover, area);
            for &fp in &seen[seen.len() - misplaced..] {
                moved |= self.controller.backend_mut().sink(fp, &places);
            }
            seen.clear();
        }
        // The hidden ones are ready when their workspace comes back.
        let lift: Vec<_> = hidden.into_iter().chain(seen).collect();
        let handles: Vec<_> = lift.iter().map(|fp| fp.hwnd).collect();
        if let Some(layer) = self.floats.layer(area) {
            let (above, misplaced) = layer.arrange(&mut order, &handles, area);
            for &fp in &lift[lift.len() - misplaced.len()..] {
                moved |= self.controller.backend_mut().lift(fp, above);
            }
        }
        moved
    }

    fn kind(&self, hwnd: isize, floats: &[isize], area: Rect) -> Kind {
        let owner = Win32Backend::root_owner(hwnd);
        if floats.contains(&owner) {
            return Kind::Float;
        }
        let tile = self.windows.by_hwnd.get(&owner);
        match tile.and_then(|meta| self.controller.model().window(meta.window_id)) {
            Some(w) if matches!(w.mode, WindowMode::NativeFullscreen { .. }) => {
                Kind::Stranger(owner)
            }
            Some(_) if owner == hwnd => Kind::Tile,
            Some(_) => Kind::DialogOfTile,
            // Some apps hide the window that all of their others belong to.
            None if Win32Backend::is_seen(owner, area) => Kind::Stranger(owner),
            None => Kind::Stranger(hwnd),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_session::*;
    use super::*;

    /// Two tiles and a floating window above both of them.
    fn desk(test: i32) -> (LiveSession, [App; 3]) {
        let mut session = far_session(test);
        let area = session.area();
        let apps = [(); 3].map(|()| App::normal(Rect::new(area.x, area.y, 420, 260)));
        for app in &apps {
            assert_eq!(session.opens(app), WindowMode::Tiling);
        }
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        (session, apps)
    }

    /// From top to bottom.
    fn pile<const N: usize>(apps: [&App; N]) -> [isize; N] {
        let mut order = apps.map(App::id);
        WindowOrder::now().sort(&mut order, |&h| h);
        order.reverse();
        order
    }

    fn is_on_top(app: &App) -> bool {
        Win32Backend::is_topmost(app.id())
    }

    #[test]
    fn a_floating_window_stays_above_the_tiles() {
        let (mut session, [left, right, float]) = desk(0);
        let [l, r, f] = [&left, &right, &float].map(App::id);
        assert!(session.arrange_floats(Some(f)));
        assert!(!session.arrange_floats(Some(f)), "it is there already");
        for tile in [&left, &right, &left] {
            tile.raise();
            assert!(!session.arrange_floats(Some(tile.id())));
            assert_eq!(pile([&left, &right, &float])[..2], [f, tile.id()]);
        }
        // The next look at the styles leaves it there.
        let meta = &session.windows.by_hwnd[&f];
        decorate(&mut session.controller, meta, None, &session.config);
        assert!(is_on_top(&float));

        // It becomes a tile again.
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        assert!(!is_on_top(&float));
        right.raise();
        assert!(!session.arrange_floats(Some(r)));
        assert_eq!(pile([&right, &float]), [r, f]);

        // During a pause, nobody moves anything, so it must not cover a game.
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        assert!(session.arrange_floats(Some(l)) && is_on_top(&float));
        session.execute_and_animate(ManagerCommand::TogglePause, session.now());
        assert!(session.arrange_floats(Some(l)) && !is_on_top(&float));
        session.execute_and_animate(ManagerCommand::TogglePause, session.now());
        assert!(session.arrange_floats(Some(l)) && is_on_top(&float));
        drop(session);
        assert!(!is_on_top(&float), "the session has ended");
    }

    #[test]
    fn a_floating_window_makes_way_for_a_game_and_for_full_screen() {
        let (mut session, [left, right, float]) = desk(1);
        let [l, f] = [&left, &float].map(App::id);
        assert!(session.arrange_floats(Some(f)));
        let game = App::normal(session.area());
        game.show();
        game.raise();
        let g = game.id();
        assert_eq!(pile([&game, &float]), [f, g]);
        assert!(session.arrange_floats(Some(g)));
        assert_eq!(pile([&game, &float, &left])[..2], [g, f]);
        assert!(!is_on_top(&float));
        // The user goes on to another display, and then to the floating window.
        assert!(!session.arrange_floats(None));
        assert_eq!(pile([&game, &float]), [g, f]);
        float.raise();
        assert!(session.arrange_floats(Some(f)) && is_on_top(&float));
        assert!(!session.arrange_floats(None) && is_on_top(&float));
        // Back to the game, which ends.
        assert!(session.arrange_floats(Some(g)) && !is_on_top(&float));
        drop(game);
        assert!(session.arrange_floats(None) && is_on_top(&float));

        let window = session.windows.by_hwnd[&l].window_id;
        let full = |active| ManagerCommand::SetNativeFullscreen { window, active };
        session.execute_and_animate(full(true), session.now());
        left.raise();
        assert!(session.arrange_floats(Some(l)));
        assert_eq!(pile([&left, &right, &float])[..2], [l, f]);
        session.execute_and_animate(full(false), session.now());
        assert!(session.arrange_floats(Some(l)));
        assert_eq!(pile([&left, &right, &float])[..2], [f, l]);
    }

    #[test]
    fn a_dialog_of_a_tile_opens_above_a_floating_window() {
        let (mut session, [left, right, float]) = desk(2);
        let [l, r, f] = [&left, &right, &float].map(App::id);
        assert!(session.arrange_floats(Some(f)));
        let dialog = App::normal(float.rect());
        dialog.belongs_to(&left);
        dialog.show();
        dialog.raise();
        let d = dialog.id();
        assert_eq!(pile([&dialog, &float]), [f, d]);
        assert!(session.arrange_floats(Some(d)));
        assert_eq!(pile([&dialog, &float, &left]), [d, f, l]);
        assert!(!session.arrange_floats(Some(d)) && is_on_top(&dialog));
        // The last one that the user clicks on lies above the others.
        float.raise();
        session.arrange_floats(Some(f));
        assert_eq!(pile([&dialog, &float]), [f, d]);
        right.raise();
        assert!(!session.arrange_floats(Some(r)));
        assert_eq!(pile([&dialog, &float, &right]), [f, d, r]);

        // Nothing floats any more, so it is a dialog like all others.
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        assert!(session.arrange_floats(Some(f)) && !is_on_top(&dialog));
        assert!(session.floats.dialogs.is_empty());

        // One that lies beside the floating window stays as it is.
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        session.arrange_floats(Some(f));
        let area = session.area();
        let beside = App::normal(Rect::new(area.x, area.y, 100, 60));
        beside.belongs_to(&left);
        beside.show();
        assert!(!beside.rect().overlaps(float.rect()));
        assert!(!session.arrange_floats(Some(beside.id())) && !is_on_top(&beside));
    }

    #[test]
    fn floating_windows_make_way_only_for_what_the_user_brings_to_the_front() {
        let game = Some(Kind::Stranger(7));
        let elsewhere = |are_lifted, front| place(None, are_lifted, || front);
        for active in [Kind::Float, Kind::Tile, Kind::DialogOfTile] {
            // Even if a game is still open below it.
            assert_eq!(place(Some(active), false, || game), Place::AboveTiles);
        }
        assert_eq!(place(game, true, || None), Place::Below(7));
        assert_eq!(place(game, false, || Some(Kind::Tile)), Place::Below(7));
        // The user goes on to another display and leaves the game open, or a floating window
        // above it.
        assert_eq!(elsewhere(false, game), Place::Below(7));
        assert_eq!(elsewhere(true, game), Place::AboveTiles);
        assert_eq!(elsewhere(false, Some(Kind::Tile)), Place::AboveTiles);
        assert_eq!(elsewhere(false, None), Place::AboveTiles);
    }

    #[test]
    fn switching_focus_between_floating_windows_raises_the_target() {
        let mut session = far_session(3);
        let area = session.area();
        let tile = App::normal(Rect::new(area.x, area.y, 420, 260));
        let first = App::normal(Rect::new(area.x + 20, area.y + 20, 300, 200));
        let second = App::normal(Rect::new(area.x + 20, area.y + 20, 300, 200));
        first.takes_clicks();
        second.takes_clicks();
        assert_eq!(session.opens(&tile), WindowMode::Tiling);
        assert_eq!(session.opens(&first), WindowMode::Tiling);
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        assert_eq!(session.opens(&second), WindowMode::Tiling);
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());

        let [t, f1, f2] = [&tile, &first, &second].map(App::id);
        let w1 = session.windows.by_hwnd[&f1].window_id;
        let w2 = session.windows.by_hwnd[&f2].window_id;

        // Fixture setup: model focus starts on second (most recently opened), lifted above first.
        assert_eq!(session.controller.model().focused_window(), Some(w2));
        assert!(session.arrange_floats(Some(f2)));
        assert_eq!(pile([&tile, &first, &second]), [f2, f1, t]);
        session.floats.due = None;

        // CycleFloating switches w2 -> w1, activates native foreground, schedules float maintenance,
        // and keep_floats_on_top raises f1 above f2 through the production path.
        let now = session.now();
        session.execute_and_animate(ManagerCommand::CycleFloating { reverse: false }, now);
        assert_eq!(session.controller.model().focused_window(), Some(w1));
        assert!(session.floats.due.is_some());
        if session.controller.backend().foreground_hwnd() != Some(f1) {
            let _ = session.controller.request_focus(w1, now / 1_000_000);
        }
        assert_eq!(session.controller.backend().foreground_hwnd(), Some(f1));
        session.keep_floats_on_top(now / 1_000_000);
        assert_eq!(pile([&tile, &first, &second]), [f1, f2, t]);
        assert!(is_on_top(&first) && is_on_top(&second));

        // Directional focus between co-centered floats switches w1 -> w2 and raises f2 via keep_floats_on_top.
        session.floats.due = None;
        let now = session.now();
        session.execute_and_animate(
            ManagerCommand::FocusDirection {
                direction: crate::layout::Direction::Right,
            },
            now,
        );
        assert_eq!(session.controller.model().focused_window(), Some(w2));
        assert!(session.floats.due.is_some());
        if session.controller.backend().foreground_hwnd() != Some(f2) {
            let _ = session.controller.request_focus(w2, now / 1_000_000);
        }
        assert_eq!(session.controller.backend().foreground_hwnd(), Some(f2));
        session.keep_floats_on_top(now / 1_000_000);
        assert_eq!(pile([&tile, &first, &second]), [f2, f1, t]);
    }

    #[test]
    fn live_win32_pinned_scratchpad_and_special_workspace_round_trip() {
        let mut config = MotionConfig::default();
        config.layout.style = crate::config::LayoutStyle::Niri;
        config.motion.enabled = false;
        let mut session = far_session_with(4, config, 1);
        let area = session.area();
        let app1 = App::normal(Rect::new(area.x, area.y, 420, 260));
        let app2 = App::normal(Rect::new(area.x + 20, area.y + 20, 420, 260));

        assert_eq!(session.opens(&app1), WindowMode::Tiling);
        assert_eq!(session.opens(&app2), WindowMode::Tiling);
        let fp1 = session.windows.by_hwnd[&app1.id()].fingerprint;
        let fp2 = session.windows.by_hwnd[&app2.id()].fingerprint;
        let w2 = session.windows.by_hwnd[&app2.id()].window_id;

        // 1. Pin w2 -> floats & sticks across Win+Down in Niri -> unpin returns to tiling.
        session.execute_and_animate(ManagerCommand::TogglePin, session.now());
        assert!(session.controller.model().is_pinned(w2));
        assert!(session.controller.backend().is_revealed(fp2));
        session.execute_and_animate(
            ManagerCommand::FocusDirection {
                direction: crate::layout::Direction::Down,
            },
            session.now(),
        );
        assert_eq!(session.controller.model().active_workspace(0), Some(2));
        assert!(session.controller.backend().is_revealed(fp2));
        assert!(!session.controller.backend().is_revealed(fp1));
        assert_eq!(session.controller.model().focused_window(), Some(w2));

        session.execute_and_animate(ManagerCommand::TogglePin, session.now());
        assert!(!session.controller.model().is_pinned(w2));
        assert_eq!(
            session.controller.model().window(w2).unwrap().mode,
            WindowMode::Tiling
        );
        assert!(session.controller.backend().is_revealed(fp2));

        // 2. Move w2 to unnamed scratchpad -> hides with switcher hide -> toggle reveals immediately.
        session.execute_and_animate(ManagerCommand::MoveToScratchpad, session.now());
        assert!(!session.controller.backend().is_revealed(fp2));
        assert!(session.controller.backend().is_hidden_from_switcher(fp2));
        assert!(!session.controller.should_unmanage_hidden(fp2));

        session.execute_and_animate(
            ManagerCommand::ToggleScratchpad { slot: None },
            session.now(),
        );
        assert!(session.controller.backend().is_revealed(fp2));
        assert!(!session.controller.backend().is_hidden_from_switcher(fp2));
        assert_eq!(session.controller.model().focused_window(), Some(w2));

        // Toggle again hides back to scratchpad; re-tiling via ToggleFloating clears unnamed_shown.
        session.execute_and_animate(
            ManagerCommand::ToggleScratchpad { slot: None },
            session.now(),
        );
        assert!(!session.controller.backend().is_revealed(fp2));
        session.execute_and_animate(
            ManagerCommand::ToggleScratchpad { slot: None },
            session.now(),
        );
        assert!(session.controller.backend().is_revealed(fp2));
        session.execute_and_animate(ManagerCommand::ToggleFloating, session.now());
        assert_eq!(
            session.controller.model().window(w2).unwrap().mode,
            WindowMode::Tiling
        );
        assert_eq!(session.controller.model().unnamed_scratchpad_count(), 0);

        // 3. Special workspace: move hides while closed, toggle reveals, toggle again hides.
        session.execute_and_animate(ManagerCommand::MoveToSpecialWorkspace, session.now());
        assert!(!session.controller.backend().is_revealed(fp2));
        assert!(session.controller.backend().is_hidden_from_switcher(fp2));
        session.execute_and_animate(ManagerCommand::ToggleSpecialWorkspace, session.now());
        assert!(session.controller.backend().is_revealed(fp2));
        assert!(!session.controller.backend().is_hidden_from_switcher(fp2));
        session.execute_and_animate(ManagerCommand::ToggleSpecialWorkspace, session.now());
        assert!(!session.controller.backend().is_revealed(fp2));
    }

    #[test]
    fn live_win32_hybrid_motion_pinned_and_scratchpad_round_trip() {
        let mut config = MotionConfig::default();
        config.layout.style = crate::config::LayoutStyle::Niri;
        config.motion.enabled = true;
        config.motion.compositor_slides = true;
        let mut session = far_session_with(5, config, 1);
        let area = session.area();
        let app1 = App::normal(Rect::new(area.x, area.y, 420, 260));
        let app2 = App::normal(Rect::new(area.x + 20, area.y + 20, 420, 260));

        assert_eq!(session.opens(&app1), WindowMode::Tiling);
        assert_eq!(session.opens(&app2), WindowMode::Tiling);
        let fp1 = session.windows.by_hwnd[&app1.id()].fingerprint;
        let fp2 = session.windows.by_hwnd[&app2.id()].fingerprint;
        let w2 = session.windows.by_hwnd[&app2.id()].window_id;

        // Pin w2 and switch workspace under HybridCompositor with compositor_slides = true.
        session.execute_and_animate(ManagerCommand::TogglePin, session.now());
        assert!(session.controller.model().is_pinned(w2));
        session.execute_and_animate(
            ManagerCommand::FocusDirection {
                direction: crate::layout::Direction::Down,
            },
            session.now(),
        );
        assert_eq!(session.controller.model().active_workspace(0), Some(2));
        assert!(session.controller.backend().is_revealed(fp2));
        assert!(!session.controller.backend().is_revealed(fp1));
        assert_eq!(session.controller.model().focused_window(), Some(w2));

        // Unpin w2 returns it to tiling cleanly.
        session.execute_and_animate(ManagerCommand::TogglePin, session.now());
        assert!(!session.controller.model().is_pinned(w2));
        assert_eq!(
            session.controller.model().window(w2).unwrap().mode,
            WindowMode::Tiling
        );

        // Stash to scratchpad and toggle back under motion.enabled = true: must reveal immediately
        // without getting stuck in `late` or hidden behind a static overlay.
        session.execute_and_animate(ManagerCommand::MoveToScratchpad, session.now());
        assert!(!session.controller.backend().is_revealed(fp2));
        session.execute_and_animate(
            ManagerCommand::ToggleScratchpad { slot: None },
            session.now(),
        );
        assert!(session.controller.backend().is_revealed(fp2));
        assert!(!session.controller.backend().is_hidden_from_switcher(fp2));
        assert_eq!(session.controller.model().focused_window(), Some(w2));
    }
}

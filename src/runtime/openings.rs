//! Windows that apps have made and not shown yet.
//!
//! Windows shows a new window as soon as its app asks for that, at the place and in the
//! size that the app has chosen. By then it is too late to hide it. But most apps make the
//! window 10 to 100 ms earlier. In that time it gets its tile, so its first page has the
//! right size, and the overlay goes up in front of it.

use std::collections::HashSet;
use std::sync::mpsc::TryRecvError;

use super::*;
use crate::win32::DiscoveredWindow;

/// The overlay waits this long for a new window to show up.
const COVER_NS: u64 = 300_000_000;
/// How long it stays after that, until the motion takes over.
const TAKE_OVER_NS: u64 = 150_000_000;
/// After this time, Windows may fade and zoom the window again when it closes.
const OPEN_MS: u64 = 1_000;
/// An app that has not shown a window by then has other plans for it.
const GIVE_UP_MS: u64 = 60_000;
/// An app that is still starting can take a while to answer.
const ANSWER_MS: u32 = 800;

struct Opening {
    fingerprint: HandleFingerprint,
    made_ms: u64,
    shown: Option<(WindowId, u64)>,
    /// Where the app had put it, and the tile that it got instead.
    moved: Option<(Rect, Rect)>,
    /// The display where it opens, and the overlay with it.
    monitor: Option<usize>,
    /// How small it can get.
    minimum: Option<Receiver<Option<(i32, i32)>>>,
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

impl Openings {
    /// Windows may fade and zoom all of them again.
    pub(super) fn release(&mut self) {
        for (hwnd, opening) in self.windows.drain() {
            if opening.still {
                Win32Backend::allow_transitions(hwnd, true);
            }
        }
    }
}

fn app_of(win: &DiscoveredWindow) -> (String, String) {
    let identity = &win.identity;
    (identity.process_name.clone(), identity.class_name.clone())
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
        let destination = decision.action.destination(source, model.monitor_count());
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
                    decision.float_options(),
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
        let Some(command) = self.opening_command(self.windows.next_id(), &win) else {
            return;
        };
        let fingerprint = win.fingerprint;
        let tile = self
            .controller
            .tile_for_new(command)
            .filter(|_| !self.openings.odd.contains(&app_of(&win)));
        let moved = tile.filter(|&tile| {
            let placed = self.controller.backend_mut().set_bounds(fingerprint, tile);
            placed.is_ok()
        });
        let place = moved.unwrap_or(win.rect);
        let monitor = monitor_for_rect(self.controller.model(), place);
        let mut opening = Opening {
            fingerprint,
            made_ms: now_ns / 1_000_000,
            shown: None,
            moved: moved.map(|tile| (win.rect, tile)),
            monitor,
            minimum: tile.and_then(|_| ask_minimum_size(fingerprint)),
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

    /// Puts an overlay above a display that looks like it.
    fn cover_display(&mut self, monitor: usize, now_ns: u64) -> bool {
        let model = self.controller.model();
        let Some(area) = model.monitor_spec(monitor).map(|s| s.work_rect) else {
            return false;
        };
        if self.renderer.covers(area) {
            return true;
        }
        let focused = model.focused_window();
        let mut tiles = Vec::new();
        model.collect_visible_placements(&mut tiles);
        let windows: Vec<_> = tiles
            .iter()
            .filter(|p| p.monitor == monitor)
            .filter_map(|p| {
                let hwnd = *self.windows.hwnd_by_win.get(&p.window)?;
                Some((p.window, hwnd, p.rect))
            })
            .collect();
        let handles: Vec<_> = windows.iter().map(|w| w.1).collect();
        // The overlay shows only the tiles. Anything else would disappear for a moment.
        if Win32Backend::shows_others(area, &handles) {
            return false;
        }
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
        let until_ns = now_ns.saturating_add(COVER_NS);
        self.renderer
            .stand_by(area, &windows, focused, now_ns, until_ns)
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
            let focused = self.controller.model().focused_window();
            let until_ns = now_ns.saturating_add(TAKE_OVER_NS);
            self.renderer.extend_stand_by(area, focused, until_ns);
        }
        let (from, tile) = opening.moved?;
        let action = self.rules.evaluate(&win.identity);
        let belongs = matches!(
            action,
            WindowRuleAction::Tile | WindowRuleAction::Route { .. }
        );
        if belongs || win.rect != tile {
            return None;
        }
        self.openings.odd.insert(app_of(win));
        let backend = self.controller.backend_mut();
        let _ = backend.set_bounds(win.fingerprint, from);
        Some(from)
    }

    /// Runs the command that opens a window, with what is known about it already.
    pub(super) fn open_window(&mut self, hwnd: isize, command: ManagerCommand, now_ns: u64) {
        let (window, monitor) = match command {
            ManagerCommand::OpenWindow {
                window, monitor, ..
            } => (window, monitor),
            ManagerCommand::RouteWindow {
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
                    .is_some_and(|spec| self.renderer.covers(spec.work_rect));
                // Without the overlay, the soft start of Windows is better than none.
                if opening.still && !covered {
                    Win32Backend::allow_transitions(hwnd, true);
                    self.renderer.expect_window(hwnd, true, now_ns);
                    opening.still = false;
                }
                return now_ms < opening.made_ms.saturating_add(GIVE_UP_MS);
            };
            if let Some(answer) = opening.minimum.as_ref().and_then(|a| a.try_recv().ok()) {
                opening.minimum = None;
                answers.extend(answer.map(|size| (window, size)));
            }
            let open = now_ms >= shown_ms.saturating_add(OPEN_MS);
            if open && opening.still {
                Win32Backend::allow_transitions(hwnd, true);
            }
            !open
        });
        for (window, size) in answers {
            self.learn_minimum(window, size, now_ns);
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
    use super::*;
    use crate::rules::WindowRule;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SW_SHOWNOACTIVATE,
        ShowWindow, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    /// A window that its app has not shown yet. As a tool window, it is of no interest to
    /// a manager that runs on this PC.
    struct App(HWND);

    impl App {
        fn new(rect: Rect) -> Self {
            unsafe extern "system" fn proc(
                hwnd: HWND,
                msg: u32,
                w: WPARAM,
                l: LPARAM,
            ) -> windows::Win32::Foundation::LRESULT {
                unsafe { DefWindowProcW(hwnd, msg, w, l) }
            }
            let class = w!("MotionWMOpeningTest");
            unsafe {
                let module = GetModuleHandleW(None).unwrap();
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: module.into(),
                    lpszClassName: class,
                    ..Default::default()
                });
                Self(
                    CreateWindowExW(
                        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                        class,
                        w!("opening"),
                        WS_OVERLAPPEDWINDOW,
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        None,
                        None,
                        Some(module.into()),
                        None,
                    )
                    .unwrap(),
                )
            }
        }

        fn id(&self) -> isize {
            self.0.0 as isize
        }

        fn show(&self) {
            let _ = unsafe { ShowWindow(self.0, SW_SHOWNOACTIVATE) };
        }

        fn rect(&self) -> Rect {
            let backend = Win32Backend::new();
            backend.extended_frame_bounds(self.id()).unwrap()
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    /// A session without hooks for a small part of the main display.
    fn session(action: &str) -> LiveSession {
        let mut config = MotionConfig::default();
        config.motion.compositor_slides = true;
        let config = Arc::new(config);
        let gaps = config.gap_config();
        let mut display = inspect_displays(gaps).unwrap().displays;
        display.retain(|d| d.is_primary);
        let work = display[0].work_rect;
        let area = Rect::new(work.x + 80, work.y + 80, 900, 560);
        (display[0].work_rect, display[0].monitor_rect) = (area, area);
        let model = desktop_model(&display, &config).unwrap();
        let origin = Instant::now();
        let mut controller =
            Controller::new(model, Win32Backend::new(), RecoveryJournal::in_memory());
        controller.set_motion(config.motion);
        LiveSession {
            bars: Bars {
                server: None,
                child: None,
                binding_mode: Default::default(),
            },
            windows: WindowRegistry::new(),
            focus: FocusTracker::default(),
            activity: Activity {
                workspace_keys_applied: 0,
                last_wm_tick: 0,
                last_input: 0,
                last_key_seq: 0,
                command_key_seq: 0,
                keys_before_command: 0,
                took_over: false,
                mouse_was_down: false,
                looks_left: 0,
                looked_at: origin,
                cursor: None,
                title_foreground: None,
            },
            pending_hides: PendingHides::default(),
            openings: Openings::default(),
            last_settle_poll: origin,
            wincast_message: None,
            pacer: CompositorPacer::spawn(|_| {}),
            renderer: ActiveRenderer::new(&display, origin, &config, Arc::new(|| {})),
            origin,
            desktop: DesktopState::default(),
            shutdown_flag: Default::default(),
            controller,
            config,
            config_path: None,
            rules: rules(action),
        }
    }

    fn rules(action: &str) -> RuleEngine {
        let rule =
            format!("name = 'test'\nclass_equals = 'MotionWMOpeningTest'\naction = '{action}'");
        let rule: WindowRule = toml::from_str(&rule).unwrap();
        RuleEngine::with_builtin_defaults(vec![rule]).unwrap()
    }

    impl LiveSession {
        fn now(&self) -> u64 {
            self.origin.elapsed().as_nanos() as u64
        }

        fn area(&self) -> Rect {
            self.controller.model().monitor_spec(0).unwrap().work_rect
        }

        /// What the loop does about an overlay that is up.
        fn turn_for(&mut self, ms: u64) {
            let begun = Instant::now();
            while begun.elapsed() < Duration::from_millis(ms) {
                let now = self.now();
                self.controller.for_each_preview(|area, timeline| {
                    self.renderer.present_frame(timeline, now, area);
                });
                self.renderer.tick_post_slide_hold(now);
                self.poll_openings(now);
                thread::sleep(Duration::from_millis(4));
            }
        }
    }

    #[test]
    fn a_new_window_gets_its_tile_and_an_overlay_before_it_shows() {
        let mut session = session("tile");
        let area = session.area();
        let own = Rect::new(area.x + 200, area.y + 100, 420, 260);
        let first = App::new(own);
        first.show();
        session.window_shown(first.id(), false, session.now());
        session.turn_for(1_200);
        assert_eq!(session.controller.model().all_windows().count(), 1);

        let second = App::new(own);
        // Something else on this display would vanish behind the overlay.
        let alone = !Win32Backend::shows_others(area, &[first.id()]);
        session.window_created(second.id(), session.now());
        assert_eq!(session.renderer.covers(area), alone);
        assert_eq!(session.openings.windows[&second.id()].still, alone);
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
    fn the_overlay_does_not_wait_forever_for_a_window() {
        let mut session = session("tile");
        let area = session.area();
        let hidden = App::new(Rect::new(area.x + 200, area.y + 100, 420, 260));
        let alone = !Win32Backend::shows_others(area, &[]);
        session.window_created(hidden.id(), session.now());
        assert_eq!(session.renderer.covers(area), alone);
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
    fn a_window_that_turns_out_to_be_no_tile_goes_back() {
        let mut session = session("tile");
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
}

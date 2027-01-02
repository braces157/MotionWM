//! A session without hooks and shortcuts, and windows for it.

use super::*;
use crate::rules::WindowRule;
use std::sync::atomic::AtomicU32;
use std::sync::{Mutex, MutexGuard, PoisonError};
use windows::Win32::Foundation::{COLORREF, LRESULT, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateSolidBrush, DeleteObject, FillRect, HDC, InvalidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GUI_INMOVESIZE, GUITHREADINFO, GWL_EXSTYLE, GWL_STYLE, GWLP_HWNDPARENT, GWLP_USERDATA,
    GetClientRect, GetGUIThreadInfo, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IsWindow, MSG, RegisterClassW, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CONTEXTMENU,
    WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::w;

/// The mouse buttons that windows of tests have heard.
pub(super) static CLICKS: AtomicU32 = AtomicU32::new(0);

/// A window that its app has not shown yet. As a tool window, it is of no interest to
/// a manager that runs on this PC.
pub(super) struct App(HWND);

impl App {
    pub(super) fn new(rect: Rect) -> Self {
        Self::styled(rect, WS_OVERLAPPEDWINDOW, WS_EX_TOPMOST)
    }

    /// The others lie above the windows of the user.
    pub(super) fn normal(rect: Rect) -> Self {
        Self::styled(rect, WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE::default())
    }

    /// One with a thread of its own, like all real apps. Windows keeps that busy while the
    /// user drags the window.
    pub(super) fn with_thread(rect: Rect) -> Self {
        let (tell, told) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let context = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
            let _ = unsafe { SetThreadDpiAwarenessContext(context) };
            let app = Self::normal(rect);
            tell.send(app.id()).unwrap();
            let mut msg = MSG::default();
            while unsafe { IsWindow(Some(app.0)) }.as_bool()
                && unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool()
            {
                unsafe { DispatchMessageW(&msg) };
            }
        });
        Self(HWND(told.recv().unwrap() as *mut _))
    }

    /// Whether Windows lets it follow the mouse.
    pub(super) fn follows_mouse(&self) -> bool {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let thread = unsafe { GetWindowThreadProcessId(self.0, None) };
        unsafe { GetGUIThreadInfo(thread, &mut info) }.unwrap();
        info.flags.contains(GUI_INMOVESIZE)
    }

    /// Nothing but its page. It stands for the desktop, so no session makes a tile of it.
    pub(super) fn backdrop(rect: Rect) -> Self {
        let app = Self::styled(rect, WS_POPUP, WINDOW_EX_STYLE::default());
        unsafe { SetWindowTextW(app.0, w!("backdrop")) }.unwrap();
        app
    }

    /// Windows draws nothing on its page, so everything shows through until the app does.
    pub(super) fn see_through(rect: Rect) -> Self {
        Self::styled(rect, WS_OVERLAPPEDWINDOW, WS_EX_NOREDIRECTIONBITMAP)
    }

    /// One that draws its own title bar, or has none.
    pub(super) fn without_caption(rect: Rect) -> Self {
        Self::styled(rect, WS_POPUP | WS_THICKFRAME, WS_EX_TOPMOST)
    }

    fn styled(rect: Rect, style: WINDOW_STYLE, extra: WINDOW_EX_STYLE) -> Self {
        unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            match msg {
                WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_CONTEXTMENU
                | WM_MOUSEWHEEL => {
                    CLICKS.fetch_add(1, Ordering::Relaxed);
                }
                // It gets the size that Windows suggests on a display with another scale.
                WM_DPICHANGED if l.0 != 0 => {
                    let r = unsafe { *(l.0 as *const RECT) };
                    let (width, height) = (r.right - r.left, r.bottom - r.top);
                    let flags = SWP_NOACTIVATE | SWP_NOZORDER;
                    let _ =
                        unsafe { SetWindowPos(hwnd, None, r.left, r.top, width, height, flags) };
                }
                _ => {}
            }
            let color = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as u32;
            if msg != WM_ERASEBKGND || color == 0 {
                return unsafe { DefWindowProcW(hwnd, msg, w, l) };
            }
            let mut page = RECT::default();
            unsafe {
                let brush = CreateSolidBrush(COLORREF(color));
                let _ = GetClientRect(hwnd, &mut page);
                FillRect(HDC(w.0 as *mut _), &page, brush);
                let _ = DeleteObject(brush.into());
            }
            LRESULT(1)
        }
        let class = w!("MotionWMOpeningTest");
        unsafe {
            let module = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: class,
                ..Default::default()
            });
            Self(
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | extra,
                    class,
                    w!("opening"),
                    style,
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

    pub(super) fn id(&self) -> isize {
        self.0.0 as isize
    }

    /// Fills it with a color, `0xBBGGRR`.
    pub(super) fn paint(&self, color: u32) {
        unsafe {
            SetWindowLongPtrW(self.0, GWLP_USERDATA, color as isize);
            let _ = InvalidateRect(Some(self.0), None, true);
        }
    }

    pub(super) fn show(&self) {
        let _ = unsafe { ShowWindow(self.0, SW_SHOWNOACTIVATE) };
    }

    fn put(&self, after: HWND) {
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        unsafe { SetWindowPos(self.0, Some(after), 0, 0, 0, 0, flags) }.unwrap();
    }

    /// What a click on it does.
    pub(super) fn raise(&self) {
        self.put(HWND_TOP);
    }

    /// Puts it above all normal windows. Windows can keep one in the background if the user
    /// works in another app.
    pub(super) fn come_to_front(&self) {
        self.put(HWND_TOPMOST);
        self.put(HWND_NOTOPMOST);
    }

    /// The user moves it.
    pub(super) fn move_to(&self, rect: Rect) {
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        let (x, y, w, h) = (rect.x, rect.y, rect.width, rect.height);
        unsafe { SetWindowPos(self.0, None, x, y, w, h, flags) }.unwrap();
    }

    /// It fills a place with nothing but its page, like a video in full screen.
    pub(super) fn bare_at(&self, rect: Rect) {
        let style = WS_POPUP | WS_VISIBLE;
        unsafe { SetWindowLongPtrW(self.0, GWL_STYLE, style.0 as isize) };
        self.move_to(rect);
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED;
        unsafe { SetWindowPos(self.0, None, 0, 0, 0, 0, flags) }.unwrap();
    }

    /// Windows does not fade it out when it closes.
    pub(super) fn leaves_at_once(&self) {
        let on = 1i32;
        let name = DWMWA_TRANSITIONS_FORCEDISABLED;
        unsafe { DwmSetWindowAttribute(self.0, name, (&raw const on).cast(), 4) }.unwrap();
    }

    /// A click gives it the focus, like a normal app.
    pub(super) fn takes_clicks(&self) {
        let style = WS_EX_TOOLWINDOW.0 as isize;
        unsafe { SetWindowLongPtrW(self.0, GWL_EXSTYLE, style) };
    }

    /// Makes it a dialog of another one.
    pub(super) fn belongs_to(&self, app: &Self) {
        unsafe { SetWindowLongPtrW(self.0, GWLP_HWNDPARENT, app.id()) };
    }

    pub(super) fn rect(&self) -> Rect {
        let backend = Win32Backend::new();
        backend.extended_frame_bounds(self.id()).unwrap()
    }

    /// The height of its title bar.
    pub(super) fn title_px(&self) -> i32 {
        let mut page = POINT::default();
        let _ = unsafe { ClientToScreen(self.0, &mut page) };
        page.y - self.rect().y
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if unsafe { DestroyWindow(self.0) }.is_err() {
            // It belongs to another thread.
            let _ = unsafe { PostMessageW(Some(self.0), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// A session without hooks and shortcuts, on these displays.
pub(super) fn bare(
    displays: Vec<DisplayInfo>,
    config: MotionConfig,
    rules: RuleEngine,
) -> LiveSession {
    let config = Arc::new(config);
    let model = desktop_model(&displays, &config).unwrap();
    let origin = Instant::now();
    let mut controller = Controller::new(model, Win32Backend::new(), RecoveryJournal::in_memory());
    controller.set_motion(config.motion);
    let (gesture_tx, _) = mpsc::channel();
    let (input_tx, _) = mpsc::channel();
    let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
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
            last_wm_command_tick: 0,
            last_input: 0,
            last_key_seq: 0,
            consumed_enter_seq: 0,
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
        pending_scratchpads: Vec::new(),
        openings: Default::default(),
        floats: Default::default(),
        edge_drag: None,
        carried: None,
        offered: Default::default(),
        wheel_areas: Vec::new(),
        overview: Default::default(),
        jump: Default::default(),
        switcher: Default::default(),
        gestures_guard: None,
        gesture_tx,
        gesture_bindings: HashMap::new(),
        input_tx,
        wake_fn: Arc::clone(&wake_fn),
        last_settle_poll: origin,
        wincast_message: None,
        pacer: CompositorPacer::spawn(|_| {}),
        renderer: ActiveRenderer::new(&displays, origin, &config, wake_fn),
        origin,
        desktop: DesktopState {
            displays,
            shell: Win32Backend::shell_window(),
            ..Default::default()
        },
        taskbar: crate::win32::taskbar::TaskbarGuard::new(controller.recovery().clone()),
        shutdown_flag: Arc::default(),
        controller,
        config,
        config_path: None,
        rules,
    }
}

/// One for a small part of the main display. Serialized across tests that share this desktop rect
/// so parallel `App` windows and overlays cannot cover each other during `stand_by()`.
pub(super) fn session(action: &str) -> (Turn, LiveSession) {
    static FRONT: Mutex<()> = Mutex::new(());
    let turn = FRONT.lock().unwrap_or_else(PoisonError::into_inner);
    (turn, session_at(80, action, MotionConfig::default()))
}

/// One that puts every window straight to its place, where nobody sees it. Tests that run at
/// the same time need different places.
pub(super) fn far_session(test: i32) -> LiveSession {
    let mut config = MotionConfig::default();
    config.motion.enabled = false;
    far_session_with(test, config, 1)
}

/// The same with so many displays side by side.
pub(super) fn far_session_with(test: i32, config: MotionConfig, displays: i32) -> LiveSession {
    let _ = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut display = inspect_displays(config.gap_config()).unwrap().displays;
    display.retain(|d| d.is_primary);
    let displays = (0..displays).map(|i| {
        let mut display = display[0].clone();
        let area = Rect::new(24_000 + 900 * i, 10_000 + 1_000 * test, 900, 560);
        (display.work_rect, display.monitor_rect) = (area, area);
        display
    });
    bare(displays.collect(), config, rules("tile"))
}

/// Tests that need the place next to all others take turns.
pub(super) type Turn = MutexGuard<'static, ()>;

/// One next to all others, for tests where nothing else may lie on its display.
pub(super) fn session_beside() -> (Turn, LiveSession) {
    beside(MotionConfig::default())
}

/// The same without any space around the tiles. A window that fills the display would keep
/// the overlays of all other tests away.
pub(super) fn session_without_gaps() -> (Turn, LiveSession) {
    let mut config = MotionConfig::default();
    config.gaps.inner_logical_px = 0;
    config.gaps.outer_logical_px = 0;
    beside(config)
}

fn beside(config: MotionConfig) -> (Turn, LiveSession) {
    static BESIDE: Mutex<()> = Mutex::new(());
    let turn = BESIDE.lock().unwrap_or_else(PoisonError::into_inner);
    (turn, session_at(1_000, "tile", config))
}

/// The same with two displays side by side.
pub(super) fn session_of_two() -> (Turn, LiveSession) {
    let (turn, mut session) = session_beside();
    let mut displays = std::mem::take(&mut session.desktop.displays);
    let whole = displays[0].work_rect;
    displays.push(displays[0].clone());
    for (display, x) in displays.iter_mut().zip([0, whole.width / 2]) {
        let half = Rect::new(whole.x + x, whole.y, whole.width / 2, whole.height);
        (display.work_rect, display.monitor_rect) = (half, half);
    }
    let config = (*session.config).clone();
    (turn, bare(displays, config, rules("tile")))
}

fn session_at(x: i32, action: &str, mut config: MotionConfig) -> LiveSession {
    config.motion.compositor_slides = true;
    let mut display = inspect_displays(config.gap_config()).unwrap().displays;
    display.retain(|d| d.is_primary);
    let (screen, work) = (display[0].monitor_rect, display[0].work_rect);
    // It reaches a bit below the bar. No window of the user does, so none of them can fill it
    // like a game.
    let below_bar = (screen.bottom() - work.bottom()).min(20);
    let y = work.bottom() + below_bar - 560;
    let area = Rect::new(work.x + x, y, 900, 560);
    (display[0].work_rect, display[0].monitor_rect) = (area, area);
    bare(display, config, rules(action))
}

pub(super) fn rules(action: &str) -> RuleEngine {
    let backdrop = "name = 'backdrop'\ntitle_equals = 'backdrop'\naction = 'ignore'".to_owned();
    let test = format!("name = 'test'\nclass_equals = 'MotionWMOpeningTest'\naction = '{action}'");
    let rule = |text: String| toml::from_str::<WindowRule>(&text).unwrap();
    RuleEngine::with_builtin_defaults([backdrop, test].map(rule).into()).unwrap()
}

impl LiveSession {
    pub(super) fn now(&self) -> u64 {
        self.origin.elapsed().as_nanos() as u64
    }

    pub(super) fn area(&self) -> Rect {
        self.controller.model().monitor_spec(0).unwrap().work_rect
    }

    /// Shows a window that its app has made before, and what the session makes of it.
    pub(super) fn opens(&mut self, app: &App) -> WindowMode {
        app.show();
        self.window_shown(app.id(), false, self.now());
        let id = self.windows.by_hwnd[&app.id()].window_id;
        self.controller.model().window(id).unwrap().mode
    }

    /// What the loop does about an overlay that is up.
    pub(super) fn turn_for(&mut self, ms: u64) {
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

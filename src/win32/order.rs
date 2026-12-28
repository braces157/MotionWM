//! Which window lies above which one, and what of that the user sees.

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW,
    GetLayeredWindowAttributes, GetWindow, GetWindowLongW, HWND_TOPMOST, IsIconic, IsWindowVisible,
    LWA_ALPHA, LWA_COLORKEY, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, w};

use super::{Win32Backend, shell};
use crate::layout::Rect;
use crate::timeline::intersect_rect;

/// A hidden taskbar still shows an edge.
const EDGE_PX: i32 = 8;

/// All windows from top to bottom. Those that are always on top come first.
pub struct WindowOrder(Vec<isize>);

impl WindowOrder {
    pub fn now() -> Self {
        unsafe extern "system" fn each(hwnd: HWND, all: LPARAM) -> BOOL {
            unsafe { &mut *(all.0 as *mut Vec<isize>) }.push(hwnd.0 as isize);
            true.into()
        }
        let mut all: Vec<isize> = Vec::with_capacity(512);
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
        Self(all)
    }

    pub fn all(&self) -> &[isize] {
        &self.0
    }

    /// Sorts `windows` the way they lie on screen, the lowest first.
    pub fn sort<T>(&self, windows: &mut [T], hwnd: impl Fn(&T) -> isize) {
        // One that is gone already lies below the others.
        windows.sort_by_key(|w| {
            let at = self.0.iter().position(|&h| h == hwnd(w));
            std::cmp::Reverse(at.unwrap_or(usize::MAX))
        });
    }

    /// Puts a hidden or visible `overlay` above `tiles`, and below all other windows on this
    /// display that are always on top, like a bar, a menu or a video in the corner. A tile can
    /// be on top as well. What lies below that one, or below the [`FloatLayer`], ends up below
    /// the overlay.
    pub fn put_above(&mut self, tiles: &[isize], overlay: isize, area: Rect) {
        let is_covered = |&h: &isize| tiles.contains(&h) || FloatLayer::is_at(h, area);
        let end = |order: &Self| {
            let on_top = order.on_top();
            on_top.iter().position(is_covered).unwrap_or(on_top.len())
        };
        self.put_last(overlay, end, area, |_| false);
    }

    /// The windows that are always on top.
    pub(super) fn on_top(&self) -> &[isize] {
        let is_on_top = |h: &&isize| Win32Backend::is_topmost(**h);
        &self.0[..self.0.iter().take_while(is_on_top).count()]
    }

    /// Puts a window of our own below all others that the user sees on this display among the
    /// first ones, except those that do `not_matter`. `end` tells how many of them count.
    fn put_last(
        &mut self,
        own: isize,
        end: impl Fn(&Self) -> usize,
        area: Rect,
        not_matter: impl Fn(isize) -> bool,
    ) {
        // The window that it goes behind can move at the same time.
        for _ in 0..3 {
            let front = &self.0[..end(self)];
            let seen =
                |&h: &isize| h != own && Win32Backend::is_in_sight(h, area) && !not_matter(h);
            let lowest = front.iter().rposition(seen);
            let now = front.iter().position(|&h| h == own);
            if now.is_some_and(|now| lowest.is_none_or(|lowest| lowest < now)) {
                return;
            }
            // Windows does not let it follow a window that runs as administrator, unless this
            // process does too. Behind one of the hidden windows after that one, it lies just
            // as well. If there are none, it hides as little as possible.
            let (above, below) = front.split_at(lowest.unwrap_or(0));
            let after = below.iter().chain(above.iter().rev()).copied();
            let mut after = after.filter(|&h| {
                h != own && !not_matter(h) && !super::border_overlay::is_border_overlay_hwnd(h)
            });
            if !after.any(|h| Self::put(own, HWND(h as *mut _))) {
                Self::put(own, HWND_TOPMOST);
            }
            *self = Self::now();
        }
    }

    fn put(own: isize, after: HWND) -> bool {
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        unsafe { SetWindowPos(HWND(own as *mut _), Some(after), 0, 0, 0, 0, flags) }.is_ok()
    }

    /// Those of `windows`, the lowest first, that have to go directly below `above` one after
    /// the other, until all of them lie there in this order.
    pub fn misplaced<'a>(&self, windows: &'a [isize], above: isize, on_top: bool) -> &'a [isize] {
        let at = |h: isize| self.0.iter().position(|&other| other == h);
        let is_right = |i: usize| {
            let own = at(windows[i]);
            Win32Backend::is_topmost(windows[i]) == on_top
                && own > at(above)
                && (i == 0 || own < at(windows[i - 1]))
        };
        let right = (0..windows.len()).take_while(|&i| is_right(i)).count();
        &windows[right..]
    }

    /// The first normal window that the user sees on this display, without `floats` and their
    /// dialogs.
    pub fn front(&self, area: Rect, floats: &[isize]) -> Option<isize> {
        let mut normal = self.0[self.on_top().len()..].iter().copied();
        normal.find(|&h| {
            !super::border_overlay::is_border_overlay_hwnd(h)
                && Win32Backend::is_seen(h, area)
                && !floats.contains(&h)
                && !floats.contains(&Win32Backend::root_owner(h))
        })
    }

    /// Whether nobody can see any of these windows because another one fills the display, like
    /// a game or a video. Something small can lie in front of that one. Without any windows,
    /// it has to be the one in front.
    pub fn hides(&self, windows: &[isize], screen: Rect) -> bool {
        let fills = |h| Win32Backend::fills(h, screen);
        let Some(highest) = self.0.iter().position(|h| windows.contains(h)) else {
            return self.front(screen, &[]).is_some_and(fills);
        };
        // A bar can fill the display with a window that lets everything show through.
        let mut above = self.0[..highest].iter().skip(self.on_top().len());
        above.any(|&h| fills(h))
    }

    /// The windows that belong to another one, also hidden ones, the lowest first.
    pub fn dialogs_of(&self, app: isize) -> Vec<isize> {
        let is_dialog = |&h: &isize| {
            h != app
                && !super::border_overlay::is_border_overlay_hwnd(h)
                && Win32Backend::root_owner(h) == app
        };
        self.0.iter().rev().copied().filter(is_dialog).collect()
    }

    /// A window, and after it those that mark the same place for one that goes below them:
    /// the hidden ones up to the next that the user sees. If the first one fills the display,
    /// nobody sees any that lies below it.
    pub fn same_place(&self, hwnd: isize, screen: Rect) -> Vec<isize> {
        let below = self.0.iter().copied().skip_while(|&h| h != hwnd).skip(1);
        let hides_all = Win32Backend::fills(hwnd, screen);
        let same = below.take_while(|&h| hides_all || !Win32Backend::is_in_sight(h, screen));
        std::iter::once(hwnd).chain(same).collect()
    }

    /// The windows below `overlay`, from top to bottom.
    pub fn below(&self, overlay: isize) -> &[isize] {
        let at = self.0.iter().position(|&h| h == overlay);
        &self.0[at.map_or(0, |at| at + 1)..]
    }
}

/// Keeps a place for the floating windows of a display: above all normal windows, and below
/// everything else that is always on top. It is a hidden window in the middle of the display.
pub struct FloatLayer(HWND);

impl FloatLayer {
    const TITLE: &str = "MotionWM floating windows";

    pub fn new(area: Rect) -> Option<Self> {
        let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let title = windows::core::HSTRING::from(Self::TITLE);
        let (class, x, y) = (
            w!("STATIC"),
            area.x + area.width / 2,
            area.y + area.height / 2,
        );
        let hwnd = unsafe {
            CreateWindowExW(
                style, class, &title, WS_POPUP, x, y, 1, 1, None, None, None, None,
            )
        };
        hwnd.ok().map(Self)
    }

    fn is_at(hwnd: isize, area: Rect) -> bool {
        // Most windows are visible or somewhere else, and that is quicker to ask.
        unsafe { !IsWindowVisible(HWND(hwnd as *mut _)) }.as_bool()
            && Win32Backend::raw_window_rect(hwnd)
                .is_some_and(|r| (r.width, r.height) == (1, 1) && r.overlaps(area))
            && Win32Backend::window_title(hwnd).is_some_and(|title| title == Self::TITLE)
    }

    /// Finds the right place again. Returns the window that `floats` belong directly below,
    /// and those that are not there yet. They have to go there one after the other.
    pub fn arrange<'a>(
        &self,
        order: &mut WindowOrder,
        floats: &'a [isize],
        area: Rect,
    ) -> (isize, &'a [isize]) {
        let own = self.0.0 as isize;
        let end = |order: &WindowOrder| order.on_top().len();
        order.put_last(own, end, area, |h| {
            floats.contains(&h) || floats.contains(&Win32Backend::root_owner(h))
        });
        (own, order.misplaced(floats, own, true))
    }
}

impl Drop for FloatLayer {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

impl Win32Backend {
    /// The window at the end of the chain of owners, like the app that a dialog belongs to.
    pub fn root_owner(hwnd: isize) -> isize {
        // `GetAncestor` only knows the owners of popups, and many dialogs are none.
        let mut root = HWND(hwnd as *mut _);
        while let Ok(owner) = unsafe { GetWindow(root, GW_OWNER) } {
            root = owner;
        }
        root.0 as isize
    }

    /// Whether nobody sees what lies behind this window on a display.
    fn fills(hwnd: isize, screen: Rect) -> bool {
        let rect = Self::raw_window_rect(hwnd);
        rect.is_some_and(|r| intersect_rect(r, screen) == Some(screen))
            && Self::is_seen(hwnd, screen)
            && Self::is_opaque(hwnd)
    }

    /// Whether no part of this window lets the ones behind it show through.
    pub fn is_opaque(hwnd: isize) -> bool {
        let h = HWND(hwnd as *mut _);
        if unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_LAYERED.0 == 0 {
            return true;
        }
        let (mut alpha, mut kind) = (255, Default::default());
        // Windows does not tell about one that has holes of its own.
        unsafe { GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut kind)) }.is_ok()
            && !kind.contains(LWA_COLORKEY)
            && (!kind.contains(LWA_ALPHA) || alpha == 255)
    }

    /// Whether the app shows this window. It can still be hidden with its workspace.
    pub fn is_shown(hwnd: isize) -> bool {
        let h = HWND(hwnd as *mut _);
        unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
    }

    pub fn is_cloaked(hwnd: isize) -> bool {
        shell::cloak_state(HWND(hwnd as *mut _)).is_ok_and(|state| state != 0)
    }

    /// Whether the user sees something of this window on a display if nothing covers it.
    pub fn is_seen(hwnd: isize, area: Rect) -> bool {
        Self::leaves_a_picture(hwnd, area) && !Self::is_cloaked(hwnd)
    }

    /// Whether any part of this window is on a display, even if one can see through it.
    fn is_in_sight(hwnd: isize, area: Rect) -> bool {
        !super::border_overlay::is_border_overlay_hwnd(hwnd)
            && Self::is_shown(hwnd)
            && Self::raw_window_rect(hwnd).is_some_and(|r| r.overlaps(area))
            && !Self::is_cloaked(hwnd)
    }

    /// Whether there is something to see of a window on a display once it is not cloaked.
    /// Leaves out those that let clicks through, like an outline around another one.
    pub fn leaves_a_picture(hwnd: isize, area: Rect) -> bool {
        Self::draws_on(hwnd, area) && !Self::is_decoration(hwnd)
    }

    /// The same with those that let clicks through.
    pub fn draws_on(hwnd: isize, area: Rect) -> bool {
        if !Self::is_shown(hwnd) || Self::opacity(hwnd) == 0 {
            return false;
        }
        let overlaps = Self::raw_window_rect(hwnd).is_some_and(|r| {
            let width = r.right().min(area.right()) - r.left().max(area.left());
            let height = r.bottom().min(area.bottom()) - r.top().max(area.top());
            width > EDGE_PX && height > EDGE_PX
        });
        if !overlaps {
            return false;
        }
        let mut class = [0u16; 64];
        let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut class) }.max(0) as usize;
        let class = String::from_utf16_lossy(&class[..len]);
        // The desktop and our own click-through border overlays.
        !["Progman", "WorkerW", "MotionWM.WindowBorder"].contains(&class.as_str())
    }

    /// Whether clicks go through this window.
    pub fn is_decoration(hwnd: isize) -> bool {
        let style = unsafe { GetWindowLongW(HWND(hwnd as *mut _), GWL_EXSTYLE) };
        style as u32 & WS_EX_TRANSPARENT.0 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOP, SW_HIDE, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes,
        ShowWindow, WINDOW_EX_STYLE, WS_OVERLAPPED,
    };

    /// Outside of every display. Tests that run at the same time need different places.
    const fn place(test: i32) -> Rect {
        Rect::new(32_000, 30_000 + 100 * test, 60, 40)
    }

    struct Window(HWND);

    impl Window {
        fn new(at: Rect, owner: Option<&Self>, extra: WINDOW_EX_STYLE) -> Self {
            let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | extra;
            let (class, title) = (w!("STATIC"), w!("window order"));
            let owner = owner.map(|o| o.0);
            let (x, y, width, height) = (at.x, at.y, at.width, at.height);
            unsafe {
                let hwnd = CreateWindowExW(
                    style, class, title, WS_POPUP, x, y, width, height, owner, None, None, None,
                );
                let hwnd = hwnd.unwrap();
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                Self(hwnd)
            }
        }

        fn plain(at: Rect) -> Self {
            Self::new(at, None, WINDOW_EX_STYLE::default())
        }

        fn dialog(&self, at: Rect) -> Self {
            Self::new(at, Some(self), WINDOW_EX_STYLE::default())
        }

        fn id(&self) -> isize {
            self.0.0 as isize
        }

        fn put(&self, after: HWND) -> &Self {
            assert!(WindowOrder::put(self.id(), after));
            self
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    /// The windows of a test from top to bottom.
    fn pile(windows: &[&Window]) -> Vec<isize> {
        let own = |h: &isize| windows.iter().any(|w| w.id() == *h);
        WindowOrder::now().0.into_iter().filter(own).collect()
    }

    #[test]
    fn windows_sort_from_the_lowest_to_the_highest() {
        let pile = [0, 1, 2].map(|_| Window::plain(place(0)));
        let [low, middle, top] = [0, 1, 2].map(|i: usize| pile[i].id());
        let mut windows = [middle, low, 0, top];
        WindowOrder::now().sort(&mut windows, |&h| h);
        assert_eq!(windows, [0, low, middle, top]);
    }

    #[test]
    fn an_overlay_goes_below_what_is_always_on_top_and_above_its_tiles() {
        let at = place(1);
        let [tile, dialog, overlay, floats, video] = [(); 5].map(|()| Window::plain(at));
        for window in [&overlay, &floats, &video] {
            window.put(HWND_TOPMOST);
        }
        let _ = unsafe { ShowWindow(overlay.0, SW_HIDE) };
        let all = [&tile, &dialog, &overlay, &floats, &video];
        let [t, d, o, f, v] = all.map(Window::id);
        // From top to bottom, and what the overlay hides without a tile above it.
        let sorted = |tiles: &[isize]| {
            let mut order = WindowOrder::now();
            order.put_above(tiles, o, at);
            let mut hidden = order.below(o).to_vec();
            hidden.retain(|h| [t, d, o, f, v].contains(h) && !tiles.contains(h));
            (pile(&all), hidden)
        };
        assert_eq!(sorted(&[t]), (vec![v, f, o, d, t], vec![d]));
        assert_eq!(sorted(&[t]).0, [v, f, o, d, t], "it stays there");
        assert!(Win32Backend::is_topmost(o));
        // A floating window that takes part in the motion goes below the overlay as well.
        assert_eq!(sorted(&[t, f]), (vec![v, o, f, d, t], vec![d]));
        // The overlay hides the video if a tile lies above that one.
        floats.put(HWND_TOPMOST);
        assert_eq!(sorted(&[t, f]), (vec![o, f, v, d, t], vec![v, d]));
        assert_eq!(sorted(&[t]), (vec![f, v, o, d, t], vec![d]));
        // What belongs to the floating windows takes part, and nothing of another display.
        let away = FloatLayer::new(Rect::new(at.x, at.y - 50, 60, 40)).unwrap();
        assert_eq!(sorted(&[t]).0, [f, v, o, d, t]);
        let layer = FloatLayer::new(at).unwrap();
        assert!(WindowOrder::put(layer.0.0 as isize, floats.0));
        assert_eq!(sorted(&[t]), (vec![f, o, v, d, t], vec![v, d]));
        drop(away);
    }

    #[test]
    fn floating_windows_lie_between_the_bar_and_the_tiles() {
        let at = place(2);
        let [tile, low, high, bar] = [(); 4].map(|()| Window::plain(at));
        let [t, l, h, b] = [&tile, &low, &high, &bar].map(Window::id);
        bar.put(HWND_TOPMOST);
        let layer = FloatLayer::new(at).unwrap();
        let arrange = |floats: &[isize]| {
            let (above, moves) = layer.arrange(&mut WindowOrder::now(), floats, at);
            for &h in moves {
                // Windows puts one on top that comes from below only if it is told so.
                assert!(WindowOrder::put(h, HWND_TOPMOST));
                assert!(WindowOrder::put(h, HWND(above as *mut _)));
            }
            moves.len()
        };
        let all = [&tile, &low, &high, &bar];
        assert_eq!(arrange(&[l, h]), 2);
        assert_eq!(arrange(&[l, h]), 0, "all of them are right");
        // The user clicks on the tile, and then on the lower one.
        tile.put(HWND_TOP);
        assert_eq!(pile(&all), [b, h, l, t]);
        assert!(!Win32Backend::is_topmost(t) && Win32Backend::is_topmost(l));
        low.put(HWND_TOP);
        assert_eq!(pile(&all), [l, b, h, t]);
        assert_eq!(arrange(&[h, l]), 1);
        assert_eq!(pile(&all), [b, l, h, t]);
        // Another bar comes up below them.
        let other = Window::plain(at);
        other.put(HWND_TOPMOST).put(high.0);
        let (o, all) = (other.id(), [&tile, &low, &high, &bar, &other]);
        assert_eq!(pile(&all), [b, l, h, o, t]);
        assert_eq!(arrange(&[h, l]), 2);
        assert_eq!(pile(&all), [b, o, l, h, t]);
        // The lower one has just become a floating window.
        high.put(HWND_NOTOPMOST);
        assert_eq!(arrange(&[h, l]), 2);
        assert_eq!(pile(&all), [b, o, l, h, t]);
        assert!([l, h].into_iter().all(Win32Backend::is_topmost));
    }

    #[test]
    fn a_window_that_fills_the_display_hides_what_lies_behind_it() {
        let screen = place(9);
        let fills = Rect::new(screen.x - 4, screen.y, screen.width + 8, screen.height);
        let less = Rect::new(screen.x, screen.y, screen.width, screen.height - 1);
        let [tile, other] = [(); 2].map(|()| Window::plain(screen));
        let (t, o) = (tile.id(), other.id());
        let hides = |windows: &[isize]| WindowOrder::now().hides(windows, screen);
        assert!(hides(&[t]) && !hides(&[o]) && !hides(&[t, o]));
        let video = Window::plain(fills);
        assert!(hides(&[t, o]) && !hides(&[t, video.id()]));
        // One that lies above it is there to see.
        other.put(HWND_TOPMOST);
        assert!(hides(&[t]) && !hides(&[t, o]));
        assert!(hides(&[]));
        // Something small lies in front of the video.
        let note = Window::plain(less);
        assert!(hides(&[t]) && !hides(&[t, note.id()]));
        assert!(!hides(&[]));
    }

    #[test]
    fn nothing_hides_behind_a_window_that_lets_it_show_through() {
        let screen = place(10);
        let tile = Window::plain(screen);
        let glass = Window::new(screen, None, WS_EX_LAYERED);
        let hides = || WindowOrder::now().hides(&[tile.id()], screen);
        // It can have holes.
        assert!(!hides());
        let looks = |alpha, kind| {
            unsafe { SetLayeredWindowAttributes(glass.0, COLORREF(0), alpha, kind) }.unwrap();
        };
        for (alpha, kind, expected) in [
            (200, LWA_ALPHA, false),
            (255, LWA_ALPHA, true),
            (255, LWA_ALPHA | LWA_COLORKEY, false),
        ] {
            looks(alpha, kind);
            assert_eq!(hides(), expected, "{alpha} {kind:?}");
        }
    }

    #[test]
    fn the_window_in_front_is_neither_a_floating_one_nor_its_dialog() {
        let at = place(3);
        let [tile, game, float] = [(); 3].map(|()| Window::plain(at));
        let dialog = float.dialog(at);
        let hidden = Window::plain(at);
        let _ = unsafe { ShowWindow(hidden.0, SW_HIDE) };
        let outline = Window::new(at, None, WS_EX_TRANSPARENT);
        let floats = [float.id()];
        let order = WindowOrder::now();
        assert_eq!(order.front(at, &floats), Some(game.id()));
        assert_eq!(order.front(at, &[]), Some(dialog.id()));
        // Windows adds helpers of its own.
        assert!(order.dialogs_of(float.id()).contains(&dialog.id()));
        assert!(!order.dialogs_of(tile.id()).contains(&dialog.id()));
        // Hidden windows after it mark the same place, until the next one that is in sight.
        hidden.put(game.0);
        let same = |screen| WindowOrder::now().same_place(game.id(), screen);
        let larger = Rect::new(at.x, at.y, at.width + 1, at.height);
        assert_eq!(same(larger)[..2], [game.id(), hidden.id()]);
        assert!(!same(larger).contains(&tile.id()));
        // Behind one that fills the display, all places are the same.
        assert!(same(at).contains(&tile.id()));
        assert!(!same(at).contains(&outline.id()));
    }

    #[test]
    fn dialogs_and_floating_windows_leave_a_picture_but_outlines_do_not() {
        let at = place(4);
        let app = Window::plain(at);
        let dialog = app.dialog(at);
        let outline = Window::new(at, None, WS_EX_TRANSPARENT);
        app.put(HWND_TOP);
        assert_eq!(Win32Backend::root_owner(dialog.id()), app.id());
        assert_eq!(Win32Backend::root_owner(app.id()), app.id());
        // This one is no popup.
        let style = WINDOW_EX_STYLE::default();
        let title = w!("window order");
        let other = unsafe {
            CreateWindowExW(
                style,
                w!("STATIC"),
                title,
                WS_OVERLAPPED,
                0,
                0,
                60,
                40,
                Some(dialog.0),
                None,
                None,
                None,
            )
        };
        let other = Window(other.unwrap());
        assert_eq!(Win32Backend::root_owner(other.id()), app.id());
        let leaves = |w: &Window, area| Win32Backend::leaves_a_picture(w.id(), area);
        assert!(leaves(&dialog, at) && leaves(&app, at) && !leaves(&outline, at));
        // It only reaches over the edge of the next display.
        assert!(!leaves(&app, Rect::new(at.right() - 4, at.y, 500, 500)));
        let desktop = Win32Backend::shell_window();
        if desktop != 0
            && let Some(rect) = Win32Backend::raw_window_rect(desktop)
        {
            assert!(!Win32Backend::leaves_a_picture(desktop, rect));
        }
    }
}

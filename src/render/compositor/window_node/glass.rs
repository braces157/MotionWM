//! The wallpaper behind a see-through tile.
//!
//! At rest, one sees the wallpaper through a tiled window. While tiles pass each other,
//! the text of the lower one would shine through the text of the upper one. So a tile
//! brings its own piece of the wallpaper along, which stands still while the tile moves
//! over it. It is only there while the tile lies over another one: at rest one sees the
//! shadows of the neighbors through it as well. A floating window keeps showing what lies
//! below it.

use crate::layout::Rect;
#[cfg(windows)]
use {
    super::{SharedThumbHandle, apply_clip_radii},
    crate::render::compositor::scheduler::win_sched,
    crate::timeline::SlideTiming,
    windows::Win32::Graphics::DirectComposition::{
        IDCompositionDesktopDevice, IDCompositionRectangleClip, IDCompositionVisual2,
    },
    windows::core::Result,
};

/// Neighbors that touch by less than this do not cover each other.
const TOUCH_PX: i32 = 8;
/// So much further over another tile, the upper one hides it completely. Text begins
/// further inside.
const HIDDEN_PX: f32 = 40.0;
/// A tile that fades out cannot be seen any more below this opacity.
const LEAST_SEEN: f32 = 0.1;

/// The way of a tile, from the back to the front of its display.
#[derive(Copy, Clone, Debug)]
pub struct Passing {
    pub start: Rect,
    pub end: Rect,
    /// How far it has faded in at both.
    pub fade: (f32, f32),
    /// It appears at its start, so nobody has seen it lie there.
    pub appears: bool,
    /// It is gone at its end, so nothing of it may shine through before.
    pub leaves: bool,
}

/// A tile and those below it on their way.
#[derive(Clone, Debug, Default)]
pub struct Veil {
    way: Option<Passing>,
    below: Vec<Passing>,
}

impl Veil {
    pub fn new(way: Passing, below: &[Passing]) -> Self {
        Self {
            way: Some(way),
            below: below.to_vec(),
        }
    }

    /// Whether the tile lies over another one now. It goes from 0 to 1 within a few pixels,
    /// so nothing appears or disappears at once.
    pub fn at(&self, progress: f32) -> f32 {
        let Some(way) = &self.way else {
            return 0.0;
        };
        let covered = |other: &Passing| {
            let depth = way.overlap(other, progress) - TOUCH_PX as f32;
            let seen = other.fade_at(progress) / LEAST_SEEN;
            (depth / HIDDEN_PX).clamp(0.0, 1.0) * seen.min(1.0)
        };
        self.below.iter().map(covered).fold(0.0, f32::max)
    }
}

/// What decides how strong the wallpaper behind a tile is, at its start and at its end.
#[derive(Copy, Clone, Debug)]
pub struct Backing<'a> {
    pub veil: &'a Veil,
    /// How much the tile hides of those below it.
    pub hides: (f32, f32),
    /// How far it has faded in.
    pub fade: (f32, f32),
    /// The same, together with the opacity of its window.
    pub opacity: (f32, f32),
}

impl Backing<'_> {
    /// A tile and the wallpaper behind it fade in as if they were one picture. If both had
    /// the same strength, the bright wallpaper would light up between two dark windows.
    pub fn at(&self, progress: f32) -> f32 {
        let at = |(from, to): (f32, f32)| from + (to - from) * progress;
        let (fade, opacity) = (at(self.fade), at(self.opacity));
        if opacity >= 1.0 {
            // Nobody can see it.
            return 0.0;
        }
        let whole = ((fade - opacity) / (1.0 - opacity)).clamp(0.0, 1.0);
        at(self.hides) * self.veil.at(progress) * whole
    }
}

/// How much a tile hides of those below it, at its start and at its end.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Hides {
    pub start: f32,
    pub end: f32,
    /// It passes over one of them, so there is something to hide at all.
    pub passes: bool,
}

impl Passing {
    fn fade_at(&self, progress: f32) -> f32 {
        self.fade.0 + (self.fade.1 - self.fade.0) * progress
    }

    /// How far both lie over each other, on the axis where that is less.
    fn overlap(&self, other: &Self, progress: f32) -> f32 {
        let along = |a: (i32, i32), b: (i32, i32)| {
            let at = |(from, to): (i32, i32)| from as f32 + (to - from) as f32 * progress;
            (at(a), at(b))
        };
        let across = |tile: &Self| {
            let (a, b) = (tile.start, tile.end);
            along((a.left(), b.left()), (a.right(), b.right()))
        };
        let down = |tile: &Self| {
            let (a, b) = (tile.start, tile.end);
            along((a.top(), b.top()), (a.bottom(), b.bottom()))
        };
        let common = |a: (f32, f32), b: (f32, f32)| a.1.min(b.1) - a.0.max(b.0);
        common(across(self), across(other)).min(common(down(self), down(other)))
    }

    fn at(&self, sixteenths: i32) -> Rect {
        let between = |a: i32, b: i32| a + (b - a) * sixteenths / 16;
        let (a, b) = (self.start, self.end);
        Rect::new(
            between(a.x, b.x),
            between(a.y, b.y),
            between(a.width, b.width),
            between(a.height, b.height),
        )
    }

    /// Whether both lie over each other anywhere on their way. Narrow tiles do that for so
    /// short that single moments do not tell.
    fn passes(&self, other: &Self) -> bool {
        let (mut from, mut to) = (0.0f32, 1.0f32);
        // Edges move steadily, so one lies beyond another before or after a certain moment.
        let mut beyond = |a: (i32, i32), b: (i32, i32)| {
            let start = (a.0 - b.0 - TOUCH_PX) as f32;
            let end = (a.1 - b.1 - TOUCH_PX) as f32;
            let meet = start / (start - end);
            match (start > 0.0, end > 0.0) {
                (true, true) => {}
                (false, true) => from = from.max(meet),
                (true, false) => to = to.min(meet),
                (false, false) => to = -1.0,
            }
        };
        let (a, b) = ((self.start, self.end), (other.start, other.end));
        let left = |(s, e): (Rect, Rect)| (s.left(), e.left());
        let right = |(s, e): (Rect, Rect)| (s.right(), e.right());
        let top = |(s, e): (Rect, Rect)| (s.top(), e.top());
        let bottom = |(s, e): (Rect, Rect)| (s.bottom(), e.bottom());
        beyond(right(a), left(b));
        beyond(right(b), left(a));
        beyond(bottom(a), top(b));
        beyond(bottom(b), top(a));
        from < to
    }

    fn covers(&self, other: &Self, sixteenths: i32) -> bool {
        let (a, b) = (self.at(sixteenths), other.at(sixteenths));
        a.right().min(b.right()) - a.left().max(b.left()) > TOUCH_PX
            && a.bottom().min(b.bottom()) - a.top().max(b.top()) > TOUCH_PX
    }

    /// A tile that rests on top of others floats, and one sees them through it.
    pub fn hides(&self, below: &[Self]) -> Hides {
        let is_there = |b: &Self, at| !(b.leaves && at == 16 || b.appears && at == 0);
        let covers = |at| below.iter().any(|b| is_there(b, at) && self.covers(b, at));
        let hides = |at| if covers(at) { 0.0 } else { 1.0 };
        let end = hides(16);
        Hides {
            start: if self.appears { end } else { hides(0) },
            end,
            passes: below.iter().any(|b| self.passes(b)),
        }
    }
}

#[cfg(windows)]
pub struct Glass {
    pub root: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    _wallpaper: SharedThumbHandle,
}

#[cfg(windows)]
impl Glass {
    /// `wallpaper` is a picture of the whole display.
    pub fn new(
        device: &IDCompositionDesktopDevice,
        (wallpaper, thumb): (IDCompositionVisual2, SharedThumbHandle),
    ) -> Result<Self> {
        unsafe {
            let root = device.CreateVisual()?;
            let clip = device.CreateRectangleClip()?;
            root.SetClip(&clip)?;
            root.AddVisual(&wallpaper, false, None)?;
            Ok(Self {
                root,
                clip,
                _wallpaper: thumb,
            })
        }
    }

    pub fn set_radius(&self, radius_px: f32) -> Result<()> {
        apply_clip_radii(&self.clip, radius_px)
    }

    /// Puts it behind a tile, given as left, top, right and bottom edge on the display.
    pub fn place(
        &self,
        device: &IDCompositionDesktopDevice,
        [left, top, right, bottom]: [f32; 4],
        opacity: f32,
    ) -> Result<()> {
        unsafe {
            self.clip.SetLeft2(left)?;
            self.clip.SetTop2(top)?;
            self.clip.SetRight2(right)?;
            self.clip.SetBottom2(bottom)?;
            if opacity >= 1.0 {
                return self.root.SetEffect(None);
            }
            let effect = device.CreateEffectGroup()?;
            effect.SetOpacity2(opacity)?;
            self.root.SetEffect(&effect)
        }
    }

    pub(crate) fn animate(
        &self,
        device: &IDCompositionDesktopDevice,
        (from, to): ([f32; 4], [f32; 4]),
        backing: Backing<'_>,
        timing: SlideTiming,
        begin_qpc: i64,
    ) -> Result<()> {
        let start = backing.at(0.0);
        // DirectComposition shows the last static value until the curve begins.
        self.place(device, from, start)?;
        let curve = |a, b| win_sched::create_curve_animation(device, timing, begin_qpc, a, b);
        unsafe {
            if from[0] != to[0] {
                self.clip.SetLeft(&curve(from[0], to[0])?)?;
            }
            if from[1] != to[1] {
                self.clip.SetTop(&curve(from[1], to[1])?)?;
            }
            if from[2] != to[2] {
                self.clip.SetRight(&curve(from[2], to[2])?)?;
            }
            if from[3] != to[3] {
                self.clip.SetBottom(&curve(from[3], to[3])?)?;
            }
            let effect = device.CreateEffectGroup()?;
            let strength =
                win_sched::create_animation_along(device, timing, begin_qpc, |progress| {
                    backing.at(progress as f32)
                })?;
            win_sched::animate_opacity(&effect, start, &strength)?;
            self.root.SetEffect(&effect)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn way(start: (i32, i32, i32, i32), end: (i32, i32, i32, i32)) -> Passing {
        let rect = |(x, y, w, h)| Rect::new(x, y, w, h);
        Passing {
            start: rect(start),
            end: rect(end),
            fade: (1.0, 1.0),
            appears: false,
            leaves: false,
        }
    }

    const fn hides(start: f32, end: f32, passes: bool) -> Hides {
        Hides { start, end, passes }
    }

    #[test]
    fn tiles_that_change_places_hide_each_other() {
        let below = way((0, 0, 500, 800), (510, 0, 500, 800));
        let above = way((510, 0, 500, 800), (0, 0, 500, 800));
        assert_eq!(above.hides(&[below]), hides(1.0, 1.0, true));
        // The other one has nothing below it.
        assert_eq!(below.hides(&[]), hides(1.0, 1.0, false));
    }

    #[test]
    fn neighbors_that_share_an_edge_never_pass() {
        let left = way((0, 0, 500, 800), (0, 0, 700, 800));
        let right = way((510, 0, 490, 800), (710, 0, 290, 800));
        assert!(!right.hides(&[left]).passes);
        assert!(!left.hides(&[right]).passes);
    }

    #[test]
    fn narrow_tiles_that_meet_only_for_a_moment_pass_too() {
        // Both go to where the other one was, so they are close for a tenth of the way.
        let below = way((0, 0, 50, 800), (2000, 0, 50, 800));
        let above = way((2000, 0, 60, 800), (0, 0, 60, 800));
        let moments = (0..=16).filter(|&at| above.covers(&below, at)).count();
        assert_eq!(moments, 1);
        for gap in 0..125 {
            // Wherever they meet, also between two of those moments.
            let above = way((2000 - gap, 0, 60, 800), (-gap, 0, 60, 800));
            assert!(above.hides(&[below]).passes, "{gap}");
        }
        // One above the other, they go by.
        let lower = way((2000, 810, 60, 800), (0, 810, 60, 800));
        assert!(!lower.hides(&[below]).passes);
        // One comes up from below where the other one was a moment ago.
        let late = way((300, 1700, 60, 800), (300, 0, 60, 800));
        assert!(!late.hides(&[below]).passes);
    }

    /// A tile that lies over another one all the time.
    fn over() -> Veil {
        let tile = way((0, 0, 500, 800), (0, 0, 500, 800));
        Veil::new(tile, &[tile])
    }

    #[test]
    fn the_wallpaper_is_only_there_while_a_tile_lies_over_another_one() {
        let (left, right) = ((0, 0, 500, 800), (510, 0, 500, 800));
        let swap = Veil::new(way(right, left), &[way(left, right)]);
        assert_eq!([0.0, 0.5, 1.0].map(|at| swap.at(at)), [0.0, 1.0, 0.0]);
        // It fades within the last pixels instead of stopping at once.
        let mut last = 1.0;
        for step in 50..=100 {
            let now = swap.at(step as f32 / 100.0);
            assert!(now <= last && last - now < 0.6, "{step}: {last} {now}");
            last = now;
        }
        // The upper one grows over one that has no place any more.
        let mut gone = way((510, 410, 490, 390), (510, 410, 490, 390));
        gone.leaves = true;
        let grows = way((510, 0, 490, 400), (510, 0, 490, 800));
        assert_eq!(Veil::new(grows, &[gone]).at(1.0), 1.0, "it is still there");
        gone.fade = (1.0, 0.0);
        assert_eq!(Veil::new(grows, &[gone]).at(0.8), 1.0);
        assert_eq!(Veil::new(grows, &[gone]).at(1.0), 0.0, "it has faded out");
    }

    /// What one sees where a tile lies on top of another one.
    fn seen(backing: &Backing, progress: f32, (below, wallpaper, tile): (f32, f32, f32)) -> f32 {
        let over = |upper: f32, lower: f32, opacity: f32| lower + (upper - lower) * opacity;
        let opacity = over(backing.opacity.1, backing.opacity.0, progress);
        over(tile, over(wallpaper, below, backing.at(progress)), opacity)
    }

    #[test]
    fn a_new_window_never_lights_up_between_dark_ones() {
        let veil = over();
        for window in [0.5, 0.76, 0.92, 1.0] {
            for start in [0.0, 0.3, 0.6] {
                let opens = Backing {
                    veil: &veil,
                    hides: (1.0, 1.0),
                    fade: (start, 1.0),
                    opacity: (start * window, window),
                };
                // A dark window opens on top of a dark one, with a bright wallpaper behind.
                let colors = (30.0, 200.0, 20.0);
                let done = seen(&opens, 1.0, colors);
                for step in 0..=20 {
                    let progress = step as f32 / 20.0;
                    let fade = start + (1.0 - start) * progress;
                    let wanted = 30.0 + (done - 30.0) * fade;
                    let shown = seen(&opens, progress, colors);
                    assert!((shown - wanted).abs() < 0.1, "{window} {start} {progress}");
                }
            }
        }
    }

    #[test]
    fn a_tile_that_is_there_already_hides_those_below_it_at_once() {
        let veil = over();
        let moves = Backing {
            veil: &veil,
            hides: (1.0, 1.0),
            fade: (1.0, 1.0),
            opacity: (0.92, 0.76),
        };
        let floats = Backing {
            hides: (1.0, 0.0),
            ..moves
        };
        for (progress, left) in [(0.0, 1.0), (0.5, 0.5), (1.0, 0.0)] {
            assert_eq!(moves.at(progress), 1.0);
            assert_eq!(floats.at(progress), left);
        }
    }

    #[test]
    fn a_floating_window_shows_what_is_below_it() {
        let tile = way((0, 0, 1000, 800), (0, 0, 1000, 800));
        let moved = way((100, 100, 400, 300), (500, 300, 400, 300));
        assert_eq!(moved.hides(&[tile]), hides(0.0, 0.0, true));
        // A tile that starts to float, and one that goes back between the others.
        let (left, wide) = ((0, 0, 500, 800), (0, 0, 1000, 800));
        let floats = way((510, 0, 490, 800), (300, 200, 500, 400));
        assert_eq!(floats.hides(&[way(left, wide)]), hides(1.0, 0.0, true));
        let lands = way((300, 200, 500, 400), (510, 0, 490, 800));
        assert_eq!(lands.hides(&[way(wide, left)]), hides(0.0, 1.0, true));
    }

    #[test]
    fn what_comes_or_goes_below_a_tile_never_shines_through() {
        // A layout without a place for the lower one, and the way back.
        let lower = (510, 410, 490, 390);
        let (small, large) = ((510, 0, 490, 400), (510, 0, 490, 800));
        let mut gone = way(lower, lower);
        gone.leaves = true;
        assert_eq!(way(small, large).hides(&[gone]), hides(1.0, 1.0, true));
        let mut back = way(lower, lower);
        back.appears = true;
        assert_eq!(way(large, small).hides(&[back]), hides(1.0, 1.0, true));
    }

    #[test]
    fn a_new_window_hides_those_that_make_room_for_it() {
        let old = way((0, 0, 1000, 800), (0, 0, 500, 800));
        let mut new = way((520, 40, 470, 720), (510, 0, 490, 800));
        new.appears = true;
        assert_eq!(new.hides(&[old]), hides(1.0, 1.0, true));
        // A dialog on top of it does not.
        let mut dialog = way((520, 240, 270, 320), (510, 200, 290, 400));
        dialog.appears = true;
        let still = way((0, 0, 1000, 800), (0, 0, 1000, 800));
        assert_eq!(dialog.hides(&[still]), hides(0.0, 0.0, true));
    }
}

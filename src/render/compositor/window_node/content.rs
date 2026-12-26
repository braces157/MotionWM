//! Where the content of a page is while its tile gets another size.
//!
//! An app lays its page out for one size of the window. Side bars and headings stay at the
//! left edge, and the rest often moves by half of what the window grows. A picture that
//! stands in for the app in a tile of another size moves its content the same way.
//!
//! When the picture of the next layout takes over, both show the same text at the same
//! place, and go on together to where the app has put it. So the text glides, even if the
//! first picture was on a wrong way until then.

use crate::render::compositor::validation::{Hangs, Hold, Layout, Middle, Shift, Title};
use std::collections::VecDeque;

/// How far content is from its place in the picture, for every length of the tile.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct Path {
    /// The length of the tile and the distance at two moments, with a line between them.
    pub from: (i32, i32),
    pub to: (i32, i32),
}

impl Path {
    pub fn at(self, tile: f32) -> f32 {
        let (length, distance) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        if length == 0 {
            return self.to.1 as f32;
        }
        let way = (tile - self.from.0 as f32) * distance as f32 / length as f32;
        // A part of a pixel would blur the text.
        self.from.1 as f32 + way.floor()
    }

    fn stays(self) -> bool {
        self.from.1 == 0 && self.to.1 == 0
    }

    /// The largest distance to the right.
    pub(super) fn most(self) -> i32 {
        self.from.1.max(self.to.1)
    }

    /// Whether the tile gets past the end of a picture of this length.
    pub(super) fn leaves_gap(self, len: i32) -> bool {
        [self.from, self.to].iter().any(|end| end.0 - len > end.1)
    }
}

/// The size of a tile, and how far the content is from its place in the picture then.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Moment {
    pub tile: (i32, i32),
    pub moved: (i32, i32),
}

/// How a picture is cut, so that its content can move away from what stays.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Cut {
    pub left: i32,
    pub top: i32,
    pub bottom: i32,
    pub title: Option<Title>,
    /// Set if it hangs at the lower edge.
    pub hangs: Option<Hangs>,
    /// `None` on an axis where nothing moves.
    pub across: Option<Path>,
    pub down: Option<Path>,
}

impl Cut {
    /// `None` if the content stays at its place all the time.
    fn new(middle: &Middle, from: Moment, to: Moment) -> Option<Self> {
        let path =
            |from: (i32, i32), to: (i32, i32)| Some(Path { from, to }).filter(|p| !p.stays());
        let across = path((from.tile.0, from.moved.0), (to.tile.0, to.moved.0));
        let down = path((from.tile.1, from.moved.1), (to.tile.1, to.moved.1));
        // A bar at the lower edge moves along with that, whatever the rest does. So does what
        // is below a list.
        let has_bar = middle.hangs.is_some() && middle.bottom > 0;
        let gets_higher = from.tile.1 != to.tile.1;
        let hangs = middle
            .hangs
            .filter(|hangs| down.is_some() || gets_higher && hangs.bars != (0, 0));
        (across.is_some() || down.is_some() || has_bar || hangs.is_some()).then_some(Self {
            left: if across.is_some() || hangs.is_some() {
                middle.left
            } else {
                0
            },
            top: if across.is_some() || down.is_some() {
                middle.top
            } else {
                0
            },
            bottom: middle.bottom,
            title: middle.title.filter(|title| {
                // Content that only goes up or down leaves a field in the title bar where it is.
                let is_free = title.is_page && title.is_empty || title.peak.is_some();
                across.is_some() || down.is_some() && is_free
            }),
            hangs,
            across,
            down,
        })
    }

    /// For a tile that goes from one size to another. `seen` is where the content is now, if
    /// the picture is on screen already.
    pub fn between(
        way: &Way,
        size: (i32, i32),
        (from, to): ((i32, i32), (i32, i32)),
        seen: Option<(i32, i32)>,
    ) -> Option<Self> {
        let moment = |tile| Moment {
            tile,
            moved: way.moved_in(size, tile),
        };
        let mut start = moment(from);
        if let Some(moved) = seen {
            start.moved = moved;
        }
        Self::new(&way.middle, start, moment(to))
    }

    /// For a picture that takes over from `old` in a tile that only passes its size. The
    /// content is where `old` has it `now`, and goes on to where the app would have put it
    /// in a window of the size `end`.
    pub fn passing(
        (old, new): (&Layout, &Layout),
        shift: &Shift,
        now: Moment,
        way: Option<&Way>,
        end: (i32, i32),
    ) -> Option<Self> {
        let by = moves_by(old, new, shift);
        let start = Moment {
            tile: now.tile,
            moved: (now.moved.0 - by.0, now.moved.1 - by.1),
        };
        // Without a way, it stays at its place in the picture.
        let (parts, moved) = match way {
            Some(way) => (way.middle, way.moved_in(new.page.size(), end)),
            None => (new.parts(&shift.back()), (0, 0)),
        };
        Self::new(&parts, start, Moment { tile: end, moved })
    }
}

/// How content goes along one axis while its window gets longer or shorter.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Goes {
    Stays,
    /// It is in the middle, and has this much room until it is at the edge. Text that is as
    /// wide as its window has less than none: it only moves once the window has got wider by
    /// twice of what is missing.
    Half {
        room: i32,
    },
    /// It keeps its distance from the far edge.
    Along,
    /// The app has already put it there in a window of this length.
    Seen {
        length: i32,
        moved: i32,
    },
}

impl Goes {
    /// How far it is from its place in a window of the length `from` if that is `to` now.
    fn moved(self, from: i32, to: i32) -> i32 {
        match self {
            Self::Half { room } => ((to - from).div_euclid(2) + room).max(0) - room.max(0),
            Self::Along => to - from,
            Self::Seen { length, moved } if length != from => {
                ((to - from) as f32 * moved as f32 / (length - from) as f32).round() as i32
            }
            Self::Stays | Self::Seen { .. } => 0,
        }
    }
}

/// How the content of a picture goes to its place in a window of another size.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Way {
    /// How the picture is cut for that.
    pub middle: Middle,
    pub goes: (Goes, Goes),
    /// The app was in a window of that size before. Otherwise it is what others tell.
    pub is_seen: bool,
}

impl Way {
    /// `parts` is how the page is cut that was at `next` in another window.
    fn seen(parts: Middle, next: Moment) -> Self {
        let seen = |length, moved| Goes::Seen { length, moved };
        Self {
            middle: parts,
            goes: (
                seen(next.tile.0, next.moved.0),
                seen(next.tile.1, next.moved.1),
            ),
            is_seen: true,
        }
    }

    fn moved_in(&self, size: (i32, i32), tile: (i32, i32)) -> (i32, i32) {
        (
            self.goes.0.moved(size.0, tile.0),
            self.goes.1.moved(size.1, tile.1),
        )
    }
}

/// How two pictures of a page move on together after one has taken over from the other.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Together {
    pub old: Option<Cut>,
    pub new: Option<Cut>,
}

impl Together {
    /// The content of `old` is `now.moved` from its place at this moment.
    pub fn new(old: &Layout, new: &Layout, shift: &Shift, now: Moment) -> Self {
        let by = moves_by(old, new, shift);
        let moved = |x: i32, y: i32| (now.moved.0 + x, now.moved.1 + y);
        let end = |moved| Moment {
            tile: new.page.size(),
            moved,
        };
        let start = Moment {
            tile: now.tile,
            moved: moved(-by.0, -by.1),
        };
        Self {
            old: Cut::new(&old.parts(shift), now, end(by)),
            new: Cut::new(&new.parts(&shift.back()), start, end((0, 0))),
        }
    }
}

/// How far the content has moved between two sizes of the window.
fn moves_by(old: &Layout, new: &Layout, shift: &Shift) -> (i32, i32) {
    let higher = new.page.size().1 - old.page.size().1;
    let down = match shift.hold {
        Hold::Middle => higher.div_euclid(2),
        Hold::Bottom { .. } if shift.hold.bar().is_none() && shift.aside == 0 => higher,
        Hold::Bottom { .. } | Hold::Top => 0,
    };
    (shift.by, down)
}

/// How the pages of one window have moved so far. Pages of the same app have the same
/// columns, so the next one will move like that, too.
#[derive(Default)]
pub struct Ways {
    seen: VecDeque<SeenWay>,
    /// The last page of every size, the newest first.
    pages: VecDeque<Layout>,
}

struct SeenWay {
    layout: Layout,
    next: Moment,
    shift: Shift,
}

/// One side of a window.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Side {
    Width,
    Height,
}

impl Side {
    fn of(self, (width, height): (i32, i32)) -> i32 {
        match self {
            Self::Width => width,
            Self::Height => height,
        }
    }
}

impl SeenWay {
    fn hangs(&self) -> bool {
        matches!(self.shift.hold, Hold::Bottom { .. })
    }

    /// Whether another page of this size is cut like the one it was seen in.
    fn is_of(&self, layout: &Layout) -> bool {
        // A low window shows too little to compare what is where.
        if layout.page.is_same_layout(&self.layout.page) {
            return true;
        }
        let shift = layout.shift_to(&self.layout);
        let stays = shift.is_some_and(|s| moves_by(layout, &self.layout, &s) == (0, 0));
        // The messages of a chat can have changed too much to tell.
        stays
            || matches!(self.shift.hold, Hold::Bottom { old, .. } if layout.ends_like(&self.layout, &old))
    }

    /// Whether it says how content goes in a window of any length. If it has stayed where it is
    /// in a smaller one, there may just have been no room.
    fn tells(&self, side: Side) -> bool {
        let (from, to) = (side.of(self.layout.page.size()), side.of(self.next.tile));
        to > from || to < from && (side.of(self.next.moved) != 0 || self.hangs())
    }
}

impl Ways {
    /// A few sizes of a window, in both directions.
    const MOST: usize = 24;
    const MOST_PAGES: usize = 6;
    /// So many pages of other sizes are compared with a new one.
    const MOST_COMPARED: usize = 2;

    /// Remembers a page that takes over from another one, and how its content moves then.
    pub fn meet(&mut self, old: &Layout, new: &Layout, shift: Option<Shift>) {
        if let Some(shift) = shift {
            self.learn(old, new, shift);
        }
        for page in [old, new] {
            self.pages.retain(|p| !p.fits(page));
            self.pages.push_front(page.clone());
        }
        self.pages.truncate(Self::MOST_PAGES);
        self.recall(new);
    }

    /// Compares a page with earlier ones if the last change of its window has not told how it
    /// goes in a wider or in a higher one.
    fn recall(&mut self, page: &Layout) {
        let (size, least) = (page.page.size(), 2 * page.page.cell_px());
        let is_other = |w: &SeenWay| w.layout.fits(page) && !w.is_of(page);
        self.seen.retain(|w| !is_other(w));
        for side in [Side::Height, Side::Width] {
            let tells = |w: &SeenWay| w.layout.fits(page) && w.tells(side);
            let is_known = |other: (i32, i32)| {
                let mut seen = self.seen.iter().filter(|w| w.layout.fits(page));
                seen.any(|w| w.next.tile == other)
            };
            let mut others: Vec<Layout> = self.pages.iter().cloned().collect();
            others.retain(|other| {
                let is_comparable = other.page.dpi() == page.page.dpi();
                let other = other.page.size();
                let is_longer = (side.of(other) - side.of(size)).abs() >= least;
                is_comparable && is_longer && !is_known(other)
            });
            // One that differs only in that is easier to compare.
            others.sort_by_key(|other| {
                let other = other.page.size();
                other.0 != size.0 && other.1 != size.1
            });
            for other in others.iter().take(Self::MOST_COMPARED) {
                if self.seen.iter().any(tells) {
                    break;
                }
                if let Some(shift) = page.shift_to(other) {
                    self.learn(page, other, shift);
                }
            }
        }
    }

    pub fn learn(&mut self, old: &Layout, new: &Layout, shift: Shift) {
        if old.page.size() == new.page.size() {
            return;
        }
        let by = moves_by(old, new, &shift);
        for (from, to, moved, shift) in [
            (new, old, (-by.0, -by.1), shift.back()),
            (old, new, by, shift),
        ] {
            let tile = to.page.size();
            self.seen
                .retain(|w| !w.layout.fits(from) || w.next.tile != tile);
            self.seen.push_front(SeenWay {
                layout: from.clone(),
                next: Moment { tile, moved },
                shift,
            });
        }
        self.seen.truncate(Self::MOST);
    }

    /// The way of a page to its place in a window of the size `next`. `None` if it stays, or
    /// if nothing is known.
    pub fn of(&self, layout: &Layout, next: (i32, i32)) -> Option<Way> {
        let exact = |w: &SeenWay| w.next.tile == next;
        // It keeps its distance from the lower edge at any height.
        if next.1 != layout.page.size().1 {
            let hanging = self.known(layout, |w| w.hangs() && exact(w));
            let hanging = hanging.or_else(|| self.known(layout, SeenWay::hangs));
            if let Some(known) = hanging
                && let Hold::Bottom { old, .. } = known.shift.hold
                && layout.hangs_like(&known.layout, &old)
            {
                return Some(self.hanging(layout, known, next));
            }
        }
        if let Some(known) = self.known(layout, |w| !w.hangs() && exact(w)) {
            return Some(Way::seen(layout.parts(&known.shift), known.next));
        }
        let (across, down) = (self.across(layout), self.down(layout));
        let goes = |way: Option<(Middle, Goes)>| way.map_or(Goes::Stays, |way| way.1);
        Some(Way {
            middle: across.or(down)?.0,
            goes: (goes(across), goes(down)),
            is_seen: false,
        })
    }

    /// The last one with a page of this size, if this one is like that.
    fn known(&self, layout: &Layout, is: impl Fn(&SeenWay) -> bool) -> Option<&SeenWay> {
        let mut own = self.seen.iter().filter(|w| w.layout.fits(layout));
        own.find(|w| is(w)).filter(|w| w.is_of(layout))
    }

    /// How the content of a page goes in a wider or narrower window, and how the page is cut
    /// for that. `None` if it stays.
    fn across(&self, layout: &Layout) -> Option<(Middle, Goes)> {
        let width = layout.page.size().0;
        let is_other = |w: &SeenWay| w.next.tile.0 != width;
        // One in which it has moved tells more than one in which it has not.
        let known = self.known(layout, |w| is_other(w) && w.next.moved.0 != 0);
        let known = known.or_else(|| self.known(layout, is_other));
        let rule = || {
            let middle = layout.middle?;
            let room = middle.slack.0?;
            Some((middle, Goes::Half { room }))
        };
        let Some(known) = known else {
            return rule();
        };
        let moved = known.next.moved.0;
        let half = (known.next.tile.0 - width).div_euclid(2);
        let parts = layout.parts(&known.shift);
        let room = match moved {
            0 => return None,
            _ if (moved - half).abs() <= 1 => parts.slack.0.unwrap_or(width / 2),
            // Until some width it is at the edge.
            _ if (0..half).contains(&moved) => moved - half,
            _ if (half..0).contains(&moved) => -moved,
            _ => return rule(),
        };
        Some((parts, Goes::Half { room }))
    }

    /// The same for a higher or lower window, if nothing hangs at the lower edge.
    fn down(&self, layout: &Layout) -> Option<(Middle, Goes)> {
        let is_other = |w: &SeenWay| !w.hangs() && w.next.tile.1 != layout.page.size().1;
        let known = self.known(layout, is_other);
        let (middle, room) = match known {
            Some(known) if known.shift.hold == Hold::Middle => {
                let parts = layout.parts(&known.shift);
                (parts, parts.slack.1?)
            }
            Some(known) if known.tells(Side::Height) => return None,
            _ => (layout.middle?, layout.middle?.slack.1?),
        };
        Some((middle, Goes::Half { room }))
    }

    /// The way of a page of which a part hangs at the lower edge, as `known` has shown.
    fn hanging(&self, layout: &Layout, known: &SeenWay, next: (i32, i32)) -> Way {
        let parts = layout.parts(&known.shift);
        if known.next.tile == next {
            return Way::seen(parts, known.next);
        }
        let way = |middle, goes| Way {
            middle,
            goes,
            is_seen: false,
        };
        let down = match known.next.moved.1 {
            0 => Goes::Stays,
            _ => Goes::Along,
        };
        // In a window of another width it can move across as well.
        let Some((middle, across)) = self.across(layout) else {
            return way(parts, (Goes::Stays, down));
        };
        if known.shift.aside > 0 {
            let hangs = parts.hangs;
            return way(Middle { hangs, ..middle }, (across, down));
        }
        if let Some(bottom) = known.shift.hold.bar() {
            // A bar below it does not.
            let down = self.down(layout).map_or(Goes::Stays, |down| down.1);
            return way(Middle { bottom, ..middle }, (across, down));
        }
        let title = middle.title.map(|title| Title {
            is_page: false,
            peak: None,
            ..title
        });
        let middle = Middle {
            left: middle.left,
            title,
            ..parts
        };
        way(middle, (across, down))
    }
}

#[cfg(test)]
mod tests {
    use super::super::fitted::Margins;
    use super::*;
    use crate::render::compositor::validation::page_tests::drawn;
    use crate::render::compositor::validation::{EarlierPage, PageMap, PageTracker};

    fn middle(across: Option<i32>, down: Option<i32>) -> Middle {
        Middle {
            left: 200,
            top: 60,
            bottom: 0,
            slack: (across, down),
            title: None,
            by_row: false,
            hangs: None,
        }
    }

    fn layout(size: (i32, i32), columns: &[(i32, i32)]) -> Layout {
        Layout::new(PageMap::with_columns(size, columns))
    }

    fn rule(across: Option<i32>, down: Option<i32>) -> Way {
        let goes = |room: Option<i32>| room.map_or(Goes::Stays, |room| Goes::Half { room });
        Way {
            middle: middle(across, down),
            goes: (goes(across), goes(down)),
            is_seen: false,
        }
    }

    #[test]
    fn content_in_the_middle_moves_by_half_until_there_is_no_room() {
        let size = (1000, 800);
        let across = |tile: i32, slack| {
            let ends = (size, (tile, 800));
            let cut = Cut::between(&rule(Some(slack), None), size, ends, None)?;
            assert_eq!(cut.down, None);
            Some(cut.across?.at(tile as f32))
        };
        assert_eq!(across(1400, 90), Some(200.0));
        assert_eq!(across(900, 90), Some(-50.0));
        assert_eq!(across(700, 90), Some(-90.0));
        assert_eq!(across(700, 0), None, "nothing moves");
        let down = Cut::between(&rule(None, Some(300)), size, (size, (1000, 600)), None);
        let down = down.expect("it moves up");
        assert_eq!((down.left, down.across), (0, None));
        assert_eq!(down.down.map(|path| path.at(700.0)), Some(-50.0));
    }

    /// Its first picture shows the tile in another size than it was taken in.
    #[test]
    fn an_interruption_goes_on_from_what_is_on_screen() {
        let size = (1000, 800);
        let ends = ((1200, 800), (1000, 800));
        let seen = |x| Cut::between(&rule(Some(400), None), size, ends, Some((x, 0)));
        let path = seen(100).and_then(|cut| cut.across).expect("on its way");
        assert_eq!(path.at(1200.0), 100.0);
        assert_eq!(path.at(1000.0), 0.0);
        assert_eq!(seen(0), None, "it is there already");
        // Without anything on screen it starts where the app would have put it.
        let new = Cut::between(&rule(Some(400), None), size, ends, None).unwrap();
        assert_eq!(new.across.unwrap().at(1200.0), 100.0);
    }

    #[test]
    fn both_pictures_show_the_same_text_at_the_same_place() {
        let page = |size, text| layout(size, &[(16, 180), (text, text + 300)]);
        let (old, new) = (page((1000, 800), 260), page((1500, 800), 460));
        let shift = old.shift_to(&new).expect("the same page");
        assert_eq!(shift.by, 200);
        for (tile, moved) in [(1000, 0), (1200, 100), (1200, 0), (1350, 175), (1500, 0)] {
            let now = Moment {
                tile: (tile, 800),
                moved: (moved, 0),
            };
            let both = Together::new(&old, &new, &shift, now);
            let at = |cut: Option<Cut>, width: i32| {
                cut.and_then(|cut| cut.across)
                    .map_or(0.0, |path| path.at(width as f32))
            };
            // Nothing jumps, unless the tile is there already.
            if tile < 1500 {
                assert_eq!(at(both.old, tile), moved as f32);
                for width in (tile..=1500).step_by(37) {
                    let apart = 200.0 + at(both.new, width) - at(both.old, width);
                    assert_eq!(apart, 0.0, "{tile} {moved} at {width}");
                }
            }
            assert_eq!(at(both.new, 1500), 0.0, "it ends where the app has put it");
        }
    }

    /// A key stays down: the tile goes on while the app paints one size after the other.
    #[test]
    fn content_goes_on_at_its_pace_in_a_picture_that_the_tile_only_passes() {
        let page = |width: i32, text: i32| {
            let columns = [(16, 180), (text, text + 300)];
            layout((width, 800), &columns)
        };
        let middle = |width: i32| page(width, 300 + (width - 1000) / 2);
        for (from, size, end) in [(1000, 1200, 1500), (1500, 1300, 1000), (1000, 1200, 1210)] {
            let (old, new) = (middle(from), middle(size));
            let shift = old.shift_to(&new).expect("the same page");
            let mut ways = Ways::default();
            ways.learn(&old, &new, shift);
            let way = ways.of(&new, (end, 800));
            // It can take over right before or behind its own size, or anywhere else.
            for off in [-90, -7, -1, 0, 1, 2, 9, 60] {
                let tile = (size + off).clamp(from.min(end), from.max(end));
                let now = Moment {
                    tile: (tile, 800),
                    moved: ((tile - from).div_euclid(2), 0),
                };
                let cut = Cut::passing((&old, &new), &shift, now, way.as_ref(), (end, 800));
                let across = cut.and_then(|cut| cut.across).expect("it moves");
                for width in tile.min(end)..=tile.max(end) {
                    let place = (width - size) as f32 / 2.0;
                    let apart = across.at(width as f32) - place;
                    assert!(apart.abs() <= 1.0, "{size} {off}: {apart} at {width}");
                }
            }
        }

        // Text at the left edge has nowhere to go.
        let (old, new) = (page(1000, 220), page(1200, 220));
        let shift = old.shift_to(&new).expect("the same page");
        let now = Moment {
            tile: (1201, 800),
            moved: (0, 0),
        };
        assert_eq!(
            Cut::passing((&old, &new), &shift, now, None, (1500, 800)),
            None
        );
    }

    fn chat(height: i32, topic: i32) -> Layout {
        Layout::new(PageMap::chat((1000, height), topic))
    }

    #[test]
    fn a_chat_moves_as_far_as_its_lower_edge() {
        for (low, high) in [(500, 900), (900, 500), (611, 1202)] {
            let (old, new) = (chat(low, 1), chat(high, 1));
            let shift = old.shift_to(&new).expect("the same chat");
            assert!(matches!(shift.hold, Hold::Bottom { .. }), "{shift:?}");
            let now = Moment {
                tile: (1000, low),
                moved: (0, 0),
            };
            let both = Together::new(&old, &new, &shift, now);
            let at = |cut: Option<Cut>, height: i32| {
                cut.and_then(|cut| cut.down)
                    .map_or(0.0, |path| path.at(height as f32))
            };
            let by = high - low;
            for height in (low.min(high)..=low.max(high)).step_by(37) {
                // The last message keeps its distance from the edge in both pictures.
                assert!((at(both.old, height) - (height - low) as f32).abs() <= 1.0);
                assert!((at(both.new, height) - (height - high) as f32).abs() <= 1.0);
            }
            assert_eq!(both.old.and_then(|cut| cut.down).map(|p| p.to.1), Some(by));
            assert_eq!(both.old.and_then(|cut| cut.across), None);
            let hangs = both
                .new
                .and_then(|cut| cut.hangs)
                .expect("it is cut for that");
            assert_eq!((hangs.bars, hangs.over), ((53, 0), false));
        }
    }

    #[test]
    fn a_chat_hangs_at_every_height_once_it_was_seen() {
        let mut ways = Ways::default();
        let (old, new) = (chat(500, 1), chat(900, 1));
        assert_eq!(ways.of(&old, (1000, 900)), None);
        ways.learn(&old, &new, old.shift_to(&new).unwrap());
        // It has gone on since then.
        let later = chat(500, 4);
        for height in [900, 700, 1300, 400] {
            let way = ways.of(&later, (1000, height)).expect("it is known");
            let moved = way.moved_in((1000, 500), (1000, height));
            assert_eq!(moved, (0, height - 500));
            let ends = ((1000, 500), (1000, height));
            let cut = Cut::between(&way, (1000, 500), ends, None).expect("it moves");
            assert!(cut.hangs.is_some() && cut.left > 190 && cut.across.is_none());
        }
        // A tile of the same height leaves it where it is.
        assert_eq!(ways.of(&later, (1300, 500)), None);
        // Another page of this size has another way.
        let other = layout((1000, 500), &[(16, 180), (260, 560)]);
        assert_eq!(ways.of(&other, (1000, 900)), None);
    }

    /// It hangs on both displays, and what is known from one does not get lost on the other.
    #[test]
    fn a_chat_can_have_the_same_size_on_displays_of_different_scale() {
        let chat = |height, dpi| Layout::new(PageMap::scaled_chat((1000, height), dpi));
        let mut ways = Ways::default();
        let learn = |ways: &mut Ways, dpi| {
            let (old, new) = (chat(500, dpi), chat(900, dpi));
            ways.meet(&old, &new, old.shift_to(&new));
        };
        let moved = |ways: &Ways, dpi| {
            let way = ways.of(&chat(500, dpi), (1000, 900))?;
            Some(way.moved_in((1000, 500), (1000, 900)))
        };
        learn(&mut ways, 144);
        assert_eq!(moved(&ways, 96), None, "its cells have another size");
        assert_eq!(moved(&ways, 144), Some((0, 400)));
        learn(&mut ways, 96);
        for dpi in [96, 144] {
            assert_eq!(moved(&ways, dpi), Some((0, 400)), "{dpi}");
        }
    }

    /// Some apps have windows that are smaller than anything that a page consists of.
    #[test]
    fn pages_of_any_size_and_scale_can_be_compared() {
        let sizes = [
            (1000, 500),
            (1000, 900),
            (640, 360),
            // Nothing smaller is compared. This is a single cell at 175%.
            (31, 31),
            (30, 400),
            (900, 31),
            (75, 60),
        ];
        let page = |dpi: u32| sizes.map(|size| Layout::new(PageMap::scaled_chat(size, dpi)));
        let pages: Vec<_> = [96, 120, 168].into_iter().flat_map(page).collect();
        let mut ways = Ways::default();
        for old in &pages {
            for new in &pages {
                let shift = old.shift_to(new);
                assert!(shift.is_none() || old.page.dpi() == new.page.dpi());
                ways.meet(old, new, shift);
                for next in sizes {
                    ways.of(new, next);
                }
            }
        }
    }

    /// Numbers that look random, but are the same in every run.
    struct Dice(u32);

    impl Dice {
        fn upto(&mut self, sides: i32) -> i32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 % sides as u32) as i32
        }

        fn maybe(&mut self, least: i32, most: i32) -> i32 {
            match self.upto(3) {
                0 => 0,
                _ => least + self.upto(most - least),
            }
        }
    }

    /// An app that looks like no other one. All lengths are physical pixels.
    struct Strange {
        list: i32,
        panel: i32,
        title: i32,
        field: i32,
        profile: i32,
        /// The width of its text in the middle, or 0 if it starts at the left.
        column: i32,
        line: i32,
        hangs: bool,
        has_rules: bool,
        seed: i32,
        boxes: Vec<[i32; 5]>,
    }

    impl Strange {
        fn new(dice: &mut Dice) -> Self {
            Self {
                list: dice.maybe(20, 900),
                panel: dice.maybe(20, 700),
                title: dice.maybe(4, 160),
                field: dice.maybe(4, 500),
                profile: dice.maybe(4, 200),
                column: dice.maybe(30, 1600),
                line: 12 + dice.upto(60),
                hangs: dice.upto(2) == 0,
                has_rules: dice.upto(2) == 0,
                seed: dice.upto(1000),
                boxes: (0..dice.upto(4))
                    .map(|_| {
                        let place = [dice.upto(2700), dice.upto(1700)];
                        let size = [dice.upto(900), dice.upto(900)];
                        [place[0], place[1], size[0], size[1], dice.upto(256)]
                    })
                    .collect(),
            }
        }

        fn luma(&self, (width, height): (i32, i32), x: i32, y: i32) -> u8 {
            let inside = |b: &&[i32; 5]| {
                (b[0]..b[0] + b[2]).contains(&x) && (b[1]..b[1] + b[3]).contains(&y)
            };
            if let Some(found) = self.boxes.iter().find(inside) {
                return found[4] as u8;
            }
            let ink = |x: i32, y: i32, end: i32| {
                let (line, at) = (y.div_euclid(self.line), y.rem_euclid(self.line));
                let long = end - (line * 37 + self.seed).rem_euclid(end.max(1) / 2 + 1);
                let letter = (x / 9 * 73 + line * 151 + self.seed).wrapping_mul(2_654_357) >> 9;
                let is_ink = letter % 6 != 0 && x % 9 < 6 && letter >> (at / 4) & 1 == 1;
                let is_text = at * 2 < self.line && (0..long).contains(&x);
                if is_text && is_ink { 200 } else { 24 }
            };
            if y < self.title {
                return if self.has_rules && y + 2 >= self.title {
                    90
                } else {
                    ink(x - 20, y - 12, 90)
                };
            }
            if x < self.list {
                let from_below = height - self.profile;
                let is_rule = self.has_rules && (y == from_below || x + 2 >= self.list);
                let y = if y >= from_below { y - height } else { y };
                return if is_rule {
                    90
                } else {
                    ink(x - 14, y, self.list - 40) + 9
                };
            }
            if x >= width - self.panel {
                return ink(x - width + self.panel - 12, y, self.panel - 30) + 5;
            }
            let from_below = height - self.field;
            if self.has_rules && (from_below..from_below + 2).contains(&y) {
                return 90;
            }
            let (left, all) = (self.list, width - self.list - self.panel);
            let start = match self.column {
                0 => left + 20,
                column => left + (all - column).max(40) / 2,
            };
            let text = match self.column {
                0 => all - 40,
                column => column.min(all - 40),
            };
            let y = if self.hangs || y >= from_below {
                y - height
            } else {
                y
            };
            ink(x - start, y, text)
        }

        fn page(&self, size: (i32, i32), dpi: u32) -> Layout {
            let luma = |x: u32, y: u32| self.luma(size, x as i32, y as i32);
            Layout::new(drawn((size.0 as u32, size.1 as u32), dpi, luma))
        }
    }

    /// Whatever an app paints, and whatever size its window has. `ROUNDS` and `FIRST` are for
    /// a longer run.
    #[test]
    fn no_page_is_too_strange_to_be_compared() {
        const SIZES: [(i32, i32); 16] = [
            (2729, 1736),
            (2729, 857),
            (2729, 565),
            (1354, 1736),
            (1354, 858),
            (896, 1736),
            (666, 858),
            (992, 1880),
            (992, 933),
            (1012, 460),
            (500, 300),
            (270, 1736),
            (2729, 120),
            (120, 90),
            (20, 700),
            (900, 20),
        ];
        let rounds = std::env::var("ROUNDS").map_or(4, |rounds| rounds.parse().unwrap());
        let first = std::env::var("FIRST").map_or(0, |first| first.parse().unwrap());
        for round in first..first + rounds {
            let mut dice = Dice(round * 7919 + 1);
            let apps = [Strange::new(&mut dice), Strange::new(&mut dice)];
            let kind = dice.upto(6);
            let mut ways = Ways::default();
            let mut before: Vec<EarlierPage> = Vec::new();
            let mut old: Option<Layout> = None;
            for _ in 0..9 {
                let any = |dice: &mut Dice| match dice.upto(4) {
                    0 => (1 + dice.upto(2800), 1 + dice.upto(1900)),
                    _ => SIZES[dice.upto(16) as usize],
                };
                let (mut size, end) = (any(&mut dice), any(&mut dice));
                // A tile often keeps its width or its height.
                match (&old, dice.upto(5)) {
                    (Some(old), 0 | 1) => size.0 = old.page.size().0,
                    (Some(old), 2) => size.1 = old.page.size().1,
                    _ => {}
                }
                // It is on the other display now and then, or shows something else.
                let dpi = if dice.upto(9) == 0 { 120 } else { 168 };
                let new = match kind {
                    0 => Layout::new(PageMap::cover((1 + size.0 * 4 / 7, 1 + size.1 * 4 / 7))),
                    1 => Layout::new(PageMap::chat_in_the_middle(size, 1)),
                    _ => apps[usize::from(dice.upto(9) == 0)].page(size, dpi),
                };
                let size = new.page.size();

                let top = Some(dice.upto(200)).filter(|top| *top < 150);
                let known = before.first().map(|b| b.page.clone());
                let known = known.filter(|_| dice.upto(2) == 0);
                let mut tracker = PageTracker::new(before.clone(), known).with_page_at(top);
                for old in before.iter().map(|b| b.size).chain([size, end]) {
                    tracker.judge_new(&new.page, old, dice.upto(2) == 0);
                    tracker.judge_at(&new.page, old, size.1 - dice.upto(40));
                    tracker.recognizes(&new.page);
                    tracker.shows_page_of(&new.page, old);
                }
                before.insert(
                    0,
                    EarlierPage {
                        size,
                        page: new.page.clone(),
                        is_current: dice.upto(2) == 0,
                        is_recent: dice.upto(2) == 0,
                    },
                );
                before.truncate(3);

                let mut cuts = Vec::new();
                if let Some(old) = &old {
                    let shift = old.shift_to(&new);
                    ways.meet(old, &new, shift);
                    let way = ways.of(&new, end);
                    if let Some(shift) = shift {
                        let now = Moment {
                            tile: any(&mut dice),
                            moved: (dice.upto(300) - 150, dice.upto(300) - 150),
                        };
                        let both = Together::new(old, &new, &shift, now);
                        cuts.push((both.old, old.page.size()));
                        cuts.push((both.new, size));
                        let passing = Cut::passing((old, &new), &shift, now, way.as_ref(), end);
                        cuts.push((passing, size));
                    }
                }
                if let Some(way) = ways.of(&new, end) {
                    cuts.push((Cut::between(&way, size, (size, end), None), size));
                    let seen = Some((dice.upto(90), dice.upto(90)));
                    cuts.push((Cut::between(&way, size, (any(&mut dice), end), seen), size));
                }
                for (cut, size) in cuts {
                    let margins = Margins::new(size, dpi, None).around(cut.as_ref(), size);
                    for cell in margins.cells() {
                        let (x, y, w, h) = margins.sample(cell, size);
                        let is_inside = x >= 0 && y >= 0 && x + w <= size.0 && y + h <= size.1;
                        assert!(
                            w > 0 && h > 0 && is_inside,
                            "{round}: {cell:?} {margins:?} {size:?}"
                        );
                    }
                    margins.moved_in((end.0 as f32, end.1 as f32));
                }
                old = Some(new);
            }
        }
    }

    /// The last change of the window says nothing about the next one then.
    #[test]
    fn earlier_sizes_tell_how_a_page_goes_in_the_other_direction() {
        let mut ways = Ways::default();
        let meet = |ways: &mut Ways, old: &Layout, new: &Layout| {
            ways.meet(old, new, old.shift_to(new));
        };
        let page = |size| Layout::new(PageMap::chat(size, 1));
        meet(&mut ways, &page((1000, 500)), &page((1000, 900)));
        assert_eq!(ways.of(&page((1403, 900)), (1403, 500)), None);
        meet(&mut ways, &page((1000, 900)), &page((1403, 900)));
        let moved = |ways: &Ways, page: &Layout, next| {
            let way = ways.of(page, next).expect("it is known");
            way.moved_in(page.page.size(), next)
        };
        for height in [500, 700, 1300] {
            let moved = moved(&ways, &page((1403, 900)), (1403, height));
            assert_eq!(moved, (0, height - 900));
        }

        // The other way round, and with something in the middle.
        let page = |size| Layout::new(PageMap::article(size, true));
        let mut ways = Ways::default();
        meet(&mut ways, &page((1000, 500)), &page((1400, 500)));
        meet(&mut ways, &page((1400, 500)), &page((1400, 900)));
        let mut old = page((1400, 900));
        old.middle = None;
        assert_eq!(moved(&ways, &old, (1000, 900)), (-200, 0));
        // Another page in between, like after a click on a link.
        let other = layout((1400, 900), &[(16, 180), (230, 900)]);
        meet(&mut ways, &old, &other);
        assert_eq!(ways.of(&other, (1000, 900)), None);
    }

    /// A player that was in a column, in a row, and is half as high as the screen now.
    #[test]
    fn a_cover_that_fills_a_low_window_is_known_to_be_in_the_middle() {
        let page = |size| Layout::new(PageMap::cover(size));
        let px = |logical: i32| logical * 7 / 4;
        let mut ways = Ways::default();
        let steps = [(264, 484), (806, 239), (400, 239)].map(page);
        for pair in steps.windows(2) {
            ways.meet(&pair[0], &pair[1], pair[0].shift_to(&pair[1]));
        }
        // In a row of three it even reaches into its title bar.
        let low = page((806, 157));
        ways.meet(&steps[0], &low, steps[0].shift_to(&low));
        let next = (px(806), px(239));
        let way = ways.of(&low, next).expect("it is known");
        assert_eq!(way.moved_in(low.page.size(), next), (0, 72));
        assert!(way.middle.title.is_some_and(|title| title.peak.is_some()));
        let (now, size) = (&steps[2], steps[2].page.size());
        for next in [(px(400), px(484)), (px(806), px(484)), (px(806), px(239))] {
            let way = ways.of(now, next).expect("it is known");
            let (x, y) = way.moved_in(size, next);
            let half = ((next.0 - size.0) / 2, (next.1 - size.1) / 2);
            assert!((x - half.0).abs() <= 2, "{x} {half:?}");
            assert!((y - half.1).abs() <= 2, "{y} {half:?}");
        }
    }

    /// The column of `PageMap::chat_in_the_middle` and the list next to it leave this much room.
    fn start(width: i32) -> i32 {
        (width - 200 - 48 - 480) / 2
    }

    /// Rows of tiles become columns, and the other way round.
    const BOTH: [[(i32, i32); 2]; 3] = [
        [(820, 1000), (1403, 500)],
        [(1403, 500), (820, 1000)],
        [(803, 500), (1403, 884)],
    ];

    #[test]
    fn a_chat_in_the_middle_goes_across_and_down_at_once() {
        for [from, to] in BOTH {
            let page = |size| Layout::new(PageMap::chat_in_the_middle(size, 1));
            let (old, new) = (page(from), page(to));
            let shift = old.shift_to(&new).expect("the same chat");
            let now = Moment {
                tile: from,
                moved: (0, 0),
            };
            let both = Together::new(&old, &new, &shift, now);
            let at = |path: Option<Path>, length: i32| path.expect("it moves").at(length as f32);
            let (old, new) = (both.old.unwrap(), both.new.unwrap());
            for part in 0..=8 {
                let between = |from: i32, to: i32| from + (to - from) * part / 8;
                let (w, h) = (between(from.0, to.0), between(from.1, to.1));
                for (cut, size) in [(&old, from), (&new, to)] {
                    // The field keeps its distance from the lower edge and from the middle.
                    let down = at(cut.down, h) - (h - size.1) as f32;
                    assert!(down.abs() <= 1.0, "{down} at {h} in {from:?} {to:?}");
                    let across = at(cut.across, w) - (start(w) - start(size.0)) as f32;
                    assert!(across.abs() <= 3.0, "{across} at {w} in {from:?} {to:?}");
                }
            }
            for cut in [&old, &new] {
                let hangs = cut.hangs.expect("it is cut for that");
                assert_eq!((hangs.bars, hangs.over), ((53, 0), false));
            }
        }
    }

    #[test]
    fn a_chat_in_the_middle_is_known_at_any_size_once_it_was_seen() {
        let page = |size, topic| Layout::new(PageMap::chat_in_the_middle(size, topic));
        let mut ways = Ways::default();
        // It has only got higher so far.
        let (old, new) = (page((1403, 500), 1), page((1403, 900), 1));
        ways.learn(&old, &new, old.shift_to(&new).expect("the same chat"));
        let later = page((1403, 500), 4);
        for next in [(820, 1000), (1700, 700), (820, 500)] {
            let way = ways.of(&later, next).expect("it is known");
            let moved = way.moved_in((1403, 500), next);
            let across = moved.0 - (start(next.0) - start(1403));
            assert!(across.abs() <= 1, "{moved:?} in {next:?}");
            assert_eq!(moved.1, next.1 - 500, "{next:?}");
        }
    }

    #[test]
    fn a_profile_below_a_list_stays_at_the_lower_edge_next_to_a_page_in_the_middle() {
        for [from, to] in BOTH {
            let page = |size| Layout::new(PageMap::article(size, true));
            let (old, new) = (page(from), page(to));
            let shift = old.shift_to(&new).expect("the same page");
            let now = Moment {
                tile: from,
                moved: (0, 0),
            };
            let both = Together::new(&old, &new, &shift, now);
            for cut in [both.old, both.new] {
                let cut = cut.expect("it moves");
                assert!(cut.across.is_some() && cut.down.is_none(), "{cut:?}");
                assert_eq!(cut.hangs.map(|hangs| hangs.bars), Some((53, 0)), "{cut:?}");
            }
            // It is known at other sizes then.
            let mut ways = Ways::default();
            ways.learn(&old, &new, shift);
            let next = (from.0 + 200, from.1 + 200);
            let way = ways.of(&old, next).expect("it is known");
            assert_eq!(way.moved_in(from, next), (100, 0));
            assert_eq!(way.middle.hangs.map(|hangs| hangs.bars), Some((53, 0)));
        }
    }

    /// The page next to the list does not follow the right edge of the tile.
    #[test]
    fn a_profile_below_a_list_is_all_that_moves_next_to_a_page_that_stays() {
        let same_width = [(900, 500), (900, 800)];
        for [from, to] in BOTH.into_iter().chain([same_width]) {
            let page = |size| Layout::new(PageMap::article(size, false));
            let (old, new) = (page(from), page(to));
            let shift = old.shift_to(&new).expect("the same page");
            let now = Moment {
                tile: from,
                moved: (0, 0),
            };
            let both = Together::new(&old, &new, &shift, now);
            let mut ways = Ways::default();
            ways.learn(&old, &new, shift);
            let next = (from.0 + 200, from.1 + 200);
            let way = ways.of(&old, next).expect("it is known");
            let known = Cut::between(&way, from, (from, next), None);
            for cut in [both.old, both.new, known] {
                let cut = cut.expect("the profile moves");
                assert_eq!((cut.across, cut.down, cut.top), (None, None, 0), "{cut:?}");
                assert!((190..=210).contains(&cut.left), "{cut:?}");
                let below_list = Hangs {
                    right: 0,
                    bars: (53, 0),
                    over: false,
                };
                assert_eq!(cut.hangs, Some(below_list), "{from:?} {to:?}");
            }
        }
    }

    #[test]
    fn a_window_moves_the_next_page_like_the_last_one() {
        // A side bar and content that moves by less than half.
        let page = |width, text: i32, line: i32| {
            layout((width, 800), &[(16, 180), (text, text + 300 + line)])
        };
        let mut ways = Ways::default();
        let (old, new) = (page(1000, 260, 0), page(1500, 380, 0));
        let shift = old.shift_to(&new).expect("the same page");
        ways.learn(&old, &new, shift);
        let next = page(1000, 260, 90);
        let moved = |page: &Layout, width| {
            let way = ways.of(page, (width, 800))?;
            Some(way.moved_in(page.page.size(), (width, 800)))
        };
        assert_eq!(moved(&next, 1500), Some((120, 0)));
        assert_eq!(moved(&page(1500, 380, 60), 1000), Some((-120, 0)));
        // Text as wide as the window is in the middle of a wider one, once it is wide enough.
        for (width, by) in [(1200, 0), (1260, 0), (1300, 20), (1700, 220)] {
            assert_eq!(moved(&next, width), Some((by, 0)), "{width}");
        }
        for (width, by) in [(1400, -50), (1260, -120), (900, -120)] {
            let wide = page(1500, 380, 60);
            assert_eq!(moved(&wide, width), Some((by, 0)), "{width}");
        }
        // Another page has another way.
        assert_eq!(moved(&page(1000, 420, 0), 1500), None);

        // A page in the middle is so at any size, whatever a single picture says.
        let (old, new) = (page(1000, 300, 0), page(1500, 550, 0));
        ways.learn(&old, &new, old.shift_to(&new).unwrap());
        let way = ways.of(&page(1000, 300, 30), (1250, 800)).unwrap();
        assert_eq!(way.moved_in((1000, 800), (1250, 800)), (125, 0));
        // And one that stays does so, too.
        let (old, new) = (page(1000, 220, 0), page(1500, 220, 0));
        ways.learn(&old, &new, old.shift_to(&new).unwrap());
        let mut same = page(1000, 220, 0);
        same.middle = Some(middle(Some(100), None));
        assert_eq!(ways.of(&same, (1250, 800)), None);
    }
}

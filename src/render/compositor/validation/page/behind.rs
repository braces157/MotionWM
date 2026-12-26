//! Finds lines that go on behind the edge that a window had before.
//!
//! An editor or a terminal cuts its long lines off. A larger window shows a bit more of
//! them and is the same otherwise, so comparing both pages does not tell whether the app is
//! done. But until it is, Chromium keeps the new part of the window flat. So whatever goes
//! on there has been painted for the new size.
//!
//! In a browser that can also be a side panel, which is quicker than the page. An app
//! without bars of a browser has nothing like that, so anything at all there is proof.

use super::{BORDER_LOGICAL_PX, EarlierPage, PARTS, PageMap, STRUCTURE};
use crate::render::compositor::window_node::fitted::border_px;
use std::ops::Range;

/// How many cells behind the old edge count.
const REACH: u32 = 3;
/// So many of them with something in them prove it: one line that goes on for a word, or
/// the first letter of some lines.
const FEW: usize = 3;
/// If only the page can draw there, a short word is enough.
const FEW_ALONE: usize = 2;
/// Above the page of a window without the bars of a browser is a title bar at most.
const TITLE_BAR_LOGICAL_PX: i32 = 48;
/// Chromium counts in logical pixels, so an old page can end a bit lower than its window.
const ROUNDING_PX: i32 = 3;

impl PageMap {
    /// Whether lines go on behind the edges of all smaller windows whose page this could be.
    /// The page starts at the pixel row `top`. A browser draws what is above it early.
    /// The window had the size `last` before.
    pub(super) fn goes_on_behind(
        &self,
        before: &[EarlierPage],
        last: (i32, i32),
        top: Option<i32>,
    ) -> bool {
        let is_alone = self.is_alone(top);
        let top = self.first_row(top);
        let size = self.size();
        let is_smaller = |b: &&EarlierPage| b.size.0 < size.0 || b.size.1 < size.1;
        let looks_like = |b: &&EarlierPage| match self.has_page_of(&b.page, b.size) {
            None if is_alone => self.shows_words_of(&b.page, b.size),
            known => known == Some(true),
        };
        let mut older = before
            .iter()
            .filter(is_smaller)
            .filter(looks_like)
            .peekable();
        older.peek().is_some()
            && older.all(|b| {
                // The app can be done with the last size, even if nobody has seen that.
                let later = |old: i32, last: i32, now: i32| match last < now {
                    true => old.max(last),
                    false => old,
                };
                let edge = (
                    later(b.size.0, last.0, size.0),
                    later(b.size.1, last.1, size.1),
                );
                self.goes_right(b, edge.0, top)
                    .max(self.goes_down(b, edge.1))
                    >= FEW
                    || is_alone && self.drawn_behind(edge, top) >= FEW_ALONE
            })
    }

    /// Whether there is anything at all behind the edges that the window had in an earlier
    /// picture, even if that is only the last letter of one line. Bars of a browser would be.
    pub(super) fn has_more_than(&self, old: &EarlierPage, top: Option<i32>) -> bool {
        let row = self.first_row(top);
        // A window that is smaller than a cell shows nothing.
        let has_cells = |page: &Self| page.grid.len() > 0;
        self.is_alone(top)
            && has_cells(self)
            && has_cells(&old.page)
            && (self.drawn_behind(old.size, row) > 0
                || self.goes_right(old, old.size.0, row) > 0
                || self.goes_down(old, old.size.1) > 0)
    }

    /// Whether the page starts right below the title bar of its window, if there is one.
    fn is_alone(&self, top: Option<i32>) -> bool {
        top.is_some_and(|top| top * 96 <= TITLE_BAR_LOGICAL_PX * self.dpi.max(96) as i32)
    }

    /// How many of the cells that lie completely behind these edges have something in them.
    fn drawn_behind(&self, edge: (i32, i32), top: u32) -> usize {
        let (border, cell) = (border_px(self.dpi), self.cell_px());
        let size = self.size();
        let behind = |edge: i32, now: i32| {
            move |at: i32| at >= edge + ROUNDING_PX && at + cell <= now - border
        };
        // The outermost cells can hold the border and what lies behind round corners.
        let inside = |count: u32| 1..count.saturating_sub(1);
        let (cols, rows) = (
            inside(self.grid.cols),
            top..self.grid.rows.saturating_sub(1),
        );
        let is_right = behind(edge.0, size.0);
        let right = (0..self.grid.cols)
            .filter(|&x| is_right(x as i32 * cell))
            .map(|x| rows.clone().filter(|&y| self.is_ink(x, y)).count());
        let is_below = behind(edge.1, size.1);
        let below = (0..self.grid.rows)
            .filter(|&y| is_below(y as i32 * cell))
            .map(|y| cols.clone().filter(|&x| self.is_ink(x, y)).count());
        let low = self.low().map_or(0, |low| {
            low.chunks(self.grid.cols as usize)
                .enumerate()
                .filter(|(row, _)| is_below(self.low_row(*row)))
                .map(|(_, row)| {
                    let row = cols.clone().map(|x| row[x as usize]);
                    row.filter(|cell| cell.contrast() >= STRUCTURE).count()
                })
                .sum::<usize>()
        });
        right.sum::<usize>().max(below.sum()).max(low)
    }

    fn is_ink(&self, x: u32, y: u32) -> bool {
        self.at(x, y).contrast() >= STRUCTURE
    }

    /// The whole cells of an axis from the pixel `edge` on that lie before the border of the
    /// window, which looks like something, too.
    fn cells_behind(&self, edge: i32, size: u32) -> Range<u32> {
        let first = (edge.max(0) as u32).div_ceil(self.grid.cell);
        let end = size.saturating_sub(self.border()) / self.grid.cell;
        first..end.min(first + REACH)
    }

    fn border(&self) -> u32 {
        BORDER_LOGICAL_PX as u32 * self.dpi.max(96) / 96
    }

    /// In how many places the lines that the old page cut off go on.
    fn goes_right(&self, old: &EarlierPage, edge: i32, top: u32) -> usize {
        let (was, cell) = (&old.page.grid, self.grid.cell);
        let behind = self.cells_behind(edge, self.size.0);
        let part = |px: u32| px * PARTS / cell;
        // The edge can be inside of a cell. There the end of a line counts.
        let places = part(edge.max(0) as u32) + 2..part(self.size.0 - self.border());
        let end = |y: u32| {
            let x = behind
                .start
                .checked_sub(1)
                .filter(|&x| x < self.grid.cols)?;
            Some(x * PARTS + self.at(x, y).last_part()?)
        };
        let lines = (top..self.grid.rows.min(was.rows).saturating_sub(1))
            .filter(|&y| old.page.is_ink(was.cols - 1, y));
        let more = lines.map(|y| {
            let begins = end(y).is_some_and(|end| places.contains(&end));
            usize::from(begins) + behind.clone().filter(|&x| self.is_ink(x, y)).count()
        });
        more.sum()
    }

    fn goes_down(&self, old: &EarlierPage, edge: i32) -> usize {
        let was = &old.page.grid;
        let behind = self.cells_behind(edge, self.size.1);
        let columns = (1..self.grid.cols.min(was.cols).saturating_sub(1))
            .filter(|&x| old.page.is_ink(x, was.rows - 1));
        let more = columns.map(|x| behind.clone().filter(|&y| self.is_ink(x, y)).count());
        more.sum()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::drawn;
    use super::super::{EarlierPage, PageMap, PageState, PageTracker};

    /// An editor at 175 %: some of its lines end early, and the edge cuts the others off.
    /// The app has painted it up to `painted`.
    fn editor(size: (u32, u32), painted: (u32, u32), behind: u8) -> PageMap {
        let ends = [
            90, 400, 260, 2000, 2000, 180, 2000, 2000, 2000, 60, 2000, 2000,
        ];
        drawn(size, 168, |x, y| {
            if x >= painted.0 || y >= painted.1 {
                return behind;
            }
            // Windows draws the border at the current edge.
            if x + 2 >= size.0 || y + 2 >= size.1 {
                return 90;
            }
            let (line, in_line) = (y / 38, y % 38);
            let is_ink = y > 70 && in_line < 22 && x > 24 && x % 14 < 9 && (x * 3 + y) % 5 < 3;
            if is_ink && x < ends[line as usize % ends.len()] {
                200
            } else {
                22
            }
        })
    }

    fn seen(size: (u32, u32), is_current: bool) -> EarlierPage {
        EarlierPage {
            size: (size.0 as i32, size.1 as i32),
            page: editor(size, size, 22),
            is_current,
            is_recent: is_current,
        }
    }

    #[test]
    fn longer_lines_prove_that_the_app_has_painted() {
        let old = (351, 872);
        for by in [28, 29, 41, 56, 112, 300, 900] {
            let size = (old.0 + by, 872);
            let state = |frame: PageMap| {
                let mut tracker = PageTracker::new(vec![seen(old, true)], None);
                tracker.judge(&frame, (351, 872))
            };
            assert_eq!(state(editor(size, size, 22)), PageState::New, "{by}");
            // Chromium fills the rest with the color of the page or leaves it black.
            for behind in [22, 0, 60] {
                let state = state(editor(size, old, behind));
                assert_ne!(state, PageState::New, "{by} {behind}");
            }
        }
    }

    #[test]
    fn more_lines_prove_it_too() {
        let old = (700, 430);
        for by in [56, 84, 200, 442] {
            let size = (700, old.1 + by);
            let state = |frame: PageMap| {
                let mut tracker = PageTracker::new(vec![seen(old, true)], None);
                tracker.judge(&frame, (700, 430))
            };
            assert_eq!(state(editor(size, size, 22)), PageState::New, "{by}");
            for behind in [22, 0, 60] {
                let state = state(editor(size, old, behind));
                assert_ne!(state, PageState::New, "{by} {behind}");
            }
        }
    }

    /// The longest line of a terminal ends one letter behind the edge that the window had.
    #[test]
    fn a_letter_behind_the_edge_is_new_if_it_stays_there() {
        let old = (546, 848);
        let terminal = |size: (u32, u32), painted: u32, behind: u8| {
            let ends = [300, 519, 533, 547, 410];
            drawn(size, 168, move |x, y| {
                if x >= painted {
                    return behind;
                }
                if x + 2 >= size.0 || y + 2 >= size.1 {
                    return 90;
                }
                let is_ink = y > 70 && y % 38 < 22 && x > 35 && (x * 3 + y) % 5 < 3;
                let end = match y / 38 {
                    9 => 561,
                    line => ends[line as usize % ends.len()],
                };
                if is_ink && x < end { 200 } else { 22 }
            })
        };
        let before = |is_recent| EarlierPage {
            size: (546, 848),
            page: terminal(old, 546, 22),
            is_current: is_recent,
            is_recent,
        };
        for width in [574, 588, 602, 616, 629] {
            let size = (width, 848);
            let done = terminal(size, width, 22);
            let judge = |known: Option<&PageMap>, is_recent, frame: &PageMap| {
                let tracker = PageTracker::new(vec![before(is_recent)], known.cloned());
                tracker.with_page_at(Some(0)).judge(frame, (546, 848))
            };
            assert_eq!(judge(None, true, &done), PageState::PartlyNew, "{width}");
            assert_eq!(judge(None, false, &done), PageState::Unchanged, "{width}");
            assert_eq!(judge(Some(&done), true, &done), PageState::Known, "{width}");
            for behind in [22, 0, 60] {
                let late = terminal(size, 546, behind);
                for known in [None, Some(&done)] {
                    let state = judge(known, true, &late);
                    assert_eq!(state, PageState::Unchanged, "{width} {behind}");
                }
            }
        }
    }

    /// The steps of a key that stays down are that small.
    #[test]
    fn a_word_is_enough_where_only_the_page_can_draw() {
        let old = (700, 451);
        let judge = |frame: PageMap, last: (i32, i32), top: Option<i32>| {
            let mut tracker = PageTracker::new(vec![seen(old, true)], None).with_page_at(top);
            tracker.judge(&frame, last)
        };
        let last = (700, 451);
        for by in 33..=60 {
            let size = (700, old.1 + by);
            let done = editor(size, size, 22);
            for top in [0, 60] {
                assert_eq!(judge(done.clone(), last, Some(top)), PageState::New, "{by}");
            }
            // An old page can end a bit lower than its window did.
            for (behind, more) in [(22, 0), (0, 0), (60, 0), (0, 1), (60, 2)] {
                let late = editor(size, (700, old.1 + more), behind);
                assert_ne!(judge(late, last, Some(0)), PageState::New, "{by} {behind}");
            }
        }
        // A side panel of a browser can be there already.
        let size = (700, 451 + 51);
        for top in [None, Some(150)] {
            assert_ne!(judge(editor(size, size, 22), last, top), PageState::New);
        }
    }

    #[test]
    fn the_page_of_the_last_step_does_not_reach_the_new_part() {
        // Nobody has seen the size in between, but the app has painted it.
        let (old, last, now) = ((700, 451), (700, 502), (700, 568));
        let mut tracker = PageTracker::new(vec![seen(old, true)], None).with_page_at(Some(0));
        let late = editor(now, last, 22);
        assert_ne!(tracker.judge(&late, (700, 502)), PageState::New);
        assert_eq!(
            tracker.judge(&editor(now, now, 22), (700, 502)),
            PageState::New
        );
    }

    /// A terminal in a very low tile shows its prompt and one command.
    #[test]
    fn a_low_window_shows_enough_to_find_its_page_again() {
        let terminal = |height: u32, painted: u32, ink: u8| {
            drawn((700, height), 168, |x, y| {
                let lines = [(110, 330), (148, 250), (186, 520), (224, 610), (262, 330)];
                let is_ink = lines.iter().any(|&(line, end)| {
                    (line..line + 20).contains(&y) && (50..end).contains(&x) && y < painted
                });
                let is_title = (20..40).contains(&y) && (20..160).contains(&x);
                if (is_ink || is_title) && (x * 3 + y) % 5 < 3 {
                    ink
                } else {
                    14
                }
            })
        };
        let before = |height: u32| EarlierPage {
            size: (700, height as i32),
            page: terminal(height, height, 200),
            is_current: true,
            is_recent: true,
        };
        let tracker = |old| PageTracker::new(vec![before(old)], None).with_page_at(Some(0));
        // Less than a cell more. Such a change needs no new layout.
        assert!(tracker(180).shows_page_of(&terminal(197, 197, 200), (700, 180)));
        assert!(!tracker(180).shows_page_of(&terminal(197, 197, 14), (700, 180)));
        assert!(!tracker(180).shows_page_of(&terminal(197, 197, 90), (700, 180)));
        // One line more.
        let state = |painted| tracker(180).judge(&terminal(222, painted, 200), (700, 180));
        assert_eq!(state(222), PageState::New);
        assert_ne!(state(180), PageState::New);
    }

    /// A lower window shows only a few of the lines, and one of them is long.
    #[test]
    fn one_long_line_is_enough() {
        let page = |size: (u32, u32), painted: u32, behind: u8| {
            drawn(size, 168, |x, y| {
                let in_line = |line: u32, end: u32| {
                    (line..line + 22).contains(&y) && (24..end).contains(&x) && x < painted
                };
                let is_ink = in_line(120, 200)
                    || in_line(158, 260)
                    || in_line(196, 180)
                    || in_line(234, 2000)
                    || in_line(272, 160);
                match x < painted {
                    true if is_ink && (x * 3 + y) % 5 < 3 => 200,
                    true => 22,
                    false => behind,
                }
            })
        };
        let before = EarlierPage {
            size: (463, 872),
            page: page((463, 872), 463, 22),
            is_current: true,
            is_recent: true,
        };
        let state =
            |frame: PageMap| PageTracker::new(vec![before.clone()], None).judge(&frame, (463, 872));
        assert_eq!(state(page((700, 430), 700, 22)), PageState::New);
        assert_ne!(state(page((700, 430), 463, 22)), PageState::New);
        assert_ne!(state(page((700, 430), 463, 0)), PageState::New);
    }

    #[test]
    fn the_first_lines_of_a_page_count_and_the_bars_of_a_browser_do_not() {
        // The only long line is the first one, or a row of bookmarks.
        let page = |size: (u32, u32), painted: u32| {
            drawn(size, 168, |x, y| {
                let short = [(224, 230), (262, 300), (300, 200), (338, 260), (376, 330)];
                let mut lines = short.iter().chain(&[(80, 2000)]);
                let in_line = |&(line, end): &(u32, u32)| {
                    (line..line + 22).contains(&y) && (24..end.min(painted)).contains(&x)
                };
                if lines.any(in_line) && (x * 3 + y) % 5 < 3 {
                    200
                } else {
                    22
                }
            })
        };
        let state = |painted: u32, top: Option<i32>| {
            let before = EarlierPage {
                size: (463, 872),
                page: page((463, 872), 463),
                is_current: true,
                is_recent: true,
            };
            let mut tracker = PageTracker::new(vec![before], None).with_page_at(top);
            tracker.judge(&page((700, 430), painted), (463, 872))
        };
        assert_eq!(state(700, Some(0)), PageState::New);
        assert_ne!(state(463, Some(0)), PageState::New);
        // The browser has put its bookmarks in place, and the page may not be there yet.
        assert_ne!(state(700, Some(150)), PageState::New);
        assert_ne!(state(700, None), PageState::New);
    }

    #[test]
    fn the_page_of_the_last_step_is_not_done_yet() {
        // Three steps in a row, and the app is one behind.
        let (first, last, now) = ((351, 872), (379, 872), (435, 872));
        let before = vec![seen(last, true), seen(first, false)];
        let mut tracker = PageTracker::new(before.clone(), None);
        let late = editor(now, last, 22);
        assert_ne!(tracker.judge(&late, (379, 872)), PageState::New);
        assert_eq!(
            tracker.judge(&editor(now, now, 22), (379, 872)),
            PageState::New
        );
        // The size before may be unknown, because nobody has seen it.
        let mut tracker = PageTracker::new(before[1..].to_vec(), None);
        assert_eq!(
            tracker.judge(&editor(now, now, 22), (379, 872)),
            PageState::New
        );
    }

    #[test]
    fn a_page_without_cut_lines_proves_nothing() {
        let short = |size: (u32, u32)| {
            drawn(size, 168, |x, y| {
                let ink = y > 70 && y % 38 < 22 && (24..200).contains(&x) && (x * 3 + y) % 5 < 3;
                if ink { 200 } else { 22 }
            })
        };
        let before = EarlierPage {
            size: (351, 872),
            page: short((351, 872)),
            is_current: true,
            is_recent: true,
        };
        let mut tracker = PageTracker::new(vec![before], None);
        let state = tracker.judge(&short((463, 872)), (351, 872));
        assert_ne!(state, PageState::New);
    }
}

//! Finds content that an app keeps in the middle of its window.
//!
//! A chat, an article or the cover of an album has the same empty space on both sides.
//! When the window grows, the app moves such content by half of that. A picture that is
//! pinned to the top left corner would show it in the wrong place until the app has
//! painted, and then it would jump.
//!
//! There are two signs of it. Either all content together leaves the same space on both
//! sides, like an article. Or every row is in the middle on its own, like a cover with a
//! title below it. That one counts even if a wide row almost fills the window.

use super::{Cell, PARTS, PageMap, border_px};

/// Content in the middle of a window. All lengths are physical pixels of its picture.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Middle {
    /// Everything left of this stays where it is, like a side bar.
    pub left: i32,
    /// Everything above this stays, like a title bar and tabs.
    pub top: i32,
    /// The height of the bar at the bottom edge.
    pub bottom: i32,
    /// How far the content can move left and up in a smaller window. `None` on an axis
    /// where the content is not in the middle.
    pub slack: (Option<i32>, Option<i32>),
    /// Unless the rows at the top have to stay in one piece.
    pub title: Option<Title>,
    /// Every row is in the middle on its own, so it is at any size, whatever its width is.
    pub by_row: bool,
    /// It is not in the middle from top to bottom, but hangs at the lower edge.
    pub hangs: Option<Hangs>,
}

/// How content lies that hangs at the lower edge. See `Hanging`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Hangs {
    /// The width of what stays on its right.
    pub right: i32,
    /// The heights of what hangs below the parts that stay on both sides.
    pub bars: (i32, i32),
    /// It covers what stays above it, and does not disappear below that.
    pub over: bool,
}

/// The rows at the top, cut where nothing is. What lies between both parts moves with the
/// content, like a search field in the middle or the upper end of a cover. If that is only
/// one empty space, it gets wider with the window.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Title {
    /// The end of the part on the left.
    pub left: i32,
    /// The width of the part on the right, which holds the caption buttons.
    pub right: i32,
    /// How far down both of them reach.
    pub height: i32,
    /// It has the same color as the page, so content that moves up can go over it.
    pub is_page: bool,
    /// Nothing lies between both parts.
    pub is_empty: bool,
    /// The line of pixels above content that begins in these rows already, like a cover in a
    /// low window. From there on it is one piece.
    pub peak: Option<i32>,
}

/// A page, and where its content is.
#[derive(Clone, Debug)]
pub struct Layout {
    pub(in crate::render::compositor) page: PageMap,
    pub middle: Option<Middle>,
}

impl Layout {
    pub(in crate::render::compositor) fn new(page: PageMap) -> Self {
        Self {
            middle: page.middle(),
            page,
        }
    }

    /// Whether both have the same size on displays of the same scale. A window that moves to
    /// another display can have a size there that it had on the first one.
    pub(in crate::render::compositor) fn fits(&self, other: &Self) -> bool {
        self.page.size() == other.page.size() && self.page.dpi() == other.page.dpi()
    }
}

/// Lengths across the page are counted in parts of a cell, which are logical pixels.
const CELL: i32 = PARTS as i32;
/// The least empty space next to the content.
const LEAST_ROOM: i32 = 3 * CELL;
/// A page that fills the window keeps some padding, too. Only a narrow column with so
/// little space around it is in the middle for sure.
const CLEAR_ROOM: i32 = 5 * CELL;
const NARROW: i32 = 800;
/// Content keeps at least this much space on its left. A smaller window makes it narrower.
const PADDING: i32 = 24;
/// Lines of text end a bit before the right edge of their column. This share of its width
/// may be missing there.
const RAGGED: i32 = 8;
/// A scroll bar at the right edge takes away some of the space.
const SCROLL_BAR: i32 = 22;
/// The start of a bar that hardly stands out is only known by the cell.
const BLUR: i32 = CELL / 2;
/// A row that covers more than this share of the window tells nothing, because it may
/// stretch with it.
const WIDE: f32 = 0.85;
/// How far the middle of a row can be from the others.
const OFF_CENTER: i32 = 3;
/// The largest round corner of a cover.
const ROUND: i32 = 24;
/// The least empty rows above and below the content. If every row is in the middle on its
/// own, it only has to end before the window does. In a low one it has no more room.
const LEAST_ROWS: (u32, u32) = (4, 4);
const CLEAR_ROWS: (u32, u32) = (0, 1);
/// A side bar differs at least by this from the page next to it.
const BAR_STEP: u8 = 2;
/// The share of the rows in which a side bar has to end at the same place.
const BAR_SHARE: f32 = 0.9;
/// A side bar is at least as wide as an icon, and covers less than this share of the window.
const LEAST_SIDE: u32 = 3;
const MOST_SIDE: f32 = 0.45;
/// Rows with something in them that make up some content.
const FEW: usize = 3;
/// A page that is as high as the window has an edge on both sides. Two edges closer to each
/// other than this are the space between two panels.
const LEAST_PAGE: i32 = 8 * CELL;
/// The title bar with the caption buttons, and the tallest bar at the bottom.
const CAPTION_LOGICAL_PX: u32 = 40;
pub(super) const BOTTOM_LOGICAL_PX: u32 = 96;
/// The width of the caption buttons.
const BUTTONS: i32 = 138;
/// Empty columns between two parts of a title bar.
const TITLE_GAP: u32 = 3;
/// How far something in the middle of a title bar can be from the exact middle.
const TITLE_OFF_CENTER: i32 = 40;

/// Where the content of a row starts and ends.
type Span = Option<(i32, i32)>;

impl Cell {
    fn stands_out(self, other: Self, step: u8) -> bool {
        self.mean().abs_diff(other.mean()) > step
            || self.min().abs_diff(other.min()) > step
            || self.max().abs_diff(other.max()) > step
    }
}

/// The page next to a side bar.
pub(super) struct Area {
    /// The cell with the end of the side bar, or 0.
    side: u32,
    start: i32,
    end: i32,
    pub(super) spans: Vec<Span>,
}

#[derive(Copy, Clone)]
struct Column {
    slack: i32,
    /// Every row is in the middle on its own.
    by_row: bool,
}

impl PageMap {
    /// Content in the middle of the window, or of the space next to its side bar.
    pub(in crate::render::compositor) fn middle(&self) -> Option<Middle> {
        self.middle_by(false)
    }

    /// Rows that are all in the middle, but too few or too much alike to prove anything. For
    /// a window that has proven it at another size.
    pub(super) fn likely_middle(&self) -> Option<Middle> {
        self.middle_by(true)
    }

    fn middle_by(&self, is_known: bool) -> Option<Middle> {
        let (cols, rows, cell) = (self.grid.cols, self.grid.rows, self.grid.cell);
        if cols < 8 || rows < 8 {
            return None;
        }
        let caption = self.caption_rows();
        let most_bottom = self.rows_of(BOTTOM_LOGICAL_PX).min(rows / 4);

        let edges = self.edges(caption);
        let side = LEAST_SIDE - 1..(cols as f32 * MOST_SIDE) as u32;
        let sides = edges.iter().copied().filter(|x| side.contains(x));
        let across = std::iter::once(0).chain(sides).find_map(|side| {
            let area = self.area(side);
            let (top, bottom, column) = area.column(caption, most_bottom, &edges, is_known)?;
            self.has_clear_side(&area, top..rows - bottom)
                .then_some((area, top, bottom, column))
        });
        let (area, top, bottom, column) = match across {
            Some((area, top, bottom, column)) => (area, top, bottom, Some(column)),
            None => (self.area(0), caption, 0, None),
        };
        let by_row = column.is_some_and(|c| c.by_row);
        if is_known && !by_row {
            return None;
        }
        let above = area.space_above(top, bottom, if by_row { CLEAR_ROWS } else { LEAST_ROWS });
        if column.is_none() && above.is_none() {
            return None;
        }
        let px = |parts: i32| parts * cell as i32 / CELL;
        let down = above.map(|above| {
            if by_row {
                (rows * cell / 2) as i32
            } else {
                px(above as i32 * CELL - PADDING)
            }
        });
        let slack = (column.map(|c| px(c.slack)), down);
        let parts = self.around(&area, top, bottom, slack);
        Some(Middle {
            by_row,
            // A low window has no room above a cover, but moves it down when it gets higher.
            top: if by_row {
                self.clear_line(&area, top)
            } else {
                parts.top
            },
            ..parts
        })
    }

    /// The content next to a side bar, between some rows that stay.
    pub(super) fn around(
        &self,
        area: &Area,
        top: u32,
        bottom: u32,
        slack: (Option<i32>, Option<i32>),
    ) -> Middle {
        let cell = self.grid.cell;
        let peak = self.first_row_in_title(area, top);
        let title = self.title(area, top, peak);
        // Content cannot leave its upper end behind.
        let is_whole = peak.is_none() || title.is_some_and(|title| title.peak.is_some());
        let slack = (slack.0, slack.1.filter(|_| is_whole));
        Middle {
            left: match slack.0 {
                None => 0,
                // The border of the window stays.
                Some(_) if area.side == 0 => cell as i32 / 2,
                Some(_) => ((area.side + 1) * cell) as i32,
            },
            top: if slack.1.is_some() {
                self.clear_line(area, top)
            } else {
                (top * cell) as i32
            },
            // The last row can end before the window does.
            bottom: match bottom {
                0 => 0,
                _ => (self.size.1 - (self.grid.rows - bottom) * cell) as i32,
            },
            title,
            slack,
            by_row: false,
            hangs: None,
        }
    }

    /// Where content begins that reaches from the row `top` up into the title bar.
    pub(super) fn first_row_in_title(&self, area: &Area, top: u32) -> Option<u32> {
        let (first, last) = (*area.spans.get(top as usize)?)?;
        let cells = (first / CELL) as u32..((last - 1) / CELL) as u32 + 1;
        let place = |x: u32, part: u32| (x * PARTS + part) as i32;
        let ends = |y: u32| {
            let start = |x| Some(place(x, self.at(x, y).first_part()?));
            let end = |x| Some(place(x, self.at(x, y).last_part()? + 1));
            let start = cells.clone().find_map(start)?;
            Some((start - first, last - cells.clone().rev().find_map(end)?))
        };
        let mut row = None;
        for y in (0..top).rev() {
            let Some((left, right)) = ends(y) else {
                break;
            };
            let is_same = left.abs().max(right.abs()) <= OFF_CENTER;
            // Round corners make its first row narrower.
            let round = 0..=ROUND;
            let is_first = round.contains(&left)
                && round.contains(&right)
                && (left - right).abs() <= OFF_CENTER;
            if is_same || is_first {
                row = Some(y);
            }
            if !is_same {
                break;
            }
        }
        row
    }

    /// The last line of pixels above what begins in the row `first`, between two columns.
    /// `None` if there is no space above it.
    fn line_above(&self, first: u32, cols: std::ops::Range<u32>) -> Option<i32> {
        let border = border_px(self.dpi);
        if first == 0 {
            // It fills all of a cell if it is cut off by the edge of the window.
            let middle = cols.start + cols.len() as u32 / 2;
            let (here, below) = (self.at(middle, 0), self.at(middle, 1));
            return (here.mean().abs_diff(below.mean()) > super::STEP).then_some(border + 1);
        }
        let is_empty = |x: u32| {
            let cell = self.at(x, first - 1);
            cell.first_part().is_none() && cell.last_part().is_none()
        };
        let line = (first * self.grid.cell - self.grid.cell / 7) as i32;
        cols.clone().all(is_empty).then_some(line.max(border + 1))
    }

    /// Where to cut above content that moves up and down. It may start up to an eighth of a
    /// cell before the first row that shows something, and the title bar may end with a line
    /// in the row `top`.
    fn clear_line(&self, area: &Area, top: u32) -> i32 {
        let cell = self.grid.cell;
        let empty = area.spans[top as usize..]
            .iter()
            .take(2)
            .take_while(|s| s.is_none());
        let line = match empty.count() {
            0 => top * cell - (cell / 7).min(top * cell),
            1 => top * cell + cell / 2,
            _ => (top + 1) * cell,
        };
        line as i32
    }

    /// How far the content can move to the left, like in [`Middle::slack`].
    pub(super) fn room(&self, area: &Area, rows: std::ops::Range<u32>) -> i32 {
        let spans = &area.spans[rows.start as usize..rows.end as usize];
        let first = spans.iter().flatten().map(|span| span.0).min();
        let room = first.map_or(0, |first| first - area.start - PADDING);
        room.max(0) * self.grid.cell as i32 / CELL
    }

    pub(super) fn rows_of(&self, logical: u32) -> u32 {
        (logical * self.dpi.max(96) / 96).div_ceil(self.grid.cell)
    }

    /// The rows of the title bar.
    pub(super) fn caption_rows(&self) -> u32 {
        self.rows_of(CAPTION_LOGICAL_PX).min(self.grid.rows / 3)
    }

    /// The parts of the rows above `top`: around something in the middle, or else at the
    /// largest gap. Content of the page can begin in the row `peak` of them.
    fn title(&self, area: &Area, top: u32, peak: Option<u32>) -> Option<Title> {
        let cols = area.side + 1..((area.end - BUTTONS) / CELL).max(0) as u32;
        let is_empty = |x: &u32| {
            (0..top).all(|y| {
                let cell = self.at(*x, y);
                cell.first_part().is_none() && cell.last_part().is_none()
            })
        };
        let mut gaps: Vec<(u32, u32)> = Vec::new();
        for x in cols.filter(is_empty) {
            match gaps.last_mut() {
                Some(gap) if gap.1 == x => gap.1 = x + 1,
                _ => gaps.push((x, x + 1)),
            }
        }
        gaps.retain(|gap| gap.1 - gap.0 >= TITLE_GAP);

        let alike = |a: (u32, u32), b: (u32, u32)| {
            let (a, b) = (self.at(a.0, a.1), self.at(b.0, b.1));
            a.mean().abs_diff(b.mean()) <= super::STEP
        };
        // Another color means that one of them is inside of something, like a field.
        let is_around_the_middle = |left: &(u32, u32), right: &(u32, u32)| {
            let inner = ((left.1 + right.0) * PARTS) as i32;
            (inner - area.start - area.end).abs() <= 2 * TITLE_OFF_CENTER
                && (0..top).all(|y| alike((left.1 - 1, y), (right.0, y)))
        };
        let pair = gaps.iter().enumerate().find_map(|(i, left)| {
            let right = gaps[i + 1..]
                .iter()
                .rfind(|right| is_around_the_middle(left, right))?;
            Some((*left, *right))
        });
        let is_empty = pair.is_none();
        let (left, right) = pair.or_else(|| {
            let widest = *gaps.iter().max_by_key(|gap| gap.1 - gap.0)?;
            Some((widest, widest))
        })?;
        let has_ink = |y: &u32| {
            // The last cell can hold the border.
            let cols = (area.side..left.0).chain(right.1..self.grid.cols - 1);
            cols.map(|x| self.at(x, *y))
                .any(|cell| cell.first_part().is_some() || cell.last_part().is_some())
        };
        let last = (0..top).rev().find(has_ink);
        let px = |x: u32| (x * self.grid.cell) as i32;
        // A page can fade from top to bottom, but only a bar ends within two rows.
        let is_page = (0..top).all(|y| alike((left.0, y), (left.0, (y + 2).min(top))));
        let peak = peak.filter(|_| is_page && !is_empty);
        Some(Title {
            left: px(left.0 + 1),
            right: self.size.0 as i32 - px(right.1 - 1),
            height: px(last.map_or(0, |y| y + 1)),
            is_page,
            is_empty,
            peak: peak.and_then(|row| self.line_above(row, left.1..right.0)),
        })
    }

    pub(super) fn area(&self, side: u32) -> Area {
        // Where the window ends, and the last whole cell without a scroll bar in it.
        let end = (self.size.0 * PARTS / self.grid.cell) as i32;
        let last = ((end - SCROLL_BAR) / CELL).max(0) as u32;
        let from = if side == 0 { 0 } else { side + 1 };
        let cells = from..last.min(self.grid.cols);
        let place = |x: u32, part: u32| (x * PARTS + part) as i32;
        let span = |y: u32| {
            let first = cells
                .clone()
                .find_map(|x| Some(place(x, self.at(x, y).first_part()?)))?;
            let last = cells
                .clone()
                .rev()
                .find_map(|x| Some(place(x, self.at(x, y).last_part()? + 1)))?;
            // Between two different halves there is no content.
            (first < last).then_some((first, last))
        };
        Area {
            side,
            start: if side == 0 { 0 } else { self.edge_at(side) },
            end,
            spans: (0..self.grid.rows).map(span).collect(),
        }
    }

    /// Whether the space at the side belongs to the page. If it has another color wherever
    /// there is some content, it holds a part of that, like the first picture of a gallery.
    fn has_clear_side(&self, area: &Area, rows: std::ops::Range<u32>) -> bool {
        let x = area.side + 1;
        let (mut starts, mut changes) = (0, 0);
        for y in rows.skip(1) {
            if area.spans[y as usize].is_some() != area.spans[y as usize - 1].is_some() {
                starts += 1;
                let (above, here) = (self.at(x, y - 1), self.at(x, y));
                changes += u32::from(above.mean().abs_diff(here.mean()) > super::STEP);
            }
        }
        changes * 4 <= starts
    }

    /// The columns at which something ends that reaches from top to bottom, like a side bar.
    pub(super) fn edges(&self, caption: u32) -> Vec<u32> {
        let rows = caption..self.grid.rows.saturating_sub(1);
        if rows.is_empty() {
            return Vec::new();
        }
        let needed = (rows.len() as f32 * BAR_SHARE).ceil() as usize;
        let is_edge = |x: &u32| {
            let differs = |y: &u32| self.at(*x, *y).stands_out(self.at(*x - 1, *y), BAR_STEP);
            rows.clone().filter(differs).count() >= needed
        };
        let last = self.grid.cols.saturating_sub(2);
        let mut edges: Vec<u32> = (1..last).filter(is_edge).collect();
        // One that ends inside of a cell makes that differ from both neighbors.
        let mut before = 0;
        edges.retain(|&x| std::mem::replace(&mut before, x) + 1 != x || x == 1);
        edges
    }

    /// Where such a column ends exactly, in most of its rows.
    pub(super) fn edge_at(&self, x: u32) -> i32 {
        let mut parts: Vec<_> = (0..self.grid.rows)
            .filter_map(|y| self.at(x, y).first_part())
            .collect();
        parts.sort_unstable();
        let part = if parts.len() * 2 > self.grid.rows as usize {
            parts[parts.len() / 2] as i32
        } else {
            BLUR
        };
        (x * PARTS) as i32 + part
    }
}

impl Area {
    /// The content in the middle, with as few rows as possible left out at the top and at
    /// the bottom.
    fn column(
        &self,
        caption: u32,
        most_bottom: u32,
        edges: &[u32],
        is_known: bool,
    ) -> Option<(u32, u32, Column)> {
        let rows = self.spans.len() as u32;
        (0..=most_bottom).find_map(|bottom| {
            (caption..=rows / 3).find_map(|top| {
                let spans: Vec<(i32, i32)> = self.spans[top as usize..(rows - bottom) as usize]
                    .iter()
                    .copied()
                    .flatten()
                    .collect();
                let slack = self.middle_of_rows(&spans, is_known);
                let slack = slack.map(|slack| (slack, true));
                let slack = slack.or_else(|| Some((self.even_room(&spans)?, false)));
                let (slack, by_row) = slack.filter(|s| self.is_one_page(&spans, s.1, edges))?;
                let top = self.upper_end(caption, top);
                Some((top, bottom, Column { slack, by_row }))
            })
        })
    }

    /// Where content starts that can only be told apart from `top` on. Whatever touches its
    /// first row and is not wider belongs to it, like the edge of a cover.
    fn upper_end(&self, caption: u32, top: u32) -> u32 {
        let is_part = |y: &u32| {
            let rows = self.spans[*y as usize].zip(self.spans[top as usize]);
            rows.is_some_and(|(row, first)| {
                first.0 - row.0 <= OFF_CENTER && row.1 - first.1 <= OFF_CENTER
            })
        };
        let above = (caption..top).rev().take_while(is_part);
        above.last().unwrap_or(top)
    }

    /// Whether a row is so narrow that its place tells something.
    fn is_narrow(&self, span: (i32, i32)) -> bool {
        ((span.1 - span.0) as f32) < (self.end - self.start) as f32 * WIDE
    }

    /// Whether nothing else reaches from top to bottom than maybe the content itself.
    fn is_one_page(&self, spans: &[(i32, i32)], by_row: bool, edges: &[u32]) -> bool {
        let spans = spans.iter().filter(|s| !by_row || self.is_narrow(**s));
        let first = spans.clone().map(|s| s.0).min().unwrap_or(0);
        let last = spans.map(|s| s.1).max().unwrap_or(0);
        let end = (self.end - 2 * SCROLL_BAR) / CELL;
        let edges: Vec<i32> = edges
            .iter()
            .filter(|&&x| x > self.side && (x as i32) < end)
            .map(|&x| x as i32 * CELL)
            .collect();
        match edges[..] {
            [] => true,
            // A cover is almost as high as a low window, and so is everything on it. What ends
            // in one cell can make the next one an edge.
            _ if by_row => edges
                .iter()
                .all(|&x| (first - CELL..=last + CELL).contains(&x)),
            [left, right] => {
                let is_at = |a: i32, b: i32| (a - b).abs() <= CELL;
                is_at(left, first) && is_at(right, last) && last - first >= LEAST_PAGE
            }
            _ => false,
        }
    }

    /// How far a column can move to the left that has the same space on both sides.
    fn even_room(&self, spans: &[(i32, i32)]) -> Option<i32> {
        if spans.len() < FEW {
            return None;
        }
        let first = spans.iter().map(|s| s.0).min()?;
        let last = spans.iter().map(|s| s.1).max()?;
        let (left, right, width) = (first - self.start, self.end - last, last - first);
        let least = if width <= NARROW {
            LEAST_ROOM
        } else {
            CLEAR_ROOM
        };
        let even = right + BLUR >= left && right <= left + BLUR + SCROLL_BAR + width / RAGGED;
        (left >= least && right >= LEAST_ROOM && even).then_some(left - PADDING)
    }

    /// The same for rows of different widths that all have the same middle. If that is known
    /// already, rows of one width will do.
    fn middle_of_rows(&self, spans: &[(i32, i32)], is_known: bool) -> Option<i32> {
        let whole = self.end - self.start;
        let rows: Vec<_> = spans.iter().filter(|s| self.is_narrow(**s)).collect();
        if rows.len() <= FEW {
            return None;
        }
        // Twice the middle, to stay with whole numbers.
        let mut middles: Vec<i32> = rows.iter().map(|s| s.0 + s.1).collect();
        middles.sort_unstable();
        let middle = middles[middles.len() / 2];
        let fits = |s: &&(i32, i32)| (s.0 + s.1 - middle).abs() <= 2 * OFF_CENTER;
        let fitting = rows.iter().filter(|s| fits(s)).count();
        // Lines that are cut off at the edge all have the same middle, too, but only things of
        // different widths prove anything.
        let mut kinds: Vec<(i32, i32)> = Vec::new();
        for row in rows.iter().copied() {
            let alike = |kind: &(i32, i32)| {
                (kind.0 - row.0).abs() <= OFF_CENTER && (kind.1 - row.1).abs() <= OFF_CENTER
            };
            if !kinds.iter().any(alike) {
                kinds.push(*row);
            }
        }
        let same = kinds.iter().filter(fits).count();
        let is_middle = (middle - self.start - self.end).abs() <= SCROLL_BAR + 2 * OFF_CENTER;
        let proven = is_known || same >= FEW && same * 4 >= kinds.len() * 3;
        // Without a limit, because each of them stays in the middle of any window.
        (proven && fitting * 4 >= rows.len() * 3 && is_middle).then_some(whole / 2)
    }

    /// The empty rows above the content, if there are as many below it.
    fn space_above(&self, top: u32, bottom: u32, least: (u32, u32)) -> Option<u32> {
        let end = self.spans.len() as u32 - bottom;
        let filled = |y: &u32| self.spans[*y as usize].is_some();
        let first = (top..end).find(filled)?;
        let last = (top..end).rev().find(filled)?;
        let (above, below) = (first - top, end - 1 - last);
        // The app may count from the top of the window, or from below its title bar.
        let even = below + 1 >= above && below <= above + top + 1;
        (above >= least.0 && below >= least.1 && even).then_some(above)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::drawn;
    use super::{Layout, Middle, PageMap, Title};

    const PAGE: u8 = 20;

    /// A made-up window in logical pixels.
    struct Look {
        dpi: u32,
        size: (i32, i32),
        boxes: Vec<(i32, i32, i32, i32, u8)>,
        text: Vec<(i32, i32, i32)>,
        /// How much lighter the page is at its upper end than at the lower one.
        fade: i32,
    }

    impl Look {
        fn new(size: (i32, i32)) -> Self {
            Self {
                dpi: 168,
                size,
                boxes: Vec::new(),
                text: Vec::new(),
                fade: 0,
            }
        }

        fn rect(mut self, x: i32, y: i32, w: i32, h: i32, luma: u8) -> Self {
            self.boxes.push((x, y, w, h, luma));
            self
        }

        /// A line of letters from `x` to `end`.
        fn line(mut self, x: i32, end: i32, y: i32) -> Self {
            self.text.push((x, end, y));
            self
        }

        /// A name on the left and the caption buttons on the right.
        fn title(self) -> Self {
            let end = self.size.0;
            self.line(14, 90, 12)
                .line(end - 90, end - 80, 12)
                .line(end - 24, end - 14, 12)
        }

        /// Paragraphs with ragged lines, `width` wide at most.
        fn article(mut self, x: i32, y: i32, width: i32) -> Self {
            for (i, y) in (y..self.size.1).step_by(25).enumerate() {
                let short = [6, 31, 17, 48, 11, 25, width * 2 / 3, width][i % 8];
                if short < width {
                    self = self.line(x, x + width - short, y);
                }
            }
            self
        }

        fn middle(&self) -> Option<Middle> {
            self.page().middle()
        }

        fn page(&self) -> PageMap {
            let scale = self.dpi as f32 / 96.0;
            let px = |logical: i32| (logical as f32 * scale) as u32;
            drawn((px(self.size.0), px(self.size.1)), self.dpi, |x, y| {
                let (x, y) = ((x as f32 / scale) as i32, (y as f32 / scale) as i32);
                let ink = |&&(from, end, top): &&(i32, i32, i32)| {
                    let (dx, dy) = (x - from, y - top);
                    x < end && dx >= 0 && (0..13).contains(&dy) && (dx + dy) % 7 < 2
                };
                let inside = |&&(l, t, w, h, _): &&(i32, i32, i32, i32, u8)| {
                    (l..l + w).contains(&x) && (t..t + h).contains(&y)
                };
                if self.text.iter().find(ink).is_some() {
                    return 200;
                }
                let fade = self.fade * (self.size.1 - y) / self.size.1;
                let page = PAGE + fade as u8;
                self.boxes.iter().rfind(inside).map_or(page, |b| b.4)
            })
        }

        /// The player of the demo, whose cover and bar depend on the size of the window.
        fn player(size: (i32, i32)) -> Self {
            let (w, h) = (size.0, size.1);
            let cover = (w * 56 / 100).min(h * 42 / 100).min(340);
            let bar = (w * 8 / 10).min(380);
            let content = cover + 20 + 50 + 20 + 40 + 20 + 4;
            let top = 38 + 26 + (h - 38 - 56 - content) / 2;
            let at = |width: i32| (w - width) / 2;
            let (title, name) = (top + cover + 20, top + cover + 50);
            Self::new(size)
                .title()
                .rect(at(cover), top, cover, cover, 150)
                .line(at(118), at(118) + 118, title)
                .line(at(100), at(100) + 100, name)
                .rect(at(194), top + cover + 100, 194, 30, 170)
                .rect(at(bar), top + content - 4, bar, 4, 90)
        }
    }

    impl PageMap {
        /// A cover of one size with a title below it, which is hardly wider, and with buttons if
        /// there is room for them. The size of the window is in logical pixels.
        pub(in crate::render::compositor) fn cover(size: (i32, i32)) -> Self {
            let at = |width: i32| (size.0 - width) / 2;
            let top = 38 + (size.1 - 38 - 176) / 2;
            let look = Look::new(size).title().rect(at(116), top, 116, 116, 150);
            let look = look.line(at(120), at(120) + 120, top + 136);
            let look = look.line(at(100), at(100) + 100, top + 163);
            match size.1 > 330 {
                true => look.rect(at(190), top + 198, 190, 40, 110).page(),
                false => look.page(),
            }
        }
    }

    /// A low window shows nothing but a cover and its title, which are about as wide. A higher
    /// one shows that they are in the middle.
    #[test]
    fn one_picture_can_prove_what_another_one_only_suggests() {
        let layout = |size| Layout::new(PageMap::cover(size));
        let px = |logical: i32| logical * 7 / 4;
        let (low, high) = (layout((400, 239)), layout((264, 484)));
        let is_proven = |layout: &Layout| layout.middle.is_some_and(|m| m.by_row);
        assert!(!is_proven(&low) && is_proven(&high));
        let shift = low.shift_to(&high).expect("the same page");
        assert_eq!(shift.hold, super::super::Hold::Middle);
        assert!((shift.by + px(68)).abs() <= 1, "{shift:?}");
        let other = Layout::new(Look::new((400, 239)).title().article(24, 60, 300).page());
        assert_eq!(
            other.shift_to(&high),
            None,
            "its lines are at the left edge"
        );
    }

    /// The cover is higher than the space below the title bar.
    #[test]
    fn a_cover_in_the_title_bar_is_cut_above_its_upper_end() {
        let px = |logical: i32| logical * 7 / 4;
        let high = Layout::new(PageMap::cover((400, 484)));
        for (height, top) in [(157, 9), (170, 16), (190, 26), (239, 50)] {
            let low = Layout::new(PageMap::cover((806, height)));
            let shift = low.shift_to(&high).expect("the same page");
            let parts = low.parts(&shift);
            assert!(parts.slack.1.is_some(), "{height}: it moves down");
            let peak = parts.title.and_then(|title| title.peak);
            if top >= 38 {
                assert!(peak.is_none() && parts.top <= px(top), "{parts:?}");
                continue;
            }
            let peak = peak.unwrap_or_else(|| panic!("{height}: {parts:?}"));
            // Its line is empty, and there is hardly any more space above the cover.
            assert!((3..=px(top)).contains(&peak), "{peak} {top}");
            assert!(peak + 32 >= px(top), "{peak} {top}");
        }
        // Without space for a cut between the cover and the title, it stays.
        let narrow = Layout::new(PageMap::cover((400, 157)));
        let shift = narrow.shift_to(&high).expect("the same page");
        assert_eq!(narrow.parts(&shift).slack.1, None);
        // A field in the title bar is not a part of what is below it.
        let look = |height: i32| {
            let look = Look::new((900, height)).title().rect(350, 8, 200, 24, 60);
            look.article(200, 44, 500)
        };
        let middle = look(300).middle().expect("an article");
        assert_eq!(middle.title.and_then(|title| title.peak), None);
    }

    #[test]
    fn an_article_in_the_middle_is_found_at_any_size() {
        for width in (780..1600).step_by(37) {
            let left = (width - 660) / 2;
            let look = Look::new((width, 900)).title().article(left, 70, 660);
            let middle = look.middle().unwrap_or_else(|| panic!("{width}"));
            assert_eq!((middle.left, middle.bottom), (14, 0));
            assert!((70..=112).contains(&middle.top), "{middle:?}");
            // All but 24 logical pixels of the space.
            let slack = middle.slack.0.expect("in the middle");
            assert!(slack.abs_diff((left - 24) * 7 / 4) <= 6, "{slack} {left}");
            assert_eq!(middle.slack.1, None);
            // The name on the left and the caption buttons, and nothing between them.
            let title = middle.title.expect("two parts");
            assert!((90..130).contains(&(title.left * 4 / 7)), "{title:?}");
            assert!((138..176).contains(&(title.right * 4 / 7)), "{title:?}");
            assert_eq!(title.height * 4 / 7, 32, "two rows");
            assert!(title.is_page);
        }
    }

    #[test]
    fn a_title_bar_is_only_cut_around_something_in_its_middle() {
        let size = (1200, 900);
        let page = |look: Look| look.article(270, 80, 660);
        let title = |look: Look| page(look).middle().expect("an article").title;
        // A search field in the middle, in a bar of its own color.
        let bar = || Look::new(size).rect(0, 0, 1200, 40, 32);
        let search = bar().rect(400, 8, 400, 24, 60).line(410, 470, 14).title();
        let Some(Title {
            left,
            right,
            is_page: false,
            ..
        }) = title(search)
        else {
            panic!("cannot cut it");
        };
        assert!((90..400).contains(&(left * 4 / 7)), "{left}");
        assert!((90..400).contains(&(right * 4 / 7)), "{right}");
        // An address in a wide field, which gets wider with the window. And tabs, with an
        // empty space behind the last one.
        let address = bar().rect(100, 8, 860, 24, 60).line(110, 300, 14).title();
        let tabs = bar().line(130, 280, 14).line(330, 480, 14).title();
        for (look, from, to) in [(address, 300, 960), (tabs, 480, 1062)] {
            let title = title(look).expect("one gap");
            let (left, right) = (title.left * 4 / 7, 1200 - title.right * 4 / 7);
            assert!(from <= left && left < right && right <= to, "{title:?}");
        }
    }

    #[test]
    fn a_chat_next_to_a_side_bar_is_in_the_middle_of_the_rest() {
        for (bar, luma) in [(260, 14), (300, 24), (233, 60)] {
            for width in [1300, 1440, 1645] {
                let left = bar + (width - bar - 768) / 2;
                let mut look = Look::new((width, 1000))
                    .rect(0, 0, bar, 1000, luma)
                    .title()
                    .line(bar + 16, bar + 120, 14)
                    .article(left, 60, 768)
                    // The field for the next message lies over the page.
                    .rect(left - 8, 890, 784, 110, 40);
                look.text.retain(|line| line.2 < 880);
                for y in (60..700).step_by(36) {
                    look = look.line(16, 60 + y % 150, y);
                }
                let middle = look.middle().unwrap_or_else(|| panic!("{bar} {width}"));
                let slack = middle.slack.0.expect("in the middle");
                let wanted = (left - 8 - bar - 24) * 7 / 4;
                assert!(slack.abs_diff(wanted) <= 16, "{slack} {wanted}");
                let edge = bar * 7 / 4;
                assert!((edge..=edge + 56).contains(&middle.left), "{middle:?}");
            }
        }
    }

    #[test]
    fn a_player_is_in_the_middle_at_any_size() {
        for size in [
            (807, 498),
            (400, 498),
            (264, 498),
            (296, 498),
            (359, 640),
            (1100, 700),
        ] {
            let middle = Look::player(size).middle();
            let middle = middle.unwrap_or_else(|| panic!("{size:?}"));
            assert_eq!((middle.left, middle.bottom), (14, 0), "{size:?}");
            // Its rows stay in the middle of any window, so nothing stops them.
            let half = |logical: i32| Some(logical * 7 / 8);
            assert!(middle.slack.0.abs_diff_within(half(size.0), 2), "{size:?}");
            assert!(middle.slack.1.abs_diff_within(half(size.1), 14), "{size:?}");
        }
    }

    /// The cover is almost as high as the window, and so are its edges.
    #[test]
    fn a_player_in_a_low_window_is_in_the_middle_too() {
        for width in (300..1700).step_by(23) {
            for height in [214, 230, 246, 262, 290] {
                let at = |len: i32| (width - len) / 2;
                let top = 38 + (height - 38 - 158) / 2;
                let mut look = Look::new((width, height))
                    .title()
                    .rect(at(104), top, 104, 104, 150)
                    .line(at(122), at(122) + 122, top + 121)
                    .line(at(98), at(98) + 98, top + 144);
                look.fade = 24;
                let middle = look.middle().unwrap_or_else(|| panic!("{width} {height}"));
                assert!(middle.slack.0.is_some(), "{width} {height}: {middle:?}");
                // It moves down with a window that gets higher, unless it could be cut off.
                let moves = middle.slack.1.is_some();
                assert!(moves || height < 240, "{width} {height}: {middle:?}");
                // The cut goes above the cover.
                let is_clean = middle.top <= top * 7 / 4;
                assert!(is_clean, "{width} {height}: {middle:?}");
                // With some room next to it, the page can be seen behind the title bar.
                let over = middle.title.is_some_and(|title| title.is_page);
                assert!(over || width < 420, "{width} {height}: {middle:?}");
            }
        }
    }

    trait Near {
        fn abs_diff_within(self, other: Self, most: u32) -> bool;
    }

    impl Near for Option<i32> {
        fn abs_diff_within(self, other: Self, most: u32) -> bool {
            self.zip(other).is_some_and(|(a, b)| a.abs_diff(b) <= most)
        }
    }

    #[test]
    fn what_starts_at_the_edge_stays_there() {
        let size = (1100, 800);
        // Few files in a bar that is hardly darker, and code next to it.
        let mut editor = Look::new(size).title().rect(0, 38, 196, 762, 16);
        for i in 0..8 {
            editor = editor.line(18, 90 + i * 3, 50 + i * 24);
            editor = editor.line(260, 420 + i * 40, 50 + i * 24);
        }
        let terminal = Look::new(size).title().article(20, 60, 480);
        // A page that fills its window, and one with its text on the left.
        let full = Look::new(size).title().article(24, 60, 1052);
        let left = Look::new(size).title().article(64, 60, 640);
        let mut gallery = Look::new(size).title();
        for i in 0..12 {
            let (x, y) = (i % 4 * 270 + 16, i / 4 * 230 + 50);
            gallery = gallery.rect(x, y, 254, 180, 90).line(x, x + 120, y + 190);
        }
        // Three columns with a card each, at any width.
        let board = |width: i32, height: i32| {
            let each = (width - 36 - 28) / 3;
            let mut board = Look::new((width, height)).title();
            for i in 0..3 {
                let x = 18 + i * (each + 14);
                board = board.rect(x, 74, each, 710, 32).line(x + 13, x + 60, 90);
                board = board.rect(x + 13, 120, each - 26, 60, 44);
                board = board.line(x + 26, x + each - 30, 134);
            }
            board
        };
        for width in (420..1500).step_by(29) {
            for height in [332, 498, 800] {
                assert_eq!(board(width, height).middle(), None, "{width} {height}");
            }
        }
        // A terminal that cuts its long lines off.
        for width in (200..460).step_by(13) {
            let mut terminal = Look::new((width, 498)).title();
            let ends = [
                150, 96, 400, 400, 400, 0, 118, 400, 400, 400, 400, 400, 0, 400, 0, 176, 26,
            ];
            for (i, end) in ends.into_iter().enumerate() {
                let end = i32::min(end, width - 14);
                terminal = terminal.line(14, end, 50 + i as i32 * 24);
            }
            assert_eq!(terminal.middle(), None, "terminal {width}");
        }
        let looks = [
            ("editor", editor),
            ("terminal", terminal),
            ("full", full),
            ("left", left),
            ("gallery", gallery),
            ("empty", Look::new(size).title()),
        ];
        for (name, look) in looks {
            assert_eq!(look.middle(), None, "{name}");
        }
    }

    #[test]
    fn bars_and_lines_across_the_window_do_not_count() {
        let look = Look::new((1200, 900))
            .title()
            .rect(0, 52, 1200, 1, 60)
            .rect(0, 400, 1200, 120, 45)
            .rect(0, 870, 1200, 30, 50)
            .line(8, 60, 878)
            .line(1100, 1190, 878)
            .article(270, 80, 660);
        let mut look = look;
        look.text.retain(|line| line.2 < 850 || line.2 == 878);
        let middle = look.middle().expect("an article");
        assert!(middle.slack.0.is_some());
        // The status bar goes over the whole width.
        assert!((28..=84).contains(&middle.bottom), "{middle:?}");
    }
}

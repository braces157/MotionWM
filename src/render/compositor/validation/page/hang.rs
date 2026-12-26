//! Finds what hangs at the lower edge of a window.
//!
//! A chat keeps its last messages right above the field for the next one, and all of that
//! keeps its distance from the lower edge. So do the terminal below an editor and the bar of
//! a player. When the window gets higher, they move down, while the title bar, a list of
//! chats and a panel next to them stay.
//!
//! Two pictures of different heights tell which part that is. A line of text is about as
//! high as a cell, so it only looks the same in both if the cells lie on it the same way.
//! Hence the second set of rows, which count from the lower edge. Every cell with something
//! in it says whether it fits better there or in the rows from the top. The part that hangs
//! is where most of them agree, and it always reaches down to the lower edge.

use super::{Cell, PARTS, PageMap, STEP, STRUCTURE, TOLERANCE};
use std::ops::Range;

/// The part of a page that hangs at the lower edge. All lengths are physical pixels.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Hanging {
    /// The widths of what stays on both sides of it.
    pub left: i32,
    pub right: i32,
    pub above: Above,
    /// The heights of what hangs there below both of these, like a profile below a list.
    pub bars: (i32, i32),
}

/// What a part that hangs has above it.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Above {
    /// Something of this height that stays, like a title bar. The part reaches up to that in a
    /// window of any height, and disappears below it.
    Head(i32),
    /// A page, which the part covers. The part itself has this height, like the field of a
    /// chat or a terminal.
    Page(i32),
}

impl Hanging {
    /// Where it begins in a window of this height.
    pub fn top(&self, height: i32) -> i32 {
        match self.above {
            Above::Head(head) => head,
            Above::Page(own) => height - own,
        }
    }

    /// The height of it if it is only something below a list on the left, like a profile. A
    /// panel on the right is not as wide as the rest of a page.
    pub(super) fn aside(&self, width: i32) -> Option<i32> {
        match *self {
            Self {
                left: 0,
                right,
                above: Above::Page(own),
                ..
            } if right * MOST_PANEL.1 > width * MOST_PANEL.0 => Some(own),
            _ => None,
        }
    }

    /// The height of it if it is just a bar as wide as the window.
    pub fn bar(&self) -> Option<i32> {
        match *self {
            Self {
                left: 0,
                right: 0,
                above: Above::Page(own),
                ..
            } => Some(own),
            _ => None,
        }
    }
}

/// Less than this is hardly a movement, in logical pixels.
pub(super) const LEAST_LOGICAL_PX: u32 = 4;
/// A bar next to it can have this share of the rows.
const MOST_BAR: usize = 3;
/// How much a cell loses for what is missing below. The same text misses a hundredth, or a
/// twentieth if a page of a broken height was rounded. Other text misses a fifth to a half.
const MISSES: i32 = 4;
/// The share that may be missing in all of a part, and in the row that begins it.
const MOST_MISSING: f32 = 0.08;
const MOST_MISSING_ROW: f32 = 0.1;
/// How much better a part has to fit below than at its old place, and how much more if all of
/// what it shows was missing there. A name and its picture have a pull of more than 100, and
/// chats have thousands.
const LEAST_PULL: (f32, f32) = (90.0, 4000.0);
/// The least pull per column of a row that begins a part. The feet of some letters have less.
const ROW_PULL: i32 = 2;
/// A row above that belongs to it, too, if less than this is missing. Large pictures can look
/// the same at both places.
const FITS: f32 = 0.08;
/// So many rows can be hard to tell between two that fit. Most of them are empty.
const UNCLEAR_ROWS: usize = 3;
/// A column or a row with more than this against it stays.
const STAYS: i32 = 12;
/// A row that shows the same at its old place has changed by less than this share.
const MOST_CHANGED: f32 = 0.25;
/// A color with this share of the plain cells around a column is a background.
const COMMON: u32 = 3;
/// Below a title bar, a line of text can be cut off or hard to tell. So many rows belong to
/// what hangs below them if less than this is missing there.
const CUT_ROWS: usize = 3;
const MOST_MISSING_CUT: f32 = 0.12;
/// The rows between the edge of a field and its text.
const PADDING_ROWS: usize = 3;
/// Room for a title below the toolbar of a browser, in logical pixels.
const TITLE_LOGICAL_PX: u32 = 64;
/// Two lines this close to each other are the same, in physical pixels.
pub(super) const NEAR_PX: i32 = 2;
/// A rule is seen in this share of the columns. Text right above it hides it in the others.
/// It can also be next to something else, but has at least so many columns.
pub(super) const RULE_SHARE: f32 = 0.4;
pub(super) const RULE_COLS: usize = 4;
/// A scroll bar at the right edge, in columns.
pub(super) const SCROLL_COLS: usize = 2;
/// The field below the messages of a chat, which has at least so many cells with something in
/// them.
const FIELD_ROWS: usize = 6;
/// A panel on the right has this share of a window at most.
const MOST_PANEL: (i32, i32) = (2, 5);
const FEW_CELLS: usize = 8;

/// What one cell says.
#[derive(Copy, Clone, Default)]
struct Sign {
    /// How much better it fits what is as far from the lower edge than what is as far from
    /// the upper one.
    pull: i32,
    /// How much it shows, how much of that is missing below, and how much at its old place.
    ink: i32,
    missing: i32,
    changed: i32,
    /// It is not just plain, like the space around a line of text.
    has_shape: bool,
}

struct Signs {
    cols: usize,
    rows: usize,
    cells: Vec<Sign>,
}

/// Some columns that hang from a row on.
struct Part {
    pull: i32,
    cols: Range<usize>,
    top: usize,
    /// What hangs on the left and on the right of it, too: the first rows of that.
    bars: [Option<usize>; 2],
}

impl Part {
    /// The columns next to it.
    fn ends(&self, cols: usize) -> [Range<usize>; 2] {
        [0..self.cols.start, self.cols.end..cols]
    }

    /// Its columns without a scroll bar at the end, which hangs or stays as it likes.
    fn inner(cols: &Range<usize>) -> Range<usize> {
        cols.start..cols.end.saturating_sub(SCROLL_COLS).max(cols.start + 1)
    }
}

impl Signs {
    fn new(page: &PageMap, higher: &PageMap) -> Option<Self> {
        let (low, far) = (page.low()?, higher.low()?);
        let (cols, rows) = (page.grid.cols as usize, page.grid.rows as usize);
        let far = &far[far.len().checked_sub(low.len())?..];
        let backgrounds = higher.backgrounds();
        // How much a cell stands out from what is around it, as a difference of means.
        let ink = |cell: Cell, x: usize| {
            if cell.contrast() >= STRUCTURE {
                let below = cell.mean().saturating_sub(cell.min());
                let above = cell.max().saturating_sub(cell.mean());
                return i32::from(below.min(above)) * 3 / 2;
            }
            let apart = backgrounds[x].iter().map(|b| b.abs_diff(cell.mean()));
            i32::from(apart.min().filter(|&a| a > TOLERANCE).unwrap_or(0))
        };
        // The row from the top that shows the middle of a row from below.
        let above = u32::from(page.first_low() * 2 >= page.grid.cell as i32);
        let apart = |a: Cell, b: Cell| i32::from(a.mean().abs_diff(b.mean()));
        let sign = |i: usize| {
            let (x, y) = ((i % cols) as u32, (i / cols) as u32);
            let y = (y + above).min(page.grid.rows - 1);
            let ink = ink(low[i], x as usize).max(ink(far[i], x as usize));
            if ink == 0 {
                return Sign::default();
            }
            let changed = apart(page.at(x, y), higher.at(x, y)).min(ink);
            // A page of a broken height is rounded. The samples can hit a thin line in only one
            // of both then.
            let edges = low[i].edge().zip(far[i].edge());
            let missing = match edges.is_some_and(|(a, b)| (a.0 - b.0).abs() <= NEAR_PX) {
                true => 0,
                false => apart(low[i], far[i]),
            };
            Sign {
                pull: match changed.max(missing) > i32::from(TOLERANCE) {
                    true => changed - MISSES * missing,
                    false => 0,
                },
                ink,
                missing,
                changed,
                has_shape: low[i].contrast().max(far[i].contrast()) >= STRUCTURE,
            }
        };
        Some(Self {
            cols,
            rows,
            cells: (0..low.len()).map(sign).collect(),
        })
    }

    fn within(&self, rows: Range<usize>, cols: Range<usize>) -> impl Iterator<Item = &Sign> {
        rows.flat_map(move |y| &self.cells[y * self.cols..][cols.clone()])
    }

    fn pull(&self, rows: Range<usize>, cols: Range<usize>) -> i32 {
        self.within(rows, cols).map(|s| s.pull).sum()
    }

    /// The share of what these cells show that is missing below. Nothing misses nothing.
    fn missing(&self, rows: Range<usize>, cols: Range<usize>) -> f32 {
        let (ink, missing) = self
            .within(rows, cols)
            .fold((0, 0), |sum, s| (sum.0 + s.ink, sum.1 + s.missing));
        missing as f32 / ink.max(1) as f32
    }

    /// Whether a row shows something that is still at its old place, and not below.
    fn stays(&self, y: usize, cols: &Range<usize>) -> bool {
        let row = self.within(y..y + 1, cols.clone());
        let (ink, changed) = row.fold((0, 0), |sum, s| (sum.0 + s.ink, sum.1 + s.changed));
        self.pull(y..y + 1, cols.clone()) < -STAYS
            && (changed as f32) < ink as f32 * MOST_CHANGED
            && self.missing(y..y + 1, cols.clone()) > FITS
    }

    /// Whether a row shows something that hangs.
    fn hangs(&self, y: usize, cols: &Range<usize>) -> bool {
        self.pull(y..y + 1, cols.clone()) >= cols.len() as i32 * ROW_PULL
            && self.missing(y..y + 1, cols.clone()) <= MOST_MISSING_ROW
    }

    /// Whether a row shows something, and all of it is below, too.
    fn fits(&self, y: usize, cols: &Range<usize>) -> bool {
        let ink: i32 = self.within(y..y + 1, cols.clone()).map(|s| s.ink).sum();
        ink >= cols.len() as i32 * ROW_PULL && self.missing(y..y + 1, cols.clone()) <= FITS
    }

    /// The same as [`Self::hangs`] without the plain space of a page and of a field.
    fn shape_hangs(&self, y: usize, cols: &Range<usize>) -> bool {
        let shapes = self.within(y..y + 1, cols.clone()).filter(|s| s.has_shape);
        let (pull, ink, missing) = shapes.fold((0, 0, 0), |sum, s| {
            (sum.0 + s.pull, sum.1 + s.ink, sum.2 + s.missing)
        });
        pull >= cols.len() as i32 * ROW_PULL && missing as f32 <= ink as f32 * MOST_MISSING
    }

    /// The part below the row `least` with the most pull, if that is enough.
    fn part(&self, least: usize) -> Option<Part> {
        let first_bar = self.rows - self.rows / MOST_BAR;
        // The pull of every column from a row on, and the most pull of a bar that ends to the
        // left of every column, and of one that begins there.
        let mut columns = vec![0; self.cols];
        let (mut lefts, mut rights) = (vec![0; self.cols + 1], vec![0; self.cols + 1]);
        let add = |columns: &mut [i32], y: usize| {
            let row = self.within(y..y + 1, 0..self.cols);
            columns.iter_mut().zip(row).for_each(|(c, s)| *c += s.pull);
        };
        for y in (first_bar..self.rows).rev() {
            add(&mut columns, y);
            let (mut left, mut right) = (0, 0);
            for x in 0..self.cols {
                left += columns[x];
                lefts[x + 1] = left.max(lefts[x + 1]);
                let x = self.cols - 1 - x;
                right += columns[x];
                rights[x] = right.max(rights[x]);
            }
        }
        columns.fill(0);
        let mut best = (0, 0..0, 0);
        for top in (least..self.rows).rev() {
            add(&mut columns, top);
            let (pull, cols) = most(&columns, &lefts, &rights);
            if pull > best.0 {
                best = (pull, cols, top);
            }
        }
        let (_, cols, top) = best;
        // The end of a scroll bar is no part.
        if cols.len() <= SCROLL_COLS {
            return None;
        }
        let inner = Part::inner(&cols);
        let first = (top..self.rows).find(|&y| self.hangs(y, &inner))?;
        let mut part = Part {
            pull: 0,
            top: self.grown(first, least, &inner),
            cols,
            bars: [None, None],
        };
        part.pull = self.pull(part.top..self.rows, part.cols.clone());
        let missing = self.missing(part.top..self.rows, part.cols.clone());
        part.bars = part.ends(self.cols).map(|cols| {
            let (pull, bar) = self.bar(first_bar, &cols)?;
            part.pull += pull;
            Some(bar)
        });
        let least = LEAST_PULL.0 + LEAST_PULL.1 * missing;
        (part.pull as f32 >= least && missing <= MOST_MISSING).then_some(part)
    }

    /// The first row of what hangs from the row `first` on, together with the rows above it
    /// that fit. They can look much the same at both places.
    fn grown(&self, first: usize, least: usize, cols: &Range<usize>) -> usize {
        let mut top = first;
        for y in (least..first).rev() {
            if self.fits(y, cols) {
                top = y;
            } else if y + UNCLEAR_ROWS < top || self.stays(y, cols) {
                break;
            }
        }
        top
    }

    /// How much what hangs in the columns next to a part pulls, and its first row, which is
    /// `least` at least.
    fn bar(&self, least: usize, cols: &Range<usize>) -> Option<(i32, usize)> {
        let from = |y: usize| self.pull(y..self.rows, cols.clone());
        // Plain rows above it make no difference.
        let bar = (least..self.rows).rev().max_by_key(|&y| from(y))?;
        let first = (bar..self.rows).find(|&y| self.pull(y..y + 1, cols.clone()) > 0)?;
        // Something can fit by chance.
        let fits = self.missing(bar..self.rows, cols.clone()) <= MOST_MISSING;
        fits.then(|| (from(bar), self.grown(first, least, cols)))
    }
}

/// The run of columns with the largest sum, together with the best bars on both sides of it.
/// They count less, so what is as high as the rest belongs to that.
fn most(columns: &[i32], lefts: &[i32], rights: &[i32]) -> (i32, Range<usize>) {
    let mut best = (0, 0..0);
    let (mut sum, mut from) = (0, 0);
    for (x, column) in columns.iter().enumerate() {
        if sum <= lefts[x] * 2 / 3 {
            (sum, from) = (lefts[x] * 2 / 3, x);
        }
        sum += column;
        if sum + rights[x + 1] * 2 / 3 > best.0 {
            best = (sum + rights[x + 1] * 2 / 3, from..x + 1);
        }
    }
    best
}

impl PageMap {
    /// What hangs at the lower edge, as seen in `higher`: the same page in a higher window.
    pub(super) fn hanging(&self, higher: &Self) -> Option<Hanging> {
        let by = higher.size.1.checked_sub(self.size.1)?;
        let is_same = self.grid.cell == higher.grid.cell
            && self.grid.cols == higher.grid.cols
            && self.dpi == higher.dpi;
        if !is_same || by < LEAST_LOGICAL_PX * self.dpi.max(96) / 96 {
            return None;
        }
        let signs = Signs::new(self, higher)?;
        let part = signs.part(self.caption_rows() as usize)?;
        let (left, right) = self.beside(&signs, &part);
        let above = self.above(higher, &signs, &part)?;
        let [on_left, on_right] = part.ends(signs.cols);
        let bar = |row: Option<usize>, cols: Range<usize>, width: i32| {
            let row = row.filter(|_| width > 0)?;
            Some(self.size.1 as i32 - self.bar_from(higher, &signs, row, cols)?)
        };
        Some(Hanging {
            left,
            right,
            above,
            bars: (
                bar(part.bars[0], on_left, left).unwrap_or(0),
                bar(part.bars[1], on_right, right).unwrap_or(0),
            ),
        })
    }

    pub(super) fn first_low(&self) -> i32 {
        self.grid.first_low(self.size.1, self.dpi) as i32
    }

    pub(super) fn low_row(&self, row: usize) -> i32 {
        self.first_low() + row as i32 * self.cell_px()
    }

    /// The colors of the plain space around every column: that of the page, of a side bar or of
    /// a large picture.
    fn backgrounds(&self) -> Vec<Vec<u8>> {
        let cols = self.grid.cols as usize;
        // How often every color comes up to a column. Its neighbors count, too.
        let mut sums = vec![[0u32; 258]; cols + 1];
        for x in 0..cols {
            sums[x + 1] = sums[x];
            for cell in (0..self.grid.rows).map(|y| self.at(x as u32, y)) {
                if cell.contrast() <= TOLERANCE {
                    for count in &mut sums[x + 1][usize::from(cell.mean())..][..3] {
                        *count += 1;
                    }
                }
            }
        }
        let near = (cols / 6).max(4);
        let around = |x: usize| {
            let (from, to) = (
                &sums[x.saturating_sub(near)],
                &sums[(x + near + 1).min(cols)],
            );
            let count = |color: u8| {
                let at = usize::from(color) + 1;
                to[at] - from[at]
            };
            // Every cell counts for three colors.
            let all: u32 = (0..258).map(|at| to[at] - from[at]).sum::<u32>() / 3;
            (0..=255)
                .filter(|&c| count(c) > 0 && count(c) * COMMON >= all)
                .collect()
        };
        (0..cols).map(around).collect()
    }

    /// The widths of what stays next to a part: up to a change of color between them, or else
    /// to its last column.
    fn beside(&self, signs: &Signs, part: &Part) -> (i32, i32) {
        let (width, cell, cols) = (self.size.0 as i32, self.cell_px(), &part.cols);
        let pull = |cols: Range<usize>| signs.pull(part.top..signs.rows, cols);
        let stays = |x: &usize| pull(*x..x + 1) < -STAYS;
        let edges = self.edges(self.caption_rows());
        let edges = || edges.iter().map(|&x| x as usize);
        let edge_px = |x: usize| self.edge_at(x as u32) * cell / PARTS as i32;
        // Its first and its last columns can be the empty ends of a list next to it.
        let least = pull(cols.clone()) / cols.len() as i32 / 4;
        let hangs = |x: &usize| pull(*x..x + 1) > least.max(STAYS);
        let start = cols.clone().find(hangs).unwrap_or(cols.start);
        let end = cols.clone().rfind(hangs).map_or(cols.end, |x| x + 1);

        let before = (0..start).rev().find(stays).map(|x| x + 1);
        let edge = edges().find(|x| (before.unwrap_or(0)..=start).contains(x));
        // The border between them can go along, but not a part of the text.
        let left = edge.map(|x| edge_px(x) - self.line_px());
        let left = left.or(before.map(|x| x as i32 * cell)).unwrap_or(0);

        // Even a scroll bar can hang, right before the border.
        let after = (end..signs.cols).find(stays);
        let edge = edges().rfind(|x| (end - 1..=after.unwrap_or(signs.cols)).contains(x));
        let right = edge.or(after).filter(|x| x + SCROLL_COLS < signs.cols);
        let from = |x| {
            if edge.is_some() {
                edge_px(x)
            } else {
                x as i32 * cell
            }
        };
        (left.max(0), right.map_or(0, |x| width - from(x)))
    }

    /// Where the part has to be cut above, and what is there. A line that stays has to be
    /// above the cut, and one that moves along below it. `None` if a cut would go through
    /// something, because only a piece of it was found.
    fn above(&self, higher: &Self, signs: &Signs, part: &Part) -> Option<Above> {
        let by = higher.size.1 as i32 - self.size.1 as i32;
        let cols = Part::inner(&part.cols);
        let rules = |rows: Range<usize>| rows.filter_map(|row| Some((row, self.rule(row, &cols)?)));
        // Whether the part goes on up to this row.
        let reaches = |row: &usize| {
            let between = *row..part.top.max(*row);
            between.len() <= CUT_ROWS && signs.missing(between, cols.clone()) <= MOST_MISSING_CUT
        };
        // The last line of a title bar, or of the tabs below it.
        let end = (part.top + 1).min(signs.rows);
        let mut head = None;
        for (row, rule) in rules(0..end).filter(|(_, rule)| higher.has_rule(*rule, &cols)) {
            // A line at the end of a row has its lower end in the next one.
            let is_same = head.is_some_and(|(_, above)| rule - above <= self.line_px() + 1);
            head = if is_same { head } else { Some((row, rule)) };
        }
        if let Some((row, rule)) = head
            && rule <= self.most_head()
            && reaches(&(row + 1))
        {
            return Some(Above::Head(rule + self.line_px()));
        }
        let last = (0..part.top).rev().find(|&y| signs.stays(y, &cols));
        let first = last.map_or(0, |y| y + 1);
        // Without a line, it begins with the first row that does not stay.
        let top = (first..part.top).find(reaches).unwrap_or(part.top);
        if self.low_row(top) <= self.most_head() {
            return Some(Above::Head(self.low_row(top)));
        }
        let own = |top: i32| Some(Above::Page(self.size.1 as i32 - top));
        for row in first.saturating_sub(1)..signs.rows.min(part.top + PADDING_ROWS + 1) {
            // It can have something else next to it, like a profile next to a field.
            if let Some((rule, cols)) = self.part_rule(row, &cols)
                && higher.has_rule(rule + by, &cols)
            {
                return own(rule);
            }
            if row >= part.top && signs.shape_hangs(row, &cols) {
                break;
            }
        }
        let mut above = signs.within(part.top.saturating_sub(1)..part.top, cols.clone());
        own(self.low_row(part.top)).filter(|_| above.all(|s| s.ink == 0))
    }

    /// The first line of pixels of the bar in the rows from `bar` on, next to a part. `None` if
    /// that would be in the middle of something.
    fn bar_from(
        &self,
        higher: &Self,
        signs: &Signs,
        bar: usize,
        cols: Range<usize>,
    ) -> Option<i32> {
        let by = higher.size.1 as i32 - self.size.1 as i32;
        let above = bar.saturating_sub(1);
        let rule = (bar.saturating_sub(PADDING_ROWS)..=bar).find_map(|row| {
            let (rule, cols) = self.part_rule(row, &cols)?;
            let moves = higher.has_rule(rule + by, &cols);
            let stays = higher.has_rule(rule, &cols);
            // A line further up can belong to what is above it.
            let is_own = if row < above {
                moves && !stays
            } else {
                moves || !stays
            };
            is_own.then_some(rule)
        });
        let is_plain = || signs.within(above..bar, cols.clone()).all(|s| s.ink == 0);
        rule.or_else(|| is_plain().then(|| self.low_row(bar)))
    }

    /// How high a thin line is.
    pub(super) fn line_px(&self) -> i32 {
        self.dpi.max(96).div_ceil(96) as i32
    }

    /// How far down something that stays at the top can reach.
    pub(super) fn most_head(&self) -> i32 {
        let title = TITLE_LOGICAL_PX * self.dpi.max(96) / 96;
        let most = self.toolbar_rows() * self.grid.cell + title;
        most.min(self.size.1 * 2 / 5) as i32
    }

    /// The lines of pixels in a row from below at which something begins or ends, by column.
    fn edges_in(&self, row: usize) -> impl Iterator<Item = Option<i32>> {
        let cols = self.grid.cols as usize;
        let low = self.low().map_or(&[][..], |low| &low[row * cols..][..cols]);
        low.iter().map(|cell| {
            let (at, is_end) = cell.edge()?;
            Some(if is_end { at - self.line_px() } else { at }.max(0))
        })
    }

    /// The line of pixels at which something begins or ends all along these columns of a row
    /// from below.
    fn rule(&self, row: usize, cols: &Range<usize>) -> Option<i32> {
        let (rule, found) = self.rules(row, cols).max_by_key(|(_, found)| found.0)?;
        (found.0 as f32 >= cols.len().max(1) as f32 * RULE_SHARE).then_some(rule)
    }

    /// The highest such line in a part of these columns, and which these are.
    fn part_rule(&self, row: usize, cols: &Range<usize>) -> Option<(i32, Range<usize>)> {
        self.rules(row, cols).find_map(|(rule, (count, span))| {
            let is_rule = count >= RULE_COLS.max(cols.len() / 4)
                && count as f32 >= span.len() as f32 * RULE_SHARE;
            is_rule.then_some((rule, span))
        })
    }

    /// All lines in a row, with the number of cells that have them, and where these are.
    pub(super) fn rules(
        &self,
        row: usize,
        cols: &Range<usize>,
    ) -> impl Iterator<Item = (i32, (usize, Range<usize>))> {
        // How many cells have one at every pixel, and the first and the last of them. There is
        // one more pixel on both sides.
        let cell = self.grid.cell as usize;
        let mut found = vec![(0, usize::MAX, 0); cell + 2];
        for (x, at) in self.edges_in(row).enumerate() {
            let at = at.filter(|_| cols.contains(&x));
            if let Some(found) = at.and_then(|at| found.get_mut(at as usize + 1)) {
                *found = (found.0 + 1, found.1.min(x), x);
            }
        }
        let top = self.low_row(row);
        (0..cell).filter_map(move |at| {
            // Smooth edges can be a pixel apart. The middle one of them counts.
            let near = &found[at..at + 3];
            let count: usize = near.iter().map(|f| f.0).sum();
            let span = near.iter().map(|f| f.1).min()?..near.iter().map(|f| f.2).max()? + 1;
            (count > 0 && near[1].0 * 3 >= count).then_some((top + at as i32, (count, span)))
        })
    }

    /// Whether there is such a line at this distance from the top.
    pub(super) fn has_rule(&self, at: i32, cols: &Range<usize>) -> bool {
        // A page of a broken height is rounded, and the line can be in the next row then.
        let row = (at - self.first_low()).div_euclid(self.cell_px());
        (row - 1..=row + 1)
            .filter_map(|row| usize::try_from(row).ok())
            .filter(|&row| row < self.grid.rows as usize)
            .filter_map(|row| self.rule(row, cols))
            .any(|rule| (rule - at).abs() <= NEAR_PX)
    }

    /// Whether `part`, which was seen in `other`, still hangs like that in this page of the
    /// same size: a field or a terminal has to begin at the same line, and text below a title
    /// bar has to reach down to the lower edge.
    pub(super) fn hangs_like(&self, other: &Self, part: &Hanging) -> bool {
        if !self.has_cells_of(other) {
            return false;
        }
        let (rows, cols) = self.cells_of(part);
        match part.above {
            Above::Page(_) => {
                let top = part.top(self.size.1 as i32);
                let has_line = |page: &Self| page.has_rule(top, &cols);
                has_line(self) && has_line(other) || self.ends_like(other, part)
            }
            Above::Head(_) => {
                let Some(low) = self.low() else {
                    return false;
                };
                let row = |y: usize| &low[y * self.grid.cols as usize..][cols.clone()];
                let (mut gap, mut longest) = (0, 0);
                for y in rows.clone() {
                    let is_empty = row(y).iter().all(|cell| cell.contrast() < STRUCTURE);
                    gap = if is_empty { gap + 1 } else { 0 };
                    longest = longest.max(gap);
                }
                longest * 4 <= rows.len()
            }
        }
    }

    /// Whether the last rows of `part` show the same as in `other`, which has the same size.
    /// The messages of a chat change, but the field below them does not.
    pub(super) fn ends_like(&self, other: &Self, part: &Hanging) -> bool {
        if !self.has_cells_of(other) {
            return false;
        }
        let Some((low, old)) = self.low().zip(other.low()) else {
            return false;
        };
        let (rows, cols) = self.cells_of(part);
        let last = rows.end.saturating_sub(FIELD_ROWS).max(rows.start)..rows.end;
        let (mut all, mut same) = (0, 0);
        for i in last.flat_map(|y| cols.clone().map(move |x| (x, y))) {
            let i = i.1 * self.grid.cols as usize + i.0;
            if low[i].contrast().max(old[i].contrast()) >= STEP {
                all += 1;
                same += usize::from(low[i].equals(old[i]));
            }
        }
        all >= FEW_CELLS && same * 3 >= all * 2
    }

    /// The rows from below and the columns that show only `part`.
    fn cells_of(&self, part: &Hanging) -> (Range<usize>, Range<usize>) {
        let first = |px: i32| (px.max(0) as u32).div_ceil(self.grid.cell) as usize;
        let (rows, cols) = (self.grid.rows as usize, self.grid.cols as usize);
        let top = first(part.top(self.size.1 as i32) - self.first_low()).min(rows);
        let end = ((self.size.0 as i32 - part.right) / self.cell_px()) as usize;
        let left = first(part.left).min(cols);
        (top..rows, left..end.clamp(left, cols))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::tests::drawn;
    use super::*;

    const LINE: u8 = 60;
    const PAGE: u8 = 20;
    pub(in super::super) const LIST: i32 = 200;
    pub(in super::super) const TITLE: i32 = 52;
    pub(in super::super) const PROFILE: i32 = 53;
    pub(in super::super) const FIELD: Range<i32> = 14..110;

    /// Lines of text that differ from each other. `line` says what is written there.
    fn letters(line: i32, x: i32, y: i32) -> bool {
        let letter = (line * 97 + x.div_euclid(8)) as u32;
        let look = letter
            .wrapping_mul(2_654_435_761)
            .rotate_left(11)
            .wrapping_mul(2_654_435_761);
        let is_space = look.is_multiple_of(7);
        let pixel = 8 + x.rem_euclid(8) / 2 + y.div_euclid(3) * 4;
        !is_space && (0..12).contains(&y) && look >> pixel & 1 == 1
    }

    /// A made-up app with a list on the left.
    #[derive(Copy, Clone)]
    pub(in super::super) struct App {
        /// What is written in it.
        pub topic: i32,
        pub body: Body,
        /// The width of another list on the right.
        pub panel: i32,
        /// The most width of a column in the middle, where text wraps, or 0.
        pub column: i32,
        /// The color of both lists.
        pub list: u8,
        /// How much too high everything hangs, because its height was rounded.
        pub rounded: i32,
    }

    #[derive(Copy, Clone, Debug)]
    pub(in super::super) enum Body {
        /// The last message is right above the field.
        Chat,
        /// The first messages are at the top.
        NewChat,
        Article,
        /// All rows look alike.
        Table,
        /// The lower part is a terminal, above a status bar that is as wide as the window.
        Editor,
        /// It has a bar at the lower edge instead of a list.
        Player,
    }

    impl App {
        pub fn new(body: Body) -> Self {
            Self {
                topic: 1,
                body,
                panel: 0,
                column: 0,
                list: PAGE + 14,
                rounded: 0,
            }
        }

        fn luma(self, (w, h): (i32, i32), x: i32, y: i32) -> u8 {
            let text = |line, x, y| if letters(line, x, y) { 200 } else { PAGE };
            let rows = |first: i32, x: i32, y: i32, pitch: i32| match y {
                0.. => text(first + y / pitch, x, y % pitch - 5),
                _ => PAGE,
            };
            let low = h - y - self.rounded;
            // What is in a bar does not depend on its width.
            let bar = |line: i32, y: i32| match x {
                20..180 => text(line, x - 20, y),
                _ if (30..170).contains(&(w - x)) => text(line + 1, 170 - (w - x), y),
                _ => PAGE,
            };
            match self.body {
                Body::Player if low <= 72 => match low {
                    72 => return LINE,
                    _ => return bar(500, 45 - low),
                },
                Body::Editor if low <= 22 => return bar(600, 17 - low).max(90),
                Body::Player => return rows(700, x - 40, y - 20, 24),
                _ => {}
            }
            let profile = if matches!(self.body, Body::Editor) {
                0
            } else {
                PROFILE
            };
            let in_list = |luma: u8| if luma == PAGE { self.list } else { luma };
            if x < LIST {
                return in_list(match (x, low) {
                    (x, _) if x == LIST - 1 => LINE,
                    (_, low) if low == profile => LINE,
                    (16..48, low) if low < profile => 120,
                    (_, low) if low < profile => text(800, x - 60, 33 - low),
                    _ if x < LIST - 20 => rows(900, x - 16, y - 60, 34),
                    _ => PAGE,
                });
            }
            if x >= w - self.panel {
                return in_list(match x - (w - self.panel) {
                    0 => LINE,
                    x => rows(1100, x - 24, y - 60, 38),
                });
            }
            if y < TITLE {
                return if y == TITLE - 1 {
                    LINE
                } else {
                    text(1300, x - 216, y - 20)
                };
            }
            let room = w - self.panel - LIST - 48;
            let end = if self.column > 0 {
                room.min(self.column)
            } else {
                room
            };
            let x = x - LIST - 24 - (room - end) / 2;
            let within = (0..end).contains(&x);
            let is_field = matches!(self.body, Body::Chat | Body::NewChat)
                && within
                && FIELD.contains(&(low - 1));
            if is_field {
                let is_edge = x == 0 || x == end - 1 || low == FIELD.end || low == FIELD.start + 1;
                let inside = match x {
                    16..216 => text(1400, x - 16, FIELD.end - low - 20),
                    _ => PAGE,
                };
                return if is_edge { LINE } else { inside.max(PAGE + 12) };
            }
            if matches!(self.body, Body::Editor) && low == 200 {
                return LINE;
            }
            let topic = self.topic * 1000;
            // Lines of code are as long as they are.
            let code = |line: i32, x: i32, y: i32| match x < 120 + line * 53 % 300 {
                true => text(line, x, y),
                false => PAGE,
            };
            // The lines end anywhere.
            let line = |line: i32, x: i32, y: i32| match x < end - line * 53 % 90 {
                true => text(line, x, y),
                false => PAGE,
            };
            // Paragraphs of four lines. The last one is short, and there is space below it.
            let wrapped = |row: i32, x: i32, y: i32| match row.rem_euclid(5) {
                0..3 => text(topic + row, x, y),
                3 if x < end / 3 => text(topic + row, x, y),
                _ => PAGE,
            };
            match self.body {
                _ if !within => PAGE,
                Body::Chat => match low - FIELD.end - 14 {
                    low @ 0.. if self.column > 0 => wrapped(-1 - low / 22, x, 16 - low % 22),
                    low @ 0.. => line(topic + low / 22, x, 16 - low % 22),
                    _ => PAGE,
                },
                Body::NewChat if y >= TITLE + 8 * 22 => PAGE,
                Body::Editor if low < 200 => {
                    code(topic + 500 + (200 - low) / 19, x, (200 - low) % 19 - 5)
                }
                Body::Editor => code(topic + (y - TITLE) / 22, x, (y - TITLE) % 22 - 5),
                Body::Table if x % 160 >= 130 => PAGE,
                Body::Table => text(topic, x, (y - TITLE) % 30 - 8),
                _ if self.column > 0 => wrapped((y - TITLE) / 22, x, (y - TITLE) % 22 - 5),
                _ => line(topic + (y - TITLE) / 22, x, (y - TITLE) % 22 - 5),
            }
        }

        pub fn page(self, size: (i32, i32)) -> PageMap {
            self.scaled(size, 96)
        }

        /// The same on a display with this scale. The size is in physical pixels.
        fn scaled(self, size: (i32, i32), dpi: u32) -> PageMap {
            let logical = |px: i32| px * 96 / dpi as i32;
            let all = (logical(size.0), logical(size.1));
            drawn((size.0 as u32, size.1 as u32), dpi, |x, y| {
                self.luma(all, logical(x as i32), logical(y as i32))
            })
        }

        /// What hangs in it, as seen when a window of this width gets higher.
        fn hanging(self, width: i32, (low, high): (i32, i32), next: Self) -> Option<Hanging> {
            let (low, high) = (self.page((width, low)), next.page((width, high)));
            assert_eq!(high.hanging(&low), None, "from the lower one only");
            low.hanging(&high)
        }
    }

    impl PageMap {
        /// A chat with a list on the left. Other messages have another `topic`.
        pub(in crate::render::compositor) fn chat(size: (i32, i32), topic: i32) -> Self {
            let chat = App::new(Body::Chat);
            App { topic, ..chat }.page(size)
        }

        /// The same on a display with this scale.
        pub(in crate::render::compositor) fn scaled_chat(size: (i32, i32), dpi: u32) -> Self {
            App::new(Body::Chat).scaled(size, dpi)
        }

        /// The same with its messages in the middle.
        pub(in crate::render::compositor) fn chat_in_the_middle(
            size: (i32, i32),
            topic: i32,
        ) -> Self {
            let chat = App::new(Body::Chat);
            let column = 480;
            App {
                topic,
                column,
                ..chat
            }
            .page(size)
        }

        /// Text next to such a list, in the middle or as wide as the page.
        pub(in crate::render::compositor) fn article(
            size: (i32, i32),
            is_in_the_middle: bool,
        ) -> Self {
            let column = if is_in_the_middle { 480 } else { 0 };
            let article = App::new(Body::Article);
            App { column, ..article }.page(size)
        }
    }

    /// Cells lie on the text in many ways.
    const HEIGHTS: [(i32, i32); 7] = [
        (500, 900),
        (431, 873),
        (520, 555),
        (611, 1202),
        (704, 1007),
        (873, 1741),
        (1000, 1405),
    ];

    /// Whether a cut is between a list of this width and the text next to it. The border can
    /// be on either side.
    fn is_between(cut: i32, list: i32) -> bool {
        (list - 3..=list + 24).contains(&cut)
    }

    #[test]
    fn a_full_chat_hangs_below_its_title_bar() {
        let chat = App::new(Body::Chat);
        for width in [820, 1403] {
            for heights in HEIGHTS {
                let part = chat.hanging(width, heights, chat).expect("it hangs");
                assert_eq!(part.above, Above::Head(TITLE), "{heights:?}");
                assert_eq!(part.bars, (PROFILE, 0), "{heights:?}");
                assert_eq!(part.right, 0, "{heights:?}");
                assert!(is_between(part.left, LIST), "{part:?}");
                assert_eq!(part.bar(), None);
                assert_eq!(part.top(heights.1), TITLE);
                // Without a change of color, the text tells where it begins.
                let flat = App { list: PAGE, ..chat };
                let part = flat.hanging(width, heights, flat).expect("it hangs");
                assert!(is_between(part.left, LIST), "{part:?}");
                assert_eq!(part.above, Above::Head(TITLE), "{heights:?}");
            }
        }
    }

    #[test]
    fn a_pixel_makes_no_difference() {
        for body in [Body::Chat, Body::NewChat, Body::Editor] {
            let app = App::new(body);
            for heights in HEIGHTS {
                let exact = app.hanging(1000, heights, app).expect("it hangs");
                for (now, next) in [(0, 1), (1, 0)] {
                    let rounded = |rounded| App { rounded, ..app };
                    let part = rounded(now).hanging(1000, heights, rounded(next));
                    let part = part.unwrap_or_else(|| panic!("{heights:?} by {now} and {next}"));
                    let top = |part: Hanging| part.top(heights.0);
                    assert!(top(exact).abs_diff(top(part)) <= 1, "{part:?} {exact:?}");
                    assert!(
                        exact.bars.0.abs_diff(part.bars.0) <= 2,
                        "{part:?} {exact:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_field_covers_messages_that_stay() {
        let chat = App::new(Body::NewChat);
        // It is there in a chat that has gone on, too.
        let later = App {
            topic: 5,
            ..App::new(Body::Chat)
        };
        let before = App::new(Body::Chat);
        for heights in HEIGHTS {
            for (now, next) in [(chat, chat), (before, later)] {
                let Some(part) = now.hanging(1000, heights, next) else {
                    panic!("nothing hangs from {heights:?}");
                };
                let own = heights.0 - part.top(heights.0);
                assert_eq!(own, FIELD.end, "{heights:?} {part:?}");
                assert_eq!(part.bars, (PROFILE, 0), "{heights:?}");
            }
        }
    }

    #[test]
    fn a_list_on_the_right_stays_where_it_is() {
        let chat = App {
            panel: 240,
            ..App::new(Body::Chat)
        };
        for heights in HEIGHTS {
            let part = chat.hanging(1100, heights, chat).expect("it hangs");
            assert_eq!(part.above, Above::Head(TITLE), "{heights:?}");
            assert!(is_between(part.right, chat.panel), "{part:?}");
            assert!(is_between(part.left, LIST), "{part:?}");
            // That list ends at the lower edge, but the profile is still there.
            assert_eq!(part.bars, (PROFILE, 0), "{heights:?}");
        }
    }

    #[test]
    fn a_terminal_hangs_below_an_editor() {
        let editor = App::new(Body::Editor);
        for heights in HEIGHTS {
            let part = editor.hanging(1200, heights, editor).expect("it hangs");
            assert_eq!(part.above, Above::Page(200), "{heights:?}");
            assert!(is_between(part.left, LIST), "{part:?}");
            // The status bar goes on below the list of files.
            assert_eq!(part.bars, (22, 0), "{heights:?}");
        }
    }

    #[test]
    fn a_bar_can_hang_alone() {
        let player = App::new(Body::Player);
        for heights in HEIGHTS {
            let part = player.hanging(1200, heights, player).expect("it hangs");
            assert_eq!(part.bar(), Some(72), "{heights:?} {part:?}");
        }
    }

    #[test]
    fn a_page_that_begins_at_the_top_hangs_nowhere() {
        for body in [Body::Article, Body::Table] {
            let (page, other) = (
                App::new(body),
                App {
                    topic: 7,
                    ..App::new(body)
                },
            );
            for heights in HEIGHTS {
                for next in [page, other] {
                    let part = page.hanging(1000, heights, next);
                    // Only the profile below the list does.
                    let moves = part.filter(|part| part.right < 1000 - LIST - 24);
                    assert_eq!(moves, None, "{heights:?}");
                }
            }
        }
    }

    #[test]
    fn another_page_of_the_same_app_can_hang_like_it() {
        let size = (1000, 700);
        let chat = App::new(Body::Chat);
        let part = chat.hanging(1000, (700, 1100), chat).unwrap();
        let old = chat.page(size);
        let hangs = |app: App| app.page(size).hangs_like(&old, &part);
        assert!(hangs(App { topic: 9, ..chat }), "a chat goes on");
        assert!(
            !hangs(App::new(Body::NewChat)),
            "there is nothing at the end"
        );
        for body in [Body::NewChat, Body::Editor] {
            let app = App::new(body);
            let part = app.hanging(1000, (700, 1100), app).unwrap();
            let (old, other) = (app.page(size), App { topic: 9, ..app }.page(size));
            assert!(other.hangs_like(&old, &part), "its text has changed");
            assert!(!App::new(Body::Article).page(size).hangs_like(&old, &part));
        }
    }

    #[test]
    fn a_chat_is_known_by_its_field() {
        let size = (1000, 700);
        for body in [Body::Chat, Body::NewChat] {
            let chat = App::new(body);
            let part = chat.hanging(1000, (700, 1100), chat).unwrap();
            let later = App { topic: 9, ..chat }.page(size);
            assert!(later.ends_like(&chat.page(size), &part));
            let other = App::new(Body::Article).page(size);
            assert!(!other.ends_like(&chat.page(size), &part));
        }
    }
}

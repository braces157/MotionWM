//! Finds what hangs at the lower edge while a window gets another width as well.
//!
//! Its text wraps elsewhere then, and what is in the middle moves by a part of a cell. So
//! cells cannot be compared one by one, as in `hang`. But a field, a terminal or a bar keeps
//! its height. It begins with a line at the same distance from the lower edge in both
//! pictures, and every row below that shows as much as before, wherever that is in the row.
//!
//! What stays next to it, like a list, ends with an edge from top to bottom. It is left out
//! if its rows show something else at the same distance from the lower edge.

use super::hang::{LEAST_LOGICAL_PX, NEAR_PX, RULE_COLS, RULE_SHARE, SCROLL_COLS};
use super::{Above, Cell, Hanging, PARTS, PageMap, TOLERANCE};
use crate::render::compositor::window_node::fitted::border_px;
use std::ops::Range;

/// Two rows show the same if that differs by less than this, because the ends of a field can
/// be anywhere in a cell. The samples hit other parts of the letters then, which makes up to
/// a fifth of a line of text.
const APART: i32 = 15;
const APART_SHARE: f32 = 0.2;
/// How much has to be the same below a line. A name and its picture show three times as much.
const LEAST_SAME: i32 = 90;
/// One part in so many can be something else, like the time.
const MOST_OTHER: i32 = 8;
/// A part can have this share of the lower window.
const MOST_HEIGHT: (i32, i32) = (3, 4);
/// What stays on one side has less than this share of a window.
const MOST_SIDE: (i32, i32) = (3, 5);
/// The rows below a title bar that tell whether the page above a field stays: so much of what
/// they show is the same then. Text can wrap elsewhere further down.
const FIRST_ROWS: usize = 6;
const FIRST_SHARE: f32 = 0.7;
/// So many empty rows are space that a page leaves, and not the distance between two lines.
const GAP_ROWS: usize = 5;
/// A list can have the same share of both windows, up to this many percent.
const NEAR_SHARE: i32 = 1;
/// Two places are the same if they differ by this many parts of a cell at most.
const NEAR_PARTS: i32 = 2;

/// The part that hangs in two pictures of different widths. It covers a page in both.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) struct Across {
    pub old: Hanging,
    pub new: Hanging,
    /// How far it moves across, in pixels.
    pub by: i32,
    /// It goes from one side of the page to the other, like a terminal.
    pub is_wide: bool,
    /// The height of it if it is only below a list on the left, like a profile.
    pub aside: Option<i32>,
    /// The page above it begins with the same rows in both. Otherwise it hangs as well, like
    /// the messages of a chat, or its text wraps elsewhere.
    pub stays: bool,
    /// Where the title bar ends, in pixels from the top.
    pub head: i32,
}

/// Where something begins or ends along a row.
#[derive(Copy, Clone)]
struct Line {
    /// How far it is from the lower edge.
    own: i32,
    /// How many columns show it. Text can hide it in others.
    count: usize,
    /// It begins and ends right at the sides of the page. A field keeps some space there.
    is_wide: bool,
}

/// Some columns of a page, from its lower edge up.
struct Columns {
    lines: Vec<Line>,
    /// How much every row shows.
    ink: Vec<i32>,
    cell: i32,
    /// The distance of the lowest row from the lower edge.
    border: i32,
}

/// What the columns of both pictures have in common.
#[derive(Copy, Clone)]
struct Common {
    /// The height of it.
    own: Both,
    same: i32,
    /// Its first line goes from one side to the other.
    is_wide: bool,
    /// The height of a field in it that has more above it, like messages.
    field: Option<Both>,
}

/// A length in both pictures, like the width of what stays on one side.
type Both = (i32, i32);

/// A part between what stays on both sides of it.
#[derive(Copy, Clone)]
struct Found {
    left: Both,
    right: Both,
    part: Common,
}

/// Two pictures of the same page.
struct Pair<'a> {
    old: &'a PageMap,
    new: &'a PageMap,
    /// The most height of a part.
    most: i32,
}

fn is_near(a: i32, b: i32) -> bool {
    is_near_by((a, b), NEAR_PX)
}

fn is_near_by((a, b): (i32, i32), by: i32) -> bool {
    (a - b).abs() <= by
}

impl Columns {
    fn has_line(&self, own: i32) -> bool {
        self.lines.iter().any(|line| is_near(line.own, own))
    }

    /// What both show in the rows below `own`: how much of it is the same, and how much is
    /// not. A row with a line in it depends on the width.
    fn compare(&self, other: &Self, own: i32) -> (i32, i32) {
        let place = |i: usize| self.border + i as i32 * self.cell;
        let lines = || self.lines.iter().chain(&other.lines);
        let rows = self.ink.iter().zip(&other.ink).enumerate();
        rows.take_while(|(i, _)| place(i + 1) <= own)
            .filter(|(i, _)| {
                let row = place(*i) - 1..=place(i + 1) + 1;
                !lines().any(|line| row.contains(&line.own))
            })
            .fold((0, 0), |sum, (_, (&a, &b))| match apart(a, b) {
                0 => (sum.0 + a.min(b), sum.1),
                apart => (sum.0, sum.1 + apart),
            })
    }

    /// The highest line of both with the same below it.
    fn common(&self, other: &Self, most: i32) -> Option<Common> {
        // Every line below it has to be in both, too.
        let alone = |a: &Self, b: &Self, own: i32| {
            let below = a.lines.iter().filter(|line| line.own < own - NEAR_PX);
            below.filter(|line| !b.has_line(line.own)).count()
        };
        let all = (self.lines.len() + other.lines.len()) as i32;
        let both = self.lines.iter().rev().filter_map(|line| {
            let to = other.lines.iter().find(|to| is_near(to.own, line.own))?;
            Some((line, to))
        });
        let mut both = both.filter(|(line, to)| line.own.max(to.own) <= most);
        let mut part = both.find_map(|(line, to)| {
            let own = line.own.min(to.own);
            let (same, others) = self.compare(other, own);
            let alone = (alone(self, other, own) + alone(other, self, own)) as i32;
            let is_part =
                same >= LEAST_SAME && others * MOST_OTHER <= same && alone * MOST_OTHER <= all;
            is_part.then_some(Common {
                own: (line.own, to.own),
                same,
                is_wide: line.is_wide && to.is_wide,
                field: None,
            })
        })?;
        // What is left of them is further down.
        let mut fields = both.filter(|(line, to)| {
            let (same, _) = self.compare(other, line.own.min(to.own));
            let is_wide = part.is_wide || line.is_wide && to.is_wide;
            !is_wide && same >= LEAST_SAME && part.same - same >= LEAST_SAME
        });
        part.field = fields.next_back().map(|(line, to)| (line.own, to.own));
        Some(part)
    }
}

/// How much two rows differ, less what the place of their cells can make up.
fn apart(a: i32, b: i32) -> i32 {
    let same = APART as f32 + a.max(b) as f32 * APART_SHARE;
    ((a - b).abs() - same as i32).max(0)
}

/// How often every color comes up. There is one more on both sides.
struct Colors([u16; 258]);

impl Colors {
    fn of<'a>(cells: impl Iterator<Item = &'a Cell>) -> Self {
        let mut counts = [0; 258];
        for cell in cells {
            counts[usize::from(cell.mean()) + 1] += 1;
        }
        Self(counts)
    }

    /// The most common color together with those next to it, and how many cells have it.
    fn take(&mut self) -> (u8, u16) {
        let near = |at: usize| self.0[at - 1..=at + 1].iter().sum::<u16>();
        let at = (1..257).rev().max_by_key(|&at| near(at)).unwrap_or(1);
        let count = near(at);
        self.0[at - 1..=at + 1].fill(0);
        ((at - 1) as u8, count)
    }
}

/// How much a row shows: what stands out from its two most common colors, like those of a
/// field and of the page around it. `page` stands in if text covers all of the row.
fn ink(row: &[Cell], page: u8) -> i32 {
    let is_plain = |cell: &&Cell| cell.contrast() <= TOLERANCE;
    let mut plain = Colors::of(row.iter().filter(is_plain));
    let ((first, count), (second, others)) = (plain.take(), plain.take());
    let (first, second) = if count >= 2 {
        (first, (others >= 2).then_some(second))
    } else {
        // The edge of something can go through all of its cells.
        let (color, count) = Colors::of(row.iter()).take();
        (
            if usize::from(count) * 3 >= row.len() {
                color
            } else {
                page
            },
            None,
        )
    };
    let apart = |cell: &Cell| {
        let from = |color: u8| cell.mean().abs_diff(color);
        i32::from(second.map_or(from(first), |second| from(first).min(from(second))))
    };
    let shown = row.iter().map(apart);
    shown.filter(|&apart| apart > i32::from(TOLERANCE)).sum()
}

impl Pair<'_> {
    fn hanging(&self) -> Option<Across> {
        let [(lefts, other_left), (rights, other_right)] = self.sides();
        let parts = |from: &[Both], until: &[Both]| {
            let mut found = self.parts(from, until);
            found.retain(|found| !self.is_of_side(found, &lefts, &rights));
            found
        };
        let mut found = parts(&lefts, &rights);
        if found.is_empty() {
            let lefts: Vec<Both> = lefts.iter().copied().chain(other_left).collect();
            let rights: Vec<Both> = rights.iter().copied().chain(other_right).collect();
            found = parts(&lefts, &rights);
        }
        if found.is_empty() {
            return self.below_list(&lefts);
        }
        let Found { left, right, part } = self.without_sides(found)?;
        let end = self.end(right);
        let is_there = |side: Both| side.0 > 0 && side.1 > 0;
        let own = |bar: Option<Common>| bar.map_or((0, 0), |bar| bar.own);
        let on_left = own(self.part((0, 0), left).filter(|_| is_there(left)));
        let on_right = own(self.part(end, self.widths()).filter(|_| is_there(right)));
        let line = self.old.line_px();
        // It ends where a list does, and not where a panel on the right begins.
        let is_aside = !is_near(right.0, right.1) && is_near(end.0, end.1);
        let hanging = |left: i32, right, own, bars| Hanging {
            // The border between them can go along.
            left: (left - line).max(0),
            right,
            above: Above::Page(own),
            bars,
        };
        let cols = self.between(left, end);
        let head = self.head(&cols).unwrap_or(self.old.caption_end());
        Some(Across {
            old: hanging(left.0, right.0, part.own.0, (on_left.0, on_right.0)),
            new: hanging(left.1, right.1, part.own.1, (on_left.1, on_right.1)),
            by: match part.is_wide {
                true => 0,
                false => {
                    let field = part.field.unwrap_or(part.own);
                    self.moves_across(&cols, field).unwrap_or(0)
                }
            },
            is_wide: part.is_wide,
            aside: is_aside.then_some(part.own.0),
            stays: part.field.is_none() && self.stays(&cols, head, part.own),
            head,
        })
    }

    /// Nothing but what is below a list on the left.
    fn below_list(&self, lefts: &[Both]) -> Option<Across> {
        let below = lefts.iter().filter(|left| left.0 > 0);
        let below = below.filter_map(|&left| Some((self.part((0, 0), left)?, left)));
        let below: Vec<_> = below.collect();
        let (best, _) = below.iter().max_by_key(|below| below.0.same)?;
        // An edge further right can be one of the page next to it.
        let same = below
            .iter()
            .filter(|below| is_near(below.0.own.0, best.own.0));
        let &(part, left) = same.min_by_key(|below| below.1.0)?;
        let hanging = |right, own| Hanging {
            left: 0,
            right,
            above: Above::Page(own),
            bars: (0, 0),
        };
        let right = self.end(left);
        Some(Across {
            old: hanging(right.0, part.own.0),
            new: hanging(right.1, part.own.1),
            by: 0,
            is_wide: true,
            aside: Some(part.own.0),
            stays: true,
            head: self.old.caption_end(),
        })
    }

    fn widths(&self) -> Both {
        (self.old.size.0 as i32, self.new.size.0 as i32)
    }

    /// A distance from the right edge as one from the left edge.
    fn end(&self, right: Both) -> Both {
        let widths = self.widths();
        (widths.0 - right.0, widths.1 - right.1)
    }

    /// The columns between two edges, whose cells belong to neither side.
    fn between(&self, from: Both, until: Both) -> [Range<usize>; 2] {
        let cols = |page: &PageMap, from: i32, until: i32| {
            let cell = page.cell_px();
            let first = if from == 0 { 0 } else { from / cell + 2 };
            let end = (until / cell).clamp(0, page.grid.cols as i32);
            first.min(end) as usize..end as usize
        };
        [
            cols(self.old, from.0, until.0),
            cols(self.new, from.1, until.1),
        ]
    }

    fn part(&self, from: Both, until: Both) -> Option<Common> {
        let [old, new] = self.between(from, until);
        let (old, new) = (self.old.columns(old)?, self.new.columns(new)?);
        old.common(&new, self.most)
    }

    fn parts(&self, lefts: &[Both], rights: &[Both]) -> Vec<Found> {
        let sides = lefts
            .iter()
            .flat_map(|&left| rights.iter().map(move |&right| (left, right)));
        sides
            .filter_map(|(left, right)| {
                let part = self.part(left, self.end(right))?;
                Some(Found { left, right, part })
            })
            .collect()
    }

    /// Whether the columns between two edges have a line at this distance from the lower edge
    /// in each picture. `None` if there are too few of them to tell.
    fn has_line(&self, own: Both, from: Both, until: Both) -> [Option<bool>; 2] {
        let [old, new] = self.between(from, until);
        let has_line = |page: &PageMap, own: i32, cols: &Range<usize>| {
            (cols.len() >= RULE_COLS).then(|| page.has_rule(page.size.1 as i32 - own, cols))
        };
        [
            has_line(self.old, own.0, &old),
            has_line(self.new, own.1, &new),
        ]
    }

    /// Whether only what stays on one side of the page begins with the line of this part.
    fn is_of_side(&self, found: &Found, lefts: &[Both], rights: &[Both]) -> bool {
        let (from, until) = (found.left, self.end(found.right));
        let has_line = |from, until| self.has_line(found.part.own, from, until);
        let is_only = |side, page| side == [Some(true); 2] && page == [Some(false); 2];
        let mut lefts = lefts
            .iter()
            .filter(|left| left.0 > from.0 && left.1 > from.1);
        let ends = rights.iter().map(|&right| self.end(right));
        let mut ends = ends.filter(|end| end.0 < until.0 && end.1 < until.1);
        lefts.any(|&left| is_only(has_line(from, left), has_line(left, until)))
            || ends.any(|end| is_only(has_line(end, until), has_line(from, end)))
    }

    /// The best of these parts, without the columns at its sides that do not begin with the
    /// same line.
    fn without_sides(&self, mut found: Vec<Found>) -> Option<Found> {
        let mut best = *found.iter().max_by_key(|found| found.part.same)?;
        let own = best.part.own;
        let is_other = |from, until| self.has_line(own, from, until).contains(&Some(false));
        found.sort_by_key(|found| found.left.0 + found.right.0);
        for inner in found {
            let is_inside = |inner: Both, outer: Both| inner.0 >= outer.0 && inner.1 >= outer.1;
            let (left, right) = (inner.left != best.left, inner.right != best.right);
            if is_near(inner.part.own.0, own.0)
                && is_inside(inner.left, best.left)
                && is_inside(inner.right, best.right)
                && (!left || is_other(best.left, inner.left))
                && (!right || is_other(self.end(inner.right), self.end(best.right)))
            {
                best = inner;
            }
        }
        Some(best)
    }

    /// The widths of what can stay on the left and on the right of a part: up to an edge that
    /// both pictures have. Also up to the last one of each if a small window has no room for a
    /// list, or if that gets wider along with the window.
    fn sides(&self) -> [(Vec<Both>, Option<Both>); 2] {
        let widths = self.widths();
        let edges = |page: &PageMap, width: i32| -> [Vec<i32>; 2] {
            let least = SCROLL_COLS as i32 * page.cell_px();
            let edges = page.edges(page.caption_rows()).into_iter();
            let edges = edges.map(|x| page.edge_at(x) * page.cell_px() / PARTS as i32);
            let is_side = |side: &i32| *side > least && side * MOST_SIDE.1 < width * MOST_SIDE.0;
            let right = edges.clone().map(|x| width - x).filter(is_side).collect();
            [edges.filter(is_side).collect(), right]
        };
        let [old_left, old_right] = edges(self.old, widths.0);
        let [new_left, new_right] = edges(self.new, widths.1);
        [(old_left, new_left), (old_right, new_right)].map(|(old, new)| {
            let mut sides = vec![(0, 0)];
            for &a in &old {
                sides.extend(new.iter().filter(|&&b| is_near(a, b)).map(|&b| (a, b)));
            }
            let last = |side: &[i32]| side.iter().copied().max().unwrap_or(0);
            let other = (last(&old), last(&new));
            let share = (other.0 * 100 / widths.0, other.1 * 100 / widths.1);
            let is_like = other.0 == 0 || other.1 == 0 || is_near_by(share, NEAR_SHARE);
            (sides, Some(other).filter(|_| is_like))
        })
    }

    /// How far the last `own` pixels of these columns have moved across: as far as the left
    /// edge of a field, or of what is in it.
    fn moves_across(&self, [old, new]: &[Range<usize>; 2], own: Both) -> Option<i32> {
        let start = |page: &PageMap, own: i32, cols: &Range<usize>| {
            let first_row = (page.size.1 as i32 - own) / page.cell_px() + 1;
            let rows = first_row..page.grid.rows as i32;
            let first = |y: i32| {
                let mut cells = cols.clone().map(|x| (x, page.at(x as u32, y as u32)));
                cells.find_map(|(x, cell)| Some((x as u32 * PARTS + cell.first_part()?) as i32))
            };
            let mut starts: Vec<i32> = rows.filter_map(first).collect();
            starts.sort_unstable();
            let start = *starts.get(starts.len() / 2)?;
            // Round corners begin a bit later.
            let is_there = |at: &&i32| (**at - start).abs() <= NEAR_PARTS;
            (starts.iter().filter(is_there).count() * 2 > starts.len()).then_some(start)
        };
        let parts = start(self.new, own.1, new)? - start(self.old, own.0, old)?;
        if parts.abs() <= NEAR_PARTS {
            return Some(0);
        }
        let px = |parts: i32| parts * self.old.cell_px() / PARTS as i32;
        let wider = self.widths().1 - self.widths().0;
        let is_half = (2 * px(parts) - wider).abs() <= px(2 * NEAR_PARTS);
        Some(match is_half {
            true => wider.div_euclid(2),
            false => px(parts),
        })
    }

    /// Where the title bar of these columns ends: below the last line near the top that goes
    /// through all of them in both pictures.
    fn head(&self, [old, new]: &[Range<usize>; 2]) -> Option<i32> {
        let most = self.old.most_head().min(self.new.most_head());
        // The border of the window is a line as well.
        let least = border_px(self.old.dpi) + NEAR_PX;
        let lines = |page: &PageMap, cols: &Range<usize>| -> Option<Vec<i32>> {
            let columns = page.columns(cols.clone())?;
            let lines = columns.lines.iter().filter(|line| line.is_wide);
            let lines = lines.map(|line| page.size.1 as i32 - line.own);
            Some(lines.filter(|at| (least + 1..=most).contains(at)).collect())
        };
        let others = lines(self.new, new)?;
        let both = lines(self.old, old)?.into_iter();
        let both = both.filter(|&at| others.iter().any(|&to| is_near(at, to)));
        Some(both.max()? + self.old.line_px())
    }

    /// Whether the page between a title bar and a part of the height `own` stays at the top.
    /// It leaves its space above that part then, or its first rows show the same in both
    /// pictures. If it hangs, its last rows do.
    fn stays(&self, [old, new]: &[Range<usize>; 2], head: i32, own: Both) -> bool {
        let old = self.old.inks_between(old, head, own.0);
        let new = self.new.inks_between(new, head, own.1);
        // A chat with a few messages can begin at the top, or end at its field.
        let gap = |rows: &[i32]| rows.iter().take_while(|&&ink| ink == 0).count();
        let [above, below] = [0, 1].map(|end| gap(&old[end]).max(gap(&new[end])));
        if above.max(below) >= GAP_ROWS && above.min(below) * 2 < above.max(below) {
            return below > above;
        }
        let [first, last] = [0, 1].map(|end| {
            let rows = old[end].iter().zip(&new[end]).take(FIRST_ROWS);
            let (same, all) = rows.fold((0, 0), |sum, (a, b)| (sum.0 + a.min(b), sum.1 + a.max(b)));
            match same >= LEAST_SAME {
                true => same as f32 / all as f32,
                false => 0.0,
            }
        });
        first >= FIRST_SHARE && first >= last
    }
}

impl PageMap {
    /// What hangs at the lower edge in this page and in the same one in a window of another
    /// width and height.
    pub(super) fn hanging_across(&self, new: &Self) -> Option<Across> {
        let heights = (self.size().1, new.size().1);
        let is_same = self.grid.cell == new.grid.cell && self.dpi == new.dpi;
        let least = LEAST_LOGICAL_PX * self.dpi.max(96) / 96;
        if !is_same || heights.0.abs_diff(heights.1) < least {
            return None;
        }
        let pair = Pair {
            old: self,
            new,
            most: heights.0.min(heights.1) * MOST_HEIGHT.0 / MOST_HEIGHT.1,
        };
        pair.hanging()
    }

    /// Where the title bar ends without a line below it.
    fn caption_end(&self) -> i32 {
        self.caption_rows() as i32 * self.cell_px()
    }

    /// Some columns from below. `None` if that is too little to tell anything.
    fn columns(&self, cols: Range<usize>) -> Option<Columns> {
        if cols.len() < RULE_COLS {
            return None;
        }
        let low = self.low()?;
        let least = RULE_COLS.max(cols.len() / 4);
        // The first whole cell at the side of the page can be the one before these.
        let ends = [cols.start.saturating_sub(1), cols.end - 1];
        let mut lines: Vec<Line> = Vec::new();
        for row in (0..self.grid.rows as usize).rev() {
            let rules = self.rules(row, &cols).filter(|(_, (count, span))| {
                *count >= least && *count as f32 >= span.len() as f32 * RULE_SHARE
            });
            let rules = rules.map(|(at, (count, _))| Line {
                own: self.size.1 as i32 - at,
                count,
                is_wide: ends.iter().all(|&x| self.has_rule(at, &(x..x + 1))),
            });
            let rules: Vec<_> = rules.collect();
            for rule in rules.into_iter().rev() {
                // Smooth edges have two of them.
                match lines.last_mut() {
                    Some(last) if is_near(rule.own, last.own) => {
                        if rule.count > last.count {
                            *last = rule;
                        }
                    }
                    _ => lines.push(rule),
                }
            }
        }
        Some(Columns {
            lines,
            ink: self.inks(low, &cols).rev().collect(),
            cell: self.cell_px(),
            border: border_px(self.dpi),
        })
    }

    /// How much the rows between a title bar and a part of the height `own` show, from the
    /// upper end and from the lower one.
    fn inks_between(&self, cols: &Range<usize>, head: i32, own: i32) -> [Vec<i32>; 2] {
        let (height, cell) = (self.size.1 as i32, self.cell_px());
        let index = |at: i32| at.max(0) as usize;
        let top = self.inks(&self.cells[..self.grid.len()], cols);
        let top = top.take(index((height - own) / cell));
        let low = self.inks(self.low().unwrap_or_default(), cols).rev();
        let low = low.take(index((height - head) / cell));
        [
            top.skip((head as u32).div_ceil(self.grid.cell) as usize)
                .collect(),
            low.skip(index((own + 1 - border_px(self.dpi)) / cell + 1))
                .collect(),
        ]
    }

    /// How much every row of `cells` shows in these columns.
    fn inks<'a>(
        &'a self,
        cells: &'a [Cell],
        cols: &Range<usize>,
    ) -> impl DoubleEndedIterator<Item = i32> + ExactSizeIterator + 'a {
        let cols = cols.clone();
        let rows = cells.chunks_exact(self.grid.cols as usize);
        let rows = rows.map(move |row| &row[cols.clone()]);
        let plain = rows.clone().flatten();
        let page = Colors::of(plain.filter(|cell| cell.contrast() <= TOLERANCE)).take();
        rows.map(move |row| ink(row, page.0))
    }
}

#[cfg(test)]
mod tests {
    use super::super::hang::tests::{App, Body, FIELD, LIST, PROFILE, TITLE};
    use super::super::tests::drawn;
    use super::super::{Hold, Layout, Shift};
    use super::*;

    /// Rows of tiles become columns, and the other way round. Cells lie on the text in many
    /// ways.
    const SIZES: [[(i32, i32); 2]; 6] = [
        [(820, 1000), (1403, 500)],
        [(803, 500), (1403, 884)],
        [(1560, 490), (774, 992)],
        [(774, 611), (1560, 704)],
        [(1100, 1405), (1337, 431)],
        [(811, 640), (1333, 1202)],
    ];

    fn shift(old: App, new: App, [from, to]: [(i32, i32); 2]) -> Option<Shift> {
        let layout = |app: App, size| Layout::new(app.page(size));
        let there = layout(old, from).shift_to(&layout(new, to));
        let back = layout(new, to).shift_to(&layout(old, from));
        // A rounded half is the only difference.
        let by = |shift: Option<Shift>| shift.map_or(0, |shift| shift.by);
        assert!((by(there) + by(back)).abs() <= 1, "{there:?} {back:?}");
        let hold = |shift: Option<Shift>| shift.map(|shift| shift.hold);
        assert_eq!(
            hold(there),
            hold(back.map(Shift::back)),
            "{:?} {from:?} {to:?}",
            old.body
        );
        there
    }

    #[track_caller]
    fn hanging(old: App, new: App, sizes: [(i32, i32); 2]) -> (Hanging, Hanging, i32) {
        let shift = shift(old, new, sizes);
        match shift.map(|shift| (shift.hold, shift.by)) {
            Some((Hold::Bottom { old, new }, by)) => (old, new, by),
            _ => panic!("nothing hangs in {sizes:?}: {shift:?}"),
        }
    }

    /// Whether a part begins after a list of this width. The border can be on either side.
    fn is_after(cut: i32, list: i32) -> bool {
        (list - 3..=list + 24).contains(&cut)
    }

    #[test]
    fn a_chat_in_the_middle_hangs_and_moves_across() {
        for body in [Body::Chat, Body::NewChat] {
            let chat = App {
                column: 480,
                ..App::new(body)
            };
            for sizes in SIZES {
                let (old, new, by) = hanging(chat, chat, sizes);
                // Its first messages stay where they are.
                let above = match body {
                    Body::Chat => Above::Head(TITLE),
                    _ => Above::Page(FIELD.end),
                };
                assert_eq!([old.above, new.above], [above; 2], "{body:?} {sizes:?}");
                for part in [old, new] {
                    assert!(is_after(part.left, LIST), "{part:?}");
                    assert_eq!((part.right, part.bars), (0, (PROFILE, 0)), "{sizes:?}");
                }
                let start = |width: i32| {
                    let room = width - LIST - 48;
                    (room - room.min(480)) / 2
                };
                let wanted = start(sizes[1].0) - start(sizes[0].0);
                assert!((by - wanted).abs() <= 2, "{by} for {wanted} in {sizes:?}");
            }
        }
    }

    #[test]
    fn a_low_field_moves_across_in_a_window_of_any_height() {
        const OWN: u32 = 44;
        for height in 640..672 {
            let page = |width: u32| {
                let field = (width - 480) / 2..(width + 480) / 2;
                drawn((width, height), 96, |x, y| {
                    let is_field = field.contains(&x) && y + OWN >= height && y + 8 < height;
                    if is_field { 90 } else { 20 }
                })
            };
            let (old, new) = (page(800), page(1000));
            let pair = Pair {
                old: &old,
                new: &new,
                most: 300,
            };
            let cols = pair.between((0, 0), pair.widths());
            let own = (OWN as i32, OWN as i32);
            assert_eq!(pair.moves_across(&cols, own), Some(100), "{height}");
        }
    }

    #[test]
    fn a_chat_as_wide_as_its_page_only_hangs() {
        let chat = App::new(Body::Chat);
        let rooms = App { panel: 240, ..chat };
        for sizes in SIZES {
            for (app, panel) in [(chat, 0), (rooms, 240)] {
                let (old, new, by) = hanging(app, app, sizes);
                assert_eq!(by, 0, "{sizes:?}");
                for part in [old, new] {
                    assert_eq!(part.above, Above::Head(TITLE), "{sizes:?}");
                    assert!(is_after(part.left, LIST), "{part:?}");
                    assert!(panel == 0 || is_after(part.right, panel), "{part:?}");
                    assert_eq!(part.bars, (PROFILE, 0), "{sizes:?}");
                }
            }
        }
    }

    #[test]
    fn a_small_window_can_have_no_room_for_a_list() {
        let chat = App::new(Body::Chat);
        let rooms = App { panel: 240, ..chat };
        for [small, large] in [SIZES[0], SIZES[1]] {
            let (old, new, _) = hanging(chat, rooms, [small, large]);
            assert_eq!(old.right, 0);
            assert!(is_after(new.right, 240), "{new:?}");
            assert_eq!([old.bars, new.bars], [(PROFILE, 0); 2]);
        }
    }

    #[test]
    fn a_terminal_hangs_below_an_editor_of_any_width() {
        let editor = App::new(Body::Editor);
        for sizes in SIZES {
            let (old, new, by) = hanging(editor, editor, sizes);
            assert_eq!(by, 0, "{sizes:?}");
            for part in [old, new] {
                assert_eq!(part.above, Above::Page(200), "{sizes:?}");
                assert!(is_after(part.left, LIST), "{part:?}");
            }
        }
    }

    #[test]
    fn a_bar_at_the_lower_edge_is_as_wide_as_the_window() {
        let player = App::new(Body::Player);
        for sizes in SIZES {
            let shift = shift(player, player, sizes).expect("the same page");
            assert_eq!(shift.hold.bar(), Some(72), "{sizes:?} {shift:?}");
        }
    }

    #[test]
    fn a_page_that_begins_at_the_top_stays_there_at_any_width() {
        for (body, column) in [(Body::Article, 0), (Body::Article, 480), (Body::Table, 0)] {
            let app = App {
                column,
                ..App::new(body)
            };
            for sizes in SIZES {
                let Some(shift) = shift(app, app, sizes) else {
                    continue;
                };
                // Only the profile below the list hangs.
                assert!(shift.hold != Hold::Middle, "{body:?} {sizes:?} {shift:?}");
                let hangs = matches!(shift.hold, Hold::Bottom { .. });
                let aside = if hangs || shift.by != 0 { PROFILE } else { 0 };
                assert_eq!(shift.aside, aside, "{body:?} {sizes:?} {shift:?}");
            }
        }
    }
}

//! Finds how far the content of a page moves between two sizes of its window.
//!
//! A picture of the next layout is often known when a resize begins. Comparing it with the
//! current one is better than any rule: some pages stay on the left, many move by half of
//! what the window grows, and others by any other amount, because they have side bars or a
//! table of contents. Both pictures can then move along the same way, so that they show the
//! same text at the same place while one replaces the other.

use super::hang::SCROLL_COLS;
use super::middle::BOTTOM_LOGICAL_PX;
use super::{Above, Cell, Hanging, Hangs, Layout, Middle, PARTS, PageMap, STRUCTURE};
use std::ops::{Range, RangeInclusive};

const CELL: i32 = PARTS as i32;
/// Two places are the same if they differ by this many parts of a cell at most, because the
/// samples of the shader do not fall on the same pixels.
const NEAR: i32 = 2;
/// Less than this is no movement.
const LEAST: i32 = 3;
/// Rows with something in both pictures.
const FEW: usize = 6;
/// The share of what they show that has to agree.
const ENOUGH: f32 = 0.6;
/// Something this wide reaches from one edge to the other, and tells nothing.
const WIDE: f32 = 0.85;
/// A scroll bar at the right edge.
const SCROLL_BAR: i32 = 22;

/// How the content of a page moves while its window gets another size.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Shift {
    /// What does not move that way. A side bar can be in only one of both pictures.
    pub old: Still,
    pub new: Still,
    /// Physical pixels to the right.
    pub by: i32,
    /// Where it is from top to bottom.
    pub hold: Hold,
    /// The height of a bar below content that moves, or 0. It stays at the lower edge.
    pub bar: i32,
    /// The same for what is below a list on the left. If content hangs at the lower edge, this
    /// is all of it, and the rest of the page stays where it is.
    pub aside: i32,
    /// How much of the content agrees, in percent.
    pub share: u32,
    /// Both pictures say on their own that it is in the middle.
    pub is_rule: bool,
}

/// What content keeps its distance from when the window gets higher or lower.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Hold {
    /// The upper edge.
    Top,
    /// Both edges alike.
    Middle,
    /// The lower edge. This part of the page does in both pictures, and the rest stays.
    Bottom { old: Hanging, new: Hanging },
}

impl Hold {
    /// Something that hangs at the same place in both pictures.
    fn bottom(part: Hanging) -> Self {
        Self::Bottom {
            old: part,
            new: part,
        }
    }

    /// The height of what hangs if it is just a bar as wide as the window.
    pub(in crate::render::compositor) fn bar(&self) -> Option<i32> {
        match self {
            Self::Bottom { old, new } => old.bar().filter(|_| new.bar().is_some()),
            Self::Top | Self::Middle => None,
        }
    }
}

/// The parts of a page that stay at an edge, in cells.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct Still {
    pub side: u32,
    pub top: u32,
    pub bottom: u32,
}

impl Shift {
    /// The same way from the second picture to the first.
    pub fn back(self) -> Self {
        Self {
            old: self.new,
            new: self.old,
            by: -self.by,
            hold: match self.hold {
                Hold::Bottom { old, new } => Hold::Bottom { old: new, new: old },
                hold => hold,
            },
            ..self
        }
    }

    fn moves(&self) -> bool {
        self.by != 0 || self.hold != Hold::Top
    }

    /// Content that only hangs.
    fn hanging(hold: Hold) -> Self {
        Self {
            old: Still::default(),
            new: Still::default(),
            by: 0,
            hold,
            bar: 0,
            aside: 0,
            share: 100,
            is_rule: false,
        }
    }
}

impl Layout {
    /// How the content of this page moves to its place in `next`, which shows the same page
    /// in a window of another size. `None` if they have too little in common.
    pub(in crate::render::compositor) fn shift_to(&self, next: &Self) -> Option<Shift> {
        if self.page.grid.cols != next.page.grid.cols {
            return self.shift_across(next);
        }
        let part = self.hanging(next);
        let aside = part.and_then(|part| part.aside(self.page.size().0));
        let aside = aside.unwrap_or(0);
        let hangs = part.map(|part| Shift {
            aside,
            ..Shift::hanging(Hold::bottom(part))
        });
        let bar = part.map_or(Some(0), |part| part.bar());
        let bar = bar.or((aside > 0).then_some(0));
        let Some(bar) = bar else {
            return hangs;
        };
        let shift = self.moves_to(next);
        // Above a bar there can be something in the middle, which moves as well. So can what
        // is next to a list.
        let moving = shift.filter(Shift::moves);
        let moving = moving.map(|shift| Shift {
            bar,
            aside,
            ..shift
        });
        moving.or(hangs).or(shift)
    }

    /// The same in a window of another width. Its content can hang and move across.
    fn shift_across(&self, next: &Self) -> Option<Shift> {
        let shift = self.moves_to(next);
        let Some(found) = self.page.hanging_across(&next.page) else {
            return shift;
        };
        // What hangs shows other rows at the same distance from the upper edge.
        let by = match shift.filter(|_| found.stays && !found.is_wide) {
            Some(shift) => shift.by,
            None => found.by,
        };
        let part = Hold::Bottom {
            old: found.old,
            new: found.new,
        };
        let moving = shift.filter(Shift::moves);
        if let Some(aside) = found.aside {
            return Some(Shift {
                aside,
                ..moving.unwrap_or(Shift::hanging(part))
            });
        }
        if let Some(shift) = moving {
            if let Some(bar) = part.bar().filter(|_| found.is_wide) {
                return Some(Shift { bar, ..shift });
            }
            // Only one thing can move in its own way.
            if shift.hold == Hold::Middle {
                return Some(shift);
            }
        }
        // The messages of a chat hang above its field.
        let all = |part: Hanging| Hanging {
            above: Above::Head(found.head),
            ..part
        };
        let hold = match found.stays || found.is_wide {
            true => part,
            false => Hold::Bottom {
                old: all(found.old),
                new: all(found.new),
            },
        };
        Some(Shift {
            by,
            ..Shift::hanging(hold)
        })
    }

    /// How the content moves if nothing hangs at the lower edge.
    fn moves_to(&self, next: &Self) -> Option<Shift> {
        let both = self.middle.zip(next.middle);
        let half = |(old, new): (Middle, Middle)| self.half(next, old, new);
        // A cover can get larger, and then its edges do not show how it moves.
        let covers = both.filter(|(old, new)| old.by_row && new.by_row);
        if let Some(shift) = covers.and_then(half) {
            return Some(shift);
        }
        let seen = self.page.shift_to(&next.page);
        // Half of a few pixels is too little to see.
        let wider = next.page.size().0 - self.page.size().0;
        let is_tiny = wider.abs() * CELL < 2 * (LEAST + 1) * self.page.cell_px();
        seen.filter(|shift| shift.by != 0 || !is_tiny)
            .or_else(|| both.and_then(half))
            .or(seen)
            .or_else(|| self.likely_half(next))
    }

    /// The same if only one picture proves that every row is in the middle. In a low window a
    /// cover and the title below it can be all that is there.
    fn likely_half(&self, next: &Self) -> Option<Shift> {
        let proven = |layout: &Self| layout.middle.filter(|middle| middle.by_row);
        let (old, new) = match (proven(self), proven(next)) {
            (Some(old), None) => (old, next.page.likely_middle()?),
            (None, Some(new)) => (self.page.likely_middle()?, new),
            _ => return None,
        };
        self.half(next, old, new)
    }

    /// What hangs at the lower edge in both pictures. The lower one has less to compare.
    fn hanging(&self, next: &Self) -> Option<Hanging> {
        let (a, b) = (&self.page, &next.page);
        if a.size.1 < b.size.1 {
            a.hanging(b)
        } else {
            b.hanging(a)
        }
    }

    /// Whether `part` of an earlier picture of this size hangs like that in this one, too.
    pub(in crate::render::compositor) fn hangs_like(&self, old: &Self, part: &Hanging) -> bool {
        self.page.hangs_like(&old.page, part)
    }

    /// Whether the lower end of `part` is the same as in an earlier picture of this size.
    pub(in crate::render::compositor) fn ends_like(&self, old: &Self, part: &Hanging) -> bool {
        self.page.ends_like(&old.page, part)
    }

    fn half(&self, next: &Self, old: Middle, new: Middle) -> Option<Shift> {
        let cell = self.page.grid.cell as i32;
        let across = old.slack.0.is_some() && new.slack.0.is_some();
        if !across
            || old.left.abs_diff(new.left) > 2 * cell as u32
            || self.page.dpi != next.page.dpi
        {
            return None;
        }
        let bottom = |middle: Middle| (middle.bottom / cell) as u32;
        let has_bar = self
            .page
            .ends_like_bar(&next.page, bottom(old).max(bottom(new)));
        let still = |middle: Middle| Still {
            side: (middle.left / cell) as u32,
            top: (middle.top / cell) as u32,
            bottom: if has_bar { bottom(middle) } else { 0 },
        };
        let (old_still, new_still) = (still(old), still(new));
        // A small window can have no room above its content.
        let is_middle = old.slack.1.is_some()
            || new.slack.1.is_some()
            || (self.page).sinks_by_half(&next.page, old_still, new_still);
        Some(Shift {
            old: old_still,
            new: new_still,
            by: (next.page.size().0 - self.page.size().0).div_euclid(2),
            hold: if is_middle { Hold::Middle } else { Hold::Top },
            bar: 0,
            aside: 0,
            share: 100,
            is_rule: true,
        })
    }

    /// Where this page, the first one of both, has to be cut to move like that.
    pub(in crate::render::compositor) fn parts(&self, shift: &Shift) -> Middle {
        let bar = shift.hold.bar();
        let parts = match (shift.hold, self.middle) {
            (Hold::Bottom { old: part, .. }, _) if shift.aside > 0 => Middle {
                left: self.page.size().0 - part.right,
                top: 0,
                bottom: 0,
                slack: (None, None),
                title: None,
                by_row: false,
                hangs: None,
            },
            (Hold::Bottom { old: part, .. }, _) => Middle {
                left: part.left,
                top: match bar {
                    Some(_) => 0,
                    None => part.top(self.page.size().1),
                },
                bottom: bar.unwrap_or(0),
                slack: (None, None),
                title: None,
                by_row: false,
                hangs: Some(Hangs {
                    right: part.right,
                    bars: part.bars,
                    over: matches!(part.above, Above::Page(_)),
                }),
            },
            (_, Some(middle)) if shift.is_rule => {
                // One picture alone may not show it.
                let half = self.page.size().1 / 2;
                let down = (shift.hold == Hold::Middle).then_some(half);
                Middle {
                    slack: (middle.slack.0, middle.slack.1.or(down)),
                    bottom: match shift.old.bottom {
                        0 => 0,
                        _ => middle.bottom,
                    },
                    ..middle
                }
            }
            _ => self.page.parts(shift, shift.old),
        };
        let below_list = Hangs {
            right: 0,
            bars: (shift.aside, 0),
            over: false,
        };
        Middle {
            bottom: match shift.bar {
                0 => parts.bottom,
                bar => bar,
            },
            hangs: match shift.aside {
                0 => parts.hangs,
                _ => Some(below_list).filter(|_| parts.left > 0),
            },
            ..parts
        }
    }
}

/// Something in a row with empty space before and behind it, like a line of text.
#[derive(Copy, Clone)]
struct Run {
    /// Where it starts and ends, in parts of a cell.
    at: i32,
    end: i32,
    /// How many cells it covers.
    len: i32,
}

/// The same row in both pictures.
struct Row<'a> {
    y: usize,
    old: &'a [Run],
    new: &'a [Run],
}

/// How much of a row has moved by some distance, less what has stayed, and how much there is.
fn moved(row: &Row, by: i32, from: i32) -> (i32, i32) {
    let runs = row.old.iter().filter(|run| run.at >= from);
    runs.fold((0, 0), |(moved, all), run| {
        let len = matching(row.new, run, by)
            .or_else(|| Some(-matching(row.new, run, 0)?))
            .unwrap_or(0);
        (moved + len, all + run.len)
    })
}

/// The cells that a run has in common with the one at its new place.
fn matching(new: &[Run], run: &Run, by: i32) -> Option<i32> {
    let there = new.iter().find(|to| (to.at - run.at - by).abs() <= NEAR)?;
    // Text can wrap elsewhere, but its lines do not get much shorter.
    Some(run.len.min(there.len * 3))
}

impl PageMap {
    fn runs(&self) -> Vec<Vec<Run>> {
        let end = (self.size.0 * PARTS / self.grid.cell) as i32;
        let last = ((end - SCROLL_BAR) / CELL).clamp(0, self.grid.cols as i32) as u32;
        let row = |y: u32| {
            let mut runs: Vec<Run> = Vec::new();
            // Where the last thing has ended.
            let mut until = i32::MIN;
            for x in 0..last {
                let cell = self.at(x, y);
                let Some(first) = cell.first_part() else {
                    continue;
                };
                let left = (x * PARTS) as i32;
                let at = left + first as i32;
                if at.saturating_sub(until) >= CELL {
                    runs.push(Run {
                        at,
                        end: at,
                        len: 1,
                    });
                }
                // If it is like the next cell, only its color begins here.
                until = cell.last_part().map_or(left, |part| left + part as i32 + 1);
                if let Some(run) = runs.last_mut() {
                    run.end = run.end.max(until);
                    run.len = run.len.max((until - run.at + CELL - 1) / CELL);
                }
            }
            runs.retain(|run| ((run.len * CELL) as f32) < end as f32 * WIDE);
            runs
        };
        (0..self.grid.rows).map(row).collect()
    }

    fn shift_to(&self, next: &Self) -> Option<Shift> {
        if self.grid.cell != next.grid.cell || self.dpi != next.dpi {
            return None;
        }
        let (old, new) = (self.runs(), next.runs());
        let grown = |a: u32, b: u32| b as i32 - a as i32;
        let wider = grown(self.size.0, next.size.0) * CELL / self.grid.cell as i32;
        let higher = grown(self.size.1, next.size.1) / self.grid.cell as i32;
        let caption = self.caption_rows() as usize;
        let mut downs = vec![0];
        // Something in the middle leaves the rest of a higher window empty.
        let is_around = |rows: &[Vec<Run>]| {
            let half = higher.unsigned_abs() as usize / 2;
            let page = rows.get(caption + 1..rows.len() - 1).unwrap_or_default();
            let ends = page.iter().take(half).chain(page.iter().rev().take(half));
            ends.filter(|row| row.is_empty()).count() * 3 >= half * 4
        };
        if higher.abs() >= 2 && is_around(if higher > 0 { &new } else { &old }) {
            downs.extend([higher / 2, higher / 2 + higher.signum()]);
        }
        let mut best: Option<(Shift, i32)> = None;
        for down in downs {
            let rows: Vec<Row> = (caption..old.len())
                .filter_map(|y| {
                    let to = usize::try_from(y as i32 + down).ok()?;
                    let (old, new) = (&old[y][..], &new.get(to)?[..]);
                    let both = to >= caption && !old.is_empty() && !new.is_empty();
                    both.then_some(Row { y, old, new })
                })
                .collect();
            for by in most_common_shift(&rows, wider).into_iter().chain([0]) {
                if let Some(found) = self.judge(next, &rows, by, wider, (higher, down != 0))
                    // The rows can stay in place just as well.
                    && best.is_none_or(|b| found.1 * 10 > b.1 * 11)
                {
                    best = Some(found);
                }
            }
        }
        best.map(|b| b.0)
    }

    /// Whether the page moves by `by`, except for a side bar and some rows at the top and at
    /// the bottom. Also gives how much of it does.
    fn judge(
        &self,
        next: &Self,
        rows: &[Row],
        by: i32,
        wider: i32,
        (higher, down): (i32, bool),
    ) -> Option<(Shift, i32)> {
        let side = if by == 0 { 0 } else { self.side_of(rows, by) };
        let from = side as i32 * CELL;
        let verdicts: Vec<(usize, i32, i32)> = rows
            .iter()
            .map(|row| {
                let (moved, all) = moved(row, by, from);
                (row.y, moved, all)
            })
            .filter(|v| v.2 > 0)
            .collect();
        // Leave out as few rows as possible that do something else.
        let score = |part: Range<usize>| -> i32 {
            let part = verdicts[part].iter();
            part.map(|v| if v.1 * 2 >= v.2 { 1 } else { -1 }).sum()
        };
        let rows_until = |y: u32| verdicts.partition_point(|v| v.0 < y as usize);
        let top = (0..=rows_until(self.grid.rows / 3)).min_by_key(|&at| (score(0..at), at))?;
        let all = verdicts.len();
        // What is left out there rides on the bottom edge. A bar does, but not text.
        let most_bottom = match higher {
            0 => self.grid.rows / 4,
            _ => self.rows_of(BOTTOM_LOGICAL_PX).min(self.grid.rows / 4),
        };
        let least = rows_until(self.grid.rows - most_bottom).max(top);
        let end = (least..=all)
            .rev()
            .min_by_key(|&at| (score(at..all), all - at))?;
        let used = &verdicts[top..end];
        let sum = |of: fn(&(usize, i32, i32)) -> i32| used.iter().map(of).sum::<i32>();
        let (moved, all_cells) = (sum(|v| v.1), sum(|v| v.2));
        let share = moved as f32 / all_cells.max(1) as f32;
        if used.len() < FEW || share < ENOUGH {
            return None;
        }
        let half = by != 0 && (2 * by - wider).abs() <= 2 * NEAR + 1;
        let px = |parts: i32| parts * self.grid.cell as i32 / CELL;
        let left_out = verdicts.get(end).map(|v| self.grid.rows - v.0 as u32);
        let bar = left_out.filter(|&rows| self.ends_like_bar(next, rows));
        let still = |side| Still {
            side,
            top: match top {
                0 => self.caption_rows(),
                _ => top_rows(&verdicts, top),
            },
            bottom: bar.unwrap_or(0),
        };
        let (old, new) = if by == 0 {
            (0, 0)
        } else {
            let (old, new) = sides(rows, by, side);
            let rows = top_rows(&verdicts, top)..used.last()?.0 as u32 + 1;
            (self.clear_side(old, &rows)?, next.clear_side(new, &rows)?)
        };
        let shift = Shift {
            old: still(old),
            new: still(new),
            by: if half {
                px(wider).div_euclid(2)
            } else {
                px(by)
            },
            hold: if down { Hold::Middle } else { Hold::Top },
            bar: 0,
            aside: 0,
            share: (share * 100.0) as u32,
            is_rule: false,
        };
        Some((shift, moved))
    }

    /// Whether the last rows of both pictures can be the same bar. If only one of them shows
    /// something there, that is the end of its content, like a line below a cover.
    fn ends_like_bar(&self, next: &Self, rows: u32) -> bool {
        let shows = |page: &Self| {
            let (cols, all) = (page.grid.cols as usize, page.grid.rows as usize);
            let low = page.low()?;
            // The first and the last cells hold the border of the window, and a scroll bar.
            let inner = 1..cols.saturating_sub(SCROLL_COLS + 1).max(1);
            let mut last = (all.saturating_sub(rows as usize)..all)
                .flat_map(|y| &low[y * cols..][inner.clone()]);
            Some(last.any(|cell| cell.contrast() >= STRUCTURE))
        };
        shows(self) == shows(next)
    }

    /// Whether the content starts lower or higher by half of what `next` has more or less in
    /// height. In a single picture, a hint or a bar below it can hide that it is in the middle.
    fn sinks_by_half(&self, next: &Self, old: Still, new: Still) -> bool {
        let first = |page: &Self, still: Still| {
            let area = page.area(still.side);
            let end = page.grid.rows - still.bottom.min(page.grid.rows);
            let first = (still.top..end).find(|&y| area.spans[y as usize].is_some())?;
            // In a low window it can begin in the title bar.
            let above = page.first_row_in_title(&area, first);
            Some(above.filter(|_| first == still.top).unwrap_or(first))
        };
        let (Some(from), Some(to)) = (first(self, old), first(next, new)) else {
            return false;
        };
        let cell = self.grid.cell as i32;
        let half = (next.size.1 as i32 - self.size.1 as i32) / 2;
        // Each of them can start anywhere in its row.
        let sinks = (to as i32 - from as i32) * cell;
        half.abs() >= 2 * cell && (sinks - half).abs() <= cell
    }

    fn parts(&self, shift: &Shift, still: Still) -> Middle {
        let area = self.area(still.side);
        let bottom = still.bottom.min(self.grid.rows / 4);
        let top = still.top.min(self.grid.rows / 3);
        let across = (shift.by != 0).then(|| self.room(&area, top..self.grid.rows - bottom));
        let down = (shift.hold == Hold::Middle).then_some(self.size.1 as i32 / 2);
        self.around(&area, top, bottom, (across, down))
    }

    /// The first column between what stays and what moves where the page can be cut.
    fn clear_side(&self, mut sides: RangeInclusive<u32>, rows: &Range<u32>) -> Option<u32> {
        sides.find(|&side| self.is_clear(side, rows))
    }

    /// Whether the page is empty where it has to be cut, next to what stays. Otherwise the
    /// cut would go through a picture.
    fn is_clear(&self, side: u32, rows: &Range<u32>) -> bool {
        let x = side + 1;
        if side == 0 || x >= self.grid.cols {
            return true;
        }
        let rows = rows.start..rows.end.min(self.grid.rows);
        let crossed = rows.clone().filter(|&y| {
            let (left, right) = (self.at(x - 1, y), self.at(x, y));
            let before = left.last_part().map_or(PARTS, |part| PARTS - 1 - part);
            before + right.first_part().unwrap_or(PARTS) < PARTS / 2
        });
        // Every picture has another color than the space around it.
        let is_flat = |cell: &Cell| cell.contrast() <= super::STEP;
        let flat = |y: u32| [self.at(x, y), self.at(x - 1, y)].into_iter().find(is_flat);
        let colors: Vec<u8> = rows.clone().filter_map(flat).map(Cell::mean).collect();
        let changes = colors
            .windows(2)
            .filter(|c| c[0].abs_diff(c[1]) > super::STEP);
        crossed.count() * 10 <= rows.len() && changes.count() <= 2
    }

    /// The first column of what moves by `by`, while others before it stay.
    fn side_of(&self, rows: &[Row], by: i32) -> u32 {
        // Positive where something moves, and negative where it stays.
        let mut columns = vec![0; self.grid.cols as usize];
        for row in rows {
            for run in row.old {
                let moves = matching(row.new, run, by).unwrap_or(0);
                let stays = matching(row.new, run, 0).unwrap_or(0);
                columns[(run.at / CELL) as usize] += moves - stays;
            }
        }
        let (mut stays, mut best) = (0, (0, 0));
        for (x, column) in columns.iter().enumerate() {
            stays -= column;
            if stays > best.0 {
                best = (stays, x + 1);
            }
        }
        if best.1 == 0 {
            return 0;
        }
        best.1 as u32
    }
}

/// The first row below those that are left out at the top.
fn top_rows(verdicts: &[(usize, i32, i32)], top: usize) -> u32 {
    match top {
        0 => verdicts.first().map_or(0, |first| first.0 as u32),
        _ => verdicts[top - 1].0 as u32 + 1,
    }
}

/// From where what stays on the left ends to where what moves by `by` begins, in both
/// pictures.
fn sides(rows: &[Row], by: i32, from: u32) -> (RangeInclusive<u32>, RangeInclusive<u32>) {
    let from = from as i32 * CELL;
    let moving = |run: &&Run, row: &Row| matching(row.new, run, by).is_some_and(|len| len > 1);
    let starts = rows.iter().filter_map(|row| {
        let mut runs = row.old.iter().filter(|run| run.at >= from);
        runs.find(|run| moving(run, row)).map(|run| run.at)
    });
    // Some rows can begin with something else that happens to fit.
    let mut starts: Vec<i32> = starts.collect();
    starts.sort_unstable();
    let Some(&start) = starts.get(starts.len() / 10) else {
        return (0..=0, 0..=0);
    };
    let side = |ends: Vec<i32>, start: i32| {
        let mut ends = ends;
        ends.sort_unstable();
        if ends.len() < 3 {
            return 0..=0;
        }
        let end = ends[(ends.len() * 9 / 10).min(ends.len() - 1)];
        let last = (start / CELL - 1).max(0) as u32;
        // What ends with a cell leaves the next one free.
        (((end - 1) / CELL).max(0) as u32).min(last)..=last
    };
    let ends = |start: i32, by: i32, is_new: bool| -> Vec<i32> {
        let before = |row: &Row| -> Vec<i32> {
            let (runs, others) = if is_new {
                (row.new, row.old)
            } else {
                (row.old, row.new)
            };
            let still = runs
                .iter()
                .filter(|run| run.at < start - CELL && matching(others, run, by).is_none());
            still.map(|run| run.end).collect()
        };
        rows.iter().flat_map(before).collect()
    };
    (
        side(ends(start, by, false), start),
        side(ends(start + by, -by, true), start + by),
    )
}

/// The distance by which most of the content has moved, if it did.
fn most_common_shift(rows: &[Row], wider: i32) -> Option<i32> {
    let (low, high) = (wider.min(0) - NEAR, wider.max(0) + NEAR);
    let mut votes = vec![0i32; (high - low + 1) as usize];
    for row in rows {
        for from in row.old {
            for to in row.new {
                let exact = to.at - from.at;
                for by in exact - NEAR..=exact + NEAR {
                    if (low..=high).contains(&by) {
                        let weight = NEAR + 1 - (by - exact).abs();
                        votes[(by - low) as usize] += weight * from.len.min(to.len);
                    }
                }
            }
        }
    }
    (low..=high)
        .filter(|by| by.abs() > LEAST)
        .max_by_key(|&by| (votes[(by - low) as usize], -(2 * by - wider).abs()))
        .filter(|&by| votes[(by - low) as usize] > 0)
}

#[cfg(test)]
mod tests {
    use super::super::tests::drawn;
    use super::{Hold, Layout, PageMap, Still};
    use crate::render::compositor::window_node::fitted::border_px;

    const DPI: u32 = 144;

    /// Boxes and lines of text, in logical pixels. A line has its text at both ends, so that
    /// it can wrap elsewhere.
    struct Look {
        size: (i32, i32),
        boxes: Vec<(i32, i32, i32, i32, u8)>,
        text: Vec<(i32, i32, i32)>,
    }

    impl Look {
        fn new(size: (i32, i32)) -> Self {
            let end = size.0;
            Self {
                size,
                boxes: Vec::new(),
                text: vec![
                    (14, 90, 12),
                    (end - 90, end - 80, 12),
                    (end - 24, end - 14, 12),
                ],
            }
        }

        fn rect(mut self, x: i32, y: i32, w: i32, h: i32, luma: u8) -> Self {
            self.boxes.push((x, y, w, h, luma));
            self
        }

        /// Lines of text that begin at `x`, with ends that depend on the width.
        fn text(mut self, x: i32, width: i32, rows: std::ops::Range<i32>) -> Self {
            for (i, y) in rows.step_by(25).enumerate() {
                let short = (i as i32 * 37 + width) % (width / 3).max(1);
                self.text.push((x, x + width - short, y));
            }
            self
        }

        fn page(&self) -> PageMap {
            let scale = DPI as f32 / 96.0;
            let px = |logical: i32| (logical as f32 * scale) as u32;
            let (size, border) = ((px(self.size.0), px(self.size.1)), border_px(DPI) as u32);
            drawn(size, DPI, |x, y| {
                if x.min(y) < border || (size.0 - x).min(size.1 - y) <= border {
                    return 70;
                }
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
                self.boxes.iter().rfind(inside).map_or(20, |b| b.4)
            })
        }
    }

    /// The columns that stay in both pictures, and how far the rest moves, in logical pixels.
    fn moves(look: impl Fn(i32) -> Look, from: i32, to: i32) -> Option<(i32, i32, i32)> {
        let shift = look(from).page().shift_to(&look(to).page())?;
        let side = |still: Still| still.side as i32 * 16;
        Some((side(shift.old), side(shift.new), shift.by * 96 / DPI as i32))
    }

    #[track_caller]
    fn near(found: Option<(i32, i32, i32)>, side: std::ops::Range<i32>, by: i32) {
        let (old, new, moved) = found.expect("the same page");
        assert!((moved - by).abs() <= 1, "moves by {moved}, not {by}");
        assert!(
            side.contains(&old) && side.contains(&new),
            "{old} and {new} px stay"
        );
    }

    #[test]
    fn an_article_in_the_middle_moves_by_half() {
        let look = |w| Look::new((w, 900)).text((w - 640) / 2, 640, 60..880);
        near(moves(look, 900, 1400), 0..1, 250);
        near(moves(look, 1400, 900), 0..1, -250);
        near(moves(look, 1401, 1034), 0..1, -183);
    }

    /// The samples cannot tell half of a few pixels from nothing.
    #[test]
    fn only_a_page_in_the_middle_moves_by_a_few_pixels() {
        let article = |w| Look::new((w, 900)).text((w - 640) / 2, 640, 60..880);
        let wrapped = |w| Look::new((w, 900)).text(24, w - 60, 60..880);
        let by = |old: Look, new: Look| {
            let (old, new) = (Layout::new(old.page()), Layout::new(new.page()));
            old.shift_to(&new).expect("the same page").by
        };
        assert_eq!(by(wrapped(1200), wrapped(1206)), 0);
        assert_eq!(by(article(1200), article(1206)), 4);
        assert_eq!(by(article(1206), article(1200)), -5);
    }

    #[test]
    fn a_page_that_wraps_at_its_edge_stays() {
        let look = |w| Look::new((w, 900)).text(24, w - 60, 60..880);
        near(moves(look, 700, 1300), 0..1, 0);
        // An editor with a list of files. Short lines of code look the same.
        let editor = |w| {
            let look = Look::new((w, 900)).rect(0, 38, 230, 862, 30);
            look.text(16, 140, 60..500).text(270, 380, 60..880)
        };
        near(moves(editor, 1400, 800), 0..1, 0);
    }

    #[test]
    fn a_chat_moves_in_the_rest_of_its_window() {
        let chat = |w: i32| {
            let look = Look::new((w, 900)).rect(0, 0, 260, 900, 30);
            let look = look.text(20, 180, 60..700);
            look.text(260 + (w - 260 - 620) / 2, 620, 60..840)
        };
        near(moves(chat, 1000, 1500), 224..320, 250);
        near(moves(chat, 1500, 1000), 224..320, -250);
    }

    /// Some pages have a list on the left that moves by another amount than the text, or
    /// one on the right that takes a share of the room.
    #[test]
    fn a_page_can_move_by_any_amount() {
        let docs = |w: i32| {
            let list = Look::new((w, 900)).text(20, 180, 60..800);
            let left = 240 + (w - 1000) * 3 / 10;
            list.text(left, 560, 60..880).text(w - 170, 120, 60..300)
        };
        near(moves(docs, 1000, 1500), 190..260, 150);
        near(moves(docs, 1500, 1000), 170..260, -150);
    }

    #[test]
    fn a_player_moves_down_as_well() {
        let player = |(w, h): (i32, i32)| {
            let (left, top) = ((w - 320) / 2, (h - 440) / 2 + 20);
            Look::new((w, h)).rect(left, top, 320, 320, 150).text(
                left + 60,
                200,
                top + 340..top + 440,
            )
        };
        let shift = |a, b| player(a).page().shift_to(&player(b).page()).unwrap();
        let both = shift((900, 1000), (700, 600));
        assert!(
            both.hold == Hold::Middle && (both.by + 150).abs() <= 1,
            "{both:?}"
        );
        let lower = shift((900, 1000), (900, 600));
        assert!(lower.hold == Hold::Middle && lower.by == 0, "{lower:?}");
        let wider = shift((900, 600), (1200, 600));
        assert!(
            wider.hold == Hold::Top && (wider.by - 225).abs() <= 1,
            "{wider:?}"
        );
    }

    /// The bars of its sound are below it if there is room, so there is less space than above.
    #[test]
    fn a_cover_with_something_below_it_moves_by_half() {
        let player = |(w, h): (i32, i32)| {
            let (left, top) = ((w - 116) / 2, 38 + (h - 38 - 180) / 2);
            let look = Look::new((w, h)).rect(left, top, 116, 116, 150);
            let look = look.text(w / 2 - 60, 120, top + 130..top + 131).text(
                w / 2 - 50,
                100,
                top + 156..top + 157,
            );
            match h > 330 {
                true => look.rect(w / 2 - 95, top + 198, 190, 40, 110),
                false => look,
            }
        };
        let layout = |size| Layout::new(player(size).page());
        for (from, to) in [
            ((400, 484), (806, 239)),
            ((806, 239), (400, 484)),
            ((400, 484), (400, 900)),
        ] {
            let (now, next) = (layout(from), layout(to));
            let shift = now.shift_to(&next).expect("the same page");
            let across = (to.0 - from.0) * DPI as i32 / 192;
            assert_eq!(shift.hold, Hold::Middle, "{from:?} {to:?}");
            assert!((shift.by - across).abs() <= 1, "{from:?} {shift:?}");
            // It would do the same in a window of any other height.
            assert!(now.parts(&shift).slack.1.is_some());
        }
        // The last line of a low window is no bar at its lower edge.
        let low = |w: i32| layout((w, 239));
        for (from, to) in [(400, 400), (400, 806), (806, 400)] {
            let high = layout((to, 484));
            let shift = low(from).shift_to(&high).expect("the same page");
            let parts = (low(from).parts(&shift), high.parts(&shift.back()));
            assert_eq!((parts.0.bottom, parts.1.bottom), (0, 0), "{from} {to}");
        }
        // A list of songs starts at the same place at any height.
        let list = |h: i32| {
            let look = Look::new((900, h)).rect(392, 60, 116, 116, 150);
            Layout::new(look.text(300, 300, 200..h - 40).page())
        };
        let shift = list(500).shift_to(&list(900)).expect("the same page");
        assert_eq!(shift.hold, Hold::Top, "{shift:?}");
    }

    /// The border of a window is always at the lower edge, and some apps have a bar there.
    #[test]
    fn a_cover_above_a_bar_moves_by_half() {
        let player = |(w, h): (i32, i32), bar: i32| {
            let (left, top) = ((w - 320) / 2, (h - bar - 440) / 2 + 20);
            let look = Look::new((w, h)).rect(left, top, 320, 320, 150);
            let look = look.text(left + 60, 200, top + 340..top + 440);
            let line = h - bar + 26..h - bar + 27;
            match bar {
                0 => look,
                _ => look
                    .rect(0, h - bar, w, bar, 50)
                    .text(20, 200, line.clone())
                    .text(w - 160, 120, line),
            }
        };
        for bar in [0, 72] {
            let layout = |h| Layout::new(player((900, h), bar).page());
            for (from, to) in [(700, 1000), (1000, 700), (611, 733)] {
                let (now, next) = (layout(from), layout(to));
                let shift = now.shift_to(&next).expect("the same page");
                assert_eq!((shift.by, shift.hold), (0, Hold::Middle), "{bar} {from}");
                let bottom = now.parts(&shift).bottom * 96 / DPI as i32;
                assert!(bottom.abs_diff(bar) <= 1, "{bottom} for {bar} from {from}");
            }
        }
    }

    /// A small window has no room for it. The text next to it is one piece either way.
    #[test]
    fn a_side_bar_can_be_in_only_one_of_them() {
        let editor = |w: i32| {
            let look = Look::new((w, 900));
            if w < 900 {
                return look.text(24, 420, 60..880);
            }
            let look = look.rect(0, 38, 230, 862, 40).text(16, 140, 60..500);
            look.text(254, 420, 60..880)
        };
        let (old, new, by) = moves(editor, 1400, 700).expect("the same page");
        assert!((by + 230).abs() <= 1 && new == 0, "{old} {new} {by}");
        assert!((224..256).contains(&old), "{old}");
        let (old, new, by) = moves(editor, 700, 1400).expect("the same page");
        assert!((by - 230).abs() <= 1 && old == 0, "{old} {new} {by}");
        assert!((224..256).contains(&new), "{new}");
    }

    /// The numbers of the lines begin in the next cell after the list, and its selected file
    /// is marked up to its edge.
    #[test]
    fn line_numbers_right_after_a_list_leave_room_for_a_cut() {
        let editor = |w: i32| {
            let mut look = Look::new((w, 560));
            let side = if w < 640 { 0 } else { 196 };
            if side > 0 {
                look = look.rect(0, 38, side, 522, 14).rect(0, 100, side, 26, 40);
                look = look.text(16, 120, 70..300);
            }
            for line in 0..20 {
                let (y, digits) = (70 + line * 24, if line < 9 { 1 } else { 2 });
                look.text.push((side + 34 - digits * 8, side + 34, y));
                let long = 60 + line * 67 % 230;
                look.text.push((side + 52, side + 52 + long, y));
            }
            look
        };
        near(moves(editor, 806, 400), 0..208, -196);
        near(moves(editor, 400, 806), 0..208, 196);
    }

    /// The first column stays, and the others move by different amounts.
    #[test]
    fn a_gallery_does_not_move_in_one_piece() {
        for columns in [2, 3] {
            let gallery = |w: i32| {
                let each = (w - 14 * (columns + 1)) / columns;
                let mut look = Look::new((w, 900));
                for i in 0..columns * 3 {
                    let (x, y) = (14 + i % columns * (each + 14), 60 + i / columns * 270);
                    look = look.rect(x, y, each, 220, 90 + (i * 23 % 70) as u8);
                    look = look.text(x + 8, each / 2, y + 226..y + 250);
                }
                look
            };
            let found = moves(gallery, 1000, 700);
            assert!(found.is_none_or(|m| m.2 == 0), "{columns}: {found:?}");
            // A cut through the first picture would be worse.
        }
    }

    #[test]
    fn another_page_says_nothing() {
        let left = Look::new((900, 900)).text(24, 400, 60..880).page();
        let mut gallery = Look::new((1400, 900));
        for i in 0..12 {
            let (x, y) = (i % 4 * 340 + 40, i / 4 * 270 + 60);
            gallery = gallery.rect(x, y, 300, 220, 90);
        }
        assert_eq!(left.shift_to(&gallery.page()), None);
        let nothing = Look::new((1400, 900)).page();
        assert_eq!(left.shift_to(&nothing), None);
    }
}

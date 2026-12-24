//! A page fingerprint that can be compared between frames of different sizes.
//!
//! Chromium draws a resized window in two steps. Its browser process puts the toolbar
//! and the caption buttons in place at once. The page follows when its own process has
//! laid it out again, up to several hundred milliseconds later. In between, Chromium
//! shows the old page, cut off or next to a strip in one flat color.
//!
//! Such a frame has the right size, and its toolbar, spinners and carets keep changing.
//! Only the page tells it from the real layout, so this map keeps a small summary of the
//! page at fixed distances from the top left corner, where Chromium leaves the old page.

use std::sync::Arc;

/// The most cells the shader writes. A larger window gets larger cells.
pub const MAX_PAGE_CELLS: usize = 36_864;
/// Width and height of a cell in logical pixels.
const CELL_LOGICAL_PX: u32 = 16;
/// Room for a tab strip, a toolbar and a bookmarks bar, in logical pixels.
const TOOLBAR_LOGICAL_PX: u32 = 128;
/// Cells with less contrast than this look alike on every page.
const STRUCTURE: u8 = 12;
/// Rounding differences between two captures of the same picture.
const TOLERANCE: u8 = 3;
/// Too little to tell two pages apart.
const MIN_STRUCTURED: usize = 32;
/// Of a strip that the page has not reached, this much has one color. Some browsers
/// draw a narrow side bar into it. A finished page has at most 85 %.
const EMPTY_SHARE: f32 = 0.93;
/// Cells next to the old page that belong to the strip, whatever a side panel at the new
/// edge shows.
const SEAM: u32 = 4;
/// In-between frames keep 89 to 100 % of the old page.
const OLD_PAGE: f32 = 0.85;
/// A page that was laid out again keeps at most 46 % where it was, unless most of it is
/// aligned to the left. A video that plays in the page changes less than that.
const CHANGED_PAGE: f32 = 0.5;
/// The first frame after a resize shows another page than the one right before it if they
/// share less than this. A side bar can keep three quarters of a page where it was.
const FIRST_IS_NEW: f32 = 0.8;
/// A finished layout matches an earlier picture of itself by 98 to 100 %.
const SAME_LAYOUT: f32 = 0.95;

/// How far up from the bottom edge a status bar or an input field starts, in logical pixels.
const BAR_LOGICAL_PX: i32 = 48;
/// The border at the bottom of a window, in logical pixels.
const BORDER_LOGICAL_PX: i32 = 3;
/// A bar spans the window. Text, a list or a bubble covers less of a row.
const BAR_SHARE: f32 = 0.8;
/// Most of a bar has one color, unlike a row of a video.
const PLAIN_SHARE: f32 = 0.6;

/// Luma of a cell: `mean | min << 8 | max << 16`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct Cell(u32);

impl Cell {
    fn mean(self) -> u8 {
        self.0 as u8
    }

    fn min(self) -> u8 {
        (self.0 >> 8) as u8
    }

    fn max(self) -> u8 {
        (self.0 >> 16) as u8
    }

    fn contrast(self) -> u8 {
        self.max().saturating_sub(self.min())
    }

    fn equals(self, other: Self) -> bool {
        self.mean().abs_diff(other.mean()) <= TOLERANCE
            && self.min().abs_diff(other.min()) <= TOLERANCE
            && self.max().abs_diff(other.max()) <= TOLERANCE
    }
}

/// The cell size in physical pixels, and the number of whole cells per axis.
#[repr(C)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) struct PageGrid {
    pub cell: u32,
    pub cols: u32,
    pub rows: u32,
}

impl PageGrid {
    pub fn new((width, height): (u32, u32), dpi: u32) -> Self {
        let mut cell = (CELL_LOGICAL_PX * dpi.max(96) / 96).max(CELL_LOGICAL_PX);
        while (width / cell) as usize * (height / cell) as usize > MAX_PAGE_CELLS {
            cell += 4;
        }
        Self {
            cell,
            cols: width / cell,
            rows: height / cell,
        }
    }

    pub fn len(self) -> usize {
        self.cols as usize * self.rows as usize
    }
}

/// See the [module documentation](self).
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct PageMap {
    grid: PageGrid,
    dpi: u32,
    cells: Arc<[Cell]>,
}

impl PageMap {
    pub(super) fn new(grid: PageGrid, dpi: u32, cells: &[u32]) -> Self {
        Self {
            grid,
            dpi,
            cells: cells[..grid.len()].iter().map(|&c| Cell(c)).collect(),
        }
    }

    pub(in crate::render::compositor) fn dpi(&self) -> u32 {
        self.dpi
    }

    pub(in crate::render::compositor) fn cell_px(&self) -> i32 {
        self.grid.cell as i32
    }

    fn toolbar_rows(&self) -> u32 {
        let px = TOOLBAR_LOGICAL_PX * self.dpi.max(96) / 96;
        // Leave most of a low window for the page.
        px.div_ceil(self.grid.cell).min(self.grid.rows / 2)
    }

    fn at(&self, x: u32, y: u32) -> Cell {
        self.cells[(y * self.grid.cols + x) as usize]
    }

    /// The share of cells with structure that both pictures have in common, from row
    /// `top` on and within the first `(cols, rows)`. `None` if there is too little to
    /// compare.
    fn likeness(&self, other: &Self, top: u32, (cols, rows): (u32, u32)) -> Option<f32> {
        if self.grid.cell != other.grid.cell || self.dpi != other.dpi {
            return None;
        }
        let cols = self.grid.cols.min(other.grid.cols).min(cols);
        let rows = self.grid.rows.min(other.grid.rows).min(rows);
        let (mut structured, mut same) = (0usize, 0usize);
        for y in top..rows {
            for x in 0..cols {
                let (a, b) = (self.at(x, y), other.at(x, y));
                if a.contrast().max(b.contrast()) >= STRUCTURE {
                    structured += 1;
                    same += usize::from(a.equals(b));
                }
            }
        }
        (structured >= MIN_STRUCTURED).then(|| same as f32 / structured as f32)
    }

    /// Whether this is the page of `other`, cut off or with room around it. The window
    /// had the size `old` when that page was laid out.
    fn has_page_of(&self, other: &Self, old: (i32, i32)) -> Option<bool> {
        let enough = if self.strip(old) == Some(Strip::Empty) {
            CHANGED_PAGE
        } else {
            OLD_PAGE
        };
        Some(self.page_share(other, old)? >= enough)
    }

    fn page_share(&self, other: &Self, old: (i32, i32)) -> Option<f32> {
        let whole = |px: i32| px.max(0) as u32 / self.grid.cell;
        let top = self.toolbar_rows().min(other.toolbar_rows());
        self.likeness(other, top, (whole(old.0), whole(old.1)))
    }

    /// Whether a bar has come up with the bottom edge of this window, which is `height`
    /// pixels high now. `other` is the same page in a higher window. If it was only cut
    /// off, both have the same rows here.
    fn has_moved_bar(&self, other: &Self, height: i32) -> bool {
        if self.grid.cell != other.grid.cell || self.dpi != other.dpi {
            return false;
        }
        let rows = |logical: i32| {
            let px = height - logical * self.dpi.max(96) as i32 / 96;
            (px.max(0) as u32 / self.grid.cell).min(self.grid.rows)
        };
        let (from, to) = (rows(BAR_LOGICAL_PX), rows(BORDER_LOGICAL_PX));
        let cols = 1..self.grid.cols.min(other.grid.cols).saturating_sub(1);
        let share = |matches: &dyn Fn(u32) -> bool| {
            cols.clone().filter(|&x| matches(x)).count() as f32 / cols.len().max(1) as f32
        };
        (from..to.min(other.grid.rows)).any(|y| {
            let is_plain =
                |x: u32| share(&|at| self.at(at, y).equals(self.at(x, y))) >= PLAIN_SHARE;
            share(&|x| !self.at(x, y).equals(other.at(x, y))) >= BAR_SHARE
                && [1, 2, 3].iter().any(|i| is_plain(self.grid.cols * i / 4))
        })
    }

    /// Whether this is another page than `other`, and not just one with a video in it.
    pub(in crate::render::compositor) fn is_other_page(&self, other: &Self) -> bool {
        let everywhere = (u32::MAX, u32::MAX);
        self.grid != other.grid
            || self
                .likeness(other, 0, everywhere)
                .is_some_and(|share| share < CHANGED_PAGE)
    }

    /// Whether both show the same layout at the same size.
    pub(in crate::render::compositor) fn is_same_layout(&self, other: &Self) -> bool {
        self.grid == other.grid
            && self
                .likeness(other, 0, (u32::MAX, u32::MAX))
                .is_some_and(|share| share >= SAME_LAYOUT)
    }

    /// What the area beyond `old` shows below a toolbar. `None` if the window has not grown
    /// by a whole cell.
    fn strip(&self, old: (i32, i32)) -> Option<Strip> {
        let first = |px: i32| (px.max(0) as u32).div_ceil(self.grid.cell);
        let (old_cols, old_rows) = (first(old.0), first(old.1));
        // So little of a page is only its padding, whether the app is done or not.
        if self.grid.cols <= old_cols + SEAM && self.grid.rows <= old_rows + SEAM {
            return None;
        }
        let everywhere = (u32::MAX, u32::MAX);
        let seam = (old_cols + SEAM, old_rows + SEAM);
        let empty = |outer| {
            let (share, _) = self.color_shares((old_cols, old_rows), outer)?;
            Some(share >= EMPTY_SHARE)
        };
        // Chromium can fill the first part of the strip with the page's color and leave the
        // rest as it is.
        let (_, both) = self.color_shares((old_cols, old_rows), everywhere)?;
        Some(if empty(everywhere)? {
            Strip::Empty
        } else if empty(seam) == Some(true) {
            Strip::EmptySeam
        } else if both >= EMPTY_SHARE {
            Strip::TwoColors
        } else {
            Strip::Painted
        })
    }

    /// The share of the most common flat color between two rectangles from the top left, and
    /// of the two most common ones together.
    fn color_shares(&self, inner: (u32, u32), outer: (u32, u32)) -> Option<(f32, f32)> {
        // The last cells can hold the border and what lies behind round corners.
        let cols = self.grid.cols.saturating_sub(1);
        let rows = self.grid.rows.saturating_sub(1).min(outer.1);
        let (mut total, mut colors) = (0usize, [0usize; 256]);
        for y in self.toolbar_rows()..rows {
            // Below the old page, the strip spans the whole window.
            let (from, to) = if y >= inner.1 {
                (1, cols)
            } else {
                (inner.0.max(1), cols.min(outer.0))
            };
            for x in from..to {
                let cell = self.at(x, y);
                total += 1;
                if cell.contrast() <= TOLERANCE {
                    colors[usize::from(cell.mean())] += 1;
                }
            }
        }
        if total < 4 {
            return None;
        }
        let mut take_most_common = || {
            let near = |at: usize| colors[at - 1..=at + 1].iter().sum::<usize>();
            let at = (1..255).max_by_key(|&at| near(at)).unwrap_or(1);
            let count = near(at);
            colors[at - 1..=at + 1].fill(0);
            count
        };
        let first = take_most_common();
        let both = first + take_most_common();
        Some((first as f32 / total as f32, both as f32 / total as f32))
    }
}

/// The part of a window beyond its old size.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum Strip {
    /// All of it has one flat color.
    Empty,
    /// Only the part next to the old page has. A browser shows this while its side panel
    /// is already at the new edge, and a finished editor next to its minimap.
    EmptySeam,
    /// Two flat colors and nothing else.
    TwoColors,
    Painted,
}

/// What a frame says about the app's progress.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(in crate::render::compositor) enum PageState {
    /// The app has not laid out its page for this size. The new part of its window is
    /// still empty, which proves it.
    Unfinished,
    /// The page looks like before. Some pages do so at every size.
    Unchanged,
    /// The page looks as it did when the window last had this size.
    Known,
    /// The page has changed. It may still move.
    New,
}

/// A page from before a resize.
#[derive(Clone, Debug)]
pub(in crate::render::compositor) struct EarlierPage {
    /// The window size that it was laid out for.
    pub size: (i32, i32),
    pub page: PageMap,
    /// It was seen right before the resize, so it is what the window still showed then.
    pub is_current: bool,
}

/// Follows the page of one Chromium window through a resize.
#[derive(Clone, Default, Debug)]
pub(in crate::render::compositor) struct PageTracker {
    /// Pages from before the resize. A window that was resized twice in a row can still
    /// show the older one.
    before: Vec<EarlierPage>,
    /// The layout that the window had at this size.
    known: Option<PageMap>,
    /// The first frame of the new size. It almost always shows the old page.
    first: Option<PageMap>,
    /// The app was so quick that even the first frame shows its new page.
    first_is_new: bool,
}

impl PageTracker {
    pub fn new(before: Vec<EarlierPage>, known: Option<PageMap>) -> Self {
        Self {
            before,
            known,
            ..Self::default()
        }
    }

    /// The size whose page this is. An earlier capture can be out of date, because the user
    /// has scrolled since. So it counts only if it agrees with the frame.
    fn laid_out_for(&self, page: &PageMap) -> Option<(i32, i32)> {
        self.before
            .iter()
            .find(|b| page.has_page_of(&b.page, b.size) == Some(true))
            .map(|b| b.size)
    }

    /// Whether this is the page that was seen at the size `old`.
    pub fn shows_page_of(&self, page: &PageMap, old: (i32, i32)) -> bool {
        self.before
            .iter()
            .any(|b| b.size == old && page.has_page_of(&b.page, old) == Some(true))
    }

    /// Whether the page looks like one from before.
    pub fn recognizes(&self, page: &PageMap) -> bool {
        self.known.as_ref().is_some_and(|k| page.is_same_layout(k))
            || self.laid_out_for(page).is_some()
    }

    /// Judges a frame of a window that is `height` pixels high now and had the size `old`
    /// before. A page that only got less high can look the same from top to bottom, but
    /// its status bar or input field shows whether the app has laid it out again.
    pub fn judge_at(&mut self, page: &PageMap, old: (i32, i32), height: i32) -> PageState {
        let before = self
            .before
            .iter()
            .filter(|b| b.size.1 > height && page.has_page_of(&b.page, b.size) == Some(true));
        let done = old.1 > height
            && before
                .map(|b| &b.page)
                .chain(&self.first)
                .any(|other| page.has_moved_bar(other, height));
        match self.judge(page, old) {
            PageState::Unchanged if done => PageState::New,
            state => state,
        }
    }

    /// Judges a frame of a window that had the size `old` before.
    pub fn judge(&mut self, page: &PageMap, old: (i32, i32)) -> PageState {
        if self.known.as_ref().is_some_and(|k| page.is_same_layout(k)) {
            return PageState::Known;
        }
        let laid_out_for = self.laid_out_for(page);
        if self.first.is_none() {
            let sees_other_page = |b: &EarlierPage| {
                let share = page.page_share(&b.page, b.size);
                b.is_current && share.is_some_and(|share| share < FIRST_IS_NEW)
            };
            self.first_is_new = laid_out_for.is_none() && self.before.iter().any(sees_other_page);
        }
        let first = self.first.get_or_insert_with(|| page.clone());
        let is_old = laid_out_for.is_some()
            || (!self.first_is_new && page.has_page_of(first, old).unwrap_or(true));
        match page.strip(laid_out_for.unwrap_or(old)) {
            // The page has reached the new area.
            Some(Strip::Painted) => PageState::New,
            Some(Strip::Empty) if is_old => PageState::Unfinished,
            Some(Strip::EmptySeam | Strip::TwoColors) | None if is_old => PageState::Unchanged,
            _ => PageState::New,
        }
    }
}

#[cfg(test)]
pub(in crate::render::compositor) mod tests {
    use super::*;

    const EMPTY: (u8, u8) = (20, 20);

    /// A window of `cols` by `rows` cells, drawn from the darkest and brightest luma of
    /// every cell.
    pub(in crate::render::compositor) fn window(
        cols: u32,
        rows: u32,
        draw: impl Fn(u32, u32) -> (u8, u8),
    ) -> PageMap {
        let grid = PageGrid {
            cell: 16,
            cols,
            rows,
        };
        let cells: Vec<u32> = (0..rows)
            .flat_map(|y| (0..cols).map(move |x| (x, y)))
            .map(|(x, y)| {
                let (lo, hi) = draw(x, y);
                u32::midpoint(lo.into(), hi.into()) | u32::from(lo) << 8 | u32::from(hi) << 16
            })
            .collect();
        PageMap::new(grid, 96, &cells)
    }

    /// Lines of text that wrap at `width` cells below a toolbar that spans the window.
    pub(in crate::render::compositor) fn page(cols: u32, rows: u32, width: u32) -> PageMap {
        window(cols, rows, |x, y| match y {
            0..8 => (40, 90 + (x * 7 % 40) as u8),
            _ if x == 0 || x + 1 >= width || y % 2 == 1 => EMPTY,
            _ => (20, 60 + ((y * width + x) * 37 % 150) as u8),
        })
    }

    fn seen(size: (i32, i32), page: PageMap) -> EarlierPage {
        EarlierPage {
            size,
            page,
            is_current: false,
        }
    }

    #[test]
    fn a_video_in_the_old_page_does_not_make_it_new() {
        let old = (50 * 16, 40 * 16);
        // Its picture covers a third of the text, and changes in every frame.
        let frame = |n: u32| {
            let still = page(100, 40, 50);
            window(100, 40, |x, y| {
                let cell = still.at(x, y);
                if (12..24).contains(&y) && (4..40).contains(&x) {
                    ((n * 37 % 90) as u8, (120 + (x * y * n) % 130) as u8)
                } else {
                    (cell.min(), cell.max())
                }
            })
        };
        let mut tracker = PageTracker::default();
        for n in 1..6 {
            assert_eq!(tracker.judge(&frame(n), old), PageState::Unfinished, "{n}");
        }
        assert_eq!(tracker.judge(&page(100, 40, 100), old), PageState::New);
    }

    #[test]
    fn a_side_panel_at_the_new_edge_does_not_hide_the_empty_strip() {
        let old = (50 * 16, 40 * 16);
        let still = page(100, 40, 50);
        let between = window(100, 40, |x, y| {
            let cell = still.at(x, y);
            if x >= 78 && y >= 8 && y % 2 == 0 {
                (30, 200)
            } else {
                (cell.min(), cell.max())
            }
        });
        // An editor with short lines looks the same once it is done, so this gets less time.
        assert_eq!(
            PageTracker::default().judge(&between, old),
            PageState::Unchanged
        );
    }

    #[test]
    fn an_app_can_be_done_before_its_first_frame_is_seen() {
        let old = (100 * 16, 40 * 16);
        let current = |is_current| EarlierPage {
            is_current,
            ..seen(old, page(100, 40, 100))
        };
        let finished = page(50, 40, 50);
        let mut tracker = PageTracker::new(vec![current(true)], None);
        assert_eq!(tracker.judge(&finished, old), PageState::New);
        assert_eq!(tracker.judge(&finished, old), PageState::New);
        // An older picture proves nothing. The user may have scrolled.
        let mut tracker = PageTracker::new(vec![current(false)], None);
        assert_eq!(tracker.judge(&finished, old), PageState::Unchanged);
    }

    #[test]
    fn a_new_toolbar_does_not_hide_an_old_page_that_grew() {
        let wide = |page_width| page(100, 40, page_width);
        let between = wide(50);
        let finished = wide(100);
        let mut tracker = PageTracker::new(vec![seen((50 * 16, 80 * 16), page(50, 80, 50))], None);
        let old = (50 * 16, 80 * 16);
        assert_eq!(tracker.judge(&between, old), PageState::Unfinished);
        assert_eq!(tracker.judge(&finished, old), PageState::New);
        assert_eq!(tracker.judge(&between, old), PageState::Unfinished);

        // Nothing is known about the window.
        let mut tracker = PageTracker::default();
        assert_eq!(tracker.judge(&between, old), PageState::Unfinished);
        assert_eq!(tracker.judge(&finished, old), PageState::New);
        // Its first frame can come too late to show the old page.
        let mut tracker = PageTracker::default();
        assert_eq!(tracker.judge(&finished, old), PageState::New);

        // The layout from the last visit ends the wait, and only that.
        let mut tracker = PageTracker::new(Vec::new(), Some(finished.clone()));
        assert_eq!(tracker.judge(&between, old), PageState::Unfinished);
        assert_eq!(tracker.judge(&finished, old), PageState::Known);
    }

    #[test]
    fn a_shrunk_page_is_old_until_it_wraps_again() {
        let old = (100 * 16, 40 * 16);
        let cut_off = page(50, 40, 100);
        let finished = page(50, 40, 50);
        for before in [None, Some(page(100, 40, 100)), Some(page(100, 40, 73))] {
            let before = before.map(|page| seen(old, page)).into_iter().collect();
            let mut tracker = PageTracker::new(before, None);
            assert_eq!(tracker.judge(&cut_off, old), PageState::Unchanged);
            // A spinner turns while the page is busy.
            let spinning = PageMap {
                cells: cut_off
                    .cells
                    .iter()
                    .enumerate()
                    .map(|(i, &c)| if i == 610 { Cell(0x00ff_0080) } else { c })
                    .collect(),
                ..cut_off.clone()
            };
            assert_ne!(spinning, cut_off);
            assert_eq!(tracker.judge(&spinning, old), PageState::Unchanged);
            assert_eq!(tracker.judge(&finished, old), PageState::New);
        }
    }

    #[test]
    fn a_page_that_only_got_less_high_is_done_once_its_bottom_bar_is_there() {
        // Lines that stay where they are, above a bar of 24 px with some words in it.
        let app = |height: u32, bar_at: u32| {
            window(60, height / 16, |x, y| {
                let bar = |x: u32| if x < 6 { (90, 220) } else { (90, 90) };
                match ((y + 1) * 16).saturating_sub(bar_at) {
                    16.. => bar(x),
                    // A cell with the upper edge of the bar in it.
                    1.. => (20, bar(x).1),
                    _ if x == 0 || x > 50 || y % 2 == 1 => EMPTY,
                    _ => (20, 60 + ((y * 60 + x) * 37 % 150) as u8),
                }
            })
        };
        let (full, old) = (app(960, 936), (960, 960));
        for height in 480..497 {
            let cut_off = app(height, 9999);
            let finished = app(height, height - 24);
            let height = height as i32;
            // The size from before may be unknown.
            for before in [vec![seen(old, full.clone())], Vec::new()] {
                let mut tracker = PageTracker::new(before, None);
                assert_eq!(
                    tracker.judge_at(&cut_off, old, height),
                    PageState::Unchanged
                );
                assert_eq!(
                    tracker.judge_at(&cut_off, old, height),
                    PageState::Unchanged
                );
                let state = tracker.judge_at(&finished, old, height);
                assert_eq!(state, PageState::New, "{height}");
            }
            // An answer that streams in at the bottom of the old page.
            let last = (height as u32 / 16 - 1) & !1;
            let streaming = window(60, height as u32 / 16, |x, y| {
                let cell = cut_off.at(x, y);
                if y == last && (5..45).contains(&x) {
                    (20, 70 + (x * 31 % 120) as u8)
                } else {
                    (cell.min(), cell.max())
                }
            });
            let mut tracker = PageTracker::new(vec![seen(old, full.clone())], None);
            assert_eq!(
                tracker.judge_at(&cut_off, old, height),
                PageState::Unchanged
            );
            assert_eq!(
                tracker.judge_at(&streaming, old, height),
                PageState::Unchanged
            );
        }
    }

    #[test]
    fn a_page_that_keeps_its_left_part_is_done_once_it_reaches_the_new_area() {
        // An editor shows longer lines, and leaves the old ones where they were.
        let editor = |cols: u32, drawn: u32| {
            window(cols, 60, |x, y| {
                let end = 10 + y * 13 % 80;
                if y % 2 == 0 && x > 0 && x < end.min(drawn) {
                    (20, 60 + ((y * 100 + x) * 37 % 150) as u8)
                } else {
                    EMPTY
                }
            })
        };
        let before = editor(50, 50);
        let old = (50 * 16, 60 * 16);
        let mut tracker = PageTracker::new(vec![seen(old, before.clone())], None);
        assert_eq!(tracker.judge(&editor(100, 50), old), PageState::Unfinished);
        let finished = editor(100, 100);
        assert_eq!(finished.has_page_of(&before, old), Some(true));
        assert_eq!(tracker.judge(&finished, old), PageState::New);
    }

    #[test]
    fn a_window_that_changed_twice_can_still_show_the_older_page() {
        // From full width to half and back to three quarters before the app could paint.
        let (full, half) = ((100 * 16, 40 * 16), (50 * 16, 40 * 16));
        let before = vec![seen(half, page(50, 40, 50)), seen(full, page(100, 40, 100))];
        let mut tracker = PageTracker::new(before, None);
        // Nothing is empty, but this is the full width page, cut off.
        assert_eq!(
            tracker.judge(&page(75, 40, 100), half),
            PageState::Unchanged
        );
        assert_eq!(tracker.judge(&page(75, 40, 75), half), PageState::New);
    }

    #[test]
    fn an_empty_page_never_counts_as_painted_by_itself() {
        let empty = |cols| window(cols, 40, |_, _| EMPTY);
        let old = (50 * 16, 40 * 16);
        let mut tracker = PageTracker::default();
        assert_eq!(tracker.judge(&empty(100), old), PageState::Unfinished);
        assert_eq!(tracker.judge(&empty(100), old), PageState::Unfinished);
        assert!(!empty(100).is_same_layout(&empty(100)));
        assert_eq!(empty(100).strip(old), Some(Strip::Empty));
        assert_eq!(empty(50).strip(old), None);
    }

    #[test]
    fn a_strip_that_is_half_filled_is_not_painted() {
        // The page's white next to the dark that a window has before it is painted.
        let old = (50 * 16, 40 * 16);
        let still = page(74, 40, 50);
        let between = window(74, 40, |x, y| match (x, y) {
            (0..50, _) | (_, 0..8) => (still.at(x, y).min(), still.at(x, y).max()),
            (50, _) => (255, 255),
            (51, _) => (32, 255),
            _ => (32, 32),
        });
        let mut tracker = PageTracker::new(vec![seen(old, page(50, 40, 50))], None);
        assert_eq!(tracker.judge(&between, old), PageState::Unchanged);
        assert_eq!(tracker.judge(&page(74, 40, 74), old), PageState::New);
    }

    #[test]
    fn a_small_resize_is_done_although_its_side_bar_stays() {
        // More than half of the page is a list that never moves.
        let app = |cols: u32| {
            window(cols, 40, move |x, y| {
                let (row, text) = if x < 18 {
                    (30, x)
                } else {
                    (cols, x + 7 * cols)
                };
                match y {
                    0..8 => (40, 90),
                    _ if x + 2 >= cols || y % 2 == 1 => EMPTY,
                    _ => (20, 60 + ((y * row + text) * 37 % 150) as u8),
                }
            })
        };
        for (from, to) in [(28u32, 30u32), (30, 28)] {
            let old = (from as i32 * 16, 40 * 16);
            let before = EarlierPage {
                is_current: true,
                ..seen(old, app(from))
            };
            let mut tracker = PageTracker::new(vec![before], None);
            assert_eq!(
                tracker.judge(&app(to), old),
                PageState::New,
                "{from} -> {to}"
            );
        }
    }

    #[test]
    fn large_windows_get_larger_cells() {
        let grid = PageGrid::new((2880, 1800), 168);
        assert_eq!((grid.cell, grid.cols, grid.rows), (28, 102, 64));
        for size in [(3840, 2160), (7680, 4320), (16_000, 9_000)] {
            let grid = PageGrid::new(size, 96);
            assert!(grid.len() <= MAX_PAGE_CELLS, "{grid:?}");
        }
    }
}

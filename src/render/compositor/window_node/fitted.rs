//! Fits a still image to a tile of any size without scaling its content.
//!
//! Hyprland starts a resize at once. Until the client commits a new buffer it
//! repeats the old surface's edge pixels over the area that is still missing.
//! A Win32 app needs the same cover, because the new part of its window stays
//! black until it paints.
//!
//! The image is cut into bands on each axis. The body keeps its place. The gap
//! behind it shows the window's background (see `edge_fill`), or repeats pixels
//! from beside the scroll bar, where text rarely reaches, until that is known.
//! The right and bottom margins ride on the moving edges, because apps keep
//! caption buttons, scroll bars and status bars there. The app's next frame then
//! lands on matching chrome. The same bands cover both directions: a tile smaller
//! than the image slides its margins over the body.
//!
//! An app can move its content, often by half of what the window grows. The body does the
//! same then, and the parts around it, such as a side bar, stay. See `content`.

use super::content::{Cut, Path};
use crate::render::compositor::validation::Hangs;
#[cfg(windows)]
use {
    crate::layout::Rect,
    crate::render::compositor::edge_fill::FillSurfaces,
    crate::render::compositor::scheduler::win_sched,
    crate::render::compositor::validation::Layout,
    crate::timeline::SlideTiming,
    std::{cell::RefCell, ops::Deref, rc::Rc},
    windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_LAYER,
        IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionVisual2,
    },
    windows::core::Result,
};

/// The width of a caption button of Windows 11 and the height of the caption row. Many apps
/// draw their own buttons.
const CAPTION_LOGICAL_PX: (i32, i32) = (46, 40);

/// Width of the border that Windows draws around a window. It rides on the edges even if
/// nothing else does. One pixel more would hold slices of the text next to it.
pub fn border_px(dpi: u32) -> i32 {
    (if dpi == 0 { 96 } else { dpi as i32 } + 48) / 96
}

/// Where the caption buttons of a window are, counted from its right edge.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Buttons {
    /// The width of the part that holds them.
    pub width: i32,
    /// Nothing else is closer to the edge than this.
    pub free: i32,
}

/// What rides on a window's right and bottom edge, as measured on its picture. A
/// guess would tear a slice of text off the page and leave it at the edge.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct EdgeBars {
    /// Width of the scroll bar.
    pub right: i32,
    /// Height of the status bar.
    pub bottom: i32,
    /// The caption buttons, if they could be told from the title next to them.
    pub caption: Option<Buttons>,
}

/// The bars of a window at the sizes that it was measured at, newest last. A page can have
/// a scroll bar at one size and text up to the edge at another.
#[derive(Clone, Default, Debug)]
pub struct SeenBars(Vec<((i32, i32), EdgeBars)>);

impl SeenBars {
    const MOST: usize = 4;

    pub fn learn(&mut self, size: (i32, i32), bars: EdgeBars) {
        self.0.retain(|seen| seen.0 != size);
        if self.0.len() >= Self::MOST {
            self.0.remove(0);
        }
        self.0.push((size, bars));
    }

    /// The bars of a picture of this size. An unknown one is likely to have the last ones.
    /// The caption buttons are the same at any size.
    pub fn of(&self, size: (i32, i32)) -> Option<EdgeBars> {
        let near = |a: i32, b: i32| a.abs_diff(b) <= 2;
        let same =
            |seen: &&((i32, i32), EdgeBars)| near(seen.0.0, size.0) && near(seen.0.1, size.1);
        let known = self.0.iter().rfind(same);
        let (_, bars) = *known.or(self.0.last())?;
        let last = self.0.iter().rev().find_map(|seen| seen.1.caption);
        // The title next to them is not.
        let last = last.map(|last| Buttons {
            free: last.width,
            ..last
        });
        Some(EdgeBars {
            caption: known.and(bars.caption).or(last),
            ..bars
        })
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Band {
    /// The caption row, or a side bar next to content in the middle.
    Head,
    /// Only a row: the page between the caption row and a field that covers it.
    Page,
    /// The gap between that and content that has moved away from it.
    Before,
    /// Only rows: the upper end of content that begins in the caption row, and the gap above
    /// that.
    Peak,
    Above,
    Body,
    Stretch,
    Pinned,
}

/// A column band and a row band.
pub type Cell = (Band, Band);

/// Back to front. A gap starts under the last line of its neighbor, which hides
/// any seam, and the margins slide over both.
const CELLS: [Cell; 12] = {
    use Band::{Body, Head, Pinned, Stretch};
    [
        (Stretch, Stretch),
        (Stretch, Head),
        (Stretch, Body),
        (Body, Stretch),
        (Body, Head),
        (Body, Body),
        (Pinned, Stretch),
        (Stretch, Pinned),
        (Pinned, Head),
        (Pinned, Body),
        (Body, Pinned),
        (Pinned, Pinned),
    ]
};

/// The same with the caption row and the body in one piece. The gap of the caption row
/// lies above it and covers the old caption buttons.
const WHOLE_CELLS: [Cell; 11] = {
    use Band::{Body, Head, Pinned, Stretch};
    [
        (Stretch, Stretch),
        (Stretch, Body),
        (Body, Stretch),
        (Body, Body),
        (Stretch, Head),
        (Pinned, Stretch),
        (Stretch, Pinned),
        (Pinned, Head),
        (Pinned, Body),
        (Body, Pinned),
        (Pinned, Pinned),
    ]
};

/// The same with content in the middle: the page, then what stays around it. A gap before
/// the content reaches below everything that comes after it, so no way is too far for it.
const MIDDLE_CELLS: [Cell; 11] = {
    use Band::{Above, Before, Body, Peak, Stretch};
    [
        (Before, Before),
        (Before, Stretch),
        (Stretch, Before),
        (Before, Body),
        (Body, Before),
        (Body, Above),
        (Stretch, Stretch),
        (Stretch, Body),
        (Body, Stretch),
        (Body, Body),
        (Body, Peak),
    ]
};
/// The page that a field covers. It lies below all the rest.
const PAGE_CELLS: [Cell; 5] = {
    use Band::{Before, Body, Head, Page, Pinned, Stretch};
    [
        (Before, Page),
        (Stretch, Page),
        (Body, Page),
        (Head, Page),
        (Pinned, Page),
    ]
};
const TITLE_CELLS: [Cell; 3] = {
    use Band::{Before, Body, Head, Stretch};
    [(Before, Head), (Stretch, Head), (Body, Head)]
};
const OUTER_CELLS: [Cell; 10] = {
    use Band::{Body, Head, Pinned, Stretch};
    [
        (Head, Stretch),
        (Head, Body),
        (Head, Head),
        (Pinned, Stretch),
        (Stretch, Pinned),
        (Pinned, Head),
        (Pinned, Body),
        (Body, Pinned),
        (Head, Pinned),
        (Pinned, Pinned),
    ]
};

#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct Margins {
    /// The right margin in the caption row and below it.
    caption: i32,
    /// How far from the right edge the rest of the caption row ends, if that is known.
    free: i32,
    right: i32,
    head: i32,
    /// The height of the caption row alone, if there is a page between it and a field.
    page: i32,
    bottom: i32,
    /// Shows the caption row and the body as one piece.
    whole: bool,
    /// The tile can get wider or higher than the image, so there is a gap to fill.
    gaps: (bool, bool),
    /// The content can move away from what stays before it, which leaves another gap.
    gaps_before: (bool, bool),
    /// Where the content that moves starts, next to a side bar.
    side: i32,
    /// How it moves, on each axis.
    across: Option<Path>,
    down: Option<Path>,
    /// The part of the caption row that stays on the left, if the rest can move.
    title: i32,
    /// The content can move over the caption row.
    over_title: bool,
    /// Where it begins in the caption row, or 0 if that is below it. It moves down from there
    /// in one piece.
    peak: i32,
    /// The content hangs at the lower edge. The caption row is all that stays above it.
    hangs: Option<Hangs>,
}

impl Margins {
    /// Nothing but the border rides on the edges if the window could not be measured. A
    /// small image keeps most of its area in the body.
    pub fn new(size: (i32, i32), dpi: u32, bars: Option<EdgeBars>) -> Self {
        let border = border_px(dpi);
        let dpi = if dpi == 0 { 96 } else { dpi as i32 };
        // Any image of two pixels or more keeps a margin, so it can cover any tile.
        let fit = |margin: i32, len: i32| margin.min((len / 3).max(len.min(2) - 1)).max(0);
        let px = |logical: i32| logical * dpi / 96;
        let (button, head) = CAPTION_LOGICAL_PX;
        let head = px(head);
        let bars = bars.unwrap_or(EdgeBars {
            right: border,
            bottom: border,
            caption: None,
        });
        // As many of the three buttons as fit into two thirds of a narrow window.
        let buttons = (1..=3).rev().map(|n| px(n * button));
        let caption = bars
            .caption
            .map(|buttons| buttons.width)
            .into_iter()
            .chain(buttons)
            .find(|&width| width * 3 <= size.0 * 2);
        let bottom = fit(bars.bottom.max(1), size.1);
        Self {
            caption: caption.unwrap_or(fit(px(button), size.0)),
            free: bars.caption.map_or(0, |buttons| buttons.free),
            right: fit(bars.right.max(1), size.0),
            head: if head + bottom < size.1 { head } else { 0 },
            page: 0,
            bottom,
            whole: false,
            gaps: (true, true),
            gaps_before: (true, true),
            side: 0,
            across: None,
            down: None,
            title: 0,
            over_title: false,
            peak: 0,
            hangs: None,
        }
    }

    /// Lets the content move away from what stays.
    pub fn around(mut self, cut: Option<&Cut>, size: (i32, i32)) -> Self {
        let Some(cut) = cut else {
            return self;
        };
        let title = cut.title.filter(|t| t.left + t.right < size.0);
        // What stays next to a title can have a color of its own by then, so it is only as
        // high as that.
        let top = title.filter(|t| t.is_page && cut.hangs.is_none());
        let head = self
            .head
            .max(top.map_or(cut.top, |t| t.height.min(cut.top)));
        let bottom = self.bottom.max(cut.bottom);
        let right = cut.hangs.map_or(0, |h| h.right).max(self.right);
        let bars = cut.hangs.map_or(0, |h| h.bars.0.max(h.bars.1));
        // Something has to be left of the body.
        if head + bottom.max(bars) < size.1 && cut.left + right.max(self.caption) < size.0 {
            let covers = cut.hangs.is_some_and(|h| h.over);
            self.page = if covers && self.head < head {
                self.head
            } else {
                0
            };
            (self.head, self.bottom) = (head, bottom);
            (self.side, self.right) = (cut.left, right);
            (self.across, self.down, self.hangs) = (cut.across, cut.down, cut.hangs);
            self.over_title = covers;
            if let Some(title) = title {
                // The summary of a page is too coarse to tell where the buttons begin.
                let is_free = self.free >= title.right;
                self.title = title.left;
                self.caption = match is_free {
                    true => self.caption.min(title.right),
                    false => title.right,
                };
                self.over_title |= title.is_page;
                let peak = title.peak.filter(|&peak| title.is_page && peak < self.head);
                self.peak = peak.filter(|_| self.down.is_some()).unwrap_or(0);
            }
        }
        self
    }

    fn moves(self) -> bool {
        self.across.is_some() || self.down.is_some() || self.hangs.is_some()
    }

    /// Keeps only the margins on axes that move.
    pub fn only(mut self, (across, down): (bool, bool)) -> Self {
        self.across = self.across.filter(|_| across);
        self.down = self.down.filter(|_| down);
        self.hangs = self.hangs.filter(|_| down);
        if self.across.is_none() && self.hangs.is_none() {
            self.side = 0;
        }
        if self.down.is_none() {
            self.peak = 0;
        }
        // What stays has to be cut off from content that moves the other way, too.
        if !across && self.down.is_none() {
            (self.caption, self.right, self.head, self.page) = (0, 0, 0, 0);
        }
        if !down && self.across.is_none() {
            self.bottom = 0;
        }
        self.gaps = (self.gaps.0 && across, self.gaps.1 && down);
        self
    }

    /// Leaves out the gaps that never open on the way to a tile of the size `reach`.
    fn reaching(mut self, size: (i32, i32), reach: (i32, i32)) -> Self {
        let opens = |path: Option<Path>, len: i32, reach: i32| {
            reach > len || path.is_some_and(|path| path.leaves_gap(len))
        };
        self.gaps = (
            self.gaps.0 && opens(self.across, size.0, reach.0),
            self.gaps.1 && opens(self.down, size.1, reach.1),
        );
        self.gaps_before = (opens_before(self.across), opens_before(self.down));
        self
    }

    /// How far the content is from its place in the image.
    pub fn moved_in(self, tile: (f32, f32)) -> (i32, i32) {
        let along = |path: Option<Path>, tile| path.map_or(0, |path| path.at(tile) as i32);
        (along(self.across, tile.0), along(self.down, tile.1))
    }

    /// Nothing rides on the edges. The image stays in one piece.
    fn without_bars(self) -> Self {
        Self {
            whole: true,
            gaps: self.gaps,
            ..Self::default()
        }
    }

    /// The caption row and the body stay together if nothing moves between them.
    pub fn whole(self) -> Self {
        Self {
            whole: !self.moves(),
            ..self
        }
    }

    /// Where a cell's row starts below the caption row.
    fn head_of(self, cell: Cell) -> i32 {
        if self.whole && cell == (Band::Body, Band::Body) {
            0
        } else {
            self.head
        }
    }

    /// Where a cell's column starts next to a side bar. The rows at the top and the bottom
    /// go over the whole width, unless something else hangs below the side bar.
    fn side_of(self, row: Band) -> i32 {
        match row {
            Band::Head | Band::Peak | Band::Above => self.title,
            // It is one piece with its list if it does not move away from that.
            Band::Page if self.across.is_none() => 0,
            Band::Page => self.side,
            Band::Pinned if self.bottom_of(Band::Head) == self.bottom => 0,
            Band::Before | Band::Body | Band::Stretch | Band::Pinned => self.side,
        }
    }

    /// How much of a column rides on the bottom edge.
    fn bottom_of(self, col: Band) -> i32 {
        let bars = self.hangs.map_or((0, 0), |hangs| hangs.bars);
        self.bottom.max(match col {
            Band::Head => bars.0,
            Band::Pinned => bars.1,
            _ => 0,
        })
    }

    pub fn cells(self) -> impl Iterator<Item = Cell> {
        let order: [&[Cell]; 4] = match (self.moves(), self.whole) {
            (true, _) if self.over_title => {
                [&PAGE_CELLS, &TITLE_CELLS, &MIDDLE_CELLS, &OUTER_CELLS]
            }
            (true, _) => [&MIDDLE_CELLS, &TITLE_CELLS, &OUTER_CELLS, &[]],
            (false, true) => [&WHOLE_CELLS, &[], &[], &[]],
            (false, false) => [&CELLS, &[], &[], &[]],
        };
        order
            .into_iter()
            .flatten()
            .copied()
            .filter(move |&(col, row)| {
                let across = match col {
                    Band::Head => self.side_of(row) > 0,
                    Band::Before => self.moves_across(row) && self.gaps_before.0,
                    Band::Stretch => self.gaps.0,
                    Band::Pinned => self.right_of(row) > 0,
                    Band::Body | Band::Page | Band::Peak | Band::Above => true,
                };
                across
                    && match row {
                        Band::Head => self.head > 0,
                        Band::Page => self.page > 0,
                        Band::Before => self.down.is_some() && self.gaps_before.1,
                        Band::Peak => self.peak > 0,
                        Band::Above => self.peak > 0 && self.gaps_before.1,
                        Band::Body => true,
                        Band::Stretch => self.gaps.1,
                        Band::Pinned => self.bottom_of(col) > 0,
                    }
            })
    }

    fn right_of(self, row: Band) -> i32 {
        match row {
            Band::Head | Band::Peak | Band::Above => self.caption,
            _ => self.right,
        }
    }

    /// The part of the image that `cell` shows, as `(x, y, width, height)`.
    pub fn sample(self, cell: Cell, size: (i32, i32)) -> (i32, i32, i32, i32) {
        let (col, row) = cell;
        let (x, w) = band_span(col, size.0, self.side_of(row), self.right_of(row));
        let (y, h) = match row {
            Band::Head if self.page > 0 => (0, self.page),
            Band::Page => (self.page, self.head - self.page),
            Band::Above => (self.peak - 1, 1),
            // It goes on for one pixel, so that nothing shows between it and the body.
            Band::Peak => (self.peak, self.head + 1 - self.peak),
            _ => band_span(row, size.1, self.head_of(cell), self.bottom_of(col)),
        };
        (x, y, w, h)
    }

    /// Like [`Self::sample`], but a row that would cross the text gives a single
    /// pixel from its empty end.
    fn borrowed(self, cell: Cell, size: (i32, i32)) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = self.sample(cell, size);
        match (cell, self.hangs) {
            // It begins with the upper edge of a field, or below that of the title bar. A
            // panel can begin with a line right after it.
            ((Band::Body, Band::Before), Some(Hangs { over, .. })) => {
                (x + (w - 4).max(0), y - i32::from(over), 1, h)
            }
            (cell, _) => self.borrowed_at_rest(cell, (x, y, w, h)),
        }
    }

    fn borrowed_at_rest(self, cell: Cell, part: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = part;
        match cell {
            (Band::Body, Band::Stretch) => (x + w - 1, y, 1, h),
            // The other end belongs to the page.
            (Band::Head, Band::Stretch) => (x + w / 4, y, 1, h),
            _ => (x, y, w, h),
        }
    }

    /// How much earlier a cell of the page ends than its last pixel, across and down. A tile
    /// moves by fractions of a pixel, and there DirectComposition blends that pixel with the
    /// next one of the picture. The border of the window would show as a line on the page.
    fn spare(self, cell: Cell) -> (f32, f32) {
        use Band::{Above, Before, Body, Stretch};
        // The pixel is still there while its middle is, which is so in a tile at rest.
        const HALF: f32 = 0.49;
        let (col, row) = cell;
        let is_line = |band| matches!(band, Above | Before | Stretch);
        if is_line(col) || is_line(row) {
            return (0.0, 0.0);
        }
        let ends = |band, gap: bool, margin: i32| band == Body && gap && margin > 0;
        let spare = |ends: bool| if ends { HALF } else { 0.0 };
        (
            spare(ends(col, self.gaps.0, self.right_of(row))),
            spare(ends(row, self.gaps.1, self.bottom_of(col))),
        )
    }

    /// Whether [`Self::borrowed`] gives a single pixel for the whole width of the cell.
    fn is_one_pixel(self, cell: Cell) -> bool {
        match cell {
            (Band::Body | Band::Head, Band::Stretch) => true,
            (Band::Body, Band::Before) => self.hangs.is_some(),
            _ => false,
        }
    }

    /// Whether the content of a row moves.
    fn moves_across(self, row: Band) -> bool {
        self.across.is_some()
            && match row {
                Band::Head | Band::Peak | Band::Above => self.title > 0,
                Band::Pinned => false,
                Band::Before | Band::Body | Band::Stretch | Band::Page => true,
            }
    }

    /// Where a cell starts, and how far it is stretched, across and down. `reach` is the
    /// largest tile. `None` marks a start that follows the tile's edge.
    fn place_of(self, cell: Cell, size: (i32, i32), reach: (i32, i32)) -> [(Option<i32>, i32); 2] {
        let (col, row) = cell;
        let across = self.across.filter(|_| self.moves_across(row));
        let (side, right) = (self.side_of(row), self.right_of(row));
        let (head, bottom) = (self.head_of(cell), self.bottom_of(col));
        [
            band_place(col, size.0, side, right, reach.0, across),
            match row {
                Band::Page => (Some(self.page), 1),
                Band::Peak => (Some(self.peak), 1),
                Band::Above => (Some(self.peak), (reach.1 - self.peak).max(1)),
                _ => band_place(row, size.1, head, bottom, reach.1, self.down),
            },
        ]
    }

    /// Where a cell starts across and down in a `tile`, in image pixels. `None` if it
    /// always starts at the same place.
    fn start_in(self, cell: Cell, size: (i32, i32), tile: (f32, f32)) -> [Option<f32>; 2] {
        use Band::{Before, Body, Peak, Pinned, Stretch};
        let (col, row) = cell;
        let along =
            |band, moves, at: i32, path: Option<Path>, tile: f32, margin: i32| match (band, path) {
                (Pinned, _) => Some(tile - margin as f32),
                (Body | Stretch | Peak, Some(path)) if moves => Some(at as f32 + path.at(tile)),
                _ => None,
            };
        let (x, y, ..) = self.sample(cell, size);
        let across = self.moves_across(row);
        let down = matches!(col, Before | Body | Stretch);
        [
            along(col, across, x, self.across, tile.0, self.right_of(row)),
            along(row, down, y, self.down, tile.1, self.bottom_of(col)),
        ]
    }
}

/// Whether the content leaves a gap between itself and what stays before it.
fn opens_before(path: Option<Path>) -> bool {
    path.is_some_and(|path| path.most() > 0)
}

fn band_span(band: Band, len: i32, head: i32, margin: i32) -> (i32, i32) {
    let end = len - margin;
    match band {
        Band::Head => (0, head),
        Band::Before | Band::Above => (head, 1),
        Band::Body | Band::Page | Band::Peak => (head, end - head),
        Band::Stretch => (end - 1, 1),
        Band::Pinned => (end, margin),
    }
}

/// Where a band starts and how far it scales. `None` marks a start that follows
/// the tile's edge.
fn band_place(
    band: Band,
    len: i32,
    head: i32,
    margin: i32,
    reach: i32,
    path: Option<Path>,
) -> (Option<i32>, i32) {
    let end = len - margin;
    // Content that moves to the left takes the start of the gap behind it along.
    let ahead = path.map_or(0, |path| -path.from.1.min(path.to.1).min(0));
    match band {
        Band::Head => (Some(0), 1),
        // An interruption can take the content further than the way it was cut for.
        Band::Before | Band::Above => (Some(head), (reach - head).max(1)),
        Band::Body | Band::Page | Band::Peak => (Some(head), 1),
        Band::Stretch => (Some(end - 1), (reach - end + 1 + ahead).max(1)),
        Band::Pinned => (None, 1),
    }
}

#[cfg(windows)]
/// The visuals of one fitted image. `root` holds no transform or effect, so its
/// owner can scale and fade the whole image.
pub(super) struct Fitted {
    pub root: IDCompositionVisual2,
    frames: Vec<Frame>,
    margins: Margins,
    size: (i32, i32),
    /// Gaps that nothing fills yet, on each axis.
    open: (bool, bool),
    fill: RefCell<Option<Rc<FillSurfaces>>>,
}

#[cfg(windows)]
struct Frame {
    visual: IDCompositionVisual2,
    cell: Cell,
    /// How far a gap stretches its line of pixels, on each axis.
    scale: (i32, i32),
}

#[cfg(windows)]
impl Fitted {
    /// `cells` supplies one visual each, with the cell's pixels at its origin.
    /// `reach` is the largest tile the image has to cover.
    pub fn new(
        device: &IDCompositionDesktopDevice,
        cells: impl IntoIterator<Item = Result<(Cell, IDCompositionVisual2)>>,
        size: (i32, i32),
        margins: Margins,
        reach: (i32, i32),
    ) -> Result<Self> {
        let root = unsafe { device.CreateVisual()? };
        unsafe { root.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)? };
        let mut fitted = Self {
            root,
            frames: Vec::new(),
            margins,
            size,
            open: (false, false),
            fill: RefCell::default(),
        };
        for cell in cells {
            let (cell, content) = cell?;
            let visual = unsafe { device.CreateVisual()? };
            let right = margins.right_of(cell.1);
            let bottom = margins.bottom_of(cell.0);
            let reach = (reach.0.max(size.0), reach.1.max(size.1));
            let [(x, sx), (y, sy)] = margins.place_of(cell, size, reach);
            unsafe {
                visual.SetOffsetX2(x.unwrap_or(size.0 - right) as f32)?;
                visual.SetOffsetY2(y.unwrap_or(size.1 - bottom) as f32)?;
                if (sx, sy) != (1, 1) {
                    let across = if margins.is_one_pixel(cell) {
                        margins.sample(cell, size).2
                    } else {
                        sx
                    };
                    stretch(device, &visual, (across, sy))?;
                }
                visual.AddVisual(&content, false, None)?;
                fitted.root.AddVisual(&visual, false, None)?;
            }
            fitted.frames.push(Frame {
                visual,
                cell,
                scale: (sx, sy),
            });
        }
        Ok(fitted)
    }

    /// Cells of a picture. They all draw the same surface.
    pub fn from_picture(
        device: &IDCompositionDesktopDevice,
        picture: &Picture,
        size: (i32, i32),
        margins: Margins,
        reach: (i32, i32),
    ) -> Result<Self> {
        let margins = if margins.moves() {
            margins.reaching(size, reach)
        } else {
            margins
        };
        let cells = margins.cells().map(|cell| {
            let part = margins.borrowed(cell, size);
            let spare = margins.spare(cell);
            Ok((cell, surface_part(device, picture, part, spare)?))
        });
        Self::new(device, cells, size, margins, reach)
    }

    /// Shows the window's background in the gaps instead of repeated pixels.
    pub fn set_fill(
        &self,
        device: &IDCompositionDesktopDevice,
        fill: &Rc<FillSurfaces>,
    ) -> Result<()> {
        *self.fill.borrow_mut() = Some(Rc::clone(fill));
        for frame in &self.frames {
            // A row keeps its height in the right edge's colors, and a column its
            // width in the bottom edge's.
            let (x, y, w, h) = self.margins.sample(frame.cell, self.size);
            let (surface, part) = match frame.cell {
                (Band::Stretch, _) => (&fill.right, (0, y, 1, h)),
                (_, Band::Stretch) => (&fill.bottom, (x, 0, w, 1)),
                _ => continue,
            };
            if let Some(surface) = surface {
                let color = surface_part(device, surface, part, (0.0, 0.0))?;
                unsafe {
                    frame.visual.RemoveAllVisuals()?;
                    stretch(device, &frame.visual, frame.scale)?;
                    frame.visual.AddVisual(&color, false, None)?;
                }
            }
        }
        Ok(())
    }

    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    pub fn margins(&self) -> Margins {
        self.margins
    }

    pub fn fill(&self) -> Option<Rc<FillSurfaces>> {
        self.fill.borrow().clone()
    }

    /// False when an interruption moves an axis that the picture was not cut for.
    pub fn covers(&self, size: (i32, i32), reach: (i32, i32)) -> bool {
        let gaps = self.margins.gaps;
        (gaps.0 && !self.open.0 || reach.0 <= size.0 + 1)
            && (gaps.1 && !self.open.1 || reach.1 <= size.1 + 1)
    }

    /// Moves the margins to the edges of a `tile` in image pixels, and the content in the
    /// middle to its middle.
    pub fn place(&self, tile: (f32, f32)) -> Result<()> {
        for frame in &self.frames {
            let [x, y] = self.margins.start_in(frame.cell, self.size, tile);
            unsafe {
                if let Some(x) = x {
                    frame.visual.SetOffsetX2(x)?;
                }
                if let Some(y) = y {
                    frame.visual.SetOffsetY2(y)?;
                }
            }
        }
        Ok(())
    }

    /// Ties all of that to the curve that moves the tile's edges.
    pub fn animate(
        &self,
        device: &IDCompositionDesktopDevice,
        from: (f32, f32),
        to: (f32, f32),
        timing: SlideTiming,
        begin_qpc: i64,
    ) -> Result<()> {
        // DirectComposition shows the last static value until the curve begins.
        self.place(from)?;
        let curve = |a: Option<f32>, b: Option<f32>| {
            a.zip(b)
                .filter(|(a, b)| a != b)
                .map(|(a, b)| win_sched::create_curve_animation(device, timing, begin_qpc, a, b))
                .transpose()
        };
        for frame in &self.frames {
            let [x0, y0] = self.margins.start_in(frame.cell, self.size, from);
            let [x1, y1] = self.margins.start_in(frame.cell, self.size, to);
            unsafe {
                if let Some(x) = curve(x0, x1)? {
                    frame.visual.SetOffsetX(&x)?;
                }
                if let Some(y) = curve(y0, y1)? {
                    frame.visual.SetOffsetY(&y)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
/// A picture of a window, and what is known about its content.
pub struct Picture {
    surface: IDCompositionSurface,
    layout: RefCell<Option<Layout>>,
}

#[cfg(windows)]
impl Picture {
    pub fn new(surface: IDCompositionSurface) -> Self {
        Self {
            surface,
            layout: RefCell::new(None),
        }
    }

    pub fn layout(&self) -> Option<Layout> {
        self.layout.borrow().clone()
    }

    /// Every frame of the window that is drawn into this picture brings its own.
    pub fn set_layout(&self, layout: Option<Layout>) {
        *self.layout.borrow_mut() = layout;
    }
}

#[cfg(windows)]
impl Deref for Picture {
    type Target = IDCompositionSurface;

    fn deref(&self) -> &IDCompositionSurface {
        &self.surface
    }
}

#[cfg(windows)]
fn stretch(
    device: &IDCompositionDesktopDevice,
    visual: &IDCompositionVisual2,
    (x, y): (i32, i32),
) -> Result<()> {
    unsafe {
        let scale = device.CreateScaleTransform()?;
        scale.SetScaleX2(x as f32)?;
        scale.SetScaleY2(y as f32)?;
        visual.SetTransform(&scale)?;
        // Repeat one line of pixels. Filtering would bleed its neighbors in.
        visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)
    }
}

#[cfg(windows)]
/// A visual that shows one part of a surface at its own origin, without a `spare` rest of
/// its last pixels.
fn surface_part(
    device: &IDCompositionDesktopDevice,
    surface: &IDCompositionSurface,
    (x, y, w, h): (i32, i32, i32, i32),
    spare: (f32, f32),
) -> Result<IDCompositionVisual2> {
    unsafe {
        let visual = device.CreateVisual()?;
        visual.SetContent(surface)?;
        cut_part(device, &visual, Rect::new(x, y, w, h), spare)?;
        Ok(visual)
    }
}

#[cfg(windows)]
/// Cuts a visual to one part of what it shows, and puts that at its origin.
pub fn show_part(
    device: &IDCompositionDesktopDevice,
    visual: &IDCompositionVisual2,
    part: Rect,
) -> Result<()> {
    cut_part(device, visual, part, (0.0, 0.0))
}

#[cfg(windows)]
fn cut_part(
    device: &IDCompositionDesktopDevice,
    visual: &IDCompositionVisual2,
    part: Rect,
    spare: (f32, f32),
) -> Result<()> {
    unsafe {
        visual.SetOffsetX2(-part.x as f32)?;
        visual.SetOffsetY2(-part.y as f32)?;
        let clip = device.CreateRectangleClip()?;
        clip.SetLeft2(part.x as f32)?;
        clip.SetTop2(part.y as f32)?;
        clip.SetRight2(part.right() as f32 - spare.0)?;
        clip.SetBottom2(part.bottom() as f32 - spare.1)?;
        visual.SetClip(&clip)
    }
}

#[cfg(windows)]
impl Drop for Fitted {
    // A frozen thumbnail can move to another node. DirectComposition refuses a
    // visual that still has a parent.
    fn drop(&mut self) {
        unsafe {
            let _ = self.root.RemoveAllVisuals();
            for frame in &self.frames {
                let _ = frame.visual.RemoveAllVisuals();
            }
        }
    }
}

#[cfg(windows)]
/// A window frozen in one instant.
///
/// DWM freezes two parts at once and then only one per frame, and everything waits for
/// it. So a window is always frozen in one piece, no matter what is known about it. The
/// gaps show the page's background. The bars at the edges come from the last picture of
/// the window at this size. Without one, they stay where they are. If the content is in
/// the middle, only that is frozen, and all that stays comes from the picture.
pub struct FrozenBands {
    margins: Margins,
    cells: Vec<(Cell, IDCompositionVisual2, super::SharedThumbHandle)>,
    known: Known,
}

#[cfg(windows)]
/// What does not have to be frozen.
#[derive(Clone, Default)]
pub struct Known {
    pub(in crate::render::compositor) fill: Option<Rc<FillSurfaces>>,
    pub bars: Option<Rc<Picture>>,
    /// Nothing has happened in the app since that picture, so its side bar and its title
    /// bar can stand in for the real ones.
    pub is_current: bool,
}

#[cfg(windows)]
impl Known {
    fn fills(&self, cell: Cell) -> bool {
        self.fill.as_ref().is_some_and(|fill| match cell {
            (Band::Stretch, _) => fill.right.is_some(),
            (_, Band::Stretch) => fill.bottom.is_some(),
            _ => false,
        })
    }
}

#[cfg(windows)]
impl FrozenBands {
    /// `freeze` captures the given part of the window at its original scale. The
    /// picture covers a larger tile only along axes with a margin.
    pub fn capture(
        device: &IDCompositionDesktopDevice,
        size: (i32, i32),
        margins: Margins,
        known: Known,
        mut freeze: impl FnMut(Rect) -> Result<(IDCompositionVisual2, super::SharedThumbHandle)>,
    ) -> Result<Self> {
        let margins = match known.bars {
            Some(_) => margins.whole(),
            None => margins.without_bars(),
        };
        let nothing = || super::SharedThumbHandle(0);
        let cells = margins
            .cells()
            .map(|cell| {
                if cell == (Band::Body, Band::Body) {
                    let (x, y, w, h) = margins.sample(cell, size);
                    let (visual, thumb) = freeze(Rect::new(x, y, w, h))?;
                    return Ok((cell, visual, thumb));
                }
                let part = match &known.bars {
                    Some(bars) if !known.fills(cell) => {
                        let part = margins.borrowed(cell, size);
                        surface_part(device, bars, part, margins.spare(cell))?
                    }
                    _ => unsafe { device.CreateVisual()? },
                };
                Ok((cell, part, nothing()))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            margins,
            cells,
            known,
        })
    }

    /// The last picture of the window at this size.
    pub fn picture(&self) -> Option<&Picture> {
        self.known.bars.as_deref()
    }

    /// An empty picture that owns no DWM registration.
    #[cfg(test)]
    pub(crate) fn blank(device: &IDCompositionDesktopDevice) -> Self {
        Self::capture(device, (1, 1), Margins::default(), Known::default(), |_| {
            let visual = unsafe { device.CreateVisual()? };
            Ok((visual, super::SharedThumbHandle(0)))
        })
        .unwrap()
    }

    pub(super) fn fit(
        &self,
        device: &IDCompositionDesktopDevice,
        size: (i32, i32),
        reach: (i32, i32),
    ) -> Result<Fitted> {
        let cells = self
            .cells
            .iter()
            .map(|(cell, visual, _)| Ok((*cell, visual.clone())));
        let mut fitted = Fitted::new(device, cells, size, self.margins, reach)?;
        if self.known.bars.is_none() {
            let unknown = |cell| !self.known.fills(cell);
            fitted.open = (
                unknown((Band::Stretch, Band::Body)),
                unknown((Band::Body, Band::Stretch)),
            );
        }
        if let Some(fill) = &self.known.fill {
            fitted.set_fill(device, fill)?;
        }
        Ok(fitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compositor::validation::Title;

    /// Which image pixel a tile pixel shows on one axis, front to back.
    fn shown(len: i32, head: i32, margin: i32, tile: i32, at: i32) -> i32 {
        [Band::Pinned, Band::Head, Band::Body, Band::Stretch]
            .into_iter()
            .filter(|&b| b == Band::Body || margin > 0)
            .find_map(|band| {
                let (from, span) = band_span(band, len, head, margin);
                let (start, scale) = band_place(band, len, head, margin, tile.max(len), None);
                let start = start.unwrap_or(tile - margin);
                (start..start + span * scale)
                    .contains(&at)
                    .then(|| from + (at - start) / scale)
            })
            .unwrap_or_else(|| panic!("pixel {at} of a {tile} px tile is uncovered"))
    }

    #[test]
    fn every_tile_size_is_covered_and_the_resting_size_matches_the_image() {
        for (len, dpi) in [
            (1354, 168),
            (992, 120),
            (380, 96),
            (64, 168),
            (3, 96),
            (2, 96),
        ] {
            let m = Margins::new((len, len), dpi, None);
            for (head, margin) in [(0, m.caption), (0, m.right), (m.head, m.bottom)] {
                for tile in [margin, len / 2, len - 1, len, len + 1, len * 2 + 21] {
                    let tile = tile.max(margin);
                    assert!(
                        (0..tile).all(|at| (0..len).contains(&shown(len, head, margin, tile, at)))
                    );
                }
                assert!((0..len).all(|at| shown(len, head, margin, len, at) == at));
            }
        }
    }

    /// Which image pixel a tile shows at a point, for any order of cells.
    fn pixel(m: Margins, size: (i32, i32), tile: (i32, i32), at: (i32, i32)) -> (i32, i32) {
        let cells: Vec<_> = m.cells().collect();
        cells
            .into_iter()
            .rev()
            .find_map(|cell| {
                let (x, y, w, h) = m.sample(cell, size);
                let reach = (tile.0.max(size.0), tile.1.max(size.1));
                let [(left, sx), (top, sy)] = m.place_of(cell, size, reach);
                let moved = m.start_in(cell, size, (tile.0 as f32, tile.1 as f32));
                let place = |still: Option<i32>, moved: Option<f32>| {
                    moved.map_or_else(|| still.unwrap(), |at| at as i32)
                };
                let (left, top) = (place(left, moved[0]), place(top, moved[1]));
                let inside =
                    (left..left + w * sx).contains(&at.0) && (top..top + h * sy).contains(&at.1);
                inside.then(|| (x + (at.0 - left) / sx, y + (at.1 - top) / sy))
            })
            .unwrap_or_else(|| panic!("{at:?} of a {tile:?} tile is uncovered"))
    }

    #[test]
    fn a_page_in_one_piece_looks_the_same() {
        let size = (300, 260);
        let both = Margins::new(size, 96, None);
        for margins in [both, both.only((true, false)), both.only((false, true))] {
            let whole = margins.whole();
            assert!(!whole.cells().any(|c| c == (Band::Body, Band::Head)));
            for tile in [(300, 260), (420, 260), (300, 400), (500, 380), (200, 180)] {
                if (margins.right == 0 && tile.0 > 300) || (margins.bottom == 0 && tile.1 > 260) {
                    continue;
                }
                for x in (0..tile.0).step_by(7) {
                    for y in (0..tile.1).step_by(5) {
                        let at = (x, y);
                        assert_eq!(
                            pixel(whole, size, tile, at),
                            pixel(margins, size, tile, at),
                            "{at:?} of {tile:?}"
                        );
                    }
                }
            }
        }
    }

    fn half(len: i32, tile: i32) -> Option<Path> {
        Some(Path {
            from: (len, 0),
            to: (tile, (tile - len) / 2),
        })
    }

    /// A side bar of 100 px, a title bar of 60 px and a status bar of 30 px, with content
    /// next to them that moves by half on the given axes on the way to `tile`.
    fn moving(size: (i32, i32), axes: (bool, bool), tile: (i32, i32)) -> Margins {
        let bars = EdgeBars {
            right: 12,
            bottom: 30,
            caption: None,
        };
        let cut = Cut {
            left: if axes.0 { 100 } else { 0 },
            top: 60,
            bottom: 30,
            title: None,
            hangs: None,
            across: half(size.0, tile.0).filter(|_| axes.0),
            down: half(size.1, tile.1).filter(|_| axes.1),
        };
        Margins::new(size, 96, Some(bars)).around(Some(&cut), size)
    }

    #[test]
    fn what_lies_in_the_middle_of_a_title_bar_moves_along() {
        let size = (800, 600);
        for tile in [(800, 600), (1100, 600), (700, 480), (900, 700)] {
            let cut = Cut {
                left: 8,
                top: 60,
                bottom: 0,
                hangs: None,
                title: Some(Title {
                    left: 120,
                    right: 160,
                    height: 36,
                    is_page: true,
                    is_empty: false,
                    peak: None,
                }),
                across: half(size.0, tile.0),
                down: half(size.1, tile.1),
            };
            let margins = Margins::new(size, 96, None).around(Some(&cut), size);
            let show = |at| pixel(margins, size, tile, at);
            let shift = ((tile.0 - 800) / 2, (tile.1 - 600) / 2);
            // Only the title itself stays, and the page goes on right below it.
            let below = show((100, 44));
            assert_eq!(below.0, (100 - shift.0).max(8), "{tile:?}");
            assert_eq!(below.1, (44 - shift.1).max(40), "{tile:?}");
            assert_eq!(show((400 + shift.0, 300 + shift.1)), (400, 300), "{tile:?}");
            assert_eq!(show((100, 30)), (100, 30), "{tile:?}");
            assert_eq!(show((tile.0 - 150, 30)), (650, 30), "{tile:?}");
            // The upper end of a cover, unless the page has moved over it.
            let end = (400 + shift.0, 30);
            let wanted = if shift.1 < 0 { 30 - shift.1 } else { 30 };
            assert_eq!(show(end), (400, wanted), "{tile:?}");
        }
    }

    /// It is higher than the space below the title bar while the tile is still low.
    #[test]
    fn a_cover_goes_over_the_title_bar_in_a_lower_tile() {
        let size = (800, 420);
        let cut = Cut {
            left: 0,
            top: 80,
            bottom: 0,
            hangs: None,
            title: Some(Title {
                left: 120,
                right: 160,
                height: 36,
                is_page: true,
                is_empty: true,
                peak: None,
            }),
            across: None,
            down: half(size.1, 260),
        };
        let margins = Margins::new(size, 96, None).around(Some(&cut), size);
        for tile in [(800, 260), (800, 300), (800, 419), (800, 420)] {
            let show = |at| pixel(margins, size, tile, at);
            let up = (420 - tile.1 + 1) / 2;
            for y in 84..tile.1 {
                assert_eq!(show((400, y - up)), (400, y), "{tile:?}");
            }
            assert_eq!(show((60, 30)), (60, 30), "the title in {tile:?}");
            assert_eq!(show((780, 30)), (780, 30), "a button in {tile:?}");
        }
    }

    /// A cover from the line 16 to 220 in a low window, between a title and the buttons.
    #[test]
    fn a_cover_that_begins_in_the_title_bar_moves_in_one_piece() {
        let size = (800, 260);
        for tile in [(800, 260), (800, 420), (1100, 500), (700, 180), (900, 261)] {
            let cut = Cut {
                left: 8,
                top: 52,
                bottom: 0,
                hangs: None,
                title: Some(Title {
                    left: 120,
                    right: 160,
                    height: 36,
                    is_page: true,
                    is_empty: false,
                    peak: Some(3),
                }),
                across: half(size.0, tile.0).filter(|_| tile.0 != size.0),
                down: half(size.1, tile.1),
            };
            let margins = Margins::new(size, 96, None).around(Some(&cut), size);
            let show = |at| pixel(margins, size, tile, at);
            let shift = ((tile.0 - 800) / 2, (tile.1 - 260).div_euclid(2));
            for y in 16..220 {
                if (0..tile.1 - 1).contains(&(y + shift.1)) {
                    let at = (400 + shift.0, y + shift.1);
                    assert_eq!(show(at), (400, y), "{tile:?}");
                }
            }
            // Above it there is the line right below the border, and that stays, too.
            for y in 3..16 + shift.1 {
                let shown = show((400 + shift.0, y)).1;
                assert!((2..16).contains(&shown), "{shown} at {y} in {tile:?}");
            }
            assert_eq!(show((60, 30)), (60, 30), "the title in {tile:?}");
            assert_eq!(show((tile.0 - 20, 30)), (780, 30), "a button in {tile:?}");
            for x in (0..tile.0).step_by(13) {
                for y in (0..tile.1).step_by(11) {
                    let at = show((x, y));
                    assert!(tile != size || at == (x, y));
                }
            }
        }
    }

    #[test]
    fn content_moves_away_from_what_stays() {
        let size = (800, 600);
        for axes in [(true, false), (false, true), (true, true)] {
            for tile in [(800, 600), (1100, 600), (800, 900), (1000, 700), (650, 520)] {
                let margins = moving(size, axes, tile);
                let half = |moves: bool, a: i32, b: i32| if moves { (a - b) / 2 } else { 0 };
                let shift = (half(axes.0, tile.0, size.0), half(axes.1, tile.1, size.1));
                let show = |at| pixel(margins, size, tile, at);
                assert_eq!(show((400, 300)), (400 - shift.0, 300 - shift.1), "{tile:?}");
                // The parts around it.
                if axes.0 {
                    assert_eq!(show((40, 300)), (40, 300), "side bar in {tile:?}");
                }
                assert_eq!(show((300, 20)), (300, 20), "title bar in {tile:?}");
                assert_eq!(
                    show((tile.0 - 1, 20)),
                    (799, 20),
                    "close button in {tile:?}"
                );
                assert_eq!(
                    show((300, tile.1 - 1)),
                    (300, 599),
                    "status bar in {tile:?}"
                );
                assert_eq!(show((tile.0 - 1, 300)).0, 799, "scroll bar in {tile:?}");
                // Everything is covered.
                for x in (0..tile.0).step_by(13) {
                    for y in (0..tile.1).step_by(11) {
                        let at = show((x, y));
                        assert!(tile != size || at == (x, y));
                    }
                }
            }
        }
    }

    /// A window of 800 by 600 with something at its lower edge that keeps its distance from
    /// that: next to a list of 200 px with a profile of 50 px at its end, and 90 px that stay on
    /// the right. It has a title bar above it, or covers a page.
    fn hanging(tile: i32, above: i32, over: bool) -> Margins {
        let size = (800, 600);
        let cut = Cut {
            left: 200,
            top: above,
            bottom: 0,
            title: None,
            hangs: Some(Hangs {
                right: 90,
                bars: (50, 0),
                over,
            }),
            across: None,
            down: Some(Path {
                from: (600, 0),
                to: (tile, tile - 600),
            }),
        };
        Margins::new(size, 96, None)
            .only((false, true))
            .around(Some(&cut), size)
            .reaching(size, (800, tile.max(600)))
    }

    #[test]
    fn what_hangs_at_the_lower_edge_moves_along_with_that() {
        let size = (800, 600);
        for (tile, above, over) in [
            (900, 60, false),
            (600, 60, false),
            (420, 60, false),
            (900, 380, true),
            (420, 380, true),
        ] {
            let margins = hanging(tile, above, over);
            let by = tile - 600;
            let show = |x, y| pixel(margins, size, (800, tile), (x, y));
            assert_eq!(show(400, 500 + by), (400, 500), "the field in {tile}");
            assert_eq!(show(60, tile - 20), (60, 580), "the profile in {tile}");
            assert_eq!(show(60, 200), (60, 200), "the list in {tile}");
            assert_eq!(show(750, 200), (750, 200), "the right in {tile}");
            assert_eq!(show(750, 380), (750, 380), "the right in {tile}");
            assert_eq!(show(300, 20), (300, 20), "the title bar in {tile}");
            assert_eq!(show(799, 20), (799, 20), "the close button in {tile}");
            // Its first row is where it has gone, or below the title bar.
            if !over && by < 0 {
                assert_eq!(show(400, 60), (400, 60 - by));
                assert_eq!(show(400, 59), (400, 59));
            } else {
                assert_eq!(show(400, above + by), (400, above));
            }
            if over {
                assert_eq!(show(400, above + by.min(0) - 1).1, above + by.min(0) - 1);
            }
            for x in (0..800).step_by(17) {
                for y in 0..tile {
                    let at = show(x, y);
                    assert!(tile != 600 || at == (x, y), "{at:?}");
                }
            }
        }
    }

    /// The window gets wider or narrower at the same time, and its page can move across.
    #[test]
    fn a_page_above_a_field_does_not_move_down_with_it() {
        let size = (800, 600);
        for tile in [(1100, 420), (1100, 900), (640, 900), (640, 480)] {
            for moves in [false, true] {
                let (dx, dy) = (if moves { (tile.0 - 800) / 2 } else { 0 }, tile.1 - 600);
                let cut = Cut {
                    left: 200,
                    top: 380,
                    bottom: 0,
                    title: None,
                    hangs: Some(Hangs {
                        right: 90,
                        bars: (50, 0),
                        over: true,
                    }),
                    across: half(size.0, tile.0).filter(|_| moves),
                    down: Some(Path {
                        from: (600, 0),
                        to: (tile.1, dy),
                    }),
                };
                let margins = Margins::new(size, 96, None)
                    .around(Some(&cut), size)
                    .reaching(size, (tile.0.max(800), tile.1.max(600)));
                let show = |x, y| pixel(margins, size, tile, (x, y));
                assert_eq!(
                    show(400 + dx, 500 + dy),
                    (400, 500),
                    "the field in {tile:?}"
                );
                assert_eq!(show(400 + dx, 380 + dy), (400, 380), "its edge in {tile:?}");
                assert_eq!(show(400 + dx, 120), (400, 120), "the page in {tile:?}");
                assert_eq!(show(60, 120), (60, 120), "the list in {tile:?}");
                assert_eq!(show(60, tile.1 - 9), (60, 591), "the profile in {tile:?}");
                assert_eq!(show(tile.0 - 50, 120), (750, 120), "the right in {tile:?}");
                assert_eq!(show(300, 20), (300, 20), "the title bar in {tile:?}");
                assert_eq!(show(tile.0 - 1, 20), (799, 20), "the button in {tile:?}");
                for x in (0..tile.0).step_by(17) {
                    for y in (0..tile.1).step_by(3) {
                        show(x, y);
                    }
                }
            }
        }
    }

    /// A profile below a list hangs alone, and the page next to that stays.
    #[test]
    fn what_is_below_a_list_can_be_all_that_hangs() {
        let size = (800, 600);
        let hangs = Hangs {
            right: 0,
            bars: (50, 0),
            over: false,
        };
        let cut = Cut {
            left: 200,
            top: 0,
            bottom: 0,
            title: None,
            hangs: Some(hangs),
            across: None,
            down: None,
        };
        for tile in [(1100, 420), (1100, 900), (640, 900), (640, 480), (800, 900)] {
            let axes = (tile.0 != 800, tile.1 != 600);
            let margins = Margins::new(size, 96, None)
                .only(axes)
                .around(Some(&cut), size)
                .reaching(size, (tile.0.max(800), tile.1.max(600)));
            assert_eq!(margins.moved_in((tile.0 as f32, tile.1 as f32)), (0, 0));
            let show = |x, y| pixel(margins, size, tile, (x, y));
            assert_eq!(show(60, 120), (60, 120), "the list in {tile:?}");
            assert_eq!(show(60, tile.1 - 9), (60, 591), "the profile in {tile:?}");
            assert_eq!(show(400, 120), (400, 120), "the page in {tile:?}");
            assert_eq!(show(300, 20), (300, 20), "the title bar in {tile:?}");
            assert_eq!(show(tile.0 - 1, 20), (799, 20), "the button in {tile:?}");
            for x in (0..tile.0).step_by(17) {
                for y in (0..tile.1).step_by(3) {
                    show(x, y);
                }
            }
            // The gap below the list takes the color of the list.
            if tile.1 > 600 {
                let gap = (Band::Head, Band::Stretch);
                assert!(margins.cells().any(|cell| cell == gap));
                assert_eq!(margins.sample(gap, size), (0, 549, 200, 1));
            }
        }
    }

    #[test]
    fn a_gap_above_a_field_shows_no_text() {
        let size = (800, 600);
        let gap = (Band::Body, Band::Before);
        // Above a field is the page, and below a title bar is what comes after its line.
        for (above, over, row) in [(380, true, 379), (60, false, 60)] {
            let margins = hanging(900, above, over);
            assert!(margins.cells().any(|cell| cell == gap));
            assert_eq!(margins.borrowed(gap, size), (706, row, 1, 1));
            assert!(margins.is_one_pixel(gap));
        }
        // A tile that only gets lower has none.
        assert!(!hanging(420, 60, false).cells().any(|cell| cell == gap));
    }

    #[test]
    fn a_list_without_a_profile_has_no_piece_of_its_own_below_it() {
        let cells = |bars| {
            let margins = hanging(900, 60, false);
            let hangs = margins.hangs.map(|hangs| Hangs { bars, ..hangs });
            Margins { hangs, ..margins }.cells().collect::<Vec<_>>()
        };
        let piece = (Band::Head, Band::Pinned);
        assert!(cells((50, 0)).contains(&piece));
        assert!(!cells((0, 0)).contains(&piece));
        // The border of the window goes over its whole width then.
        assert!(cells((0, 0)).contains(&(Band::Body, Band::Pinned)));
    }

    /// The picture of a page's next size is there before the tile is, and the page may have
    /// been on another way until then.
    #[test]
    fn a_picture_that_takes_over_covers_the_tile_on_any_way() {
        let size = (800, 600);
        for from in [(500, -240), (500, 90), (500, 0), (1200, 300), (1200, -90)] {
            let to = (800, 0);
            let cut = Cut {
                left: 100,
                top: 60,
                bottom: 30,
                title: None,
                hangs: None,
                across: Some(Path { from, to }),
                down: None,
            };
            let reach = (from.0.max(800), 600);
            let margins = Margins::new(size, 96, None)
                .around(Some(&cut), size)
                .reaching(size, reach);
            for width in [from.0, 650, 790, 800, 1000] {
                if (from.0.min(800)..=from.0.max(800)).contains(&width) {
                    let show = |x| pixel(margins, size, (width, 600), (x, 300)).0;
                    let shown: Vec<_> = (0..width).map(show).collect();
                    assert_eq!(shown[40], 40, "the side bar stays");
                    let moved = margins.moved_in((width as f32, 600.0)).0;
                    let (x, end) = (450 + moved, width - margins.right);
                    if (100..end).contains(&x) {
                        assert_eq!(shown[x as usize], 450, "{from:?} at {width}");
                    }
                }
            }
        }
    }

    /// A frozen picture keeps its cuts when the next key press comes.
    #[test]
    fn a_second_resize_can_go_further_than_a_picture_was_cut_for() {
        let size = (800, 600);
        for first in [900, 700] {
            let margins = moving(size, (true, false), (first, 600));
            for width in [500, 640, 700, 800, 900, 1000, 1500] {
                let shown: Vec<_> = (0..width)
                    .map(|x| pixel(margins, size, (width, 600), (x, 300)).0)
                    .collect();
                assert_eq!(shown[40], 40, "the side bar stays");
                let x = 400 + (width - 800) / 2;
                assert_eq!(shown[x as usize], 400, "{first} px, then {width}");
            }
        }
    }

    #[test]
    fn only_an_axis_that_moves_cuts_the_picture() {
        use Band::{Before, Body, Head, Pinned, Stretch};
        let size = (800, 600);
        let cells = |moves, axes| -> Vec<Cell> {
            let margins = moving(size, moves, (1000, 800)).only(axes);
            margins.reaching(size, (1000, 800)).cells().collect()
        };
        // A lower tile does not move content that moves across.
        assert_eq!(
            cells((true, false), (false, true)),
            [(Body, Stretch), (Body, Body), (Body, Pinned)]
        );
        let wider = cells((true, false), (true, false));
        assert!(wider.contains(&(Before, Body)) && wider.contains(&(Head, Body)));
        assert!(!wider.iter().any(|c| c.1 == Before || c.1 == Stretch));
        // The status bar goes over the whole width, so it must not move along.
        assert!(wider.contains(&(Body, Pinned)));
        let higher = cells((false, true), (false, true));
        assert!(higher.contains(&(Body, Before)) && higher.contains(&(Body, Head)));
        assert!(!higher.iter().any(|c| c.0 == Before || c.0 == Head));
        // A tile that only gets smaller has no gaps.
        let smaller = moving(size, (true, true), (700, 500)).reaching(size, size);
        assert!(
            !smaller
                .cells()
                .any(|c| [c.0, c.1].iter().any(|b| matches!(b, Before | Stretch)))
        );
    }

    #[test]
    fn margins_follow_the_edge_and_the_body_stays_put() {
        let (len, margin) = (1354, 80);
        for tile in [700, 1354, 2729] {
            // The close button keeps its distance from the right edge.
            assert_eq!(shown(len, 0, margin, tile, tile - 1), len - 1);
            assert_eq!(shown(len, 0, margin, tile, tile - margin), len - margin);
            assert_eq!(shown(len, 0, margin, tile, 300), 300);
        }
        // The gap continues the last body column.
        assert_eq!(shown(len, 0, margin, 2729, 2000), len - margin - 1);
    }

    #[test]
    fn margins_paint_over_gaps_and_a_still_axis_adds_no_cells() {
        use Band::{Body, Head, Pinned, Stretch};
        let margins = Margins::new((1354, 1736), 168, None);
        let cells: Vec<_> = margins.cells().collect();
        assert_eq!(cells.len(), 12);
        let at = |cell| cells.iter().position(|&c| c == cell).unwrap();
        // A gap line may only show where its neighbor ends.
        for row in [Head, Body, Pinned] {
            assert!(at((Stretch, row)) < at((Body, row)));
            assert!(at((Body, row)) < at((Pinned, row)));
        }
        assert!(at((Body, Stretch)) < at((Body, Body)));
        assert!(at((Pinned, Stretch)) < at((Pinned, Body)));
        assert!(at((Body, Body)) < at((Body, Pinned)));
        assert_eq!(cells.last(), Some(&(Pinned, Pinned)));

        // DWM pays for every slice, and most transitions move one axis.
        let across: Vec<_> = margins.only((true, false)).cells().collect();
        assert_eq!(across.len(), 6);
        let down: Vec<_> = margins.only((false, true)).cells().collect();
        assert_eq!(down, [(Body, Stretch), (Body, Body), (Body, Pinned)]);
        let still = margins.only((false, false));
        assert_eq!(still.cells().collect::<Vec<_>>(), [(Body, Body)]);
        assert_eq!(still.sample((Body, Body), (40, 30)), (0, 0, 40, 30));
    }

    #[test]
    fn only_the_page_next_to_a_gap_ends_before_the_border() {
        use Band::{Body, Head, Pinned, Stretch};
        let size = (800, 600);
        let margins = Margins::new(size, 168, None);
        let cut = |spare: (f32, f32)| (spare.0 > 0.0, spare.1 > 0.0);
        assert_eq!(cut(margins.spare((Body, Body))), (true, true));
        assert_eq!(cut(margins.spare((Body, Head))), (true, false));
        assert_eq!(cut(margins.spare((Pinned, Body))), (false, true));
        // One line of pixels that is stretched must not lose a part of itself.
        assert_eq!(margins.spare((Body, Stretch)), (0.0, 0.0));
        assert_eq!(margins.spare((Stretch, Body)), (0.0, 0.0));
        // Without a gap behind it there would be a hole.
        let wider = margins.only((true, false));
        assert_eq!(cut(wider.spare((Body, Body))), (true, false));
        assert_eq!(margins.only((false, false)).spare((Body, Body)), (0.0, 0.0));
        // A tile at rest shows all of its pixels, whose middle has to be inside.
        let (x, y) = margins.spare((Body, Body));
        assert!(x < 0.5 && y < 0.5);
    }

    #[test]
    fn only_the_caption_row_gives_up_room_for_the_caption_buttons() {
        let size = (1354, 1736);
        let bars = EdgeBars {
            right: 31,
            bottom: 39,
            caption: None,
        };
        let m = Margins::new(size, 168, Some(bars));
        let (_, _, title, head) = m.sample((Band::Body, Band::Head), size);
        let (_, top, page, _) = m.sample((Band::Body, Band::Body), size);
        assert_eq!((size.0 - title, head), (241, 70));
        assert_eq!((size.0 - page, top), (31, 70));
        assert_eq!(m.sample((Band::Body, Band::Pinned), size).3, 39);

        // Until the background is known, a gap below the text must not repeat it.
        let row = (Band::Body, Band::Stretch);
        assert_eq!(m.sample(row, size), (0, 1696, 1323, 1));
        assert_eq!(m.borrowed(row, size), (1322, 1696, 1, 1));

        // A narrow window does not tear its buttons apart.
        let caption = |width| Margins::new((width, 900), 168, None).caption;
        assert_eq!([486, 362].map(caption), [241; 2]);
        assert_eq!([361, 242].map(caption), [161; 2]);
        assert_eq!([241, 120].map(caption), [80; 2]);
        assert_eq!(caption(90), 30);
    }

    /// The title of the app can reach up to its buttons, and would lose its end to them.
    #[test]
    fn buttons_of_an_app_ride_in_their_own_width_at_any_size() {
        let bars = |width: Option<i32>| EdgeBars {
            right: 2,
            bottom: 2,
            caption: width.map(|width| Buttons { width, free: 350 }),
        };
        let mut seen = SeenBars::default();
        seen.learn((900, 900), bars(Some(150)));
        let caption = |seen: &SeenBars, width: i32| {
            let size = (width, 900);
            Margins::new(size, 168, seen.of(size)).caption
        };
        assert_eq!([900, 463, 225].map(|w| caption(&seen, w)), [150; 3]);
        // One look can miss them, like the pointer on a button.
        seen.learn((463, 900), bars(None));
        assert_eq!([900, 463, 700].map(|w| caption(&seen, w)), [150; 3]);
        seen.learn((463, 900), bars(Some(120)));
        assert_eq!([900, 463].map(|w| caption(&seen, w)), [150, 120]);
        // They do not fit.
        assert_eq!(caption(&seen, 170), 80);
        // Next to content in the middle, they are only cut off where nothing is.
        let free = |width: i32| seen.of((width, 900)).and_then(|bars| bars.caption);
        assert_eq!(free(900).map(|b| (b.width, b.free)), Some((150, 350)));
        assert_eq!(free(700).map(|b| (b.width, b.free)), Some((120, 120)));
        let size = (900, 900);
        let cut = |right| Cut {
            left: 8,
            top: 112,
            bottom: 0,
            hangs: None,
            title: Some(Title {
                left: 140,
                right,
                height: 56,
                is_page: true,
                is_empty: false,
                peak: None,
            }),
            across: half(size.0, 1200),
            down: None,
        };
        let around = |right, width| {
            let bars = seen.of((width, 900));
            Margins::new(size, 168, bars).around(Some(&cut(right)), size)
        };
        assert_eq!(around(294, 900).caption, 150);
        assert_eq!(around(400, 900).caption, 400);
        assert_eq!(around(294, 700).caption, 294);
    }
}

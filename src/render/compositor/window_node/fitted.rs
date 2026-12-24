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

#[cfg(windows)]
use {
    crate::layout::Rect,
    crate::render::compositor::edge_fill::FillSurfaces,
    crate::render::compositor::scheduler::win_sched,
    crate::timeline::SlideTiming,
    std::rc::Rc,
    windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_LAYER,
        IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionVisual2,
    },
    windows::core::Result,
};

/// The three caption buttons of Windows 11, each 46 logical pixels wide.
const CAPTION_LOGICAL_PX: (i32, i32) = (138, 40);
/// Below the caption only the scroll bar follows the edge.
pub const SCROLL_LOGICAL_PX: i32 = 18;
/// Tall enough for an editor's status bar.
pub const BOTTOM_LOGICAL_PX: i32 = 26;

/// What rides on a window's right and bottom edge, as measured on its picture. A
/// guess would tear a slice of text off the page and leave it at the edge.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct EdgeBars {
    /// Width of the scroll bar.
    pub right: i32,
    /// Height of the status bar.
    pub bottom: i32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Band {
    /// The caption row. Columns have no such band.
    Head,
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

#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct Margins {
    /// The right margin in the caption row and below it.
    caption: i32,
    right: i32,
    head: i32,
    bottom: i32,
    /// Shows the caption row and the body as one piece.
    whole: bool,
    /// The tile can get wider or higher than the image, so there is a gap to fill.
    gaps: (bool, bool),
}

impl Margins {
    /// Uses common sizes if the window could not be measured. A small image keeps
    /// most of its area in the body.
    pub fn new(size: (i32, i32), dpi: u32, bars: Option<EdgeBars>) -> Self {
        let dpi = if dpi == 0 { 96 } else { dpi as i32 };
        // Any image of two pixels or more keeps a margin, so it can cover any tile.
        let fit = |margin: i32, len: i32| margin.min((len / 3).max(len.min(2) - 1)).max(0);
        let px = |logical: i32| logical * dpi / 96;
        let head = px(CAPTION_LOGICAL_PX.1);
        let bars = bars.unwrap_or(EdgeBars {
            right: px(SCROLL_LOGICAL_PX),
            bottom: px(BOTTOM_LOGICAL_PX),
        });
        let bottom = fit(bars.bottom.max(1), size.1);
        Self {
            caption: fit(px(CAPTION_LOGICAL_PX.0), size.0),
            right: fit(bars.right.max(1), size.0),
            head: if head + bottom < size.1 { head } else { 0 },
            bottom,
            whole: false,
            gaps: (true, true),
        }
    }

    /// Keeps only the margins on axes that move.
    pub fn only(mut self, (across, down): (bool, bool)) -> Self {
        if !across {
            (self.caption, self.right, self.head) = (0, 0, 0);
        }
        if !down {
            self.bottom = 0;
        }
        self.gaps = (self.gaps.0 && across, self.gaps.1 && down);
        self
    }

    /// Nothing rides on the edges. The image stays in one piece.
    fn without_bars(self) -> Self {
        Self {
            whole: true,
            gaps: self.gaps,
            ..Self::default()
        }
    }

    pub fn whole(self) -> Self {
        Self {
            whole: true,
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

    pub fn cells(self) -> impl Iterator<Item = Cell> {
        let order: &[Cell] = if self.whole { &WHOLE_CELLS } else { &CELLS };
        order.iter().copied().filter(move |&(col, row)| {
            let across = match col {
                Band::Stretch => self.gaps.0,
                Band::Pinned => self.right > 0,
                Band::Head | Band::Body => true,
            };
            across
                && match row {
                    Band::Head => self.head > 0,
                    Band::Body => true,
                    Band::Stretch => self.gaps.1,
                    Band::Pinned => self.bottom > 0,
                }
        })
    }

    fn right_of(self, row: Band) -> i32 {
        if row == Band::Head {
            self.caption
        } else {
            self.right
        }
    }

    /// The part of the image that `cell` shows, as `(x, y, width, height)`.
    pub fn sample(self, cell: Cell, size: (i32, i32)) -> (i32, i32, i32, i32) {
        let (col, row) = cell;
        let (x, w) = band_span(col, size.0, 0, self.right_of(row));
        let (y, h) = band_span(row, size.1, self.head_of(cell), self.bottom);
        (x, y, w, h)
    }

    /// Like [`Self::sample`], but a row that would cross the text gives a single
    /// pixel from its empty end.
    fn borrowed(self, cell: Cell, size: (i32, i32)) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = self.sample(cell, size);
        if cell == (Band::Body, Band::Stretch) {
            (x + w - 1, y, 1, h)
        } else {
            (x, y, w, h)
        }
    }
}

fn band_span(band: Band, len: i32, head: i32, margin: i32) -> (i32, i32) {
    let end = len - margin;
    match band {
        Band::Head => (0, head),
        Band::Body => (head, end - head),
        Band::Stretch => (end - 1, 1),
        Band::Pinned => (end, margin),
    }
}

/// Where a band starts and how far it scales. `None` marks a start that follows
/// the tile's edge.
fn band_place(band: Band, len: i32, head: i32, margin: i32, reach: i32) -> (Option<i32>, i32) {
    let end = len - margin;
    match band {
        Band::Head => (Some(0), 1),
        Band::Body => (Some(head), 1),
        Band::Stretch => (Some(end - 1), (reach - end + 1).max(1)),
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
        };
        for cell in cells {
            let (cell, content) = cell?;
            let visual = unsafe { device.CreateVisual()? };
            let right = margins.right_of(cell.1);
            let (x, sx) = band_place(cell.0, size.0, 0, right, reach.0.max(size.0));
            let (y, sy) = band_place(
                cell.1,
                size.1,
                margins.head_of(cell),
                margins.bottom,
                reach.1.max(size.1),
            );
            unsafe {
                visual.SetOffsetX2(x.unwrap_or(size.0 - right) as f32)?;
                visual.SetOffsetY2(y.unwrap_or(size.1 - margins.bottom) as f32)?;
                if (sx, sy) != (1, 1) {
                    let across = if cell.0 == Band::Body {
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

    /// Cells of a composition surface. They all draw the same surface.
    pub fn from_surface(
        device: &IDCompositionDesktopDevice,
        surface: &IDCompositionSurface,
        size: (i32, i32),
        dpi: u32,
        bars: Option<EdgeBars>,
        reach: (i32, i32),
    ) -> Result<Self> {
        let margins = Margins::new(size, dpi, bars);
        let cells = margins.cells().map(|cell| {
            Ok((
                cell,
                surface_part(device, surface, margins.borrowed(cell, size))?,
            ))
        });
        Self::new(device, cells, size, margins, reach)
    }

    /// Shows the window's background in the gaps instead of repeated pixels.
    pub fn set_fill(&self, device: &IDCompositionDesktopDevice, fill: &FillSurfaces) -> Result<()> {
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
                let color = surface_part(device, surface, part)?;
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

    /// False when an interruption moves an axis that the picture was not cut for.
    pub fn covers(&self, size: (i32, i32), reach: (i32, i32)) -> bool {
        let gaps = self.margins.gaps;
        (gaps.0 && !self.open.0 || reach.0 <= size.0 + 1)
            && (gaps.1 && !self.open.1 || reach.1 <= size.1 + 1)
    }

    /// Moves the pinned margins to the edges of a `tile` in image pixels.
    pub fn place(&self, tile: (f32, f32)) -> Result<()> {
        for frame in &self.frames {
            let (x, y) = self.pinned_at(frame.cell, tile);
            unsafe {
                if frame.cell.0 == Band::Pinned {
                    frame.visual.SetOffsetX2(x)?;
                }
                if frame.cell.1 == Band::Pinned {
                    frame.visual.SetOffsetY2(y)?;
                }
            }
        }
        Ok(())
    }

    /// Ties the pinned margins to the curve that moves the tile's edges.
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
        let curve = |a: f32, b: f32| {
            (a != b)
                .then(|| win_sched::create_curve_animation(device, timing, begin_qpc, a, b))
                .transpose()
        };
        for frame in &self.frames {
            let (a, b) = (
                self.pinned_at(frame.cell, from),
                self.pinned_at(frame.cell, to),
            );
            unsafe {
                if frame.cell.0 == Band::Pinned
                    && let Some(x) = curve(a.0, b.0)?
                {
                    frame.visual.SetOffsetX(&x)?;
                }
                if frame.cell.1 == Band::Pinned
                    && let Some(y) = curve(a.1, b.1)?
                {
                    frame.visual.SetOffsetY(&y)?;
                }
            }
        }
        Ok(())
    }

    fn pinned_at(&self, cell: Cell, tile: (f32, f32)) -> (f32, f32) {
        (
            tile.0 - self.margins.right_of(cell.1) as f32,
            tile.1 - self.margins.bottom as f32,
        )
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
/// A visual that shows one part of a surface at its own origin.
fn surface_part(
    device: &IDCompositionDesktopDevice,
    surface: &IDCompositionSurface,
    (x, y, w, h): (i32, i32, i32, i32),
) -> Result<IDCompositionVisual2> {
    unsafe {
        let visual = device.CreateVisual()?;
        visual.SetContent(surface)?;
        visual.SetOffsetX2(-x as f32)?;
        visual.SetOffsetY2(-y as f32)?;
        let clip = device.CreateRectangleClip()?;
        clip.SetLeft2(x as f32)?;
        clip.SetTop2(y as f32)?;
        clip.SetRight2((x + w) as f32)?;
        clip.SetBottom2((y + h) as f32)?;
        visual.SetClip(&clip)?;
        Ok(visual)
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
/// the window at this size. Without one, they stay where they are.
pub struct FrozenBands {
    margins: Margins,
    cells: Vec<(Cell, IDCompositionVisual2, super::SharedThumbHandle)>,
    known: Known,
}

#[cfg(windows)]
/// What does not have to be frozen.
#[derive(Default)]
pub struct Known {
    pub(in crate::render::compositor) fill: Option<Rc<FillSurfaces>>,
    pub bars: Option<Rc<IDCompositionSurface>>,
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
                        surface_part(device, bars, margins.borrowed(cell, size))?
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

    /// Which image pixel a tile pixel shows on one axis, front to back.
    fn shown(len: i32, head: i32, margin: i32, tile: i32, at: i32) -> i32 {
        [Band::Pinned, Band::Head, Band::Body, Band::Stretch]
            .into_iter()
            .filter(|&b| b == Band::Body || margin > 0)
            .find_map(|band| {
                let (from, span) = band_span(band, len, head, margin);
                let (start, scale) = band_place(band, len, head, margin, tile.max(len));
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

    /// Which cell and image pixel a tile shows at a point, for either order of cells.
    fn pixel(m: Margins, size: (i32, i32), tile: (i32, i32), at: (i32, i32)) -> (i32, i32) {
        let cells: Vec<_> = m.cells().collect();
        cells
            .into_iter()
            .rev()
            .find_map(|cell| {
                let (x, y, w, h) = m.sample(cell, size);
                let right = m.right_of(cell.1);
                let (left, sx) = band_place(cell.0, size.0, 0, right, tile.0.max(size.0));
                let reach = tile.1.max(size.1);
                let (top, sy) = band_place(cell.1, size.1, m.head_of(cell), m.bottom, reach);
                let (left, top) = (
                    left.unwrap_or(tile.0 - right),
                    top.unwrap_or(tile.1 - m.bottom),
                );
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
    fn only_the_caption_row_gives_up_room_for_the_caption_buttons() {
        let size = (1354, 1736);
        let bars = EdgeBars {
            right: 31,
            bottom: 39,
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
    }
}

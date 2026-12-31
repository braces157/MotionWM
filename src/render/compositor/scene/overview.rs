//! All workspaces of a display at once, smaller, with live pictures of their windows.
//!
//! There is one window for each display. It lies where the overlay of a motion does, above all
//! tiles and below the bars, and at first it looks like the display itself. Then everything on
//! it moves away from the user as one picture. So Windows does all the work for each frame, and
//! on the way back it ends as the display that lies below it.

use super::launch::lead_ns;
use super::others::{NO_TILE, Surroundings, is_covered_by, look_of_other, show_live};
use super::prepare::frame_look;
use super::stage::FADE_NS;
use super::*;
use crate::config::Easing;
use crate::input::labels::JumpBadge;
use crate::layout::SplitAxis;
use crate::render::compositor::scheduler::win_sched::{Begin, Fade, FirstFrame};
use crate::render::compositor::window_node::fill_1x1_surface;
use crate::render::compositor::window_node::place::{Axis, Glide, Place};
use crate::win32::order::WindowOrder;
use crate::win32::overlay_paint::{Rgb, paint_jump_badge};
use crate::win32::overview_window::OverviewWindow;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_LAYER,
    IDCompositionRectangleClip, IDCompositionSurface,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};

/// Smooth fade-in duration when Overview jump keycaps appear.
const BADGE_FADE_NS: u64 = 140_000_000;

/// Desired visual state for one EasyMotion jump badge mounted inside the DComp Overview scene.
#[derive(Clone, Eq, PartialEq, Debug)]
pub(super) struct OverviewBadgeSpec {
    pub label: String,
    pub matched_len: usize,
    pub dimmed: bool,
    pub accent: Rgb,
    pub dark_theme: bool,
}

/// Live GPU-composited jump keycap attached directly as a child visual of a window's `holder`
/// so it moves atomically locked to the window at native vsync with zero frame lag.
struct OverviewBadge {
    spec: OverviewBadgeSpec,
    dpi: u32,
    scale_key: (i32, i32, i32, i32),
    /// Pill size in screen pixels (needed to recompute smart anchor when camera moves).
    pill_size: (i32, i32),
    /// Shadow padding offset inside the surface (`sprite.pill.x, sprite.pill.y`).
    pill_pad: (i32, i32),
    /// Current target offset in `shown.holder` coordinates.
    offset: (f32, f32),
    visual: IDCompositionVisual2,
    _surface: IDCompositionSurface,
}

/// Computes the smart 1D inset along one axis from a pane's start edge so a jump keycap stays
/// completely inside the pane's visible intersection with `area`.
fn smart_axis_inset(
    pane_start: i32,
    pane_len: i32,
    area_start: i32,
    area_len: i32,
    pill_len: i32,
    inset: i32,
) -> i32 {
    let max_pos = (pane_len - pill_len).max(0);
    let pane_end = pane_start + pane_len;
    let area_end = area_start + area_len;

    let vis_lo = (area_start - pane_start).clamp(0, pane_len);
    let vis_hi = (area_end - pane_start).clamp(0, pane_len);
    let vis_len = (vis_hi - vis_lo).max(0);
    let pad = inset.min((vis_len - pill_len).max(0) / 2);

    let min_vis_pos = vis_lo;
    let max_vis_pos = (vis_hi - pill_len).max(vis_lo);

    let preferred = if pane_start < area_start && pane_end <= area_end {
        // Peeking from the leading edge (left or top): anchor inside the visible trailing edge.
        vis_hi - pad - pill_len
    } else {
        // Fully inside, peeking from right/bottom, or spanning both edges: anchor inside the
        // visible leading edge with inset shrunk to fit the visible strip.
        vis_lo + pad
    };

    preferred.clamp(min_vis_pos, max_vis_pos).clamp(0, max_pos)
}

/// Computes the smart screen-space inset `(inset_x, inset_y)` from a pane's top-left corner so
/// jump keycaps stay inside the visible viewport even when an adjacent workspace peeks in from
/// the top, bottom, left, or right edge of Overview.
fn smart_overview_badge_inset(
    pane_screen: Rect,
    area: Rect,
    (pw, ph): (i32, i32),
    inset: i32,
) -> (i32, i32) {
    let x = smart_axis_inset(
        pane_screen.x,
        pane_screen.width,
        area.x,
        area.width,
        pw,
        inset,
    );
    let y = smart_axis_inset(
        pane_screen.y,
        pane_screen.height,
        area.y,
        area.height,
        ph,
        inset,
    );
    (x, y)
}

/// How large the workspaces are.
const ZOOM: f32 = 0.5;
/// The space between two of them, in percent of the display.
const GAP_PERCENT: i32 = 10;
/// Their round corners, and the ring around the focused window. In logical pixels on screen.
const CORNER: f32 = 10.0;
const RING: f32 = 3.0;
/// How much is left of the wallpaper behind the workspaces.
const DIM: f32 = 0.3;
/// The window goes at once, but its pictures have to stay until Windows has noticed.
const LEAVE_NS: u64 = 60_000_000;
/// How long a window takes to come in that has just opened.
const APPEAR_NS: u64 = 120_000_000;

/// A window in the overview.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Pane {
    pub window: WindowId,
    pub hwnd: isize,
    /// Its place on the display once that shows its workspace.
    pub place: Rect,
    /// It floats above all tiles, wherever Windows has it meanwhile.
    pub floats: bool,
}

/// A window that follows the pointer.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Held {
    pub pane: Pane,
    /// Where the pointer has taken hold of it, from its upper left corner in full size.
    pub grip: (i32, i32),
    /// Where the pointer is on the desktop.
    pub at: (i32, i32),
}

/// All workspaces of a display.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct Board {
    /// The room for windows there.
    pub area: Rect,
    /// The workspaces lie next to each other along this axis.
    pub axis: SplitAxis,
    /// The one that the display shows.
    pub active: usize,
    pub workspaces: Vec<Vec<Pane>>,
    pub focused: Option<WindowId>,
    /// It lies above all others, and on none of the workspaces. Every display has it, because
    /// it can lie across two of them.
    pub held: Option<Held>,
}

/// What lies at a point of the overview.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Hit {
    pub area: Rect,
    /// The point as a place on the display, once that shows the workspace.
    pub at: (i32, i32),
    pub workspace: Option<usize>,
    pub window: Option<WindowId>,
    /// Where the pointer is on that window, from its upper left corner in full size.
    pub grip: (i32, i32),
}

/// A window with the place where one sees it now, on the display of its workspace. That is
/// another one than in the end while it moves.
type Seen = (usize, Pane, Rect);

impl Board {
    /// From the beginning of one workspace to that of the next one.
    fn pitch(&self) -> i32 {
        let (from, to) = self.area.span(self.axis);
        (to - from) * (100 + GAP_PERCENT) / 100
    }

    /// Where a workspace begins. The first one begins at zero.
    fn origin(&self, workspace: usize) -> (i32, i32) {
        let along = self.pitch() * workspace as i32;
        match self.axis {
            SplitAxis::Horizontal => (along, 0),
            SplitAxis::Vertical => (0, along),
        }
    }

    /// How the workspaces have to lie so that the active one fills the display, or lies smaller
    /// in the middle of it.
    fn camera(&self, is_near: bool) -> Spot {
        let zoom = if is_near { 1.0 } else { ZOOM };
        let (x, y) = self.origin(self.active);
        let at = |origin: i32, length: i32| {
            // Whole pixels, so that nothing is blurred.
            ((length as f32 * (1.0 - zoom)) / 2.0 - origin as f32 * zoom).round()
        };
        Spot {
            x: at(x, self.area.width),
            y: at(y, self.area.height),
            across: zoom,
            down: zoom,
        }
    }

    /// Where a window of this `frame` lies among all workspaces.
    fn spot(&self, workspace: usize, place: Rect, frame: Rect) -> Spot {
        let (x, y) = self.origin(workspace);
        let stretch = |to: i32, from: i32| to as f32 / from.max(1) as f32;
        Spot {
            x: (place.x - self.area.x + x) as f32,
            y: (place.y - self.area.y + y) as f32,
            across: stretch(place.width, frame.width),
            down: stretch(place.height, frame.height),
        }
    }

    /// The other way round: the place on the display of what lies there.
    fn place_at(&self, workspace: usize, spot: Spot, frame: Rect) -> Rect {
        let (x, y) = self.origin(workspace);
        let whole = |px: f32| px.round() as i32;
        Rect {
            x: whole(spot.x) + self.area.x - x,
            y: whole(spot.y) + self.area.y - y,
            width: whole(frame.width as f32 * spot.across),
            height: whole(frame.height as f32 * spot.down),
        }
    }

    /// Where one sees this place of a workspace on the desktop once everything rests.
    #[cfg(test)]
    pub(crate) fn seen_at(&self, workspace: usize, (x, y): (i32, i32)) -> (i32, i32) {
        let (camera, origin) = (self.camera(false), self.origin(workspace));
        let at = |at: i32, area: i32, origin: i32, camera: f32| {
            area + ((at - area + origin) as f32 * ZOOM + camera).round() as i32
        };
        (
            at(x, self.area.x, origin.0, camera.x),
            at(y, self.area.y, origin.1, camera.y),
        )
    }

    /// Where a window lies on the display itself while it follows the pointer.
    fn held_spot(&self, held: Held, frame: Rect) -> Spot {
        let place = held.pane.place;
        let corner = |at: i32, area: i32, grip: i32| (at - area) as f32 - grip as f32 * ZOOM;
        Spot {
            x: corner(held.at.0, self.area.x, held.grip.0).round(),
            y: corner(held.at.1, self.area.y, held.grip.1).round(),
            across: place.width as f32 / frame.width.max(1) as f32 * ZOOM,
            down: place.height as f32 / frame.height.max(1) as f32 * ZOOM,
        }
    }

    /// What lies at a point, seen like this.
    fn hit(&self, camera: Spot, at: (i32, i32), panes: &[Seen]) -> Hit {
        let world = |at: i32, start: f32, scale: f32| ((at as f32 - start) / scale).round() as i32;
        let x = world(at.0, camera.x, camera.across);
        let y = world(at.1, camera.y, camera.down);
        let local = |workspace: usize| {
            let origin = self.origin(workspace);
            (x - origin.0 + self.area.x, y - origin.1 + self.area.y)
        };
        let mut from_front = panes.iter().rev();
        let pane = from_front.find(|(i, _, seen)| seen.contains(local(*i)));
        let below = (0..self.workspaces.len()).find(|&i| self.area.contains(local(i)));
        let workspace = pane.map(|(i, ..)| *i).or(below);
        let at = local(workspace.unwrap_or(self.active));
        let grip = pane.map_or((0, 0), |(_, pane, seen)| {
            let full = |px: i32, seen: i32, full: i32| {
                (i64::from(px) * i64::from(full) / i64::from(seen.max(1))) as i32
            };
            (
                full(at.0 - seen.x, seen.width, pane.place.width),
                full(at.1 - seen.y, seen.height, pane.place.height),
            )
        });
        Hit {
            area: self.area,
            at,
            workspace,
            window: pane
                .map(|(_, pane, _)| pane.window)
                .filter(|&w| w != NO_TILE),
            grip,
        }
    }
}

/// Where a visual lies, and how much larger than itself it is.
#[derive(Copy, Clone, PartialEq, Debug)]
struct Spot {
    x: f32,
    y: f32,
    across: f32,
    down: f32,
}

impl Spot {
    /// The place among the workspaces of something that lies there on the display.
    fn among_workspaces(self, camera: Self) -> Self {
        Self {
            x: (self.x - camera.x) / camera.across,
            y: (self.y - camera.y) / camera.down,
            across: self.across / camera.across,
            down: self.down / camera.down,
        }
    }

    /// The same for a visual that has got another size itself.
    fn with_frame(self, old: Rect, new: Rect) -> Self {
        Self {
            across: self.across * old.width as f32 / new.width.max(1) as f32,
            down: self.down * old.height as f32 / new.height.max(1) as f32,
            ..self
        }
    }

    fn between(self, to: Self, part: f32) -> Self {
        let mix = |from: f32, to: f32| from + (to - from) * part;
        Self {
            x: mix(self.x, to.x),
            y: mix(self.y, to.y),
            across: mix(self.across, to.across),
            down: mix(self.down, to.down),
        }
    }
}

/// How things move, all of them together.
#[derive(Copy, Clone)]
struct Motion {
    timing: SlideTiming,
    begin: Begin,
}

/// The same before one knows for which display.
#[derive(Copy, Clone)]
struct Start {
    timing: SlideTiming,
    begin_qpc: i64,
    is_fresh: bool,
}

impl Start {
    /// The first step on the display of this view.
    fn ahead_ns(&self, view: &View) -> u64 {
        view.ahead_ns.min(self.timing.duration_ns / 4)
    }

    fn of(&self, view: &View) -> Motion {
        let begin = if self.is_fresh {
            let ahead_ns = self.ahead_ns(view);
            Begin::FirstFrame { ahead_ns }
        } else {
            Begin::At(self.begin_qpc)
        };
        Motion {
            timing: self.timing,
            begin,
        }
    }
}

/// A motion that began with its first frame. Nobody has asked yet when that was.
pub(super) struct Unseen {
    first: FirstFrame,
    start: Start,
}

/// A visual on its way from one place to another.
struct Way {
    from: Spot,
    to: Spot,
    timing: Option<SlideTiming>,
}

impl Way {
    fn progress(&self, now_ns: u64) -> f32 {
        self.timing.map_or(1.0, |timing| {
            let passed = now_ns.saturating_sub(timing.start_ns) as f64;
            let part = passed / timing.duration_ns.max(1) as f64;
            timing.sample(part.min(1.0)) as f32
        })
    }

    fn now(&self, now_ns: u64) -> Spot {
        self.from.between(self.to, self.progress(now_ns))
    }

    fn is_over(&self, now_ns: u64) -> bool {
        let ends_ns = |t: SlideTiming| t.start_ns.saturating_add(t.duration_ns);
        self.timing.is_none_or(|timing| now_ns >= ends_ns(timing))
    }

    /// Puts a visual there.
    fn rest(dev: &SharedCompositorDevice, visual: &IDCompositionVisual2, at: Spot) -> Result<Self> {
        let place = Place::new(&dev.dcomp, visual)?;
        place.set(Axis::X, &Glide::rest(at.x), &Glide::rest(at.across))?;
        place.set(Axis::Y, &Glide::rest(at.y), &Glide::rest(at.down))?;
        Ok(Self {
            from: at,
            to: at,
            timing: None,
        })
    }

    /// Sends the visual on from where it is.
    fn send(
        &mut self,
        dev: &SharedCompositorDevice,
        visual: &IDCompositionVisual2,
        to: Spot,
        motion: Motion,
    ) -> Result<()> {
        let from = self.now(motion.timing.start_ns);
        *self = Self::rest(dev, visual, from)?;
        let place = Place::new(&dev.dcomp, visual)?;
        let glide =
            |from, to| Glide::new(&dev.dcomp, Some((motion.timing, motion.begin)), (from, to));
        for (axis, at, stretch) in [
            (Axis::X, (from.x, to.x), (from.across, to.across)),
            (Axis::Y, (from.y, to.y), (from.down, to.down)),
        ] {
            // Until the curve begins, one sees what was there before it.
            place.set(axis, &Glide::rest(at.0), &Glide::rest(stretch.0))?;
            place.set(axis, &glide(at.0, at.1)?, &glide(stretch.0, stretch.1)?)?;
        }
        (self.to, self.timing) = (to, Some(motion.timing));
        Ok(())
    }
}

/// A rectangle of one color.
fn colored(
    dev: &SharedCompositorDevice,
    bgra: [u8; 4],
    size: (i32, i32),
) -> Result<IDCompositionVisual2> {
    unsafe {
        let color =
            dev.dcomp
                .CreateSurface(1, 1, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_IGNORE)?;
        fill_1x1_surface(&dev.gpu, &color, bgra)?;
        let stretch = dev.dcomp.CreateScaleTransform()?;
        stretch.SetScaleX2(size.0 as f32)?;
        stretch.SetScaleY2(size.1 as f32)?;
        let visual = dev.dcomp.CreateVisual()?;
        visual.SetContent(&color)?;
        visual.SetTransform(&stretch)?;
        visual
            .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
        Ok(visual)
    }
}

fn round_clip(
    dev: &SharedCompositorDevice,
    (width, height): (i32, i32),
    radius: &Glide,
) -> Result<IDCompositionRectangleClip> {
    unsafe {
        let clip = dev.dcomp.CreateRectangleClip()?;
        clip.SetLeft2(0.0)?;
        clip.SetTop2(0.0)?;
        clip.SetRight2(width as f32)?;
        clip.SetBottom2(height as f32)?;
        match &radius.curve {
            Some(curve) => {
                clip.SetTopLeftRadiusX(curve)?;
                clip.SetTopLeftRadiusY(curve)?;
                clip.SetTopRightRadiusX(curve)?;
                clip.SetTopRightRadiusY(curve)?;
                clip.SetBottomLeftRadiusX(curve)?;
                clip.SetBottomLeftRadiusY(curve)?;
                clip.SetBottomRightRadiusX(curve)?;
                clip.SetBottomRightRadiusY(curve)?;
            }
            None => {
                clip.SetTopLeftRadiusX2(radius.end)?;
                clip.SetTopLeftRadiusY2(radius.end)?;
                clip.SetTopRightRadiusX2(radius.end)?;
                clip.SetTopRightRadiusY2(radius.end)?;
                clip.SetBottomLeftRadiusX2(radius.end)?;
                clip.SetBottomLeftRadiusY2(radius.end)?;
                clip.SetBottomRightRadiusX2(radius.end)?;
                clip.SetBottomRightRadiusY2(radius.end)?;
            }
        }
        Ok(clip)
    }
}

/// The desktop of one workspace.
struct Card {
    visual: IDCompositionVisual2,
    _wallpaper: Option<SharedThumbHandle>,
}

/// A window with its picture.
struct Shown {
    pane: Pane,
    workspace: usize,
    has_focus: bool,
    is_held: bool,
    /// The window as it was when the picture was made.
    frame: Rect,
    way: Way,
    holder: IDCompositionVisual2,
    node: WindowNode,
    badge: Option<OverviewBadge>,
}

/// Marks the window that has the focus.
struct Ring {
    around: isize,
    size: (i32, i32),
    bgra: [u8; 4],
    visual: IDCompositionVisual2,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum Phase {
    Open,
    /// Everything comes back to its size.
    Zooms,
    /// It looks like the display below it, except for a few pixels.
    Fades {
        until_ns: u64,
    },
    Gone {
        until_ns: u64,
    },
}

pub(super) struct View {
    board: Board,
    place: Rect,
    phase: Phase,
    /// Somebody sees it already.
    is_up: bool,
    /// Near at first, so that it looks like the display.
    is_near: bool,
    /// The first step of a motion is so long.
    ahead_ns: u64,
    camera: Way,
    cards: Vec<Card>,
    panes: Vec<Shown>,
    ring: Option<Ring>,
    world: IDCompositionVisual2,
    cards_layer: IDCompositionVisual2,
    panes_layer: IDCompositionVisual2,
    /// Above the workspaces, and does not move with them.
    held_layer: IDCompositionVisual2,
    root: IDCompositionVisual2,
    _wallpaper: Option<SharedThumbHandle>,
    target: IDCompositionTarget,
    window: OverviewWindow,
}

impl Drop for View {
    fn drop(&mut self) {
        self.window.hide();
        let _ = unsafe { self.target.SetRoot(None) };
    }
}

/// What a view needs to draw windows.
struct Tools<'a> {
    dev: &'a SharedCompositorDevice,
    known: &'a mut EdgeFills,
    skins: &'a mut FrameSkins,
    config: &'a HybridCompositorConfig,
    scale: SnapshotScale,
    foreground: isize,
}

impl View {
    fn new(dev: &SharedCompositorDevice, board: &Board, stage: &MonitorStage) -> Result<Self> {
        let place = stage.place;
        let window = OverviewWindow::new(place)?;
        let hwnd = HWND(window.raw_handle() as *mut _);
        let visual = || unsafe { dev.dcomp.CreateVisual() };
        let (root, world, held_layer) = (visual()?, visual()?, visual()?);
        let (cards_layer, panes_layer) = (visual()?, visual()?);
        // Everything lies as if the window began where the room for windows does.
        let (x, y) = (board.area.x - place.x, board.area.y - place.y);
        let behind = visual()?;
        let floor = colored(dev, [0, 0, 0, 255], (place.width, place.height))?;
        let wallpaper = stage::desktop_window()
            .and_then(|source| MonitorStage::register_wallpaper(dev, hwnd, source, place));
        let target = unsafe {
            root.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
            root.SetOffsetX2(x as f32)?;
            root.SetOffsetY2(y as f32)?;
            behind.SetOffsetX2(-x as f32)?;
            behind.SetOffsetY2(-y as f32)?;
            behind.AddVisual(&floor, false, None)?;
            if let Some((picture, _)) = &wallpaper {
                let dim = dev.dcomp.CreateEffectGroup()?;
                dim.SetOpacity2(DIM)?;
                picture.SetEffect(&dim)?;
                behind.AddVisual(picture, false, None)?;
            }
            root.AddVisual(&behind, false, None)?;
            root.AddVisual(&world, false, None)?;
            root.AddVisual(&held_layer, false, None)?;
            world.AddVisual(&cards_layer, false, None)?;
            world.AddVisual(&panes_layer, false, None)?;
            let target = dev.dcomp.CreateTargetForHwnd(hwnd, true)?;
            target.SetRoot(&root)?;
            target
        };
        Ok(Self {
            board: Board {
                workspaces: Vec::new(),
                ..board.clone()
            },
            place,
            phase: Phase::Open,
            is_up: false,
            is_near: true,
            ahead_ns: lead_ns(stage.refresh_hz) / 2,
            camera: Way::rest(dev, &world, board.camera(true))?,
            cards: Vec::new(),
            panes: Vec::new(),
            ring: None,
            world,
            cards_layer,
            panes_layer,
            held_layer,
            root,
            _wallpaper: wallpaper.map(|(_, thumb)| thumb),
            target,
            window,
        })
    }

    fn corner(&self, scale: SnapshotScale) -> f32 {
        CORNER * scale.dpi_x as f32 / 96.0 / ZOOM
    }

    /// One desktop for each workspace.
    fn deal(&mut self, dev: &SharedCompositorDevice, scale: SnapshotScale) -> Result<()> {
        let (area, count) = (self.board.area, self.board.workspaces.len());
        for card in self.cards.drain(count.min(self.cards.len())..) {
            unsafe { self.cards_layer.RemoveVisual(&card.visual)? };
        }
        let hwnd = HWND(self.window.raw_handle() as *mut _);
        let radius = if self.is_near {
            0.0
        } else {
            self.corner(scale)
        };
        while self.cards.len() < count {
            let visual = unsafe { dev.dcomp.CreateVisual()? };
            let floor = colored(dev, [0, 0, 0, 255], (area.width, area.height))?;
            let wallpaper = stage::desktop_window()
                .and_then(|source| MonitorStage::register_wallpaper(dev, hwnd, source, area));
            let clip = round_clip(dev, (area.width, area.height), &Glide::rest(radius))?;
            unsafe {
                visual.AddVisual(&floor, false, None)?;
                if let Some((picture, _)) = &wallpaper {
                    visual.AddVisual(picture, false, None)?;
                }
                visual.SetClip(&clip)?;
                self.cards_layer.AddVisual(&visual, false, None)?;
            }
            self.cards.push(Card {
                visual,
                _wallpaper: wallpaper.map(|(_, thumb)| thumb),
            });
        }
        for (i, card) in self.cards.iter().enumerate() {
            let (x, y) = self.board.origin(i);
            unsafe {
                card.visual.SetOffsetX2(x as f32)?;
                card.visual.SetOffsetY2(y as f32)?;
            }
        }
        Ok(())
    }

    /// Makes the corners round while everything gets smaller, and the other way round.
    fn round_cards(
        &self,
        dev: &SharedCompositorDevice,
        scale: SnapshotScale,
        motion: Motion,
    ) -> Result<()> {
        let full = self.corner(scale);
        let ends = if self.is_near {
            (full, 0.0)
        } else {
            (0.0, full)
        };
        let radius = Glide::new(&dev.dcomp, Some((motion.timing, motion.begin)), ends)?;
        let area = self.board.area;
        for card in &self.cards {
            let clip = round_clip(dev, (area.width, area.height), &radius)?;
            unsafe { card.visual.SetClip(&clip)? };
        }
        Ok(())
    }

    /// All windows of the workspaces, and what else one sees on the display, like a dialog. The
    /// lowest come first.
    fn wanted(
        &self,
        board: &Board,
        order: &WindowOrder,
        own: &[isize],
        dpi: u32,
    ) -> Vec<(usize, Pane)> {
        let mut wanted: Vec<_> = board
            .workspaces
            .iter()
            .enumerate()
            .flat_map(|(i, panes)| panes.iter().map(move |&pane| (i, pane)))
            .collect();
        let held = board.held.map(|held| (board.active, held.pane));
        let tiles: Vec<_> = wanted.iter().copied().chain(held).collect();
        let find = |hwnd: isize| tiles.iter().find(|(_, pane)| pane.hwnd == hwnd);
        let least = super::others::LEAST_LOGICAL_PX * dpi as i32 / 96;
        let below = order.below(self.window.raw_handle());
        let lowest = below.iter().rposition(|&hwnd| find(hwnd).is_some());
        // What lies behind all tiles stays there, also while the workspaces move.
        let mut behind = Vec::new();
        // Those behind the tiles that nobody can see through.
        let mut covers = Vec::new();
        for (depth, &hwnd) in below.iter().enumerate() {
            if let Some((i, pane)) = find(hwnd) {
                let is_held = board.held.is_some_and(|held| held.pane == *pane);
                if *i == board.active && !is_held && Win32Backend::is_opaque(hwnd) {
                    covers.push(pane.place);
                }
                continue;
            }
            if own.contains(&hwnd)
                || !Win32Backend::is_shown(hwnd)
                || Win32Backend::is_decoration(hwnd)
            {
                continue;
            }
            let Some(frame) = Win32Backend::new().extended_frame_bounds(hwnd) else {
                continue;
            };
            if frame.width.min(frame.height) < least {
                continue;
            }
            // A dialog keeps its place next to the window of its app.
            if let Some((i, app)) = find(Win32Backend::root_owner(hwnd))
                && let Some(from) = Win32Backend::new().extended_frame_bounds(app.hwnd)
            {
                let place = Rect {
                    x: frame.x + app.place.x - from.x,
                    y: frame.y + app.place.y - from.y,
                    ..frame
                };
                wanted.push((
                    *i,
                    Pane {
                        hwnd,
                        place,
                        ..*app
                    },
                ));
                continue;
            }
            let is_open = intersect_rect(frame, self.place)
                .is_some_and(|part| !is_covered_by(part, covers.iter().copied()));
            if !is_open
                || Win32Backend::is_cloaked(hwnd)
                || !Win32Backend::draws_on(hwnd, self.place)
            {
                continue;
            }
            if Win32Backend::is_opaque(hwnd) {
                covers.push(frame);
            }
            let other = Pane {
                window: NO_TILE,
                hwnd,
                place: frame,
                floats: false,
            };
            if lowest.is_none_or(|lowest| lowest < depth) {
                behind.insert(0, (board.active, other));
            } else {
                wanted.push((board.active, other));
            }
        }
        order.sort(&mut wanted, |(_, pane)| pane.hwnd);
        wanted.sort_by_key(|&(i, pane)| (i, pane.floats));
        wanted.splice(0..0, behind);
        wanted.extend(held);
        wanted
    }

    /// Whether every picture still looks like its window.
    fn is_right(&self, board: &Board, wanted: &[(usize, Pane)]) -> bool {
        let backend = Win32Backend::new();
        let is_same = |(shown, (i, pane)): (&Shown, &(usize, Pane))| {
            shown.pane == *pane
                && shown.workspace == *i
                && shown.has_focus == (board.focused == Some(pane.window))
                && backend.extended_frame_bounds(pane.hwnd).map(size) == Some(size(shown.frame))
        };
        self.board == *board
            && self.panes.len() == wanted.len()
            && self.panes.iter().zip(wanted).all(is_same)
    }

    fn ring_matches(&self, config: &HybridCompositorConfig, known: &EdgeFills) -> bool {
        let focused = self
            .panes
            .iter()
            .find(|s| s.has_focus && Win32Backend::root_owner(s.pane.hwnd) == s.pane.hwnd);
        let expected = focused.and_then(|s| {
            let bgra = if known.is_stacked(s.pane.window) {
                config.stacked_focused_border_bgra
            } else {
                config.focused_border_bgra
            };
            (bgra[3] > 0).then_some((s.pane.hwnd, bgra))
        });
        self.ring.as_ref().map(|r| (r.around, r.bgra)) == expected
    }

    fn ways(&mut self) -> impl Iterator<Item = &mut Way> {
        let panes = self.panes.iter_mut().map(|shown| &mut shown.way);
        panes.chain([&mut self.camera])
    }

    /// Sets the clocks of everything that was to begin at the `expected` time.
    fn have_begun(&mut self, expected_ns: u64, start_ns: u64) {
        let timings = self.ways().filter_map(|way| way.timing.as_mut());
        for timing in timings.filter(|timing| timing.start_ns == expected_ns) {
            timing.start_ns = start_ns;
        }
    }

    /// Brings everything to where it belongs now. Returns what has to stay until Windows has
    /// got that.
    fn follow(
        &mut self,
        board: &Board,
        wanted: Vec<(usize, Pane)>,
        tools: &mut Tools,
        motion: Motion,
        badges: &HashMap<WindowId, OverviewBadgeSpec>,
        origin: Instant,
    ) -> Result<Vec<Shown>> {
        let before = std::mem::replace(&mut self.board, board.clone());
        self.deal(tools.dev, tools.scale)?;
        if (before.active, before.axis) != (board.active, board.axis) {
            let to = board.camera(self.is_near);
            self.camera.send(tools.dev, &self.world, to, motion)?;
        }
        let mut known = std::mem::take(&mut self.panes);
        for (workspace, pane) in wanted {
            let has_focus = board.focused == Some(pane.window);
            let shown = known.iter().position(|s| s.pane.hwnd == pane.hwnd);
            let shown = shown.map(|i| known.swap_remove(i));
            if let Ok(shown) = self.show(shown, workspace, pane, has_focus, tools, motion) {
                self.panes.push(shown);
            }
        }
        unsafe {
            self.panes_layer.RemoveAllVisuals()?;
            self.held_layer.RemoveAllVisuals()?;
            for shown in &self.panes {
                let layer = if shown.is_held {
                    &self.held_layer
                } else {
                    &self.panes_layer
                };
                layer.AddVisual(&shown.holder, false, None)?;
            }
        }
        self.mark_focus(tools)?;
        let _ = self.sync_badges(tools.dev, tools.scale.dpi_x, badges, origin, Some(motion));
        Ok(known)
    }

    fn show(
        &self,
        shown: Option<Shown>,
        workspace: usize,
        pane: Pane,
        has_focus: bool,
        tools: &mut Tools,
        motion: Motion,
    ) -> Result<Shown> {
        let dev = tools.dev;
        let frame = Win32Backend::new()
            .extended_frame_bounds(pane.hwnd)
            .ok_or(E_FAIL)?;
        let held = self.board.held.filter(|h| h.pane.hwnd == pane.hwnd);
        let to = match held {
            Some(held) => self.board.held_spot(held, frame),
            None => self.board.spot(workspace, pane.place, frame),
        };
        let (mut shown, is_new) = match shown {
            Some(shown) => (shown, false),
            None => {
                let holder = unsafe { dev.dcomp.CreateVisual()? };
                let shown = Shown {
                    pane,
                    workspace,
                    has_focus,
                    is_held: held.is_some(),
                    frame,
                    way: Way::rest(dev, &holder, to)?,
                    holder,
                    node: WindowNode::new(pane.window, &dev.gpu, &dev.dcomp)?,
                    badge: None,
                };
                (shown, true)
            }
        };
        if is_new || shown.has_focus != has_focus || size(shown.frame) != size(frame) {
            self.draw(&mut shown, pane, frame, has_focus, tools)?;
        }
        if is_new && self.is_up {
            // In the first frame, Windows has no picture of it yet.
            let fade = Fade {
                begin: motion.begin,
                wait_ns: 0,
                duration_ns: APPEAR_NS,
            };
            let effect = win_sched::opacity_ease(&dev.dcomp, fade, (0.0, 1.0))?;
            unsafe { shown.holder.SetEffect(&effect)? };
        }
        if size(shown.frame) != size(frame) {
            // Its picture has another size at once. It gets there from the one that one sees.
            let now = shown
                .way
                .now(motion.timing.start_ns)
                .with_frame(shown.frame, frame);
            shown.way = Way::rest(dev, &shown.holder, now)?;
        }
        if held.is_some() {
            shown.way = Way::rest(dev, &shown.holder, to)?;
        } else if shown.is_held {
            // It goes on from where the pointer has let it go.
            let camera = self.camera.now(motion.timing.start_ns);
            let now = shown.way.to.among_workspaces(camera);
            shown.way = Way::rest(dev, &shown.holder, now)?;
        }
        shown.is_held = held.is_some();
        if shown.way.to != to {
            shown.way.send(dev, &shown.holder, to, motion)?;
        }
        (shown.pane, shown.workspace) = (pane, workspace);
        (shown.has_focus, shown.frame) = (has_focus, frame);
        Ok(shown)
    }

    fn draw(
        &self,
        shown: &mut Shown,
        pane: Pane,
        frame: Rect,
        has_focus: bool,
        tools: &mut Tools,
    ) -> Result<()> {
        // It lies at the beginning of its holder, and that moves.
        let own = Rect::new(0, 0, frame.width, frame.height);
        let (at, scale) = ((tools.scale, self.board.area), tools.scale);
        let rects = [pane.place; 2];
        let look = if pane.window == NO_TILE || Win32Backend::root_owner(pane.hwnd) != pane.hwnd {
            let active = tools.foreground == pane.hwnd;
            look_of_other(tools.known, tools.config, at, pane.hwnd, rects, active)
        } else {
            let window = (pane.window, Some(pane.hwnd), rects);
            frame_look(tools.known, tools.config, at, window, has_focus)
        };
        let node = &mut shown.node;
        node.window = pane.window;
        node.hwnd = pane.hwnd;
        node.pid = Win32Backend::current_pid(pane.hwnd).ok_or(E_FAIL)?;
        let around = Surroundings {
            overlay: self.window.raw_handle(),
            layer: &shown.holder,
            area: own,
            dpi: scale.dpi_x,
        };
        let rest = Pose::opaque(own);
        unsafe { shown.holder.RemoveAllVisuals()? };
        show_live(
            tools.dev,
            &around,
            node,
            (tools.skins, look),
            (rest, rest),
            frame,
        )?;
        node.show_frame_around(&tools.dev.dcomp, 0)
    }

    /// Puts the ring around the focused window.
    fn mark_focus(&mut self, tools: &Tools) -> Result<()> {
        let focused = self
            .panes
            .iter()
            .find(|s| s.has_focus && Win32Backend::root_owner(s.pane.hwnd) == s.pane.hwnd);
        let wanted = focused.map(|s| {
            let bgra = if tools.known.is_stacked(s.pane.window) {
                tools.config.stacked_focused_border_bgra
            } else {
                tools.config.focused_border_bgra
            };
            (s.pane.hwnd, size(s.frame), bgra)
        });
        if let Some(ring) = &self.ring {
            if wanted.is_some_and(|(around, size, bgra)| {
                bgra[3] > 0 && (around, size, bgra) == (ring.around, ring.size, ring.bgra)
            }) && focused.is_some_and(|s| unsafe {
                // Another picture of the window has taken it away.
                s.holder.RemoveVisual(&ring.visual).is_ok()
                    && s.holder.AddVisual(&ring.visual, true, None).is_ok()
            }) {
                return Ok(());
            }
            let old = self.panes.iter().find(|s| s.pane.hwnd == ring.around);
            if let Some(old) = old {
                let _ = unsafe { old.holder.RemoveVisual(&ring.visual) };
            }
        }
        self.ring = None;
        let (Some(focused), Some((around, size, ring_bgra))) = (focused, wanted) else {
            return Ok(());
        };
        if ring_bgra[3] == 0 {
            return Ok(());
        }
        let dev = tools.dev;
        let logical = tools.scale.dpi_x as f32 / 96.0 / ZOOM;
        let width = (RING * logical).round() as i32;
        let whole = (size.0 + 2 * width, size.1 + 2 * width);
        let corner = if tools.config.rounded_corners {
            8.0 * logical * ZOOM + width as f32
        } else {
            0.0
        };
        let visual = unsafe { dev.dcomp.CreateVisual()? };
        let color = colored(dev, ring_bgra, whole)?;
        let clip = round_clip(dev, whole, &Glide::rest(corner))?;
        unsafe {
            visual.SetOffsetX2(-width as f32)?;
            visual.SetOffsetY2(-width as f32)?;
            visual.AddVisual(&color, false, None)?;
            visual.SetClip(&clip)?;
            if self.is_near {
                let hidden = dev.dcomp.CreateEffectGroup()?;
                hidden.SetOpacity2(0.0)?;
                visual.SetEffect(&hidden)?;
            }
            focused.holder.AddVisual(&visual, true, None)?;
        }
        self.ring = Some(Ring {
            around,
            size,
            bgra: ring_bgra,
            visual,
        });
        Ok(())
    }

    /// Mounts or updates GPU-composited EasyMotion jump badges directly inside each `Shown.holder`
    /// so every keycap stays rigidly locked to its window tile at native GPU vsync, using smart
    /// edge-aware corner placement so workspaces peeking from top/bottom/left/right always show
    /// their keycap inside the visible viewport.
    fn sync_badges(
        &mut self,
        dev: &SharedCompositorDevice,
        dpi: u32,
        badges: &HashMap<WindowId, OverviewBadgeSpec>,
        origin: Instant,
        motion: Option<Motion>,
    ) -> Result<()> {
        let inset_default = ((12.0 * (dpi.max(96) as f32)) / 96.0).round() as i32;
        let now_ns = origin.elapsed().as_nanos() as u64;
        let rest_camera = self.board.camera(false);
        let area = self.board.area;
        let glide_motion = motion.map(|m| (m.timing, m.begin));

        for shown in &mut self.panes {
            let eligible = shown.pane.window != NO_TILE
                && !shown.is_held
                && Win32Backend::root_owner(shown.pane.hwnd) == shown.pane.hwnd;
            let wanted = eligible.then(|| badges.get(&shown.pane.window)).flatten();
            let Some(spec) = wanted else {
                if let Some(old) = shown.badge.take() {
                    let _ = unsafe { shown.holder.RemoveVisual(&old.visual) };
                }
                continue;
            };

            let sx = (shown.way.to.across * ZOOM).max(0.05);
            let sy = (shown.way.to.down * ZOOM).max(0.05);
            let inv_sx = 1.0 / sx;
            let inv_sy = 1.0 / sy;
            let scale_key = (
                (sx * 1000.0).round() as i32,
                (sy * 1000.0).round() as i32,
                shown.frame.width,
                shown.frame.height,
            );

            // Compute this pane's resting screen rect at the active Overview camera so peeking
            // workspaces above/left of the viewport automatically anchor to their visible edge.
            let ws_origin = self.board.origin(shown.workspace);
            let pane_screen = Rect::new(
                area.x
                    + ((shown.pane.place.x - area.x + ws_origin.0) as f32 * rest_camera.across
                        + rest_camera.x)
                        .round() as i32,
                area.y
                    + ((shown.pane.place.y - area.y + ws_origin.1) as f32 * rest_camera.down
                        + rest_camera.y)
                        .round() as i32,
                (shown.frame.width as f32 * sx).round().max(1.0) as i32,
                (shown.frame.height as f32 * sy).round().max(1.0) as i32,
            );

            if let Some(existing) = &mut shown.badge
                && existing.spec == *spec
                && existing.dpi == dpi
                && existing.scale_key == scale_key
            {
                let (ix, iy) = smart_overview_badge_inset(
                    pane_screen,
                    area,
                    existing.pill_size,
                    inset_default,
                );
                let new_off = (
                    (ix - existing.pill_pad.0) as f32 * inv_sx,
                    (iy - existing.pill_pad.1) as f32 * inv_sy,
                );
                if (existing.offset.0 - new_off.0).abs() > 0.5
                    || (existing.offset.1 - new_off.1).abs() > 0.5
                {
                    let place = Place::new(&dev.dcomp, &existing.visual)?;
                    let gx = Glide::new(&dev.dcomp, glide_motion, (existing.offset.0, new_off.0))?;
                    let gy = Glide::new(&dev.dcomp, glide_motion, (existing.offset.1, new_off.1))?;
                    place.set(Axis::X, &gx, &Glide::rest(inv_sx))?;
                    place.set(Axis::Y, &gy, &Glide::rest(inv_sy))?;
                    existing.offset = new_off;
                }
                // Keep badge on top of the window visual even after `draw()` rebuilds holder children.
                let _ = unsafe { shown.holder.RemoveVisual(&existing.visual) };
                let _ = unsafe { shown.holder.AddVisual(&existing.visual, false, None) };
                continue;
            }

            let prev_offset = shown.badge.as_ref().map(|b| b.offset);
            if let Some(old) = shown.badge.take() {
                let _ = unsafe { shown.holder.RemoveVisual(&old.visual) };
            }

            let sprite = paint_jump_badge(
                &spec.label,
                spec.matched_len,
                spec.dimmed,
                dpi,
                spec.accent,
                spec.dark_theme,
                true,
            );
            if sprite.width <= 0 || sprite.height <= 0 || sprite.bgra.is_empty() {
                continue;
            }
            let surface = unsafe {
                dev.dcomp.CreateSurface(
                    sprite.width as u32,
                    sprite.height as u32,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            super::switcher::upload_bgra_surface(
                &dev.gpu,
                &surface,
                sprite.width as u32,
                sprite.height as u32,
                &sprite.bgra,
            )?;

            let pill_size = (sprite.pill.width, sprite.pill.height);
            let pill_pad = (sprite.pill.x, sprite.pill.y);
            let (ix, iy) = smart_overview_badge_inset(pane_screen, area, pill_size, inset_default);
            let off_x = (ix - pill_pad.0) as f32 * inv_sx;
            let off_y = (iy - pill_pad.1) as f32 * inv_sy;

            let visual = unsafe { dev.dcomp.CreateVisual()? };
            let place = Place::new(&dev.dcomp, &visual)?;
            let from_off = prev_offset.unwrap_or((off_x, off_y));
            let gx = Glide::new(&dev.dcomp, glide_motion, (from_off.0, off_x))?;
            let gy = Glide::new(&dev.dcomp, glide_motion, (from_off.1, off_y))?;
            place.set(Axis::X, &gx, &Glide::rest(inv_sx))?;
            place.set(Axis::Y, &gy, &Glide::rest(inv_sy))?;
            unsafe {
                visual.SetContent(&surface)?;
                visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                if prev_offset.is_none()
                    && !self.is_near
                    && let Ok(begin) = win_sched::begin_qpc_at(&dev.dcomp, origin, now_ns)
                    && let Ok(fade) = win_sched::opacity_ease(
                        &dev.dcomp,
                        Fade::at(begin, BADGE_FADE_NS),
                        (0.0, 1.0),
                    )
                {
                    let _ = visual.SetEffect(&fade);
                }
                shown.holder.AddVisual(&visual, false, None)?;
            }
            shown.badge = Some(OverviewBadge {
                spec: spec.clone(),
                dpi,
                scale_key,
                pill_size,
                pill_pad,
                offset: (off_x, off_y),
                visual,
                _surface: surface,
            });
        }
        Ok(())
    }

    /// Moves away from the workspaces, or back to the one that the display shows.
    fn zoom(&mut self, is_near: bool, tools: &Tools, motion: Motion) -> Result<()> {
        self.is_near = is_near;
        self.phase = if is_near { Phase::Zooms } else { Phase::Open };
        self.window.hear(!is_near);
        let to = self.board.camera(is_near);
        self.camera.send(tools.dev, &self.world, to, motion)?;
        self.round_cards(tools.dev, tools.scale, motion)?;
        let dcomp = &tools.dev.dcomp;
        if let Some(ring) = &self.ring {
            let fade = Fade {
                begin: motion.begin,
                wait_ns: 0,
                duration_ns: motion.timing.duration_ns,
            };
            let ends = if is_near { (1.0, 0.0) } else { (0.0, 1.0) };
            let effect = win_sched::opacity_ease(dcomp, fade, ends)?;
            unsafe { ring.visual.SetEffect(&effect)? };
        }
        if is_near {
            let fade = Fade {
                begin: motion.begin,
                wait_ns: 0,
                duration_ns: (motion.timing.duration_ns / 2).max(1),
            };
            for shown in &self.panes {
                if let Some(badge) = &shown.badge
                    && let Ok(effect) = win_sched::opacity_ease(dcomp, fade, (1.0, 0.0))
                {
                    let _ = unsafe { badge.visual.SetEffect(&effect) };
                }
            }
        }
        unsafe { self.root.SetEffect(None) }
    }

    /// Returns false once nobody sees it any more, and it can go.
    fn tick(&mut self, dev: &SharedCompositorDevice, origin: Instant, now_ns: u64) -> bool {
        match self.phase {
            Phase::Zooms if self.camera.is_over(now_ns) => {
                let faded = win_sched::begin_qpc_at(&dev.dcomp, origin, now_ns)
                    .and_then(|begin| {
                        let fade = Fade::at(begin, FADE_NS);
                        win_sched::opacity_ease(&dev.dcomp, fade, (1.0, 0.0))
                    })
                    .and_then(|fade| unsafe { self.root.SetEffect(&fade) })
                    .and_then(|()| unsafe { dev.dcomp.Commit() });
                let wait_ns = if faded.is_ok() { FADE_NS } else { 0 };
                self.phase = Phase::Fades {
                    until_ns: now_ns.saturating_add(wait_ns),
                };
            }
            Phase::Fades { until_ns } if now_ns >= until_ns => {
                self.window.hide();
                self.phase = Phase::Gone {
                    until_ns: now_ns.saturating_add(LEAVE_NS),
                };
            }
            Phase::Gone { until_ns } => return now_ns < until_ns,
            _ => {}
        }
        true
    }
}

const fn size(rect: Rect) -> (i32, i32) {
    (rect.width, rect.height)
}

impl HybridCompositor {
    /// Shows all workspaces of every display. Returns false if that is not possible.
    pub fn open_overview(&mut self, boards: &[Board], duration_ns: u64) -> bool {
        if self
            .views
            .iter()
            .any(|v| matches!(v.phase, Phase::Zooms | Phase::Open))
        {
            // It was about to go.
            self.zoom_overview(false, duration_ns);
            return true;
        }
        self.views.clear();
        for board in boards {
            let Some(stage) = self.stages.iter().find(|s| s.area == board.area) else {
                continue;
            };
            match View::new(&self.dev, board, stage) {
                Ok(view) => self.views.push(view),
                Err(err) => eprintln!("MotionWM cannot show the workspaces: {err}"),
            }
        }
        self.follow_overview(boards, duration_ns);
        // New pictures are empty in their first frame.
        let is_there = unsafe { self.dev.dcomp.Commit() }.is_ok()
            && unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_ok();
        // On a display without it, one would type into an app that hears nothing.
        if !is_there || self.views.is_empty() || self.views.len() < boards.len() {
            self.views.clear();
            return false;
        }
        for view in &mut self.views {
            view.window.show();
            view.is_up = true;
        }
        self.zoom_overview(false, duration_ns);
        true
    }

    /// Goes back to the workspaces that the displays show.
    pub fn close_overview(&mut self, duration_ns: u64) {
        self.zoom_overview(true, duration_ns);
    }

    fn zoom_overview(&mut self, is_near: bool, duration_ns: u64) {
        let motion = self.overview_motion(duration_ns);
        let mut failed = motion.is_none();
        for view in &mut self.views {
            let Some(stage) = self.stages.iter().find(|s| s.area == view.board.area) else {
                continue;
            };
            let Some(motion) = motion.map(|start| start.of(view)) else {
                continue;
            };
            let tools = Tools {
                dev: &self.dev,
                known: &mut self.edge_fills,
                skins: &mut self.frame_skins,
                config: &self.config,
                scale: stage.scale,
                foreground: 0,
            };
            failed |= view.zoom(is_near, &tools, motion).is_err();
        }
        failed |= self.commit_overview(motion).is_err();
        if failed && is_near {
            self.drop_overview();
        }
    }

    /// Everything that moves next begins together. If nothing moves yet, that is with the first
    /// frame that shows it, however long that takes. So the first step is always the same.
    fn overview_motion(&mut self, duration_ns: u64) -> Option<Start> {
        self.learn_overview_start(true);
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let start_ns = win_sched::next_start_ns(&self.dev.dcomp, self.origin).unwrap_or(now_ns);
        let begin_qpc = win_sched::begin_qpc_at(&self.dev.dcomp, self.origin, start_ns).ok()?;
        let mut ways = self.views.iter_mut().flat_map(View::ways);
        let rests = ways.all(|way| way.is_over(now_ns));
        Some(Start {
            timing: SlideTiming::new(start_ns, duration_ns.max(1), Easing::Hyprland),
            begin_qpc,
            is_fresh: rests && FirstFrame::last_begun().is_some(),
        })
    }

    /// Hands in what has changed.
    fn commit_overview(&mut self, start: Option<Start>) -> Result<()> {
        let dcomp = &self.dev.dcomp;
        let begins = |start: &Start| {
            let start_ns = Some(start.timing.start_ns);
            let mut ways = self.views.iter_mut().flat_map(View::ways);
            start.is_fresh && ways.any(|way| way.timing.map(|t| t.start_ns) == start_ns)
        };
        let Some(start) = start.filter(begins) else {
            return unsafe { dcomp.Commit() };
        };
        let first = FirstFrame::of_commit(dcomp)?;
        self.unseen_views = first.map(|first| Unseen { first, start });
        Ok(())
    }

    /// Sets the clocks of a motion that has begun with its first frame. Otherwise it would not
    /// turn around from where one sees it.
    fn learn_overview_start(&mut self, waits: bool) {
        let Some(unseen) = self.unseen_views.take() else {
            return;
        };
        let shown_qpc = unseen.first.shows_qpc().or_else(|| {
            let has_begun = waits && unsafe { self.dev.dcomp.WaitForCommitCompletion() }.is_ok();
            unseen.first.shows_qpc().filter(|_| has_begun)
        });
        let Some(shown_qpc) = shown_qpc else {
            // If Windows does not tell, the time that was expected has to do.
            self.unseen_views = (!waits).then_some(unseen);
            return;
        };
        let start = unseen.start;
        for view in &mut self.views {
            let ahead_ns = start.ahead_ns(view);
            if let Some((start_ns, _)) = win_sched::before(self.origin, shown_qpc, ahead_ns) {
                view.have_begun(start.timing.start_ns, start_ns);
            }
        }
    }

    /// Whether nobody knows yet when the last motion has begun.
    pub fn is_overview_unseen(&self) -> bool {
        self.unseen_views.is_some()
    }

    /// Lets the overview show what is on the workspaces now.
    pub fn follow_overview(&mut self, boards: &[Board], duration_ns: u64) {
        if self.views.is_empty() {
            return;
        }
        let mut order = WindowOrder::now();
        let mut own = self.edge_windows();
        own.extend(self.views.iter().map(|v| v.window.raw_handle()));
        own.extend(self.stages.iter().map(|s| s.surface.raw_handle()));
        let mut motion = None;
        let mut gone = Vec::new();
        for i in 0..self.views.len() {
            let view = &self.views[i];
            let area = view.board.area;
            let board = boards.iter().find(|b| b.area == area);
            let stage = self.stages.iter().find(|s| s.area == area);
            let (Some(board), Some(stage)) = (board, stage) else {
                continue;
            };
            let scale = stage.scale;
            if !matches!(view.phase, Phase::Open | Phase::Zooms) {
                continue;
            }
            let tiles: Vec<_> = board.workspaces.iter().flatten().map(|p| p.hwnd).collect();
            order.put_above(&tiles, view.window.raw_handle(), view.place);
            let wanted = view.wanted(board, &order, &own, scale.dpi_x);
            if view.is_right(board, &wanted) && view.ring_matches(&self.config, &self.edge_fills) {
                continue;
            }
            motion = motion.or_else(|| self.overview_motion(duration_ns));
            let Some(start) = motion else { continue };
            let view = &mut self.views[i];
            let motion = start.of(view);
            let mut tools = Tools {
                dev: &self.dev,
                known: &mut self.edge_fills,
                skins: &mut self.frame_skins,
                config: &self.config,
                scale,
                foreground: Win32Backend::new().foreground_hwnd().unwrap_or(0),
            };
            match view.follow(
                board,
                wanted,
                &mut tools,
                motion,
                &self.overview_badges,
                self.origin,
            ) {
                Ok(others) => gone.extend(others),
                Err(err) => eprintln!("MotionWM cannot show a workspace: {err}"),
            }
        }
        if motion.is_some() {
            let _ = self.commit_overview(motion);
        }
        // Windows does not show these any more.
        drop(gone);
    }

    /// Whether it looks like the displays again, so that one can take it away.
    pub fn is_overview_back(&self) -> bool {
        let is_back = |view: &View| matches!(view.phase, Phase::Fades { .. } | Phase::Gone { .. });
        self.views.iter().all(is_back)
    }

    /// Lets it go once it is over. Returns whether it still covers the displays.
    pub fn tick_overview(&mut self) -> bool {
        self.learn_overview_start(false);
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let (dev, origin) = (&self.dev, self.origin);
        let count = self.views.len();
        self.views.retain_mut(|view| view.tick(dev, origin, now_ns));
        if self.views.len() < count {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        !self.views.is_empty()
    }

    /// Takes it away at once.
    pub fn drop_overview(&mut self) {
        self.unseen_views = None;
        self.overview_badges.clear();
        if !self.views.is_empty() {
            self.views.clear();
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    /// Updates the native GPU-composited EasyMotion jump badges mounted inside the open Overview.
    pub fn set_overview_jump_badges(
        &mut self,
        badges: &[JumpBadge],
        accent: Rgb,
        dark_theme: bool,
    ) -> bool {
        if self.views.is_empty() {
            self.overview_badges.clear();
            return false;
        }
        let next: HashMap<WindowId, OverviewBadgeSpec> = badges
            .iter()
            .map(|b| {
                (
                    b.window,
                    OverviewBadgeSpec {
                        label: b.display_label.clone(),
                        matched_len: b.matched_len,
                        dimmed: b.dimmed,
                        accent,
                        dark_theme,
                    },
                )
            })
            .collect();
        if self.overview_badges == next
            && self.views.iter().all(|v| {
                v.panes
                    .iter()
                    .filter(|s| {
                        s.pane.window != NO_TILE && !s.is_held && next.contains_key(&s.pane.window)
                    })
                    .all(|s| {
                        s.badge
                            .as_ref()
                            .is_some_and(|b| Some(&b.spec) == next.get(&s.pane.window))
                    })
            })
        {
            return true;
        }
        self.overview_badges = next;
        let origin = self.origin;
        for view in &mut self.views {
            let Some(stage) = self.stages.iter().find(|s| s.area == view.board.area) else {
                continue;
            };
            let _ = view.sync_badges(
                &self.dev,
                stage.scale.dpi_x,
                &self.overview_badges,
                origin,
                None,
            );
        }
        let _ = unsafe { self.dev.dcomp.Commit() };
        true
    }

    /// Removes all GPU-composited Overview jump badges immediately.
    pub fn clear_overview_jump_badges(&mut self) {
        if self.overview_badges.is_empty()
            && self
                .views
                .iter()
                .all(|v| v.panes.iter().all(|s| s.badge.is_none()))
        {
            return;
        }
        self.overview_badges.clear();
        let origin = self.origin;
        for view in &mut self.views {
            let dpi = self
                .stages
                .iter()
                .find(|s| s.area == view.board.area)
                .map_or(96, |s| s.scale.dpi_x);
            let _ = view.sync_badges(&self.dev, dpi, &self.overview_badges, origin, None);
        }
        if !self.views.is_empty() {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
    }

    /// What lies at a point of the desktop, except for a window that follows the pointer.
    pub fn hit_overview(&self, at: (i32, i32)) -> Option<Hit> {
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        let view = self.views.iter().find(|v| v.place.contains(at))?;
        let area = view.board.area;
        let board = &view.board;
        let panes = view.panes.iter().filter(|s| !s.is_held).map(|s| {
            let seen = board.place_at(s.workspace, s.way.now(now_ns), s.frame);
            (s.workspace, s.pane, seen)
        });
        let panes: Vec<_> = panes.collect();
        let camera = view.camera.now(now_ns);
        Some(board.hit(camera, (at.0 - area.x, at.1 - area.y), &panes))
    }

    /// Stable world-space rectangles of every managed pane across the open Overview
    /// (`(window, monitor_work_area, workspace_1based, world_rect)`), used for EasyMotion labels.
    ///
    /// Using workspace-world coordinates keeps assigned labels invariant as the Overview camera
    /// glides between workspaces (never re-shuffling keys mid-scroll).
    pub fn overview_pane_rects(&self) -> Vec<(WindowId, Rect, u8, Rect)> {
        let mut out = Vec::new();
        for view in &self.views {
            if !matches!(view.phase, Phase::Open | Phase::Zooms) {
                continue;
            }
            let board = &view.board;
            let area = board.area;
            for shown in &view.panes {
                if shown.is_held
                    || shown.pane.window == NO_TILE
                    || Win32Backend::root_owner(shown.pane.hwnd) != shown.pane.hwnd
                {
                    continue;
                }
                let origin = board.origin(shown.workspace);
                let world_rect = Rect::new(
                    origin.0 + (shown.pane.place.x - area.x),
                    origin.1 + (shown.pane.place.y - area.y),
                    shown.pane.place.width.max(1),
                    shown.pane.place.height.max(1),
                );
                out.push((
                    shown.pane.window,
                    area,
                    shown.workspace as u8 + 1,
                    world_rect,
                ));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn pane(id: u32, place: Rect) -> Pane {
        Pane {
            window: WindowId(id),
            hwnd: id as isize,
            place,
            floats: false,
        }
    }

    /// Two windows on the first workspace, one on the second, and a third one that is empty.
    fn board(axis: SplitAxis) -> Board {
        let left = pane(1, Rect::new(110, 60, 480, 780));
        let right = pane(2, Rect::new(610, 60, 480, 780));
        let below = pane(3, Rect::new(110, 60, 980, 780));
        Board {
            area: Rect::new(100, 50, 1000, 800),
            axis,
            active: 0,
            workspaces: vec![vec![left, right], vec![below], vec![]],
            focused: Some(WindowId(1)),
            held: None,
        }
    }

    fn hit(board: &Board, at: (i32, i32)) -> Hit {
        let panes = board.workspaces.iter().enumerate();
        let panes = panes.flat_map(|(i, panes)| panes.iter().map(move |&p| (i, p, p.place)));
        let at = (at.0 - board.area.x, at.1 - board.area.y);
        board.hit(board.camera(false), at, &panes.collect::<Vec<_>>())
    }

    #[test]
    fn it_begins_as_the_display_and_ends_in_half_the_size() {
        for axis in [SplitAxis::Horizontal, SplitAxis::Vertical] {
            for active in 0..3 {
                let board = Board {
                    active,
                    ..board(axis)
                };
                let place = Rect::new(610, 60, 480, 780);
                let frame = Rect::new(-3000, 0, 480, 780);
                let spot = board.spot(active, place, frame);
                let near = board.camera(true);
                let seen = (near.x + spot.x, near.y + spot.y);
                assert_eq!(seen, (510.0, 10.0), "where the window is on the display");
                assert_eq!((near.across, spot.across), (1.0, 1.0));
                // The workspace lies in the middle, with a quarter of the display around it.
                assert_eq!(board.seen_at(active, (100, 50)), (350, 250));
                assert_eq!(board.seen_at(active, (1100, 850)), (850, 650));
            }
        }
        let below = |axis| board(axis).seen_at(1, (100, 50));
        assert_eq!(below(SplitAxis::Vertical), (350, 250 + 440));
        assert_eq!(below(SplitAxis::Horizontal), (350 + 550, 250));
    }

    #[test]
    fn one_finds_what_lies_below_the_mouse() {
        let board = board(SplitAxis::Vertical);
        for (workspace, at, window) in [
            (0, (120, 70), Some(1)),
            (0, (1080, 830), Some(2)),
            // Between the two.
            (0, (600, 400), None),
            (1, (600, 100), Some(3)),
        ] {
            let found = hit(&board, board.seen_at(workspace, at));
            assert_eq!(found.workspace, Some(workspace));
            assert_eq!(found.window, window.map(WindowId));
            let (x, y) = found.at;
            assert!(x.abs_diff(at.0) <= 1 && y.abs_diff(at.1) <= 1, "{found:?}");
        }
        for at in [(110, 60), (600, 670)] {
            let found = hit(&board, at);
            assert_eq!((found.workspace, found.window), (None, None), "{found:?}");
        }
        // The one in front, and a window that nobody manages counts as the workspace.
        let front = pane(9, Rect::new(300, 200, 400, 300));
        let other = pane(NO_TILE.0, Rect::new(700, 600, 200, 200));
        let mut panes = board.workspaces[0].clone();
        panes.extend([front, other]);
        let board = Board {
            workspaces: vec![panes],
            ..board
        };
        let find = |at| hit(&board, board.seen_at(0, at)).window;
        assert_eq!(find((400, 300)), Some(WindowId(9)));
        assert_eq!(find((800, 700)), None);
        assert_eq!(find((120, 300)), Some(WindowId(1)));
    }

    #[test]
    fn one_finds_a_window_where_it_is_on_its_way() {
        let board = board(SplitAxis::Vertical);
        let [left, right] = [0, 1].map(|i| board.workspaces[0][i]);
        // The two change places. The left one also gets wider, and its window has done that.
        let to = Rect {
            width: 600,
            ..right.place
        };
        let from = board.spot(0, left.place, to);
        let way = |part: f32| from.between(board.spot(0, to, to), part);
        assert_eq!(board.place_at(0, way(0.0), to), left.place);
        assert_eq!(board.place_at(0, way(1.0), to), to);
        let halfway = board.place_at(0, way(0.5), to);
        assert_eq!((halfway.x, halfway.width), (360, 540));
        let pane = Pane { place: to, ..left };
        let seen = [(0, pane, halfway)];
        let find = |x: i32| {
            let at = board.seen_at(0, (x, 400));
            let at = (at.0 - board.area.x, at.1 - board.area.y);
            board.hit(board.camera(false), at, &seen)
        };
        assert_eq!(find(200).window, None, "it has left this place");
        assert_eq!(find(1100).window, None, "it is not there yet");
        // The pointer keeps its place on the window, also when that gets its full size.
        let hit = find(630);
        assert_eq!(hit.window, Some(left.window));
        assert!(hit.grip.0.abs_diff(300) <= 2, "{hit:?}");
        // On another workspace, it is the same.
        let below = board.workspaces[1][0];
        let spot = board.spot(1, below.place, below.place);
        assert_eq!(board.place_at(1, spot, below.place), below.place);
    }

    #[test]
    fn a_window_in_the_hand_stays_at_the_pointer_and_goes_on_from_there() {
        let board = board(SplitAxis::Vertical);
        let pane = board.workspaces[0][1];
        // Taken in its middle, the pointer is somewhere else now.
        let held = Held {
            pane,
            grip: (240, 390),
            at: (500, 700),
        };
        let frame = Rect::new(0, 0, 480, 780);
        let spot = board.held_spot(held, frame);
        assert_eq!((spot.x, spot.y), (400.0 - 120.0, 650.0 - 195.0));
        assert_eq!((spot.across, spot.down), (ZOOM, ZOOM));
        // The same place among the workspaces looks the same.
        let camera = board.camera(false);
        let home = spot.among_workspaces(camera);
        assert_eq!((home.across, home.down), (1.0, 1.0));
        let seen = (
            camera.x + home.x * camera.across,
            camera.y + home.y * camera.down,
        );
        assert_eq!(seen, (spot.x, spot.y));
    }

    #[test]
    fn smart_overview_badge_anchors_inside_visible_edge_for_peeking_workspaces() {
        let area = Rect::new(60, 0, 1860, 1080);
        let pill = (30, 30);
        let inset = 12;

        // Active centered window -> top-left corner.
        let active = Rect::new(500, 270, 900, 540);
        assert_eq!(
            smart_overview_badge_inset(active, area, pill, inset),
            (12, 12)
        );

        // Upper workspace peeking in from top edge -> bottom-left corner so badge stays visible.
        let top_peek = Rect::new(500, -320, 900, 540);
        assert_eq!(
            smart_overview_badge_inset(top_peek, area, pill, inset),
            (12, 540 - 12 - 30)
        );

        // Lower workspace peeking in from bottom edge -> top-left corner.
        let bottom_peek = Rect::new(500, 860, 900, 540);
        assert_eq!(
            smart_overview_badge_inset(bottom_peek, area, pill, inset),
            (12, 12)
        );

        // Left workspace peeking in from left edge (horizontal overview / strip) -> top-right.
        let left_peek = Rect::new(-400, 270, 900, 540);
        assert_eq!(
            smart_overview_badge_inset(left_peek, area, pill, inset),
            (900 - 12 - 30, 12)
        );

        // Narrow right-peeking strip (34px visible for a 28px pill): badge must stay inside area.
        let full_area = Rect::new(0, 0, 1920, 1080);
        let narrow_right = Rect::new(1886, 270, 250, 540);
        let (rx, ry) = smart_overview_badge_inset(narrow_right, full_area, (28, 28), inset);
        assert!(
            narrow_right.x + rx >= full_area.left()
                && narrow_right.x + rx + 28 <= full_area.right(),
            "right-peeking badge must stay inside visible intersection: rx={rx}"
        );
        assert_eq!(ry, 12);

        // Narrow bottom-peeking strip (34px visible for a 28px pill): badge must stay inside area.
        let narrow_bottom = Rect::new(500, 1046, 900, 540);
        let (bx, by) = smart_overview_badge_inset(narrow_bottom, full_area, (28, 28), inset);
        assert_eq!(bx, 12);
        assert!(
            narrow_bottom.y + by >= full_area.top()
                && narrow_bottom.y + by + 28 <= full_area.bottom(),
            "bottom-peeking badge must stay inside visible intersection: by={by}"
        );
    }
}

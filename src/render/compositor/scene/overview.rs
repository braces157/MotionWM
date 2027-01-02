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
use crate::win32::overlay_paint::{Rgb, paint_jump_badge, paint_workspace_label};
use crate::win32::overview_window::OverviewWindow;
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_LAYER,
    IDCompositionDevice3, IDCompositionGaussianBlurEffect, IDCompositionRectangleClip,
    IDCompositionSurface,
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
pub(super) const ZOOM: f32 = 0.5;
/// The space between two of them, in percent of the display.
const GAP_PERCENT: i32 = 10;
/// Their round corners, in logical pixels on screen.
const CORNER: f32 = 10.0;
/// Space between the bottom of a workspace card frame and its name label, in screen logical px.
pub(super) const WORKSPACE_LABEL_TOP_GAP_LOGICAL_PX: f32 = 8.0;
/// Minimum vertical clearance between workspace card frames when any workspace has a visible name.
const WORKSPACE_LABEL_MIN_CLEARANCE_LOGICAL_PX: f32 = 44.0;
/// How much is left of the wallpaper behind the workspaces.
const DIM: f32 = 0.3;
/// The window goes at once, but its pictures have to stay until Windows has noticed.
const LEAVE_NS: u64 = 60_000_000;
/// How long a window takes to come in that has just opened.
const APPEAR_NS: u64 = 120_000_000;

/// Converts screen-logical workspace card padding into overview world pixels at `ZOOM`.
pub(crate) fn overview_card_pad_world(dpi_x: u32, padding_logical_px: u8) -> i32 {
    if padding_logical_px == 0 {
        return 0;
    }
    let scale = dpi_x.max(96) as f32 / 96.0;
    (f32::from(padding_logical_px) * scale / ZOOM)
        .round()
        .max(1.0) as i32
}

/// Converts the minimum vertical inter-card clearance for workspace name labels into world pixels.
pub(crate) fn overview_label_gap_world(dpi_x: u32) -> i32 {
    let scale = dpi_x.max(96) as f32 / 96.0;
    (WORKSPACE_LABEL_MIN_CLEARANCE_LOGICAL_PX * scale / ZOOM).round() as i32
}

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
    /// Optional configured display names aligned with `workspaces` (`None` = unnamed/blank).
    pub workspace_names: Vec<Option<String>>,
    /// Inner padding around opened windows inside each workspace's visible screen area in world px.
    pub card_pad_world: i32,
    /// Minimum vertical inter-card clearance in world pixels when any workspace on this board
    /// has a visible name.
    pub label_gap_world: i32,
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
    pub(super) fn has_any_name(&self) -> bool {
        self.workspace_names
            .iter()
            .any(|name| name.as_deref().is_some_and(|s| !s.trim().is_empty()))
    }

    /// The visible screen area rect of a workspace card in local display coordinates.
    pub(super) fn card_area(&self) -> Rect {
        self.area
    }

    /// Per-axis inset scales `(sx, sy)` applied to windows inside a workspace card when zoomed out
    /// so all four sides (left, right, top, bottom) get equal inner padding between the border and
    /// opened windows.
    pub(super) fn inset_scales(&self, is_near: bool) -> (f32, f32) {
        let pad = self.card_pad_world.max(0);
        if is_near || pad == 0 || self.area.width <= 0 || self.area.height <= 0 {
            return (1.0, 1.0);
        }
        let p2 = (2 * pad) as f32;
        let sx = ((self.area.width as f32 - p2) / self.area.width as f32).clamp(0.5, 1.0);
        let sy = ((self.area.height as f32 - p2) / self.area.height as f32).clamp(0.5, 1.0);
        (sx, sy)
    }

    /// Per-axis inset scales `(sx, sy)` at opening progress `openness` (`0.0` = desktop 1:1,
    /// `1.0` = settled zoomed-out overview).
    fn inset_scales_at(&self, openness: f32) -> (f32, f32) {
        let p = openness.clamp(0.0, 1.0);
        let (sx, sy) = self.inset_scales(false);
        (1.0 + (sx - 1.0) * p, 1.0 + (sy - 1.0) * p)
    }

    /// Equal centering margin `(inset_x, inset_y)` in world pixels corresponding to
    /// [`Self::inset_scales`].
    pub(super) fn inset_offset(&self, is_near: bool) -> (f32, f32) {
        let (sx, sy) = self.inset_scales(is_near);
        (
            self.area.width as f32 * (1.0 - sx) * 0.5,
            self.area.height as f32 * (1.0 - sy) * 0.5,
        )
    }

    /// Centering margin `(inset_x, inset_y)` at opening progress `openness`.
    fn inset_offset_at(&self, openness: f32) -> (f32, f32) {
        let (sx, sy) = self.inset_scales_at(openness);
        (
            self.area.width as f32 * (1.0 - sx) * 0.5,
            self.area.height as f32 * (1.0 - sy) * 0.5,
        )
    }

    /// Outward clearance shift in world pixels for panes strictly outside the visible screen area
    /// along the strip axis (perpendicular to `self.axis`), so off-screen scrolling columns sit
    /// cleanly outside the workspace border without colliding with neighboring workspace cards.
    fn offscreen_shift(&self, place: Rect, is_near: bool) -> (f32, f32) {
        let pad = self.card_pad_world.max(0);
        if is_near || pad == 0 {
            return (0.0, 0.0);
        }
        let (ix, iy) = self.inset_offset(false);
        let gap = pad as f32;
        match self.axis {
            SplitAxis::Vertical => {
                let dx = if place.right() <= self.area.x {
                    -(ix + gap)
                } else if place.x >= self.area.right() {
                    ix + gap
                } else {
                    0.0
                };
                (dx, 0.0)
            }
            SplitAxis::Horizontal => {
                let dy = if place.bottom() <= self.area.y {
                    -(iy + gap)
                } else if place.y >= self.area.bottom() {
                    iy + gap
                } else {
                    0.0
                };
                (0.0, dy)
            }
        }
    }

    /// Outward clearance shift in world pixels at opening progress `openness`.
    fn offscreen_shift_at(&self, place: Rect, openness: f32) -> (f32, f32) {
        let p = openness.clamp(0.0, 1.0);
        let (dx, dy) = self.offscreen_shift(place, false);
        (dx * p, dy * p)
    }

    /// From the beginning of one workspace to that of the next one.
    pub(super) fn pitch(&self) -> i32 {
        let (from, to) = self.area.span(self.axis);
        let span = to - from;
        let base_gap = span * GAP_PERCENT / 100;
        let min_gap = if self.axis == SplitAxis::Vertical && self.has_any_name() {
            self.label_gap_world.max(0)
        } else {
            0
        };
        span + base_gap.max(min_gap)
    }

    /// Where a workspace begins. The first one begins at zero.
    pub(super) fn origin(&self, workspace: usize) -> (i32, i32) {
        let along = self.pitch() * workspace as i32;
        match self.axis {
            SplitAxis::Horizontal => (along, 0),
            SplitAxis::Vertical => (0, along),
        }
    }

    /// How the workspaces have to lie so that the active one fills the display, or lies smaller
    /// in the middle of it.
    pub(super) fn camera(&self, is_near: bool) -> Spot {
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

    /// Where a window of this `frame` lies among all workspaces at the given zoom state.
    pub(super) fn spot_for(
        &self,
        workspace: usize,
        place: Rect,
        frame: Rect,
        is_near: bool,
    ) -> Spot {
        let (ox, oy) = self.origin(workspace);
        let (sx, sy) = self.inset_scales(is_near);
        let (ix, iy) = self.inset_offset(is_near);
        let (dx, dy) = self.offscreen_shift(place, is_near);
        Spot {
            x: ox as f32 + ix + (place.x - self.area.x) as f32 * sx + dx,
            y: oy as f32 + iy + (place.y - self.area.y) as f32 * sy + dy,
            across: place.width as f32 / frame.width.max(1) as f32 * sx,
            down: place.height as f32 / frame.height.max(1) as f32 * sy,
        }
    }

    /// Where a window of this `frame` lies among all workspaces when overview rests zoomed out.
    #[cfg(test)]
    pub(super) fn spot(&self, workspace: usize, place: Rect, frame: Rect) -> Spot {
        self.spot_for(workspace, place, frame, false)
    }

    /// The other way round: the rendered workspace-local rect of what lies at `spot`.
    pub(super) fn place_at(&self, workspace: usize, spot: Spot, frame: Rect) -> Rect {
        let (x, y) = self.origin(workspace);
        let whole = |px: f32| px.round() as i32;
        Rect {
            x: whole(spot.x) + self.area.x - x,
            y: whole(spot.y) + self.area.y - y,
            width: whole(frame.width as f32 * spot.across),
            height: whole(frame.height as f32 * spot.down),
        }
    }

    /// Where one sees an on-screen desktop point `(x, y)` on a workspace once overview rests.
    #[cfg(test)]
    pub(crate) fn seen_at(&self, workspace: usize, (x, y): (i32, i32)) -> (i32, i32) {
        let (camera, origin) = (self.camera(false), self.origin(workspace));
        let (sx, sy) = self.inset_scales(false);
        let (ix, iy) = self.inset_offset(false);
        let at = |at: i32, area: i32, origin: i32, scale: f32, margin: f32, camera: f32| {
            area + (((at - area) as f32 * scale + margin + origin as f32) * ZOOM + camera).round()
                as i32
        };
        (
            at(x, self.area.x, origin.0, sx, ix, camera.x),
            at(y, self.area.y, origin.1, sy, iy, camera.y),
        )
    }

    /// Where one sees an un-inset workspace-card coordinate `(x, y)` on screen once overview rests.
    #[cfg(test)]
    pub(super) fn seen_world_at(&self, workspace: usize, (x, y): (i32, i32)) -> (i32, i32) {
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
        let (sx, sy) = self.inset_scales(false);
        let (scale_x, scale_y) = (ZOOM * sx, ZOOM * sy);
        let place = held.pane.place;
        let corner =
            |at: i32, area: i32, grip: i32, scale: f32| (at - area) as f32 - grip as f32 * scale;
        Spot {
            x: corner(held.at.0, self.area.x, held.grip.0, scale_x).round(),
            y: corner(held.at.1, self.area.y, held.grip.1, scale_y).round(),
            across: place.width as f32 / frame.width.max(1) as f32 * scale_x,
            down: place.height as f32 / frame.height.max(1) as f32 * scale_y,
        }
    }

    /// What lies at a point, seen like this, at the given opening progress (`0.0` = desktop 1:1,
    /// `1.0` = settled zoomed-out overview).
    pub(super) fn hit_at(
        &self,
        camera: Spot,
        at: (i32, i32),
        panes: &[Seen],
        openness: f32,
    ) -> Hit {
        let world = |at: i32, start: f32, scale: f32| ((at as f32 - start) / scale).round() as i32;
        let x = world(at.0, camera.x, camera.across);
        let y = world(at.1, camera.y, camera.down);
        let local = |workspace: usize| {
            let origin = self.origin(workspace);
            (x - origin.0 + self.area.x, y - origin.1 + self.area.y)
        };
        let mut from_front = panes.iter().rev();
        let pane = from_front.find(|(i, _, seen)| seen.contains(local(*i)));
        let card = self.card_area();
        let below = (0..self.workspaces.len()).find(|&i| card.contains(local(i)));
        let workspace = pane.map(|(i, ..)| *i).or(below);
        let raw_local = local(workspace.unwrap_or(self.active));
        let grip = pane.map_or((0, 0), |(_, pane, seen)| {
            let full = |px: i32, seen: i32, full: i32| {
                (i64::from(px) * i64::from(full) / i64::from(seen.max(1))) as i32
            };
            (
                full(raw_local.0 - seen.x, seen.width, pane.place.width),
                full(raw_local.1 - seen.y, seen.height, pane.place.height),
            )
        });
        let (sx, sy) = self.inset_scales_at(openness);
        let (ix, iy) = self.inset_offset_at(openness);
        let (dx, dy) = pane.map_or((0.0, 0.0), |(_, pane, _)| {
            self.offscreen_shift_at(pane.place, openness)
        });
        let uninset = |v: i32, start: i32, scale: f32, margin: f32, shift: f32| {
            start + (((v - start) as f32 - margin - shift) / scale).round() as i32
        };
        let at = (
            uninset(raw_local.0, self.area.x, sx, ix, dx),
            uninset(raw_local.1, self.area.y, sy, iy, dy),
        );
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

    /// What lies at a point, seen like this once overview rests zoomed out.
    #[cfg(test)]
    pub(super) fn hit(&self, camera: Spot, at: (i32, i32), panes: &[Seen]) -> Hit {
        self.hit_at(camera, at, panes, 1.0)
    }
}

/// Where a visual lies, and how much larger than itself it is.
#[derive(Copy, Clone, PartialEq, Debug)]
pub(super) struct Spot {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) across: f32,
    pub(super) down: f32,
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

    pub(super) fn between(self, to: Self, part: f32) -> Self {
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

fn premul_bgra(bgra: [u8; 4]) -> [u8; 4] {
    let a = bgra[3];
    if a == 255 {
        return bgra;
    }
    let a16 = u16::from(a);
    [
        ((u16::from(bgra[0]) * a16 + 127) / 255) as u8,
        ((u16::from(bgra[1]) * a16 + 127) / 255) as u8,
        ((u16::from(bgra[2]) * a16 + 127) / 255) as u8,
        a,
    ]
}

fn scale_premul_alpha(pixels: &mut [u8], straight_alpha: u8) {
    if straight_alpha == u8::MAX {
        return;
    }
    let a16 = u16::from(straight_alpha);
    for px in pixels.as_chunks_mut::<4>().0 {
        if px[3] == 0 {
            continue;
        }
        let out_a = ((u16::from(px[3]) * a16 + 127) / 255) as u8;
        px[0] = (((u16::from(px[0]) * a16 + 127) / 255) as u8).min(out_a);
        px[1] = (((u16::from(px[1]) * a16 + 127) / 255) as u8).min(out_a);
        px[2] = (((u16::from(px[2]) * a16 + 127) / 255) as u8).min(out_a);
        px[3] = out_a;
    }
}

fn solid_premul_1x1(dev: &SharedCompositorDevice, premul: [u8; 4]) -> Result<IDCompositionSurface> {
    let surface = unsafe {
        dev.dcomp.CreateSurface(
            1,
            1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?
    };
    super::switcher::upload_bgra_surface(&dev.gpu, &surface, 1, 1, &premul)?;
    Ok(surface)
}

fn stretched_surface_visual(
    dev: &SharedCompositorDevice,
    surface: &IDCompositionSurface,
    (x, y): (i32, i32),
    (w, h): (i32, i32),
) -> Result<IDCompositionVisual2> {
    unsafe {
        let stretch = dev.dcomp.CreateScaleTransform()?;
        stretch.SetScaleX2(w as f32)?;
        stretch.SetScaleY2(h as f32)?;
        let visual = dev.dcomp.CreateVisual()?;
        visual.SetOffsetX2(x as f32)?;
        visual.SetOffsetY2(y as f32)?;
        visual.SetContent(surface)?;
        visual.SetTransform(&stretch)?;
        visual
            .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
        Ok(visual)
    }
}

/// Low-VRAM hollow rectangular border assembled from pixel-disjoint straight edge visuals
/// sharing one `1x1` premultiplied surface, plus four clipped corners from one tiny SDF atlas
/// when rounded. Avoids allocating full-window or full-screen CPU bitmaps.
struct HollowBorder {
    visual: IDCompositionVisual2,
    _edge_surface: IDCompositionSurface,
    _corner_surface: Option<IDCompositionSurface>,
}

impl HollowBorder {
    fn new(
        dev: &SharedCompositorDevice,
        (w, h): (i32, i32),
        thickness_px: i32,
        radius_px: f32,
        bgra: [u8; 4],
    ) -> Result<Self> {
        let visual = unsafe { dev.dcomp.CreateVisual()? };
        // Composite all corner and edge children as one layer so translucent borders fade cleanly.
        unsafe { visual.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)? };
        let edge_surface = solid_premul_1x1(dev, premul_bgra(bgra))?;
        if w <= 0 || h <= 0 || thickness_px <= 0 || bgra[3] == 0 {
            return Ok(Self {
                visual,
                _edge_surface: edge_surface,
                _corner_surface: None,
            });
        }
        let add_edge = |x: i32, y: i32, ew: i32, eh: i32| -> Result<()> {
            if ew <= 0 || eh <= 0 {
                return Ok(());
            }
            let edge = stretched_surface_visual(dev, &edge_surface, (x, y), (ew, eh))?;
            unsafe { visual.AddVisual(&edge, false, None) }
        };

        let effective_radius = radius_px.clamp(0.0, (w.min(h) as f32) * 0.5);
        if effective_radius <= 0.01 || w < 2 || h < 2 {
            let t_top = thickness_px.min(h);
            let t_bot = thickness_px.min(h - t_top);
            let mid_h = h - t_top - t_bot;
            let t_left = thickness_px.min(w);
            let t_right = thickness_px.min(w - t_left);
            add_edge(0, 0, w, t_top)?;
            add_edge(0, h - t_bot, w, t_bot)?;
            add_edge(0, t_top, t_left, mid_h)?;
            add_edge(w - t_right, t_top, t_right, mid_h)?;
            return Ok(Self {
                visual,
                _edge_surface: edge_surface,
                _corner_surface: None,
            });
        }

        let t = thickness_px.min(w / 2).min(h / 2).max(1);
        // Extend the corner clip 1 px past `ceil(r)` onto the flat 255-alpha straight run so
        // corner-to-edge junctions have zero SDF seam.
        let cap = (effective_radius.ceil() as i32 + 1)
            .max(t)
            .min(w / 2)
            .min(h / 2)
            .max(1);
        let atlas = 2 * cap + 2;
        let byte_len = (atlas as usize)
            .checked_mul(atlas as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(E_FAIL)?;
        let mut pixels = vec![0u8; byte_len];
        crate::win32::border_overlay::render_border_ring(
            &mut pixels,
            atlas,
            atlas,
            t,
            effective_radius,
            [bgra[2], bgra[1], bgra[0]],
        );
        if bgra[3] < 255 {
            scale_premul_alpha(&mut pixels, bgra[3]);
        }
        let corner_surface = unsafe {
            dev.dcomp.CreateSurface(
                atlas as u32,
                atlas as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?
        };
        super::switcher::upload_bgra_surface(
            &dev.gpu,
            &corner_surface,
            atlas as u32,
            atlas as u32,
            &pixels,
        )?;

        for (src_x, src_y, dst_x, dst_y) in [
            (0, 0, 0, 0),
            (atlas - cap, 0, w - cap, 0),
            (0, atlas - cap, 0, h - cap),
            (atlas - cap, atlas - cap, w - cap, h - cap),
        ] {
            let corner_visual = unsafe { dev.dcomp.CreateVisual()? };
            let clip = unsafe {
                let clip = dev.dcomp.CreateRectangleClip()?;
                clip.SetLeft2(src_x as f32)?;
                clip.SetTop2(src_y as f32)?;
                clip.SetRight2((src_x + cap) as f32)?;
                clip.SetBottom2((src_y + cap) as f32)?;
                clip
            };
            unsafe {
                corner_visual.SetContent(&corner_surface)?;
                corner_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                corner_visual.SetClip(&clip)?;
                corner_visual.SetOffsetX2((dst_x - src_x) as f32)?;
                corner_visual.SetOffsetY2((dst_y - src_y) as f32)?;
                visual.AddVisual(&corner_visual, false, None)?;
            }
        }

        let mid_w = w - 2 * cap;
        let mid_h = h - 2 * cap;
        add_edge(cap, 0, mid_w, t)?;
        add_edge(cap, h - t, mid_w, t)?;
        add_edge(0, cap, t, mid_h)?;
        add_edge(w - t, cap, t, mid_h)?;

        Ok(Self {
            visual,
            _edge_surface: edge_surface,
            _corner_surface: Some(corner_surface),
        })
    }
}

fn card_corner(config: &HybridCompositorConfig, scale: SnapshotScale) -> f32 {
    if !config.rounded_corners || config.border_radius_logical_px == 0 {
        return 0.0;
    }
    let dpi_scale = scale.dpi_x.max(96) as f32 / 96.0;
    CORNER * dpi_scale / ZOOM
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct CardFrameKey {
    border_width_px: i32,
    border_bgra: [u8; 4],
    corner_tenths: i32,
    is_active: bool,
}

/// The full-bleed desktop wallpaper and crisp border of one workspace's visible screen area.
struct Card {
    visual: IDCompositionVisual2,
    desktop_visual: IDCompositionVisual2,
    /// Hollow workspace border along the exact perimeter of `desktop_visual` (still below `panes_layer`).
    border_visual: IDCompositionVisual2,
    frame_border: Option<HollowBorder>,
    frame_key: Option<CardFrameKey>,
    _wallpaper: Option<SharedThumbHandle>,
}

/// One crisp workspace name label positioned below a workspace card frame at 1:1 screen pixels.
struct WorkspaceLabel {
    name: String,
    is_active: bool,
    dpi: u32,
    max_width_px: i32,
    offset: (f32, f32),
    visual: IDCompositionVisual2,
    _surface: IDCompositionSurface,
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

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct RingKey {
    around: isize,
    size: (i32, i32),
    bgra: [u8; 4],
    width_px: i32,
    radius_tenths: i32,
}

/// Marks the window that has the focus.
struct Ring {
    key: RingKey,
    border: HollowBorder,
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

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) enum TrackEase {
    /// Cubic smoothstep `3u^2 - 2u^3` matching `win_sched::opacity_ease`.
    Smoothstep,
    /// Quartic ease-out `1 - (1 - u)^4` matching `Easing::Hyprland` (`Glide`).
    Hyprland,
}

/// Tracks an in-flight scalar animation (`0.0..=1.0`) independently of `self.camera` so mid-zoom
/// reversals and hit-testing during opening read the exact current progress without snapping.
#[derive(Copy, Clone, Debug)]
pub(super) struct ScalarTrack {
    from: f32,
    to: f32,
    start_ns: u64,
    duration_ns: u64,
    ease: TrackEase,
}

impl ScalarTrack {
    pub(super) fn rest(value: f32, ease: TrackEase) -> Self {
        Self {
            from: value,
            to: value,
            start_ns: 0,
            duration_ns: 0,
            ease,
        }
    }

    pub(super) fn now(&self, now_ns: u64) -> f32 {
        if self.duration_ns == 0 {
            return self.to;
        }
        let u =
            (now_ns.saturating_sub(self.start_ns) as f64 / self.duration_ns as f64).clamp(0.0, 1.0);
        let shaped = match self.ease {
            TrackEase::Smoothstep => u * u * (3.0 - 2.0 * u),
            TrackEase::Hyprland => Easing::Hyprland.sample(u),
        } as f32;
        (self.from + (self.to - self.from) * shaped).clamp(0.0, 1.0)
    }

    pub(super) fn retarget(&mut self, now_ns: u64, duration_ns: u64, to: f32) -> (f32, f32) {
        let from = self.now(now_ns);
        *self = Self {
            from,
            to,
            start_ns: now_ns,
            duration_ns,
            ease: self.ease,
        };
        (from, to)
    }

    pub(super) fn shift_start(&mut self, expected_ns: u64, start_ns: u64) {
        if self.duration_ns > 0 && self.start_ns == expected_ns {
            self.start_ns = start_ns;
        }
    }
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
    openness: ScalarTrack,
    chrome_fade: ScalarTrack,
    label_fade: ScalarTrack,
    cards: Vec<Card>,
    labels: Vec<Option<WorkspaceLabel>>,
    labels_config_key: Option<(bool, u32)>,
    panes: Vec<Shown>,
    ring: Option<Ring>,
    backdrop_blur: Option<(IDCompositionGaussianBlurEffect, f32)>,
    world: IDCompositionVisual2,
    cards_layer: IDCompositionVisual2,
    panes_layer: IDCompositionVisual2,
    labels_layer: IDCompositionVisual2,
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
    fn new(
        dev: &SharedCompositorDevice,
        board: &Board,
        stage: &MonitorStage,
        config: &HybridCompositorConfig,
    ) -> Result<Self> {
        let place = stage.place;
        let window = OverviewWindow::new(place)?;
        let hwnd = HWND(window.raw_handle() as *mut _);
        let visual = || unsafe { dev.dcomp.CreateVisual() };
        let (root, world, held_layer) = (visual()?, visual()?, visual()?);
        let (cards_layer, panes_layer, labels_layer) = (visual()?, visual()?, visual()?);
        // Everything lies as if the window began where the room for windows does.
        let (x, y) = (board.area.x - place.x, board.area.y - place.y);
        let behind = visual()?;
        let floor = colored(dev, [0, 0, 0, 255], (place.width, place.height))?;
        let wallpaper = stage::desktop_window()
            .and_then(|source| MonitorStage::register_wallpaper(dev, hwnd, source, place));
        let mut backdrop_blur = None;
        let target = unsafe {
            root.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
            root.SetOffsetX2(x as f32)?;
            root.SetOffsetY2(y as f32)?;
            behind.SetOffsetX2(-x as f32)?;
            behind.SetOffsetY2(-y as f32)?;
            behind.AddVisual(&floor, false, None)?;
            if let Some((picture, _)) = &wallpaper {
                let backdrop_dim_visual = visual()?;
                let backdrop_blur_visual = visual()?;
                if config.overview_background_blur && config.overview_background_blur_radius > 0 {
                    let sigma = f32::from(config.overview_background_blur_radius)
                        * (stage.scale.dpi_x.max(96) as f32 / 96.0);
                    if let Ok(dcomp3) = dev.dcomp.cast::<IDCompositionDevice3>()
                        && let Ok(blur) = dcomp3.CreateGaussianBlurEffect()
                    {
                        let setup = blur
                            .SetBorderMode(D2D1_BORDER_MODE_HARD)
                            .and_then(|()| blur.SetStandardDeviation2(0.0))
                            .and_then(|()| backdrop_blur_visual.SetEffect(&blur));
                        if setup.is_ok() {
                            backdrop_blur = Some((blur, sigma));
                        }
                    }
                }
                let dim = dev.dcomp.CreateEffectGroup()?;
                dim.SetOpacity2(DIM)?;
                backdrop_dim_visual.SetEffect(&dim)?;
                backdrop_blur_visual.AddVisual(picture, false, None)?;
                backdrop_dim_visual.AddVisual(&backdrop_blur_visual, false, None)?;
                behind.AddVisual(&backdrop_dim_visual, false, None)?;
            }
            labels_layer.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
            let hidden = dev.dcomp.CreateEffectGroup()?;
            hidden.SetOpacity2(0.0)?;
            labels_layer.SetEffect(&hidden)?;
            root.AddVisual(&behind, false, None)?;
            root.AddVisual(&world, false, None)?;
            root.AddVisual(&held_layer, false, None)?;
            world.AddVisual(&cards_layer, false, None)?;
            world.AddVisual(&panes_layer, false, None)?;
            world.AddVisual(&labels_layer, false, None)?;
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
            openness: ScalarTrack::rest(0.0, TrackEase::Hyprland),
            chrome_fade: ScalarTrack::rest(0.0, TrackEase::Smoothstep),
            label_fade: ScalarTrack::rest(0.0, TrackEase::Smoothstep),
            cards: Vec::new(),
            labels: Vec::new(),
            labels_config_key: None,
            panes: Vec::new(),
            ring: None,
            backdrop_blur,
            world,
            cards_layer,
            panes_layer,
            labels_layer,
            held_layer,
            root,
            _wallpaper: wallpaper.map(|(_, thumb)| thumb),
            target,
            window,
        })
    }

    fn card_frame_key(
        &self,
        workspace: usize,
        scale: SnapshotScale,
        config: &HybridCompositorConfig,
    ) -> CardFrameKey {
        let dpi_scale = scale.dpi_x.max(96) as f32 / 96.0;
        let is_active = workspace == self.board.active;
        let base = config.overview_workspace_border_bgra;
        let border_bgra = if is_active || base[3] == 0 {
            base
        } else {
            let softened = ((u16::from(base[3]) * 60 + 50) / 100).max(1) as u8;
            [base[0], base[1], base[2], softened]
        };
        let border_width_px = if config.overview_workspace_border_width > 0 && border_bgra[3] > 0 {
            (f32::from(config.overview_workspace_border_width) * dpi_scale / ZOOM)
                .round()
                .max(1.0) as i32
        } else {
            0
        };
        let corner = card_corner(config, scale);
        CardFrameKey {
            border_width_px,
            border_bgra,
            corner_tenths: (corner * 10.0).round() as i32,
            is_active,
        }
    }

    fn frames_match(&self, config: &HybridCompositorConfig, scale: SnapshotScale) -> bool {
        self.cards.len() == self.board.workspaces.len()
            && self
                .cards
                .iter()
                .enumerate()
                .all(|(i, card)| card.frame_key == Some(self.card_frame_key(i, scale, config)))
    }

    fn labels_match(&self, config: &HybridCompositorConfig, scale: SnapshotScale) -> bool {
        self.labels_config_key == Some((config.overview_show_workspace_names, scale.dpi_x.max(96)))
    }

    /// One full-bleed desktop card and crisp visible-area border for each workspace.
    fn deal(
        &mut self,
        dev: &SharedCompositorDevice,
        scale: SnapshotScale,
        config: &HybridCompositorConfig,
    ) -> Result<()> {
        let (area, count) = (self.board.area, self.board.workspaces.len());
        for card in self.cards.drain(count.min(self.cards.len())..) {
            unsafe { self.cards_layer.RemoveVisual(&card.visual)? };
        }
        let hwnd = HWND(self.window.raw_handle() as *mut _);
        let corner = card_corner(config, scale);
        let radius = if self.is_near { 0.0 } else { corner };
        while self.cards.len() < count {
            let visual = unsafe { dev.dcomp.CreateVisual()? };
            let desktop_visual = unsafe { dev.dcomp.CreateVisual()? };
            let border_visual = unsafe { dev.dcomp.CreateVisual()? };
            let floor = colored(dev, [0, 0, 0, 255], (area.width, area.height))?;
            let wallpaper = stage::desktop_window()
                .and_then(|source| MonitorStage::register_wallpaper(dev, hwnd, source, area));
            let clip = round_clip(dev, (area.width, area.height), &Glide::rest(radius))?;
            unsafe {
                border_visual.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
                if self.is_near {
                    let hidden = dev.dcomp.CreateEffectGroup()?;
                    hidden.SetOpacity2(0.0)?;
                    border_visual.SetEffect(&hidden)?;
                }
                desktop_visual.AddVisual(&floor, false, None)?;
                if let Some((picture, _)) = &wallpaper {
                    desktop_visual.AddVisual(picture, false, None)?;
                }
                desktop_visual.SetClip(&clip)?;
                visual.AddVisual(&desktop_visual, false, None)?;
                visual.AddVisual(&border_visual, false, None)?;
                self.cards_layer.AddVisual(&visual, false, None)?;
            }
            self.cards.push(Card {
                visual,
                desktop_visual,
                border_visual,
                frame_border: None,
                frame_key: None,
                _wallpaper: wallpaper.map(|(_, thumb)| thumb),
            });
        }
        let frame_keys: Vec<_> = (0..count)
            .map(|i| self.card_frame_key(i, scale, config))
            .collect();
        let origins: Vec<_> = (0..count).map(|i| self.board.origin(i)).collect();
        for (i, card) in self.cards.iter_mut().enumerate() {
            let (x, y) = origins[i];
            let frame_key = frame_keys[i];
            if card.frame_key != Some(frame_key) {
                unsafe {
                    card.border_visual.RemoveAllVisuals()?;
                }
                card.frame_border = None;
                if frame_key.border_width_px > 0 && frame_key.border_bgra[3] > 0 {
                    let border = HollowBorder::new(
                        dev,
                        (area.width, area.height),
                        frame_key.border_width_px,
                        corner,
                        frame_key.border_bgra,
                    )?;
                    unsafe { card.border_visual.AddVisual(&border.visual, false, None)? };
                    card.frame_border = Some(border);
                }
                if !self.is_near
                    && card
                        .frame_key
                        .is_some_and(|prev| prev.corner_tenths != frame_key.corner_tenths)
                {
                    let clip = round_clip(dev, (area.width, area.height), &Glide::rest(corner))?;
                    unsafe { card.desktop_visual.SetClip(&clip)? };
                }
                card.frame_key = Some(frame_key);
            }
            unsafe {
                card.visual.SetOffsetX2(x as f32)?;
                card.visual.SetOffsetY2(y as f32)?;
            }
        }
        Ok(())
    }

    /// Makes the desktop corners round while everything gets smaller, and the other way round.
    fn round_cards(
        &self,
        dev: &SharedCompositorDevice,
        scale: SnapshotScale,
        config: &HybridCompositorConfig,
        from_openness: f32,
        motion: Motion,
    ) -> Result<()> {
        let full = card_corner(config, scale);
        let ends = if self.is_near {
            (full * from_openness, 0.0)
        } else {
            (full * from_openness, full)
        };
        let radius = Glide::new(&dev.dcomp, Some((motion.timing, motion.begin)), ends)?;
        let area = self.board.area;
        for card in &self.cards {
            let clip = round_clip(dev, (area.width, area.height), &radius)?;
            unsafe { card.desktop_visual.SetClip(&clip)? };
        }
        Ok(())
    }

    /// Mounts, updates, or clears workspace name labels beneath each workspace card.
    fn sync_labels(
        &mut self,
        dev: &SharedCompositorDevice,
        scale: SnapshotScale,
        config: &HybridCompositorConfig,
    ) -> Result<()> {
        let count = self.board.workspaces.len();
        let dpi = scale.dpi_x.max(96);
        let dpi_scale = dpi as f32 / 96.0;
        let area = self.board.area;
        let top_gap_world = (WORKSPACE_LABEL_TOP_GAP_LOGICAL_PX * dpi_scale / ZOOM).round() as i32;
        let max_width_px = (area.width as f32 * ZOOM).round().max(1.0) as i32;
        let inv_zoom = 1.0 / ZOOM;

        for old in self.labels.drain(count.min(self.labels.len())..).flatten() {
            let _ = unsafe { self.labels_layer.RemoveVisual(&old.visual) };
        }
        self.labels.resize_with(count, || None);

        for i in 0..count {
            let wanted_name = if config.overview_show_workspace_names {
                self.board
                    .workspace_names
                    .get(i)
                    .and_then(|n| n.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let Some(name) = wanted_name else {
                if let Some(old) = self.labels[i].take() {
                    let _ = unsafe { self.labels_layer.RemoveVisual(&old.visual) };
                }
                continue;
            };
            let is_active = i == self.board.active;
            let origin = self.board.origin(i);
            let target_offset = (
                origin.0 as f32,
                (origin.1 + area.height + top_gap_world) as f32,
            );
            if let Some(existing) = self.labels[i].as_mut()
                && existing.name == name
                && existing.is_active == is_active
                && existing.dpi == dpi
                && existing.max_width_px == max_width_px
            {
                if (existing.offset.0 - target_offset.0).abs() > 0.01
                    || (existing.offset.1 - target_offset.1).abs() > 0.01
                {
                    let place = Place::new(&dev.dcomp, &existing.visual)?;
                    place.set(
                        Axis::X,
                        &Glide::rest(target_offset.0),
                        &Glide::rest(inv_zoom),
                    )?;
                    place.set(
                        Axis::Y,
                        &Glide::rest(target_offset.1),
                        &Glide::rest(inv_zoom),
                    )?;
                    existing.offset = target_offset;
                }
                continue;
            }
            if let Some(old) = self.labels[i].take() {
                let _ = unsafe { self.labels_layer.RemoveVisual(&old.visual) };
            }
            let sprite = paint_workspace_label(name, max_width_px, dpi, is_active);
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
            let visual = unsafe { dev.dcomp.CreateVisual()? };
            let place = Place::new(&dev.dcomp, &visual)?;
            place.set(
                Axis::X,
                &Glide::rest(target_offset.0),
                &Glide::rest(inv_zoom),
            )?;
            place.set(
                Axis::Y,
                &Glide::rest(target_offset.1),
                &Glide::rest(inv_zoom),
            )?;
            unsafe {
                visual.SetContent(&surface)?;
                visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                self.labels_layer.AddVisual(&visual, false, None)?;
            }
            self.labels[i] = Some(WorkspaceLabel {
                name: name.to_owned(),
                is_active,
                dpi,
                max_width_px,
                offset: target_offset,
                visual,
                _surface: surface,
            });
        }
        self.labels_config_key = Some((config.overview_show_workspace_names, dpi));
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

    fn ring_key(
        &self,
        config: &HybridCompositorConfig,
        known: &EdgeFills,
        scale: SnapshotScale,
    ) -> Option<RingKey> {
        let width_logical = config.overview_focused_border_width;
        if width_logical == 0 {
            return None;
        }
        let focused = self
            .panes
            .iter()
            .find(|s| s.has_focus && Win32Backend::root_owner(s.pane.hwnd) == s.pane.hwnd)?;
        let bgra = if known.is_stacked(focused.pane.window) {
            config.stacked_focused_border_bgra
        } else {
            config.focused_border_bgra
        };
        if bgra[3] == 0 {
            return None;
        }
        let dpi_scale = scale.dpi_x.max(96) as f32 / 96.0;
        let (sx, sy) = self.board.inset_scales(false);
        let effective_zoom = ZOOM * (sx + sy) * 0.5;
        let width_px = (f32::from(width_logical) * dpi_scale / effective_zoom)
            .round()
            .max(1.0) as i32;
        let outer_radius = if config.rounded_corners && config.border_radius_logical_px > 0 {
            f32::from(config.border_radius_logical_px) * dpi_scale + width_px as f32
        } else {
            0.0
        };
        Some(RingKey {
            around: focused.pane.hwnd,
            size: size(focused.frame),
            bgra,
            width_px,
            radius_tenths: (outer_radius * 10.0).round() as i32,
        })
    }

    fn ring_matches(
        &self,
        config: &HybridCompositorConfig,
        known: &EdgeFills,
        scale: SnapshotScale,
    ) -> bool {
        self.ring.as_ref().map(|r| r.key) == self.ring_key(config, known, scale)
    }

    fn ways(&mut self) -> impl Iterator<Item = &mut Way> {
        let panes = self.panes.iter_mut().map(|shown| &mut shown.way);
        panes.chain([&mut self.camera])
    }

    /// Sets the clocks of everything that was to begin at the `expected` time.
    fn have_begun(&mut self, expected_ns: u64, start_ns: u64) {
        for track in [
            &mut self.openness,
            &mut self.chrome_fade,
            &mut self.label_fade,
        ] {
            track.shift_start(expected_ns, start_ns);
        }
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
        self.deal(tools.dev, tools.scale, tools.config)?;
        let to = board.camera(self.is_near);
        if before.camera(self.is_near) != to {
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
        let _ = self.sync_labels(tools.dev, tools.scale, tools.config);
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
            None => self
                .board
                .spot_for(workspace, pane.place, frame, self.is_near),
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

    /// Puts a hollow ring around the focused window.
    fn mark_focus(&mut self, tools: &Tools) -> Result<()> {
        let wanted = self.ring_key(tools.config, tools.known, tools.scale);
        let focused = wanted.and_then(|key| self.panes.iter().find(|s| s.pane.hwnd == key.around));
        if let Some(ring) = &self.ring {
            if wanted == Some(ring.key)
                && focused.is_some_and(|s| unsafe {
                    // Another picture of the window has taken it away.
                    s.holder.RemoveVisual(&ring.border.visual).is_ok()
                        && s.holder.AddVisual(&ring.border.visual, true, None).is_ok()
                })
            {
                return Ok(());
            }
            let old = self.panes.iter().find(|s| s.pane.hwnd == ring.key.around);
            if let Some(old) = old {
                let _ = unsafe { old.holder.RemoveVisual(&ring.border.visual) };
            }
        }
        self.ring = None;
        let (Some(focused), Some(key)) = (focused, wanted) else {
            return Ok(());
        };
        let dev = tools.dev;
        let ring_world = key.width_px;
        let whole = (key.size.0 + 2 * ring_world, key.size.1 + 2 * ring_world);
        let outer_radius = key.radius_tenths as f32 / 10.0;
        // Tuck 1 world px under the window edge to close curved AA seams while keeping the interior hollow.
        let border = HollowBorder::new(dev, whole, ring_world + 1, outer_radius, key.bgra)?;
        unsafe {
            border.visual.SetOffsetX2(-ring_world as f32)?;
            border.visual.SetOffsetY2(-ring_world as f32)?;
            if self.is_near {
                let hidden = dev.dcomp.CreateEffectGroup()?;
                hidden.SetOpacity2(0.0)?;
                border.visual.SetEffect(&hidden)?;
            }
            focused.holder.AddVisual(&border.visual, true, None)?;
        }
        self.ring = Some(Ring { key, border });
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

            // Compute this pane's resting screen rect at the active Overview camera from its target
            // world spot (which already incorporates inner padding and off-screen column clearance).
            let pane_screen = Rect::new(
                area.x + (shown.way.to.x * rest_camera.across + rest_camera.x).round() as i32,
                area.y + (shown.way.to.y * rest_camera.down + rest_camera.y).round() as i32,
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
        let target_openness = if is_near { 0.0 } else { 1.0 };
        let (from_openness, to_openness) = self.openness.retarget(
            motion.timing.start_ns,
            motion.timing.duration_ns,
            target_openness,
        );
        self.is_near = is_near;
        self.phase = if is_near { Phase::Zooms } else { Phase::Open };
        self.window.hear(!is_near);
        let to = self.board.camera(is_near);
        self.camera.send(tools.dev, &self.world, to, motion)?;
        for shown in &mut self.panes {
            if shown.is_held {
                continue;
            }
            let spot = self
                .board
                .spot_for(shown.workspace, shown.pane.place, shown.frame, is_near);
            if shown.way.to != spot {
                shown.way.send(tools.dev, &shown.holder, spot, motion)?;
            }
        }
        self.round_cards(tools.dev, tools.scale, tools.config, from_openness, motion)?;
        let dcomp = &tools.dev.dcomp;
        let full_fade = Fade {
            begin: motion.begin,
            wait_ns: 0,
            duration_ns: motion.timing.duration_ns,
        };
        let chrome_ends = self.chrome_fade.retarget(
            motion.timing.start_ns,
            motion.timing.duration_ns,
            to_openness,
        );
        for card in &self.cards {
            let effect = win_sched::opacity_ease(dcomp, full_fade, chrome_ends)?;
            unsafe { card.border_visual.SetEffect(&effect)? };
        }
        if let Some((blur, sigma)) = &self.backdrop_blur {
            let blur_ends = (*sigma * from_openness, *sigma * to_openness);
            let glide = Glide::new(dcomp, Some((motion.timing, motion.begin)), blur_ends)?;
            unsafe {
                match &glide.curve {
                    Some(curve) => blur.SetStandardDeviation(curve)?,
                    None => blur.SetStandardDeviation2(glide.end)?,
                }
            }
        }
        let label_dur_ns = if is_near {
            (motion.timing.duration_ns / 2).max(1)
        } else {
            motion.timing.duration_ns
        };
        let label_fade = Fade {
            begin: motion.begin,
            wait_ns: 0,
            duration_ns: label_dur_ns,
        };
        let label_ends =
            self.label_fade
                .retarget(motion.timing.start_ns, label_dur_ns, to_openness);
        let label_effect = win_sched::opacity_ease(dcomp, label_fade, label_ends)?;
        unsafe { self.labels_layer.SetEffect(&label_effect)? };
        if let Some(ring) = &self.ring {
            let effect = win_sched::opacity_ease(dcomp, full_fade, chrome_ends)?;
            unsafe { ring.border.visual.SetEffect(&effect)? };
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
            match View::new(&self.dev, board, stage, &self.config) {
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
            if view.is_right(board, &wanted)
                && view.ring_matches(&self.config, &self.edge_fills, scale)
                && view.frames_match(&self.config, scale)
                && view.labels_match(&self.config, scale)
            {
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
        let openness = view.openness.now(now_ns);
        Some(board.hit_at(camera, (at.0 - area.x, at.1 - area.y), &panes, openness))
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
            workspace_names: vec![None, None, None],
            card_pad_world: 0,
            label_gap_world: 0,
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

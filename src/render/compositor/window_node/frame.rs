//! The border and the shadow that Windows draws around a window.
//!
//! The overlay covers the real windows while their tiles move. Without this copy,
//! every window would lose its round border and its shadow in one frame and get
//! them back in another when the overlay goes away.
//!
//! Both are cut into nine slices. The corners keep their size, and the runs between
//! them stretch with the tile, on the same curve as its edges.

/// What decides how Windows draws a window's frame.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct FrameLook {
    /// The scale of the frame. It can differ from the display's, because an app that
    /// changes displays may keep the frame it was opened with.
    pub dpi: u32,
    /// Windows draws neither border nor shadow around a fullscreen or region window.
    pub framed: bool,
    pub rounded: bool,
    /// Windows with a dark title bar cast a stronger shadow.
    pub dark: bool,
    pub active: bool,
    pub border_bgra: [u8; 4],
}

impl FrameLook {
    fn scale(self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    pub fn border_px(self) -> i32 {
        self.scale().round() as i32
    }

    /// How far the content stays inside the tile, so that it ends below the border.
    pub fn inset_px(self) -> f32 {
        if self.framed {
            self.border_px() as f32 / 2.0
        } else {
            0.0
        }
    }

    pub fn radius_px(self) -> f32 {
        if self.rounded && self.framed {
            CORNER_LOGICAL_PX * self.scale()
        } else {
            0.0
        }
    }
}

const CORNER_LOGICAL_PX: f32 = 8.0;

/// The corner of a real window, as measured on the screen.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Corner {
    Round {
        dpi: u32,
    },
    Square,
    /// Something else, or nothing that could be recognized.
    Unknown,
}

impl Corner {
    /// `run_px` is where the solid run of the top border starts.
    pub fn from_run(run_px: Option<i32>) -> Self {
        match run_px {
            Some(0..=2) => Self::Square,
            Some(px) => frame_dpi(px).map_or(Self::Unknown, |dpi| Self::Round { dpi }),
            None => Self::Unknown,
        }
    }
}

/// Finds the scale of a frame from the solid run of its top border: it starts where
/// the round corner ends. `None` if the window has no round corner of a known size.
fn frame_dpi(corner_px: i32) -> Option<u32> {
    [96u32, 120, 144, 168, 192, 216, 240, 288]
        .into_iter()
        .map(|dpi| (dpi, (dpi / 12) as i32 - corner_px))
        // Antialiasing can make the run seem to start a pixel early.
        .filter(|(_, early)| (0..=1).contains(early))
        .min_by_key(|&(_, early)| early)
        .map(|(dpi, _)| dpi)
}

/// A black rectangle the size of the window, blurred. Lengths are logical pixels.
#[derive(Copy, Clone)]
struct Blur {
    alpha: f32,
    sigma: f32,
    /// How far it lies below the window.
    down: f32,
    /// How much larger than the window it is, on each side.
    spread: f32,
}

/// Fitted to the shadows of Windows 11 at 125 % and 175 %, to within 2 % of white.
const fn blurs(dark: bool, active: bool) -> [Blur; 2] {
    const fn blur(alpha: f32, sigma: f32, down: f32, spread: f32) -> Blur {
        Blur {
            alpha,
            sigma,
            down,
            spread,
        }
    }
    match (dark, active) {
        (false, false) => [blur(0.153, 20.8, 37.4, -4.5), blur(0.104, 5.9, 1.6, 2.0)],
        (false, true) => [blur(0.212, 20.3, 38.5, -4.3), blur(0.136, 12.4, 2.5, 5.6)],
        (true, false) => [blur(0.285, 20.0, 37.6, -3.6), blur(0.260, 6.1, 1.9, 2.1)],
        (true, true) => [blur(0.456, 20.7, 36.6, -3.8), blur(0.281, 10.7, 1.2, 7.1)],
    }
}

/// The share of a normal distribution below `z`.
fn below(z: f32) -> f32 {
    // Abramowitz and Stegun 7.1.26, good to 1e-7.
    let x = z / std::f32::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let tail = ((((1.061_405_4 * t - 1.453_152) * t + 1.421_413_7) * t - 0.284_496_7) * t
        + 0.254_829_6)
        * t
        * (-x * x).exp();
    let erf = if x < 0.0 { tail - 1.0 } else { 1.0 - tail };
    0.5 * (1.0 + erf)
}

/// Where a slice lies along one axis.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum Part {
    Start,
    Run,
    End,
}

const PARTS: [Part; 3] = [Part::Start, Part::Run, Part::End];

/// How far the slices at the two ends of an axis reach out of the window and into it.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct Ends {
    outside: (i32, i32),
    inside: (i32, i32),
}

impl Ends {
    fn len(self, part: Part) -> i32 {
        match part {
            Part::Start => self.outside.0 + self.inside.0,
            Part::Run => 1,
            Part::End => self.inside.1 + self.outside.1,
        }
    }

    /// The offset of a slice from the window's own start and the length of a run.
    fn place(self, part: Part, tile: f32) -> (f32, f32) {
        let run = tile - (self.inside.0 + self.inside.1) as f32;
        match part {
            Part::Start => (-self.outside.0 as f32, 1.0),
            Part::Run => (self.inside.0 as f32, run.max(0.0)),
            Part::End => (tile - self.inside.1 as f32, 1.0),
        }
    }

    /// How far the middle of a pixel lies inside the nearest edge of the window.
    fn depth(self, part: Part, at: i32) -> f32 {
        match part {
            Part::Start => (at - self.outside.0) as f32 + 0.5,
            Part::Run => f32::INFINITY,
            Part::End => (self.inside.1 - at) as f32 - 0.5,
        }
    }
}

/// Alpha of the shadow, from 0 to 1, for the depth below each edge.
struct ShadowShape {
    blurs: [Blur; 2],
    scale: f32,
}

impl ShadowShape {
    fn new(look: FrameLook) -> Self {
        Self {
            blurs: blurs(look.dark, look.active),
            scale: look.scale(),
        }
    }

    /// Slices that hold everything but the last 0.1 % of each blur.
    fn ends(&self) -> (Ends, Ends) {
        let far = |length: &dyn Fn(Blur) -> f32| {
            let most = self.blurs.iter().map(|&b| length(b)).fold(1.0, f32::max);
            (most * self.scale).ceil() as i32
        };
        let side = far(&|b| b.spread + 3.0 * b.sigma);
        let side_in = far(&|b| 3.0 * b.sigma - b.spread);
        let across = Ends {
            outside: (side, side),
            inside: (side_in, side_in),
        };
        let down = Ends {
            outside: (
                far(&|b| b.spread - b.down + 3.0 * b.sigma),
                far(&|b| b.spread + b.down + 3.0 * b.sigma),
            ),
            inside: (
                far(&|b| 3.0 * b.sigma - b.spread + b.down),
                far(&|b| 3.0 * b.sigma - b.spread - b.down),
            ),
        };
        (across, down)
    }

    /// How much of each blur reaches a column of pixels.
    fn column(&self, x: f32) -> [f32; 2] {
        self.blurs
            .map(|b| below((x / self.scale + b.spread) / b.sigma))
    }

    fn row(&self, row: Part, y: f32) -> [f32; 2] {
        self.blurs.map(|b| {
            let lower = if row == Part::End { b.down } else { -b.down };
            below((y / self.scale + lower + b.spread) / b.sigma)
        })
    }

    /// Alpha where a column and a row meet.
    fn alpha(&self, column: [f32; 2], row: [f32; 2]) -> f32 {
        let clear = (0..2).fold(1.0, |clear, i| {
            clear * (1.0 - self.blurs[i].alpha * column[i] * row[i])
        });
        1.0 - clear
    }
}

/// How much of a pixel the border covers, from 0 to 1.
fn border_cover(x: f32, y: f32, radius: f32, thick: f32) -> f32 {
    let inside = |x: f32, y: f32, radius: f32| {
        x >= 0.0
            && y >= 0.0
            && (x >= radius
                || y >= radius
                || (radius - x).powi(2) + (radius - y).powi(2) <= radius * radius)
    };
    const STEPS: i32 = 8;
    let step = |i: i32| (i as f32 + 0.5) / STEPS as f32 - 0.5;
    let hits = (0..STEPS * STEPS)
        .filter(|i| {
            let (x, y) = (x + step(i % STEPS), y + step(i / STEPS));
            inside(x, y, radius) && !inside(x - thick, y - thick, (radius - thick).max(0.0))
        })
        .count();
    hits as f32 / (STEPS * STEPS) as f32
}

#[cfg(windows)]
pub use visuals::*;

#[cfg(windows)]
mod visuals {
    use super::*;
    use crate::render::compositor::edge_fill::{Pixel, color_surface};
    use crate::render::compositor::scheduler::win_sched;
    use crate::render::d3d11::D3d11Context;
    use crate::timeline::SlideTiming;
    use std::collections::HashMap;
    use std::rc::Rc;
    use windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionDesktopDevice,
        IDCompositionScaleTransform, IDCompositionSurface, IDCompositionVisual2,
    };
    use windows::core::Result;

    /// The pictures of one shadow or border.
    struct Skin {
        across: Ends,
        down: Ends,
        slices: Vec<((Part, Part), IDCompositionSurface)>,
    }

    impl Skin {
        fn new(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            (across, down): (Ends, Ends),
            paint: impl Fn((Part, i32), (Part, i32)) -> Pixel,
        ) -> Result<Self> {
            let mut slices = Vec::with_capacity(8);
            for row in PARTS {
                for col in PARTS {
                    // The window itself covers the middle.
                    if (col, row) == (Part::Run, Part::Run) {
                        continue;
                    }
                    let (w, h) = (across.len(col), down.len(row));
                    let px: Vec<Pixel> = (0..w * h)
                        .map(|i| paint((col, i % w), (row, i / w)))
                        .collect();
                    let surface = color_surface(gpu, device, &px, false, w as u32, h as u32)?;
                    slices.push(((col, row), surface));
                }
            }
            Ok(Self {
                across,
                down,
                slices,
            })
        }

        fn shadow(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
        ) -> Result<Self> {
            let shape = ShadowShape::new(look);
            let (across, down) = shape.ends();
            let columns = PARTS.map(|part| {
                let depths = (0..across.len(part)).map(|i| across.depth(part, i));
                depths.map(|x| shape.column(x)).collect::<Vec<_>>()
            });
            let rows = PARTS.map(|part| {
                let depths = (0..down.len(part)).map(|i| down.depth(part, i));
                depths.map(|y| shape.row(part, y)).collect::<Vec<_>>()
            });
            Self::new(gpu, device, (across, down), |(col, x), (row, y)| {
                let (x, y) = (
                    columns[col as usize][x as usize],
                    rows[row as usize][y as usize],
                );
                Pixel::from((shape.alpha(x, y) * 255.0).round() as u8) << 24
            })
        }

        fn border(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
        ) -> Result<Self> {
            let (radius, thick) = (look.radius_px(), look.border_px() as f32);
            let corner = radius.max(thick).ceil() as i32 + 1;
            let ends = Ends {
                outside: (0, 0),
                inside: (corner, corner),
            };
            Self::new(gpu, device, (ends, ends), |(col, x), (row, y)| {
                let (x, y) = (ends.depth(col, x), ends.depth(row, y));
                let cover = border_cover(x, y, radius, thick);
                let part = |v: u8| Pixel::from((f32::from(v) * cover).round() as u8);
                let [b, g, r, _] = look.border_bgra;
                part(b) | part(g) << 8 | part(r) << 16 | part(255) << 24
            })
        }
    }

    /// Shadows and borders that were drawn before. A desktop has only a few.
    #[derive(Default)]
    pub struct FrameSkins {
        shadows: HashMap<(u32, bool, bool), Rc<Skin>>,
        borders: HashMap<(u32, bool, [u8; 4]), Rc<Skin>>,
    }

    impl FrameSkins {
        /// Surfaces belong to a graphics device.
        pub fn clear(&mut self) {
            self.shadows.clear();
            self.borders.clear();
        }

        /// Draws what a window will need, so that its first motion does not have to.
        pub fn prepare(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
        ) {
            let _ = self.get(gpu, device, look);
        }

        fn get(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
        ) -> Result<(Rc<Skin>, Rc<Skin>)> {
            let key = (look.dpi, look.dark, look.active);
            let shadow = match self.shadows.get(&key) {
                Some(skin) => Rc::clone(skin),
                None => {
                    let skin = Rc::new(Skin::shadow(gpu, device, look)?);
                    self.shadows.insert(key, Rc::clone(&skin));
                    skin
                }
            };
            let key = (look.dpi, look.radius_px() > 0.0, look.border_bgra);
            let border = match self.borders.get(&key) {
                Some(skin) => Rc::clone(skin),
                None => {
                    let skin = Rc::new(Skin::border(gpu, device, look)?);
                    self.borders.insert(key, Rc::clone(&skin));
                    skin
                }
            };
            Ok((shadow, border))
        }
    }

    struct Slice {
        part: (Part, Part),
        visual: IDCompositionVisual2,
        scale: IDCompositionScaleTransform,
    }

    /// The visuals that show one skin around a tile.
    struct Slices {
        root: IDCompositionVisual2,
        /// Holds the slices, unless the frame is hidden.
        inner: IDCompositionVisual2,
        shown: std::cell::Cell<bool>,
        slices: Vec<Slice>,
        skin: Option<Rc<Skin>>,
    }

    impl Slices {
        fn new(device: &IDCompositionDesktopDevice) -> Result<Self> {
            let root = unsafe { device.CreateVisual()? };
            let inner = unsafe { device.CreateVisual()? };
            unsafe { root.AddVisual(&inner, false, None)? };
            let mut slices = Vec::with_capacity(8);
            for row in PARTS {
                for col in PARTS {
                    if (col, row) == (Part::Run, Part::Run) {
                        continue;
                    }
                    unsafe {
                        let visual: IDCompositionVisual2 = device.CreateVisual()?;
                        let scale = device.CreateScaleTransform()?;
                        visual.SetTransform(&scale)?;
                        // A run repeats one line of pixels. Filtering would blur it.
                        visual.SetBitmapInterpolationMode(
                            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        )?;
                        inner.AddVisual(&visual, false, None)?;
                        slices.push(Slice {
                            part: (col, row),
                            visual,
                            scale,
                        });
                    }
                }
            }
            Ok(Self {
                root,
                inner,
                shown: std::cell::Cell::new(true),
                slices,
                skin: None,
            })
        }

        fn show(&self, shown: bool) -> Result<()> {
            if self.shown.replace(shown) != shown {
                unsafe {
                    if shown {
                        self.root.AddVisual(&self.inner, false, None)?;
                    } else {
                        self.root.RemoveAllVisuals()?;
                    }
                }
            }
            Ok(())
        }

        fn wear(&mut self, skin: Rc<Skin>) -> Result<()> {
            if self.skin.as_ref().is_some_and(|s| Rc::ptr_eq(s, &skin)) {
                return Ok(());
            }
            for slice in &self.slices {
                let found = skin.slices.iter().find(|(part, _)| *part == slice.part);
                if let Some((_, surface)) = found {
                    unsafe { slice.visual.SetContent(surface)? };
                }
            }
            self.skin = Some(skin);
            Ok(())
        }

        /// `curve` is `None` for a tile that rests at `to`.
        fn place(
            &self,
            device: &IDCompositionDesktopDevice,
            from: (f32, f32),
            to: (f32, f32),
            curve: Option<(SlideTiming, i64)>,
            framed: bool,
        ) -> Result<()> {
            let Some(skin) = &self.skin else {
                return Ok(());
            };
            // The corners of a tiny tile would lie on top of each other.
            let fits = |ends: Ends, len: f32| len >= (ends.inside.0 + ends.inside.1) as f32;
            let size = (from.0.min(to.0), from.1.min(to.1));
            self.show(framed && fits(skin.across, size.0) && fits(skin.down, size.1))?;
            let animation = |a: f32, b: f32| {
                curve
                    .filter(|_| a != b)
                    .map(|(timing, begin)| {
                        win_sched::create_curve_animation(device, timing, begin, a, b)
                    })
                    .transpose()
            };
            // Three slices share every offset and every stretch.
            let axis = |ends: Ends, from: f32, to: f32| -> Result<_> {
                let mut moves = Vec::with_capacity(PARTS.len());
                for part in PARTS {
                    let (a, b) = (ends.place(part, from), ends.place(part, to));
                    moves.push((animation(a.0, b.0)?, b.0, animation(a.1, b.1)?, b.1));
                }
                Ok(moves)
            };
            let columns = axis(skin.across, from.0, to.0)?;
            let rows = axis(skin.down, from.1, to.1)?;
            for slice in &self.slices {
                let (x, x_end, wide, wide_end) = &columns[slice.part.0 as usize];
                let (y, y_end, tall, tall_end) = &rows[slice.part.1 as usize];
                unsafe {
                    match x {
                        Some(x) => slice.visual.SetOffsetX(x)?,
                        None => slice.visual.SetOffsetX2(*x_end)?,
                    }
                    match y {
                        Some(y) => slice.visual.SetOffsetY(y)?,
                        None => slice.visual.SetOffsetY2(*y_end)?,
                    }
                    match wide {
                        Some(wide) => slice.scale.SetScaleX(wide)?,
                        None => slice.scale.SetScaleX2(*wide_end)?,
                    }
                    match tall {
                        Some(tall) => slice.scale.SetScaleY(tall)?,
                        None => slice.scale.SetScaleY2(*tall_end)?,
                    }
                }
            }
            Ok(())
        }
    }

    /// The frame of one tile. The shadow lies below its content and the border above.
    pub struct WindowFrame {
        shadow: Slices,
        border: Slices,
        look: Option<FrameLook>,
    }

    impl WindowFrame {
        pub fn new(device: &IDCompositionDesktopDevice) -> Result<Self> {
            Ok(Self {
                shadow: Slices::new(device)?,
                border: Slices::new(device)?,
                look: None,
            })
        }

        pub fn shadow(&self) -> &IDCompositionVisual2 {
            &self.shadow.root
        }

        pub fn border(&self) -> &IDCompositionVisual2 {
            &self.border.root
        }

        pub fn look(&self) -> Option<FrameLook> {
            self.look
        }

        pub fn wear(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            skins: &mut FrameSkins,
            look: FrameLook,
        ) -> Result<()> {
            if self.look != Some(look) {
                let (shadow, border) = skins.get(gpu, device, look)?;
                self.shadow.wear(shadow)?;
                self.border.wear(border)?;
                self.look = Some(look);
            }
            Ok(())
        }

        pub fn place(&self, device: &IDCompositionDesktopDevice, size: (f32, f32)) -> Result<()> {
            let framed = self.look.is_some_and(|look| look.framed);
            self.shadow.place(device, size, size, None, framed)?;
            self.border.place(device, size, size, None, framed)
        }

        pub(crate) fn animate(
            &self,
            device: &IDCompositionDesktopDevice,
            from: (f32, f32),
            to: (f32, f32),
            timing: SlideTiming,
            begin_qpc: i64,
        ) -> Result<()> {
            let curve = Some((timing, begin_qpc));
            let framed = self.look.is_some_and(|look| look.framed);
            self.shadow.place(device, from, to, curve, framed)?;
            self.border.place(device, from, to, curve, framed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(dpi: u32, dark: bool, active: bool) -> FrameLook {
        FrameLook {
            dpi,
            framed: true,
            rounded: true,
            dark,
            active,
            border_bgra: [0xf8, 0xb8, 0xce, 0xff],
        }
    }

    /// Darkness of white below the shadow, measured on the screen: beside the middle of
    /// the window and below it, at these distances in pixels.
    #[test]
    fn the_shadow_matches_the_one_of_windows() {
        let at = [1, 5, 10, 20, 40];
        for (dpi, dark, active, beside, under) in [
            (120, false, false, [29, 22, 14, 6, 2], [55, 48, 41, 33, 21]),
            (168, false, false, [30, 24, 17, 9, 3], [56, 50, 45, 37, 28]),
            (120, false, true, [42, 36, 28, 15, 3], [78, 71, 66, 54, 31]),
            (168, false, true, [42, 38, 32, 22, 8], [78, 74, 70, 61, 44]),
            (120, true, false, [64, 47, 29, 12, 3], [111, 95, 80, 63, 40]),
            (
                120,
                true,
                true,
                [93, 79, 62, 33, 6],
                [150, 141, 131, 107, 62],
            ),
        ] {
            let shape = ShadowShape::new(look(dpi, dark, active));
            let deep = f32::INFINITY;
            for (i, px) in at.into_iter().enumerate() {
                let out = -(px as f32) + 0.5;
                let (middle, center) = (shape.column(deep), shape.row(Part::Run, deep));
                let side = shape.alpha(shape.column(out), center) * 255.0;
                let low = shape.alpha(middle, shape.row(Part::End, out - 0.5)) * 255.0;
                for (got, seen) in [(side, beside[i]), (low, under[i])] {
                    assert!(
                        (got - seen as f32).abs() <= 12.0,
                        "{dpi} dpi, dark {dark}, active {active}, {px} px: {got:.0} for {seen}"
                    );
                }
            }
        }
    }

    #[test]
    fn slices_meet_and_the_shadow_ends_before_they_do() {
        for dpi in [96, 120, 168, 192] {
            let shape = ShadowShape::new(look(dpi, true, true));
            let (across, down) = shape.ends();
            for (ends, tile) in [(across, 900.0), (down, 700.0)] {
                let (start, _) = ends.place(Part::Start, tile);
                let (run, len) = ends.place(Part::Run, tile);
                let (end, _) = ends.place(Part::End, tile);
                assert_eq!(start + ends.len(Part::Start) as f32, run);
                assert_eq!(run + len, end);
                assert_eq!(
                    end + ends.len(Part::End) as f32,
                    tile + ends.outside.1 as f32
                );
            }
            let deep = f32::INFINITY;
            let (middle, center) = (shape.column(deep), shape.row(Part::Run, deep));
            let last = down.depth(Part::End, down.len(Part::End) - 1);
            let rim = [
                shape.alpha(shape.column(across.depth(Part::Start, 0)), center),
                shape.alpha(middle, shape.row(Part::Start, down.depth(Part::Start, 0))),
                shape.alpha(middle, shape.row(Part::End, last)),
            ];
            assert!(rim.iter().all(|&a| a < 0.5 / 255.0), "{rim:?}");
            // A run repeats what the corner slices end with.
            let last = across.depth(Part::Start, across.len(Part::Start) - 1);
            let above = shape.row(Part::Start, -2.5);
            let step = shape.alpha(shape.column(last), above) - shape.alpha(middle, above);
            assert!(step.abs() < 1.0 / 255.0, "{step}");
        }
    }

    /// The first rows of a real border at 175 %, as shares of its color.
    #[test]
    fn the_border_is_round_and_as_thick_as_the_real_one() {
        let look = look(168, true, true);
        assert_eq!((look.border_px(), look.radius_px()), (2, 14.0));
        assert_eq!(self::look(120, true, true).border_px(), 1);
        let cover = |x: i32, y: i32| border_cover(x as f32 + 0.5, y as f32 + 0.5, 14.0, 2.0);
        assert_eq!(cover(0, 0), 0.0);
        assert_eq!(cover(20, 0), 1.0);
        assert_eq!(cover(20, 1), 1.0);
        assert_eq!(cover(20, 2), 0.0);
        assert!(cover(4, 4) > 0.95);
        for (x, seen) in [(9, 0.27), (10, 0.5), (11, 0.68), (12, 0.83), (13, 0.94)] {
            let got = cover(x, 0);
            assert!((got - seen).abs() < 0.12, "{x}: {got} for {seen}");
            assert_eq!(got, cover(0, x));
        }
    }

    #[test]
    fn a_frame_keeps_the_scale_it_was_drawn_at() {
        assert_eq!(frame_dpi(10), Some(120));
        assert_eq!(frame_dpi(13), Some(168));
        assert_eq!(frame_dpi(14), Some(168));
        assert_eq!(frame_dpi(8), Some(96));
        assert_eq!(frame_dpi(0), None, "square corners");
        assert_eq!(frame_dpi(40), None);
        assert_eq!(Corner::from_run(Some(0)), Corner::Square);
        assert_eq!(Corner::from_run(Some(13)), Corner::Round { dpi: 168 });
        assert_eq!(Corner::from_run(None), Corner::Unknown);
    }
}

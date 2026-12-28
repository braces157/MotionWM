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
    /// Palettes and other tool windows have smaller corners and a faint shadow.
    pub small: bool,
    /// Windows with a dark title bar cast a stronger shadow.
    pub dark: bool,
    pub active: bool,
    pub border_bgra: [u8; 4],
    /// On an HDR display, how bright the window looks at its upper, lower left and lower
    /// right corners, in sixteenths of white.
    pub hdr_page: Option<[u8; 3]>,
    /// One sees through the window, so it cannot hide a part of its shadow.
    pub is_glass: bool,
}

impl FrameLook {
    fn scale(self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    pub fn border_px(self) -> i32 {
        self.scale().round() as i32
    }

    /// How far the content stays inside the tile, so that it ends below the border. It would
    /// shine through one that is not opaque, so there it ends just before the next pixel.
    pub fn inset_px(self) -> f32 {
        match (self.framed, self.border_bgra[3]) {
            (false, _) | (_, 0) => 0.0,
            (true, u8::MAX) => self.border_px() as f32 / 2.0,
            (true, _) => self.border_px() as f32 - 0.25,
        }
    }

    pub fn radius_px(self) -> f32 {
        match (self.rounded && self.framed, self.small) {
            (false, _) => 0.0,
            (true, false) => CORNER_LOGICAL_PX * self.scale(),
            (true, true) => CORNER_LOGICAL_PX / 2.0 * self.scale(),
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

/// Windows draws a shadow only once, around a small square window of this size in logical
/// pixels. Around a real one it keeps the corners and stretches what lies between them,
/// with all its shades. So a shadow gets darker down to the lower edge of any window.
const SMALL: f32 = 64.7;
/// This much of a corner inside the window keeps its size.
const KEPT: f32 = 9.5;
/// The shadow ends before this distance from the window, in logical pixels.
const REACH: f32 = 64.0;
/// How many pixels are stretched. The shadow has fewer shades there.
const SHADES: i32 = 64;

/// A black square the size of the small window, blurred. Lengths are logical pixels.
#[derive(Copy, Clone)]
struct Blur {
    alpha: f32,
    sigma: f32,
    /// How far it lies below the window.
    down: f32,
    /// How much larger than the window it is, on each side.
    spread: f32,
}

/// Fitted to the shadows of Windows 11 at 125 % and 175 %, around windows of many sizes, to
/// within 1 % of white: one for a light from above, and one for the light all around.
const fn blurs(look: FrameLook) -> [Blur; 2] {
    const fn pair(above: f32, (around, sigma, spread): (f32, f32, f32)) -> [Blur; 2] {
        [
            Blur {
                alpha: above,
                sigma: 20.9,
                down: 32.0,
                spread: 0.0,
            },
            Blur {
                alpha: around,
                sigma,
                down: 2.0,
                spread,
            },
        ]
    }
    if look.small {
        let blur = Blur {
            alpha: 0.107,
            sigma: 4.85,
            down: 9.8,
            spread: -1.1,
        };
        return [blur, Blur { alpha: 0.0, ..blur }];
    }
    match (look.dark, look.active) {
        (false, false) => pair(0.187, (0.165, 7.3, -0.9)),
        (false, true) => pair(0.276, (0.221, 14.1, -0.4)),
        (true, false) => pair(0.362, (0.433, 7.6, -1.4)),
        (true, true) => pair(0.552, (0.574, 14.3, -0.8)),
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
    inside: i32,
    /// How many pixels the slice between them has before it is stretched.
    run: i32,
}

impl Ends {
    fn len(self, part: Part) -> i32 {
        match part {
            Part::Start => self.outside.0 + self.inside,
            Part::Run => self.run,
            Part::End => self.inside + self.outside.1,
        }
    }

    /// The offset of a slice from the window's own start and how far it is stretched.
    fn place(self, part: Part, tile: f32) -> (f32, f32) {
        let run = tile - 2.0 * self.inside as f32;
        match part {
            Part::Start => (-self.outside.0 as f32, 1.0),
            Part::Run => (self.inside as f32, run.max(0.0) / self.run as f32),
            Part::End => (tile - self.inside as f32, 1.0),
        }
    }

    /// How far the middle of a pixel lies inside the nearest edge of the window.
    fn depth(self, part: Part, at: i32) -> f32 {
        match part {
            Part::Start => (at - self.outside.0) as f32 + 0.5,
            Part::Run => f32::INFINITY,
            Part::End => (self.inside - at) as f32 - 0.5,
        }
    }

    /// Where the middle of a pixel lies in the small window, from its upper or left edge.
    fn spot(self, part: Part, at: i32, scale: f32) -> f32 {
        let kept = self.inside as f32 / scale;
        match part {
            Part::Start => self.depth(part, at) / scale,
            Part::Run => kept + (at as f32 + 0.5) / self.run as f32 * (SMALL - 2.0 * kept),
            Part::End => SMALL - self.depth(part, at) / scale,
        }
    }
}

/// Alpha of the shadow around the small window, from 0 to 1.
struct ShadowShape {
    blurs: [Blur; 2],
    scale: f32,
}

/// Whatever is this far to the right of a display casts no shadow on it.
pub(crate) fn shadow_reach(dpi: u32) -> i32 {
    (REACH * dpi as f32 / 96.0).ceil() as i32
}

impl ShadowShape {
    fn new(look: FrameLook) -> Self {
        Self {
            blurs: blurs(look),
            scale: look.scale(),
        }
    }

    /// Slices that hold everything but the last 0.1 % of each blur.
    fn ends(&self) -> (Ends, Ends) {
        let far = |length: &dyn Fn(Blur) -> f32| {
            let most = self.blurs.iter().map(|&b| length(b)).fold(1.0, f32::max);
            (most * self.scale).ceil() as i32
        };
        let ends = |outside| Ends {
            outside,
            inside: (KEPT * self.scale).round() as i32,
            run: SHADES,
        };
        let side = far(&|b| b.spread + 3.0 * b.sigma);
        let up = far(&|b| b.spread - b.down + 3.0 * b.sigma);
        let low = far(&|b| b.spread + b.down + 3.0 * b.sigma);
        (ends((side, side)), ends((up, low)))
    }

    /// How much of each blur reaches a column of the small window.
    fn column(&self, x: f32) -> [f32; 2] {
        self.blurs.map(|b| Self::share(b, x))
    }

    fn row(&self, y: f32) -> [f32; 2] {
        self.blurs.map(|b| Self::share(b, y - b.down))
    }

    fn share(b: Blur, at: f32) -> f32 {
        below((at + b.spread) / b.sigma) - below((at - SMALL - b.spread) / b.sigma)
    }

    /// Alpha where a column and a row meet.
    fn alpha(&self, column: [f32; 2], row: [f32; 2]) -> f32 {
        let clear = (0..2).fold(1.0, |clear, i| {
            clear * (1.0 - self.blurs[i].alpha * column[i] * row[i])
        });
        1.0 - clear
    }
}

/// How much of a pixel lies inside the outline of the window, from 0 to 1.
fn window_cover(x: f32, y: f32, radius: f32) -> f32 {
    let joints: &[f32] = if radius > 12.0 {
        &[0.0, 11.25, 22.5, 33.75, 45.0]
    } else {
        &[0.0, 11.25, 22.5, 45.0]
    };
    round_cover(x, y, radius, joints)
}

/// The same for the page, which fills what the border leaves.
fn page_cover(x: f32, y: f32, radius: f32, thick: f32) -> f32 {
    let radius = (radius - thick).max(0.0);
    round_cover(x - thick, y - thick, radius, &[0.0, 22.5, 45.0])
}

/// Windows draws a round corner with straight pieces. They meet at these angles, in degrees
/// from both edges, and fade out over one pixel.
fn round_cover(x: f32, y: f32, radius: f32, joints: &[f32]) -> f32 {
    let (x, y) = (radius - x, radius - y);
    let (far, near) = (x.max(y), x.min(y));
    let pieces = joints.windows(2).filter(|_| near > 0.0);
    let inside_piece = pieces.map(|piece| {
        let (from, to) = (piece[0].to_radians(), piece[1].to_radians());
        let (sin, cos) = ((from + to) / 2.0).sin_cos();
        radius * ((to - from) / 2.0).cos() - (far * cos + near * sin)
    });
    let inside_edge = radius - far;
    (inside_piece.fold(inside_edge, f32::min) + 0.5).clamp(0.0, 1.0)
}

/// How much of a color one sees on an HDR display where it covers this share of a pixel.
/// `light` tells how bright it is. Windows mixes in linear light there. To make up for the
/// difference, dark colors count for more and bright ones for less. The numbers were fitted
/// to patches on the screen.
fn seen_on_hdr(share: f32, light: f32) -> f32 {
    let more = 0.945 - 1.76 * light - (0.111 + 0.03 * light) * share;
    share + share * (1.0 - share) * more
}

/// How strong the border has to be in a pixel that it shares with the page. Windows draws
/// the page over the border. Here the border lies above, and has to look the same.
/// `hdr` tells how bright the page and the border are.
fn shared_with_page(page: f32, hdr: Option<(f32, f32)>) -> f32 {
    let Some((page_light, border_light)) = hdr else {
        return 1.0 - page;
    };
    let wanted = 1.0 - seen_on_hdr(page, page_light);
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..12 {
        let middle = (low + high) / 2.0;
        if seen_on_hdr(middle, border_light) < wanted {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

#[cfg(windows)]
pub use visuals::*;

#[cfg(windows)]
mod visuals {
    use super::super::place::{Axis, Glide, Place};
    use super::*;
    use crate::render::compositor::edge_fill::{Pixel, light, paint_colors};
    use crate::render::compositor::scheduler::win_sched::{self, Begin};
    use crate::render::d3d11::D3d11Context;
    use crate::timeline::SlideTiming;
    use std::collections::HashMap;
    use std::rc::Rc;
    use windows::Win32::Graphics::DirectComposition::{
        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionDesktopDevice,
        IDCompositionSurface, IDCompositionVisual2,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };
    use windows::core::Result;

    /// The pictures of one shadow or border.
    struct Skin {
        across: Ends,
        down: Ends,
        slices: Vec<((Part, Part), IDCompositionSurface)>,
    }

    /// The slices around a tile. The window itself covers the middle.
    fn around() -> impl Iterator<Item = (Part, Part)> {
        let all = PARTS
            .into_iter()
            .flat_map(|row| PARTS.map(|col| (col, row)));
        all.filter(|&part| part != (Part::Run, Part::Run))
    }

    fn corners() -> impl Iterator<Item = (Part, Part)> {
        around().filter(|&(col, row)| col != Part::Run && row != Part::Run)
    }

    impl Skin {
        fn new(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            (across, down): (Ends, Ends),
            parts: impl Iterator<Item = (Part, Part)>,
            paint: impl Fn((Part, i32), (Part, i32)) -> Pixel,
        ) -> Result<Self> {
            let mut slices = Vec::with_capacity(8);
            for (col, row) in parts {
                let (w, h) = (across.len(col), down.len(row));
                let px: Vec<Pixel> = (0..w * h)
                    .map(|i| paint((col, i % w), (row, i / w)))
                    .collect();
                let (w, h) = (w as u32, h as u32);
                let (format, alpha) = (DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED);
                let surface = unsafe { device.CreateSurface(w, h, format, alpha)? };
                paint_colors(gpu, &surface, &px, false, w)?;
                slices.push(((col, row), surface));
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
            let radius = look.radius_px();
            let columns = PARTS.map(|part| {
                let spots = (0..across.len(part)).map(|i| across.spot(part, i, shape.scale));
                spots.map(|x| shape.column(x)).collect::<Vec<_>>()
            });
            let rows = PARTS.map(|part| {
                let spots = (0..down.len(part)).map(|i| down.spot(part, i, shape.scale));
                spots.map(|y| shape.row(y)).collect::<Vec<_>>()
            });
            Self::new(
                gpu,
                device,
                (across, down),
                around(),
                |(col, x), (row, y)| {
                    let inside = match look.is_glass {
                        true => window_cover(across.depth(col, x), down.depth(row, y), radius),
                        false => 0.0,
                    };
                    let (x, y) = (
                        columns[col as usize][x as usize],
                        rows[row as usize][y as usize],
                    );
                    let alpha = shape.alpha(x, y) * (1.0 - inside);
                    Pixel::from((alpha * 255.0).round() as u8) << 24
                },
            )
        }

        /// The border, without the pixels in round corners that it shares with the page.
        fn border(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
        ) -> Result<Self> {
            let (radius, thick) = (look.radius_px(), look.border_px() as f32);
            Self::ring(gpu, device, look, around(), |x, y| {
                match page_cover(x, y, radius, thick) {
                    0.0 => window_cover(x, y, radius),
                    _ => 0.0,
                }
            })
        }

        /// Those pixels, next to a page that looks this many sixteenths as bright as white.
        fn shared(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
            page: Option<u8>,
        ) -> Result<Self> {
            let (radius, thick) = (look.radius_px(), look.border_px() as f32);
            let border = Pixel::from(u32::from_le_bytes(look.border_bgra));
            let page_light = |page| (f32::from(page) / 16.0).powi(2);
            let hdr = page.map(|page| (page_light(page), light(border, false, 1.0)));
            Self::ring(gpu, device, look, corners(), |x, y| {
                let page = page_cover(x, y, radius, thick);
                if page > 0.0 && page < 1.0 {
                    shared_with_page(page, hdr)
                } else {
                    0.0
                }
            })
        }

        /// `share` tells how strong the border is at a depth inside the edges of the window.
        fn ring(
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            look: FrameLook,
            parts: impl Iterator<Item = (Part, Part)>,
            share: impl Fn(f32, f32) -> f32,
        ) -> Result<Self> {
            let corner = look.radius_px().max(look.border_px() as f32).ceil() as i32 + 1;
            let ends = Ends {
                outside: (0, 0),
                inside: corner,
                run: 1,
            };
            Self::new(gpu, device, (ends, ends), parts, |(col, x), (row, y)| {
                let [b, g, r, alpha] = look.border_bgra;
                let share = share(ends.depth(col, x), ends.depth(row, y));
                let share = share * f32::from(alpha) / 255.0;
                let part = |v: u8| Pixel::from((f32::from(v) * share).round() as u8);
                part(b) | part(g) << 8 | part(r) << 16 | part(255) << 24
            })
        }

        /// The slices of three skins of the same shape: one for the upper corners, one for
        /// the lower left and one for the lower right.
        fn of_corners(skins: [Rc<Self>; 3]) -> Self {
            let [top, left, right] = &skins;
            let slices = top.slices.iter().enumerate().map(|(i, (part, _))| {
                let skin = match part {
                    (_, Part::Start) => top,
                    (Part::Start, _) => left,
                    _ => right,
                };
                skin.slices[i].clone()
            });
            Self {
                across: top.across,
                down: top.down,
                slices: slices.collect(),
            }
        }
    }

    /// The slices of a skin that was drawn before, or draws it now.
    fn drawn<K: std::hash::Hash + Eq>(
        skins: &mut HashMap<K, Rc<Skin>>,
        key: K,
        draw: impl FnOnce() -> Result<Skin>,
    ) -> Result<Rc<Skin>> {
        use std::collections::hash_map::Entry;
        Ok(match skins.entry(key) {
            Entry::Occupied(known) => Rc::clone(known.get()),
            Entry::Vacant(free) => Rc::clone(free.insert(Rc::new(draw()?))),
        })
    }

    /// Shadows and borders that were drawn before. A desktop has only a few.
    #[derive(Default)]
    pub struct FrameSkins {
        shadows: HashMap<(u32, [bool; 5]), Rc<Skin>>,
        borders: HashMap<BorderKey, Rc<Skin>>,
        /// What borders share with pages of this brightness.
        shared: HashMap<(BorderKey, Option<u8>), Rc<Skin>>,
    }

    /// What a border depends on: scale, round corners, small ones, and color.
    type BorderKey = (u32, [bool; 2], [u8; 4]);

    /// The shadow of a window, its border, and the pixels that border and page share.
    struct Worn {
        shadow: Rc<Skin>,
        border: Rc<Skin>,
        shared: Rc<Skin>,
    }

    impl FrameSkins {
        /// Surfaces belong to a graphics device.
        pub fn clear(&mut self) {
            self.shadows.clear();
            self.borders.clear();
            self.shared.clear();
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
        ) -> Result<Worn> {
            let round = [look.radius_px() > 0.0, look.small];
            let is_cut = [look.is_glass, look.is_glass && round[0]];
            let key = [look.dark, look.active, look.small, is_cut[0], is_cut[1]];
            let key = (look.dpi, key);
            let shadow = drawn(&mut self.shadows, key, || Skin::shadow(gpu, device, look))?;
            let key = (look.dpi, round, look.border_bgra);
            let border = drawn(&mut self.borders, key, || Skin::border(gpu, device, look))?;
            let mut shared = |corner: usize| {
                let page = look.hdr_page.map(|page| page[corner]);
                let draw = || Skin::shared(gpu, device, look, page);
                drawn(&mut self.shared, (key, page), draw)
            };
            let shared = Skin::of_corners([shared(0)?, shared(1)?, shared(2)?]);
            Ok(Worn {
                shadow,
                border,
                shared: Rc::new(shared),
            })
        }
    }

    struct Slice {
        part: (Part, Part),
        visual: IDCompositionVisual2,
        place: Place,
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
        fn new(
            device: &IDCompositionDesktopDevice,
            parts: impl Iterator<Item = (Part, Part)>,
        ) -> Result<Self> {
            let root = unsafe { device.CreateVisual()? };
            let inner = unsafe { device.CreateVisual()? };
            unsafe { root.AddVisual(&inner, false, None)? };
            let mut slices = Vec::with_capacity(8);
            for part in parts {
                unsafe {
                    let visual: IDCompositionVisual2 = device.CreateVisual()?;
                    // Runs end hard at the corners. Filtering would blur that.
                    visual.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    )?;
                    inner.AddVisual(&visual, false, None)?;
                    slices.push(Slice {
                        place: Place::new(device, &visual)?,
                        part,
                        visual,
                    });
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

        fn renew(&mut self, device: &IDCompositionDesktopDevice) -> Result<()> {
            for slice in &mut self.slices {
                slice.place = Place::new(device, &slice.visual)?;
            }
            Ok(())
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
            curve: Option<(SlideTiming, Begin)>,
            framed: bool,
        ) -> Result<()> {
            let Some(skin) = &self.skin else {
                return Ok(());
            };
            // The corners of a tiny tile would lie on top of each other.
            let fits = |ends: Ends, len: f32| len >= 2.0 * ends.inside as f32;
            let size = (from.0.min(to.0), from.1.min(to.1));
            self.show(framed && fits(skin.across, size.0) && fits(skin.down, size.1))?;
            // Three slices share every offset and every stretch.
            let axis = |ends: Ends, from: f32, to: f32| -> Result<_> {
                let mut moves = Vec::with_capacity(PARTS.len());
                for part in PARTS {
                    let (a, b) = (ends.place(part, from), ends.place(part, to));
                    let offset = Glide::new(device, curve, (a.0, b.0))?;
                    moves.push((offset, Glide::new(device, curve, (a.1, b.1))?));
                }
                Ok(moves)
            };
            let columns = axis(skin.across, from.0, to.0)?;
            let rows = axis(skin.down, from.1, to.1)?;
            for slice in &self.slices {
                let (x, width) = &columns[slice.part.0 as usize];
                let (y, height) = &rows[slice.part.1 as usize];
                slice.place.set(Axis::X, x, width)?;
                slice.place.set(Axis::Y, y, height)?;
            }
            Ok(())
        }
    }

    /// The frame of one tile. The shadow lies below its content and the border above.
    pub struct WindowFrame {
        shadow: Slices,
        border: Slices,
        /// Where the border and the page share a pixel. A picture of the window itself has
        /// those pixels already, so this lies between the pictures of the page and that.
        shared: Slices,
        shares: std::cell::Cell<bool>,
        look: Option<FrameLook>,
    }

    impl WindowFrame {
        pub fn new(device: &IDCompositionDesktopDevice) -> Result<Self> {
            Ok(Self {
                shadow: Slices::new(device, around())?,
                border: Slices::new(device, around())?,
                shared: Slices::new(device, corners())?,
                shares: std::cell::Cell::new(true),
                look: None,
            })
        }

        pub fn shadow(&self) -> &IDCompositionVisual2 {
            &self.shadow.root
        }

        pub fn border(&self) -> &IDCompositionVisual2 {
            &self.border.root
        }

        pub fn shared(&self) -> &IDCompositionVisual2 {
            &self.shared.root
        }

        /// Whether the tile shows pictures of its page, and not the window itself.
        pub fn set_shares(&self, shares: bool) -> Result<()> {
            self.shares.set(shares);
            self.shared.show(shares && self.border.shown.get())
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
                let worn = skins.get(gpu, device, look)?;
                self.shadow.wear(worn.shadow)?;
                self.border.wear(worn.border)?;
                self.shared.wear(worn.shared)?;
                self.look = Some(look);
            }
            Ok(())
        }

        /// Prepares it for another motion, see [`Place`].
        pub fn renew(&mut self, device: &IDCompositionDesktopDevice) -> Result<()> {
            self.shadow.renew(device)?;
            self.border.renew(device)?;
            self.shared.renew(device)
        }

        #[cfg(test)]
        pub fn places(&self) -> Vec<Place> {
            let parts = [&self.shadow, &self.border, &self.shared];
            let slices = parts.into_iter().flat_map(|part| &part.slices);
            slices.map(|slice| slice.place.clone()).collect()
        }

        pub fn place(&self, device: &IDCompositionDesktopDevice, size: (f32, f32)) -> Result<()> {
            let framed = self.look.is_some_and(|look| look.framed);
            let bordered = framed && self.look.is_some_and(|look| look.border_bgra[3] > 0);
            self.shadow.place(device, size, size, None, framed)?;
            self.border.place(device, size, size, None, bordered)?;
            let shares = framed && self.shares.get();
            self.shared.place(device, size, size, None, shares)
        }

        /// How strong border and shadow are at the start and at the end of a motion.
        /// `curve` is `None` until it begins.
        pub(crate) fn fade(
            &self,
            device: &IDCompositionDesktopDevice,
            (from, to): (f32, f32),
            curve: Option<(SlideTiming, Begin)>,
        ) -> Result<()> {
            let curve = curve.filter(|_| from != to);
            let parts = [&self.shadow, &self.border, &self.shared].map(|part| &part.root);
            unsafe {
                if from >= 1.0 && curve.is_none() {
                    return parts.into_iter().try_for_each(|part| part.SetEffect(None));
                }
                let effect = device.CreateEffectGroup()?;
                if let Some((timing, begin)) = curve {
                    let fade = win_sched::create_curve_animation(device, timing, begin, from, to)?;
                    win_sched::animate_opacity(&effect, from, &fade)?;
                } else {
                    effect.SetOpacity2(from)?;
                }
                parts
                    .into_iter()
                    .try_for_each(|part| part.SetEffect(&effect))
            }
        }

        pub(crate) fn animate(
            &self,
            device: &IDCompositionDesktopDevice,
            from: (f32, f32),
            to: (f32, f32),
            timing: SlideTiming,
            begin: Begin,
        ) -> Result<()> {
            let curve = Some((timing, begin));
            let framed = self.look.is_some_and(|look| look.framed);
            let bordered = framed && self.look.is_some_and(|look| look.border_bgra[3] > 0);
            self.shadow.place(device, from, to, curve, framed)?;
            self.border.place(device, from, to, curve, bordered)?;
            let shares = framed && self.shares.get();
            self.shared.place(device, from, to, curve, shares)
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
            small: false,
            dark,
            active,
            border_bgra: [0xf8, 0xb8, 0xce, 0xff],
            hdr_page: None,
            is_glass: false,
        }
    }

    /// The shadow at a pixel, counted from the upper left corner of a window. It is black
    /// at 255.
    fn shadow(look: FrameLook, (width, height): (i32, i32), (x, y): (i32, i32)) -> f32 {
        let shape = ShadowShape::new(look);
        let spot = |ends: Ends, at: i32, tile: i32| {
            let (part, i) = if at < ends.inside {
                (Part::Start, at + ends.outside.0)
            } else if at >= tile - ends.inside {
                (Part::End, at - (tile - ends.inside))
            } else {
                let run = tile - 2 * ends.inside;
                (Part::Run, (at - ends.inside) * ends.run / run)
            };
            ends.spot(part, i, shape.scale)
        };
        let (across, down) = shape.ends();
        let (x, y) = (spot(across, x, width), spot(down, y, height));
        shape.alpha(shape.column(x), shape.row(y)) * 255.0
    }

    /// How dark white is around real windows, measured on the screen: beside them from top
    /// to bottom, below them, and above them.
    #[test]
    fn the_shadow_matches_the_one_of_windows() {
        let check = |dpi, (dark, active), size, seen: &[(i32, i32, i32)]| {
            for &(x, y, seen) in seen {
                let got = shadow(look(dpi, dark, active), size, (x, y));
                assert!(
                    (got - seen as f32).abs() <= 3.0,
                    "{dpi} dpi, dark {dark}, active {active}, {size:?} at {x}, {y}: \
                     {got:.0} for {seen}"
                );
            }
        };
        let (light, dark, active) = ((false, false), (true, false), (true, true));
        let size = (686, 593);
        let seen = [(-7, 42, 11), (-7, 294, 18), (341, 600, 45), (341, -6, 9)];
        check(120, light, size, &seen);
        let seen = [(-7, 42, 20), (-7, 294, 32), (341, 600, 70), (341, -6, 19)];
        check(120, (false, true), size, &seen);
        let seen = [(-7, 42, 25), (-7, 294, 38), (341, 600, 90), (341, -6, 20)];
        check(120, dark, size, &seen);
        let seen = [(-7, 42, 46), (-7, 294, 72), (341, 600, 136), (341, -6, 48)];
        check(120, active, size, &seen);
        let size = (682, 591);
        let seen = [(-3, 42, 18), (-3, 294, 26), (339, 594, 53), (339, -6, 10)];
        check(168, light, size, &seen);
        let seen = [(-3, 42, 25), (-3, 294, 39), (339, 594, 75), (339, -6, 22)];
        check(168, (false, true), size, &seen);
        let seen = [(-2, 40, 46), (-2, 145, 62), (-48, 251, 7), (30, 292, 93)];
        check(168, dark, (682, 291), &seen);
        let seen = [(-2, 40, 41), (-2, 595, 62), (-48, 1151, 8), (170, 1214, 64)];
        check(168, dark, (682, 1191), &seen);
        let seen = [(-12, 222, 26), (-12, 921, 26), (30, 892, 96), (141, -6, 26)];
        check(168, dark, (282, 891), &seen);
        let seen = [(-2, 40, 56), (-2, 445, 90), (70, 914, 108), (141, 892, 150)];
        check(168, active, (282, 891), &seen);
    }

    #[test]
    fn slices_meet_and_the_shadow_ends_before_they_do() {
        for dpi in [96, 120, 168, 192] {
            let shape = ShadowShape::new(look(dpi, true, true));
            let (across, down) = shape.ends();
            for (ends, tile) in [(across, 900.0), (down, 700.0)] {
                let (start, _) = ends.place(Part::Start, tile);
                let (run, stretch) = ends.place(Part::Run, tile);
                let (end, _) = ends.place(Part::End, tile);
                assert_eq!(start + ends.len(Part::Start) as f32, run);
                assert_eq!(run + stretch * ends.len(Part::Run) as f32, end);
                assert_eq!(
                    end + ends.len(Part::End) as f32,
                    tile + ends.outside.1 as f32
                );
            }
            let look = look(dpi, true, true);
            let at = |x, y| shadow(look, (900, 700), (x, y));
            let rim = [
                at(-across.outside.0, 600),
                at(450, -down.outside.0),
                at(450, 699 + down.outside.1),
            ];
            assert!(rim.iter().all(|&a| a < 0.5), "{rim:?}");
            assert!(across.outside.0 <= shadow_reach(dpi), "at {dpi} dpi");
            // The stretched shades go on where the corners end.
            let inside = across.inside;
            for (a, b) in [
                (at(inside - 1, 702), at(inside, 702)),
                (at(899 - inside, 702), at(900 - inside, 702)),
                (at(-2, inside - 1), at(-2, inside)),
                (at(-2, 699 - inside), at(-2, 700 - inside)),
            ] {
                assert!((a - b).abs() < 2.5, "{dpi} dpi: {a:.1} next to {b:.1}");
            }
        }
    }

    /// The outline of a real window, as shares of its pixels, measured on the screen.
    #[test]
    fn the_border_is_round_and_as_thick_as_the_real_one() {
        let look = look(168, true, true);
        assert_eq!((look.border_px(), look.radius_px()), (2, 14.0));
        assert_eq!(self::look(120, true, true).border_px(), 1);
        let check = |radius, seen: &[(i32, i32, f32)]| {
            let cover = |x: i32, y: i32| window_cover(x as f32 + 0.5, y as f32 + 0.5, radius);
            for &(x, y, seen) in seen {
                let got = cover(x, y);
                assert!(
                    (got - seen).abs() < 0.045,
                    "{radius}: {got} for {seen} at {x}, {y}"
                );
                assert_eq!(got, cover(y, x));
            }
            assert_eq!(cover(20, 0), 1.0);
        };
        check(
            14.0,
            &[(8, 0, 0.0), (9, 0, 0.21), (10, 0, 0.51), (11, 0, 0.75)],
        );
        check(
            14.0,
            &[(12, 0, 0.85), (13, 0, 0.95), (7, 1, 0.35), (8, 1, 0.83)],
        );
        check(
            14.0,
            &[(5, 2, 0.16), (6, 2, 0.75), (4, 3, 0.29), (4, 4, 1.0)],
        );
        check(
            10.0,
            &[(6, 0, 0.34), (7, 0, 0.64), (8, 0, 0.85), (9, 0, 0.95)],
        );
        check(
            10.0,
            &[(4, 1, 0.19), (5, 1, 0.76), (3, 2, 0.46), (4, 2, 0.96)],
        );
        check(0.0, &[(0, 0, 1.0), (9, 0, 1.0)]);
        // The page inside of a border of two pixels.
        let page = |x: i32, y: i32| page_cover(x as f32 + 0.5, y as f32 + 0.5, 14.0, 2.0);
        for (x, y, seen) in [
            (8, 2, 0.0),
            (9, 2, 0.1),
            (10, 2, 0.3),
            (11, 2, 0.5),
            (12, 2, 0.7),
            (13, 2, 0.89),
            (14, 2, 1.0),
            (8, 3, 0.5),
            (6, 4, 0.21),
            (7, 4, 0.76),
            (5, 5, 0.48),
        ] {
            let got = page(x, y);
            assert!((got - seen).abs() < 0.02, "{got} for {seen} at {x}, {y}");
            assert_eq!(got, page(y, x));
        }
        assert_eq!(page_cover(f32::INFINITY, 1.5, 14.0, 2.0), 0.0);
        assert_eq!(page_cover(f32::INFINITY, 2.5, 14.0, 2.0), 1.0);
    }

    /// The share of a light border next to a dark page in a corner on an HDR display, as
    /// measured on the screen.
    #[test]
    fn the_border_mixes_with_the_page_as_in_a_real_window() {
        assert!((shared_with_page(0.3, None) - 0.7).abs() < 1e-6);
        let (dark, border) = (0.0156, 0.63);
        for (page, seen) in [
            (0.1, 0.82),
            (0.3, 0.53),
            (0.5, 0.30),
            (0.7, 0.14),
            (0.9, 0.03),
        ] {
            let shown = seen_on_hdr(shared_with_page(page, Some((dark, border))), border);
            assert!((shown - seen).abs() < 0.02, "{shown} for {seen} at {page}");
        }
        assert_eq!(seen_on_hdr(0.0, 0.0), 0.0);
        assert_eq!(seen_on_hdr(1.0, 1.0), 1.0);
        let next_to = |page| shared_with_page(0.5, Some((page, border)));
        assert!(next_to(1.0) > next_to(0.0) + 0.2);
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

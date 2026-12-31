//! DirectComposition Live App Switcher scene with real DWM shared thumbnails, Retina icons,
//! rock-steady typography, and GPU-animated selection glide.
//!
//! 4-layer visual tree (matching native Fluent / AltTab macOS `TileUnderLayer` architecture):
//! 0. `backdrop_visual`: frosted Acrylic tint surface
//! 1. `selection_visual`: dedicated crisp accent highlight frame that glides smoothly on the GPU
//!    between cards at native display refresh rate (`Easing::Hyprland`, 120ms)
//! 2. `chrome_visual`: Retina-downsampled app icons + steady uniform-weight titles (never repainted
//!    on ordinary selection steps, preventing any bolding/reflow jitter)
//! 3. `thumbs_layer`: cached live DWM shared window thumbnails (`create_shared_thumbnail`)

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use windows::Win32::Foundation::{E_FAIL, HWND, POINT};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR, DCOMPOSITION_OPACITY_MODE_LAYER,
    IDCompositionRectangleClip, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::core::Result;

use super::HybridCompositor;
use super::stage::SharedCompositorDevice;
use crate::config::Easing;
use crate::layout::Rect;
use crate::render::compositor::scheduler::win_sched::{self, Begin, Fade};
use crate::render::compositor::window_node::SharedThumbHandle;
use crate::render::compositor::window_node::place::{Axis, Glide, Place};
use crate::switcher::{SwitcherLayout, SwitcherModel};
use crate::timeline::SlideTiming;
use crate::win32::overlay_paint::{
    IconCache, Rgb, paint_switcher_backdrop, paint_switcher_selection_frame, paint_switcher_surface,
};
use crate::win32::previews::PreviewSign;
use crate::win32::switcher_overlay::SwitcherWindow;
use crate::win32::{PlatformBackend, Win32Backend};

/// Smooth snap-bloom open animation duration (centered 0.96 -> 1.0 scale + 0 -> 1 fade).
const OPEN_ANIM_NS: u64 = 135_000_000;
/// Smooth GPU glide duration when the selection highlight moves from card to card.
const SELECT_GLIDE_NS: u64 = 115_000_000;

#[derive(Copy, Clone, Debug)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectF {
    fn from_rect(r: Rect) -> Self {
        Self {
            x: r.x as f32,
            y: r.y as f32,
            w: r.width.max(1) as f32,
            h: r.height.max(1) as f32,
        }
    }

    fn lerp(self, to: Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            x: mix(self.x, to.x),
            y: mix(self.y, to.y),
            w: mix(self.w, to.w),
            h: mix(self.h, to.h),
        }
    }
}

struct SelectionWay {
    from: RectF,
    to: RectF,
    timing: Option<SlideTiming>,
    accent: Rgb,
    dark_theme: bool,
    dpi: u32,
    radius_px: i32,
}

impl SelectionWay {
    fn now(&self, now_ns: u64) -> RectF {
        let Some(timing) = self.timing else {
            return self.to;
        };
        let passed = now_ns.saturating_sub(timing.start_ns) as f64;
        let part = (passed / timing.duration_ns.max(1) as f64).min(1.0);
        let t = timing.sample(part) as f32;
        self.from.lerp(self.to, t)
    }
}

#[derive(Clone, Eq, PartialEq)]
struct CardChromeKey {
    outer: Rect,
    header: Rect,
    thumb: Rect,
    footer: Rect,
    hwnd: isize,
    app_name: String,
    title: String,
    process_name: String,
    workspace: u8,
    instance_count: usize,
    is_minimized: bool,
    is_special: bool,
    is_pinned: bool,
}

#[derive(Clone, Eq, PartialEq)]
struct InstanceTabKey {
    rect: Rect,
    instance_index: usize,
    hwnd: isize,
    title: String,
    is_active: bool,
}

#[derive(Clone, Eq, PartialEq)]
struct ChromeCacheKey {
    panel_size: (i32, i32),
    dpi: u32,
    dark_theme: bool,
    show_thumbnails: bool,
    has_acrylic: bool,
    scope: crate::config::SwitcherScope,
    accent_rgb: Rgb,
    icon_revision: u64,
    cards: Vec<CardChromeKey>,
    instances: Vec<InstanceTabKey>,
}

struct LiveThumb {
    visual: IDCompositionVisual2,
    _handle: SharedThumbHandle,
    crop: Rect,
    fitted: Rect,
    radius_tenths: i32,
}

pub(super) struct SwitcherScene {
    window: SwitcherWindow,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    backdrop_visual: IDCompositionVisual2,
    content_layer: IDCompositionVisual2,
    selection_visual: IDCompositionVisual2,
    chrome_visual: IDCompositionVisual2,
    thumbs_layer: IDCompositionVisual2,
    _backdrop_surface: Option<IDCompositionSurface>,
    backdrop_key: Option<(i32, i32, u32, bool, bool)>,
    _selection_surface: Option<IDCompositionSurface>,
    selection_way: Option<SelectionWay>,
    _chrome_surface: Option<IDCompositionSurface>,
    chrome_key: Option<ChromeCacheKey>,
    thumbs: HashMap<isize, LiveThumb>,
    panel_rect: Rect,
    has_presented: bool,
}

impl SwitcherScene {
    fn new(dev: &SharedCompositorDevice, panel: Rect, dark_theme: bool) -> Result<Self> {
        let window = SwitcherWindow::new(panel, dark_theme)?;
        let hwnd = HWND(window.raw_handle() as *mut _);
        let target = unsafe { dev.dcomp.CreateTargetForHwnd(hwnd, true)? };
        let root = unsafe { dev.dcomp.CreateVisual()? };
        let backdrop_visual = unsafe { dev.dcomp.CreateVisual()? };
        let content_layer = unsafe { dev.dcomp.CreateVisual()? };
        let selection_visual = unsafe { dev.dcomp.CreateVisual()? };
        let chrome_visual = unsafe { dev.dcomp.CreateVisual()? };
        let thumbs_layer = unsafe { dev.dcomp.CreateVisual()? };
        unsafe {
            root.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
            selection_visual
                .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
            root.AddVisual(&backdrop_visual, false, None)?;
            root.AddVisual(&content_layer, false, None)?;
            content_layer.AddVisual(&selection_visual, false, None)?;
            content_layer.AddVisual(&chrome_visual, false, None)?;
            content_layer.AddVisual(&thumbs_layer, false, None)?;
            target.SetRoot(&root)?;
        }
        Ok(Self {
            window,
            _target: target,
            root,
            backdrop_visual,
            content_layer,
            selection_visual,
            chrome_visual,
            thumbs_layer,
            _backdrop_surface: None,
            backdrop_key: None,
            _selection_surface: None,
            selection_way: None,
            _chrome_surface: None,
            chrome_key: None,
            thumbs: HashMap::new(),
            panel_rect: panel,
            has_presented: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        dev: &SharedCompositorDevice,
        origin: Instant,
        layout: &SwitcherLayout,
        model: &SwitcherModel,
        dpi: u32,
        show_thumbnails: bool,
        accent_rgb: Rgb,
        dark_theme: bool,
        icons: &mut IconCache,
    ) -> Result<()> {
        self.window.apply_theme(dark_theme);
        let pw = layout.panel.width.max(1);
        let ph = layout.panel.height.max(1);
        let has_acrylic = self.window.has_acrylic();
        let now_ns = origin.elapsed().as_nanos() as u64;

        // Layer 0: Frosted backdrop tint (skipped when live GPU Acrylic handles the glass blur).
        let next_bg_key = (pw, ph, dpi, dark_theme, has_acrylic);
        if self.backdrop_key != Some(next_bg_key) {
            if has_acrylic {
                unsafe {
                    self.backdrop_visual.SetContent(None)?;
                }
                self._backdrop_surface = None;
            } else {
                let bg_px = paint_switcher_backdrop(layout, dpi, dark_theme, false);
                let bg_surf = unsafe {
                    dev.dcomp.CreateSurface(
                        pw as u32,
                        ph as u32,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_ALPHA_MODE_PREMULTIPLIED,
                    )?
                };
                upload_bgra_surface(&dev.gpu, &bg_surf, pw as u32, ph as u32, &bg_px)?;
                unsafe {
                    self.backdrop_visual.SetContent(&bg_surf)?;
                }
                self._backdrop_surface = Some(bg_surf);
            }
            self.backdrop_key = Some(next_bg_key);
        }

        // Layer 1: Dedicated GPU selection highlight frame (`TileUnderLayer`) that glides smoothly
        // between cards with zero text jitter.
        if let Some(sel_card) = layout
            .cards
            .iter()
            .find(|c| c.group_index == model.selected)
        {
            let to = RectF::from_rect(sel_card.outer);
            let cw = sel_card.outer.width.max(1);
            let ch = sel_card.outer.height.max(1);
            let needs_surface = self.selection_way.as_ref().is_none_or(|prev| {
                (prev.to.w as i32, prev.to.h as i32) != (cw, ch)
                    || prev.accent != accent_rgb
                    || prev.dark_theme != dark_theme
                    || prev.dpi != dpi
                    || prev.radius_px != layout.card_radius_px
            });
            if needs_surface {
                let sel_px = paint_switcher_selection_frame(
                    (cw, ch),
                    layout.card_radius_px,
                    dpi,
                    accent_rgb,
                    dark_theme,
                );
                let sel_surf = unsafe {
                    dev.dcomp.CreateSurface(
                        cw as u32,
                        ch as u32,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_ALPHA_MODE_PREMULTIPLIED,
                    )?
                };
                upload_bgra_surface(&dev.gpu, &sel_surf, cw as u32, ch as u32, &sel_px)?;
                unsafe {
                    self.selection_visual.SetContent(&sel_surf)?;
                }
                self._selection_surface = Some(sel_surf);
            }

            let prev_rect = self.selection_way.as_ref().map(|w| w.now(now_ns));
            let moved = prev_rect.is_some_and(|p| {
                (p.x - to.x).abs() > 0.5
                    || (p.y - to.y).abs() > 0.5
                    || (p.w - to.w).abs() > 0.5
                    || (p.h - to.h).abs() > 0.5
            });
            let place = Place::new(&dev.dcomp, &self.selection_visual)?;
            let mut next_timing = None;
            let from = prev_rect.unwrap_or(to);
            if moved && let Ok(begin_qpc) = win_sched::begin_qpc_at(&dev.dcomp, origin, now_ns) {
                let timing = SlideTiming::new(now_ns, SELECT_GLIDE_NS, Easing::Hyprland);
                let motion = Some((timing, Begin::At(begin_qpc)));
                let from_sx = (from.w / to.w.max(1.0)).max(0.05);
                let from_sy = (from.h / to.h.max(1.0)).max(0.05);
                place.set(
                    Axis::X,
                    &Glide::new(&dev.dcomp, motion, (from.x, to.x))?,
                    &Glide::new(&dev.dcomp, motion, (from_sx, 1.0))?,
                )?;
                place.set(
                    Axis::Y,
                    &Glide::new(&dev.dcomp, motion, (from.y, to.y))?,
                    &Glide::new(&dev.dcomp, motion, (from_sy, 1.0))?,
                )?;
                next_timing = Some(timing);
            } else {
                place.set(Axis::X, &Glide::rest(to.x), &Glide::rest(1.0))?;
                place.set(Axis::Y, &Glide::rest(to.y), &Glide::rest(1.0))?;
            }
            self.selection_way = Some(SelectionWay {
                from,
                to,
                timing: next_timing,
                accent: accent_rgb,
                dark_theme,
                dpi,
                radius_px: layout.card_radius_px,
            });
        }

        // Layer 2: Static Retina icons + steady uniform-weight titles (skip CPU repaint entirely
        // when stepping between cards on the same page!).
        let _ = icons.poll_ready();
        let next_chrome_key = ChromeCacheKey {
            panel_size: (pw, ph),
            dpi,
            dark_theme,
            show_thumbnails,
            has_acrylic,
            scope: model.scope,
            accent_rgb,
            icon_revision: icons.revision(),
            cards: layout
                .cards
                .iter()
                .filter_map(|c| {
                    let group = model.groups.get(c.group_index)?;
                    let entry = group.current();
                    Some(CardChromeKey {
                        outer: c.outer,
                        header: c.header,
                        thumb: c.thumb,
                        footer: c.footer,
                        hwnd: entry.hwnd,
                        app_name: group.app_name.clone(),
                        title: entry.title.clone(),
                        process_name: entry.process_name.clone(),
                        workspace: entry.workspace,
                        instance_count: group.instances.len(),
                        is_minimized: entry.is_minimized,
                        is_special: entry.is_special,
                        is_pinned: entry.is_pinned,
                    })
                })
                .collect(),
            instances: model
                .selected_group()
                .map(|group| {
                    layout
                        .instances
                        .iter()
                        .filter_map(|tab| {
                            let inst = group.instances.get(tab.instance_index)?;
                            Some(InstanceTabKey {
                                rect: tab.rect,
                                instance_index: tab.instance_index,
                                hwnd: inst.hwnd,
                                title: inst.title.clone(),
                                is_active: tab.instance_index == group.active_instance,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        if self.chrome_key.as_ref() != Some(&next_chrome_key) {
            let pixels = paint_switcher_surface(
                layout,
                model,
                dpi,
                accent_rgb,
                dark_theme,
                show_thumbnails,
                has_acrylic,
                false,
                icons,
            );
            let surface = unsafe {
                dev.dcomp.CreateSurface(
                    pw as u32,
                    ph as u32,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            upload_bgra_surface(&dev.gpu, &surface, pw as u32, ph as u32, &pixels)?;
            unsafe {
                self.chrome_visual.SetContent(&surface)?;
            }
            self._chrome_surface = Some(surface);
            self.chrome_key = Some(next_chrome_key);
        }

        // Layer 3: Cached live DWM shared thumbnails (zero flicker across steps).
        let mut keep = HashSet::new();
        if show_thumbnails {
            let dest = HWND(self.window.raw_handle() as *mut _);
            let radius = ((7.0 * (dpi.max(96) as f32)) / 96.0).round();
            let radius_tenths = (radius * 10.0).round() as i32;
            let backend = Win32Backend::new();
            for card in &layout.cards {
                if card.thumb.is_empty() {
                    continue;
                }
                let Some(group) = model.groups.get(card.group_index) else {
                    continue;
                };
                let entry = group.current();
                if entry.is_minimized {
                    continue;
                }
                let Some(raw) = Win32Backend::raw_window_rect(entry.hwnd) else {
                    continue;
                };
                let seen = backend.extended_frame_bounds(entry.hwnd).unwrap_or(raw);
                if seen.width <= 0 || seen.height <= 0 {
                    continue;
                }
                let crop = Rect::new(
                    (seen.x - raw.x).max(0),
                    (seen.y - raw.y).max(0),
                    seen.width,
                    seen.height,
                );
                let fitted = fit_aspect_rect(card.thumb, seen.width, seen.height);
                keep.insert(entry.hwnd);

                if let Some(existing) = self.thumbs.get_mut(&entry.hwnd)
                    && existing.crop == crop
                    && existing.fitted.width == fitted.width
                    && existing.fitted.height == fitted.height
                    && existing.radius_tenths == radius_tenths
                {
                    if existing.fitted.x != fitted.x || existing.fitted.y != fitted.y {
                        unsafe {
                            existing.visual.SetOffsetX2(fitted.x as f32)?;
                            existing.visual.SetOffsetY2(fitted.y as f32)?;
                        }
                        existing.fitted = fitted;
                    }
                    continue;
                }

                if let Some(old) = self.thumbs.remove(&entry.hwnd) {
                    let _ = unsafe { self.thumbs_layer.RemoveVisual(&old.visual) };
                }
                if let Ok((visual, handle)) = dev.create_shared_thumbnail(
                    dest,
                    HWND(entry.hwnd as *mut _),
                    crop,
                    fitted.width.max(1),
                    fitted.height.max(1),
                    false,
                ) {
                    let clip = rounded_clip(&dev.dcomp, fitted.width, fitted.height, radius)?;
                    unsafe {
                        visual.SetOffsetX2(fitted.x as f32)?;
                        visual.SetOffsetY2(fitted.y as f32)?;
                        visual.SetClip(&clip)?;
                        self.thumbs_layer.AddVisual(&visual, false, None)?;
                    }
                    self.thumbs.insert(
                        entry.hwnd,
                        LiveThumb {
                            visual,
                            _handle: handle,
                            crop,
                            fitted,
                            radius_tenths,
                        },
                    );
                }
            }
        }
        let stale: Vec<isize> = self
            .thumbs
            .keys()
            .copied()
            .filter(|hwnd| !keep.contains(hwnd))
            .collect();
        for hwnd in stale {
            if let Some(old) = self.thumbs.remove(&hwnd) {
                let _ = unsafe { self.thumbs_layer.RemoveVisual(&old.visual) };
            }
        }

        if !self.has_presented {
            if let Ok(begin_qpc) = win_sched::begin_qpc_at(&dev.dcomp, origin, now_ns) {
                let timing = SlideTiming::new(now_ns, OPEN_ANIM_NS, Easing::Hyprland);
                let motion = Some((timing, Begin::At(begin_qpc)));
                let start_scale = 0.975f32;
                let off_x = (pw as f32) * (1.0 - start_scale) * 0.5;
                let off_y = (ph as f32) * (1.0 - start_scale) * 0.5;
                if let Ok(content_place) = Place::new(&dev.dcomp, &self.content_layer) {
                    let _ = content_place.set(
                        Axis::X,
                        &Glide::new(&dev.dcomp, motion, (off_x, 0.0))?,
                        &Glide::new(&dev.dcomp, motion, (start_scale, 1.0))?,
                    );
                    let _ = content_place.set(
                        Axis::Y,
                        &Glide::new(&dev.dcomp, motion, (off_y, 0.0))?,
                        &Glide::new(&dev.dcomp, motion, (start_scale, 1.0))?,
                    );
                }
                if let Ok(fade) = win_sched::opacity_ease(
                    &dev.dcomp,
                    Fade::at(begin_qpc, OPEN_ANIM_NS),
                    (0.0, 1.0),
                ) {
                    let _ = unsafe { self.root.SetEffect(&fade) };
                }
            }
            self.has_presented = true;
        }
        unsafe { dev.dcomp.Commit()? };
        self.panel_rect = layout.panel;
        self.window.reposition_and_show(layout.panel);
        Ok(())
    }
}

impl Drop for SwitcherScene {
    fn drop(&mut self) {
        self.window.hide();
        self.thumbs.clear();
        let _ = unsafe { self.thumbs_layer.RemoveAllVisuals() };
        let _ = unsafe { self.root.RemoveAllVisuals() };
    }
}

fn fit_aspect_rect(slot: Rect, src_w: i32, src_h: i32) -> Rect {
    if slot.is_empty() || src_w <= 0 || src_h <= 0 {
        return slot;
    }
    let scale = (slot.width as f32 / src_w as f32).min(slot.height as f32 / src_h as f32);
    let w = ((src_w as f32 * scale).round() as i32).clamp(1, slot.width);
    let h = ((src_h as f32 * scale).round() as i32).clamp(1, slot.height);
    Rect::new(
        slot.x + (slot.width - w) / 2,
        slot.y + (slot.height - h) / 2,
        w,
        h,
    )
}

fn rounded_clip(
    dcomp: &windows::Win32::Graphics::DirectComposition::IDCompositionDesktopDevice,
    width: i32,
    height: i32,
    radius: f32,
) -> Result<IDCompositionRectangleClip> {
    let clip = unsafe { dcomp.CreateRectangleClip()? };
    let r = radius.clamp(0.0, (width.min(height) as f32) * 0.5);
    unsafe {
        clip.SetLeft2(0.0)?;
        clip.SetTop2(0.0)?;
        clip.SetRight2(width.max(1) as f32)?;
        clip.SetBottom2(height.max(1) as f32)?;
        clip.SetTopLeftRadiusX2(r)?;
        clip.SetTopLeftRadiusY2(r)?;
        clip.SetTopRightRadiusX2(r)?;
        clip.SetTopRightRadiusY2(r)?;
        clip.SetBottomLeftRadiusX2(r)?;
        clip.SetBottomLeftRadiusY2(r)?;
        clip.SetBottomRightRadiusX2(r)?;
        clip.SetBottomRightRadiusY2(r)?;
    }
    Ok(clip)
}

pub(super) fn upload_bgra_surface(
    gpu: &crate::render::d3d11::D3d11Context,
    surface: &IDCompositionSurface,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<()> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if expected == 0 || pixels.len() < expected {
        return Err(E_FAIL.into());
    }
    let _guard = gpu.lock_context();
    let mut offset = POINT::default();
    let tex: ID3D11Texture2D = unsafe { surface.BeginDraw(None, &mut offset)? };
    let (Ok(x), Ok(y)) = (u32::try_from(offset.x), u32::try_from(offset.y)) else {
        let _ = unsafe { surface.EndDraw() };
        return Err(E_FAIL.into());
    };
    let dst_box = D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + width,
        bottom: y + height,
        back: 1,
    };
    let row_pitch = width * 4;
    unsafe {
        gpu.immediate_context().UpdateSubresource(
            &tex,
            0,
            Some(&dst_box),
            pixels.as_ptr().cast(),
            row_pitch,
            row_pitch * height,
        );
        surface.EndDraw()?;
    }
    Ok(())
}

impl HybridCompositor {
    #[allow(clippy::too_many_arguments)]
    pub fn show_switcher(
        &mut self,
        layout: &SwitcherLayout,
        model: &SwitcherModel,
        dpi: u32,
        show_thumbnails: bool,
        accent_rgb: Rgb,
        dark_theme: bool,
        icons: &mut IconCache,
    ) -> bool {
        if layout.panel.is_empty() || model.is_empty() {
            self.hide_switcher();
            return false;
        }
        if self.switcher.is_none() {
            match SwitcherScene::new(&self.dev, layout.panel, dark_theme) {
                Ok(scene) => self.switcher = Some(scene),
                Err(err) => {
                    eprintln!("MotionWM could not open live switcher overlay: {err}");
                    return false;
                }
            }
        }
        if let Some(scene) = self.switcher.as_mut() {
            if let Err(err) = scene.update(
                &self.dev,
                self.origin,
                layout,
                model,
                dpi,
                show_thumbnails,
                accent_rgb,
                dark_theme,
                icons,
            ) {
                eprintln!("MotionWM could not render live switcher overlay: {err}");
                self.hide_switcher();
                return false;
            }
            if self.switcher_preview_sign.is_none() {
                self.switcher_preview_sign = PreviewSign::new();
            }
            if let Some(sign) = &self.switcher_preview_sign {
                sign.show(true);
            }
            return true;
        }
        false
    }

    pub fn hide_switcher(&mut self) {
        if self.switcher.take().is_some() {
            let _ = unsafe { self.dev.dcomp.Commit() };
        }
        if let Some(sign) = &self.switcher_preview_sign {
            sign.show(false);
        }
    }

    pub fn is_switcher_visible(&self) -> bool {
        self.switcher.is_some()
    }
}

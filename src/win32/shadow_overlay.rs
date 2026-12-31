//! Click-through soft drop-shadow overlays positioned directly beneath managed windows.
//!
//! Pure geometry and SDF soft-shadow rasterization run without Win32 handles so they are
//! deterministically unit-tested across all platforms. The interior rounded window rectangle is
//! cleanly punched out (`alpha = 0`) so shadows never darken semi-transparent windows
//! (`focused_opacity` / `unfocused_opacity < 100`), and the layered window sits directly behind
//! its target HWND in Z-order so overlapping floating windows naturally cover lower shadows.

use crate::layout::Rect;
use crate::model::HandleFingerprint;

pub type Rgb = [u8; 3];

/// Specification for one visible window's custom drop-shadow overlay.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ShadowOverlayTarget {
    pub fp: HandleFingerprint,
    pub bounds: Rect,
    pub rgb: Rgb,
    pub opacity: u8,
    pub radius_logical_px: u8,
    pub offset_x_logical_px: i8,
    pub offset_y_logical_px: i8,
    pub corner_radius_logical_px: u8,
}

/// Computed screen-space outer bounds and surface-local window/shadow rectangles.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ShadowSurfaceGeometry {
    /// Outer layered-window rectangle in virtual screen coordinates.
    pub outer: Rect,
    /// Target window rectangle in surface-local coordinates (punched out to `alpha = 0`).
    pub window_local: Rect,
    /// Offset shadow-emitter rectangle in surface-local coordinates.
    pub shadow_local: Rect,
    /// Effective shadow falloff spread in physical pixels.
    pub spread_px: i32,
}

/// Computes the padded outer surface rectangle and surface-local window/shadow rects.
pub fn compute_shadow_geometry(
    bounds: Rect,
    radius_px: i32,
    offset_x_px: i32,
    offset_y_px: i32,
) -> ShadowSurfaceGeometry {
    let spread_px = (radius_px.max(1) * 2).max(2);
    let pad_l = (spread_px - offset_x_px).max(0);
    let pad_r = (spread_px + offset_x_px).max(0);
    let pad_t = (spread_px - offset_y_px).max(0);
    let pad_b = (spread_px + offset_y_px).max(0);
    let outer = Rect::new(
        bounds.x - pad_l,
        bounds.y - pad_t,
        bounds.width.saturating_add(pad_l).saturating_add(pad_r),
        bounds.height.saturating_add(pad_t).saturating_add(pad_b),
    );
    let window_local = Rect::new(pad_l, pad_t, bounds.width, bounds.height);
    let shadow_local = Rect::new(
        pad_l + offset_x_px,
        pad_t + offset_y_px,
        bounds.width,
        bounds.height,
    );
    ShadowSurfaceGeometry {
        outer,
        window_local,
        shadow_local,
        spread_px,
    }
}

#[inline]
fn rounded_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let dx = (px - cx).abs() - (hw - r);
    let dy = (py - cy).abs() - (hh - r);
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

/// Renders a premultiplied BGRA soft drop shadow with an exact interior rounded-rectangle
/// punch-out (`alpha = 0` inside `geom.window_local`) into `pixels`.
/// `pixels` must be zero-initialized and have length `geom.outer.width * geom.outer.height * 4`.
pub fn render_shadow_bitmap(
    pixels: &mut [u8],
    geom: ShadowSurfaceGeometry,
    corner_radius_px: f32,
    rgb: Rgb,
    opacity_percent: u8,
) {
    let (w, h) = (geom.outer.width, geom.outer.height);
    if w <= 0 || h <= 0 || opacity_percent == 0 {
        return;
    }
    let total = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if pixels.len() < total {
        return;
    }

    let win = geom.window_local;
    let sh = geom.shadow_local;
    let win_hw = win.width as f32 * 0.5;
    let win_hh = win.height as f32 * 0.5;
    let win_cx = win.x as f32 + win_hw;
    let win_cy = win.y as f32 + win_hh;
    let sh_cx = sh.x as f32 + win_hw;
    let sh_cy = sh.y as f32 + win_hh;
    let r = corner_radius_px.clamp(0.0, win_hw.min(win_hh));
    let spread = (geom.spread_px as f32).max(2.0);
    let inv_spread = 1.0 / spread;
    let opacity = f32::from(opacity_percent.min(100)) / 100.0;

    // Skip the guaranteed-transparent interior box of `window_local` in O(1) per scanline so
    // large windows only evaluate SDF math along their outer shadow rim.
    let r_ceil = r.ceil() as i32 + 2;
    let skip_x0 = (win.left() + r_ceil).clamp(0, w);
    let skip_x1 = (win.right() - r_ceil).clamp(0, w);
    let skip_y0 = (win.top() + r_ceil).clamp(0, h);
    let skip_y1 = (win.bottom() - r_ceil).clamp(0, h);
    let has_skip = skip_x0 < skip_x1 && skip_y0 < skip_y1;

    let stride = (w as usize) * 4;
    let shade = |x: i32, y: i32| -> Option<[u8; 4]> {
        let px = x as f32 + 0.5;
        let py = y as f32 + 0.5;
        let dist_win = rounded_rect_sdf(px, py, win_cx, win_cy, win_hw, win_hh, r);
        // Smooth 1 px anti-aliased edge right outside the window boundary; strictly 0 inside.
        let cov_out = (dist_win + 0.5).clamp(0.0, 1.0);
        if cov_out <= 0.0 {
            return None;
        }
        let dist_sh = rounded_rect_sdf(px, py, sh_cx, sh_cy, win_hw, win_hh, r);
        if dist_sh >= spread {
            return None;
        }
        let falloff = if dist_sh <= 0.0 {
            1.0
        } else {
            let t = (dist_sh * inv_spread).clamp(0.0, 1.0);
            let t2 = t * t;
            (-3.2 * t2).exp() * (1.0 - t2)
        };
        let a = (cov_out * falloff * opacity * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        if a == 0 {
            return None;
        }
        let a16 = u16::from(a);
        Some([
            ((u16::from(rgb[2]) * a16 + 127) / 255) as u8,
            ((u16::from(rgb[1]) * a16 + 127) / 255) as u8,
            ((u16::from(rgb[0]) * a16 + 127) / 255) as u8,
            a,
        ])
    };

    for y in 0..h {
        let row = (y as usize) * stride;
        if has_skip && y >= skip_y0 && y < skip_y1 {
            for x in (0..skip_x0).chain(skip_x1..w) {
                if let Some(bgra) = shade(x, y) {
                    let idx = row + (x as usize) * 4;
                    pixels[idx..idx + 4].copy_from_slice(&bgra);
                }
            }
        } else {
            for x in 0..w {
                if let Some(bgra) = shade(x, y) {
                    let idx = row + (x as usize) * 4;
                    pixels[idx..idx + 4].copy_from_slice(&bgra);
                }
            }
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use windows::Win32::Foundation::{
        COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DWMWA_EXCLUDED_FROM_PEEK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GetWindow, HTTRANSPARENT,
        HWND_NOTOPMOST, HWND_TOPMOST, IsWindow, MA_NOACTIVATE, RegisterClassW, SW_HIDE,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
        ShowWindow, ULW_ALPHA, UPDATE_LAYERED_WINDOW_FLAGS, UpdateLayeredWindow, WM_ERASEBKGND,
        WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::super::Win32Backend;
    use super::super::border_overlay::{register_overlay, unregister_overlay};

    const CLASS: PCWSTR = w!("MotionWM.WindowShadow");
    static REGISTERED: OnceLock<bool> = OnceLock::new();

    #[derive(Copy, Clone, Eq, PartialEq, Debug)]
    struct PaintedShadowKey {
        width: i32,
        height: i32,
        radius_px: i32,
        offset_x_px: i32,
        offset_y_px: i32,
        corner_radius_tenths_px: i32,
        rgb: Rgb,
        opacity: u8,
    }

    struct ShadowSurface {
        hwnd: HWND,
        visible: bool,
        painted: Option<PaintedShadowKey>,
        last_pos: Option<(i32, i32)>,
    }

    impl ShadowSurface {
        fn create() -> Option<Self> {
            let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
            if !*REGISTERED.get_or_init(|| unsafe {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: instance,
                    lpszClassName: CLASS,
                    ..Default::default()
                }) != 0
            }) {
                return None;
            }
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    CLASS,
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .ok()?;
            let enabled = 1u32;
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TRANSITIONS_FORCEDISABLED,
                    (&raw const enabled).cast(),
                    size_of::<u32>() as u32,
                )
            };
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_EXCLUDED_FROM_PEEK,
                    (&raw const enabled).cast(),
                    size_of::<u32>() as u32,
                )
            };
            register_overlay(hwnd.0 as isize);
            Some(Self {
                hwnd,
                visible: false,
                painted: None,
                last_pos: None,
            })
        }

        fn is_alive(&self) -> bool {
            unsafe { IsWindow(Some(self.hwnd)) }.as_bool()
        }

        fn hide(&mut self) {
            if self.visible && self.is_alive() {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            }
            self.visible = false;
        }

        fn update_image(&mut self, geom: ShadowSurfaceGeometry, key: PaintedShadowKey) -> bool {
            let pos = (geom.outer.x, geom.outer.y);
            if self.painted == Some(key) {
                if self.last_pos == Some(pos) {
                    return true;
                }
                let pt_dst = POINT { x: pos.0, y: pos.1 };
                let ok = unsafe {
                    UpdateLayeredWindow(
                        self.hwnd,
                        None,
                        Some(&pt_dst),
                        None,
                        None,
                        None,
                        COLORREF(0),
                        None,
                        UPDATE_LAYERED_WINDOW_FLAGS(0),
                    )
                }
                .is_ok();
                if ok {
                    self.last_pos = Some(pos);
                }
                return ok;
            }
            if geom.outer.width <= 0 || geom.outer.height <= 0 || key.opacity == 0 {
                return false;
            }
            let corner_radius_px = key.corner_radius_tenths_px as f32 / 10.0;
            let ok = unsafe {
                upload_shadow_bitmap(self.hwnd, geom, corner_radius_px, key.rgb, key.opacity)
            };
            if ok {
                self.painted = Some(key);
                self.last_pos = Some(pos);
            }
            ok
        }

        /// Places the shadow surface directly beneath `target_hwnd` in the matching Z-order band.
        fn place_behind_target(&mut self, target_hwnd: isize) -> bool {
            let target = HWND(target_hwnd as *mut _);
            let target_topmost = Win32Backend::is_topmost(target_hwnd);
            let own_topmost = Win32Backend::is_topmost(self.hwnd.0 as isize);

            if self.visible
                && own_topmost == target_topmost
                && unsafe { GetWindow(target, GW_HWNDNEXT) }.ok() == Some(self.hwnd)
            {
                return true;
            }

            let base_flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE;
            if own_topmost != target_topmost {
                let band = if target_topmost {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                };
                let _ = unsafe { SetWindowPos(self.hwnd, Some(band), 0, 0, 0, 0, base_flags) };
            }
            let show_flags = base_flags | SWP_SHOWWINDOW;
            if unsafe { SetWindowPos(self.hwnd, Some(target), 0, 0, 0, 0, show_flags) }.is_ok() {
                self.visible = true;
                true
            } else {
                self.hide();
                false
            }
        }
    }

    impl Drop for ShadowSurface {
        fn drop(&mut self) {
            unregister_overlay(self.hwnd.0 as isize);
            if self.is_alive() {
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_ERASEBKGND => LRESULT(1),
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    unsafe fn upload_shadow_bitmap(
        hwnd: HWND,
        geom: ShadowSurfaceGeometry,
        corner_radius_px: f32,
        rgb: Rgb,
        opacity: u8,
    ) -> bool {
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            return false;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: geom.outer.width,
                biHeight: -geom.outer.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = null_mut();
        let Ok(bitmap) =
            (unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) })
        else {
            let _ = unsafe { DeleteDC(mem_dc) };
            return false;
        };
        if bits.is_null() {
            let _ = unsafe { DeleteObject(bitmap.into()) };
            let _ = unsafe { DeleteDC(mem_dc) };
            return false;
        }

        let len = (geom.outer.width as usize) * (geom.outer.height as usize) * 4;
        let slice = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
        slice.fill(0);
        render_shadow_bitmap(slice, geom, corner_radius_px, rgb, opacity);

        let old = unsafe { SelectObject(mem_dc, bitmap.into()) };
        let pt_dst = POINT {
            x: geom.outer.x,
            y: geom.outer.y,
        };
        let size = SIZE {
            cx: geom.outer.width,
            cy: geom.outer.height,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let updated = unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pt_dst),
                Some(&size),
                Some(mem_dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .is_ok();
        let _ = unsafe { SelectObject(mem_dc, old) };
        let _ = unsafe { DeleteObject(bitmap.into()) };
        let _ = unsafe { DeleteDC(mem_dc) };
        updated
    }

    /// Manages native click-through drop-shadow overlays for visible managed windows.
    #[derive(Default)]
    pub(crate) struct ShadowOverlays {
        surfaces: HashMap<HandleFingerprint, ShadowSurface>,
    }

    impl ShadowOverlays {
        pub(crate) fn clear(&mut self) {
            self.surfaces.clear();
        }

        pub(crate) fn hide_all(&mut self) {
            for surface in self.surfaces.values_mut() {
                surface.hide();
            }
        }

        pub(crate) fn remove(&mut self, fp: HandleFingerprint) {
            self.surfaces.remove(&fp);
        }

        pub(crate) fn sync(
            &mut self,
            targets: &[ShadowOverlayTarget],
            anchor_for: impl Fn(HandleFingerprint) -> isize,
        ) {
            if targets.is_empty() {
                self.clear();
                return;
            }
            let wanted: HashSet<HandleFingerprint> = targets.iter().map(|t| t.fp).collect();
            self.surfaces
                .retain(|fp, surface| wanted.contains(fp) && surface.is_alive());

            for target in targets {
                if target.opacity == 0
                    || target.radius_logical_px == 0
                    || target.bounds.width <= 0
                    || target.bounds.height <= 0
                {
                    self.remove(target.fp);
                    continue;
                }
                let dpi = unsafe { GetDpiForWindow(HWND(target.fp.hwnd as *mut _)) }.max(96);
                let scale = dpi as f32 / 96.0;
                let radius_px = (f32::from(target.radius_logical_px) * scale)
                    .round()
                    .max(1.0) as i32;
                let offset_x_px = (f32::from(target.offset_x_logical_px) * scale).round() as i32;
                let offset_y_px = (f32::from(target.offset_y_logical_px) * scale).round() as i32;
                let corner_radius_tenths_px =
                    (f32::from(target.corner_radius_logical_px) * scale * 10.0)
                        .round()
                        .max(0.0) as i32;
                let geom =
                    compute_shadow_geometry(target.bounds, radius_px, offset_x_px, offset_y_px);
                let key = PaintedShadowKey {
                    width: target.bounds.width,
                    height: target.bounds.height,
                    radius_px,
                    offset_x_px,
                    offset_y_px,
                    corner_radius_tenths_px,
                    rgb: target.rgb,
                    opacity: target.opacity,
                };
                let surface = match self.surfaces.entry(target.fp) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let Some(created) = ShadowSurface::create() else {
                            continue;
                        };
                        e.insert(created)
                    }
                };
                if surface.update_image(geom, key) {
                    let _ = surface.place_behind_target(anchor_for(target.fp));
                }
            }
        }
    }

    #[cfg(test)]
    mod win_tests {
        use super::super::super::border_overlay::is_border_overlay_hwnd;
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        #[test]
        fn shadow_overlay_registers_places_hides_and_cleans_up_on_drop() {
            let target_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("motionwm-shadow-test"),
                    WS_POPUP,
                    -4000,
                    -4000,
                    180,
                    120,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let fp = HandleFingerprint {
                hwnd: target_hwnd.0 as isize,
                pid: std::process::id(),
            };
            let mut overlays = ShadowOverlays::default();
            overlays.sync(
                &[ShadowOverlayTarget {
                    fp,
                    bounds: Rect::new(-4000, -4000, 180, 120),
                    rgb: [0, 0, 0],
                    opacity: 45,
                    radius_logical_px: 12,
                    offset_x_logical_px: 0,
                    offset_y_logical_px: 6,
                    corner_radius_logical_px: 8,
                }],
                |f| f.hwnd,
            );
            let sh_hwnd = overlays.surfaces.get(&fp).unwrap().hwnd.0 as isize;
            assert!(is_border_overlay_hwnd(sh_hwnd));
            overlays.hide_all();
            drop(overlays);
            assert!(!is_border_overlay_hwnd(sh_hwnd));
            let _ = unsafe { DestroyWindow(target_hwnd) };
        }
    }
}

#[cfg(windows)]
pub(crate) use win_impl::ShadowOverlays;

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(buf: &[u8], width: i32, x: i32, y: i32) -> [u8; 4] {
        let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
        [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
    }

    #[test]
    fn shadow_bitmap_punches_out_interior_and_fades_smoothly_to_zero_at_edges() {
        let bounds = Rect::new(100, 100, 120, 80);
        let geom = compute_shadow_geometry(bounds, 12, 0, 6);
        assert_eq!(geom.spread_px, 24);
        assert_eq!(geom.outer, Rect::new(76, 82, 168, 128));
        assert_eq!(geom.window_local, Rect::new(24, 18, 120, 80));
        assert_eq!(geom.shadow_local, Rect::new(24, 24, 120, 80));

        let mut buf = vec![0u8; (geom.outer.width * geom.outer.height * 4) as usize];
        render_shadow_bitmap(&mut buf, geom, 8.0, [0x10, 0x20, 0x30], 50);

        // Interior of the window is strictly transparent (never darkens transparent apps).
        let center = pixel(
            &buf,
            geom.outer.width,
            geom.window_local.x + geom.window_local.width / 2,
            geom.window_local.y + geom.window_local.height / 2,
        );
        assert_eq!(center, [0, 0, 0, 0]);
        let near_inner = pixel(
            &buf,
            geom.outer.width,
            geom.window_local.left() + 4,
            geom.window_local.top() + geom.window_local.height / 2,
        );
        assert_eq!(near_inner, [0, 0, 0, 0]);

        // Directly beneath the bottom edge (offset_y = +6) has strong soft shadow alpha.
        let below = pixel(
            &buf,
            geom.outer.width,
            geom.window_local.x + geom.window_local.width / 2,
            geom.window_local.bottom() + 2,
        );
        assert!(below[3] >= 100 && below[3] <= 135, "below={below:?}");
        // Premultiplied RGB invariant: b,g,r <= a.
        assert!(below[0] <= below[3] && below[1] <= below[3] && below[2] <= below[3]);

        // Farther below tapers monotonically down to zero at the outer bitmap boundary.
        let mid_below = pixel(
            &buf,
            geom.outer.width,
            geom.window_local.x + geom.window_local.width / 2,
            geom.window_local.bottom() + 14,
        );
        assert!(mid_below[3] > 0 && mid_below[3] < below[3]);
        let outer_corner = pixel(&buf, geom.outer.width, 0, 0);
        assert_eq!(outer_corner[3], 0);
        let bottom_edge = pixel(
            &buf,
            geom.outer.width,
            geom.window_local.x + geom.window_local.width / 2,
            geom.outer.height - 1,
        );
        assert!(
            bottom_edge[3] <= 3,
            "outer edge should fade cleanly to 0: {bottom_edge:?}"
        );
    }
}

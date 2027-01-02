//! High-DPI premultiplied BGRA 2D painting for EasyMotion jump keycaps and the live App Switcher.
//!
//! Pure SDF rounded-rectangle masking, soft multi-layer drop shadows, vertical surface gradients,
//! specular top highlights, and contrast helpers work on any target and are unit-tested without
//! Win32 GUI handles. On Windows, native `Segoe UI Variable` (with automatic `Segoe UI` fallback)
//! is rasterized at 3x supersampling into a coverage mask and gamma-corrected onto the target
//! premultiplied BGRA canvas for crisp DirectWrite-grade typography over translucent glass.

use crate::layout::Rect;
use crate::switcher::{SwitcherLayout, SwitcherModel};

pub type Rgb = [u8; 3];

/// Rendered EasyMotion jump-label keycap sprite (premultiplied BGRA) including transparent outer
/// shadow padding so soft drop shadows never clip at the sprite boundary.
#[derive(Clone, Debug)]
pub struct JumpBadgeSprite {
    pub width: i32,
    pub height: i32,
    /// Inner keycap pill bounds inside `[0..width, 0..height]`.
    pub pill: Rect,
    pub bgra: Vec<u8>,
}

/// Rendered workspace-name label sprite (premultiplied BGRA) for the workspace overview.
#[derive(Clone, Debug)]
pub struct WorkspaceLabelSprite {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

/// Chooses the label shown under a compact App Switcher card: app name in `Grouped` scope,
/// or the window's individual title in flat scopes (`All`, `Monitor`, `Workspace`) so multiple
/// windows of the same application stay distinguishable.
pub(crate) fn compact_card_label<'a>(
    scope: crate::config::SwitcherScope,
    group: &'a crate::switcher::SwitcherGroup,
    entry: &'a crate::switcher::SwitcherEntry,
) -> &'a str {
    if scope == crate::config::SwitcherScope::Grouped && !group.app_name.trim().is_empty() {
        group.app_name.as_str()
    } else {
        entry.display_title()
    }
}

/// Linearly blends two RGB colors by `t` (`0.0` = `a`, `1.0` = `b`).
pub fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    [
        (f32::from(a[0]) * inv + f32::from(b[0]) * t)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(a[1]) * inv + f32::from(b[1]) * t)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(a[2]) * inv + f32::from(b[2]) * t)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

/// Fills an opaque BGRA buffer (`len >= width * height * 4`) with `bg`.
pub fn fill_solid_rgb(pixels: &mut [u8], bg: Rgb) {
    let solid = [bg[2], bg[1], bg[0], 255u8];
    for chunk in pixels.as_chunks_mut::<4>().0 {
        *chunk = solid;
    }
}

/// Visual recipe for a rounded glass/keycap surface with optional soft drop shadow, subtle
/// vertical gradient, inner top specular sheen, and anti-aliased border ring.
#[derive(Copy, Clone, Debug)]
pub struct RoundedSurfaceStyle {
    pub top_rgb: Rgb,
    pub bottom_rgb: Rgb,
    pub fill_alpha: f32,
    pub radius: f32,
    pub border_width: f32,
    pub border_rgb: Option<Rgb>,
    pub border_alpha: f32,
    /// Subtle bright top-edge inner sheen (`0.0` = off, e.g. `0.14` = crisp glass top catchlight).
    pub top_sheen_alpha: f32,
    pub shadow_rgb: Rgb,
    pub shadow_alpha: f32,
    pub shadow_blur: f32,
    pub shadow_offset_y: f32,
    /// Optional subtle colored outer halo (e.g. accent glow around active keycaps/cards).
    pub glow_rgb: Option<Rgb>,
    pub glow_alpha: f32,
    pub glow_blur: f32,
}

impl Default for RoundedSurfaceStyle {
    fn default() -> Self {
        Self {
            top_rgb: [0x22, 0x26, 0x34],
            bottom_rgb: [0x16, 0x19, 0x24],
            fill_alpha: 0.94,
            radius: 8.0,
            border_width: 1.0,
            border_rgb: None,
            border_alpha: 0.85,
            top_sheen_alpha: 0.12,
            shadow_rgb: [0, 0, 0],
            shadow_alpha: 0.0,
            shadow_blur: 0.0,
            shadow_offset_y: 0.0,
            glow_rgb: None,
            glow_alpha: 0.0,
            glow_blur: 0.0,
        }
    }
}

#[inline]
fn sdf_rounded_rect(px: f32, py: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = px.abs() - (hw - r);
    let qy = py.abs() - (hh - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Alpha-over composites one straight-alpha color `(rgb, alpha)` onto a premultiplied BGRA pixel.
#[inline]
fn blend_straight_over_premul(dst: &mut [u8; 4], rgb: Rgb, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0005 {
        return;
    }
    let inv = 1.0 - a;
    let db = f32::from(dst[0]) / 255.0;
    let dg = f32::from(dst[1]) / 255.0;
    let dr = f32::from(dst[2]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    let out_b = (f32::from(rgb[2]) / 255.0) * a + db * inv;
    let out_g = (f32::from(rgb[1]) / 255.0) * a + dg * inv;
    let out_r = (f32::from(rgb[0]) / 255.0) * a + dr * inv;
    let out_a = a + da * inv;
    dst[0] = (out_b * 255.0).round().clamp(0.0, 255.0) as u8;
    dst[1] = (out_g * 255.0).round().clamp(0.0, 255.0) as u8;
    dst[2] = (out_r * 255.0).round().clamp(0.0, 255.0) as u8;
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Renders a rounded glass/keycap box at `rect` onto a premultiplied BGRA canvas (`canvas_w x canvas_h`),
/// including soft Gaussian outer drop shadow, optional outer glow, vertical gradient fill, top
/// specular edge sheen, and crisp anti-aliased interior border ring.
pub fn draw_rounded_surface(
    canvas: &mut [u8],
    (canvas_w, canvas_h): (i32, i32),
    rect: Rect,
    style: &RoundedSurfaceStyle,
) {
    if canvas_w <= 0 || canvas_h <= 0 || rect.is_empty() {
        return;
    }
    let (cw, ch) = (canvas_w as usize, canvas_h as usize);
    if canvas.len() < cw * ch * 4 {
        return;
    }

    let hw = rect.width as f32 * 0.5;
    let hh = rect.height as f32 * 0.5;
    let cx = rect.x as f32 + hw;
    let cy = rect.y as f32 + hh;
    let r_out = style.radius.clamp(0.0, hw.min(hh));
    let bw = style.border_width.clamp(0.0, hw.min(hh));
    let ihw = (hw - bw).max(0.0);
    let ihh = (hh - bw).max(0.0);
    let r_in = (r_out - bw).max(0.0).min(ihw.min(ihh));

    let shadow_reach = if style.shadow_alpha > 0.0 && style.shadow_blur > 0.0 {
        (style.shadow_blur * 2.4).ceil() as i32 + style.shadow_offset_y.abs().ceil() as i32
    } else {
        0
    };
    let glow_reach = if style.glow_rgb.is_some() && style.glow_alpha > 0.0 && style.glow_blur > 0.0
    {
        (style.glow_blur * 2.2).ceil() as i32
    } else {
        0
    };
    let margin = shadow_reach.max(glow_reach).max(2);

    let min_x = (rect.x - margin).max(0);
    let min_y = (rect.y - margin).max(0);
    let max_x = (rect.right() + margin).min(canvas_w);
    let max_y = (rect.bottom() + margin).min(canvas_h);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let inv_h = 1.0 / (rect.height as f32).max(1.0);
    let has_shadow = style.shadow_alpha > 0.001 && style.shadow_blur > 0.1;
    let has_glow = style.glow_rgb.is_some() && style.glow_alpha > 0.001 && style.glow_blur > 0.1;

    for y in min_y..max_y {
        let fy = y as f32 + 0.5;
        let py = fy - cy;
        let v_t = ((fy - rect.y as f32) * inv_h).clamp(0.0, 1.0);
        let fill_rgb = mix_rgb(style.top_rgb, style.bottom_rgb, v_t);
        let row = (y as usize) * cw * 4;

        for x in min_x..max_x {
            let fx = x as f32 + 0.5;
            let px = fx - cx;
            let idx = row + (x as usize) * 4;
            let mut px_out = [
                canvas[idx],
                canvas[idx + 1],
                canvas[idx + 2],
                canvas[idx + 3],
            ];

            let d_out = sdf_rounded_rect(px, py, hw, hh, r_out);

            // 1. Soft Gaussian-like drop shadow outside the shape (two-tier: ambient + contact).
            if has_shadow && d_out > -1.0 {
                let d_sh = sdf_rounded_rect(px, py - style.shadow_offset_y, hw, hh, r_out).max(0.0);
                let norm = d_sh / style.shadow_blur;
                let ambient = (-norm * norm * 2.2).exp();
                let d_contact =
                    sdf_rounded_rect(px, py - (style.shadow_offset_y * 0.35), hw, hh, r_out)
                        .max(0.0);
                let c_norm = d_contact / (style.shadow_blur * 0.35).max(1.0);
                let contact = (-c_norm * c_norm * 2.6).exp() * 0.45;
                let sh_a = (style.shadow_alpha * (ambient * 0.75 + contact)).min(1.0);
                // Fade shadow smoothly under translucent fills so it doesn't muddy the interior.
                let outside_factor = (d_out + 0.5).clamp(0.0, 1.0);
                if sh_a * outside_factor > 0.002 {
                    blend_straight_over_premul(
                        &mut px_out,
                        style.shadow_rgb,
                        sh_a * outside_factor,
                    );
                }
            }

            // 2. Optional subtle luminous outer glow.
            if has_glow && d_out > -0.5 {
                let g_rgb = style.glow_rgb.unwrap_or([255, 255, 255]);
                let g_norm = d_out.max(0.0) / style.glow_blur;
                let g_a = style.glow_alpha * (-g_norm * g_norm * 2.4).exp();
                let outside_factor = (d_out + 0.5).clamp(0.0, 1.0);
                if g_a * outside_factor > 0.002 {
                    blend_straight_over_premul(&mut px_out, g_rgb, g_a * outside_factor);
                }
            }

            // 3. Shape interior: vertical gradient fill + top specular sheen + crisp border ring.
            let cov_out = (0.5 - d_out).clamp(0.0, 1.0);
            if cov_out > 0.0 {
                let fill_a = cov_out * style.fill_alpha;
                if fill_a > 0.001 {
                    blend_straight_over_premul(&mut px_out, fill_rgb, fill_a);
                }

                // Subtle specular catchlight along the top inner curve (gives physical glass/keycap depth).
                if style.top_sheen_alpha > 0.001 && py < 0.0 {
                    let top_fade = (1.0 - v_t * 3.8).clamp(0.0, 1.0);
                    if top_fade > 0.0 {
                        // Concentrate along the inner ~1.5px rim at the top edge.
                        let rim_band = ((d_out + bw + 1.6).clamp(0.0, 1.6) / 1.6)
                            * (1.0 - (d_out + bw).clamp(0.0, 1.0));
                        let sheen_a =
                            cov_out * style.top_sheen_alpha * top_fade * (0.28 + 0.72 * rim_band);
                        if sheen_a > 0.002 {
                            blend_straight_over_premul(&mut px_out, [255, 255, 255], sheen_a);
                        }
                    }
                }

                if let Some(brgb) = style.border_rgb
                    && bw > 0.0
                    && style.border_alpha > 0.001
                {
                    let d_in = sdf_rounded_rect(px, py, ihw, ihh, r_in);
                    let border_cov = (d_in + 0.5).clamp(0.0, 1.0) * cov_out;
                    if border_cov > 0.001 {
                        blend_straight_over_premul(
                            &mut px_out,
                            brgb,
                            border_cov * style.border_alpha,
                        );
                    }
                }
            }

            canvas[idx..idx + 4].copy_from_slice(&px_out);
        }
    }
}

/// Alpha-over composites a premultiplied BGRA sprite (`src`) onto a premultiplied BGRA canvas (`dst`).
pub fn blit_premul(
    dst: &mut [u8],
    (dst_w, dst_h): (i32, i32),
    (dst_x, dst_y): (i32, i32),
    src: &[u8],
    (src_w, src_h): (i32, i32),
) {
    if dst_w <= 0 || dst_h <= 0 || src_w <= 0 || src_h <= 0 {
        return;
    }
    let start_x = dst_x.max(0);
    let start_y = dst_y.max(0);
    let end_x = (dst_x + src_w).min(dst_w);
    let end_y = (dst_y + src_h).min(dst_h);
    if start_x >= end_x || start_y >= end_y {
        return;
    }
    let dw = dst_w as usize;
    let sw = src_w as usize;
    for y in start_y..end_y {
        let sy = (y - dst_y) as usize;
        let dy = y as usize;
        for x in start_x..end_x {
            let sx = (x - dst_x) as usize;
            let dx = x as usize;
            let si = (sy * sw + sx) * 4;
            let sa = u16::from(src[si + 3]);
            if sa == 0 {
                continue;
            }
            let di = (dy * dw + dx) * 4;
            if sa == 255 {
                dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
            } else {
                let inv = 255 - sa;
                for c in 0..4 {
                    let out = u16::from(src[si + c]) + (u16::from(dst[di + c]) * inv + 127) / 255;
                    dst[di + c] = out.min(255) as u8;
                }
            }
        }
    }
}

/// Dual-matte alpha extraction: given the same graphic rendered onto solid black (`on_black`)
/// and solid white (`on_white`), recovers exact premultiplied BGRA pixels for any 32-bit or
/// legacy 1-bit-mask icon without GDI alpha-zeroing artifacts.
pub fn recover_premul_from_matte(on_black: &[u8], on_white: &[u8]) -> Vec<u8> {
    let len = on_black.len().min(on_white.len());
    let mut out = vec![0u8; len];
    for i in (0..len).step_by(4) {
        let diff_b = i32::from(on_white[i]) - i32::from(on_black[i]);
        let diff_g = i32::from(on_white[i + 1]) - i32::from(on_black[i + 1]);
        let diff_r = i32::from(on_white[i + 2]) - i32::from(on_black[i + 2]);
        let avg_diff = (diff_b + diff_g + diff_r).clamp(0, 765) / 3;
        let alpha = (255 - avg_diff).clamp(0, 255) as u8;
        if alpha == 0 {
            continue;
        }
        out[i] = on_black[i].min(alpha);
        out[i + 1] = on_black[i + 1].min(alpha);
        out[i + 2] = on_black[i + 2].min(alpha);
        out[i + 3] = alpha;
    }
    out
}

/// Alpha-weighted linear-light area downsampling of a premultiplied BGRA sprite (`src`) to
/// `(dst_w, dst_h)`. Eliminates nearest-neighbor aliasing and dark edge halos when scaling
/// high-resolution (64-128px) application icons down to crisp header sizes (20-32px).
pub fn downsample_premul_bgra(
    src: &[u8],
    (src_w, src_h): (i32, i32),
    (dst_w, dst_h): (i32, i32),
) -> Vec<u8> {
    if src_w <= 0 || src_h <= 0 || dst_w <= 0 || dst_h <= 0 {
        return Vec::new();
    }
    let expected = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src.len() < expected {
        return Vec::new();
    }
    if src_w == dst_w && src_h == dst_h {
        return src[..expected].to_vec();
    }

    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;
    let cell_area = scale_x * scale_y;
    let sw = src_w as usize;

    for dy in 0..dst_h {
        let sy0 = dy as f32 * scale_y;
        let sy1 = (dy + 1) as f32 * scale_y;
        let iy0 = (sy0.floor() as i32).clamp(0, src_h - 1);
        let iy1 = ((sy1.ceil() as i32) - 1).clamp(iy0, src_h - 1);

        for dx in 0..dst_w {
            let sx0 = dx as f32 * scale_x;
            let sx1 = (dx + 1) as f32 * scale_x;
            let ix0 = (sx0.floor() as i32).clamp(0, src_w - 1);
            let ix1 = ((sx1.ceil() as i32) - 1).clamp(ix0, src_w - 1);

            let mut sum_a = 0.0f32;
            let mut sum_r = 0.0f32;
            let mut sum_g = 0.0f32;
            let mut sum_b = 0.0f32;

            for sy in iy0..=iy1 {
                let wy = ((sy + 1) as f32).min(sy1) - (sy as f32).max(sy0);
                if wy <= 0.0 {
                    continue;
                }
                let row = (sy as usize) * sw * 4;
                for sx in ix0..=ix1 {
                    let wx = ((sx + 1) as f32).min(sx1) - (sx as f32).max(sx0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let idx = row + (sx as usize) * 4;
                    let a = f32::from(src[idx + 3]) / 255.0;
                    if a <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let wa = w * a;
                    let inv_a = 1.0 / a;
                    let sb = (f32::from(src[idx]) / 255.0 * inv_a).min(1.0);
                    let sg = (f32::from(src[idx + 1]) / 255.0 * inv_a).min(1.0);
                    let sr = (f32::from(src[idx + 2]) / 255.0 * inv_a).min(1.0);
                    sum_a += wa;
                    sum_b += wa * sb * sb;
                    sum_g += wa * sg * sg;
                    sum_r += wa * sr * sr;
                }
            }

            if sum_a <= 0.0001 {
                continue;
            }
            let out_a = (sum_a / cell_area).clamp(0.0, 1.0);
            let out_b = (sum_b / sum_a).clamp(0.0, 1.0).sqrt() * out_a;
            let out_g = (sum_g / sum_a).clamp(0.0, 1.0).sqrt() * out_a;
            let out_r = (sum_r / sum_a).clamp(0.0, 1.0).sqrt() * out_a;
            let a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            let di = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
            out[di] = ((out_b * 255.0).round().clamp(0.0, 255.0) as u8).min(a_u8);
            out[di + 1] = ((out_g * 255.0).round().clamp(0.0, 255.0) as u8).min(a_u8);
            out[di + 2] = ((out_r * 255.0).round().clamp(0.0, 255.0) as u8).min(a_u8);
            out[di + 3] = a_u8;
        }
    }
    out
}

/// Cached premultiplied BGRA application icon.
#[derive(Clone, Debug)]
pub struct CachedIcon {
    pub size: i32,
    pub bgra: Vec<u8>,
}

/// Per-process + size cache of extracted native app icons loaded asynchronously on a dedicated
/// background worker thread so opening the App Switcher never stalls the WM animation/input loop.
#[derive(Default)]
pub struct IconCache {
    #[cfg(windows)]
    by_key: std::collections::HashMap<(String, i32), Option<CachedIcon>>,
    #[cfg(windows)]
    in_flight: std::collections::HashSet<(String, i32)>,
    #[cfg(windows)]
    worker: Option<win_paint::IconWorker>,
    revision: u64,
}

impl IconCache {
    /// Monotonic counter incremented each time one or more background icon loads complete.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[cfg(not(windows))]
    pub fn poll_ready(&mut self) -> bool {
        false
    }
}

#[cfg(windows)]
mod win_paint {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Receiver, Sender};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
        DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
        DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EnumFontFamiliesExW,
        FF_DONTCARE, FW_BOLD, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, GdiFlush, GetDC, GetObjectW,
        HBITMAP, HDC, HFONT, HGDIOBJ, LOGFONTW, OUT_TT_ONLY_PRECIS, ReleaseDC, SelectObject,
        SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
    };
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DI_NORMAL, DestroyIcon, DrawIconEx, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW,
        GetIconInfo, HICON, ICON_BIG, ICON_SMALL, ICONINFO, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        WM_GETICON,
    };
    use windows::core::{PCSTR, PCWSTR, PWSTR, s, w};

    /// Supersampling multiplier for GDI TrueType text rasterization (3x = 9 subpixels per pixel).
    const TEXT_SS: i32 = 3;

    #[derive(Copy, Clone)]
    enum FontFamily {
        Display,
        Text,
    }

    fn font_exists(face: PCWSTR) -> bool {
        unsafe extern "system" fn callback(
            _lf: *const LOGFONTW,
            _tm: *const TEXTMETRICW,
            _ty: u32,
            lparam: LPARAM,
        ) -> i32 {
            if let Some(found) = unsafe { (lparam.0 as *mut bool).as_mut() } {
                *found = true;
            }
            0
        }
        let dc = unsafe { GetDC(None) };
        if dc.is_invalid() {
            return false;
        }
        let mut lf = LOGFONTW {
            lfCharSet: DEFAULT_CHARSET,
            ..Default::default()
        };
        let slice = unsafe { face.as_wide() };
        let len = slice.len().min(lf.lfFaceName.len().saturating_sub(1));
        lf.lfFaceName[..len].copy_from_slice(&slice[..len]);
        let mut found = false;
        unsafe {
            let _ = EnumFontFamiliesExW(
                dc,
                &lf,
                Some(callback),
                LPARAM((&raw mut found) as isize),
                0,
            );
            let _ = ReleaseDC(None, dc);
        }
        found
    }

    fn preferred_face(family: FontFamily) -> PCWSTR {
        static HAS_VAR_DISPLAY: OnceLock<bool> = OnceLock::new();
        static HAS_VAR_TEXT: OnceLock<bool> = OnceLock::new();
        match family {
            FontFamily::Display => {
                if *HAS_VAR_DISPLAY.get_or_init(|| font_exists(w!("Segoe UI Variable Display"))) {
                    w!("Segoe UI Variable Display")
                } else {
                    w!("Segoe UI")
                }
            }
            FontFamily::Text => {
                if *HAS_VAR_TEXT.get_or_init(|| font_exists(w!("Segoe UI Variable Text"))) {
                    w!("Segoe UI Variable Text")
                } else {
                    w!("Segoe UI")
                }
            }
        }
    }

    fn create_ui_font(font_px: i32, weight: i32, family: FontFamily) -> HFONT {
        unsafe {
            CreateFontW(
                -font_px.max(8),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_ONLY_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                preferred_face(family),
            )
        }
    }

    struct DibCanvas {
        dc: HDC,
        bmp: HBITMAP,
        old_bmp: HGDIOBJ,
        bits: *mut u8,
        width: i32,
        height: i32,
    }

    impl DibCanvas {
        fn new(width: i32, height: i32) -> Option<Self> {
            if width <= 0 || height <= 0 {
                return None;
            }
            let dc = unsafe { CreateCompatibleDC(None) };
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) =
                (unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) })
            else {
                let _ = unsafe { DeleteDC(dc) };
                return None;
            };
            if bits.is_null() {
                let _ = unsafe { DeleteObject(bmp.into()) };
                let _ = unsafe { DeleteDC(dc) };
                return None;
            }
            let old_bmp = unsafe { SelectObject(dc, bmp.into()) };
            Some(Self {
                dc,
                bmp,
                old_bmp,
                bits: bits.cast(),
                width,
                height,
            })
        }

        fn pixels_mut(&mut self) -> &mut [u8] {
            let len = (self.width as usize) * (self.height as usize) * 4;
            unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
        }

        fn pixels(&self) -> &[u8] {
            let len = (self.width as usize) * (self.height as usize) * 4;
            unsafe { std::slice::from_raw_parts(self.bits, len) }
        }
    }

    impl Drop for DibCanvas {
        fn drop(&mut self) {
            unsafe {
                let _ = SelectObject(self.dc, self.old_bmp);
                let _ = DeleteObject(self.bmp.into());
                let _ = DeleteDC(self.dc);
            }
        }
    }

    /// Measures text width at `TEXT_SS` supersampling so spacing matches [`draw_text_aa`].
    fn measure_text_width_aa(text: &str, font_px: i32, weight: i32, family: FontFamily) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return 0;
        }
        let font = create_ui_font(font_px * TEXT_SS, weight, family);
        if font.is_invalid() {
            let _ = unsafe { DeleteDC(dc) };
            return 0;
        }
        let old_font = unsafe { SelectObject(dc, font.into()) };
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT::default();
        let _ = unsafe {
            DrawTextW(
                dc,
                &mut wide,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            )
        };
        unsafe {
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
        }
        ((rc.right - rc.left).max(0) + TEXT_SS - 1) / TEXT_SS
    }

    /// Renders crisp 3x-supersampled TrueType text as a gamma-corrected coverage mask and
    /// alpha-blends it onto a premultiplied BGRA canvas (`dst`).
    #[allow(clippy::too_many_arguments)]
    fn draw_text_aa(
        dst: &mut [u8],
        (dst_w, dst_h): (i32, i32),
        rect: Rect,
        text: &str,
        font_px: i32,
        weight: i32,
        family: FontFamily,
        color: Rgb,
        opacity: f32,
        align_center: bool,
        ellipsis: bool,
    ) {
        if rect.is_empty() || text.is_empty() || dst_w <= 0 || dst_h <= 0 || opacity <= 0.001 {
            return;
        }
        let rw = rect.width;
        let rh = rect.height;
        let hi_w = rw.saturating_mul(TEXT_SS);
        let hi_h = rh.saturating_mul(TEXT_SS);
        let Some(mut hi) = DibCanvas::new(hi_w, hi_h) else {
            return;
        };
        hi.pixels_mut().fill(0);

        let font = create_ui_font(font_px * TEXT_SS, weight, family);
        if font.is_invalid() {
            return;
        }
        let old_font = unsafe { SelectObject(hi.dc, font.into()) };
        unsafe {
            let _ = SetBkMode(hi.dc, TRANSPARENT);
            let _ = SetTextColor(hi.dc, COLORREF(0x00FF_FFFF));
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: hi_w,
            bottom: hi_h,
        };
        let mut flags = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
        flags |= if align_center { DT_CENTER } else { DT_LEFT };
        if ellipsis {
            flags |= DT_END_ELLIPSIS;
        }
        let _ = unsafe { DrawTextW(hi.dc, &mut wide, &mut rc, flags) };
        let _ = unsafe { GdiFlush() };
        unsafe {
            let _ = SelectObject(hi.dc, old_font);
            let _ = DeleteObject(font.into());
        }

        let hi_px = hi.pixels();
        let hi_stride = (hi_w as usize) * 4;
        let dst_stride = (dst_w as usize) * 4;
        let op = opacity.clamp(0.0, 1.0);
        // Light text on dark surfaces benefits from slightly stronger mid-tone glyph weight so
        // thin stems remain effortless to read without looking washed out.
        let text_lum = 0.2126 * f32::from(color[0])
            + 0.7152 * f32::from(color[1])
            + 0.0722 * f32::from(color[2]);
        let gamma = if text_lum >= 140.0 { 0.92 } else { 0.97 };

        let x0 = rect.x.max(0);
        let y0 = rect.y.max(0);
        let x1 = rect.right().min(dst_w);
        let y1 = rect.bottom().min(dst_h);

        for dy in y0..y1 {
            let ly = (dy - rect.y) as usize;
            let sy_base = ly * (TEXT_SS as usize);
            let dst_row = (dy as usize) * dst_stride;
            for dx in x0..x1 {
                let lx = (dx - rect.x) as usize;
                let sx_base = lx * (TEXT_SS as usize);
                let mut sum: u32 = 0;
                for oy in 0..(TEXT_SS as usize) {
                    let row_off = (sy_base + oy) * hi_stride + sx_base * 4;
                    for ox in 0..(TEXT_SS as usize) {
                        // Green channel holds the grayscale glyph coverage (white on black).
                        sum += u32::from(hi_px[row_off + ox * 4 + 1]);
                    }
                }
                if sum == 0 {
                    continue;
                }
                let raw_cov = (sum as f32) / ((TEXT_SS * TEXT_SS) as f32 * 255.0);
                let cov = raw_cov.powf(gamma) * op;
                if cov <= 0.002 {
                    continue;
                }
                let di = dst_row + (dx as usize) * 4;
                let mut px = [dst[di], dst[di + 1], dst[di + 2], dst[di + 3]];
                blend_straight_over_premul(&mut px, color, cov);
                dst[di..di + 4].copy_from_slice(&px);
            }
        }
    }

    fn icon_native_size(hicon: HICON) -> i32 {
        let mut info = ICONINFO::default();
        if unsafe { GetIconInfo(hicon, &mut info) }.is_err() {
            return 0;
        }
        let mut native = 0i32;
        if !info.hbmColor.is_invalid() {
            let mut bmp = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    info.hbmColor.into(),
                    size_of::<BITMAP>() as i32,
                    Some((&raw mut bmp).cast()),
                )
            };
            if got != 0 {
                native = bmp.bmWidth.max(bmp.bmHeight.abs());
            }
        } else if !info.hbmMask.is_invalid() {
            let mut bmp = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    info.hbmMask.into(),
                    size_of::<BITMAP>() as i32,
                    Some((&raw mut bmp).cast()),
                )
            };
            if got != 0 {
                native = bmp.bmWidth.max((bmp.bmHeight.abs()) / 2);
            }
        }
        unsafe {
            if !info.hbmColor.is_invalid() {
                let _ = DeleteObject(info.hbmColor.into());
            }
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask.into());
            }
        }
        native
    }

    fn rasterize_hicon_crisp(hicon: HICON, target_size: i32) -> Option<CachedIcon> {
        let native = icon_native_size(hicon);
        // Rasterize at the icon's native high resolution (clamped <= 128px) then area-downsample
        // in linear light so icons never suffer from GDI nearest-neighbor DrawIconEx jaggies.
        let render_size = if native >= target_size {
            native.clamp(target_size, 128)
        } else {
            target_size
        };
        let mut black = DibCanvas::new(render_size, render_size)?;
        let mut white = DibCanvas::new(render_size, render_size)?;
        fill_solid_rgb(black.pixels_mut(), [0, 0, 0]);
        fill_solid_rgb(white.pixels_mut(), [255, 255, 255]);
        let ok_b = unsafe {
            DrawIconEx(
                black.dc,
                0,
                0,
                hicon,
                render_size,
                render_size,
                0,
                None,
                DI_NORMAL,
            )
        };
        let ok_w = unsafe {
            DrawIconEx(
                white.dc,
                0,
                0,
                hicon,
                render_size,
                render_size,
                0,
                None,
                DI_NORMAL,
            )
        };
        let _ = unsafe { GdiFlush() };
        if ok_b.is_err() || ok_w.is_err() {
            return None;
        }
        let raw_premul = recover_premul_from_matte(black.pixels(), white.pixels());
        let bgra = downsample_premul_bgra(
            &raw_premul,
            (render_size, render_size),
            (target_size, target_size),
        );
        Some(CachedIcon {
            size: target_size,
            bgra,
        })
    }

    fn extract_high_res_exe_icon(path: &[u16], desired_px: i32) -> Option<HICON> {
        type PrivateExtractIconsWFn =
            unsafe extern "system" fn(PCWSTR, i32, i32, i32, *mut HICON, *mut u32, u32, u32) -> u32;
        let user32 = unsafe { GetModuleHandleW(w!("user32.dll")) }.ok()?;
        let proc = unsafe { GetProcAddress(user32, PCSTR(s!("PrivateExtractIconsW").as_ptr())) }?;
        let extract: PrivateExtractIconsWFn = unsafe { std::mem::transmute(proc) };
        for px in [desired_px, 64, 48] {
            let mut hicon = HICON::default();
            let mut id = 0u32;
            let got = unsafe {
                extract(
                    PCWSTR(path.as_ptr()),
                    0,
                    px,
                    px,
                    &raw mut hicon,
                    &raw mut id,
                    1,
                    0,
                )
            };
            if got >= 1 && !hicon.is_invalid() {
                return Some(hicon);
            }
        }
        None
    }

    fn exe_path_for_hwnd(hwnd: isize) -> Option<Vec<u16>> {
        let pid = crate::win32::Win32Backend::current_pid(hwnd)?;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        ok.ok()?;
        buf.truncate(len as usize);
        buf.push(0);
        Some(buf)
    }

    fn extract_icon_for_hwnd(hwnd: isize, size: i32) -> Option<CachedIcon> {
        let h = HWND(hwnd as *mut _);
        let min_hi = (size * 2).max(48);
        let mut fallback_owned_by_window: Option<(HICON, i32)> = None;

        // 1. Window's own big icon (prefer immediately only if it is genuinely high-resolution).
        for kind in [ICON_BIG, ICON_SMALL] {
            let mut result: usize = 0;
            let sent = unsafe {
                SendMessageTimeoutW(
                    h,
                    WM_GETICON,
                    WPARAM(kind as usize),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    15,
                    Some(&mut result),
                )
            };
            if sent.0 != 0 && result != 0 {
                let icon = HICON(result as *mut _);
                let native = icon_native_size(icon);
                if native >= min_hi
                    && let Some(rendered) = rasterize_hicon_crisp(icon, size)
                {
                    return Some(rendered);
                }
                if fallback_owned_by_window.is_none_or(|(_, best)| native > best) {
                    fallback_owned_by_window = Some((icon, native));
                }
            }
        }

        // 2. Class big icon if high-res.
        for idx in [GCLP_HICON, GCLP_HICONSM] {
            let raw = unsafe { GetClassLongPtrW(h, idx) };
            if raw != 0 {
                let icon = HICON(raw as *mut _);
                let native = icon_native_size(icon);
                if native >= min_hi
                    && let Some(rendered) = rasterize_hicon_crisp(icon, size)
                {
                    return Some(rendered);
                }
                if fallback_owned_by_window.is_none_or(|(_, best)| native > best) {
                    fallback_owned_by_window = Some((icon, native));
                }
            }
        }

        // 3. High-resolution (128px) executable icon resource -> area-downsampled to Retina quality.
        if let Some(path) = exe_path_for_hwnd(hwnd) {
            if let Some(hi_icon) = extract_high_res_exe_icon(&path, 128) {
                let rendered = rasterize_hicon_crisp(hi_icon, size);
                let _ = unsafe { DestroyIcon(hi_icon) };
                if rendered.is_some() {
                    return rendered;
                }
            }
            let mut shfi = SHFILEINFOW::default();
            let ret = unsafe {
                SHGetFileInfoW(
                    PCWSTR(path.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut shfi),
                    size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                )
            };
            if ret != 0 && !shfi.hIcon.is_invalid() {
                let native = icon_native_size(shfi.hIcon);
                let use_shell = fallback_owned_by_window.is_none_or(|(_, best)| native >= best);
                if use_shell {
                    let rendered = rasterize_hicon_crisp(shfi.hIcon, size);
                    let _ = unsafe { DestroyIcon(shfi.hIcon) };
                    if rendered.is_some() {
                        return rendered;
                    }
                } else {
                    let _ = unsafe { DestroyIcon(shfi.hIcon) };
                }
            }
        }

        // 4. Fall back to the best window/class icon we found (never DestroyIcon on it).
        if let Some((icon, _)) = fallback_owned_by_window {
            return rasterize_hicon_crisp(icon, size);
        }
        None
    }

    struct IconJob {
        key: String,
        hwnd: isize,
        size: i32,
    }

    struct IconResult {
        key: String,
        size: i32,
        icon: Option<CachedIcon>,
    }

    pub(super) struct IconWorker {
        tx: Sender<IconJob>,
        rx: Receiver<IconResult>,
    }

    impl IconWorker {
        fn spawn() -> Option<Self> {
            let (job_tx, job_rx) = mpsc::channel::<IconJob>();
            let (res_tx, res_rx) = mpsc::channel::<IconResult>();
            std::thread::Builder::new()
                .name("motionwm-icon-loader".into())
                .spawn(move || {
                    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                    while let Ok(job) = job_rx.recv() {
                        let icon = extract_icon_for_hwnd(job.hwnd, job.size);
                        if res_tx
                            .send(IconResult {
                                key: job.key,
                                size: job.size,
                                icon,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    if com_ok {
                        unsafe { CoUninitialize() };
                    }
                })
                .ok()?;
            Some(Self {
                tx: job_tx,
                rx: res_rx,
            })
        }
    }

    impl IconCache {
        /// Drains any icons finished by the background loader without blocking. Returns `true`
        /// if one or more cache entries were populated so callers can repaint switcher chrome.
        pub fn poll_ready(&mut self) -> bool {
            let Some(worker) = self.worker.as_ref() else {
                return false;
            };
            let mut updated = false;
            while let Ok(res) = worker.rx.try_recv() {
                let cache_key = (res.key, res.size);
                self.in_flight.remove(&cache_key);
                self.by_key.insert(cache_key, res.icon);
                updated = true;
            }
            if updated {
                self.revision = self.revision.wrapping_add(1);
            }
            updated
        }

        /// Non-blocking icon lookup: returns the cached icon if ready, otherwise enqueues a
        /// background extraction on the worker thread and returns `None` immediately so the WM
        /// animation and input loop never stalls on disk or shell I/O.
        pub fn get_or_load(
            &mut self,
            hwnd: isize,
            process_name: &str,
            size: i32,
        ) -> Option<&CachedIcon> {
            let sz = size.clamp(16, 64);
            let key = if process_name.trim().is_empty() {
                format!("hwnd:{hwnd}")
            } else {
                process_name.trim().to_ascii_lowercase()
            };
            let cache_key = (key.clone(), sz);
            if self.by_key.contains_key(&cache_key) {
                return self.by_key.get(&cache_key).and_then(Option::as_ref);
            }
            if self.in_flight.insert(cache_key.clone()) {
                if self.worker.is_none() {
                    self.worker = IconWorker::spawn();
                }
                if let Some(worker) = self.worker.as_ref() {
                    if worker
                        .tx
                        .send(IconJob {
                            key,
                            hwnd,
                            size: sz,
                        })
                        .is_err()
                    {
                        self.in_flight.remove(&cache_key);
                        self.worker = None;
                    }
                } else {
                    self.in_flight.remove(&cache_key);
                }
            }
            None
        }
    }

    fn draw_icon_placeholder(
        dst: &mut [u8],
        dims: (i32, i32),
        rect: Rect,
        label: &str,
        dark_theme: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        let (fill_rgb, fill_alpha, border_rgb, border_alpha, fg_rgb) = if dark_theme {
            (
                [0xFF, 0xFF, 0xFF],
                0.08,
                [0xFF, 0xFF, 0xFF],
                0.14,
                [0xDC, 0xE2, 0xEE],
            )
        } else {
            (
                [0x0F, 0x17, 0x2A],
                0.06,
                [0x0F, 0x17, 0x2A],
                0.14,
                [0x33, 0x3C, 0x4E],
            )
        };
        let radius = ((rect.width.min(rect.height) as f32) * 0.24).max(3.0);
        draw_rounded_surface(
            dst,
            dims,
            rect,
            &RoundedSurfaceStyle {
                top_rgb: fill_rgb,
                bottom_rgb: fill_rgb,
                fill_alpha,
                radius,
                border_width: 1.0,
                border_rgb: Some(border_rgb),
                border_alpha,
                top_sheen_alpha: 0.0,
                ..Default::default()
            },
        );
        if let Some(ch) = label
            .chars()
            .find(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_uppercase())
        {
            let mut buf = [0u8; 4];
            let glyph = ch.encode_utf8(&mut buf);
            let font_px = ((rect.height as f32) * 0.56).round().max(10.0) as i32;
            draw_text_aa(
                dst,
                dims,
                rect,
                glyph,
                font_px,
                FW_SEMIBOLD.0 as i32,
                FontFamily::Display,
                fg_rgb,
                0.86,
                true,
                false,
            );
        }
    }

    /// Paints a sleek, high-DPI frosted obsidian/porcelain EasyMotion keycap badge with soft drop
    /// shadow, subtle vertical depth gradient, top specular sheen, and 3x-supersampled typography.
    pub fn paint_jump_badge(
        label: &str,
        matched_len: usize,
        dimmed: bool,
        dpi: u32,
        accent_rgb: Rgb,
        dark_theme: bool,
        compact: bool,
    ) -> JumpBadgeSprite {
        let scale = |logical: i32| ((logical as f32) * (dpi.max(96) as f32) / 96.0).round() as i32;
        let scale_f = |logical: f32| logical * (dpi.max(96) as f32) / 96.0;

        let pill_h = scale(if compact { 28 } else { 32 }).max(22);
        let font_px = scale(if compact { 14 } else { 16 }).max(11);
        let pad_x = scale(if compact { 9 } else { 11 }).max(6);
        let text_w =
            measure_text_width_aa(label, font_px, FW_SEMIBOLD.0 as i32, FontFamily::Display);
        let pill_w = (text_w + pad_x * 2).max(pill_h);
        let shadow_pad = scale(10).max(6);
        let total_w = pill_w + shadow_pad * 2;
        let total_h = pill_h + shadow_pad * 2;
        let pill = Rect::new(shadow_pad, shadow_pad, pill_w, pill_h);

        let (style, fg_primary, fg_matched, fg_next, text_alpha) = if dark_theme {
            if dimmed {
                (
                    RoundedSurfaceStyle {
                        top_rgb: [0x1C, 0x1F, 0x2B],
                        bottom_rgb: [0x15, 0x18, 0x22],
                        fill_alpha: 0.42,
                        radius: scale_f(8.0),
                        border_width: scale_f(1.0).max(1.0),
                        border_rgb: Some([0x5A, 0x62, 0x7A]),
                        border_alpha: 0.30,
                        top_sheen_alpha: 0.04,
                        shadow_rgb: [0, 0, 0],
                        shadow_alpha: 0.20,
                        shadow_blur: scale_f(4.5),
                        shadow_offset_y: scale_f(2.0),
                        glow_rgb: None,
                        glow_alpha: 0.0,
                        glow_blur: 0.0,
                    },
                    [0x98, 0xA0, 0xB8],
                    [0x6A, 0x72, 0x88],
                    [0x98, 0xA0, 0xB8],
                    0.50,
                )
            } else {
                let rim = mix_rgb(accent_rgb, [0xFF, 0xFF, 0xFF], 0.16);
                let bright_next = mix_rgb(accent_rgb, [0xFF, 0xFF, 0xFF], 0.28);
                (
                    RoundedSurfaceStyle {
                        top_rgb: [0x24, 0x29, 0x3A],
                        bottom_rgb: [0x15, 0x18, 0x23],
                        fill_alpha: 0.94,
                        radius: scale_f(8.0),
                        border_width: scale_f(1.35).max(1.0),
                        border_rgb: Some(rim),
                        border_alpha: 0.88,
                        top_sheen_alpha: 0.18,
                        shadow_rgb: [0x04, 0x05, 0x0A],
                        shadow_alpha: 0.58,
                        shadow_blur: scale_f(6.5),
                        shadow_offset_y: scale_f(2.8),
                        glow_rgb: Some(accent_rgb),
                        glow_alpha: 0.22,
                        glow_blur: scale_f(4.5),
                    },
                    [0xF6, 0xF8, 0xFF],
                    [0x6B, 0x74, 0x90],
                    bright_next,
                    1.0,
                )
            }
        } else if dimmed {
            (
                RoundedSurfaceStyle {
                    top_rgb: [0xF5, 0xF7, 0xFC],
                    bottom_rgb: [0xE9, 0xED, 0xF6],
                    fill_alpha: 0.45,
                    radius: scale_f(8.0),
                    border_width: scale_f(1.0).max(1.0),
                    border_rgb: Some([0xA8, 0xB2, 0xC6]),
                    border_alpha: 0.35,
                    top_sheen_alpha: 0.10,
                    shadow_rgb: [0x0F, 0x17, 0x2A],
                    shadow_alpha: 0.10,
                    shadow_blur: scale_f(4.0),
                    shadow_offset_y: scale_f(1.5),
                    glow_rgb: None,
                    glow_alpha: 0.0,
                    glow_blur: 0.0,
                },
                [0x64, 0x6E, 0x82],
                [0x9A, 0xA4, 0xB8],
                [0x64, 0x6E, 0x82],
                0.55,
            )
        } else {
            let rim = mix_rgb(accent_rgb, [0x14, 0x18, 0x24], 0.10);
            let strong_next = mix_rgb(accent_rgb, [0x0B, 0x12, 0x20], 0.25);
            (
                RoundedSurfaceStyle {
                    top_rgb: [0xFF, 0xFF, 0xFF],
                    bottom_rgb: [0xF0, 0xF3, 0xFA],
                    fill_alpha: 0.96,
                    radius: scale_f(8.0),
                    border_width: scale_f(1.4).max(1.0),
                    border_rgb: Some(rim),
                    border_alpha: 0.90,
                    top_sheen_alpha: 0.45,
                    shadow_rgb: [0x0F, 0x17, 0x2A],
                    shadow_alpha: 0.26,
                    shadow_blur: scale_f(6.0),
                    shadow_offset_y: scale_f(2.5),
                    glow_rgb: Some(accent_rgb),
                    glow_alpha: 0.16,
                    glow_blur: scale_f(4.0),
                },
                [0x15, 0x19, 0x26],
                [0x9A, 0xA3, 0xB8],
                strong_next,
                1.0,
            )
        };

        let mut bgra = vec![0u8; (total_w as usize) * (total_h as usize) * 4];
        draw_rounded_surface(&mut bgra, (total_w, total_h), pill, &style);

        // Optical vertical nudge (-1px) so uppercase letters sit dead-center inside the keycap.
        let text_rect = Rect::new(pill.x, pill.y - (scale(1) / 2), pill.width, pill.height);
        if matched_len > 0 && matched_len < label.len() && !dimmed {
            let (head, tail) = label.split_at(matched_len);
            let w_head =
                measure_text_width_aa(head, font_px, FW_SEMIBOLD.0 as i32, FontFamily::Display);
            let w_tail =
                measure_text_width_aa(tail, font_px, FW_BOLD.0 as i32, FontFamily::Display);
            let gap = scale(1);
            let total_text_w = w_head + gap + w_tail;
            let start_x = pill.x + (pill.width - total_text_w) / 2;
            draw_text_aa(
                &mut bgra,
                (total_w, total_h),
                Rect::new(start_x, text_rect.y, w_head.max(1), text_rect.height),
                head,
                font_px,
                FW_SEMIBOLD.0 as i32,
                FontFamily::Display,
                fg_matched,
                text_alpha,
                false,
                false,
            );
            draw_text_aa(
                &mut bgra,
                (total_w, total_h),
                Rect::new(
                    start_x + w_head + gap,
                    text_rect.y,
                    w_tail.max(1),
                    text_rect.height,
                ),
                tail,
                font_px,
                FW_BOLD.0 as i32,
                FontFamily::Display,
                fg_next,
                text_alpha,
                false,
                false,
            );
        } else {
            draw_text_aa(
                &mut bgra,
                (total_w, total_h),
                text_rect,
                label,
                font_px,
                FW_SEMIBOLD.0 as i32,
                FontFamily::Display,
                fg_primary,
                text_alpha,
                true,
                false,
            );
        }

        JumpBadgeSprite {
            width: total_w,
            height: total_h,
            pill,
            bgra,
        }
    }

    /// Paints the standalone frosted switcher backdrop layer (drawn below the GPU selection ring).
    ///
    /// When `has_acrylic_backdrop` is true, `ACCENT_ENABLE_ACRYLICBLURBEHIND` already renders our
    /// exact dark/light frosted Acrylic glass behind the DirectComposition tree, so this layer
    /// stays completely clear (avoiding milky double-tinting).
    pub fn paint_switcher_backdrop(
        layout: &SwitcherLayout,
        dpi: u32,
        dark_theme: bool,
        has_acrylic_backdrop: bool,
    ) -> Vec<u8> {
        let scale_f = |logical: f32| logical * (dpi.max(96) as f32) / 96.0;
        let pw = layout.panel.width;
        let ph = layout.panel.height;
        if pw <= 0 || ph <= 0 {
            return Vec::new();
        }
        let mut px = vec![0u8; (pw as usize) * (ph as usize) * 4];
        if has_acrylic_backdrop {
            return px;
        }
        let (panel_rgb, panel_alpha, panel_border, panel_border_alpha) = if dark_theme {
            ([0x10, 0x13, 0x1B], 0.86, [0xFF, 0xFF, 0xFF], 0.12)
        } else {
            ([0xF5, 0xF7, 0xFB], 0.92, [0x0F, 0x17, 0x2A], 0.10)
        };
        draw_rounded_surface(
            &mut px,
            (pw, ph),
            Rect::new(0, 0, pw, ph),
            &RoundedSurfaceStyle {
                top_rgb: panel_rgb,
                bottom_rgb: panel_rgb,
                fill_alpha: panel_alpha,
                radius: layout.panel_radius_px as f32,
                border_width: scale_f(1.0).max(1.0),
                border_rgb: Some(panel_border),
                border_alpha: panel_border_alpha,
                top_sheen_alpha: 0.0,
                ..Default::default()
            },
        );
        px
    }

    /// Paints the standalone crisp GPU selection highlight frame (`TileUnderLayer` style) sized to
    /// one card's outer rectangle so DirectComposition can glide it smoothly between cards at vsync.
    pub fn paint_switcher_selection_frame(
        (width, height): (i32, i32),
        radius_px: i32,
        dpi: u32,
        accent_rgb: Rgb,
        dark_theme: bool,
    ) -> Vec<u8> {
        if width <= 0 || height <= 0 {
            return Vec::new();
        }
        let scale_f = |logical: f32| logical * (dpi.max(96) as f32) / 96.0;
        let (sel_fill_rgb, sel_fill_alpha) = if dark_theme {
            (mix_rgb([0xFF, 0xFF, 0xFF], accent_rgb, 0.35), 0.14)
        } else {
            (accent_rgb, 0.11)
        };
        let mut px = vec![0u8; (width as usize) * (height as usize) * 4];
        draw_rounded_surface(
            &mut px,
            (width, height),
            Rect::new(0, 0, width, height),
            &RoundedSurfaceStyle {
                top_rgb: sel_fill_rgb,
                bottom_rgb: sel_fill_rgb,
                fill_alpha: sel_fill_alpha,
                radius: radius_px as f32,
                border_width: scale_f(2.0).max(2.0),
                border_rgb: Some(accent_rgb),
                border_alpha: 0.95,
                top_sheen_alpha: 0.0,
                ..Default::default()
            },
        );
        px
    }

    /// Paints the App Switcher chrome layer (headers, Retina icons, steady uniform-weight titles,
    /// minimized placeholders, and grouped instance tabs). When `include_backdrop_and_selection`
    /// is `false` (Hybrid DComp mode), the backdrop and animated selection frame live on separate
    /// GPU layers underneath so cycling never shifts typography or repaints the panel.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_switcher_surface(
        layout: &SwitcherLayout,
        model: &SwitcherModel,
        dpi: u32,
        accent_rgb: Rgb,
        dark_theme: bool,
        live_thumbnails_overlaid: bool,
        has_acrylic_backdrop: bool,
        include_backdrop_and_selection: bool,
        icons: &mut IconCache,
    ) -> Vec<u8> {
        let scale = |logical: i32| ((logical as f32) * (dpi.max(96) as f32) / 96.0).round() as i32;
        let scale_f = |logical: f32| logical * (dpi.max(96) as f32) / 96.0;
        let pw = layout.panel.width;
        let ph = layout.panel.height;
        if pw <= 0 || ph <= 0 {
            return Vec::new();
        }

        let (
            sel_fill_rgb,
            sel_fill_alpha,
            placeholder_rgb,
            placeholder_alpha,
            text_primary,
            text_muted,
        ) = if dark_theme {
            (
                mix_rgb([0xFF, 0xFF, 0xFF], accent_rgb, 0.35),
                0.14,
                [0xFF, 0xFF, 0xFF],
                0.045,
                [0xF2, 0xF4, 0xF8],
                [0x92, 0x99, 0xAB],
            )
        } else {
            (
                accent_rgb,
                0.11,
                [0x0F, 0x17, 0x2A],
                0.045,
                [0x16, 0x19, 0x22],
                [0x6A, 0x71, 0x84],
            )
        };

        let mut panel_px = if include_backdrop_and_selection {
            paint_switcher_backdrop(layout, dpi, dark_theme, has_acrylic_backdrop)
        } else {
            vec![0u8; (pw as usize) * (ph as usize) * 4]
        };

        let header_font_px = scale(13).max(11);
        let tag_font_px = scale(12).max(10);
        let sub_font_px = scale(12).max(10);
        let icon_header_sz = scale(20).clamp(16, 32);
        let icon_large_sz = scale(48).clamp(36, 64);
        let pad_sm = scale(8);
        let y_nudge = scale(1) / 2;
        let show_ws_tag = model.scope != crate::config::SwitcherScope::Workspace;
        // Uniform steady font weight across ALL cards so cycling selection never reflows or
        // shifts glyph width/ellipsis.
        let title_weight = FW_MEDIUM.0 as i32;

        // 2. Render each visible window card.
        for card in &layout.cards {
            let Some(group) = model.groups.get(card.group_index) else {
                continue;
            };
            let entry = group.current();
            let selected = card.group_index == model.selected;

            if include_backdrop_and_selection && selected {
                draw_rounded_surface(
                    &mut panel_px,
                    (pw, ph),
                    card.outer,
                    &RoundedSurfaceStyle {
                        top_rgb: sel_fill_rgb,
                        bottom_rgb: sel_fill_rgb,
                        fill_alpha: sel_fill_alpha,
                        radius: layout.card_radius_px as f32,
                        border_width: scale_f(2.0).max(2.0),
                        border_rgb: Some(accent_rgb),
                        border_alpha: 0.95,
                        top_sheen_alpha: 0.0,
                        ..Default::default()
                    },
                );
            }

            let right_tag = if group.instances.len() > 1 {
                Some(format!("×{}", group.instances.len()))
            } else if entry.is_special || entry.is_minimized || entry.is_pinned || show_ws_tag {
                Some(entry.compact_badge_text())
            } else {
                None
            };

            if !card.thumb.is_empty() {
                let placeholder_name = if !entry.process_name.trim().is_empty() {
                    entry.process_name.as_str()
                } else {
                    entry.display_title()
                };
                let iy = card.header.y + (card.header.height - icon_header_sz) / 2;
                if let Some(icon) =
                    icons.get_or_load(entry.hwnd, &entry.process_name, icon_header_sz)
                {
                    let icon_y = card.header.y + (card.header.height - icon.size) / 2;
                    blit_premul(
                        &mut panel_px,
                        (pw, ph),
                        (card.header.x, icon_y),
                        &icon.bgra,
                        (icon.size, icon.size),
                    );
                } else {
                    draw_icon_placeholder(
                        &mut panel_px,
                        (pw, ph),
                        Rect::new(card.header.x, iy, icon_header_sz, icon_header_sz),
                        placeholder_name,
                        dark_theme,
                    );
                }
                let text_left = card.header.x + icon_header_sz + pad_sm;

                let mut title_right = card.header.right();
                if let Some(ref tag) = right_tag {
                    let tag_w = measure_text_width_aa(
                        tag,
                        tag_font_px,
                        FW_NORMAL.0 as i32,
                        FontFamily::Text,
                    );
                    let tag_x = card.header.right() - tag_w;
                    draw_text_aa(
                        &mut panel_px,
                        (pw, ph),
                        Rect::new(
                            tag_x,
                            card.header.y - y_nudge,
                            tag_w.max(1),
                            card.header.height,
                        ),
                        tag,
                        tag_font_px,
                        FW_NORMAL.0 as i32,
                        FontFamily::Text,
                        text_muted,
                        0.72,
                        false,
                        false,
                    );
                    title_right = tag_x - pad_sm;
                }

                let title_w = (title_right - text_left).max(1);
                let header_text = if group.instances.len() > 1 {
                    group.app_name.as_str()
                } else {
                    entry.display_title()
                };
                draw_text_aa(
                    &mut panel_px,
                    (pw, ph),
                    Rect::new(
                        text_left,
                        card.header.y - y_nudge,
                        title_w,
                        card.header.height,
                    ),
                    header_text,
                    header_font_px,
                    title_weight,
                    FontFamily::Text,
                    text_primary,
                    0.94,
                    false,
                    true,
                );

                if !live_thumbnails_overlaid || entry.is_minimized {
                    draw_rounded_surface(
                        &mut panel_px,
                        (pw, ph),
                        card.thumb,
                        &RoundedSurfaceStyle {
                            top_rgb: placeholder_rgb,
                            bottom_rgb: placeholder_rgb,
                            fill_alpha: placeholder_alpha,
                            radius: scale_f(7.0),
                            border_width: 0.0,
                            border_rgb: None,
                            border_alpha: 0.0,
                            top_sheen_alpha: 0.0,
                            ..Default::default()
                        },
                    );
                    let center_x = card.thumb.x + card.thumb.width / 2;
                    let center_y = card.thumb.y + card.thumb.height / 2;
                    let ix = center_x - icon_large_sz / 2;
                    let iy = center_y - icon_large_sz / 2 - scale(10);
                    if let Some(icon) =
                        icons.get_or_load(entry.hwnd, &entry.process_name, icon_large_sz)
                    {
                        let bx = center_x - icon.size / 2;
                        let by = center_y - icon.size / 2 - scale(10);
                        blit_premul(
                            &mut panel_px,
                            (pw, ph),
                            (bx, by),
                            &icon.bgra,
                            (icon.size, icon.size),
                        );
                    } else {
                        draw_icon_placeholder(
                            &mut panel_px,
                            (pw, ph),
                            Rect::new(ix, iy, icon_large_sz, icon_large_sz),
                            placeholder_name,
                            dark_theme,
                        );
                    }
                    let caption_y = iy + icon_large_sz + scale(6);
                    let caption_h = (card.thumb.bottom() - caption_y).max(scale(16));
                    let caption = if entry.is_minimized {
                        "Minimized"
                    } else if !entry.process_name.is_empty() {
                        entry.process_name.as_str()
                    } else {
                        "Window"
                    };
                    draw_text_aa(
                        &mut panel_px,
                        (pw, ph),
                        Rect::new(
                            card.thumb.x + pad_sm,
                            caption_y,
                            card.thumb.width - pad_sm * 2,
                            caption_h,
                        ),
                        caption,
                        sub_font_px,
                        FW_NORMAL.0 as i32,
                        FontFamily::Text,
                        text_muted,
                        0.85,
                        true,
                        true,
                    );
                }
            } else {
                let icon_y = card.outer.y + scale(16);
                let placeholder_name = if !entry.process_name.trim().is_empty() {
                    entry.process_name.as_str()
                } else {
                    entry.display_title()
                };
                if let Some(icon) =
                    icons.get_or_load(entry.hwnd, &entry.process_name, icon_large_sz)
                {
                    let ix = card.outer.x + (card.outer.width - icon.size) / 2;
                    blit_premul(
                        &mut panel_px,
                        (pw, ph),
                        (ix, icon_y),
                        &icon.bgra,
                        (icon.size, icon.size),
                    );
                } else {
                    let ix = card.outer.x + (card.outer.width - icon_large_sz) / 2;
                    draw_icon_placeholder(
                        &mut panel_px,
                        (pw, ph),
                        Rect::new(ix, icon_y, icon_large_sz, icon_large_sz),
                        placeholder_name,
                        dark_theme,
                    );
                }
                if let Some(ref tag) = right_tag {
                    let tag_w = measure_text_width_aa(
                        tag,
                        tag_font_px,
                        FW_NORMAL.0 as i32,
                        FontFamily::Text,
                    );
                    draw_text_aa(
                        &mut panel_px,
                        (pw, ph),
                        Rect::new(
                            card.outer.right() - tag_w - scale(8),
                            card.outer.y + scale(6),
                            tag_w.max(1),
                            scale(16),
                        ),
                        tag,
                        tag_font_px,
                        FW_NORMAL.0 as i32,
                        FontFamily::Text,
                        text_muted,
                        0.72,
                        false,
                        false,
                    );
                }
                let label = compact_card_label(model.scope, group, entry);
                draw_text_aa(
                    &mut panel_px,
                    (pw, ph),
                    card.footer,
                    label,
                    header_font_px,
                    title_weight,
                    FontFamily::Text,
                    text_primary,
                    0.94,
                    true,
                    true,
                );
            }
        }

        // 3. Optional grouped instance tabs (only shown in Grouped scope with >1 instances).
        if let Some(group) = model.selected_group() {
            for tab in &layout.instances {
                let Some(inst) = group.instances.get(tab.instance_index) else {
                    continue;
                };
                let is_active = tab.instance_index == group.active_instance;
                if is_active {
                    draw_rounded_surface(
                        &mut panel_px,
                        (pw, ph),
                        tab.rect,
                        &RoundedSurfaceStyle {
                            top_rgb: sel_fill_rgb,
                            bottom_rgb: sel_fill_rgb,
                            fill_alpha: sel_fill_alpha,
                            radius: scale_f(6.0),
                            border_width: scale_f(1.5).max(1.0),
                            border_rgb: Some(accent_rgb),
                            border_alpha: 0.85,
                            top_sheen_alpha: 0.0,
                            ..Default::default()
                        },
                    );
                }
                draw_text_aa(
                    &mut panel_px,
                    (pw, ph),
                    Rect::new(
                        tab.rect.x + scale(10),
                        tab.rect.y - y_nudge,
                        (tab.rect.width - scale(20)).max(1),
                        tab.rect.height,
                    ),
                    inst.display_title(),
                    sub_font_px,
                    title_weight,
                    FontFamily::Text,
                    if is_active { text_primary } else { text_muted },
                    if is_active { 0.96 } else { 0.82 },
                    true,
                    true,
                );
            }
        }

        panel_px
    }

    /// Renders a crisp high-DPI workspace name label (with subtle readability shadow) at 1:1
    /// screen pixels into a premultiplied BGRA sprite, clamped to `max_width_px` with ellipsis.
    pub fn paint_workspace_label(
        text: &str,
        max_width_px: i32,
        dpi: u32,
        active: bool,
    ) -> WorkspaceLabelSprite {
        const MAX_LABEL_CHARS: usize = 128;
        let sanitized: String = text
            .chars()
            .filter_map(|c| match c {
                '\r' | '\n' | '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .take(MAX_LABEL_CHARS)
            .collect();
        let trimmed = sanitized.trim();
        if trimmed.is_empty() || max_width_px <= 0 {
            return WorkspaceLabelSprite {
                width: 0,
                height: 0,
                bgra: Vec::new(),
            };
        }

        let scale = dpi.max(96) as f32 / 96.0;
        let font_px = (16.0 * scale).round().max(10.0) as i32;
        let weight = if active {
            FW_BOLD.0 as i32
        } else {
            FW_SEMIBOLD.0 as i32
        };

        let measured_w = measure_text_width_aa(trimmed, font_px, weight, FontFamily::Display);
        let pad_x = (3.0 * scale).round() as i32;
        let total_w = (measured_w.saturating_add(pad_x.saturating_mul(2))).clamp(1, max_width_px);
        let total_h = ((font_px as f32 * 1.45).ceil() as i32 + (4.0 * scale).round() as i32).max(1);

        let eff_pad_x = pad_x.min((total_w - 1) / 2);
        let text_w = (total_w - eff_pad_x * 2).max(1);

        let spread = (1.0 * scale).round().max(1.0) as i32;
        let shadow_y = (1.5 * scale).round().max(1.0) as i32;
        let top_pad = spread;
        let bottom_pad = shadow_y.max(spread);
        let text_h = (total_h - top_pad - bottom_pad).max(1);
        let text_rect = Rect::new(eff_pad_x, top_pad, text_w, text_h);

        let (fg_rgb, fg_opacity, shadow_alpha, halo_alpha) = if active {
            ([248, 250, 252], 0.98, 0.48, 0.14)
        } else {
            ([203, 213, 225], 0.72, 0.35, 0.10)
        };

        let Some(byte_len) = (total_w as usize)
            .checked_mul(total_h as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return WorkspaceLabelSprite {
                width: 0,
                height: 0,
                bgra: Vec::new(),
            };
        };
        let mut bgra = vec![0u8; byte_len];

        // Subtle soft halo around the glyphs keeps white text legible over bright wallpapers,
        // paired with a slightly stronger downward drop shadow for natural depth.
        for (ox, oy, alpha) in [
            (-spread, 0, halo_alpha),
            (spread, 0, halo_alpha),
            (0, -spread, halo_alpha),
            (0, shadow_y, shadow_alpha),
        ] {
            let sr = Rect::new(
                text_rect.x + ox,
                text_rect.y + oy,
                text_rect.width,
                text_rect.height,
            );
            draw_text_aa(
                &mut bgra,
                (total_w, total_h),
                sr,
                trimmed,
                font_px,
                weight,
                FontFamily::Display,
                [0, 0, 0],
                alpha,
                false,
                true,
            );
        }

        draw_text_aa(
            &mut bgra,
            (total_w, total_h),
            text_rect,
            trimmed,
            font_px,
            weight,
            FontFamily::Display,
            fg_rgb,
            fg_opacity,
            false,
            true,
        );

        // Enforce strict premultiplied BGRA invariant (b, g, r <= a) against rounding edge cases.
        for px in bgra.as_chunks_mut::<4>().0 {
            let a = px[3];
            px[0] = px[0].min(a);
            px[1] = px[1].min(a);
            px[2] = px[2].min(a);
        }

        WorkspaceLabelSprite {
            width: total_w,
            height: total_h,
            bgra,
        }
    }
}

#[cfg(windows)]
pub use win_paint::{
    paint_jump_badge, paint_switcher_backdrop, paint_switcher_selection_frame,
    paint_switcher_surface, paint_workspace_label,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_rgb_interpolates_cleanly() {
        assert_eq!(mix_rgb([0, 0, 0], [200, 100, 50], 0.0), [0, 0, 0]);
        assert_eq!(mix_rgb([0, 0, 0], [200, 100, 50], 0.5), [100, 50, 25]);
        assert_eq!(mix_rgb([0, 0, 0], [200, 100, 50], 1.0), [200, 100, 50]);
    }

    #[test]
    fn rounded_surface_renders_soft_drop_shadow_and_premultiplied_interior() {
        let (w, h) = (64, 64);
        let mut px = vec![0u8; (w * h * 4) as usize];
        draw_rounded_surface(
            &mut px,
            (w, h),
            Rect::new(16, 16, 32, 32),
            &RoundedSurfaceStyle {
                top_rgb: [0x24, 0x29, 0x3A],
                bottom_rgb: [0x15, 0x18, 0x23],
                fill_alpha: 0.94,
                radius: 8.0,
                border_width: 1.5,
                border_rgb: Some([0x89, 0xB4, 0xFA]),
                border_alpha: 0.90,
                top_sheen_alpha: 0.16,
                shadow_rgb: [0, 0, 0],
                shadow_alpha: 0.55,
                shadow_blur: 6.0,
                shadow_offset_y: 3.0,
                glow_rgb: None,
                glow_alpha: 0.0,
                glow_blur: 0.0,
            },
        );
        // Far corner outside shadow reach is completely clear.
        assert_eq!(px[3], 0);
        // Just beneath the pill (x=32, y=51) has soft non-zero drop shadow alpha.
        let below = (51 * w + 32) as usize * 4;
        assert!(px[below + 3] > 20 && px[below + 3] < 200);
        // Center of pill has strong premultiplied fill alpha.
        let center = (32 * w + 32) as usize * 4;
        assert!(px[center + 3] >= 230);
        assert!(px[center] <= px[center + 3]);
        assert!(px[center + 1] <= px[center + 3]);
        assert!(px[center + 2] <= px[center + 3]);
    }

    #[test]
    fn dual_matte_recovers_exact_alpha_and_premul_rgb() {
        let on_black = [0u8, 0, 100, 255];
        let on_white = [127u8, 127, 227, 255];
        let out = recover_premul_from_matte(&on_black, &on_white);
        assert_eq!(out[0], 0);
        assert_eq!(out[1], 0);
        assert_eq!(out[2], 100);
        assert!((127..=129).contains(&out[3]));
    }

    #[test]
    fn linear_area_downsample_preserves_solid_color_and_half_alpha_without_halos() {
        // 4x4 sprite: top half opaque white, bottom half fully transparent -> 2x2 downsample
        // keeps top row pure white [255,255,255,255] and bottom row fully clear [0,0,0,0],
        // and 1x1 downsample yields 50% alpha white [128,128,128,128] (zero black halo).
        let mut src = vec![0u8; 4 * 4 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let i = (y * 4 + x) * 4;
                src[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let half = downsample_premul_bgra(&src, (4, 4), (2, 2));
        assert_eq!(&half[0..4], &[255, 255, 255, 255]);
        assert_eq!(&half[8..12], &[0, 0, 0, 0]);
        let one = downsample_premul_bgra(&src, (4, 4), (1, 1));
        assert!((127..=129).contains(&one[3]));
        assert!((127..=129).contains(&one[0]));
        assert!((127..=129).contains(&one[1]));
        assert!((127..=129).contains(&one[2]));
    }

    #[test]
    fn compact_card_label_uses_window_title_for_flat_scopes_and_app_name_for_grouped() {
        use crate::config::SwitcherScope;
        use crate::layout::WindowId;
        use crate::switcher::{SwitcherEntry, SwitcherGroup};

        let entry = SwitcherEntry {
            window: WindowId(1),
            hwnd: 0x1001,
            monitor: 0,
            workspace: 1,
            title: "main.rs - MotionWM".into(),
            process_name: "Code".into(),
            size: (1200, 800),
            is_minimized: false,
            is_special: false,
            is_pinned: false,
        };
        let group = SwitcherGroup {
            key: "code".into(),
            app_name: "Code".into(),
            instances: vec![entry.clone()],
            active_instance: 0,
        };

        for scope in [
            SwitcherScope::All,
            SwitcherScope::Monitor,
            SwitcherScope::Workspace,
        ] {
            assert_eq!(
                compact_card_label(scope, &group, &entry),
                "main.rs - MotionWM"
            );
        }
        assert_eq!(
            compact_card_label(SwitcherScope::Grouped, &group, &entry),
            "Code"
        );
    }

    #[cfg(windows)]
    #[test]
    fn icon_cache_get_or_load_returns_immediately_on_cold_miss_and_loads_in_background() {
        let mut cache = IconCache::default();
        assert_eq!(cache.revision(), 0);
        // Cold miss for an invalid HWND must not block; returns None immediately and completes
        // asynchronously on the worker thread.
        assert!(cache.get_or_load(0, "nonexistent-test-app", 24).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !cache.poll_ready() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            cache.revision() >= 1,
            "background icon worker should finish and bump cache revision"
        );
    }

    #[cfg(windows)]
    fn assert_premul_bgra(sprite: &WorkspaceLabelSprite) {
        assert_eq!(
            sprite.bgra.len(),
            (sprite.width as usize) * (sprite.height as usize) * 4
        );
        for px in sprite.bgra.as_chunks::<4>().0 {
            assert!(
                px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3],
                "non-premultiplied pixel {px:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn workspace_label_empty_and_invalid_max_width_return_empty_sprite() {
        for (text, max_w) in [("", 200), ("   \t\n ", 200), ("Web", 0), ("Web", -24)] {
            let sprite = paint_workspace_label(text, max_w, 96, true);
            assert_eq!(sprite.width, 0, "text={text:?} max_w={max_w}");
            assert_eq!(sprite.height, 0, "text={text:?} max_w={max_w}");
            assert!(sprite.bgra.is_empty(), "text={text:?} max_w={max_w}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn workspace_label_renders_premultiplied_pixels_and_trims_text() {
        let sprite = paint_workspace_label("Web", 300, 96, true);
        let padded = paint_workspace_label("  Web  ", 300, 96, true);
        assert!(sprite.width > 0 && sprite.width <= 300);
        assert!(sprite.height > 0);
        assert_premul_bgra(&sprite);
        assert_eq!(sprite.width, padded.width);
        assert_eq!(sprite.height, padded.height);
        assert_eq!(sprite.bgra, padded.bgra);

        let max_alpha = sprite
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[3])
            .max()
            .unwrap_or(0);
        assert!(
            max_alpha >= 200,
            "expected crisp visible glyph pixels, got max_alpha={max_alpha}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn workspace_label_clamps_long_text_to_max_width() {
        let max_w = 88;
        let sprite = paint_workspace_label(
            "Extremely Long Workspace Name That Must Be Ellipsized",
            max_w,
            96,
            true,
        );
        assert!(sprite.width > 0 && sprite.width <= max_w);
        assert!(sprite.height > 0);
        assert_premul_bgra(&sprite);
        assert!(sprite.bgra.as_chunks::<4>().0.iter().any(|px| px[3] > 180));
    }

    #[cfg(windows)]
    #[test]
    fn workspace_label_active_is_brighter_and_more_opaque_than_inactive() {
        let active = paint_workspace_label("Web", 300, 96, true);
        let inactive = paint_workspace_label("Web", 300, 96, false);
        assert_premul_bgra(&active);
        assert_premul_bgra(&inactive);

        let stats = |s: &WorkspaceLabelSprite| -> (u64, u64) {
            s.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .fold((0, 0), |(a, lum), px| {
                    (
                        a + u64::from(px[3]),
                        lum + u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]),
                    )
                })
        };
        let (active_alpha, active_rgb) = stats(&active);
        let (inactive_alpha, inactive_rgb) = stats(&inactive);
        assert!(
            active_alpha > inactive_alpha,
            "active alpha ({active_alpha}) should exceed inactive ({inactive_alpha})"
        );
        assert!(
            active_rgb > inactive_rgb,
            "active brightness ({active_rgb}) should exceed inactive ({inactive_rgb})"
        );
    }

    #[cfg(windows)]
    #[test]
    fn workspace_label_scales_larger_at_higher_dpi() {
        let lo = paint_workspace_label("Web", 600, 96, true);
        let hi = paint_workspace_label("Web", 600, 192, true);
        assert_premul_bgra(&lo);
        assert_premul_bgra(&hi);
        assert!(
            hi.width > lo.width && hi.height > lo.height,
            "expected 192 DPI ({}x{}) > 96 DPI ({}x{})",
            hi.width,
            hi.height,
            lo.width,
            lo.height
        );
    }
}

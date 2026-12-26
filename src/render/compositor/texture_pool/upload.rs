//! Windows D3D11 and DirectComposition upload adapter.

use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, POINT};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionSurface,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Result;

use super::{
    CacheEvictReason, CacheMissReason, GpuTextureMeta, POOL_SIZE_TOLERANCE_PX, SnapshotScale,
    TexturePoolConfig, TexturePoolCore, TexturePoolStats, TextureValidity,
};
use crate::layout::{Rect, WindowId};
use crate::render::compositor::validation::SafeEdgeBands;
use crate::render::compositor::window_node::fitted::Picture;
use crate::render::d3d11::D3d11Context;

/// Immutable-while-displayed DirectComposition GPU surface handle.
///
/// Reference-counted on the UI compositor thread (`Rc`): a surface can ONLY
/// be overwritten in-place when `Rc::strong_count == 1`, guaranteeing zero
/// mid-frame tearing or overwriting of active/retiring visuals.
#[derive(Clone)]
pub struct GpuSnapshotHandle {
    format: DXGI_FORMAT,
    pub surface: Rc<Picture>,
}

impl GpuSnapshotHandle {
    pub fn is_exclusively_owned(&self) -> bool {
        Rc::strong_count(&self.surface) == 1
    }
}

const MAX_FREE_SURFACES: usize = 2;
const MAX_FREE_BYTES: usize = 32 * 1024 * 1024;

struct FreeSurface {
    key: (u32, u32, DXGI_FORMAT),
    bytes: usize,
    surface: Rc<Picture>,
}

/// Windows D3D11 + DirectComposition GPU texture manager.
pub struct GpuTexturePool {
    core: TexturePoolCore<GpuSnapshotHandle>,
    cache_enabled: bool,
    free_surfaces: Vec<FreeSurface>,
}

impl Default for GpuTexturePool {
    fn default() -> Self {
        Self::new(TexturePoolConfig::default())
    }
}

impl GpuTexturePool {
    pub fn new(config: TexturePoolConfig) -> Self {
        Self {
            core: TexturePoolCore::new(config),
            cache_enabled: true,
            free_surfaces: Vec::with_capacity(MAX_FREE_SURFACES),
        }
    }

    pub(crate) fn set_cache_enabled(&mut self, enabled: bool) {
        self.cache_enabled = enabled;
        if !enabled {
            self.clear();
        }
    }

    pub fn can_admit_cache_only(
        &self,
        window: WindowId,
        width: u32,
        height: u32,
        scale: SnapshotScale,
        bytes_per_pixel: usize,
    ) -> bool {
        if !self.cache_enabled || width == 0 || height == 0 || scale.dpi_x == 0 {
            return false;
        }
        if self.core.windows.get(&window).is_some_and(|entry| {
            entry.variants.iter().any(|slot| {
                slot.meta.matches_exact_surface(width, height, scale)
                    && slot.payload.is_exclusively_owned()
            })
        }) {
            return true;
        }
        let Some(bytes) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        else {
            return false;
        };
        self.core
            .fits_global_budget(bytes, &GpuSnapshotHandle::is_exclusively_owned)
    }

    pub fn reconfigure(&mut self, config: TexturePoolConfig) {
        self.core
            .reconfigure(config, GpuSnapshotHandle::is_exclusively_owned);
    }

    pub fn stats(&self) -> TexturePoolStats {
        self.core.stats()
    }

    pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
        self.core.set_visible_windows(visible);
    }

    pub fn min_generation(&self, window: WindowId) -> u64 {
        self.core.min_generation(window)
    }

    pub fn content_epoch(&self, window: WindowId) -> u64 {
        self.core.content_epoch(window)
    }

    pub fn advance_generation(&mut self, window: WindowId, generation: u64) {
        self.core.advance_generation(window, generation);
    }

    pub fn last_evict_reason(&self) -> Option<CacheEvictReason> {
        self.core.last_evict_reason()
    }

    pub fn invalidate_user_content(&mut self, window: WindowId) {
        self.core.invalidate_user_content(window);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn check_content_drift_and_bump_epoch(
        &mut self,
        window: WindowId,
        width: u32,
        height: u32,
        scale: SnapshotScale,
        new_title_hash: u64,
        new_bg_bgra: Option<[u8; 4]>,
        new_edge_density: f32,
    ) -> bool {
        self.core.check_content_drift_and_bump_epoch(
            window,
            width,
            height,
            scale,
            new_title_hash,
            new_bg_bgra,
            new_edge_density,
        )
    }

    pub fn window_appearance_hint(
        &self,
        window: WindowId,
    ) -> (Option<[u8; 4]>, Option<SafeEdgeBands>, f32) {
        self.core.window_appearance_hint(window)
    }

    pub fn update_window_appearance(
        &mut self,
        window: WindowId,
        dominant_bg: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        edge_density: f32,
    ) {
        self.core
            .update_window_appearance(window, dominant_bg, edge_bands, edge_density);
    }

    pub fn clear(&mut self) {
        self.core.clear();
        self.free_surfaces.clear();
    }

    pub fn remove_window(&mut self, window: WindowId) -> usize {
        let variants = self.core.take_variants(window);
        let count = variants.len();
        let mut remaining =
            MAX_FREE_BYTES - self.free_surfaces.iter().map(|s| s.bytes).sum::<usize>();
        for slot in variants {
            if self.free_surfaces.len() >= MAX_FREE_SURFACES {
                break;
            }
            let meta = slot.meta;
            if !self.cache_enabled
                || !slot.payload.is_exclusively_owned()
                || meta.byte_size > remaining
            {
                continue;
            }
            remaining -= meta.byte_size;
            self.free_surfaces.push(FreeSurface {
                key: (meta.content_width, meta.content_height, slot.payload.format),
                bytes: meta.byte_size,
                surface: slot.payload.surface,
            });
        }
        count
    }

    pub fn expire(&mut self) -> usize {
        self.core
            .expire(Instant::now(), GpuSnapshotHandle::is_exclusively_owned)
    }

    /// Reclaims expired snapshots and releases idle recycled DComp surfaces.
    pub fn trim_idle(&mut self) -> usize {
        let freed_free = self.free_surfaces.len();
        self.free_surfaces.clear();
        freed_free
            + self
                .core
                .expire(Instant::now(), GpuSnapshotHandle::is_exclusively_owned)
    }

    pub fn lookup(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
        max_age: Duration,
    ) -> Option<(GpuTextureMeta, Rc<Picture>)> {
        self.lookup_detailed(window, width, height, scale, max_age, 0)
            .ok()
    }

    pub fn lookup_detailed(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
        max_age: Duration,
        current_title_hash: u64,
    ) -> std::result::Result<(GpuTextureMeta, Rc<Picture>), CacheMissReason> {
        let (meta, handle) = self.core.lookup_detailed(
            window,
            width,
            height,
            scale,
            max_age,
            current_title_hash,
            Instant::now(),
        )?;
        Ok((*meta, Rc::clone(&handle.surface)))
    }

    /// See [`TexturePoolCore::confirm`].
    pub fn confirm(
        &mut self,
        window: WindowId,
        size: (i32, i32),
        scale: SnapshotScale,
        title_hash: u64,
    ) {
        self.core
            .confirm(window, size, scale, title_hash, Instant::now());
    }

    /// See [`TexturePoolCore::lookup_layout`].
    pub fn lookup_layout(
        &mut self,
        window: WindowId,
        size: (i32, i32),
        scale: SnapshotScale,
        title_hash: u64,
    ) -> Option<(GpuTextureMeta, Rc<Picture>)> {
        let (meta, handle) =
            self.core
                .lookup_layout(window, size, scale, title_hash, Instant::now())?;
        Some((*meta, Rc::clone(&handle.surface)))
    }

    /// See [`TexturePoolCore::why_unknown`].
    pub fn why_unknown(
        &self,
        window: WindowId,
        size: (i32, i32),
        scale: SnapshotScale,
    ) -> &'static str {
        self.core.why_unknown(window, size, scale)
    }

    /// The best picture of a window that is still hidden, in this order: its layout at
    /// the size it is about to have, its layout at the size it has, and whatever was
    /// on screen last.
    pub fn lookup_hidden(
        &mut self,
        window: WindowId,
        next: (i32, i32),
        current: (i32, i32),
        scale: SnapshotScale,
        title_hash: u64,
    ) -> Option<(GpuTextureMeta, Rc<Picture>)> {
        let sized = [next, current]
            .into_iter()
            .find_map(|size| self.lookup_layout(window, size, scale, title_hash));
        sized.or_else(|| {
            let (meta, handle) =
                self.core
                    .latest_layout(window, scale, title_hash, Instant::now())?;
            Some((*meta, Rc::clone(&handle.surface)))
        })
    }

    pub fn has_fresh_snapshot(
        &self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
        max_age: Duration,
    ) -> bool {
        self.core
            .has_fresh_snapshot(window, width, height, scale, max_age, Instant::now())
    }

    pub fn best_aspect_match(
        &self,
        window: WindowId,
        target_w: i32,
        target_h: i32,
        preferred_scale: SnapshotScale,
        max_age: Duration,
    ) -> Option<(GpuTextureMeta, Rc<Picture>)> {
        let (meta, handle) = self.core.best_aspect_match(
            window,
            target_w,
            target_h,
            preferred_scale,
            max_age,
            Instant::now(),
        )?;
        Some((*meta, Rc::clone(&handle.surface)))
    }

    pub fn last_known_good(
        &self,
        window: WindowId,
        scale: SnapshotScale,
    ) -> Option<(GpuTextureMeta, Rc<Picture>)> {
        let (meta, handle) = self.core.last_known_good(window, scale)?;
        Some((*meta, Rc::clone(&handle.surface)))
    }

    fn acquire_surface(
        &mut self,
        dcomp: &IDCompositionDesktopDevice,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<Rc<Picture>> {
        if let Some(idx) = self.free_surfaces.iter().position(|slot| {
            slot.key == (width, height, format) && Rc::strong_count(&slot.surface) == 1
        }) {
            return Ok(self.free_surfaces.swap_remove(idx).surface);
        }
        let surface =
            unsafe { dcomp.CreateSurface(width, height, format, DXGI_ALPHA_MODE_PREMULTIPLIED)? };
        Ok(Rc::new(Picture::new(surface)))
    }

    /// Creates a standalone transient `IDCompositionSurface` from a provisional GPU
    /// frame WITHOUT inserting it into the LRU destination cache, preventing unconfirmed
    /// mid-reflow frames from poisoning future transitions.
    pub fn create_provisional_surface(
        &mut self,
        gpu: &D3d11Context,
        dcomp: &IDCompositionDesktopDevice,
        extended_frame_bounds: Rect,
        src_texture: &ID3D11Texture2D,
        valid_w: u32,
        valid_h: u32,
    ) -> Result<Rc<Picture>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_texture.GetDesc(&mut desc) };
        let copy_w = valid_w.min(desc.Width);
        let copy_h = valid_h.min(desc.Height);
        if !matches!(
            desc.Format,
            DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R16G16B16A16_FLOAT
        ) || copy_w == 0
            || copy_h == 0
            || (copy_w as i32).abs_diff(extended_frame_bounds.width) > POOL_SIZE_TOLERANCE_PX as u32
            || (copy_h as i32).abs_diff(extended_frame_bounds.height)
                > POOL_SIZE_TOLERANCE_PX as u32
        {
            return Err(E_FAIL.into());
        }
        let surface = self.acquire_surface(dcomp, copy_w, copy_h, desc.Format)?;
        blit_gpu_texture_to_dcomp(gpu, &surface, src_texture, copy_w, copy_h)?;
        Ok(surface)
    }

    /// Uploads a validated WGC `ID3D11Texture2D` directly into an immutable-while-displayed
    /// `IDCompositionSurface` using a GPU-to-GPU `CopySubresourceRegion`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_validated(
        &mut self,
        gpu: &D3d11Context,
        dcomp: &IDCompositionDesktopDevice,
        window: WindowId,
        hwnd: isize,
        pid: u32,
        monitor_id: u32,
        scale: SnapshotScale,
        native_bounds: Rect,
        extended_frame_bounds: Rect,
        src_texture: &ID3D11Texture2D,
        valid_w: u32,
        valid_h: u32,
        captured_qpc_100ns: i64,
        generation: u64,
        dominant_bg_bgra: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        baseline_edge_density: Option<f32>,
        dark_band_mask: Option<(u16, u16)>,
        content_hash: u64,
        title_hash: u64,
    ) -> Result<Rc<Picture>> {
        if generation < self.core.min_generation(window) {
            self.core.stats.rejected_stale_gen =
                self.core.stats.rejected_stale_gen.saturating_add(1);
            return Err(E_FAIL.into());
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_texture.GetDesc(&mut desc) };
        let copy_w = valid_w.min(desc.Width);
        let copy_h = valid_h.min(desc.Height);
        if copy_w == 0
            || copy_h == 0
            || scale.dpi_x == 0
            || (copy_w as i32).abs_diff(extended_frame_bounds.width) > POOL_SIZE_TOLERANCE_PX as u32
            || (copy_h as i32).abs_diff(extended_frame_bounds.height)
                > POOL_SIZE_TOLERANCE_PX as u32
        {
            return Err(E_FAIL.into());
        }
        let bytes_per_pixel = bytes_per_pixel(desc.Format).ok_or(E_FAIL)?;
        if bytes_per_pixel == 8 && scale.hdr_white_level.is_none() {
            return Err(E_FAIL.into());
        }

        let now = Instant::now();
        let current_epoch = self.core.content_epoch(window);
        if let Some((meta, handle)) =
            self.core
                .find_reusable_mut(window, copy_w, copy_h, scale, generation, |handle| {
                    handle.is_exclusively_owned() && handle.format == desc.Format
                })
        {
            blit_gpu_texture_to_dcomp(gpu, &handle.surface, src_texture, copy_w, copy_h)?;
            meta.hwnd = hwnd;
            meta.pid = pid;
            meta.monitor_id = monitor_id;
            meta.native_bounds = native_bounds;
            meta.extended_frame_bounds = extended_frame_bounds;
            meta.captured_at = now;
            meta.captured_qpc_100ns = captured_qpc_100ns;
            meta.generation = generation;
            meta.validity = TextureValidity::Valid;
            if dominant_bg_bgra.is_some() {
                meta.dominant_bg_bgra = dominant_bg_bgra;
            }
            if edge_bands.is_some() {
                meta.edge_bands = edge_bands;
            }
            if let Some(density) = baseline_edge_density {
                meta.baseline_edge_density = density;
            }
            if let Some(mask) = dark_band_mask {
                meta.dark_band_mask = mask;
            }
            if content_hash != 0 {
                meta.content_hash = content_hash;
            }
            if title_hash != 0 {
                meta.title_hash = title_hash;
            }
            meta.content_epoch = current_epoch;
            meta.last_used = now;
            let surface = Rc::clone(&handle.surface);
            self.core.update_window_appearance(
                window,
                dominant_bg_bgra,
                edge_bands,
                baseline_edge_density.unwrap_or(0.0),
            );
            return Ok(surface);
        }

        let surface = self.acquire_surface(dcomp, copy_w, copy_h, desc.Format)?;

        blit_gpu_texture_to_dcomp(gpu, &surface, src_texture, copy_w, copy_h)?;

        let meta = GpuTextureMeta {
            window,
            hwnd,
            pid,
            monitor_id,
            scale,
            native_bounds,
            extended_frame_bounds,
            content_width: copy_w,
            content_height: copy_h,
            byte_size: (copy_w as usize)
                .saturating_mul(copy_h as usize)
                .saturating_mul(bytes_per_pixel),
            captured_at: now,
            captured_qpc_100ns,
            generation,
            validity: TextureValidity::Valid,
            dominant_bg_bgra,
            edge_bands,
            baseline_edge_density: baseline_edge_density.unwrap_or(0.0),
            dark_band_mask: dark_band_mask.unwrap_or((0, 0)),
            content_hash,
            title_hash,
            content_epoch: current_epoch,
            last_used: now,
        };
        // Active transitions still need the uploaded pixels if cache admission fails.
        let result = Rc::clone(&surface);
        self.core.insert_validated(
            meta,
            GpuSnapshotHandle {
                surface,
                format: desc.Format,
            },
            GpuSnapshotHandle::is_exclusively_owned,
        );
        Ok(result)
    }
}

/// The formats of our pictures. HDR content needs half floats.
pub(crate) fn bytes_per_pixel(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

pub(crate) fn blit_gpu_texture_to_dcomp(
    gpu: &D3d11Context,
    surface: &IDCompositionSurface,
    src_texture: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Result<()> {
    let _guard = gpu.lock_context();
    let mut offset = POINT::default();
    let dst_texture: ID3D11Texture2D = unsafe { surface.BeginDraw(None, &mut offset)? };
    let (Ok(dst_x), Ok(dst_y)) = (u32::try_from(offset.x), u32::try_from(offset.y)) else {
        let _ = unsafe { surface.EndDraw() };
        return Err(E_FAIL.into());
    };
    let src_box = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: width,
        bottom: height,
        back: 1,
    };
    unsafe {
        gpu.immediate_context().CopySubresourceRegion(
            &dst_texture,
            0,
            dst_x,
            dst_y,
            0,
            src_texture,
            0,
            Some(&src_box),
        );
        surface.EndDraw()?;
        gpu.immediate_context().Flush();
    }
    Ok(())
}

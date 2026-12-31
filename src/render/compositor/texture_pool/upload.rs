//! Windows D3D11 and DirectComposition upload adapter.

use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, POINT};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionSurface,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Result;

use super::stock::Stock;
use super::{
    CacheEvictReason, CacheMissReason, GpuTextureMeta, POOL_SIZE_TOLERANCE_PX, SnapshotScale,
    TexturePoolConfig, TexturePoolCore, TexturePoolStats, TextureValidity,
};
use crate::layout::{Rect, WindowId};
use crate::render::compositor::validation::SafeEdgeBands;
use crate::render::compositor::window_node::fitted::Picture;
use crate::render::d3d11::D3d11Context;

/// A picture of a window that still needs a surface of its own.
#[derive(Copy, Clone)]
pub struct Upload<'a> {
    pub texture: &'a ID3D11Texture2D,
    pub size: (u32, u32),
    /// It has no empty pixels, so DWM can leave out what lies below it.
    pub is_opaque: bool,
}

/// Immutable DirectComposition GPU surface handle.
///
/// Reference-counted on the UI compositor thread (`Rc`): a surface is only taken out of the
/// pool when `Rc::strong_count == 1`, so visuals that are shown or fade out keep theirs.
#[derive(Clone)]
pub struct GpuSnapshotHandle {
    pub surface: Rc<Picture>,
}

impl GpuSnapshotHandle {
    pub fn is_exclusively_owned(&self) -> bool {
        Rc::strong_count(&self.surface) == 1
    }
}

/// Windows D3D11 + DirectComposition GPU texture manager.
pub struct GpuTexturePool {
    core: TexturePoolCore<GpuSnapshotHandle>,
    cache_enabled: bool,
    stock: Rc<Stock>,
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
            stock: Rc::default(),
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

    /// Whether nothing shows through the window, as far as its last picture tells.
    pub fn is_opaque(&self, window: WindowId) -> bool {
        self.core.is_opaque(window)
    }

    /// How opaque most of the window is, as far as its last picture tells.
    pub fn page_alpha(&self, window: WindowId) -> u8 {
        self.core.page_alpha(window)
    }

    pub fn note_opaque(&mut self, window: WindowId, is_opaque: bool, page_alpha: u8) {
        self.core.note_opaque(window, is_opaque, page_alpha);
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
        self.stock.clear();
    }

    /// For a moment without a motion: gets ready for one more picture.
    pub fn prepare(&self, gpu: &D3d11Context, dcomp: &IDCompositionDesktopDevice) -> Result<()> {
        self.stock.prepare(gpu, dcomp)
    }

    /// For the time right after a frame: gives back the memory of an old picture, if there is
    /// one. This can take 2 ms.
    pub fn tidy(&self) {
        self.stock.tidy();
    }

    /// Gives back the memory of all pictures that are gone.
    pub fn free_memory(&self) {
        self.stock.clear();
    }

    pub fn remove_window(&mut self, window: WindowId) -> usize {
        self.core.take_variants(window).len()
    }

    pub fn expire(&mut self) -> usize {
        self.core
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

    pub fn lookup_latest_for_close(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
    ) -> Option<(GpuTextureMeta, Rc<Picture>)> {
        let (meta, handle) = self
            .core
            .lookup_latest_for_close(window, width, height, scale)?;
        Some((*meta, Rc::clone(&handle.surface)))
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

    /// Never paints over an old picture. DirectComposition would keep the memory of both.
    fn paint(
        &self,
        gpu: &D3d11Context,
        dcomp: &IDCompositionDesktopDevice,
        upload: Upload<'_>,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) -> Result<Rc<Picture>> {
        let alpha_mode = if upload.is_opaque {
            DXGI_ALPHA_MODE_IGNORE
        } else {
            DXGI_ALPHA_MODE_PREMULTIPLIED
        };
        let size = (width, height);
        let (surface, memory) = self.stock.surface(gpu, dcomp, size, format, alpha_mode)?;
        blit_gpu_texture_to_dcomp(gpu, &surface, upload.texture, width, height)?;
        Ok(Rc::new(Picture::in_memory(surface, memory)))
    }

    /// Creates a standalone transient `IDCompositionSurface` from a provisional GPU
    /// frame WITHOUT inserting it into the LRU destination cache, preventing unconfirmed
    /// mid-reflow frames from poisoning future transitions.
    pub fn create_provisional_surface(
        &mut self,
        gpu: &D3d11Context,
        dcomp: &IDCompositionDesktopDevice,
        extended_frame_bounds: Rect,
        upload: Upload<'_>,
    ) -> Result<Rc<Picture>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { upload.texture.GetDesc(&mut desc) };
        let copy_w = upload.size.0.min(desc.Width);
        let copy_h = upload.size.1.min(desc.Height);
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
        self.paint(gpu, dcomp, upload, (copy_w, copy_h), desc.Format)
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
        upload: Upload<'_>,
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
        unsafe { upload.texture.GetDesc(&mut desc) };
        let copy_w = upload.size.0.min(desc.Width);
        let copy_h = upload.size.1.min(desc.Height);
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

        let byte_size = (copy_w as usize)
            .saturating_mul(copy_h as usize)
            .saturating_mul(bytes_per_pixel);
        let surface = self.paint(gpu, dcomp, upload, (copy_w, copy_h), desc.Format)?;
        let now = Instant::now();
        let current_epoch = self.core.content_epoch(window);
        if let Some((meta, handle)) = self.core.find_replaceable_mut(
            window,
            (copy_w, copy_h),
            scale,
            generation,
            |old, handle| old.byte_size == byte_size && handle.is_exclusively_owned(),
        ) {
            handle.surface = Rc::clone(&surface);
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
            self.core.update_window_appearance(
                window,
                dominant_bg_bgra,
                edge_bands,
                baseline_edge_density.unwrap_or(0.0),
            );
            return Ok(surface);
        }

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
            byte_size,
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
            GpuSnapshotHandle { surface },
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

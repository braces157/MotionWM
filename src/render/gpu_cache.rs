//! Persistent bounded GPU texture cache backed by Direct3D 11 textures and
//! DirectComposition surfaces.
//!
//! Stores per-window, per-size GPU snapshots captured from Windows Graphics Capture
//! (`ID3D11Texture2D`) via GPU-to-GPU `CopySubresourceRegion` into reusable
//! `IDCompositionSurface` objects. Bounded by both entry count and total VRAM bytes
//! with LRU eviction, per-window invalidation, and TTL expiry.

use std::time::{Duration, Instant};

use crate::layout::{Rect, WindowId};

/// Maximum number of cached GPU window surfaces retained simultaneously.
pub const DEFAULT_MAX_SURFACES: usize = 12;
/// Maximum total VRAM footprint across all cached GPU surfaces (160 MiB).
pub const DEFAULT_MAX_BYTES: usize = 160 * 1024 * 1024;
/// Maximum size variants cached per window (e.g. primary full, primary split, portrait).
pub const DEFAULT_MAX_VARIANTS_PER_WINDOW: usize = 3;
/// Pixel tolerance when matching a cached surface against a requested window size.
pub const SIZE_MATCH_TOLERANCE_PX: i32 = 2;
/// Default retention TTL for returning a window to a previously captured slot size.
pub const CACHE_ENTRY_TTL: Duration = Duration::from_secs(90);

/// Metadata for a cached GPU texture entry (platform-independent for deterministic tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedTextureMeta {
    pub window: WindowId,
    pub frame: Rect,
    pub width: u32,
    pub height: u32,
    pub byte_size: usize,
    pub captured_at: Instant,
    pub captured_qpc_100ns: i64,
    pub last_used: Instant,
}

impl CachedTextureMeta {
    pub fn matches_size(&self, width: i32, height: i32) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        (self.width as i32).abs_diff(width) <= SIZE_MATCH_TOLERANCE_PX as u32
            && (self.height as i32).abs_diff(height) <= SIZE_MATCH_TOLERANCE_PX as u32
    }

    pub fn matches_exact_surface(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }
}

/// Summary statistics for diagnostics and benchmark reporting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub total_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub uploads: u64,
    pub surface_reuses: u64,
    pub evictions: u64,
}

/// Generic bounded LRU GPU cache parameterized over the GPU payload `T`
/// (`GpuSurfacePayload` on Windows, `()` in pure unit tests).
pub struct BoundedTextureCache<T> {
    entries: Vec<(CachedTextureMeta, T)>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    max_variants_per_window: usize,
    ttl: Duration,
    hits: u64,
    misses: u64,
    uploads: u64,
    surface_reuses: u64,
    evictions: u64,
}

impl<T> Default for BoundedTextureCache<T> {
    fn default() -> Self {
        Self::new(
            DEFAULT_MAX_SURFACES,
            DEFAULT_MAX_BYTES,
            DEFAULT_MAX_VARIANTS_PER_WINDOW,
            CACHE_ENTRY_TTL,
        )
    }
}

impl<T> BoundedTextureCache<T> {
    pub fn new(
        max_entries: usize,
        max_bytes: usize,
        max_variants_per_window: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            entries: Vec::with_capacity(max_entries.min(32)),
            total_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
            max_variants_per_window: max_variants_per_window.max(1),
            ttl,
            hits: 0,
            misses: 0,
            uploads: 0,
            surface_reuses: 0,
            evictions: 0,
        }
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            entries: self.entries.len(),
            total_bytes: self.total_bytes,
            hits: self.hits,
            misses: self.misses,
            uploads: self.uploads,
            surface_reuses: self.surface_reuses,
            evictions: self.evictions,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    /// Removes all cached surfaces belonging to `window` (e.g. on close or minimize).
    pub fn remove_window(&mut self, window: WindowId) -> usize {
        let before = self.entries.len();
        self.entries.retain(|(meta, _)| {
            if meta.window == window {
                self.total_bytes = self.total_bytes.saturating_sub(meta.byte_size);
                false
            } else {
                true
            }
        });
        before - self.entries.len()
    }

    /// Evicts expired entries older than `self.ttl` relative to `now`.
    pub fn expire(&mut self, now: Instant) -> usize {
        let ttl = self.ttl;
        let before = self.entries.len();
        self.entries.retain(|(meta, _)| {
            if now.saturating_duration_since(meta.captured_at) > ttl {
                self.total_bytes = self.total_bytes.saturating_sub(meta.byte_size);
                self.evictions += 1;
                false
            } else {
                true
            }
        });
        before - self.entries.len()
    }

    /// Finds the most recently captured valid entry for `window` matching `(width, height)`
    /// within [`SIZE_MATCH_TOLERANCE_PX`] and `max_age`, touching its LRU position.
    pub fn lookup(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        max_age: Duration,
        now: Instant,
    ) -> Option<&(CachedTextureMeta, T)> {
        self.expire(now);
        let idx = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, (meta, _))| {
                meta.window == window
                    && meta.matches_size(width, height)
                    && now.saturating_duration_since(meta.captured_at) <= max_age
            })
            .max_by_key(|(_, (meta, _))| (meta.captured_qpc_100ns, meta.captured_at))
            .map(|(i, _)| i);

        let Some(idx) = idx else {
            self.misses += 1;
            return None;
        };

        // Move matched entry to the MRU tail.
        let mut entry = self.entries.remove(idx);
        entry.0.last_used = now;
        self.entries.push(entry);
        self.hits += 1;
        self.entries.last()
    }

    /// Finds an existing entry for `(window, width, height)` whose GPU surface can be
    /// overwritten in place without allocating a new `IDCompositionSurface`.
    pub fn find_reusable_mut(
        &mut self,
        window: WindowId,
        width: u32,
        height: u32,
    ) -> Option<&mut (CachedTextureMeta, T)> {
        let idx = self.entries.iter().position(|(meta, _)| {
            meta.window == window && meta.matches_exact_surface(width, height)
        })?;
        let entry = self.entries.remove(idx);
        self.entries.push(entry);
        self.surface_reuses += 1;
        self.uploads += 1;
        self.entries.last_mut()
    }

    /// Inserts a newly allocated entry, enforcing per-window variant limit, entry count
    /// limit, and total byte budget via LRU eviction.
    pub fn insert(&mut self, meta: CachedTextureMeta, payload: T) {
        self.expire(meta.last_used);

        // Replace any existing entry for the same window & approximate size bucket.
        if let Some(idx) = self.entries.iter().position(|(existing, _)| {
            existing.window == meta.window
                && existing.matches_size(meta.width as i32, meta.height as i32)
        }) {
            let (removed, _) = self.entries.remove(idx);
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
        }

        // Enforce per-window variant cap (evict oldest variant for this window first).
        while self
            .entries
            .iter()
            .filter(|(existing, _)| existing.window == meta.window)
            .count()
            >= self.max_variants_per_window
        {
            if let Some(idx) = self
                .entries
                .iter()
                .position(|(existing, _)| existing.window == meta.window)
            {
                let (removed, _) = self.entries.remove(idx);
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
                self.evictions += 1;
            } else {
                break;
            }
        }

        // Enforce global entry count and VRAM byte cap (evict LRU from front).
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(meta.byte_size) > self.max_bytes)
        {
            let (removed, _) = self.entries.remove(0);
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
            self.evictions += 1;
        }

        self.total_bytes = self.total_bytes.saturating_add(meta.byte_size);
        self.uploads += 1;
        self.entries.push((meta, payload));
    }
}

#[cfg(windows)]
mod win {
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{E_FAIL, POINT};
    use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
    use windows::Win32::Graphics::DirectComposition::{
        IDCompositionDesktopDevice, IDCompositionSurface,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    };
    use windows::core::Result;

    use super::{BoundedTextureCache, CacheStats, CachedTextureMeta};
    use crate::layout::{Rect, WindowId};
    use crate::render::d3d11::D3d11Context;

    /// GPU-backed window snapshot stored in [`GpuSurfaceCache`].
    ///
    /// Keeps an `IDCompositionSurface` alive across transitions so DirectComposition
    /// visuals can bind it with zero GPU allocation or CPU readback.
    #[derive(Clone)]
    pub struct GpuSurfacePayload {
        pub surface: IDCompositionSurface,
    }

    /// Persistent bounded GPU surface cache for Windows 11 DirectComposition.
    #[derive(Default)]
    pub struct GpuSurfaceCache {
        inner: BoundedTextureCache<GpuSurfacePayload>,
    }

    impl GpuSurfaceCache {
        pub fn stats(&self) -> CacheStats {
            self.inner.stats()
        }

        pub fn clear(&mut self) {
            self.inner.clear();
        }

        pub fn remove_window(&mut self, window: WindowId) -> usize {
            self.inner.remove_window(window)
        }

        /// Looks up a cached DirectComposition surface matching `(window, width, height)`
        /// captured within `max_age`.
        pub fn lookup(
            &mut self,
            window: WindowId,
            width: i32,
            height: i32,
            max_age: Duration,
        ) -> Option<(CachedTextureMeta, IDCompositionSurface)> {
            let (meta, payload) =
                self.inner
                    .lookup(window, width, height, max_age, Instant::now())?;
            Some((*meta, payload.surface.clone()))
        }

        /// Uploads `(0, 0, width, height)` from a WGC `ID3D11Texture2D` directly into a
        /// cached `IDCompositionSurface` via GPU-to-GPU `CopySubresourceRegion`.
        ///
        /// Reuses the existing `IDCompositionSurface` in place whenever `(width, height)`
        /// matches a cached entry for `window`.
        #[allow(clippy::too_many_arguments)]
        pub fn upload_from_texture(
            &mut self,
            gpu: &D3d11Context,
            dcomp: &IDCompositionDesktopDevice,
            window: WindowId,
            frame: Rect,
            src_texture: &ID3D11Texture2D,
            valid_w: u32,
            valid_h: u32,
            captured_qpc_100ns: i64,
        ) -> Result<IDCompositionSurface> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_texture.GetDesc(&mut desc) };
            let copy_w = valid_w.min(desc.Width);
            let copy_h = valid_h.min(desc.Height);
            if copy_w == 0 || copy_h == 0 {
                return Err(E_FAIL.into());
            }

            let now = Instant::now();
            if let Some((meta, payload)) = self.inner.find_reusable_mut(window, copy_w, copy_h) {
                blit_texture_to_surface(gpu, &payload.surface, src_texture, copy_w, copy_h)?;
                meta.frame = frame;
                meta.captured_at = now;
                meta.captured_qpc_100ns = captured_qpc_100ns;
                meta.last_used = now;
                return Ok(payload.surface.clone());
            }

            let surface = unsafe {
                dcomp.CreateSurface(
                    copy_w,
                    copy_h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            blit_texture_to_surface(gpu, &surface, src_texture, copy_w, copy_h)?;

            let meta = CachedTextureMeta {
                window,
                frame,
                width: copy_w,
                height: copy_h,
                byte_size: (copy_w as usize)
                    .saturating_mul(copy_h as usize)
                    .saturating_mul(4),
                captured_at: now,
                captured_qpc_100ns,
                last_used: now,
            };
            let result = surface.clone();
            self.inner.insert(meta, GpuSurfacePayload { surface });
            Ok(result)
        }
    }

    fn blit_texture_to_surface(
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
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use win::{GpuSurfaceCache, GpuSurfacePayload};

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(window: u32, w: u32, h: u32, at: Instant, qpc: i64) -> CachedTextureMeta {
        CachedTextureMeta {
            window: WindowId(window),
            frame: Rect::new(0, 0, w as i32, h as i32),
            width: w,
            height: h,
            byte_size: (w as usize) * (h as usize) * 4,
            captured_at: at,
            captured_qpc_100ns: qpc,
            last_used: at,
        }
    }

    #[test]
    fn lru_and_byte_budget_eviction_keeps_most_recently_used_variants() {
        // Budget allows two 1000x1000 BGRA textures (4 MB each = 8 MB).
        let mut cache = BoundedTextureCache::new(6, 8 * 1024 * 1024, 2, Duration::from_secs(60));
        let t0 = Instant::now();
        cache.insert(meta(1, 1000, 1000, t0, 10), "w1-a");
        cache.insert(meta(2, 1000, 1000, t0, 20), "w2-a");
        assert_eq!(cache.stats().entries, 2);
        assert_eq!(cache.stats().evictions, 0);

        // Touch window 1 so window 2 becomes LRU.
        assert_eq!(
            cache
                .lookup(WindowId(1), 1000, 1000, Duration::from_secs(60), t0)
                .map(|(_, v)| *v),
            Some("w1-a")
        );

        // Inserting window 3 must evict window 2 (LRU) while keeping window 1.
        cache.insert(meta(3, 1000, 1000, t0, 30), "w3-a");
        assert_eq!(cache.stats().entries, 2);
        assert_eq!(cache.stats().evictions, 1);
        assert!(
            cache
                .lookup(WindowId(2), 1000, 1000, Duration::from_secs(60), t0)
                .is_none()
        );
        assert_eq!(
            cache
                .lookup(WindowId(1), 1002, 999, Duration::from_secs(60), t0)
                .map(|(_, v)| *v),
            Some("w1-a")
        );
    }

    #[test]
    fn per_window_variants_and_invalidation_work_across_monitors() {
        let mut cache = BoundedTextureCache::new(12, 128 * 1024 * 1024, 2, Duration::from_secs(60));
        let t0 = Instant::now();
        // Same window on landscape full, landscape split, and portrait.
        cache.insert(meta(1, 2729, 1736, t0, 10), "full");
        cache.insert(meta(1, 992, 1880, t0, 20), "portrait");
        assert_eq!(cache.stats().entries, 2);

        // Third size variant evicts oldest variant ("full") for window 1.
        cache.insert(meta(1, 1354, 1736, t0, 30), "split");
        assert_eq!(cache.stats().entries, 2);
        assert!(
            cache
                .lookup(WindowId(1), 2729, 1736, Duration::from_secs(60), t0)
                .is_none()
        );
        assert_eq!(
            cache
                .lookup(WindowId(1), 992, 1880, Duration::from_secs(60), t0)
                .map(|(_, v)| *v),
            Some("portrait")
        );

        // Reusing exact dimensions increments surface_reuses without growing entries.
        assert!(cache.find_reusable_mut(WindowId(1), 1354, 1736).is_some());
        assert_eq!(cache.stats().surface_reuses, 1);

        // Window close removes all variants cleanly.
        assert_eq!(cache.remove_window(WindowId(1)), 2);
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().total_bytes, 0);
    }

    #[test]
    fn ttl_expiry_purges_stale_entries() {
        let mut cache = BoundedTextureCache::new(4, 32 * 1024 * 1024, 2, Duration::from_millis(50));
        let t0 = Instant::now();
        cache.insert(meta(1, 500, 500, t0, 10), "old");
        assert_eq!(cache.expire(t0 + Duration::from_millis(60)), 1);
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().total_bytes, 0);
    }
}

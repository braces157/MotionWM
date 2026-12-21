//! Persistent per-window GPU texture pool and resource lifetime manager.
//!
//! Enforces strict GPU texture ownership invariants:
//! - Immutable while displayed (`Rc::strong_count == 1` required before in-place reuse).
//! - Last-known-good snapshots are never overwritten by incomplete/rejected frames.
//! - Stale captures from obsolete animation generations are rejected.
//! - Priority-aware LRU eviction protects currently displayed and visible windows
//!   within a configurable VRAM budget and per-window variant cap.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::layout::{Rect, WindowId};
use crate::render::compositor::validation::SafeEdgeBands;

/// Default maximum cached GPU surfaces retained simultaneously across all windows.
pub const DEFAULT_POOL_MAX_SURFACES: usize = 20;
/// Default VRAM budget across cached GPU surfaces (160 MiB).
pub const DEFAULT_POOL_MAX_BYTES: usize = 160 * 1024 * 1024;
/// Default maximum size/DPI variants retained per window (full, split-col, split-row, portrait).
pub const DEFAULT_POOL_MAX_VARIANTS: usize = 6;
/// Default surface retention TTL (5 minutes for pool allocation reuse).
pub const DEFAULT_POOL_TTL: Duration = Duration::from_secs(300);
/// Maximum age for reusing a cached destination surface as authoritative during Grow/Reshape/Enter.
pub const DESTINATION_CACHE_MAX_AGE: Duration = Duration::from_secs(60);
/// Maximum age before a resting visible window refreshes its background warm snapshot.
pub const WARM_CACHE_REFRESH_AGE: Duration = Duration::from_secs(30);
/// Dimension matching tolerance in physical pixels.
pub const POOL_SIZE_TOLERANCE_PX: i32 = 2;

/// Validation classification of a captured GPU texture.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TextureValidity {
    /// Passed full GPU coverage & structural checks.
    Valid,
    /// Captured before resize settle or flagged suspect; never replaces `last_known_good`.
    Incomplete,
    /// Belongs to a superseded animation generation.
    StaleGeneration,
}

/// Specific reason a GPU cache lookup missed (exported to optional diagnostics).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum CacheMissReason {
    Disabled,
    WindowNotCached,
    SizeMismatch,
    DpiMismatch,
    ColorMismatch,
    ExpiredAge,
    StaleUserContent,
}

impl CacheMissReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::WindowNotCached => "WindowNotCached",
            Self::SizeMismatch => "SizeMismatch",
            Self::DpiMismatch => "DpiMismatch",
            Self::ColorMismatch => "ColorMismatch",
            Self::ExpiredAge => "ExpiredAge",
            Self::StaleUserContent => "StaleUserContent",
        }
    }
}

/// Specific reason a cached GPU variant was evicted.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum CacheEvictReason {
    VariantCap,
    SurfaceCap,
    VramBudget,
    ExpiredTtl,
    StaleContent,
}

impl CacheEvictReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VariantCap => "VariantCap",
            Self::SurfaceCap => "SurfaceCap",
            Self::VramBudget => "VramBudget",
            Self::ExpiredTtl => "ExpiredTtl",
            Self::StaleContent => "StaleContent",
        }
    }
}

/// DPI and HDR white-level identity for a cached snapshot surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SnapshotScale {
    pub dpi_x: u32,
    pub hdr_white_level: Option<std::num::NonZeroU32>,
}

/// Complete metadata tracked for every GPU snapshot in the pool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuTextureMeta {
    pub window: WindowId,
    pub hwnd: isize,
    pub pid: u32,
    pub monitor_id: u32,
    pub scale: SnapshotScale,
    pub native_bounds: Rect,
    pub extended_frame_bounds: Rect,
    pub content_width: u32,
    pub content_height: u32,
    pub byte_size: usize,
    pub captured_at: Instant,
    pub captured_qpc_100ns: i64,
    pub generation: u64,
    pub validity: TextureValidity,
    pub dominant_bg_bgra: Option<[u8; 4]>,
    pub edge_bands: Option<SafeEdgeBands>,
    pub baseline_edge_density: f32,
    pub dark_band_mask: (u16, u16),
    pub content_hash: u64,
    pub title_hash: u64,
    pub content_epoch: u64,
    pub last_used: Instant,
}

impl GpuTextureMeta {
    pub fn matches_size_and_scale(&self, width: i32, height: i32, scale: SnapshotScale) -> bool {
        if width <= 0 || height <= 0 || self.scale != scale {
            return false;
        }
        (self.content_width as i32).abs_diff(width) <= POOL_SIZE_TOLERANCE_PX as u32
            && (self.content_height as i32).abs_diff(height) <= POOL_SIZE_TOLERANCE_PX as u32
    }

    pub fn matches_exact_surface(&self, width: u32, height: u32, scale: SnapshotScale) -> bool {
        self.content_width == width && self.content_height == height && self.scale == scale
    }
}

/// Pool configuration (populated from `[motion]` TOML settings).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TexturePoolConfig {
    pub max_surfaces: usize,
    pub max_bytes: usize,
    pub max_variants_per_window: usize,
    pub ttl: Duration,
}

impl Default for TexturePoolConfig {
    fn default() -> Self {
        Self {
            max_surfaces: DEFAULT_POOL_MAX_SURFACES,
            max_bytes: DEFAULT_POOL_MAX_BYTES,
            max_variants_per_window: DEFAULT_POOL_MAX_VARIANTS,
            ttl: DEFAULT_POOL_TTL,
        }
    }
}

/// Runtime telemetry counters for [`TexturePoolCore`].
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct TexturePoolStats {
    pub active_entries: usize,
    pub total_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub uploads: u64,
    pub surface_reuses: u64,
    pub fresh_allocs: u64,
    pub rejected_incomplete: u64,
    pub rejected_stale_gen: u64,
    pub evictions: u64,
}

struct WindowSlot<T> {
    meta: GpuTextureMeta,
    payload: T,
}

struct WindowPoolState<T> {
    min_generation: u64,
    content_epoch: u64,
    pinned_visible: bool,
    interaction_rank: u64,
    last_known_good_idx: Option<usize>,
    dominant_bg_bgra: Option<[u8; 4]>,
    edge_bands: Option<SafeEdgeBands>,
    baseline_edge_density: f32,
    variants: Vec<WindowSlot<T>>,
}

impl<T> Default for WindowPoolState<T> {
    fn default() -> Self {
        Self {
            min_generation: 0,
            content_epoch: 0,
            pinned_visible: false,
            interaction_rank: 0,
            last_known_good_idx: None,
            dominant_bg_bgra: None,
            edge_bands: None,
            baseline_edge_density: 0.0,
            variants: Vec::new(),
        }
    }
}

/// Platform-independent per-window GPU texture pool core (deterministically unit-tested).
pub struct TexturePoolCore<T> {
    config: TexturePoolConfig,
    windows: HashMap<WindowId, WindowPoolState<T>>,
    total_entries: usize,
    total_bytes: usize,
    rank_clock: u64,
    stats: TexturePoolStats,
    last_evict_reason: Option<CacheEvictReason>,
}

impl<T> Default for TexturePoolCore<T> {
    fn default() -> Self {
        Self::new(TexturePoolConfig::default())
    }
}

impl<T> TexturePoolCore<T> {
    pub fn new(config: TexturePoolConfig) -> Self {
        Self {
            config: TexturePoolConfig {
                max_surfaces: config.max_surfaces.max(2),
                max_bytes: config.max_bytes.max(1024 * 1024),
                max_variants_per_window: config.max_variants_per_window.max(1),
                ttl: config.ttl,
            },
            windows: HashMap::with_capacity(16),
            total_entries: 0,
            total_bytes: 0,
            rank_clock: 0,
            stats: TexturePoolStats::default(),
            last_evict_reason: None,
        }
    }

    pub fn reconfigure(&mut self, config: TexturePoolConfig, can_evict: impl Fn(&T) -> bool) {
        self.config = TexturePoolConfig {
            max_surfaces: config.max_surfaces.max(2),
            max_bytes: config.max_bytes.max(1024 * 1024),
            max_variants_per_window: config.max_variants_per_window.max(1),
            ttl: config.ttl,
        };
        for st in self.windows.values_mut() {
            while st.variants.len() > self.config.max_variants_per_window {
                let victim = st
                    .variants
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| can_evict(&s.payload))
                    .min_by_key(|(_, s)| s.meta.last_used)
                    .map(|(i, _)| i);
                let Some(idx) = victim else {
                    break;
                };
                let removed = st.variants.remove(idx);
                self.total_bytes = self.total_bytes.saturating_sub(removed.meta.byte_size);
                self.total_entries = self.total_entries.saturating_sub(1);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                self.last_evict_reason = Some(CacheEvictReason::VariantCap);
            }
            st.last_known_good_idx = newest_valid_index(&st.variants);
        }
        self.evict_to_budget(0, &can_evict);
    }

    pub fn stats(&self) -> TexturePoolStats {
        TexturePoolStats {
            active_entries: self.total_entries,
            total_bytes: self.total_bytes,
            ..self.stats
        }
    }

    /// Marks which windows are currently visible on active workspaces so LRU
    /// eviction always sacrifices hidden-workspace entries first.
    pub fn set_visible_windows(&mut self, visible: &[WindowId]) {
        for (&id, st) in &mut self.windows {
            st.pinned_visible = visible.contains(&id);
        }
    }

    pub fn min_generation(&self, window: WindowId) -> u64 {
        self.windows.get(&window).map_or(0, |st| st.min_generation)
    }

    /// Advances the minimum acceptable animation generation for `window` so
    /// delayed callbacks from older generations cannot pollute the pool.
    pub fn advance_generation(&mut self, window: WindowId, generation: u64) {
        let entry = self.windows.entry(window).or_default();
        if generation > entry.min_generation {
            entry.min_generation = generation;
        }
        self.rank_clock = self.rank_clock.wrapping_add(1);
        entry.interaction_rank = self.rank_clock;
    }

    pub fn last_evict_reason(&self) -> Option<CacheEvictReason> {
        self.last_evict_reason
    }

    pub fn content_epoch(&self, window: WindowId) -> u64 {
        self.windows.get(&window).map_or(0, |st| st.content_epoch)
    }

    /// Marks all previously cached snapshots of `window` as content-stale (e.g. after
    /// user tab switch, scrolling, or document editing) while preserving safe background
    /// color / edge-band appearance hints so cold-cache rendering stays seamless.
    pub fn invalidate_user_content(&mut self, window: WindowId) {
        let entry = self.windows.entry(window).or_default();
        entry.content_epoch = entry.content_epoch.saturating_add(1);
        self.last_evict_reason = Some(CacheEvictReason::StaleContent);
    }

    /// Checks whether a newly captured resting snapshot at `(w, h, dpi)` experienced a
    /// macroscopic content change (`title_hash` change, theme/background shift >= 24 L1, or
    /// large structural edge-density delta >= 2.5) relative to the previous snapshot; if so,
    /// bumps `content_epoch` so older size variants are rejected as stale content.
    ///
    /// Ignores microscopic 1-cell `content_hash` ticks (blinking text carets, sidebar minute
    /// counters, subtle spinners) so resting windows do not spuriously wipe valid destination
    /// variants for other layouts.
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
        let Some(st) = self.windows.get_mut(&window) else {
            return false;
        };
        let bg_drifted = match (st.dominant_bg_bgra, new_bg_bgra) {
            (Some(old), Some(new)) => {
                let l1 = u32::from(old[0].abs_diff(new[0]))
                    + u32::from(old[1].abs_diff(new[1]))
                    + u32::from(old[2].abs_diff(new[2]));
                l1 >= 24
            }
            _ => false,
        };
        let density_drifted = st.baseline_edge_density > 0.1
            && new_edge_density > 0.1
            && (st.baseline_edge_density - new_edge_density).abs() >= 2.5;
        let title_drifted = st.variants.iter().any(|slot| {
            slot.meta.validity == TextureValidity::Valid
                && slot
                    .meta
                    .matches_size_and_scale(width as i32, height as i32, scale)
                && new_title_hash != 0
                && slot.meta.title_hash != 0
                && slot.meta.title_hash != new_title_hash
        });
        let drifted = title_drifted || bg_drifted || density_drifted;
        if drifted {
            st.content_epoch = st.content_epoch.saturating_add(1);
            self.last_evict_reason = Some(CacheEvictReason::StaleContent);
        }
        drifted
    }

    /// Returns the last-known-good interior backdrop color, safe uniform edge continuation
    /// bands, and baseline structural density for `window`, even if the exact destination
    /// size isn't cached yet.
    pub fn window_appearance_hint(
        &self,
        window: WindowId,
    ) -> (Option<[u8; 4]>, Option<SafeEdgeBands>, f32) {
        self.windows.get(&window).map_or((None, None, 0.0), |st| {
            (st.dominant_bg_bgra, st.edge_bands, st.baseline_edge_density)
        })
    }

    /// Releases all GPU resources (e.g. on D3D11 device loss or display hotplug).
    pub fn clear(&mut self) {
        self.windows.clear();
        self.total_entries = 0;
        self.total_bytes = 0;
    }

    /// Removes all cached GPU textures belonging to a closed or minimized window.
    pub fn remove_window(&mut self, window: WindowId) -> usize {
        self.take_variants(window).len()
    }

    fn take_variants(&mut self, window: WindowId) -> Vec<WindowSlot<T>> {
        let Some(removed) = self.windows.remove(&window) else {
            return Vec::new();
        };
        let count = removed.variants.len();
        for slot in &removed.variants {
            self.total_bytes = self.total_bytes.saturating_sub(slot.meta.byte_size);
        }
        self.total_entries = self.total_entries.saturating_sub(count);
        removed.variants
    }

    /// Purges expired entries older than `config.ttl` that are not currently displayed.
    pub fn expire(&mut self, now: Instant, can_evict: impl Fn(&T) -> bool) -> usize {
        let ttl = self.config.ttl;
        let mut removed_total = 0usize;
        for st in self.windows.values_mut() {
            let before = st.variants.len();
            st.variants.retain(|slot| {
                let expired = now.saturating_duration_since(slot.meta.captured_at) > ttl;
                if expired && can_evict(&slot.payload) {
                    self.total_bytes = self.total_bytes.saturating_sub(slot.meta.byte_size);
                    self.total_entries = self.total_entries.saturating_sub(1);
                    self.stats.evictions = self.stats.evictions.saturating_add(1);
                    self.last_evict_reason = Some(CacheEvictReason::ExpiredTtl);
                    false
                } else {
                    true
                }
            });
            if st.variants.len() != before {
                removed_total += before - st.variants.len();
                st.last_known_good_idx = newest_valid_index(&st.variants);
            }
        }
        self.windows.retain(|_, st| {
            st.content_epoch != 0 || !st.variants.is_empty() || st.dominant_bg_bgra.is_some()
        });
        removed_total
    }

    /// Looks up the freshest validated texture matching `(window, width, height, scale)`.
    pub fn lookup(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
        max_age: Duration,
        now: Instant,
    ) -> Option<(&GpuTextureMeta, &T)> {
        self.lookup_detailed(window, width, height, scale, max_age, 0, now)
            .ok()
    }

    /// Looks up the freshest validated, non-stale texture matching `(window, width, height, scale)`,
    /// returning the exact [`CacheMissReason`] on miss for diagnostics.
    #[allow(clippy::too_many_arguments)]
    pub fn lookup_detailed(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
        max_age: Duration,
        current_title_hash: u64,
        now: Instant,
    ) -> Result<(&GpuTextureMeta, &T), CacheMissReason> {
        let Some(st) = self.windows.get_mut(&window) else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            return Err(CacheMissReason::WindowNotCached);
        };
        if st.variants.is_empty() {
            self.stats.misses = self.stats.misses.saturating_add(1);
            return Err(CacheMissReason::WindowNotCached);
        }

        let current_epoch = st.content_epoch;
        let mut saw_size_match = false;
        let mut saw_size_and_dpi = false;
        let mut saw_scale = false;
        let mut saw_fresh = false;
        let mut best_idx: Option<usize> = None;
        let mut best_key: (i64, Instant) = (i64::MIN, now);

        for (i, slot) in st.variants.iter().enumerate() {
            if slot.meta.validity != TextureValidity::Valid {
                continue;
            }
            let size_ok = width > 0
                && height > 0
                && (slot.meta.content_width as i32).abs_diff(width)
                    <= POOL_SIZE_TOLERANCE_PX as u32
                && (slot.meta.content_height as i32).abs_diff(height)
                    <= POOL_SIZE_TOLERANCE_PX as u32;
            if !size_ok {
                continue;
            }
            saw_size_match = true;
            if slot.meta.scale.dpi_x != scale.dpi_x {
                continue;
            }
            saw_size_and_dpi = true;
            if slot.meta.scale.hdr_white_level != scale.hdr_white_level {
                continue;
            }
            saw_scale = true;
            if now.saturating_duration_since(slot.meta.captured_at) > max_age {
                continue;
            }
            saw_fresh = true;
            let stale_content = slot.meta.content_epoch < current_epoch
                || (current_title_hash != 0
                    && slot.meta.title_hash != 0
                    && slot.meta.title_hash != current_title_hash);
            if stale_content {
                continue;
            }
            let key = (slot.meta.captured_qpc_100ns, slot.meta.captured_at);
            if best_idx.is_none() || key > best_key {
                best_idx = Some(i);
                best_key = key;
            }
        }

        let Some(idx) = best_idx else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            let reason = if saw_fresh {
                CacheMissReason::StaleUserContent
            } else if saw_scale {
                CacheMissReason::ExpiredAge
            } else if saw_size_and_dpi {
                CacheMissReason::ColorMismatch
            } else if saw_size_match {
                CacheMissReason::DpiMismatch
            } else {
                CacheMissReason::SizeMismatch
            };
            return Err(reason);
        };

        self.rank_clock = self.rank_clock.wrapping_add(1);
        st.interaction_rank = self.rank_clock;
        st.variants[idx].meta.last_used = now;
        self.stats.hits = self.stats.hits.saturating_add(1);
        let slot = &st.variants[idx];
        Ok((&slot.meta, &slot.payload))
    }

    /// Returns `true` if a valid snapshot matching `(window, width, height, scale)` is
    /// already cached and fresher than `max_age` without mutating hit/miss telemetry.
    pub fn has_fresh_snapshot(
        &self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
        max_age: Duration,
        now: Instant,
    ) -> bool {
        let Some(st) = self.windows.get(&window) else {
            return false;
        };
        st.variants.iter().any(|slot| {
            slot.meta.validity == TextureValidity::Valid
                && slot.meta.content_epoch >= st.content_epoch
                && slot.meta.matches_size_and_scale(width, height, scale)
                && now.saturating_duration_since(slot.meta.captured_at) <= max_age
        })
    }

    /// Returns the valid cached variant whose aspect ratio best matches `(target_w, target_h)`,
    /// preferring `preferred_scale` when available and falling back to any DPI within the same color mode.
    pub fn best_aspect_match(
        &self,
        window: WindowId,
        target_w: i32,
        target_h: i32,
        preferred_scale: SnapshotScale,
        max_age: Duration,
        now: Instant,
    ) -> Option<(&GpuTextureMeta, &T)> {
        if target_w <= 0 || target_h <= 0 {
            return None;
        }
        let st = self.windows.get(&window)?;
        let target_ar = target_w as f32 / target_h as f32;
        let score = |meta: &GpuTextureMeta| -> (u8, i32, u64) {
            let ar = meta.content_width.max(1) as f32 / meta.content_height.max(1) as f32;
            let ar_ratio = (ar / target_ar).max(target_ar / ar);
            let dpi_rank = u8::from(meta.scale.dpi_x == preferred_scale.dpi_x);
            // Lower ar_ratio is better -> invert to descending i32 score (millis precision).
            let ar_score = -((ar_ratio * 1000.0) as i32);
            let area = u64::from(meta.content_width) * u64::from(meta.content_height);
            (dpi_rank, ar_score, area)
        };
        st.variants
            .iter()
            .filter(|slot| {
                slot.meta.validity == TextureValidity::Valid
                    && slot.meta.content_epoch >= st.content_epoch
                    && slot.meta.scale.hdr_white_level == preferred_scale.hdr_white_level
                    && now.saturating_duration_since(slot.meta.captured_at) <= max_age
            })
            .max_by_key(|slot| score(&slot.meta))
            .map(|slot| (&slot.meta, &slot.payload))
    }

    /// Returns the window's last-known-good validated texture regardless of size
    /// (useful as a fallback source when a window's exact size hasn't been captured).
    pub fn last_known_good(
        &self,
        window: WindowId,
        scale: SnapshotScale,
    ) -> Option<(&GpuTextureMeta, &T)> {
        let st = self.windows.get(&window)?;
        let idx = st.last_known_good_idx?;
        let slot = st.variants.get(idx)?;
        if slot.meta.validity == TextureValidity::Valid && slot.meta.scale == scale {
            Some((&slot.meta, &slot.payload))
        } else {
            None
        }
    }

    /// Finds an exact-size existing buffer for `(window, width, height, scale)` that is NOT
    /// actively referenced (`can_overwrite == true`), allowing zero-allocation GPU reuse.
    pub fn find_reusable_mut(
        &mut self,
        window: WindowId,
        width: u32,
        height: u32,
        scale: SnapshotScale,
        generation: u64,
        can_overwrite: impl Fn(&T) -> bool,
    ) -> Option<(&mut GpuTextureMeta, &mut T)> {
        let st = self.windows.get_mut(&window)?;
        if generation < st.min_generation {
            self.stats.rejected_stale_gen = self.stats.rejected_stale_gen.saturating_add(1);
            return None;
        }
        let idx = st.variants.iter().position(|slot| {
            slot.meta.matches_exact_surface(width, height, scale) && can_overwrite(&slot.payload)
        })?;
        self.stats.surface_reuses = self.stats.surface_reuses.saturating_add(1);
        self.stats.uploads = self.stats.uploads.saturating_add(1);
        let slot = &mut st.variants[idx];
        Some((&mut slot.meta, &mut slot.payload))
    }

    /// Commits a newly allocated validated texture into the pool, enforcing:
    /// - Rejects `TextureValidity != Valid` (never overwrites complete with incomplete)
    /// - Rejects `meta.generation < window.min_generation` (never accepts stale generation)
    /// - Replaces only matching size/DPI buckets that are evictable (`can_evict`)
    /// - Enforces per-window variant cap, global surface cap, and VRAM byte budget
    pub fn insert_validated(
        &mut self,
        meta: GpuTextureMeta,
        payload: T,
        can_evict: impl Fn(&T) -> bool,
    ) -> bool {
        if meta.validity != TextureValidity::Valid {
            self.stats.rejected_incomplete = self.stats.rejected_incomplete.saturating_add(1);
            return false;
        }

        let min_gen = self
            .windows
            .get(&meta.window)
            .map_or(0, |st| st.min_generation);
        if meta.generation < min_gen {
            self.stats.rejected_stale_gen = self.stats.rejected_stale_gen.saturating_add(1);
            return false;
        }

        // Admission pre-check BEFORE discarding any existing cached entries:
        // reject admission if the incoming surface exceeds the VRAM budget by itself or if
        // non-evictable (currently displayed) entries prevent meeting per-window or global caps.
        if meta.byte_size > self.config.max_bytes {
            return false;
        }
        let non_evictable_win_slots = self.windows.get(&meta.window).map_or(0, |st| {
            st.variants
                .iter()
                .filter(|s| !can_evict(&s.payload))
                .count()
        });
        if non_evictable_win_slots >= self.config.max_variants_per_window {
            return false;
        }
        let mut non_evictable_entries = 0usize;
        let mut non_evictable_bytes = 0usize;
        for st in self.windows.values() {
            for s in &st.variants {
                if !can_evict(&s.payload) {
                    non_evictable_entries += 1;
                    non_evictable_bytes = non_evictable_bytes.saturating_add(s.meta.byte_size);
                }
            }
        }
        if non_evictable_entries >= self.config.max_surfaces
            || non_evictable_bytes.saturating_add(meta.byte_size) > self.config.max_bytes
        {
            return false;
        }

        // First drop any evictable duplicate bucket for the same window/size/DPI.
        if let Some(st) = self.windows.get_mut(&meta.window)
            && let Some(idx) = st.variants.iter().position(|slot| {
                slot.meta.matches_size_and_scale(
                    meta.content_width as i32,
                    meta.content_height as i32,
                    meta.scale,
                ) && can_evict(&slot.payload)
            })
        {
            let removed = st.variants.remove(idx);
            self.total_bytes = self.total_bytes.saturating_sub(removed.meta.byte_size);
            self.total_entries = self.total_entries.saturating_sub(1);
        }

        // Enforce per-window variant cap (evict oldest evictable variant of this window).
        if let Some(st) = self.windows.get_mut(&meta.window) {
            while st.variants.len() >= self.config.max_variants_per_window {
                let victim = st
                    .variants
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| can_evict(&s.payload))
                    .min_by_key(|(_, s)| s.meta.last_used)
                    .map(|(i, _)| i);
                let Some(idx) = victim else {
                    break;
                };
                let removed = st.variants.remove(idx);
                self.total_bytes = self.total_bytes.saturating_sub(removed.meta.byte_size);
                self.total_entries = self.total_entries.saturating_sub(1);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                self.last_evict_reason = Some(CacheEvictReason::VariantCap);
            }
        }

        // Enforce global entry & VRAM byte budget via priority-aware LRU eviction.
        self.evict_to_budget(meta.byte_size, &can_evict);

        self.rank_clock = self.rank_clock.wrapping_add(1);
        let st = self.windows.entry(meta.window).or_default();
        st.interaction_rank = self.rank_clock;
        if meta.dominant_bg_bgra.is_some() {
            st.dominant_bg_bgra = meta.dominant_bg_bgra;
        }
        if meta.edge_bands.is_some() {
            st.edge_bands = meta.edge_bands;
        }
        if meta.baseline_edge_density > 0.0 {
            st.baseline_edge_density = if st.baseline_edge_density == 0.0 {
                meta.baseline_edge_density
            } else {
                st.baseline_edge_density * 0.7 + meta.baseline_edge_density * 0.3
            };
        }
        let byte_size = meta.byte_size;
        let mut meta = meta;
        meta.content_epoch = st.content_epoch;
        st.variants.push(WindowSlot { meta, payload });
        st.last_known_good_idx = newest_valid_index(&st.variants);
        self.total_bytes = self.total_bytes.saturating_add(byte_size);
        self.total_entries = self.total_entries.saturating_add(1);
        self.stats.fresh_allocs = self.stats.fresh_allocs.saturating_add(1);
        self.stats.uploads = self.stats.uploads.saturating_add(1);
        true
    }

    pub fn update_window_appearance(
        &mut self,
        window: WindowId,
        dominant_bg: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        edge_density: f32,
    ) {
        let st = self.windows.entry(window).or_default();
        if dominant_bg.is_some() {
            st.dominant_bg_bgra = dominant_bg;
        }
        if edge_bands.is_some() {
            st.edge_bands = edge_bands;
        }
        if edge_density > 0.0 {
            st.baseline_edge_density = if st.baseline_edge_density == 0.0 {
                edge_density
            } else {
                st.baseline_edge_density * 0.7 + edge_density * 0.3
            };
        }
    }

    fn evict_to_budget(&mut self, incoming_bytes: usize, can_evict: &impl Fn(&T) -> bool) {
        while self.total_entries > 0
            && (self.total_entries >= self.config.max_surfaces
                || self.total_bytes.saturating_add(incoming_bytes) > self.config.max_bytes)
        {
            let reason = if self.total_entries >= self.config.max_surfaces {
                CacheEvictReason::SurfaceCap
            } else {
                CacheEvictReason::VramBudget
            };
            // Priority order for eviction: unpinned (hidden workspace) first, then lowest
            // interaction rank / oldest `last_used`. Never evict actively displayed textures.
            let mut best: Option<(WindowId, usize, (bool, Instant, u64))> = None;
            for (&win_id, st) in &self.windows {
                for (idx, slot) in st.variants.iter().enumerate() {
                    if !can_evict(&slot.payload) {
                        continue;
                    }
                    let key = (st.pinned_visible, slot.meta.last_used, st.interaction_rank);
                    if best.as_ref().is_none_or(|(_, _, bkey)| key < *bkey) {
                        best = Some((win_id, idx, key));
                    }
                }
            }
            let Some((victim_win, victim_idx, _)) = best else {
                break;
            };
            if let Some(st) = self.windows.get_mut(&victim_win) {
                let removed = st.variants.remove(victim_idx);
                self.total_bytes = self.total_bytes.saturating_sub(removed.meta.byte_size);
                self.total_entries = self.total_entries.saturating_sub(1);
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                self.last_evict_reason = Some(reason);
                st.last_known_good_idx = newest_valid_index(&st.variants);
            }
        }
    }
}

fn newest_valid_index<T>(variants: &[WindowSlot<T>]) -> Option<usize> {
    variants
        .iter()
        .enumerate()
        .filter(|(_, s)| s.meta.validity == TextureValidity::Valid)
        .max_by_key(|(_, s)| (s.meta.captured_qpc_100ns, s.meta.captured_at))
        .map(|(i, _)| i)
}

#[cfg(windows)]
mod win {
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
    use crate::render::d3d11::D3d11Context;

    /// Immutable-while-displayed DirectComposition GPU surface handle.
    ///
    /// Reference-counted on the UI compositor thread (`Rc`): a surface can ONLY
    /// be overwritten in-place when `Rc::strong_count == 1`, guaranteeing zero
    /// mid-frame tearing or overwriting of active/retiring visuals.
    #[derive(Clone)]
    pub struct GpuSnapshotHandle {
        pub surface: Rc<IDCompositionSurface>,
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
        surface: Rc<IDCompositionSurface>,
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
        ) -> bool {
            if !self.cache_enabled
                || width == 0
                || height == 0
                || scale.dpi_x == 0
                || self.core.config.max_surfaces == 0
                || self.core.config.max_variants_per_window == 0
            {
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
            let bpp = if scale.hdr_white_level.is_some() {
                8
            } else {
                4
            };
            let Some(bytes) = (width as usize)
                .checked_mul(height as usize)
                .and_then(|pixels| pixels.checked_mul(bpp))
            else {
                return false;
            };
            let mut locked_bytes = 0usize;
            let mut locked_surfaces = 0usize;
            for entry in self.core.windows.values() {
                for slot in &entry.variants {
                    if !slot.payload.is_exclusively_owned() {
                        locked_bytes = locked_bytes.saturating_add(slot.meta.byte_size);
                        locked_surfaces += 1;
                    }
                }
            }
            locked_bytes.saturating_add(bytes) <= self.core.config.max_bytes
                && locked_surfaces < self.core.config.max_surfaces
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
                let format = if meta.scale.hdr_white_level.is_some() {
                    DXGI_FORMAT_R16G16B16A16_FLOAT
                } else {
                    DXGI_FORMAT_B8G8R8A8_UNORM
                };
                remaining -= meta.byte_size;
                self.free_surfaces.push(FreeSurface {
                    key: (meta.content_width, meta.content_height, format),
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
        ) -> Option<(GpuTextureMeta, Rc<IDCompositionSurface>)> {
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
        ) -> std::result::Result<(GpuTextureMeta, Rc<IDCompositionSurface>), CacheMissReason>
        {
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
        ) -> Option<(GpuTextureMeta, Rc<IDCompositionSurface>)> {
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
        ) -> Option<(GpuTextureMeta, Rc<IDCompositionSurface>)> {
            let (meta, handle) = self.core.last_known_good(window, scale)?;
            Some((*meta, Rc::clone(&handle.surface)))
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
        ) -> Result<Rc<IDCompositionSurface>> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_texture.GetDesc(&mut desc) };
            let copy_w = valid_w.min(desc.Width);
            let copy_h = valid_h.min(desc.Height);
            if !matches!(
                desc.Format,
                DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R16G16B16A16_FLOAT
            ) || copy_w == 0
                || copy_h == 0
                || (copy_w as i32).abs_diff(extended_frame_bounds.width)
                    > POOL_SIZE_TOLERANCE_PX as u32
                || (copy_h as i32).abs_diff(extended_frame_bounds.height)
                    > POOL_SIZE_TOLERANCE_PX as u32
            {
                return Err(E_FAIL.into());
            }
            let surface = if let Some(idx) = self.free_surfaces.iter().position(|s| {
                s.key == (copy_w, copy_h, desc.Format) && Rc::strong_count(&s.surface) == 1
            }) {
                self.free_surfaces.swap_remove(idx).surface
            } else {
                Rc::new(unsafe {
                    dcomp.CreateSurface(
                        copy_w,
                        copy_h,
                        desc.Format,
                        DXGI_ALPHA_MODE_PREMULTIPLIED,
                    )?
                })
            };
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
        ) -> Result<Rc<IDCompositionSurface>> {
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
                || (copy_w as i32).abs_diff(extended_frame_bounds.width)
                    > POOL_SIZE_TOLERANCE_PX as u32
                || (copy_h as i32).abs_diff(extended_frame_bounds.height)
                    > POOL_SIZE_TOLERANCE_PX as u32
            {
                return Err(E_FAIL.into());
            }
            let bytes_per_pixel = match (desc.Format, scale.hdr_white_level) {
                (DXGI_FORMAT_B8G8R8A8_UNORM, None) => 4,
                (DXGI_FORMAT_R16G16B16A16_FLOAT, Some(_)) => 8,
                _ => return Err(E_FAIL.into()),
            };

            let now = Instant::now();
            let current_epoch = self.core.content_epoch(window);
            if let Some((meta, handle)) = self.core.find_reusable_mut(
                window,
                copy_w,
                copy_h,
                scale,
                generation,
                GpuSnapshotHandle::is_exclusively_owned,
            ) {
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

            // Try to recycle an unused surface of identical dimensions and format before calling CreateSurface.
            let surface = if let Some(idx) = self.free_surfaces.iter().position(|s| {
                s.key == (copy_w, copy_h, desc.Format) && Rc::strong_count(&s.surface) == 1
            }) {
                self.free_surfaces.swap_remove(idx).surface
            } else {
                Rc::new(unsafe {
                    dcomp.CreateSurface(
                        copy_w,
                        copy_h,
                        desc.Format,
                        DXGI_ALPHA_MODE_PREMULTIPLIED,
                    )?
                })
            };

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
                GpuSnapshotHandle { surface },
                GpuSnapshotHandle::is_exclusively_owned,
            );
            Ok(result)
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
}

#[cfg(windows)]
pub use win::{GpuSnapshotHandle, GpuTexturePool};

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    fn sdr(dpi_x: u32) -> SnapshotScale {
        SnapshotScale {
            dpi_x,
            hdr_white_level: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mk_meta(
        window: u32,
        w: u32,
        h: u32,
        dpi: u32,
        generation: u64,
        validity: TextureValidity,
        at: Instant,
        qpc: i64,
    ) -> GpuTextureMeta {
        GpuTextureMeta {
            window: WindowId(window),
            hwnd: window as isize,
            pid: 1000 + window,
            monitor_id: 1,
            scale: sdr(dpi),
            native_bounds: Rect::new(0, 0, w as i32, h as i32),
            extended_frame_bounds: Rect::new(0, 0, w as i32, h as i32),
            content_width: w,
            content_height: h,
            byte_size: (w as usize) * (h as usize) * 4,
            captured_at: at,
            captured_qpc_100ns: qpc,
            generation,
            validity,
            dominant_bg_bgra: Some([30, 28, 34, 255]),
            edge_bands: None,
            baseline_edge_density: 0.25,
            dark_band_mask: (0, 0),
            content_hash: 0xABCD,
            title_hash: 0x1111,
            content_epoch: 0,
            last_used: at,
        }
    }

    #[test]
    fn expiring_an_empty_pool_preserves_inflight_content_invalidation() {
        let mut pool = TexturePoolCore::<()>::default();
        let window = WindowId(7);
        let pending_epoch = pool.content_epoch(window);
        pool.invalidate_user_content(window);
        pool.expire(Instant::now(), |_| true);
        assert_ne!(pool.content_epoch(window), pending_epoch);
        pool.remove_window(window);
        assert_eq!(pool.content_epoch(window), 0);
    }

    #[test]
    fn rejects_incomplete_and_stale_generation_without_corrupting_last_known_good() {
        let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::default();
        let t0 = Instant::now();
        pool.advance_generation(WindowId(1), 5);

        // Incomplete frame rejected
        assert!(!pool.insert_validated(
            mk_meta(1, 1354, 1736, 168, 5, TextureValidity::Incomplete, t0, 100),
            Rc::new("bad"),
            |p| Rc::strong_count(p) == 1,
        ));
        // Stale generation 4 rejected
        assert!(!pool.insert_validated(
            mk_meta(1, 1354, 1736, 168, 4, TextureValidity::Valid, t0, 90),
            Rc::new("stale"),
            |p| Rc::strong_count(p) == 1,
        ));
        assert_eq!(pool.stats().rejected_incomplete, 1);
        assert_eq!(pool.stats().rejected_stale_gen, 1);

        // Valid generation 5 accepted
        assert!(pool.insert_validated(
            mk_meta(1, 1354, 1736, 168, 5, TextureValidity::Valid, t0, 110),
            Rc::new("good"),
            |p| Rc::strong_count(p) == 1,
        ));
        assert_eq!(
            pool.last_known_good(WindowId(1), sdr(168))
                .map(|(_, p)| **p),
            Some("good")
        );
        assert!(pool.has_fresh_snapshot(
            WindowId(1),
            1354,
            1736,
            sdr(168),
            Duration::from_secs(30),
            t0,
        ));
        // Add a narrow portrait variant at 120 DPI and verify best_aspect_match prefers the
        // landscape/primary-DPI variant when entering a wide 2729x1736 landscape display.
        let portrait = mk_meta(1, 320, 1880, 120, 5, TextureValidity::Valid, t0, 120);
        assert!(pool.insert_validated(portrait, Rc::new("portrait"), |p| Rc::strong_count(p) == 1));
        let best = pool
            .best_aspect_match(
                WindowId(1),
                2729,
                1736,
                sdr(168),
                Duration::from_secs(60),
                t0,
            )
            .map(|(_, p)| **p);
        assert_eq!(best, Some("good"));
    }

    #[test]
    fn never_evicts_actively_displayed_textures_and_prioritizes_visible_windows() {
        let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::new(TexturePoolConfig {
            max_surfaces: 2,
            max_bytes: 64 * 1024 * 1024,
            max_variants_per_window: 2,
            ttl: Duration::from_secs(60),
        });
        let t0 = Instant::now();
        let displayed = Rc::new("visible-displayed");
        assert!(pool.insert_validated(
            mk_meta(1, 1000, 1000, 168, 1, TextureValidity::Valid, t0, 10),
            Rc::clone(&displayed),
            |p| Rc::strong_count(p) == 1,
        ));
        assert!(pool.insert_validated(
            mk_meta(2, 1000, 1000, 168, 1, TextureValidity::Valid, t0, 20),
            Rc::new("hidden-lru"),
            |p| Rc::strong_count(p) == 1,
        ));
        pool.set_visible_windows(&[WindowId(1)]);

        // Inserting window 3 must evict unpinned hidden window 2, NEVER displayed window 1!
        assert!(pool.insert_validated(
            mk_meta(3, 1000, 1000, 168, 1, TextureValidity::Valid, t0, 30),
            Rc::new("new-visible"),
            |p| Rc::strong_count(p) == 1,
        ));
        assert!(
            pool.lookup(
                WindowId(1),
                1000,
                1000,
                sdr(168),
                Duration::from_secs(60),
                t0
            )
            .is_some()
        );
        assert!(
            pool.lookup(
                WindowId(2),
                1000,
                1000,
                sdr(168),
                Duration::from_secs(60),
                t0
            )
            .is_none()
        );
        // Active displayed ref prevents in-place overwrite
        assert!(
            pool.find_reusable_mut(WindowId(1), 1000, 1000, sdr(168), 1, |p| {
                Rc::strong_count(p) == 1
            })
            .is_none()
        );
        drop(displayed);
        assert!(
            pool.find_reusable_mut(WindowId(1), 1000, 1000, sdr(168), 1, |p| {
                Rc::strong_count(p) == 1
            })
            .is_some()
        );
    }

    #[test]
    fn lookup_detailed_reports_exact_miss_reasons_and_stale_user_content_invalidation() {
        let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::default();
        let t0 = Instant::now();
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                sdr(168),
                Duration::from_secs(60),
                0,
                t0
            )
            .err(),
            Some(CacheMissReason::WindowNotCached)
        );

        let mut m = mk_meta(1, 2729, 858, 168, 1, TextureValidity::Valid, t0, 10);
        m.title_hash = 0xAAA1;
        m.content_hash = 0x1111;
        assert!(pool.insert_validated(m, Rc::new("tab_a_row"), |p| Rc::strong_count(p) == 1));

        // Different size -> SizeMismatch
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                1736,
                sdr(168),
                Duration::from_secs(60),
                0xAAA1,
                t0
            )
            .err(),
            Some(CacheMissReason::SizeMismatch)
        );
        // Different DPI -> DpiMismatch
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                sdr(120),
                Duration::from_secs(60),
                0xAAA1,
                t0
            )
            .err(),
            Some(CacheMissReason::DpiMismatch)
        );
        // Different HDR color mode / white level -> ColorMismatch
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                SnapshotScale {
                    dpi_x: 168,
                    hdr_white_level: std::num::NonZeroU32::new(2500),
                },
                Duration::from_secs(60),
                0xAAA1,
                t0
            )
            .err(),
            Some(CacheMissReason::ColorMismatch)
        );
        // Expired age -> ExpiredAge
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                sdr(168),
                Duration::from_secs(10),
                0xAAA1,
                t0 + Duration::from_secs(20)
            )
            .err(),
            Some(CacheMissReason::ExpiredAge)
        );
        // Same tab -> Hit
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                sdr(168),
                Duration::from_secs(60),
                0xAAA1,
                t0
            )
            .ok()
            .map(|(_, p)| **p),
            Some("tab_a_row")
        );
        // Tab switched (title hash changed) -> StaleUserContent immediately!
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                sdr(168),
                Duration::from_secs(60),
                0xBBB2,
                t0
            )
            .err(),
            Some(CacheMissReason::StaleUserContent)
        );
        // User scroll/edit without title change -> invalidate_user_content marks stale!
        pool.invalidate_user_content(WindowId(1));
        assert_eq!(
            pool.lookup_detailed(
                WindowId(1),
                2729,
                858,
                sdr(168),
                Duration::from_secs(60),
                0xAAA1,
                t0
            )
            .err(),
            Some(CacheMissReason::StaleUserContent)
        );
        // Safe backdrop appearance hint is still preserved after stale-content invalidation!
        assert!(pool.window_appearance_hint(WindowId(1)).0.is_some());
    }

    #[test]
    fn caret_blink_preserves_other_layout_variants_while_title_or_theme_shift_invalidates() {
        let mut pool = TexturePoolCore::new(TexturePoolConfig {
            max_surfaces: DEFAULT_POOL_MAX_SURFACES,
            max_bytes: DEFAULT_POOL_MAX_BYTES,
            max_variants_per_window: DEFAULT_POOL_MAX_VARIANTS,
            ttl: DEFAULT_POOL_TTL,
        });
        let t0 = Instant::now();
        let dark_bg = [15, 12, 18, 255];

        // Populate 6 distinct dual-monitor variants (col, full, row, portrait-full, portrait-split, 3-col)
        let variants = [
            (1354, 1736, 168, "col"),
            (2729, 1736, 168, "full"),
            (2729, 858, 168, "row"),
            (992, 1880, 120, "port_full"),
            (489, 1880, 120, "port_split"),
            (321, 1880, 120, "port_3col"),
        ];
        for (idx, &(w, h, dpi, tag)) in variants.iter().enumerate() {
            let mut m = mk_meta(
                7,
                w,
                h,
                dpi,
                (idx + 1) as u64,
                TextureValidity::Valid,
                t0,
                (idx + 1) as i64,
            );
            m.title_hash = 0xCAFE;
            m.dominant_bg_bgra = Some(dark_bg);
            m.baseline_edge_density = 3.2;
            m.content_hash = 0x1000 + idx as u64;
            assert!(pool.insert_validated(m, Rc::new(tag), |p| Rc::strong_count(p) == 1));
        }
        assert_eq!(pool.stats().active_entries, 6);

        // Resting snapshot with same title/theme/density (e.g. blinking caret or "32m -> 33m" tick)
        // must NOT bump content_epoch or wipe the 2729x1736 full-width variant!
        let drifted = pool.check_content_drift_and_bump_epoch(
            WindowId(7),
            1354,
            1736,
            sdr(168),
            0xCAFE,
            Some([17, 13, 19, 255]),
            3.6,
        );
        assert!(
            !drifted,
            "minor caret/timer tick must not wipe cached variants"
        );
        assert!(
            pool.lookup_detailed(
                WindowId(7),
                2729,
                1736,
                sdr(168),
                Duration::from_secs(60),
                0xCAFE,
                t0
            )
            .is_ok()
        );

        // Real theme/background jump (dark -> light page, L1 >= 24) DOES invalidate other variants!
        let theme_drifted = pool.check_content_drift_and_bump_epoch(
            WindowId(7),
            1354,
            1736,
            sdr(168),
            0xCAFE,
            Some([245, 245, 248, 255]),
            3.2,
        );
        assert!(theme_drifted);
        assert_eq!(
            pool.lookup_detailed(
                WindowId(7),
                2729,
                1736,
                sdr(168),
                Duration::from_secs(60),
                0xCAFE,
                t0
            )
            .err(),
            Some(CacheMissReason::StaleUserContent)
        );
    }

    #[test]
    fn cross_size_density_shift_invalidates_other_variants() {
        let t0 = Instant::now();
        let mut pool = TexturePoolCore::new(TexturePoolConfig {
            max_surfaces: 4,
            max_bytes: 64 * 1024 * 1024,
            max_variants_per_window: 4,
            ttl: Duration::from_secs(60),
        });
        let dark_bg = [18, 14, 20, 255];

        let mut full = mk_meta(9, 2729, 1736, 168, 1, TextureValidity::Valid, t0, 100);
        full.title_hash = 0xBEEF;
        full.dominant_bg_bgra = Some(dark_bg);
        full.baseline_edge_density = 1.4;
        assert!(pool.insert_validated(full, Rc::new("full"), |p| Rc::strong_count(p) == 1));

        // A large structural change at a new size is still evidence that the window content
        // changed, so older size variants must be marked stale before the new capture is cached.
        assert!(pool.check_content_drift_and_bump_epoch(
            WindowId(9),
            1354,
            1736,
            sdr(168),
            0xBEEF,
            Some(dark_bg),
            4.8,
        ));
        assert_eq!(
            pool.lookup_detailed(
                WindowId(9),
                2729,
                1736,
                sdr(168),
                Duration::from_secs(60),
                0xBEEF,
                t0,
            )
            .err(),
            Some(CacheMissReason::StaleUserContent)
        );
    }

    #[test]
    fn rejects_over_budget_and_pinned_cap_admission_without_evicting_existing_entries() {
        let t0 = Instant::now();
        let mut pool = TexturePoolCore::new(TexturePoolConfig {
            max_surfaces: 2,
            max_bytes: 16 * 1024 * 1024,
            max_variants_per_window: 1,
            ttl: Duration::from_secs(60),
        });
        // Seed one valid 4 MiB entry (1024x1024 BGRA).
        let small = mk_meta(1, 1024, 1024, 96, 1, TextureValidity::Valid, t0, 100);
        assert!(pool.insert_validated(small, "small", |_| true));
        assert_eq!(pool.stats().active_entries, 1);

        // Oversized 3840x2160 (~31.6 MiB > 16 MiB budget) MUST be rejected WITHOUT evicting `small`.
        let huge = mk_meta(2, 3840, 2160, 96, 2, TextureValidity::Valid, t0, 200);
        assert!(!pool.insert_validated(huge, "huge", |_| true));
        assert_eq!(pool.stats().active_entries, 1);
        assert_eq!(pool.stats().evictions, 0);
        assert!(
            pool.lookup(
                WindowId(1),
                1024,
                1024,
                sdr(96),
                Duration::from_secs(60),
                t0
            )
            .is_some()
        );

        // When all existing slots for a window are actively displayed (`can_evict = false`),
        // a new variant exceeding `max_variants_per_window` MUST be rejected cleanly.
        let other_variant = mk_meta(1, 800, 600, 96, 3, TextureValidity::Valid, t0, 300);
        assert!(!pool.insert_validated(other_variant, "pinned-block", |_| false));
        assert_eq!(pool.stats().active_entries, 1);

        // Reconfiguring to a lower `max_variants_per_window` MUST trim excess evictable variants.
        let mut pool2 = TexturePoolCore::new(TexturePoolConfig {
            max_surfaces: 10,
            max_bytes: 160 * 1024 * 1024,
            max_variants_per_window: 6,
            ttl: Duration::from_secs(60),
        });
        for (i, w) in [600u32, 700, 800, 900].into_iter().enumerate() {
            assert!(pool2.insert_validated(
                mk_meta(
                    9,
                    w,
                    600,
                    96,
                    i as u64 + 1,
                    TextureValidity::Valid,
                    t0 + Duration::from_millis(i as u64),
                    1000 + i as i64,
                ),
                w,
                |_| true,
            ));
        }
        assert_eq!(pool2.stats().active_entries, 4);
        pool2.reconfigure(
            TexturePoolConfig {
                max_surfaces: 10,
                max_bytes: 160 * 1024 * 1024,
                max_variants_per_window: 1,
                ttl: Duration::from_secs(60),
            },
            |_| true,
        );
        assert_eq!(pool2.stats().active_entries, 1);
        assert!(
            pool2
                .lookup(WindowId(9), 900, 600, sdr(96), Duration::from_secs(60), t0)
                .is_some()
        );
    }

    #[test]
    fn reconfigure_keeps_exact_variant_cap_but_reserves_a_global_slot() {
        let now = Instant::now();
        let mut pool = TexturePoolCore::default();
        for (i, width) in [32, 64].into_iter().enumerate() {
            let meta = mk_meta(
                1,
                width,
                32,
                96,
                1,
                TextureValidity::Valid,
                now + Duration::from_millis(i as u64),
                i as i64,
            );
            assert!(pool.insert_validated(meta, width, |_| true));
        }
        let config = TexturePoolConfig {
            max_variants_per_window: 2,
            ..Default::default()
        };
        pool.reconfigure(config, |_| true);
        assert_eq!(pool.stats().active_entries, 2);
        assert_eq!(pool.stats().evictions, 0);

        pool.reconfigure(
            TexturePoolConfig {
                max_surfaces: 2,
                ..config
            },
            |_| true,
        );
        assert_eq!(pool.stats().active_entries, 1);
        assert_eq!(pool.stats().total_bytes, 64 * 32 * 4);
        assert_eq!(pool.stats().evictions, 1);
        assert_eq!(pool.last_evict_reason(), Some(CacheEvictReason::SurfaceCap));
    }

    #[cfg(windows)]
    fn upload_fixture() -> (
        crate::render::d3d11::D3d11Context,
        windows::Win32::Graphics::DirectComposition::IDCompositionDesktopDevice,
        windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ) {
        use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};
        use windows::Win32::Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        use windows::core::Interface;

        let gpu = crate::render::d3d11::D3d11Context::new().expect("D3D11 device");
        let dxgi: IDXGIDevice = gpu.device().cast().expect("IDXGIDevice");
        let dcomp: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(&dxgi) }.expect("DComp device");
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 64,
            Height: 64,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.expect("tex");
        let tex = tex.unwrap();
        (gpu, dcomp, tex)
    }

    #[cfg(windows)]
    #[test]
    fn cache_only_admission_checks_format_dimensions_and_enabled_state() {
        let mut pool = GpuTexturePool::new(TexturePoolConfig {
            max_bytes: 1024 * 1024,
            ..Default::default()
        });
        let window = WindowId(1);
        let hdr = SnapshotScale {
            hdr_white_level: std::num::NonZeroU32::new(2500),
            ..sdr(96)
        };
        assert!(pool.can_admit_cache_only(window, 512, 512, sdr(96)));
        assert!(pool.can_admit_cache_only(window, 512, 256, hdr));
        assert!(!pool.can_admit_cache_only(window, 512, 512, hdr));
        assert!(!pool.can_admit_cache_only(window, u32::MAX, u32::MAX, hdr));
        assert!(!pool.can_admit_cache_only(window, 0, 512, sdr(96)));
        assert!(!pool.can_admit_cache_only(window, 512, 0, sdr(96)));
        pool.set_cache_enabled(false);
        assert!(!pool.can_admit_cache_only(window, 64, 64, sdr(96)));
    }

    #[cfg(windows)]
    #[test]
    fn pinned_window_passes_global_preflight_and_rejected_upload_remains_presentable() {
        let (gpu, dcomp, tex) = upload_fixture();
        let window = WindowId(1);
        let mut pool = GpuTexturePool::new(TexturePoolConfig {
            max_variants_per_window: 1,
            ..Default::default()
        });
        let upload = |pool: &mut GpuTexturePool, width| {
            let rect = Rect::new(0, 0, width, 64);
            pool.upload_validated(
                &gpu,
                &dcomp,
                window,
                1,
                100,
                0,
                sdr(96),
                rect,
                rect,
                &tex,
                width as u32,
                64,
                100,
                1,
                None,
                None,
                None,
                None,
                0,
                0,
            )
            .unwrap()
        };
        let pinned = upload(&mut pool, 64);
        let before = pool.stats();
        assert!(pool.can_admit_cache_only(window, 32, 64, sdr(96)));
        let active = upload(&mut pool, 32);
        assert_eq!(pool.stats(), before);
        assert_eq!(Rc::strong_count(&active), 1);
        let visual = unsafe { dcomp.CreateVisual() }.unwrap();
        unsafe { visual.SetContent(active.as_ref()) }.unwrap();
        let (_, cached) = pool
            .lookup(window, 64, 64, sdr(96), DESTINATION_CACHE_MAX_AGE)
            .unwrap();
        assert!(Rc::ptr_eq(&cached, &pinned));
        assert!(!Rc::ptr_eq(&active, &cached));
    }

    #[cfg(windows)]
    #[test]
    fn stale_upload_leaves_free_surface_untouched_until_expire() {
        let (gpu, dcomp, tex) = upload_fixture();
        let rect = Rect::new(0, 0, 64, 64);
        let mut pool = GpuTexturePool::default();
        let window = WindowId(1);
        let upload = |pool: &mut GpuTexturePool| {
            pool.upload_validated(
                &gpu,
                &dcomp,
                window,
                1,
                100,
                0,
                sdr(96),
                rect,
                rect,
                &tex,
                64,
                64,
                100,
                1,
                None,
                None,
                None,
                None,
                0,
                0,
            )
        };
        let first = upload(&mut pool).unwrap();
        let weak = Rc::downgrade(&first);
        drop(first);
        assert_eq!(pool.remove_window(window), 1);
        assert_eq!(weak.strong_count(), 1);
        pool.advance_generation(window, 2);
        assert!(upload(&mut pool).is_err());
        assert_eq!(pool.stats().rejected_stale_gen, 1);
        assert_eq!(weak.strong_count(), 1);
        pool.expire();
        assert_eq!(weak.strong_count(), 1);
        pool.trim_idle();
        assert_eq!(weak.strong_count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn reused_surface_replaces_stale_density_on_measured_zero_but_preserves_unmeasured() {
        let (gpu, dcomp, tex) = upload_fixture();
        let rect = Rect::new(0, 0, 64, 64);

        let mut pool = GpuTexturePool::new(TexturePoolConfig::default());
        let first = pool
            .upload_validated(
                &gpu,
                &dcomp,
                WindowId(1),
                1,
                100,
                0,
                sdr(96),
                rect,
                rect,
                &tex,
                64,
                64,
                100,
                1,
                None,
                None,
                Some(3.5),
                Some((1 << 8, 0)),
                11,
                22,
            )
            .expect("first upload");
        drop(first);

        // Unmeasured input (None) must preserve the existing baseline and seam mask.
        let keep = pool
            .upload_validated(
                &gpu,
                &dcomp,
                WindowId(1),
                1,
                100,
                0,
                sdr(96),
                rect,
                rect,
                &tex,
                64,
                64,
                200,
                2,
                None,
                None,
                None,
                None,
                12,
                22,
            )
            .expect("unmeasured overwrite");
        drop(keep);
        let (meta_keep, surf_keep) = pool
            .lookup_detailed(WindowId(1), 64, 64, sdr(96), Duration::from_secs(60), 22)
            .expect("lookup after None");
        assert_eq!(meta_keep.baseline_edge_density, 3.5);
        assert_eq!(meta_keep.dark_band_mask, (1 << 8, 0));
        drop(surf_keep);

        // Measured zero (Some(0.0)) and cleared mask must replace stale metadata.
        let zeroed = pool
            .upload_validated(
                &gpu,
                &dcomp,
                WindowId(1),
                1,
                100,
                0,
                sdr(96),
                rect,
                rect,
                &tex,
                64,
                64,
                300,
                3,
                None,
                None,
                Some(0.0),
                Some((0, 0)),
                13,
                22,
            )
            .expect("measured zero overwrite");
        drop(zeroed);
        let (meta_zero, _) = pool
            .lookup_detailed(WindowId(1), 64, 64, sdr(96), Duration::from_secs(60), 22)
            .expect("lookup after Some(0.0)");
        assert_eq!(meta_zero.baseline_edge_density, 0.0);
        assert_eq!(meta_zero.dark_band_mask, (0, 0));
    }
}

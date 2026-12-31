//! Persistent per-window GPU texture pool and resource lifetime manager.
//!
//! Enforces strict GPU texture ownership invariants:
//! - Immutable. A newer picture of the same size takes the place of the old one.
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
///
/// An old picture still has the right layout for its size, see [`TexturePoolCore::lookup_layout`].
pub const DEFAULT_POOL_TTL: Duration = Duration::from_secs(1800);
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

impl TexturePoolConfig {
    fn normalized(self) -> Self {
        Self {
            max_surfaces: self.max_surfaces.max(2),
            max_bytes: self.max_bytes.max(1024 * 1024),
            max_variants_per_window: self.max_variants_per_window.max(1),
            ttl: self.ttl,
        }
    }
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
    pub replacements: u64,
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
    is_opaque: bool,
    page_alpha: u8,
    variants: Vec<WindowSlot<T>>,
    /// Sizes whose picture had to go, newest last. Only the diagnostics want to know.
    lost: Vec<((u32, u32), CacheEvictReason)>,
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
            is_opaque: false,
            page_alpha: u8::MAX,
            variants: Vec::new(),
            lost: Vec::new(),
        }
    }
}

fn note_lost(
    lost: &mut Vec<((u32, u32), CacheEvictReason)>,
    meta: &GpuTextureMeta,
    reason: CacheEvictReason,
) {
    const MOST: usize = 8;
    let size = (meta.content_width, meta.content_height);
    lost.retain(|(other, _)| *other != size);
    if lost.len() >= MOST {
        lost.remove(0);
    }
    lost.push((size, reason));
}

impl<T> WindowPoolState<T> {
    fn trim_variants(
        &mut self,
        limit: usize,
        can_evict: &impl Fn(&T) -> bool,
        stats: &mut TexturePoolStats,
        last_evict_reason: &mut Option<CacheEvictReason>,
    ) {
        while self.variants.len() > limit {
            let victim = self
                .variants
                .iter()
                .enumerate()
                .filter(|(_, slot)| can_evict(&slot.payload))
                .min_by_key(|(_, slot)| slot.meta.last_used);
            let Some((idx, _)) = victim else { break };
            let removed = self.variants.remove(idx);
            stats.record_eviction(removed.meta.byte_size);
            note_lost(&mut self.lost, &removed.meta, CacheEvictReason::VariantCap);
            *last_evict_reason = Some(CacheEvictReason::VariantCap);
        }
    }

    fn update_appearance(
        &mut self,
        dominant_bg: Option<[u8; 4]>,
        edge_bands: Option<SafeEdgeBands>,
        edge_density: f32,
    ) {
        if dominant_bg.is_some() {
            self.dominant_bg_bgra = dominant_bg;
        }
        if edge_bands.is_some() {
            self.edge_bands = edge_bands;
        }
        if edge_density > 0.0 {
            self.baseline_edge_density = if self.baseline_edge_density == 0.0 {
                edge_density
            } else {
                self.baseline_edge_density * 0.7 + edge_density * 0.3
            };
        }
    }
}

impl TexturePoolStats {
    fn remove_entry(&mut self, bytes: usize) {
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
        self.active_entries = self.active_entries.saturating_sub(1);
    }

    fn record_eviction(&mut self, bytes: usize) {
        self.remove_entry(bytes);
        self.evictions = self.evictions.saturating_add(1);
    }
}

/// Platform-independent per-window GPU texture pool core (deterministically unit-tested).
pub struct TexturePoolCore<T> {
    config: TexturePoolConfig,
    windows: HashMap<WindowId, WindowPoolState<T>>,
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
            config: config.normalized(),
            windows: HashMap::with_capacity(16),
            rank_clock: 0,
            stats: TexturePoolStats::default(),
            last_evict_reason: None,
        }
    }

    pub fn reconfigure(&mut self, config: TexturePoolConfig, can_evict: impl Fn(&T) -> bool) {
        self.config = config.normalized();
        for st in self.windows.values_mut() {
            st.trim_variants(
                self.config.max_variants_per_window,
                &can_evict,
                &mut self.stats,
                &mut self.last_evict_reason,
            );
            st.last_known_good_idx = newest_valid_index(&st.variants);
        }
        self.evict_to_budget(0, &can_evict);
    }

    pub fn stats(&self) -> TexturePoolStats {
        self.stats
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

    pub fn is_opaque(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|st| st.is_opaque)
    }

    pub fn page_alpha(&self, window: WindowId) -> u8 {
        self.windows
            .get(&window)
            .map_or(u8::MAX, |st| st.page_alpha)
    }

    pub fn note_opaque(&mut self, window: WindowId, is_opaque: bool, page_alpha: u8) {
        let st = self.windows.entry(window).or_default();
        (st.is_opaque, st.page_alpha) = (is_opaque, page_alpha);
    }

    /// Releases all GPU resources (e.g. on D3D11 device loss or display hotplug).
    pub fn clear(&mut self) {
        self.windows.clear();
        self.stats.active_entries = 0;
        self.stats.total_bytes = 0;
    }

    /// Removes all cached GPU textures belonging to a closed or minimized window.
    pub fn remove_window(&mut self, window: WindowId) -> usize {
        self.take_variants(window).len()
    }

    fn take_variants(&mut self, window: WindowId) -> Vec<WindowSlot<T>> {
        let Some(removed) = self.windows.remove(&window) else {
            return Vec::new();
        };
        for slot in &removed.variants {
            self.stats.remove_entry(slot.meta.byte_size);
        }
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
                    self.stats.record_eviction(slot.meta.byte_size);
                    note_lost(&mut st.lost, &slot.meta, CacheEvictReason::ExpiredTtl);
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
            st.content_epoch != 0
                || !st.variants.is_empty()
                || !st.lost.is_empty()
                || st.dominant_bg_bgra.is_some()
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

    /// Looks up the freshest valid texture matching `(window, width, height, scale)` regardless
    /// of age or content epoch. Used strictly as a fallback when a closing HWND is already
    /// destroyed and live DWM freeze is impossible.
    pub fn lookup_latest_for_close(
        &mut self,
        window: WindowId,
        width: i32,
        height: i32,
        scale: SnapshotScale,
    ) -> Option<(&GpuTextureMeta, &T)> {
        let st = self.windows.get_mut(&window)?;
        let mut best_idx: Option<usize> = None;
        let mut best_key: Option<(i64, Instant)> = None;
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
            if !size_ok
                || slot.meta.scale.dpi_x != scale.dpi_x
                || slot.meta.scale.hdr_white_level != scale.hdr_white_level
            {
                continue;
            }
            let key = (slot.meta.captured_qpc_100ns, slot.meta.captured_at);
            if best_key.is_none_or(|prev| key > prev) {
                best_idx = Some(i);
                best_key = Some(key);
            }
        }
        let idx = best_idx?;
        let slot = &st.variants[idx];
        Some((&slot.meta, &slot.payload))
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

    /// The window was just seen to look like its newest picture of this size. One from
    /// before the user worked in the app stays old, because a few words can differ.
    pub fn confirm(
        &mut self,
        window: WindowId,
        (width, height): (i32, i32),
        scale: SnapshotScale,
        title_hash: u64,
        now: Instant,
    ) {
        let Some(st) = self.windows.get_mut(&window) else {
            return;
        };
        let epoch = st.content_epoch;
        let newest = st
            .variants
            .iter_mut()
            .filter(|slot| {
                slot.meta.validity == TextureValidity::Valid
                    && slot.meta.title_hash == title_hash
                    && slot.meta.matches_size_and_scale(width, height, scale)
            })
            .max_by_key(|slot| slot.meta.captured_at);
        if let Some(slot) = newest.filter(|slot| slot.meta.content_epoch >= epoch) {
            slot.meta.captured_at = now;
        }
    }

    /// The newest picture of `window` at this size and scale under the same title,
    /// even if the user has worked in the app since. The layout is right and some
    /// content may be out of date, so show it only until the app has painted.
    pub fn lookup_layout(
        &mut self,
        window: WindowId,
        (width, height): (i32, i32),
        scale: SnapshotScale,
        title_hash: u64,
        now: Instant,
    ) -> Option<(&GpuTextureMeta, &T)> {
        let fits = |m: &GpuTextureMeta| m.matches_size_and_scale(width, height, scale);
        self.newest(window, title_hash, now, fits)
    }

    /// Why [`Self::lookup_layout`] has found nothing.
    pub fn why_unknown(
        &self,
        window: WindowId,
        (width, height): (i32, i32),
        scale: SnapshotScale,
    ) -> &'static str {
        let Some(st) = self.windows.get(&window) else {
            return "NeverSeen";
        };
        let fits = |m: &GpuTextureMeta| m.matches_size_and_scale(width, height, scale);
        if st.variants.iter().any(|slot| fits(&slot.meta)) {
            return "OtherTitle";
        }
        let near = |a: u32, b: i32| (a as i32).abs_diff(b) <= POOL_SIZE_TOLERANCE_PX as u32;
        let mut lost = st.lost.iter().rev();
        lost.find(|((w, h), _)| near(*w, width) && near(*h, height))
            .map_or("NewSize", |(_, reason)| reason.as_str())
    }

    /// The newest picture of `window` at any size, for a window that has resized
    /// since anyone saw it.
    pub fn latest_layout(
        &mut self,
        window: WindowId,
        scale: SnapshotScale,
        title_hash: u64,
        now: Instant,
    ) -> Option<(&GpuTextureMeta, &T)> {
        self.newest(window, title_hash, now, |m| m.scale == scale)
    }

    fn newest(
        &mut self,
        window: WindowId,
        title_hash: u64,
        now: Instant,
        fits: impl Fn(&GpuTextureMeta) -> bool,
    ) -> Option<(&GpuTextureMeta, &T)> {
        if title_hash == 0 {
            return None;
        }
        let st = self.windows.get_mut(&window)?;
        let slot = st
            .variants
            .iter_mut()
            .filter(|slot| {
                slot.meta.validity == TextureValidity::Valid
                    && slot.meta.title_hash == title_hash
                    && fits(&slot.meta)
            })
            .max_by_key(|slot| slot.meta.captured_at)?;
        slot.meta.last_used = now;
        Some((&slot.meta, &slot.payload))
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

    /// Finds the entry of a window for exactly this size and scale whose picture can go
    /// (`can_replace == true`), so that a newer one takes its place.
    pub fn find_replaceable_mut(
        &mut self,
        window: WindowId,
        (width, height): (u32, u32),
        scale: SnapshotScale,
        generation: u64,
        can_replace: impl Fn(&GpuTextureMeta, &T) -> bool,
    ) -> Option<(&mut GpuTextureMeta, &mut T)> {
        let st = self.windows.get_mut(&window)?;
        if generation < st.min_generation {
            self.stats.rejected_stale_gen = self.stats.rejected_stale_gen.saturating_add(1);
            return None;
        }
        let idx = st.variants.iter().position(|slot| {
            slot.meta.matches_exact_surface(width, height, scale)
                && can_replace(&slot.meta, &slot.payload)
        })?;
        self.stats.replacements = self.stats.replacements.saturating_add(1);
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

        let min_gen = self.min_generation(meta.window);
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
        if !self.fits_global_budget(meta.byte_size, &can_evict) {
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
            self.stats.remove_entry(removed.meta.byte_size);
        }

        // Reserve one variant for the pending insert. Reconfiguration uses the full cap.
        if let Some(st) = self.windows.get_mut(&meta.window) {
            st.trim_variants(
                self.config.max_variants_per_window - 1,
                &can_evict,
                &mut self.stats,
                &mut self.last_evict_reason,
            );
        }

        // Enforce global entry & VRAM byte budget via priority-aware LRU eviction.
        self.evict_to_budget(meta.byte_size, &can_evict);

        self.rank_clock = self.rank_clock.wrapping_add(1);
        let st = self.windows.entry(meta.window).or_default();
        st.interaction_rank = self.rank_clock;
        st.update_appearance(
            meta.dominant_bg_bgra,
            meta.edge_bands,
            meta.baseline_edge_density,
        );
        let byte_size = meta.byte_size;
        let mut meta = meta;
        meta.content_epoch = st.content_epoch;
        st.variants.push(WindowSlot { meta, payload });
        st.last_known_good_idx = newest_valid_index(&st.variants);
        self.stats.total_bytes = self.stats.total_bytes.saturating_add(byte_size);
        self.stats.active_entries = self.stats.active_entries.saturating_add(1);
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
        self.windows.entry(window).or_default().update_appearance(
            dominant_bg,
            edge_bands,
            edge_density,
        );
    }

    // Cache-only uploads check global headroom. The per-window cap is checked
    // only at insertion, after trying to reuse an exact surface.
    fn fits_global_budget(&self, bytes: usize, can_evict: &impl Fn(&T) -> bool) -> bool {
        let mut pinned_bytes = 0usize;
        let mut pinned_count = 0usize;
        for st in self.windows.values() {
            for slot in &st.variants {
                if !can_evict(&slot.payload) {
                    pinned_bytes = pinned_bytes.saturating_add(slot.meta.byte_size);
                    pinned_count += 1;
                }
            }
        }
        pinned_bytes.saturating_add(bytes) <= self.config.max_bytes
            && pinned_count < self.config.max_surfaces
    }

    fn evict_to_budget(&mut self, incoming_bytes: usize, can_evict: &impl Fn(&T) -> bool) {
        while self.stats.active_entries > 0
            && (self.stats.active_entries >= self.config.max_surfaces
                || self.stats.total_bytes.saturating_add(incoming_bytes) > self.config.max_bytes)
        {
            let reason = if self.stats.active_entries >= self.config.max_surfaces {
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
                self.stats.record_eviction(removed.meta.byte_size);
                note_lost(&mut st.lost, &removed.meta, reason);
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
mod stock;
#[cfg(windows)]
mod upload;
#[cfg(windows)]
pub(crate) use stock::Memory;
#[cfg(windows)]
pub(crate) use upload::bytes_per_pixel;
#[cfg(windows)]
pub use upload::{GpuSnapshotHandle, GpuTexturePool, Upload};

#[cfg(test)]
mod tests;

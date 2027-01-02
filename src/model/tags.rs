use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::*;

/// Non-empty 10-bit tag bitmask (bit 0 = tag 1 .. bit 9 = tag 10).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize)]
#[serde(transparent)]
pub struct TagMask(u16);

impl<'de> Deserialize<'de> for TagMask {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u16::deserialize(deserializer)?;
        if raw == 0 || (raw & !Self::ALL_BITS) != 0 {
            return Err(serde::de::Error::custom(format!(
                "invalid tag bitmask {raw}: must be non-empty and within tags 1..={}",
                Self::MAX_TAGS
            )));
        }
        Ok(Self(raw))
    }
}

impl TagMask {
    pub const MAX_TAGS: u8 = MAX_LOCAL_WORKSPACES as u8;
    const ALL_BITS: u16 = (1u16 << MAX_LOCAL_WORKSPACES) - 1;

    /// Returns a bitmask with only `tag` (`1..=10`) set, or `None` if out of range.
    pub const fn single(tag: u8) -> Option<Self> {
        if tag >= 1 && tag <= Self::MAX_TAGS {
            Some(Self(1u16 << (tag - 1)))
        } else {
            None
        }
    }

    /// Returns a bitmask from raw bits (masked to 10 bits), or `None` if empty.
    pub const fn from_bits(bits: u16) -> Option<Self> {
        let masked = bits & Self::ALL_BITS;
        if masked == 0 {
            None
        } else {
            Some(Self(masked))
        }
    }

    /// Builds a bitmask from 1-based tag numbers (`1..=10`). Returns `None` if empty or invalid.
    pub fn from_tags(tags: &[u8]) -> Option<Self> {
        if tags.is_empty() {
            return None;
        }
        let mut bits = 0u16;
        for &tag in tags {
            if !(1..=Self::MAX_TAGS).contains(&tag) {
                return None;
            }
            bits |= 1u16 << (tag - 1);
        }
        Self::from_bits(bits)
    }

    /// Returns a bitmask containing tags `1..=count` (clamped to `1..=10`).
    pub const fn all(count: usize) -> Self {
        let clamped = if count == 0 {
            1
        } else if count > MAX_LOCAL_WORKSPACES {
            MAX_LOCAL_WORKSPACES
        } else {
            count
        };
        Self(((1u32 << clamped) - 1) as u16)
    }

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn contains(self, tag: u8) -> bool {
        if tag >= 1 && tag <= Self::MAX_TAGS {
            (self.0 & (1u16 << (tag - 1))) != 0
        } else {
            false
        }
    }

    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    pub const fn is_single(self) -> bool {
        self.0.count_ones() == 1
    }

    /// Lowest 1-based tag number present in this mask (`1..=10`).
    pub const fn first_tag(self) -> u8 {
        (self.0.trailing_zeros() as u8) + 1
    }

    /// Highest 1-based tag number present in this mask (`1..=10`).
    pub const fn highest_tag(self) -> u8 {
        (16 - self.0.leading_zeros()) as u8
    }

    /// Returns a mask with `tag` added (if in `1..=10`).
    pub const fn with(self, tag: u8) -> Self {
        if tag >= 1 && tag <= Self::MAX_TAGS {
            Self(self.0 | (1u16 << (tag - 1)))
        } else {
            self
        }
    }

    /// Toggles `tag` in the mask, refusing to clear the last remaining bit (dwm/MangoWM invariant).
    pub const fn toggle_non_empty(self, tag: u8) -> Self {
        if tag < 1 || tag > Self::MAX_TAGS {
            return self;
        }
        let bit = 1u16 << (tag - 1);
        let next = self.0 ^ bit;
        if next == 0 { self } else { Self(next) }
    }

    /// Restricts this mask to `1..=count`, falling back to tag 1 if no bits remain.
    pub const fn clamp_to_count(self, count: usize) -> Self {
        let allowed = Self::all(count).0;
        let next = self.0 & allowed;
        if next == 0 { Self(1) } else { Self(next) }
    }

    /// Iterates over all 1-based tags set in this mask in ascending order.
    pub fn iter(self) -> impl Iterator<Item = u8> {
        (1..=Self::MAX_TAGS).filter(move |&t| self.contains(t))
    }

    /// Converts this mask into a sorted list of 1-based tag numbers.
    pub fn to_vec(self) -> Vec<u8> {
        self.iter().collect()
    }
}

/// Serde adapter serializing/deserializing `TagMask` as a non-empty TOML/JSON array of 1-based tag numbers.
pub mod tag_mask_list {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::TagMask;

    pub fn serialize<S: Serializer>(mask: &TagMask, serializer: S) -> Result<S::Ok, S::Error> {
        mask.to_vec().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TagMask, D::Error> {
        let raw = Vec::<u8>::deserialize(deserializer)?;
        TagMask::from_tags(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "tags must be a non-empty array of tag numbers in 1..={}",
                TagMask::MAX_TAGS
            ))
        })
    }
}

/// Per-monitor dwm/MangoWM tag bitmask state, active only when `LayoutStyle::Tags` is enabled.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TagMonitorState {
    pub view_mask: TagMask,
    pub prev_view_mask: TagMask,
    #[serde(default = "default_primary_tag")]
    pub prev_primary_tag: u8,
    pub primary_tag: u8,
    #[serde(default)]
    pub window_tags: HashMap<WindowId, TagMask>,
    #[serde(default)]
    pub focused_per_view: HashMap<TagMask, WindowId>,
    /// While `view_mask` spans 2+ tags, holds the untouched per-tag `AuthoritativeWorkspace`
    /// of `primary_tag` while `mon.workspaces[primary_tag - 1]` hosts the live combined view.
    #[serde(skip)]
    pub saved_primary: Option<(usize, AuthoritativeWorkspace)>,
}

const fn default_primary_tag() -> u8 {
    1
}

impl TagMonitorState {
    pub(super) fn single(tag: u8, recent: Option<u8>) -> Self {
        let primary_tag = tag.clamp(1, TagMask::MAX_TAGS);
        let view_mask = TagMask::single(primary_tag).expect("clamped tag");
        let prev_primary_tag = recent
            .filter(|&r| (1..=TagMask::MAX_TAGS).contains(&r))
            .unwrap_or(primary_tag);
        let prev_view_mask = TagMask::single(prev_primary_tag).unwrap_or(view_mask);
        Self {
            view_mask,
            prev_view_mask,
            prev_primary_tag,
            primary_tag,
            window_tags: HashMap::new(),
            focused_per_view: HashMap::new(),
            saved_primary: None,
        }
    }

    pub(super) fn canonical_ws<'a>(
        &'a self,
        workspaces: &'a [AuthoritativeWorkspace],
        idx: usize,
    ) -> Option<&'a AuthoritativeWorkspace> {
        if let Some((saved_idx, ref saved_ws)) = self.saved_primary
            && saved_idx == idx
        {
            return Some(saved_ws);
        }
        workspaces.get(idx)
    }

    pub(super) fn canonical_ws_mut<'a>(
        &'a mut self,
        workspaces: &'a mut [AuthoritativeWorkspace],
        idx: usize,
    ) -> Option<&'a mut AuthoritativeWorkspace> {
        if let Some((saved_idx, ref mut saved_ws)) = self.saved_primary
            && saved_idx == idx
        {
            return Some(saved_ws);
        }
        workspaces.get_mut(idx)
    }

    pub(super) fn forget_window(&mut self, id: WindowId) {
        self.window_tags.remove(&id);
        self.focused_per_view.retain(|_, &mut w| w != id);
        if let Some((_, ref mut saved_ws)) = self.saved_primary {
            saved_ws.remove_tiled(id);
            saved_ws.floating.retain(|&w| w != id);
            saved_ws.forget_fullscreen(id);
            saved_ws.recent_focus.retain(|&w| w != id);
            saved_ws.ensure_focus();
        }
    }

    /// Snapshot safe for `Session` serialization (no duplicate `saved_primary` payload).
    pub(super) fn snapshot_for_session(&self, live_focus: Option<WindowId>) -> Self {
        let mut focused_per_view = self.focused_per_view.clone();
        if let Some(fw) = live_focus {
            focused_per_view.insert(self.view_mask, fw);
        }
        Self {
            view_mask: self.view_mask,
            prev_view_mask: self.prev_view_mask,
            prev_primary_tag: self.prev_primary_tag,
            primary_tag: self.primary_tag,
            window_tags: self.window_tags.clone(),
            focused_per_view,
            saved_primary: None,
        }
    }
}

impl AuthoritativeMonitor {
    pub(super) fn is_tag_mode(&self) -> bool {
        self.tag_state.is_some()
    }

    /// Canonical per-tag workspace (returns `saved_primary` for the primary tag while a multi-tag
    /// view is materialized in `workspaces[active_workspace]`).
    pub(super) fn canonical_workspace(&self, ws_idx: usize) -> Option<&AuthoritativeWorkspace> {
        if let Some(ref ts) = self.tag_state {
            ts.canonical_ws(&self.workspaces, ws_idx)
        } else {
            self.workspaces.get(ws_idx)
        }
    }

    /// Canonical per-tag workspaces suitable for `Session::capture`.
    pub(super) fn canonical_workspaces_for_session(&self) -> Vec<AuthoritativeWorkspace> {
        let mut out = self.workspaces.clone();
        if let Some(ref ts) = self.tag_state
            && let Some((saved_idx, ref saved_ws)) = ts.saved_primary
            && saved_idx < out.len()
        {
            out[saved_idx] = saved_ws.clone();
        }
        out
    }
}

impl WorkspaceModel {
    /// Whether `monitor` is currently operating in dwm/MangoWM tag mode (`style = "tags"`).
    pub fn is_tag_mode(&self, monitor: usize) -> bool {
        self.monitors
            .get(monitor)
            .is_some_and(AuthoritativeMonitor::is_tag_mode)
    }

    /// Active tag view bitmask on `monitor`, or `None` when not in tag mode.
    pub fn tag_view_mask(&self, monitor: usize) -> Option<TagMask> {
        self.monitors
            .get(monitor)?
            .tag_state
            .as_ref()
            .map(|ts| ts.view_mask)
    }

    /// Primary tag (`1..=10`) on `monitor`, or `None` when not in tag mode.
    pub fn primary_tag(&self, monitor: usize) -> Option<u8> {
        self.monitors
            .get(monitor)?
            .tag_state
            .as_ref()
            .map(|ts| ts.primary_tag)
    }

    /// Previous tag view bitmask and primary tag on `monitor`, or `None` when not in tag mode.
    pub fn prev_tag_view(&self, monitor: usize) -> Option<(TagMask, u8)> {
        self.monitors
            .get(monitor)?
            .tag_state
            .as_ref()
            .map(|ts| (ts.prev_view_mask, ts.prev_primary_tag))
    }

    /// Tag bitmask assigned to `window` (when its monitor is in tag mode).
    pub fn window_tags(&self, window: WindowId) -> Option<TagMask> {
        let managed = self.windows.get(&window)?;
        let ts = self.monitors.get(managed.monitor)?.tag_state.as_ref()?;
        if self.is_in_special_workspace(window) || self.is_stashed_scratchpad(window) {
            return None;
        }
        ts.window_tags
            .get(&window)
            .copied()
            .or_else(|| TagMask::single(managed.workspace))
    }

    /// Initializes `tag_state` on `monitor` when switching into `LayoutStyle::Tags`.
    pub(super) fn enter_tag_mode(&mut self, monitor: usize) {
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        let max_ws = mon.max_workspaces.max(1);
        if mon.tag_state.is_some() {
            // Clamp masks/tags if max_workspaces shrank and ensure all tags exist.
            let _ = self.monitors[monitor].ensure_workspace(max_ws as u8);
            let mut changed = false;
            let (view_mask, primary_tag) = {
                let ts = self.monitors[monitor].tag_state.as_mut().unwrap();
                let next_view = ts.view_mask.clamp_to_count(max_ws);
                if next_view != ts.view_mask {
                    ts.view_mask = next_view;
                    changed = true;
                }
                ts.prev_view_mask = ts.prev_view_mask.clamp_to_count(max_ws);
                if !ts.view_mask.contains(ts.primary_tag) {
                    ts.primary_tag = ts.view_mask.first_tag();
                    changed = true;
                }
                if !ts.prev_view_mask.contains(ts.prev_primary_tag) {
                    ts.prev_primary_tag = ts.prev_view_mask.first_tag();
                }
                for mask in ts.window_tags.values_mut() {
                    let clamped = mask.clamp_to_count(max_ws);
                    if clamped != *mask {
                        *mask = clamped;
                        changed = true;
                    }
                }
                (ts.view_mask, ts.primary_tag)
            };
            if changed {
                for tag in 1..=(max_ws as u8) {
                    self.reconcile_canonical_tag(monitor, tag, false);
                }
                let _ = self.apply_tag_view_inner(monitor, view_mask, primary_tag, false, false);
            }
            return;
        }
        let primary = (mon.active_workspace + 1) as u8;
        let recent = mon.recent;
        let mut ts = TagMonitorState::single(primary, recent);
        for w in self.windows.values() {
            if w.monitor == monitor
                && !self.is_in_special_workspace(w.id)
                && !self.is_stashed_scratchpad(w.id)
                && let Some(mask) = TagMask::single(w.workspace)
            {
                ts.window_tags.insert(w.id, mask);
            }
        }
        let _ = self.monitors[monitor].ensure_workspace(max_ws as u8);
        self.monitors[monitor].tag_state = Some(ts);
    }

    /// Leaves `LayoutStyle::Tags` on `monitor` cleanly, collapsing any multi-tag view and
    /// ensuring every window lives in exactly one workspace (`managed.workspace`) without duplicates.
    pub(super) fn leave_tag_mode(&mut self, monitor: usize) {
        let Some(mut ts) = self
            .monitors
            .get_mut(monitor)
            .and_then(|m| m.tag_state.take())
        else {
            return;
        };
        let active_idx = usize::from(ts.primary_tag.saturating_sub(1))
            .min(self.monitors[monitor].workspaces.len().saturating_sub(1));
        if let Some((saved_idx, mut saved_ws)) = ts.saved_primary.take()
            && saved_idx < self.monitors[monitor].workspaces.len()
        {
            let mode = self.monitors[monitor].default_mode_for(saved_idx);
            saved_ws.apply_default(mode);
            self.monitors[monitor].workspaces[saved_idx] = saved_ws;
        }
        self.monitors[monitor].active_workspace = active_idx;
        let active_ws_num = (active_idx + 1) as u8;

        // Assign each window on this monitor a single canonical workspace.
        let mut owned: HashMap<WindowId, usize> = HashMap::new();
        for w in self.windows.values_mut() {
            if w.monitor != monitor
                || self.scratchpad.is_in_special(w.id)
                || self.scratchpad.is_stashed(w.id)
            {
                continue;
            }
            let target_num = if w.mode.is_active_pin() {
                active_ws_num
            } else if let Some(&mask) = ts.window_tags.get(&w.id) {
                if mask.contains(active_ws_num) {
                    active_ws_num
                } else {
                    mask.first_tag()
                }
            } else {
                w.workspace
            };
            let target_idx = usize::from(target_num.saturating_sub(1))
                .min(self.monitors[monitor].workspaces.len().saturating_sub(1));
            w.workspace = (target_idx + 1) as u8;
            owned.insert(w.id, target_idx);
        }

        // Clean every workspace so each window exists only in its canonical workspace.
        let ws_count = self.monitors[monitor].workspaces.len();
        for ws_idx in 0..ws_count {
            let (usable, gap) = self.monitors[monitor].slot_area(ws_idx);
            let target_ids: Vec<WindowId> = owned
                .iter()
                .filter_map(|(&id, &idx)| (idx == ws_idx).then_some(id))
                .collect();
            self.reconcile_workspace_exact(monitor, ws_idx, &target_ids, usable, gap, false);
        }
    }

    /// Reconciles `mon.workspaces[ws_idx]` (or `saved_primary` when `use_saved_primary` is true)
    /// so its tiled/floating/fullscreen membership matches `desired_ids` and each window's current
    /// `WindowMode`, while preserving layout mode, ratios, column widths, dwindle splits, and order.
    fn reconcile_workspace_exact(
        &mut self,
        monitor: usize,
        ws_idx: usize,
        desired_ids: &[WindowId],
        usable: Rect,
        gap: i32,
        use_saved_primary: bool,
    ) {
        let desired_set: HashSet<WindowId> = desired_ids.iter().copied().collect();
        let windows = &self.windows;
        let mon = &mut self.monitors[monitor];
        let ws = if use_saved_primary {
            let Some(ref mut ts) = mon.tag_state else {
                return;
            };
            let Some(ws) = ts.canonical_ws_mut(&mut mon.workspaces, ws_idx) else {
                return;
            };
            ws
        } else {
            let Some(ws) = mon.workspaces.get_mut(ws_idx) else {
                return;
            };
            ws
        };

        let is_tiled_compat = |id: WindowId| {
            desired_set.contains(&id)
                && windows.get(&id).is_some_and(|w| {
                    matches!(
                        w.mode,
                        WindowMode::Tiling
                            | WindowMode::NativeFullscreen {
                                previous: NativeFullscreenPrevious::Tiling
                            }
                            | WindowMode::Fullscreen {
                                previous_was_floating: false,
                                ..
                            }
                    )
                })
        };
        let is_float_compat = |id: WindowId| {
            desired_set.contains(&id)
                && windows.get(&id).is_some_and(|w| {
                    matches!(
                        w.mode,
                        WindowMode::Floating { .. }
                            | WindowMode::NativeFullscreen {
                                previous: NativeFullscreenPrevious::Floating { .. }
                            }
                    )
                })
        };
        let is_fs_compat = |id: WindowId| {
            desired_set.contains(&id)
                && windows
                    .get(&id)
                    .is_some_and(|w| matches!(w.mode, WindowMode::Fullscreen { .. }))
        };

        // 1. Remove stale or mode-changed entries from tiled slots & stacks.
        let mut stale_tiled = Vec::new();
        for tile in &ws.equal_tiles {
            if !is_tiled_compat(tile.id) {
                stale_tiled.push(tile.id);
            }
        }
        for stack in &ws.stacks {
            for &id in stack {
                if !is_tiled_compat(id) && !stale_tiled.contains(&id) {
                    stale_tiled.push(id);
                }
            }
        }
        for id in stale_tiled {
            ws.remove_tiled(id);
        }

        // 2. Remove stale or mode-changed entries from floating & fullscreen.
        ws.floating.retain(|&id| is_float_compat(id));
        ws.above_fullscreen
            .retain(|&id| ws.floating.contains(&id) && is_float_compat(id));
        if let Some(fs_id) = ws.fullscreen
            && !is_fs_compat(fs_id)
        {
            ws.forget_fullscreen(fs_id);
        }
        ws.recent_focus.retain(|&id| desired_set.contains(&id));

        // 3. Insert any missing desired windows in deterministic WindowId order, preserving focus.
        let saved_focus = ws.focused_window;
        let mut missing: Vec<WindowId> = desired_ids.to_vec();
        missing.sort_by_key(|w| w.0);
        for id in missing {
            let Some(managed) = windows.get(&id) else {
                continue;
            };
            match managed.mode {
                WindowMode::Tiling
                | WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Tiling,
                } => {
                    if !ws.owns_slot(id) {
                        let _ = ws.insert_tiled_with_width(id, usable, gap, managed.tiled_width);
                    }
                }
                WindowMode::Floating { pinned, .. } => {
                    if !ws.floating.contains(&id) {
                        ws.push_float(id, pinned);
                    }
                }
                WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating { .. },
                } => {
                    if !ws.floating.contains(&id) {
                        ws.push_float(id, false);
                    }
                }
                WindowMode::Fullscreen {
                    previous_was_floating,
                    ..
                } => {
                    if !previous_was_floating && !ws.owns_slot(id) {
                        let _ = ws.insert_tiled_with_width(id, usable, gap, managed.tiled_width);
                    }
                    if ws.fullscreen.is_none() {
                        ws.fullscreen = Some(id);
                    }
                }
                WindowMode::Minimized { .. } => {}
            }
        }
        if ws.fullscreen.is_some() {
            for &id in &ws.floating {
                if windows.get(&id).is_some_and(|w| w.mode.is_active_pin())
                    && !ws.above_fullscreen.contains(&id)
                {
                    ws.above_fullscreen.push(id);
                }
            }
        }
        if let Some(prev) = saved_focus
            && (ws.owns_slot(prev) || ws.floating.contains(&prev) || ws.fullscreen == Some(prev))
        {
            ws.focused_window = Some(prev);
        }
        ws.ensure_focus();
    }

    /// Collects every non-minimized, non-stashed, non-special window belonging to canonical tag `tag`.
    fn canonical_tag_members(
        &self,
        monitor: usize,
        tag: u8,
        include_pinned: bool,
    ) -> Vec<WindowId> {
        let Some(ts) = self
            .monitors
            .get(monitor)
            .and_then(|m| m.tag_state.as_ref())
        else {
            return Vec::new();
        };
        let mut out: Vec<WindowId> = self
            .windows
            .values()
            .filter(|w| {
                w.monitor == monitor
                    && !self.is_in_special_workspace(w.id)
                    && !self.is_stashed_scratchpad(w.id)
                    && !self.is_swallowed(w.id)
                    && !matches!(w.mode, WindowMode::Minimized { .. })
                    && ((include_pinned && self.is_pinned(w.id))
                        || (!self.is_pinned(w.id)
                            && ts
                                .window_tags
                                .get(&w.id)
                                .is_some_and(|mask| mask.contains(tag))))
            })
            .map(|w| w.id)
            .collect();
        out.sort_by_key(|w| w.0);
        out
    }

    /// Reconciles canonical tag workspace `tag` (`1..=N`) on `monitor` against `self.windows`
    /// and `window_tags`, preserving the tag's own layout/weights/dwindle tree.
    pub(super) fn reconcile_canonical_tag(
        &mut self,
        monitor: usize,
        tag: u8,
        include_pinned: bool,
    ) {
        if !self.is_tag_mode(monitor) {
            return;
        }
        let Ok(ws_idx) = self.monitors[monitor].ensure_workspace(tag) else {
            return;
        };
        let (usable, gap) = self.monitors[monitor].slot_area(ws_idx);
        let desired = self.canonical_tag_members(monitor, tag, include_pinned);
        self.reconcile_workspace_exact(monitor, ws_idx, &desired, usable, gap, true);
    }

    /// Synchronizes `window`'s current `WindowMode` across all tags it belongs to on `monitor`
    /// (including `saved_primary` when in a multi-tag view) so Overview, bars, and subsequent
    /// tag switches always observe up-to-date membership.
    pub(super) fn sync_window_across_tags(&mut self, monitor: usize, window: WindowId) {
        let Some(ts) = self
            .monitors
            .get(monitor)
            .and_then(|m| m.tag_state.as_ref())
        else {
            return;
        };
        let Some(&mask) = ts.window_tags.get(&window) else {
            return;
        };
        let active_idx = self.monitors[monitor].active_workspace;
        let is_multi = ts.saved_primary.is_some();
        let active_tag = ts.primary_tag;
        for tag in mask.iter() {
            let idx = usize::from(tag - 1);
            // Skip reconciling the live single-tag active workspace — the caller just mutated it!
            if !is_multi && idx == active_idx {
                continue;
            }
            let include_pinned = !is_multi && tag == active_tag;
            self.reconcile_canonical_tag(monitor, tag, include_pinned);
        }
    }

    /// Removes `window` from every tag workspace and `tag_state` on `monitor`.
    pub(super) fn remove_window_from_all_tags(&mut self, monitor: usize, window: WindowId) {
        let Some(mon) = self.monitors.get_mut(monitor) else {
            return;
        };
        let active_idx = mon.active_workspace;
        if let Some(ws) = mon.workspaces.get(active_idx)
            && ws.owns_slot(window)
        {
            ws.record_sole_tile_width(&mut self.windows, window);
        } else if let Some((_, saved_ws)) = mon
            .tag_state
            .as_ref()
            .and_then(|ts| ts.saved_primary.as_ref())
            && saved_ws.owns_slot(window)
        {
            saved_ws.record_sole_tile_width(&mut self.windows, window);
        }
        if let Some(ref mut ts) = mon.tag_state {
            ts.forget_window(window);
        }
        for ws in &mut mon.workspaces {
            ws.remove_tiled(window);
            ws.floating.retain(|&w| w != window);
            ws.forget_fullscreen(window);
            ws.recent_focus.retain(|&w| w != window);
            ws.ensure_focus();
        }
    }

    /// Updates `managed.workspace` on `monitor` so every window visible in `view_mask` reports
    /// `primary_tag` (matching `mon.active_workspace + 1`), while hidden windows report their
    /// lowest assigned tag.
    pub(super) fn sync_managed_workspaces(&mut self, monitor: usize) {
        let Some(ts) = self
            .monitors
            .get(monitor)
            .and_then(|m| m.tag_state.as_ref())
        else {
            return;
        };
        let view_mask = ts.view_mask;
        let primary_tag = ts.primary_tag;
        let window_tags = ts.window_tags.clone();
        for w in self.windows.values_mut() {
            if w.monitor != monitor
                || self.scratchpad.is_in_special(w.id)
                || self.scratchpad.is_stashed(w.id)
            {
                continue;
            }
            if w.mode.is_active_pin() {
                w.workspace = primary_tag;
            } else if let Some(&mask) = window_tags.get(&w.id) {
                w.workspace = if mask.intersects(view_mask) {
                    primary_tag
                } else {
                    mask.first_tag()
                };
            }
        }
    }

    /// Materializes `(new_mask, new_primary)` on `monitor`, preserving per-tag layouts and
    /// updating `prev_view_mask` / `focused_per_view`.
    pub(super) fn apply_tag_view(
        &mut self,
        monitor: usize,
        new_mask: TagMask,
        new_primary: u8,
        record_prev: bool,
    ) -> Result<(), ModelError> {
        self.apply_tag_view_inner(monitor, new_mask, new_primary, record_prev, true)
    }

    pub(super) fn apply_tag_view_inner(
        &mut self,
        monitor: usize,
        new_mask: TagMask,
        new_primary: u8,
        record_prev: bool,
        record_old_focus: bool,
    ) -> Result<(), ModelError> {
        if monitor >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(monitor).into());
        }
        let max_ws = self.monitors[monitor].max_workspaces;
        let new_mask = new_mask.clamp_to_count(max_ws);
        let new_primary = if new_mask.contains(new_primary) {
            new_primary
        } else {
            new_mask.first_tag()
        };
        // Ensure all tag workspaces in new_mask exist.
        for tag in new_mask.iter() {
            let _ = self.monitors[monitor].ensure_workspace(tag)?;
        }

        let (old_mask, old_primary, old_focus) = {
            let mon = &self.monitors[monitor];
            let Some(ref ts) = mon.tag_state else {
                return Ok(());
            };
            (
                ts.view_mask,
                ts.primary_tag,
                mon.workspaces[mon.active_workspace].focused_window,
            )
        };

        // Record focus for the view we are leaving (skipped during session restore / clamp rebuild).
        if let Some(ref mut ts) = self.monitors[monitor].tag_state {
            if record_old_focus && let Some(fw) = old_focus {
                ts.focused_per_view.insert(old_mask, fw);
            }
            if record_prev && old_mask != new_mask {
                ts.prev_view_mask = old_mask;
                ts.prev_primary_tag = old_primary;
                self.monitors[monitor].recent = Some(old_primary);
            }
        }

        // Remove actively pinned floats from the old live workspace before restoring/switching.
        let old_active = self.monitors[monitor].active_workspace;
        let pinned_windows: Vec<WindowId> = self
            .windows
            .values()
            .filter(|w| {
                w.monitor == monitor
                    && self.is_pinned(w.id)
                    && !self.is_in_special_workspace(w.id)
                    && !self.is_stashed_scratchpad(w.id)
            })
            .map(|w| w.id)
            .collect();
        let focused_pinned = old_focus.filter(|id| pinned_windows.contains(id));
        {
            let old_ws = &mut self.monitors[monitor].workspaces[old_active];
            for &id in &pinned_windows {
                old_ws.floating.retain(|&w| w != id);
                old_ws.above_fullscreen.retain(|&w| w != id);
                old_ws.recent_focus.retain(|&w| w != id);
                if old_ws.focused_window == Some(id) {
                    old_ws.focused_window = None;
                }
            }
            old_ws.ensure_focus();
        }

        // Restore any previously stashed primary tag workspace before building the new view.
        if let Some((saved_idx, saved_ws)) = self.monitors[monitor]
            .tag_state
            .as_mut()
            .and_then(|ts| ts.saved_primary.take())
            && saved_idx < self.monitors[monitor].workspaces.len()
        {
            self.monitors[monitor].workspaces[saved_idx] = saved_ws;
        }

        let new_primary_idx = usize::from(new_primary - 1);

        // Reconcile every tag participating in `new_mask` so its membership matches `self.windows`.
        for tag in new_mask.iter() {
            self.reconcile_canonical_tag(monitor, tag, false);
        }

        if new_mask.is_single() {
            // Single-tag view: use the tag's real AuthoritativeWorkspace directly!
            let mon = &mut self.monitors[monitor];
            mon.active_workspace = new_primary_idx;
            if let Some(ref mut ts) = mon.tag_state {
                ts.view_mask = new_mask;
                ts.primary_tag = new_primary;
                ts.saved_primary = None;
            }
            let ws = &mut mon.workspaces[new_primary_idx];
            for &id in &pinned_windows {
                if !ws.floating.contains(&id) {
                    ws.push_float(id, true);
                }
            }
            // Choose focus: keep focused pinned or multi-tag window if still visible,
            // else saved focus for this view, else existing workspace focus.
            let remembered = mon
                .tag_state
                .as_ref()
                .and_then(|ts| ts.focused_per_view.get(&new_mask).copied());
            let keep_candidate = |id: WindowId, ws: &AuthoritativeWorkspace, windows: &Windows| {
                (ws.owns_slot(id) || ws.floating.contains(&id) || ws.fullscreen == Some(id))
                    && ws.can_focus(windows, id)
            };
            // When restoring from a session (`!record_old_focus`), prefer the saved view focus.
            let target = focused_pinned
                .filter(|&id| keep_candidate(id, ws, &self.windows))
                .or_else(|| {
                    if !record_old_focus {
                        remembered.filter(|&id| keep_candidate(id, ws, &self.windows))
                    } else {
                        None
                    }
                })
                .or_else(|| old_focus.filter(|&id| keep_candidate(id, ws, &self.windows)))
                .or_else(|| remembered.filter(|&id| keep_candidate(id, ws, &self.windows)));
            if let Some(id) = target {
                ws.select_member(id);
                ws.set_focus(Some(id));
                if ws.mode == LayoutMode::Dwindle {
                    let _ = ws.dwindle.set_focus(id);
                }
            } else {
                ws.ensure_focus();
            }
        } else {
            // Multi-tag view: stash primary_tag's untouched workspace and project the union!
            let (usable, gap) = self.monitors[monitor].slot_area(new_primary_idx);
            let saved = self.monitors[monitor].workspaces[new_primary_idx].clone();
            let mut combined = saved.clone();
            let mut seen: HashSet<WindowId> = HashSet::new();
            for tile in &combined.equal_tiles {
                seen.insert(tile.id);
            }
            for stack in &combined.stacks {
                seen.extend(stack.iter().copied());
            }
            seen.extend(combined.floating.iter().copied());
            if let Some(fs) = combined.fullscreen {
                seen.insert(fs);
            }

            // Append windows from every other active tag in ascending tag order, deduplicated.
            // Anchor insert_tiled after the last primary tile so primary-tag order is never split
            // when primary focus sits at slot 0 (e.g. with `new_is_master = true`).
            combined.focused_window = combined.equal_tiles.last().map(|t| t.id);
            for other_tag in new_mask.iter().filter(|&t| t != new_primary) {
                let other_idx = usize::from(other_tag - 1);
                let other_ws = self.monitors[monitor].workspaces[other_idx].clone();
                for tile in &other_ws.equal_tiles {
                    if let Some(stack) = other_ws.stacks.iter().find(|s| s[0] == tile.id) {
                        let fresh: Vec<WindowId> = stack
                            .iter()
                            .copied()
                            .filter(|id| seen.insert(*id))
                            .collect();
                        if let Some(&leader) = fresh.first() {
                            let width = if fresh.len() > 1 && other_ws.scrolls() {
                                other_ws.column_width_of(tile.id).unwrap_or(tile.width)
                            } else {
                                self.saved_tiled_width(leader)
                            };
                            let _ = combined.insert_tiled_with_width(leader, usable, gap, width);
                            if fresh.len() > 1 {
                                combined.stacks.push(fresh);
                            }
                        }
                    } else if seen.insert(tile.id) {
                        let width = other_ws
                            .sole_tile_width(tile.id)
                            .unwrap_or_else(|| self.saved_tiled_width(tile.id));
                        let _ = combined.insert_tiled_with_width(tile.id, usable, gap, width);
                    }
                }
                for &fl in &other_ws.floating {
                    if seen.insert(fl) {
                        combined.push_float(fl, false);
                    }
                }
                if combined.fullscreen.is_none()
                    && let Some(fs) = other_ws.fullscreen
                {
                    seen.insert(fs);
                    combined.fullscreen = Some(fs);
                    for &above in &other_ws.above_fullscreen {
                        if combined.floating.contains(&above)
                            && !combined.above_fullscreen.contains(&above)
                        {
                            combined.above_fullscreen.push(above);
                        }
                    }
                }
            }

            // Carry actively pinned windows on top.
            for &id in &pinned_windows {
                if seen.insert(id) {
                    combined.push_float(id, true);
                }
            }

            let remembered = self.monitors[monitor]
                .tag_state
                .as_ref()
                .and_then(|ts| ts.focused_per_view.get(&new_mask).copied());
            let keep_candidate = |id: WindowId, ws: &AuthoritativeWorkspace, windows: &Windows| {
                (ws.owns_slot(id) || ws.floating.contains(&id) || ws.fullscreen == Some(id))
                    && ws.can_focus(windows, id)
            };
            // When adding/removing a tag in a multi-tag view, prefer keeping current focus if still visible;
            // during session restore (`!record_old_focus`), honor the saved combined-view focus first.
            let target = focused_pinned
                .filter(|&id| keep_candidate(id, &combined, &self.windows))
                .or_else(|| {
                    if !record_old_focus {
                        remembered.filter(|&id| keep_candidate(id, &combined, &self.windows))
                    } else {
                        None
                    }
                })
                .or_else(|| old_focus.filter(|&id| keep_candidate(id, &combined, &self.windows)))
                .or_else(|| remembered.filter(|&id| keep_candidate(id, &combined, &self.windows)));
            if let Some(id) = target {
                combined.select_member(id);
                combined.set_focus(Some(id));
                if combined.mode == LayoutMode::Dwindle {
                    let _ = combined.dwindle.set_focus(id);
                }
            } else {
                combined.ensure_focus();
            }

            let mon = &mut self.monitors[monitor];
            mon.active_workspace = new_primary_idx;
            mon.workspaces[new_primary_idx] = combined;
            if let Some(ref mut ts) = mon.tag_state {
                ts.view_mask = new_mask;
                ts.primary_tag = new_primary;
                ts.saved_primary = Some((new_primary_idx, saved));
            }
        }

        self.sync_managed_workspaces(monitor);
        self.sync_special_workspace_number(monitor);
        Ok(())
    }

    /// Switches `monitor` to view exclusively `tag` (`1..=N`).
    /// Falls back to `switch_workspace` when not in tag mode.
    pub fn view_tag(&mut self, monitor: Option<usize>, tag: u8) -> Result<(), ModelError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        if !self.is_tag_mode(target_mon) {
            return self.switch_workspace(monitor, tag);
        }
        let max_ws = self.monitors[target_mon].max_workspaces;
        if tag == 0 || usize::from(tag) > max_ws {
            return Err(LayoutError::InvalidWorkspace(tag).into());
        }
        let mask = TagMask::single(tag).ok_or(LayoutError::InvalidWorkspace(tag))?;
        self.scratchpad.special.focused = false;
        self.focused_monitor = target_mon;
        let current = self.tag_view_mask(target_mon);
        if current != Some(mask) {
            self.apply_tag_view(target_mon, mask, tag, true)?;
        }
        let next_focus = self.focused_window();
        self.auto_hide_scratchpads_except(next_focus);
        self.sync_focus_mru();
        Ok(())
    }

    /// Views all open tags (`1..=open_workspace_count`) simultaneously on `monitor`.
    pub fn view_all_tags(&mut self, monitor: Option<usize>) -> Result<(), ModelError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        if !self.is_tag_mode(target_mon) {
            return Ok(());
        }
        let count = self.monitors[target_mon].max_workspaces.max(1);
        let _ = self.monitors[target_mon].ensure_workspace(count as u8);
        let mask = TagMask::all(count);
        let primary = self.primary_tag(target_mon).unwrap_or(1);
        self.scratchpad.special.focused = false;
        self.focused_monitor = target_mon;
        if self.tag_view_mask(target_mon) != Some(mask) {
            self.apply_tag_view(target_mon, mask, primary, true)?;
        }
        let next_focus = self.focused_window();
        self.auto_hide_scratchpads_except(next_focus);
        self.sync_focus_mru();
        Ok(())
    }

    /// Toggles `tag` in/out of `monitor`'s viewed tag bitmask (refusing to clear the last tag).
    pub fn toggle_view_tag(&mut self, monitor: Option<usize>, tag: u8) -> Result<(), ModelError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        if !self.is_tag_mode(target_mon) {
            return self.switch_workspace(monitor, tag);
        }
        let max_ws = self.monitors[target_mon].max_workspaces;
        if tag == 0 || usize::from(tag) > max_ws {
            return Err(LayoutError::InvalidWorkspace(tag).into());
        }
        let (old_mask, old_primary) = {
            let ts = self.monitors[target_mon].tag_state.as_ref().unwrap();
            (ts.view_mask, ts.primary_tag)
        };
        let next_mask = old_mask.toggle_non_empty(tag);
        if next_mask == old_mask {
            self.scratchpad.special.focused = false;
            self.focused_monitor = target_mon;
            return Ok(());
        }
        let next_primary = if next_mask.contains(old_primary) {
            old_primary
        } else {
            next_mask.first_tag()
        };
        self.scratchpad.special.focused = false;
        self.focused_monitor = target_mon;
        self.apply_tag_view(target_mon, next_mask, next_primary, true)?;
        let next_focus = self.focused_window();
        self.auto_hide_scratchpads_except(next_focus);
        self.sync_focus_mru();
        Ok(())
    }

    /// Toggles back to the previously viewed tag bitmask on the focused monitor.
    pub fn recent_tag_view(&mut self) -> Result<(), ModelError> {
        let target_mon = self.focused_monitor;
        if !self.is_tag_mode(target_mon) {
            if let Some(n) = self.recent_workspace() {
                self.switch_workspace(None, n)?;
            }
            return Ok(());
        }
        let (cur_mask, prev_mask, prev_primary) = {
            let ts = self.monitors[target_mon].tag_state.as_ref().unwrap();
            (ts.view_mask, ts.prev_view_mask, ts.prev_primary_tag)
        };
        if prev_mask == cur_mask {
            return Ok(());
        }
        self.scratchpad.special.focused = false;
        self.apply_tag_view(target_mon, prev_mask, prev_primary, true)?;
        let next_focus = self.focused_window();
        self.auto_hide_scratchpads_except(next_focus);
        self.sync_focus_mru();
        Ok(())
    }

    /// Assigns `window` (or the focused window) to `new_mask` on `dst_mon`, optionally following
    /// focus onto `new_mask.first_tag()`.
    pub(crate) fn set_window_tags(
        &mut self,
        window: Option<WindowId>,
        monitor: Option<usize>,
        new_mask: TagMask,
        follow: bool,
    ) -> Result<(), ModelError> {
        let id = window
            .or_else(|| self.focused_window())
            .ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        let dst_mon = monitor.unwrap_or(managed.monitor);
        if dst_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(dst_mon).into());
        }
        if !self.is_tag_mode(dst_mon) {
            return self.move_to(Some(id), Some(dst_mon), new_mask.first_tag(), follow);
        }
        let max_ws = self.monitors[dst_mon].max_workspaces;
        if usize::from(new_mask.highest_tag()) > max_ws {
            return Err(LayoutError::InvalidWorkspace(new_mask.highest_tag()).into());
        }
        for tag in new_mask.iter() {
            let _ = self.monitors[dst_mon].ensure_workspace(tag)?;
        }

        let was_in_special = self.scratchpad.is_in_special(id);
        let active_pin = !was_in_special && managed.mode.is_active_pin();
        if active_pin && !follow && managed.monitor == dst_mon {
            // Active pinned window stays visible across all tags on its monitor.
            if let Some(ts) = self.monitors[dst_mon].tag_state.as_mut() {
                ts.window_tags.insert(id, new_mask);
            }
            return Ok(());
        }

        let old_mask = self.window_tags(id);
        let same_monitor = !was_in_special && managed.monitor == dst_mon;

        if same_monitor && old_mask == Some(new_mask) {
            if follow {
                let target_tag = new_mask.first_tag();
                if !self
                    .tag_view_mask(dst_mon)
                    .is_some_and(|vm| vm.intersects(new_mask))
                {
                    self.apply_tag_view(
                        dst_mon,
                        TagMask::single(target_tag).unwrap(),
                        target_tag,
                        true,
                    )?;
                }
                self.focus_window(id)?;
            }
            return Ok(());
        }

        // Remove from special workspace or old monitor if transferring across monitors.
        if was_in_special {
            let ws = &mut self.scratchpad.special.workspace;
            ws.record_sole_tile_width(&mut self.windows, id);
            ws.remove_tiled(id);
            ws.floating.retain(|&w| w != id);
            ws.forget_fullscreen(id);
            ws.recent_focus.retain(|&w| w != id);
            ws.ensure_focus();
            self.scratchpad.special.minimized.retain(|&w| w != id);
            if self.scratchpad.is_special_empty() {
                self.scratchpad.special.open_on = None;
                self.scratchpad.special.focused = false;
            } else if follow || !self.scratchpad.has_visible_special() {
                self.scratchpad.special.focused = false;
            }
        } else if managed.monitor != dst_mon {
            self.remove_window_from_all_tags(managed.monitor, id);
        } else {
            let mon = &self.monitors[managed.monitor];
            mon.workspaces[mon.active_workspace].record_sole_tile_width(&mut self.windows, id);
        }
        if managed.monitor != dst_mon {
            let src_usable = self.monitors[managed.monitor].usable_rect;
            let dst_usable = self.monitors[dst_mon].usable_rect;
            if let Some(entry) = self.windows.get_mut(&id) {
                entry.mode.relocate_float(src_usable, dst_usable);
                if entry.mode.has_float() {
                    entry.min_size = None;
                }
                entry.monitor = dst_mon;
            }
        }

        // Record new tag mask on destination monitor.
        if let Some(ts) = self.monitors[dst_mon].tag_state.as_mut() {
            ts.window_tags.insert(id, new_mask);
        }

        // Reconcile affected canonical tags (union of old and new masks on dst_mon).
        let mut affected: HashSet<u8> = new_mask.iter().collect();
        if same_monitor && let Some(old) = old_mask {
            affected.extend(old.iter());
        }
        let (view_mask, primary_tag) = {
            let ts = self.monitors[dst_mon].tag_state.as_ref().unwrap();
            (ts.view_mask, ts.primary_tag)
        };

        if follow {
            let target_tag = new_mask.first_tag();
            let target_mask = TagMask::single(target_tag).unwrap();
            for tag in affected {
                self.reconcile_canonical_tag(dst_mon, tag, false);
            }
            self.scratchpad.special.focused = false;
            self.focused_monitor = dst_mon;
            if view_mask != target_mask {
                self.apply_tag_view(dst_mon, target_mask, target_tag, true)?;
            } else {
                self.apply_tag_view(dst_mon, view_mask, primary_tag, false)?;
            }
            let active_ws = self.monitors[dst_mon].active_workspace;
            match self.windows.get(&id).map(|w| w.mode) {
                Some(WindowMode::Floating { .. })
                | Some(WindowMode::NativeFullscreen {
                    previous: NativeFullscreenPrevious::Floating { .. },
                }) => {
                    let ws = &mut self.monitors[dst_mon].workspaces[active_ws];
                    if !ws.floating.contains(&id) {
                        ws.push_float(id, true);
                    } else if ws.fullscreen.is_some() && !ws.above_fullscreen.contains(&id) {
                        ws.above_fullscreen.push(id);
                    }
                }
                Some(WindowMode::Fullscreen { .. }) => {
                    if let Some(other_fs) = self.monitors[dst_mon].workspaces[active_ws].fullscreen
                        && other_fs != id
                    {
                        self.leave_fullscreen(dst_mon, active_ws)?;
                        self.monitors[dst_mon].workspaces[active_ws].fullscreen = Some(id);
                        self.reconcile_canonical_tag(dst_mon, target_tag, true);
                    }
                }
                _ => {
                    self.leave_fullscreen(dst_mon, active_ws)?;
                }
            }
            let ws = &mut self.monitors[dst_mon].workspaces[active_ws];
            ws.select_member(id);
            ws.set_focus(Some(id));
            if ws.mode == LayoutMode::Dwindle {
                let _ = ws.dwindle.set_focus(id);
            }
        } else {
            // Re-materialize current view cleanly if window entered or left `view_mask`.
            let was_visible = same_monitor && old_mask.is_some_and(|m| m.intersects(view_mask));
            let now_visible = new_mask.intersects(view_mask);
            let is_multi = self.monitors[dst_mon]
                .tag_state
                .as_ref()
                .is_some_and(|ts| ts.saved_primary.is_some());
            if active_pin {
                let dst_active = self.monitors[dst_mon].active_workspace;
                let ws = &mut self.monitors[dst_mon].workspaces[dst_active];
                if !ws.floating.contains(&id) {
                    ws.push_float(id, false);
                }
                if ws.fullscreen.is_some() && !ws.above_fullscreen.contains(&id) {
                    ws.above_fullscreen.push(id);
                }
            } else if was_visible != now_visible {
                if is_multi {
                    for tag in affected {
                        self.reconcile_canonical_tag(dst_mon, tag, false);
                    }
                    self.apply_tag_view(dst_mon, view_mask, primary_tag, false)?;
                } else {
                    // Single-tag view: reconcile affected tags (including active tag!).
                    for tag in affected {
                        let include_pinned = tag == primary_tag;
                        self.reconcile_canonical_tag(dst_mon, tag, include_pinned);
                    }
                }
            } else {
                // Visibility on current view did not change; just sync background tags.
                for tag in affected {
                    if !is_multi && tag == primary_tag {
                        continue;
                    }
                    self.reconcile_canonical_tag(dst_mon, tag, false);
                }
            }
            self.sync_managed_workspaces(dst_mon);
        }

        self.sync_focus_mru();
        Ok(())
    }

    /// Sets the focused window's tag mask to exclusively `tag` (dwm/MangoWM `tag`).
    pub fn set_window_tag(&mut self, monitor: Option<usize>, tag: u8) -> Result<(), ModelError> {
        let mask = TagMask::single(tag).ok_or(LayoutError::InvalidWorkspace(tag))?;
        self.set_window_tags(None, monitor, mask, false)
    }

    /// Assigns the focused window to all tags (`1..=open_workspace_count`) on its monitor (dwm `tag(~0)`).
    pub fn set_window_all_tags(&mut self) -> Result<(), ModelError> {
        let id = self.focused_window().ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if !self.is_tag_mode(managed.monitor) {
            return Ok(());
        }
        let count = self.monitors[managed.monitor].max_workspaces.max(1);
        let _ = self.monitors[managed.monitor].ensure_workspace(count as u8);
        let mask = TagMask::all(count);
        self.set_window_tags(Some(id), Some(managed.monitor), mask, false)
    }

    /// Toggles `tag` on `window` (or focused window) without clearing its last remaining tag.
    pub fn toggle_window_tag(
        &mut self,
        window: Option<WindowId>,
        tag: u8,
    ) -> Result<(), ModelError> {
        let id = window
            .or_else(|| self.focused_window())
            .ok_or(LayoutError::NoFocusedWindow)?;
        let managed = *self
            .windows
            .get(&id)
            .ok_or(LayoutError::WindowNotFound(id))?;
        if !self.is_tag_mode(managed.monitor) {
            return Ok(());
        }
        let max_ws = self.monitors[managed.monitor].max_workspaces;
        if tag == 0 || usize::from(tag) > max_ws {
            return Err(LayoutError::InvalidWorkspace(tag).into());
        }
        let current = self
            .window_tags(id)
            .unwrap_or_else(|| TagMask::single(managed.workspace).unwrap());
        let next = current.toggle_non_empty(tag);
        if next == current {
            return Ok(());
        }
        self.set_window_tags(Some(id), Some(managed.monitor), next, false)
    }

    /// Opens a window with an explicit `TagMask` (used by `[[rules]] action = "route_tags"`).
    pub(crate) fn open_with_tags(
        &mut self,
        window: WindowId,
        handle: Option<HandleFingerprint>,
        monitor: Option<usize>,
        tags: TagMask,
        floating: Option<Rect>,
        follow: bool,
    ) -> Result<(), ModelError> {
        let target_mon = monitor.unwrap_or(self.focused_monitor);
        if target_mon >= self.monitors.len() {
            return Err(LayoutError::InvalidMonitor(target_mon).into());
        }
        if !self.is_tag_mode(target_mon) {
            return self.open_at(
                window,
                handle,
                Some(target_mon),
                Some(tags.first_tag()),
                floating,
                follow,
            );
        }
        let max_ws = self.monitors[target_mon].max_workspaces;
        let tags = tags.clamp_to_count(max_ws);
        for tag in tags.iter() {
            let _ = self.monitors[target_mon].ensure_workspace(tag)?;
        }
        let (view_mask, primary_tag, is_multi) = {
            let ts = self.monitors[target_mon].tag_state.as_ref().unwrap();
            (ts.view_mask, ts.primary_tag, ts.saved_primary.is_some())
        };
        let visible_now = tags.intersects(view_mask);
        let initial_ws = if follow {
            if visible_now {
                primary_tag
            } else {
                tags.first_tag()
            }
        } else if visible_now {
            primary_tag
        } else {
            tags.first_tag()
        };

        // Open into the initial workspace via `open_at` first (sets up ManagedWindow + live view if visible).
        self.open_at(
            window,
            handle,
            Some(target_mon),
            Some(initial_ws),
            floating,
            follow && !visible_now,
        )?;
        if let Some(ts) = self.monitors[target_mon].tag_state.as_mut() {
            ts.window_tags.insert(window, tags);
        }
        if follow && visible_now {
            self.scratchpad.special.focused = false;
            self.focused_monitor = target_mon;
            let active_ws = self.monitors[target_mon].active_workspace;
            let ws = &mut self.monitors[target_mon].workspaces[active_ws];
            ws.set_focus(Some(window));
            if ws.mode == LayoutMode::Dwindle {
                let _ = ws.dwindle.set_focus(window);
            }
        }
        // Reconcile every tag in `tags`, plus `primary_tag`'s saved workspace if `open_at`
        // temporarily added a non-primary-tagged window while a multi-tag view was active.
        for tag in tags.iter() {
            if !is_multi && tag == initial_ws {
                continue;
            }
            self.reconcile_canonical_tag(target_mon, tag, false);
        }
        if is_multi && !tags.contains(primary_tag) {
            self.reconcile_canonical_tag(target_mon, primary_tag, false);
        }
        self.sync_managed_workspaces(target_mon);
        self.sync_focus_mru();
        Ok(())
    }

    /// Re-applies restored `TagMonitorState` after `Session::populate`.
    pub(super) fn apply_restored_tag_state(&mut self, monitor: usize, mut state: TagMonitorState) {
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        let max_ws = mon.max_workspaces;
        state.view_mask = state.view_mask.clamp_to_count(max_ws);
        state.prev_view_mask = state.prev_view_mask.clamp_to_count(max_ws);
        if !state.view_mask.contains(state.primary_tag) {
            state.primary_tag = state.view_mask.first_tag();
        }
        if !state.prev_view_mask.contains(state.prev_primary_tag) {
            state.prev_primary_tag = state.prev_view_mask.first_tag();
        }
        state.saved_primary = None;
        for w in self.windows.values() {
            if w.monitor == monitor
                && !self.is_in_special_workspace(w.id)
                && !self.is_stashed_scratchpad(w.id)
            {
                state
                    .window_tags
                    .entry(w.id)
                    .or_insert_with(|| TagMask::single(w.workspace).unwrap_or(TagMask::all(1)));
            }
        }
        state
            .window_tags
            .retain(|id, _| self.windows.get(id).is_some_and(|w| w.monitor == monitor));
        for mask in state.window_tags.values_mut() {
            *mask = mask.clamp_to_count(max_ws);
        }
        state
            .focused_per_view
            .retain(|_, id| self.windows.get(id).is_some_and(|w| w.monitor == monitor));
        let view_mask = state.view_mask;
        let primary_tag = state.primary_tag;
        self.monitors[monitor].tag_state = Some(state);
        let _ = self.apply_tag_view_inner(monitor, view_mask, primary_tag, false, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_mask_invariants_hold() {
        assert_eq!(TagMask::single(0), None);
        assert_eq!(TagMask::single(11), None);
        let t1 = TagMask::single(1).unwrap();
        let t3 = TagMask::single(3).unwrap();
        assert!(t1.is_single());
        assert_eq!(t1.first_tag(), 1);
        assert_eq!(t3.first_tag(), 3);
        assert!(!t1.intersects(t3));

        // Toggling the sole bit is a no-op (never empty).
        assert_eq!(t1.toggle_non_empty(1), t1);
        let t13 = t1.toggle_non_empty(3);
        assert_eq!(t13.count(), 2);
        assert!(t13.contains(1) && t13.contains(3));
        assert!(t13.intersects(t1) && t13.intersects(t3));
        assert_eq!(t13.to_vec(), vec![1, 3]);
        assert_eq!(t13.toggle_non_empty(1), t3);
        assert_eq!(TagMask::from_tags(&[3, 1, 3]), Some(t13));
        assert_eq!(TagMask::from_tags(&[]), None);
        assert_eq!(TagMask::from_tags(&[0]), None);
        assert_eq!(TagMask::from_tags(&[11]), None);
        assert_eq!(TagMask::all(4).to_vec(), vec![1, 2, 3, 4]);
    }
}

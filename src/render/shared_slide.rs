//! DirectComposition workspace slides and clipped window resize previews.
//! The normal timeline still owns redirection, deadlines and source lifetimes.

use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionAnimation, IDCompositionDesktopDevice,
    IDCompositionEffectGroup, IDCompositionRectangleClip, IDCompositionScaleTransform,
    IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_VISIBLE, DwmUnregisterThumbnail,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
use windows::core::{HRESULT, IUnknown, Interface, PCSTR, Result, w};

use super::d3d11::D3d11Context;
use super::readiness::{HandoffPolicy, HandoffState, ProbeTarget};
use crate::layout::{Rect, WindowId};
use crate::timeline::{MotionTimeline, Pose, SlideTiming, compute_desktop_background_crop};
use crate::win32::{PlatformBackend, Win32Backend};

// Private DWM ABI. See TFMain/{DwmThumbnailAPI.hpp,FlyoutAnimation.cpp,DXHelper.cpp} at
// https://github.com/ALTaleX531/TranslucentFlyouts/tree/017970cbac7b77758ab6217628912a8d551fcf7c/TFMain
type CreateShared = unsafe extern "system" fn(
    HWND,
    HWND,
    u32,
    *mut DWM_THUMBNAIL_PROPERTIES,
    *mut c_void,
    *mut *mut c_void,
    *mut isize,
) -> HRESULT;
const DWM_TNP_FREEZE: u32 = 0x0010_0000;
const DWM_TNP_ENABLE3D: u32 = 0x04000000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum ResizeKind {
    Live,
    Shrink,
    Reshape,
}

impl ResizeKind {
    fn between(from: Rect, to: Rect, motion: TileMotion) -> Self {
        if motion == TileMotion::Enter || (to.width >= from.width && to.height >= from.height) {
            Self::Live
        } else if to.width <= from.width && to.height <= from.height {
            Self::Shrink
        } else {
            Self::Reshape
        }
    }

    fn reuse(self, saved: Rect, frame: Rect, end: Rect, leaving: bool) -> bool {
        // On a reversal this display may already have the final image at
        // native resolution. Never enlarge a smaller snapshot to fill it.
        if !leaving && self == Self::Live {
            return saved.width == end.width && saved.height == end.height;
        }
        saved.max_boundary_delta(frame) <= 2 || (!leaving && saved.max_boundary_delta(end) <= 2)
    }

    fn handoff_policy(self) -> HandoffPolicy {
        match self {
            Self::Live => HandoffPolicy::Grow,
            Self::Reshape => HandoffPolicy::Reshape,
            Self::Shrink => HandoffPolicy::Shrink,
        }
    }
}

pub(super) struct SlideDevice {
    device: IDCompositionDesktopDevice,
    create: CreateShared,
    origin: Instant,
}

struct Thumbnail(isize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ScenePhase {
    /// Initial static 1:1 frame committed; waiting for WGC GPU redraw before launching motion.
    PendingStart {
        wait_deadline_ns: u64,
        waiting_tiles: Vec<WindowId>,
    },
    /// DirectComposition animations committed on the GPU clock.
    Animating,
    /// Static per-tick fallback (when DComp animation commit failed or before `after_placement`).
    StaticFallback,
}

impl ScenePhase {
    pub(super) fn is_animating(&self) -> bool {
        matches!(self, Self::Animating)
    }

    pub(super) fn is_pending_start(&self) -> bool {
        matches!(self, Self::PendingStart { .. })
    }

    pub(super) fn mark_tile_ready(&mut self, id: WindowId) -> bool {
        let Self::PendingStart { waiting_tiles, .. } = self else {
            return false;
        };
        let before = waiting_tiles.len();
        waiting_tiles.retain(|&w| w != id);
        waiting_tiles.len() != before
    }
}

pub(super) struct ResizeScene {
    pub(super) generation: u64,
    pub(super) waiting_for_pixels: bool,
    pub(super) phase: ScenePhase,
    target: Rc<CompositionTarget>,
    root: IDCompositionVisual2,
    _wallpaper: Thumbnail,
    destination: HWND,
    area: Rect,
    tiles: HashMap<WindowId, ResizeTile>,
}

struct ResizeTile {
    group: IDCompositionVisual2,
    clip: IDCompositionRectangleClip,
    _live: Option<Thumbnail>,
    still: Option<Still>,
    fresh_still: bool,
    still_covers_end: bool,
    gpu_ready: bool,
    fade: Option<IDCompositionEffectGroup>,
    handoff: Option<HandoffState>,
    kind: ResizeKind,
    live_scale: Option<(Rect, IDCompositionScaleTransform)>,
    start_alpha: u8,
    end_alpha: u8,
    end_rect: Rect,
    group_fade: Option<IDCompositionEffectGroup>,
    popin_scale: Option<IDCompositionScaleTransform>,
}

impl ResizeTile {
    fn handoff_policy(&self) -> HandoffPolicy {
        tile_handoff_policy(self.kind, self.still_covers_end)
    }

    pub(super) fn needs_gpu_wait(&self) -> bool {
        tile_needs_gpu_wait(
            self.kind,
            self.still.is_some(),
            self.fade.is_some(),
            self.still_covers_end,
        )
    }
}

fn still_covers_end_rect(still_frame: Rect, end_rect: Rect) -> bool {
    still_frame.width.abs_diff(end_rect.width) <= 2
        && still_frame.height.abs_diff(end_rect.height) <= 2
}

fn tile_handoff_policy(kind: ResizeKind, still_covers_end: bool) -> HandoffPolicy {
    match kind {
        ResizeKind::Live if still_covers_end => HandoffPolicy::GrowCached,
        other => other.handoff_policy(),
    }
}

fn tile_needs_gpu_wait(
    kind: ResizeKind,
    has_still: bool,
    has_fade: bool,
    still_covers_end: bool,
) -> bool {
    has_still
        && has_fade
        && matches!(
            tile_handoff_policy(kind, still_covers_end),
            HandoffPolicy::Grow | HandoffPolicy::Reshape
        )
}

/// Frozen stills are never enlarged during growth or shrink so native 1:1 text
/// size is preserved. Only `Reshape` scales a fallback still when one axis
/// grows while the other shrinks.
fn should_scale_still(kind: ResizeKind) -> bool {
    matches!(kind, ResizeKind::Reshape)
}

/// Returns `(hold_s, dur_s, slope)` for a DirectComposition `Shrink` still
/// opacity ramp: `1.0` across `0..0.86*dur`, then linear `1.0 -> 0.0` across
/// `0.86*dur..1.0*dur`.
fn shrink_opacity_ramp(duration_ns: u64) -> Option<(f64, f64, f32)> {
    if duration_ns == 0 {
        return None;
    }
    let dur_s = duration_ns as f64 / 1e9;
    let hold_s = dur_s * 0.86;
    let fade_s = dur_s - hold_s;
    if hold_s <= 0.0 || fade_s <= 0.0 {
        return None;
    }
    Some((hold_s, dur_s, (-1.0 / fade_s) as f32))
}

struct Still {
    frame: Rect,
    visual: IDCompositionVisual2,
    scale: IDCompositionScaleTransform,
    _image: Thumbnail,
}

// A GPU-backed app can return its new bounds several frames before the
// larger client surface is painted. Keep one complete image in the moving
// clip. Scale both axes together and crop excess pixels at the clip edge.
fn cover_scale(source: Rect, clip: Rect) -> f32 {
    (clip.width as f32 / source.width.max(1) as f32)
        .max(clip.height as f32 / source.height.max(1) as f32)
        .max(1.0)
}

fn popin_scale_factors(rect: Rect, end: Rect) -> (f32, f32) {
    (
        rect.width.max(1) as f32 / end.width.max(1) as f32,
        rect.height.max(1) as f32 / end.height.max(1) as f32,
    )
}

fn should_capture_still(
    popin: bool,
    motion: TileMotion,
    frame: Rect,
    end: Rect,
    has_still: bool,
) -> bool {
    !popin
        && motion != TileMotion::Enter
        && !has_still
        && (motion == TileMotion::Leave
            || frame.width.abs_diff(end.width) > 2
            || frame.height.abs_diff(end.height) > 2)
}

fn tile_waits_for_pixels(motion: TileMotion, frame: Rect, end: Rect, has_still: bool) -> bool {
    !has_still
        && (motion == TileMotion::Enter || frame.width < end.width || frame.height < end.height)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum TileMotion {
    Enter,
    Leave,
    Resize,
}

impl ResizeScene {
    pub(super) fn needs_snapshot(&self) -> bool {
        self.tiles.values().any(|tile| tile.fresh_still)
    }

    pub(super) fn waiting_gpu_tiles(&self) -> Vec<WindowId> {
        self.tiles
            .iter()
            .filter_map(|(&window, tile)| {
                (tile.needs_gpu_wait() && !tile.gpu_ready).then_some(window)
            })
            .collect()
    }

    pub(super) fn mark_pending_gpu_ready(&mut self, id: WindowId) -> bool {
        if !self.phase.is_pending_start() {
            return false;
        }
        let Some(tile) = self.tiles.get_mut(&id) else {
            return false;
        };
        tile.gpu_ready = true;
        self.phase.mark_tile_ready(id)
    }

    pub(super) fn probe_targets(
        &self,
        hwnd_by_window: &HashMap<WindowId, isize>,
        deadline_ns: u64,
    ) -> Vec<ProbeTarget> {
        self.tiles
            .iter()
            .filter_map(|(&window, tile)| {
                let saved = tile.still.as_ref()?;
                tile.fade.as_ref()?;
                if tile.handoff_policy() == HandoffPolicy::Shrink || tile.gpu_ready {
                    return None;
                }
                let should_probe = match &self.phase {
                    ScenePhase::PendingStart { .. } => true,
                    ScenePhase::Animating => {
                        tile.handoff.as_ref().is_some_and(HandoffState::is_waiting)
                    }
                    ScenePhase::StaticFallback => false,
                };
                if !should_probe {
                    return None;
                }
                let &hwnd = hwnd_by_window.get(&window)?;
                Some(ProbeTarget {
                    generation: self.generation,
                    window,
                    hwnd,
                    old_width: saved.frame.width,
                    old_height: saved.frame.height,
                    target_width: tile.end_rect.width,
                    target_height: tile.end_rect.height,
                    deadline_ns,
                })
            })
            .collect()
    }

    pub(super) fn position(
        &mut self,
        id: WindowId,
        rect: Rect,
        alpha: u8,
        now_ns: u64,
        duration_ns: u64,
    ) -> Result<()> {
        let tile = self.tiles.get_mut(&id).ok_or(E_FAIL)?;
        unsafe {
            tile.group.SetOffsetX2((rect.x - self.area.x) as f32)?;
            tile.group.SetOffsetY2((rect.y - self.area.y) as f32)?;
            if tile.popin_scale.is_some() {
                tile.clip
                    .SetRight2(rect.width.max(tile.end_rect.width) as f32)?;
                tile.clip
                    .SetBottom2(rect.height.max(tile.end_rect.height) as f32)?;
            } else {
                tile.clip.SetRight2(rect.width as f32)?;
                tile.clip.SetBottom2(rect.height as f32)?;
            }
            if let Some(transform) = &tile.popin_scale {
                let (sx, sy) = popin_scale_factors(rect, tile.end_rect);
                transform.SetScaleX2(sx)?;
                transform.SetScaleY2(sy)?;
            }
            if let Some(effect) = &tile.group_fade {
                effect.SetOpacity2(f32::from(alpha) / 255.0)?;
            }
            if let Some(saved) = &tile.still {
                let zoom = if should_scale_still(tile.kind) {
                    cover_scale(saved.frame, rect)
                } else {
                    1.0
                };
                saved.scale.SetScaleX2(zoom)?;
                saved.scale.SetScaleY2(zoom)?;
            }
            if let Some((end, transform)) = &tile.live_scale {
                let zoom = cover_scale(*end, rect);
                transform.SetScaleX2(zoom)?;
                transform.SetScaleY2(zoom)?;
            }
            if let Some(effect) = &tile.fade {
                let policy = tile.handoff_policy();
                if tile.gpu_ready && policy != HandoffPolicy::Shrink {
                    tile.handoff = Some(HandoffState::Live);
                    effect.SetOpacity2(0.0)?;
                } else {
                    let handoff = tile
                        .handoff
                        .get_or_insert_with(|| HandoffState::new(now_ns, duration_ns, policy));
                    let _ = handoff.poll_transition(now_ns);
                    effect.SetOpacity2(handoff.opacity(now_ns))?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn commit(&self) -> Result<()> {
        unsafe {
            self.target.handle.SetRoot(&self.root)?;
            self.target.device.Commit()
        }
    }
}

impl SlideDevice {
    pub(super) fn resize_scene(
        &self,
        dest: isize,
        area: Rect,
        generation: u64,
        previous: Option<&ResizeScene>,
        slide: Option<&SharedSlide>,
    ) -> Result<ResizeScene> {
        let dest = HWND(dest as *mut _);
        let target = match (previous, slide) {
            (Some(old), _) => old.target.clone(),
            (_, Some(slide)) => slide.target.clone(),
            _ => self.new_target(dest)?,
        };
        let shell = unsafe { GetShellWindow() };
        let bounds = Win32Backend::new()
            .extended_frame_bounds(shell.0 as isize)
            .ok_or(E_FAIL)?;
        let crop = compute_desktop_background_crop(bounds, area).ok_or(E_FAIL)?;
        let (wallpaper, thumb) = self.thumbnail(
            dest,
            shell,
            crop.source_crop,
            area.width,
            area.height,
            false,
        )?;
        let root = unsafe { self.device.CreateVisual() }?;
        unsafe {
            root.AddVisual(&wallpaper, false, None)?;
        }
        Ok(ResizeScene {
            generation,
            waiting_for_pixels: false,
            phase: ScenePhase::StaticFallback,
            root,
            target,
            _wallpaper: thumb,
            destination: dest,
            area,
            tiles: HashMap::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn attach_tile(
        &self,
        scene: &mut ResizeScene,
        previous: Option<&mut ResizeScene>,
        source: isize,
        id: WindowId,
        start: Pose,
        end: Pose,
        motion: TileMotion,
    ) -> Result<()> {
        let raw = Win32Backend::raw_window_rect(source).ok_or(E_FAIL)?;
        let frame = Win32Backend::new()
            .extended_frame_bounds(source)
            .ok_or(E_FAIL)?;
        if frame.is_empty() || end.rect.is_empty() {
            return Err(E_FAIL.into());
        }
        let group = unsafe { self.device.CreateVisual() }?;
        let clip = unsafe { self.device.CreateRectangleClip() }?;
        let image = |rect: Rect, frozen| {
            let crop = Rect::new(
                (frame.x - raw.x).max(0),
                (frame.y - raw.y).max(0),
                rect.width,
                rect.height,
            );
            self.thumbnail(
                scene.destination,
                HWND(source as *mut _),
                crop,
                rect.width,
                rect.height,
                frozen,
            )
        };
        unsafe {
            clip.SetLeft2(0.0)?;
            clip.SetTop2(0.0)?;
            group.SetClip(&clip)?;
            // With a null reference, false appends above existing children.
            // The controller submits the focused tile last.
            scene.root.AddVisual(&group, false, None)?;
        }
        let popin = start.alpha != end.alpha;
        let leaving = motion == TileMotion::Leave;
        let kind = ResizeKind::between(frame, end.rect, motion);
        let mut fade = None;
        let mut live_scale = None;
        let mut popin_scale = None;
        let mut group_fade = None;
        if popin {
            let effect = unsafe { self.device.CreateEffectGroup()? };
            unsafe {
                effect.SetOpacity2(f32::from(start.alpha) / 255.0)?;
                group.SetEffect(&effect)?;
            }
            group_fade = Some(effect);
        }
        let live = if leaving {
            None
        } else {
            let (base, handle) = image(end.rect, false)?;
            if popin {
                let transform = unsafe { self.device.CreateScaleTransform()? };
                unsafe { base.SetTransform(&transform)? };
                popin_scale = Some(transform);
            } else if kind == ResizeKind::Reshape {
                // When one axis shrinks while the other grows, neither image
                // covers the intermediate clip at native size. Scale the live
                // image back to 1:1 as its short edge reaches the final size.
                let transform = unsafe { self.device.CreateScaleTransform()? };
                unsafe { base.SetTransform(&transform)? };
                live_scale = Some((end.rect, transform));
            }
            unsafe { group.AddVisual(&base, false, None)? };
            Some(handle)
        };

        // Reversing a shrink before WM_DPICHANGED finishes can leave the
        // live image too small. Reuse this display's original full-size image.
        let mut still = None;
        let mut fresh_still = false;
        if !popin
            && let Some(old) = previous.and_then(|tree| tree.tiles.get_mut(&id))
            && old
                .still
                .as_ref()
                .is_some_and(|saved| kind.reuse(saved.frame, frame, end.rect, leaving))
            && let Some(saved) = old.still.take()
        {
            unsafe {
                old.group.RemoveVisual(&saved.visual)?;
            }
            still = Some(saved);
        }
        // DWM ignores crop updates on frozen sources. Clip the parent instead.
        if should_capture_still(popin, motion, frame, end.rect, still.is_some()) {
            let (visual, handle) = image(frame, true)?;
            let scale = unsafe { self.device.CreateScaleTransform()? };
            unsafe {
                visual.SetTransform(&scale)?;
            }
            still = Some(Still {
                frame,
                visual,
                scale,
                _image: handle,
            });
            fresh_still = true;
        }
        if let Some(saved) = &still {
            unsafe {
                group.AddVisual(&saved.visual, false, None)?;
                if leaving {
                    saved.visual.SetEffect(None)?;
                } else {
                    let effect = self.device.CreateEffectGroup()?;
                    saved.visual.SetEffect(&effect)?;
                    fade = Some(effect);
                }
            }
        }
        let still_covers_end = still
            .as_ref()
            .is_some_and(|saved| still_covers_end_rect(saved.frame, end.rect));
        scene.waiting_for_pixels |= tile_waits_for_pixels(motion, frame, end.rect, still.is_some());
        scene.tiles.insert(
            id,
            ResizeTile {
                group,
                clip,
                _live: live,
                still,
                fresh_still,
                still_covers_end,
                gpu_ready: false,
                fade,
                handoff: None,
                kind,
                live_scale,
                start_alpha: start.alpha,
                end_alpha: end.alpha,
                end_rect: end.rect,
                group_fade,
                popin_scale,
            },
        );
        Ok(())
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = unsafe { DwmUnregisterThumbnail(self.0) };
        }
    }
}

pub(super) struct SharedSlide {
    target: Rc<CompositionTarget>,
    wallpaper: Thumbnail,
    strip: IDCompositionVisual2,
    sources: Vec<(WindowId, IDCompositionVisual2, Thumbnail)>,
}

impl SharedSlide {
    pub(super) fn remove_source(&mut self, window: WindowId) -> Result<bool> {
        if let Some(index) = self.sources.iter().position(|(id, _, _)| *id == window) {
            let (_, visual, _thumbnail) = self.sources.swap_remove(index);
            if self.sources.is_empty() {
                return Ok(false);
            }
            unsafe {
                self.strip.RemoveVisual(&visual)?;
                self.target.device.Commit()?;
            }
        }
        Ok(true)
    }
}

// Windows accepts only one target per overlay. Slides and resizes can
// interrupt each other while the old visual tree is still on screen.
struct CompositionTarget {
    device: IDCompositionDesktopDevice,
    handle: IDCompositionTarget,
}

impl Drop for CompositionTarget {
    fn drop(&mut self) {
        unsafe {
            let _ = self.handle.SetRoot(None);
            let _ = self.device.Commit();
        }
    }
}

impl SlideDevice {
    fn new_target(&self, dest: HWND) -> Result<Rc<CompositionTarget>> {
        Ok(Rc::new(CompositionTarget {
            device: self.device.clone(),
            handle: unsafe { self.device.CreateTargetForHwnd(dest, true) }?,
        }))
    }

    pub(super) fn fallback(err: windows::core::Error) {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| {
            eprintln!("DirectComposition slide unavailable, using DWM thumbnails: {err}")
        });
    }

    pub(super) fn new(origin: Instant) -> Result<Self> {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        unsafe { RtlGetVersion(&mut version) }.ok()?;
        if !cfg!(target_arch = "x86_64") || version.dwBuildNumber != 26300 {
            return Err(E_FAIL.into());
        }
        // dwmapi is already imported by the regular thumbnail renderer.
        let dwm = unsafe { GetModuleHandleW(w!("dwmapi.dll")) }?;
        let proc = unsafe { GetProcAddress(dwm, PCSTR(147usize as *const u8)) }.ok_or(E_FAIL)?;
        let create = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateShared>(proc)
        };
        let gpu = D3d11Context::new().map_err(|_| E_FAIL)?;
        let device = unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }?;
        Ok(Self {
            device,
            create,
            origin,
        })
    }

    fn thumbnail(
        &self,
        dest: HWND,
        source: HWND,
        crop: Rect,
        width: i32,
        height: i32,
        frozen: bool,
    ) -> Result<(IDCompositionVisual2, Thumbnail)> {
        let mut props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE
                | DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_ENABLE3D
                | if frozen { DWM_TNP_FREEZE } else { 0 },
            rcSource: RECT {
                left: crop.x,
                top: crop.y,
                right: crop.right(),
                bottom: crop.bottom(),
            },
            rcDestination: RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
        };
        let mut thumb = Thumbnail(0);
        let mut raw = std::ptr::null_mut();
        let hr = unsafe {
            (self.create)(
                dest,
                source,
                0,
                &mut props,
                self.device.as_raw(),
                &mut raw,
                &mut thumb.0,
            )
        };
        hr.ok()?;
        if raw.is_null() {
            return Err(E_FAIL.into());
        }
        // The private ABI returns an owned COM pointer without an IID.
        // Query the interface rather than assuming a particular visual vtable.
        let visual = unsafe { IUnknown::from_raw(raw) };
        if thumb.0 == 0 {
            return Err(E_FAIL.into());
        }
        Ok((visual.cast()?, thumb))
    }

    pub(super) fn last_frame_ns(&self) -> Option<u64> {
        let stats = unsafe { self.device.GetFrameStatistics() }.ok()?;
        frame_time_ns(
            self.origin.elapsed().as_nanos() as u64,
            stats.timeFrequency,
            stats.currentTime,
            stats.lastFrameTime,
        )
    }

    pub(super) fn begin_time_at(&self, start_ns: u64) -> Result<i64> {
        let stats = unsafe { self.device.GetFrameStatistics() }?;
        let now = self.origin.elapsed().as_nanos() as u64;
        if stats.timeFrequency <= 0 || stats.currentTime <= 0 {
            return Err(E_FAIL.into());
        }
        let delta_ns = i128::from(start_ns) - i128::from(now);
        let ticks = (delta_ns as f64 * stats.timeFrequency as f64 / 1e9).round() as i64;
        stats.currentTime.checked_add(ticks).ok_or(E_FAIL.into())
    }

    pub(super) fn begin_time(&self, timing: SlideTiming) -> Result<i64> {
        let now = self.origin.elapsed().as_nanos() as u64;
        if now.saturating_sub(timing.start_ns) >= timing.duration_ns {
            return Err(E_FAIL.into());
        }
        self.begin_time_at(timing.start_ns)
    }

    pub(super) fn apply_fade(
        &self,
        effect: &IDCompositionEffectGroup,
        start_ns: u64,
        fade_ns: u64,
    ) -> Result<()> {
        if fade_ns == 0 {
            unsafe { effect.SetOpacity2(0.0)? };
            return Ok(());
        }
        let fade_s = fade_ns as f64 / 1e9;
        let begin = self.begin_time_at(start_ns)?;
        let opacity = unsafe { self.device.CreateAnimation() }?;
        unsafe {
            opacity.SetAbsoluteBeginTime(begin)?;
            opacity.AddCubic(0.0, 1.0, (-1.0 / fade_s) as f32, 0.0, 0.0)?;
            opacity.End(fade_s, 0.0)?;
            effect.SetOpacity(&opacity)?;
        }
        Ok(())
    }

    pub(super) fn mark_tile_ready(
        &self,
        scene: &mut ResizeScene,
        id: WindowId,
        now_ns: u64,
    ) -> Result<bool> {
        let Some(tile) = scene.tiles.get_mut(&id) else {
            return Ok(false);
        };
        let (Some(handoff), Some(effect)) = (&mut tile.handoff, &tile.fade) else {
            return Ok(false);
        };
        if let Some((start_ns, fade_ns)) = handoff.mark_ready(now_ns) {
            self.apply_fade(effect, start_ns, fade_ns)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn poll_scene_handoffs(&self, scene: &mut ResizeScene, now_ns: u64) -> Result<bool> {
        let mut dirty = false;
        for tile in scene.tiles.values_mut() {
            let (Some(handoff), Some(effect)) = (&mut tile.handoff, &tile.fade) else {
                continue;
            };
            if let Some((start_ns, fade_ns)) = handoff.poll_transition(now_ns) {
                self.apply_fade(effect, start_ns, fade_ns)?;
                dirty = true;
            }
        }
        Ok(dirty)
    }

    pub(super) fn commit(&self) -> Result<()> {
        unsafe { self.device.Commit() }
    }

    pub(super) fn finish_snapshot(&self) -> Result<()> {
        unsafe { self.device.WaitForCommitCompletion() }
    }

    fn animation(
        &self,
        timing: SlideTiming,
        begin: i64,
        from: f32,
        to: f32,
    ) -> Result<IDCompositionAnimation> {
        let animation = unsafe { self.device.CreateAnimation() }?;
        unsafe {
            animation.SetAbsoluteBeginTime(begin)?;
        }
        for i in 0..SEGMENTS {
            let (offset, [c0, c1, c2, c3]) = segment(timing, from, to, i);
            unsafe {
                animation.AddCubic(offset, c0, c1, c2, c3)?;
            }
        }
        unsafe {
            animation.End(timing.duration_ns as f64 / 1e9, to)?;
        }
        Ok(animation)
    }

    fn translation(
        &self,
        timing: SlideTiming,
        begin: i64,
        delta: i32,
    ) -> Result<IDCompositionAnimation> {
        self.animation(timing, begin, 0.0, delta as f32)
    }

    // The static first frame has already been committed. Bind only values
    // that move, and let every tile and display share the same QPC epoch.
    pub(super) fn animate_tile(
        &self,
        scene: &mut ResizeScene,
        id: WindowId,
        from: Rect,
        to: Rect,
        timing: SlideTiming,
        begin: i64,
    ) -> Result<()> {
        let tile = scene.tiles.get_mut(&id).ok_or(E_FAIL)?;
        let tween = |a: i32, b: i32| self.animation(timing, begin, a as f32, b as f32);
        let area = scene.area;
        unsafe {
            if from.x != to.x {
                tile.group
                    .SetOffsetX(&tween(from.x - area.x, to.x - area.x)?)?;
            }
            if from.y != to.y {
                tile.group
                    .SetOffsetY(&tween(from.y - area.y, to.y - area.y)?)?;
            }
            if tile.popin_scale.is_some() {
                tile.clip
                    .SetRight2(from.width.max(to.width).max(tile.end_rect.width) as f32)?;
                tile.clip
                    .SetBottom2(from.height.max(to.height).max(tile.end_rect.height) as f32)?;
            } else {
                if from.width != to.width {
                    tile.clip.SetRight(&tween(from.width, to.width)?)?;
                }
                if from.height != to.height {
                    tile.clip.SetBottom(&tween(from.height, to.height)?)?;
                }
            }
            if let Some(transform) = &tile.popin_scale {
                let (sx0, sy0) = popin_scale_factors(from, tile.end_rect);
                let (sx1, sy1) = popin_scale_factors(to, tile.end_rect);
                if sx0 != sx1 {
                    transform.SetScaleX(&self.animation(timing, begin, sx0, sx1)?)?;
                } else {
                    transform.SetScaleX2(sx1)?;
                }
                if sy0 != sy1 {
                    transform.SetScaleY(&self.animation(timing, begin, sy0, sy1)?)?;
                } else {
                    transform.SetScaleY2(sy1)?;
                }
            }
            if let Some(effect) = &tile.group_fade {
                let a0 = f32::from(tile.start_alpha) / 255.0;
                let a1 = f32::from(tile.end_alpha) / 255.0;
                if a0 != a1 {
                    effect.SetOpacity(&self.animation(timing, begin, a0, a1)?)?;
                } else {
                    effect.SetOpacity2(a1)?;
                }
            }
            if let Some(saved) = &tile.still {
                if should_scale_still(tile.kind) {
                    let a = cover_scale(saved.frame, from);
                    let b = cover_scale(saved.frame, to);
                    if a != b {
                        let scale = self.animation(timing, begin, a, b)?;
                        saved.scale.SetScaleX(&scale)?;
                        saved.scale.SetScaleY(&scale)?;
                    } else {
                        saved.scale.SetScaleX2(a)?;
                        saved.scale.SetScaleY2(a)?;
                    }
                } else {
                    saved.scale.SetScaleX2(1.0)?;
                    saved.scale.SetScaleY2(1.0)?;
                }
            }
            if let Some((end, transform)) = &tile.live_scale {
                let a = cover_scale(*end, from);
                let b = cover_scale(*end, to);
                if a != b {
                    let scale = self.animation(timing, begin, a, b)?;
                    transform.SetScaleX(&scale)?;
                    transform.SetScaleY(&scale)?;
                } else {
                    transform.SetScaleX2(a)?;
                    transform.SetScaleY2(a)?;
                }
            }
            if let Some(effect) = &tile.fade {
                let policy = tile.handoff_policy();
                if policy == HandoffPolicy::Shrink {
                    if let Some((hold_s, dur_s, slope)) = shrink_opacity_ramp(timing.duration_ns) {
                        let opacity = self.device.CreateAnimation()?;
                        opacity.SetAbsoluteBeginTime(begin)?;
                        opacity.AddCubic(0.0, 1.0, 0.0, 0.0, 0.0)?;
                        opacity.AddCubic(hold_s, 1.0, slope, 0.0, 0.0)?;
                        opacity.End(dur_s, 0.0)?;
                        effect.SetOpacity(&opacity)?;
                    } else {
                        effect.SetOpacity2(0.0)?;
                    }
                    tile.handoff = None;
                } else if tile.gpu_ready {
                    effect.SetOpacity2(0.0)?;
                    tile.handoff = Some(HandoffState::Live);
                } else {
                    effect.SetOpacity2(1.0)?;
                    tile.handoff = Some(HandoffState::new(
                        timing.start_ns,
                        timing.duration_ns,
                        policy,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Workspace slides share a parent transform. Swaps share only a clock.
    pub(super) fn start(
        &self,
        dest: isize,
        area: Rect,
        timeline: &MotionTimeline,
        handles: &HashMap<WindowId, isize>,
        timing: SlideTiming,
        current: &mut Option<SharedSlide>,
    ) -> Result<bool> {
        let swap = !timeline.is_workspace_slide();
        let first = timeline.slide_targets().next().ok_or(E_FAIL)?;
        let dx = first
            .end
            .rect
            .x
            .checked_sub(first.start.rect.x)
            .ok_or(E_FAIL)?;
        if !swap
            && (dx == 0
                || timeline
                    .slide_targets()
                    .any(|t| t.start.alpha != 255 || t.start.shifted(dx, 0) != t.end))
        {
            return Ok(false);
        }
        let dest = HWND(dest as *mut _);
        let device = &self.device;
        // Keep the previous tree attached until its replacement can be committed.
        let target = match current.as_ref() {
            Some(slide) => slide.target.clone(),
            None => self.new_target(dest)?,
        };
        let mut sources = Vec::with_capacity(timeline.track_count());
        let backend = Win32Backend::new();
        let shell = unsafe { GetShellWindow() };
        let bounds = backend
            .extended_frame_bounds(shell.0 as isize)
            .ok_or(E_FAIL)?;
        let crop = compute_desktop_background_crop(bounds, area).ok_or(E_FAIL)?;
        let (wallpaper, background) = self.thumbnail(
            dest,
            shell,
            crop.source_crop,
            area.width,
            area.height,
            false,
        )?;
        let root = unsafe { device.CreateVisual() }?;
        let strip = unsafe { device.CreateVisual() }?;
        unsafe {
            root.AddVisual(&wallpaper, false, None)?;
            root.AddVisual(&strip, true, &wallpaper)?;
        }
        let begin = self.begin_time(timing)?;
        for track in timeline.slide_targets() {
            let &hwnd = handles.get(&track.window).ok_or(E_FAIL)?;
            let raw = Win32Backend::raw_window_rect(hwnd).ok_or(E_FAIL)?;
            let visible = backend.extended_frame_bounds(hwnd).ok_or(E_FAIL)?;
            let start = track.start.rect;
            let crop = Rect::new(
                (visible.x - raw.x).max(0),
                (visible.y - raw.y).max(0),
                visible.width,
                visible.height,
            );
            if crop.is_empty() || start.is_empty() {
                return Err(E_FAIL.into());
            }
            let (visual, thumb) = self.thumbnail(
                dest,
                HWND(hwnd as *mut _),
                crop,
                start.width,
                start.height,
                false,
            )?;
            unsafe {
                visual.SetOffsetX2((start.x - area.x) as f32)?;
                visual.SetOffsetY2((start.y - area.y) as f32)?;
            }
            // A swap translates each app independently. A workspace slide
            // animates their shared parent instead.
            let layer = if swap {
                let layer = unsafe { device.CreateVisual() }?;
                unsafe {
                    layer.AddVisual(&visual, false, None)?;
                }
                let dx = track.end.rect.x - start.x;
                let dy = track.end.rect.y - start.y;
                if dx != 0 {
                    let motion = self.translation(timing, begin, dx)?;
                    unsafe {
                        layer.SetOffsetX(&motion)?;
                    }
                }
                if dy != 0 {
                    let motion = self.translation(timing, begin, dy)?;
                    unsafe {
                        layer.SetOffsetY(&motion)?;
                    }
                }
                layer
            } else {
                visual
            };
            unsafe {
                strip.AddVisual(&layer, false, None)?;
            }
            sources.push((track.window, layer, thumb));
        }

        if !swap {
            let animation = self.translation(timing, begin, dx)?;
            unsafe {
                strip.SetOffsetX(&animation)?;
            }
        }
        unsafe {
            target.handle.SetRoot(&root)?;
            device.Commit()?;
        }
        if let Some(slide) = current {
            slide.sources = sources;
            slide.strip = strip;
            slide.wallpaper = background;
        } else {
            *current = Some(SharedSlide {
                target,
                wallpaper: background,
                strip,
                sources,
            });
        }
        Ok(true)
    }
}

// The last composed frame can target a future presentation. Convert the signed
// QPC delta, discarding stale samples outside two 60 Hz refresh intervals.
fn frame_time_ns(elapsed_ns: u64, frequency: i64, current: i64, frame: i64) -> Option<u64> {
    if frequency <= 0 || current <= 0 || frame <= 0 {
        return None;
    }
    let offset = i128::from(frame - current) * 1_000_000_000 / i128::from(frequency);
    if offset.abs() > 33_333_334 {
        return None;
    }
    elapsed_ns.checked_add_signed(offset as i64)
}

// DComp takes cubics in seconds. Match position and velocity at each knot.
const SEGMENTS: usize = 32;

fn segment(timing: SlideTiming, from: f32, to: f32, i: usize) -> (f64, [f32; 4]) {
    let dx = f64::from(to) - f64::from(from);
    let duration = timing.duration_ns as f64 / 1e9;
    let step = duration / SEGMENTS as f64;
    let a = i as f64 / SEGMENTS as f64;
    let b = (i + 1) as f64 / SEGMENTS as f64;
    let x = timing.sample(a) * dx;
    let delta = timing.sample(b) * dx - x;
    let v0 = timing.derivative(a) * dx / duration;
    let v1 = timing.derivative(b) * dx / duration;
    let c2 = (3.0 * delta / step - 2.0 * v0 - v1) / step;
    let c3 = (v0 + v1 - 2.0 * delta / step) / (step * step);
    (
        a * duration,
        [
            (f64::from(from) + x) as f32,
            v0 as f32,
            c2 as f32,
            c3 as f32,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Easing, MotionConfig, MotionSection};
    use crate::timeline::{FrameStatus, Pose, TrackTarget, TransitionKind};

    #[test]
    fn handoff_policy_mapping_and_dynamic_ramp_complete_inside_move() {
        assert_eq!(ResizeKind::Live.handoff_policy(), HandoffPolicy::Grow);
        assert_eq!(ResizeKind::Reshape.handoff_policy(), HandoffPolicy::Reshape);
        assert_eq!(ResizeKind::Shrink.handoff_policy(), HandoffPolicy::Shrink);

        for ms in [1, 50, 105, 240, 310, 520, 2000] {
            let duration_ns = ms * 1_000_000;
            for kind in [ResizeKind::Live, ResizeKind::Shrink, ResizeKind::Reshape] {
                let mut state = HandoffState::new(0, duration_ns, kind.handoff_policy());
                assert!(state.is_waiting());
                assert_eq!(state.opacity(0), 1.0);
                // Force timeout fallback and verify linear ramp (or clean cut) finishes by duration_ns.
                let (fade_start, fade_ns) = state
                    .poll_transition(duration_ns)
                    .expect("handoff transitions on or before duration end");
                if fade_ns == 0 {
                    assert_eq!(state, HandoffState::Live);
                    assert_eq!(state.opacity(fade_start), 0.0);
                } else {
                    let fade_s = fade_ns as f64 / 1e9;
                    let slope = (-1.0 / fade_s) as f32;
                    for step in 0..=20 {
                        let elapsed_ns = fade_ns * step / 20;
                        let expected =
                            (1.0 + slope * (elapsed_ns as f64 / 1e9) as f32).clamp(0.0, 1.0);
                        assert!((state.opacity(fade_start + elapsed_ns) - expected).abs() < 1e-4);
                    }
                    assert_eq!(state.opacity(fade_start + fade_ns), 0.0);
                }
            }
        }
    }

    #[test]
    fn growth_captures_frozen_still_and_avoids_pixel_wait() {
        let small = Rect::new(1494, 32, 1354, 1736);
        let large = Rect::new(119, 32, 2729, 1736);

        // Single-monitor growing tile captures a fresh still and does not stall for pixels.
        let capture = should_capture_still(false, TileMotion::Resize, small, large, false);
        assert!(capture);
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            large,
            capture
        ));

        // Cross-monitor entering tile skips frozen still and waits one refresh for pixels.
        let enter_capture = should_capture_still(false, TileMotion::Enter, small, large, false);
        assert!(!enter_capture);
        assert!(tile_waits_for_pixels(
            TileMotion::Enter,
            small,
            large,
            enter_capture
        ));

        // Opening pop-in skips frozen still.
        assert!(!should_capture_still(
            true,
            TileMotion::Resize,
            small,
            large,
            false
        ));

        // Pure translation (<=2px size delta) skips frozen still and does not wait for pixels.
        let translated = Rect::new(119, 32, 1354, 1736);
        let move_capture =
            should_capture_still(false, TileMotion::Resize, small, translated, false);
        assert!(!move_capture);
        assert!(!tile_waits_for_pixels(
            TileMotion::Resize,
            small,
            translated,
            move_capture
        ));
    }

    #[test]
    fn popin_scale_maps_inset_pose_to_native_size_without_clipping() {
        let end = Rect::new(119, 32, 1354, 1736);
        let start = Pose::enter_popin(end);
        assert_eq!(start.alpha, 0);
        let (sx0, sy0) = popin_scale_factors(start.rect, end);
        assert!((sx0 - 0.87).abs() < 0.01);
        assert!((sy0 - 0.87).abs() < 0.01);
        assert!(((end.width as f32 * sx0) - start.rect.width as f32).abs() < 0.01);
        assert!(((end.height as f32 * sy0) - start.rect.height as f32).abs() < 0.01);
        assert_eq!(popin_scale_factors(end, end), (1.0, 1.0));
    }

    #[test]
    fn growth_uses_live_pixels_and_only_reuses_a_matching_reversal() {
        let end = Rect::new(119, 32, 2729, 1736);
        for old in [
            Rect::new(1494, 32, 1354, 1736),
            Rect::new(119, 32, 2729, 858),
            Rect::new(119, 32, 895, 858),
        ] {
            let kind = ResizeKind::between(old, end, TileMotion::Resize);
            assert_eq!(kind, ResizeKind::Live);
            assert!(!kind.reuse(old, old, end, false));
            assert!(kind.reuse(end, old, end, false));
            assert!(!kind.reuse(end, old, end, true));
        }
    }

    #[test]
    fn column_and_row_cover_the_clip_in_both_directions() {
        let column = Rect::new(1953, 32, 895, 1736);
        let row = Rect::new(119, 32, 2729, 858);
        for (from, to) in [(column, row), (row, column)] {
            assert_eq!(
                ResizeKind::between(from, to, TileMotion::Resize),
                ResizeKind::Reshape
            );
            assert_eq!(
                ResizeKind::between(from, to, TileMotion::Enter),
                ResizeKind::Live
            );
            for i in 0..=60 {
                let t = i as f64 / 60.;
                let clip = Pose::interpolate(Pose::opaque(from), Pose::opaque(to), t).rect;
                for image in [from, to] {
                    let a = cover_scale(image, from);
                    let b = cover_scale(image, to);
                    let scale = a + (b - a) * t as f32;
                    assert!((image.width as f32 * scale).round() + 1. >= clip.width as f32);
                    assert!((image.height as f32 * scale).round() + 1. >= clip.height as f32);
                }
            }
        }
    }

    #[test]
    fn a_partial_redraw_keeps_the_old_surface_proportional_and_fills_the_clip() {
        for (width, height, w, h) in [
            (1354, 1736, 2729, 1736),
            (489, 1880, 1354, 1736),
            (2729, 858, 1354, 1736),
            (1354, 1736, 1354, 1736),
        ] {
            let old = Rect::new(0, 0, width, height);
            let end = Rect::new(0, 0, w, h);
            for i in 0..=60 {
                let clip =
                    Pose::interpolate(Pose::opaque(old), Pose::opaque(end), i as f64 / 60.).rect;
                let scale = cover_scale(old, clip);
                assert!(scale >= 1.);
                assert!((width as f32 * scale).round() >= clip.width as f32);
                assert!((height as f32 * scale).round() >= clip.height as f32);
                if i == 0 {
                    assert_eq!(scale, 1.);
                }
            }
        }
    }

    #[test]
    fn compositor_swaps_follow_the_window_curve_and_reverse_at_the_composed_position() {
        let mut timeline = MotionTimeline::with_capacity(2);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: Easing::Linear,
            workspace_easing: Easing::EaseOut,
            reflow_or_swap_ms: 300,
            ..MotionSection::DEFAULT
        });
        let area = Rect::new(105, 18, 2757, 1764);
        let a = Pose::opaque(Rect::new(119, 32, 1354, 1736));
        let b = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
        let tile = |id, start, end| TrackTarget {
            window: WindowId(id),
            start,
            end,
            native_scale: false,
        };
        timeline.start_or_retarget(
            1,
            0,
            TransitionKind::ReflowOrSwap,
            &[tile(1, a, b), tile(2, b, a)],
        );
        let timing = timeline.swap_timing(area, Some(120), true).unwrap();
        assert_eq!(timing.sample(0.25), 0.25);
        assert!(
            timeline
                .swap_timing(Rect::new(-1022, 10, 1012, 1900), Some(60), false)
                .is_none()
        );
        timeline.sync_composed_pose(70_000_000, 75_000_000);
        timeline.start_or_retarget(
            2,
            70_000_000,
            TransitionKind::ReflowOrSwap,
            &[tile(1, b, a), tile(2, a, b)],
        );
        let start: Vec<_> = timeline.slide_targets().map(|t| t.start).collect();
        assert_eq!(
            start,
            [Pose::interpolate(a, b, 0.25), Pose::interpolate(b, a, 0.25)]
        );
        let mut frame = Vec::new();
        timeline.evaluate_frame(370_000_000, &mut frame);
        assert_eq!([frame[0].pose, frame[1].pose], [a, b]);
        timeline.start_or_retarget(
            3,
            380_000_000,
            TransitionKind::ReflowOrSwap,
            &[
                tile(1, a, b),
                tile(2, b, Pose::opaque(Rect::new(119, 32, 2729, 858))),
            ],
        );
        assert!(timeline.swap_timing(area, Some(120), true).is_none());
    }

    #[test]
    fn resize_segments_keep_the_mixed_dpi_clip_and_edges_on_one_clock() {
        let mut timeline = MotionTimeline::with_capacity(1);
        let start = Rect::new(1494, 32, 1354, 1736);
        let end = Rect::new(119, 32, 2729, 1736);
        let grow = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(start),
            end: Pose::opaque(end),
            native_scale: true,
        };
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: Easing::Balanced,
            monitor_transfer_ms: 520,
            ..MotionSection::DEFAULT
        });
        timeline.start_or_retarget(1, 0, TransitionKind::MonitorTransfer, &[grow]);
        timeline.wait_for_resize_frame(4_000_000, 60);
        let clock = timeline.resize_timing().unwrap();
        assert_eq!(clock.start_ns + clock.duration_ns, 520_000_000);
        for i in 0..120 {
            let t = i as f64 / 120.;
            let value = |a: f32, b: f32| {
                let (offset, coeffs) = segment(clock, a, b, i * SEGMENTS / 120);
                let [x, v, c, d] = coeffs.map(f64::from);
                let dt = t * clock.duration_ns as f64 / 1e9 - offset;
                x + dt * (v + dt * (c + dt * d))
            };
            let left = value(1494., 119.);
            let width = value(1354., 2729.);
            let incoming = value(2757., 14.);
            let outgoing = value(503., 1012.);
            assert!((left + width - 2848.).abs() < 0.01);
            assert!((1354. - 0.01..=2729. + 0.01).contains(&width));
            assert_eq!(
                cover_scale(end, Rect::new(0, 0, width.round() as i32, 1736)),
                1.
            );
            assert!((incoming - (2757. - 2743. * clock.sample(t))).abs() < 0.01);
            assert!((outgoing - (503. + 509. * clock.sample(t))).abs() < 0.01);
        }
        timeline.sync_composed_pose(150_000_000, 155_000_000);
        let visible = Pose::interpolate(
            grow.start,
            grow.end,
            clock.sample((155_000_000 - clock.start_ns) as f64 / clock.duration_ns as f64),
        );
        timeline.start_or_retarget(
            2,
            150_000_000,
            TransitionKind::MonitorTransfer,
            &[TrackTarget {
                start: grow.end,
                end: grow.start,
                ..grow
            }],
        );
        assert_eq!(timeline.slide_targets().next().unwrap().start, visible);
        timeline.cancel();
        assert!(timeline.resize_timing().is_none());
    }

    #[test]
    fn growth_waits_for_the_slow_display_without_moving_the_deadline() {
        let mut timeline = MotionTimeline::with_capacity(1);
        let kind = TransitionKind::MonitorTransfer;
        let mut grow = tile(0);
        grow.start.rect.width = 488;
        timeline.start_or_retarget(1, 0, kind, &[grow]);
        timeline.wait_for_resize_frame(4_000_000, 60);
        let mut frame = Vec::new();
        timeline.evaluate_frame(20_000_000, &mut frame);
        assert_eq!(frame[0].pose, grow.start);
        timeline.evaluate_frame(30_000_000, &mut frame);
        assert!(frame[0].pose.rect.width > 488);
        assert!(matches!(
            timeline.evaluate_frame(kind.duration_ns(), &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, grow.end);
    }

    fn tile(dx: i32) -> TrackTarget {
        TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(0, 0, 2757, 1764)),
            end: Pose::opaque(Rect::new(dx, 0, 2757, 1764)),
            native_scale: false,
        }
    }

    fn slide(easing: Easing, duration_ms: u64) -> MotionTimeline {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            workspace_easing: easing,
            workspace_switch_ms: duration_ms,
            compositor_slides: true,
            ..MotionSection::default()
        });
        timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
        timeline.set_slide_refresh(Some(120));
        timeline
    }

    #[test]
    fn composition_clock_accepts_signed_lead_and_rejects_stale_or_invalid_samples() {
        let ns = |frame| frame_time_ns(100_000_000, 10_000_000, 1_000_000, frame);
        assert_eq!(ns(1_168_424), Some(116_842_400));
        assert_eq!(ns(950_000), Some(95_000_000));
        assert_eq!(ns(1_000_000), Some(100_000_000));
        assert_eq!(ns(0), None);
        assert_eq!(ns(1_400_000), None);
        assert_eq!(ns(600_000), None);
        assert_eq!(frame_time_ns(0, 10_000_000, 2, 1), None);
        assert_eq!(frame_time_ns(u64::MAX, 10_000_000, 1, 2), None);
        assert_eq!(frame_time_ns(1, 0, 1, 2), None);
        assert_eq!(frame_time_ns(1, 100, -1, 2), None);
    }

    #[test]
    fn native_redirect_uses_the_composed_pose_and_preserves_deadline_and_speed() {
        // A measured reversal arrived 139.6268 ms into a 120 Hz slide. The
        // previous tree already had a frame in flight for 156.4692 ms.
        let command = 139_626_800;
        let composed = frame_time_ns(command, 10_000_000, 1_000_000, 1_168_424).unwrap();
        for destination in [0, 5514] {
            let mut tl = slide(Easing::Balanced, 500);
            let original = tl.compositor_timing(Some(120)).unwrap();
            tl.commit_slide_timing(original);
            let mut frame = Vec::new();
            tl.evaluate_frame(command - 8_333_333, &mut frame);
            let stale = frame[0].pose.rect.x;
            tl.sync_composed_pose(command, composed);
            tl.start_or_retarget(
                2,
                command,
                TransitionKind::WorkspaceSwitch,
                &[tile(destination)],
            );
            let after = tl.compositor_timing(Some(120)).unwrap();
            assert_eq!(after.start_ns, composed);
            assert_eq!(after.start_ns + after.duration_ns, command + 500_000_000);
            let t = (composed - original.start_ns) as f64 / original.duration_ns as f64;
            let start_x = tl.slide_targets().next().unwrap().start.rect.x;
            assert_eq!(start_x, (2757.0 * original.sample(t)).round() as i32);
            assert!(start_x - stale > 240);
            if destination == 5514 {
                let old_speed = original.derivative(t) * 2757.0 / original.duration_ns as f64;
                let new_speed = after.derivative(0.0) * (destination - start_x) as f64
                    / after.duration_ns as f64;
                assert!((old_speed - new_speed).abs() < 1e-12);
            }
            tl.commit_slide_timing(after);
            tl.evaluate_frame(composed, &mut frame);
            assert_eq!(frame[0].pose.rect.x, start_x);
            tl.evaluate_frame(composed + 8_333_333, &mut frame);
            let dx = frame[0].pose.rect.x - start_x;
            assert!(if destination == 0 {
                (-4..0).contains(&dx)
            } else {
                (65..=100).contains(&dx)
            });
            tl.evaluate_frame(command + 500_000_000, &mut frame);
            assert_eq!(frame[0].pose.rect.x, destination);
            assert!(!tl.is_active());
        }
    }

    #[test]
    fn future_sample_near_completion_keeps_native_tree_until_the_real_deadline() {
        let mut tl = slide(Easing::Balanced, 500);
        tl.commit_slide_timing(tl.compositor_timing(Some(120)).unwrap());
        tl.sync_composed_pose(495_000_000, 510_000_000);
        assert!(tl.is_active());
        assert_eq!(
            tl.interrupted_slide(495_000_000).next().unwrap().1,
            tile(2757).end
        );
        let mut frame = Vec::new();
        tl.evaluate_frame(500_000_000, &mut frame);
        assert!(!tl.is_active());
    }

    #[test]
    fn opt_out_cancels_the_existing_slide_and_leaves_fallback_enabled() {
        let off = MotionConfig::from_toml_str("[motion]").unwrap().motion;
        assert!(!off.compositor_slides);
        let mut timeline = slide(Easing::Balanced, 500);
        timeline.set_motion(off);
        assert!(!timeline.is_active());
        timeline.start_or_retarget(2, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
        timeline.set_slide_refresh(Some(120));
        assert!(timeline.compositor_timing(Some(120)).is_none());
        let mut frame = Vec::new();
        timeline.evaluate_frame(0, &mut frame);
        assert!(frame[0].pose.rect.x > 0);
        let on = MotionConfig::from_toml_str("[motion]\ncompositor_slides = true")
            .unwrap()
            .motion;
        timeline.set_motion(on);
        timeline.start_or_retarget(3, 0, TransitionKind::WorkspaceSwitch, &[tile(2757)]);
        assert!(timeline.compositor_timing(Some(120)).is_some());
    }

    #[test]
    fn presentation_offset_is_bounded_and_keeps_the_native_and_model_deadlines_equal() {
        for (duration_ms, hz) in [
            (500, Some(120)),
            (500, Some(60)),
            (40, Some(30)),
            (1, Some(120)),
            (500, None),
        ] {
            let mut timeline = slide(Easing::Balanced, duration_ms);
            let timing = timeline.compositor_timing(hz).unwrap();
            let end_ns = duration_ms * 1_000_000;
            assert_eq!(timing.start_ns + timing.duration_ns, end_ns);
            assert!(timing.start_ns <= (end_ns / 20).min(16_666_667));
            if hz.is_none() {
                assert_eq!(timing.start_ns, 0);
            }
            timeline.commit_slide_timing(timing);
            let mut frame = Vec::new();
            if duration_ms == 500 && hz == Some(120) {
                timeline.evaluate_frame(16_666_667, &mut frame);
                assert!((40..=45).contains(&frame[0].pose.rect.x));
            }
            assert!(matches!(
                timeline.evaluate_frame(end_ns - 1, &mut frame),
                FrameStatus::Active { .. }
            ));
            assert!(matches!(
                timeline.evaluate_frame(end_ns, &mut frame),
                FrameStatus::Completed { .. }
            ));
            assert_eq!(frame[0].pose, tile(2757).end);
        }
    }

    #[test]
    fn native_cubics_follow_the_timeline_on_fresh_and_redirected_slides() {
        for easing in [
            Easing::Balanced,
            Easing::EaseOut,
            Easing::Linear,
            Easing::Smooth,
        ] {
            let mut timeline = slide(easing, 500);
            let mut frame = Vec::new();
            let mut previous = None;
            for (generation, dest_x) in [(1, 2757), (2, 5514), (3, 0)] {
                let start_ns = (generation - 1) * 100_000_000;
                if generation > 1 {
                    timeline.start_or_retarget(
                        generation,
                        start_ns,
                        TransitionKind::WorkspaceSwitch,
                        &[tile(dest_x)],
                    );
                    timeline.set_slide_refresh(Some(120));
                }
                let timing = timeline.compositor_timing(Some(120)).unwrap();
                timeline.commit_slide_timing(timing);
                let track = timeline.slide_targets().next().unwrap();
                if let Some(last) = previous {
                    assert_eq!(track.start, last);
                    assert_eq!(timing.start_ns, start_ns);
                }
                let dx = track.end.rect.x - track.start.rect.x;
                for tick in 0..=12 {
                    let now_ns = start_ns + tick * 1_000_000_000 / 120;
                    timeline.evaluate_frame(now_ns, &mut frame);
                    let elapsed = now_ns.saturating_sub(timing.start_ns);
                    let i = elapsed * SEGMENTS as u64 / timing.duration_ns;
                    let (offset, coeffs) = segment(timing, 0., dx as f32, i as usize);
                    let t = elapsed as f64 / 1e9 - offset;
                    let [a, b, c, d] = coeffs.map(f64::from);
                    let expected = f64::from(track.start.rect.x) + a + t * (b + t * (c + t * d));
                    assert!((expected - f64::from(frame[0].pose.rect.x)).abs() < 0.51);
                    previous = Some(frame[0].pose);
                }
            }
        }
    }

    #[test]
    fn still_is_never_enlarged_during_growth_or_shrink() {
        assert!(!should_scale_still(ResizeKind::Live));
        assert!(!should_scale_still(ResizeKind::Shrink));
        assert!(should_scale_still(ResizeKind::Reshape));
    }

    #[test]
    fn shrink_handoff_holds_full_opacity_until_86_percent_for_full_portrait_motion() {
        // Shrink tiles never gate on WGC GPU readiness.
        assert_eq!(
            tile_handoff_policy(ResizeKind::Shrink, false),
            HandoffPolicy::Shrink
        );
        assert!(!tile_needs_gpu_wait(ResizeKind::Shrink, true, true, false));

        // Simulate a 60 Hz portrait shrink across typical durations (e.g. 520 ms = ~31 frames).
        for duration_ms in [120u64, 300, 520] {
            let duration_ns = duration_ms * 1_000_000;
            let (hold_s, dur_s, slope) = shrink_opacity_ramp(duration_ns).unwrap();
            assert!((hold_s - dur_s * 0.86).abs() < 1e-12);
            assert!((dur_s - duration_ms as f64 / 1000.0).abs() < 1e-12);

            let eval_ramp = |t_s: f64| -> f32 {
                if t_s < hold_s {
                    1.0
                } else if t_s >= dur_s {
                    0.0
                } else {
                    (1.0 + slope * (t_s - hold_s) as f32).clamp(0.0, 1.0)
                }
            };

            let mut state = HandoffState::new(0, duration_ns, HandoffPolicy::Shrink);
            // Early readiness signals during Shrink are ignored until 86%.
            assert_eq!(state.mark_ready(16_000_000), None);
            assert_eq!(state.mark_ready(duration_ns * 85 / 100), None);

            let hold_ns = duration_ns * 86 / 100;
            let frame_ns = 1_000_000_000u64 / 60;
            let mut full_opacity_frames = 0u32;
            let mut prev_opacity = 1.0f32;
            let mut t_ns = 0u64;
            while t_ns < hold_ns {
                let ramp_op = eval_ramp(t_ns as f64 / 1e9);
                assert_eq!(state.poll_transition(t_ns), None);
                assert_eq!(ramp_op, 1.0);
                assert_eq!(state.opacity(t_ns), 1.0);
                full_opacity_frames += 1;
                t_ns += frame_ns;
            }
            assert!(state.poll_transition(hold_ns).is_some());
            while t_ns < duration_ns {
                let ramp_op = eval_ramp(t_ns as f64 / 1e9);
                let state_op = state.opacity(t_ns);
                assert!((ramp_op - state_op).abs() < 1e-3);
                assert!(ramp_op <= prev_opacity + 1e-5);
                prev_opacity = ramp_op;
                t_ns += frame_ns;
            }
            assert_eq!(eval_ramp(dur_s), 0.0);
            if duration_ms == 520 {
                // At 60 Hz over 520 ms, >=27 frames stay at opacity 1.0 before the 86%..100% ramp.
                assert!(full_opacity_frames >= 27, "frames={full_opacity_frames}");
            }
        }
    }

    #[test]
    fn pending_start_waits_for_gpu_ready_and_launches_on_shared_deadline() {
        let mut timeline = MotionTimeline::with_capacity(2);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            window_easing: Easing::Balanced,
            reflow_or_swap_ms: 300,
            ..MotionSection::DEFAULT
        });
        let grow = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(1494, 32, 1354, 1736)),
            end: Pose::opaque(Rect::new(119, 32, 2729, 1736)),
            native_scale: false,
        };
        let shrink = TrackTarget {
            window: WindowId(2),
            start: Pose::opaque(Rect::new(119, 32, 2729, 1736)),
            end: Pose::opaque(Rect::new(119, 32, 1354, 1736)),
            native_scale: false,
        };
        let t0 = 10_000_000u64;
        timeline.start_or_retarget(7, t0, TransitionKind::ReflowOrSwap, &[grow, shrink]);

        let initial = timeline.resize_timing().unwrap();
        let original_end_ns = initial.start_ns + initial.duration_ns;
        let wait_deadline_ns = initial
            .start_ns
            .saturating_add(HandoffState::wait_cap_ns(initial.duration_ns));
        assert_eq!(wait_deadline_ns, t0 + 60_000_000);

        let mut phase = ScenePhase::PendingStart {
            wait_deadline_ns,
            waiting_tiles: vec![WindowId(1), WindowId(3)],
        };
        assert!(phase.is_pending_start());
        assert!(!phase.is_animating());

        // Non-waiting tile does not unblock launch.
        assert!(!phase.mark_tile_ready(WindowId(2)));
        // First waiting tile clears itself but second is still pending.
        assert!(phase.mark_tile_ready(WindowId(1)));
        assert!(matches!(
            &phase,
            ScenePhase::PendingStart { waiting_tiles, .. } if waiting_tiles == &[WindowId(3)]
        ));
        // Final waiting tile completes PendingStart; timeline shifts start while preserving end_ns.
        assert!(phase.mark_tile_ready(WindowId(3)));
        assert!(matches!(
            &phase,
            ScenePhase::PendingStart { waiting_tiles, .. } if waiting_tiles.is_empty()
        ));

        let ready_ns = t0 + 28_000_000;
        timeline.shift_start_keeping_deadline(ready_ns);
        let launched = timeline.resize_timing().unwrap();
        assert_eq!(launched.start_ns, ready_ns);
        assert_eq!(launched.start_ns + launched.duration_ns, original_end_ns);
        phase = ScenePhase::Animating;
        assert!(phase.is_animating());
        assert!(!phase.is_pending_start());
    }

    #[test]
    fn growth_with_cached_reversal_still_skips_gpu_wait_while_fresh_growth_waits() {
        let small = Rect::new(1494, 32, 1354, 1736);
        let large = Rect::new(119, 32, 2729, 1736);
        let near_large = Rect::new(119, 32, 2727, 1738);
        let column = Rect::new(1953, 32, 895, 1736);
        let row = Rect::new(119, 32, 2729, 858);

        // Fresh growth still is captured at `small` (does NOT cover `large`) -> Grow, waits for GPU.
        let fresh_covers_end = still_covers_end_rect(small, large);
        assert!(!fresh_covers_end);
        assert_eq!(
            tile_handoff_policy(ResizeKind::Live, fresh_covers_end),
            HandoffPolicy::Grow
        );
        assert!(tile_needs_gpu_wait(
            ResizeKind::Live,
            true,
            true,
            fresh_covers_end
        ));

        // Cached reversal still matches `large` (within <= 2 px) -> GrowCached, skips GPU wait.
        for cached in [large, near_large] {
            let covers_end = still_covers_end_rect(cached, large);
            assert!(covers_end);
            assert_eq!(
                tile_handoff_policy(ResizeKind::Live, covers_end),
                HandoffPolicy::GrowCached
            );
            assert!(!tile_needs_gpu_wait(
                ResizeKind::Live,
                true,
                true,
                covers_end
            ));
        }

        // Reshape waits for GPU; pure move / pop-in / leave (no still or no fade) never wait.
        assert_eq!(
            tile_handoff_policy(ResizeKind::Reshape, still_covers_end_rect(column, row)),
            HandoffPolicy::Reshape
        );
        assert!(tile_needs_gpu_wait(ResizeKind::Reshape, true, true, false));
        assert!(!tile_needs_gpu_wait(ResizeKind::Live, false, false, false));
        assert!(!tile_needs_gpu_wait(ResizeKind::Live, true, false, false));
    }
}

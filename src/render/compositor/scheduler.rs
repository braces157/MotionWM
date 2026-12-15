//! Compositor-clock animation scheduler and cubic Hermite curve builder.
//!
//! Synchronizes DirectComposition GPU animations across all displays onto a
//! single QPC epoch, converts `GetFrameStatistics()` into accurate current poses
//! during mid-flight interruptions, and builds piecewise $C^1$ cubic animations
//! matching `MotionTimeline`'s easing and velocity-preserving continuation curves.

use std::time::Instant;

use crate::layout::Rect;
use crate::timeline::Pose;
#[cfg(windows)]
use crate::timeline::{SlideTiming, intersect_rect};

pub const ANIMATION_SEGMENTS: usize = 32;
const FRAME_PERIOD_MIN_NS: u64 = 8_000_000;
const FRAME_PERIOD_MAX_NS: u64 = 17_000_000;

/// Converts a display refresh rate (Hz) into a clamped single-frame period (ns).
pub fn monitor_frame_period_ns(refresh_hz: Option<u32>) -> u64 {
    refresh_hz
        .filter(|&hz| hz > 1)
        .map_or(FRAME_PERIOD_MAX_NS, |hz| {
            (1_000_000_000u64 / u64::from(hz)).clamp(FRAME_PERIOD_MIN_NS, FRAME_PERIOD_MAX_NS)
        })
}

/// Computes Windows 11 `DWMWCP_ROUND` physical corner radius (`8 logical px * dpi / 96`).
pub fn window_corner_radius_px(dpi_x: u32, rounded_corners: bool) -> f32 {
    if !rounded_corners || dpi_x == 0 {
        0.0
    } else {
        8.0 * (dpi_x as f32 / 96.0)
    }
}

/// Converts DirectComposition `GetFrameStatistics()` QPC timestamps into an
/// `origin`-relative nanosecond timestamp, rejecting stale/corrupt readings.
pub fn dcomp_frame_time_ns(
    elapsed_ns: u64,
    frequency: i64,
    current_qpc: i64,
    last_frame_qpc: i64,
) -> Option<u64> {
    if frequency <= 0 || current_qpc <= 0 || last_frame_qpc <= 0 {
        return None;
    }
    let offset = i128::from(last_frame_qpc - current_qpc) * 1_000_000_000 / i128::from(frequency);
    if offset.abs() > 33_333_334 {
        return None;
    }
    elapsed_ns.checked_add_signed(offset as i64)
}

/// Display-local path for a window entering or leaving a monitor across its facing edge.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct LocalTransferPath {
    pub start: Rect,
    pub end: Rect,
    pub leaving: bool,
}

impl LocalTransferPath {
    pub fn between(area: Rect, from: Rect, to: Rect) -> Option<Self> {
        let (local, remote, leaving) = match (area.overlaps(from), area.overlaps(to)) {
            (true, false) => (from, to, true),
            (false, true) => (to, from, false),
            _ => return None,
        };
        let mut outside = local;
        if remote.right() <= area.left() {
            outside.x = area.left() - local.width;
        } else if remote.left() >= area.right() {
            outside.x = area.right();
        } else if remote.bottom() <= area.top() {
            outside.y = area.top() - local.height;
        } else {
            outside.y = area.bottom();
        }
        let (start, end) = if leaving {
            (local, outside)
        } else {
            (outside, local)
        };
        Some(Self {
            start,
            end,
            leaving,
        })
    }

    pub fn sample(self, progress: f64) -> Rect {
        Pose::interpolate(Pose::opaque(self.start), Pose::opaque(self.end), progress).rect
    }
}

#[cfg(windows)]
pub(crate) fn reshape_crop(from: Rect, to: Rect) -> Pose {
    Pose::opaque(intersect_rect(from, to).unwrap_or(to))
}

#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) enum ReshapeMotion {
    Closing(SlideTiming),
    Opening { timing: SlideTiming, turn: Pose },
}

#[cfg(windows)]
impl ReshapeMotion {
    pub(crate) fn progress(timing: SlideTiming, now: u64) -> f64 {
        let t = now.saturating_sub(timing.start_ns) as f64 / timing.duration_ns.max(1) as f64;
        timing.sample(t.min(1.))
    }

    pub(crate) fn axis_timings(
        timing: SlideTiming,
        from: Pose,
        to: Pose,
    ) -> (SlideTiming, SlideTiming) {
        (
            timing.with_reshape_axis(from.rect.width > to.rect.width),
            timing.with_reshape_axis(from.rect.height > to.rect.height),
        )
    }

    pub(crate) fn sample(self, from: Pose, to: Pose, now: u64) -> Pose {
        let (start, end, timing) = match self {
            Self::Closing(t) => (from, reshape_crop(from.rect, to.rect), t),
            Self::Opening { timing, turn } => (turn, to, timing),
        };
        let (x, y) = Self::axis_timings(timing, start, end);
        let horizontal = Pose::interpolate(start, end, Self::progress(x, now)).rect;
        let vertical = Pose::interpolate(start, end, Self::progress(y, now)).rect;
        Pose::opaque(Rect::new(
            horizontal.x,
            vertical.y,
            horizontal.width,
            vertical.height,
        ))
    }
}

#[cfg(windows)]
pub(crate) fn is_pair_reshape(
    area: Rect,
    targets: &[crate::timeline::TrackTarget],
    focused: Option<crate::layout::WindowId>,
) -> bool {
    use crate::layout::ResizeAxis::{Height, Width};

    let mut local = targets
        .iter()
        .filter(|t| area.overlaps(t.start.rect) || area.overlaps(t.end.rect));
    let (Some(a), Some(b), None) = (local.next(), local.next(), local.next()) else {
        return false;
    };
    if a.window == b.window
        || !a.native_scale
        || !b.native_scale
        || (focused != Some(a.window) && focused != Some(b.window))
    {
        return false;
    }
    for pose in [a.start, a.end, b.start, b.end] {
        let r = pose.rect;
        if pose.alpha != 255
            || r.is_empty()
            || r.left() < area.left()
            || r.top() < area.top()
            || r.right() > area.right()
            || r.bottom() > area.bottom()
        {
            return false;
        }
    }

    let bounds = area.inset(a.start.rect.x.min(b.start.rect.x) - area.x);
    let split = |x: Rect, y: Rect| {
        let outer = Rect::from_ltrb(
            x.left().min(y.left()),
            x.top().min(y.top()),
            x.right().max(y.right()),
            x.bottom().max(y.bottom()),
        );
        if outer.max_boundary_delta(bounds) > 1 || x.overlaps(y) {
            return None;
        }
        let aligned = |l: i32, r: i32| l.abs_diff(r) <= 1;
        if aligned(x.top(), y.top())
            && aligned(x.bottom(), y.bottom())
            && x.left().max(y.left()) - x.right().min(y.right()) < x.width.min(y.width)
        {
            Some(Width)
        } else if aligned(x.left(), y.left())
            && aligned(x.right(), y.right())
            && x.top().max(y.top()) - x.bottom().min(y.bottom()) < x.height.min(y.height)
        {
            Some(Height)
        } else {
            None
        }
    };
    matches!(
        (
            split(a.start.rect, b.start.rect),
            split(a.end.rect, b.end.rect)
        ),
        (Some(Width), Some(Height)) | (Some(Height), Some(Width))
    )
}

/// Evaluates one piecewise cubic Hermite segment matching position and derivative
/// at knots `i / N` and `(i + 1) / N`.
#[cfg(windows)]
pub(crate) fn cubic_segment(
    timing: crate::timeline::SlideTiming,
    from: f32,
    to: f32,
    i: usize,
) -> (f64, [f32; 4]) {
    let dx = f64::from(to) - f64::from(from);
    let duration = timing.duration_ns as f64 / 1e9;
    let step = duration / ANIMATION_SEGMENTS as f64;
    let a = i as f64 / ANIMATION_SEGMENTS as f64;
    let b = (i + 1) as f64 / ANIMATION_SEGMENTS as f64;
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

#[cfg(windows)]
pub(crate) mod win_sched {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::DirectComposition::{
        IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionEffectGroup,
    };
    use windows::core::Result;

    use crate::timeline::SlideTiming;

    pub(crate) fn last_composed_ns(
        device: &IDCompositionDesktopDevice,
        origin: Instant,
    ) -> Option<u64> {
        let stats = unsafe { device.GetFrameStatistics() }.ok()?;
        dcomp_frame_time_ns(
            origin.elapsed().as_nanos() as u64,
            stats.timeFrequency,
            stats.currentTime,
            stats.lastFrameTime,
        )
    }

    pub(crate) fn begin_qpc_at(
        device: &IDCompositionDesktopDevice,
        origin: Instant,
        start_ns: u64,
    ) -> Result<i64> {
        let stats = unsafe { device.GetFrameStatistics() }?;
        let now = origin.elapsed().as_nanos() as u64;
        if stats.timeFrequency <= 0 || stats.currentTime <= 0 {
            return Err(E_FAIL.into());
        }
        let delta_ns = i128::from(start_ns) - i128::from(now);
        let ticks = (delta_ns as f64 * stats.timeFrequency as f64 / 1e9).round() as i64;
        stats.currentTime.checked_add(ticks).ok_or(E_FAIL.into())
    }

    pub(crate) fn create_curve_animation(
        device: &IDCompositionDesktopDevice,
        timing: SlideTiming,
        begin_qpc: i64,
        from: f32,
        to: f32,
    ) -> Result<IDCompositionAnimation> {
        let anim = unsafe { device.CreateAnimation() }?;
        unsafe {
            anim.SetAbsoluteBeginTime(begin_qpc)?;
        }
        for i in 0..ANIMATION_SEGMENTS {
            let (offset, [c0, c1, c2, c3]) = cubic_segment(timing, from, to, i);
            unsafe {
                anim.AddCubic(offset, c0, c1, c2, c3)?;
            }
        }
        unsafe {
            anim.End(timing.duration_ns as f64 / 1e9, to)?;
        }
        Ok(anim)
    }

    pub(crate) fn apply_linear_opacity_ramp(
        device: &IDCompositionDesktopDevice,
        origin: Instant,
        effect: &IDCompositionEffectGroup,
        start_ns: u64,
        duration_ns: u64,
        from_alpha: f32,
        to_alpha: f32,
    ) -> Result<()> {
        if duration_ns == 0 {
            unsafe { effect.SetOpacity2(to_alpha)? };
            return Ok(());
        }
        let dur_s = duration_ns as f64 / 1e9;
        let begin = begin_qpc_at(device, origin, start_ns)?;
        let anim = unsafe { device.CreateAnimation() }?;
        unsafe {
            anim.SetAbsoluteBeginTime(begin)?;
            anim.AddCubic(
                0.0,
                from_alpha,
                ((to_alpha - from_alpha) as f64 / dur_s) as f32,
                0.0,
                0.0,
            )?;
            anim.End(dur_s, to_alpha)?;
            effect.SetOpacity(&anim)?;
        }
        Ok(())
    }

    pub(crate) fn apply_shrink_reveal_ramp(
        device: &IDCompositionDesktopDevice,
        effect: &IDCompositionEffectGroup,
        begin_qpc: i64,
        duration_ns: u64,
    ) -> Result<()> {
        if duration_ns == 0 {
            unsafe { effect.SetOpacity2(1.0)? };
            return Ok(());
        }
        let dur_s = duration_ns as f64 / 1e9;
        let hold_s = dur_s * 0.86;
        let fade_s = dur_s - hold_s;
        if hold_s <= 0.0 || fade_s <= 0.0 {
            unsafe { effect.SetOpacity2(1.0)? };
            return Ok(());
        }
        let anim = unsafe { device.CreateAnimation() }?;
        unsafe {
            anim.SetAbsoluteBeginTime(begin_qpc)?;
            anim.AddCubic(0.0, 0.0, 0.0, 0.0, 0.0)?;
            anim.AddCubic(hold_s, 0.0, (1.0 / fade_s) as f32, 0.0, 0.0)?;
            anim.End(dur_s, 1.0)?;
            effect.SetOpacity(&anim)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    mod paired {
        use super::*;
        use crate::layout::WindowId;
        use crate::timeline::TrackTarget;

        const AREA: Rect = Rect::new(105, 18, 2757, 1764);
        const LEFT: Rect = Rect::new(119, 32, 1354, 1736);
        const RIGHT: Rect = Rect::new(1494, 32, 1354, 1736);
        const TOP: Rect = Rect::new(119, 32, 2729, 858);
        const BOTTOM: Rect = Rect::new(119, 911, 2729, 857);

        fn tile(id: u32, from: Rect, to: Rect) -> TrackTarget {
            TrackTarget {
                window: WindowId(id),
                start: Pose::opaque(from),
                end: Pose::opaque(to),
                native_scale: from.width != to.width || from.height != to.height,
            }
        }

        #[test]
        fn recognizes_both_row_and_column_assignments_for_either_focus() {
            for (first, second) in [(TOP, BOTTOM), (BOTTOM, TOP)] {
                let rows = [tile(2, RIGHT, second), tile(1, LEFT, first)];
                let columns = [tile(1, first, LEFT), tile(2, second, RIGHT)];
                for focus in [Some(WindowId(1)), Some(WindowId(2))] {
                    assert!(is_pair_reshape(AREA, &rows, focus));
                    assert!(is_pair_reshape(AREA, &columns, focus));
                }
            }
        }

        #[test]
        fn same_axis_swaps_use_ordinary_window_motion_even_on_odd_splits() {
            let rows = [tile(1, TOP, BOTTOM), tile(2, BOTTOM, TOP)];
            let columns = [tile(1, LEFT, RIGHT), tile(2, RIGHT, LEFT)];
            for focus in [Some(WindowId(1)), Some(WindowId(2))] {
                assert!(!is_pair_reshape(AREA, &rows, focus));
                assert!(!is_pair_reshape(AREA, &columns, focus));
            }
        }

        #[test]
        fn rejects_unrelated_geometry_and_partial_transitions() {
            let a = tile(1, LEFT, TOP);
            let b = tile(2, RIGHT, BOTTOM);
            let reshape = |tiles: &[TrackTarget]| is_pair_reshape(AREA, tiles, Some(WindowId(1)));
            let remote = Rect::new(-1012, 20, 992, 1880);
            assert!(reshape(&[a, b, tile(3, remote, remote)]));
            assert!(!reshape(&[a]));
            assert!(!reshape(&[a, tile(1, RIGHT, BOTTOM)]));
            assert!(!reshape(&[a, b, tile(3, remote, LEFT)]));
            assert!(!reshape(&[a, tile(2, RIGHT, remote)]));
            assert!(!reshape(&[a, tile(2, RIGHT.inset(100), BOTTOM)]));
            assert!(!reshape(&[a, tile(2, LEFT, BOTTOM)]));
            assert!(!reshape(&[tile(1, LEFT, LEFT), tile(2, RIGHT, RIGHT)]));
            let wide = Rect::new(119, 32, 1500, 1736);
            let narrow = Rect::new(1640, 32, 1208, 1736);
            assert!(!reshape(&[tile(1, LEFT, wide), tile(2, RIGHT, narrow)]));
            assert!(!reshape(&[tile(1, wide, narrow), tile(2, narrow, wide)]));
            assert!(!is_pair_reshape(AREA, &[a, b], None));
            assert!(!is_pair_reshape(AREA, &[a, b], Some(WindowId(3))));
            assert!(!reshape(&[
                a,
                TrackTarget {
                    native_scale: false,
                    ..b
                }
            ]));
            let mut fading = b;
            fading.start.alpha = 128;
            assert!(!reshape(&[a, fading]));
        }
    }

    #[test]
    fn dpi_corner_radius_and_frame_period_match_physical_display_targets() {
        assert_eq!(monitor_frame_period_ns(Some(120)), 8_333_333);
        assert_eq!(monitor_frame_period_ns(Some(60)), 16_666_666);
        assert!((window_corner_radius_px(168, true) - 14.0).abs() < 0.01);
        assert!((window_corner_radius_px(120, true) - 10.0).abs() < 0.01);
        assert_eq!(window_corner_radius_px(168, false), 0.0);
    }

    #[test]
    fn frame_time_conversion_accepts_signed_lead_and_rejects_outliers() {
        assert_eq!(
            dcomp_frame_time_ns(100_000_000, 10_000_000, 1_000_000, 1_083_333),
            Some(108_333_300)
        );
        assert_eq!(
            dcomp_frame_time_ns(100_000_000, 10_000_000, 1_000_000, 1_500_000),
            None
        );
        assert_eq!(
            dcomp_frame_time_ns(100_000_000, 0, 1_000_000, 1_000_000),
            None
        );
    }

    #[test]
    fn local_transfer_path_exits_and_enters_along_facing_seam() {
        let primary = Rect::new(105, 18, 2757, 1764);
        let portrait = Rect::new(-1022, 10, 1012, 1900);
        let on_prim = Rect::new(119, 32, 1354, 1736);
        let on_port = Rect::new(-1012, 20, 992, 1880);

        let leave = LocalTransferPath::between(primary, on_prim, on_port).unwrap();
        assert!(leave.leaving);
        assert_eq!(leave.start, on_prim);
        assert_eq!(leave.end.right(), primary.left());

        let enter = LocalTransferPath::between(portrait, on_prim, on_port).unwrap();
        assert!(!enter.leaving);
        assert_eq!(enter.start.left(), portrait.right());
        assert_eq!(enter.end, on_port);
    }
}

//! Compositor-clock animation scheduler and cubic Hermite curve builder.
//!
//! Synchronizes DirectComposition GPU animations across all displays onto a
//! single QPC epoch, converts `GetFrameStatistics()` into accurate current poses
//! during mid-flight interruptions, and builds piecewise $C^1$ cubic animations
//! matching `MotionTimeline`'s easing and velocity-preserving continuation curves.

use std::time::Instant;

use crate::layout::Rect;
use crate::timeline::Pose;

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

/// Incoming offset for a complete two-tile layout on one monitor. The two
/// assignments must cover the same inset work area before and after the move.
#[cfg(windows)]
pub(crate) fn paired_slide(
    area: Rect,
    targets: &[crate::timeline::TrackTarget],
    focused: Option<crate::layout::WindowId>,
) -> Option<(i32, i32)> {
    use crate::layout::ResizeAxis::{Height, Width};

    let mut local = targets
        .iter()
        .filter(|t| area.overlaps(t.start.rect) || area.overlaps(t.end.rect));
    let (a, b) = (local.next()?, local.next()?);
    if local.next().is_some() || a.window == b.window {
        return None;
    }
    let focus = focused?;
    let (a, b) = if focus == a.window {
        (a, b)
    } else if focus == b.window {
        (b, a)
    } else {
        return None;
    };
    for pose in [a.start, a.end, b.start, b.end] {
        let r = pose.rect;
        if pose.alpha != 255
            || r.is_empty()
            || r.left() < area.left()
            || r.top() < area.top()
            || r.right() > area.right()
            || r.bottom() > area.bottom()
        {
            return None;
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
    let before = split(a.start.rect, b.start.rect)?;
    let after = split(a.end.rect, b.end.rect)?;
    if before == after {
        if a.start.rect.max_boundary_delta(b.end.rect) > 1
            || b.start.rect.max_boundary_delta(a.end.rect) > 1
            || a.start.rect.width.abs_diff(a.end.rect.width) > 1
            || a.start.rect.height.abs_diff(a.end.rect.height) > 1
        {
            return None;
        }
        // Start the incoming focused tile exactly on its old slot. The
        // opposite tile wraps around the other edge during the push.
        return Some(match after {
            Width => (a.start.rect.x - a.end.rect.x, 0),
            Height => (0, a.start.rect.y - a.end.rect.y),
        });
    }
    if !a.native_scale || !b.native_scale {
        return None;
    }

    // Enter with the already-painted left or top edge first. Identical
    // geometry must travel the same way on a cache hit and a cache miss.
    Some(match after {
        Width => (0, area.height),
        Height => (area.width, 0),
    })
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
        fn reorientation_leads_with_the_painted_edge_for_either_focus() {
            let rows = [tile(2, RIGHT, BOTTOM), tile(1, LEFT, TOP)];
            let columns = [tile(1, TOP, LEFT), tile(2, BOTTOM, RIGHT)];
            let (first, second) = (Some(WindowId(1)), Some(WindowId(2)));
            assert_eq!(paired_slide(AREA, &rows, first), Some((2757, 0)));
            assert_eq!(paired_slide(AREA, &rows, second), Some((2757, 0)));
            assert_eq!(paired_slide(AREA, &columns, first), Some((0, 1764)));
            assert_eq!(paired_slide(AREA, &columns, second), Some((0, 1764)));
        }

        #[test]
        fn swaps_push_in_the_direction_of_focus_with_odd_or_even_splits() {
            let rows = [tile(1, TOP, BOTTOM), tile(2, BOTTOM, TOP)];
            let columns = [tile(1, LEFT, RIGHT), tile(2, RIGHT, LEFT)];
            let (first, second) = (Some(WindowId(1)), Some(WindowId(2)));
            assert_eq!(paired_slide(AREA, &rows, first), Some((0, -879)));
            assert_eq!(paired_slide(AREA, &rows, second), Some((0, 879)));
            assert_eq!(paired_slide(AREA, &columns, first), Some((-1375, 0)));
            assert_eq!(paired_slide(AREA, &columns, second), Some((1375, 0)));
        }

        #[test]
        fn rejects_unrelated_geometry_and_partial_transitions() {
            let a = tile(1, LEFT, TOP);
            let b = tile(2, RIGHT, BOTTOM);
            let slide = |tiles: &[TrackTarget]| paired_slide(AREA, tiles, Some(WindowId(1)));
            let remote = Rect::new(-1012, 20, 992, 1880);
            assert_eq!(slide(&[a, b, tile(3, remote, remote)]), Some((2757, 0)));
            assert_eq!(slide(&[a, b, tile(3, remote, LEFT)]), None);
            assert_eq!(slide(&[a, tile(2, RIGHT, remote)]), None);
            assert_eq!(slide(&[a, tile(2, RIGHT.inset(100), BOTTOM)]), None);
            assert_eq!(slide(&[a, tile(2, LEFT, BOTTOM)]), None);
            assert_eq!(slide(&[tile(1, LEFT, LEFT), tile(2, RIGHT, RIGHT)]), None);
            let wide = Rect::new(119, 32, 1500, 1736);
            let narrow = Rect::new(1640, 32, 1208, 1736);
            assert_eq!(slide(&[tile(1, LEFT, wide), tile(2, RIGHT, narrow)]), None);
            assert_eq!(slide(&[tile(1, wide, narrow), tile(2, narrow, wide)]), None);
            assert_eq!(paired_slide(AREA, &[a, b], None), None);
            let mut fading = b;
            fading.start.alpha = 128;
            assert_eq!(slide(&[a, fading]), None);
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

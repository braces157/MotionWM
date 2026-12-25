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

/// A tile that waits right next to the display would leave its shadow at the edge.
const SHADOW_REACH_PX: i32 = 64;

impl LocalTransferPath {
    pub fn between(area: Rect, from: Rect, to: Rect) -> Option<Self> {
        let (local, remote, leaving) = match (area.overlaps(from), area.overlaps(to)) {
            (true, false) => (from, to, true),
            (false, true) => (to, from, false),
            _ => return None,
        };
        let mut outside = local;
        if remote.right() <= area.left() {
            outside.x = area.left() - local.width - SHADOW_REACH_PX;
        } else if remote.left() >= area.right() {
            outside.x = area.right() + SHADOW_REACH_PX;
        } else if remote.bottom() <= area.top() {
            outside.y = area.top() - local.height - SHADOW_REACH_PX;
        } else {
            outside.y = area.bottom() + SHADOW_REACH_PX;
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

    /// Follows any `value` of the progress in straight pieces that take less than a frame.
    pub(crate) fn create_animation_along(
        device: &IDCompositionDesktopDevice,
        timing: SlideTiming,
        begin_qpc: i64,
        value: impl Fn(f64) -> f32,
    ) -> Result<IDCompositionAnimation> {
        let seconds = timing.duration_ns.max(1) as f64 / 1e9;
        let step = seconds / ANIMATION_SEGMENTS as f64;
        let knot = |i: usize| value(timing.sample(i as f64 / ANIMATION_SEGMENTS as f64));
        unsafe {
            let anim = device.CreateAnimation()?;
            anim.SetAbsoluteBeginTime(begin_qpc)?;
            for i in 0..ANIMATION_SEGMENTS {
                let (from, to) = (knot(i), knot(i + 1));
                let slope = (f64::from(to - from) / step) as f32;
                anim.AddCubic(i as f64 * step, from, slope, 0.0, 0.0)?;
            }
            anim.End(seconds, value(1.0))?;
            Ok(anim)
        }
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
        }
        animate_opacity(effect, from_alpha, &anim)
    }

    /// Runs an opacity animation that starts at `from`. A new effect is opaque,
    /// and DirectComposition shows that until the animation's start time. Most
    /// start a frame or two ahead, which would flash.
    pub(crate) fn animate_opacity(
        effect: &IDCompositionEffectGroup,
        from: f32,
        animation: &IDCompositionAnimation,
    ) -> Result<()> {
        unsafe {
            effect.SetOpacity2(from)?;
            effect.SetOpacity(animation)
        }
    }

    fn opacity_effect(
        device: &IDCompositionDesktopDevice,
        from: f32,
        animation: &IDCompositionAnimation,
    ) -> Result<IDCompositionEffectGroup> {
        let effect = unsafe { device.CreateEffectGroup()? };
        animate_opacity(&effect, from, animation)?;
        Ok(effect)
    }

    /// Holds `from` until `duration_ns` has passed, then switches to `to`.
    pub(crate) fn opacity_step(
        device: &IDCompositionDesktopDevice,
        begin_qpc: i64,
        duration_ns: u64,
        from: f32,
        to: f32,
    ) -> Result<IDCompositionEffectGroup> {
        unsafe {
            let anim = device.CreateAnimation()?;
            anim.SetAbsoluteBeginTime(begin_qpc)?;
            anim.AddCubic(0.0, from, 0.0, 0.0, 0.0)?;
            anim.End(duration_ns as f64 / 1e9, to)?;
            opacity_effect(device, from, &anim)
        }
    }

    /// Fades along `3t^2 - 2t^3`, with no visible start or stop.
    pub(crate) fn opacity_ease(
        device: &IDCompositionDesktopDevice,
        begin_qpc: i64,
        duration_ns: u64,
        (from, to): (f32, f32),
    ) -> Result<IDCompositionEffectGroup> {
        let seconds = duration_ns.max(1) as f64 / 1e9;
        let delta = f64::from(to - from);
        unsafe {
            let anim = device.CreateAnimation()?;
            anim.SetAbsoluteBeginTime(begin_qpc)?;
            anim.AddCubic(
                0.0,
                from,
                0.0,
                (3.0 * delta / seconds.powi(2)) as f32,
                (-2.0 * delta / seconds.powi(3)) as f32,
            )?;
            anim.End(seconds, to)?;
            opacity_effect(device, from, &anim)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(leave.end.right(), primary.left() - SHADOW_REACH_PX);

        let enter = LocalTransferPath::between(portrait, on_prim, on_port).unwrap();
        assert!(!enter.leaving);
        assert_eq!(enter.start.left(), portrait.right() + SHADOW_REACH_PX);
        assert_eq!(enter.end, on_port);
    }
}

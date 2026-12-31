//! Compositor-clock animation scheduler and cubic Hermite curve builder.
//!
//! Synchronizes DirectComposition GPU animations across all displays onto a
//! single QPC epoch, converts `GetFrameStatistics()` into accurate current poses
//! during mid-flight interruptions, and builds piecewise $C^1$ cubic animations
//! matching `MotionTimeline`'s easing and velocity-preserving continuation curves.

use std::time::Instant;

use crate::layout::Rect;
use crate::render::compositor::validation::shows_through;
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

/// The same cubic, counted from `late` seconds after its start.
#[cfg(windows)]
fn cubic_from(cubic: [f32; 4], late: f64) -> [f32; 4] {
    let [c0, c1, c2, c3] = cubic.map(f64::from);
    [
        c0 + late * (c1 + late * (c2 + late * c3)),
        c1 + late * (2.0 * c2 + late * 3.0 * c3),
        c2 + late * 3.0 * c3,
        c3,
    ]
    .map(|c| c as f32)
}

#[cfg(windows)]
pub(crate) mod win_sched {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::DirectComposition::{
        COMPOSITION_FRAME_ID_CREATED, COMPOSITION_FRAME_STATS, IDCompositionAnimation,
        IDCompositionDesktopDevice, IDCompositionEffectGroup,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::core::{HRESULT, Result, s, w};

    type GetFrameIdFn = unsafe extern "system" fn(i32, *mut u64) -> HRESULT;
    type GetStatisticsFn = unsafe extern "system" fn(
        u64,
        *mut COMPOSITION_FRAME_STATS,
        u32,
        *mut std::ffi::c_void,
        *mut u32,
    ) -> HRESULT;

    fn dcomp_get_frame_id(kind: i32) -> Option<u64> {
        use std::sync::OnceLock;
        static FN: OnceLock<Option<GetFrameIdFn>> = OnceLock::new();
        let func = (*FN.get_or_init(|| unsafe {
            let module = GetModuleHandleW(w!("dcomp.dll"))
                .or_else(|_| LoadLibraryW(w!("dcomp.dll")))
                .ok()?;
            let proc = GetProcAddress(module, s!("DCompositionGetFrameId"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                GetFrameIdFn,
            >(proc))
        }))?;
        let mut id = 0u64;
        unsafe { func(kind, &mut id) }.is_ok().then_some(id)
    }

    fn dcomp_get_statistics(frame_id: u64, stats: &mut COMPOSITION_FRAME_STATS) -> bool {
        use std::sync::OnceLock;
        static FN: OnceLock<Option<GetStatisticsFn>> = OnceLock::new();
        let Some(func) = *FN.get_or_init(|| unsafe {
            let module = GetModuleHandleW(w!("dcomp.dll"))
                .or_else(|_| LoadLibraryW(w!("dcomp.dll")))
                .ok()?;
            let proc = GetProcAddress(module, s!("DCompositionGetStatistics"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                GetStatisticsFn,
            >(proc))
        }) else {
            return false;
        };
        unsafe {
            func(
                frame_id,
                stats,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        }
        .is_ok()
    }

    use crate::timeline::SlideTiming;

    /// Half a frame at 60 Hz.
    const MOST_HALF_NS: u64 = 8_333_333;

    /// When a curve begins.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Begin {
        /// At this time of the performance counter.
        At(i64),
        /// With the first frame that has the curve. Nobody knows ahead when Windows gets to
        /// that. The frame shows the place that belongs to this time, so it is a first step.
        FirstFrame { ahead_ns: u64 },
    }

    /// When something dissolves.
    #[derive(Clone, Copy)]
    pub(crate) struct Fade {
        pub begin: Begin,
        /// It stays the same for so long at first.
        pub wait_ns: u64,
        pub duration_ns: u64,
    }

    impl Fade {
        pub(crate) const fn at(begin_qpc: i64, duration_ns: u64) -> Self {
            Self {
                begin: Begin::At(begin_qpc),
                wait_ns: 0,
                duration_ns,
            }
        }

        /// A curve that stays at `value` until it is time.
        fn held(self, device: &IDCompositionDesktopDevice, value: f32) -> Result<(Curve, f64)> {
            let curve = Curve::new(device, self.begin)?;
            let wait = self.wait_ns as f64 / 1e9;
            if self.wait_ns > 0 {
                curve.add(0.0, wait, [value, 0.0, 0.0, 0.0])?;
            }
            Ok((curve, wait))
        }
    }

    /// The first frame of Windows that has a commit.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct FirstFrame(u64);

    impl FirstFrame {
        /// The last frame that Windows has begun, if it tells.
        pub(crate) fn last_begun() -> Option<u64> {
            dcomp_get_frame_id(COMPOSITION_FRAME_ID_CREATED.0)
        }

        /// Commits, and finds out which frame gets that.
        pub(crate) fn of_commit(device: &IDCompositionDesktopDevice) -> Result<Option<Self>> {
            let before = Self::last_begun();
            unsafe { device.Commit()? };
            if before == Self::last_begun() {
                return Ok(before.map(|id| Self(id + 1)));
            }
            // One has begun meanwhile. That happens in one of 50 motions, and it can have the
            // commit or not. Windows returns from here when it begins the one that has it.
            unsafe { device.WaitForCommitCompletion()? };
            Ok(Self::last_begun().map(Self))
        }

        /// The time that this frame shows, once it has begun. Curves that begin with their first
        /// frame have begun then.
        pub(crate) fn shows_qpc(self) -> Option<i64> {
            let mut frame = COMPOSITION_FRAME_STATS::default();
            if !dcomp_get_statistics(self.0, &mut frame) {
                return None;
            }
            Some(frame.targetTime as i64)
        }
    }

    /// The time before a time of the performance counter, on both clocks.
    pub(crate) fn before(origin: Instant, qpc: i64, by_ns: u64) -> Option<(u64, i64)> {
        let (mut now, mut hz) = (0, 0);
        unsafe {
            QueryPerformanceCounter(&mut now).ok()?;
            QueryPerformanceFrequency(&mut hz).ok()?;
        }
        let now_ns = origin.elapsed().as_nanos() as u64;
        let hz = i128::from(hz.max(1));
        let qpc = qpc - (i128::from(by_ns) * hz / 1_000_000_000) as i64;
        let ahead_ns = i128::from(qpc - now) * 1_000_000_000 / hz;
        Some((now_ns.checked_add_signed(ahead_ns as i64)?, qpc))
    }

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

    /// When a motion has to begin that is committed now. It is in the next frame of Windows,
    /// and half a frame old by then, so the first step is always the same.
    pub(crate) fn next_start_ns(
        device: &IDCompositionDesktopDevice,
        origin: Instant,
    ) -> Option<u64> {
        let stats = unsafe { device.GetFrameStatistics() }.ok()?;
        let next_ns = dcomp_frame_time_ns(
            origin.elapsed().as_nanos() as u64,
            stats.timeFrequency,
            stats.currentTime,
            stats.nextEstimatedFrameTime,
        )?;
        let rate = stats.currentCompositionRate;
        let half_ns = 500_000_000 * u64::from(rate.Denominator) / u64::from(rate.Numerator.max(1));
        next_ns.checked_sub(half_ns.min(MOST_HALF_NS))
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
        begin: Begin,
        from: f32,
        to: f32,
    ) -> Result<IDCompositionAnimation> {
        let curve = Curve::new(device, begin)?;
        let seconds = timing.duration_ns as f64 / 1e9;
        for i in 0..ANIMATION_SEGMENTS {
            let (at, cubic) = cubic_segment(timing, from, to, i);
            curve.add(at, seconds / ANIMATION_SEGMENTS as f64, cubic)?;
        }
        curve.end(seconds, to)
    }

    /// A curve that is made of pieces. All times are in seconds after the start of the motion.
    struct Curve {
        animation: IDCompositionAnimation,
        /// Windows does not get what comes before this.
        first: f64,
    }

    impl Curve {
        fn new(device: &IDCompositionDesktopDevice, begin: Begin) -> Result<Self> {
            let animation = unsafe { device.CreateAnimation()? };
            let first = match begin {
                Begin::At(qpc) => {
                    unsafe { animation.SetAbsoluteBeginTime(qpc)? };
                    0.0
                }
                Begin::FirstFrame { ahead_ns } => ahead_ns as f64 / 1e9,
            };
            Ok(Self { animation, first })
        }

        fn add(&self, at: f64, length: f64, cubic: [f32; 4]) -> Result<()> {
            // Rounding must not leave a piece without any length.
            if at + length <= self.first + 1e-6 {
                return Ok(());
            }
            let [c0, c1, c2, c3] = cubic_from(cubic, (self.first - at).max(0.0));
            let at = (at - self.first).max(0.0);
            unsafe { self.animation.AddCubic(at, c0, c1, c2, c3) }
        }

        fn end(self, at: f64, value: f32) -> Result<IDCompositionAnimation> {
            unsafe { self.animation.End(at - self.first, value)? };
            Ok(self.animation)
        }
    }

    /// Follows any `value` of the progress in straight pieces that take less than a frame.
    pub(crate) fn create_animation_along(
        device: &IDCompositionDesktopDevice,
        timing: SlideTiming,
        begin: Begin,
        value: impl Fn(f64) -> f32,
    ) -> Result<IDCompositionAnimation> {
        let fade = Fade {
            begin,
            wait_ns: 0,
            duration_ns: timing.duration_ns,
        };
        let value = |at: f64| value(timing.sample(at));
        create_pieces(device, fade, ANIMATION_SEGMENTS, value)
    }

    /// `value` is that of a share of the time, from 0 to 1.
    fn create_pieces(
        device: &IDCompositionDesktopDevice,
        fade: Fade,
        pieces: usize,
        value: impl Fn(f64) -> f32,
    ) -> Result<IDCompositionAnimation> {
        let seconds = fade.duration_ns.max(1) as f64 / 1e9;
        let step = seconds / pieces as f64;
        let knot = |i: usize| value(i as f64 / pieces as f64);
        let (curve, wait) = fade.held(device, value(0.0))?;
        for i in 0..pieces {
            let (from, to) = (knot(i), knot(i + 1));
            let slope = (f64::from(to - from) / step) as f32;
            curve.add(wait + i as f64 * step, step, [from, slope, 0.0, 0.0])?;
        }
        curve.end(wait + seconds, value(1.0))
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

    /// Holds `from` until the time has passed, then switches to `to`.
    fn opacity_step(
        device: &IDCompositionDesktopDevice,
        fade: Fade,
        from: f32,
        to: f32,
    ) -> Result<IDCompositionEffectGroup> {
        let (curve, wait) = fade.held(device, from)?;
        let seconds = fade.duration_ns.max(1) as f64 / 1e9;
        curve.add(wait, seconds, [from, 0.0, 0.0, 0.0])?;
        opacity_effect(device, from, &curve.end(wait + seconds, to)?)
    }

    /// Fades along `3t^2 - 2t^3`, with no visible start or stop.
    pub(crate) fn opacity_ease(
        device: &IDCompositionDesktopDevice,
        fade: Fade,
        (from, to): (f32, f32),
    ) -> Result<IDCompositionEffectGroup> {
        let (curve, wait) = fade.held(device, from)?;
        let seconds = fade.duration_ns.max(1) as f64 / 1e9;
        let delta = f64::from(to - from);
        let bend = (3.0 * delta / seconds.powi(2)) as f32;
        let back = (-2.0 * delta / seconds.powi(3)) as f32;
        curve.add(wait, seconds, [from, 0.0, bend, back])?;
        opacity_effect(device, from, &curve.end(wait + seconds, to)?)
    }

    /// Takes away what is on screen while a page comes in above it along [`opacity_ease`].
    pub(crate) fn opacity_below(
        device: &IDCompositionDesktopDevice,
        fade: Fade,
        page_alpha: u8,
        from: f32,
    ) -> Result<IDCompositionEffectGroup> {
        if !shows_through(page_alpha) {
            return opacity_step(device, fade, from, 0.0);
        }
        let value = |at: f64| from * opacity_left(at, page_alpha);
        let anim = create_pieces(device, fade, ANIMATION_SEGMENTS / 2, value)?;
        opacity_effect(device, from, &anim)
    }
}

/// How opaque a page still has to be below another one that comes in along
/// [`win_sched::opacity_ease`]. Then the user sees as much through both of them as through one.
/// If the page is opaque, it has to stay to the end.
fn opacity_left(at: f64, page_alpha: u8) -> f32 {
    let new = at * at * (3.0 - 2.0 * at);
    let alpha = f64::from(page_alpha) / 255.0;
    if new >= 1.0 {
        0.0
    } else {
        ((1.0 - new) / (1.0 - alpha * new)) as f32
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
    fn a_curve_that_begins_later_goes_on_the_same_way() {
        let place = |[c0, c1, c2, c3]: [f32; 4], t: f64| {
            let [c0, c1, c2, c3] = [c0, c1, c2, c3].map(f64::from);
            c0 + t * (c1 + t * (c2 + t * c3))
        };
        let curve = [12.0, 900.0, -4000.0, 7000.0];
        for late in [0.0, 0.004, 0.02] {
            for t in [0.0, 0.01, 0.05] {
                let seen = place(cubic_from(curve, late), t);
                assert!((seen - place(curve, late + t)).abs() < 0.001, "{late} {t}");
            }
        }
    }

    #[test]
    fn two_pages_let_through_as_much_as_one_while_they_change_places() {
        for alpha in [40u8, 128, 204, 249] {
            let a = f64::from(alpha) / 255.0;
            for i in 0..=20 {
                let at = f64::from(i) / 20.0;
                let new = at * at * (3.0 - 2.0 * at);
                let old = f64::from(opacity_left(at, alpha));
                let seen = (1.0 - new * a) * (1.0 - old * a);
                assert!(
                    (seen - (1.0 - a)).abs() < 1e-6,
                    "alpha {alpha} at {at}: {seen}"
                );
            }
        }
        assert_eq!(opacity_left(0.99, 255), 1.0);
        assert_eq!(opacity_left(1.0, 255), 0.0);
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

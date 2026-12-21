use crate::config::{Easing, MotionSection};
use crate::layout::{Rect, WindowId};

/// Trial-validated motion durations from docs/EXPERIMENTS.md (in milliseconds).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TransitionKind {
    WorkspaceSwitch,
    MoveAndFollow,
    MonitorTransfer,
    Open,
    SmallAdjustment,
    ReflowOrSwap,
}

impl TransitionKind {
    #[inline]
    pub const fn duration_ms(self) -> u64 {
        self.duration_for(&MotionSection::DEFAULT)
    }

    const fn duration_for(self, motion: &MotionSection) -> u64 {
        if !motion.enabled {
            return 0;
        }
        match self {
            Self::WorkspaceSwitch => motion.workspace_switch_ms,
            Self::MoveAndFollow => motion.move_and_follow_ms,
            Self::MonitorTransfer => motion.monitor_transfer_ms,
            Self::Open => motion.open_ms,
            Self::SmallAdjustment => motion.small_adjustment_ms,
            Self::ReflowOrSwap => motion.reflow_or_swap_ms,
        }
    }

    #[inline]
    pub const fn duration_ns(self) -> u64 {
        self.duration_ms() * 1_000_000
    }

    /// True when native-scale cropping should be used to prevent text stretching.
    #[inline]
    pub const fn uses_native_scale_crop(self) -> bool {
        matches!(self, Self::MoveAndFollow | Self::MonitorTransfer)
    }
}

// CSS cubic-bezier(0.28, 0, 0.25, 1). Time is x(u), so solve for u
// before evaluating position and dy/dx on the same curve. The minimum
// x'(u) exceeds 0.57, keeping the Newton steps well conditioned.
fn glide_position_and_slope(t: f64) -> (f64, f64) {
    let dx = |u: f64| 0.84 + u * (-1.86 + 3.27 * u);
    let mut u = t;
    for _ in 0..6 {
        let x = u * (0.84 + u * (-0.93 + 1.09 * u));
        u -= (x - t) / dx(u);
    }
    (u * u * (3.0 - 2.0 * u), 6.0 * u * (1.0 - u) / dx(u))
}

impl Easing {
    pub(crate) fn derivative(self, t: f64) -> f64 {
        match self {
            Easing::EaseOut => (1.0 - t) * (0.5 + 3.0 * (1.0 - t).powi(2)),
            Easing::Balanced => {
                let u = 1.0 - t;
                u * (0.5 + 3.0 * u.powi(2)) - 1.75 * u.powi(5) * (1.0 - 7.0 * t)
            }
            Easing::Smooth => 3.0 * (1.0 - t).powi(2),
            Easing::Linear => 1.0,
            Easing::Glide => glide_position_and_slope(t).1,
            Easing::Hyprland => 4.0 * (1.0 - t).powi(3),
        }
    }

    pub fn sample(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::EaseOut => ease_out_motion(t),
            Self::Balanced => ease_out_motion(t) - 1.75 * t * (1.0 - t).powi(6),
            Self::Smooth => {
                // Cubic BÃ©zier with control points (1/3, 1) and (2/3, 1).
                // X is linear in t, so the Y polynomial needs no root finding.
                let inv = 1.0 - t;
                1.0 - inv * inv * inv
            }
            Self::Linear => t,
            Self::Glide => glide_position_and_slope(t).0,
            Self::Hyprland => 1.0 - (1.0 - t).powi(4),
        }
    }
}

/// Trial/Hyprland-inspired ease-out curve from docs/EXPERIMENTS.md:
/// `s = (1 - t)^2`, `progress = 1 - s * (0.25 + 0.75 * s)`.
/// Covers most distance early for immediate responsiveness and settles smoothly.
#[inline]
pub fn ease_out_motion(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    if clamped <= 0.0 {
        return 0.0;
    }
    if clamped >= 1.0 {
        return 1.0;
    }
    let inv = 1.0 - clamped;
    let s = inv * inv;
    1.0 - s * (0.25 + 0.75 * s)
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct Pose {
    pub rect: Rect,
    pub alpha: u8,
}

impl Pose {
    #[inline]
    pub const fn new(rect: Rect, alpha: u8) -> Self {
        Self { rect, alpha }
    }

    #[inline]
    pub const fn opaque(rect: Rect) -> Self {
        Self { rect, alpha: 255 }
    }

    /// 87% opening pop-in pose (6.5% inset per edge, alpha = 0).
    #[inline]
    pub fn enter_popin(target: Rect) -> Self {
        let dx = ((target.width as f64) * 0.065).round() as i32;
        let dy = ((target.height as f64) * 0.065).round() as i32;
        let rect = Rect::new(
            target.x.saturating_add(dx),
            target.y.saturating_add(dy),
            target.width.saturating_sub(dx.saturating_mul(2)).max(1),
            target.height.saturating_sub(dy.saturating_mul(2)).max(1),
        );
        Self { rect, alpha: 0 }
    }

    /// 90% closing pop-out pose with a small downward drift and zero opacity.
    /// The compositor may skip this track when no validated cached surface exists.
    #[inline]
    pub fn exit_popout(source: Rect) -> Self {
        let inset_x = ((source.width as f64) * 0.05).round() as i32;
        let inset_y = ((source.height as f64) * 0.05).round() as i32;
        let drift_y = (source.height / 10).clamp(24, 72);
        Self {
            rect: Rect::new(
                source.x.saturating_add(inset_x),
                source.y.saturating_add(inset_y).saturating_add(drift_y),
                source
                    .width
                    .saturating_sub(inset_x.saturating_mul(2))
                    .max(1),
                source
                    .height
                    .saturating_sub(inset_y.saturating_mul(2))
                    .max(1),
            ),
            alpha: 0,
        }
    }

    #[inline]
    pub fn shifted(self, dx: i32, dy: i32) -> Self {
        Self {
            rect: Rect::new(
                self.rect.x.saturating_add(dx),
                self.rect.y.saturating_add(dy),
                self.rect.width,
                self.rect.height,
            ),
            alpha: self.alpha,
        }
    }

    #[inline]
    pub fn interpolate(start: Self, end: Self, progress: f64) -> Self {
        let p = progress.clamp(0.0, 1.0);
        if p <= 0.0 {
            return start;
        }
        if p >= 1.0 {
            return end;
        }
        let lerp_i32 =
            |a: i32, b: i32| -> i32 { (a as f64 + (b as f64 - a as f64) * p).round() as i32 };
        let left = lerp_i32(start.rect.left(), end.rect.left());
        let top = lerp_i32(start.rect.top(), end.rect.top());
        let right = lerp_i32(start.rect.right(), end.rect.right());
        let bottom = lerp_i32(start.rect.bottom(), end.rect.bottom());
        let alpha = lerp_i32(start.alpha as i32, end.alpha as i32).clamp(0, 255) as u8;
        Self {
            rect: Rect::from_ltrb(left, top, right, bottom),
            alpha,
        }
    }
}

/// Pair of source-local crop rect and overlay-local destination rect derived from
/// the same visible intersection so edge clipping never leaves a blank seam or stretches text.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct VisibleCrop {
    pub source_crop: Rect,
    pub destination_local: Rect,
}

/// Derives source and destination rectangles from the exact visible intersection of
/// `animated_rect` and `overlay_area`. When `native_scale` is true, centers the source
/// at 1:1 native pixel scale inside `animated_rect` so text proportions never distort.
pub fn compute_visible_crop(
    animated_rect: Rect,
    overlay_area: Rect,
    source_width: i32,
    source_height: i32,
    native_scale: bool,
) -> Option<VisibleCrop> {
    if animated_rect.is_empty()
        || overlay_area.is_empty()
        || source_width <= 0
        || source_height <= 0
    {
        return None;
    }

    let mut content_rect = animated_rect;
    let mut clipped = intersect_rect(animated_rect, overlay_area)?;

    if native_scale {
        let cx = animated_rect.x + (animated_rect.width - source_width) / 2;
        let cy = animated_rect.y + (animated_rect.height - source_height) / 2;
        content_rect = Rect::new(cx, cy, source_width, source_height);
        clipped = intersect_rect(clipped, content_rect)?;
    }

    let src_left = (((clipped.left() - content_rect.left()) as i64) * (source_width as i64)
        / (content_rect.width as i64)) as i32;
    let src_top = (((clipped.top() - content_rect.top()) as i64) * (source_height as i64)
        / (content_rect.height as i64)) as i32;
    let src_right = source_width
        - (((content_rect.right() - clipped.right()) as i64) * (source_width as i64)
            / (content_rect.width as i64)) as i32;
    let src_bottom = source_height
        - (((content_rect.bottom() - clipped.bottom()) as i64) * (source_height as i64)
            / (content_rect.height as i64)) as i32;

    let source_crop = Rect::from_ltrb(src_left, src_top, src_right, src_bottom);
    if source_crop.is_empty() {
        return None;
    }

    let destination_local = Rect::new(
        clipped.x - overlay_area.x,
        clipped.y - overlay_area.y,
        clipped.width,
        clipped.height,
    );

    Some(VisibleCrop {
        source_crop,
        destination_local,
    })
}

/// Computes the 1:1 stationary desktop background crop from the Explorer shell window's
/// full virtual desktop extended frame bounds (e.g., origin `-1080, 0`).
pub fn compute_desktop_background_crop(
    shell_bounds: Rect,
    overlay_area: Rect,
) -> Option<VisibleCrop> {
    if shell_bounds.is_empty() || overlay_area.is_empty() {
        return None;
    }
    if overlay_area.left() < shell_bounds.left()
        || overlay_area.top() < shell_bounds.top()
        || overlay_area.right() > shell_bounds.right()
        || overlay_area.bottom() > shell_bounds.bottom()
    {
        return None;
    }
    Some(VisibleCrop {
        source_crop: Rect::new(
            overlay_area.x - shell_bounds.x,
            overlay_area.y - shell_bounds.y,
            overlay_area.width,
            overlay_area.height,
        ),
        destination_local: Rect::new(0, 0, overlay_area.width, overlay_area.height),
    })
}

#[inline]
pub fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let left = a.left().max(b.left());
    let top = a.top().max(b.top());
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    if right > left && bottom > top {
        Some(Rect::from_ltrb(left, top, right, bottom))
    } else {
        None
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TrackTarget {
    pub window: WindowId,
    pub start: Pose,
    pub end: Pose,
    pub native_scale: bool,
}

#[derive(Copy, Clone, Debug)]
struct MotionTrack {
    window: WindowId,
    start: Pose,
    end: Pose,
    current: Pose,
    last_committed: Option<Pose>,
    native_scale: bool,
    curve: SlideCurve,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct EvaluatedTrack {
    pub window: WindowId,
    pub pose: Pose,
    pub native_scale: bool,
    pub dirty: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum FrameStatus {
    Idle,
    Active { dirty_count: usize },
    Completed { dirty_count: usize },
}

#[derive(Copy, Clone, Debug)]
enum SlideCurve {
    Preset(Easing),
    Expansion,
    Reflow,
    Continuation(f64),
}

impl SlideCurve {
    fn window(motion: &MotionSection, kind: TransitionKind, targets: &[TrackTarget]) -> Self {
        let expanding = kind == TransitionKind::MonitorTransfer
            || (kind == TransitionKind::ReflowOrSwap
                && targets.iter().any(|target| {
                    let a = target.start.rect;
                    let b = target.end.rect;
                    a.width <= b.width
                        && a.height <= b.height
                        && (b.width.abs_diff(a.width) > 2 || b.height.abs_diff(a.height) > 2)
                }));
        if expanding && motion.uses_compositor_slides() && motion.window_easing == Easing::Balanced
        {
            Self::Expansion
        } else {
            Self::Preset(motion.window_easing)
        }
    }

    fn sample(self, t: f64) -> f64 {
        match self {
            // Keep most of the travel linear, with a softer start and finish.
            Self::Reflow => 0.65 * t + 0.35 * t * t * (3. - 2. * t),
            Self::Preset(easing) => easing.sample(t),
            // Reveal the first few pixels slowly while the new client surface
            // paints, then settle at the original deadline.
            Self::Expansion => Easing::Balanced.sample(t * t),
            // The quintic keeps the previous velocity and brakes to a stop.
            Self::Continuation(m) => t + (m - 1.0) * t * (1.0 - t).powi(2) + t.powi(4) * (1.0 - t),
        }
    }

    fn derivative(self, t: f64) -> f64 {
        match self {
            Self::Reflow => 0.65 + 2.1 * t * (1. - t),
            Self::Preset(easing) => easing.derivative(t),
            Self::Expansion => 2. * t * Easing::Balanced.derivative(t * t),
            Self::Continuation(m) => (1.0 - t) * (m + t * (4.0 - 3.0 * m + t * (1.0 + 5.0 * t))),
        }
    }
}

#[cfg(windows)]
#[derive(Copy, Clone)]
pub(crate) struct SlideTiming {
    pub start_ns: u64,
    pub duration_ns: u64,
    curve: SlideCurve,
    shared_axes: bool,
}

#[cfg(windows)]
impl SlideTiming {
    pub fn sample(self, t: f64) -> f64 {
        self.curve.sample(t)
    }
    pub fn derivative(self, t: f64) -> f64 {
        self.curve.derivative(t)
    }
    /// Switch layouts halfway across the screen. With a fast easing the
    /// clip can already be almost fully open halfway through the duration.
    pub(crate) fn reshape_cut_delay_ns(self) -> u64 {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..16 {
            let mid = (lo + hi) * 0.5;
            if self.sample(mid) < 0.5 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (hi * self.duration_ns as f64) as u64
    }

    pub(crate) fn with_reshape_axis(self, shrinking: bool) -> Self {
        if self.shared_axes {
            return self;
        }
        Self {
            curve: if shrinking {
                SlideCurve::Preset(Easing::EaseOut)
            } else {
                SlideCurve::Expansion
            },
            ..self
        }
    }
}

/// Zero-steady-state-allocation interruptible animation timeline shared across all displays.
pub struct MotionTimeline {
    generation: u64,
    active: bool,
    deferred_end_ns: Option<u64>,
    redirected: bool,
    sliding: bool,
    slide_curve: SlideCurve,
    slide_lead_ns: Option<u64>,
    composed_ns: Option<u64>,
    sampled_t: f64,
    motion: MotionSection,
    started_ns: u64,
    duration_ns: u64,
    tracks: Vec<MotionTrack>,
}

pub(crate) fn compressed_cold_close_duration_ns(configured_ns: u64, wait_ns: u64) -> u64 {
    const START_NS: u64 = 120_000_000;
    const SPAN_NS: u64 = 450_000_000 - START_NS;
    if configured_ns == 0 || wait_ns <= START_NS {
        return configured_ns;
    }
    let two_thirds = (u128::from(configured_ns) * 2 / 3) as u64;
    let min_visible = two_thirds.max(150_000_000).min(configured_ns);
    let elapsed = (wait_ns - START_NS).min(SPAN_NS);
    let reduction = u128::from(configured_ns - min_visible) * u128::from(elapsed);
    configured_ns - (reduction / u128::from(SPAN_NS)) as u64
}

impl MotionTimeline {
    pub fn with_capacity(max_tracks: usize) -> Self {
        Self {
            generation: 0,
            active: false,
            deferred_end_ns: None,
            redirected: false,
            sliding: false,
            slide_curve: SlideCurve::Preset(Easing::default()),
            slide_lead_ns: None,
            composed_ns: None,
            sampled_t: 0.0,
            motion: MotionSection::default(),
            started_ns: 0,
            duration_ns: 0,
            tracks: Vec::with_capacity(max_tracks),
        }
    }

    /// Changing timing invalidates the current interpolation and its pending samples.
    pub fn set_motion(&mut self, motion: MotionSection) {
        if self.motion != motion {
            self.cancel();
            self.motion = motion;
        }
    }

    pub(crate) fn duration_ms(&self, kind: TransitionKind, swap: bool) -> u64 {
        if swap
            && self.motion.enabled
            && let Some(ms) = self.motion.swap_ms
        {
            return ms;
        }
        kind.duration_for(&self.motion)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn defer_launch(&mut self, paint_deadline_ns: Option<u64>) {
        if self.active {
            // Keep a fixed watchdog bound while paint is pending. Launch
            // replaces it with the end of the actual animation.
            self.deferred_end_ns = Some(
                paint_deadline_ns
                    .unwrap_or_else(|| self.started_ns.saturating_add(self.duration_ns)),
            );
        }
    }

    #[cfg(windows)]
    pub(crate) fn use_native_reflow(&mut self) {
        // A shrink may share a moving edge with a reshape. Use the same
        // continuation slope and easing for every track in the transaction.
        if matches!(self.slide_curve, SlideCurve::Preset(Easing::EaseOut)) {
            self.slide_curve = SlideCurve::Reflow;
        }
        for track in &mut self.tracks {
            track.curve = self.slide_curve;
        }
    }

    #[cfg(windows)]
    pub(crate) fn track_pose(&self, window: WindowId) -> Option<Pose> {
        self.tracks
            .iter()
            .find(|t| t.window == window)
            .map(|t| t.current)
    }

    #[cfg(windows)]
    pub(crate) fn start_ready_swap(&mut self, now_ns: u64) {
        if self.is_fresh_start() && !self.is_deferred() {
            self.started_ns = self.started_ns.max(now_ns);
        }
    }

    pub(crate) fn launch_deferred(&mut self, launch_ns: u64) {
        self.launch_deferred_with_duration(launch_ns, self.duration_ns);
    }

    pub(crate) fn launch_deferred_with_duration(&mut self, launch_ns: u64, duration_ns: u64) {
        if self.is_deferred() {
            if duration_ns > 0 {
                self.duration_ns = duration_ns;
            }
            self.started_ns = launch_ns;
            self.sampled_t = 0.0;
            self.composed_ns = None;
            self.deferred_end_ns = None;
        }
    }

    pub(crate) fn deferred_started_ns(&self) -> Option<u64> {
        self.is_deferred().then_some(self.started_ns)
    }

    pub(crate) fn is_deferred(&self) -> bool {
        self.active && self.deferred_end_ns.is_some()
    }

    pub(crate) fn scheduled_end_ms(&self) -> Option<u64> {
        self.active.then(|| {
            self.deferred_end_ns
                .unwrap_or_else(|| self.started_ns.saturating_add(self.duration_ns))
                / 1_000_000
        })
    }

    #[cfg(windows)]
    pub(crate) fn is_fresh_start(&self) -> bool {
        self.active && !self.redirected && self.composed_ns.is_none()
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    #[cfg(windows)]
    pub(crate) fn window_progress(&self) -> f64 {
        self.slide_curve.sample(self.sampled_t)
    }

    #[cfg(windows)]
    pub(crate) fn track_progress(&self, window: WindowId) -> f64 {
        self.tracks
            .iter()
            .find(|track| track.window == window)
            .map_or(self.slide_curve, |track| track.curve)
            .sample(self.sampled_t)
    }

    #[cfg(windows)]
    pub(crate) fn uses_glide(&self) -> bool {
        self.motion.window_easing == Easing::Glide
    }

    pub(crate) fn fades_workspaces(&self) -> bool {
        self.motion.workspace_easing == Easing::Glide
    }

    #[cfg(windows)]
    pub(crate) fn needs_start_frame(&self) -> bool {
        self.composed_ns.is_none()
            && matches!(
                self.slide_curve,
                SlideCurve::Preset(Easing::Linear | Easing::Glide)
            )
    }

    // SetWindowPos can finish before the compositor has the larger surface.
    // Hold the initial pose for one refresh, bounded for short animations,
    // and keep the original end time and watchdog deadline.
    #[cfg(windows)]
    pub(crate) fn wait_for_resize_frame(&mut self, placed_ns: u64, hz: u32) {
        let delay = placed_ns
            .saturating_sub(self.started_ns)
            .saturating_add(1_000_000_000 / u64::from(hz))
            .min(self.duration_ns / 4);
        self.started_ns = self.started_ns.saturating_add(delay);
        self.duration_ns -= delay;
    }

    pub(crate) fn interrupted_slide(
        &self,
        now_ns: u64,
    ) -> impl Iterator<Item = (WindowId, Pose, Pose)> + '_ {
        let sliding = self.sliding && self.is_before_deadline(now_ns);
        self.tracks
            .iter()
            .filter(move |_| sliding)
            .map(|t| (t.window, t.current, t.end))
    }

    pub(crate) fn is_before_deadline(&self, now_ns: u64) -> bool {
        self.active && now_ns.saturating_sub(self.started_ns) < self.duration_ns
    }

    // A single progress curve keeps adjacent tiles on the same strip. Convert the
    // last submitted velocity into a slope for the new distance and duration.
    fn continuation_slope(&self, targets: &[TrackTarget], duration_ns: u64) -> Option<f64> {
        let t = self.sampled_t;
        let rate = self.slide_curve.derivative(t);
        targets.iter().find_map(|target| {
            let old = self
                .tracks
                .iter()
                .find(|track| track.window == target.window)?;
            let dx = f64::from(target.end.rect.x) - f64::from(old.current.rect.x);
            if dx == 0.0 {
                return None;
            }
            let previous_dx = f64::from(old.end.rect.x) - f64::from(old.start.rect.x);
            let velocity = previous_dx * rate / self.duration_ns as f64;
            // A reversal cannot preserve the old sign. Start with at least one
            // pixel per 120 Hz tick to avoid a pause from rounding small moves.
            let min_speed = 120.0 / 1e9;
            let slope = (velocity * dx.signum()).max(min_speed) * duration_ns as f64 / dx.abs();
            Some(slope.min(3.0))
        })
    }

    // Computes a single track's incoming 4-edge velocity projected onto its new
    // displacement so each window keeps its own continuous velocity on multi-window
    // interruptions without inheriting an unrelated neighbor's speed.
    fn track_continuation_slope(
        old: &MotionTrack,
        old_duration_ns: u64,
        sampled_t: f64,
        target: &TrackTarget,
        duration_ns: u64,
    ) -> Option<(f64, f64)> {
        if duration_ns == 0 || old_duration_ns == 0 {
            return None;
        }
        let new_edges = [
            f64::from(target.end.rect.left()) - f64::from(old.current.rect.left()),
            f64::from(target.end.rect.top()) - f64::from(old.current.rect.top()),
            f64::from(target.end.rect.right()) - f64::from(old.current.rect.right()),
            f64::from(target.end.rect.bottom()) - f64::from(old.current.rect.bottom()),
        ];
        let new_mag_sq: f64 = new_edges.iter().map(|&d| d * d).sum();
        if new_mag_sq <= 0.0 {
            return None;
        }
        let old_edges = [
            f64::from(old.end.rect.left()) - f64::from(old.start.rect.left()),
            f64::from(old.end.rect.top()) - f64::from(old.start.rect.top()),
            f64::from(old.end.rect.right()) - f64::from(old.start.rect.right()),
            f64::from(old.end.rect.bottom()) - f64::from(old.start.rect.bottom()),
        ];
        if old_edges.iter().all(|&d| d == 0.0) {
            return None;
        }
        let dot: f64 = old_edges
            .iter()
            .zip(new_edges.iter())
            .map(|(&o, &n)| o * n)
            .sum();
        let rate = old.curve.derivative(sampled_t);
        let min_speed = 120.0 / 1e9;
        let max_edge = new_edges.iter().map(|d| d.abs()).fold(0.0f64, f64::max);
        let min_slope = min_speed * duration_ns as f64 / max_edge;
        let slope = if dot > 0.0 {
            let projected = (dot * rate / old_duration_ns as f64 / new_mag_sq) * duration_ns as f64;
            projected.max(min_slope).min(3.0)
        } else {
            min_slope.min(3.0)
        };
        Some((new_mag_sq, slope))
    }

    // Preserve incoming 4-edge velocity across interrupted window resizes,
    // reflows, swaps, and small adjustments on the dominant moving track.
    fn window_continuation_slope(&self, targets: &[TrackTarget], duration_ns: u64) -> Option<f64> {
        let mut best_mag_sq = 0.0f64;
        let mut best_slope = None;

        for target in targets {
            let Some(old) = self
                .tracks
                .iter()
                .find(|track| track.window == target.window)
            else {
                continue;
            };
            if let Some((mag_sq, slope)) = Self::track_continuation_slope(
                old,
                self.duration_ns,
                self.sampled_t,
                target,
                duration_ns,
            ) && mag_sq > best_mag_sq
            {
                best_mag_sq = mag_sq;
                best_slope = Some(slope);
            }
        }

        best_slope
    }

    /// Redirect a slide from the last submitted pose, even between compositor ticks.
    pub fn start_or_retarget(
        &mut self,
        generation: u64,
        now_ns: u64,
        kind: TransitionKind,
        targets: &[TrackTarget],
    ) {
        self.start_timed(
            generation,
            now_ns,
            kind,
            targets,
            kind.duration_for(&self.motion),
        );
    }

    pub(crate) fn start_timed(
        &mut self,
        generation: u64,
        now_ns: u64,
        kind: TransitionKind,
        targets: &[TrackTarget],
        duration_ms: u64,
    ) {
        let was_deferred = self.is_deferred();
        let redirecting = !was_deferred && self.is_before_deadline(now_ns);
        let preserve_prev = redirecting || was_deferred;
        self.deferred_end_ns = None;
        self.redirected = preserve_prev;
        let prev_sliding = self.sliding;
        let prev_duration_ns = self.duration_ns;
        let prev_sampled_t = self.sampled_t;
        let duration_ns = duration_ms.saturating_mul(1_000_000);
        let sliding = kind == TransitionKind::WorkspaceSwitch;
        let easing = if sliding {
            self.motion.workspace_easing
        } else {
            self.motion.window_easing
        };
        let default_window_curve = SlideCurve::window(&self.motion, kind, targets);
        self.slide_curve = if easing == Easing::Linear {
            SlideCurve::Preset(Easing::Linear)
        } else if !sliding {
            if redirecting && !prev_sliding {
                self.window_continuation_slope(targets, duration_ns)
                    .map(SlideCurve::Continuation)
                    .unwrap_or(default_window_curve)
            } else {
                default_window_curve
            }
        } else if redirecting && prev_sliding {
            self.continuation_slope(targets, duration_ns)
                .map(SlideCurve::Continuation)
                .unwrap_or(SlideCurve::Preset(self.motion.workspace_easing))
        } else {
            SlideCurve::Preset(self.motion.workspace_easing)
        };
        self.sampled_t = 0.0;
        if !redirecting || prev_sliding != sliding {
            self.composed_ns = None;
        }
        self.sliding = sliding;
        self.slide_lead_ns = (sliding && !redirecting).then_some(0);

        self.generation = generation;
        self.started_ns = now_ns;
        self.duration_ns = duration_ns;

        if targets.is_empty() || self.duration_ns == 0 {
            self.cancel();
            return;
        }

        // Preserve current visible poses & per-track curves on stack without heap
        // allocation for <= 32 tracks.
        let mut prev_tracks = [MotionTrack {
            window: WindowId(0),
            start: Pose::default(),
            end: Pose::default(),
            current: Pose::default(),
            last_committed: None,
            native_scale: false,
            curve: SlideCurve::Preset(Easing::EaseOut),
        }; 32];
        let prev_len = if preserve_prev {
            self.tracks.len().min(prev_tracks.len())
        } else {
            0
        };
        for (slot, &track) in prev_tracks
            .iter_mut()
            .zip(self.tracks.iter())
            .take(prev_len)
        {
            *slot = track;
        }

        let per_track_continuation =
            redirecting && !sliding && !prev_sliding && easing != Easing::Linear;
        self.tracks.clear();
        for target in targets {
            let prev = prev_tracks[..prev_len]
                .iter()
                .find(|track| track.window == target.window);
            let start = prev.map_or(target.start, |track| track.current);
            let curve = if per_track_continuation {
                prev.and_then(|old| {
                    Self::track_continuation_slope(
                        old,
                        prev_duration_ns,
                        prev_sampled_t,
                        target,
                        duration_ns,
                    )
                    .map(|(_, slope)| SlideCurve::Continuation(slope))
                })
                .unwrap_or(default_window_curve)
            } else {
                self.slide_curve
            };
            self.tracks.push(MotionTrack {
                window: target.window,
                start,
                end: target.end,
                current: start,
                last_committed: None,
                native_scale: target.native_scale,
                curve,
            });
        }
        self.active = true;
    }

    /// Redirect from the frame DComp has already composed, even if its presentation
    /// time is ahead of the command. Sampling must never retire the previous root.
    #[cfg(windows)]
    pub(crate) fn sync_composed_pose(&mut self, now_ns: u64, frame_ns: u64) {
        if !self.active || self.is_deferred() || self.duration_ns == 0 || frame_ns < self.started_ns
        {
            return;
        }
        if self.is_before_deadline(now_ns) {
            self.composed_ns = Some(frame_ns);
        }
        self.sampled_t = ((frame_ns - self.started_ns) as f64 / self.duration_ns as f64).min(1.0);
        for track in &mut self.tracks {
            track.current =
                Pose::interpolate(track.start, track.end, track.curve.sample(self.sampled_t));
        }
    }

    #[cfg(windows)]
    fn adjusted_curve(&self, curve: SlideCurve, delay: u64, duration_ns: u64) -> SlideCurve {
        match curve {
            SlideCurve::Continuation(m) if delay != 0 && self.duration_ns != 0 => {
                SlideCurve::Continuation(m * duration_ns as f64 / self.duration_ns as f64)
            }
            curve => curve,
        }
    }

    #[cfg(windows)]
    pub(crate) fn resize_timing(&self) -> Option<SlideTiming> {
        if !self.active || self.sliding || !self.motion.uses_compositor_slides() {
            return None;
        }
        let delay = self.composed_ns.map_or(0, |frame| {
            frame
                .saturating_sub(self.started_ns)
                .min(self.duration_ns / 20)
        });
        let duration_ns = self.duration_ns - delay;
        // Preserve the wall-clock deadline and incoming pixels/second velocity
        // when DComp already composed a frame ahead of the redirect command.
        let curve = self.adjusted_curve(self.slide_curve, delay, duration_ns);
        Some(SlideTiming {
            start_ns: self.started_ns.saturating_add(delay),
            duration_ns,
            curve,
            // A redirect can replace the preset with a continuation curve.
            // Keep the original axis policy through that replacement.
            shared_axes: self.uses_glide()
                || matches!(self.motion.window_easing, Easing::Hyprland | Easing::Linear),
        })
    }

    /// Returns per-window [`SlideTiming`] preserving that specific track's
    /// continuation velocity across multi-window interruptions.
    #[cfg(windows)]
    pub(crate) fn track_resize_timing(&self, window: WindowId) -> Option<SlideTiming> {
        let base = self.resize_timing()?;
        let delay = base.start_ns.saturating_sub(self.started_ns);
        let track_curve = self
            .tracks
            .iter()
            .find(|track| track.window == window)
            .map_or(self.slide_curve, |track| track.curve);
        Some(SlideTiming {
            curve: self.adjusted_curve(track_curve, delay, base.duration_ns),
            ..base
        })
    }

    #[cfg(windows)]
    pub(crate) fn swap_timing(
        &self,
        area: Rect,
        hz: Option<u32>,
        interrupted: bool,
    ) -> Option<SlideTiming> {
        let timing = self.resize_timing()?;
        let mut moving = 0;
        for track in &self.tracks {
            let a = track.start.rect;
            let b = track.end.rect;
            if !area.overlaps(a)
                || !area.overlaps(b)
                || a.width.abs_diff(b.width) > 1
                || a.height.abs_diff(b.height) > 1
                || track.start.alpha != 255
                || track.end.alpha != 255
            {
                return None;
            }
            moving += usize::from(a.x != b.x || a.y != b.y);
        }
        // Keep a fresh swap's first compositor frame close to the starting
        // slots. Reversals already have a visible tree and can start now.
        let delay = hz
            .filter(|&hz| !interrupted && self.composed_ns.is_none() && hz > 1)
            .map_or(0, |hz| {
                (2_000_000_000 / u64::from(hz)).min(self.duration_ns / 18)
            });
        (moving >= 2).then_some(if delay == 0 {
            timing
        } else {
            let duration_ns = self.duration_ns - delay;
            let curve = match timing.curve {
                SlideCurve::Continuation(m) => {
                    SlideCurve::Continuation(m * duration_ns as f64 / self.duration_ns as f64)
                }
                curve => curve,
            };
            SlideTiming {
                start_ns: self.started_ns.saturating_add(delay),
                duration_ns,
                curve,
                ..timing
            }
        })
    }

    #[cfg(windows)]
    pub(crate) fn is_workspace_slide(&self) -> bool {
        self.sliding
    }

    /// DComp first presents a fresh slide about two refresh periods after dispatch.
    /// A redirected slide already has a visible root and starts at its last pose.
    #[cfg(windows)]
    pub(crate) fn compositor_timing(&self, hz: Option<u32>) -> Option<SlideTiming> {
        if !self.active || !self.sliding || !self.motion.uses_compositor_slides() {
            return None;
        }
        let delay = match (self.slide_lead_ns, hz) {
            (Some(lead), Some(hz)) if hz > 1 => (2_000_000_000 / u64::from(hz))
                .min(16_666_667)
                .min(self.duration_ns / 20)
                .saturating_sub(lead),
            (None, _) => self.composed_ns.map_or(0, |frame| {
                frame
                    .saturating_sub(self.started_ns)
                    .min(self.duration_ns / 20)
            }),
            _ => 0,
        };
        let duration_ns = self.duration_ns - delay;
        // The outgoing frame already accounts for this lead. Preserve both the
        // wall-clock deadline and the incoming velocity in pixels per second.
        let curve = match self.slide_curve {
            SlideCurve::Continuation(m) if delay != 0 => {
                SlideCurve::Continuation(m * duration_ns as f64 / self.duration_ns as f64)
            }
            curve => curve,
        };
        Some(SlideTiming {
            start_ns: self.started_ns.saturating_add(delay),
            duration_ns,
            curve,
            shared_axes: true,
        })
    }

    /// Apply the native clock only after a successful commit. Legacy fallback keeps its lead.
    #[cfg(windows)]
    pub(crate) fn commit_slide_timing(&mut self, timing: SlideTiming) {
        let old_duration = self.duration_ns;
        let delay = timing.start_ns.saturating_sub(self.started_ns);
        if delay != 0 && old_duration != 0 {
            for track in &mut self.tracks {
                if let SlideCurve::Continuation(m) = track.curve {
                    track.curve = SlideCurve::Continuation(
                        m * timing.duration_ns as f64 / old_duration as f64,
                    );
                }
            }
        }
        self.started_ns = timing.start_ns;
        self.duration_ns = timing.duration_ns;
        self.slide_curve = timing.curve;
        self.slide_lead_ns = None;
        self.composed_ns = None;
    }

    /// Retargeted start poses can differ from the model's resting rectangles.
    #[cfg(windows)]
    pub(crate) fn slide_targets(&self) -> impl Iterator<Item = TrackTarget> + '_ {
        self.tracks.iter().map(|track| TrackTarget {
            window: track.window,
            start: track.start,
            end: track.end,
            native_scale: track.native_scale,
        })
    }

    /// Only a fresh slide can predict the midpoint of the next refresh interval.
    pub(crate) fn set_slide_refresh(&mut self, hz: Option<u32>) {
        if let Some(lead) = &mut self.slide_lead_ns {
            *lead = hz.filter(|&hz| hz > 1).map_or(0, |hz| {
                (500_000_000 / u64::from(hz)).min(self.duration_ns / 60)
            });
        }
    }

    /// Removes a source window that closed or disappeared mid-transition.
    pub fn remove_source(&mut self, window: WindowId) {
        self.tracks.retain(|t| t.window != window);
        if self.tracks.is_empty() {
            self.active = false;
            self.deferred_end_ns = None;
            self.redirected = false;
        }
    }

    /// Cancels all motion immediately (e.g., display sleep, device removal, user click).
    pub fn cancel(&mut self) {
        self.tracks.clear();
        self.active = false;
        self.deferred_end_ns = None;
        self.redirected = false;
    }

    /// Evaluates one frame at shared monotonic timestamp `now_ns` into reusable buffer `out`.
    /// Performs ZERO heap allocations once `out` has capacity >= `tracks.len()`.
    pub fn evaluate_frame(&mut self, now_ns: u64, out: &mut Vec<EvaluatedTrack>) -> FrameStatus {
        out.clear();
        if !self.active {
            return FrameStatus::Idle;
        }
        let elapsed = now_ns.saturating_sub(self.started_ns);
        let done = !self.is_deferred() && elapsed >= self.duration_ns;
        let t = if self.is_deferred() {
            0.
        } else {
            // Prediction changes the pose only. The actual clock controls completion.
            let sample = elapsed.saturating_add(self.slide_lead_ns.unwrap_or(0));
            (sample as f64 / self.duration_ns as f64).min(1.0)
        };
        self.sampled_t = t;

        let mut dirty_count = 0usize;
        for track in &mut self.tracks {
            let next_pose = Pose::interpolate(track.start, track.end, track.curve.sample(t));
            let dirty = track.last_committed != Some(next_pose);
            track.current = next_pose;
            if dirty {
                track.last_committed = Some(next_pose);
                dirty_count += 1;
            }
            out.push(EvaluatedTrack {
                window: track.window,
                pose: next_pose,
                native_scale: track.native_scale,
                dirty,
            });
        }

        if done {
            self.active = false;
            FrameStatus::Completed { dirty_count }
        } else {
            FrameStatus::Active { dirty_count }
        }
    }
}

/// Separates submission timing from actual OS/camera presentation timing per PLAN.md P03.
#[derive(Clone, Debug)]
pub struct CadenceReport {
    pub target_hz: f64,
    pub interval_ms: f64,
    pub submission_gaps_ms: Vec<f64>,
    pub presentation_gaps_ms: Option<Vec<f64>>,
    pub submission_over_1_5x_pct: f64,
    pub presentation_over_1_5x_pct: Option<f64>,
    pub submission_p99_ms: f64,
    pub submission_worst_ms: f64,
    pub presentation_p99_ms: Option<f64>,
    pub presentation_worst_ms: Option<f64>,
}

impl CadenceReport {
    pub fn analyze(
        target_hz: f64,
        submission_timestamps_ns: &[u64],
        presentation_timestamps_ns: Option<&[u64]>,
    ) -> Self {
        let interval_ms = 1_000.0 / target_hz.max(1.0);
        let threshold_ms = interval_ms * 1.5;

        let (sub_gaps, sub_over, sub_p99, sub_worst) =
            summarize_gaps(submission_timestamps_ns, threshold_ms);

        let (pres_gaps, pres_over, pres_p99, pres_worst) = match presentation_timestamps_ns {
            Some(ts) if ts.len() >= 2 => {
                let (g, o, p, w) = summarize_gaps(ts, threshold_ms);
                (Some(g), Some(o), Some(p), Some(w))
            }
            _ => (None, None, None, None),
        };

        Self {
            target_hz,
            interval_ms,
            submission_gaps_ms: sub_gaps,
            presentation_gaps_ms: pres_gaps,
            submission_over_1_5x_pct: sub_over,
            presentation_over_1_5x_pct: pres_over,
            submission_p99_ms: sub_p99,
            submission_worst_ms: sub_worst,
            presentation_p99_ms: pres_p99,
            presentation_worst_ms: pres_worst,
        }
    }

    pub fn meets_1_percent_budget(&self) -> Option<bool> {
        self.presentation_over_1_5x_pct.map(|pct| pct <= 1.0)
    }
}

fn summarize_gaps(timestamps_ns: &[u64], threshold_ms: f64) -> (Vec<f64>, f64, f64, f64) {
    if timestamps_ns.len() < 2 {
        return (Vec::new(), 0.0, 0.0, 0.0);
    }
    let mut gaps: Vec<f64> = timestamps_ns
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]) as f64 / 1_000_000.0)
        .collect();
    let over = gaps.iter().filter(|&&g| g > threshold_ms).count();
    let over_pct = (over as f64 * 100.0) / gaps.len() as f64;

    let mut sorted = gaps.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let p99_idx = (sorted.len() * 99).div_ceil(100).saturating_sub(1);
    let p99 = sorted[p99_idx.min(sorted.len() - 1)];
    let worst = *sorted.last().unwrap_or(&0.0);
    gaps.shrink_to_fit();
    (gaps, over_pct, p99, worst)
}

#[test]
fn glide_tracks_the_reference_and_arrives_at_rest() {
    let config = crate::config::MotionConfig::from_toml_str(
        "[motion]\nwindow_easing = 'glide'\nworkspace_easing = 'glide'",
    )
    .unwrap();
    let curve = config.motion.window_easing;
    assert_eq!(config.motion.workspace_easing, curve);
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    assert_eq!(curve.derivative(0.0), 0.0);
    assert_eq!(curve.derivative(1.0), 0.0);

    // Approximate normalized progress from the 60 Hz tile crossing.
    for (t, progress) in [
        (0.1, 0.05),
        (0.25, 0.33),
        (0.5, 0.75),
        (0.75, 0.95),
        (0.9, 0.993),
    ] {
        assert!((curve.sample(t) - progress).abs() < 0.03);
    }
    let mut last = 0.0;
    for tick in 1..1000 {
        let t = f64::from(tick) / 1000.0;
        let value = curve.sample(t);
        assert!(last < value && value < 1.0);
        let slope = (curve.sample(t + 1e-6) - curve.sample(t - 1e-6)) / 2e-6;
        assert!((curve.derivative(t) - slope).abs() < 1e-7);
        last = value;
    }
}

#[test]
fn hyprland_ease_out_quart_tracks_the_reference_and_derivative() {
    let config = crate::config::MotionConfig::from_toml_str(
        "[motion]\nwindow_easing = 'hyprland'\nworkspace_easing = 'hyprland'",
    )
    .unwrap();
    let curve = config.motion.window_easing;
    assert_eq!(curve, Easing::Hyprland);
    assert_eq!(config.motion.workspace_easing, curve);
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    for tick in 0..=1000 {
        let t = f64::from(tick) / 1000.0;
        let expected = 1.0 - (1.0 - t).powi(4);
        assert!((curve.sample(t) - expected).abs() < 1e-12);
        let derivative = 4.0 * (1.0 - t).powi(3);
        assert!((curve.derivative(t) - derivative).abs() < 1e-12);
    }
    assert!((curve.sample(0.25) - 0.683_593_75).abs() < 1e-12);
    assert!((curve.sample(0.5) - 0.9375).abs() < 1e-12);
    assert!((curve.sample(0.75) - 0.996_093_75).abs() < 1e-12);
}

#[cfg(windows)]
#[test]
fn hyprland_reshapes_share_one_axis_curve_and_velocity() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Hyprland,
        reflow_or_swap_ms: 260,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 1000, 1200)),
        end: Pose::opaque(Rect::new(0, 0, 1400, 800)),
        native_scale: true,
    };
    let kind = TransitionKind::ReflowOrSwap;
    timeline.start_or_retarget(1, 0, kind, &[track]);
    let first = timeline.resize_timing().unwrap();
    for shrinking in [false, true] {
        let axis = first.with_reshape_axis(shrinking);
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            assert_eq!(axis.sample(t), first.sample(t));
            assert_eq!(axis.derivative(t), first.derivative(t));
        }
    }
    let mut frames = Vec::new();
    timeline.evaluate_frame(65_000_000, &mut frames);
    let visible = frames[0].pose;
    assert_eq!(
        visible,
        Pose::interpolate(track.start, track.end, first.sample(0.25))
    );
    let next = TrackTarget {
        start: track.end,
        end: Pose::opaque(Rect::new(0, 0, 1800, 400)),
        ..track
    };
    timeline.start_or_retarget(2, 65_000_000, kind, &[next]);
    let second = timeline.resize_timing().unwrap();
    let remaining = f64::from(next.end.rect.width - visible.rect.width);
    let velocity = 400.0 * first.derivative(0.25);
    assert!(velocity > 0.0);
    assert!((remaining * second.derivative(0.0) - velocity).abs() < 1e-6);
}

#[cfg(windows)]
#[test]
fn glide_reshapes_keep_one_clock_and_velocity_on_repeated_commands() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        reflow_or_swap_ms: 320,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 1000, 1200)),
        end: Pose::opaque(Rect::new(0, 0, 1400, 800)),
        native_scale: true,
    };
    let kind = TransitionKind::ReflowOrSwap;
    timeline.start_or_retarget(1, 0, kind, &[track]);
    let first = timeline.resize_timing().unwrap();
    let mut frames = Vec::new();
    timeline.evaluate_frame(80_000_000, &mut frames);
    let visible = frames[0].pose;
    assert_eq!(
        visible,
        Pose::interpolate(track.start, track.end, first.sample(0.25))
    );
    let next = TrackTarget {
        start: track.end,
        end: Pose::opaque(Rect::new(0, 0, 1800, 400)),
        ..track
    };
    timeline.start_or_retarget(2, 80_000_000, kind, &[next]);
    let second = timeline.resize_timing().unwrap();
    let remaining = f64::from(next.end.rect.width - visible.rect.width);
    let velocity = 400.0 * first.derivative(0.25);
    assert!(velocity > 0.0);
    assert!((remaining * second.derivative(0.0) - velocity).abs() < 1e-6);
    for timing in [first, second] {
        for shrinking in [false, true] {
            let axis = timing.with_reshape_axis(shrinking);
            assert_eq!(axis.sample(0.25), timing.sample(0.25));
            assert_eq!(axis.derivative(0.25), timing.derivative(0.25));
        }
    }
}

#[cfg(windows)]
#[test]
fn linear_reshapes_and_reversals_move_both_axes_at_constant_speed() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Linear,
        reflow_or_swap_ms: 300,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 600, 900)),
        end: Pose::opaque(Rect::new(0, 0, 1200, 450)),
        native_scale: true,
    };
    timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[track]);
    let timing = timeline.resize_timing().unwrap();
    for shrinking in [false, true] {
        assert_eq!(timing.with_reshape_axis(shrinking).sample(0.25), 0.25);
    }
    let mut frames = Vec::new();
    timeline.evaluate_frame(150_000_000, &mut frames);
    assert_eq!(frames[0].pose.rect, Rect::new(0, 0, 900, 675));
    let reverse = TrackTarget {
        start: track.end,
        end: track.start,
        ..track
    };
    timeline.start_or_retarget(2, 150_000_000, TransitionKind::ReflowOrSwap, &[reverse]);
    timeline.evaluate_frame(225_000_000, &mut frames);
    assert_eq!(frames[0].pose.rect.width, 825);
}

#[test]
fn fresh_slide_predicts_refresh_midpoints_without_advancing_completion_or_redirects() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        workspace_easing: Easing::Linear,
        workspace_switch_ms: 500,
        ..Default::default()
    });
    let track = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 100, 100)),
        end: Pose::opaque(Rect::new(1200, 0, 100, 100)),
        native_scale: false,
    };
    let mut frame = Vec::new();
    for (hz, first_x) in [(None, 0), (Some(120), 10), (Some(60), 20), (Some(30), 20)] {
        timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[track]);
        timeline.set_slide_refresh(hz);
        timeline.evaluate_frame(0, &mut frame);
        assert_eq!(frame[0].pose.rect.x, first_x);
        timeline.evaluate_frame(2_500_000, &mut frame);
        assert_eq!(frame[0].pose.rect.x, first_x + 6);
        assert!(matches!(
            timeline.evaluate_frame(499_999_999, &mut frame),
            FrameStatus::Active { .. }
        ));
        assert!(matches!(
            timeline.evaluate_frame(500_000_000, &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, track.end);
    }
    timeline.start_or_retarget(2, 0, TransitionKind::WorkspaceSwitch, &[track]);
    timeline.set_slide_refresh(Some(120));
    timeline.evaluate_frame(100_000_000, &mut frame);
    let previous = frame[0].pose;
    let reverse = TrackTarget {
        start: track.end,
        end: track.start,
        ..track
    };
    timeline.start_or_retarget(3, 101_000_000, TransitionKind::WorkspaceSwitch, &[reverse]);
    timeline.set_slide_refresh(Some(120));
    timeline.evaluate_frame(101_000_000, &mut frame);
    assert_eq!(frame[0].pose, previous);
    timeline.cancel();
    timeline.start_or_retarget(4, 0, TransitionKind::Open, &[track]);
    timeline.set_slide_refresh(Some(120));
    timeline.evaluate_frame(0, &mut frame);
    assert_eq!(frame[0].pose, track.start);
}

#[test]
fn balanced_growth_reveals_pixels_gradually_without_delaying_equal_size_swaps() {
    let motion = MotionSection {
        compositor_slides: true,
        window_easing: Easing::Balanced,
        ..Default::default()
    };
    let grow = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 800, 700)),
        end: Pose::opaque(Rect::new(0, 0, 1600, 700)),
        native_scale: true,
    };
    let kind = TransitionKind::ReflowOrSwap;
    let curve = SlideCurve::window(&motion, kind, &[grow]);
    assert!(curve.sample(0.2) < 0.1);
    assert!(curve.sample(0.5) > 0.5);
    assert_eq!(curve.sample(1.), 1.);
    for i in 1..100 {
        let t = f64::from(i) / 100.;
        let slope = (curve.sample(t + 1e-6) - curve.sample(t - 1e-6)) / 2e-6;
        assert!(slope > 0. && (curve.derivative(t) - slope).abs() < 1e-6);
    }
    let swap = TrackTarget {
        end: grow.start.shifted(820, 0),
        ..grow
    };
    assert!(
        (SlideCurve::window(&motion, kind, &[swap]).sample(0.2) - Easing::Balanced.sample(0.2))
            .abs()
            < 1e-12
    );
    let linear = MotionSection {
        window_easing: Easing::Linear,
        ..motion
    };
    assert_eq!(SlideCurve::window(&linear, kind, &[grow]).sample(0.2), 0.2);
}

#[test]
fn balanced_slide_limits_initial_steps_and_keeps_velocity_across_rapid_redirects() {
    let curve = Easing::Balanced;
    assert_eq!(curve.sample(-1.0), 0.0);
    assert_eq!(curve.sample(0.0), 0.0);
    assert_eq!(curve.sample(1.0), 1.0);
    assert_eq!(curve.sample(2.0), 1.0);
    // A 500 ms slide has 60 intervals at 120 Hz.
    let mut previous = 0.0;
    for tick in 1..=60 {
        let progress = curve.sample(f64::from(tick) / 60.0);
        assert!((0.0..=2.35 / 60.0).contains(&(progress - previous)));
        previous = progress;
    }
    assert!((0.030..0.031).contains(&curve.sample(1.0 / 60.0)));
    assert!((0.54..0.55).contains(&curve.sample(0.25)));

    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        workspace_easing: curve,
        workspace_switch_ms: 500,
        ..Default::default()
    });
    let mut target = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 100, 100)),
        end: Pose::opaque(Rect::new(2757, 0, 100, 100)),
        native_scale: false,
    };
    let mut frame = Vec::new();
    let mut x_at = |tl: &mut MotionTimeline, tick: u64| {
        tl.evaluate_frame(tick * 1_000_000_000 / 120, &mut frame);
        frame[0].pose.rect.x
    };
    timeline.start_or_retarget(1, 0, TransitionKind::WorkspaceSwitch, &[target]);
    timeline.set_slide_refresh(Some(120));
    assert_eq!(x_at(&mut timeline, 0), 41);
    for tick in [3, 6] {
        let before = x_at(&mut timeline, tick - 1);
        let x = x_at(&mut timeline, tick);
        target.end = target.end.shifted(2757, 0);
        timeline.start_or_retarget(
            tick,
            tick * 1_000_000_000 / 120,
            TransitionKind::WorkspaceSwitch,
            &[target],
        );
        timeline.set_slide_refresh(Some(120));
        assert_eq!(x_at(&mut timeline, tick), x);
        let after = x_at(&mut timeline, tick + 1);
        assert!(x > before && after > x);
        assert!(
            ((after - x) - (x - before)).abs() <= 5,
            "{before}, {x}, {after}"
        );
    }
    assert_eq!(x_at(&mut timeline, 66), target.end.rect.x);
}

#[cfg(windows)]
#[test]
fn redirected_resize_aligns_timing_to_composed_frame_with_continuous_velocity() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Balanced,
        reflow_or_swap_ms: 300,
        small_adjustment_ms: 120,
        ..MotionSection::DEFAULT
    });

    // 1. Continuing resize redirect within the duration/20 alignment window.
    let initial = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(100, 32, 800, 1200)),
        end: Pose::opaque(Rect::new(100, 32, 1200, 1400)),
        native_scale: false,
    };
    timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[initial]);
    let original = timeline.resize_timing().unwrap();
    assert_eq!(original.start_ns, 0);
    assert_eq!(original.duration_ns, 300_000_000);

    let command = 90_000_000;
    let composed = 98_000_000; // 8 ms ahead <= 300 ms / 20 (15 ms)
    timeline.sync_composed_pose(command, composed);

    let t_old = (composed - original.start_ns) as f64 / original.duration_ns as f64;
    let expected_start = Pose::interpolate(initial.start, initial.end, original.sample(t_old));
    let extended = TrackTarget {
        window: WindowId(1),
        start: initial.end,
        end: Pose::opaque(Rect::new(100, 32, 1600, 1600)),
        native_scale: false,
    };
    timeline.start_or_retarget(2, command, TransitionKind::ReflowOrSwap, &[extended]);

    let after = timeline.resize_timing().unwrap();
    assert_eq!(after.start_ns, composed);
    assert_eq!(after.start_ns + after.duration_ns, command + 300_000_000);
    let track = timeline.slide_targets().next().unwrap();
    assert_eq!(track.start, expected_start);

    // Incoming 4-edge velocity projected onto the new displacement matches the
    // outgoing initial speed in pixels/ns.
    let old_edges = [
        0.0,
        0.0,
        f64::from(initial.end.rect.right() - initial.start.rect.right()),
        f64::from(initial.end.rect.bottom() - initial.start.rect.bottom()),
    ];
    let new_edges = [
        0.0,
        0.0,
        f64::from(extended.end.rect.right() - expected_start.rect.right()),
        f64::from(extended.end.rect.bottom() - expected_start.rect.bottom()),
    ];
    let dot: f64 = old_edges
        .iter()
        .zip(new_edges.iter())
        .map(|(o, n)| o * n)
        .sum();
    let new_mag: f64 = new_edges.iter().map(|d| d * d).sum::<f64>().sqrt();
    let old_speed = (dot / new_mag) * original.derivative(t_old) / original.duration_ns as f64;
    let new_speed = after.derivative(0.0) * new_mag / after.duration_ns as f64;
    assert!(
        (old_speed - new_speed).abs() < 1e-12,
        "old_speed={old_speed} new_speed={new_speed}"
    );

    timeline.commit_slide_timing(after);
    let mut frame = Vec::with_capacity(2);
    timeline.evaluate_frame(composed, &mut frame);
    assert_eq!(frame[0].pose, expected_start);
    timeline.evaluate_frame(command + 300_000_000, &mut frame);
    assert_eq!(frame[0].pose, extended.end);
    assert!(!timeline.is_active());

    // 2. Composed frame further ahead than duration/20 is clamped while keeping
    //    the wall-clock deadline and exact velocity continuity.
    let step1 = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(100, 32, 800, 1000)),
        end: Pose::opaque(Rect::new(100, 32, 1040, 1000)),
        native_scale: false,
    };
    timeline.start_or_retarget(3, 0, TransitionKind::SmallAdjustment, &[step1]);
    let first_small = timeline.resize_timing().unwrap();
    let cmd2 = 30_000_000;
    let composed_far = 42_000_000; // 12 ms ahead > 120 ms / 20 (6 ms)
    timeline.sync_composed_pose(cmd2, composed_far);
    let t_small = (composed_far - first_small.start_ns) as f64 / first_small.duration_ns as f64;
    let start_w = Pose::interpolate(step1.start, step1.end, first_small.sample(t_small))
        .rect
        .width;
    let step2 = TrackTarget {
        window: WindowId(1),
        start: step1.end,
        end: Pose::opaque(Rect::new(100, 32, 1320, 1000)),
        native_scale: false,
    };
    timeline.start_or_retarget(4, cmd2, TransitionKind::SmallAdjustment, &[step2]);
    let bounded = timeline.resize_timing().unwrap();
    assert_eq!(bounded.start_ns, cmd2 + 120_000_000 / 20);
    assert_eq!(bounded.start_ns + bounded.duration_ns, cmd2 + 120_000_000);
    let old_w_speed = first_small.derivative(t_small) * 240.0 / first_small.duration_ns as f64;
    let new_w_speed =
        bounded.derivative(0.0) * f64::from(1320 - start_w) / bounded.duration_ns as f64;
    assert!(
        (old_w_speed - new_w_speed).abs() < 1e-12,
        "old_w_speed={old_w_speed} new_w_speed={new_w_speed}"
    );
}

#[cfg(windows)]
#[test]
fn multi_window_interruption_preserves_independent_per_track_velocity() {
    let mut timeline = MotionTimeline::with_capacity(3);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        reflow_or_swap_ms: 300,
        ..MotionSection::DEFAULT
    });

    // Window 1 moves right by 600 px; Window 2 moves right by 200 px; Window 3 starts static.
    let w1 = TrackTarget {
        window: WindowId(1),
        start: Pose::opaque(Rect::new(0, 0, 400, 800)),
        end: Pose::opaque(Rect::new(600, 0, 400, 800)),
        native_scale: false,
    };
    let w2 = TrackTarget {
        window: WindowId(2),
        start: Pose::opaque(Rect::new(800, 0, 400, 800)),
        end: Pose::opaque(Rect::new(1000, 0, 400, 800)),
        native_scale: false,
    };
    let w3 = TrackTarget {
        window: WindowId(3),
        start: Pose::opaque(Rect::new(1400, 0, 400, 800)),
        end: Pose::opaque(Rect::new(1400, 0, 400, 800)),
        native_scale: false,
    };
    timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[w1, w2, w3]);
    let mut frame = Vec::with_capacity(3);
    timeline.evaluate_frame(90_000_000, &mut frame);

    let p1 = frame[0].pose;
    let p2 = frame[1].pose;
    // Interrupt: W1 continues right (+400), W2 reverses left (-400), W3 begins moving down (+300).
    let next = [
        TrackTarget {
            window: WindowId(1),
            start: w1.end,
            end: Pose::opaque(Rect::new(p1.rect.x + 400, 0, 400, 800)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(2),
            start: w2.end,
            end: Pose::opaque(Rect::new(p2.rect.x - 400, 0, 400, 800)),
            native_scale: false,
        },
        TrackTarget {
            window: WindowId(3),
            start: w3.end,
            end: Pose::opaque(Rect::new(1400, 300, 400, 800)),
            native_scale: false,
        },
    ];
    timeline.start_or_retarget(2, 90_000_000, TransitionKind::ReflowOrSwap, &next);

    let t1 = timeline.track_resize_timing(WindowId(1)).unwrap();
    let t2 = timeline.track_resize_timing(WindowId(2)).unwrap();
    let t3 = timeline.track_resize_timing(WindowId(3)).unwrap();
    // W1 continues with high positive incoming slope; W2 reverses cleanly with small min slope;
    // W3 is newly moving and starts with fresh Glide curve (derivative(0) == 0).
    assert!(t1.derivative(0.0) > 1.0, "W1 should preserve high velocity");
    assert!(
        t2.derivative(0.0) < t1.derivative(0.0),
        "reversing W2 must not inherit W1's forward speed"
    );
    assert!(
        t3.derivative(0.0) <= 0.05,
        "newly moving W3 must not jump with W1's speed"
    );
}

#[cfg(windows)]
#[test]
fn sync_composed_pose_at_or_after_deadline_reaches_endpoint_and_ignores_inactive() {
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        reflow_or_swap_ms: 200,
        ..MotionSection::DEFAULT
    });
    let start = Pose::opaque(Rect::new(0, 0, 500, 800));
    let end = Pose::opaque(Rect::new(500, 0, 1000, 800));
    timeline.start_or_retarget(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: WindowId(1),
            start,
            end,
            native_scale: true,
        }],
    );

    // Pre-deadline frame sample leaves sampled_t < 1.0.
    timeline.sync_composed_pose(180_000_000, 180_000_000);
    assert!(timeline.track_progress(WindowId(1)) < 1.0);

    // Command arrives after the 200ms deadline while DComp already composed the endpoint.
    timeline.sync_composed_pose(210_000_000, 205_000_000);
    assert!((timeline.track_progress(WindowId(1)) - 1.0).abs() < 1e-6);

    // Inactive timelines must remain untouched.
    timeline.cancel();
    timeline.sync_composed_pose(220_000_000, 220_000_000);
    assert!(!timeline.is_active());
}

#[test]
fn deferred_cancel_and_last_source_removal_reject_stale_launches() {
    let targets = [1, 2].map(|id| TrackTarget {
        window: WindowId(id),
        start: Pose::opaque(Rect::new(0, 0, 600, 800)),
        end: Pose::opaque(Rect::new(0, 0, 1200, 800)),
        native_scale: true,
    });
    let mut timeline = MotionTimeline::with_capacity(2);
    let mut frame = Vec::with_capacity(2);
    for cancel in [true, false] {
        timeline.start_timed(1, 0, TransitionKind::ReflowOrSwap, &targets, 200);
        timeline.defer_launch(Some(500_000_000));
        timeline.remove_source(WindowId(1));
        assert_eq!(timeline.deferred_started_ns(), Some(0));
        assert_eq!(timeline.scheduled_end_ms(), Some(500));
        timeline.evaluate_frame(300_000_000, &mut frame);
        assert_eq!(frame.len(), 1);
        assert_eq!(frame[0].window, WindowId(2));
        if cancel {
            timeline.cancel();
        } else {
            timeline.remove_source(WindowId(2));
        }
        timeline.launch_deferred(310_000_000);
        assert_eq!(timeline.scheduled_end_ms(), None);
        assert_eq!(timeline.deferred_started_ns(), None);
        assert_eq!(timeline.track_count(), 0);
        assert_eq!(
            timeline.evaluate_frame(320_000_000, &mut frame),
            FrameStatus::Idle
        );
        assert!(frame.is_empty());
    }

    timeline.start_timed(2, 0, TransitionKind::ReflowOrSwap, &targets, 200);
    timeline.defer_launch(None);
    timeline.start_timed(3, 10_000_000, TransitionKind::ReflowOrSwap, &targets, 100);
    timeline.launch_deferred_with_duration(50_000_000, 200_000_000);
    assert_eq!(timeline.scheduled_end_ms(), Some(110));
    assert!(matches!(
        timeline.evaluate_frame(110_000_000, &mut frame),
        FrameStatus::Completed { .. }
    ));
    assert_eq!(timeline.track_count(), 2);
    timeline.launch_deferred(120_000_000);
    assert_eq!(
        timeline.evaluate_frame(130_000_000, &mut frame),
        FrameStatus::Idle
    );
    assert_eq!(timeline.track_count(), 2);
}

#[test]
fn deferred_launch_holds_at_start_until_launched_and_rebases_deadline() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Linear,
        reflow_or_swap_ms: 200,
        ..MotionSection::DEFAULT
    });
    let start = Pose::opaque(Rect::new(0, 0, 600, 800));
    let end = Pose::opaque(Rect::new(0, 0, 1200, 800));
    timeline.start_or_retarget(
        1,
        10_000_000,
        TransitionKind::ReflowOrSwap,
        &[TrackTarget {
            window: WindowId(1),
            start,
            end,
            native_scale: true,
        }],
    );
    assert!(!timeline.is_deferred());
    timeline.defer_launch(None);
    assert!(timeline.is_deferred());

    let mut frame = Vec::with_capacity(2);
    // Even past the original 200ms duration, deferred launch holds at start and stays Active.
    let status = timeline.evaluate_frame(300_000_000, &mut frame);
    assert!(matches!(status, FrameStatus::Active { .. }));
    assert!(timeline.is_active());
    assert!(timeline.is_deferred());
    assert_eq!(frame.len(), 1);
    assert_eq!(frame[0].pose, start);

    #[cfg(windows)]
    {
        timeline.sync_composed_pose(310_000_000, 310_000_000);
        assert_eq!(timeline.track_progress(WindowId(1)), 0.0);
    }

    // Launch at t = 150ms: deadline rebases to 150ms + 200ms = 350ms.
    timeline.launch_deferred(150_000_000);
    assert!(!timeline.is_deferred());
    let mid = timeline.evaluate_frame(250_000_000, &mut frame);
    assert!(matches!(mid, FrameStatus::Active { .. }));
    assert_eq!(frame[0].pose.rect.width, 900);

    let almost = timeline.evaluate_frame(349_000_000, &mut frame);
    assert!(matches!(almost, FrameStatus::Active { .. }));
    assert!(timeline.is_active());

    let done = timeline.evaluate_frame(350_000_000, &mut frame);
    assert!(matches!(done, FrameStatus::Completed { .. }));
    assert_eq!(frame[0].pose, end);
    assert!(!timeline.is_active());
}

#[test]
fn cold_close_compression_is_linear_and_bounded() {
    for (wait_ms, expected_ns) in [
        (0, 260_000_000),
        (100, 260_000_000),
        (120, 260_000_000),
        (285, 216_666_667),
        (450, 173_333_333),
        (700, 173_333_333),
    ] {
        let duration = |ns| compressed_cold_close_duration_ns(ns, wait_ms * 1_000_000);
        assert_eq!(duration(260_000_000), expected_ns);
        assert_eq!(duration(80_000_000), 80_000_000);
        assert_eq!(duration(0), 0);
    }
    assert_eq!(
        compressed_cold_close_duration_ns(200_000_000, u64::MAX),
        150_000_000
    );
}

#[test]
fn deferred_launch_overrides_duration_only_once_and_preserves_zero_override() {
    for (override_ns, visible_ns) in [(170_000_000, 170_000_000), (0, 260_000_000)] {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..MotionSection::DEFAULT
        });
        let target = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(0, 0, 640, 720)),
            end: Pose::opaque(Rect::new(0, 0, 1280, 720)),
            native_scale: true,
        };
        timeline.start_or_retarget(1, 10_000_000, TransitionKind::ReflowOrSwap, &[target]);
        timeline.defer_launch(None);
        assert_eq!(timeline.deferred_started_ns(), Some(10_000_000));
        let launch = 460_000_000;
        timeline.launch_deferred_with_duration(launch, override_ns);
        assert_eq!(timeline.deferred_started_ns(), None);
        timeline.launch_deferred_with_duration(launch + 1, 1);
        let mut frame = Vec::new();
        timeline.evaluate_frame(launch, &mut frame);
        assert_eq!(frame[0].pose, target.start);
        assert!(matches!(
            timeline.evaluate_frame(launch + visible_ns - 1, &mut frame),
            FrameStatus::Active { .. }
        ));
        assert!(matches!(
            timeline.evaluate_frame(launch + visible_ns, &mut frame),
            FrameStatus::Completed { .. }
        ));
        assert_eq!(frame[0].pose, target.end);
    }
}

#[test]
#[cfg(windows)]
fn deferred_reflow_preserves_the_full_visible_curve() {
    for wait_ms in [0, 40, 130, 480, 720] {
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: 260,
            ..MotionSection::DEFAULT
        });
        let target = TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(Rect::new(0, 0, 640, 720)),
            end: Pose::opaque(Rect::new(0, 0, 1280, 720)),
            native_scale: true,
        };
        timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[target]);
        timeline.defer_launch(Some(720_000_000));
        assert_eq!(timeline.scheduled_end_ms(), Some(720));
        let launch = wait_ms * 1_000_000;
        timeline.launch_deferred(launch);
        assert_eq!(timeline.scheduled_end_ms(), Some(wait_ms + 260));
        let timing = timeline.resize_timing().unwrap();
        assert_eq!(timing.start_ns, launch);
        assert_eq!(timing.duration_ns, 260_000_000);
        let mut frames = Vec::new();
        timeline.evaluate_frame(launch, &mut frames);
        assert_eq!(frames[0].pose, target.start);
        timeline.evaluate_frame(launch + timing.duration_ns, &mut frames);
        assert_eq!(frames[0].pose, target.end);
    }
}

#[test]
#[cfg(windows)]
fn native_reflow_keeps_the_outer_corner_fixed_through_reversal() {
    let tall = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
    let wide = Pose::opaque(Rect::new(119, 911, 2729, 857));
    let window = WindowId(1);
    for (start, end) in [(tall, wide), (wide, tall)] {
        for easing in [Easing::Linear, Easing::EaseOut] {
            let mut timeline = MotionTimeline::with_capacity(1);
            timeline.set_motion(MotionSection {
                window_easing: easing,
                reflow_or_swap_ms: 180,
                compositor_slides: true,
                ..Default::default()
            });
            let target = TrackTarget {
                window,
                start,
                end,
                native_scale: true,
            };
            timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[target]);
            timeline.defer_launch(None);
            let mut frames = Vec::new();
            timeline.evaluate_frame(90_000_000, &mut frames);
            assert_eq!(frames[0].pose, start);
            timeline.launch_deferred(140_000_000);
            timeline.use_native_reflow();
            let timing = timeline.track_resize_timing(window).unwrap();
            let mut last = start.rect;
            for ms in 0..=180 {
                timeline.evaluate_frame((140 + ms) * 1_000_000, &mut frames);
                let p = frames[0].pose.rect;
                assert_eq!((p.right(), p.bottom()), (2848, 1768));
                if ms > 0 && ms < 180 {
                    assert!((1355..2729).contains(&p.width));
                    assert!((858..1736).contains(&p.height));
                }
                if ms != 0 {
                    assert_ne!(p.x, last.x);
                    assert_ne!(p.y, last.y);
                }
                let t = ms as f64 / 180.;
                let position = if easing == Easing::Linear {
                    t
                } else {
                    timing.sample(t)
                };
                let expected = Pose::interpolate(start, end, position).rect;
                assert_eq!(p, expected);
                last = p;
            }
            assert_eq!(last, end.rect);
            timeline.start_or_retarget(2, 350_000_000, TransitionKind::ReflowOrSwap, &[target]);
            timeline.use_native_reflow();
            timeline.sync_composed_pose(440_000_000, 440_000_000);
            timeline.start_or_retarget(
                3,
                440_000_000,
                TransitionKind::ReflowOrSwap,
                &[TrackTarget {
                    start: end,
                    end: start,
                    ..target
                }],
            );
            let mid = timeline.slide_targets().next().unwrap().start.rect;
            assert_eq!(mid, Rect::new(807, 472, 2041, 1296));
        }
    }
}

#[cfg(windows)]
#[test]
fn mixed_reflow_keeps_the_shared_edge_aligned() {
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        reflow_or_swap_ms: 240,
        ..Default::default()
    });
    let track = |id, from, to| TrackTarget {
        window: WindowId(id),
        start: Pose::opaque(from),
        end: Pose::opaque(to),
        native_scale: true,
    };
    timeline.start_or_retarget(
        1,
        0,
        TransitionKind::ReflowOrSwap,
        &[
            track(1, Rect::new(600, 0, 600, 450), Rect::new(0, 300, 1200, 300)),
            track(
                2,
                Rect::new(0, 450, 1200, 450),
                Rect::new(0, 600, 1200, 300),
            ),
        ],
    );
    timeline.use_native_reflow();
    let mut frames = Vec::new();
    for ms in 0..=240 {
        timeline.evaluate_frame(ms * 1_000_000, &mut frames);
        assert_eq!(frames[0].pose.rect.bottom(), frames[1].pose.rect.top());
    }
}

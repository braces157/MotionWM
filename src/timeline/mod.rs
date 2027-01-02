use crate::config::{AnimationStyle, Easing, MotionSection, RendererMode};
use crate::layout::{Rect, WindowId};

/// What a motion is for. Each kind has its own duration.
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
        if !motion.is_on() {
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

const MAX_BEZIER_SLOPE: f64 = 50.0;

// General CSS cubic-bezier(x1, y1, x2, y2) solver returning (y, dy/dx).
// With x1, x2 in [0, 1], x(u) is monotonically non-decreasing, so bracketed
// Newton-Raphson with bisection fallback converges reliably without NaN/Inf.
fn cubic_bezier_position_and_slope(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> (f64, f64) {
    if t.is_nan() {
        return (0.0, 1.0);
    }
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        let slope = if x1 > 1e-5 {
            y1 / x1
        } else if x2 > 1e-5 {
            y2 / x2
        } else {
            1.0
        };
        return (0.0, slope.clamp(-MAX_BEZIER_SLOPE, MAX_BEZIER_SLOPE));
    }
    if t >= 1.0 {
        let dx_end = 1.0 - x2;
        let dx_prev = 1.0 - x1;
        let slope = if dx_end > 1e-5 {
            (1.0 - y2) / dx_end
        } else if dx_prev > 1e-5 {
            (1.0 - y1) / dx_prev
        } else {
            1.0
        };
        return (1.0, slope.clamp(-MAX_BEZIER_SLOPE, MAX_BEZIER_SLOPE));
    }

    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;

    let sample_x = |u: f64| ((ax * u + bx) * u + cx) * u;
    let sample_dx = |u: f64| (3.0 * ax * u + 2.0 * bx) * u + cx;
    let sample_y = |u: f64| ((ay * u + by) * u + cy) * u;
    let sample_dy = |u: f64| (3.0 * ay * u + 2.0 * by) * u + cy;

    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut u = t;
    for _ in 0..8 {
        let err = sample_x(u) - t;
        if err.abs() < 1e-9 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let dx = sample_dx(u);
        u = if dx.abs() < 1e-6 {
            0.5 * (lo + hi)
        } else {
            let newton = u - err / dx;
            if newton > lo && newton < hi {
                newton
            } else {
                0.5 * (lo + hi)
            }
        };
    }

    for _ in 0..12 {
        let err = sample_x(u) - t;
        if err.abs() <= 1e-7 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }

    let y = sample_y(u);
    let dx = sample_dx(u).max(1e-5);
    let slope = (sample_dy(u) / dx).clamp(-MAX_BEZIER_SLOPE, MAX_BEZIER_SLOPE);
    (y, slope)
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
            Easing::Bezier { .. } => self.bezier_points().map_or(1.0, |(x1, y1, x2, y2)| {
                cubic_bezier_position_and_slope(x1, y1, x2, y2, t).1
            }),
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
            Self::Bezier { .. } => self.bezier_points().map_or(t, |(x1, y1, x2, y2)| {
                cubic_bezier_position_and_slope(x1, y1, x2, y2, t).0
            }),
        }
    }
}

/// Hyprland-inspired ease-out curve:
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

    /// Centered scaled pose (`percent` in `50..=99`, e.g. `87` -> 6.5% inset per edge).
    #[inline]
    pub fn scaled_from_center(target: Rect, percent: u8, alpha: u8) -> Self {
        let inset = (100.0 - f64::from(percent.clamp(50, 99))) / 200.0;
        let dx = ((target.width as f64) * inset).round() as i32;
        let dy = ((target.height as f64) * inset).round() as i32;
        let rect = Rect::new(
            target.x.saturating_add(dx),
            target.y.saturating_add(dy),
            target.width.saturating_sub(dx.saturating_mul(2)).max(1),
            target.height.saturating_sub(dy.saturating_mul(2)).max(1),
        );
        Self { rect, alpha }
    }

    /// 87% opening pop-in pose (6.5% inset per edge, alpha = 0).
    #[inline]
    pub fn enter_popin(target: Rect) -> Self {
        Self::scaled_from_center(target, 87, 0)
    }

    /// Computes the starting pose for an entering window under `style`. Returns `None` for
    /// `AnimationStyle::None` (instant placement).
    pub fn enter_for_style(
        target: Rect,
        area: Rect,
        style: AnimationStyle,
        zoom_start_percent: u8,
        from_top_edge: bool,
    ) -> Option<Self> {
        match style {
            AnimationStyle::None => None,
            AnimationStyle::PopIn => Some(Self::scaled_from_center(target, zoom_start_percent, 0)),
            AnimationStyle::Zoom => Some(Self::scaled_from_center(target, zoom_start_percent, 255)),
            AnimationStyle::Fade => Some(Self::new(target, 0)),
            AnimationStyle::Slide => {
                let (dx, dy) = slide_edge_delta(target, area, from_top_edge);
                Some(Self::new(target, 0).shifted(dx, dy))
            }
        }
    }

    /// Computes the ending pose (`alpha = 0`) for a closing or hiding window under `style`.
    /// Returns `None` for `AnimationStyle::None`.
    pub fn exit_for_style(
        target: Rect,
        area: Rect,
        style: AnimationStyle,
        zoom_start_percent: u8,
        to_top_edge: bool,
    ) -> Option<Self> {
        match style {
            AnimationStyle::None => None,
            AnimationStyle::PopIn | AnimationStyle::Zoom => {
                Some(Self::scaled_from_center(target, zoom_start_percent, 0))
            }
            AnimationStyle::Fade => Some(Self::new(target, 0)),
            AnimationStyle::Slide => {
                let (dx, dy) = slide_edge_delta(target, area, to_top_edge);
                Some(Self::new(target, 0).shifted(dx, dy))
            }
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
        if !progress.is_finite() {
            return end;
        }
        if progress == 0.0 {
            return start;
        }
        if progress == 1.0 {
            return end;
        }
        let lerp_f64 =
            |a: i32, b: i32| -> f64 { (a as f64 + (b as f64 - a as f64) * progress).round() };
        let left = lerp_f64(start.rect.left(), end.rect.left())
            .clamp(i32::MIN as f64, (i32::MAX - 1) as f64) as i32;
        let top = lerp_f64(start.rect.top(), end.rect.top())
            .clamp(i32::MIN as f64, (i32::MAX - 1) as f64) as i32;
        let right = lerp_f64(start.rect.right(), end.rect.right())
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        let bottom = lerp_f64(start.rect.bottom(), end.rect.bottom())
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        let right = right.max(left.saturating_add(1));
        let bottom = bottom.max(top.saturating_add(1));
        let alpha = lerp_f64(start.alpha as i32, end.alpha as i32).clamp(0.0, 255.0) as u8;
        Self {
            rect: Rect::from_ltrb(left, top, right, bottom),
            alpha,
        }
    }
}

/// Computes a brisk edge-slide offset toward the nearest display edge (or top edge for
/// drop-down scratchpads) so `AnimationStyle::Slide` glides naturally into/out of place.
fn slide_edge_delta(target: Rect, area: Rect, prefer_top: bool) -> (i32, i32) {
    if prefer_top || area.is_empty() {
        let dy = -(target.height / 4).clamp(36, 140);
        return (0, dy);
    }
    let dl = (target.left() - area.left()).abs();
    let dr = (area.right() - target.right()).abs();
    let dt = (target.top() - area.top()).abs();
    let db = (area.bottom() - target.bottom()).abs();
    let min_d = dl.min(dr).min(dt).min(db);
    let step_x = (target.width / 4).clamp(36, 140);
    let step_y = (target.height / 4).clamp(36, 140);
    if min_d == dl {
        (-step_x, 0)
    } else if min_d == dr {
        (step_x, 0)
    } else if min_d == dt {
        (0, -step_y)
    } else {
        (0, step_y)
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
    /// The overlay has a tile for it.
    has_tile: bool,
    /// It floats above the tiles.
    is_on_top: bool,
    /// It belongs to a multi-window stack after this transition.
    is_stacked: bool,
    /// Intentional opaque GPU zoom-in (`AnimationStyle::Zoom`) rather than a native reflow resize.
    is_zoom_in: bool,
    /// Explicitly snapped instant (`AnimationStyle::None` / `no_anim`), so interruption must not
    /// carry forward an earlier mid-flight pose.
    is_instant: bool,
    /// Optional per-track duration override in nanoseconds (e.g. `close_ms` alongside sibling reflow).
    duration_ns: Option<u64>,
    /// Most recently sampled normalized progress `[0, 1]` for this specific track.
    sampled_t: f64,
    /// The display that its strip belongs to.
    strip: Option<Rect>,
    /// It came into the motion on the way, and keeps its distance to this one.
    leader: Option<WindowId>,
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
    /// Goes on at this slope and comes to rest as gently as the presets.
    Continuation(f64),
}

/// A faster motion would stop too suddenly.
const MAX_SLOPE: f64 = 8.0;

/// How far each edge has to go: left, top, right and bottom.
fn edge_moves(from: Rect, to: Rect) -> [f64; 4] {
    [
        f64::from(to.left()) - f64::from(from.left()),
        f64::from(to.top()) - f64::from(from.top()),
        f64::from(to.right()) - f64::from(from.right()),
        f64::from(to.bottom()) - f64::from(from.bottom()),
    ]
}

#[cfg(windows)]
fn edge_distance(from: Rect, to: Rect) -> f64 {
    let moves = edge_moves(from, to);
    moves.iter().map(|d| d * d).sum::<f64>().sqrt()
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
            Self::Preset(easing) => easing.sample(t),
            // Reveal the first few pixels slowly while the new client surface
            // paints, then settle at the original deadline.
            Self::Expansion => Easing::Balanced.sample(t * t),
            // Up to 2.5 this is the path with the least jerk. It would overshoot above that,
            // so it turns into the reference curve, which has a slope of 4.
            Self::Continuation(m) => {
                let left = (1.0 - t).max(0.0);
                if m <= 2.5 {
                    let bend = 10.0 - 6.0 * m + t * (8.0 * m - 15.0 + t * (6.0 - 3.0 * m));
                    t * (m + t * t * bend)
                } else if m <= 4.0 {
                    1.0 - left.powi(4) * (5.0 - m - (4.0 - m) * left)
                } else {
                    1.0 - left.powf(m)
                }
            }
        }
    }

    fn derivative(self, t: f64) -> f64 {
        match self {
            Self::Preset(easing) => easing.derivative(t),
            Self::Expansion => 2. * t * Easing::Balanced.derivative(t * t),
            Self::Continuation(m) => {
                let left = (1.0 - t).max(0.0);
                if m <= 2.5 {
                    left.powi(2) * (m * (1.0 + 2.0 * t) + 15.0 * (2.0 - m) * t * t)
                } else if m <= 4.0 {
                    left.powi(3) * (m + 5.0 * (4.0 - m) * t)
                } else {
                    m * left.powf(m - 1.0)
                }
            }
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
    /// For something that is no tile.
    pub(crate) fn new(start_ns: u64, duration_ns: u64, easing: Easing) -> Self {
        Self {
            start_ns,
            duration_ns,
            curve: SlideCurve::Preset(easing),
            shared_axes: true,
        }
    }

    pub fn sample(self, t: f64) -> f64 {
        self.curve.sample(t)
    }
    pub fn derivative(self, t: f64) -> f64 {
        self.curve.derivative(t)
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Idle,
    Deferred { deadline_ns: u64 },
    Running,
}

/// Zero-steady-state-allocation interruptible animation timeline shared across all displays.
pub struct MotionTimeline {
    generation: u64,
    phase: Phase,
    redirected: bool,
    sliding: bool,
    slide_curve: SlideCurve,
    slide_lead_ns: Option<u64>,
    composed_ns: Option<u64>,
    sampled_t: f64,
    motion: MotionSection,
    started_ns: u64,
    duration_ns: u64,
    home: Option<Rect>,
    tracks: Vec<MotionTrack>,
}

impl MotionTimeline {
    pub fn with_capacity(max_tracks: usize) -> Self {
        Self {
            generation: 0,
            phase: Phase::Idle,
            redirected: false,
            sliding: false,
            slide_curve: SlideCurve::Preset(Easing::default()),
            slide_lead_ns: None,
            composed_ns: None,
            sampled_t: 0.0,
            motion: MotionSection::default(),
            started_ns: 0,
            duration_ns: 0,
            home: None,
            tracks: Vec::with_capacity(max_tracks),
        }
    }

    /// Changing timing invalidates the current interpolation and its pending samples.
    pub(crate) fn motion(&self) -> MotionSection {
        self.motion
    }

    pub fn set_motion(&mut self, motion: MotionSection) {
        if self.motion != motion {
            self.cancel();
            self.motion = motion;
        }
    }

    pub(crate) fn duration_ms(&self, kind: TransitionKind, swap: bool) -> u64 {
        if swap
            && self.motion.is_on()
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
        self.phase != Phase::Idle
    }

    /// Whether the overlay has a live picture of this window until the motion ends.
    pub(crate) fn stands_in_for(&self, window: WindowId) -> bool {
        self.is_active()
            && self.motion.uses_compositor_slides()
            && self.tracks.iter().any(|t| t.window == window && t.has_tile)
    }

    /// The overlay could not make a tile for this window, so nothing stands in for it.
    pub fn leave_out(&mut self, window: WindowId) {
        for track in self.tracks.iter_mut().filter(|t| t.window == window) {
            track.has_tile = false;
        }
    }

    fn max_duration_ns(&self) -> u64 {
        self.tracks
            .iter()
            .filter_map(|t| t.duration_ns)
            .fold(self.duration_ns, u64::max)
    }

    /// Holds the motion until its first image is there, at the latest until `launch_by_ns`.
    pub(crate) fn defer_launch(&mut self, launch_by_ns: u64) {
        if self.is_active() {
            // Keep a fixed watchdog bound meanwhile. Launch replaces it with the end of the
            // actual animation.
            self.phase = Phase::Deferred {
                deadline_ns: launch_by_ns.saturating_add(self.max_duration_ns()),
            };
        }
    }

    #[cfg(windows)]
    pub(crate) fn track_pose(&self, window: WindowId) -> Option<Pose> {
        self.tracks
            .iter()
            .find(|t| t.window == window)
            .map(|t| t.current)
    }

    /// Moves the start of a fresh motion to the first frame the user can see.
    #[cfg(windows)]
    pub(crate) fn start_when_visible(&mut self, visible_ns: u64) {
        if self.is_fresh_start() && !self.is_deferred() {
            self.started_ns = self.started_ns.max(visible_ns);
            self.slide_lead_ns = None;
        }
    }

    /// The first frame of a fresh motion tells when it has begun.
    #[cfg(windows)]
    pub(crate) fn has_begun(&mut self, start_ns: u64) {
        if self.is_fresh_start() && !self.is_deferred() {
            self.started_ns = start_ns;
        }
    }

    /// When the motion has begun, or will begin.
    #[cfg(windows)]
    pub(crate) fn start_ns(&self) -> u64 {
        self.started_ns
    }

    /// Lets a redirected motion begin later, from where it stands on screen.
    #[cfg(windows)]
    pub(crate) fn advance_start_to(&mut self, frame_ns: u64) {
        if self.is_active() && !self.is_deferred() {
            self.started_ns = self.started_ns.max(frame_ns);
            self.slide_lead_ns = None;
        }
    }

    /// The interrupted motion went on while the new one was prepared. The rest of the way
    /// begins at the same speed.
    #[cfg(windows)]
    pub(crate) fn move_start(&mut self, window: WindowId, pose: Pose) {
        if let Some(track) = self.tracks.iter_mut().find(|t| t.window == window) {
            let before = edge_distance(track.start.rect, track.end.rect);
            let left = edge_distance(pose.rect, track.end.rect);
            if let SlideCurve::Continuation(slope) = &mut track.curve
                && left > 0.0
            {
                *slope = (*slope * before / left).min(MAX_SLOPE);
                if self.sliding && before > 0.0 {
                    self.slide_curve = track.curve;
                }
            }
            track.start = pose;
            track.current = pose;
        }
    }

    pub(crate) fn launch_deferred(&mut self, launch_ns: u64) {
        if self.is_deferred() {
            self.started_ns = launch_ns;
            self.sampled_t = 0.0;
            for track in &mut self.tracks {
                track.sampled_t = 0.0;
            }
            self.composed_ns = None;
            self.phase = Phase::Running;
        }
    }

    pub(crate) fn is_deferred(&self) -> bool {
        matches!(self.phase, Phase::Deferred { .. })
    }

    pub(crate) fn scheduled_end_ms(&self) -> Option<u64> {
        let end_ns = match self.phase {
            Phase::Idle => return None,
            Phase::Deferred { deadline_ns } => deadline_ns,
            Phase::Running => self.started_ns.saturating_add(self.max_duration_ns()),
        };
        Some(end_ns / 1_000_000)
    }

    #[cfg(windows)]
    pub(crate) fn is_fresh_start(&self) -> bool {
        self.is_active() && !self.redirected && self.composed_ns.is_none()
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
            .map_or_else(
                || self.slide_curve.sample(self.sampled_t),
                |track| track.curve.sample(track.sampled_t),
            )
    }

    #[cfg(windows)]
    pub(crate) fn uses_glide(&self) -> bool {
        self.motion.window_easing == Easing::Glide
    }

    /// Whether both workspaces move when an app takes the user to another one.
    pub(crate) fn moves_workspaces(&self) -> bool {
        self.motion.effective_renderer() == RendererMode::Hybrid
    }

    /// The display that all windows of this motion belong to. A workspace that slides
    /// passes over the neighbor display's coordinates without being seen there.
    #[cfg(windows)]
    pub(crate) fn home(&self) -> Option<Rect> {
        self.home
    }

    pub(crate) fn set_home(&mut self, area: Rect) {
        self.home = Some(area);
    }

    /// The display that a tile of a strip belongs to. No other one shows it, wherever it is.
    pub(crate) fn strip_of(&self, window: WindowId) -> Option<Rect> {
        self.tracks.iter().find(|t| t.window == window)?.strip
    }

    pub(crate) fn set_homes(&mut self, strip_of: impl Fn(WindowId) -> Option<Rect>) {
        for track in &mut self.tracks {
            track.strip = strip_of(track.window);
        }
    }

    /// A tile that comes into a running motion moves exactly like its neighbor.
    pub(crate) fn follow(&mut self, window: WindowId, leader: WindowId) {
        let curve = self.tracks.iter().find(|t| t.window == leader);
        let curve = curve.map(|t| t.curve);
        if let (Some(track), Some(curve)) =
            (self.tracks.iter_mut().find(|t| t.window == window), curve)
        {
            track.curve = curve;
            track.leader = Some(leader);
        }
    }

    #[cfg(windows)]
    pub(crate) fn leader_of(&self, window: WindowId) -> Option<WindowId> {
        self.tracks.iter().find(|t| t.window == window)?.leader
    }

    /// Tells which windows of this motion float above the tiles.
    pub(crate) fn set_on_top(&mut self, floats: impl Fn(WindowId) -> bool) {
        for track in &mut self.tracks {
            track.is_on_top = floats(track.window);
        }
    }

    pub(crate) fn is_on_top(&self, window: WindowId) -> bool {
        let mut tracks = self.tracks.iter();
        tracks.any(|t| t.window == window && t.is_on_top)
    }

    /// Tells which windows of this motion belong to a multi-window stack.
    pub(crate) fn set_stacked(&mut self, stacked: impl Fn(WindowId) -> bool) {
        for track in &mut self.tracks {
            track.is_stacked = stacked(track.window);
        }
    }

    #[cfg(windows)]
    pub(crate) fn is_stacked(&self, window: WindowId) -> bool {
        let mut tracks = self.tracks.iter();
        tracks.any(|t| t.window == window && t.is_stacked)
    }

    /// Marks tracks that use intentional opaque GPU center-scaling (`AnimationStyle::Zoom`).
    pub(crate) fn set_zoom_in(&mut self, zoom_in: impl Fn(WindowId) -> bool) {
        for track in &mut self.tracks {
            track.is_zoom_in = zoom_in(track.window);
        }
    }

    #[cfg(windows)]
    pub(crate) fn is_zoom_in(&self, window: WindowId) -> bool {
        self.tracks
            .iter()
            .any(|t| t.window == window && t.is_zoom_in)
    }

    /// Snaps tracks marked instant (`AnimationStyle::None` / `no_anim`) directly to their target
    /// pose so retargeting a mid-flight animation cannot keep animating them.
    pub(crate) fn snap_instant(&mut self, is_instant: impl Fn(WindowId) -> bool) {
        for track in &mut self.tracks {
            if is_instant(track.window) {
                track.start = track.end;
                track.current = track.end;
                track.is_instant = true;
            }
        }
    }

    #[cfg(windows)]
    pub(crate) fn is_instant(&self, window: WindowId) -> bool {
        self.tracks
            .iter()
            .any(|t| t.window == window && t.is_instant)
    }

    /// Overrides the animation duration for a specific track (e.g. `close_ms` on a closing window
    /// while neighboring siblings reflow with `reflow_or_swap_ms`).
    pub(crate) fn set_track_duration_ns(&mut self, window: WindowId, duration_ns: u64) {
        for track in &mut self.tracks {
            if track.window == window {
                track.duration_ns = Some(duration_ns);
            }
        }
    }

    /// Where the windows of an unfinished motion are now, and where they are going.
    pub(crate) fn unfinished(
        &self,
        now_ns: u64,
    ) -> impl Iterator<Item = (WindowId, Pose, Pose)> + '_ {
        let moving = self.is_before_deadline(now_ns);
        self.tracks
            .iter()
            .filter(move |_| moving)
            .map(|t| (t.window, t.current, t.end))
    }

    /// Effective workspace switch style, preserving legacy `workspace_easing = "glide"` fade.
    pub(crate) fn workspace_style(&self) -> AnimationStyle {
        if self.motion.workspace_style == AnimationStyle::Slide
            && self.motion.workspace_easing == Easing::Glide
        {
            AnimationStyle::Fade
        } else {
            self.motion.workspace_style
        }
    }

    pub(crate) fn fades_workspaces(&self) -> bool {
        self.workspace_style() == AnimationStyle::Fade
    }

    #[cfg(windows)]
    pub(crate) fn needs_start_frame(&self) -> bool {
        self.composed_ns.is_none()
            && match self.slide_curve {
                SlideCurve::Preset(Easing::Linear | Easing::Glide) => true,
                SlideCurve::Preset(easing @ Easing::Bezier { .. }) => easing.derivative(0.0) <= 1.0,
                _ => false,
            }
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
        for track in &mut self.tracks {
            if let Some(d) = &mut track.duration_ns {
                *d = d.saturating_sub(delay).max(1);
            }
        }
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
        match self.phase {
            Phase::Idle => false,
            Phase::Deferred { deadline_ns } => now_ns < deadline_ns,
            Phase::Running => now_ns.saturating_sub(self.started_ns) < self.max_duration_ns(),
        }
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
            let way = |from: Rect, to: Rect| {
                let (dx, dy) = (f64::from(to.x) - f64::from(from.x), to.y - from.y);
                (dx, f64::from(dy))
            };
            // Workspaces lie next to each other, or below each other.
            let new = way(old.current.rect, target.end.rect);
            let previous = way(old.start.rect, old.end.rect);
            let (dx, previous_dx) = if new.0.abs() >= new.1.abs() {
                (new.0, previous.0)
            } else {
                (new.1, previous.1)
            };
            if dx == 0.0 {
                return None;
            }
            let velocity = previous_dx * rate / self.duration_ns as f64;
            // A reversal cannot preserve the old sign. Start with at least one
            // pixel per 120 Hz tick to avoid a pause from rounding small moves.
            let min_speed = 120.0 / 1e9;
            let slope = (velocity * dx.signum()).max(min_speed) * duration_ns as f64 / dx.abs();
            Some(slope.min(MAX_SLOPE))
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
        let new_edges = edge_moves(old.current.rect, target.end.rect);
        let new_mag_sq: f64 = new_edges.iter().map(|&d| d * d).sum();
        if new_mag_sq <= 0.0 {
            return None;
        }
        let old_edges = edge_moves(old.start.rect, old.end.rect);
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
            projected.max(min_slope)
        } else {
            min_slope
        };
        Some((new_mag_sq, slope.min(MAX_SLOPE)))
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
            if old.sampled_t >= 1.0 {
                continue;
            }
            if let Some((mag_sq, slope)) = Self::track_continuation_slope(
                old,
                old.duration_ns.unwrap_or(self.duration_ns),
                old.sampled_t,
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
        self.redirected = preserve_prev;
        let prev_sliding = self.sliding;
        let prev_duration_ns = self.duration_ns;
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
        self.home = None;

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
            has_tile: false,
            is_on_top: false,
            is_stacked: false,
            is_zoom_in: false,
            is_instant: false,
            duration_ns: None,
            sampled_t: 0.0,
            strip: None,
            leader: None,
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
                    if old.sampled_t >= 1.0 {
                        return None;
                    }
                    Self::track_continuation_slope(
                        old,
                        old.duration_ns.unwrap_or(prev_duration_ns),
                        old.sampled_t,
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
                has_tile: true,
                is_on_top: false,
                is_stacked: false,
                is_zoom_in: false,
                is_instant: false,
                duration_ns: None,
                sampled_t: 0.0,
                strip: None,
                leader: None,
            });
        }
        self.phase = Phase::Running;
    }

    /// More steps follow soon, as from a key that stays down. The presets start fast and
    /// almost stop before the second step, so whatever is at rest gains its speed slowly.
    pub(crate) fn start_softly(&mut self) {
        if self.motion.window_easing == Easing::Linear {
            return;
        }
        let tracks = self.tracks.iter_mut().map(|track| &mut track.curve);
        for curve in tracks.chain([&mut self.slide_curve]) {
            if !matches!(curve, SlideCurve::Continuation(_)) {
                *curve = SlideCurve::Continuation(1.0);
            }
        }
    }

    /// Redirect from the frame DComp has already composed, even if its presentation
    /// time is ahead of the command. Sampling must never retire the previous root.
    #[cfg(windows)]
    pub(crate) fn sync_composed_pose(&mut self, now_ns: u64, frame_ns: u64) {
        if self.phase != Phase::Running || self.max_duration_ns() == 0 || frame_ns < self.started_ns
        {
            return;
        }
        if self.is_before_deadline(now_ns) {
            self.composed_ns = Some(frame_ns);
        }
        let elapsed = frame_ns - self.started_ns;
        self.sampled_t = if self.duration_ns == 0 {
            1.0
        } else {
            (elapsed as f64 / self.duration_ns as f64).min(1.0)
        };
        for track in &mut self.tracks {
            let track_dur = track.duration_ns.unwrap_or(self.duration_ns);
            let track_t = if track_dur == 0 {
                1.0
            } else {
                (elapsed as f64 / track_dur as f64).min(1.0)
            };
            track.sampled_t = track_t;
            track.current = Pose::interpolate(track.start, track.end, track.curve.sample(track_t));
        }
    }

    #[cfg(windows)]
    fn adjusted_curve(
        &self,
        curve: SlideCurve,
        delay: u64,
        base_duration_ns: u64,
        duration_ns: u64,
    ) -> SlideCurve {
        match curve {
            SlideCurve::Continuation(m) if delay != 0 && base_duration_ns != 0 => {
                SlideCurve::Continuation(m * duration_ns as f64 / base_duration_ns as f64)
            }
            curve => curve,
        }
    }

    #[cfg(windows)]
    pub(crate) fn resize_timing(&self) -> Option<SlideTiming> {
        if !self.is_active() || self.sliding || !self.motion.uses_compositor_slides() {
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
        let curve = self.adjusted_curve(self.slide_curve, delay, self.duration_ns, duration_ns);
        Some(SlideTiming {
            start_ns: self.started_ns.saturating_add(delay),
            duration_ns,
            curve,
            // A redirect can replace the preset with a continuation curve.
            // Keep the original axis policy through that replacement.
            shared_axes: self.uses_glide()
                || matches!(
                    self.motion.window_easing,
                    Easing::Hyprland | Easing::Linear | Easing::Bezier { .. }
                ),
        })
    }

    /// Returns per-window [`SlideTiming`] preserving that specific track's
    /// continuation velocity across multi-window interruptions.
    #[cfg(windows)]
    pub(crate) fn track_resize_timing(&self, window: WindowId) -> Option<SlideTiming> {
        let base = self.resize_timing()?;
        let delay = base.start_ns.saturating_sub(self.started_ns);
        let track = self.tracks.iter().find(|track| track.window == window);
        let track_curve = track.map_or(self.slide_curve, |t| t.curve);
        let track_base_ns = track
            .and_then(|t| t.duration_ns)
            .unwrap_or(self.duration_ns);
        let duration_ns = track_base_ns.saturating_sub(delay).max(1);
        Some(SlideTiming {
            duration_ns,
            curve: self.adjusted_curve(track_curve, delay, track_base_ns, duration_ns),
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
        if !self.is_active() || !self.sliding || !self.motion.uses_compositor_slides() {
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
            self.cancel();
        }
    }

    /// Cancels all motion immediately (e.g., display sleep, device removal, user click).
    pub fn cancel(&mut self) {
        self.tracks.clear();
        self.phase = Phase::Idle;
        self.redirected = false;
    }

    /// Evaluates one frame at shared monotonic timestamp `now_ns` into reusable buffer `out`.
    /// Performs ZERO heap allocations once `out` has capacity >= `tracks.len()`.
    pub fn evaluate_frame(&mut self, now_ns: u64, out: &mut Vec<EvaluatedTrack>) -> FrameStatus {
        out.clear();
        let (sample, done) = match self.phase {
            Phase::Idle => return FrameStatus::Idle,
            Phase::Deferred { .. } => (0, false),
            Phase::Running => {
                // Prediction changes the pose only. The actual clock controls completion.
                let elapsed = now_ns.saturating_sub(self.started_ns);
                let sample = elapsed.saturating_add(self.slide_lead_ns.unwrap_or(0));
                let max_dur = self.max_duration_ns();
                (sample, elapsed >= max_dur)
            }
        };
        self.sampled_t = if self.duration_ns == 0 {
            1.0
        } else {
            (sample as f64 / self.duration_ns as f64).min(1.0)
        };

        let mut dirty_count = 0usize;
        for track in &mut self.tracks {
            let track_dur = track.duration_ns.unwrap_or(self.duration_ns);
            let track_t = if track_dur == 0 {
                1.0
            } else {
                (sample as f64 / track_dur as f64).min(1.0)
            };
            track.sampled_t = track_t;
            let next_pose = Pose::interpolate(track.start, track.end, track.curve.sample(track_t));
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
            // Completion retains the last poses until the next start or cancellation.
            self.phase = Phase::Idle;
            FrameStatus::Completed { dirty_count }
        } else {
            FrameStatus::Active { dirty_count }
        }
    }
}

/// Separates submission timing from actual OS/camera presentation timing.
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

#[cfg(test)]
mod tests;

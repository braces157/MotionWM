//! Animation primitives: exponential/cubic/back tweens, per-toggle state,
//! and transition states for Layout and Surfaces hero previews.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::Hsla;
use motionwm::config::Easing;

#[inline]
pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Slight springy overshoot mirroring `cubic-bezier(0.3, 1.2, 0.4, 1)` from the prototype.
#[inline]
pub fn ease_out_back(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    let c1 = 1.28;
    let c3 = c1 + 1.0;
    1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
}

pub fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let p = t.clamp(0.0, 1.0);
    // Interpolate in RGB space so hex border cross-fades match DWM/prototype exactly.
    let ar = gpui::Rgba::from(a);
    let br = gpui::Rgba::from(b);
    gpui::Rgba {
        r: lerp_f32(ar.r, br.r, p),
        g: lerp_f32(ar.g, br.g, p),
        b: lerp_f32(ar.b, br.b, p),
        a: lerp_f32(ar.a, br.a, p),
    }
    .into()
}

#[derive(Copy, Clone, Debug)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    pub start: Instant,
    pub dur_ms: f32,
    pub overshoot: bool,
}

impl Tween {
    pub fn settled(val: f32) -> Self {
        Self {
            from: val,
            to: val,
            start: Instant::now(),
            dur_ms: 0.0,
            overshoot: false,
        }
    }

    pub fn set(&mut self, target: f32, dur_ms: f32, overshoot: bool, now: Instant) {
        if (self.to - target).abs() < 0.0005 {
            return;
        }
        let cur = self.sample(now);
        self.from = cur;
        self.to = target;
        self.start = now;
        self.dur_ms = dur_ms.max(0.0);
        self.overshoot = overshoot;
    }

    pub fn sample(&self, now: Instant) -> f32 {
        if self.dur_ms <= 0.0 {
            return self.to;
        }
        let elapsed_ms = now.saturating_duration_since(self.start).as_secs_f32() * 1000.0;
        let t = (elapsed_ms / self.dur_ms).clamp(0.0, 1.0);
        if t >= 1.0 {
            return self.to;
        }
        let e = if self.overshoot {
            ease_out_back(t)
        } else {
            ease_out_cubic(t)
        };
        lerp_f32(self.from, self.to, e)
    }

    pub fn is_active(&self, now: Instant) -> bool {
        self.dur_ms > 0.0
            && now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 < self.dur_ms
    }
}

#[derive(Default)]
pub struct ToggleAnims {
    map: HashMap<String, Tween>,
}

impl ToggleAnims {
    pub fn value(&mut self, id: &str, checked: bool, now: Instant) -> f32 {
        let target = if checked { 1.0 } else { 0.0 };
        let entry = self
            .map
            .entry(id.to_owned())
            .or_insert_with(|| Tween::settled(target));
        if (entry.to - target).abs() > 0.001 {
            entry.set(target, 160.0, false, now);
        }
        entry.sample(now).clamp(0.0, 1.0)
    }

    pub fn any_active(&self, now: Instant) -> bool {
        self.map.values().any(|tw| tw.is_active(now))
    }
}

/// Smoothly morphs layout wireframe rectangles whenever mode, gaps, orientation, or 1-window changes.
pub struct LayoutAnimState {
    pub from_rects: Vec<(f32, f32, f32, f32)>,
    pub to_rects: Vec<(f32, f32, f32, f32)>,
    pub start: Instant,
    pub dur_ms: f32,
    pub inner_tw: Tween,
    pub outer_tw: Tween,
    pub caliper_until: Option<Instant>,
    pub last_key: (u8, bool, bool),
}

impl LayoutAnimState {
    pub fn new(
        initial_rects: Vec<(f32, f32, f32, f32)>,
        inner: u32,
        outer: u32,
        key: (u8, bool, bool),
    ) -> Self {
        Self {
            from_rects: initial_rects.clone(),
            to_rects: initial_rects,
            start: Instant::now(),
            dur_ms: 0.0,
            inner_tw: Tween::settled(inner as f32),
            outer_tw: Tween::settled(outer as f32),
            caliper_until: None,
            last_key: key,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        rects: Vec<(f32, f32, f32, f32)>,
        inner: u32,
        outer: u32,
        key: (u8, bool, bool),
        easing: Easing,
        dur_ms: f32,
        now: Instant,
    ) {
        if key != self.last_key {
            let cur = self.sample_rects(easing, now);
            self.from_rects = cur;
            self.to_rects = rects;
            self.start = now;
            self.dur_ms = dur_ms;
            self.last_key = key;
        }
        let prev_in = self.inner_tw.to;
        let prev_out = self.outer_tw.to;
        if (prev_in - inner as f32).abs() > 0.1 || (prev_out - outer as f32).abs() > 0.1 {
            self.inner_tw.set(inner as f32, 120.0, false, now);
            self.outer_tw.set(outer as f32, 120.0, false, now);
            self.caliper_until = Some(now + Duration::from_millis(1200));
        }
    }

    pub fn sample_rects(&self, easing: Easing, now: Instant) -> Vec<(f32, f32, f32, f32)> {
        let t = if self.dur_ms <= 0.0 {
            1.0
        } else {
            ((now.saturating_duration_since(self.start).as_secs_f32() * 1000.0) / self.dur_ms)
                .clamp(0.0, 1.0)
        };
        let p = easing.sample(t as f64) as f32;
        if t >= 1.0 || self.from_rects.is_empty() {
            return self.to_rects.clone();
        }
        let n = self.from_rects.len().max(self.to_rects.len());
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let a = self.from_rects.get(i).copied().unwrap_or_else(|| {
                let b = self.to_rects[i];
                (b.0 + b.2 * 0.5, b.1 + b.3 * 0.5, 0.0, 0.0)
            });
            let b = self.to_rects.get(i).copied().unwrap_or((
                a.0 + a.2 * 0.5,
                a.1 + a.3 * 0.5,
                0.0,
                0.0,
            ));
            out.push((
                lerp_f32(a.0, b.0, p),
                lerp_f32(a.1, b.1, p),
                lerp_f32(a.2, b.2, p).max(1.0),
                lerp_f32(a.3, b.3, p).max(1.0),
            ));
        }
        out
    }

    pub fn caliper_alpha(&self, now: Instant) -> f32 {
        let Some(until) = self.caliper_until else {
            return 0.0;
        };
        if now >= until {
            return 0.0;
        }
        let rem_ms = until.saturating_duration_since(now).as_secs_f32() * 1000.0;
        (rem_ms / 320.0).clamp(0.0, 1.0)
    }

    pub fn is_active(&self, now: Instant) -> bool {
        let rect_active = self.dur_ms > 0.0
            && now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 < self.dur_ms;
        rect_active
            || self.inner_tw.is_active(now)
            || self.outer_tw.is_active(now)
            || self.caliper_until.is_some_and(|u| now < u)
    }
}

/// Smoothly animates Surfaces hero window focus fade, borders, radius, opacity, and shadows.
pub struct SurfaceAnimState {
    pub focus_tw: Tween,
    pub f_op_tw: Tween,
    pub u_op_tw: Tween,
    pub radius_tw: Tween,
    pub border_w_tw: Tween,
    pub shadow_op_tw: Tween,
}

impl SurfaceAnimState {
    pub fn new(
        focused_left: bool,
        f_op: u8,
        u_op: u8,
        radius: u8,
        border_w: u8,
        shadow_op: f32,
    ) -> Self {
        Self {
            focus_tw: Tween::settled(if focused_left { 1.0 } else { 0.0 }),
            f_op_tw: Tween::settled(f_op as f32),
            u_op_tw: Tween::settled(u_op as f32),
            radius_tw: Tween::settled(radius as f32),
            border_w_tw: Tween::settled(border_w as f32),
            shadow_op_tw: Tween::settled(shadow_op),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        focused_left: bool,
        border_ms: u64,
        f_op: u8,
        u_op: u8,
        radius: u8,
        border_w: u8,
        shadow_op: f32,
        now: Instant,
    ) {
        self.focus_tw.set(
            if focused_left { 1.0 } else { 0.0 },
            border_ms.max(80) as f32,
            false,
            now,
        );
        self.f_op_tw.set(f_op as f32, 140.0, false, now);
        self.u_op_tw.set(u_op as f32, 140.0, false, now);
        self.radius_tw.set(radius as f32, 140.0, false, now);
        self.border_w_tw.set(border_w as f32, 140.0, false, now);
        self.shadow_op_tw.set(shadow_op, 180.0, false, now);
    }

    pub fn is_active(&self, now: Instant) -> bool {
        self.focus_tw.is_active(now)
            || self.f_op_tw.is_active(now)
            || self.u_op_tw.is_active(now)
            || self.radius_tw.is_active(now)
            || self.border_w_tw.is_active(now)
            || self.shadow_op_tw.is_active(now)
    }
}

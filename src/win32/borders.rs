//! The thin line around a window in the colors of MotionWM. It fades to its new color when
//! the focus moves on, like in Hyprland.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmSetWindowAttribute};

use super::Win32Backend;
use crate::config::{Easing, parse_hex_rgb};
use crate::model::HandleFingerprint;

type Rgb = [u8; 3];

/// How often a border takes a new color on its way.
pub const STEP_MS: u32 = 8;

#[derive(Copy, Clone)]
struct Border {
    from: Rgb,
    to: Rgb,
    shown: Rgb,
    since: Instant,
    lasts: Duration,
    paint_dwm: bool,
}

impl Border {
    fn new(color: Rgb, now: Instant, paint_dwm: bool) -> Self {
        Self {
            from: color,
            to: color,
            shown: color,
            since: now,
            lasts: Duration::ZERO,
            paint_dwm,
        }
    }

    /// Starts from the color that it has right now. One that is on its way there goes on.
    fn turn(&mut self, to: Rgb, now: Instant, lasts: Duration, paint_dwm: bool) {
        self.paint_dwm = paint_dwm;
        if self.to != to {
            *self = Self {
                from: self.at(now),
                to,
                shown: self.shown,
                since: now,
                lasts,
                paint_dwm,
            };
        }
    }

    fn at(&self, now: Instant) -> Rgb {
        let gone = now.saturating_duration_since(self.since);
        if gone >= self.lasts {
            return self.to;
        }
        let share = Easing::Hyprland.sample(gone.as_secs_f64() / self.lasts.as_secs_f64());
        std::array::from_fn(|i| {
            let (from, to) = (f64::from(self.from[i]), f64::from(self.to[i]));
            (from + (to - from) * share).round() as u8
        })
    }
}

#[derive(Default)]
pub(super) struct Borders(HashMap<HandleFingerprint, Border>);

impl Borders {
    pub(super) fn forget(&mut self, fp: HandleFingerprint) {
        self.0.remove(&fp);
    }

    pub(super) fn shown_rgb(&self, fp: HandleFingerprint) -> Option<Rgb> {
        self.0.get(&fp).map(|b| b.shown)
    }

    fn turn(
        &mut self,
        fp: HandleFingerprint,
        to: Rgb,
        now: Instant,
        lasts: Duration,
        paint_dwm: bool,
    ) -> Rgb {
        if !self.0.contains_key(&fp) {
            // Windows that are gone would stay in here forever.
            self.0
                .retain(|fp, _| Win32Backend::current_pid(fp.hwnd) == Some(fp.pid));
        }
        let border = self
            .0
            .entry(fp)
            .or_insert_with(|| Border::new(to, now, paint_dwm));
        border.turn(to, now, lasts, paint_dwm);
        border.shown = border.at(now);
        border.shown
    }
}

fn paint(hwnd: isize, color: u32) {
    let _ = unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_BORDER_COLOR,
            (&raw const color).cast(),
            size_of::<u32>() as u32,
        )
    };
}

fn color_ref([r, g, b]: Rgb) -> u32 {
    u32::from_le_bytes([r, g, b, 0])
}

impl Win32Backend {
    /// Gives a window a border of this color, or none. It fades there from the color that
    /// this window has. Apps overwrite it now and then, so this always sets it. When custom
    /// border overlays are active (`paint_dwm == false`), the native 1 px DWM border is
    /// suppressed with `DWMWA_COLOR_NONE` so it never double-paints behind the overlay.
    pub(super) fn set_border(
        &mut self,
        fp: HandleFingerprint,
        hex: Option<&str>,
        lasts: Duration,
        paint_dwm: bool,
    ) {
        let Some(to) = hex.and_then(parse_hex_rgb) else {
            self.borders.forget(fp);
            return paint(fp.hwnd, DWMWA_COLOR_NONE);
        };
        let color = self.borders.turn(fp, to, Instant::now(), lasts, paint_dwm);
        if paint_dwm {
            paint(fp.hwnd, color_ref(color));
        } else {
            paint(fp.hwnd, DWMWA_COLOR_NONE);
            self.border_overlays.recolor(fp, color);
        }
    }

    pub fn has_fading_borders(&self) -> bool {
        self.borders.0.values().any(|b| b.shown != b.to)
    }

    /// Takes the borders that are on their way a step further, or `at_once` to the end.
    pub fn fade_borders(&mut self, at_once: bool) {
        let now = Instant::now();
        for (fp, border) in &mut self.borders.0 {
            if border.shown == border.to {
                continue;
            }
            let color = if at_once { border.to } else { border.at(now) };
            if border.shown != color {
                border.shown = color;
                if border.paint_dwm {
                    paint(fp.hwnd, color_ref(color));
                }
                self.border_overlays.recolor(*fp, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: Rgb = [0x47, 0x43, 0x4f];
    const LIGHT: Rgb = [0xce, 0xb8, 0xf8];
    const LASTS: Duration = Duration::from_millis(200);

    fn after(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_border_fades_and_turns_around_where_it_is() {
        let start = Instant::now();
        let mut border = Border::new(DARK, start, true);
        assert_eq!(border.at(start), DARK);
        border.turn(LIGHT, start, LASTS, true);
        let reds: Vec<_> = (0..=20)
            .map(|i| border.at(after(start, i * 10))[0])
            .collect();
        assert!(reds.is_sorted() && reds[0] == DARK[0] && reds[20] == LIGHT[0]);
        assert!(
            reds[4] > DARK[0].midpoint(LIGHT[0]),
            "fast at first: {reds:?}"
        );
        // The same wish again does not start over.
        let halfway = after(start, 50);
        border.turn(LIGHT, halfway, LASTS, true);
        assert_eq!(border.at(halfway)[0], reds[5]);
        assert_eq!(border.at(after(start, 200)), LIGHT);

        border.turn(DARK, halfway, LASTS, true);
        assert_eq!(border.at(halfway)[0], reds[5], "no jump");
        assert!(border.at(after(start, 80))[0] < reds[5]);
        assert_eq!(border.at(after(start, 250)), DARK);
    }

    #[test]
    fn the_first_color_and_those_without_a_duration_are_there_at_once() {
        let (start, mut borders) = (Instant::now(), Borders::default());
        // No window has this handle.
        let fp = HandleFingerprint { hwnd: -2, pid: 1 };
        assert_eq!(borders.turn(fp, DARK, start, LASTS, true), DARK);
        assert_eq!(borders.turn(fp, LIGHT, start, Duration::ZERO, true), LIGHT);
        assert_eq!(borders.turn(fp, DARK, start, LASTS, false), LIGHT);
        assert!(borders.0[&fp].shown != borders.0[&fp].to);
        assert!(!borders.0[&fp].paint_dwm);
        // Another window comes, and this one is gone.
        borders.turn(
            HandleFingerprint { hwnd: -3, pid: 1 },
            DARK,
            start,
            LASTS,
            true,
        );
        assert!(!borders.0.contains_key(&fp));
    }
}

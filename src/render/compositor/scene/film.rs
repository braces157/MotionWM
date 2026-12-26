//! Films the composited desktop while a deliberately slow, Electron-like window
//! is resized. The app keeps its old pixels in the top-left corner and leaves
//! the new area black until it repaints, like a Chromium swap chain does.
//!
//! The harness hands the compositor a picture of its own window after each
//! repaint, in place of Windows Graphics Capture. Some sessions may not capture.
//!
//! Set `MOTIONWM_FILM_DIR` to also write each scenario as a PPM contact sheet.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::{Easing, MotionSection};
use crate::displays::{DisplayInfo, GapConfig, inspect_displays};
use windows::Win32::Foundation::{COLORREF, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, FillRect, GetDC, HDC, ReleaseDC,
    SRCCOPY, SelectObject, SetDIBitsToDevice,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOZORDER, ShowWindow, TranslateMessage, WM_ERASEBKGND,
    WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

const BLACK: u32 = 0x000000;
const TITLE: u32 = 0x3a2f2b;
const CLOSE: u32 = 0x3c3ce0;
const SIDEBAR: u32 = 0x4a3d38;
const PAGE: u32 = 0x5c4d46;
const TEXT: u32 = 0xd8d2cc;
const STATUS: u32 = 0xc07a20;
const STATUS_H: i32 = 18;

/// The class prefix makes the compositor treat this window as Chromium. The
/// tool-window styles keep a running window manager from tiling it.
struct FakeElectron(HWND);

impl FakeElectron {
    /// Opens directly below the compositor's stage, so nothing else on the
    /// desktop ends up in the film.
    fn open(rect: Rect, stage: isize) -> Self {
        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            match m {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => {
                    let _ = unsafe { windows::Win32::Graphics::Gdi::ValidateRect(Some(h), None) };
                    LRESULT(0)
                }
                _ => unsafe { DefWindowProcW(h, m, w, l) },
            }
        }
        let class = w!("Chrome_WidgetWin_MotionWMLab");
        let hwnd = unsafe {
            let module = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: class,
                ..Default::default()
            });
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                class,
                w!("MotionWM slow app"),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                None,
                None,
                Some(module.into()),
                None,
            )
            .unwrap()
        };
        let app = Self(hwnd);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(
                hwnd,
                Some(HWND(stage as *mut _)),
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                SWP_NOACTIVATE,
            )
            .unwrap();
        }
        app.paint(rect.width, rect.height);
        app
    }

    /// Covers the desktop behind the app with the stage's own wallpaper, so only
    /// the tile can change on film.
    fn show_picture(&self, (w, h): (i32, i32), px: &[u32]) {
        unsafe {
            let dc = GetDC(Some(self.0));
            SetDIBitsToDevice(
                dc,
                0,
                0,
                w as u32,
                h as u32,
                0,
                0,
                0,
                h as u32,
                px.as_ptr().cast(),
                &bitmap_info(w, h),
                DIB_RGB_COLORS,
            );
            ReleaseDC(Some(self.0), dc);
            let _ = DwmFlush();
        }
    }

    /// The app's own pixels as the capture worker would deliver them.
    fn picture(
        &self,
        gpu: &D3d11Context,
        generation: u64,
        (w, h): (i32, i32),
    ) -> ValidatedGpuFrame {
        let px = unsafe {
            let dc = GetDC(Some(self.0));
            let px = read_pixels(dc, Rect::new(0, 0, w, h));
            ReleaseDC(Some(self.0), dc);
            px
        };
        let opaque: Vec<u32> = px.iter().map(|p| p | 0xff00_0000).collect();
        let mut frame = super::tests::make_frame(gpu, generation, WindowId(1), w as u32, h as u32);
        let _guard = gpu.lock_context();
        unsafe {
            gpu.immediate_context().UpdateSubresource(
                &frame.texture,
                0,
                None,
                opaque.as_ptr().cast(),
                w as u32 * 4,
                0,
            );
        }
        frame.frame_seq = generation;
        frame
    }

    fn fill(dc: HDC, l: i32, t: i32, r: i32, b: i32, color: u32) {
        unsafe {
            let brush = CreateSolidBrush(COLORREF(color));
            let rect = RECT {
                left: l,
                top: t,
                right: r,
                bottom: b,
            };
            FillRect(dc, &rect, brush);
            let _ = DeleteObject(brush.into());
        }
    }

    /// A layout that depends on the size, so a stale frame is recognizable.
    fn paint(&self, w: i32, h: i32) {
        unsafe {
            let dc = GetDC(Some(self.0));
            Self::fill(dc, 0, 0, w, 30, TITLE);
            Self::fill(dc, w - 34, 8, w - 18, 22, CLOSE);
            Self::fill(dc, 0, 30, 90, h - STATUS_H, SIDEBAR);
            Self::fill(dc, 90, 30, w, h - STATUS_H, PAGE);
            for (i, y) in (44..h - STATUS_H - 12).step_by(18).enumerate() {
                Self::fill(dc, 12, y, 70 - (i as i32 % 3) * 12, y + 6, TEXT);
                let line = (w - 130) * (6 + (i as i32 * 7) % 5) / 11;
                Self::fill(dc, 108, y, 108 + line, y + 6, TEXT);
            }
            Self::fill(dc, 0, h - STATUS_H, w, h, STATUS);
            ReleaseDC(Some(self.0), dc);
            let _ = DwmFlush();
        }
    }

    /// Resize now, leaving stale pixels in place and the exposed area black.
    fn resize(&self, from: Rect, to: Rect) {
        unsafe {
            SetWindowPos(
                self.0,
                None,
                to.x,
                to.y,
                to.width,
                to.height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
            let dc = GetDC(Some(self.0));
            Self::fill(dc, from.width, 0, to.width, to.height, BLACK);
            Self::fill(dc, 0, from.height, to.width, to.height, BLACK);
            ReleaseDC(Some(self.0), dc);
        }
    }
}

impl Drop for FakeElectron {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

#[derive(Clone)]
struct Shot {
    at: Instant,
    px: Vec<u32>,
}

fn read_pixels(source: HDC, area: Rect) -> Vec<u32> {
    unsafe {
        let mem = CreateCompatibleDC(Some(source));
        let info = bitmap_info(area.width, area.height);
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(mem, dib.into());
        BitBlt(
            mem,
            0,
            0,
            area.width,
            area.height,
            Some(source),
            area.x,
            area.y,
            SRCCOPY,
        )
        .unwrap();
        let len = (area.width * area.height) as usize;
        // Copied as is. A step per pixel would halve the camera's frame rate.
        let px = std::slice::from_raw_parts(bits.cast::<u32>(), len).to_vec();
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        px
    }
}

fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

struct Camera {
    stop: Arc<AtomicBool>,
    shots: Arc<Mutex<Vec<Shot>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Camera {
    fn grab_loop(area: Rect, mut each: impl FnMut(Shot) -> bool) {
        let screen = unsafe { GetDC(None) };
        while each(Shot {
            px: read_pixels(screen, area),
            at: Instant::now(),
        }) {}
        unsafe { ReleaseDC(None, screen) };
    }

    fn still(area: Rect) -> Vec<u32> {
        let mut out = Vec::new();
        Self::grab_loop(area, |shot| {
            out = shot.px;
            false
        });
        out
    }

    fn roll(area: Rect) -> Self {
        Self::roll_beside(area, Arc::default())
    }

    /// Leaves room for another reader while `busy` is set.
    fn roll_beside(area: Rect, busy: Arc<AtomicBool>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shots = Arc::new(Mutex::new(Vec::with_capacity(256)));
        let (done, out) = (Arc::clone(&stop), Arc::clone(&shots));
        let thread = std::thread::spawn(move || {
            // Screen reads take turns. Leave the compositor its own while timing it.
            Self::grab_loop(area, |shot| {
                out.lock().unwrap().push(shot);
                std::thread::sleep(Duration::from_millis(if blind() {
                    150
                } else if busy.load(Ordering::Acquire) {
                    12
                } else {
                    0
                }));
                !done.load(Ordering::Acquire)
            })
        });
        Self {
            stop,
            shots,
            thread: Some(thread),
        }
    }

    fn cut(mut self) -> Vec<Shot> {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
        std::mem::take(&mut *self.shots.lock().unwrap())
    }
}

fn close(a: u32, b: u32, tol: u32) -> bool {
    (0..3).all(|i| ((a >> (i * 8)) & 255).abs_diff((b >> (i * 8)) & 255) <= tol)
}

fn is_dark(px: u32) -> bool {
    // Pure black and the compositor's default dark backdrop.
    (0..3).all(|i| (px >> (i * 8)) & 255 <= 30)
}

#[derive(Clone, Copy)]
struct Scenario {
    name: &'static str,
    kind: TransitionKind,
    from: (i32, i32),
    to: (i32, i32),
    repaint_ms: u64,
    easing: Easing,
    open: bool,
    /// Sends the tile back to where it came from after this time.
    reverse_ms: Option<u64>,
}

#[derive(Debug)]
struct Report {
    name: &'static str,
    first_motion_ms: f64,
    worst_dark_pct: f64,
    dark_ms: f64,
    max_edge_jump_pct: f64,
    settled_ms: f64,
    /// Contrast inside the area the app has not painted, from 0 to 255.
    streak: f64,
    /// How much of a new window vanished again while it faded in, in percent.
    flicker_pct: f64,
    frames: usize,
}

const DURATION_MS: u64 = 260;
/// How long a real capture and its validation take after a paint.
const CAPTURE_MS: u64 = 20;

/// Films only a few frames, to time the launch without a camera in the way.
fn blind() -> bool {
    std::env::var_os("MOTIONWM_FILM_BLIND").is_some()
}

/// Prints compositor diagnostics and every frame's measured edge.
fn trace() -> bool {
    std::env::var_os("MOTIONWM_FILM_TRACE").is_some()
}

/// One tick of the real session. It stops calling `present_frame` after the landing.
fn advance(scene: &mut HybridCompositor, timeline: &mut MotionTimeline, now_ns: u64) {
    if timeline.is_active() {
        scene.present_frame(timeline, now_ns, None);
    } else if scene.has_post_slide_hold() {
        scene.tick_post_slide_hold(now_ns);
    }
}

struct Take {
    scenario: Scenario,
    area: Rect,
    from: Rect,
    to: Rect,
    start: Instant,
    wallpaper: Vec<u32>,
    shots: Vec<Shot>,
}

fn run(scenario: Scenario) -> Take {
    // Prefer a secondary SDR display so colors compare exactly.
    let displays = inspect_displays(GapConfig::default()).unwrap().displays;
    let mut display = displays
        .iter()
        .find(|d| !d.is_primary)
        .unwrap_or(&displays[0])
        .clone();
    let origin_px = (display.work_rect.x + 60, display.work_rect.y + 60);
    let at = |(w, h)| Rect::new(origin_px.0, origin_px.1, w, h);
    let (from, to) = (at(scenario.from), at(scenario.to));
    let area = Rect::new(
        from.x,
        from.y,
        from.width.max(to.width),
        from.height.max(to.height),
    );
    display.work_rect = area;

    let dpi = display.dpi_x;
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as u64;
    let mut scene = HybridCompositor::new(
        &[display],
        origin,
        HybridCompositorConfig {
            diagnostics: trace(),
            ..Default::default()
        },
    )
    .unwrap();
    let stage = scene.overlay_handles()[0];
    let panel = FakeElectron::open(area, stage);
    let window = WindowId(1);
    let wallpaper = bare_stage(&mut scene, &panel, area, now());
    panel.show_picture((area.width, area.height), &wallpaper);
    let app = FakeElectron::open(from, stage);
    std::thread::sleep(Duration::from_millis(150));

    let handles = HashMap::from([(window, app.0.0 as isize)]);
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: scenario.easing,
        reflow_or_swap_ms: DURATION_MS,
        move_and_follow_ms: DURATION_MS,
        open_ms: DURATION_MS,
        ..MotionSection::DEFAULT
    });

    let camera = Camera::roll(area);
    std::thread::sleep(Duration::from_millis(60));
    let start = Instant::now();
    let mut generation = 0;
    let mut place =
        |scene: &mut HybridCompositor, timeline: &mut MotionTimeline, a: Rect, b: Rect| {
            generation += 1;
            let target = [TrackTarget {
                window,
                start: if scenario.open {
                    Pose::enter_popin(b)
                } else {
                    Pose::opaque(a)
                },
                end: Pose::opaque(b),
                native_scale: !scenario.open,
            }];
            let at = now();
            scene.sync_composed(None, timeline, at);
            timeline.start_or_retarget(generation, at, scenario.kind, &target);
            assert!(scene.prepare_transition(
                timeline,
                at,
                None,
                &target,
                &handles,
                Some(window),
                scenario.kind,
                false
            ));
            let prepared = now() - at;
            app.resize(a, b);
            let resized = now() - at;
            scene.after_placement(timeline, &handles, &[], &[], |_, _, _, base| base);
            assert!(
                !timeline.is_deferred(),
                "{}: the motion had to wait",
                scenario.name
            );
            if trace() {
                let ms = |ns: u64| ns as f64 / 1e6;
                let starts = timeline
                    .resize_timing()
                    .map_or(0, |t| t.start_ns.saturating_sub(at));
                eprintln!(
                    "{}: prepared {:.1} ms, resized {:.1} ms, launched {:.1} ms, starts {:.1} ms",
                    scenario.name,
                    ms(prepared),
                    ms(resized),
                    ms(now() - at),
                    ms(starts)
                );
            }
            generation
        };
    let mut current = place(&mut scene, &mut timeline, from, to);
    let mut goal = to;
    let mut reverse_at = scenario.reverse_ms;
    let mut repaint_at = Some(scenario.repaint_ms);
    let mut deliver_at = None;

    let run_ms = (scenario.repaint_ms + 450).max(1_000);
    while start.elapsed() < Duration::from_millis(run_ms) {
        let elapsed = start.elapsed().as_millis() as u64;
        unsafe {
            let mut msg = Default::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if reverse_at.take_if(|at| elapsed >= *at).is_some() {
            current = place(&mut scene, &mut timeline, to, from);
            goal = from;
        }
        if repaint_at.take_if(|at| elapsed >= *at).is_some() {
            app.paint(goal.width, goal.height);
            deliver_at = Some(elapsed + CAPTURE_MS);
        }
        if deliver_at.take_if(|at| elapsed >= *at).is_some() && scene.is_visible() {
            let mut frame = app.picture(&scene.dev.gpu, current, (goal.width, goal.height));
            frame.capture_scale.dpi_x = dpi;
            let event = CaptureEvent::FrameReady {
                generation: current,
                window,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 1.0,
                content_hash: current,
                frame_ns: Some(now()),
                capture_startup_us: Some(0),
                saw_transient: false,
                exposed_cells: Some(64),
                readback_slot: None,
                frame_seq: current,
                frame_token: 1,
                newest_received_seq: current,
                client_paint_ms: Some(elapsed as f64),
                reason: HandoffReason::ValidatedFrame,
                is_shown: false,
            };
            scene.on_capture_event(event, Some(frame), now());
        }
        if scene.is_visible() {
            advance(&mut scene, &mut timeline, now());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let shots = camera.cut();
    assert!(
        !scene.is_visible(),
        "{}: the overlay got stuck",
        scenario.name
    );
    drop(app);
    Take {
        scenario,
        area,
        from,
        to,
        start,
        wallpaper,
        shots,
    }
}

/// The stage draws its own wallpaper behind the tiles. Photograph it with one
/// tiny resting tile so the analysis can tell wallpaper from window pixels.
fn bare_stage(
    scene: &mut HybridCompositor,
    panel: &FakeElectron,
    area: Rect,
    now_ns: u64,
) -> Vec<u32> {
    let dot = Rect::new(area.x, area.y, 4, 4);
    let app = FakeElectron::open(dot, scene.overlay_handles()[0]);
    let before = Camera::still(area);
    let id = WindowId(99);
    let target = [TrackTarget {
        window: id,
        start: Pose::opaque(dot),
        end: Pose::opaque(dot),
        native_scale: false,
    }];
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        ..MotionSection::DEFAULT
    });
    let kind = TransitionKind::ReflowOrSwap;
    timeline.start_or_retarget(1, now_ns, kind, &target);
    let handles = HashMap::from([(id, app.0.0 as isize)]);
    assert!(scene.prepare_transition(
        &mut timeline,
        now_ns,
        None,
        &target,
        &handles,
        None,
        kind,
        false
    ));
    // A desktop shell above the stage pulls it down when it shows. Everything
    // else that is filmed belongs below it.
    let stage = scene.overlay_handles()[0];
    put_below(app.0, stage);
    put_below(panel.0, stage);
    // DWM can take a while to show the stage. Wait until the picture settles.
    let shown = Instant::now();
    let mut still = Camera::still(area);
    loop {
        std::thread::sleep(Duration::from_millis(70));
        let next = Camera::still(area);
        let settled = next == still && next != before;
        still = next;
        if settled || shown.elapsed() > Duration::from_secs(2) {
            break;
        }
    }
    scene.cancel_and_hide();
    still
}

fn report(take: &Take) -> Report {
    let Take {
        scenario,
        area,
        from,
        to,
        start,
        wallpaper,
        shots,
    } = take;
    let start = *start;
    let (w, h) = (area.width as usize, area.height as usize);
    let ms = |shot: &Shot| {
        if shot.at < start {
            -(start.duration_since(shot.at).as_secs_f64() * 1e3)
        } else {
            shot.at.duration_since(start).as_secs_f64() * 1e3
        }
    };
    let width_changes = from.width != to.width;
    let outside = |px: &[u32], i: usize| close(px[i], wallpaper[i], 6);
    // The furthest tile pixel along the axis that changes. Several scan lines
    // vote, so one wallpaper pixel cannot fake an edge.
    let extent = |px: &[u32], across: bool, lines: [usize; 3]| {
        let mut found = lines.map(|line| {
            let len = if across { w } else { h };
            let at = |v: usize| if across { line * w + v } else { v * w + line };
            (0..len)
                .rev()
                .find(|&v| !outside(px, at(v)))
                .map_or(0, |v| v + 1)
        });
        found.sort_unstable();
        found[1]
    };
    let (mw, mh) = (
        from.width.min(to.width) as usize,
        from.height.min(to.height) as usize,
    );
    let rows = [mh / 4, mh / 2, mh * 3 / 4];
    let cols = [mw / 4, mw / 2, mw * 3 / 4];
    let edge = |px: &[u32]| {
        if width_changes {
            extent(px, true, rows)
        } else {
            extent(px, false, cols)
        }
    };
    let span = if width_changes {
        from.width.abs_diff(to.width)
    } else {
        from.height.abs_diff(to.height)
    }
    .max(1) as f64;

    let during: Vec<_> = shots.iter().filter(|s| ms(s) >= 0.0).collect();
    let before = shots.iter().rfind(|s| ms(s) < 0.0).unwrap_or(&shots[0]);
    let rest = edge(&before.px);
    let mut first_motion_ms = f64::NAN;
    let mut jump = 0usize;
    let (mut previous, mut worst_dark, mut dark_ms) = (rest, 0.0f64, 0.0);
    let mut last_at = 0.0;
    let last = &during.last().unwrap().px;
    let mut settled_ms = 0.0;
    let mut streak = 0.0f64;
    let mut presence = Vec::new();
    for shot in &during {
        let (t, e) = (ms(shot), edge(&shot.px));
        if scenario.open {
            presence.push(new_window_presence(
                &shot.px,
                wallpaper,
                w,
                from.width as usize,
            ));
        }
        let grows = from.width < to.width || from.height < to.height;
        if grows && !scenario.open && t < scenario.repaint_ms as f64 {
            streak = streak.max(gap_contrast(&shot.px, (w, h), (mw, mh), e, width_changes));
        }
        if first_motion_ms.is_nan() && e.abs_diff(rest) > 3 {
            first_motion_ms = t;
        }
        if trace() && (e != previous || t < 20.0) {
            eprintln!("{} {t:>6.1} ms edge {e}", scenario.name);
        }
        // A camera that skipped refreshes says nothing about the motion.
        if t - last_at < 26.0 {
            jump = jump.max(e.abs_diff(previous));
        }
        previous = e;
        // Only count unpainted pixels inside the tile, never dark wallpaper.
        let (tw, th) = (extent(&shot.px, true, rows), extent(&shot.px, false, cols));
        let dark = (0..th)
            .map(|y| {
                (0..tw)
                    .filter(|x| {
                        let i = y * w + x;
                        is_dark(shot.px[i]) && !outside(&shot.px, i)
                    })
                    .count()
            })
            .sum::<usize>();
        let pct = dark as f64 * 100.0 / (tw * th).max(1) as f64;
        worst_dark = worst_dark.max(pct);
        if pct > 1.0 {
            dark_ms += t - last_at;
        }
        last_at = t;
        let changed = shot
            .px
            .iter()
            .zip(last)
            .filter(|&(&a, &b)| !close(a, b, 8))
            .count();
        if changed * 100 > w * h {
            settled_ms = t;
        }
    }
    if let Some(dir) = std::env::var_os("MOTIONWM_FILM_DIR") {
        film(
            &std::path::Path::new(&dir).join(format!("{}.ppm", scenario.name)),
            (w, h),
            &during.iter().map(|s| (ms(s), &s.px)).collect::<Vec<_>>(),
            &[20.0, 50.0, 90.0, 140.0, 200.0, 270.0, 360.0, 700.0],
        );
    }
    Report {
        name: scenario.name,
        first_motion_ms,
        worst_dark_pct: worst_dark,
        dark_ms,
        max_edge_jump_pct: jump as f64 * 100.0 / span,
        settled_ms,
        streak,
        flicker_pct: flicker(&presence),
        frames: during.len(),
    }
}

/// How strongly a new window covers the wallpaper beyond its first size.
fn new_window_presence(px: &[u32], wallpaper: &[u32], w: usize, from: usize) -> f64 {
    let far = |i: usize| -> u32 {
        (0..3)
            .map(|c| ((px[i] >> (c * 8)) & 255).abs_diff((wallpaper[i] >> (c * 8)) & 255))
            .sum()
    };
    (0..px.len())
        .filter(|i| i % w > from + 20)
        .map(|i| f64::from(far(i)))
        .sum()
}

/// The largest drop from an earlier peak, relative to the finished window.
fn flicker(presence: &[f64]) -> f64 {
    let Some(&rest) = presence.last().filter(|&&p| p > 0.0) else {
        return 0.0;
    };
    let mut peak = 0.0f64;
    presence
        .iter()
        .map(|&p| {
            peak = peak.max(p);
            (peak - p) * 100.0 / rest
        })
        .fold(0.0, f64::max)
}

/// The largest brightness change within a text row's distance, measured across
/// the middle of the area between the old image and its pinned margin.
fn gap_contrast(
    px: &[u32],
    (w, h): (usize, usize),
    (mw, mh): (usize, usize),
    edge: usize,
    across: bool,
) -> f64 {
    const NEAR: usize = 20;
    let (rest, margin) = if across { (mw, 90) } else { (mh, 60) };
    // Skip frames where the gap is still too narrow to judge.
    if edge < rest + margin + 20 {
        return 0.0;
    }
    let mid = (rest + edge - margin) / 2;
    let line: Vec<f64> = if across {
        (38..mh.min(h).saturating_sub(48))
            .map(|y| y * w + mid)
            .collect::<Vec<_>>()
    } else {
        (108..w - 90).map(|x| mid * w + x).collect()
    }
    .into_iter()
    .map(|i| {
        (0..3)
            .map(|c| f64::from((px[i] >> (c * 8)) & 255))
            .sum::<f64>()
            / 3.0
    })
    .collect();
    line.windows(NEAR)
        .map(|near| {
            let (low, high) = near
                .iter()
                .fold((255.0f64, 0.0f64), |(l, h), &v| (l.min(v), h.max(v)));
            high - low
        })
        .fold(0.0, f64::max)
}

/// The frames on screen at the given times, left to right and top to bottom.
fn film(path: &std::path::Path, (w, h): (usize, usize), shots: &[(f64, &Vec<u32>)], at: &[f64]) {
    let (cols, gap) = (4, 8);
    let rows = at.len().div_ceil(cols);
    let (sw, sh) = (cols * (w + gap), rows * (h + gap));
    let mut sheet = vec![0xff00ffu32; sw * sh];
    for (i, at) in at.iter().enumerate() {
        let Some((_, px)) = shots.iter().rfind(|s| s.0 <= *at).or(shots.first()) else {
            continue;
        };
        let (ox, oy) = ((i % cols) * (w + gap), (i / cols) * (h + gap));
        for y in 0..h {
            sheet[(oy + y) * sw + ox..][..w].copy_from_slice(&px[y * w..][..w]);
        }
    }
    let mut out = format!("P6\n{sw} {sh}\n255\n").into_bytes();
    for px in sheet {
        out.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8]);
    }
    std::fs::write(path, out).unwrap();
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "grow_300ms",
        kind: TransitionKind::ReflowOrSwap,
        from: (380, 340),
        to: (780, 340),
        repaint_ms: 300,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "grow_stalled",
        kind: TransitionKind::ReflowOrSwap,
        from: (380, 340),
        to: (780, 340),
        repaint_ms: 600,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "grow_glide",
        kind: TransitionKind::ReflowOrSwap,
        from: (380, 340),
        to: (780, 340),
        repaint_ms: 150,
        easing: Easing::Glide,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "follow_grow",
        kind: TransitionKind::MoveAndFollow,
        from: (380, 340),
        to: (780, 340),
        repaint_ms: 250,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "grow_down",
        kind: TransitionKind::ReflowOrSwap,
        from: (620, 200),
        to: (620, 420),
        repaint_ms: 250,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "reshape",
        kind: TransitionKind::ReflowOrSwap,
        from: (380, 420),
        to: (780, 220),
        repaint_ms: 250,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "shrink",
        kind: TransitionKind::ReflowOrSwap,
        from: (780, 340),
        to: (380, 340),
        repaint_ms: 120,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: None,
    },
    Scenario {
        name: "reverse",
        kind: TransitionKind::ReflowOrSwap,
        from: (380, 340),
        to: (780, 340),
        repaint_ms: 350,
        easing: Easing::Hyprland,
        open: false,
        reverse_ms: Some(110),
    },
    Scenario {
        name: "open_slow",
        kind: TransitionKind::Open,
        from: (420, 260),
        to: (780, 340),
        repaint_ms: 300,
        easing: Easing::Hyprland,
        open: true,
        reverse_ms: None,
    },
];

/// Repaints a window right after its picture was frozen, and looks for the new
/// paint in the tile. Returns how often it showed, and the preparation times.
fn count_torn(trials: u64, resize: impl Fn(Rect) -> Rect) -> (usize, Vec<f64>) {
    let mut display = film_display();
    let area = Rect::new(display.work_rect.x + 20, display.work_rect.y + 40, 700, 700);
    display.work_rect = area;
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as u64;
    let mut scene =
        HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
    let from = Rect::new(area.x, area.y, 400, 500);
    let app = FakeElectron::open(from, scene.overlay_handles()[0]);
    let to = resize(from);
    let window = WindowId(1);
    let handles = HashMap::from([(window, app.0.0 as isize)]);
    let kind = TransitionKind::ReflowOrSwap;
    let target = [TrackTarget {
        window,
        start: Pose::opaque(from),
        end: Pose::opaque(to),
        native_scale: true,
    }];
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        ..MotionSection::DEFAULT
    });
    let (mut torn, mut took) = (0, Vec::new());
    for trial in 0..trials {
        // Start at a different point of the refresh each time.
        std::thread::sleep(Duration::from_micros(30_000 + trial * 2_300 % 16_667));
        let at = now();
        timeline.start_or_retarget(trial + 1, at, kind, &target);
        assert!(scene.prepare_transition(
            &mut timeline,
            at,
            None,
            &target,
            &handles,
            None,
            kind,
            false
        ));
        took.push((now() - at) as f64 / 1e6);
        unsafe {
            let dc = GetDC(Some(app.0));
            FakeElectron::fill(dc, 0, 0, from.width, from.height, 0xff00ff);
            ReleaseDC(Some(app.0), dc);
        }
        std::thread::sleep(Duration::from_millis(60));
        let tile = Camera::still(from);
        torn += usize::from(tile.iter().filter(|&&p| close(p, 0xff00ff, 8)).count() > 40);
        scene.cancel_and_hide();
        timeline.cancel();
        app.paint(from.width, from.height);
    }
    took.sort_by(f64::total_cmp);
    (torn, took)
}

#[test]
#[ignore = "shows a small window on a Windows 11 x64 desktop for about ten seconds"]
fn a_frozen_picture_never_shows_a_later_frame() {
    for (name, w, h) in [
        ("reshape", 650, 300),
        ("grow", 650, 500),
        ("shrink", 250, 500),
    ] {
        let (torn, took) = count_torn(40, |r| Rect::new(r.x, r.y, w, h));
        println!(
            "{name}: torn {torn} of {}, prepared in {:.1} / {:.1} / {:.1} ms",
            took.len(),
            took[0],
            took[took.len() / 2],
            took[took.len() - 1]
        );
        assert_eq!(torn, 0, "{name}");
    }
}

/// Moves one of two windows to an empty workspace, where it ends `room` pixels from the left
/// edge. The other one is hidden at once. Returns how red its left edge is on screen, and when
/// that changes.
fn film_left_behind(name: &str, room: i32) -> Vec<(f64, u32)> {
    const AREA_W: i32 = 780;
    const AREA_H: i32 = 340;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let mut display = film_display();
    let area = Rect::new(
        display.work_rect.x + 20,
        display.work_rect.y + 40,
        AREA_W,
        AREA_H,
    );
    display.work_rect = area;
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as u64;
    let mut scene =
        HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
    let stage = scene.overlay_handles()[0];
    let half = (AREA_W - 20) / 2;
    let left = Rect::new(area.x, area.y, half, 340);
    let right = Rect::new(area.x + half + 20, area.y, half, 340);
    let full = Rect::new(area.x + room, area.y, AREA_W - room, 340);
    let (stays, moves) = (
        FakeElectron::open(left, stage),
        FakeElectron::open(right, stage),
    );
    stays.show_picture((half, 340), &vec![0x00c0_4040; (half * 340) as usize]);
    std::thread::sleep(Duration::from_millis(200));
    let (a, b) = (WindowId(1), WindowId(2));
    let handles = HashMap::from([(a, stays.0.0 as isize), (b, moves.0.0 as isize)]);
    let kind = TransitionKind::MoveAndFollow;
    let track = |window, from, to, alpha| TrackTarget {
        window,
        start: Pose::opaque(from),
        end: Pose::new(to, alpha),
        native_scale: alpha == 255,
    };
    let targets = [track(a, left, left, 0), track(b, right, full, 255)];
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        ..MotionSection::DEFAULT
    });
    let camera = Camera::roll(area);
    std::thread::sleep(Duration::from_millis(80));
    let start = Instant::now();
    timeline.start_or_retarget(1, now(), kind, &targets);
    assert!(scene.prepare_transition(
        &mut timeline,
        now(),
        None,
        &targets,
        &handles,
        Some(b),
        kind,
        false
    ));
    let on = 1i32;
    unsafe {
        DwmSetWindowAttribute(stays.0, DWMWA_CLOAK, (&raw const on).cast(), 4).unwrap();
    }
    moves.resize(right, full);
    moves.paint(full.width, full.height);
    let _ = scene.after_placement(&mut timeline, &handles, &[a], &[], |_, _, _, base| base);
    while start.elapsed() < Duration::from_millis(700) {
        advance(&mut scene, &mut timeline, now());
        std::thread::sleep(Duration::from_millis(2));
    }
    scene.cancel_and_hide();
    let shots = camera.cut();
    // A point of the hidden window that the moving one reaches last.
    let at = (300 * AREA_W + 6) as usize;
    let red = |s: &Shot| (s.px[at] >> 16) & 255;
    let ms = |s: &Shot| s.at.duration_since(start).as_secs_f64() * 1e3;
    let during: Vec<_> = shots.iter().filter(|s| s.at >= start).collect();
    let mut levels: Vec<(f64, u32)> = Vec::new();
    for s in &during {
        if levels.last().is_none_or(|l| l.1 != red(s)) {
            levels.push((ms(s), red(s)));
        }
    }
    println!("red over time: {levels:.0?}");
    if let Some(dir) = std::env::var_os("MOTIONWM_FILM_DIR") {
        film(
            &std::path::Path::new(&dir).join(format!("{name}.ppm")),
            (AREA_W as usize, AREA_H as usize),
            &during.iter().map(|s| (ms(s), &s.px)).collect::<Vec<_>>(),
            &[20.0, 60.0, 90.0, 120.0, 150.0, 180.0, 240.0, 650.0],
        );
    }
    levels
}

#[test]
#[ignore = "films two small windows on a Windows 11 x64 desktop for about a second"]
fn a_window_left_behind_fades_out() {
    let levels = film_left_behind("fades", 20);
    let between = levels.iter().filter(|l| (40..185).contains(&l.1)).count();
    assert!(between >= 2, "the window vanished at once");
}

#[test]
#[ignore = "films two small windows on a Windows 11 x64 desktop for about a second"]
fn a_window_left_behind_stays_until_the_app_has_grown_over_it() {
    let levels = film_left_behind("covered", 0);
    let covered = levels.iter().position(|l| l.1 < 70).unwrap();
    let (before, after) = levels.split_at(covered);
    // The edge of the app can lie on that point for a frame.
    let between = before.iter().filter(|l| l.1 <= 185).count();
    assert!(between <= 1, "something else shows");
    assert!(after.iter().all(|l| l.1 < 70), "the window came back");
    assert!(after[0].0 > 100.0, "the window vanished at once");
}

/// Left half: a window that stays behind. Right half: the app that takes the user to
/// the next workspace, where a window has the whole display and makes room.
#[test]
#[ignore = "films small nonactivating windows on a Windows 11 x64 desktop for about two seconds"]
fn both_workspaces_slide_and_the_app_stays_on_top() {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    const GAP: i32 = 20;
    // The colors of the camera and of GDI have opposite byte orders.
    const BAR: u32 = STATUS.swap_bytes() >> 8;
    let mut display = film_display();
    let (w, h) = (780, 340);
    let area = Rect::new(display.work_rect.x + 60, display.work_rect.y + 60, w, h);
    display.work_rect = area;
    let dpi = display.dpi_x;
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as u64;
    let mut scene =
        HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
    let stage = scene.overlay_handles()[0];
    let half = (w - GAP) / 2;
    let left = Rect::new(area.x, area.y, half, h);
    let right = Rect::new(area.x + half + GAP, area.y, half, h);
    let panel = FakeElectron::open(area, stage);
    let wallpaper = bare_stage(&mut scene, &panel, area, now());
    panel.show_picture((w, h), &wallpaper);
    let lives_there = FakeElectron::open(area, stage);
    // The pictures the pool has from when the user last saw this window.
    let title = query_window_title_hash(lives_there.0.0 as isize);
    let known = std::env::var_os("MOTIONWM_FILM_KNOWN").is_some();
    let sizes = if known {
        vec![(w, h), (half, h)]
    } else {
        vec![(w, h)]
    };
    for (pw, ph) in sizes {
        lives_there.paint(pw, ph);
        let frame = lives_there.picture(&scene.dev.gpu, 0, (pw, ph));
        let scale = scene.stages[0].scale;
        let rect = Rect::new(area.x, area.y, pw, ph);
        scene
            .pool
            .upload_validated(
                &scene.dev.gpu,
                &scene.dev.dcomp,
                WindowId(3),
                lives_there.0.0 as isize,
                std::process::id(),
                0,
                scale,
                rect,
                rect,
                &frame.texture,
                pw as u32,
                ph as u32,
                1,
                0,
                None,
                None,
                None,
                None,
                1,
                title,
            )
            .unwrap();
    }
    lives_there.paint(w, h);
    let cloak = |app: &FakeElectron, on: i32| unsafe {
        DwmSetWindowAttribute(app.0, DWMWA_CLOAK, (&raw const on).cast(), 4).unwrap();
    };
    cloak(&lives_there, 1);
    let stays = FakeElectron::open(left, stage);
    let moves = FakeElectron::open(right, stage);
    std::thread::sleep(Duration::from_millis(200));

    let (a, b, c) = (WindowId(1), WindowId(2), WindowId(3));
    let handles = HashMap::from([
        (a, stays.0.0 as isize),
        (b, moves.0.0 as isize),
        (c, lives_there.0.0 as isize),
    ]);
    let kind = TransitionKind::MoveAndFollow;
    let slide = |window, from: Rect, to: Rect, (before, after)| TrackTarget {
        window,
        start: Pose::opaque(from).shifted(before, 0),
        end: Pose::opaque(to).shifted(after, 0),
        native_scale: false,
    };
    let targets = [
        slide(a, left, left, (0, -w)),
        slide(c, area, left, (w, 0)),
        TrackTarget {
            native_scale: true,
            ..slide(b, right, right, (0, 0))
        },
    ];
    let mut timeline = MotionTimeline::with_capacity(3);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Hyprland,
        move_and_follow_ms: 145,
        ..MotionSection::DEFAULT
    });
    let camera = Camera::roll(area);
    std::thread::sleep(Duration::from_millis(80));
    let start = Instant::now();
    timeline.start_or_retarget(1, now(), kind, &targets);
    timeline.set_home(area);
    assert!(scene.prepare_transition(
        &mut timeline,
        now(),
        None,
        &targets,
        &handles,
        Some(b),
        kind,
        false
    ));
    // The order of `Controller::apply_placement`.
    lives_there.resize(area, left);
    cloak(&lives_there, 0);
    cloak(&stays, 1);
    let watched = scene.after_placement(&mut timeline, &handles, &[a], &[], |_, _, _, base| base);
    assert!(!timeline.is_deferred());
    assert!(
        watched.iter().all(|t| t.window == c),
        "only c is seen again"
    );
    let mut paint_at = Some(Duration::from_millis(110));
    while start.elapsed() < Duration::from_millis(900) {
        if paint_at.take_if(|at| start.elapsed() >= *at).is_some() {
            lives_there.paint(half, h);
            let mut frame = lives_there.picture(&scene.dev.gpu, 1, (half, h));
            frame.capture_scale.dpi_x = dpi;
            let event = CaptureEvent::FrameReady {
                generation: 1,
                window: c,
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 1.0,
                content_hash: 1,
                frame_ns: Some(now()),
                capture_startup_us: Some(0),
                saw_transient: false,
                exposed_cells: Some(64),
                readback_slot: None,
                frame_seq: 1,
                frame_token: 1,
                newest_received_seq: 1,
                client_paint_ms: Some(110.0),
                reason: HandoffReason::ValidatedFrame,
                is_shown: false,
            };
            scene.on_capture_event(event, Some(frame), now());
        }
        if scene.is_visible() {
            advance(&mut scene, &mut timeline, now());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let shots = camera.cut();
    assert!(!scene.is_visible(), "the overlay got stuck");

    let ms = |s: &Shot| s.at.duration_since(start).as_secs_f64() * 1e3;
    let during: Vec<_> = shots.iter().filter(|s| s.at >= start).collect();
    // The status bar has one color from edge to edge. Its ends are the window's ends.
    let row = ((h - STATUS_H / 2) * w) as usize;
    let bar = |s: &Shot| {
        let line = &s.px[row..row + half as usize];
        line.iter().filter(|&&px| close(px, BAR, 6)).count()
    };
    let gap_at = |s: &Shot| {
        let line = &s.px[row..row + half as usize];
        line.iter().position(|&px| !close(px, BAR, 6))
    };
    let mut steps: Vec<(f64, usize, Option<usize>)> = Vec::new();
    let mut dark = 0.0f64;
    for s in &during {
        let step = (ms(s), bar(s), gap_at(s));
        if steps.last().is_none_or(|l| (l.1, l.2) != (step.1, step.2)) {
            steps.push(step);
        }
        let black =
            s.px.iter()
                .zip(&wallpaper)
                .filter(|&(&px, &behind)| is_dark(px) && !is_dark(behind))
                .count();
        dark = dark.max(black as f64 * 100.0 / s.px.len() as f64);
    }
    println!("left half, covered pixels and first gap over time: {steps:.0?}");
    println!("at most {dark:.1}% dark, {} shots", during.len());
    if let Some(dir) = std::env::var_os("MOTIONWM_FILM_DIR") {
        film(
            &std::path::Path::new(&dir).join("both_slide.ppm"),
            (w as usize, h as usize),
            &during.iter().map(|s| (ms(s), &s.px)).collect::<Vec<_>>(),
            &[
                20.0, 50.0, 65.0, 80.0, 95.0, 110.0, 125.0, 140.0, 160.0, 180.0, 220.0, 700.0,
            ],
        );
    }
    let last = steps.last().unwrap();
    assert_eq!(last.2, None, "the window that lives there fills its half");
    assert!(steps.len() >= 4, "the workspaces did not slide");
    assert!(dark < 1.0, "{dark:.0}% was black");
}

/// The overlay takes the wallpaper from Explorer's window, and there is a new one after
/// Explorer has started again.
#[test]
#[ignore = "films small nonactivating windows on a Windows 11 x64 desktop for about a second"]
fn a_new_explorer_draws_the_same_wallpaper_behind_the_tiles() {
    let mut display = film_display();
    let area = Rect::new(display.work_rect.x + 60, display.work_rect.y + 60, 780, 340);
    display.work_rect = area;
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as u64;
    let mut scene =
        HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
    let panel = FakeElectron::open(area, scene.overlay_handles()[0]);
    let first = bare_stage(&mut scene, &panel, area, now());
    let source = scene.stages[0].wallpaper.as_ref().unwrap().source;
    for _ in 0..2 {
        scene.stages[0].wallpaper.as_mut().unwrap().source.0 += 8;
        let next = bare_stage(&mut scene, &panel, area, now());
        let same = next.iter().zip(&first).filter(|(a, b)| a == b).count();
        assert_eq!(same, first.len(), "some of the wallpaper has changed");
        assert_eq!(scene.stages[0].wallpaper.as_ref().unwrap().source, source);
    }
}

/// Two apps share the display. The left one paints at once and changes again while the
/// right one still works, so the overlay has to stay and must not freeze the left one.
#[test]
#[ignore = "films small nonactivating windows on a Windows 11 x64 desktop for about two seconds"]
fn a_quick_app_stays_live_while_its_slow_neighbor_paints() {
    const NEWS: u32 = 0x00c0_40e0;
    let mut display = film_display();
    let (w, h) = (780, 340);
    let area = Rect::new(display.work_rect.x + 60, display.work_rect.y + 60, w, h);
    display.work_rect = area;
    let dpi = display.dpi_x;
    let origin = Instant::now();
    let now = || origin.elapsed().as_nanos() as u64;
    let mut scene =
        HybridCompositor::new(&[display], origin, HybridCompositorConfig::default()).unwrap();
    let stage = scene.overlay_handles()[0];
    let panel = FakeElectron::open(area, stage);
    let wallpaper = bare_stage(&mut scene, &panel, area, now());
    panel.show_picture((w, h), &wallpaper);
    let tile = |x, width| Rect::new(area.x + x, area.y, width, h);
    let moves = [
        (tile(0, 500), tile(0, 380)),
        (tile(520, 260), tile(400, 380)),
    ];
    let apps = moves.map(|(from, _)| FakeElectron::open(from, stage));
    std::thread::sleep(Duration::from_millis(200));
    let ids = [WindowId(1), WindowId(2)];
    let handles = HashMap::from([0, 1].map(|i| (ids[i], apps[i].0.0 as isize)));
    let targets = [0, 1].map(|i| TrackTarget {
        window: ids[i],
        start: Pose::opaque(moves[i].0),
        end: Pose::opaque(moves[i].1),
        native_scale: true,
    });
    let mut timeline = MotionTimeline::with_capacity(2);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Hyprland,
        reflow_or_swap_ms: 180,
        ..MotionSection::DEFAULT
    });
    let kind = TransitionKind::ReflowOrSwap;
    let camera = Camera::roll(area);
    std::thread::sleep(Duration::from_millis(80));
    let start = Instant::now();
    timeline.start_or_retarget(1, now(), kind, &targets);
    assert!(scene.prepare_transition(
        &mut timeline,
        now(),
        None,
        &targets,
        &handles,
        None,
        kind,
        false
    ));
    for i in [0, 1] {
        apps[i].resize(moves[i].0, moves[i].1);
    }
    let watched = scene.after_placement(&mut timeline, &handles, &[], &[], |_, _, _, base| base);
    assert_eq!(watched.len(), 2, "a shrinking app is watched too");
    let mut paints = vec![(40, 0), (650, 1)];
    // The left tile has landed and shows its window, even if the start took long.
    let mut news = Some(Duration::from_millis(420));
    while start.elapsed() < Duration::from_millis(1100) {
        paints.retain(|&(ms, i)| {
            if start.elapsed() < Duration::from_millis(ms) {
                return true;
            }
            apps[i].paint(380, h);
            let mut frame = apps[i].picture(&scene.dev.gpu, 1, (380, h));
            frame.window = ids[i];
            frame.capture_scale.dpi_x = dpi;
            let event = CaptureEvent::FrameReady {
                generation: 1,
                window: ids[i],
                monitor_id: 0,
                dominant_bg_bgra: None,
                edge_bands: None,
                interior_edge_density: 1.0,
                content_hash: ms,
                frame_ns: Some(now()),
                capture_startup_us: Some(0),
                saw_transient: false,
                exposed_cells: Some(64),
                readback_slot: None,
                frame_seq: 1,
                frame_token: 1,
                newest_received_seq: 1,
                client_paint_ms: Some(ms as f64),
                reason: HandoffReason::ValidatedFrame,
                is_shown: false,
            };
            scene.on_capture_event(event, Some(frame), now());
            false
        });
        if news.take_if(|at| start.elapsed() >= *at).is_some() {
            assert!(scene.is_visible(), "the slow neighbor holds the overlay");
            unsafe {
                let dc = GetDC(Some(apps[0].0));
                FakeElectron::fill(dc, 100, 100, 300, 200, NEWS);
                ReleaseDC(Some(apps[0].0), dc);
            }
        }
        if scene.is_visible() {
            advance(&mut scene, &mut timeline, now());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let shots = camera.cut();
    assert!(!scene.is_visible(), "the overlay got stuck");
    let ms = |s: &Shot| s.at.duration_since(start).as_secs_f64() * 1e3;
    let during: Vec<_> = shots.iter().filter(|s| s.at >= start).collect();
    if let Some(dir) = std::env::var_os("MOTIONWM_FILM_DIR") {
        film(
            &std::path::Path::new(&dir).join("neighbors.ppm"),
            (w as usize, h as usize),
            &during.iter().map(|s| (ms(s), &s.px)).collect::<Vec<_>>(),
            &[40.0, 80.0, 120.0, 180.0, 300.0, 670.0, 710.0, 900.0],
        );
    }
    let spot = (150 * w + 200) as usize;
    let seen = during
        .iter()
        .find(|s| close(s.px[spot], NEWS.swap_bytes() >> 8, 12))
        .map(|s| ms(s));
    println!("the change of the quick app at 420 ms shows after {seen:.0?} ms");
    assert!(seen.is_some_and(|at| at < 550.0), "the tile was frozen");
    // Neither app may vanish for a frame once both have landed.
    let bare = |s: &Shot, x: i32| {
        (60..280).step_by(20).all(|y| {
            let at = (y * w + x) as usize;
            close(s.px[at], wallpaper[at], 4)
        })
    };
    let gone = during
        .iter()
        .filter(|s| ms(s) > 250.0 && (bare(s, 40) || bare(s, 440)))
        .count();
    assert_eq!(gone, 0, "the wallpaper flashed");
}

#[test]
#[ignore = "films a small nonactivating window on a Windows 11 x64 desktop for about fifteen seconds"]
fn film_slow_apps_moving_at_once_without_black_bars_or_snaps() {
    let only = std::env::var("MOTIONWM_FILM_ONLY").ok();
    let takes: Vec<_> = SCENARIOS
        .iter()
        .filter(|s| only.as_deref().is_none_or(|o| s.name.contains(o)))
        .map(|&s| run(s))
        .collect();
    // Filming has to be sequential. The pixel analysis does not.
    let reports: Vec<_> = std::thread::scope(|scope| {
        let jobs: Vec<_> = takes.iter().map(|t| scope.spawn(|| report(t))).collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    });
    println!(
        "{:<14}{:>13}{:>12}{:>10}{:>12}{:>12}{:>8}{:>9}{:>8}",
        "scenario",
        "first_motion",
        "worst_dark",
        "dark_ms",
        "max_jump",
        "settled",
        "streak",
        "flicker",
        "frames"
    );
    for r in &reports {
        println!(
            "{:<14}{:>11.0}ms{:>11.1}%{:>8.0}ms{:>11.0}%{:>10.0}ms{:>8.0}{:>8.0}%{:>8}",
            r.name,
            r.first_motion_ms,
            r.worst_dark_pct,
            r.dark_ms,
            r.max_edge_jump_pct,
            r.settled_ms,
            r.streak,
            r.flicker_pct,
            r.frames
        );
    }
    if blind() {
        return;
    }
    for (r, take) in reports.iter().zip(&takes) {
        assert!(
            r.first_motion_ms < 180.0,
            "{}: the tile waited {:.0} ms before it moved",
            r.name,
            r.first_motion_ms
        );
        assert!(
            r.worst_dark_pct < 1.0,
            "{}: {:.0}% of the tile was black",
            r.name,
            r.worst_dark_pct
        );
        assert!(
            r.streak < 25.0,
            "{}: text continued into the unpainted area (contrast {:.0})",
            r.name,
            r.streak
        );
        assert!(
            r.flicker_pct < 30.0,
            "{}: {:.0}% of the new window flashed before it faded in",
            r.name,
            r.flicker_pct
        );
        // A new window fades in, so its edge has no position to track.
        assert!(
            take.scenario.open || r.max_edge_jump_pct < 60.0,
            "{}: the edge jumped {:.0}% of the way in one frame",
            r.name,
            r.max_edge_jump_pct
        );
    }
}

fn put_below(hwnd: HWND, stage: isize) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND(stage as *mut _)),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
}

fn film_display() -> DisplayInfo {
    let displays = inspect_displays(GapConfig::default()).unwrap().displays;
    displays
        .iter()
        .find(|d| !d.is_primary)
        .unwrap_or(&displays[0])
        .clone()
}

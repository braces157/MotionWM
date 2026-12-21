#![cfg(windows)]

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use motionwm::config::{Easing, MotionSection};
use motionwm::displays::{GapConfig, inspect_displays};
use motionwm::lab::DisposableSurface;
use motionwm::layout::{Rect, WindowId};
use motionwm::render::compositor::capture::{CaptureEvent, HybridCaptureManager};
use motionwm::render::compositor::scene::HybridCompositor;
use motionwm::timeline::{MotionTimeline, Pose, TrackTarget, TransitionKind};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    DC_BRUSH, FillRect, GetDC, GetPixel, GetStockObject, HBRUSH, ReleaseDC, SetDCBrushColor,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongW, SetWindowPos,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

// Saturated channels keep the stripe markers identifiable when an HDR
// desktop maps an SDR compositor surface to a brighter white level.
const GREEN: u32 = 0x00ff00;
const CYAN: u32 = 0xffff00;

fn paint(hwnd: HWND, rect: Rect, painted_width: i32) {
    unsafe {
        let dc = GetDC(Some(hwnd));
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        for left in (0..rect.width).step_by(12) {
            let color = if left >= painted_width {
                0
            } else if left % 24 == 0 {
                GREEN
            } else {
                CYAN
            };
            SetDCBrushColor(dc, COLORREF(color));
            let strip = RECT {
                left,
                top: 0,
                right: left + 12,
                bottom: rect.height,
            };
            assert_ne!(FillRect(dc, &strip, brush), 0);
        }
        ReleaseDC(Some(hwnd), dc);
        DwmFlush().unwrap();
    }
}

#[test]
#[ignore = "displays a small nonactivating test window on a Windows 11 x64 build 26300 desktop"]
fn cold_move_and_follow_waits_for_real_pixels() {
    check_cold_resize(TransitionKind::MoveAndFollow, false);
}

#[test]
#[ignore = "displays a small nonactivating test window on a Windows 11 x64 desktop"]
fn cold_reshape_never_exposes_the_unpainted_right_side() {
    check_cold_resize(TransitionKind::ReflowOrSwap, false);
}

#[test]
#[ignore = "uses a small nonactivating window and compositor on a Windows desktop"]
fn workspace_switch_interrupts_pending_growth_without_inheriting_its_timeout() {
    check_cold_resize(TransitionKind::MoveAndFollow, true);
}

fn check_cold_resize(kind: TransitionKind, interrupt: bool) {
    let reshape = kind == TransitionKind::ReflowOrSwap;
    let mut display = inspect_displays(GapConfig::default())
        .unwrap()
        .displays
        .into_iter()
        .find(|display| display.is_primary)
        .unwrap();
    let full = Rect::new(display.work_rect.x + 72, display.work_rect.y + 72, 720, 216);
    let split = Rect::new(full.x, full.y, 350, if reshape { 360 } else { full.height });
    display.work_rect = Rect::new(full.x, full.y, full.width, split.height);
    let origin = Instant::now();
    let mut scene = match HybridCompositor::new(&[display], origin, Default::default()) {
        Ok(scene) => scene,
        Err(err) => {
            eprintln!("skipping cold_resize desktop test (HybridCompositor unavailable: {err})");
            return;
        }
    };
    let source = DisposableSurface::create(split, true).unwrap();
    let hwnd = HWND(source.raw_handle() as *mut _);
    unsafe {
        SetWindowLongW(
            hwnd,
            GWL_EXSTYLE,
            (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 as i32,
        )
    };
    source.show_no_activate();
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_NOTOPMOST),
            split.x,
            split.y,
            split.width,
            split.height,
            SWP_NOACTIVATE,
        )
        .unwrap()
    };
    paint(hwnd, split, split.width);
    let (sender, receiver) = mpsc::channel();
    let capture = HybridCaptureManager::spawn(
        origin,
        Some(scene.gpu_context()),
        Default::default(),
        move |event| {
            let _ = sender.send(event);
        },
    );
    let window = WindowId(1);
    std::thread::sleep(Duration::from_millis(600));
    let handles = HashMap::from([(window, source.raw_handle())]);
    let targets = [TrackTarget {
        window,
        start: Pose::opaque(split),
        end: Pose::opaque(full),
        native_scale: true,
    }];
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        move_and_follow_ms: 180,
        reflow_or_swap_ms: 180,
        ..MotionSection::DEFAULT
    });
    let now = || origin.elapsed().as_nanos() as u64;
    assert_eq!(scene.pool_stats().active_entries, 0);
    timeline.start_or_retarget(1, now(), kind, &targets);
    assert!(scene.prepare_transition(
        &mut timeline,
        now(),
        None,
        &targets,
        &handles,
        Some(window),
        kind,
        false
    ));
    let stats = scene.pool_stats();
    assert_eq!(stats.hits, 0);
    assert!(stats.misses > 0);
    eprintln!(
        "process={} cache_entries={} hits={} misses={}",
        std::process::id(),
        stats.active_entries,
        stats.hits,
        stats.misses
    );
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            full.x,
            full.y,
            full.width,
            full.height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
        .unwrap();
    }
    paint(hwnd, full, split.width);
    let probes = scene.after_placement(&mut timeline, &handles, &[], |_, _, _, base| base);
    assert_eq!(probes.len(), 1);
    if interrupt {
        assert!(scene.has_pending_launch());
        let mut slide = MotionTimeline::with_capacity(1);
        slide.set_motion(MotionSection {
            compositor_slides: true,
            workspace_switch_ms: 195,
            ..MotionSection::DEFAULT
        });
        let start = now();
        let kind = TransitionKind::WorkspaceSwitch;
        let outgoing = [TrackTarget {
            window,
            start: Pose::opaque(full),
            end: Pose::opaque(Rect::new(
                full.x - full.width,
                full.y,
                full.width,
                full.height,
            )),
            native_scale: false,
        }];
        slide.start_or_retarget(2, start, kind, &outgoing);
        assert!(scene.prepare_transition(
            &mut slide,
            start,
            Some(full),
            &outgoing,
            &handles,
            None,
            kind,
            false
        ));
        scene.present_frame(&mut slide, start + 220_000_000, Some(full));
        assert!(!slide.is_active());
        assert!(!scene.has_pending_launch());
        assert!(
            !scene.is_visible(),
            "a cancelled resize kept the workspace overlay visible"
        );
        assert_eq!(scene.diagnostics_summary().timeout_handoffs, 0);
        source.hide();
        return;
    }
    let start = Instant::now();
    capture.track(1, probes);
    let mut painted_full_ns: Option<u64> = None;
    let mut captured = false;
    let mut samples = Vec::new();
    let mut next_sample = Duration::from_millis(20);
    while start.elapsed() < Duration::from_millis(850) && scene.is_visible() {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, PM_REMOVE, PeekMessageW, TranslateMessage,
            };
            let mut msg = Default::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if start.elapsed() >= Duration::from_millis(245) && painted_full_ns.is_none() {
            let before_paint = now();
            paint(hwnd, full, full.width);
            painted_full_ns = Some(before_paint);
        }
        if !captured {
            unsafe {
                let dc = GetDC(Some(hwnd));
                windows::Win32::Graphics::Gdi::SetPixel(
                    dc,
                    8,
                    8,
                    COLORREF(start.elapsed().as_millis() as u32),
                );
                ReleaseDC(Some(hwnd), dc);
            }
        }
        for event in receiver.try_iter() {
            let (frame, event_frame_ns) = match event {
                CaptureEvent::FrameReady {
                    frame_token,
                    frame_ns,
                    ..
                }
                | CaptureEvent::ProvisionalFrame {
                    frame_token,
                    frame_ns,
                    ..
                } => (capture.take_validated_frame(frame_token), frame_ns),
                _ => (None, None),
            };
            if frame.is_some() && !captured {
                eprintln!("received pixels after {:?}", start.elapsed());
                let full_ns = painted_full_ns.expect("accepted a partially painted destination");
                assert!(
                    event_frame_ns.is_some_and(|captured_ns| captured_ns >= full_ns),
                    "launched with a frame captured before full repaint: captured={event_frame_ns:?} full_ns={full_ns}"
                );
                captured = true;
            }
            scene.on_capture_event(event, frame, now());
            scene.try_launch_pending(&mut timeline, now());
        }
        scene.present_frame(&mut timeline, now(), None);
        std::thread::sleep(Duration::from_millis(1));
        if start.elapsed() < next_sample {
            continue;
        }
        next_sample = start.elapsed() + Duration::from_millis(20);
        unsafe {
            let dc = GetDC(None);
            let sample = |offset| GetPixel(dc, full.x + offset, full.y + 90).0;
            samples.push((
                start.elapsed().as_millis(),
                sample(split.width - 4),
                sample(402),
                sample(684),
            ));
            ReleaseDC(None, dc);
        }
    }
    let retired = !scene.is_visible();
    assert_eq!(scene.pool_stats().hits, 0);
    scene.cancel_and_hide();
    source.hide();
    assert!(
        captured && retired,
        "captured={captured} retired={retired} sessions={}",
        capture.active_session_count()
    );
    let dark = samples
        .iter()
        .filter(|(_, edge, middle, right)| {
            [*edge, *middle, *right]
                .iter()
                .any(|&px| px == 0x18161c || px == 0x000000)
        })
        .count();
    assert_eq!(
        dark, 0,
        "the growing clip exposed the default dark backdrop or unpainted black fill"
    );
    eprintln!("samples={} dark={dark}", samples.len());
    let painted = |color| matches!(color, GREEN | CYAN);
    assert!(samples.iter().any(|&(ms, edge, middle, right)| ms < 245
        && painted(edge)
        && !painted(middle)
        && !painted(right)));
    let intermediate_width = samples
        .iter()
        .any(|&(_, _, middle, right)| painted(middle) && !painted(right));
    assert!(
        intermediate_width,
        "expected visible growth after paint, got a jump for {kind:?}: {samples:?}"
    );
    assert!(samples.iter().any(|&(_, _, _, right)| painted(right)));
}

#[test]
#[ignore = "displays a small nonactivating test window on a Windows 11 x64 desktop"]
fn warm_wgc_session_retargets_after_cache_warm_with_zero_startup() {
    let mut display = inspect_displays(GapConfig::default())
        .unwrap()
        .displays
        .into_iter()
        .find(|display| display.is_primary)
        .unwrap();
    let full = Rect::new(display.work_rect.x + 72, display.work_rect.y + 72, 720, 216);
    let split = Rect::new(full.x, full.y, 350, full.height);
    display.work_rect = full;
    let origin = Instant::now();
    let mut scene = match HybridCompositor::new(&[display], origin, Default::default()) {
        Ok(scene) => scene,
        Err(err) => {
            eprintln!("skipping warm_wgc_retarget test (HybridCompositor unavailable: {err})");
            return;
        }
    };
    let source = DisposableSurface::create(split, true).unwrap();
    let hwnd = HWND(source.raw_handle() as *mut _);
    unsafe {
        SetWindowLongW(
            hwnd,
            GWL_EXSTYLE,
            (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 as i32,
        )
    };
    source.show_no_activate();
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_NOTOPMOST),
            split.x,
            split.y,
            split.width,
            split.height,
            SWP_NOACTIVATE,
        )
        .unwrap()
    };
    paint(hwnd, split, split.width);
    let (sender, receiver) = mpsc::channel();
    let capture = HybridCaptureManager::spawn(
        origin,
        Some(scene.gpu_context()),
        Default::default(),
        move |event| {
            let _ = sender.send(event);
        },
    );
    let window = WindowId(1);
    std::thread::sleep(Duration::from_millis(250));
    let now = || origin.elapsed().as_nanos() as u64;

    // 1. Idle cache warm should capture a snapshot AND park the WGC session warm.
    let warm_targets =
        scene.build_warm_cache_targets(&[(window, source.raw_handle(), split)], now());
    assert_eq!(warm_targets.len(), 1);
    capture.warm_cache(warm_targets);
    let warm_t0 = Instant::now();
    let mut got_warm_snapshot = false;
    while warm_t0.elapsed() < Duration::from_millis(800) && !got_warm_snapshot {
        // A late presentation tick must not cancel a resting snapshot.
        capture.finish();
        for event in receiver.try_iter() {
            let frame = match event {
                CaptureEvent::CacheSnapshotReady { frame_token, .. } => {
                    got_warm_snapshot = true;
                    capture.take_validated_frame(frame_token)
                }
                _ => None,
            };
            scene.on_capture_event(event, frame, now());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        got_warm_snapshot,
        "idle warm_cache failed to deliver CacheSnapshotReady"
    );
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        capture.active_session_count(),
        1,
        "cache_only WGC session must park in WarmPool after completing"
    );

    // 2. User edits content (cold destination) and fast app paints full size immediately.
    scene.invalidate_user_content(window);
    let handles = HashMap::from([(window, source.raw_handle())]);
    let targets = [TrackTarget {
        window,
        start: Pose::opaque(split),
        end: Pose::opaque(full),
        native_scale: true,
    }];
    let mut timeline = MotionTimeline::with_capacity(1);
    timeline.set_motion(MotionSection {
        compositor_slides: true,
        window_easing: Easing::Glide,
        move_and_follow_ms: 180,
        ..MotionSection::DEFAULT
    });
    let kind = TransitionKind::MoveAndFollow;
    timeline.start_or_retarget(1, now(), kind, &targets);
    assert!(scene.prepare_transition(
        &mut timeline,
        now(),
        None,
        &targets,
        &handles,
        Some(window),
        kind,
        false
    ));
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            full.x,
            full.y,
            full.width,
            full.height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
        .unwrap();
    }
    // Paint completely BEFORE capture.track() to verify retarget + Recreate never stalls fast apps.
    paint(hwnd, full, full.width);
    let probes = scene.after_placement(&mut timeline, &handles, &[], |_, _, _, base| base);
    assert_eq!(probes.len(), 1);
    let start = Instant::now();
    capture.track(1, probes);

    let mut startup_us: Option<u64> = None;
    let mut ready_elapsed_ms: Option<u128> = None;
    while start.elapsed() < Duration::from_millis(650) && scene.is_visible() {
        for event in receiver.try_iter() {
            let frame = match event {
                CaptureEvent::FrameReady {
                    frame_token,
                    capture_startup_us,
                    ..
                } => {
                    startup_us = capture_startup_us;
                    ready_elapsed_ms.get_or_insert(start.elapsed().as_millis());
                    capture.take_validated_frame(frame_token)
                }
                CaptureEvent::ProvisionalFrame { frame_token, .. } => {
                    capture.take_validated_frame(frame_token)
                }
                _ => None,
            };
            scene.on_capture_event(event, frame, now());
            scene.try_launch_pending(&mut timeline, now());
        }
        scene.present_frame(&mut timeline, now(), None);
        std::thread::sleep(Duration::from_millis(1));
    }
    let retired = !scene.is_visible();
    scene.cancel_and_hide();
    source.hide();
    eprintln!(
        "warm_retarget: startup_us={startup_us:?} ready_ms={ready_elapsed_ms:?} retired={retired}"
    );
    assert_eq!(
        startup_us,
        Some(0),
        "expected warm WGC session reuse (startup_us=0), got {startup_us:?}"
    );
    assert!(
        ready_elapsed_ms.is_some_and(|ms| ms < 120),
        "fast already-painted app should validate promptly via warm retarget, got {ready_elapsed_ms:?} ms"
    );
    assert!(retired, "transition did not retire cleanly");
}

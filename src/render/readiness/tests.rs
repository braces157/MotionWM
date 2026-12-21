use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;

const ALL_POLICIES: [HandoffPolicy; 4] = [
    HandoffPolicy::Grow,
    HandoffPolicy::GrowCached,
    HandoffPolicy::Reshape,
    HandoffPolicy::Shrink,
];

#[test]
fn shrink_never_fades_early_even_when_marked_ready() {
    let start = 100 * NS_PER_MS;
    let duration = 310 * NS_PER_MS;
    let mut state = HandoffState::new(start, duration, HandoffPolicy::Shrink);

    let hold_86 = ((duration as u128) * 86 / 100) as u64;
    let expected_fade = duration - hold_86;

    // Marking ready at 10 ms MUST NOT trigger an early fade.
    assert_eq!(state.mark_ready(start + 10 * NS_PER_MS), None);
    assert!(state.is_waiting());
    assert_eq!(state.opacity(start + 10 * NS_PER_MS), 1.0);

    // Still opaque at 50 ms and 85% of transition duration.
    let t_50ms = start + 50 * NS_PER_MS;
    let t_85pct = start + ((duration as u128) * 85 / 100) as u64;
    assert_eq!(state.poll_transition(t_50ms), None);
    assert_eq!(state.opacity(t_50ms), 1.0);
    assert_eq!(state.poll_transition(t_85pct), None);
    assert_eq!(state.opacity(t_85pct), 1.0);
    assert_eq!(state.poll_transition(start + hold_86 - 1), None);
    assert_eq!(state.opacity(start + hold_86 - 1), 1.0);

    // At 86%, transitions smoothly into Fading across the final 14%.
    let fade_start = start + hold_86;
    assert_eq!(
        state.poll_transition(fade_start),
        Some((fade_start, expected_fade))
    );
    assert_eq!(state.opacity(fade_start), 1.0);

    let mut prev = 1.0_f32;
    for step in 1..10 {
        let t = fade_start + (expected_fade * step) / 10;
        let op = state.opacity(t);
        assert!(
            op < prev && op > 0.0,
            "expected smooth shrink fade at step {step}: prev={prev}, op={op}"
        );
        prev = op;
    }

    assert_eq!(state.opacity(start + duration), 0.0);
    assert_eq!(state.poll_transition(start + duration), None);
    assert_eq!(state, HandoffState::Live);
}

#[test]
fn grow_live_and_reshape_cut_cleanly_at_zero_fade_on_readiness() {
    let start = 50 * NS_PER_MS;
    let duration = 310 * NS_PER_MS;

    for policy in [HandoffPolicy::Grow, HandoffPolicy::Reshape] {
        let mut state = HandoffState::new(start, duration, policy);
        let HandoffState::Waiting {
            min_hold_ns,
            fade_ns,
            ..
        } = state
        else {
            panic!("expected Waiting for {policy:?}");
        };
        assert_eq!(min_hold_ns, 0);
        assert_eq!(fade_ns, 0);
        assert_eq!(state.opacity(start + 12 * NS_PER_MS), 1.0);

        // Readiness cuts immediately to Live with fade_ns == 0 (zero crossfade).
        let ready_at = start + 18 * NS_PER_MS;
        assert_eq!(state.mark_ready(ready_at), Some((ready_at, 0)));
        assert_eq!(state, HandoffState::Live);
        assert!(!state.is_waiting());
        assert_eq!(state.opacity(ready_at), 0.0);
        assert_eq!(state.mark_ready(ready_at + NS_PER_MS), None);
        assert_eq!(state.poll_transition(ready_at + NS_PER_MS), None);
    }

    // Verify Fading with duration_ns == 0 also yields opacity 0.0 immediately.
    let zero_fade = HandoffState::Fading {
        start_ns: start,
        duration_ns: 0,
    };
    assert_eq!(zero_fade.opacity(start), 0.0);
}

#[test]
fn grow_cached_respects_min_hold_and_ramps_smoothly() {
    let start = 100 * NS_PER_MS;
    let duration = 310 * NS_PER_MS;
    let mut state = HandoffState::new(start, duration, HandoffPolicy::GrowCached);
    let HandoffState::Waiting {
        min_hold_ns,
        fade_ns,
        ..
    } = state
    else {
        panic!("expected Waiting for GrowCached");
    };
    assert_eq!(min_hold_ns, 16 * NS_PER_MS);
    assert_eq!(fade_ns, 24 * NS_PER_MS);

    let early = start + 8 * NS_PER_MS;
    assert_eq!(state.mark_ready(early), None);
    assert!(state.is_waiting());
    assert_eq!(state.opacity(early), 1.0);

    let hold_end = start + min_hold_ns;
    assert_eq!(state.poll_transition(hold_end), Some((hold_end, fade_ns)));
    assert_eq!(state.opacity(hold_end), 1.0);

    let mut prev = 1.0_f32;
    for step in 1..10 {
        let t = hold_end + (fade_ns * step) / 10;
        let op = state.opacity(t);
        assert!(op < prev && op > 0.0);
        prev = op;
    }
    assert_eq!(state.opacity(hold_end + fade_ns), 0.0);
    assert_eq!(state.poll_transition(hold_end + fade_ns), None);
    assert_eq!(state, HandoffState::Live);
}

#[test]
fn late_or_hung_app_never_stalls_past_max_hold_and_completes_before_transition_end() {
    let start = 50 * NS_PER_MS;
    for duration_ms in [105, 310, 520] {
        let duration = duration_ms * NS_PER_MS;
        for policy in ALL_POLICIES {
            let mut state = HandoffState::new(start, duration, policy);
            let HandoffState::Waiting {
                max_hold_ns,
                fade_ns,
                ..
            } = state
            else {
                panic!("expected Waiting");
            };

            if max_hold_ns > 0 {
                assert_eq!(state.poll_transition(start + max_hold_ns - 1), None);
                assert!(state.is_waiting());
                assert_eq!(state.opacity(start + max_hold_ns - 1), 1.0);
            }

            let timeout_at = start + max_hold_ns;
            assert_eq!(
                state.poll_transition(timeout_at),
                Some((timeout_at, fade_ns))
            );
            assert!(
                timeout_at + fade_ns <= start + duration,
                "fade must complete by transition end for {policy:?} at {duration_ms}ms"
            );

            assert_eq!(state.poll_transition(start + duration), None);
            assert_eq!(state, HandoffState::Live);
            assert_eq!(state.opacity(start + duration), 0.0);
        }
    }
}

#[test]
fn short_and_standard_durations_never_underflow_or_exceed_transition_duration() {
    let durations = [
        0,
        1,
        NS_PER_MS,
        50 * NS_PER_MS,
        105 * NS_PER_MS,
        310 * NS_PER_MS,
        520 * NS_PER_MS,
    ];

    for duration in durations {
        assert!(HandoffState::wait_cap_ns(duration) <= WAIT_CAP_MAX_NS);
        assert_eq!(
            HandoffState::wait_cap_ns(duration),
            (duration / 4).min(60 * NS_PER_MS)
        );

        for policy in ALL_POLICIES {
            let state = HandoffState::new(1_000, duration, policy);
            let HandoffState::Waiting {
                min_hold_ns,
                max_hold_ns,
                fade_ns,
                ..
            } = state
            else {
                panic!("expected Waiting");
            };

            assert!(
                min_hold_ns <= max_hold_ns,
                "min_hold_ns ({min_hold_ns}) > max_hold_ns ({max_hold_ns}) for {policy:?} dur={duration}"
            );
            if duration >= 1 {
                assert!(
                    max_hold_ns.saturating_add(fade_ns) <= duration,
                    "max_hold_ns ({max_hold_ns}) + fade_ns ({fade_ns}) > duration ({duration}) for {policy:?}"
                );
            }
        }
    }
}

#[test]
fn newly_exposed_sample_points_cover_grown_bands_within_bounds() {
    // Width-only growth: every point must sit in [old_w..new_w) and inset from outer corners.
    let pts = newly_exposed_sample_points(800, 1000, 1600, 1000);
    assert!(!pts.is_empty());
    for &(x, y) in &pts {
        assert!((800..1600).contains(&x), "x={x} outside width band");
        assert!(
            x <= 1600 - 1 - 20,
            "x={x} not inset from outer right corner"
        );
        assert!((20..=1000 - 1 - 20).contains(&y), "y={y} not inset");
    }

    // Height-only growth: every point must sit in [old_h..new_h).
    let pts = newly_exposed_sample_points(1200, 600, 1200, 1400);
    assert!(!pts.is_empty());
    for &(x, y) in &pts {
        assert!((600..1400).contains(&y), "y={y} outside height band");
        assert!(
            y <= 1400 - 1 - 20,
            "y={y} not inset from outer bottom corner"
        );
        assert!((20..=1200 - 1 - 20).contains(&x), "x={x} not inset");
    }

    // 2-axis growth: covers both right band and bottom band.
    let pts = newly_exposed_sample_points(600, 400, 1200, 900);
    assert!(pts.iter().any(|&(x, _)| x >= 600));
    assert!(pts.iter().any(|&(_, y)| y >= 400));
    for &(x, y) in &pts {
        assert!(x < 1200 && y < 900);
        assert!(
            x >= 600 || y >= 400,
            "point ({x}, {y}) not in newly exposed region"
        );
    }

    // Narrow 1px and 4px growth bands stay strictly inside [0..new_w) x [0..new_h).
    for (ow, oh, nw, nh) in [(500, 500, 501, 500), (500, 500, 504, 504), (0, 0, 1, 1)] {
        let pts = newly_exposed_sample_points(ow, oh, nw, nh);
        assert!(!pts.is_empty());
        for &(x, y) in &pts {
            assert!(x < nw as u32 && y < nh as u32);
        }
    }

    // Neither axis grew (same-size / shrink): 4 interior 25%/75% points.
    let pts = newly_exposed_sample_points(1000, 800, 800, 600);
    assert_eq!(pts, vec![(200, 150), (600, 150), (200, 450), (600, 450)]);

    // Empty dimensions produce empty vector.
    assert!(newly_exposed_sample_points(100, 100, 0, 100).is_empty());
    assert!(newly_exposed_sample_points(100, 100, 100, 0).is_empty());
}

#[test]
fn samples_cover_exposed_region_rejects_unpainted_alpha_zero_and_accepts_painted() {
    assert!(!samples_cover_exposed_region(&[]));
    assert!(!samples_cover_exposed_region(&[0, 0, 0, 0]));
    assert!(!samples_cover_exposed_region(&[255, 255, 0, 0])); // 50%
    assert!(!samples_cover_exposed_region(&[255, 255, 255, 255, 0, 0])); // 66.7%
    assert!(samples_cover_exposed_region(&[255, 255, 255, 0])); // 75%
    assert!(samples_cover_exposed_region(&[255, 255, 255, 255, 255, 0])); // 83.3%
    assert!(samples_cover_exposed_region(&[255, 255, 255, 255])); // 100%
    assert!(samples_cover_exposed_region(&[1, 1, 1, 1])); // any alpha > 0
}

#[test]
fn samples_cover_exposed_region_bgra_rejects_alpha_zero_black_and_flat_electron_background() {
    assert!(!samples_cover_exposed_region_bgra(&[]));
    // Unpainted transparent DComp strip.
    assert!(!samples_cover_exposed_region_bgra(&[[0, 0, 0, 0]; 6]));
    // Unpainted opaque black Electron resize gutter.
    assert!(!samples_cover_exposed_region_bgra(&[[0, 0, 0, 255]; 6]));
    // Unpainted flat dark Electron BrowserWindow backgroundColor RGB(23, 24, 32)
    // must stay rejected even after a transparent alpha==0 swapchain reset.
    assert!(!samples_cover_exposed_region_bgra(&[[32, 24, 23, 255]; 6]));
    // Dark-mode app with a non-black titlebar sample (e.g. Chrome on OLED-black page) passes.
    assert!(samples_cover_exposed_region_bgra(&[
        [36, 33, 32, 255],
        [0, 0, 0, 255],
        [0, 0, 0, 255],
        [0, 0, 0, 255],
    ]));
    // Fewer than 75% opaque pixels still fails even when varied.
    assert!(!samples_cover_exposed_region_bgra(&[
        [61, 44, 51, 255],
        [68, 49, 61, 255],
        [0, 0, 0, 0],
        [0, 0, 0, 0],
    ]));
    // Painted Antigravity UI (titlebar, editor, status bar color variation) passes.
    assert!(samples_cover_exposed_region_bgra(&[
        [61, 44, 51, 255],
        [68, 49, 61, 255],
        [52, 34, 41, 255],
        [61, 44, 51, 255],
        [68, 49, 61, 255],
        [52, 34, 41, 255],
    ]));
    // Non-dark solid painted surfaces (bright color or light theme) pass immediately.
    assert!(samples_cover_exposed_region_bgra(&[[77, 179, 51, 255]; 6]));
    assert!(samples_cover_exposed_region_bgra(
        &[[255, 255, 255, 255]; 6]
    ));
    // Narrow vertical-only transfer with dark Electron footer passes when interior has UI.
    assert!(samples_cover_with_interior(
        &[[32, 24, 23, 255]; 6],
        &[
            [61, 44, 51, 255],
            [68, 49, 61, 255],
            [32, 24, 23, 255],
            [52, 34, 41, 255]
        ],
    ));
    // Still rejects transparent/black exposed bottom strip even if interior is painted.
    assert!(!samples_cover_with_interior(
        &[[0, 0, 0, 0]; 6],
        &[[61, 44, 51, 255]; 4],
    ));
    assert!(!samples_cover_with_interior(
        &[[0, 0, 0, 255]; 6],
        &[[61, 44, 51, 255]; 4],
    ));
}

#[test]
fn pick_backdrop_bgra_prefers_painted_mode_ignores_alpha_zero_and_handles_empty() {
    assert_eq!(pick_backdrop_bgra(&[]), None);
    assert_eq!(
        pick_backdrop_bgra(&[[10, 20, 30, 0], [40, 50, 60, 0]]),
        None
    );
    // Ignores alpha == 0 samples and returns painted mode with alpha 255.
    assert_eq!(
        pick_backdrop_bgra(&[
            [0, 0, 0, 0],
            [30, 40, 50, 255],
            [220, 10, 10, 255],
            [30, 40, 50, 128],
        ]),
        Some([30, 40, 50, 255])
    );
    // Distinct opaque samples fall back to per-channel median with alpha 255.
    assert_eq!(
        pick_backdrop_bgra(&[[10, 100, 5, 255], [20, 150, 15, 255], [240, 200, 250, 255],]),
        Some([20, 150, 15, 255])
    );
    // Single painted sample keeps its BGR and forces alpha 255.
    assert_eq!(
        pick_backdrop_bgra(&[[77, 179, 51, 200]]),
        Some([77, 179, 51, 255])
    );
}

#[test]
fn bounds_settled_respects_two_pixel_tolerance() {
    assert!(bounds_settled(1200, 800, 1200, 800));
    assert!(bounds_settled(1198, 802, 1200, 800));
    assert!(bounds_settled(1202, 798, 1200, 800));
    assert!(!bounds_settled(1197, 800, 1200, 800));
    assert!(!bounds_settled(1200, 803, 1200, 800));
}

#[test]
fn redraw_probe_spawn_clear_and_drop_exits_cleanly() {
    let origin = Instant::now();
    let (tx, rx) = mpsc::channel();
    let probe = RedrawProbe::spawn(origin, move |ready| {
        let _ = tx.send(ready);
    });

    probe.clear();
    probe.track(
        1,
        vec![ProbeTarget {
            generation: 1,
            window: WindowId(7),
            hwnd: 0,
            old_width: 400,
            old_height: 300,
            target_width: 800,
            target_height: 600,
            not_before_ns: 0,
            defer_capture: false,
            deadline_ns: origin.elapsed().as_nanos() as u64 + 20 * NS_PER_MS,
        }],
    );
    probe.clear();

    let drop_start = Instant::now();
    drop(probe);
    assert!(
        drop_start.elapsed() < Duration::from_secs(2),
        "RedrawProbe::drop took too long"
    );
    assert!(rx.try_recv().is_err());
}

#[cfg(windows)]
#[test]
fn wgc_probe_rejects_unpainted_dcomp_edge_and_fires_after_gpu_present() {
    use crate::render::clock::wait_for_compositor_clock;
    use std::ffi::c_void;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D};
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice2, IDCompositionDesktopDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2,
        IDXGISwapChain1,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE, PeekMessageW,
        RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
        ShowWindow, TranslateMessage, UnregisterClassW, WNDCLASSW, WS_EX_NOACTIVATE,
        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    unsafe extern "system" fn test_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn pump_messages() {
        unsafe {
            let mut msg = Default::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn clear_and_present(
        d3d11: &crate::render::d3d11::D3d11Context,
        swap_chain: &IDXGISwapChain1,
        color: [f32; 4],
    ) {
        let _guard = d3d11.lock_context();
        unsafe {
            let back_buf: ID3D11Texture2D = swap_chain.GetBuffer(0).expect("swapchain backbuffer");
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            d3d11
                .device()
                .CreateRenderTargetView(&back_buf, None, Some(&mut rtv))
                .expect("create RTV");
            let rtv = rtv.expect("RTV present");
            d3d11
                .immediate_context()
                .ClearRenderTargetView(&rtv, &color);
            swap_chain
                .Present(0, Default::default())
                .ok()
                .expect("present");
        }
    }

    let old_w = 240_i32;
    let old_h = 200_i32;
    let new_w = 520_i32;
    let new_h = 200_i32;

    let hinstance = unsafe { GetModuleHandleW(None) }.expect("module handle");
    let class_name = w!("MotionWmWgcProbeTestWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(test_wndproc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    struct WindowGuard {
        hwnd: HWND,
        class_name: PCWSTR,
        hinstance: windows::Win32::Foundation::HMODULE,
    }
    impl Drop for WindowGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.hwnd.0.is_null() {
                    let _ = DestroyWindow(self.hwnd);
                }
                let _ = UnregisterClassW(self.class_name, Some(self.hinstance.into()));
            }
        }
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class_name,
            w!("MotionWM WGC Probe Test"),
            WS_POPUP,
            40,
            40,
            old_w,
            old_h,
            None,
            None,
            Some(hinstance.into()),
            None::<*const c_void>,
        )
    }
    .expect("create disposable DComp test window");
    let _guard = WindowGuard {
        hwnd,
        class_name,
        hinstance,
    };

    let d3d11 = crate::render::d3d11::D3d11Context::new().expect("D3D11 context");
    let adapter = unsafe { d3d11.dxgi_device().GetAdapter() }.expect("DXGI adapter");
    let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }.expect("IDXGIFactory2");
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: old_w as u32,
        Height: old_h as u32,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    let swap_chain = unsafe { factory.CreateSwapChainForComposition(d3d11.device(), &desc, None) }
        .expect("CreateSwapChainForComposition");

    let dcomp: IDCompositionDesktopDevice =
        unsafe { DCompositionCreateDevice2(d3d11.dxgi_device()) }.expect("DComp device");
    let target = unsafe { dcomp.CreateTargetForHwnd(hwnd, true) }.expect("DComp target");
    let visual = unsafe { dcomp.CreateVisual() }.expect("DComp visual");
    unsafe {
        visual.SetContent(&swap_chain).expect("SetContent");
        target.SetRoot(&visual).expect("SetRoot");
    }
    clear_and_present(&d3d11, &swap_chain, [0.1, 0.4, 0.8, 1.0]);
    unsafe {
        dcomp.Commit().expect("initial DComp commit");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    pump_messages();
    let _ = wait_for_compositor_clock(32);

    // Resize the HWND WITHOUT resizing the DComp swapchain -> newly exposed
    // right band [240..520) has alpha == 0 on the GPU.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            new_w,
            new_h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .expect("resize HWND");
    }
    pump_messages();

    let origin = Instant::now();
    let (tx, rx) = mpsc::channel();
    let tx_gpu = tx.clone();
    let probe = RedrawProbe::spawn(origin, move |ready| {
        let _ = tx.send(ready);
    });

    let resize = ProbeTarget {
        generation: 42,
        window: WindowId(99),
        hwnd: hwnd.0 as isize,
        old_width: old_w,
        old_height: old_h,
        target_width: new_w,
        target_height: new_h,
        not_before_ns: 0,
        defer_capture: false,
        deadline_ns: origin.elapsed().as_nanos() as u64 + 1_500 * NS_PER_MS,
    };
    probe.track(42, vec![resize]);

    // Pump messages for 60 ms while newly exposed right edge is unpainted (alpha == 0).
    let unpainted_start = Instant::now();
    while unpainted_start.elapsed() < Duration::from_millis(60) {
        pump_messages();
        assert!(
            rx.try_recv().is_err(),
            "RedrawProbe fired prematurely while DComp newly exposed edge was alpha == 0"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Now resize & present the DComp swapchain so the exposed edge becomes opaque.
    unsafe {
        swap_chain
            .ResizeBuffers(
                2,
                new_w as u32,
                new_h as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
            .expect("ResizeBuffers");
    }
    clear_and_present(&d3d11, &swap_chain, [0.2, 0.7, 0.3, 1.0]);
    unsafe {
        dcomp.Commit().expect("post-resize DComp commit");
    }

    let expect_painted = |generation, expected_bgra: [u8; 4]| {
        let present_start = Instant::now();
        let ready = loop {
            pump_messages();
            if let Ok(ready) = rx.try_recv() {
                break ready;
            }
            assert!(
                present_start.elapsed() < Duration::from_millis(500),
                "No readiness signal for generation {generation} within 500 ms of present"
            );
            std::thread::sleep(Duration::from_millis(4));
        };
        assert_eq!(ready.generation, generation);
        assert_eq!(ready.window, resize.window);
        let fill_bgra = ready
            .fill_bgra
            .expect("WGC must sample the painted surface");
        for ch in 0..4 {
            assert!(
                fill_bgra[ch].abs_diff(expected_bgra[ch]) <= 2,
                "fill_bgra channel {ch} mismatch: got {fill_bgra:?}, expected {expected_bgra:?}"
            );
        }
    };
    expect_painted(42, [77, 179, 51, 255]);

    // Leave opaque frames queued while parked, then return to an
    // unpainted surface at exactly the same size as the last resize.
    probe.finish();
    for color in [[0.8, 0.1, 0.3, 1.0], [0.0; 4]] {
        clear_and_present(&d3d11, &swap_chain, color);
        unsafe { dcomp.Commit() }.unwrap();
        for _ in 0..3 {
            pump_messages();
            let _ = wait_for_compositor_clock(32);
        }
    }

    // Reuse a parked session, then supersede it while still pending.
    for generation in [43, 44] {
        let mut generation_target = resize;
        generation_target.generation = generation;
        generation_target.deadline_ns = origin.elapsed().as_nanos() as u64 + 1_500 * NS_PER_MS;
        probe.track(generation, vec![generation_target]);
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(60) {
            pump_messages();
            assert!(rx.try_recv().is_err(), "accepted a stale WGC frame");
            std::thread::sleep(Duration::from_millis(4));
        }
        assert_eq!(
            probe.shared.reuse_count.load(Ordering::Relaxed),
            (generation - 42) as usize
        );
    }
    clear_and_present(&d3d11, &swap_chain, [0.8, 0.4, 0.2, 1.0]);
    unsafe { dcomp.Commit() }.unwrap();
    expect_painted(44, [51, 102, 204, 255]);

    // A queued hard reset must survive coalescing with the next track.
    probe.clear();
    let mut generation_target = resize;
    generation_target.generation = 45;
    generation_target.deadline_ns = origin.elapsed().as_nanos() as u64 + 1_500 * NS_PER_MS;
    probe.track(45, vec![generation_target]);
    expect_painted(45, [51, 102, 204, 255]);
    assert_eq!(probe.shared.reuse_count.load(Ordering::Relaxed), 2);

    // A reversed growth must NOT confirm early before REVERSAL_STALE_GUARD_100NS
    // (even after an early blank frame), and must confirm cleanly once the stale
    // guard + post-transient dwell elapse without hanging on a static window.
    let start = Instant::now();
    let now_ns = origin.elapsed().as_nanos() as u64;
    probe.track(
        46,
        vec![ProbeTarget {
            defer_capture: true,
            not_before_ns: 0,
            deadline_ns: now_ns + 1_000 * NS_PER_MS,
            ..resize
        }],
    );
    // Simulate transient blank frame from queued narrow resize, then real full paint.
    clear_and_present(&d3d11, &swap_chain, [0.0, 0.0, 0.0, 0.0]);
    unsafe { dcomp.Commit() }.unwrap();
    let blank_wait = Instant::now();
    while blank_wait.elapsed() < Duration::from_millis(40) {
        pump_messages();
        assert!(
            rx.try_recv().is_err(),
            "reversed probe must not fire during transient blank frame"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    clear_and_present(&d3d11, &swap_chain, [0.1, 0.6, 0.4, 1.0]);
    unsafe { dcomp.Commit() }.unwrap();
    let ready = loop {
        pump_messages();
        if let Ok(ready) = rx.try_recv() {
            break ready;
        }
        assert!(
            start.elapsed() < Duration::from_millis(800),
            "reversed static window hung instead of confirming after stale guard"
        );
        std::thread::sleep(Duration::from_millis(6));
    };
    assert!(
        start.elapsed() >= Duration::from_millis(500),
        "reversed probe fired too early at {:?}, risking delayed Electron blank bar",
        start.elapsed()
    );
    assert_eq!(ready.generation, 46);
    assert!(ready.fill_bgra.is_some());
    assert!(ready.frame_ns.is_some());
    assert!(ready.saw_transient);
    assert_eq!(probe.shared.reuse_count.load(Ordering::Relaxed), 3);

    // Verify shared-GPU frame snapshot export checks generation & exact size.
    let gpu_probe = RedrawProbe::spawn_with_gpu(origin, Some(d3d11.clone()), move |r| {
        let _ = tx_gpu.send(r);
    });
    use crate::win32::PlatformBackend;
    let phys_bounds = crate::win32::Win32Backend::new()
        .extended_frame_bounds(hwnd.0 as isize)
        .unwrap();
    gpu_probe.track(
        47,
        vec![ProbeTarget {
            generation: 47,
            target_width: phys_bounds.width,
            target_height: phys_bounds.height,
            deadline_ns: origin.elapsed().as_nanos() as u64 + 1_000 * NS_PER_MS,
            ..resize
        }],
    );
    clear_and_present(&d3d11, &swap_chain, [0.4, 0.2, 0.7, 1.0]);
    unsafe { dcomp.Commit() }.unwrap();
    let snap_start = Instant::now();
    loop {
        pump_messages();
        if let Ok(r) = rx.try_recv()
            && r.generation == 47
        {
            break;
        }
        assert!(snap_start.elapsed() < Duration::from_millis(400));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Wrong generation lookup must return None.
    assert!(gpu_probe.take_captured_frame(resize.window, 46).is_none());
    let captured = gpu_probe
        .take_captured_frame(resize.window, 47)
        .expect("shared-GPU probe must export generation-matched GPU snapshot");
    assert_eq!(captured.generation, 47);
    assert!(
        captured.width.abs_diff(phys_bounds.width as u32) <= 2
            && captured.height.abs_diff(phys_bounds.height as u32) <= 2
    );
    gpu_probe.evict_window(resize.window);
    drop(gpu_probe);

    probe.clear();
    drop(probe);
    // Drop DComp/DXGI objects cleanly before destroying the window.
    drop(visual);
    drop(target);
    drop(dcomp);
    drop(swap_chain);
    drop(d3d11);
}

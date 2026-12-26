use super::*;

#[test]
fn source_content_scale_is_strictly_1_to_1_on_same_dpi_and_uniform_without_doubling_on_mixed_dpi() {
    // Same-monitor grow/reshape (e.g. 1354x1736 -> 2729x858 at 168 DPI): strictly 1.0x1.0!
    assert_eq!(compute_source_content_scale(168, 168), (1.0, 1.0));
    assert_eq!(compute_source_content_scale(120, 120), (1.0, 1.0));
    assert_eq!(compute_source_content_scale(0, 168), (1.0, 1.0));

    // Mixed-DPI portrait 125% (120) -> primary 175% (168): uniform 1.4x1.4 (1.000 aspect ratio)
    let (sx, sy) = compute_source_content_scale(120, 168);
    assert!((sx - 1.4).abs() < 1e-4);
    assert_eq!(sx, sy);

    // Mixed-DPI primary 175% (168) -> portrait 125% (120): uniform 0.714x0.714
    let (sx_down, sy_down) = compute_source_content_scale(168, 120);
    assert!((sx_down - (120.0 / 168.0)).abs() < 1e-4);
    assert_eq!(sx_down, sy_down);

    // Target-DPI cached texture on mixed-DPI transfer has source_backing_dpi == target_dpi -> 1.0!
    assert_eq!(compute_source_content_scale(168, 168), (1.0, 1.0));
}

#[test]
fn single_authoritative_invariant_holds_for_every_shape_and_phase() {
    let shapes = [
        TileTransitionShape::ConstantSize,
        TileTransitionShape::PopIn,
        TileTransitionShape::PopOut,
        TileTransitionShape::MonitorLeave,
        TileTransitionShape::MonitorEnter { cached_dest: false },
        TileTransitionShape::MonitorEnter { cached_dest: true },
        TileTransitionShape::Shrink,
        TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        },
        TileTransitionShape::Grow {
            cached_dest: true,
            is_divider: false,
        },
        TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: true,
        },
        TileTransitionShape::Reshape { cached_dest: false },
        TileTransitionShape::Reshape { cached_dest: true },
    ];

    for shape in shapes {
        for cached in [false, true] {
            for has_src in [false, true] {
                for has_live in [false, true] {
                    let plan = plan_initial_authoritative_content(shape, cached, has_src, has_live);
                    assert!(
                        plan.visible_layout_layers() <= 1,
                        "shape={shape:?} cached={cached} violated single-authoritative invariant: {plan:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn popout_plan_requires_a_retained_source_snapshot() {
    let with_source =
        plan_initial_authoritative_content(TileTransitionShape::PopOut, true, true, true);
    assert_eq!(with_source.content, AuthoritativeContent::SourceSnapshot);
    assert!(with_source.attach_source_layer());
    assert!(!with_source.attach_live_layer());
    assert!(!with_source.attach_validated_layer());
    assert!(!with_source.show_backdrop_bands);
    assert!(with_source.source_covers_end);
    assert_eq!(with_source.visible_layout_layers(), 1);

    let cold = plan_initial_authoritative_content(TileTransitionShape::PopOut, true, false, true);
    assert_eq!(cold.content, AuthoritativeContent::None);
    assert_eq!(cold.visible_layout_layers(), 0);
}

#[derive(Clone)]
struct TestImage {
    w: usize,
    h: usize,
    pixels: Vec<[u8; 4]>,
}

impl TestImage {
    fn filled(w: usize, h: usize, bg: [u8; 4]) -> Self {
        Self {
            w,
            h,
            pixels: vec![bg; w * h],
        }
    }

    fn fill_rect(&mut self, x0: usize, y0: usize, x1: usize, y1: usize, color: [u8; 4]) {
        for y in y0.min(self.h)..y1.min(self.h) {
            for x in x0.min(self.w)..x1.min(self.w) {
                self.pixels[y * self.w + x] = color;
            }
        }
    }

    fn render_app_layout(w: usize, h: usize, stale_banner: bool) -> Self {
        let bg = [18, 16, 22, 255];
        let sidebar = [34, 30, 40, 255];
        let red_btn = [40, 40, 240, 255]; // BGRA bright red right-aligned control
        let blue_input = [235, 130, 50, 255]; // BGRA centered input box
        let green_badge = [80, 220, 40, 255]; // BGRA bottom-aligned status badge
        let yellow_stale = [40, 230, 240, 255]; // BGRA distinct stale Tab A banner
        let divider = [90, 90, 105, 255];

        let mut img = Self::filled(w, h, bg);
        // Fixed-width responsive sidebar (always 24 px wide regardless of window width)
        img.fill_rect(0, 0, 24, h, sidebar);
        // Split-view internal divider halfway across content area
        let content_mid = 24 + (w.saturating_sub(24)) / 2;
        img.fill_rect(
            content_mid,
            8,
            content_mid + 2,
            h.saturating_sub(20),
            divider,
        );
        // Centered input box at bottom
        let in_x0 = (content_mid.saturating_sub(18)).max(28);
        let in_x1 = (in_x0 + 36).min(w.saturating_sub(18));
        img.fill_rect(
            in_x0,
            h.saturating_sub(18),
            in_x1,
            h.saturating_sub(8),
            blue_input,
        );
        // Right-aligned red action button
        img.fill_rect(
            w.saturating_sub(14),
            h.saturating_sub(16),
            w.saturating_sub(4),
            h.saturating_sub(6),
            red_btn,
        );
        // Bottom-aligned centered status badge
        let b_x0 = (content_mid.saturating_sub(5)).max(28);
        img.fill_rect(
            b_x0,
            h.saturating_sub(6),
            b_x0 + 10,
            h.saturating_sub(1),
            green_badge,
        );
        if stale_banner {
            img.fill_rect(30, 4, w.saturating_sub(10), 12, yellow_stale);
        }
        img
    }

    fn composite_single_authoritative(
        plan: AuthoritativeLayerPlan,
        clip_w: usize,
        clip_h: usize,
        backdrop: [u8; 4],
        source: Option<&TestImage>,
        cached_dest: Option<&TestImage>,
        validated: Option<&TestImage>,
    ) -> Self {
        assert!(plan.visible_layout_layers() <= 1);
        let mut out = Self::filled(clip_w, clip_h, backdrop);
        let active = match plan.content {
            AuthoritativeContent::CachedDestination => cached_dest,
            AuthoritativeContent::SourceSnapshot => source,
            AuthoritativeContent::ValidatedDestination => validated,
            AuthoritativeContent::LiveWindow | AuthoritativeContent::None => None,
        };
        if let Some(tex) = active {
            for y in 0..clip_h.min(tex.h) {
                for x in 0..clip_w.min(tex.w) {
                    out.pixels[y * clip_w + x] = tex.pixels[y * tex.w + x];
                }
            }
        }
        out
    }

    /// Counts distinct connected components matching `target` color (4-neighbor flood fill).
    fn count_color_components(&self, target: [u8; 4]) -> usize {
        let mut seen = vec![false; self.w * self.h];
        let mut comps = 0usize;
        let mut stack = Vec::new();
        for y in 0..self.h {
            for x in 0..self.w {
                let idx = y * self.w + x;
                if seen[idx] || self.pixels[idx] != target {
                    continue;
                }
                comps += 1;
                seen[idx] = true;
                stack.push((x, y));
                while let Some((cx, cy)) = stack.pop() {
                    for (nx, ny) in [
                        (cx.wrapping_sub(1), cy),
                        (cx + 1, cy),
                        (cx, cy.wrapping_sub(1)),
                        (cx, cy + 1),
                    ] {
                        if nx < self.w && ny < self.h {
                            let nidx = ny * self.w + nx;
                            if !seen[nidx] && self.pixels[nidx] == target {
                                seen[nidx] = true;
                                stack.push((nx, ny));
                            }
                        }
                    }
                }
            }
        }
        comps
    }

    fn sidebar_right_edge(&self, sidebar_color: [u8; 4]) -> usize {
        let mid_y = self.h / 2;
        let mut edge = 0;
        for x in 0..self.w {
            if self.pixels[mid_y * self.w + x] == sidebar_color {
                edge = x + 1;
            } else {
                break;
            }
        }
        edge
    }
}

#[test]
fn pixel_compositor_never_duplicates_right_aligned_button_bottom_button_or_centered_input() {
    let backdrop = [18, 16, 22, 255];
    let sidebar = [34, 30, 40, 255];
    let red_btn = [40, 40, 240, 255];
    let blue_input = [235, 130, 50, 255];
    let green_badge = [80, 220, 40, 255];
    let yellow_stale = [40, 230, 240, 255];

    let narrow = TestImage::render_app_layout(160, 120, false);
    let wide = TestImage::render_app_layout(320, 120, false);
    let tall = TestImage::render_app_layout(160, 240, false);
    let row = TestImage::render_app_layout(320, 60, false);
    let stale_wide = TestImage::render_app_layout(320, 120, true);

    // 1. Warm horizontal Grow (narrow 160x120 -> wide 320x120): right-aligned red button,
    //    centered blue input box, and bottom green badge must NEVER appear twice!
    let warm_grow = plan_initial_authoritative_content(
        TileTransitionShape::Grow {
            cached_dest: true,
            is_divider: false,
        },
        true,
        true,
        true,
    );
    assert_eq!(warm_grow.content, AuthoritativeContent::CachedDestination);
    for clip_w in [160usize, 200, 260, 320] {
        let frame = TestImage::composite_single_authoritative(
            warm_grow,
            clip_w,
            120,
            backdrop,
            Some(&narrow),
            Some(&wide),
            None,
        );
        assert!(
            frame.count_color_components(red_btn) <= 1,
            "duplicate red button at clip_w={clip_w}"
        );
        assert!(
            frame.count_color_components(blue_input) <= 1,
            "duplicate centered input at clip_w={clip_w}"
        );
        assert!(
            frame.count_color_components(green_badge) <= 1,
            "duplicate bottom badge at clip_w={clip_w}"
        );
        assert_eq!(
            frame.sidebar_right_edge(sidebar),
            24,
            "sidebar width must stay strictly 1:1 (24 px)"
        );
        assert!(frame.pixels.iter().all(|p| p[3] == 255));
    }

    // 2. Vertical expansion / Portrait arrival (160x120 -> 160x240): bottom-aligned red
    //    control and green badge must NEVER appear in both middle and bottom!
    let warm_vert = plan_initial_authoritative_content(
        TileTransitionShape::MonitorEnter { cached_dest: true },
        true,
        true,
        true,
    );
    for clip_h in [120usize, 160, 200, 240] {
        let frame = TestImage::composite_single_authoritative(
            warm_vert,
            160,
            clip_h,
            backdrop,
            Some(&narrow),
            Some(&tall),
            None,
        );
        assert!(frame.count_color_components(red_btn) <= 1);
        assert!(frame.count_color_components(green_badge) <= 1);
        assert_eq!(frame.sidebar_right_edge(sidebar), 24);
    }

    // 3. Cold horizontal Grow + atomic provisional replacement during active movement
    //    (Compositing) and during WaitingForNativeFrame + final ValidatedDestination.
    let cold_shape = TileTransitionShape::Grow {
        cached_dest: false,
        is_divider: false,
    };
    let cold_start = plan_initial_authoritative_content(cold_shape, false, true, true);
    assert_eq!(cold_start.content, AuthoritativeContent::SourceSnapshot);
    let f_cold = TestImage::composite_single_authoritative(
        cold_start,
        240,
        120,
        backdrop,
        Some(&narrow),
        Some(&stale_wide), // stale cache MUST NOT leak onto cold frame!
        None,
    );
    assert_eq!(f_cold.count_color_components(red_btn), 1);
    assert_eq!(f_cold.count_color_components(yellow_stale), 0);
    assert_eq!(f_cold.sidebar_right_edge(sidebar), 24);

    // The app's own frame replaces the stand-in, first while the tile moves.
    let prov_plan = AuthoritativeLayerPlan {
        content: AuthoritativeContent::ValidatedDestination,
        show_backdrop_bands: false,
        source_covers_end: true,
    };
    let f_prov = TestImage::composite_single_authoritative(
        prov_plan,
        280,
        120,
        backdrop,
        Some(&narrow),
        None,
        Some(&wide),
    );
    assert!(f_prov.count_color_components(red_btn) <= 1);
    assert_eq!(f_prov.count_color_components(blue_input), 1);
    assert_eq!(f_prov.sidebar_right_edge(sidebar), 24);

    // Final validated replaces provisional at full width -> exact 1 copy of every control!
    let f_val = TestImage::composite_single_authoritative(
        prov_plan,
        320,
        120,
        backdrop,
        Some(&narrow),
        None,
        Some(&wide),
    );
    assert_eq!(f_val.count_color_components(red_btn), 1);
    assert_eq!(f_val.count_color_components(blue_input), 1);
    assert_eq!(f_val.count_color_components(green_badge), 1);
    assert_eq!(f_val.sidebar_right_edge(sidebar), 24);

    // 4. Reshape (Columns 160x120 -> Rows 320x60) & Pure Shrink (320x120 -> 160x120)
    let reshape_plan = plan_initial_authoritative_content(
        TileTransitionShape::Reshape { cached_dest: true },
        true,
        true,
        true,
    );
    let f_row = TestImage::composite_single_authoritative(
        reshape_plan,
        320,
        60,
        backdrop,
        Some(&narrow),
        Some(&row),
        None,
    );
    assert_eq!(f_row.count_color_components(red_btn), 1);
    assert_eq!(f_row.sidebar_right_edge(sidebar), 24);
}

#[cfg(windows)]
mod direct_composition {
    use super::layers::{CONTENT_BLEND_NS, popout_scale_factors};
    use super::*;
    use std::time::Instant;

    #[test]
    fn popout_scale_maps_the_full_source_to_the_inset_exit_pose() {
        let source = Rect::new(119, 32, 1354, 1736);
        let start = Pose::opaque(source);
        let end = Pose::exit_popout(source);
        let size = (source.width, source.height);
        assert_eq!(popout_scale_factors(start.rect, size), (1.0, 1.0));
        let (sx, sy) = popout_scale_factors(end.rect, size);
        assert!((sx - end.rect.width as f32 / source.width as f32).abs() < 1e-6);
        assert!((sy - end.rect.height as f32 / source.height as f32).abs() < 1e-6);
        assert!(sx > 0.0 && sx < 1.0);
        assert!(sy > 0.0 && sy < 1.0);
        assert_eq!(end.alpha, 0);
        assert!(end.rect.y > source.y);
        assert!(end.rect.width < source.width && end.rect.height < source.height);
    }

    #[test]
    fn commit_gpu_animations_uses_shared_timing_for_reshape_axes() {
        use crate::config::{Easing, MotionSection};
        use crate::render::compositor::scheduler::{ANIMATION_SEGMENTS, cubic_segment};
        use crate::timeline::{MotionTimeline, TrackTarget, TransitionKind};
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;

        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let area = Rect::new(105, 18, 2757, 1764);
        let from = Pose::opaque(Rect::new(1494, 32, 1354, 1736));
        let to = Pose::opaque(Rect::new(119, 911, 2729, 857));

        for easing in [Easing::Smooth, Easing::Glide, Easing::Linear] {
            let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
            node.shape = TileTransitionShape::Reshape { cached_dest: false };
            let look = frame::FrameLook {
                dpi: 168,
                framed: true,
                rounded: true,
                dark: true,
                active: true,
                border_bgra: DEFAULT_BACKDROP_BGRA,
                hdr_page: Some([0; 3]),
            };
            node.set_frame(&gpu, &device, &mut frame::FrameSkins::default(), look)
                .unwrap();
            node.start_pose = from;
            node.current_pose = from;
            node.end_pose = to;
            node.source_frame = from.rect;

            let mut timeline = MotionTimeline::with_capacity(1);
            timeline.set_motion(MotionSection {
                compositor_slides: true,
                window_easing: easing,
                reflow_or_swap_ms: 280,
                ..MotionSection::DEFAULT
            });
            timeline.start_or_retarget(
                1,
                0,
                TransitionKind::ReflowOrSwap,
                &[TrackTarget {
                    window: node.window,
                    start: from,
                    end: to,
                    native_scale: true,
                }],
            );
            let timing = timeline.track_resize_timing(node.window).unwrap();
            let begin = win_sched::begin_qpc_at(&device, Instant::now(), 0).unwrap();
            node.commit_gpu_animations(&device, area, from, to, timing, begin)
                .unwrap();

            // Verify X, Y, width, and height share identical normalized progress at every knot.
            for i in 0..ANIMATION_SEGMENTS {
                let (ox, cx) = cubic_segment(
                    timing,
                    (from.rect.x - area.x) as f32,
                    (to.rect.x - area.x) as f32,
                    i,
                );
                let (oy, cy) = cubic_segment(
                    timing,
                    (from.rect.y - area.y) as f32,
                    (to.rect.y - area.y) as f32,
                    i,
                );
                let (ow, cw) =
                    cubic_segment(timing, from.rect.width as f32, to.rect.width as f32, i);
                let (oh, ch) =
                    cubic_segment(timing, from.rect.height as f32, to.rect.height as f32, i);
                assert_eq!(ox, oy);
                assert_eq!(ox, ow);
                assert_eq!(ox, oh);
                let px =
                    (cx[0] - (from.rect.x - area.x) as f32) / ((to.rect.x - from.rect.x) as f32);
                let py =
                    (cy[0] - (from.rect.y - area.y) as f32) / ((to.rect.y - from.rect.y) as f32);
                let pw =
                    (cw[0] - from.rect.width as f32) / ((to.rect.width - from.rect.width) as f32);
                let ph = (ch[0] - from.rect.height as f32)
                    / ((to.rect.height - from.rect.height) as f32);
                assert!(
                    (px - py).abs() < 1e-4,
                    "{easing:?} seg {i}: px={px} py={py}"
                );
                assert!(
                    (px - pw).abs() < 1e-4,
                    "{easing:?} seg {i}: px={px} pw={pw}"
                );
                assert!(
                    (px - ph).abs() < 1e-4,
                    "{easing:?} seg {i}: px={px} ph={ph}"
                );
            }
        }
    }

    #[test]
    fn a_window_has_no_frame_while_it_lies_hidden_below_another_one() {
        use crate::config::MotionSection;
        use crate::timeline::{MotionTimeline, TrackTarget, TransitionKind};
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        let place = Pose::opaque(Rect::new(0, 0, 700, 848));
        let gone = Pose::exit_popout(place.rect);
        node.start_pose = place;
        let mut framed = |shape, was_there, end, now_ns| {
            node.shape = shape;
            node.was_uncloaked = was_there;
            node.end_pose = end;
            node.show_frame_around(&device, now_ns).unwrap();
            node.framed
        };
        let still = TileTransitionShape::ConstantSize;
        let leaves = TileTransitionShape::PopOut;
        assert_eq!(framed(still, true, place, 0), (1.0, 1.0));
        assert_eq!(framed(leaves, true, gone, 0), (1.0, 1.0), "it fades itself");
        assert_eq!(framed(still, false, place, 0), (0.0, 1.0), "it comes out");
        assert_eq!(framed(leaves, true, place, 0), (1.0, 0.0), "it is covered");

        // The next command goes on from what is on screen.
        let mut timeline = MotionTimeline::with_capacity(1);
        timeline.set_motion(MotionSection {
            compositor_slides: true,
            ..MotionSection::DEFAULT
        });
        let upper = TrackTarget {
            window: WindowId(2),
            start: Pose::opaque(Rect::new(0, 0, 700, 400)),
            end: place,
            native_scale: true,
        };
        timeline.start_or_retarget(1, 0, TransitionKind::ReflowOrSwap, &[upper]);
        let timing = timeline.resize_timing().unwrap();
        node.interrupted = Some(NodeMotion {
            from: place.rect,
            to: place.rect,
            timing,
            begin_qpc: 0,
        });
        node.shape = still;
        let now_ns = timing.start_ns + timing.duration_ns / 8;
        node.show_frame_around(&device, now_ns).unwrap();
        let left = 1.0 - timing.sample(0.125) as f32;
        assert!(left > 0.1 && left < 0.9, "{left}");
        assert!((node.framed.0 - left).abs() < 0.01, "{:?}", node.framed);
        assert_eq!(node.framed.1, 1.0);
    }

    #[test]
    fn configure_layers_keeps_live_in_reserve_while_frozen_or_cached_pixels_own_the_tile() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        let rect = Rect::new(0, 0, 64, 64);
        let frozen = StillSource::DwmFrozen(FrozenBands::blank(&device));
        let cached = StillSource::GpuSurface(Rc::new(Picture::new(node.backdrop_surface.clone())));
        for (shape, content, backing, expected) in [
            (
                TileTransitionShape::Shrink,
                AuthoritativeContent::SourceSnapshot,
                Some(frozen),
                AuthoritativeContent::SourceSnapshot,
            ),
            (
                TileTransitionShape::ConstantSize,
                AuthoritativeContent::CachedDestination,
                Some(cached),
                AuthoritativeContent::CachedDestination,
            ),
            (
                TileTransitionShape::Grow {
                    cached_dest: false,
                    is_divider: false,
                },
                AuthoritativeContent::None,
                None,
                AuthoritativeContent::None,
            ),
            (
                TileTransitionShape::Shrink,
                AuthoritativeContent::None,
                None,
                AuthoritativeContent::LiveWindow,
            ),
        ] {
            node.shape = shape;
            let live = LiveThumbVisual {
                hwnd: 1,
                visual: unsafe { device.CreateVisual() }.unwrap(),
                _thumb: SharedThumbHandle(0),
                origin: (0, 0),
            };
            node.configure_layers(
                &gpu,
                &device,
                content,
                backing,
                (64, 64),
                96,
                96,
                true,
                Some(live),
                None,
                None,
                rect,
                Pose::opaque(rect),
                Pose::opaque(rect),
                rect,
            )
            .unwrap();
            assert_eq!(node.authoritative, expected);
            assert!(node.live.is_some());
            assert_eq!(
                node.has_source_backing(),
                content != AuthoritativeContent::None
            );
            if content == AuthoritativeContent::CachedDestination {
                assert!(node.has_validated_source_backing());
                assert!(matches!(
                    node.detached_source,
                    Some(StillSource::DwmFrozen { .. })
                ));
            }
        }
    }

    #[test]
    fn configure_layers_derives_authoritative_state_from_attached_layers() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        let rect = Rect::new(0, 0, 64, 64);
        let frozen = StillSource::DwmFrozen(FrozenBands::blank(&device));
        let grow = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        for (shape, requested, backing, with_live, expected, expected_covers) in [
            (
                grow,
                AuthoritativeContent::None,
                None,
                true,
                AuthoritativeContent::None,
                false,
            ),
            // Asked for by a hidden window that slides in without any picture.
            (
                grow,
                AuthoritativeContent::LiveWindow,
                None,
                true,
                AuthoritativeContent::LiveWindow,
                false,
            ),
            (
                grow,
                AuthoritativeContent::CachedDestination,
                None,
                false,
                AuthoritativeContent::None,
                false,
            ),
            (
                TileTransitionShape::Shrink,
                AuthoritativeContent::LiveWindow,
                Some(frozen),
                true,
                AuthoritativeContent::SourceSnapshot,
                true,
            ),
        ] {
            node.shape = shape;
            let live = with_live.then(|| LiveThumbVisual {
                hwnd: 1,
                visual: unsafe { device.CreateVisual() }.unwrap(),
                _thumb: SharedThumbHandle(0),
                origin: (0, 0),
            });
            node.configure_layers(
                &gpu,
                &device,
                requested,
                backing,
                (64, 64),
                96,
                96,
                true,
                live,
                None,
                None,
                rect,
                Pose::opaque(rect),
                Pose::opaque(rect),
                rect,
            )
            .unwrap();
            assert_eq!(node.authoritative, expected);
            assert_eq!(node.source_covers_end, expected_covers);
        }
    }

    #[test]
    fn a_remembered_picture_tells_how_a_page_will_move() {
        use crate::render::compositor::validation::{Layout, PageMap};
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        let layout = |height, topic| Layout::new(PageMap::chat((1000, height), topic));
        let picture = Picture::new(node.backdrop_surface.clone());
        picture.set_layout(Some(layout(500, 3)));
        let tile = |height| Rect::new(0, 0, 1000, height);
        let size = (1000, 500);
        let cut = |node: &WindowNode| {
            node.cut_between(&picture, size, (tile(500), tile(900)), (1.0, 1.0))
        };
        assert_eq!(cut(&node), None, "nothing is known yet");
        // The user has written more since the window was that high.
        node.foresee(&layout(500, 3), &layout(900, 1));
        let path = cut(&node).and_then(|cut| cut.down).expect("it moves");
        assert_eq!((path.from.1, path.to.1), (0, 400));
        // What is known from another size does not tell all of it.
        let wide = (1400, 700);
        let known = |node: &WindowNode| Some(node.ways.of(&layout(500, 3), wide)?.is_seen);
        assert_eq!(known(&node), Some(false));
        node.foresee(&layout(500, 3), &Layout::new(PageMap::chat(wide, 1)));
        assert_eq!(known(&node), Some(true));
    }

    /// The text of a page is on its way to the side when the next picture comes.
    #[test]
    fn only_a_picture_of_the_same_page_goes_on_like_the_one_before() {
        use crate::render::compositor::validation::{Layout, PageMap};
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let (wide, narrow) = ((1400, 900), (1000, 900));
        let article = |size| Layout::new(PageMap::article(size, true));
        let margins_after = |next: Layout| {
            let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
            let rect = |(w, h)| Rect::new(0, 0, w, h);
            node.shape = TileTransitionShape::Shrink;
            node.start_pose = Pose::opaque(rect(wide));
            node.current_pose = node.start_pose;
            node.end_pose = Pose::opaque(rect(narrow));
            node.target_dpi = 96;
            node.foresee(&article(wide), &article(narrow));
            let mut show = |layout| {
                let picture = Picture::new(node.backdrop_surface.clone());
                picture.set_layout(Some(layout));
                let (picture, origin) = (Rc::new(picture), Instant::now());
                node.present_validated_gpu_surface(&device, picture, narrow, origin, 0)
                    .unwrap();
                node.validated_image.as_ref().unwrap().margins()
            };
            (show(article(narrow)), show(next))
        };
        let (first, next) = margins_after(article(narrow));
        assert_eq!(first, next);
        let plain = fitted::Margins::new(narrow, 96, None);
        assert_ne!(first, plain, "its text moves");
        // A link leads to a page that starts at the left edge.
        let columns = [(16, 180), (230, 900)];
        let (before, other) = margins_after(Layout::new(PageMap::with_columns(narrow, &columns)));
        assert_eq!(before, first);
        assert_eq!(other, plain);
    }

    /// DWM needs about 4 ms for every part, and the motion waits for all of them.
    #[test]
    fn a_window_with_known_edges_is_frozen_in_one_piece() {
        use crate::render::compositor::edge_fill::FillSurfaces;
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        let surface = || node.backdrop_surface.clone();
        let parts = |fill: bool, bars: bool, axes| {
            let known = fitted::Known {
                fill: fill.then(|| {
                    Rc::new(FillSurfaces {
                        right: Some(surface()),
                        bottom: Some(surface()),
                    })
                }),
                bars: bars.then(|| Rc::new(Picture::new(surface()))),
                is_current: false,
            };
            let size = (900, 700);
            let margins = fitted::Margins::new(size, 120, None).only(axes);
            let mut parts = Vec::new();
            FrozenBands::capture(&device, size, margins, known, |part| {
                parts.push(part);
                Ok((unsafe { device.CreateVisual()? }, SharedThumbHandle(0)))
            })
            .unwrap()
            .fit(&device, size, (1200, 900))
            .unwrap();
            parts
        };
        for axes in [(true, false), (false, true), (true, true)] {
            for (fill, bars) in [(true, true), (true, false), (false, true), (false, false)] {
                let page = parts(fill, bars, axes);
                assert_eq!(page.len(), 1, "{axes:?} {fill} {bars}");
                assert_eq!((page[0].x, page[0].y), (0, 0));
                assert!(page[0].width > 850 && page[0].height > 650);
            }
        }
    }

    #[test]
    fn a_shrinking_tile_keeps_its_old_picture_until_the_new_layout_fits() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        node.shape = TileTransitionShape::Shrink;
        node.source_backing = Some(StillSource::DwmFrozen(FrozenBands::blank(&device)));
        node.authoritative = AuthoritativeContent::SourceSnapshot;
        node.swap_after_ns = 100;
        let origin = Instant::now();
        let frame = |node: &WindowNode| SizedFrame {
            surface: Rc::new(Picture::new(node.backdrop_surface.clone())),
            size: (1, 1),
            earlier: None,
        };
        let early = frame(&node);
        node.show_frame(&device, early, false, origin, 50).unwrap();
        // An interruption now continues from the picture on screen.
        assert_eq!(node.authoritative, AuthoritativeContent::SourceSnapshot);
        assert!(node.has_source_backing());
        assert!(node.show_waiting_frame(&device, origin, 99).is_none());

        // The rest of the motion hides the change, so it does not wait any longer.
        node.motion = Some(moving(1_000_000_000));
        assert_eq!(node.show_waiting_frame(&device, origin, 100), Some((1, 1)));
        assert_eq!(
            node.authoritative,
            AuthoritativeContent::ValidatedDestination
        );
        assert!(node.show_waiting_frame(&device, origin, 101).is_none());

        // A frame that turned out to be incomplete never shows.
        node.blend_until_ns = None;
        node.swap_after_ns = 200;
        let late = frame(&node);
        node.show_frame(&device, late, false, origin, 150).unwrap();
        node.last_content_hash = Some(7);
        node.drop_waiting_frame();
        assert!(node.show_waiting_frame(&device, origin, 200).is_none());
        assert_eq!(node.last_content_hash, None, "nobody has seen it");
    }

    #[test]
    fn workspace_shrink_can_return_its_original_thumbnail_once() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        node.shape = TileTransitionShape::Shrink;
        for replaced in [false, true] {
            node.source_backing = Some(StillSource::DwmFrozen(FrozenBands::blank(&device)));
            if replaced {
                node.detach_source();
            }
            assert!(matches!(
                node.take_departing_thumbnail(),
                Some(StillSource::DwmFrozen { .. })
            ));
            assert!(node.take_departing_thumbnail().is_none());
        }
    }

    #[test]
    fn frozen_thumbnail_outlives_replacement_without_becoming_a_retarget_source() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;

        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        node.source_backing = Some(StillSource::DwmFrozen(FrozenBands::blank(&device)));
        let surface = Rc::new(Picture::new(node.backdrop_surface.clone()));
        let origin = Instant::now();
        for _ in 0..2 {
            node.present_validated_gpu_surface(&device, surface.clone(), (1, 1), origin, 0)
                .unwrap();
            assert!(!node.has_source_backing());
            assert!(node.detached_source.is_some());
        }
        node.reset_to_idle();
        assert!(node.detached_source.is_none());
        assert_eq!(Rc::strong_count(&surface), 1);
    }

    #[test]
    fn a_new_picture_dissolves_in_over_the_one_on_screen_and_later_frames_join() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;

        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
        let (narrow, wide) = (Rect::new(0, 0, 400, 300), Rect::new(0, 0, 900, 300));
        node.shape = TileTransitionShape::Grow {
            cached_dest: false,
            is_divider: false,
        };
        node.configure_layers(
            &gpu,
            &device,
            AuthoritativeContent::SourceSnapshot,
            Some(StillSource::DwmFrozen(FrozenBands::blank(&device))),
            (narrow.width, narrow.height),
            96,
            96,
            false,
            None,
            None,
            None,
            wide,
            Pose::opaque(narrow),
            Pose::opaque(wide),
            narrow,
        )
        .unwrap();
        let origin = Instant::now();
        let show = |node: &mut WindowNode, settled, now_ns| {
            let surface = Rc::new(Picture::new(node.backdrop_surface.clone()));
            let frame = SizedFrame {
                surface: surface.clone(),
                size: (wide.width, wide.height),
                earlier: None,
            };
            node.show_frame(&device, frame, settled, origin, now_ns)
                .unwrap();
            surface
        };
        assert_eq!(node.blend_until_ns, None);
        node.motion = Some(moving(1_000_000_000));
        let first = show(&mut node, false, MS);
        let end = MS + CONTENT_BLEND_NS;
        assert_eq!(node.blend_until_ns, Some(end));
        // The old picture stays opaque below until the dissolve ends.
        assert!(node.source_image.is_some());

        // A dissolve is never cut off. The newest picture waits for its end.
        let skipped = show(&mut node, false, end - 2 * MS);
        let second = show(&mut node, false, end - MS);
        assert_eq!(node.blend_until_ns, Some(end));
        assert_eq!(Rc::strong_count(&skipped), 1);
        assert!(node.show_waiting_frame(&device, origin, end - 1).is_none());
        assert!(node.show_waiting_frame(&device, origin, end).is_some());
        assert_eq!(node.blend_until_ns, Some(end + CONTENT_BLEND_NS));
        assert!(Rc::strong_count(&first) > 1, "it is still below the second");

        // An interruption takes the newest picture along.
        let carried = node.take_visible_still().unwrap();
        assert!(matches!(carried.still, StillSource::GpuSurface(_)));
        assert_eq!(carried.size, (wide.width, wide.height));
        assert!(node.take_visible_still().is_none());
        drop(carried);
        assert_eq!(Rc::strong_count(&second), 1);
    }

    /// A tile at rest changes once, even if the app paints its new size in two steps.
    #[test]
    fn a_resting_tile_waits_until_its_app_is_quiet() {
        use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;

        let gpu = D3d11Context::new().unwrap();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice3(gpu.dxgi_device()) }.unwrap();
        let origin = Instant::now();
        let resting = || {
            let mut node = WindowNode::new(WindowId(1), &gpu, &device).unwrap();
            node.source_backing = Some(StillSource::DwmFrozen(FrozenBands::blank(&device)));
            node.authoritative = AuthoritativeContent::SourceSnapshot;
            node.motion = Some(moving(100 * MS));
            node
        };
        let show = |node: &mut WindowNode, settled, now_ns| {
            let frame = SizedFrame {
                surface: Rc::new(Picture::new(node.backdrop_surface.clone())),
                size: (1, 1),
                earlier: None,
            };
            node.show_frame(&device, frame, settled, origin, now_ns)
                .unwrap();
        };
        let shows_app = |node: &WindowNode| node.has_validated_gpu_surface;

        let mut node = resting();
        show(&mut node, false, 59 * MS);
        assert!(shows_app(&node), "the tile still moves");

        let mut node = resting();
        show(&mut node, false, 200 * MS);
        show(&mut node, false, 230 * MS);
        assert!(node.show_waiting_frame(&device, origin, 293 * MS).is_none());
        assert!(node.show_waiting_frame(&device, origin, 294 * MS).is_some());

        // An app that never rests is shown anyway.
        let mut node = resting();
        for ms in (200..304).step_by(20) {
            show(&mut node, false, ms * MS);
            assert!(!shows_app(&node), "{ms}");
        }
        assert!(node.show_waiting_frame(&device, origin, 304 * MS).is_some());

        // A confirmed picture does not have to wait.
        let mut node = resting();
        show(&mut node, true, 200 * MS);
        assert!(shows_app(&node));
    }

    const MS: u64 = 1_000_000;

    fn moving(duration_ns: u64) -> NodeMotion {
        let mut timeline = crate::timeline::MotionTimeline::with_capacity(1);
        timeline.set_motion(crate::config::MotionSection {
            compositor_slides: true,
            reflow_or_swap_ms: duration_ns / MS,
            ..crate::config::MotionSection::DEFAULT
        });
        let (from, to) = (Rect::new(0, 0, 400, 300), Rect::new(0, 0, 900, 300));
        let target = crate::timeline::TrackTarget {
            window: WindowId(1),
            start: Pose::opaque(from),
            end: Pose::opaque(to),
            native_scale: true,
        };
        let kind = crate::timeline::TransitionKind::ReflowOrSwap;
        timeline.start_or_retarget(1, 0, kind, &[target]);
        NodeMotion {
            from,
            to,
            timing: timeline.resize_timing().unwrap(),
            begin_qpc: 0,
        }
    }
}

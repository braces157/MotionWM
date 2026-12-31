use std::rc::Rc;

use super::*;

fn sdr(dpi_x: u32) -> SnapshotScale {
    SnapshotScale {
        dpi_x,
        hdr_white_level: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn mk_meta(
    window: u32,
    w: u32,
    h: u32,
    dpi: u32,
    generation: u64,
    validity: TextureValidity,
    at: Instant,
    qpc: i64,
) -> GpuTextureMeta {
    GpuTextureMeta {
        window: WindowId(window),
        hwnd: window as isize,
        pid: 1000 + window,
        monitor_id: 1,
        scale: sdr(dpi),
        native_bounds: Rect::new(0, 0, w as i32, h as i32),
        extended_frame_bounds: Rect::new(0, 0, w as i32, h as i32),
        content_width: w,
        content_height: h,
        byte_size: (w as usize) * (h as usize) * 4,
        captured_at: at,
        captured_qpc_100ns: qpc,
        generation,
        validity,
        dominant_bg_bgra: Some([30, 28, 34, 255]),
        edge_bands: None,
        baseline_edge_density: 0.25,
        dark_band_mask: (0, 0),
        content_hash: 0xABCD,
        title_hash: 0x1111,
        content_epoch: 0,
        last_used: at,
    }
}

#[test]
fn expiring_an_empty_pool_preserves_inflight_content_invalidation() {
    let mut pool = TexturePoolCore::<()>::default();
    let window = WindowId(7);
    let pending_epoch = pool.content_epoch(window);
    pool.invalidate_user_content(window);
    pool.expire(Instant::now(), |_| true);
    assert_ne!(pool.content_epoch(window), pending_epoch);
    pool.remove_window(window);
    assert_eq!(pool.content_epoch(window), 0);
}

#[test]
fn rejects_incomplete_and_stale_generation_without_corrupting_last_known_good() {
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::default();
    let t0 = Instant::now();
    pool.advance_generation(WindowId(1), 5);

    // Incomplete frame rejected
    assert!(!pool.insert_validated(
        mk_meta(1, 1354, 1736, 168, 5, TextureValidity::Incomplete, t0, 100),
        Rc::new("bad"),
        |p| Rc::strong_count(p) == 1,
    ));
    // Stale generation 4 rejected
    assert!(!pool.insert_validated(
        mk_meta(1, 1354, 1736, 168, 4, TextureValidity::Valid, t0, 90),
        Rc::new("stale"),
        |p| Rc::strong_count(p) == 1,
    ));
    assert_eq!(pool.stats().rejected_incomplete, 1);
    assert_eq!(pool.stats().rejected_stale_gen, 1);

    // Valid generation 5 accepted
    assert!(pool.insert_validated(
        mk_meta(1, 1354, 1736, 168, 5, TextureValidity::Valid, t0, 110),
        Rc::new("good"),
        |p| Rc::strong_count(p) == 1,
    ));
    assert_eq!(
        pool.last_known_good(WindowId(1), sdr(168))
            .map(|(_, p)| **p),
        Some("good")
    );
    assert!(pool.has_fresh_snapshot(
        WindowId(1),
        1354,
        1736,
        sdr(168),
        Duration::from_secs(30),
        t0,
    ));
    // Add a narrow portrait variant at 120 DPI and verify best_aspect_match prefers the
    // landscape/primary-DPI variant when entering a wide 2729x1736 landscape display.
    let portrait = mk_meta(1, 320, 1880, 120, 5, TextureValidity::Valid, t0, 120);
    assert!(pool.insert_validated(portrait, Rc::new("portrait"), |p| Rc::strong_count(p) == 1));
    let best = pool
        .best_aspect_match(
            WindowId(1),
            2729,
            1736,
            sdr(168),
            Duration::from_secs(60),
            t0,
        )
        .map(|(_, p)| **p);
    assert_eq!(best, Some("good"));
}

#[test]
fn never_evicts_actively_displayed_textures_and_prioritizes_visible_windows() {
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::new(TexturePoolConfig {
        max_surfaces: 2,
        max_bytes: 64 * 1024 * 1024,
        max_variants_per_window: 2,
        ttl: Duration::from_secs(60),
    });
    let t0 = Instant::now();
    let displayed = Rc::new("visible-displayed");
    assert!(pool.insert_validated(
        mk_meta(1, 1000, 1000, 168, 1, TextureValidity::Valid, t0, 10),
        Rc::clone(&displayed),
        |p| Rc::strong_count(p) == 1,
    ));
    assert!(pool.insert_validated(
        mk_meta(2, 1000, 1000, 168, 1, TextureValidity::Valid, t0, 20),
        Rc::new("hidden-lru"),
        |p| Rc::strong_count(p) == 1,
    ));
    pool.set_visible_windows(&[WindowId(1)]);

    // Inserting window 3 must evict unpinned hidden window 2, NEVER displayed window 1!
    assert!(pool.insert_validated(
        mk_meta(3, 1000, 1000, 168, 1, TextureValidity::Valid, t0, 30),
        Rc::new("new-visible"),
        |p| Rc::strong_count(p) == 1,
    ));
    assert!(
        pool.lookup(
            WindowId(1),
            1000,
            1000,
            sdr(168),
            Duration::from_secs(60),
            t0
        )
        .is_some()
    );
    assert!(
        pool.lookup(
            WindowId(2),
            1000,
            1000,
            sdr(168),
            Duration::from_secs(60),
            t0
        )
        .is_none()
    );
    // Active displayed ref prevents in-place overwrite
    assert!(
        pool.find_replaceable_mut(WindowId(1), (1000, 1000), sdr(168), 1, |_, p| {
            Rc::strong_count(p) == 1
        })
        .is_none()
    );
    drop(displayed);
    assert!(
        pool.find_replaceable_mut(WindowId(1), (1000, 1000), sdr(168), 1, |_, p| {
            Rc::strong_count(p) == 1
        })
        .is_some()
    );
}

#[test]
fn the_pool_knows_why_it_has_no_picture_of_a_size() {
    let config = TexturePoolConfig {
        max_variants_per_window: 2,
        ttl: Duration::from_secs(60),
        ..Default::default()
    };
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::new(config);
    let t0 = Instant::now();
    let is_free = |p: &Rc<_>| Rc::strong_count(p) == 1;
    let why = |pool: &TexturePoolCore<_>, size| pool.why_unknown(WindowId(1), size, sdr(168));
    assert_eq!(why(&pool, (1354, 1736)), "NeverSeen");

    for (at, width) in [(0, 1354), (1, 2729), (2, 900)] {
        let at = t0 + Duration::from_secs(at);
        let meta = mk_meta(1, width, 1736, 168, 1, TextureValidity::Valid, at, 10);
        assert!(pool.insert_validated(meta, Rc::new("page"), is_free));
    }
    assert_eq!(why(&pool, (1354, 1736)), "VariantCap");
    assert_eq!(why(&pool, (2728, 1736)), "OtherTitle");
    assert_eq!(why(&pool, (1354, 858)), "NewSize");
    pool.expire(
        t0 + Duration::from_secs(61) + Duration::from_millis(500),
        is_free,
    );
    assert_eq!(why(&pool, (2729, 1736)), "ExpiredTtl");

    // Nothing else is known about this one.
    let mut meta = mk_meta(1, 1354, 1736, 168, 1, TextureValidity::Valid, t0, 10);
    meta.dominant_bg_bgra = None;
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::new(config);
    assert!(pool.insert_validated(meta, Rc::new("page"), is_free));
    pool.expire(t0 + Duration::from_secs(61), is_free);
    assert_eq!(why(&pool, (1354, 1736)), "ExpiredTtl");
    pool.remove_window(WindowId(1));
    assert_eq!(why(&pool, (1354, 1736)), "NeverSeen");
}

#[test]
fn lookup_latest_for_close_returns_stale_valid_snapshot_for_destroyed_window() {
    let mut pool: TexturePoolCore<Rc<&'static str>> =
        TexturePoolCore::new(TexturePoolConfig::default());
    let now = Instant::now();
    let t_old = now - Duration::from_secs(120);
    let t_new = now - Duration::from_secs(1);
    let mut old = mk_meta(7, 1200, 800, 96, 1, TextureValidity::Valid, t_old, 10);
    old.title_hash = 0x1111;
    let mut newer = mk_meta(7, 1200, 800, 96, 2, TextureValidity::Valid, t_new, 20);
    newer.title_hash = 0x2222;
    // Hold an external Rc to `older` so inserting `newer` at the same size/scale retains both
    // variants, genuinely exercising newest-snapshot selection.
    let older_rc = Rc::new("older");
    assert!(pool.insert_validated(old, Rc::clone(&older_rc), |p| Rc::strong_count(p) == 1));
    assert!(pool.insert_validated(newer, Rc::new("newer"), |p| Rc::strong_count(p) == 1));
    assert_eq!(pool.stats().active_entries, 2);

    // 1. Age-expired miss (max_age = 700ms rejects both 1s and 120s snapshots).
    assert_eq!(
        pool.lookup_detailed(
            WindowId(7),
            1200,
            800,
            sdr(96),
            Duration::from_millis(700),
            0,
            now,
        )
        .err(),
        Some(CacheMissReason::ExpiredAge)
    );

    // 2. Content-epoch invalidation miss (with generous max_age so age passes first).
    pool.invalidate_user_content(WindowId(7));
    assert_eq!(
        pool.lookup_detailed(
            WindowId(7),
            1200,
            800,
            sdr(96),
            Duration::from_secs(300),
            0,
            now,
        )
        .err(),
        Some(CacheMissReason::StaleUserContent)
    );

    // 3. Close fallback ignores both age and content_epoch and selects the newest matching variant.
    let (_, hit) = pool
        .lookup_latest_for_close(WindowId(7), 1200, 800, sdr(96))
        .expect("latest valid snapshot");
    assert_eq!(**hit, "newer");
    // Size and DPI mismatches are still rejected.
    assert!(
        pool.lookup_latest_for_close(WindowId(7), 800, 600, sdr(96))
            .is_none()
    );
    assert!(
        pool.lookup_latest_for_close(WindowId(7), 1200, 800, sdr(144))
            .is_none()
    );
}

#[test]
fn lookup_detailed_reports_exact_miss_reasons_and_stale_user_content_invalidation() {
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::default();
    let t0 = Instant::now();
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            sdr(168),
            Duration::from_secs(60),
            0,
            t0
        )
        .err(),
        Some(CacheMissReason::WindowNotCached)
    );

    let mut m = mk_meta(1, 2729, 858, 168, 1, TextureValidity::Valid, t0, 10);
    m.title_hash = 0xAAA1;
    m.content_hash = 0x1111;
    assert!(pool.insert_validated(m, Rc::new("tab_a_row"), |p| Rc::strong_count(p) == 1));

    // Different size -> SizeMismatch
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            1736,
            sdr(168),
            Duration::from_secs(60),
            0xAAA1,
            t0
        )
        .err(),
        Some(CacheMissReason::SizeMismatch)
    );
    // Different DPI -> DpiMismatch
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            sdr(120),
            Duration::from_secs(60),
            0xAAA1,
            t0
        )
        .err(),
        Some(CacheMissReason::DpiMismatch)
    );
    // Different HDR color mode / white level -> ColorMismatch
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            SnapshotScale {
                dpi_x: 168,
                hdr_white_level: std::num::NonZeroU32::new(2500),
            },
            Duration::from_secs(60),
            0xAAA1,
            t0
        )
        .err(),
        Some(CacheMissReason::ColorMismatch)
    );
    // Expired age -> ExpiredAge
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            sdr(168),
            Duration::from_secs(10),
            0xAAA1,
            t0 + Duration::from_secs(20)
        )
        .err(),
        Some(CacheMissReason::ExpiredAge)
    );
    // Same tab -> Hit
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            sdr(168),
            Duration::from_secs(60),
            0xAAA1,
            t0
        )
        .ok()
        .map(|(_, p)| **p),
        Some("tab_a_row")
    );
    // Tab switched (title hash changed) -> StaleUserContent immediately!
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            sdr(168),
            Duration::from_secs(60),
            0xBBB2,
            t0
        )
        .err(),
        Some(CacheMissReason::StaleUserContent)
    );
    // User scroll/edit without title change -> invalidate_user_content marks stale!
    pool.invalidate_user_content(WindowId(1));
    assert_eq!(
        pool.lookup_detailed(
            WindowId(1),
            2729,
            858,
            sdr(168),
            Duration::from_secs(60),
            0xAAA1,
            t0
        )
        .err(),
        Some(CacheMissReason::StaleUserContent)
    );
    // Safe backdrop appearance hint is still preserved after stale-content invalidation!
    assert!(pool.window_appearance_hint(WindowId(1)).0.is_some());
}

#[test]
fn caret_blink_preserves_other_layout_variants_while_title_or_theme_shift_invalidates() {
    let mut pool = TexturePoolCore::new(TexturePoolConfig {
        max_surfaces: DEFAULT_POOL_MAX_SURFACES,
        max_bytes: DEFAULT_POOL_MAX_BYTES,
        max_variants_per_window: DEFAULT_POOL_MAX_VARIANTS,
        ttl: DEFAULT_POOL_TTL,
    });
    let t0 = Instant::now();
    let dark_bg = [15, 12, 18, 255];

    // Populate 6 distinct dual-monitor variants (col, full, row, portrait-full, portrait-split, 3-col)
    let variants = [
        (1354, 1736, 168, "col"),
        (2729, 1736, 168, "full"),
        (2729, 858, 168, "row"),
        (992, 1880, 120, "port_full"),
        (489, 1880, 120, "port_split"),
        (321, 1880, 120, "port_3col"),
    ];
    for (idx, &(w, h, dpi, tag)) in variants.iter().enumerate() {
        let mut m = mk_meta(
            7,
            w,
            h,
            dpi,
            (idx + 1) as u64,
            TextureValidity::Valid,
            t0,
            (idx + 1) as i64,
        );
        m.title_hash = 0xCAFE;
        m.dominant_bg_bgra = Some(dark_bg);
        m.baseline_edge_density = 3.2;
        m.content_hash = 0x1000 + idx as u64;
        assert!(pool.insert_validated(m, Rc::new(tag), |p| Rc::strong_count(p) == 1));
    }
    assert_eq!(pool.stats().active_entries, 6);

    // Resting snapshot with same title/theme/density (e.g. blinking caret or "32m -> 33m" tick)
    // must NOT bump content_epoch or wipe the 2729x1736 full-width variant!
    let drifted = pool.check_content_drift_and_bump_epoch(
        WindowId(7),
        1354,
        1736,
        sdr(168),
        0xCAFE,
        Some([17, 13, 19, 255]),
        3.6,
    );
    assert!(
        !drifted,
        "minor caret/timer tick must not wipe cached variants"
    );
    assert!(
        pool.lookup_detailed(
            WindowId(7),
            2729,
            1736,
            sdr(168),
            Duration::from_secs(60),
            0xCAFE,
            t0
        )
        .is_ok()
    );

    // Real theme/background jump (dark -> light page, L1 >= 24) DOES invalidate other variants!
    let theme_drifted = pool.check_content_drift_and_bump_epoch(
        WindowId(7),
        1354,
        1736,
        sdr(168),
        0xCAFE,
        Some([245, 245, 248, 255]),
        3.2,
    );
    assert!(theme_drifted);
    assert_eq!(
        pool.lookup_detailed(
            WindowId(7),
            2729,
            1736,
            sdr(168),
            Duration::from_secs(60),
            0xCAFE,
            t0
        )
        .err(),
        Some(CacheMissReason::StaleUserContent)
    );
}

#[test]
fn cross_size_density_shift_invalidates_other_variants() {
    let t0 = Instant::now();
    let mut pool = TexturePoolCore::new(TexturePoolConfig {
        max_surfaces: 4,
        max_bytes: 64 * 1024 * 1024,
        max_variants_per_window: 4,
        ttl: Duration::from_secs(60),
    });
    let dark_bg = [18, 14, 20, 255];

    let mut full = mk_meta(9, 2729, 1736, 168, 1, TextureValidity::Valid, t0, 100);
    full.title_hash = 0xBEEF;
    full.dominant_bg_bgra = Some(dark_bg);
    full.baseline_edge_density = 1.4;
    assert!(pool.insert_validated(full, Rc::new("full"), |p| Rc::strong_count(p) == 1));

    // A large structural change at a new size is still evidence that the window content
    // changed, so older size variants must be marked stale before the new capture is cached.
    assert!(pool.check_content_drift_and_bump_epoch(
        WindowId(9),
        1354,
        1736,
        sdr(168),
        0xBEEF,
        Some(dark_bg),
        4.8,
    ));
    assert_eq!(
        pool.lookup_detailed(
            WindowId(9),
            2729,
            1736,
            sdr(168),
            Duration::from_secs(60),
            0xBEEF,
            t0,
        )
        .err(),
        Some(CacheMissReason::StaleUserContent)
    );
}

#[test]
fn rejects_over_budget_and_pinned_cap_admission_without_evicting_existing_entries() {
    let t0 = Instant::now();
    let mut pool = TexturePoolCore::new(TexturePoolConfig {
        max_surfaces: 2,
        max_bytes: 16 * 1024 * 1024,
        max_variants_per_window: 1,
        ttl: Duration::from_secs(60),
    });
    // Seed one valid 4 MiB entry (1024x1024 BGRA).
    let small = mk_meta(1, 1024, 1024, 96, 1, TextureValidity::Valid, t0, 100);
    assert!(pool.insert_validated(small, "small", |_| true));
    assert_eq!(pool.stats().active_entries, 1);

    // Oversized 3840x2160 (~31.6 MiB > 16 MiB budget) MUST be rejected WITHOUT evicting `small`.
    let huge = mk_meta(2, 3840, 2160, 96, 2, TextureValidity::Valid, t0, 200);
    assert!(!pool.insert_validated(huge, "huge", |_| true));
    assert_eq!(pool.stats().active_entries, 1);
    assert_eq!(pool.stats().evictions, 0);
    assert!(
        pool.lookup(
            WindowId(1),
            1024,
            1024,
            sdr(96),
            Duration::from_secs(60),
            t0
        )
        .is_some()
    );

    // When all existing slots for a window are actively displayed (`can_evict = false`),
    // a new variant exceeding `max_variants_per_window` MUST be rejected cleanly.
    let other_variant = mk_meta(1, 800, 600, 96, 3, TextureValidity::Valid, t0, 300);
    assert!(!pool.insert_validated(other_variant, "pinned-block", |_| false));
    assert_eq!(pool.stats().active_entries, 1);

    // Reconfiguring to a lower `max_variants_per_window` MUST trim excess evictable variants.
    let mut pool2 = TexturePoolCore::new(TexturePoolConfig {
        max_surfaces: 10,
        max_bytes: 160 * 1024 * 1024,
        max_variants_per_window: 6,
        ttl: Duration::from_secs(60),
    });
    for (i, w) in [600u32, 700, 800, 900].into_iter().enumerate() {
        assert!(pool2.insert_validated(
            mk_meta(
                9,
                w,
                600,
                96,
                i as u64 + 1,
                TextureValidity::Valid,
                t0 + Duration::from_millis(i as u64),
                1000 + i as i64,
            ),
            w,
            |_| true,
        ));
    }
    assert_eq!(pool2.stats().active_entries, 4);
    pool2.reconfigure(
        TexturePoolConfig {
            max_surfaces: 10,
            max_bytes: 160 * 1024 * 1024,
            max_variants_per_window: 1,
            ttl: Duration::from_secs(60),
        },
        |_| true,
    );
    assert_eq!(pool2.stats().active_entries, 1);
    assert!(
        pool2
            .lookup(WindowId(9), 900, 600, sdr(96), Duration::from_secs(60), t0)
            .is_some()
    );
}

#[test]
fn reconfigure_keeps_exact_variant_cap_but_reserves_a_global_slot() {
    let now = Instant::now();
    let mut pool = TexturePoolCore::default();
    for (i, width) in [32, 64].into_iter().enumerate() {
        let meta = mk_meta(
            1,
            width,
            32,
            96,
            1,
            TextureValidity::Valid,
            now + Duration::from_millis(i as u64),
            i as i64,
        );
        assert!(pool.insert_validated(meta, width, |_| true));
    }
    let config = TexturePoolConfig {
        max_variants_per_window: 2,
        ..Default::default()
    };
    pool.reconfigure(config, |_| true);
    assert_eq!(pool.stats().active_entries, 2);
    assert_eq!(pool.stats().evictions, 0);

    pool.reconfigure(
        TexturePoolConfig {
            max_surfaces: 2,
            ..config
        },
        |_| true,
    );
    assert_eq!(pool.stats().active_entries, 1);
    assert_eq!(pool.stats().total_bytes, 64 * 32 * 4);
    assert_eq!(pool.stats().evictions, 1);
    assert_eq!(pool.last_evict_reason(), Some(CacheEvictReason::SurfaceCap));
}

#[cfg(windows)]
fn upload_fixture() -> (
    crate::render::d3d11::D3d11Context,
    windows::Win32::Graphics::DirectComposition::IDCompositionDesktopDevice,
    windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
) {
    use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice2, IDCompositionDesktopDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::core::Interface;

    let gpu = crate::render::d3d11::D3d11Context::new().expect("D3D11 device");
    let dxgi: IDXGIDevice = gpu.device().cast().expect("IDXGIDevice");
    let dcomp: IDCompositionDesktopDevice =
        unsafe { DCompositionCreateDevice2(&dxgi) }.expect("DComp device");
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 64,
        Height: 64,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: 0,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut tex)) }.expect("tex");
    let tex = tex.unwrap();
    (gpu, dcomp, tex)
}

#[cfg(windows)]
#[test]
fn cache_only_admission_checks_format_dimensions_and_enabled_state() {
    let mut pool = GpuTexturePool::new(TexturePoolConfig {
        max_bytes: 1024 * 1024,
        ..Default::default()
    });
    let window = WindowId(1);
    let hdr = SnapshotScale {
        hdr_white_level: std::num::NonZeroU32::new(2500),
        ..sdr(96)
    };
    assert!(pool.can_admit_cache_only(window, 512, 512, sdr(96), 4));
    assert!(pool.can_admit_cache_only(window, 512, 256, hdr, 8));
    assert!(!pool.can_admit_cache_only(window, 512, 512, hdr, 8));
    // An ordinary window on an HDR display.
    assert!(pool.can_admit_cache_only(window, 512, 512, hdr, 4));
    assert!(!pool.can_admit_cache_only(window, u32::MAX, u32::MAX, hdr, 8));
    assert!(!pool.can_admit_cache_only(window, 0, 512, sdr(96), 4));
    assert!(!pool.can_admit_cache_only(window, 512, 0, sdr(96), 4));
    pool.set_cache_enabled(false);
    assert!(!pool.can_admit_cache_only(window, 64, 64, sdr(96), 4));
}

#[cfg(windows)]
#[test]
fn pinned_window_passes_global_preflight_and_rejected_upload_remains_presentable() {
    let (gpu, dcomp, tex) = upload_fixture();
    let window = WindowId(1);
    let mut pool = GpuTexturePool::new(TexturePoolConfig {
        max_variants_per_window: 1,
        ..Default::default()
    });
    let upload = |pool: &mut GpuTexturePool, width| {
        let rect = Rect::new(0, 0, width, 64);
        pool.upload_validated(
            &gpu,
            &dcomp,
            window,
            1,
            100,
            0,
            sdr(96),
            rect,
            rect,
            Upload {
                texture: &tex,
                size: (width as u32, 64),
                is_opaque: false,
            },
            100,
            1,
            None,
            None,
            None,
            None,
            0,
            0,
        )
        .unwrap()
    };
    let pinned = upload(&mut pool, 64);
    let before = pool.stats();
    assert!(pool.can_admit_cache_only(window, 32, 64, sdr(96), 4));
    let active = upload(&mut pool, 32);
    assert_eq!(pool.stats(), before);
    assert_eq!(Rc::strong_count(&active), 1);
    let visual = unsafe { dcomp.CreateVisual() }.unwrap();
    unsafe { visual.SetContent(&**active) }.unwrap();
    let (_, cached) = pool
        .lookup(window, 64, 64, sdr(96), DESTINATION_CACHE_MAX_AGE)
        .unwrap();
    assert!(Rc::ptr_eq(&cached, &pinned));
    assert!(!Rc::ptr_eq(&active, &cached));
}

#[cfg(windows)]
#[test]
fn a_late_picture_does_not_come_back() {
    let (gpu, dcomp, tex) = upload_fixture();
    let rect = Rect::new(0, 0, 64, 64);
    let mut pool = GpuTexturePool::default();
    let window = WindowId(1);
    let upload = |pool: &mut GpuTexturePool| {
        let upload = Upload {
            texture: &tex,
            size: (64, 64),
            is_opaque: false,
        };
        pool.upload_validated(
            &gpu,
            &dcomp,
            window,
            1,
            100,
            0,
            sdr(96),
            rect,
            rect,
            upload,
            100,
            1,
            None,
            None,
            None,
            None,
            0,
            0,
        )
    };
    let first = Rc::downgrade(&upload(&mut pool).unwrap());
    assert_eq!(first.strong_count(), 1);
    assert_eq!(pool.remove_window(window), 1);
    assert_eq!(first.strong_count(), 0);
    pool.advance_generation(window, 2);
    assert!(upload(&mut pool).is_err());
    assert_eq!(pool.stats().rejected_stale_gen, 1);
}

#[cfg(windows)]
#[test]
fn reused_surface_replaces_stale_density_on_measured_zero_but_preserves_unmeasured() {
    let (gpu, dcomp, tex) = upload_fixture();
    let rect = Rect::new(0, 0, 64, 64);

    let mut pool = GpuTexturePool::new(TexturePoolConfig::default());
    let first = pool
        .upload_validated(
            &gpu,
            &dcomp,
            WindowId(1),
            1,
            100,
            0,
            sdr(96),
            rect,
            rect,
            Upload {
                texture: &tex,
                size: (64, 64),
                is_opaque: false,
            },
            100,
            1,
            None,
            None,
            Some(3.5),
            Some((1 << 8, 0)),
            11,
            22,
        )
        .expect("first upload");
    drop(first);

    // Unmeasured input (None) must preserve the existing baseline and seam mask.
    let keep = pool
        .upload_validated(
            &gpu,
            &dcomp,
            WindowId(1),
            1,
            100,
            0,
            sdr(96),
            rect,
            rect,
            Upload {
                texture: &tex,
                size: (64, 64),
                is_opaque: false,
            },
            200,
            2,
            None,
            None,
            None,
            None,
            12,
            22,
        )
        .expect("unmeasured overwrite");
    drop(keep);
    let (meta_keep, surf_keep) = pool
        .lookup_detailed(WindowId(1), 64, 64, sdr(96), Duration::from_secs(60), 22)
        .expect("lookup after None");
    assert_eq!(meta_keep.baseline_edge_density, 3.5);
    assert_eq!(meta_keep.dark_band_mask, (1 << 8, 0));
    drop(surf_keep);

    // Measured zero (Some(0.0)) and cleared mask must replace stale metadata.
    let zeroed = pool
        .upload_validated(
            &gpu,
            &dcomp,
            WindowId(1),
            1,
            100,
            0,
            sdr(96),
            rect,
            rect,
            Upload {
                texture: &tex,
                size: (64, 64),
                is_opaque: false,
            },
            300,
            3,
            None,
            None,
            Some(0.0),
            Some((0, 0)),
            13,
            22,
        )
        .expect("measured zero overwrite");
    drop(zeroed);
    let (meta_zero, _) = pool
        .lookup_detailed(WindowId(1), 64, 64, sdr(96), Duration::from_secs(60), 22)
        .expect("lookup after Some(0.0)");
    assert_eq!(meta_zero.baseline_edge_density, 0.0);
    assert_eq!(meta_zero.dark_band_mask, (0, 0));
}

#[test]
fn an_old_layout_needs_the_same_size_scale_and_title() {
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::default();
    let t0 = Instant::now();
    let mut m = mk_meta(1, 2729, 858, 168, 1, TextureValidity::Valid, t0, 10);
    m.title_hash = 0xAAA1;
    assert!(pool.insert_validated(m, Rc::new("chat"), |p| Rc::strong_count(p) == 1));
    pool.invalidate_user_content(WindowId(1));
    let later = t0 + Duration::from_secs(400);

    let mut find = |size, dpi, title| {
        pool.lookup_layout(WindowId(1), size, sdr(dpi), title, later)
            .map(|(_, payload)| **payload)
    };
    assert_eq!(find((2729, 858), 168, 0xAAA1), Some("chat"));
    assert_eq!(find((2729, 900), 168, 0xAAA1), None);
    assert_eq!(find((2729, 858), 120, 0xAAA1), None);
    assert_eq!(find((2729, 858), 168, 0xBBB2), None);
    assert_eq!(find((2729, 858), 168, 0), None, "an unknown title");
    let mut latest = |dpi, title| {
        pool.latest_layout(WindowId(1), sdr(dpi), title, later)
            .map(|(_, payload)| **payload)
    };
    assert_eq!(latest(168, 0xAAA1), Some("chat"), "at any size");
    assert_eq!(latest(120, 0xAAA1), None);
    assert_eq!(latest(168, 0xBBB2), None);

    // It still does not count as a current picture.
    let age = Duration::from_secs(600);
    assert_eq!(
        pool.lookup_detailed(WindowId(1), 2729, 858, sdr(168), age, 0xAAA1, later)
            .err(),
        Some(CacheMissReason::StaleUserContent)
    );
    assert!(!pool.has_fresh_snapshot(WindowId(1), 2729, 858, sdr(168), age, later));

    // The same layout can hold other words, so seeing it again changes nothing.
    pool.confirm(WindowId(1), (2729, 858), sdr(168), 0xAAA1, later);
    assert!(!pool.has_fresh_snapshot(WindowId(1), 2729, 858, sdr(168), age, later));
}

#[test]
fn a_current_picture_stays_fresh_while_the_window_looks_like_it() {
    let mut pool: TexturePoolCore<Rc<&'static str>> = TexturePoolCore::default();
    let t0 = Instant::now();
    let mut m = mk_meta(1, 2729, 858, 168, 1, TextureValidity::Valid, t0, 10);
    m.title_hash = 0xAAA1;
    assert!(pool.insert_validated(m, Rc::new("chat"), |p| Rc::strong_count(p) == 1));
    let (later, second) = (t0 + Duration::from_secs(400), Duration::from_secs(1));
    let fresh = |pool: &TexturePoolCore<Rc<&'static str>>| {
        pool.has_fresh_snapshot(WindowId(1), 2729, 858, sdr(168), second, later)
    };
    pool.confirm(WindowId(1), (2729, 900), sdr(168), 0xAAA1, later);
    pool.confirm(WindowId(1), (2729, 858), sdr(168), 0xBBB2, later);
    assert!(!fresh(&pool));
    pool.confirm(WindowId(1), (2729, 858), sdr(168), 0xAAA1, later);
    assert!(fresh(&pool));
}

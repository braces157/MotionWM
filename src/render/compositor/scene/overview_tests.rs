use super::overview::{Board, Hit, Pane, overview_card_pad_world, overview_label_gap_world};
use super::{Rect, WindowId};
use crate::layout::SplitAxis;
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;
use windows::Win32::Graphics::DirectComposition::IDCompositionDevice3;
use windows::core::Interface;

const fn pane(id: u32, place: Rect) -> Pane {
    Pane {
        window: WindowId(id),
        hwnd: id as isize,
        place,
        floats: false,
    }
}

fn sample_board(
    area: Rect,
    axis: SplitAxis,
    active: usize,
    workspace_names: Vec<Option<String>>,
    card_pad_world: i32,
    label_gap_world: i32,
) -> Board {
    let inset = 10;
    let first = pane(
        1,
        Rect::new(
            area.x + inset,
            area.y + inset,
            area.width / 2 - inset * 2,
            area.height - inset * 2,
        ),
    );
    let second = pane(
        2,
        Rect::new(
            area.x + area.width / 2 + inset,
            area.y + inset,
            area.width / 2 - inset * 2,
            area.height - inset * 2,
        ),
    );
    let third = pane(
        3,
        Rect::new(
            area.x + inset,
            area.y + inset,
            area.width - inset * 2,
            area.height - inset * 2,
        ),
    );
    Board {
        area,
        axis,
        active,
        workspaces: vec![vec![first, second], vec![third], vec![]],
        workspace_names,
        card_pad_world,
        label_gap_world,
        focused: Some(WindowId(1)),
        held: None,
    }
}

fn hit_at_screen(board: &Board, screen_at: (i32, i32)) -> Hit {
    let panes: Vec<_> = board
        .workspaces
        .iter()
        .enumerate()
        .flat_map(|(i, ws)| {
            ws.iter().map(move |&p| {
                let spot = board.spot_for(i, p.place, p.place, false);
                let seen = board.place_at(i, spot, p.place);
                (i, p, seen)
            })
        })
        .collect();
    let local = (screen_at.0 - board.area.x, screen_at.1 - board.area.y);
    board.hit(board.camera(false), local, &panes)
}

#[test]
fn card_pad_and_label_gap_scale_with_dpi_and_zoom() {
    assert_eq!(overview_card_pad_world(0, 0), 0);
    assert_eq!(overview_card_pad_world(96, 0), 0);
    assert_eq!(overview_card_pad_world(144, 0), 0);

    // Sub-96 DPI clamps to 96 DPI; non-zero padding scales by (dpi / 96) / ZOOM (0.5).
    assert_eq!(overview_card_pad_world(0, 6), 12);
    assert_eq!(overview_card_pad_world(96, 1), 2);
    assert_eq!(overview_card_pad_world(96, 6), 12);
    assert_eq!(overview_card_pad_world(96, 12), 24);
    assert_eq!(overview_card_pad_world(96, 48), 96);
    assert_eq!(overview_card_pad_world(144, 1), 3);
    assert_eq!(overview_card_pad_world(144, 6), 18);
    assert_eq!(overview_card_pad_world(144, 12), 36);
    assert_eq!(overview_card_pad_world(144, 48), 144);
    assert_eq!(overview_label_gap_world(0), 88);
    assert_eq!(overview_label_gap_world(96), 88);
    assert_eq!(overview_label_gap_world(144), 132);
}

#[test]
fn near_camera_keeps_active_workspace_windows_at_exact_1_to_1_coordinates() {
    let area = Rect::new(100, 50, 1000, 800);
    for axis in [SplitAxis::Vertical, SplitAxis::Horizontal] {
        for dpi in [96u32, 144] {
            for pad_px in [0u8, 12, 48] {
                let pad = overview_card_pad_world(dpi, pad_px);
                for (names, label_gap) in [
                    (vec![None, None, None], 0),
                    (
                        vec![Some("Code".into()), None, Some("Web".into())],
                        overview_label_gap_world(dpi),
                    ),
                ] {
                    for active in 0..3 {
                        let board = sample_board(area, axis, active, names.clone(), pad, label_gap);
                        let cam = board.camera(true);
                        let origin = board.origin(active);
                        assert_eq!((cam.across, cam.down), (1.0, 1.0));
                        assert_eq!(cam.x, -origin.0 as f32);
                        assert_eq!(cam.y, -origin.1 as f32);

                        let window_place = Rect::new(260, 140, 480, 620);
                        let spot = board.spot_for(active, window_place, window_place, true);
                        assert_eq!((spot.across, spot.down), (1.0, 1.0));
                        let screen_x = board.area.x as f32 + cam.x + spot.x * cam.across;
                        let screen_y = board.area.y as f32 + cam.y + spot.y * cam.down;
                        assert_eq!(
                            (screen_x, screen_y),
                            (window_place.x as f32, window_place.y as f32),
                            "axis={axis:?}, dpi={dpi}, pad_px={pad_px}, active={active}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn adjacent_padded_card_areas_never_overlap() {
    for area in [Rect::new(100, 50, 1000, 800), Rect::new(0, 0, 1000, 560)] {
        for axis in [SplitAxis::Vertical, SplitAxis::Horizontal] {
            for dpi in [96u32, 144] {
                for pad_px in [0u8, 12, 48] {
                    let pad = overview_card_pad_world(dpi, pad_px);
                    for names in [
                        vec![None, None, None],
                        vec![Some("One".into()), Some("Two".into()), None],
                    ] {
                        let board =
                            sample_board(area, axis, 0, names, pad, overview_label_gap_world(dpi));
                        let card = board.card_area();
                        assert_eq!(card, area);
                        for i in 0..2 {
                            let (ox0, oy0) = board.origin(i);
                            let (ox1, oy1) = board.origin(i + 1);
                            let cur =
                                Rect::new(card.x + ox0, card.y + oy0, card.width, card.height);
                            let next =
                                Rect::new(card.x + ox1, card.y + oy1, card.width, card.height);
                            match axis {
                                SplitAxis::Horizontal => assert!(
                                    cur.right() < next.left(),
                                    "horizontal cards overlap: {cur:?} vs {next:?}"
                                ),
                                SplitAxis::Vertical => assert!(
                                    cur.bottom() < next.top(),
                                    "vertical cards overlap: {cur:?} vs {next:?}"
                                ),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn vertical_label_gap_applies_only_when_names_are_present() {
    let short_area = Rect::new(0, 0, 1000, 560);
    let base_gap = short_area.height * 10 / 100;

    for dpi in [96u32, 144] {
        let label_gap = overview_label_gap_world(dpi);
        assert!(
            label_gap > base_gap,
            "short display test expects label_gap ({label_gap}) > base_gap ({base_gap})"
        );
        for pad_px in [0u8, 12, 48] {
            let pad = overview_card_pad_world(dpi, pad_px);

            let named = sample_board(
                short_area,
                SplitAxis::Vertical,
                0,
                vec![None, Some("Docs".into()), None],
                pad,
                label_gap,
            );
            assert!(named.has_any_name());
            let named_gap = named.pitch() - short_area.height;
            assert!(
                named_gap >= label_gap,
                "dpi={dpi}, pad_px={pad_px}: named_gap={named_gap} < label_gap={label_gap}"
            );

            let unnamed = sample_board(
                short_area,
                SplitAxis::Vertical,
                0,
                vec![None, Some("   ".into()), Some("\t\n".into())],
                pad,
                label_gap,
            );
            assert!(!unnamed.has_any_name());
            let unnamed_gap = unnamed.pitch() - short_area.height;
            assert_eq!(
                unnamed_gap, base_gap,
                "whitespace-only names must not add label_gap"
            );

            let horizontal_named = sample_board(
                Rect::new(0, 0, 560, 560),
                SplitAxis::Horizontal,
                0,
                vec![Some("Code".into()), None, None],
                pad,
                label_gap,
            );
            let horiz_gap = horizontal_named.pitch() - 560;
            assert_eq!(
                horiz_gap, base_gap,
                "label_gap must not inflate horizontal pitch"
            );
        }
    }
}

#[test]
fn inner_padding_insets_onscreen_windows_and_clears_offscreen_strip_columns() {
    let area = Rect::new(100, 50, 1920, 1080);
    let pad = overview_card_pad_world(96, 12);
    // Zero-outer-gap full-bleed on-screen window + strictly off-screen left & right strip columns.
    let onscreen = pane(1, area);
    let left_col = pane(
        2,
        Rect::new(area.x - 604, area.y + 8, 600, area.height - 16),
    );
    let right_col = pane(
        3,
        Rect::new(area.right() + 4, area.y + 8, 600, area.height - 16),
    );
    let board = Board {
        area,
        axis: SplitAxis::Vertical,
        active: 0,
        workspaces: vec![vec![left_col, onscreen, right_col]],
        workspace_names: vec![Some("Web".into())],
        card_pad_world: pad,
        label_gap_world: overview_label_gap_world(96),
        focused: Some(WindowId(1)),
        held: None,
    };

    let on_rect = board.place_at(
        0,
        board.spot_for(0, onscreen.place, onscreen.place, false),
        onscreen.place,
    );
    let left_pad = on_rect.x - area.x;
    let top_pad = on_rect.y - area.y;
    let right_pad = area.right() - on_rect.right();
    let bottom_pad = area.bottom() - on_rect.bottom();
    assert_eq!(left_pad, pad, "left inner pad: {on_rect:?}");
    assert_eq!(top_pad, pad, "top inner pad: {on_rect:?}");
    assert_eq!(right_pad, pad, "right inner pad: {on_rect:?}");
    assert_eq!(bottom_pad, pad, "bottom inner pad: {on_rect:?}");

    let left_rect = board.place_at(
        0,
        board.spot_for(0, left_col.place, left_col.place, false),
        left_col.place,
    );
    assert!(
        left_rect.right() <= area.x - pad,
        "off-screen left column must sit cleanly outside left card border: {left_rect:?} vs area.x={}",
        area.x
    );
    let right_rect = board.place_at(
        0,
        board.spot_for(0, right_col.place, right_col.place, false),
        right_col.place,
    );
    assert!(
        right_rect.x >= area.right() + pad,
        "off-screen right column must sit cleanly outside right card border: {right_rect:?} vs area.right={}",
        area.right()
    );

    // Clicking the on-screen padded window un-insets `hit.at` and `hit.grip` accurately back to
    // desktop coordinates.
    let target_pt = (area.x + 400, area.y + 300);
    let hit_on = hit_at_screen(&board, board.seen_at(0, target_pt));
    assert_eq!(
        (hit_on.workspace, hit_on.window),
        (Some(0), Some(WindowId(1)))
    );
    assert!(
        hit_on.at.0.abs_diff(target_pt.0) <= 2 && hit_on.at.1.abs_diff(target_pt.1) <= 2,
        "un-inset hit.at drift: {hit_on:?} vs {target_pt:?}"
    );
    assert!(
        hit_on.grip.0.abs_diff(400) <= 2 && hit_on.grip.1.abs_diff(300) <= 2,
        "un-inset hit.grip drift: {hit_on:?}"
    );

    // Clicking the off-screen left column hits it cleanly with exact grip & un-inset coords;
    // clicking the dark gap between it and the card border dismisses (workspace: None).
    let left_mid = (
        left_rect.x + left_rect.width / 2,
        left_rect.y + left_rect.height / 2,
    );
    let hit_left = hit_at_screen(&board, board.seen_world_at(0, left_mid));
    assert_eq!(
        (hit_left.workspace, hit_left.window),
        (Some(0), Some(WindowId(2)))
    );
    assert!(
        hit_left.grip.0.abs_diff(left_col.place.width / 2) <= 2
            && hit_left.grip.1.abs_diff(left_col.place.height / 2) <= 2,
        "off-screen hit.grip drift: {hit_left:?}"
    );
    let left_expected_at = (
        left_col.place.x + left_col.place.width / 2,
        left_col.place.y + left_col.place.height / 2,
    );
    assert!(
        hit_left.at.0.abs_diff(left_expected_at.0) <= 2
            && hit_left.at.1.abs_diff(left_expected_at.1) <= 2,
        "off-screen hit.at drift: {hit_left:?} vs {left_expected_at:?}"
    );

    let gap_mid = (area.x - pad / 2, area.y + area.height / 2);
    let hit_gap = hit_at_screen(&board, board.seen_world_at(0, gap_mid));
    assert_eq!((hit_gap.workspace, hit_gap.window), (None, None));

    // Horizontal overview must NOT push off-screen left/right panes horizontally into neighboring
    // workspace cards — off-screen clearance applies only perpendicular to `board.axis`.
    let horiz_board = Board {
        axis: SplitAxis::Horizontal,
        ..board.clone()
    };
    let horiz_right = horiz_board.place_at(
        0,
        horiz_board.spot_for(0, right_col.place, right_col.place, false),
        right_col.place,
    );
    assert!(
        horiz_right.x < right_rect.x,
        "horizontal overview must not add horizontal offscreen_shift ({horiz_right:?} vs {right_rect:?})"
    );

    // At `is_near = true`, off-screen panes also return to exact 1:1 desktop coordinates.
    let near_left = board.place_at(
        0,
        board.spot_for(0, left_col.place, left_col.place, true),
        left_col.place,
    );
    assert_eq!(near_left, left_col.place);
}

#[test]
fn hit_inside_card_padding_selects_workspace_and_outside_returns_none() {
    let area = Rect::new(100, 50, 1000, 800);
    for axis in [SplitAxis::Vertical, SplitAxis::Horizontal] {
        for dpi in [96u32, 144] {
            let pad = overview_card_pad_world(dpi, 12);
            let board = sample_board(
                area,
                axis,
                0,
                vec![Some("Code".into()), Some("Web".into()), None],
                pad,
                overview_label_gap_world(dpi),
            );
            let card = board.card_area();
            let mid_x = area.x + area.width / 2;
            let mid_y = area.y + area.height / 2;

            for ws in 0..board.workspaces.len() {
                // Midpoint of each of the four inner wallpaper padding bands selects workspace `ws`
                // with `window: None` (windows are inset inside `[area + pad .. area - pad]`).
                let band_points = [
                    ("left", (area.x + pad / 2, mid_y)),
                    ("right", (area.right() - pad / 2, mid_y)),
                    ("top", (mid_x, area.y + pad / 2)),
                    ("bottom", (mid_x, area.bottom() - pad / 2)),
                ];
                for (edge, local_pt) in band_points {
                    let found = hit_at_screen(&board, board.seen_world_at(ws, local_pt));
                    assert_eq!(
                        (found.workspace, found.window),
                        (Some(ws), None),
                        "axis={axis:?}, dpi={dpi}, ws={ws}, edge={edge}, local={local_pt:?}, hit={found:?}"
                    );
                }

                // Points 2 world px (1 screen px at ZOOM=0.5) beyond the card border miss all cards.
                let outside_points = [
                    ("left", (card.x - 2, mid_y)),
                    ("right", (card.right() + 2, mid_y)),
                    ("top", (mid_x, card.y - 2)),
                    ("bottom", (mid_x, card.bottom() + 2)),
                ];
                for (edge, local_pt) in outside_points {
                    let found = hit_at_screen(&board, board.seen_world_at(ws, local_pt));
                    assert_eq!(
                        (found.workspace, found.window),
                        (None, None),
                        "axis={axis:?}, dpi={dpi}, ws={ws}, edge={edge}, local={local_pt:?}, hit={found:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn dcomp_gaussian_blur_effect_creates_and_commits_cleanly() {
    let Ok(dev) = super::stage::SharedCompositorDevice::new() else {
        // DirectComposition or shared thumbnails unavailable in this environment.
        return;
    };
    let dcomp3: IDCompositionDevice3 = dev
        .dcomp
        .cast()
        .expect("IDCompositionDesktopDevice supports IDCompositionDevice3");
    let blur =
        unsafe { dcomp3.CreateGaussianBlurEffect() }.expect("CreateGaussianBlurEffect succeeds");
    unsafe {
        blur.SetBorderMode(D2D1_BORDER_MODE_HARD)
            .expect("SetBorderMode(D2D1_BORDER_MODE_HARD) succeeds");
        blur.SetStandardDeviation2(20.0)
            .expect("SetStandardDeviation2(20.0) succeeds");

        let parent = dev.dcomp.CreateVisual().expect("create parent visual");
        let dim = dev
            .dcomp
            .CreateEffectGroup()
            .expect("create dim effect group");
        dim.SetOpacity2(0.3).expect("set dim opacity");
        parent.SetEffect(&dim).expect("attach dim effect to parent");

        let child = dev.dcomp.CreateVisual().expect("create child visual");
        child.SetEffect(&blur).expect("attach blur effect to child");
        parent
            .AddVisual(&child, false, None)
            .expect("add blurred child to dimmed parent");

        // When Explorer's desktop shell window is present, also verify attaching a live DWM shared
        // wallpaper thumbnail beneath the Gaussian blur effect commits and completes cleanly on a
        // hidden offscreen OverviewWindow (never shown on screen).
        // Tuple drops in field order: release thumbnail and DComp target before destroying HWND.
        let hidden_target = super::stage::desktop_window().and_then(|source| {
            let area = Rect::new(
                source.1.x,
                source.1.y,
                source.1.width.min(320),
                source.1.height.min(200),
            );
            let win = crate::win32::overview_window::OverviewWindow::new(area).ok()?;
            let hwnd = windows::Win32::Foundation::HWND(win.raw_handle() as *mut _);
            let (picture, thumb) =
                super::MonitorStage::register_wallpaper(&dev, hwnd, source, area)?;
            child
                .AddVisual(&picture, false, None)
                .expect("attach shared wallpaper thumbnail under blur visual");
            let target = dev
                .dcomp
                .CreateTargetForHwnd(hwnd, true)
                .expect("create target for hidden overview window");
            target
                .SetRoot(&parent)
                .expect("set blurred dimmed root on hidden overview target");
            Some((thumb, target, win))
        });

        assert!(
            dev.dcomp.Commit().is_ok(),
            "DComp commit with Gaussian blur inside dimmed effect group succeeds"
        );
        assert!(
            dev.dcomp.WaitForCommitCompletion().is_ok(),
            "DComp WaitForCommitCompletion succeeds with Gaussian blur + shared wallpaper"
        );
        if let Some((_thumb, target, _win)) = hidden_target {
            let _ = target.SetRoot(None);
            let _ = dev.dcomp.Commit();
        }
    }
}

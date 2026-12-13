use std::time::Instant;

use motionwm::layout::dwindle::{DwindleTree, InsertionSide};
use motionwm::layout::{Direction, Rect, ResizeAxis, WindowId};

/// Reference geometry from reference/probe/hyprland-layout.txt (2729x1736, gap=20).
const HYPR_USABLE: Rect = Rect::new(0, 0, 2729, 1736);
const HYPR_GAP: i32 = 20;

fn assert_dwindle_invariants(rects: &[(WindowId, Rect)], usable: Rect) {
    for (i, &(id_a, a)) in rects.iter().enumerate() {
        assert!(!a.is_empty(), "empty rect for {id_a}");
        assert!(
            a.left() >= usable.left()
                && a.top() >= usable.top()
                && a.right() <= usable.right()
                && a.bottom() <= usable.bottom(),
            "rect {a} escapes usable {usable}"
        );
        for &(id_b, b) in &rects[(i + 1)..] {
            assert!(
                !a.overlaps(b),
                "overlap between {id_a} ({a}) and {id_b} ({b})"
            );
        }
    }
    if rects.len() == 1 {
        assert_eq!(rects[0].1, usable, "single survivor must fill usable area");
    }
}

#[test]
fn dwindle_open_1_to_4_and_remain_3_to_0_matches_hyprland_tree() {
    let mut tree = DwindleTree::new(InsertionSide::Second);
    let mut rects = Vec::new();

    // Open 1: full tile 2729x1736
    tree.open(WindowId(1), HYPR_USABLE, HYPR_GAP).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(rects, vec![(WindowId(1), Rect::new(0, 0, 2729, 1736))]);

    // Open 2: large left (1355) + right (1354) — exact match to hyprland-layout.txt
    tree.open(WindowId(2), HYPR_USABLE, HYPR_GAP).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(
        rects,
        vec![
            (WindowId(1), Rect::new(0, 0, 1355, 1736)),
            (WindowId(2), Rect::new(1375, 0, 1354, 1736)),
        ]
    );

    // Open 3: large left pane + two stacked right panes (858 + 20 + 858 = 1736) — exact match
    tree.open(WindowId(3), HYPR_USABLE, HYPR_GAP).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(
        rects,
        vec![
            (WindowId(1), Rect::new(0, 0, 1355, 1736)),
            (WindowId(2), Rect::new(1375, 0, 1354, 858)),
            (WindowId(3), Rect::new(1375, 878, 1354, 858)),
        ]
    );

    // Open 4: lower-right splits horizontally into two 667 px tiles
    tree.open(WindowId(4), HYPR_USABLE, HYPR_GAP).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(
        rects,
        vec![
            (WindowId(1), Rect::new(0, 0, 1355, 1736)),
            (WindowId(2), Rect::new(1375, 0, 1354, 858)),
            (WindowId(3), Rect::new(1375, 878, 667, 858)),
            (WindowId(4), Rect::new(2062, 878, 667, 858)),
        ]
    );

    // Remain 3: close W4 -> W3 expands back to full lower-right (1354x858)
    tree.close(WindowId(4)).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(rects.len(), 3);
    assert_eq!(rects[2], (WindowId(3), Rect::new(1375, 878, 1354, 858)));
    assert_eq!(tree.focused(), Some(WindowId(3)));

    // Remain 2: close W3 -> W2 expands to full right half (1354x1736)
    tree.close(WindowId(3)).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[1], (WindowId(2), Rect::new(1375, 0, 1354, 1736)));

    // Remain 1: close W2 -> W1 fills full usable area (2729x1736)
    tree.close(WindowId(2)).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(rects, vec![(WindowId(1), HYPR_USABLE)]);

    // Remain 0: close W1 -> empty
    tree.close(WindowId(1)).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert!(rects.is_empty());
    assert_eq!(tree.focused(), None);
}

#[test]
fn dwindle_focus_swap_and_resize() {
    let mut tree = DwindleTree::new(InsertionSide::Second);
    for id in 1..=3 {
        tree.open(WindowId(id), HYPR_USABLE, HYPR_GAP).unwrap();
    }
    // Focus is W3 (lower right). Move up -> W2, move left -> W1.
    assert_eq!(
        tree.focus_direction(Direction::Up, HYPR_USABLE, HYPR_GAP),
        Some(WindowId(2))
    );
    assert_eq!(
        tree.focus_direction(Direction::Left, HYPR_USABLE, HYPR_GAP),
        Some(WindowId(1))
    );

    // Resize W1 width +10% -> W1 grows wider than 1355.
    tree.resize(ResizeAxis::Width, 10).unwrap();
    let mut rects = Vec::new();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert!(rects[0].1.width > 1355);

    // Swap W1 and W2.
    tree.swap(WindowId(1), WindowId(2)).unwrap();
    tree.compute_rects(HYPR_USABLE, HYPR_GAP, &mut rects);
    assert_dwindle_invariants(&rects, HYPR_USABLE);
    assert_eq!(rects[0].0, WindowId(2));
}

#[test]
fn dwindle_32_windows_no_overlap_and_fast() {
    let usable = Rect::new(119, 32, 2729, 1736);
    let mut tree = DwindleTree::new(InsertionSide::Second);
    let mut rects = Vec::with_capacity(32);

    let t0 = Instant::now();
    for id in 1..=32u32 {
        tree.open(WindowId(id), usable, 8).unwrap();
        tree.compute_rects(usable, 8, &mut rects);
        assert_dwindle_invariants(&rects, usable);
        assert!(tree.focused().is_some());
    }
    let elapsed = t0.elapsed();
    assert_eq!(rects.len(), 32);
    // Even in debug mode, 32 full builds + invariant checks finish well under 50 ms.
    assert!(
        elapsed.as_millis() < 500,
        "32-window dwindle took unexpectedly long: {elapsed:?}"
    );
}

use serde::{Deserialize, Serialize};

use super::{Direction, LayoutError, Rect, ResizeAxis, SplitAxis, WindowId};

/// Default split ratio in basis points (5,000 = 50% / 50%).
pub const DEFAULT_SPLIT_RATIO_BPS: u16 = 5_000;
pub const MIN_SPLIT_RATIO_BPS: u16 = 1_000;
pub const MAX_SPLIT_RATIO_BPS: u16 = 9_000;

/// Which side of a newly created Dwindle split receives the inserted window.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsertionSide {
    /// Existing window stays first (left/top); new window goes second (right/bottom).
    #[default]
    Second,
    /// New window goes first (left/top); existing window moves second (right/bottom).
    First,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
enum DwindleNode {
    Leaf(WindowId),
    Split {
        axis: SplitAxis,
        ratio_bps: u16,
        first: Box<DwindleNode>,
        second: Box<DwindleNode>,
    },
}

impl DwindleNode {
    fn contains(&self, window: WindowId) -> bool {
        match self {
            Self::Leaf(id) => *id == window,
            Self::Split { first, second, .. } => first.contains(window) || second.contains(window),
        }
    }

    fn count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.count() + second.count(),
        }
    }

    fn first_leaf(&self) -> WindowId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    fn collect_rects(&self, area: Rect, inner_gap: i32, out: &mut Vec<(WindowId, Rect)>) {
        match self {
            Self::Leaf(id) => out.push((*id, area)),
            Self::Split {
                axis,
                ratio_bps,
                first,
                second,
            } => {
                let (r1, r2) = split_rect(area, *axis, *ratio_bps, inner_gap);
                first.collect_rects(r1, inner_gap, out);
                second.collect_rects(r2, inner_gap, out);
            }
        }
    }

    fn split_leaf(
        &mut self,
        target: WindowId,
        new_window: WindowId,
        area: Rect,
        inner_gap: i32,
        side: InsertionSide,
        forced: Option<SplitAxis>,
    ) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                let axis = forced.unwrap_or(if area.width >= area.height {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                });
                let existing = Box::new(Self::Leaf(*id));
                let inserted = Box::new(Self::Leaf(new_window));
                let (first, second) = match side {
                    InsertionSide::Second => (existing, inserted),
                    InsertionSide::First => (inserted, existing),
                };
                *self = Self::Split {
                    axis,
                    ratio_bps: DEFAULT_SPLIT_RATIO_BPS,
                    first,
                    second,
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split {
                axis,
                ratio_bps,
                first,
                second,
            } => {
                let (r1, r2) = split_rect(area, *axis, *ratio_bps, inner_gap);
                first.split_leaf(target, new_window, r1, inner_gap, side, forced)
                    || second.split_leaf(target, new_window, r2, inner_gap, side, forced)
            }
        }
    }

    /// Removes `target` from this subtree. Returns `(removed, replacement_node, fallback_focus)`.
    fn remove_leaf(self, target: WindowId) -> (bool, Option<Self>, Option<WindowId>) {
        match self {
            Self::Leaf(id) => {
                if id == target {
                    (true, None, None)
                } else {
                    (false, Some(Self::Leaf(id)), None)
                }
            }
            Self::Split {
                axis,
                ratio_bps,
                first,
                second,
            } => {
                let (removed_first, new_first, focus_first) = first.remove_leaf(target);
                if removed_first {
                    return match new_first {
                        Some(f) => {
                            let next_focus = focus_first.or_else(|| Some(second.first_leaf()));
                            (
                                true,
                                Some(Self::Split {
                                    axis,
                                    ratio_bps,
                                    first: Box::new(f),
                                    second,
                                }),
                                next_focus,
                            )
                        }
                        None => {
                            let next_focus = second.first_leaf();
                            (true, Some(*second), Some(next_focus))
                        }
                    };
                }
                let f_box = Box::new(new_first.expect("unchanged first branch"));
                let (removed_second, new_second, focus_second) = second.remove_leaf(target);
                if removed_second {
                    return match new_second {
                        Some(s) => {
                            let next_focus = focus_second.or_else(|| Some(f_box.first_leaf()));
                            (
                                true,
                                Some(Self::Split {
                                    axis,
                                    ratio_bps,
                                    first: f_box,
                                    second: Box::new(s),
                                }),
                                next_focus,
                            )
                        }
                        None => {
                            let next_focus = f_box.first_leaf();
                            (true, Some(*f_box), Some(next_focus))
                        }
                    };
                }
                (
                    false,
                    Some(Self::Split {
                        axis,
                        ratio_bps,
                        first: f_box,
                        second: Box::new(new_second.expect("unchanged second branch")),
                    }),
                    None,
                )
            }
        }
    }

    fn swap_ids(&mut self, a: WindowId, b: WindowId) {
        match self {
            Self::Leaf(id) => {
                if *id == a {
                    *id = b;
                } else if *id == b {
                    *id = a;
                }
            }
            Self::Split { first, second, .. } => {
                first.swap_ids(a, b);
                second.swap_ids(a, b);
            }
        }
    }

    /// Finds the deepest ancestor split matching `target_axis` that contains `window`
    /// and adjusts its split ratio so `window`'s side grows by `delta_bps`.
    fn resize_ancestor(
        &mut self,
        window: WindowId,
        target_axis: SplitAxis,
        delta_bps: i32,
    ) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split {
                axis,
                ratio_bps,
                first,
                second,
            } => {
                let in_first = first.contains(window);
                let in_second = !in_first && second.contains(window);
                if !in_first && !in_second {
                    return false;
                }
                let adjusted_deeper = if in_first {
                    first.resize_ancestor(window, target_axis, delta_bps)
                } else {
                    second.resize_ancestor(window, target_axis, delta_bps)
                };
                if adjusted_deeper {
                    return true;
                }
                if *axis == target_axis {
                    let signed = if in_first { delta_bps } else { -delta_bps };
                    let next = (*ratio_bps as i32 + signed)
                        .clamp(MIN_SPLIT_RATIO_BPS as i32, MAX_SPLIT_RATIO_BPS as i32)
                        as u16;
                    *ratio_bps = next;
                    return true;
                }
                false
            }
        }
    }
}

/// Optional Hyprland-style nested binary split tree (Dwindle layout, P07).
#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct DwindleTree {
    root: Option<DwindleNode>,
    focused: Option<WindowId>,
    insertion_side: InsertionSide,
}

impl DwindleTree {
    pub fn new(insertion_side: InsertionSide) -> Self {
        Self {
            root: None,
            focused: None,
            insertion_side,
        }
    }

    pub fn insertion_side(&self) -> InsertionSide {
        self.insertion_side
    }

    pub fn set_insertion_side(&mut self, side: InsertionSide) {
        self.insertion_side = side;
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, DwindleNode::count)
    }

    pub fn focused(&self) -> Option<WindowId> {
        self.focused
    }

    pub fn contains(&self, window: WindowId) -> bool {
        self.root.as_ref().is_some_and(|n| n.contains(window))
    }

    pub(crate) fn remap(&mut self, ids: &std::collections::HashMap<WindowId, WindowId>) {
        fn prune(
            node: DwindleNode,
            ids: &std::collections::HashMap<WindowId, WindowId>,
        ) -> Option<DwindleNode> {
            use DwindleNode::{Leaf, Split};
            match node {
                Leaf(id) => ids.get(&id).copied().map(Leaf),
                Split {
                    axis,
                    ratio_bps,
                    first,
                    second,
                } => match (prune(*first, ids), prune(*second, ids)) {
                    (Some(a), Some(b)) => Some(Split {
                        axis,
                        ratio_bps: ratio_bps.clamp(MIN_SPLIT_RATIO_BPS, MAX_SPLIT_RATIO_BPS),
                        first: Box::new(a),
                        second: Box::new(b),
                    }),
                    (a, b) => a.or(b),
                },
            }
        }
        self.root = self.root.take().and_then(|root| prune(root, ids));
        self.focused = self
            .focused
            .and_then(|id| ids.get(&id).copied())
            .or_else(|| self.root.as_ref().map(DwindleNode::first_leaf));
    }

    pub fn set_focus(&mut self, window: WindowId) -> Result<(), LayoutError> {
        if self.contains(window) {
            self.focused = Some(window);
            Ok(())
        } else {
            Err(LayoutError::WindowNotFound(window))
        }
    }

    pub(crate) fn replace_leaf(&mut self, old: WindowId, new: WindowId) {
        debug_assert!(self.contains(old) && !self.contains(new));
        if let Some(root) = self.root.as_mut() {
            root.swap_ids(old, new);
        }
        if self.focused == Some(old) {
            self.focused = Some(new);
        }
    }

    pub fn open(
        &mut self,
        window: WindowId,
        usable: Rect,
        inner_gap: i32,
    ) -> Result<(), LayoutError> {
        self.open_directed(window, usable, inner_gap, None)
    }

    pub(crate) fn open_directed(
        &mut self,
        window: WindowId,
        usable: Rect,
        inner_gap: i32,
        direction: Option<Direction>,
    ) -> Result<(), LayoutError> {
        let (side, axis) = match direction {
            Some(Direction::Left) => (InsertionSide::First, Some(SplitAxis::Horizontal)),
            Some(Direction::Right) => (InsertionSide::Second, Some(SplitAxis::Horizontal)),
            Some(Direction::Up) => (InsertionSide::First, Some(SplitAxis::Vertical)),
            Some(Direction::Down) => (InsertionSide::Second, Some(SplitAxis::Vertical)),
            None => (self.insertion_side, None),
        };
        if self.contains(window) {
            return Err(LayoutError::DuplicateWindow(window));
        }
        match self.root.as_mut() {
            None => {
                self.root = Some(DwindleNode::Leaf(window));
                self.focused = Some(window);
            }
            Some(root) => {
                let mut rects = Vec::with_capacity(root.count());
                root.collect_rects(usable, inner_gap, &mut rects);

                let focused_splittable = self.focused.filter(|&fw| {
                    rects
                        .iter()
                        .any(|&(id, r)| id == fw && (r.width >= 2 || r.height >= 2))
                });
                let target = focused_splittable
                    .or_else(|| {
                        rects
                            .iter()
                            .max_by_key(|&&(_, r)| (r.width as i64) * (r.height as i64))
                            .map(|&(id, _)| id)
                    })
                    .unwrap_or_else(|| root.first_leaf());

                let inserted = root.split_leaf(target, window, usable, inner_gap, side, axis);
                debug_assert!(inserted);
                self.focused = Some(window);
            }
        }
        Ok(())
    }

    pub fn close(&mut self, window: WindowId) -> Result<(), LayoutError> {
        let Some(root) = self.root.take() else {
            return Err(LayoutError::WindowNotFound(window));
        };
        let (removed, next_root, fallback_focus) = root.remove_leaf(window);
        self.root = next_root;
        if !removed {
            return Err(LayoutError::WindowNotFound(window));
        }
        if self.focused == Some(window) {
            self.focused =
                fallback_focus.or_else(|| self.root.as_ref().map(DwindleNode::first_leaf));
        }
        Ok(())
    }

    /// Reassign a permutation of the current leaves without changing splits or ratios.
    pub(crate) fn reorder(&mut self, mut slots: impl ExactSizeIterator<Item = WindowId>) {
        fn visit(node: &mut DwindleNode, slots: &mut impl Iterator<Item = WindowId>) {
            match node {
                DwindleNode::Leaf(id) => *id = slots.next().expect("one slot per leaf"),
                DwindleNode::Split { first, second, .. } => {
                    visit(first, slots);
                    visit(second, slots);
                }
            }
        }
        debug_assert_eq!(slots.len(), self.len());
        if let Some(root) = &mut self.root {
            visit(root, &mut slots);
        }
    }

    pub fn swap(&mut self, a: WindowId, b: WindowId) -> Result<(), LayoutError> {
        if !self.contains(a) {
            return Err(LayoutError::WindowNotFound(a));
        }
        if !self.contains(b) {
            return Err(LayoutError::WindowNotFound(b));
        }
        if a != b
            && let Some(root) = self.root.as_mut()
        {
            root.swap_ids(a, b);
        }
        Ok(())
    }

    pub fn resize(&mut self, axis: ResizeAxis, delta_percent: i32) -> Result<(), LayoutError> {
        let Some(focused) = self.focused else {
            return Err(LayoutError::NoFocusedWindow);
        };
        let target_axis = match axis {
            ResizeAxis::Width => SplitAxis::Horizontal,
            ResizeAxis::Height => SplitAxis::Vertical,
        };
        if let Some(root) = self.root.as_mut() {
            root.resize_ancestor(focused, target_axis, delta_percent * 100);
        }
        Ok(())
    }

    /// Moves focus spatially to the nearest tile strictly in `direction`, preferring
    /// edge-adjacent candidates that overlap on the perpendicular axis.
    pub fn focus_direction(
        &mut self,
        direction: Direction,
        usable: Rect,
        inner_gap: i32,
    ) -> Option<WindowId> {
        let current = self.focused?;
        let mut rects = Vec::with_capacity(self.len());
        self.compute_rects(usable, inner_gap, &mut rects);
        let (_, cur_rect) = rects.iter().copied().find(|&(id, _)| id == current)?;
        let (_, next) = rects
            .into_iter()
            .filter_map(|(id, rect)| Some((directional_score(cur_rect, rect, direction)?, id)))
            .min_by_key(|&(score, _)| score)?;
        self.focused = Some(next);
        Some(next)
    }

    pub fn compute_rects(&self, usable: Rect, inner_gap: i32, out: &mut Vec<(WindowId, Rect)>) {
        out.clear();
        if let Some(root) = &self.root
            && !usable.is_empty()
        {
            root.collect_rects(usable, inner_gap, out);
        }
    }
}

/// Rank a neighbor by perpendicular overlap, then edge distance and center alignment.
pub(crate) fn directional_score(
    cur_rect: Rect,
    rect: Rect,
    direction: Direction,
) -> Option<(u8, i64, i64)> {
    let cur_cx = cur_rect.center_x_2x();
    let cur_cy = cur_rect.center_y_2x();
    let (strictly_in_dir, edge_gap, perp_overlap, cross_dist) = match direction {
        Direction::Left => (
            rect.right() <= cur_rect.left(),
            (cur_rect.left() - rect.right()) as i64,
            rect.top() < cur_rect.bottom() && cur_rect.top() < rect.bottom(),
            (rect.center_y_2x() - cur_cy).abs(),
        ),
        Direction::Right => (
            rect.left() >= cur_rect.right(),
            (rect.left() - cur_rect.right()) as i64,
            rect.top() < cur_rect.bottom() && cur_rect.top() < rect.bottom(),
            (rect.center_y_2x() - cur_cy).abs(),
        ),
        Direction::Up => (
            rect.bottom() <= cur_rect.top(),
            (cur_rect.top() - rect.bottom()) as i64,
            rect.left() < cur_rect.right() && cur_rect.left() < rect.right(),
            (rect.center_x_2x() - cur_cx).abs(),
        ),
        Direction::Down => (
            rect.top() >= cur_rect.bottom(),
            (rect.top() - cur_rect.bottom()) as i64,
            rect.left() < cur_rect.right() && cur_rect.left() < rect.right(),
            (rect.center_x_2x() - cur_cx).abs(),
        ),
    };
    strictly_in_dir.then_some((u8::from(!perp_overlap), edge_gap, cross_dist))
}

/// Splits `area` into two non-overlapping rectangles separated by `inner_gap`.
/// Uses half-up rounding (`+ 5000 / 10000`) so a 50/50 split of odd span `2709`
/// yields `1355` and `1354`, matching the Hyprland reference recording exactly.
pub(crate) fn split_rect(
    area: Rect,
    axis: SplitAxis,
    ratio_bps: u16,
    inner_gap: i32,
) -> (Rect, Rect) {
    let span = match axis {
        SplitAxis::Horizontal => area.width,
        SplitAxis::Vertical => area.height,
    };
    let effective_gap = if inner_gap > 0 && span > inner_gap + 2 {
        inner_gap
    } else {
        0
    };
    let available = (span - effective_gap).max(0) as u64;
    let first_span = ((available * ratio_bps as u64 + 5_000) / 10_000) as i32;
    let second_span = (available as i32).saturating_sub(first_span);

    match axis {
        SplitAxis::Horizontal => (
            Rect::new(area.x, area.y, first_span, area.height),
            Rect::new(
                area.x
                    .saturating_add(first_span)
                    .saturating_add(effective_gap),
                area.y,
                second_span,
                area.height,
            ),
        ),
        SplitAxis::Vertical => (
            Rect::new(area.x, area.y, area.width, first_span),
            Rect::new(
                area.x,
                area.y
                    .saturating_add(first_span)
                    .saturating_add(effective_gap),
                area.width,
                second_span,
            ),
        ),
    }
}

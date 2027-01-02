//! Columns on a strip that is longer than the display.
//!
//! Every column has a width of its own. A new one opens next to the focused one and moves the
//! rest of the strip on, so no other window changes its size. The display shows the part of the
//! strip where the focused column is. A column can have several tiles above each other.
//!
//! `equal_tiles` stays the only list of the tiles, one column after the other. On a portrait
//! display the strip goes down: its columns are rows there, and their width is a height.

use std::ops::Range;

use super::*;
use crate::input::WheelArea;

/// The whole display. Widths are parts of it.
pub(super) const WHOLE: u16 = 10_000;
/// No column gets narrower than this.
const NARROWEST: u16 = 1_000;
/// One does not see less than this of a tile. It would only look like a mistake.
const LEAST_PART_PX: i32 = 4;
/// Some bars draw a frame around the display that is not wider than this. Hidden columns wait
/// outside of it, and they come in from there.
const FRAME_LOGICAL_PX: u32 = 16;

/// How wide a column is.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub(super) struct ColumnWidth {
    /// Nothing for the width of a new column.
    #[serde(default)]
    share: Option<u16>,
    /// It takes the whole display for now, and comes back to its share.
    #[serde(default)]
    fills: bool,
}

impl ColumnWidth {
    fn is_whole(self) -> bool {
        self.fills || self.share == Some(WHOLE)
    }

    /// Its part of the display, if new columns take `usual`.
    fn share_or(self, usual: u16) -> u16 {
        if self.fills {
            WHOLE
        } else {
            self.share.unwrap_or(usual)
        }
    }
}

/// What the user wants to do with the focused column.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ColumnChange {
    NextWidth,
    PreviousWidth,
    /// In percent of the display.
    Width(u8),
    /// The whole display, or back to the width before.
    Fill,
    /// Grow into the remaining viewport space not occupied by other fully visible columns.
    Expand,
    Center,
    ToggleTabbed,
    FocusFirst,
    FocusLast,
    MoveFirst,
    MoveLast,
}

/// How the strip of a workspace behaves.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) struct StripOptions {
    pub axis: SplitAxis,
    /// The width of new columns.
    pub share: u16,
    /// A column that is alone takes the whole display.
    pub fills_alone: bool,
    /// The focused column always lies in the middle.
    pub centers: bool,
    /// Nothing scrolls for now.
    pub holds: bool,
}

impl Default for StripOptions {
    fn default() -> Self {
        Self {
            axis: SplitAxis::Horizontal,
            share: WHOLE / 2,
            fills_alone: true,
            centers: false,
            holds: false,
        }
    }
}

/// Which part of the strip the display shows, and what the strip was like when that was decided.
#[derive(Clone, Debug, Default)]
pub(super) struct View {
    /// How far the display has scrolled.
    at: i32,
    order: Vec<(WindowId, bool)>,
    /// The display shows the whole column of this window.
    kept: Option<WindowId>,
    /// Where that column began on the strip.
    start: i32,
    /// This window stays in the middle until another one gets the focus.
    centered: Option<WindowId>,
    /// Suppresses `strip.centers` for this window until another one gets the focus
    /// (e.g. after `column --expand` preserves visible neighbors alongside it).
    uncentered: Option<WindowId>,
}

impl View {
    pub(super) fn replace(&mut self, old: WindowId, new: WindowId) {
        if self.kept == Some(old) {
            self.kept = Some(new);
        }
        if self.centered == Some(old) {
            self.centered = Some(new);
        }
        if self.uncentered == Some(old) {
            self.uncentered = Some(new);
        }
        for (id, _) in &mut self.order {
            if *id == old {
                *id = new;
            }
        }
    }

    pub(super) fn detach(&mut self, id: WindowId) {
        if self.kept == Some(id) {
            self.kept = None;
        }
        if self.centered == Some(id) {
            self.centered = None;
        }
        if self.uncentered == Some(id) {
            self.uncentered = None;
        }
        self.order.retain(|&(w, _)| w != id);
    }

    pub(super) fn fold(&mut self, removed: &[WindowId], kept_id: WindowId) {
        if self.kept.is_some_and(|w| removed.contains(&w)) {
            self.kept = Some(kept_id);
        }
        if self.centered.is_some_and(|w| removed.contains(&w)) {
            self.centered = Some(kept_id);
        }
        if self.uncentered.is_some_and(|w| removed.contains(&w)) {
            self.uncentered = Some(kept_id);
        }
        let mut emitted = false;
        self.order.retain_mut(|entry| {
            let in_column = entry.0 == kept_id || removed.contains(&entry.0);
            if !in_column {
                return true;
            }
            if emitted {
                return false;
            }
            emitted = true;
            *entry = (kept_id, false);
            true
        });
    }
}

/// A column with its place on the strip.
struct Column {
    tiles: Range<usize>,
    start: i32,
    length: i32,
}

impl Column {
    const fn end(&self) -> i32 {
        self.start + self.length
    }
}

/// All tiles on the strips that the displays show, also those that one does not see. These lie
/// outside of the display.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Strips {
    pub tiles: Vec<TilePlacement>,
    /// These would lie on another display as well. Only a picture shows the part of them that
    /// belongs here.
    pub pictures: Vec<WindowId>,
}

impl Strips {
    pub fn on(&self, monitor: usize) -> impl Iterator<Item = &TilePlacement> {
        self.tiles.iter().filter(move |t| t.monitor == monitor)
    }

    pub fn is_picture(&self, window: WindowId) -> bool {
        self.pictures.contains(&window)
    }
}

/// How one sees a tile of a strip.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum Part {
    Window,
    Picture,
    Nothing,
}

/// Which sides of a display a strip leaves it at.
const fn ends(axis: SplitAxis) -> [Direction; 2] {
    match axis {
        SplitAxis::Horizontal => [Direction::Left, Direction::Right],
        SplitAxis::Vertical => [Direction::Up, Direction::Down],
    }
}

/// Puts a tile somewhere else on its strip.
fn moved_to(rect: Rect, axis: SplitAxis, start: i32) -> Rect {
    match axis {
        SplitAxis::Horizontal => Rect { x: start, ..rect },
        SplitAxis::Vertical => Rect { y: start, ..rect },
    }
}

impl EqualTile {
    pub(super) fn new(id: WindowId) -> Self {
        Self {
            id,
            weight: DEFAULT_TILE_WEIGHT,
            below: false,
            width: ColumnWidth::default(),
        }
    }
}

impl AuthoritativeWorkspace {
    pub(super) fn scrolls(&self) -> bool {
        self.mode == LayoutMode::Scrolling
    }

    /// The axis along which its tiles follow each other.
    pub(super) fn axis(&self) -> SplitAxis {
        if self.scrolls() {
            self.strip.axis
        } else {
            self.mode.axis()
        }
    }

    /// The tiles of each column.
    pub(super) fn columns(&self) -> Vec<Range<usize>> {
        let mut columns: Vec<Range<usize>> = Vec::new();
        for (i, tile) in self.equal_tiles.iter().enumerate() {
            match columns.last_mut() {
                Some(column) if tile.below => column.end = i + 1,
                _ => columns.push(i..i + 1),
            }
        }
        columns
    }

    /// The tiles in the same column as this one.
    pub(super) fn column_of(&self, index: usize) -> Range<usize> {
        let mut start = index;
        while start > 0 && self.equal_tiles[start].below {
            start -= 1;
        }
        let rest = self.equal_tiles[index + 1..].iter();
        start..index + 1 + rest.take_while(|t| t.below).count()
    }

    pub(super) fn index_of(&self, id: WindowId) -> Option<usize> {
        self.equal_tiles.iter().position(|t| t.id == id)
    }

    fn focused_tile(&self) -> Option<usize> {
        self.index_of(self.focused_window?)
    }

    /// The tile that the user worked in last. It has the focus, unless a floating window has.
    pub(super) fn last_used_tile(&self) -> Option<usize> {
        let last = || self.history.iter().find_map(|&id| self.index_of(id));
        self.focused_tile().or_else(last)
    }

    /// The tile of a column that the user worked in last.
    fn last_used_in(&self, column: Range<usize>) -> WindowId {
        let tiles = &self.equal_tiles[column];
        let used = |t: &&EqualTile| self.history.iter().position(|&w| w == t.id);
        let last = tiles.iter().min_by_key(|t| used(t).unwrap_or(usize::MAX));
        last.expect("a column has tiles").id
    }

    /// The window that gets the focus after one in this column has gone.
    pub(super) fn heir_in(&self, column: Range<usize>) -> Option<WindowId> {
        if self.equal_tiles.is_empty() {
            return None;
        }
        let rest = column.start..column.end - 1;
        Some(self.last_used_in(if rest.is_empty() {
            self.column_of(column.start.saturating_sub(1))
        } else {
            rest
        }))
    }

    /// Takes a tile out of the list. The next one leads the column then.
    pub(super) fn take_tile(&mut self, index: usize) -> EqualTile {
        let column = self.column_of(index);
        let width = self.equal_tiles[column.start].width;
        let mut tile = self.equal_tiles.remove(index);
        if column.len() > 1 && index == column.start {
            let next = &mut self.equal_tiles[index];
            next.below = false;
            next.width = width;
        }
        if column.len() == 2 {
            self.equal_tiles[column.start].weight = DEFAULT_TILE_WEIGHT;
        }
        tile.below = false;
        tile.width = width;
        tile
    }

    /// Keeps some tiles, and the columns that they are in.
    pub(super) fn keep_tiles(&mut self, mut keep: impl FnMut(&mut EqualTile) -> bool) {
        // The first tile of a column that is gone leaves its place to the next one.
        let mut heir = None;
        self.equal_tiles.retain_mut(|tile| {
            if !tile.below {
                heir = None;
            }
            let width = tile.width;
            let leads = !tile.below;
            if !keep(tile) {
                heir = heir.or(leads.then_some(width));
                return false;
            }
            if let Some(width) = heir.take() {
                tile.below = false;
                tile.width = width;
            }
            true
        });
    }

    /// Where a new window goes: behind the column of the focused one.
    pub(super) fn slot_for_new(&self) -> usize {
        let tile = self.last_used_tile();
        tile.map_or(self.equal_tiles.len(), |i| self.column_of(i).end)
    }

    /// The other layouts follow the order of the strip.
    fn follow_order(&mut self) {
        self.dwindle.reorder(self.equal_tiles.iter().map(|t| t.id));
    }

    /// Gives a tile a column of its own, before or behind the column of another one.
    fn part_from(&mut self, id: WindowId, other: WindowId, behind: bool, width: ColumnWidth) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let parting_column = self.column_of(index).len() > 1;
        let mut tile = self.take_tile(index);
        tile.weight = DEFAULT_TILE_WEIGHT;
        if parting_column {
            tile.width = width;
        }
        let column = self.index_of(other).map(|i| self.column_of(i));
        let at = column.map_or(
            self.equal_tiles.len(),
            |c| {
                if behind { c.end } else { c.start }
            },
        );
        self.equal_tiles.insert(at, tile);
        self.follow_order();
    }

    /// Puts a tile into the column of another one, before or behind that.
    fn join(&mut self, id: WindowId, other: WindowId, behind: bool) {
        if id == other || self.index_of(other).is_none() {
            return;
        }
        let Some(mut tile) = self.index_of(id).map(|i| self.take_tile(i)) else {
            return;
        };
        let at = self.index_of(other).expect("another tile");
        let column = self.column_of(at);
        if column.len() == 1 {
            self.equal_tiles[at].weight = DEFAULT_TILE_WEIGHT;
        }
        tile.weight = DEFAULT_TILE_WEIGHT;
        let to = at + usize::from(behind);
        tile.below = to > column.start;
        if !tile.below {
            let next = &mut self.equal_tiles[at];
            tile.width = next.width;
            next.below = true;
        }
        self.equal_tiles.insert(to, tile);
        self.follow_order();
    }

    /// Puts a tile next to a side of another one. Along the strip it gets a column of its own.
    pub(super) fn put_beside(
        &mut self,
        id: WindowId,
        other: WindowId,
        side: Direction,
        width: ColumnWidth,
    ) {
        let (axis, behind) = side.along();
        if axis == self.strip.axis {
            self.part_from(id, other, behind, width);
        } else {
            self.join(id, other, behind);
        }
    }

    /// The column before or behind the focused one.
    fn next_column(&self, behind: bool) -> Option<Range<usize>> {
        let column = self.column_of(self.focused_tile()?);
        let tile = if behind {
            column.end
        } else {
            column.start.checked_sub(1)?
        };
        (tile < self.equal_tiles.len()).then(|| self.column_of(tile))
    }

    /// The tile before or behind the focused one in its column.
    fn next_in_column(&self, behind: bool) -> Option<usize> {
        let index = self.focused_tile()?;
        let tile = if behind {
            index + 1
        } else {
            index.checked_sub(1)?
        };
        self.column_of(index).contains(&tile).then_some(tile)
    }

    /// The window that gets the focus in this direction.
    pub(super) fn strip_neighbor(&self, direction: Direction) -> Option<WindowId> {
        let (axis, behind) = direction.along();
        if axis == self.strip.axis {
            self.next_column(behind).map(|c| self.last_used_in(c))
        } else {
            self.next_in_column(behind).map(|i| self.equal_tiles[i].id)
        }
    }

    /// Moves the focused column along the strip, or the focused tile within its column.
    pub(super) fn move_on_strip(&mut self, direction: Direction) -> bool {
        let (axis, behind) = direction.along();
        let Some(index) = self.focused_tile() else {
            return false;
        };
        if axis == self.strip.axis {
            let Some(next) = self.next_column(behind) else {
                return false;
            };
            let column = self.column_of(index);
            let both = column.start.min(next.start)..column.end.max(next.end);
            let first = if behind { column.len() } else { next.len() };
            self.equal_tiles[both].rotate_left(first);
        } else {
            let Some(next) = self.next_in_column(behind) else {
                return false;
            };
            // Each place keeps its size.
            let other = self.equal_tiles[next].id;
            self.equal_tiles[next].id = self.equal_tiles[index].id;
            self.equal_tiles[index].id = other;
        }
        self.follow_order();
        true
    }

    /// Takes the focused tile out of its column. If it is alone there, it goes into the next
    /// column.
    pub(super) fn join_or_part(
        &mut self,
        behind: bool,
        usable: Rect,
        inner_gap: i32,
        width: ColumnWidth,
    ) {
        let Some(index) = self.focused_tile() else {
            return;
        };
        let (id, column) = (self.equal_tiles[index].id, self.column_of(index));
        let centered = self.view.centered == Some(id);
        if column.len() > 1 {
            let other = column.start + usize::from(index == column.start);
            self.part_from(id, self.equal_tiles[other].id, behind, width);
        } else if self.stacks.iter().any(|s| s[0] == id) {
            let col_start = column.start;
            self.detach_member(id);
            if centered {
                self.view.centered = Some(id);
            }
            let heir = self.equal_tiles[col_start].id;
            self.equal_tiles.insert(
                col_start + usize::from(behind),
                EqualTile {
                    width,
                    ..EqualTile::new(id)
                },
            );
            let _ = self.dwindle.set_focus(heir);
            let _ = self.dwindle.open_directed(id, usable, inner_gap, None);
            self.follow_order();
            let _ = self.dwindle.set_focus(id);
            self.set_focus(Some(id));
        } else if let Some(next) = self.next_column(behind) {
            let target = self.equal_tiles[next.start].id;
            if next.len() == 1
                && id != target
                && let Some(pos) = self.stacks.iter().position(|s| s[0] == target)
            {
                self.stacks[pos].insert(0, id);
                self.take_tile(index);
                let _ = self.dwindle.close(id);
                self.view.detach(id);
                self.replace_slot(target, id);
                if centered {
                    self.view.centered = Some(id);
                }
                self.follow_order();
                self.set_focus(Some(id));
                let _ = self.dwindle.set_focus(id);
            } else {
                self.join(id, self.equal_tiles[next.end - 1].id, true);
            }
        }
    }

    /// Returns the column width of `id` if it is tiled or belongs to a tabbed stack.
    pub(super) fn column_width_of(&self, id: WindowId) -> Option<ColumnWidth> {
        let slot_id = self
            .stacks
            .iter()
            .find(|s| s.contains(&id))
            .map_or(id, |s| s[0]);
        let idx = self.index_of(slot_id)?;
        Some(self.equal_tiles[self.column_of(idx).start].width)
    }

    /// Returns the column width of `id` when it is the sole occupant of its column on a scrolling
    /// workspace (neither sharing a vertical column nor belonging to a tabbed stack).
    pub(super) fn sole_tile_width(&self, id: WindowId) -> Option<ColumnWidth> {
        if !self.scrolls() || self.stacks.iter().any(|s| s.contains(&id)) {
            return None;
        }
        let idx = self.index_of(id)?;
        let col = self.column_of(idx);
        (col.len() == 1).then(|| self.equal_tiles[col.start].width)
    }

    /// Captures `id`'s live column width into `ManagedWindow::tiled_width` when `id` is alone in
    /// its column, preserving its pre-stack width when it is stacked or tabbed.
    pub(super) fn record_sole_tile_width(&self, windows: &mut Windows, id: WindowId) {
        if let Some(width) = self.sole_tile_width(id)
            && let Some(win) = windows.get_mut(&id)
        {
            win.tiled_width = width;
        }
    }

    /// Copies the width of the column containing `head` to every window in that column
    /// (both vertical tiles and tabbed stack members).
    pub(super) fn sync_column_width(&self, windows: &mut Windows, head: usize) {
        let col = self.column_of(head);
        let width = self.equal_tiles[col.start].width;
        for tile in &self.equal_tiles[col] {
            if let Some(win) = windows.get_mut(&tile.id) {
                win.tiled_width = width;
            }
            if let Some(stack) = self.stacks.iter().find(|s| s[0] == tile.id) {
                for &member in &stack[1..] {
                    if let Some(win) = windows.get_mut(&member) {
                        win.tiled_width = width;
                    }
                }
            }
        }
    }

    pub(super) fn sync_focused_column_width(&self, windows: &mut Windows) {
        if let Some(index) = self.focused_tile() {
            self.sync_column_width(windows, index);
        }
    }

    pub(super) fn sync_all_column_widths(&self, windows: &mut Windows) {
        for col in self.columns() {
            self.sync_column_width(windows, col.start);
        }
    }

    /// Seeds `ManagedWindow::tiled_width` from non-default column widths regardless of whether
    /// `self` currently scrolls, without letting default widths overwrite a previously seeded width.
    pub(super) fn seed_column_widths(&self, windows: &mut Windows) {
        for col in self.columns() {
            if self.equal_tiles[col.start].width != ColumnWidth::default() {
                self.sync_column_width(windows, col.start);
            }
        }
    }

    /// Folds the focused column into one tabbed stack, or untabs a single tabbed column back
    /// into vertical tiles.
    pub(super) fn toggle_column_tabbed(&mut self, usable: Rect, inner_gap: i32) {
        let Some(index) = self.focused_tile() else {
            return;
        };
        let column = self.column_of(index);
        let focused_id = self.equal_tiles[index].id;
        let col_width = self.equal_tiles[column.start].width;
        if column.len() > 1 {
            let mut members = Vec::with_capacity(column.len());
            let mut removed_slots = Vec::with_capacity(column.len() - 1);
            for tile in &self.equal_tiles[column.clone()] {
                if let Some(pos) = self.stacks.iter().position(|s| s[0] == tile.id) {
                    members.extend(self.stacks.swap_remove(pos));
                } else {
                    members.push(tile.id);
                }
                if tile.id != focused_id {
                    removed_slots.push(tile.id);
                }
            }
            if let Some(pos) = members.iter().position(|&id| id == focused_id) {
                members.rotate_left(pos);
            }
            self.equal_tiles.splice(
                column,
                [EqualTile {
                    id: focused_id,
                    weight: DEFAULT_TILE_WEIGHT,
                    below: false,
                    width: col_width,
                }],
            );
            for &id in &removed_slots {
                let _ = self.dwindle.close(id);
                super::workspace::replace_dedup(&mut self.recent_focus, id, focused_id);
                super::workspace::replace_dedup(&mut self.history, id, focused_id);
            }
            self.view.fold(&removed_slots, focused_id);
            self.follow_order();
            let _ = self.dwindle.set_focus(focused_id);
            self.stacks.push(members);
            self.set_focus(Some(focused_id));
        } else {
            let Some(stack_pos) = self.stacks.iter().position(|s| s[0] == focused_id) else {
                return;
            };
            let members = self.stacks.swap_remove(stack_pos);
            self.equal_tiles[column.start] = EqualTile {
                id: focused_id,
                weight: DEFAULT_TILE_WEIGHT,
                below: false,
                width: col_width,
            };
            for (offset, &id) in members[1..].iter().enumerate() {
                self.equal_tiles.insert(
                    column.start + 1 + offset,
                    EqualTile {
                        id,
                        weight: DEFAULT_TILE_WEIGHT,
                        below: true,
                        width: ColumnWidth::default(),
                    },
                );
            }
            for &id in &members[1..] {
                let _ = self.dwindle.set_focus(focused_id);
                let _ = self.dwindle.open_directed(id, usable, inner_gap, None);
            }
            self.follow_order();
            let _ = self.dwindle.set_focus(focused_id);
            self.set_focus(Some(focused_id));
        }
    }

    /// Whether the focused tile shares its column.
    pub(super) fn has_company(&self) -> bool {
        let index = self.focused_tile();
        index.is_some_and(|i| self.column_of(i).len() > 1)
    }

    /// Whether its only tile takes the whole display.
    pub(super) fn fills_display(&self) -> bool {
        let is_whole = |tile: &EqualTile| tile.width.share_or(self.strip.share) == WHOLE;
        !self.equal_tiles.is_empty()
            && (self.mode == LayoutMode::Monocle
                || (self.equal_tiles.len() == 1
                    && (!self.scrolls()
                        || self.strip.fills_alone
                        || is_whole(&self.equal_tiles[0]))))
    }

    /// The columns with their places on the strip, for a display with this much space.
    fn lay_columns(&self, windows: &Windows, space: i32, gap: i32) -> Vec<Column> {
        let columns = self.columns();
        let is_alone = columns.len() == 1 && self.strip.fills_alone;
        let least = |tile: &EqualTile| {
            let (width, height) = windows.get(&tile.id).and_then(|w| w.min_size)?;
            Some(match self.strip.axis {
                SplitAxis::Horizontal => width,
                SplitAxis::Vertical => height,
            })
        };
        let mut total_share: u32 = 0;
        let mut entries: Vec<(Range<usize>, i32, i32, bool)> = Vec::with_capacity(columns.len());
        for tiles in columns {
            let width = self.equal_tiles[tiles.start].width;
            let share = if is_alone {
                WHOLE
            } else {
                width.share_or(self.strip.share)
            };
            total_share += u32::from(share);
            // Rounded down, so columns that fill the display together never need more.
            let wanted = i64::from(space + gap) * i64::from(share) / i64::from(WHOLE);
            let needed = self.equal_tiles[tiles.clone()]
                .iter()
                .filter_map(least)
                .max()
                .unwrap_or(1)
                .min(space)
                .max(1);
            let length = (wanted as i32 - gap).max(needed).min(space).max(1);
            entries.push((tiles, length, needed, !width.fills));
        }

        // When all columns are intended to fit on one display (sum of shares <= 100%, including
        // columns explicitly cycled to 50% via column --width) but one or more grew past their
        // share for an app's minimum size, borrow the excess from sibling columns that still have
        // slack above their own minimum size.
        let total_gaps = gap * entries.len().saturating_sub(1) as i32;
        let total_len: i32 = entries.iter().map(|e| e.1).sum::<i32>() + total_gaps;
        if entries.len() > 1 && total_share <= u32::from(WHOLE) && total_len > space {
            let mut overflow = total_len - space;
            let min_floor =
                (i64::from(space + gap) * i64::from(NARROWEST) / i64::from(WHOLE)) as i32 - gap;
            let total_slack: i32 = entries
                .iter()
                .filter(|e| e.3)
                .map(|e| (e.1 - e.2.max(min_floor).max(1)).max(0))
                .sum();
            if total_slack >= overflow && total_slack > 0 {
                let mut remaining_slack = total_slack;
                for entry in &mut entries {
                    if !entry.3 || overflow == 0 {
                        continue;
                    }
                    let floor = entry.2.max(min_floor).max(1);
                    let slack = (entry.1 - floor).max(0);
                    if slack == 0 {
                        continue;
                    }
                    let take = if slack >= remaining_slack {
                        overflow
                    } else {
                        ((i64::from(overflow) * i64::from(slack)) / i64::from(remaining_slack))
                            as i32
                    }
                    .min(slack)
                    .min(overflow);
                    entry.1 -= take;
                    overflow -= take;
                    remaining_slack -= slack;
                }
            }
        }

        let mut start = 0;
        entries
            .into_iter()
            .map(|(tiles, length, _, _)| {
                let column = Column {
                    tiles,
                    start,
                    length,
                };
                start += length + gap;
                column
            })
            .collect()
    }

    /// Whether this is the same strip as before, except for tiles that are gone.
    fn has_only_lost_tiles(&self) -> bool {
        let mut before = self.view.order.iter();
        let mut tiles = self.equal_tiles.iter();
        tiles.all(|t| before.any(|&b| b == (t.id, t.below)))
    }

    /// How far the display has to scroll. It stays where it is as long as the column that the
    /// user works in is completely on it.
    fn scroll_for(&self, columns: &[Column], space: i32) -> i32 {
        let Some(last) = columns.last() else {
            return 0;
        };
        let mut at = self.view.at;
        if self.strip.holds {
            return at;
        }
        if let Some((window, column)) = self.column_in_use(columns) {
            if (self.strip.centers && self.view.uncentered != Some(window))
                || self.view.centered == Some(window)
            {
                return column.start - (space - column.length) / 2;
            }
            // Something before it has gone. The user looks at this one.
            if self.view.kept == Some(window) && self.has_only_lost_tiles() {
                at += column.start - self.view.start;
            }
            // Its beginning counts if a bar leaves no room for all of it.
            at = at.max(column.end() - space).min(column.start);
        }
        // Nothing stays empty while there is more to show.
        at.min(last.end() - space).max(0)
    }

    fn column_in_use<'a>(&self, columns: &'a [Column]) -> Option<(WindowId, &'a Column)> {
        let tile = self.last_used_tile()?;
        let column = columns.iter().find(|c| c.tiles.contains(&tile))?;
        Some((self.equal_tiles[tile].id, column))
    }

    /// Notes what the display shows of the strip.
    pub(super) fn settle_view(&mut self, windows: &Windows, (space, gap): (i32, i32)) {
        let columns = self.lay_columns(windows, space, gap);
        self.note_view(&columns, self.scroll_for(&columns, space));
        let tiles = &self.equal_tiles;
        self.history.retain(|w| tiles.iter().any(|t| t.id == *w));
        if let Some(id) = self.view.kept {
            self.history.retain(|&w| w != id);
            self.history.insert(0, id);
        }
    }

    fn note_view(&mut self, columns: &[Column], at: i32) {
        let (kept, start) = self
            .column_in_use(columns)
            .map(|(window, column)| (window, column.start))
            .unzip();
        self.view = View {
            at,
            order: self.equal_tiles.iter().map(|t| (t.id, t.below)).collect(),
            kept,
            start: start.unwrap_or(0),
            centered: self.view.centered.filter(|_| self.view.centered == kept),
            uncentered: self
                .view
                .uncentered
                .filter(|_| self.view.uncentered == kept),
        };
    }

    /// The places of all tiles, also of those outside of the display.
    pub(super) fn emit_strip(
        &self,
        windows: &Windows,
        area: Rect,
        gap: i32,
        mut emit: impl FnMut(WindowId, Rect),
    ) {
        let axis = self.strip.axis;
        let (from, to) = area.span(axis);
        let columns = self.lay_columns(windows, to - from, gap);
        let from = from - self.scroll_for(&columns, to - from);
        for column in columns {
            let (width, height) = match axis {
                SplitAxis::Horizontal => (column.length, area.height),
                SplitAxis::Vertical => (area.width, column.length),
            };
            let place = Rect::new(area.x, area.y, width, height);
            let place = moved_to(place, axis, from + column.start);
            let tiles = &self.equal_tiles[column.tiles];
            partition(
                place,
                gap,
                axis.toggled(),
                tiles.len(),
                |i| tiles[i].weight,
                |i, rect| emit(tiles[i].id, rect),
            );
        }
    }

    /// Gives the focused column another width. False if it does not get any narrower.
    pub(super) fn resize_column(
        &mut self,
        windows: &Windows,
        (space, gap): (i32, i32),
        change: i32,
    ) -> bool {
        let Some(index) = self.focused_tile() else {
            return true;
        };
        let columns = self.lay_columns(windows, space, gap);
        let Some(column) = columns.iter().find(|c| c.tiles.contains(&index)) else {
            return true;
        };
        if columns.len() == 1 && self.strip.fills_alone {
            return true;
        }
        let head = column.tiles.start;
        let share = share_of(column.length, space, gap) + change;
        self.set_share(head, share);
        let after = self.lay_columns(windows, space, gap);
        let length = |columns: &[Column]| {
            let column = columns.iter().find(|c| c.tiles.start == head);
            column.map_or(0, |c| c.length)
        };
        change > 0 || length(&after) < length(&columns)
    }

    fn set_share(&mut self, head: usize, share: i32) {
        let share = share.clamp(i32::from(NARROWEST), i32::from(WHOLE)) as u16;
        self.equal_tiles[head].width = ColumnWidth {
            share: Some(share),
            fills: false,
        };
    }

    pub(super) fn set_tile_column_share(
        &mut self,
        windows: &mut Windows,
        id: WindowId,
        share: u16,
    ) {
        if let Some(idx) = self.index_of(id) {
            let head = self.column_of(idx).start;
            self.set_share(head, i32::from(share));
            self.sync_column_width(windows, head);
        }
    }

    /// Puts one end of a column somewhere else on the display. The other end stays where it is,
    /// and the columns behind the line move along. If the display shows the whole strip, or
    /// there is not enough outside of it to come in, the next column gives or takes the space.
    pub(super) fn drag_column(
        &mut self,
        windows: &Windows,
        (from, until): (i32, i32),
        gap: i32,
        (index, at_end): (usize, bool),
        to: i32,
    ) -> bool {
        let space = until - from;
        let columns = self.lay_columns(windows, space, gap);
        let Some(i) = columns.iter().position(|c| c.tiles.contains(&index)) else {
            return false;
        };
        let at = self.scroll_for(&columns, space);
        let column = &columns[i];
        let strip = columns[columns.len() - 1].end();
        let is_short = strip <= space;
        let (next, hidden, wider) = if at_end {
            let moved = to - (from + column.end() - at);
            (columns.get(i + 1), strip - space - at, moved)
        } else {
            let moved = to - (from + column.start - at);
            (columns[..i].last(), at, -moved)
        };
        let missing = match next {
            Some(_) if is_short => -wider,
            None if is_short => 0,
            _ => (-wider - hidden).max(0),
        };
        // Nothing moves at the end of the strip if that is an edge of the display as well.
        if next.is_none() && (!at_end || column.end() - at >= space) {
            return false;
        }
        if wider == 0 && missing == 0 {
            return true;
        }
        let mut wanted = vec![(column.tiles.start, column.length + wider)];
        if missing != 0 {
            let Some(next) = next else {
                return false;
            };
            wanted.push((next.tiles.start, next.length + missing));
        }
        if wanted.iter().any(|&(_, length)| length < 1) {
            return false;
        }
        if is_short {
            for c in &columns {
                if !wanted.iter().any(|&(head, _)| head == c.tiles.start) {
                    self.set_share(c.tiles.start, share_of(c.length, space, gap));
                }
            }
        }
        for &(head, length) in &wanted {
            self.set_share(head, share_of(length, space, gap));
        }
        let columns = self.lay_columns(windows, space, gap);
        let at = if at_end { at } else { at + wider + missing };
        self.note_view(&columns, at);
        wanted.iter().all(|&(head, length)| {
            let column = columns.iter().find(|c| c.tiles.start == head);
            column.is_some_and(|c| c.length == length)
        })
    }

    pub(super) fn cycle_column_width(&mut self, widths: &[u16], reverse: bool, tolerance: u16) {
        let Some(index) = self.focused_tile() else {
            return;
        };
        let head = self.column_of(index).start;
        let now = self.equal_tiles[head].width.share_or(self.strip.share);
        let others: Vec<u16> = widths
            .iter()
            .copied()
            .filter(|&w| w.abs_diff(now) > tolerance)
            .collect();
        let next = if reverse {
            others
                .iter()
                .rev()
                .find(|&&w| w < now)
                .or_else(|| others.last())
        } else {
            others.iter().find(|&&w| w > now).or_else(|| others.first())
        };
        if let Some(&share) = next {
            self.set_share(head, i32::from(share));
        }
    }

    fn change_column(&mut self, change: ColumnChange, widths: &[u16]) {
        if matches!(change, ColumnChange::FocusFirst | ColumnChange::FocusLast) {
            let columns = self.columns();
            let target = if change == ColumnChange::FocusFirst {
                columns.first()
            } else {
                columns.last()
            };
            if let Some(col) = target.cloned() {
                let id = self.last_used_in(col);
                self.set_focus(Some(id));
                let _ = self.dwindle.set_focus(id);
            }
            return;
        }
        let Some(index) = self.focused_tile() else {
            return;
        };
        let col = self.column_of(index);
        let head = col.start;
        let width = self.equal_tiles[head].width;
        let now = width.share_or(self.strip.share);
        match change {
            ColumnChange::Fill if width.is_whole() => {
                // It can also have become this wide step by step. Then it gets the usual width.
                self.equal_tiles[head].width = ColumnWidth {
                    share: width.share.filter(|&share| share < WHOLE),
                    fills: false,
                };
            }
            ColumnChange::Fill => self.equal_tiles[head].width.fills = true,
            ColumnChange::Center => {
                if self.strip.centers {
                    let is_uncentered = self.view.uncentered == self.focused_window;
                    self.view.uncentered = self.focused_window.filter(|_| !is_uncentered);
                    self.view.centered = None;
                } else {
                    let is_centered = self.view.centered == self.focused_window;
                    self.view.centered = self.focused_window.filter(|_| !is_centered);
                    self.view.uncentered = None;
                }
            }
            ColumnChange::Width(percent) => self.set_share(head, i32::from(percent) * 100),
            ColumnChange::NextWidth | ColumnChange::PreviousWidth => {
                // Half a percent is no other width.
                let next = if change == ColumnChange::NextWidth {
                    let wider = widths.iter().find(|&&w| w > now + 50);
                    wider.or(widths.first())
                } else {
                    let narrower = widths.iter().rev().find(|&&w| w + 50 < now);
                    narrower.or(widths.last())
                };
                if let Some(&share) = next {
                    self.set_share(head, i32::from(share));
                }
            }
            ColumnChange::MoveFirst => {
                if col.start > 0 {
                    self.equal_tiles[0..col.end].rotate_right(col.len());
                    self.follow_order();
                }
            }
            ColumnChange::MoveLast => {
                if col.end < self.equal_tiles.len() {
                    self.equal_tiles[col.start..].rotate_left(col.len());
                    self.follow_order();
                }
            }
            ColumnChange::Expand
            | ColumnChange::ToggleTabbed
            | ColumnChange::FocusFirst
            | ColumnChange::FocusLast => {}
        }
    }
}

/// The part of the display that a column of this length takes. Rounded up, so it gets the same
/// length again.
pub(super) fn share_of(length: i32, space: i32, gap: i32) -> i32 {
    let whole = i64::from((space + gap).max(1));
    let share = i64::from(length + gap) * i64::from(WHOLE);
    ((share + whole - 1) / whole) as i32
}

impl WorkspaceModel {
    /// Whether this side of a strip must clip hanging tiles at `work_rect` instead of letting
    /// a real window cross into an adjacent display or a wide bar.
    fn clips_edge(&self, monitor: usize, side: Direction) -> bool {
        let mon = &self.monitors[monitor];
        let (work, screen) = (mon.spec.work_rect, mon.spec.monitor_rect);
        let widest = crate::layout::scale_logical_px(FRAME_LOGICAL_PX, mon.spec.dpi);
        self.adjacent_monitor(monitor, side).is_some()
            || work.edge(side).abs_diff(screen.edge(side)) > widest.unsigned_abs()
    }

    /// How one sees a tile that its strip puts here. A window may hang over a free edge of a
    /// display, or below a thin frame there. At an edge next to another display or a wide bar,
    /// it stays hidden and a clipped live picture stands in for it.
    fn part_of(&self, monitor: usize, axis: SplitAxis, area: Rect, tile: Rect) -> Part {
        let (from, to) = area.span(axis);
        let (start, end) = tile.span(axis);
        if end.min(to) - start.max(from) < LEAST_PART_PX.min(end - start) {
            return Part::Nothing;
        }
        let work = self.monitors[monitor].spec.work_rect;
        let (first, last) = work.span(axis);
        let [before, behind] = ends(axis);
        if (start < first && self.clips_edge(monitor, before))
            || (end > last && self.clips_edge(monitor, behind))
        {
            Part::Picture
        } else {
            Part::Window
        }
    }

    /// Adds what one sees of a workspace that scrolls: windows to `out`, and pictures to
    /// `pictures`.
    pub(super) fn append_strip(
        &self,
        (monitor, i): (usize, usize),
        out: &mut Vec<TilePlacement>,
        mut pictures: impl FnMut(TilePlacement),
    ) {
        let mon = &self.monitors[monitor];
        let (area, _) = mon.slot_area(i);
        let axis = mon.workspaces[i].strip.axis;
        for mut tile in self.fitted_tiles(monitor, i) {
            match self.part_of(monitor, axis, area, tile.rect) {
                Part::Nothing => {}
                _ if self.fills_screen(tile.window) => {
                    tile.rect = mon.spec.monitor_rect;
                    out.push(tile);
                }
                Part::Window => out.push(tile),
                Part::Picture => pictures(tile),
            }
        }
    }

    /// The strips that the displays show.
    pub fn strips(&self) -> Strips {
        let mut strips = Strips::default();
        for (monitor, mon) in self.monitors.iter().enumerate() {
            let i = mon.active_workspace;
            let ws = &mon.workspaces[i];
            if !ws.scrolls() || ws.fullscreen.is_some() {
                continue;
            }
            let axis = ws.strip.axis;
            let (area, _) = mon.slot_area(i);
            let (from, to) = area.span(axis);
            let (first, last) = self.reach(monitor).span(axis);
            for mut tile in self.fitted_tiles(monitor, i) {
                match self.part_of(monitor, axis, area, tile.rect) {
                    Part::Window => {}
                    Part::Picture if self.fills_screen(tile.window) => {}
                    Part::Picture => strips.pictures.push(tile.window),
                    Part::Nothing => {
                        let (start, end) = tile.rect.span(axis);
                        let start = if start + end < from + to {
                            start.min(first - (end - start))
                        } else {
                            start.max(last)
                        };
                        tile.rect = moved_to(tile.rect, axis, start);
                    }
                }
                strips.tiles.push(tile);
            }
        }
        strips
    }

    /// The tiles of a workspace whose windows are hidden, with the sizes that they need once
    /// they show up. Those of a strip all begin where the display does.
    pub fn collect_hidden_places(
        &self,
        monitor: usize,
        workspace: u8,
        out: &mut Vec<TilePlacement>,
    ) {
        out.clear();
        let Some(mon) = self.monitors.get(monitor) else {
            return;
        };
        let i = usize::from(workspace.saturating_sub(1));
        let Some(ws) = mon.workspaces.get(i) else {
            return;
        };
        let is_active = mon.active_workspace == i;
        let m = ws.master_count();
        if ws.mode.is_deck() && ws.equal_tiles.len() > m {
            let (area, gap) = mon.slot_area(i);
            if area.is_empty() {
                return;
            }
            let axis = ws.mode.axis();
            let (main, deck) = split_rect(area, axis, ws.main_ratio_bps, gap);
            let visible_deck = (is_active && ws.fullscreen.is_none())
                .then(|| ws.deck_active())
                .flatten();
            if !is_active {
                partition(
                    main,
                    gap,
                    axis.toggled(),
                    m,
                    |idx| ws.equal_tiles[idx].weight,
                    |idx, rect| {
                        let mut tile = TilePlacement {
                            window: ws.equal_tiles[idx].id,
                            monitor,
                            workspace,
                            rect,
                        };
                        let h = mon.reserved_tab_height(ws, &tile);
                        tile.rect.y += h;
                        tile.rect.height -= h;
                        out.push(tile);
                    },
                );
            }
            for t in &ws.equal_tiles[m..] {
                if Some(t.id) != visible_deck {
                    let mut tile = TilePlacement {
                        window: t.id,
                        monitor,
                        workspace,
                        rect: deck,
                    };
                    let h = mon.reserved_tab_height(ws, &tile);
                    tile.rect.y += h;
                    tile.rect.height -= h;
                    out.push(tile);
                }
            }
            return;
        }
        if ws.mode == LayoutMode::Monocle {
            let (area, _) = mon.slot_area(i);
            if area.is_empty() {
                return;
            }
            let visible_tile = (is_active && ws.fullscreen.is_none())
                .then(|| ws.monocle_active())
                .flatten();
            for t in &ws.equal_tiles {
                if Some(t.id) != visible_tile {
                    let mut tile = TilePlacement {
                        window: t.id,
                        monitor,
                        workspace,
                        rect: area,
                    };
                    let h = mon.reserved_tab_height(ws, &tile);
                    tile.rect.y += h;
                    tile.rect.height -= h;
                    out.push(tile);
                }
            }
            return;
        }
        if !ws.scrolls() {
            if !is_active {
                self.collect_workspace_placements(monitor, workspace, out);
            }
            return;
        }
        let (area, _) = mon.slot_area(i);
        let axis = ws.strip.axis;
        let is_shown = is_active && ws.fullscreen.is_none();
        for mut tile in self.fitted_tiles(monitor, i) {
            if !is_shown || self.part_of(monitor, axis, area, tile.rect) != Part::Window {
                tile.rect = moved_to(tile.rect, axis, area.span(axis).0);
                out.push(tile);
            }
        }
    }

    /// Scrolls every strip to where it belongs now.
    pub(super) fn settle_strips(&mut self) {
        let windows = &self.windows;
        for mon in &mut self.monitors {
            for i in 0..mon.workspaces.len() {
                mon.workspaces[i].strip = StripOptions {
                    holds: self.holds_views,
                    ..mon.options.strip(i, &mon.spec)
                };
                if !mon.workspaces[i].scrolls() {
                    continue;
                }
                let (area, gap) = mon.slot_area(i);
                let ws = &mut mon.workspaces[i];
                let (from, to) = area.span(ws.strip.axis);
                ws.settle_view(windows, (to - from, gap));
            }
            if let Some((saved_idx, strip_opts)) = mon
                .tag_state
                .as_ref()
                .and_then(|ts| ts.saved_primary.as_ref())
                .map(|(idx, _)| {
                    (
                        *idx,
                        StripOptions {
                            holds: self.holds_views,
                            ..mon.options.strip(*idx, &mon.spec)
                        },
                    )
                })
            {
                let settle_area = mon
                    .tag_state
                    .as_ref()
                    .and_then(|ts| ts.saved_primary.as_ref())
                    .map(|(_, ws)| mon.slot_area_for(saved_idx, ws));
                if let Some(ref mut ts) = mon.tag_state
                    && let Some((_, ref mut saved_ws)) = ts.saved_primary
                {
                    saved_ws.strip = strip_opts;
                    if saved_ws.scrolls()
                        && let Some((area, gap)) = settle_area
                    {
                        let (from, to) = area.span(saved_ws.strip.axis);
                        saved_ws.settle_view(windows, (to - from, gap));
                    }
                }
            }
        }
    }

    /// The user has a mouse button down on a window that is cut off at the edge of a display.
    /// It gets the focus, but its strip only scrolls once that is over. Otherwise the window
    /// would run away below the pointer, and the click would miss.
    pub fn hold_views(&mut self, on: bool) {
        self.holds_views = on;
        for mon in &mut self.monitors {
            for ws in &mut mon.workspaces {
                ws.strip.holds = on;
            }
            if let Some(ref mut ts) = mon.tag_state
                && let Some((_, ref mut saved_ws)) = ts.saved_primary
            {
                saved_ws.strip.holds = on;
            }
        }
    }

    pub fn holds_views(&self) -> bool {
        self.holds_views
    }

    /// The workspace that has the focus, if it scrolls and nothing fills the display.
    fn focused_strip(&mut self) -> Option<&mut AuthoritativeWorkspace> {
        if self.is_special_focused() {
            return None;
        }
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        (ws.scrolls() && ws.fullscreen.is_none()).then_some(ws)
    }

    /// The window that gets the focus in this direction on a strip.
    pub(super) fn next_on_strip(&self, direction: Direction) -> Option<WindowId> {
        let mon = &self.monitors[self.focused_monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        let is_strip = ws.scrolls() && ws.fullscreen.is_none();
        is_strip.then(|| ws.strip_neighbor(direction)).flatten()
    }

    /// Whether the focused workspace scrolls, and whether this direction follows its strip.
    pub(super) fn follows_strip(&self, direction: Direction) -> Option<bool> {
        let mon = &self.monitors[self.focused_monitor];
        let ws = &mon.workspaces[mon.active_workspace];
        let is_strip = ws.scrolls() && ws.fullscreen.is_none();
        is_strip.then(|| direction.along().0 == ws.strip.axis)
    }

    /// Takes the focused tile out of its column, or puts it into the next one.
    pub(super) fn join_or_part(&mut self, behind: bool) {
        let mon = &mut self.monitors[self.focused_monitor];
        let (usable, gap) = (mon.usable_rect, mon.inner_gap_px);
        let ws = &mut mon.workspaces[mon.active_workspace];
        if ws.scrolls() && ws.fullscreen.is_none() {
            let width = if let Some(id) = ws.focused_window {
                if let Some(sole) = ws.sole_tile_width(id) {
                    if let Some(win) = self.windows.get_mut(&id) {
                        win.tiled_width = sole;
                    }
                    if let Some(next) = ws.next_column(behind)
                        && next.len() == 1
                    {
                        let target = ws.equal_tiles[next.start].id;
                        ws.record_sole_tile_width(&mut self.windows, target);
                    }
                }
                self.windows
                    .get(&id)
                    .map_or(ColumnWidth::default(), |w| w.tiled_width)
            } else {
                ColumnWidth::default()
            };
            ws.join_or_part(behind, usable, gap, width);
        }
    }

    /// Whether the user goes on to the next workspace in this direction. In the style of Niri
    /// they lie above and below each other, and one gets there past the end of a column. If the
    /// strip goes down itself, they lie side by side, and it ends there.
    pub(crate) fn leaves_workspace(&self, direction: Direction, takes_window: bool) -> bool {
        if self.is_special_focused() {
            return false;
        }
        let index = self.focused_monitor;
        let mon = &self.monitors[index];
        let ws = &mon.workspaces[mon.active_workspace];
        let floats = ws.focused_window.is_some_and(|w| ws.floating.contains(&w));
        let pinned_focus = !takes_window && ws.focused_window.is_some_and(|w| self.is_pinned(w));
        mon.options.is_niri()
            && direction.along().0 == SplitAxis::Vertical
            && ws.strip.axis == SplitAxis::Horizontal
            && ws.scrolls()
            && ws.fullscreen.is_none()
            && (pinned_focus || (!floats && ws.strip_neighbor(direction).is_none()))
            && self.adjacent_monitor(index, direction).is_none()
    }

    pub(super) fn move_on_focused_strip(&mut self, direction: Direction) -> bool {
        let strip = self.focused_strip();
        strip.is_some_and(|ws| ws.move_on_strip(direction))
    }

    /// Changes the width or the place of the focused column. When cycling width, also works on
    /// floating windows (using `floating_resize_presets`) and non-scrolling tiled windows (when
    /// `tiled_resize_presets` is configured).
    pub fn change_column(&mut self, change: ColumnChange) {
        if matches!(change, ColumnChange::ToggleTabbed) {
            if self.is_special_focused() {
                return;
            }
            let mon = &mut self.monitors[self.focused_monitor];
            let (usable, gap) = (mon.usable_rect, mon.inner_gap_px);
            let ws = &mut mon.workspaces[mon.active_workspace];
            if ws.scrolls() && ws.fullscreen.is_none() {
                ws.toggle_column_tabbed(usable, gap);
            }
            return;
        }
        if matches!(change, ColumnChange::Expand) {
            if self.is_special_focused() {
                return;
            }
            let mon_idx = self.focused_monitor;
            let ws_idx = self.monitors[mon_idx].active_workspace;
            let (usable, gap) = self.monitors[mon_idx].slot_area(ws_idx);
            let ws = &self.monitors[mon_idx].workspaces[ws_idx];
            if !ws.scrolls() || ws.fullscreen.is_some() {
                return;
            }
            let (from, to) = usable.span(ws.strip.axis);
            let space = to - from;
            if space <= 0 {
                return;
            }
            let Some(index) = ws.focused_tile() else {
                return;
            };
            let columns = ws.lay_columns(&self.windows, space, gap);
            let Some(i) = columns.iter().position(|c| c.tiles.contains(&index)) else {
                return;
            };
            let head = columns[i].tiles.start;
            let view_start = ws.scroll_for(&columns, space);
            let view_end = view_start + space;
            let mut others_len = 0i32;
            let mut others_count = 0i32;
            let mut first_visible_idx = i;
            for (idx, col) in columns.iter().enumerate() {
                if idx != i && col.start >= view_start && col.end() <= view_end {
                    others_len += col.length;
                    others_count += 1;
                    first_visible_idx = first_visible_idx.min(idx);
                }
            }
            let available = space - others_len - others_count * gap;
            let target_len = available.max(columns[i].length).min(space);
            if target_len <= columns[i].length {
                return;
            }
            let mut share =
                share_of(target_len, space, gap).clamp(i32::from(NARROWEST), i32::from(WHOLE));
            while share > i32::from(NARROWEST)
                && (i64::from(space + gap) * i64::from(share) / i64::from(WHOLE)) as i32 - gap
                    > target_len
            {
                share -= 1;
            }
            let old_width = ws.equal_tiles[head].width;
            let orig_len = columns[i].length;
            let first_visible_start = columns[first_visible_idx].start;
            let ws = &mut self.monitors[mon_idx].workspaces[ws_idx];
            ws.set_share(head, share);
            let after = ws.lay_columns(&self.windows, space, gap);
            if !after.get(i).is_some_and(|c| c.length > orig_len) {
                ws.equal_tiles[head].width = old_width;
                return;
            }
            ws.sync_column_width(&mut self.windows, head);
            if others_count > 0 {
                if ws.view.centered == ws.focused_window {
                    ws.view.centered = None;
                }
                if ws.strip.centers {
                    ws.view.uncentered = ws.focused_window;
                }
                ws.view.at = first_visible_start;
            }
            return;
        }
        if matches!(
            change,
            ColumnChange::NextWidth | ColumnChange::PreviousWidth
        ) {
            let reverse = change == ColumnChange::PreviousWidth;
            let mon = &self.monitors[self.focused_monitor];
            let ws_idx = mon.active_workspace;
            let ws = &mon.workspaces[ws_idx];
            let focused_is_floating = ws
                .focused_window
                .and_then(|id| self.windows.get(&id))
                .is_some_and(|w| matches!(w.mode, WindowMode::Floating { .. }));
            if focused_is_floating || self.size_config.tiled_resize_presets.is_some() {
                let axis = if !focused_is_floating && ws.scrolls() {
                    match ws.axis() {
                        SplitAxis::Horizontal => ResizeAxis::Width,
                        SplitAxis::Vertical => ResizeAxis::Height,
                    }
                } else {
                    ResizeAxis::Width
                };
                let _ = self.cycle_size_focused(axis, reverse);
                return;
            }
        }
        let prev_focus = self.focused_window();
        let widths = self.monitors[self.focused_monitor].options.widths();
        let mon_idx = self.focused_monitor;
        let ws_idx = self.monitors[mon_idx].active_workspace;
        let is_strip = !self.is_special_focused()
            && self.monitors[mon_idx].workspaces[ws_idx].scrolls()
            && self.monitors[mon_idx].workspaces[ws_idx]
                .fullscreen
                .is_none();
        if is_strip {
            let ws = &mut self.monitors[mon_idx].workspaces[ws_idx];
            let changes_width = matches!(
                change,
                ColumnChange::Fill
                    | ColumnChange::Width(_)
                    | ColumnChange::NextWidth
                    | ColumnChange::PreviousWidth
            );
            let before = changes_width
                .then(|| {
                    ws.focused_tile()
                        .map(|i| ws.equal_tiles[ws.column_of(i).start].width)
                })
                .flatten();
            ws.change_column(change, &widths);
            if changes_width {
                let after = ws
                    .focused_tile()
                    .map(|i| ws.equal_tiles[ws.column_of(i).start].width);
                if after != before {
                    ws.sync_focused_column_width(&mut self.windows);
                }
            }
        }
        if matches!(change, ColumnChange::FocusFirst | ColumnChange::FocusLast) {
            let next_focus = self.focused_window();
            if next_focus != prev_focus {
                self.auto_hide_scratchpads_except(next_focus);
                self.sync_focus_mru();
            }
        }
    }

    /// Moves the focus along the strip of a display.
    pub fn scroll(&mut self, monitor: usize, steps: i32) -> Result<(), ModelError> {
        let mon = self
            .monitors
            .get(monitor)
            .ok_or(LayoutError::InvalidMonitor(monitor))?;
        let ws = &mon.workspaces[mon.active_workspace];
        if !ws.scrolls() || ws.fullscreen.is_some() {
            return Ok(());
        }
        let columns = ws.columns();
        let Some(tile) = ws.last_used_tile() else {
            return Ok(());
        };
        let now = columns.iter().position(|c| c.contains(&tile)).unwrap_or(0) as i32;
        let next = (now + steps).clamp(0, columns.len() as i32 - 1);
        let window = if next == now {
            ws.equal_tiles[tile].id
        } else {
            ws.last_used_in(columns[next as usize].clone())
        };
        self.focus_window(window)
    }

    /// The gap between the tiles that a display shows now.
    #[cfg(test)]
    pub(crate) fn tile_gap(&self, monitor: usize) -> i32 {
        let mon = self.monitors.get(monitor);
        mon.map_or(0, |mon| mon.slot_area(mon.active_workspace).1)
    }

    /// The area for windows on each display, and how far they can reach out of it now. An
    /// overlay has to cover that, because one can see windows through some bars.
    pub fn reaches(&self) -> Vec<(Rect, Rect)> {
        let monitors = self.monitors.iter().enumerate();
        let reaches = monitors.map(|(i, mon)| (mon.spec.work_rect, self.reach(i)));
        reaches.collect()
    }

    /// What windows cover at most: the area for them, and at the free ends of a strip also what
    /// lies below the frame of a bar.
    fn reach(&self, monitor: usize) -> Rect {
        let mon = &self.monitors[monitor];
        let (area, screen) = (mon.spec.work_rect, mon.spec.monitor_rect);
        let ws = &mon.workspaces[mon.active_workspace];
        if !ws.scrolls() {
            return area;
        }
        let ends = ends(ws.strip.axis);
        let edge = |side: Direction| {
            let (near, far) = (area.edge(side), screen.edge(side));
            let goes_on = ends.contains(&side) && !self.clips_edge(monitor, side);
            if goes_on { far } else { near }
        };
        Rect::from_ltrb(
            edge(Direction::Left),
            edge(Direction::Up),
            edge(Direction::Right),
            edge(Direction::Down),
        )
    }

    /// Above which displays the wheel does something while Win is down.
    pub fn wheel_areas(&self) -> Vec<WheelArea> {
        let monitors = self.monitors.iter().enumerate();
        let areas = monitors.map(|(monitor, mon)| {
            let ws = &mon.workspaces[mon.active_workspace];
            WheelArea {
                monitor,
                area: mon.spec.monitor_rect,
                scrolls: ws.scrolls() && ws.fullscreen.is_none() && !ws.equal_tiles.is_empty(),
                steps: mon.options.is_niri(),
            }
        });
        let is_used = |a: &WheelArea| (a.scrolls || a.steps) && !self.paused;
        areas.filter(is_used).collect()
    }

    /// The same in the overview, where Win is not down. The wheel goes on to the next
    /// workspace there, in both styles.
    pub fn overview_wheel_areas(&self) -> Vec<WheelArea> {
        let monitors = self.monitors.iter().enumerate();
        let areas = monitors.map(|(monitor, mon)| {
            let ws = &mon.workspaces[mon.active_workspace];
            WheelArea {
                monitor,
                area: mon.spec.work_rect,
                scrolls: ws.scrolls() && ws.fullscreen.is_none(),
                steps: true,
            }
        });
        areas.collect()
    }

    /// The axis along which the tiles of a workspace follow each other.
    pub(crate) fn tiling_axis(&self, monitor: usize, workspace: u8) -> Option<SplitAxis> {
        let i = usize::from(workspace).checked_sub(1)?;
        Some(self.monitors.get(monitor)?.workspaces.get(i)?.axis())
    }

    /// Whether the display has to scroll before one sees all of this window.
    pub(crate) fn is_cut_off(&self, window: WindowId) -> bool {
        let Some(w) = self.windows.get(&window) else {
            return false;
        };
        let i = usize::from(w.workspace.saturating_sub(1));
        let mon = &self.monitors[w.monitor];
        let ws = &mon.workspaces[i];
        if !ws.scrolls() || w.mode != WindowMode::Tiling {
            return false;
        }
        let (from, to) = mon.slot_area(i).0.span(ws.strip.axis);
        let tiles = self.fitted_tiles(w.monitor, i);
        tiles.iter().filter(|t| t.window == window).any(|tile| {
            let (start, end) = tile.rect.span(ws.strip.axis);
            start < from || end > to
        })
    }
}

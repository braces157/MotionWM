//! What a resized tile shows while its app paints the new size.
//!
//! The motion never depends on the app. It always starts at once and at full speed.
//! Windows shows a resized window before its app has painted, so the tile needs a
//! picture for its new size meanwhile:
//!
//! 1. The app's last layout at that size, if the tile had it before. Some of its text
//!    may be out of date.
//! 2. Otherwise the picture on screen, extended by the page's background.
//!
//! The app's own frame dissolves in as soon as it is there, see `WindowNode::show_frame`.

use super::*;

/// The share of the motion after which a tile may change to its new layout. At first it
/// shows what was on screen, so nothing jumps while it still stands. From here on it
/// moves so fast that nobody sees the change, and the layout is in place before the tile
/// slows down. It is the same for all tiles, because one that grows and its neighbor
/// that shrinks belong together. A shrinking tile is still too large for its new layout
/// then, by less than a fifth once that is half visible.
const LAYOUT_AT: f64 = 0.12;

impl HybridCompositor {
    /// The app's last picture at the tile's new size.
    pub(super) fn earlier_layout(
        pool: &mut GpuTexturePool,
        node: &WindowNode,
        scale: SnapshotScale,
    ) -> Option<SizedFrame> {
        let end = node.end_pose.rect;
        let title = query_window_title_hash(node.hwnd);
        let fresh = pool.lookup_detailed(
            node.window,
            end.width,
            end.height,
            scale,
            DESTINATION_CACHE_MAX_AGE,
            title,
        );
        let (earlier, (meta, surface)) = match fresh {
            Ok(found) => (Earlier::Current, found),
            Err(_) => {
                let size = (end.width, end.height);
                let found = pool.lookup_layout(node.window, size, scale, title)?;
                (Earlier::Old { title }, found)
            }
        };
        let known = meta.hwnd == node.hwnd && meta.pid == node.pid;
        known.then_some(SizedFrame {
            surface,
            size: (meta.content_width as i32, meta.content_height as i32),
            earlier: Some(earlier),
        })
    }

    /// Remembers how long the app took to paint a larger size. Call it with its first
    /// picture.
    pub(super) fn note_paint(
        paint_ns: &mut HashMap<WindowId, u64>,
        node: &mut WindowNode,
        now_ns: u64,
    ) {
        if let Some(placed_ns) = node.placed_ns.take()
            && node.shape.exposes_new_pixels()
        {
            let took = now_ns.saturating_sub(placed_ns);
            paint_ns
                .entry(node.window)
                .and_modify(|ns| *ns = (*ns + took) / 2)
                .or_insert(took);
        }
    }
}

/// When a tile may change to the app's new layout.
pub(super) fn layout_ns(timing: crate::timeline::SlideTiming) -> u64 {
    timing.start_ns + (timing.duration_ns as f64 * LAYOUT_AT) as u64
}

//! The plain background along a window's right and bottom edges.
//!
//! A growing tile needs something to show between the app's last image and its
//! moving edge. Repeating the pixels next to the gap, as Hyprland does, draws
//! every row of text as a long streak. The most common color of each pixel row
//! near the edge has no text in it: glyphs cover only a small part of a row. The
//! title bar, the page and the status bar each continue in their own color, as
//! if the app simply had more room. Whatever sits on the page, such as a chat
//! bubble or a code block, ends where it ends.

use crate::layout::Rect;

use super::window_node::fitted::{Buttons, EdgeBars, border_px};

/// Holds the border of a window and whatever it blends with.
const BORDER_LOGICAL_PX: i32 = 3;
/// The widest scroll bar.
const SCROLL_LOGICAL_PX: i32 = 18;
/// Tall enough for an editor's status bar.
const BOTTOM_LOGICAL_PX: i32 = 26;
/// How far in from the edge bars to look for the background.
const DEPTH_LOGICAL_PX: i32 = 96;
/// The padding that most pages keep between their content and the scroll bar.
const PADDING_LOGICAL_PX: i32 = 12;
/// The share of the padding that one color needs to settle a row on its own.
const PADDING_SHARE: f32 = 0.6;
/// Less than any padding between a page's content and the edge of the window.
const BESIDE_LOGICAL_PX: i32 = 6;
/// Title bars have no such padding. Caption buttons reach the edge.
const CAPTION_LOGICAL_PX: i32 = 40;
/// Rules, underlines and highlights thinner than this do not continue.
const THIN_LOGICAL_PX: i32 = 14;
/// The strips at the bottom that count as a status bar, from the lowest to the tallest. It
/// holds a line of text.
const BAR_LOGICAL_PX: (i32, i32) = (16, 60);
/// Further than any rule between the page and a status bar.
const RULE_LOGICAL_PX: i32 = 4;
/// A photo behind the page changes color all the time. Blending its rows over this
/// distance keeps it from continuing as stripes.
const BLEND_LOGICAL_PX: i32 = 64;
/// A scroll bar changes color this often from top to bottom, counting its thumb
/// and arrows. Text does so on every line.
const SCROLL_BAR_CHANGES: usize = 10;
/// Taller than a letter. A thumb is, and so is a track.
const TALL_LOGICAL_PX: i32 = 16;
/// The share of a row that one color needs before it counts as background.
const CLEAR_SHARE: f32 = 0.4;
/// Below a toolbar, whose buttons reach the edge.
const PAGE_LOGICAL_PX: i32 = 128;
/// The arrow button at the end of a scroll bar.
const ARROW_LOGICAL_PX: i32 = 20;
/// The right end of a title bar: room for the caption buttons and the gap before them, and
/// the rows below the round corner that show their marks.
const BUTTONS_LOGICAL_PX: i32 = 200;
const MARKS_LOGICAL_PX: (i32, i32) = (8, 32);
/// Where the caption buttons are at any width, so most of it is free space.
const CLOSE_LOGICAL_PX: i32 = 92;
/// The widest mark of a caption button, and the largest hole in one.
const MARK_LOGICAL_PX: (i32, i32) = (16, 4);
/// The space between the marks of two buttons.
const APART_LOGICAL_PX: (i32, i32) = (8, 40);
/// As far from both edges as round corners reach.
const CORNER_LOGICAL_PX: i32 = 8;
/// Samples per row. Enough to outvote text without reading every pixel.
const SAMPLES: usize = 80;
/// Holds the round corner of a window at any scale up to 300 %, and a bit more.
const CORNER_PX: i32 = 32;
/// The pieces of a page that are looked at, for each axis, if another window covers a part.
const GLIMPSES: i32 = 6;
const GLIMPSE_LOGICAL_PX: i32 = 16;
/// The shadow of another window darkens what is closer.
const SHADOW_LOGICAL_PX: i32 = 24;
/// What one more read of the screen costs, as the number of pixels that take as long:
/// every read waits for DWM once.
const READ_COST_PX: i64 = 900_000;
/// Scatters the samples of a longer row, so they cannot fall in step with text.
const SCATTER: usize = 7919;

/// A pixel in the format of its image, zero-extended to eight bytes. Its alpha only counts in
/// a window that something shows through. All others have solid ones.
pub(in crate::render::compositor) type Pixel = u64;

/// Row-major pixels of a strip. `wide` pixels are four half floats (scRGB),
/// the others are BGRA bytes.
pub(super) struct Strip {
    pub width: usize,
    pub height: usize,
    pub wide: bool,
    pub px: Vec<Pixel>,
}

#[derive(Clone, PartialEq, Debug)]
pub(super) struct EdgeFill {
    pub size: (i32, i32),
    pub wide: bool,
    /// One color per row of the window, or empty.
    pub right: Vec<Pixel>,
    /// One color per column of the window, or empty.
    pub bottom: Vec<Pixel>,
    /// Known together with the rows.
    pub bars: Option<EdgeBars>,
}

/// Room for the edge bars at the end of an axis.
fn edge(logical: i32, len: i32, dpi: u32) -> i32 {
    scaled(logical, dpi).min(len / 3)
}

/// The right and bottom parts of a window that hold its background colors and
/// edge bars, as `(x, y, width, height)`.
pub(super) fn strips(size: (i32, i32), dpi: u32) -> [(i32, i32, i32, i32); 2] {
    let depth = |bars: i32, len: i32| {
        let body = len - edge(bars, len, dpi);
        len - body + scaled(DEPTH_LOGICAL_PX, dpi).min(body / 2).max(1)
    };
    let (w, h) = (
        depth(SCROLL_LOGICAL_PX, size.0),
        depth(BAR_LOGICAL_PX.1, size.1),
    );
    [(size.0 - w, 0, w, size.1), (0, size.1 - h, size.0, h)]
}

/// Joins the parts of the screen whose gap is cheaper to read than to skip.
fn merge_reads(mut parts: Vec<Rect>) -> Vec<Rect> {
    let size = |r: &Rect| i64::from(r.width) * i64::from(r.height);
    let around = |a: &Rect, b: &Rect| {
        Rect::from_ltrb(
            a.left().min(b.left()),
            a.top().min(b.top()),
            a.right().max(b.right()),
            a.bottom().max(b.bottom()),
        )
    };
    let mut i = 0;
    while i < parts.len() {
        let joins = (i + 1..parts.len()).find(|&j| {
            size(&around(&parts[i], &parts[j])) <= size(&parts[i]) + size(&parts[j]) + READ_COST_PX
        });
        match joins {
            Some(j) => {
                parts[i] = around(&parts[i], &parts[j]);
                parts.swap_remove(j);
                // The larger part may reach others now.
                i = 0;
            }
            None => i += 1,
        }
    }
    parts
}

/// The colors of a window at another size: both ends of the edge keep their bars.
fn resample(colors: &[Pixel], len: usize) -> Vec<Pixel> {
    let old = colors.len();
    (0..len)
        .map(|i| match i < len / 2 {
            true => colors[i.min(old / 2)],
            false => colors[old - (len - i).min(old.div_ceil(2))],
        })
        .collect()
}

/// The right end of the title bar, which holds the caption buttons.
fn buttons_strip(size: (i32, i32), dpi: u32) -> (i32, i32, i32, i32) {
    let w = scaled(BUTTONS_LOGICAL_PX, dpi).min(size.0);
    let h = scaled(MARKS_LOGICAL_PX.1, dpi).min(size.1);
    (size.0 - w, 0, w, h)
}

fn scaled(logical: i32, dpi: u32) -> i32 {
    logical * if dpi == 0 { 96 } else { dpi as i32 } / 96
}

impl EdgeFill {
    /// Whether nothing shows through any of its colors.
    fn is_solid(&self) -> bool {
        let mut colors = self.right.iter().chain(&self.bottom);
        colors.all(|&px| px == solid(px, self.wide))
    }

    /// `frame` are the pixels at the right and the bottom edge that belong to the frame of
    /// the window.
    pub fn from_strips(
        size: (i32, i32),
        dpi: u32,
        frame: (i32, i32),
        right: Option<&Strip>,
        bottom: Option<&Strip>,
    ) -> Self {
        let thin = scaled(THIN_LOGICAL_PX, dpi) as usize;
        let padding = scaled(PADDING_LOGICAL_PX, dpi) as usize;
        let border = scaled(BORDER_LOGICAL_PX, dpi);
        let wide = right.or(bottom).is_some_and(|s| s.wide);
        let scroll = edge(SCROLL_LOGICAL_PX, size.0, dpi) as usize;
        let caption = scaled(CAPTION_LOGICAL_PX, dpi) as usize;
        // The colors beside a bar of a width, from the last pixels before it.
        let beside = |s: &Strip, bar: usize, near: usize| {
            let body = (s.width - bar.min(s.width - 1)).max(1);
            let near = near.min(body);
            let lines = (0..s.height).map(|y| {
                let start = y * s.width;
                let near = (y >= caption).then_some((start + body - near, 1, near));
                (near, (start, 1, body))
            });
            background(lines, s, thin)
        };
        let page_of = |s: &Strip, low: Option<i32>| {
            let top = (scaled(PAGE_LOGICAL_PX, dpi) as usize).min(s.height / 3);
            let end = low.unwrap_or(0) + scaled(ARROW_LOGICAL_PX, dpi);
            top..s.height.saturating_sub(end as usize).max(top + 1)
        };
        // A scroll bar can be anywhere in here, so this leaves out all of it.
        let mut rows = right.map_or_else(Vec::new, |s| beside(s, scroll, padding));
        let bars = right.and_then(|s| {
            let low = last_strip(&rows, wide, dpi)?;
            let bar = scroll_bar(s, page_of(s, low), scroll, dpi).max(frame.0);
            // The gap opens right beside the bar. A page can end there with its padding, in
            // another color than the column before it. A faint thumb changes the color where
            // the page does not.
            let nearest = beside(
                s,
                bar.max(border) as usize,
                scaled(BESIDE_LOGICAL_PX, dpi) as usize,
            );
            if changes(&nearest, wide) <= changes(&rows, wide) {
                rows = nearest;
            }
            let low = last_strip(&rows, wide, dpi)?;
            let page = page_of(s, low);
            let low = low.filter(|&low| is_status_bar(low, page, s, bottom, dpi));
            Some(EdgeBars {
                right: bar,
                bottom: low.unwrap_or(frame.1),
                frame,
                caption: None,
            })
        });
        let mut columns = bottom.map_or_else(Vec::new, |s| {
            let bar = bars.map_or(edge(BOTTOM_LOGICAL_PX, size.1, dpi), |b| b.bottom);
            let body = (s.height - (bar as usize).min(s.height - 1)).max(1);
            let near = padding.min(body);
            let lines = (0..s.width).map(|x| {
                let near = (x + (body - near) * s.width, s.width, near);
                (Some(near), (x, s.width, body))
            });
            background(lines, s, thin)
        });
        for lines in [&mut rows, &mut columns] {
            without_border(lines, border as usize);
            soften(
                lines,
                wide,
                thin * 2,
                scaled(BLEND_LOGICAL_PX, dpi) as usize / 2,
            );
        }
        Self {
            size,
            wide,
            right: rows,
            bottom: columns,
            bars,
        }
    }
}

/// The colors of a window that others cover in part: one for its title bar, and one for its
/// page. `is_seen` tells whether the user sees a place in the window, and `at` its color.
fn glimpse(
    (width, height): (i32, i32),
    dpi: u32,
    is_seen: impl Fn(i32, i32) -> bool,
    at: impl Fn(i32, i32) -> Pixel,
) -> Option<EdgeFill> {
    let side = scaled(GLIMPSE_LOGICAL_PX, dpi).min(width).min(height);
    let far = scaled(SHADOW_LOGICAL_PX, dpi);
    let inside = |at: i32, len: i32| at.clamp(len.min(4) / 2, len - 1 - len.min(4) / 2);
    let is_free = |x: i32, y: i32| {
        let around = [
            (-far, -far),
            (side + far, -far),
            (-far, side + far),
            (side + far, side + far),
        ];
        let mut around = around.iter();
        around.all(|&(dx, dy)| is_seen(inside(x + dx, width), inside(y + dy, height)))
    };
    let pieces = |rows: std::ops::Range<i32>, lines: i32| {
        let place =
            |i: i32, pieces: i32, room: i32| (room - side).max(0) * (2 * i + 1) / (2 * pieces);
        let places = (0..lines * GLIMPSES).map(move |i| {
            let x = place(i % GLIMPSES, GLIMPSES, width);
            (
                x,
                rows.start + place(i / GLIMPSES, lines, rows.end - rows.start),
            )
        });
        places.filter(|&(x, y)| is_free(x, y)).collect::<Vec<_>>()
    };
    let color = |pieces: &[(i32, i32)]| {
        let mut votes: Vec<_> = pieces
            .iter()
            .flat_map(|&(x, y)| (0..side * side).map(move |i| (x + i % side, y + i / side)))
            .map(|(x, y)| at(x, y))
            .map(|px| (key(px, false), px))
            .collect();
        most_common(&mut votes).map(|(px, _)| px)
    };
    let caption = scaled(CAPTION_LOGICAL_PX, dpi).min(height / 3);
    let page = color(&pieces(caption..height, GLIMPSES))?;
    let titles = pieces(0..caption, 1);
    let title = color(&titles).unwrap_or(page);
    // Few title bars are as high as the highest ones.
    let end_of = |&(x, _): &(i32, i32)| (0..caption).rfind(|&y| similar(at(x, y), title, false));
    let end = titles.iter().filter_map(end_of).max().unwrap_or(caption);
    let row = |y: i32| if y <= end { title } else { page };
    Some(EdgeFill {
        size: (width, height),
        wide: false,
        right: (0..height).map(row).collect(),
        bottom: vec![page; width as usize],
        bars: None,
    })
}

/// How often the color changes along an edge.
fn changes(colors: &[Pixel], wide: bool) -> usize {
    let differs = |pair: &&[Pixel]| !similar(pair[0], pair[1], wide);
    colors.windows(2).filter(differs).count()
}

/// The height of what may be a status bar: the last strip of one color, if it is as high as
/// one. `rows` are the colors along the right edge.
fn last_strip(rows: &[Pixel], wide: bool, dpi: u32) -> Option<Option<i32>> {
    let border = scaled(BORDER_LOGICAL_PX, dpi);
    let above = rows.len().checked_sub(border as usize + 1)?;
    let run = rows[..=above]
        .iter()
        .rev()
        .take_while(|&&row| similar(row, rows[above], wide));
    let height = run.count() as i32 + border;
    let (least, most) = BAR_LOGICAL_PX;
    let bars = scaled(least, dpi)..=scaled(most, dpi);
    Some(Some(height).filter(|height| bars.contains(height)))
}

/// Whether the last `height` rows of a window are a status bar, which moves with its edge.
/// The free space below the cards of a page has one color too. But it goes on beside them, a
/// card can reach into it, and nothing is written there. `page` are rows above it.
fn is_status_bar(
    height: i32,
    page: std::ops::Range<usize>,
    right: &Strip,
    bottom: Option<&Strip>,
    dpi: u32,
) -> bool {
    let (rule, border) = (
        scaled(RULE_LOGICAL_PX, dpi) as usize,
        scaled(BORDER_LOGICAL_PX, dpi) as usize,
    );
    let edge = |s: &Strip| s.height.saturating_sub(height as usize);
    // A scroll bar can have the color of the status bar, but it has a thumb as well.
    let beside = border..(border + scaled(PADDING_LOGICAL_PX, dpi) as usize / 2).min(right.width);
    let below = (edge(right) + rule).min(right.height - 1);
    let goes_on = |i: &usize| {
        let at = |y: usize| right.px[y * right.width + right.width - 1 - i];
        let mut rows = page.clone().step_by(rule);
        rows.all(|y| similar(at(y), at(below), right.wide))
    };
    if beside.clone().filter(goes_on).count() * 2 > beside.len() {
        return false;
    }
    let Some(s) = bottom else {
        return true;
    };
    let above = edge(s).saturating_sub(rule) * s.width;
    let below = (edge(s) + rule).min(s.height - 1) * s.width;
    let mut votes: Vec<_> = s.px[below..below + s.width]
        .iter()
        .map(|&px| (key(px, s.wide), px))
        .collect();
    let Some((color, _)) = most_common(&mut votes) else {
        return false;
    };
    let crosses = |x: &usize| {
        let px = s.px[below + x];
        !similar(px, color, s.wide) && similar(px, s.px[above + x], s.wide)
    };
    let inner = below..(s.height - border.min(s.height)) * s.width;
    let is_ink = |px: &Pixel| apart(*px, color, s.wide) > 20;
    // A twentieth of the width is less than a card has.
    (0..s.width).filter(crosses).count() * 20 < s.width
        && s.px.get(inner).is_some_and(|px| px.iter().any(is_ink))
}

/// Where the caption buttons are, on a picture of [`buttons_strip`]. An app can draw its
/// own ones of any size, and its title can reach up to them. Each one is a small mark with
/// free space around it, so the leftmost one begins half of a gap before its mark.
fn caption_buttons(strip: &Strip, dpi: u32) -> Option<Buttons> {
    let px = |logical: i32| scaled(logical, dpi) as usize;
    let border = px(BORDER_LOGICAL_PX);
    let inner = strip.width.checked_sub(border).filter(|&inner| inner > 0)?;
    let rows = px(MARKS_LOGICAL_PX.0).min(strip.height)..strip.height;
    let mut is_filled = vec![false; inner];
    let mut votes = Vec::with_capacity(px(CLOSE_LOGICAL_PX));
    for y in rows {
        let row = &strip.px[y * strip.width..][..inner];
        votes.clear();
        let end = &row[inner.saturating_sub(px(CLOSE_LOGICAL_PX))..];
        votes.extend(end.iter().map(|&px| (key(px, strip.wide), px)));
        // A row without a color of its own has a picture behind the buttons.
        let (free, count) = most_common(&mut votes)?;
        if (count as f32) < votes.len() as f32 * CLEAR_SHARE {
            return None;
        }
        for (filled, &px) in is_filled.iter_mut().zip(row) {
            *filled |= apart(px, free, strip.wide) > 20;
        }
    }
    // Where marks start and end, counted from the right edge of the window.
    let mut marks: Vec<(usize, usize)> = Vec::new();
    for x in (0..inner).rev().filter(|&x| is_filled[x]) {
        let at = strip.width - 1 - x;
        match marks.last_mut() {
            Some(mark) if at - mark.1 <= px(MARK_LOGICAL_PX.1) => mark.1 = at + 1,
            _ => marks.push((at, at + 1)),
        }
    }
    let (least, most) = (px(APART_LOGICAL_PX.0), px(APART_LOGICAL_PX.1));
    let (mut end, mut gap, mut count) = (0, 0, 0);
    for &(from, until) in marks.iter().take(3) {
        let is_button = until - from <= px(MARK_LOGICAL_PX.0) && from - end <= most;
        if !is_button || count > 0 && from - end < least {
            break;
        }
        // The last one can be closer to the edge than to the next one.
        gap = if count == 0 { 2 * from } else { from - end };
        (end, count) = (until, count + 1);
    }
    let free = marks.get(count).map_or(strip.width, |mark| mark.0);
    // Less than three stand alone, or else something hides the others.
    let is_all = count == 3 || count > 0 && free - end > most;
    is_all.then(|| Buttons {
        width: (end + gap / 2).min(free) as i32,
        free: free as i32,
    })
}

/// How many columns at the right edge belong to a scroll bar, or just to the border if there
/// is none. Empty space there is no bar: the page's color continues it better, and at
/// another size of the window it can hold text.
fn scroll_bar(strip: &Strip, rows: std::ops::Range<usize>, most: usize, dpi: u32) -> i32 {
    let border = scaled(BORDER_LOGICAL_PX, dpi) as usize;
    let tall = scaled(TALL_LOGICAL_PX, dpi) as usize;
    let padding = scaled(PADDING_LOGICAL_PX, dpi) as usize;
    // Lengths and colors of what a column shows from top to bottom.
    let column = |x: usize| {
        let mut runs: Vec<(usize, Pixel)> = Vec::new();
        let mut above = None;
        for y in rows.clone() {
            let px = strip.px[y * strip.width + x];
            // Text is stronger than the photo that a page may have behind it.
            match runs.last_mut() {
                Some(run) if above.is_some_and(|a| apart(px, a, strip.wide) <= 20) => run.0 += 1,
                _ => runs.push((1, px)),
            }
            above = Some(px);
        }
        runs
    };
    let tall_colors = |runs: &[(usize, Pixel)]| -> Vec<Pixel> {
        let tall = runs.iter().filter(|run| run.0 >= tall);
        tall.map(|run| run.1).collect()
    };
    let page = tall_colors(&column(strip.width.saturating_sub(most + padding / 2 + 1)));
    let is_new = |px: &Pixel| page.iter().all(|&p| apart(*px, p, strip.wide) > 20);
    let mut bar = border_px(dpi);
    for i in border..most.min(strip.width) {
        let runs = column(strip.width - 1 - i);
        if runs.len() > SCROLL_BAR_CHANGES + 1 {
            break;
        }
        // A thumb or a track has a color of its own over a length that no letter has.
        if tall_colors(&runs).iter().any(is_new) {
            bar = i as i32 + 1;
        }
    }
    bar
}

/// The first index, step and length of a run of pixels.
type Line = (usize, usize, usize);

/// One background color per line. Each line may name a short part of itself that
/// decides alone if it is clear.
fn background(
    lines: impl Iterator<Item = (Option<Line>, Line)>,
    strip: &Strip,
    thin: usize,
) -> Vec<Pixel> {
    let mut votes = Vec::with_capacity(SAMPLES + 1);
    let mut vote = |(start, step, len): Line, share: f32| {
        let spread = if len > SAMPLES { SCATTER } else { 1 };
        votes.clear();
        votes.extend((0..len.min(SAMPLES)).map(|i| {
            let px = strip.px[start + (i * spread) % len * step];
            (key(px, strip.wide), px)
        }));
        let (px, count) = most_common(&mut votes)?;
        (count as f32 >= votes.len() as f32 * share).then_some(px)
    };
    let mut colors: Vec<Option<Pixel>> = lines
        .map(|(near, whole)| {
            near.and_then(|near| vote(near, PADDING_SHARE))
                .or_else(|| vote(whole, CLEAR_SHARE))
        })
        .collect();
    close_thin_marks(&mut colors, strip.wide, thin);
    clear_page(&mut colors, strip.wide);

    // A photo has no clear background. Continue its nearest plain line, or give
    // the whole edge one color.
    if colors.iter().all(Option::is_none) {
        let skip = strip.px.len().div_ceil(4096).max(1);
        let mut votes: Vec<_> = strip
            .px
            .iter()
            .step_by(skip)
            .map(|&px| (key(px, strip.wide), px))
            .collect();
        let px = most_common(&mut votes).map_or(0, |(px, _)| px);
        return vec![px; colors.len()];
    }
    let known: Vec<usize> = (0..colors.len()).filter(|&i| colors[i].is_some()).collect();
    (0..colors.len())
        .map(|i| {
            let next = known.partition_point(|&k| k < i);
            let near = [next.checked_sub(1), Some(next)]
                .into_iter()
                .flatten()
                .filter_map(|n| known.get(n))
                .min_by_key(|k| k.abs_diff(i));
            colors[*near.expect("one line is known")].expect("known lines have a color")
        })
        .collect()
}

fn most_common(votes: &mut [(u16, Pixel)]) -> Option<(Pixel, usize)> {
    votes.sort_unstable_by_key(|v| v.0);
    votes
        .chunk_by(|a, b| a.0 == b.0)
        .max_by_key(|run| run.len())
        .map(|run| (run[run.len() / 2].1, run.len()))
}

/// The first and last lines show the window's own border, which is no background.
fn without_border(lines: &mut [Pixel], border: usize) {
    let (last, border) = (lines.len(), border.min(lines.len() / 3));
    if border > 0 {
        let (first, end) = (lines[border], lines[last - border - 1]);
        lines[..border].fill(first);
        lines[last - border..].fill(end);
    }
}

/// Removes marks between two lines of the same color.
fn close_thin_marks(colors: &mut [Option<Pixel>], wide: bool, thin: usize) {
    let mut i = 1;
    while i < colors.len() {
        let Some(before) = colors[i - 1] else {
            i += 1;
            continue;
        };
        let same = |c: Option<Pixel>| c.is_some_and(|c| similar(c, before, wide));
        if !same(colors[i]) {
            let end = (i + thin + 1).min(colors.len());
            if let Some(resume) = (i + 1..end).find(|&j| same(colors[j])) {
                colors[i..resume].fill(Some(before));
                i = resume;
            }
        }
        i += 1;
    }
}

/// The most common color is the page. Anything between two parts of it lies on
/// the page. Bars and panels lie beside it, and keep their colors.
fn clear_page(colors: &mut [Option<Pixel>], wide: bool) {
    let mut votes: Vec<_> = colors
        .iter()
        .flatten()
        .map(|&px| (key(px, wide), px))
        .collect();
    let Some((page, _)) = most_common(&mut votes) else {
        return;
    };
    let is_page = |c: &Option<Pixel>| c.is_some_and(|c| similar(c, page, wide));
    if let (Some(first), Some(last)) = (
        colors.iter().position(is_page),
        colors.iter().rposition(is_page),
    ) {
        for color in &mut colors[first..=last] {
            if !is_page(color) {
                *color = Some(page);
            }
        }
    }
}

/// Blends the lines of a photo with their neighbors. A bar or page has one color for
/// at least `solid` lines, and keeps a sharp edge to anything that stands out from it.
fn soften(colors: &mut [Pixel], wide: bool, solid: usize, reach: usize) {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for i in 0..colors.len() {
        match runs.last_mut() {
            Some(run) if similar(colors[i], colors[run.0], wide) => run.1 = i + 1,
            _ => runs.push((i, i + 1)),
        }
    }
    let sharp = |a: &(usize, usize), b: &(usize, usize)| {
        (a.1 - a.0).max(b.1 - b.0) >= solid && apart(colors[b.0 - 1], colors[b.0], wide) > 12
    };
    let photos: Vec<_> = runs
        .chunk_by(|a, b| !sharp(a, b))
        .filter(|part| part.len() > 1)
        .map(|part| (part[0].0, part[part.len() - 1].1))
        .filter(|(from, to)| to - from >= solid)
        .collect();
    for (from, to) in photos {
        let mut sums = vec![[0f32; 3]];
        for &px in &colors[from..to] {
            let (sum, px) = (sums[sums.len() - 1], channels(px, wide));
            sums.push([0, 1, 2].map(|c| sum[c] + px[c]));
        }
        for i in 0..to - from {
            // The same distance to both sides, so the ends keep their color.
            let near = reach.min(i).min(to - from - 1 - i);
            let (a, b) = (sums[i - near], sums[i + near + 1]);
            let mean = [0, 1, 2].map(|c| (b[c] - a[c]) / (2 * near + 1) as f32);
            colors[from + i] = with_channels(colors[from + i], mean, wide);
        }
    }
}

/// The three color channels as stored: bytes, or half floats read as numbers.
fn channels(px: Pixel, wide: bool) -> [f32; 3] {
    if wide {
        [0, 16, 32].map(|shift| half_to_f32((px >> shift) as u16))
    } else {
        [16, 8, 0].map(|shift| f32::from((px >> shift) as u8))
    }
}

/// The same color with nothing that shows through.
fn solid(px: Pixel, wide: bool) -> Pixel {
    if wide {
        px & 0xffff_ffff_ffff | 0x3c00 << 48
    } else {
        px | 0xff00_0000
    }
}

/// How bright a color is, as light from 0 to 1. `white` is as bright as white in half floats.
pub(in crate::render::compositor) fn light(px: Pixel, wide: bool, white: f32) -> f32 {
    let [r, g, b] = channels(px, wide).map(|v| match (wide, v / 255.0) {
        (true, _) => v / white,
        (false, v) if v <= 0.04045 => v / 12.92,
        (false, v) => ((v + 0.055) / 1.055).powf(2.4),
    });
    (0.25 * r + 0.5 * g + 0.25 * b).clamp(0.0, 1.0)
}

fn with_channels(px: Pixel, [r, g, b]: [f32; 3], wide: bool) -> Pixel {
    if wide {
        let [r, g, b] = [r, g, b].map(|v| u64::from(f32_to_half(v)));
        px & !0xffff_ffff_ffff | r | g << 16 | b << 32
    } else {
        let [r, g, b] = [r, g, b].map(|v| (v + 0.5) as u64);
        px & !0xff_ffff | r << 16 | g << 8 | b
    }
}

fn half_to_f32(bits: u16) -> f32 {
    let exponent = i32::from(bits >> 10 & 31);
    let fraction = f32::from(bits & 1023) / 1024.0;
    let size = match exponent {
        0 => fraction * 2f32.powi(-14),
        _ => (1.0 + fraction) * 2f32.powi(exponent - 15),
    };
    if bits >> 15 == 1 { -size } else { size }
}

/// For the ordinary range of a desktop. Tiny numbers become zero.
fn f32_to_half(value: f32) -> u16 {
    let sign = if value < 0.0 { 0x8000 } else { 0 };
    let size = value.abs();
    if size < 2f32.powi(-14) {
        return sign;
    }
    let bits = size.min(65504.0).to_bits();
    let half = (bits >> 13) - (112 << 10) + (bits >> 12 & 1);
    sign | half.min(0x7bff) as u16
}

fn similar(a: Pixel, b: Pixel, wide: bool) -> bool {
    apart(a, b, wide) <= 6
}

/// The largest difference between two colors in any channel.
fn apart(a: Pixel, b: Pixel, wide: bool) -> u8 {
    let (a, b) = (rgb(a, wide), rgb(b, wide));
    let channel = |c: usize| a[c].abs_diff(b[c]);
    channel(0).max(channel(1)).max(channel(2))
}

fn key(px: Pixel, wide: bool) -> u16 {
    let [r, g, b] = rgb(px, wide).map(|c| u16::from(c >> 3));
    r << 10 | g << 5 | b
}

/// The color on a perceptual 8-bit scale. Only used to compare pixels.
fn rgb(px: Pixel, wide: bool) -> [u8; 3] {
    if wide {
        let table = half_table();
        [0, 16, 32].map(|shift| table[(px >> shift) as u16 as usize])
    } else {
        [(px >> 16) as u8, (px >> 8) as u8, px as u8]
    }
}

/// Half float to 8-bit gamma. Desktop white sits near 2.5 in scRGB.
fn half_table() -> &'static [u8] {
    static TABLE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        (0..=u16::MAX)
            .map(|bits| {
                let value = half_to_f32(bits).max(0.0);
                ((value / 2.5).min(1.0).powf(1.0 / 2.2) * 255.0) as u8
            })
            .collect()
    })
}

#[cfg(windows)]
pub(super) use active::*;

#[cfg(windows)]
mod active {
    use super::*;
    use crate::layout::WindowId;
    use crate::render::compositor::validation::shows_through;
    use crate::render::compositor::window_node::fitted::SeenBars;
    use crate::render::compositor::window_node::frame::Corner;
    use crate::render::d3d11::D3d11Context;
    use crate::timeline::intersect_rect;
    use crate::win32::Win32Backend;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{E_FAIL, HWND, POINT};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::DirectComposition::{
        IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionSurfaceFactory,
    };
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT,
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, WDA_NONE};
    use windows::core::{BOOL, Result};

    /// Sizes remembered per window, newest last.
    const SIZES_PER_WINDOW: usize = 4;

    /// A strip of a captured window on its way from the GPU.
    struct SentStrip {
        staging: ID3D11Texture2D,
        width: u32,
        height: u32,
        wide: bool,
    }

    impl SentStrip {
        fn send(
            gpu: &D3d11Context,
            texture: &ID3D11Texture2D,
            (x, y, w, h): (i32, i32, i32, i32),
        ) -> Result<Self> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            let wide = match desc.Format {
                DXGI_FORMAT_B8G8R8A8_UNORM => false,
                DXGI_FORMAT_R16G16B16A16_FLOAT => true,
                _ => return Err(E_FAIL.into()),
            };
            let (x, y, width, height) = (x as u32, y as u32, w as u32, h as u32);
            if x + width > desc.Width || y + height > desc.Height {
                return Err(E_FAIL.into());
            }
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            unsafe {
                gpu.device()
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))?
            };
            let staging = staging.ok_or(E_FAIL)?;
            let part = D3D11_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + width,
                bottom: y + height,
                back: 1,
            };
            let _guard = gpu.lock_context();
            unsafe {
                gpu.immediate_context().CopySubresourceRegion(
                    &staging,
                    0,
                    0,
                    0,
                    0,
                    texture,
                    0,
                    Some(&part),
                );
            }
            Ok(Self {
                staging,
                width,
                height,
                wide,
            })
        }

        /// `None` while the GPU still works on it.
        fn receive(&self, gpu: &D3d11Context, page_alpha: u8) -> Option<Result<Strip>> {
            let _guard = gpu.lock_context();
            let context = gpu.immediate_context();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            let flags = D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32;
            let map =
                unsafe { context.Map(&self.staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) };
            match map {
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return None,
                Err(e) => return Some(Err(e)),
                Ok(()) => {}
            }
            let (width, height) = (self.width as usize, self.height as usize);
            let mut px = Vec::with_capacity(width * height);
            for row in 0..height {
                unsafe {
                    let line = mapped
                        .pData
                        .cast::<u8>()
                        .add(row * mapped.RowPitch as usize);
                    if self.wide {
                        px.extend_from_slice(std::slice::from_raw_parts(line.cast(), width));
                    } else {
                        let line = std::slice::from_raw_parts(line.cast::<u32>(), width);
                        px.extend(line.iter().map(|&p| Pixel::from(p)));
                    }
                }
            }
            unsafe { context.Unmap(&self.staging, 0) };
            if !shows_through(page_alpha) {
                px.iter_mut().for_each(|px| *px = solid(*px, self.wide));
            }
            Some(Ok(Strip {
                width,
                height,
                wide: self.wide,
                px,
            }))
        }
    }

    /// Both edges and the caption buttons of a captured window on their way from the GPU.
    struct SentEdges {
        from: Wanted,
        page_alpha: u8,
        strips: [SentStrip; 3],
        read: [Option<Strip>; 3],
    }

    /// More would only pile up copies of windows that keep changing.
    const MOST_SENT: usize = 4;

    /// Colors along both edges, ready to stretch over a gap.
    pub(in crate::render::compositor) struct FillSurfaces {
        /// One pixel wide, as tall as the window.
        pub right: Option<IDCompositionSurface>,
        /// One pixel tall, as wide as the window.
        pub bottom: Option<IDCompositionSurface>,
    }

    impl FillSurfaces {
        fn new(
            gpu: &D3d11Context,
            factory: &IDCompositionSurfaceFactory,
            fill: &EdgeFill,
        ) -> Result<Self> {
            let format = pixel_format(fill.wide);
            let alpha_mode = if fill.is_solid() {
                DXGI_ALPHA_MODE_IGNORE
            } else {
                DXGI_ALPHA_MODE_PREMULTIPLIED
            };
            let surface = |px: &[Pixel], width: usize, height: usize| -> Result<_> {
                if px.is_empty() {
                    return Ok(None);
                }
                let (w, h) = (width as u32, height as u32);
                let surface = unsafe { factory.CreateSurface(w, h, format, alpha_mode)? };
                paint_colors(gpu, &surface, px, fill.wide, w)?;
                Ok(Some(surface))
            };
            Ok(Self {
                right: surface(&fill.right, 1, fill.right.len())?,
                bottom: surface(&fill.bottom, fill.bottom.len(), 1)?,
            })
        }
    }

    fn pixel_format(wide: bool) -> DXGI_FORMAT {
        if wide {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        }
    }

    /// Paints a surface of the matching [`pixel_format`] with rows of `width` pixels.
    pub(in crate::render::compositor) fn paint_colors(
        gpu: &D3d11Context,
        surface: &IDCompositionSurface,
        px: &[Pixel],
        wide: bool,
        width: u32,
    ) -> Result<()> {
        let size = if wide { 8 } else { 4 };
        let height = px.len() as u32 / width;
        let bytes: Vec<u8> = px
            .iter()
            .flat_map(|p| p.to_le_bytes().into_iter().take(size as usize))
            .collect();
        let _guard = gpu.lock_context();
        let mut at = POINT::default();
        unsafe {
            let texture: ID3D11Texture2D = surface.BeginDraw(None, &mut at)?;
            let part = D3D11_BOX {
                left: at.x as u32,
                top: at.y as u32,
                front: 0,
                right: at.x as u32 + width,
                bottom: at.y as u32 + height,
                back: 1,
            };
            gpu.immediate_context().UpdateSubresource(
                &texture,
                0,
                Some(&part),
                bytes.as_ptr().cast(),
                width * size,
                0,
            );
            surface.EndDraw()
        }
    }

    struct Known {
        fill: EdgeFill,
        title: u64,
        surfaces: Option<Rc<FillSurfaces>>,
    }

    impl Known {
        fn covers(&self, title: u64, size: (i32, i32), (across, down): (bool, bool)) -> bool {
            self.fill.size.0.abs_diff(size.0) <= 2
                && self.fill.size.1.abs_diff(size.1) <= 2
                && (title == 0 || self.title == title)
                && !(across && self.fill.right.is_empty())
                && !(down && self.fill.bottom.is_empty())
        }
    }

    /// A window whose edges have to be read from the screen.
    #[derive(Clone, Copy)]
    pub(in crate::render::compositor) struct Wanted {
        pub window: WindowId,
        pub hwnd: isize,
        pub title: u64,
        pub frame: Rect,
        pub dpi: u32,
        /// The edges that need colors.
        pub axes: (bool, bool),
        /// Whether the scroll bar and the status bar matter too.
        pub bars: bool,
        /// Nothing is known yet, so the part that others do not cover is better than nothing.
        pub is_new: bool,
    }

    impl Wanted {
        fn frame_edges(&self) -> (i32, i32) {
            Win32Backend::frame_edges(self.hwnd, border_px(self.dpi))
        }
    }

    /// What was on the screen.
    struct Reading {
        taken: Instant,
        /// The last part is empty if something covered the window's corner.
        edges: Vec<(Wanted, EdgeFill, Option<Corner>)>,
        /// The windows that others cover in part.
        glimpses: Vec<(Wanted, EdgeFill)>,
    }

    /// A corner that could not be read this often is left alone.
    const CORNER_TRIES: u32 = 4;

    /// Background colors of the managed windows. Most are learned from idle
    /// captures. The rest are read from the screen on a helper thread.
    #[derive(Default)]
    pub(in crate::render::compositor) struct EdgeFills {
        known: HashMap<WindowId, Vec<Known>>,
        /// The rest of the windows, as far as somebody could see them.
        glimpses: HashMap<WindowId, EdgeFill>,
        bars: HashMap<WindowId, SeenBars>,
        /// The corner of a window and the scale the window had then.
        /// For every scale that the window has been seen at.
        corners: HashMap<(WindowId, u32), Corner>,
        corner_tries: HashMap<(WindowId, u32), u32>,
        dark: HashMap<WindowId, bool>,
        stacked: HashSet<WindowId>,
        reader: Option<(Sender<Vec<Wanted>>, Receiver<Reading>)>,
        unanswered: usize,
        sent: Vec<SentEdges>,
        /// The windows no longer look like themselves on screen after this time.
        usable_until: Option<Instant>,
        landed: Vec<Wanted>,
        /// Makes the surfaces, see [`Self::free_memory`].
        factory: Option<IDCompositionSurfaceFactory>,
    }

    fn factory_in<'a>(
        slot: &'a mut Option<IDCompositionSurfaceFactory>,
        gpu: &D3d11Context,
        device: &IDCompositionDesktopDevice,
    ) -> Result<&'a IDCompositionSurfaceFactory> {
        if slot.is_none() {
            *slot = Some(unsafe { device.CreateSurfaceFactory(gpu.dxgi_device())? });
        }
        slot.as_ref().ok_or_else(|| E_FAIL.into())
    }

    impl EdgeFills {
        pub fn learn(&mut self, window: WindowId, title: u64, mut fill: EdgeFill) {
            if let Some(bars) = fill.bars {
                self.bars.entry(window).or_default().learn(fill.size, bars);
            }
            self.glimpses.remove(&window);
            let sizes = self.known.entry(window).or_default();
            let same = |k: &Known| k.fill.size == fill.size && k.title == title;
            let old = sizes.iter().position(same).map(|i| sizes.remove(i));
            if let Some(old) = old
                && old.fill.wide == fill.wide
            {
                // A screen read may cover one axis only.
                if fill.right.is_empty() {
                    fill.right = old.fill.right;
                }
                if fill.bottom.is_empty() {
                    fill.bottom = old.fill.bottom;
                }
            }
            if sizes.len() >= SIZES_PER_WINDOW {
                sizes.remove(0);
            }
            sizes.push(Known {
                fill,
                title,
                surfaces: None,
            });
        }

        pub fn remove(&mut self, window: WindowId) {
            self.known.remove(&window);
            self.glimpses.remove(&window);
            self.bars.remove(&window);
            self.corners.retain(|&(w, _), _| w != window);
            self.corner_tries.retain(|&(w, _), _| w != window);
            self.dark.remove(&window);
            self.stacked.remove(&window);
            self.sent.retain(|s| s.from.window != window);
            self.landed.retain(|w| w.window != window);
        }

        pub fn set_stacked_windows(&mut self, stacked: HashSet<WindowId>) {
            self.stacked = stacked;
        }

        pub fn set_stacked_state(&mut self, window: WindowId, stacked: bool) {
            if stacked {
                self.stacked.insert(window);
            } else {
                self.stacked.remove(&window);
            }
        }

        pub fn is_stacked(&self, window: WindowId) -> bool {
            self.stacked.contains(&window)
        }

        pub fn bars(&self, window: WindowId) -> Option<&SeenBars> {
            self.bars.get(&window)
        }

        pub fn is_new(&self, window: WindowId) -> bool {
            !self.known.contains_key(&window) && !self.glimpses.contains_key(&window)
        }

        /// Whether a resting window should be looked at. Asks a few times at most.
        pub fn wants_corner(&mut self, window: WindowId, dpi: u32) -> bool {
            if self.unanswered > 0 || self.corner(window, dpi).is_some() {
                return false;
            }
            let tries = self.corner_tries.entry((window, dpi)).or_default();
            *tries += 1;
            *tries <= CORNER_TRIES
        }

        /// The corner of the window, if it was measured at this scale.
        pub fn corner(&self, window: WindowId, dpi: u32) -> Option<Corner> {
            self.corners.get(&(window, dpi)).copied()
        }

        /// How bright the window is at its upper, lower left and lower right corners.
        pub fn corner_light(&self, window: WindowId, dpi: u32, white: f32) -> Option<[f32; 3]> {
            let both = |k: &&Known| !k.fill.right.is_empty() && !k.fill.bottom.is_empty();
            let fill = &self.known.get(&window)?.iter().rev().find(both)?.fill;
            let near = scaled(CORNER_LOGICAL_PX, dpi) as usize;
            let (rows, columns) = (&fill.right, &fill.bottom);
            let far = columns.len().checked_sub(near + 1)?;
            let corners = [rows.get(near)?, columns.get(near)?, &columns[far]];
            Some(corners.map(|&px| light(px, fill.wide, white)))
        }

        /// Whether the window has a dark title bar. A closed window keeps its last answer.
        pub fn is_dark(&mut self, window: WindowId, hwnd: Option<isize>) -> bool {
            let mut dark = BOOL::default();
            let asked = hwnd.is_some_and(|hwnd| {
                unsafe {
                    DwmGetWindowAttribute(
                        HWND(hwnd as *mut _),
                        DWMWA_USE_IMMERSIVE_DARK_MODE,
                        (&raw mut dark).cast(),
                        size_of::<BOOL>() as u32,
                    )
                }
                .is_ok()
            });
            if asked {
                self.dark.insert(window, dark.as_bool());
            }
            self.dark.get(&window).copied().unwrap_or(false)
        }

        /// Surfaces belong to a graphics device, and frames to a display's scale.
        pub fn clear(&mut self) {
            self.known.clear();
            self.glimpses.clear();
            self.sent.clear();
            self.corners.clear();
            self.corner_tries.clear();
            self.factory = None;
        }

        /// Saves the next motion 0.6 ms.
        pub fn prepare(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
        ) -> Result<()> {
            factory_in(&mut self.factory, gpu, device).map(|_| ())
        }

        /// DirectComposition puts edges of about the same length next to each other into a
        /// texture of 4 to 11 MB, and keeps all of these as long as their factory lives. The
        /// colors stay here, so new surfaces take no time.
        pub fn free_memory(&mut self) {
            for known in self.known.values_mut().flatten() {
                known.surfaces = None;
            }
            self.factory = None;
        }

        pub fn knows(&self, w: &Wanted) -> bool {
            let size = (w.frame.width, w.frame.height);
            let mut sizes = self.known.get(&w.window).into_iter().flatten();
            sizes.any(|k| k.covers(w.title, size, w.axes))
        }

        /// The screen shows a see-through window mixed with what lies below it. Colors that
        /// a capture brought, even of another size, come closer.
        pub fn prefers_guess(&self, w: &Wanted) -> bool {
            self.shows_through(w.window)
                || self.known.contains_key(&w.window) && Win32Backend::opacity(w.hwnd) < 255
        }

        /// Whether one sees what lies behind the page, as far as a capture has told.
        pub fn shows_through(&self, window: WindowId) -> bool {
            let mut sizes = self.known.get(&window).into_iter().flatten();
            sizes.any(|k| !k.fill.is_solid())
        }

        /// Colors for an image of `size` that cover the given axes.
        pub fn find(
            &mut self,
            gpu: &D3d11Context,
            device: &IDCompositionDesktopDevice,
            window: WindowId,
            title: u64,
            size: (i32, i32),
            axes: (bool, bool),
        ) -> Option<Rc<FillSurfaces>> {
            let known = self
                .known
                .get_mut(&window)?
                .iter_mut()
                .rfind(|k| k.covers(title, size, axes))?;
            if known.surfaces.is_none() {
                let factory = factory_in(&mut self.factory, gpu, device).ok()?;
                let surfaces = FillSurfaces::new(gpu, factory, &known.fill).ok()?;
                known.surfaces = Some(Rc::new(surfaces));
            }
            known.surfaces.clone()
        }

        /// The same for a window that has not been seen at this size or with this page. Its
        /// newest colors are a better guess than an empty gap.
        pub fn find_or_guess(
            &mut self,
            (gpu, device): (&D3d11Context, &IDCompositionDesktopDevice),
            window: WindowId,
            title: u64,
            size: (i32, i32),
            axes: (bool, bool),
        ) -> Option<Rc<FillSurfaces>> {
            let known = self.find(gpu, device, window, title, size, axes);
            let (across, down) = axes;
            if known.is_some() || !across && !down {
                return known;
            }
            let fits =
                |f: &EdgeFill| !(across && f.right.is_empty() || down && f.bottom.is_empty());
            let known = self.known.get(&window);
            let known = known.and_then(|k| k.iter().map(|k| &k.fill).rfind(|f| fits(f)));
            let known = known.or_else(|| self.glimpses.get(&window))?;
            let sized = |colors: &[Pixel], len: i32| match colors {
                [] => Vec::new(),
                _ => resample(colors, len.max(1) as usize),
            };
            let fill = EdgeFill {
                size,
                right: sized(&known.right, size.1),
                bottom: sized(&known.bottom, size.0),
                ..known.clone()
            };
            let factory = factory_in(&mut self.factory, gpu, device).ok()?;
            FillSurfaces::new(gpu, factory, &fill).ok().map(Rc::new)
        }

        /// Reads the edges of a captured window without waiting for the GPU, which can be
        /// busy with the app. [`Self::receive`] learns them.
        pub fn send(
            &mut self,
            gpu: &D3d11Context,
            (texture, page_alpha): (&ID3D11Texture2D, u8),
            from: Wanted,
        ) {
            self.sent.retain(|s| s.from.window != from.window);
            if self.sent.len() >= MOST_SENT {
                self.sent.remove(0);
            }
            let size = (from.frame.width, from.frame.height);
            let [right, bottom] = strips(size, from.dpi);
            let parts = [right, bottom, buttons_strip(size, from.dpi)];
            if let [Ok(right), Ok(bottom), Ok(buttons)] =
                parts.map(|part| SentStrip::send(gpu, texture, part))
            {
                self.sent.push(SentEdges {
                    from,
                    page_alpha,
                    strips: [right, bottom, buttons],
                    read: [None, None, None],
                });
            }
        }

        /// Learns what has arrived from the GPU.
        pub fn receive(&mut self, gpu: &D3d11Context) {
            for mut edges in std::mem::take(&mut self.sent) {
                let mut failed = false;
                for (strip, read) in edges.strips.iter().zip(&mut edges.read) {
                    if read.is_none()
                        && let Some(result) = strip.receive(gpu, edges.page_alpha)
                    {
                        failed |= result.is_err();
                        *read = result.ok();
                    }
                }
                if let [Some(right), Some(bottom), Some(buttons)] = &edges.read {
                    let from = edges.from;
                    let size = (from.frame.width, from.frame.height);
                    let mut fill = EdgeFill::from_strips(
                        size,
                        from.dpi,
                        from.frame_edges(),
                        Some(right),
                        Some(bottom),
                    );
                    if let Some(bars) = &mut fill.bars {
                        bars.caption = caption_buttons(buttons, from.dpi);
                    }
                    self.learn(from.window, from.title, fill);
                    self.landed.push(from);
                } else if !failed {
                    self.sent.push(edges);
                }
            }
        }

        /// Reads the edges of visible windows in the background. Ask while they
        /// are still on screen in their old place, and call [`Self::expire_at`]
        /// with the time that ends.
        pub fn read_screen(&mut self, wanted: Vec<Wanted>) {
            if wanted.is_empty() {
                return;
            }
            let (requests, _) = self.reader.get_or_insert_with(|| {
                let (request_tx, request_rx) = mpsc::channel::<Vec<Wanted>>();
                let (fill_tx, fill_rx) = mpsc::channel();
                std::thread::spawn(move || {
                    for wanted in request_rx {
                        let _ = fill_tx.send(read_edges(&wanted));
                    }
                });
                (request_tx, fill_rx)
            });
            if requests.send(wanted).is_ok() {
                self.unanswered += 1;
                self.usable_until = None;
            }
        }

        /// Waits for colors that were asked for just before a motion. Without
        /// them the first frames would show repeated pixels.
        pub fn wait(&mut self, limit: Duration) {
            let deadline = Instant::now() + limit;
            while self.unanswered > 0
                && let Some((_, fills)) = &self.reader
                && let Ok(reading) =
                    fills.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                self.unanswered -= 1;
                self.keep(reading);
            }
        }

        /// Takes what the helper thread has read since the last call.
        pub fn arrived(&mut self) -> Vec<Wanted> {
            self.wait(Duration::ZERO);
            std::mem::take(&mut self.landed)
        }

        /// A later reading would show a moving tile or the wallpaper.
        pub fn expire_at(&mut self, at: Instant) {
            self.usable_until = Some(at);
        }

        fn keep(&mut self, reading: Reading) {
            if self.usable_until.is_some_and(|until| reading.taken > until) {
                return;
            }
            for (wanted, fill) in reading.glimpses {
                if !self.known.contains_key(&wanted.window) {
                    self.glimpses.insert(wanted.window, fill);
                    self.landed.push(wanted);
                }
            }
            for (wanted, fill, frame) in reading.edges {
                // Nobody would ever forget what is learned about a closed window.
                if Win32Backend::current_pid(wanted.hwnd).is_none() {
                    continue;
                }
                if let Some(frame) = frame {
                    let place = (wanted.window, wanted.dpi);
                    self.corners.insert(place, frame);
                    self.corner_tries.remove(&place);
                }
                if self.prefers_guess(&wanted) {
                    continue;
                }
                self.learn(wanted.window, wanted.title, fill);
                self.landed.push(wanted);
            }
        }
    }

    fn read_edges(wanted: &[Wanted]) -> Reading {
        let on_screen = |part: (i32, i32, i32, i32), frame: Rect| {
            Rect::new(frame.x + part.0, frame.y + part.1, part.2, part.3)
        };
        let shown = wanted.iter().filter(|w| !is_protected(w));
        let (free, mut covered): (Vec<&Wanted>, Vec<&Wanted>) = shown.partition(|w| is_free(w));
        covered.retain(|w| w.is_new);
        let jobs: Vec<_> = free
            .into_iter()
            .map(|w| {
                let size = (w.frame.width, w.frame.height);
                let [right, bottom] = strips(size, w.dpi);
                // The bars show only on the right.
                let right = (w.axes.0 || w.bars).then(|| on_screen(right, w.frame));
                let bottom = w.axes.1.then(|| on_screen(bottom, w.frame));
                // A new window has it measured once it rests.
                let corner = w
                    .bars
                    .then(|| on_screen((0, 0, CORNER_PX, CORNER_PX), w.frame));
                (w, right, bottom, corner)
            })
            .collect();
        let parts = jobs
            .iter()
            .flat_map(|(_, r, b, corner)| [*r, *b, *corner])
            .flatten()
            .chain(covered.iter().map(|w| w.frame))
            .collect();
        let areas = merge_reads(parts);
        let screens = areas.iter().map(|&area| read_screen_area(area));
        let screens = screens.collect::<Option<Vec<_>>>();
        let taken = Instant::now();
        let Some(screens) = screens else {
            return Reading {
                taken,
                edges: Vec::new(),
                glimpses: Vec::new(),
            };
        };
        let screen_of = |part: Rect| {
            let holds = |all: &Rect| intersect_rect(*all, part) == Some(part);
            let at = areas.iter().position(holds).expect("every part is read");
            (areas[at], &screens[at])
        };
        let glimpses = covered.into_iter().filter_map(|w| {
            let (all, screen) = screen_of(w.frame);
            let (left, top) = (w.frame.x, w.frame.y);
            let is_seen =
                |x: i32, y: i32| Win32Backend::window_at_point(left + x, top + y) == Some(w.hwnd);
            let at = |x: i32, y: i32| {
                let row = (top + y - all.y) as usize * all.width as usize;
                Pixel::from(screen[row + (left + x - all.x) as usize] | 0xff00_0000)
            };
            let fill = glimpse((w.frame.width, w.frame.height), w.dpi, is_seen, at)?;
            Some((*w, fill))
        });
        let glimpses = glimpses.collect();
        let crop = |part: Rect| {
            let (all, screen) = screen_of(part);
            let (x, y) = ((part.x - all.x) as usize, (part.y - all.y) as usize);
            let (w, h) = (part.width as usize, part.height as usize);
            Strip {
                width: w,
                height: h,
                wide: false,
                px: (y..y + h)
                    .flat_map(|row| &screen[row * all.width as usize + x..][..w])
                    .map(|&p| Pixel::from(p | 0xff00_0000))
                    .collect(),
            }
        };
        let edges = jobs
            .into_iter()
            .map(|(w, right, bottom, corner)| {
                let (right, bottom) = (right.map(crop), bottom.map(crop));
                let size = (w.frame.width, w.frame.height);
                let fill = EdgeFill::from_strips(
                    size,
                    w.dpi,
                    w.frame_edges(),
                    right.as_ref(),
                    bottom.as_ref(),
                );
                let frame = corner
                    .filter(|_| is_corner_free(w))
                    .map(|corner| Corner::from_run(border_start(&crop(corner))));
                (*w, fill, frame)
            })
            .collect();
        Reading {
            taken,
            edges,
            glimpses,
        }
    }

    /// Where the solid run of the top border starts, on a picture of the top left corner.
    /// `None` if the window has no border of one color.
    fn border_start(corner: &Strip) -> Option<i32> {
        let last = corner.width - 1;
        let at = |x: usize, y: usize| corner.px[y * corner.width + x];
        let border = at(last, 0);
        // A border is one to three pixels thick, on both sides.
        let thin = |run: usize| (1..=3).contains(&run);
        let across = (0..last).take_while(|&y| at(last, y) == border).count();
        let down = (0..last).take_while(|&x| at(x, last) == border).count();
        (thin(across) && thin(down))
            .then(|| (0..=last).rev().take_while(|&x| at(x, 0) == border).last())
            .flatten()
            .map(|x| x as i32)
    }

    fn is_corner_free(w: &Wanted) -> bool {
        let last = CORNER_PX - 1;
        [(last, 0), (0, last), (last, last)].iter().all(|&(x, y)| {
            let at = Win32Backend::window_at_point(w.frame.x + x, w.frame.y + y);
            at == Some(w.hwnd)
        })
    }

    /// Protected windows read as black.
    fn is_protected(w: &Wanted) -> bool {
        let mut affinity = WDA_NONE.0;
        let _ = unsafe { GetWindowDisplayAffinity(HWND(w.hwnd as *mut _), &mut affinity) };
        affinity != WDA_NONE.0
    }

    /// A covered window shows its cover.
    fn is_free(w: &Wanted) -> bool {
        let x = w.frame.right() - (w.frame.width / 8).max(1);
        [1, 2, 3].iter().all(|i| {
            let y = w.frame.y + w.frame.height * i / 4;
            Win32Backend::window_at_point(x, y) == Some(w.hwnd)
        })
    }

    fn read_screen_area(area: Rect) -> Option<Vec<u32>> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: area.width,
                biHeight: -area.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok();
            let px = bitmap.and_then(|bitmap| {
                let previous = SelectObject(memory, HGDIOBJ(bitmap.0));
                let copied = BitBlt(
                    memory,
                    0,
                    0,
                    area.width,
                    area.height,
                    Some(screen),
                    area.x,
                    area.y,
                    SRCCOPY,
                )
                .is_ok();
                let len = (area.width * area.height) as usize;
                let px =
                    copied.then(|| std::slice::from_raw_parts(bits.cast::<u32>(), len).to_vec());
                SelectObject(memory, previous);
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                px
            });
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            px
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame of the window is as wide as its border.
    fn measure(
        size: (i32, i32),
        dpi: u32,
        right: Option<&Strip>,
        bottom: Option<&Strip>,
    ) -> EdgeFill {
        let border = border_px(dpi);
        EdgeFill::from_strips(size, dpi, (border, border), right, bottom)
    }

    const TITLE: Pixel = 0xff2b_2f3a;
    const PAGE: Pixel = 0xff46_4d5c;
    const TEXT: Pixel = 0xffcc_d2d8;
    const STATUS: Pixel = 0xff20_7ac0;

    fn strip(width: usize, height: usize, paint: impl Fn(usize, usize) -> Pixel) -> Strip {
        Strip {
            width,
            height,
            wide: false,
            px: (0..width * height)
                .map(|i| paint(i % width, i / width))
                .collect(),
        }
    }

    #[test]
    fn text_and_thin_rules_vanish_while_bars_stay_crisp() {
        let app = strip(120, 400, |x, y| match y {
            0..32 => TITLE,
            380.. => STATUS,
            // Glyphs cover a third of a text row.
            _ if y % 20 < 11 && x % 3 == 0 => TEXT,
            // A rule across the whole width.
            200..203 => TEXT,
            _ => PAGE,
        });
        let fill = measure((900, 400), 96, Some(&app), None);
        assert_eq!(fill.right.len(), 400);
        assert!(fill.bottom.is_empty());
        for (y, &px) in fill.right.iter().enumerate() {
            let expected = match y {
                0..32 => TITLE,
                380.. => STATUS,
                _ => PAGE,
            };
            assert_eq!(px, expected, "row {y}");
        }
    }

    #[test]
    fn what_is_seen_of_a_covered_window_tells_its_colors() {
        let size = (600, 400);
        let text = |x: i32, y: i32| y % 20 < 11 && x % 3 == 0;
        let app = |x: i32, y: i32| match y {
            0..30 if (10..90).contains(&x) && text(x, y) => TEXT,
            0..30 => TITLE,
            _ if text(x, y) => TEXT,
            _ => PAGE,
        };
        let row = |fill: &EdgeFill, y: usize| fill.right[y];
        // Only the lower left corner shows, and a part of the title bar.
        let is_seen = |x: i32, y: i32| x < 200 && y > 220 || x > 380 && y < 90;
        let at = |x: i32, y: i32| if is_seen(x, y) { app(x, y) } else { STATUS };
        let fill = glimpse(size, 96, is_seen, at).unwrap();
        assert_eq!((fill.right.len(), fill.bottom.len()), (400, 600));
        assert_eq!((row(&fill, 0), row(&fill, 29)), (TITLE, TITLE));
        assert_eq!((row(&fill, 30), row(&fill, 399)), (PAGE, PAGE));
        assert!(fill.bottom.iter().all(|&px| px == PAGE) && fill.bars.is_none());
        // Without the title bar, the color of the page is still better than nothing.
        let is_seen = |x: i32, y: i32| x < 200 && y > 220;
        let fill = glimpse(size, 96, is_seen, at).unwrap();
        assert!(fill.right.iter().all(|&px| px == PAGE));
        // Its shadow is all that a window leaves of another one.
        assert!(glimpse(size, 96, |x, _| x < 30, at).is_none());
        assert!(glimpse((3, 3), 96, |_, _| false, at).is_none());
        assert!(glimpse((3, 3), 96, |_, _| true, at).is_some());
    }

    #[test]
    fn a_photo_continues_without_stripes_and_keeps_its_scroll_bar() {
        let gray = |v: usize| 0xff00_0000 | (v << 16 | v << 8 | v) as Pixel;
        for wide in [false, true] {
            // A title bar over a photo that gets darker and flickers from row to
            // row. A scroll bar thumb lies on the photo.
            let mut app = strip(120, 400, |x, y| match y {
                0..32 => TITLE,
                200..260 if x > 105 => gray(140),
                _ => gray(110 - y / 5 + (y * 7) % 13),
            });
            if wide {
                app.wide = true;
                for px in &mut app.px {
                    let [r, g, b] = channels(*px, false).map(|v| v / 100.0);
                    *px = with_channels(0x3c00 << 48, [r, g, b], true);
                }
            }
            let fill = measure((900, 400), 96, Some(&app), None);
            let step = |y: usize| apart(fill.right[y], fill.right[y - 1], wide);
            assert!(step(32) > 20, "the title bar keeps a sharp edge");
            let worst = (60..380).map(step).max().unwrap();
            assert!(worst <= 2, "a stripe of {worst} levels, wide: {wide}");
            assert!(apart(fill.right[60], fill.right[380], wide) > 30);
            assert_eq!(fill.bars.unwrap().right, 14);
        }
    }

    #[test]
    fn half_floats_survive_a_round_trip() {
        for bits in [0u16, 0x3c00, 0x4100, 0x2e66, 0xbc00, 0x7bff] {
            assert_eq!(f32_to_half(half_to_f32(bits)), bits);
        }
    }

    #[test]
    fn the_status_bar_is_measured_and_a_page_without_one_moves_only_its_border() {
        let app = |bar: usize| {
            let part = strip(120, 400, move |_, y| match y {
                399.. => TITLE,
                _ if y >= 400 - bar => STATUS,
                _ => PAGE,
            });
            let fill = measure((900, 400), 96, Some(&part), None);
            fill.bars.unwrap().bottom
        };
        assert_eq!(app(22), 22);
        assert_eq!(app(0), border_px(96));
        // A large footer is part of the page.
        assert_eq!(app(150), border_px(96));
        let unknown = measure((900, 400), 96, None, None);
        assert_eq!(unknown.bars, None);
    }

    #[test]
    fn a_strip_without_text_or_with_a_card_across_it_is_no_status_bar() {
        const CARD: Pixel = 0xff60_6878;
        let bar = |bottom: Option<&dyn Fn(usize, usize) -> Pixel>| {
            let right = strip(114, 400, |_, y| if y >= 376 { STATUS } else { PAGE });
            let bottom = bottom.map(|paint| strip(900, 156, paint));
            let fill = measure((900, 400), 96, Some(&right), bottom.as_ref());
            fill.bars.unwrap().bottom
        };
        // A sidebar can have the color of the bar.
        let is_text = |x: usize, y: usize| (140..146).contains(&y) && x < 200 && x % 5 < 2;
        let editor = |x: usize, y: usize| match y {
            _ if is_text(x, y) => TEXT,
            132.. => STATUS,
            _ if x < 400 => STATUS,
            _ => PAGE,
        };
        assert_eq!(bar(Some(&editor)), 24);
        assert_eq!(bar(None), 24, "only the height moves the bar");
        let card = |x: usize, y: usize| match y {
            _ if is_text(x, y) => TEXT,
            0..150 if (300..500).contains(&x) => CARD,
            _ => editor(x, y),
        };
        assert_eq!(bar(Some(&card)), border_px(96));
        let empty = |_: usize, y: usize| if y >= 132 { STATUS } else { PAGE };
        assert_eq!(bar(Some(&empty)), border_px(96));
    }

    #[test]
    fn the_free_space_around_the_columns_of_a_page_is_no_status_bar() {
        // The last column ends before the right and the bottom edge.
        let page = |around: Pixel| {
            let right = strip(114, 400, |x, y| match x < 96 && y < 376 {
                true => PAGE,
                false => around,
            });
            let fill = measure((900, 400), 96, Some(&right), None);
            fill.bars.unwrap()
        };
        assert_eq!(page(TITLE).bottom, border_px(96));
        // An old scroll bar has the color of the status bar, and a thumb.
        let app = strip(114, 400, |x, y| match (x, y) {
            (97.., 200..260) => TEXT,
            (97.., _) | (_, 376..) => STATUS,
            _ => PAGE,
        });
        let fill = measure((900, 400), 96, Some(&app), None);
        assert_eq!(
            fill.bars,
            Some(EdgeBars {
                right: 17,
                bottom: 24,
                frame: (1, 1),
                caption: None,
            })
        );
    }

    #[test]
    fn columns_keep_the_sidebar_apart_from_the_page() {
        // The text ends in the middle of a line.
        let app = strip(300, 156, |x, y| match x {
            0..80 => TITLE,
            _ if y % 20 < 6 && x < 260 && x % 3 == 0 => TEXT,
            _ => PAGE,
        });
        let fill = measure((300, 500), 96, None, Some(&app));
        assert!(fill.bottom[..80].iter().all(|&p| p == TITLE));
        assert!(fill.bottom[80..].iter().all(|&p| p == PAGE));
    }

    #[test]
    fn a_bubble_or_card_does_not_continue_past_its_own_edge() {
        const CARD: Pixel = 0xff60_6060;
        // 18 px of scroll bar, 20 px of padding, then the content.
        let chat = strip(114, 500, |x, y| match (x, y) {
            (_, 0..32) => TITLE,
            (_, 480..) => STATUS,
            (..76, 100..180) => CARD,
            // Cut off by the status bar, so the page shows only above it.
            (..76, 400..) => CARD,
            _ => PAGE,
        });
        let full_width = strip(114, 500, |_, y| match y {
            0..32 => TITLE,
            480.. => STATUS,
            100..180 => CARD,
            _ => PAGE,
        });
        for app in [chat, full_width] {
            let fill = measure((900, 500), 96, Some(&app), None);
            for (y, &px) in fill.right.iter().enumerate() {
                let expected = match y {
                    0..32 => TITLE,
                    480.. => STATUS,
                    _ => PAGE,
                };
                assert_eq!(px, expected, "row {y}");
            }
        }
        // A panel beside the page is not on it.
        let panel = strip(114, 500, |_, y| if y < 300 { PAGE } else { CARD });
        let fill = measure((900, 500), 96, Some(&panel), None);
        assert_eq!((fill.right[299], fill.right[300]), (PAGE, CARD));
    }

    #[test]
    fn a_page_continues_past_the_column_before_its_padding() {
        // Close enough to the page not to count as a scroll bar.
        const COLUMN: Pixel = 0xff50_5768;
        let app = |is_column: &dyn Fn(usize, usize) -> bool| {
            let part = strip(114, 500, |x, y| match y {
                0..32 => TITLE,
                _ if is_column(x, y) => COLUMN,
                _ => PAGE,
            });
            let fill = measure((900, 500), 96, Some(&part), None);
            assert_eq!(fill.bars.unwrap().right, border_px(96));
            fill.right
        };
        for padding in [8, 12, 18, 24] {
            let board = app(&|x, y| x < 114 - padding && (60..470).contains(&y));
            assert!(board[32..].iter().all(|&p| p == PAGE), "{padding}");
        }
        // A faint thumb of a scroll bar lies in the same place.
        let thumb = app(&|x, y| x >= 104 && (32..200).contains(&y));
        assert!(thumb[32..].iter().all(|&p| p == PAGE));
        // What reaches the edge is a part of the page there.
        let panel = app(&|_, y| y < 300);
        assert_eq!((panel[200], panel[400]), (COLUMN, PAGE));
    }

    #[test]
    fn a_wide_card_above_the_status_bar_is_not_the_page() {
        const CARD: Pixel = 0xff60_6060;
        let right = strip(114, 500, |_, y| if y >= 460 { STATUS } else { PAGE });
        // Most of the width, and most of the depth, but not the last few pixels.
        let bottom = strip(600, 156, |x, y| match (x, y) {
            (20..80, 130..140) if x % 5 < 2 => TEXT,
            (_, 116..) => STATUS,
            (60..540, ..96) => CARD,
            _ => PAGE,
        });
        let fill = measure((600, 500), 96, Some(&right), Some(&bottom));
        assert_eq!(fill.bars.unwrap().bottom, 40);
        assert!(fill.bottom.iter().all(|&p| p == PAGE));
    }

    #[test]
    fn only_a_scroll_bar_rides_on_the_right_edge() {
        let app = |bar: usize| {
            let part = strip(114, 500, move |x, y| {
                if x >= 114 - bar {
                    if (60..150).contains(&y) { TITLE } else { PAGE }
                } else if y % 20 < 11 && (x + y) % 3 == 0 {
                    TEXT
                } else {
                    PAGE
                }
            });
            let fill = measure((900, 500), 96, Some(&part), None);
            fill.bars.unwrap().right
        };
        assert_eq!(app(12), 12);
        // Text up to the edge stays with its line.
        assert_eq!(app(0), border_px(96));
        assert_eq!(app(17), 17);
        // Anything that wide is a part of the page.
        assert_eq!(app(40), border_px(96));
    }

    /// The lines of a terminal end anywhere, and only some of them reach the edge.
    #[test]
    fn a_few_lines_of_text_at_the_edge_are_not_a_scroll_bar() {
        let bar = |lines: usize, thumb: bool| {
            let part = strip(114, 500, move |x, y| {
                let (line, in_line) = (y / 20, y % 20 < 13);
                let ink = x % 8 < 6 && (x * 5 + y * 3) % 7 < 3;
                // It lies above the text, like the thin ones that only show up at times.
                let is_thumb = thumb && (104..111).contains(&x) && (150..260).contains(&y);
                if is_thumb || in_line && ink && (9..9 + lines).contains(&line) {
                    TEXT
                } else {
                    PAGE
                }
            });
            let fill = measure((900, 500), 96, Some(&part), None);
            fill.bars.unwrap().right
        };
        for lines in [0, 2, 3, 4, 8, 14] {
            assert_eq!(bar(lines, false), border_px(96), "{lines}");
        }
        assert_eq!(bar(0, true), 10);
        assert_eq!(bar(2, true), 10);
    }

    /// The end of a title bar with buttons of one width. Their marks are 10 px wide, and the
    /// title ends some way from the edge.
    fn title_bar(buttons: usize, width: usize, title: usize) -> Strip {
        strip(200, 32, move |x, y| {
            let at = 199 - x;
            let is_mark = at / width < buttons
                && at % width + 5 >= width / 2
                && at % width < width / 2 + 5
                && (11..21).contains(&y);
            let is_title = at >= title && (at - title) % 7 < 5 && (10..22).contains(&y);
            if is_mark || is_title { TEXT } else { TITLE }
        })
    }

    #[test]
    fn caption_buttons_end_where_the_title_can_begin() {
        let width = |bar: &Strip| caption_buttons(bar, 96).map(|buttons| buttons.width);
        // Those of Windows, and smaller ones of an app.
        for button in [28, 32, 46] {
            for title in [button * 3 + 60, button * 3 + 8, button * 3] {
                let bar = title_bar(3, button, title);
                assert_eq!(width(&bar), Some(button as i32 * 3), "{button}, {title}");
                let free = caption_buttons(&bar, 96).map(|buttons| buttons.free);
                assert_eq!(free, Some(title as i32), "{button}");
            }
        }
        // A title can come closer than another button would.
        assert_eq!(width(&title_bar(3, 46, 130)), Some(130));
        // Only one button, and then nothing for a while.
        assert_eq!(width(&title_bar(1, 46, 150)), Some(46));
        assert_eq!(width(&title_bar(1, 46, 60)), None);
        assert_eq!(width(&title_bar(0, 46, 20)), None);
        assert_eq!(width(&title_bar(0, 46, 200)), None);
    }

    #[test]
    fn caption_buttons_that_cannot_be_told_have_no_width() {
        // The pointer is on the left one, or on the one at the edge.
        for at in [92..138, 0..46] {
            let mut bar = title_bar(3, 46, 160);
            for (i, px) in bar.px.iter_mut().enumerate() {
                if at.contains(&(199 - i % 200)) && *px == TITLE {
                    *px = STATUS;
                }
            }
            assert_eq!(caption_buttons(&bar, 96), None, "{at:?}");
        }
        let photo = strip(200, 32, |x, y| {
            0xff00_0000 | ((x * 7919 + y * 104_729) as u64 & 0xff_ffff)
        });
        assert_eq!(caption_buttons(&photo, 96), None);
        // The border and the round corner of the window are no buttons, and neither is a line
        // below the title bar.
        let empty = strip(350, 56, |x, y| match (349 - x, y) {
            (0..2, _) | (_, 0..2) | (_, 52) => STATUS,
            (a, b) if a + b < 14 => 0,
            _ => TITLE,
        });
        assert_eq!(caption_buttons(&empty, 168), None);
        assert_eq!(caption_buttons(&strip(3, 3, |_, _| TITLE), 168), None);
    }

    #[test]
    fn a_photo_continues_its_nearest_plain_line_without_noise() {
        let noise =
            |x: usize, y: usize| 0xff00_0000 | ((x * 7919 + y * 104_729) as u64 & 0xff_ffff);
        let part = strip(100, 200, |x, y| if y < 50 { PAGE } else { noise(x, y) });
        let fill = measure((400, 200), 96, Some(&part), None);
        assert!(fill.right.iter().all(|&p| p == PAGE));

        let photo = strip(100, 200, noise);
        let fill = measure((400, 200), 96, Some(&photo), None);
        assert!(fill.right.iter().all(|&p| p == fill.right[0]));
    }

    #[test]
    fn wide_pixels_compare_by_visible_color_and_keep_their_bits() {
        // scRGB halves: 0.5 page, 0.502 dither, 2.5 text.
        let page = 0x3c00_3800_3800_3800;
        let dither = 0x3c00_3804_3804_3804;
        let text = 0x3c00_4100_4100_4100;
        let mut app = strip(90, 60, |x, y| match (x + y) % 4 {
            0 if y % 20 < 9 => text,
            1 => dither,
            _ => page,
        });
        app.wide = true;
        let fill = measure((500, 60), 96, Some(&app), None);
        assert!(fill.wide && fill.right.iter().all(|&p| p == page || p == dither));
    }

    #[test]
    fn only_parts_that_lie_close_are_read_together() {
        let right = Rect::new(2529, 0, 200, 1736);
        let corner = Rect::new(2697, 0, 32, 32);
        assert_eq!(merge_reads(vec![right, corner]), [right]);
        // Everything between the strips of a large window takes longer than a second read.
        let bottom = Rect::new(0, 1536, 2729, 200);
        assert_eq!(merge_reads(vec![right, bottom, corner]).len(), 2);
        let small = [Rect::new(880, 0, 120, 600), Rect::new(0, 500, 1000, 100)];
        assert_eq!(merge_reads(small.to_vec()), [Rect::new(0, 0, 1000, 600)]);
        // The strips of six tiles in a row.
        let tiles = (0..6)
            .map(|i| Rect::new(i * 160 + 40, 0, 120, 600))
            .collect();
        assert_eq!(merge_reads(tiles).len(), 1);
    }

    #[test]
    fn colors_of_another_size_keep_the_bars_at_both_ends() {
        let old: Vec<Pixel> = [vec![TITLE; 30], vec![PAGE; 340], vec![STATUS; 30]].concat();
        for len in [100, 399, 400, 401, 900] {
            let new = resample(&old, len);
            assert_eq!(new.len(), len);
            assert_eq!((new[0], new[29], new[len / 2]), (TITLE, TITLE, PAGE));
            assert_eq!((new[len - 30], new[len - 1]), (STATUS, STATUS));
            assert!(new[30..len - 30].iter().all(|&c| c == PAGE));
        }
        assert_eq!(resample(&[TITLE], 3), [TITLE; 3]);
    }

    #[test]
    fn strips_stay_inside_the_body_at_any_size() {
        for size in [(2729, 1736), (380, 340), (40, 30), (3, 3)] {
            for (i, (x, y, w, h)) in strips(size, 168).into_iter().enumerate() {
                assert!(x >= 0 && y >= 0 && w > 0 && h > 0, "{size:?} strip {i}");
                assert!(x + w <= size.0 && y + h <= size.1, "{size:?} strip {i}");
            }
        }
    }
}

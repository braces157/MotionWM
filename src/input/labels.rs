//! Pure EasyMotion jump-label allocator and interactive prefix-matching session.

use std::collections::HashSet;

use crate::config::DEFAULT_JUMP_LABELS;
use crate::layout::{Rect, WindowId};
use crate::model::WorkspaceModel;
use crate::timeline::intersect_rect;

/// Collects every currently visible jump target on the desktop, including partially visible
/// cut-off Scrolling/Niri strip columns (`Part::Picture`) clipped to their visible work area.
pub fn collect_jump_targets(
    model: &WorkspaceModel,
    active_monitor_only: bool,
) -> Vec<JumpTargetInput> {
    let focused_mon = model.focused_monitor();
    let mut placements = Vec::new();
    model.collect_visible_placements(&mut placements);

    let strips = model.strips();
    for tile in strips.tiles.iter().filter(|t| strips.is_picture(t.window)) {
        if !placements.iter().any(|p| p.window == tile.window) {
            placements.push(*tile);
        }
    }

    placements
        .into_iter()
        .filter(|p| !active_monitor_only || p.monitor == focused_mon)
        .filter_map(|p| {
            let spec = model.monitor_spec(p.monitor)?;
            let visible = intersect_rect(p.rect, spec.work_rect)
                .or_else(|| intersect_rect(p.rect, spec.monitor_rect))?;
            if visible.width < 20 || visible.height < 20 {
                return None;
            }
            Some(JumpTargetInput {
                window: p.window,
                monitor: p.monitor,
                monitor_origin: (spec.monitor_rect.x, spec.monitor_rect.y),
                workspace: p.workspace,
                rect: visible,
            })
        })
        .collect()
}

/// Input target supplied when starting a desktop or Overview jump session.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct JumpTargetInput {
    pub window: WindowId,
    pub monitor: usize,
    pub monitor_origin: (i32, i32),
    pub workspace: u8,
    pub rect: Rect,
}

/// Assigned jump target with deterministic spatial label.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct JumpTarget {
    pub window: WindowId,
    pub monitor: usize,
    pub workspace: u8,
    pub rect: Rect,
    /// Lowercase ASCII alphanumeric jump code (e.g. `"a"`, `"s"`, `"qa"`).
    pub label: String,
}

/// Visual state of a single badge for rendering.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct JumpBadge {
    pub window: WindowId,
    pub monitor: usize,
    pub rect: Rect,
    /// Uppercase display text (e.g. `"A"`, `"QA"`).
    pub display_label: String,
    /// Number of leading characters already matched by the typed prefix.
    pub matched_len: usize,
    /// True when the active prefix does not match this badge.
    pub dimmed: bool,
}

/// Outcome of feeding one character into [`JumpSession`].
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum JumpStep {
    /// Exact match found; focus this window and end jump mode.
    Matched(WindowId),
    /// Prefix narrowed to one or more multi-char candidates.
    Narrowed,
    /// No label starts with `prefix + ch`; prefix left unchanged.
    NoMatch,
}

/// Normalizes a configured jump-label alphabet into unique lowercase ASCII alphanumerics.
/// Falls back to [`DEFAULT_JUMP_LABELS`] if fewer than 2 valid unique characters exist.
pub fn normalize_alphabet(raw: &str) -> Vec<char> {
    let mut chars = Vec::new();
    let mut seen = HashSet::new();
    for ch in raw.trim().chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_alphanumeric() && seen.insert(low) {
            chars.push(low);
        }
    }
    if chars.len() < 2 {
        return DEFAULT_JUMP_LABELS.chars().collect();
    }
    chars
}

/// Assigns `count` unique, prefix-free jump labels from `alphabet`.
///
/// - When `count <= N`, assigns 1-character labels directly from `alphabet`.
/// - When `N < count <= N * N`, allocates a minimal prefix-free tree combining
///   1-character labels for the first targets with 2-character labels for the rest,
///   guaranteeing no 1-character label is a prefix of any 2-character label.
/// - When `count > N * N`, assigns uniform minimum-length base-`N` codes.
pub fn assign_labels(alphabet: &str, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let chars = normalize_alphabet(alphabet);
    let n = chars.len();
    if count <= n {
        return chars[..count].iter().map(|c| c.to_string()).collect();
    }

    let mut out = Vec::with_capacity(count);
    if count <= n * n {
        // Choose the smallest number of prefix letters `g` such that (n - g) + g * n >= count.
        let g = (count - n).div_ceil(n - 1);
        let singles = n - g;
        for &c in &chars[..singles] {
            out.push(c.to_string());
        }
        'outer: for &prefix in &chars[singles..] {
            for &suffix in &chars {
                if out.len() >= count {
                    break 'outer;
                }
                let mut s = String::with_capacity(2);
                s.push(prefix);
                s.push(suffix);
                out.push(s);
            }
        }
        return out;
    }

    // Extreme fallback: uniform fixed-length base-N codes (trivially prefix-free).
    let mut len = 3usize;
    let mut cap = n.saturating_mul(n).saturating_mul(n);
    while cap < count {
        len += 1;
        cap = cap.saturating_mul(n);
    }
    for mut idx in 0..count {
        let mut digits = vec!['a'; len];
        for pos in (0..len).rev() {
            digits[pos] = chars[idx % n];
            idx /= n;
        }
        out.push(digits.into_iter().collect());
    }
    out
}

/// Active EasyMotion jump session (used both on the live desktop and inside Overview).
#[derive(Clone, Debug)]
pub struct JumpSession {
    targets: Vec<JumpTarget>,
    prefix: String,
    from_overview: bool,
}

impl JumpSession {
    pub fn new(alphabet: &str, mut inputs: Vec<JumpTargetInput>, from_overview: bool) -> Self {
        // Deterministic spatial order: monitors left-to-right/top-to-bottom, then targets
        // top-to-bottom, left-to-right.
        inputs.sort_by_key(|t| {
            (
                t.monitor_origin.0,
                t.monitor_origin.1,
                t.monitor,
                t.rect.y,
                t.rect.x,
                t.window.0,
            )
        });
        let mut seen = HashSet::new();
        inputs.retain(|t| seen.insert(t.window));
        let labels = assign_labels(alphabet, inputs.len());
        let targets = inputs
            .into_iter()
            .zip(labels)
            .map(|(t, label)| JumpTarget {
                window: t.window,
                monitor: t.monitor,
                workspace: t.workspace,
                rect: t.rect,
                label,
            })
            .collect();
        Self {
            targets,
            prefix: String::new(),
            from_overview,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    pub fn targets(&self) -> &[JumpTarget] {
        &self.targets
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn from_overview(&self) -> bool {
        self.from_overview
    }

    pub fn feed_char(&mut self, ch: char) -> JumpStep {
        let low = ch.to_ascii_lowercase();
        if !low.is_ascii_alphanumeric() {
            return JumpStep::NoMatch;
        }
        let mut candidate = String::with_capacity(self.prefix.len() + 1);
        candidate.push_str(&self.prefix);
        candidate.push(low);

        if let Some(exact) = self.targets.iter().find(|t| t.label == candidate) {
            return JumpStep::Matched(exact.window);
        }
        if self.targets.iter().any(|t| t.label.starts_with(&candidate)) {
            self.prefix = candidate;
            JumpStep::Narrowed
        } else {
            JumpStep::NoMatch
        }
    }

    pub fn backspace(&mut self) -> bool {
        self.prefix.pop().is_some()
    }

    /// Updates target rectangles in-place (for live Overview pan/zoom) while preserving
    /// already-assigned labels and any typed prefix.
    pub fn update_rects(&mut self, live: &[(WindowId, usize, Rect)]) -> bool {
        let mut changed = false;
        self.targets.retain_mut(|target| {
            let Some(&(_, mon, rect)) = live.iter().find(|(id, _, _)| *id == target.window) else {
                changed = true;
                return false;
            };
            if target.monitor != mon || target.rect != rect {
                target.monitor = mon;
                target.rect = rect;
                changed = true;
            }
            true
        });
        if !self.prefix.is_empty()
            && !self
                .targets
                .iter()
                .any(|t| t.label.starts_with(&self.prefix))
        {
            self.prefix.clear();
            changed = true;
        }
        changed
    }

    pub fn badges(&self) -> Vec<JumpBadge> {
        self.targets
            .iter()
            .map(|t| {
                let matches = t.label.starts_with(&self.prefix);
                JumpBadge {
                    window: t.window,
                    monitor: t.monitor,
                    rect: t.rect,
                    display_label: t.label.to_ascii_uppercase(),
                    matched_len: if matches { self.prefix.len() } else { 0 },
                    dimmed: !matches,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_prefix_free(labels: &[String]) {
        for (i, a) in labels.iter().enumerate() {
            assert!(!a.is_empty());
            for (j, b) in labels.iter().enumerate() {
                if i != j {
                    assert!(
                        !b.starts_with(a.as_str()),
                        "label {a:?} must not be a prefix of {b:?} in {labels:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn assign_labels_is_prefix_free_for_single_mixed_and_deep_counts() {
        assert_eq!(assign_labels("asdf", 0), Vec::<String>::new());
        assert_eq!(assign_labels("asdf", 3), vec!["a", "s", "d"]);
        assert_eq!(assign_labels("asdf", 4), vec!["a", "s", "d", "f"]);

        for count in [5, 6, 7, 8, 10, 15, 16, 17, 25] {
            let labels = assign_labels("asdf", count);
            assert_eq!(labels.len(), count);
            assert_prefix_free(&labels);
        }

        let default_25 = assign_labels(DEFAULT_JUMP_LABELS, 25);
        assert_eq!(default_25.len(), 25);
        assert_prefix_free(&default_25);
        // Most labels stay 1-char even at 25 targets with a 19-char alphabet.
        assert_eq!(default_25.iter().filter(|s| s.len() == 1).count(), 18);
    }

    #[test]
    fn jump_session_sorts_spatially_and_handles_two_char_narrowing_and_backspace() {
        let inputs = vec![
            JumpTargetInput {
                window: WindowId(3),
                monitor: 1,
                monitor_origin: (1920, 0),
                workspace: 1,
                rect: Rect::new(1920, 0, 960, 1080),
            },
            JumpTargetInput {
                window: WindowId(2),
                monitor: 0,
                monitor_origin: (0, 0),
                workspace: 1,
                rect: Rect::new(960, 0, 960, 1080),
            },
            JumpTargetInput {
                window: WindowId(1),
                monitor: 0,
                monitor_origin: (0, 0),
                workspace: 1,
                rect: Rect::new(0, 0, 960, 1080),
            },
            JumpTargetInput {
                window: WindowId(4),
                monitor: 1,
                monitor_origin: (1920, 0),
                workspace: 1,
                rect: Rect::new(2880, 0, 960, 1080),
            },
            JumpTargetInput {
                window: WindowId(5),
                monitor: 1,
                monitor_origin: (1920, 0),
                workspace: 1,
                rect: Rect::new(1920, 540, 960, 540),
            },
        ];
        // Alphabet of 4 chars with 5 targets -> ["a", "s", "d", "fa", "fs"].
        let mut session = JumpSession::new("asdf", inputs, false);
        let ordered: Vec<(WindowId, &str)> = session
            .targets()
            .iter()
            .map(|t| (t.window, t.label.as_str()))
            .collect();
        assert_eq!(
            ordered,
            vec![
                (WindowId(1), "a"),
                (WindowId(2), "s"),
                (WindowId(3), "d"),
                (WindowId(4), "fa"),
                (WindowId(5), "fs"),
            ]
        );
        // Invalid char leaves prefix untouched.
        assert_eq!(session.feed_char('z'), JumpStep::NoMatch);
        assert_eq!(session.prefix(), "");

        // Narrow on 'f', verify dimming, backspace back, then match 'f' + 's' -> WindowId(5).
        assert_eq!(session.feed_char('F'), JumpStep::Narrowed);
        assert_eq!(session.prefix(), "f");
        let badges = session.badges();
        assert!(badges[0].dimmed);
        assert!(!badges[3].dimmed);
        assert_eq!(badges[3].matched_len, 1);
        assert!(session.backspace());
        assert_eq!(session.prefix(), "");
        assert!(!session.backspace());

        assert_eq!(session.feed_char('f'), JumpStep::Narrowed);
        assert_eq!(session.feed_char('s'), JumpStep::Matched(WindowId(5)));
    }
}

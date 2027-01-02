//! Embedded shortcut catalog loaded verbatim from `desktop/ui/shortcuts.txt`
//! plus helpers to query, override, and detect binding conflicts.

use std::collections::{BTreeMap, HashSet};

use motionwm::config::{LayoutStyle, MotionConfig};

const SHORTCUTS_TXT: &str = include_str!("../../../desktop/ui/shortcuts.txt");

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ShortcutScope {
    Both,
    Hyprland,
    Niri,
    Tags,
    HyprlandTags,
    HyprlandNiri,
}

impl ShortcutScope {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "both" => Self::Both,
            "hyprland" => Self::Hyprland,
            "niri" => Self::Niri,
            "tags" => Self::Tags,
            "hyprland,tags" => Self::HyprlandTags,
            "hyprland,niri" => Self::HyprlandNiri,
            _ => Self::Both,
        }
    }

    pub fn applies_to(self, style: LayoutStyle) -> bool {
        matches!(
            (self, style),
            (Self::Both, _)
                | (Self::Hyprland, LayoutStyle::Hyprland)
                | (Self::Niri, LayoutStyle::Niri)
                | (Self::Tags, LayoutStyle::Tags)
                | (
                    Self::HyprlandTags,
                    LayoutStyle::Hyprland | LayoutStyle::Tags
                )
                | (
                    Self::HyprlandNiri,
                    LayoutStyle::Hyprland | LayoutStyle::Niri
                )
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Both => "All styles",
            Self::Hyprland => "Hyprland",
            Self::Niri => "Niri",
            Self::Tags => "Tags",
            Self::HyprlandTags => "Hypr + Tags",
            Self::HyprlandNiri => "Hypr + Niri",
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ShortcutCat {
    All,
    Windows,
    Layout,
    Workspaces,
    Groups,
    System,
}

impl ShortcutCat {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Windows,
        Self::Layout,
        Self::Workspaces,
        Self::Groups,
        Self::System,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Windows => "Windows",
            Self::Layout => "Layout",
            Self::Workspaces => "WS",
            Self::Groups => "Groups",
            Self::System => "System",
        }
    }

    fn infer(cmd: &str) -> Self {
        if cmd.contains("workspace") || cmd.contains("overview") || cmd.contains("tag") {
            Self::Workspaces
        } else if cmd.contains("stack") {
            Self::Groups
        } else if cmd.contains("layout")
            || cmd.contains("column")
            || cmd.contains("swap-master")
            || cmd.contains("nmaster")
            || cmd.starts_with("master ")
            || cmd.contains("monocle")
            || cmd.contains("tiling-direction")
        {
            Self::Layout
        } else if cmd.contains("wm-") || cmd.contains("toggle-taskbar") || cmd.contains("mode ") {
            Self::System
        } else {
            Self::Windows
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct ShortcutEntry {
    pub id: usize,
    pub scope: ShortcutScope,
    pub default_keys: String,
    pub cmd: String,
    pub desc: String,
    pub cat: ShortcutCat,
}

pub fn default_shortcuts() -> Vec<ShortcutEntry> {
    SHORTCUTS_TXT
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let mut parts = trimmed.splitn(4, " | ");
            let scope = ShortcutScope::parse(parts.next()?);
            let keys = parts.next()?.trim().to_owned();
            let cmd = parts.next()?.trim().to_owned();
            let desc = parts.next()?.trim().to_owned();
            Some(ShortcutEntry {
                id: 0,
                scope,
                default_keys: keys,
                cat: ShortcutCat::infer(&cmd),
                cmd,
                desc,
            })
        })
        .enumerate()
        .map(|(idx, mut e)| {
            e.id = idx;
            e
        })
        .collect()
}

pub fn table_for_style_mut(
    cfg: &mut MotionConfig,
    style: LayoutStyle,
) -> &mut BTreeMap<String, String> {
    match style {
        LayoutStyle::Hyprland => &mut cfg.hyprland.bindings,
        LayoutStyle::Niri => &mut cfg.niri.bindings,
        LayoutStyle::Tags => &mut cfg.tags.bindings,
    }
}

pub fn table_for_style(cfg: &MotionConfig, style: LayoutStyle) -> &BTreeMap<String, String> {
    match style {
        LayoutStyle::Hyprland => &cfg.hyprland.bindings,
        LayoutStyle::Niri => &cfg.niri.bindings,
        LayoutStyle::Tags => &cfg.tags.bindings,
    }
}

/// Normalizes a shortcut chord to runtime identity (sorted modifiers + canonical key name),
/// matching `desktop/ui/Shortcuts.cs`'s `Same()`.
pub fn norm_chord(keys: &str) -> String {
    let parts: Vec<String> = keys
        .split('+')
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    let last = parts.len() - 1;
    let mut mods: Vec<String> = parts[..last]
        .iter()
        .map(|m| match m.as_str() {
            "super" | "meta" | "lwin" => "win".to_owned(),
            "control" => "ctrl".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    mods.sort();
    mods.dedup();
    let mut key = parts[last].clone();
    if let Some(num) = key.strip_prefix('f')
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
        && let Ok(n) = num.parse::<u32>()
    {
        key = format!("f{n}");
    }
    key = match key.as_str() {
        "return" => "enter".to_owned(),
        "esc" => "escape".to_owned(),
        "ins" => "insert".to_owned(),
        "del" => "delete".to_owned(),
        "mousel" => "mouseleft".to_owned(),
        "mouser" => "mouseright".to_owned(),
        "mousem" => "mousemiddle".to_owned(),
        "xbutton1" | "mouse4" => "mouseback".to_owned(),
        "xbutton2" | "mouse5" => "mouseforward".to_owned(),
        "wheelscrollup" => "wheelup".to_owned(),
        "wheelscrolldown" => "wheeldown".to_owned(),
        "wheelscrollleft" => "wheelleft".to_owned(),
        "wheelscrollright" => "wheelright".to_owned(),
        "`" | "tilde" | "~" => "grave".to_owned(),
        "-" => "minus".to_owned(),
        "=" | "equal" => "plus".to_owned(),
        "," => "comma".to_owned(),
        "." => "period".to_owned(),
        "/" => "slash".to_owned(),
        ";" => "semicolon".to_owned(),
        "'" | "apostrophe" => "quote".to_owned(),
        "\\" => "backslash".to_owned(),
        other
            if other
                .strip_prefix("num")
                .is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit()) =>
        {
            format!("numpad{}", &other[3..])
        }
        other => other.to_owned(),
    };
    mods.push(key);
    mods.join("+")
}

fn find_by_norm<'a>(map: &'a BTreeMap<String, String>, chord: &str) -> Option<(&'a str, &'a str)> {
    let target = norm_chord(chord);
    map.iter()
        .find(|(k, _)| norm_chord(k) == target)
        .map(|(k, v)| (k.as_str(), v.trim()))
}

fn inherited_cmd(
    cfg: &MotionConfig,
    defaults: &[ShortcutEntry],
    style: LayoutStyle,
    chord: &str,
) -> Option<String> {
    if let Some((_, val)) = find_by_norm(&cfg.bindings, chord) {
        return (val != "unbind").then(|| val.to_owned());
    }
    let target = norm_chord(chord);
    defaults
        .iter()
        .find(|e| e.scope.applies_to(style) && norm_chord(&e.default_keys) == target)
        .map(|e| e.cmd.clone())
}

fn effective_cmd_for_chord(
    cfg: &MotionConfig,
    defaults: &[ShortcutEntry],
    style: LayoutStyle,
    chord: &str,
) -> Option<String> {
    if let Some((_, val)) = find_by_norm(table_for_style(cfg, style), chord) {
        return (val != "unbind").then(|| val.to_owned());
    }
    inherited_cmd(cfg, defaults, style, chord)
}

/// Resolves every applicable row's effective chord independently, matching
/// `desktop/ui/Shortcuts.cs`'s `Read()` so shared commands (e.g. Niri `Win+Left`
/// and `Win+H`) never clobber one another.
pub fn resolve_shortcuts(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
) -> BTreeMap<usize, Option<String>> {
    resolve_shortcuts_with_state(cfg, style, defaults, &BTreeMap::new(), &HashSet::new())
}

/// Resolves shortcuts while preserving session-level row ownership (`pinned`) and
/// explicitly cleared rows (`cleared`) when multiple rows share the same command.
pub fn resolve_shortcuts_with_state(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
    pinned: &BTreeMap<usize, String>,
    cleared: &HashSet<usize>,
) -> BTreeMap<usize, Option<String>> {
    let applicable: Vec<&ShortcutEntry> = defaults
        .iter()
        .filter(|e| e.scope.applies_to(style))
        .collect();
    let mut resolved: BTreeMap<usize, Option<String>> = BTreeMap::new();
    let mut taken: HashSet<String> = HashSet::new();

    // Pass 1: honor rows whose chord was explicitly rebound in this session.
    for entry in &applicable {
        if let Some(pk) = pinned.get(&entry.id)
            && effective_cmd_for_chord(cfg, defaults, style, pk).as_deref()
                == Some(entry.cmd.as_str())
        {
            let norm = norm_chord(pk);
            if taken.insert(norm) {
                resolved.insert(entry.id, Some(pk.clone()));
            }
        }
    }

    // Pass 2: honor rows keeping their default chord.
    for entry in &applicable {
        if resolved.contains_key(&entry.id) {
            continue;
        }
        if cleared.contains(&entry.id) {
            resolved.insert(entry.id, None);
            continue;
        }
        let keeps = effective_cmd_for_chord(cfg, defaults, style, &entry.default_keys).as_deref()
            == Some(entry.cmd.as_str());
        if keeps {
            let norm = norm_chord(&entry.default_keys);
            if taken.insert(norm) {
                resolved.insert(entry.id, Some(entry.default_keys.clone()));
                continue;
            }
        }
        resolved.insert(entry.id, None);
    }

    let style_map = table_for_style(cfg, style);
    let mut candidates: Vec<&str> = style_map.keys().map(String::as_str).collect();
    for k in cfg.bindings.keys() {
        candidates.push(k.as_str());
    }

    // Pass 3: match remaining unclaimed chords to non-cleared unbound rows.
    for entry in &applicable {
        if cleared.contains(&entry.id) || resolved.get(&entry.id).is_some_and(Option::is_some) {
            continue;
        }
        if let Some(k) = candidates.iter().copied().find(|k| {
            let norm = norm_chord(k);
            !taken.contains(&norm)
                && effective_cmd_for_chord(cfg, defaults, style, k).as_deref()
                    == Some(entry.cmd.as_str())
        }) {
            taken.insert(norm_chord(k));
            resolved.insert(entry.id, Some(k.to_owned()));
        }
    }
    resolved
}

/// Resolves the effective shortcut chord currently bound to `entry` in `style`.
pub fn effective_keys(
    cfg: &MotionConfig,
    style: LayoutStyle,
    entry: &ShortcutEntry,
    defaults: &[ShortcutEntry],
) -> Option<String> {
    resolve_shortcuts(cfg, style, defaults)
        .remove(&entry.id)
        .flatten()
}

/// Returns custom bindings in `style` or `[bindings]` that don't match one of the default entries.
#[cfg_attr(not(test), allow(dead_code))]
pub fn custom_bindings(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
) -> Vec<(String, String, &'static str)> {
    let resolved = resolve_shortcuts(cfg, style, defaults);
    custom_bindings_with_resolved(cfg, style, defaults, &resolved)
}

/// Returns custom bindings using the already-resolved (session-stateful) row map so
/// extra bindings for catalog commands whose rows are pinned elsewhere stay visible.
pub fn custom_bindings_with_resolved(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
    resolved: &BTreeMap<usize, Option<String>>,
) -> Vec<(String, String, &'static str)> {
    let default_norms: HashSet<String> = defaults
        .iter()
        .filter(|e| e.scope.applies_to(style))
        .map(|e| norm_chord(&e.default_keys))
        .collect();
    let claimed_norms: HashSet<String> =
        resolved.values().flatten().map(|k| norm_chord(k)).collect();
    let style_map = table_for_style(cfg, style);

    let mut out = Vec::new();
    for (k, v) in &cfg.bindings {
        let vt = v.trim();
        let norm = norm_chord(k);
        if vt == "unbind" && default_norms.contains(&norm) {
            continue;
        }
        // Skip global bindings explicitly shadowed by the style table.
        if find_by_norm(style_map, k).is_some() {
            continue;
        }
        if !claimed_norms.contains(&norm) {
            out.push((k.clone(), v.clone(), "[bindings]"));
        }
    }
    let table_name = match style {
        LayoutStyle::Hyprland => "[hyprland.bindings]",
        LayoutStyle::Niri => "[niri.bindings]",
        LayoutStyle::Tags => "[tags.bindings]",
    };
    for (k, v) in style_map {
        let vt = v.trim();
        let norm = norm_chord(k);
        if vt == "unbind" {
            continue;
        }
        if !claimed_norms.contains(&norm) {
            out.push((k.clone(), v.clone(), table_name));
        }
    }
    out
}

/// Finds a conflicting command description using the already-resolved (session-stateful) row map.
pub fn find_conflict_with_resolved(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
    resolved: &BTreeMap<usize, Option<String>>,
    new_keys: &str,
    ignore_id: usize,
) -> Option<(String, String)> {
    let target = norm_chord(new_keys);
    for entry in defaults {
        if !entry.scope.applies_to(style) || entry.id == ignore_id {
            continue;
        }
        if resolved
            .get(&entry.id)
            .and_then(Option::as_deref)
            .is_some_and(|cur| norm_chord(cur) == target)
        {
            return Some((entry.cmd.clone(), entry.desc.clone()));
        }
    }
    for (k, v, _) in custom_bindings_with_resolved(cfg, style, defaults, resolved) {
        if v.trim() != "unbind" && norm_chord(&k) == target {
            return Some((v.clone(), format!("Custom bind: {v}")));
        }
    }
    None
}

/// Rebinds only `entry`'s previous chord to `new_keys` inside `style`, writing
/// `"unbind"` over inherited defaults/global `[bindings]` and leaving other rows intact.
#[cfg_attr(not(test), allow(dead_code))]
pub fn rebind_shortcut(
    cfg: &mut MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
    entry: &ShortcutEntry,
    new_keys: Option<&str>,
) {
    let prev = effective_keys(cfg, style, entry, defaults);
    rebind_shortcut_from(cfg, style, defaults, entry, prev.as_deref(), new_keys);
}

/// Rebinds using an explicit caller-tracked `prev_chord` (from stateful row resolution)
/// so clearing an already-unbound shared-command row never steals a sibling row's chord.
pub fn rebind_shortcut_from(
    cfg: &mut MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
    entry: &ShortcutEntry,
    prev_chord: Option<&str>,
    new_keys: Option<&str>,
) {
    let new_norm = new_keys.map(norm_chord);

    if let Some(prev_k) = prev_chord {
        let prev_norm = norm_chord(prev_k);
        if new_norm.as_deref() != Some(prev_norm.as_str()) {
            let inherited = inherited_cmd(cfg, defaults, style, prev_k);
            let style_map = table_for_style_mut(cfg, style);
            style_map.retain(|k, _| norm_chord(k) != prev_norm);
            if inherited.is_some() {
                style_map.insert(prev_k.to_owned(), "unbind".to_owned());
            }
        }
    }

    if let Some(keys) = new_keys {
        let target_norm = norm_chord(keys);
        let inherited = inherited_cmd(cfg, defaults, style, keys);
        let style_map = table_for_style_mut(cfg, style);
        // Remove any prior spelling of the target chord so core never rejects duplicates.
        style_map.retain(|k, _| norm_chord(k) != target_norm);
        if inherited.as_deref() != Some(entry.cmd.as_str()) {
            style_map.insert(keys.to_owned(), entry.cmd.clone());
        }
    }
}

/// Adds a custom binding to either global `[bindings]` (`None`) or a style table (`Some(style)`).
/// Rejects chords already assigned to a real command, while allowing reuse of keys that only
/// have `"unbind"` entries (removing any prior `"unbind"` spelling first).
pub fn add_custom_binding(
    cfg: &mut MotionConfig,
    scope: Option<LayoutStyle>,
    keys: &str,
    cmd: &str,
) -> Result<(), String> {
    let k = keys.trim();
    let c = cmd.trim();
    if k.is_empty() || c.is_empty() {
        return Err("Enter both shortcut and command".to_owned());
    }
    let target_map = match scope {
        None => &mut cfg.bindings,
        Some(style) => table_for_style_mut(cfg, style),
    };
    let norm_k = norm_chord(k);
    if target_map
        .iter()
        .any(|(ex, val)| norm_chord(ex) == norm_k && val.trim() != "unbind")
    {
        return Err(format!(
            "'{k}' is already bound in this table — remove it first"
        ));
    }
    // Clear any prior `"unbind"` spelling so core never sees a duplicate chord.
    target_map.retain(|ex, _| norm_chord(ex) != norm_k);
    target_map.insert(k.to_owned(), c.to_owned());
    Ok(())
}

/// Extracts uppercase keycap tokens highlighted on the keyboard heat-map for a chord.
pub fn chord_tokens(keys: &str) -> Vec<String> {
    keys.split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "win" => "WIN".to_owned(),
            "shift" => "SHIFT".to_owned(),
            "ctrl" => "CTRL".to_owned(),
            "alt" => "ALT".to_owned(),
            "space" => "SPACE".to_owned(),
            "enter" | "return" => "ENTER".to_owned(),
            "backspace" => "BKSP".to_owned(),
            "escape" | "esc" => "ESC".to_owned(),
            "tab" => "TAB".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "pageup" => "PGUP".to_owned(),
            "pagedown" => "PGDN".to_owned(),
            "comma" | "," => ",".to_owned(),
            "period" | "." => ".".to_owned(),
            "plus" | "=" => "=".to_owned(),
            "minus" | "-" => "-".to_owned(),
            "grave" | "`" => "`".to_owned(),
            other => other.to_ascii_uppercase(),
        })
        .collect()
}

/// Compact keyboard layout rows for the interactive heat-map.
pub const KB_ROWS: &[&[(&str, f32)]] = &[
    &[
        ("`", 1.0),
        ("1", 1.0),
        ("2", 1.0),
        ("3", 1.0),
        ("4", 1.0),
        ("5", 1.0),
        ("6", 1.0),
        ("7", 1.0),
        ("8", 1.0),
        ("9", 1.0),
        ("0", 1.0),
        ("-", 1.0),
        ("=", 1.0),
        ("BKSP", 1.9),
    ],
    &[
        ("TAB", 1.45),
        ("Q", 1.0),
        ("W", 1.0),
        ("E", 1.0),
        ("R", 1.0),
        ("T", 1.0),
        ("Y", 1.0),
        ("U", 1.0),
        ("I", 1.0),
        ("O", 1.0),
        ("P", 1.0),
        ("[", 1.0),
        ("]", 1.0),
        ("PGUP", 1.45),
    ],
    &[
        ("CAPS", 1.75),
        ("A", 1.0),
        ("S", 1.0),
        ("D", 1.0),
        ("F", 1.0),
        ("G", 1.0),
        ("H", 1.0),
        ("J", 1.0),
        ("K", 1.0),
        ("L", 1.0),
        (";", 1.0),
        ("ENTER", 2.0),
        ("PGDN", 1.25),
    ],
    &[
        ("SHIFT", 2.1),
        ("Z", 1.0),
        ("X", 1.0),
        ("C", 1.0),
        ("V", 1.0),
        ("B", 1.0),
        ("N", 1.0),
        ("M", 1.0),
        (",", 1.0),
        (".", 1.0),
        ("↑", 1.0),
        ("SHIFT", 1.9),
    ],
    &[
        ("CTRL", 1.3),
        ("WIN", 1.3),
        ("ALT", 1.3),
        ("SPACE", 4.7),
        ("ALT", 1.2),
        ("←", 1.0),
        ("↓", 1.0),
        ("→", 1.0),
        ("CTRL", 1.2),
    ],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_chord_matches_modifier_order_and_aliases() {
        assert_eq!(norm_chord("Shift+Win+F01"), norm_chord("win+shift+f1"));
        assert_eq!(norm_chord("Win+="), norm_chord("Win+Plus"));
        assert_eq!(norm_chord("Win+="), norm_chord("Win+Equal"));
        assert_eq!(norm_chord("Win+Return"), norm_chord("Win+Enter"));
        assert_eq!(norm_chord("Ctrl+Esc"), norm_chord("Ctrl+Escape"));
        assert_eq!(norm_chord("Alt+Del"), norm_chord("Alt+Delete"));
        assert_eq!(norm_chord("Win+Tilde"), norm_chord("Win+Grave"));
        assert_eq!(norm_chord("Win+Num1"), norm_chord("Win+Numpad1"));
        assert_eq!(norm_chord("Win+WheelScrollUp"), norm_chord("Win+WheelUp"));
    }

    #[test]
    fn shared_niri_commands_keep_independent_rebinds() {
        let defaults = default_shortcuts();
        let left_rows: Vec<_> = defaults
            .iter()
            .filter(|e| e.scope.applies_to(LayoutStyle::Niri) && e.cmd == "focus --direction left")
            .cloned()
            .collect();
        assert!(left_rows.len() >= 2, "expected Win+Left and Win+H");
        let mut cfg = MotionConfig::default();
        let mut pinned = BTreeMap::new();
        let mut cleared = HashSet::new();

        rebind_shortcut(
            &mut cfg,
            LayoutStyle::Niri,
            &defaults,
            &left_rows[0],
            Some("Win+Alt+1"),
        );
        pinned.insert(left_rows[0].id, "Win+Alt+1".to_owned());
        rebind_shortcut(
            &mut cfg,
            LayoutStyle::Niri,
            &defaults,
            &left_rows[1],
            Some("Win+Alt+2"),
        );
        pinned.insert(left_rows[1].id, "Win+Alt+2".to_owned());

        let res =
            resolve_shortcuts_with_state(&cfg, LayoutStyle::Niri, &defaults, &pinned, &cleared);
        assert_eq!(res[&left_rows[0].id].as_deref(), Some("Win+Alt+1"));
        assert_eq!(res[&left_rows[1].id].as_deref(), Some("Win+Alt+2"));

        // Clearing row 0 must NOT steal row 1's chord.
        rebind_shortcut(&mut cfg, LayoutStyle::Niri, &defaults, &left_rows[0], None);
        pinned.remove(&left_rows[0].id);
        cleared.insert(left_rows[0].id);
        let res2 =
            resolve_shortcuts_with_state(&cfg, LayoutStyle::Niri, &defaults, &pinned, &cleared);
        assert_eq!(res2[&left_rows[0].id], None);
        assert_eq!(res2[&left_rows[1].id].as_deref(), Some("Win+Alt+2"));
        // Clearing row 0 a second time must ALSO leave row 1's binding untouched.
        let prev_second = res2[&left_rows[0].id].clone();
        rebind_shortcut_from(
            &mut cfg,
            LayoutStyle::Niri,
            &defaults,
            &left_rows[0],
            prev_second.as_deref(),
            None,
        );
        let res3 =
            resolve_shortcuts_with_state(&cfg, LayoutStyle::Niri, &defaults, &pinned, &cleared);
        assert_eq!(res3[&left_rows[0].id], None);
        assert_eq!(res3[&left_rows[1].id].as_deref(), Some("Win+Alt+2"));
    }

    #[test]
    fn custom_bindings_uses_stateful_resolved_map() {
        let defaults = default_shortcuts();
        let close = defaults
            .iter()
            .find(|e| e.scope.applies_to(LayoutStyle::Hyprland) && e.cmd == "close")
            .unwrap()
            .clone();
        let mut cfg = MotionConfig::default();
        let mut pinned = BTreeMap::new();
        let cleared = HashSet::new();

        rebind_shortcut(
            &mut cfg,
            LayoutStyle::Hyprland,
            &defaults,
            &close,
            Some("Win+Z"),
        );
        pinned.insert(close.id, "Win+Z".to_owned());
        cfg.hyprland
            .bindings
            .insert("Win+A".to_owned(), "close".to_owned());

        let resolved =
            resolve_shortcuts_with_state(&cfg, LayoutStyle::Hyprland, &defaults, &pinned, &cleared);
        assert_eq!(resolved[&close.id].as_deref(), Some("Win+Z"));
        let customs =
            custom_bindings_with_resolved(&cfg, LayoutStyle::Hyprland, &defaults, &resolved);
        assert!(customs.iter().any(|(k, v, _)| k == "Win+A" && v == "close"));
        assert!(!customs.iter().any(|(k, _, _)| k == "Win+Z"));
    }

    #[test]
    fn replacing_shared_niri_conflict_uses_stateful_map() {
        let defaults = default_shortcuts();
        let left_rows: Vec<_> = defaults
            .iter()
            .filter(|e| e.scope.applies_to(LayoutStyle::Niri) && e.cmd == "focus --direction left")
            .cloned()
            .collect();
        let close = defaults
            .iter()
            .find(|e| e.scope.applies_to(LayoutStyle::Niri) && e.cmd == "close")
            .unwrap()
            .clone();
        let mut cfg = MotionConfig::default();
        let mut pinned = BTreeMap::new();
        let mut cleared = HashSet::new();

        // Rebind row 0 -> Win+Alt+2, row 1 -> Win+Alt+1.
        rebind_shortcut_from(
            &mut cfg,
            LayoutStyle::Niri,
            &defaults,
            &left_rows[0],
            Some(&left_rows[0].default_keys),
            Some("Win+Alt+2"),
        );
        pinned.insert(left_rows[0].id, "Win+Alt+2".to_owned());
        rebind_shortcut_from(
            &mut cfg,
            LayoutStyle::Niri,
            &defaults,
            &left_rows[1],
            Some(&left_rows[1].default_keys),
            Some("Win+Alt+1"),
        );
        pinned.insert(left_rows[1].id, "Win+Alt+1".to_owned());

        let cur_res =
            resolve_shortcuts_with_state(&cfg, LayoutStyle::Niri, &defaults, &pinned, &cleared);
        let norm = norm_chord("Win+Alt+1");
        let conflicts: Vec<_> = defaults
            .iter()
            .filter(|e| e.scope.applies_to(LayoutStyle::Niri) && e.id != close.id)
            .filter(|e| {
                cur_res
                    .get(&e.id)
                    .and_then(Option::as_deref)
                    .is_some_and(|k| norm_chord(k) == norm)
            })
            .cloned()
            .collect();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].id, left_rows[1].id);

        for c in conflicts {
            let c_prev = cur_res.get(&c.id).and_then(Option::as_deref);
            rebind_shortcut_from(&mut cfg, LayoutStyle::Niri, &defaults, &c, c_prev, None);
            pinned.remove(&c.id);
            cleared.insert(c.id);
        }
        let after =
            resolve_shortcuts_with_state(&cfg, LayoutStyle::Niri, &defaults, &pinned, &cleared);
        assert_eq!(after[&left_rows[0].id].as_deref(), Some("Win+Alt+2"));
        assert_eq!(after[&left_rows[1].id], None);
    }

    #[test]
    fn custom_binding_replaces_unbind_but_rejects_active_command() {
        let defaults = default_shortcuts();
        let close = defaults
            .iter()
            .find(|e| e.scope.applies_to(LayoutStyle::Hyprland) && e.cmd == "close")
            .unwrap()
            .clone();
        let mut cfg = MotionConfig::default();

        // Clearing default `Win+Q` writes `"Win+Q" = "unbind"` in `[hyprland.bindings]`.
        rebind_shortcut(&mut cfg, LayoutStyle::Hyprland, &defaults, &close, None);
        assert_eq!(
            cfg.hyprland
                .bindings
                .get(&close.default_keys)
                .map(String::as_str),
            Some("unbind")
        );

        // Reusing the freed key (even with an alias spelling) must succeed and replace `unbind`.
        let alias = close.default_keys.replace("Win+", "Super+");
        add_custom_binding(&mut cfg, Some(LayoutStyle::Hyprland), &alias, "mode panes")
            .expect("freed unbind key must be reusable");
        assert_eq!(cfg.hyprland.bindings.len(), 1);
        assert_eq!(
            cfg.hyprland.bindings.get(&alias).map(String::as_str),
            Some("mode panes")
        );

        // Re-adding a chord already bound to a real command must still be rejected.
        let err = add_custom_binding(
            &mut cfg,
            Some(LayoutStyle::Hyprland),
            &close.default_keys,
            "toggle-overview",
        )
        .expect_err("active command chord must be rejected");
        assert!(err.contains("already bound"), "got: {err}");
        assert_eq!(
            cfg.hyprland.bindings.get(&alias).map(String::as_str),
            Some("mode panes")
        );
    }

    #[test]
    fn clearing_global_binding_unbinds_it_in_style_table() {
        let defaults = default_shortcuts();
        let target = defaults
            .iter()
            .find(|e| {
                e.scope.applies_to(LayoutStyle::Hyprland) && e.cmd == "focus --direction left"
            })
            .unwrap()
            .clone();
        let mut cfg = MotionConfig::default();
        cfg.bindings
            .insert(target.default_keys.clone(), "unbind".to_owned());
        cfg.bindings
            .insert("Alt+F".to_owned(), "focus --direction left".to_owned());

        assert_eq!(
            effective_keys(&cfg, LayoutStyle::Hyprland, &target, &defaults).as_deref(),
            Some("Alt+F")
        );
        rebind_shortcut(&mut cfg, LayoutStyle::Hyprland, &defaults, &target, None);
        assert_eq!(
            effective_keys(&cfg, LayoutStyle::Hyprland, &target, &defaults),
            None
        );
        assert_eq!(
            cfg.hyprland.bindings.get("Alt+F").map(String::as_str),
            Some("unbind")
        );
    }

    #[test]
    fn custom_binding_for_catalog_command_stays_visible() {
        let defaults = default_shortcuts();
        let mut cfg = MotionConfig::default();
        cfg.hyprland
            .bindings
            .insert("Win+F12".to_owned(), "close".to_owned());
        let customs = custom_bindings(&cfg, LayoutStyle::Hyprland, &defaults);
        assert!(
            customs
                .iter()
                .any(|(k, v, _)| k == "Win+F12" && v == "close"),
            "expected extra binding to remain visible: {customs:?}"
        );
    }
}

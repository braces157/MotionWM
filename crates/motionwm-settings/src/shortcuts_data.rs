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

/// Resolves the effective shortcut chord currently bound to `entry` in `style`,
/// returning `None` if explicitly unbound via `"unbind"`.
pub fn effective_keys(
    cfg: &MotionConfig,
    style: LayoutStyle,
    entry: &ShortcutEntry,
) -> Option<String> {
    let style_map = table_for_style(cfg, style);
    // Check if user rebound this exact command in style table or global bindings
    for (k, v) in style_map {
        if v.trim() == entry.cmd {
            return Some(k.clone());
        }
    }
    for (k, v) in &cfg.bindings {
        if v.trim() == entry.cmd {
            return Some(k.clone());
        }
    }
    // Check if the default key was explicitly unbound or reassigned
    if let Some(val) = style_map.get(&entry.default_keys)
        && val.trim() != entry.cmd
    {
        return None;
    }
    if let Some(val) = cfg.bindings.get(&entry.default_keys)
        && val.trim() != entry.cmd
    {
        return None;
    }
    Some(entry.default_keys.clone())
}

/// Returns custom bindings in `style` or `[bindings]` that don't match one of the default entries.
pub fn custom_bindings(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
) -> Vec<(String, String, &'static str)> {
    let default_cmds: HashSet<&str> = defaults
        .iter()
        .filter(|e| e.scope.applies_to(style))
        .map(|e| e.cmd.as_str())
        .collect();
    let default_keys: HashSet<&str> = defaults
        .iter()
        .filter(|e| e.scope.applies_to(style))
        .map(|e| e.default_keys.as_str())
        .collect();

    let mut out = Vec::new();
    for (k, v) in &cfg.bindings {
        let vt = v.trim();
        if vt == "unbind" && default_keys.contains(k.as_str()) {
            continue;
        }
        if !default_cmds.contains(vt) {
            out.push((k.clone(), v.clone(), "[bindings]"));
        }
    }
    let table_name = match style {
        LayoutStyle::Hyprland => "[hyprland.bindings]",
        LayoutStyle::Niri => "[niri.bindings]",
        LayoutStyle::Tags => "[tags.bindings]",
    };
    for (k, v) in table_for_style(cfg, style) {
        let vt = v.trim();
        if vt == "unbind" && default_keys.contains(k.as_str()) {
            continue;
        }
        if !default_cmds.contains(vt) {
            out.push((k.clone(), v.clone(), table_name));
        }
    }
    out
}

/// Normalizes a shortcut chord string for case-insensitive conflict detection.
pub fn norm_chord(keys: &str) -> String {
    keys.split('+')
        .map(|p| p.trim().to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("+")
}

/// Finds a conflicting command description using `new_keys` in `style`, ignoring `ignore_cmd`.
pub fn find_conflict(
    cfg: &MotionConfig,
    style: LayoutStyle,
    defaults: &[ShortcutEntry],
    new_keys: &str,
    ignore_cmd: &str,
) -> Option<(String, String)> {
    let target = norm_chord(new_keys);
    for entry in defaults {
        if !entry.scope.applies_to(style) || entry.cmd == ignore_cmd {
            continue;
        }
        if let Some(cur) = effective_keys(cfg, style, entry)
            && norm_chord(&cur) == target
        {
            return Some((entry.cmd.clone(), entry.desc.clone()));
        }
    }
    for (k, v, _) in custom_bindings(cfg, style, defaults) {
        if v.trim() != ignore_cmd && v.trim() != "unbind" && norm_chord(&k) == target {
            return Some((v.clone(), format!("Custom bind: {v}")));
        }
    }
    None
}

/// Rebinds `entry` to `new_keys` inside `style`, preserving clean minimal TOML diffs.
pub fn rebind_shortcut(
    cfg: &mut MotionConfig,
    style: LayoutStyle,
    entry: &ShortcutEntry,
    new_keys: Option<&str>,
) {
    let style_map = table_for_style_mut(cfg, style);
    // Remove previous overrides pointing at this command
    style_map.retain(|_, v| v.trim() != entry.cmd);
    if let Some(keys) = new_keys {
        if norm_chord(keys) == norm_chord(&entry.default_keys) {
            style_map.remove(&entry.default_keys);
        } else {
            style_map.insert(entry.default_keys.clone(), "unbind".to_owned());
            style_map.insert(keys.to_owned(), entry.cmd.clone());
        }
    } else {
        style_map.insert(entry.default_keys.clone(), "unbind".to_owned());
    }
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

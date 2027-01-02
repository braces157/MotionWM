use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::config::ConfigError;

/// Maximum recursive nesting depth for `imports` / `optional_imports`.
pub const MAX_IMPORT_DEPTH: usize = 8;

/// Resolved file list and non-fatal diagnostics produced while expanding modular config imports.
#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct ConfigImportSummary {
    /// Imported files actually loaded, in deterministic merge order (excluding the root file).
    pub imported_files: Vec<PathBuf>,
    /// Non-fatal warnings (e.g., a required `imports` glob matched zero files).
    pub warnings: Vec<String>,
}

pub(crate) fn load_merged_toml_file(
    path: &Path,
) -> Result<(toml::Value, ConfigImportSummary), ConfigError> {
    let raw = fs::read_to_string(path)
        .map_err(|e| ConfigError::Io(format!("{}: {e}", path.display())))?;
    load_merged_toml_with_root(path, &raw)
}

pub(crate) fn load_merged_toml_with_root(
    root_path: &Path,
    root_contents: &str,
) -> Result<(toml::Value, ConfigImportSummary), ConfigError> {
    let mut stack = Vec::new();
    let mut summary = ConfigImportSummary::default();
    let merged = resolve_file(root_path, Some(root_contents), 0, &mut stack, &mut summary)?;
    Ok((toml::Value::Table(merged), summary))
}

fn resolve_file(
    path: &Path,
    preloaded: Option<&str>,
    depth: usize,
    active_stack: &mut Vec<PathBuf>,
    summary: &mut ConfigImportSummary,
) -> Result<toml::Table, ConfigError> {
    if depth > MAX_IMPORT_DEPTH {
        return Err(ConfigError::Validation(format!(
            "config import nesting depth exceeded maximum of {MAX_IMPORT_DEPTH} at {}",
            path.display()
        )));
    }

    let canonical = canonical_or_absolute(path)?;
    if let Some(pos) = active_stack.iter().position(|p| p == &canonical) {
        let mut chain: Vec<String> = active_stack[pos..]
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        chain.push(canonical.display().to_string());
        return Err(ConfigError::Validation(format!(
            "config import cycle detected: {}",
            chain.join(" -> ")
        )));
    }

    let raw = match preloaded {
        Some(text) => text.to_owned(),
        None => fs::read_to_string(path)
            .map_err(|e| ConfigError::Io(format!("{}: {e}", path.display())))?,
    };
    let mut own_table: toml::Table =
        toml::from_str(&raw).map_err(|e| ConfigError::Parse(format!("{}: {e}", path.display())))?;

    let imports = extract_string_array(&own_table, "imports", path)?;
    let optional_imports = extract_string_array(&own_table, "optional_imports", path)?;

    if depth > 0 {
        for root_only in ["app", "updates"] {
            if own_table.contains_key(root_only) {
                return Err(ConfigError::Validation(format!(
                    "{}: '[{root_only}]' must be defined in the root config.toml (MotionWMTray reads it before startup)",
                    path.display()
                )));
            }
        }
        // Child import declarations should not override the root file's own `imports` metadata.
        own_table.remove("imports");
        own_table.remove("optional_imports");
    }

    active_stack.push(canonical.clone());
    let mut merged = toml::Table::new();
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let result = (|| -> Result<(), ConfigError> {
        for (patterns, optional) in [(&imports, false), (&optional_imports, true)] {
            for pattern in patterns {
                if is_glob_pattern(pattern) {
                    let matches = expand_glob(base_dir, pattern, path)?;
                    let mut loaded_any = false;
                    for child in matches {
                        let child_canonical = canonical_or_absolute(&child)?;
                        if child_canonical == canonical {
                            // `imports = ["*.toml"]` in the config directory skips the declaring file.
                            continue;
                        }
                        loaded_any = true;
                        let child_table =
                            resolve_file(&child, None, depth + 1, active_stack, summary)?;
                        merge_tables(&mut merged, child_table);
                        summary.imported_files.push(child);
                    }
                    if !loaded_any && !optional {
                        summary.warnings.push(format!(
                            "{}: import glob {pattern:?} matched no files",
                            path.display()
                        ));
                    }
                } else {
                    let pat_path = Path::new(pattern);
                    let child = if pat_path.is_absolute() {
                        pat_path.to_path_buf()
                    } else {
                        base_dir.join(pat_path)
                    };
                    if !child.exists() {
                        if optional {
                            continue;
                        }
                        return Err(ConfigError::Io(format!(
                            "{}: imported file not found: {}",
                            path.display(),
                            child.display()
                        )));
                    }
                    if !child.is_file() {
                        return Err(ConfigError::Io(format!(
                            "{}: imported path is not a file: {}",
                            path.display(),
                            child.display()
                        )));
                    }
                    let child_table = resolve_file(&child, None, depth + 1, active_stack, summary)?;
                    merge_tables(&mut merged, child_table);
                    summary.imported_files.push(child);
                }
            }
        }
        Ok(())
    })();

    active_stack.pop();
    result?;

    // Declaring file keys always apply last so root overrides take precedence over imports.
    merge_tables(&mut merged, own_table);
    Ok(merged)
}

fn canonical_or_absolute(path: &Path) -> Result<PathBuf, ConfigError> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }
    std::path::absolute(path).map_err(|e| ConfigError::Io(format!("{}: {e}", path.display())))
}

fn extract_string_array(
    table: &toml::Table,
    key: &str,
    path: &Path,
) -> Result<Vec<String>, ConfigError> {
    let Some(val) = table.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = val.as_array() else {
        return Err(ConfigError::Parse(format!(
            "{}: '{key}' must be an array of file paths or globs",
            path.display()
        )));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(ConfigError::Parse(format!(
                "{}: every entry in '{key}' must be a string",
                path.display()
            )));
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::Validation(format!(
                "{}: '{key}' contains an empty path",
                path.display()
            )));
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

fn is_glob_pattern(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?')
}

fn expand_glob(
    base_dir: &Path,
    pattern: &str,
    declaring_path: &Path,
) -> Result<Vec<PathBuf>, ConfigError> {
    if pattern.contains("**") {
        return Err(ConfigError::Validation(format!(
            "{}: recursive '**' glob is not supported in import pattern {pattern:?}",
            declaring_path.display()
        )));
    }
    let pat_path = Path::new(pattern);
    let mut candidates = vec![if pat_path.is_absolute() {
        PathBuf::new()
    } else {
        base_dir.to_path_buf()
    }];

    for comp in pat_path.components() {
        match comp {
            Component::Prefix(p) => {
                for c in &mut candidates {
                    c.push(p.as_os_str());
                }
            }
            Component::RootDir => {
                for c in &mut candidates {
                    c.push(comp.as_os_str());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                for c in &mut candidates {
                    c.push("..");
                }
            }
            Component::Normal(seg) => {
                let seg_str = seg.to_string_lossy();
                if is_glob_pattern(&seg_str) {
                    let mut next = Vec::new();
                    for dir in candidates {
                        let Ok(entries) = fs::read_dir(&dir) else {
                            continue;
                        };
                        for entry in entries.flatten() {
                            let name = entry.file_name();
                            let name_str = name.to_string_lossy();
                            if glob_match(&seg_str, &name_str) {
                                next.push(entry.path());
                            }
                        }
                    }
                    candidates = next;
                } else {
                    for c in &mut candidates {
                        c.push(seg);
                    }
                }
            }
        }
    }

    candidates.retain(|p| p.is_file());
    candidates.sort_by(|a, b| {
        let a_str = a.to_string_lossy();
        let b_str = b.to_string_lossy();
        a_str
            .to_ascii_lowercase()
            .cmp(&b_str.to_ascii_lowercase())
            .then_with(|| a_str.cmp(&b_str))
    });
    Ok(candidates)
}

/// Non-backtracking wildcard matcher supporting `*` (0+ chars) and `?` (single char).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = if cfg!(windows) {
        pattern.chars().map(|c| c.to_ascii_lowercase()).collect()
    } else {
        pattern.chars().collect()
    };
    let t: Vec<char> = if cfg!(windows) {
        text.chars().map(|c| c.to_ascii_lowercase()).collect()
    } else {
        text.chars().collect()
    };
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_table_array(arr: &[toml::Value]) -> bool {
    !arr.is_empty() && arr.iter().all(toml::Value::is_table)
}

fn is_string_array(arr: &[toml::Value]) -> bool {
    !arr.is_empty() && arr.iter().all(toml::Value::is_str)
}

fn merge_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base_tbl)), toml::Value::Table(overlay_tbl)) => {
                merge_tables(base_tbl, overlay_tbl);
            }
            (Some(toml::Value::Array(base_arr)), toml::Value::Array(overlay_arr))
                if (is_table_array(base_arr) && is_table_array(&overlay_arr))
                    || (key == "exec_once"
                        && is_string_array(base_arr)
                        && is_string_array(&overlay_arr)) =>
            {
                base_arr.extend(overlay_arr);
            }
            (_, other) => {
                base.insert(key, other);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matcher_handles_wildcards_and_case() {
        assert!(glob_match("*.toml", "rules.toml"));
        assert!(glob_match("??-rules-*.toml", "01-rules-browsers.toml"));
        assert!(!glob_match("??-rules-*.toml", "1-rules-browsers.toml"));
        assert!(!glob_match("*.toml", "rules.txt"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*b*c", "axxxbyyyc"));
        assert!(!glob_match("a*b*c", "axxxbyyy"));
        #[cfg(windows)]
        assert!(glob_match("*.toml", "BROWSERS.TOML"));
    }

    #[test]
    fn merge_tables_deep_merges_tables_concatenates_table_arrays_and_replaces_scalars() {
        let mut base: toml::Table = toml::from_str(
            r##"
            [appearance]
            focused_border_hex = "#111111"
            shadows_enabled = true

            [bindings]
            "Win+Q" = "close"
            "Win+O" = "toggle-overview"

            [layout]
            column_widths = ["33%", "50%"]

            [[rules]]
            name = "imported-rule"
            process_equals = "Notepad"
            action = "float"
            "##,
        )
        .unwrap();
        let overlay: toml::Table = toml::from_str(
            r##"
            [appearance]
            focused_border_hex = "#8fc4ff"

            [bindings]
            "Win+Q" = "unbind"

            [layout]
            column_widths = ["50%", "100%"]

            [[rules]]
            name = "root-rule"
            process_equals = "Taskmgr"
            action = "float"
            "##,
        )
        .unwrap();

        merge_tables(&mut base, overlay);

        assert_eq!(
            base["appearance"]["focused_border_hex"].as_str(),
            Some("#8fc4ff")
        );
        assert_eq!(base["appearance"]["shadows_enabled"].as_bool(), Some(true));
        assert_eq!(base["bindings"]["Win+Q"].as_str(), Some("unbind"));
        assert_eq!(base["bindings"]["Win+O"].as_str(), Some("toggle-overview"));
        let widths: Vec<&str> = base["layout"]["column_widths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(widths, vec!["50%", "100%"]);
        let rule_names: Vec<&str> = base["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(rule_names, vec!["imported-rule", "root-rule"]);
    }

    #[test]
    fn merge_tables_concatenates_exec_once_and_allows_empty_override() {
        let mut base: toml::Table = toml::from_str(
            r#"
            exec_once = ["bar.exe", "tray.exe"]
            "#,
        )
        .unwrap();
        let overlay: toml::Table = toml::from_str(
            r#"
            exec_once = ["term.exe"]
            "#,
        )
        .unwrap();
        merge_tables(&mut base, overlay);

        let cmds: Vec<&str> = base["exec_once"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(cmds, vec!["bar.exe", "tray.exe", "term.exe"]);

        let clear: toml::Table = toml::from_str("exec_once = []").unwrap();
        merge_tables(&mut base, clear);
        assert!(base["exec_once"].as_array().unwrap().is_empty());
    }

    #[test]
    fn merge_tables_deep_merges_gestures_and_bindings() {
        let mut base: toml::Table = toml::from_str(
            r#"
            [gestures]
            enabled = true
            swipe_threshold_percent = 20
            cooldown_ms = 250

            [gestures.bindings]
            "3:left" = "workspace-prev"
            "3:right" = "workspace-next"
            "#,
        )
        .unwrap();
        let overlay: toml::Table = toml::from_str(
            r#"
            [gestures]
            cooldown_ms = 400

            [gestures.bindings]
            "3:right" = "unbind"
            "4:up" = "toggle-overview"
            "#,
        )
        .unwrap();

        merge_tables(&mut base, overlay);

        assert_eq!(base["gestures"]["enabled"].as_bool(), Some(true));
        assert_eq!(
            base["gestures"]["swipe_threshold_percent"].as_integer(),
            Some(20)
        );
        assert_eq!(base["gestures"]["cooldown_ms"].as_integer(), Some(400));
        assert_eq!(
            base["gestures"]["bindings"]["3:left"].as_str(),
            Some("workspace-prev")
        );
        assert_eq!(
            base["gestures"]["bindings"]["3:right"].as_str(),
            Some("unbind")
        );
        assert_eq!(
            base["gestures"]["bindings"]["4:up"].as_str(),
            Some("toggle-overview")
        );
    }

    #[test]
    fn load_merged_toml_concatenates_exec_once_in_import_order_and_merges_gestures() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let dir = TempDir(std::env::temp_dir().join(format!(
            "motionwm-config-imports-{}-{nanos}",
            std::process::id()
        )));
        fs::create_dir_all(&dir.0).unwrap();

        let first = dir.0.join("01-base.toml");
        let second = dir.0.join("02-extra.toml");
        let root = dir.0.join("config.toml");

        fs::write(
            &first,
            r#"
            exec_once = ["first.exe"]

            [gestures]
            enabled = true
            swipe_threshold_percent = 18

            [gestures.bindings]
            "3:left" = "workspace-prev"
            "3:right" = "workspace-next"
            "#,
        )
        .unwrap();
        fs::write(
            &second,
            r#"
            exec_once = ["second.exe"]

            [gestures]
            cooldown_ms = 200

            [gestures.bindings]
            "3:down" = "close"
            "#,
        )
        .unwrap();

        let root_raw = r#"
            imports = ["01-base.toml", "02-extra.toml"]
            exec_once = ["root.exe"]

            [gestures]
            cooldown_ms = 350

            [gestures.bindings]
            "3:right" = "focus-next"
        "#;

        let (merged, summary) = load_merged_toml_with_root(&root, root_raw).unwrap();
        assert_eq!(summary.imported_files, vec![first, second]);
        assert!(summary.warnings.is_empty());

        let cmds: Vec<&str> = merged["exec_once"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(cmds, vec!["first.exe", "second.exe", "root.exe"]);

        let gestures = &merged["gestures"];
        assert_eq!(gestures["enabled"].as_bool(), Some(true));
        assert_eq!(gestures["swipe_threshold_percent"].as_integer(), Some(18));
        assert_eq!(gestures["cooldown_ms"].as_integer(), Some(350));
        assert_eq!(
            gestures["bindings"]["3:left"].as_str(),
            Some("workspace-prev")
        );
        assert_eq!(gestures["bindings"]["3:right"].as_str(), Some("focus-next"));
        assert_eq!(gestures["bindings"]["3:down"].as_str(), Some("close"));
    }
}

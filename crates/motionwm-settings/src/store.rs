//! Config persistence layer: load, validate, diff, atomic backup/replace write,
//! `ReloadChecked` IPC reload, display inspection, and shell helper actions.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use motionwm::config::{ConfigCheckReport, MotionConfig};
use motionwm::ipc::{
    DEFAULT_IPC_PIPE, IpcRequest, TraySignalOutcome, send_request, signal_tray_reload,
};
use motionwm::rules::{WindowRule, WindowRuleAction};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug)]
pub enum DiffKind {
    Context,
    Removed,
    Added,
}

#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    pub path: PathBuf,
    pub existed_on_disk: bool,
    pub parse_error: Option<String>,
    pub raw_original: String,
    pub baseline: MotionConfig,
    pub config: MotionConfig,
    pub baseline_toml: String,
}

pub fn default_config_path() -> PathBuf {
    if let Some(dir) = env::var_os("APPDATA") {
        return PathBuf::from(dir).join("MotionWM").join("config.toml");
    }
    PathBuf::from("config.toml")
}

/// Returns the default starter config matching `config.example.toml` when no file exists yet.
pub fn starter_config() -> MotionConfig {
    let mut cfg = MotionConfig::default();
    cfg.rules.push(WindowRule {
        name: "float-task-manager".to_owned(),
        process_equals: Some("Taskmgr".to_owned()),
        process_prefix: None,
        process_contains: None,
        class_equals: None,
        class_prefix: None,
        title_equals: None,
        title_contains: None,
        patterns: Default::default(),
        effects: Default::default(),
        action: WindowRuleAction::Float {
            centered: true,
            topmost: true,
            pinned: false,
        },
    });
    cfg.rules.push(WindowRule {
        name: "ignore-snipping-overlay".to_owned(),
        process_equals: Some("ScreenClippingHost".to_owned()),
        process_prefix: None,
        process_contains: None,
        class_equals: None,
        class_prefix: None,
        title_equals: None,
        title_contains: None,
        patterns: Default::default(),
        effects: Default::default(),
        action: WindowRuleAction::Ignore,
    });
    cfg
}

pub fn serialize_config(cfg: &MotionConfig) -> Result<String, String> {
    toml::to_string_pretty(cfg).map_err(|e| format!("failed to serialize config: {e}"))
}

impl ConfigStore {
    pub fn load(path: PathBuf) -> Self {
        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(raw) => match toml::from_str::<MotionConfig>(&raw) {
                    Ok(cfg) => {
                        let baseline_toml = serialize_config(&cfg).unwrap_or_else(|_| raw.clone());
                        Self {
                            path,
                            existed_on_disk: true,
                            parse_error: None,
                            raw_original: raw,
                            baseline: cfg.clone(),
                            config: cfg,
                            baseline_toml,
                        }
                    }
                    Err(err) => {
                        let fallback = starter_config();
                        let baseline_toml = serialize_config(&fallback).unwrap_or_default();
                        Self {
                            path,
                            existed_on_disk: true,
                            parse_error: Some(err.to_string()),
                            raw_original: raw,
                            baseline: fallback.clone(),
                            config: fallback,
                            baseline_toml,
                        }
                    }
                },
                Err(err) => {
                    let fallback = starter_config();
                    let baseline_toml = serialize_config(&fallback).unwrap_or_default();
                    Self {
                        path,
                        existed_on_disk: true,
                        parse_error: Some(err.to_string()),
                        raw_original: String::new(),
                        baseline: fallback.clone(),
                        config: fallback,
                        baseline_toml,
                    }
                }
            }
        } else {
            let cfg = starter_config();
            let baseline_toml = serialize_config(&cfg).unwrap_or_default();
            Self {
                path,
                existed_on_disk: false,
                parse_error: None,
                raw_original: baseline_toml.clone(),
                baseline: cfg.clone(),
                config: cfg,
                baseline_toml,
            }
        }
    }

    pub fn current_toml(&self) -> Result<String, String> {
        serialize_config(&self.config)
    }

    pub fn has_imports(&self) -> bool {
        !self.config.imports.is_empty() || !self.config.optional_imports.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.config != self.baseline
    }

    pub fn dirty_diff_count(&self) -> usize {
        if !self.is_dirty() {
            return 0;
        }
        let mut count = 0usize;
        for line in self.diff_lines() {
            if matches!(line.kind, DiffKind::Added | DiffKind::Removed) {
                count += 1;
            }
        }
        count.max(1)
    }

    pub fn dirty_sections(&self) -> (bool, bool, bool, bool, bool, bool, bool) {
        let a = &self.baseline;
        let b = &self.config;
        let motion = a.motion != b.motion;
        let layout = a.layout.style != b.layout.style
            || a.layout.default_mode != b.layout.default_mode
            || a.layout.workspace_modes != b.layout.workspace_modes
            || a.layout.local_workspaces_per_monitor != b.layout.local_workspaces_per_monitor
            || a.layout.max_workspaces_per_monitor != b.layout.max_workspaces_per_monitor
            || a.layout.persistent_empty_workspaces != b.layout.persistent_empty_workspaces
            || a.layout.smart_gaps != b.layout.smart_gaps
            || a.layout.deck_tabs != b.layout.deck_tabs
            || a.layout.scrolling_columns != b.layout.scrolling_columns
            || a.layout.scrolling_direction != b.layout.scrolling_direction
            || a.layout.center_focused_column != b.layout.center_focused_column
            || a.layout.column_widths != b.layout.column_widths
            || a.gaps != b.gaps
            || a.scratchpad != b.scratchpad
            || a.scratchpads != b.scratchpads
            || a.tag_rules != b.tag_rules
            || a.workspaces != b.workspaces
            || a.auto_layouts != b.auto_layouts;
        let surfaces = a.appearance != b.appearance || a.bar_compat != b.bar_compat;
        let input = a.input != b.input
            || a.switcher != b.switcher
            || a.layout.focus_follows_cursor != b.layout.focus_follows_cursor
            || a.layout.mouse_follows_focus != b.layout.mouse_follows_focus;
        let shortcuts = a.bindings != b.bindings
            || a.hyprland != b.hyprland
            || a.niri != b.niri
            || a.tags != b.tags
            || a.modes != b.modes;
        let rules = a.rules != b.rules;
        let about = a.app != b.app || a.updates != b.updates;
        (motion, layout, surfaces, input, shortcuts, rules, about)
    }

    pub fn revert(&mut self) {
        self.config = self.baseline.clone();
    }

    pub fn reset_to_defaults(&mut self) {
        self.config = starter_config();
    }

    /// Validates the current configuration (expanding sibling `imports` when present).
    pub fn validate(&self) -> Result<ConfigCheckReport, String> {
        let text = self.current_toml()?;
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty())
            && parent.exists()
            && self.has_imports()
        {
            let tmp = parent.join(format!(
                ".motionwm-settings-check-{}.tmp",
                std::process::id()
            ));
            fs::write(&tmp, &text).map_err(|e| format!("failed to write temp check file: {e}"))?;
            let result = MotionConfig::check_file_with_root(&tmp, &self.path);
            let _ = fs::remove_file(&tmp);
            return result.map_err(|e| e.to_string());
        }
        // In-memory validation when there are no external imports
        let cfg = MotionConfig::from_toml_str(&text).map_err(|e| e.to_string())?;
        Ok(ConfigCheckReport {
            binding_count: cfg.bindings.len()
                + cfg.hyprland.bindings.len()
                + cfg.niri.bindings.len()
                + cfg.tags.bindings.len(),
            mouse_binding_count: 0,
            imported_files: Vec::new(),
            warnings: Vec::new(),
            config: cfg,
        })
    }

    /// Validates, backs up `config.toml` -> `config.toml.bak`, atomically writes `config.toml`,
    /// and asks the running MotionWM session to reload with SHA-256 verification.
    pub fn save_and_apply(&mut self) -> Result<String, String> {
        let report = self.validate()?;
        let text = self.current_toml()?;
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|e| format!("could not create config folder: {e}"))?;

        if self.path.exists() {
            let bak = self.path.with_extension("toml.bak");
            let _ = fs::copy(&self.path, &bak);
        }

        let tmp = parent.join(format!(".config.toml.gpui-{}.tmp", std::process::id()));
        fs::write(&tmp, &text).map_err(|e| format!("failed to write temp config: {e}"))?;
        if let Err(err) = replace_file_atomic(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to replace {}: {err}", self.path.display()));
        }

        let sha256 = sha256_hex(text.as_bytes());
        self.baseline = self.config.clone();
        self.baseline_toml = text.clone();
        self.raw_original = text;
        self.existed_on_disk = true;
        self.parse_error = None;

        let warn_suffix = if report.warnings.is_empty() {
            String::new()
        } else {
            format!(" ({} warning)", report.warnings.len())
        };

        // Ask the live session to reload if running; treat "not running" as a clean save to disk.
        match send_request(
            DEFAULT_IPC_PIPE,
            &IpcRequest::ReloadChecked {
                path: self.path.clone(),
                sha256,
            },
        ) {
            Ok(resp) if resp.ok => Ok(format!("Saved & applied live{warn_suffix}")),
            Ok(resp) => Ok(format!(
                "Saved to disk (reload note: {}){warn_suffix}",
                resp.message
            )),
            Err(_) => Ok(format!("Saved to disk (MotionWM not running){warn_suffix}")),
        }
    }

    /// Computes a clean line-level diff with 2 lines of context between baseline and current TOML.
    pub fn diff_lines(&self) -> Vec<DiffLine> {
        let old_str = &self.baseline_toml;
        let new_str = self.current_toml().unwrap_or_default();
        if old_str == &new_str {
            return Vec::new();
        }
        let old_lines: Vec<&str> = old_str.lines().collect();
        let new_lines: Vec<&str> = new_str.lines().collect();

        // Simple LCS diff (configs are typically < 400 lines, so O(n*m) is instant).
        let n = old_lines.len();
        let m = new_lines.len();
        if n * m > 250_000 {
            let mut fallback = Vec::new();
            for (i, line) in new_lines.iter().enumerate() {
                fallback.push(DiffLine {
                    kind: DiffKind::Added,
                    text: (*line).to_owned(),
                    old_no: None,
                    new_no: Some(i + 1),
                });
            }
            return fallback;
        }
        let mut dp = vec![0u32; (n + 1) * (m + 1)];
        let stride = m + 1;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * stride + j] = if old_lines[i] == new_lines[j] {
                    dp[(i + 1) * stride + j + 1] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + j + 1])
                };
            }
        }
        let mut raw = Vec::new();
        let (mut i, mut j) = (0usize, 0usize);
        while i < n || j < m {
            if i < n && j < m && old_lines[i] == new_lines[j] {
                raw.push(DiffLine {
                    kind: DiffKind::Context,
                    text: old_lines[i].to_owned(),
                    old_no: Some(i + 1),
                    new_no: Some(j + 1),
                });
                i += 1;
                j += 1;
            } else if i < n && (j == m || dp[(i + 1) * stride + j] >= dp[i * stride + j + 1]) {
                raw.push(DiffLine {
                    kind: DiffKind::Removed,
                    text: old_lines[i].to_owned(),
                    old_no: Some(i + 1),
                    new_no: None,
                });
                i += 1;
            } else {
                raw.push(DiffLine {
                    kind: DiffKind::Added,
                    text: new_lines[j].to_owned(),
                    old_no: None,
                    new_no: Some(j + 1),
                });
                j += 1;
            }
        }
        // Keep only changed lines plus 1 line of context
        let mut keep = vec![false; raw.len()];
        for (idx, line) in raw.iter().enumerate() {
            if !matches!(line.kind, DiffKind::Context) {
                keep[idx] = true;
                if idx > 0 {
                    keep[idx - 1] = true;
                }
                if idx + 1 < raw.len() {
                    keep[idx + 1] = true;
                }
            }
        }
        raw.into_iter()
            .enumerate()
            .filter_map(|(idx, line)| keep[idx].then_some(line))
            .collect()
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn replace_file_atomic(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        use windows::core::PCWSTR;

        let src: Vec<u16> = tmp
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst: Vec<u16> = dest
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            MoveFileExW(
                PCWSTR(src.as_ptr()),
                PCWSTR(dst.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| std::io::Error::other(e.to_string()))
    }
    #[cfg(not(windows))]
    {
        fs::rename(tmp, dest)
    }
}

pub fn trigger_tray_reload() -> Result<String, String> {
    match signal_tray_reload() {
        Ok(TraySignalOutcome::Signaled) => Ok("Reload signal sent to MotionWM tray".to_owned()),
        Ok(TraySignalOutcome::NotRunning) => Err("MotionWM tray is not running".to_owned()),
        Ok(TraySignalOutcome::AccessDenied) => {
            Err("MotionWM tray is running as administrator".to_owned())
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn is_startup_enabled() -> bool {
    let Some(appdata) = env::var_os("APPDATA") else {
        return false;
    };
    let lnk = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
        .join("MotionWM.lnk");
    lnk.exists()
}

pub fn open_config_folder(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::process::Command::new("explorer.exe")
            .arg(parent)
            .spawn();
    }
}

pub fn open_url(url: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_txt_loads_all_102_entries() {
        let entries = crate::shortcuts_data::default_shortcuts();
        assert_eq!(entries.len(), 102, "expected all 102 verbatim entries");
    }

    #[test]
    fn starter_config_roundtrips_and_validates() {
        let cfg = starter_config();
        let text = serialize_config(&cfg).expect("serialize starter config");
        let parsed = MotionConfig::from_toml_str(&text).expect("validate starter config");
        assert_eq!(parsed.rules.len(), 2);
        assert_eq!(parsed.appearance.focused_border_hex, "#ceb8f8");
        assert_eq!(parsed.motion.open_ms, 170);
    }

    #[test]
    fn diff_lines_reports_changed_fields() {
        let mut store = ConfigStore {
            path: PathBuf::from("test.toml"),
            existed_on_disk: false,
            parse_error: None,
            raw_original: String::new(),
            baseline: starter_config(),
            config: starter_config(),
            baseline_toml: serialize_config(&starter_config()).unwrap(),
        };
        assert!(!store.is_dirty());
        assert_eq!(store.dirty_diff_count(), 0);
        store.config.gaps.inner_logical_px = 20;
        assert!(store.is_dirty());
        let diff = store.diff_lines();
        assert!(
            diff.iter()
                .any(|l| l.text.contains("inner_logical_px = 12"))
        );
        assert!(
            diff.iter()
                .any(|l| l.text.contains("inner_logical_px = 20"))
        );
        store.revert();
        assert!(!store.is_dirty());
    }
}

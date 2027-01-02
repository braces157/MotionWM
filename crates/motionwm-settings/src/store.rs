//! Config persistence layer: comment-preserving `toml_edit` patching, validation,
//! diffing, external-change detection, atomic backup/replace writes, `ReloadChecked`
//! IPC reload, display inspection, and shell helper actions.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use motionwm::config::{ConfigCheckReport, MotionConfig};
use motionwm::ipc::{
    DEFAULT_IPC_PIPE, IpcRequest, TraySignalOutcome, send_request, signal_tray_reload,
};
use motionwm::rules::{WindowRule, WindowRuleAction};
use sha2::{Digest, Sha256};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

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
struct CachedImportEntry {
    pattern: String,
    optional: bool,
    raw_table: toml::Table,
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
    cached_imports: Vec<CachedImportEntry>,
    reset_pending: bool,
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

fn to_edit_doc(cfg: &MotionConfig) -> Result<DocumentMut, String> {
    // Use `toml::to_string_pretty` rather than `toml_edit::ser::to_document` so
    // nested structs become standard `[section]` tables instead of inline tables.
    serialize_config(cfg)?
        .parse()
        .map_err(|e| format!("failed to parse serialized config: {e}"))
}

#[derive(Copy, Clone)]
enum ImportGuard<'a> {
    /// Exact merged TOML table of all still-active imports (cached at load/save time).
    Known(&'a toml::Table),
    /// Inside a concatenated record (`[[rules]]`, etc.) where keys are never merged across imports.
    None,
}

impl<'a> ImportGuard<'a> {
    fn subtable(self, key: &str) -> Self {
        match self {
            Self::Known(tbl) => tbl
                .get(key)
                .and_then(toml::Value::as_table)
                .map(Self::Known)
                .unwrap_or(Self::None),
            Self::None => Self::None,
        }
    }

    fn key_is_imported(self, key: &str) -> bool {
        match self {
            Self::Known(tbl) => tbl.contains_key(key),
            Self::None => false,
        }
    }

    fn imported_aot(self, key: &str) -> Option<ArrayOfTables> {
        match self {
            Self::Known(tbl) => normalized_aot_from_raw(tbl, key),
            Self::None => None,
        }
    }

    fn imported_string_list(self, key: &str) -> Option<Vec<String>> {
        let Self::Known(tbl) = self else {
            return None;
        };
        let arr = tbl.get(key)?.as_array()?;
        if arr.is_empty() || !arr.iter().all(toml::Value::is_str) {
            return None;
        }
        Some(
            arr.iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect(),
        )
    }
}

fn normalized_aot_from_raw(raw_table: &toml::Table, key: &str) -> Option<ArrayOfTables> {
    let val = raw_table.get(key)?;
    let mut single = toml::Table::new();
    single.insert(key.to_owned(), val.clone());
    if let Ok(cfg) = toml::Value::Table(single).try_into::<MotionConfig>()
        && let Ok(doc) = to_edit_doc(&cfg)
        && let Some(aot) = doc.get(key).and_then(Item::as_array_of_tables)
    {
        return Some(aot.clone());
    }
    let mut wrapper = toml::Table::new();
    wrapper.insert(key.to_owned(), val.clone());
    let doc: DocumentMut = toml::to_string(&wrapper).ok()?.parse().ok()?;
    doc.get(key).and_then(item_as_aot_owned)
}

/// Patches `raw_original` with only the keys that differ between `baseline` and `current`,
/// keeping untouched comments, inline comments, key order, and formatting intact.
#[cfg(test)]
pub fn patch_toml(
    raw_original: &str,
    baseline: &MotionConfig,
    current: &MotionConfig,
) -> Result<String, String> {
    let empty = toml::Table::new();
    patch_toml_with_guard(
        raw_original,
        baseline,
        current,
        ImportGuard::Known(&empty),
        true,
    )
}

fn patch_toml_with_guard(
    raw_original: &str,
    baseline: &MotionConfig,
    current: &MotionConfig,
    guard: ImportGuard<'_>,
    skip_removed_imports: bool,
) -> Result<String, String> {
    if baseline == current {
        return Ok(raw_original.to_owned());
    }
    let mut orig_doc: DocumentMut = raw_original
        .parse()
        .map_err(|e| format!("failed to parse original config for patching: {e}"))?;
    // Normalize the root file through `MotionConfig` so serde aliases (e.g.
    // `"columns"` vs `"equal_columns"`) match baseline provenance identically.
    let orig_norm_doc = toml::from_str::<MotionConfig>(raw_original)
        .ok()
        .and_then(|c| to_edit_doc(&c).ok());
    let base_doc = to_edit_doc(baseline)?;
    let cur_doc = to_edit_doc(current)?;
    let empty_norm = Table::new();
    let norm_tbl = orig_norm_doc
        .as_ref()
        .map(DocumentMut::as_table)
        .unwrap_or(&empty_norm);
    patch_table(
        orig_doc.as_table_mut(),
        norm_tbl,
        base_doc.as_table(),
        cur_doc.as_table(),
        guard,
        skip_removed_imports,
    )?;
    Ok(orig_doc.to_string())
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x.value() == y.value(),
        (Value::Integer(x), Value::Integer(y)) => x.value() == y.value(),
        (Value::Float(x), Value::Float(y)) => x.value().to_bits() == y.value().to_bits(),
        (Value::Boolean(x), Value::Boolean(y)) => x.value() == y.value(),
        (Value::Datetime(x), Value::Datetime(y)) => x.value() == y.value(),
        (Value::Array(x), Value::Array(y)) => arrays_equal(x, y),
        (Value::InlineTable(x), Value::InlineTable(y)) => inline_tables_equal(x, y),
        _ => false,
    }
}

fn arrays_equal(a: &Array, b: &Array) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| values_equal(x, y))
}

fn inline_tables_equal(a: &InlineTable, b: &InlineTable) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, v)| b.get(k).is_some_and(|bv| values_equal(v, bv)))
}

fn tables_equal(a: &Table, b: &Table) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, v)| b.get(k).is_some_and(|bv| items_equal(v, bv)))
}

fn items_equal(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::None, Item::None) => true,
        (Item::Value(x), Item::Value(y)) => values_equal(x, y),
        (Item::Table(x), Item::Table(y)) => tables_equal(x, y),
        (Item::ArrayOfTables(x), Item::ArrayOfTables(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(tx, ty)| tables_equal(tx, ty))
        }
        (Item::Value(Value::InlineTable(x)), Item::Table(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, v)| {
                    y.get(k)
                        .and_then(Item::as_value)
                        .is_some_and(|yv| values_equal(v, yv))
                })
        }
        (Item::Table(x), Item::Value(Value::InlineTable(y))) => {
            x.len() == y.len()
                && y.iter().all(|(k, v)| {
                    x.get(k)
                        .and_then(Item::as_value)
                        .is_some_and(|xv| values_equal(xv, v))
                })
        }
        _ => false,
    }
}

fn patch_value_in_place(orig: &mut Value, next: &Value) {
    let decor = orig.decor().clone();
    let mut replacement = next.clone();
    *replacement.decor_mut() = decor;
    *orig = replacement;
}

fn inline_array_to_aot(arr: &Array) -> Option<ArrayOfTables> {
    if arr.is_empty() {
        return Some(ArrayOfTables::new());
    }
    let mut aot = ArrayOfTables::new();
    for val in arr.iter() {
        let it = val.as_inline_table()?;
        let mut tbl = Table::new();
        for (k, v) in it.iter() {
            tbl.insert(k, Item::Value(v.clone()));
        }
        aot.push(tbl);
    }
    Some(aot)
}

fn item_as_aot_owned(item: &Item) -> Option<ArrayOfTables> {
    if let Some(aot) = item.as_array_of_tables() {
        return Some(aot.clone());
    }
    item.as_value()
        .and_then(Value::as_array)
        .and_then(inline_array_to_aot)
}

fn set_table_position_recursive(tbl: &mut Table, pos: usize) {
    tbl.set_position(pos);
    for (_, item) in tbl.iter_mut() {
        match item {
            Item::Table(sub) => set_table_position_recursive(sub, pos),
            Item::ArrayOfTables(arr) => {
                for sub in arr.iter_mut() {
                    set_table_position_recursive(sub, pos);
                }
            }
            _ => {}
        }
    }
}

fn patch_array_of_tables(
    key: &str,
    orig_arr: &mut ArrayOfTables,
    orig_norm_arr: Option<&ArrayOfTables>,
    base_arr: &ArrayOfTables,
    cur_arr: &ArrayOfTables,
    guard: ImportGuard<'_>,
    skip_removed_imports: bool,
) -> Result<(), String> {
    let entry_name = |t: &Table| -> Option<String> {
        t.get("name")
            .and_then(Item::as_value)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let build_unique_map = |arr: &ArrayOfTables| -> std::collections::HashMap<String, usize> {
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut idx_map = std::collections::HashMap::new();
        for (i, t) in arr.iter().enumerate() {
            if let Some(n) = entry_name(t) {
                *counts.entry(n.clone()).or_insert(0) += 1;
                idx_map.insert(n, i);
            }
        }
        idx_map.retain(|k, _| counts.get(k).copied() == Some(1));
        idx_map
    };

    // Match provenance using normalized root tables when available so serde aliases
    // (like `mode = "columns"` vs `"equal_columns"`) are recognized as root-owned.
    // Scan `base_arr` from the back for unnamed entries because MotionWM appends root
    // entries after imported entries.
    let prov_arr = orig_norm_arr.unwrap_or(orig_arr);
    let orig_by_name = build_unique_map(prov_arr);
    let base_by_name = build_unique_map(base_arr);
    let mut base_is_root = vec![false; base_arr.len()];
    for i in (0..prov_arr.len()).rev() {
        let Some(orig_tbl) = prov_arr.get(i) else {
            continue;
        };
        if let Some(name) = entry_name(orig_tbl)
            && orig_by_name.contains_key(&name)
            && let Some(&bi) = base_by_name.get(&name)
        {
            base_is_root[bi] = true;
            continue;
        }
        if let Some(bi) = (0..base_arr.len()).rev().find(|&j| {
            !base_is_root[j] && base_arr.get(j).is_some_and(|bt| tables_equal(orig_tbl, bt))
        }) {
            base_is_root[bi] = true;
        }
    }

    // Partition non-root baseline entries into still-active imports vs removed imports.
    let mut base_still_imported = vec![false; base_arr.len()];
    if let Some(still_arr) = guard.imported_aot(key) {
        let still_by_name = build_unique_map(&still_arr);
        for still_tbl in still_arr.iter() {
            if let Some(name) = entry_name(still_tbl)
                && still_by_name.contains_key(&name)
                && let Some(&bi) = base_by_name.get(&name)
                && !base_is_root[bi]
                && !base_still_imported[bi]
            {
                base_still_imported[bi] = true;
                continue;
            }
            if let Some(bi) = base_arr.iter().enumerate().find_map(|(j, bt)| {
                (!base_is_root[j] && !base_still_imported[j] && tables_equal(still_tbl, bt))
                    .then_some(j)
            }) {
                base_still_imported[bi] = true;
            }
        }
    }

    let allow_skip_removed = matches!(guard, ImportGuard::Known(_)) && skip_removed_imports;

    let mut orig_used = vec![false; orig_arr.len()];
    let mut base_used = vec![false; base_arr.len()];
    let mut next = ArrayOfTables::new();
    let mut saw_root_record = false;

    for (idx, cur_tbl) in cur_arr.iter().enumerate() {
        if let Some(name) = entry_name(cur_tbl) {
            if let (Some(&oi), Some(&bi)) = (orig_by_name.get(&name), base_by_name.get(&name))
                && let (Some(orig_tbl), Some(base_tbl)) = (orig_arr.get(oi), base_arr.get(bi))
            {
                orig_used[oi] = true;
                base_used[bi] = true;
                saw_root_record = true;
                if tables_equal(base_tbl, cur_tbl) {
                    next.push(orig_tbl.clone());
                } else {
                    let mut patched = orig_tbl.clone();
                    let norm_sub = orig_norm_arr.and_then(|a| a.get(oi));
                    // Individual records are concatenated (never key-merged) across imports,
                    // so omitted serde defaults inside a root record are safe to remove.
                    patch_table(
                        &mut patched,
                        norm_sub.unwrap_or(orig_tbl),
                        base_tbl,
                        cur_tbl,
                        ImportGuard::None,
                        false,
                    )?;
                    next.push(patched);
                }
                continue;
            } else if let Some(&bi) = base_by_name.get(&name)
                && base_still_imported[bi]
            {
                base_used[bi] = true;
                if saw_root_record {
                    return Err(format!(
                        "Cannot move a root entry before imported '{name}' in [[{key}]]. Reorder it inside the imported file instead."
                    ));
                }
                if base_arr.get(bi).is_some_and(|bt| tables_equal(bt, cur_tbl)) {
                    continue;
                }
                return Err(format!(
                    "'{name}' in [[{key}]] is defined in an imported config file. Edit it in that file instead."
                ));
            } else if allow_skip_removed
                && let Some(&bi) = base_by_name.get(&name)
                && !base_is_root[bi]
                && !base_still_imported[bi]
                && base_arr.get(bi).is_some_and(|bt| tables_equal(bt, cur_tbl))
            {
                base_used[bi] = true;
                continue;
            } else if base_by_name.contains_key(&name) {
                saw_root_record = true;
                next.push(cur_tbl.clone());
                continue;
            }
            // Fall through to value-based matching if duplicate names existed.
        }

        // Unnamed tables (e.g. `[[tag_rules]]`, `[[auto_layouts]]`) and duplicate-named fallback.
        if orig_arr.len() == base_arr.len()
            && idx < orig_arr.len()
            && let (Some(orig_tbl), Some(base_tbl)) = (orig_arr.get(idx), base_arr.get(idx))
        {
            orig_used[idx] = true;
            base_used[idx] = true;
            saw_root_record = true;
            if tables_equal(base_tbl, cur_tbl) {
                next.push(orig_tbl.clone());
            } else {
                let mut patched = orig_tbl.clone();
                let norm_sub = orig_norm_arr.and_then(|a| a.get(idx));
                patch_table(
                    &mut patched,
                    norm_sub.unwrap_or(orig_tbl),
                    base_tbl,
                    cur_tbl,
                    ImportGuard::None,
                    false,
                )?;
                next.push(patched);
            }
        } else if let Some(oi) = prov_arr
            .iter()
            .enumerate()
            .find_map(|(i, ot)| (!orig_used[i] && tables_equal(ot, cur_tbl)).then_some(i))
        {
            orig_used[oi] = true;
            saw_root_record = true;
            if let Some(bi) = base_arr
                .iter()
                .enumerate()
                .find_map(|(j, bt)| {
                    (base_is_root[j] && !base_used[j] && tables_equal(bt, cur_tbl)).then_some(j)
                })
                .or_else(|| {
                    base_arr.iter().enumerate().find_map(|(j, bt)| {
                        (!base_used[j] && tables_equal(bt, cur_tbl)).then_some(j)
                    })
                })
            {
                base_used[bi] = true;
            }
            next.push(orig_arr.get(oi).unwrap().clone());
        } else if let Some(bi) = base_arr.iter().enumerate().find_map(|(j, bt)| {
            (base_still_imported[j] && !base_used[j] && tables_equal(bt, cur_tbl)).then_some(j)
        }) {
            base_used[bi] = true;
            if saw_root_record {
                return Err(format!(
                    "Cannot move a root entry before an imported entry in [[{key}]]. Reorder it inside the imported file instead."
                ));
            }
            continue;
        } else if allow_skip_removed
            && let Some(bi) = base_arr.iter().enumerate().find_map(|(j, bt)| {
                (!base_is_root[j]
                    && !base_still_imported[j]
                    && !base_used[j]
                    && tables_equal(bt, cur_tbl))
                .then_some(j)
            })
        {
            base_used[bi] = true;
            continue;
        } else {
            saw_root_record = true;
            next.push(cur_tbl.clone());
        }
    }

    // Refuse silently dropping or overwriting records supplied by still-active imports.
    for (j, base_tbl) in base_arr.iter().enumerate() {
        if base_still_imported[j] && !base_used[j] {
            if let Some(name) = entry_name(base_tbl) {
                return Err(format!(
                    "'{name}' in [[{key}]] is defined in an imported config file. Remove or edit it in that file instead."
                ));
            }
            return Err(format!(
                "An entry in [[{key}]] is defined in an imported config file. Edit or remove it in that file instead."
            ));
        }
    }

    // Reset document positions to a shared anchor so `toml_edit` renders `next` in
    // its new logical order instead of snapping back to cloned source positions.
    let shared_pos = orig_arr
        .iter()
        .filter_map(Table::position)
        .min()
        .unwrap_or(0);
    for tbl in next.iter_mut() {
        set_table_position_recursive(tbl, shared_pos);
    }

    *orig_arr = next;
    Ok(())
}

fn patch_inline_table(
    orig: &mut InlineTable,
    base: &Table,
    cur: &Table,
    guard: ImportGuard<'_>,
) -> Result<(), String> {
    let to_remove: Vec<String> = base
        .iter()
        .filter(|(k, _)| cur.get(k).is_none())
        .map(|(k, _)| k.to_owned())
        .collect();
    for key in to_remove {
        if guard.key_is_imported(&key) {
            return Err(format!(
                "'{key}' is set in an imported config file. Remove or clear it in that file instead."
            ));
        }
        orig.remove(&key);
    }
    for (key, cur_item) in cur.iter() {
        let base_item = base.get(key);
        if base_item.is_some_and(|bi| items_equal(bi, cur_item)) {
            continue;
        }
        if let (Some(orig_sub), Some(base_sub), Some(cur_sub)) = (
            orig.get_mut(key).and_then(Value::as_inline_table_mut),
            base_item.and_then(Item::as_table),
            cur_item.as_table(),
        ) {
            patch_inline_table(orig_sub, base_sub, cur_sub, guard.subtable(key))?;
            continue;
        }
        if orig.get(key).is_none()
            && let Some(cur_sub) = cur_item.as_table()
        {
            let empty_base = Table::new();
            let mut sub = InlineTable::new();
            patch_inline_table(
                &mut sub,
                base_item.and_then(Item::as_table).unwrap_or(&empty_base),
                cur_sub,
                guard.subtable(key),
            )?;
            if !sub.is_empty() {
                orig.insert(key, Value::InlineTable(sub));
            }
            continue;
        }
        if let Some(cur_val) = cur_item.as_value() {
            if let Some(orig_val) = orig.get_mut(key) {
                patch_value_in_place(orig_val, cur_val);
            } else {
                orig.insert(key, cur_val.clone());
            }
        }
    }
    Ok(())
}

fn patch_table(
    orig: &mut Table,
    orig_norm: &Table,
    base: &Table,
    cur: &Table,
    guard: ImportGuard<'_>,
    skip_removed_imports: bool,
) -> Result<(), String> {
    let to_remove: Vec<String> = base
        .iter()
        .filter(|(k, _)| cur.get(k).is_none())
        .map(|(k, _)| k.to_owned())
        .collect();
    for key in to_remove {
        if guard.key_is_imported(&key) {
            return Err(format!(
                "'{key}' is set in an imported config file. Remove or clear it in that file instead."
            ));
        }
        orig.remove(&key);
    }

    for (key, cur_item) in cur.iter() {
        let base_item = base.get(key);
        if base_item.is_some_and(|bi| items_equal(bi, cur_item)) {
            continue;
        }

        if let (Some(orig_tbl), Some(base_tbl), Some(cur_tbl)) = (
            orig.get_mut(key).and_then(Item::as_table_mut),
            base_item.and_then(Item::as_table),
            cur_item.as_table(),
        ) {
            let norm_sub = orig_norm.get(key).and_then(Item::as_table);
            patch_table(
                orig_tbl,
                norm_sub.unwrap_or(&Table::new()),
                base_tbl,
                cur_tbl,
                guard.subtable(key),
                skip_removed_imports,
            )?;
            continue;
        }

        if let (Some(orig_itbl), Some(base_tbl), Some(cur_tbl)) = (
            orig.get_mut(key)
                .and_then(Item::as_value_mut)
                .and_then(Value::as_inline_table_mut),
            base_item.and_then(Item::as_table),
            cur_item.as_table(),
        ) {
            patch_inline_table(orig_itbl, base_tbl, cur_tbl, guard.subtable(key))?;
            continue;
        }

        // `exec_once` concatenates non-empty imported string arrays before root entries,
        // while an explicit `exec_once = []` clears inherited entries (matching `config_imports.rs`).
        if key == "exec_once"
            && let Some(imported) = guard.imported_string_list(key)
            && let Some(cur_arr) = cur_item.as_value().and_then(Value::as_array)
        {
            let cur_list: Vec<String> = cur_arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let orig_clears_imports = orig
                .get(key)
                .and_then(Item::as_value)
                .and_then(Value::as_array)
                .is_some_and(Array::is_empty);
            if cur_list.is_empty() {
                let empty_val = Value::Array(Array::new());
                if let Some(orig_val) = orig.get_mut(key).and_then(Item::as_value_mut) {
                    patch_value_in_place(orig_val, &empty_val);
                } else {
                    orig.insert(key, Item::Value(empty_val));
                }
                continue;
            }
            let write_entries: &[String] = if cur_list.starts_with(&imported) {
                &cur_list[imported.len()..]
            } else if orig_clears_imports {
                &cur_list
            } else {
                return Err(
                    "Entries in 'exec_once' from an imported config file must be edited or removed in that file (or clear all entries to override with exec_once = []).".to_owned(),
                );
            };
            if write_entries.is_empty() {
                orig.remove(key);
            } else {
                let mut next_arr = Array::new();
                for entry in write_entries {
                    next_arr.push(entry.as_str());
                }
                let next_val = Value::Array(next_arr);
                if let Some(orig_val) = orig.get_mut(key).and_then(Item::as_value_mut) {
                    patch_value_in_place(orig_val, &next_val);
                } else {
                    orig.insert(key, Item::Value(next_val));
                }
            }
            continue;
        }

        // Handle both standard `[[array]]` and inline `array = [{ ... }]` record arrays
        // (including clearing an entire array to `[]`).
        if let Some(base_arr) = base_item.and_then(Item::as_array_of_tables) {
            let cur_aot_opt = cur_item.as_array_of_tables().cloned().or_else(|| {
                cur_item
                    .as_value()
                    .and_then(Value::as_array)
                    .filter(|a| a.is_empty())
                    .map(|_| ArrayOfTables::new())
            });
            if let Some(cur_aot) = cur_aot_opt {
                let norm_arr = orig_norm.get(key).and_then(Item::as_array_of_tables);
                if let Some(orig_arr) = orig.get_mut(key).and_then(Item::as_array_of_tables_mut) {
                    patch_array_of_tables(
                        key,
                        orig_arr,
                        norm_arr,
                        base_arr,
                        &cur_aot,
                        guard,
                        skip_removed_imports,
                    )?;
                } else if let Some(mut orig_aot) = orig.get(key).and_then(item_as_aot_owned) {
                    patch_array_of_tables(
                        key,
                        &mut orig_aot,
                        norm_arr,
                        base_arr,
                        &cur_aot,
                        guard,
                        skip_removed_imports,
                    )?;
                    if orig_aot.is_empty() {
                        orig.remove(key);
                    } else {
                        orig.insert(key, Item::ArrayOfTables(orig_aot));
                    }
                } else {
                    let mut empty = ArrayOfTables::new();
                    patch_array_of_tables(
                        key,
                        &mut empty,
                        norm_arr,
                        base_arr,
                        &cur_aot,
                        guard,
                        skip_removed_imports,
                    )?;
                    if !empty.is_empty() {
                        orig.insert(key, Item::ArrayOfTables(empty));
                    }
                }
                continue;
            }
        }

        // When the root file omits a section (e.g. values come from `imports`),
        // create an empty table and write only changed keys so defaults never
        // override imported settings.
        if orig.get(key).is_none()
            && let (Some(base_tbl), Some(cur_tbl)) =
                (base_item.and_then(Item::as_table), cur_item.as_table())
        {
            let mut empty = Table::new();
            let empty_norm = Table::new();
            patch_table(
                &mut empty,
                &empty_norm,
                base_tbl,
                cur_tbl,
                guard.subtable(key),
                skip_removed_imports,
            )?;
            if !empty.is_empty() {
                orig.insert(key, Item::Table(empty));
            }
            continue;
        }

        if let (Some(orig_val), Some(cur_val)) = (
            orig.get_mut(key).and_then(Item::as_value_mut),
            cur_item.as_value(),
        ) {
            patch_value_in_place(orig_val, cur_val);
            continue;
        }

        if let (Some(Item::Table(orig_tbl)), Item::Table(cur_tbl)) = (orig.get(key), cur_item) {
            let mut replacement = cur_tbl.clone();
            *replacement.decor_mut() = orig_tbl.decor().clone();
            orig.insert(key, Item::Table(replacement));
            continue;
        }

        orig.insert(key, cur_item.clone());
    }
    Ok(())
}

const MAX_IMPORT_DEPTH: usize = 8;

fn canonical_or_absolute(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path)
        .ok()
        .or_else(|| std::path::absolute(path).ok())
}

fn is_glob_pattern(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?')
}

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

fn expand_import_glob(base_dir: &Path, pattern: &str) -> Vec<PathBuf> {
    use std::path::Component;
    if pattern.contains("**") {
        return Vec::new();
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
                            if glob_match(&seg_str, &name.to_string_lossy()) {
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
    candidates
}

fn is_toml_table_array(arr: &[toml::Value]) -> bool {
    !arr.is_empty() && arr.iter().all(toml::Value::is_table)
}

fn is_toml_string_array(arr: &[toml::Value]) -> bool {
    !arr.is_empty() && arr.iter().all(toml::Value::is_str)
}

fn merge_toml_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base_tbl)), toml::Value::Table(overlay_tbl)) => {
                merge_toml_tables(base_tbl, overlay_tbl);
            }
            (Some(toml::Value::Array(base_arr)), toml::Value::Array(overlay_arr))
                if is_toml_table_array(base_arr) && is_toml_table_array(&overlay_arr) =>
            {
                base_arr.extend(overlay_arr);
            }
            (Some(toml::Value::Array(base_arr)), toml::Value::Array(overlay_arr))
                if key == "exec_once"
                    && is_toml_string_array(base_arr)
                    && is_toml_string_array(&overlay_arr) =>
            {
                base_arr.extend(overlay_arr);
            }
            (_, other) => {
                base.insert(key, other);
            }
        }
    }
}

fn extract_import_list(table: &toml::Table, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(toml::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_import_pattern(
    base_dir: &Path,
    owner_canonical: &Path,
    pattern: &str,
    depth: usize,
    active_stack: &mut Vec<PathBuf>,
) -> toml::Table {
    let mut merged = toml::Table::new();
    if depth > MAX_IMPORT_DEPTH {
        return merged;
    }
    let files: Vec<PathBuf> = if is_glob_pattern(pattern) {
        expand_import_glob(base_dir, pattern)
            .into_iter()
            .filter(|child| {
                canonical_or_absolute(child).is_none_or(|canon| canon != owner_canonical)
            })
            .collect()
    } else {
        let pat_path = Path::new(pattern);
        let child = if pat_path.is_absolute() {
            pat_path.to_path_buf()
        } else {
            base_dir.join(pat_path)
        };
        if child.is_file() {
            vec![child]
        } else {
            Vec::new()
        }
    };

    for child in files {
        let Some(child_table) = resolve_import_file(&child, depth, active_stack) else {
            continue;
        };
        merge_toml_tables(&mut merged, child_table);
    }
    merged
}

fn resolve_import_file(
    path: &Path,
    depth: usize,
    active_stack: &mut Vec<PathBuf>,
) -> Option<toml::Table> {
    if depth > MAX_IMPORT_DEPTH {
        return None;
    }
    let canonical = canonical_or_absolute(path)?;
    if active_stack.iter().any(|p| p == &canonical) {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let mut own_table: toml::Table = toml::from_str(&raw).ok()?;
    let imports = extract_import_list(&own_table, "imports");
    let optional_imports = extract_import_list(&own_table, "optional_imports");
    own_table.remove("imports");
    own_table.remove("optional_imports");

    active_stack.push(canonical.clone());
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut merged = toml::Table::new();
    for pattern in imports.iter().chain(optional_imports.iter()) {
        let sub = resolve_import_pattern(base_dir, &canonical, pattern, depth + 1, active_stack);
        merge_toml_tables(&mut merged, sub);
    }
    active_stack.pop();
    merge_toml_tables(&mut merged, own_table);
    Some(merged)
}

fn normalize_import_pattern(pattern: &str) -> String {
    let mut s = pattern.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn load_cached_imports(
    root_path: &Path,
    imports: &[String],
    optional_imports: &[String],
) -> Vec<CachedImportEntry> {
    if imports.is_empty() && optional_imports.is_empty() {
        return Vec::new();
    }
    let resolved_root = if root_path.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        Path::new(".").join(root_path)
    } else {
        root_path.to_path_buf()
    };
    let owner_canonical = canonical_or_absolute(&resolved_root).unwrap_or(resolved_root.clone());
    let base_dir = resolved_root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut entries = Vec::with_capacity(imports.len() + optional_imports.len());
    for (pattern, optional) in imports
        .iter()
        .map(|p| (p, false))
        .chain(optional_imports.iter().map(|p| (p, true)))
    {
        let mut stack = vec![owner_canonical.clone()];
        let raw_table = resolve_import_pattern(base_dir, &owner_canonical, pattern, 1, &mut stack);
        entries.push(CachedImportEntry {
            pattern: pattern.clone(),
            optional,
            raw_table,
        });
    }
    entries
}

fn backup_path_for(path: &Path) -> PathBuf {
    let mut bak = path.as_os_str().to_os_string();
    bak.push(".bak");
    PathBuf::from(bak)
}

impl ConfigStore {
    pub fn load(path: PathBuf) -> Self {
        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(raw) => match toml::from_str::<MotionConfig>(&raw) {
                    Ok(root_cfg) => {
                        // Resolve imports when present so the UI displays real active values
                        // and caches per-import ownership once at load time (zero render-time I/O).
                        let (cfg, cached_imports) = if !root_cfg.imports.is_empty()
                            || !root_cfg.optional_imports.is_empty()
                        {
                            let root_path =
                                if path.parent().is_none_or(|p| p.as_os_str().is_empty()) {
                                    Path::new(".").join(&path)
                                } else {
                                    path.clone()
                                };
                            match MotionConfig::check_file_with_root(&path, &root_path) {
                                Ok(r) => {
                                    let entries = load_cached_imports(
                                        &root_path,
                                        &root_cfg.imports,
                                        &root_cfg.optional_imports,
                                    );
                                    ((*r.config).clone(), entries)
                                }
                                Err(_) => (root_cfg, Vec::new()),
                            }
                        } else {
                            (root_cfg, Vec::new())
                        };
                        Self {
                            path,
                            existed_on_disk: true,
                            parse_error: None,
                            baseline_toml: raw.clone(),
                            raw_original: raw,
                            baseline: cfg.clone(),
                            config: cfg,
                            cached_imports,
                            reset_pending: false,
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
                            cached_imports: Vec::new(),
                            reset_pending: false,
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
                        cached_imports: Vec::new(),
                        reset_pending: false,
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
                cached_imports: Vec::new(),
                reset_pending: false,
            }
        }
    }

    /// Re-reads the active file from disk, replacing in-memory baseline and edits.
    pub fn reload_from_disk(&mut self) {
        *self = Self::load(self.path.clone());
    }

    fn active_imported_table(&self) -> toml::Table {
        let mut active_req: Vec<String> = self
            .config
            .imports
            .iter()
            .map(|s| normalize_import_pattern(s))
            .collect();
        let mut active_opt: Vec<String> = self
            .config
            .optional_imports
            .iter()
            .map(|s| normalize_import_pattern(s))
            .collect();
        let mut merged = toml::Table::new();
        for entry in &self.cached_imports {
            let key = normalize_import_pattern(&entry.pattern);
            let (primary, secondary) = if entry.optional {
                (&mut active_opt, &mut active_req)
            } else {
                (&mut active_req, &mut active_opt)
            };
            let keep = if let Some(pos) = primary.iter().position(|p| p == &key) {
                primary.remove(pos);
                true
            } else if let Some(pos) = secondary.iter().position(|p| p == &key) {
                secondary.remove(pos);
                true
            } else {
                false
            };
            if keep {
                merge_toml_tables(&mut merged, entry.raw_table.clone());
            }
        }
        merged
    }

    pub fn current_toml(&self) -> Result<String, String> {
        if self.existed_on_disk && self.parse_error.is_none() {
            // Pure in-memory patch using cached per-import ownership (zero render-time disk I/O).
            let still_imported = self.active_imported_table();
            return patch_toml_with_guard(
                &self.raw_original,
                &self.baseline,
                &self.config,
                ImportGuard::Known(&still_imported),
                !self.reset_pending,
            );
        }
        serialize_config(&self.config)
    }

    pub fn has_imports(&self) -> bool {
        !self.config.imports.is_empty() || !self.config.optional_imports.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.config != self.baseline
    }

    #[cfg(test)]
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
            || a.layout.default_nmaster != b.layout.default_nmaster
            || a.layout.default_mfact != b.layout.default_mfact
            || a.layout.new_is_master != b.layout.new_is_master
            || a.layout.swallow_enabled != b.layout.swallow_enabled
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
        let surfaces = a.appearance != b.appearance
            || a.overview != b.overview
            || a.bar_compat != b.bar_compat;
        let input = a.input != b.input
            || a.switcher != b.switcher
            || a.gestures != b.gestures
            || a.exec_once != b.exec_once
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
        self.reset_pending = false;
    }

    pub fn reset_to_defaults(&mut self) {
        self.config = starter_config();
        self.reset_pending = true;
    }

    /// Validates the current configuration (expanding sibling `imports` when present).
    pub fn validate(&self) -> Result<ConfigCheckReport, String> {
        self.validate_with_temp_base(&env::temp_dir())
    }

    fn validate_with_temp_base(&self, temp_base: &Path) -> Result<ConfigCheckReport, String> {
        let text = self.current_toml()?;
        if self.has_imports() {
            // Put the temp file inside a dedicated subdirectory so even if `temp_base`
            // equals the config directory, `imports = ["*"]` never pulls it in.
            static CHECK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = CHECK_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let check_dir = temp_base.join(format!(
                "motionwm-settings-check-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&check_dir)
                .map_err(|e| format!("failed to create temp check dir: {e}"))?;
            let tmp = check_dir.join("check.toml");
            if let Err(e) = fs::write(&tmp, &text) {
                let _ = fs::remove_dir_all(&check_dir);
                return Err(format!("failed to write temp check file: {e}"));
            }
            let root = if self.path.parent().is_none_or(|p| p.as_os_str().is_empty()) {
                Path::new(".").join(&self.path)
            } else {
                self.path.clone()
            };
            let result = MotionConfig::check_file_with_root(&tmp, &root);
            let _ = fs::remove_dir_all(&check_dir);
            return result.map_err(|e| e.to_string());
        }
        // In-memory validation when there are no external imports.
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

    /// Validates, checks parse-error and external-change guards, atomically backs up
    /// `config.toml` -> `config.toml.bak`, and atomically writes `config.toml`.
    /// Returns `(path, sha256, warning_suffix)` so callers can run IPC reload off-thread.
    pub fn write_validated(&mut self) -> Result<(PathBuf, String, String), String> {
        if let Some(err) = &self.parse_error {
            return Err(format!(
                "Cannot save over an unparseable config.toml ({err}). Fix or move it externally, then reload."
            ));
        }
        let report = self.validate()?;
        let text = self.current_toml()?;
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|e| format!("could not create config folder: {e}"))?;

        let exists_now = self.path.exists();
        if !self.existed_on_disk && exists_now {
            return Err(
                "config.toml was created on disk after Settings opened. Reload it before saving."
                    .to_owned(),
            );
        }
        if self.existed_on_disk && !exists_now {
            return Err(
                "config.toml was deleted on disk after Settings opened. Reload it before saving."
                    .to_owned(),
            );
        }

        let tmp = parent.join(format!(".config.toml.gpui-{}.tmp", std::process::id()));
        fs::write(&tmp, &text).map_err(|e| format!("failed to write temp config: {e}"))?;

        if self.existed_on_disk && self.path.exists() {
            let disk_now = fs::read_to_string(&self.path).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!("could not read {} before saving: {e}", self.path.display())
            })?;
            if disk_now != self.raw_original {
                let _ = fs::remove_file(&tmp);
                return Err(
                    "config.toml changed on disk outside Settings. Reload it before saving."
                        .to_owned(),
                );
            }
            let bak = backup_path_for(&self.path);
            // `ReplaceFileW` atomically swaps the actual replaced file into `.bak`,
            // so even a racing external edit stays recoverable in `config.toml.bak`.
            if let Err(err) = replace_file_with_backup(&tmp, &self.path, &bak) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("failed to replace {}: {err}", self.path.display()));
            }
            if let Ok(actual_bak) = fs::read_to_string(&bak)
                && actual_bak != disk_now
            {
                return Err(
                    "config.toml changed on disk during save — the concurrent edit was preserved in config.toml.bak. Reload and merge it."
                        .to_owned(),
                );
            }
        } else if let Err(err) = replace_file_no_overwrite(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(
                    "config.toml was created on disk during save. Reload it before saving."
                        .to_owned(),
                );
            }
            return Err(format!("failed to replace {}: {err}", self.path.display()));
        }

        let sha256 = sha256_hex(text.as_bytes());
        let imports_changed = self.baseline.imports != self.config.imports
            || self.baseline.optional_imports != self.config.optional_imports;
        if imports_changed || self.config.exec_once != report.config.exec_once {
            self.baseline = (*report.config).clone();
            self.config = (*report.config).clone();
            self.cached_imports = load_cached_imports(
                &self.path,
                &self.config.imports,
                &self.config.optional_imports,
            );
        } else {
            self.baseline = self.config.clone();
        }
        self.baseline_toml = text.clone();
        self.raw_original = text;
        self.existed_on_disk = true;
        self.parse_error = None;
        self.reset_pending = false;

        let warn_suffix = if report.warnings.is_empty() {
            String::new()
        } else {
            format!(" ({} warning)", report.warnings.len())
        };
        Ok((self.path.clone(), sha256, warn_suffix))
    }

    /// Saves atomically and immediately asks the live MotionWM session to reload.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn save_and_apply(&mut self) -> Result<String, String> {
        let (path, sha256, warn_suffix) = self.write_validated()?;
        Ok(send_reload_ipc(path, sha256, &warn_suffix))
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
        let m = old_lines.len();
        let n = new_lines.len();

        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if old_lines[i] == new_lines[j] {
                    1 + dp[i + 1][j + 1]
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }

        let mut full = Vec::new();
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_lines[i] == new_lines[j] {
                full.push(DiffLine {
                    kind: DiffKind::Context,
                    text: old_lines[i].to_owned(),
                    old_no: Some(i + 1),
                    new_no: Some(j + 1),
                });
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                full.push(DiffLine {
                    kind: DiffKind::Removed,
                    text: old_lines[i].to_owned(),
                    old_no: Some(i + 1),
                    new_no: None,
                });
                i += 1;
            } else {
                full.push(DiffLine {
                    kind: DiffKind::Added,
                    text: new_lines[j].to_owned(),
                    old_no: None,
                    new_no: Some(j + 1),
                });
                j += 1;
            }
        }
        while i < m {
            full.push(DiffLine {
                kind: DiffKind::Removed,
                text: old_lines[i].to_owned(),
                old_no: Some(i + 1),
                new_no: None,
            });
            i += 1;
        }
        while j < n {
            full.push(DiffLine {
                kind: DiffKind::Added,
                text: new_lines[j].to_owned(),
                old_no: None,
                new_no: Some(j + 1),
            });
            j += 1;
        }

        // Keep only changed lines plus 2 lines of surrounding context.
        let mut keep = vec![false; full.len()];
        for (idx, line) in full.iter().enumerate() {
            if !matches!(line.kind, DiffKind::Context) {
                let lo = idx.saturating_sub(2);
                let hi = (idx + 2).min(full.len().saturating_sub(1));
                for k in &mut keep[lo..=hi] {
                    *k = true;
                }
            }
        }
        full.into_iter()
            .enumerate()
            .filter_map(|(idx, line)| keep[idx].then_some(line))
            .collect()
    }
}

const RELOAD_IPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Sends `ReloadChecked` to the running MotionWM pipe with a bounded wait,
/// distinguishing an absent pipe from timeouts and real I/O or permission errors.
pub fn send_reload_ipc(path: PathBuf, sha256: String, warn_suffix: &str) -> String {
    send_reload_ipc_with_timeout(
        DEFAULT_IPC_PIPE,
        path,
        sha256,
        warn_suffix,
        RELOAD_IPC_TIMEOUT,
    )
}

fn send_reload_ipc_with_timeout(
    pipe_name: &str,
    path: PathBuf,
    sha256: String,
    warn_suffix: &str,
    timeout: std::time::Duration,
) -> String {
    use std::sync::mpsc;
    let pipe = pipe_name.to_owned();
    let (htx, hrx) = mpsc::channel::<isize>();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
            use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
            let mut dup = HANDLE::default();
            let dup_ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    GetCurrentThread(),
                    GetCurrentProcess(),
                    &mut dup,
                    0,
                    false,
                    DUPLICATE_SAME_ACCESS,
                )
            }
            .is_ok();
            let _ = htx.send(if dup_ok { dup.0 as isize } else { 0 });
        }
        #[cfg(not(windows))]
        {
            let _ = htx.send(0);
        }
        let res = send_request(&pipe, &IpcRequest::ReloadChecked { path, sha256 });
        let _ = tx.send(res);
    });

    let dup_raw = hrx.recv_timeout(timeout).unwrap_or(0);
    let outcome = rx.recv_timeout(timeout);

    #[cfg(windows)]
    if dup_raw != 0 {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::IO::CancelSynchronousIo;
        let handle = HANDLE(dup_raw as *mut std::ffi::c_void);
        if matches!(outcome, Err(mpsc::RecvTimeoutError::Timeout)) {
            for _ in 0..5 {
                let _ = unsafe { CancelSynchronousIo(handle) };
                if rx
                    .recv_timeout(std::time::Duration::from_millis(20))
                    .is_ok()
                {
                    break;
                }
            }
        }
        let _ = unsafe { CloseHandle(handle) };
    }

    match outcome {
        Ok(Ok(resp)) if resp.ok => format!("Saved & applied live{warn_suffix}"),
        Ok(Ok(resp)) => format!("Saved to disk (reload note: {}){warn_suffix}", resp.message),
        Ok(Err(motionwm::ipc::IpcError::ConnectFailed(msg)))
            if msg.contains("cannot find the file")
                || msg.contains("os error 2")
                || msg.contains("No such file") =>
        {
            format!("Saved to disk (MotionWM not running){warn_suffix}")
        }
        Ok(Err(err)) => format!("Saved to disk (reload error: {err}){warn_suffix}"),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            format!(
                "Saved to disk (live reload timed out after {}s){warn_suffix}",
                timeout.as_secs().max(1)
            )
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            format!("Saved to disk (reload worker exited unexpectedly){warn_suffix}")
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn replace_file_with_backup(tmp: &Path, dest: &Path, bak: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
        use windows::core::PCWSTR;
        let dst: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
        let src: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
        let bkp: Vec<u16> = bak.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            ReplaceFileW(
                PCWSTR(dst.as_ptr()),
                PCWSTR(src.as_ptr()),
                PCWSTR(bkp.as_ptr()),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        }
        .map_err(|e| std::io::Error::other(e.to_string()))
    }
    #[cfg(not(windows))]
    {
        fs::copy(dest, bak)?;
        fs::rename(tmp, dest)
    }
}

fn replace_file_no_overwrite(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
        use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        use windows::core::PCWSTR;
        let src: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            MoveFileExW(
                PCWSTR(src.as_ptr()),
                PCWSTR(dst.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| {
            let code = e.code();
            if code == ERROR_ALREADY_EXISTS.to_hresult() || code == ERROR_FILE_EXISTS.to_hresult() {
                std::io::Error::new(std::io::ErrorKind::AlreadyExists, e.to_string())
            } else {
                std::io::Error::other(e.to_string())
            }
        })
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(tmp, dest)?;
        let _ = fs::remove_file(tmp);
        Ok(())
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
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "motionwm-settings-test-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn shortcuts_txt_loads_all_entries() {
        let entries = crate::shortcuts_data::default_shortcuts();
        assert_eq!(entries.len(), 105, "expected all 105 verbatim entries");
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
            cached_imports: Vec::new(),
            reset_pending: false,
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

    #[test]
    fn patch_preserves_comments_inline_comments_and_key_order() {
        let raw = "\
# My personal MotionWM config
[gaps]
outer_logical_px = 16 # keep outer comment
inner_logical_px = 12 # keep inner comment

[appearance]
# Lavender accent
focused_border_hex = \"#ceb8f8\"
backdrop = \"mica\"
";
        let dir = temp_dir("comments");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        assert_eq!(store.parse_error, None);
        assert_eq!(store.current_toml().unwrap(), raw);

        store.config.gaps.inner_logical_px = 20;
        store.config.appearance.backdrop = motionwm::config::BackdropStyle::Acrylic;
        let patched = store.current_toml().unwrap();

        assert!(
            patched.starts_with("# My personal MotionWM config\n"),
            "patched was:\n{patched}"
        );
        assert!(
            patched.contains("outer_logical_px = 16 # keep outer comment"),
            "patched:\n{patched}"
        );
        assert!(
            patched.contains("inner_logical_px = 20 # keep inner comment"),
            "patched:\n{patched}"
        );
        assert!(patched.contains("# Lavender accent"), "patched:\n{patched}");
        assert!(
            patched.contains("focused_border_hex = \"#ceb8f8\""),
            "patched:\n{patched}"
        );
        assert!(
            patched.contains("backdrop = \"acrylic\""),
            "patched:\n{patched}"
        );
        assert!(
            patched.find("outer_logical_px").unwrap() < patched.find("inner_logical_px").unwrap(),
            "existing key order must be preserved"
        );
        // Only the two edited lines appear as removed/added in diff.
        let changed: Vec<DiffLine> = store
            .diff_lines()
            .into_iter()
            .filter(|l| !matches!(l.kind, DiffKind::Context))
            .collect();
        assert_eq!(changed.len(), 4);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_creates_bak_and_detects_external_change() {
        let dir = temp_dir("bak-ext");
        let path = dir.join("config.toml");
        let original = "# keep me\n[gaps]\ninner_logical_px = 12\n";
        fs::write(&path, original).unwrap();

        let mut store = ConfigStore::load(path.clone());
        store.config.gaps.inner_logical_px = 24;
        let msg = store.save_and_apply().expect("save should succeed");
        assert!(msg.contains("Saved"), "got: {msg}");

        let bak = fs::read_to_string(dir.join("config.toml.bak")).expect("backup must exist");
        assert_eq!(bak, original);
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.contains("# keep me"), "written:\n{written}");
        assert!(
            written.contains("inner_logical_px = 24"),
            "written:\n{written}"
        );

        // External edit on disk must prevent silent overwrite.
        fs::write(&path, "# external edit\n[gaps]\ninner_logical_px = 8\n").unwrap();
        store.config.gaps.inner_logical_px = 30;
        let err = store.save_and_apply().expect_err("must detect drift");
        assert!(err.contains("changed on disk"), "got: {err}");

        // Reload picks up external change cleanly.
        store.reload_from_disk();
        assert_eq!(store.config.gaps.inner_logical_px, 8);
        assert!(store.raw_original.contains("# external edit"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_validate_against_sibling_file() {
        let dir = temp_dir("imports");
        let extra = dir.join("extra.toml");
        fs::write(&extra, "[gaps]\nouter_logical_px = 22\n").unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"extra.toml\"]\n[gaps]\ninner_logical_px = 10\n",
        )
        .unwrap();

        let store = ConfigStore::load(main);
        assert!(store.has_imports());
        let report = store.validate().expect("imports should resolve");
        assert_eq!(report.imported_files.len(), 1);
        assert_eq!(report.config.gaps.outer_logical_px, 22);
        assert_eq!(report.config.gaps.inner_logical_px, 10);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_error_preserves_raw_original() {
        let dir = temp_dir("parse-err");
        let path = dir.join("config.toml");
        let broken = "# broken\n[gaps\ninner_logical_px = ";
        fs::write(&path, broken).unwrap();

        let store = ConfigStore::load(path);
        assert!(store.existed_on_disk);
        assert!(store.parse_error.is_some());
        assert_eq!(store.raw_original, broken);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_binding_keeps_other_comments() {
        let raw = "# top comment\n[bindings]\n\"Win+H\" = \"focus --left\"\n\"Win+L\" = \"focus --right\" # right\n";
        let dir = temp_dir("bindings");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        store.config.bindings.remove("Win+H");
        let out = store.current_toml().unwrap();
        assert!(out.contains("# top comment"), "out:\n{out}");
        assert!(!out.contains("Win+H"), "out:\n{out}");
        assert!(
            out.contains("\"Win+L\" = \"focus --right\" # right"),
            "out:\n{out}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patching_real_config_example_keeps_comments_and_validates() {
        let raw = include_str!("../../../config.example.toml");
        let base: MotionConfig = toml::from_str(raw).expect("config.example.toml parses");
        let mut next = base.clone();
        next.gaps.inner_logical_px = base.gaps.inner_logical_px + 4;
        next.motion.open_ms = 210;

        let patched = patch_toml(raw, &base, &next).expect("patch config.example.toml");
        let parsed = MotionConfig::from_toml_str(&patched).expect("patched example validates");
        assert_eq!(parsed.gaps.inner_logical_px, base.gaps.inner_logical_px + 4);
        assert_eq!(parsed.motion.open_ms, 210);
        let orig_comments = raw
            .lines()
            .filter(|l| l.trim_start().starts_with('#'))
            .count();
        let new_comments = patched
            .lines()
            .filter(|l| l.trim_start().starts_with('#'))
            .count();
        assert_eq!(
            orig_comments, new_comments,
            "all comment lines must survive"
        );
    }

    #[test]
    fn missing_root_section_only_writes_changed_key_preserving_imports() {
        let dir = temp_dir("missing-sec");
        fs::write(dir.join("extra.toml"), "[gaps]\nouter_logical_px = 22\n").unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"extra.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(main);
        store.config.gaps.inner_logical_px = 20;
        let patched = store.current_toml().unwrap();
        assert!(
            patched.contains("inner_logical_px = 20"),
            "patched:\n{patched}"
        );
        assert!(
            !patched.contains("outer_logical_px"),
            "must not write unchanged default over imported value:\n{patched}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_blocks_parse_error_and_newly_created_external_file() {
        let dir = temp_dir("guards");
        let broken_path = dir.join("broken.toml");
        fs::write(&broken_path, "[gaps\ninner = ").unwrap();
        let mut broken = ConfigStore::load(broken_path.clone());
        let err = broken
            .write_validated()
            .expect_err("must block parse error");
        assert!(err.contains("unparseable"), "got: {err}");
        assert_eq!(fs::read_to_string(&broken_path).unwrap(), "[gaps\ninner = ");

        let new_path = dir.join("later.toml");
        let mut store = ConfigStore::load(new_path.clone());
        assert!(!store.existed_on_disk);
        fs::write(&new_path, "# created externally\n").unwrap();
        let err = store
            .write_validated()
            .expect_err("must block external creation");
        assert!(err.contains("created on disk"), "got: {err}");
        assert_eq!(
            fs::read_to_string(&new_path).unwrap(),
            "# created externally\n"
        );

        let del_path = dir.join("deleted.toml");
        fs::write(&del_path, "[gaps]\ninner_logical_px = 12\n").unwrap();
        let mut deleted = ConfigStore::load(del_path.clone());
        fs::remove_file(&del_path).unwrap();
        deleted.config.gaps.inner_logical_px = 20;
        let err = deleted
            .write_validated()
            .expect_err("must block external deletion");
        assert!(err.contains("deleted on disk"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn star_import_in_temp_dir_does_not_include_validation_file() {
        let dir = temp_dir("star-in-temp");
        fs::write(dir.join("extra.toml"), "[gaps]\nouter_logical_px = 18\n").unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"*\"]\n").unwrap();

        let store = ConfigStore::load(main);
        // Simulate the worst case where env::temp_dir() == the config directory.
        let report = store
            .validate_with_temp_base(&dir)
            .expect("validation file in subdir must not be matched by imports = [\"*\"]");
        assert_eq!(report.imported_files.len(), 1);
        assert_eq!(report.config.gaps.outer_logical_px, 18);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_file_move_refuses_to_overwrite_concurrent_creation() {
        let dir = temp_dir("no-overwrite");
        let tmp = dir.join("new.tmp");
        let dest = dir.join("config.toml");
        fs::write(&tmp, "new content").unwrap();
        fs::write(&dest, "created externally").unwrap();

        let err = replace_file_no_overwrite(&tmp, &dest)
            .expect_err("must not overwrite externally created file");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "created externally");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn editing_or_deleting_imported_records_returns_error() {
        let dir = temp_dir("imported-edit-guard");
        fs::write(
            dir.join("rules.toml"),
            "[[rules]]\nname = \"imp-rule\"\nprocess_equals = \"Discord\"\naction = \"tile\"\n\n[[auto_layouts]]\nworkspace = 1\nmin_tiles = 2\nmode = \"columns\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"rules.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(main.clone());
        store.config.rules[0].effects.no_shadow = true;
        let err = store
            .current_toml()
            .expect_err("editing imported rule must error");
        assert!(err.contains("imp-rule"), "got: {err}");

        let mut store = ConfigStore::load(main.clone());
        store.config.rules.clear();
        let err = store
            .current_toml()
            .expect_err("deleting imported rule must error");
        assert!(err.contains("imp-rule"), "got: {err}");

        let mut store = ConfigStore::load(main);
        store.config.auto_layouts.clear();
        let err = store
            .current_toml()
            .expect_err("deleting imported auto_layout must error");
        assert!(err.contains("auto_layouts"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_reload_ipc_times_out_when_pipe_stalls() {
        let pipe_name = format!(
            r"\\.\pipe\motionwm-settings-timeout-test-{}",
            std::process::id()
        );
        let server_pipe = pipe_name.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
            use windows::Win32::System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE,
                PIPE_WAIT,
            };
            use windows::core::PCWSTR;
            let wide: Vec<u16> = server_pipe.encode_utf16().chain(Some(0)).collect();
            let h = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                    1,
                    4096,
                    4096,
                    0,
                    None,
                )
            };
            let _ = ready_tx.send(());
            if h != INVALID_HANDLE_VALUE {
                let _ = unsafe { ConnectNamedPipe(h, None) };
                // Hold open without responding so the client hits its timeout.
                std::thread::sleep(std::time::Duration::from_millis(800));
                let _ = unsafe { CloseHandle(h) };
            }
        });
        ready_rx.recv().unwrap();
        let start = std::time::Instant::now();
        let msg = send_reload_ipc_with_timeout(
            &pipe_name,
            PathBuf::from("config.toml"),
            "deadbeef".to_owned(),
            "",
            std::time::Duration::from_millis(200),
        );
        assert!(msg.contains("timed out"), "got: {msg}");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "timeout took too long: {:?}",
            start.elapsed()
        );
        let _ = server.join();
    }

    #[test]
    fn editing_one_rule_preserves_comments_on_other_rules() {
        let raw = "\
# rules file
[[rules]]
# Keep Discord comment!
name = \"discord\"
process_equals = \"Discord\"
action = \"tile\"

[[rules]]
# Keep Spotify comment!
name = \"spotify\"
process_equals = \"Spotify\"
action = \"ignore\"
";
        let dir = temp_dir("aot-comments");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        store.config.rules[0].effects.no_shadow = true;
        let out = store.current_toml().unwrap();
        assert!(out.contains("# Keep Discord comment!"), "out:\n{out}");
        assert!(out.contains("# Keep Spotify comment!"), "out:\n{out}");
        assert!(out.contains("no_shadow = true"), "out:\n{out}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imported_value_displays_active_and_can_override_to_default() {
        let dir = temp_dir("inherit-override");
        fs::write(dir.join("extra.toml"), "[gaps]\nouter_logical_px = 22\n").unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"extra.toml\"]\n[gaps]\ninner_logical_px = 12\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main);
        assert_eq!(store.config.gaps.outer_logical_px, 22);
        // Changing inner alone leaves outer inherited.
        store.config.gaps.inner_logical_px = 20;
        let p1 = store.current_toml().unwrap();
        assert!(p1.contains("inner_logical_px = 20"), "p1:\n{p1}");
        assert!(!p1.contains("outer_logical_px"), "p1:\n{p1}");

        // Explicitly overriding outer back to Rust default `8` must write it into root.
        store.config.gaps.outer_logical_px = 8;
        let p2 = store.current_toml().unwrap();
        assert!(p2.contains("outer_logical_px = 8"), "p2:\n{p2}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inline_table_patch_omits_unchanged_defaults_and_preserves_imports() {
        let dir = temp_dir("inline-inherit");
        fs::write(dir.join("extra.toml"), "[gaps]\nouter_logical_px = 22\n").unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"extra.toml\"]\ngaps = { inner_logical_px = 12 }\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main);
        store.config.gaps.inner_logical_px = 20;
        let patched = store.current_toml().unwrap();
        assert!(
            patched.contains("inner_logical_px = 20"),
            "patched:\n{patched}"
        );
        assert!(
            !patched.contains("outer_logical_px"),
            "must not write unchanged default into inline table:\n{patched}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inline_empty_style_table_preserves_new_nested_bindings() {
        let raw = "hyprland = {}\n";
        let dir = temp_dir("inline-nested-bind");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        store
            .config
            .hyprland
            .bindings
            .insert("Win+F12".to_owned(), "close".to_owned());
        let patched = store.current_toml().unwrap();
        let parsed = MotionConfig::from_toml_str(&patched).expect("patched TOML must parse");
        assert_eq!(
            parsed.hyprland.bindings.get("Win+F12").map(String::as_str),
            Some("close"),
            "patched:\n{patched}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_rule_does_not_duplicate_imported_rules_into_root() {
        let dir = temp_dir("imported-rules");
        fs::write(
            dir.join("rules.toml"),
            "[[rules]]\nname = \"imported-rule\"\nprocess_equals = \"Discord\"\naction = \"tile\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"rules.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(main);
        assert_eq!(store.config.rules.len(), 1);
        store.config.rules.push(WindowRule {
            name: "root-rule".to_owned(),
            process_equals: Some("Spotify".to_owned()),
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
        let patched = store.current_toml().unwrap();
        assert!(patched.contains("root-rule"), "patched:\n{patched}");
        assert!(
            !patched.contains("imported-rule"),
            "must not duplicate imported rule into root:\n{patched}"
        );
        let report = store
            .validate()
            .expect("split config must validate cleanly");
        assert_eq!(report.config.rules.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unnamed_root_and_imported_auto_layouts_both_survive_on_add() {
        let dir = temp_dir("unnamed-auto-layouts");
        fs::write(
            dir.join("layouts.toml"),
            "[[auto_layouts]]\nworkspace = 1\nmin_tiles = 2\nmode = \"columns\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"layouts.toml\"]\n\n[[auto_layouts]]\n# keep root auto-layout\nworkspace = 1\nmin_tiles = 3\nmode = \"rows\"\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main);
        assert_eq!(store.config.auto_layouts.len(), 2);
        store.config.auto_layouts.push(motionwm::model::AutoLayout {
            monitor: None,
            workspace: 1,
            min_tiles: 4,
            mode: motionwm::model::LayoutMode::Grid,
        });
        let patched = store.current_toml().unwrap();
        assert!(
            patched.contains("# keep root auto-layout"),
            "patched:\n{patched}"
        );
        assert!(patched.contains("min_tiles = 3"), "patched:\n{patched}");
        assert!(patched.contains("min_tiles = 4"), "patched:\n{patched}");
        assert!(
            !patched.contains("min_tiles = 2"),
            "must not duplicate imported auto_layout into root:\n{patched}"
        );
        let report = store.validate().expect("split config must validate");
        assert_eq!(report.config.auto_layouts.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_inline_rule_deletion_saves_cleanly() {
        let raw = "rules = [{ name = \"r\", process_equals = \"App\", action = \"tile\" }]\n";
        let dir = temp_dir("inline-rule-del");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        assert_eq!(store.config.rules.len(), 1);
        store.config.rules.clear();
        let patched = store
            .current_toml()
            .expect("deleting local inline rule must succeed");
        let parsed = MotionConfig::from_toml_str(&patched).expect("must parse");
        assert!(parsed.rules.is_empty(), "patched:\n{patched}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inline_auto_layouts_with_import_adds_without_duplicating() {
        let dir = temp_dir("inline-al-import");
        fs::write(
            dir.join("extra.toml"),
            "[[auto_layouts]]\nworkspace = 1\nmin_tiles = 2\nmode = \"equal_columns\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"extra.toml\"]\nauto_layouts = [{ workspace = 1, min_tiles = 3, mode = \"rows\" }]\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main);
        store.config.auto_layouts.push(motionwm::model::AutoLayout {
            monitor: None,
            workspace: 1,
            min_tiles: 4,
            mode: motionwm::model::LayoutMode::Grid,
        });
        let patched = store.current_toml().expect("add must succeed");
        assert!(!patched.contains("min_tiles = 2"), "patched:\n{patched}");
        let report = store.validate().expect("must validate without duplicate");
        assert_eq!(report.config.auto_layouts.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reorder_and_append_rules_preserve_logical_order() {
        let raw = "\
[gaps]
inner_logical_px = 12

[[rules]]
# comment A
name = \"rule-a\"
process_equals = \"A\"
action = \"tile\"

[[rules]]
# comment B
name = \"rule-b\"
process_equals = \"B\"
action = \"ignore\"
";
        let dir = temp_dir("rule-order");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path.clone());
        store.config.rules.swap(0, 1);
        let reordered = store.current_toml().expect("reorder must succeed");
        let parsed = MotionConfig::from_toml_str(&reordered).unwrap();
        let names: Vec<_> = parsed.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["rule-b", "rule-a"], "reordered:\n{reordered}");
        assert!(reordered.contains("# comment A"));
        assert!(reordered.contains("# comment B"));

        let mut store = ConfigStore::load(path);
        store.config.rules.push(WindowRule {
            name: "rule-c".to_owned(),
            process_equals: Some("C".to_owned()),
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            patterns: Default::default(),
            effects: Default::default(),
            action: WindowRuleAction::Tile,
        });
        let appended = store.current_toml().expect("append must succeed");
        let parsed = MotionConfig::from_toml_str(&appended).unwrap();
        let names: Vec<_> = parsed.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["rule-a", "rule-b", "rule-c"],
            "appended:\n{appended}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rule_move_across_import_boundary_returns_error() {
        let dir = temp_dir("rule-move-boundary");
        fs::write(
            dir.join("imp.toml"),
            "[[rules]]\nname = \"imp-r\"\nprocess_equals = \"I\"\naction = \"tile\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"imp.toml\"]\n\n[[rules]]\nname = \"root-r\"\nprocess_equals = \"R\"\naction = \"tile\"\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main);
        assert_eq!(store.config.rules[0].name, "imp-r");
        assert_eq!(store.config.rules[1].name, "root-r");
        store.config.rules.swap(0, 1);
        let err = store
            .current_toml()
            .expect_err("moving root rule before imported rule must error");
        assert!(err.contains("Cannot move"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serde_alias_columns_keeps_root_provenance() {
        let raw = "\
[[auto_layouts]]
workspace = 1
min_tiles = 2
mode = \"columns\"
";
        let dir = temp_dir("alias-prov");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        store.config.auto_layouts.clear();
        let patched = store
            .current_toml()
            .expect("root aliased auto_layout must be removable");
        let parsed = MotionConfig::from_toml_str(&patched).unwrap();
        assert!(parsed.auto_layouts.is_empty(), "patched:\n{patched}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_defaults_clears_imports_without_imported_guard_error() {
        let dir = temp_dir("reset-clears-imports");
        fs::write(
            dir.join("imp.toml"),
            "[[rules]]\nname = \"imp-r\"\nprocess_equals = \"I\"\naction = \"tile\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"imp.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(main);
        store.reset_to_defaults();
        let patched = store
            .current_toml()
            .expect("reset defaults removes imports and must succeed");
        let parsed = MotionConfig::from_toml_str(&patched).expect("must validate");
        assert!(parsed.imports.is_empty());
        assert_eq!(parsed.rules.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_inherited_optional_key_returns_error() {
        let dir = temp_dir("inherit-remove-key");
        fs::write(
            dir.join("imp.toml"),
            "[input]\nfloating_move_step = \"10px\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"imp.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(main);
        assert!(store.config.input.floating_move_step.is_some());
        store.config.input.floating_move_step = None;
        let err = store
            .current_toml()
            .expect_err("clearing inherited optional key must error");
        assert!(err.contains("floating_move_step"), "got: {err}");

        // Same check when the root file defines `[input]` as an inline table.
        let main_inline = dir.join("config_inline.toml");
        fs::write(
            &main_inline,
            "imports = [\"imp.toml\"]\ninput = { drag_with_win = false }\n",
        )
        .unwrap();
        let mut store = ConfigStore::load(main_inline);
        store.config.input.floating_move_step = None;
        let err = store
            .current_toml()
            .expect_err("clearing inherited key inside inline table must error");
        assert!(err.contains("floating_move_step"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_one_import_and_its_rule_keeps_other_import_guarded() {
        let dir = temp_dir("partial-import-rm");
        fs::write(
            dir.join("a.toml"),
            "[[rules]]\nname = \"rule-a\"\nprocess_equals = \"A\"\naction = \"tile\"\n\n[input]\nfloating_move_step = \"10px\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("b.toml"),
            "[[rules]]\nname = \"rule-b\"\nprocess_equals = \"B\"\naction = \"tile\"\n\n[input]\ntiled_resize_step = \"40px\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "imports = [\"a.toml\", \"b.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(main.clone());
        assert_eq!(store.config.rules.len(), 2);
        // Removing a.toml AND rule-a + floating_move_step while keeping b.toml succeeds.
        store.config.imports.retain(|s| s != "a.toml");
        store.config.rules.retain(|r| r.name != "rule-a");
        store.config.input.floating_move_step = None;
        let patched = store
            .current_toml()
            .expect("removing a.toml and its rule must succeed");
        assert!(!patched.contains("a.toml"), "patched:\n{patched}");
        assert!(patched.contains("b.toml"), "patched:\n{patched}");
        assert!(!patched.contains("rule-a"), "patched:\n{patched}");
        assert!(!patched.contains("rule-b"), "patched:\n{patched}");

        // Deleting rule-b from the still-active b.toml must STILL be rejected!
        let mut store_bad_rule = ConfigStore::load(main.clone());
        store_bad_rule.config.imports.retain(|s| s != "a.toml");
        store_bad_rule.config.rules.retain(|r| r.name != "rule-b");
        let err = store_bad_rule
            .current_toml()
            .expect_err("deleting rule from remaining import b.toml must error");
        assert!(err.contains("rule-b"), "got: {err}");

        // Clearing tiled_resize_step from the still-active b.toml must STILL be rejected!
        let mut store_bad_key = ConfigStore::load(main);
        store_bad_key.config.imports.retain(|s| s != "a.toml");
        store_bad_key.config.input.tiled_resize_step = None;
        let err = store_bad_key
            .current_toml()
            .expect_err("clearing key from remaining import b.toml must error");
        assert!(err.contains("tiled_resize_step"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_unused_optional_import_keeps_remaining_imported_rules_guarded() {
        let dir = temp_dir("unused-opt-rm-guard");
        fs::write(
            dir.join("rules.toml"),
            "[[rules]]\nname = \"imp-rule\"\nprocess_equals = \"Discord\"\naction = \"tile\"\n\n[[auto_layouts]]\nworkspace = 1\nmin_tiles = 2\nmode = \"columns\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "imports = [\"rules.toml\"]\noptional_imports = [\"unused.toml\"]\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main.clone());
        store.config.optional_imports.clear();
        store.config.rules.clear();
        let err = store
            .current_toml()
            .expect_err("deleting rule supplied by still-imported rules.toml must error");
        assert!(err.contains("imp-rule"), "got: {err}");

        let mut store2 = ConfigStore::load(main);
        store2.config.optional_imports.clear();
        store2.config.auto_layouts.clear();
        let err = store2
            .current_toml()
            .expect_err("deleting auto_layout supplied by still-imported rules.toml must error");
        assert!(err.contains("auto_layouts"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_import_changes_refreshes_loaded_config_and_guards() {
        let dir = temp_dir("save-refresh-imports");
        fs::write(
            dir.join("extra.toml"),
            "[gaps]\nouter_logical_px = 26\n\n[[rules]]\nname = \"imp-r\"\nprocess_equals = \"X\"\naction = \"tile\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "[gaps]\ninner_logical_px = 12\n").unwrap();

        let mut store = ConfigStore::load(main);
        store.config.imports.push("extra.toml".to_owned());
        store
            .write_validated()
            .expect("saving added import must succeed");
        assert_eq!(store.config.gaps.outer_logical_px, 26);
        assert_eq!(store.config.rules.len(), 1);

        // Newly imported rule must now be guarded on subsequent edits.
        store.config.rules.clear();
        let err = store
            .current_toml()
            .expect_err("deleting newly imported rule after save must error");
        assert!(err.contains("imp-r"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_import_only_writes_imports_line() {
        let dir = temp_dir("add-import");
        fs::write(
            dir.join("extra.toml"),
            "[gaps]\nouter_logical_px = 28\n\n[[rules]]\nname = \"imp-r\"\nprocess_equals = \"X\"\naction = \"tile\"\n",
        )
        .unwrap();
        let main = dir.join("config.toml");
        fs::write(&main, "[gaps]\ninner_logical_px = 12\n").unwrap();

        let mut store = ConfigStore::load(main);
        store.config.imports.push("extra.toml".to_owned());
        let patched = store
            .current_toml()
            .expect("adding import must not treat new rules as deleted");
        assert!(
            patched.contains("imports = [\"extra.toml\"]"),
            "patched:\n{patched}"
        );
        assert!(
            !patched.contains("outer_logical_px"),
            "must not override new import values:\n{patched}"
        );
        let report = store
            .validate()
            .expect("added import must validate cleanly");
        assert_eq!(report.config.gaps.outer_logical_px, 28);
        assert_eq!(report.config.rules.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn changing_root_float_rule_to_tile_with_import_succeeds() {
        let dir = temp_dir("float-to-tile-import");
        let main = dir.join("config.toml");
        fs::write(
            &main,
            "optional_imports = [\"missing.toml\"]\n\n[[rules]]\nname = \"r\"\nprocess_equals = \"App\"\naction = \"float\"\n",
        )
        .unwrap();

        let mut store = ConfigStore::load(main);
        store.config.rules[0].action = WindowRuleAction::Tile;
        let _patched = store
            .current_toml()
            .expect("omitted serde float defaults inside root rule must be removable");
        let report = store
            .validate()
            .expect("omitted serde float defaults inside root rule must validate");
        assert!(matches!(
            report.config.rules[0].action,
            WindowRuleAction::Tile
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dirty_sections_tracks_mangowm_parity_fields() {
        let new_store = || ConfigStore {
            path: PathBuf::from("test.toml"),
            existed_on_disk: false,
            parse_error: None,
            raw_original: String::new(),
            baseline: starter_config(),
            config: starter_config(),
            baseline_toml: String::new(),
            cached_imports: Vec::new(),
            reset_pending: false,
        };

        let mut s = new_store();
        s.config.layout.default_nmaster = 2;
        assert!(s.dirty_sections().1);

        let mut s = new_store();
        s.config.layout.default_mfact = 60;
        assert!(s.dirty_sections().1);

        let mut s = new_store();
        s.config.layout.new_is_master = true;
        assert!(s.dirty_sections().1);

        let mut s = new_store();
        s.config.layout.swallow_enabled = true;
        assert!(s.dirty_sections().1);

        let mut s = new_store();
        s.config.exec_once.push("wt.exe".to_owned());
        assert!(s.dirty_sections().3);

        let mut s = new_store();
        s.config.gestures.enabled = true;
        assert!(s.dirty_sections().3);
    }

    #[test]
    fn patch_roundtrips_mangowm_parity_fields_preserving_comments() {
        let raw = "\
# keep header
exec_once = [\"notepad.exe\"]

[layout]
default_mode = \"center_tile\" # keep layout comment
default_nmaster = 1
default_mfact = 50

[motion]
window_easing = [0.25, 0.1, 0.25, 1.0] # keep easing comment

[gestures]
enabled = false
swipe_threshold_percent = 18
cooldown_ms = 300

[[tag_rules]]
tag = 1
mode = \"vertical_deck\"
";
        let dir = temp_dir("mangowm-parity");
        let path = dir.join("config.toml");
        fs::write(&path, raw).unwrap();

        let mut store = ConfigStore::load(path);
        store.config.exec_once.push("wt.exe --maximized".to_owned());
        store.config.layout.default_nmaster = 2;
        store.config.layout.default_mfact = 60;
        store.config.layout.new_is_master = true;
        store.config.layout.swallow_enabled = true;
        store.config.motion.window_easing =
            motionwm::config::Easing::parse_str("cubic-bezier(0.22, 1, 0.36, 1)").unwrap();
        store.config.gestures.enabled = true;
        store
            .config
            .gestures
            .bindings
            .insert("3:left".to_owned(), "focus --next-workspace".to_owned());
        store.config.tag_rules[0].nmaster = Some(2);
        store.config.tag_rules[0].mfact = Some(60);
        store.config.tag_rules[0].new_is_master = Some(true);
        store.config.rules.push(WindowRule {
            name: "term-parity".to_owned(),
            patterns: Default::default(),
            process_equals: Some("WindowsTerminal".to_owned()),
            process_prefix: None,
            process_contains: None,
            class_equals: None,
            class_prefix: None,
            title_equals: None,
            title_contains: None,
            effects: motionwm::rules::RuleEffects {
                no_border: true,
                opacity: Some(90),
                hide_title_bars: Some(true),
                width: Some(motionwm::config::SizeAmount::Percent(6000)),
                height: Some(motionwm::config::SizeAmount::Pixels(720)),
                scroller_proportion: Some(motionwm::config::ColumnPercent::try_from(50.0).unwrap()),
                start_fullscreen: false,
                start_fake_fullscreen: true,
                silent: true,
                is_terminal: true,
                no_swallow: true,
                ..Default::default()
            },
            action: WindowRuleAction::Tile,
        });

        let patched = store.current_toml().expect("parity patch must succeed");
        assert!(patched.contains("# keep header"), "patched:\n{patched}");
        assert!(
            patched.contains("# keep layout comment"),
            "patched:\n{patched}"
        );
        assert!(
            patched.contains("# keep easing comment"),
            "patched:\n{patched}"
        );
        assert!(
            patched.contains("cubic-bezier(0.22, 1, 0.36, 1)"),
            "patched:\n{patched}"
        );
        let parsed =
            MotionConfig::from_toml_str(&patched).expect("patched parity config validates");
        assert_eq!(parsed.exec_once, vec!["notepad.exe", "wt.exe --maximized"]);
        assert_eq!(parsed.layout.default_nmaster, 2);
        assert_eq!(parsed.layout.default_mfact, 60);
        assert!(parsed.layout.new_is_master);
        assert!(parsed.layout.swallow_enabled);
        assert_eq!(
            parsed.motion.window_easing.to_string(),
            "cubic-bezier(0.22, 1, 0.36, 1)"
        );
        assert!(parsed.gestures.enabled);
        assert_eq!(
            parsed.gestures.bindings.get("3:left").map(String::as_str),
            Some("focus --next-workspace")
        );
        assert_eq!(parsed.tag_rules[0].nmaster, Some(2));
        assert_eq!(parsed.tag_rules[0].mfact, Some(60));
        assert_eq!(parsed.tag_rules[0].new_is_master, Some(true));
        let rule = parsed
            .rules
            .iter()
            .find(|r| r.name == "term-parity")
            .expect("rule present");
        assert!(rule.effects.no_border);
        assert_eq!(rule.effects.opacity, Some(90));
        assert_eq!(rule.effects.hide_title_bars, Some(true));
        assert_eq!(
            rule.effects.width,
            Some(motionwm::config::SizeAmount::Percent(6000))
        );
        assert_eq!(
            rule.effects.height,
            Some(motionwm::config::SizeAmount::Pixels(720))
        );
        assert_eq!(rule.effects.scroller_proportion.map(f64::from), Some(50.0));
        assert!(rule.effects.start_fake_fullscreen);
        assert!(rule.effects.silent);
        assert!(rule.effects.is_terminal);
        assert!(rule.effects.no_swallow);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_roundtrips_workspaces_overrides_preserving_comments() {
        let dir = temp_dir("workspaces-overrides");
        let root_path = dir.join("config.toml");
        let raw = concat!(
            "# keep workspace comment\n",
            "[[workspaces]]\n",
            "name = \"dev\"\n",
            "monitor = 0\n",
            "workspace = 2\n",
            "mode = \"vertical_stack\"\n",
        );
        fs::write(&root_path, raw).unwrap();

        let mut store = ConfigStore::load(root_path.clone());
        assert_eq!(store.config.workspaces.len(), 1);
        store.config.workspaces[0].mode = Some(motionwm::model::LayoutMode::CenterTile);
        store.config.workspaces[0].nmaster = Some(2);
        store.config.workspaces[0].mfact = Some(60);
        store.config.workspaces[0].new_is_master = Some(true);

        let patched = store.current_toml().expect("patch workspaces overrides");
        assert!(patched.contains("# keep workspace comment"));
        let parsed = MotionConfig::from_toml_str(&patched).expect("patched workspaces valid");
        assert_eq!(parsed.workspaces.len(), 1);
        assert_eq!(
            parsed.workspaces[0].mode,
            Some(motionwm::model::LayoutMode::CenterTile)
        );
        assert_eq!(parsed.workspaces[0].nmaster, Some(2));
        assert_eq!(parsed.workspaces[0].mfact, Some(60));
        assert_eq!(parsed.workspaces[0].new_is_master, Some(true));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adding_exec_once_does_not_duplicate_imported_exec_once_into_root() {
        let dir = temp_dir("exec-once-imports");
        let autostart = dir.join("autostart.toml");
        let root_path = dir.join("config.toml");
        fs::write(&autostart, "exec_once = [\"a.exe\", \"b.exe\"]\n").unwrap();
        fs::write(&root_path, "imports = [\"autostart.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(root_path.clone());
        assert_eq!(
            store.config.exec_once,
            vec!["a.exe".to_owned(), "b.exe".to_owned()]
        );

        // Adding a root entry must write ONLY the root-owned entry, never duplicating imports.
        store.config.exec_once.push("c.exe".to_owned());
        let patched = store.current_toml().expect("patch exec_once");
        let root_doc: toml::Table = toml::from_str(&patched).expect("valid root toml");
        let root_exec: Vec<&str> = root_doc["exec_once"]
            .as_array()
            .expect("exec_once array")
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert_eq!(root_exec, vec!["c.exe"]);

        // Re-merging imports + patched root yields each command exactly once.
        fs::write(&root_path, &patched).unwrap();
        let reloaded = ConfigStore::load(root_path.clone());
        assert_eq!(
            reloaded.config.exec_once,
            vec!["a.exe".to_owned(), "b.exe".to_owned(), "c.exe".to_owned()]
        );

        // Deleting an imported entry while keeping others is rejected with a clear message.
        let mut store_err = reloaded;
        store_err.config.exec_once.remove(0);
        let err = store_err
            .current_toml()
            .expect_err("editing imported exec_once entry should error");
        assert!(err.contains("imported"), "unexpected error: {err}");

        // Clearing all entries writes explicit `exec_once = []` override.
        store_err.config.exec_once.clear();
        let cleared = store_err.current_toml().expect("clear exec_once override");
        let cleared_doc: toml::Table = toml::from_str(&cleared).expect("valid cleared toml");
        assert!(
            cleared_doc["exec_once"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );

        // Saving a new entry after an explicit `exec_once = []` override lifts the override
        // cleanly and reconciles the store back to the effective merged list.
        fs::write(&root_path, &cleared).unwrap();
        let mut cleared_store = ConfigStore::load(root_path.clone());
        assert!(cleared_store.config.exec_once.is_empty());
        cleared_store.config.exec_once.push("d.exe".to_owned());
        cleared_store
            .write_validated()
            .expect("adding exec_once after empty override must save");
        let saved_root: toml::Table =
            toml::from_str(&fs::read_to_string(&root_path).unwrap()).unwrap();
        let saved_entries: Vec<&str> = saved_root["exec_once"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert_eq!(saved_entries, vec!["d.exe"]);
        assert_eq!(
            cleared_store.config.exec_once,
            vec!["a.exe".to_owned(), "b.exe".to_owned(), "d.exe".to_owned()]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exec_once_save_refreshes_cached_imports_when_import_changed_on_disk() {
        let dir = temp_dir("exec-once-import-refresh");
        let extra = dir.join("extra.toml");
        let root_path = dir.join("config.toml");
        fs::write(&extra, "exec_once = [\"a.exe\"]\n").unwrap();
        fs::write(&root_path, "imports = [\"extra.toml\"]\n").unwrap();

        let mut store = ConfigStore::load(root_path.clone());
        assert_eq!(store.config.exec_once, vec!["a.exe".to_owned()]);

        // External edit updates extra.toml before saving a root exec_once append.
        fs::write(&extra, "exec_once = [\"b.exe\"]\n").unwrap();

        // First save adopts ["b.exe", "c.exe"] and must refresh cached_imports to ["b.exe"].
        store.config.exec_once.push("c.exe".to_owned());
        store
            .write_validated()
            .expect("first save after external import edit must succeed");
        assert_eq!(
            store.config.exec_once,
            vec!["b.exe".to_owned(), "c.exe".to_owned()]
        );

        // Second save appends "d.exe" and must succeed without an imported-prefix error
        // or duplicating "b.exe" into root config.toml.
        store.config.exec_once.push("d.exe".to_owned());
        store
            .write_validated()
            .expect("second save after cached import refresh must succeed");
        assert_eq!(
            store.config.exec_once,
            vec!["b.exe".to_owned(), "c.exe".to_owned(), "d.exe".to_owned()]
        );

        let saved_root: toml::Table =
            toml::from_str(&fs::read_to_string(&root_path).unwrap()).unwrap();
        let saved_entries: Vec<&str> = saved_root["exec_once"]
            .as_array()
            .expect("exec_once array")
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert_eq!(saved_entries, vec!["c.exe", "d.exe"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overview_mutations_only_mark_surfaces_dirty() {
        let mut store = ConfigStore {
            path: PathBuf::from("test.toml"),
            existed_on_disk: false,
            parse_error: None,
            raw_original: String::new(),
            baseline: starter_config(),
            config: starter_config(),
            baseline_toml: serialize_config(&starter_config()).unwrap(),
            cached_imports: Vec::new(),
            reset_pending: false,
        };
        assert_eq!(
            store.dirty_sections(),
            (false, false, false, false, false, false, false)
        );

        let mutations: Vec<fn(&mut MotionConfig)> = vec![
            |c| c.overview.focused_border_width = Some(3),
            |c| c.overview.workspace_padding = 24,
            |c| c.overview.workspace_border_width = 2,
            |c| c.overview.workspace_border_hex = "#4cc2ff".to_owned(),
            |c| c.overview.workspace_border_opacity = 60,
            |c| c.overview.background_blur = false,
            |c| c.overview.background_blur_radius = 32,
            |c| c.overview.show_workspace_names = false,
        ];
        for mutate in mutations {
            store.revert();
            mutate(&mut store.config);
            assert_eq!(
                store.dirty_sections(),
                (false, false, true, false, false, false, false)
            );
        }
    }

    #[test]
    fn patch_overview_preserves_comments_and_omits_unset_focused_border_width() {
        let raw = "\
# Top comment
[overview]
# Keep padding comment
workspace_padding = 6 # inline pad comment
background_blur = true
";
        let base: MotionConfig = toml::from_str(raw).expect("base overview config parses");
        let empty = toml::Table::new();

        let mut next = base.clone();
        next.overview.workspace_padding = 20;
        next.overview.workspace_border_hex = "#4cc2ff".to_owned();
        next.overview.background_blur_radius = 28;
        next.overview.show_workspace_names = false;
        let patched =
            patch_toml_with_guard(raw, &base, &next, ImportGuard::Known(&empty), true).unwrap();
        assert!(patched.contains("# Top comment"), "patched:\n{patched}");
        assert!(
            patched.contains("# Keep padding comment"),
            "patched:\n{patched}"
        );
        assert!(
            patched.contains("workspace_padding = 20 # inline pad comment"),
            "patched:\n{patched}"
        );
        assert!(
            !patched.contains("focused_border_width"),
            "focused_border_width must stay omitted while None:\n{patched}"
        );
        let parsed = MotionConfig::from_toml_str(&patched).expect("patched overview validates");
        assert_eq!(parsed.overview.focused_border_width, None);
        assert_eq!(parsed.overview.workspace_padding, 20);
        assert_eq!(parsed.overview.workspace_border_hex, "#4cc2ff");
        assert_eq!(parsed.overview.background_blur_radius, 28);
        assert!(!parsed.overview.show_workspace_names);

        let mut with_custom_border = next.clone();
        with_custom_border.overview.focused_border_width = Some(4);
        let patched2 = patch_toml_with_guard(
            &patched,
            &next,
            &with_custom_border,
            ImportGuard::Known(&empty),
            true,
        )
        .unwrap();
        assert!(
            patched2.contains("focused_border_width = 4"),
            "patched2:\n{patched2}"
        );
        assert!(
            patched2.contains("workspace_padding = 20 # inline pad comment"),
            "patched2:\n{patched2}"
        );
        let parsed2 =
            MotionConfig::from_toml_str(&patched2).expect("custom focused border validates");
        assert_eq!(parsed2.overview.focused_border_width, Some(4));

        // Toggling custom focused border back off removes the key cleanly while preserving comments.
        let mut back_to_auto = with_custom_border.clone();
        back_to_auto.overview.focused_border_width = None;
        let patched3 = patch_toml_with_guard(
            &patched2,
            &with_custom_border,
            &back_to_auto,
            ImportGuard::Known(&empty),
            true,
        )
        .unwrap();
        assert!(
            !patched3.contains("focused_border_width"),
            "patched3 must remove focused_border_width when reset to None:\n{patched3}"
        );
        assert!(
            patched3.contains("workspace_padding = 20 # inline pad comment"),
            "patched3:\n{patched3}"
        );
        let parsed3 = MotionConfig::from_toml_str(&patched3).expect("reset overview validates");
        assert_eq!(parsed3.overview.focused_border_width, None);
    }
}

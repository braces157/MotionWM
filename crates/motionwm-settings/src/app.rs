//! Core `SettingsApp` entity holding config state, animations, and tab dispatch.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Window, div, px,
};
use motionwm::config::{ColumnPercent, Easing, LayoutStyle};
use motionwm::displays::{DisplayInfo, inspect_displays};
use motionwm::model::LayoutMode;

use crate::anim::{LayoutAnimState, SurfaceAnimState, ToggleAnims, Tween, ease_out_cubic};
use crate::chrome::{render_save_bar, render_sidebar, render_titlebar, render_toast};
use crate::instance::SingleInstanceGuard;
use crate::key_capture::{CaptureEvent, KeyCapture};
use crate::palette::{PaletteEntry, render_palette};
use crate::previews::{MotionEvent, fallback_displays, layout_preview_rects};
use crate::shortcuts_data::{
    ShortcutCat, ShortcutEntry, default_shortcuts, find_conflict_with_resolved,
    rebind_shortcut_from, resolve_shortcuts_with_state,
};
use crate::store::{ConfigStore, DiffKind, DiffLine};
use crate::tabs;
use crate::theme::Theme;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Tab {
    Motion,
    Layout,
    Surfaces,
    Displays,
    Input,
    Shortcuts,
    Rules,
    Toml,
    About,
}

impl Tab {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Motion => "Motion",
            Self::Layout => "Layout",
            Self::Surfaces => "Surfaces",
            Self::Displays => "Displays",
            Self::Input => "Input",
            Self::Shortcuts => "Shortcuts",
            Self::Rules => "Rules",
            Self::Toml => "TOML",
            Self::About => "About",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Motion => "icons/motion.svg",
            Self::Layout => "icons/layout.svg",
            Self::Surfaces => "icons/surfaces.svg",
            Self::Displays => "icons/displays.svg",
            Self::Input => "icons/input.svg",
            Self::Shortcuts => "icons/shortcuts.svg",
            Self::Rules => "icons/rules.svg",
            Self::Toml => "icons/toml.svg",
            Self::About => "icons/about.svg",
        }
    }
}

pub struct SettingsApp {
    pub store: ConfigStore,
    pub is_light: bool,
    pub active_tab: Tab,
    pub root_focus: FocusHandle,
    field_focuses: HashMap<String, FocusHandle>,
    pub active_slider: Option<&'static str>,

    // UI micro-interaction animations (idle cost is zero when settled)
    pub nav_y_tw: Tween,
    pub nav_corner_tw: Tween,
    pub pane_tw: Tween,
    pub save_bar_tw: Tween,
    pub palette_tw: Tween,
    pub toast_tw: Tween,
    pub toggles: ToggleAnims,
    pub layout_anim: LayoutAnimState,
    pub surface_anim: SurfaceAnimState,
    pub curve_scrubbing: bool,

    // Toast & Command Palette
    pub toast_state: Option<(String, bool, u64)>,
    toast_seq: u64,
    pub palette_open: bool,
    pub palette_query: String,
    pub palette_focus: FocusHandle,
    pub palette_sel: usize,
    pub palette_scroll: ScrollHandle,

    // Motion tab
    pub motion_event: MotionEvent,
    pub ease_target_workspace: bool,
    pub custom_bezier_draft: String,
    pub motion_speed: f64,
    pub ghost_curve: Option<Easing>,
    pub anim_running: bool,
    pub anim_start: Instant,
    pub anim_t: f64,
    pub drawer_motion_time: bool,
    pub drawer_motion_gpu: bool,

    // Layout tab
    pub layout_single: bool,
    pub layout_vertical: bool,
    pub drawer_layout_scroll: bool,
    pub drawer_layout_master: bool,
    pub drawer_layout_ws: bool,
    pub drawer_layout_bars: bool,
    pub drawer_scratchpads: bool,
    pub drawer_adv_tables: bool,
    pub new_col_width: String,
    pub new_sp_name: String,
    pub new_sp_proc: String,
    pub new_sp_launch: String,

    // Surfaces tab
    pub surf_focused_left: bool,
    pub drawer_shadows: bool,
    pub drawer_stack_bars: bool,
    pub drawer_alt_borders: bool,
    pub drawer_bar_compat: bool,
    pub drawer_overview: bool,
    pub new_trusted_client: String,

    // Displays tab
    pub displays: Vec<DisplayInfo>,
    pub displays_live: bool,
    pub mon_sel: usize,
    pub identify_until: Option<Instant>,

    // Input tab
    pub new_tiled_preset: String,
    pub new_float_preset: String,
    pub drawer_gestures: bool,
    pub drawer_exec_once: bool,
    pub new_gesture_trigger: String,
    pub new_gesture_cmd: String,
    pub new_exec_once: String,

    // Shortcuts tab
    pub default_shortcuts: Vec<ShortcutEntry>,
    pub sc_style: LayoutStyle,
    pub sc_cat: ShortcutCat,
    pub sc_query: String,
    pub sc_hovered: Option<usize>,
    pub sc_recording: Option<usize>,
    pub sc_capture: Option<KeyCapture>,
    pub sc_hint: Option<&'static str>,
    sc_capture_seq: u64,
    pub sc_conflict: Option<(usize, String, String)>,
    pub sc_row_chords: BTreeMap<usize, String>,
    pub sc_cleared_rows: HashSet<usize>,
    instance_guard: Arc<SingleInstanceGuard>,
    hwnd_registered: bool,
    pub sc_custom_open: bool,
    pub ck_keys: String,
    pub ck_cmd: String,
    pub ck_scope: u8,

    // Rules tab
    pub rule_edit_idx: Option<usize>,
    pub rule_width_draft: String,
    pub rule_height_draft: String,
    pub rule_test_proc: String,
    pub rule_test_title: String,

    // TOML tab & caches
    pub toml_diff_mode: bool,
    pub toml_validation: Option<Result<String, String>>,
    pub drawer_imports: bool,
    pub new_import: String,
    pub new_opt_import: String,
    pub startup_enabled: Option<bool>,
    pub startup_error: Option<String>,
    startup_loading: bool,
    startup_dirty: bool,
    save_seq: u64,
    cached_diff_for: Option<motionwm::config::MotionConfig>,
    cached_diff_baseline: String,
    cached_diff_count: usize,
    pub cached_diff_lines: Vec<DiffLine>,
    pub cached_full_toml: String,
    // Editable draft strings for SizeAmount fields so partial input isn't discarded
    pub sp_width_draft: String,
    pub sp_height_draft: String,
    pub step_tiled_draft: String,
    pub step_float_draft: String,
    pub step_move_draft: String,
}

impl SettingsApp {
    pub fn new(
        config_path: PathBuf,
        instance_guard: Arc<SingleInstanceGuard>,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = ConfigStore::load(config_path);
        let sc_style = store.config.layout.style;
        let (displays, displays_live) = match inspect_displays(store.config.gap_config()) {
            Ok(report) if !report.displays.is_empty() => (report.displays, true),
            _ => (fallback_displays(), false),
        };
        let now = Instant::now();
        let eff_mode = if store.config.layout.style == LayoutStyle::Niri {
            LayoutMode::Scrolling
        } else {
            store.config.layout.default_mode
        };
        let auto_play = store.config.motion.enabled;
        let init_sh_op = if store.config.appearance.shadows_enabled {
            store.config.appearance.focused_shadow_opacity as f32
        } else {
            0.0
        };
        let layout_anim = LayoutAnimState::new(
            layout_preview_rects(eff_mode, false),
            store.config.gaps.inner_logical_px,
            store.config.gaps.outer_logical_px,
            (eff_mode as u8, false, false),
        );
        let surface_anim = SurfaceAnimState::new(
            true,
            store.config.appearance.focused_opacity,
            store.config.appearance.unfocused_opacity,
            store.config.appearance.effective_border_radius_logical_px(),
            store.config.appearance.border_width,
            init_sh_op,
        );

        Self {
            sp_width_draft: store.config.scratchpad.special_width.to_string(),
            sp_height_draft: store.config.scratchpad.special_height.to_string(),
            step_tiled_draft: store
                .config
                .input
                .tiled_resize_step
                .map(|s| s.to_string())
                .unwrap_or_default(),
            step_float_draft: store
                .config
                .input
                .floating_resize_step
                .map(|s| s.to_string())
                .unwrap_or_default(),
            step_move_draft: store
                .config
                .input
                .floating_move_step
                .map(|s| s.to_string())
                .unwrap_or_default(),
            custom_bezier_draft: store
                .config
                .motion
                .window_easing
                .bezier_points()
                .map(|_| store.config.motion.window_easing.to_string())
                .unwrap_or_default(),
            startup_enabled: None,
            startup_error: None,
            startup_loading: false,
            startup_dirty: false,
            save_seq: 0,
            cached_diff_for: Some(store.config.clone()),
            cached_diff_baseline: store.baseline_toml.clone(),
            cached_diff_count: 0,
            cached_diff_lines: Vec::new(),
            cached_full_toml: store
                .current_toml()
                .unwrap_or_else(|e| format!("# Serialization error: {e}")),
            store,
            is_light: false,
            active_tab: Tab::Motion,
            root_focus: cx.focus_handle(),
            field_focuses: HashMap::new(),
            active_slider: None,
            nav_y_tw: Tween::settled(Self::nav_row_y(Tab::Motion)),
            nav_corner_tw: Tween::settled(7.0),
            pane_tw: Tween {
                from: 0.0,
                to: 1.0,
                start: now,
                dur_ms: 210.0,
                overshoot: false,
            },
            save_bar_tw: Tween::settled(0.0),
            palette_tw: Tween::settled(0.0),
            toast_tw: Tween::settled(0.0),
            toggles: ToggleAnims::default(),
            layout_anim,
            surface_anim,
            curve_scrubbing: false,
            toast_state: None,
            toast_seq: 0,
            palette_open: false,
            palette_query: String::new(),
            palette_focus: cx.focus_handle(),
            palette_sel: 0,
            palette_scroll: ScrollHandle::new(),
            motion_event: MotionEvent::Open,
            ease_target_workspace: false,
            motion_speed: 1.0,
            ghost_curve: None,
            anim_running: auto_play,
            anim_start: now,
            anim_t: if auto_play { 0.0 } else { 1.0 },
            drawer_motion_time: false,
            drawer_motion_gpu: false,
            layout_single: false,
            layout_vertical: false,
            drawer_layout_scroll: false,
            drawer_layout_master: false,
            drawer_layout_ws: false,
            drawer_layout_bars: false,
            drawer_scratchpads: false,
            drawer_adv_tables: false,
            new_col_width: String::new(),
            new_sp_name: String::new(),
            new_sp_proc: String::new(),
            new_sp_launch: String::new(),
            surf_focused_left: true,
            drawer_shadows: false,
            drawer_stack_bars: false,
            drawer_alt_borders: false,
            drawer_bar_compat: false,
            drawer_overview: false,
            new_trusted_client: String::new(),
            displays,
            displays_live,
            mon_sel: 0,
            identify_until: None,
            new_tiled_preset: String::new(),
            new_float_preset: String::new(),
            drawer_gestures: false,
            drawer_exec_once: false,
            new_gesture_trigger: String::new(),
            new_gesture_cmd: String::new(),
            new_exec_once: String::new(),
            default_shortcuts: default_shortcuts(),
            sc_style,
            sc_cat: ShortcutCat::All,
            sc_query: String::new(),
            sc_hovered: None,
            sc_recording: None,
            sc_capture: None,
            sc_hint: None,
            sc_capture_seq: 0,
            sc_conflict: None,
            sc_row_chords: BTreeMap::new(),
            sc_cleared_rows: HashSet::new(),
            instance_guard,
            hwnd_registered: false,
            sc_custom_open: false,
            ck_keys: String::new(),
            ck_cmd: String::new(),
            ck_scope: 0,
            rule_edit_idx: None,
            rule_width_draft: String::new(),
            rule_height_draft: String::new(),
            rule_test_proc: "Taskmgr".to_owned(),
            rule_test_title: String::new(),
            toml_diff_mode: false,
            toml_validation: None,
            drawer_imports: false,
            new_import: String::new(),
            new_opt_import: String::new(),
        }
    }

    pub fn sync_drafts_from_config(&mut self) {
        self.sp_width_draft = self.store.config.scratchpad.special_width.to_string();
        self.sp_height_draft = self.store.config.scratchpad.special_height.to_string();
        self.step_tiled_draft = self
            .store
            .config
            .input
            .tiled_resize_step
            .map(|s| s.to_string())
            .unwrap_or_default();
        self.step_float_draft = self
            .store
            .config
            .input
            .floating_resize_step
            .map(|s| s.to_string())
            .unwrap_or_default();
        self.step_move_draft = self
            .store
            .config
            .input
            .floating_move_step
            .map(|s| s.to_string())
            .unwrap_or_default();
        let active_ease = if self.ease_target_workspace {
            self.store.config.motion.workspace_easing
        } else {
            self.store.config.motion.window_easing
        };
        self.custom_bezier_draft = active_ease
            .bezier_points()
            .map(|_| active_ease.to_string())
            .unwrap_or_default();
        self.sync_rule_drafts();
        self.cached_diff_for = None;
        self.sc_row_chords.clear();
        self.sc_cleared_rows.clear();
    }

    pub fn sync_rule_drafts(&mut self) {
        if let Some(idx) = self.rule_edit_idx
            && let Some(rule) = self.store.config.rules.get(idx)
        {
            self.rule_width_draft = rule
                .effects
                .width
                .map(|w| w.to_string())
                .unwrap_or_default();
            self.rule_height_draft = rule
                .effects
                .height
                .map(|h| h.to_string())
                .unwrap_or_default();
        } else {
            self.rule_width_draft.clear();
            self.rule_height_draft.clear();
        }
    }

    pub fn refresh_startup_async(&mut self, cx: &mut Context<Self>) {
        if self.startup_loading {
            // Queue a follow-up refresh so an in-flight query never leaves stale state.
            self.startup_dirty = true;
            return;
        }
        self.startup_loading = true;
        self.startup_dirty = false;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async { crate::startup::is_startup_enabled() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.startup_loading = false;
                if this.startup_dirty {
                    this.refresh_startup_async(cx);
                    return;
                }
                match result {
                    Ok(enabled) => {
                        this.startup_enabled = Some(enabled);
                        this.startup_error = None;
                    }
                    Err(err) => {
                        this.startup_enabled = None;
                        this.startup_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Y offset of each tab row inside the sidebar nav column (32px header, 34px row, 2px gap).
    const fn nav_row_y(tab: Tab) -> f32 {
        match tab {
            Tab::Motion => 34.0,
            Tab::Layout => 70.0,
            Tab::Surfaces => 106.0,
            Tab::Displays => 174.0,
            Tab::Input => 210.0,
            Tab::Shortcuts => 246.0,
            Tab::Rules => 282.0,
            Tab::Toml => 318.0,
            Tab::About => 386.0,
        }
    }

    pub fn switch_tab(&mut self, tab: Tab) {
        if self.active_tab == tab {
            return;
        }
        let now = Instant::now();
        self.active_tab = tab;
        self.stop_shortcut_capture();
        self.nav_y_tw.set(Self::nav_row_y(tab), 240.0, true, now);
        self.nav_corner_tw = Tween {
            from: 14.0,
            to: 7.0,
            start: now,
            dur_ms: 240.0,
            overshoot: false,
        };
        self.pane_tw = Tween {
            from: 0.0,
            to: 1.0,
            start: now,
            dur_ms: 200.0,
            overshoot: false,
        };
        if tab == Tab::Motion {
            self.anim_start = now;
            self.anim_t = if self.store.config.motion.enabled {
                0.0
            } else {
                1.0
            };
            self.anim_running = self.store.config.motion.enabled;
        }
        if tab == Tab::About {
            self.startup_dirty = true;
        }
        // Refresh cached startup state off-thread when opening About.
        // Note: callers pass `cx` via `switch_tab_cx` when available; render triggers it if None.
    }

    pub fn stop_shortcut_capture(&mut self) {
        self.sc_capture_seq = self.sc_capture_seq.wrapping_add(1);
        self.sc_capture = None;
        self.sc_recording = None;
        self.sc_hint = None;
    }

    pub fn start_shortcut_capture(&mut self, eid: usize, cx: &mut Context<Self>) {
        self.stop_shortcut_capture();
        self.sc_recording = Some(eid);
        self.sc_conflict = None;
        self.sc_hint = None;
        let hwnd =
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize };
        let cap = match KeyCapture::start(hwnd) {
            Ok(cap) => cap,
            Err(_) => {
                self.toast("Global capture unavailable; using window keys", false, cx);
                return;
            }
        };
        let seq = self.sc_capture_seq;
        self.sc_capture = Some(cap);
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
                let keep_going = weak
                    .update(cx, |this, cx| this.poll_shortcut_capture(seq, cx))
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll_shortcut_capture(&mut self, seq: u64, cx: &mut Context<Self>) -> bool {
        if self.sc_capture_seq != seq {
            return false;
        }
        let Some(cap) = &self.sc_capture else {
            return false;
        };
        let mut events = Vec::new();
        while let Some(ev) = cap.poll() {
            events.push(ev);
        }
        if events.is_empty() {
            return true;
        }
        for ev in events {
            match ev {
                CaptureEvent::Hint(msg) => {
                    self.sc_hint = Some(msg);
                    cx.notify();
                }
                CaptureEvent::Cancelled | CaptureEvent::LostFocus => {
                    self.stop_shortcut_capture();
                    cx.notify();
                    return false;
                }
                CaptureEvent::Cleared => {
                    if let Some(eid) = self.sc_recording
                        && let Some(target) =
                            self.default_shortcuts.iter().find(|e| e.id == eid).cloned()
                    {
                        let cur_res = resolve_shortcuts_with_state(
                            &self.store.config,
                            self.sc_style,
                            &self.default_shortcuts,
                            &self.sc_row_chords,
                            &self.sc_cleared_rows,
                        );
                        let prev = cur_res.get(&target.id).and_then(Option::as_deref);
                        rebind_shortcut_from(
                            &mut self.store.config,
                            self.sc_style,
                            &self.default_shortcuts,
                            &target,
                            prev,
                            None,
                        );
                        self.sc_row_chords.remove(&target.id);
                        self.sc_cleared_rows.insert(target.id);
                        self.toast("Shortcut unbound", false, cx);
                    }
                    self.stop_shortcut_capture();
                    cx.notify();
                    return false;
                }
                CaptureEvent::Recorded(chord) => {
                    if let Some(eid) = self.sc_recording
                        && let Some(target) =
                            self.default_shortcuts.iter().find(|e| e.id == eid).cloned()
                    {
                        let cur_res = resolve_shortcuts_with_state(
                            &self.store.config,
                            self.sc_style,
                            &self.default_shortcuts,
                            &self.sc_row_chords,
                            &self.sc_cleared_rows,
                        );
                        if let Some((_, desc)) = find_conflict_with_resolved(
                            &self.store.config,
                            self.sc_style,
                            &self.default_shortcuts,
                            &cur_res,
                            &chord,
                            target.id,
                        ) {
                            self.sc_conflict = Some((eid, chord, desc));
                        } else {
                            let prev = cur_res.get(&target.id).and_then(Option::as_deref);
                            rebind_shortcut_from(
                                &mut self.store.config,
                                self.sc_style,
                                &self.default_shortcuts,
                                &target,
                                prev,
                                Some(&chord),
                            );
                            self.sc_cleared_rows.remove(&target.id);
                            self.sc_row_chords.insert(target.id, chord.clone());
                            self.toast(format!("Bound to {chord}"), false, cx);
                        }
                    }
                    self.stop_shortcut_capture();
                    cx.notify();
                    return false;
                }
            }
        }
        true
    }

    pub fn anim_toggle(&mut self, id: &str, checked: bool, _cx: &mut Context<Self>) -> f32 {
        self.toggles.value(id, checked, Instant::now())
    }

    pub fn focus_for(&mut self, key: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.field_focuses
            .entry(key.to_owned())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub fn refresh_displays(&mut self) {
        match inspect_displays(self.store.config.gap_config()) {
            Ok(report) if !report.displays.is_empty() => {
                self.displays = report.displays;
                self.displays_live = true;
            }
            _ => {
                self.displays = fallback_displays();
                self.displays_live = false;
            }
        }
        if self.mon_sel >= self.displays.len() {
            self.mon_sel = 0;
        }
    }

    pub fn toast(&mut self, msg: impl Into<String>, is_err: bool, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast_state = Some((msg.into(), is_err, seq));
        self.toast_tw = Tween {
            from: 0.0,
            to: 1.0,
            start: Instant::now(),
            dur_ms: 190.0,
            overshoot: false,
        };
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2600))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.toast_state.as_ref().is_some_and(|s| s.2 == seq) {
                    this.toast_state = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn replay_motion(&mut self, cx: &mut Context<Self>) {
        let dur = tabs::motion::active_event_dur(self);
        if !self.store.config.motion.enabled || dur == 0 {
            self.anim_t = 1.0;
            self.anim_running = false;
        } else {
            self.anim_start = Instant::now();
            self.anim_t = 0.0;
            self.anim_running = true;
        }
        cx.notify();
    }

    pub fn add_column_width(&mut self, raw: &str, cx: &mut Context<Self>) {
        let cleaned = raw.trim().trim_end_matches('%');
        match cleaned
            .parse::<f64>()
            .map_err(|e| e.to_string())
            .and_then(ColumnPercent::try_from)
        {
            Ok(val) => {
                self.store.config.layout.column_widths.push(val);
                self.store
                    .config
                    .layout
                    .column_widths
                    .sort_by_key(|v| v.share());
                self.store
                    .config
                    .layout
                    .column_widths
                    .dedup_by_key(|v| v.share());
                self.new_col_width.clear();
            }
            Err(_) => self.toast("Enter a width between 10 and 100%", true, cx),
        }
    }

    fn validate_size_drafts(&self) -> Result<(), String> {
        use motionwm::config::SizeAmount;
        let required = [
            ("Overlay width", self.sp_width_draft.trim()),
            ("Overlay height", self.sp_height_draft.trim()),
        ];
        for (label, raw) in required {
            if raw.is_empty() || SizeAmount::parse_str(raw).is_err() {
                return Err(format!(
                    "Invalid {label} '{raw}' — enter a size like 88% or 1200px before saving."
                ));
            }
        }
        let optional = [
            ("Custom tiled resize step", self.step_tiled_draft.trim()),
            ("Custom floating resize step", self.step_float_draft.trim()),
            ("Custom floating move step", self.step_move_draft.trim()),
        ];
        for (label, raw) in optional {
            if !raw.is_empty() && SizeAmount::parse_str(raw).is_err() {
                return Err(format!(
                    "Invalid {label} '{raw}' — leave blank or enter a size like 40px or 10%."
                ));
            }
        }
        if self.rule_edit_idx.is_some() {
            for (label, raw) in [
                ("Rule width", self.rule_width_draft.trim()),
                ("Rule height", self.rule_height_draft.trim()),
            ] {
                if !raw.is_empty() && SizeAmount::parse_str(raw).is_err() {
                    return Err(format!(
                        "Invalid {label} '{raw}' — leave blank or enter a size like 60% or 960px."
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn run_validate(&mut self, cx: &mut Context<Self>) {
        self.save_seq = self.save_seq.wrapping_add(1);
        if let Err(err) = self.validate_size_drafts() {
            self.toml_validation = Some(Err(err.clone()));
            self.toast(err, true, cx);
            return;
        }
        match self.store.validate() {
            Ok(report) => {
                let msg = format!(
                    "Valid config — {} rule(s), {} binding(s), {} import(s)",
                    report.config.rules.len(),
                    report.binding_count,
                    report.imported_files.len()
                );
                self.toml_validation = Some(Ok(msg.clone()));
                self.toast(msg, false, cx);
            }
            Err(err) => {
                self.toml_validation = Some(Err(err.clone()));
                self.toast("Validation failed — see Config tab", true, cx);
            }
        }
    }

    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save_seq = self.save_seq.wrapping_add(1);
        let seq = self.save_seq;
        if let Err(err) = self.validate_size_drafts() {
            self.toml_validation = Some(Err(err.clone()));
            self.toast(err, true, cx);
            return;
        }
        let imports_changed = self.store.baseline.imports != self.store.config.imports
            || self.store.baseline.optional_imports != self.store.config.optional_imports;
        match self.store.write_validated() {
            Ok((path, sha256, warn_suffix)) => {
                if imports_changed {
                    self.sync_drafts_from_config();
                }
                self.cached_diff_for = Some(self.store.config.clone());
                self.cached_diff_baseline = self.store.baseline_toml.clone();
                self.cached_diff_count = 0;
                self.cached_diff_lines.clear();
                self.cached_full_toml = self
                    .store
                    .current_toml()
                    .unwrap_or_else(|e| format!("# Serialization error: {e}"));
                self.toml_validation =
                    Some(Ok("Saved to disk — reloading live session…".to_owned()));
                self.toast("Saved to disk — reloading…", false, cx);
                cx.spawn(async move |weak, cx| {
                    let msg =
                        cx.background_executor()
                            .spawn(async move {
                                crate::store::send_reload_ipc(path, sha256, &warn_suffix)
                            })
                            .await;
                    let _ = weak.update(cx, |this, cx| {
                        // Drop stale reload results after a newer save or validation.
                        if this.save_seq == seq {
                            this.toml_validation = Some(Ok(msg.clone()));
                            this.toast(msg, false, cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Err(err) => {
                self.toml_validation = Some(Err(err));
                self.switch_tab(Tab::Toml);
                self.toast("Could not save — fix error shown above", true, cx);
            }
        }
    }

    pub fn jump_to_palette(&mut self, entry: &PaletteEntry) {
        self.switch_tab(entry.tab);
        match entry.open_drawer {
            Some("motion_time") => self.drawer_motion_time = true,
            Some("motion_gpu") => self.drawer_motion_gpu = true,
            Some("layout_scroll") => self.drawer_layout_scroll = true,
            Some("layout_master") => self.drawer_layout_master = true,
            Some("layout_ws") => self.drawer_layout_ws = true,
            Some("layout_bars") => self.drawer_layout_bars = true,
            Some("scratchpads") => self.drawer_scratchpads = true,
            Some("adv_tables") => self.drawer_adv_tables = true,
            Some("shadows") => self.drawer_shadows = true,
            Some("stack_bars") => self.drawer_stack_bars = true,
            Some("alt_borders") => self.drawer_alt_borders = true,
            Some("bar_compat") => self.drawer_bar_compat = true,
            Some("overview") => self.drawer_overview = true,
            Some("gestures") => self.drawer_gestures = true,
            Some("exec_once") => self.drawer_exec_once = true,
            Some("imports") => self.drawer_imports = true,
            _ => {}
        }
        self.palette_open = false;
        self.palette_query.clear();
        self.palette_sel = 0;
    }

    fn advance_motion(&mut self) {
        if !self.anim_running {
            return;
        }
        let dur_ms = if self.store.config.motion.enabled {
            tabs::motion::active_event_dur(self)
        } else {
            0
        };
        if dur_ms == 0 {
            self.anim_t = 1.0;
            self.anim_running = false;
        } else {
            let elapsed = self.anim_start.elapsed().as_secs_f64() * 1000.0 * self.motion_speed;
            let t_norm = (elapsed / dur_ms as f64).clamp(0.0, 1.0);
            self.anim_t = t_norm;
            if t_norm >= 1.0 {
                self.anim_running = false;
            }
        }
    }

    fn any_animating(&self, now: Instant) -> bool {
        self.anim_running
            || self.nav_y_tw.is_active(now)
            || self.nav_corner_tw.is_active(now)
            || self.pane_tw.is_active(now)
            || self.save_bar_tw.is_active(now)
            || self.palette_tw.is_active(now)
            || self.toast_tw.is_active(now)
            || self.toggles.any_active(now)
            || self.layout_anim.is_active(now)
            || self.surface_anim.is_active(now)
    }
}

impl Render for SettingsApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.hwnd_registered {
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            if !fg.is_invalid() {
                let mut pid = 0u32;
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                        fg,
                        Some(&mut pid),
                    );
                }
                if pid == std::process::id() {
                    self.instance_guard.set_window_hwnd(fg.0 as isize);
                    self.hwnd_registered = true;
                }
            }
        }
        let now = Instant::now();
        self.advance_motion();

        if self.active_tab == Tab::About
            && ((self.startup_enabled.is_none() && self.startup_error.is_none())
                || self.startup_dirty)
            && !self.startup_loading
        {
            self.refresh_startup_async(cx);
        }

        // Cache diff lines, count, and full TOML so animation frames never
        // re-serialize, re-parse, or rebuild the LCS matrix.
        if self.cached_diff_for.as_ref() != Some(&self.store.config)
            || self.cached_diff_baseline != self.store.baseline_toml
        {
            self.cached_full_toml = self
                .store
                .current_toml()
                .unwrap_or_else(|e| format!("# Serialization error: {e}"));
            if self.store.is_dirty() {
                let lines = self.store.diff_lines();
                let changed = lines
                    .iter()
                    .filter(|l| !matches!(l.kind, DiffKind::Context))
                    .count();
                self.cached_diff_count = changed.max(1);
                self.cached_diff_lines = lines;
            } else {
                self.cached_diff_count = 0;
                self.cached_diff_lines.clear();
            }
            self.cached_diff_for = Some(self.store.config.clone());
            self.cached_diff_baseline = self.store.baseline_toml.clone();
        }
        let dirty_count = self.cached_diff_count;
        self.save_bar_tw
            .set(if dirty_count > 0 { 1.0 } else { 0.0 }, 190.0, false, now);

        let t = Theme::for_mode(self.is_light);
        let sidebar = render_sidebar(self, &t, cx);
        let active_tab = self.active_tab;
        let pane: AnyElement = match active_tab {
            Tab::Motion => tabs::motion::render(self, &t, window, cx),
            Tab::Layout => tabs::layout::render(self, &t, window, cx),
            Tab::Surfaces => tabs::surfaces::render(self, &t, window, cx),
            Tab::Displays => tabs::displays::render(self, &t, window, cx),
            Tab::Input => tabs::input::render(self, &t, window, cx),
            Tab::Shortcuts => tabs::shortcuts::render(self, &t, window, cx),
            Tab::Rules => tabs::rules::render(self, &t, window, cx),
            Tab::Toml => tabs::toml_view::render(self, &t, window, cx),
            Tab::About => tabs::about::render(self, &t, window, cx),
        };

        let pane_p = ease_out_cubic(self.pane_tw.sample(now));
        let pane_wrap = div()
            .w_full()
            .pt(px((1.0 - pane_p) * 6.0))
            .opacity(pane_p)
            .child(pane);

        if self.any_animating(now) {
            window.request_animation_frame();
        }

        let e_key = cx.entity();
        let pf = self.palette_focus.clone();
        let rf_key = self.root_focus.clone();
        let save_p = self.save_bar_tw.sample(now);
        let toast_p = self.toast_tw.sample(now);
        let save_bar = render_save_bar(dirty_count, save_p, &t, cx);
        let toast_el = render_toast(self, dirty_count, toast_p, &t, cx);

        let mut root = div()
            .id("app-root")
            .track_focus(&self.root_focus)
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .bg(t.bg)
            .text_color(t.ink)
            .font_family(t.ui_family)
            .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                let ks = &ev.keystroke;
                if ks.modifiers.control && ks.key.eq_ignore_ascii_case("k") {
                    let mut opening = false;
                    e_key.update(cx, |this, cx| {
                        this.palette_open = !this.palette_open;
                        opening = this.palette_open;
                        this.palette_query.clear();
                        this.palette_sel = 0;
                        this.palette_scroll.scroll_to_item(0);
                        if this.palette_open {
                            this.palette_tw = Tween {
                                from: 0.0,
                                to: 1.0,
                                start: Instant::now(),
                                dur_ms: 170.0,
                                overshoot: false,
                            };
                        }
                        cx.notify();
                    });
                    if opening {
                        pf.focus(window, cx);
                    } else {
                        rf_key.focus(window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if ks.modifiers.control && ks.key.eq_ignore_ascii_case("s") {
                    e_key.update(cx, |this, cx| {
                        if this.store.is_dirty() {
                            this.save_now(cx);
                            cx.notify();
                        }
                    });
                    cx.stop_propagation();
                    return;
                }
                if ks.key.eq_ignore_ascii_case("escape") {
                    let rf = e_key.read(cx).root_focus.clone();
                    rf.focus(window, cx);
                    e_key.update(cx, |this, cx| {
                        if this.palette_open {
                            this.palette_open = false;
                            cx.notify();
                        } else if this.sc_recording.is_some() {
                            this.stop_shortcut_capture();
                            cx.notify();
                        }
                    });
                }
            })
            .child(sidebar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(render_titlebar(active_tab, &t))
                    .child(
                        div()
                            .id("main-scroll")
                            .flex_1()
                            .w_full()
                            .overflow_y_scroll()
                            .px(px(32.0))
                            .pt(px(12.0))
                            .pb(px(96.0))
                            .child(pane_wrap),
                    ),
            );

        if let Some(bar) = save_bar {
            root = root.child(bar);
        }
        if let Some(to) = toast_el {
            root = root.child(to);
        }
        if self.palette_open {
            let pal_p = self.palette_tw.sample(now);
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(pal_p)
                    .child(render_palette(self, &t, window, cx)),
            );
        }
        root
    }
}

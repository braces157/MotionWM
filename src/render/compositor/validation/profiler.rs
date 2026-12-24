use std::collections::HashMap;

const NS_PER_MS: u64 = 1_000_000;

/// Client rendering engine hint used to seed repaint protection before enough live
/// samples accumulate; live evidence from actual frames always overrides the seed.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum ClientEngineHint {
    #[default]
    Unknown,
    /// Native Win32 / Rust / GPU-direct client (fast single-stage repaint unless proven slow).
    NativeFast,
    /// Chromium / Electron / CEF (`Chrome_WidgetWin_*`) multi-stage compositor client.
    ChromiumElectron,
    /// Windows Terminal. It repaints fast, but its dark background can look
    /// like a blank frame.
    Terminal,
}

impl ClientEngineHint {
    /// Classifies a Win32 window class name without reading any private window titles.
    pub fn from_window_class(class_name: &str) -> Self {
        if class_name.starts_with("Chrome_WidgetWin_")
            || class_name.starts_with("CefBrowserWindow")
            || class_name.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND")
        {
            Self::ChromiumElectron
        } else if class_name == "CASCADIA_HOSTING_WINDOW_CLASS" {
            Self::Terminal
        } else if !class_name.is_empty() {
            Self::NativeFast
        } else {
            Self::Unknown
        }
    }
}

/// Transition category tracked separately per process so fast divider tweaks do not
/// distort learned timings for expensive mixed-DPI transfers or aspect-ratio reshapes.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum TransitionCategory {
    #[default]
    SmallAdjustment,
    SplitToFull,
    LayoutReshape,
    WorkspaceRestore,
    MonitorDpiTransfer,
    RapidReversal,
}

/// Learned per-category paint latency (measured from placement to first valid painted frame,
/// strictly excluding policy stability/reversal wait).
#[derive(Clone, Copy, Debug)]
pub struct CategoryRepaintStats {
    pub ewma_paint_ms: f64,
    pub max_paint_ms: f64,
    pub samples: u32,
}

impl Default for CategoryRepaintStats {
    fn default() -> Self {
        Self {
            ewma_paint_ms: 85.0,
            max_paint_ms: 85.0,
            samples: 0,
        }
    }
}

/// Learned per-application repaint characteristics used for adaptive timing.
#[derive(Clone, Copy, Debug)]
pub struct AppRepaintStats {
    pub engine_hint: ClientEngineHint,
    pub ewma_repaint_ms: f64,
    pub max_observed_ms: f64,
    pub baseline_edge_density: f32,
    pub transient_count: u32,
    pub blank_pane_count: u32,
    /// Exponentially decayed instability scores (decay on clean frames, rise on failures).
    pub transient_score: f32,
    pub blank_score: f32,
    pub consecutive_fast_clean: u32,
    pub post_handoff_failures: u32,
    pub samples: u32,
    pub is_transparent: bool,
}

impl Default for AppRepaintStats {
    fn default() -> Self {
        Self {
            engine_hint: ClientEngineHint::Unknown,
            ewma_repaint_ms: 85.0,
            max_observed_ms: 85.0,
            baseline_edge_density: 0.0,
            transient_count: 0,
            blank_pane_count: 0,
            transient_score: 0.0,
            blank_score: 0.0,
            consecutive_fast_clean: 0,
            post_handoff_failures: 0,
            samples: 0,
            is_transparent: false,
        }
    }
}

/// Adaptive per-process & per-transition-category repaint profiler so native Rust/Win32
/// apps stay fast while slow multi-stage Electron/Chromium apps receive targeted protection.
#[derive(Default)]
pub struct AppRepaintProfiler {
    by_pid: HashMap<u32, AppRepaintStats>,
    by_category: HashMap<(u32, TransitionCategory), CategoryRepaintStats>,
}

impl AppRepaintProfiler {
    pub fn stats(&self, pid: u32) -> AppRepaintStats {
        self.by_pid.get(&pid).copied().unwrap_or_default()
    }

    pub fn category_stats(&self, pid: u32, category: TransitionCategory) -> CategoryRepaintStats {
        self.by_category
            .get(&(pid, category))
            .copied()
            .unwrap_or_else(|| {
                let base = self.stats(pid);
                CategoryRepaintStats {
                    ewma_paint_ms: base.ewma_repaint_ms,
                    max_paint_ms: base.max_observed_ms,
                    samples: 0,
                }
            })
    }

    /// Seeds client engine identity (e.g. `ChromiumElectron` from `Chrome_WidgetWin_*`).
    /// Never overwrites an already-set specific hint with `Unknown`.
    pub fn set_client_engine_hint(&mut self, pid: u32, hint: ClientEngineHint) {
        if pid == 0 || hint == ClientEngineHint::Unknown {
            return;
        }
        let entry = self.by_pid.entry(pid).or_default();
        if entry.engine_hint == ClientEngineHint::Unknown
            || hint == ClientEngineHint::ChromiumElectron
        {
            entry.engine_hint = hint;
        }
    }

    pub fn record_settled_frame(
        &mut self,
        pid: u32,
        repaint_ms: f64,
        interior_edge_density: f32,
        saw_transient: bool,
        saw_blank_pane: bool,
    ) {
        self.record_paint_sample(
            pid,
            TransitionCategory::SplitToFull,
            repaint_ms,
            interior_edge_density,
            saw_transient,
            saw_blank_pane,
            false,
        );
    }

    /// Records actual measured client paint latency (excluding policy dwell wait) for a
    /// `(pid, category)` pair and updates decayed instability scores so historical blips
    /// fade out when an application consistently paints cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn record_paint_sample(
        &mut self,
        pid: u32,
        category: TransitionCategory,
        client_paint_ms: f64,
        interior_edge_density: f32,
        saw_transient: bool,
        saw_blank_pane: bool,
        observed_transparent: bool,
    ) {
        let clamped_ms = client_paint_ms.clamp(8.0, 900.0);
        let entry = self.by_pid.entry(pid).or_default();
        if entry.samples == 0 {
            entry.ewma_repaint_ms = clamped_ms;
            entry.max_observed_ms = clamped_ms;
            entry.baseline_edge_density = interior_edge_density;
        } else {
            // Do not let routine SmallAdjustment samples drag down the global EWMA of an
            // app that repaints slowly on large growths/DPI changes.
            let weight = if category == TransitionCategory::SmallAdjustment {
                0.15
            } else {
                0.30
            };
            entry.ewma_repaint_ms = entry.ewma_repaint_ms * (1.0 - weight) + clamped_ms * weight;
            // Decay peak gently so a single ancient spike does not freeze ceilings forever.
            entry.max_observed_ms = (entry.max_observed_ms * 0.96).max(clamped_ms);
            if interior_edge_density > 0.0 {
                entry.baseline_edge_density =
                    entry.baseline_edge_density * 0.7 + interior_edge_density * 0.3;
            }
        }
        entry.samples = entry.samples.saturating_add(1);
        if observed_transparent {
            entry.is_transparent = true;
        }
        // Decayed instability scores: clean frames decay past flakiness; bad frames raise it.
        entry.transient_score = if saw_transient {
            entry.transient_count = entry.transient_count.saturating_add(1);
            (entry.transient_score * 0.80 + 1.0).min(4.0)
        } else {
            entry.transient_score * 0.80
        };
        entry.blank_score = if saw_blank_pane {
            entry.blank_pane_count = entry.blank_pane_count.saturating_add(1);
            (entry.blank_score * 0.80 + 1.0).min(4.0)
        } else {
            entry.blank_score * 0.80
        };
        if !saw_transient && !saw_blank_pane && clamped_ms <= 90.0 {
            entry.consecutive_fast_clean = entry.consecutive_fast_clean.saturating_add(1);
        } else {
            entry.consecutive_fast_clean = 0;
        }

        let cat = self.by_category.entry((pid, category)).or_default();
        if cat.samples == 0 {
            cat.ewma_paint_ms = clamped_ms;
            cat.max_paint_ms = clamped_ms;
        } else {
            cat.ewma_paint_ms = cat.ewma_paint_ms * 0.7 + clamped_ms * 0.3;
            cat.max_paint_ms = (cat.max_paint_ms * 0.95).max(clamped_ms);
        }
        cat.samples = cat.samples.saturating_add(1);
    }

    /// Records a late incomplete/blank frame observed shortly AFTER native handoff so
    /// subsequent transitions for `(pid, category)` increase protection automatically.
    pub fn record_post_handoff_failure(&mut self, pid: u32, category: TransitionCategory) {
        if pid == 0 {
            return;
        }
        let entry = self.by_pid.entry(pid).or_default();
        entry.post_handoff_failures = entry.post_handoff_failures.saturating_add(1);
        entry.blank_pane_count = entry.blank_pane_count.saturating_add(1);
        entry.blank_score = (entry.blank_score + 1.5).min(4.0);
        entry.transient_score = (entry.transient_score + 1.0).min(4.0);
        entry.consecutive_fast_clean = 0;
        let cat = self.by_category.entry((pid, category)).or_default();
        cat.ewma_paint_ms = cat.ewma_paint_ms.max(220.0);
        cat.max_paint_ms = cat.max_paint_ms.max(360.0);
    }

    pub fn remove_pid(&mut self, pid: u32) {
        self.by_pid.remove(&pid);
        self.by_category.retain(|&(p, _), _| p != pid);
    }

    /// Computes the adaptive reversal stale-frame guard (in 100 ns QPC ticks) for `pid`.
    ///
    /// Never uses an unconditional 32 ms shortcut for unstable or multi-stage Chromium/
    /// Electron clients: observing an intermediate transient/blank frame on an unstable
    /// client is evidence of multi-stage instability and retains an adaptive post-transient
    /// confirmation window, while demonstrably fast native apps keep their low-latency path.
    pub fn reversal_guard_100ns(
        &self,
        pid: u32,
        adaptive_enabled: bool,
        saw_transient: bool,
        content_changed: bool,
    ) -> i64 {
        if !adaptive_enabled {
            return 65 * 10_000;
        }
        let st = self.stats(pid);
        let rev_cat = self.category_stats(pid, TransitionCategory::RapidReversal);
        let eff_ewma = if rev_cat.samples > 0 {
            st.ewma_repaint_ms.max(rev_cat.ewma_paint_ms)
        } else {
            st.ewma_repaint_ms
        };
        let is_multi_stage = self.is_multi_stage_app(pid);
        if is_multi_stage {
            // Observing a transient bad/narrow/blank frame on a multi-stage client is
            // evidence of active resize instability (never proof that all remaining stages
            // are done). Keep an evidence-based guard scaled to learned paint latency.
            let ms = if saw_transient {
                (eff_ewma * 0.90).clamp(240.0, 420.0) as i64
            } else {
                (eff_ewma * 1.45).clamp(320.0, 520.0) as i64
            };
            return ms * 10_000;
        }
        // Demonstrably fast native app (not multi-stage / not Chromium-seeded).
        if st.samples >= 2 && eff_ewma <= 75.0 && st.blank_score < 0.25 {
            let ms = if saw_transient {
                48
            } else if content_changed {
                55
            } else {
                75
            };
            return ms * 10_000;
        }
        if saw_transient {
            // Unknown app that just emitted a transient bad frame: treat cautiously.
            return 180 * 10_000;
        }
        if content_changed && st.engine_hint == ClientEngineHint::NativeFast {
            return 65 * 10_000;
        }
        240 * 10_000
    }

    /// Returns `true` for apps seeded as Chromium/Electron (unless overridden by >= 3
    /// consecutive fast clean repaints) or empirically observed to paint slowly / in stages.
    pub fn is_multi_stage_app(&self, pid: u32) -> bool {
        let st = self.stats(pid);
        let empirical_multi_stage =
            st.blank_score >= 0.25 || st.transient_score >= 0.40 || st.ewma_repaint_ms >= 130.0;
        if empirical_multi_stage {
            return true;
        }
        if st.engine_hint == ClientEngineHint::ChromiumElectron {
            // Seed conservatively until live evidence proves >= 3 consecutive fast clean repaints.
            return st.consecutive_fast_clean < 3;
        }
        false
    }

    /// Computes temporal stability dwell (100 ns QPC ticks) and minimum post-submit wait
    /// after an uncloaked resize or mixed-DPI change so multi-stage Electron/Chromium apps
    /// finish painting all secondary panes and `WM_DPICHANGED` re-layouts before handoff,
    /// while fast same-DPI native apps pay zero extra wait.
    pub fn stability_window_100ns(
        &self,
        pid: u32,
        saw_blank: bool,
        large_change: bool,
        was_uncloaked_resize: bool,
        dpi_changed: bool,
        saw_reflow_delta: bool,
    ) -> (i64, i64) {
        let st = self.stats(pid);
        let multi_stage = self.is_multi_stage_app(pid);
        let dpi_cat = self.category_stats(pid, TransitionCategory::MonitorDpiTransfer);
        let eff_dpi_ms = if dpi_cat.samples > 0 {
            dpi_cat.ewma_paint_ms.max(st.ewma_repaint_ms)
        } else {
            st.ewma_repaint_ms
        };
        let dwell_ms: i64 = if !large_change && !dpi_changed && !was_uncloaked_resize {
            if saw_blank && multi_stage { 65 } else { 32 }
        } else if dpi_changed {
            if saw_reflow_delta { 75 } else { 115 }
        } else if st.engine_hint == ClientEngineHint::NativeFast && !multi_stage {
            // Native single-swapchain apps (GPUI/Zed/Win32) commit resized frames atomically
            // once painted; confirm quickly without Electron multi-stage dwell overhead.
            24
        } else if saw_reflow_delta {
            60
        } else if saw_blank || (was_uncloaked_resize && multi_stage) {
            80
        } else {
            65
        };
        let min_elapsed_ms: i64 = if dpi_changed && !saw_reflow_delta {
            if !multi_stage && st.samples >= 2 && eff_dpi_ms <= 90.0 {
                // Fast native app on mixed-DPI: brief settle without slowing it to 350 ms.
                (eff_dpi_ms * 1.25).clamp(80.0, 180.0) as i64
            } else {
                // Wait past the 320 ms monitor transfer slide for WM_DPICHANGED to finish
                // rendering native-DPI UI (instead of accepting the 1.4x DWM-upscaled first frame).
                let learned = if st.samples > 0 {
                    eff_dpi_ms * 1.1
                } else {
                    380.0
                };
                let known = st.samples >= 2;
                learned.clamp(if known { 220.0 } else { 350.0 }, 500.0) as i64
            }
        } else if was_uncloaked_resize && !saw_reflow_delta && multi_stage {
            let restore_cat = self.category_stats(pid, TransitionCategory::WorkspaceRestore);
            let base = if restore_cat.samples > 0 {
                st.ewma_repaint_ms.max(restore_cat.ewma_paint_ms)
            } else {
                st.ewma_repaint_ms
            };
            (base * 0.60).clamp(150.0, 220.0) as i64
        } else {
            0
        };
        (dwell_ms * 10_000, min_elapsed_ms * 10_000)
    }

    /// Computes how long a `SuspectFlat` frame must stay quiescent (no new exposed-region
    /// change) before being accepted as a legitimate minimal/dark margin.
    pub fn flat_pane_quiescence_100ns(&self, pid: u32) -> i64 {
        let st = self.stats(pid);
        if st.blank_score >= 0.25 || st.ewma_repaint_ms >= 150.0 || self.is_multi_stage_app(pid) {
            160 * 10_000
        } else {
            95 * 10_000
        }
    }

    /// Category-aware quiescence window: small divider adjustments (`+35..54 px`) on
    /// dark-themed editors confirm cleanly in `75..110 ms`, same-DPI expansions use
    /// `95..160 ms`, while mixed-DPI and rapid-reversal Chromium/Electron transitions
    /// require `520 ms` so a transient half-gray DWM placeholder during GPU DPI re-rasterization
    /// is never accepted prematurely as a static dark pane.
    pub fn flat_pane_quiescence_for_category_100ns(
        &self,
        pid: u32,
        category: TransitionCategory,
    ) -> i64 {
        let st = self.stats(pid);
        match category {
            TransitionCategory::SmallAdjustment => {
                if st.engine_hint == ClientEngineHint::ChromiumElectron {
                    110 * 10_000
                } else {
                    75 * 10_000
                }
            }
            TransitionCategory::MonitorDpiTransfer | TransitionCategory::RapidReversal
                if st.engine_hint == ClientEngineHint::ChromiumElectron
                    || self.is_multi_stage_app(pid) =>
            {
                520 * 10_000
            }
            _ => self.flat_pane_quiescence_100ns(pid),
        }
    }

    /// How long a window of `pid` may look unchanged before that is taken for its new
    /// layout. The tile looks the same meanwhile, so a slow app gets plenty of time.
    pub fn unpainted_limit_ms(&self, pid: u32) -> i64 {
        let st = self.stats(pid);
        if st.samples == 0 {
            600
        } else if st.max_observed_ms <= 120.0 {
            250
        } else {
            (st.max_observed_ms * 1.5).clamp(600.0, 850.0) as i64
        }
    }

    /// Computes an adaptive post-slide wait ceiling (ns) for `pid`, keeping fast apps tight
    /// while giving known slow Electron/Chromium apps enough time to finish repainting.
    pub fn adaptive_post_slide_extra_ns(
        &self,
        pid: u32,
        base_extra_ns: u64,
        is_reversed: bool,
    ) -> u64 {
        let cat = if is_reversed {
            TransitionCategory::RapidReversal
        } else {
            TransitionCategory::SplitToFull
        };
        self.category_adaptive_extra_ns(pid, cat, base_extra_ns)
    }

    /// Computes a transition-category-aware post-slide wait ceiling (ns) for `(pid, category)`.
    pub fn category_adaptive_extra_ns(
        &self,
        pid: u32,
        category: TransitionCategory,
        base_extra_ns: u64,
    ) -> u64 {
        let st = self.stats(pid);
        let cat = self.category_stats(pid, category);
        let multi_stage = self.is_multi_stage_app(pid);
        let peak_ms = if cat.samples > 0 {
            cat.max_paint_ms.max(st.ewma_repaint_ms)
        } else {
            st.max_observed_ms
        };
        // Multi-stage apps also run a temporal stability dwell (~115 ms) AFTER the first
        // valid paint frame arrives; include that confirmation headroom in the adaptive ceiling
        // so slow Chromium reflows finish cleanly instead of aborting into BoundedTimeout
        // mid-dwell, while fast apps still release immediately upon confirmation.
        let dwell_headroom = if multi_stage
            && matches!(
                category,
                TransitionCategory::SplitToFull
                    | TransitionCategory::LayoutReshape
                    | TransitionCategory::MonitorDpiTransfer
                    | TransitionCategory::RapidReversal
            ) {
            115.0
        } else {
            0.0
        };
        let learned_ms = (peak_ms * 1.25 + dwell_headroom).clamp(120.0, 620.0) as u64;
        let adaptive = learned_ms * NS_PER_MS;
        if category == TransitionCategory::RapidReversal {
            base_extra_ns.max(adaptive).min(640 * NS_PER_MS)
        } else if !multi_stage && st.samples >= 2 && st.ewma_repaint_ms <= 75.0 {
            base_extra_ns.min(220 * NS_PER_MS)
        } else {
            base_extra_ns.max(adaptive).min(600 * NS_PER_MS)
        }
    }
}

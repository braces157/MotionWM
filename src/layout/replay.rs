//! Sanitized JSON replay fixtures and invariant checks.

use std::collections::HashMap;

use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixtureMonitor {
    pub id: String,
    pub monitor_rect: Rect,
    pub work_rect: Rect,
    pub dpi: u32,
    #[serde(default = "default_inner_gap")]
    pub inner_gap_logical_px: u32,
    #[serde(default = "default_outer_gap")]
    pub outer_gap_logical_px: u32,
    #[serde(default = "default_initial_workspace")]
    pub initial_workspace: u8,
    #[serde(default)]
    pub reference_glazewm_names: Option<[String; LOCAL_WORKSPACES]>,
}

const fn default_inner_gap() -> u32 {
    DEFAULT_INNER_GAP_LOGICAL_PX
}

const fn default_outer_gap() -> u32 {
    DEFAULT_OUTER_GAP_LOGICAL_PX
}

const fn default_initial_workspace() -> u8 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FixtureCommand {
    Open {
        window: String,
        #[serde(default)]
        monitor: Option<String>,
        #[serde(default)]
        workspace: Option<u8>,
    },
    Close {
        #[serde(default)]
        window: Option<String>,
    },
    FocusWindow {
        window: String,
    },
    FocusDirection {
        direction: Direction,
    },
    FocusMonitor {
        monitor: String,
    },
    SwapDirection {
        direction: Direction,
    },
    SwapWindows {
        first: String,
        second: String,
    },
    Resize {
        axis: ResizeAxis,
        delta_percent: i32,
    },
    SwitchWorkspace {
        #[serde(default)]
        monitor: Option<String>,
        workspace: u8,
    },
    MoveAndFollow {
        #[serde(default)]
        window: Option<String>,
        #[serde(default)]
        monitor: Option<String>,
        workspace: u8,
    },
    ToggleSplitAxis,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExpectedRect {
    pub window: String,
    pub rect: Rect,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixtureStep {
    pub label: String,
    pub command: FixtureCommand,
    #[serde(default)]
    pub tolerance_px: Option<i32>,
    #[serde(default)]
    pub expected_focus: Option<String>,
    #[serde(default)]
    pub expected_rects: Option<Vec<ExpectedRect>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplayFixture {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub source_note: String,
    pub initial_focused_monitor: String,
    pub monitors: Vec<FixtureMonitor>,
    pub steps: Vec<FixtureStep>,
}

/// Compiled fixture with integer IDs for fast deterministic replay and benchmarking.
#[derive(Clone, Debug)]
pub struct CompiledFixture {
    pub name: String,
    pub description: String,
    pub source_note: String,
    pub monitor_specs: Vec<MonitorSpec>,
    pub initial_focused_monitor: usize,
    pub window_names: Vec<String>,
    pub steps: Vec<CompiledStep>,
}

#[derive(Clone, Debug)]
pub struct CompiledStep {
    pub label: String,
    pub command: Command,
    pub tolerance_px: i32,
    pub expected_focus: Option<WindowId>,
    pub expected_rects: Option<Vec<(WindowId, Rect)>>,
}

impl ReplayFixture {
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    pub fn compile(&self) -> Result<CompiledFixture, LayoutError> {
        let mut monitor_map: HashMap<&str, usize> = HashMap::with_capacity(self.monitors.len());
        let mut monitor_specs = Vec::with_capacity(self.monitors.len());

        for (idx, m) in self.monitors.iter().enumerate() {
            monitor_map.insert(m.id.as_str(), idx);
            monitor_specs.push(MonitorSpec {
                id: m.id.clone(),
                monitor_rect: m.monitor_rect,
                work_rect: m.work_rect,
                dpi: m.dpi,
                inner_gap_logical_px: m.inner_gap_logical_px,
                outer_gap_logical_px: m.outer_gap_logical_px,
                initial_workspace: m.initial_workspace,
            });
        }

        let initial_focused_monitor = *monitor_map
            .get(self.initial_focused_monitor.as_str())
            .ok_or_else(|| LayoutError::UnknownMonitorName(self.initial_focused_monitor.clone()))?;

        let mut window_map: HashMap<String, WindowId> = HashMap::new();
        let mut window_names: Vec<String> = Vec::new();
        let mut intern_window = |name: &str| -> WindowId {
            if let Some(&id) = window_map.get(name) {
                id
            } else {
                let id = WindowId(window_names.len() as u32 + 1);
                window_names.push(name.to_owned());
                window_map.insert(name.to_owned(), id);
                id
            }
        };

        let resolve_monitor = |name: &str| -> Result<usize, LayoutError> {
            monitor_map
                .get(name)
                .copied()
                .ok_or_else(|| LayoutError::UnknownMonitorName(name.to_owned()))
        };

        let mut steps = Vec::with_capacity(self.steps.len());
        for step in &self.steps {
            let cmd = match &step.command {
                FixtureCommand::Open {
                    window,
                    monitor,
                    workspace,
                } => Command::Open {
                    window: intern_window(window),
                    monitor: monitor.as_deref().map(resolve_monitor).transpose()?,
                    workspace: *workspace,
                },
                FixtureCommand::Close { window } => Command::Close {
                    window: window.as_deref().map(&mut intern_window),
                },
                FixtureCommand::FocusWindow { window } => Command::FocusWindow {
                    window: intern_window(window),
                },
                FixtureCommand::FocusDirection { direction } => Command::FocusDirection {
                    direction: *direction,
                },
                FixtureCommand::FocusMonitor { monitor } => Command::FocusMonitor {
                    monitor: resolve_monitor(monitor)?,
                },
                FixtureCommand::SwapDirection { direction } => Command::SwapDirection {
                    direction: *direction,
                },
                FixtureCommand::SwapWindows { first, second } => Command::SwapWindows {
                    first: intern_window(first),
                    second: intern_window(second),
                },
                FixtureCommand::Resize {
                    axis,
                    delta_percent,
                } => Command::Resize {
                    axis: *axis,
                    delta_percent: *delta_percent,
                },
                FixtureCommand::SwitchWorkspace { monitor, workspace } => {
                    Command::SwitchWorkspace {
                        monitor: monitor.as_deref().map(resolve_monitor).transpose()?,
                        workspace: *workspace,
                    }
                }
                FixtureCommand::MoveAndFollow {
                    window,
                    monitor,
                    workspace,
                } => Command::MoveAndFollow {
                    window: window.as_deref().map(&mut intern_window),
                    monitor: monitor.as_deref().map(resolve_monitor).transpose()?,
                    workspace: *workspace,
                },
                FixtureCommand::ToggleSplitAxis => Command::ToggleSplitAxis,
            };

            let expected_focus = step.expected_focus.as_deref().map(&mut intern_window);
            let expected_rects = step.expected_rects.as_ref().map(|rects| {
                rects
                    .iter()
                    .map(|er| (intern_window(&er.window), er.rect))
                    .collect()
            });

            steps.push(CompiledStep {
                label: step.label.clone(),
                command: cmd,
                tolerance_px: step.tolerance_px.unwrap_or(1),
                expected_focus,
                expected_rects,
            });
        }

        Ok(CompiledFixture {
            name: self.name.clone(),
            description: self.description.clone(),
            source_note: self.source_note.clone(),
            monitor_specs,
            initial_focused_monitor,
            window_names,
            steps,
        })
    }
}

impl CompiledFixture {
    pub fn window_label(&self, id: WindowId) -> &str {
        self.window_names
            .get(id.0.saturating_sub(1) as usize)
            .map_or("?", String::as_str)
    }

    pub fn build_engine(&self) -> Result<LayoutEngine, LayoutError> {
        LayoutEngine::new(self.monitor_specs.clone(), self.initial_focused_monitor)
    }
}

#[derive(Clone, Debug)]
pub struct ReplayStepOutcome {
    pub label: String,
    pub transition: Transition,
    pub max_boundary_delta_px: Option<i32>,
    pub mismatches: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ReplayReport {
    pub fixture_name: String,
    pub steps: Vec<ReplayStepOutcome>,
    pub checksum: u64,
    pub error_count: usize,
}

/// Runs a compiled fixture from start to finish, checking layout invariants and any expected rects.
pub fn run_replay(fixture: &CompiledFixture) -> Result<ReplayReport, LayoutError> {
    let mut engine = fixture.build_engine()?;
    let mut outcomes = Vec::with_capacity(fixture.steps.len());
    let mut combined_checksum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut error_count = 0usize;

    for (idx, step) in fixture.steps.iter().enumerate() {
        let transition = engine.apply(step.command, (idx as u64 + 1) * 1_000_000)?;
        combined_checksum ^= transition.checksum();
        combined_checksum = combined_checksum.wrapping_mul(0x0000_0100_0000_01b3);

        let mut mismatches = verify_layout_invariants(&engine, &transition);
        let mut max_delta: Option<i32> = None;

        if let Some(exp_focus) = step.expected_focus
            && transition.focused_window_after != Some(exp_focus)
        {
            mismatches.push(format!(
                "focus mismatch: expected {}, got {:?}",
                fixture.window_label(exp_focus),
                transition
                    .focused_window_after
                    .map(|id| fixture.window_label(id))
            ));
        }

        if let Some(exp_rects) = &step.expected_rects {
            if transition.after.len() != exp_rects.len() {
                mismatches.push(format!(
                    "visible tile count mismatch: expected {}, got {}",
                    exp_rects.len(),
                    transition.after.len()
                ));
            }
            let mut step_max = 0i32;
            for &(win_id, exp_rect) in exp_rects {
                match transition.after.iter().find(|p| p.window == win_id) {
                    Some(actual) => {
                        let delta = actual.rect.max_boundary_delta(exp_rect);
                        step_max = step_max.max(delta);
                        if delta > step.tolerance_px {
                            mismatches.push(format!(
                                "window {} rect {} differs from expected {} by {} px (tolerance {} px)",
                                fixture.window_label(win_id),
                                actual.rect,
                                exp_rect,
                                delta,
                                step.tolerance_px
                            ));
                        }
                    }
                    None => {
                        mismatches.push(format!(
                            "expected visible window {} missing from layout",
                            fixture.window_label(win_id)
                        ));
                    }
                }
            }
            max_delta = Some(step_max);
        }

        error_count += mismatches.len();
        outcomes.push(ReplayStepOutcome {
            label: step.label.clone(),
            transition,
            max_boundary_delta_px: max_delta,
            mismatches,
        });
    }

    Ok(ReplayReport {
        fixture_name: fixture.name.clone(),
        steps: outcomes,
        checksum: combined_checksum,
        error_count,
    })
}

/// Checks non-overlap, usable-rect containment, and exact coverage invariants on a transition.
pub fn verify_layout_invariants(engine: &LayoutEngine, transition: &Transition) -> Vec<String> {
    let mut errors = Vec::new();
    let placements = &transition.after;

    // Pairwise non-overlap check.
    for i in 0..placements.len() {
        let a = &placements[i];
        if a.rect.is_empty() {
            errors.push(format!("empty rect for window {}", a.window));
        }
        if let Some(usable) = engine.monitor_usable_rect(a.monitor)
            && (a.rect.left() < usable.left()
                || a.rect.top() < usable.top()
                || a.rect.right() > usable.right()
                || a.rect.bottom() > usable.bottom())
        {
            errors.push(format!(
                "window {} rect {} escapes usable rect {}",
                a.window, a.rect, usable
            ));
        }
        for b in &placements[(i + 1)..] {
            if a.rect.overlaps(b.rect) {
                errors.push(format!(
                    "windows {} ({}) and {} ({}) overlap",
                    a.window, a.rect, b.window, b.rect
                ));
            }
        }
    }

    // Single tile on any monitor must fill the entire usable rect.
    for m in 0..engine.monitor_count() {
        let mut count = 0usize;
        let mut only_rect = Rect::default();
        for p in placements {
            if p.monitor == m {
                count += 1;
                only_rect = p.rect;
            }
        }
        if count == 1
            && let Some(usable) = engine.monitor_usable_rect(m)
            && only_rect != usable
        {
            errors.push(format!(
                "sole tile on monitor {m} is {only_rect}, expected full usable rect {usable}"
            ));
        }
    }

    errors
}

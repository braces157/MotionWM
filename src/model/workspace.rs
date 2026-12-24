use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "LayoutFlagsV1", into = "LayoutFlagsV1")]
pub(super) enum LayoutSource {
    Default,
    Automatic,
    Manual,
}

// Version 1 stores two independent fields alongside the workspace mode.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct LayoutFlagsV1 {
    manual_layout: bool,
    automatic_layout: bool,
}

impl From<LayoutFlagsV1> for LayoutSource {
    fn from(flags: LayoutFlagsV1) -> Self {
        if flags.manual_layout {
            Self::Manual
        } else if flags.automatic_layout {
            Self::Automatic
        } else {
            Self::Default
        }
    }
}

impl From<LayoutSource> for LayoutFlagsV1 {
    fn from(source: LayoutSource) -> Self {
        Self {
            manual_layout: source == LayoutSource::Manual,
            automatic_layout: source == LayoutSource::Automatic,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoLayout {
    pub workspace: u8,
    #[serde(default)]
    pub monitor: Option<usize>,
    pub min_tiles: usize,
    pub mode: LayoutMode,
}

impl AuthoritativeMonitor {
    pub(super) fn activate(&mut self, index: usize) {
        if index != self.active_workspace {
            self.recent = Some((self.active_workspace + 1) as u8);
            self.active_workspace = index;
        }
    }
}

impl AuthoritativeWorkspace {
    pub(super) fn set_manual(&mut self, mode: LayoutMode) {
        self.mode = mode;
        self.layout_source = LayoutSource::Manual;
        if mode != LayoutMode::Dwindle {
            self.preselect = None;
        }
    }

    // Preserve automatic provenance until refresh_layouts reconciles the rules.
    pub(super) fn apply_default(&mut self, mode: LayoutMode) {
        if self.layout_source != LayoutSource::Manual {
            self.mode = mode;
        }
    }

    // Only the first member owns a slot. Keep both layout representations in sync
    // without rebuilding the split tree or changing the weight of the slot.
    fn replace_slot(&mut self, old: WindowId, new: WindowId) {
        let slot = self
            .equal_tiles
            .iter_mut()
            .find(|t| t.id == old)
            .expect("stack has a slot");
        slot.id = new;
        self.dwindle.replace_leaf(old, new);
        if self.focused_window == Some(old) {
            self.focused_window = Some(new);
        }
    }

    pub(super) fn select_member(&mut self, id: WindowId) {
        if let Some(stack) = self.stacks.iter_mut().find(|s| s.contains(&id)) {
            let old = stack[0];
            if old != id {
                let offset = stack.iter().position(|&v| v == id).unwrap();
                stack.rotate_left(offset);
                self.replace_slot(old, id);
            }
        }
    }

    /// Whether a window has a tile, alone or as a member of a stack.
    pub(super) fn owns_slot(&self, id: WindowId) -> bool {
        self.tiling_contains(id) || self.stacks.iter().any(|s| s.contains(&id))
    }

    pub(super) fn detach_member(&mut self, id: WindowId) -> bool {
        let Some(index) = self.stacks.iter().position(|s| s.contains(&id)) else {
            return false;
        };
        let stack = &mut self.stacks[index];
        let active = stack[0] == id;
        stack.retain(|&v| v != id);
        let next = stack[0];
        if stack.len() == 1 {
            self.stacks.swap_remove(index);
        }
        if active {
            self.replace_slot(id, next);
        }
        true
    }
}

impl WorkspaceModel {
    pub fn recent_workspace(&self) -> Option<u8> {
        let m = &self.monitors[self.focused_monitor];
        m.recent.filter(|&n| usize::from(n) <= m.max_workspaces)
    }

    pub fn stack_members(&self, id: WindowId) -> Option<&[WindowId]> {
        let w = self.window(id)?;
        self.monitors[w.monitor].workspaces[usize::from(w.workspace - 1)]
            .stacks
            .iter()
            .find(|s| s.contains(&id))
            .map(Vec::as_slice)
    }

    pub fn stack(&mut self, direction: Direction) -> Result<(), ModelError> {
        let index = self.focused_monitor;
        let slots = self.fitted_slots(index);
        let Some(origin) = slots
            .iter()
            .find(|p| Some(p.window) == self.focused_window())
        else {
            return Ok(());
        };
        let Some(target) = neighbor(&slots, index, origin.rect, direction) else {
            return Ok(());
        };
        let id = origin.window;
        if [id, target]
            .iter()
            .any(|w| self.windows[w].mode != WindowMode::Tiling)
        {
            return Ok(());
        }
        let mon = &mut self.monitors[index];
        let ws = &mut mon.workspaces[mon.active_workspace];
        ws.remove_tiled(id);
        if let Some(stack) = ws.stacks.iter_mut().find(|s| s[0] == target) {
            stack.insert(0, id);
        } else {
            ws.stacks.push(vec![id, target]);
        }
        ws.replace_slot(target, id);
        ws.focused_window = Some(id);
        let _ = ws.dwindle.set_focus(id);
        Ok(())
    }

    pub fn cycle_stack(&mut self, reverse: bool) -> Result<(), ModelError> {
        if let Some(stack) = self.focused_window().and_then(|id| self.stack_members(id)) {
            let next = if reverse { stack.len() - 1 } else { 1 };
            self.focus_window(stack[next])?;
        }
        Ok(())
    }

    pub fn unstack(&mut self) -> Result<(), ModelError> {
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if ws.fullscreen.is_none()
            && let Some(id) = ws.focused_window
            && ws.detach_member(id)
        {
            ws.insert_tiled(id, mon.usable_rect, mon.inner_gap_px)?;
        }
        Ok(())
    }

    pub fn preselect(&mut self, direction: Option<Direction>) {
        let mon = &mut self.monitors[self.focused_monitor];
        let ws = &mut mon.workspaces[mon.active_workspace];
        if direction.is_some() {
            ws.set_manual(LayoutMode::Dwindle);
        }
        ws.preselect = direction;
    }

    pub fn configure_auto_layouts(&mut self, rules: &[AutoLayout]) {
        self.auto_layouts = rules.to_vec();
        self.refresh_layouts();
    }

    pub(crate) fn reset_layout(&mut self, index: usize, workspace: u8) {
        let m = &mut self.monitors[index];
        let i = usize::from(workspace - 1);
        let mode = m.default_mode_for(i);
        let ws = &mut m.workspaces[i];
        ws.layout_source = LayoutSource::Default;
        ws.preselect = None;
        ws.mode = mode;
    }

    pub(crate) fn refresh_layouts(&mut self) {
        for (index, m) in self.monitors.iter_mut().enumerate() {
            for i in 0..m.workspaces.len() {
                let default = m.default_mode_for(i);
                let ws = &mut m.workspaces[i];
                ws.scrolling_columns = m.options.columns(i);
                ws.scroll_start = ws.viewport().start;
                if ws.layout_source == LayoutSource::Manual {
                    continue;
                }
                let rule = self
                    .auto_layouts
                    .iter()
                    .filter(|r| {
                        usize::from(r.workspace) == i + 1
                            && r.monitor.is_none_or(|n| n == index)
                            && r.min_tiles <= ws.equal_tiles.len()
                    })
                    .max_by_key(|r| (r.min_tiles, r.monitor.is_some()));
                if let Some(r) = rule {
                    ws.mode = r.mode;
                    ws.layout_source = LayoutSource::Automatic;
                } else if ws.layout_source == LayoutSource::Automatic {
                    ws.mode = default;
                    ws.layout_source = LayoutSource::Default;
                }
            }
        }
    }
}

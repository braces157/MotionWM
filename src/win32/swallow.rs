//! Terminal window swallowing: process-tree ancestry resolution with PID-reuse protection.

use std::collections::{HashMap, HashSet};

use crate::layout::WindowId;

const MAX_SWALLOW_HOPS: usize = 8;

/// Maximum window (in ms) after a bare `Enter` in a focused terminal during which a Windows 11
/// brokered/MSIX/detached GUI launch (e.g. `notepad.exe`, `mspaint.exe`, `code .`, `explorer .`)
/// may swallow that terminal.
pub const BROKERED_SWALLOW_WINDOW_MS: u64 = 5_000;

/// Built-in Windows OS activation/broker parent process stems that commonly detach a child
/// GUI process's `ParentProcessId` from the originating terminal on Windows 11.
/// Living shell hosts (`pwsh`, `cmd`, `OpenConsole`, etc.) are intentionally excluded because
/// real descendants of the focused terminal are already matched deterministically by Tier 1.
pub const BROKERED_PARENT_PROCESSES: &[&str] = &[
    "svchost",
    "runtimebroker",
    "explorer",
    "sihost",
    "dllhost",
    "applicationframehost",
    "taskhostw",
    "backgroundtaskhost",
    "wmiprvse",
    "userinit",
];

/// Context captured at `window_shown` for safe Tier 2 brokered/MSIX terminal swallowing.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BrokeredSwallowContext {
    pub focused_terminal: WindowId,
    pub terminal_hwnd: isize,
    pub child_hwnd: isize,
    pub prev_fg_hwnd: Option<isize>,
    pub prev_fg_pid: Option<u32>,
    pub enter: Option<crate::win32::hooks::AppEnterEvent>,
    pub consumed_enter_seq: u64,
    pub now_tick_ms: u64,
    pub last_wm_tick_ms: u64,
    pub launcher_active: bool,
}

/// Resolution result for terminal swallowing.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SwallowMatch {
    /// Direct OS process-tree ancestry match (`child -> ... -> terminal`).
    Direct(WindowId),
    /// Windows 11 brokered/MSIX/detached launch matched against a freshly confirmed terminal `Enter`.
    Brokered { terminal: WindowId, enter_seq: u64 },
}

impl SwallowMatch {
    pub fn terminal(self) -> WindowId {
        match self {
            Self::Direct(id) | Self::Brokered { terminal: id, .. } => id,
        }
    }

    pub fn consumed_enter_seq(self) -> Option<u64> {
        match self {
            Self::Direct(_) => None,
            Self::Brokered { enter_seq, .. } => Some(enter_seq),
        }
    }
}

/// Snapshot of a single running OS process for ancestry traversal.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe_name: String,
    /// Process creation timestamp (100 ns FILETIME ticks; 0 if unavailable).
    pub creation_time: u64,
}

/// Candidate managed terminal window eligible to be swallowed by a child GUI process.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct TerminalCandidate {
    pub window: WindowId,
    pub pid: u32,
    pub process_name: String,
    pub creation_time: u64,
    pub explicit_terminal_rule: bool,
}

/// Built-in default terminal process stems eligible for swallowing when `swallow_enabled = true`.
pub const DEFAULT_TERMINAL_PROCESSES: &[&str] = &[
    "windowsterminal",
    "alacritty",
    "wezterm-gui",
    "kitty",
    "foot",
    "wt",
    "mintty",
    "conhost",
    "cmd",
    "powershell",
    "pwsh",
    "rio",
    "ghostty",
    "hyper",
    "tabby",
];

/// Returns true if `process_name` (case-insensitive, `.exe` optional) matches a known terminal.
pub fn is_default_terminal_process(process_name: &str) -> bool {
    let stem = process_name
        .strip_suffix(".exe")
        .or_else(|| process_name.strip_suffix(".EXE"))
        .unwrap_or(process_name);
    DEFAULT_TERMINAL_PROCESSES
        .iter()
        .any(|known| stem.eq_ignore_ascii_case(known))
}

fn is_candidate_eligible(candidate: &TerminalCandidate, child_creation_time: u64) -> bool {
    (candidate.explicit_terminal_rule || is_default_terminal_process(&candidate.process_name))
        && (candidate.creation_time == 0
            || child_creation_time == 0
            || child_creation_time >= candidate.creation_time)
}

/// Pure ancestor walker: given `child_pid`, a process table (`pid -> ProcessEntry`), and active
/// managed terminal candidates, returns the nearest ancestor terminal's `WindowId` (up to 8 hops),
/// rejecting PID-reuse loops via creation-time ordering (`child_ctime >= parent_ctime` when known).
pub fn find_swallow_ancestor(
    child_pid: u32,
    processes: &HashMap<u32, ProcessEntry>,
    candidates: &[TerminalCandidate],
) -> Option<WindowId> {
    if child_pid == 0 || candidates.is_empty() {
        return None;
    }

    let mut visited = HashSet::new();
    visited.insert(child_pid);
    let mut cur_pid = child_pid;

    for _ in 0..MAX_SWALLOW_HOPS {
        let cur = processes.get(&cur_pid)?;
        let parent_pid = cur.parent_pid;
        if parent_pid == 0 || parent_pid == cur_pid || !visited.insert(parent_pid) {
            return None;
        }

        let parent = processes.get(&parent_pid);
        if let Some(parent_entry) = parent
            && cur.creation_time > 0
            && parent_entry.creation_time > 0
            && cur.creation_time < parent_entry.creation_time
        {
            // Parent is newer than child: the PID was recycled after spawning `cur`.
            return None;
        }

        if let Some(candidate) = candidates
            .iter()
            .find(|cand| cand.pid == parent_pid && is_candidate_eligible(cand, cur.creation_time))
        {
            return Some(candidate.window);
        }

        // ConPTY/terminal chains (e.g. WindowsTerminal -> OpenConsole -> pwsh -> child)
        // continue walking upward naturally while `parent` remains in the snapshot.
        parent?;
        cur_pid = parent_pid;
    }

    None
}

#[cfg(windows)]
mod live {
    use std::collections::{HashMap, HashSet};

    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::{
        BrokeredSwallowContext, MAX_SWALLOW_HOPS, ProcessEntry, SwallowMatch, TerminalCandidate,
        find_brokered_swallow_target, find_swallow_ancestor, is_candidate_eligible,
    };

    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn open_process(pid: u32) -> Option<Self> {
            let handle =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
            if handle.is_invalid() {
                return None;
            }
            Some(Self(handle))
        }

        fn creation_time(&self) -> u64 {
            let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
            if unsafe { GetProcessTimes(self.0, &mut created, &mut exit, &mut kernel, &mut user) }
                .is_err()
            {
                return 0;
            }
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn decode_exe_name(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn snapshot_processes() -> Option<HashMap<u32, ProcessEntry>> {
        let raw_snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
        if raw_snap.is_invalid() {
            return None;
        }
        let snap = OwnedHandle(raw_snap);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut table = HashMap::new();
        if unsafe { Process32FirstW(snap.0, &mut entry) }.is_ok() {
            loop {
                table.insert(
                    entry.th32ProcessID,
                    ProcessEntry {
                        pid: entry.th32ProcessID,
                        parent_pid: entry.th32ParentProcessID,
                        exe_name: decode_exe_name(&entry.szExeFile),
                        creation_time: 0,
                    },
                );
                if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
                    break;
                }
            }
        }
        Some(table)
    }

    fn populate_creation_time(
        pid: u32,
        processes: &mut HashMap<u32, ProcessEntry>,
        pinned: &mut Vec<OwnedHandle>,
    ) -> u64 {
        if let Some(handle) = OwnedHandle::open_process(pid) {
            let ctime = handle.creation_time();
            if let Some(entry) = processes.get_mut(&pid) {
                entry.creation_time = ctime;
            }
            // Pin handles along the walked chain so PIDs cannot be recycled mid-walk.
            pinned.push(handle);
            ctime
        } else {
            0
        }
    }

    pub(super) fn process_creation_time(pid: u32) -> u64 {
        if pid == 0 {
            return 0;
        }
        OwnedHandle::open_process(pid).map_or(0, |handle| handle.creation_time())
    }

    pub(super) fn find_live_swallow_target(
        child_pid: u32,
        candidates: &[TerminalCandidate],
        brokered: Option<&BrokeredSwallowContext>,
    ) -> Option<SwallowMatch> {
        if candidates.is_empty() || child_pid == 0 {
            return None;
        }
        let mut processes = snapshot_processes()?;
        if !processes.contains_key(&child_pid) {
            return None;
        }

        let mut pinned = Vec::with_capacity(MAX_SWALLOW_HOPS + 1);
        let mut visited = HashSet::new();
        visited.insert(child_pid);

        let mut cur_pid = child_pid;
        let mut cur_ctime = populate_creation_time(cur_pid, &mut processes, &mut pinned);

        for _ in 0..MAX_SWALLOW_HOPS {
            let Some(parent_pid) = processes.get(&cur_pid).map(|e| e.parent_pid) else {
                break;
            };
            if parent_pid == 0 || parent_pid == cur_pid || !visited.insert(parent_pid) {
                break;
            }
            if !processes.contains_key(&parent_pid) {
                break;
            }
            let parent_ctime = populate_creation_time(parent_pid, &mut processes, &mut pinned);
            if cur_ctime > 0 && parent_ctime > 0 && cur_ctime < parent_ctime {
                break;
            }
            if candidates
                .iter()
                .any(|c| c.pid == parent_pid && is_candidate_eligible(c, cur_ctime))
            {
                break;
            }
            cur_pid = parent_pid;
            cur_ctime = parent_ctime;
        }

        if let Some(terminal) = find_swallow_ancestor(child_pid, &processes, candidates) {
            return Some(SwallowMatch::Direct(terminal));
        }
        let ctx = brokered?;
        find_brokered_swallow_target(child_pid, &processes, candidates, ctx)
    }
}

/// Returns the OS creation timestamp (100 ns FILETIME ticks) for `pid`, or `0` if unavailable.
pub fn process_creation_time(pid: u32) -> u64 {
    #[cfg(windows)]
    {
        live::process_creation_time(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        0
    }
}

/// Returns `true` when `child_pid`'s parent process is either missing/exited (e.g. CLI shim or
/// App Execution Alias stub that exited immediately after launching the GUI) or a known Windows
/// broker/activation/shell host (`svchost`, `RuntimeBroker`, `explorer`, etc.).
pub fn is_brokered_or_detached_child(
    child_pid: u32,
    processes: &HashMap<u32, ProcessEntry>,
) -> bool {
    let Some(child) = processes.get(&child_pid) else {
        return false;
    };
    if child.parent_pid == 0 {
        return true;
    }
    let Some(parent) = processes.get(&child.parent_pid) else {
        return true;
    };
    let stem = parent
        .exe_name
        .strip_suffix(".exe")
        .or_else(|| parent.exe_name.strip_suffix(".EXE"))
        .unwrap_or(&parent.exe_name);
    BROKERED_PARENT_PROCESSES
        .iter()
        .any(|known| stem.eq_ignore_ascii_case(known))
}

/// Pure Tier 2 fallback for Windows 11 MSIX/AppModel/detached GUI launches whose `ParentProcessId`
/// is broken by DCOM (`svchost.exe`), `RuntimeBroker`, `explorer.exe`, or an exited CLI shim.
pub fn find_brokered_swallow_target(
    child_pid: u32,
    processes: &HashMap<u32, ProcessEntry>,
    candidates: &[TerminalCandidate],
    ctx: &BrokeredSwallowContext,
) -> Option<SwallowMatch> {
    if child_pid == 0 || ctx.launcher_active {
        return None;
    }
    let enter = ctx.enter?;
    if enter.seq == 0
        || enter.seq == ctx.consumed_enter_seq
        || enter.hwnd == 0
        || enter.hwnd != ctx.terminal_hwnd
        || ctx.now_tick_ms < enter.tick_ms
        || ctx.now_tick_ms - enter.tick_ms > BROKERED_SWALLOW_WINDOW_MS
        || ctx.last_wm_tick_ms > enter.tick_ms
    {
        return None;
    }
    if let Some(prev_fg) = ctx.prev_fg_hwnd
        && prev_fg != ctx.terminal_hwnd
        && prev_fg != ctx.child_hwnd
        && ctx.prev_fg_pid != Some(child_pid)
    {
        return None;
    }
    let terminal = candidates
        .iter()
        .find(|cand| cand.window == ctx.focused_terminal)?;
    if terminal.pid == child_pid {
        return None;
    }
    if !(terminal.explicit_terminal_rule || is_default_terminal_process(&terminal.process_name)) {
        return None;
    }
    if !is_brokered_or_detached_child(child_pid, processes) {
        return None;
    }
    Some(SwallowMatch::Brokered {
        terminal: terminal.window,
        enter_seq: enter.seq,
    })
}

/// Captures the live Windows process snapshot via `CreateToolhelp32Snapshot` + `GetProcessTimes`
/// and resolves the swallow target using Tier 1 (exact ancestor walk) followed by Tier 2
/// (brokered/MSIX/detached fallback when `brokered` context is supplied).
pub fn find_live_swallow_target(
    child_pid: u32,
    candidates: &[TerminalCandidate],
    brokered: Option<&BrokeredSwallowContext>,
) -> Option<SwallowMatch> {
    #[cfg(windows)]
    {
        live::find_live_swallow_target(child_pid, candidates, brokered)
    }
    #[cfg(not(windows))]
    {
        let _ = (child_pid, candidates, brokered);
        None
    }
}

/// Captures the live Windows process snapshot via `CreateToolhelp32Snapshot` + `GetProcessTimes`
/// and resolves the nearest swallowable terminal ancestor for `child_pid`.
pub fn find_live_swallow_ancestor(
    child_pid: u32,
    candidates: &[TerminalCandidate],
) -> Option<WindowId> {
    find_live_swallow_target(child_pid, candidates, None).map(SwallowMatch::terminal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_entry(pid: u32, parent_pid: u32, exe_name: &str, creation_time: u64) -> ProcessEntry {
        ProcessEntry {
            pid,
            parent_pid,
            exe_name: exe_name.to_owned(),
            creation_time,
        }
    }

    fn process_table(
        entries: impl IntoIterator<Item = ProcessEntry>,
    ) -> HashMap<u32, ProcessEntry> {
        entries.into_iter().map(|e| (e.pid, e)).collect()
    }

    fn candidate(
        window: u32,
        pid: u32,
        process_name: &str,
        creation_time: u64,
        explicit_terminal_rule: bool,
    ) -> TerminalCandidate {
        TerminalCandidate {
            window: WindowId(window),
            pid,
            process_name: process_name.to_owned(),
            creation_time,
            explicit_terminal_rule,
        }
    }

    #[test]
    fn default_terminal_process_matching_is_case_insensitive_with_optional_exe() {
        assert!(is_default_terminal_process("WindowsTerminal.exe"));
        assert!(is_default_terminal_process("ALACRITTY.EXE"));
        assert!(is_default_terminal_process("wezterm-gui"));
        assert!(is_default_terminal_process("pwsh.exe"));
        assert!(!is_default_terminal_process("explorer.exe"));
        assert!(!is_default_terminal_process("OpenConsole.exe"));
        assert!(!is_default_terminal_process("mpv.exe"));
    }

    #[test]
    fn direct_terminal_child_resolves_parent_window() {
        let procs = process_table([
            proc_entry(100, 1, "alacritty.exe", 1_000),
            proc_entry(200, 100, "mpv.exe", 2_000),
        ]);
        let candidates = [candidate(7, 100, "alacritty.exe", 1_000, false)];
        assert_eq!(
            find_swallow_ancestor(200, &procs, &candidates),
            Some(WindowId(7))
        );
    }

    #[test]
    fn multi_hop_windows_terminal_openconsole_pwsh_mpv_resolves_terminal() {
        let procs = process_table([
            proc_entry(10, 1, "WindowsTerminal.exe", 100),
            proc_entry(20, 10, "OpenConsole.exe", 200),
            proc_entry(30, 20, "pwsh.exe", 300),
            proc_entry(40, 30, "mpv.exe", 400),
        ]);
        let candidates = [candidate(42, 10, "WindowsTerminal.exe", 100, false)];
        assert_eq!(
            find_swallow_ancestor(40, &procs, &candidates),
            Some(WindowId(42))
        );
    }

    #[test]
    fn nearest_eligible_terminal_ancestor_wins() {
        let procs = process_table([
            proc_entry(10, 1, "WindowsTerminal.exe", 100),
            proc_entry(20, 10, "alacritty.exe", 200),
            proc_entry(30, 20, "mpv.exe", 300),
        ]);
        let candidates = [
            candidate(1, 10, "WindowsTerminal.exe", 100, false),
            candidate(2, 20, "alacritty.exe", 200, false),
        ];
        assert_eq!(
            find_swallow_ancestor(30, &procs, &candidates),
            Some(WindowId(2))
        );
    }

    #[test]
    fn pid_reuse_rejected_via_creation_time_ordering() {
        let procs = process_table([
            proc_entry(10, 1, "WindowsTerminal.exe", 500),
            proc_entry(20, 10, "pwsh.exe", 400),
            proc_entry(30, 20, "mpv.exe", 600),
        ]);
        let candidates = [candidate(1, 10, "WindowsTerminal.exe", 500, false)];
        assert_eq!(find_swallow_ancestor(30, &procs, &candidates), None);

        // Candidate window timestamp newer than child process also rejects.
        let procs_cand_newer = process_table([
            proc_entry(10, 1, "alacritty.exe", 0),
            proc_entry(20, 10, "mpv.exe", 300),
        ]);
        let newer_candidate = [candidate(9, 10, "alacritty.exe", 500, false)];
        assert_eq!(
            find_swallow_ancestor(20, &procs_cand_newer, &newer_candidate),
            None
        );
    }

    #[test]
    fn cycles_self_parent_zero_pid_and_hop_limit_terminate_safely() {
        let candidates = [candidate(1, 99, "alacritty.exe", 100, false)];

        // Two-node cycle.
        let cycle = process_table([
            proc_entry(10, 20, "pwsh.exe", 200),
            proc_entry(20, 10, "cmd.exe", 200),
        ]);
        assert_eq!(find_swallow_ancestor(10, &cycle, &candidates), None);

        // Self-parent.
        let self_parent = process_table([proc_entry(10, 10, "pwsh.exe", 200)]);
        assert_eq!(find_swallow_ancestor(10, &self_parent, &candidates), None);

        // Zero child PID and zero parent PID.
        let zero_parent = process_table([proc_entry(10, 0, "pwsh.exe", 200)]);
        assert_eq!(find_swallow_ancestor(0, &zero_parent, &candidates), None);
        assert_eq!(find_swallow_ancestor(10, &zero_parent, &candidates), None);

        // 9 hops exceeds MAX_SWALLOW_HOPS (8).
        let mut deep = HashMap::new();
        deep.insert(1, proc_entry(1, 0, "alacritty.exe", 10));
        for pid in 2..=10 {
            deep.insert(
                pid,
                proc_entry(pid, pid - 1, "pwsh.exe", u64::from(pid) * 10),
            );
        }
        let root_cand = [candidate(5, 1, "alacritty.exe", 10, false)];
        assert_eq!(
            find_swallow_ancestor(9, &deep, &root_cand),
            Some(WindowId(5))
        );
        assert_eq!(find_swallow_ancestor(10, &deep, &root_cand), None);
    }

    #[test]
    fn non_terminal_ancestor_rejected_unless_explicit_rule_enabled() {
        let procs = process_table([
            proc_entry(100, 1, "my-custom-term.exe", 100),
            proc_entry(200, 100, "zathura.exe", 200),
        ]);
        let implicit = [candidate(3, 100, "my-custom-term.exe", 100, false)];
        assert_eq!(find_swallow_ancestor(200, &procs, &implicit), None);

        let explicit = [candidate(3, 100, "my-custom-term.exe", 100, true)];
        assert_eq!(
            find_swallow_ancestor(200, &procs, &explicit),
            Some(WindowId(3))
        );
    }

    #[test]
    fn multi_window_shared_pid_prefers_first_candidate() {
        let procs = process_table([
            proc_entry(10, 1, "WindowsTerminal.exe", 100),
            proc_entry(20, 10, "OpenConsole.exe", 200),
            proc_entry(30, 20, "pwsh.exe", 300),
            proc_entry(40, 30, "mpv.exe", 400),
        ]);
        let focused_first = [
            candidate(2, 10, "WindowsTerminal.exe", 100, false),
            candidate(1, 10, "WindowsTerminal.exe", 100, false),
        ];
        assert_eq!(
            find_swallow_ancestor(40, &procs, &focused_first),
            Some(WindowId(2))
        );

        let other_first = [
            candidate(1, 10, "WindowsTerminal.exe", 100, false),
            candidate(2, 10, "WindowsTerminal.exe", 100, false),
        ];
        assert_eq!(
            find_swallow_ancestor(40, &procs, &other_first),
            Some(WindowId(1))
        );
    }

    #[test]
    fn brokered_or_detached_child_classifies_parents() {
        let procs = process_table([
            proc_entry(100, 0, "orphan-zero.exe", 1_000),
            proc_entry(101, 9999, "code-child.exe", 1_000),
            proc_entry(200, 1, "svchost.exe", 100),
            proc_entry(102, 200, "Notepad.exe", 1_000),
            proc_entry(201, 1, "RuntimeBroker.exe", 100),
            proc_entry(103, 201, "mspaint.exe", 1_000),
            proc_entry(202, 1, "explorer.exe", 50),
            proc_entry(104, 202, "explorer.exe", 1_000),
            proc_entry(300, 1, "Discord.exe", 100),
            proc_entry(105, 300, "browser.exe", 1_000),
            proc_entry(301, 1, "steam.exe", 100),
            proc_entry(106, 301, "game.exe", 1_000),
            proc_entry(302, 1, "pwsh.exe", 100),
            proc_entry(107, 302, "unrelated-shell-child.exe", 1_000),
        ]);

        assert!(is_brokered_or_detached_child(100, &procs));
        assert!(is_brokered_or_detached_child(101, &procs));
        assert!(is_brokered_or_detached_child(102, &procs));
        assert!(is_brokered_or_detached_child(103, &procs));
        assert!(is_brokered_or_detached_child(104, &procs));
        assert!(!is_brokered_or_detached_child(105, &procs));
        assert!(!is_brokered_or_detached_child(106, &procs));
        assert!(!is_brokered_or_detached_child(107, &procs));
        assert!(!is_brokered_or_detached_child(404, &procs));
    }

    fn base_brokered_ctx() -> BrokeredSwallowContext {
        BrokeredSwallowContext {
            focused_terminal: WindowId(7),
            terminal_hwnd: 0x1001,
            child_hwnd: 0x2002,
            prev_fg_hwnd: Some(0x1001),
            prev_fg_pid: None,
            enter: Some(crate::win32::hooks::AppEnterEvent {
                hwnd: 0x1001,
                tick_ms: 10_000,
                seq: 5,
            }),
            consumed_enter_seq: 4,
            now_tick_ms: 10_800,
            last_wm_tick_ms: 9_000,
            launcher_active: false,
        }
    }

    #[test]
    fn brokered_swallow_matches_msix_shim_explorer_and_early_child_fg() {
        let candidates = [candidate(7, 10, "WindowsTerminal.exe", 500, false)];
        let ctx = base_brokered_ctx();
        let expected = Some(SwallowMatch::Brokered {
            terminal: WindowId(7),
            enter_seq: 5,
        });

        // Windows 11 MSIX: svchost.exe -> Notepad.exe.
        let msix = process_table([
            proc_entry(200, 1, "svchost.exe", 100),
            proc_entry(300, 200, "Notepad.exe", 1_000),
        ]);
        let matched = find_brokered_swallow_target(300, &msix, &candidates, &ctx);
        assert_eq!(matched, expected);
        assert_eq!(matched.map(SwallowMatch::terminal), Some(WindowId(7)));
        assert_eq!(matched.and_then(SwallowMatch::consumed_enter_seq), Some(5));

        // Exited CLI shim: Code.exe with missing parent PID.
        let orphan_shim = process_table([proc_entry(301, 9999, "Code.exe", 1_000)]);
        assert_eq!(
            find_brokered_swallow_target(301, &orphan_shim, &candidates, &ctx),
            expected
        );

        // Pre-existing explorer.exe older than the focused terminal.
        let older_explorer = process_table([
            proc_entry(202, 1, "explorer.exe", 50),
            proc_entry(302, 202, "explorer.exe", 1_000),
        ]);
        assert_eq!(
            find_brokered_swallow_target(302, &older_explorer, &candidates, &ctx),
            expected
        );

        // Child already took foreground before `window_shown` ran.
        let child_fg_ctx = BrokeredSwallowContext {
            prev_fg_hwnd: Some(0x2002),
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &child_fg_ctx),
            expected
        );
    }

    #[test]
    fn brokered_swallow_rejects_invalid_context_and_unrelated_parents() {
        let candidates = [candidate(7, 10, "WindowsTerminal.exe", 500, false)];
        let msix = process_table([
            proc_entry(200, 1, "svchost.exe", 100),
            proc_entry(300, 200, "Notepad.exe", 1_000),
        ]);
        let ctx = base_brokered_ctx();

        let launcher = BrokeredSwallowContext {
            launcher_active: true,
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &launcher),
            None
        );

        let wm_after_enter = BrokeredSwallowContext {
            last_wm_tick_ms: 10_001,
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &wm_after_enter),
            None
        );

        let stale = BrokeredSwallowContext {
            now_tick_ms: 10_000 + BROKERED_SWALLOW_WINDOW_MS + 1,
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &stale),
            None
        );

        let clock_before_enter = BrokeredSwallowContext {
            now_tick_ms: 9_999,
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &clock_before_enter),
            None
        );

        let already_consumed = BrokeredSwallowContext {
            consumed_enter_seq: 5,
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &already_consumed),
            None
        );

        let wrong_enter_hwnd = BrokeredSwallowContext {
            enter: Some(crate::win32::hooks::AppEnterEvent {
                hwnd: 0x9999,
                tick_ms: 10_000,
                seq: 5,
            }),
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &wrong_enter_hwnd),
            None
        );

        let other_prev_fg = BrokeredSwallowContext {
            prev_fg_hwnd: Some(0x3003),
            ..ctx
        };
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &candidates, &other_prev_fg),
            None
        );

        let same_pid_as_terminal = process_table([
            proc_entry(200, 1, "svchost.exe", 100),
            proc_entry(10, 200, "WindowsTerminal.exe", 500),
        ]);
        assert_eq!(
            find_brokered_swallow_target(10, &same_pid_as_terminal, &candidates, &ctx),
            None
        );

        let unrelated_parent = process_table([
            proc_entry(400, 1, "Discord.exe", 100),
            proc_entry(401, 400, "browser.exe", 1_000),
        ]);
        assert_eq!(
            find_brokered_swallow_target(401, &unrelated_parent, &candidates, &ctx),
            None
        );

        let non_terminal = [candidate(7, 10, "not-a-terminal.exe", 500, false)];
        assert_eq!(
            find_brokered_swallow_target(300, &msix, &non_terminal, &ctx),
            None
        );
    }
}

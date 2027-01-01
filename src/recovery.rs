use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::model::HandleFingerprint;
use crate::win32::PlatformBackend;

/// Named Win32 event allowing an independent emergency stop even when the main event loop hangs.
pub const EMERGENCY_STOP_EVENT_NAME: &str = "Local\\MotionWM_EmergencyStop_V1";

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Serialize, Deserialize)]
struct JournalEntry {
    hwnd: isize,
    pid: u32,
}

impl From<HandleFingerprint> for JournalEntry {
    fn from(fp: HandleFingerprint) -> Self {
        Self {
            hwnd: fp.hwnd,
            pid: fp.pid,
        }
    }
}

impl From<JournalEntry> for HandleFingerprint {
    fn from(e: JournalEntry) -> Self {
        Self {
            hwnd: e.hwnd,
            pid: e.pid,
        }
    }
}

/// State recorded before MotionWM hides the Windows taskbar so clean teardown,
/// emergency stop, or `motionwm recover` can put it back the way the user had it.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct TaskbarRecovery {
    /// True if MotionWM turned on Windows' auto-hide flag (`ABS_AUTOHIDE`) so
    /// restoring turns it back off.
    pub restore_autohide: bool,
}

/// Original native DWM backdrop state recorded before MotionWM modifies a window so
/// clean teardown, emergency stop, or `motionwm recover` can restore the app's exact
/// prior backdrop after a crash.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct BackdropRecovery {
    pub hwnd: isize,
    pub pid: u32,
    /// Original `DWMWA_SYSTEMBACKDROP_TYPE` value queried before first override (Win11 22H2+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_system_backdrop: Option<u32>,
    /// True if MotionWM enabled `ACCENT_ENABLE_BLURBEHIND` (`legacy_blur`) on this window.
    #[serde(default)]
    pub restore_legacy_blur: bool,
}

impl BackdropRecovery {
    pub const fn fingerprint(self) -> HandleFingerprint {
        HandleFingerprint {
            hwnd: self.hwnd,
            pid: self.pid,
        }
    }
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
struct PersistedJournal {
    hidden_windows: Vec<JournalEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    taskbar: Option<TaskbarRecovery>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    backdrops: Vec<BackdropRecovery>,
}

#[derive(Clone, Default, Debug)]
struct JournalState {
    hidden: BTreeSet<JournalEntry>,
    taskbar: Option<TaskbarRecovery>,
    backdrops: BTreeMap<JournalEntry, BackdropRecovery>,
}

#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct RecoveryReport {
    pub attempted: usize,
    pub restored: usize,
    pub skipped_stale: usize,
    pub failed: usize,
    pub taskbar_restored: bool,
    pub backdrops_restored: usize,
}

/// Independent crash & emergency-stop recovery journal tracking every window cloaked by MotionWM
/// and whether MotionWM hid the Windows taskbar. Persists to disk on changes so an external
/// `motionwm recover` invocation can restore everything even if the main process crashes or hangs.
#[derive(Clone, Debug)]
pub struct RecoveryJournal {
    path: Option<PathBuf>,
    state: Arc<Mutex<JournalState>>,
}

impl RecoveryJournal {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Arc::new(Mutex::new(JournalState::default())),
        }
    }

    pub fn with_file(path: PathBuf) -> Self {
        let mut state = JournalState::default();
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<PersistedJournal>(&raw)
        {
            for entry in parsed.hidden_windows {
                state.hidden.insert(entry);
            }
            state.taskbar = parsed.taskbar;
            for record in parsed.backdrops {
                state.backdrops.insert(record.fingerprint().into(), record);
            }
        }
        Self {
            path: Some(path),
            state: Arc::new(Mutex::new(state)),
        }
    }

    pub fn default_journal_path() -> PathBuf {
        std::env::temp_dir()
            .join("MotionWM")
            .join("recovery-journal.json")
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn hidden_count(&self) -> usize {
        self.state
            .lock()
            .expect("recovery journal lock poisoned")
            .hidden
            .len()
    }

    pub fn contains(&self, fp: HandleFingerprint) -> bool {
        self.state
            .lock()
            .expect("recovery journal lock poisoned")
            .hidden
            .contains(&fp.into())
    }

    pub fn taskbar_recovery(&self) -> Option<TaskbarRecovery> {
        self.state
            .lock()
            .expect("recovery journal lock poisoned")
            .taskbar
    }

    pub fn record_taskbar_hidden(&self, record: TaskbarRecovery) -> std::io::Result<()> {
        let mut guard = self.state.lock().expect("recovery journal lock poisoned");
        let previous = guard.taskbar;
        if previous == Some(record) {
            return Ok(());
        }
        guard.taskbar = Some(record);
        if let Err(err) = self.persist_locked(&guard) {
            guard.taskbar = previous;
            return Err(err);
        }
        Ok(())
    }

    pub fn record_taskbar_restored(&self) {
        let mut guard = self.state.lock().expect("recovery journal lock poisoned");
        if guard.taskbar.take().is_some() {
            let _ = self.persist_locked(&guard);
        }
    }

    pub fn backdrop_count(&self) -> usize {
        self.state
            .lock()
            .expect("recovery journal lock poisoned")
            .backdrops
            .len()
    }

    pub fn record_backdrop(&self, record: BackdropRecovery) -> std::io::Result<()> {
        let key: JournalEntry = record.fingerprint().into();
        let mut guard = self.state.lock().expect("recovery journal lock poisoned");
        let previous = guard.backdrops.get(&key).copied();
        let merged = match previous {
            Some(prev) => BackdropRecovery {
                hwnd: record.hwnd,
                pid: record.pid,
                original_system_backdrop: prev
                    .original_system_backdrop
                    .or(record.original_system_backdrop),
                restore_legacy_blur: prev.restore_legacy_blur || record.restore_legacy_blur,
            },
            None => record,
        };
        if previous == Some(merged) {
            return Ok(());
        }
        guard.backdrops.insert(key, merged);
        if let Err(err) = self.persist_locked(&guard) {
            match previous {
                Some(prev) => {
                    guard.backdrops.insert(key, prev);
                }
                None => {
                    guard.backdrops.remove(&key);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn backdrop_record(&self, fp: HandleFingerprint) -> Option<BackdropRecovery> {
        let key: JournalEntry = fp.into();
        self.state
            .lock()
            .expect("recovery journal lock poisoned")
            .backdrops
            .get(&key)
            .copied()
    }

    pub fn record_backdrop_restored(&self, fp: HandleFingerprint) {
        let key: JournalEntry = fp.into();
        let mut guard = self.state.lock().expect("recovery journal lock poisoned");
        if guard.backdrops.remove(&key).is_some() {
            let _ = self.persist_locked(&guard);
        }
    }

    pub fn record_hidden(&self, fp: HandleFingerprint) -> std::io::Result<()> {
        self.record_hidden_batch(std::iter::once(fp)).map(|_| ())
    }

    /// Only new obligations can be retired if a hide fails. An older record may
    /// represent a previous reveal that failed and must remain recoverable.
    pub(crate) fn record_hidden_batch(
        &self,
        windows: impl ExactSizeIterator<Item = HandleFingerprint>,
    ) -> std::io::Result<Vec<HandleFingerprint>> {
        if windows.len() == 0 {
            return Ok(Vec::new());
        }
        let mut guard = self.state.lock().expect("recovery journal lock poisoned");
        let mut added = Vec::with_capacity(windows.len());
        for fp in windows {
            if guard.hidden.insert(fp.into()) {
                added.push(fp);
            }
        }
        if !added.is_empty()
            && let Err(err) = self.persist_locked(&guard)
        {
            for fp in added {
                guard.hidden.remove(&fp.into());
            }
            return Err(err);
        }
        Ok(added)
    }

    pub fn record_visible(&self, fp: HandleFingerprint) {
        self.record_visible_batch(&[fp]);
    }

    pub(crate) fn record_visible_batch(&self, windows: &[HandleFingerprint]) {
        if windows.is_empty() {
            return;
        }
        let mut guard = self.state.lock().expect("recovery journal lock poisoned");
        let before = guard.hidden.len();
        for &fp in windows {
            guard.hidden.remove(&fp.into());
        }
        if guard.hidden.len() != before {
            let _ = self.persist_locked(&guard);
        }
    }

    /// Idempotently restores every hidden window whose handle still matches its original PID,
    /// plus the Windows taskbar if a prior session left it hidden.
    /// Safe to invoke twice or from an independent recovery process after a crash.
    pub fn restore_all<B: PlatformBackend>(&self, backend: &mut B) -> RecoveryReport {
        self.restore(backend, true, true)
    }

    /// Restores only cloaked windows, leaving any persisted taskbar record intact so a
    /// restarting session with `hide_taskbar = true` does not flash the taskbar back on.
    pub fn restore_windows_only<B: PlatformBackend>(&self, backend: &mut B) -> RecoveryReport {
        self.restore(backend, true, false)
    }

    /// The watchdog can race a hide in progress. Only teardown may retire records.
    pub fn restore_snapshot<B: PlatformBackend>(&self, backend: &mut B) -> RecoveryReport {
        self.restore(backend, false, true)
    }

    fn restore<B: PlatformBackend>(
        &self,
        backend: &mut B,
        retire: bool,
        include_taskbar: bool,
    ) -> RecoveryReport {
        let (entries, taskbar, backdrops): (
            Vec<HandleFingerprint>,
            Option<TaskbarRecovery>,
            Vec<BackdropRecovery>,
        ) = {
            let guard = self.state.lock().expect("recovery journal lock poisoned");
            (
                guard.hidden.iter().copied().map(Into::into).collect(),
                if include_taskbar { guard.taskbar } else { None },
                guard.backdrops.values().copied().collect(),
            )
        };

        let mut report = RecoveryReport {
            attempted: entries.len(),
            ..Default::default()
        };

        let mut restored = Vec::new();
        for fp in entries {
            if !backend.is_window_valid(fp) {
                report.skipped_stale += 1;
                restored.push(fp);
                continue;
            }
            match backend.restore_visibility(fp) {
                Ok(()) => {
                    report.restored += 1;
                    restored.push(fp);
                }
                Err(_) => report.failed += 1,
            }
        }

        let mut restored_backdrops = Vec::new();
        for record in backdrops {
            let fp = record.fingerprint();
            if !backend.is_window_valid(fp) {
                restored_backdrops.push(fp);
                continue;
            }
            match backend.restore_backdrop(fp, record) {
                Ok(()) => {
                    report.backdrops_restored += 1;
                    restored_backdrops.push(fp);
                }
                Err(_) => report.failed += 1,
            }
        }

        if let Some(record) = taskbar {
            match backend.restore_taskbar(record) {
                Ok(()) => {
                    report.taskbar_restored = true;
                    if retire {
                        self.record_taskbar_restored();
                    }
                }
                Err(_) => report.failed += 1,
            }
        }

        if retire {
            self.record_visible_batch(&restored);
            if !restored_backdrops.is_empty() {
                let mut guard = self.state.lock().expect("recovery journal lock poisoned");
                let before = guard.backdrops.len();
                for fp in restored_backdrops {
                    guard.backdrops.remove(&fp.into());
                }
                if guard.backdrops.len() != before {
                    let _ = self.persist_locked(&guard);
                }
            }
        }
        report
    }

    fn persist_locked(&self, state: &JournalState) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let payload = PersistedJournal {
            hidden_windows: state.hidden.iter().copied().collect(),
            taskbar: state.taskbar,
            backdrops: state.backdrops.values().copied().collect(),
        };
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(&payload)?)?;
        fs::rename(&tmp, path)
    }
}

/// Signals the independent emergency-stop event so any hung MotionWM session immediately restores windows.
#[cfg(windows)]
pub fn signal_emergency_stop() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::core::PCWSTR;

    let name: Vec<u16> = EMERGENCY_STOP_EVENT_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => {
            let ok = unsafe { SetEvent(handle) }.is_ok();
            let _ = unsafe { CloseHandle(handle) };
            ok
        }
        Err(_) => false,
    }
}

#[cfg(not(windows))]
pub fn signal_emergency_stop() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;
    use crate::win32::PlatformError;

    #[derive(Default)]
    struct MockTaskbarBackend {
        restored: Vec<TaskbarRecovery>,
        fail_taskbar: bool,
    }

    impl PlatformBackend for MockTaskbarBackend {
        fn is_window_valid(&self, _fp: HandleFingerprint) -> bool {
            false
        }
        fn is_window_minimized(&self, _hwnd: isize) -> bool {
            false
        }
        fn is_window_maximized(&self, _hwnd: isize) -> bool {
            false
        }
        fn extended_frame_bounds(&self, _hwnd: isize) -> Option<Rect> {
            None
        }
        fn set_bounds(&mut self, _fp: HandleFingerprint, _r: Rect) -> Result<(), PlatformError> {
            Ok(())
        }
        fn set_cloaked(&mut self, _fp: HandleFingerprint, _c: bool) -> Result<(), PlatformError> {
            Ok(())
        }
        fn focus_window(&mut self, _fp: HandleFingerprint) -> Result<(), PlatformError> {
            Ok(())
        }
        fn foreground_hwnd(&self) -> Option<isize> {
            None
        }
        fn restore_taskbar(&mut self, record: TaskbarRecovery) -> Result<(), PlatformError> {
            if self.fail_taskbar {
                return Err(PlatformError::NoAnswer(0));
            }
            self.restored.push(record);
            Ok(())
        }
    }

    #[test]
    fn taskbar_recovery_persists_and_restores_across_restarts() {
        let dir =
            std::env::temp_dir().join(format!("motionwm-taskbar-journal-{}", std::process::id()));
        let path = dir.join("recovery-journal.json");
        let _ = fs::remove_file(&path);

        // Old journal JSON without a `taskbar` field still loads cleanly.
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, r#"{"hidden_windows":[]}"#).unwrap();
        let legacy = RecoveryJournal::with_file(path.clone());
        assert_eq!(legacy.taskbar_recovery(), None);

        let record = TaskbarRecovery {
            restore_autohide: true,
        };
        legacy.record_taskbar_hidden(record).unwrap();

        let reloaded = RecoveryJournal::with_file(path.clone());
        assert_eq!(reloaded.taskbar_recovery(), Some(record));

        // Watchdog snapshot restores without retiring the record.
        let mut backend = MockTaskbarBackend::default();
        let snap = reloaded.restore_snapshot(&mut backend);
        assert!(snap.taskbar_restored);
        assert_eq!(backend.restored, vec![record]);
        assert_eq!(reloaded.taskbar_recovery(), Some(record));

        // Window-only recovery leaves the taskbar record intact for a restarting hide_taskbar session.
        backend.restored.clear();
        let win_only = reloaded.restore_windows_only(&mut backend);
        assert!(!win_only.taskbar_restored);
        assert!(backend.restored.is_empty());
        assert_eq!(reloaded.taskbar_recovery(), Some(record));

        // Failed restoration preserves the record so a later recovery can retry.
        backend.fail_taskbar = true;
        let failed = reloaded.restore_all(&mut backend);
        assert!(!failed.taskbar_restored);
        assert_eq!(failed.failed, 1);
        assert_eq!(reloaded.taskbar_recovery(), Some(record));

        // Full restoration retires the record both in memory and on disk.
        backend.fail_taskbar = false;
        let done = reloaded.restore_all(&mut backend);
        assert!(done.taskbar_restored);
        assert_eq!(done.failed, 0);
        assert_eq!(backend.restored, vec![record]);
        assert_eq!(reloaded.taskbar_recovery(), None);
        assert_eq!(
            RecoveryJournal::with_file(path.clone()).taskbar_recovery(),
            None
        );

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn backdrop_recovery_persists_and_restores_across_crash_restarts() {
        #[derive(Default)]
        struct MockBackdropBackend {
            valid: Vec<HandleFingerprint>,
            restored: Vec<BackdropRecovery>,
        }
        impl PlatformBackend for MockBackdropBackend {
            fn is_window_valid(&self, fp: HandleFingerprint) -> bool {
                self.valid.contains(&fp)
            }
            fn is_window_minimized(&self, _hwnd: isize) -> bool {
                false
            }
            fn is_window_maximized(&self, _hwnd: isize) -> bool {
                false
            }
            fn extended_frame_bounds(&self, _hwnd: isize) -> Option<Rect> {
                None
            }
            fn set_bounds(
                &mut self,
                _fp: HandleFingerprint,
                _r: Rect,
            ) -> Result<(), PlatformError> {
                Ok(())
            }
            fn set_cloaked(
                &mut self,
                _fp: HandleFingerprint,
                _c: bool,
            ) -> Result<(), PlatformError> {
                Ok(())
            }
            fn focus_window(&mut self, _fp: HandleFingerprint) -> Result<(), PlatformError> {
                Ok(())
            }
            fn foreground_hwnd(&self) -> Option<isize> {
                None
            }
            fn restore_backdrop(
                &mut self,
                _fp: HandleFingerprint,
                record: BackdropRecovery,
            ) -> Result<(), PlatformError> {
                self.restored.push(record);
                Ok(())
            }
        }

        let dir =
            std::env::temp_dir().join(format!("motionwm-backdrop-journal-{}", std::process::id()));
        let path = dir.join("recovery-journal.json");
        let _ = fs::remove_file(&path);

        let journal = RecoveryJournal::with_file(path.clone());
        let fp_live = HandleFingerprint {
            hwnd: 0x101,
            pid: 1,
        };
        let fp_stale = HandleFingerprint {
            hwnd: 0x102,
            pid: 2,
        };
        // First override captures original Mica Alt (4); subsequent legacy blur merges without
        // losing the original system backdrop value.
        journal
            .record_backdrop(BackdropRecovery {
                hwnd: fp_live.hwnd,
                pid: fp_live.pid,
                original_system_backdrop: Some(4),
                restore_legacy_blur: false,
            })
            .unwrap();
        journal
            .record_backdrop(BackdropRecovery {
                hwnd: fp_live.hwnd,
                pid: fp_live.pid,
                original_system_backdrop: Some(2),
                restore_legacy_blur: true,
            })
            .unwrap();
        journal
            .record_backdrop(BackdropRecovery {
                hwnd: fp_stale.hwnd,
                pid: fp_stale.pid,
                original_system_backdrop: Some(0),
                restore_legacy_blur: false,
            })
            .unwrap();

        let reloaded = RecoveryJournal::with_file(path.clone());
        assert_eq!(reloaded.backdrop_count(), 2);

        let mut backend = MockBackdropBackend {
            valid: vec![fp_live],
            restored: Vec::new(),
        };
        let report = reloaded.restore_all(&mut backend);
        assert_eq!(report.backdrops_restored, 1);
        assert_eq!(backend.restored.len(), 1);
        assert_eq!(backend.restored[0].original_system_backdrop, Some(4));
        assert!(backend.restored[0].restore_legacy_blur);
        assert_eq!(reloaded.backdrop_count(), 0);
        assert_eq!(RecoveryJournal::with_file(path.clone()).backdrop_count(), 0);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
    }
}

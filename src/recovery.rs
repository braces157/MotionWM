use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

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

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
struct PersistedJournal {
    hidden_windows: Vec<JournalEntry>,
}

#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct RecoveryReport {
    pub attempted: usize,
    pub restored: usize,
    pub skipped_stale: usize,
    pub failed: usize,
}

struct AsyncPersistState {
    pending: Option<Vec<JournalEntry>>,
    shutdown: bool,
}

struct AsyncPersister {
    state: Arc<(Mutex<AsyncPersistState>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for AsyncPersister {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AsyncPersister")
    }
}

impl AsyncPersister {
    fn spawn(path: PathBuf) -> Self {
        let state = Arc::new((
            Mutex::new(AsyncPersistState {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&state);
        let handle = std::thread::Builder::new()
            .name("motionwm-recovery-io".to_owned())
            .spawn(move || {
                let (lock, cv) = &*bg;
                loop {
                    let batch = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if let Some(entries) = guard.pending.take() {
                            Some(entries)
                        } else if guard.shutdown {
                            break;
                        } else {
                            None
                        }
                    };
                    if let Some(entries) = batch {
                        let _ = write_journal_atomic(&path, &entries);
                    }
                }
            })
            .expect("spawn motionwm-recovery-io");
        Self {
            state,
            worker: Mutex::new(Some(handle)),
        }
    }

    fn enqueue(&self, entries: Vec<JournalEntry>) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending = Some(entries);
        cv.notify_one();
    }
}

impl Drop for AsyncPersister {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            cv.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

fn write_journal_atomic(path: &Path, entries: &[JournalEntry]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = PersistedJournal {
        hidden_windows: entries.to_vec(),
    };
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(&payload)?)?;
    fs::rename(&tmp, path)
}

/// Independent crash & emergency-stop recovery journal tracking every window cloaked by MotionWM.
/// Persists to disk on changes so an external `motionwm recover` invocation can uncloak every
/// hidden window even if the main manager process crashes or hangs.
#[derive(Clone, Debug)]
pub struct RecoveryJournal {
    path: Option<PathBuf>,
    hidden: Arc<Mutex<BTreeSet<JournalEntry>>>,
    async_io: Option<Arc<AsyncPersister>>,
}

impl RecoveryJournal {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            hidden: Arc::new(Mutex::new(BTreeSet::new())),
            async_io: None,
        }
    }

    pub fn with_file(path: PathBuf) -> Self {
        let mut set = BTreeSet::new();
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<PersistedJournal>(&raw)
        {
            for entry in parsed.hidden_windows {
                set.insert(entry);
            }
        }
        Self {
            path: Some(path),
            hidden: Arc::new(Mutex::new(set)),
            async_io: None,
        }
    }

    /// Creates a file-backed journal whose hot-path writes run coalesced on a dedicated
    /// background I/O thread so window transitions never block on filesystem writes/renames.
    pub fn with_async_file(path: PathBuf) -> Self {
        let mut journal = Self::with_file(path.clone());
        journal.async_io = Some(Arc::new(AsyncPersister::spawn(path)));
        journal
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
        self.hidden
            .lock()
            .expect("recovery journal lock poisoned")
            .len()
    }

    pub fn contains(&self, fp: HandleFingerprint) -> bool {
        self.hidden
            .lock()
            .expect("recovery journal lock poisoned")
            .contains(&fp.into())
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
        let mut guard = self.hidden.lock().expect("recovery journal lock poisoned");
        let mut added = Vec::with_capacity(windows.len());
        for fp in windows {
            if guard.insert(fp.into()) {
                added.push(fp);
            }
        }
        if !added.is_empty()
            && let Err(err) = self.persist_locked(&guard)
        {
            for fp in added {
                guard.remove(&fp.into());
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
        let mut guard = self.hidden.lock().expect("recovery journal lock poisoned");
        let before = guard.len();
        for &fp in windows {
            guard.remove(&fp.into());
        }
        if guard.len() != before {
            let _ = self.persist_locked(&guard);
        }
    }

    /// Idempotently restores every hidden window whose handle still matches its original PID.
    /// Safe to invoke twice or from an independent recovery process after a crash.
    pub fn restore_all<B: PlatformBackend>(&self, backend: &mut B) -> RecoveryReport {
        self.restore(backend, true)
    }

    /// The watchdog can race a hide in progress. Only teardown may retire records.
    pub fn restore_snapshot<B: PlatformBackend>(&self, backend: &mut B) -> RecoveryReport {
        self.restore(backend, false)
    }

    fn restore<B: PlatformBackend>(&self, backend: &mut B, retire: bool) -> RecoveryReport {
        let entries: Vec<HandleFingerprint> = {
            let guard = self.hidden.lock().expect("recovery journal lock poisoned");
            guard.iter().copied().map(Into::into).collect()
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
            match backend.set_cloaked(fp, false) {
                Ok(()) => {
                    report.restored += 1;
                    restored.push(fp);
                }
                Err(_) => report.failed += 1,
            }
        }

        if retire {
            self.record_visible_batch(&restored);
        }
        report
    }

    fn persist_locked(&self, set: &BTreeSet<JournalEntry>) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let entries: Vec<JournalEntry> = set.iter().copied().collect();
        if let Some(ref persister) = self.async_io {
            persister.enqueue(entries);
            return Ok(());
        }
        write_journal_atomic(path, &entries)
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

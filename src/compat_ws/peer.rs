use std::ffi::OsString;
use std::net::{SocketAddr, TcpStream};
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, FILETIME, HANDLE,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

const MAX_WEBVIEW_HOPS: usize = 3;

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open(pid: u32) -> Option<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        if handle.is_invalid() {
            return None;
        }
        Some(Self(handle))
    }

    fn image_path(&self) -> Option<PathBuf> {
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                self.0,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )
        }
        .ok()?;
        Some(PathBuf::from(OsString::from_wide(&path[..len as usize])))
    }

    fn creation_time(&self) -> Option<u64> {
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(self.0, &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Returns the trusted host identity (`leaf_pid` + creation time for direct matches,
/// or the trusted ancestor host identity for verified WebView2 helper chains).
pub(super) fn trusted(stream: &TcpStream, allowed: &[PathBuf]) -> Option<super::BarHostId> {
    if allowed.is_empty() {
        return None;
    }
    let (Ok(client), Ok(server)) = (stream.peer_addr(), stream.local_addr()) else {
        return None;
    };
    if !client.ip().is_loopback() || !server.ip().is_loopback() {
        return None;
    }
    let leaf_pid = owner(client, server)?;
    let leaf_handle = ProcessHandle::open(leaf_pid)?;
    let leaf_path = leaf_handle.image_path()?;
    // Recheck while handles pin each process in case a PID was recycled.
    if matches_allowed(&leaf_path, allowed) {
        let creation_time = leaf_handle.creation_time()?;
        return (owner(client, server) == Some(leaf_pid)).then_some(super::BarHostId {
            pid: leaf_pid,
            creation_time,
        });
    }
    let ops = Win32ProcessOps { client, server };
    ancestor_chain_trusted(leaf_pid, leaf_handle, leaf_path, allowed, &ops)
}

fn normalize_windows_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.to_lowercase()
}

fn paths_equal_windows(a: &Path, b: &Path) -> bool {
    normalize_windows_path(a) == normalize_windows_path(b)
}

fn matches_allowed(image: &Path, allowed: &[PathBuf]) -> bool {
    allowed
        .iter()
        .any(|p| p.is_absolute() && paths_equal_windows(image, p))
}

fn normalized_components(path: &Path) -> Option<Vec<String>> {
    let s = path.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if s.split('\\').any(|seg| seg == "." || seg == "..") {
        return None;
    }
    let mut out = Vec::new();
    for comp in Path::new(s).components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str().to_string_lossy().to_lowercase()),
            Component::RootDir => out.push("\\".to_string()),
            Component::Normal(n) => out.push(n.to_string_lossy().to_lowercase()),
            Component::CurDir | Component::ParentDir => return None,
        }
    }
    Some(out)
}

fn is_webview2_runtime_in_roots(path: &Path, roots: &[PathBuf]) -> bool {
    let Some(parts) = normalized_components(path) else {
        return false;
    };
    if parts.len() < 2 {
        return false;
    }
    roots.iter().any(|root| {
        let Some(root_parts) = normalized_components(root) else {
            return false;
        };
        if root_parts.len() < 2 || root_parts[1] != "\\" {
            return false;
        }
        let Some(tail) = parts.strip_prefix(root_parts.as_slice()) else {
            return false;
        };
        matches!(
            tail,
            [microsoft, edge_webview, application, version, exe]
                if microsoft == "microsoft"
                    && edge_webview == "edgewebview"
                    && application == "application"
                    && !version.is_empty()
                    && exe == "msedgewebview2.exe"
        )
    })
}

fn is_webview2_runtime(path: &Path) -> bool {
    let roots: Vec<PathBuf> = ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .collect();
    is_webview2_runtime_in_roots(path, &roots)
}

fn creation_order_valid(child_created: u64, parent_created: u64) -> bool {
    child_created >= parent_created
}

trait ProcessOps {
    type Handle;
    fn is_webview(&self, path: &Path) -> bool;
    fn parent_pid(&self, pid: u32) -> Option<u32>;
    fn open(&self, pid: u32) -> Option<Self::Handle>;
    fn creation_time(&self, handle: &Self::Handle) -> Option<u64>;
    fn image_path(&self, handle: &Self::Handle) -> Option<PathBuf>;
    fn owner_matches(&self, leaf_pid: u32) -> bool;
}

struct Win32ProcessOps {
    client: SocketAddr,
    server: SocketAddr,
}

impl ProcessOps for Win32ProcessOps {
    type Handle = ProcessHandle;

    fn is_webview(&self, path: &Path) -> bool {
        is_webview2_runtime(path)
    }

    fn parent_pid(&self, pid: u32) -> Option<u32> {
        parent_pid(pid)
    }

    fn open(&self, pid: u32) -> Option<Self::Handle> {
        ProcessHandle::open(pid)
    }

    fn creation_time(&self, handle: &Self::Handle) -> Option<u64> {
        handle.creation_time()
    }

    fn image_path(&self, handle: &Self::Handle) -> Option<PathBuf> {
        handle.image_path()
    }

    fn owner_matches(&self, leaf_pid: u32) -> bool {
        owner(self.client, self.server) == Some(leaf_pid)
    }
}

fn ancestor_chain_trusted<O: ProcessOps>(
    leaf_pid: u32,
    leaf_handle: O::Handle,
    leaf_path: PathBuf,
    allowed: &[PathBuf],
    ops: &O,
) -> Option<super::BarHostId> {
    // Keep every opened handle pinned until verification finishes so no PID in
    // the chain can be recycled before the final socket-owner recheck.
    let mut pinned = vec![leaf_handle];
    let mut cur_pid = leaf_pid;
    let mut cur_path = leaf_path;

    for _ in 0..MAX_WEBVIEW_HOPS {
        if !ops.is_webview(&cur_path) {
            return None;
        }
        let parent = ops.parent_pid(cur_pid)?;
        if parent == 0 || parent == cur_pid {
            return None;
        }
        let parent_handle = ops.open(parent)?;
        let cur_handle = pinned.last()?;
        let (Some(child_created), Some(parent_created)) = (
            ops.creation_time(cur_handle),
            ops.creation_time(&parent_handle),
        ) else {
            return None;
        };
        if !creation_order_valid(child_created, parent_created) {
            return None;
        }
        let parent_path = ops.image_path(&parent_handle)?;
        pinned.push(parent_handle);
        if matches_allowed(&parent_path, allowed) {
            return ops.owner_matches(leaf_pid).then_some(super::BarHostId {
                pid: parent,
                creation_time: parent_created,
            });
        }
        cur_pid = parent;
        cur_path = parent_path;
    }
    None
}

fn parent_pid(pid: u32) -> Option<u32> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    if snap.is_invalid() {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            if entry.th32ProcessID == pid {
                found = Some(entry.th32ParentProcessID);
                break;
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snap) };
    found
}

fn owner(client: SocketAddr, server: SocketAddr) -> Option<u32> {
    let family = if client.is_ipv4() { AF_INET } else { AF_INET6 };
    let mut table = vec![0u32; 1024];
    let mut bytes = size_of_val(table.as_slice()) as u32;
    for _ in 0..3 {
        let status = unsafe {
            GetExtendedTcpTable(
                Some(table.as_mut_ptr().cast()),
                &mut bytes,
                false,
                family.0.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER.0 {
            table.resize((bytes as usize).div_ceil(size_of::<u32>()), 0);
            continue;
        }
        if status != ERROR_SUCCESS.0 {
            return None;
        }
        // Match the client half of the connection. The opposite row is MotionWM.
        // Both C tables start with a DWORD count and contain DWORD-aligned rows
        // composed only of integers and byte arrays, so every bit pattern is valid.
        let (&count, data) = table.split_first()?;
        let established = MIB_TCP_STATE_ESTAB.0 as u32;
        let local_port = u32::from(client.port().to_be());
        let remote_port = u32::from(server.port().to_be());
        return match (client, server) {
            (SocketAddr::V4(a), SocketAddr::V4(b)) => {
                let (_, rows, _) = unsafe { data.align_to::<MIB_TCPROW_OWNER_PID>() };
                rows.get(..count as usize)?
                    .iter()
                    .find(|r| {
                        r.dwState == established
                            && r.dwLocalPort == local_port
                            && r.dwRemotePort == remote_port
                            && r.dwLocalAddr.to_ne_bytes() == a.ip().octets()
                            && r.dwRemoteAddr.to_ne_bytes() == b.ip().octets()
                    })
                    .map(|r| r.dwOwningPid)
            }
            (SocketAddr::V6(a), SocketAddr::V6(b)) => {
                let (_, rows, _) = unsafe { data.align_to::<MIB_TCP6ROW_OWNER_PID>() };
                rows.get(..count as usize)?
                    .iter()
                    .find(|r| {
                        r.dwState == established
                            && r.dwLocalPort == local_port
                            && r.dwRemotePort == remote_port
                            && r.ucLocalAddr == a.ip().octets()
                            && r.ucRemoteAddr == b.ip().octets()
                            && r.dwLocalScopeId == a.scope_id().to_be()
                            && r.dwRemoteScopeId == b.scope_id().to_be()
                    })
                    .map(|r| r.dwOwningPid)
            }
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::rc::Rc;

    const WEBVIEW_EXE: &str = r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\msedgewebview2.exe";
    const ZEBAR_EXE: &str = r"C:\Program Files\Zebar\zebar.exe";
    const CMD_EXE: &str = r"C:\Windows\System32\cmd.exe";

    fn pf_roots() -> Vec<PathBuf> {
        vec![
            PathBuf::from(r"C:\Program Files (x86)"),
            PathBuf::from(r"C:\Program Files"),
        ]
    }

    struct MockProc {
        parent_pid: Option<u32>,
        created: Option<u64>,
        path: PathBuf,
    }

    struct FakeHandle {
        pid: u32,
        live: Rc<RefCell<Vec<u32>>>,
    }

    impl Drop for FakeHandle {
        fn drop(&mut self) {
            self.live.borrow_mut().retain(|&p| p != self.pid);
        }
    }

    struct FakeOps {
        procs: HashMap<u32, MockProc>,
        roots: Vec<PathBuf>,
        owner_ok: bool,
        live: Rc<RefCell<Vec<u32>>>,
        pinned_at_owner_check: RefCell<Option<Vec<u32>>>,
    }

    impl FakeOps {
        fn new(procs: impl IntoIterator<Item = (u32, MockProc)>, owner_ok: bool) -> Self {
            Self {
                procs: procs.into_iter().collect(),
                roots: pf_roots(),
                owner_ok,
                live: Rc::new(RefCell::new(Vec::new())),
                pinned_at_owner_check: RefCell::new(None),
            }
        }

        fn open_leaf(&self, pid: u32) -> (FakeHandle, PathBuf) {
            let path = self.procs[&pid].path.clone();
            let handle = self.open(pid).unwrap();
            (handle, path)
        }
    }

    impl ProcessOps for FakeOps {
        type Handle = FakeHandle;

        fn is_webview(&self, path: &Path) -> bool {
            is_webview2_runtime_in_roots(path, &self.roots)
        }

        fn parent_pid(&self, pid: u32) -> Option<u32> {
            self.procs.get(&pid)?.parent_pid
        }

        fn open(&self, pid: u32) -> Option<Self::Handle> {
            if !self.procs.contains_key(&pid) {
                return None;
            }
            self.live.borrow_mut().push(pid);
            Some(FakeHandle {
                pid,
                live: Rc::clone(&self.live),
            })
        }

        fn creation_time(&self, handle: &Self::Handle) -> Option<u64> {
            self.procs.get(&handle.pid)?.created
        }

        fn image_path(&self, handle: &Self::Handle) -> Option<PathBuf> {
            Some(self.procs.get(&handle.pid)?.path.clone())
        }

        fn owner_matches(&self, _leaf_pid: u32) -> bool {
            *self.pinned_at_owner_check.borrow_mut() = Some(self.live.borrow().clone());
            self.owner_ok
        }
    }

    fn proc_entry(parent_pid: Option<u32>, created: u64, path: &str) -> MockProc {
        MockProc {
            parent_pid,
            created: Some(created),
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn only_the_exact_loopback_client_image_is_trusted() {
        let exe = std::env::current_exe().unwrap();
        let exe_str = exe.to_string_lossy();
        let stripped = exe_str.strip_prefix(r"\\?\").unwrap_or(&exe_str);
        let upper = PathBuf::from(exe_str.to_uppercase());
        let lower = PathBuf::from(exe_str.to_lowercase());
        let verbatim = PathBuf::from(format!(r"\\?\{stripped}"));
        let slashed = PathBuf::from(stripped.replace('\\', "/"));
        let name = exe.file_name().unwrap();
        for address in ["127.0.0.1:0", "[::1]:0"] {
            let listener = TcpListener::bind(address).unwrap();
            let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            let self_host = ProcessHandle::open(std::process::id())
                .and_then(|h| h.creation_time())
                .map(|creation_time| crate::compat_ws::BarHostId {
                    pid: std::process::id(),
                    creation_time,
                });
            assert!(self_host.is_some());
            assert_eq!(trusted(&stream, std::slice::from_ref(&exe)), self_host);
            assert_eq!(trusted(&stream, std::slice::from_ref(&upper)), self_host);
            assert_eq!(trusted(&stream, std::slice::from_ref(&lower)), self_host);
            assert_eq!(trusted(&stream, std::slice::from_ref(&verbatim)), self_host);
            assert_eq!(trusted(&stream, std::slice::from_ref(&slashed)), self_host);
            assert_eq!(trusted(&stream, &[PathBuf::from(name)]), None);
            assert_eq!(
                trusted(&stream, &[exe.with_file_name("other").join(name)]),
                None
            );
            assert_eq!(trusted(&stream, &[]), None);
        }
    }

    #[test]
    fn paths_equal_windows_normalizes_prefix_separators_and_case() {
        assert!(paths_equal_windows(
            Path::new(r"C:\Program Files\Zebar\zebar.exe"),
            Path::new(r"c:/program files/zebar/ZEBAR.EXE"),
        ));
        assert!(paths_equal_windows(
            Path::new(r"\\?\C:\Program Files\Zebar\zebar.exe"),
            Path::new(r"c:\program files\zebar\zebar.exe"),
        ));
        assert!(!paths_equal_windows(
            Path::new(r"C:\Program Files\Zebar\zebar.exe"),
            Path::new(r"C:\Program Files\Zebar\other.exe"),
        ));
    }

    #[test]
    fn is_webview2_runtime_validates_expected_install_layout() {
        let roots = pf_roots();
        // Valid paths (mixed case, both roots, verbatim prefix + forward slashes).
        assert!(is_webview2_runtime_in_roots(
            Path::new(
                r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\MsEdgeWebView2.EXE"
            ),
            &roots,
        ));
        assert!(is_webview2_runtime_in_roots(
            Path::new(
                r"c:\program files\microsoft\edgewebview\application\159.0.4402.78\msedgewebview2.exe"
            ),
            &roots,
        ));
        assert!(is_webview2_runtime_in_roots(
            Path::new(
                r"\\?\c:/program files (x86)/microsoft/edgewebview/application/159.0.4402.78/msedgewebview2.exe"
            ),
            &roots,
        ));
        // Invalid paths.
        for rejected in [
            r"C:\Temp\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\sub\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\..\159.0.4402.78\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\..\Temp\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\.\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\other.exe",
            r"C:\Program Files (x86)2\Microsoft\EdgeWebView\Application\159.0.4402.78\msedgewebview2.exe",
            r"Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.78\msedgewebview2.exe",
        ] {
            assert!(
                !is_webview2_runtime_in_roots(Path::new(rejected), &roots),
                "expected rejection for {rejected}"
            );
        }
    }

    #[test]
    fn creation_order_valid_checks_monotonic_timestamps() {
        assert!(!creation_order_valid(99, 100));
        assert!(creation_order_valid(100, 100));
        assert!(creation_order_valid(101, 100));
    }

    #[test]
    fn webview_ancestor_walk_enforces_chain_and_limits() {
        let allowed = vec![PathBuf::from(r"c:\program files\zebar\ZEBAR.EXE")];

        // msedgewebview2 -> msedgewebview2 -> zebar succeeds and keeps all handles pinned.
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(20), 300, WEBVIEW_EXE)),
                (20, proc_entry(Some(30), 200, WEBVIEW_EXE)),
                (30, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            true,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(
            ancestor_chain_trusted(10, h, p, &allowed, &ops),
            Some(crate::compat_ws::BarHostId {
                pid: 30,
                creation_time: 100
            })
        );
        assert_eq!(
            ops.pinned_at_owner_check.borrow().as_deref(),
            Some(&[10, 20, 30][..])
        );
        assert!(ops.live.borrow().is_empty());

        // Same chain fails if socket owner changed during verification.
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(20), 300, WEBVIEW_EXE)),
                (20, proc_entry(Some(30), 200, WEBVIEW_EXE)),
                (30, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            false,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(ancestor_chain_trusted(10, h, p, &allowed, &ops), None);
        assert!(ops.live.borrow().is_empty());

        // cmd.exe -> zebar.exe rejected (non-WebView2 leaf never inherits parent trust).
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(30), 200, CMD_EXE)),
                (30, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            true,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(ancestor_chain_trusted(10, h, p, &allowed, &ops), None);
        assert!(ops.live.borrow().is_empty());

        // msedgewebview2 -> cmd.exe -> zebar.exe rejected (intermediate breaks chain).
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(20), 300, WEBVIEW_EXE)),
                (20, proc_entry(Some(30), 200, CMD_EXE)),
                (30, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            true,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(ancestor_chain_trusted(10, h, p, &allowed, &ops), None);
        assert!(ops.live.borrow().is_empty());

        // PID recycle (child created before parent) rejected.
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(20), 150, WEBVIEW_EXE)),
                (20, proc_entry(Some(30), 200, WEBVIEW_EXE)),
                (30, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            true,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(ancestor_chain_trusted(10, h, p, &allowed, &ops), None);
        assert!(ops.live.borrow().is_empty());

        // Depth == 3 (3 hops) succeeds.
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(20), 400, WEBVIEW_EXE)),
                (20, proc_entry(Some(30), 300, WEBVIEW_EXE)),
                (30, proc_entry(Some(40), 200, WEBVIEW_EXE)),
                (40, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            true,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(
            ancestor_chain_trusted(10, h, p, &allowed, &ops),
            Some(crate::compat_ws::BarHostId {
                pid: 40,
                creation_time: 100
            })
        );
        assert!(ops.live.borrow().is_empty());

        // Depth > 3 (4 hops) rejected.
        let ops = FakeOps::new(
            [
                (10, proc_entry(Some(20), 500, WEBVIEW_EXE)),
                (20, proc_entry(Some(30), 400, WEBVIEW_EXE)),
                (30, proc_entry(Some(40), 300, WEBVIEW_EXE)),
                (40, proc_entry(Some(50), 200, WEBVIEW_EXE)),
                (50, proc_entry(Some(1), 100, ZEBAR_EXE)),
            ],
            true,
        );
        let (h, p) = ops.open_leaf(10);
        assert_eq!(ancestor_chain_trusted(10, h, p, &allowed, &ops), None);
        assert!(ops.live.borrow().is_empty());

        // Self-parent and parent_pid == 0 terminate cleanly.
        for bad_parent in [0, 10] {
            let ops = FakeOps::new([(10, proc_entry(Some(bad_parent), 100, WEBVIEW_EXE))], true);
            let (h, p) = ops.open_leaf(10);
            assert_eq!(ancestor_chain_trusted(10, h, p, &allowed, &ops), None);
            assert!(ops.live.borrow().is_empty());
        }
    }
}

use std::fmt;

use serde::{Deserialize, Serialize};

/// Default local named pipe used by MotionWM's native Rust IPC server & CLI client.
pub const DEFAULT_IPC_PIPE: &str = r"\\.\pipe\motionwm-ipc-v1";

/// Default named Win32 mutex preventing accidental duplicate MotionWM sessions.
pub const DEFAULT_INSTANCE_MUTEX: &str = "Local\\MotionWM_SingleInstance_V1";

/// Named Win32 event used to ask the running MotionWM tray to restart itself and its session.
pub const TRAY_RELOAD_SIGNAL: &str = "Local\\MotionWMTray.Reload";

/// Outcome of delivering a reload signal to the running MotionWM tray process.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TraySignalOutcome {
    Signaled,
    NotRunning,
    AccessDenied,
}

/// Signals the running MotionWM tray process to restart itself and its tiling session.
pub fn signal_tray_reload() -> Result<TraySignalOutcome, IpcError> {
    #[cfg(windows)]
    {
        signal_named_event(TRAY_RELOAD_SIGNAL)
    }
    #[cfg(not(windows))]
    {
        Err(IpcError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
fn signal_named_event(name: &str) -> Result<TraySignalOutcome, IpcError> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) } {
        Ok(handle) => {
            let result = unsafe { SetEvent(handle) };
            let _ = unsafe { CloseHandle(handle) };
            result
                .map(|()| TraySignalOutcome::Signaled)
                .map_err(|e| IpcError::Io(format!("SetEvent failed: {e}")))
        }
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
            Ok(TraySignalOutcome::NotRunning)
        }
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            Ok(TraySignalOutcome::AccessDenied)
        }
        Err(e) => Err(IpcError::Io(format!("OpenEventW failed: {e}"))),
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Explain {
        hwnd: Option<isize>,
    },
    Reload,
    ReloadChecked {
        path: std::path::PathBuf,
        sha256: String,
    },
    TogglePause,
    ToggleTaskbar,
    Query {
        target: String,
    },
    Command {
        args: Vec<String>,
    },
    Stop,
    Recover,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default)]
    pub generation: Option<u64>,
    #[serde(default)]
    pub managed_windows: Option<usize>,
    #[serde(default)]
    pub hidden_windows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl IpcResponse {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            paused: None,
            generation: None,
            managed_windows: None,
            hidden_windows: None,
            data: None,
        }
    }

    pub fn ok_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            ok: true,
            message: message.into(),
            paused: None,
            generation: None,
            managed_windows: None,
            hidden_windows: None,
            data: Some(data),
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
            paused: None,
            generation: None,
            managed_windows: None,
            hidden_windows: None,
            data: None,
        }
    }

    /// Serializes this response within `max_bytes`, truncating `message` on a UTF-8
    /// boundary if needed so `ok`, status fields, and the leading diagnostic still arrive.
    #[cfg(any(windows, test))]
    fn serialize_bounded(&self, max_bytes: usize) -> Result<Vec<u8>, IpcError> {
        let bytes = serde_json::to_vec(self).map_err(|e| IpcError::Codec(e.to_string()))?;
        if bytes.len() <= max_bytes {
            return Ok(bytes);
        }
        let mut candidate = Self {
            ok: self.ok,
            message: TRUNCATED_RESPONSE_SUFFIX.to_owned(),
            paused: self.paused,
            generation: self.generation,
            managed_windows: self.managed_windows,
            hidden_windows: self.hidden_windows,
            data: self.data.clone(),
        };
        let suffix_bytes =
            serde_json::to_vec(&candidate).map_err(|e| IpcError::Codec(e.to_string()))?;
        if suffix_bytes.len() > max_bytes {
            candidate.message.clear();
            let empty_bytes =
                serde_json::to_vec(&candidate).map_err(|e| IpcError::Codec(e.to_string()))?;
            if empty_bytes.len() > max_bytes {
                // Structured JSON data alone exceeded the 1 MiB cap; return an explicit error
                // instead of emitting truncated/malformed JSON.
                let overflow = Self::err("IPC response payload exceeds 1 MiB limit");
                return serde_json::to_vec(&overflow).map_err(|e| IpcError::Codec(e.to_string()));
            }
            return Ok(empty_bytes);
        }

        let budget = max_bytes - suffix_bytes.len();
        let mut used = 0usize;
        let mut end = 0usize;
        for (idx, ch) in self.message.char_indices() {
            let step = json_char_len(ch);
            if used + step > budget {
                break;
            }
            used += step;
            end = idx + ch.len_utf8();
        }
        loop {
            candidate.message.clear();
            candidate.message.push_str(&self.message[..end]);
            candidate.message.push_str(TRUNCATED_RESPONSE_SUFFIX);
            let encoded =
                serde_json::to_vec(&candidate).map_err(|e| IpcError::Codec(e.to_string()))?;
            if encoded.len() <= max_bytes {
                return Ok(encoded);
            }
            if end == 0 {
                return Ok(suffix_bytes);
            }
            end -= 1;
            while end > 0 && !self.message.is_char_boundary(end) {
                end -= 1;
            }
        }
    }
}

#[cfg(any(windows, test))]
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
#[cfg(any(windows, test))]
const TRUNCATED_RESPONSE_SUFFIX: &str = "... [truncated to fit 1 MiB IPC limit]";

#[cfg(any(windows, test))]
fn json_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum IpcError {
    AlreadyRunning,
    ConnectFailed(String),
    Io(String),
    Codec(String),
    UnsupportedPlatform,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => write!(f, "another MotionWM instance is already running"),
            Self::ConnectFailed(msg) => write!(f, "could not connect to MotionWM IPC: {msg}"),
            Self::Io(msg) => write!(f, "IPC I/O error: {msg}"),
            Self::Codec(msg) => write!(f, "IPC serialization error: {msg}"),
            Self::UnsupportedPlatform => write!(f, "named-pipe IPC requires Windows"),
        }
    }
}

impl std::error::Error for IpcError {}

/// Single-instance named mutex guard preventing duplicate MotionWM sessions.
#[cfg(windows)]
pub struct SingleInstanceGuard {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    pub fn acquire(name: &str) -> Result<Self, IpcError> {
        use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::PCWSTR;

        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
            .map_err(|e| IpcError::Io(format!("CreateMutexW failed: {e}")))?;
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            let _ = unsafe { CloseHandle(handle) };
            return Err(IpcError::AlreadyRunning);
        }
        Ok(Self { handle })
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(windows)]
const PIPE_BUFFER_SIZE: usize = 8192;

#[cfg(windows)]
struct Pipe(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[cfg(windows)]
impl Pipe {
    fn read_message<T: serde::de::DeserializeOwned>(&self) -> Result<T, IpcError> {
        use windows::Win32::Foundation::ERROR_MORE_DATA;
        use windows::Win32::Storage::FileSystem::ReadFile;

        let mut message = Vec::new();
        let mut chunk = [0; PIPE_BUFFER_SIZE];
        loop {
            let mut read = 0;
            let result = unsafe { ReadFile(self.0, Some(&mut chunk), Some(&mut read), None) };
            let more = match result {
                Ok(()) => false,
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() && read > 0 => true,
                Err(e) => return Err(IpcError::Io(e.to_string())),
            };
            let len = message.len() + read as usize;
            if len > MAX_MESSAGE_BYTES || (more && len == MAX_MESSAGE_BYTES) {
                return Err(IpcError::Io("pipe message exceeds 1 MiB".into()));
            }
            message.extend_from_slice(&chunk[..read as usize]);
            if !more {
                return serde_json::from_slice(&message)
                    .map_err(|e| IpcError::Codec(e.to_string()));
            }
        }
    }

    fn write_message(&self, message: &impl Serialize) -> Result<(), IpcError> {
        let bytes = serde_json::to_vec(message).map_err(|e| IpcError::Codec(e.to_string()))?;
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(IpcError::Io("pipe message exceeds 1 MiB".into()));
        }
        self.write_bytes(&bytes)
    }

    fn write_response(&self, response: &IpcResponse) -> Result<(), IpcError> {
        let bytes = response.serialize_bounded(MAX_MESSAGE_BYTES)?;
        self.write_bytes(&bytes)
    }

    fn write_bytes(&self, bytes: &[u8]) -> Result<(), IpcError> {
        use windows::Win32::Storage::FileSystem::WriteFile;

        // Each WriteFile is a separate message on a message-mode pipe.
        let mut written = 0;
        unsafe { WriteFile(self.0, Some(bytes), Some(&mut written), None) }
            .map_err(|e| IpcError::Io(e.to_string()))?;
        if written as usize != bytes.len() {
            return Err(IpcError::Io("incomplete pipe write".into()));
        }
        Ok(())
    }
}

/// Sends one JSON-encoded `IpcRequest` over the local named pipe and reads back `IpcResponse`.
#[cfg(windows)]
pub fn send_request(pipe_name: &str, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, OPEN_EXISTING,
    };
    use windows::Win32::System::Pipes::{
        PIPE_READMODE_MESSAGE, SetNamedPipeHandleState, WaitNamedPipeW,
    };
    use windows::core::PCWSTR;

    let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 500) };

    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(|e| IpcError::ConnectFailed(e.to_string()))?;

    let pipe = Pipe(handle);
    unsafe { SetNamedPipeHandleState(pipe.0, Some(&PIPE_READMODE_MESSAGE), None, None) }
        .map_err(|e| IpcError::Io(e.to_string()))?;
    pipe.write_message(request)?;
    pipe.read_message()
}

/// Serves one synchronous request on a named pipe instance (useful for both the IPC server loop
/// and isolated unit tests).
#[cfg(windows)]
pub fn serve_one_request<F>(pipe_name: &str, handler: F) -> Result<IpcRequest, IpcError>
where
    F: FnOnce(&IpcRequest) -> IpcResponse,
{
    use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
    use windows::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
        PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::core::PCWSTR;

    let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_SIZE as u32,
            PIPE_BUFFER_SIZE as u32,
            0,
            None,
        )
    };
    if pipe.is_invalid() {
        return Err(IpcError::Io(
            "CreateNamedPipeW returned INVALID_HANDLE_VALUE".to_owned(),
        ));
    }

    let pipe = Pipe(pipe);
    if let Err(e) = unsafe { ConnectNamedPipe(pipe.0, None) }
        && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
    {
        return Err(IpcError::Io(e.to_string()));
    }

    let req = pipe.read_message()?;
    pipe.write_response(&handler(&req))?;
    let _ = unsafe { FlushFileBuffers(pipe.0) };
    let _ = unsafe { DisconnectNamedPipe(pipe.0) };
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_bounded_preserves_outcome_metadata_and_utf8_when_truncating() {
        let small = IpcResponse::ok("short reply");
        let raw = small.serialize_bounded(512).unwrap();
        assert_eq!(serde_json::from_slice::<IpcResponse>(&raw).unwrap(), small);

        let oversized_ok = IpcResponse {
            ok: true,
            message: format!("hwnd=1 rule={}", "資料\"\\\x01".repeat(200)),
            paused: Some(false),
            generation: Some(99),
            managed_windows: Some(5),
            hidden_windows: Some(2),
            data: None,
        };
        let limit = 256;
        let encoded = oversized_ok.serialize_bounded(limit).unwrap();
        assert!(encoded.len() <= limit);
        let decoded: IpcResponse = serde_json::from_slice(&encoded).unwrap();
        assert!(decoded.ok);
        assert_eq!(decoded.paused, Some(false));
        assert_eq!(decoded.generation, Some(99));
        assert_eq!(decoded.managed_windows, Some(5));
        assert_eq!(decoded.hidden_windows, Some(2));
        assert!(decoded.message.starts_with("hwnd=1 rule="));
        assert!(decoded.message.ends_with(TRUNCATED_RESPONSE_SUFFIX));

        let oversized_err = IpcResponse::err(format!("reload rejected: {}", "é".repeat(500)));
        let err_bytes = oversized_err.serialize_bounded(limit).unwrap();
        assert!(err_bytes.len() <= limit);
        let decoded_err: IpcResponse = serde_json::from_slice(&err_bytes).unwrap();
        assert!(!decoded_err.ok);
        assert!(decoded_err.message.starts_with("reload rejected: "));
        assert!(decoded_err.message.ends_with(TRUNCATED_RESPONSE_SUFFIX));
    }

    #[cfg(windows)]
    #[test]
    fn signal_named_event_reports_absent_and_signals_present_event() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::PCWSTR;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let name = format!(
            "Local\\MotionWMTray.ReloadTest.{}.{nanos}",
            std::process::id()
        );
        assert_eq!(
            signal_named_event(&name).unwrap(),
            TraySignalOutcome::NotRunning
        );

        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }
            .expect("create test event");
        assert_eq!(
            signal_named_event(&name).unwrap(),
            TraySignalOutcome::Signaled
        );
        let wait = unsafe { WaitForSingleObject(handle, 0) };
        let _ = unsafe { CloseHandle(handle) };
        assert_eq!(wait, WAIT_OBJECT_0);
    }
}

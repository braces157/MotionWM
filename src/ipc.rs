use std::fmt;

use serde::{Deserialize, Serialize};

/// Default local named pipe used by MotionWM's native Rust IPC server & CLI client.
pub const DEFAULT_IPC_PIPE: &str = r"\\.\pipe\motionwm-ipc-v1";

/// Default named Win32 mutex preventing accidental duplicate MotionWM sessions.
pub const DEFAULT_INSTANCE_MUTEX: &str = "Local\\MotionWM_SingleInstance_V1";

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
        }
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

/// Sends one JSON-encoded `IpcRequest` over the local named pipe and reads back `IpcResponse`.
#[cfg(windows)]
pub fn send_request(pipe_name: &str, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Foundation::ERROR_MORE_DATA;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, OPEN_EXISTING, ReadFile, WriteFile,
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

    let result = (|| {
        let payload = serde_json::to_vec(request).map_err(|e| IpcError::Codec(e.to_string()))?;
        let mut written = 0u32;
        unsafe {
            SetNamedPipeHandleState(handle, Some(&PIPE_READMODE_MESSAGE), None, None)
                .map_err(|e| IpcError::Io(e.to_string()))?;
            WriteFile(handle, Some(&payload), Some(&mut written), None)
                .map_err(|e| IpcError::Io(e.to_string()))?;
        }
        // Explain can include long window titles. Read the entire message before decoding.
        let mut response = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut read = 0;
            let result = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut read), None) };
            response.extend_from_slice(&chunk[..read as usize]);
            match result {
                Ok(()) => break,
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() && read > 0 => continue,
                Err(e) => return Err(IpcError::Io(e.to_string())),
            }
        }
        serde_json::from_slice(&response).map_err(|e| IpcError::Codec(e.to_string()))
    })();
    let _ = unsafe { CloseHandle(handle) };
    result
}

/// Serves one synchronous request on a named pipe instance (useful for both the IPC server loop
/// and isolated unit tests).
#[cfg(windows)]
pub fn serve_one_request<F>(pipe_name: &str, handler: F) -> Result<IpcRequest, IpcError>
where
    F: FnOnce(&IpcRequest) -> IpcResponse,
{
    use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED};
    use windows::Win32::Storage::FileSystem::{
        FlushFileBuffers, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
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
            8192,
            8192,
            0,
            None,
        )
    };
    if pipe.is_invalid() {
        return Err(IpcError::Io(
            "CreateNamedPipeW returned INVALID_HANDLE_VALUE".to_owned(),
        ));
    }

    if let Err(e) = unsafe { ConnectNamedPipe(pipe, None) }
        && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
    {
        let _ = unsafe { CloseHandle(pipe) };
        return Err(IpcError::Io(e.to_string()));
    }

    let mut buf = vec![0u8; 8192];
    let mut read_bytes = 0u32;
    let read_res = unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut read_bytes), None) };
    if let Err(e) = read_res {
        let _ = unsafe { DisconnectNamedPipe(pipe) };
        let _ = unsafe { CloseHandle(pipe) };
        return Err(IpcError::Io(e.to_string()));
    }

    let req: IpcRequest = match serde_json::from_slice(&buf[..read_bytes as usize]) {
        Ok(r) => r,
        Err(e) => {
            let _ = unsafe { DisconnectNamedPipe(pipe) };
            let _ = unsafe { CloseHandle(pipe) };
            return Err(IpcError::Codec(e.to_string()));
        }
    };

    let resp = handler(&req);
    let resp_bytes = serde_json::to_vec(&resp).map_err(|e| IpcError::Codec(e.to_string()))?;
    let mut written = 0u32;
    let _ = unsafe { WriteFile(pipe, Some(&resp_bytes), Some(&mut written), None) };
    let _ = unsafe { FlushFileBuffers(pipe) };
    let _ = unsafe { DisconnectNamedPipe(pipe) };
    let _ = unsafe { CloseHandle(pipe) };
    Ok(req)
}

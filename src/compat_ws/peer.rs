use std::ffi::OsString;
use std::net::{SocketAddr, TcpStream};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

pub(super) fn trusted(stream: &TcpStream, allowed: &[PathBuf]) -> bool {
    if allowed.is_empty() {
        return false;
    }
    let (Ok(client), Ok(server)) = (stream.peer_addr(), stream.local_addr()) else {
        return false;
    };
    if !client.ip().is_loopback() || !server.ip().is_loopback() {
        return false;
    }
    let Some(pid) = owner(client, server) else {
        return false;
    };
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let queried = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
    };
    // Recheck while the handle pins this process in case the PID was recycled.
    let matched = queried.is_ok_and(|_| {
        let image = OsString::from_wide(&path[..len as usize]);
        allowed
            .iter()
            .any(|p| p.is_absolute() && p.as_os_str() == image)
    }) && owner(client, server) == Some(pid);
    let _ = unsafe { CloseHandle(process) };
    matched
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
    use std::net::TcpListener;

    #[test]
    fn only_the_exact_loopback_client_image_is_trusted() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap();
        for address in ["127.0.0.1:0", "[::1]:0"] {
            let listener = TcpListener::bind(address).unwrap();
            let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            assert!(trusted(&stream, std::slice::from_ref(&exe)));
            assert!(!trusted(&stream, &[PathBuf::from(name)]));
            assert!(!trusted(&stream, &[exe.with_file_name("other").join(name)]));
            assert!(!trusted(&stream, &[]));
        }
    }
}

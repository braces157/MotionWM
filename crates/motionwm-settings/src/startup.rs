//! Windows Startup management (`Startup\MotionWM.lnk`, `StartupApproved`, and
//! elevated scheduled task `MotionWM - <SID>`), matching `desktop/ui/Startup.cs`.

use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{Interface, PCWSTR};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STARTUP_LINK_NAME: &str = "MotionWM.lnk";
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum StartupTaskState {
    Missing,
    Disabled,
    Enabled,
}

fn startup_link_path() -> Option<PathBuf> {
    let appdata = env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join(STARTUP_LINK_NAME),
    )
}

fn start_menu_link_path() -> Option<PathBuf> {
    let appdata = env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join(STARTUP_LINK_NAME),
    )
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn is_elevated() -> bool {
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut info = TOKEN_ELEVATION::default();
        let mut out_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut info as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut out_len,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(token);
        ok && info.TokenIsElevated != 0
    }
}

fn current_user_sid() -> Option<String> {
    let out = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let sid = line.trim().rsplit(',').next()?.trim_matches('"').trim();
    (!sid.is_empty() && sid.starts_with("S-1-")).then(|| sid.to_owned())
}

fn startup_task_name() -> Option<String> {
    Some(format!("MotionWM - {}", current_user_sid()?))
}

fn is_startup_link_approved() -> bool {
    unsafe {
        let subkey = wide_null(STARTUP_APPROVED_KEY);
        let name = wide_null(STARTUP_LINK_NAME);
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut kind = REG_BINARY;
        let mut buf = [0u8; 16];
        let mut len = buf.len() as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
        .is_ok();
        let _ = windows::Win32::System::Registry::RegCloseKey(hkey);
        if !ok || len == 0 {
            return true;
        }
        (buf[0] & 1) == 0
    }
}

fn clear_startup_link_disabled_mark() {
    unsafe {
        let subkey = wide_null(STARTUP_APPROVED_KEY);
        let name = wide_null(STARTUP_LINK_NAME);
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            let _ = windows::Win32::System::Registry::RegCloseKey(hkey);
        }
    }
}

fn system_schtasks_path() -> PathBuf {
    if let Some(root) = env::var_os("SystemRoot") {
        let candidate = PathBuf::from(root).join("System32").join("schtasks.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(r"C:\Windows\System32\schtasks.exe")
}

fn decode_windows_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 2 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.len() >= 4
        && bytes.len().is_multiple_of(2)
        && bytes
            .iter()
            .skip(1)
            .step_by(2)
            .take(16)
            .filter(|&&b| b == 0)
            .count()
            >= 4
    {
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn query_startup_task_state() -> Result<StartupTaskState, String> {
    let Some(task) = startup_task_name() else {
        return Ok(StartupTaskState::Missing);
    };
    let tn = format!(r"\{task}");
    let Ok(out) = Command::new(system_schtasks_path())
        .args(["/Query", "/TN", &tn, "/XML"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Err("Could not run schtasks.exe to inspect startup registration".to_owned());
    };
    if !out.status.success() {
        return Ok(StartupTaskState::Missing);
    }
    // Parse the locale-independent `<Enabled>` element from Task Scheduler XML.
    let xml = decode_windows_text(&out.stdout).to_ascii_lowercase();
    if xml.contains("<enabled>false</enabled>") {
        Ok(StartupTaskState::Disabled)
    } else if xml.contains("<enabled>true</enabled>") || xml.contains("<settings>") {
        // Task Scheduler omits `<Enabled>` when it defaults to true.
        Ok(StartupTaskState::Enabled)
    } else {
        Err("Unrecognized XML output from schtasks.exe while checking startup task".to_owned())
    }
}

fn run_elevated_and_wait(exe: &Path, args: &str, working_dir: Option<&Path>) -> Result<(), String> {
    let verb = wide_null("runas");
    let file = wide_null(&exe.display().to_string());
    let params = wide_null(args);
    let dir = working_dir.map(|p| wide_null(&p.display().to_string()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)
            .map_err(|_| "Administrator elevation was cancelled or denied".to_owned())?;
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 0u32;
            let _ = windows::Win32::System::Threading::GetExitCodeProcess(info.hProcess, &mut code);
            let _ = windows::Win32::Foundation::CloseHandle(info.hProcess);
            if code != 0 {
                return Err(format!("Elevated command exited with code {code}"));
            }
        }
    }
    Ok(())
}

fn set_startup_task_enabled(enabled: bool) -> Result<(), String> {
    let task = startup_task_name().ok_or("Could not resolve current user SID")?;
    let schtasks = system_schtasks_path();
    let mode = if enabled { "/ENABLE" } else { "/DISABLE" };
    let args = format!(r#"/Change /TN "\{task}" {mode}"#);
    let out = Command::new(&schtasks)
        .args(["/Change", "/TN", &format!(r"\{task}"), mode])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not invoke schtasks.exe: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    run_elevated_and_wait(&schtasks, &args, None)
}

fn create_shortcut_lnk(link_path: &Path, target: &Path, work_dir: &Path) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Result<(), String> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;
            let target_w = wide_null(&target.display().to_string());
            let dir_w = wide_null(&work_dir.display().to_string());
            let icon_w = wide_null(&format!("{},0", target.display()));
            link.SetPath(PCWSTR(target_w.as_ptr()))
                .map_err(|e| e.to_string())?;
            link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))
                .map_err(|e| e.to_string())?;
            link.SetIconLocation(PCWSTR(icon_w.as_ptr()), 0)
                .map_err(|e| e.to_string())?;
            let persist: IPersistFile = link.cast().map_err(|e| e.to_string())?;
            let dst_w = wide_null(&link_path.display().to_string());
            persist
                .Save(PCWSTR(dst_w.as_ptr()), true)
                .map_err(|e| format!("Failed to save {}: {e}", link_path.display()))
        })();
        CoUninitialize();
        result
    }
}

fn ensure_startup_link(tray_path: &Path, work_dir: &Path) -> Result<(), String> {
    let dst = startup_link_path().ok_or("APPDATA is not set")?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create Startup folder: {e}"))?;
    }
    if let Some(menu_lnk) = start_menu_link_path()
        && menu_lnk.exists()
    {
        fs::copy(&menu_lnk, &dst)
            .map_err(|e| format!("Could not copy Start Menu shortcut: {e}"))?;
        return Ok(());
    }
    create_shortcut_lnk(&dst, tray_path, work_dir)
}

pub fn is_startup_enabled() -> Result<bool, String> {
    if startup_link_path().is_some_and(|p| p.exists()) && is_startup_link_approved() {
        return Ok(true);
    }
    Ok(query_startup_task_state()? == StartupTaskState::Enabled)
}

pub fn set_startup_enabled(enable: bool, want_admin: bool) -> Result<String, String> {
    let link_path = startup_link_path().ok_or("APPDATA is not set")?;
    let link_exists = link_path.exists();
    let task_state = query_startup_task_state()?;

    if !enable {
        if task_state == StartupTaskState::Enabled {
            set_startup_task_enabled(false)?;
        }
        if link_exists {
            fs::remove_file(&link_path)
                .map_err(|e| format!("Could not remove {}: {e}", link_path.display()))?;
        }
        return Ok("Disabled Start with Windows".to_owned());
    }

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .ok_or("Could not determine executable folder")?;
    let tray_path = exe_dir.join("MotionWMTray.exe");
    if !tray_path.is_file() {
        return Err(
            "MotionWMTray.exe must be beside motionwm-settings.exe to enable Startup".to_owned(),
        );
    }

    if want_admin {
        let sid = current_user_sid().ok_or("Could not resolve current user SID")?;
        let args = format!("--install-startup-task --expected-sid {sid}");
        if is_elevated() {
            let status = Command::new(&tray_path)
                .current_dir(&exe_dir)
                .creation_flags(CREATE_NO_WINDOW)
                .args(["--install-startup-task", "--expected-sid", &sid])
                .status()
                .map_err(|e| format!("Could not launch MotionWMTray.exe: {e}"))?;
            if !status.success() {
                return Err(format!(
                    "Could not register elevated startup task (exit {status})"
                ));
            }
        } else {
            run_elevated_and_wait(&tray_path, &args, Some(&exe_dir))?;
        }
        if link_exists {
            let _ = fs::remove_file(&link_path);
        }
        Ok("Enabled elevated Start with Windows task".to_owned())
    } else {
        let created = !link_exists;
        if created {
            ensure_startup_link(&tray_path, &exe_dir)?;
        }
        if task_state == StartupTaskState::Enabled
            && let Err(err) = set_startup_task_enabled(false)
        {
            if created {
                let _ = fs::remove_file(&link_path);
            }
            return Err(err);
        }
        clear_startup_link_disabled_mark();
        Ok("Enabled Start with Windows".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_windows_text_handles_utf16le_with_and_without_bom() {
        let sample = "<Task><Settings><Enabled>true</Enabled></Settings></Task>";
        let mut with_bom = vec![0xFFu8, 0xFE];
        let mut without_bom = Vec::new();
        for u in sample.encode_utf16() {
            with_bom.extend_from_slice(&u.to_le_bytes());
            without_bom.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_windows_text(&with_bom), sample);
        assert_eq!(decode_windows_text(&without_bom), sample);
        assert_eq!(decode_windows_text(sample.as_bytes()), sample);
    }
}

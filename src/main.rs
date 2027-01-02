use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use motionwm::config::MotionConfig;
use motionwm::displays::{GapConfig, format_display_report, inspect_displays};
#[cfg(windows)]
use motionwm::ipc::{DEFAULT_INSTANCE_MUTEX, IpcError, SingleInstanceGuard};
use motionwm::ipc::{
    DEFAULT_IPC_PIPE, IpcRequest, TraySignalOutcome, send_request, signal_tray_reload,
};
use motionwm::layout::{ReplayFixture, Visibility, run_replay};
use motionwm::recovery::{RecoveryJournal, signal_emergency_stop};
use motionwm::win32::Win32Backend;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("inspect") => cmd_inspect(&args[1..]),
        Some("replay") => cmd_replay(&args[1..]),
        Some("config-check" | "check-config") => cmd_config_check(&args[1..]),
        Some("session") => cmd_session(&args[1..]),
        Some("query") => cmd_query(&args[1..]),
        Some("command" | "c") => cmd_command(&args[1..]),
        Some("msg") => cmd_msg(&args[1..]),
        Some("explain") => cmd_explain(&args[1..]),
        Some("status") => cmd_ipc(IpcRequest::Status),
        Some("reload") => cmd_reload(&args[1..]),
        Some("reload-app") => cmd_reload_app(&args[1..]),
        Some("pause") => cmd_ipc(IpcRequest::TogglePause),
        Some("taskbar") => cmd_ipc(IpcRequest::ToggleTaskbar),
        Some("stop") => cmd_stop(),
        Some("recover") => cmd_recover_args(&args[1..]),
        Some("--version" | "-V") => {
            println!("motionwm {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") | None => {
            print_usage();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("error: unknown command '{other}'");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "\
A tiling window manager for Windows 11.

Usage: motionwm <command>

  session --opt-in [--config <file>]  Start tiling. The tray icon does this for you
  status                              Show whether a session runs, and its state
  query [--compact] <target>          Query session state as JSON
  command <args...>                   Send a runtime command (alias: c)
  msg <subcommand> [args...]          mmsg-style alias (query|get, command|c|-d, status, reload, ...)
  reload                              Read the configuration file again
  reload-app                          Restart the MotionWM tray and tiling session
  pause                               Pause or resume tiling
  taskbar                             Show or hide the Windows taskbar
  stop                                Stop tiling and bring all windows back
  recover [--unless-running]          Show windows that a crashed session left hidden
  explain [<window handle>]           Show the rule and the place of the focused window
  check-config [--path <file>]        Validate a configuration file and its imports (alias: config-check)
  inspect [--json]                    Show the displays and their free room
  replay <file>                       Replay a recorded layout without touching windows

Guides: https://github.com/braces157/MotionWM#documentation";

fn print_usage() {
    println!("motionwm {}", env!("CARGO_PKG_VERSION"));
    println!("{USAGE}");
}

fn cmd_inspect(args: &[String]) -> ExitCode {
    let as_json = args.iter().any(|a| a == "--json");
    if let Some(unknown) = args.iter().find(|a| a.as_str() != "--json") {
        eprintln!("error: unknown option '{unknown}' for inspect");
        return ExitCode::FAILURE;
    }

    match inspect_displays(GapConfig::default()) {
        Ok(report) => {
            if as_json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("error: failed to serialize display report: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print!("{}", format_display_report(&report));
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_replay(args: &[String]) -> ExitCode {
    let Some(path_str) = args.first() else {
        eprintln!("error: missing fixture path");
        print_usage();
        return ExitCode::FAILURE;
    };
    if args.len() > 1 {
        eprintln!("error: unexpected extra arguments to replay");
        return ExitCode::FAILURE;
    }

    let path = Path::new(path_str);
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: failed to read '{}': {err}", path.display());
            return ExitCode::FAILURE;
        }
    };

    let fixture = match ReplayFixture::from_json_str(&raw) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("error: failed to parse fixture '{}': {err}", path.display());
            return ExitCode::FAILURE;
        }
    };

    let compiled = match fixture.compile() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: failed to compile fixture '{}': {err}", fixture.name);
            return ExitCode::FAILURE;
        }
    };

    let report = match run_replay(&compiled) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: replay failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    println!("MotionWM Deterministic Replay [fixture-only]");
    println!("============================================");
    println!("Fixture     : {} ({})", compiled.name, path.display());
    println!("Description : {}", compiled.description);
    if !compiled.source_note.is_empty() {
        println!("Source note : {}", compiled.source_note);
    }
    println!();
    println!("Monitors [fixture-only]:");
    for (idx, (spec, fm)) in compiled
        .monitor_specs
        .iter()
        .zip(fixture.monitors.iter())
        .enumerate()
    {
        let glazewm_note = fm
            .reference_glazewm_names
            .as_ref()
            .map(|names| format!(", reference GlazeWM names 1..4 -> {names:?} [fixture-only]"))
            .unwrap_or_default();
        println!(
            "  [{idx}] {} monitor={} work={} usable={} dpi={} gaps={}/{} px init_ws={}{glazewm_note}",
            spec.id,
            spec.monitor_rect,
            spec.work_rect,
            spec.usable_rect(),
            spec.dpi,
            spec.inner_gap_px(),
            spec.outer_gap_px(),
            spec.initial_workspace
        );
    }

    println!();
    println!("Steps:");
    for step in &report.steps {
        let t = &step.transition;
        let focus_mon = compiled
            .monitor_specs
            .get(t.focused_monitor_after)
            .map_or("?", |m| m.id.as_str());
        let focus_win = t
            .focused_window_after
            .map_or("none", |w| compiled.window_label(w));
        let delta_str = step
            .max_boundary_delta_px
            .map_or_else(|| "n/a".to_owned(), |d| format!("{d} px"));
        let status = if step.mismatches.is_empty() {
            "PASS"
        } else {
            "FAIL"
        };

        println!(
            "  [gen {:02}] {:<36} status={status} focus={focus_mon}:{focus_win} max_delta={delta_str}",
            t.generation, step.label
        );
        for p in &t.after {
            let mon_name = compiled
                .monitor_specs
                .get(p.monitor)
                .map_or("?", |m| m.id.as_str());
            println!(
                "           tile {} on {}:ws{} -> {}",
                compiled.window_label(p.window),
                mon_name,
                p.workspace,
                p.rect
            );
        }
        if !t.visibility_changes.is_empty() {
            let changes: Vec<String> = t
                .visibility_changes
                .iter()
                .map(|vc| {
                    let dir = match vc.after {
                        Visibility::Visible => "show",
                        Visibility::Hidden => "hide",
                    };
                    format!("{dir}({})", compiled.window_label(vc.window))
                })
                .collect();
            println!("           visibility: {}", changes.join(", "));
        }
        for msg in &step.mismatches {
            println!("           MISMATCH: {msg}");
        }
    }

    println!();
    println!(
        "Summary: {} steps, {} errors, checksum=0x{:016x}",
        report.steps.len(),
        report.error_count,
        report.checksum
    );

    if report.error_count == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn default_config_path() -> Option<PathBuf> {
    env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("MotionWM").join("config.toml"))
}

fn cmd_config_check(args: &[String]) -> ExitCode {
    let mut path: Option<PathBuf> = None;
    let mut root_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                let Some(file) = args.get(i + 1) else {
                    eprintln!(
                        "usage: motionwm check-config [--root <root-file>] [--path <file> | <file>]"
                    );
                    return ExitCode::FAILURE;
                };
                if path.replace(PathBuf::from(file)).is_some() {
                    eprintln!(
                        "usage: motionwm check-config [--root <root-file>] [--path <file> | <file>]"
                    );
                    return ExitCode::FAILURE;
                }
                i += 2;
            }
            "--root" => {
                let Some(file) = args.get(i + 1) else {
                    eprintln!(
                        "usage: motionwm check-config [--root <root-file>] [--path <file> | <file>]"
                    );
                    return ExitCode::FAILURE;
                };
                if root_path.replace(PathBuf::from(file)).is_some() {
                    eprintln!(
                        "usage: motionwm check-config [--root <root-file>] [--path <file> | <file>]"
                    );
                    return ExitCode::FAILURE;
                }
                i += 2;
            }
            other if !other.starts_with('-') => {
                if path.replace(PathBuf::from(other)).is_some() {
                    eprintln!(
                        "usage: motionwm check-config [--root <root-file>] [--path <file> | <file>]"
                    );
                    return ExitCode::FAILURE;
                }
                i += 1;
            }
            _ => {
                eprintln!(
                    "usage: motionwm check-config [--root <root-file>] [--path <file> | <file>]"
                );
                return ExitCode::FAILURE;
            }
        }
    }
    let path = match path.or_else(default_config_path) {
        Some(p) => p,
        None => {
            eprintln!("error: missing TOML config path (pass --path <file> or <file>)");
            return ExitCode::FAILURE;
        }
    };
    let effective_root = root_path.as_deref().unwrap_or(path.as_path());
    match MotionConfig::check_file_with_root(&path, effective_root) {
        Ok(report) => {
            let cfg = &report.config;
            println!(
                "Config valid: style={:?}, mode={:?}, gaps={}/{} logical px, rules={} (+ built-in safety exclusions), bindings={} (mouse/wheel={}), imports={}",
                cfg.layout.style,
                cfg.layout.common_mode(),
                cfg.gaps.inner_logical_px,
                cfg.gaps.outer_logical_px,
                cfg.rules.len(),
                report.binding_count,
                report.mouse_binding_count,
                report.imported_files.len(),
            );
            for imported in &report.imported_files {
                println!("  import: {}", imported.display());
            }
            for warning in &report.warnings {
                eprintln!("warning: {warning}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

const QUERY_USAGE: &str = "usage: motionwm query [--compact] <target>";
const COMMAND_USAGE: &str = "usage: motionwm command <args...>";
const MSG_USAGE: &str = "\
usage: motionwm msg <subcommand> [args...]
  query|get [--compact] <target>      Query session state as JSON
  command|c|-d <args...>              Send a runtime command
  status|reload|reload-app|pause|taskbar|stop|recover|explain";

fn cmd_explain(args: &[String]) -> ExitCode {
    let hwnd = match args {
        [] => None,
        [raw] => raw
            .strip_prefix("0x")
            .map_or_else(|| raw.parse().ok(), |v| isize::from_str_radix(v, 16).ok())
            .filter(|&v| v > 0),
        _ => None,
    };
    if hwnd.is_none() && !args.is_empty() {
        eprintln!("expected a decimal or hexadecimal HWND");
        return ExitCode::FAILURE;
    }
    cmd_ipc(IpcRequest::Explain { hwnd })
}

fn cmd_reload(args: &[String]) -> ExitCode {
    match args {
        [] => cmd_ipc(IpcRequest::Reload),
        [flag, path, sha256]
            if flag == "--expect"
                && sha256.len() == 64
                && sha256.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            cmd_ipc(IpcRequest::ReloadChecked {
                path: path.into(),
                sha256: sha256.to_ascii_lowercase(),
            })
        }
        _ => {
            eprintln!("usage: motionwm reload [--expect <config-path> <sha256>]");
            ExitCode::FAILURE
        }
    }
}

fn cmd_recover_args(args: &[String]) -> ExitCode {
    match args {
        [] => cmd_recover(false),
        [flag] if flag == "--unless-running" => cmd_recover(true),
        _ => {
            eprintln!("usage: motionwm recover [--unless-running]");
            ExitCode::FAILURE
        }
    }
}

fn cmd_query(args: &[String]) -> ExitCode {
    let mut compact = false;
    let mut target: Option<&str> = None;
    for arg in args {
        match arg.as_str() {
            "--compact" => compact = true,
            other if other.starts_with('-') => {
                eprintln!("error: unknown option '{other}' for query");
                eprintln!("{QUERY_USAGE}");
                return ExitCode::FAILURE;
            }
            other => {
                if target.replace(other).is_some() {
                    eprintln!("{QUERY_USAGE}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    let Some(target) = target.map(str::trim).filter(|t| !t.is_empty()) else {
        eprintln!("{QUERY_USAGE}");
        return ExitCode::FAILURE;
    };
    match send_ipc_request(&IpcRequest::Query {
        target: target.to_owned(),
    }) {
        Ok(resp) if resp.ok => {
            let value = resp.data.as_ref().unwrap_or(&serde_json::Value::Null);
            let serialized = if compact {
                serde_json::to_string(value)
            } else {
                serde_json::to_string_pretty(value)
            };
            match serialized {
                Ok(text) => {
                    println!("{text}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: failed to serialize query response: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(resp) => {
            let msg = if resp.message.is_empty() {
                "query failed"
            } else {
                resp.message.as_str()
            };
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_command(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("{COMMAND_USAGE}");
        return ExitCode::FAILURE;
    }
    match send_ipc_request(&IpcRequest::Command {
        args: args.to_vec(),
    }) {
        Ok(resp) if resp.ok => {
            if !resp.message.is_empty() {
                println!("{}", resp.message);
            }
            ExitCode::SUCCESS
        }
        Ok(resp) => {
            let msg = if resp.message.is_empty() {
                "command failed"
            } else {
                resp.message.as_str()
            };
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_msg(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("query" | "get") => cmd_query(&args[1..]),
        Some("command" | "c" | "-d") => cmd_command(&args[1..]),
        Some("explain") => cmd_explain(&args[1..]),
        Some("status") => cmd_ipc(IpcRequest::Status),
        Some("reload") => cmd_reload(&args[1..]),
        Some("reload-app") => cmd_reload_app(&args[1..]),
        Some("pause") => cmd_ipc(IpcRequest::TogglePause),
        Some("taskbar") => cmd_ipc(IpcRequest::ToggleTaskbar),
        Some("stop") => cmd_stop(),
        Some("recover") => cmd_recover_args(&args[1..]),
        Some("--help" | "-h" | "help") => {
            println!("{MSG_USAGE}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("{MSG_USAGE}");
            ExitCode::FAILURE
        }
        Some(other) => {
            eprintln!("error: unknown msg subcommand '{other}'");
            eprintln!("{MSG_USAGE}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn send_ipc_request(request: &IpcRequest) -> Result<motionwm::ipc::IpcResponse, String> {
    send_request(DEFAULT_IPC_PIPE, request).map_err(|err| err.to_string())
}

#[cfg(not(windows))]
fn send_ipc_request(_request: &IpcRequest) -> Result<motionwm::ipc::IpcResponse, String> {
    Err("local IPC requires Windows".to_owned())
}

fn cmd_ipc(request: IpcRequest) -> ExitCode {
    match send_ipc_request(&request) {
        Ok(resp) => {
            println!("{}", resp.message);
            if resp.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_reload_app(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprintln!("usage: motionwm reload-app");
        return ExitCode::FAILURE;
    }
    match signal_tray_reload() {
        Ok(TraySignalOutcome::Signaled) => {
            println!("Reload app signal delivered to MotionWM tray.");
            ExitCode::SUCCESS
        }
        Ok(TraySignalOutcome::NotRunning) => {
            eprintln!("error: no running MotionWM tray detected");
            ExitCode::FAILURE
        }
        Ok(TraySignalOutcome::AccessDenied) => {
            eprintln!(
                "error: MotionWM tray is running as administrator; use Reload app from the tray icon or run this command as administrator"
            );
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_stop() -> ExitCode {
    let emergency_signaled = signal_emergency_stop();
    #[cfg(windows)]
    let ipc_ok = send_request(DEFAULT_IPC_PIPE, &IpcRequest::Stop)
        .map(|r| r.ok)
        .unwrap_or(false);
    #[cfg(not(windows))]
    let ipc_ok = false;

    if ipc_ok || emergency_signaled {
        println!("Stop signal delivered (ipc={ipc_ok}, emergency_event={emergency_signaled}).");
    } else {
        println!("No running MotionWM session detected.");
    }
    ExitCode::SUCCESS
}

/// Shows the windows that a session has left hidden, and gives all of them their own look and
/// place back. This also helps while a session hangs, so only `unless_running` leaves the
/// windows of a running one alone.
fn cmd_recover(unless_running: bool) -> ExitCode {
    // Acquire the session mutex when no session is running so we do not retire a live
    // session's taskbar/window recovery records out from under it.
    #[cfg(windows)]
    let (guard, session_running) = match SingleInstanceGuard::acquire(DEFAULT_INSTANCE_MUTEX) {
        Ok(guard) => (Some(guard), false),
        Err(IpcError::AlreadyRunning) if unless_running => {
            println!("A MotionWM session is running. Its windows stay as they are.");
            return ExitCode::SUCCESS;
        }
        Err(IpcError::AlreadyRunning) => (None, true),
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(windows)]
    let _guard = guard;
    #[cfg(not(windows))]
    let _ = unless_running;
    let path = RecoveryJournal::default_journal_path();
    let journal = RecoveryJournal::with_file(path.clone());
    #[cfg(windows)]
    {
        let mut backend = Win32Backend::new();
        let report = if session_running {
            journal.restore_snapshot(&mut backend)
        } else {
            journal.restore_all(&mut backend)
        };
        let mut changed = backend.restore_left_styles(motionwm::win32::WindowOrder::now().all());
        // Their apps can be busy for a moment.
        for _ in 0..3 {
            if changed == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            changed = backend.restore_styles();
        }
        println!(
            "Recovery complete ({}): attempted={}, restored={}, skipped_stale={}, failed={}, taskbar_restored={}, backdrops_restored={}, unrestored_styles={changed}",
            path.display(),
            report.attempted,
            report.restored,
            report.skipped_stale,
            report.failed,
            report.taskbar_restored,
            report.backdrops_restored
        );
        if session_running {
            println!(
                "Note: a MotionWM session is still running, so recovery records were preserved. Use `motionwm taskbar` (Alt+Shift+B) to toggle the taskbar or `motionwm stop` (Alt+Shift+Q) first."
            );
        }
        if changed > 0 {
            eprintln!(
                "error: {changed} windows still look changed. Their apps do not respond, or run as administrator."
            );
        }
        if report.failed == 0 && changed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
    #[cfg(not(windows))]
    {
        let _ = journal;
        eprintln!("error: Win32 recovery requires Windows");
        ExitCode::FAILURE
    }
}

#[cfg(windows)]
fn cmd_session(args: &[String]) -> ExitCode {
    let mut opt_in = false;
    let mut config_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--opt-in" => {
                opt_in = true;
                i += 1;
            }
            "--config" => {
                if let Some(p) = args.get(i + 1) {
                    config_path = Some(PathBuf::from(p));
                    i += 2;
                } else {
                    eprintln!("error: --config requires a path");
                    return ExitCode::FAILURE;
                }
            }
            other => {
                eprintln!("error: unknown option '{other}' for session");
                return ExitCode::FAILURE;
            }
        }
    }

    if !opt_in {
        eprintln!(
            "To start tiling, add --opt-in. Exit other tiling window managers first, such as GlazeWM or komorebi."
        );
        return ExitCode::FAILURE;
    }

    match motionwm::runtime::live::run_live_session(config_path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn cmd_session(_args: &[String]) -> ExitCode {
    eprintln!("error: session mode requires Windows");
    ExitCode::FAILURE
}

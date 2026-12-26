use std::env;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use motionwm::displays::{GapConfig, inspect_displays};
use motionwm::lab::{
    DisposableSurface, LAB_TRANSFER_DURATION_MS, OBSERVATION_TOLERANCE_MS,
    WATCHDOG_OVERDUE_GRACE_MS, WATCHDOG_STALL_EXIT_CODE, nonactivating_test_patch, signal_lab_stop,
    spawn_visibility_observer,
};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("plan") | None => cmd_plan(),
        Some("stop") => cmd_stop(),
        Some("run") => cmd_run(&args[1..]),
        Some("stall-drill") => cmd_stall_drill(),
        Some("--help" | "-h" | "help") => {
            print_usage();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("error: unknown lab command '{other}'");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!("motionwm-lab: shows small test windows and checks that previews always go away");
    println!();
    println!("Usage:");
    println!(
        "  motionwm-lab plan                  Read-only preview of nonactivating test rects per display"
    );
    println!(
        "  motionwm-lab run [--duration-ms N] Open disposable owned nonactivating patches and measure visibility"
    );
    println!(
        "  motionwm-lab stall-drill           Deliberately block UI thread; watchdog must hide previews & exit 3"
    );
    println!(
        "  motionwm-lab stop                  Signal any running motionwm-lab instance to stop cleanly"
    );
}

fn cmd_plan() -> ExitCode {
    match inspect_displays(GapConfig::default()) {
        Ok(report) => {
            println!("MotionWM Lab Plan (Read-Only, Zero Windows Opened)");
            println!("==================================================");
            for (i, d) in report.displays.iter().enumerate() {
                let patch = nonactivating_test_patch(d.usable_rect_from_work_area);
                println!(
                    "  Display [{i}] {} usable={} -> lab patch={patch}",
                    d.device_name, d.usable_rect_from_work_area
                );
            }
            println!(
                "  Transfer budget: {} ms (max responsive: {} ms, stall kill <= {} ms + {} ms tolerance)",
                LAB_TRANSFER_DURATION_MS,
                350,
                LAB_TRANSFER_DURATION_MS + WATCHDOG_OVERDUE_GRACE_MS,
                OBSERVATION_TOLERANCE_MS
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_stop() -> ExitCode {
    match signal_lab_stop() {
        Ok(true) => {
            println!("Signaled running motionwm-lab instance to stop.");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("No active motionwm-lab stop event found.");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn cmd_run(args: &[String]) -> ExitCode {
    let mut duration_ms = LAB_TRANSFER_DURATION_MS;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--duration-ms"
            && let Some(val) = args.get(i + 1)
            && let Ok(parsed) = val.parse::<u64>()
        {
            duration_ms = parsed.clamp(50, 5_000);
            i += 2;
            continue;
        }
        i += 1;
    }

    let report = match inspect_displays(GapConfig::default()) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut surfaces = Vec::with_capacity(report.displays.len());
    for d in &report.displays {
        let patch = nonactivating_test_patch(d.usable_rect_from_work_area);
        match DisposableSurface::create(patch, true) {
            Ok(s) => surfaces.push(s),
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let handles: Vec<isize> = surfaces.iter().map(DisposableSurface::raw_handle).collect();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let observer = spawn_visibility_observer(
        handles,
        Arc::clone(&stop_flag),
        Duration::from_millis(5),
        Duration::from_millis(duration_ms + WATCHDOG_OVERDUE_GRACE_MS + 500),
    );

    let start = Instant::now();
    for s in &surfaces {
        s.show_no_activate();
    }
    while start.elapsed() < Duration::from_millis(duration_ms) {
        std::thread::sleep(Duration::from_millis(4));
    }
    for s in &surfaces {
        s.hide();
    }
    std::thread::sleep(Duration::from_millis(25));
    stop_flag.store(true, Ordering::Release);
    drop(surfaces);

    let summary = observer.join().expect("join visibility observer");
    let Some(span) = summary.observed_visible_span_ms().filter(|&ms| ms > 0) else {
        eprintln!("FAIL: the observer recorded no measurable preview visibility");
        return ExitCode::FAILURE;
    };
    println!(
        "Lab run finished: scheduled={duration_ms} ms, observed_visible_span={span} ms, samples={}",
        summary.samples.len()
    );
    if duration_ms == LAB_TRANSFER_DURATION_MS && span > 350 {
        eprintln!("FAIL: responsive 240 ms transfer stayed visible for {span} ms (> 350 ms)");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(not(windows))]
fn cmd_run(_args: &[String]) -> ExitCode {
    eprintln!("error: visual lab requires Windows");
    ExitCode::FAILURE
}

#[cfg(windows)]
fn cmd_stall_drill() -> ExitCode {
    let report = match inspect_displays(GapConfig::default()) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut surfaces = Vec::with_capacity(report.displays.len());
    for d in &report.displays {
        let patch = nonactivating_test_patch(d.usable_rect_from_work_area);
        match DisposableSurface::create(patch, true) {
            Ok(s) => surfaces.push(s),
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let watchdog_deadline =
        Duration::from_millis(LAB_TRANSFER_DURATION_MS + WATCHDOG_OVERDUE_GRACE_MS);
    let start = Instant::now();
    let _watchdog = std::thread::spawn(move || {
        std::thread::sleep(watchdog_deadline.saturating_sub(start.elapsed()));
        // Exiting destroys the lab's windows. ShowWindow would wait for the blocked UI thread.
        eprintln!(
            "Watchdog triggered after {} ms. Exiting with code {WATCHDOG_STALL_EXIT_CODE}.",
            start.elapsed().as_millis()
        );
        std::process::exit(WATCHDOG_STALL_EXIT_CODE as i32);
    });

    for s in &surfaces {
        s.show_no_activate();
    }
    // Deliberately block the UI thread far past the watchdog deadline.
    std::thread::sleep(Duration::from_secs(5));
    ExitCode::FAILURE
}

#[cfg(not(windows))]
fn cmd_stall_drill() -> ExitCode {
    eprintln!("error: stall-drill requires Windows");
    ExitCode::FAILURE
}

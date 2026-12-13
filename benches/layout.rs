use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use motionwm::displays::{GapConfig, inspect_displays};
use motionwm::layout::{CompiledFixture, ReplayFixture, Transition, verify_layout_invariants};

const RUNS: usize = 5;
const MIN_TRANSITIONS_PER_RUN: usize = 10_000;
const WARMUP_CYCLES: usize = 50;
const P95_BUDGET_NS: u64 = 1_000_000; // 1 ms

#[derive(Copy, Clone, Debug)]
struct RunStats {
    run_index: usize,
    samples: usize,
    p50_ns: u64,
    p95_ns: u64,
    p99_ns: u64,
    max_ns: u64,
    mean_ns: f64,
    total_ms: f64,
    checksum: u64,
    errors: usize,
}

fn percentile_sorted(sorted: &[u64], numerator: usize, denominator: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * numerator)
        .div_ceil(denominator)
        .saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}

fn load_fixture() -> CompiledFixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("eight-window-bench.json");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    let parsed = ReplayFixture::from_json_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse fixture {}: {e}", path.display()));
    parsed
        .compile()
        .unwrap_or_else(|e| panic!("failed to compile fixture: {e}"))
}

fn verify_cycle_invariants(compiled: &CompiledFixture) -> Result<u64, String> {
    let mut engine = compiled.build_engine().map_err(|e| e.to_string())?;
    let mut scratch = Transition::with_capacity(16);
    let mut cycle_hash: u64 = 0xcbf2_9ce4_8422_2325;

    for (i, step) in compiled.steps.iter().enumerate() {
        engine
            .apply_into(step.command, (i as u64 + 1) * 1_000, &mut scratch)
            .map_err(|e| format!("step {}: {e}", step.label))?;
        let errs = verify_layout_invariants(&engine, &scratch);
        if !errs.is_empty() {
            return Err(format!(
                "step {} invariant error(s): {}",
                step.label,
                errs.join("; ")
            ));
        }
        cycle_hash ^= scratch.checksum();
        cycle_hash = cycle_hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Ok(cycle_hash)
}

fn run_timed_pass(
    run_index: usize,
    compiled: &CompiledFixture,
    cycles_per_run: usize,
    samples_ns: &mut Vec<u64>,
    scratch: &mut Transition,
) -> RunStats {
    samples_ns.clear();
    let mut engine = compiled
        .build_engine()
        .expect("build engine for benchmark run");
    let mut run_checksum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut errors = 0usize;
    let mut ts: u64 = 0;

    let run_start = Instant::now();
    for _ in 0..cycles_per_run {
        for step in &compiled.steps {
            ts += 1_000;
            let t0 = Instant::now();
            let res = engine.apply_into(black_box(step.command), ts, scratch);
            let elapsed_ns = t0.elapsed().as_nanos() as u64;

            match res {
                Ok(()) => {
                    let h = black_box(scratch.checksum());
                    run_checksum ^= h;
                    run_checksum = run_checksum.wrapping_mul(0x0000_0100_0000_01b3);
                }
                Err(_) => {
                    errors += 1;
                }
            }
            samples_ns.push(elapsed_ns);
        }
    }
    let total_ms = run_start.elapsed().as_secs_f64() * 1_000.0;

    let sum_ns: u128 = samples_ns.iter().map(|&v| v as u128).sum();
    let mean_ns = if samples_ns.is_empty() {
        0.0
    } else {
        sum_ns as f64 / samples_ns.len() as f64
    };

    samples_ns.sort_unstable();
    let p50_ns = percentile_sorted(samples_ns, 50, 100);
    let p95_ns = percentile_sorted(samples_ns, 95, 100);
    let p99_ns = percentile_sorted(samples_ns, 99, 100);
    let max_ns = *samples_ns.last().unwrap_or(&0);

    RunStats {
        run_index,
        samples: samples_ns.len(),
        p50_ns,
        p95_ns,
        p99_ns,
        max_ns,
        mean_ns,
        total_ms,
        checksum: run_checksum,
        errors,
    }
}

fn fmt_us(ns: u64) -> String {
    format!("{:.3} us ({ns} ns)", ns as f64 / 1_000.0)
}

fn main() -> ExitCode {
    let build_profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };

    // 1. Load & compile fixture before any timing starts.
    let compiled = load_fixture();
    let steps_per_cycle = compiled.steps.len();
    assert!(steps_per_cycle > 0, "benchmark fixture has no steps");
    let cycles_per_run = MIN_TRANSITIONS_PER_RUN.div_ceil(steps_per_cycle);
    let samples_per_run = cycles_per_run * steps_per_cycle;

    // 2. Verify invariants once outside the timed loop.
    let cycle_checksum = match verify_cycle_invariants(&compiled) {
        Ok(h) => h,
        Err(msg) => {
            eprintln!("FAIL: invariant verification failed: {msg}");
            return ExitCode::FAILURE;
        }
    };

    // 3. Reserve sample storage and transition scratch before warming/timing.
    let mut samples_ns: Vec<u64> = Vec::with_capacity(samples_per_run);
    let mut scratch = Transition::with_capacity(16);

    // 4. Warmup pass (excluded from reported runs).
    let _warmup = run_timed_pass(0, &compiled, WARMUP_CYCLES, &mut samples_ns, &mut scratch);

    // 5. Execute 5 timed runs.
    let mut results: Vec<RunStats> = Vec::with_capacity(RUNS);
    for run in 1..=RUNS {
        let stats = run_timed_pass(
            run,
            &compiled,
            cycles_per_run,
            &mut samples_ns,
            &mut scratch,
        );
        results.push(stats);
    }

    // 6. Verify deterministic checksum across all runs and check p95 budget.
    let expected_checksum = results[0].checksum;
    let mut total_errors = 0usize;
    let mut p95_flagged = false;
    for r in &results {
        total_errors += r.errors;
        if r.checksum != expected_checksum {
            total_errors += 1;
        }
        if r.p95_ns > P95_BUDGET_NS {
            p95_flagged = true;
        }
    }

    // 7. Print environment & structured benchmark report (after timing completes).
    println!("MotionWM P01 Layout Benchmark (Eight-Window Workload)");
    println!("=====================================================");
    println!("Command        : cargo bench --bench layout");
    println!(
        "Build profile  : {build_profile} ({} / {})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!(
        "Fixture        : {} ({steps_per_cycle} transitions/cycle x {cycles_per_run} cycles = {samples_per_run} transitions/run)",
        compiled.name
    );
    println!(
        "Warmup         : {} cycles ({} transitions, excluded)",
        WARMUP_CYCLES,
        WARMUP_CYCLES * steps_per_cycle
    );
    println!("Cycle checksum : 0x{cycle_checksum:016x} (invariants verified)");
    if let Ok(report) = inspect_displays(GapConfig::default()) {
        for (i, d) in report.displays.iter().enumerate() {
            let hz = d
                .refresh_hz
                .map_or_else(|| "unknown".to_owned(), |v| format!("{v} Hz"));
            println!(
                "Display [{i}]    : {} {}x{} @ {}% ({} DPI), {hz}{}",
                d.device_name,
                d.monitor_rect.width,
                d.monitor_rect.height,
                d.scale_percent,
                d.dpi_x,
                if d.is_primary { " [primary]" } else { "" }
            );
        }
    }

    println!();
    println!(
        "{:<5} {:>8} {:>18} {:>18} {:>18} {:>18} {:>10} {:>18} {:>6}",
        "Run", "Samples", "p50", "p95", "p99", "max", "mean(us)", "checksum", "errs"
    );
    for r in &results {
        println!(
            "{:<5} {:>8} {:>18} {:>18} {:>18} {:>18} {:>10.3} 0x{:016x} {:>6}",
            r.run_index,
            r.samples,
            fmt_us(r.p50_ns),
            fmt_us(r.p95_ns),
            fmt_us(r.p99_ns),
            fmt_us(r.max_ns),
            r.mean_ns / 1_000.0,
            r.checksum,
            r.errors
        );
    }

    let mut p50s: Vec<u64> = results.iter().map(|r| r.p50_ns).collect();
    let mut p95s: Vec<u64> = results.iter().map(|r| r.p95_ns).collect();
    let mut p99s: Vec<u64> = results.iter().map(|r| r.p99_ns).collect();
    let mut maxs: Vec<u64> = results.iter().map(|r| r.max_ns).collect();
    p50s.sort_unstable();
    p95s.sort_unstable();
    p99s.sort_unstable();
    maxs.sort_unstable();

    let total_samples: usize = results.iter().map(|r| r.samples).sum();
    let total_elapsed_ms: f64 = results.iter().map(|r| r.total_ms).sum();

    println!();
    println!(
        "Aggregate across {RUNS} runs ({total_samples} transitions, {total_elapsed_ms:.2} ms total):"
    );
    println!(
        "  p50 median / range : {}  [{} .. {}]",
        fmt_us(p50s[RUNS / 2]),
        fmt_us(p50s[0]),
        fmt_us(p50s[RUNS - 1])
    );
    println!(
        "  p95 median / range : {}  [{} .. {}]",
        fmt_us(p95s[RUNS / 2]),
        fmt_us(p95s[0]),
        fmt_us(p95s[RUNS - 1])
    );
    println!(
        "  p99 median / range : {}  [{} .. {}]",
        fmt_us(p99s[RUNS / 2]),
        fmt_us(p99s[0]),
        fmt_us(p99s[RUNS - 1])
    );
    println!(
        "  max median / range : {}  [{} .. {}]",
        fmt_us(maxs[RUNS / 2]),
        fmt_us(maxs[0]),
        fmt_us(maxs[RUNS - 1])
    );
    println!(
        "  checksum           : 0x{expected_checksum:016x} (consistent across all {RUNS} runs: {})",
        results.iter().all(|r| r.checksum == expected_checksum)
    );
    println!("  errors             : {total_errors}");
    println!(
        "  p95 <= 1.000 ms    : {}",
        if p95_flagged {
            "FLAGGED (> 1 ms)"
        } else {
            "PASS"
        }
    );

    if total_errors > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

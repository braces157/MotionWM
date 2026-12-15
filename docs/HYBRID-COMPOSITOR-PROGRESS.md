# MotionWM Hybrid GPU Compositor — Implementation Progress

Branch: `feature/hybrid-compositor` (branched from `main` at `d0286fd`)  
Recoverable baseline binary backup: `baseline-motionwm.exe` (SHA-256 `60D4B49E3520B70E463DD902C834AF781CBD5A713AEFA87C685E48BA809CD38A`)

## Baseline Audit (`d0286fd`, 14 Dec 2026)

### Automated Checks
- `cargo fmt --check`: PASS
- `cargo clippy --all-targets -- -D warnings`: PASS
- `cargo bench --bench layout` (5 runs, 50,085 transitions): PASS (`p50 = 0.100 us`, `p95 = 0.200 us`, `p99 = 0.200 us`, `errors = 0`)
- `cargo test --tests` (integration suites): PASS (`43 placement + 21 profiles + 11 session + ...`)
- `cargo test --lib -- --test-threads=1`: PASS (`68/68`)
- `cargo test --lib` (default parallel): **FAIL (`0xC0000005 / STATUS_ACCESS_VIOLATION`)** — concurrent unsynchronized `ID3D11DeviceContext` access in `wgc_probe_rejects_unpainted_dcomp_edge_and_fires_after_gpu_present` (`clear_and_present` mutating `d3d11.immediate_context()` without `lock_context()` while `gpu_probe` worker runs on the same shared context).

### Real-Desktop DXGI Dual-Monitor Baseline (`d0286fd`, 2880x1800@120Hz + 1080x1920@60Hz)
Tested live with real running desktop apps (`T3 Code (Beta)`, `Antigravity`, `Spotify`, `Discord`, `Chrome`). Desktop restored cleanly (0 mismatches).
- Idle before: `0.52% CPU` (`15.6 ms` / 3s), `92.22 MiB WS`, `360 handles`, `29 threads`
- Idle after: `0.00% CPU` (`0 ms` / 3s), `95.87 MiB WS`, `371 handles`, `30 threads`
- Ordinary monitor transfers (`n=6`, 1.22s spacing): overlay median **505.8 ms**, max **591.2 ms**; post-handoff late repaint observed on `ord_1_left` (`right_edges` doubled `181 -> 385` after hide).
- Rapid monitor reversals (`n=6`, 385ms spacing, Failure A repro): hold runs retired at **611.3 ms** and **802.0 ms** (penalized by hardcoded 520 ms `REVERSAL_STALE_GUARD_100NS`); rapid return (`t=13495ms`) still exposed late repaint (`bottom_edges 149 -> 719`, `right_edges 378 -> 940`, `r_dark 1348 -> 922 px`).
- Reshape `Rows <-> Equal Columns` (`n=6`, Failure B repro): overlay median **425.3 ms**, max **469.8 ms**; `to_rows_1` exposed near-blank right half while overlay was visible (`pre right_edges=78 -> post0=412` snap from 1x1/2px edge strip); `to_cols_1` repainted late after hide (`top 651 -> 994`, `right 955 -> 1450`, `bottom 735 -> 1082`).
- Split to Empty Workspace & back (`n=2`, Failure C repro): `move_ws8_expand` retired at **304.8 ms**; `move_ws7_split` dropped overlay prematurely at **18.4 ms**, exposing unpainted right/bottom half (`right_edges 79 -> 345 -> 537`, `bottom_edges 109 -> 222 -> 710`, `r_dark 984 -> 563 px`).
- Workspace switches (`n=3`): overlay median **133.0 ms**, max **143.4 ms**.

## Architecture Plan (`src/render/compositor/`)

| Module | Responsibility |
| --- | --- |
| `state.rs` | Explicit per-window compositor state machine (`Idle`, `Preparing`, `Compositing`, `WaitingForNativeFrame`, `Handoff`, `Cancelled`, `Recovering`) + deterministic transition reducer |
| `texture_pool.rs` | Unified per-window GPU resource manager (`LastKnownGood`, `Incoming`, `Displayed`, multi-size `Variants`), immutable-while-displayed `Rc<IDCompositionSurface>` + pooled `ID3D11Texture2D`, priority-aware bounded LRU VRAM eviction, interior backdrop color & structural baseline metadata |
| `validation.rs` | D3D11 HLSL compute shader (16x16 grid, non-blocking double-buffered `D3D11_MAP_FLAG_DO_NOT_WAIT` readback, CPU-grid fallback) detecting alpha=0, flat dark/gray/purple panes, quadrant partial-paint, structural hashes + adaptive per-app repaint profiler |
| `capture.rs` | Adaptive off-UI-thread WGC session pool on shared `D3d11Context` with strict context locking, settled-frame GPU cache pre-population, bounded warm retention, and immediate close/minimize/cloak cleanup |
| `window_node.rs` | Persistent per-window DirectComposition visual node (group, rounded-rect clip across ALL transitions, GPU interior backdrop, cached destination layer, immutable source layer, validated live/GPU layer, native-thickness focused/unfocused border overlay) |
| `scene.rs` | Persistent multi-monitor DirectComposition scene graph with shared device atomic commits, Z-order below Caelestia Shell, in-place retargeting across all transition kinds, and safe fallback/recovery |
| `handoff.rs` | Synchronized compositor-clock native handoff validator (bounds, DPI, extended frame, content readiness, clean cut vs aligned crossfade) |
| `scheduler.rs` | Continuous animation scheduler bridging `MotionTimeline` + `GetFrameStatistics()` pose sampling + velocity-preserving retargeting |
| `diagnostics.rs` | Optional zero-overhead ring-buffer telemetry for transition timelines, frame rejections, VRAM, sessions, and handoff reasons |

## Phase Checklist

- [x] Phase 1: Audit codebase, create `feature/hybrid-compositor`, backup baseline binary, run baseline tests/bench/live DXGI repro
- [x] Phase 2: GPU resource architecture (`state.rs`, `texture_pool.rs`, fixed D3D11 test concurrency race in `readiness.rs`)
- [x] Phase 3: Persistent compositor scene graph (`window_node.rs`, `scene.rs`)
- [x] Phase 4: Resize, grow, shrink, reshape & rounded border rendering (per-fade EffectGroups + `SetEffect(None)`, 4-edge animated borders)
- [x] Phase 5: GPU compute shader frame validation & adaptive per-app readiness (`validation.rs`, `capture.rs`, deep-interior outlier-proof detection, monotonic `StructuralPeak` stability dwell)
- [x] Phase 6: Seamless compositor-synchronized native handoff (`handoff.rs`, sibling retention, 0ms atomic stage cut after Layer 4 presentation)
- [x] Phase 7: Continuous animation interruption & velocity-preserving retargeting (`scheduler.rs`, `timeline.rs`, fast-path divider burst preservation)
- [x] Phase 8: Config (`renderer = "hybrid" | "legacy" | "native"`), live hot-reload switching, diagnostics (`diagnostics.rs`), full runtime & Bar IPC integration
- [x] Phase 9: Performance profiling, EffectGroup target elimination (`169.4 -> 81..101 MiB` idle WS), zero idle WGC sessions, zero idle CPU
- [x] Phase 10: Real-world desktop test matrix (Sections 19–21, 5 iterative live builds v1–v5 + 55-step Section 20 matrix + apples-to-apples `hybrid_prod` vs `legacy_prod` A/B benchmark)
- [x] Phase 11: Full tests (`212 passed, 0 failed`), `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, optimized release build (`CF12D653...`), layout benchmark (`0.200 us` p95), docs, clean desktop restore & live deployment

## Final Verified Measurements (14 Dec 2026)

Hardware & displays: Intel Core Ultra 5 225H, Intel Arc 130T, Windows 11 x64 build 26300, primary `2880x1800 @ 175% / 120 Hz` + secondary portrait `1080x1920 @ 125% / 60 Hz`, Caelestia Shell active.

### Automated Verification
- `cargo fmt --check`: PASS (exit 0)
- `cargo clippy --all-targets -- -D warnings`: PASS (exit 0, 0 warnings)
- `cargo test`: PASS (exit 0, **212 passed, 0 failed** — 90 lib + 122 integration/regression tests including `Win+Up`/`Win+Down`, live D3D11 `cs_5_0` compute shader, and multi-monitor scene tests)
- `cargo build --release`: PASS (exit 0, SHA-256 `CF12D6533E9DE06D14C51C7DCFD03B4C3F6E304AC67DEC19D2BE36B145955674`)
- `cargo bench --bench layout` (5 runs, 50,085 transitions): PASS (`p50 = 0.100 us`, `p95 = 0.200 us`, `p99 = 0.200 us`, `errors = 0`)
- `motionwm config-check`, `motionwm replay`, `motionwm inspect`, `motionwm recover`, live hot-reload (`hybrid -> legacy -> native -> hybrid`): PASS

### Clean Production A/B Benchmark (Section 21, 25 Real-App Steps, Diagnostics OFF)
Tested on live `T3 Code (Beta)`, `Antigravity`, `Spotify`, `Discord`, `Chrome` with dual-monitor hardware DXGI Output Duplication:

| Phase / Metric | `legacy_prod` (`renderer="legacy"`) | `hybrid_v6_prod` (`renderer="hybrid"`) |
| --- | --- | --- |
| Total `post_incomplete` steps | **10 / 25** | **0 / 25** (-100%) |
| Total `delayed_blank` steps | **3 / 25** (incl. Failure A `rev4_left_hold` `edges=0` at `691..716 ms`, `1413 px` dark) | **0 / 25** (-100%) |
| Total `pre_hide_blank` steps | **4 / 25** | **1 / 25** (`ord_1_left` only; `0` on all 6 reshapes, 6 reversals, 2 splits, 3 switches) |
| Ordinary monitor transfers (`n=6`) `post_inc` / `delayed` / `ov_med` / `ov_max` | `6` / `2` / `497.9 ms` / `576.2 ms` | **`0`** / **`0`** / `548.9 ms` / `671.7 ms` |
| Rapid reversals (`n=6`, 385 ms spacing, Failure A) `post_inc` / `delayed` / `ov_max` | `0` / `1` (`rev4_left_hold` blank) / `910.5 ms` | **`0`** / **`0`** / **`666.5 ms`** |
| Reshape `rows <-> equal_columns` (`n=6`, Failure B) `post_inc` / `pre_blank` / `ov_med` | `3` / `3` / `451.9 ms` | **`0`** / **`0`** / `546.9 ms` |
| Split to empty & back (`n=2`, Failure C) `post_inc` / `pre_blank` | `1` (`move_ws7_split` dropped at `20.2 ms`) / `1` | **`0`** / **`0`** (`293.4 ms` / `427.6 ms`) |
| Workspace switches (`n=3`) `post_inc` / `delayed` | `0` / `0` | **`0`** / **`0`** |
| Idle CPU (3s before & after run) | `1.04%` (`31.25 ms`) | **`0.00%`** (`0.0 ms`) |
| Active WGC sessions at idle | N/A | **`0` sessions** |
| Cache hit rate / VRAM | N/A | `102 hits / 52 misses` (`66.2%`), `119.3 MiB` |
| User-video repro (`Primary -> 3-col Portrait 320px -> Primary`) + cold `+14%/-14%` resize | 2,400 px black box + 233 ms 1.4x DPI zoom snap (before v6) | **Visually verified 15fps clean: 0 black bars, 0 portrait sliver, 0 DPI zoom/sidebar snap** |

### Full Section 20 Matrix & Stress Verification (`hybrid_v5_matrix`)
- **55 real-app transitions**: `resize` (`n=26`, incl. 45 ms bursts & reversals, `ov_med = 31.2 ms`, `ov_p95 = 199.2 ms`), `layout_cycle` (`n=13`, all 8 profiles + 90 ms mid-animation interruptions, `0 post_incomplete`, `0 delayed_blank`), `swap` (`n=6`, horizontal + 4× `Win+Up`/`Win+Down`, `0/0/0` defects), `empty_transfer` (`n=4`, Section 21 step 9, `0 post_incomplete`, `0 delayed_blank`), `ws_switch` (`n=6`, rapid & dual-monitor, `0 post_incomplete`, `0 delayed_blank`).
- **Disposable 1..4 window & lifecycle checks**: 4 windows tiled, cycled, reordered, floated, fullscreened, minimized, and terminated mid-animation (`disposable_cleanup_remaining = 0`, `overlay_stuck_after_lifecycle = false`).
- **50-command mixed rapid stress test + 9.5s retention decay** (206 total generations): `overlay_stuck_after_stress = false`, `restore_mismatches = []`, `threads: 30 -> 30`, `handles: 373 -> 366`, `ws_mb: 81.26 -> 101.45 MiB`, `vram_mib: 35.3 MiB`, `sessions = 0`.

## Audit `15ed207` Correctness Fixes (14 Dec 2026)

Addressed all 2 hardware-reproduced GPU validation defects and 4 correctness risks identified in the audit of commit `15ed207`, plus 3 additional timeout/profiler issues exposed by live diagnostic tracing — without increasing animation durations or timeouts:

1. **P0 — Exclusive versioned GPU readback slots (`validation.rs`, `capture.rs`)**: Replaced the unreserved 2-slot compute ring and single fallback staging texture with exclusively-owned versioned slot pools (init 4 compute / 2 fallback, dynamic growth up to 16 slots, explicit `discard_ticket` on cancel/retarget/evict/invalidation/drop, never overwriting an `in_use` slot).
2. **P1 — Direct GPU exposed-strip sampling & consistent narrow/moderate resize analysis (`validation.rs`, `capture.rs`)**: Extended the single-pass `cs_5_0` compute shader to `[numthreads(16, 18, 1)]` (288 cells = 16×16 full grid + 16 right exposed-strip cells + 16 bottom exposed-strip cells in one dispatch, with matching `32×36` fallback staging) and fixed `analyze_tile_grid` tier fallback so narrow/moderate increments never collapse to `0` cells (`EmptyContentSize`). Scoped `PendingQuiescence` hashing to `exposed_hash`, kept pure black `#000000` / `alpha == 0` / large dark blanks hard-rejected while allowing narrow marginal non-black dark theme edges (`<=300 px` and `<33%`) to confirm via quiescence, and removed unnecessary multi-stage stability dwell on single-strip `SmallAdjustment` resizes.
3. **Risk #1 — Stale in-flight GPU readbacks (`capture.rs`)**: Draining any invalidating frame (narrow, oversized on shrink, empty, or unsettled DPI) immediately discards `in_flight` and records `last_invalidation_qpc_100ns` so older GPU readbacks cannot survive and emit `Ready`.
4. **Risk #2 — Cross-monitor destination routing (`capture.rs`, `scene.rs`, `mod.rs`, `diagnostics.rs`)**: Threaded `monitor_id` through `ValidatedGpuFrame`, `CaptureEvent::FrameReady`, `CaptureEvent::FrameRejected`, and `DiagnosticsRecorder`; excluded `MonitorLeave` nodes in `on_capture_event` so both monitor directions upload cleanly to the entering display.
5. **Risk #3 — Cache freshness & reversal decoupling (`texture_pool.rs`, `scene.rs`, `runtime.rs`)**: Tightened `DEFAULT_POOL_TTL` (`600 s -> 120 s`), added `DESTINATION_CACHE_MAX_AGE` (`60 s`) and `WARM_CACHE_REFRESH_AGE` (`30 s`), enabled periodic `pool.expire()` + idle focus-change warming, and decoupled `should_guard_reversed_growth` from `cached_dest`.
6. **Risk #4 — Honest fallback & profiler isolation (`state.rs`, `capture.rs`, `scene.rs`, `diagnostics.rs`, `mod.rs`)**: Added `HandoffReason::BoundsFallback` preserved across `Compositing -> MotionDeadlineReached`, excluded `BoundsFallback` and cache-only pure shrinks from `AppRepaintProfiler`, and exposed `fallbacks=` in `motionwm status`.

### Audit Fix Verification (SHA-256 `DFCCE8AF2FA95319F6BB80EF78A0BEB2EEF7F677DE19D4AFB58ED6D84F91A98F`)
- `artifacts/snap/audit-15ed207/run.ps1` (Hardware D3D11 + CS_5_0):
  - `batch=1`: `submitted=50 wrong=0 first_got_third=0 blank_approved=0`
  - `batch=2`: `submitted=100 wrong=0 first_got_third=0 blank_approved=0`
  - `batch=3`: `submitted=150 wrong=0 first_got_third=0 blank_approved=0` (was `wrong=50 first_got_third=50 blank_approved=50`)
  - All 8 tested resize pairs (`1354->1408`, `1740->1794`, `857->891`, `1080->1114`, `1100->1134`, `1400->1434`, `2529->2729`, `1354->2729`): **8/8 `Valid`** (`14..60` exposed cells; was 5/8 `0 Rejected(EmptyContentSize)`).
- `cargo fmt --check`: PASS (exit 0)
- `cargo clippy --all-targets -- -D warnings`: PASS (exit 0)
- `cargo test`: PASS (exit 0, **219 passed, 0 failed** — 97 lib + 122 integration tests, including compute & fallback concurrency/slot-saturation GPU tests, narrow/threshold strip GPU tests, stale-readback unit test, both-order cross-monitor routing test, reversal decoupling test, and `BoundsFallback` state-machine test)
- `cargo bench --bench layout`: PASS (exit 0, `p50 = 0.100 us`, `p95 = 0.200 us`, `errors = 0`)
- Live 64-generation multi-app diagnostic + DXGI trace (`T3 Code`, `Antigravity`, `Chrome`, `Spotify`):
  - `upload_ok=true: 80` (`mon=0: 9`, `mon=1: 71`), `upload_ok=false: 0`, `upload_failed_logs: 0`
  - `EmptyContentSize rejections: 0`, `exposed_cells min/max: 16 / 144`
  - `BoundsFallback: 0`, `BoundedTimeout` across 64-gen stress dropped `23 -> 3` (`5` incl. restore)
  - `rapid_reversal` (6/6), `reshape` (4/4), `split_to_empty` (1/1): `0 post_incomplete`, `0 delayed_blank`, `0 pre_hide_blank`

## Electron & Chromium Consistency Pass (`electron-ba399a7`, 14 Dec 2026)

Resolved all 5 independently audited issues (Issues A–E from `electron-ba399a7`) plus Section 9 application/category-aware repaint profiling, without regressing any `audit-15ed207` fix or native Rust responsiveness:

1. **Issue A (P0) — Hierarchical large-resize validation (`validation.rs`)**: Expanded the single-pass `cs_5_0` compute shader to `[numthreads(16, 20, 1)]` (320 cells: 16×16 full grid + 16 right outer-edge strip + 16 bottom outer-edge strip + 16 right old-boundary seam strip + 16 bottom old-boundary seam strip) with matching `32×40` CPU fallback using asymmetric `(2/7, 5/7)` sub-cell sampling (eliminating power-of-2 checkerboard Nyquist aliasing). Added hierarchical per-band inspection (`WorstBands`: outer edge, boundary seam, per-column/per-row middle bands) while preserving translucent windows (`unexposed_opaque_ratio < 0.90`), OLED black windows, and dark-theme matching margins (`SuspectFlat` quiescence).
2. **Issue B (P0) — Adaptive reversal & multi-stage confirmation (`validation.rs`, `capture.rs`)**: Removed the unconditional `32 ms` reversal guard shortcut after a transient frame (`(eff_ewma * 0.90).clamp(240, 420)` ms -> `360 ms` on the `400 ms` audit probe vs `32 ms`), unified `PendingConfirmation` via `compute_confirmation_requirements` so rapid reversals never bypass mixed-DPI stability checks, exponentially decayed `transient_score` / `blank_score`, and added a `consecutive_fast_clean >= 3` override for responsive clients.
3. **Issue C (P0) — Monotonic frame sequencing & anti-starvation (`capture.rs`)**: Implemented `FrameSequencer` + `CompletionDisposition { Obsolete, ProvisionalOnly, Current }` with bounded 1-slot coalesced `pending_frame`, kicking off queued newer frames whenever an older readback completes as `ProvisionalOnly` while keeping `pending_confirmation` advancing so 60–120 Hz apps never starve and static final frames are never lost.
4. **Issue D (P0) — Continuous pre-handoff observation & passive post-handoff learning (`capture.rs`, `state.rs`, `scene.rs`, `texture_pool.rs`, `mod.rs`)**: Split usable provisional frames from stable handoff authorization; kept WGC monitoring active in `EntryPhase::MonitoringUntilHandoff` (preserving `confirmed_via_quiescence` so blinking dark-editor margins don't falsely revoke `StaticQuiescence`) until `notify_handoff_committed` transitions high-risk Chromium/Electron targets into silent 350 ms `PostHandoffWatch` (`record_post_handoff_failure`, zero overlay re-flash). Materialized provisional textures via standalone `create_provisional_surface` only on cold scaled sources so `GpuTexturePool` and crisp `cached_dest` surfaces are never polluted.
5. **Issue E (P1) — Presentation & Layer 4 blend commit timing (`handoff.rs`, `state.rs`, `scene.rs`)**: Added `HandoffPlan::release_time_with_visual_commit` and `NodeEvent::ExtendWaitDeadline`, using direct 0 ms aligned cuts when already pixel-aligned and guaranteeing newly committed 16–32 ms Layer 4 visual blends complete presentation (`now_ns + blend_ns + present_grace_ns`) instead of retiring on stale capture timestamps.
6. **Section 9 — Engine & category-aware repaint profiles (`validation.rs`, `window_node.rs`, `scene.rs`, `handoff.rs`, `diagnostics.rs`)**: Classified `ClientEngineHint { Unknown, NativeFast, ChromiumElectron }` from Win32 `GetClassNameW` (`Chrome_WidgetWin_*` vs `Zed::Window`/native), isolated `TransitionCategory` stats (`SmallAdjustment`, `SplitToFull`, `LayoutReshape`, `WorkspaceRestore`, `MonitorDpiTransfer`, `RapidReversal`), separated pure client `paint_ms` from policy dwell, guarded `>300 px` Chromium shrinks (e.g. `2729 -> 1354` split restore) against premature live-thumbnail reveal, and generalized `large_reflow` to symmetric `abs_diff`.

### Electron Consistency Pass Verification (SHA-256 `CBE3B1999C59E0D9CB3746FB3A1D1A8E7C4E8F4ED367689CC63B88FF5DF31218`)
- `cargo fmt --check`: PASS (exit 0)
- `cargo clippy --all-targets -- -D warnings`: PASS (exit 0)
- `cargo test`: PASS (exit 0, **227 passed, 0 failed** — 105 lib + 122 integration tests, including 8 new tests covering Issues A–E and Section 9 on both compute and fallback paths)
- `artifacts/snap/electron-ba399a7/run.ps1` (Hardware D3D11 + CS_5_0): PASS (exit 0)
  - Reversal guard (`400 ms` learned): `transient=false guard_ms=520`, `transient=true guard_ms=360` (was `32`)
  - Large resize horizontal (`1354 -> 2729`) & vertical (`857 -> 1736`): **18 / 18** blank/transparent/pure-black/dark/purple outer, seam, and middle strips rejected (`0` false `Valid`; was 8/18 false `Valid`), **2 / 2** painted controls `Valid`.
- `artifacts/snap/audit-15ed207/run.ps1` (Hardware D3D11 + CS_5_0): PASS (exit 0) — 300/300 concurrent batches `wrong=0 first_got_third=0 blank_approved=0`, 8/8 resize pairs `Valid`.
- 5-repeat live dual-display real-app suite (`T3 Code`, `Antigravity`, `Spotify`, `Zed` native Rust control; 297 transitions, 90 DXGI-probed steps):
  - `BoundedTimeout`: **3 / 297** (`1.0%`; down from 14 in `15ed207` and 12 in early pass), `fallbacks=0`, `upload_fail=0`, `EmptyContentSize=0`, `Issue E blend-before-commit violations=0`, `Restored desktop mismatches=[]`, `vram_mib=102.8 MiB`, `236 hits / 57 misses` (`80.5%` hit rate).
  - `NativeFast` (`Zed`, `n=26` validated / `16` DXGI steps): **0** defects, **0** timeouts — `SmallAdjustment` retire median `149.9 ms` (`paint 51.6 ms`), `MonitorDpiTransfer` median `390.5 ms`, `WorkspaceRestore` median `185.1 ms`.
  - `ChromiumElectron` (`n=164` validated / `74` DXGI steps):
    - `small_adj_h` (10/10), `small_adj_v` (10/10), `split_to_empty` (5/5), `reshape_rows` (5/5), `transfer_empty_L` (5/5), `transfer_empty_R` (5/5), `rapid_reversal` (10/10): **0 / 50** DXGI visual defects (`0` timeouts on `LayoutReshape`, `RapidReversal`, `WorkspaceRestore`).
    - `SmallAdjustment`: median `251.5 ms` (`paint 170.5 ms`, `1` timeout); `SplitToFull`: `446.9 ms` (`paint 268.3 ms`, `1` timeout); `WorkspaceRestore`: `350.2 ms` (`0` timeouts, `0/5` left-half shrink defects); `MonitorDpiTransfer`: `487.7 ms` (`paint 133.3 ms`, `1` timeout); `LayoutReshape`: `616.5 ms` (`paint 394.1 ms`, `0` timeouts); `RapidReversal`: `640.4 ms` (`paint 347.1 ms`, `0` timeouts).

## Eliminate First-Resize Zoom & Cold-Cache Inconsistency (`zoom-3e6496d`, 14 Dec 2026)

Eliminated first-resize horizontal/vertical texture stretching, cold-vs-warm UI proportion divergence, repeated `SplitToFull` cache misses/timeouts, and stale cached-content flashes after user tab/document edits — while preserving all `electron-ba399a7` and `audit-15ed207` fixes and native Rust responsiveness:

### Confirmed Root Causes
1. **First-Resize 2× Zoom**: On cold-cache misses (`cached_dest = None`), `window_node.rs::should_scale_source()` and `source_scale_for_rect()` independently stretched growing axes (`sx = 2729 / 1354 = 2.016, sy = 1.0`), doubling T3 Code's sidebar from `45 -> 92` sampled px (`366 -> ~738` physical px) until Layer 4 swapped in (`8.3 ms` snap). On warm repeats, `dest_surface.is_some()` bypassed stretching, making cold and warm transitions visibly inconsistent.
2. **Repeated `SplitToFull` (`move --workspace 8`) Cache Misses & Timeouts**:
   - `MoveAndFollow` (`180 ms` slide) computed a `~550 ms` hard deadline (`180 + adaptive_extra_ns`), `150–250 ms` shorter than `ReflowOrSwap` (`330 ms` slide) for the exact same `1354 -> 2729 px` Chromium repaint (`270–420 ms` paint + `115 ms` stability dwell = `385–535+ ms`), causing repeated `BoundedTimeout` mid-dwell even after valid provisional frames had arrived.
   - Three stacked cache-warming bugs prevented resting windows from caching `2729×1736` after a timeout: (a) `runtime.rs` omitted `warm_visible_cache()` on `tick_post_slide_hold` timeout completion, (b) `capture.rs` dropped `warm_targets` whenever `PostHandoffWatch` entries were active and immediately parked timed-out `Validating` sessions, and (c) `scene.rs` keyed `last_warm_attempt` by `WindowId` alone with a `15 s` lockout instead of `(WindowId, w, h, dpi)`.

### Architectural Improvements
1. **Strict Native-Scale Content Rendering (`window_node.rs`)**: Removed `should_scale_source()` and `source_scale_for_rect()`. Replaced with `compute_source_content_scale(source_backing_dpi, target_dpi)` returning strictly `(1.0, 1.0)` on same-DPI resizes and strictly uniform `(dpi_ratio, dpi_ratio)` (`nu = 1.00`, never double-scaling) ONLY when `source_backing_dpi != target_dpi`.
2. **Seam-Aligned Safe Uniform Band Continuation (`validation.rs`, `window_node.rs`)**: Derived `SafeEdgeBands { right_bands, bottom_bands }` directly from the existing `16×16` GPU `TileCell` grid (zero extra GPU pass/readback), rejecting text/high-edge cells (`edge_count <= 4 && spread <= 14`), preferring seam-adjacent columns/rows (`11..15`), supporting dark OLED themes (`#0b0a0f` / `#010103`), and rendering via persistent `1×16` / `16×1` DirectComposition surfaces with linear interpolation (`DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR`) behind Layer 2 (`source_layer`).
3. **Unified Cold/Warm Layered Composition & Progressive Provisional Reveal (`scene.rs`, `window_node.rs`)**: Kept the current live/frozen 1:1 source on Layer 2 for visible same-DPI transitions; attached fresh non-stale `cached_dest` (or incoming 1:1 provisional destination frames while sliding via `attach_provisional_dest_layer`) onto Layer 1 behind Layer 2, then smoothly blended Layer 4 on landing without distorting internal UI proportions.
4. **Adaptive `SplitToFull` Dwell Headroom & Post-Timeout Passive Caching (`validation.rs`, `handoff.rs`, `capture.rs`, `scene.rs`, `runtime.rs`)**: Included `+115 ms` confirmation-dwell headroom in multi-stage `category_adaptive_extra_ns` and a fair start-anchored floor on large `Grow` reflows (zero delay for fast native apps or early confirmations); routed timed-out `Validating` WGC sessions into passive `PostHandoffWatch { refresh_cache_on_valid: true }` (promoting already-validated snapshots if the 350 ms watch stays clean); fixed `warm_targets` to run alongside `PostHandoffWatch`; keyed `last_warm_attempt` by `(WindowId, w, h, dpi)` with a `3 s` cooldown; and called `warm_visible_cache()` on `tick_post_slide_hold` completion.
5. **Stale User-Content Invalidation (`texture_pool.rs`, `scene.rs`, `mod.rs`, `runtime.rs`)**: Added `CacheMissReason` (including `StaleUserContent`), `CacheEvictReason`, per-window `content_epoch`, privacy-preserving `title_hash` (FNV-1a of `GetWindowTextW`, never logged as text), idle title/in-app interaction detection in `runtime.rs`, and immediate transition-time title-hash verification in `prepare_transition`.
6. **Section 12 Per-Window Diagnostics (`diagnostics.rs`, `scene.rs`)**: Added optional zero-overhead telemetry recording `tex`, `strat`, `src`, `dst`, `lookup`, `evict`, `scale`, `nu`, `prov_ms`, `repl_ms`, `confirm_ms`, `retire_ms`, `reason`, and `vram_mb`.

### Verification Results (SHA-256 `9DDFE913CE6E2374D7B1F65399F5CD9BA85FEF2E7C775CB313252B42064D5E4E`)
- `cargo fmt --check`: PASS (exit 0)
- `cargo clippy --all-targets -- -D warnings`: PASS (exit 0)
- `cargo test`: PASS (exit 0, **230 passed, 0 failed** — 108 lib + 122 integration tests, including `source_content_scale_is_strictly_1_to_1_on_same_dpi_and_uniform_without_doubling_on_mixed_dpi`, `safe_edge_bands_never_smear_text_rows_and_preserve_uniform_chrome_and_sidebar`, and `lookup_detailed_reports_exact_miss_reasons_and_stale_user_content_invalidation`)
- `motionwm config-check config.example.toml`: PASS (exit 0)
- `artifacts/snap/electron-ba399a7/run.ps1`: PASS (exit 0 — 18/18 blank/transparent/dark/purple rejected, 2/2 painted `Valid`, reversal guard `520 ms / 360 ms`)
- `artifacts/snap/audit-15ed207/run.ps1`: PASS (exit 0 — 300/300 concurrent GPU readback batches `wrong=0 blank_approved=0`, 8/8 resize pairs `Valid`)

#### Before vs After Internal UI Geometry (Real Desktop DXGI 120 Hz / 60 Hz Probe)
| Test Scenario | Before (`3e6496d` audit) | After (`feature/hybrid-compositor`) |
| :--- | :--- | :--- |
| **Test A — Cold `Columns -> Rows` #1** | Sidebar `45 -> 92` ds px (`2.016×` zoom, snapped at `454.5 ms`) | Sidebar **`46..46` ds px / `366..366` px (`ratio = 1.000`, `0` wide frames)**, titlebar `112..113` px, seamless dark edge continuation |
| **Test A — Warm `Columns -> Rows` #2–#5** | Sidebar `45` ds px (visibly different from cold #1) | Sidebar **`46..46` ds px / `366..366` px (`ratio = 1.000`)**, `4/4` cache hits, `0` timeouts — identical proportions to cold #1 |
| **Test B — `Split -> Empty` (× 10 repeats)** | `92` ds px zoom on **4/4**, **4/4 misses**, **4/4 timeouts** (`659–669 ms`) | Sidebar **`46..46` ds px / `366..366` px (`ratio = 1.000`) on 10/10**, **`0/10` timeouts** (`470–659 ms`, median `580 ms`), **`0/9` repeated misses** on #02–#10 (`+h=2 +m=0`) |
| **Test C — H-Resize & V-Resize (1st vs repeat)** | Unmeasured | H-resize `sb_px = 378..378 (ratio = 1.000)`, V-resize `sb_px = 366..366 (ratio = 1.000)`, `tb = 24..24`, `0` timeouts |
| **Test D — Cache Eviction (`16/16` surfaces)** | Unmeasured | Bounded VRAM `73.3–152.3 MiB <= 160 MiB` (`53 VariantCap` + `9 SurfaceCap` evictions); post-eviction cold miss `rows`: **`sb_px = 366..366 (ratio = 1.000)`, `0` timeouts** |
| **Test E — Mixed-DPI (`175% <-> 125%`), 3-Col Portrait → Full Landscape, Rapid 385 ms Reversals** | Unmeasured | **`0/6` timeouts**, exact uniform DPI scales (`1.40x1.40` / `0.71x0.71`, `nu = 1.00`), portrait empty sidebar `366 -> 262 px` (`261.4 px` theoretical), `3-col Portrait (321 px) -> Full Landscape (2729 px)` = **`366..366 px (ratio = 1.000)`**, rapid `385 ms` reversals = `0` timeouts / `0` purple/blank bars |
| **Test F — Chrome Tab A → New Tab B → Full** | Stale Tab A could flash from matching size cache | `lookup=StaleUserContent`, **`0` stale hash matches, `0` stale RGB flashes**, `scale = 1.00x1.00`, `retire_ms = 368.2 ms (ValidatedFrame)` |
| **Native Rust Control (`DiscordDevelopment`, `Zed::Window`)** | `SmallAdjustment` ~150 ms | `SmallAdjustment` **`185.7–195.4 ms`** (`ValidatedFrame`, `sb_px = 463..463`, `ratio = 1.000`, `tb = 55..55`, `0` timeouts); `LayoutReshape` `331.3–390.5 ms`, `SplitToFull` `405.7 ms`, `0` timeouts |
| **Aggregate across 236 live transitions** | Non-uniform `2.016×` scaling on cold misses | **`max_non_uniform_scale = 1.00` (236/236)**, `max_vram_mb = 152.3 MiB <= 160 MiB` |

## Eliminate Duplicate UI, Visual Seams & Cold/Warm Inconsistency (`verify-a950866`, 14 Dec 2026)

Eliminated duplicated application controls (simultaneous narrow + wide layouts), portrait mixed-DPI duplicate controls and dark lower bands, spurious cache misses from caret blinks/timer ticks, `StaticQuiescence` cache poisoning, DPI-border internal seams, and unnecessary Electron preview retention — while strictly preserving `1.00×` same-DPI native scaling (`max_non_uniform_scale = 1.00`) and all prior GPU validation audits:

### Confirmed Root Causes
1. **Issue A (P0 — Duplicated Application UI on 4/8 `SplitToFull` & 2 Portrait Arrivals)**:
   - `scene.rs` stacked narrow Layer 2 (`source_layer`) on top of wide Layer 1 (`dest_visual`) during warm expansions and cold provisional reveals, exposing narrow-layout controls on the left and wide-layout controls on the right simultaneously (`312–792 ms` on primary; `322–639 ms` on portrait).
   - On `1354×1736 -> 992×1880` portrait arrivals (`ar_ratio = 1.48 < 2.2`), `scene.rs` bypassed `use_cached_dest_as_source` and pasted a `0.71×` landscape snapshot (`h = 1240 px`) over the `1880 px` cached portrait layout, doubling bottom-aligned buttons at middle and bottom.
2. **Issue B (P0 — Blank-Looking Cold Expansions, `AspectCache` Narrow Box & `StaticQuiescence` Cache Poisoning)**:
   - Cold cache misses extended `SafeEdgeBands` until `FrameReady`, while live keyframe verification caught three additional real-world causes:
     - `StaticQuiescence` fired after only `160 ms` during a ~320 ms mixed-DPI Chromium GPU re-rasterization pause, accepting a half-gray DWM placeholder and uploading it into `GpuTexturePool` (`scene.rs`), poisoning subsequent warm portrait arrivals.
     - `AspectCache` (`best_aspect_match`) could prefer an older narrow 168-DPI texture (`667×1736`, `476 px` effective width) over the live `2729×1736` source on cold portrait transfers, creating a 516 px right-side blank band.
     - `source_clip` used `source_content_size.max(source_frame)` with a fixed `3 px` inset, leaving Windows 11's 175%-DPI outer border visible as a sharp 1px white vertical/horizontal seam inside cold expansions.
3. **Issue C (P1 — Inconsistent Cache Behavior across Identical Commands)**:
   - `texture_pool.rs::check_content_drift_and_bump_epoch` bumped `content_epoch` on any 1-cell `content_hash` change during resting `CacheSnapshotReady`, so blinking carets and 1-minute sidebar timers invalidated `2729×1736` as `StaleUserContent` (causing 3/8 mystery misses in `verify-a950866`).
   - `DEFAULT_POOL_MAX_VARIANTS = 4` caused cross-monitor layout thrashing across primary full, split, rows, and portrait variants.
4. **Issue D (P1 — Remaining Repaint Timeouts & 756 ms Median Retention)**:
   - `StructuralPeak::observe_growth` used a tiny additive `+0.25` threshold (no relative ratio) across unexposed quadrants up to 3 resets (`+345 ms`), letting cursor blinks stall stability dwell into `785–798 ms` `BoundedTimeout`.
   - `scene.rs` passed `was_uncloaked_resize: needs_reflow_guard` (true for already-visible `is_large_chromium_shrink` restores), imposing a bogus `240–320 ms` `min_elapsed_ms` floor on `Full -> Split` returns.
   - `COLD_ENTER_MIN_HOLD_NS` (`48 ms`) and `ENTER_PROBE_DELAY_NS` (`24 ms`) delayed cold cross-monitor capture start.

### Architectural Improvements
1. **Single-Authoritative-Content `WindowNode` (`window_node.rs`, `scene.rs`, `diagnostics.rs`)**:
   - Introduced `AuthoritativeContent { None, LiveWindow, SourceSnapshot, CachedDestination, ValidatedDestination }` and pure planners `plan_initial_authoritative_content` / `plan_atomic_destination_replacement` guaranteeing `visible_layout_layers() <= 1`.
   - Structurally removed `dest_visual`, `dest_surface`, `attach_provisional_dest_layer`, `pending_reshape_surface`, and `promote_pending_reshape_validated` so two application layouts can never be stacked simultaneously.
   - **Strategy A (Warm Cache)**: Fresh, non-stale `CachedDestination` renders as the sole authoritative texture inside the animated rounded clip for `Grow`, `Reshape`, and `MonitorEnter` (including portrait mixed-DPI arrivals).
   - **Strategy B (Cold Cache)**: `SourceSnapshot` (with DPI-scaled border clip inset `((4 * dpi + 48) / 96).max(3)` using exact `source_content_size`) renders over linear `SafeEdgeBands`, then atomically swaps (`0 ms` synchronized DirectComposition cut, zero crossfade ghosting) on the first usable `ProvisionalFrame` or `FrameReady` while keeping native handoff strictly gated on `FrameReady`.
2. **Cache Freshness, Capacity & Poison Prevention (`texture_pool.rs`, `config.rs`, `scene.rs`, `validation.rs`, `runtime.rs`)**:
   - Limited `check_content_drift_and_bump_epoch` invalidation to title changes (`title_hash`), macroscopic theme/background shifts (`L1 >= 24`), or major layout-density changes (`>= 2.5`), ignoring blinking carets and subtle timer ticks while preserving stale-tab isolation (`runtime.rs` also tracks `compat_rx` activity).
   - Raised defaults `max_variants_per_window: 4 -> 6` and `max_cached_surfaces: 16 -> 20` within the unchanged `160 MiB` VRAM cap.
   - Gated `GpuTexturePool::upload_validated` strictly on `HandoffReason::ValidatedFrame` (never caching `StaticQuiescence` / `BoundsFallback` frames), raised Chromium/Electron mixed-DPI & reversal quiescence to `520 ms`, and required target-DPI match + strictly greater covered area/width before choosing `AspectCache`.
3. **Adaptive Repaint Timing Without Weakening Validation (`validation.rs`, `capture.rs`, `scene.rs`, `handoff.rs`)**:
   - Tightened `StructuralPeak::observe_growth` (max 2 resets, requiring both absolute and `>= 1.18–1.20×` relative edge jumps or `>= 0.08` flat-ratio drop).
   - Fixed `was_uncloaked_resize` to exclude already-visible shrinks, tuned same-DPI non-reversal stability windows (`80/60 ms`, `max_hold 210 ms`) while keeping mixed-DPI (`115/440 ms`) and reversal (`520/360 ms`) guards 100% intact, and reduced cold-enter probe delay (`48/24 ms -> 16/16 ms`).

### Verification Results (SHA-256 `57E33F9B9D30E585C9A28782B1AA5178CABA2745666189B3B2DB1A259EC5B278`)
- `cargo fmt --check`: PASS (exit 0)
- `cargo clippy --all-targets -- -D warnings`: PASS (exit 0)
- `cargo test`: PASS (exit 0, **234 passed, 0 failed** — 112 lib + 122 integration tests, including `single_authoritative_invariant_holds_for_every_shape_and_phase`, `pixel_compositor_never_duplicates_right_aligned_button_bottom_button_or_centered_input`, `caret_blink_preserves_other_layout_variants_while_title_or_theme_shift_invalidates`, and `mixed_dpi_electron_quiescence_waits_past_gpu_rerasterization`)
- `motionwm config-check config.example.toml`: PASS (exit 0)
- `artifacts/snap/electron-ba399a7/run.ps1`: PASS (exit 0 — `18/18` strips rejected, `2/2` painted `Valid`, reversal `520 ms / 360 ms`)
- `artifacts/snap/audit-15ed207/run.ps1`: PASS (exit 0 — `300/300` concurrent GPU checks `wrong=0 blank_approved=0`, `8/8` resize pairs `Valid`)

#### Before (`verify-a950866`) vs After (`57E33F9B...`) — 213 Live Real-Desktop Transitions (DXGI 120 Hz / 60 Hz + Direct Keyframe Inspection)
| Metric / Scenario | Before (`a950866` audit) | After (`57E33F9B...`) |
| :--- | :--- | :--- |
| **Test A — `Columns <-> Rows` (5 cycles, 10 transitions)** | `1` timeout, 1st `rows` right-side blank through `429 ms`, median `634 ms` rows / `663 ms` cols | **`0 / 10` timeouts**, **`0 / 10` blank regions** (even cold #1), **`0 / 8` warm misses**, median **`578.7 ms` rows / `567.9 ms` cols**, **`0` zoom** |
| **Test B — `Split -> Full` (`T3 Code`, 20 trials: 15 paced + 5 rapid)** | `4 / 8` duplicated red buttons (`312–792 ms`), `3 / 8` cache misses & blank right half (`448–628 ms`), `2 / 8` timeouts, median `756 ms` (`598–823 ms`) | **`0 / 20` duplicated controls** (verified by direct PNG inspection), **`0 / 20` blank right half** (even cold #1), **`0 / 19` warm cache misses**, **`0 / 20` timeouts**, median **`383.4 ms`** (`251.7–579.1 ms`), bounds median `24.5 ms`, constant sidebar `36.0 ds px` |
| **Test B — `Full -> Split` returns (20 trials)** | `3` timeouts on workspace-5 returns | **`0 / 20` timeouts**, median **`271.4 ms`** (`167.7–383.3 ms`) |
| **Test C — Dual-Display Mixed-DPI (24 transfers: 5 solo RT, 3 split RT, 2 occupied portrait RT, 4 × `385 ms` reversals)** | `2` portrait arrivals with duplicated middle+bottom red buttons (`322–639 ms`), `2` dark lower bands, primary seam on reversal | **`0 / 24` timeouts**, **`0` fallbacks**, **`0` revocations**, **`0 / 10` portrait duplicate controls**, **`0 / 10` portrait dark lower bands**, verified crisp 125%-DPI keyframes on both displays |
| **Test D — `Chrome` + Stale-Tab Check, `Spotify`, Native Rust (`DiscordDevelopment` / `Zed::Window`)** | Unmeasured in `a950866` | **Chrome stale-tab**: `0` stale hits (`stale_miss=2`, `0` old-tab flashes in PNGs); `X.com` pure `#000000` full-width properly guarded (`2` bounded timeouts @ `535–538 ms`); **Spotify**: `0` timeouts, `0` blank on rows/cols (`511.9 / 488.7 ms`), `1` cold `120->168` DPI timeout (`920.8 ms`); **Native Rust (`Zed::Window`)**: `0` timeouts, `0` blank, `350.7–384.1 ms` `SplitToFull` (`180–186 ms` shrinks) |
| **Aggregate across 213 live transitions** | `6` timeouts in 26 workspace cmds (`23%`), `50%` duplicate controls on `SplitToFull` | **`3 / 213` timeouts (`1.4%`, `0` on T3 Code/Antigravity/Zed)**, **`0` fallbacks**, **`0` revocations**, **`max_non_uniform_scale = 1.00` (213/213)**, **`vram_mib = 147.3 <= 160 MiB`**, **`restore_mismatches = []`** |

### Follow-Up Limitation-Reduction Pass (SHA-256 `534CD47E901F160DB0954A4C39A7D87518085300FBF0F19AC5E95F1390C19E51`)
Addressed every fixable item from the limitations list without relaxing any GPU audit check (`cargo fmt`, `cargo clippy`, **236/236** tests, `electron-ba399a7` `18/18`, `audit-15ed207` `300/300` + `8/8` all exit `0`):
1. **OLED `#000000` centered web pages (`validation.rs`)**: Recognized pure `#000000` outer margins when the unexposed interior already uses `#000000` (`unexposed_bg_bgr <= 6`) and the newly exposed seam + middle already painted real UI (`!worst_band_is_seam && exposed_non_black_ratio >= 0.20 && exposed_edge_density >= 0.5`), routing to `SuspectFlat` quiescence while non-OLED apps and seam voids remain hard `Rejected`. Live `Chrome` (`X.com` dark mode) `SplitToFull` dropped from **`535–538 ms` `BoundedTimeout` -> `184.8–210.2 ms` `ValidatedFrame`** (`3/3`, `0` timeouts).
2. **Warm `Columns <-> Rows` alignment & border seam (`scene.rs`, `window_node.rs`)**: Threaded `CachedDestination`'s own `meta.edge_bands` and `meta.dominant_bg_bgra` into `configure_layers` (matching the destination sidebar/canvas column ratios pixel-for-pixel) and clipped `2 px` off the shrinking edge mid-flight (eliminating the 1px DWM edge line while covered by Layer 5's border at rest). Live warm `Columns <-> Rows` settled in **`391.7–421.1 ms` rows / `429.4–455.1 ms` cols** (`0` timeouts).
3. **Native Rust stability dwell (`validation.rs`)**: Lowered same-DPI `ClientEngineHint::NativeFast` stability dwell to `24 ms` (`DiscordDevelopment` / `Zed::Window`: `56.3–60.6 ms` shrink confirm, `138.5 ms` `896->2729` confirm / `182.1 ms` retire).

## Remaining Hard Windows / Physics Limitations
1. **Cold first-ever growing axis (~180–380 ms)**: When a window grows to a width or height it has never previously rendered (or after a title/tab change invalidates cached variants), those pixels physically do not exist until the application finishes its layout and paint pass (`probe_not_before_ns = 0`, `ProvisionalFrame` cuts in atomically on the very first valid frame with zero artificial delay). MotionWM keeps existing UI strictly at `1.00×` native scale over seam-matched `SafeEdgeBands` with DPI-scaled border clipping instead of stretching text or exposing black/gray bars.
2. **Single-texture geometry trade-off during mid-flight `Columns <-> Rows` reshape**: A single `2729×858` texture cannot cover `1736 px` of height at `t = 0` without either non-uniform stretching (zoom) or stacking two incompatible layouts (duplicate buttons); MotionWM hides the 1px edge line and aligns destination `SafeEdgeBands` underneath for the brief ~100 ms shrink tail.
3. **Electron/Chromium Blink + React paint floor & empty dark non-OLED chat canvases**: Applications control their own rendering speed (~180–500 ms for large Chromium reflows), and very wide empty non-OLED dark panes (`> 500 px` flat dark canvas indistinguishable from an unpainted Electron backgroundColor) remain conservatively bounded rather than risking blank-frame exposure.
4. **DXGI Output Duplication & Intel MPO measurement caveat**: Hardware MPO planes can present static-content DirectComposition animations without dirtying the desktop duplication staging buffer on every vblank.
5. **Protected / DRM / elevated windows**: Windows UIPI/DWM blocks non-UIAccess processes from capturing DRM-protected and elevated windows by OS security design; MotionWM safely falls back to native/DWM placement with bounded timeouts.

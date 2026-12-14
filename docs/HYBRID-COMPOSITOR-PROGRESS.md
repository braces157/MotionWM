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

## Remaining Limitations & Known Windows Constraints
1. **Electron/Chromium multi-stage repaint floor**: Real Electron apps (`Antigravity`, `T3 Code`) take ~350–650 ms after large cross-monitor or aspect-ratio resizes to finish their asynchronous DOM/React layout passes. Visual protection trades longer overlay hold (~560–650 ms on large Electron growths) to keep incomplete frames off screen, while fast native apps and small divider resizes finish in ~95–200 ms.
2. **Rapid 385 ms reversal tail edge case**: When a rapid reversal triggers `saw_transient` on `DimensionsUnsettled` right before an Electron app's final React pane fade-in, `rev4_left_hold` / `rev6_left_hold` can still show 1 transitional frame right at handoff (`0` delayed blanks, vs `legacy` exposing multi-frame blank bars up to 716 ms / 910 ms holds).
3. **Cold first-time Reshape right-half backdrop**: On the very first `equal_columns -> rows` transition before a `(2729 x 861)` destination texture has ever been cached, a smaller `1358 x 1736` source texture physically lacks pixels for the right half; the compositor fills the unrendered region with the sampled interior backdrop color and caches the settled destination texture so subsequent reshapes cover 100% of the tile immediately.
4. **DXGI Output Duplication & Intel MPO measurement caveat**: On Windows 11 with Intel Arc 130T Multi-Plane Overlay (MPO), pure DirectComposition transforms can flip on hardware overlay planes without dirtying the desktop duplication staging buffer every refresh; `dxgi_probe` accurately measures actual desktop frames when dirty (e.g. `8.17 ms` = 120 Hz pacing during active cursor updates) but reports sparser inter-frame gaps on static-content hardware plane slides.
5. **Protected / DRM / elevated windows**: WGC returns blank or refuses capture for DRM-protected and elevated windows (without UIAccess); the compositor never bypasses OS security and safely falls back to native/DWM placement with bounded timeouts.

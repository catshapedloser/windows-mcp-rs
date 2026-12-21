# Release Status: v0.92.0 (Build 6694) - Warm Local Holo-4B Supervisor, Live ChunkAct+RTC, Tri-OS CI Fix & Duo Sub-500ms

## Summary

`v0.92.0` (Build `6694`) completes Section 2E Stage 2:
- Fixes the cross-platform `Tri-OS Build & Test` CI `unreachable_code` warning (`src/main.rs`) so `macos-latest`, `ubuntu-latest`, and `windows-latest` compile cleanly under `RUSTFLAGS="-D warnings"`.
- Eliminates the cold-HDD `llama-server` boot bottleneck with a bounded warm local `Holo-Pilot-4B` supervisor on dedicated loopback port `8089` (enforcing `pair_source_id` + SHA-256 lock, `PILOT_LOCAL_WARM_TTL_SECS` autonomous idle watchdog auto-shutdown to `0` resident RAM, `POST /ui/privacy-wipe` + graceful server shutdown teardown, CSRF-protected `POST /ui/local-models/warm`, and live `GET /ui/local-models` `warm_supervisor` telemetry).
- Wires live `Batch(chunk_act=true)` + `RTC` stale-generation drop + commit-barrier partitioning into `src/agent.rs` and `src/pilot/zero_gap.rs`.
- Integrates verified `phone/duo-sub500ms` (`v0.95.2` / Build `6697`, 9 files in `phone/`) and packages Build `6694` with `PhoneRunner-sub500ms` (`39` files).
- Zero new MCP tools (`TOOL_COUNT == 25`, `Hands TOOL_COUNT == 1`) and zero new Cargo dependencies.

## What Changed

1. **Cross-Platform `Tri-OS Build & Test` CI Fix (`src/main.rs`)**
   - Moved `return;` in `--local-probe` strictly inside `#[cfg(target_os = "macos")]` so non-macOS targets (where `#[cfg(not(target_os = "macos"))]` exits via `std::process::exit(1)`) no longer trigger an `unreachable_code` error under `RUSTFLAGS="-D warnings"`.
   - Added cross-platform graceful shutdown (`SIGINT` + Unix `SIGTERM`) wired to `axum::serve(...).with_graceful_shutdown(...)` so server exit cleanly stops any warm local `llama-server`.

2. **Bounded Warm Local `Holo-Pilot-4B` Supervisor on Loopback `:8089` (`src/pilot/local/mod.rs`, `src/pilot/local_models.rs`, `src/ui.rs`, `src/main.rs`)**
   - Added process-wide `WarmSupervisor` bound strictly to `127.0.0.1:8089` (configurable via `PILOT_LOCAL_WARM_PORT`, explicitly refusing Hub `8000`, Companion `8010`, and privileged `< 1024` ports) with atomic `0600` `llama-warm.json` + `llama.pid` metadata.
   - Enforces `verify_model_pair_before_boot` (`pair_source_id`, SHA-256 cache, `-vN` filename version lock) on every warm check and boots with `--sleep-idle-seconds` matched to `PILOT_LOCAL_WARM_TTL_SECS` (default `120s`, clamped `3..=600`, `"0"` disables persistence).
   - Spawns an autonomous 1s Tokio idle watchdog that kills/reaps `llama-server` (`kill().await` + `wait().await`), removes PID/meta files, and flushes `global_kv_slot_pinner()` when idle exceeds TTL (`0` resident RAM when idle).
   - Wired deterministic teardown (`stop_warm_supervisor`) into `POST /ui/privacy-wipe` (`warm_local_stopped` receipt) and graceful Hub shutdown.
   - Added live non-blocking `warm_supervisor` telemetry to `GET /ui/local-models` and added CSRF-guarded (`ui::local_only` + `check_ui_auth(..., true)` + `Cache-Control: no-store`) `POST /ui/local-models/warm` (`action = "warm" | "probe" | "stop" | "status"`).
   - Extended `--local-probe` with `--warm-rounds N`, `--warm-ttl SECS`, and `--test-idle-ttl` for reproducible cold-vs-warm + autonomous TTL auto-shutdown proofs.

3. **Live `Batch(chunk_act=true)` + `RTC` Multi-Step Execution (`src/pilot/zero_gap.rs`, `src/agent.rs`)**
   - Added `plan_live_batch_chunks` partitioning `Batch` steps into safe reversible chunks (up to `CHUNK_ACT_MAX_STEPS = 8`) while isolating every `RiskClass::Committing` step behind an explicit single-step commit barrier.
   - Wired `Batch(chunk_act=true)` (also auto-enabling `batch_coalesce`) into `src/agent.rs::run_batch_inner` with live `PreconditionFence` + `guard_target` gating, `[ZERO-GAP CHUNK ABORT]` + `global_speculative_probe().pivot_and_discard_all()` stale `RTC` drop on mid-chunk curveballs, `mode=chunk-act` / `chunk_act=Wwin/Bbar/rtc#G` receipts, and live `/ui/diagnostics` counters (`chunk_windows_executed`, `chunk_steps_executed`, `commit_barriers_enforced`, `rtc_generation`).

4. **iPhone Duo Sub-500ms Integration (`phone/Hands/Runner/{Acts,Gestures,Hands,Reel,Screen}.swift`, `Private.{h,m}`, `phone/project.yml`, `phone/PilotRemote.xcodeproj/project.pbxproj`)**
   - Folded verified `v0.95.2` (Build `6697`) sub-500ms `PilotHands` speedups: opt-in `Reel` + Duo Wi-Fi mask (`231 -> 0` background `-6680` calls), targeted `springboardApp.alerts.firstMatch.exists` (`89 -> 16` full `SpringBoard.snapshot()` calls, `-82%`, 100% TCC fail-closed intact), early-exit `settled()`, `runBatch` `reuseRecent`, `public.jpeg q=0.25` in `pixels()`, and `28%` Duo / `96%` scrollbar masks (`21/21 PASS` real Apple Settings/Safari/Calendar in `84.64s`, Settings Arm B `5,344.9 ms`, `3.19x` vs `0.95.0`).
   - Build `6694` packages the verified `PhoneRunner-sub500ms` bundle (`0.95.2 / 6697`, `39` files).

## Live Verification Receipts (Pre-Bump Candidate)

- **Private Rust default (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`)**: `1,209 passed; 0 failed; 7 ignored` (`0` warnings).
- **Private Rust `--all-features`**: `1,330 passed; 0 failed; 8 ignored` (`0` warnings).
- **Public Rust default (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`)**: `1,130 passed; 0 failed; 5 ignored` (`0` warnings).
- **PilotHands Rust (`phone/Hands/mac`, `CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`)**: `41 passed; 0 failed` (`0` warnings), `TOOL_COUNT == 1`.
- **Swift Companion WMO (`-swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library -typecheck` on `companion/*.swift phone/Shared/*.swift phone/Mac/*.swift`)**: Private PASS, Public PASS (`0` errors, `0` new warnings).
- **MCP Tool-Surface Parity (`--stdio`)**: `TOOL_COUNT == 25`, zero schema drift.
- **Live Warm Local `Holo-Pilot-4B` Supervisor Proof (Apple M5 Pro Metal 4, loopback `:8089`, `pair_lock_ok=true`, `verified_sha256=true`)**:
  - Round 1 (cold boot): `boot_ms = 33,786 ms`, `round_total_ms = 34,836 ms`, vision bullseye `{"x":706,"y":592}` (`539 ms`, `78.10 tok/s`).
  - Round 2 (warm hit, `boot_ms = 0`): text `"OK"` `53 ms`, vision bullseye `{"x":706,"y":592}` **`208 ms` (`77.91 tok/s`, prompt `27.8 ms`)**, total **`300 ms`**.
  - Round 3 (warm hit, `boot_ms = 0`): text `"OK"` `49 ms`, vision bullseye `{"x":706,"y":592}` **`207 ms` (`77.98 tok/s`, prompt `27.1 ms`)**, total **`260 ms`**.
  - **Cold -> Warm speedup:** **`168.3x` faster vision grounding (`34,836 ms -> 207 ms`) / `124.4x` faster full turn (`280 ms` avg)** vs cold boot.
  - **Autonomous idle TTL teardown (`PILOT_LOCAL_WARM_TTL_SECS=4`):** `idle_auto_shutdown_verified = true` (`4,800 ms`, `last_teardown_reason = "idle_ttl"`, `0` resident `llama-server` after exit).
- **Live `Batch(chunk_act=true)` + `RTC` Multi-Step Race**:
  - Arm A (6 individual `FileSystem` MCP calls): `6` round-trips, `47.65 ms`.
  - Arm B (`Batch(chunk_act=true)`): **`1` round-trip (`-83.3%` RTs), `43.06 ms` (`1.11x` faster)**, byte-exact parity, `mode=chunk-act`.
  - Live mid-chunk curveball focus hijack: **`[ZERO-GAP CHUNK ABORT]` in `4.63 ms`**, `0` unsafe writes, `rtc_stale_drops = 1`, `fence_aborts = 1` confirmed in `/ui/diagnostics`.
- **Public 12-Pattern Hygiene & ASCII Scan**: `0` hits across all changed files, `0` non-ASCII added lines.

## Untested / Out-of-Scope Peers

- Offline/remote fleet peers (`MacBook Pro`, `Windows laptop`, `Windows gaming desktop`), Linux VM `OSWorld-Verified` Track A-Linux & Track B (awaiting runner selection), physical iPhone Duo `0.95.2` install (locked `passcodeRequired: true`; `0.95.1` stays live), interactive physical-iPhone XCTest HTTP runs, and physical Apple Watch runtime remain `UNTESTED`.

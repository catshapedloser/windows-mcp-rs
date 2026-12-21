# CircuitPaw Pilot v0.93.0 (Build 6695) Release Status

## Summary

v0.93.0 closes every real operational gap identified during live v0.92.0 verification:

1. **Permanent Cold-Disk Local Model Load Fix (`LLAMA_ARG_LOAD_MODE=none`):**
   - `src/pilot/local/mod.rs` now passes `LLAMA_ARG_LOAD_MODE` (default `"none"`, configurable via `PILOT_LLAMA_LOAD_MODE` across `none | auto | mmap | mlock | mmap+mlock | dio`) when spawning `llama-server`.
   - Sequential buffered reads eliminate the APFS external-HDD random-fault `mmap` stall (`0.68 MB/s` / `>180s` cold boot timeout) in favor of deterministic sequential I/O (`114.2 MB/s`), while remaining backward-compatible with older `llama-server` binaries that ignore unknown environment variables.
   - `load_mode` is surfaced in `warm_supervisor_status_json()` (`/ui/local-models`) and `llama-warm.json`.

2. **Non-Blocking Single-Flight Async Warm Endpoint (`202 Accepted`) + Mid-Boot Cancellation + Strict Schema (`deny_unknown_fields`):**
   - `LocalModelsWarmReq` in `src/ui.rs` now enforces `#[serde(deny_unknown_fields)]` (same-origin unknown fields return `422 Unprocessable Entity`, while `ui::local_only` continues rejecting cross-origin requests with `403 Forbidden` before JSON extraction) and adds optional `wait: Option<bool>`.
   - Cold `POST /ui/local-models/warm` (`action: "warm"`, default `wait: false`) now validates model availability, deduplicates concurrent triggers via single-flight `"warming"` state, spawns background loading with `spawn_blocking` pair-integrity verification, and returns **`202 Accepted`** immediately (`<25 ms`) with `Cache-Control: no-store`.
   - Calling `POST /ui/local-models/warm` when already `"ready"` (or with `"wait": true`) returns **`200 OK`** (`warm_hit: true`, `boot_ms: 0`).
   - `WarmSupervisor` now uses a `tokio::sync::watch` cancellation epoch (`send_replace` + live receiver) so `POST /ui/privacy-wipe`, `action: "stop"`, or graceful server shutdown cancels any in-flight cold boot in `<50 ms`, awaits `child.kill()` + `child.wait()`, flushes KV slot state, and guarantees `0` resident `llama-server` processes.

3. **iOS `PhoneRunner` Stage 3 Speedups (`v0.95.3` / Build `6698`, `duo-sub4s`):**
   - Folds verified `phone/Hands/Runner/{Acts.swift,Gestures.swift}` plus `phone/project.yml` and `phone/PilotRemote.xcodeproj/project.pbxproj` (`v0.95.3 / Build 6698`).
   - Upgrades `find_element(auto_scroll)` to use off-screen AX `view.beyond` + `HandsPrivate.scrollToVisible` (`bring`) before bounded flick fallback, preserving `stopRequested()`, iOS 27 TCC permission fail-closed checks, `app_drifted`, and `scan()` masking.
   - Verified on iOS Simulator real-app stopwatch (`21/21 PASS`): Settings Arm B dropped from `5,344.9 ms` (`0.95.2`) to `4,412.2 ms` (`3.87x` faster than `0.95.0`, `1.71x` faster than Arm A); `find_element("Keyboard", auto_scroll=3)` improved `2.60x-3.46x` (`1,471.6 ms` -> `566.1 ms` avg, `425.3 ms` Run 1); `-6680` decodes dropped `24.2%` (`120 -> 91`).

## Verification (Pre-Release Gate)

- **Rust Private default (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,213 passed; 0 failed; 7 ignored` (`14.56 s`).
- **Rust Private `--all-features` (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,334 passed; 0 failed; 8 ignored` (`16.40 s`).
- **Rust Public default (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,134 passed; 0 failed; 5 ignored` (`13.17 s`).
- **Rust `phone/Hands/mac`:** `21 + 41 passed; 0 failed` (`0` warnings).
- **Companion Swift WMO (Private & Public):** `0` errors, `0` new warnings (`4` pre-existing warnings unchanged).
- **MCP Tool Surface & Dependencies:** `TOOL_COUNT = 25` unchanged (zero tool/parameter renames), `0` new Cargo dependencies.
- **Pre-Bump Local Metal 4 Warm Probe (`LLAMA_ARG_LOAD_MODE=none`):**
  - Cold boot succeeded reliably even under concurrent external HDD write load (`126,647 ms`) -> warm vision grounding averaged `210 ms` (`208 ms` Round 3 at `77.24 tok/s`, `26.95 ms` prompt, `603.1x` vs cold), `3/3` target bullseye, autonomous `idle_ttl=4s` teardown verified (`5,133 ms`), `0` resident `llama-server` after exit.
- **Pre-Bump HTTP Contract (`/ui/local-models/warm`):**
  - `4/4` cross-origin CSRF requests rejected with `403 Forbidden` (including cross-origin payload with unknown field).
  - Same-origin payload with unknown field rejected with `422 Unprocessable Entity`.
  - Same-origin `status` returned `200 OK` reporting `load_mode: "none"`.

## Explicitly Untested / Deferred

- Post-deploy live Mac mini async `202 Accepted` -> `"warming" -> "ready"` -> mid-boot `privacy-wipe` cancel -> real multi-app desktop race (Files + headless Chrome CDP + background SwiftUI OCR/AX + warm `:8089` vision grounding + popup curveball) and Track A-macOS (`macos_native`) + Track C proofs run immediately after signed install.
- Windows and Linux cross-platform release builds are verified by GitHub Actions Tri-OS workflows on tag `v0.93.0`.
- Physical iPhone `0.95.3` install/XCTest, Apple Watch runtime, offline fleet hosts, and official Linux VM `OSWorld-Verified` benchmarks remain untested in this local pre-release pass.

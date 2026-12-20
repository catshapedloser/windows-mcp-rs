# CircuitPaw Pilot / windows-mcp-rs v0.72.0 Release Status (Pre-Bump Candidate)

Status: Pre-bump candidate on branch `release/v0.72.0` (awaiting independent read-only review before bumping version to `0.72.0` / Build `6672` and tagging `v0.72.0`).

## Summary of Changes

1. **AF-13 -- 3D / Game-Dev Multi-Angle Viewport Orbit & Frame-Budget Telemetry Gate (`src/pilot/visual_qa.rs`, `src/pilot/artifact_assessor.rs`)**
   - Pure-std `#![forbid(unsafe_code)]` 7-pose 360-degree viewport orbit planner (`Blender` `middle_drag`, `Roblox Studio` `right_drag`, `Unity Editor` `alt_left_drag`) covering 4 cardinal yaws, 3/4 profile, pitch-up ceiling, and pitch-down grounding.
   - Quantitative frame-budget & `dt`-invariance telemetry verifier (`p50`/`p95`/`p99`, `p95 <= 5.0 ms`, `0` hitches `> 16.67 ms`, `dt` drift `<= 2.0%`, `>= 6` verified camera angles).
   - Wired directly into `artifact_assessor::assess_artifact_path` for `.json` frame-budget telemetry bundles (`--assess-artifact <telemetry.json>` and `TaskMachine::assess_with_artifact`) with zero new MCP tools.

2. **AF-15 -- Bounded Multi-Lane Execution Pool & Drop-In `Holo-Pilot-4B` Scorecard Auto-Discovery (`src/pilot/aside.rs`, `src/pilot/local/pick.rs`, `src/pilot/local/mod.rs`, `src/pilot/mod.rs`)**
   - Added `MemoryPressure` (live macOS `kern.memorystatus_vm_pressure_level`), `Lane`, `LanePool` (`<= 4` total lanes, at most 1 foreground lane, per-window lease isolation, automatic cap scaling to 2 under Warning and 1 under Critical pressure), and `global_lane_pool()` into `src/pilot/aside.rs`.
   - Upgraded both private and public `src/pilot/mod.rs` to bounded multi-lane background dispatch (`<= 3` side lanes + `1` foreground lane = `4` max, refusing side spawns cleanly under Critical memory pressure).
   - Upgraded `src/pilot/local/pick.rs` (and wired it into public `src/pilot/local/mod.rs`) to scan `<state_dir>/models`, `~/.lmstudio/models`, and `PILOT_LOCAL_MODELS`, auto-discovering custom `holo-pilot-4b` GGUFs strictly gated by a sibling `scorecard.json` (`harm == 0`, `frozen_37_pass >= 24`, `screenspot_2look_pct >= 75.0`, finite positive `total_gb`, RAM headroom `0.65`).

3. **UF-10 -- Live Efficiency, Model-Switch Reason & Lane HUD Meter (`src/pilot/efficiency.rs`, `src/pilot/codex.rs`, `src/pilot/mod.rs`, `companion/Payer.swift`, `companion/GoalTimeline.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/efficiency.rs` formatting a compact `<= 68`-char plain-English footer (`local free` savings, cloud KV cache hit %, escalation/reroute reason, active lane count) piggybacked onto existing `goal_progress` packets (zero extra wire chatter).
   - Wired live model-pick, provider-reroute, and token-usage updates from `src/pilot/codex.rs` into `global_efficiency()`.
   - Updated `companion/Payer.swift` (`Holo-Pilot-4B` spoken label + local-free sentence) and `companion/GoalTimeline.swift` (single-line Liquid Glass footer in `.pilotSky`/`.pilotSecondary`, hidden when empty, zero yellow/amber, zero `NSAlert` popups).

4. **Cycle 7 Review Polish (`src/pilot/routes.rs`)**
   - Updated `AppRouteGraph::suggest_for_utterance` so utterance lookup checks `start_sig`, exact and case-insensitive front-app opening edges (matching `habit::close()`), and `"start"` fallback, with regression test `suggest_for_utterance_matches_both_start_and_front_app_opening_edges`.

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1294 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`969 passed; 0 failed; 5 ignored`).
- **Swift Companion Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`)**:
  - Private and public Companion targets compiled cleanly (0 errors, 0 warnings in touched files, 0 amber/yellow, 0 `NSAlert`).
- **Live CLI & Isolated HTTP Smoke Checks (port 8198)**:
  - `--assess-artifact` healthy 7-angle JSON: exit `0`, `approved=true` (`8 samples, p50=3.40ms, p95=4.20ms, p99=4.20ms, hitches=0, dt_drift=0.41%, angles=7`).
  - `--assess-artifact` regressed 1-angle JSON: exit `2`, `approved=false` (`frame_budget_failed` on `p95=24.80ms`, `1 hitch`, `dt_drift=13.79%`, `1 angle` + recommended 7-pose `middle_drag` sweep).
  - Isolated HTTP `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`; `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); `0` stray debug servers.
- **Measured Optimized (`-O`) Benchmarks**:
  - `AF-13` 1000-frame budget assess (`black_box`, 500 runs): `5.38 us/run`.
  - `AF-15` `LanePool` admit+release (100,000 cycles): `92.1 ns/cycle`.
  - `UF-10` footer clamp: `62` chars local free / `52` chars cloud step-up (`<= 68` chars).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, zero new Cargo dependencies, all test filenames NTFS-safe.

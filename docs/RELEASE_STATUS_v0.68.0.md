# CircuitPaw Pilot / `windows-mcp-rs` v0.68.0 Release Status

Date: 2026-12-20
Release: `v0.68.0` (Build `6667`), merged to public `main` after independent review PASS (pre-bump SHAs private `7407cbc1`, public `2d58a406`)
Base: `1a1c794c` (`v0.67.0` on public `windows-mcp-rs` `main`) / `e4b16b67` (private `release/v0.67.0`, Build `6666`)

## Summary of Changes

1. **Cycle 3 Independent-Review Polish & Palette Fixes (4/4 Closed)**:
   - `src/pilot/local/mod.rs`: Added process-wide `OnceLock<reqwest::Client>` `web()` helper in public `local/mod.rs` (matching private) and reused it across `ready()`, `ask()`, and `ask_grounder()` instead of creating a new HTTP client per request.
   - `src/pilot/replay_trace.rs`: Hardened `ReplayTrace::load_jsonl` to strictly verify `header["kind"] == "trace_header"` and `header["step_count"] == steps.len()`. Added `rejects_tampered_header_kind_or_step_count_mismatch` regression test.
   - `src/agent.rs`: Surfaced and logged `AssessorVerdict::Blocked(reason)` in `run_batch_inner` (`auto_dag` completion path) instead of discarding it.
   - Private `src/pilot/rehearsal.rs`: Replaced amber `#F59E0B`/`#FDE68A` ghost rehearsal highlights with Pip Liquid Glass palette `#FFA7CC` (`pilotRose`) and `#FAFAFF` (`pilotText`) (zero yellow/amber).
2. **Goal Mode Persistent SQLite WAL Goal Engine & Crash-Resume Gauntlet (`src/pilot/goal_store.rs`, wired live into `src/pilot/mod.rs` and `src/main.rs`)**:
   - Implemented cross-platform (`#![forbid(unsafe_code)]`) persistent `GoalStore` backed by real SQLite WAL (`PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;`, mode `0600`) on macOS (`rusqlite`) and an fsync-backed atomic `0600` WAL store on Linux/Windows.
   - Integrates directly with `TaskMachine` (`create_goal_from_machine`, idempotent atomic `record_step_complete`, `set_status`, `resume_machine`, `list_active_goals`, `progress_packet`) and natural goal triggers (`detect_goal_trigger`: `"complete this goal"`, `"make this task a goal"`, `"run as a goal"`, `"track this as a goal"`, `"resume goal"`, `"goal status"`).
   - Wired `--goal-stress-worker` CLI verification hook into `src/main.rs` and passed a real OS `SIGKILL` (`kill -9`) 60-step crash-resume stress gauntlet (both mid-loop step 19 -> `19+41=60` AND exact step 30 -> `30+30=60`: `journal_mode=wal`, `db_mode=600`, `status=succeeded`, `60/60` unique side effects, `0` lost steps, `0` duplicate side effects).
3. **`AF-01` Typed Error Hints & Window-Wide Effect Witness (`src/tools.rs`, `src/mac/tools.rs`)**:
   - Added structured `FailureClass`, `FallbackChannel`, `TypedErrorHint`, and `classify_tool_error` in `src/tools.rs`, emitting compact `[ErrorHint: {...}]` metadata alongside `[Next best action: ...]` on tool errors with zero new MCP tool names.
   - Added `real_corpus_ten_of_ten_coverage_and_zero_unknown_false_positives` test proving `10/10` real failure-corpus coverage (up from `0/10` baseline) and `0/5` false positives on unknown errors.
   - Upgraded `src/mac/tools.rs` click verification to always capture an in-memory `WindowPicture` (`AlignedBgra`) and run a fast tiled `window_wide_delta_witness` (`diff_region_rgba`, `tile=32, stride=2`) before emitting `[FAILED: no_effect]`, catching off-button display changes (e.g., Calculator keypad and calendar clicks) while still rejecting tiny `<12 px` blinking-caret noise.
4. **`AF-06` Continuous Cubic Bezier & Tablet-Pressure Fine-Motor Stroke Engine (`src/pilot/stroke.rs`, `src/mac/ffi.rs`, `src/mac/input.rs`, `src/mac/tools.rs`, `src/tools.rs`)**:
   - Implemented cross-platform (`#![forbid(unsafe_code)]`) 120 Hz sub-pixel stroke planner supporting SVG `M/L/Q/C/Z` paths, minimum-jerk arc-length parameterization, continuous pressure profiles (`taper`, `flat`, `press_release`, numeric float, or object), tangent-aligned tilt, multi-stroke `strokes` batches (up to 64 strokes), and tight padded post-stroke ROI bounds.
   - Added verified macOS CoreGraphics FFI `CGEventSetDoubleValueField` + SDK-verified constants (`kCGMouseEventPressure=2`, `kCGMouseEventSubtype=7`, `kCGTabletEventPointPressure=19`, `kCGTabletEventTiltX=20`, `kCGTabletEventTiltY=21`, `kCGEventMouseSubtypeTabletPoint=1`) and `input::stroke_plan_interruptible` with per-sample `AbortFlag` checks and guaranteed `LEFT_UP` pen-lift on abort.
   - Exposed optional `curve`, `pressure`, `strokes`, and `see_roi` parameters on existing `Move` (zero new MCP tool names, exact `25`/`26` tool-surface parity preserved).
5. **`UF-01` Live Goal Timeline, "Why I Paused" Card & 1-Tap TimeScrub HUD Wiring (`companion/GoalTimeline.swift`, `companion/Presence.swift`, `companion/Controller.swift`, `companion/PhoneBridge.swift`, `src/pilot/mod.rs`)**:
   - Wired `goal_progress` wire packets (`step`, `total`, `elapsed_s`, `state`, `step_label`, `pause_reason`, up to 4 chronological proof receipts from `ActionJournal`/`GoalStore`/private `TimeScrubRing`, `privacy_redactions` from `PrivacyGuard::privacy_shield_ledger_json()`, and `can_undo`) plus `goal_status` and `undo_last` (`ActionJournal::rewind_last_native()`) commands in `src/pilot/mod.rs`.
   - Built non-activating Liquid Glass `GoalTimelinePanel` strictly in Pip's trans palette (`pilotSky`, `pilotRose`, `pilotViolet`, `pilotInk`, `pilotText`, `pilotSecondary`, zero yellow/amber, zero approval popups) with plain-English `"Paused: <reason>"` callout, subtle `"Shielded N"` privacy badge, 4-row proof list, 1-tap `Undo` + `Pause`/`Resume`, orb-menu toggle, and iPhone Duo mirroring in `PhoneBridge.swift`.

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.68.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (0 warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`1,258 passed; 0 failed; 8 ignored`**, 12.72s).
  - Swift Companion (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`): PASS (0 errors, 0 new warnings).
- Public `windows-mcp-rs` (`release/v0.68.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (0 warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`924 passed; 0 failed; 5 ignored`**, 11.66s).
  - Swift Companion compile check: PASS (0 errors, 0 new warnings).
- Live Mac mini Real OS `SIGKILL` Crash-Resume Gauntlet & Isolated HTTP Parity Check:
  - Step-30 `SIGKILL` (`kill -9`) SQLite WAL gauntlet (`--goal-stress-worker`): PASS (`journal_mode=wal`, `db_mode=600`, `worker1=30`, `kill -9`, `worker2` resumed `31..60`, `executed_now=30`, `db_completed=60/60`, `unique_side_effects=60/60`, `duplicates=0`, `status=succeeded`; an earlier mid-commit `SIGKILL` at step 19 also recovered `19+41=60/60` with `0` duplicates).
  - Isolated HTTP port `8198` (`PILOT_STATE_DIR`): PASS (`spoke_tools=25`, `29,241 B`, `Move` exposes `['curve', 'drag', 'duration', 'from_loc', 'label', 'loc', 'path', 'pressure', 'see_roi', 'strokes']`, `0` stray debug processes left running).
- Live Mac mini Hardware Benchmarks (`rustc --edition 2021 -O`):
  - `AF-01` `classify_tool_error` (`50,000` calls): **`124.9 ns/call`**, `10/10` real failure-corpus coverage, `0/5` unknown FPs.
  - `AF-01` 1080p tiled `window_wide_delta_witness` (`200` iterations): **`130.30 us/check`** (`0.13 ms`), `avg_dirty_tiles=4`.
  - `AF-06` 120 Hz cubic Bezier + tablet-pressure planning (`20,000` iterations): **`0.58 us/stroke`**, `43` samples, `526.6 px` arc length, `< 0.5 px` on-curve accuracy, tight `roi=[88, 151, 384, 167]`.
- Untested in this local pass:
  - Windows and Linux native compile/test for `goal_store` non-macOS fsync WAL backend and `AF-01`/`AF-06` cross-platform modules (verified by Tri-OS GitHub Actions on tag push).
  - Physical stylus/drawing-app live canvas capture with macOS CoreGraphics tablet pressure events (FFI constants verified against macOS SDK `CGEventTypes.h`, planner + sub-pixel accuracy verified in unit tests and `-O` benchmarks).
  - External GPU Holo4 LoRA-SFT final report (running independently; not counted toward this local code release gate).

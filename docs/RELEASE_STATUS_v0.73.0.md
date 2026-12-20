# CircuitPaw Pilot / windows-mcp-rs v0.73.0 Release Status (Pre-Bump Candidate)

Status: Pre-bump candidate on branch `release/v0.73.0` (awaiting independent read-only review before bumping version to `0.73.0` / Build `6673` and tagging `v0.73.0`).

## Summary of Changes

1. **AF-16 -- Async System-2 Shadow Backpatch Auditor (`src/pilot/backpatch.rs`, `src/pilot/moves.rs`, `src/pilot/codex.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` System-2 shadow auditing (`audit_ledger_before_commit` and `audit_ledger_before_commit_with_readback`) across both private and public repos.
   - Wired directly into `Moves` worker execution immediately before any `is_commit_line()` barrier (`Send`, `Submit`, `Pay`, `Delete`, `hold`, `key cmd+return`) using the settled request text (`moves.set_request_text(&text)`): catches English ASR teen/tens homophones (`13..19 <-> 30..90`), adjacent digit transpositions (`254 -> 245`), and 1-edit same-domain email slips (`pam@globex.com -> sam@globex.com`), executes surgical `in <win>` + `fill #<label> <fixed>` backpatches in order BEFORE the commit fires, emits a `goal_progress` note for `GoalTimeline`, and refuses ambiguous dual-number prompts (`0` false silent edits).

2. **AF-17 -- Adaptive Zero-Alloc 8x8 Tile-Hash Settle & Spinner-Mask Gate (`src/pilot/idle_gate.rs`, `src/mac/tools.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` stack-resident 64-tile settle gate (`AdaptiveIdleGate`, 4-frame per-tile cycle history, hardened 64-bit `changed_mask & !osc_mask` bitmask so non-cyclic 1-tile status toasts still wait for stasis while `<= 2` periodic blinking carets/spinners auto-mask without hanging) plus zero-alloc `hash_bgra_tiles_8x8`.
   - Wired live into `src/mac/tools.rs` `CLICK_SETTLE` loop and `ActionEffectVerifier::probe_delta` (`SHORTCUT_SETTLE`), cutting static UI settle waits from fixed `400-500 ms` sleeps down to `50-90 ms` while holding cleanly through real multi-tile redraws up to the ceiling (zero new MCP tools).

3. **UF-11 -- Clean-Mac One-Click Unified Ready Check & Auto-Repair (`src/pilot/ready_check.rs`, `src/pilot/local/mod.rs`, `src/main.rs`, `companion/SettingsShell.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/ready_check.rs` unifying live TCC probes (`probes.rs` including `DeadGrantReset` detection), all 9 installed MCP agent clients (`client_setup.rs` with `AutoFixable` 1-click `--fix` repair), local `Holo-Pilot-4B` / `Holo4` model discovery (`local/pick.rs`), and Fleet/iPhone status into `--ready-check` JSON CLI (exiting `0` for `GO`/`AUTO_FIX_AVAILABLE` and `2` for `ACTION_NEEDED`; zero secret leakage).
   - Added a compact trans-palette Liquid Glass Ready Check verdict pill (`Ready: GO` in `.pilotSky`, `Setup needed` in `.pilotRose`, `Checking...` in `.pilotViolet`) and 1-click check/fix button to the top-right header of `companion/SettingsShell.swift` (zero new windows, zero `NSAlert` popups, zero yellow/amber).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1301 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`977 passed; 0 failed; 5 ignored`).
- **Swift Companion Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`)**:
  - Private and public Companion targets compiled cleanly (0 errors, 0 warnings in touched files, 0 amber/yellow, 0 `NSAlert`).
- **Live CLI & Isolated HTTP Smoke Checks (port 8199)**:
  - Live `--ready-check`: exit `0`, verified live `accessibility: ready`, `screen_recording: ready`, real `otherCopy` MCP client detection across installed agent apps, 5/5 schema items valid.
  - Isolated HTTP `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`; `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); `0` stray debug servers.
- **Measured Optimized (`-O`) Benchmarks**:
  - `AF-16` Shadow Backpatch Audit (`black_box`, 50,000 audits): `0.39 us/audit`.
  - `AF-17` `AdaptiveIdleGate::observe` (`black_box`, 200,000 frames): `20.7 ns/frame` (`0` heap allocs).
  - `AF-17` `hash_bgra_tiles_8x8` 1280x720 BGRA (`black_box`, 5,000 frames): `4.76 us/frame`.
  - `AF-17` Settle latency delta: `before=500ms` vs `after=50ms` (`10.00x` static settle speedup; `75ms` blinking caret).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, zero new Cargo dependencies, all test filenames NTFS-safe.

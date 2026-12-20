# CircuitPaw Pilot / windows-mcp-rs v0.76.0 Release Status (Build 6676)

Status: Pre-bump candidate awaiting independent `@verifier [review]` (`v0.76.0`, Build `6676`).

## Summary of Changes

0. **Cycle 11 Review Wiring Closure (`src/pilot/local/aim.rs`, `src/pilot/local/translate.rs`, `src/pilot/local/translate_tests.rs`)**
   - Removed `#[allow(dead_code)]` on `aim::rerank_or_crop` and wired it live into `Translator::look_again` via `ground_candidates()`.
   - Unambiguous top-1 AX/OCR hits now snap directly and skip the slow 2nd VLM `2x`-crop `Screenshot` round trip, while mid-word substring traps (`"Add"` vs `"Address"`) and nearby identical twin buttons still fall through cleanly to `2x` zoom (verified by `unambiguous_ax_candidate_skips_second_crop_while_twins_still_zoom`).

1. **AF-21 -- Typed Effect Contracts & Dual-Witness `done` Gate (`src/pilot/effect_contract.rs`, `src/effect.rs`, `src/pilot/moves.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/effect_contract.rs` verifying `Click`, `Type`, `Key`, `OpenUrl`, `FileWrite`, and `ClipboardCopy` from independent semantic (AX/DOM/clipboard/file/URL) and `VisionRing` ROI witnesses.
   - Explicit semantic contradictions (`AX="15"` vs `"50"`, `DomUnchanged`, `"evil-github.com"` URL spoofs) always override noisy local pixel deltas; `SpinnerOnlyMasked` fails closed as `Unconfirmed`; `Cmd+C` clipboard seq and canvas click ROI deltas confirm cleanly.
   - Wired `assess_roi_visual_witness` + `verify_with_contract` into `src/effect.rs` and live fail-closed `evaluate_done_gate` into `src/pilot/moves.rs` (`said()` + `unfinished()`), rejecting false `done` claims when mutating moves are contradicted or unconfirmed without a passing explicit `expect`.

2. **AF-22 -- Deterministic Parameterized Routine Distiller & Zero-Token Slot-Bound Replay Bridge (`src/pilot/macro_miner.rs`, `src/pilot/routes.rs`, `src/pilot/replay_trace.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/macro_miner.rs` mining repeated verified workflows strictly from `Succeeded` runs with canonical `BTreeMap` tie-breaking (zero `HashMap` nondeterminism).
   - Enforced typed `SlotKind` (`Email`, `FilePath`, `UrlPath`, `Text`) validation checking raw inputs before trimming to block empty strings, ASCII control chars (including trailing `\n`), and POSIX/Windows `..` traversal; preserved sticky `requires_confirm_at` countdown barriers on `Committing` steps and single-failure `quarantine_on_drift()` fallback.
   - Wired live verified transition mining in `src/pilot/routes.rs` and added `ReplayTrace::from_zero_token_plan` in `src/pilot/replay_trace.rs` (`model_tokens_used == 0`, halting fail-closed on irreversible steps unless explicitly authorized).

3. **UF-15 -- 1-Click Local `Holo-Pilot-4B` Scorecard Switcher & Live Local/Cloud Savings Pill (`src/pilot/local_models.rs`, `src/pilot/local/pick.rs`, `src/pilot/efficiency.rs`, `src/main.rs`, `src/ui.rs`, `companion/Models.swift`)**
   - Added pure-std cross-platform `#![forbid(unsafe_code)]` `src/pilot/local_models.rs` scanning local GGUF + `scorecard.json` inventories with strict fail-closed promotion (`harm == 0`, `frozen_37 >= 24`, `ScreenSpot >= 75%`, `NaN`-safe RAM headroom), fail-closed pin fallback, `<= 64`-char cards, and a `<= 68`-char live local/cloud savings pill.
   - Hardened `src/pilot/local/pick.rs` with `NaN`-safe RAM checks and `PILOT_LOCAL_MODEL` pin support, added turn savings counters in `src/pilot/efficiency.rs`, exposed `--local-models` CLI and `check_ui_auth`-guarded `GET /ui/local-models`, and wired the switcher + savings pill into `companion/Models.swift` ("This Mac") using strictly Pip's Liquid Glass palette (zero yellow/amber/orange, zero `NSAlert`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1319 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`995 passed; 0 failed; 5 ignored`).
- **Swift Companion Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`)**:
  - Private and public Companion WMO targets compiled cleanly (0 errors, 0 new warnings).
- **Live CLI & Isolated HTTP Smoke Checks (port 8195)**:
  - Live `--local-models`: valid JSON (`savings_pill="Local | Ready for free local runs"` `<= 68` chars).
  - Isolated HTTP `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`; unauthenticated remote `GET /ui/local-models` (`X-Forwarded-For`): `HTTP 403`; authenticated loopback `GET /ui/local-models`: `HTTP 200`; `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); `STRAY_DEBUG_SERVERS=NONE`.
- **Measured Optimized (`-O`) Benchmarks (`black_box`, 50,000 iterations each)**:
  - `AF-21` effect contract check: `0.017 us/check` (3/3 PASS).
  - `AF-22` zero-token macro instantiate: `0.30 us/run` (2/2 PASS).
  - `UF-15` local scorecard switcher: `1.04 us/build` (2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, zero new Cargo dependencies, all test filenames NTFS-safe.

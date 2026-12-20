# CircuitPaw Pilot / `windows-mcp-rs` v0.66.0 Release Status

Date: 2026-12-19
Release: `v0.66.0` (Build `6665`), merged to public `main` after independent review PASS (pre-bump SHAs private `14678f35`, public `0f744445`)
Base: `cbf5d108` (`v0.65.0` on public `windows-mcp-rs` `main`) / `aebe2389` (private `release/v0.65.0`, Build `6664`)

## Summary of Changes

1. **P0 macOS TCC Signing Authority Preservation (`dist/install-mac.sh`, `scripts/test-install-mac-signing.sh`)**:
   - Fixed a live auto-update bug where `sign_binary()` preferred an `Apple Development` cert in the login keychain ahead of an existing `mac-mcp-rs local code signing` binary/keychain, breaking macOS Accessibility TCC continuity across upgrades.
   - `sign_binary()` now inspects `existing_authority()` first and preserves the installed binary's authority (preferring `~/.mac-mcp/signing/mcp-signing.keychain-db` whenever present, falling back cleanly only if unavailable, and preserving `chmod 755` on self-update).
   - Verified with reproducible 7-case automated harness (`scripts/test-install-mac-signing.sh`: authority preservation over Apple Dev, existing Apple Dev preservation, existing local keychain preference, explicit `MAC_MCP_PREFER_APPLE_DEV=1`, fallback to Apple Dev, ad-hoc fallback, plus 6/6 SemVer `ver_ge()` checks).
2. **P0 Coalesced `tool_call_id` Chronological Ordering & Honest Failure Reporting (`src/pilot/local/translate.rs`, `src/pilot/local/translate_tests.rs`)**:
   - Deferred absorbed `tool_call_id` replies until strictly AFTER the primary step completes (`["c1", "c2", "c3"]` order instead of `["c2", "c1", "c3"]`).
   - Emits `"Merged into previous step."` only when the primary step succeeds, and `"Skipped because previous step failed."` on both engine RPC errors and argument-validation errors.
3. **NOCA #1 Deterministic Task State Machine, DAG Validator, and Assessor Gate (`src/pilot/task_state.rs`, wired live into `src/pilot/task_outcome.rs` and `src/pilot/codex.rs`)**:
   - Added `TaskStatus` (`Planning`, `Running`, `AwaitingInput`, `Interrupted`, `Succeeded`, `Failed`, `Stopped`), strict state transition guards, Kahn topological DAG plan validation (`validate_plan_dag`, rejecting duplicate IDs, missing dependencies, self-loops, and cycles), and `TaskMachine::assess_and_complete()`.
   - Wired `Outcome::assess_completion()` directly into `codex.rs` turn completion so `Succeeded` is blocked without deterministic tool receipt evidence.
4. **NOCA #2 KV-Safe 5-Section Structured Compaction (`src/pilot/local/kv_compact.rs`, wired live into `src/pilot/local/translate.rs` and `src/pilot/local/mod.rs`)**:
   - Replaced per-step in-place prefix mutations (`keep_newest_picture`, `make_room`) with append-only KV-prefix preservation under both text (`32,000` bytes) and screenshot (`20 MB`) budgets.
   - When a budget trips, losslessly archives middle raw exchanges to a `0600` JSONL file first (in `config_dir()/compaction-archive`), preserves the original user task and latest complete (`assistant.tool_calls` + matching `role="tool"` + trailing screenshot/steer) tail intact, validates `tool_pairs_valid`, and inserts a deterministic 5-section handoff (`Goal`, `Completed`, `CurrentState`, `OpenRisks`, `NextStep`).
   - Measured on realistic 3-wave 12-turn Screenshot + 3x AX action trajectory (`512` tok/img, `640` tok/AX): cached KV prefix `30,086 -> 40,044` tokens, recomputed tokens `11,206 -> 7,332` (**`34.6%` recompute cut**).
5. **Live Multimodal Delta Wiring & Universal Capability-Typed Routing (`src/pilot/region_diff.rs`, `src/vision_ring.rs`, `src/pilot/mod.rs`, `src/pilot/picker.rs`, private `src/pilot/local/senses.rs`)**:
   - Added `TiledDeltaGate` + `DeltaEvent` (3-byte RGB and 4-byte RGBA/BGRA) to `src/pilot/region_diff.rs`, added `VisionRing` ROI helpers (`verify_click_roi_against_latest`, `verify_latest_click_roi`, ready for Cycle 3 live click-loop wiring), and upgraded private `senses.rs` (`MAX_FRAMES` 6 -> 16 adaptive delta keyframes, `PILOT_SCRATCH_DIR`/`TMPDIR`/state scratch routing off internal `/tmp`, and `Watch::push_delta_frame`).
   - Measured on Mac mini (`-O`):
     - `TiledDeltaGate` 1080p 30-frame BGRA live stream: **`5.375 ms` total (`0.179 ms/frame`)**, `10/30` frames emitted, vision tokens **`30,720 -> 1,600` (`94.8%` saved)**.
     - `verify_click_with_fallback` 1080p: median `51.4 us` full -> **`0.5 us` ROI hit (`102.8x` faster)**, `52.1 us` off-ROI toast fallback.
     - `verify_click_with_fallback` 4K: median `247.6 us` full -> **`0.9 us` ROI hit (`283.0x` faster)**, `250.1 us` off-ROI toast fallback.
   - Wired `picker::control_with_catalog(raw, &self.preference, &self.catalog)` live in `src/pilot/mod.rs` (eliminating prefix lock-in at spoken switch sites) and added provider-neutral capability routing helpers (`RouteKind::{Chat, ParserGrounding, LiveStream}`, `ModelCapabilities`, `route_for`) plus NOCA #3 credential-isolated `RouteEndpoint` (rejecting raw secrets in env-var slots and hiding credentials from agent-facing JSON; ready for Cycle 3 live multi-route dispatch).
6. **NOCA #5 OS-Managed Lifecycle Lock (`src/lifecycle_lock.rs`, wired live into `src/main.rs`)**:
   - Kernel-enforced `flock(LOCK_EX | LOCK_NB)` on Unix (`<config_dir>/server-<port>.lock`, `0600`) and Win32 `CreateMutexW` named mutex (`Local\WindowsMcpRs_<hash>`) on Windows, auto-released by the OS kernel on exit or crash.
   - Verified live on Mac mini isolated port `8198`: first server holds `0600` lock (`pid`, `version`, `port`), second server on the same dir+port exits immediately with code `3` (`lifecycle lock busy`), and post-stop restart reacquires cleanly.

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.66.0`): `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`) PASS (0 warnings); Cycle 2 focused suite PASS (`67 passed; 0 failed; 1 ignored`, 0.59s); FULL `RUST_TEST_THREADS=1 cargo test` PASS (**`1,242 passed; 0 failed; 8 ignored`**, 14.41s).
- Public `windows-mcp-rs` (`release/v0.66.0`): `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`) PASS (0 warnings); Cycle 2 focused suite PASS (`59 passed; 0 failed; 0 ignored`, 0.55s); FULL `RUST_TEST_THREADS=1 cargo test` PASS (**`908 passed; 0 failed; 5 ignored`**, 12.27s).
- `scripts/test-install-mac-signing.sh` on both repos: PASS (`7/7` signing authority + SemVer cases, `bash -n` PASS).
- Live isolated HTTP parity + OS `flock` contention check (port `8198`): PASS (`25` exact frozen spoke tools, `28,692 B` full tools payload, duplicate server blocked exit `3`, post-stop reacquire PASS).
- Untested in this local pass: Windows Win32 `CreateMutexW` native compile/test and Linux `flock` native compile/test (verified by Tri-OS GitHub Actions on tag push), plus external GPU Holo4 LoRA-SFT evaluation (tracked independently and folded in when completed).

# CircuitPaw Pilot / `windows-mcp-rs` v0.67.0 Release Status

Date: 2026-12-19
Release: `v0.67.0` (Build `6666`), merged to public `main` after independent review PASS (pre-bump SHAs private `f3217aa9`, public `175c7350`)
Base: `f45f0dc0` (`v0.66.0` on public `windows-mcp-rs` `main`) / `c810c178` (private `release/v0.66.0`, Build `6665`)

## Summary of Changes

1. **Cycle 2 Independent-Review Hardening (4/4 Closed)**:
   - **Fail-Closed macOS TCC Signing (`dist/install-mac.sh`, `scripts/test-install-mac-signing.sh`)**: `sign_binary()` now fails closed (returns exit code `1` and aborts install/`--update` without replacing `$BIN`) if the existing installed binary uses `mac-mcp-rs local code signing` or an existing Apple Development authority and that authority's `codesign` step fails transiently, unless `MAC_MCP_ALLOW_TCC_SWITCH=1` is explicitly set. Verified `8/8` cases PASS (`preserve_local_over_apple_dev`, `preserve_existing_apple_dev`, `prefer_existing_local_kc`, `explicit_prefer_apple_dev`, `fail_closed_local_kc_error`, `explicit_override_local_to_apple_dev`, `fallback_adhoc`, plus `6/6` `ver_ge` SemVer assertions).
   - **Zero Phantom Compaction Archive Records (`src/pilot/local/kv_compact.rs`)**: Moved `tool_pairs_valid(&rebuilt)` validation strictly BEFORE `archive_middle_jsonl(...)` so rejected compactions never write phantom or duplicate JSONL archive lines. Added `rejected_compaction_writes_zero_phantom_archive_records` regression test.
   - **Bind-First Ephemeral Port Lock (`src/main.rs`, `src/lifecycle_lock.rs`)**: When `port == 0`, `TcpListener::bind` runs first, logs the real OS-assigned `bound_addr`, and acquires `LifecycleLock::try_acquire(&dir, bound_addr.port())` so concurrent ephemeral servers never collide on `server-0.lock`. Added `ephemeral_ports_bound_in_same_dir_do_not_collide` unit test and proved live with two concurrent `--port 0` servers.
   - **Live Wiring of Cycle 2 Libraries (Removed Dead-Code Allowances)**:
     - `src/vision_ring.rs` + `src/effect.rs`: Removed `#[allow(dead_code)]` from `VisionRing::{verify_click_roi_against_latest, verify_latest_click_roi}` and wired both live into `effect::Baseline::verify_within` (preserving target-rect gating while surfacing off-ROI change diagnostics on timeout).
     - `src/pilot/picker.rs` + `src/pilot/mod.rs`: Removed `#[allow(dead_code)]` from `RouteKind`, `ModelCapabilities`, `capabilities_of`, `route_for`, and `RouteEndpoint`; added `picker::route_snapshot(&self.catalog)` and wired it live into the `"preference"` UI packet.
     - `src/pilot/task_state.rs` + `src/agent.rs`: Removed `#![allow(dead_code)]` from `task_state.rs` and wired `TaskMachine::running()`, `set_plan()` (live Kahn DAG validation), `complete_step()`, `transition()`, and `assess_and_complete()` live into `agent.rs` `execute_batch` (`auto_dag` path).
2. **Branch-Ahead Guarded Act Blocks (`src/pilot/moves.rs`, `src/pilot/operator.rs`)**:
   - Added `Guard::{Shown(String), Gone(String), Element(String)}` and `Step::{When(Guard), Else, End}` with a `BranchFrame` stack inside `Moves::new` (cleared on epoch change).
   - Unmatched branches skip every nested step (including `hold` and destructive actions) with zero side effects; stray `else` or `end` directives fail cleanly.
   - Live `Step::When` evaluates `#ID` targets via `resolve_target_ref_rect_in` and `Shown`/`Gone` labels via `live_view::control_named`, collapsing multi-turn modal/state branch checks into a single turn with zero new MCP tool names.
   - Added `branch_ahead_when_else_end_guards_skip_inactive_irreversible_steps` test and documented the syntax in `operator.rs`.
3. **Full-Duplex Live Multimodal Streaming Adapter (`src/pilot/live_stream.rs`, wired into `src/pilot/mod.rs`)**:
   - Cross-platform (`#![forbid(unsafe_code)]`, self-contained `LiveEndpoint` with env-var secret-name validation) provider blueprints for `GeminiLive`, `OpenAiRealtime`, and `LocalHolo4`, wired live into the `"preference"` UI packet (`live_stream`).
   - Implements `FullDuplexSession` with VAD start/end hooks, adaptive endpointing via `eagerness::wait_ms`, mid-sentence barge-in (`CancelInFlight`), strict `gate_action(irreversible)` hold (`HoldUntilSettled`) until utterance settlement, and `TiledDeltaGate` video frame ingestion (`StreamMetrics::token_savings_pct()`).
   - Added 3 unit tests covering provider blueprints, barge-in + irreversible gating, and >90% vision token reduction on idle+toast video streams.
4. **NOCA #4 Optional External Grounding Side-Route (`src/pilot/local/aim.rs`, wired live into `src/pilot/local/translate.rs` and `src/pilot/local/mod.rs`)**:
   - Strictly OFF by default (`0` overhead when `PILOT_GROUNDER_URL` is unset).
   - When `PILOT_GROUNDER_URL` is configured, `translate.rs::cropped` emits `Out::Grounder` with an Omniparser-compatible `{"image": "<base64>", "target": "..."}` payload; `local/mod.rs` POSTs with a 5s timeout and falls back automatically to local `llama-server` on network/status/parse error; successful side-grounder replies refine click coordinates via `aim::parse_grounder_reply` with `0` model token spend.
   - Added `optional_grounder_side_route_formats_omniparser_payload_and_parses_boxes` and `grounder_side_route_reply_refines_click_with_zero_model_token_spend` tests.
5. **NOCA #5 Part 2 Deterministic Replay Trace & Model-Free Lite Runner (`src/pilot/replay_trace.rs`, wired live into `src/main.rs`)**:
   - Exports verified `TaskStatus::Succeeded` `TaskMachine` receipts to `0600` JSONL replay traces (`ReplayTrace::from_verified_machine`, refusing non-succeeded machines or missing receipts) and replays them at `0` LLM tokens (`LiteReplayRunner::replay`), halting fail-closed before any `irreversible == true` step unless explicitly approved.
   - Wired cross-platform `--verify-replay-trace <trace.jsonl>` CLI verification flag into `src/main.rs`.

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.67.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (0 warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`1,250 passed; 0 failed; 8 ignored`**, 12.57s) + new `grounder_side_route_reply_refines_click_with_zero_model_token_spend` PASS (`1,251` total passing tests).
  - `scripts/test-install-mac-signing.sh`: PASS (`8/8` cases).
- Public `windows-mcp-rs` (`release/v0.67.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (0 warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`916 passed; 0 failed; 5 ignored`**, 11.66s) + new `grounder_side_route_reply_refines_click_with_zero_model_token_spend` PASS (`917` total passing tests).
  - `RUSTFLAGS="-D warnings" cargo test --release` (17 focused Cycle 3 tests): PASS (`17 passed; 0 failed`, 0.02s).
  - `scripts/test-install-mac-signing.sh`: PASS (`8/8` cases).
- Live Mac mini Isolated Binary Smoke Checks (debug binary, isolated `PILOT_STATE_DIR`):
  - `--verify-replay-trace`: PASS (`total_steps=3`, `safe_steps_replayed=2`, `model_tokens_used=0`, fail-closed halt at `seq=2` irreversible step).
  - Isolated HTTP port `8198`: `/health == ok`, `server-8198.lock` mode `0600` (`34 B`), exact `25` spoke tools (zero MCP surface drift), duplicate server start blocked with exit code `3` (`lifecycle lock busy`).
  - Dual concurrent ephemeral `--port 0`: BOTH bound distinct real ports (`56165`, `56166`), both `/health == ok`, distinct `0600` lock files (`server-56165.lock`, `server-56166.lock`), zero `server-0.lock` collision.
- Live Mac mini Hardware Benchmarks (`rustc --edition 2021 -O` against Cycle 3 source modules):
  - `TiledDeltaGate` 1080p 30-frame RGBA live stream: **`8.244 ms` total (`274.8 us/frame`)**, `5/30` frames emitted (`25` idle skipped), vision tokens **`30,720 -> 1,280` (`95.8%` cut)**.
  - `diff_region_rgba` 1080p click-ROI vs full-frame (`200` iterations): **`0.12 us` ROI vs `53.86 us` full-frame (`451.9x` faster)**, `200/200` hits.
  - Adaptive endpointing wait budgets (`eagerness::wait_ms`): High `900 ms` (punct) / `1500 ms` (incomplete), Medium `1300 ms` / `2000 ms`, Low trailing `8000 ms`.
- Untested in this local pass:
  - Windows Win32 `CreateMutexW` native compile/test and Linux `flock` native compile/test (verified by Tri-OS GitHub Actions on tag push).
  - External GPU Holo4 LoRA-SFT evaluation (running independently; not counted toward this local code release gate).
  - Live remote WebSocket connections to Gemini Live / OpenAI Realtime APIs (session state machine, payload builders, and barge-in/gating logic verified locally; external network transport awaits live API integration).

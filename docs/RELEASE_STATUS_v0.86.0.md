# Release Status: v0.86.0 (Build 6686)

Date: 2026-12-20
Scope: Cycle 22 release merging verified iPhone Duo Parity Cycles 7-10, closing Cycle 21 IPv6 SSRF polish, and shipping Cycle 22 RFCs (`UF-25`, `AF-40`, `AF-41`). Zero new MCP tool names (`TOOL_COUNT == 25`), zero new Cargo dependencies, pure ASCII.

## Delivered Changes

### 1. Verified iPhone Duo Parity Cycles 7-10 Integration (`companion/`, `phone/`)
- Merged verified iPhone Duo Cycles 7, 8, 9, and 10 cleanly into both Private and Public trees:
  - Shared/Companion/iPhone/Dynamic Island/Watch parity for `UF-25` (Goal Recipe cards), `UF-26` (Session Continuity card), `UF-27` (Fleet Node Switching), `AF-30` (Live Partial Target Binding), Speedometer/Voice telemetry, and `AF-43` (Gaming-Safe Peer Shield badge strictly in `pilotSky`, zero amber/yellow/orange, zero modal alerts).
  - `PilotHands` desktop parity (`phone/Hands/Runner/` + `phone/Hands/mac/`): `drag`, `swipe`, `read_value`, `home`, `edge_back`, `open_app`, `form_fill` (1..=12 fields with readback + fail-closed `secure_field_blocked`), and `screen_delta` (47-81% byte savings with secure value masking and clean `full` fallback), preserving `TOOL_COUNT == 1`.

### 2. Cycle 21 IPv6 SSRF Polish (`src/pilot/duo_handoff.rs`)
- Hardened `is_valid_http_url` with full `std::net::Ipv6Addr` parsing for bracketed IPv6 literals, blocking expanded IPv6 loopback (`[0:0:0:0:0:0:0:1]`), unspecified (`[::]`), link-local (`fe80::/10`), ULA (`fc00::/7`), hex/dotted IPv4-mapped loopback & link-local (`[::ffff:a9fe:a9fe]`, `[::ffff:169.254.169.254]`, `[0:0:0:0:0:ffff:7f00:1]`), and deprecated IPv4-compatible IPv6 addresses.
- Added regression unit tests and live `/ui/phone-handoff` smoke verification.

### 3. `UF-25`: One-Tap Goal Recipe Pinning & Local Schedule Cards
- Added `#![forbid(unsafe_code)]` `src/pilot/goal_recipes.rs` bridging `AF-22` (`src/pilot/macro_miner.rs::DistilledMacro`) and `crate::scheduler` (`ScheduledJob`) with exact wire parity to `phone/Shared/RemoteQuickControl.swift::GoalRecipeGuard`:
  - Up to 16 named 1-tap cards (`pilotSky` for safe/scheduled, `pilotViolet` for committing/countdown), typed slot validation (`text`, `email`, `file_path`, `url_path`) blocking control chars, path traversal (`..`, `%2e%2e`, `%2f`, `%5c`, `~`, absolute/drive paths), and unsafe URL schemes.
  - Hard safety wall enforced on pin, schedule update, and disk decode: committing recipes (`requires_confirm_at.is_some()`) allow 1-tap interactive launch with mandatory countdown (`<= 512 B` pure-ASCII ActivityKit mirror JSON) and are fail-closed blocked from unattended recurring scheduling.
  - Quarantine propagation from `macro_miner` (`quarantine_macros_for_app` & `resolve_drifted_macro_step`) immediately quarantines affected recipes and removes their `recipe-<id>` scheduler jobs.
  - Atomic `0600` persistence (`create_new(true)` + `sync_all` + rename, symlink-refused) to `<config_dir>/goal-recipes.json`, remaining strictly RAM-only while `zero_retention` is enabled.
- Wired into:
  - Loopback `GET`/`POST /ui/goal-recipes` (`ui::local_only` + `check_ui_auth` + `#[serde(deny_unknown_fields)]` + `Cache-Control: no-store`) and `GET /ui/diagnostics` (`goal_recipes`).
  - `src/pilot/mod.rs` (`pinned_recipes` on `goal_progress` + `launch_recipe` wire verb).
  - `companion/GoalTimeline.swift` and `companion/Controller.swift`: idle `Pins (N)` drawer with 1-tap `Run (0 tok)` / `Confirm Run` controls in strict Pip trans palette (0 yellow/amber/orange, 0 modal alerts).
- `-O` `black_box` microbenchmark: `0.387 us/launch` (`20,000` iters).

### 4. `AF-40`: Deterministic Multi-Step `Batch` Pre-Flight Validator
- Added `#![forbid(unsafe_code)]` `src/pilot/batch_preflight.rs` wired directly at `run_batch_inner` entry in `src/agent.rs` BEFORE step 1 runs:
  - Enforces `1..=128` step cap, duplicate step ID detection, frozen non-`Batch` 25-tool allowlist (blocking unknown and recursive `Batch`), O(V+E) Kahn topological cycle and dangling dependency checks (supporting both string IDs and zero-based indices), `on_error="continue"` with dependencies block, offline peer `computer` check against live Hub state, `background=true` missing-target guard, and unguarded parallel committing step guard (`confirm_barrier` + `depends_on` required).
  - Exposes counters in `GET /ui/diagnostics` (`batch_preflight`).
- `-O` `black_box` microbenchmark (32 steps): `2.431 us/batch` (`10,000` iters).

### 5. `AF-41`: Continuous Live Audio+Screen Session Rolling Compactor
- Added `#![forbid(unsafe_code)]` `src/pilot/live_compactor.rs` keeping long Gemini Live / OpenAI Realtime / Local Holo4 sessions strictly inside prompt token budgets:
  - Append-only Zone 1 verified digests keep `Zone 0 + S1..S(k-1)` 100% byte-identical across compactions for KV-cache reuse; hard privacy wall drops `privacy_blanked` turns before Zone 2 or Zone 1; bounded 2-hour epoch rebases preserve pinned user constraints (`<= 8`) and sync `kv_epoch` resets to `src/pilot/local/slot_pin.rs::advance_global_kv_epoch`.
- Wired into `src/pilot/live_stream.rs` (`FullDuplexSession::ingest_live_turn`, `render_live_context`, `panic_wipe_context`), `src/pilot/local/slot_pin.rs` (`kv_epoch` + `advance_kv_epoch`), `src/pilot/privacy_shield.rs` (`execute_panic_scrub` -> `live_compactor_entries_wiped` + `kv_epoch` bump on `POST /ui/privacy-wipe`), and `GET /ui/diagnostics` (`live_compactor`).
- `-O` `black_box` microbenchmark: `1.447 us/turn` (`10,000` turns).

## Verification Summary
- Private Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1390 passed; 0 failed; 8 ignored` (`12.42s`, 0 warnings).
- Public Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1065 passed; 0 failed; 5 ignored` (`11.58s`, 0 warnings).
- `phone/Hands/mac` Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`): `52 passed; 0 failed` (`21 + 31`, `TOOL_COUNT == 1`, 0 warnings) on both Private and Public.
- Swift Companion WMO (`arm64-apple-macos26.0`, `-O`): PASS on both Private and Public (0 new warnings).
- Swift Offline Checks (`RemoteQuickControlChecks`, `FrameKeyChecks` `4.5 ms`, `TaskStageChecks` `3017`, `SpeechSequenceChecks`): ALL PASS on both repos.
- Isolated port-8196 live HTTP + CLI + `--stdio` smoke:
  - `GET /ui/diagnostics`: `200`, `Cache-Control: no-store`, `goal_recipes`/`batch_preflight`/`live_compactor` present, `kv_epoch=1`, `allowed_sub_tools=25`.
  - `GET`/`POST /ui/goal-recipes`: `200` `no-store`, cross-origin `403`, unknown field `422`, committing auto-schedule blocked, zero-retention RAM-only default verified, `0o600` disk persistence + `schedules.json` bridge + macro quarantine removal verified, launch mirror JSON `96 B` (`<= 512 B`, `"countdown":true`).
  - `POST /ui/phone-handoff`: `[0:0:0:0:0:0:0:1]` and `[::ffff:a9fe:a9fe]` blocked fail-closed.
  - `POST /ui/privacy-wipe`: `live_compactor_entries_wiped` reported and both `live_compactor.kv_epoch` and `local_kv_slots.kv_epoch` advanced cleanly to `2`.
  - `--verify-bg-ax`: `ok=true`, `window_cache_invariants=true`; `--local-models`: `verified_sha256`, `selectable=true`, `hits=1`; `--stdio` matrix: `antigravity`/`other` = `25/0/0/0`, `claude-code`/`Claude Desktop` = `25/0/6/2`.
- Public hygiene scan: 0 hits across all 12 patterns (`non_ascii=0`, `em_en_dash=0`, `leaks=0`, `bad_color=0`, `ns_alert=0`, `conflict_marker=0`), `TOOL_COUNT == 25`, 0 Cargo dependency changes.

## Honest Limits
- Remote Windows and MacBook spokes are probed read-only at deploy time without touching any foreground UI.
- Physical iPhone Duo live install awaits the device returning reachable/unlocked; Build `6686` packages the verified signed `PhoneRunner` staged for `0.86.0 (6686)`.

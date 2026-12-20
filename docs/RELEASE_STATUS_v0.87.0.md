# Release Status: v0.87.0 (Build 6687)

Date: 2026-12-20
Scope: Cycle 23 release merging verified iPhone Duo Parity Cycles 11-12, closing Cycle 22 mirror-JSON polish, and shipping Cycle 23 RFCs (`UF-26`, `AF-42`, `AF-43`). Zero new MCP tool names (`TOOL_COUNT == 25`), zero new Cargo dependencies, pure ASCII.

## Delivered Changes

### 1. Verified iPhone Duo Parity Cycles 11-12 Integration (`companion/`, `phone/`)
- Merged verified iPhone Duo Cycles 11 and 12 cleanly into both Private and Public trees:
  - Shared/Companion/iPhone/Dynamic Island/Watch parity for `UF-29` (Interactive Goal Digest & One-Tap Follow-Up Actions) and `UF-30` (Visual Change Diff & Undo-Before-Accept Cards), strictly in the Pip trans Liquid Glass palette (`pilotSky`/`pilotViolet`/`pilotRose`, zero amber/yellow/orange, zero modal alerts).
  - `PilotHands` desktop parity (`phone/Hands/Runner/` + `phone/Hands/mac/`): `crop_png`, `collect_list`, `clipboard_get`, `clipboard_set`, and `press_keys` with clean security and readback invariants, preserving `TOOL_COUNT == 1`.

### 2. Cycle 22 Mirror-JSON Polish (`src/pilot/goal_recipes.rs`)
- Replaced `debug_assert!(mirror_json.len() <= MAX_MIRROR_JSON_BYTES)` with a fail-closed runtime guard (`PinError::MirrorJsonTooLarge { bytes, max }`) inside `build_mirror_json` before mutating `run_count`, with dedicated regression coverage.

### 3. `UF-26`: Session Continuity Card & Seamless Device Handoff
- Added `#![forbid(unsafe_code)]` `src/pilot/session_continuity.rs` matching `phone/Shared/RemoteQuickControl.swift` (`RemoteSessionContinuity` / `SessionContinuityBroker`) field-for-field:
  - Monotonic `lease_epoch` dual-execution lock rejecting stale or mismatched split-brain ACKs; offline-target precheck before pausing current execution; deterministic `5_000 ms` atomic timeout rollback returning ownership to the previous node and rejecting late ACKs.
  - Cross-OS native step flagging (`steps_needing_reground`), committing-step palette gating (`pilotViolet` when pending committing steps exist, else `pilotSky`), and full IPv4/IPv6 SSRF, tailnet, local path, and secret redaction bounded to `<= 4_096 B`.
- Wired into:
  - Loopback `GET`/`POST /ui/session-continuity` (`ui::local_only`, `check_ui_auth`, `#[serde(deny_unknown_fields)]`, `Cache-Control: no-store`) and `GET /ui/diagnostics` (`session_continuity`).
  - `src/pilot/mod.rs` (`session_continuity` payload + `handoff_session` wire verb).
  - `companion/GoalTimeline.swift` and `companion/Controller.swift`: `Continue` card action, `applyContinuityPacket`, and `onHandoffSession` live socket dispatch in strict Pip trans palette.
- `-O` `black_box` microbenchmark: `2.461 us/handoff`.

### 4. `AF-42`: Local GBNF Action Grammar & 4-Frame Lossless AX Delta
- Added `#![forbid(unsafe_code)]` `src/pilot/local/gbnf_ax_delta.rs` (wired as `local_gbnf_ax_delta` in `src/pilot/mod.rs`):
  - Strict structured-only GBNF grammar selector (`PILOT_INTERACT_GBNF` covering the frozen 25-tool surface, `PILOT_ANNOTATIONS_GBNF`, and `None` for `FreeFormChat`), plus defense-in-depth `validate_structured_reply`.
  - 4-frame cyclic lossless AX delta codec (`BASE_WINDOW=4`, `RING_CAPACITY=5`) bridged cleanly with `ax_compact::compact_ax_outline`.
- Wired into:
  - `src/pilot/local/slot_pin.rs` (`attach_gbnf_grammar_for_slot_request`) and `src/pilot/local/mod.rs` (`ask()` strips internal `pilot_turn_mode`, attaches GBNF strictly on structured turns, and validates structured replies).
  - `src/pilot/privacy_shield.rs` (`execute_panic_scrub` -> `ax_delta_frames_wiped`) and `GET /ui/diagnostics` (`local_gbnf_ax_delta`).
- `-O` `black_box` microbenchmark (60 nodes): `6.362 us/frame`.

### 5. `AF-43`: Gaming-Safe Windows Fullscreen-Game Guard
- Added `#![forbid(unsafe_code)]` `src/pilot/game_shield.rs`:
  - Win32 notification-state (`D3D` / busy / presentation) and borderless-fullscreen known game executable/class detection with `3_000 ms` exit hysteresis (no browser or editor false triggers).
  - Blocks foreground UI/mouse/keyboard/window tools while keeping silent background tools and strict `background=true` UI actions allowed; emits exact `RemoteGameShieldStatus` wire JSON (`pilotSky`).
- Wired into:
  - `src/pilot/focus_shield.rs` (`evaluate_with_game_shield` inside `evaluate_global_focus_shield`) and `src/tools.rs` (`check_live_tool_dispatch` foreground fence inside `execute_tool`).
  - `src/pilot/mod.rs` (`game_shield` field on `goal_progress` + `game_shield` wire verb) and `GET /ui/diagnostics` (`game_shield`).
  - `companion/GoalTimeline.swift` and `companion/Controller.swift`: `Gaming safe | bg only` badge in `pilotSky` + `applyGameShieldPacket`.
- `-O` `black_box` microbenchmark: `0.0020 us/check` (`2.0 ns/check`).

## Verification Summary
- Private Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1393 passed; 0 failed; 8 ignored` (`13.35s`, 0 warnings).
- Public Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1068 passed; 0 failed; 5 ignored` (`11.70s`, 0 warnings).
- `phone/Hands/mac` Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`): `54 passed; 0 failed` (`21 + 33`, `TOOL_COUNT == 1`, 0 warnings) on both Private and Public.
- Swift Companion WMO (`arm64-apple-macos26.0`, `-O`): PASS on both Private and Public (0 new warnings).
- Swift Offline Checks (`RemoteQuickControlChecks` covering `UF-26`, `AF-43`, `UF-29`, `UF-30`; `FrameKeyChecks` `5.9-6.2 ms`; `TaskStageChecks` `3017`; `SpeechSequenceChecks`): ALL PASS on both repos.
- Isolated port-8196 live HTTP + CLI + `--stdio` smoke:
  - `GET /ui/diagnostics`: `200`, `Cache-Control: no-store`, `session_continuity`, `local_gbnf_ax_delta` (`base_window=4`, `interact_gbnf_bytes=756`), `game_shield` (`palette=pilotSky`, `active=false`), `goal_recipes`, `batch_preflight`, and `live_compactor` all present.
  - `GET`/`POST /ui/session-continuity`: `200` `no-store`, cross-origin `403`, unknown field `422`, offline target rejected before pause, online initiate scrubbed IPv6 SSRF + tailnet + local path + secret token and flagged cross-OS step `s2` with `pilotViolet`, stale epoch `3` ACK rejected, exact epoch `4` ACK committed ownership, and `5_000 ms` timeout reclaim restored ownership cleanly.
  - `POST /ui/privacy-wipe`: `200`, `ax_delta_frames_wiped` present in receipt counters.
  - `--verify-bg-ax`: `ok=true`, `window_cache_invariants=true`; `--local-models`: `verified_sha256`, `selectable=true`, `hits=1`; `--stdio` matrix: `antigravity`/`other` = `25/0/0/0`, `claude-code`/`Claude Desktop` = `25/0/6/2`.
- Public hygiene scan: 0 hits across all 12 patterns (`non_ascii=0`, `em_en_dash=0`, `leaks=0`, `bad_color=0`, `ns_alert=0`, `conflict_marker=0`), `TOOL_COUNT == 25`, 0 Cargo dependency changes.

## Honest Limits
- Remote Windows and MacBook spokes are probed read-only at deploy time without touching any foreground UI.
- Physical iPhone Duo live install awaits the device returning reachable/unlocked; Build `6687` packages the verified signed `PhoneRunner` staged for `0.87.0 (6687)`.

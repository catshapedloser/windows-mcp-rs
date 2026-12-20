# Release Status: v0.84.0 (Build 6684)

Date: 2026-12-20
Scope: Cycle 20 release merging iPhone Duo parity Cycles 1-6, fail-closed GGUF SHA-256 stat-cache, Cycle 19 installer/deploy hardening, and Cycle 20 RFCs (`UF-23`, `AF-37`, `AF-38`). Zero new MCP tool names (`TOOL_COUNT == 25`), zero new Cargo dependencies, pure ASCII.

## Delivered Changes

### 1. P0.A: iPhone Duo Parity Cycles 1-6 (`phone/duo-parity-c6`)
- Merged verified iPhone Duo parity across `phone/` and `companion/{Models,PhoneBridge}.swift`:
  - `UF-17` / `UF-09`: Remote Quick Control (`RemoteQuickSequencer`, `RemoteControlGate`), Dynamic Island Live Activity (`PilotPill`), and Apple Watch mirror (`PilotWatchApp`, `WatchBridge`).
  - `DUO-01` / unfolded Duo split deck (`PilotHubPanel.swift`), local Holo-Pilot switcher + 7-day savings pill mirror, Hub admin epoch/hold sync.
  - `UF-23` / `UF-24`: iOS Failure Autopsy parity (`RemoteFailureAutopsy`, `FailureAutopsyEngine`) and Zero-Leak Quiet Focus & Screen-Share Shield (`RemoteFocusShield`, `FocusShieldArbiter`, strict Pip trans palette, zero title retention, `5_000 ms` exit hysteresis).
  - `PilotHands` desktop parity (`phone/Hands/Runner/{Acts,Gestures,Hands,Screen}.swift`, `phone/Hands/mac/src/{main,mcp,session}.rs`): frame-bound `act`, `POST /batch`, `POST /wait_for`, `POST /scroll_to`, `POST /find`, `POST /double_tap`, `POST /long_press`, preserving `TOOL_COUNT == 1` on `hands`.
  - Staged signed `PhoneRunner` (`iOS 27.3` + `watchOS`) for `CircuitPaw Pilot.app` Build `6684` packaging. (`phone/project.yml` stays aligned with the staged runner until the next phone build bump.)

### 2. P0.B: Fail-Closed GGUF SHA-256 Stat-Cache (`src/pilot/local/slot_pin.rs`, `src/pilot/local_models.rs`)
- Added `GgufStatStamp` (`canonical_path`, `size`, `mtime_sec`, `mtime_nsec`, Unix `dev`/`ino`, and `edge_64k_sha256` over the first 64 KiB + last 64 KiB of the GGUF file) backed by an atomic `0600` persisted cache (`<config_dir>/local-model-sha256-cache.json`) with automatic stale-path pruning on load and `PILOT_FORCE_FULL_GGUF_HASH=1` bypass override.
- Any size mismatch, symlink retarget, inode/mtime change, or head/tail tamper immediately invalidates the cache and forces a fresh full streaming SHA-256 hash (`verify_gguf_provenance` remains fail-closed).
- Exposed `sha256_cache` telemetry in `LocalSwitcherInventory` (`--local-models`, `GET /ui/local-models`) and `local_sha256_cache` in `GET /ui/diagnostics`.
- Measured live against a symlinked 2.74 GB Q4_K_M GGUF checkpoint on USB HDD:
  - Cold first hash: `105,541.7 ms` (`misses=1`, persisted `0600` cache file `1,271 B`).
  - Warm fresh-process `--local-models`: `89.3 ms` (`hits=1`, `misses=0`, `provenance_status="verified_sha256"`, `selectable=true`), a `1,182x` speedup that eliminates the `15s` timeout on contended HDD.

### 3. P0.C: Cycle 19 Polish & Deploy Freshness
- `dist/install-windows.ps1`: escaped single quotes (`'` -> `''`) on `$Exe`, `$Cfg`, and `$Dir` before embedding in `run-server.ps1` so Windows user profiles containing apostrophes never break the hidden server loop.
- `scripts/package-pilot.sh`: added opt-in `PILOT_RESTART_LIVE=1` graceful restart (`NSRunningApplication.terminate()`, `open -g -a`, and `live.sock` mtime refresh assertion) so `.app` upgrades never leave `live.sock` pinned to an unlinked binary.
- `src/ui.rs`: documented `POST /ui/goal-edit` domain-rejection response semantics (`HTTP 200` with `{"ok": false}` matching `POST /ui/phone-command`; `400` unknown op, `422` unknown fields, `403` auth/origin).

### 4. Cycle 20 Top 3 RFCs
- **`UF-23` Plain-English Failure Autopsy & One-Click Self-Repair Card** (`src/pilot/failure_autopsy.rs`, `src/pilot/goal_store.rs`, `src/pilot/mod.rs`, `src/ui.rs`, `companion/GoalTimeline.swift`, `companion/Controller.swift`):
  - Pure-std `#![forbid(unsafe_code)]` classifier mapping failures to bounded pure-ASCII cards (`<= 68`-char headline, `<= 28`-char action label, `<= 220`-char redacted debug note) matching `RemoteFailureAutopsy` wire keys (`category`, `headline`, `action`, `action_label`, `accent`, `auto_repair_allowed`, `redacted_debug`).
  - Strict safety priority: committing pauses and local-model integrity blocks always win and set `auto_repair_allowed = false`.
  - Redacts home paths, `.ts.net` hosts, emails, bearer tokens, JSON/query secrets, word-boundary `sk-` tokens, ANSI escapes, and control chars.
  - Wired into `goal_progress` packets, `"diagnose_failure"` / `"autopsy_repair"` wire verbs, `GET /ui/diagnostics` (`failure_autopsy`), and `GoalTimelinePanel` (strict Pip trans palette `pilotSky`/`pilotViolet`/`pilotRose`, zero amber/yellow, zero `NSAlert`).
  - `-O` microbenchmark: `8.206 us/diagnosis` (`20,000` iters).
- **`AF-37` Deterministic Canvas & 3D Viewport Stroke-Delta Visual Contract** (`src/pilot/canvas_contract.rs`, `src/pilot/effect_contract.rs`, `src/pilot/region_diff.rs`, `src/pilot/mod.rs`):
  - Isoluminant RGB-delta Bezier spine-station + off-corridor verifier (`verify_stroke_delta`) distinguishing `stroke_verified`, `wrong_tool_or_no_ink`, `canvas_shifted_or_wrong_tool`, `off_path_smear_or_flood`, and `out_of_viewport_stroke`, plus 8x8 tiled 3D viewport orbit verifier (`verify_viewport_orbit_delta`) with `spinner_mask` suppression.
  - Bridged into `DirtyRect::to_viewport_roi`, `region_diff::verify_orbit_in_dirty_rect`, `effect_contract::verify_canvas_stroke_contract` / `verify_viewport_orbit_contract`, and `"verify_canvas_stroke"` / `"verify_viewport_orbit"` wire verbs.
  - `-O` microbenchmark (1080p): `2.227 us/check` (`5,000` iters).
- **`AF-38` Occluded-Window & Deep-Electron `AXWebArea` Diagnostic Regression Harness (`--verify-bg-ax`)** (`src/pilot/bg_ax_verify.rs`, `src/mac/tools.rs`, `src/main.rs`, `src/ui.rs`):
  - Cross-platform selftest locking stale-scrollbar fallthrough, bounded chunked scroll sums (`[-1000..=1000]`), occluded window isolation, zero foreground HID leakage on `MultiSelect(bg=true)`, and bounded deep `AXWebArea` wrapper hoisting; directly exercises live `crate::mac::{ax, input, tools}` helpers on macOS.
  - Exposed via `PilotCore --verify-bg-ax` (live run: `23.3 ms`, `ok: true`, `platform_mode: "macos_live_helpers"`, `macos_live_helpers_verified: true`) and `GET /ui/diagnostics` (`bg_ax_verify`).
  - `-O` microbenchmark: `3.123 us/selftest` (`5,000` iters).

## Verification Summary
- Public Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1054 passed; 0 failed; 5 ignored` (`12.13s`, 0 warnings).
- Private Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1379 passed; 0 failed; 8 ignored` (`13.04s`, 0 warnings).
- `phone/Hands/mac` Rust (`-D warnings`, `--test-threads=1`): `27 passed; 0 failed; 0 ignored` (`1.58s`, 0 warnings).
- Swift Companion WMO (`arm64-apple-macos26.0`, `-O`): PASS on both Private and Public (0 new warnings).
- Swift Offline Checks (`RemoteQuickControlChecks`, `FrameKeyChecks`, `SpeechSequenceChecks`): ALL PASS on both repos.
- Installer/script checks: `bash -n scripts/package-pilot.sh`, `bash -n dist/install-mac.sh`, `scripts/test-install-mac-signing.sh` ALL PASS, `dist/install-windows.ps1` apostrophe escaping verified.
- Live CLI & isolated HTTP smoke: `--verify-bg-ax` PASS (`23.3 ms`), `--local-models` warm PASS (`89.3 ms`, `0600` cache, `verified_sha256`), isolated port `8195` `GET /ui/diagnostics` PASS (`Cache-Control: no-store`, `bg_ax_verify.ok == true`, `failure_autopsy`, `local_sha256_cache`).
- Public hygiene scan: `non_ascii=0`, `leaks=0`, `bad_sw=0`, `dashes=0`, `cargo_touched=[]`, `ntfs_bad=[]`, `TOOL_COUNT=25`.

## Honest Limits
- Remote Windows and MacBook spokes are offline / daemon-stopped during pre-release checks and will be re-checked at deploy time (without touching any foreground desktop UI).
- Physical iPhone Duo install of the Cycles 1-6 bundle was already verified live during Cycle 6; Build `6684` packages the same staged signed `PhoneRunner` inside `CircuitPaw Pilot.app`.

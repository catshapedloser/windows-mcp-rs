# Release Status: v0.88.0 (Build 6688)

Date: 2026-12-20
Scope: Cycle 24 release merging verified iPhone Duo Parity Cycle 13, closing Cycle 23 `package-pilot.sh` cold-launch poll polish, and shipping Cycle 24 RFCs (`UF-27`, `AF-44`, `AF-45`). Zero new MCP tool names (`TOOL_COUNT == 25`), zero new Cargo dependencies, pure ASCII.

## Delivered Changes

### 1. Verified iPhone Duo Parity Cycle 13 Integration (`companion/`, `phone/`)
- Merged verified iPhone Duo Cycle 13 (`origin/phone/duo-parity-c13`) cleanly into both Private and Public trees:
  - Shared/Companion/iPhone/Dynamic Island/Watch parity for `UF-31` (Full-Duplex Live Voice + Screen Barge-In Rail), strictly in the Pip trans Liquid Glass palette (`pilotSky`/`pilotViolet`/`pilotRose`, zero yellow/amber/orange, zero modal alerts).
  - `PilotHands` desktop parity (`phone/Hands/Runner/` + `phone/Hands/mac/`): `wait_for` v2 and `assert_screen`, preserving `TOOL_COUNT == 1`.

### 2. Cycle 23 Cold-Launch Relaunch Polish (`scripts/package-pilot.sh`)
- Widened the `PILOT_RESTART_LIVE=1` `live.sock` refresh wait loop from `seq 1 60` (`15s`) to `seq 1 180` (`45s`) so cold `.app` launches never race the poll ceiling.

### 3. `UF-27`: Live Fleet Auto-Heal & 1-Click Reconnect Drawer
- Added `#![forbid(unsafe_code)]` `src/pilot/fleet_auto_heal.rs` wire-locked with `phone/Shared/RemoteQuickControl.swift::FleetAutoHealManager` & `RemoteFleetHealCard`:
  - Classifies all 6 peer states (`online_healthy`, `online_version_drift`, `http_502_daemon_stopped`, `http_401_auth_mismatch`, `offline_timeout`, `unjoined_tailnet_host`).
  - Generates zero-secret copyable OS-specific restart/update/join/reauth commands guarded by `is_safe_repair_command` (rejects tailnet domains, home paths, tokens, and secrets).
  - Exponential auto-probe backoff (`30s -> 60s -> 120s -> 300s`), `2_000 ms` debounced 1-click manual `Reconnect Now` reset, and bounded `<= 64`-peer LRU table in strict Pip trans palette (`pilotSky`/`pilotViolet`/`pilotRose`).
- Wired into:
  - Loopback `GET`/`POST /ui/fleet-heal` and `POST /ui/fleet-reconnect` (`ui::local_only`, `check_ui_auth`, `#[serde(deny_unknown_fields)]`, `Cache-Control: no-store`) and `GET /ui/diagnostics` (`fleet_auto_heal`).
  - `src/pilot/mod.rs` (`fleet_auto_heal` payload + `reconnect_peer`/`reconnect_fleet_peer` wire verb).
  - `companion/GoalTimeline.swift` and `companion/Controller.swift`: 1-click `Reconnect Now` / zero-secret repair copy CTA + `applyFleetHealPacket` + `onReconnectFleetPeer`.
- `-O` `black_box` microbenchmark: `0.310 us/diagnose`.

### 4. `AF-44`: Deploy-Freshness & `live.sock` Parity Self-Check (`--verify-deploy-health`)
- Added `#![forbid(unsafe_code)]` `src/pilot/deploy_freshness.rs` wired to `--verify-deploy-health [expected_version] [expected_secret_sha12]` in `src/main.rs` and `GET /ui/diagnostics` (`deploy_freshness`):
  - Pure-std `evaluate_deploy_health` evaluator verifies disk-vs-live version parity across `.app`, `PilotCore`, `live.sock`, and Hub port `8000`, `live.sock` freshness vs `.app` install mtime, `0o600` owner-only permissions on `config.toml`/`server-8000.lock`/SHA cache (plus non-symlink), constant-time `oauth_client_secret` SHA-256 prefix preservation (never prints raw secrets), `codesign --verify --strict --deep`, non-empty lock-stepped `PhoneRunner/`, zero stray debug servers (space-safe process matching ignoring shell wrappers), and in-process `mcp.rs` client-gated `tools/list` invariants (`antigravity` `25/0/0`, `claude-code` `25/0/6`).
- `-O` `black_box` microbenchmark: `0.0240 us/check` (`24.0 ns/check`).

### 5. `AF-45`: Speculative Parallel Read-Only Pre-Execution Tree
- Added `#![forbid(unsafe_code)]` `src/pilot/speculative_probe.rs`:
  - Structural zero-side-effect wall allowing only `SnapshotWindow`, `LookRegion`, `BrowserSmartRead`, and `FileStatOrPeek` (`<= 4` parallel branches, `<= 128 KB` RAM, `450 ms` deadline), reusing `duo_handoff::is_valid_http_url` for full IPv4/IPv6 SSRF & tailnet blocking and blocking traversal (`..`, `%2e`, `%2f`, `%5c`) and sensitive targets.
  - O(1) generation invalidation (`bump_generation()`), hard privacy blank wall (`set_privacy_blanked(true)`), and batch read-only prefix planner that hard-fences at the first mutating/committing step.
- Wired into `src/agent.rs` (`fence_global_batch_readonly_prefix` right after `batch_preflight` in `run_batch_inner`), `src/pilot/privacy_shield.rs` (`execute_panic_scrub` -> `speculative_probes_wiped`), `src/ui.rs` (`sync_global_privacy_blanked`), and `GET /ui/diagnostics` (`speculative_probe`).
- `-O` `black_box` microbenchmark (4-way fanout): `1.066 us/plan`.

## Verification Summary
- Private Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1402 passed; 0 failed; 8 ignored` (`12.73s`, 0 warnings).
- Public Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1077 passed; 0 failed; 5 ignored` (`11.57s`, 0 warnings).
- `phone/Hands/mac` Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`): Private `55 passed; 0 failed` (`21 + 34`, `TOOL_COUNT == 1`, 0 warnings); Public `33 passed; 0 failed` (`TOOL_COUNT == 1`, 0 warnings).
- Swift Companion WMO (`arm64-apple-macos26.0`, `-O`): PASS on both Private and Public (`4` pre-existing warnings, 0 new warnings).
- Swift Offline Checks (`RemoteQuickControlChecks` incl. `UF-27` & `UF-31 DuplexRail`; `FrameKeyChecks` `4.5-4.8 ms`; `TaskStageChecks` `3017`; `SpeechSequenceChecks`): ALL PASS on both repos.
- Isolated port-8196 live HTTP + CLI + `--stdio` smoke:
  - `GET /ui/diagnostics`: `200`, `Cache-Control: no-store`, `fleet_auto_heal`, `deploy_freshness` (`stdio_invariants_ok=true`), and `speculative_probe` (`max_parallel_probes=4`) present.
  - `GET`/`POST /ui/fleet-heal` & `POST /ui/fleet-reconnect`: `200` `no-store`, cross-origin `403`, unknown field `422`, HTTP `502` backoff `30s -> 60s`, 1-click reconnect reset + `2s` debounce, and zero-secret Windows join command verified.
  - `POST /ui/privacy-wipe`: `200`, `speculative_probes_wiped` present in receipt counters.
  - `--verify-deploy-health 0.87.0`: clean live check exited `0` (`ok=true`, `failures=[]`, `stray=0`, `pr_ver=0.87.0`, `pr_files=39`); with port-8196 debug server active exited `2` catching `stray_debug_servers_present`.
  - `--verify-bg-ax`: `ok=true`; `--local-models`: `verified_sha256`, `selectable=true`; `--stdio` matrix: `antigravity`/`other` = `25/0/0/0`, `claude-code`/`Claude Desktop` = `25/0/6/2`.
- Public hygiene scan: 0 hits across all diff/new lines, `TOOL_COUNT == 25`, 0 Cargo dependency changes.

## Honest Limits
- Remote Windows and MacBook spokes are probed read-only at deploy time without touching any foreground UI.
- Physical iPhone Duo live install awaits the device returning reachable/unlocked; Build `6688` packages the verified signed `PhoneRunner` staged for `0.88.0 (6688)`.

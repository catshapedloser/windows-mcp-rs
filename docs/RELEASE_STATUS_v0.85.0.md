# Release Status: v0.85.0 (Build 6685)

Date: 2026-12-20
Scope: Cycle 21 release closing Cycle 20 GGUF stat-cache polish and shipping Cycle 21 RFCs (`UF-24`, `AF-39`, `DUO-01` Rust Hub half). Zero new MCP tool names (`TOOL_COUNT == 25`), zero new Cargo dependencies, pure ASCII.

## Delivered Changes

### 1. Cycle 20 Stat-Cache Polish (`src/pilot/local/slot_pin.rs`)
- Hardened atomic temp-file writes in `save_persisted_sha256_cache` to remove any pre-existing `.tmp` and open exclusively with `create_new(true)` (`0600` on Unix) before `sync_all` and atomic rename.
- Persisted pruned entries back to `<config_dir>/local-model-sha256-cache.json` inside `load_persisted_sha256_cache` whenever deleted model paths are evicted on load (verified live: stale temp entries pruned cleanly on disk to `entries=1`, mode `0600`).

### 2. `UF-24`: Zero-Interruption Quiet Focus & Screen-Share Co-Pilot Shield
- Added `#![forbid(unsafe_code)]` `src/pilot/focus_shield.rs` matching `phone/Shared/RemoteQuickControl.swift::RemoteFocusShield` field-for-field (`mode`, `reason_tag`, `suppressed_overlays_total`, `palette`, `in_exit_hysteresis`, `allow_committing_alert`, `allow_instant_stop`).
- Inspects live screen-share banners, macOS Focus / Do-Not-Disturb, and active typing bursts (`1,500 ms` hold) strictly in RAM without retaining meeting or window titles, enforces `5,000 ms` screen-share exit hysteresis with backward clock-skew safety, and keeps committing-step alerts and instant Stop unconditionally enabled.
- Wired into:
  - `src/pilot/voice_pacing.rs`: suppresses routine spoken chatter while shielded while preserving unconditional Committing/failure/ambiguity alerts.
  - `src/pilot/privacy_shield.rs`: enables live blanking status when `ScreenShareShielded` is active.
  - `src/pilot/mod.rs` (`"focus_shield"` wire verb and `quiet_focus_shield` on `goal_progress`) and `src/ui.rs` (`GET /ui/diagnostics` `focus_shield`).
  - `companion/HUD.swift` and `companion/Controller.swift`: compact Pip Liquid Glass trans-palette (`pilotViolet` / `pilotSky`, zero yellow/amber/orange, zero modal alerts) pill state while keeping instant Stop accessible.
- `-O` microbenchmark: `0.040 us/eval` (`100,000` iters).

### 3. `AF-39`: Per-Window-Handle AX & `AXManualAccessibility` Warm Cache
- Added `#![forbid(unsafe_code)]` `src/pilot/window_cache.rs` implementing `WindowAxWarmCache` with bounded `<= 32`-entry LRU cap, split `2 s` window-bounds / `30 s` manual-AX TTLs, immediate eviction on recycled-`wid` `observed_pid` mismatch, backward clock-skew eviction, and full privacy-wipe support.
- Wired into:
  - `src/mac/ax.rs`: `enable_app_ax(pid)` fast-path skips redundant `AXManualAccessibility` / `AXEnhancedUserInterface` IPC calls while warm; `element_in_window_at` validates `wid`/`pid` ownership and invalidates mismatched PIDs; `invalidate_snapshot_cache` wipes the cache cleanly.
  - `src/pilot/privacy_shield.rs`: `execute_panic_scrub` (`POST /ui/privacy-wipe`) clears all cached handles and armed PIDs (`window_cache_wiped`).
  - `src/pilot/bg_ax_verify.rs` (`window_cache_invariants` inside `--verify-bg-ax`) and `src/ui.rs` (`GET /ui/diagnostics` `window_cache`).
- `-O` microbenchmark: `0.0088 us/lookup` (`8.8 ns/lookup`, `200,000` iters).

### 4. `DUO-01` Rust Hub Half: Shared Clipboard/Link/Screenshot Handoff & Off-Mac Voice-to-Mac-Goal Launcher
- Added `#![forbid(unsafe_code)]` `src/pilot/duo_handoff.rs` implementing `DuoHandoffBroker`:
  - URL handoff blocks non-HTTP(S) schemes, embedded `user:pass@`, and loopback/link-local SSRF targets (`localhost`, `127.*`, `169.254.*`, `[::1]`, `[::ffff:127.*]`, decimal/hex/octal loopback encodings).
  - Text snippet handoff blocks concealed password-manager clipboards (including live `crate::privacy::is_system_clipboard_concealed()` on Mac Hub handoffs) and raw API keys/secrets with word-boundary `sk-` matching (`"task-123"` preserved, `"Bearer sk-..."` blocked).
  - Screenshot handoff enforces PNG/JPEG magic bytes and `<= 2 MiB` cap; 10 s bidirectional echo-loop suppression stops Mac <-> iPhone ping-pong loops.
  - Voice-to-Mac-Goal launcher enforces monotonic `cmd_seq`, `session_epoch` synced with `phone_mirror::advance_global_session_epoch`, 15 s replay TTL + 2 s future-skew guard, pocket-trigger filler rejection, 3 s double-tap dedup, mandatory `require_committing_countdown: true`, and `<= 512 B` pure-ASCII ActivityKit mirror JSON.
- Wired into loopback `POST /ui/phone-handoff` (`ui::local_only` + `check_ui_auth(..., true)` + `#[serde(deny_unknown_fields)]` + `Cache-Control: no-store`) and `GET /ui/diagnostics` (`duo_handoff`).
- `-O` microbenchmark: `0.542 us/launch` (`20,000` iters).

## Verification Summary
- Public Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1057 passed; 0 failed; 5 ignored` (`12.50s`, 0 warnings).
- Private Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1382 passed; 0 failed; 8 ignored` (0 warnings).
- Swift Companion WMO (`arm64-apple-macos26.0`, `-O`): PASS on both Private and Public (0 new warnings).
- Swift Offline Checks (`RemoteQuickControlChecks`, `FrameKeyChecks`, `SpeechSequenceChecks`): ALL PASS on both repos.
- Live CLI & isolated port-8196 HTTP smoke:
  - `--verify-bg-ax` (`28.3 ms`): `ok=true`, `window_cache_invariants=true`, `macos_live_helpers_verified=true`.
  - `--local-models` warm (`28.5 ms`): `hits=1, misses=0`, disk cache pruned cleanly to `entries=1`, mode `0600`.
  - `POST /ui/phone-handoff`: cross-origin `403`, unknown field `422`, hex loopback SSRF rejected, `sk-` secret blocked, `"task-123"` accepted, reverse echo suppressed, Watch `launch_goal` launched with `require_committing_countdown=true`.
  - `GET /ui/diagnostics`: `Cache-Control: no-store`, live `focus_shield`, `window_cache`, and `duo_handoff` fields present.
- Public hygiene scan: `non_ascii=0`, `leaks=0`, `bad_sw=0`, `dashes=0`, `cargo_touched=[]`, `ntfs_bad=[]`, `TOOL_COUNT=25`.

## Honest Limits
- Remote Windows and MacBook spokes are re-probed read-only at deploy time without touching any foreground UI.
- Physical iPhone Duo live install awaits the device returning reachable/unlocked; Build `6685` preserves the staged signed `PhoneRunner` inside `CircuitPaw Pilot.app`.

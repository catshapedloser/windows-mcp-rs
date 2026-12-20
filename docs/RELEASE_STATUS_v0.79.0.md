# CircuitPaw Pilot / windows-mcp-rs v0.79.0 Release Status (Build 6679)

Status: Pre-bump candidate ready for independent read-only review (`v0.79.0`, Build `6679`).

## Summary of Changes

0. **Cycle 14 Security Polish -- Separated Phone Admin Endpoint (`src/main.rs`, `src/ui.rs`)**
   - Separated host-only session/hold administration (`advance_epoch`, `set_hold_id`) out of `POST /ui/phone-command` into dedicated `POST /ui/phone-admin` behind `ui::local_only` + `check_ui_auth(..., true)`.
   - Added `#[serde(deny_unknown_fields)]` to both `PhoneCommandReq` and `PhoneAdminReq` so `POST /ui/phone-command` rejects admin payloads fail-closed (`HTTP 422`), while `POST /ui/phone-admin` enforces non-empty admin actions (`HTTP 400 missing_admin_action`) and strictly increasing epochs (`HTTP 400 epoch_must_increase`).

1. **UF-18 -- Multi-Machine Fleet Job Handoff & Live Peer Health/Update Drawer (`src/pilot/fleet_health.rs`, `src/main.rs`, `src/ui.rs`, `src/pilot/mod.rs`, `companion/SettingsPages.swift`, `companion/Controller.swift`)**
   - Upgraded pure-std `#![forbid(unsafe_code)]` `src/pilot/fleet_health.rs` (reusing existing `HealthGrade` with `sort_rank()`) with `PeerOs`, `FleetPeerInput`, `FleetPeerCard` (`<= 64`-char badge lines, strict `pilotSky`/`pilotViolet`/`pilotRose` tokens), `FleetDrawerSnapshot`, `HandoffDecision`, `repair_cmd_for`, `build_fleet_drawer` (Hub -> Healthy -> VersionDrift -> TccDegraded -> DaemonStopped -> HostOffline -> AuthRejected), `select_handoff_target` (fail-closed on offline/stopped/GUI-unavailable/unknown peers unless `allow_hub_fallback == true` with eligible Hub), and `build_drawer_from_hub_cache`.
   - Exposed `GET /ui/fleet` behind `ui::local_only` + `check_ui_auth`, wired `fleet_drawer` into `GET /ui/diagnostics` and `PilotCore` wire (`kind: "fleet_drawer"`), and upgraded Companion `DevicesPage` (`companion/SettingsPages.swift` + `companion/Controller.swift`) with live `FleetPeerRow` cards, throttled async loopback refresh off the main thread, one-click `Copy Fix` via `NSPasteboard`, strict Liquid Glass palette (zero yellow/amber/orange), and zero `NSAlert` popups.

2. **AF-27 -- Zero-Latency Speculative Pre-Warm Cache (`src/pilot/prewarm_cache.rs`, `src/pilot/anticipator.rs`, `src/pilot/moves.rs`, `src/pilot/routes.rs`, `src/pilot/mod.rs`, `src/ui.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/prewarm_cache.rs` implementing `SpeculativePrewarmCache` (`<= 32` entries / `<= 256 KB` LRU, `2500 ms` TTL, bounded `VisionRing` frame drift, `captured_generation` async-race guard, eviction-proof `sticky_committing_keys`, O(1) `bump_generation()` invalidation, and immediate 0-byte wipe on `set_privacy_blanked(true)` or explicit `clear()`).
   - Removed all `#[allow(dead_code)]` attributes from `src/pilot/anticipator.rs`, wired `predict_and_prewarm_global` / `penalize_miss_global` / `lookup_warm` into `src/pilot/mod.rs` (`prewarm_hint`, `prewarm_lookup`, `stop`), wired `invalidate_on_mutation()` into `src/pilot/moves.rs` (`changes == true` & `cut()`) and `src/pilot/routes.rs` (`quarantine_by_anchor`), surfaced `prewarm_cache` in `GET /ui/diagnostics`, and decoupled `privacy_blanked` (`check_frontmost_sensitive().is_some()`) from disk-only `zero_retention` while wiring `wipe_all_cached()` into `POST /ui/control` (`wipe_memory` and `zero_retention = true`).

3. **AF-28 -- Multi-Hour Goal Mode Memory Compactor & KV-Prefix-Stable Milestone Digest (`src/pilot/goal_compactor.rs`, `src/pilot/goal_store.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/goal_compactor.rs` implementing a 3-Zone append-only KV layout (`Zone 0` immutable goal + constraints, `Zone 1` append-only sealed verified milestones `M1..Mn`, `Zone 2` live working window + `done_step_ids`), proving byte-exact `Zone 0 + M1` prefix preservation across 14 -> 100 steps with `>= 75%` prompt compaction, fail-closed `UNVERIFIED_RECEIPT_MISSING` refusal on empty/whitespace receipts, `..` artifact traversal filtering, and full-field `chunk_fingerprint` (`step_id`, verified state, `title`, `receipt`, `artifact_path`) for exact `TimeScrub` Undo rollback.
   - Wired `GoalStore::compacted_resume_context` into durable `GoalStore` (`src/pilot/goal_store.rs`) and live `GoalTrigger::Resume` (`src/pilot/mod.rs`), and surfaced `compacted_steps_sealed` and `compacted_prompt_chars` in `GoalStore::progress_packet`.

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1343 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`1018 passed; 0 failed; 5 ignored`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift`: PASS on both private and public repos.
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): compiled cleanly on both private and public repos (0 errors, 0 new warnings).
- **Live Isolated HTTP Smoke Checks (port 8194)**:
  - `/health`: `ok`; authenticated `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`.
  - Remote unauth (`X-Forwarded-For`): `GET /ui/fleet` -> `HTTP 403`; `POST /ui/phone-admin` -> `HTTP 403`; `POST /ui/phone-command` -> `HTTP 403`.
  - Loopback `GET /ui/fleet`: `HTTP 200` (`ok=true`, `online_count=1`, `palette="pilotSky"`, `handoff.decision="dispatch"`); `?target=ghost-node&needs_gui=true` -> `HTTP 200` (`blocked_with_repair`, `reason="unknown_peer_id"`).
  - Loopback `POST /ui/phone-command`: admin payloads `{"advance_epoch":3}` and `{"set_hold_id":42}` rejected fail-closed (`HTTP 422`); `confirm_countdown` with `sent_ms=0` -> `missing_sent_ms_for_confirm`; fresh `confirm_countdown` -> `countdown_confirmed`.
  - Loopback `POST /ui/phone-admin`: `{}` -> `HTTP 400 missing_admin_action`; `{"advance_epoch":1}` -> `HTTP 400 epoch_must_increase`; `{"advance_epoch":2,"set_hold_id":77}` -> `HTTP 200 epoch_advanced`.
  - Loopback `GET /ui/diagnostics`: `fleet_drawer` (`cards=1, online=1`), `prewarm_cache` (`generation_id=1, max_entries=32, max_bytes=262144, privacy_blanked=false` under default `zero_retention=true`), `phone_remote_gate` (`session_epoch=2, active_hold_id=null`).
  - `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); zero stray debug servers.
- **Measured Optimized (`-O`) Benchmarks (`black_box`)**:
  - `UF-18` fleet drawer snapshot (50,000 builds): `0.69 us/build` (2/2 PASS).
  - `AF-27` speculative prewarm cache hit (50,000 lookups): `0.052 us/hit` (2/2 PASS).
  - `AF-28` 100-step KV-stable compactor (10,000 runs): `2.23 us/run` (2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies.

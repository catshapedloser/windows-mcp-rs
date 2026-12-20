# CircuitPaw Pilot / `windows-mcp-rs` v0.70.0 Release Status

Date: 2026-12-20
Release: `v0.70.0` (Build `6669`), merged to public `main` after independent review PASS (pre-bump SHAs private `876b8d0c`, public `f735d71e`)
Base: `5124df21` (`v0.69.0` on public `windows-mcp-rs` `main`) / `60fb34c6` (private `release/v0.69.0`, Build `6668`)

## Summary of Changes

1. **Cycle 5 Independent-Review Polish Items (2/2 Closed)**:
   - `src/pilot/artifact_assessor.rs`: Added `MAX_XML_BYTES = 8 MiB` hard cap (`entry.take(MAX_XML_BYTES + 1)`) on `.docx`/`.xlsx` Office ZIP XML entry reads, returning structured `ArtifactVerdict::Blocked { kind: "oversized_xml_entry" }` against zip-bomb payloads (+ `rejects_oversized_office_xml_zip_bomb` regression test).
   - `src/pilot/yield_handoff.rs`, `src/interrupt.rs`, `src/pilot/mod.rs`: Added `capture_live_ui_digest()` (frontmost app, window title, and focused element value via macOS AX on macOS; graceful empty fallback elsewhere) and non-blocking off-tap `dispatch_live_tap_hid()` (`SYNTHETIC_EVENT_TAG` fast-path skip + bounded background worker channel so zero AX IPC or locks run on the real-time `CGEventTap` thread). Wired live `CGEventTap` physical takeover events into `dispatch_live_tap_hid()` and replaced `UiDigest::default()` on resume with `capture_live_ui_digest()` (+ `tap_takeover_and_live_resume_emits_real_ui_delta` test).
2. **`UF-04` Cross-Device Fleet Health, Live `/hub/status` TCC & Version-Drift Pill + Smart Spoke Selector (`src/pilot/fleet_health.rs`, `src/hub.rs`, `src/mac/mod.rs`, `src/pilot/mod.rs`, `companion/Peers.swift`, `companion/GoalTimeline.swift`)**:
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/fleet_health.rs` (`SemVer`, `NodeOs`, `ReachState`, `SpokeTelemetry`, `HealthGrade`, `SpokeDiagnosis`, `diagnose_spoke`, `pick_best_gui_spoke`) covering all 6 health states (`Healthy`, `VersionDrift`, `TccDegraded`, `DaemonStopped`, `HostOffline`, `AuthRejected`), prioritizing macOS TCC readiness over version drift, and providing OS-exact 1-line fix commands.
   - Added cached atomic macOS TCC readiness (`cached_local_tcc()`, 15s refresh interval, `< 0.1 ms` warm hit using safe `mac::ax::trusted()` + `mac::screen_recording_granted()`) to authenticated `GET /hub/status` (`accessibility`, `screen_recording`), propagated tri-state TCC flags into lock-free `SpokeState` during `Hub::check()`, and upgraded `Hub::computers()` (zero new MCP tools) with per-node `grade`, `palette`, `gui_ready`, `fix_hint`, and `best_gui_spoke`.
   - Attached live `fleet` health snapshots to Companion `goal_progress` packets and rendered trans-palette Liquid Glass Fleet Health badges (`pilotSky` healthy, `pilotViolet` version drift, `pilotRose` degraded/stopped/offline; zero yellow/amber, zero blocking popups) + 1-click Copy Fix/Update row in `companion/Peers.swift` and `companion/GoalTimeline.swift`.
3. **`UF-08` Full-Duplex Mid-Utterance Free-Class Preflight (`src/pilot/live_stream.rs`, `src/pilot/mod.rs`, `src/pilot/codex.rs`)**:
   - Extended `FullDuplexSession` with `ActionClass` (`Free`, `Undoable`, `Committing`), `PreflightWork` (`WarmAppSnapshot`, `PreMatchHabit`, `OutlineControl`, compile-time `const fn class() -> ActionClass::Free`), `WarmPreflight`, and debounced `SpeechPreflightEngine`.
   - Enforced strict runtime `may_execute()` blocking `Undoable` and `Committing` actions while speaking (`vad_active || utterance_open`) and generation invalidation on mid-sentence self-correction cues (`"actually"`, `"wait no"`, `"no,"`, `"instead"`, `"never mind"`, `"scratch that"`).
   - Wired live streaming partials in `src/pilot/mod.rs` through `self.preflight.on_partial(...)` (zero wasted LLM partial calls) and passed validated warm context on utterance commit to `src/pilot/codex.rs::Link::enqueue`.
4. **`AF-11` Disk-Persisted Atomic Config & Service Rollback Transaction Guard (`src/pilot/sys_tx.rs`, `src/agent.rs`, `src/tools.rs`, `src/main.rs`)**:
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/sys_tx.rs` (`SysTransaction`, `fnv1a64`, `shell_single_quote`, `run_verify_cmd`, `recover_orphan`, `recover_all_orphans`) persisting `0700`/`0600` fsynced file backups, FNV-1a 64-bit hashes, original Unix file modes, JSON `manifest.json`, and POSIX-escaped `rollback.sh` under `<state_dir>/tx/<tx_id>/` BEFORE any mutation.
   - Wired optional `transaction_files` and `verify_cmd` parameters directly onto existing `Batch` (zero new MCP tools), auto-rolling back all modified files byte-for-byte in reverse order (atomic temp + fsync + rename) and deleting newly created files on batch failure, steer interrupt, or failed `verify_cmd`.
   - Wired automatic startup orphan crash recovery in `src/main.rs::serve()` and `--sys-tx-stress-worker` verification CLI hook.

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.70.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (`0` warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`1,276 passed; 0 failed; 8 ignored`**, `12.95s`, `+10` new Cycle 6 tests).
  - Swift Companion (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`): PASS (`0` errors, `0` new warnings).
- Public `windows-mcp-rs` (`release/v0.70.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (`0` warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`948 passed; 0 failed; 5 ignored`**, `13.02s`, `+10` new Cycle 6 tests).
  - Swift Companion compile check: PASS (`0` errors, `0` new warnings).
- Live Mac mini `AF-11` Rollback & Real OS `SIGKILL` Gauntlets:
  - Failed `verify_cmd` (`false`) rollback (`--sys-tx-stress-worker verify_rollback`): PASS (exit `2`, `ROLLED_BACK`, `restored_files=2`, `removed_new_files=1`, `integrity_verified=true`, exact pre-flight SHA-256 hashes + modes `0640`/`0600` preserved).
  - Real OS `SIGKILL` (`kill -9`) mid-transaction crash recovery (`--sys-tx-stress-worker begin_mutate_hold` -> `kill -9` -> `recover_all`): PASS (`restored_files=2`, `removed_new_files=1`, `integrity_verified=true`, byte-for-byte SHA-256 restore, second sweep `reports=[]`).
- Live Isolated HTTP Server (`PORT 8198`, `PILOT_STATE_DIR`):
  - Authenticated `GET /hub/status`: PASS (`ok=true`, `accessibility=true`, `screen_recording=true`).
  - MCP `tools/list`: PASS (`TOOL_COUNT=25` exact spoke parity, `Batch` exposes `transaction_files` and `verify_cmd`).
  - Live MCP `Batch(transaction_files=[...], verify_cmd="false", steps=[FileSystem write])`: PASS (`[SysTx: ROLLED_BACK ... restored=1 removed_new=0 integrity=true]`, target file restored byte-for-byte to exact pre-flight SHA-256).
  - Process hygiene: `0` stray debug servers remaining.
- Live Mac mini Hardware Benchmarks (`rustc --edition 2021 -O`):
  - `UF-04` `pick_best_gui_spoke` (`4` nodes, `200,000` runs): `200,000/200,000` -> **`293.0 ns/call`**.
  - `UF-08` `SpeechPreflightEngine::on_partial` (`200,000` runs): `200,000/200,000` Free-only plans -> **`0.62 us/partial`**.
- Untested in this local pass:
  - Windows and Linux native compile/test for Cycle 6 modules (`sys_tx.rs` `cmd /C` path, `fleet_health.rs`, `live_stream.rs`, `hub.rs`; verified by Tri-OS GitHub Actions on tag push).
  - Live multi-node GUI click test against a degraded remote macOS spoke and live physical human HID takeover during an active voice-steered session (unit-tested and locally verified via isolated HTTP/CLI gauntlets; physical interactive playtest deferred).

## v0.70.1 Tri-OS Windows Fix & `sys_tx.rs` Hardening Addendum

- Fixed Windows NTFS unit-test failure on `v0.70.0` Tri-OS CI (`50590617070` / `50590616759`, where `my's | config file.conf` contained forbidden NTFS `|` char): `shell_single_quote("my's | config file.conf")` is verified directly on all OSes while the on-disk filename fixture uses `#[cfg(unix)]` / `#[cfg(windows)]`.
- Closed both `#105` `sys_tx.rs` hardening notes: enforced `is_valid_tx_id` (`[A-Za-z0-9_-]`) inside `SysTransaction::recover_orphan()`, switched snapshot/delete checks to `fs::symlink_metadata` so symlinks are refused instead of dereferenced, and added `rejects_invalid_tx_id_on_recover_and_refuses_symlinks` regression test.
- Verified with `RUSTFLAGS="-D warnings"` bin+tests PASS (`0` warnings) and FULL `RUST_TEST_THREADS=1 cargo test`: Private **`1,277 passed; 0 failed; 8 ignored`**, Public **`949 passed; 0 failed; 5 ignored`**.

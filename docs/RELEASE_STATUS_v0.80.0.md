# CircuitPaw Pilot / windows-mcp-rs v0.80.0 Release Status (Build 6680)

Status: Pre-bump candidate ready for independent read-only review (`v0.80.0`, Build `6680`).

## Summary of Changes

0. **Cycle 15 Review Polish Closure (3/3: `src/pilot/prewarm_cache.rs`, `companion/SettingsPages.swift`, `src/pilot/goal_compactor.rs`)**
   - Replaced plaintext `sticky_committing_keys` in `src/pilot/prewarm_cache.rs` with 64-bit FNV-1a canonical hashes (`sticky_committing_hashes`), ensuring `clear()` / `wipe_memory` leaves zero plaintext app or element names in RAM while preserving committing countdown safety across wipes and evictions.
   - Replaced hardcoded port `8000` in `companion/SettingsPages.swift` `DevicesPage` with `configuredHubPort()` (checking `PILOT_HUB_PORT`, then `~/.mac-mcp/config.toml` `[server]` `port`, falling back to `8000`), keeping wire `fleet_drawer` primary.
   - Hardened `src/pilot/goal_compactor.rs` artifact filtering via `is_safe_artifact_path` to reject `..`, backslash `\`, case-insensitive `%2e%2e`, `%2e.`, `.%2e`, `%252e`, `%5c`, `%255c`, and control characters alongside regression tests.

1. **AF-29 -- Deterministic Parallel-Lane Window, Clipboard, CDP-Tab & File Lease Scheduler (`src/pilot/window_lease.rs`, `src/pilot/aside.rs`, `src/pilot/mod.rs`, `src/ui.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/window_lease.rs` implementing canonical `BTreeMap` deadlock-free all-or-nothing multi-resource acquisition (`Clipboard`, `Window(u32)`, `CdpTab(String)`, and cross-OS slash/case-normalized `FilePath` rejecting `..`, encoded traversal, and control chars), strictly monotonic Kleppmann fencing tokens (`fence_token` + `verify_fence`), `30 s` default TTL auto-reclaim, instant `release_lane`, and fail-closed `InvalidRequest` on empty lane/resources.
   - Upgraded `src/pilot/aside.rs` (`WindowLeases`, `try_acquire_window`, `release_lane_windows`) to delegate directly to `window_lease`, removed stale `#[allow(dead_code)]` attributes, wired side-lane release into `pilot/mod.rs::stop`, and surfaced `"lane_leases"` in `GET /ui/diagnostics`.

2. **UF-19 -- Private `0600` Weekly Local-vs-Cloud Efficiency Ledger & 1-Click Redacted Markdown Run Receipt Export (`src/pilot/efficiency.rs`, `src/pilot/goal_store.rs`, `src/pilot/mod.rs`, `src/main.rs`, `src/ui.rs`, `companion/GoalTimeline.swift`)**
   - Upgraded `src/pilot/efficiency.rs` with `DailyEfficiencyBucket`, `SavingSource`, `WeeklySummary`, and `WeeklyEfficiencyLedger` persisting strictly rolling 7-day numeric counters (zero prompt text, atomic `0600` JSON `save_0600`/`load`) across `LocalHolo`, `DomDelta`, `VideoCadence`, and `ZeroTokenReplay` (`<= 68`-char weekly badge), plus pure-ASCII fail-closed redaction (`redact_for_receipt` + `render_redacted_receipt_md`) stripping standalone and embedded API keys/tokens (`sk-`, `AIza`, `ghp_`, `gho_`, `xoxb-`, `xoxp-`, `Bearer ...`, `token=`, `secret=`, `api_key=`, `password=`), emails, IPv4/Tailscale IPs, `.ts.net` hostnames, and macOS/Linux/Windows home paths (`file:///Users/<name>/...` -> `file://~/...`, `C:\Users\<name>\...` -> `~\...`).
   - Added `GoalStore::export_redacted_receipt_md` in `src/pilot/goal_store.rs`, exposed `GET /ui/efficiency` behind `ui::local_only` + `check_ui_auth` (`Cache-Control: no-store`), surfaced `"efficiency_ledger"` in `GET /ui/diagnostics` and `receipt_md`/`weekly_badge` on `goal_progress`, and added a 1-click `Receipt` copy button in `companion/GoalTimeline.swift` using strict Pip Liquid Glass palette (zero yellow/amber/orange, zero `NSAlert`).

3. **AF-30 -- Live Partial-ASR + `VisionRing` Speculative Target Binder (`src/pilot/partial_binder.rs`, `src/pilot/live_stream.rs`, `src/pilot/speech_stitch.rs`, `src/pilot/live_stream_ws.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/partial_binder.rs` pre-binding unambiguous spoken UI targets against live AX/OCR boxes during speech (zero mid-speech mutations), resolving mid-sentence self-corrections (`"click Save Draft, no wait, click Cancel"` -> `LaunchFastPath(Cancel)`), locking word-boundary `COMMIT_WORDS` strictly behind `HoldForCountdown`, and fail-closing negations/conditionals (`"don't click Cancel"`, `"if a popup shows, click Cancel"`), ambiguous twins (`margin < 0.25`), compound multi-step utterances, privacy blanking, and `VisionRing` frame drift.
   - Wired live into `FullDuplexSession` (`src/pilot/live_stream.rs`), `ZeroCutVoiceStitcher::stitch_and_resolve_target` (`src/pilot/speech_stitch.rs`, removing `#![allow(dead_code)]`), and `--verify-live-ws` (`src/pilot/live_stream_ws.rs`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1347 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`1022 passed; 0 failed; 5 ignored`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift`: PASS on both private and public repos.
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): compiled cleanly on both private and public repos (0 errors, 0 new warnings).
- **Live `--verify-live-ws` & Isolated HTTP Smoke Checks (port 8194)**:
  - `--verify-live-ws`: `rfc6455=true`, `auth_header_verified=true`, `secret_leaked=false`, `cadence_privacy_dropped=true`, `cadence_spinner_skipped=true`, `cadence_savings_pct=93.8`, `barge_in_echo_suppressed=true`, `barge_in_stop_pierced=true`, `partial_binder_self_corrected=true`, `partial_binder_commit_held=true`, `partial_binder_negation_blocked=true`, `400` frames in `20.01 ms` (`50.0 us/frame`).
  - `/health`: `ok`; remote unauth (`X-Forwarded-For`) `GET /ui/efficiency` -> `HTTP 403`.
  - Loopback `GET /ui/efficiency`: `HTTP 200` (`ok=true`, `weekly`, `turn`, pure-ASCII `receipt_md`); `GET /ui/diagnostics`: `lane_leases` (`ttl_ms=30000, next_fence=1, active=0`) and `efficiency_ledger` (`days_tracked=0, badge_line="7d: 0 tok saved | 0% free | 0s saved"`).
  - `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); zero stray debug servers.
- **Measured Optimized (`-O`) Benchmarks (`black_box`, 50,000 iterations each)**:
  - `AF-29` lane lease acquire+verify: `0.08 us/cycle` (2/2 PASS).
  - `UF-19` receipt redactor: `1.68 us/line` (2/2 PASS).
  - `AF-30` partial-ASR target binder: `2.07 us/turn` (2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies.

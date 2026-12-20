# CircuitPaw Pilot / windows-mcp-rs v0.78.0 Release Status (Build 6678)

Status: Pre-bump candidate awaiting independent review (`v0.78.0`, Build `6678`).

## Summary of Changes

0. **Cycle 13 Review Wiring & Hardening Closure (`companion/Speech.swift`, `companion/Controller.swift`, `phone/Tests/SpeechSequenceChecks.swift`, `src/pilot/moves.rs`, `src/pilot/recovery.rs`, `src/pilot/barge_in.rs`, `src/pilot/video_cadence.rs`, `src/pilot/macro_miner.rs`)**
   - Wired live `UF-16` TTS playback lifecycle (`PilotVoiceReply` using `AVSpeechSynthesizer` + delegate, `PilotSpeech.notifyTtsStarted`/`notifyTtsEnded`, `onCutTts`, and `onBargeIn` -> `HUD.pulseBargeIn`) end-to-end in `companion/Speech.swift` and `companion/Controller.swift`, using one aligned monotonic audio-stream timebase (`advanceClock(to: Double(samples)/fmt.sampleRate)`) matching `turn.end` (verified in `phone/Tests/SpeechSequenceChecks.swift`).
   - Wired real observed frontmost app lookup (`crate::mac::sys::frontmost_app_name_cg()` via `Moves::with_app_probe`) into `src/pilot/moves.rs` whenever `expected_app` is known from `open <App>`, so `FocusHijack` genuinely triggers in live blocks (`af23_real_frontmost_app_mismatch_triggers_focus_hijack_in_live_block`).
   - Hardened `src/pilot/recovery.rs` `classify_move_failure` with ASCII word-boundary `COMMIT_WORDS` adding `rm`, `erase`, `transfer`, `wire`, `approve`, and `overwrite` without false positives on `"Format"` or `"Reply to Sender"`; enabled leading control-word `0 ms` pierce (`"stop open Safari"`) while keeping mid-sentence echo (`"I won't stop"`) suppressed in both `src/pilot/barge_in.rs` and `companion/Speech.swift`; replaced raw multiplies with `saturating_mul` in `src/pilot/video_cadence.rs`; rejected double-encoded `%252e` and `%255c` in `src/pilot/macro_miner.rs` `SlotKind::UrlPath`.

1. **UF-17 -- iPhone `PilotHands` & Apple Watch Bi-Directional Quick-Control Handoff (`src/pilot/phone_mirror.rs`, `src/ui.rs`, `src/main.rs`, `companion/PhoneBridge.swift`)**
   - Upgraded pure-std `#![forbid(unsafe_code)]` `src/pilot/phone_mirror.rs` with `RemoteControlGate` (`Stop`, `Pause`, `Resume`, `Undo`, `QuickSteer`, `ConfirmCountdown`), enforcing `0 ms` emergency `Stop` supremacy ignoring epoch/seq lag, per-device monotonic `cmd_seq` + `session_epoch` replay deduplication with LRU device eviction, strictly increasing `advance_session_epoch`, fail-closed `ConfirmCountdown` rejecting wrong `hold_id`, zero `sent_ms == 0`, stale `> 5 s`, and future clock-skew bypass (`sent_ms > now_ms + 2 s`, e.g. `u64::MAX`), control-char-free `<= 160`-char `QuickSteer`, and `<= 256 B` JSON acks.
   - Exposed authenticated `POST /ui/phone-command` behind `ui::local_only` + `check_ui_auth` in `src/main.rs` and `src/ui.rs` (wiring `ConfirmCountdown` live to `hold::confirm_remote()` + `apply_control_action(..., "resume")` and never defaulting `sent_ms == 0`), surfaced `phone_remote_gate` in `GET /ui/diagnostics`, and wired matching `PhoneRemoteCommandGuard` + `handleRemoteQuickCommand` in `companion/PhoneBridge.swift`.

2. **AF-25 -- Safe Multi-Step Batch Coalescer & Zero-Noise AX View Compactor (`src/pilot/batch_coalesce.rs`, `src/pilot/ax_compact.rs`, `src/agent.rs`, `src/tools.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/batch_coalesce.rs` fusing safe adjacent `Move+Click+Type(+Return)` and same-direction `Scroll` steps while preserving 1-to-1 ordered `covered_call_ids`, `name`/`target_name`, ASCII word-boundary `BARRIER_WORDS` (keeping `"Reply to Sender"` distinct from `"Send Email"`), strict `ChatOrCompose` non-Return-fuse safety, and strict fail-closed bailout whenever any step carries cross-computer or DAG/routing/conditional metadata (`computer`, `depends_on`, `save_as`, `lock`, `target_window`, `on_error`, `when`, `if`, `timeout`); wired live into `src/agent.rs::run_batch_inner` via optional `coalesce: true` (zero MCP tool/schema renames).
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/ax_compact.rs` dropping empty AX wrapper chrome (`AXGroup`, `AXScrollArea`, `AXSplitGroup`, `AXSeparator`, `AXUnknown`, `AXGenericElement`) while preserving `100%` of BOTH `[id:N]` and `#N` handles and applying whitespace-bounded role aliasing (keeping `"AXButtonGroup"` verbatim); wired live into `src/tools.rs` `Snapshot` via optional `compact: true`.

3. **AF-26 -- Dynamic Cross-Provider Circuit-Breaker & Zero-Bias Auto-Escalation Router (`src/pilot/provider_router.rs`, `src/pilot/efficiency.rs`, `src/pilot/mod.rs`, `src/ui.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/provider_router.rs` bridging Local `Holo-Pilot-4B` <-> OpenAI / Claude / Gemini with zero cloud-vendor bias (equalized `2000 ms` cold-start cloud EWMAs + objective latency/quota/health scoring), strict safe-only promoted local fast-path, immediate `429`/`529`/timeout failover feeding plain-English `switch_reason` directly into `efficiency::record_turn_efficiency` (removing `#[allow(dead_code)]`), single-flight `HalfOpen { probe_in_flight }` anti-thundering-herd probing, and fail-closed `AllUnavailable { earliest_reopen_ms }`.
   - Wired live into `src/pilot/mod.rs` (`provider_route` / `provider_feedback`) and `src/ui.rs::diagnostics` (`"provider_router"`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1336 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`1011 passed; 0 failed; 5 ignored`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift`: PASS on both private and public repos (aligned audio-stream clock, leading control-word pierce vs mid-sentence echo, `onCutTts` + `onBargeIn` callbacks, `UF-14` + `UF-16`).
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): compiled cleanly on both private and public repos (0 errors, 0 new warnings).
- **Live Isolated HTTP Smoke Checks (port 8194)**:
  - `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`.
  - Remote unauth `POST /ui/phone-command` (`X-Forwarded-For`): `HTTP 403`.
  - Auth loopback `POST /ui/phone-command`: `cmd_seq=1 undo` -> `HTTP 200 {"ok":true,"seq":1,"status":"undo_queued"}`; duplicate `cmd_seq=1 undo` replay -> `HTTP 200 {"ok":false,"seq":1,"status":"duplicate_or_replayed_seq"}`; control-char `quick_steer` -> `HTTP 200 {"ok":false,"seq":2,"status":"control_chars_in_steer"}`; `confirm_countdown` with `sent_ms=0` -> `HTTP 200 {"ok":false,"seq":1,"status":"missing_sent_ms_for_confirm"}`; fresh `confirm_countdown` -> `HTTP 200 {"ok":true,"seq":2,"status":"countdown_confirmed"}`; non-increasing `advance_epoch` -> `HTTP 400`; stale-epoch emergency `stop` -> `HTTP 200 {"ok":true,"seq":0,"status":"stopped"}`.
  - Auth loopback `GET /ui/diagnostics`: `provider_router` (`providers=4`), `phone_remote_gate` (`tracked_devices=1`, `epoch=1`).
  - `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); zero stray debug servers.
- **Measured Optimized (`-O`) Benchmarks (`black_box`, 50,000 iterations each)**:
  - `UF-17` remote control gate: `0.12 us/pkt` (2/2 PASS).
  - `AF-25` AX compactor: `1.46 us/outline` (2/2 PASS).
  - `AF-26` provider circuit router: `0.008 us/route` (2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies.

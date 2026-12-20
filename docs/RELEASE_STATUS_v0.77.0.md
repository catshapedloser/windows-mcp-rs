# CircuitPaw Pilot / windows-mcp-rs v0.77.0 Release Status (Build 6677)

Status: Pre-bump candidate awaiting independent review (`v0.77.0`, Build `6677`).

## Summary of Changes

0. **Cycle 12 Review Hardening & Live Wiring Closure (`src/effect.rs`, `src/pilot/macro_miner.rs`, `src/pilot/routes.rs`, `src/pilot/replay_trace.rs`, `src/pilot/mod.rs`, `src/ui.rs`)**
   - Removed all staging `#[allow(dead_code)]` annotations across `effect.rs::Baseline::verify_with_contract`, `macro_miner.rs` (`quarantine_on_drift`, `instantiate_zero_token`, `macros`), and `replay_trace.rs::ReplayTrace::from_zero_token_plan`, wiring each path live:
     - `effect.rs::Baseline::verify` now routes directly through `verify_with_contract`.
     - `routes.rs::quarantine_by_anchor` now calls `macro_miner::quarantine_macros_for_app` on anchor drift.
     - `src/pilot/mod.rs` (`replay_goal` with `macro-<id>` + optional `args`) now calls `macro_miner::try_instantiate_macro` and `replay_trace::ReplayTrace::from_zero_token_plan`, preserving fail-closed irreversible confirmation gating.
     - `src/ui.rs::diagnostics` now exposes `"distilled_macros": crate::pilot::macro_miner::active_macro_count()`.
   - Fixed `macro_miner::record_verified_transitions` via `transitions_to_observed_steps`: `type`/`fill` transitions now extract `"val:"`-tagged payloads or emit unique per-run placeholders (`{{slot_<seq>_<idx>}}`) so they distill into parameterized `ParamBinding::Slot` bindings instead of freezing window signatures as literal constants (`record_verified_transitions_distills_type_into_runtime_slot_not_signature`).
   - Hardened `SlotKind::UrlPath` validation in `macro_miner.rs::validate_slot_arg` to reject case-insensitive percent-encoded path traversal variants (`%2e%2e`, `%2e.`, `.%2e`, `%5c`) alongside raw `..` and `\` (`url_path_rejects_percent_encoded_traversal_variants`).

1. **AF-23 -- Structured Mid-Block Mistake-Recovery Planner & Self-Healing Ladder (`src/pilot/recovery.rs`, `src/pilot/moves.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/recovery.rs` (`MidBlockRecoveryPlanner`, `classify_move_failure`, `RecoveryPlan::to_hint_line`) implementing deterministic mid-block recovery before burning a cloud LLM turn.
   - Enforces the hard safety invariant: `SafetyClass::Committing` ALWAYS halts fail-closed (`IrreversibleDivergence -> HaltForUser`) across every verb; prioritizes `FocusHijack` before `UnexpectedModal` so `Escape` or `Cmd+Z` never fires into a foreign app; supports `ScrollIntoView` for off-screen targets, bounded `<= 2` taboo-free spiral probes on reversible no-effect clicks, and immediate `A->B->A` oscillation escalation.
   - Wired live into `src/pilot/moves.rs` (`Log.recovery` + `Log.recovery_note` + `report()`), halting committing unconfirmed/failed actions fail-closed (`log.held = true`) while surfacing structured recovery hints on reversible failures (`af23_committing_failure_halts_for_user_while_reversible_failure_plans_recovery`).

2. **UF-16 -- Full-Duplex Acoustic Echo Guard & Instant Mid-Speech Barge-In HUD (`src/pilot/barge_in.rs`, `src/pilot/speech_stitch.rs`, `src/pilot/live_stream.rs`, `src/pilot/live_stream_ws.rs`, `companion/Speech.swift`, `phone/Tests/SpeechSequenceChecks.swift`, `companion/HUD.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/barge_in.rs` (`AcousticBargeInGuard`, `BargeInDecision`) suppressing `>= 0.65` token-overlap speaker TTS bleed during playback and a `350 ms` reverb tail (`f32::NAN`-safe RMS ratio guard) without VoiceProcessingIO music ducking.
   - Guarantees `0 ms` instant pierce on emergency/control commands (`stop`, `pause`, `wait`, `cancel`, `undo`, `actually`, `no wait`) even if TTS spoke `"stop"`, while cutting TTS on genuine human mid-speech barge-in (`keep_reversible_context: true`, `"Listening..."`).
   - Wired across `speech_stitch.rs` (`on_mic_transcript_with_echo_guard`), `live_stream.rs` (`FullDuplexSession::on_guarded_mic_transcript`), `live_stream_ws.rs` (`--verify-live-ws` selftest), `companion/Speech.swift` (`AcousticEchoGuard` + `SpeechSequence.deliverGuarded` live in `PilotSpeech.run`), `phone/Tests/SpeechSequenceChecks.swift`, and `companion/HUD.swift` (`PilotHUD.pulseBargeIn` using strictly Pip's `.pilotSky` Liquid Glass palette; zero yellow/amber/orange, zero `NSAlert`).

3. **AF-24 -- Adaptive-FPS Gated Keyframe & Token-Budget Video Streamer (`src/pilot/video_cadence.rs`, `src/pilot/live_stream.rs`, `src/pilot/live_stream_ws.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/video_cadence.rs` (`AdaptiveVideoCadence`, `MotionTier`, `FrameSignal`, `CadenceDecision`) scaling perception cadence from `0 fps` (`Idle` / `SkipSpinnerNoise`) to `2 fps` dirty crops (`ActiveUi`) to `4 fps` (`DynamicScene`) under a rolling 60 s vision token budget across Gemini Live, OpenAI Realtime, and Local Holo4.
   - Enforces hard `privacy_blanked -> DropPrivacyBlanked` (`0` bytes/tokens emitted even when `force_keyframe == true`), spinner-only immunity, and `>= 55%` scene-cut / turn-boundary keyframes with a `200 ms` anti-spam guard.
   - Wired live into `FullDuplexSession::evaluate_video_cadence` (`src/pilot/live_stream.rs`) and RFC 6455 loopback verification (`src/pilot/live_stream_ws.rs`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1327 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`1003 passed; 0 failed; 5 ignored`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift`: PASS on both private and public repos (continuations, `UF-14` stitch, `UF-16` echo guard, `Float.nan` safety, `0 ms` stop pierce, `350 ms` reverb tail).
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): compiled cleanly on both private and public repos (0 errors, 0 new warnings).
- **Live CLI & Isolated HTTP Smoke Checks (port 8194)**:
  - Live `--verify-live-ws`: `rfc6455=true`, `auth_header_verified=true`, `secret_leaked=false`, `cadence_privacy_dropped=true`, `cadence_spinner_skipped=true`, `cadence_tier="ActiveUi"`, `cadence_savings_pct=93.8`, `barge_in_echo_suppressed=true`, `barge_in_stop_pierced=true`, `frames_exchanged=400`, `elapsed_ms=25.11`, `avg_us_per_frame=62.8`.
  - Live `--spoke-status`: `grade="HEALTHY"`, `hub_connected=true`.
  - Live `--local-models`: valid JSON (`savings_pill="Local | Ready for free local runs"`).
  - Isolated HTTP `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`; unauthenticated remote `GET /ui/spoke` & `GET /ui/local-models` (`X-Forwarded-For`): `HTTP 403`; authenticated loopback `GET /ui/local-models`: `HTTP 200`; authenticated loopback `GET /ui/diagnostics`: `distilled_macros=0`; `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); zero stray debug servers.
- **Measured Optimized (`-O`) Benchmarks (`black_box`, 50,000 iterations each)**:
  - `AF-23` mid-block recovery planner: `0.19 us/plan` (3/3 PASS).
  - `UF-16` acoustic echo guard: `0.31 us/check` (2/2 PASS).
  - `AF-24` adaptive video cadence: `0.004 us/frame` (`99.4%` tokens saved, 2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies.

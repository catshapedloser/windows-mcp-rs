# CircuitPaw Pilot / `windows-mcp-rs` v0.71.0 Release Status

Date: 2026-12-20
Release: `v0.71.0` (Build `6671`), merged to public `main` after independent review PASS (pre-bump SHAs private `face9024`, public `3bfa54bd`)
Base: `81e0122a` (`v0.70.1` on public `windows-mcp-rs` `main`) / `55351aa0` (private `release/v0.70.0`, Build `6670`)

## Summary of Changes

1. **`AF-12` Cross-Run App State Map & Composable Route Stitching (`src/pilot/routes.rs`, `src/pilot/habit.rs`, `src/pilot/codex.rs`, `src/pilot/mod.rs`)**:
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/routes.rs` (`SafetyClass`, `RouteEdge`, `RecordedTransition`, `StitchedPlan`, `AppRouteGraph`, atomic `0600` persistence via `save_0600`/`load_or_empty`, and `global_routes()`).
   - Learns directed `(app, from_sig) --[action + anchor + SafetyClass]--> to_sig` edges strictly from verified `Succeeded` runs (zero self-loops, zero failed runs), composes novel `Prefix(Run A) + Suffix(Run B)` routes via deterministic reliability-ordered BFS (`stitch_route`), flags any `Committing` step fail-closed via `requires_confirm_at`, and quarantines stale edges immediately on first replay miss (`report_replay_failure` / `quarantine_by_anchor`).
   - Wired live into `src/pilot/habit.rs::close()` (records verified transitions on clean job completion), `src/pilot/habit.rs::miss()` (auto-quarantines edges on replay miss), and `src/pilot/codex.rs::Link::enqueue()` (prepends concise `[RouteHint: ...]` when a verified stitched path matches the warm target app and utterance, zero new MCP tools).
2. **`UF-09` iPhone Duo, Dynamic Island `HandsPill` & Apple Watch Goal/Fleet/Undo Mirror + `LiveActivityCoalescer` (`src/pilot/phone_mirror.rs`, `src/pilot/mod.rs`, `phone/Shared/PilotLink.swift`, `companion/PhoneBridge.swift`, `phone/Pill/Shared.swift`, `phone/Pill/Widget.swift`, `phone/PilotRemote/HandsPill.swift`, `phone/PilotRemote/Controls.swift`, `phone/Watch/PilotWatchApp.swift`)**:
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/phone_mirror.rs` (`PillPhase`, `PhoneMirrorState`, `LiveActivityCoalescer`) enforcing a strict `<= 512 B` ActivityKit payload ceiling (8x below iOS's 4 KB limit), `<= 1 Hz` coalescing on noisy `Working` updates, and `0 ms` immediate bypass on urgent `Paused`/`Holding`/`Stopped` transitions; attached compact `phone_mirror` payloads to `goal_progress` packets in `src/pilot/mod.rs`.
   - Added backward-compatible optional mirror fields (`goalStep`, `goalTotal`, `pauseReason`, `canUndo`, `fleetOk`, `fleetWarn`, `.paused` phase, `UndoHands` intent) across `RemoteStatus`, `PhoneBridge.swift`, `HandsAttributes.ContentState`, `Widget.swift`, `HandsPill.swift`, `Controls.swift` (`MachineBar` trans-palette badge), and `PilotWatchApp.swift` (`"paused"` + `Resume` + optional `Undo`), strictly in Pip's trans palette (`Ink.sky`/`Ink.lilac`/`Ink.petal` and `Tone.sky`/`Tone.lilac`/`Tone.petal`, zero yellow/amber, zero breaking wire changes for Duo 6638).
3. **`AF-14` Credential-Isolated Full-Duplex Bidirectional WebSocket Transport Driver (`src/pilot/live_stream_ws.rs`, `src/main.rs`)**:
   - Added cross-platform `#![forbid(unsafe_code)]` `src/pilot/live_stream_ws.rs` built strictly on existing `tungstenite` (`Cargo.toml`, zero new crates).
   - Enforces NOCA #3 credential isolation (`IsolatedCredential` rejects raw `sk-`/`AIza`/`ghp_`/`Bearer ` or non-`UPPER_SNAKE_CASE` inputs, resolves secrets strictly inside the RFC 6455 HTTP Upgrade header builder for `x-goog-api-key` or `Authorization: Bearer ...`, and never emits secrets into wire frames, logs, or error strings).
   - Multiplexes JSON `Setup`, `AudioChunk`, `VideoDelta`, `BargeInCancel`, `ServerToken`, and `ServerCancelled` frames over real RFC 6455 WebSocket connections with bounded exponential reconnect backoff (`250 ms -> 16 s`), and exposes `--verify-live-ws [cycles]` in `src/main.rs` for real loopback RFC 6455 smoke & RTT verification (zero faked cloud calls).

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.71.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (`0` warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`1,284 passed; 0 failed; 8 ignored`**, `+7` new Cycle 7 tests).
  - Swift macOS Companion (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`): PASS (`0` errors, `0` new warnings).
  - iOS/Watch Swift files (`swiftc -parse phone/Pill/{Shared,Widget}.swift phone/PilotRemote/{HandsPill,Controls}.swift phone/Watch/PilotWatchApp.swift`): PASS (`SYNTAX_PARSE_OK`, syntax-only on macOS host).
- Public `windows-mcp-rs` (`release/v0.71.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (`0` warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`956 passed; 0 failed; 5 ignored`**, `12.07s`, `+7` new Cycle 7 tests).
  - Swift macOS Companion compile + iOS/Watch `swiftc -parse`: PASS (`0` errors, `0` new warnings).
- Live Mac mini Verification & Real RFC 6455 Loopback Selftest:
  - Compiled binary `--verify-live-ws 200`: PASS (`rfc6455=true`, `auth_header_verified=true`, `secret_leaked=false`, `cycles=200`, `frames_exchanged=400`, `elapsed_ms=36.63`, **`avg_us_per_frame=91.6 us`**).
  - Isolated HTTP port `8198` (`PILOT_STATE_DIR`): PASS (`/hub/status` `accessibility=true, screen_recording=true`, `TOOL_COUNT=25` exact spoke parity, `0` stray debug servers remaining).
- Live Mac mini Hardware Benchmarks (`rustc --edition 2021 -O`):
  - `AF-12` `stitch_route` (`106`-edge graph, `100,000` runs): `100,000/100,000` stitched -> **`0.78 us/stitch`**.
  - `UF-09` `LiveActivityCoalescer` (`100,000` 10 Hz ticks -> `10,000` 1 Hz pushes): extreme 2,000-char payload clamped to **`267 B` (`<= 512 B`)**, **`0.27 us/tick`**.
- Public Diff Audit: `added_lines=1319`, `non_ascii=0`, `leaks=0`, `swift_amber=0`.
- Untested in this local pass:
  - Windows and Linux native compile/test for Cycle 7 Rust modules (`routes.rs`, `phone_mirror.rs`, `live_stream_ws.rs`; verified by Tri-OS GitHub Actions on tag push).
  - Full iOS/watchOS Xcode archive build and physical iPhone Dynamic Island / Apple Watch live rendering (iOS/Watch Swift files verified via `swiftc -parse` syntax check on macOS host; macOS Companion + `PilotLink.swift` + `PhoneBridge.swift` full-compiled cleanly).
  - Live external cloud WebSocket handshake against Gemini Live / OpenAI Realtime production endpoints (handshake auth isolation + RFC 6455 framing verified against real loopback RFC 6455 server without faked cloud calls).

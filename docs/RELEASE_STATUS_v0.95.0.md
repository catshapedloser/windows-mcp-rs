# CircuitPaw Pilot v0.95.0 (Build 6697) Release Status

## Summary

v0.95.0 ships four verified upgrades attacking the highest-impact vision, full-duplex voice, and storage bottlenecks measured during v0.94.0:

1. **Higher-Resolution 4K Local Vision (`--image-max-tokens 1024 -> 2048` in `src/pilot/local/flags.rs:9`):**
   - Raises `SERVER_ARGS` `--image-max-tokens` from `1024` to `2048` based on real Apple M5 Pro Metal 4 A/B measurements showing a `+12.5 pt` 4K `ScreenSpot-Pro` 2-look accuracy jump (`25/40 -> 30/40`) with lower per-item latency (`4,895 ms -> 4,371 ms/item`).
   - Verified by unit test `test_v095_server_args_image_max_tokens_2048` and surfaced in `warm_supervisor_status_json()` (`server_args`).

2. **Fail-Closed Unchanged-Screen Vision Grounding Cache (`src/pilot/ground_cache.rs`, `src/pilot/local/mod.rs`, `src/pilot/privacy_shield.rs`, `src/pilot/zero_gap.rs`):**
   - Added `ExactFrameGroundCache` keyed strictly by `(image_bytes_sha256, target_prompt, pair_source_id, kv_epoch, focus_epoch)` using Pilot's zero-dependency FIPS SHA-256 engine. Stores only short coordinate replies (never raw image bytes).
   - Wired directly into live warm-supervisor vision probing (`run_probe_turn_on_endpoint`), with optional vision-only empty-prompt bypass (`prompt: ""`) to skip redundant text generation turns on pure grounding calls.
   - Any 1-byte pixel diff, target change, model swap, KV epoch advance, focus hijack (`bump_ground_fence_epoch()`), warm supervisor teardown, or `POST /ui/privacy-wipe` (`ground_cache_wiped` counter in `WipeCounters`) fails closed and flushes cached entries to `0`.

3. **Full-Duplex `live_stream.rs` Wire Protocol Fixes + `< 10 ms` Local Voice Barge-In Fence (`src/pilot/live_stream.rs`, `src/pilot/zero_gap.rs`, `src/tools.rs`, `src/ui.rs`):**
   - Stripped the invalid top-level `"route"` key from `GeminiLive` and `OpenAiRealtime` `setup_payload()` wire frames (kept sanitized route metadata on `route_metadata()`).
   - Added Gemini Live `realtimeInputConfig.activityHandling: "START_OF_ACTIVITY_INTERRUPTS"` plus `serverContent.interrupted` playback-flush handling in `FullDuplexSession::on_server_event()`.
   - Upgraded OpenAI Realtime `turn_detection` to `"semantic_vad"` (`eagerness` + `interrupt_response: true`) and added `conversation.item.truncate(audio_end_ms)` + `response.cancel` wire framing on `input_audio_buffer.speech_started`.
   - Added `voice_barge_in_epoch` (`FenceMismatch::VoiceBargeIn`) to `zero_gap::PreconditionFence` and wired local voice onset (`POST /ui/voice` `kind: "vad_onset"`, Tier-0 `abort`/`pause`, and `FullDuplexSession` barge-in events) ahead of `powerd` (`awake::stay()`) and `game_shield` IPC in `src/tools.rs`, eliminating a `~12 ms` unconditional `NSWorkspace` IPC call on every `Batch` and halting `Batch(chunk_act=true)` locally in `6.23 ms` (`0` unsafe writes).

4. **Multi-Volume External Hot-Tier Discovery (`src/pilot/local_models.rs`):**
   - Upgraded hot-tier discovery from first-match single-root to `discover_hot_tier_roots_from()` + `resolve_verified_hot_tier_pair_across_roots()`, scanning ALL mounted `<vol>/Pilot-Models-Hot` and `<vol>/AI/Pilot-Models-Hot` roots until a cryptographically verified `pair_source_id` + SHA-256 match is found, failing closed to `"primary"` otherwise.

## Verification (Pre-Release Gate)

- **Rust Private default (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,220 passed; 0 failed; 7 ignored`.
- **Rust Private `--all-features` (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,341 passed; 0 failed; 8 ignored`.
- **Rust Public default (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,141 passed; 0 failed; 5 ignored`.
- **Rust `phone/Hands/mac`:** `21 + 41 passed; 0 failed` (`0` warnings).
- **Companion Swift WMO (Private & Public):** `0` errors, `0` new warnings (`4` pre-existing warnings unchanged).
- **MCP Tool Surface & Dependencies:** `TOOL_COUNT = 25` unchanged (zero tool/parameter renames), `0` new Cargo dependencies.
- **Pre-Bump Zero-GPU Live Proof (Part A):**
  - `/ui/diagnostics` `live_stream_setup_blueprints`: `GeminiLive` zero `"route"` + `START_OF_ACTIVITY_INTERRUPTS`; `OpenAiRealtime` zero `"route"` + `semantic_vad` + `interrupt_response: true`.
  - Universal `Cache-Control: no-store` on `403`, `422`, `400`, and `/ui/diagnostics`.
  - `POST /ui/voice` (`vad_onset`): `0.31 ms`; `Batch(chunk_act=true)` local voice barge-in abort: **`6.23 ms`** (`< 10 ms`, `0` unsafe writes); `resume` `0.36 ms` -> follow-up `Batch` `7.52 ms` PASS.
  - `--zero-gap-check`: `ok = true`, `fence_ns_per_check = 1.09 ns`, `voice_barge_tag = "voice_barge_in_local_abort"`.

## Explicitly Untested / Deferred

- Post-deploy live Metal 4 GPU proofs run immediately after signed install: live `llama-server` argv `--image-max-tokens 2048` verification, unchanged-screen `ExactFrameGroundCache` sub-ms hit vs 1-byte mutated-screen live re-ground + `POST /ui/privacy-wipe` flush (`0` entries), 20-step warm native-app + vision `RTC` race, live Track C (`10/10`), and live Track A-macOS (`macos_native`, `20/20`).
- Windows and Linux cross-platform release builds are verified by GitHub Actions Tri-OS workflows on tag `v0.95.0`.
- Physical iPhone install/XCTest, Apple Watch runtime, offline fleet hosts, and official Linux VM `OSWorld-Verified` benchmarks remain untested in this local pre-release pass.

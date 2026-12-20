# CircuitPaw Pilot / windows-mcp-rs v0.82.0 Release Status (Build 6682)

Status: Pending independent review (`v0.82.0` candidate, Build `6682`).

## Summary of Changes

0. **Cycle 17 Review Polish Closure (2/2: `src/pilot/browser_guard.rs`, `src/pilot/replay_healer.rs`)**
   - Upgraded `src/pilot/browser_guard.rs::is_sensitive_field_name` with ASCII identifier and camelCase/digit word-boundary splitting (`split_identifier_words`) for short tokens (`pin`, `ssn`, `cvv`) so non-sensitive names like `opinion`, `spinning`, `happiness`, and `shipping_lane` are not over-masked while `pin`, `user_pin`, `atm-pin`, `pinCode`, `userPin`, `PINCode`, `card_cvv`, `cvv2`, and `userSsn` mask cleanly to `<masked>`.
   - Upgraded `src/pilot/replay_healer.rs::try_heal_step` to explicitly return `HealOutcome::QuarantineCommittingDrift { reason: "undoable_target_replaced_by_committing_control" }` when an `Undoable` target is replaced in-place by a committing control without a safe unambiguous match.

1. **UF-21 -- Adaptive Quiet/Verbose Voice Pacing & Instant Confirmation Rhythm (`src/pilot/voice_pacing.rs`, `src/pilot/chime.rs`, `src/pilot/mod.rs`, `src/ui.rs`, `companion/Speech.swift`, `phone/Tests/SpeechSequenceChecks.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/voice_pacing.rs` implementing `VoicePacingArbiter` (`SilentChimeOnly` during rapid `< 4 s` command chains, `>= 175 wpm` fast tempo, active media, quiet focus mode, or `2.5 s` anti-nag cooldown; `TerseSpoken` clamped `<= 8` words with dangling trailing preposition/article trimming; unconditionally never-silenced `UrgentSpokenAlert` clamped `<= 16` words on `SafetyClass::Committing` countdowns, step failures, and ambiguities).
   - Wired live into `ChimeMachine::observe_with_pacing` (`src/pilot/chime.rs`), cross-OS `voice_pacing` wire dispatch (`src/pilot/mod.rs`), `GET /ui/diagnostics` (`voice_pacing`), and Swift `VoicePacingArbiter` on `SpeechSequence` (`companion/Speech.swift` + `phone/Tests/SpeechSequenceChecks.swift`, zero `NSAlert`, zero yellow/amber/orange).

2. **AF-33 -- Zero-Copy Dirty-Region Incremental OCR Map (`src/pilot/ocr_diff.rs`, `src/pilot/region_diff.rs`, `src/ocr.rs`, `src/privacy.rs`, `src/ui.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/ocr_diff.rs` combining cross-OS 8x8 BGRA tile FNV-1a hashing (`compute_tile_hashes_8x8`), `AF-17` `spinner_mask: u64` loader immunity (`0 ms` OCR on masked spinners), `16 px`-padded dirty crop planning (`<= 5%` area on single-control edits), exact box-intersection eviction before splicing fresh OCR boxes (zero ghost/duplicate text), `>= 45%` dirty-area and resize full-frame fallback, and immediate wipe with monotonic `captured_gen` async-race rejection on `privacy_blanked`.
   - Wired live into `src/pilot/region_diff.rs` (`dirty_rect_to_ocr_rect`, `apply_incremental_ocr_rgba`), Windows WinRT OCR (`src/ocr.rs::Ocr::recognize`), `src/privacy.rs` (`wipe_ephemeral_memory_in` / `set_zero_retention` / `toggle_zero_retention`), and `GET /ui/diagnostics` (`ocr_diff`).

3. **AF-34 -- Local GGUF KV-Prefix Warm-Slot Pinner & Verified Scorecard Integrity Loader (`src/pilot/local/slot_pin.rs`, `src/pilot/local_models.rs`, `src/pilot/local/mod.rs`, `src/pilot/privacy_shield.rs`, `src/privacy.rs`, `src/ui.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/local/slot_pin.rs` (zero external crates) providing O(1)-RAM 8 KB streaming FIPS 180-4 `Sha256Hasher` + `sha256_reader` + `sha256_file` (verified against NIST 1-block and 2-block vectors), constant-time `ct_eq_hex` GGUF provenance verification (`verify_gguf_provenance`, `verify_gguf_file_against_scorecard`) blocking truncated/corrupted/swapped/sub-bar checkpoints fail-closed before `llama-server` boots, and affinity-pinned `KvSlotPinner` (`(lane_id, prefix_hash) -> id_slot`, shared-prefix cross-lane reuse, never evicts `in_flight` slots, per-slot `needs_kv_reset` sending `cache_prompt: false` once after `flush_all()`).
   - Wired live into `src/pilot/local_models.rs` (`verify_model_file_before_boot`, `integrity_verified`, `provenance_status`, `kv_slots` on `--local-models` and `GET /ui/local-models`), `src/pilot/local/mod.rs` (pre-boot integrity check + `Drop`-guarded `SlotLeaseGuard` attaching `id_slot`/`cache_prompt` to `llama-server` requests), cross-OS `kv_slot_acquire`/`kv_slot_release` (`src/pilot/mod.rs`), `POST /ui/privacy-wipe` (`kv_slots_flushed` in `privacy_shield.rs` + `flush_global_kv_slots()`), and `GET /ui/diagnostics` (`local_kv_slots`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1363 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`1038 passed; 0 failed; 5 ignored`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift` (including `UF-21 voice pacing`): PASS on both private and public repos.
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): compiled cleanly on both private and public repos (0 errors, 0 new warnings).
- **Live Isolated HTTP & CLI Smoke Checks (port 8194)**:
  - `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names).
  - `--local-models` & `GET /ui/local-models` with pinned GGUF fixtures: verified GGUF -> `verified_sha256` (`selectable=true`), tampered GGUF -> `rejected:gguf_sha256_mismatch` (`selectable=false`), `kv_slots.slot_count=2`.
  - Remote unauth (`X-Forwarded-For`) `GET /ui/local-models` -> `HTTP 403`; `POST /ui/privacy-wipe` -> `HTTP 403`.
  - Loopback `GET /ui/diagnostics`: `voice_pacing` (`rapid_chain_ms=4000`), `ocr_diff` (`pad_px=16, full_fallback_pct=45`), `local_kv_slots` (`slot_count=2, flush_count=0`).
  - Loopback `POST /ui/privacy-wipe` `{}`: `HTTP 200`, `kv_slots_flushed=2`, `preserved_goal_checkpoints=true`, durable `checkpoints/goal-c18.json` preserved on disk; post-wipe `GET /ui/diagnostics` confirmed `local_kv_slots.flush_count=1`, `pending_kv_resets=2`, and `ocr_diff.generation=2`.
  - Zero stray debug servers (`STRAY_DEBUG_SERVERS=NONE`).
- **Measured Optimized (`-O`) Benchmarks (`black_box`, 50,000 iterations each)**:
  - `UF-21` voice pacing arbiter: `0.002 us/check` (2/2 PASS).
  - `AF-33` dirty-region OCR planner: `0.057 us/frame` (2/2 PASS).
  - `AF-34` KV slot pin+release: `0.003 us/turn` (2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies.

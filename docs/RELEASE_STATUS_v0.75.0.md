# CircuitPaw Pilot / windows-mcp-rs v0.75.0 Release Status (Build 6675)

Status: Pre-bump candidate awaiting independent `@verifier [review]` (`v0.75.0`, Build `6675`).

## Summary of Changes

0. **Cycle 10 Review Polish (`src/browser.rs`, `src/pilot/spoke_status.rs`, `src/main.rs`)**
   - `src/browser.rs`: tightened `normalize_volatile_time_key` (`is_colon_time`) to require 2-digit segments after the first colon so aspect ratios like `16:9` remain intact while timestamps like `2:05` and `14:21:05` still normalize to `<TIME>` (with regression test).
   - `src/pilot/spoke_status.rs`, `src/main.rs`: added bounded (`<= 150 ms`) pure-std loopback `probe_local_hub_health(port, timeout_ms)` and wired `--spoke-status` to read the configured local port read-only (default `8000`) and probe the live Hub health endpoint so running Hubs report `grade="HEALTHY"` and `hub_connected=true`.

1. **AF-20 -- Local Visual Grounding Reranker & dHash Tile-Verified Zero-Crop Cache (`src/pilot/ground_cache.rs`, `src/pilot/local/aim.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/ground_cache.rs` implementing `VisualGroundCache` (`9x8` luma dHash `Hamming <= 4`, `energy >= 96` rejecting uniform blank backgrounds, auto-eviction on stale layout shift), word-boundary-safe `label_similarity` (blocking mid-word collisions like `"Add"` vs `"Address"`), and `rerank_after_first_look` (`score >= 0.78`, `margin >= 0.25`).
   - Wired `rerank_or_crop` and `label_similarity` into `src/pilot/local/aim.rs` to eliminate slow 2nd VLM `2x` crop calls on unambiguous AX/OCR boxes while preserving `2x` zoom fallback for dense twins and unlabeled canvas/toolbar icons (zero new Cargo dependencies, zero new MCP tools).

2. **UF-14 -- Zero-Cut Continuous Voice Stitcher & Syntactic Continuation Guard (`src/pilot/speech_stitch.rs`, `companion/Speech.swift`, `phone/Tests/SpeechSequenceChecks.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/speech_stitch.rs` (`ZeroCutVoiceStitcher`) mirroring the continuation and breath-split stitching contract in Rust.
   - Upgraded `SpeechSequence` in `companion/Speech.swift`: expanded `needsObject` (+17 bare transitive verbs while keeping `"send"`, `"go"`, `"stop"`, `"close"`, `"scroll"` stand-alone), expanded `links` (`top`, `first`, `next`, `last`, `every`), added `<= 0.90 s` post-dispatch breath-split continuation stitching under the original phrase ID, and guaranteed `0 ms` instant control commands (`stop`, `cancel`, `pause`, `undo`, `resume`) clear buffered state immediately.
   - Extended `phone/Tests/SpeechSequenceChecks.swift` with `UF-14` regression checks and executed it live on macOS.

3. **UF-13 -- Completed Goal Receipt & One-Click Zero-Token Replay Drawer (`src/pilot/goal_store.rs`, `src/pilot/mod.rs`, `companion/GoalTimeline.swift`, `companion/Controller.swift`)**
   - Extended `GoalStore` on both SQLite (`macos`) and JSONL (`linux`/`windows`) backends with `list_finished_goals`, `build_recent_goal_drawer`, `recent_completed_drawer`, `is_safe_goal_id`, and `is_safe_reveal_path` (fail-closed against `..` traversal and relative paths, hidden when `has_active_goal == true`, capped `<= 5` rows `<= 56` chars, gating `can_zero_token_replay` strictly to complete `succeeded` goals with verified `ReplayTrace` JSONL files and preserving `replay_needs_countdown` on irreversible steps).
   - Attached idle-only `recent_goals` to `goal_progress_packet()` and added fail-closed `replay_goal` handling in `src/pilot/mod.rs`.
   - Added an idle-only collapsible Recent Receipts drawer with 1-tap `Replay (0 tok)` buttons in `companion/GoalTimeline.swift` and `companion/Controller.swift` using strictly Pip's Liquid Glass palette (`pilotSky`, `pilotViolet`, `pilotRose`, `pilotPale`, zero yellow/amber/orange, zero `NSAlert`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1311 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`987 passed; 0 failed; 5 ignored`).
- **Swift Tests & Companion Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`)**:
  - `phone/Tests/SpeechSequenceChecks.swift` (with `UF-14` stitch checks): PASS on both private and public repos.
  - Private and public Companion WMO targets compiled cleanly (0 errors, 0 new warnings).
- **Live CLI & Isolated HTTP Smoke Checks (port 8196)**:
  - Live `--spoke-status` against running Hub (port `8000`): `grade="HEALTHY"`, `hub_connected=true`, `tray_tooltip="CircuitPaw Pilot v0.74.0 [HEALTHY] | Ready"` (`<= 120` chars), `can_show_tray=false`.
  - Isolated HTTP `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`; unauthenticated remote `GET /ui/spoke` (`X-Forwarded-For`): `HTTP 403`; authenticated loopback `GET /ui/spoke`: `HTTP 200`; `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); `STRAY_DEBUG_SERVERS=NONE`.
- **Measured Optimized (`-O`) Benchmarks**:
  - `AF-20` `VisualGroundCache::lookup_verified` (200,000 lookups): `50.0 ns/lookup`.
  - `AF-20` `rerank_after_first_look` (100,000 reranks): `0.47 us/rerank`.
  - `UF-14` `ZeroCutVoiceStitcher` (50,000 breath-split pairs): `0.54 us/event`.
  - `UF-13` `build_recent_goal_drawer` (50,000 projections): `1.24 us/project`.
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, zero new Cargo dependencies, all test filenames NTFS-safe.

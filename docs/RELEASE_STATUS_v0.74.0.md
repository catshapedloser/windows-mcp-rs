# CircuitPaw Pilot / windows-mcp-rs v0.74.0 Release Status (Pre-Bump Candidate)

Status: Pre-bump candidate on branch `release/v0.74.0` (awaiting independent read-only review before bumping version to `0.74.0` / Build `6674` and tagging `v0.74.0`).

## Summary of Changes

0. **Cycle 9 Review Hardening (`src/pilot/moves.rs`, `src/mac/tools.rs`)**
   - `src/pilot/moves.rs`: made System-2 shadow backpatching strictly fail-closed before commit barriers -- if a proven mismatch backpatch `fill` returns `Err(why)`, the commit line is held and `log.failed` is set so the stale wrong value never sends (with async regression test `failed_shadow_backpatch_holds_commit_barrier_so_wrong_value_never_sends`).
   - `src/mac/tools.rs`: upgraded `ActionEffectVerifier::probe_delta` (`SHORTCUT_SETTLE`) to hash live zero-copy `VisionRing::latest_arc_if_fresh(500)` pixels via `hash_bgra_tiles_8x8` instead of a scalar frame sequence, unlocking full blinking-caret masking and early settle speedup on shortcut waits too.

1. **AF-18 -- Variable-Order N-Gram Next-Step Anticipator & Strictly-Free Pre-Aim Cache (`src/pilot/anticipator.rs`, `src/pilot/routes.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/anticipator.rs` implementing a variable-order (`1..=3`) longest-match-first n-gram predictor with exponential recency decay, miss rejection penalty, strict higher-order ownership (refusing contaminated cross-branch backoff after misses or ambiguity), and sticky `Committing` permanence emitting strictly read-only `PrefetchFree` hints (zero speculative mutations, zero new MCP tools).
   - Wired live verified transitions from `src/pilot/routes.rs::record_verified_run` into `global_anticipator()`.

2. **AF-19 -- CDP Transparent Auto-Launch Healing & Clock-Masked Per-Tab Semantic DOM Delta (`src/browser.rs`)**
   - Added `CdpAutoLaunchGuard` (15 s cooldown, `auto_launch: false` opt-out, entry actions `open`/`navigate`/`tabs`/`smart_read`/`read`/`form_inspect` only) to transparently launch the dedicated automation profile on port `9223` once on first cold-start offline hit and retry seamlessly.
   - Added `normalize_volatile_time_key` (masking `HH:MM[:SS]` clocks and `<N>s/m/h ago` / `<N> sec/min/hr ago` timestamps while preserving `$12.50` prices, quantities, and `Page 2 of 3` counters), upgraded `compute_dom_diff`, and wired bounded 32-tab `PerTabDomCache` into `smart_read` (and `after_read`, with `diff: false` opt-out for full dumps; zero new MCP tools).

3. **UF-12 -- Cross-OS Windows & Linux Spoke Status, Self-Update Health & Tray Surface (`src/pilot/spoke_status.rs`, `src/main.rs`, `src/ui.rs`)**
   - Added pure-std cross-platform `#![forbid(unsafe_code)]` `src/pilot/spoke_status.rs` (`SpokeHealthCard`: `HEALTHY`/`UPDATE_READY`/`DEGRADED`, Win32 `NOTIFYICONDATAW`-safe `<= 120`-char tooltip, exact Windows/Linux/macOS repair commands, strict headless CI/service guard `can_show_tray == false`).
   - Exposed via `--spoke-status` JSON CLI and authenticated `GET /ui/spoke` (enforcing `check_ui_auth` + remote proxy rejection, zero secret leakage, zero new Cargo dependencies, zero new MCP tools).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1306 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`982 passed; 0 failed; 5 ignored`).
- **Swift Companion Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`)**:
  - Private and public Companion targets compiled cleanly (0 errors).
- **Live CLI & Isolated HTTP Smoke Checks (port 8197)**:
  - Live `--spoke-status`: returned valid JSON (`tray_tooltip <= 120` chars, `can_show_tray=false`).
  - Unauthenticated remote `GET /ui/spoke` (`X-Forwarded-For`): blocked cleanly (`HTTP 403`); authenticated `GET /ui/spoke`: `HTTP 200` with valid `SpokeHealthCard` JSON.
  - Isolated HTTP `/health`: `ok`; `/hub/status`: `ok=true`, `accessibility=true`, `screen_recording=true`; `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); `0` stray debug servers.
- **Measured Optimized (`-O`) Benchmarks**:
  - `AF-18` n-gram anticipator (`black_box`, 50,000 predicts): `0.17 us/predict`.
  - `AF-19` 40-line clock-masked DOM diff (`black_box`, 5,000 diffs): `19.30 us/diff`, `95%` avg saved (`91%` saved on idle clock tick, `66%` saved on real price+status edit).
  - `UF-12` Windows tray tooltip: `101` chars (`<= 120` Win32 limit); headless CI/service `can_show_tray=false`.
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, zero new Cargo dependencies, all test filenames NTFS-safe.

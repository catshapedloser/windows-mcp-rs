# CircuitPaw Pilot / windows-mcp-rs v0.81.0 Release Status (Build 6681)

Status: Pending independent review (`v0.81.0` candidate, Build `6681`).

## Summary of Changes

0. **Cycle 16 Review Polish Closure (3/3: `src/pilot/efficiency.rs`, `companion/GoalTimeline.swift`)**
   - Hardened `src/pilot/efficiency.rs::redact_home_path` with a bounded loop so tokens with multiple home paths (such as colon- or semicolon-delimited `/Users/<name>` / `/home/<name>` / `C:\Users\<name>` lists) redact every occurrence.
   - Hardened `src/pilot/efficiency.rs::is_tailscale_or_ipv4` to strip `http://` / `https://` schemes and split on `/`, `?`, `#`, and `:` so URLs like `http://100.64.0.1:8000/status` redact cleanly to `<ip>`.
   - Tightened `sk-` detection in `src/pilot/efficiency.rs::is_secret_token` (`contains_sk_secret`) to require a token-start or non-alphanumeric boundary so words like `task-123` are preserved while `sk-secret99` and `key=sk-secret99` redact cleanly; hardened `WeeklyEfficiencyLedger::save_0600` to use PID + atomic sequence temp filenames to avoid concurrent temp-file collisions.
   - Added pure-Swift `GoalTimelinePanel.redactFallbackReceipt(_:)` in `companion/GoalTimeline.swift` so fallback receipt copies when `receiptMarkdown` is empty scrub secrets, `Bearer` tokens, emails, IPv4 URLs, home paths, and non-ASCII text before writing to the clipboard.

1. **UF-20 -- Live Privacy Shield Activity Counter & 1-Click Zero-Retention Panic Scrub Pill (`src/pilot/privacy_shield.rs`, `src/privacy.rs`, `src/pilot/mod.rs`, `src/main.rs`, `src/ui.rs`, `companion/SettingsPages.swift`, `companion/PrivacyPage.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/privacy_shield.rs` implementing a structurally zero-leak `PrivacyShieldLedger` (never stores or emits sensitive app or window names, only numeric counts and scrub sequence), strict Pip trans Liquid Glass palette tokens (`pilotSky` / `pilotViolet` / `pilotRose`, zero yellow/amber/orange), `<= 64`-char live status badge, `<= 68`-char scrub receipt line, and `execute_panic_scrub` wiping ephemeral RAM buffers (vision ring, speculative prewarm cache, voice buffers, steer queue, OCR cache) while preserving durable Goal Mode checkpoints by default (`include_checkpoints == false`).
   - Refactored `src/privacy.rs` with `wipe_ephemeral_memory_in(..., include_checkpoints)` (delegated by `wipe_all_memory_in` with `true`), wired live `record_redaction`, `is_system_clipboard_concealed`, `set_zero_retention`, and `toggle_zero_retention` counters into `privacy_shield`, and exposed local-only `GET /ui/privacy-status` and `POST /ui/privacy-wipe` (`#[serde(deny_unknown_fields)]`, `Cache-Control: no-store`) plus `"privacy_shield_pill"` in `GET /ui/diagnostics`.
   - Upgraded `companion/PrivacyPage.swift` with a compact Privacy Shield counter pill and 1-click `Scrub RAM` button (zero `NSAlert`, strict Pip palette, throttled loopback polling via `DevicesPage.configuredHubPort()`).

2. **AF-31 -- Semantic-Diff Deterministic Replay Self-Healer (`src/pilot/replay_healer.rs`, `src/pilot/replay_trace.rs`, `src/pilot/macro_miner.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/replay_healer.rs` rescuing zero-token replays across minor UI layout/label drift using exact canonical role match, `f32::is_finite` NaN coordinate guards, word-boundary token Jaccard, neighbor landmark overlap, spatial proximity, and optional 64-bit dHash Hamming bonus (`score >= 0.78`, `margin >= 0.22`) within a hard per-run heal budget (`<= 2` default, clamped `1..=3`).
   - Enforced strict committing safety walls: never auto-heals `SafetyClass::Committing` steps or any word-boundary `COMMIT_WORDS` label (expected or candidate), immediately returning `QuarantineCommittingDrift`; wired live into `LiteReplayRunner::replay_with_self_heal` (`src/pilot/replay_trace.rs`) and `MacroLibrary::resolve_drifted_step` (`src/pilot/macro_miner.rs`, auto-quarantining macros on committing or failed heals).

3. **AF-32 -- Multi-Tab Browser Identity & Form-Integrity Guard (`src/pilot/browser_guard.rs`, `src/browser.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/browser_guard.rs` enforcing strict `OriginKey::parse_strict` (case-insensitive `http`/`https`, IPv6 `[::1]` support; rejects `javascript:`, `data:`, `file:`, `@` userinfo spoofs, and subdomain spoofs), exact `(tab_id, OriginKey)` checks via `verify_tab_identity`, and post-fill readback verification via `verify_form_fill_integrity` detecting `value_truncated`, `value_cleared_by_page`, `value_mismatch`, and `missing_required_value` while masking password and sensitive-named fields (`password`, `passwd`, `secret`, `token`, `api_key`, `apikey`, `cvv`, `ssn`, `pin` -> `<masked>`).
   - Wired optional `expected_tab_id` / `expected_url` / `expected_origin` preflight tab guards into `Browser` `click`, `fill`, and `form_fill` in `src/browser.rs` (zero schema breaks), upgraded `__wmcp.formFill` report metadata (`kind`, `type`, `required`), masked sensitive `OK` readbacks to `<masked>`, and failed closed on form-integrity defects.

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1355 passed; 0 failed; 8 ignored`).
  - Public repo: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo build` PASS (0 warnings), `cargo test` PASS (`1030 passed; 0 failed; 5 ignored`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift`: PASS on both private and public repos.
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): compiled cleanly on both private and public repos (0 errors, 0 new warnings).
- **Live Isolated HTTP & CLI Smoke Checks (port 8194)**:
  - Remote unauth (`X-Forwarded-For`) `GET /ui/privacy-status` -> `HTTP 403`; `POST /ui/privacy-wipe` -> `HTTP 403`.
  - Loopback `POST /ui/privacy-wipe` unknown field (`{"unknown_field":true}`) -> `HTTP 422` (`deny_unknown_fields`).
  - Loopback `GET /ui/privacy-status`: `HTTP 200`, `cache-control: no-store`, `palette="pilotSky"`, `badge_line="Shield Active | 0f blanked | 0 scrubs"` (zero sensitive app names).
  - Loopback `POST /ui/privacy-wipe` `{}`: `HTTP 200`, `cache-control: no-store`, `scrub_seq=1`, `preserved_goal_checkpoints=true`, `checkpoints_wiped=0`, `summary_line="Scrub #1: cleared 1 RAM items (goals kept)"`, durable `checkpoints/goal-smoke.json` preserved on disk.
  - Loopback `GET /ui/diagnostics`: `privacy_shield_pill.scrub_count == 1`.
  - `tools/list`: `TOOL_COUNT=25` (zero new MCP tool names); zero stray debug servers.
- **Measured Optimized (`-O`) Benchmarks (`black_box`)**:
  - `UF-20` privacy shield snapshot (50,000 iters): `0.06 us/snap` (2/2 PASS).
  - `AF-31` 20-control replay self-healer (25,000 iters): `6.07 us/heal` (2/2 PASS).
  - `AF-32` browser origin guard (50,000 iters): `0.192 us/check` (2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies.

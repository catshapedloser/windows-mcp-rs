# CircuitPaw Pilot / `windows-mcp-rs` v0.65.0 Release Status (Candidate)

Date: 2026-12-19
Branch: `release/v0.65.0` (candidate pending independent review before version bump, push, tag, and live deploy)
Base: `79e74bb` (public `windows-mcp-rs` `main`) / `d7870b0` (private `fable/operator-path`, Build `6663`)

## Summary of Changes

1. **Wave 18 MCP tool-description trims (`src/mcp.rs`, `src/mac/mod.rs`)**: strings only, zero tool or parameter renames, keeping 25 spoke tools (and 26 in hub mode with `Computers`) untouched so client "Always allow" approvals never reset. Removed contradictory macOS Accessibility-tree text from `Screenshot`.
   - Measured live on isolated port `8197` against installed Build `6662`: `26,564 B` (`~6,641` est. tokens) -> `21,571 B` (`~5,393` est. tokens), saving **`4,993 B` (`18.8%`, `~1,248` est. tokens per round trip)**.
   - Largest reductions: `Batch` `3,656 B -> 2,035 B` (`-44.3%`), `Snapshot` `2,285 B -> 1,121 B` (`-50.9%`), `Browser` `2,641 B -> 2,084 B` (`-21.1%`), `Type` `1,365 B -> 1,058 B` (`-22.5%`).
2. **Phone runner `frameID` digit-stripping fix (`phone/Hands/Runner/Screen.swift`, `phone/Hands/ChangeTest/ClockTest.swift`, `build-clock.sh`)**: replaced blanket digit dropping (which collided pages, dates, keypads, and alarm buttons) with `View.frameKey(kind:name:)`, masking only clock/timer patterns inside non-interactive `text` labels. Prebuilt `ClockTest.app` binary omitted from git. Verified standalone with macOS `swiftc` (`14/14` assertions passing). Real iPhone re-check remains untested in this release pass.
3. **`watch` act-line verb (`src/pilot/moves.rs`, `src/pilot/chime.rs`, `src/pilot/eagerness.rs`, `src/pilot/operator.rs`)**: wired previously unused `chime.rs` and `eagerness.rs` into a new `watch [gone] WORDS SECONDS [low|medium|high]` act-line verb (zero new MCP tool names). Uses `ChimeMachine` debounce/one-shot/cooldown and `eagerness::wait_ms` polling cadence, canceling cleanly on new owner words.
4. **Verified harvested module integrations (with real Mac mini benchmarks)**:
   - `src/pilot/local/ax_compact.rs`: compacts AX container wrappers, default attrs, indentation, duplicate static lines, and coords while preserving 100% of `[id:N]` handles, headers, and URLs (with safe fallback to `strip_coords`). Benchmarked on realistic 40-row outline: `17,395 B` raw -> `15,795 B` `bare()` -> `2,794 B` compacted (`-83.9%` vs raw, `-82.3%` vs `bare()`, `handles_ok=true`).
   - `src/pilot/local/coalesce.rs`: wired into `translate.rs::act()`, sharing `DELETES`/`SENDS` as single source of truth, fusing safe adjacent `Type` chunks and same-direction `Scroll` calls while emitting a `"Merged into previous step."` `role="tool"` reply for every absorbed `tool_call_id` (preserving strict OpenAI/`llama-server` jinja protocol validity) and preserving `Countdown`, `Screenshot`, and send/delete barriers.
   - `src/pilot/region_diff.rs`: standalone, benchmarked click-ROI-first tiled RGBA8 region-diff library module with full-frame fallback (not yet wired into live capture). Benchmarked (`-O`, tile=32, stride=4): 1080p `65 us` full -> `2 us` ROI hit (`32.5x` faster, `69 us` fallback); 4K `400 us` full -> `2 us` ROI hit (`200.0x` faster, `460 us` fallback).
   - Rejected `pilot_spotlight_search_gate.rs` after testing against `tools/spoken_requests*.tsv` (`82/150`, `43/120`, `42/120` with `4/64` trap false positives vs `task_outcome.rs` `0/64` traps); kept its `command a` truncation lesson as a permanent regression test in `src/pilot/task_outcome.rs`.
   - Six unverified `idea_*.rs` drafts from `:45 ideas` remain excluded from public `windows-mcp-rs`.
5. **Forensic audit fixes across local runtime, router, picker, and client scoping**:
   - `src/pilot/picker.rs` + `picker_tables.rs`: removed hardcoded two-vendor `STRONGEST = ["claude-opus", "gemini-4-neon"]` bias in favor of dynamic `capability_rank` and token-boundary tier-key selection across all providers (no substring misfires on `prompt`/`profile`); added `control_with_catalog` helper (not yet swapped at caller sites) so future catalog IDs resolve without prefix lock-in.
   - `src/pilot/local/mod.rs` + `pick.rs` + `aim.rs`: restored `cache_prompt: false` on one-shot `aim::question()` crops; moved `llama.log`/`llama.pid` from relative CWD into `config_dir()`; aborted prior in-flight request before overwriting `flight`; added arbitrary `.gguf` + `mmproj*.gguf` discovery in `PILOT_LOCAL_MODEL` and expanded `pick.rs` accepted quants (`q4_k_m`, `q5_k_m`, `iq4_xs`, `q6_k`, `q8_0`); added `PILOT_LOCAL_THINKING` opt-in and `"medium"` effort listing; added `what` parameter to `Mark`/`Stamp`/`Scene` schemas on the private branch (public `translate.rs` exposes `Mark` only).
   - `src/pilot/holo_router.rs` + `tools/holo_router_weights.json` (private branch): replaced substring `contains()` checks with ASCII word-boundary matching (`Finder`, `sender`, `saved` no longer misfire), added `in_text_input_context` (`focused_is_text_input`), aligned destructive verbs with `translate.rs::{DELETES, SENDS}`, and disabled `pure_annotation` across any punctuation or clause break (`",", ";", ".", "?", "!"`, `and`/`then`/`also`/`while`/`after`/`before`/`but`/`or`).
   - `src/pilot/codex.rs`: skip `moves.idle().await` on non-screen tools (`PowerShell`, `FileSystem`, `DisplayInventory`, `Process`, `Clipboard`); pass `diff: "auto"` on unfinished continuation `Snapshot`.
   - `src/agent.rs`: ported `resolve_target_ref_rect_in` client-scoped `#N` lookup to public repo; added TTL auto-expiry regression test to `src/pilot/aside.rs`.
   - `src/pilot/task_outcome.rs`: ported polite wrappers (`i'd like you to`, `i would like you to`) and added `command a` / search-trap regression test.
   - `dist/install-mac.sh` & `scripts/package-pilot.sh` (private branch): synced SemVer pre-release `ver_ge()` fix and `CARGO_TARGET_DIR` forwarding for `phone/Hands/mac` from `v0.64.0`.

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.65.0`): `RUSTFLAGS="-D warnings" cargo check --tests` PASS (0 warnings); full `RUST_TEST_THREADS=1 cargo test` PASS (`1,228 passed; 0 failed; 8 ignored`, pre-hardening); post-hardening `-D warnings` check PASS + focused suite PASS (`54 passed; 0 failed; 1 ignored`, `1,237` total).
- Public `windows-mcp-rs` (`release/v0.65.0`): `RUSTFLAGS="-D warnings" cargo check --tests` PASS (0 warnings); full `RUST_TEST_THREADS=1 cargo test` PASS (`895 passed; 0 failed; 5 ignored`, pre-hardening); post-hardening `-D warnings` check PASS + focused suite PASS (`42 passed; 0 failed; 0 ignored`, `901` total).
- Standalone Swift `Screen.frameKey` check: PASS (`14/14` assertions).
- `bash -n` on `dist/install-mac.sh` & `scripts/package-pilot.sh`: PASS; BSD `awk` `ver_ge()` tests: PASS (`10/10`).
- Live isolated HTTP `tools/list` parity check (port `8197`): PASS (`25` tools exact frozen set, `21,571 B`, `-4,993 B` vs Build `6662`).
- Untested in this pass: live `llama-server` Holo4 KV-prefix churn benchmark (handled by separate Colab/local evaluation), Windows/Linux native execution (verified on GitHub Actions upon tag push), and physical iPhone/Watch live tests.

## Post-Review Rollout Checklist

- Awaiting independent verifier PASS, then bump version to `0.65.0` (Build `6664`), push branches + tag `v0.65.0`, watch Tri-OS `build-and-release`, back up and re-sign the macOS app (preserving signing authority and bundled phone runner), update online hub and Windows nodes (preserving existing hub auth configuration), and record exact update command (`bash ~/.mac-mcp/install-mac.sh --update`) for any offline macOS node.

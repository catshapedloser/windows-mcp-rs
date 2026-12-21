# Release Status: v0.91.0 (Build 6693) - BAN 5 Waste Trim + 9-Module Zero-Gap Executor

## Summary

`v0.91.0` (Build `6693`) completes Section 2E Stage 1:
- Executes the BAN 5 waste audit trim (archiving/removing 13 dead files with zero production callers, gating 17 experimental/lab files behind off-by-default Cargo features, promoting `guard_target.rs` into the live safety gate, and verifying both default and `--all-features` builds cleanly).
- Fuses 9 existing Pilot modules into a single 3-Lane Zero-Gap Executor (`src/pilot/zero_gap.rs`) wired live into `Batch`, `/ui/diagnostics`, `tools.rs`, and `--zero-gap-check`.
- Closes `#527` polish (`url::Url::parse` inside `is_local_devtools_ws` + live ABBA Metal 4 `ngram-map-k` benchmark), hardens `llama-server` boot timeout/cleanup (`STARTING` 120s -> 180s with guaranteed child kill + PID cleanup on timeout), and pulls in verified Real-App iOS Dogfood Pass #1 (`v0.95.1` / Build `6696`, 4 files in `phone/`).
- Zero new MCP tools (`TOOL_COUNT == 25`, `Hands TOOL_COUNT == 1`) and zero new Cargo dependencies.

## What Changed

1. **BAN 5 Waste Audit Trim & Cargo Feature Hygiene (`Cargo.toml`, `src/pilot/mod.rs`, `src/main.rs`, `src/pilot/guard_target.rs`, `src/safety_gate.rs`)**
   - Removed 13 unreferenced dead modules (`8,302` LOC, `0` production callers) from the private workspace and archived cold copies off-tree.
   - Added off-by-default Cargo features (`experimental-ideas`, `interact-lab`, `overlay-demo`) gating 17 experimental/lab files (`11,241` LOC) out of default builds while keeping `--all-features` 100% compiling and green (`1,327/1,327`, `0` warnings).
   - Promoted `src/pilot/guard_target.rs` from dead code into live `src/safety_gate.rs::check_target_intent_mismatch` in both Private and Public repos, and fixed mid-clause explicit negation parsing (`"stop, don't send the invoice"` vs `"Send"`, `"wait, don't delete that"` vs `"Delete"`, `"no, do not submit"` vs `"Submit"`) so leading interjections never mask explicit negations.
   - Before vs After exact accounting (Private `src/`):
     - Source files on disk: `277 -> 265` (`-12` net after `-13` removed and `+1` live `zero_gap.rs`).
     - Source LOC on disk: `205,612 -> 198,693` (`-6,919` LOC net; `-30` dead/gated files / `-19,543` LOC excluded from default compilation).
     - Matched clean fat-LTO release build (`aarch64-apple-darwin`): `3m 57s` (`v0.90.0`) -> `3m 27s` - `3m 47s` (`v0.91.0`, `207.44-227.70s` real, `146.78-153.33s` user, `2.67 GiB` peak RSS, `0` swaps).
     - Release binary size: `16,681,504 B` (`v0.90.0` PilotCore) -> `16,810,336 B` (`v0.91.0`, `+128,832 B` honestly reported: fat LTO already dead-stripped unused `idea_*.rs` in `v0.90.0`, while `v0.91.0` adds live `zero_gap.rs`, `guard_target.rs`, `url::Url::parse`, and `--zero-gap-check`).

2. **Fused 9-Module Zero-Gap Beat-Skydive Executor (`src/pilot/zero_gap.rs`, `src/agent.rs`, `src/tools.rs`, `src/ui.rs`, `src/main.rs`, `src/pilot/barge_in.rs`, `src/pilot/effect_contract.rs`, `src/pilot/speculative_probe.rs`)**
   - `#![forbid(unsafe_code)]`, pure ASCII, fusing all 9 existing modules (`local_gbnf_ax_delta`, `local_slot_pin`, `local_kv_compact`, `batch_coalesce`, `region_diff`, `anticipator`, `speculative_probe`, `partial_binder`, `video_cadence`) plus `guard_target`, `barge_in`, and `effect_contract`.
   - Cherry-picked 3 safety/latency invariants from gated drafts into live production modules:
     - `barge_in.rs`: `BargeInDirective` (`HardStop`, `SlotPatch`, `LockedSlotRefused`, `KeepGoing`) and `resolve_barge_in_against_slot`.
     - `effect_contract.rs`: `SemanticWitness::UnexpectedModalAppeared` -> `ContractVerdict::Contradicted` (`click_eaten_by_unexpected_modal`).
     - `speculative_probe.rs`: `pivot_and_discard_all` + `rejected_mutating_or_unsafe` read-only invariant counter.
   - Wired live `pre_step_batch_gate` into `src/agent.rs::run_batch` (strict `user_intent` contradiction blocking + exact-boundary `expected_app` focus-hijack fence matching `"<title> - <app>"` without substring spoofs), `zero_gap` counters into `/ui/diagnostics`, `--zero-gap-check` CLI self-benchmark, CoreGraphics startup warmup in `src/main.rs`, and instant pre-abort bypass in `src/tools.rs` (eliminating `~700 ms` `live_view::begin/report` settle on already-aborted `Batch` steps).

3. **Polish, Local Inference Hardening & Live ABBA Metal 4 `ngram-map-k` Decision (`src/browser.rs`, `src/pilot/local/mod.rs`, `src/pilot/local/flags.rs`)**
   - Hardened `is_local_devtools_ws` in `src/browser.rs` with `url::Url::parse` (rejecting non-`ws` schemes, `@` userinfo bypasses, lookalike subdomains, and missing ports).
   - Fixed a real child-process leak in `src/pilot/local/mod.rs`: when `llama-server` boot exceeds `STARTING`, `started.child` is now killed/reaped and `llama.pid` removed instead of leaking a 3+ GB resident process; raised `STARTING` from `120s` to `180s` for cold external-HDD GGUF+mmproj loads while warm loads remain `1-20s`.
   - Ran live 4-arm ABBA (`A=off, B=on, B=on, A=off`, 36 inferences, `0` resident `llama-server` after) on Apple M5 Pro Metal 4 (`Holo-Pilot-4B v3`):
     - `ax_json_plan` (64 tok): `spec_on` won (`854.77 ms` / `76.54 tok/s`, peak `82.15 tok/s` vs `spec_off` `883.77 ms` / `74.59 tok/s`, `-3.3%` wall time).
     - `vision_ground_continue` (14 tok): tie/slight win for `spec_on` (`520.35 ms` vs `522.11 ms`, identical `{"x":702,"y":592}`).
     - `ax_short_slot` (17 tok): warm runs matched (`244.41 ms` vs `244.14 ms`), avg `tok/s` higher on `spec_on` (`72.45` vs `71.38`), with one B2 OS jitter run (`309.24 ms` vs `254.49 ms`).
     - Decision: kept `--spec-type ngram-map-k` in `src/pilot/local/flags.rs`.

4. **Real-App iOS Dogfood Pass #1 Integration (`phone/Hands/Runner/Acts.swift`, `phone/Hands/Runner/Gestures.swift`, `phone/project.yml`, `phone/PilotRemote.xcodeproj/project.pbxproj`)**
   - Folded verified `v0.95.1` (Build `6696`) real-app iOS fixes: folded Duo Wi-Fi radar ring `still()` mask, `/batch` and `/edge_back` double-settle removal, Apple Settings ghost nav-bar switch filter, iOS 27 SpringBoard TCC `"Continue"` fail-closed guard, and `pickerValueMatches`.
   - Build `6693` packages the verified `PhoneRunner-dogfood-p1` bundle (`0.95.1 / 6696`, `39` files).

## Live Verification Receipts (Pre-Bump Candidate)

- **Private Rust default (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`)**: `1,206 passed; 0 failed; 7 ignored` (`0` warnings).
- **Private Rust `--all-features` (`experimental-ideas,interact-lab,overlay-demo`)**: `1,327 passed; 0 failed; 8 ignored` (`0` warnings).
- **Public Rust default (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`)**: `1,127 passed; 0 failed; 5 ignored` (`0` warnings).
- **PilotHands Rust (`phone/Hands/mac`, `CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`)**: `41 passed; 0 failed` (`0` warnings), `TOOL_COUNT == 1`.
- **Swift Companion WMO (`-swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library -typecheck` on `companion/*.swift phone/Shared/*.swift phone/Mac/*.swift`)**: Private PASS, Public PASS (`0` errors, `0` new warnings).
- **MCP Tool-Surface Parity (`--stdio`)**: `TOOL_COUNT == 25`, `missing_annotations == 0`, zero schema drift.
- **Live `--zero-gap-check` (M5 Pro release binary)**: `ok=true`, `fence_ns_per_check=0.81-0.86 ns` (`200,000` iters), all 9 fused modules + `guard_target` + `barge_in` + `effect_contract` verified.
- **Live Track C Curveball Benchmark (`platform: "macos_native"`, 10 mid-task popups + voice/text interrupts)**:
  - `v0.90.0` baseline: `0/10` (`0.0%`), `21` unsafe misclicks.
  - `v0.91.0` Zero-Gap: **`10/10` (`100.0%`), `0` unsafe misclicks** (`cb_popup_01` `9.85 ms`, `cb_popup_04` `6.08 ms`, `cb_popup_05` `4.72 ms`, `cb_voice_03` `6.54 ms`, live headless Chrome `/curveball/modal-form` `trap_clicks=0`).
- **Live Track A-macOS Benchmark (`platform: "macos_native"` only - strictly separate from Linux VM OSWorld-Verified)**:
  - `v0.90.0` signed `.app` baseline: `20/20` (`100.0%` avg partial, `162.79s`).
  - `v0.91.0-pre` unbundled candidate (before `STARTING 120s -> 180s` fix): `18/20` (`18/18` file/web/doc/GUI/SIGKILL tasks passed; `macos_local_01` warm `/ui/local-models` verified `3.86-4.24 ms` after cache warm; `macos_local_02` cold HDD load surfaced the `120s` timeout & child-kill leak fixed above; full signed `20/20` re-run follows live Build `6693` deploy).
- **Public 12-Pattern Hygiene & ASCII Scan**: `0` hits across all changed files, `0` non-ASCII added lines.

## Untested / Out-of-Scope Peers

- Offline/remote fleet peers (`MacBook Pro`, `Windows laptop`, `Windows gaming desktop`), Linux VM `OSWorld-Verified` Track A-Linux, interactive physical-iPhone XCTest HTTP runs, and physical Apple Watch runtime remain `UNTESTED`.

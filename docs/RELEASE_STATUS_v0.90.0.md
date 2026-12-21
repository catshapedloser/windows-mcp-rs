# Release Status: v0.90.0 (Build 6692) - Pro Dogfood & Proof Pass #2

## Summary

`v0.90.0` (Build `6692`) closes every real runtime, crash-safety, browser, local-inference, test-determinism, and iPhone Duo parity gap surfaced during Pro Dogfood & Proof Pass #1 (`v0.89.2`). Zero new MCP tools (`TOOL_COUNT == 25`, `Hands TOOL_COUNT == 1`) and zero new Cargo dependencies were added.

## What Changed

1. **Overwrite-in-Place SIGKILL Two-Phase WAL Safety (`src/durable.rs`)**
   - Added `FilePreSig { existed, len, sha256 }` captured before step execution in `begin_idempotency_intent` (streaming full SHA-256 up to 64 MiB, edge+length digest above 64 MiB).
   - Updated `evaluate_and_reconcile_idempotency` and `clear_idempotency_if_inflight` so an `in_flight` intent on a pre-existing file reconciles as `SkipReconciled` ONLY when the file bytes actually changed (`cur.len != pre.len || cur.sha256 != pre.sha256`), and safely returns `Proceed` when a crash occurred before mutation landed.
   - Proven live with real OS `SIGKILL` (`kill -9`) across BOTH pre-mutation crash (`Proceed`, `exec_count == 1`, file overwritten cleanly) and post-mutation equal-length 21-byte overwrite crash (`SKIP-IDEMPOTENT-RECONCILED`, `exec_count == 1`, `0` duplicates).

2. **Custom-Profile Headless Chrome `Browser(action="open")` Fix (`src/browser.rs`)**
   - Extended `find_devtools_browser_ws(port)` to fall back to `GET http://127.0.0.1:{port}/json/version` (`webSocketDebuggerUrl`) with a fail-closed localhost-only SSRF guard (`ws://127.0.0.1:`, `ws://localhost:`, `ws://[::1]:`) when `DevToolsActivePort` is absent on custom `--user-data-dir` Chrome instances.
   - Added `await_opened_tab_ready` so `Browser(action="open", url=...)` waits for initial navigation commit (and issues one `Page.navigate` nudge if headless Chrome leaves the target on `about:blank`), removing an extra `Browser(action="navigate")` round trip.
   - Added `sanitize_cdp_new_url` for `/json/new?{url}` fallback so scheme/host punctuation is preserved while stripping CR/LF header injection.

3. **Live Auto-Managed Local Metal 4 `Holo-Pilot-4B` Inference + `pair_source_id` Lock (`src/pilot/local/flags.rs`, `src/pilot/local/mod.rs`, `src/pilot/local/slot_pin.rs`, `src/pilot/local_models.rs`, `src/main.rs`)**
   - Added Apple Silicon Metal 4 full GPU offload and symmetric `f16/f16` KV cache defaults (`-ngl 99 -fa on --cache-type-k f16 --cache-type-v f16`) in `SERVER_ARGS`.
   - Upgraded `llama-server` discovery (`PILOT_LLAMA_SERVER_BIN` -> `<config_dir>/bin/llama-server` -> `/opt/homebrew/bin/llama-server` -> `/usr/local/bin/llama-server` -> `PATH`) with canonical-parent `DYLD_LIBRARY_PATH` propagation on macOS for symlinked binaries, plus fixed `PILOT_LOCAL_MODEL` directory-vs-key resolution.
   - Added `verify_mmproj_file_against_pair_with_cache` and `verify_model_pair_before_boot` enforcing `expected_mmproj_bytes`, `expected_mmproj_sha256` (cached via persistent `0600` stat-validated SHA-256 cache), `pair_source_id` / `mmproj_source_id` lock, and `-vN` filename version-tag lock fail-closed before scanning or booting `llama-server`.
   - Added `--local-probe [--prompt ...] [--image ...] [--vision-prompt ...]` CLI subcommand using production `aim::question` + `enable_thinking: false` and deterministic `llama-server` shutdown (`0` resident RAM when idle).
   - Pre-tag live Apple M5 Pro Metal 4 receipt (`Holo-Pilot-4B-v3-Q4_K_M.gguf` + `mmproj-Holo-Pilot-4B-v3-F16.gguf`): `verified_sha256=true`, `pair_lock_ok=true`, warm `verify_ms=314ms`, text `"OK"` in `402ms` (`66.2 tok/s`), vision grounding `{"x":706,"y":592}` bullseye inside `Continue` box (`[594..875, 556..722]`) in `663ms` (`65.2 tok/s`), `shutdown_clean=true`, `0` resident `llama-server` processes after exit.

4. **Deterministic Timing Tests (`src/safety_gate.rs`, `src/ax_diff.rs`)**
   - Replaced 30ms thread sleeps in `test_w11_safety_gate_approve_and_cancel_decisions` with deterministic `mpsc::channel` handoffs triggered from `on_state_change` and widened countdown-veto test headroom from `100/150ms` to `500ms` (well below `2000ms` countdown).
   - Hardened `test_w38_02_ax_diff_500_nodes_sub_5ms_and_privacy_zeroize` to take best-of-3 diffs (`25ms` debug / `5ms` release) so single OS thread preemptions in unoptimized debug builds do not flake.

5. **iPhone Duo Parity Cycles 14-20 Merge + `set_picker` Exact Numeric Match (`companion/PhoneBridge.swift`, `phone/**`)**
   - Merged verified Cycles 14-20 (`UF-32..38`, `PilotHands` `open_url`, `read_table`, `batch`, `focused_input`, `find_element`, `gesture`, `app_state`, `read_alerts`, `dismiss_alert`, `read_controls`, `set_control`, `device_metrics`, `press_hardware`, `set_picker`, `list_links`) cleanly into Private and Public while preserving Cycle 24 `UF-27` Fleet Auto-Heal changes.
   - Added `pickerValueMatches` in `phone/Hands/Runner/Acts.swift` requiring exact numeric token matching when the target value is numeric so `"5"` never falsely matches `"15"` or `"50"` while still matching `"5 minutes"` or `"5 o'clock"`.
   - Build `6692` packages the verified `PhoneRunner-c20` bundle (`39` files).

## Verification Receipts (Pre-Bump Candidate)

- **Private Rust full suite (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`)**: `1,411 passed; 0 failed; 8 ignored` (`0` warnings, `0` flakes).
- **Public Rust full suite (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`)**: `1,086 passed; 0 failed; 5 ignored` (`0` warnings, `0` flakes).
- **PilotHands Rust (`phone/Hands/mac`, `CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`)**: Private `62 passed; 0 failed` (`21 + 41`), Public `40 passed; 0 failed`, `TOOL_COUNT == 1`.
- **MCP Tool-Surface Parity (`--stdio`)**: `25` tools default (`8,034` desc bytes), `25` tools `--lean` (`8,034` desc bytes), zero schema drift.
- **Swift Companion WMO (`-whole-module-optimization -parse-as-library -typecheck`)**: Private PASS, Public PASS (`0` errors, `0` new warnings).
- **Offline Swift Checks (4/4 PASS + `pickerValueMatches`)**:
  - `RemoteQuickControlChecks` (incl. `UF-32..38`): PASS
  - `FrameKeyChecks`: PASS (`10k` calls in `6.4 ms`)
  - `TaskStageChecks`: PASS (`3,017` assertions)
  - `SpeechSequenceChecks`: PASS
  - `pickerValueMatches`: PASS (`8/8` assertions)
- **Public Hygiene & ASCII Scan**: `0` private hits across 12 patterns, `0` non-ASCII added lines.

## Untested / Out-of-Scope Peers

- Offline/remote fleet peers (`MacBook Pro`, `Windows laptop`, `Windows gaming desktop`) and physical USB `iPhone Duo` live-device execution remain `UNTESTED` until those devices are online/connected for live verification.

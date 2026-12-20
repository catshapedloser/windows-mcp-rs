# CircuitPaw Pilot / windows-mcp-rs v0.83.0 Release Status (Build 6683)

Status: Pre-bump release candidate ready for independent review (`v0.83.0`, Build `6683`).

## Summary of Changes

0. **P0.0 -- MCP Client-Gated `_meta` Hints & Antigravity 25-Tool Parity Fix (`src/client.rs`, `src/mcp.rs`)**
   - Removed `tool["_meta"]["antigravity/alwaysLoad"]` completely so Antigravity receives all 25 spoke tools (including `App`, `Snapshot`, `Click`, `Type`, `Shortcut`, and `Batch`) without dropping any core tool from its active tool registry.
   - Gated `anthropic/alwaysLoad` (6 core desktop tools) and `anthropic/maxResultSizeChars` (`Snapshot`, `Scrape`) strictly to Claude/Anthropic MCP sessions identified via `initialize.params.clientInfo.name` (`is_anthropic_client_name` on `Client.anthropic_client`) or HTTP `User-Agent`, preserving O(1) `Bytes` response caching for both client families (`cached_tools_list_bytes_for_client`).
   - Verified live on both `PilotCore --stdio` Unix-socket relay and HTTP `/mcp`: `antigravity` receives 25 tools with 0 `alwaysLoad` keys; `claude-code` / `Claude Desktop` receives 25 tools with 6 `anthropic/alwaysLoad` keys and 0 `antigravity/alwaysLoad` keys.

1. **P0.A/B/C -- macOS Occluded Electron Background Scroll, Click, MultiSelect & Deep `AXWebArea` Fixes (`src/mac/ax.rs`, `src/mac/input.rs`, `src/mac/tools.rs`)**
   - `src/mac/ax.rs`: added `plan_ax_scrollbar_next` so stale/read-only/pinned outer Electron `AXScrollBar` (`AXValue == 1.0` scrolling down or `0.0` scrolling up) never short-circuits as `Ok("AXScrollBar (already at the end)")` and verifies post-set movement before returning `Ok`, falling through cleanly to `CGEventPostToPid` wheel delivery. Added `enable_app_ax` and `element_in_window_at` (never falls back to system-wide `element_at(x, y)` on occluded windows). Upgraded `walk_stacked_children` + `build_node` (`next_walk_depth`) so unnamed `AXGroup` / `AXGenericElement` wrapper nodes inside deep Electron `AXWebArea` trees pass through without burning structural `max_depth` (under a bounded cycle ceiling).
   - `src/mac/input.rs`: added `Addressed::for_target(pid, wid, at)`, `plan_scroll_chunks(amount, 10)`, `scroll_to_pid_window` (chunking large `wheel_times` clamped to `[-1000..=1000]` into bounded `<= 10`-notch impulses stamped to `window_handle` with `8 ms` pacing), and `click_to_pid_window`.
   - `src/mac/tools.rs`: wired explicit `window_handle` resolution + backing-store verification (`should_verify_scroll_window_backing`: `bg || front_pid != Some(pid)`) across `click()`, `scroll()`, and `multi_select()` (so same-app sibling-occluded background scrolls verify via `picture_of(window)` instead of throwing false `[FAILED: no_effect]`). Hardened `multi_select(background=true)` (`MultiSelectDispatch::BackgroundOnly`) to NEVER fall through to foreground HID `input::click_flags`.

2. **P0.1 -- Windows & macOS Installer Reliability Fixes (`dist/install-windows.ps1`, `dist/update-windows.ps1`, `dist/install-mac.sh`)**
   - Replaced invalid PowerShell 5.1 `-MultipleInstances StopExisting` / `'StopExisting'` with `-MultipleInstances IgnoreNew` + explicit `Stop-ScheduledTask` before `Start-ScheduledTask`, and launched the Windows self-restarting loop via hidden `run-server.ps1` (`-WindowStyle Hidden` with `call "$Exe"` quoting safety) to eliminate console flashes over fullscreen apps.
   - Added Rosetta-safe `host_arch()` in `dist/install-mac.sh` (`sysctl -in sysctl.proc_translated`) so Rosetta `x86_64` shells on Apple Silicon resolve `arm64` / `aarch64-apple-darwin`, plus an early `--join` self-join guard exiting cleanly if `JOIN_URL` matches the local Hub URL.

3. **Cycle 18 Review Polish Closure (2/2: `src/pilot/ocr_diff.rs`, `src/pilot/local_models.rs`)**
   - `src/pilot/ocr_diff.rs`: short-circuited `run_global_incremental_ocr` when `privacy_blanked == true` strictly BEFORE `compute_tile_hashes_8x8` (zero pixel reads or hashing on sensitive frames while wiping cached boxes and incrementing `privacy_drops`).
   - `src/pilot/local_models.rs`: added `verify_model_file_before_boot_with_strict` and optional `PILOT_STRICT_SCORECARD=1` fail-closed gate requiring a valid SHA-256 + byte-size pinned `scorecard.json` before boot while preserving default compatibility for unscored stock GGUF files.

4. **UF-22 -- Interactive Goal Step Editor & Mid-Run Constraint Injection (`src/pilot/goal_editor.rs`, `src/pilot/goal_compactor.rs`, `src/pilot/goal_store.rs`, `src/pilot/mod.rs`, `src/ui.rs`, `src/main.rs`, `companion/GoalTimeline.swift`, `companion/Controller.swift`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/goal_editor.rs` (`LiveGoalPlan`, `EditableStep`, `GoalEditOp`, `GoalEditOutcome`) allowing skip, edit, insert, reorder of pending steps and Zone 2 `[MID_RUN_CONSTRAINTS]` injection while keeping Zone 0 + Zone 1 100% byte-identical for KV-cache prefix reuse, enforcing sealed-step immutability, DAG dependency order, cascade-skip protection, and newline sanitization.
   - Wired `POST /ui/goal-edit` (`ui::local_only` + `check_ui_auth(..., true)`, `#[serde(deny_unknown_fields)]`, `Cache-Control: no-store`), `GET /ui/diagnostics` (`goal_editor`), cross-OS `"goal_edit"` wire dispatch, and inline `+ Rule` mid-run constraint input in `companion/GoalTimeline.swift` (strict Pip trans Liquid Glass palette, zero yellow/amber/orange, zero `NSAlert`).

5. **AF-35 -- Deterministic Spreadsheet Cell & Formula Semantic Verifier (`src/pilot/table_verifier.rs`, `src/pilot/effect_contract.rs`, `src/workbook/mod.rs`, `src/pilot/mod.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/table_verifier.rs` (`verify_table_edit`) catching formula clobbers, sparse deletion of formula cells, all 9 Excel formula errors (`#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `#NULL!`, `#SPILL!`, `#CALC!`), unintended neighbor mutations, row-count drift, and accounting negative equivalence (`($150.00)` == `-150`).
   - Wired into `effect_contract::verify_spreadsheet_contract`, `workbook::verify_sheet_cell_edits`, and cross-OS `"verify_table"` wire dispatch.

6. **AF-36 -- Voice-to-Action Latency Telemetry & Adaptive Endpointing Governor (`src/pilot/latency_governor.rs`, `src/pilot/eagerness.rs`, `src/pilot/speech_stitch.rs`, `src/pilot/mod.rs`, `src/ui.rs`)**
   - Added pure-std `#![forbid(unsafe_code)]` `src/pilot/latency_governor.rs` (`VoiceLatencyGovernor`, 240-sample bounded ring buffer, per-lane `ZeroTokenMacro`/`LocalModel`/`CloudModel` p50/p95 stats, outlier clock-jump rejection `> 60_000 ms`, AIMD tuning clamped strictly within `[450 ms, 1200 ms]`).
   - Wired into `eagerness::clamped_adaptive_hold_ms`, `ZeroCutVoiceStitcher::set_soft_hold_ms`, cross-OS `"latency_sample"` wire dispatch, and `GET /ui/diagnostics` (`latency_governor`).

## Verification Evidence (Pre-Bump)

- **Rust Compile & Unit Tests (`RUSTFLAGS="-D warnings"`, `RUST_TEST_THREADS=1`)**:
  - Private worktree: `cargo check` PASS (0 warnings), `cargo check --tests` PASS (0 warnings), `cargo test` PASS (`1373 passed; 0 failed; 8 ignored`, `12.52s`).
  - Public repo: `cargo build` PASS (0 warnings), `cargo test` PASS (`1048 passed; 0 failed; 5 ignored`, `11.96s`).
- **Swift Checks & Companion WMO Compile (`swiftc -swift-version 5 -target arm64-apple-macos26.0`)**:
  - `phone/Tests/SpeechSequenceChecks.swift`: PASS on both private and public repos.
  - Companion WMO (`-O -whole-module-optimization -parse-as-library`): PASS on both private and public repos (0 errors, 0 new warnings).
- **Live Isolated Smoke Checks (port 8194 & Unix-socket `--stdio` relay)**:
  - `PilotCore --stdio` (`initialize` + `tools/list`): `antigravity` -> `25` tools (`0` `antigravity/alwaysLoad`, `0` `alwaysLoad`); `claude-code` -> `25` tools (`6` `anthropic/alwaysLoad`, `0` `antigravity/alwaysLoad`).
  - HTTP `/mcp` (`initialize` + `tools/list`): `antigravity` -> `25` tools (`0` `alwaysLoad`); `Claude Desktop` -> `25` tools (`6` `anthropic/alwaysLoad`, `0` `antigravity/alwaysLoad`).
  - `POST /ui/goal-edit`: untrusted `Origin` -> `HTTP 403`; unknown JSON field -> `HTTP 422`; loopback `seed` + `inject_constraint` + `skip_step` (non-cascade reject `has_pending_dependents`, cascade apply `kv_prefix_preserved=true`, `Cache-Control: no-store`) -> `HTTP 200`.
  - `GET /ui/diagnostics`: `HTTP 200`, `Cache-Control: no-store`, `goal_editor.revision=2`, `latency_governor.current_soft_hold_ms=650` (`[450, 1200]`).
- **Live macOS Occluded-Window Verification (self-contained AppKit fixture, zero user windows touched)**:
  - Occluded `Scroll(down, wheel_times=30, background=true)`: `err=False` (`Scrolled vertical down [verified: window behind]`, `144 ms`, scrolled `0 -> 300 -> 900`).
  - Occluded `Scroll(up, wheel_times=30, background=true)`: `err=False` (`Scrolled vertical up [verified: window behind]`, `139 ms`, scrolled `900 -> 600 -> 314 -> 14`).
  - Occluded `MultiSelect(background=true)` on covered button `"Context"`: `err=False` (`139 ms`, `EVENT_CLICK clicks=1`, zero focus steal).
  - Zero stray debug servers (`STRAY_DEBUG_SERVERS=NONE`).
- **Installer Verification (`P0.1`)**:
  - `bash -n dist/install-mac.sh`: PASS on both repos; `scripts/test-install-mac-signing.sh`: ALL PASS; `host_arch()` verified (`arm64` native, `arm64` under simulated Rosetta, `x86_64` on Intel); early `--join` self-join guard verified (`rc=0`, `"This Mac is already the Hub; run that join command on the other computer."`); zero `StopExisting` remaining in `dist/`.
- **Measured Optimized (`-O`) Benchmarks (`black_box`)**:
  - `UF-22` goal step editor: `0.69 us/edit` (25,000 edits, 2/2 PASS).
  - `AF-35` 20-cell table diff verifier: `2.83 us/check` (20,000 checks, 2/2 PASS).
  - `AF-36` latency governor: `0.004 us/turn` (50,000 turns, 2/2 PASS).
- **Public Diff Hygiene**: `non_ascii=0`, `leaks=0`, `swift_bad=0`, `ntfs_bad=0`, zero new Cargo dependencies (`cargo_touched=False`).

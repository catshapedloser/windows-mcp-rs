# Release Status: v0.89.0 (Build 6689)

Date: 2026-12-20
Scope: Pro Dogfood & Proof Pass #1 P0 Reliability Hotfix Release (micro-RFC treadmill paused). Fixes 5 real production bugs uncovered live by independent audit and end-to-end dogfooding. Zero new MCP tool names (`TOOL_COUNT == 25`), zero new Cargo dependencies, zero Swift UI scope creep, pure ASCII.

## Delivered Fixes

### 1. P0.1 Non-Blocking Single-Flight `/ui/local-models` + Stale SHA-256 Cache Pruning
- Root cause: `GET /ui/local-models` ran `collect_live_local_inventory(None)` synchronously on Tokio async worker threads with no `spawn_blocking`, no single-flight guard, and no deadline fallback. Under heavy external disk I/O during a cold 2.74 GB GGUF SHA-256 cache miss, concurrent calls blocked Tokio worker threads and stalled `/health`, `/mcp`, and `/ui/*`. Additionally, long-lived Hub daemons kept moved/archived GGUF paths in RAM (`entries=3` vs disk `entries=2`).
- Fix (`src/pilot/local_models.rs`, `src/pilot/local/slot_pin.rs`, `src/ui.rs`):
  - Added single-flight `collect_live_local_inventory_nonblocking` (`spawn_blocking` + shared `Notify` + `1_500 ms` bounded wait + instant cached/pending snapshot fallback with `refreshing: true`).
  - Added `Cache-Control: no-store` on `/ui/local-models` and `/ui/spoke-status` (also moved `/ui/spoke-status` onto `spawn_blocking`).
  - Added disk `(len, mtime)` reload sync and `prune_stale_sha256_cache_entries` so RAM and disk SHA-256 cache counts stay identical (`2 == 2`).
- Regression tests: `nonblocking_local_inventory_is_single_flight_and_never_stalls_tokio_under_slow_hdd`, `stat_cache_hits_warm_persists_0600_and_rejects_symlink_and_edge_tamper`.

### 2. P0.2 CSRF `Origin` Middleware Ordering Before JSON Extraction
- Root cause: On local `/ui/*` `POST` endpoints, Axum ran `Json<T>` extraction before the handler's `check_ui_auth(..., true)` CSRF check, so cross-origin `POST` requests with `{}` or malformed JSON returned `422`/`400` instead of `403`.
- Fix (`src/ui.rs::local_only`): Enforce non-loopback `Origin` rejection on all non-read HTTP methods inside `local_only` middleware BEFORE Axum runs body/JSON extractors, returning `403 Forbidden` with `Cache-Control: no-store`.
- Regression test: `test_v089_local_only_csrf_origin_rejects_before_json_body_extraction` + live 6/6 route verification with both `{}` and malformed JSON.

### 3. P0.3 `vision-ocr-worker` Stale Executable Fallback, Timeout Recovery & Non-Starving Warmup
- Root cause: Long-lived `PilotCore --stdio` relays kept `std::env::current_exe()` pointing at deleted `.app.old` paths after atomic `.app` upgrades; `DEFAULT_VISION_OCR_TIMEOUT_MS` (`4_000 ms`) killed cold Vision OCR spawns under swap/CPU pressure with zero retry or fast-mode fallback; `keep_reader_ready()` locked `fg_vision_worker()` for up to 20s; and `45s` idle TTL dropped warm workers too quickly.
- Fix (`src/mac/look.rs`):
  - Added `is_stale_bundle_exe_path` + `resolve_vision_worker_exe` falling back to canonical installed `PilotCore` / `mac-mcp-rs` when `current_exe()` is missing or inside `.app.old` / `.prev-`.
  - Raised `DEFAULT_VISION_OCR_TIMEOUT_MS` (`10_000 ms`) and `VISION_OCR_WORKER_DEFAULT_IDLE_MS` (`180_000 ms`).
  - Made `keep_reader_ready()` yield immediately via `try_lock` whenever the foreground worker is already warm or busy.
  - Added bounded single-retry recovery on foreground `TimedOut` (kill/reap wedged worker, respawn fresh worker with fast Vision OCR fallback and `3_500 ms` grace budget).
- Regression test: `test_v089_bug486_stale_exe_detection_and_recovery_budgets` (plus existing `test_w26`, `test_w28_01`, `test_w30_01`).

### 4. P0.4 Two-Phase Write-Ahead Idempotency (`SIGKILL` Crash-Resume Zero-Duplicate Guarantee)
- Root cause: Live Gauntlet #6 (`kill -9` at step `40/80` on `v0.88.0`) caught a real crash window: `record_idempotency_async` ran AFTER step execution and `AsyncCheckpointWriter` coalesced for `15 ms`, so `SIGKILL` immediately after step 40 committed left `39` keys on disk and caused step 40 to execute twice on resume (`81` ledger lines, `duplicate_steps: {"40": 2}`).
- Fix (`src/durable.rs`, `src/agent.rs`):
  - Added `sync_all()` inside `durable::atomic_write` before atomic rename.
  - Extended `IdempotencyEntry` with backward-compatible `status` (`"in_flight"` | `"ok"`) and optional `expect_file`.
  - Persisted write-ahead `in_flight` intent BEFORE step execution across sequential and parallel `Batch` loops, with post-crash reconciliation (`evaluate_and_reconcile_idempotency`: promotes `in_flight` + present `expect_file` to `"ok"` as `SKIP-IDEMPOTENT-RECONCILED`; re-runs cleanly if `expect_file` absent; fails closed `SKIP-IDEMPOTENT-INFLIGHT` on opaque side effects) and `clear_idempotency_if_inflight` on clean non-crash errors.
  - Added `AsyncCheckpointWriter::flush_now()` wake on idempotent steps.
- Regression test + live proof: `test_v089_two_phase_wal_idempotency_crash_reconciliation` AND live pre-tag Gauntlet #6 (`kill -9` at step `40/80`, `PID1=4028` -> `PID2=4670`, `SKIP-IDEMPOTENT-RECONCILED`, `80/80` ledger lines, `0` duplicates, `0` gaps, `80/80` SHA-256 parity, SQLite WAL `PRAGMA integrity_check == ok`).

### 5. P0.5 Commit-After-Write Undo Guard + `speculative_probe` `FileSystem` Schema Fix
- Root cause: Live Task 5 dogfooding (`chmod 444` read-only failure -> `Batch(undo_last=true)`) exposed that `FileSystem(mode="write"|"patch"|"write_b64")` pushed onto the global undo ring BEFORE `std::fs::write`, leaving a phantom undo entry for the failed read-only file that blocked `undo_last(1)` from restoring earlier edits. Separately, `speculative_probe::plan_readonly_batch_prefix` checked `args.get("action")` instead of `args.get("mode")` for `FileSystem`.
- Fix (`src/undo.rs`, `src/tools.rs`, `src/fs_extra.rs`, `src/pilot/speculative_probe.rs`):
  - Added `capture_before_write` + `PendingUndo::commit()` so failed writes never pollute the undo ring.
  - Updated `speculative_probe` to inspect `args.get("mode").or_else(|| args.get("action"))` including `"info"`.
- Regression test + live proof: `test_v089_failed_write_does_not_pollute_undo_ring` + live `Batch(on_error="stop")` -> `chmod 444` fail -> `Batch(undo_last=true)` bit-exact restore.

## Verification Summary
- Private Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1407 passed; 0 failed; 8 ignored` (0 warnings).
- Public Rust (`CARGO_INCREMENTAL=0 RUSTFLAGS="-D warnings"`, `--test-threads=1`): `1082 passed; 0 failed; 5 ignored` (0 warnings; `test_w11_safety_gate_approve_and_cancel_decisions` had a 30ms sleep jitter under initial full-run CPU load and passed cleanly at `0.39s` on re-check).
- MCP `--stdio` tool-surface parity: `antigravity` = `25` tools (`ag=0, an=0`); `claude-code` = `25` tools (`ag=0, an=6`).
- Public 12-pattern hygiene scan: `0` hits across `1,036` added lines (`0` non-ASCII, `0` em/en dashes, `0` emojis, `0` secrets/paths/tailnets/UDIDs), `0` Cargo dependency changes.
- Pre-tag live binary verification: Gauntlet #6 `SIGKILL` (`80/80` exact, `0` duplicates, `SKIP-IDEMPOTENT-RECONCILED`), `6/6` CSRF POST `403` before `422`, `/ui/local-models` `200` `no-store` (`entries=2`), Task 5 `undo_last=true` bit-exact restore after `chmod 444` failure.

## Honest Limits & Multi-Device Status
- Final post-deploy Pro Dogfood & Proof Pass #1 (released `v0.89.0` binary Gauntlet #6, `#486` background SwiftUI `Look`/`Snapshot`/`Click`, 5-Task Everyday Stopwatch Race, and Gauntlet #5 4-page visual PDF/PNG pixel audit) runs immediately after `v0.89.0` Tri-OS release and live Mac mini deployment.
- Remote Windows laptop, Windows gaming desktop, MacBook Pro, and physical iPhone Duo remain explicitly `UNTESTED` unless reachable and verified live at deploy time.
- Build `6689` packages the verified signed `PhoneRunner` (`0.88.0 / 6688`, 39 files) unchanged to keep `v0.89.0` strictly scoped to the 5 P0 fixes with zero Swift UI scope creep.

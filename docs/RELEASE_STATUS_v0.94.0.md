# CircuitPaw Pilot v0.94.0 (Build 6696) Release Status

## Summary

v0.94.0 closes all three engineering items targeted after live v0.93.0 verification:

1. **Chrome CDP Tail-Latency Fix (`src/browser.rs`):**
   - Forensically isolated the `30.80 s` `macos_web_01` tail into two compounding factors: spinning-HDD `--user-data-dir` SQLite `fsync()` stalls blocking Chrome Network Service startup, plus `WsCdp::is_stale_error` misclassifying `SO_RCVTIMEO` read timeouts (`Resource temporarily unavailable` / `WouldBlock` / `timed out`) as stale sockets, which triggered double-wait reconnect cliffs (`2 x 14 s = 28 s`), combined with a `12,000 ms` deadline floor in `read_response_for` / `call_pipeline_once` and a premature `100 ms` duplicate `Page.navigate` nudge.
   - `WsCdp::is_stale_error` now excludes transient read timeouts; `WsCdp::set_socket_timeout` allows bounded fast-path probes; `read_response_for` and `call_pipeline_once` honor caller deadlines down to `1,500 ms`; `ensure_helpers()` clamps setup pipelines to `<= 2,500 ms` and reconnects cleanly if a pooled socket was poisoned; `await_opened_tab_ready()` waits `350 ms` before any fallback navigation nudge and pre-warms `ensure_helpers()` on the committed pooled WebSocket so follow-up `burst` calls run with zero setup round trips.
   - Pre-release NVMe profile proof (`open` + `burst` on `/t1/table`): `open = 83.0 ms`, `burst = 903.34 ms`, combined **`986.34 ms`** vs `30,798.0 ms` in v0.93.0 (**`31.22x` speedup**, exact top-5 SKU match).

2. **Verified External NVMe Hot-Tier Local Model Mirror (`src/pilot/local_models.rs`, `src/pilot/local/mod.rs`):**
   - Added generic, zero-config hot-tier discovery (`PILOT_LOCAL_MODEL_HOT_DIR` override with `"0" | "off" | "none" | "false"` disable switch for matched A/B testing; auto-discovers `<volume>/Pilot-Models-Hot` and `<volume>/AI/Pilot-Models-Hot` on mounted macOS volumes without hardcoded drive names).
   - `resolve_verified_hot_tier_pair` rejects symlinks (`!is_symlink() && is_file()`) and cryptographically validates BOTH the hot GGUF and hot `mmproj` against the primary model folder's authoritative `scorecard.json` (exact byte sizes, FIPS SHA-256 hashes, `pair_source_id`, and version-tag lock). Any unmount, missing file, symlink, or tamper fails closed back to `"primary"`.
   - Wired into `ready()`, `run_local_probe()`, and `ensure_warm_supervisor_with_epoch()`, surfacing `"storage_tier": "nvme_hot_mirror" | "primary"` in `--local-probe`, `llama-warm.json`, and `/ui/local-models` (`warm_supervisor`). Updated `end_leftover` to match by model filename across both storage tiers.

3. **Universal `Cache-Control: no-store` on All `/ui/*` Responses (`src/ui.rs`):**
   - `ui::local_only` middleware now attaches `Cache-Control: no-store` to every `/ui/*` response, including non-loopback/CSRF `403 Forbidden` rejections and default Axum extractor `400 Bad Request` / `422 Unprocessable Entity` responses (`deny_unknown_fields`).

## Verification (Pre-Release Gate)

- **Rust Private default (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,215 passed; 0 failed; 7 ignored`.
- **Rust Private `--all-features` (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,336 passed; 0 failed; 8 ignored`.
- **Rust Public default (`RUSTFLAGS="-D warnings" RUST_TEST_THREADS=1`):** `1,136 passed; 0 failed; 5 ignored`.
- **Rust `phone/Hands/mac`:** `21 + 41 passed; 0 failed` (`0` warnings).
- **Companion Swift WMO (Private & Public):** `0` errors, `0` new warnings (`4` pre-existing warnings unchanged).
- **MCP Tool Surface & Dependencies:** `TOOL_COUNT = 25` unchanged (zero tool/parameter renames), `0` new Cargo dependencies.
- **Pre-Bump UI Security Headers Proof:** `4/4` cross-origin CSRF `403` with `Cache-Control: no-store`; same-origin `422` (`deny_unknown_fields`) with `Cache-Control: no-store`; same-origin `400` (malformed JSON) with `Cache-Control: no-store`.
- **Pre-Bump Chrome CDP Proof (NVMe profile):** `chrome_ready = 329.72 ms`, `open = 83.0 ms`, `burst = 903.34 ms`, combined `986.34 ms` (`31.22x` vs v0.93.0 `30,798 ms`), `skus_exact = true`.

## Explicitly Untested / Deferred

- Post-deploy live Mac mini proofs run immediately after signed install and hot-tier mirror staging: matched HDD-cold vs NVMe-cold boot comparison (`PILOT_LOCAL_MODEL_HOT_DIR=off` vs auto-discovered NVMe hot mirror), live Hub async `202` warm + probes, 20-step multi-turn native-app + 4-turn warm Metal 4 vision `RTC` race strictly excluding cold boot on both arms, live Track C (`10/10`), and live Track A-macOS (`macos_native`, `20/20`).
- Windows and Linux cross-platform release builds are verified by GitHub Actions Tri-OS workflows on tag `v0.94.0`.
- Physical iPhone install/XCTest, Apple Watch runtime, offline fleet hosts, and official Linux VM `OSWorld-Verified` benchmarks remain untested in this local pre-release pass.

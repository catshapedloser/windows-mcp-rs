# Round 5 Summary (`ROUND5_SUMMARY.md`)

Sanitized summary of Round 5 (fleet audit gap-hunting + Rust speedups on `neon/improvements`). Real machine reports are saved under git-ignored `reports/`.

## Gaps Found & Fixed
1. **Cross-platform structured inventory (`src/sysinfo.rs` via `Process(mode="sysinfo")`)**: Replaced 100+ lines of divergent OS shell scripts with concurrent Rust sub-probes (`tokio::join!`), built-in MAC/public-IP redaction, and short-TTL caching.
2. **Parallel network probing (`Process(mode="netprobe")`)**: Replaced serial `ping`/DNS scripts with `tokio::task::JoinSet` fan-out.
3. **Control-state visibility (`/health?detail=1`)**: Surfaced `control_state` (`running`/`paused`/`stopped`) without breaking plain `/health` (`ok`).
4. **`Batch` output control (`src/agent.rs`)**: Added `max_chars_per_step` and `compact: true` for single-call structured audits.
5. **Structured `Process` views**: Added `mode="ports"` and `mode="top"` with macOS + Windows parity.

## Measured Speed: Before vs After (Mac mini, `aarch64-apple-darwin`, port 8011)
| Operation | Before (Baseline) | After (Round 5) | Speedup |
|---|---:|---:|---:|
| Full node inventory (`sysinfo` cold) | 1,192.7 ms | **143.3 ms** | **8.3x** |
| Full node inventory (`sysinfo` cached, 30s TTL) | 1,192.7 ms | **0.42 ms** | **2,845x** |
| Network probe (5 pings + 3 DNS) | 18,791.7 ms | **462.7 ms** | **40.6x** |
| Full 1-call node audit (`Batch` parallel + compact) | ~19,984 ms (2+ calls, 15.4 KB) | **475.7 ms** (1 call, 3.0 KB) | **42.0x** |
| Listening ports / Top CPU+RAM | Raw 16 KB `ps aux` | **43.4 ms / 42.9 ms** | Structured |

## Verification & Surface Safety
- Frozen tool list: **24/24** exact match against `baseline/tools_list.json`.
- Live servers on port `8000`, `~/.mac-mcp`, LaunchAgents, and hourly jobs: untouched.
- Reports generated locally under git-ignored `reports/fleet_audit_report.html` and `reports/fleet_audit_report.md` (with MACs, serials, tokens, and public IP last octets redacted).

## Still Open / Future Opportunities
- **Hub-level `Computers` status**: Once the hub binary is rebuilt from `neon/improvements`, `Computers` can query `/health?detail=1` on each node to display `control_state` (`running`/`paused`/`stopped`) directly in the node list.
- **Windows node live audit**: Re-run the Windows node's read-only inventory once the user clicks Resume on its live `/ui` status bar.
- **Cross-node parallel fan-out inside the hub**: Adding a `computers: ["mini", "macbook", "windows"]` fan-out parameter to hub-side `Batch` would let a single call audit all 3 nodes concurrently in ~500ms total.

## Latest Refresh (2026-12-11 — Disk Warning + Standing Order Iterations 1–2)

| Iteration | Commit | What Changed | Measured Impact |
| :--- | :--- | :--- | :--- |
| Disk Warning | `4faba0f` | Cross-platform `<10%` or `<20 GiB` free-space warning in `SiteMemory(selftest)` and `Process(sysinfo)` | `selftest` **2.9ms**, `sysinfo(inventory)` **44.2ms**, 24/24 frozen tools |
| SO Iter 1 (`FileSystem`) | `b1962b5` | Added native `grep`, `batch_read`, and time-bounded `stat_tree` modes in `src/fs_extra.rs` | `grep` **12.3x faster** (2.26ms), `batch_read` **4.7x faster / 6x fewer calls** (0.54ms), `stat_tree` **21.8x faster** (0.53ms) |
| SO Iter 2 (`Batch` Retry) | `07b4410` | Per-step exponential-backoff `retries` + `retry_delay_ms` in sequential & parallel `Batch` | Flaky step recovers automatically in **126ms** inside **1 MCP call** |
| Full Soak Verification | `07b4410` | `tests/stress_soak.py` (1,000 concurrent calls + Chrome/Server SIGKILL fault injection) | **4,370.2 calls/s**, 0 errors, p50 **0.72ms**, p95 **1.97ms**, 24/24 tools |

## Critique & Hardening Refresh (2026-12-11 — `CRITIQUE.md`)

| Commit | Highlights | Measured Verification (Port `8011`) |
| :--- | :--- | :--- |
| `59ca338` | `Scrape` SSRF + 5 MiB cap, `/ui/*` CSRF + Bearer auth, upgraded `/ui` Command Center + `/ui/diagnostics`, `sessions` cap, 0 macOS build warnings | `critique_trials.py` SSRF & CSRF guards PASS; 0 compiler warnings |
| `14a9add` | `kill` PID<=0 guard, `vault.rs` UTF-8 panic fix, `0600` tokens/ledgers, `_idempotency` guard, `ping` flag-injection guard, Windows `tools.rs` parity, `frames.rs` temp-dir eviction, `FileSystem(patch)`, `SiteMemory(hints)`, Rust `#[test]` suite | **`critique_trials.py` 12/12 PASS** (`patch` 0.3ms, `hints` 0.2ms, `grep` 1.7ms, `batch_read` 0.3ms), **`cargo test` 3/3 PASS (0.00s)**, 24/24 frozen tools (0 schema churn) |
| `e6133b6` | Closed 14/14 critique items (PTY `killpg`, `JOBS` eviction, password masking, macOS `DevToolsActivePort`, `cdp_pool` DNS, `SiteMemory` caps) + **Quiet Mode** + **SHA-256 `read_b64`/`write_b64`/`checksum`** | **`cargo test` 5/5 PASS (0.00s)**, **`critique_trials.py` 12/12 PASS**, soak **4,564.2 calls/s (p50 0.72ms)**, 0 warnings, 24/24 frozen tools |

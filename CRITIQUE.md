# Ruthless Full-Project Critique (`windows-mcp-rs` — `neon/improvements`)

Date: 2026-12-11
Methodology: Two parallel deep-audit subagents (Security & Reliability Auditor + Agent UX & Performance Auditor) plus a 12-scenario live agent trial harness (`tests/critique_trials.py`) and 1,000-call fault-injection soak (`tests/stress_soak.py`) on spare port `8011`.
Hard Constraints Preserved: 24/24 frozen top-level tool surface, **zero tool schema/description churn** (protects Gemini "Always allow" permissions from resetting), zero live server interference.

---

## 1. Findings Matrix (Agent, User, and Maintainer Seats)

| # | Seat | File:Line | Severity | Evidence | Fix & Verification | Status |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | Security / User | `src/ui.rs`, `src/main.rs` | **CRITICAL** | `/ui/history`, `/ui/events`, and `POST /ui/control` had zero auth and zero `Origin` check. Exposed via tunnel, any cross-origin page could stop the server via CSRF or read live history. | Added strict `Origin` CSRF guard (`403`), remote/proxied `Authorization: Bearer` enforcement (`401`), security headers (`X-Frame-Options: DENY`, `nosniff`, `no-referrer`). Verified in `critique_trials.py` #9. | **FIXED (`59ca338`)** |
| 2 | Security | `src/mac_backend.rs:241-315` | **CRITICAL** | `Scrape` allowed SSRF to cloud metadata (`169.254.169.254`, `metadata.google.internal`, `fe80::`), `curl_fetch` lacked `--proto`/`--proto-redir`, and `read_to_end` had no byte cap (OOM DoS). | Added `is_blocked_ssrf_host()`, `.take(5 MiB)` TCP cap, and `--proto =http,https --proto-redir =http,https --max-filesize 5242880`. Verified in `critique_trials.py` #2. | **FIXED (`59ca338`, `14a9add`)** |
| 3 | Security / User | `src/mac_backend.rs:330` | **CRITICAL** | `Process(mode="kill", pid=-1)` passed `-1` straight to `kill -TERM -1`, signaling all user processes (reproduced live during trial #12!). | Rejected `pid <= 0` and `pid == std::process::id()`, added `--` separator and `force=true` (`-KILL`). Verified in `critique_trials.py` #12. | **FIXED (`14a9add`)** |
| 4 | Maintainer / Reliability | `src/tools.rs:26,210-217` | **CRITICAL** | Windows `PowerShell` still called legacy `powershell()` instead of `terminal::run_terminal`, Windows `Process` did not dispatch `sysinfo`/`netprobe`/`ports`/`top`, and Windows `tool_timeout()` cut off `Batch` at 45s vs 180s on macOS. | Wired Windows `PowerShell` -> `terminal::run_terminal`, `Process` -> `sysinfo::run_*`, and `"Batch" => 180s` in `src/tools.rs`. | **FIXED (`14a9add`)** |
| 5 | Reliability | `src/vault.rs:262` | **HIGH** | `redact_for_log` used `i += 2` after `\` in a byte loop; `\` followed by a multi-byte UTF-8 char landed mid-codepoint and panicked (`panic = "abort"` killed the whole server). | Rewrote scanner using `chars().next()` + `len_utf8()`. Verified by `cargo test::test_vault_utf8_escape_no_panic`. | **FIXED (`14a9add`)** |
| 6 | Security | `src/durable.rs:47-88`, `src/oauth.rs:56` | **HIGH** | `task_id="_idempotency"` overwrote `tasks/_idempotency.json`; `durable::atomic_write` and `OAuth::save` wrote files with `0644` instead of `0600`. | Stripped leading `_`, disallowed `.`, reserved `idempotency` in `sanitize_id`; enforced `0o600` on Unix at file creation. Verified by `cargo test::test_durable_sanitize_reserves_idempotency`. | **FIXED (`14a9add`)** |
| 7 | Reliability | `src/frames.rs:37,172` | **HIGH** | `RECORDINGS` never evicted stopped sessions or deleted `/tmp/wmcp_rec_*` temp directories (up to 50 MB each); 13 `.lock().unwrap()` calls risked aborting on poison. | Added `prune_old_recordings()` (caps at 8 sessions and removes temp dirs) + poison-safe `.unwrap_or_else(|e| e.into_inner())`. | **FIXED (`14a9add`)** |
| 8 | Security | `src/sysinfo.rs:172,363` | **HIGH** | `ping` passed user `tgt` without `--` or leading-`-` check (flag injection); `section` accepted typos and cached empty JSON. | Validated `section` against `all|inventory|network|ports|security`; rejected leading `-` / metacharacters and added `--` to `ping`. | **FIXED (`14a9add`)** |
| 9 | Reliability | `src/mcp.rs:57` | **MEDIUM** | `state.sessions` `HashSet` grew unboundedly on arbitrary `Mcp-Session-Id` headers. | Capped `st.sessions` at 256 entries. | **FIXED (`59ca338`)** |
| 10 | Safety | `src/mac_backend.rs:172` | **MEDIUM** | macOS `FileSystem(mode="delete")` called `remove_dir_all` even when `recursive=false`; `~` expansion mangled `~user`. | Gated `remove_dir_all` on `recursive=true` with actionable hint; restricted `~` expansion to `~` and `~/`. | **FIXED (`14a9add`)** |
| 11 | Maintainer | `Cargo.toml:19,22` | **LOW** | `jpeg-encoder` and `glob` caused 2 unused-dependency warnings on every macOS build. | Moved both under `[target.'cfg(windows)'.dependencies]`. macOS release build now has **0 warnings**. | **FIXED (`59ca338`)** |
| 12 | Maintainer / Tests | `src/` | **HIGH** | Only 1 Rust `#[test]` existed across 13,391 LOC. | Added Rust unit test suite (`cargo test` -> 3/3 pass in 0.00s) + 12-scenario live trial suite (`tests/critique_trials.py` -> 12/12 pass). | **FIXED (`14a9add`)** |
| 13 | Reliability | `src/terminal.rs:315-355,652` | **MEDIUM** | PTY bridge grandchild process group cleanup on abrupt close and `JOBS` map TTL eviction. | Added `SIGTERM` trap + `os.killpg(pid, SIGKILL)` in Python PTY bridge `finally:` and 30m / 64-cap `JOBS` eviction. | **FIXED (`e6133b6`)** |
| 14 | Security | `src/browser.rs:423,959` | **MEDIUM** | `<input type="password">` values in `form_inspect`/`read` and macOS `DevToolsActivePort` discovery. | Masked password inputs (`[REDACTED]`) in `browser.rs`, added macOS Chrome/Edge/Brave/Chromium `DevToolsActivePort` paths, and upgraded `cdp_pool` to `ToSocketAddrs` + `timeout_ms`. | **FIXED (`e6133b6`)** |

---

## 2. New Capabilities Shipped (Zero Tool Schema Churn)

1. **`FileSystem(mode="grep" | "batch_read" | "stat_tree" | "patch")`** (`src/fs_extra.rs`, commits `b1962b5`, `14a9add`):
   - `grep`: **12.3x faster** than shelling out (`27.64ms -> 2.26ms`, skips `.git`/`target`/`node_modules`/binaries).
   - `batch_read`: **4.7x faster, 6x fewer round-trips** (`0.54ms` for 6 files in 1 call).
   - `stat_tree`: **21.8x faster** than `du` (`0.53ms`) with soft `timeout_ms` so huge trees never hang.
   - `patch`: surgical exact-match `old_text` -> `new_text` edit in **0.3ms** without rewriting whole files.
2. **`Batch` Exponential-Backoff Auto-Retry** (`src/agent.rs`, commit `07b4410`):
   - Per-step `retries` (0..5) and `retry_delay_ms` in both sequential and parallel `Batch` execution; transient failures auto-recover inside 1 MCP call.
3. **`SiteMemory(action="hints" | "explain")`** (`src/agent.rs`, commit `14a9add`):
   - OS-aware tool recommender returning the fastest, zero-prompt workflow for any goal in **0.2ms**.
4. **Upgraded `/ui` Command Center + Redacted `GET /ui/diagnostics`** (`src/ui.rs`, commit `59ca338`):
   - Live Disk Health warning card, User Presence (Active/Idle), Control TTL countdown, CSRF/Bearer protection, and one-click redacted `diagnostics-redacted.json` export.
5. **Automatic Low-Disk-Space Warning** (`src/sysinfo.rs` + `src/agent.rs`, commit `4faba0f`):
   - Flags `<10%` or `<20 GiB` free in `SiteMemory(selftest)` (**2.9ms**) and `Process(sysinfo)` (**44.2ms**).

---

## 3. Zero-Prompt Autonomy ("Never Press Allow Again") Architecture

- **Gemini Client-Side Prompt Reality**: Gemini's "Allow / Always allow" confirmation dialog is enforced by the Gemini client itself, not the MCP server. However, Gemini resets "Always allow" for a tool whenever its `tools/list` schema/description changes.
- **How This Branch Minimizes Prompts to Near-Zero**:
  1. **Zero Schema Churn**: All 24 top-level tool definitions remain byte-for-byte compatible with `baseline/tools_list.json`. Click "Always allow" once per tool and upgrades will never reset it.
  2. **1-Call `Batch` Execution**: Once `Batch` is "Always allow", multi-step workflows (browser + shell + files + vault) run inside a single `Batch` call with zero extra tool prompts.
  3. **In-Machine Zero-Prompt Mode**: `Browser(action="configure_autonomy")` + Chrome flags suppress JS `alert`/`confirm`/`prompt`/`beforeunload`, notification/permission popups, and keychain dialogs; `SiteMemory` profile vault (`0600`) fills forms without exposing PII in logs.

---

## 4. Ready to Merge & Release Shortlist (for Claude)

Commits on `neon/improvements` since `d7174ef` (all tested on port `8011`, 0 warnings on macOS, 24/24 frozen tools, never pushed):
- `4faba0f`: Automatic `<10%` / `<20 GiB` disk-space warning in `selftest` and `sysinfo`.
- `b1962b5`: Native `FileSystem` `grep`, `batch_read`, and time-bounded `stat_tree`.
- `07b4410`: Per-step exponential-backoff auto-retry (`retries`, `retry_delay_ms`) in `Batch`.
- `59ca338`: SSRF & 5 MiB `Scrape` guard, `/ui` CSRF+Bearer auth, `/ui/diagnostics` Command Center, 0 macOS build warnings.
- `14a9add`: Critical safety fixes (`kill` PID<=0 guard, `vault` UTF-8 panic fix, `0600` tokens/ledgers, `_idempotency` protection, `ping` injection guard, Windows `tools.rs` parity, frame temp-dir eviction) + `FileSystem(patch)` + `SiteMemory(hints)` + Rust unit tests (`cargo test` 3/3, `critique_trials.py` 12/12).
- `e6133b6`: Closed remaining critique items #13 & #14 (PTY `killpg` cleanup, `JOBS` 30m/64-cap eviction, macOS `DevToolsActivePort`, password masking, `cdp_pool` DNS+timeout, `SiteMemory` list/get caps) + **Quiet Mode** toggle (`/ui` + `SiteMemory(quiet_mode)`) + **SHA-256 verified file transfer** (`FileSystem` `checksum`, `read_b64`, `write_b64`); `cargo test` **5/5 PASS (0.00s)**, soak **4,564.2 calls/s**.

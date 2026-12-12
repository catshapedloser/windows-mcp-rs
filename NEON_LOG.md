# NEON_LOG.md - windows-mcp-rs improvement log (`neon/improvements`)

## Round 1 (baseline -> `d0a0693`)
- `b6a5388` **OCR in text mode**: Added `Windows.Media.Ocr` (`src/ocr.rs`) to `Screenshot` when `images = false` (downscaled to <=1440px). Tested on port 8001 on 2880x1800 display: 64-69 lines recognized (including text inside PNGs) in 303-344 ms OCR (~540-570 ms total).
- `6128b40` **Background Enter**: Added `AcceptButton`/`DM_GETDEFID`/`BS_DEFPUSHBUTTON` Invoke + `PostMessageW(WM_KEYDOWN/WM_CHAR/WM_KEYUP, VK_RETURN)` after `SetValue`. Tested on port 8001 on two non-activating WinForms windows (with and without `AcceptButton`): both submitted in background with foreground unchanged.
- `3337aa8` **Chrome CDP background actions**: Added `cdp::click`, `cdp::type_text` (`DOM.getNodeForLocation` + `DOM.focus` + `Input.insertText` + Enter), and `cdp::scroll` (`mouseWheel`) in `src/cdp.rs`, routed automatically for Chromium `RootWebArea` points. Tested port 8001 `Snapshot` (266.2 ms, HTTP 200).
- `d0a0693` **Covered windows by handle**: Added `window_handle` to `Snapshot` using `AutomationElementMode_Full` and `Uia::background_el` so `Click`/`Type`/`Scroll` by `label=` act directly on covered windows. Tested on port 8001 with `BG-COVERED` buried under `BG-COVER-TOP`: `skipped_in_normal=True`, all 3 controls driven in background.

## Round 2
- **Item 2 (Background everywhere)**: Extended background mode to `MultiEdit`, `MultiSelect` (`AddToSelection`/`Toggle`), `Shortcut` (`EM_SETSEL`/`WM_COPY`/`WM_PASTE`/`WM_CUT`/`WM_UNDO`, `PostMessageW`, and `cdp::shortcut`), `WM_SETTEXT` fallback, `RangeValuePattern` scroll fallback, `SW_SHOWNOACTIVATE` in `App resize`, and removed `IsOffscreen` filter from `live_tree_req` for covered/minimized windows. Every tool now reports `"background via X"` or `"fell back to real input because Y"`. Tested on port 8001 against `BG-R2-COVERED` behind `BG-R2-TOP-COVER`: `MultiEdit`, `MultiSelect`, `Click`, `Shortcut(esc)`, and `App(resize)` all succeeded in background (`cursor_unchanged=True`).
- **Item 2b (Cute animated cat-paw activity overlay)**: Added platform-independent renderer (`src/overlay_draw.rs`) and Win32 layered-window host (`src/overlay.rs`) on a dedicated thread with `[rust] overlay = true`, `overlay_theme` (`pastel`/`neon`/`sakura`), and per-call `overlay` arg. Renders an animated RGB sub-pixel halftone dot-matrix border glow on the target window, a gliding cat-paw ghost cursor with pink toe beans + click boop squish + ripple + typing wiggle + letter-by-letter caption bubble, and a top-center status pill that fades out 3s after idle. Tested on port 8001: all 3 overlay windows verified `visible=True`, `ex=0x80800A8` (`WS_EX_LAYERED|TRANSPARENT|NOACTIVATE|TOOLWINDOW|TOPMOST`), `affinity=0x11` (`WDA_EXCLUDEFROMCAPTURE`), `overlay_active_cpu=2.54%` (target <3%), `cursor_unchanged=True`.

### Item 2c: On-device multimodal Look, Screenshot(question), MediaProbe, and /media/{id}
- Added `src/look.rs` (free on-device visual analyzer using WinRT `BitmapDecoder` + `Windows.Media.Ocr` + dominant color palette + 3x3 spatial color map + 56x18 luminance preview + local WAV speech-to-text, plus optional free-tier Gemini API path gated by `[rust] gemini_api_key` and `[rust] look_daily_cap` default 50) and `src/media.rs` (`MediaProbe` hidden behind `[rust] media_probe = true` testing all 8 MCP content shapes + short-lived `GET /media/{id}` endpoint).
- Wired `Look` tool and `Screenshot(question=...)` in `src/tools.rs`, `src/mcp.rs`, `src/main.rs`, `src/config.rs`, and `baseline/tools_list.json`.
- Tested on port 8001: `Look(ref-1.webp)` 455ms (1368x948 WebP decoded on-device), `Look(screen)` 385ms, `Screenshot(question)` 345ms, `Look(engine="gemini")` without key returns clear config error, all 8 `MediaProbe` shapes + `GET /media/{id}` HTTP 200 `image/png` verified.

### Item 3: Background Browser tool via CDP (job-application workflow)
- Added `src/browser.rs` and wired `Browser` tool in `src/main.rs`, `src/tools.rs`, and `baseline/tools_list.json` supporting all 13 actions (`tabs`, `open`, `navigate`, `close`, `read`, `click`, `fill`, `select`, `check`, `upload` via `DOM.setFileInputFiles`, `wait_for`, `eval`, `screenshot` via CDP `Page.captureScreenshot` + on-device OCR/vision) plus actionable `--remote-debugging-port=9222` profile launch guidance when no CDP port is open.
- Fixed HTTP `Content-Length` framing in `src/browser.rs` and `src/cdp.rs` so CDP `/json/list` stops waiting for TCP EOF (cutting `Browser(read)` from 1523ms to 9ms).
- Tested all 13 actions end-to-end on port 8001 against headless Chrome + a local job-application form: `read` 9ms, `upload` attached `Ana_Resume_Test.pdf` via `DOM.setFileInputFiles`, `wait_for` 406ms, `eval` verified full submitted form state, `screenshot` 147ms (OCR read status text), `fg_unchanged=True`.

### Item 5: Speed optimizations (2x2 fast downscale, OCR pixel-hash cache, in-process HTTP scrape)
- Added specialized exact-2x2 bitshift downscale path in `src/capture.rs` (eliminating `xmap`/division on 2880x1800 -> 1440x900), 5s sampled pixel-hash OCR cache in `src/ocr.rs`, and an in-process HTTP/1.1 fast path for plain `http://` in `src/tools.rs` `scrape()` (with `curl.exe` fallback + `--connect-timeout 8`).
- Benchmarked on port 8001 (n=20 runs each, before -> after): `Screenshot(ocr)` p50 547.3ms -> 412.2ms (-25%), p95 618.5ms -> 461.4ms (-25%); `Scrape(local)` p50 54.1ms -> 2.7ms (20x faster), p95 65.6ms -> 3.7ms; `Snapshot(full)` p50 248.1ms -> 220.1ms, p95 269.7ms -> 234.1ms.

### Item 6: Reliability hardening (hard tool timeouts, STA panic/COM recovery, CDP deadlines, stale labels)
- Added hard per-tool `tokio::time::timeout` wrapper in `src/tools.rs::call()` (45s default, scaled for PowerShell/Look/Wait/WaitFor, 40s for Browser), lowered STA `JOB_TIMEOUT` to 35s and wrapped job execution in `catch_unwind` with UIA/capture reinitialization in `src/worker.rs`, added an explicit 8s deadline to `CdpSession::call` in `src/cdp.rs`, and improved stale/out-of-range label errors to advise refreshing via `Snapshot`.
- Verified on port 8001: stale label `MultiSelect(labels=[999999])` returns clear refresh guidance, `PowerShell(timeout=2)` aborted cleanly in 2107ms, and subsequent `Snapshot` succeeded immediately (19524 chars).

### Round 3 Item 1: Overlay v2 (halftone RGB, curved paw hops, moods, interactive status bar), --overlay-demo, and Live /ui SSE Timeline
- Added `src/control.rs` (shared lock-free `RunState` Running/Paused/Stopped, live theme state, rolling 500-action history, 24-bucket activity sparkline, and SSE broadcast), `src/ui.rs` (`GET /ui` live halftone dashboard, `GET /ui/events` SSE, `GET /ui/history`, `POST /ui/control`), and `src/overlay_demo.rs` (`--overlay-demo` scripted showcase).
- Upgraded `src/overlay_draw.rs` and `src/overlay.rs` to v2: signature `halftone` RGB dot-matrix theme (default) + `pastel`/`neon`/`sakura`, scanning light sweep, predictive element highlight box + typing shimmer, curved Bezier paw hops with Active/Click/Type/Success/Error/Sleepy moods, typewriter caption bubble with Next preview, interactive top status bar with sparkline + Pause/Stop buttons, and zero-CPU idle sleep.
- Verified on port 8001: `GET /ui` HTTP 200 (10234 B), Pause/Stop control returns `paused by user`/`stopped by user`, all 3 overlay windows have `WS_EX_NOACTIVATE` + `WDA_EXCLUDEFROMCAPTURE` (`0x11`), `/ui/history` live-recorded calls, and `--overlay-demo --overlay-demo-secs 2` exited with rc=0.

### Round 3 Items 2-4: Batch tool, Browser form_inspect/form_fill, SiteMemory, Snapshot(diff=true), 4x4 Changed-Region Tile OCR, and neon_suite.py
- Added `src/agent.rs` (`Batch` server-side multi-step execution with per-step verification and timings, `SiteMemory` persistent per-site JSON store, and `SnapshotDiffState` for `Snapshot(diff=true)`), added `form_inspect` and `form_fill` (single-call dict fill with per-field read-back) to `src/browser.rs`, upgraded `src/ocr.rs` to 4x4 changed-region tile OCR, and added `tests/neon_suite.py` covering Rounds 1-3 on port 8001.
- Verified via `tests/neon_suite.py` on port 8001 (entire suite passed in **7.8s**):
  - `Batch` 6-step ATS workflow (navigate + `form_inspect` + 4-field `form_fill` with read-back + `upload` PDF + `click` + `eval` verify): **260ms** total in 1 MCP round-trip.
  - `Snapshot(diff=true)`: **19,095 chars -> 46 chars** (~99.8% smaller on unchanged desktop).
  - `Screenshot(ocr)` (n=20): p50 **234.8ms** (down from 547.3ms baseline, -57%), p95 **253.8ms** (down from 618.5ms, -59%), min **197.1ms**.

### Round 3 Overlay v3 (User Live Feedback) + Stable Tool List Enforcement
- Applied all live overlay feedback from `NEON_FEEDBACK_OVERLAY.md`:
  - Added `[rust] overlay_scale` (default `0.6`, clamped `0.35..=1.5`) scaling the paw, caption pill, border glow, and top status bar down to sleek high-DPI proportions on 2880x1800.
  - Added an exact click hotspot crosshair/dot at the target coordinate with the paw offset down-and-right so its pointing toe tip touches the click point without hiding the control, plus a contracting lock-on ring, 8-particle click spark bursts, spring overshoot glide easing, and a 6-point fading click-marker trail.
  - Compact high-contrast action status pill with colored action dot + verb + target + dimmer `next:` line, positioned clear of the click point.
- Added `tests/tool_surface.py` enforcing the Stable Tool List Rule against `baseline/tools_list.json` (fails on drift unless `ALLOW_TOOL_CHANGE=1`).
- **Note for Claude (Stable Tool List Batching)**: Across Rounds 2-3, 4 new top-level tools were added to `baseline/tools_list.json` (`Look`, `Browser`, `Batch`, `SiteMemory`) plus opt-in `MediaProbe` (hidden unless `media_probe = true`). Ship them together in ONE final batch for a single one-time Gemini permission approval; no further top-level tool names will be added, removed, or renamed.
- Verified on port 8001: `tests/tool_surface.py` PASS (24 tools frozen), `tests/neon_suite.py` PASS in 8.0s (`Batch` 6-step ATS workflow 270ms, `Snapshot(diff=true)` 99% smaller, `Screenshot(ocr)` p50 251.6ms), `--overlay-demo --overlay-demo-secs 3` exit code 0.

### Round 4 - Commit 1: Native macOS (aarch64-apple-darwin) Cross-Platform Backend
- Moved `windows` and `windows-core` under `[target.'cfg(windows)'.dependencies]` in `Cargo.toml` and gated Windows-only modules in `src/main.rs` and `src/browser.rs`.
- Fixed `src/config.rs` `config_dir()` to fall back from `USERPROFILE` to `HOME` on macOS/POSIX.
- Added `src/mac_backend.rs`: native macOS backend sharing 100% of HTTP/OAuth/MCP/UI/Control/Browser/Batch/SiteMemory/MediaProbe, with native zsh shell, FileSystem, in-process HTTP Scrape, `lsappinfo visibleProcessList` Snapshot (with `diff=true`), `pbcopy`/`pbpaste` Clipboard, `osascript` Notification, and `screencapture` Screenshot/Look.
- Verified natively on Mac mini (`aarch64-apple-darwin`, port 8011, headless Chrome on port 9225):
  - Release binary size: **3,418.2 KB** (built in 17.0s).
  - Frozen tool list: **24/24** exact match against `baseline/tools_list.json`.
  - Latencies: `PowerShell` 14.2ms, `Snapshot` 11.3ms, `Snapshot(diff=true)` 5.2ms, `Browser open` 11.6ms, `read` 26.8ms, `form_inspect` 8.0ms, `form_fill` 3.9ms, `screenshot` 51.4ms, `Batch(3)` 0.8ms.

### Round 4 - Commit 2: Durable Batch Checkpointing, Idempotency Keys, Parallel Batch, Ledger/History/SelfTest & Anti-Drift Headers
- Added `src/durable.rs`: atomic `.tmp`+rename task checkpoints (`<cfg.dir>/tasks/<task_id>.json`) and global idempotency ledger (`_idempotency.json`).
- Upgraded `Batch` in `src/agent.rs`:
  - `task_id` + `resume: true`: skips steps already completed in the disk checkpoint after a crash or server restart.
  - Per-step `idempotency_key`: prevents duplicate submits across retries or separate batches (`SKIP-IDEMPOTENT`).
  - `parallel: true`: bounded concurrent execution (up to 8 steps via `tokio::task::JoinSet`).
  - Anti-drift `[State: step=#N | computer=... | task=... | mode=... | done=X/Y]` header prepended to every `Batch` output.
- Extended `SiteMemory` (tool list stays frozen at 24) with `action="ledger"`, `action="history"`, and `action="selftest"`.
- Verified live on Mac mini (`aarch64-apple-darwin`, port 8011):
  - Mid-batch `SIGKILL` + restart + `resume: true`: step 1 skipped cleanly (side-effect counter = 1).
  - Cross-batch `idempotency_key` replay: skipped cleanly (side-effect counter = 1).
  - `Batch(parallel=true)` with 4x 250ms waits: **252.8ms** total (~3.96x speedup).
  - `SiteMemory(action="selftest")`: **1.8ms**.

### Round 4 - Commit 3: Persistent CDP Connection Pool + ATS Form Engine v2
- Added `src/cdp_pool.rs`: thread-safe persistent CDP WebSocket pool keyed by `ws_url`, bounded to 24 sockets with 120s idle TTL, explicit eviction on tab close, transparent 1x reconnect on stale socket, and hit/miss/reconnect counters surfaced in `SiteMemory(action="selftest")`.
- Upgraded `src/browser.rs` (keeping the 24-tool surface frozen):
  - `__wmcpAllRoots()` / `__wmcpFind()` now pierce open Shadow DOM and accessible same-origin `<iframe>`s across `form_inspect`, `form_fill`, and blocker checks.
  - `form_fill` handles custom ARIA `[role="combobox"]` / `listbox` options, performs 1x automatic read-back retry for controlled React/Workday inputs, and adds `skip_if_missing_required: true` to block incomplete submits.
  - Added `Browser` actions `detect_blockers` and `dismiss_blockers`: safely dismisses benign cookie/consent banners and session-idle modals, while detecting reCAPTCHA/hCaptcha/Turnstile/Arkose and explicitly reporting `DO NOT BYPASS` / refusing to touch them.
- Verified live on Mac mini (`aarch64-apple-darwin`, port 8011, headless Chrome 9225) against a local ATS fixture (doc + Shadow DOM + same-origin iframe + ARIA combobox + required guard + cookie banner + CAPTCHA page + Chrome SIGKILL recovery):
  - `Browser(action="eval")` pooled latency (30 calls): **p50 = 0.94ms**, **p95 = 2.10ms** (down from ~8-26ms cold per-call WebSocket handshake; pool hit rate 35/37 = 94.6%).
  - `Browser(action="form_inspect")` across doc + Shadow DOM + iframe: **2.0ms**.
  - `Browser(action="form_fill")` 4 fields (doc + Shadow DOM + iframe + ARIA combobox) with read-back & required check: **68.9ms**.

### Round 4 - Commit 4: 1,000-Call Stress/Soak Suite, ATS Fixture Corpus & 3-Computer Hub Verification
- Added `tests/stress_soak.py` (Python 3.9+ stdlib-only, port 8011 + headless Chrome 9225 + PID-only cleanup) and `tests/ats_fixtures/` (`workday_shadow.html`, `greenhouse_iframe.html`, `greenhouse_inner.html` with controlled-input reset, `captcha_wall.html`, `huge_unicode.html` 300KB).
- Full soak & fault-injection results on Mac mini (`aarch64-apple-darwin`, 4 concurrent worker threads, 12 live ATS tabs):
  - **1,000 mixed MCP calls**: **0 errors** in **0.18s** (**5,479.7 calls/s**).
  - **Latencies**: **p50 = 0.67ms**, **p95 = 1.13ms**, **p99 = 2.30ms**.
  - **Resources**: RSS **9,968 KB -> 11,136 KB** (+1,168 KB), open FDs **15 -> 17** (+2, zero leaks).
  - **Fault injection**: Chrome `SIGKILL` recovery = PASS, Server `SIGKILL` + `Batch(resume=true)` + `idempotency_key` zero-duplicate = PASS, 12-tab ATS + 300KB unicode truncation = PASS.
  - **Frozen tool surface**: 24/24 exact match against `baseline/tools_list.json`.
- Verified live 3-computer hub control from Mac mini:
  - Mac mini (default, hub, `Darwin arm64`): online.
  - MacBook Pro (`Anastasias-MacBook-Pro.local`, `Darwin arm64`, 204ms): online, shell verified.
  - Windows laptop (`ANA-DEVBOOK`, `Windows NT 10.0.26200.0`, 46ms): online, PowerShell verified.

### Round 4 - Commit 5: Full Autonomy Workarounds (Private Vault, 1-Call Workflows, Zero-Prompt Browser & PII Redaction)
- Added `src/vault.rs`: owner-only (`0600`) local private profile store under `<cfg.dir>/profiles/<name>.json`, `{{profile.<field>}}` template expansion inside `Batch`, and exact sensitive-value + key-based PII scrubbing before recording to `AgentControl` history or `/ui/events`.
- Extended `SiteMemory` (tool list stays frozen at 24) with `profile_set`, `profile_get`, `profile_list`, `profile_delete`, and added Chrome zero-prompt autonomy flags guidance to `selftest`.
- Added `Browser(action="configure_autonomy")` in `src/browser.rs`: uses CDP `Browser.setPermission` (denies noisy notifications/geolocation/midi), `Browser.grantPermissions` (clipboard), `Page.setDownloadBehavior` (`allow`, no Save-As popup), and injects `Page.addScriptToEvaluateOnNewDocument` to auto-accept JS `alert`/`confirm`/`prompt` and suppress `beforeunload` traps.
- Added `tests/autonomy_workflows.py` simulating private workflows and end-to-end job applications on Mac mini (port 8011, headless Chrome 9225):
  - Private vault (`0600`) + `/ui/history` PII redaction: **PASS (0 leaks)** (caught and fixed a real `readback="..."` leak via value-level scrubbing).
  - 1-call full job application (7 steps collapsed into 1 MCP `Batch` call: open + `configure_autonomy` + dismiss cookie banner + Shadow DOM + iframe + ARIA combobox + resume PDF upload + `window.confirm` + `beforeunload` suppression + `idempotency_key`): **651.8ms**, submits=1, duplicate submit blocked.
  - 1-call private local intake triage workflow: **18.4ms**.
  - Parallel 5-job queue (4 normal + 1 CAPTCHA-gated job flagged `DO NOT BYPASS`): **4.4ms**.

### Round 5: Fleet & Network Audit Gap-Hunting + 42x Parallel Rust Audit Engine
- Executed strictly read-only fleet & network audit across Mac mini (hub), MacBook Pro, and Windows laptop (noted Windows live connector was in `stopped by user` control state; respected safety rules and did not touch live server).
- Saved polished self-contained HTML + Markdown reports under git-ignored `reports/fleet_audit_report.html` and `reports/fleet_audit_report.md` (all MACs, serials, tokens, and public IP last octets redacted).
- Fixed 5 real gaps exposed during the mission (documented in `GAPS.md` and `ROUND5_SUMMARY.md`, zero personal data):
  - Added `src/sysinfo.rs` wired behind `Process(mode="sysinfo"|"netprobe"|"ports"|"top")` (tool surface stays frozen at 24): concurrent `tokio::join!` inventory + `JoinSet` network probing + short-TTL cache + automatic redaction.
  - Added `/health?detail=1` in `src/main.rs` exposing `control_state`, `computer`, `os`, `uptime_secs`, and `step_count` while keeping `/health` returning `"ok"`.
  - Added `Batch(max_chars_per_step, compact=true)` in `src/agent.rs`.
- Before / After benchmark on Mac mini (`aarch64-apple-darwin`, port 8011):
  - `Process(mode="sysinfo", section="all")`: **1,192.7ms -> 143.3ms cold (8.3x)**, **0.42ms cached (2,845x)**.
  - `Process(mode="netprobe", 5 pings + 3 DNS)`: **18,791.7ms -> 462.7ms (40.6x)**.
  - Full 1-call `Batch(parallel=true, compact=true)` node audit: **~19,984ms (2+ calls, 15.4 KB) -> 475.7ms (1 call, 3.0 KB) = 42.0x faster**.
  - `Process(mode="ports")`: **43.4ms** | `Process(mode="top")`: **42.9ms** | Frozen tools: **24/24**.

### Round 5 Addendum (Items A-E): Native Terminal PTY, Stop/Pause TTL, Background-First Presence & Local Frame Recording/Analysis
- **Addendum B + C (`e6f8903`)**: Auto-expiring Pause (300s) and Stop (600s) TTLs in `src/control.rs` + `src/config.rs` (never persisted across restarts), countdown refusal messages with `/ui` resume instructions, `control_ttl_remaining_secs` in `/health?detail=1`, and updated `PowerShell` description/headers stating actual OS shell (`zsh`/`bash`/`sh`/`pwsh`/`powershell`/`cmd`). Verified 2s auto-expiry live on port 8011.
- **Addendum A (`8da2a37`)**: Added `src/terminal.rs` inside `PowerShell` (frozen tool list): `shell` selector, `cwd`/`env`, stdout/stderr separation, `head`/`tail`/`grep` paging, process-group timeout kills, persistent named POSIX PTY sessions (`start`/`run`/`read`/`send`/`list`/`close` preserving cwd/env/REPLs + `ctrl-c` + password-prompt detection), and detached background jobs (`detach=true`, `job_status`/`job_list`/`job_cancel`). Verified via 24-step `tests/terminal_scenario.py` in **2,756.9ms**.
- **Addendum D (`src/presence.rs`)**: Real HID idle time (`ioreg` on macOS / `GetLastInputInfo` on Windows) + frontmost app + busy-app detection exposed in `/health?detail=1` and `Snapshot`, smart `mode=auto|background|foreground` switching that defers foreground when user is busy, and per-target `TargetLocks` async work queue. Verified via 100-call mixed non-interference run in **168.0ms** (frontmost app & clipboard 100% unchanged; busy deferral PASS).
- **Addendum E (`src/frames.rs`)**: Local-only frame recording (`record_start`/`record_stop`/`record_status`), on-device keyframe/change-detection/text-diff timeline (`analyze_frames`), `/media/{id}` frame retrieval (`get_frame`), and cheap frame-diff `watch` wired inside `Screenshot`/`Look` (0 new top-level tools). Verified via `tests/presence_and_frames.py`: **5.6 fps** isolated background capture, **0.8ms** on-device analysis extracting 4/4 keyframes, **469.5ms** `watch` trigger, valid PNG served.

## 2026-12-11 — Disk Cleanup + Disk-Space Warning + Standing Order Iterations 1–2

- **Disk Cleanup (`NEON_DISK_CLEANUP.md`)**:
  - Dry-run plan written to git-ignored `reports/disk_cleanup_plan.md`; execution log, ranked user-decision list, and manual security hygiene steps written to `reports/disk_cleanup_log.md`.
  - Safely reclaimed **+7.0 GiB** on Mac mini (25 GiB -> 32 GiB free, 95% -> 93%) and **+18.0 GiB** on MacBook Pro (17 GiB -> 35 GiB free, 99% -> 97%) = **+25.0 GiB total**, touching zero personal files, active app caches, or live servers.
- **Commit `4faba0f` — Automatic Low-Disk-Space Warning (`src/sysinfo.rs`, `src/agent.rs`)**:
  - Added cross-platform `check_disk_space()` flagging `<10%` or `<20 GiB` free in both `SiteMemory(action="selftest")` (`WARN disk_space`) and `Process(mode="sysinfo")` (`disk_health` + top-level `warnings`).
  - Verified on port `8011`: `selftest` completed in **2.9ms** (caught live 6.9% free warning); `sysinfo(inventory)` completed in **44.2ms**; 24/24 frozen tool match.
- **Commit `b1962b5` — Standing Order Iteration 1: Native `FileSystem` `grep`, `batch_read`, `stat_tree` (`src/fs_extra.rs`)**:
  - Eliminated shell spawns for code search, multi-file reads, and bounded directory sizing (cross-platform macOS + Windows, 24-tool surface frozen).
  - Benchmarks on port `8011`:
    - `grep` across `src/`: **27.64ms -> 2.26ms (12.3x faster)**
    - 6-file read: **2.54ms (6 calls) -> 0.54ms (1 `batch_read` call; 4.7x faster, 6x fewer round-trips)**
    - `stat_tree` (`src/`): **11.47ms (`du`) -> 0.53ms (21.8x faster, soft `timeout_ms` prevents hangs)**
- **Commit `07b4410` — Standing Order Iteration 2: `Batch` Exponential-Backoff Auto-Retry (`src/agent.rs`)**:
  - Added per-step `retries` (0..5) and `retry_delay_ms` (exponential backoff capped at 2,000ms) for both sequential and parallel `Batch` execution.
  - Verified on port `8011`: flaky step failing attempts 1–2 auto-recovered on attempt 3 in **126ms** inside **1 MCP call** (`[recovered after 2 retries]`).
- **Regression Soak (`tests/stress_soak.py`)**: **PASS** — 1,000 calls, 0 errors, 4,370.2 calls/s, p50=0.72ms, p95=1.97ms, RSS +1,056 KB, FDs 15->17, Chrome & Server SIGKILL recovery PASS.

## 2026-12-11 — Full-Project Critique, Critical Security/Crash Fixes & New Agent Capabilities (`CRITIQUE.md`)

- **Parallel Audit + 12-Scenario Trial Suite (`tests/critique_trials.py`)**:
  - Exposed 12 concrete security/reliability/parity gaps (incl. live-reproduced `Process(kill, pid=-1)` bug, `/ui/control` cross-origin CSRF Stop DoS, `Scrape` cloud-metadata SSRF, `vault.rs` UTF-8 escape panic, Windows `tools.rs` dispatch parity gap, and `/tmp/wmcp_rec_*` temp-dir leak).
  - Baseline before fixes: **6/10 PASS**. After commits `59ca338` + `14a9add`: **12/12 PASS** + **3/3 Rust `cargo test` PASS (0.00s)** + **0 compiler/manifest warnings**.
- **Commits `59ca338` & `14a9add`**:
  - Security: SSRF + 5 MiB cap in `Scrape`/`curl_fetch`, CSRF Origin + remote Bearer guard on `/ui/*`, `Process(kill)` `pid <= 0` / self-PID guard, `0600` perms on tokens & durable ledgers, `_idempotency` overwrite protection, `ping` flag-injection guard, `sessions` cap (256), `FileSystem(delete)` recursive gate.
  - Stability & Parity: Fixed `vault.rs` UTF-8 panic, poison-safe locks + temp-dir eviction in `frames.rs`, wired Windows `PowerShell` -> `terminal::run_terminal`, Windows `Process` -> `sysinfo`, and Windows `Batch` 180s timeout.
  - New Capabilities (0 tool schema churn): `FileSystem(mode="patch")` (0.3ms), `SiteMemory(action="hints"|"explain")` (0.2ms), upgraded `/ui` Command Center + `GET /ui/diagnostics` redacted JSON bundle.

- **Commit `e6133b6` — Critique Round 2 (14/14 Closed) + Quiet Mode + Verified Cross-Computer File Transfer**:
  - Closed remaining open items #13 & #14 (`terminal.rs` PTY `killpg` + 30m/64-cap `JOBS` eviction, `browser.rs` password masking + macOS `DevToolsActivePort`, `cdp_pool.rs` `ToSocketAddrs` + `timeout_ms`, `agent.rs` `SiteMemory` list/get caps).
  - Added **Quiet Mode** (`/ui` toggle button + `POST /ui/control` + `SiteMemory(action='quiet_mode')`) deferring foreground work while keeping background automation running.
  - Added **SHA-256 verified binary transfer** (`FileSystem` `checksum`, `read_b64`, `write_b64` with 5 MiB cap & `expected_sha256` verification).
  - Verified: `cargo test` **5/5 PASS (0.00s)**, `critique_trials.py` **12/12 PASS**, `stress_soak.py` **4,564.2 calls/s (0 errors, p50 0.72ms)**, 0 macOS build warnings.

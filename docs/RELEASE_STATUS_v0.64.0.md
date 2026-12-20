# CircuitPaw Pilot / `windows-mcp-rs` v0.64.0 Release Status

Date: 2026-12-19
Branch: `main` (`9d3b4db`, tagged and published as `v0.64.0`)
Base: `ddb2a0fda60508e98b484db71ebbe325a1242499`

## Summary of Changes on `release/v0.64.0`

1. **Version bump (`Cargo.toml`, `Cargo.lock`)**: `0.64.0-pilot.1` -> `0.64.0`, matching `companion/Info.plist` (`CFBundleShortVersionString = 0.64.0`), `phone/project.yml`, and `phone/PilotRemote.xcodeproj/project.pbxproj` (`MARKETING_VERSION = 0.64.0`). All runtime version strings in `src/` use `env!("CARGO_PKG_VERSION")`.
2. **macOS auto-updater SemVer fix (`dist/install-mac.sh`)**: fixed `ver_ge()` so pre-release versions compare below final releases (previously `ver_ge "0.64.0-pilot.1" "0.64.0"` returned true because `split(..., "[.-]")` turned `1 > 0`, which would block updates from pilot builds to `v0.64.0`). Verified with 17/17 BSD `awk` test cases and `bash -n`.
3. **Packaging script target-dir fix (`scripts/package-pilot.sh`)**: honored `CARGO_TARGET_DIR` when building and copying `phone/Hands/mac` (`hands` -> `PilotHandsCtl`). Previously `cp "phone/Hands/mac/target/..."` failed whenever `CARGO_TARGET_DIR` was set.
4. **Local Holo4 prompt-cache hygiene (`src/pilot/local/aim.rs`, macOS-only)**: changed `"cache_prompt": true` to `"cache_prompt": false` on the ephemeral one-shot closer-look crop call (`aim::question()`), keeping `"cache_prompt": true` on multi-turn conversations (`src/pilot/local/translate.rs:608`). Added unit test `closer_look_skips_prompt_cache`. The published Holo4 grounding prompt wording in `aim::question()` was kept intact pending a live `tools/holo` ScreenSpot-Pro eval. No live `llama-server` latency/KV benchmark was run in this release pass.

## Repository, Branch, Tag, and Installed App Comparison

| Target | Ref / Version | Relation to `origin/main` (`ddb2a0f`) | Action |
|---|---|---|---|
| `origin/main` | `ddb2a0f` (`2026-12-18 14:31:50 -0500`) | Base (`Cargo.toml`: `0.64.0-pilot.1`, `companion/Info.plist`: `0.64.0` build `6634`); 86 commits ahead of `v0.63.0` (`f37c555`). | Branched `release/v0.64.0` here. |
| `origin/circuitpaw/pilot` | `b2d55da` (`2026-12-16 07:28:33 -0500`) | Merge-base is `f37c555` (`v0.63.0`). Only `companion/Captions.swift` and `docs/NOW.md` are absent from `origin/main` (checkpoint superseded by 86 commits). | Not merged. |
| Local `~/src/windows-mcp-rs-neon` (`neon/improvements`) | `247d37b` (`2026-12-11 19:27:15 -0500`) | Divergent orphan history (`0.1.0`, no common ancestor). All 9 checked feature symbols (`save_as`, `return_only`, `netprobe`, `sysinfo`, `retry_delay_ms`, `read_b64`, `write_b64`, `stat_tree`, `control_pause_ttl_secs`) already exist in `origin/main`; only `src/mac_backend.rs` is absent (replaced by `src/mac/`). | Untouched. |
| Local `~/src/windows-mcp-rs-release` (`main`) | `f37c555` (`v0.63.0`) | 86 commits behind `origin/main`. | Untouched. |
| Tag `v0.63.0` (local vs remote) | Local tag obj `b9f324f`, remote tag obj `39f38bd` | Both dereference to commit `f37c555`. Tag object diverged during the v0.63.0 release cycle. | Do not force-move tags; push new `v0.64.0` only after approval. |
| Installed `~/Applications/CircuitPaw Pilot.app` | `0.64.0`, build `6662`, `PilotCore --version` = `0.64.0-pilot.1` | Built `2026-12-18 14:39` local (after `ddb2a0f`). Build number `6662` is ahead of `origin/main:companion/Info.plist` (`6634`); that build bump was not committed to `origin/main`. | Untouched (hosts active MCP server). |

Note: `companion/Info.plist` was intentionally kept at `CFBundleVersion = 6634` (repo truth) rather than inventing a new build number. Reconcile `6634` vs `6662` from the originating build machine before replacing the installed app.

## Why `v0.63.0` Only Had `mac-mcp-rs-v0630` & Installer Alignment

- **Root cause**: GitHub Actions `build-and-release` run `49574822998` on tag `v0.63.0` (`f37c555`, `2026-12-15T15:21:48Z`) failed the `Unit tests` step on all three OS runners (`windows`, `mac`, `linux`), so the `release` publish job was skipped. Earlier run `49574675758` on `e3427d6` (`2026-12-15T15:21:08Z`) also failed. `mac-mcp-rs-v0630` (9,389,152 bytes) is a single manually uploaded asset (similarly `v0.62.0` had only `mac-mcp-rs-v0620`; `v0.61.0`–`v0.59.0` had no assets).
- **v0.64.0 readiness**: `origin/main` (`ddb2a0f`) passed both `Tri-OS Build & Test` (run `50372295892`) and `build-and-release` (run `50372295783`) across `windows`, `mac`, and `linux`. Pushing a `v0.64.0` tag from the release commit will trigger `release.yml` to build, test, smoke-test (25-tool schema-freeze guard), and publish all three assets:
  - `windows-mcp-rs.exe` — matches `dist/install-windows.ps1` and `dist/update-windows.ps1` (which also checks SHA-256 `.digest`).
  - `mac-mcp-rs-aarch64-apple-darwin` — matches `dist/install-mac.sh` (`ASSET="mac-mcp-rs-aarch64-apple-darwin"`).
  - `linux-mcp-rs-x86_64-unknown-linux-gnu` — built and smoke-tested on `ubuntu-latest`.
- **Schema-freeze guard**: `baseline/tools_list.json` contains 24 tools and `src/mcp.rs` appends `ReportProblem` in code, yielding 25 spoke tools (matching `release.yml` and `tests/tool_surface.py`; hub mode adds `Computers` -> 26).

## Publish Channel Status (Updated 2026-12-19)

| Channel | Current Status | Gap / Next Step |
|---|---|---|
| GitHub `main` (`catshapedloser/windows-mcp-rs`) | Live at `9d3b4db`; `Tri-OS Build & Test` (`50551858715`) and `build-and-release` (`50551858564`) green across all 3 OSes. | Up to date. |
| GitHub Release `v0.64.0` | **Published** (`2026-12-19T23:31:23Z`, `build-and-release` run `50553410889` green) with all 3 OS assets: `mac-mcp-rs-aarch64-apple-darwin` (14,346,480 B), `windows-mcp-rs.exe` (14,217,728 B), `linux-mcp-rs-x86_64-unknown-linux-gnu` (12,445,664 B). | Up to date. |
| Fleet Nodes (`mac-mcp-rs` / `windows-mcp-rs`) | Mac mini Hub: **`v0.64.0`** (online, `/health` ok, Funnel live, `~/.mac-mcp/install-mac.sh` synced to `v0.64.0`). Windows laptop (`ana-devbook`): **`v0.64.0`** (online, `/health` ok). | MacBook Pro (`mac-mcp-rs` spoke): offline since Dec 17, last seen **`0.24.0`**; run `bash ~/.mac-mcp/install-mac.sh --update` when back online. |
| Signed macOS `.app` (`CircuitPaw Pilot.app`) | Local signed build **`6662`** (`0.64.0`, with signed `PhoneRunner/`) preserved on Mac mini and installed on MacBook Pro disk per Claude private dev logs (`Duo Pilot Remote` current at `6638`). Staged public `6634` zip remains verification-only. | Private dev repo (`catshapedloser/circuitpaw-pilot`) holds unmerged WIP branches: `fable/operator-path` (`d7870b0`, build `6663` adding polite wrappers `75f47ec` and trace-clock `3bc516f`), `claude/phone-lane-e1d359` (`055f3b0`, Wave 17/18), and `claude/holo-tune-fe6bbd` (paused at Claude weekly limit). Reconcile after Claude resets or intentionally port in v0.65.0. |
| Local MCP Clients (Mac mini) | `Gemini.app` + `Gemini CLI` -> `mac-mcp-rs` `v0.64.0` (`:8000` / Funnel). `Antigravity`, `Claude Desktop`, `Claude Code`, and `Codex` -> `CircuitPaw Pilot.app` Build `6662` `PilotCore --stdio`. | Clean; no broken pointers. |
| `crates.io` | Not published (HTTP 404 for `windows-mcp-rs` and `circuitpaw-pilot`). | Blocked: no `LICENSE` file in repo, and `Cargo.toml` omits `license`, `repository`, `readme`, `homepage`, `keywords`, `categories`, and `exclude`. Do not publish until owner chooses a license and metadata. |
| `npm` | Not published (HTTP 404 for `windows-mcp-rs` and `circuitpaw-pilot`). | No `package.json` in repo. |
| Homebrew | Not published (HTTP 404 for `catshapedloser/homebrew-tap` and `catshapedloser/homebrew-windows-mcp-rs`). | No formula in repo. |
| `circuitpaw.com` | Live (HTTP 200), title `"CircuitPaw | Your character on a light up circuit board"`. | No Pilot or `windows-mcp-rs` release download links on the landing page. |

## Follow-Ups from Gemini Pilot Lanes Audit (Not Applied to `v0.64.0`)

Source: `<external-scratch>/swarm-20261219/gemini_audit/pilot_threads.md` (inspected against `origin/main` `ddb2a0f`). None of today's `:00`/`:15`/`:30`/`:45` Cloud VM `.rs` prototypes were merged.

- **`src/pilot/local/aim.rs` prompt trimming**: `aim::question()` repeats the JSON schema in user text alongside `response_format.json_schema`. Deferred until validated with `tools/holo` ScreenSpot-Pro eval (trimming the published Holo4 prompt unverified could hurt grounding accuracy).
- **Client-scoped `#ID` resolution (`src/agent.rs:1962`)**: `origin/main` uses `resolve_target_ref_rect(st, tref)` (`st.worker.labels_snapshot_with_age()`), not `resolve_target_ref_rect_in`. Reported fixed in Wave 13 (`a73cfda`) on `fable/operator-path` (`catshapedloser/circuitpaw-pilot`, HTTP 404 publicly; MacBook Pro offline ~3h). Needs proper porting with client-scope tests.
- **`src/pilot/picker.rs:141-152`**: `"use neon <word>"` / `"use gemini <task>"` with non-effort trailing words returns `Some(Control::Show)`. Left unchanged because `carbon` + `xhigh` intentionally returns `Some(Control::Show)`; needs targeted guard plus unit tests.
- **`src/pilot/aside.rs:26`**: `asked()` uses substring phrase matching (`ALONGSIDE`) without spatial-modifier guards. Deferred with unit/eval tests.
- **`src/pilot/local/translate.rs:751-787`**: `keep_newest_picture()` and `make_room()` (300-char `[cut]` above `ROOM = 32_000`) rewrite older messages and can churn KV-cache prefixes; `CLIP = 6_000`. Deferred for v0.65 with live Holo4 cache benchmarks.
- **Uncommitted / unmerged MacBook Pro work (`fable/operator-path`)**: Wave 17 (`chime.rs`, `eagerness.rs`, `tools/intent_cases.json`, updated `docs/OPERATOR-INSTRUCTIONS-AUDIT.md`) is reportedly uncommitted on offline MacBook Pro; Wave 16 `mcp_token_audit.py` wording trims were not applied here.
- **Large standalone Cloud VM prototypes**: `pilot_accuracy_rc1.rs`, `instant_trie.rs`, `endpoint_vad.rs`, `image_budget.rs`, `ocr_dedup.rs`, `region_diff_capture.rs`, and `:45` ideas prototypes are unintegrated and untested against the real workspace/Tri-OS CI.
- **Operational note**: `:00 speed`, `:15 tokens`, and `:30 accuracy` are cloud-only (no local host binding, fetching `ddb2a0f` via `curl`). Both `Pilot lane :45 ideas` and `Pilot speed lane` are bound to `<owner-macbook>` (offline ~3h) inside the glitched `Phase-Native LLM Frontier Audit` chat (`REMOTE_TOOL_DEVICE_UNREACHABLE` + blocked GitHub fetch) and must be recreated from a fresh chat.

## Verification Results

All logs and artifacts live under `<external-scratch>/pilot-swarm-20261219/` (`CARGO_TARGET_DIR` = `.../target`, macOS Apple silicon, `rustc 1.100.1`):

- **`RUSTFLAGS="-D warnings" cargo check --tests`**: PASS (0 warnings, 32.61s incremental; `logs/check.log`).
- **`RUST_TEST_THREADS=1 cargo test`**: PASS (`875 passed; 0 failed; 5 ignored; 0 measured; 0 filtered out; finished in 10.32s`; `logs/test.log`). Baseline prior to `aim.rs` test was `874 passed; 0 failed; 5 ignored`.
- **`dist/install-mac.sh` `ver_ge()` unit tests**: PASS (17/17 BSD `awk` SemVer test cases, plus `bash -n` on `dist/install-mac.sh`, `scripts/package-pilot.sh`, and `scripts/check_tri_os.sh`).
- **`cargo build --locked --release --target aarch64-apple-darwin --bin windows-mcp-rs`**: PASS (2m 47s incremental; `logs/release_build.log`).
- **Isolated live smoke test on port `8194`**: PASS (`version=0.64.0`, `GET /health` == `ok`, `POST /mcp` `tools/list` returned exact 25-tool frozen set matching `tests/tool_surface.py`, `port_8194_closed=PASS`; `logs/smoke.log`).
- **Staged & signed macOS `.app` bundle** (`CircuitPaw Pilot.app` via `scripts/package-pilot.sh`, live `~/Applications/CircuitPaw Pilot.app` untouched):
  - `codesign --verify --strict --deep`: PASS (`logs/codesign.log`).
  - `codesign -dv --verbose=4` on bundle and `PilotCore`: `Authority=mac-mcp-rs local code signing` (bundle ID `com.circuitpaw.pilot`, `PilotCore` ID `com.windowsmcp.server.test` preserved for TCC continuity).
  - `PilotCore --version` = `0.64.0`, `CFBundleShortVersionString` = `0.64.0`, `CFBundleVersion` = `6634`.
  - Pre-existing warnings noted during packaging: Swift `SecKeychain*` deprecation warnings (`phone/Mac/PairStore.swift`), capture warning (`companion/Controller.swift`), and 1 `dead_code` warning on `Session::screenshot` (`phone/Hands/mac/src/session.rs`); 0 errors (`logs/package_pilot.log`).
- **Packaged zip** (`ditto -c -k --sequesterRsrc --keepParent`):
  - Path: `<external-scratch>/pilot-swarm-20261219/CircuitPaw-Pilot-v0.64.0-arm64.zip` (8.1M)
  - SHA-256: `f8df4be1c15a8424fca3335f38bdc68d42f7788f95e8c211ff51acdb939d7c8f` (`logs/zip.log`).
- **Untested on this Mac mini**: Windows/Linux native execution, real-device iPhone `PilotHands` runner (not bundled; `PILOT_PHONE_RUNNER` unset), and live `llama-server` Holo4 ScreenSpot-Pro / KV-cache latency benchmark. Windows/Linux compile/test/smoke will run on GitHub Actions upon branch/tag push.

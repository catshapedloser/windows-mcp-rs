# Architecture

This is the long version. Every file name below was checked against this repo on 2026-12-18. Nothing here was run or built for this doc. The claims come from reading the code, the docs and the CI files. Where a claim is only from a file header or a commit message, we say so.

## The short version

Think of it like a web app with a front door, shared middleware, and one backend per operating system:

1. **Front door.** An HTTP server that speaks MCP (the protocol agents use to call tools). It checks the key, reads the tool name, and decides where the call goes.
2. **Shared tool layer.** One set of rules for every tool: the run state check, the action journal, the safety gate, and timeouts. The tool names are the same on all three OSes, though some tools do less on Linux.
3. **OS backends.** The part that touches windows, buttons and text on each platform. Accessibility on macOS, UI Automation on Windows, X11 on Linux.

## The big picture

```mermaid
flowchart TD
  A["agent: Claude Code, Codex, Gemini CLI, Cursor"] -->|"MCP over HTTP + Bearer key"| F["front door: src/main.rs, src/mcp.rs, src/oauth.rs"]
  P["CircuitPaw Pilot app (Swift)"] -->|"local Unix socket, no MCP key"| E["Pilot engine: src/pilot/socket.rs, operator.rs"]
  E --> T
  F -->|"computer = iphone or phone"| I["src/ios/mod.rs"]
  I --> H["hands CLI: phone/Hands/mac"] --> R["Pilot Hands runner on the iPhone"]
  F -->|"computer = another name, hub mode"| HUB["src/hub.rs: HTTP + that node's key"]
  HUB --> N["another computer running the same server"]
  F --> T["shared tool layer: src/tools.rs"]
  T --> M["macOS: src/mac/ax.rs, input.rs, look.rs, overlay.rs"]
  T --> W["Windows: src/uia.rs, input.rs, capture.rs, overlay.rs"]
  T --> L["Linux: src/linux/x11.rs, input.rs, capture.rs"]
```

The arrows are the real routes in the code. The iPhone and hub routes only apply when you set them up.

## What runs where

| Target | What works (from code) | What to know |
|---|---|---|
| Windows 10 or 11, x64 | The full tool set: UI Automation tree, DXGI screen capture with GDI fallback, SendInput, layered overlay, Windows OCR for `Look` | The installer and some docs are still written for Gemini first |
| Mac (Apple silicon, macOS) | The server with Accessibility, CGEvent input, ScreenCaptureKit and Vision, plus the overlay host. The Pilot app on top | Accessibility permission is needed. The Pilot app is built from source and needs macOS 26 |
| Linux, x86_64 X11 | A list of windows, xdotool input, native X11 capture, and the PowerShell, Browser, Batch and SiteMemory tools | `Snapshot` is a window list, not an accessibility tree. `MultiSelect` and `MultiEdit` reply without acting. `Look` is a status stub. `Registry` is Windows only |
| A paired iPhone (from a Mac) | Pilot Hands: a runner on the phone, driven by the `hands` CLI | Needs Xcode, signing and iOS 26. Not run for this doc |

## The source tree

**Entry and transport**

- `src/main.rs`: The entry point. It starts the HTTP server and handles the command line flags, such as `--stdio`, `--connect-installed`, `--client-status`, `--check-clients`, `--remove-client` and `--version`.
- `src/mcp.rs`: MCP over HTTP with JSON-RPC dispatch. It compiles `baseline/tools_list.json` into the binary and adds `ReportProblem` in code.
- `src/oauth.rs`: The auth server. OAuth 2.0 with PKCE (S256) and the RFC 8414 and RFC 9728 metadata, plus the bearer check that accepts `[security] api_keys`.
- `src/config.rs`: Reads `config.toml`, including the `[rust]`, `[server]`, `[security]` and `[safety]` tables.
- `src/client.rs`: UI references belong to a client. One selection is kept per stdio connection or per authenticated HTTP session.
- `src/ids.rs`: The element ids (`[id:N]` in `Snapshot`) that later calls use.

**Hub and phone**

- `src/hub.rs`: Hub mode. The hub keeps a list of computers and forwards a call to the one named in `computer`, over HTTP, with that node's key. It checks each node every 30 seconds (default), and it gives a forwarded call 120 seconds (default).
- `src/ios/mod.rs`: The iPhone as a target. `computer: "iphone"` (or `"phone"`) turns Pilot's words into act lines for Pilot Hands. Only a Mac that has a paired phone has this route.
- `phone/`: The iPhone parts. `phone/PilotRemote` is the iOS app. `phone/Hands` has the runner and the `hands` CLI. `phone/Mac`, `phone/PairStore` and `phone/HistoryKey` are the Mac side of pairing.

**The shared tool layer**

- `src/tools.rs`: `call`, then `call_on`. This is where the overlay notice, the action journal, the safety gate and the per-tool timeouts run. Then it calls the OS `dispatch`.
- `src/control.rs`: The shared run state (Running, Paused, Stopped), the activity history, and the event stream that `/ui` reads.
- `src/interrupt.rs`: The kill keys and the human takeover monitor.
- `src/safety_gate.rs`: The confirmation gate for steps it flags. Its modes are Off, Confirm and Countdown.
- `src/privacy.rs`: Zero retention mode and sensitive window exclusion.
- `src/presence.rs`: User presence detection, background-first mode switching, and a per-target work queue (from the file header).
- `src/awake.rs`: Holds off idle sleep while an agent is using the computer.
- `src/action_journal.rs` and `src/undo.rs`: `action_journal.rs` keeps a 32-entry history for one-step rewind. `undo.rs` keeps file pre-images, up to 2 MiB per file, in a 64-entry ring.
- `src/durable.rs`: Checkpointing, idempotency-key deduplication and a task ledger, for long unattended runs (from the file header).
- `src/agent.rs`: Batch, SiteMemory and other agent-level tools.
- `src/browser.rs`, `src/cdp.rs`, `src/cdp_pool.rs`: The Browser tool, through the Chrome DevTools Protocol. `cdp_pool.rs` reuses the DevTools connections.
- `src/terminal.rs`: The PowerShell tool.
- `src/scrape.rs`: The Scrape tool, with a 5-second cache.
- `src/ui.rs`: The `/ui` pages (`/ui`, `/ui/events`, `/ui/history`, `/ui/diagnostics`). The diagnostics download is redacted.

**OS backends**

- Windows: `src/tools_win.rs` (dispatch), `src/worker.rs` (a single-threaded COM worker that owns UI Automation), `src/uia.rs` (the UI tree), `src/input.rs` (SendInput), `src/capture.rs` (DXGI with a GDI fallback), `src/ocr.rs` (Windows.Media.Ocr), `src/look.rs` (on-device OCR for `Look`), `src/overlay.rs` (the activity overlay window).
- Mac (macOS): `src/mac/tools.rs` (dispatch), `src/mac/worker.rs` (a pool of Accessibility workers), `src/mac/ax.rs` and `src/mac/ax/` (the Accessibility tree and actions), `src/mac/input.rs` (CGEvent), `src/mac/look.rs` (ScreenCaptureKit and Vision), `src/mac/sys.rs` (windows and displays), `src/mac/overlay.rs` (the overlay host), `src/mac/text.rs` and `src/mac/document.rs` (TextEdit), `src/mac/excel.rs` (Excel name box, with a second check before a commit), `src/mac/ffi.rs` (raw bindings to the system frameworks, no extra crates).
- Linux: `src/linux/tools.rs` (dispatch), `src/linux/worker.rs` (a worker pool with the same shape as the others), `src/linux/x11.rs` (native X11 through x11rb), `src/linux/input.rs` (xdotool, ydotool or wtype), `src/linux/capture.rs` (native X11 first, then grim, import or scrot), `src/linux/overlay.rs` (a scaffold).

**Shared drawing and speed**

- `src/overlay_draw.rs`: One BGRA renderer for the overlay. Windows and macOS both use it (its header still says "Gemini is working").
- `src/vision_ring.rs` with `native/diff_simd.cpp` and `native/pilot_raster.c`: Compares frames and finds the changed regions. It has NEON, AVX2 and scalar code paths.
- `src/ax_diff.rs`: A diff of the accessibility tree, so `Snapshot` with `diff=true` returns only what changed.
- `src/live_view.rs`: Tells each client what changed on screen since its last look.
- `src/reel.rs`: Keeps the changes between looks in memory, as one first picture plus what changed.
- `src/grid.rs`: Turns an indexed picture into Excel areas. `src/ink.rs`: Draws freehand strokes from SVG path data.

**The built-in assistant (the Pilot engine)**

- `src/pilot/`: The engine the Mac app talks to. `brain.rs` picks the provider. `operator.rs` runs computer work with the same executor an MCP agent gets, so stop, pause and timeouts apply the same way. `picker.rs` picks the model and effort. `allowance.rs` skips providers that are out of usage. `socket.rs` is the local Unix socket the app uses, and the app never gets an MCP key. `stdio.rs` is the relay for `--stdio` clients.
- `src/pilot/instant.rs`, `timer.rs` and `habit.rs` handle requests that need no model. See [MODELS.md](MODELS.md).
- `src/workbook/`: Native `.xlsx` output, with one solid cell fill per pixel. It has no formulas and no embedded pictures.
- `companion/*.swift`: The CircuitPaw Pilot Mac app. Menu, chat panel, speech, the kill phrase and the rest of the UI.

**Tests and tools**

- `tests/`: Python and PowerShell checks that need a running server, plus fixtures. See [CONTRIBUTING.md](CONTRIBUTING.md).
- `examples/`: Rust labs and a scorer.
- `tools/holo/`: The eval for the local model. See [MODELS.md](MODELS.md).
- `dist/`: The installers for macOS and Windows.
- `scripts/`: `package-pilot.sh` builds the Mac app, `check_tri_os.sh` runs the cross-OS checks, and `ship.py` runs a preflight build.

## One tool call, start to finish

The order below follows `src/mcp.rs` and `src/tools.rs`. It is from reading the code. We did not trace a live call for this doc.

1. The agent sends a JSON-RPC `tools/call` to `POST /mcp` with `Authorization: Bearer <key>`. `oauth::check_bearer` accepts the config key, any `[security] api_keys` entry, or an OAuth token. Anything else gets a 401 with a `WWW-Authenticate` header.
2. `src/mcp.rs` reads `name` and `arguments`, and takes the optional `computer` argument out, so the tool never sees it.
3. The run state is checked. If it is not Running, the call is refused with a message, and the refusal is written to the history.
4. A `computer` of `iphone` or `phone` goes to `src/ios/mod.rs`, then to Pilot Hands.
5. A `computer` that names another node goes to `src/hub.rs`, which sends the call over HTTP with that node's key. The node runs these same steps itself.
6. A local call goes to `src/tools.rs`. `call_on` posts the overlay notice, writes a journal entry, runs the safety gate for steps it flags (if the gate is on), and runs the call under a timeout. The default timeout is 45 seconds. `PowerShell`, `Look`, `Wait`, `WaitFor`, `Browser` and `Batch` have their own limits.
7. The OS `dispatch` (`src/tools_win.rs`, `src/mac/tools.rs` or `src/linux/tools.rs`) does the work. On Windows and macOS the OS calls go through a worker that owns the platform handles.
8. The result goes back as text, with an image if the call asks for one. `src/live_view.rs` adds a short line about what changed.

## Stop and safety controls (what the code has)

These exist in code. None of them was run end to end for this doc.

- **Run state.** `src/control.rs` holds Running, Paused or Stopped. The `/ui` page and the Windows overlay bar change it. `src/mcp.rs` and `src/tools.rs` both check it before a call runs.
- **Kill keys (macOS).** Double Esc within one second, or Ctrl+Space, aborts the work. The detector is in `src/interrupt.rs`. This part is macOS only. On Windows and Linux, stop through `/ui` or the overlay.
- **Human takeover (macOS).** Real keyboard and mouse input pauses automation. The agent's own events carry a fixed tag (`0x574D_4350`), so the monitor can tell them apart. Automation resumes after 5 seconds of idle (`DEFAULT_TAKEOVER_IDLE_RESUME_MS`).
- **Confirmation gate.** `src/safety_gate.rs` can hold a flagged step until someone confirms it, or start a countdown first. It is set under `[safety]` in `config.toml` (`confirm_destructive`, `mode`, `countdown_ms`, `confirm_timeout_ms`). The module header says it is off by default. Esc or the voice word "cancel" dismisses the waiting step.
- **Countdown before hard-to-undo actions (Pilot engine).** `src/pilot/hold.rs`. You can say go, or stay or keep talking to hold it.
- **Kill phrase (Mac app).** `companion/KillSwitch.swift` recognizes phrases such as "pilot stop", which stops the work and closes the microphone.
- **Privacy.** `src/privacy.rs` has a zero retention mode and excludes sensitive windows.
- **Auth.** `/mcp` needs a bearer key or an OAuth token. Without one, tool calls are refused.

## Languages, and why

- **Rust** is the server, the OS backends, the Pilot engine, the `hands` CLI and the local model eval. Why: one binary per platform, low memory, and one place for the OS calls. `REPORT.md` measured this server at 94 MB resident memory under load (53 MB idle), against 182 MB for the Python server, on one Windows PC on 2026-12-11. Timings are the median of 5 runs.
- **Swift** is the Mac app UI (`companion/`), the iPhone app (`phone/PilotRemote`), the phone runner (`phone/Hands/Runner`) and the pairing helpers. Why: the Mac and iPhone UI frameworks are Swift and Objective-C APIs.
- **Objective-C and Objective-C++** are the thin wrappers in `native/*.m` and `native/*.mm`, for ScreenCaptureKit, Vision, window helpers and Excel. `build.rs` compiles them with the `cc` crate. Why: those Apple APIs are Objective-C.
- **C and C++** are `native/pilot_raster.c` and `native/diff_simd.cpp`, for the pixel diff. Why: SIMD code is easier to tune there. The header names NEON, AVX2 and scalar paths.
- **Metal** is `companion/Pilot.metal`, a Metal shader file in the Mac app's source.
- **Python** is only in `tests/` and `examples/`. It is not shipped in the app.
- **PowerShell and Bash** are the installers, and `tests/windows_live.ps1`.

Rough line counts, from a `find | cat | wc -l` pass on 2026-12-18 (includes tests): Rust about 139,000, Swift about 30,000, Objective-C and Objective-C++ about 2,200, C and C++ about 360, Python about 2,250, PowerShell about 490, Shell about 1,420.

## Known limits found while reading

- The old README said "Same 20 tools" (see `git show HEAD:README.md`). The code and `tests/tool_surface.py` say 25: 20 stock tools, plus Look, Browser, Batch, SiteMemory and ReportProblem. A hub adds `Computers` for 26.
- `src/overlay.rs` and `src/overlay_draw.rs` still say "Gemini is working" in their headers and overlay text.
- Linux: See the table above. `MultiSelect` and `MultiEdit` return "acknowledged" without acting (`src/linux/tools.rs`).
- On macOS, `--connect-installed` registers the running binary with `--stdio`. That relay needs the CircuitPaw Pilot app running from its bundle (`src/pilot/stdio.rs`, `src/pilot/client_setup.rs`). A headless install from `dist/install-mac.sh` does not give you that bundle, so use the HTTP form with a key (see the README). Not run for this doc.
- `dist/install-windows.ps1` turns off Tailscale Funnel on port 443 for the whole machine during uninstall. That can affect other Funnel services on the same PC.

# Windows MCP for Gemini: setup on any Windows PC

Lets the Gemini app (web, desktop, phone) see and control a Windows PC: screenshots,
clicks, typing, apps, Chrome pages, files. Each PC runs its own small server and gets
its own address; you add one Gemini connector per PC.

## One connector for all computers (hub)

You add **one** Gemini connector (the hub) and reach every computer through it: "use my Mac mini",
"on the Windows laptop ...". The hub is an ordinary install with a `[hub]` section; it keeps serving its
own computer and forwards calls to the others over their Tailscale addresses with their API keys.

**Make a computer the hub** (best: one that is always on). On a Mac:
`bash ~/.mac-mcp/install-mac.sh --hub --name "Mac mini"` (or add `--hub --name ...` to the one-line install).
It adds to `~/.mac-mcp/config.toml`:

```toml
[hub]
name = "Mac mini"               # this computer's name in Gemini
aliases = ["mini", "mac mini"]  # extra names it answers to
join_token = "<long random>"    # lets other computers join; keep it private
# default_computer = "Mac mini" # where tools run when no computer is named (default: the hub)
# health_interval = 30          # seconds between online checks
# call_timeout = 120            # seconds a forwarded call may take (PowerShell/WaitFor timeouts add to it)
```

and prints the two join lines. Print them again any time: `~/.mac-mcp/bin/mac-mcp-rs hub join-commands`.

**Add another computer:** paste the matching line on it (it installs or upgrades the server there, creates
its API key and registers it with the hub):

```bash
curl -fsSL https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-mac.sh | bash -s -- --join https://<hub>.<tailnet>.ts.net <JOIN_TOKEN> [--name "MacBook Pro"]
```
```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-windows.ps1))) -Join https://<hub>.<tailnet>.ts.net -JoinToken <JOIN_TOKEN> [-Name "Windows laptop"]
```

The name defaults to the computer's name; forgiving aliases are added automatically (`windows`, `pc`,
`laptop` on a Windows laptop; `macbook`, `mini`, ... on Macs). Nothing changes in Gemini.

**How it behaves**
- Every tool has an optional `computer` argument (name or alias, any case: "mini", "MacBook", "pc").
  Results start with `[computer name]`. Without it, tools run on the hub (or `default_computer`).
- `Computers` lists each computer: OS, online/offline, last seen, latency.
- An offline computer answers at once: `Windows laptop is offline (last seen ...). Online now: Mac mini.`
  The hub checks every computer every 30 s and re-checks before a call when its status is old.
- A joined computer re-announces itself to the hub whenever its server starts (`[node]` section), so a
  new address or key heals itself; a computer you removed stays removed.

**Manage computers on the hub:** `mac-mcp-rs hub list`, `mac-mcp-rs hub remove "<name>"` (the running hub
notices at once). Uninstalling a joined computer (`--uninstall` / `-Uninstall`) also removes it from the hub.

Files: the hub keeps computers (with their API keys) in `hub-nodes.json` next to `config.toml` (mode 600);
each computer's own key is in its `config.toml` under `[security] api_keys`. Updates never touch either file.

## Agents see their mistakes (verify-after-act)

- **Type / MultiEdit** read the field back after typing and return it: `Typed into "Email" (text field). Field
  now contains: "..."`. If it differs from what was typed the result starts a line with `WARNING: field contains
  "..." but you typed "..."; fix it before submitting.` Password fields report only the length. A field that
  did not stick is retried once automatically. On macOS, web fields in Chrome are typed one character per event
  (or through Chrome DevTools when a debugging port is open, which is what React-style inputs like best) after
  checking that the field really has keyboard focus; a field that does not take focus is not typed into.
- **Click** reports what changed: window title, new/closed windows, front app, checkbox state, new focus.
- **Replace, don't select-all:** `Type` with `clear=true` replaces a field's whole contents inside the server
  (no cmd/ctrl+A needed); `Snapshot` with `full_values=true` shows complete field values (no copy needed).
  Tool descriptions say so, because the Gemini app interrupts runs with a consent pop-up on Shortcut
  select-all/copy/paste/cut and on the Clipboard tool.
- **ReportProblem** (all computers): agents call it when a tool misbehaves; it appends a JSON line to
  `problems.jsonl` next to `config.toml` (on the hub, tagged with the computer involved).
  `action="list"` returns recent open problems, `action="resolve"` with `id` closes one.

## Newer tools and the activity overlay (Windows)

One-time permission note: this release adds **Look, Browser, Batch and SiteMemory** (and ReportProblem /
Computers from earlier releases). After updating, approve them once in Gemini (Always allow). No tool is
added, renamed or removed after this.

- **Look** (Windows): free on-device reading of an image, a screen region/window, a screenshot of the whole
  screen, or a WAV file: text (Windows OCR), dominant colours, layout. `Screenshot(question=...)` is the same
  thing in one call. On macOS Look answers that it is not available yet.
- **Screenshot in text mode** also lists the text found on screen by OCR with click coordinates, and
  `Snapshot(diff=true)` returns only what changed since the previous Snapshot (a few dozen characters when
  nothing moved).
- **Background actions:** with `background = true`, Click/Type/Scroll/Shortcut/MultiSelect/MultiEdit and
  `App resize` act through UI Automation, Win32 messages or Chrome DevTools without touching your mouse,
  keyboard or focused window, also on windows that are covered or minimized (`Snapshot` with `window_handle`,
  then act by label). Every result says `background via ...` or why it fell back to real input.
- **Browser** (Windows and macOS): drives Chrome/Edge through the DevTools port (start the browser with
  `--remote-debugging-port=9222` and its own profile folder): tabs, navigate, read, click, fill, select,
  check, upload (file inputs), wait_for, eval, screenshot, and `form_inspect` / `form_fill` which fill a whole
  form in one call and read every field back. Nothing steals focus. Connections to the DevTools port are
  pooled, so long multi-step sessions are faster and survive a browser restart. `form_inspect` / `form_fill`
  also reach into Shadow DOM, same-origin iframes and ARIA comboboxes (typical job-site forms).
  `detect_blockers` reports CAPTCHAs / bot checks (never bypassed: skip the page or hand it to the human),
  login walls and cookie banners; `dismiss_blockers` only declines cookie banners and answers session
  keep-alive prompts. `configure_autonomy` denies notification/geolocation prompts, sets a fixed download
  folder, and cancels the page's own `confirm()` dialogs unless you pass `accept_confirm: true`.
- **Batch** (all computers): runs several tool calls in one round trip with per-step verification and
  timings, e.g. a whole job-application form. Durable: pass `task_id` to checkpoint each step to
  `<config dir>/tasks/` and `resume: true` to continue after a crash or timeout; put an `idempotency_key`
  on a step that must never run twice (submit, send); `parallel: true` runs independent steps together.
  String args may use `{{profile.<field>}}` from the private profile vault. Do not put
  select-all/copy/paste/cut shortcuts in steps.
- **SiteMemory** (all computers): remembers per-site notes (field names, quirks) in `site_memory.json`
  next to `config.toml` so the next visit is faster. Extra actions: `ledger` (status of durable Batch
  tasks), `history` (recent tool calls), `selftest` (health checks), and the **profile vault**:
  `profile_set` / `profile_get` / `profile_list` / `profile_delete` keep personal fields (name, email,
  resume path) in `<config dir>/profiles/<name>.json`, readable only by your user (0600 on macOS/Linux,
  user-only ACL on Windows). Values are masked in `profile_get` and redacted from the `/ui` history and logs.
- **Activity overlay** (Windows): while the agent works, a click-through glow frames the target window, a
  cat paw glides to each click with a caption bubble, and a status bar at the top has **Pause** and **Stop**.
  Sizes follow the screen (shorter side / 1080, between 0.9 and 1.6) times `overlay_scale`.
  `overlay_scale` is your multiplier (default 0.85, range 0.35 to 1.5). Preview with
  `windows-mcp-rs.exe --overlay-demo`; write PNGs of the caption and bar at 1080p/1440p/2880x1800 with
  `--overlay-dump-png <folder>`.
- **/ui dashboard:** `http://127.0.0.1:<port>/ui` (this computer only, never through a tunnel) shows a live
  timeline of tool calls with Pause/Stop; the same Pause/Stop apply to every connected agent.
- **Tool timeouts:** every call has a hard limit (45 s, longer for PowerShell/Wait/Look/Batch), so a hung
  application cannot stall the server.

Optional `config.toml` keys (all under `[rust]`):

```toml
overlay = true            # false: no overlay windows at all
overlay_theme = "halftone" # halftone | pastel | neon | sakura
overlay_scale = 0.85      # your multiplier on the screen-relative size
media_probe = false       # true adds a hidden MediaProbe diagnostic tool (shows which media shapes a client passes through)
# gemini_api_key = ""     # OFF by default. Only a free-tier Google AI Studio key: Look then asks Gemini (gemini_model, look_daily_cap per day) instead of analysing on the device
```

## API keys and other agents

Every server accepts `Authorization: Bearer <key>` for any key in `[security] api_keys` (in addition to
OAuth tokens). The installers create one key per computer. Copy-paste setup for Claude Code, Claude Desktop,
Codex, Cursor and Gemini CLI: [AGENTS.md](AGENTS.md).

## Install (one line, no admin)

Open PowerShell on the PC and run:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-windows.ps1)))
```

Or offline: unzip `windows-mcp-rs-windows-x64.zip` and double-click `install.cmd`.

The installer:
1. downloads/copies `windows-mcp-rs.exe` to `%USERPROFILE%\.windows-mcp\bin`
2. installs Tailscale if missing (sign in once in the window that opens)
3. creates the logon task `WindowsMCP-Gemini` and starts the server on 127.0.0.1:8000
4. publishes it at `https://<pc>.<tailnet>.ts.net/mcp` with Tailscale Funnel
5. prints the URL and Client ID and copies the Client Secret to the clipboard

## Add it to Gemini (once per PC)

gemini.google.com > Settings (gear, bottom left) > **Developer Mode** > Choose an app >
**Create new** > MCP Server URL > Additional settings **Show more** > Client ID, paste
Client Secret > **Next** > **Agree** > **Connect**. It then shows up in Gemini on every
device signed in to the same Google account.

## Built-in behaviour for Gemini

- **No prompts on the PC:** the server never shows confirmation popups. In Gemini, set the connector's
  actions to Always allow once: More > Customize > Connectors > (this PC) > both groups > **Always allow**.
- **Background mode** (`background = true` in config.toml): Click, Type and Scroll on an element drive it
  through UI Automation (invoke, set value, toggle, select, expand, scroll), so your mouse, keyboard and
  focused window are left alone while you keep working. Typing with Enter, right/double clicks, drags and
  Shortcut still use the real keyboard and mouse.
- **Text screenshots** (`images = false`): the Gemini app drops images returned by connectors, so
  Screenshot returns the full on-screen element list with click IDs instead.
- **Long jobs:** use Gemini **Task** mode. Multi-step tasks and follow-ups inside a task work; in plain
  Chat mode, Gemini currently fails tool calls after the first message of a chat (a Gemini-side issue).

## Everyday commands

| Task | Command |
|---|---|
| Show URL / Client ID again | `powershell -ExecutionPolicy Bypass -File "$env:USERPROFILE\.windows-mcp\install-windows.ps1"` |
| Print the secret | add `-ShowSecret` |
| Update to the newest version | re-run the one-line install (keeps credentials, API keys and hub settings) |
| Uninstall | add `-Uninstall` |
| Logs | `%USERPROFILE%\.windows-mcp\rs.log`, `rs.err.log` |

## For AI agents setting this up

Follow exactly; every step is non-interactive except the two marked HUMAN.

1. Requirements: Windows 10/11 x64, PowerShell 5.1+, internet. No admin, no Python, no Rust.
2. Run the one-line install above. Exit code 0 and the line `Public endpoint verified` mean success.
   - If it prints `Tailscale is installed but not signed in`: HUMAN signs in to Tailscale in the browser window, then re-run.
   - If it prints `Funnel ... not reachable`: Funnel is not allowed for the tailnet. HUMAN enables it at
     https://login.tailscale.com/admin/acls (nodeAttrs `funnel`), then re-run.
3. Verify locally: `irm http://127.0.0.1:8000/health` returns `ok`.
4. Verify publicly: `irm https://<pc>.<tailnet>.ts.net/.well-known/oauth-protected-resource/mcp` returns JSON with `resource`.
5. Add the connector in Gemini (steps above). Never type the Client Secret yourself:
   it is already on the clipboard, HUMAN pastes it and clicks **Agree** on Google's consent screen.
6. To use it from coding agents (Claude Code, Codex, Cursor, Gemini CLI), use an API key: see AGENTS.md.

Rollback: `install-windows.ps1 -Uninstall` removes the task, the program and the Funnel;
the config with the OAuth credentials stays in `%USERPROFILE%\.windows-mcp\config.toml`.

## macOS (Apple silicon)

Same tools, same names and schemas, driven by the macOS Accessibility API. Install with one line in
Terminal (no sudo):

```bash
curl -fsSL https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-mac.sh | bash
```

The installer:
1. builds the server from source if `cargo` is installed, otherwise downloads the release asset
   `mac-mcp-rs-aarch64-apple-darwin`, and installs it as `~/.mac-mcp/bin/mac-mcp-rs`
2. signs it with a local self-signed certificate (identifier `com.windowsmcp.server`, private keychain in
   `~/.mac-mcp/signing`), so the Accessibility permission survives updates
3. creates `~/.mac-mcp/config.toml` (new OAuth client, port 8000, `images = false`, `background = true`)
4. adds the LaunchAgents `com.windowsmcp.server` (runs at login, restarted if it exits) and
   `com.windowsmcp.updater` (at login and daily: installs a newer GitHub release, swaps the binary
   atomically and restarts the server; log in `~/.mac-mcp/update.log`)
5. publishes `https://<mac>.<tailnet>.ts.net/mcp` with `tailscale funnel --bg 8000`; if the Mac already has a
   Tailscale serve/funnel configuration it leaves it alone and prints it
6. prints the URL and Client ID and copies the Client Secret to the clipboard

**One-time permission (HUMAN):** System Settings > Privacy & Security > **Accessibility** > turn on
`mac-mcp-rs` (`~/.mac-mcp/bin/mac-mcp-rs`; if it is not listed, click + , press Cmd+Shift+G and paste the
path). Without it the server still answers, but Snapshot shows only the window list and Click/Type/Scroll/
Move/Shortcut return a message saying exactly this. Screen Recording is only needed if you set `images = true`.

How the Windows tools map on macOS:

| Tool | macOS |
|---|---|
| Snapshot / Screenshot | Accessibility tree of the visible windows, menu bar and Dock with `[id:N]` labels and screen-point coordinates; `use_dom=true` reads the focused Chrome/Edge/Brave page (DevTools port if open, else the page's accessibility tree) |
| Click / Type / Scroll / MultiSelect / MultiEdit | background first: AXPress / AXShowMenu / set AXValue (+AXConfirm for Enter) / scroll bar value / AXSelectedRows; real CGEvent mouse and keyboard only if that fails |
| Move / Shortcut | real CGEvent input (`cmd+c`; `win` also means Command) |
| App | `launch` = `open -a` (fuzzy name from /Applications), `switch` = AX raise, `resize` = AX position/size |
| PowerShell | `pwsh` if installed, otherwise `/bin/zsh -lc` (the output says which) |
| Registry | `defaults` domains (`path = com.apple.dock`, `name = autohide`); Windows registry paths return an explanation |
| Clipboard / Notification / Process | pbcopy/pbpaste, `osascript display notification`, ps/kill |
| FileSystem / Scrape / Wait / WaitFor / DisplayInventory | shared code / curl / NSScreen + CGDisplay |

| Task | Command |
|---|---|
| Show URL / Client ID again | `bash ~/.mac-mcp/install-mac.sh --no-clipboard` |
| Print the secret | `bash ~/.mac-mcp/install-mac.sh --show-secret` |
| Update now | `bash ~/.mac-mcp/install-mac.sh --update` (or re-run the one-line install) |
| Uninstall | `bash ~/.mac-mcp/install-mac.sh --uninstall` |
| Logs | `~/.mac-mcp/rs.err.log`, `~/.mac-mcp/update.log` |
| Tests | `python3 tests/mac/mac_test.py http://127.0.0.1:8000` (opens and closes its own test window) |

Release asset for the installer/updater: attach the binary built on a Mac
(`cargo build --release` -> `target/release/windows-mcp-rs`) to a GitHub release as
`mac-mcp-rs-aarch64-apple-darwin`. The updater installs it when the release tag differs from
`~/.mac-mcp/version`.

## Linux (x86_64, X11)

Agents on the same computer need one command. No service, port or key.

```bash
sudo apt-get install -y xdotool wmctrl x11-utils
cargo build --release          # needs Rust, https://rustup.rs
./target/release/windows-mcp-rs --connect-installed
```

It adds itself to the agents it finds (Claude Code, Codex, Antigravity, Gemini CLI, Cursor,
VS Code Copilot, Devin, LM Studio). Each one then starts it when needed, and it stops when the
agent leaves. Keep the file where it is, since that path is what was registered.

| What you want | Command |
|---|---|
| See what is connected | `./target/release/windows-mcp-rs --client-status` |
| Remove one agent | `./target/release/windows-mcp-rs --remove-client claude` |

To reach this computer from another one, run it as a server with `--config` as shown above.

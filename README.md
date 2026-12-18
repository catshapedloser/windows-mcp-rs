# windows-mcp-rs (CircuitPaw Pilot)

A local program that lets an AI agent look at your screen and use your mouse, keyboard and apps the way you would. It runs on macOS, Windows and Linux, and it can reach an iPhone too.

## What it looks like (example, not a recording)

There is no demo video in this repo yet. This is a written example of one run:

1. You type: "Open TextEdit and write a grocery list: eggs, milk, bread."
2. The agent looks at the screen, opens TextEdit, types the list and reads it back to check.
3. TextEdit comes to the front with the words on the page.
4. To stop it: double Esc (macOS), the Stop button on the overlay bar (Windows), or say "pilot stop" in the Mac app.

## Just set it up and use it

You do not write code. You paste one or two lines.

### macOS (Apple silicon)

1. Open Terminal. Paste this and press return:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-mac.sh | bash
   ```

2. Open System Settings, then Privacy & Security, then Accessibility. Turn on `mac-mcp-rs`. It needs this to click and type.
3. Check it works. If this answers `ok`, the server is up:

   ```bash
   curl -fsS http://127.0.0.1:8000/health
   ```

The installer also turns on Tailscale Funnel. That puts the server on the internet behind a key. To keep it on this Mac only, add `--no-funnel`: `curl ... | bash -s -- --no-funnel`. If the installer says no release was found, install Rust and run `dist/install-mac.sh --from-source` from a clone of this repo (not run for this doc).

### Windows (10 or 11, 64-bit)

1. Open PowerShell. Paste this and press enter:

   ```powershell
   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-windows.ps1)))
   ```

2. Check it works. This should answer the same way as on the Mac (not run for this doc):

   ```powershell
   irm http://127.0.0.1:8000/health
   ```

The installer also sets up Tailscale Funnel. Add `-NoFunnel` to the end of step 1 to keep it local (not run for this doc).

### Linux (x86_64, X11 desktop, Debian or Ubuntu)

1. Install the tools:

   ```bash
   sudo apt-get install -y xdotool wmctrl x11-utils build-essential
   ```

2. Install Rust from https://rustup.rs, then build it:

   ```bash
   cargo build --release
   ```

3. Connect the agents on this computer:

   ```bash
   ./target/release/windows-mcp-rs --connect-installed
   ```

Check it works: `./target/release/windows-mcp-rs --version` prints a version. `--client-status` shows which agents are connected.

## Connect your agent

The Mac and Windows servers listen on port 8000 on this computer, and they need a key. The installer wrote the key to its config file. Copy it into an environment variable, so the key never shows on screen.

- Mac: `export COMPUTERS_KEY="$(sed -n 's/^api_keys *= *\["\([^"]*\)".*/\1/p' ~/.mac-mcp/config.toml)"`
- Windows: `$env:COMPUTERS_KEY = (Select-String '^api_keys\s*=\s*\["([^"]+)"' "$env:USERPROFILE\.windows-mcp\config.toml").Matches.Groups[1].Value`

**Claude Code** (The shell fills in the key, so Claude Code saves it in its own config)

```bash
claude mcp add --transport http computers http://127.0.0.1:8000/mcp --header "Authorization: Bearer $COMPUTERS_KEY"
```

**Claude Desktop** (Needs Node.js; Settings > Developer > Edit Config)

```json
{
  "mcpServers": {
    "computers": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "http://127.0.0.1:8000/mcp", "--header", "Authorization:Bearer ${COMPUTERS_KEY}"],
      "env": { "COMPUTERS_KEY": "<key>" }
    }
  }
}
```

**Codex CLI** (`~/.codex/config.toml`, and `export COMPUTERS_KEY=...` in the same shell)

```toml
[mcp_servers.computers]
url = "http://127.0.0.1:8000/mcp"
bearer_token_env_var = "COMPUTERS_KEY"
```

**Cursor** (`~/.cursor/mcp.json`). Cursor reads this file as written, so the key goes in the file

```json
{
  "mcpServers": {
    "computers": {
      "url": "http://127.0.0.1:8000/mcp",
      "headers": { "Authorization": "Bearer <key>" }
    }
  }
}
```

**Gemini CLI** (`~/.gemini/settings.json`). Same as Cursor: the key goes in the file

```json
{
  "mcpServers": {
    "computers": {
      "httpUrl": "http://127.0.0.1:8000/mcp",
      "headers": { "Authorization": "Bearer <key>" }
    }
  }
}
```

Keep any file that holds a key private. For a second computer, use its address through the hub (see [SETUP.md](SETUP.md)). More blocks are in [AGENTS.md](AGENTS.md).

## For avid learners

The full tour is [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). The short version:

- **Three layers.** An HTTP front door checks your key and reads the tool call (`src/mcp.rs`, `src/oauth.rs`). A shared tool layer runs the pause and stop check, the journal, the safety gate and the timeout (`src/tools.rs`). An OS backend does the work: Accessibility on macOS, UI Automation on Windows, X11 on Linux.
- **One tool call, in order.** Check the key, take the `computer` argument off, check the run state, route the call to this machine, another computer (hub), or the iPhone, run the safety gate if it is on, run under a timeout (45 seconds by default), then the OS call. The result comes back as text, with a picture if you ask.
- **Stop controls are in the code.** The run state (Running, Paused, Stopped) is checked before each call. On macOS, real input pauses automation, and double Esc or Ctrl+Space stops it. The confirmation gate is off by default. None of these were tested end to end for this doc.
- **Languages.** Rust for the server and backends. Swift for the Mac and iPhone apps. Objective-C for the Apple framework wrappers. C and C++ for the pixel diff. Python only in tests.
- **Models.** This repo trains nothing and has no model weights. The model id picks the provider: an OpenAI key, the ChatGPT plan through the Codex CLI, Claude through the Claude Code CLI, Gemini through Antigravity, or a local `llama-server` you set up. Token savings come from smaller pictures, text mode, diffs and stable element ids. See [docs/MODELS.md](docs/MODELS.md).
- **Testing.** 800 or more unit tests in the source. CI runs them on one thread and runs the cross-OS checks. `tests/tool_surface.py` catches an accidental tool-list change, but CI does not run it yet. How to run it all is in [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md).
- **Against Skydive.** See [docs/COMPARISON.md](docs/COMPARISON.md). Every claim has a source and a read date. We have not run a head-to-head test.

## Known gaps

- Linux: `Snapshot` lists windows, not the accessibility tree. `MultiSelect` and `MultiEdit` reply without doing anything. `Registry` is Windows only.
- The Mac app is not in the release workflow (`.github/workflows/release.yml` builds the server binaries only). You build it with `scripts/package-pilot.sh`, which needs Xcode, macOS 26 and the signing keychain the installer makes.
- The local Holo4 model is not downloaded for you. You bring the files and llama.cpp.
- There is no LICENSE file yet.
- `SETUP.md` and `dist/SETUP.md` still lead with Gemini. The frozen tool list in `baseline/tools_list.json` has 24 tools.

## More docs

- [SETUP.md](SETUP.md): Full setup, hubs, every flag
- [AGENTS.md](AGENTS.md): Agent connection blocks
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/MODELS.md](docs/MODELS.md), [docs/COMPARISON.md](docs/COMPARISON.md), [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md)
- [docs/Pilot-Agent.md](docs/Pilot-Agent.md): How an agent drives the Mac app


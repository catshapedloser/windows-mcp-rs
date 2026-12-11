# Windows MCP for Gemini: setup on any Windows PC

Lets the Gemini app (web, desktop, phone) see and control a Windows PC: screenshots,
clicks, typing, apps, Chrome pages, files. Each PC runs its own small server and gets
its own address; you add one Gemini connector per PC.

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
| Update to the newest version | re-run the one-line install (keeps credentials) |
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
6. Do not add this server to Claude Code, Cline, Codex or Gemini CLI; it is for the Gemini app.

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

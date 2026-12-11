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

## macOS

Not supported yet: the server uses Windows UI Automation and capture APIs. A macOS port is planned.

# windows-mcp-rs

A fast, native Rust MCP server that lets the **Gemini app** (web, desktop, phone) see and control a
Windows PC: UI-tree snapshots with click IDs, background clicks/typing via UI Automation, Chrome page
reading, PowerShell, files, processes, apps. Drop-in compatible with the tool names and schemas of
[windows-mcp](https://pypi.org/project/windows-mcp/), with OAuth 2.0 (PKCE) built in and no popups.

## Install on a Windows PC (one line, no admin)

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-windows.ps1)))
```

It installs Tailscale if missing, starts the server at logon, publishes it with Tailscale Funnel, prints
the URL and Client ID, and copies the Client Secret to the clipboard. Then add it in Gemini:
Settings > Developer Mode > Create new. Full steps (also for AI agents): [SETUP.md](SETUP.md).

| | stock Python | windows-mcp-rs |
|---|---|---|
| Snapshot | 6,474 ms | 158 ms |
| Chrome page read | 2,262 ms | 182 ms |
| Screenshot | 426 ms, 518 KB | 90 ms, 97 KB |
| RAM | 182 MB | 53-94 MB |

Build: Rust (GNU toolchain) + MinGW binutils, `cargo build --release`. macOS is not supported yet.

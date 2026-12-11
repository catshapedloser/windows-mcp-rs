# windows-mcp-rs

A fast, native Rust MCP server that lets the **Gemini app** (web, desktop, phone) see and control a
Windows PC or a Mac: UI-tree snapshots with click IDs, background clicks/typing via UI Automation, Chrome page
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

## Install on a Mac (Apple silicon, one line, no sudo)

```bash
curl -fsSL https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-mac.sh | bash
```

Same 20 tools with the same schemas, using the macOS Accessibility API (background AXPress / AXValue
actions, CGEvent input as fallback). It installs `~/.mac-mcp/bin/mac-mcp-rs` with a login LaunchAgent and a
daily auto-updater, publishes it with Tailscale Funnel, and prints the URL and Client ID. One click is
needed afterwards: System Settings > Privacy & Security > Accessibility > turn on `mac-mcp-rs`.
Details: [SETUP.md](SETUP.md#macos-apple-silicon).

Build: Windows: Rust (GNU toolchain) + MinGW binutils, `cargo build --release`. macOS: `cargo build --release`
on the Mac (Xcode command line tools); the release asset is named `mac-mcp-rs-aarch64-apple-darwin`.

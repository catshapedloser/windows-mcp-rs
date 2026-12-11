# windows-mcp-rs — setup report (2026-12-11)

## Python (stock windows-mcp 0.8.5) vs Rust (windows-mcp-rs), same machine

| Metric | Python | Rust |
|---|---|---|
| Cold start (via Scheduled Task) | 13,086 ms | 1,670 ms (direct launch: 555 ms median) |
| Resident RAM | 182 MB | 94 MB (53 MB idle) |
| Desktop Snapshot (median of 5) | 6,474 ms | 158 ms |
| Chrome tab DOM read (median of 5) | 2,262 ms | 182 ms |
| Screenshot (median of 5) | 426 ms | 90 ms |
| Screenshot payload | 518 KB PNG, 1728 px | 97 KB JPEG q75, 1280 px |
| Mouse Move | 531 ms | 0.6 ms |
| Parity suite | 17/22 | 22/22 (3 consecutive runs) |

Python's 5 failures: no RFC 9728 protected-resource metadata, no `WWW-Authenticate` on 401,
loopback-only OAuth redirects (Gemini can't complete sign-in), and its WaitFor/DOM output.
Its OAuth discovery also advertises `http://127.0.0.1:8000` publicly.

## Live configuration
- Public MCP URL: https://<pc>.<tailnet>.ts.net/mcp (Tailscale Funnel :443 -> 127.0.0.1:8000)
- Binary: `%USERPROFILE%\.windows-mcp\bin\windows-mcp-rs.exe` (4.2 MB, system DLLs only)
- Scheduled Task: `WindowsMCP-Gemini` (at logon, interactive session 2, self-restarting)
- Config / OAuth client: `%USERPROFILE%\.windows-mcp\config.toml`
- Rollback XML: `%USERPROFILE%\.windows-mcp\rollback-python-task.xml`

Rollback (one line):
`Stop-ScheduledTask WindowsMCP-Gemini; Get-Process windows-mcp-rs -EA 0 | Stop-Process -Force; Register-ScheduledTask -TaskName WindowsMCP-Gemini -Xml (Get-Content "$env:USERPROFILE\.windows-mcp\rollback-python-task.xml" -Raw) -Force; Start-ScheduledTask WindowsMCP-Gemini`

## Deviations from the brief
- `consent_countdown_seconds` and `[control]` don't exist in windows-mcp 0.8.5; telemetry is the
  `ANONYMIZED_TELEMETRY=false` env var (set in the start scripts). The Rust server has none of these.
- zstd compression omitted (needs a C library); gzip + brotli are on. WebP omitted (no pure-Rust lossy encoder); JPEG used.
- Built with the GNU toolchain + WinLibs binutils (no Visual Studio Build Tools on this PC).
- Snapshot skips windows that are completely covered by others (they can't be clicked anyway) and
  adds `[id:N]` labels to the tree text. Output text is equivalent, not byte-identical, to Python.
- Chrome DevTools fast path is used only if a DevTools port is open (Chrome doesn't open one by default); UIA cached read otherwise.
- OAuth: Rust adds refresh tokens, client_secret_basic, RFC 9728 metadata, and allows https redirects
  to Google domains (`[rust].redirect_host_suffixes`). Codes still need the client secret + PKCE.

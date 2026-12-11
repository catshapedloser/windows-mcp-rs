windows-mcp-rs - Windows desktop + Chrome control for the Gemini app (MCP connector)

INSTALL (any Windows 10/11 PC, no admin needed)
  1. Unzip this folder anywhere.
  2. Double-click install.cmd
     - installs Tailscale with winget if missing (sign in once when asked)
     - creates the background task "WindowsMCP-Gemini" (starts at logon)
     - turns on Tailscale Funnel and prints your connector URL + Client ID
  3. In Gemini, add a custom connector:
       URL: the printed https://<pc>.<tailnet>.ts.net/mcp
       Auth: OAuth, Client ID as printed, Client Secret:
       powershell -ExecutionPolicy Bypass -File install-windows.ps1 -ShowSecret

Each PC gets its own URL; add one connector per PC you want Gemini to control.
Funnel must be enabled for your tailnet (Tailscale admin console > Access controls).

UNINSTALL: double-click uninstall.cmd

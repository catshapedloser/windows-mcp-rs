# Connecting other agents (API key)

Each computer's server (and the hub) accepts `Authorization: Bearer <key>` on `/mcp` for any key listed in
its config, in addition to the Gemini OAuth sign-in:

```toml
[security]
api_keys = ["<key>"]   # ~/.mac-mcp/config.toml (Mac) or %USERPROFILE%\.windows-mcp\config.toml (Windows)
```

The installers create one key. Read it on that computer:

```bash
sed -n 's/^api_keys *= *\["\([^"]*\)".*/\1/p' ~/.mac-mcp/config.toml                      # Mac
```
```powershell
(Select-String '^api_keys\s*=\s*\["([^"]+)"' "$env:USERPROFILE\.windows-mcp\config.toml").Matches.Groups[1].Value   # Windows
```

Add more keys (one per agent, so you can revoke one) by extending the list and restarting the server
(Mac: `launchctl kickstart -k gui/$(id -u)/com.windowsmcp.server`; Windows: end the `windows-mcp-rs` process
of the `WindowsMCP-Gemini` task, it restarts itself). Keys must be at least 16 characters.

Use the **hub's** URL and key to reach every computer through one server (pass `computer` to any tool), or
one computer's own URL and key for just that one. Below, `URL` is `https://<computer>.<tailnet>.ts.net/mcp`
and `KEY` the key. Keep keys out of shared files; prefer environment variables where the client supports them.

## Claude Code

```bash
claude mcp add --transport http computers https://<hub>.<tailnet>.ts.net/mcp --header "Authorization: Bearer $KEY"
```

## Claude Desktop

Settings > Developer > Edit Config (`claude_desktop_config.json`), through the `mcp-remote` bridge (needs Node.js):

```json
{
  "mcpServers": {
    "computers": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "https://<hub>.<tailnet>.ts.net/mcp", "--header", "Authorization:Bearer ${COMPUTERS_KEY}"],
      "env": { "COMPUTERS_KEY": "<key>" }
    }
  }
}
```

## Codex CLI

`~/.codex/config.toml`:

```toml
[mcp_servers.computers]
url = "https://<hub>.<tailnet>.ts.net/mcp"
bearer_token_env_var = "COMPUTERS_KEY"   # export COMPUTERS_KEY=<key>
```

## Cursor

`~/.cursor/mcp.json` (or `.cursor/mcp.json` in a project):

```json
{
  "mcpServers": {
    "computers": {
      "url": "https://<hub>.<tailnet>.ts.net/mcp",
      "headers": { "Authorization": "Bearer <key>" }
    }
  }
}
```

## Gemini CLI

`~/.gemini/settings.json`:

```json
{
  "mcpServers": {
    "computers": {
      "httpUrl": "https://<hub>.<tailnet>.ts.net/mcp",
      "headers": { "Authorization": "Bearer <key>" }
    }
  }
}
```

## Check a key

```bash
curl -s -H "Authorization: Bearer $KEY" https://<computer>.<tailnet>.ts.net/hub/status
# {"ok":true,"name":"...","os":"macOS","version":"0.2.0","hub":true}
```

Agents: call `Computers` first to see which computers are online, then pass `computer` to the other tools.

## Keep the tool list stable
Gemini resets every "Always allow" permission when a connector's tool names change. Never add, remove or
rename top-level tools in a routine release; add features as optional parameters or `action` values on
existing tools. If a new tool is truly needed, batch it into one deliberate release and tell the owner to
re-approve permissions once.

## Live computer use and test integrity

Ana explicitly requires real computer use. Never pass off a scripted workflow, prerecorded input, simulator, canned answer, prebuilt artwork or mock as autonomous live work. Keep those checks clearly labeled and separate from user acceptance. Demonstrate fresh instructions through the shipping interface with the model choosing actions from the actual app state. Verify the effect in the target and disclose misses, manual steps and what was simulated. Never optimize for a known test prompt at the expense of the general behavior.

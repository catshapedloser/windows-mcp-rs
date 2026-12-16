#!/bin/bash
# Press the actual Agents button against isolated, disposable preferences.
set -eu
umask 077
: "$PILOT_APP" "$PILOT_TEST_WORK"
d=$(mktemp -d "$PILOT_TEST_WORK/addXXXXXX")
export PILOT_SOCKET="$d/live.sock" PILOT_STATE_DIR="$d" HOME="$d/sandbox"
export CODEX_HOME="$HOME/Codex" CLAUDE_CONFIG_DIR="$HOME/Claude" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
mkdir "$HOME"
cd "$HOME"
mkdir -p Codex Claude 'Library/Application Support/Claude' .lmstudio .gemini/config .local/bin \
  'Applications/Antigravity.app' 'Applications/Claude.app' 'Applications/LM Studio.app'
touch test-folder .local/bin/gemini
chmod 700 .local/bin/gemini
echo 'model_reasoning_effort = "medium"' >Codex/config.toml
for f in Claude/.claude.json 'Library/Application Support/Claude/claude_desktop_config.json' .lmstudio/mcp.json .gemini/config/mcp_config.json .gemini/settings.json;do
    printf '%s\n' '{"marker":42,"mcpServers":{"unchanged":{"command":"unrelated"}}}' >"$f"
done
rc=0
"$PILOT_APP/Contents/MacOS/Pilot" --self-test --enrollment-test > "$d/status.json" 2>"$d/app.err" || rc=$?
jq -c . "$d/status.json"
jq -e .passed "$d/status.json" >/dev/null
for f in Claude/.claude.json 'Library/Application Support/Claude/claude_desktop_config.json' .lmstudio/mcp.json .gemini/config/mcp_config.json .gemini/settings.json;do
    jq -e --arg cmd "$PILOT_APP/Contents/MacOS/PilotCore" '.marker==42 and .mcpServers.unchanged.command=="unrelated" and .mcpServers.circuitpaw_pilot.command==$cmd' "$f" >/dev/null
done
grep -q 'medium' Codex/config.toml
grep -qF "$PILOT_APP/Contents/MacOS/PilotCore" Codex/config.toml
exit "$rc"

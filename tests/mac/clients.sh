#!/bin/bash
# No model calls. Both vendor CLIs run only with disposable home directories.
set -eu
umask 077
: "${PILOT_CORE:?}" "${PILOT_TEST_WORK:?}"
[[ "$PILOT_CORE" = /* && "$PILOT_TEST_WORK" = /* && -x "$PILOT_CORE" ]] || exit 64
d=$(mktemp -d "$PILOT_TEST_WORK/clientXXXXXX")
export HOME="$d" CODEX_HOME="$d/Codex" CLAUDE_CONFIG_DIR="$d/Claude" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
mkdir -p "$CODEX_HOME" "$CLAUDE_CONFIG_DIR"
cd "$d"
printf '%s\n' 'model_reasoning_effort="medium"' >Codex/config.toml
printf '%s\n' '{"testMarker": 41}' > Claude/.claude.json
for client in codex claude;do
  "$PILOT_CORE" --client-status |jq -e --arg name "$client" '.[$name]=="available"' >/dev/null
  "$PILOT_CORE" --install-client "$client"
  "$PILOT_CORE" --client-status |jq -e --arg name "$client" '.[$name]=="registered"' >/dev/null
  "$PILOT_CORE" --install-client "$client" |grep -F 'Already connected'
  if [[ "$client" = codex ]];then
    grep -q -F "$PILOT_CORE" Codex/config.toml
    grep -q -F 'args = ["--stdio"]' Codex/config.toml
    grep -q 'medium' Codex/config.toml
    echo "Codex verified"
  else
    jq -e --arg core "$PILOT_CORE" '.testMarker==41 and .mcpServers.circuitpaw_pilot.command==$core and .mcpServers.circuitpaw_pilot.args==["--stdio"]' Claude/.claude.json >/dev/null
    echo "Claude Code verified"
  fi
  "$PILOT_CORE" --remove-client "$client"
  "$PILOT_CORE" --remove-client "$client" |grep -F 'Already removed'
  "$PILOT_CORE" --client-status |jq -e --arg name "$client" '.[$name]=="available"' >/dev/null
done
! grep -q 'circuitpaw_pilot' Codex/config.toml
jq -e '.testMarker==41 and (.mcpServers|has("circuitpaw_pilot")|not)' Claude/.claude.json >/dev/null
[[ $(find . -type f -name '*.before-pilot-*' -perm 0600 |wc -l) -eq 4 ]]
printf '\n[mcp_servers.circuitpaw_pilot]\ncommand="/other/client"\n' >>Codex/config.toml
cp Codex/config.toml keep
if "$PILOT_CORE" --install-client codex;then exit 9;fi
cmp keep Codex/config.toml
"$PILOT_CORE" --client-status |jq -e '.codex=="conflict"' >/dev/null
jq --arg path "$PILOT_CORE" '.mcpServers.paw={"command":$path,"args":["--stdio"]}' Claude/.claude.json > a
mv a Claude/.claude.json
"$PILOT_CORE" --client-status|jq -e '.claude=="alias"' >/dev/null
cp Claude/.claude.json keep
if "$PILOT_CORE" --install-client claude; then exit 8;fi
cmp keep Claude/.claude.json
echo "Two clients installed, read back, removed. Other settings and conflicting name preserved."

# Exercise the single connection action with six isolated configurations.
mkdir -p 'Library/Application Support/Claude' .lmstudio .gemini/config .local/bin \
  'Applications/Antigravity.app' 'Applications/Claude.app' 'Applications/LM Studio.app'
# Only check executable discovery for Gemini. Never run a third-party command.
touch .local/bin/gemini
chmod 700 .local/bin/gemini
desktop='Library/Application Support/Claude/claude_desktop_config.json'
lm=.lmstudio/mcp.json
agy=.gemini/config/mcp_config.json
gem=.gemini/settings.json
printf '%s\n' '{"marker":52,"mcpServers":{"existing":{"command":"elsewhere"}}}' > "$desktop"
printf '%s\n' '{"marker":52,"mcpServers":null}' > "$lm"
printf '%s\n' '{"marker":52,"mcpServers":{}}' > "$agy"
printf '%s\n' '{"marker":52}' > "$gem"
cp Codex/config.toml keepCodex
"$PILOT_CORE" --connect-installed >checks.json
jq -e '(.check==[]) and ((.added|sort)==["antigravity","desktop","gemini","lmstudio"]) and .clients.claude=="alias" and .clients.codex=="conflict"' checks.json >/dev/null
cmp keep Claude/.claude.json
cmp keepCodex Codex/config.toml
for file in "$desktop" "$lm" "$agy" "$gem";do
  jq -e --arg core "$PILOT_CORE" '.marker==52 and .mcpServers.circuitpaw_pilot=={"command":$core,"args":["--stdio"]}' "$file" >/dev/null
done
jq -e '.mcpServers.existing.command=="elsewhere"' "$desktop" >/dev/null
jq '.mcpServers.circuitpaw_pilot.disabled=true' "$agy" > a
mv a "$agy"; cp "$agy" keepAgy
jq '.mcpServers.circuitpaw_pilot.env={"EXAMPLE":"kept"}' "$lm" > a
mv a "$lm"; cp "$lm" keepLM
"$PILOT_CORE" --connect-installed | jq -e '.added==[] and .check==[] and .clients.antigravity=="disabled"' >/dev/null
if "$PILOT_CORE" --remove-client lmstudio; then exit 12;fi
if "$PILOT_CORE" --install-client antigravity; then exit 13;fi
cmp "$agy" keepAgy;cmp "$lm" keepLM
"$PILOT_CORE" --remove-client desktop
"$PILOT_CORE" --remove-client gemini
jq -e '.marker==52 and (.mcpServers|keys)==["existing"]' "$desktop" >/dev/null
jq -e '.marker==52 and .mcpServers=={}' "$gem" >/dev/null
echo "6 setup paths verified. Idempotent bulk add, opt-out, alias, custom settings and removal verified."

# Two files can coexist on real machines. Only an explicit override
# redirects the user scope into a separate config directory.
unset CLAUDE_CONFIG_DIR
mkdir -p .claude
echo '{"mcpServers":{}}' > .claude/.claude.json
jq -n --arg core "$PILOT_CORE" '{mcpServers:{circuitpaw_pilot:{command:$core,args:["--stdio"],type:"stdio",env:{}}}}' > .claude.json
cp .claude.json keep
"$PILOT_CORE" --client-status |jq -e '.claude=="registered"' >/dev/null
"$PILOT_CORE" --connect-installed claude |jq -e '.check==[] and .added==[] and .clients.claude=="registered"' >/dev/null
cmp keep .claude.json
echo "Claude Code user path wins over an obsolete nested file."

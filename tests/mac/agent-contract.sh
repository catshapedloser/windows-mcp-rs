#!/bin/bash
# Requires an isolated, already running local socket and the signed core.
set -euo pipefail
umask 077
: "$PILOT_STATE_DIR" "$PILOT_CORE" "$PILOT_SOCKET"
[[ "$PILOT_SOCKET" = "$PILOT_STATE_DIR/private.sock" && -S "$PILOT_SOCKET" ]]
d="$PILOT_STATE_DIR/contract"
mkdir "$d"
request() {
    jq -nc --arg method "$1" --argjson params "$2" '{jsonrpc:"2.0",id:23,method:$method,params:$params}' | "$PILOT_CORE" --stdio
}
invoke(){
    request tools/call "$(jq -nc --arg name "$1" --argjson args "$2" '{name:$name,arguments:$args}')"
}
request initialize '{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"Pilot test","version":"1"}}' >"$d/hello"
jq -e '.result|(.instructions|contains("pilot://guide")) and (.capabilities|has("resources") and has("prompts")) and (._meta.nativeVersion|length>0)' "$d/hello" >/dev/null
request tools/list '{}' >"$d/tools.json"
jq -e '.result.tools|length==25' "$d/tools.json" >/dev/null
request resources/list '{}' >"$d/resources"
jq -e '[.result.resources[].uri|select(startswith("pilot://"))]|length==2' "$d/resources" >/dev/null
request resources/read '{"uri":"pilot://guide"}' | jq -er '.result.contents[0].text' > "$d/guide"
grep -q 'pilot_stream' "$d/guide"
request resources/read '{"uri":"pilot://availability"}' |jq -ec '.result.contents[0].text|fromjson' >"$d/host"
invoke WaitFor '{"condition":"pilot_status","timeout":1}' | jq -ec '.result.content[0].text|fromjson' >"$d/verified"
jq -s -e '.[0]==.[1] and .[0].awake and (.[0].input_queued|not)' "$d/host" "$d/verified" >/dev/null
request prompts/list '{}' > "$d/available"
for p in listen walkthrough background;do
    jq -e --arg n "pilot:$p" 'any(.result.prompts[];.name==$n)' "$d/available" >/dev/null
    request prompts/get "{\"name\":\"pilot:$p\"}" |jq -e '.result.messages[0]|.role=="user" and (.content.text|contains("pilot://guide"))' >/dev/null
done
# A future dependency must reject the entire plan, even the earlier write.
invalid=$(jq -nc --arg path "$d/unexpected" '{parallel:true,steps:[
    {tool:"FileSystem",args:{mode:"write",path:$path,content:"early effect"}},
    {tool:"Wait",args:{duration:0},depends_on:[2]}
]}')
invoke Batch "$invalid" > "$d/invalid"
jq -e '.result.isError and (.result.content[0].text|contains("requires an earlier"))' "$d/invalid" >/dev/null
[[ ! -e "$d/unexpected" ]]
# Verify the observer cannot run ahead of a writer even with parallel=true.
valid=$(jq -nc --arg path "$d/completed" '{parallel:true, steps:[
    {tool:"Wait",args:{duration:0.05},save_as:"ready"},
    {tool:"FileSystem",args:{mode:"write",path:$path,content:"independent result"},depends_on:["ready"]},
    {tool:"FileSystem",args:{mode:"read",path:$path},verify_contains:"independent result",depends_on:[1]}
]}')
invoke Batch "$valid" >"$d/valid"
jq -e '(.result.isError|not) and (.result.content[0].text|contains("3/3 steps succeeded"))' "$d/valid" >/dev/null
[[ $(cat "$d/completed") == "independent result" ]]
if jq -e '.desktop==false' "$d/verified" >/dev/null;then
    invoke WaitFor '{"condition":"pilot_desktop","timeout":0.2}' >"$d/held"
    jq -e '.result.isError and (.result.content[0].text|contains("No input queued"))' "$d/held" >/dev/null
fi
jq -nc --slurpfile os "$d/verified" '{local_tools:25,resources:2,prompts:3,invalid_prevented:true,ordered:true,host:$os[0]}'

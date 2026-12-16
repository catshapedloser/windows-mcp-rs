#!/bin/bash
# Only our own AppKit panel can be targeted, whether foreground or behind.
set -euo pipefail
umask 077
: "$PILOT_STATE_DIR" "$PILOT_SOCKET" "$PILOT_CORE" "$PILOT_ORDERS_APP"
[[ "$PILOT_SOCKET" == "$PILOT_STATE_DIR/private.sock" ]]
d="$PILOT_STATE_DIR/focus"
mkdir "$d"
cp "$(dirname "$0")/parts-requests.csv" "$d/"
flag=''
if [[ "$1" == foreground ]];then
  idle=$(ioreg -c IOHIDSystem | awk '/HIDIdleTime/ {print int($NF/1e9); exit}' || true)
  [[ "$idle" -ge 120 ]] || { echo "Active. No foreground test started.";exit 75; }
  flag=--foreground
elif [[ "$1" != background ]];then exit 2;fi
"$PILOT_ORDERS_APP" "$d" "$flag" >"$d/app.log" 2>&1 & pid=$!
finish(){ touch "$d/close";wait "$pid" || true; }
trap finish EXIT
for i in {1..120};do
  if [[ -s "$d/result.json" ]];then
    if [[ "$1" == background ]] || jq -e '.focusSamples>0' "$d/result.json" >/dev/null; then break;fi
  fi
  if ! kill -0 "$pid" 2>/dev/null;then echo 'Focus unavailable';exit 75;fi
  sleep .015
done
w=$(jq -er --argjson pid "$pid" --arg mode "$1" 'select(.pid==$pid and (.closed|not) and (.released|not) and .foregroundTest==($mode=="foreground") and ((.focusSamples>0)==.foregroundTest))|.window' "$d/result.json")
[[ "$w" -gt 0 ]]
jq -nc --argjson w "$w" --arg path "$d/parts-requests.csv" '
def put($n;$p): {tool:"Type",args:{window_handle:$w,background:true,clear:true,label:$n},from_json:{result:"order",text:$p}};
{id:12,jsonrpc:"2.0",method:"tools/call",params:{name:"Batch",arguments:{steps:[
{tool:"Snapshot",args:{window_handle:$w,use_dom:false,use_ui_tree:true,use_annotation:false,use_vision:false},verify_contains:"Request number"},
{tool:"FileSystem",args:{mode:"read",path:$path,pilot_table:{status:"open",draft:true}},save_as:"order",verify_contains:"P416"},
put(0;"/highest/id"),put(1;"/highest/team"),put(2;"/draft"),
{tool:"Click",args:{window_handle:$w,label:4,background:true}}
]}}}' | "$PILOT_CORE" --stdio >"$d/output"
finish;trap - EXIT
jq -r '.result.content[0].text|split("\n")|.[1],.[-1]' "$d/output"|cut -c1-130
jq -e '.result.isError==false' "$d/output" >/dev/null
jq -ec --arg mode "$1" 'select(.closed and .saved and (.reviewed|not) and (.changedClipboard|not) and (.released|not) and ((.focusSamples>0)==($mode=="foreground")) and .request=="P416" and .team=="Parts" and (.reply|contains("$466.95")))|del(.window,.fields,.pid,.reply)' "$d/result.json"
jq -er '[.request,.team,.reply]|join("\n")' "$d/result.json" |cmp - "$d/Reply.txt"

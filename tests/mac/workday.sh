#!/bin/bash
# Explicit fixtures only. One MCP tools/call determines the largest request
# and fills a dedicated form, plus an optional independent Cocoa app.
set -euo pipefail
umask 077
: "$PILOT_STATE_DIR" "$PILOT_SOCKET" "$PILOT_CORE"
[[ "$PILOT_SOCKET" = "$PILOT_STATE_DIR/private.sock" ]]
d="$PILOT_STATE_DIR/workday"
mkdir -p "$d"
echo "$d"
p="$(cd "$(dirname "$0")";pwd)/parts-requests.csv"
child=''
cleanup(){
 if [[ -n "$child" ]];then touch "$d/close";wait "$child" || true;child='';fi
}
trap cleanup EXIT
window=0
if [[ -n "${PILOT_INTAKE:-}" ]];then
 [[ "$PILOT_INTAKE" == */intake ]]
 "$PILOT_INTAKE" "$d" > "$d/form.log" 2>&1 & child=$!
 for i in {1..100};do [[ -s "$d/result.json" ]] && break;sleep .02;done
 window=$(jq -re --argjson pid "$child" 'select(.pid==$pid and (.closed|not))|.window' "$d/result.json")
 [[ "$window" -gt 0 ]]
fi
call(){
 jq -nc --arg tool "$1" --argjson a "$2" '{id:99,jsonrpc:"2.0",method:"tools/call",params:{name:$tool,arguments:$a}}'| "$PILOT_CORE" --stdio
}
check='{"action":"eval","port":9223,"tab":"Pilot test","js":"JSON.stringify([document.querySelector(\"#ticket\").value, document.querySelector(\"contact-panel\").shadowRoot.querySelector(\"#team\").value,document.querySelector(\"iframe\").contentDocument.querySelector(\"#draft\").value,document.querySelector(\"#count\").textContent,location.pathname.endsWith(\"/tests/web/pilot-lab.html\")])"}'
call Browser "$check" > "$d/scope.json"
jq -e '.result.content[0].text|split("\n")[0]|fromjson|.[4]==true and .[3]=="0 submissions"' "$d/scope.json" >/dev/null
reset='{"action":"form_fill","port":9223,"tab":"Pilot test","fields":{"#ticket":"P314","#team":"Service","#draft":"Pending staff review"}}'
call Browser "$reset" >"$d/initial.json"
jq -e '.result.isError==false and (.result.content[0].text|contains("3 filled & verified"))' "$d/initial.json" >/dev/null
jq -cn --arg p "$p" --argjson w "$window" '
{parallel:true,steps:([
 {tool:"FileSystem",args:{mode:"read",path:$p,pilot_table:{status:"open",draft:true}},save_as:"parts",verify_contains:"$533.09"},
 {tool:"Browser",args:{action:"form_inspect",port:9223,tab:"Pilot test"},verify_contains:"Pilot test"},
 (if $w>0 then {tool:"Snapshot",args:{window_handle:$w,use_ui_tree:true,use_vision:false,use_annotation:false},verify_contains:"Request number"} else empty end),
 {tool:"Browser",args:{action:"form_fill",port:9223,tab:"Pilot test"},from_json:{result:"parts",fields:{"#ticket":"/highest/id","#team":"/highest/team","#draft":"/draft"}},verify_contains:"3 filled & verified"}
]+(if $w>0 then [
 {tool:"Type",args:{clear:true,background:true,window_handle:$w,label:0},from_json:{result:"parts",text:"/highest/id"},depends_on:[]},
 {tool:"Type",args:{clear:true,background:true,window_handle:$w,label:1},from_json:{result:"parts",text:"/highest/team"},depends_on:[4]}
 ] else [] end))}' >"$d/request.json"
jq -nc --slurpfile args "$d/request.json" '{jsonrpc:"2.0",id:3,method:"tools/call",params:{name:"Batch",arguments:$args[0]}}' >"$d/call.json"
t0=$(jq -n now)
"$PILOT_CORE" --stdio <"$d/call.json" >"$d/receipt.json"
t1=$(jq -n now)
jq -c '.result|{isError,summary:(.content[0].text|split("\n")|.[0:2])}' "$d/receipt.json" |cut -c1-360
if [[ "${EXPECT_NO_AX:-0}" == 1 ]];then
 cleanup
 jq -e '.result.isError==true and (.result.content[0].text|test("DESKTOP_UNAVAILABLE|FAIL Snapshot"))' "$d/receipt.json" >/dev/null
 jq -e '.closed and (.request=="") and (.team=="") and .focus==0 and .clipboard_delta==0' "$d/result.json" >/dev/null
 call Browser "$check" >"$d/locked.json"
 jq -e '.result.content[0].text|split("\n")[0]|fromjson|.[0]=="P314" and .[1]=="Service" and .[2]=="Pending staff review" and .[3]=="0 submissions"' "$d/locked.json" >/dev/null
 echo '{"held":true,"native_unchanged":true,"browser_unchanged":true}'|tee "$d/negative.json"
 exit 0
fi
jq -e '.result.isError==false' "$d/receipt.json" >/dev/null
call Browser "$check" >"$d/after.json"
jq -ce '.result.content[0].text|split("\n")[0]|fromjson|select(.[4] and .[0]=="P416" and .[1]=="Parts" and (.[2]|contains("P416") and contains("$466.95") and contains("Desktop label printer")) and .[3]=="0 submissions")' "$d/after.json" >"$d/browser.json"
if [[ "$window" -gt 0 ]];then
 cleanup
 jq -e '.closed and .request=="P416" and .team=="Parts" and .focus==0 and .inert==0 and (.ready|not) and .clipboard_delta==0' "$d/result.json" >/dev/null
fi
# An ambiguous result must never write even the first of three fields.
sed 's/^P509,.*/P509,Open,Facilities,Power strip,1,466.95,466.95,USD/' "$p" >"$d/tied.csv"
jq -c --arg path "$d/tied.csv" '.steps=[.steps[0],.steps[1],(.steps[]|select(.tool=="Browser" and .args.action=="form_fill"))]|.steps[2].depends_on=[1]|.steps[0].args.path=$path|del(.steps[0].verify_contains)' "$d/request.json" >"$d/tied.json"
call Batch "$(cat "$d/tied.json")" > "$d/held.json"
jq -e '.result.isError==true and (.result.content[0].text|test("Tied|ambiguous"))' "$d/held.json" >/dev/null
call Browser "$check" >"$d/held-state.json"
jq -ce '.result.content[0].text|split("\n")[0]|fromjson' "$d/held-state.json" | cmp -s - "$d/browser.json"
jq -nc --argjson win "$window" --argjson start "$t0" --argjson finish "$t1" --slurpfile bound "$d/request.json" '{steps:($bound[0].steps|length),caller_ms:(($finish-$start)*1000),browser_readback:true,native_readback:($win>0),ambiguous_no_change:true,submitted:0}'|tee "$d/passed.json"

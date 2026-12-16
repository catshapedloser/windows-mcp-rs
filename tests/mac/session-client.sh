#!/bin/bash
# Local deterministic MCP client for the recorded acceptance test. It can
# change only this disposable form. No shell expansion of speech or UI data.
set -euo pipefail
umask 077
d=$PILOT_STATE_DIR
form="$PILOT_ORDERS/result.json"
[[ "$PILOT_SOCKET" == "$d/live.sock" && "$PILOT_ORDERS" == "$d/orders" && "$PILOT_ORDER_PID" -gt 0 ]]
w=$(jq -er --argjson pid "$PILOT_ORDER_PID" 'select(.pid==$pid and (.closed|not))|.window' "$form")
[[ "$w" -gt 0 ]]
mkfifo "$d/query" "$d/answer"
"$PILOT_CORE" --stdio <"$d/query" >"$d/answer" & cli=$!
exec 4>"$d/query";exec 5<"$d/answer"
finish(){ exec 4>&-;exec 5<&-;wait "$cli" || true; }
trap finish EXIT
n=0
call(){
 n=$((n+1))
 local line
 line=$(jq -cn --arg tool "$1" --argjson a "$2" --argjson id "$n" '{id:$id,jsonrpc:"2.0",method:"tools/call",params:{name:$tool,arguments:$a}}')
 printf '%s\n' "$line" >&4
 IFS= read -r reply <&5
 jq -re --argjson n "$n" 'select(.id==$n)|.result.content[0].text' <<<"$reply" >"$d/$n.out"
 if ! jq -e '.result.isError==false' <<<"$reply" >/dev/null;then
   echo "Step $n $1 failed";head -c 170 "$d/$n.out";exit 1
 fi
}
label(){
 grep -i -F "$1" "$d/tree" |sed -n 's/.*\[id:\([0-9][0-9]*\)\].*/\1/p'|head -1
}
guide(){
 local row data
 row=$(jq -ce --argjson k "$1" '.fields[$k]' "$form")
 data=$(jq -nc --argjson box "$row" --argjson w "$w" --arg name "$2" --arg info "$3" '{action:"annotate",shape:"rect",x:$box[0],y:$box[1],w:$box[2],h:$box[3],title:$name,message:$info,window_handle:$w,tag:"parts",ttl_ms:5200}')
 call Batch "$(jq -nc --argjson g "$data" '{steps:[{tool:"Notification",args:$g}]}')"
}
snapshot=$(jq -nc --argjson w "$w" '{window_handle:$w,use_vision:false,use_ui_tree:true,use_annotation:false}')
stage=ready
while :;do
 call WaitFor '{"condition":"pilot_stream","timeout":30}'
 words=$(jq -r '.instruction|ascii_downcase|gsub("[^a-z ]";"")' "$d/$n.out")
 printf '%s\t%s\n' "$stage" "$words" >>"$d/heard"
 case "$stage/$words" in
  'ready/fill out the form'|'ready/fill in the form'|'ready/fill out the form please')
    call Snapshot "$snapshot"
    cp "$d/$n.out" "$d/tree"
    number=$(label 'Request number');group=$(label 'Assigned team');note=$(label '"Reply"')
    store=$(label '"Save draft"')
    [[ -n "$number" && -n "$group" && -n "$note" && -n "$store" ]]
    steps=$(jq -nc --arg p "$PILOT_FOLDER/parts-requests.csv" --argjson w "$w" --argjson n "$number" --argjson t "$group" --argjson r "$note" '
      def field($k;$p): {tool:"Type",args:{label:$k,window_handle:$w,background:true,clear:true},from_json:{result:"parts",text:$p}};
      {steps:[
         {tool:"FileSystem",args:{mode:"read",path:$p,pilot_table:{status:"open",draft:true}},save_as:"parts",verify_contains:"$533.09"},
         field($n;"/highest/id"),field($t;"/highest/team"),field($r;"/draft")
      ]}')
    call Batch "$steps"
    cp "$d/$n.out" "$d/fields"
    for k in {1..30};do jq -e '.request=="P416" and .team=="Parts" and (.reply|contains("$466.95"))' "$form" >/dev/null && break; sleep .02;done
    jq -e '.request=="P416" and .team=="Parts" and (.reply|contains("$466.95"))' "$form" >/dev/null
    guide 2 "Draft ready" "I filled three fields. Nothing has been sent."
    stage=filled;;
  'filled/walk me through it'|'filled/walk me through this')
    guide 0 "1 of 3     Request" 'P416 is the largest open request at $466.95.'
    stage=first;;
  'first/next step'|'first/next')
    guide 1 "2 of 3     Team" "The request belongs to Parts. I copied that from the same row."
    stage=second;;
  'second/next step'|'second/next')
    guide 2 "3 of 3     Reply" "This asks for stock and price confirmation. It places no order."
    stage=third;;
  'third/save the form'|'third/save this form')
    action=$(jq -nc --argjson w "$w" --argjson b "$store" '{steps:[{tool:"Click",args:{background:true,window_handle:$w,label:$b}}]}')
    call Batch "$action"
    for k in {1..30};do test -s "$PILOT_ORDERS/Reply.txt" && break;sleep .02;done
    jq -er '[.request,.team,.reply]|join("\n")' "$form" |cmp -s - "$PILOT_ORDERS/Reply.txt"
    guide 4 "Saved locally" "Reply.txt matches all three fields."
    call WaitFor '{"condition":"pilot_disconnect","timeout":1}'
    echo "verified" >"$d/completed"
    break;;
  *) echo 'Unknown request, no operation';;
 esac
done

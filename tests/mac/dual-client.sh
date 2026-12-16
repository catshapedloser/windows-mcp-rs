#!/bin/bash
# Two persistent stdio clients with interleaved snapshots of independent
# click-through fixture windows. A label is only meaningful to its owner.
set -euo pipefail
umask 077
: "${PILOT_CORE:?}" "${PILOT_SOCKET:?}" "${PILOT_STATE_DIR:?}" "${PILOT_INTAKE:?}"
[[ "$PILOT_SOCKET" = "$PILOT_STATE_DIR/private.sock" && "$PILOT_INTAKE" == */intake ]]
d="$PILOT_STATE_DIR/duo"
mkdir -p "$d"/{red,blue}
"$PILOT_INTAKE" "$d/red" > "$d/red.log" 2>&1 & p1=$!
"$PILOT_INTAKE" "$d/blue" > "$d/blue.log" 2>&1 & p2=$!
finish(){
  touch "$d"/{red,blue}/close
  wait "$p1" "$p2" || true
}
trap finish EXIT
for i in {1..100};do [[ -s "$d/red/result.json" && -s "$d/blue/result.json" ]] && break; sleep .03;done
w1=$(jq -re --argjson pid "$p1" 'select(.pid==$pid)|.window' "$d/red/result.json")
w2=$(jq -re --argjson pid "$p2" 'select(.pid==$pid)|.window' "$d/blue/result.json")
[[ "$w1" -gt 0 && "$w2" -gt 0 && "$w1" -ne "$w2" ]]
mkfifo "$d"/{first,second,in1,in2}
"$PILOT_CORE" --stdio < "$d/in1" >"$d/first" & a1=$!
"$PILOT_CORE" --stdio < "$d/in2" >"$d/second" & a2=$!
exec 4>"$d/in1";exec 5<"$d/first";exec 6>"$d/in2";exec 7<"$d/second"
call(){
 local line code resp
 line=$(jq -cn --arg t "$3" --argjson args "$4" '{id:1,jsonrpc:"2.0",method:"tools/call",params:{name:$t,arguments:$args}}')
 printf '%s\n' "$line" >&"$1"
 IFS= read -r resp <&"$2"
 code=$(jq -r '.result.isError' <<< "$resp")
 echo "$3 error=$code" >>"$d/steps"
 [[ "$code" == "${5:-false}" ]] || { jq -r '.result.content[0].text' <<<"$resp"|head -2|cut -c1-165;exit 1; }
 if [[ "$3" == Snapshot ]];then grep -q 'id:0' <<<"$resp";fi
}
view(){ jq -cn --argjson id "$1" '{window_handle:$id,use_ui_tree:true,use_vision:false,use_annotation:false}'; }
write_label(){ jq -cn --arg value "$1" --argjson label "$2" --argjson win "$3" '{label:$label,text:$value,clear:true,background:true,window_handle:$win}'; }
call 4 5 Snapshot "$(view "$w1")"
call 6 7 Snapshot "$(view "$w2")"
# Try to use the other client's most recently scanned, identical target.
call 4 5 Type "$(write_label WRONG 0 "$w2")" true
call 4 5 Type "$(write_label P414 0 "$w1")"
call 6 7 Type "$(write_label P415 0 "$w2")"
call 4 5 Snapshot "$(view "$w1")"
call 6 7 Type "$(write_label Service 1 "$w2")"
call 4 5 Type "$(write_label Parts 1 "$w1")"
call 6 7 Click "{\"label\":2,\"window_handle\":$w2,\"background\":true}"
call 4 5 Click "{\"label\":2,\"window_handle\":$w1,\"background\":true}"
exec 4>&-;exec 5<&-;exec 6>&-;exec 7<&-
wait "$a1" "$a2"
finish;trap - EXIT
jq -s -e '.[0].request=="P414" and .[1].request=="P415" and .[0].team=="Parts" and .[1].team=="Service" and all(.[];.closed and .focus==0 and .clipboard_delta==0 and .ready and .inert==0)' "$d"/{red,blue}/result.json >/dev/null
jq -s -c 'map(del(.pid,.window))' "$d"/{red,blue}/result.json

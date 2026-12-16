#!/bin/bash
# Exercise only a private instance, selected fixture folder and a synthetic lab tab.
# No calls to user sessions or other sites. Unknown speech cannot execute tools.
set -euo pipefail
umask 077
d=$1
: "${PILOT_FOLDER:?}" "${PILOT_CORE:?}" "${PILOT_STATE_DIR:?}" "${PILOT_SOCKET:?}"
[[ "$PILOT_SOCKET" = "$PILOT_STATE_DIR/private.sock" && -f "$d/program.wav" && -f "$PILOT_FOLDER/Scanner repair request.md" && -f "$PILOT_FOLDER/Label Printer for Unit 14.txt" ]]
[[ ! -e "$d/live.jsonl" ]]
printf '%s\n' "$PILOT_STATE_DIR" > "$d/instance"
date -u > "$d/begin"
touch "$d/received.jsonl" "$d/commands.jsonl"
shasum -a256 "$PILOT_CORE" "$SPEECH_REPLAY" "$d/program.wav" > "$d/builds"
batch=$(jq -nc --arg p "$PILOT_FOLDER/Scanner repair request.md" '{parallel:true,steps:[{tool:"FileSystem",args:{path:$p,mode:"read"},verify_contains:"P314"},{tool:"Browser",args:{action:"form_inspect",tab:"Pilot test",port:9223},verify_contains:"Pilot test"},{tool:"DisplayInventory",args:{},verify_contains:"primary"}]}')
rpc(){
 jq -nc --arg tool "$1" --argjson a "$2" '{jsonrpc:"2.0",id:300,method:"tools/call",params:{name:$tool,arguments:$a}}' | "$PILOT_CORE" --stdio
}
run_batch(){
  rpc Batch "$batch" | jq -c --arg why "$1" --arg id "$2" '{t:now,source:$why,id:$id,passed:(.result.isError==false and (.result.content[0].text|contains("3/3 steps succeeded"))),summary:(.result.content[0].text|split("\n")|.[1])}'
}
run_batch warm 0 >"$d/background.jsonl"
jq -e .passed "$d/background.jsonl" >/dev/null
"$SPEECH_REPLAY" "$d/program.wav" > "$d/live.jsonl" 2>"$d/replay.err" & player=$!
trap 'kill -TERM "$player" 2>/dev/null || true' EXIT
# A deterministic MCP listener. Its only operation is the above read-only batch.
(
 mkfifo "$PILOT_STATE_DIR/ask" "$PILOT_STATE_DIR/read"
 "$PILOT_CORE" --stdio <"$PILOT_STATE_DIR/ask" >"$PILOT_STATE_DIR/read" & reader=$!
 exec 4>"$PILOT_STATE_DIR/ask"; exec 5<"$PILOT_STATE_DIR/read"
 listen(){
    printf '%s\n' '{"jsonrpc":"2.0","id":501,"method":"tools/call","params":{"name":"WaitFor","arguments":{"condition":"pilot_request","timeout":8}}}' >&4
 }
 listen
 while kill -0 "$player" 2>/dev/null; do
   IFS= read -r r <&5
   if [[ "$r" == *'"isError":true'* ]];then
     if [[ "$r" != *'No Pilot instruction'* ]];then sleep .25;fi
     listen
     continue
   fi
   listen
   evt=$(jq -c '.result.content[0].text | fromjson' <<<"$r")
   jq -c '. + {at:now}' <<<"$evt" >> "$d/received.jsonl"
   if jq -e '.instruction | ascii_downcase | test("^check (the )?inventory[?.! ]*$")' <<< "$evt" >/dev/null; then
      run_batch voice "$(jq -r .id <<<"$evt")" >>"$d/commands.jsonl"
   fi
 done
 exec 4>&-;exec 5<&-
 wait "$reader" || true
) >"$d/listener.log" 2>&1 & listener=$!
(

 engine=$(pgrep -P "$PPID" -x "$(basename "$PILOT_CORE")"|head -1 || true)
 while kill -0 "$player" 2>/dev/null;do
   run_batch background 0 >> "$d/background.jsonl"
   echo "time $(date +%s)" >> "$d/processes.txt"
   ps -p "$player${engine:+,$engine}" -o pid=,rss=,%cpu=,comm= >> "$d/processes.txt" || true
   sleep 10
 done
) >"$d/monitor.log" 2>&1 & monitor=$!
wait "$player"
date -u > "$d/end"
wait "$listener" "$monitor"
trap - EXIT
wc -l "$d"/{live,received,commands,background}.jsonl

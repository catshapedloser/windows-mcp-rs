#!/bin/bash
# Start, read back, cancel, and reject invalid scopes in throwaway Pilot home.
set -euo pipefail
umask 077
d=$PILOT_STATE_DIR
[[ $PILOT_SOCKET == "$d/private.sock" && -S $PILOT_SOCKET ]]
rpc(){
 jq -nc --arg n "$1" --argjson a "$2" '{jsonrpc:"2.0",id:1,method:"tools/call",params:{name:$n,arguments:$a}}' | "$PILOT_CORE" --stdio
}
work="$d/review-test"
mkdir "$work" "$work/parts"
printf 'P416' >"$work/1.txt"
printf 'P416' >"$work/parts/2.txt"
printf 'P417' >"$work/3.txt"
printf 'NOT-COMPARED' >"$work/4.txt"
ln "$work/1.txt" "$work/alias.txt"
ln -s "$work/3.txt" "$work/link.txt"
printf 'hidden' >"$work/.invisible"
launch(){
  rpc FileSystem "$(jq -nc --arg p "$work" --arg g "$1" --argjson offline "$2" '{mode:"info",path:$p,pilot_review:{action:"start",goal:$g,finish_offline:$offline}}')"
}
get(){
 rpc WaitFor "$(jq -nc --arg id "$1" '{condition:"pilot_report",text:$id,timeout:6}')"
}
status(){
 jq -ec 'select(.result.isError==false)|.result.content[0].text|fromjson' "$1"
}
launch duplicates false >"$d/started"
id=$(status "$d/started"|jq -er .id)
get "$id" > "$d/final"
status "$d/final"|tee "$d/report.json"|jq -e '.verified and (.running|not) and .phase=="verified" and .counts.files==4 and .counts.read_bytes==12 and .counts.extra_copies==1 and .counts.extra_bytes==4 and .counts.ignored==3 and .examples==[]' >/dev/null
get '../state' |jq -e '.result.isError==true' >/dev/null
launch duplicates true |jq -e '.result.isError==true' >/dev/null
launch remove false |jq -e '.result.isError==true' >/dev/null
# Sparse local data stays bounded; never read other people’s files.
for i in {1..8};do mkfile -n 128m "$work/empty$i";done
launch duplicates false >"$d/cancellable"
cid=$(status "$d/cancellable"|jq -er 'select(.running)|.id')
rpc FileSystem "$(jq -nc --arg id "$cid" '{mode:"info",pilot_review:{action:"cancel",id:$id}}')" >"$d/stopped"
status "$d/stopped"|jq -e '.phase=="stopped" and (.verified|not) and (.running|not)' >/dev/null
test "$(cat "$work/1.txt")" == P416
cmp "$work/1.txt" "$work/parts/2.txt"
[[ $(find "$work" -type f|wc -l) -eq 14 ]]
jq -c '{verified,elapsed_ms,counts,cancelled:true,invalid_rejected:true,unchanged:true}' "$d/report.json"

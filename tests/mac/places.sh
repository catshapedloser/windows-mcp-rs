#!/bin/bash
# Synthetic owner UI on two private sockets over the normal trusted SSH route.
# Run only with explicitly supplied test workspace, SSH destination and signed executables.
set -euo pipefail
: "$PILOT_CORE" "$PILOT_PLACES_LAB" "$PILOT_TEST_WORK" "$PILOT_TEST_MAC"
umask 077
for f in "$PILOT_CORE" "$PILOT_PLACES_LAB";do
  test -x "$f"
  codesign --strict --verify "$f"
done
ssh_flags=(-T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=6 -o ServerAliveInterval=6 -o ServerAliveCountMax=2 -o ForwardAgent=no)
other(){ ssh -n "${ssh_flags[@]}" "$PILOT_TEST_MAC" "$@"; }
local_dir=$(mktemp -d "$PILOT_TEST_WORK/PXXXXXX")
test "${#local_dir}" -lt 88 || { echo "Use a shorter workspace path";exit 5; }
export PILOT_STATE_DIR="$local_dir" PILOT_SOCKET="$local_dir/private.sock" PILOT_DESKTOP=1
export MAC_MCP_OVERLAY_SOCK="$local_dir/unused.sock"
echo 'test only' >"$local_dir/.pilot-lab"
echo '{"nodes":[{"name":"Mini","os":"macos","url":"pilot+unix://mini"}]}' >"$local_dir/pilot-peers.json"
printf '%s\n' '[server]' 'host="127.0.0.1"' 'port=8010' '[rust]' 'background=true' 'overlay=false' 'takeover_on_input=false' >"$local_dir/config.toml"
# The local and remote examples never read a real user database.
"$PILOT_CORE" serve --local-only --config "$local_dir/config.toml" --port 8010 >"$local_dir/engine.log" 2>&1 &
engine=$!
cleanup(){
 if [[ -n "${tunnel:-}" ]];then
   echo close >&3 || :
   exec 3>&-
   wait "$tunnel" || :
 fi
 kill -TERM "$engine" 2>/dev/null || :
 wait "$engine" || :
}
trap cleanup EXIT
peer=$(other "umask 077;mktemp -d /tmp/places.XXXXXXXX")
[[ "$peer" =~ ^/tmp/places[.][a-zA-Z0-9]+$ ]]
session=$(openssl rand -hex 16)
scp -q -o StrictHostKeyChecking=yes -o BatchMode=yes "$PILOT_CORE" "$PILOT_TEST_MAC:$peer/PilotCore"
scp -q -o StrictHostKeyChecking=yes -o BatchMode=yes "$PILOT_PLACES_LAB" "$PILOT_TEST_MAC:$peer/Lab"
# The test command owns the peer and its temporary home. Files are synthetic.
ssh "${ssh_flags[@]}" "$PILOT_TEST_MAC" "cd '$peer' && cat >test" <<'PEER'
set -eu
umask 077
export HOME="$PWD/profile" PILOT_SOCKET="$PWD/private.sock" PILOT_DESKTOP=1
export PILOT_STATE_DIR="$HOME/Library/Application Support/CircuitPaw Pilot" MAC_MCP_OVERLAY_SOCK="$PWD/unused.sock"
mkdir -p "$PILOT_STATE_DIR"
echo 'test only' >"$PILOT_STATE_DIR/.pilot-lab"
for f in PilotCore Lab;do codesign --verify --strict "$f";done
if [[ $1 == relay ]];then exec ./PilotCore --peer-session "$2";fi
config="$PILOT_STATE_DIR/config.toml"
printf '%s\n' '[server]' 'host="127.0.0.1"' 'port=8010' '[rust]' 'background=true' 'overlay=false' 'takeover_on_input=false' >"$config"
./PilotCore serve --local-only --config "$config" --port 8010 >engine.log 2>&1 & engine=$!
trap 'kill -TERM "$engine" 2>/dev/null || true; wait "$engine" 2>/dev/null || true' EXIT
for i in {1..100};do if [[ -S private.sock ]] && nc -zU "$PWD/private.sock" 2>/dev/null;then break;fi;sleep .05;done
./Lab "$1"
PEER
mkfifo "$local_dir/commands"
ssh "${ssh_flags[@]}" -o ExitOnForwardFailure=yes -o StreamLocalBindMask=0177 -L "$local_dir/mini.rpc:/tmp/cpp-$session/peer.rpc" "$PILOT_TEST_MAC" "cd '$peer' && exec bash test relay '$session'" <"$local_dir/commands" >"$local_dir/tunnel.log" 2>&1 &
tunnel=$!
exec 3>"$local_dir/commands"
for i in {1..160};do
 if grep -q '^PILOT_READY' "$local_dir/tunnel.log";then break;fi
 sleep .05
done
grep -q '^PILOT_READY' "$local_dir/tunnel.log"
"$PILOT_PLACES_LAB" other
"$PILOT_PLACES_LAB" origin
other "cd '$peer' && bash test destination"
"$PILOT_PLACES_LAB" back
other "cd '$peer' && bash test check"
cleanup
trap - EXIT
other "cd '$peer' && test -s profile/Library/Application\\ Support/CircuitPaw\\ Pilot/.pilot-lab && unlink PilotCore && unlink Lab"

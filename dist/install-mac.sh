#!/bin/bash
# mac-mcp-rs installer: sets up the desktop-control MCP server for the Gemini app on this Mac
# (per-user, no sudo).
#
#   curl -fsSL https://raw.githubusercontent.com/catshapedloser/windows-mcp-rs/main/dist/install-mac.sh | bash
#   bash ~/.mac-mcp/install-mac.sh [--show-secret] [--no-clipboard] [--no-funnel] [--uninstall]
#
# What it does:
#   1. Builds the server from source if cargo is installed, otherwise downloads the release asset
#      mac-mcp-rs-aarch64-apple-darwin, and installs it as ~/.mac-mcp/bin/mac-mcp-rs
#   2. Signs it with a local code-signing identity (identifier com.windowsmcp.server) so the
#      Accessibility permission survives updates
#   3. Creates ~/.mac-mcp/config.toml with a fresh OAuth client ID/secret (kept on upgrade)
#   4. LaunchAgents: com.windowsmcp.server (runs at login, restarted if it exits) and
#      com.windowsmcp.updater (at login and daily: installs a newer GitHub release)
#   5. Publishes https://<mac>.<tailnet>.ts.net/mcp with Tailscale Funnel (never overwrites an
#      existing serve/funnel configuration)
#   6. Prints the URL, Client ID and the one-time permission steps; copies the secret to the clipboard
set -u
set -o pipefail

REPO="${MAC_MCP_REPO:-catshapedloser/windows-mcp-rs}"
ASSET="mac-mcp-rs-aarch64-apple-darwin"
PORT=8000
DIR="$HOME/.mac-mcp"
BIN="$DIR/bin/mac-mcp-rs"
CFG="$DIR/config.toml"
LABEL="com.windowsmcp.server"
UPD_LABEL="com.windowsmcp.updater"
LA="$HOME/Library/LaunchAgents"
PLIST="$LA/$LABEL.plist"
UPD_PLIST="$LA/$UPD_LABEL.plist"
SIGN_ID="com.windowsmcp.server"
SIGN_CN="mac-mcp-rs local code signing"
KC="$DIR/signing/mcp-signing.keychain-db"
RAW_URL="${MAC_MCP_RAW_URL:-https://raw.githubusercontent.com/$REPO/main/dist/install-mac.sh}"
API_URL="${MAC_MCP_API_URL:-https://api.github.com/repos/$REPO/releases/latest}"
DL_BASE="${MAC_MCP_DL_BASE:-https://github.com/$REPO/releases/download}"
GUI="gui/$(id -u)"

SHOW_SECRET=0; NO_CLIP=0; NO_FUNNEL=0; UNINSTALL=0; UPDATE=0; FROM_SOURCE=0; LOCAL_BIN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --show-secret) SHOW_SECRET=1 ;;
    --no-clipboard) NO_CLIP=1 ;;
    --no-funnel) NO_FUNNEL=1 ;;
    --uninstall) UNINSTALL=1 ;;
    --update) UPDATE=1 ;;
    --from-source) FROM_SOURCE=1 ;;
    --binary) LOCAL_BIN="$2"; shift ;;
    --port) PORT="$2"; shift ;;
    -h|--help) sed -n '2,20p' "$0" 2>/dev/null; exit 0 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done

say() { printf '%s\n' "$*"; }
log() { printf '%s %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$*" >> "$DIR/update.log"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

find_ts() {
  if command -v tailscale >/dev/null 2>&1; then command -v tailscale; return; fi
  for p in /Applications/Tailscale.app/Contents/MacOS/Tailscale /usr/local/bin/tailscale /opt/homebrew/bin/tailscale; do
    [ -x "$p" ] && { echo "$p"; return; }
  done
}
find_cargo() {
  if command -v cargo >/dev/null 2>&1; then command -v cargo; return; fi
  [ -x "$HOME/.cargo/bin/cargo" ] && echo "$HOME/.cargo/bin/cargo"
}
# Runs a command with a time limit (macOS has no `timeout`).
with_timeout() {
  local secs="$1"; shift
  "$@" & local pid=$!
  ( sleep "$secs"; kill -9 "$pid" 2>/dev/null ) >/dev/null 2>&1 & local w=$!
  wait "$pid" 2>/dev/null; local rc=$?
  kill "$w" 2>/dev/null; wait "$w" 2>/dev/null
  return $rc
}

# ------------------------------------------------------------------ signing
# A self-signed code-signing certificate in a private keychain. macOS keeps the Accessibility
# grant for "identifier com.windowsmcp.server signed by this certificate", so updated binaries
# keep the permission. (An ad-hoc signature is tied to the exact binary hash instead.)
ensure_identity() {
  local d="$DIR/signing"
  mkdir -p "$d"; chmod 700 "$d"
  if [ -f "$KC" ] && [ -f "$d/keychain-pass" ]; then
    security unlock-keychain -p "$(cat "$d/keychain-pass")" "$KC" >/dev/null 2>&1 && return 0
  fi
  rm -f "$KC" "$d"/*.pem "$d"/*.p12
  local pw; pw="$(openssl rand -hex 24)"
  ( umask 077; printf '%s' "$pw" > "$d/keychain-pass" )
  cat > "$d/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $SIGN_CN
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF
  openssl req -x509 -newkey rsa:2048 -nodes -keyout "$d/key.pem" -out "$d/cert.pem" -days 7300 -config "$d/cert.cnf" >/dev/null 2>&1 || return 1
  openssl pkcs12 -export -inkey "$d/key.pem" -in "$d/cert.pem" -out "$d/id.p12" -passout "pass:$pw" >/dev/null 2>&1 || return 1
  local before; before="$(security list-keychains -d user | tr -d '"' | xargs)"
  security create-keychain -p "$pw" "$KC" >/dev/null 2>&1 || return 1
  # keep it out of the user's keychain search list (codesign is pointed at it explicitly)
  [ -n "$before" ] && security list-keychains -d user -s $before >/dev/null 2>&1
  security set-keychain-settings "$KC" >/dev/null 2>&1   # no auto-lock
  security unlock-keychain -p "$pw" "$KC" >/dev/null 2>&1 || return 1
  security import "$d/id.p12" -k "$KC" -P "$pw" -T /usr/bin/codesign >/dev/null 2>&1 || return 1
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pw" "$KC" >/dev/null 2>&1 || return 1
  rm -f "$d/key.pem" "$d/id.p12"
}

sign_binary() {
  local f="$1"
  if ensure_identity; then
    local hash
    hash="$(openssl x509 -in "$DIR/signing/cert.pem" -noout -fingerprint -sha1 2>/dev/null | sed 's/.*=//; s/://g')"
    if codesign --force --keychain "$KC" -s "$hash" -i "$SIGN_ID" "$f" >/dev/null 2>&1; then
      return 0
    fi
  fi
  say "  (local signing identity unavailable; signing ad-hoc: Accessibility must be re-enabled after updates)"
  codesign --force -s - -i "$SIGN_ID" "$f" >/dev/null 2>&1
}

# ------------------------------------------------------------------ launchd
write_server_plist() {
  mkdir -p "$LA"
  cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$BIN</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>WorkingDirectory</key><string>$DIR</string>
  <key>StandardOutPath</key><string>$DIR/rs.log</string>
  <key>StandardErrorPath</key><string>$DIR/rs.err.log</string>
</dict>
</plist>
EOF
}

write_updater_plist() {
  cat > "$UPD_PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$UPD_LABEL</string>
  <key>ProgramArguments</key><array><string>/bin/bash</string><string>$DIR/install-mac.sh</string><string>--update</string></array>
  <key>RunAtLoad</key><true/>
  <key>StartInterval</key><integer>86400</integer>
  <key>ProcessType</key><string>Background</string>
  <key>LowPriorityIO</key><true/>
  <key>StandardOutPath</key><string>$DIR/update.log</string>
  <key>StandardErrorPath</key><string>$DIR/update.log</string>
</dict>
</plist>
EOF
}

restart_server() {
  if launchctl print "$GUI/$LABEL" >/dev/null 2>&1; then
    launchctl kickstart -k "$GUI/$LABEL" >/dev/null 2>&1
  else
    launchctl bootstrap "$GUI" "$PLIST" 2>/dev/null || launchctl load -w "$PLIST" 2>/dev/null
  fi
}

reload_agent() {  # label plist
  launchctl bootout "$GUI/$1" >/dev/null 2>&1
  launchctl bootstrap "$GUI" "$2" 2>/dev/null || launchctl load -w "$2" 2>/dev/null
}

# ------------------------------------------------------------------ binary sources
latest_tag() {
  curl -fsSL --max-time 20 "$API_URL" 2>/dev/null \
    | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1
}

download_release() {  # tag dest
  local url="$DL_BASE/$1/$ASSET"
  curl -fsSL --max-time 300 -o "$2" "$url" 2>/dev/null || return 1
  [ "$(wc -c < "$2" | tr -d ' ')" -gt 1000000 ] || return 1
  xattr -c "$2" 2>/dev/null; chmod 755 "$2"
}

build_from_source() {  # dest -> echo version
  local cargo; cargo="$(find_cargo)"; [ -n "$cargo" ] || return 1
  local src=""
  local here; here="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd)"
  if [ -n "$here" ] && [ -f "$here/../Cargo.toml" ] && grep -q 'windows-mcp-rs' "$here/../Cargo.toml"; then
    src="$(cd "$here/.." && pwd)"
  else
    src="$DIR/src"
    if [ -d "$src/.git" ]; then
      git -C "$src" fetch -q --depth 1 origin main && git -C "$src" reset -q --hard origin/main || return 1
    else
      rm -rf "$src"; git clone -q --depth 1 "https://github.com/$REPO.git" "$src" || return 1
    fi
  fi
  say "Building from source in $src (cargo build --release) ..." >&2
  ( cd "$src" && "$cargo" build --release -q ) >&2 || return 1
  cp "$src/target/release/windows-mcp-rs" "$1" || return 1
  local v; v="$(git -C "$src" rev-parse --short HEAD 2>/dev/null || echo local)"
  echo "source-$v"
}

install_binary() {  # newfile version
  mkdir -p "$DIR/bin"
  sign_binary "$1"
  "$1" --version >/dev/null 2>&1 || die "the new binary does not run"
  mv -f "$1" "$BIN"           # atomic swap on the same volume
  printf '%s\n' "$2" > "$DIR/version"
}

save_self() {
  local me="${BASH_SOURCE[0]:-}"
  if [ -n "$me" ] && [ -f "$me" ]; then
    [ "$(cd "$(dirname "$me")" && pwd)/$(basename "$me")" = "$DIR/install-mac.sh" ] || cp "$me" "$DIR/install-mac.sh"
  else
    curl -fsSL --max-time 30 -o "$DIR/install-mac.sh.new" "$RAW_URL" && mv -f "$DIR/install-mac.sh.new" "$DIR/install-mac.sh"
  fi
  chmod 755 "$DIR/install-mac.sh" 2>/dev/null
}

cfg_get() {  # key
  sed -n "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*\"\{0,1\}\([^\"]*\)\"\{0,1\}[[:space:]]*$/\1/p" "$CFG" | head -1
}

# ------------------------------------------------------------------ uninstall
if [ "$UNINSTALL" = 1 ]; then
  launchctl bootout "$GUI/$UPD_LABEL" >/dev/null 2>&1
  launchctl bootout "$GUI/$LABEL" >/dev/null 2>&1
  rm -f "$PLIST" "$UPD_PLIST" "$BIN"
  TS="$(find_ts)"
  if [ -n "$TS" ] && [ "$NO_FUNNEL" = 0 ]; then
    if "$TS" serve status 2>/dev/null | grep -q "127.0.0.1:$PORT"; then
      "$TS" funnel --https=443 off >/dev/null 2>&1 && say "Turned off Tailscale Funnel on :443"
    fi
  fi
  say "Uninstalled. Config kept at $CFG (delete ~/.mac-mcp to forget the OAuth credentials)."
  say "Also remove mac-mcp-rs from System Settings > Privacy & Security > Accessibility."
  exit 0
fi

# ------------------------------------------------------------------ update (LaunchAgent, daily)
if [ "$UPDATE" = 1 ]; then
  mkdir -p "$DIR"
  for f in "$DIR/rs.err.log" "$DIR/rs.log" "$DIR/update.log"; do   # keep logs small (opened in append mode)
    [ -f "$f" ] && [ "$(stat -f%z "$f")" -gt 10485760 ] && : > "$f"
  done
  cur="$(cat "$DIR/version" 2>/dev/null || echo none)"
  tag="$(latest_tag)"
  if [ -z "$tag" ]; then log "update: no GitHub release found for $REPO (installed: $cur)"; exit 0; fi
  if [ "$tag" = "$cur" ]; then log "update: up to date ($cur)"; exit 0; fi
  tmp="$DIR/bin/mac-mcp-rs.new"
  mkdir -p "$DIR/bin"
  if ! download_release "$tag" "$tmp"; then rm -f "$tmp"; log "update: $tag has no $ASSET asset (installed: $cur)"; exit 0; fi
  sign_binary "$tmp"
  if ! "$tmp" --version >/dev/null 2>&1; then rm -f "$tmp"; log "update: downloaded $tag does not run; kept $cur"; exit 0; fi
  mv -f "$tmp" "$BIN"
  printf '%s\n' "$tag" > "$DIR/version"
  launchctl kickstart -k "$GUI/$LABEL" >/dev/null 2>&1
  curl -fsSL --max-time 30 -o "$DIR/install-mac.sh.new" "$RAW_URL" 2>/dev/null && mv -f "$DIR/install-mac.sh.new" "$DIR/install-mac.sh"
  log "update: $cur -> $tag, server restarted"
  exit 0
fi

# ------------------------------------------------------------------ install
[ "$(uname -s)" = "Darwin" ] || die "this installer is for macOS"
mkdir -p "$DIR/bin"; chmod 700 "$DIR"

say "== 1. Program"
new="$DIR/bin/mac-mcp-rs.new"; rm -f "$new"
version=""
if [ -n "$LOCAL_BIN" ]; then
  cp "$LOCAL_BIN" "$new" || die "cannot copy $LOCAL_BIN"; version="local-$(date +%Y%m%d%H%M)"
elif [ -n "$(find_cargo)" ] && version="$(build_from_source "$new")"; then
  :
elif [ "$FROM_SOURCE" = 1 ]; then
  die "building from source failed (cargo: $(find_cargo || echo missing))"
else
  [ "$(uname -m)" = "arm64" ] || die "no prebuilt binary for $(uname -m); install Rust (https://rustup.rs) and re-run"
  tag="$(latest_tag)"; [ -n "$tag" ] || die "no GitHub release found for $REPO; install Rust (https://rustup.rs) and re-run to build from source"
  say "Downloading $ASSET ($tag) ..."
  download_release "$tag" "$new" || die "download of $ASSET from release $tag failed"
  version="$tag"
fi
install_binary "$new" "$version"
say "Installed $BIN ($version), signed as $SIGN_ID"
save_self

say "== 2. Config"
TS="$(find_ts)"
DNS=""
if [ -n "$TS" ]; then
  DNS="$("$TS" status --json 2>/dev/null | sed -n 's/.*"DNSName": *"\([^"]*\)".*/\1/p' | head -1)"
  DNS="${DNS%.}"
fi
PUB=""; [ -n "$DNS" ] && PUB="https://$DNS"
if [ ! -f "$CFG" ]; then
  CID="mac-mcp-$(openssl rand -hex 6)"
  SEC="$(openssl rand -base64 36 | tr '+/' '-_' | tr -d '=\n')"
  ( umask 077; cat > "$CFG" <<EOF
[server]
host = "127.0.0.1"
port = $PORT

[security]
oauth_client_id = "$CID"
oauth_client_secret = "$SEC"

[rust]
# false: Screenshot returns the UI element list as text (the Gemini app drops images)
images = false
# true: Click/Type/Scroll use Accessibility actions first (mouse, keyboard and focus untouched)
background = true
public_url = "$PUB"
EOF
  )
  say "Created $CFG with a new OAuth client"
else
  say "Keeping existing $CFG"
  if [ -n "$PUB" ] && ! grep -q '^public_url' "$CFG"; then
    if grep -q '^\[rust\]' "$CFG"; then
      sed -i '' "s#^\[rust\]#[rust]\\
public_url = \"$PUB\"#" "$CFG"
    else
      printf '\n[rust]\npublic_url = "%s"\n' "$PUB" >> "$CFG"
    fi
  fi
fi
PORT="$(cfg_get port)"; PORT="${PORT:-8000}"
CID="$(cfg_get oauth_client_id)"; SEC="$(cfg_get oauth_client_secret)"

say "== 3. Login items (LaunchAgents)"
write_server_plist
write_updater_plist
reload_agent "$LABEL" "$PLIST"
reload_agent "$UPD_LABEL" "$UPD_PLIST"
ok=0
for i in $(seq 1 40); do
  if curl -fsS --max-time 2 "http://127.0.0.1:$PORT/health" 2>/dev/null | grep -q ok; then ok=1; break; fi
  sleep 0.25
done
[ "$ok" = 1 ] && say "Server is running on http://127.0.0.1:$PORT (agent $LABEL)" || say "WARNING: server did not answer on :$PORT; see $DIR/rs.err.log"

say "== 4. Tailscale Funnel"
FUNNEL_OK=0
if [ "$NO_FUNNEL" = 1 ]; then
  say "Skipped (--no-funnel)"
elif [ -z "$TS" ]; then
  say "Tailscale is not installed. Install it from https://tailscale.com/download/mac, sign in, then re-run this installer."
elif [ -z "$DNS" ]; then
  say "Tailscale is installed but not signed in / running. Open Tailscale, sign in, then re-run."
else
  st="$("$TS" serve status 2>&1)"
  if printf '%s' "$st" | grep -q "No serve config"; then
    if with_timeout 30 "$TS" funnel --bg "$PORT" >/dev/null 2>&1; then
      say "Funnel enabled: https://$DNS -> 127.0.0.1:$PORT"; FUNNEL_OK=1
    else
      say "Could not enable Funnel (allow Funnel for this device in the Tailscale admin console: https://login.tailscale.com/admin/acls, then re-run)."
    fi
  elif printf '%s' "$st" | grep -q "127.0.0.1:$PORT" && printf '%s' "$st" | grep -qi "funnel on"; then
    say "Funnel already serves https://$DNS -> 127.0.0.1:$PORT"; FUNNEL_OK=1
  else
    say "NOT changing Tailscale: this Mac already has a serve/funnel configuration:"
    printf '%s\n' "$st" | sed 's/^/    /'
    say "To publish the server yourself: $TS funnel --bg $PORT   (or map a path to http://127.0.0.1:$PORT)"
  fi
fi
if [ "$FUNNEL_OK" = 1 ]; then
  if curl -fsS --max-time 15 "https://$DNS/.well-known/oauth-protected-resource/mcp" 2>/dev/null | grep -q resource; then
    say "Public endpoint verified"
  else
    say "Funnel is configured; the public address may take a minute to start answering."
  fi
fi

say ""
say "== Add it to Gemini (once)"
say "  MCP Server URL : ${PUB:-https://<this-mac>.<tailnet>.ts.net}/mcp"
say "  Client ID      : $CID"
if [ "$SHOW_SECRET" = 1 ]; then
  say "  Client Secret  : $SEC"
elif [ "$NO_CLIP" = 0 ] && printf '%s' "$SEC" | pbcopy 2>/dev/null; then
  say "  Client Secret  : copied to the clipboard (stored in $CFG; print it with --show-secret)"
else
  say "  Client Secret  : stored in $CFG (print it with: bash $DIR/install-mac.sh --show-secret)"
fi
say "  gemini.google.com > Settings > Developer Mode > Create new > MCP Server URL, then"
say "  Show more > Client ID + Client Secret > Next > Agree > Connect."
say ""
say "== One-time permission on this Mac (needed for the UI tree, clicks and typing)"
say "  System Settings > Privacy & Security > Accessibility: turn ON \"mac-mcp-rs\""
say "    ($BIN; if it is not listed, click + and choose that file: press Cmd+Shift+G and paste the path)."
say "  Optional, only if you set images = true: Privacy & Security > Screen & System Audio Recording: add the same file."
say "  The grant survives updates (the program is signed as $SIGN_ID with a local certificate)."
if [ -t 1 ] && [ -z "${SSH_CONNECTION:-}" ]; then
  open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility" 2>/dev/null
fi
say ""
say "Logs: $DIR/rs.err.log   Update log: $DIR/update.log   Uninstall: bash $DIR/install-mac.sh --uninstall"

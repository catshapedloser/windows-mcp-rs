#!/bin/bash
# Reproducible verification tests for dist/install-mac.sh sign_binary() TCC authority
# preservation and ver_ge() SemVer pre-release comparisons. Pure ASCII, zero side effects.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/dist/install-mac.sh"

bash -n "$SCRIPT"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/install-mac-signing-test.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT

# Extract only function definitions (existing_authority, sign_with_local_kc, sign_with_apple_dev,
# sign_binary, ver_ge) without running the top-level installer logic.
awk '
  /^existing_authority\(\) \{/ { on=1 }
  on { print }
  on && /^\}$/ {
    if (seen_sign_binary) { on=0 }
  }
  /^sign_binary\(\) \{/ { seen_sign_binary=1 }
' "$SCRIPT" > "$TMP/funcs.sh"

awk '
  /^ver_ge\(\) \{/ { on=1 }
  on { print }
  on && /^\}$/ { on=0 }
' "$SCRIPT" >> "$TMP/funcs.sh"

run_case() {
  local name="$1" cur_auth="$2" kc_exists="$3" prefer_dev="$4" local_ok="$5" dev_ok="$6" expected="$7" allow_switch="${8:-0}" expect_rc="${9:-0}"
  local case_dir="$TMP/$name"
  mkdir -p "$case_dir/bin" "$case_dir/signing"
  touch "$case_dir/bin/mac-mcp-rs" "$case_dir/bin/new-bin"
  chmod +x "$case_dir/bin/mac-mcp-rs" "$case_dir/bin/new-bin"
  if [ "$kc_exists" = 1 ]; then
    touch "$case_dir/signing/mcp-signing.keychain-db"
  fi
  local case_log="$case_dir/codesign.log"
  : > "$case_log"
  local rc=0
  (
    export DIR="$case_dir"
    export BIN="$case_dir/bin/mac-mcp-rs"
    export KC="$case_dir/signing/mcp-signing.keychain-db"
    export SIGN_ID="com.windowsmcp.server"
    export SIGN_CN="mac-mcp-rs local code signing"
    export MAC_MCP_PREFER_APPLE_DEV="$prefer_dev"
    export MAC_MCP_ALLOW_TCC_SWITCH="$allow_switch"
    export CASE_CUR_AUTH="$cur_auth"
    export CASE_LOCAL_OK="$local_ok"
    export CASE_DEV_OK="$dev_ok"
    export CASE_LOG="$case_log"
    bash -c '
      set -u
      source "$1"
      say() { :; }
      ensure_identity() { [ "$CASE_LOCAL_OK" = 1 ]; }
      codesign() {
        if [ "${1:-}" = "-dv" ]; then
          [ -n "$CASE_CUR_AUTH" ] && printf "Authority=%s\n" "$CASE_CUR_AUTH" >&2
          return 0
        fi
        printf "CODESIGN:%s\n" "$*" >> "$CASE_LOG"
        return 0
      }
      security() {
        if [ "${1:-}" = "find-certificate" ]; then
          [ "$CASE_LOCAL_OK" = 1 ] && printf "FAKECERT\n"
          return 0
        fi
        if [ "${1:-}" = "find-identity" ]; then
          [ "$CASE_DEV_OK" = 1 ] && printf "  1) AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA \"Apple Development: Example Dev (TEAMID1234)\"\n"
          return 0
        fi
        return 1
      }
      openssl() {
        [ "$CASE_LOCAL_OK" = 1 ] && printf "SHA1 Fingerprint=11:11:11:11:11:11:11:11:11:11:11:11:11:11:11:11:11:11:11:11\n"
      }
      sign_binary "$DIR/bin/new-bin"
    ' _ "$TMP/funcs.sh"
  ) || rc=$?
  local got
  got="$(cat "$case_log")"
  if [ "$rc" != "$expect_rc" ]; then
    echo "FAIL [$name]: expected rc=$expect_rc, got rc=$rc (log=[$got])" >&2
    exit 1
  fi
  if [ -n "$expected" ] && [[ "$got" != *"$expected"* ]]; then
    echo "FAIL [$name]: expected substring [$expected], got [$got]" >&2
    exit 1
  fi
  if [ "$expect_rc" != 0 ] && [ -n "$got" ]; then
    echo "FAIL [$name]: fail-closed case must not invoke codesign, got [$got]" >&2
    exit 1
  fi
  echo "PASS [$name]: rc=$rc ${got:-<fail-closed, no codesign>}"
}

# 1. Existing local-signed binary MUST keep local keychain even when Apple Development cert exists.
run_case "preserve_local_over_apple_dev" "mac-mcp-rs local code signing" 1 0 1 1 \
  "CODESIGN:--force --timestamp=none --keychain $TMP/preserve_local_over_apple_dev/signing/mcp-signing.keychain-db -s 1111111111111111111111111111111111111111 -i com.windowsmcp.server"

# 2. Existing Apple Development signed binary MUST preserve Apple Development cert.
run_case "preserve_existing_apple_dev" "Apple Development: Example Dev (TEAMID1234)" 1 0 1 1 \
  "CODESIGN:--force -s AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA -i com.windowsmcp.server"

# 3. No prior binary authority, existing local keychain -> prefer local keychain over Apple Dev.
run_case "prefer_existing_local_kc" "" 1 0 1 1 \
  "CODESIGN:--force --timestamp=none --keychain $TMP/prefer_existing_local_kc/signing/mcp-signing.keychain-db -s 1111111111111111111111111111111111111111 -i com.windowsmcp.server"

# 4. Fresh install with explicit MAC_MCP_PREFER_APPLE_DEV=1 -> allow Apple Dev.
run_case "explicit_prefer_apple_dev" "" 0 1 1 1 \
  "CODESIGN:--force -s AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA -i com.windowsmcp.server"

# 5. Local keychain broken while existing binary used local authority -> FAIL CLOSED (no silent TCC drop!).
run_case "fail_closed_local_kc_error" "mac-mcp-rs local code signing" 1 0 0 1 "" 0 1

# 6. Explicit MAC_MCP_ALLOW_TCC_SWITCH=1 allows fallback to Apple Dev when requested.
run_case "explicit_override_local_to_apple_dev" "mac-mcp-rs local code signing" 1 0 0 1 \
  "CODESIGN:--force -s AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA -i com.windowsmcp.server" 1 0

# 6. Neither local keychain nor Apple Dev available -> ad-hoc fallback.
run_case "fallback_adhoc" "" 0 0 0 0 \
  "CODESIGN:--force -s - -i com.windowsmcp.server"

# 7. SemVer ver_ge() checks (including pre-release ordering).
bash -c '
  set -euo pipefail
  source "$1"
  ver_ge "0.66.0" "0.65.0"
  ver_ge "0.65.0" "0.65.0"
  ver_ge "0.65.0" "0.65.0-pilot.1"
  ! ver_ge "0.65.0-pilot.1" "0.65.0"
  ver_ge "0.65.0-pilot.2" "0.65.0-pilot.1"
  ! ver_ge "0.64.9" "0.65.0"
  echo "PASS [ver_ge_semver]: 6/6 assertions"
' _ "$TMP/funcs.sh"

echo "ALL install-mac.sh SIGNING & SEMVER TESTS PASSED"

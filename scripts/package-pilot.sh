#!/bin/bash
# Run from a Mac with the existing local signing keychain. No ad hoc fallback.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
app="${PILOT_APP:-$PWD/target/CircuitPaw Pilot.app}"
key="$HOME/.mac-mcp/signing/mcp-signing.keychain-db"
identity="mac-mcp-rs local code signing"
if [[ "${1:-}" != "--sign-only" ]]; then
  target="${PILOT_TARGET:-aarch64-apple-darwin}"
  [[ "$target" == "aarch64-apple-darwin" ]] || { echo "This companion build needs Apple silicon." >&2;exit 1; }
  core="${PILOT_CORE:-$PWD/target/$target/release/windows-mcp-rs}"
  if [[ -z "${PILOT_CORE:-}" ]];then
    cargo build --locked --release --target "$target" --bin windows-mcp-rs
  fi
  [[ -x "$core" ]]
  mkdir -p "$app/Contents/"{MacOS,Resources}
  cp "$core" "$app/Contents/MacOS/PilotCore"
  cp companion/{Pilot.metal,Pilot.icns} "$app/Contents/Resources/"
  cp companion/Info.plist "$app/Contents/Info.plist"
  # Same native app, isolated menu and state while a prior desktop build
  # still has a live stdio user. Nothing is registered to launch at login.
  if [[ "${PILOT_PHONE_COMPANION:-0}" == 1 ]];then
    plutil -insert CPPhoneCompanion -bool true "$app/Contents/Info.plist"
    plutil -replace CFBundleIdentifier -string com.circuitpaw.pilot.phone "$app/Contents/Info.plist"
    plutil -replace CFBundleName -string "Pilot for iPhone" "$app/Contents/Info.plist"
    plutil -replace CFBundleDisplayName -string "Pilot for iPhone" "$app/Contents/Info.plist"
  fi
  plutil -lint "$app/Contents/Info.plist"
  store="$app/Contents/XPCServices/PairStore.xpc/Contents"
  mkdir -p "$store/MacOS"
  cp phone/PairStore/Info.plist "$store/"
  swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library \
    -module-name PairStore phone/Mac/PairStore.swift phone/PairStore/Service.swift -o "$store/MacOS/PairStore"
  # Holds the history key. Same bytes every build, so the keychain stays quiet.
  held="$app/Contents/XPCServices/HistoryKey.xpc/Contents"
  mkdir -p "$held/MacOS"
  cp phone/HistoryKey/Info.plist "$held/"
  swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library \
    -module-name HistoryKey phone/Mac/PairStore.swift phone/Mac/HistoryKeyWire.swift phone/HistoryKey/Service.swift -o "$held/MacOS/HistoryKey"
  # Both executables must consult the same permission policy. Keep this
  # object out of the signed bundle and remove it even after a failed build.
  guardObject=$(mktemp -d "${TMPDIR:-/tmp}/pilot-capture.XXXXXXXX")
  trap 'rm -f "$guardObject/direct_capture.o";rmdir "$guardObject"' EXIT
  clang -target arm64-apple-macos26.0 -O2 -fobjc-arc -c native/direct_capture.m -o "$guardObject/direct_capture.o"
  sources=(companion/*.swift phone/Shared/*.swift phone/Mac/*.swift "$guardObject/direct_capture.o")
  if [[ "${PILOT_REMOTE_PROOF:-}" == 1 ]];then
    sources+=(-D PILOT_REMOTE_PROOF -D PILOT_APP_PAIR_CHECK tests/mac/PhoneProof.swift phone/Tests/TrustedPairChecks.swift)
  fi
  if [[ "${PILOT_DOCUMENT_PROOF:-}" == 1 ]];then
    sources+=(-D PILOT_DOCUMENT_TEST tests/mac/BrowserFixture.swift tests/mac/DocumentProof.swift tests/mac/PreviewFixture.swift)
  fi
  if [[ "${PILOT_RECORDED_PROOF:-}" == 1 ]];then
    sources+=(-D PILOT_SESSION_PROOF tests/mac/SessionProof.swift)
  fi
  if [[ "${PILOT_ACCOUNT_PROOF:-}" == 1 ]];then
    sources+=(-D PILOT_ACCOUNT_PROOF tests/mac/PlanProof.swift)
  fi
  swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library "${sources[@]}" -o "$app/Contents/MacOS/Pilot"
  swiftc -swift-version 5 -target arm64-apple-macos26.0 -O scripts/PilotClaude.swift -o "$app/Contents/MacOS/PilotClaude"
  # "Control my iPhone": the tool, and a runner already built and signed for
  # the owner's iPhone (the Products folder of `xcodebuild build-for-testing
  # -scheme PilotOne`). Without PILOT_PHONE_RUNNER the switch says so.
  hands_target="${CARGO_TARGET_DIR:-phone/Hands/mac/target}"
  cargo build --locked --release --manifest-path phone/Hands/mac/Cargo.toml --target "$target" --target-dir "$hands_target"
  cp "$hands_target/$target/release/hands" "$app/Contents/MacOS/PilotHandsCtl"
  rm -rf "$app/Contents/Resources/PhoneRunner"
  if [[ -n "${PILOT_PHONE_RUNNER:-}" ]];then
    ls "$PILOT_PHONE_RUNNER"/*.xctestrun >/dev/null
    cp -cR "$PILOT_PHONE_RUNNER" "$app/Contents/Resources/PhoneRunner"
  fi
  # Click and typing marks: the helper's source lives in the engine.
  awk '/^pub const OVERLAY_SWIFT: &str = r#"/{sub(/^[^"]*"/,"");on=1} on&&/^"#;/{exit} on' src/mac/overlay.rs > "$guardObject/marks.swift"
  swiftc -O -suppress-warnings -target arm64-apple-macos26.0 -framework AppKit -framework QuartzCore -framework AVFoundation -framework Speech \
    "$guardObject/marks.swift" -o "$app/Contents/MacOS/PilotMarks"
  rm "$guardObject/marks.swift"
  if [[ "${1:-}" == "--stage" ]];then exit 0;fi
fi
[[ -f "$key" && -d "$app" ]]
id=$(security find-certificate -c "$identity" -p "$key" | openssl x509 -noout -fingerprint -sha1 | sed 's/.*=//;s/://g')
[[ "${#id}" == 40 ]]
sign(){
  codesign --force --timestamp=none --keychain "$key" --sign "$id" "$@"
}
sign "$app/Contents/XPCServices/PairStore.xpc"
sign "$app/Contents/XPCServices/HistoryKey.xpc"
sign --identifier com.windowsmcp.server.test "$app/Contents/MacOS/PilotCore"
sign --identifier com.circuitpaw.pilot.terminal "$app/Contents/MacOS/PilotClaude"
sign --identifier com.circuitpaw.pilot.marks "$app/Contents/MacOS/PilotMarks"
sign --identifier com.circuitpaw.pilot.hands "$app/Contents/MacOS/PilotHandsCtl"
sign "$app"
codesign --verify --strict --deep "$app"
for object in "$app" "$app/Contents/MacOS/PilotCore"; do
  codesign -dv --verbose=4 "$object" 2>&1 | grep -Fx "Authority=$identity"
done
printf 'Verified %s\n' "$app"
if [[ "${PILOT_RESTART_LIVE:-0}" == 1 ]]; then
  sock="$HOME/Library/Application Support/CircuitPaw Pilot/live.sock"
  old_mtime=0
  if [[ -S "$sock" || -e "$sock" ]]; then
    old_mtime=$(stat -f %m "$sock" 2>/dev/null || echo 0)
  fi
  swift -e 'import AppKit; for a in NSRunningApplication.runningApplications(withBundleIdentifier: "com.circuitpaw.pilot") { _ = a.terminate() }' >/dev/null 2>&1 || true
  for _ in $(seq 1 40); do
    if ! pgrep -f "$app/Contents/MacOS/Pilot\$" >/dev/null 2>&1 && ! pgrep -f "PilotCore serve" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  open -g -a "$app"
  refreshed=0
  for _ in $(seq 1 180); do
    if [[ -S "$sock" ]]; then
      new_mtime=$(stat -f %m "$sock" 2>/dev/null || echo 0)
      if (( new_mtime > old_mtime )); then
        refreshed=1
        break
      fi
    fi
    sleep 0.25
  done
  [[ "$refreshed" == 1 ]] || { echo "live.sock did not refresh after relaunch" >&2; exit 1; }
  printf 'Restarted %s (live.sock refreshed)\n' "$app"
fi

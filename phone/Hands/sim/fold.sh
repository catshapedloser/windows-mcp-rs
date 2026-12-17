#!/bin/sh
# Fold or unfold an iPhone Duo SIMULATOR without opening any window.
# Usage: fold.sh UDID open|closed|book|0.0-1.0
set -eu
udid=$1
position=$2
here=$(cd "$(dirname "$0")" && pwd)
out=${TMPDIR:-/tmp}/pilot-hands-fold
mkdir -p "$out"
if [ ! -x "$out/fold" ]; then
    # SpringBoard takes the request only from a process holding this entitlement. A simulator
    # reads it from a section of the binary; signing it with codesign instead stops it launching.
    printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
        '<plist version="1.0"><dict><key>com.apple.springboard.sbdisplay.service</key><true/></dict></plist>' \
        > "$out/entitlements.plist"
    xcrun -sdk iphonesimulator clang -target arm64-apple-ios27.0-simulator -fobjc-arc -framework Foundation \
        -Wl,-sectcreate,__TEXT,__entitlements,"$out/entitlements.plist" "$here/fold.m" -o "$out/fold"
fi
xcrun simctl spawn "$udid" "$out/fold" -position="$position" -wait > /dev/null

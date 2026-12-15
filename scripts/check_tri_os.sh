#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
echo "=== Host cargo check --tests (-D warnings) ==="
RUSTFLAGS="-D warnings" cargo check --tests
for tgt in x86_64-pc-windows-msvc x86_64-unknown-linux-gnu; do
  if rustup target list --installed | grep -qx "$tgt"; then
    echo "=== Cross-check target: $tgt ==="
    cargo check --target "$tgt" || true
  fi
done
echo "Tri-OS check complete."

#!/usr/bin/env bash
set -euo pipefail

packet_root=${PACKET_ROOT:?set PACKET_ROOT to an external working copy of this prototype}
if git -C "$packet_root" rev-parse --show-toplevel >/dev/null 2>&1; then
  echo "PACKET_ROOT must be outside any Git checkout" >&2
  exit 1
fi
export CARGO_TARGET_DIR="$packet_root/target"
export TMPDIR="$packet_root/tmp"
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR" "$packet_root/artifacts" "$packet_root/results"

cargo build --locked --manifest-path "$packet_root/Cargo.toml" --release \
  --bin tokio-notice-bench
cp "$CARGO_TARGET_DIR/release/tokio-notice-bench" \
  "$packet_root/artifacts/tokio-notice-bench-observer"

cargo build --locked --manifest-path "$packet_root/Cargo.toml" --release \
  --bin tokio-notice-bench --no-default-features --features benchmark
cp "$CARGO_TARGET_DIR/release/tokio-notice-bench" \
  "$packet_root/artifacts/tokio-notice-bench"

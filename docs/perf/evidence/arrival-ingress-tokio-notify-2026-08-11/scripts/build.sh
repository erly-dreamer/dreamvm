#!/usr/bin/env bash
set -euo pipefail

packet_root=/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11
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

sha256sum \
  "$packet_root/artifacts/arrival-condvar-reference" \
  "$packet_root/artifacts/tokio-notice-bench-observer" \
  "$packet_root/artifacts/tokio-notice-bench" \
  > "$packet_root/results/binary-sha256.txt"

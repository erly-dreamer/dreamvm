#!/usr/bin/env bash
set -euo pipefail

ROOT=${PACKET_ROOT:?set PACKET_ROOT to an external working copy of this prototype}
# Copy this historical prototype packet outside the checkout before running it.
if git -C "$ROOT" rev-parse --show-toplevel >/dev/null 2>&1; then
  echo "copy this packet to a working directory outside any Git checkout" >&2
  exit 1
fi
export CARGO_TARGET_DIR="$ROOT/target"
export TMPDIR="$ROOT/tmp"
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR" "$ROOT/artifacts"

cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin arrival-bench
cp "$CARGO_TARGET_DIR/release/arrival-bench" "$ROOT/artifacts/arrival-bench-observer"

cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin arrival-bench \
  --no-default-features --features benchmark
cp "$CARGO_TARGET_DIR/release/arrival-bench" "$ROOT/artifacts/arrival-bench"

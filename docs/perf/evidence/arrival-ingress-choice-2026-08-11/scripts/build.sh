#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
export CARGO_TARGET_DIR="$ROOT/target"
export TMPDIR="$ROOT/tmp"
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR" "$ROOT/artifacts"

cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin arrival-bench
cp "$CARGO_TARGET_DIR/release/arrival-bench" "$ROOT/artifacts/arrival-bench-observer"

cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin arrival-bench \
  --no-default-features --features benchmark
cp "$CARGO_TARGET_DIR/release/arrival-bench" "$ROOT/artifacts/arrival-bench"

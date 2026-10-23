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
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR"

cargo fmt --manifest-path "$ROOT/Cargo.toml" -- --check
cargo clippy --manifest-path "$ROOT/Cargo.toml" --all-targets -- -D warnings
cargo clippy --manifest-path "$ROOT/Cargo.toml" --no-default-features \
  --features benchmark --bin arrival-bench -- -D warnings
cargo test --manifest-path "$ROOT/Cargo.toml" \
  --test layout --test deterministic --test property -- --test-threads=1
cargo clippy --manifest-path "$ROOT/Cargo.toml" --no-default-features \
  --features loom-model --test loom_arrival -- -D warnings
cargo test --manifest-path "$ROOT/Cargo.toml" \
  --no-default-features --features loom-model --test loom_arrival \
  --release -- --test-threads=1

run_smoke_matrix() {
  local bin=$1
  for candidate in a b; do
    "$bin" "$candidate" density 100 10 1 0 1
    "$bin" "$candidate" n1-pristine 1 0 1 100 1
    "$bin" "$candidate" first-install 10 0 1 10 1
    "$bin" "$candidate" n1-installed-external 1 100 1 20 1
    "$bin" "$candidate" remote 10 100 1 50 1
    "$bin" "$candidate" park 10 100 1 20 1
    "$bin" "$candidate" burst 10 100 1 64 8
    "$bin" "$candidate" move-restamp 1 100 1 10 1
    "$bin" "$candidate" close-reuse 1 100 1 10 1
    "$bin" "$candidate" remote-two-producer 10 100 2 100 1
  done
}

cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin arrival-bench
run_smoke_matrix "$CARGO_TARGET_DIR/release/arrival-bench"

# The measured binary erases every fault hook and observation counter. Run the
# same smoke matrix against that exact feature composition before evidence is
# collected.
cargo build --manifest-path "$ROOT/Cargo.toml" --release --bin arrival-bench \
  --no-default-features --features benchmark
run_smoke_matrix "$CARGO_TARGET_DIR/release/arrival-bench"

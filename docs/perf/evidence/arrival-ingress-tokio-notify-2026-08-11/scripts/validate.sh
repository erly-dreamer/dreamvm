#!/usr/bin/env bash
set -euo pipefail

packet_root=${PACKET_ROOT:?set PACKET_ROOT to an external working copy of this prototype}
if git -C "$packet_root" rev-parse --show-toplevel >/dev/null 2>&1; then
  echo "PACKET_ROOT must be outside any Git checkout" >&2
  exit 1
fi
export CARGO_TARGET_DIR="$packet_root/target"
export TMPDIR="$packet_root/tmp"

cargo fmt --manifest-path "$packet_root/Cargo.toml" -- --check
cargo test --locked --manifest-path "$packet_root/Cargo.toml" --release \
  --lib --tests -- --test-threads=1
cargo clippy --locked --manifest-path "$packet_root/Cargo.toml" --release \
  --all-targets -- -D warnings
cargo clippy --locked --manifest-path "$packet_root/Cargo.toml" --release \
  --no-default-features --features benchmark --bin tokio-notice-bench -- -D warnings

test "$(awk '/^name = "tokio"$/{getline; print $3; exit}' "$packet_root/Cargo.lock")" = '"1.52.3"'
! rg -n 'candidate_b|Candidate B|runtime selector' "$packet_root/src" "$packet_root/tests"

"$packet_root/artifacts/tokio-notice-bench-observer" \
  pristine-n1 1 1 1000 1 1 0
"$packet_root/artifacts/tokio-notice-bench" \
  pristine-n1 1 1 1000 1 1 0

#!/usr/bin/env bash
set -euo pipefail

packet_root=/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11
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
test "$(sha256sum "$packet_root/artifacts/arrival-condvar-reference" | cut -d' ' -f1)" = \
  7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9
! rg -n 'candidate_b|Candidate B|runtime selector' "$packet_root/src" "$packet_root/tests"

"$packet_root/artifacts/tokio-notice-bench-observer" \
  pristine-n1 1 1 1000 1 1 0
"$packet_root/artifacts/tokio-notice-bench" \
  pristine-n1 1 1 1000 1 1 0

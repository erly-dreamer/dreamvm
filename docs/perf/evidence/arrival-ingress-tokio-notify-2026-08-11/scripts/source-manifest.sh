#!/usr/bin/env bash
set -euo pipefail

packet_root=/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11
workspace=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
tokio_notify=/home/devuser/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.52.3/src/sync/notify.rs

git -C "$workspace" rev-parse HEAD > "$packet_root/results/workspace-head.txt"
git -C "$workspace" rev-parse HEAD^{tree} > "$packet_root/results/workspace-tree.txt"
git -C "$workspace" status --short > "$packet_root/results/workspace-status.txt"
test ! -s "$packet_root/results/workspace-status.txt"

sha256sum \
  "$workspace/Cargo.toml" \
  "$workspace/Cargo.lock" \
  "$workspace/crates/dreamvm-process/src/inbox.rs" \
  "$tokio_notify" \
  > "$packet_root/results/workspace-input-sha256.txt"

CARGO_TARGET_DIR="$packet_root/target" TMPDIR="$packet_root/tmp" \
  cargo tree --locked --manifest-path "$packet_root/Cargo.toml" \
    -e features -i tokio \
    > "$packet_root/results/tokio-features.txt"

{
  printf '%s\0' \
    "$packet_root/Cargo.toml" \
    "$packet_root/Cargo.lock" \
    "$packet_root/SOURCE-BOUNDARY.md" \
    "$packet_root/artifacts/arrival-condvar-reference" \
    "$packet_root/results/workspace-head.txt" \
    "$packet_root/results/workspace-tree.txt" \
    "$packet_root/results/workspace-status.txt" \
    "$packet_root/results/workspace-input-sha256.txt" \
    "$packet_root/results/tokio-features.txt"
  find "$packet_root/src" "$packet_root/tests" "$packet_root/scripts" \
    -type f -print0
} | sort -z | xargs -0 sha256sum > "$packet_root/results/source-sha256.txt"

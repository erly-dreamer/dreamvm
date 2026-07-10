#!/usr/bin/env bash
# agent-pool-reset.sh -- reset an erly pool slot to current main HEAD.
#
# Usage: scripts/agent-pool-reset.sh <slot-number>
#
# Mirrors dreamvm's reset pattern. Restores the per-slot .cargo/config.toml
# override after `git reset --hard` so the slot keeps its on-disk target dir
# (and incremental cache) across dispatches.
#
# Must be run from the erly main checkout (NOT from inside a slot).

set -euo pipefail

slot="${1:?usage: $0 <slot-number>}"
repo_root="$(git rev-parse --show-toplevel)"

if [[ "$repo_root" != *"/erly" || "$repo_root" == *"/agent-pool/"* ]]; then
    echo "error: must run from erly main checkout, not a slot" >&2
    exit 1
fi

slot_dir="$repo_root/.claude/agent-pool/slot-$slot"
slot_branch="agent-slot-$slot"

if [[ ! -d "$slot_dir" ]]; then
    echo "error: slot $slot does not exist at $slot_dir" >&2
    echo "run scripts/agent-pool-init.sh first" >&2
    exit 1
fi

main_sha="$(git rev-parse main)"
git update-ref "refs/heads/$slot_branch" "$main_sha"

slot_target="$HOME/erly-slot-$slot-disk"
mkdir -p "$slot_target"
# HARD GUARD: a Rust workspace target is huge and tmpfs is RAM-backed --
# filling it exhausts HOST memory and crashes the box, not just the build.
# (This regressed once: /tmp/erly-slot-N ENOSPC'd a full-workspace build.)
fstype="$(stat -f -c %T "$slot_target")"
case "$fstype" in
    tmpfs|ramfs)
        echo "error: target dir $slot_target is on $fstype (RAM-backed)." >&2
        echo "Rust targets on tmpfs exhaust host memory; use an on-disk path." >&2
        exit 1;;
esac
(
    cd "$slot_dir"
    git reset --hard "$slot_branch" >/dev/null
    git clean -fdx --exclude=target --exclude=.cargo >/dev/null
    cat >.cargo/config.toml <<EOF
# Per-slot build isolation. Do NOT commit this file.
[build]
target-dir = "$slot_target"
EOF
    git update-index --assume-unchanged .cargo/config.toml
)

echo "slot $slot reset to main @ $main_sha (target-dir restored)"

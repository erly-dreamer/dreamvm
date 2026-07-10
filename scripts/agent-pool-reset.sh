#!/usr/bin/env bash
# agent-pool-reset.sh -- reset a pool slot to current main HEAD.
#
# Usage: scripts/agent-pool-reset.sh <slot-number>
#
# Resets the slot's worktree to the tip of the repo's main branch:
#   - hard-resets the slot branch to main
#   - cleans untracked files
#   - clears any leftover stash entries on the slot
#   - leaves the cargo target dir intact (incremental compile reuse)
#
# Must be run from the main checkout (NOT from inside a slot).

set -euo pipefail

slot="${1:?usage: $0 <slot-number>}"
repo_root="$(git rev-parse --show-toplevel)"

if [[ "$repo_root" != *"/dreamvm" || "$repo_root" == *"/agent-pool/"* ]]; then
    echo "error: must run from main checkout, not a slot" >&2
    exit 1
fi

slot_dir="$repo_root/.claude/agent-pool/slot-$slot"
slot_branch="agent-slot-$slot"

if [[ ! -d "$slot_dir" ]]; then
    echo "error: slot $slot does not exist at $slot_dir" >&2
    echo "run scripts/agent-pool-init.sh first" >&2
    exit 1
fi

# Force the slot's branch to the current main tip without entering the slot dir.
# Using update-ref lets us move the slot branch even though it's checked out in
# the slot worktree; we then `git -C` into the slot to refresh its index.
main_sha="$(git rev-parse main)"
git update-ref "refs/heads/$slot_branch" "$main_sha"

# Refresh the slot's working tree to match the new branch tip.
#
# `git reset --hard` rewrites .cargo/config.toml back to the committed
# `[alias]`-only content, stripping the per-slot `[build] target-dir`
# entry set by agent-pool-init.sh. After reset we rewrite the per-slot
# override so the slot keeps its isolated cargo target dir (and the
# incremental cache that goes with it).
slot_target="$HOME/dream-slot-$slot-disk"
# HARD GUARD: a Rust workspace target is 40-60G and tmpfs is RAM-backed --
# filling it exhausts HOST memory and crashes the box, not just the build.
# Refuse loudly rather than degrade. (This regressed once via /tmp slot
# targets; the leftovers held ~45G of RAM.)
mkdir -p "$slot_target"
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

[alias]
xtask = "run --quiet -p xtask --"
EOF
    git update-index --assume-unchanged .cargo/config.toml
)

echo "slot $slot reset to main @ $main_sha (target-dir restored)"

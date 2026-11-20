#!/usr/bin/env bash
# agent-pool-init.sh -- initialize the persistent agent worktree pool.
#
# Usage: scripts/agent-pool-init.sh [<slot-count>]
#
# Creates N pool slots at .claude/agent-pool/slot-1 ... slot-N. Each slot is a
# git worktree on a long-lived branch (`agent-slot-N`) that gets reset to main
# HEAD before each agent dispatch (see scripts/agent-pool-reset.sh).
#
# Each slot has its own cargo target dir at $HOME/dream-slot-N-disk written
# into a slot-local .cargo/config.toml. Slots reuse their target dirs between
# agents, which is the point of the pool -- incremental compilation across
# dispatches. The target lives on the on-disk home filesystem, NOT /tmp:
# /tmp is a RAM-backed tmpfs and a full workspace target is ~40-60G (see
# CLAUDE.md "Per-worktree build isolation" -- ASan/debug builds have filled
# the tmpfs mid-run before).
#
# Idempotent: re-running adds missing slots without disturbing existing ones.
#
# Run from the main checkout.

set -euo pipefail

slot_count="${1:-4}"
repo_root="$(git rev-parse --show-toplevel)"

if [[ "$repo_root" != *"/dreamvm" || "$repo_root" == *"/agent-pool/"* ]]; then
    echo "error: must run from main checkout, not a slot" >&2
    exit 1
fi

mkdir -p "$repo_root/.claude/agent-pool"

# The workspace's Cargo.toml references erly via `../erly/...`. From a slot
# dir at .claude/agent-pool/slot-N, that resolves to .claude/agent-pool/erly.
# Create a symlink there pointing at the real erly checkout so slot builds
# resolve their workspace deps without each agent re-creating it.
if [[ ! -e "$repo_root/.claude/agent-pool/erly" ]]; then
    ln -s "$(realpath "$repo_root/../erly")" "$repo_root/.claude/agent-pool/erly"
    echo "erly symlink created at .claude/agent-pool/erly"
fi

main_sha="$(git rev-parse main)"

for ((i = 1; i <= slot_count; i++)); do
    slot_dir="$repo_root/.claude/agent-pool/slot-$i"
    slot_branch="agent-slot-$i"
    slot_target="$HOME/dream-slot-$i-disk"

    if [[ -d "$slot_dir" ]]; then
        echo "slot $i already exists at $slot_dir; skipping"
        continue
    fi

    # Create the long-lived branch at main if it does not exist.
    if ! git show-ref --verify --quiet "refs/heads/$slot_branch"; then
        git branch "$slot_branch" "$main_sha"
    fi

    git worktree add "$slot_dir" "$slot_branch" >/dev/null

    # Per-slot cargo target dir so slots don't share build state with each other
    # or with main. Mirrors the existing init-worktree-cargo.sh pattern.
    slot_tmp="$slot_target/tmp"
    mkdir -p "$slot_target" "$slot_tmp"
    # HARD GUARD: a Rust workspace target is 40-60G and tmpfs is RAM-backed --
    # filling it exhausts HOST memory and crashes the box, not just the build.
    # Refuse loudly rather than degrade. (This regressed once via /tmp slot
    # targets; the leftovers held ~45G of RAM.)
    fstype="$(stat -f -c %T "$slot_target")"
    case "$fstype" in
        tmpfs|ramfs)
            echo "error: target dir $slot_target is on $fstype (RAM-backed)." >&2
            echo "Rust targets on tmpfs exhaust host memory; use an on-disk path." >&2
            exit 1;;
    esac
    cat >"$slot_dir/.cargo/config.toml" <<EOF
# Per-slot build isolation. Do NOT commit this file.
[build]
target-dir = "$slot_target"

[alias]
xtask = "run --package xtask --"

[env]
TMPDIR = "$slot_tmp"
EOF

    # Mark the file skip-worktree so git status, stash, reset --hard, merge, and
    # rebase never touch the local copy.
    (cd "$slot_dir" && git update-index --no-assume-unchanged .cargo/config.toml && git update-index --skip-worktree .cargo/config.toml)
    bash "$repo_root/scripts/check-worktree-cargo-target.sh" "$slot_dir"

    echo "slot $i created: $slot_dir (target=$slot_target)"
done

echo
echo "pool ready: $slot_count slots under $repo_root/.claude/agent-pool/"

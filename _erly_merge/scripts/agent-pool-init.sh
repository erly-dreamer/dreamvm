#!/usr/bin/env bash
# agent-pool-init.sh -- initialize the persistent agent worktree pool for erly.
#
# Mirrors dreamvm's agent-pool pattern (see ../dreamvm/scripts/agent-pool-init.sh).
# Each slot is a git worktree on a long-lived `agent-slot-N` branch with its
# own cargo target dir under $HOME/erly-slot-N-disk/. Reset between dispatches
# via scripts/agent-pool-reset.sh (which reflink-seeds cold slot targets from
# the main checkout's warm target -- see that script).
#
# Why: erly is consumed by dreamvm via `../erly/...` path deps. A direct change
# on erly main affects every dreamvm checkout and every in-flight dreamvm agent
# simultaneously. Doing erly work in slot worktrees keeps the integration
# branch untouched until the change is ready to merge.
#
# Base branch: slots branch from (and reset to) $ERLY_POOL_BASE, default `main`.
# Set ERLY_POOL_BASE to an integration branch (e.g. backlog-work) to seed slots
# from work-in-progress that has not yet landed on main.
#
# Usage: [ERLY_POOL_BASE=<branch>] scripts/agent-pool-init.sh [<slot-count>]
#
# Idempotent: re-running adds missing slots without disturbing existing ones.

set -euo pipefail

slot_count="${1:-4}"
base_branch="${ERLY_POOL_BASE:-main}"
repo_root="$(git rev-parse --show-toplevel)"

if [[ "$repo_root" != *"/erly" || "$repo_root" == *"/agent-pool/"* ]]; then
    echo "error: must run from erly main checkout, not a slot" >&2
    exit 1
fi

if ! git show-ref --verify --quiet "refs/heads/$base_branch"; then
    echo "error: base branch '$base_branch' does not exist" >&2
    exit 1
fi

mkdir -p "$repo_root/.claude/agent-pool"

base_sha="$(git rev-parse "$base_branch")"

for ((i = 1; i <= slot_count; i++)); do
    slot_dir="$repo_root/.claude/agent-pool/slot-$i"
    slot_branch="agent-slot-$i"
    slot_target="$HOME/erly-slot-$i-disk"
    slot_tmp="$slot_target/tmp"
    mkdir -p "$slot_target" "$slot_tmp"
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

    if [[ -d "$slot_dir" ]]; then
        echo "slot $i already exists at $slot_dir; skipping"
        continue
    fi

    if ! git show-ref --verify --quiet "refs/heads/$slot_branch"; then
        git branch "$slot_branch" "$base_sha"
    fi

    git worktree add "$slot_dir" "$slot_branch" >/dev/null

    # Per-slot cargo target dir + TMPDIR. Includes the [alias] block: cargo
    # xtask (used by the gates) needs it, and `git worktree add` seeds the
    # slot with the committed alias-only config which this overwrites.
    cat >"$slot_dir/.cargo/config.toml" <<EOF
# Per-slot build isolation. Do NOT commit this file.
[alias]
xtask = "run --quiet -p xtask --"

[build]
target-dir = "$slot_target"

[env]
TMPDIR = "$slot_tmp"
EOF

    (cd "$slot_dir" && git update-index --assume-unchanged .cargo/config.toml)
    bash "$repo_root/scripts/check-worktree-cargo-target.sh" "$slot_dir"

    echo "slot $i created: $slot_dir (target=$slot_target, base=$base_branch)"
done

echo
echo "pool ready: $slot_count slots under $repo_root/.claude/agent-pool/ (base=$base_branch)"

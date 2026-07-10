#!/usr/bin/env bash
# agent-pool-init.sh -- initialize the persistent agent worktree pool for erly.
#
# Mirrors dreamvm's agent-pool pattern (see ../dreamvm/scripts/agent-pool-init.sh).
# Each slot is a git worktree on a long-lived `agent-slot-N` branch with its
# own cargo target dir under $HOME/erly-slot-N-disk/. Reset between dispatches via
# scripts/agent-pool-reset.sh.
#
# Why: erly is consumed by dreamvm via `../erly/...` path deps. A direct change
# on erly main affects every dreamvm checkout and every in-flight dreamvm agent
# simultaneously. Doing erly work in slot worktrees keeps main untouched until
# the change is ready to merge.
#
# Usage: scripts/agent-pool-init.sh [<slot-count>]
#
# Idempotent: re-running adds missing slots without disturbing existing ones.

set -euo pipefail

slot_count="${1:-4}"
repo_root="$(git rev-parse --show-toplevel)"

if [[ "$repo_root" != *"/erly" || "$repo_root" == *"/agent-pool/"* ]]; then
    echo "error: must run from erly main checkout, not a slot" >&2
    exit 1
fi

mkdir -p "$repo_root/.claude/agent-pool"

main_sha="$(git rev-parse main)"

for ((i = 1; i <= slot_count; i++)); do
    slot_dir="$repo_root/.claude/agent-pool/slot-$i"
    slot_branch="agent-slot-$i"
    slot_target="$HOME/erly-slot-$i-disk"

    if [[ -d "$slot_dir" ]]; then
        echo "slot $i already exists at $slot_dir; skipping"
        continue
    fi

    if ! git show-ref --verify --quiet "refs/heads/$slot_branch"; then
        git branch "$slot_branch" "$main_sha"
    fi

    git worktree add "$slot_dir" "$slot_branch" >/dev/null

    mkdir -p "$slot_target"
    cat >"$slot_dir/.cargo/config.toml" <<EOF
# Per-slot build isolation. Do NOT commit this file.
[build]
target-dir = "$slot_target"
EOF

    (cd "$slot_dir" && git update-index --assume-unchanged .cargo/config.toml)

    echo "slot $i created: $slot_dir (target=$slot_target)"
done

echo
echo "pool ready: $slot_count slots under $repo_root/.claude/agent-pool/"

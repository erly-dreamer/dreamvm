#!/usr/bin/env bash
# agent-pool-reset.sh -- reset an erly pool slot to the base branch HEAD.
#
# Usage: [ERLY_POOL_BASE=<branch>] scripts/agent-pool-reset.sh <slot-number>
#
# Ported from ../dreamvm/scripts/agent-pool-reset.sh. Resets the slot to the
# tip of $ERLY_POOL_BASE (default `main`):
#   - hard-resets the slot branch to the base
#   - switches the worktree back onto agent-slot-N (a task may have renamed it)
#   - removes any stray IN-WORKTREE target/ (a clobbered redirect)
#   - cleans untracked files, leaving the redirected cargo target intact
#   - restores the per-slot .cargo/config.toml override
#   - btrfs reflink-seeds an empty slot target from the main checkout's warm
#     target (metadata-only CoW copy -- the TBW win), then invalidates any
#     foreign build-script caches that seeding pulled across worktrees
#
# Must be run from the erly main checkout (NOT from inside a slot).

set -euo pipefail

slot="${1:?usage: $0 <slot-number>}"
base_branch="${ERLY_POOL_BASE:-main}"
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

if ! git show-ref --verify --quiet "refs/heads/$base_branch"; then
    echo "error: base branch '$base_branch' does not exist" >&2
    exit 1
fi

# Force the slot's branch to the current base tip without entering the slot dir.
base_sha="$(git rev-parse "$base_branch")"
git update-ref "refs/heads/$slot_branch" "$base_sha"

slot_target="$HOME/erly-slot-$slot-disk"
slot_tmp="$slot_target/tmp"
# HARD GUARD: a Rust workspace target is huge and tmpfs is RAM-backed --
# filling it exhausts HOST memory and crashes the box, not just the build.
mkdir -p "$slot_target" "$slot_tmp"
fstype="$(stat -f -c %T "$slot_target")"
case "$fstype" in
    tmpfs|ramfs)
        echo "error: target dir $slot_target is on $fstype (RAM-backed)." >&2
        echo "Rust targets on tmpfs exhaust host memory; use an on-disk path." >&2
        exit 1;;
esac
(
    cd "$slot_dir"
    # A task may have switched away from / renamed the long-lived slot branch.
    # Switch back explicitly so the next handoff always works on agent-slot-N.
    git switch --force "$slot_branch" >/dev/null
    git reset --hard "$slot_branch" >/dev/null
    # An in-worktree target/ means the redirect got clobbered mid-lane; delete
    # it -- the redirected slot target is the only sanctioned one.
    if [[ -d target ]]; then
        echo "slot $slot: removing stray IN-WORKTREE target/ (redirect was clobbered mid-lane)" >&2
        find target -mindepth 1 -delete
        rmdir target
    fi
    git clean -fdx --exclude=.cargo >/dev/null
    cat >.cargo/config.toml <<EOF
# Per-slot build isolation. Do NOT commit this file.
[alias]
xtask = "run --quiet -p xtask --"

[build]
target-dir = "$slot_target"

[env]
TMPDIR = "$slot_tmp"
EOF
    git update-index --assume-unchanged .cargo/config.toml
)

bash "$repo_root/scripts/check-worktree-cargo-target.sh" "$slot_dir"

# btrfs reflink seeding: a freshly-pruned slot target cold-builds tens of GB.
# The host FS is btrfs, so seed an EMPTY slot target from the main checkout's
# warm target via reflink -- metadata-only CoW copy, near-instant, extents
# shared until divergence. This is the TBW win: registry-dependency artifacts
# (the bulk of a cold build: tokio/syn/...) are path-independent and hit
# across worktrees; only the per-task delta is physically written.
main_target="$repo_root/target"
slot_artifact="$(find "$slot_target" -mindepth 1 -maxdepth 1 \
    ! -name .rustc_info.json ! -name tmp -print -quit)"
if [[ -z "$slot_artifact" && -d "$main_target/debug" ]]; then
    rm -f "$slot_target/.rustc_info.json"
    if cp --reflink=always -a "$main_target/." "$slot_target/" 2>/dev/null; then
        echo "slot $slot: target reflink-seeded from main's warm cache"
    else
        # Not btrfs / cross-device: skip loudly rather than fall back to a full
        # physical copy (slower than the cold build it tries to avoid).
        echo "slot $slot: reflink seeding unavailable (non-btrfs or cross-device); cold cache" >&2
        find "$slot_target" -mindepth 1 -delete 2>/dev/null || true
        mkdir -p "$slot_tmp"
    fi
fi

# Cargo build-script outputs can survive a cross-worktree reflink seed even
# when ordinary workspace artifacts miss. Their fingerprints bake in the
# absolute `rerun-if-changed` paths from the compiling worktree, and the
# compiled build-script executable bakes in CARGO_MANIFEST_DIR -- so reusing
# main's copy in a slot may read main's source. Invalidate any run-build-script
# outputs that watch this repo through a worktree other than the slot.
declare -A foreign_build_packages=()
for profile in debug release; do
    fingerprint_root="$slot_target/$profile/.fingerprint"
    [[ -d "$fingerprint_root" ]] || continue
    while IFS= read -r -d '' fingerprint; do
        if grep -Fq "$repo_root/" "$fingerprint" && ! grep -Fq "$slot_dir/" "$fingerprint"; then
            fingerprint_dir="${fingerprint%/*}"
            artifact="${fingerprint_dir##*/}"
            package="${artifact%-*}"
            foreign_build_packages["$profile|$package"]=1
        fi
    done < <(
        find "$fingerprint_root" -mindepth 2 -maxdepth 2 \
            -type f -name run-build-script-build-script-build.json -print0
    )
done
for key in "${!foreign_build_packages[@]}"; do
    IFS='|' read -r profile package <<<"$key"
    for artifact_dir in \
        "$slot_target/$profile/.fingerprint/$package-"* \
        "$slot_target/$profile/build/$package-"*
    do
        [[ -d "$artifact_dir" ]] || continue
        find "$artifact_dir" -mindepth 1 -delete
        rmdir "$artifact_dir"
    done
done
if (( ${#foreign_build_packages[@]} > 0 )); then
    echo "slot $slot: invalidated ${#foreign_build_packages[@]} foreign build-script package cache(s)"
fi

echo "slot $slot reset to $base_branch @ $base_sha (target-dir restored)"

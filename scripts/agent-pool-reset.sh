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
# A task may have renamed or switched away from the long-lived slot branch.
# Switch back explicitly so the next handoff always works on `agent-slot-N`.
# `git switch --force` also rewrites .cargo/config.toml back to the committed
# `[alias]`-only content, stripping the per-slot `[build] target-dir`
# entry set by agent-pool-init.sh. After reset we rewrite the per-slot
# override so the slot keeps its isolated cargo target dir (and the
# incremental cache that goes with it).
slot_target="$HOME/dream-slot-$slot-disk"
slot_tmp="$slot_target/tmp"
# HARD GUARD: a Rust workspace target is 40-60G and tmpfs is RAM-backed --
# filling it exhausts HOST memory and crashes the box, not just the build.
# Refuse loudly rather than degrade. (This regressed once via /tmp slot
# targets; the leftovers held ~45G of RAM.)
mkdir -p "$slot_target" "$slot_tmp"
fstype="$(stat -f -c %T "$slot_target")"
case "$fstype" in
    tmpfs|ramfs)
        echo "error: target dir $slot_target is on $fstype (RAM-backed)." >&2
        echo "Rust targets on tmpfs exhaust host memory; use an on-disk path." >&2
        exit 1;;
esac
if [[ ! -e "$slot_target/CACHEDIR.TAG" ]]; then
    printf 'Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n' \
        >"$slot_target/CACHEDIR.TAG"
fi
(
    cd "$slot_dir"
    git switch --force "$slot_branch" >/dev/null
    git reset --hard "$slot_branch" >/dev/null
    # NOTE: --exclude=target protects an in-worktree target/ if one exists,
    # which also means a mid-lane .cargo/config.toml clobber (observed: the
    # dual-target anomaly, 2026-07-12) leaves its in-repo build detritus
    # behind. Delete any in-worktree target at reset -- the redirected slot
    # target is the only sanctioned one.
    if [[ -d target ]]; then
        echo "slot $slot: removing stray IN-WORKTREE target/ (the redirect was clobbered mid-lane)" >&2
        find target -mindepth 1 -delete
        rmdir target
    fi
    git clean -fdx --exclude=.cargo >/dev/null
    cat >.cargo/config.toml <<EOF
# Per-slot build isolation. Do NOT commit this file.
[build]
target-dir = "$slot_target"

[alias]
xtask = "run --quiet -p xtask --"

[env]
TMPDIR = { value = "$slot_tmp", force = true }
EOF
    git update-index --no-assume-unchanged .cargo/config.toml
    git update-index --skip-worktree .cargo/config.toml
)

bash "$repo_root/scripts/check-worktree-cargo-target.sh" "$slot_dir"

pending_relocation="$slot_target/.dreamvm-relocated-cargo-invalidation-pending"

# A prior reset may have been interrupted after copying a foreign target but
# before its path-sensitive packages were invalidated. The marker is created
# before copying starts and removed only after Cargo's package-scoped clean
# succeeds, so servicing it here makes reset retry-safe.
bash "$repo_root/scripts/invalidate-relocated-cargo-package.sh" \
    "$slot_dir/Cargo.toml" \
    "$slot_target" \
    "$pending_relocation" \
    dreamvm-test-support

# btrfs reflink seeding: a freshly-pruned slot target cold-builds 40-60G.
# The host FS is btrfs, so seed an EMPTY slot target from the main
# checkout's warm target via reflink -- metadata-only copy, near-instant,
# extents shared until divergence. Registry-dependency artifacts (the bulk
# of a cold build: tokio/syn/cranelift/...) are path-independent and hit
# across worktrees; most workspace-member artifacts miss and rebuild. A slot
# target that already has content keeps its own (better) incremental cache.
main_target="${DREAMVM_MAIN_TARGET_DIR:-$HOME/dream-main-disk}"
if [[ ! -d "$main_target/debug" ]]; then
    main_target="$repo_root/target"
fi
# Cargo may leave its metadata file behind after a clean, and every slot owns a
# `tmp/` directory for build-script scratch data. Neither is a build artifact,
# so neither should prevent an otherwise empty target from being seeded.
slot_artifact="$(find "$slot_target" -mindepth 1 -maxdepth 1 \
    ! -name .rustc_info.json ! -name CACHEDIR.TAG ! -name tmp -print -quit)"
if [[ -z "$slot_artifact" && -d "$main_target/debug" ]]; then
    rm -f "$slot_target/.rustc_info.json"
    : >"$pending_relocation"
    if cp --reflink=always -a "$main_target/." "$slot_target/" 2>/dev/null; then
        echo "slot $slot: target reflink-seeded from main's warm cache"
        # `dreamvm-test-support` embeds CARGO_MANIFEST_DIR in its ordinary
        # library artifact so fixture_path() can locate committed files.
        # Cargo's package fingerprint does not make that artifact miss after a
        # target is copied to a different worktree (or restored from another
        # host). A slot build can otherwise link the foreign path into freshly
        # rebuilt test binaries.
        #
        # Clean only this path-sensitive package after a successful seed.
        # Rebuilding it changes the dependency artifact timestamp, so Cargo
        # relinks consumers while retaining the registry and unrelated
        # workspace artifacts that make seeding worthwhile.
        bash "$repo_root/scripts/invalidate-relocated-cargo-package.sh" \
            "$slot_dir/Cargo.toml" \
            "$slot_target" \
            "$pending_relocation" \
            dreamvm-test-support
        echo "slot $slot: invalidated relocated dreamvm-test-support cache"
    else
        # Not btrfs / cross-device: skip loudly rather than fall back to a
        # full physical copy (that would be slower than the cold build it
        # tries to avoid).
        echo "slot $slot: reflink seeding unavailable (non-btrfs or cross-device); cold cache" >&2
        find "$slot_target" -mindepth 1 -delete 2>/dev/null || true
    fi
fi

# Cargo build-script outputs can survive a cross-worktree reflink seed even
# when ordinary workspace artifacts miss. Their fingerprints contain the
# absolute `rerun-if-changed` paths printed by the build script. Reusing one
# from main means a slot-local source edit may rebuild the crate while leaving
# generated data stale. `dreamvm-cli` exposed this by embedding main's older
# source archive in a slot build.
#
# Find run-build-script outputs that watch this repository through some
# worktree other than the slot. The compiled build-script executable must go
# with them: Rust's `env!("CARGO_MANIFEST_DIR")` bakes the compiling worktree
# into that executable, so merely rerunning a copy compiled on main still reads
# main. Registry dependency artifacts remain warm.
declare -A foreign_build_packages=()
for profile in debug release; do
    fingerprint_root="$slot_target/$profile/.fingerprint"
    if [[ -d "$fingerprint_root" ]]; then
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
    fi

    build_root="$slot_target/$profile/build"
    if [[ -d "$build_root" ]]; then
        while IFS= read -r -d '' fingerprint; do
            if grep -Fq "$repo_root/" "$fingerprint" && ! grep -Fq "$slot_dir/" "$fingerprint"; then
                fingerprint_dir="${fingerprint%/*}"
                unit_dir="${fingerprint_dir%/*}"
                package_dir="${unit_dir%/*}"
                package="${package_dir##*/}"
                foreign_build_packages["$profile|$package"]=1
            fi
        done < <(
            find "$build_root" -mindepth 4 -maxdepth 4 \
                -type f -path '*/fingerprint/run-build-script-build-script-build.json' -print0
        )
    fi
done
for key in "${!foreign_build_packages[@]}"; do
    IFS='|' read -r profile package <<<"$key"
    for artifact_dir in \
        "$slot_target/$profile/.fingerprint/$package-"* \
        "$slot_target/$profile/build/$package-"* \
        "$slot_target/$profile/build/$package"
    do
        [[ -d "$artifact_dir" ]] || continue
        # Cargo names these `<package>-<16 hex digits>`; a longer package name
        # sharing the prefix (`<package>-other-<hash>`) is not this package.
        if [[ "$artifact_dir" != */"$package" ]]; then
            [[ "${artifact_dir##*/}" =~ ^"$package"-[0-9a-f]{16}$ ]] || continue
        fi
        find "$artifact_dir" -mindepth 1 -delete
        rmdir "$artifact_dir"
    done
done
if (( ${#foreign_build_packages[@]} > 0 )); then
    echo "slot $slot: invalidated ${#foreign_build_packages[@]} foreign build-script package cache(s)"
fi

echo "slot $slot reset to main @ $main_sha (target-dir restored)"

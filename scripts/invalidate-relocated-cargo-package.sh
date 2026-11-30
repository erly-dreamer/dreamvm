#!/usr/bin/env bash
# Remove only named Cargo packages from a target copied between worktrees.
#
# Usage:
#   scripts/invalidate-relocated-cargo-package.sh \
#     <workspace-manifest> <target-dir> <pending-marker> \
#     <package> [<package>...]
#
# Cargo owns the artifact layout, so use its package-scoped clean operation
# rather than duplicating filename and fingerprint conventions here. The
# pending marker is removed only after Cargo succeeds, making callers
# retry-safe across failures and interruption.

set -euo pipefail

if (( $# < 4 )); then
    echo "usage: $0 <workspace-manifest> <target-dir> <pending-marker> <package> [<package>...]" >&2
    exit 2
fi

manifest="$1"
target_dir="$2"
pending_marker="$3"
shift 3

if [[ ! -f "$manifest" ]]; then
    echo "error: workspace manifest does not exist: $manifest" >&2
    exit 1
fi
if [[ ! -d "$target_dir" ]]; then
    echo "error: Cargo target directory does not exist: $target_dir" >&2
    exit 1
fi
# Compare resolved paths so `..` components and symlinks cannot place the
# marker outside the target.
if [[ "$(realpath -m -- "$pending_marker")" != "$(realpath -m -- "$target_dir")/"* ]]; then
    echo "error: pending marker must be inside the Cargo target: $pending_marker" >&2
    exit 1
fi

# The ordinary reset path calls this before inspecting a warm target. Avoid
# invoking Cargo unless an earlier or current seed transaction is pending.
if [[ ! -e "$pending_marker" ]]; then
    exit 0
fi

clean_args=()
for package in "$@"; do
    if [[ -z "$package" || "$package" == -* ]]; then
        echo "error: invalid package name: $package" >&2
        exit 1
    fi
    clean_args+=(-p "$package")
done

cargo clean \
    --manifest-path "$manifest" \
    --target-dir "$target_dir" \
    "${clean_args[@]}"

# If the process is killed before this unlink, the next reset repeats the
# package-scoped clean. If it is killed after, Cargo already completed.
rm -f -- "$pending_marker"

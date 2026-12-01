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
# `rm` unlinks the marker entry itself and follows only its parent directories,
# so the resolved parent (not the entry) must lie inside the target. This also
# rejects `..` components and symlinked parents.
marker_parent="$(realpath -m -- "$(dirname -- "$pending_marker")")"
target_real="$(realpath -m -- "$target_dir")"
if [[ "$marker_parent/" != "$target_real/"* ]]; then
    echo "error: pending marker must be inside the Cargo target: $pending_marker" >&2
    exit 1
fi
marker="$marker_parent/$(basename -- "$pending_marker")"

# The ordinary reset path calls this before inspecting a warm target. Avoid
# invoking Cargo unless an earlier or current seed transaction is pending.
if [[ ! -e "$marker" && ! -L "$marker" ]]; then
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

# Cargo only writes CACHEDIR.TAG when it creates the target directory itself,
# whereas DREAM pre-creates `<target>/tmp` before invoking Cargo. Ensure the
# standard tag exists on DreamVM-managed targets so `cargo clean -p` succeeds.
if [[ ! -e "$target_dir/CACHEDIR.TAG" ]]; then
    printf 'Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n' \
        >"$target_dir/CACHEDIR.TAG"
fi

cargo clean \
    --manifest-path "$manifest" \
    --target-dir "$target_dir" \
    "${clean_args[@]}"

# If the process is killed before this unlink, the next reset repeats the
# package-scoped clean. If it is killed after, Cargo already completed.
rm -f -- "$marker"

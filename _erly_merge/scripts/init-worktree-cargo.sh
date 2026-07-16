#!/usr/bin/env bash
#
# scripts/init-worktree-cargo.sh
#
# Writes a per-worktree [build] target-dir into .cargo/config.toml so that
# parallel agents never share build artifacts with the main repo or with each
# other. The target path is derived from the worktree directory name, making
# it stable across agent restarts.
#
# Ported from ../dreamvm/scripts/init-worktree-cargo.sh, adapted to erly's
# slot target naming ($HOME/erly-<worktree-name>-disk).
#
# This script is idempotent: re-running it in the same worktree overwrites
# .cargo/config.toml with the same content.
#
# In the main repo (not a worktree) the script exits silently -- cargo
# already resolves the main target/ from the workspace root, and there is
# only one agent there at a time.
#
# The resulting .cargo/config.toml is NOT committed; it is a per-worktree
# local override of the committed config (which provides only the [alias]).
# The generated file extends the committed content with [build] target-dir.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Determine whether we are inside a worktree.  In a git worktree, .git is a
# *file* (containing "gitdir: ..."); in the main checkout, .git is a
# *directory*.  If it is a directory, we are in the main repo -- exit cleanly.
GIT_PATH="${REPO_ROOT}/.git"
if [ -d "${GIT_PATH}" ]; then
    exit 0
fi
if [ ! -f "${GIT_PATH}" ]; then
    # No .git at all -- unexpected; exit without breaking anything.
    exit 0
fi

# Derive a unique, stable name from the worktree directory.  Route the
# target-dir onto the on-disk home filesystem, NOT /tmp: /tmp is a tmpfs
# (RAM-backed), and a full workspace target is tens of GB, so building there
# eats active memory and a few parallel agents can exhaust it.  The home fs
# has terabytes free.
WT_NAME="$(basename "${REPO_ROOT}")"
TARGET_DIR="${HOME}/erly-${WT_NAME}-disk"

# HARD GUARD: a Rust workspace target is large and tmpfs is RAM-backed --
# filling it exhausts HOST memory and crashes the box, not just the build.
TMP_DIR="${TARGET_DIR}/tmp"
mkdir -p "${TARGET_DIR}" "${TMP_DIR}"
fstype="$(stat -f -c %T "${TARGET_DIR}")"
case "$fstype" in
    tmpfs|ramfs)
        echo "error: target dir ${TARGET_DIR} is on $fstype (RAM-backed)." >&2
        echo "Rust targets on tmpfs exhaust host memory; use an on-disk path." >&2
        exit 1;;
esac

CARGO_CONFIG="${REPO_ROOT}/.cargo/config.toml"

# Write (or overwrite) .cargo/config.toml with the alias AND target-dir AND
# TMPDIR. The alias is required by the justfile recipes (cargo xtask ...);
# dropping it (as erly's earlier init did) breaks `cargo xtask` in the slot.
cat > "${CARGO_CONFIG}" << EOF
[alias]
xtask = "run --quiet -p xtask --"

[build]
# Per-worktree build artifact isolation.  Written by scripts/init-worktree-cargo.sh.
# This file is NOT committed; it overrides the committed .cargo/config.toml locally.
target-dir = "${TARGET_DIR}"

[env]
# Keep test and tool scratch space off RAM-backed /tmp.
TMPDIR = "${TMP_DIR}"
EOF

# Mark the file as assume-unchanged in the local worktree index so that
# `git status` and `git add` do not pick it up.  Local-only index flag.
git -C "${REPO_ROOT}" update-index --assume-unchanged .cargo/config.toml 2>/dev/null || true

# Keep the writer and the pre-build check on one contract.
bash "${SCRIPT_DIR}/check-worktree-cargo-target.sh" "${REPO_ROOT}"

echo "erly-wt: target-dir set to ${TARGET_DIR}" >&2

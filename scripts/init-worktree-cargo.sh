#!/usr/bin/env bash
#
# scripts/init-worktree-cargo.sh
#
# Writes a per-worktree [build] target-dir into .cargo/config.toml so that
# parallel agents never share build artifacts with the main repo or with each
# other. The target path is derived from the worktree directory name, making
# it stable across agent restarts.
#
# This script is idempotent: re-running it in the same worktree overwrites
# .cargo/config.toml with the same content.
#
# Invocation: called automatically via the SessionStart hook in
# .claude/settings.json when Claude Code starts in any worktree. May also
# be run manually:
#
#   bash scripts/init-worktree-cargo.sh
#
# In the main repo (not a worktree) the script exits silently -- cargo
# already resolves the main target/ from the workspace root, and there is
# only one agent there at a time.
#
# The resulting .cargo/config.toml is NOT committed; it is a per-worktree
# local override of the committed config (which provides only the [alias]).
# The generated file extends the committed content with [build] target-dir.

set -euo pipefail

# Resolve the directory where this script lives, then find the repo root
# (one level up from scripts/).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Determine whether we are inside a worktree.  In a git worktree, .git is a
# *file* (containing "gitdir: ..."); in the main checkout, .git is a
# *directory*.  If it is a directory, we are in the main repo -- exit cleanly.
GIT_PATH="${REPO_ROOT}/.git"
if [ -d "${GIT_PATH}" ]; then
    # Main repo: nothing to do.
    exit 0
fi
if [ ! -f "${GIT_PATH}" ]; then
    # No .git at all -- unexpected; exit without breaking anything.
    exit 0
fi

# Derive a stable name from the worktree directory (worktree directory names
# must be unique per user, as the target path is built from the name alone).  Route the
# target-dir onto the on-disk home filesystem, NOT /tmp: /tmp is a tmpfs
# (RAM-backed), and a full workspace target is ~40-60G, so building there
# eats active memory and a few parallel agents can exhaust it.  The home fs
# has terabytes free.
WT_NAME="$(basename "${REPO_ROOT}")"
TARGET_DIR="${HOME}/dream-${WT_NAME}-disk"

# Two registered worktrees with the same directory name would share one
# target; refuse before creating it or writing any config.
repo_real="$(realpath "${REPO_ROOT}")"
while IFS= read -r registered; do
    registered="${registered#worktree }"
    if [ "$(basename "${registered}")" = "${WT_NAME}" ] \
        && [ "$(realpath -m "${registered}")" != "${repo_real}" ]; then
        echo "error: worktree ${registered} also uses the name '${WT_NAME}'; both would share ${TARGET_DIR}." >&2
        echo "Give each linked worktree a distinct directory name." >&2
        exit 1
    fi
done < <(git -C "${REPO_ROOT}" worktree list --porcelain | grep '^worktree ')


# HARD GUARD: a Rust workspace target is 40-60G and tmpfs is RAM-backed --
# filling it exhausts HOST memory and crashes the box, not just the build.
# Refuse loudly rather than degrade. (This regressed once via /tmp slot
# targets; the leftovers held ~45G of RAM.)
TMP_DIR="${TARGET_DIR}/tmp"
mkdir -p "${TARGET_DIR}" "${TMP_DIR}"
fstype="$(stat -f -c %T "${TARGET_DIR}")"
case "$fstype" in
    tmpfs|ramfs)
        echo "error: target dir ${TARGET_DIR} is on $fstype (RAM-backed)." >&2
        echo "Rust targets on tmpfs exhaust host memory; use an on-disk path." >&2
        exit 1;;
esac
if [[ ! -e "${TARGET_DIR}/CACHEDIR.TAG" ]]; then
    printf 'Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n' \
        >"${TARGET_DIR}/CACHEDIR.TAG"
fi

CARGO_CONFIG="${REPO_ROOT}/.cargo/config.toml"

# Write (or overwrite) .cargo/config.toml with both the alias and target-dir.
# The alias is required by the justfile recipes (cargo xtask ...).
# target-dir pins build artifacts to the per-worktree on-disk path.
cat > "${CARGO_CONFIG}" << EOF
[alias]
xtask = "run --quiet -p xtask --"

[build]
# Per-worktree build artifact isolation.  Written by scripts/init-worktree-cargo.sh
# (called from the SessionStart hook in .claude/settings.json).  This file is
# NOT committed; it overrides the committed .cargo/config.toml locally.
target-dir = "${TARGET_DIR}"

[env]
# Keep test and tool scratch space off RAM-backed /tmp. Direct cargo commands
# inherit this setting, overriding any TMPDIR already in the environment; the
# justfile applies the same policy in every checkout.
TMPDIR = { value = "${TMP_DIR}", force = true }
EOF

# Mark the file skip-worktree in the local worktree index so that
# `git status`, `git add`, stash, reset --hard, merge, and rebase leave the
# local copy alone (assume-unchanged is only a performance hint, and those
# commands overwrite it). This is a local-only index
# flag; it does not affect other checkouts or the committed file on main.
# update-index applies one marking mode per call, so clear and set separately.
git -C "${REPO_ROOT}" update-index --no-assume-unchanged .cargo/config.toml
git -C "${REPO_ROOT}" update-index --skip-worktree .cargo/config.toml

# Keep the writer and the pre-build check on one contract. This catches a
# future naming/path change here before an agent starts compiling.
bash "${SCRIPT_DIR}/check-worktree-cargo-target.sh" "${REPO_ROOT}"

echo "dream-wt: target-dir set to ${TARGET_DIR}" >&2

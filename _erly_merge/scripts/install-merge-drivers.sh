#!/usr/bin/env bash
# Register this repo's merge drivers in local git config.
#
# `.gitattributes` names a driver; git will not run one it has no definition
# for, and a missing definition is silent -- you get an ordinary conflict
# rather than an error, which is easy to mistake for "the driver ran and could
# not resolve it". Run this once per clone. Worktrees share the parent's
# config, so a pool slot needs nothing extra.
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

git config merge.reexport-baseline.name \
    're-export ledger: union of deletions, preserving reason rewrites'
git config merge.reexport-baseline.driver \
    "$repo_root/scripts/merge-reexport-baseline.py %O %A %B"

echo "installed: merge.reexport-baseline"
echo "verify with: python3 scripts/merge-reexport-baseline.py --self-test"

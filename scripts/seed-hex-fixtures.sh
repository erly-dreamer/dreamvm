#!/usr/bin/env bash
# Seed the local Hex package cache and the pinned Elixir installation's Hex and
# rebar3 archives. Mix fixtures and acceptance projects use this cache with
# HEX_OFFLINE=1 in the test suite, so this script is the one setup step that
# needs network access.
#
# Every committed mix.lock below `crates/dreamvm-cli/tests/fixtures`,
# `acceptance`, and `examples` is discovered automatically. Preflight reads
# the same set of
# locks and reports all missing packages before it starts compiling the
# workspace.
#
# `just preflight` runs this automatically when an archive, the Hex registry
# cache, or a locked package is missing. To repair or refresh the cache
# directly, run from the repo root via mise so the pinned toolchain resolves
# (mise reads its config from the CALLER's cwd, not the fixture copy):
#
#   mise exec -- bash scripts/seed-hex-fixtures.sh
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"

mix local.hex --force
mix local.rebar --force

seed_dir="$(mktemp -d)"
trap 'rm -rf "$seed_dir"' EXIT

seeded=0
while IFS= read -r -d '' lock; do
    project="$(dirname "$lock")"
    copy="$seed_dir/fixture-$seeded"
    cp -R "$project" "$copy"
    rm -rf "$copy/deps" "$copy/_build"
    (cd "$copy" && mix deps.get)
    seeded=$((seeded + 1))
done < <(
    find "$repo_root/crates/dreamvm-cli/tests/fixtures" "$repo_root/acceptance" "$repo_root/examples" \
        -type d \( -name deps -o -name _build -o -name target -o -name build \) -prune -o \
        -type f -name mix.lock -print0 \
        | sort -z
)

echo "hex cache seeded from $seeded committed fixture lock(s)"

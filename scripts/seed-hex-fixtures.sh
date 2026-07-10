#!/usr/bin/env bash
# seed-hex-fixtures.sh -- one-time ONLINE seed of the local hex caches
# (the ~/.hex package cache + the hex/rebar archives) so the hex-dep mix
# fixture tests can provision OFFLINE (HEX_OFFLINE=1) on a fresh box or
# CI runner. The committed mix.lock pins exact versions + checksums, so
# the seed is deterministic.
#
# Seeded fixtures:
#   - plug_bandit (dream_plug_bandit_diff; runs in the default suite)
# The `#[ignore]`d telemock/fleet suites (parallel-load flake) carry no
# mix.lock; their sole hex dep (`telemetry`) rides along with the
# plug_bandit seed. If they ever gain a dep outside plug_bandit's lock,
# commit a mix.lock for them and add them here.
#
# `local.rebar` matters: `telemetry` is a rebar3 package, and without a
# seeded rebar3 the tests' offline `mix compile` would fetch one at
# compile time (or fail on a truly offline box).
#
# Run from the repo root via mise so the pinned toolchain resolves
# (mise reads its config from the CALLER's cwd, not the fixture copy):
#
#   mise exec -- bash scripts/seed-hex-fixtures.sh
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"

mix local.hex --force
mix local.rebar --force

seed_dir="$(mktemp -d)"
trap 'rm -rf "$seed_dir"' EXIT

cp -R "$repo_root/crates/dreamvm-cli/tests/fixtures/plug_bandit" "$seed_dir/seed"
(cd "$seed_dir/seed" && mix deps.get)

echo "hex cache seeded from plug_bandit/mix.lock"

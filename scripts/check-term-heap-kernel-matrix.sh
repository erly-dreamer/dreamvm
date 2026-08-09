#!/usr/bin/env bash
# Check the temporary term-kernel build authority without adding recursive
# Cargo work to ordinary unit tests.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(realpath -m "${script_dir}/..")"

bash "${script_dir}/check-worktree-cargo-target.sh" "$repo_root"
cd "$repo_root"

if [[ -n "${TMPDIR:-}" ]]; then
    scratch_root="$TMPDIR"
elif [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    scratch_root="${CARGO_TARGET_DIR%/}/tmp"
else
    configured_target="$(awk '
        /^[[:space:]]*\[build\][[:space:]]*$/ { in_build = 1; next }
        /^[[:space:]]*\[/ { in_build = 0 }
        in_build && /^[[:space:]]*target-dir[[:space:]]*=/ {
            value = $0
            sub(/^[^=]*=[[:space:]]*/, "", value)
            sub(/[[:space:]]*#.*/, "", value)
            gsub(/^[[:space:]"\047]+|[[:space:]"\047]+$/, "", value)
            print value
            exit
        }
    ' "${repo_root}/.cargo/config.toml")"
    if [[ -n "$configured_target" ]]; then
        [[ "$configured_target" == /* ]] || \
            configured_target="${repo_root}/${configured_target}"
        scratch_root="${configured_target%/}/tmp"
    else
        scratch_root="${repo_root}/target/tmp"
    fi
fi
mkdir -p "$scratch_root"
scratch="$(mktemp -d "${scratch_root%/}/dreamvm-term-kernel-matrix.XXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT

fail() {
    echo "error: term-heap kernel feature matrix: $1" >&2
    exit 1
}

require_line() {
    local file="$1"
    local expected="$2"
    grep -Fqx "$expected" "$file" || fail "missing feature edge: ${expected}"
}

reject_line() {
    local file="$1"
    local rejected="$2"
    if grep -Fqx "$rejected" "$file"; then
        fail "unexpected feature edge: ${rejected}"
    fi
}

expect_failure() {
    local name="$1"
    local expected="$2"
    shift 2
    local log="${scratch}/${name}.log"

    if "$@" >"$log" 2>&1; then
        fail "${name} unexpectedly compiled"
    fi
    if ! grep -Fq "$expected" "$log"; then
        sed -n '1,160p' "$log" >&2
        fail "${name} failed without the expected diagnostic"
    fi
}

# The ordinary CLI still selects the shipped arena and native-entry contract.
cargo check -p dreamvm-cli
cargo tree -p dreamvm-cli -e features -i dreamvm-term \
    --edges normal,build \
    | grep -o 'dreamvm-term feature "[^"]*"' \
    | sort -u >"${scratch}/default-features"
require_line "${scratch}/default-features" 'dreamvm-term feature "unsafe-arena"'
require_line \
    "${scratch}/default-features" \
    'dreamvm-term feature "legacy-owning-term-abi"'

# The reusable test facades retain their historical arena default explicitly.
# Scheduler migration tests consume both with defaults off below.
for test_facade in dreamvm-test-harness dreamvm-test; do
    cargo tree -p "$test_facade" -e features -i dreamvm \
        --edges normal,build \
        | grep -o 'dreamvm feature "[^"]*"' \
        | sort -u >"${scratch}/${test_facade}-default-features"
    require_line \
        "${scratch}/${test_facade}-default-features" \
        'dreamvm feature "unsafe-arena"'
done

# The migration composition is safe and interpreter-only, while the same
# Cranelift backend may still lower and inspect an AOT object.
cargo check -p dreamvm-cli --no-default-features \
    --features term-heap-kernel-migration
cargo tree -p dreamvm-cli --no-default-features \
    --features term-heap-kernel-migration -e features -i dreamvm-term \
    --edges normal,build \
    | grep -o 'dreamvm-term feature "[^"]*"' \
    | sort -u >"${scratch}/migration-features"
require_line \
    "${scratch}/migration-features" \
    'dreamvm-term feature "term-heap-kernel-migration"'
reject_line "${scratch}/migration-features" 'dreamvm-term feature "unsafe-arena"'
reject_line \
    "${scratch}/migration-features" \
    'dreamvm-term feature "legacy-owning-term-abi"'

# ADR 0046's evidence kernel is direct-crate only. Its sole manifest entry
# implies the safe migration composition and cannot be forwarded by another
# workspace crate.
mapfile -t tournament_manifests < <(
    find . -name Cargo.toml -type f -exec \
        grep -lF 'unsafe-region-set-storage-tournament' {} + | sort
)
if [[ "${#tournament_manifests[@]}" -ne 1 ]] || \
    [[ "${tournament_manifests[0]}" != "./crates/dreamvm-term/Cargo.toml" ]]; then
    fail "the RegionSet storage tournament feature must have one direct manifest owner"
fi
cargo check -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament
cargo tree -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament \
    -e features -i dreamvm-term --edges normal,build \
    | grep -o 'dreamvm-term feature "[^"]*"' \
    | sort -u >"${scratch}/region-set-tournament-features"
require_line \
    "${scratch}/region-set-tournament-features" \
    'dreamvm-term feature "unsafe-region-set-storage-tournament"'
require_line \
    "${scratch}/region-set-tournament-features" \
    'dreamvm-term feature "term-heap-kernel-migration"'
reject_line \
    "${scratch}/region-set-tournament-features" \
    'dreamvm-term feature "unsafe-arena"'
reject_line \
    "${scratch}/region-set-tournament-features" \
    'dreamvm-term feature "legacy-owning-term-abi"'

# Include dev edges because these are the exact edges used to compile the
# scheduler's feature-only unit tests. Neither test facade may silently restore
# a legacy term authority in this composition.
cargo tree -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration -e features -i dreamvm-term \
    --edges normal,build,dev \
    | grep -o 'dreamvm-term feature "[^"]*"' \
    | sort -u >"${scratch}/scheduler-migration-features"
require_line \
    "${scratch}/scheduler-migration-features" \
    'dreamvm-term feature "term-heap-kernel-migration"'
reject_line \
    "${scratch}/scheduler-migration-features" \
    'dreamvm-term feature "unsafe-arena"'
reject_line \
    "${scratch}/scheduler-migration-features" \
    'dreamvm-term feature "legacy-owning-term-abi"'

cargo test -p dreamvm-jit-cranelift --no-default-features \
    --features term-heap-kernel-migration --lib \
    compiler::tests::production_static_emission_seam_returns_one_exact_product \
    -- --exact
cargo test -p dreamvm-gc --no-default-features \
    --features term-heap-kernel-migration --lib \
    migration_authority::tests::authority_does_not_expand_the_safe_heap_record \
    -- --exact
cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration --lib \
    process::tests::process_hot_record_stays_compact -- --exact

# Exercise the proof modules behind the migration feature. A feature-only
# `cargo check` does not compile their unit, property, or trybuild tests.
cargo test -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration --lib execution_word
cargo test -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration --test execution_word_ui
cargo test -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration --test root_scan_identity_ui
cargo test -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament --lib storage_kernel
cargo test -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament \
    --test region_set_storage_allocations
cargo test -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament \
    --test region_set_storage_ui
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration --lib \
    root_inventory::tests::owner_bound
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration --lib \
    root_inventory::tests::dynamic_native_roots_reject_before_enumeration_or_mutation \
    -- --exact
cargo test -p dreamvm-gc --no-default-features \
    --features term-heap-kernel-migration --lib execution_word_proof
cargo test -p dreamvm-gc --no-default-features \
    --features term-major-density-packet --lib migration_major_packet

expect_failure \
    migration_with_old_arena \
    '`term-heap-kernel-migration` and the legacy `unsafe-arena` heap authority cannot coexist' \
    cargo check -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration,unsafe-arena

expect_failure \
    region_set_tournament_with_old_arena \
    '`unsafe-region-set-storage-tournament` cannot coexist with the production `unsafe-arena` heap authority' \
    cargo check -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament,unsafe-arena
expect_failure \
    region_set_tournament_with_legacy_abi \
    '`unsafe-region-set-storage-tournament` cannot coexist with the production legacy owning `Term` ABI' \
    cargo check -p dreamvm-term --no-default-features \
    --features unsafe-region-set-storage-tournament,legacy-owning-term-abi

native_diagnostic='`term-heap-kernel-migration` cannot coexist with the legacy owning `Term` ABI required by generated-native entry'
expect_failure \
    migration_with_cli_native_entry \
    "$native_diagnostic" \
    cargo check -p dreamvm-cli --no-default-features \
    --features term-heap-kernel-migration,unsafe-jit
expect_failure \
    migration_with_direct_native_entry \
    "$native_diagnostic" \
    cargo check -p dreamvm-jit-cranelift --no-default-features \
    --features term-heap-kernel-migration,unsafe-jit

echo "term-heap kernel feature matrix passed"

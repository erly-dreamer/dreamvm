#!/usr/bin/env bash
# Check the temporary term-kernel build authority without adding recursive
# Cargo work to ordinary unit tests.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(realpath -m "${script_dir}/..")"

bash "${script_dir}/check-worktree-cargo-target.sh" "$repo_root"
cd "$repo_root"

scratch="$(mktemp -d "${TMPDIR%/}/dreamvm-term-kernel-matrix.XXXXXX")"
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
cargo test -p dreamvm-gc --no-default-features \
    --features term-heap-kernel-migration --lib execution_word_proof
cargo test -p dreamvm-gc --no-default-features \
    --features term-major-density-packet --lib migration_major_packet

expect_failure \
    migration_with_old_arena \
    '`term-heap-kernel-migration` and the legacy `unsafe-arena` heap authority cannot coexist' \
    cargo check -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration,unsafe-arena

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

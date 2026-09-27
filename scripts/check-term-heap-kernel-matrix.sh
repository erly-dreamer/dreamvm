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

require_and_run_exact_test() {
    local name="$1"
    local test_name="$2"
    shift 2
    local list="${scratch}/${name}-tests.list"

    "$@" -- --list >"$list"
    grep -Fqx "${test_name}: test" "$list" || \
        fail "${name} is missing exact test: ${test_name}"
    "$@" "$test_name" -- --exact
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

# The consuming crates exercise their completed selected boundaries directly.
cargo test -p dreamvm-jit-cranelift --no-default-features \
    --features term-heap-kernel-migration --lib \
    compiler::tests::production_static_emission_seam_returns_one_exact_product \
    -- --exact
cargo test -p dreamvm-jit-cranelift --no-default-features \
    --features term-heap-kernel-migration --lib \
    compiler::tests::portable_image_literal_fails_closed_without_a_selected_native_value_abi \
    -- --exact
cargo test -p dreamvm-gc --no-default-features \
    --features term-heap-kernel-migration \
    --test process_heap_region_set_authority
callback_backend_test='resident_ops::tests::callback_backend_matches_table_addressing_and_semantics'
require_and_run_exact_test \
    process_default_callback_backend "$callback_backend_test" \
    cargo test -p dreamvm-process --lib
require_and_run_exact_test \
    process_migration_callback_backend "$callback_backend_test" \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration --lib
require_and_run_exact_test \
    default_apply2_late_current_admission \
    tests::apply2_current_export_ignores_an_empty_process_snapshot \
    cargo test -p dreamvm-interp --lib
require_and_run_exact_test \
    default_apply2_loaded_handler_real_beam_call_tail \
    apply_2_loaded_missing_export_uses_current_target_handler_in_both_positions \
    cargo test -p dreamvm-sched --test autoload_code_path
cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration --lib \
    process::tests::process_hot_record_stays_compact -- --exact

# Everything the migration feature turns on in the crate that owns it. A
# feature-only `cargo check` compiles none of the unit, property, or trybuild
# tests behind it.
#
# The WHOLE crate rather than a list of targets, because the list was the
# defect: it named five, and `b5_resource_owner_source_guard` and
# `b5_magic_ref_owner_source_guard` were both added behind this feature after
# it was written and never joined it. A guard nothing runs is not a guard. The
# unfiltered run is also cheaper than the enumeration it replaces -- one build,
# one invocation.
cargo test -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration
# Exercise the real scheduler boundaries that exist only in the selected term
# composition. The crate-level feature gate on the map-update oracle otherwise
# makes an ordinary workspace test invocation report a misleading zero tests.
require_and_run_exact_test \
    selected_map_update_gc_oracle \
    selected_map_update_flat_promotion_and_gc_match_pinned_otp \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_map_update_gc_oracle
require_and_run_exact_test \
    selected_get_map_elements_oracle \
    selected_get_map_elements_matches_pinned_otp \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_map_size_oracle \
    selected_map_size_matches_pinned_otp_for_admitted_maps_and_badmap \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_element_oracle \
    selected_element_matches_pinned_otp_for_positions_badarg_and_guard \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_byte_size_oracle \
    selected_byte_size_matches_pinned_otp_for_binary_bitstring_badarg_and_guard \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bit_size_oracle \
    selected_bit_size_matches_pinned_otp_for_bitstrings_contexts_badarg_and_guard \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bit_size_composed_inventory \
    selected_bit_size_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_binary_part_four_mfa_oracle \
    selected_binary_part_four_mfas_match_pinned_otp_for_ranges_errors_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_binary_part_four_mfa_inventory \
    selected_binary_part_four_mfas_are_public_stateless_cost_one_providers \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_binary_part_source_guard
require_and_run_exact_test \
    selected_binary_part_range_brand_boundary \
    selected::tests::prepared_binary_part_range_is_bound_to_its_native_call \
    cargo test -p dreamvm-bif-traits --no-default-features \
    --features term-heap-kernel-migration \
    --lib
# The lexical provider's return-built recipe composes with the lower B5 proof:
# copy through 512 bits, retain one canonical root above it, flatten nested
# repacks, relocate/collect, retire the last edge, and roll allocation failure
# back without publication.
cargo test -p dreamvm-term --no-default-features \
    --features term-heap-kernel-migration \
    execution_word::region_set::storage::binary_match_range_evidence
require_and_run_exact_test \
    selected_hd_oracle \
    selected_hd_matches_pinned_otp_for_proper_improper_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_hd_composed_inventory \
    selected_hd_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_tl_oracle \
    selected_tl_matches_pinned_otp_for_proper_improper_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_tl_composed_inventory \
    selected_tl_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_tuple_size_oracle \
    selected_tuple_size_matches_pinned_otp_for_tuple_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_tuple_size_composed_inventory \
    selected_tuple_size_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_not_oracle \
    selected_not_matches_pinned_otp_for_booleans_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_not_composed_inventory \
    selected_not_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_and_oracle \
    selected_and_matches_pinned_otp_for_strict_booleans_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_and_composed_inventory \
    selected_and_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_or_oracle \
    selected_or_matches_pinned_otp_for_strict_booleans_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_or_composed_inventory \
    selected_or_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_integer_oracle \
    selected_is_integer_matches_pinned_otp_for_value_and_guard_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_integer_composed_inventory \
    selected_is_integer_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_number_oracle \
    selected_is_number_matches_pinned_otp_for_integer_float_and_guard_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_number_composed_inventory \
    selected_is_number_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_tuple_oracle \
    selected_is_tuple_matches_pinned_otp_for_tuple_native_record_identity_and_guard_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_tuple_composed_inventory \
    selected_is_tuple_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_list_to_atom_oracle \
    selected_list_to_atom_matches_pinned_otp_for_gc_call_errors_and_shared_table \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_list_to_atom_composed_inventory \
    selected_list_to_atom_is_public_process_qualified_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_list_to_atom_process_manifest \
    selected_lexical_replacement_manifest_is_exact \
    cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_legacy_process_provider_source_guard
require_and_run_exact_test \
    selected_is_list_oracle \
    selected_is_list_matches_pinned_otp_for_nil_cons_and_guard_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_list_composed_inventory \
    selected_is_list_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_is_list_source_guard
require_and_run_exact_test \
    selected_is_record_oracle \
    selected_is_record_two_and_three_match_pinned_otp_for_tuple_native_and_badarg_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_record_composed_inventory \
    selected_is_record_two_and_three_are_public_stateless_cost_one_providers \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_is_record_source_guard
require_and_run_exact_test \
    selected_is_binary_oracle \
    selected_is_binary_matches_pinned_otp_for_alignment_subbinaries_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_binary_composed_inventory \
    selected_is_binary_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_function_arity_oracle \
    selected_is_function_arity_matches_pinned_otp_for_funs_validation_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_function_arity_composed_inventory \
    selected_is_function_arity_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_integer_range_oracle \
    selected_is_integer_range_matches_pinned_otp_for_bounds_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_integer_range_composed_inventory \
    selected_is_integer_range_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_atom_oracle \
    selected_is_atom_matches_pinned_otp_for_value_and_guard_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_atom_composed_inventory \
    selected_is_atom_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_boolean_oracle \
    selected_is_boolean_matches_pinned_otp_for_value_and_guard_routes \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_boolean_composed_inventory \
    selected_is_boolean_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_abs_oracle \
    selected_abs_matches_pinned_otp_for_numeric_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_abs_max_boundary \
    selected_abs_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_abs_composed_inventory \
    selected_abs_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_float_oracle \
    selected_float_matches_pinned_otp_for_identity_rounding_overflow_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_float_composed_inventory \
    selected_float_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_round_oracle \
    selected_round_matches_pinned_otp_for_numbers_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_round_max_boundary \
    selected_round_preserves_maximum_bignum_identity \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_round_composed_inventory \
    selected_round_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_floor_oracle \
    selected_floor_matches_pinned_otp_for_numbers_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_floor_max_boundary \
    selected_floor_preserves_maximum_bignum_identity \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_floor_composed_inventory \
    selected_floor_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_trunc_oracle \
    selected_trunc_matches_pinned_otp_for_numbers_badarg_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_trunc_max_boundary \
    selected_trunc_preserves_maximum_bignum_identity \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_trunc_composed_inventory \
    selected_trunc_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_unary_minus_oracle \
    selected_unary_minus_matches_pinned_otp_for_numeric_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_unary_minus_max_boundary \
    selected_unary_minus_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_unary_minus_composed_inventory \
    selected_unary_minus_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_bnot_oracle \
    selected_bnot_matches_pinned_otp_for_signed_bignums_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bnot_max_boundary \
    selected_bnot_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bnot_composed_inventory \
    selected_bnot_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_band_oracle \
    selected_band_matches_pinned_otp_for_signed_bignums_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_band_composed_inventory \
    selected_band_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_bor_oracle \
    selected_bor_matches_pinned_otp_for_signed_bignums_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bor_max_boundary \
    selected_bor_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bor_composed_inventory \
    selected_bor_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_bsl_oracle \
    selected_bsl_matches_pinned_otp_for_signed_boxed_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bsl_width_limit \
    selected_bsl_rejects_results_beyond_the_otp_bignum_width \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bsl_max_boundary \
    selected_bsl_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bsl_composed_inventory \
    selected_bsl_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_bsr_oracle \
    selected_bsr_matches_pinned_otp_for_signed_boxed_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bsr_max_boundary \
    selected_bsr_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bsr_composed_inventory \
    selected_bsr_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_bxor_oracle \
    selected_bxor_matches_pinned_otp_for_signed_bignums_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bxor_max_boundary \
    selected_bxor_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_early_service_reduction_accounting \
    selected_early_service_finish_folds_base_reductions_once \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_bxor_composed_inventory \
    selected_bxor_is_public_stateless_base_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_div_oracle \
    selected_div_matches_pinned_otp_for_signed_bignums_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_div_max_boundary \
    selected_div_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_div_composed_inventory \
    selected_div_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_rem_oracle \
    selected_rem_matches_pinned_otp_for_signed_bignums_badarith_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_rem_max_boundary \
    selected_rem_matches_pinned_otp_at_the_maximum_bignum_boundary \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_rem_composed_inventory \
    selected_rem_is_public_stateless_cost_two_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_is_map_key_oracle \
    selected_is_map_key_matches_pinned_otp_for_exact_keys_badmap_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_is_map_key_composed_inventory \
    selected_is_map_key_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_map_get_oracle \
    selected_map_get_matches_pinned_otp_for_exact_values_badkey_badmap_and_guards \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_map_get_composed_inventory \
    selected_map_get_is_public_stateless_cost_one_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_node_one_oracle \
    selected_node_one_matches_pinned_otp_for_identity_resource_badarg_and_guard \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_node_one_oracle
require_and_run_exact_test \
    selected_node_one_composed_inventory \
    selected_node_one_is_process_qualified_bif1_provider \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_map_size_badmap_retry \
    selected_map_size_badmap_retries_with_one_root_and_no_provider_replay \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_get_map_elements_oracle
require_and_run_exact_test \
    selected_map_size_composed_inventory \
    final_selected_table_resolves_every_explicitly_anchored_provider_family \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_resident_build_retirement_incident \
    ordinary_and_direct_process_bif_report_injected_term_build_retirement_after_terminals \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_list_to_tuple_oracle
require_and_run_exact_test \
    selected_direct_port_build_retirement_incident \
    direct_port_reports_injected_term_build_retirement_after_success_and_arm_failure \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_port_build_retirement_oracle
require_and_run_exact_test \
    selected_internal_self_gc_oracle \
    selected_self_gc_rejects_bad_modes_and_collects_before_continuations \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_self_gc_oracle
require_and_run_exact_test \
    selected_yield_oracle \
    selected_yield_returns_true_and_reschedules_before_both_continuations \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_yield_oracle
require_and_run_exact_test \
    selected_yielding_error_info_oracle \
    selected_binary_longest_common_suffix_uses_stdlib_error_info_module \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_yielding_error_info_oracle
require_and_run_exact_test \
    selected_receive_candidate_source_stability \
    selected_receive_removal_ignores_an_overwritten_match_register \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_receive_candidate_source_stability
require_and_run_exact_test \
    selected_direct_process_bif_continuation \
    direct_process_bif_non_tail_and_tail_continuations_resume_once \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_direct_process_bif_parked_gc \
    direct_process_bif_continuation_survives_requested_major_gc_while_parked \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_direct_process_bif_recovering_seat \
    direct_process_bif_trap_seat_returns_every_refused_future_intact \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_direct_process_bif_terminal_latches \
    direct_process_bif_holder_correlates_raised_failed_and_unattempted_latches \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_direct_process_bif_interrupted_closed \
    trapped_abnormal_exit_closes_one_parked_direct_process_bif_continuation \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_direct_process_bif_requester_death \
    fatal_exit_retires_one_parked_direct_process_bif_continuation \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_counters_fixed_ok \
    fixed_ok_classifier_and_private_mutation_commit_are_exact \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_new_retry \
    rootless_new_retries_without_body_cost_or_allocation_replay \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_badoption_retry \
    badoption_exception_retries_without_body_or_cost_replay \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_snapshot_retry \
    get_and_info_snapshots_retry_without_body_or_cost_replay \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_local_otp \
    all_six_counters_mfas_match_pinned_otp_locally \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_error_otp \
    every_counters_error_frame_matches_pinned_otp \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_etf_recipe \
    selected_etf_recipe_recovers_only_while_exact_allocation_is_live \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_cross_owner_gc \
    magic_ref_crosses_owner_and_survives_major_gc_before_exact_mutation \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    selected_counters_terminal_teardown \
    scheduler_teardown_retires_parked_rootless_magic_ref_once \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_counters_magic_ref_oracle
require_and_run_exact_test \
    default_etf_complete_family_calls \
    complete_etf_family_call_shapes_resolve_to_production_bifs \
    cargo test -p dreamvm-sched --no-default-features \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    default_etf_complete_family_otp \
    complete_etf_family_matches_pinned_otp \
    cargo test -p dreamvm-sched --no-default-features \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    default_etf_expired_magic_ref \
    expired_magic_refs_fall_back_to_ordinary_references \
    cargo test -p dreamvm-sched --no-default-features \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    default_etf_options_otp \
    etf_options_match_pinned_otp_exactly \
    cargo test -p dreamvm-sched --no-default-features \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    default_etf_error_otp \
    etf_normalized_errors_match_pinned_otp_exactly \
    cargo test -p dreamvm-sched --no-default-features \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    default_list_dir_warning_calls \
    real_beam_call_shapes_use_the_production_list_dir_bif \
    cargo test -p dreamvm-sched --no-default-features \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    default_list_dir_warning_modes \
    warning_ignore_and_error_modes_match_pinned_otp_exactly \
    cargo test -p dreamvm-sched --no-default-features \
    --test prim_file_list_dir_warning_oracle
cargo test -p dreamvm-sched --no-default-features \
    --test dreamvm_native_get_state_mailbox_oracle
cargo test -p dreamvm-sched --no-default-features \
    --test selected_send_destination_oracle
require_and_run_exact_test \
    default_crypto_streaming_private_nifs \
    public_crypto_streaming_wrappers_reach_private_nifs_and_match_pinned_otp \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features beam \
    --test crypto_streaming_diff
require_and_run_exact_test \
    default_crypto_streaming_fixed_overlength \
    fixed_overlength_is_refused_without_returning_otp_uninitialized_tail \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features beam \
    --test crypto_streaming_diff
require_and_run_exact_test \
    default_native_get_state_inspect_consumer \
    dreamvm_native_get_state_returns_the_rendered_state \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features beam \
    --test typed_gen_server_roundtrip
require_and_run_exact_test \
    default_native_get_state_opaque_consumer \
    dreamvm_native_get_state_keeps_non_inspectable_host_state_opaque \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features beam \
    --test typed_gen_server_roundtrip
require_and_run_exact_test \
    default_native_get_state_timeout_consumer \
    dreamvm_native_get_state_softens_timeout_to_busy \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features beam \
    --test typed_gen_server_roundtrip
require_and_run_exact_test \
    default_native_get_state_dead_consumer \
    dreamvm_native_get_state_returns_undefined_for_a_dead_process \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features beam \
    --test typed_gen_server_roundtrip
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_yielding_continuation_source_guard
require_and_run_exact_test \
    selected_etf_complete_family_calls \
    complete_etf_family_call_shapes_resolve_to_production_bifs \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_complete_family_otp \
    complete_etf_family_matches_pinned_otp \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_expired_magic_ref \
    expired_magic_refs_fall_back_to_ordinary_references \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_options_otp \
    etf_options_match_pinned_otp_exactly \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_error_otp \
    etf_normalized_errors_match_pinned_otp_exactly \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_cross_owner_magic_ref \
    selected_etf_preserves_live_magic_ref_across_physical_owners \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_large_interleaving \
    selected_large_encode_and_decode_interleave_across_yields \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_etf_live_holder_gc \
    selected_large_encode_and_decode_survive_major_gc \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
require_and_run_exact_test \
    selected_list_dir_warning_calls \
    real_beam_call_shapes_use_the_production_list_dir_bif \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_modes \
    warning_ignore_and_error_modes_match_pinned_otp_exactly \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_current_authority \
    delayed_completion_uses_current_logger_and_group_leader_in_warning_order \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_retry \
    one_shot_prepublication_refusal_retries_without_syscall_or_warning_replay \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_retry_progress \
    one_refused_caller_does_not_starve_an_unrelated_ready_trap \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_missing_logger \
    absent_and_dying_loggers_drop_warnings_without_losing_the_return \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_caller_retirement \
    caller_cancellation_retires_the_trap_without_late_warning_or_return \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
require_and_run_exact_test \
    selected_list_dir_warning_registration \
    prim_file_list_dir_has_one_lexical_process_registration \
    cargo test -p dreamvm-bif-file --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_list_dir_registration
require_and_run_exact_test \
    selected_list_dir_warning_no_raw_send \
    selected_list_dir_trap_has_no_raw_resume_send_channel \
    cargo test -p dreamvm-bif-file --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_trap_source_guard
require_and_run_exact_test \
    selected_list_dir_warning_terminal \
    list_dir_warning_and_return_share_one_retryable_prepublication_terminal \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_trap_resume_terminal_source_guard
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test dreamvm_native_get_state_mailbox_oracle
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_send_destination_oracle
cargo test -p dreamvm-bif-crypto --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_streaming_source_guard
require_and_run_exact_test \
    selected_crypto_streaming_private_nif_inventory \
    selected_crypto_streaming_nifs_are_private_intercepts \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
require_and_run_exact_test \
    selected_crypto_streaming_error_terminal \
    selected_private_hash_nifs_materialize_all_exact_raw_error_families \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_crypto_hash_nif_error_terminal
require_and_run_exact_test \
    selected_crypto_streaming_error_retry \
    selected_fixed_overlength_error_retries_prepublication_without_replay \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_crypto_hash_nif_error_terminal
require_and_run_exact_test \
    selected_send_busy_port_nosuspend \
    table::tests::selected_command_policy_samples_busy_once_and_preserves_nosuspend \
    cargo test -p dreamvm-port --no-default-features \
    --features term-heap-kernel-migration \
    --lib
cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_mailbox_await_source_guard
require_and_run_exact_test \
    selected_native_get_state_owner_exit_cleanup \
    table::selected_tests::selected_owner_exit_cancels_mailbox_await_timer_and_unpublished_remote_pair \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --lib
require_and_run_exact_test \
    selected_send_pid_reserved_alias_invisible \
    alias_registry::tests::selected_process_alias_is_invisible_until_allocation_free_commit \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --lib
require_and_run_exact_test \
    selected_send_no_delivery_suppresses_seq \
    process::migration_tests::no_delivery_send_detach_neither_advances_nor_emits_seq_trace \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --lib
require_and_run_exact_test \
    selected_send_dropped_alias_advances_seq \
    process::migration_tests::receiver_dropped_alias_effect_still_advances_and_emits_seq_trace \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --lib
require_and_run_exact_test \
    selected_send_detach_rejection_preserves_token \
    process::migration_tests::rejected_resident_message_detach_preserves_seq_trace_token_and_counters \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --lib
require_and_run_exact_test \
    selected_send_invalid_target_is_inventoried \
    process::migration_tests::invalid_send_target_detaches_as_one_named_authored_source \
    cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --lib
cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_send_trace_source_guard
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_send_opcode_cutover_source_guard
cargo test -p dreamvm-interp --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_mailbox_authority_source_guard
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_mailbox_await_terminal_source_guard
require_and_run_exact_test \
    selected_native_get_state_inspect_consumer \
    dreamvm_native_get_state_returns_the_rendered_state \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_dreamvm_native_get_state_consumer
require_and_run_exact_test \
    selected_native_get_state_opaque_consumer \
    dreamvm_native_get_state_keeps_non_inspectable_host_state_opaque \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_dreamvm_native_get_state_consumer
require_and_run_exact_test \
    selected_native_get_state_timeout_consumer \
    dreamvm_native_get_state_softens_timeout_to_busy \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_dreamvm_native_get_state_consumer
require_and_run_exact_test \
    selected_native_get_state_dead_consumer \
    dreamvm_native_get_state_returns_undefined_for_a_dead_process \
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_dreamvm_native_get_state_consumer
require_and_run_exact_test \
    selected_list_dir_warning_attribution \
    yielding_continuation_resume_has_one_unwind_safe_process_attribution \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_trap_resume_terminal_source_guard
require_and_run_exact_test \
    selected_owner_local_self_send \
    owner_local_self_send_round_trips_without_installing_ingress \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_arrival_cross_scheduler_wake \
    bare_receive_process_wakes_on_cross_scheduler_send \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test cross_sched_bare_receive_wakeup
require_and_run_exact_test \
    selected_arrival_shutdown_retirement \
    selected_close_and_shutdown_retire_posted_and_claimed_arrivals \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test cross_sched_bare_receive_wakeup
require_and_run_exact_test \
    selected_arrival_taskless_pending_limit \
    selected_taskless_pending_limit_counts_owner_local_claim \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test cross_sched_bare_receive_wakeup
require_and_run_exact_test \
    selected_name_export_oracle \
    selected_whereis_and_function_exported_match_current_otp_authority \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_name_export_oracle
require_and_run_exact_test \
    selected_process_dictionary_oracle \
    selected_process_dictionary_matches_exact_otp_semantics \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_dictionary_oracle
require_and_run_exact_test \
    selected_persistent_term_hybrid_detach \
    selected_persistent_term_detaches_one_hybrid_cohort_across_major_gc \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_persistent_term_hybrid_detach
require_and_run_exact_test \
    selected_trace_pattern_source_detach \
    trace_pattern_source_survives_major_gc_before_publication \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_order \
    trace_delivered_orders_current_call_and_send_producers_before_marker \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_targets \
    trace_delivered_accepts_all_live_and_invalid_targets \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_former_pid \
    trace_delivered_accepts_a_former_local_target \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_total_fanout \
    trace_delivered_fans_out_to_total_schedulers_and_retries_without_reminting \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_single_scheduler \
    trace_delivered_single_scheduler_uses_the_same_physical_barrier \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_association \
    trace_delivered_concurrent_requests_preserve_target_reference_association \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_caller_retirement \
    trace_delivered_retires_after_caller_exit \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_trace_delivered_participant_retirement \
    trace_delivered_retires_when_a_physical_participant_is_lost \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
require_and_run_exact_test \
    selected_stock_error_handler_retry \
    stock_error_handler_retry_applies_the_newly_current_target \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply2_loaded_target_handler \
    apply_2_loaded_missing_export_uses_current_target_handler_in_both_positions \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply2_custom_handler \
    apply_2_loaded_missing_export_prefers_the_custom_process_handler \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply2_stateless_settlement \
    apply_2_external_stateless_bif_resumes_its_continuation \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply3_stateless_call_settlement \
    apply_3_external_stateless_bif_resumes_its_non_tail_continuation \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply3_stateless_tail_settlement \
    apply_3_external_stateless_bif_resumes_its_tail_continuation \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply3_nested_callable_purge_replay \
    nested_apply_3_callable_purge_restores_all_outer_inputs \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_apply2_custom_missing_tail \
    apply_2_tail_custom_missing_is_exact_undef_without_helper_frame \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
require_and_run_exact_test \
    selected_process_flag_call_ext \
    selected_process_flag_matches_supported_otp_surface \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_flag_oracle

require_and_run_exact_test \
    selected_process_flag_exception_resume_pressure \
    selected_process_flag_caught_exceptions_resume_past_large_frame_pressure \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_flag_oracle
require_and_run_exact_test \
    selected_process_flag_bif2_operands \
    selected_process_flag_bif2_preserves_arbitrary_operands_and_guard_failure \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_flag_oracle
require_and_run_exact_test \
    selected_process_flag_bif2_post_holder_owner_replacement \
    selected_process_flag_bif2_survives_post_holder_owner_replacement \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_flag_oracle
require_and_run_exact_test \
    selected_inline_process_bif_holder_owner_guard \
    inline_process_bif_holder_is_generation_and_live_owner_qualified \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test resident_stateless_bif_source_guard
require_and_run_exact_test \
    selected_process_flag_bif2_literal_admission_guard \
    process_flag_bif2_retries_only_prepublication_literal_admission \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test resident_stateless_bif_source_guard
require_and_run_exact_test \
    selected_process_flag_bif2_no_fail \
    selected_process_flag_bif2_no_fail_owns_exact_badarg_frame \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_flag_oracle
require_and_run_exact_test \
    selected_process_flag_heap_policy_consumers \
    selected_process_flag_heap_policies_reach_minor_and_full_gc \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
require_and_run_exact_test \
    selected_process_flag_binary_heap_policy_consumers \
    selected_process_flag_binary_heap_policies_reach_gc_and_limit_consumers \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
require_and_run_exact_test \
    selected_process_flag_on_heap_mailbox_limit_consumer \
    max_heap_size_on_heap_mailbox_flood_is_killed \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
require_and_run_exact_test \
    selected_process_flag_off_heap_mailbox_limit_consumer \
    max_heap_size_off_heap_mailbox_flood_survives \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
require_and_run_exact_test \
    selected_process_flag_off_heap_mailbox_semantic_reservation \
    selected_off_heap_mailbox_semantic_reservation_ignores_physical_storage \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
require_and_run_exact_test \
    selected_process_flag_off_heap_mailbox_shared_binary \
    selected_off_heap_mailbox_shared_binary_is_excluded_from_max_heap \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
require_and_run_exact_test \
    selected_process_flag_trap_exit_consumer \
    selected_process_flag_trap_exit_converts_linked_abnormal_exit \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test signal_propagation_oracle
require_and_run_exact_test \
    selected_process_flag_priority_consumer \
    selected_process_flag_priority_controls_the_next_requeue \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_yield_oracle
require_and_run_exact_test \
    selected_process_flag_monitor_nodes_consumer \
    selected_monitor_nodes_duplicate_registration_fans_out_once \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test kernel_nodes_delivery
require_and_run_exact_test \
    selected_process_flag_save_calls_consumer \
    selected_save_calls_records_real_external_calls_in_process_info \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_process_flag_sensitive_consumer \
    sensitive_list_scrubs_messages_queue_length_and_dictionary_only_together \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_info_transport_oracle
require_and_run_exact_test \
    selected_process_flag_async_dist_consumer \
    async_dist_sender_is_not_suspended_by_busy_dist_port \
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test busy_dist_port_suspend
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

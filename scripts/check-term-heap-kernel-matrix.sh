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

# Default controls stay narrow because their full suites belong to ordinary
# workspace nextest rather than this selected-composition matrix. Capture the
# one Cargo invocation so a stale exact name cannot silently run zero tests.
require_and_run_exact_test() {
    local name="$1"
    local test_name="$2"
    shift 2

    local log="${scratch}/${name}.log"
    "$@" "$test_name" -- --exact 2>&1 | tee "$log"
    grep -Eq 'test result: ok\. 1 passed;|1 test run: 1 passed' "$log" || \
        fail "${name} did not run exactly one passing test: ${test_name}"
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
# These feature-gated integration guards are invisible to ordinary workspace
# nextest. Run each selected target once instead of retaining nominal guards
# that no required validation path executes.
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_portable_hash_source_guard
cargo test -p dreamvm-interp --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_legacy_exception_hook_source_guard
cargo test -p dreamvm-distribution --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_inbound_message_source_guard
cargo test -p dreamvm-distribution --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_inbound_exit_source_guard
cargo test -p dreamvm-distribution --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_inbound_raw_decode_cutover_source_guard
cargo test -p dreamvm-etf --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_decode_recipe_source_guard
cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_rust_panic_message_source_guard
cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_load_nif_source_guard
cargo test -p dreamvm-bif-zstd --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_zstd_source_guard
# Exercise the real scheduler boundaries that exist only in the selected term
# composition. The crate-level feature gate on the map-update oracle otherwise
# makes an ordinary workspace test invocation report a misleading zero tests.
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_map_update_gc_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_get_map_elements_oracle
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_bif_provider_inventory
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_binary_part_source_guard
    cargo test -p dreamvm-bif-traits --no-default-features \
    --features term-heap-kernel-migration \
    --lib
    cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_legacy_process_provider_source_guard
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_is_list_source_guard
cargo test -p dreamvm-bif-erlang --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_is_record_source_guard
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_node_one_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_get_map_elements_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_list_to_tuple_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_port_build_retirement_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_self_gc_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_yield_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_yielding_error_info_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_receive_candidate_source_stability
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_info_transport_oracle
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
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test counters_magic_ref_etf_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test prim_file_list_dir_warning_oracle
    cargo test -p dreamvm-bif-file --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_list_dir_registration
    cargo test -p dreamvm-bif-file --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_trap_source_guard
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
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_crypto_hash_nif_error_terminal
    cargo test -p dreamvm-port --no-default-features \
    --features term-heap-kernel-migration \
    --lib
cargo test -p dreamvm-process --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_mailbox_await_source_guard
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
    cargo test -p dreamvm-host-runtime --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_dreamvm_native_get_state_consumer
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_call_trace_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test cross_sched_bare_receive_wakeup
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_name_export_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_dictionary_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_persistent_term_hybrid_detach
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_call_trace_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test autoload_code_path
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_flag_oracle

    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test selected_process_flag_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test resident_stateless_bif_source_guard
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration,test-observability \
    --test process_model_flags
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test signal_propagation_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test kernel_nodes_delivery
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test selected_process_info_transport_oracle
    cargo test -p dreamvm-sched --no-default-features \
    --features term-heap-kernel-migration \
    --test busy_dist_port_suspend
cargo test -p dreamvm-gc --no-default-features \
    --features term-heap-kernel-migration --lib execution_word_proof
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

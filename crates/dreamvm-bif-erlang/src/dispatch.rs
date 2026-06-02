//! BIF registry and runtime dispatch table.
//!
//! [`BIF_REGISTRY`] is the static array of the registered `erlang:*` BIFs
//! (the `total_len_includes_both_static_and_ext` test pins its length against
//! `BIF_REGISTRY.len()`, the source of truth). [`BifTable`] is
//! built once at VM startup by walking the registry and indexing the entries
//! by MFA (`(module, function, arity)`). The resulting [`BifRef`] is an index
//! into [`BIF_REGISTRY`]; it is stable within a VM instance but re-resolved
//! on restart.
//!
//! At v0.2, the BIF bodies are written via `#[bif]` (ADR 0003). The macro
//! generates `<name>_inner(arg1, ...) -> Result<Term, Exception>` (the raw
//! body), `<name>_cost(&arg1, ...) -> u32` (the cost function), and
//! `<name>_bif<P, Proc>(process, args) -> Term` (the generic per-pool
//! wrapper). The registry stores the `_inner` functions via per-entry shims
//! (`BifFn = fn(&[Term]) -> Result<Term, Exception>`); the generic wrappers
//! are available for direct call by callers that have a concrete `Proc` type.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::arith::{
    ARITH_COST, bif_abs_inner, bif_add_inner, bif_ceil_inner, bif_div_inner, bif_float_inner,
    bif_floor_inner, bif_mul_inner, bif_neg_inner, bif_rem_inner, bif_round_inner, bif_sub_inner,
    bif_trunc_inner, bif_unary_plus_inner,
};
use crate::binary_mod::{
    BINARY_COST, bif_binary_at_2_inner, bif_binary_bin_to_list_1_inner,
    bif_binary_compile_pattern_1_inner, bif_binary_copy_1_inner, bif_binary_copy_2_inner,
    bif_binary_first_1_inner, bif_binary_last_1_inner, bif_binary_longest_common_prefix_1_inner,
    bif_binary_match_2_inner, bif_binary_match_3_inner, bif_binary_matches_2_inner,
    bif_binary_matches_3_inner, bif_binary_part_mod_2_inner, bif_binary_part_mod_3_inner,
    bif_binary_split_2_inner, bif_binary_split_3_inner,
};
use crate::bitwise::{
    BITWISE_COST, bif_band_inner, bif_bnot_inner, bif_bor_inner, bif_bsl_inner, bif_bsr_inner,
    bif_bxor_inner,
};
use crate::cmp::{
    CMP_COST, bif_eq_inner, bif_exact_eq_inner, bif_exact_ne_inner, bif_gt_inner, bif_gte_inner,
    bif_lt_inner, bif_lte_inner, bif_ne_inner,
};
use crate::counters::{
    COUNTERS_COST, bif_counters_add_inner, bif_counters_get_inner, bif_counters_info_inner,
    bif_counters_new_inner, bif_counters_put_inner, bif_counters_sub_inner,
};
use crate::exc::{
    EXC_COST, bif_error_2_inner, bif_error_3_inner, bif_error_inner, bif_exit_inner,
    bif_throw_inner,
};
use crate::io_format::{
    IO_FORMAT_COST, bif_io_format_1_inner, bif_io_format_2_inner, bif_io_format_3_inner,
    bif_io_fwrite_1_inner, bif_io_fwrite_2_inner, bif_io_fwrite_3_inner, bif_prim_tty_isatty_inner,
};
use crate::math_mod::{
    MATH_COST, bif_math_acos_1_inner, bif_math_acosh_1_inner, bif_math_asin_1_inner,
    bif_math_asinh_1_inner, bif_math_atan_1_inner, bif_math_atan2_2_inner, bif_math_atanh_1_inner,
    bif_math_ceil_1_inner, bif_math_cos_1_inner, bif_math_cosh_1_inner, bif_math_erf_1_inner,
    bif_math_erfc_1_inner, bif_math_exp_1_inner, bif_math_floor_1_inner, bif_math_fmod_2_inner,
    bif_math_log_1_inner, bif_math_log2_1_inner, bif_math_log10_1_inner, bif_math_pow_2_inner,
    bif_math_sin_1_inner, bif_math_sinh_1_inner, bif_math_sqrt_1_inner, bif_math_tan_1_inner,
    bif_math_tanh_1_inner,
};
use crate::phash2::{PHASH2_COST, bif_phash2_1_inner, bif_phash2_2_inner};
use crate::rand_mod::{
    RAND_COST, bif_rand_seed_1_inner, bif_rand_seed_2_inner, bif_rand_uniform_0_inner,
    bif_rand_uniform_1_inner,
};
use crate::re::{
    RE_COST, bif_re_compile_1_inner, bif_re_compile_2_inner, bif_re_import_1_inner,
    bif_re_inspect_2_inner, bif_re_run_2_inner, bif_re_run_3_inner,
};
use crate::stdlib::{
    STDLIB_COST, bif_and_inner, bif_append_op_inner, bif_atom_to_binary_1_inner,
    bif_atom_to_binary_2_inner, bif_atom_to_list_inner, bif_binary_part_2_inner,
    bif_binary_part_3_inner, bif_binary_to_atom_1_inner, bif_binary_to_atom_2_inner,
    bif_binary_to_existing_atom_1_inner, bif_binary_to_existing_atom_2_inner,
    bif_binary_to_integer_1_inner, bif_binary_to_integer_2_inner, bif_binary_to_list_inner,
    bif_bit_size_inner, bif_byte_size_inner, bif_convert_time_unit_3_inner, bif_display_inner,
    bif_dt_append_vm_tag_data_1_inner, bif_dt_get_tag_0_inner, bif_dt_get_tag_data_0_inner,
    bif_dt_prepend_vm_tag_data_1_inner, bif_dt_put_tag_1_inner, bif_dt_restore_tag_1_inner,
    bif_dt_spread_tag_1_inner, bif_element_inner, bif_erlang_pre_loaded_0_inner,
    bif_erts_internal_list_to_integer_inner, bif_float_to_binary_1_inner,
    bif_float_to_binary_2_inner, bif_float_to_list_1_inner, bif_float_to_list_2_inner,
    bif_fun_info_2_inner, bif_fun_info_mfa_1_inner, bif_get_1_inner,
    bif_has_prepared_code_on_load_inner, bif_hd_inner, bif_integer_to_binary_1_inner,
    bif_integer_to_binary_2_inner, bif_integer_to_list_inner, bif_iolist_size_inner,
    bif_iolist_to_binary_inner, bif_is_map_key_inner, bif_length_inner, bif_list_to_atom_inner,
    bif_list_to_binary_inner, bif_list_to_float_1_inner, bif_list_to_tuple_inner,
    bif_make_fun_3_inner, bif_make_ref_0_inner, bif_map_get_inner, bif_map_size_inner,
    bif_max_inner, bif_min_inner, bif_monotonic_time_0_inner, bif_monotonic_time_1_inner,
    bif_nif_error_1_inner, bif_nif_error_2_inner, bif_node_0_inner, bif_node_1_inner,
    bif_nodes_0_inner, bif_nodes_1_inner, bif_nodes_2_inner, bif_not_inner, bif_or_inner,
    bif_os_getenv_1_inner, bif_os_getenv_2_inner, bif_os_perf_counter_0_inner,
    bif_os_perf_counter_1_inner, bif_os_system_time_0_inner, bif_os_system_time_1_inner,
    bif_prepare_loading_inner, bif_put_2_inner, bif_raise_3_inner, bif_raise_inner, bif_size_inner,
    bif_subtract_op_inner, bif_system_flag_2_inner, bif_system_time_0_inner,
    bif_system_time_1_inner, bif_time_offset_0_inner, bif_time_offset_1_inner, bif_tl_inner,
    bif_tuple_size_inner, bif_tuple_to_list_inner, bif_unique_integer_0_inner,
    bif_unique_integer_1_inner, bif_xor_inner, bif_yield_0_inner,
};
use crate::telemetry::{
    TELEMETRY_COST, bif_telemetry_attach_4_inner, bif_telemetry_attach_many_4_inner,
    bif_telemetry_detach_1_inner, bif_telemetry_execute_2_inner, bif_telemetry_execute_3_inner,
    bif_telemetry_list_handlers_1_inner,
};
use crate::term_to_binary::{
    TERM_TO_BINARY_COST, bif_binary_to_term_1_inner, bif_binary_to_term_2_inner,
    bif_term_to_binary_1_inner, bif_term_to_binary_2_inner,
};
use crate::type_tests::{
    TYPE_TEST_COST, bif_is_atom_inner, bif_is_binary_inner, bif_is_bitstring_inner,
    bif_is_boolean_inner, bif_is_float_inner, bif_is_function_2_inner, bif_is_function_inner,
    bif_is_integer_inner, bif_is_list_inner, bif_is_map_inner, bif_is_number_inner,
    bif_is_pid_inner, bif_is_port_inner, bif_is_reference_inner, bif_is_tuple_inner,
};
use crate::unicode::{
    UNICODE_COST, bif_characters_to_binary_1_inner, bif_characters_to_binary_2_inner,
    bif_characters_to_binary_3_inner, bif_characters_to_list_1_inner,
    bif_characters_to_list_2_inner,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.2 BIF function pointer type.
///
/// Wraps the `_inner` function generated by `#[bif]` in a `&[Term]`
/// -> `Result<Term, Exception>` shim. Reduction cost is carried separately
/// in [`BifEntry::cost`] and applied by the dispatch loop.
///
/// The interner parameter from v0.1 is gone: all BIF bodies that need atom-
/// valued exception reasons use `Exception::badarith_no_interner()` and
/// siblings, which cache the atom via `OnceLock`.
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Per-arity shims
//
// Each shim extracts args from `&[Term]` and calls the corresponding `_inner`
// function. Debug-asserts guard arg count; the interpreter always passes the
// right arity since the BIF was registered at the correct arity.
// ---------------------------------------------------------------------------

fn shim_add(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_add_inner(args[0].clone(), args[1].clone())
}

fn shim_sub(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_sub_inner(args[0].clone(), args[1].clone())
}

fn shim_neg(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_neg_inner(args[0].clone())
}

fn shim_unary_plus(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_unary_plus_inner(args[0].clone())
}

fn shim_mul(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_mul_inner(args[0].clone(), args[1].clone())
}

fn shim_div(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_div_inner(args[0].clone(), args[1].clone())
}

fn shim_rem(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_rem_inner(args[0].clone(), args[1].clone())
}

fn shim_band(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_band_inner(args[0].clone(), args[1].clone())
}

fn shim_bor(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_bor_inner(args[0].clone(), args[1].clone())
}

fn shim_bxor(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_bxor_inner(args[0].clone(), args[1].clone())
}

fn shim_bnot(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_bnot_inner(args[0].clone())
}

fn shim_trunc(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_trunc_inner(args[0].clone())
}

fn shim_round(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_round_inner(args[0].clone())
}

fn shim_abs(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_abs_inner(args[0].clone())
}

fn shim_ceil(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_ceil_inner(args[0].clone())
}

fn shim_floor(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_floor_inner(args[0].clone())
}

fn shim_float(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_float_inner(args[0].clone())
}

fn shim_bsl(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_bsl_inner(args[0].clone(), args[1].clone())
}

fn shim_bsr(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_bsr_inner(args[0].clone(), args[1].clone())
}

fn shim_eq(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_eq_inner(args[0].clone(), args[1].clone())
}

fn shim_exact_eq(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_exact_eq_inner(args[0].clone(), args[1].clone())
}

fn shim_lt(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_lt_inner(args[0].clone(), args[1].clone())
}

fn shim_gt(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_gt_inner(args[0].clone(), args[1].clone())
}

fn shim_lte(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_lte_inner(args[0].clone(), args[1].clone())
}

fn shim_gte(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_gte_inner(args[0].clone(), args[1].clone())
}

fn shim_ne(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_ne_inner(args[0].clone(), args[1].clone())
}

fn shim_exact_ne(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_exact_ne_inner(args[0].clone(), args[1].clone())
}

fn shim_is_integer(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_integer_inner(args[0].clone())
}

fn shim_is_atom(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_atom_inner(args[0].clone())
}

fn shim_is_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_list_inner(args[0].clone())
}

fn shim_is_tuple(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_tuple_inner(args[0].clone())
}

fn shim_is_binary(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_binary_inner(args[0].clone())
}

fn shim_is_bitstring(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_bitstring_inner(args[0].clone())
}

fn shim_is_pid(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_pid_inner(args[0].clone())
}

fn shim_is_reference(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_reference_inner(args[0].clone())
}

fn shim_is_port(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_port_inner(args[0].clone())
}

fn shim_is_function(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_function_inner(args[0].clone())
}

fn shim_is_function_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_is_function_2_inner(args[0].clone(), args[1].clone())
}

fn shim_is_map(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_map_inner(args[0].clone())
}

fn shim_is_number(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_number_inner(args[0].clone())
}

fn shim_is_float(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_float_inner(args[0].clone())
}

fn shim_is_boolean(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_is_boolean_inner(args[0].clone())
}

fn shim_error(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_inner(args[0].clone())
}

fn shim_error_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_2_inner(args[0].clone(), args[1].clone())
}

fn shim_error_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_error_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_throw(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_throw_inner(args[0].clone())
}

fn shim_exit(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_exit_inner(args[0].clone())
}

// --- stdlib BIFs ---

fn shim_hd(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_hd_inner(args[0].clone())
}

fn shim_tl(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_tl_inner(args[0].clone())
}

fn shim_length(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_length_inner(args[0].clone())
}

fn shim_map_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_map_size_inner(args[0].clone())
}

fn shim_element(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_element_inner(args[0].clone(), args[1].clone())
}

fn shim_tuple_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_tuple_size_inner(args[0].clone())
}

fn shim_map_get(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_map_get_inner(args[0].clone(), args[1].clone())
}

fn shim_is_map_key(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_is_map_key_inner(args[0].clone(), args[1].clone())
}

fn shim_max(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_max_inner(args[0].clone(), args[1].clone())
}

fn shim_min(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_min_inner(args[0].clone(), args[1].clone())
}

fn shim_and(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_and_inner(args[0].clone(), args[1].clone())
}

fn shim_or(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_or_inner(args[0].clone(), args[1].clone())
}

fn shim_not(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_not_inner(args[0].clone())
}

fn shim_xor(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_xor_inner(args[0].clone(), args[1].clone())
}

fn shim_raise(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_raise_inner(args[0].clone(), args[1].clone())
}

fn shim_raise_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_raise_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_node_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_node_1_inner(args[0].clone())
}

fn shim_node_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_node_0_inner()
}

fn shim_nodes_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_nodes_0_inner()
}

fn shim_nodes_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_nodes_1_inner(args[0].clone())
}

fn shim_nodes_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_nodes_2_inner(args[0].clone(), args[1].clone())
}

fn shim_yield_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_yield_0_inner()
}

fn shim_system_flag_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_system_flag_2_inner(args[0].clone(), args[1].clone())
}

fn shim_make_ref_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_make_ref_0_inner()
}

fn shim_get_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_get_1_inner(args[0].clone())
}

fn shim_put_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_put_2_inner(args[0].clone(), args[1].clone())
}

fn shim_make_fun_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_make_fun_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_fun_info_mfa_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_fun_info_mfa_1_inner(args[0].clone())
}

fn shim_fun_info_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_fun_info_2_inner(args[0].clone(), args[1].clone())
}

fn shim_monotonic_time_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_monotonic_time_0_inner()
}

fn shim_monotonic_time_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_monotonic_time_1_inner(args[0].clone())
}

// --- time + unique_integer BIFs needed by Phoenix LiveView mount (B4) ---
// System.system_time/1 and System.unique_integer/1 route here. See
// `crate::stdlib` time-BIF section.

fn shim_system_time_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_system_time_0_inner()
}

fn shim_system_time_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_system_time_1_inner(args[0].clone())
}

fn shim_os_system_time_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_os_system_time_0_inner()
}

fn shim_os_system_time_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_os_system_time_1_inner(args[0].clone())
}

fn shim_os_perf_counter_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_os_perf_counter_0_inner()
}

fn shim_os_perf_counter_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_os_perf_counter_1_inner(args[0].clone())
}

fn shim_erlang_pre_loaded_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_erlang_pre_loaded_0_inner()
}

fn shim_os_getenv_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_os_getenv_1_inner(args[0].clone())
}

fn shim_os_getenv_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_os_getenv_2_inner(args[0].clone(), args[1].clone())
}

fn shim_time_offset_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_time_offset_0_inner()
}

fn shim_time_offset_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_time_offset_1_inner(args[0].clone())
}

fn shim_convert_time_unit_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_convert_time_unit_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_unique_integer_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let _ = args;
    bif_unique_integer_0_inner()
}

fn shim_unique_integer_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_unique_integer_1_inner(args[0].clone())
}

// --- counters:* BIFs needed by Phoenix LiveView HEEx engine (B4) ---
// counters:new/2, get/2, add/3, sub/3, put/3, info/1. See `crate::counters`.

fn shim_counters_new(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_counters_new_inner(args[0].clone(), args[1].clone())
}

fn shim_counters_get(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_counters_get_inner(args[0].clone(), args[1].clone())
}

fn shim_counters_add(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_counters_add_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_counters_sub(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_counters_sub_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_counters_put(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_counters_put_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_counters_info(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_counters_info_inner(args[0].clone())
}

// --- list operators surfaced as call_ext targets by OTP stdlib (G1d) ---
// supervisor / proc_lib emit `call_ext erlang:++/2` rather than the bif2
// shape for list concat. erlang:--/2 is added for symmetry.

fn shim_append_op(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_append_op_inner(args[0].clone(), args[1].clone())
}

fn shim_subtract_op(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_subtract_op_inner(args[0].clone(), args[1].clone())
}

// logger:* and error_logger:* moved to the real `dreamvm-logging` backend in
// v0.5 B3. The v0.4 no-op stubs (allow/2 -> false, macro_log/* -> ok,
// error_logger:get_format_depth/0 -> unlimited) that lived here are gone; the
// `dreamvm-logging` registry now owns those MFAs and is aggregated into the
// merged BIF table by `dreamvm::build_bif_table`.

// --- io:format / io:fwrite (B.7) ------------------------------------------
// Phoenix logging, OTP crash reports, and ordinary debugging route through
// these. The `_inner` bodies format the term and write to stdout/stderr,
// returning `ok`. See `crate::io_format`.

fn shim_io_format_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_io_format_1_inner(args[0].clone())
}

fn shim_io_format_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_io_format_2_inner(args[0].clone(), args[1].clone())
}

fn shim_io_format_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_io_format_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_io_fwrite_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_io_fwrite_1_inner(args[0].clone())
}

fn shim_io_fwrite_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_io_fwrite_2_inner(args[0].clone(), args[1].clone())
}

fn shim_io_fwrite_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_io_fwrite_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_prim_tty_isatty(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_prim_tty_isatty_inner(args[0].clone())
}

fn shim_tuple_to_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_tuple_to_list_inner(args[0].clone())
}

fn shim_list_to_tuple(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_list_to_tuple_inner(args[0].clone())
}

fn shim_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_size_inner(args[0].clone())
}

fn shim_byte_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_byte_size_inner(args[0].clone())
}

fn shim_bit_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_bit_size_inner(args[0].clone())
}

// --- string / charlist / iolist conversion BIFs (v0.5 Phase 2 gap-fill) ---

fn shim_atom_to_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_atom_to_list_inner(args[0].clone())
}

fn shim_list_to_atom(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_list_to_atom_inner(args[0].clone())
}

fn shim_integer_to_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_integer_to_list_inner(args[0].clone())
}

fn shim_integer_to_binary_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_integer_to_binary_1_inner(args[0].clone())
}

fn shim_integer_to_binary_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_integer_to_binary_2_inner(args[0].clone(), args[1].clone())
}

fn shim_float_to_binary_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_float_to_binary_1_inner(args[0].clone())
}

fn shim_float_to_binary_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_float_to_binary_2_inner(args[0].clone(), args[1].clone())
}

fn shim_float_to_list_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_float_to_list_1_inner(args[0].clone())
}

fn shim_float_to_list_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_float_to_list_2_inner(args[0].clone(), args[1].clone())
}

fn shim_list_to_float_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_list_to_float_1_inner(args[0].clone())
}

fn shim_binary_to_integer_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_to_integer_1_inner(args[0].clone())
}

fn shim_binary_to_integer_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_to_integer_2_inner(args[0].clone(), args[1].clone())
}

fn shim_iolist_to_binary(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_iolist_to_binary_inner(args[0].clone())
}

fn shim_list_to_binary(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_list_to_binary_inner(args[0].clone())
}

fn shim_iolist_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_iolist_size_inner(args[0].clone())
}

fn shim_binary_to_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_to_list_inner(args[0].clone())
}

fn shim_display(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_display_inner(args[0].clone())
}

fn shim_nif_error_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_nif_error_1_inner(args[0].clone())
}

fn shim_nif_error_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_nif_error_2_inner(args[0].clone(), args[1].clone())
}

// --- code-loading pipeline (v0.5 Phase 2 gap-fill batch 4) ----------------
// Pure (parse + inspect only; no scheduler state). See `crate::stdlib` for
// body documentation and OTP citations.

fn shim_prepare_loading(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_prepare_loading_inner(args[0].clone(), args[1].clone())
}

fn shim_has_prepared_code_on_load(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_has_prepared_code_on_load_inner(args[0].clone())
}

// --- phash2 (B.6) ---------------------------------------------------------
// The canonical OTP portable hash. Maps, ETS partitioning, and user code
// depend on its exact values. See `crate::phash2`.

fn shim_phash2_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_phash2_1_inner(args[0].clone())
}

fn shim_phash2_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_phash2_2_inner(args[0].clone(), args[1].clone())
}

// --- term_to_binary / binary_to_term (B.5) --------------------------------
// The external-term-format codec. The conversion + codec live in dreamvm-etf
// (layer 5). See `crate::term_to_binary`.

fn shim_term_to_binary_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_term_to_binary_1_inner(args[0].clone())
}

fn shim_term_to_binary_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_term_to_binary_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_to_term_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_to_term_1_inner(args[0].clone())
}

fn shim_binary_to_term_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_to_term_2_inner(args[0].clone(), args[1].clone())
}

// --- erlang:binary_part/{2,3} ---------------------------------------------

fn shim_binary_part_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_part_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_part_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_binary_part_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

// --- erlang:binary_to_atom / atom_to_binary -------------------------------

fn shim_binary_to_atom_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_to_atom_1_inner(args[0].clone())
}

fn shim_binary_to_atom_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_to_atom_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_to_existing_atom_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_to_existing_atom_1_inner(args[0].clone())
}

fn shim_binary_to_existing_atom_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_to_existing_atom_2_inner(args[0].clone(), args[1].clone())
}

fn shim_atom_to_binary_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_atom_to_binary_1_inner(args[0].clone())
}

fn shim_atom_to_binary_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_atom_to_binary_2_inner(args[0].clone(), args[1].clone())
}

// --- erts_internal:list_to_integer/2 --------------------------------------

fn shim_erts_internal_list_to_integer(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_erts_internal_list_to_integer_inner(args[0].clone(), args[1].clone())
}

// --- erlang:dt_* dynamic-tracing tag BIFs (Phase 5) -----------------------

fn shim_dt_get_tag_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_dt_get_tag_0_inner()
}

fn shim_dt_get_tag_data_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_dt_get_tag_data_0_inner()
}

fn shim_dt_put_tag_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_dt_put_tag_1_inner(args[0].clone())
}

fn shim_dt_restore_tag_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_dt_restore_tag_1_inner(args[0].clone())
}

fn shim_dt_spread_tag_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_dt_spread_tag_1_inner(args[0].clone())
}

fn shim_dt_prepend_vm_tag_data_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_dt_prepend_vm_tag_data_1_inner(args[0].clone())
}

fn shim_dt_append_vm_tag_data_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_dt_append_vm_tag_data_1_inner(args[0].clone())
}

// --- binary:* (Phase 5 iter 1) --------------------------------------------

fn shim_binary_mod_split_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_split_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_split_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_binary_split_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_binary_mod_match_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_match_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_match_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_binary_match_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_binary_mod_matches_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_matches_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_matches_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_binary_matches_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_binary_mod_copy_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_copy_1_inner(args[0].clone())
}

fn shim_binary_mod_copy_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_copy_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_bin_to_list_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_bin_to_list_1_inner(args[0].clone())
}

fn shim_binary_mod_part_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_part_mod_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_part_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_binary_part_mod_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_binary_mod_first_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_first_1_inner(args[0].clone())
}

fn shim_binary_mod_last_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_last_1_inner(args[0].clone())
}

fn shim_binary_mod_at_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_binary_at_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_compile_pattern_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_compile_pattern_1_inner(args[0].clone())
}

fn shim_telemetry_attach_4(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    bif_telemetry_attach_4_inner(
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        args[3].clone(),
    )
}

fn shim_telemetry_attach_many_4(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    bif_telemetry_attach_many_4_inner(
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        args[3].clone(),
    )
}

fn shim_telemetry_detach_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_telemetry_detach_1_inner(args[0].clone())
}

fn shim_telemetry_execute_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_telemetry_execute_2_inner(args[0].clone(), args[1].clone())
}

fn shim_telemetry_execute_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_telemetry_execute_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_telemetry_list_handlers_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_telemetry_list_handlers_1_inner(args[0].clone())
}

// --- math:* shims (v0.5 Phase 5 substrate; see math_mod doc-comment).
fn shim_math_sin_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_sin_1_inner(args[0].clone())
}
fn shim_math_cos_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_cos_1_inner(args[0].clone())
}
fn shim_math_tan_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_tan_1_inner(args[0].clone())
}
fn shim_math_asin_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_asin_1_inner(args[0].clone())
}
fn shim_math_acos_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_acos_1_inner(args[0].clone())
}
fn shim_math_atan_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_atan_1_inner(args[0].clone())
}
fn shim_math_atan2_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_math_atan2_2_inner(args[0].clone(), args[1].clone())
}
fn shim_math_sinh_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_sinh_1_inner(args[0].clone())
}
fn shim_math_cosh_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_cosh_1_inner(args[0].clone())
}
fn shim_math_tanh_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_tanh_1_inner(args[0].clone())
}
fn shim_math_asinh_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_asinh_1_inner(args[0].clone())
}
fn shim_math_acosh_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_acosh_1_inner(args[0].clone())
}
fn shim_math_atanh_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_atanh_1_inner(args[0].clone())
}
fn shim_math_exp_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_exp_1_inner(args[0].clone())
}
fn shim_math_log_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_log_1_inner(args[0].clone())
}
fn shim_math_log2_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_log2_1_inner(args[0].clone())
}
fn shim_math_log10_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_log10_1_inner(args[0].clone())
}
fn shim_math_pow_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_math_pow_2_inner(args[0].clone(), args[1].clone())
}
fn shim_math_sqrt_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_sqrt_1_inner(args[0].clone())
}
fn shim_math_erf_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_erf_1_inner(args[0].clone())
}
fn shim_math_erfc_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_erfc_1_inner(args[0].clone())
}
fn shim_math_ceil_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_ceil_1_inner(args[0].clone())
}
fn shim_math_floor_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_math_floor_1_inner(args[0].clone())
}
fn shim_math_fmod_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_math_fmod_2_inner(args[0].clone(), args[1].clone())
}

fn shim_binary_mod_longest_common_prefix_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_binary_longest_common_prefix_1_inner(args[0].clone())
}

// --- re:compile / re:run / re:inspect -------------------------------------

fn shim_re_compile_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_re_compile_1_inner(args[0].clone())
}

fn shim_re_compile_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_re_compile_2_inner(args[0].clone(), args[1].clone())
}

fn shim_re_run_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_re_run_2_inner(args[0].clone(), args[1].clone())
}

fn shim_re_run_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_re_run_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_re_import_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_re_import_1_inner(args[0].clone())
}

fn shim_re_inspect_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_re_inspect_2_inner(args[0].clone(), args[1].clone())
}

// --- rand:seed / rand:uniform ---------------------------------------------
//
// Real native implementations replacing the iter-46 `dreamvm-bif-inet`
// stubs that returned `ok` (lying about the OTP `state()` shape) and the
// always-`1` placeholder. `rand.beam` cannot IR-lower (opcode 118
// bs_get_float2) so the user-module body cannot run; these are the
// permanent BIF surface until that opcode lands and the loaded body
// supersedes them.

fn shim_rand_seed_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_rand_seed_1_inner(args[0].clone())
}

fn shim_rand_seed_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_rand_seed_2_inner(args[0].clone(), args[1].clone())
}

fn shim_rand_uniform_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_rand_uniform_0_inner()
}

fn shim_rand_uniform_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_rand_uniform_1_inner(args[0].clone())
}

// --- unicode:characters_to_list -------------------------------------------

fn shim_characters_to_list_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_characters_to_list_1_inner(args[0].clone())
}

fn shim_characters_to_list_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_characters_to_list_2_inner(args[0].clone(), args[1].clone())
}

fn shim_characters_to_binary_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_characters_to_binary_1_inner(args[0].clone())
}

fn shim_characters_to_binary_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_characters_to_binary_2_inner(args[0].clone(), args[1].clone())
}

fn shim_characters_to_binary_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_characters_to_binary_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry.
///
/// Carries the MFA identity, the reduction cost, and the function pointer.
/// Cost is the static v0.2 value from `#[bif(cost = N)]`; the interpreter
/// deducts it from `process.fcalls` before or after the BIF body runs.
pub struct BifEntry {
    /// The Erlang module, e.g. `"erlang"`.
    pub module: &'static str,
    /// The function name, e.g. `"+"`.
    pub function: &'static str,
    /// The function arity, e.g. `2`.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    ///
    /// Matches the `#[bif(cost = N)]` annotation. Applied by the interpreter
    /// dispatch loop; the per-pool multiplier (from `SchedulingPolicy`) is not
    /// applied here -- it is applied inside the `#[bif]`-generated wrapper
    /// when callers use the `_bif<P, Proc>` entry points directly.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.2 static BIF registry.
///
/// The entries are listed in MFA order. Each entry's `func` is a thin shim
/// over the `_inner` function generated by `#[bif]`. The index of each entry
/// is stable within a compiled binary and is used as the `BifRef` index after
/// [`BifTable::new`] validates the entries.
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- Arithmetic (cost = 2) ---
    BifEntry {
        module: "erlang",
        function: "+",
        arity: 2,
        cost: ARITH_COST,
        func: shim_add,
    },
    BifEntry {
        module: "erlang",
        function: "-",
        arity: 2,
        cost: ARITH_COST,
        func: shim_sub,
    },
    // erlang:-/1 -- unary minus (numeric negation). Lives next to its
    // arity-2 sibling so a reader scanning the family sees both.
    BifEntry {
        module: "erlang",
        function: "-",
        arity: 1,
        cost: ARITH_COST,
        func: shim_neg,
    },
    // erlang:+/1 -- unary plus (numeric identity).
    BifEntry {
        module: "erlang",
        function: "+",
        arity: 1,
        cost: ARITH_COST,
        func: shim_unary_plus,
    },
    BifEntry {
        module: "erlang",
        function: "*",
        arity: 2,
        cost: ARITH_COST,
        func: shim_mul,
    },
    BifEntry {
        module: "erlang",
        function: "div",
        arity: 2,
        cost: ARITH_COST,
        func: shim_div,
    },
    BifEntry {
        module: "erlang",
        function: "rem",
        arity: 2,
        cost: ARITH_COST,
        func: shim_rem,
    },
    // --- Bitwise (cost = 2) ---
    BifEntry {
        module: "erlang",
        function: "band",
        arity: 2,
        cost: BITWISE_COST,
        func: shim_band,
    },
    BifEntry {
        module: "erlang",
        function: "bor",
        arity: 2,
        cost: BITWISE_COST,
        func: shim_bor,
    },
    BifEntry {
        module: "erlang",
        function: "bxor",
        arity: 2,
        cost: BITWISE_COST,
        func: shim_bxor,
    },
    BifEntry {
        module: "erlang",
        function: "bnot",
        arity: 1,
        cost: BITWISE_COST,
        func: shim_bnot,
    },
    BifEntry {
        module: "erlang",
        function: "bsl",
        arity: 2,
        cost: BITWISE_COST,
        func: shim_bsl,
    },
    BifEntry {
        module: "erlang",
        function: "bsr",
        arity: 2,
        cost: BITWISE_COST,
        func: shim_bsr,
    },
    // --- Numeric conversion (cost shared with arithmetic family) ---
    // erlang:trunc/1 -- truncate a number toward zero, returning an integer.
    // Used by beam_lib's binary-decoding path and various OTP modules; iter
    // 19 surface (gap was holding up beam_lib.beam autoload).
    BifEntry {
        module: "erlang",
        function: "trunc",
        arity: 1,
        cost: ARITH_COST,
        func: shim_trunc,
    },
    // erlang:round/1 -- round half away from zero, returning an integer.
    // iter 23 surface (gap was holding up gb_sets.beam autoload).
    BifEntry {
        module: "erlang",
        function: "round",
        arity: 1,
        cost: ARITH_COST,
        func: shim_round,
    },
    // iter 44 numeric gap-fill (gap was holding up global.beam autoload).
    BifEntry {
        module: "erlang",
        function: "abs",
        arity: 1,
        cost: ARITH_COST,
        func: shim_abs,
    },
    BifEntry {
        module: "erlang",
        function: "ceil",
        arity: 1,
        cost: ARITH_COST,
        func: shim_ceil,
    },
    BifEntry {
        module: "erlang",
        function: "floor",
        arity: 1,
        cost: ARITH_COST,
        func: shim_floor,
    },
    // erlang:float/1 -- coerce a number to float. Surface from
    // `Elixir.Float.beam`'s `Elixir.Float:parse/1` autoload, and OTP-
    // internal numeric coercion sites.
    BifEntry {
        module: "erlang",
        function: "float",
        arity: 1,
        cost: ARITH_COST,
        func: shim_float,
    },
    // --- Comparison (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "==",
        arity: 2,
        cost: CMP_COST,
        func: shim_eq,
    },
    BifEntry {
        module: "erlang",
        function: "=:=",
        arity: 2,
        cost: CMP_COST,
        func: shim_exact_eq,
    },
    BifEntry {
        module: "erlang",
        function: "<",
        arity: 2,
        cost: CMP_COST,
        func: shim_lt,
    },
    BifEntry {
        module: "erlang",
        function: ">",
        arity: 2,
        cost: CMP_COST,
        func: shim_gt,
    },
    BifEntry {
        module: "erlang",
        function: "=<",
        arity: 2,
        cost: CMP_COST,
        func: shim_lte,
    },
    BifEntry {
        module: "erlang",
        function: ">=",
        arity: 2,
        cost: CMP_COST,
        func: shim_gte,
    },
    BifEntry {
        module: "erlang",
        function: "/=",
        arity: 2,
        cost: CMP_COST,
        func: shim_ne,
    },
    BifEntry {
        module: "erlang",
        function: "=/=",
        arity: 2,
        cost: CMP_COST,
        func: shim_exact_ne,
    },
    // --- Type tests (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "is_integer",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_integer,
    },
    BifEntry {
        module: "erlang",
        function: "is_atom",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_atom,
    },
    BifEntry {
        module: "erlang",
        function: "is_list",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_list,
    },
    BifEntry {
        module: "erlang",
        function: "is_tuple",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_tuple,
    },
    BifEntry {
        module: "erlang",
        function: "is_binary",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_binary,
    },
    BifEntry {
        module: "erlang",
        function: "is_bitstring",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_bitstring,
    },
    BifEntry {
        module: "erlang",
        function: "is_pid",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_pid,
    },
    BifEntry {
        module: "erlang",
        function: "is_reference",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_reference,
    },
    BifEntry {
        module: "erlang",
        function: "is_port",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_port,
    },
    BifEntry {
        module: "erlang",
        function: "is_function",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_function,
    },
    BifEntry {
        module: "erlang",
        function: "is_function",
        arity: 2,
        cost: TYPE_TEST_COST,
        func: shim_is_function_2,
    },
    BifEntry {
        module: "erlang",
        function: "is_map",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_map,
    },
    BifEntry {
        module: "erlang",
        function: "is_number",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_number,
    },
    BifEntry {
        module: "erlang",
        function: "is_float",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_float,
    },
    BifEntry {
        module: "erlang",
        function: "is_boolean",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: shim_is_boolean,
    },
    // --- Exception-raising (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 1,
        cost: EXC_COST,
        func: shim_error,
    },
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 2,
        cost: EXC_COST,
        func: shim_error_2,
    },
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 3,
        cost: EXC_COST,
        func: shim_error_3,
    },
    BifEntry {
        module: "erlang",
        function: "throw",
        arity: 1,
        cost: EXC_COST,
        func: shim_throw,
    },
    BifEntry {
        module: "erlang",
        function: "exit",
        arity: 1,
        cost: EXC_COST,
        func: shim_exit,
    },
    // --- stdlib BIFs needed by OTP gen_server / gen / proc_lib / supervisor ---
    BifEntry {
        module: "erlang",
        function: "hd",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_hd,
    },
    BifEntry {
        module: "erlang",
        function: "tl",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_tl,
    },
    BifEntry {
        module: "erlang",
        function: "length",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_length,
    },
    BifEntry {
        module: "erlang",
        function: "map_size",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_map_size,
    },
    BifEntry {
        module: "erlang",
        function: "element",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_element,
    },
    BifEntry {
        module: "erlang",
        function: "tuple_size",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_tuple_size,
    },
    BifEntry {
        module: "erlang",
        function: "map_get",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_map_get,
    },
    BifEntry {
        module: "erlang",
        function: "is_map_key",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_is_map_key,
    },
    BifEntry {
        module: "erlang",
        function: "max",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_max,
    },
    BifEntry {
        module: "erlang",
        function: "min",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_min,
    },
    BifEntry {
        module: "erlang",
        function: "and",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_and,
    },
    BifEntry {
        module: "erlang",
        function: "or",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_or,
    },
    BifEntry {
        module: "erlang",
        function: "not",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_not,
    },
    BifEntry {
        module: "erlang",
        function: "xor",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_xor,
    },
    BifEntry {
        module: "erlang",
        function: "raise",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_raise,
    },
    BifEntry {
        module: "erlang",
        function: "raise",
        arity: 3,
        cost: STDLIB_COST,
        func: shim_raise_3,
    },
    BifEntry {
        module: "erlang",
        function: "node",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_node_1,
    },
    // --- 0-arity erlang BIFs needed by OTP stdlib modules (G1b) ---
    BifEntry {
        module: "erlang",
        function: "node",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_node_0,
    },
    BifEntry {
        module: "erlang",
        function: "nodes",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_nodes_0,
    },
    BifEntry {
        module: "erlang",
        function: "nodes",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_nodes_1,
    },
    BifEntry {
        module: "erlang",
        function: "nodes",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_nodes_2,
    },
    BifEntry {
        module: "erlang",
        function: "yield",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_yield_0,
    },
    BifEntry {
        module: "erlang",
        function: "system_flag",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_system_flag_2,
    },
    BifEntry {
        module: "erlang",
        function: "make_ref",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_make_ref_0,
    },
    // --- Process-dictionary BIFs (v0.4 stubs for IR lowering) ---
    //
    // WHY both here AND in the interpreter:
    //
    // `erlang:get/1` and `erlang:put/2` need a `ProcessTable` reference to
    // access the calling process's dictionary. `BifFn` (= `fn(&[Term]) ->
    // Result<Term, Exception>`) carries no process context, so the stubs here
    // always return `undefined` / `undefined`.
    //
    // These entries ARE load-bearing for IR lowering: `dreamvm-loader` and
    // `dreamvm-ir` resolve every `call_ext` target against `BifTable` at
    // load time, and `get/1` / `put/2` appear in OTP stdlib modules. Without
    // these entries, loading those modules would fail with an unresolved BIF.
    //
    // The interpreter's `Bif1`/`Bif2` dispatch arms check `proc_ctx` and
    // *override* the resolved `BifRef` with a direct call to the real
    // process-dict accessor when a `ProcessBifCtx` is available. On the real
    // execution path the stubs never fire; they only fire if `get/1` or
    // `put/2` is somehow invoked without a process context (a misconfigured
    // test or a no-proc_ctx interpreter path). In that narrow case returning
    // `undefined` is the safest graceful degradation.
    //
    // Conclusion: do NOT remove these entries. See `crate::stdlib::bif_get_1`
    // and `bif_put_2` for the stub bodies with the same explanation.
    BifEntry {
        module: "erlang",
        function: "get",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_get_1,
    },
    BifEntry {
        module: "erlang",
        function: "put",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_put_2,
    },
    // --- Fun-related BIFs needed by gen_server (G1b) ---
    BifEntry {
        module: "erlang",
        function: "make_fun",
        arity: 3,
        cost: STDLIB_COST,
        func: shim_make_fun_3,
    },
    BifEntry {
        module: "erlang",
        function: "fun_info_mfa",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_fun_info_mfa_1,
    },
    BifEntry {
        module: "erlang",
        function: "fun_info",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_fun_info_2,
    },
    // --- Time BIFs needed by proc_lib:stop/3 (G1c) ---
    BifEntry {
        module: "erlang",
        function: "monotonic_time",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_monotonic_time_0,
    },
    BifEntry {
        module: "erlang",
        function: "monotonic_time",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_monotonic_time_1,
    },
    // --- Time + unique_integer BIFs needed by Phoenix LiveView mount (B4) ---
    BifEntry {
        module: "erlang",
        function: "system_time",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_system_time_0,
    },
    BifEntry {
        module: "erlang",
        function: "system_time",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_system_time_1,
    },
    BifEntry {
        module: "os",
        function: "system_time",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_os_system_time_0,
    },
    BifEntry {
        module: "os",
        function: "system_time",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_os_system_time_1,
    },
    BifEntry {
        module: "os",
        function: "perf_counter",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_os_perf_counter_0,
    },
    BifEntry {
        module: "os",
        function: "perf_counter",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_os_perf_counter_1,
    },
    BifEntry {
        module: "erlang",
        function: "pre_loaded",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_erlang_pre_loaded_0,
    },
    BifEntry {
        module: "os",
        function: "getenv",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_os_getenv_1,
    },
    BifEntry {
        module: "os",
        function: "getenv",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_os_getenv_2,
    },
    BifEntry {
        module: "erlang",
        function: "time_offset",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_time_offset_0,
    },
    BifEntry {
        module: "erlang",
        function: "time_offset",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_time_offset_1,
    },
    BifEntry {
        module: "erlang",
        function: "convert_time_unit",
        arity: 3,
        cost: STDLIB_COST,
        func: shim_convert_time_unit_3,
    },
    BifEntry {
        module: "erlang",
        function: "unique_integer",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_unique_integer_0,
    },
    BifEntry {
        module: "erlang",
        function: "unique_integer",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_unique_integer_1,
    },
    // --- counters:* BIFs needed by Phoenix LiveView HEEx engine (B4) ---
    // counters is a preloaded module in OTP whose bytecode dispatches to
    // atomics:* / erts_internal:counters_*; DREAM implements the public
    // surface natively (no atomics / erts_internal BIFs needed). The opaque
    // return value matches OTP's {atomics|write_concurrency, Ref} shape. See
    // `crate::counters`.
    BifEntry {
        module: "counters",
        function: "new",
        arity: 2,
        cost: COUNTERS_COST,
        func: shim_counters_new,
    },
    BifEntry {
        module: "counters",
        function: "get",
        arity: 2,
        cost: COUNTERS_COST,
        func: shim_counters_get,
    },
    BifEntry {
        module: "counters",
        function: "add",
        arity: 3,
        cost: COUNTERS_COST,
        func: shim_counters_add,
    },
    BifEntry {
        module: "counters",
        function: "sub",
        arity: 3,
        cost: COUNTERS_COST,
        func: shim_counters_sub,
    },
    BifEntry {
        module: "counters",
        function: "put",
        arity: 3,
        cost: COUNTERS_COST,
        func: shim_counters_put,
    },
    BifEntry {
        module: "counters",
        function: "info",
        arity: 1,
        cost: COUNTERS_COST,
        func: shim_counters_info,
    },
    // --- list operators surfaced as call_ext targets (G1d) ---
    BifEntry {
        module: "erlang",
        function: "++",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_append_op,
    },
    BifEntry {
        module: "erlang",
        function: "--",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_subtract_op,
    },
    // logger:* and error_logger:* now live in the real `dreamvm-logging`
    // backend (v0.5 B3) and are aggregated by `dreamvm::build_bif_table`. The
    // v0.4 no-op stubs that were registered here are removed.
    BifEntry {
        module: "erlang",
        function: "tuple_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_tuple_to_list,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_tuple",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_list_to_tuple,
    },
    BifEntry {
        module: "erlang",
        function: "size",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_size,
    },
    BifEntry {
        module: "erlang",
        function: "byte_size",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_byte_size,
    },
    BifEntry {
        module: "erlang",
        function: "bit_size",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_bit_size,
    },
    // --- phash2 (B.6) ---
    // BEAM-exact portable term hash. See `crate::phash2`.
    BifEntry {
        module: "erlang",
        function: "phash2",
        arity: 1,
        cost: PHASH2_COST,
        func: shim_phash2_1,
    },
    BifEntry {
        module: "erlang",
        function: "phash2",
        arity: 2,
        cost: PHASH2_COST,
        func: shim_phash2_2,
    },
    // --- io:format / io:fwrite (B.7) ---
    // The whole `io:` module was undef before v0.4. These cover the formatting
    // surface that Phoenix logging, crash reports, and debugging exercise.
    BifEntry {
        module: "io",
        function: "format",
        arity: 1,
        cost: IO_FORMAT_COST,
        func: shim_io_format_1,
    },
    BifEntry {
        module: "io",
        function: "format",
        arity: 2,
        cost: IO_FORMAT_COST,
        func: shim_io_format_2,
    },
    BifEntry {
        module: "io",
        function: "format",
        arity: 3,
        cost: IO_FORMAT_COST,
        func: shim_io_format_3,
    },
    BifEntry {
        module: "io",
        function: "fwrite",
        arity: 1,
        cost: IO_FORMAT_COST,
        func: shim_io_fwrite_1,
    },
    BifEntry {
        module: "io",
        function: "fwrite",
        arity: 2,
        cost: IO_FORMAT_COST,
        func: shim_io_fwrite_2,
    },
    BifEntry {
        module: "io",
        function: "fwrite",
        arity: 3,
        cost: IO_FORMAT_COST,
        func: shim_io_fwrite_3,
    },
    // NOTE: `io:setopts/{1,2}` and `io:getopts/{0,1}` moved to
    // `PROCESS_BIF_REGISTRY` so they can store/read per-process opts on
    // `Process::io_opts` (the BIF-level intercept replaces the missing
    // io_server round-trip; see `crate::io_format`).
    BifEntry {
        module: "prim_tty",
        function: "isatty",
        arity: 1,
        cost: IO_FORMAT_COST,
        func: shim_prim_tty_isatty,
    },
    // --- term_to_binary / binary_to_term (B.5) ---
    // External-term-format codec. Phoenix uses these for ETS storage of
    // arbitrary terms, distributed RPC, and serialised state. The conversion
    // lives in dreamvm-etf (layer 5). See `crate::term_to_binary`.
    BifEntry {
        module: "erlang",
        function: "term_to_binary",
        arity: 1,
        cost: TERM_TO_BINARY_COST,
        func: shim_term_to_binary_1,
    },
    BifEntry {
        module: "erlang",
        function: "term_to_binary",
        arity: 2,
        cost: TERM_TO_BINARY_COST,
        func: shim_term_to_binary_2,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_term",
        arity: 1,
        cost: TERM_TO_BINARY_COST,
        func: shim_binary_to_term_1,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_term",
        arity: 2,
        cost: TERM_TO_BINARY_COST,
        func: shim_binary_to_term_2,
    },
    // --- string / charlist / iolist / NIF-sentinel BIFs (v0.5 Phase 2) ---
    // OTP bootstrap paths exercise these on the very first module load.
    // See `crate::stdlib` for body documentation.
    BifEntry {
        module: "erlang",
        function: "atom_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_atom_to_list,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_atom",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_list_to_atom,
    },
    BifEntry {
        module: "erlang",
        function: "integer_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_integer_to_list,
    },
    BifEntry {
        module: "erlang",
        function: "integer_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_integer_to_binary_1,
    },
    BifEntry {
        module: "erlang",
        function: "integer_to_binary",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_integer_to_binary_2,
    },
    // --- float_to_binary / float_to_list / list_to_float
    //     (BEAM-compat bug close-out: erlang float-conversion family).
    //     See `crate::stdlib::format_float_with_opts` for the option-list
    //     contract; OTP source `bif.c::do_float_to_charbuf`.
    BifEntry {
        module: "erlang",
        function: "float_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_float_to_binary_1,
    },
    BifEntry {
        module: "erlang",
        function: "float_to_binary",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_float_to_binary_2,
    },
    BifEntry {
        module: "erlang",
        function: "float_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_float_to_list_1,
    },
    BifEntry {
        module: "erlang",
        function: "float_to_list",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_float_to_list_2,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_float",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_list_to_float_1,
    },
    // --- binary_to_integer/{1,2} (BEAM-compat bug close-out).
    BifEntry {
        module: "erlang",
        function: "binary_to_integer",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_binary_to_integer_1,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_integer",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_binary_to_integer_2,
    },
    BifEntry {
        module: "erlang",
        function: "iolist_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_iolist_to_binary,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_list_to_binary,
    },
    BifEntry {
        module: "erlang",
        function: "iolist_size",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_iolist_size,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_binary_to_list,
    },
    BifEntry {
        module: "erlang",
        function: "display",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_display,
    },
    BifEntry {
        module: "erlang",
        function: "nif_error",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_nif_error_1,
    },
    BifEntry {
        module: "erlang",
        function: "nif_error",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_nif_error_2,
    },
    // --- code-loading pipeline (v0.5 Phase 2 gap-fill batch 4) ---
    // See `crate::stdlib` for body documentation and OTP citations.
    BifEntry {
        module: "erlang",
        function: "prepare_loading",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_prepare_loading,
    },
    BifEntry {
        module: "erlang",
        function: "has_prepared_code_on_load",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_has_prepared_code_on_load,
    },
    // --- erlang:binary_part/{2,3} (v0.5 Phase 4 iter 51) ---
    BifEntry {
        module: "erlang",
        function: "binary_part",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_binary_part_2,
    },
    BifEntry {
        module: "erlang",
        function: "binary_part",
        arity: 3,
        cost: STDLIB_COST,
        func: shim_binary_part_3,
    },
    // --- erlang:binary_to_atom / atom_to_binary (v0.5 Phase 4 iter 53) ---
    BifEntry {
        module: "erlang",
        function: "binary_to_atom",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_binary_to_atom_1,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_atom",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_binary_to_atom_2,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_existing_atom",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_binary_to_existing_atom_1,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_existing_atom",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_binary_to_existing_atom_2,
    },
    BifEntry {
        module: "erlang",
        function: "atom_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_atom_to_binary_1,
    },
    BifEntry {
        module: "erlang",
        function: "atom_to_binary",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_atom_to_binary_2,
    },
    // --- erts_internal:list_to_integer/2 (v0.5 Phase 4 iter 48) ---
    // Helper BIF behind `string:list_to_integer/1`. OTP source:
    // `erts/preloaded/src/erts_internal.erl:1119` (NIF stub).
    BifEntry {
        module: "erts_internal",
        function: "list_to_integer",
        arity: 2,
        cost: STDLIB_COST,
        func: shim_erts_internal_list_to_integer,
    },
    // --- erlang:dt_* dynamic-tracing tags (v0.5 Phase 5) ---
    BifEntry {
        module: "erlang",
        function: "dt_get_tag",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_dt_get_tag_0,
    },
    BifEntry {
        module: "erlang",
        function: "dt_get_tag_data",
        arity: 0,
        cost: STDLIB_COST,
        func: shim_dt_get_tag_data_0,
    },
    BifEntry {
        module: "erlang",
        function: "dt_put_tag",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_dt_put_tag_1,
    },
    BifEntry {
        module: "erlang",
        function: "dt_restore_tag",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_dt_restore_tag_1,
    },
    BifEntry {
        module: "erlang",
        function: "dt_spread_tag",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_dt_spread_tag_1,
    },
    BifEntry {
        module: "erlang",
        function: "dt_prepend_vm_tag_data",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_dt_prepend_vm_tag_data_1,
    },
    BifEntry {
        module: "erlang",
        function: "dt_append_vm_tag_data",
        arity: 1,
        cost: STDLIB_COST,
        func: shim_dt_append_vm_tag_data_1,
    },
    // --- binary:* (v0.5 Phase 5) ---
    BifEntry {
        module: "binary",
        function: "split",
        arity: 2,
        cost: BINARY_COST,
        func: shim_binary_mod_split_2,
    },
    BifEntry {
        module: "binary",
        function: "split",
        arity: 3,
        cost: BINARY_COST,
        func: shim_binary_mod_split_3,
    },
    BifEntry {
        module: "binary",
        function: "match",
        arity: 2,
        cost: BINARY_COST,
        func: shim_binary_mod_match_2,
    },
    BifEntry {
        module: "binary",
        function: "match",
        arity: 3,
        cost: BINARY_COST,
        func: shim_binary_mod_match_3,
    },
    BifEntry {
        module: "binary",
        function: "matches",
        arity: 2,
        cost: BINARY_COST,
        func: shim_binary_mod_matches_2,
    },
    BifEntry {
        module: "binary",
        function: "matches",
        arity: 3,
        cost: BINARY_COST,
        func: shim_binary_mod_matches_3,
    },
    BifEntry {
        module: "binary",
        function: "copy",
        arity: 1,
        cost: BINARY_COST,
        func: shim_binary_mod_copy_1,
    },
    BifEntry {
        module: "binary",
        function: "copy",
        arity: 2,
        cost: BINARY_COST,
        func: shim_binary_mod_copy_2,
    },
    BifEntry {
        module: "binary",
        function: "bin_to_list",
        arity: 1,
        cost: BINARY_COST,
        func: shim_binary_mod_bin_to_list_1,
    },
    BifEntry {
        module: "binary",
        function: "part",
        arity: 2,
        cost: BINARY_COST,
        func: shim_binary_mod_part_2,
    },
    BifEntry {
        module: "binary",
        function: "part",
        arity: 3,
        cost: BINARY_COST,
        func: shim_binary_mod_part_3,
    },
    BifEntry {
        module: "binary",
        function: "first",
        arity: 1,
        cost: BINARY_COST,
        func: shim_binary_mod_first_1,
    },
    BifEntry {
        module: "binary",
        function: "last",
        arity: 1,
        cost: BINARY_COST,
        func: shim_binary_mod_last_1,
    },
    BifEntry {
        module: "binary",
        function: "at",
        arity: 2,
        cost: BINARY_COST,
        func: shim_binary_mod_at_2,
    },
    BifEntry {
        module: "binary",
        function: "longest_common_prefix",
        arity: 1,
        cost: BINARY_COST,
        func: shim_binary_mod_longest_common_prefix_1,
    },
    BifEntry {
        module: "binary",
        function: "compile_pattern",
        arity: 1,
        cost: BINARY_COST,
        func: shim_binary_mod_compile_pattern_1,
    },
    // --- re:compile / re:run / re:inspect (v0.5 Phase 4 iter 52) ---
    // OTP `re.beam` cannot be IR-lowered (uses bs_get_float2, opcode 118);
    // native BIFs back the public surface. See `crate::re` for the
    // Rust-regex-backed implementation and the PCRE2 deviations.
    BifEntry {
        module: "re",
        function: "compile",
        arity: 1,
        cost: RE_COST,
        func: shim_re_compile_1,
    },
    BifEntry {
        module: "re",
        function: "compile",
        arity: 2,
        cost: RE_COST,
        func: shim_re_compile_2,
    },
    BifEntry {
        module: "re",
        function: "run",
        arity: 2,
        cost: RE_COST,
        func: shim_re_run_2,
    },
    BifEntry {
        module: "re",
        function: "run",
        arity: 3,
        cost: RE_COST,
        func: shim_re_run_3,
    },
    BifEntry {
        module: "re",
        function: "inspect",
        arity: 2,
        cost: RE_COST,
        func: shim_re_inspect_2,
    },
    BifEntry {
        module: "re",
        function: "import",
        arity: 1,
        cost: RE_COST,
        func: shim_re_import_1,
    },
    // --- rand:seed / rand:uniform ---
    // OTP's `rand.beam` cannot IR-lower (opcode 118 `bs_get_float2`);
    // these natives back the public surface. Replaces the iter-46
    // stubs in `dreamvm-bif-inet` that returned the atom `ok` and a
    // constant `1`. See `crate::rand_mod`.
    BifEntry {
        module: "rand",
        function: "seed",
        arity: 1,
        cost: RAND_COST,
        func: shim_rand_seed_1,
    },
    BifEntry {
        module: "rand",
        function: "seed",
        arity: 2,
        cost: RAND_COST,
        func: shim_rand_seed_2,
    },
    BifEntry {
        module: "rand",
        function: "uniform",
        arity: 0,
        cost: RAND_COST,
        func: shim_rand_uniform_0,
    },
    BifEntry {
        module: "rand",
        function: "uniform",
        arity: 1,
        cost: RAND_COST,
        func: shim_rand_uniform_1,
    },
    // --- unicode:characters_to_list (v0.5 Phase 4 iter 48) ---
    // Native chardata->codepoint flattening. Short-circuits the
    // `unicode.beam` wrappers whose bodies are NIF stubs that would
    // otherwise raise undef on Elixir's `string:to_integer/1` boot path.
    BifEntry {
        module: "unicode",
        function: "characters_to_list",
        arity: 1,
        cost: UNICODE_COST,
        func: shim_characters_to_list_1,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_list",
        arity: 2,
        cost: UNICODE_COST,
        func: shim_characters_to_list_2,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_binary",
        arity: 1,
        cost: UNICODE_COST,
        func: shim_characters_to_binary_1,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_binary",
        arity: 2,
        cost: UNICODE_COST,
        func: shim_characters_to_binary_2,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_binary",
        arity: 3,
        cost: UNICODE_COST,
        func: shim_characters_to_binary_3,
    },
    // --- telemetry:* (v0.5 Phase 5 iter 6 band-aid; see telemetry module
    // doc-comment). The handler chain is observably a no-op at v0.5; the
    // intercepts exist so `Phoenix.Logger.install/0`'s `for {key, fun} <-
    // handlers do :telemetry.attach(...) end` does not hit the apply_fun-
    // cannot-park gap on the gen_server:call each attach issues.
    BifEntry {
        module: "telemetry",
        function: "attach",
        arity: 4,
        cost: TELEMETRY_COST,
        func: shim_telemetry_attach_4,
    },
    BifEntry {
        module: "telemetry",
        function: "attach_many",
        arity: 4,
        cost: TELEMETRY_COST,
        func: shim_telemetry_attach_many_4,
    },
    BifEntry {
        module: "telemetry",
        function: "detach",
        arity: 1,
        cost: TELEMETRY_COST,
        func: shim_telemetry_detach_1,
    },
    BifEntry {
        module: "telemetry",
        function: "execute",
        arity: 2,
        cost: TELEMETRY_COST,
        func: shim_telemetry_execute_2,
    },
    BifEntry {
        module: "telemetry",
        function: "execute",
        arity: 3,
        cost: TELEMETRY_COST,
        func: shim_telemetry_execute_3,
    },
    BifEntry {
        module: "telemetry",
        function: "list_handlers",
        arity: 1,
        cost: TELEMETRY_COST,
        func: shim_telemetry_list_handlers_1,
    },
    // --- math:* (v0.5 Phase 5 substrate). OTP ships math.erl as a NIF
    // module (every entry is `erlang:nif_error(undef)`); DREAM owns the
    // BIF surface. Replaces the iter-6 Elixir.Float:{ceil,floor,round}
    // intercepts -- Elixir.Float.beam now lowers (bs_get_float2 landed)
    // and its real body delegates to math:* for the integer-precision
    // arms, so the loaded body wins precedence correctness.
    BifEntry {
        module: "math",
        function: "sin",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_sin_1,
    },
    BifEntry {
        module: "math",
        function: "cos",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_cos_1,
    },
    BifEntry {
        module: "math",
        function: "tan",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_tan_1,
    },
    BifEntry {
        module: "math",
        function: "asin",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_asin_1,
    },
    BifEntry {
        module: "math",
        function: "acos",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_acos_1,
    },
    BifEntry {
        module: "math",
        function: "atan",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_atan_1,
    },
    BifEntry {
        module: "math",
        function: "atan2",
        arity: 2,
        cost: MATH_COST,
        func: shim_math_atan2_2,
    },
    BifEntry {
        module: "math",
        function: "sinh",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_sinh_1,
    },
    BifEntry {
        module: "math",
        function: "cosh",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_cosh_1,
    },
    BifEntry {
        module: "math",
        function: "tanh",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_tanh_1,
    },
    BifEntry {
        module: "math",
        function: "asinh",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_asinh_1,
    },
    BifEntry {
        module: "math",
        function: "acosh",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_acosh_1,
    },
    BifEntry {
        module: "math",
        function: "atanh",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_atanh_1,
    },
    BifEntry {
        module: "math",
        function: "exp",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_exp_1,
    },
    BifEntry {
        module: "math",
        function: "log",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_log_1,
    },
    BifEntry {
        module: "math",
        function: "log2",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_log2_1,
    },
    BifEntry {
        module: "math",
        function: "log10",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_log10_1,
    },
    BifEntry {
        module: "math",
        function: "pow",
        arity: 2,
        cost: MATH_COST,
        func: shim_math_pow_2,
    },
    BifEntry {
        module: "math",
        function: "sqrt",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_sqrt_1,
    },
    // math:erf/1 + math:erfc/1 -- two-region series + continued-
    // fraction implementation, see `crate::math_mod` doc-comment.
    // OTP's `erts/emulator/beam/erl_math.c` delegates to libm;
    // Rust's std has no `erf`/`erfc`, so DREAM rolls its own.
    BifEntry {
        module: "math",
        function: "erf",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_erf_1,
    },
    BifEntry {
        module: "math",
        function: "erfc",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_erfc_1,
    },
    BifEntry {
        module: "math",
        function: "ceil",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_ceil_1,
    },
    BifEntry {
        module: "math",
        function: "floor",
        arity: 1,
        cost: MATH_COST,
        func: shim_math_floor_1,
    },
    BifEntry {
        module: "math",
        function: "fmod",
        arity: 2,
        cost: MATH_COST,
        func: shim_math_fmod_2,
    },
];

// ---------------------------------------------------------------------------
// ExtBifEntry
// ---------------------------------------------------------------------------

/// A dynamically-added BIF entry, for BIFs from crates outside the static
/// `BIF_REGISTRY` (e.g. `lists:*`, `maps:*`, `crypto:*`, `persistent_term:*`).
///
/// Structurally identical to [`BifEntry`] but owned (not `'static`-keyed),
/// stored inside [`BifTable`] alongside the static registry. Indices into
/// the combined table are assigned as `BIF_REGISTRY.len() + offset_in_ext`.
#[derive(Clone)]
pub struct ExtBifEntry {
    /// The Erlang module (e.g. `"lists"`).
    pub module: &'static str,
    /// The function name (e.g. `"reverse"`).
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table.
///
/// Built from the static [`BIF_REGISTRY`] (the registered `erlang:*` BIFs) plus any
/// additional entries registered at VM startup via [`BifTable::extend`].
///
/// `BifRef` indices 0..N point into the static registry; indices N..M point
/// into the owned [`ExtBifEntry`] vec appended by `extend`. The combined
/// length is `BIF_REGISTRY.len() + self.ext.len()`.
///
/// Maps `(module, function, arity)` MFA triples to [`BifRef`] handles;
/// resolves handles back to the entry and dispatches function calls.
#[derive(Clone)]
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
    /// Extra entries from external BIF crates (lists, maps, crypto, etc.).
    ext: Vec<ExtBifEntry>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self {
            by_mfa,
            ext: Vec::new(),
        }
    }

    /// Extend the dispatch table with BIF entries from an external registry.
    ///
    /// Accepts an iterator of `(module, function, arity, cost, func)` tuples.
    /// Assigns each entry a `BifRef` index of `BIF_REGISTRY.len() + offset_in_ext`
    /// so it does not collide with the static registry.
    ///
    /// Panics if a duplicate MFA is registered.
    ///
    /// A duplicate `(module, function, arity)` registration is a DREAM
    /// build-time invariant violation: two crates (or one crate twice) claim
    /// the same BIF, which would otherwise silently shadow one
    /// implementation with another. Per the resilience model, framework-level
    /// invariant violations fail fast, so this is an always-on `panic!`
    /// rather than a `debug_assert!` (which would let a release build
    /// silently overwrite the entry *and* leak an unreachable `ext` slot).
    ///
    /// On collision we panic before pushing into `self.ext`, so the table is
    /// never left with an orphaned entry that no MFA key points at.
    ///
    /// Called at VM startup to wire in BIFs from other crates (`lists:*`,
    /// `maps:*`, `crypto:*`, `persistent_term:*`, `inet:*`, `asn1:*`).
    pub fn extend(
        &mut self,
        entries: impl IntoIterator<
            Item = (
                &'static str, // module
                &'static str, // function
                u32,          // arity
                u32,          // cost
                BifFn,        // func
            ),
        >,
    ) {
        for (module, function, arity, cost, func) in entries {
            let idx = BIF_REGISTRY.len() + self.ext.len();
            let key = (module.to_string(), function.to_string(), arity);
            let bif_ref = BifRef::new(idx as u32);
            // Check for collision *before* mutating `by_mfa` or `self.ext`, so
            // a duplicate leaves the table unchanged (no orphaned ext slot, no
            // clobbered MFA mapping).
            if self.by_mfa.contains_key(&key) {
                panic!(
                    "duplicate BIF registration for {module}:{function}/{arity} at ext index {idx}",
                );
            }
            self.by_mfa.insert(key, bif_ref);
            self.ext.push(ExtBifEntry {
                module,
                function,
                arity,
                cost,
                func,
            });
        }
    }

    /// Look up a BIF by MFA.
    ///
    /// Returns `Some(BifRef)` if the MFA is registered, `None` otherwise.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    ///
    /// Returns `None` if the index is out of range (covers both static and ext).
    /// Returns `Some` for the static registry slice entries; for ext entries the
    /// returned struct is constructed inline from the stored `ExtBifEntry`.
    ///
    /// Note: the return type is `Option<BifEntryView<'_>>` where the view borrows
    /// from the table for ext entries. For backwards compatibility with tests that
    /// only need the field values, this method returns `Some(&'static BifEntry)`
    /// for static indices and `None` for ext indices (ext entries are only
    /// reachable via `dispatch`, not through `entry`). Use `entry_view` for a
    /// unified view across both.
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Retrieve a [`BifEntryView`] for a resolved [`BifRef`].
    ///
    /// Covers both static (0..N) and ext (N..M) indices.
    pub fn entry_view(&self, bif: BifRef) -> Option<BifEntryView<'_>> {
        let idx = bif.index() as usize;
        if idx < BIF_REGISTRY.len() {
            let e = &BIF_REGISTRY[idx];
            Some(BifEntryView {
                module: e.module,
                function: e.function,
                arity: e.arity,
                cost: e.cost,
                func: e.func,
            })
        } else {
            let ext_idx = idx - BIF_REGISTRY.len();
            let e = self.ext.get(ext_idx)?;
            Some(BifEntryView {
                module: e.module,
                function: e.function,
                arity: e.arity,
                cost: e.cost,
                func: e.func,
            })
        }
    }

    /// Dispatch a BIF call by [`BifRef`].
    ///
    /// Retrieves the entry and invokes the BIF body shim with `args`.
    /// Panics if the [`BifRef`] is out of range (a programming error;
    /// the interpreter should only dispatch valid refs).
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> Result<Term, Exception> {
        let idx = bif.index() as usize;
        if idx < BIF_REGISTRY.len() {
            (BIF_REGISTRY[idx].func)(args)
        } else {
            let ext_idx = idx - BIF_REGISTRY.len();
            let entry = self.ext.get(ext_idx).unwrap_or_else(|| {
                panic!(
                    "BifRef({}) out of range (static len {}, ext len {})",
                    bif.index(),
                    BIF_REGISTRY.len(),
                    self.ext.len()
                )
            });
            (entry.func)(args)
        }
    }

    /// Return the total number of registered BIFs (static + ext).
    pub fn total_len(&self) -> usize {
        BIF_REGISTRY.len() + self.ext.len()
    }
}

// ---------------------------------------------------------------------------
// BifEntryView
// ---------------------------------------------------------------------------

/// A borrowed view of a BIF entry, covering both static and ext entries.
///
/// Returned by [`BifTable::entry_view`]; avoids the `'static` limitation of
/// [`BifTable::entry`] for dynamically added ext entries.
#[derive(Debug, Clone, Copy)]
pub struct BifEntryView<'a> {
    /// The Erlang module.
    pub module: &'a str,
    /// The function name.
    pub function: &'a str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost.
    pub cost: u32,
    /// The BIF body function pointer.
    pub func: BifFn,
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_term::Term;

    use super::*;

    // -----------------------------------------------------------------------
    // BifTable: static registry
    // -----------------------------------------------------------------------

    #[test]
    fn new_table_resolves_erlang_plus_2() {
        // erlang:+/2 is BIF_REGISTRY[0].
        let table = BifTable::new();
        assert!(
            table.lookup("erlang", "+", 2).is_some(),
            "erlang:+/2 must resolve in a fresh BifTable"
        );
    }

    #[test]
    fn new_table_does_not_resolve_unknown_mfa() {
        let table = BifTable::new();
        assert!(
            table.lookup("lists", "reverse", 1).is_none(),
            "lists:reverse/1 must NOT resolve in a fresh BifTable (only erlang:* are static)"
        );
    }

    #[test]
    fn entry_for_out_of_range_bif_ref_returns_none() {
        let table = BifTable::new();
        // Use an index well past the end of BIF_REGISTRY.
        let out_of_range = BifRef::new(BIF_REGISTRY.len() as u32 + 100);
        assert!(
            table.entry(out_of_range).is_none(),
            "entry() must return None for out-of-range BifRef"
        );
    }

    #[test]
    fn entry_view_for_out_of_range_returns_none() {
        let table = BifTable::new();
        let out_of_range = BifRef::new(9999);
        assert!(
            table.entry_view(out_of_range).is_none(),
            "entry_view() must return None for out-of-range BifRef"
        );
    }

    // -----------------------------------------------------------------------
    // BifTable::extend: ext entries are reachable via lookup + entry_view
    // -----------------------------------------------------------------------

    fn dummy_bif(args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
        Ok(args.first().cloned().unwrap_or(Term::from(0i64)))
    }

    #[test]
    fn extend_registers_ext_entry_and_lookup_resolves_it() {
        // Adding a single fake BIF should make it findable by MFA.
        let mut table = BifTable::new();
        table.extend(std::iter::once((
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )));
        let bif_ref = table.lookup("lists", "reverse", 1);
        assert!(
            bif_ref.is_some(),
            "lists:reverse/1 must resolve after extend()"
        );
    }

    #[test]
    fn extend_ext_index_is_past_static_registry() {
        // Ext BifRef indices must not overlap with static indices.
        let mut table = BifTable::new();
        let static_len = BIF_REGISTRY.len();
        table.extend(std::iter::once((
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )));
        let bif_ref = table
            .lookup("lists", "reverse", 1)
            .expect("must resolve after extend");
        assert!(
            bif_ref.index() as usize >= static_len,
            "ext BifRef index {} must be >= static_len {}",
            bif_ref.index(),
            static_len,
        );
    }

    #[test]
    fn entry_view_returns_correct_mfa_for_ext_entry() {
        let mut table = BifTable::new();
        table.extend(std::iter::once((
            "maps",
            "get",
            2u32,
            3u32,
            dummy_bif as BifFn,
        )));
        let bif_ref = table
            .lookup("maps", "get", 2)
            .expect("maps:get/2 must resolve");
        let view = table
            .entry_view(bif_ref)
            .expect("entry_view must return Some");
        assert_eq!(view.module, "maps");
        assert_eq!(view.function, "get");
        assert_eq!(view.arity, 2);
        assert_eq!(view.cost, 3);
    }

    #[test]
    fn dispatch_ext_entry_calls_registered_function() {
        let mut table = BifTable::new();
        table.extend(std::iter::once((
            "lists",
            "last",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )));
        let bif_ref = table
            .lookup("lists", "last", 1)
            .expect("lists:last/1 must resolve");
        let arg = Term::from(42i64);
        let result = table
            .dispatch(bif_ref, std::slice::from_ref(&arg))
            .expect("dispatch must not error");
        assert_eq!(result, arg, "dummy_bif returns the first argument");
    }

    #[test]
    #[should_panic(expected = "duplicate BIF registration for lists:reverse/1")]
    fn extend_rejects_duplicate_mfa() {
        // Registering the same (M,F,arity) twice is a build-time invariant
        // violation -- it must panic, not silently overwrite (E.10).
        let mut table = BifTable::new();
        table.extend(std::iter::once((
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )));
        table.extend(std::iter::once((
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )));
    }

    #[test]
    fn extend_collision_leaves_no_orphaned_ext_entry() {
        // After a rejected duplicate, the table's ext vec must not have grown
        // past the first successful registration (no orphaned slot).
        let mut table = BifTable::new();
        table.extend(std::iter::once((
            "lists",
            "reverse",
            1u32,
            5u32,
            dummy_bif as BifFn,
        )));
        let len_after_first = table.total_len();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            table.extend(std::iter::once((
                "lists",
                "reverse",
                1u32,
                5u32,
                dummy_bif as BifFn,
            )));
        }));
        assert!(result.is_err(), "duplicate registration must panic");
        assert_eq!(
            table.total_len(),
            len_after_first,
            "rejected duplicate must not push an orphaned ext entry"
        );
    }

    #[test]
    fn total_len_includes_both_static_and_ext() {
        let mut table = BifTable::new();
        let before = table.total_len();
        assert_eq!(
            before,
            BIF_REGISTRY.len(),
            "before extend, total_len == static len"
        );
        table.extend(std::iter::once((
            "crypto",
            "hash",
            2u32,
            10u32,
            dummy_bif as BifFn,
        )));
        assert_eq!(
            table.total_len(),
            before + 1,
            "after extend with one entry, total_len must be static + 1"
        );
    }
}

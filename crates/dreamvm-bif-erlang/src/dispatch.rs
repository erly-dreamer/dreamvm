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
    ARITH_COST, bif_abs_shim, bif_add_shim, bif_ceil_shim, bif_div_shim, bif_float_shim,
    bif_floor_shim, bif_mul_shim, bif_neg_shim, bif_rem_shim, bif_round_shim, bif_sub_shim,
    bif_trunc_shim, bif_unary_plus_shim,
};
use crate::binary_mod::{
    BINARY_COST, bif_binary_at_2_shim, bif_binary_bin_to_list_1_shim,
    bif_binary_compile_pattern_1_shim, bif_binary_copy_1_shim, bif_binary_copy_2_shim,
    bif_binary_first_1_shim, bif_binary_last_1_shim, bif_binary_longest_common_prefix_1_shim,
    bif_binary_match_2_shim, bif_binary_match_3_shim, bif_binary_matches_2_shim,
    bif_binary_matches_3_shim, bif_binary_part_mod_2_shim, bif_binary_part_mod_3_shim,
    bif_binary_split_2_shim, bif_binary_split_3_shim,
};
use crate::bitwise::{
    BITWISE_COST, bif_band_shim, bif_bnot_shim, bif_bor_shim, bif_bsl_shim, bif_bsr_shim,
    bif_bxor_shim,
};
use crate::cmp::{
    CMP_COST, bif_eq_shim, bif_exact_eq_shim, bif_exact_ne_shim, bif_gt_shim, bif_gte_shim,
    bif_lt_shim, bif_lte_shim, bif_ne_shim,
};
use crate::counters::{
    COUNTERS_COST, bif_counters_add_shim, bif_counters_get_shim, bif_counters_info_shim,
    bif_counters_new_shim, bif_counters_put_shim, bif_counters_sub_shim,
};
use crate::decode_packet::{DECODE_PACKET_COST, bif_decode_packet_3_shim};
use crate::exc::{
    EXC_COST, bif_error_2_shim, bif_error_3_shim, bif_error_shim, bif_exit_shim, bif_throw_shim,
};
use crate::io_format::{
    IO_FORMAT_COST, bif_io_format_1_shim, bif_io_format_2_shim, bif_io_format_3_shim,
    bif_io_fwrite_1_shim, bif_io_fwrite_2_shim, bif_io_fwrite_3_shim,
    bif_io_printable_range_0_shim, bif_io_put_chars_1_shim, bif_io_put_chars_2_shim,
    bif_io_put_chars_3_shim, bif_prim_tty_isatty_shim,
};
use crate::math_mod::{
    MATH_COST, bif_math_acos_1_shim, bif_math_acosh_1_shim, bif_math_asin_1_shim,
    bif_math_asinh_1_shim, bif_math_atan_1_shim, bif_math_atan2_2_shim, bif_math_atanh_1_shim,
    bif_math_ceil_1_shim, bif_math_cos_1_shim, bif_math_cosh_1_shim, bif_math_erf_1_shim,
    bif_math_erfc_1_shim, bif_math_exp_1_shim, bif_math_floor_1_shim, bif_math_fmod_2_shim,
    bif_math_log_1_shim, bif_math_log2_1_shim, bif_math_log10_1_shim, bif_math_pow_2_shim,
    bif_math_sin_1_shim, bif_math_sinh_1_shim, bif_math_sqrt_1_shim, bif_math_tan_1_shim,
    bif_math_tanh_1_shim,
};
use crate::phash2::{PHASH2_COST, bif_phash2_1_shim, bif_phash2_2_shim};
use crate::re::{
    RE_COST, bif_re_compile_1_shim, bif_re_compile_2_shim, bif_re_import_1_shim,
    bif_re_inspect_2_shim, bif_re_run_2_shim, bif_re_run_3_shim,
};
use crate::stdlib::{
    STDLIB_COST, bif_and_shim, bif_append_op_shim, bif_atom_to_binary_1_shim,
    bif_atom_to_binary_2_shim, bif_atom_to_list_shim, bif_binary_part_2_shim,
    bif_binary_part_3_shim, bif_binary_to_atom_1_shim, bif_binary_to_atom_2_shim,
    bif_binary_to_existing_atom_1_shim, bif_binary_to_existing_atom_2_shim,
    bif_binary_to_integer_1_shim, bif_binary_to_integer_2_shim, bif_binary_to_list_shim,
    bif_bit_size_shim, bif_byte_size_shim, bif_convert_time_unit_3_shim, bif_display_shim,
    bif_display_string_2_shim, bif_dt_append_vm_tag_data_1_shim, bif_dt_get_tag_0_shim,
    bif_dt_get_tag_data_0_shim, bif_dt_prepend_vm_tag_data_1_shim, bif_dt_put_tag_1_shim,
    bif_dt_restore_tag_1_shim, bif_dt_spread_tag_1_shim, bif_element_shim,
    bif_erlang_posixtime_to_universaltime_1_shim, bif_erlang_pre_loaded_0_shim,
    bif_erlang_universaltime_to_localtime_1_shim, bif_erts_internal_list_to_integer_shim,
    bif_float_to_binary_1_shim, bif_float_to_binary_2_shim, bif_float_to_list_1_shim,
    bif_float_to_list_2_shim, bif_fun_info_2_shim, bif_fun_info_mfa_1_shim, bif_get_1_shim,
    bif_has_prepared_code_on_load_shim, bif_hd_shim, bif_integer_to_binary_1_shim,
    bif_integer_to_binary_2_shim, bif_integer_to_list_shim, bif_iolist_size_shim,
    bif_iolist_to_binary_shim, bif_is_map_key_shim, bif_length_shim, bif_list_to_atom_shim,
    bif_list_to_binary_shim, bif_list_to_float_1_shim, bif_list_to_tuple_shim, bif_load_nif_2_shim,
    bif_make_fun_3_shim, bif_make_ref_0_shim, bif_map_get_shim, bif_map_size_shim, bif_max_shim,
    bif_min_shim, bif_monotonic_time_0_shim, bif_monotonic_time_1_shim, bif_nif_error_1_shim,
    bif_nif_error_2_shim, bif_node_1_shim, bif_nodes_0_shim, bif_nodes_1_shim, bif_nodes_2_shim,
    bif_not_shim, bif_or_shim, bif_os_getenv_1_shim, bif_os_getenv_2_shim,
    bif_os_perf_counter_0_shim, bif_os_perf_counter_1_shim, bif_os_system_time_0_shim,
    bif_os_system_time_1_shim, bif_prepare_loading_shim, bif_put_2_shim, bif_raise_3_shim,
    bif_raise_shim, bif_size_shim, bif_subtract_op_shim, bif_system_flag_2_shim,
    bif_system_time_0_shim, bif_system_time_1_shim, bif_time_offset_0_shim, bif_time_offset_1_shim,
    bif_tl_shim, bif_tuple_size_shim, bif_tuple_to_list_shim, bif_unique_integer_0_shim,
    bif_unique_integer_1_shim, bif_xor_shim, bif_yield_0_shim,
};
use crate::term_to_binary::{
    TERM_TO_BINARY_COST, bif_binary_to_term_1_shim, bif_binary_to_term_2_shim,
    bif_term_to_binary_1_shim, bif_term_to_binary_2_shim,
};
use crate::type_tests::{
    TYPE_TEST_COST, bif_is_atom_shim, bif_is_binary_shim, bif_is_bitstring_shim,
    bif_is_boolean_shim, bif_is_float_shim, bif_is_function_2_shim, bif_is_function_shim,
    bif_is_integer_shim, bif_is_list_shim, bif_is_map_shim, bif_is_number_shim, bif_is_pid_shim,
    bif_is_port_shim, bif_is_reference_shim, bif_is_tuple_shim,
};
use crate::unicode::{
    UNICODE_COST, bif_characters_to_binary_1_shim, bif_characters_to_binary_2_shim,
    bif_characters_to_binary_3_shim, bif_characters_to_list_1_shim, bif_characters_to_list_2_shim,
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
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// Per-arity shims
//
// Each shim extracts args from `&[Term]` and calls the corresponding `_inner`
// function. Debug-asserts guard arg count; the interpreter always passes the
// right arity since the BIF was registered at the correct arity.
// ---------------------------------------------------------------------------

// --- stdlib BIFs ---

// --- time + unique_integer BIFs needed by Phoenix LiveView mount (B4) ---
// System.system_time/1 and System.unique_integer/1 route here. See
// `crate::stdlib` time-BIF section.

// --- counters:* BIFs needed by Phoenix LiveView HEEx engine (B4) ---
// counters:new/2, get/2, add/3, sub/3, put/3, info/1. See `crate::counters`.

// --- list operators surfaced as call_ext targets by OTP stdlib (G1d) ---
// supervisor / proc_lib emit `call_ext erlang:++/2` rather than the bif2
// shape for list concat. erlang:--/2 is added for symmetry.

// logger:* and error_logger:* moved to the real `dreamvm-logging` backend in
// v0.5 B3. The v0.4 no-op stubs (allow/2 -> false, macro_log/* -> ok,
// error_logger:get_format_depth/0 -> unlimited) that lived here are gone; the
// `dreamvm-logging` registry now owns those MFAs and is aggregated into the
// merged BIF table by `dreamvm::build_bif_table`.

// --- io:format / io:fwrite (B.7) ------------------------------------------
// Phoenix logging, OTP crash reports, and ordinary debugging route through
// these. The `_inner` bodies format the term and write to stdout/stderr,
// returning `ok`. See `crate::io_format`.

// --- string / charlist / iolist conversion BIFs (v0.5 Phase 2 gap-fill) ---

// --- code-loading pipeline (v0.5 Phase 2 gap-fill batch 4) ----------------
// Pure (parse + inspect only; no scheduler state). See `crate::stdlib` for
// body documentation and OTP citations.

// --- phash2 (B.6) ---------------------------------------------------------
// The canonical OTP portable hash. Maps, ETS partitioning, and user code
// depend on its exact values. See `crate::phash2`.

// --- term_to_binary / binary_to_term (B.5) --------------------------------
// The external-term-format codec. The conversion + codec live in dreamvm-etf
// (layer 5). See `crate::term_to_binary`.

// --- erlang:binary_part/{2,3} ---------------------------------------------

// --- erlang:binary_to_atom / atom_to_binary -------------------------------

// --- erts_internal:list_to_integer/2 --------------------------------------

// --- erlang:dt_* dynamic-tracing tag BIFs (Phase 5) -----------------------

// --- binary:* (Phase 5 iter 1) --------------------------------------------

// --- math:* shims (v0.5 Phase 5 substrate; see math_mod doc-comment).
// --- re:compile / re:run / re:inspect -------------------------------------

// --- unicode:characters_to_list -------------------------------------------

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
        func: bif_add_shim,
    },
    BifEntry {
        module: "erlang",
        function: "-",
        arity: 2,
        cost: ARITH_COST,
        func: bif_sub_shim,
    },
    // erlang:-/1 -- unary minus (numeric negation). Lives next to its
    // arity-2 sibling so a reader scanning the family sees both.
    BifEntry {
        module: "erlang",
        function: "-",
        arity: 1,
        cost: ARITH_COST,
        func: bif_neg_shim,
    },
    // erlang:+/1 -- unary plus (numeric identity).
    BifEntry {
        module: "erlang",
        function: "+",
        arity: 1,
        cost: ARITH_COST,
        func: bif_unary_plus_shim,
    },
    BifEntry {
        module: "erlang",
        function: "*",
        arity: 2,
        cost: ARITH_COST,
        func: bif_mul_shim,
    },
    BifEntry {
        module: "erlang",
        function: "div",
        arity: 2,
        cost: ARITH_COST,
        func: bif_div_shim,
    },
    BifEntry {
        module: "erlang",
        function: "rem",
        arity: 2,
        cost: ARITH_COST,
        func: bif_rem_shim,
    },
    // --- Bitwise (cost = 2) ---
    BifEntry {
        module: "erlang",
        function: "band",
        arity: 2,
        cost: BITWISE_COST,
        func: bif_band_shim,
    },
    BifEntry {
        module: "erlang",
        function: "bor",
        arity: 2,
        cost: BITWISE_COST,
        func: bif_bor_shim,
    },
    BifEntry {
        module: "erlang",
        function: "bxor",
        arity: 2,
        cost: BITWISE_COST,
        func: bif_bxor_shim,
    },
    BifEntry {
        module: "erlang",
        function: "bnot",
        arity: 1,
        cost: BITWISE_COST,
        func: bif_bnot_shim,
    },
    BifEntry {
        module: "erlang",
        function: "bsl",
        arity: 2,
        cost: BITWISE_COST,
        func: bif_bsl_shim,
    },
    BifEntry {
        module: "erlang",
        function: "bsr",
        arity: 2,
        cost: BITWISE_COST,
        func: bif_bsr_shim,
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
        func: bif_trunc_shim,
    },
    // erlang:round/1 -- round half away from zero, returning an integer.
    // iter 23 surface (gap was holding up gb_sets.beam autoload).
    BifEntry {
        module: "erlang",
        function: "round",
        arity: 1,
        cost: ARITH_COST,
        func: bif_round_shim,
    },
    // iter 44 numeric gap-fill (gap was holding up global.beam autoload).
    BifEntry {
        module: "erlang",
        function: "abs",
        arity: 1,
        cost: ARITH_COST,
        func: bif_abs_shim,
    },
    BifEntry {
        module: "erlang",
        function: "ceil",
        arity: 1,
        cost: ARITH_COST,
        func: bif_ceil_shim,
    },
    BifEntry {
        module: "erlang",
        function: "floor",
        arity: 1,
        cost: ARITH_COST,
        func: bif_floor_shim,
    },
    // erlang:float/1 -- coerce a number to float. Surface from
    // `Elixir.Float.beam`'s `Elixir.Float:parse/1` autoload, and OTP-
    // internal numeric coercion sites.
    BifEntry {
        module: "erlang",
        function: "float",
        arity: 1,
        cost: ARITH_COST,
        func: bif_float_shim,
    },
    // --- Comparison (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "==",
        arity: 2,
        cost: CMP_COST,
        func: bif_eq_shim,
    },
    BifEntry {
        module: "erlang",
        function: "=:=",
        arity: 2,
        cost: CMP_COST,
        func: bif_exact_eq_shim,
    },
    BifEntry {
        module: "erlang",
        function: "<",
        arity: 2,
        cost: CMP_COST,
        func: bif_lt_shim,
    },
    BifEntry {
        module: "erlang",
        function: ">",
        arity: 2,
        cost: CMP_COST,
        func: bif_gt_shim,
    },
    BifEntry {
        module: "erlang",
        function: "=<",
        arity: 2,
        cost: CMP_COST,
        func: bif_lte_shim,
    },
    BifEntry {
        module: "erlang",
        function: ">=",
        arity: 2,
        cost: CMP_COST,
        func: bif_gte_shim,
    },
    BifEntry {
        module: "erlang",
        function: "/=",
        arity: 2,
        cost: CMP_COST,
        func: bif_ne_shim,
    },
    BifEntry {
        module: "erlang",
        function: "=/=",
        arity: 2,
        cost: CMP_COST,
        func: bif_exact_ne_shim,
    },
    // --- Type tests (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "is_integer",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_integer_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_atom",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_atom_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_list",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_list_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_tuple",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_tuple_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_binary",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_binary_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_bitstring",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_bitstring_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_pid",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_pid_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_reference",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_reference_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_port",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_port_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_function",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_function_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_function",
        arity: 2,
        cost: TYPE_TEST_COST,
        func: bif_is_function_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_map",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_map_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_number",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_number_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_float",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_float_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_boolean",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_boolean_shim,
    },
    // --- Exception-raising (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 1,
        cost: EXC_COST,
        func: bif_error_shim,
    },
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 2,
        cost: EXC_COST,
        func: bif_error_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 3,
        cost: EXC_COST,
        func: bif_error_3_shim,
    },
    BifEntry {
        module: "erlang",
        function: "throw",
        arity: 1,
        cost: EXC_COST,
        func: bif_throw_shim,
    },
    BifEntry {
        module: "erlang",
        function: "exit",
        arity: 1,
        cost: EXC_COST,
        func: bif_exit_shim,
    },
    // --- stdlib BIFs needed by OTP gen_server / gen / proc_lib / supervisor ---
    BifEntry {
        module: "erlang",
        function: "hd",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_hd_shim,
    },
    BifEntry {
        module: "erlang",
        function: "tl",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_tl_shim,
    },
    BifEntry {
        module: "erlang",
        function: "length",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_length_shim,
    },
    BifEntry {
        module: "erlang",
        function: "map_size",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_map_size_shim,
    },
    BifEntry {
        module: "erlang",
        function: "element",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_element_shim,
    },
    BifEntry {
        module: "erlang",
        function: "tuple_size",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_tuple_size_shim,
    },
    BifEntry {
        module: "erlang",
        function: "map_get",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_map_get_shim,
    },
    BifEntry {
        module: "erlang",
        function: "is_map_key",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_is_map_key_shim,
    },
    BifEntry {
        module: "erlang",
        function: "max",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_max_shim,
    },
    BifEntry {
        module: "erlang",
        function: "min",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_min_shim,
    },
    BifEntry {
        module: "erlang",
        function: "and",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_and_shim,
    },
    BifEntry {
        module: "erlang",
        function: "or",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_or_shim,
    },
    BifEntry {
        module: "erlang",
        function: "not",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_not_shim,
    },
    BifEntry {
        module: "erlang",
        function: "xor",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_xor_shim,
    },
    BifEntry {
        module: "erlang",
        function: "raise",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_raise_shim,
    },
    BifEntry {
        module: "erlang",
        function: "raise",
        arity: 3,
        cost: STDLIB_COST,
        func: bif_raise_3_shim,
    },
    BifEntry {
        module: "erlang",
        function: "node",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_node_1_shim,
    },
    // --- 0-arity erlang BIFs needed by OTP stdlib modules (G1b) ---
    // erlang:node/0 lives in PROCESS_BIF_REGISTRY (process.rs); it needs
    // the per-Scheduler ProcessTable to answer with the live node name.
    BifEntry {
        module: "erlang",
        function: "nodes",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_nodes_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "nodes",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_nodes_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "nodes",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_nodes_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "yield",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_yield_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "system_flag",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_system_flag_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "make_ref",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_make_ref_0_shim,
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
        func: bif_get_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "put",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_put_2_shim,
    },
    // --- Fun-related BIFs needed by gen_server (G1b) ---
    BifEntry {
        module: "erlang",
        function: "make_fun",
        arity: 3,
        cost: STDLIB_COST,
        func: bif_make_fun_3_shim,
    },
    BifEntry {
        module: "erlang",
        function: "fun_info_mfa",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_fun_info_mfa_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "fun_info",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_fun_info_2_shim,
    },
    // --- Time BIFs needed by proc_lib:stop/3 (G1c) ---
    BifEntry {
        module: "erlang",
        function: "monotonic_time",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_monotonic_time_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "monotonic_time",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_monotonic_time_1_shim,
    },
    // --- Time + unique_integer BIFs needed by Phoenix LiveView mount (B4) ---
    BifEntry {
        module: "erlang",
        function: "system_time",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_system_time_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "system_time",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_system_time_1_shim,
    },
    BifEntry {
        module: "os",
        function: "system_time",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_os_system_time_0_shim,
    },
    BifEntry {
        module: "os",
        function: "system_time",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_os_system_time_1_shim,
    },
    BifEntry {
        module: "os",
        function: "perf_counter",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_os_perf_counter_0_shim,
    },
    BifEntry {
        module: "os",
        function: "perf_counter",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_os_perf_counter_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "posixtime_to_universaltime",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_erlang_posixtime_to_universaltime_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "universaltime_to_localtime",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_erlang_universaltime_to_localtime_1_shim,
    },
    // erlang:ref_to_list/1, pid_to_list/1, port_to_list/1 live in
    // PROCESS_BIF_REGISTRY (process.rs); they need ProcessTable's live
    // local node atom to format the `0` slot correctly for local terms.
    BifEntry {
        module: "erlang",
        function: "pre_loaded",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_erlang_pre_loaded_0_shim,
    },
    BifEntry {
        module: "os",
        function: "getenv",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_os_getenv_1_shim,
    },
    BifEntry {
        module: "os",
        function: "getenv",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_os_getenv_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "time_offset",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_time_offset_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "time_offset",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_time_offset_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "convert_time_unit",
        arity: 3,
        cost: STDLIB_COST,
        func: bif_convert_time_unit_3_shim,
    },
    BifEntry {
        module: "erlang",
        function: "unique_integer",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_unique_integer_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "unique_integer",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_unique_integer_1_shim,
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
        func: bif_counters_new_shim,
    },
    BifEntry {
        module: "counters",
        function: "get",
        arity: 2,
        cost: COUNTERS_COST,
        func: bif_counters_get_shim,
    },
    BifEntry {
        module: "counters",
        function: "add",
        arity: 3,
        cost: COUNTERS_COST,
        func: bif_counters_add_shim,
    },
    BifEntry {
        module: "counters",
        function: "sub",
        arity: 3,
        cost: COUNTERS_COST,
        func: bif_counters_sub_shim,
    },
    BifEntry {
        module: "counters",
        function: "put",
        arity: 3,
        cost: COUNTERS_COST,
        func: bif_counters_put_shim,
    },
    BifEntry {
        module: "counters",
        function: "info",
        arity: 1,
        cost: COUNTERS_COST,
        func: bif_counters_info_shim,
    },
    // --- list operators surfaced as call_ext targets (G1d) ---
    BifEntry {
        module: "erlang",
        function: "++",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_append_op_shim,
    },
    BifEntry {
        module: "erlang",
        function: "--",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_subtract_op_shim,
    },
    // logger:* and error_logger:* now live in the real `dreamvm-logging`
    // backend (v0.5 B3) and are aggregated by `dreamvm::build_bif_table`. The
    // v0.4 no-op stubs that were registered here are removed.
    BifEntry {
        module: "erlang",
        function: "tuple_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_tuple_to_list_shim,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_tuple",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_list_to_tuple_shim,
    },
    BifEntry {
        module: "erlang",
        function: "size",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_size_shim,
    },
    BifEntry {
        module: "erlang",
        function: "byte_size",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_byte_size_shim,
    },
    BifEntry {
        module: "erlang",
        function: "bit_size",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_bit_size_shim,
    },
    // --- phash2 (B.6) ---
    // BEAM-exact portable term hash. See `crate::phash2`.
    BifEntry {
        module: "erlang",
        function: "phash2",
        arity: 1,
        cost: PHASH2_COST,
        func: bif_phash2_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "phash2",
        arity: 2,
        cost: PHASH2_COST,
        func: bif_phash2_2_shim,
    },
    // --- io:format / io:fwrite (B.7) ---
    // The whole `io:` module was undef before v0.4. These cover the formatting
    // surface that Phoenix logging, crash reports, and debugging exercise.
    BifEntry {
        module: "io",
        function: "format",
        arity: 1,
        cost: IO_FORMAT_COST,
        func: bif_io_format_1_shim,
    },
    BifEntry {
        module: "io",
        function: "format",
        arity: 2,
        cost: IO_FORMAT_COST,
        func: bif_io_format_2_shim,
    },
    BifEntry {
        module: "io",
        function: "format",
        arity: 3,
        cost: IO_FORMAT_COST,
        func: bif_io_format_3_shim,
    },
    BifEntry {
        module: "io",
        function: "fwrite",
        arity: 1,
        cost: IO_FORMAT_COST,
        func: bif_io_fwrite_1_shim,
    },
    BifEntry {
        module: "io",
        function: "fwrite",
        arity: 2,
        cost: IO_FORMAT_COST,
        func: bif_io_fwrite_2_shim,
    },
    BifEntry {
        module: "io",
        function: "fwrite",
        arity: 3,
        cost: IO_FORMAT_COST,
        func: bif_io_fwrite_3_shim,
    },
    BifEntry {
        module: "io",
        function: "put_chars",
        arity: 1,
        cost: IO_FORMAT_COST,
        func: bif_io_put_chars_1_shim,
    },
    BifEntry {
        module: "io",
        function: "put_chars",
        arity: 2,
        cost: IO_FORMAT_COST,
        func: bif_io_put_chars_2_shim,
    },
    BifEntry {
        module: "io",
        function: "put_chars",
        arity: 3,
        cost: IO_FORMAT_COST,
        func: bif_io_put_chars_3_shim,
    },
    BifEntry {
        module: "io",
        function: "printable_range",
        arity: 0,
        cost: IO_FORMAT_COST,
        func: bif_io_printable_range_0_shim,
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
        func: bif_prim_tty_isatty_shim,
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
        func: bif_term_to_binary_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "term_to_binary",
        arity: 2,
        cost: TERM_TO_BINARY_COST,
        func: bif_term_to_binary_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_term",
        arity: 1,
        cost: TERM_TO_BINARY_COST,
        func: bif_binary_to_term_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_term",
        arity: 2,
        cost: TERM_TO_BINARY_COST,
        func: bif_binary_to_term_2_shim,
    },
    // --- string / charlist / iolist / NIF-sentinel BIFs (v0.5 Phase 2) ---
    // OTP bootstrap paths exercise these on the very first module load.
    // See `crate::stdlib` for body documentation.
    BifEntry {
        module: "erlang",
        function: "atom_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_atom_to_list_shim,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_atom",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_list_to_atom_shim,
    },
    BifEntry {
        module: "erlang",
        function: "integer_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_integer_to_list_shim,
    },
    BifEntry {
        module: "erlang",
        function: "integer_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_integer_to_binary_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "integer_to_binary",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_integer_to_binary_2_shim,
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
        func: bif_float_to_binary_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "float_to_binary",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_float_to_binary_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "float_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_float_to_list_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "float_to_list",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_float_to_list_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_float",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_list_to_float_1_shim,
    },
    // --- binary_to_integer/{1,2} (BEAM-compat bug close-out).
    BifEntry {
        module: "erlang",
        function: "binary_to_integer",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_binary_to_integer_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_integer",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_binary_to_integer_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "iolist_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_iolist_to_binary_shim,
    },
    BifEntry {
        module: "erlang",
        function: "list_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_list_to_binary_shim,
    },
    BifEntry {
        module: "erlang",
        function: "iolist_size",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_iolist_size_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_list",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_binary_to_list_shim,
    },
    BifEntry {
        module: "erlang",
        function: "display",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_display_shim,
    },
    BifEntry {
        module: "erlang",
        function: "display_string",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_display_string_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "nif_error",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_nif_error_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "nif_error",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_nif_error_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "load_nif",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_load_nif_2_shim,
    },
    // --- code-loading pipeline (v0.5 Phase 2 gap-fill batch 4) ---
    // See `crate::stdlib` for body documentation and OTP citations.
    BifEntry {
        module: "erlang",
        function: "prepare_loading",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_prepare_loading_shim,
    },
    BifEntry {
        module: "erlang",
        function: "has_prepared_code_on_load",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_has_prepared_code_on_load_shim,
    },
    // --- erlang:binary_part/{2,3} (v0.5 Phase 4 iter 51) ---
    BifEntry {
        module: "erlang",
        function: "binary_part",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_binary_part_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_part",
        arity: 3,
        cost: STDLIB_COST,
        func: bif_binary_part_3_shim,
    },
    // --- erlang:binary_to_atom / atom_to_binary (v0.5 Phase 4 iter 53) ---
    BifEntry {
        module: "erlang",
        function: "binary_to_atom",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_binary_to_atom_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_atom",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_binary_to_atom_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_existing_atom",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_binary_to_existing_atom_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "binary_to_existing_atom",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_binary_to_existing_atom_2_shim,
    },
    BifEntry {
        module: "erlang",
        function: "atom_to_binary",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_atom_to_binary_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "atom_to_binary",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_atom_to_binary_2_shim,
    },
    // --- erts_internal:list_to_integer/2 (v0.5 Phase 4 iter 48) ---
    // Helper BIF behind `string:list_to_integer/1`. OTP source:
    // `erts/preloaded/src/erts_internal.erl:1119` (NIF stub).
    BifEntry {
        module: "erts_internal",
        function: "list_to_integer",
        arity: 2,
        cost: STDLIB_COST,
        func: bif_erts_internal_list_to_integer_shim,
    },
    // --- erlang:dt_* dynamic-tracing tags (v0.5 Phase 5) ---
    BifEntry {
        module: "erlang",
        function: "dt_get_tag",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_dt_get_tag_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "dt_get_tag_data",
        arity: 0,
        cost: STDLIB_COST,
        func: bif_dt_get_tag_data_0_shim,
    },
    BifEntry {
        module: "erlang",
        function: "dt_put_tag",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_dt_put_tag_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "dt_restore_tag",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_dt_restore_tag_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "dt_spread_tag",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_dt_spread_tag_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "dt_prepend_vm_tag_data",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_dt_prepend_vm_tag_data_1_shim,
    },
    BifEntry {
        module: "erlang",
        function: "dt_append_vm_tag_data",
        arity: 1,
        cost: STDLIB_COST,
        func: bif_dt_append_vm_tag_data_1_shim,
    },
    // --- binary:* (v0.5 Phase 5) ---
    BifEntry {
        module: "binary",
        function: "split",
        arity: 2,
        cost: BINARY_COST,
        func: bif_binary_split_2_shim,
    },
    BifEntry {
        module: "binary",
        function: "split",
        arity: 3,
        cost: BINARY_COST,
        func: bif_binary_split_3_shim,
    },
    BifEntry {
        module: "binary",
        function: "match",
        arity: 2,
        cost: BINARY_COST,
        func: bif_binary_match_2_shim,
    },
    BifEntry {
        module: "binary",
        function: "match",
        arity: 3,
        cost: BINARY_COST,
        func: bif_binary_match_3_shim,
    },
    BifEntry {
        module: "binary",
        function: "matches",
        arity: 2,
        cost: BINARY_COST,
        func: bif_binary_matches_2_shim,
    },
    BifEntry {
        module: "binary",
        function: "matches",
        arity: 3,
        cost: BINARY_COST,
        func: bif_binary_matches_3_shim,
    },
    BifEntry {
        module: "binary",
        function: "copy",
        arity: 1,
        cost: BINARY_COST,
        func: bif_binary_copy_1_shim,
    },
    BifEntry {
        module: "binary",
        function: "copy",
        arity: 2,
        cost: BINARY_COST,
        func: bif_binary_copy_2_shim,
    },
    BifEntry {
        module: "binary",
        function: "bin_to_list",
        arity: 1,
        cost: BINARY_COST,
        func: bif_binary_bin_to_list_1_shim,
    },
    BifEntry {
        module: "binary",
        function: "part",
        arity: 2,
        cost: BINARY_COST,
        func: bif_binary_part_mod_2_shim,
    },
    BifEntry {
        module: "binary",
        function: "part",
        arity: 3,
        cost: BINARY_COST,
        func: bif_binary_part_mod_3_shim,
    },
    BifEntry {
        module: "binary",
        function: "first",
        arity: 1,
        cost: BINARY_COST,
        func: bif_binary_first_1_shim,
    },
    BifEntry {
        module: "binary",
        function: "last",
        arity: 1,
        cost: BINARY_COST,
        func: bif_binary_last_1_shim,
    },
    BifEntry {
        module: "binary",
        function: "at",
        arity: 2,
        cost: BINARY_COST,
        func: bif_binary_at_2_shim,
    },
    BifEntry {
        module: "binary",
        function: "longest_common_prefix",
        arity: 1,
        cost: BINARY_COST,
        func: bif_binary_longest_common_prefix_1_shim,
    },
    BifEntry {
        module: "binary",
        function: "compile_pattern",
        arity: 1,
        cost: BINARY_COST,
        func: bif_binary_compile_pattern_1_shim,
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
        func: bif_re_compile_1_shim,
    },
    BifEntry {
        module: "re",
        function: "compile",
        arity: 2,
        cost: RE_COST,
        func: bif_re_compile_2_shim,
    },
    BifEntry {
        module: "re",
        function: "run",
        arity: 2,
        cost: RE_COST,
        func: bif_re_run_2_shim,
    },
    BifEntry {
        module: "re",
        function: "run",
        arity: 3,
        cost: RE_COST,
        func: bif_re_run_3_shim,
    },
    BifEntry {
        module: "re",
        function: "inspect",
        arity: 2,
        cost: RE_COST,
        func: bif_re_inspect_2_shim,
    },
    BifEntry {
        module: "re",
        function: "import",
        arity: 1,
        cost: RE_COST,
        func: bif_re_import_1_shim,
    },
    // rand:seed / rand:uniform live in PROCESS_BIF_REGISTRY -- state is
    // per-process (see crate::rand_mod and `Process::rand_state`).
    // --- unicode:characters_to_list (v0.5 Phase 4 iter 48) ---
    // Native chardata->codepoint flattening. Short-circuits the
    // `unicode.beam` wrappers whose bodies are NIF stubs that would
    // otherwise raise undef on Elixir's `string:to_integer/1` boot path.
    BifEntry {
        module: "unicode",
        function: "characters_to_list",
        arity: 1,
        cost: UNICODE_COST,
        func: bif_characters_to_list_1_shim,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_list",
        arity: 2,
        cost: UNICODE_COST,
        func: bif_characters_to_list_2_shim,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_binary",
        arity: 1,
        cost: UNICODE_COST,
        func: bif_characters_to_binary_1_shim,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_binary",
        arity: 2,
        cost: UNICODE_COST,
        func: bif_characters_to_binary_2_shim,
    },
    BifEntry {
        module: "unicode",
        function: "characters_to_binary",
        arity: 3,
        cost: UNICODE_COST,
        func: bif_characters_to_binary_3_shim,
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
        func: bif_math_sin_1_shim,
    },
    BifEntry {
        module: "math",
        function: "cos",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_cos_1_shim,
    },
    BifEntry {
        module: "math",
        function: "tan",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_tan_1_shim,
    },
    BifEntry {
        module: "math",
        function: "asin",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_asin_1_shim,
    },
    BifEntry {
        module: "math",
        function: "acos",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_acos_1_shim,
    },
    BifEntry {
        module: "math",
        function: "atan",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_atan_1_shim,
    },
    BifEntry {
        module: "math",
        function: "atan2",
        arity: 2,
        cost: MATH_COST,
        func: bif_math_atan2_2_shim,
    },
    BifEntry {
        module: "math",
        function: "sinh",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_sinh_1_shim,
    },
    BifEntry {
        module: "math",
        function: "cosh",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_cosh_1_shim,
    },
    BifEntry {
        module: "math",
        function: "tanh",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_tanh_1_shim,
    },
    BifEntry {
        module: "math",
        function: "asinh",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_asinh_1_shim,
    },
    BifEntry {
        module: "math",
        function: "acosh",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_acosh_1_shim,
    },
    BifEntry {
        module: "math",
        function: "atanh",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_atanh_1_shim,
    },
    BifEntry {
        module: "math",
        function: "exp",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_exp_1_shim,
    },
    BifEntry {
        module: "math",
        function: "log",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_log_1_shim,
    },
    BifEntry {
        module: "math",
        function: "log2",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_log2_1_shim,
    },
    BifEntry {
        module: "math",
        function: "log10",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_log10_1_shim,
    },
    BifEntry {
        module: "math",
        function: "pow",
        arity: 2,
        cost: MATH_COST,
        func: bif_math_pow_2_shim,
    },
    BifEntry {
        module: "math",
        function: "sqrt",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_sqrt_1_shim,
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
        func: bif_math_erf_1_shim,
    },
    BifEntry {
        module: "math",
        function: "erfc",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_erfc_1_shim,
    },
    BifEntry {
        module: "math",
        function: "ceil",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_ceil_1_shim,
    },
    BifEntry {
        module: "math",
        function: "floor",
        arity: 1,
        cost: MATH_COST,
        func: bif_math_floor_1_shim,
    },
    BifEntry {
        module: "math",
        function: "fmod",
        arity: 2,
        cost: MATH_COST,
        func: bif_math_fmod_2_shim,
    },
    // --- erlang:decode_packet/3 (v0.5 Phase 6.3) ---
    // Bandit's HTTP/1.1 socket reader uses :http_bin + :httph_bin to
    // parse request lines and headers; OTP exposes this only as a NIF, so
    // DREAM ships a native parser. See `decode_packet.rs`.
    BifEntry {
        module: "erlang",
        function: "decode_packet",
        arity: 3,
        cost: DECODE_PACKET_COST,
        func: bif_decode_packet_3_shim,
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
/// Base index for process-BIF sentinel [`BifRef`] values.
///
/// Process BIFs registered via [`BifTable::extend_process_bif_resolver`] are
/// assigned indices in the range
/// `[PROCESS_BIF_SENTINEL_BASE, PROCESS_BIF_SENTINEL_BASE + N)`.
/// These indices are placed in a separate lookup map that
/// [`BifTable::resolve_bif`] consults but [`BifTable::lookup`] does NOT.
/// This keeps the runtime dispatch path (scheduler, interpreter call_ext
/// intercept) unchanged while giving the IR lowerer a non-`None` result.
///
/// If dispatch of a sentinel index is ever attempted (e.g. via a future
/// `gc_bif*` opcode for a process BIF), `BifTable::dispatch` panics with a
/// diagnostic.
pub(crate) const PROCESS_BIF_SENTINEL_BASE: u32 = u32::MAX / 2;

/// BIF dispatch table built from [`BIF_REGISTRY`] (the registered `erlang:*`
/// BIFs) plus any additional entries registered at VM startup via
/// [`BifTable::extend`].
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
    /// Resolver-only index for process-context BIFs.
    ///
    /// Not consulted by [`BifTable::lookup`] (runtime dispatch); only by
    /// [`BifTable::resolve_bif`] (IR lowering). Indices are in the sentinel
    /// range starting at [`PROCESS_BIF_SENTINEL_BASE`].
    process_resolver: HashMap<(String, String, u32), BifRef>,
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
            process_resolver: HashMap::new(),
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
    ///
    /// Panics with a descriptive diagnostic if `bif` is a process-BIF
    /// sentinel (index >= [`PROCESS_BIF_SENTINEL_BASE`]): those BIFs require
    /// `ProcessTable` access and must be dispatched via the
    /// `ProcessBifCtx` path, not the `BifFn` path.
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::BifReturn, Exception> {
        let idx = bif.index() as usize;
        if bif.index() >= PROCESS_BIF_SENTINEL_BASE {
            panic!(
                "BifRef({}) is a process-BIF sentinel -- a process-context BIF was dispatched \
                 through the BifFn path, which has no ProcessTable access. OTP should never \
                 emit gc_bif*/bif1/bif2 for process-aware BIFs (they arrive via call_ext and \
                 are routed through ProcessBifCtx). This is an IR-lowering or OTP-version bug.",
                bif.index()
            );
        }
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

    /// Populate the resolver-only index for process-context BIFs.
    ///
    /// After this call, [`BifTable::resolve_bif`] returns `Some(BifRef)` for
    /// every MFA in [`crate::process::PROCESS_BIF_REGISTRY`]. The returned
    /// [`BifRef`] values use sentinel indices (>= [`PROCESS_BIF_SENTINEL_BASE`])
    /// that are outside the normal dispatch range.
    ///
    /// **This does NOT touch the runtime dispatch path.** [`BifTable::lookup`]
    /// is unchanged; the interpreter's `static_bif_ref` lookup still returns
    /// `None` for process BIFs, leaving the `ProcessBifCtx` fallback chain
    /// intact.
    ///
    /// **Why resolver stubs, not real entries.** Process BIFs require `&Pid`
    /// and `&mut ProcessTable` context that the `BifFn` signature
    /// (`fn(&[Term]) -> Result<BifReturn, Exception>`) cannot carry. OTP never
    /// emits `gc_bif*` / `bif1` / `bif2` for process-context BIFs (they
    /// arrive via `call_ext` and are intercepted by `ProcessBifCtx`). If a
    /// future OTP version changes that, [`BifTable::dispatch`] detects the
    /// sentinel index and panics with a diagnostic rather than silently
    /// corrupting state.
    ///
    /// Must be called at most once; panics in debug builds on duplicate MFA.
    pub fn extend_process_bif_resolver(&mut self) {
        for (offset, entry) in crate::process::PROCESS_BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let sentinel = BifRef::new(PROCESS_BIF_SENTINEL_BASE + offset as u32);
            debug_assert!(
                !self.process_resolver.contains_key(&key),
                "duplicate process BIF resolver entry for {}:{}/{}",
                entry.module,
                entry.function,
                entry.arity,
            );
            self.process_resolver.insert(key, sentinel);
        }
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
    /// Resolve an MFA to a [`BifRef`] at IR-lowering time.
    ///
    /// Checks the runtime dispatch table first (`by_mfa`: static +
    /// ext BIFs). If not found there, checks the resolver-only index
    /// populated by [`BifTable::extend_process_bif_resolver`] for
    /// process-context BIFs.
    ///
    /// The sentinel [`BifRef`] values returned for process BIFs are
    /// valid at lowering time; if ever dispatched at runtime via the
    /// `BifFn` path, [`BifTable::dispatch`] panics with a diagnostic.
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
            .or_else(|| {
                let key = (
                    module.as_str().to_string(),
                    function.as_str().to_string(),
                    arity,
                );
                self.process_resolver.get(&key).copied()
            })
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

    fn dummy_bif(args: &[Term]) -> Result<dreamvm_error::BifReturn, dreamvm_error::Exception> {
        Ok(dreamvm_error::BifReturn::Term(
            args.first().cloned().unwrap_or(Term::from(0i64)),
        ))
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
        let bif_return = table
            .dispatch(bif_ref, std::slice::from_ref(&arg))
            .expect("dispatch must not error");
        let result = match bif_return {
            dreamvm_error::BifReturn::Term(t) => t,
            _ => panic!("expected BifReturn::Term from dummy_bif"),
        };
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

    // -----------------------------------------------------------------------
    // extend_process_bif_resolver: process BIF sentinel indices are
    // resolvable via resolve_bif but NOT via lookup (runtime dispatch path)
    // -----------------------------------------------------------------------

    fn atom(s: &str) -> erly_symbols::Atom {
        erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    #[test]
    fn extend_process_bif_resolver_makes_process_bif_resolvable_via_resolve_bif() {
        // After extend_process_bif_resolver, resolve_bif returns Some for
        // erlang:self/0. This closes the latent IrError::UnknownBif gap
        // described in the BifTable::resolve_bif backlog entry.
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let bif_ref = table.resolve_bif(&atom("erlang"), &atom("self"), 0);
        assert!(
            bif_ref.is_some(),
            "erlang:self/0 must resolve via resolve_bif after extend_process_bif_resolver"
        );
    }

    #[test]
    fn extend_process_bif_resolver_does_not_affect_lookup() {
        // The runtime dispatch path (BifTable::lookup) must NOT return Some
        // for process BIFs -- that would bypass ProcessBifCtx and dispatch
        // the sentinel through BifFn, which panics.
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let bif_ref = table.lookup("erlang", "self", 0);
        assert!(
            bif_ref.is_none(),
            "erlang:self/0 must NOT appear in lookup() -- runtime dispatch goes via ProcessBifCtx"
        );
    }

    #[test]
    fn extend_process_bif_resolver_sentinel_index_is_in_sentinel_range() {
        // Sentinel BifRef indices must be >= PROCESS_BIF_SENTINEL_BASE so
        // BifTable::dispatch detects and panics on them if ever called.
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        let bif_ref = table
            .resolve_bif(&atom("erlang"), &atom("self"), 0)
            .expect("erlang:self/0 must resolve");
        assert!(
            bif_ref.index() >= super::PROCESS_BIF_SENTINEL_BASE,
            "process BIF sentinel BifRef index {} must be >= PROCESS_BIF_SENTINEL_BASE {}",
            bif_ref.index(),
            super::PROCESS_BIF_SENTINEL_BASE,
        );
    }

    #[test]
    fn extend_process_bif_resolver_covers_representative_mfas() {
        // Spot-check representative process BIFs via the resolver path.
        use dreamvm_term::BifResolver;
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        for (m, f, a) in [
            ("erlang", "self", 0),
            ("erlang", "node", 0),
            ("erlang", "send", 2),
            ("erlang", "spawn", 3),
            ("erlang", "spawn_link", 3),
            ("erlang", "exit", 2),
            ("erlang", "monitor", 2),
            ("erlang", "link", 1),
            ("erlang", "whereis", 1),
        ] {
            assert!(
                table.resolve_bif(&atom(m), &atom(f), a).is_some(),
                "{m}:{f}/{a} must resolve via resolve_bif after extend_process_bif_resolver"
            );
        }
    }

    #[test]
    fn extend_process_bif_resolver_total_len_is_unchanged() {
        // extend_process_bif_resolver must not alter total_len() (no ext entries
        // are added -- only the resolver-only map is populated).
        let mut table = BifTable::new();
        let before = table.total_len();
        table.extend_process_bif_resolver();
        let after = table.total_len();
        assert_eq!(
            before, after,
            "total_len must not change after extend_process_bif_resolver (resolver-only)"
        );
    }
}

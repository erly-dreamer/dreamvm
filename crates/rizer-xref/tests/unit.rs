//! Unit tests for rizer-xref helpers.
//!
//! Tests BIF detection, XrefError display, and analyze() edge cases.
//! Deprecated attribute parsing is unit-tested inside src/deprecated.rs
//! (needs pub(crate) access) and integration-tested via analyze() in
//! tests/fixtures.rs.

use rizer_symbols::Atom;
use rizer_xref::bif::is_bif;
use rizer_xref::{LibraryModule, XrefError, analyze};

fn atom(s: &str) -> Atom {
    s.parse().unwrap()
}

// ---------------------------------------------------------------------------
// is_bif
// ---------------------------------------------------------------------------

#[test]
fn is_bif_atom_to_list_is_bif() {
    assert!(is_bif("erlang", "atom_to_list", 1));
}

#[test]
fn is_bif_length_is_bif() {
    assert!(is_bif("erlang", "length", 1));
}

#[test]
fn is_bif_apply_2_is_bif() {
    assert!(is_bif("erlang", "apply", 2));
}

#[test]
fn is_bif_apply_3_is_bif() {
    assert!(is_bif("erlang", "apply", 3));
}

#[test]
fn is_bif_spawn_link_3_is_bif() {
    assert!(is_bif("erlang", "spawn_link", 3));
}

#[test]
fn is_bif_is_integer_is_bif() {
    assert!(is_bif("erlang", "is_integer", 1));
}

#[test]
fn is_bif_make_ref_is_bif() {
    assert!(is_bif("erlang", "make_ref", 0));
}

#[test]
fn is_bif_self_is_bif() {
    assert!(is_bif("erlang", "self", 0));
}

#[test]
fn is_bif_error_1_is_bif() {
    assert!(is_bif("erlang", "error", 1));
}

#[test]
fn is_bif_nif_error_1_is_bif() {
    assert!(is_bif("erlang", "nif_error", 1));
}

#[test]
fn is_bif_throw_1_is_bif() {
    assert!(is_bif("erlang", "throw", 1));
}

#[test]
fn is_bif_put_2_is_bif() {
    assert!(is_bif("erlang", "put", 2));
}

#[test]
fn is_bif_get_0_is_bif() {
    assert!(is_bif("erlang", "get", 0));
}

#[test]
fn is_bif_get_1_is_bif() {
    assert!(is_bif("erlang", "get", 1));
}

#[test]
fn is_bif_process_flag_2_is_bif() {
    assert!(is_bif("erlang", "process_flag", 2));
}

#[test]
fn is_bif_process_info_1_is_bif() {
    assert!(is_bif("erlang", "process_info", 1));
}

#[test]
fn is_bif_process_info_2_is_bif() {
    assert!(is_bif("erlang", "process_info", 2));
}

#[test]
fn is_bif_xref_demo_util_double_not_bif() {
    assert!(!is_bif("xref_demo_util", "double", 1));
}

#[test]
fn is_bif_lists_reverse_not_bif() {
    // lists:reverse/1 is NOT a BIF (only lists:reverse/2 is per bif.tab).
    assert!(!is_bif("lists", "reverse", 1));
}

#[test]
fn is_bif_lists_reverse_2_is_bif() {
    // lists:reverse/2 is in bif.tab.
    assert!(is_bif("lists", "reverse", 2));
}

#[test]
fn is_bif_ets_insert_is_bif() {
    assert!(is_bif("ets", "insert", 2));
}

#[test]
fn is_bif_ets_lookup_is_bif() {
    assert!(is_bif("ets", "lookup", 2));
}

#[test]
fn is_bif_maps_get_is_bif() {
    assert!(is_bif("maps", "get", 2));
}

#[test]
fn is_bif_maps_put_is_bif() {
    assert!(is_bif("maps", "put", 3));
}

#[test]
fn is_bif_math_sqrt_is_bif() {
    assert!(is_bif("math", "sqrt", 1));
}

#[test]
fn is_bif_math_pow_is_bif() {
    assert!(is_bif("math", "pow", 2));
}

#[test]
fn is_bif_binary_split_is_bif() {
    assert!(is_bif("binary", "split", 2));
}

#[test]
fn is_bif_os_timestamp_is_bif() {
    assert!(is_bif("os", "timestamp", 0));
}

#[test]
fn is_bif_persistent_term_get_is_bif() {
    assert!(is_bif("persistent_term", "get", 1));
}

#[test]
fn is_bif_unicode_characters_to_binary_is_bif() {
    assert!(is_bif("unicode", "characters_to_binary", 2));
}

#[test]
fn is_bif_wrong_arity_not_bif() {
    // atom_to_list/1 is a BIF; atom_to_list/2 is not.
    assert!(!is_bif("erlang", "atom_to_list", 2));
}

// --- newly added erlang BIFs ---

#[test]
fn is_bif_ceil_is_bif() {
    assert!(is_bif("erlang", "ceil", 1));
}

#[test]
fn is_bif_floor_is_bif() {
    assert!(is_bif("erlang", "floor", 1));
}

#[test]
fn is_bif_alias_1_is_bif() {
    assert!(is_bif("erlang", "alias", 1));
}

#[test]
fn is_bif_unalias_1_is_bif() {
    assert!(is_bif("erlang", "unalias", 1));
}

#[test]
fn is_bif_binary_to_existing_atom_2_is_bif() {
    assert!(is_bif("erlang", "binary_to_existing_atom", 2));
}

#[test]
fn is_bif_function_exported_3_is_bif() {
    assert!(is_bif("erlang", "function_exported", 3));
}

#[test]
fn is_bif_statistics_1_is_bif() {
    assert!(is_bif("erlang", "statistics", 1));
}

#[test]
fn is_bif_processes_0_is_bif() {
    assert!(is_bif("erlang", "processes", 0));
}

#[test]
fn is_bif_decode_packet_3_is_bif() {
    assert!(is_bif("erlang", "decode_packet", 3));
}

#[test]
fn is_bif_term_to_iovec_1_is_bif() {
    assert!(is_bif("erlang", "term_to_iovec", 1));
}

#[test]
fn is_bif_iolist_to_iovec_1_is_bif() {
    assert!(is_bif("erlang", "iolist_to_iovec", 1));
}

#[test]
fn is_bif_list_to_bitstring_1_is_bif() {
    assert!(is_bif("erlang", "list_to_bitstring", 1));
}

#[test]
fn is_bif_bitstring_to_list_1_is_bif() {
    assert!(is_bif("erlang", "bitstring_to_list", 1));
}

// --- erts_internal arity fix and new entries ---

#[test]
fn is_bif_erts_internal_create_dist_channel_3_is_bif() {
    // arity is 3 per bif.tab; the old table had 4 (wrong)
    assert!(is_bif("erts_internal", "create_dist_channel", 3));
}

#[test]
fn is_bif_erts_internal_create_dist_channel_4_not_bif() {
    // arity 4 was wrong; must not be recognised
    assert!(!is_bif("erts_internal", "create_dist_channel", 4));
}

#[test]
fn is_bif_erts_internal_counters_new_1_is_bif() {
    assert!(is_bif("erts_internal", "counters_new", 1));
}

#[test]
fn is_bif_erts_internal_atomics_new_2_is_bif() {
    assert!(is_bif("erts_internal", "atomics_new", 2));
}

#[test]
fn is_bif_erts_internal_trace_3_is_bif() {
    assert!(is_bif("erts_internal", "trace", 3));
}

// --- erts_debug arity fix and corrections ---

#[test]
fn is_bif_erts_debug_copy_shared_2_is_bif() {
    // arity is 2 per bif.tab; the old table had 1 (wrong)
    assert!(is_bif("erts_debug", "copy_shared", 2));
}

#[test]
fn is_bif_erts_debug_copy_shared_1_not_bif() {
    // arity 1 was wrong; must not be recognised
    assert!(!is_bif("erts_debug", "copy_shared", 1));
}

#[test]
fn is_bif_erts_debug_dirty_cpu_2_is_bif() {
    assert!(is_bif("erts_debug", "dirty_cpu", 2));
}

#[test]
fn is_bif_erts_debug_lcnt_collect_0_is_bif() {
    assert!(is_bif("erts_debug", "lcnt_collect", 0));
}

#[test]
fn is_bif_erts_debug_unaligned_bitstring_2_is_bif() {
    assert!(is_bif("erts_debug", "unaligned_bitstring", 2));
}

// --- erts_debug non-BIF functions that were wrongly in the old table ---

#[test]
fn is_bif_erts_debug_dump_links_1_not_bif() {
    // dump_links/1 is a regular Erlang function in erts_debug.erl, not a native BIF
    assert!(!is_bif("erts_debug", "dump_links", 1));
}

#[test]
fn is_bif_erts_debug_size_1_not_bif() {
    // size/1 is implemented in Erlang in erts_debug.erl, not a native BIF
    assert!(!is_bif("erts_debug", "size", 1));
}

// ---------------------------------------------------------------------------
// XrefError display
// ---------------------------------------------------------------------------

#[test]
fn xref_error_missing_chunk_display() {
    let e = XrefError::MissingChunk {
        module: atom("foo"),
        chunk: *b"ExpT",
    };
    let s = e.to_string();
    assert!(s.contains("foo"), "expected 'foo' in '{s}'");
    assert!(s.contains("ExpT"), "expected 'ExpT' in '{s}'");
}

#[test]
fn xref_error_duplicate_export_display() {
    let e = XrefError::DuplicateExport {
        module: atom("foo"),
        function: atom("bar"),
        arity: 1,
    };
    let s = e.to_string();
    assert!(s.contains("foo"), "expected 'foo' in '{s}'");
    assert!(s.contains("bar"), "expected 'bar' in '{s}'");
    assert!(s.contains('1'), "expected '1' in '{s}'");
}

#[test]
fn xref_error_bad_deprecated_display() {
    let e = XrefError::BadDeprecatedAttribute {
        module: atom("foo"),
        detail: "test detail".to_string(),
    };
    let s = e.to_string();
    assert!(s.contains("foo"), "expected 'foo' in '{s}'");
    assert!(s.contains("test detail"), "expected 'test detail' in '{s}'");
}

#[test]
fn xref_error_malformed_attr_chunk_display() {
    let e = XrefError::MalformedAttrChunk {
        module: atom("foo"),
        detail: "ETF decode failed".to_string(),
    };
    let s = e.to_string();
    assert!(s.contains("foo"), "expected 'foo' in '{s}'");
    assert!(s.contains("ETF decode failed"), "expected detail in '{s}'");
}

// ---------------------------------------------------------------------------
// analyze() -- edge cases
// ---------------------------------------------------------------------------

#[test]
fn analyze_empty_modules_returns_empty_report() {
    let report = analyze(&[], &[]).expect("analyze with no modules should succeed");
    assert!(report.undefined_functions.is_empty());
    assert!(report.unused_exports.is_empty());
    assert!(report.deprecated_functions.is_empty());
    assert!(report.module_call_graph.is_empty());
}

#[test]
fn analyze_empty_modules_with_libraries_returns_empty_report() {
    let lib = LibraryModule {
        name: atom("lists"),
        exports: vec![rizer_xref::FunctionId {
            module: atom("lists"),
            function: atom("reverse"),
            arity: 1,
        }],
    };
    let report = analyze(&[], &[lib]).expect("analyze with library but no modules should succeed");
    assert!(report.undefined_functions.is_empty());
    assert!(report.unused_exports.is_empty());
    assert!(report.deprecated_functions.is_empty());
    assert!(report.module_call_graph.is_empty());
}

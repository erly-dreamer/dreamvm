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

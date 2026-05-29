//! Tests for `BifTable`: lookup by MFA, entry retrieval, and dispatch.
//!
//! Coverage:
//! - `BifTable::lookup` returns the correct `BifRef` for each of the core BIFs.
//! - `BifTable::entry` resolves a `BifRef` to the correct `BifEntry`.
//! - `BifTable::dispatch` invokes the right BIF body.
//! - `BifTable::lookup` returns `None` for an unregistered MFA.
//! - All registry entries are reachable.

mod mock_interner;

use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable};
use dreamvm_error::Class;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

// ---------------------------------------------------------------------------
// Lookup tests
// ---------------------------------------------------------------------------

#[test]
fn lookup_core_bifs_returns_some() {
    let table = BifTable::new();
    let expected_mfas: &[(&str, &str, u32)] = &[
        ("erlang", "+", 2),
        ("erlang", "-", 2),
        ("erlang", "*", 2),
        ("erlang", "div", 2),
        ("erlang", "rem", 2),
        ("erlang", "==", 2),
        ("erlang", "=:=", 2),
        ("erlang", "<", 2),
        ("erlang", ">", 2),
        ("erlang", "=<", 2),
        ("erlang", ">=", 2),
        ("erlang", "/=", 2),
        ("erlang", "=/=", 2),
        ("erlang", "is_integer", 1),
        ("erlang", "is_atom", 1),
        ("erlang", "error", 1),
        ("erlang", "throw", 1),
        ("erlang", "exit", 1),
    ];
    for (module, function, arity) in expected_mfas {
        assert!(
            table.lookup(module, function, *arity).is_some(),
            "expected BIF {module}:{function}/{arity} in table"
        );
    }
}

#[test]
fn lookup_returns_none_for_unregistered_mfa() {
    let table = BifTable::new();
    assert!(table.lookup("erlang", "not_a_bif", 0).is_none());
    assert!(table.lookup("lists", "+", 2).is_none());
    assert!(table.lookup("erlang", "+", 1).is_none()); // wrong arity
}

#[test]
fn lookup_add_returns_consistent_bif_ref() {
    let table = BifTable::new();
    let ref1 = table.lookup("erlang", "+", 2).unwrap();
    let ref2 = table.lookup("erlang", "+", 2).unwrap();
    assert_eq!(
        ref1, ref2,
        "repeated lookup of same MFA must return same BifRef"
    );
}

// ---------------------------------------------------------------------------
// Entry retrieval tests
// ---------------------------------------------------------------------------

#[test]
fn entry_resolves_add_bif_ref() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "+", 2).unwrap();
    let entry = table.entry(bif_ref).unwrap();
    assert_eq!(entry.module, "erlang");
    assert_eq!(entry.function, "+");
    assert_eq!(entry.arity, 2);
    assert_eq!(entry.cost, 2);
}

#[test]
fn entry_resolves_is_integer_bif_ref() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "is_integer", 1).unwrap();
    let entry = table.entry(bif_ref).unwrap();
    assert_eq!(entry.module, "erlang");
    assert_eq!(entry.function, "is_integer");
    assert_eq!(entry.arity, 1);
    assert_eq!(entry.cost, 1);
}

#[test]
fn entry_for_out_of_range_bif_ref_returns_none() {
    use dreamvm_term::BifRef;
    let table = BifTable::new();
    let oob = BifRef::new(BIF_REGISTRY.len() as u32 + 1);
    assert!(table.entry(oob).is_none());
}

// ---------------------------------------------------------------------------
// Dispatch tests
// ---------------------------------------------------------------------------

#[test]
fn dispatch_add_returns_correct_result() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "+", 2).unwrap();
    let result = table.dispatch(bif_ref, &[int(3), int(4)]).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn dispatch_sub_returns_correct_result() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "-", 2).unwrap();
    let result = table.dispatch(bif_ref, &[int(10), int(3)]).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn dispatch_error_raises_error_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "error", 1).unwrap();
    let err = table.dispatch(bif_ref, &[int(42)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, int(42));
}

#[test]
fn dispatch_exit_raises_exit_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "exit", 1).unwrap();
    let err = table.dispatch(bif_ref, &[int(99)]).unwrap_err();
    assert_eq!(err.class, Class::Exit);
}

#[test]
fn dispatch_throw_raises_throw_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "throw", 1).unwrap();
    let err = table.dispatch(bif_ref, &[int(7)]).unwrap_err();
    assert_eq!(err.class, Class::Throw);
}

// ---------------------------------------------------------------------------
// Registry completeness
// ---------------------------------------------------------------------------

#[test]
fn registry_has_expected_entry_count() {
    // Count is updated as BIFs are added; this anchors the value so unintentional
    // additions or removals are caught.  Update deliberately when adding new BIFs.
    //
    // v0.4 G1d additions (+2): erlang:++/2, erlang:--/2.
    // (logger:allow/2, logger:macro_log/3,4,5, and
    // error_logger:get_format_depth/0 were here as v0.4 no-op stubs; they
    // moved to the real `dreamvm-logging` backend in v0.5 B3, so they are no
    // longer in this registry -- count dropped by 5, from 67 to 62.)
    // v0.4 G1e additions (+1): erlang:yield/0.
    // post-v0.4 data BIFs (+5): erlang:tuple_to_list/1, list_to_tuple/1,
    // size/1, byte_size/1, bit_size/1.
    // B.7 io BIFs (+6): io:format/1,2,3, io:fwrite/1,2,3.
    // B.6 phash2 BIFs (+2): erlang:phash2/1, erlang:phash2/2.
    // B.5 ETF codec BIFs (+4): erlang:term_to_binary/1,2,
    // erlang:binary_to_term/1,2.
    // FunClosure rework (+1): erlang:fun_info/2.
    // erlang:error/2 (+1): error/1 with a stacktrace arglist arg.
    // v0.5 B4 time BIFs (+7): erlang:system_time/0,1, time_offset/0,1,
    // convert_time_unit/3, unique_integer/0,1.
    // v0.5 B4 counters BIFs (+6): counters:new/2, get/2, add/3, sub/3, put/3,
    // info/1.
    // task #56 (+1): erlang:monotonic_time/0 (native-unit; Elixir
    // System.monotonic_time/0 + :telemetry span timing).
    assert_eq!(
        BIF_REGISTRY.len(),
        76,
        "registry entry count changed; update this assertion if the change was intentional"
    );
}

#[test]
fn registry_all_entries_are_erlang_io_or_counters_module() {
    // The `erlang:*` BIFs, the `io:*` formatting BIFs, and the `counters:*`
    // BIFs (v0.5 B4 -- counters is implemented natively rather than loaded as
    // preloaded bytecode; see `crate::counters`). logger:* and error_logger:*
    // moved to the `dreamvm-logging` backend in v0.5 B3 and are no longer
    // registered here. See `crate::io_format`.
    for entry in BIF_REGISTRY {
        assert!(
            matches!(entry.module, "erlang" | "io" | "counters"),
            "unexpected module on entry {}:{}/{}",
            entry.module,
            entry.function,
            entry.arity,
        );
    }
}

#[test]
fn default_table_equals_new_table_lookup() {
    use dreamvm_bif_erlang::BifTable;
    let t1 = BifTable::new();
    let t2 = BifTable::default();
    // Both tables should resolve the same MFA to the same index.
    let r1 = t1.lookup("erlang", "+", 2).unwrap();
    let r2 = t2.lookup("erlang", "+", 2).unwrap();
    assert_eq!(r1, r2);
}

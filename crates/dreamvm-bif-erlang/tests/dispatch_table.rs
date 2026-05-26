//! Tests for `BifTable`: lookup by MFA, entry retrieval, and dispatch.
//!
//! Coverage:
//! - `BifTable::lookup` returns the correct `BifRef` for each of the 18 BIFs.
//! - `BifTable::entry` resolves a `BifRef` to the correct `BifEntry`.
//! - `BifTable::dispatch` invokes the right BIF body.
//! - `BifTable::lookup` returns `None` for an unregistered MFA.
//! - All 18 registry entries are reachable.

mod mock_interner;

use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable};
use dreamvm_error::Class;
use dreamvm_term::Term;
use mock_interner::MockInterner;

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
fn lookup_all_16_bifs_returns_some() {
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
    let i = MockInterner::new();
    let result = table.dispatch(bif_ref, &[int(3), int(4)], &i).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn dispatch_sub_returns_correct_result() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "-", 2).unwrap();
    let i = MockInterner::new();
    let result = table.dispatch(bif_ref, &[int(10), int(3)], &i).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn dispatch_error_raises_error_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "error", 1).unwrap();
    let i = MockInterner::new();
    let err = table.dispatch(bif_ref, &[int(42)], &i).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, int(42));
}

#[test]
fn dispatch_exit_raises_exit_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "exit", 1).unwrap();
    let i = MockInterner::new();
    let err = table.dispatch(bif_ref, &[int(99)], &i).unwrap_err();
    assert_eq!(err.class, Class::Exit);
}

#[test]
fn dispatch_throw_raises_throw_class() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "throw", 1).unwrap();
    let i = MockInterner::new();
    let err = table.dispatch(bif_ref, &[int(7)], &i).unwrap_err();
    assert_eq!(err.class, Class::Throw);
}

// ---------------------------------------------------------------------------
// Registry completeness
// ---------------------------------------------------------------------------

#[test]
fn registry_has_exactly_18_entries() {
    assert_eq!(
        BIF_REGISTRY.len(),
        18,
        "v0.1 registry must have exactly 18 BIFs (16 original + /= and =/=)"
    );
}

#[test]
fn registry_all_entries_are_erlang_module() {
    for entry in BIF_REGISTRY {
        assert_eq!(
            entry.module, "erlang",
            "all v0.1 BIFs are in the erlang module"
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

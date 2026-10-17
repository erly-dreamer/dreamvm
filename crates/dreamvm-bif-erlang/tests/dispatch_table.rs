//! Tests for `BifTable`: lookup by MFA, entry retrieval, and dispatch.
//!
//! Coverage:
//! - `BifTable::lookup` returns the correct `BifRef` for each of the core BIFs.
//! - `BifTable::entry` resolves a `BifRef` to the correct `BifEntry`.
//! - `BifTable::dispatch` invokes the right BIF body.
//! - `BifTable::lookup` returns `None` for an unregistered MFA.
//! - All registry entries are reachable.

use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable};
use dreamvm_bif_traits::{
    BifArgs, BifCostMetadata, BifCostModel, BifRegistration, BifVisibility, NativeCall,
    NativeOutcome,
};
use erly_etf::Term;

#[path = "support/selected_bif.rs"]
mod selected_bif;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::Integer(i32::try_from(n).expect("test integer fits ETF"))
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
    ];
    for (module, function, arity) in expected_mfas {
        assert!(
            table.lookup(module, function, *arity).is_some(),
            "expected BIF {module}:{function}/{arity} in table"
        );
    }
}

#[test]
fn cookie_providers_resolve_only_with_the_original_process_context() {
    let process = dreamvm_bif_erlang::ProcessBifTable::new();
    let stateless = BifTable::new();
    for (function, arity) in [
        ("get_cookie", 0),
        ("get_cookie", 1),
        ("set_cookie", 1),
        ("set_cookie", 2),
    ] {
        assert!(process.lookup("erlang", function, arity).is_some());
        assert!(stateless.lookup("erlang", function, arity).is_none());
    }
}

#[test]
fn lookup_returns_none_for_unregistered_mfa() {
    let table = BifTable::new();
    assert!(table.lookup("erlang", "not_a_bif", 0).is_none());
    assert!(table.lookup("lists", "+", 2).is_none());
    // `erlang:+/1` (unary plus) IS registered post-Phase-5 iter 2; pick
    // a still-unregistered arity for the wrong-arity check.
    assert!(table.lookup("erlang", "+", 3).is_none()); // wrong arity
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

#[test]
fn wrapper_requirement_is_attached_to_registered_bif_refs() {
    fn answer<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
        call.return_small(args, 42)
            .expect("selected answer terminal")
    }

    let mut table = BifTable::new();
    table.extend_entries(["wrapper", "native_only"].map(|module| BifRegistration {
        module,
        function: "answer",
        arity: 0,
        cost_model: BifCostModel::Constant(1),
        func: answer,
        cost_metadata: BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }));
    table.require_wrapper_module("wrapper");

    let wrapped = table.lookup("wrapper", "answer", 0).unwrap();
    let native_only = table.lookup("native_only", "answer", 0).unwrap();
    assert!(table.requires_wrapper(wrapped));
    assert!(!table.requires_wrapper(native_only));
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
    assert_eq!(entry.cost_model.constant(), Some(2));
}

#[test]
fn entry_resolves_is_integer_bif_ref() {
    let table = BifTable::new();
    let bif_ref = table.lookup("erlang", "is_integer", 1).unwrap();
    let entry = table.entry(bif_ref).unwrap();
    assert_eq!(entry.module, "erlang");
    assert_eq!(entry.function, "is_integer");
    assert_eq!(entry.arity, 1);
    assert_eq!(entry.cost_model.constant(), Some(1));
}

#[test]
fn entry_for_out_of_range_bif_ref_returns_none() {
    use dreamvm_term::BifRef;
    let table = BifTable::new();
    let oob = BifRef::new(table.inventory_len() as u32 + 1);
    assert!(table.entry(oob).is_none());
}

// ---------------------------------------------------------------------------
// Dispatch tests
// ---------------------------------------------------------------------------

#[test]
fn dispatch_add_returns_correct_result() {
    let table = BifTable::new();
    let result = selected_bif::call(&table, "erlang", "+", &[int(3), int(4)])
        .expect("selected addition returns");
    assert_eq!(result, Term::SmallInteger(7));
}

#[test]
fn dispatch_sub_returns_correct_result() {
    let table = BifTable::new();
    let result = selected_bif::call(&table, "erlang", "-", &[int(10), int(3)])
        .expect("selected subtraction returns");
    assert_eq!(result, Term::SmallInteger(7));
}

// ---------------------------------------------------------------------------
// Registry completeness
// ---------------------------------------------------------------------------

#[test]
fn registry_has_no_duplicate_mfas() {
    // No two entries may share the same (module, function, arity) triple.
    // A duplicate would mean one BIF silently shadows another in BifTable::new,
    // which panics in debug builds but is a silent bug in release.  This test
    // catches the root cause at the static registry level before the table is
    // even built.
    use std::collections::HashSet;
    let mut seen: HashSet<(&str, &str, u32)> = HashSet::new();
    for entry in BIF_REGISTRY.iter() {
        let key = (entry.module, entry.function, entry.arity);
        assert!(
            seen.insert(key),
            "duplicate MFA in BIF_REGISTRY: {}:{}/{}",
            entry.module,
            entry.function,
            entry.arity,
        );
    }
}

#[test]
fn registry_all_expected_modules_are_present() {
    // The registry must contain at least one entry from each expected module.
    // This catches accidental removal of a whole module's BIF set (e.g.
    // counters:* moving to another registry without a corresponding removal
    // of the `counters` module from the allowed set).
    let modules_present: std::collections::HashSet<&str> =
        BIF_REGISTRY.iter().map(|e| e.module).collect();
    for expected in &["erlang", "io", "counters"] {
        assert!(
            modules_present.contains(expected),
            "expected module '{}' has no entries in BIF_REGISTRY",
            expected,
        );
    }
}

#[test]
fn registry_entries_resolve_by_mfa_and_visibility() {
    let table = BifTable::new();
    for registration in BIF_REGISTRY.iter() {
        let public = table.lookup(
            registration.module,
            registration.function,
            registration.arity,
        );
        if registration.capability.is_some() {
            assert!(
                public.is_none(),
                "capability-gated BIF is publicly admitted"
            );
            assert!(
                table
                    .lookup_nif_intercept(
                        registration.module,
                        registration.function,
                        registration.arity,
                    )
                    .is_none(),
                "capability-gated BIF is admitted through a NIF stub",
            );
            continue;
        }
        let resolved = match registration.visibility {
            BifVisibility::Public => public,
            BifVisibility::PrivateNif => {
                assert!(public.is_none(), "private NIF is externally visible");
                table.lookup_nif_intercept(
                    registration.module,
                    registration.function,
                    registration.arity,
                )
            }
        }
        .unwrap_or_else(|| {
            panic!(
                "registered MFA does not resolve: {}:{}/{}",
                registration.module, registration.function, registration.arity,
            )
        });
        let entry = table.entry(resolved).expect("resolved inventory entry");
        assert_eq!(
            (entry.module, entry.function, entry.arity, entry.visibility),
            (
                registration.module,
                registration.function,
                registration.arity,
                registration.visibility,
            ),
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

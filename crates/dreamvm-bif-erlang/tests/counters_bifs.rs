//! Behavioural tests for the `counters:*` BIFs (v0.5 B4).
//!
//! These dispatch through the real `BifTable` and thread the opaque ref the
//! way Erlang code does: `new/2` returns `{Tag, reference()}`, and that term is
//! passed back into `get`/`add`/`sub`/`put`/`info`. The reference is a real
//! VM-minted magic-ref shell retaining the counters allocation.
//!
//! The expected values are pinned against OTP 29.0.5 (captured live):
//!   1> R = counters:new(3,[atomics]),
//!      counters:add(R,1,10), counters:add(R,1,5), counters:get(R,1).  -> 15
//!   2> counters:sub(R,2,7), counters:get(R,2).                        -> -7
//!   3> counters:put(R,3,100), counters:get(R,3).                      -> 100
//!   4> counters:put(R,1,16#7FFFFFFFFFFFFFFF), counters:add(R,1,1),
//!      counters:get(R,1).            -> -9223372036854775808  (wrap)
//!   5> counters:info(counters:new(5,[atomics])).
//!         -> #{max=>..,memory=>..,min=>..,size=>5}
//!   6> counters:info(counters:new(5,[write_concurrency])).
//!         -> #{memory=>..,size=>5}

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_bif_erlang::{BifTable, counters_add_checked};
use dreamvm_error::{Class, Exception};
use dreamvm_term::{ErasedResource, ReprOwned, ReprView, ResourceRef, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn list(elems: Vec<Term>) -> Term {
    let mut acc = nil();
    for e in elems.into_iter().rev() {
        acc = Term::cons(e, acc);
    }
    acc
}

/// Dispatch a `counters:Fn/arity` call through the real table.
fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("counters", func, args.len() as u32)
        .unwrap_or_else(|| panic!("counters:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).into_sync_result()
}

/// `counters:new(size, opts)` -> the opaque ref term (panics on error).
fn new_counter(table: &BifTable, size: i64, opts: Term) -> Term {
    call(table, "new", &[int(size), opts]).expect("counters:new must succeed")
}

fn get(table: &BifTable, r: &Term, ix: i64) -> i64 {
    match call(table, "get", &[r.clone(), int(ix)])
        .expect("get")
        .into_repr_owned()
    {
        ReprOwned::Int(n) => n,
        // A counter value at the i64 extremes (i64::MIN/MAX) is outside the
        // narrow-Term `i61` immediate range, so it comes back as a boxed
        // `BigInt` -- still the same integer value (ADR 0013).
        ReprOwned::BigInt(n) => {
            num_traits::ToPrimitive::to_i64(&n).expect("counter value fits i64")
        }
        other => panic!("get returned non-int: {other:?}"),
    }
}

fn ok_atom() -> Term {
    atom_term("ok")
}

// ---------------------------------------------------------------------------
// new/2 -- shape + option validation
// ---------------------------------------------------------------------------

#[test]
fn new_default_opts_returns_atomics_tagged_reference() {
    let t = BifTable::new();
    let r = new_counter(&t, 3, nil());
    let ReprView::Tuple(elems) = r.view() else {
        panic!("new/2 must return a 2-tuple, got {r:?}");
    };
    assert_eq!(elems.len(), 2, "ref must be a 2-tuple");
    assert_eq!(elems[0], atom_term("atomics"), "[] defaults to atomics tag");
    assert!(
        matches!(elems[1].view(), ReprView::Ref(_)),
        "second element must be a reference"
    );
    assert!(elems[1].magic_payload().is_some());
}

#[test]
fn new_atomics_and_write_concurrency_tags_echo_backend() {
    let t = BifTable::new();
    let a = new_counter(&t, 1, list(vec![atom_term("atomics")]));
    let w = new_counter(&t, 1, list(vec![atom_term("write_concurrency")]));
    let ReprView::Tuple(ae) = a.view() else {
        panic!()
    };
    let ReprView::Tuple(we) = w.view() else {
        panic!()
    };
    assert_eq!(ae[0], atom_term("atomics"));
    assert_eq!(we[0], atom_term("write_concurrency"));
}

#[test]
fn new_rejects_zero_and_negative_size() {
    let t = BifTable::new();
    for bad in [0i64, -1, -100] {
        let err = call(&t, "new", &[int(bad), nil()])
            .expect_err("size <= 0 must be badarg")
            .class;
        assert_eq!(err, Class::Error, "size {bad}: expected error class");
    }
}

#[test]
fn new_rejects_bad_options() {
    let t = BifTable::new();
    // Unknown atom option.
    assert!(call(&t, "new", &[int(1), list(vec![atom_term("bogus")])]).is_err());
    // Multi-element option list (OTP only accepts a single-element list).
    assert!(
        call(
            &t,
            "new",
            &[
                int(1),
                list(vec![atom_term("atomics"), atom_term("write_concurrency")])
            ]
        )
        .is_err()
    );
    // Non-list options.
    assert!(call(&t, "new", &[int(1), atom_term("atomics")]).is_err());
}

// ---------------------------------------------------------------------------
// add / get / sub / put -- value semantics pinned to OTP 29.0.5
// ---------------------------------------------------------------------------

#[test]
fn counters_start_at_zero() {
    let t = BifTable::new();
    let r = new_counter(&t, 4, nil());
    for ix in 1..=4 {
        assert_eq!(get(&t, &r, ix), 0, "counter {ix} must start at 0");
    }
}

#[test]
fn add_accumulates_and_get_reads() {
    let t = BifTable::new();
    let r = new_counter(&t, 3, list(vec![atom_term("atomics")]));
    assert_eq!(
        call(&t, "add", &[r.clone(), int(1), int(10)]).unwrap(),
        ok_atom()
    );
    assert_eq!(
        call(&t, "add", &[r.clone(), int(1), int(5)]).unwrap(),
        ok_atom()
    );
    assert_eq!(get(&t, &r, 1), 15, "10 + 5 = 15 (OTP-pinned)");
    // Other cells untouched.
    assert_eq!(get(&t, &r, 2), 0);
    assert_eq!(get(&t, &r, 3), 0);
}

#[test]
fn sub_subtracts() {
    let t = BifTable::new();
    let r = new_counter(&t, 2, nil());
    call(&t, "sub", &[r.clone(), int(2), int(7)]).unwrap();
    assert_eq!(get(&t, &r, 2), -7, "0 - 7 = -7 (OTP-pinned)");
}

#[test]
fn put_overwrites() {
    let t = BifTable::new();
    let r = new_counter(&t, 3, nil());
    call(&t, "add", &[r.clone(), int(3), int(42)]).unwrap();
    call(&t, "put", &[r.clone(), int(3), int(100)]).unwrap();
    assert_eq!(get(&t, &r, 3), 100, "put replaces the value (OTP-pinned)");
}

#[test]
fn add_wraps_at_64bit_overflow() {
    let t = BifTable::new();
    let r = new_counter(&t, 1, nil());
    // put i64::MAX then add 1 -> wraps to i64::MIN, exactly like OTP.
    call(&t, "put", &[r.clone(), int(1), int(i64::MAX)]).unwrap();
    call(&t, "add", &[r.clone(), int(1), int(1)]).unwrap();
    assert_eq!(
        get(&t, &r, 1),
        i64::MIN,
        "MAX + 1 wraps to MIN (OTP: -9223372036854775808)"
    );
}

#[test]
fn sub_wraps_at_64bit_underflow() {
    let t = BifTable::new();
    let r = new_counter(&t, 1, nil());
    call(&t, "put", &[r.clone(), int(1), int(i64::MIN)]).unwrap();
    call(&t, "sub", &[r.clone(), int(1), int(1)]).unwrap();
    assert_eq!(get(&t, &r, 1), i64::MAX, "MIN - 1 wraps to MAX");
}

// ---------------------------------------------------------------------------
// index validation -- 1-based, out-of-range -> badarg
// ---------------------------------------------------------------------------

#[test]
fn out_of_range_index_is_badarg() {
    let t = BifTable::new();
    let r = new_counter(&t, 3, nil());
    // index 0 (below 1-based range), index 4 (above size 3), negative.
    for bad in [0i64, 4, 100, -1] {
        assert!(
            call(&t, "get", &[r.clone(), int(bad)]).is_err(),
            "get index {bad} must be badarg"
        );
        assert!(
            call(&t, "add", &[r.clone(), int(bad), int(1)]).is_err(),
            "add index {bad} must be badarg"
        );
    }
    // In-range edges 1 and 3 must succeed.
    assert!(call(&t, "get", &[r.clone(), int(1)]).is_ok());
    assert!(call(&t, "get", &[r.clone(), int(3)]).is_ok());
}

#[test]
fn non_counter_ref_is_badarg() {
    let t = BifTable::new();
    // A bare atom, a wrong-tag tuple, an int -- none are counters refs.
    assert!(call(&t, "get", &[atom_term("not_a_ref"), int(1)]).is_err());
    assert!(call(&t, "get", &[int(5), int(1)]).is_err());
    let wrong_tag = Term::tuple(vec![atom_term("bogus"), int(1)]);
    assert!(call(&t, "get", &[wrong_tag, int(1)]).is_err());
}

#[test]
fn non_integer_value_is_badarg() {
    let t = BifTable::new();
    let r = new_counter(&t, 1, nil());
    assert!(call(&t, "add", &[r.clone(), int(1), atom_term("nope")]).is_err());
    assert!(call(&t, "put", &[r.clone(), int(1), atom_term("nope")]).is_err());
    assert!(call(&t, "sub", &[r.clone(), int(1), atom_term("nope")]).is_err());
}

// ---------------------------------------------------------------------------
// info/1 -- backend-specific map shape
// ---------------------------------------------------------------------------

/// Look up a key in a `Repr::Map` term.
fn map_get<'a>(m: &'a Term, key: &str) -> Option<&'a Term> {
    let ReprView::Map(pairs) = m.view() else {
        return None;
    };
    let k = atom_term(key);
    pairs.iter().find(|(pk, _)| *pk == k).map(|(_, v)| v)
}

#[test]
fn info_atomics_exposes_min_max_size_memory() {
    let t = BifTable::new();
    let r = new_counter(&t, 5, list(vec![atom_term("atomics")]));
    let info = call(&t, "info", &[r]).expect("info");
    assert!(
        matches!(info.view(), ReprView::Map(_)),
        "info returns a map"
    );
    assert_eq!(map_get(&info, "size"), Some(&int(5)), "size must match");
    assert_eq!(
        map_get(&info, "max"),
        Some(&int(i64::MAX)),
        "atomics max = 2^63-1 (OTP-pinned)"
    );
    assert_eq!(
        map_get(&info, "min"),
        Some(&int(i64::MIN)),
        "atomics min = -2^63 (OTP-pinned)"
    );
    // memory is representation-dependent; assert only it is a non-negative int.
    match map_get(&info, "memory").map(|t| t.view()) {
        Some(ReprView::Int(m)) => assert!(m >= 0, "memory must be non-negative"),
        other => panic!("memory key missing or non-int: {other:?}"),
    }
}

#[test]
fn info_write_concurrency_has_only_size_memory() {
    let t = BifTable::new();
    let r = new_counter(&t, 5, list(vec![atom_term("write_concurrency")]));
    let info = call(&t, "info", &[r]).expect("info");
    let ReprView::Map(pairs) = info.view() else {
        panic!("info returns a map");
    };
    assert_eq!(
        pairs.len(),
        2,
        "write_concurrency info has exactly size + memory (OTP-pinned)"
    );
    assert_eq!(map_get(&info, "size"), Some(&int(5)));
    assert!(
        map_get(&info, "min").is_none() && map_get(&info, "max").is_none(),
        "write_concurrency info must NOT expose min/max"
    );
}

#[test]
fn info_map_keys_are_term_sorted() {
    // BEAM stores map keys in canonical term order; the Repr::Map invariant
    // requires the backing vec to be sorted by Term::cmp.
    let t = BifTable::new();
    let r = new_counter(&t, 1, list(vec![atom_term("atomics")]));
    let info = call(&t, "info", &[r]).expect("info");
    let ReprView::Map(pairs) = info.view() else {
        panic!()
    };
    for w in pairs.windows(2) {
        assert!(w[0].0 <= w[1].0, "map keys must be sorted by term order");
    }
}

// ---------------------------------------------------------------------------
// cost registration
// ---------------------------------------------------------------------------

#[test]
fn all_counters_bifs_registered_with_cost_one() {
    let t = BifTable::new();
    for (func, arity) in [
        ("new", 2u32),
        ("get", 2),
        ("add", 3),
        ("sub", 3),
        ("put", 3),
        ("info", 1),
    ] {
        let bif_ref = t
            .lookup("counters", func, arity)
            .unwrap_or_else(|| panic!("counters:{func}/{arity} must be registered"));
        let view = t.entry_view(bif_ref).expect("entry_view");
        assert_eq!(
            view.cost_model.constant(),
            Some(1),
            "counters:{func}/{arity} cost must be 1"
        );
    }
}

// ---------------------------------------------------------------------------
// Increment / value range -- end-to-end through the BifTable.
//
// OTP `get_incr` accepts the full `term_to_Sint64 || term_to_Uint64` range
// (`-2^63 .. 2^64-1`); `put` is signed-only (`term_to_Sint64`,
// `-2^63 .. 2^63-1`). Pinned against OTP 29.0.5:
//   C=counters:new(1,[]), counters:put(C,1,10),
//   counters:add(C,1,16#FFFFFFFFFFFFFFFF), counters:get(C,1)  -> 9
//   counters:add(C,1,16#10000000000000000)                   -> badarg
//   counters:put(C,1,16#8000000000000000)                    -> badarg
//   counters:sub(C,1,16#FFFFFFFFFFFFFFFF)                     -> badarg
// ---------------------------------------------------------------------------

fn u64_term(n: u64) -> Term {
    Term::from(num_bigint::BigInt::from(n))
}

fn class_of(e: dreamvm_error::Exception) -> Class {
    e.class
}

fn assert_badarg(result: Result<Term, Exception>, context: &str) {
    let err = result.unwrap_err();
    assert_eq!(err, Exception::badarg_no_interner(), "{context}");
}

struct ForeignResource(AtomicBool);

impl ErasedResource for ForeignResource {
    fn is_closed(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn force_close(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn checked_add_rejects_every_opaque_ref_validation_boundary() {
    let table = BifTable::new();
    let atomics = new_counter(&table, 1, list(vec![atom_term("atomics")]));
    let write_concurrency = new_counter(&table, 1, list(vec![atom_term("write_concurrency")]));
    let ReprView::Tuple(atomics_parts) = atomics.view() else {
        panic!("counter ref must be a tuple");
    };
    let ReprView::Tuple(write_concurrency_parts) = write_concurrency.view() else {
        panic!("counter ref must be a tuple");
    };
    let atomics_reference = atomics_parts[1].clone();
    let write_concurrency_reference = write_concurrency_parts[1].clone();
    let foreign = Term::resource(ResourceRef::from_erased(
        Arc::new(ForeignResource(AtomicBool::new(false))),
        "tests::ForeignResource",
    ));

    let malformed = [
        atom_term("not_a_ref"),
        Term::tuple(vec![atom_term("atomics")]),
        Term::tuple(vec![atom_term("bogus"), atomics_reference.clone()]),
        Term::tuple(vec![atom_term("atomics"), atom_term("not_a_reference")]),
        Term::tuple(vec![atom_term("atomics"), foreign]),
        Term::tuple(vec![atom_term("atomics"), write_concurrency_reference]),
        Term::tuple(vec![atom_term("write_concurrency"), atomics_reference]),
    ];
    for (case, bad_ref) in malformed.iter().enumerate() {
        assert_badarg(
            counters_add_checked(bad_ref, &int(1), &int(1)),
            &format!("malformed ref case {case} must return canonical badarg"),
        );
    }

    assert_eq!(get(&table, &atomics, 1), 0, "rejected refs cannot update");
    assert_eq!(
        get(&table, &write_concurrency, 1),
        0,
        "rejected refs cannot update"
    );
}

#[test]
fn checked_add_validates_index_and_increment_before_updating() {
    let table = BifTable::new();
    let counter = new_counter(&table, 2, nil());
    let below_i64 = -(num_bigint::BigInt::from(1u8) << 63u32) - 1u8;
    let above_u64 = num_bigint::BigInt::from(1u8) << 64u32;

    for bad_index in [int(0), int(3), atom_term("not_an_index")] {
        assert_badarg(
            counters_add_checked(&counter, &bad_index, &int(1)),
            "invalid index must return canonical badarg",
        );
    }
    for bad_increment in [
        atom_term("not_an_increment"),
        Term::bigint_or_int(below_i64),
        Term::bigint_or_int(above_u64),
    ] {
        assert_badarg(
            counters_add_checked(&counter, &int(1), &bad_increment),
            "invalid increment must return canonical badarg",
        );
    }

    assert_eq!(get(&table, &counter, 1), 0, "rejected inputs cannot update");
    assert_eq!(get(&table, &counter, 2), 0, "rejected inputs cannot update");
}

#[test]
fn checked_add_returns_canonical_ok_across_signed_and_unsigned_edges() {
    let table = BifTable::new();
    let counter = new_counter(&table, 1, nil());
    let two_pow_63 = num_bigint::BigInt::from(1u8) << 63u32;

    assert_eq!(
        counters_add_checked(&counter, &int(1), &int(i64::MIN)).unwrap(),
        ok_atom()
    );
    assert_eq!(get(&table, &counter, 1), i64::MIN);
    assert_eq!(
        counters_add_checked(&counter, &int(1), &Term::bigint_or_int(two_pow_63),).unwrap(),
        ok_atom()
    );
    assert_eq!(get(&table, &counter, 1), 0);
    assert_eq!(
        counters_add_checked(&counter, &int(1), &u64_term(u64::MAX)).unwrap(),
        ok_atom()
    );
    assert_eq!(get(&table, &counter, 1), -1);
}

#[test]
fn add_accepts_full_u64_increment_bit_pattern() {
    let t = BifTable::new();
    let c = new_counter(&t, 1, nil());
    call(&t, "put", &[c.clone(), int(1), int(10)]).unwrap();
    // incr 2^64-1 == bit pattern -1: 10 + (-1) == 9.
    call(&t, "add", &[c.clone(), int(1), u64_term(u64::MAX)]).unwrap();
    assert_eq!(get(&t, &c, 1), 9);
}

#[test]
fn add_increment_above_u64_is_badarg() {
    let t = BifTable::new();
    let c = new_counter(&t, 1, nil());
    let two_pow_64 = Term::from(num_bigint::BigInt::from(1u8) << 64u32);
    let err = call(&t, "add", &[c, int(1), two_pow_64]).unwrap_err();
    assert_eq!(class_of(err), Class::Error);
}

#[test]
fn put_above_signed_max_is_badarg() {
    let t = BifTable::new();
    let c = new_counter(&t, 1, nil());
    let two_pow_63 = Term::from(num_bigint::BigInt::from(1u8) << 63u32);
    let err = call(&t, "put", &[c, int(1), two_pow_63]).unwrap_err();
    assert_eq!(class_of(err), Class::Error);
}

#[test]
fn sub_decrement_negation_out_of_range_is_badarg() {
    let t = BifTable::new();
    let c = new_counter(&t, 1, nil());
    // -Decr = -(2^64-1) is below the signed-64 min -> badarg.
    let err = call(&t, "sub", &[c, int(1), u64_term(u64::MAX)]).unwrap_err();
    assert_eq!(class_of(err), Class::Error);
}

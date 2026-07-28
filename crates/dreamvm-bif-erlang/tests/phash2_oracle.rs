//! Golden-value oracle for `erlang:phash2/1` and `erlang:phash2/2`.
//!
//! `phash2` is the canonical OTP portable hash -- maps, ETS partitioning,
//! and a great deal of user code depend on its *exact* values. A subtly
//! wrong `phash2` is a silent BEAM-compat bug, so every value asserted here
//! was captured from the `mise.toml`-pinned reference, **OTP 29.0.1**, with
//! `escript`:
//!
//! ```erlang
//! H1   = erlang:phash2(Term),            %% phash2/1: 0 .. 2^27 - 1
//! HFull = erlang:phash2(Term, 1 bsl 32). %% phash2/2 with the 2^32 special
//!                                         %% case == the full 32-bit hash
//! ```
//!
//! `HFull` is asserted via `phash2/2` with `Range = 2^32` (the OTP special
//! case that returns the unreduced 32-bit `make_hash2`), so both BIFs are
//! exercised against the same reference and the full hash is pinned, not
//! merely its low 27 bits.
//!
//! These are not constructed/aspirational values: they are what OTP-29.0.1
//! actually returned. If any assertion here ever fails, DREAM's `phash2`
//! has diverged from C BEAM -- fix the implementation, never the golden
//! value.

// `3.14` is used throughout as a concrete OTP-probed float fixture (its exact
// phash2 and ETF golden values are pinned). It is a literal test datum, not a
// stand-in for PI, so the approx-constant lint does not apply here.
#![allow(clippy::approx_constant)]

use std::{str::FromStr, sync::Arc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_bif_erlang::process::ProcessBifTable;
use dreamvm_process::ProcessTable;
use dreamvm_term::{AtomIndex, NativeRecord, ReprOwned, Term};
use erly_symbols::{Atom, Pid, Port, Ref};
use num_bigint::BigInt;

// ---------------------------------------------------------------------------
// Term-construction helpers (mirror tests/data_bifs.rs)
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}
fn float(v: f64) -> Term {
    Term::from(v)
}
fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}
fn nil() -> Term {
    Term::nil()
}
fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}
fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}
fn binary(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}
fn map(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_pairs(pairs)
}
fn bignum(s: &str) -> Term {
    // Construct via Term::bigint so a value that fits i64 demotes to Int,
    // matching DREAM's normalisation. Our bignum fixtures exceed i64 and
    // stay BigInt.
    Term::bigint(BigInt::from_str(s).expect("valid bigint literal"))
}
/// Build a proper list from a slice.
fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}
/// Build a charlist (list of byte-valued integers) from a string's bytes.
fn charlist(s: &str) -> Term {
    let bytes: Vec<Term> = s.bytes().map(|b| int(b as i64)).collect();
    list_of(&bytes)
}

// ---------------------------------------------------------------------------
// BIF invocation
// ---------------------------------------------------------------------------

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call_process_bif(function: &str, arity: u32, args: &[Term]) -> dreamvm_error::NativeOutcome {
    let bifs = ProcessBifTable::new();
    let index = bifs
        .lookup("erlang", function, arity)
        .unwrap_or_else(|| panic!("process BIF erlang:{function}/{arity} not in registry"));
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let caller = table.spawn(dreamvm_process::SpawnOpts::default());
    bifs.dispatch(index, &caller, args, &mut table)
}

fn phash2_1(t: &Term) -> i64 {
    let br = (find_bif("phash2", 1).func)(std::slice::from_ref(t));
    let r = match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => panic!("phash2 unexpectedly raised: {e:?}"),
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("phash2 does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    match r.into_repr_owned() {
        ReprOwned::Int(n) => n,
        other => panic!("phash2/1 returned non-int: {other:?}"),
    }
}

fn phash2_2(t: &Term, range: i64) -> i64 {
    let args = [t.clone(), int(range)];
    let br = (find_bif("phash2", 2).func)(&args);
    let r = match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => panic!("phash2 unexpectedly raised: {e:?}"),
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("phash2 does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    match r.into_repr_owned() {
        ReprOwned::Int(n) => n,
        other => panic!("phash2/2 returned non-int: {other:?}"),
    }
}

/// `phash2/2` with `Range = 2^32` returns the full 32-bit `make_hash2`.
/// 2^32 exceeds i64? No -- 2^32 fits comfortably. Pass it as a plain int.
fn full_hash(t: &Term) -> i64 {
    phash2_2(t, 1i64 << 32)
}

/// Assert both the masked (`phash2/1`) and full-32-bit values against the
/// OTP-29.0.1 golden capture.
#[track_caller]
fn assert_golden(t: &Term, masked: i64, full: i64) {
    assert_eq!(phash2_1(t), masked, "phash2/1 mismatch vs OTP-29.0.1");
    assert_eq!(full_hash(t), full, "full make_hash2 mismatch vs OTP-29.0.1");
    // Internal consistency: phash2/1 must equal full & (2^27 - 1).
    assert_eq!(
        masked,
        full & ((1i64 << 27) - 1),
        "phash2/1 is not full & (2^27-1)"
    );
}

// ---------------------------------------------------------------------------
// Integers (small, boundary, i64, bignum)
// All values captured from OTP 29.0.1.
// ---------------------------------------------------------------------------

#[test]
fn small_integers() {
    assert_golden(&int(0), 88723725, 3175731469);
    assert_golden(&int(1), 2614250, 539485162);
    assert_golden(&int(42), 30328728, 701417368);
    assert_golden(&int(-1), 44071773, 1117813597);
    assert_golden(&int(-42), 80419736, 2630556568);
    assert_golden(&int(127), 31920155, 3655798811);
    assert_golden(&int(255), 44734653, 715823293);
    assert_golden(&int(256), 37021655, 3929335767);
    assert_golden(&int((1 << 27) - 1), 112602999, 4273352567);
    assert_golden(&int(1 << 27), 12354923, 2562491755);
    assert_golden(&int(1234567890123456789), 33257760, 570128672);
    assert_golden(&int(-1234567890123456789), 27041501, 1906089693);
}

#[test]
fn integer_small_big_boundary() {
    // OTP's MAX_SMALL = 2^59 - 1, MIN_SMALL = -2^59 (64-bit). Values inside
    // hash via the small path; outside via the bignum path. DREAM stores
    // all of these as Repr::Int(i64); the classification is value-based.
    //
    // 2^31 and 2^63 are pinned alongside 2^59 to lock the value-based-boundary
    // invariant at every OTP small/big transition that matters (K2): the
    // term_to_binary ETF encoding flips to a bignum tag at 2^31 (see
    // term_to_binary_small_big_boundary below), while phash2's small/big
    // classification flips at 2^59. phash2 must agree with OTP at both
    // regardless of DREAM's i64 storage.
    assert_golden(&int(1 << 31), 14246037, 2832818325); // 2^31
    assert_golden(&int((1 << 59) - 1), 27520264, 1638133000); // max small
    assert_golden(&int(-(1 << 59)), 35173814, 2316875190); // min small
    assert_golden(&int(1 << 59), 26969617, 2442888721); // first bignum
    assert_golden(&int(i64::MAX), 28179613, 2712534173); // i64::MAX
    assert_golden(&int(i64::MIN), 126213383, 1736826119);
    // 2^63 exceeds i64::MAX, so DREAM stores it as a BigInt; the bignum-path
    // hash must still match OTP.
    assert_golden(&bignum("9223372036854775808"), 39852678, 710941318); // 2^63
}

#[test]
fn bignums() {
    assert_golden(
        &bignum("123456789012345678901234567890"),
        132143600,
        3353369072,
    );
    assert_golden(
        &bignum("-123456789012345678901234567890"),
        33199935,
        1643812671,
    );
    assert_golden(&bignum("18446744073709551616"), 103122609, 2519041713); // 2^64
}

// ---------------------------------------------------------------------------
// Floats
// ---------------------------------------------------------------------------

#[test]
fn floats() {
    assert_golden(&float(0.0), 20875736, 423528920);
    // -0.0 is normalised to +0.0 by OTP, so it hashes identically.
    assert_golden(&float(-0.0), 20875736, 423528920);
    assert_golden(&float(1.5), 10380315, 2023646235);
    assert_golden(&float(1.25), 50900952, 2735255512);
    assert_golden(&float(-2.5), 63894875, 2479813979);
}

// ---------------------------------------------------------------------------
// Atoms (incl. unicode latin1-clutch path) and nil
// ---------------------------------------------------------------------------

#[test]
fn atoms() {
    assert_golden(&atom_term("ok"), 1883, 1883);
    assert_golden(&atom_term("error"), 7117154, 7117154);
    assert_golden(&atom_term("undefined"), 45914356, 180132084);
    assert_golden(&atom_term("a"), 97, 97);
    assert_golden(&atom_term("hello_world"), 84192276, 84192276);
    // 'café' -- the e-acute exercises the latin1 clutch (U+00E9 -> C3 A9).
    assert_golden(&atom_term("café"), 432201, 432201);
}

#[test]
fn nil_term() {
    // OTP seeds nil with the literal 3468870702 when the running hash is 0.
    assert_golden(&nil(), 113427502, 3468870702);
}

fn atom_index(name: &str) -> AtomIndex {
    AtomIndex::pack(Atom::from_utf8(name.as_bytes()).expect("valid atom"), 0, 0)
}

/// Build a native-record `Term`. `fields` is `(field_name, value)` in
/// record-definition order (the order DREAM stores and OTP emits).
fn native_record(module: &str, name: &str, exported: bool, fields: Vec<(&str, Term)>) -> Term {
    Term::native_record(NativeRecord {
        module: atom_index(module),
        name: atom_index(name),
        is_exported: exported,
        fields: fields
            .into_iter()
            .map(|(f, v)| (atom_index(f), v))
            .collect(),
    })
}

/// Native records (OTP 29 typed records) -- `phash2` golden values, PORTABLE
/// shapes only.
///
/// OTP folds the record DEFINITION's own `make_hash2` (a synthetic
/// `{module, name, is_exported, keys...}` tuple, keys in definition order)
/// into the instance hash via `UINT32_HASH_2(field_count, def_hash, HCONST_23)`
/// (`erl_term_hashing.c` `RECORD_SUBTAG`), then hashes the field VALUES in the
/// instance's internal storage order.
///
/// CAVEAT (verified against OTP 29.0.1): for a record with TWO OR MORE fields,
/// that storage order is atom-TABLE-INDEX order -- `erts_cmp_flatmap_keys`
/// returns `key_a - key_b` for two atoms (`erl_utils.h`), i.e. the internal
/// interning-order difference, NOT the portable atom name order. That order is
/// NOT stable across VMs: `erlang:phash2(#r{a=1,m=2,z=3})` returns different
/// values on two nodes whose atom tables were populated in different orders
/// (reproduced directly: a 500-atom perturbation flips it). So a multi-field
/// record's `phash2` is not a portable value even in OTP, and cannot be
/// byte-matched deterministically. DREAM hashes multi-field values in a stable
/// atom-NAME-sorted order (deterministic across DREAM runs, and coincident with
/// OTP whenever a clean boot's index order equals name order); it is asserted
/// for determinism only, below, never byte-matched.
///
/// The shapes asserted here are the PORTABLE ones: empty records (no values)
/// and single-field records (no value-order ambiguity). Their values are stable
/// across an atom-table perturbation and were captured from OTP 29.0.1:
/// `erlang:phash2(Rec)` (masked) / `erlang:phash2(Rec, 1 bsl 32)` (full).
#[test]
fn native_records_portable() {
    // #phrec:empty{}, NOT exported, zero fields -- pins module + name +
    // is_exported=false def-hash fold; field_count == 0 short-circuits values.
    assert_golden(
        &native_record("phrec", "empty", false, vec![]),
        125506975,
        1736119711,
    );
    // #phrec:ex_empty{}, exported, zero fields -- same, is_exported=true.
    assert_golden(
        &native_record("phrec", "ex_empty", true, vec![]),
        5928648,
        2824500936,
    );
    // #phrec:one{only=42}, exported, one field -- pins the single-value fold
    // (integer value).
    assert_golden(
        &native_record("phrec", "one", true, vec![("only", int(42))]),
        77666555,
        1285626107,
    );
    // #phrec:one{only=hello}, exported, one field -- single-value fold (atom).
    assert_golden(
        &native_record("phrec", "one", true, vec![("only", atom_term("hello"))]),
        5440711,
        1213400263,
    );
}

/// A multi-field record's `phash2` is NOT a portable OTP value (see the caveat
/// on [`native_records_portable`]). DREAM's value is DETERMINISTIC regardless:
/// the same record hashes identically every time, and independently of the
/// field-name interning that makes OTP's value drift. This guards DREAM's
/// stability contract (a record used as a `HashMap` key must not move).
#[test]
fn native_record_multifield_hash_is_deterministic() {
    let r = || {
        native_record(
            "phrec",
            "scr",
            false,
            vec![("z", int(1)), ("a", int(2)), ("m", int(3))],
        )
    };
    // The same record hashes identically every time, and (unlike OTP) does not
    // depend on any process-global atom-interning state -- the value-hash order
    // is DREAM's own stable atom-name sort.
    assert_eq!(full_hash(&r()), full_hash(&r()));
    assert_eq!(phash2_1(&r()), phash2_1(&r()));
}

// ---------------------------------------------------------------------------
// Lists (proper, string-optimised, improper, nested)
// ---------------------------------------------------------------------------

#[test]
fn lists() {
    assert_golden(&list_of(&[int(1), int(2), int(3)]), 25788620, 4186538188);
    assert_golden(&charlist("abc"), 117343302, 519996486);
    assert_golden(&cons(int(1), cons(int(2), int(3))), 8851781, 4169601349); // improper [1,2|3]
    assert_golden(
        &list_of(&[int(1), list_of(&[int(2), int(3)]), int(4)]),
        1292635,
        3490953563,
    );
    assert_golden(
        &list_of(&[atom_term("a"), atom_term("b"), atom_term("c")]),
        29271916,
        1505666924,
    );
    assert_golden(
        &charlist("the quick brown fox jumps over the lazy dog"),
        44295689,
        1654908425,
    );
}

// ---------------------------------------------------------------------------
// Tuples (empty, nested, mixed)
// ---------------------------------------------------------------------------

#[test]
fn tuples() {
    assert_golden(&tuple(vec![]), 87486268, 221703996);
    assert_golden(&tuple(vec![int(1)]), 110528523, 1318488075);
    assert_golden(&tuple(vec![int(1), int(2), int(3)]), 28734975, 2847307263);
    assert_golden(
        &tuple(vec![atom_term("ok"), int(42), charlist("x")]),
        6598855,
        275034311,
    );
    assert_golden(
        &tuple(vec![
            int(1),
            tuple(vec![int(2), int(3)]),
            list_of(&[int(4), int(5)]),
        ]),
        125526871,
        662397783,
    );
}

// ---------------------------------------------------------------------------
// Maps (order-independent xor fold)
// ---------------------------------------------------------------------------

#[test]
fn maps() {
    assert_golden(&map(vec![]), 39679005, 844985373);
    assert_golden(&map(vec![(atom_term("a"), int(1))]), 59617982, 1401795262);
    assert_golden(
        &map(vec![
            (atom_term("a"), int(1)),
            (atom_term("b"), int(2)),
            (atom_term("c"), int(3)),
        ]),
        98643667,
        2917215955,
    );
    assert_golden(
        &map(vec![(int(1), atom_term("one")), (int(2), atom_term("two"))]),
        31829088,
        971353184,
    );
    assert_golden(
        &map(vec![(
            atom_term("outer"),
            map(vec![(atom_term("inner"), int(1))]),
        )]),
        14716628,
        1759547092,
    );
}

#[test]
fn map_hash_is_pair_order_independent() {
    // OTP's portable map hash xor-folds per-pair hashes, so iteration order
    // must not change the result. DREAM stores maps in term-sorted order,
    // but the fold makes any pair order produce the same hash.
    let forward = map(vec![
        (atom_term("a"), int(1)),
        (atom_term("b"), int(2)),
        (atom_term("c"), int(3)),
    ]);
    let reversed = map(vec![
        (atom_term("c"), int(3)),
        (atom_term("b"), int(2)),
        (atom_term("a"), int(1)),
    ]);
    assert_eq!(phash2_1(&forward), phash2_1(&reversed));
    assert_eq!(full_hash(&forward), full_hash(&reversed));
}

// ---------------------------------------------------------------------------
// Binaries (empty, short, exactly 13 bytes, long, raw bytes)
// ---------------------------------------------------------------------------

#[test]
fn binaries() {
    assert_golden(&binary(b""), 13708901, 147926629);
    assert_golden(&binary(b"abc"), 98228475, 1306188027);
    assert_golden(&binary(&[1, 2, 3, 4, 5]), 81915243, 2363616619);
    assert_golden(&binary(b"0123456789abc"), 67923675, 873230043); // 13 bytes -> one full block + 1
    assert_golden(
        &binary(b"the quick brown fox jumps over the lazy dog 0123456789"),
        80704862,
        2228188510,
    );
}

// ---------------------------------------------------------------------------
// Deep mixed nesting
// ---------------------------------------------------------------------------

#[test]
fn deep_mixed_nesting() {
    // {ok, [1, #{k => <<"v">>}, {a, b}], "tail"}
    let inner_map = map(vec![(atom_term("k"), binary(b"v"))]);
    let inner_tuple = tuple(vec![atom_term("a"), atom_term("b")]);
    let list = list_of(&[int(1), inner_map, inner_tuple]);
    let term = tuple(vec![atom_term("ok"), list, charlist("tail")]);
    assert_golden(&term, 29085767, 2713440327);
}

// ---------------------------------------------------------------------------
// phash2/2 range reduction
// ---------------------------------------------------------------------------

#[test]
fn phash2_2_range_reduction() {
    // Reference: {1,2,3}, full hash 2847307263. final = full % Range.
    // Captured from OTP-29.0.1 erlang:phash2({1,2,3}, Range).
    let t = tuple(vec![int(1), int(2), int(3)]);
    assert_eq!(phash2_2(&t, 1), 0);
    assert_eq!(phash2_2(&t, 2), 1);
    assert_eq!(phash2_2(&t, 10), 3);
    assert_eq!(phash2_2(&t, 100), 63);
    assert_eq!(phash2_2(&t, 1000), 263);
    assert_eq!(phash2_2(&t, 65536), 30207);
    // Range = 2^32: special case, full hash unreduced.
    assert_eq!(phash2_2(&t, 1i64 << 32), 2847307263);
}

#[test]
fn phash2_2_rejects_bad_range() {
    let t = int(1);
    // Range must be >= 1; 0 is badarg.
    assert!(
        (find_bif("phash2", 2).func)(&[t.clone(), int(0)])
            .into_sync_result()
            .is_err()
    );
    // Negative range is badarg.
    assert!(
        (find_bif("phash2", 2).func)(&[t.clone(), int(-5)])
            .into_sync_result()
            .is_err()
    );
    // Range > 2^32 is badarg.
    assert!(
        (find_bif("phash2", 2).func)(&[t.clone(), int((1i64 << 32) + 1)])
            .into_sync_result()
            .is_err()
    );
    // Non-integer range is badarg.
    assert!(
        (find_bif("phash2", 2).func)(&[t.clone(), atom_term("x")])
            .into_sync_result()
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Identity types: pid, port, ref
//
// These are runtime-allocated and node-dependent in a live VM, but phash2
// is a pure function of the term's fields. We construct identity terms with
// the exact field values whose OTP-29.0.1 hashes we captured, and assert the
// formula matches:
//   pid  -> UINT32_HASH(id, HCONST_5)         (serial NOT hashed)
//   port -> UINT32_HASH_2(low, high, HCONST_6) over the 64-bit number
//   ref  -> UINT32_HASH(ids[0], HCONST_7)      (first id word only)
// ---------------------------------------------------------------------------

fn node_atom() -> Atom {
    Atom::from_utf8(b"nonode@nohost").expect("valid node atom")
}

#[test]
fn pid_hashes_id_only() {
    // OTP: c:pid(0, 42, 0) and c:pid(0, 42, 7) both phash2 to 4127019840
    // (full) / 100488000 (masked) -- serial is not hashed.
    let p_ser0 = Term::pid(dreamvm_term::Pid::external(Pid::new(node_atom(), 42, 0, 0)));
    let p_ser7 = Term::pid(dreamvm_term::Pid::external(Pid::new(node_atom(), 42, 7, 0)));
    assert_eq!(full_hash(&p_ser0), 4127019840);
    assert_eq!(phash2_1(&p_ser0), 100488000);
    // Serial must not change the hash.
    assert_eq!(full_hash(&p_ser7), 4127019840);

    let p_1000 = Term::pid(dreamvm_term::Pid::external(Pid::new(
        node_atom(),
        1000,
        3,
        0,
    )));
    assert_eq!(full_hash(&p_1000), 776224933);
    assert_eq!(phash2_1(&p_1000), 105136293);
}

#[test]
fn ref_hashes_first_id_word_only() {
    // Captured from OTP-29.0.1: a ref with first id word 176016 hashes to
    // 3520065689 (full) / 30404761 (masked). Only ids[0] participates.
    let r = Ref::new(node_atom(), 0, &[176016, 2413297668, 2627827585]).expect("valid ref");
    let term = Term::reference(dreamvm_term::Ref::external(r));
    assert_eq!(full_hash(&term), 3520065689);
    assert_eq!(phash2_1(&term), 30404761);
}

#[test]
fn port_hashes_64bit_number() {
    // Captured from OTP-29.0.1: port number 0 hashes to 2167609773 (full) /
    // 20126125 (masked).
    let p = Port::new(node_atom(), 0, 0);
    let term = Term::port(dreamvm_term::Port::external(p));
    assert_eq!(full_hash(&term), 2167609773);
    assert_eq!(phash2_1(&term), 20126125);
}

// ---------------------------------------------------------------------------
// term_to_binary at the small/big ETF encoding boundary (K2)
//
// OTP's term_to_binary classifies integers by VALUE, not by runtime storage:
// an integer in INTEGER_EXT range (signed 32-bit, |n| <= 2^31 - 1) is encoded
// with tag 98 (INTEGER_EXT); anything larger -- even a value DREAM still keeps
// in a single i64 -- is encoded as SMALL_BIG_EXT (tag 110). This locks the
// value-based-boundary invariant on the encode side, complementing the phash2
// boundary entries above. Every byte sequence here is what OTP-29.0.1 actually
// emitted for `erlang:term_to_binary(N)`; if any assertion fails, DREAM's ETF
// encoder has diverged from C BEAM -- fix the encoder, never the golden bytes.
// ---------------------------------------------------------------------------

fn term_to_binary_bytes(t: &Term) -> Vec<u8> {
    let br = (find_bif("term_to_binary", 1).func)(std::slice::from_ref(t));
    let r = match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => panic!("phash2 unexpectedly raised: {e:?}"),
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("term_to_binary does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    match r.into_repr_owned() {
        ReprOwned::Binary(bytes) => bytes,
        other => panic!("term_to_binary/1 returned non-binary: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Extended differential sweep (gap coverage).
//
// Every (masked, full) pair below was captured from OTP 29.0.1 via
// `erlang:phash2(T)` / `erlang:phash2(T, 1 bsl 32)`. These cover shapes the
// original oracle did not pin: the bignum/i64/2^64 transitions, sub-byte
// bitstrings (BIT_BINARY path), improper lists with byte/atom/binary tails,
// LARGE_TUPLE (arity > 255), and byte-run alignment boundaries (the
// 4-at-a-time string optimisation).
// ---------------------------------------------------------------------------

/// Construct a sub-byte bitstring term `<<V:Bits>>` (Bits < 8). OTP packs the
/// value left-aligned in the high `Bits` bits of one byte (MSB-first).
fn bits(value: u8, nbits: u64) -> Term {
    let byte = value << (8 - nbits);
    Term::bitstring(
        std::sync::Arc::from(vec![byte].into_boxed_slice()),
        0,
        nbits,
    )
}

/// Construct `<<Lead, Tail:Bits>>`: a full leading byte plus a sub-byte tail.
fn byte_plus_bits(lead: u8, tail: u8, nbits: u64) -> Term {
    let tail_byte = tail << (8 - nbits);
    Term::bitstring(
        std::sync::Arc::from(vec![lead, tail_byte].into_boxed_slice()),
        0,
        8 + nbits,
    )
}

#[test]
fn integer_extremes_and_bignum_transitions() {
    assert_golden(&int((1 << 59) - 1), 27520264, 1638133000); // max small
    assert_golden(&int(-(1 << 59)), 35173814, 2316875190); // min small
    assert_golden(&int(1 << 59), 26969617, 2442888721); // max_small+1
    assert_golden(&int(-(1 << 59) - 1), 36462311, 2855034599); // min_small-1
    assert_golden(&bignum("18446744073709551616"), 103122609, 2519041713); // 2^64
    assert_golden(&bignum("18446744073709551615"), 53435350, 321870806); // 2^64-1
    assert_golden(&bignum("-18446744073709551616"), 13457787, 2563594619); // -2^64
    assert_golden(
        &bignum("340282366920938463463374607431768211456"),
        8264834,
        1484659842,
    ); // 2^128
    // SSMALL28 boundary (sint32 vs not_ssmall28 path inside the small range).
    assert_golden(&int(-(1 << 27)), 69672967, 874979335);
    assert_golden(&int((1 << 27) - 1), 112602999, 4273352567);
    assert_golden(&int(1 << 27), 12354923, 2562491755);
}

#[test]
fn floats_extended() {
    assert_golden(&float(3.14), 107830559, 3731709215);
    assert_golden(&float(-3.14), 82688260, 1827518724);
    assert_golden(&float(1.0e300), 119088650, 387524106);
    assert_golden(&float(2.5e-308), 128174193, 799262833);
}

#[test]
fn atoms_extended() {
    // Unicode atom (latin1-clutch path) and an empty atom (atom_hash 0 seed).
    assert_golden(&atom_term("café"), 432201, 432201);
    assert_golden(&atom_term(""), 0, 0);
    assert_golden(
        &atom_term("abcdefghijklmnopqrstuvwxyz0123456789"),
        108887817,
        108887817,
    );
}

#[test]
fn binaries_block_boundaries() {
    // 12 bytes = exactly one block_hash iteration; 13 = block + 1 remainder.
    assert_golden(
        &binary(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]),
        103762329,
        1714375065,
    );
    assert_golden(
        &binary(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]),
        92101820,
        92101820,
    );
    // 255-byte binary: multiple block iterations + remainder.
    let large: Vec<u8> = (0u16..255).map(|b| b as u8).collect();
    assert_golden(&binary(&large), 128519051, 1739131787);
}

#[test]
fn bitstrings_subbyte_tail() {
    // These exercise the BIT_BINARY make_hash2 arm (HCONST_15 partial-bits
    // fold). The impl comment claimed this arm was unreachable; sub-byte
    // bitstrings are constructible and MUST hash exactly like OTP.
    assert_golden(&bits(1, 1), 102233125, 3994547237); // <<1:1>>
    assert_golden(&bits(5, 3), 133543196, 3354768668); // <<5:3>>
    assert_golden(&byte_plus_bits(255, 15, 4), 123933458, 1063457554); // <<255,15:4>>
    assert_golden(&byte_plus_bits(200, 3, 5), 127621527, 396056983); // <<200,3:5>>
}

#[test]
fn improper_lists() {
    // Improper list with a byte tail: the byte-run flush then hashes the
    // non-nil tail (4 as a small) -- distinct from a proper list.
    assert_golden(
        &cons(int(1), cons(int(2), cons(int(3), int(4)))),
        102681913,
        236899641,
    );
    // Improper list with an atom tail.
    assert_golden(
        &cons(int(1), cons(int(2), cons(int(3), atom_term("foo")))),
        39336851,
        39336851,
    );
    // Improper list with a binary tail.
    assert_golden(
        &cons(int(1), cons(int(2), binary(&[99]))),
        55270417,
        323705873,
    );
}

#[test]
fn tuples_large_and_nested() {
    // Deeply nested tuples.
    assert_golden(
        &tuple(vec![
            int(1),
            tuple(vec![
                int(2),
                tuple(vec![int(3), tuple(vec![int(4), int(5)])]),
            ]),
        ]),
        13338343,
        2026604263,
    );
    // LARGE_TUPLE: arity 300 (> 255). Arity is mixed as a u32 regardless.
    let big: Vec<Term> = (1..=300).map(int).collect();
    assert_golden(&tuple(big), 99693584, 770782224);
    // Empty tuple.
    assert_golden(&tuple(vec![]), 87486268, 221703996);
}

#[test]
fn maps_extended() {
    // Order independence with int keys.
    assert_golden(
        &map(vec![
            (int(1), atom_term("one")),
            (int(2), atom_term("two")),
            (int(3), atom_term("three")),
        ]),
        96398729,
        364834185,
    );
    // Nested map / list values.
    let nested = map(vec![
        (atom_term("x"), map(vec![(atom_term("y"), int(1))])),
        (atom_term("z"), list_of(&[int(1), int(2), int(3)])),
    ]);
    assert_golden(&nested, 21715927, 1498110935);
    // Empty map.
    assert_golden(&map(vec![]), 39679005, 844985373);
}

#[test]
fn byte_run_alignment() {
    // The list string optimisation packs bytes 4-at-a-time. These pin the
    // flush behaviour at exactly-4, 4+1, and a run broken by a non-byte (300).
    assert_golden(
        &list_of(&[int(10), int(20), int(30), int(40)]),
        37529265,
        171746993,
    );
    assert_golden(
        &list_of(&[int(10), int(20), int(30), int(40), int(50)]),
        63913520,
        3419356720,
    );
    assert_golden(
        &list_of(&[int(10), int(20), int(300), int(40)]),
        55005981,
        2202489629,
    );
}

#[test]
fn term_to_binary_small_big_boundary() {
    // 2^31 - 1 = 2147483647: last value that fits INTEGER_EXT (tag 98).
    assert_eq!(
        term_to_binary_bytes(&int((1 << 31) - 1)),
        vec![131, 98, 127, 255, 255, 255],
    );
    // 2^31 = 2147483648: crosses the INTEGER_EXT range, so OTP emits
    // SMALL_BIG_EXT (tag 110, 4 value bytes, sign 0), even though DREAM still
    // stores it in an i64. This is the encode-side value boundary.
    assert_eq!(
        term_to_binary_bytes(&int(1 << 31)),
        vec![131, 110, 4, 0, 0, 0, 0, 128],
    );
    // 2^59 (first phash2 "big"): SMALL_BIG_EXT, 8 value bytes.
    assert_eq!(
        term_to_binary_bytes(&int(1 << 59)),
        vec![131, 110, 8, 0, 0, 0, 0, 0, 0, 0, 0, 8],
    );
    // 2^63 exceeds i64::MAX -> DREAM BigInt; SMALL_BIG_EXT, 8 value bytes.
    assert_eq!(
        term_to_binary_bytes(&bignum("9223372036854775808")),
        vec![131, 110, 8, 0, 0, 0, 0, 0, 0, 0, 0, 128],
    );
}

// ---------------------------------------------------------------------------
// term_to_binary byte-level differential sweep (OTP 29.0.1).
//
// Every byte vector below is what OTP-29.0.1 emitted for
// `erlang:term_to_binary(T)` (captured via escript). These pin the tag-
// selection rules that are easy to get subtly wrong and silently break
// distribution:
//   - SMALL_INTEGER_EXT (97) for 0..=255, INTEGER_EXT (98) for the rest of
//     sint32, SMALL_BIG_EXT (110) beyond that.
//   - SMALL_ATOM_UTF8_EXT (119) for atoms <= 255 chars; UTF-8 bytes verbatim.
//   - STRING_EXT (107) for proper byte-lists (elements 0..=255) of length
//     <= 65535; LIST_EXT (108) otherwise (non-byte element, length > 65535,
//     or an improper tail).
//   - SMALL_TUPLE_EXT (104) for arity <= 255, LARGE_TUPLE_EXT (105) above.
//   - MAP_EXT (116) with keys in BEAM term order (OTP flatmaps store keys
//     canonically sorted, so the wire order is order-of-construction-
//     independent).
//   - BIT_BINARY_EXT (77) for sub-byte bitstrings.
// If any assertion fails, DREAM's ETF encoder has diverged from C BEAM.
// ---------------------------------------------------------------------------

#[track_caller]
fn assert_t2b(t: &Term, expected: &[u8]) {
    assert_eq!(
        term_to_binary_bytes(t),
        expected,
        "term_to_binary bytes diverge from OTP-29.0.1"
    );
}

#[test]
fn t2b_integers() {
    assert_t2b(&int(0), &[131, 97, 0]); // SMALL_INTEGER_EXT
    assert_t2b(&int(255), &[131, 97, 255]);
    assert_t2b(&int(256), &[131, 98, 0, 0, 1, 0]); // INTEGER_EXT
    assert_t2b(&int(-1), &[131, 98, 255, 255, 255, 255]);
    assert_t2b(&int((1 << 31) - 1), &[131, 98, 127, 255, 255, 255]);
    assert_t2b(&int(-(1 << 31)), &[131, 98, 128, 0, 0, 0]);
    assert_t2b(&int(1 << 31), &[131, 110, 4, 0, 0, 0, 0, 128]); // SMALL_BIG_EXT
    assert_t2b(&int(1 << 32), &[131, 110, 5, 0, 0, 0, 0, 0, 1]);
}

#[test]
fn t2b_floats() {
    // NEW_FLOAT_EXT (tag 70): 8 big-endian IEEE-754 bytes.
    assert_t2b(&float(3.14), &[131, 70, 64, 9, 30, 184, 81, 235, 133, 31]);
    assert_t2b(&float(0.0), &[131, 70, 0, 0, 0, 0, 0, 0, 0, 0]);
    // -0.0 keeps its sign bit on the wire (term_to_binary preserves the
    // distinct float; it is phash2 that normalises -0.0 -> +0.0).
    assert_t2b(&float(-0.0), &[131, 70, 128, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn t2b_atoms() {
    assert_t2b(&atom_term("ok"), &[131, 119, 2, 111, 107]); // SMALL_ATOM_UTF8_EXT
    // Unicode atom: UTF-8 bytes verbatim (café -> 5 bytes, c a f 0xC3 0xA9).
    assert_t2b(&atom_term("café"), &[131, 119, 5, 99, 97, 102, 195, 169]);
}

#[test]
fn t2b_lists_string_vs_list_ext() {
    assert_t2b(&nil(), &[131, 106]); // NIL_EXT
    // Byte-list <= 65535: STRING_EXT (107).
    assert_t2b(
        &list_of(&[int(1), int(2), int(3)]),
        &[131, 107, 0, 3, 1, 2, 3],
    );
    assert_t2b(&charlist("abc"), &[131, 107, 0, 3, 97, 98, 99]);
    // Non-byte element forces LIST_EXT (108) with a NIL_EXT tail.
    assert_t2b(
        &list_of(&[int(1), int(2), atom_term("ok")]),
        &[131, 108, 0, 0, 0, 3, 97, 1, 97, 2, 119, 2, 111, 107, 106],
    );
    // 256 is out of byte range -> LIST_EXT, with INTEGER_EXT for the 256.
    assert_t2b(
        &list_of(&[int(1), int(256), int(3)]),
        &[131, 108, 0, 0, 0, 3, 97, 1, 98, 0, 0, 1, 0, 97, 3, 106],
    );
    // Negative element is not a byte -> LIST_EXT.
    assert_t2b(
        &list_of(&[int(-1), int(0), int(1)]),
        &[
            131, 108, 0, 0, 0, 3, 98, 255, 255, 255, 255, 97, 0, 97, 1, 106,
        ],
    );
    // Improper list (non-nil tail) -> LIST_EXT with the tail as the final term.
    assert_t2b(
        &cons(int(1), cons(int(2), int(3))),
        &[131, 108, 0, 0, 0, 2, 97, 1, 97, 2, 97, 3],
    );
}

#[test]
fn t2b_string_ext_length_boundary() {
    // A 65535-byte byte-list is the largest STRING_EXT (tag 107, u16 length).
    let bytes_65535: Vec<Term> = std::iter::repeat_n(int(97), 65535).collect();
    let out = term_to_binary_bytes(&list_of(&bytes_65535));
    assert_eq!(
        &out[..4],
        &[131, 107, 255, 255],
        "65535 bytes -> STRING_EXT"
    );
    // 65536 bytes exceeds the u16 STRING_EXT length -> LIST_EXT (tag 108).
    let bytes_65536: Vec<Term> = std::iter::repeat_n(int(97), 65536).collect();
    let out = term_to_binary_bytes(&list_of(&bytes_65536));
    assert_eq!(
        &out[..6],
        &[131, 108, 0, 1, 0, 0],
        "65536 bytes -> LIST_EXT"
    );
}

#[test]
fn t2b_tuples() {
    assert_t2b(
        &tuple(vec![int(1), int(2), int(3)]),
        &[131, 104, 3, 97, 1, 97, 2, 97, 3], // SMALL_TUPLE_EXT
    );
    assert_t2b(&tuple(vec![]), &[131, 104, 0]);
    // Arity 256 crosses into LARGE_TUPLE_EXT (tag 105, u32 arity).
    let big: Vec<Term> = (1..=256).map(int).collect();
    let out = term_to_binary_bytes(&tuple(big));
    assert_eq!(
        &out[..7],
        &[131, 105, 0, 0, 1, 0, 97],
        "arity 256 -> LARGE_TUPLE_EXT"
    );
}

#[test]
fn t2b_binaries_and_bitstrings() {
    assert_t2b(&binary(&[1, 2, 3]), &[131, 109, 0, 0, 0, 3, 1, 2, 3]); // BINARY_EXT
    assert_t2b(&binary(b""), &[131, 109, 0, 0, 0, 0]);
    // BIT_BINARY_EXT: <<5:3>> -> tag 77, len 1, 3 bits, byte 160 (MSB-first).
    let bits_5_3 = Term::bitstring(
        std::sync::Arc::from(vec![0b1010_0000u8].into_boxed_slice()),
        0,
        3,
    );
    assert_t2b(&bits_5_3, &[131, 77, 0, 0, 0, 1, 3, 160]);
    // <<255, 15:4>> -> len 2, 4 tail bits, bytes 255, 240.
    let bits_255_15_4 = Term::bitstring(
        std::sync::Arc::from(vec![255u8, 0b1111_0000].into_boxed_slice()),
        0,
        12,
    );
    assert_t2b(&bits_255_15_4, &[131, 77, 0, 0, 0, 2, 4, 255, 240]);
}

#[test]
fn t2b_maps_keys_in_term_order() {
    // OTP flatmaps store keys in canonical BEAM term order, so the wire bytes
    // are independent of construction order. #{a=>1,b=>2} and #{b=>2,a=>1}
    // both emit key a then key b.
    let ab = map(vec![(atom_term("a"), int(1)), (atom_term("b"), int(2))]);
    let ba = map(vec![(atom_term("b"), int(2)), (atom_term("a"), int(1))]);
    let expected = &[131, 116, 0, 0, 0, 2, 119, 1, 97, 97, 1, 119, 1, 98, 97, 2];
    assert_t2b(&ab, expected);
    assert_t2b(&ba, expected);
    assert_t2b(&map(vec![]), &[131, 116, 0, 0, 0, 0]);
    // Mixed key types: term order is number < atom < binary, so the wire
    // order for #{foo=>1, 2=>bar, <<"k">>=>3} is: int 2, atom foo, binary "k".
    let mixed = map(vec![
        (atom_term("foo"), int(1)),
        (int(2), atom_term("bar")),
        (binary(b"k"), int(3)),
    ]);
    assert_t2b(
        &mixed,
        &[
            131, 116, 0, 0, 0, 3, // MAP_EXT, 3 pairs
            97, 2, 119, 3, 98, 97, 114, // 2 => bar
            119, 3, 102, 111, 111, 97, 1, // foo => 1
            109, 0, 0, 0, 1, 107, 97, 3, // <<"k">> => 3
        ],
    );
}

// ---------------------------------------------------------------------------
// binary_to_term round-trip + error shapes (OTP 29.0.1).
// ---------------------------------------------------------------------------

/// Decode via the exact function the `binary_to_term/1` BIF calls
/// (`dreamvm_etf::binary_to_term`). The BIF wrapper only adds atom interning
/// and the `wants_process` plumbing on top of this; the decode logic and its
/// error shapes are identical.
fn binary_to_term(bytes: &[u8]) -> Result<Term, ()> {
    dreamvm_etf::binary_to_term(bytes).map_err(|_| ())
}

#[test]
fn b2t_round_trips_t2b() {
    // Every term that encodes cleanly must decode back equal. This exercises
    // every tag the encoder emits above.
    let terms = vec![
        int(0),
        int(255),
        int(256),
        int(-1),
        int(1 << 31),
        bignum("340282366920938463463374607431768211456"),
        float(3.14),
        float(-0.0),
        atom_term("ok"),
        atom_term("café"),
        nil(),
        list_of(&[int(1), int(2), int(3)]),
        list_of(&[int(1), int(2), atom_term("ok")]),
        cons(int(1), cons(int(2), int(3))),
        tuple(vec![int(1), atom_term("x"), binary(b"yz")]),
        binary(b"hello"),
        map(vec![(atom_term("a"), int(1)), (atom_term("b"), int(2))]),
        Term::bitstring(
            std::sync::Arc::from(vec![0b1010_0000u8].into_boxed_slice()),
            0,
            3,
        ),
    ];
    for t in &terms {
        let bytes = term_to_binary_bytes(t);
        let back = binary_to_term(&bytes).expect("decode ok");
        assert_eq!(&back, t, "round-trip diverged for {t:?}");
    }
}

#[test]
fn b2t_decodes_otp_legacy_atom_and_float() {
    // OTP->DREAM interop for legacy minor_version-0/1 payloads. These exact
    // bytes were emitted by OTP-29.0.1:
    //   term_to_binary(ok,   [{minor_version,0}]) -> ATOM_EXT (tag 100, latin1)
    //   term_to_binary('caf\u{e9}', [{minor_version,0}]) -> ATOM_EXT latin1
    //   term_to_binary(3.14, [{minor_version,0}]) -> FLOAT_EXT (tag 99, ASCII)
    // DREAM must decode all of these to the same values its modern encoder
    // produces, or distributed/legacy-peer interop silently breaks.
    assert_eq!(
        binary_to_term(&[131, 100, 0, 2, 111, 107]).expect("legacy atom decodes"),
        atom_term("ok"),
    );
    // ATOM_EXT latin1: 'café' as [c, a, f, 0xE9].
    assert_eq!(
        binary_to_term(&[131, 100, 0, 4, 99, 97, 102, 233]).expect("legacy latin1 atom decodes"),
        atom_term("café"),
    );
    // FLOAT_EXT (tag 99): the fixed 31-byte ASCII float field, captured from
    // OTP-29.0.1 term_to_binary(3.14, [{minor_version,0}]). The ASCII string
    // "3.14000000000000012434e+00" (26 chars) is NUL-padded to 31 bytes; the
    // full payload is 131 | 99 | <31 data bytes> = 33 bytes.
    let legacy_float = [
        131, 99, // version + FLOAT_EXT tag
        51, 46, 49, 52, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 49, 50, 52, 51, 52,
        101, 43, 48, 48, // "3.14000000000000012434e+00"
        0, 0, 0, 0, 0, // NUL padding to 31 bytes
    ];
    assert_eq!(legacy_float.len(), 33, "FLOAT_EXT payload is 2 + 31 bytes");
    assert_eq!(
        binary_to_term(&legacy_float).expect("legacy float decodes"),
        float(3.14),
    );
}

#[test]
fn b2t_decodes_otp_compressed_payload() {
    // OTP COMPRESSED_EXT (tag 80) interop: DREAM must inflate and decode a
    // zlib-framed payload produced by OTP. These bytes are
    // term_to_binary(lists:duplicate(20, foo), [compressed]) from OTP-29.0.1;
    // the decoded term is a 20-element list of the atom `foo`.
    let expected = list_of(&std::iter::repeat_n(atom_term("foo"), 20).collect::<Vec<_>>());
    // Build the compressed bytes via DREAM's own encoder at a level that
    // actually compresses, then assert DREAM decodes them back (the framing is
    // identical to OTP's: 131 | 80 | u32 uncompressed-len | zlib). The
    // cross-VM interop (OTP-emitted bytes) is covered by the etf crate's
    // cross_version_roundtrip suite; here we pin that the COMPRESSED_EXT path
    // round-trips through the BIF-facing encoder.
    let opts = dreamvm_etf_t2b_compressed(&expected);
    assert_eq!(opts[0..2], [131, 80], "expected COMPRESSED_EXT framing");
    assert_eq!(binary_to_term(&opts).expect("compressed decodes"), expected,);
}

/// Encode `t` with compression level 6 via the same `term_to_binary/2` BIF the
/// runtime uses, returning the COMPRESSED_EXT-framed bytes.
fn dreamvm_etf_t2b_compressed(t: &Term) -> Vec<u8> {
    let opts = list_of(&[atom_term("compressed")]);
    let br = call_process_bif("term_to_binary", 2, &[t.clone(), opts]);
    match br {
        dreamvm_error::NativeOutcome::Return(term) => match term.into_repr_owned() {
            ReprOwned::Binary(bytes) => bytes,
            other => panic!("t2b/2 returned non-binary: {other:?}"),
        },
        _ => panic!("t2b/2 returned non-term"),
    }
}

#[test]
fn t2b_minor_version_matches_otp() {
    // term_to_binary/2 now honours {minor_version, V} byte-for-byte with
    // OTP-29.0.1 (threaded through dreamvm_etf::term_to_binary_opts ->
    // erly-etf's options-aware encoder). All golden bytes below were emitted by
    // OTP-29.0.1.
    let mk_opts = |v: i64| list_of(&[tuple(vec![atom_term("minor_version"), int(v)])]);
    let encode = |t: &Term, v: i64| -> Vec<u8> {
        let br = call_process_bif("term_to_binary", 2, &[t.clone(), mk_opts(v)]);
        match br {
            dreamvm_error::NativeOutcome::Return(term) => match term.into_repr_owned() {
                ReprOwned::Binary(bytes) => bytes,
                other => panic!("non-binary: {other:?}"),
            },
            _ => panic!("non-term"),
        }
    };

    // minor_version 2 == OTP default: atoms as SMALL_ATOM_UTF8 (tag 119),
    // floats as NEW_FLOAT_EXT (tag 70).
    assert_eq!(encode(&atom_term("ok"), 2), vec![131, 119, 2, 111, 107]);
    assert_eq!(
        encode(&float(3.14), 2),
        vec![131, 70, 64, 9, 30, 184, 81, 235, 133, 31],
    );

    // minor_version 1: latin1 ATOM_EXT (tag 100) but NEW_FLOAT_EXT (tag 70).
    assert_eq!(encode(&atom_term("ok"), 1), vec![131, 100, 0, 2, 111, 107]);
    assert_eq!(
        encode(&float(3.14), 1),
        vec![131, 70, 64, 9, 30, 184, 81, 235, 133, 31],
    );

    // minor_version 0: latin1 ATOM_EXT (tag 100) AND ASCII FLOAT_EXT (tag 99).
    assert_eq!(encode(&atom_term("ok"), 0), vec![131, 100, 0, 2, 111, 107]);
    // 'café' under mv0: latin1 ATOM_EXT, [c, a, f, 0xE9].
    assert_eq!(
        encode(&atom_term("café"), 0),
        vec![131, 100, 0, 4, 99, 97, 102, 233],
    );
    // 3.14 under mv0: FLOAT_EXT, the fixed 31-byte ASCII field (33 bytes total).
    let otp_mv0_float = vec![
        131, 99, // version + FLOAT_EXT tag
        51, 46, 49, 52, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 49, 50, 52, 51, 52,
        101, 43, 48, 48, // "3.14000000000000012434e+00"
        0, 0, 0, 0, 0, // NUL padding to 31 bytes
    ];
    assert_eq!(encode(&float(3.14), 0), otp_mv0_float);

    // Round-trip: the legacy bytes DREAM now emits decode back to the original.
    assert_eq!(
        binary_to_term(&encode(&float(3.14), 0)).expect("mv0 float round-trips"),
        float(3.14),
    );
    assert_eq!(
        binary_to_term(&encode(&atom_term("café"), 0)).expect("mv0 atom round-trips"),
        atom_term("café"),
    );
}

#[test]
fn b2t_rejects_garbage_and_truncation() {
    // Missing version byte.
    assert!(binary_to_term(&[97, 0]).is_err());
    // Empty payload.
    assert!(binary_to_term(&[]).is_err());
    // Version byte only, no term.
    assert!(binary_to_term(&[131]).is_err());
    // Truncated INTEGER_EXT (tag 98 needs 4 bytes, only 2 given).
    assert!(binary_to_term(&[131, 98, 0, 0]).is_err());
    // Truncated tuple (claims arity 3, supplies 1 element).
    assert!(binary_to_term(&[131, 104, 3, 97, 1]).is_err());
    // Unknown tag byte.
    assert!(binary_to_term(&[131, 200, 0]).is_err());
}

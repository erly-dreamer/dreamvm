//! Golden-value oracle for `erlang:phash/2` -- the LEGACY portable hash.
//!
//! `phash/2` is the deprecated-but-still-present sibling of `phash2/2`. It is
//! backed by OTP's `make_hash` (NOT `make_hash2`): a separate, frozen
//! algorithm with its own per-type "FUNNY_NUMBER" constants. `dict` and `sets`
//! place buckets with it (`dict:get_slot/2 -> erlang:phash(Key, Slots)`), so
//! the value must match C BEAM bit-for-bit -- a wrong hash silently corrupts
//! bucket distribution, and any code that observes `phash/2` directly would
//! diverge.
//!
//! Every value asserted here was captured from the `mise.toml`-pinned
//! reference, **OTP 29.0.1**, via `escript`:
//!
//! ```erlang
//! Full = erlang:phash(Term, 1 bsl 32).  %% the 2^32 special case:
//!                                        %% Full = make_hash(Term) + 1
//! Reduced = erlang:phash(Term, Range).   %% = 1 + (make_hash(Term) rem Range)
//! ```
//!
//! These are not constructed/aspirational values: they are what OTP-29.0.1
//! actually returned. If any assertion here fails, DREAM's `phash/2` has
//! diverged from C BEAM -- fix the implementation, never the golden value.
//!
//! OTP sources: `erts/emulator/beam/erl_term_hashing.c` `make_hash`;
//! `erts/emulator/beam/bif.c` `phash_2`.

use std::str::FromStr;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::{Atom, Pid};
use num_bigint::BigInt;

// ---------------------------------------------------------------------------
// Term-construction helpers (mirror tests/phash2_oracle.rs)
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
    Term::bigint(BigInt::from_str(s).expect("valid bigint literal"))
}
fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}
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

fn phash(t: &Term, range: i64) -> i64 {
    let args = [t.clone(), int(range)];
    let br = (find_bif("phash", 2).func)(&args);
    let r = match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!("phash/2 is non-trapping")
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("phash/2 does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("phash/2 is not an HO BIF")
        }
    };
    match r.into_repr_owned() {
        ReprOwned::Int(n) => n,
        other => panic!("phash/2 returned non-int: {other:?}"),
    }
}

/// `phash(T, 2^32)` == `make_hash(T) + 1`. The OTP "no modulus" special case.
fn full(t: &Term) -> i64 {
    phash(t, 1i64 << 32)
}

/// Assert `phash(T, 2^32)` against the OTP-29.0.1 golden capture, and verify
/// the in-range reduction agrees with `1 + ((Full - 1) rem Range)`.
#[track_caller]
fn assert_golden(t: &Term, full_2pow32: i64) {
    assert_eq!(
        full(t),
        full_2pow32,
        "phash(T, 2^32) mismatch vs OTP-29.0.1"
    );
    // make_hash = Full - 1. The reduced value must equal 1 + (hash rem Range).
    let hash = (full_2pow32 - 1) as u64;
    for range in [3i64, 17, 256, 1000, 65535] {
        let expect = 1 + (hash % range as u64) as i64;
        assert_eq!(
            phash(t, range),
            expect,
            "phash(T, {range}) is not 1 + (make_hash rem Range)"
        );
    }
}

// ---------------------------------------------------------------------------
// Integers (small, boundary, i64, bignum)
// ---------------------------------------------------------------------------

#[test]
fn small_integers() {
    assert_golden(&int(0), 1);
    assert_golden(&int(1), 2788898428);
    assert_golden(&int(42), 1169616943);
    assert_golden(&int(-1), 1680185270);
    assert_golden(&int(-42), 1848304563);
    assert_golden(&int(127), 2002781958);
    assert_golden(&int(255), 2499495046);
    assert_golden(&int(256), 1920229268);
    assert_golden(&int((1 << 27) - 1), 1192343453);
    assert_golden(&int(1 << 27), 2147483673);
    assert_golden(&int(1234567890123456789), 1523957594);
    assert_golden(&int(-1234567890123456789), 256923064);
}

#[test]
fn integer_small_big_boundary() {
    // OTP's MAX_SMALL = 2^59 - 1, MIN_SMALL = -2^59 (64-bit). make_hash treats
    // smalls and bignums identically (OTP comment: "the exact same thing as
    // the hashing of smalls"), so the value-based classification must agree
    // with OTP regardless of DREAM's i64 storage.
    assert_golden(&int(1 << 31), 385); // 2^31
    assert_golden(&int((1 << 59) - 1), 3114282913); // max small
    assert_golden(&int(-(1 << 59)), 2147489129); // min small
    assert_golden(&int(1 << 59), 2147483673); // first bignum
    assert_golden(&int(i64::MAX), 966799625);
    assert_golden(&int(i64::MIN), 87681);
    // 2^63 exceeds i64::MAX -> DREAM stores it as a BigInt; the bignum-path
    // hash must still match OTP (and equals the i64-stored 2^59/2^27 by a
    // genuine make_hash collision -- 2147483673 -- which is fine: it is the
    // real OTP value).
    assert_golden(&bignum("9223372036854775808"), 385); // 2^63
}

#[test]
fn bignums() {
    assert_golden(&bignum("123456789012345678901234567890"), 2723083119);
    assert_golden(&bignum("-123456789012345678901234567890"), 1505784947);
    assert_golden(&bignum("18446744073709551616"), 2788898428); // 2^64
}

// ---------------------------------------------------------------------------
// Floats
// ---------------------------------------------------------------------------

#[test]
fn floats() {
    assert_golden(&float(0.0), 1);
    // -0.0 normalises to +0.0, so it hashes identically.
    assert_golden(&float(-0.0), 1);
    assert_golden(&float(1.5), 1073217537);
    assert_golden(&float(1.25), 1072955393);
    assert_golden(&float(-2.5), 3221487617);
}

// ---------------------------------------------------------------------------
// Atoms (incl. unicode latin1-clutch path) and nil
// ---------------------------------------------------------------------------

#[test]
fn atoms() {
    assert_golden(&atom_term("ok"), 1884);
    assert_golden(&atom_term("error"), 7117155);
    assert_golden(&atom_term("undefined"), 180132085);
    assert_golden(&atom_term("a"), 98);
    assert_golden(&atom_term("hello_world"), 84192277);
    // 'café' -- the e-acute exercises the latin1 clutch (U+00E9 -> C3 A9).
    assert_golden(&atom_term("café"), 432202);
}

#[test]
fn nil_term() {
    // make_hash(nil) = 0*FUNNY_NUMBER3 + 1 = 1; +1 -> 2.
    assert_golden(&nil(), 2);
}

// ---------------------------------------------------------------------------
// Lists (proper, string-optimised, improper, nested)
// ---------------------------------------------------------------------------

#[test]
fn lists() {
    assert_golden(&list_of(&[int(1), int(2), int(3)]), 3336869158);
    assert_golden(&charlist("abc"), 3654580166);
    assert_golden(&cons(int(1), cons(int(2), int(3))), 265598415); // improper [1,2|3]
    assert_golden(
        &list_of(&[int(1), list_of(&[int(2), int(3)]), int(4)]),
        2861629085,
    );
    assert_golden(
        &list_of(&[atom_term("a"), atom_term("b"), atom_term("c")]),
        1373507298,
    );
    assert_golden(
        &charlist("the quick brown fox jumps over the lazy dog"),
        3096170061,
    );
}

// ---------------------------------------------------------------------------
// Tuples (empty, nested, mixed)
// ---------------------------------------------------------------------------

#[test]
fn tuples() {
    assert_golden(&tuple(vec![]), 1);
    assert_golden(&tuple(vec![int(1)]), 381724171);
    assert_golden(&tuple(vec![int(1), int(2), int(3)]), 4267354534);
    assert_golden(
        &tuple(vec![atom_term("ok"), int(42), charlist("x")]),
        3308523594,
    );
    assert_golden(
        &tuple(vec![
            int(1),
            tuple(vec![int(2), int(3)]),
            list_of(&[int(4), int(5)]),
        ]),
        1891526092,
    );
}

// ---------------------------------------------------------------------------
// Binaries (empty, short, exactly 13 bytes, long, raw bytes)
// ---------------------------------------------------------------------------

#[test]
fn binaries() {
    assert_golden(&binary(b""), 1);
    assert_golden(&binary(b"abc"), 1972007566);
    assert_golden(&binary(&[1, 2, 3, 4, 5]), 4007709693);
    assert_golden(&binary(b"0123456789abc"), 1305345683); // 13 bytes
    assert_golden(
        &binary(b"the quick brown fox jumps over the lazy dog 0123456789"),
        2223750257,
    );
}

// ---------------------------------------------------------------------------
// Maps (make_hash defers to make_hash2 for the MAP_DEF arm)
// ---------------------------------------------------------------------------

#[test]
fn maps() {
    assert_golden(&map(vec![]), 1113425985);
    assert_golden(&map(vec![(atom_term("a"), int(1))]), 1670235874);
    assert_golden(
        &map(vec![
            (atom_term("a"), int(1)),
            (atom_term("b"), int(2)),
            (atom_term("c"), int(3)),
        ]),
        3185656567,
    );
}

#[test]
fn map_hash_is_pair_order_independent() {
    // make_hash defers maps to make_hash2, whose per-pair xor fold is order
    // independent. DREAM stores maps term-sorted, but any pair order must
    // produce the same legacy hash.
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
    assert_eq!(full(&forward), full(&reversed));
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
    assert_golden(&term, 1355129248);
}

// ---------------------------------------------------------------------------
// The dict key shapes rebar3 exercises (rebar_state:new/1 -> dict:store/3 ->
// dict:get_slot/2 -> erlang:phash(Key, Slots)).
// ---------------------------------------------------------------------------

#[test]
fn rebar3_dict_key_shapes() {
    assert_golden(&atom_term("rebar3"), 126584916);
    assert_golden(
        &tuple(vec![atom_term("default_formatters"), nil()]),
        3041312177,
    );
}

// ---------------------------------------------------------------------------
// 1-based range reduction: phash(T, Range) returns 1 .. Range.
// Reference: {1,2,3}, make_hash + 1 = 4267354534 -> make_hash = 4267354533.
// final = 1 + (make_hash rem Range). Captured from OTP-29.0.1.
// ---------------------------------------------------------------------------

#[test]
fn range_reduction_is_one_based() {
    let t = tuple(vec![int(1), int(2), int(3)]);
    assert_eq!(phash(&t, 1), 1);
    assert_eq!(phash(&t, 2), 2);
    assert_eq!(phash(&t, 10), 4);
    assert_eq!(phash(&t, 100), 34);
    assert_eq!(phash(&t, 1000), 534);
    assert_eq!(phash(&t, 65536), 43430);
    // Range = 2^32: special case, make_hash + 1 unreduced.
    assert_eq!(phash(&t, 1i64 << 32), 4267354534);
}

#[test]
fn rejects_bad_range() {
    let t = int(1);
    // Range must be >= 1; 0 is badarg.
    assert!(
        (find_bif("phash", 2).func)(&[t.clone(), int(0)])
            .into_sync_result()
            .is_err()
    );
    // Negative range is badarg.
    assert!(
        (find_bif("phash", 2).func)(&[t.clone(), int(-5)])
            .into_sync_result()
            .is_err()
    );
    // Range > 2^32 is badarg.
    assert!(
        (find_bif("phash", 2).func)(&[t.clone(), int((1i64 << 32) + 1)])
            .into_sync_result()
            .is_err()
    );
    // Non-integer range is badarg.
    assert!(
        (find_bif("phash", 2).func)(&[t.clone(), atom_term("x")])
            .into_sync_result()
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Identity types: pid. Constructed with the exact field values whose
// OTP-29.0.1 phash we captured. make_hash uses only the pid number (id);
// serial is not hashed.
// ---------------------------------------------------------------------------

fn node_atom() -> Atom {
    Atom::from_utf8(b"nonode@nohost").expect("valid node atom")
}

#[test]
fn pid_hashes_id_only() {
    // c:pid(0,42,0) and c:pid(0,42,7) phash identically -- serial not hashed.
    let p_ser0 = Term::pid(dreamvm_term::Pid::external(Pid::new(node_atom(), 42, 0, 0)));
    let p_ser7 = Term::pid(dreamvm_term::Pid::external(Pid::new(node_atom(), 42, 7, 0)));
    assert_eq!(full(&p_ser0), 2887412555);
    assert_eq!(full(&p_ser7), 2887412555);

    let p_1000 = Term::pid(dreamvm_term::Pid::external(Pid::new(
        node_atom(),
        1000,
        3,
        0,
    )));
    assert_eq!(full(&p_1000), 185375076);
}

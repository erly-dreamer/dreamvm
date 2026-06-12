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

use std::str::FromStr;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_term::{Repr, Term};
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
    Term(Repr::Nil)
}
fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}
fn tuple(elems: Vec<Term>) -> Term {
    Term(Repr::Tuple(Box::new(elems)))
}
fn binary(bytes: &[u8]) -> Term {
    Term(Repr::Binary(Box::new(bytes.to_vec())))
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

fn phash2_1(t: &Term) -> i64 {
    let br = (find_bif("phash2", 1).func)(std::slice::from_ref(t)).expect("phash2/1 ok");
    let r = match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    match r.into_repr() {
        Repr::Int(n) => n,
        other => panic!("phash2/1 returned non-int: {other:?}"),
    }
}

fn phash2_2(t: &Term, range: i64) -> i64 {
    let args = [t.clone(), int(range)];
    let br = (find_bif("phash2", 2).func)(&args).expect("phash2/2 ok");
    let r = match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    match r.into_repr() {
        Repr::Int(n) => n,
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
    assert!((find_bif("phash2", 2).func)(&[t.clone(), int(0)]).is_err());
    // Negative range is badarg.
    assert!((find_bif("phash2", 2).func)(&[t.clone(), int(-5)]).is_err());
    // Range > 2^32 is badarg.
    assert!((find_bif("phash2", 2).func)(&[t.clone(), int((1i64 << 32) + 1)]).is_err());
    // Non-integer range is badarg.
    assert!((find_bif("phash2", 2).func)(&[t.clone(), atom_term("x")]).is_err());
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
    let p_ser0 = Term(Repr::Pid(Box::new(Pid::new(node_atom(), 42, 0, 0).into())));
    let p_ser7 = Term(Repr::Pid(Box::new(Pid::new(node_atom(), 42, 7, 0).into())));
    assert_eq!(full_hash(&p_ser0), 4127019840);
    assert_eq!(phash2_1(&p_ser0), 100488000);
    // Serial must not change the hash.
    assert_eq!(full_hash(&p_ser7), 4127019840);

    let p_1000 = Term(Repr::Pid(Box::new(
        Pid::new(node_atom(), 1000, 3, 0).into(),
    )));
    assert_eq!(full_hash(&p_1000), 776224933);
    assert_eq!(phash2_1(&p_1000), 105136293);
}

#[test]
fn ref_hashes_first_id_word_only() {
    // Captured from OTP-29.0.1: a ref with first id word 176016 hashes to
    // 3520065689 (full) / 30404761 (masked). Only ids[0] participates.
    let r = Ref::new(node_atom(), 0, &[176016, 2413297668, 2627827585]).expect("valid ref");
    let term = Term(Repr::Ref(Box::new(r.into())));
    assert_eq!(full_hash(&term), 3520065689);
    assert_eq!(phash2_1(&term), 30404761);
}

#[test]
fn port_hashes_64bit_number() {
    // Captured from OTP-29.0.1: port number 0 hashes to 2167609773 (full) /
    // 20126125 (masked).
    let p = Port::new(node_atom(), 0, 0);
    let term = Term(Repr::Port(Box::new(p.into())));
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
    let br =
        (find_bif("term_to_binary", 1).func)(std::slice::from_ref(t)).expect("term_to_binary/1 ok");
    let r = match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    match r.into_repr() {
        Repr::Binary(bytes) => *bytes,
        other => panic!("term_to_binary/1 returned non-binary: {other:?}"),
    }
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

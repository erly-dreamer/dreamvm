//! Direct tests for the native `binary:decode_unsigned/{1,2}` BIFs.
//!
//! These are genuine NIFs in OTP (`erl_bif_binary.c`,
//! `do_decode_unsigned`); `binary.erl` bodies are
//! `erlang:nif_error(undef)`. DREAM reimplements them natively in
//! `src/binary_mod.rs`, so a divergence here is a BIF bug, not bytecode.
//!
//! Golden values were captured from the `mise.toml`-pinned OTP (29.0.5) via
//! `escript`, running the identical call on the reference VM:
//!
//! ```erlang
//! binary:decode_unsigned(<<169,138,199>>)     => 11111111
//! binary:decode_unsigned(<<169,138,199>>, little) => 13077161
//! binary:decode_unsigned(<<>>)                => 0
//! ```
//!
//! Coverage: both endiannesses, empty input, bignum results, leading-zero
//! stripping, and invalid input or endianness.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::Term;
use erly_symbols::Atom;
use num_bigint::BigInt as NumBigInt;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::int(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn binary(bytes: Vec<u8>) -> Term {
    Term::binary(bytes)
}

fn bignum(n: NumBigInt) -> Term {
    Term::bigint_or_int(n)
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "binary" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF binary:{function}/{arity} not in registry"))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(function, arity).func)(args).into_sync_result()
}

// ---------------------------------------------------------------------------
// decode_unsigned/1 -- defaults to big endian
// ---------------------------------------------------------------------------

#[test]
fn decode_unsigned_1_big_endian() {
    // OTP: binary:decode_unsigned(<<169,138,199>>) => 11111111
    let r = call("decode_unsigned", 1, &[binary(vec![169, 138, 199])]).unwrap();
    assert_eq!(r, int(11_111_111));
}

#[test]
fn decode_unsigned_1_empty_is_zero() {
    // OTP: binary:decode_unsigned(<<>>) => 0
    let r = call("decode_unsigned", 1, &[binary(vec![])]).unwrap();
    assert_eq!(r, int(0));
}

#[test]
fn decode_unsigned_1_strips_leading_zero_bytes() {
    // OTP: binary:decode_unsigned(<<0,0,5>>) => 5
    let r = call("decode_unsigned", 1, &[binary(vec![0, 0, 5])]).unwrap();
    assert_eq!(r, int(5));
}

#[test]
fn decode_unsigned_1_bignum_result() {
    // OTP: binary:decode_unsigned(<<1,0,0,0,0,0,0,0,0,0,0>>)
    //        => 1208925819614629174706176  (== 1 bsl 80)
    let bytes = {
        let mut v = vec![1u8];
        v.extend(std::iter::repeat_n(0u8, 10));
        v
    };
    let r = call("decode_unsigned", 1, &[binary(bytes)]).unwrap();
    assert_eq!(r, bignum(NumBigInt::from(1u8) << 80));
}

// ---------------------------------------------------------------------------
// decode_unsigned/2 -- explicit endianness
// ---------------------------------------------------------------------------

#[test]
fn decode_unsigned_2_little_endian() {
    // OTP: binary:decode_unsigned(<<169,138,199>>, little) => 13077161
    let r = call(
        "decode_unsigned",
        2,
        &[binary(vec![169, 138, 199]), atom_term("little")],
    )
    .unwrap();
    assert_eq!(r, int(13_077_161));
}

#[test]
fn decode_unsigned_2_little_endian_strips_msb_side_zeros() {
    // OTP: binary:decode_unsigned(<<5,0,0>>, little) => 5
    // Little-endian: the MSB side is the trailing bytes.
    let r = call(
        "decode_unsigned",
        2,
        &[binary(vec![5, 0, 0]), atom_term("little")],
    )
    .unwrap();
    assert_eq!(r, int(5));
}

#[test]
fn decode_unsigned_2_big_endian_matches_arity_1() {
    // OTP: binary:decode_unsigned(<<169,138,199>>, big) => 11111111
    let r = call(
        "decode_unsigned",
        2,
        &[binary(vec![169, 138, 199]), atom_term("big")],
    )
    .unwrap();
    assert_eq!(r, int(11_111_111));
}

// ---------------------------------------------------------------------------
// decode_unsigned badarg edges
// ---------------------------------------------------------------------------

#[test]
fn decode_unsigned_1_non_binary_is_badarg() {
    // OTP: binary:decode_unsigned([1,2,3]) => badarg; integer arg likewise.
    let err = call("decode_unsigned", 1, &[int(42)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn decode_unsigned_2_bad_endianness_atom_is_badarg() {
    // OTP: binary:decode_unsigned(<<1>>, middle) => badarg
    let err = call(
        "decode_unsigned",
        2,
        &[binary(vec![1]), atom_term("middle")],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}

// ---------------------------------------------------------------------------
// Round-trip property: decode . encode == identity on a spread of magnitudes.
// ---------------------------------------------------------------------------

#[test]
fn encode_then_decode_is_identity_big_endian() {
    for &n in &[0i64, 1, 255, 256, 65_535, 65_536, 16_777_215, 11_111_111] {
        let enc = call("encode_unsigned", 1, &[int(n)]).unwrap();
        let dec = call("decode_unsigned", 1, &[enc]).unwrap();
        assert_eq!(dec, int(n), "round-trip failed for {n}");
    }
}

#[test]
fn encode_then_decode_is_identity_little_endian() {
    for &n in &[0i64, 1, 255, 256, 65_535, 65_536, 16_777_215, 11_111_111] {
        let enc = call("encode_unsigned", 2, &[int(n), atom_term("little")]).unwrap();
        let dec = call("decode_unsigned", 2, &[enc, atom_term("little")]).unwrap();
        assert_eq!(dec, int(n), "little-endian round-trip failed for {n}");
    }
}

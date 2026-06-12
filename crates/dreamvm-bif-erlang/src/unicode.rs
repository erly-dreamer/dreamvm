//! `unicode:` module BIFs.
//!
//! OTP ships `unicode.beam` as a thin Erlang wrapper around a set of NIFs.
//! The NIF-stub bodies (`erlang:nif_error(undef)`) become real undef
//! exceptions when DREAM autoloads `unicode.beam` without supplying the
//! native bindings. The wrappers (`characters_to_list/1`,
//! `characters_to_binary/1`, ...) catch the undef and re-raise via
//! `erlang:error/3` carrying their argument list -- which makes
//! `unicode:characters_to_list/2` the FIRST primitive on Elixir's boot path
//! (called from `string:to_integer/1` via `elixir:parse_otp_release/0`).
//!
//! DREAM provides native implementations of the chardata conversion BIFs.
//! The model is "flatten chardata to a list of codepoints" -- the same
//! contract as OTP's `unicode_string_to_charlist` and friends.
//!
//! ## OTP sources
//!
//! - `lib/stdlib/src/unicode.erl` -- the wrapper module.
//! - `erts/emulator/nifs/common/erl_unicode_nif.c` -- the NIF bodies.
//! - The chardata grammar lives in `unicode.erl`'s type spec:
//!   `chardata() = charlist() | unicode_binary()`,
//!   `charlist() = maybe_improper_list(char() | unicode_binary() | charlist(),
//!                 unicode_binary() | [])`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Walk `data` as chardata, append each decoded codepoint to `out`. The
/// chardata grammar:
///
/// - `Nil` -- empty list, contributes nothing.
/// - `Cons(head, tail)` -- both head and tail are themselves chardata. The
///   tail may be a non-list "rest binary" terminator.
/// - `Int(cp)` -- a single codepoint, validated against `0..=0x10FFFF`
///   (excluding the surrogate range `0xD800..=0xDFFF`).
/// - `Binary(bytes)` -- bytes interpreted as UTF-8 (the default encoding
///   per `characters_to_list(Data) == characters_to_list(Data, unicode)`).
///
/// Returns `Ok(())` on a fully consumed input, `Err(...)` on a true type
/// error (raises `error:badarg` at the caller), or a tuple-shaped failure
/// for incomplete / invalid UTF-8 captured at the leaf binary.
///
/// The encoding axis (utf8 / latin1) is carried by the caller; this helper
/// does not branch on it -- `characters_to_list(Data)` and
/// `characters_to_list(Data, utf8)` both pin to UTF-8 decoding here.
fn flatten_chardata_utf8(data: &Term, out: &mut Vec<i64>) -> Result<(), Exception> {
    match &data.0 {
        Repr::Nil => Ok(()),
        Repr::Cons(cell) => {
            flatten_chardata_utf8(&cell.0, out)?;
            flatten_chardata_utf8(&cell.1, out)
        }
        Repr::Int(cp) => {
            validate_codepoint(*cp)?;
            out.push(*cp);
            Ok(())
        }
        Repr::Binary(bytes) => {
            decode_utf8_to_codepoints(bytes, out)?;
            Ok(())
        }
        // Anything else (atom, tuple, pid, float, etc.) is a type error.
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Append the codepoints encoded in `bytes` (as UTF-8) to `out`. Stops at
/// the first malformed byte sequence with an error (matching OTP's
/// `{error, Encoded, Rest}` shape would require returning a rich result;
/// for the boot-path consumers we surface as `error:badarg` because the
/// callers do not pattern-match the rich form).
///
/// Phase-4 expediency: invalid UTF-8 in a chardata binary raises `badarg`
/// rather than returning `{error, Encoded, Rest}`. The boot path never
/// passes invalid UTF-8; if a Phase-5 consumer surfaces a `{error, ...}`
/// match against this BIF, switch to the OTP rich-result shape then.
fn decode_utf8_to_codepoints(bytes: &[u8], out: &mut Vec<i64>) -> Result<(), Exception> {
    match std::str::from_utf8(bytes) {
        Ok(s) => {
            for ch in s.chars() {
                out.push(ch as i64);
            }
            Ok(())
        }
        Err(_) => Err(Exception::badarg_no_interner()),
    }
}

fn validate_codepoint(cp: i64) -> Result<(), Exception> {
    if (0..=0x10FFFF).contains(&cp) && !(0xD800..=0xDFFF).contains(&cp) {
        Ok(())
    } else {
        Err(Exception::badarg_no_interner())
    }
}

/// Build a proper-list `Term` from a vector of codepoints.
fn codepoints_to_list(codepoints: Vec<i64>) -> Term {
    let mut tail = Term::nil();
    for cp in codepoints.into_iter().rev() {
        tail = Term(Repr::Cons(Box::new((Term::int(cp), tail))));
    }
    tail
}

// ---------------------------------------------------------------------------
// unicode:characters_to_list/1
// ---------------------------------------------------------------------------

/// `unicode:characters_to_list/1` -- flatten chardata to a proper list of
/// codepoints, using `unicode` (UTF-8) as the input encoding.
///
/// Equivalent to `characters_to_list(Data, unicode)`. OTP's wrapper at
/// `lib/stdlib/src/unicode.erl` delegates to the same NIF entry; DREAM
/// short-circuits the wrapper layer with a native conversion.
///
/// On a type error (a non-chardata leaf like a tuple), raises
/// `error:badarg`. On valid input, returns the flat codepoint list.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_list", arity = 1, cost = 1)]
pub fn bif_characters_to_list_1(data: Term) -> Result<Term, Exception> {
    // The TOP-LEVEL chardata must be a list (or empty `[]`) or a unicode
    // binary. OTP rejects a bare integer / atom / tuple at the entry point
    // even though those types are allowed inside a charlist's structure
    // (an Int at top level is just a codepoint, not chardata).
    match &data.0 {
        Repr::Nil | Repr::Cons(_) | Repr::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let mut out = Vec::new();
    flatten_chardata_utf8(&data, &mut out)?;
    Ok(codepoints_to_list(out))
}

// ---------------------------------------------------------------------------
// unicode:characters_to_list/2
// ---------------------------------------------------------------------------

/// `unicode:characters_to_list/2` -- flatten chardata to a proper list of
/// codepoints, with an explicit input encoding.
///
/// The encoding argument is one of the atoms `unicode`, `utf8`, `latin1`,
/// or an `{utf16, BigOrLittle}` / `{utf32, BigOrLittle}` tuple. The two
/// codepoint-stream encodings (`unicode` and `utf8`) are aliases. For
/// `latin1`, each byte in a binary leaf decodes 1-to-1 to a codepoint
/// (Latin-1 is a single-byte subset of Unicode).
///
/// UTF-16 / UTF-32 binary inputs are not used on the v0.5 boot path
/// (Elixir + Phoenix consume `unicode` / `utf8` exclusively); surfacing
/// one would raise `error:badarg` via the catch-all arm below, prompting
/// implementation when the probe names a real consumer.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_list", arity = 2, cost = 1)]
pub fn bif_characters_to_list_2(data: Term, encoding: Term) -> Result<Term, Exception> {
    match &data.0 {
        Repr::Nil | Repr::Cons(_) | Repr::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let mut out = Vec::new();
    match &encoding.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "unicode" | "utf8" => flatten_chardata_utf8(&data, &mut out)?,
            "latin1" => flatten_chardata_latin1(&data, &mut out)?,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(codepoints_to_list(out))
}

// ---------------------------------------------------------------------------
// unicode:characters_to_binary/{1,2,3}
// ---------------------------------------------------------------------------

/// `unicode:characters_to_binary/1` -- flatten chardata to a UTF-8 binary.
///
/// Same shape as `characters_to_list/1` but the result is encoded back into
/// UTF-8 as a binary.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 1, cost = 1)]
pub fn bif_characters_to_binary_1(data: Term) -> Result<Term, Exception> {
    match &data.0 {
        Repr::Nil | Repr::Cons(_) | Repr::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let mut out = Vec::new();
    flatten_chardata_utf8(&data, &mut out)?;
    Ok(codepoints_to_binary(&out))
}

/// `unicode:characters_to_binary/2` -- encoding-aware flatten to binary.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 2, cost = 1)]
pub fn bif_characters_to_binary_2(data: Term, in_encoding: Term) -> Result<Term, Exception> {
    match &data.0 {
        Repr::Nil | Repr::Cons(_) | Repr::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let mut out = Vec::new();
    match &in_encoding.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "unicode" | "utf8" => flatten_chardata_utf8(&data, &mut out)?,
            "latin1" => flatten_chardata_latin1(&data, &mut out)?,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(codepoints_to_binary(&out))
}

// ---------------------------------------------------------------------------
// unicode:bin_is_7bit/1
// ---------------------------------------------------------------------------

/// `unicode:bin_is_7bit(Binary) -> boolean()`
///
/// Returns `true` if every byte in `Binary` is less than 128 (i.e. fits in
/// 7-bit ASCII), `false` otherwise.
///
/// **Non-binary argument behaviour**: the OTP NIF (`erl_unicode.c:unicode_bin_is_7bit_1`)
/// calls `erts_get_aligned_binary_bytes` which returns NULL for non-binary inputs,
/// causing the BIF to return `am_false` -- NOT `badarg`. The spec says
/// `Binary :: binary()` but the implementation is permissive.  DREAM matches
/// the observable NIF behaviour: non-binaries return `false`.
///
/// OTP probe (OTP 29.0.1):
/// - `unicode:bin_is_7bit(<<1,2,127>>)` -> `true`
/// - `unicode:bin_is_7bit(<<1,2,128>>)` -> `false`
/// - `unicode:bin_is_7bit(<<>>)` -> `true`
/// - `unicode:bin_is_7bit(foo)` -> `false` (not badarg)
///
/// OTP source: `erts/emulator/beam/erl_unicode.c` `unicode_bin_is_7bit_1`;
/// `erts/emulator/beam/bif.tab` line 510.
#[dreamvm_bif_macro::bif(module = "unicode", name = "bin_is_7bit", arity = 1, cost = 1)]
pub fn bif_bin_is_7bit_1(data: Term) -> Result<Term, Exception> {
    let is_7bit = match &data.0 {
        Repr::Binary(bytes) => bytes.iter().all(|&b| b < 128),
        // Non-binary: match OTP NIF behaviour (returns false, not badarg).
        _ => false,
    };
    if is_7bit {
        Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"true").expect("true atom"),
        ))
    } else {
        Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"false").expect("false atom"),
        ))
    }
}

// ---------------------------------------------------------------------------
// unicode:characters_to_binary/3
// ---------------------------------------------------------------------------

/// `unicode:characters_to_binary/3` -- in + out encoding.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 3, cost = 1)]
pub fn bif_characters_to_binary_3(
    data: Term,
    in_encoding: Term,
    out_encoding: Term,
) -> Result<Term, Exception> {
    match &data.0 {
        Repr::Nil | Repr::Cons(_) | Repr::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let mut codepoints = Vec::new();
    match &in_encoding.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "unicode" | "utf8" => flatten_chardata_utf8(&data, &mut codepoints)?,
            "latin1" => flatten_chardata_latin1(&data, &mut codepoints)?,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    }
    match &out_encoding.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "unicode" | "utf8" => Ok(codepoints_to_binary(&codepoints)),
            "latin1" => {
                let mut bytes = Vec::with_capacity(codepoints.len());
                for &cp in &codepoints {
                    if !(0..=0xFF).contains(&cp) {
                        return Err(Exception::badarg_no_interner());
                    }
                    bytes.push(cp as u8);
                }
                Ok(Term::binary(bytes))
            }
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Encode a flat codepoint vector as a UTF-8 byte vector.
fn codepoints_to_binary(codepoints: &[i64]) -> Term {
    let mut out = Vec::with_capacity(codepoints.len());
    for &cp in codepoints {
        if let Some(ch) = char::from_u32(cp as u32) {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            out.extend_from_slice(s.as_bytes());
        }
    }
    Term::binary(out)
}

/// Latin-1 variant of [`flatten_chardata_utf8`]: binary leaves decode
/// byte-for-byte instead of as UTF-8 sequences (each byte's value IS the
/// codepoint, since Latin-1 occupies U+0000..U+00FF).
fn flatten_chardata_latin1(data: &Term, out: &mut Vec<i64>) -> Result<(), Exception> {
    match &data.0 {
        Repr::Nil => Ok(()),
        Repr::Cons(cell) => {
            flatten_chardata_latin1(&cell.0, out)?;
            flatten_chardata_latin1(&cell.1, out)
        }
        Repr::Int(cp) => {
            validate_codepoint(*cp)?;
            out.push(*cp);
            Ok(())
        }
        Repr::Binary(bytes) => {
            for &b in bytes.iter() {
                out.push(b as i64);
            }
            Ok(())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(cps: &[i64]) -> Term {
        cps.iter().rev().fold(Term::nil(), |acc, &cp| {
            Term(Repr::Cons(Box::new((Term::int(cp), acc))))
        })
    }
    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    #[test]
    fn characters_to_list_1_flat_ascii_list_is_identity() {
        let input = list(&[65, 66, 67]); // "ABC"
        let r = bif_characters_to_list_1_inner(input).unwrap();
        assert_eq!(r, list(&[65, 66, 67]));
    }

    #[test]
    fn characters_to_list_1_binary_utf8_decodes_to_codepoints() {
        let r = bif_characters_to_list_1_inner(Term::binary("héllo".as_bytes().to_vec())).unwrap();
        // 'h' 'é' (0xE9) 'l' 'l' 'o'
        assert_eq!(r, list(&[0x68, 0xE9, 0x6C, 0x6C, 0x6F]));
    }

    #[test]
    fn characters_to_list_1_invalid_utf8_binary_raises_badarg() {
        let r = bif_characters_to_list_1_inner(Term::binary(vec![0xFF, 0xFE]));
        assert!(r.is_err());
    }

    #[test]
    fn characters_to_list_1_nested_iolist_flattens() {
        // ["A", [<<"B">>, [67]], <<"D">>] -> "ABCD"
        let inner_inner = list(&[67]);
        let inner = Term(Repr::Cons(Box::new((
            Term::binary(b"B".to_vec()),
            Term(Repr::Cons(Box::new((inner_inner, Term::nil())))),
        ))));
        let outer = Term(Repr::Cons(Box::new((
            list(&[65]),
            Term(Repr::Cons(Box::new((
                inner,
                Term(Repr::Cons(Box::new((
                    Term::binary(b"D".to_vec()),
                    Term::nil(),
                )))),
            )))),
        ))));
        let r = bif_characters_to_list_1_inner(outer).unwrap();
        assert_eq!(r, list(&[65, 66, 67, 68]));
    }

    #[test]
    fn characters_to_list_2_latin1_decodes_each_byte_as_codepoint() {
        let bytes = vec![0xC0u8, 0xC1, 0xC2]; // Latin-1: À Á Â (codepoints 0xC0..0xC2)
        let r = bif_characters_to_list_2_inner(Term::binary(bytes), atom("latin1")).unwrap();
        assert_eq!(r, list(&[0xC0, 0xC1, 0xC2]));
    }

    #[test]
    fn characters_to_list_2_invalid_encoding_raises_badarg() {
        let r = bif_characters_to_list_2_inner(Term::binary(b"hi".to_vec()), atom("utf32"));
        assert!(r.is_err());
    }

    #[test]
    fn characters_to_list_1_non_chardata_raises_badarg() {
        let r = bif_characters_to_list_1_inner(Term::int(42));
        assert!(r.is_err());
    }

    #[test]
    fn characters_to_list_1_surrogate_codepoint_raises_badarg() {
        let r = bif_characters_to_list_1_inner(list(&[0xD800]));
        assert!(r.is_err());
    }

    // -----------------------------------------------------------------------
    // unicode:bin_is_7bit/1 tests
    // -----------------------------------------------------------------------

    /// `bin_is_7bit/1` returns `true` for a binary with all bytes < 128.
    ///
    /// OTP probe (OTP 29.0.1): `unicode:bin_is_7bit(<<1,2,127>>)` -> `true`.
    /// OTP C source: `erts/emulator/beam/erl_unicode.c:unicode_bin_is_7bit_1`.
    #[test]
    fn bin_is_7bit_true_for_all_low_bytes() {
        let bin = Term(Repr::Binary(Box::new(vec![1u8, 2, 127])));
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "expected true, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `false` when any byte >= 128.
    ///
    /// OTP probe (OTP 29.0.1): `unicode:bin_is_7bit(<<1,2,128>>)` -> `false`.
    #[test]
    fn bin_is_7bit_false_for_high_byte() {
        let bin = Term(Repr::Binary(Box::new(vec![1u8, 2, 128])));
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "false"),
            "expected false, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `true` for an empty binary.
    ///
    /// OTP probe (OTP 29.0.1): `unicode:bin_is_7bit(<<>>)` -> `true`.
    #[test]
    fn bin_is_7bit_true_for_empty_binary() {
        let bin = Term(Repr::Binary(Box::default()));
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "expected true for empty binary, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `false` for a non-binary argument.
    ///
    /// OTP probe (OTP 29.0.1, `erl_unicode.c:unicode_bin_is_7bit_1`):
    /// `erts_get_aligned_binary_bytes` returns NULL for non-binaries, and
    /// the C BIF returns `am_false` -- not badarg.
    #[test]
    fn bin_is_7bit_false_for_non_binary() {
        let not_bin = Term::atom(erly_symbols::Atom::from_utf8(b"hello").unwrap());
        let r = bif_bin_is_7bit_1_inner(not_bin).unwrap();
        assert!(
            matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "false"),
            "expected false for non-binary, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `false` for byte value 128 (0x80, first high bit set).
    #[test]
    fn bin_is_7bit_false_for_byte_128() {
        let bin = Term(Repr::Binary(Box::new(vec![128u8])));
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "false"),
            "expected false for byte 128, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `true` for byte value 127 (0x7F, last 7-bit value).
    #[test]
    fn bin_is_7bit_true_for_byte_127() {
        let bin = Term(Repr::Binary(Box::new(vec![127u8])));
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "expected true for byte 127, got {:?}",
            r
        );
    }
}

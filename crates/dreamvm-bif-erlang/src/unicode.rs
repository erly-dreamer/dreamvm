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

/// Reduction cost for unicode BIFs.
pub const UNICODE_COST: u32 = 1;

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
            for &b in bytes {
                out.push(b as i64);
            }
            Ok(())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

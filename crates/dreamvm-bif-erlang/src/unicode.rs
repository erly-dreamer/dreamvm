//! `unicode:` module BIFs.
//!
//! OTP ships `unicode.beam` as a thin Erlang wrapper around a set of NIFs.
//! The NIF-stub bodies (`erlang:nif_error(undef)`) become real undef
//! exceptions when DREAM autoloads `unicode.beam` without supplying the
//! native bindings. The wrappers (`characters_to_list/1`,
//! `characters_to_binary/1`, ...) catch the undef and re-raise via
//! `erlang:error/3` carrying their argument list, which makes
//! `unicode:characters_to_list/2` the first primitive on Elixir's boot path
//! (called from `string:to_integer/1` via `elixir:parse_otp_release/0`).
//!
//! DREAM provides native implementations of the chardata conversion BIFs.
//! The model is "flatten chardata to a list of codepoints", the same contract
//! as OTP's `unicode_string_to_charlist` and friends.
//!
//! The chardata grammar lives in `unicode.erl`'s type spec:
//! `chardata() = charlist() | unicode_binary()`,
//! `charlist() = maybe_improper_list(char() | unicode_binary() | charlist(),
//!                 unicode_binary() | [])`.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// chardata conversion -- errors-as-values
// ---------------------------------------------------------------------------
//
// OTP's `unicode:characters_to_binary/{1,2,3}` and `characters_to_list/{1,2}`
// do NOT raise on malformed input: they return a 3-tuple
// `{error, EncodedSoFar, Rest}` for an INVALID byte sequence mid-stream, or
// `{incomplete, EncodedSoFar, IncompleteTail}` for a VALID-so-far multi-byte
// sequence that was truncated at the very end of the input. A type error (a
// non-chardata leaf like an atom or float) still raises `error:badarg`.
//
// This mirrors `erts/emulator/beam/erl_unicode.c`:
//   - `do_build_utf8` -- the chardata walk + partition point.
//   - `copy_utf8_bin` -- the per-binary UTF-8 decode + leftover carry.
//   - `analyze_utf8` / `check_leftovers` -- the validity + incomplete tests.
//   - `build_utf8_return` / `finalize_list_to_list` -- the tuple shapes.
//
// `EncodedSoFar` is a binary (for `characters_to_binary`) or a codepoint list
// (for `characters_to_list`). `Rest` is the UNPROCESSED chardata structure
// from the failure point onward -- a sub-binary when the failure is mid-binary,
// or the remaining list when the failure is at a list element. Any partial
// leftover bytes carried across a binary boundary are prepended to `Rest` as a
// binary cons (`erl_unicode.c` `build_utf8_return`, the `num_leftovers > 0`
// arm).

/// Outcome of a chardata conversion: either fully consumed, or stopped at a
/// failure point with the unprocessed remainder reconstructed as `Rest`.
enum Conversion {
    /// Every leaf consumed; `encoded` is the full codepoint stream.
    Complete,
    /// An invalid byte sequence (or out-of-range codepoint / type-mismatch
    /// after a leftover) was hit mid-stream. `rest` is the unprocessed tail.
    Error(Term),
    /// A valid multi-byte sequence was truncated at the very end of the
    /// input. `rest` is the truncated bytes (a binary).
    Incomplete(Term),
}

/// Input encoding for the chardata walk. `Utf8` decodes binary leaves as
/// UTF-8 byte sequences (carrying partial sequences across binary boundaries);
/// `Latin1` decodes each binary byte 1-to-1 as a codepoint.
#[derive(Clone, Copy, PartialEq)]
enum InEnc {
    Utf8,
    Latin1,
}

/// Drives a chardata walk, accumulating decoded codepoints in `encoded` and
/// the partial-UTF-8 carry in `leftover` (at most 3 bytes). Mirrors the state
/// threaded through `do_build_utf8` / `copy_utf8_bin`.
struct Walker {
    encoded: Vec<i64>,
    /// Pending UTF-8 prefix bytes from a previous binary leaf, awaiting their
    /// continuation bytes from the next binary (`copy_utf8_bin`'s `leftover`).
    leftover: Vec<u8>,
}

impl Walker {
    fn new() -> Self {
        Walker {
            encoded: Vec::new(),
            leftover: Vec::new(),
        }
    }
}

/// Validate a bare codepoint (a list element). Returns `false` for the
/// surrogate range and anything above the Unicode max -- those become an
/// `{error, ...}` value, not a `badarg`.
fn codepoint_in_range(cp: i64) -> bool {
    (0..=0x10FFFF).contains(&cp) && !(0xD800..=0xDFFF).contains(&cp)
}

/// `utf8_len`: how many bytes the sequence starting with `b` occupies, or 0 if
/// `b` is not a valid lead byte. (`erl_unicode.c` `utf8_len`.)
fn utf8_len(b: u8) -> usize {
    if b & 0x80 == 0 {
        1
    } else if b & 0xE0 == 0xC0 {
        2
    } else if b & 0xF0 == 0xE0 {
        3
    } else if b & 0xF8 == 0xF0 {
        4
    } else {
        0
    }
}

/// `check_leftovers`: given a partial sequence held in `src`, decide whether it
/// is still a *valid prefix* of a longer sequence (`true` -> `incomplete`) or
/// already malformed (`false` -> `error`). Mirrors `erl_unicode.c`
/// `check_leftovers` (which returns 0 for "could still complete").
fn leftover_is_incomplete(src: &[u8]) -> bool {
    if src.is_empty() {
        return false;
    }
    let b = src[0];
    if b & 0xE0 == 0xC0 {
        true
    } else if b & 0xF0 == 0xE0 {
        src.len() < 2 || (src.len() < 3 && src[1] & 0xC0 == 0x80)
    } else if b & 0xF8 == 0xF0 {
        src.len() < 2
            || (src.len() < 3 && src[1] & 0xC0 == 0x80)
            || (src.len() < 4 && src[1] & 0xC0 == 0x80 && src[2] & 0xC0 == 0x80)
    } else {
        false
    }
}

/// Build a proper-list `Term` from a slice of codepoints.
fn codepoints_to_list(codepoints: &[i64]) -> Term {
    codepoints
        .iter()
        .rev()
        .fold(Term::nil(), |tail, &cp| Term::cons(Term::int(cp), tail))
}

/// Internal stop signal from the recursive chardata walk: the conversion hit a
/// failure point. `is_error` distinguishes `{error,..}` (invalid) from
/// `{incomplete,..}` (truncated-but-valid); `rest` is the unprocessed
/// remainder reconstructed as chardata.
struct Stop {
    is_error: bool,
    rest: Term,
    /// The stop was caused by a leaf of the wrong TYPE (a tuple / atom / float /
    /// pid / ... where chardata permits only integers, lists, and binaries).
    /// OTP raises `badarg` for a type mismatch but returns `{error, ..}` for a
    /// valid-typed-but-invalid VALUE (an out-of-range codepoint, a malformed
    /// UTF-8 byte). Threaded out so the BIF can raise instead of returning an
    /// error tuple. (`erl_unicode.c`: a non-list/-int/-bin leaf is a `BIF_ERROR
    /// badarg`, whereas an invalid codepoint/byte flows through `*err = 1`.)
    type_error: bool,
}

/// Walk one chardata `term` (mirroring a single `do_build_utf8` descent),
/// appending decoded codepoints into `w.encoded`.
///
/// Returns `Ok(())` when `term` is fully consumed, or `Err(Stop)` when a
/// failure point is reached -- where `Stop::rest` is the unprocessed chardata
/// from that point onward (a sub-binary mid-binary, or the remaining list at a
/// list element), with any partial-UTF-8 leftover already prepended.
fn walk(term: &Term, enc: InEnc, w: &mut Walker) -> Result<(), Stop> {
    match term.view() {
        ReprView::Nil => Ok(()),
        ReprView::Binary(bytes) => walk_binary(term, bytes, enc, w),
        ReprView::Int(cp) => {
            // A leftover partial sequence followed by an integer is malformed:
            // OTP `do_build_utf8` sets `*err = 1` (the `*num_leftovers` guard).
            // The leftover stays set; `convert_chardata` prepends it to the rest.
            if !w.leftover.is_empty() {
                return Err(Stop {
                    is_error: true,
                    rest: term.clone(),
                    type_error: false,
                });
            }
            if codepoint_in_range(cp) {
                w.encoded.push(cp);
                Ok(())
            } else {
                Err(Stop {
                    is_error: true,
                    rest: term.clone(),
                    type_error: false,
                })
            }
        }
        ReprView::Cons(head, tail) => {
            // Process the head; on failure the remainder is `[head_rest | tail]`.
            if let Err(s) = walk(head, enc, w) {
                return Err(Stop {
                    is_error: s.is_error,
                    rest: Term::cons(s.rest, (*tail).clone()),
                    type_error: s.type_error,
                });
            }
            walk(tail, enc, w)
        }
        // A bignum satisfies `is_integer/1` exactly as a small integer does, so
        // OTP treats it as an out-of-range codepoint rather than a type error:
        // the conversion stops and reports `{error, EncodedSoFar, Rest}` with
        // the bignum at the head of `Rest`. Every DREAM small integer is
        // i61-bounded and 0x10FFFF fits that, so a boxed integer here is always
        // out of range and needs no further check. Probed on the pinned OTP
        // 29.0.5: `unicode:characters_to_binary([1 bsl 62])` is
        // `{error, <<>>, [4611686018427387904]}`, and the same for `-(1 bsl 62)`.
        ReprView::BigInt(_) => Err(Stop {
            is_error: true,
            rest: term.clone(),
            type_error: false,
        }),
        // Any other leaf (atom, float, tuple, pid, ...) is a hard TYPE error:
        // OTP raises `badarg` here (not an errors-as-values `{error, ..}`).
        _ => Err(Stop {
            is_error: true,
            rest: term.clone(),
            type_error: true,
        }),
    }
}

/// Decode a single binary leaf. For `Latin1` each byte is a codepoint. For
/// `Utf8` this mirrors `copy_utf8_bin`: it first tries to complete any pending
/// `leftover` prefix using the head of this binary, then decodes the rest,
/// possibly leaving a new trailing `leftover`.
///
/// On an invalid sequence, returns `Err(Stop{error, rest})` where `rest` is the
/// sub-binary from the error position (with any failed-completion leftover
/// prepended). A trailing valid-but-truncated sequence becomes a `leftover` and
/// returns `Ok(())` -- its `error`-vs-`incomplete` fate is decided by the
/// caller once the whole input is consumed.
fn walk_binary(term: &Term, bytes: &[u8], enc: InEnc, w: &mut Walker) -> Result<(), Stop> {
    if enc == InEnc::Latin1 {
        // Latin-1: a leftover before a binary cannot occur (latin1 never sets
        // one), and every byte maps 1-to-1 to a codepoint.
        for &b in bytes {
            w.encoded.push(b as i64);
        }
        return Ok(());
    }

    let mut i = 0usize;

    // Complete a pending leftover prefix from the head of this binary.
    if !w.leftover.is_empty() {
        let need = utf8_len(w.leftover[0]);
        // A 0-len `need` cannot happen: a leftover is only stored for a valid
        // lead byte. `from_source` is how many continuation bytes we still want.
        let from_source = need - w.leftover.len();
        if bytes.len() < from_source {
            // Still not enough; absorb the whole binary into the leftover.
            w.leftover.extend_from_slice(bytes);
            return Ok(());
        }
        let mut combined = w.leftover.clone();
        combined.extend_from_slice(&bytes[..from_source]);
        match decode_one(&combined) {
            DecodeOne::Char(cp, _) => {
                w.encoded.push(cp);
                w.leftover.clear();
                i = from_source;
            }
            // The completed sequence is invalid: OTP reports `err_pos = source`
            // (the START of this binary) and the whole binary is the rest. The
            // leftover stays set so `convert_chardata` prepends it.
            DecodeOne::Invalid | DecodeOne::NeedMore => {
                return Err(Stop {
                    is_error: true,
                    rest: term.clone(),
                    type_error: false,
                });
            }
        }
    }

    // Decode the remaining bytes of this binary.
    while i < bytes.len() {
        match decode_one(&bytes[i..]) {
            DecodeOne::Char(cp, len) => {
                w.encoded.push(cp);
                i += len;
            }
            DecodeOne::NeedMore => {
                // A valid lead byte truncated at the binary's end: stash it as
                // a leftover and carry on (it may complete from the next leaf).
                w.leftover.extend_from_slice(&bytes[i..]);
                return Ok(());
            }
            DecodeOne::Invalid => {
                // The rest is the sub-binary from the error position.
                return Err(Stop {
                    is_error: true,
                    rest: sub_binary(bytes, i),
                    type_error: false,
                });
            }
        }
    }
    Ok(())
}

/// Build a `Term` binary from `bytes[from..]`.
fn sub_binary(bytes: &[u8], from: usize) -> Term {
    Term::binary(bytes[from..].to_vec())
}

/// Result of decoding the single UTF-8 sequence at the head of a byte slice.
enum DecodeOne {
    /// A valid codepoint of `len` bytes.
    Char(i64, usize),
    /// A valid lead byte but the slice is too short to hold the whole sequence.
    NeedMore,
    /// A malformed sequence (bad lead/continuation byte, overlong, surrogate,
    /// or above the Unicode max).
    Invalid,
}

/// Decode the UTF-8 sequence at the start of `src`, applying OTP's exact
/// validity rules (`erl_unicode.c` `analyze_utf8` / `copy_utf8_bin`):
/// rejects overlong forms, the surrogate range, and codepoints above U+10FFFF.
fn decode_one(src: &[u8]) -> DecodeOne {
    let b0 = src[0];
    if b0 & 0x80 == 0 {
        return DecodeOne::Char(b0 as i64, 1);
    }
    if b0 & 0xE0 == 0xC0 {
        if src.len() < 2 {
            return DecodeOne::NeedMore;
        }
        if src[1] & 0xC0 != 0x80 || b0 < 0xC2 {
            return DecodeOne::Invalid;
        }
        let cp = (((b0 & 0x1F) as i64) << 6) | (src[1] & 0x3F) as i64;
        return DecodeOne::Char(cp, 2);
    }
    if b0 & 0xF0 == 0xE0 {
        if src.len() < 3 {
            return DecodeOne::NeedMore;
        }
        if src[1] & 0xC0 != 0x80
            || src[2] & 0xC0 != 0x80
            || (b0 == 0xE0 && src[1] < 0xA0)
            || (b0 & 0x0F == 0x0D && src[1] & 0x20 != 0)
        {
            return DecodeOne::Invalid;
        }
        let cp =
            (((b0 & 0x0F) as i64) << 12) | (((src[1] & 0x3F) as i64) << 6) | (src[2] & 0x3F) as i64;
        return DecodeOne::Char(cp, 3);
    }
    if b0 & 0xF8 == 0xF0 {
        if src.len() < 4 {
            return DecodeOne::NeedMore;
        }
        if src[1] & 0xC0 != 0x80
            || src[2] & 0xC0 != 0x80
            || src[3] & 0xC0 != 0x80
            || (b0 == 0xF0 && src[1] < 0x90)
            || (b0 & 0x07) > 0x04
            || ((b0 & 0x07) == 0x04 && (src[1] & 0x3F) > 0x0F)
        {
            return DecodeOne::Invalid;
        }
        let cp = (((b0 & 0x07) as i64) << 18)
            | (((src[1] & 0x3F) as i64) << 12)
            | (((src[2] & 0x3F) as i64) << 6)
            | (src[3] & 0x3F) as i64;
        return DecodeOne::Char(cp, 4);
    }
    DecodeOne::Invalid
}

/// Run the chardata walk and finalize OTP's `error`/`incomplete` partition.
///
/// Returns the codepoint stream plus the [`Conversion`] outcome. A trailing
/// `leftover` at the end of a fully-walked input is resolved here: a still-valid
/// prefix becomes `Incomplete`, an already-malformed one becomes `Error`
/// (mirroring `build_utf8_return`'s `check_leftovers` arm).
fn convert_chardata(data: &Term, enc: InEnc) -> Result<(Vec<i64>, Conversion), Exception> {
    let mut w = Walker::new();
    match walk(data, enc, &mut w) {
        Err(stop) if stop.type_error => {
            // A wrong-typed leaf (tuple / atom / float / pid / ...) is a hard
            // type error -- OTP raises `badarg`, it is NOT an errors-as-values
            // `{error, ..}`. (`characters_to_output/1` in `prim_tty.erl` relies
            // on this: it wraps `characters_to_binary` in `try .. catch
            // error:badarg`, expecting a tuple element to RAISE so the catch
            // arm can re-encode `{ansi, _}` markers. A returned error tuple
            // silently corrupts the io buffer.)
            Err(Exception::badarg_no_interner())
        }
        Err(stop) => {
            // A partial-UTF-8 leftover still pending at an error point is
            // prepended to the rest as `[leftover_bin, Rest]` -- OTP
            // `build_utf8_return` / `finalize_list_to_list`, the
            // `err && num_leftovers > 0` arm, which wraps the existing rest in
            // an extra cons (`CONS(rest, NIL)`) before prepending the leftover.
            let rest = if !w.leftover.is_empty() {
                Term::cons(
                    Term::binary(w.leftover.clone()),
                    Term::cons(stop.rest, Term::nil()),
                )
            } else {
                stop.rest
            };
            let conv = if stop.is_error {
                Conversion::Error(rest)
            } else {
                Conversion::Incomplete(rest)
            };
            Ok((w.encoded, conv))
        }
        Ok(()) => {
            if w.leftover.is_empty() {
                Ok((w.encoded, Conversion::Complete))
            } else {
                let rest = Term::binary(w.leftover.clone());
                let conv = if leftover_is_incomplete(&w.leftover) {
                    Conversion::Incomplete(rest)
                } else {
                    Conversion::Error(rest)
                };
                Ok((w.encoded, conv))
            }
        }
    }
}

/// The `error`/`incomplete` reason atom for a result tuple.
fn reason_atom(is_incomplete: bool) -> Term {
    let name: &[u8] = if is_incomplete {
        b"incomplete"
    } else {
        b"error"
    };
    Term::atom(erly_symbols::Atom::from_utf8(name).expect("reason atom"))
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
/// `error:badarg`. Invalid / truncated input is returned as an
/// `{error|incomplete, ListSoFar, Rest}` value, not an exception.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_list", arity = 1, cost = 1)]
pub fn bif_characters_to_list_1(data: Term) -> Result<Term, Exception> {
    // The TOP-LEVEL chardata must be a list (or empty `[]`) or a unicode
    // binary. OTP rejects a bare integer / atom / tuple at the entry point
    // even though those types are allowed inside a charlist's structure
    // (an Int at top level is just a codepoint, not chardata).
    match data.view() {
        ReprView::Nil | ReprView::Cons(_, _) | ReprView::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let (codepoints, conv) = convert_chardata(&data, InEnc::Utf8)?;
    Ok(list_result(codepoints, conv))
}

// ---------------------------------------------------------------------------
// unicode:characters_to_list/2
// ---------------------------------------------------------------------------

/// `unicode:characters_to_list/2` -- flatten chardata to a proper list of
/// codepoints, with an explicit input encoding.
///
/// This native BIF handles the codepoint-stream encodings (`unicode` / `utf8`,
/// which are aliases) and `latin1` (each binary byte decodes 1-to-1). A
/// UTF-16 / UTF-32 encoding is handled by the loaded `unicode.beam`'s pure-
/// Erlang `characters_to_list_int/2`: the interpreter dispatch redirects there
/// before this BIF is consulted
/// (`dreamvm_interp::...::try_intercept_unicode_encoding_trap`), mirroring the
/// C BIF's `BIF_TRAP2` to the same `*_int/2` export (`erl_unicode.c:1142`). So
/// this body never sees a UTF-16 / UTF-32 encoding; `parse_in_enc`'s catch-all
/// `badarg` only fires for a genuinely-invalid encoding atom (matching the C
/// BIF).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_list", arity = 2, cost = 1)]
pub fn bif_characters_to_list_2(data: Term, encoding: Term) -> Result<Term, Exception> {
    match data.view() {
        ReprView::Nil | ReprView::Cons(_, _) | ReprView::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let enc = parse_in_enc(&encoding)?;
    let (codepoints, conv) = convert_chardata(&data, enc)?;
    Ok(list_result(codepoints, conv))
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
    match data.view() {
        ReprView::Nil | ReprView::Cons(_, _) | ReprView::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let (codepoints, conv) = convert_chardata(&data, InEnc::Utf8)?;
    Ok(utf8_binary_result(codepoints, conv))
}

/// `unicode:characters_to_binary/2` -- encoding-aware flatten to binary
/// (UTF-8 output).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 2, cost = 1)]
pub fn bif_characters_to_binary_2(data: Term, in_encoding: Term) -> Result<Term, Exception> {
    match data.view() {
        ReprView::Nil | ReprView::Cons(_, _) | ReprView::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let enc = parse_in_enc(&in_encoding)?;
    let (codepoints, conv) = convert_chardata(&data, enc)?;
    Ok(utf8_binary_result(codepoints, conv))
}

/// Encode chardata to a UTF-8 binary, treating the input as `unicode`-encoded
/// (the `Enc =:= unicode` arm of OTP `io.erl`'s `io_request/2` put_chars
/// conversion, `unicode:characters_to_binary(Chars, unicode)`).
///
/// Returns `Some(bytes)` only when the whole input converts cleanly (OTP's
/// `Binary when is_binary(Binary)` branch). On an `error`/`incomplete` result
/// -- or any non-binary input -- returns `None`, mirroring OTP's
/// `try ... catch _:_ -> Request0`: the caller then forwards the raw chardata
/// to the io_server unchanged, letting the server do its own conversion.
///
/// This is the io-server forwarding encoder; it differs from the raw
/// host-stdio / fd path (`iodata_to_bytes`), which collapses a charlist to
/// latin1 bytes. The `{put_chars, unicode, Binary}` payload an io_server
/// receives must be UTF-8 so the server's `characters_to_binary(Binary,
/// unicode, DeviceEnc)` decodes it correctly.
pub(crate) fn chardata_to_unicode_utf8(data: &Term) -> Option<Vec<u8>> {
    match data.view() {
        ReprView::Nil | ReprView::Cons(_, _) | ReprView::Binary(_) => {}
        _ => return None,
    }
    match convert_chardata(data, InEnc::Utf8) {
        Ok((codepoints, Conversion::Complete)) => Some(codepoints_to_utf8(&codepoints)),
        _ => None,
    }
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
/// OTP probe (OTP 29.0.5):
/// - `unicode:bin_is_7bit(<<1,2,127>>)` -> `true`
/// - `unicode:bin_is_7bit(<<1,2,128>>)` -> `false`
/// - `unicode:bin_is_7bit(<<>>)` -> `true`
/// - `unicode:bin_is_7bit(foo)` -> `false` (not badarg)
///
/// OTP source: `erts/emulator/beam/erl_unicode.c` `unicode_bin_is_7bit_1`;
/// `erts/emulator/beam/bif.tab` line 510.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "unicode", name = "bin_is_7bit", arity = 1, cost = 1)]
pub fn bif_bin_is_7bit_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(BinIs7BitSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinIs7BitSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for BinIs7BitSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BinIs7BitContinuation {
            source: *source,
            length: None,
            offset: 0,
            result: true,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinIs7BitContinuation {
    source: YieldingRootId,
    length: Option<usize>,
    offset: usize,
    result: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl BinIs7BitContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        const WINDOW: usize = 32_768;
        let length = match self.length {
            Some(length) => length,
            None => {
                let Some(length) = context.binary_len(self.source)? else {
                    self.result = false;
                    self.length = Some(0);
                    return self.publish(context, 0);
                };
                self.length = Some(length);
                length
            }
        };
        let take = (length - self.offset).min(WINDOW);
        if take > 0 {
            let all_7bit = context
                .with_binary_window(self.source, self.offset, take, |bytes| {
                    bytes.iter().all(|byte| *byte < 128)
                })?
                .ok_or(YieldingResumeFailure::Projection)?;
            self.offset += take;
            self.result = all_7bit;
        }
        if !self.result || self.offset == length {
            self.publish(context, take)
        } else {
            Ok(YieldingBifStep::Yielded {
                reductions: u32::try_from(take.div_ceil(32))
                    .expect("one binary window has bounded length"),
            })
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl BinIs7BitContinuation {
    fn publish(
        &self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = self.result;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let value = builder.atom(erly_symbols::Atom::known(if result {
                "true"
            } else {
                "false"
            }))?;
            builder.select_result(value)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        Ok(YieldingBifStep::Complete {
            reductions: u32::try_from(work.div_ceil(32))
                .expect("one binary window has bounded length"),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for BinIs7BitContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

// The two conversion NIFs share one retained-root walk. The loaded OTP
// unicode.beam owns /1 and /3; its /2 stubs are the only native boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedUnicodeOutput {
    Binary,
    List,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedUnicodeSeed {
    input: InEnc,
    output: SelectedUnicodeOutput,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedUnicodeSeed {
    fn root_seed_count(&self) -> usize {
        3
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 | 2 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source, output, scratch] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedUnicodeContinuation {
            input: self.input,
            output_kind: self.output,
            source: *source,
            output: *output,
            scratch: *scratch,
            started: false,
            stack: Vec::new(),
            utf8: Vec::new(),
            codepoints: Vec::new(),
            pending: Vec::new(),
            phase: SelectedUnicodePhase::Walk,
            stop: None,
            rest: None,
            rest_unwind: 0,
            scratch_has_part: false,
            build_index: 0,
            build_started: false,
            fast_binary: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
struct SelectedUnicodeFrame {
    root: YieldingRootId,
    /// True for a head of an outer list, even after this frame is advanced to
    /// its own tail. It controls source-tail reconstruction on failure.
    entered_as_head: bool,
    accepts_integer: bool,
    binary: Option<SelectedUnicodeBinary>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
struct SelectedUnicodeBinary {
    len: usize,
    offset: usize,
    /// The lead byte's offset in this binary. None means carry from a prior
    /// binary leaf and an invalid completion leaves this whole binary intact.
    pending_start: Option<usize>,
    carry_prefix_len: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedUnicodePhase {
    Walk,
    MakeRest,
    BuildOutput,
    WrapResult,
    Publish,
    PublishFastBinary,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedUnicodeReason {
    Error,
    Incomplete,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedUnicodeRest {
    Whole,
    Binary { start: usize, len: usize },
    CarryOnly(Vec<u8>),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedUnicodeStop {
    reason: SelectedUnicodeReason,
    source: SelectedUnicodeRest,
    /// OTP wraps a failed cross-binary completion as [Carry, Rest].
    carry_before_rest: Option<Vec<u8>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedUnicodeContinuation {
    input: InEnc,
    output_kind: SelectedUnicodeOutput,
    source: YieldingRootId,
    output: YieldingRootId,
    scratch: YieldingRootId,
    started: bool,
    stack: Vec<SelectedUnicodeFrame>,
    utf8: Vec<u8>,
    codepoints: Vec<i64>,
    pending: Vec<u8>,
    phase: SelectedUnicodePhase,
    stop: Option<SelectedUnicodeStop>,
    rest: Option<YieldingRootId>,
    rest_unwind: usize,
    scratch_has_part: bool,
    build_index: usize,
    build_started: bool,
    fast_binary: Option<YieldingRootId>,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_unicode_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    output: SelectedUnicodeOutput,
) -> NativeOutcome<'call> {
    let prepared = (|| {
        // erl_unicode.c selects the encoding before it validates chardata.
        // UTF16/32 calls are intercepted by the selected interpreter and run
        // unicode.beam's *_int/2 body, as OTP's NIF trap does.
        let input = args
            .with_term_ref(1, |encoding| {
                let input = match encoding.as_atom()? {
                    Some(atom) if atom.as_str() == "latin1" => Ok(InEnc::Latin1),
                    Some(atom) if matches!(atom.as_str(), "utf8" | "unicode") => Ok(InEnc::Utf8),
                    _ => Err(ExceptionSpec::Badarg),
                };
                Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(input)
            })
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)??;
        let valid_input = args
            .with_term_ref(0, |data| {
                if data.is_nil() || data.with_cons(|_, _| ())?.is_some() {
                    return Ok(true);
                }
                Ok(data.bitstring_bit_len()?.is_some_and(|bits| bits % 8 == 0))
            })
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?;
        if !valid_input {
            return Err(ExceptionSpec::Badarg);
        }
        Ok::<_, ExceptionSpec>(SelectedUnicodeSeed { input, output })
    })();
    match prepared {
        Ok(seed) => NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed)),
        Err(error) => call
            .raise(error)
            .expect("unicode failure terminal available"),
    }
}

/// OTP's unicode:characters_to_binary/2 NIF, with a destination-owned result.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 2, cost = 1)]
pub fn bif_characters_to_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_unicode_body(call, args, SelectedUnicodeOutput::Binary)
}

/// OTP's unicode:characters_to_list/2 NIF, with a destination-owned result.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_list", arity = 2, cost = 1)]
pub fn bif_characters_to_list_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_unicode_body(call, args, SelectedUnicodeOutput::List)
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedUnicodeContinuation {
    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one Unicode slice has bounded work")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn system_limit(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_system_limit()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn start(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let fast_binary = matches!(self.output_kind, SelectedUnicodeOutput::Binary)
            && context.binary_len(self.source)?.is_some();
        self.stack
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let root = context.retain_root(self.source)?;
        self.stack.push(SelectedUnicodeFrame {
            root,
            entered_as_head: false,
            accepts_integer: false,
            binary: None,
        });
        if fast_binary {
            self.fast_binary = Some(self.source);
        }
        self.started = true;
        Ok(())
    }

    fn reserve_output(&mut self, input_bytes: usize) -> Result<(), YieldingResumeFailure> {
        match self.output_kind {
            SelectedUnicodeOutput::Binary => {
                let reserve = input_bytes
                    .checked_mul(4)
                    .and_then(|value| value.checked_add(4))
                    .ok_or(YieldingResumeFailure::Build)?;
                self.utf8
                    .try_reserve(reserve)
                    .map_err(|_| YieldingResumeFailure::Allocation)
            }
            SelectedUnicodeOutput::List => self
                .codepoints
                .try_reserve(input_bytes.saturating_add(1))
                .map_err(|_| YieldingResumeFailure::Allocation),
        }
    }

    /// All allocation is reserved before this is called within one input
    /// window, so consuming source bytes cannot be undone by a host refusal.
    fn push_codepoint(&mut self, cp: i64) {
        match self.output_kind {
            SelectedUnicodeOutput::Binary => {
                let ch = char::from_u32(cp as u32).expect("validated Unicode scalar");
                let mut encoded = [0_u8; 4];
                self.utf8
                    .extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
            }
            SelectedUnicodeOutput::List => self.codepoints.push(cp),
        }
    }

    fn stop(
        &mut self,
        index: usize,
        reason: SelectedUnicodeReason,
        source: SelectedUnicodeRest,
        carry_before_rest: Option<Vec<u8>>,
    ) {
        self.stop = Some(SelectedUnicodeStop {
            reason,
            source,
            carry_before_rest,
        });
        self.rest_unwind = index;
        self.phase = SelectedUnicodePhase::MakeRest;
    }

    fn copy_binary_window(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        index: usize,
        work: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        const WINDOW: usize = 4_096;
        let frame = self.stack[index];
        let Some(mut binary) = frame.binary else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        if binary.offset == binary.len {
            if self.fast_binary != Some(frame.root) {
                context.release_root(frame.root)?;
            }
            self.stack.pop();
            // A leftover at a binary boundary is carried into the next leaf.
            *work += 1;
            return Ok(());
        }
        let take = (binary.len - binary.offset).min(WINDOW).min(WINDOW - *work);
        self.reserve_output(take)?;
        self.pending
            .try_reserve(4)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(take)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        bytes.resize(take, 0);
        if !context.copy_binary_window(frame.root, binary.offset, &mut bytes)? {
            return Err(YieldingResumeFailure::Projection);
        }

        for (local, byte) in bytes.into_iter().enumerate() {
            let offset = binary.offset + local;
            if self.input == InEnc::Latin1 {
                self.push_codepoint(i64::from(byte));
                continue;
            }
            if self.pending.is_empty() {
                if byte < 128 {
                    self.push_codepoint(i64::from(byte));
                    continue;
                }
                if utf8_len(byte) == 0 {
                    self.stop(
                        index,
                        SelectedUnicodeReason::Error,
                        SelectedUnicodeRest::Binary {
                            start: offset,
                            len: binary.len,
                        },
                        None,
                    );
                    *work += local + 1;
                    return Ok(());
                }
                binary.pending_start = Some(offset);
            }
            self.pending.push(byte);
            match decode_one(&self.pending) {
                DecodeOne::Char(cp, _) => {
                    self.push_codepoint(cp);
                    self.pending.clear();
                    binary.pending_start = None;
                }
                DecodeOne::NeedMore => {}
                DecodeOne::Invalid => {
                    let carry = if binary.pending_start.is_none() {
                        // Bytes before this leaf came from an earlier binary;
                        // OTP leaves the current binary whole on a failed
                        // completion and prepends that earlier prefix.
                        Some(self.pending[..binary.carry_prefix_len].to_vec())
                    } else {
                        None
                    };
                    self.stop(
                        index,
                        SelectedUnicodeReason::Error,
                        SelectedUnicodeRest::Binary {
                            start: binary.pending_start.unwrap_or(0),
                            len: binary.len,
                        },
                        carry,
                    );
                    *work += local + 1;
                    return Ok(());
                }
            }
        }
        binary.offset += take;
        self.stack[index].binary = Some(binary);
        *work += take;
        Ok(())
    }

    fn walk(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        const WORK_PER_SLICE: usize = 4_096;
        if !self.started {
            self.start(context)?;
        }
        let mut work = 0;
        while work < WORK_PER_SLICE && matches!(self.phase, SelectedUnicodePhase::Walk) {
            let Some(index) = self.stack.len().checked_sub(1) else {
                if self.pending.is_empty() {
                    self.phase = if let Some(root) = self.fast_binary {
                        if context.binary_len(root)? == Some(self.utf8.len()) {
                            SelectedUnicodePhase::PublishFastBinary
                        } else {
                            SelectedUnicodePhase::BuildOutput
                        }
                    } else {
                        SelectedUnicodePhase::BuildOutput
                    };
                } else {
                    let pending = self.pending.clone();
                    let reason = if leftover_is_incomplete(&pending) {
                        SelectedUnicodeReason::Incomplete
                    } else {
                        SelectedUnicodeReason::Error
                    };
                    self.stop(0, reason, SelectedUnicodeRest::CarryOnly(pending), None);
                }
                break;
            };
            let frame = self.stack[index];
            if frame.binary.is_some() {
                self.copy_binary_window(context, index, &mut work)?;
                continue;
            }
            if let Some(len) = context.binary_len(frame.root)? {
                if matches!(self.output_kind, SelectedUnicodeOutput::Binary)
                    && index == 1
                    && frame.entered_as_head
                    && matches!(
                        context.pop_list_root(self.stack[0].root)?,
                        YieldingListCell::Nil
                    )
                {
                    // erl_unicode.c unwraps [Binary] as its subject before
                    // checking whether the encoded bytes can be returned as
                    // the original binary with its full backing intact.
                    self.fast_binary = Some(frame.root);
                }
                self.stack[index].binary = Some(SelectedUnicodeBinary {
                    len,
                    offset: 0,
                    pending_start: None,
                    carry_prefix_len: self.pending.len(),
                });
                work += 1;
                continue;
            }
            if frame.accepts_integer {
                match context.integer_sign_magnitude(frame.root)? {
                    dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(cp)
                        if cp <= 0x10_FFFF
                            && codepoint_in_range(cp as i64)
                            && (self.input != InEnc::Latin1 || cp <= 255)
                            && self.pending.is_empty() =>
                    {
                        self.reserve_output(1)?;
                        self.push_codepoint(cp as i64);
                        context.release_root(frame.root)?;
                        self.stack.pop();
                        work += 1;
                        continue;
                    }
                    dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(_)
                    | dreamvm_term::RegionSetIntegerSignMagnitude::Negative(_)
                    | dreamvm_term::RegionSetIntegerSignMagnitude::PositiveOverflow
                    | dreamvm_term::RegionSetIntegerSignMagnitude::NegativeOverflow => {
                        self.stop(
                            index,
                            SelectedUnicodeReason::Error,
                            SelectedUnicodeRest::Whole,
                            (!self.pending.is_empty()).then(|| self.pending.clone()),
                        );
                        break;
                    }
                    _ => {}
                }
            }
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(frame.root)? {
                YieldingListCell::Nil => {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                }
                YieldingListCell::Cons { head } => {
                    self.stack[index].accepts_integer = false;
                    self.stack.push(SelectedUnicodeFrame {
                        root: head,
                        entered_as_head: true,
                        accepts_integer: true,
                        binary: None,
                    });
                }
                YieldingListCell::Improper => return Self::badarg(context, work),
            }
            work += 1;
        }
        if matches!(self.phase, SelectedUnicodePhase::Walk) {
            Ok(YieldingBifStep::Yielded {
                reductions: Self::reductions(work),
            })
        } else {
            self.resume_after_walk(context, work)
        }
    }

    fn make_rest(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        let stop = self
            .stop
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if self.rest.is_none() {
            let root = match &stop.source {
                SelectedUnicodeRest::Whole => {
                    let frame = self
                        .stack
                        .get(self.rest_unwind)
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    context.retain_root(frame.root)?
                }
                SelectedUnicodeRest::Binary { start, len } => {
                    let frame = self
                        .stack
                        .get(self.rest_unwind)
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    if !self.scratch_has_part {
                        context.prepend_binary_part(
                            frame.root,
                            self.scratch,
                            *start as u64,
                            (len - start) as u64,
                        )?;
                        self.scratch_has_part = true;
                    }
                    let YieldingListCell::Cons { head } = context.pop_list_root(self.scratch)?
                    else {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    };
                    self.scratch_has_part = false;
                    head
                }
                SelectedUnicodeRest::CarryOnly(bytes) => {
                    if !self.scratch_has_part {
                        let bytes = bytes.clone();
                        context.replace_root(self.scratch, &[], move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let binary =
                                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                            builder.select_result(binary)
                        })?;
                        self.scratch_has_part = true;
                    }
                    context.retain_root(self.scratch)?
                }
            };
            self.rest = Some(root);
            *work += 1;
        }
        while self.rest_unwind > 0 && *work < 64 {
            let child = self.stack[self.rest_unwind];
            if child.entered_as_head {
                let parent = self.stack[self.rest_unwind - 1];
                let rest = self.rest.ok_or(YieldingResumeFailure::BackendInvariant)?;
                context.replace_root(rest, &[rest, parent.root], |builder, roots| {
                    let head =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let tail =
                        builder.existing(roots.get(1).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let list = builder.cons(head, tail)?;
                    builder.select_result(list)
                })?;
            }
            self.rest_unwind -= 1;
            *work += 1;
        }
        if self.rest_unwind > 0 {
            return Ok(());
        }
        if let Some(carry) = self
            .stop
            .as_ref()
            .and_then(|stop| stop.carry_before_rest.as_ref())
        {
            let carry = carry.clone();
            let rest = self.rest.ok_or(YieldingResumeFailure::BackendInvariant)?;
            context.replace_root(rest, &[rest], move |builder, roots| {
                let old_rest = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let carry = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(carry))?;
                let nil = builder.nil()?;
                let tail = builder.cons(old_rest, nil)?;
                let list = builder.cons(carry, tail)?;
                builder.select_result(list)
            })?;
            self.stop
                .as_mut()
                .ok_or(YieldingResumeFailure::BackendInvariant)?
                .carry_before_rest = None;
            *work += 1;
        }
        self.phase = SelectedUnicodePhase::BuildOutput;
        Ok(())
    }

    fn build_output(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        match self.output_kind {
            SelectedUnicodeOutput::Binary => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(self.utf8.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                bytes.extend_from_slice(&self.utf8);
                context.replace_root(self.output, &[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    builder.select_result(binary)
                })?;
                self.phase = SelectedUnicodePhase::WrapResult;
                *work += 1;
            }
            SelectedUnicodeOutput::List => {
                if !self.build_started {
                    self.build_index = self.codepoints.len();
                    self.build_started = true;
                }
                if self.build_index == 0 {
                    self.phase = SelectedUnicodePhase::WrapResult;
                    return Ok(());
                }
                let from = self.build_index.saturating_sub(128);
                let chunk = self.codepoints[from..self.build_index].to_vec();
                context.replace_root(self.output, &[self.output], move |builder, roots| {
                    let mut tail =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    for cp in chunk.into_iter().rev() {
                        let head = builder.small(cp)?;
                        tail = builder.cons(head, tail)?;
                    }
                    builder.select_result(tail)
                })?;
                self.build_index = from;
                *work += 128;
                if self.build_index == 0 {
                    self.phase = SelectedUnicodePhase::WrapResult;
                }
            }
        }
        Ok(())
    }

    fn wrap_result(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(stop) = &self.stop {
            let rest = self.rest.ok_or(YieldingResumeFailure::BackendInvariant)?;
            let reason = match stop.reason {
                SelectedUnicodeReason::Error => "error",
                SelectedUnicodeReason::Incomplete => "incomplete",
            };
            context.replace_root(self.output, &[self.output, rest], move |builder, roots| {
                let partial = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let rest = builder.existing(
                    roots
                        .get(1)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let reason = builder.atom(erly_symbols::Atom::known(reason))?;
                let tuple = builder.tuple(&[reason, partial, rest])?;
                builder.select_result(tuple)
            })?;
        }
        self.phase = SelectedUnicodePhase::Publish;
        Ok(())
    }

    fn resume_after_walk(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        mut work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        while work < 4_096 {
            match self.phase {
                SelectedUnicodePhase::Walk => return self.walk(context),
                SelectedUnicodePhase::MakeRest => self.make_rest(context, &mut work)?,
                SelectedUnicodePhase::BuildOutput => self.build_output(context, &mut work)?,
                SelectedUnicodePhase::WrapResult => {
                    self.wrap_result(context)?;
                    work += 1;
                }
                SelectedUnicodePhase::Publish => {
                    context.return_root(self.output)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions(work),
                    });
                }
                SelectedUnicodePhase::PublishFastBinary => {
                    let root = self
                        .fast_binary
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    context.return_root(root)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions(work),
                    });
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: Self::reductions(work),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedUnicodeContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = match self.phase {
            SelectedUnicodePhase::Walk => self.walk(context),
            _ => self.resume_after_walk(context, 0),
        };
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

// ---------------------------------------------------------------------------
// unicode:characters_to_binary/3
// ---------------------------------------------------------------------------

/// `unicode:characters_to_binary/3` -- in + out encoding.
///
/// This native BIF covers the `utf8` / `unicode` / `latin1` in/out matrix. A
/// UTF-16 / UTF-32 IN *or* OUT encoding is handled by the loaded `unicode.beam`
/// `/3` body (pure Erlang in OTP -- `characters_to_binary_int/3`): the
/// interpreter dispatch lets that case fall through to the bytecode before this
/// BIF is consulted (`unicode_bif_defers_to_bytecode`). So this body only ever
/// sees the `utf8` / `unicode` / `latin1` encodings.
#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 3, cost = 1)]
pub fn bif_characters_to_binary_3(
    data: Term,
    in_encoding: Term,
    out_encoding: Term,
) -> Result<Term, Exception> {
    match data.view() {
        ReprView::Nil | ReprView::Cons(_, _) | ReprView::Binary(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let in_enc = parse_in_enc(&in_encoding)?;
    // Validate the out-encoding before doing any work (a bad out-encoding is a
    // hard `badarg`, not an errors-as-values result).
    let out_utf8 = match out_encoding.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "unicode" | "utf8" => true,
            "latin1" => false,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    let (codepoints, conv) = convert_chardata(&data, in_enc)?;
    if out_utf8 {
        Ok(utf8_binary_result(codepoints, conv))
    } else {
        Ok(latin1_binary_result(codepoints, conv))
    }
}

/// Encode a slice of codepoints to a UTF-8 byte vector. Codepoints out of the
/// valid Unicode range are skipped (they cannot reach here -- the walk and the
/// `/3` latin1-out path validate first).
fn codepoints_to_utf8(codepoints: &[i64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(codepoints.len());
    for &cp in codepoints {
        if let Some(ch) = char::from_u32(cp as u32) {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

/// Parse a `unicode:`-style input-encoding argument. This native BIF surface
/// implements the codepoint-stream aliases (`unicode` / `utf8`) and `latin1`;
/// `{utf16,_}` / `{utf32,_}` never reach here because the interpreter dispatch
/// redirects them to the loaded `unicode.beam`'s pure-Erlang `*_int/2` before
/// the BIF is consulted (the C-BIF `BIF_TRAP2` analogue,
/// `dreamvm_interp::...::try_intercept_unicode_encoding_trap`). Any other atom
/// is a genuinely-invalid encoding and raises `badarg` (matching the C BIF).
fn parse_in_enc(encoding: &Term) -> Result<InEnc, Exception> {
    match encoding.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "unicode" | "utf8" => Ok(InEnc::Utf8),
            "latin1" => Ok(InEnc::Latin1),
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Build the `characters_to_list` result term from a completed conversion:
/// the bare codepoint list on success, or `{error|incomplete, ListSoFar, Rest}`
/// (`erl_unicode.c` `finalize_list_to_list`).
fn list_result(codepoints: Vec<i64>, conv: Conversion) -> Term {
    match conv {
        Conversion::Complete => codepoints_to_list(&codepoints),
        Conversion::Error(rest) => Term::tuple(vec![
            reason_atom(false),
            codepoints_to_list(&codepoints),
            rest,
        ]),
        Conversion::Incomplete(rest) => Term::tuple(vec![
            reason_atom(true),
            codepoints_to_list(&codepoints),
            rest,
        ]),
    }
}

/// Build the `characters_to_binary` result term for a UTF-8 out-encoding:
/// the bare UTF-8 binary on success, or `{error|incomplete, BinSoFar, Rest}`
/// (`erl_unicode.c` `build_utf8_return`).
fn utf8_binary_result(codepoints: Vec<i64>, conv: Conversion) -> Term {
    match conv {
        Conversion::Complete => Term::binary(codepoints_to_utf8(&codepoints)),
        Conversion::Error(rest) => Term::tuple(vec![
            reason_atom(false),
            Term::binary(codepoints_to_utf8(&codepoints)),
            rest,
        ]),
        Conversion::Incomplete(rest) => Term::tuple(vec![
            reason_atom(true),
            Term::binary(codepoints_to_utf8(&codepoints)),
            rest,
        ]),
    }
}

/// Re-encode a completed conversion as a Latin-1 binary (`characters_to_binary`
/// with `OutEncoding = latin1`). A codepoint above 255 cannot be represented
/// and yields `{error, Latin1SoFar, [[Cp] | ...]}` -- OTP `unicode.erl`
/// `characters_to_binary_int/3`'s `ml_map` over-limit clause, which wraps the
/// offending codepoint as `[Cp]`.
fn latin1_binary_result(codepoints: Vec<i64>, conv: Conversion) -> Term {
    // Walk the codepoints; the first one > 255 is the latin1-encoding failure.
    let mut bytes = Vec::with_capacity(codepoints.len());
    for (idx, &cp) in codepoints.iter().enumerate() {
        if (0..=0xFF).contains(&cp) {
            bytes.push(cp as u8);
            continue;
        }
        // Over-limit: the rest is the offending codepoint (wrapped `[Cp]`)
        // followed by the remaining codepoints, then any input-decode Rest.
        let mut rest = match &conv {
            Conversion::Error(r) | Conversion::Incomplete(r) => r.clone(),
            Conversion::Complete => Term::nil(),
        };
        for &later in codepoints[idx + 1..].iter().rev() {
            rest = Term::cons(Term::int(later), rest);
        }
        rest = Term::cons(Term::cons(Term::int(cp), Term::nil()), rest);
        return Term::tuple(vec![reason_atom(false), Term::binary(bytes), rest]);
    }
    // Every codepoint fit in latin1; fold the input-decode outcome through.
    match conv {
        Conversion::Complete => Term::binary(bytes),
        Conversion::Error(rest) => Term::tuple(vec![reason_atom(false), Term::binary(bytes), rest]),
        Conversion::Incomplete(rest) => {
            Term::tuple(vec![reason_atom(true), Term::binary(bytes), rest])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(cps: &[i64]) -> Term {
        cps.iter()
            .rev()
            .fold(Term::nil(), |acc, &cp| Term::cons(Term::int(cp), acc))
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

    /// An invalid byte sequence in a binary is returned as `{error, [], Rest}`
    /// (errors-as-values), NOT raised as `badarg`.
    ///
    /// OTP 29.0.5: `unicode:characters_to_list(<<255,254>>, utf8)`
    /// -> `{error, [], <<255,254>>}`.
    #[test]
    fn characters_to_list_1_invalid_utf8_binary_returns_error_tuple() {
        let r = bif_characters_to_list_1_inner(Term::binary(vec![0xFF, 0xFE])).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![
                atom("error"),
                Term::nil(),
                Term::binary(vec![0xFF, 0xFE]),
            ])
        );
    }

    #[test]
    fn characters_to_list_1_nested_iolist_flattens() {
        // ["A", [<<"B">>, [67]], <<"D">>] -> "ABCD"
        let inner_inner = list(&[67]);
        let inner = Term::cons(
            Term::binary(b"B".to_vec()),
            Term::cons(inner_inner, Term::nil()),
        );
        let outer = Term::cons(
            list(&[65]),
            Term::cons(inner, Term::cons(Term::binary(b"D".to_vec()), Term::nil())),
        );
        let r = bif_characters_to_list_1_inner(outer).unwrap();
        assert_eq!(r, list(&[65, 66, 67, 68]));
    }

    #[test]
    fn characters_to_list_2_latin1_decodes_each_byte_as_codepoint() {
        let bytes = vec![0xC0u8, 0xC1, 0xC2]; // Latin-1: À Á Â (codepoints 0xC0..0xC2)
        let r = bif_characters_to_list_2_inner(Term::binary(bytes), atom("latin1")).unwrap();
        assert_eq!(r, list(&[0xC0, 0xC1, 0xC2]));
    }

    /// A genuinely-invalid encoding atom is a `badarg` at the native BIF.
    ///
    /// Note: `{utf16,_}` / `{utf32,_}` are NOT invalid -- in production they are
    /// redirected to the loaded `unicode.beam`'s pure-Erlang `*_int/2` by the
    /// interpreter dispatch before this BIF is consulted (the C-BIF `BIF_TRAP2`
    /// analogue), so they never reach `parse_in_enc`. This test pins the
    /// remaining catch-all: an unrecognised encoding atom (`utf7`) raises
    /// `badarg`, matching the C BIF.
    #[test]
    fn characters_to_list_2_invalid_encoding_raises_badarg() {
        let r = bif_characters_to_list_2_inner(Term::binary(b"hi".to_vec()), atom("utf7"));
        assert!(r.is_err());
    }

    #[test]
    fn characters_to_list_1_non_chardata_raises_badarg() {
        let r = bif_characters_to_list_1_inner(Term::int(42));
        assert!(r.is_err());
    }

    /// A surrogate-range codepoint in a list is an `{error, ..}` value, not a
    /// `badarg`.
    ///
    /// OTP 29.0.5: `unicode:characters_to_binary([16#D800], utf8)`
    /// -> `{error, <<>>, [55296]}`. The list form yields `{error, [], [55296]}`.
    #[test]
    fn characters_to_list_1_surrogate_codepoint_returns_error_tuple() {
        let r = bif_characters_to_list_1_inner(list(&[0xD800])).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), Term::nil(), list(&[0xD800])])
        );
    }

    /// A wrong-TYPE element nested in a chardata list raises `badarg` -- it is
    /// NOT an errors-as-values `{error, ..}`. OTP distinguishes a type mismatch
    /// (a tuple / atom / float / pid where chardata permits only integers,
    /// lists, and binaries -> `badarg`) from a valid-typed-but-invalid VALUE (an
    /// out-of-range codepoint or malformed UTF-8 byte -> `{error, ..}`).
    ///
    /// OTP 29.0.5:
    ///   `unicode:characters_to_binary([$a, {x}, $b])` -> raises `badarg`
    ///   `unicode:characters_to_binary([$a, foo, $b])` -> raises `badarg`
    ///   `unicode:characters_to_binary([$a, 1.5, $b])` -> raises `badarg`
    ///
    /// Regression guard for the iex double-TAB completion-listing crash:
    /// `prim_tty.erl::characters_to_output/1` wraps `characters_to_binary` in a
    /// `try .. catch error:badarg` and relies on the RAISE to re-encode its
    /// `{ansi, _}` buffer markers. When DREAM returned an `{error, ..}` tuple
    /// instead, the catch never fired and the error tuple corrupted the io
    /// buffer, crashing `iolist_to_iovec` in the user_drv driver.
    #[test]
    fn characters_to_binary_tuple_element_raises_badarg() {
        let input = Term::cons(
            Term::int(b'a' as i64),
            Term::cons(
                Term::tuple(vec![atom("x")]),
                Term::cons(Term::int(b'b' as i64), Term::nil()),
            ),
        );
        let r = bif_characters_to_binary_1_inner(input);
        assert!(
            r.is_err(),
            "a tuple list-element must raise badarg, got {r:?}"
        );
    }

    /// A wrapped `{ansi, Binary}` marker -- the exact shape `prim_tty.erl`
    /// builds for SGR escape sequences in the completion listing -- must raise
    /// `badarg` (a 2-tuple is not chardata), so `characters_to_output/1`'s
    /// `catch error:badarg` re-encodes it.
    #[test]
    fn characters_to_binary_ansi_marker_tuple_raises_badarg() {
        // [{ansi, <<27,91,52,54,109>>}, $a, $b, {ansi, <<27,40,66>>}]
        let ansi = |bytes: &[u8]| Term::tuple(vec![atom("ansi"), Term::binary(bytes.to_vec())]);
        let input = Term::cons(
            ansi(&[27, 91, 52, 54, 109]),
            Term::cons(
                Term::int(b'a' as i64),
                Term::cons(
                    Term::int(b'b' as i64),
                    Term::cons(ansi(&[27, 40, 66]), Term::nil()),
                ),
            ),
        );
        let r = bif_characters_to_binary_1_inner(input);
        assert!(
            r.is_err(),
            "an {{ansi, _}} marker tuple must raise badarg, got {r:?}"
        );
    }

    /// An atom element raises badarg (the `characters_to_list` form too).
    #[test]
    fn characters_to_list_atom_element_raises_badarg() {
        let input = Term::cons(
            Term::int(b'a' as i64),
            Term::cons(atom("foo"), Term::cons(Term::int(b'b' as i64), Term::nil())),
        );
        let r = bif_characters_to_list_1_inner(input);
        assert!(
            r.is_err(),
            "an atom list-element must raise badarg, got {r:?}"
        );
    }

    /// A genuinely-invalid VALUE -- an out-of-range codepoint -- must STILL be
    /// errors-as-values (`{error, ..}`), NOT badarg. Guards against the
    /// type-error fix over-reaching into the value-error path.
    ///
    /// OTP 29.0.5: `unicode:characters_to_binary([$a, 16#110000, $b])`
    /// -> `{error, <<"a">>, [16#110000, $b]}`.
    #[test]
    fn characters_to_binary_out_of_range_codepoint_stays_error_value() {
        let input = Term::cons(
            Term::int(b'a' as i64),
            Term::cons(
                Term::int(0x110000),
                Term::cons(Term::int(b'b' as i64), Term::nil()),
            ),
        );
        let r =
            bif_characters_to_binary_1_inner(input).expect("must be errors-as-values, not raise");
        assert_eq!(
            r,
            Term::tuple(vec![
                atom("error"),
                bin(b"a"),
                Term::cons(
                    Term::int(0x110000),
                    Term::cons(Term::int(b'b' as i64), Term::nil())
                ),
            ])
        );
    }

    /// A bignum codepoint is a value error, not a type error.
    ///
    /// `is_integer/1` is true for a boxed integer, so OTP's chardata walk
    /// treats it as an ordinary out-of-range codepoint and stops with
    /// `{error, EncodedSoFar, Rest}`. Reading it as "not an integer" raised
    /// `badarg` instead, which user code catching the error tuple could not
    /// see. Every DREAM small integer is i61-bounded and 0x10FFFF fits that,
    /// so a boxed codepoint is always out of range.
    ///
    /// OTP 29.0.5: `unicode:characters_to_binary([$a, 1 bsl 62, $b])`
    /// -> `{error, <<"a">>, [4611686018427387904, $b]}`.
    #[test]
    fn characters_to_binary_bignum_codepoint_stays_error_value() {
        let big = Term::bigint("4611686018427387904".parse::<num_bigint::BigInt>().unwrap());
        let input = Term::cons(
            Term::int(b'a' as i64),
            Term::cons(big.clone(), Term::cons(Term::int(b'b' as i64), Term::nil())),
        );
        let r =
            bif_characters_to_binary_1_inner(input).expect("must be errors-as-values, not raise");
        assert_eq!(
            r,
            Term::tuple(vec![
                atom("error"),
                bin(b"a"),
                Term::cons(big, Term::cons(Term::int(b'b' as i64), Term::nil())),
            ])
        );
    }

    /// The negative side of the same guard: still a value error.
    ///
    /// OTP 29.0.5: `unicode:characters_to_binary([-(1 bsl 62)])`
    /// -> `{error, <<>>, [-4611686018427387904]}`.
    #[test]
    fn characters_to_binary_negative_bignum_codepoint_stays_error_value() {
        let big = Term::bigint(
            "-4611686018427387904"
                .parse::<num_bigint::BigInt>()
                .unwrap(),
        );
        let input = Term::cons(big.clone(), Term::nil());
        let r =
            bif_characters_to_binary_1_inner(input).expect("must be errors-as-values, not raise");
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), bin(b""), Term::cons(big, Term::nil())])
        );
    }

    /// `characters_to_list/1` takes the same path.
    ///
    /// OTP 29.0.5: `unicode:characters_to_list([1 bsl 62])`
    /// -> `{error, [], [4611686018427387904]}`.
    #[test]
    fn characters_to_list_bignum_codepoint_stays_error_value() {
        let big = Term::bigint("4611686018427387904".parse::<num_bigint::BigInt>().unwrap());
        let input = Term::cons(big.clone(), Term::nil());
        let r = bif_characters_to_list_1_inner(input).expect("must be errors-as-values, not raise");
        assert_eq!(
            r,
            Term::tuple(vec![
                atom("error"),
                Term::nil(),
                Term::cons(big, Term::nil())
            ])
        );
    }

    // -----------------------------------------------------------------------
    // unicode:bin_is_7bit/1 tests
    // -----------------------------------------------------------------------

    /// `bin_is_7bit/1` returns `true` for a binary with all bytes < 128.
    ///
    /// OTP probe (OTP 29.0.5): `unicode:bin_is_7bit(<<1,2,127>>)` -> `true`.
    /// OTP C source: `erts/emulator/beam/erl_unicode.c:unicode_bin_is_7bit_1`.
    #[test]
    fn bin_is_7bit_true_for_all_low_bytes() {
        let bin = Term::binary(vec![1u8, 2, 127]);
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `false` when any byte >= 128.
    ///
    /// OTP probe (OTP 29.0.5): `unicode:bin_is_7bit(<<1,2,128>>)` -> `false`.
    #[test]
    fn bin_is_7bit_false_for_high_byte() {
        let bin = Term::binary(vec![1u8, 2, 128]);
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "expected false, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `true` for an empty binary.
    ///
    /// OTP probe (OTP 29.0.5): `unicode:bin_is_7bit(<<>>)` -> `true`.
    #[test]
    fn bin_is_7bit_true_for_empty_binary() {
        let bin = Term::binary(Vec::new());
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true for empty binary, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `false` for a non-binary argument.
    ///
    /// OTP probe (OTP 29.0.5, `erl_unicode.c:unicode_bin_is_7bit_1`):
    /// `erts_get_aligned_binary_bytes` returns NULL for non-binaries, and
    /// the C BIF returns `am_false` -- not badarg.
    #[test]
    fn bin_is_7bit_false_for_non_binary() {
        let not_bin = Term::atom(erly_symbols::Atom::from_utf8(b"hello").unwrap());
        let r = bif_bin_is_7bit_1_inner(not_bin).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "expected false for non-binary, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `false` for byte value 128 (0x80, first high bit set).
    #[test]
    fn bin_is_7bit_false_for_byte_128() {
        let bin = Term::binary(vec![128u8]);
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "expected false for byte 128, got {:?}",
            r
        );
    }

    /// `bin_is_7bit/1` returns `true` for byte value 127 (0x7F, last 7-bit value).
    #[test]
    fn bin_is_7bit_true_for_byte_127() {
        let bin = Term::binary(vec![127u8]);
        let r = bif_bin_is_7bit_1_inner(bin).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true for byte 127, got {:?}",
            r
        );
    }

    // -----------------------------------------------------------------------
    // characters_to_binary / characters_to_list -- errors-as-values
    //
    // Every expected value below is the literal OTP 29.0.5 output, captured
    // via `mise exec -- erl`. See `erl_unicode.c` `build_utf8_return` /
    // `finalize_list_to_list` for the tuple shapes.
    // -----------------------------------------------------------------------

    fn bin(bytes: &[u8]) -> Term {
        Term::binary(bytes.to_vec())
    }

    /// A valid UTF-8 string round-trips unchanged (no tuple wrapper).
    ///
    /// OTP: `unicode:characters_to_binary(<<"abc">>, utf8)` -> `<<"abc">>`.
    #[test]
    fn characters_to_binary_valid_is_identity() {
        let r = bif_characters_to_binary_1_inner(bin(b"abc")).unwrap();
        assert_eq!(r, bin(b"abc"));
    }

    /// An invalid byte sequence mid-binary -> `{error, EncodedSoFar, Rest}`.
    ///
    /// OTP: `unicode:characters_to_binary(<<255,254>>, utf8)`
    /// -> `{error, <<>>, <<255,254>>}`.
    #[test]
    fn characters_to_binary_invalid_returns_error_value() {
        let r = bif_characters_to_binary_2_inner(bin(&[255, 254]), atom("utf8")).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), bin(&[]), bin(&[255, 254])])
        );
    }

    /// An invalid byte after valid prefix -> the error Rest starts at the bad
    /// byte.
    ///
    /// OTP: `unicode:characters_to_binary(<<"x",255,"y">>, utf8)`
    /// -> `{error, <<120>>, <<255,121>>}`.
    #[test]
    fn characters_to_binary_invalid_mid_stream() {
        let r = bif_characters_to_binary_1_inner(bin(&[b'x', 255, b'y'])).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), bin(b"x"), bin(&[255, b'y'])])
        );
    }

    /// A truncated multi-byte sequence at the very end -> `{incomplete, ..}`.
    ///
    /// OTP: `unicode:characters_to_binary(<<"abc",195>>, utf8)`
    /// -> `{incomplete, <<"abc">>, <<195>>}`.
    #[test]
    fn characters_to_binary_truncated_tail_returns_incomplete() {
        let r = bif_characters_to_binary_1_inner(bin(&[b'a', b'b', b'c', 195])).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("incomplete"), bin(b"abc"), bin(&[195])])
        );
    }

    /// `characters_to_list` error: EncodedSoFar is a LIST, not a binary.
    ///
    /// OTP: `unicode:characters_to_list(<<"x",255,"y">>, utf8)`
    /// -> `{error, "x", <<255,121>>}` i.e. `{error, [120], <<255,121>>}`.
    #[test]
    fn characters_to_list_error_encoded_is_list() {
        let r = bif_characters_to_list_2_inner(bin(&[b'x', 255, b'y']), atom("utf8")).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), list(&[120]), bin(&[255, b'y'])])
        );
    }

    /// `characters_to_list` incomplete: list-so-far + truncated tail binary.
    ///
    /// OTP: `unicode:characters_to_list(<<"abc",195>>, utf8)`
    /// -> `{incomplete, "abc", <<195>>}`.
    #[test]
    fn characters_to_list_incomplete() {
        let r =
            bif_characters_to_list_2_inner(bin(&[b'a', b'b', b'c', 195]), atom("utf8")).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("incomplete"), list(&[97, 98, 99]), bin(&[195])])
        );
    }

    /// A list with a valid codepoint then a bad trailing binary: EncodedSoFar
    /// includes the encoded codepoint, Rest is the remaining list.
    ///
    /// OTP: `unicode:characters_to_binary([<<"ab">>, 16#FFFF, <<255>>], utf8)`
    /// -> `{error, <<"ab",239,191,191>>, [<<255>>]}`.
    #[test]
    fn characters_to_binary_codepoint_then_bad_binary() {
        let input = Term::cons(
            bin(b"ab"),
            Term::cons(Term::int(0xFFFF), Term::cons(bin(&[255]), Term::nil())),
        );
        let r = bif_characters_to_binary_1_inner(input).unwrap();
        let rest = Term::cons(bin(&[255]), Term::nil());
        assert_eq!(
            r,
            Term::tuple(vec![
                atom("error"),
                bin(&[b'a', b'b', 0xEF, 0xBF, 0xBF]),
                rest,
            ])
        );
    }

    /// A partial sequence split across two binaries COMPLETES (leftover carry).
    ///
    /// OTP: `unicode:characters_to_binary([<<195>>, <<169>>], utf8)`
    /// -> `<<195,169>>` (the codepoint U+00E9).
    #[test]
    fn characters_to_binary_partial_completes_across_binaries() {
        let input = Term::cons(bin(&[195]), Term::cons(bin(&[169]), Term::nil()));
        let r = bif_characters_to_binary_1_inner(input).unwrap();
        assert_eq!(r, bin(&[195, 169]));
    }

    /// A leftover partial binary followed by a non-completing element -> error,
    /// with the leftover prepended to the rest as `[leftover, Rest]`.
    ///
    /// OTP: `unicode:characters_to_list([<<"a">>, <<195>>, <<"b">>], utf8)`
    /// -> `{error, [97], [<<195>>, [<<98>>]]}`.
    #[test]
    fn characters_to_list_leftover_prepended_on_error() {
        let input = Term::cons(
            bin(b"a"),
            Term::cons(bin(&[195]), Term::cons(bin(b"b"), Term::nil())),
        );
        let r = bif_characters_to_list_2_inner(input, atom("utf8")).unwrap();
        // Rest = [<<195>>, [<<98>>]] = cons(<<195>>, cons([<<98>>], []))
        let inner = Term::cons(bin(b"b"), Term::nil());
        let rest = Term::cons(bin(&[195]), Term::cons(inner, Term::nil()));
        assert_eq!(r, Term::tuple(vec![atom("error"), list(&[97]), rest]));
    }

    /// An out-of-range codepoint in a list -> `{error, .., [Cp | Tail]}`.
    ///
    /// OTP: `unicode:characters_to_binary([16#110000], utf8)`
    /// -> `{error, <<>>, [1114112]}`.
    #[test]
    fn characters_to_binary_oversized_codepoint() {
        let r = bif_characters_to_binary_1_inner(list(&[0x110000])).unwrap();
        assert_eq!(
            r,
            Term::tuple(vec![atom("error"), bin(&[]), list(&[0x110000])])
        );
    }

    /// latin1 input: a high byte decodes 1-to-1 (no UTF-8 validation), so a
    /// raw Latin-1 binary is always valid.
    ///
    /// OTP: `unicode:characters_to_binary(<<255,254>>, latin1)`
    /// -> `<<"ÿþ">>` i.e. `<<195,191,195,190>>` (UTF-8 of U+00FF, U+00FE).
    #[test]
    fn characters_to_binary_latin1_in_is_valid() {
        let r = bif_characters_to_binary_2_inner(bin(&[255, 254]), atom("latin1")).unwrap();
        assert_eq!(r, bin(&[195, 191, 195, 190]));
    }

    /// latin1 input to `characters_to_list` yields the byte values as
    /// codepoints.
    ///
    /// OTP: `unicode:characters_to_list(<<255,254>>, latin1)` -> `[255, 254]`.
    #[test]
    fn characters_to_list_latin1_in() {
        let r = bif_characters_to_list_2_inner(bin(&[255, 254]), atom("latin1")).unwrap();
        assert_eq!(r, list(&[255, 254]));
    }

    /// `/3` with `latin1` out-encoding: an over-255 codepoint cannot be encoded
    /// and yields `{error, Latin1SoFar, [[Cp] | Tail]}`.
    ///
    /// OTP: `unicode:characters_to_binary([104, 16#FF, 256, 105], unicode, latin1)`
    /// -> `{error, <<104,255>>, [[256], 105]}`.
    #[test]
    fn characters_to_binary_3_latin1_out_over_limit() {
        let r = bif_characters_to_binary_3_inner(
            list(&[104, 0xFF, 256, 105]),
            atom("unicode"),
            atom("latin1"),
        )
        .unwrap();
        let rest = Term::cons(
            Term::cons(Term::int(256), Term::nil()),
            Term::cons(Term::int(105), Term::nil()),
        );
        assert_eq!(r, Term::tuple(vec![atom("error"), bin(&[104, 255]), rest]));
    }

    /// `/3` latin1 in, utf8 out re-encodes the bytes as UTF-8.
    ///
    /// OTP: `unicode:characters_to_binary(<<104,255,105>>, latin1, utf8)`
    /// -> `<<104,195,191,105>>`.
    #[test]
    fn characters_to_binary_3_latin1_in_utf8_out() {
        let r =
            bif_characters_to_binary_3_inner(bin(&[104, 255, 105]), atom("latin1"), atom("utf8"))
                .unwrap();
        assert_eq!(r, bin(&[104, 195, 191, 105]));
    }

    /// An empty binary converts to an empty binary, never a tuple.
    #[test]
    fn characters_to_binary_empty() {
        let r = bif_characters_to_binary_1_inner(bin(&[])).unwrap();
        assert_eq!(r, bin(&[]));
    }
}

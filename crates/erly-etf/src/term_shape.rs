//! Diagnostic helpers for describing and converting `Term` values.
//!
//! [`TermDescription`] gives a lightweight summary of a term's shape
//! for error messages, and the `expect_*` helpers assert specific
//! shapes with `Result<T, TermDescription>` returns.

use crate::term::{BigInt, BitBinary, Sign, Term};
use alloc::borrow::ToOwned as _;
use alloc::string::String;
use alloc::vec::Vec;
use erly_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// TermDescription
// ---------------------------------------------------------------------------

/// A thin, cloneable description of an unexpected `Term` shape.
///
/// Carries enough information for a useful error message without cloning
/// potentially-large sub-trees. Used by other erly crates to populate
/// error variants that describe a mismatched term.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TermDescription {
    /// An atom with the given string value.
    #[error("atom `{0}`")]
    Atom(String),
    /// A small integer or 32-bit integer with the given value.
    #[error("integer {0}")]
    Integer(i64),
    /// A tuple of the given arity.
    #[error("tuple/{0}")]
    Tuple(usize),
    /// A list with the given head length.
    #[error("list({length})")]
    List {
        /// Number of elements in the list head.
        length: usize,
    },
    /// A pid.
    #[error("pid")]
    Pid,
    /// A port.
    #[error("port")]
    Port,
    /// An Erlang map with the given entry count.
    #[error("map({entries})")]
    Map {
        /// Number of key-value pairs in the map.
        entries: usize,
    },
    /// A native record with the given field count.
    #[error("native_record({fields})")]
    NativeRecord {
        /// Number of fields in the native record.
        fields: usize,
    },
    /// A binary with the given byte count.
    #[error("binary({bytes})")]
    Binary {
        /// Number of bytes in the binary.
        bytes: usize,
    },
    /// A bit-shaped binary (bitstring), described by its buffer length and
    /// the number of significant bits in the final byte.
    ///
    /// Distinct from [`TermDescription::Binary`]: a bitstring is a different
    /// wire type, and a bare byte count would hide the bit alignment (a
    /// nine-bit value occupies two bytes, so `binary(2)` would suggest a
    /// sixteen-bit payload). Renders the bit total for the same reason: a
    /// nine-bit value is `bitbinary(9b)`, where `bitbinary(2+1b)` reads
    /// naturally as two bytes *plus* one bit and overstates it exactly the
    /// way `binary(2)` did. Field shape and rendering match the local
    /// `TermDescription::BitBinary` in `erly-syntax`.
    #[error("bitbinary({}b)", bit_total(*bytes, *bits_in_last_byte))]
    BitBinary {
        /// Length of the byte buffer, including the partially-filled final byte.
        bytes: usize,
        /// Significant bits in the final byte (`1..=8`; `0` only for `<<>>`).
        bits_in_last_byte: u8,
    },
    /// Any other shape not categorised above.
    ///
    /// Includes `BigInt` values: they are out-of-range for the `Integer(i64)`
    /// descriptor, and "integer 0" would mislead. `BigInt` appears only in
    /// pathological replies (e.g. a BigInt where a Pid was expected), so
    /// `OtherShape` is the correct diagnostic here.
    #[error("other term shape")]
    OtherShape,
}

/// Total significant bits in a bitstring whose buffer is `bytes` long and
/// whose final byte carries `bits_in_last_byte` significant bits.
///
/// The empty bitstring (`bytes == 0`, `bits_in_last_byte == 0`) is zero bits.
/// The arithmetic is u128-wide because a descriptor is a public value: a
/// hand-built `usize::MAX`-byte count must render, not overflow.
fn bit_total(bytes: usize, bits_in_last_byte: u8) -> u128 {
    (bytes.saturating_sub(1) as u128) * 8 + u128::from(bits_in_last_byte)
}

/// Produce a [`TermDescription`] from any `Term`.
///
/// `BigInt` maps to `OtherShape`. See the `OtherShape` variant doc for the
/// reasoning.
pub fn describe_term(t: &Term) -> TermDescription {
    match t {
        Term::Atom(a) => TermDescription::Atom(a.as_str().to_owned()),
        Term::SmallInteger(n) => TermDescription::Integer(*n as i64),
        Term::Integer(n) => TermDescription::Integer(*n as i64),
        // BigInts are out-of-range for the i64-typed Integer descriptor.
        // Reporting "integer 0" would actively lie in error messages.
        // They appear here only in pathological replies (a BigInt where a
        // Pid was expected, for instance), so OtherShape is correct.
        Term::BigInt(_) => TermDescription::OtherShape,
        Term::Tuple(elems) => TermDescription::Tuple(elems.len()),
        Term::List { elements, .. } => TermDescription::List {
            length: elements.len(),
        },
        Term::Nil => TermDescription::List { length: 0 },
        Term::Pid(_) => TermDescription::Pid,
        Term::Port(_) => TermDescription::Port,
        Term::Map(pairs) => TermDescription::Map {
            entries: pairs.len(),
        },
        Term::NativeRecord(record) => TermDescription::NativeRecord {
            fields: record.fields.len(),
        },
        Term::Binary(bytes) => TermDescription::Binary { bytes: bytes.len() },
        Term::BitBinary(bb) => TermDescription::BitBinary {
            bytes: bb.bytes().len(),
            bits_in_last_byte: bb.bits_in_last_byte(),
        },
        _ => TermDescription::OtherShape,
    }
}

// ---------------------------------------------------------------------------
// etf_map_get_atom_strict
// ---------------------------------------------------------------------------

/// Look up `key` in an atom-keyed ETF map, distinguishing key-absent from
/// wrong-type-value.
///
/// - `Ok(None)` -- no pair whose key is an atom matching `key`.
/// - `Ok(Some(atom))` -- key present and value is an atom.
/// - `Err(TermDescription)` -- key present but value is not an atom.
///   Carries `describe_term(value)` for diagnostic messages.
///
/// Non-atom keys in `pairs` are skipped; only `Term::Atom(k)` with
/// `k.as_str() == key` is considered a match.
pub fn etf_map_get_atom_strict(
    pairs: &[(Term, Term)],
    key: &str,
) -> Result<Option<Atom>, TermDescription> {
    for (k, v) in pairs {
        if let Term::Atom(ka) = k
            && ka.as_str() == key
        {
            return match v {
                Term::Atom(va) => Ok(Some(va.clone())),
                other => Err(describe_term(other)),
            };
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// term_to_u64
// ---------------------------------------------------------------------------

/// Extract a non-negative integer from a `Term`, returning `None` for any
/// other shape or for negative values.
///
/// Handles all three integer variants:
/// - `SmallInteger(u8)` -- always non-negative.
/// - `Integer(i32)` -- non-negative range only.
/// - `BigInt` -- a non-negative value up to `u64::MAX`.
///
/// `None` is returned for negative `Integer`, negative `BigInt`, `BigInt`
/// values that exceed `u64::MAX`, or any non-integer term shape.
pub fn term_to_u64(t: &Term) -> Option<u64> {
    match t {
        Term::SmallInteger(n) => Some(u64::from(*n)),
        Term::Integer(n) => u64::try_from(*n).ok(),
        Term::BigInt(b) => bigint_to_u64(b),
        _ => None,
    }
}

/// Convert a [`BigInt`] to `u64` if it is non-negative and fits.
///
/// `None` for a negative value or one above `u64::MAX`. Digits are
/// little-endian base-256, matching `BIG_EXT` / `SMALL_BIG_EXT` on the wire.
/// The value decides, not the stored width: high zero digits and a negative
/// zero, which a non-minimal encoder may write, read as the value they
/// spell, as `binary_to_term/1` reads them.
///
/// Prefer [`term_to_u64`] when you hold a whole [`Term`]; this entry point
/// exists for decoders that have already matched the `BigInt` variant and
/// want to attach their own typed error to the `None`.
pub fn bigint_to_u64(b: &BigInt) -> Option<u64> {
    let magnitude = bigint_magnitude(b)?;
    match b.sign {
        Sign::Positive => Some(magnitude),
        Sign::Negative => (magnitude == 0).then_some(0),
    }
}

/// The magnitude of a [`BigInt`] if it fits in `u64`, ignoring high zero
/// digits.
fn bigint_magnitude(b: &BigInt) -> Option<u64> {
    let significant = b.digits.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
    let digits = &b.digits[..significant];
    if digits.len() > 8 {
        return None;
    }
    Some(
        digits
            .iter()
            .enumerate()
            .fold(0, |val, (i, &byte)| val | u64::from(byte) << (i * 8)),
    )
}

// ---------------------------------------------------------------------------
// term_to_i64
// ---------------------------------------------------------------------------

/// Extract a signed integer from a `Term`, returning `None` for any other
/// shape or for values that do not fit in `i64`.
///
/// Handles all three integer variants:
/// - `SmallInteger(u8)` -- always fits in `i64`.
/// - `Integer(i32)` -- always fits in `i64`.
/// - `BigInt` -- positive or negative, fits in the `i64` signed range.
///
/// `None` is returned for a `BigInt` whose magnitude exceeds `i64::MAX`
/// (for positive values) or `2^63` (for negative values -- `i64::MIN`
/// has magnitude `2^63`), or for any non-integer term shape.
pub fn term_to_i64(t: &Term) -> Option<i64> {
    match t {
        Term::SmallInteger(n) => Some(i64::from(*n)),
        Term::Integer(n) => Some(i64::from(*n)),
        Term::BigInt(b) => bigint_to_i64(b),
        _ => None,
    }
}

/// Convert a [`BigInt`] to `i64` if the magnitude fits in the signed range.
fn bigint_to_i64(b: &BigInt) -> Option<i64> {
    let mag = bigint_magnitude(b)?;
    match b.sign {
        Sign::Positive => {
            // Positive BigInt fits in i64 iff magnitude <= i64::MAX.
            if mag <= i64::MAX as u64 {
                Some(mag as i64)
            } else {
                None
            }
        }
        Sign::Negative => {
            // Negative BigInt fits in i64 iff magnitude <= 2^63.
            // i64::MIN = -2^63, whose abs is 2^63 = i64::MAX as u64 + 1.
            if mag <= (i64::MAX as u64) + 1 {
                Some(mag.wrapping_neg() as i64)
            } else {
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Term construction from integer primitives
// ---------------------------------------------------------------------------

/// Build a [`Term`] from an `i64`, choosing the smallest ETF variant.
///
/// - `0..=255` -> [`Term::SmallInteger`]
/// - `-2_147_483_648..=2_147_483_647` (i32 range) -> [`Term::Integer`]
/// - otherwise -> [`Term::BigInt`]
pub fn term_from_i64(v: i64) -> Term {
    if let Ok(small) = u8::try_from(v) {
        return Term::SmallInteger(small);
    }
    if let Ok(int) = i32::try_from(v) {
        return Term::Integer(int);
    }
    let (sign, magnitude) = if v >= 0 {
        (Sign::Positive, v as u64)
    } else {
        (Sign::Negative, (v as u64).wrapping_neg())
    };
    Term::BigInt(bigint_from_u64(sign, magnitude))
}

/// Build a [`Term`] from a `u64`, choosing the smallest ETF variant.
///
/// - `0..=255` -> [`Term::SmallInteger`]
/// - `256..=2_147_483_647` -> [`Term::Integer`]
/// - otherwise -> [`Term::BigInt`]
pub fn term_from_u64(v: u64) -> Term {
    if let Ok(small) = u8::try_from(v) {
        return Term::SmallInteger(small);
    }
    if let Ok(int) = i32::try_from(v) {
        return Term::Integer(int);
    }
    Term::BigInt(bigint_from_u64(Sign::Positive, v))
}

fn bigint_from_u64(sign: Sign, mag: u64) -> BigInt {
    let bytes = mag.to_le_bytes();
    let len = 8 - bytes.iter().rev().take_while(|&&b| b == 0).count();
    BigInt {
        sign,
        digits: bytes[..len.max(1)].to_vec(),
    }
}

impl From<i64> for Term {
    fn from(v: i64) -> Self {
        term_from_i64(v)
    }
}

impl From<u64> for Term {
    fn from(v: u64) -> Self {
        term_from_u64(v)
    }
}

impl From<i32> for Term {
    fn from(v: i32) -> Self {
        term_from_i64(i64::from(v))
    }
}

impl From<u32> for Term {
    fn from(v: u32) -> Self {
        term_from_u64(u64::from(v))
    }
}

// ---------------------------------------------------------------------------
// Shape-asserting decode helpers
// ---------------------------------------------------------------------------
//
// Each helper checks that a `Term` has a specific shape and returns the
// extracted value, or returns `Err(describe_term(t))` on mismatch.
//
// The API is deliberately error-type-agnostic: every helper returns
// `Result<T, TermDescription>`. BIF-codec crates map the `Err` to their
// own error type at the call site with `.map_err(|got| MyError::DecodeX {
// call, key, got })`. This keeps the helpers free of any crate-specific
// error type while still providing the diagnostic `TermDescription` that
// those error types carry.
//
// `expect_atom` and `expect_pid` return owned clones, deliberately.
// `erly_symbols::Atom` is an `Arc<str>` and `Pid` is `{ Atom, u32, u32,
// u32 }`, so the clone is a relaxed refcount bump on one `Arc`, not an
// allocation. A borrowing `_ref` variant would move that bump to the
// caller rather than remove it, and would fork the canonical helper set
// every crate is told to import. Where a borrow genuinely pays --
// `expect_list_ref` and `expect_tuple_ref`, whose owned form would clone
// a whole `Vec<Term>` -- the crate already returns `&[Term]`. That is
// where the line belongs.

/// Expect an `Atom` term; return the cloned atom or the term's shape.
///
/// # Errors
///
/// Returns `Err(describe_term(t))` when `t` is not `Term::Atom`.
pub fn expect_atom(t: &Term) -> Result<Atom, TermDescription> {
    match t {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(describe_term(other)),
    }
}

/// Expect a boolean atom (`true` or `false`); return the decoded `bool`.
///
/// Both the wrong type (e.g. integer) and an atom that is neither `true`
/// nor `false` return `Err(describe_term(t))`.
///
/// # Errors
///
/// Returns `Err(describe_term(t))` when `t` is not the atom `true` or `false`.
pub fn expect_bool(t: &Term) -> Result<bool, TermDescription> {
    match t {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        other => Err(describe_term(other)),
    }
}

/// Expect a non-negative integer; return the value as `u64`.
///
/// Handles all three integer wire shapes: `SmallInteger`, `Integer` (i32),
/// and `BigInt`. Delegates to [`term_to_u64`] and surfaces `None` as a
/// typed `TermDescription` error.
///
/// # Errors
///
/// Returns `Err(describe_term(t))` for any non-integer term, a negative
/// integer, or a `BigInt` that exceeds `u64::MAX`.
pub fn expect_nonneg_integer(t: &Term) -> Result<u64, TermDescription> {
    term_to_u64(t).ok_or_else(|| describe_term(t))
}

/// Expect a proper list term stored as one segment; return a slice of its
/// elements.
///
/// Both `Term::Nil` (empty list) and `Term::List` with a `Nil` tail are
/// accepted. An improper list is a shape mismatch and fails loud: BIF
/// replies that carry an improper list where a proper one is expected are
/// malformed data, not silently decodable.
///
/// A returned slice must hold every element, so a proper list built in Rust
/// whose tail is another `Term::List` is rejected too. Decoded lists never
/// take that shape.
///
/// # Errors
///
/// Returns `Err(describe_term(t))` when `t` is neither `Nil` nor a `List`
/// whose tail is `Term::Nil`.
pub fn expect_list_ref(t: &Term) -> Result<&[Term], TermDescription> {
    match t {
        Term::Nil => Ok(&[]),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => Ok(elements.as_slice()),
        other => Err(describe_term(other)),
    }
}

/// Expect a tuple of a specific arity; return a slice of its elements.
///
/// # Errors
///
/// Returns `Err(describe_term(t))` when `t` is not a `Tuple` or when its
/// arity does not match `arity`.
pub fn expect_tuple_ref(t: &Term, arity: usize) -> Result<&[Term], TermDescription> {
    match t {
        Term::Tuple(elems) if elems.len() == arity => Ok(elems.as_slice()),
        other => Err(describe_term(other)),
    }
}

/// Expect a `Pid` term; return the cloned pid.
///
/// # Errors
///
/// Returns `Err(describe_term(t))` when `t` is not `Term::Pid`.
pub fn expect_pid(t: &Term) -> Result<Pid, TermDescription> {
    match t {
        Term::Pid(p) => Ok(p.clone()),
        other => Err(describe_term(other)),
    }
}

/// Decode a string from a `Binary`, charlist, or `Nil` term.
///
/// OTP BIF replies carry strings in three shapes:
///
/// - `Term::Binary` -- must be valid UTF-8; invalid bytes surface as
///   `Err(describe_term(t))` rather than silently replacing them with
///   U+FFFD replacement characters.
/// - `Term::List` -- a charlist (list of Unicode codepoint integers).
///   Each element must be an integer, stored in any of the three integer
///   variants, whose value is a valid Unicode scalar value. Any element
///   that fails the codepoint check surfaces as `Err(describe_term(element))` rather
///   than silently truncating the string.
/// - `Term::Nil` -- the empty charlist; returns `Ok(String::new())`.
///
/// This is the canonical "string from BIF reply" decoder for BIF
/// codec crates. The strict validation follows the
/// no-fabrication discipline (`CONTRIBUTING.md`): a
/// binary with invalid UTF-8 bytes, or a charlist containing an
/// out-of-range codepoint, is a wire-shape mismatch that must surface
/// as a typed error rather than produce silently-substituted output.
///
/// # Errors
///
/// Returns `Err(TermDescription)` on any shape mismatch -- wrong outer
/// term type, a `Binary` with invalid UTF-8, non-integer list element,
/// out-of-range Unicode codepoint, or an improper charlist (a list that
/// ends in neither `Nil` nor another `List`): a string must be a proper
/// charlist, so an improper one is malformed input and fails loud rather
/// than silently decoding its proper prefix. A Rust-built list whose tail
/// is another `Term::List` is read through to its end.
pub fn decode_string(t: &Term) -> Result<String, TermDescription> {
    match t {
        Term::Binary(bytes) => core::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| describe_term(t)),
        Term::List { .. } => {
            // A Rust-built list may continue in a `Term::List` tail; follow
            // it. A string must be a proper charlist, so any other non-Nil
            // tail is malformed string data -- fail loud rather than decode
            // the proper prefix silently.
            let mut s = String::new();
            let mut rest = t;
            loop {
                match rest {
                    Term::List { elements, tail } => {
                        for e in elements {
                            let c = term_to_u64(e)
                                .and_then(|value| u32::try_from(value).ok())
                                .and_then(char::from_u32)
                                .ok_or_else(|| describe_term(e))?;
                            s.push(c);
                        }
                        rest = tail;
                    }
                    Term::Nil => return Ok(s),
                    _ => return Err(describe_term(t)),
                }
            }
        }
        // Empty string can arrive as Nil (empty charlist).
        Term::Nil => Ok(String::new()),
        other => Err(describe_term(other)),
    }
}

// ---------------------------------------------------------------------------
// Owned-payload decode helpers
// ---------------------------------------------------------------------------
//
// The `into_*` family is the consuming counterpart to the `expect_*`
// helpers above: same `Result<T, TermDescription>` return, same
// `.map_err(|got| MyError::DecodeX { call, key, got })` call-site idiom,
// but the payload is moved out of the term rather than copied out of a
// borrow. Reach for these whenever the caller already owns the `Term`.
//
// Why a separate family rather than a method on `Term`: `Term` has a
// manual `Drop` impl (the iterative destructor that keeps deeply nested
// terms off the Rust call stack), so `match owned { Term::Binary(b) => b }`
// is rejected with E0509. Field-level `mem::take` through `&mut` is the
// escape, and it copies nothing. Each helper does that internally and
// consumes the `Term` at the seam, so no caller is ever left holding a
// hollowed-out husk.
//
// Coverage is deliberately limited to variants whose payload is an owned
// heap container -- `Vec<u8>`, `Vec<Term>`, `Vec<(Term, Term)>`, `String`.
// There is no `into_atom` / `into_pid` / `into_bool` /
// `into_nonneg_integer`: `Atom` is an `Arc<str>` and `Pid` is
// `{ Atom, u32, u32, u32 }`, so `expect_atom` / `expect_pid` cost one
// relaxed refcount bump with nothing to reclaim, and an owned variant
// would only relocate the bump while forking the canonical helper set.
// The same reasoning is recorded above `expect_atom`.
//
// On mismatch every helper builds its `TermDescription` from the term
// *before* anything is moved out, so the diagnostic
// `CONTRIBUTING.md`'s resilience discipline requires is never traded away for the
// allocation win.

/// Expect a `Binary` term; return its bytes without copying them.
///
/// Consuming counterpart to matching `Term::Binary` and cloning the
/// buffer. Use this whenever the caller owns the term -- a BEAM module
/// or a file read arrives as one `Vec<u8>`, and the clone is a full
/// memcpy of it.
///
/// # Errors
///
/// Returns `Err(describe_term(&t))` when `t` is not `Term::Binary`.
pub fn into_binary(mut t: Term) -> Result<Vec<u8>, TermDescription> {
    match &mut t {
        Term::Binary(bytes) => Ok(core::mem::take(bytes)),
        other => Err(describe_term(other)),
    }
}

/// Expect a `BitBinary` term; return it without copying its buffer.
///
/// Use [`BitBinary::into_parts`] to split the result into its byte
/// buffer and trailing-bit count.
///
/// # Errors
///
/// Returns `Err(describe_term(&t))` when `t` is not `Term::BitBinary`.
pub fn into_bit_binary(mut t: Term) -> Result<BitBinary, TermDescription> {
    match &mut t {
        // BitBinary::default() is the empty bitstring `<<>>`, so the
        // husk left behind is a valid term for the instant before it
        // is dropped.
        Term::BitBinary(bb) => Ok(core::mem::take(bb)),
        other => Err(describe_term(other)),
    }
}

/// Expect a tuple of a specific arity; return its elements without
/// copying the subtrees.
///
/// Consuming counterpart to [`expect_tuple_ref`]. The returned `Vec` can
/// be drained with `into_iter` or `pop` to hand each element on by
/// value.
///
/// # Errors
///
/// Returns `Err(describe_term(&t))` when `t` is not a `Tuple` or when
/// its arity does not match `arity`.
pub fn into_tuple(mut t: Term, arity: usize) -> Result<Vec<Term>, TermDescription> {
    match &mut t {
        Term::Tuple(elems) if elems.len() == arity => Ok(core::mem::take(elems)),
        other => Err(describe_term(other)),
    }
}

/// Expect a proper list term; return its elements without copying the
/// subtrees.
///
/// Consuming counterpart to [`expect_list_ref`], with the same shape
/// rules: `Term::Nil` yields an empty `Vec`, and an improper list
/// (non-`Nil` tail) is a shape mismatch that fails loud.
///
/// # Errors
///
/// Returns `Err(describe_term(&t))` when `t` is neither `Nil` nor a
/// proper `List`.
pub fn into_list(mut t: Term) -> Result<Vec<Term>, TermDescription> {
    match &mut t {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
            Ok(core::mem::take(elements))
        }
        other => Err(describe_term(other)),
    }
}

/// Expect a map term; return its key-value pairs in insertion order
/// without copying the subtrees.
///
/// # Errors
///
/// Returns `Err(describe_term(&t))` when `t` is not `Term::Map`.
pub fn into_map(mut t: Term) -> Result<Vec<(Term, Term)>, TermDescription> {
    match &mut t {
        Term::Map(pairs) => Ok(core::mem::take(pairs)),
        other => Err(describe_term(other)),
    }
}

/// Decode a string from an owned `Binary`, charlist, or `Nil` term.
///
/// Consuming counterpart to [`decode_string`], accepting exactly the
/// same three shapes with the same strict validation. The `Binary` arm
/// reuses the term's byte buffer as the `String`'s backing storage, so
/// no copy is made; the charlist arm builds a fresh `String` either way
/// and is identical to [`decode_string`].
///
/// # Errors
///
/// Returns `Err(TermDescription)` on any shape mismatch -- wrong outer
/// term type, a `Binary` with invalid UTF-8, non-integer list element,
/// out-of-range Unicode codepoint, or an improper charlist.
pub fn into_string(mut t: Term) -> Result<String, TermDescription> {
    match &mut t {
        // On the error path `FromUtf8Error` hands the buffer back, so
        // the byte count in the diagnostic is the real one rather than
        // the emptied husk's zero.
        Term::Binary(bytes) => {
            String::from_utf8(core::mem::take(bytes)).map_err(|e| TermDescription::Binary {
                bytes: e.as_bytes().len(),
            })
        }
        _ => decode_string(&t),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{BigInt, Sign, Term};
    use alloc::boxed::Box;
    use alloc::string::ToString as _;
    use alloc::vec;
    use alloc::vec::Vec;
    use erly_symbols::{Atom, Pid};

    // ---- describe_term ----

    #[test]
    fn describe_atom() {
        let t = Term::Atom(Atom::known("hello"));
        assert_eq!(describe_term(&t), TermDescription::Atom("hello".to_owned()));
    }

    #[test]
    fn describe_small_integer() {
        let t = Term::SmallInteger(42);
        assert_eq!(describe_term(&t), TermDescription::Integer(42));
    }

    #[test]
    fn describe_integer() {
        let t = Term::Integer(-7);
        assert_eq!(describe_term(&t), TermDescription::Integer(-7));
    }

    #[test]
    fn describe_bigint_is_other_shape() {
        // BigInt maps to OtherShape regardless of magnitude; Integer(0)
        // would lie in error messages.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 2], // 2^32
        });
        assert_eq!(describe_term(&big), TermDescription::OtherShape);
    }

    #[test]
    fn describe_tuple() {
        let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        assert_eq!(describe_term(&t), TermDescription::Tuple(2));
    }

    #[test]
    fn describe_list() {
        let t = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(describe_term(&t), TermDescription::List { length: 1 });
    }

    #[test]
    fn describe_nil() {
        assert_eq!(
            describe_term(&Term::Nil),
            TermDescription::List { length: 0 }
        );
    }

    #[test]
    fn describe_pid() {
        let node = Atom::known("nonode@nohost");
        let t = Term::Pid(Pid::new(node, 0, 0, 1));
        assert_eq!(describe_term(&t), TermDescription::Pid);
    }

    #[test]
    fn describe_port() {
        use erly_symbols::Port;
        let node = Atom::known("nonode@nohost");
        let t = Term::Port(Port::new(node, 1, 1));
        assert_eq!(describe_term(&t), TermDescription::Port);
    }

    #[test]
    fn describe_map() {
        let t = Term::Map(vec![
            (Term::SmallInteger(1), Term::SmallInteger(2)),
            (Term::SmallInteger(3), Term::SmallInteger(4)),
        ]);
        assert_eq!(describe_term(&t), TermDescription::Map { entries: 2 });
    }

    #[test]
    fn describe_binary() {
        let t = Term::Binary(vec![0, 1, 2, 3]);
        assert_eq!(describe_term(&t), TermDescription::Binary { bytes: 4 });
    }

    #[test]
    fn describe_float_is_other_shape() {
        use crate::term::EtfFloat;
        let t = Term::Float(EtfFloat::try_from(1.5_f64).unwrap());
        assert_eq!(describe_term(&t), TermDescription::OtherShape);
    }

    #[test]
    fn describe_bitbinary_is_not_binary() {
        use crate::term::BitBinary;
        // Nine significant bits occupy two bytes. Describing this as
        // `binary(2)` would claim a sixteen-bit payload.
        let t = Term::BitBinary(BitBinary::new(vec![0b1010_1010, 0b1000_0000], 1).unwrap());
        assert_eq!(
            describe_term(&t),
            TermDescription::BitBinary {
                bytes: 2,
                bits_in_last_byte: 1,
            }
        );
    }

    #[test]
    fn describe_empty_bitbinary() {
        use crate::term::BitBinary;
        let t = Term::BitBinary(BitBinary::new(Vec::new(), 0).unwrap());
        assert_eq!(
            describe_term(&t),
            TermDescription::BitBinary {
                bytes: 0,
                bits_in_last_byte: 0,
            }
        );
    }

    #[test]
    fn term_description_display_variants() {
        assert_eq!(
            TermDescription::Atom("foo".into()).to_string(),
            "atom `foo`"
        );
        assert_eq!(TermDescription::Integer(42).to_string(), "integer 42");
        assert_eq!(TermDescription::Tuple(3).to_string(), "tuple/3");
        assert_eq!(TermDescription::List { length: 2 }.to_string(), "list(2)");
        assert_eq!(TermDescription::Map { entries: 4 }.to_string(), "map(4)");
        assert_eq!(
            TermDescription::NativeRecord { fields: 2 }.to_string(),
            "native_record(2)"
        );
        assert_eq!(
            TermDescription::Binary { bytes: 8 }.to_string(),
            "binary(8)"
        );
        assert_eq!(
            TermDescription::BitBinary {
                bytes: 2,
                bits_in_last_byte: 1,
            }
            .to_string(),
            "bitbinary(9b)"
        );
        assert_eq!(TermDescription::Pid.to_string(), "pid");
        assert_eq!(TermDescription::Port.to_string(), "port");
        assert_eq!(TermDescription::OtherShape.to_string(), "other term shape");
    }

    // ---- etf_map_get_atom_strict ----

    #[test]
    fn map_get_atom_strict_empty_pairs_is_ok_none() {
        let result = etf_map_get_atom_strict(&[], "started");
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn map_get_atom_strict_key_absent_other_keys_present_is_ok_none() {
        let pairs = vec![
            (
                Term::Atom(Atom::known("name")),
                Term::Atom(Atom::known("peer@host")),
            ),
            (
                Term::Atom(Atom::known("name_type")),
                Term::Atom(Atom::known("static")),
            ),
        ];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn map_get_atom_strict_key_present_value_atom_is_ok_some() {
        let pairs = vec![(
            Term::Atom(Atom::known("started")),
            Term::Atom(Atom::known("static")),
        )];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Ok(Some(Atom::known("static"))));
    }

    #[test]
    fn map_get_atom_strict_key_present_value_integer_is_err() {
        let pairs = vec![(Term::Atom(Atom::known("started")), Term::SmallInteger(42))];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Err(TermDescription::Integer(42)));
    }

    #[test]
    fn map_get_atom_strict_key_present_value_pid_is_err() {
        let node = Atom::known("nonode@nohost");
        let pid = Pid::new(node, 0, 0, 1);
        let pairs = vec![(Term::Atom(Atom::known("started")), Term::Pid(pid))];
        let result = etf_map_get_atom_strict(&pairs, "started");
        assert_eq!(result, Err(TermDescription::Pid));
    }

    #[test]
    fn map_get_atom_strict_non_atom_key_in_pairs_is_skipped() {
        // Integer key that happens to have a matching-looking value must not
        // be returned; only Term::Atom keys are considered.
        let pairs = vec![(Term::SmallInteger(99), Term::Atom(Atom::known("static")))];
        let result = etf_map_get_atom_strict(&pairs, "99");
        assert_eq!(result, Ok(None));
    }

    // ---- term_to_u64 ----

    #[test]
    fn term_to_u64_small_integer() {
        assert_eq!(term_to_u64(&Term::SmallInteger(0)), Some(0));
        assert_eq!(term_to_u64(&Term::SmallInteger(255)), Some(255));
    }

    #[test]
    fn term_to_u64_positive_integer() {
        assert_eq!(term_to_u64(&Term::Integer(0)), Some(0));
        assert_eq!(term_to_u64(&Term::Integer(i32::MAX)), Some(i32::MAX as u64));
    }

    #[test]
    fn term_to_u64_negative_integer_is_none() {
        assert_eq!(term_to_u64(&Term::Integer(-1)), None);
        assert_eq!(term_to_u64(&Term::Integer(i32::MIN)), None);
    }

    #[test]
    fn term_to_u64_positive_bigint() {
        // 2^33 = 8589934592 -- exceeds i32::MAX, encoded as BigInt.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 2], // 2 * 256^4 = 2^33
        });
        assert_eq!(term_to_u64(&big), Some(8_589_934_592_u64));
    }

    #[test]
    fn term_to_u64_bigint_max_u64() {
        // u64::MAX = 0xFFFF...FF (8 bytes all 0xFF).
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        });
        assert_eq!(term_to_u64(&big), Some(u64::MAX));
    }

    #[test]
    fn term_to_u64_bigint_too_large_is_none() {
        // 9 digits -- does not fit in u64.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        assert_eq!(term_to_u64(&big), None);
    }

    #[test]
    fn term_to_u64_negative_bigint_is_none() {
        let big = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![1],
        });
        assert_eq!(term_to_u64(&big), None);
    }

    #[test]
    fn term_to_u64_non_integer_is_none() {
        assert_eq!(term_to_u64(&Term::Nil), None);
        assert_eq!(term_to_u64(&Term::Atom(Atom::known("foo"))), None);
    }

    // ---- bigint_to_u64 ----

    #[test]
    fn bigint_to_u64_accepts_zero_and_max() {
        assert_eq!(
            bigint_to_u64(&BigInt {
                sign: Sign::Positive,
                digits: vec![],
            }),
            Some(0)
        );
        assert_eq!(
            bigint_to_u64(&BigInt {
                sign: Sign::Positive,
                digits: vec![0xff; 8],
            }),
            Some(u64::MAX)
        );
    }

    #[test]
    fn bigint_to_u64_rejects_negative_without_a_caller_side_guard() {
        // The sign check lives in the helper, not at the call site: a
        // negative value's digits must not come back as a positive u64.
        assert_eq!(
            bigint_to_u64(&BigInt {
                sign: Sign::Negative,
                digits: vec![1],
            }),
            None
        );
    }

    #[test]
    fn bigint_to_u64_rejects_overflow() {
        assert_eq!(
            bigint_to_u64(&BigInt {
                sign: Sign::Positive,
                digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
            }),
            None
        );
    }

    // ---- term_to_i64 ----

    #[test]
    fn term_to_i64_small_integer() {
        assert_eq!(term_to_i64(&Term::SmallInteger(0)), Some(0));
        assert_eq!(term_to_i64(&Term::SmallInteger(255)), Some(255));
    }

    #[test]
    fn term_to_i64_positive_integer() {
        assert_eq!(term_to_i64(&Term::Integer(0)), Some(0));
        assert_eq!(
            term_to_i64(&Term::Integer(i32::MAX)),
            Some(i64::from(i32::MAX))
        );
    }

    #[test]
    fn term_to_i64_negative_integer() {
        assert_eq!(term_to_i64(&Term::Integer(-1)), Some(-1));
        assert_eq!(
            term_to_i64(&Term::Integer(i32::MIN)),
            Some(i64::from(i32::MIN))
        );
    }

    #[test]
    fn term_to_i64_positive_bigint() {
        // 253402300799 = EFILE_MAX_FILETIME; little-endian bytes [127, 65, 244, 255, 58].
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![127, 65, 244, 255, 58],
        });
        assert_eq!(term_to_i64(&big), Some(253_402_300_799_i64));
    }

    #[test]
    fn term_to_i64_negative_bigint() {
        // -2145916800 = EFILE_MIN_FILETIME; magnitude bytes [128, 23, 232, 127].
        let big = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![128, 23, 232, 127],
        });
        assert_eq!(term_to_i64(&big), Some(-2_145_916_800_i64));
    }

    #[test]
    fn term_to_i64_bigint_i64_min() {
        // i64::MIN = -2^63; magnitude is 2^63 = 0x80_00_00_00_00_00_00_00.
        let big = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0x80],
        });
        assert_eq!(term_to_i64(&big), Some(i64::MIN));
    }

    #[test]
    fn term_to_i64_bigint_i64_max() {
        // i64::MAX = 2^63 - 1 = 0x7F_FF_FF_FF_FF_FF_FF_FF.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F],
        });
        assert_eq!(term_to_i64(&big), Some(i64::MAX));
    }

    #[test]
    fn term_to_i64_positive_bigint_overflow_is_none() {
        // i64::MAX + 1 = 2^63 = 0x80_00_00_00_00_00_00_00 -- does not fit.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0x80],
        });
        assert_eq!(term_to_i64(&big), None);
    }

    #[test]
    fn term_to_i64_negative_bigint_overflow_is_none() {
        // Magnitude > 2^63 -- does not fit in i64.
        let big = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0x80],
        });
        assert_eq!(term_to_i64(&big), None);
    }

    #[test]
    fn term_to_i64_too_many_digits_is_none() {
        // 9 digits -- does not fit in i64.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        assert_eq!(term_to_i64(&big), None);
    }

    #[test]
    fn term_to_i64_non_integer_is_none() {
        assert_eq!(term_to_i64(&Term::Nil), None);
        assert_eq!(term_to_i64(&Term::Atom(Atom::known("foo"))), None);
    }

    #[test]
    fn integer_constructors_from_i64_and_u64() {
        assert_eq!(Term::from_i64(42), Term::SmallInteger(42));
        assert_eq!(Term::from_i64(-42), Term::Integer(-42));
        assert_eq!(term_to_i64(&Term::from_i64(i64::MIN)), Some(i64::MIN));
        assert_eq!(term_to_u64(&Term::from_u64(u64::MAX)), Some(u64::MAX));
    }

    // ---- term_from_i64 / term_from_u64 / From<i64> ----

    #[test]
    fn from_i64_small_integer_range() {
        assert_eq!(term_from_i64(0), Term::SmallInteger(0));
        assert_eq!(term_from_i64(255), Term::SmallInteger(255));
        assert_eq!(Term::from(0_i64), Term::SmallInteger(0));
    }

    #[test]
    fn from_i64_integer_range() {
        assert_eq!(term_from_i64(256), Term::Integer(256));
        assert_eq!(term_from_i64(-1), Term::Integer(-1));
        assert_eq!(term_from_i64(i32::MAX as i64), Term::Integer(i32::MAX));
        assert_eq!(term_from_i64(i32::MIN as i64), Term::Integer(i32::MIN));
    }

    #[test]
    fn from_i64_bigint_range() {
        let big_pos = term_from_i64(i64::MAX);
        assert_eq!(term_to_i64(&big_pos), Some(i64::MAX));
        let big_neg = term_from_i64(i64::MIN);
        assert_eq!(term_to_i64(&big_neg), Some(i64::MIN));
        let mid = term_from_i64(i32::MAX as i64 + 1);
        assert_eq!(term_to_i64(&mid), Some(i32::MAX as i64 + 1));
        let mid_neg = term_from_i64(i32::MIN as i64 - 1);
        assert_eq!(term_to_i64(&mid_neg), Some(i32::MIN as i64 - 1));
    }

    #[test]
    fn from_i64_roundtrip_through_encode_decode() {
        for &v in &[
            0_i64,
            1,
            255,
            256,
            -1,
            i32::MAX as i64,
            i32::MIN as i64,
            i64::MAX,
            i64::MIN,
        ] {
            let term = term_from_i64(v);
            let bytes = crate::encode_with_prefix(&term);
            let decoded = crate::decode_with_prefix(&bytes).unwrap();
            assert_eq!(term_to_i64(&decoded), Some(v), "roundtrip failed for {v}");
        }
    }

    #[test]
    fn from_u64_small_integer_range() {
        assert_eq!(term_from_u64(0), Term::SmallInteger(0));
        assert_eq!(term_from_u64(255), Term::SmallInteger(255));
        assert_eq!(Term::from(0_u64), Term::SmallInteger(0));
    }

    #[test]
    fn from_u64_integer_range() {
        assert_eq!(term_from_u64(256), Term::Integer(256));
        assert_eq!(term_from_u64(i32::MAX as u64), Term::Integer(i32::MAX));
    }

    #[test]
    fn from_u64_bigint_range() {
        let big = term_from_u64(u64::MAX);
        assert_eq!(term_to_u64(&big), Some(u64::MAX));
        let mid = term_from_u64(i32::MAX as u64 + 1);
        assert_eq!(term_to_u64(&mid), Some(i32::MAX as u64 + 1));
    }

    #[test]
    fn from_u64_roundtrip_through_encode_decode() {
        for &v in &[0_u64, 1, 255, 256, u64::MAX, i32::MAX as u64 + 1] {
            let term = term_from_u64(v);
            let bytes = crate::encode_with_prefix(&term);
            let decoded = crate::decode_with_prefix(&bytes).unwrap();
            assert_eq!(term_to_u64(&decoded), Some(v), "roundtrip failed for {v}");
        }
    }

    #[test]
    fn from_i32_and_u32_impls() {
        assert_eq!(Term::from(42_i32), Term::SmallInteger(42));
        assert_eq!(Term::from(-1_i32), Term::Integer(-1));
        assert_eq!(Term::from(42_u32), Term::SmallInteger(42));
        assert_eq!(Term::from(300_u32), Term::Integer(300));
    }

    // ---- expect_atom ----

    #[test]
    fn expect_atom_ok() {
        let t = Term::Atom(Atom::known("hello"));
        assert_eq!(expect_atom(&t).unwrap(), Atom::known("hello"));
    }

    #[test]
    fn expect_atom_wrong_type_is_err() {
        let t = Term::SmallInteger(1);
        assert_eq!(expect_atom(&t), Err(TermDescription::Integer(1)));
    }

    // ---- expect_bool ----

    #[test]
    fn expect_bool_true() {
        let t = Term::Atom(Atom::known("true"));
        assert_eq!(expect_bool(&t), Ok(true));
    }

    #[test]
    fn expect_bool_false() {
        let t = Term::Atom(Atom::known("false"));
        assert_eq!(expect_bool(&t), Ok(false));
    }

    #[test]
    fn expect_bool_other_atom_is_err() {
        let t = Term::Atom(Atom::known("maybe"));
        assert_eq!(
            expect_bool(&t),
            Err(TermDescription::Atom("maybe".to_owned()))
        );
    }

    #[test]
    fn expect_bool_integer_is_err() {
        let t = Term::SmallInteger(0);
        assert_eq!(expect_bool(&t), Err(TermDescription::Integer(0)));
    }

    // ---- expect_nonneg_integer ----

    #[test]
    fn expect_nonneg_integer_small_integer() {
        let t = Term::SmallInteger(42);
        assert_eq!(expect_nonneg_integer(&t), Ok(42));
    }

    #[test]
    fn expect_nonneg_integer_positive_integer() {
        let t = Term::Integer(1_000_000);
        assert_eq!(expect_nonneg_integer(&t), Ok(1_000_000));
    }

    #[test]
    fn expect_nonneg_integer_positive_bigint() {
        // 2^33 -- a non-negative BigInt fits u64 and decodes.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 2],
        });
        assert_eq!(expect_nonneg_integer(&big).unwrap(), 8_589_934_592_u64);
    }

    #[test]
    fn expect_nonneg_integer_negative_bigint_is_err() {
        let big = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0, 0, 0, 0, 2],
        });
        assert!(expect_nonneg_integer(&big).is_err());
    }

    #[test]
    fn expect_nonneg_integer_negative_is_err() {
        let t = Term::Integer(-1);
        assert_eq!(expect_nonneg_integer(&t), Err(TermDescription::Integer(-1)));
    }

    #[test]
    fn expect_nonneg_integer_atom_is_err() {
        let t = Term::Atom(Atom::known("nope"));
        assert_eq!(
            expect_nonneg_integer(&t),
            Err(TermDescription::Atom("nope".to_owned()))
        );
    }

    // ---- expect_list_ref ----

    #[test]
    fn expect_list_ref_nil_is_empty_slice() {
        assert_eq!(expect_list_ref(&Term::Nil), Ok([].as_slice()));
    }

    #[test]
    fn expect_list_ref_list_returns_elements() {
        let t = Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        };
        let slice = expect_list_ref(&t).unwrap();
        assert_eq!(slice.len(), 2);
        assert_eq!(slice[0], Term::SmallInteger(1));
    }

    #[test]
    fn expect_list_ref_improper_list_is_err() {
        // [1 | 2] -- non-Nil tail is malformed where a proper list is expected.
        let t = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::SmallInteger(2)),
        };
        assert!(
            expect_list_ref(&t).is_err(),
            "expected Err for improper list, got Ok"
        );
    }

    #[test]
    fn expect_list_ref_tuple_is_err() {
        let t = Term::Tuple(vec![Term::SmallInteger(1)]);
        assert_eq!(expect_list_ref(&t), Err(TermDescription::Tuple(1)));
    }

    // ---- expect_tuple_ref ----

    #[test]
    fn expect_tuple_ref_correct_arity() {
        let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        let slice = expect_tuple_ref(&t, 2).unwrap();
        assert_eq!(slice.len(), 2);
    }

    #[test]
    fn expect_tuple_ref_wrong_arity_is_err() {
        let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        assert_eq!(expect_tuple_ref(&t, 3), Err(TermDescription::Tuple(2)));
    }

    #[test]
    fn expect_tuple_ref_non_tuple_is_err() {
        let t = Term::SmallInteger(5);
        assert_eq!(expect_tuple_ref(&t, 2), Err(TermDescription::Integer(5)));
    }

    // ---- expect_pid ----

    #[test]
    fn expect_pid_ok() {
        let node = Atom::known("nonode@nohost");
        let pid = Pid::new(node, 0, 0, 1);
        let t = Term::Pid(pid.clone());
        assert_eq!(expect_pid(&t).unwrap(), pid);
    }

    #[test]
    fn expect_pid_atom_is_err() {
        let t = Term::Atom(Atom::known("self"));
        assert_eq!(
            expect_pid(&t),
            Err(TermDescription::Atom("self".to_owned()))
        );
    }

    // ---- decode_string ----

    #[test]
    fn decode_string_binary_utf8() {
        let t = Term::Binary(b"hello world".to_vec());
        assert_eq!(decode_string(&t).unwrap(), "hello world");
    }

    #[test]
    fn decode_string_binary_invalid_utf8_is_err() {
        // Invalid UTF-8 bytes must surface as a typed error, not be silently
        // replaced with U+FFFD replacement characters (no-fabrication rule).
        let t = Term::Binary(vec![0xFF, 0xFE]);
        assert!(
            decode_string(&t).is_err(),
            "expected Err for invalid UTF-8 binary, got Ok"
        );
    }

    #[test]
    fn decode_string_improper_charlist_is_err() {
        // [104 | bad] -- a non-Nil tail makes this an improper list, which is
        // malformed string data: fail loud, do not decode the "h" prefix.
        let t = Term::List {
            elements: vec![Term::SmallInteger(104)],
            tail: Box::new(Term::Atom(Atom::known("bad"))),
        };
        assert!(decode_string(&t).is_err());
    }

    #[test]
    fn decode_string_charlist_ascii() {
        // "hi" as a charlist: [104, 105]
        let t = Term::List {
            elements: vec![Term::SmallInteger(104), Term::SmallInteger(105)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(decode_string(&t).unwrap(), "hi");
    }

    #[test]
    fn decode_string_charlist_unicode_codepoint() {
        // U+1F600 (GRINNING FACE) as a charlist codepoint.
        let t = Term::List {
            elements: vec![Term::Integer(0x1F600)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(decode_string(&t).unwrap(), "\u{1F600}");
    }

    #[test]
    fn decode_string_nil_is_empty() {
        assert_eq!(decode_string(&Term::Nil).unwrap(), "");
    }

    #[test]
    fn decode_string_charlist_non_integer_element_is_err() {
        let t = Term::List {
            elements: vec![Term::Atom(Atom::known("bad"))],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(
            decode_string(&t),
            Err(TermDescription::Atom("bad".to_owned()))
        );
    }

    #[test]
    fn decode_string_charlist_negative_integer_is_err() {
        let t = Term::List {
            elements: vec![Term::Integer(-1)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(decode_string(&t), Err(TermDescription::Integer(-1)));
    }

    #[test]
    fn decode_string_charlist_invalid_codepoint_is_err() {
        // U+D800 is a surrogate -- not a valid Unicode scalar value.
        let t = Term::List {
            elements: vec![Term::Integer(0xD800)],
            tail: Box::new(Term::Nil),
        };
        // char::from_u32(0xD800) returns None; we surface the element as
        // TermDescription::Integer(0xD800).
        assert_eq!(decode_string(&t), Err(TermDescription::Integer(0xD800_i64)));
    }

    #[test]
    fn decode_string_wrong_outer_type_is_err() {
        let t = Term::SmallInteger(42);
        assert_eq!(decode_string(&t), Err(TermDescription::Integer(42)));
    }

    // ---- into_* (owned payload extraction) ----

    #[test]
    fn into_binary_moves_the_buffer() {
        let bytes: Vec<u8> = (0u8..=255).collect();
        let ptr = bytes.as_ptr();
        let t = Term::Binary(bytes);
        let taken = into_binary(t).unwrap();
        // Same allocation: the helper moved the buffer rather than
        // copying it. This is the whole point of the family.
        assert_eq!(taken.as_ptr(), ptr);
        assert_eq!(taken.len(), 256);
    }

    #[test]
    fn into_binary_wrong_shape_keeps_the_diagnostic() {
        let t = Term::Atom(Atom::known("nope"));
        assert_eq!(
            into_binary(t),
            Err(TermDescription::Atom("nope".to_owned()))
        );
    }

    #[test]
    fn into_bit_binary_moves_the_buffer() {
        let bb = BitBinary::new(vec![0xAB, 0x80], 3).unwrap();
        let ptr = bb.bytes().as_ptr();
        let taken = into_bit_binary(Term::BitBinary(bb)).unwrap();
        assert_eq!(taken.bytes().as_ptr(), ptr);
        assert_eq!(taken.bits_in_last_byte(), 3);
    }

    #[test]
    fn into_bit_binary_rejects_a_plain_binary() {
        let t = Term::Binary(vec![1, 2, 3]);
        assert_eq!(
            into_bit_binary(t),
            Err(TermDescription::Binary { bytes: 3 })
        );
    }

    #[test]
    fn into_tuple_moves_the_elements() {
        let t = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(7)]);
        let elems = into_tuple(t, 2).unwrap();
        assert_eq!(elems[1], Term::SmallInteger(7));
    }

    #[test]
    fn into_tuple_arity_mismatch_reports_the_actual_arity() {
        let t = Term::Tuple(vec![Term::SmallInteger(1)]);
        assert_eq!(into_tuple(t, 2), Err(TermDescription::Tuple(1)));
    }

    #[test]
    fn into_list_accepts_nil_and_proper_lists() {
        assert_eq!(into_list(Term::Nil).unwrap(), vec![]);
        let t = Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(
            into_list(t).unwrap(),
            vec![Term::SmallInteger(1), Term::SmallInteger(2)]
        );
    }

    #[test]
    fn into_list_rejects_an_improper_list() {
        // Same shape rule as expect_list_ref: an improper tail is
        // malformed data, not a list whose prefix we decode anyway.
        let t = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::SmallInteger(2)),
        };
        assert_eq!(into_list(t), Err(TermDescription::List { length: 1 }));
    }

    #[test]
    fn into_map_moves_the_pairs() {
        let t = Term::Map(vec![(Term::Atom(Atom::known("k")), Term::SmallInteger(1))]);
        let pairs = into_map(t).unwrap();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].1, Term::SmallInteger(1));
    }

    #[test]
    fn into_map_wrong_shape_is_err() {
        assert_eq!(
            into_map(Term::Nil),
            Err(TermDescription::List { length: 0 })
        );
    }

    #[test]
    fn into_string_reuses_the_binary_buffer() {
        let bytes = b"hello world, this is a reasonably long string".to_vec();
        let ptr = bytes.as_ptr();
        let s = into_string(Term::Binary(bytes)).unwrap();
        assert_eq!(s.as_ptr(), ptr);
    }

    #[test]
    fn into_string_invalid_utf8_reports_the_real_byte_count() {
        // The husk left behind after mem::take is empty; the diagnostic
        // must report the original length, not zero.
        let t = Term::Binary(vec![0xFF, 0xFE, 0xFD]);
        assert_eq!(into_string(t), Err(TermDescription::Binary { bytes: 3 }));
    }

    #[test]
    fn into_string_matches_decode_string_on_charlists() {
        let t = Term::List {
            elements: vec![Term::SmallInteger(104), Term::SmallInteger(105)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(into_string(t.clone()).unwrap(), decode_string(&t).unwrap());
        assert_eq!(into_string(Term::Nil).unwrap(), String::new());
    }

    #[test]
    fn into_string_wrong_outer_type_is_err() {
        assert_eq!(
            into_string(Term::SmallInteger(42)),
            Err(TermDescription::Integer(42))
        );
    }
}

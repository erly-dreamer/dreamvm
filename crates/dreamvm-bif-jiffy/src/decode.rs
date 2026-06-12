//! `jiffy:decode/1` -- JSON binary to Erlang term.
//!
//! Converts a `Binary` containing UTF-8 JSON into an Erlang `Term`, using
//! `serde_json::Value` as the intermediate representation.
//!
//! ## Mapping
//!
//! | JSON value     | Erlang term                              |
//! |----------------|------------------------------------------|
//! | `null`         | atom `null`                              |
//! | `true`         | atom `true`                              |
//! | `false`        | atom `false`                             |
//! | integer number | `Int(i64)`, or `BigInt` if out of i64 range |
//! | float number   | `Float(f64)`                             |
//! | string         | `Binary` (UTF-8 bytes)                   |
//! | array          | proper list                              |
//! | object         | `Repr::Map` (keys as `Binary`)           |
//!
//! ## Key asymmetry
//!
//! JSON object keys are always strings. They decode to `Binary` (UTF-8 bytes),
//! not `Atom`. This means atom-keyed maps round-trip as binary-keyed maps when
//! passed through jiffy, matching jiffy's default behaviour (without
//! `return_maps` / `atom_keys` options, which are v0.3 deferred).

use std::str::FromStr;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use num_bigint::BigInt as NumBigInt;

use crate::jiffy_error;

/// Reduction cost for `jiffy:decode/1`.
///
/// JSON decoding parses the input bytes and constructs a term tree. A flat
/// cost of 10 is a conservative starting value; a `len(arg0)`-proportional
/// cost DSL expression may be warranted for large inputs.
pub const DECODE_COST: u32 = 10;

// ---------------------------------------------------------------------------
// Public decode entry point
// ---------------------------------------------------------------------------

/// Decode a JSON binary to an Erlang term.
///
/// Called by the `#[bif]`-generated wrapper in `lib.rs`.
///
/// Returns a structured jiffy error for:
/// - Non-binary input: `error:invalid_argument`.
/// - Input bytes that are not valid UTF-8: `error:{0, invalid_json}`.
/// - Malformed JSON: `error:{Position, invalid_json}`.
pub fn decode_term(term: Term) -> Result<Term, Exception> {
    let bytes = match term.into_repr() {
        Repr::Binary(b) => b,
        // jiffy's decode requires iodata; a non-binary argument fails the
        // NIF input check rather than producing a parse error.
        _ => return Err(jiffy_error::invalid_argument()),
    };

    // Non-UTF-8 input bytes never reach the JSON grammar; jiffy reports a
    // position-0 parse fault for a leading-byte problem.
    let json_str = std::str::from_utf8(&bytes).map_err(|_| jiffy_error::invalid_json_at_start())?;

    let value: serde_json::Value = serde_json::from_str(json_str).map_err(|e| {
        // serde_json's column is 1-based; jiffy reports a byte position. The
        // exact integer cannot match jiffy without its parser, but the
        // `{Position, invalid_json}` shape and reason atom are the contract a
        // try/catch pattern matches on.
        jiffy_error::invalid_json(e.column() as i64)
    })?;

    json_to_term(value)
}

// ---------------------------------------------------------------------------
// serde_json::Value -> Term
// ---------------------------------------------------------------------------

/// Convert a `serde_json::Value` into an Erlang `Term`.
fn json_to_term(value: serde_json::Value) -> Result<Term, Exception> {
    match value {
        serde_json::Value::Null => Ok(make_atom("null")),
        serde_json::Value::Bool(true) => Ok(make_atom("true")),
        serde_json::Value::Bool(false) => Ok(make_atom("false")),
        serde_json::Value::Number(n) => json_number_to_term(n),
        serde_json::Value::String(s) => {
            // JSON strings decode to Binary (UTF-8 bytes). This matches jiffy's
            // default behaviour (without the `return_maps` / `return_binary` options).
            Ok(Term(Repr::Binary(Box::new(s.into_bytes()))))
        }
        serde_json::Value::Array(items) => json_array_to_term(items),
        serde_json::Value::Object(obj) => json_object_to_term(obj),
    }
}

/// Make an atom `Term` from a string literal.
///
/// Uses `erly_symbols::Atom::from_utf8` for ASCII atoms. Panics on invalid
/// UTF-8 (unreachable for the static atom names used here).
fn make_atom(s: &str) -> Term {
    let a: erly_symbols::Atom = s.parse().expect("static atom names are valid");
    Term::atom(a)
}

/// Convert a `serde_json::Number` to an Erlang `Term`.
///
/// Strategy (mirrors jiffy's behaviour):
/// 1. If the number fits in `i64`, return `Term::Int`.
/// 2. If the number is fractional (contains `.` or `e`/`E` in the source),
///    return `Term::Float` via `f64` conversion. Fractional numbers are not
///    integers; BigInt is integer-only.
/// 3. If the number is an out-of-i64-range integer, parse its string
///    representation as a `BigInt` and return `Term::BigInt`.
/// 4. Raises `error:{0, invalid_json}` if none of the above applies (not
///    reachable for grammatically-valid JSON).
///
/// Post-mortem #C cross-ref: the previous implementation silently fell back
/// to `Float` for out-of-range integers, losing precision. This is corrected
/// here: out-of-range integers produce `BigInt`, not `Float`.
fn json_number_to_term(n: serde_json::Number) -> Result<Term, Exception> {
    if let Some(i) = n.as_i64() {
        return Ok(Term::from(i));
    }
    // Get the raw string representation from serde_json. If the number
    // contains a decimal point or exponent, it is fractional -> Float path.
    let s = n.to_string();
    if s.contains('.') || s.contains('e') || s.contains('E') {
        // Fractional number: use f64. BigInt is integer-only.
        if let Some(f) = n.as_f64() {
            return Ok(Term::from(f));
        }
        // serde_json accepted a fractional token it cannot realise as f64.
        // This is not reachable for grammatically-valid JSON, but if it
        // happens the token is effectively un-parseable.
        return Err(jiffy_error::invalid_json(0));
    }
    // No decimal point or exponent: it is an integer that doesn't fit in i64.
    // Parse as BigInt. serde_json preserves the exact decimal string.
    let big = NumBigInt::from_str(&s).map_err(|_| jiffy_error::invalid_json(0))?;
    Ok(Term::bigint(big))
}

/// Convert a JSON array to a proper Erlang list.
///
/// An empty array produces `Repr::Nil`. A non-empty array produces a chain of
/// `Repr::Cons` cells terminated by `Repr::Nil`.
fn json_array_to_term(items: Vec<serde_json::Value>) -> Result<Term, Exception> {
    let terms: Vec<Term> = items
        .into_iter()
        .map(json_to_term)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(terms.into_iter().rev().fold(Term(Repr::Nil), |tail, head| {
        Term(Repr::Cons(Box::new((head, tail))))
    }))
}

/// Convert a JSON object to a `Repr::Map`.
///
/// JSON object keys are always strings. They decode to `Binary` (UTF-8 bytes),
/// not `Atom` -- this is intentional and matches jiffy's default behaviour.
/// Atom-keyed maps round-trip as binary-keyed maps when passed through
/// `encode/decode` without options.
///
/// Pairs are sorted by key in BEAM term order to satisfy the `Repr::Map`
/// sorted-Vec invariant.
fn json_object_to_term(obj: serde_json::Map<String, serde_json::Value>) -> Result<Term, Exception> {
    let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        let key = Term(Repr::Binary(Box::new(k.into_bytes())));
        let val = json_to_term(v)?;
        pairs.push((key, val));
    }
    // serde_json preserves JSON object key order (insertion order); JSON
    // does not mandate any order, so we delegate sort + dedup to
    // `map_from_pairs` (which enforces BEAM term order + last-value-wins
    // for duplicates, matching `maps:from_list/1`).
    Ok(Term::map_from_pairs(pairs))
}

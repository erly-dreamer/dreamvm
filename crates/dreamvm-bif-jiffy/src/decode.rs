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
//! | integer number | `Int(i64)` (badarg if out of i64 range)  |
//! | float number   | `Float(f64)`                             |
//! | string         | `Binary` (UTF-8 bytes)                   |
//! | array          | proper list                              |
//! | object         | deferred (Repr::Map shape in flight)     |
//!
//! ## Deferred
//!
//! - JSON object decoding: deferred pending A2 worktree resolution of
//!   `Repr::Map`'s internal shape. See crate scope doc for details.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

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
/// Returns `Err(Exception::badarg)` for:
/// - Non-binary input.
/// - Input bytes that are not valid UTF-8.
/// - Malformed JSON.
/// - JSON numbers outside `i64` range (integer case).
/// - JSON objects (map decoding is deferred; see crate scope doc).
pub fn decode_term(term: Term) -> Result<Term, Exception> {
    let bytes = match term.0 {
        Repr::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let json_str = std::str::from_utf8(&bytes).map_err(|_| Exception::badarg_no_interner())?;

    let value: serde_json::Value =
        serde_json::from_str(json_str).map_err(|_| Exception::badarg_no_interner())?;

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
            Ok(Term(Repr::Binary(s.into_bytes())))
        }
        serde_json::Value::Array(items) => json_array_to_term(items),
        serde_json::Value::Object(_) => {
            // JSON object decoding requires Repr::Map. The parallel A2 worktree
            // may reshape Repr::Map; map decoding lands in a follow-up sub-chunk
            // once A2 merges to avoid rebase conflicts. Raise badarg for now.
            Err(Exception::badarg_no_interner())
        }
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
/// - If the number is representable as `i64`, returns `Term::Int`.
/// - Otherwise returns `Term::Float` (via `f64`).
/// - If neither conversion works, raises `badarg`.
fn json_number_to_term(n: serde_json::Number) -> Result<Term, Exception> {
    if let Some(i) = n.as_i64() {
        return Ok(Term::from(i));
    }
    if let Some(f) = n.as_f64() {
        return Ok(Term::from(f));
    }
    // serde_json numbers that cannot be represented as i64 or f64.
    Err(Exception::badarg_no_interner())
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

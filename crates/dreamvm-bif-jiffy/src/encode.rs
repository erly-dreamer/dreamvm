//! `jiffy:encode/1` -- Erlang term to JSON binary.
//!
//! Converts an Erlang `Term` into a `Binary` containing UTF-8 JSON, using
//! `serde_json::Value` as the intermediate representation.
//!
//! ## Mapping
//!
//! See the crate-level documentation for the full mapping table.
//!
//! ## Deferred
//!
//! - Map (`Repr::Map`) encoding: deferred pending A2 worktree resolution of
//!   `Repr::Map`'s internal shape. See crate scope doc for details.
//! - Proplist `[{K, V}, ...]` detection: deferred with map support.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Reduction cost for `jiffy:encode/1`.
///
/// JSON encoding involves iterating the term tree and calling `serde_json`.
/// A flat cost of 10 is a reasonable starting point; proplist-to-object
/// encoding (deferred) may warrant a `len()`-proportional cost DSL expression.
pub const ENCODE_COST: u32 = 10;

// ---------------------------------------------------------------------------
// Public encode entry point
// ---------------------------------------------------------------------------

/// Encode an Erlang term to a JSON binary.
///
/// Called by the `#[bif]`-generated wrapper in `lib.rs`. Converts the term to
/// a `serde_json::Value` and serialises to a `Binary` containing UTF-8 JSON.
///
/// Returns `Err(Exception::badarg)` for un-encodable terms (maps in v0.3,
/// improper lists, non-UTF-8 binaries).
pub fn encode_term(term: Term) -> Result<Term, Exception> {
    let value = term_to_json(term)?;
    // serde_json::to_string produces compact JSON. JSON is always UTF-8 by
    // spec, so converting the String to bytes is safe.
    let json_str = serde_json::to_string(&value).map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term(Repr::Binary(json_str.into_bytes())))
}

// ---------------------------------------------------------------------------
// Term -> serde_json::Value
// ---------------------------------------------------------------------------

/// Convert an Erlang `Term` to a `serde_json::Value`.
///
/// Improper lists (tail is not Nil or Cons) and non-UTF-8 binaries raise
/// `error:badarg`.
fn term_to_json(term: Term) -> Result<serde_json::Value, Exception> {
    match term.0 {
        Repr::Int(n) => Ok(serde_json::Value::Number(serde_json::Number::from(n))),
        Repr::Float(v) => {
            // serde_json::Number::from_f64 returns None for NaN / infinity,
            // neither of which is a valid JSON number.
            let num = serde_json::Number::from_f64(v).ok_or_else(Exception::badarg_no_interner)?;
            Ok(serde_json::Value::Number(num))
        }
        Repr::Atom(a) => atom_to_json(a.atom().as_str()),
        Repr::Binary(bytes) => {
            // Encode as a JSON string. The binary must be valid UTF-8.
            let s = std::str::from_utf8(&bytes).map_err(|_| Exception::badarg_no_interner())?;
            Ok(serde_json::Value::String(s.to_string()))
        }
        Repr::Nil => Ok(serde_json::Value::Array(vec![])),
        Repr::Cons(cell) => cons_to_json_array(*cell),
        Repr::Tuple(_) => {
            // Tuples: proplist encoding ({K, V} in a list) is deferred to
            // a follow-up sub-chunk alongside map support.
            Err(Exception::badarg_no_interner())
        }
        Repr::Map(_) => {
            // Repr::Map shape resolution is in flight at A2; jiffy map support
            // lands in a follow-up sub-chunk once A2 merges.
            Err(Exception::badarg_no_interner())
        }
        // Ref, Port, Pid, NonValue: no JSON representation.
        Repr::Ref(_) | Repr::Port(_) | Repr::Pid(_) | Repr::NonValue => {
            Err(Exception::badarg_no_interner())
        }
    }
}

/// Convert an atom name to a JSON `Value`.
///
/// Special atoms `true`, `false`, and `null` map to their JSON counterparts.
/// All other atoms encode as JSON strings (the atom name as UTF-8).
fn atom_to_json(name: &str) -> Result<serde_json::Value, Exception> {
    match name {
        "true" => Ok(serde_json::Value::Bool(true)),
        "false" => Ok(serde_json::Value::Bool(false)),
        "null" => Ok(serde_json::Value::Null),
        other => Ok(serde_json::Value::String(other.to_string())),
    }
}

/// Convert a Cons cell (and its tail chain) into a JSON array.
///
/// Iterates the proper-list spine. Raises `badarg` on an improper list
/// (any non-Cons, non-Nil tail).
fn cons_to_json_array(first_cell: (Term, Term)) -> Result<serde_json::Value, Exception> {
    let mut items = Vec::new();
    let mut head = first_cell.0;
    let mut tail = first_cell.1;

    items.push(term_to_json(head)?);

    loop {
        match tail.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                head = cell.0;
                tail = cell.1;
                items.push(term_to_json(head)?);
            }
            _ => {
                // Improper list: tail is not Nil or Cons.
                return Err(Exception::badarg_no_interner());
            }
        }
    }

    Ok(serde_json::Value::Array(items))
}

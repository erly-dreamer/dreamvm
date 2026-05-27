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
//! - Proplist `[{K, V}, ...]` detection: deferred to a follow-up sub-chunk.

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
/// Returns `Err(Exception::badarg)` for un-encodable terms (maps with non-string
/// keys, improper lists, non-UTF-8 binaries).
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
            // a follow-up sub-chunk.
            Err(Exception::badarg_no_interner())
        }
        Repr::Map(pairs) => map_to_json(pairs),
        // BigInt: raise badarg. JSON has no native arbitrary-precision integer
        // type; encoding a BigInt as a JSON number would silently lose precision
        // on most JSON parsers. jiffy's upstream behaviour for bignums is to
        // raise badarg unless `force_utf8` is set, which encodes as a string.
        // DREAM's safe default is badarg; string-encoding support lands with the
        // jiffy options surface in a future chunk.
        Repr::BigInt(_) => Err(Exception::badarg_no_interner()),
        // Fun: not JSON-serialisable. jiffy's upstream raises badarg for fun
        // terms (no JSON representation exists for a closure).
        Repr::Fun(_) => Err(Exception::badarg_no_interner()),
        // Ref, Port, Pid, Resource, NonValue: no JSON representation.
        Repr::Ref(_) | Repr::Port(_) | Repr::Resource(_) | Repr::Pid(_) | Repr::NonValue => {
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

/// Convert a `Repr::Map` to a JSON object.
///
/// Keys must be string-like: `Binary` (UTF-8) or `Atom`. Numeric, list, tuple,
/// or other key types are not valid JSON object keys and raise `badarg`. Values
/// are encoded recursively.
fn map_to_json(pairs: Vec<(Term, Term)>) -> Result<serde_json::Value, Exception> {
    let mut obj = serde_json::Map::new();
    for (k, v) in pairs {
        let key_str = match k.0 {
            Repr::Binary(bytes) => std::str::from_utf8(&bytes)
                .map_err(|_| Exception::badarg_no_interner())?
                .to_string(),
            Repr::Atom(a) => a.atom().as_str().to_string(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        let val_json = term_to_json(v)?;
        obj.insert(key_str, val_json);
    }
    Ok(serde_json::Value::Object(obj))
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

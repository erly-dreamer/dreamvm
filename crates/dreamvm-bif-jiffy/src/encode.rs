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
use dreamvm_term::{ReprOwned, Term};

use crate::jiffy_error;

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
/// Returns a structured jiffy error for un-encodable terms: maps with
/// non-string keys (`{invalid_object_member_key, Key}`), non-UTF-8 binaries
/// (`{invalid_string, Bin}`), and any other un-encodable shape
/// (`{invalid_ejson, Term}`). See `crate::jiffy_error`.
pub fn encode_term(term: Term) -> Result<Term, Exception> {
    let value = term_to_json(term.clone())?;
    // serde_json::to_string produces compact JSON. JSON is always UTF-8 by
    // spec, so converting the String to bytes is safe. Serialising a Value we
    // built ourselves cannot fail except under allocation faults; jiffy treats
    // an encoder fault as `{invalid_ejson, Term}`.
    let json_str = serde_json::to_string(&value).map_err(|_| jiffy_error::invalid_ejson(term))?;
    Ok(Term::binary(json_str.into_bytes()))
}

// ---------------------------------------------------------------------------
// Term -> serde_json::Value
// ---------------------------------------------------------------------------

/// Convert an Erlang `Term` to a `serde_json::Value`.
///
/// Improper lists (tail is not Nil or Cons) raise `error:{invalid_ejson, Tail}`
/// and non-UTF-8 binaries raise `error:{invalid_string, Bin}`.
fn term_to_json(term: Term) -> Result<serde_json::Value, Exception> {
    match term.into_repr_owned() {
        ReprOwned::Int(n) => Ok(serde_json::Value::Number(serde_json::Number::from(n))),
        ReprOwned::Float(v) => {
            // serde_json::Number::from_f64 returns None for NaN / infinity,
            // neither of which is a valid JSON number. jiffy emits non-standard
            // tokens (NaN, Infinity) here; DREAM rejects them as un-encodable
            // EJSON (the safer of the two non-standard answers).
            match serde_json::Number::from_f64(v) {
                Some(num) => Ok(serde_json::Value::Number(num)),
                None => Err(jiffy_error::invalid_ejson(Term::float(v))),
            }
        }
        ReprOwned::Atom(a) => atom_to_json(a.atom().as_str()),
        ReprOwned::Binary(bytes) => {
            // Encode as a JSON string. The binary must be valid UTF-8.
            match std::str::from_utf8(&bytes) {
                Ok(s) => Ok(serde_json::Value::String(s.to_string())),
                Err(_) => Err(jiffy_error::invalid_string(bytes)),
            }
        }
        ReprOwned::Nil => Ok(serde_json::Value::Array(vec![])),
        ReprOwned::Cons(cell_h, cell_t) => cons_to_json_array((cell_h, cell_t)),
        // Tuples: proplist encoding ({K, V} in a list) is deferred to a
        // follow-up sub-chunk; until then a tuple has no JSON representation.
        ReprOwned::Tuple(items) => Err(jiffy_error::invalid_ejson(Term::tuple(items))),
        ReprOwned::Map(sm) => map_to_json(sm.into_vec()),
        ReprOwned::HamtMap(hamt) => {
            // Encode large map; sort for deterministic JSON output.
            let mut pairs: Vec<(Term, Term)> = hamt.into_iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            map_to_json(pairs)
        }
        // BigInt: no JSON representation. JSON has no native arbitrary-precision
        // integer type; encoding a BigInt as a JSON number would silently lose
        // precision on most JSON parsers. String-encoding (jiffy's `force_utf8`)
        // lands with the option surface in a future chunk.
        ReprOwned::BigInt(n) => Err(jiffy_error::invalid_ejson(Term::bigint(n))),
        // Fun: not JSON-serialisable (no representation for a closure).
        ReprOwned::Fun(f) => Err(jiffy_error::invalid_ejson(Term::fun(f))),
        // Ref, Port, Pid, Resource, NonValue, MatchContext: no JSON representation.
        // A sub-byte bitstring is likewise invalid EJSON (only whole-byte,
        // UTF-8 binaries encode as JSON strings; OTP jiffy rejects a bitstring).
        // The canonical-repr invariant means no sub-byte BitBinary can exist as
        // of bit-binary chunk 1, so this is currently unreachable; the arm is
        // forward-correct for when chunks 2-3 construct sub-byte values.
        other @ (ReprOwned::Ref(_)
        | ReprOwned::Port(_)
        | ReprOwned::Resource(_)
        | ReprOwned::Pid(_)
        | ReprOwned::BitBinary(_)
        | ReprOwned::NonValue
        | ReprOwned::MatchContext(_)) => {
            Err(jiffy_error::invalid_ejson(Term::from_repr_owned(other)))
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
/// or other key types are not valid JSON object keys and raise
/// `error:{invalid_object_member_key, Key}`. Values are encoded recursively.
fn map_to_json(pairs: Vec<(Term, Term)>) -> Result<serde_json::Value, Exception> {
    let mut obj = serde_json::Map::new();
    for (k, v) in pairs {
        let key_str = match k.into_repr_owned() {
            ReprOwned::Binary(bytes) => match std::str::from_utf8(&bytes) {
                Ok(s) => s.to_string(),
                Err(_) => return Err(jiffy_error::invalid_string(bytes)),
            },
            ReprOwned::Atom(a) => a.atom().as_str().to_string(),
            other => {
                return Err(jiffy_error::invalid_object_member_key(
                    Term::from_repr_owned(other),
                ));
            }
        };
        let val_json = term_to_json(v)?;
        obj.insert(key_str, val_json);
    }
    Ok(serde_json::Value::Object(obj))
}

/// Convert a Cons cell (and its tail chain) into a JSON array.
///
/// Iterates the proper-list spine. Raises `error:{invalid_ejson, Tail}` on an
/// improper list (any non-Cons, non-Nil tail).
fn cons_to_json_array(first_cell: (Term, Term)) -> Result<serde_json::Value, Exception> {
    let mut items = Vec::new();
    let mut head = first_cell.0;
    let mut tail = first_cell.1;

    items.push(term_to_json(head)?);

    loop {
        match tail.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                head = cell_h;
                tail = cell_t;
                items.push(term_to_json(head)?);
            }
            other => {
                // Improper list: tail is not Nil or Cons. The offending tail
                // has no JSON representation.
                return Err(jiffy_error::invalid_ejson(Term::from_repr_owned(other)));
            }
        }
    }

    Ok(serde_json::Value::Array(items))
}

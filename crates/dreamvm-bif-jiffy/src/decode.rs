//! `jiffy:decode/1,2` -- JSON iodata to Erlang term.
//!
//! Parses JSON into an order- and duplicate-preserving AST ([`JVal`]) and then
//! projects it to an Erlang `Term` under the active [`DecodeOptions`].
//!
//! ## Why a bespoke AST instead of `serde_json::Value`
//!
//! `serde_json::Value` stores objects in a `Map` that sorts keys and collapses
//! duplicates. jiffy's default EJSON output (`{[{K, V}]}`) preserves *document
//! order* and *keeps duplicate keys*:
//!
//! ```text
//! jiffy:decode(<<"{\"a\":1,\"a\":2}">>) => {[{<<"a">>,1},{<<"a">>,2}]}
//! ```
//!
//! To match that byte-for-byte, [`JVal::Obj`] holds a `Vec<(String, JVal)>`.
//!
//! ## Mapping (JSON -> Erlang, verified against jiffy 2.0.1)
//!
//! | JSON value     | Erlang term (default)                    |
//! |----------------|------------------------------------------|
//! | `null`         | atom `null` (or `null_term` / `use_nil`) |
//! | `true`/`false` | atom `true` / `false`                    |
//! | integer        | `Int`, or `BigInt` if out of i64 range   |
//! | float          | `Float`; `{range, Bin}` if it overflows  |
//! | string         | `Binary` (raw UTF-8 bytes)               |
//! | array          | proper list                              |
//! | object         | EJSON `{[{K, V}]}`, or `#{}` w/ `return_maps` |

use std::fmt;
use std::str::FromStr;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use num_bigint::BigInt as NumBigInt;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::jiffy_error;
use crate::options::DecodeOptions;

/// Reduction cost for `jiffy:decode/1,2`.
pub const DECODE_COST: u32 = 10;

/// serde_json's internal marker key for an arbitrary-precision number under
/// `deserialize_any`. When the `arbitrary_precision` feature is on, a JSON
/// number is surfaced to a generic visitor as a single-entry map keyed by this
/// token whose value is the raw numeric text. We detect it in [`visit_map`] and
/// treat it as a number. (A real JSON object using this exact key -- absurdly
/// unlikely -- would be misread; jiffy has no such guard either.)
///
/// [`visit_map`]: JValVisitor::visit_map
const SERDE_NUMBER_TOKEN: &str = "$serde_json::private::Number";

// ---------------------------------------------------------------------------
// Order/duplicate-preserving JSON AST
// ---------------------------------------------------------------------------

/// A JSON value that preserves object key order and duplicates, and captures
/// numbers as their exact source text (so a bignum keeps full precision).
enum JVal {
    Null,
    Bool(bool),
    /// The exact numeric source token (e.g. `"42"`, `"1.5"`, `"1e400"`,
    /// `"123456789012345678901234567890"`).
    Num(String),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl<'de> Deserialize<'de> for JVal {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(JValVisitor)
    }
}

struct JValVisitor;

impl<'de> Visitor<'de> for JValVisitor {
    type Value = JVal;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_unit<E>(self) -> Result<JVal, E> {
        Ok(JVal::Null)
    }

    fn visit_bool<E>(self, v: bool) -> Result<JVal, E> {
        Ok(JVal::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<JVal, E> {
        Ok(JVal::Num(v.to_string()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<JVal, E> {
        Ok(JVal::Num(v.to_string()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<JVal, E> {
        Ok(JVal::Num(v.to_string()))
    }

    fn visit_str<E>(self, v: &str) -> Result<JVal, E> {
        Ok(JVal::Str(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<JVal, E> {
        Ok(JVal::Str(v))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<JVal, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(JVal::Arr(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<JVal, A::Error>
    where
        A: MapAccess<'de>,
    {
        // First key decides whether this is a real object or the
        // arbitrary-precision number token (see `SERDE_NUMBER_TOKEN`).
        let first_key: Option<String> = map.next_key()?;
        match first_key {
            None => Ok(JVal::Obj(Vec::new())),
            Some(k) if k == SERDE_NUMBER_TOKEN => {
                let num: String = map.next_value()?;
                Ok(JVal::Num(num))
            }
            Some(k) => {
                let mut pairs = Vec::new();
                let v: JVal = map.next_value()?;
                pairs.push((k, v));
                while let Some((k2, v2)) = map.next_entry::<String, JVal>()? {
                    pairs.push((k2, v2));
                }
                Ok(JVal::Obj(pairs))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public decode entry points
// ---------------------------------------------------------------------------

/// Decode with default options (`jiffy:decode/1`). Objects become EJSON tuples.
pub fn decode_default(term: Term) -> Result<Term, Exception> {
    decode_with(term, &DecodeOptions::default())
}

/// Decode under the given options (`jiffy:decode/2`).
pub fn decode_with(term: Term, opts: &DecodeOptions) -> Result<Term, Exception> {
    let bytes = decode_input_bytes(term)?;

    // Parse exactly one JSON value; keep the byte offset so trailing bytes can
    // be handled per `return_trailer`.
    let mut stream = serde_json::Deserializer::from_slice(&bytes).into_iter::<JVal>();
    let jval = match stream.next() {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Err(map_parse_error(&bytes, &e)),
        // Empty or whitespace-only input yields no value: the locator recovers
        // jiffy's exact `truncated_json` position (1 for empty, past the
        // whitespace otherwise).
        None => return Err(map_parse_error_no_serde(&bytes)),
    };
    let consumed = stream.byte_offset();

    let value = jval_to_term(jval, opts)?;

    // Anything after the first term, minus leading JSON whitespace, is a
    // trailer.
    let rest = &bytes[consumed..];
    let ws = rest
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        .count();
    let trailer = &rest[ws..];

    if trailer.is_empty() {
        Ok(value)
    } else if opts.return_trailer {
        Ok(Term::tuple(vec![
            atom("has_trailer"),
            value,
            Term::binary(trailer.to_vec()),
        ]))
    } else {
        // 1-based byte offset of the first trailing non-whitespace byte.
        Err(jiffy_error::invalid_trailing_data(
            (consumed + ws + 1) as i64,
        ))
    }
}

// ---------------------------------------------------------------------------
// Input normalisation (iodata -> bytes)
// ---------------------------------------------------------------------------

/// Normalise a `decode` argument to bytes. jiffy accepts `iolist() | binary()`
/// (the wrapper runs `iolist_to_binary/1`); a bare integer / atom / tuple has
/// no matching clause and raises `function_clause`.
fn decode_input_bytes(term: Term) -> Result<Vec<u8>, Exception> {
    match term.view() {
        ReprView::Binary(_) | ReprView::Cons(_, _) | ReprView::Nil => {
            let mut out = Vec::new();
            crate::iodata::flatten(&term, &mut out).map_err(|()| jiffy_error::function_clause())?;
            Ok(out)
        }
        _ => Err(jiffy_error::function_clause()),
    }
}

// ---------------------------------------------------------------------------
// JVal -> Term
// ---------------------------------------------------------------------------

fn jval_to_term(jval: JVal, opts: &DecodeOptions) -> Result<Term, Exception> {
    match jval {
        JVal::Null => Ok(opts.null_term.clone()),
        JVal::Bool(true) => Ok(atom("true")),
        JVal::Bool(false) => Ok(atom("false")),
        JVal::Num(s) => number_token_to_term(&s),
        JVal::Str(s) => Ok(Term::binary(s.into_bytes())),
        JVal::Arr(items) => {
            let terms = items
                .into_iter()
                .map(|v| jval_to_term(v, opts))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(terms
                .into_iter()
                .rev()
                .fold(Term::nil(), |tail, head| Term::cons(head, tail)))
        }
        JVal::Obj(pairs) => {
            let mut kvs: Vec<(Term, Term)> = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                kvs.push((Term::binary(k.into_bytes()), jval_to_term(v, opts)?));
            }
            if opts.return_maps {
                // `map_from_pairs` sorts by term order and keeps the last value
                // for a duplicate key -- matching jiffy's `return_maps` result.
                Ok(Term::map_from_pairs(kvs))
            } else {
                let pairs = if opts.dedupe_keys {
                    dedupe_last_wins(kvs)
                } else {
                    kvs
                };
                // EJSON object: {[{K, V}, ...]} -- a 1-tuple wrapping the
                // proplist, preserving document order.
                let list = pairs.into_iter().rev().fold(Term::nil(), |tail, (k, v)| {
                    Term::cons(Term::tuple(vec![k, v]), tail)
                });
                Ok(Term::tuple(vec![list]))
            }
        }
    }
}

/// Collapse duplicate keys, keeping each key at its *last* position with its
/// *last* value -- e.g. `[{a,1},{b,3},{a,2}]` -> `[{b,3},{a,2}]` (verified
/// against jiffy 2.0.1 `dedupe_keys`).
fn dedupe_last_wins(kvs: Vec<(Term, Term)>) -> Vec<(Term, Term)> {
    let mut seen_keys: Vec<Term> = Vec::new();
    let mut result: Vec<(Term, Term)> = Vec::new();
    for (k, v) in kvs.into_iter().rev() {
        if !seen_keys.contains(&k) {
            seen_keys.push(k.clone());
            result.push((k, v));
        }
    }
    result.reverse();
    result
}

/// Convert a numeric source token to a `Term`.
///
/// - Fits in `i64` -> `Int` (`Term::from` re-boxes to `BigInt` above the
///   immediate range, matching OTP's small-int limit).
/// - Fractional / exponent token -> `Float`; if it overflows to a non-finite
///   float (e.g. `1e400`), raise `{range, Bin}` like jiffy's `bigdbl` path.
/// - Otherwise an out-of-range integer -> exact `BigInt`.
fn number_token_to_term(s: &str) -> Result<Term, Exception> {
    if let Ok(i) = s.parse::<i64>() {
        return Ok(Term::from(i));
    }
    if s.contains('.') || s.contains('e') || s.contains('E') {
        return match s.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Term::from(f)),
            _ => Err(jiffy_error::range(s.as_bytes().to_vec())),
        };
    }
    match NumBigInt::from_str(s) {
        Ok(b) => Ok(Term::bigint(b)),
        Err(_) => Err(jiffy_error::invalid_json(0)),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    let a: erly_symbols::Atom = name.parse().expect("static atom name is valid");
    Term::atom(a)
}

/// Map a serde_json parse failure to jiffy's exact `{Pos, Atom}` reason.
///
/// serde_json's error does not carry jiffy's `invalid_literal` /
/// `invalid_string` / `invalid_number` distinction, and its column does not
/// line up with jiffy's byte offset, so [`crate::decode_scan::classify`]
/// re-walks the raw bytes with jiffy's own decoder state machine to recover the
/// byte-for-byte fault. On the rare input serde rejects but jiffy would accept
/// (the locator finds no fault), fall back to serde's column-derived shape.
fn map_parse_error(bytes: &[u8], e: &serde_json::Error) -> Exception {
    crate::decode_scan::classify(bytes).unwrap_or_else(|| {
        let pos = e.column().max(1) as i64;
        if e.is_eof() {
            jiffy_error::truncated_json(pos)
        } else {
            jiffy_error::invalid_json(pos)
        }
    })
}

/// Map an empty / whitespace-only decode input (serde yields no value at all)
/// to jiffy's `truncated_json` position via the locator, falling back to
/// position 1 if the locator somehow finds nothing.
fn map_parse_error_no_serde(bytes: &[u8]) -> Exception {
    crate::decode_scan::classify(bytes).unwrap_or_else(|| jiffy_error::truncated_json(1))
}

//! `jiffy:decode/1,2` -- JSON iodata to Erlang term.
//!
//! ## Fast path: parse straight to `Term`
//!
//! For the default option set (`jiffy:decode/1` and any `decode/2` that does not
//! change the value shape) the decoder builds DREAM `Term`s directly from the
//! serde parse events -- no intermediate AST, no per-number `String`, no second
//! walk. This is the [`DefaultTerm`] `Deserialize` driven through a
//! `StreamDeserializer` (whose `byte_offset` still gives us the trailer split).
//!
//! ## Slow path: the order/duplicate-preserving AST
//!
//! The option-bearing shapes (`return_maps`, `dedupe_keys`, `use_nil` /
//! `{null_term, T}`) and every *error* fall back to the bespoke [`JVal`] AST and
//! [`jval_to_term`]. `JVal::Obj` holds a `Vec<(String, JVal)>` so jiffy's default
//! EJSON output preserves document order and duplicate keys:
//!
//! ```text
//! jiffy:decode(<<"{\"a\":1,\"a\":2}">>) => {[{<<"a">>,1},{<<"a">>,2}]}
//! ```
//!
//! The fast path never *diverges* from the AST path: [`DefaultTerm`] fails (and
//! defers to the AST) on exactly the inputs the AST would reject (a serde parse
//! error, or a number `number_token_to_term` refuses such as `1e400`), so the
//! error taxonomy stays byte-for-byte identical.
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

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use num_bigint::BigInt as NumBigInt;
use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};

use crate::jiffy_error;
use crate::options::DecodeOptions;

/// Reduction cost for `jiffy:decode/1,2`.
pub const DECODE_COST: u32 = 10;

/// serde_json's internal marker key for an arbitrary-precision number under
/// `deserialize_any`. When the `arbitrary_precision` feature is on, a JSON
/// number is surfaced to a generic visitor as a single-entry map keyed by this
/// token whose value is the raw numeric text. We detect it in the object
/// visitors and treat it as a number. (A real JSON object using this exact key
/// -- absurdly unlikely -- would be misread; jiffy has no such guard either.)
const SERDE_NUMBER_TOKEN: &str = "$serde_json::private::Number";

// ---------------------------------------------------------------------------
// Fast path: parse straight to Term (default options)
// ---------------------------------------------------------------------------

/// A `Deserialize` newtype that builds a DREAM `Term` directly from serde parse
/// events under the *default* jiffy decode semantics (null -> atom `null`,
/// objects -> EJSON `{[{K, V}]}` preserving order and duplicates).
struct DefaultTerm(Term);

impl<'de> Deserialize<'de> for DefaultTerm {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer
            .deserialize_any(DefaultTermVisitor)
            .map(DefaultTerm)
    }
}

struct DefaultTermVisitor;

impl<'de> Visitor<'de> for DefaultTermVisitor {
    type Value = Term;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_unit<E>(self) -> Result<Term, E> {
        Ok(atom("null"))
    }

    fn visit_bool<E>(self, v: bool) -> Result<Term, E> {
        Ok(atom(if v { "true" } else { "false" }))
    }

    // Under `arbitrary_precision` serde_json routes every JSON number through
    // `visit_map` (the number token), so these three are defensive fallbacks
    // that match `number_token_to_term`'s integer semantics.
    fn visit_i64<E>(self, v: i64) -> Result<Term, E> {
        Ok(Term::from(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Term, E> {
        Ok(if v <= i64::MAX as u64 {
            Term::from(v as i64)
        } else {
            Term::bigint(NumBigInt::from(v))
        })
    }

    fn visit_f64<E>(self, v: f64) -> Result<Term, E> {
        Ok(Term::from(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Term, E> {
        Ok(Term::binary(v.as_bytes().to_vec()))
    }

    fn visit_string<E>(self, v: String) -> Result<Term, E> {
        Ok(Term::binary(v.into_bytes()))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Term, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items: Vec<Term> = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(DefaultTerm(t)) = seq.next_element()? {
            items.push(t);
        }
        Ok(items
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail)))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Term, A::Error>
    where
        A: MapAccess<'de>,
    {
        // First key decides whether this is a real object or the
        // arbitrary-precision number token (see `SERDE_NUMBER_TOKEN`).
        let first_key: Option<Cow<'de, str>> = map.next_key()?;
        match first_key {
            None => Ok(Term::tuple1(Term::nil())), // {} -> {[]}
            Some(k) if k == SERDE_NUMBER_TOKEN => {
                let num: Cow<'de, str> = map.next_value()?;
                // A number the term model refuses (e.g. `1e400` -> {range, _})
                // aborts the fast parse; the caller re-derives the exact jiffy
                // error via the AST path.
                number_token_to_term(&num)
                    .map_err(|_| A::Error::custom("jiffy: number out of range"))
            }
            Some(k) => {
                let mut members: Vec<Term> = Vec::new();
                let DefaultTerm(v) = map.next_value()?;
                // `tuple2` builds the `{K, V}` member inline (no transient Vec).
                members.push(Term::tuple2(key_to_binary(&k), v));
                while let Some((k2, DefaultTerm(v2))) =
                    map.next_entry::<Cow<'de, str>, DefaultTerm>()?
                {
                    members.push(Term::tuple2(key_to_binary(&k2), v2));
                }
                // EJSON object: {[{K, V}, ...]} preserving document order.
                let list = members
                    .into_iter()
                    .rev()
                    .fold(Term::nil(), |tail, tup| Term::cons(tup, tail));
                Ok(Term::tuple1(list))
            }
        }
    }
}

fn key_to_binary(k: &str) -> Term {
    Term::binary(k.as_bytes().to_vec())
}

/// Parse a single JSON value straight to a `Term` under default semantics,
/// returning the value and the byte offset consumed. Returns `None` on any
/// failure (a serde parse error, an out-of-range number, or empty input) so the
/// caller can re-derive the exact jiffy error through the AST path.
fn parse_default(bytes: &[u8]) -> Option<(Term, usize)> {
    let mut stream = serde_json::Deserializer::from_slice(bytes).into_iter::<DefaultTerm>();
    match stream.next() {
        Some(Ok(DefaultTerm(v))) => Some((v, stream.byte_offset())),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Slow path: order/duplicate-preserving JSON AST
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
    let bytes = decode_input_bytes(&term)?;

    // Fast path: the default value shape parses straight to `Term`. On any
    // failure fall through to the AST path, which re-derives the byte-exact
    // jiffy error (or, for a number like `1e400`, the `{range, _}` reason).
    if is_value_default(opts)
        && let Some((value, consumed)) = parse_default(&bytes)
    {
        return finish_value(value, consumed, &bytes, opts);
    }

    // Slow / fallback path: parse exactly one JSON value into the AST, keeping
    // the byte offset so trailing bytes can be handled per `return_trailer`.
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
    finish_value(value, consumed, &bytes, opts)
}

/// Apply jiffy's trailer bookkeeping to a decoded value: bare value when the
/// remainder is empty / whitespace, `{has_trailer, V, Rest}` under
/// `return_trailer`, else `{Pos, invalid_trailing_data}`.
fn finish_value(
    value: Term,
    consumed: usize,
    bytes: &[u8],
    opts: &DecodeOptions,
) -> Result<Term, Exception> {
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

/// True when the options do not change the decoded value's *shape* -- the
/// [`DefaultTerm`] fast path applies. `return_trailer` is orthogonal (handled by
/// [`finish_value`]); the yielding controls and `copy_strings` have no effect.
fn is_value_default(opts: &DecodeOptions) -> bool {
    !opts.return_maps
        && !opts.dedupe_keys
        && matches!(opts.null_term.view(), ReprView::Atom(a) if a.atom().as_str() == "null")
}

// ---------------------------------------------------------------------------
// Input normalisation (iodata -> bytes)
// ---------------------------------------------------------------------------

/// Normalise a `decode` argument to bytes. jiffy accepts `iolist() | binary()`
/// (the wrapper runs `iolist_to_binary/1`); a bare integer / atom / tuple has
/// no matching clause and raises `function_clause`.
///
/// A single whole binary is borrowed directly (no copy); only an iolist is
/// flattened into a fresh buffer.
fn decode_input_bytes(term: &Term) -> Result<Cow<'_, [u8]>, Exception> {
    match term.view() {
        ReprView::Binary(b) => Ok(Cow::Borrowed(b)),
        ReprView::Cons(_, _) | ReprView::Nil => {
            let mut out = Vec::new();
            crate::iodata::flatten(term, &mut out).map_err(|()| jiffy_error::function_clause())?;
            Ok(Cow::Owned(out))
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
                    Term::cons(Term::tuple2(k, v), tail)
                });
                Ok(Term::tuple1(list))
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

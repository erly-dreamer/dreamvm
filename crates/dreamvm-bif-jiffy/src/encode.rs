//! `jiffy:encode/1,2` -- Erlang term (EJSON) to JSON iodata.
//!
//! Walks the term directly and writes JSON bytes into a buffer, honouring the
//! active [`EncodeOptions`]. A bespoke writer (rather than routing through
//! `serde_json::Value`) is required to reproduce jiffy faithfully:
//!
//! - the EJSON object form `{[{K, V}, ...]}` (order-preserving, duplicate keys);
//! - lenient key stringification (integer / float keys -> `"123"` / `"1.5"`);
//! - lenient bignum encode (decimal digits) and improper-list truncation;
//! - the `{json, IoData}` pre-encoded splice;
//! - jiffy's exact `pretty` / `uescape` / `escape_forward_slashes` byte output.
//!
//! All option behaviours below are verified against the pinned jiffy 2.0.1 NIF.
//!
//! ## Residual: float formatting
//!
//! Floats are formatted via `serde_json` (ryu). jiffy uses its own ryu variant
//! and differs on some values (`1.0e10` vs `10000000000.0`, `-0.0` vs `0.0`).
//! Both are valid JSON for the same number; matching jiffy byte-for-byte would
//! require porting jiffy's float formatter and is out of scope here.

use std::io::Write as _;

use dreamvm_error::Exception;
use dreamvm_term::{ReprOwned, ReprView, Term};

use crate::jiffy_error;
use crate::options::EncodeOptions;

/// Reduction cost for `jiffy:encode/1,2`.
pub const ENCODE_COST: u32 = 10;

// ---------------------------------------------------------------------------
// Public encode entry points
// ---------------------------------------------------------------------------

/// Encode with default options (`jiffy:encode/1`).
pub fn encode_default(term: Term) -> Result<Term, Exception> {
    encode_with(term, &EncodeOptions::default())
}

/// Encode under the given options (`jiffy:encode/2`).
pub fn encode_with(term: Term, opts: &EncodeOptions) -> Result<Term, Exception> {
    let mut enc = Encoder {
        out: Vec::new(),
        opts,
    };
    enc.write_value(term, 0)?;
    Ok(Term::binary(enc.out))
}

// ---------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------

struct Encoder<'a> {
    out: Vec<u8>,
    opts: &'a EncodeOptions,
}

impl Encoder<'_> {
    /// Write any EJSON value at the given indent level (level is only used in
    /// `pretty` mode).
    fn write_value(&mut self, term: Term, indent: usize) -> Result<(), Exception> {
        match term.into_repr_owned() {
            ReprOwned::Int(n) => {
                write!(self.out, "{n}").expect("write to Vec never fails");
            }
            // Lenient bignum encode: emit the decimal digits (jiffy's
            // `integer_to_binary` path), not an `{invalid_ejson, _}` raise.
            ReprOwned::BigInt(b) => {
                write!(self.out, "{b}").expect("write to Vec never fails");
            }
            ReprOwned::Float(f) => self.write_float(f),
            ReprOwned::Atom(a) => self.write_atom(a.atom().as_str()),
            ReprOwned::Binary(bytes) => self.write_json_string(&bytes)?,
            ReprOwned::Nil => self.write_empty_array(indent),
            ReprOwned::Cons(head, tail) => self.write_array_from_cons(head, tail, indent)?,
            ReprOwned::Tuple(items) => self.write_tuple(items, indent)?,
            ReprOwned::Map(sm) => self.write_object(sm.into_vec(), indent)?,
            ReprOwned::HamtMap(hamt) => {
                let mut pairs: Vec<(Term, Term)> = hamt.into_iter().collect();
                pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                self.write_object(pairs, indent)?;
            }
            other @ (ReprOwned::Ref(_)
            | ReprOwned::Port(_)
            | ReprOwned::Resource(_)
            | ReprOwned::Pid(_)
            | ReprOwned::Fun(_)
            | ReprOwned::BitBinary(_)
            | ReprOwned::NativeRecord(_)
            | ReprOwned::NonValue
            | ReprOwned::MatchContext(_)) => {
                return Err(jiffy_error::invalid_ejson(Term::from_repr_owned(other)));
            }
        }
        Ok(())
    }

    /// Atoms: `true` / `false` / `null` are JSON literals; `nil` is `null` under
    /// `use_nil`; every other atom encodes as a JSON string of its name.
    fn write_atom(&mut self, name: &str) {
        match name {
            "true" => self.out.extend_from_slice(b"true"),
            "false" => self.out.extend_from_slice(b"false"),
            "null" => self.out.extend_from_slice(b"null"),
            "nil" if self.opts.use_nil => self.out.extend_from_slice(b"null"),
            other => self.write_escaped(other),
        }
    }

    fn write_float(&mut self, f: f64) {
        // Erlang floats are always finite, so `from_f64` never returns None.
        match serde_json::Number::from_f64(f) {
            Some(n) => write!(self.out, "{n}").expect("write to Vec never fails"),
            None => write!(self.out, "{f}").expect("write to Vec never fails"),
        }
    }

    // -- strings ------------------------------------------------------------

    /// Write a binary as a JSON string. Non-UTF-8 bytes raise
    /// `{invalid_string, Bin}` unless `force_utf8` is set, in which case they
    /// are repaired via lossy replacement (U+FFFD).
    fn write_json_string(&mut self, bytes: &[u8]) -> Result<(), Exception> {
        match std::str::from_utf8(bytes) {
            Ok(s) => self.write_escaped(s),
            Err(_) if self.opts.force_utf8 => {
                let fixed = String::from_utf8_lossy(bytes);
                self.write_escaped(&fixed);
            }
            Err(_) => return Err(jiffy_error::invalid_string(bytes.to_vec())),
        }
        Ok(())
    }

    /// Write a quoted, escaped JSON string from valid UTF-8.
    fn write_escaped(&mut self, s: &str) {
        self.out.push(b'"');
        for ch in s.chars() {
            match ch {
                '"' => self.out.extend_from_slice(b"\\\""),
                '\\' => self.out.extend_from_slice(b"\\\\"),
                '\n' => self.out.extend_from_slice(b"\\n"),
                '\t' => self.out.extend_from_slice(b"\\t"),
                '\r' => self.out.extend_from_slice(b"\\r"),
                '\u{08}' => self.out.extend_from_slice(b"\\b"),
                '\u{0C}' => self.out.extend_from_slice(b"\\f"),
                '/' if self.opts.escape_forward_slashes => self.out.extend_from_slice(b"\\/"),
                c if (c as u32) < 0x20 => self.write_u_escape(c),
                c if self.opts.uescape && (c as u32) > 0x7F => self.write_u_escape(c),
                c => {
                    let mut buf = [0u8; 4];
                    self.out
                        .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
        self.out.push(b'"');
    }

    /// Emit a `\uXXXX` escape (uppercase hex), using a surrogate pair for
    /// codepoints above the BMP -- matching jiffy's `uescape` output.
    fn write_u_escape(&mut self, c: char) {
        let cp = c as u32;
        if cp <= 0xFFFF {
            write!(self.out, "\\u{cp:04X}").expect("write to Vec never fails");
        } else {
            let v = cp - 0x1_0000;
            let hi = 0xD800 + (v >> 10);
            let lo = 0xDC00 + (v & 0x3FF);
            write!(self.out, "\\u{hi:04X}\\u{lo:04X}").expect("write to Vec never fails");
        }
    }

    // -- arrays -------------------------------------------------------------

    fn write_empty_array(&mut self, indent: usize) {
        if self.opts.pretty {
            self.out.push(b'[');
            self.out.push(b'\n');
            self.write_indent(indent + 1);
            self.out.push(b'\n');
            self.write_indent(indent);
            self.out.push(b']');
        } else {
            self.out.extend_from_slice(b"[]");
        }
    }

    /// Walk a cons spine into an array. An improper tail is silently truncated
    /// (jiffy: `encode([1, 2 | 3])` -> `[1,2]`).
    fn write_array_from_cons(
        &mut self,
        head: Term,
        tail: Term,
        indent: usize,
    ) -> Result<(), Exception> {
        let mut elems = vec![head];
        let mut cur = tail;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(h, t) => {
                    elems.push(h);
                    cur = t;
                }
                // Improper tail: drop it, matching jiffy's truncation.
                _ => break,
            }
        }
        self.write_array(elems, indent)
    }

    fn write_array(&mut self, elems: Vec<Term>, indent: usize) -> Result<(), Exception> {
        let last = elems.len().saturating_sub(1);
        self.out.push(b'[');
        if self.opts.pretty {
            self.out.push(b'\n');
        }
        for (i, e) in elems.into_iter().enumerate() {
            if self.opts.pretty {
                self.write_indent(indent + 1);
            }
            self.write_value(e, indent + 1)?;
            if i < last {
                self.out.push(b',');
            }
            if self.opts.pretty {
                self.out.push(b'\n');
            }
        }
        if self.opts.pretty {
            self.write_indent(indent);
        }
        self.out.push(b']');
        Ok(())
    }

    // -- tuples: {json, IoData} splice and EJSON objects --------------------

    fn write_tuple(&mut self, items: Vec<Term>, indent: usize) -> Result<(), Exception> {
        // {json, IoData}: splice the pre-encoded bytes verbatim.
        if items.len() == 2 && atom_name(&items[0]).as_deref() == Some("json") {
            let mut buf = Vec::new();
            return match crate::iodata::flatten(&items[1], &mut buf) {
                Ok(()) => {
                    self.out.extend_from_slice(&buf);
                    Ok(())
                }
                Err(()) => Err(jiffy_error::invalid_ejson(Term::tuple(items))),
            };
        }
        // {Proplist}: an EJSON object.
        if items.len() == 1 {
            let list = items.into_iter().next().expect("arity checked");
            return self.write_ejson_object(list, indent);
        }
        Err(jiffy_error::invalid_ejson(Term::tuple(items)))
    }

    /// Encode an EJSON object body: a proper list of `{Key, Val}` 2-tuples.
    fn write_ejson_object(&mut self, list: Term, indent: usize) -> Result<(), Exception> {
        let mut pairs: Vec<(Term, Term)> = Vec::new();
        let mut cur = list;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(head, tail) => {
                    match head.into_repr_owned() {
                        ReprOwned::Tuple(mut t) if t.len() == 2 => {
                            let v = t.pop().expect("arity 2");
                            let k = t.pop().expect("arity 2");
                            pairs.push((k, v));
                        }
                        ReprOwned::Tuple(t) => {
                            return Err(jiffy_error::invalid_object_member_arity(Term::tuple(t)));
                        }
                        other => {
                            return Err(jiffy_error::invalid_object_member(Term::from_repr_owned(
                                other,
                            )));
                        }
                    }
                    cur = tail;
                }
                // The object body was not a proper list (e.g. `{42}` or an
                // improper proplist tail): no JSON representation.
                other => {
                    return Err(jiffy_error::invalid_ejson(Term::from_repr_owned(other)));
                }
            }
        }
        self.write_object(pairs, indent)
    }

    // -- objects ------------------------------------------------------------

    fn write_object(&mut self, pairs: Vec<(Term, Term)>, indent: usize) -> Result<(), Exception> {
        if pairs.is_empty() {
            if self.opts.pretty {
                self.out.push(b'{');
                self.out.push(b'\n');
                self.write_indent(indent + 1);
                self.out.push(b'\n');
                self.write_indent(indent);
                self.out.push(b'}');
            } else {
                self.out.extend_from_slice(b"{}");
            }
            return Ok(());
        }

        let last = pairs.len() - 1;
        self.out.push(b'{');
        if self.opts.pretty {
            self.out.push(b'\n');
        }
        for (i, (k, v)) in pairs.into_iter().enumerate() {
            if self.opts.pretty {
                self.write_indent(indent + 1);
            }
            self.write_object_key(k)?;
            if self.opts.pretty {
                self.out.extend_from_slice(b" : ");
            } else {
                self.out.push(b':');
            }
            self.write_value(v, indent + 1)?;
            if i < last {
                self.out.push(b',');
            }
            if self.opts.pretty {
                self.out.push(b'\n');
            }
        }
        if self.opts.pretty {
            self.write_indent(indent);
        }
        self.out.push(b'}');
        Ok(())
    }

    /// Stringify an object key. Binaries and atoms are strings; integers and
    /// floats are stringified leniently (`123` -> `"123"`, `1.5` -> `"1.5"`).
    /// Any other key term raises `{invalid_object_member_key, Key}`.
    fn write_object_key(&mut self, key: Term) -> Result<(), Exception> {
        match key.into_repr_owned() {
            ReprOwned::Binary(bytes) => self.write_json_string(&bytes)?,
            ReprOwned::Atom(a) => self.write_escaped(a.atom().as_str()),
            ReprOwned::Int(n) => self.write_escaped(&n.to_string()),
            ReprOwned::BigInt(b) => self.write_escaped(&b.to_string()),
            ReprOwned::Float(f) => {
                let s = match serde_json::Number::from_f64(f) {
                    Some(n) => n.to_string(),
                    None => f.to_string(),
                };
                self.write_escaped(&s);
            }
            other => {
                return Err(jiffy_error::invalid_object_member_key(
                    Term::from_repr_owned(other),
                ));
            }
        }
        Ok(())
    }

    fn write_indent(&mut self, level: usize) {
        for _ in 0..level * 2 {
            self.out.push(b' ');
        }
    }
}

/// Read an atom's name without consuming the term.
fn atom_name(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    }
}

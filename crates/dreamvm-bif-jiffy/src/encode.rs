//! Encode EJSON terms to JSON iodata for `jiffy:encode/1,2`.
//!
//! Writes EJSON terms directly into a byte buffer under the active
//! [`EncodeOptions`]. A small explicit task stack keeps container traversal
//! resumable without first building a `serde_json::Value` tree. This is needed
//! both for scheduler fairness and for jiffy-compatible behavior:
//!
//! - the EJSON object form `{[{K, V}, ...]}` (order-preserving, duplicate keys);
//! - lenient key stringification (integer / float keys -> `"123"` / `"1.5"`);
//! - lenient bignum encode (decimal digits) and improper-list truncation;
//! - the `{json, IoData}` pre-encoded splice;
//! - jiffy's `pretty` / `uescape` / `escape_forward_slashes` byte output.
//!
//! All option behaviours below are verified against the pinned jiffy 2.0.1 NIF.
//!
//! ## Continuation ownership
//!
//! The continuation owns every term it needs after a yield and exposes those
//! terms to the collector as roots. Each resume writes at most one configured
//! byte slice, reports reductions for work already completed, and either yields
//! or returns the final binary or exception. Scalar strings and `{json, IoData}`
//! splices remain indivisible writes, matching jiffy's outer-loop accounting.
//!
//! ## Residual: float formatting
//!
//! Floats are formatted via `serde_json` (ryu). jiffy uses its own ryu variant
//! and differs on some values (`1.0e10` vs `10000000000.0`, `-0.0` vs `0.0`).
//! Both are valid JSON for the same number; matching jiffy byte-for-byte would
//! require porting jiffy's float formatter and remains a compatibility residual.

use std::io::Write as _;

use dreamvm_error::{
    Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep,
    extra_reductions::charge_extra_reductions,
};
use dreamvm_term::{ReprView, Term};

use crate::jiffy_error;
use crate::options::EncodeOptions;

/// Reduction cost for `jiffy:encode/1,2`.
pub const ENCODE_COST: u32 = 10;

// ---------------------------------------------------------------------------
// Public encode entry points
// ---------------------------------------------------------------------------

/// Encode with default options (`jiffy:encode/1`).
///
/// # Errors
///
/// Raises the jiffy error term for a value JSON cannot represent: a term that
/// is not a valid EJSON shape, a non-UTF-8 binary without `force_utf8`, or an
/// object key that is not a binary, atom, or number.
pub fn encode_default(term: Term) -> Result<Term, Exception> {
    encode_with(term, &EncodeOptions::default())
}

/// Encode under the given options (`jiffy:encode/2`).
///
/// # Errors
///
/// The same faults as [`encode_default`], under the supplied options: notably
/// `force_utf8` turns a non-UTF-8 binary from a fault into replacement-character
/// output.
pub fn encode_with(term: Term, opts: &EncodeOptions) -> Result<Term, Exception> {
    let mut continuation = EncodeContinuation::new(term, opts.clone());
    loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { .. } => {}
            YieldingBifStep::Complete { result, .. } => return result,
        }
    }
}

/// Start a scheduler-cooperative encode and run its first slice immediately.
/// Completed work is reported through the existing post-body accounting cell;
/// an unfinished encoder is handed to the interpreter as owned process state.
pub fn start(term: Term, opts: EncodeOptions) -> NativeOutcome {
    let mut continuation = Box::new(EncodeContinuation::new(term, opts));
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------

enum EncodeTask {
    Value {
        term: Term,
        indent: usize,
    },
    ArrayTail {
        tail: Term,
        indent: usize,
    },
    CloseArray {
        indent: usize,
    },
    EjsonObjectTail {
        list: Term,
        indent: usize,
        first: bool,
    },
    ObjectPairs {
        pairs: Vec<(Term, Term)>,
        next: usize,
        indent: usize,
    },
    CloseObject {
        indent: usize,
    },
}

impl EncodeTask {
    fn root_count(&self) -> usize {
        match self {
            Self::Value { .. } | Self::ArrayTail { .. } | Self::EjsonObjectTail { .. } => 1,
            Self::ObjectPairs { pairs, .. } => pairs.len() * 2,
            Self::CloseArray { .. } | Self::CloseObject { .. } => 0,
        }
    }

    fn roots_mut<'a>(&'a mut self, roots: &mut Vec<&'a mut Term>) {
        match self {
            Self::Value { term, .. } => roots.push(term),
            Self::ArrayTail { tail, .. } => roots.push(tail),
            Self::EjsonObjectTail { list, .. } => roots.push(list),
            Self::ObjectPairs { pairs, .. } => {
                for (key, value) in pairs {
                    roots.push(key);
                    roots.push(value);
                }
            }
            Self::CloseArray { .. } | Self::CloseObject { .. } => {}
        }
    }
}

struct EncodeContinuation {
    encoder: Encoder,
    tasks: Vec<EncodeTask>,
}

impl EncodeContinuation {
    fn new(term: Term, opts: EncodeOptions) -> Self {
        Self {
            encoder: Encoder {
                out: Vec::with_capacity(128),
                opts,
            },
            tasks: vec![EncodeTask::Value { term, indent: 0 }],
        }
    }

    fn reductions_for(&self, bytes: usize) -> u32 {
        let per_red = self.encoder.opts.bytes_per_red.max(1) as usize;
        bytes
            .div_ceil(per_red)
            .clamp(1, 4_000)
            .try_into()
            .expect("bounded to one scheduler slice")
    }

    fn run_task(&mut self, task: EncodeTask) -> Result<(), Exception> {
        match task {
            EncodeTask::Value { term, indent } => match term.view() {
                ReprView::Cons(head, tail) => {
                    let head = head.clone();
                    let tail = tail.clone();
                    self.encoder.out.push(b'[');
                    if self.encoder.opts.pretty {
                        self.encoder.out.push(b'\n');
                        self.encoder.write_indent(indent + 1);
                    }
                    self.tasks.push(EncodeTask::CloseArray { indent });
                    self.tasks.push(EncodeTask::ArrayTail { tail, indent });
                    self.tasks.push(EncodeTask::Value {
                        term: head,
                        indent: indent + 1,
                    });
                    Ok(())
                }
                ReprView::Tuple(items) if items.len() == 1 => {
                    let list = items[0].clone();
                    if matches!(list.view(), ReprView::Nil) {
                        self.encoder.write_empty_object(indent);
                    } else {
                        self.encoder.out.push(b'{');
                        self.tasks.push(EncodeTask::CloseObject { indent });
                        self.tasks.push(EncodeTask::EjsonObjectTail {
                            list,
                            indent,
                            first: true,
                        });
                    }
                    Ok(())
                }
                ReprView::Map(map) => {
                    let pairs = map.as_slice().to_vec();
                    self.start_object_pairs(pairs, indent)
                }
                ReprView::HamtMap(map) => {
                    let mut pairs: Vec<(Term, Term)> = map
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect();
                    pairs.sort_by(|(left, _), (right, _)| left.cmp(right));
                    self.start_object_pairs(pairs, indent)
                }
                // Scalar values, empty lists, and `{json, IoData}` use the
                // established byte writer. Container cases above never enter
                // its recursive branches.
                _ => self.encoder.write_value(&term, indent),
            },
            EncodeTask::ArrayTail { tail, indent } => match tail.view() {
                ReprView::Nil => Ok(()),
                ReprView::Cons(head, next) => {
                    let head = head.clone();
                    let next = next.clone();
                    self.encoder.out.push(b',');
                    if self.encoder.opts.pretty {
                        self.encoder.out.push(b'\n');
                        self.encoder.write_indent(indent + 1);
                    }
                    self.tasks
                        .push(EncodeTask::ArrayTail { tail: next, indent });
                    self.tasks.push(EncodeTask::Value {
                        term: head,
                        indent: indent + 1,
                    });
                    Ok(())
                }
                _ => Ok(()),
            },
            EncodeTask::CloseArray { indent } => {
                if self.encoder.opts.pretty {
                    self.encoder.out.push(b'\n');
                    self.encoder.write_indent(indent);
                }
                self.encoder.out.push(b']');
                Ok(())
            }
            EncodeTask::EjsonObjectTail {
                list,
                indent,
                first,
            } => match list.view() {
                ReprView::Nil => Ok(()),
                ReprView::Cons(member, next) => {
                    let next = next.clone();
                    let (key, value) = match member.view() {
                        ReprView::Tuple(items) if items.len() == 2 => {
                            (items[0].clone(), items[1].clone())
                        }
                        ReprView::Tuple(items) => {
                            return Err(jiffy_error::invalid_object_member_arity(Term::tuple(
                                items.to_vec(),
                            )));
                        }
                        _ => return Err(jiffy_error::invalid_object_member(member.clone())),
                    };
                    self.write_member_prefix_and_key(&key, indent, !first)?;
                    self.tasks.push(EncodeTask::EjsonObjectTail {
                        list: next,
                        indent,
                        first: false,
                    });
                    self.tasks.push(EncodeTask::Value {
                        term: value,
                        indent: indent + 1,
                    });
                    Ok(())
                }
                _ => Err(jiffy_error::invalid_ejson(list.clone())),
            },
            EncodeTask::ObjectPairs {
                pairs,
                next,
                indent,
            } => {
                if next >= pairs.len() {
                    return Ok(());
                }
                let key = pairs[next].0.clone();
                let value = pairs[next].1.clone();
                self.write_member_prefix_and_key(&key, indent, next != 0)?;
                self.tasks.push(EncodeTask::ObjectPairs {
                    pairs,
                    next: next + 1,
                    indent,
                });
                self.tasks.push(EncodeTask::Value {
                    term: value,
                    indent: indent + 1,
                });
                Ok(())
            }
            EncodeTask::CloseObject { indent } => {
                self.encoder.write_object_close(indent);
                Ok(())
            }
        }
    }

    fn start_object_pairs(
        &mut self,
        pairs: Vec<(Term, Term)>,
        indent: usize,
    ) -> Result<(), Exception> {
        if pairs.is_empty() {
            self.encoder.write_empty_object(indent);
        } else {
            self.encoder.out.push(b'{');
            self.tasks.push(EncodeTask::CloseObject { indent });
            self.tasks.push(EncodeTask::ObjectPairs {
                pairs,
                next: 0,
                indent,
            });
        }
        Ok(())
    }

    fn write_member_prefix_and_key(
        &mut self,
        key: &Term,
        indent: usize,
        comma: bool,
    ) -> Result<(), Exception> {
        if comma {
            self.encoder.out.push(b',');
        }
        if self.encoder.opts.pretty {
            self.encoder.out.push(b'\n');
            self.encoder.write_indent(indent + 1);
        }
        self.encoder.write_object_key(key)?;
        if self.encoder.opts.pretty {
            self.encoder.out.extend_from_slice(b" : ");
        } else {
            self.encoder.out.push(b':');
        }
        Ok(())
    }
}

impl YieldingBifContinuation for EncodeContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let start = self.encoder.out.len();
        let slice_bytes = (self.encoder.opts.bytes_per_red as usize).saturating_mul(4_000);

        while let Some(task) = self.tasks.pop() {
            if let Err(exception) = self.run_task(task) {
                let reductions = self.reductions_for(self.encoder.out.len() - start);
                self.tasks.clear();
                return YieldingBifStep::Complete {
                    result: Err(exception),
                    reductions,
                };
            }
            if self.encoder.out.len() - start >= slice_bytes && !self.tasks.is_empty() {
                return YieldingBifStep::Yielded {
                    reductions: self.reductions_for(self.encoder.out.len() - start),
                };
            }
        }

        let reductions = self.reductions_for(self.encoder.out.len() - start);
        YieldingBifStep::Complete {
            result: Ok(Term::binary(std::mem::take(&mut self.encoder.out))),
            reductions,
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        let mut roots = Vec::with_capacity(self.term_root_count());
        for task in &mut self.tasks {
            task.roots_mut(&mut roots);
        }
        Box::new(roots.into_iter())
    }

    fn term_root_count(&self) -> usize {
        self.tasks.iter().map(EncodeTask::root_count).sum()
    }
}

struct Encoder {
    out: Vec<u8>,
    opts: EncodeOptions,
}

impl Encoder {
    /// Write any EJSON value at the given indent level (level is only used in
    /// `pretty` mode).
    fn write_value(&mut self, term: &Term, indent: usize) -> Result<(), Exception> {
        match term.view() {
            ReprView::Int(n) => self.write_int(n),
            // Lenient bignum encode: emit the decimal digits (jiffy's
            // `integer_to_binary` path), not an `{invalid_ejson, _}` raise.
            ReprView::BigInt(b) => {
                write!(self.out, "{b}").expect("write to Vec never fails");
            }
            ReprView::Float(f) => self.write_float(f),
            ReprView::Atom(a) => self.write_atom(a.atom().as_str()),
            ReprView::Binary(bytes) => self.write_json_string(bytes)?,
            ReprView::Nil => self.write_empty_array(indent),
            ReprView::Cons(head, tail) => self.write_array_from_cons(head, tail, indent)?,
            ReprView::Tuple(items) => self.write_tuple(items, indent)?,
            ReprView::Map(sm) => self.write_object_slice(sm.as_slice(), indent)?,
            // Large (HAMT) map. `imbl::HashMap` iterates in hash order, so the
            // pairs are sorted by term order to produce jiffy's / OTP
            // `[deterministic]` wire order. Only references are collected and
            // sorted -- the values are never cloned.
            ReprView::HamtMap(hamt) => {
                if hamt.is_empty() {
                    self.write_empty_object(indent);
                } else {
                    let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
                    pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                    self.out.push(b'{');
                    let mut first = true;
                    for (k, v) in pairs {
                        self.write_object_member(k, v, indent, &mut first)?;
                    }
                    self.write_object_close(indent);
                }
            }
            ReprView::Ref(_)
            | ReprView::Port(_)
            | ReprView::Resource(_)
            | ReprView::Pid(_)
            | ReprView::Fun(_)
            | ReprView::BitBinary(_)
            | ReprView::NativeRecord(_)
            | ReprView::NonValue
            | ReprView::MatchContext(_) => {
                return Err(jiffy_error::invalid_ejson(term.clone()));
            }
        }
        Ok(())
    }

    /// Write a small integer without going through the `fmt` machinery.
    fn write_int(&mut self, n: i64) {
        let mut buf = itoa::Buffer::new();
        self.out.extend_from_slice(buf.format(n).as_bytes());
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

    /// Write a binary as a JSON string in a SINGLE pass over the bytes:
    /// verbatim runs are bulk-copied, ASCII specials are escaped inline, and
    /// each non-ASCII scalar is validated (and `uescape`d) as it is met -- so
    /// there is no separate `str::from_utf8` validation pass. Non-UTF-8 bytes
    /// raise `{invalid_string, Bin}` unless `force_utf8` is set, in which case
    /// the whole binary is repaired via lossy replacement (U+FFFD).
    fn write_json_string(&mut self, bytes: &[u8]) -> Result<(), Exception> {
        // `force_utf8` may need to repair invalid bytes; route the whole binary
        // through the lossy `&str` path (a rare option, off the hot path).
        if self.opts.force_utf8 {
            let repaired = String::from_utf8_lossy(bytes);
            self.write_escaped(&repaired);
            return Ok(());
        }
        self.out.push(b'"');
        let mut run_start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                let needs_escape = b < 0x20
                    || b == b'"'
                    || b == b'\\'
                    || (b == b'/' && self.opts.escape_forward_slashes);
                if needs_escape {
                    if run_start < i {
                        self.out.extend_from_slice(&bytes[run_start..i]);
                    }
                    self.write_escaped_ascii(b);
                    i += 1;
                    run_start = i;
                } else {
                    i += 1;
                }
            } else {
                // Validate one non-ASCII UTF-8 scalar (and `uescape` it if asked).
                match decode_utf8_scalar(&bytes[i..]) {
                    Some((ch, len)) => {
                        if self.opts.uescape {
                            if run_start < i {
                                self.out.extend_from_slice(&bytes[run_start..i]);
                            }
                            self.write_u_escape(ch);
                            i += len;
                            run_start = i;
                        } else {
                            // Kept in the verbatim run; emitted as raw UTF-8.
                            i += len;
                        }
                    }
                    None => return Err(jiffy_error::invalid_string(bytes.to_vec())),
                }
            }
        }
        if run_start < bytes.len() {
            self.out.extend_from_slice(&bytes[run_start..]);
        }
        self.out.push(b'"');
        Ok(())
    }

    /// Write a quoted, escaped JSON string from valid UTF-8.
    ///
    /// The common case -- a run with no escape-worthy byte -- is copied in bulk
    /// with a single `extend_from_slice` rather than char by char.
    fn write_escaped(&mut self, s: &str) {
        self.out.push(b'"');
        let bytes = s.as_bytes();
        let mut run_start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            // A byte needs special handling if it is a control char, a quote, a
            // backslash, an escaped forward slash, or (under `uescape`) any
            // non-ASCII lead byte. Everything else is copied verbatim in bulk.
            let needs_escape = b < 0x20
                || b == b'"'
                || b == b'\\'
                || (b == b'/' && self.opts.escape_forward_slashes)
                || (self.opts.uescape && b >= 0x80);
            if !needs_escape {
                i += 1;
                continue;
            }
            // Flush the verbatim run up to here.
            if run_start < i {
                self.out.extend_from_slice(&bytes[run_start..i]);
            }
            if b < 0x80 {
                // Single-byte case: control / quote / backslash / slash.
                self.write_escaped_ascii(b);
                i += 1;
            } else {
                // `uescape` a whole non-ASCII scalar as `\uXXXX` (surrogate pair
                // above the BMP). Decode the one scalar starting at `i`.
                let ch = s[i..].chars().next().expect("valid UTF-8 boundary");
                self.write_u_escape(ch);
                i += ch.len_utf8();
            }
            run_start = i;
        }
        if run_start < bytes.len() {
            self.out.extend_from_slice(&bytes[run_start..]);
        }
        self.out.push(b'"');
    }

    /// Emit the escape sequence for a single ASCII byte that
    /// [`write_escaped`](Self::write_escaped) flagged.
    fn write_escaped_ascii(&mut self, b: u8) {
        match b {
            b'"' => self.out.extend_from_slice(b"\\\""),
            b'\\' => self.out.extend_from_slice(b"\\\\"),
            b'\n' => self.out.extend_from_slice(b"\\n"),
            b'\t' => self.out.extend_from_slice(b"\\t"),
            b'\r' => self.out.extend_from_slice(b"\\r"),
            0x08 => self.out.extend_from_slice(b"\\b"),
            0x0C => self.out.extend_from_slice(b"\\f"),
            b'/' => self.out.extend_from_slice(b"\\/"),
            other if other < 0x20 => self.write_u_escape(other as char),
            // Only bytes flagged by `write_escaped` reach here.
            other => self.out.push(other),
        }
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

    /// Walk a cons spine into an array, streaming each element straight to the
    /// output. An improper tail is silently truncated (jiffy: `encode([1, 2 |
    /// 3])` -> `[1,2]`).
    fn write_array_from_cons(
        &mut self,
        head: &Term,
        tail: &Term,
        indent: usize,
    ) -> Result<(), Exception> {
        self.out.push(b'[');
        self.write_array_elem(head, indent, true)?;
        let mut cur = tail;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, t) => {
                    self.write_array_elem(h, indent, false)?;
                    cur = t;
                }
                // Improper tail: drop it, matching jiffy's truncation.
                _ => break,
            }
        }
        if self.opts.pretty {
            self.out.push(b'\n');
            self.write_indent(indent);
        }
        self.out.push(b']');
        Ok(())
    }

    /// Emit one array element with its leading separator (a newline for the
    /// first element in `pretty` mode, `,\n` / `,` otherwise).
    fn write_array_elem(
        &mut self,
        elem: &Term,
        indent: usize,
        first: bool,
    ) -> Result<(), Exception> {
        if first {
            if self.opts.pretty {
                self.out.push(b'\n');
            }
        } else {
            self.out.push(b',');
            if self.opts.pretty {
                self.out.push(b'\n');
            }
        }
        if self.opts.pretty {
            self.write_indent(indent + 1);
        }
        self.write_value(elem, indent + 1)
    }

    // -- tuples: {json, IoData} splice and EJSON objects --------------------

    fn write_tuple(&mut self, items: &[Term], indent: usize) -> Result<(), Exception> {
        // {json, IoData}: splice the pre-encoded bytes verbatim, straight into
        // the output buffer (on error the whole buffer is discarded).
        if items.len() == 2 && atom_is(&items[0], "json") {
            return match crate::iodata::flatten(&items[1], &mut self.out) {
                Ok(()) => Ok(()),
                Err(()) => Err(jiffy_error::invalid_ejson(Term::tuple(items.to_vec()))),
            };
        }
        // {Proplist}: an EJSON object.
        if items.len() == 1 {
            return self.write_ejson_object(&items[0], indent);
        }
        Err(jiffy_error::invalid_ejson(Term::tuple(items.to_vec())))
    }

    /// Encode an EJSON object body: a proper list of `{Key, Val}` 2-tuples,
    /// streamed straight to the output without collecting a pairs vector.
    fn write_ejson_object(&mut self, list: &Term, indent: usize) -> Result<(), Exception> {
        if matches!(list.view(), ReprView::Nil) {
            self.write_empty_object(indent);
            return Ok(());
        }
        self.out.push(b'{');
        let mut first = true;
        let mut cur = list;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(head, tail) => {
                    match head.view() {
                        ReprView::Tuple(t) if t.len() == 2 => {
                            self.write_object_member(&t[0], &t[1], indent, &mut first)?;
                        }
                        ReprView::Tuple(t) => {
                            return Err(jiffy_error::invalid_object_member_arity(Term::tuple(
                                t.to_vec(),
                            )));
                        }
                        _ => {
                            return Err(jiffy_error::invalid_object_member(head.clone()));
                        }
                    }
                    cur = tail;
                }
                // The object body was not a proper list (e.g. `{42}` or an
                // improper proplist tail): no JSON representation.
                _ => {
                    return Err(jiffy_error::invalid_ejson(cur.clone()));
                }
            }
        }
        self.write_object_close(indent);
        Ok(())
    }

    // -- objects ------------------------------------------------------------

    /// Write an object from an already-materialised slice of pairs (map encode).
    fn write_object_slice(
        &mut self,
        pairs: &[(Term, Term)],
        indent: usize,
    ) -> Result<(), Exception> {
        if pairs.is_empty() {
            self.write_empty_object(indent);
            return Ok(());
        }
        self.out.push(b'{');
        let mut first = true;
        for (k, v) in pairs {
            self.write_object_member(k, v, indent, &mut first)?;
        }
        self.write_object_close(indent);
        Ok(())
    }

    fn write_empty_object(&mut self, indent: usize) {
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
    }

    /// Emit one object member with its leading separator, matching the array
    /// element rules plus the `key : value` / `key:value` join.
    fn write_object_member(
        &mut self,
        k: &Term,
        v: &Term,
        indent: usize,
        first: &mut bool,
    ) -> Result<(), Exception> {
        if *first {
            if self.opts.pretty {
                self.out.push(b'\n');
            }
            *first = false;
        } else {
            self.out.push(b',');
            if self.opts.pretty {
                self.out.push(b'\n');
            }
        }
        if self.opts.pretty {
            self.write_indent(indent + 1);
        }
        self.write_object_key(k)?;
        if self.opts.pretty {
            self.out.extend_from_slice(b" : ");
        } else {
            self.out.push(b':');
        }
        self.write_value(v, indent + 1)
    }

    /// Close an object body that had at least one member.
    fn write_object_close(&mut self, indent: usize) {
        if self.opts.pretty {
            self.out.push(b'\n');
            self.write_indent(indent);
        }
        self.out.push(b'}');
    }

    /// Stringify an object key. Binaries and atoms are strings; integers and
    /// floats are stringified leniently (`123` -> `"123"`, `1.5` -> `"1.5"`).
    /// Any other key term raises `{invalid_object_member_key, Key}`.
    fn write_object_key(&mut self, key: &Term) -> Result<(), Exception> {
        match key.view() {
            ReprView::Binary(bytes) => self.write_json_string(bytes)?,
            ReprView::Atom(a) => self.write_escaped(a.atom().as_str()),
            ReprView::Int(n) => {
                let mut buf = itoa::Buffer::new();
                self.write_escaped(buf.format(n));
            }
            ReprView::BigInt(b) => self.write_escaped(&b.to_string()),
            ReprView::Float(f) => {
                let s = match serde_json::Number::from_f64(f) {
                    Some(n) => n.to_string(),
                    None => f.to_string(),
                };
                self.write_escaped(&s);
            }
            _ => {
                return Err(jiffy_error::invalid_object_member_key(key.clone()));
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

/// True when `t` is the atom `name`, inspected by borrow.
fn atom_is(t: &Term, name: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

/// Validate and decode one UTF-8 scalar at the start of `bytes` (whose first
/// byte is `>= 0x80`). Returns the scalar and its byte length, or `None` if the
/// bytes there are not a valid UTF-8 sequence (a truncated tail, a stray
/// continuation byte, an over-long/invalid lead, or bad continuation bytes).
fn decode_utf8_scalar(bytes: &[u8]) -> Option<(char, usize)> {
    let len = match bytes[0] {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        // A continuation byte (0x80..=0xBF) or an invalid lead (0xF8..=0xFF).
        _ => return None,
    };
    let seq = bytes.get(..len)?;
    // `from_utf8` rejects over-long encodings and bad continuation bytes; a
    // clean parse of exactly `len` bytes is one scalar.
    let ch = std::str::from_utf8(seq).ok()?.chars().next()?;
    Some((ch, len))
}

//! ETF encoding: [`Term`] -> bytes.
//!
//! Two entry points: [`encode_with_prefix`] prepends the leading 131
//! version byte; [`encode_term`] appends a term with no prefix to a
//! caller-owned buffer (used by chained encoders and the distribution
//! layer). Both default to OTP's `minor_version` 2. The `_opts`
//! variants ([`encode_with_prefix_opts`], [`encode_term_opts`]) take an
//! [`EncodeOpts`] carrying a [`MinorVersion`], mirroring
//! `erlang:term_to_binary/2`'s `{minor_version, 0 | 1 | 2}`.
//!
//! By default (`minor_version` 2) the encoder emits canonical
//! OTP-26+ shapes (`NEW_PID_EXT`, `V4_PORT_EXT`,
//! `NEWER_REFERENCE_EXT`, `ATOM_UTF8_EXT` / `SMALL_ATOM_UTF8_EXT`,
//! `NEW_FLOAT_EXT`).
//!
//! Under the legacy minor versions only the *atom* and *float* tag
//! selection changes; every other shape is identical. This mirrors
//! OTP, where `term_to_binary/2`'s `minor_version` clears exactly
//! `DFLAG_UTF8_ATOMS` (mv1) or both `DFLAG_UTF8_ATOMS` and
//! `DFLAG_NEW_FLOATS` (mv0) from `TERM_TO_BINARY_DFLAGS`
//! (`erts/emulator/beam/external.c`, `term_to_binary_2` and
//! `dist.h:TERM_TO_BINARY_DFLAGS`):
//!
//! | minor | atoms (latin-1-representable) | atoms (codepoint > 255) | floats           |
//! |-------|-------------------------------|-------------------------|------------------|
//! | 0     | `ATOM_EXT` (100), latin-1     | UTF-8 (`118` / `119`)   | `FLOAT_EXT` (99) |
//! | 1     | `ATOM_EXT` (100), latin-1     | UTF-8 (`118` / `119`)   | `NEW_FLOAT_EXT`  |
//! | 2     | UTF-8 (`118` / `119`)         | UTF-8 (`118` / `119`)   | `NEW_FLOAT_EXT`  |
//!
//! Note `SMALL_ATOM_EXT` (115) is never emitted: `term_to_binary`'s
//! flags do not include `DFLAG_SMALL_ATOM_TAGS`, so OTP's `enc_atom`
//! latin-1 branch always picks `ATOM_EXT` (verified against
//! `external.c:enc_atom`). Atoms whose codepoints exceed U+00FF have
//! no latin-1 form, so OTP falls back to the UTF-8 tags even under
//! mv0/mv1 (`enc_atom`'s `a->latin1_chars < 0` branch).
//!
//! Encoding is infallible for well-formed [`Term`] values. "Well-
//! formed" means: all `Term` variants were constructed via the smart
//! constructors that enforce wire-level invariants -- specifically:
//! atom length (via `Atom::from_utf8` / `Atom::from_latin1`),
//! valid `Ref` id-word count (via `Ref::new`), finite floats (via
//! `EtfFloat::try_from`), valid bit counts (via `BitBinary::new`),
//! and consistent free-variable count (derived from
//! `NewFun::free_vars.len()`). Identity-type creation values
//! including zero are accepted; the encoder writes whatever value
//! the `Pid` / `Port` / `Ref` carries. No `Result` is needed
//! because the invariants are enforced at construction time.
//!
//! Compound terms are encoded with an explicit continuation stack.
//! Deeply nested manually constructed terms therefore do not consume the
//! Rust call stack. Children retain their ETF wire order: tuple and list
//! elements from left to right, list tail last, map key before value, record
//! names before values, and a fun's environment after its creator. Flat terms
//! take a direct path so ordinary encoding does not allocate a continuation
//! stack.

use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use erly_symbols::Atom;
use smallvec::SmallVec;

use crate::Term;
use crate::term::{BigInt, Export, NewFun, Sign};

// ETF version prefix byte.
pub(crate) const VERSION_BYTE: u8 = 131;

// Tag constants -- kept local to the encoder; the decoder's `mod tag`
// is private to decode.rs. They are the same values; duplication is
// intentional (avoids coupling the two modules' internals).
pub(crate) const TAG_RECORD_EXT: u8 = 67;
pub(crate) const TAG_NEW_FLOAT_EXT: u8 = 70;
pub(crate) const TAG_FLOAT_EXT: u8 = 99;
pub(crate) const TAG_ATOM_EXT: u8 = 100;
pub(crate) const TAG_BIT_BINARY_EXT: u8 = 77;
pub(crate) const TAG_NEW_PID_EXT: u8 = 88;
pub(crate) const TAG_NEWER_REFERENCE_EXT: u8 = 90;
pub(crate) const TAG_SMALL_INTEGER_EXT: u8 = 97;
pub(crate) const TAG_INTEGER_EXT: u8 = 98;
pub(crate) const TAG_SMALL_TUPLE_EXT: u8 = 104;
pub(crate) const TAG_LARGE_TUPLE_EXT: u8 = 105;
pub(crate) const TAG_NIL_EXT: u8 = 106;
pub(crate) const TAG_STRING_EXT: u8 = 107;
pub(crate) const TAG_LIST_EXT: u8 = 108;
pub(crate) const TAG_BINARY_EXT: u8 = 109;
pub(crate) const TAG_SMALL_BIG_EXT: u8 = 110;
pub(crate) const TAG_LARGE_BIG_EXT: u8 = 111;
pub(crate) const TAG_NEW_FUN_EXT: u8 = 112;
pub(crate) const TAG_EXPORT_EXT: u8 = 113;
pub(crate) const TAG_MAP_EXT: u8 = 116;
pub(crate) const TAG_ATOM_UTF8_EXT: u8 = 118;
pub(crate) const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;
pub(crate) const TAG_V4_PORT_EXT: u8 = 120;

/// The `minor_version` of the external term format, as accepted by
/// `erlang:term_to_binary/2`'s `{minor_version, 0 | 1 | 2}` option.
///
/// Only atom and float tag selection differs between versions; see
/// the module docs for the full matrix. [`MinorVersion::V2`] is
/// OTP's default and the canonical modern shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MinorVersion {
    /// Legacy: latin-1 `ATOM_EXT` atoms (UTF-8 atom tags for names with
    /// codepoints above U+00FF) and ASCII `FLOAT_EXT` floats.
    V0,
    /// Legacy: latin-1 `ATOM_EXT` atoms (same UTF-8 fallback), IEEE-754
    /// `NEW_FLOAT_EXT` floats (the R11B-4-era float upgrade, atoms still
    /// latin-1).
    V1,
    /// Modern default: UTF-8 atoms (`ATOM_UTF8_EXT` /
    /// `SMALL_ATOM_UTF8_EXT`) and `NEW_FLOAT_EXT` floats.
    #[default]
    V2,
}

/// Options controlling ETF encoding. Additive: the no-options entry
/// points ([`encode_with_prefix`], [`encode_term`]) encode with
/// `EncodeOpts::default()` (`minor_version` 2).
#[derive(Debug, Clone, Copy, Default)]
pub struct EncodeOpts {
    /// The ETF `minor_version` to emit. See [`MinorVersion`].
    pub minor_version: MinorVersion,
}

/// Encode a term with the leading 131 version byte, using OTP's
/// default `minor_version` 2. The standalone form `binary_to_term/1`
/// accepts.
pub fn encode_with_prefix(term: &Term) -> Vec<u8> {
    encode_with_prefix_opts(term, EncodeOpts::default())
}

/// Encode a term with the leading 131 version byte under the given
/// [`EncodeOpts`] (mirrors `erlang:term_to_binary/2`).
pub fn encode_with_prefix_opts(term: &Term, opts: EncodeOpts) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(VERSION_BYTE);
    encode_term_opts(term, &mut out, opts);
    out
}

/// Append a term's encoded bytes to `out` with no version-byte
/// prefix, using OTP's default `minor_version` 2. Used by the
/// distribution layer and for chained payload emission.
pub fn encode_term(term: &Term, out: &mut Vec<u8>) {
    encode_term_opts(term, out, EncodeOpts::default());
}

/// Append a term's encoded bytes to `out` with no version-byte
/// prefix, under the given [`EncodeOpts`].
pub fn encode_term_opts(term: &Term, out: &mut Vec<u8>, opts: EncodeOpts) {
    let mut enc = Encoder { out, opts };
    enc.write_term(term);
}

// ---------------------------------------------------------------------------
// Internal encoder
// ---------------------------------------------------------------------------

pub(crate) struct Encoder<'a> {
    pub(crate) out: &'a mut Vec<u8>,
    pub(crate) opts: EncodeOpts,
}

enum EncodeFrame<'a> {
    Tuple {
        elements: &'a [Term],
        next: usize,
    },
    List {
        elements: &'a [Term],
        tail: &'a Term,
        next: usize,
        tail_written: bool,
    },
    Map {
        pairs: &'a [(Term, Term)],
        next: usize,
        phase: EncodePairPhase,
    },
    NativeRecord {
        fields: &'a [(Atom, Term)],
        next: usize,
    },
    NewFun {
        free_vars: &'a [Term],
        next: usize,
        body_start: usize,
    },
}

#[derive(Clone, Copy)]
enum EncodePairPhase {
    Key,
    Value,
    Next,
}

#[inline]
fn is_leaf(term: &Term) -> bool {
    !matches!(
        term,
        Term::Tuple(_) | Term::List { .. } | Term::Map(_) | Term::NativeRecord(_) | Term::NewFun(_)
    )
}

impl<'a> EncodeFrame<'a> {
    fn next_child(&mut self, encoder: &mut Encoder<'_>) -> Option<&'a Term> {
        match self {
            Self::Tuple { elements, next } => {
                let child = elements.get(*next)?;
                *next += 1;
                Some(child)
            }
            Self::List {
                elements,
                tail,
                next,
                tail_written,
            } => {
                if let Some(child) = elements.get(*next) {
                    *next += 1;
                    return Some(child);
                }
                if !*tail_written {
                    *tail_written = true;
                    return Some(*tail);
                }
                None
            }
            Self::Map { pairs, next, phase } => loop {
                match phase {
                    EncodePairPhase::Key => {
                        let (key, _) = pairs.get(*next)?;
                        *phase = EncodePairPhase::Value;
                        return Some(key);
                    }
                    EncodePairPhase::Value => {
                        *phase = EncodePairPhase::Next;
                        return Some(&pairs[*next].1);
                    }
                    EncodePairPhase::Next => {
                        *next += 1;
                        *phase = EncodePairPhase::Key;
                    }
                }
            },
            Self::NativeRecord { fields, next } => {
                let (_, value) = fields.get(*next)?;
                *next += 1;
                Some(value)
            }
            Self::NewFun {
                free_vars,
                next,
                body_start,
            } => {
                if let Some(child) = free_vars.get(*next) {
                    *next += 1;
                    return Some(child);
                }

                encoder.patch_new_fun_size(*body_start);
                None
            }
        }
    }
}

impl Encoder<'_> {
    #[inline]
    pub(crate) fn push_u8(&mut self, v: u8) {
        self.out.push(v);
    }

    #[inline]
    pub(crate) fn push_u16_be(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub(crate) fn push_u32_be(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub(crate) fn push_u64_be(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub(crate) fn push_i32_be(&mut self, v: i32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub(crate) fn push_bytes(&mut self, v: &[u8]) {
        self.out.extend_from_slice(v);
    }

    /// Emit an atom, picking the tag per the active `minor_version`.
    ///
    /// Under `minor_version` 2 (default) every atom uses the UTF-8
    /// tags: `SMALL_ATOM_UTF8_EXT` (119) when the UTF-8 byte length
    /// is <= 255, `ATOM_UTF8_EXT` (118) for the rare longer case.
    ///
    /// Under `minor_version` 0 / 1 OTP clears `DFLAG_UTF8_ATOMS`, so
    /// a latin-1-representable atom (every codepoint <= U+00FF) is
    /// emitted as latin-1 `ATOM_EXT` (100). `term_to_binary`'s flags
    /// never include `DFLAG_SMALL_ATOM_TAGS`, so `SMALL_ATOM_EXT`
    /// (115) is never used. An atom with any codepoint above U+00FF
    /// has no latin-1 form; OTP's `enc_atom` falls back to the UTF-8
    /// tags even under mv0/mv1 (`a->latin1_chars < 0`), which we
    /// mirror.
    pub(crate) fn write_atom(&mut self, atom: &Atom) {
        if self.opts.minor_version == MinorVersion::V2 {
            self.write_atom_utf8(atom);
            return;
        }
        // mv0 / mv1: latin-1 ATOM_EXT when representable, else UTF-8.
        let s = atom.as_str();
        let start = self.out.len();
        self.push_u8(TAG_ATOM_EXT);
        self.push_u16_be(0);
        let mut latin1_len = 0u16;
        // OTP's latin-1 cap is 255 *characters*; a latin-1 atom has
        // at most 255 chars by construction (`Atom::from_latin1`),
        // but UTF-8 atoms can carry up to 255 codepoints that are all
        // <= U+00FF, which still fits. Guard defensively all the same.
        for c in s.chars() {
            if (c as u32) > 0xFF || latin1_len == 255 {
                self.out.truncate(start);
                self.write_atom_utf8(atom);
                return;
            }
            // Each codepoint <= U+00FF maps to exactly one latin-1 byte.
            self.push_u8(c as u8);
            latin1_len += 1;
        }
        self.out[start + 1..start + 3].copy_from_slice(&latin1_len.to_be_bytes());
    }

    /// Emit an atom in the canonical OTP-26+ UTF-8 form.
    ///
    /// `SMALL_ATOM_UTF8_EXT` (119) when the UTF-8 byte length is <= 255;
    /// `ATOM_UTF8_EXT` (118) for the rare longer case.
    fn write_atom_utf8(&mut self, atom: &Atom) {
        let bytes = atom.as_bytes();
        let len = bytes.len();
        if len <= 255 {
            self.push_u8(TAG_SMALL_ATOM_UTF8_EXT);
            self.push_u8(len as u8);
        } else {
            let len16 =
                u16::try_from(len).expect("ATOM_UTF8_EXT payload exceeds the u16 wire field");
            self.push_u8(TAG_ATOM_UTF8_EXT);
            self.push_u16_be(len16);
        }
        self.push_bytes(bytes);
    }

    /// Emit a term, keeping each integer variant's own wire
    /// representation:
    /// - `Term::SmallInteger` -> `SMALL_INTEGER_EXT` (97)
    /// - `Term::Integer`      -> `INTEGER_EXT` (98)
    /// - `Term::BigInt`       -> `SMALL_BIG_EXT` (110) / `LARGE_BIG_EXT` (111)
    ///
    /// Atoms and floats follow the selected [`MinorVersion`].
    #[inline]
    fn write_term(&mut self, root: &Term) {
        if self.write_leaf(root) {
            return;
        }

        let Some(mut active) = self.begin_compound(root) else {
            return;
        };
        let mut parents: SmallVec<[EncodeFrame<'_>; 8]> = SmallVec::new();

        loop {
            if let Some(child) = active.next_child(self) {
                if !self.write_leaf(child)
                    && let Some(child_frame) = self.begin_compound(child)
                {
                    parents.push(active);
                    active = child_frame;
                }
            } else if let Some(parent) = parents.pop() {
                active = parent;
            } else {
                return;
            }
        }
    }

    #[inline(always)]
    fn write_leaf(&mut self, term: &Term) -> bool {
        match term {
            Term::SmallInteger(v) => {
                self.push_u8(TAG_SMALL_INTEGER_EXT);
                self.push_u8(*v);
            }
            Term::Integer(v) => {
                self.push_u8(TAG_INTEGER_EXT);
                self.push_i32_be(*v);
            }
            Term::BigInt(b) => {
                self.write_bigint(b);
            }
            Term::Float(f) => {
                if self.opts.minor_version == MinorVersion::V0 {
                    self.write_float_ext(f.0);
                } else {
                    self.push_u8(TAG_NEW_FLOAT_EXT);
                    self.push_u64_be(f.0.to_bits());
                }
            }
            Term::Atom(a) => {
                self.write_atom(a);
            }
            Term::Nil => {
                self.push_u8(TAG_NIL_EXT);
            }
            Term::Binary(bytes) => {
                self.write_binary_parts(bytes);
            }
            Term::BitBinary(bb) => {
                // An empty bitstring (`<<>>`) is wire-identical to an empty
                // binary: OTP encodes both as BINARY_EXT (tag 109) and, since
                // OTP 29.0.5, rejects a zero-byte BIT_BINARY_EXT on decode.
                // Sub-byte-aligned bitstrings (>= 1 byte) still use
                // BIT_BINARY_EXT.
                if bb.bytes().is_empty() {
                    self.push_u8(TAG_BINARY_EXT);
                    self.push_u32_be(0);
                } else {
                    self.write_bit_binary_parts(bb.bytes(), bb.bits_in_last_byte());
                }
            }
            Term::Pid(pid) => {
                self.push_u8(TAG_NEW_PID_EXT);
                self.write_atom(pid.node());
                self.push_u32_be(pid.id());
                self.push_u32_be(pid.serial());
                self.push_u32_be(pid.creation());
            }
            Term::Port(port) => {
                self.push_u8(TAG_V4_PORT_EXT);
                self.write_atom(port.node());
                self.push_u64_be(port.id());
                self.push_u32_be(port.creation());
            }
            Term::Reference(r) => {
                let ids = r.ids();
                self.push_u8(TAG_NEWER_REFERENCE_EXT);
                self.push_u16_be(ids.len() as u16);
                self.write_atom(r.node());
                self.push_u32_be(r.creation());
                for &word in ids {
                    self.push_u32_be(word);
                }
            }
            Term::Export(e) => {
                self.write_export(e);
            }
            Term::Tuple(_)
            | Term::List { .. }
            | Term::Map(_)
            | Term::NativeRecord(_)
            | Term::NewFun(_) => return false,
        }
        true
    }

    #[inline(always)]
    fn write_known_leaf(&mut self, term: &Term) {
        let was_leaf = self.write_leaf(term);
        debug_assert!(was_leaf);
    }

    fn begin_compound<'a>(&mut self, term: &'a Term) -> Option<EncodeFrame<'a>> {
        match term {
            Term::Tuple(elements) => {
                self.write_tuple_header(elements.len());
                if elements.iter().all(is_leaf) {
                    for element in elements {
                        self.write_known_leaf(element);
                    }
                    None
                } else {
                    Some(EncodeFrame::Tuple { elements, next: 0 })
                }
            }
            Term::List { elements, tail } => self.begin_list(elements, tail.as_ref()),
            Term::Map(pairs) => {
                let count = u32::try_from(pairs.len())
                    .expect("MAP_EXT pair count exceeds the u32 wire field");
                self.push_u8(TAG_MAP_EXT);
                self.push_u32_be(count);
                if pairs
                    .iter()
                    .all(|(key, value)| is_leaf(key) && is_leaf(value))
                {
                    for (key, value) in pairs {
                        self.write_known_leaf(key);
                        self.write_known_leaf(value);
                    }
                    None
                } else {
                    Some(EncodeFrame::Map {
                        pairs,
                        next: 0,
                        phase: EncodePairPhase::Key,
                    })
                }
            }
            Term::NativeRecord(record) => {
                self.write_native_record_header(record);
                if record.fields.iter().all(|(_, value)| is_leaf(value)) {
                    for (_, value) in &record.fields {
                        self.write_known_leaf(value);
                    }
                    None
                } else {
                    Some(EncodeFrame::NativeRecord {
                        fields: &record.fields,
                        next: 0,
                    })
                }
            }
            Term::NewFun(fun) => {
                let body_start = self.write_new_fun_header(fun);
                if fun.free_vars.iter().all(is_leaf) {
                    for free_var in &fun.free_vars {
                        self.write_known_leaf(free_var);
                    }
                    self.patch_new_fun_size(body_start);
                    None
                } else {
                    Some(EncodeFrame::NewFun {
                        free_vars: &fun.free_vars,
                        next: 0,
                        body_start,
                    })
                }
            }
            Term::SmallInteger(_)
            | Term::Integer(_)
            | Term::BigInt(_)
            | Term::Float(_)
            | Term::Atom(_)
            | Term::Nil
            | Term::Binary(_)
            | Term::BitBinary(_)
            | Term::Pid(_)
            | Term::Port(_)
            | Term::Reference(_)
            | Term::Export(_) => unreachable!("leaf terms are emitted before compound traversal"),
        }
    }

    /// Emit a `FLOAT_EXT` (99): a fixed 31-byte field holding the
    /// float formatted as a C `"%.20e"` string, zero-padded.
    ///
    /// OTP (`external.c`, `enc_term` FLOAT case) calls
    /// `sys_double_to_chars(f, ep, 31)`, which on Unix is
    /// `erts_snprintf(ep, 31, "%.20e", f)` (`sys/unix/sys_float.c`),
    /// then zeroes the remainder of the 31-byte field. The format is
    /// one leading digit, a decimal point, exactly 20 fractional
    /// digits, `e`, a sign, and at least two exponent digits -- e.g.
    /// `3.14` -> `"3.14000000000000012434e+00"`.
    pub(crate) fn write_float_ext(&mut self, f: f64) {
        let mut formatted = FixedFormat::<31>::new();
        write!(&mut formatted, "{f:.20e}").expect("finite f64 fits FLOAT_EXT field");
        let rust = formatted.as_bytes();
        let exponent = rust
            .iter()
            .position(|&byte| byte == b'e')
            .expect("{:e} formatting always contains an 'e'");
        let raw_exponent = &rust[exponent + 1..];
        let (sign, digits) = match raw_exponent.strip_prefix(b"-") {
            Some(rest) => (b'-', rest),
            None => (
                b'+',
                raw_exponent.strip_prefix(b"+").unwrap_or(raw_exponent),
            ),
        };

        let start = self.out.len();
        self.push_u8(TAG_FLOAT_EXT);
        self.push_bytes(&rust[..=exponent]);
        self.push_u8(sign);
        if digits.len() < 2 {
            self.push_u8(b'0');
        }
        self.push_bytes(digits);
        debug_assert!(self.out.len() - start - 1 <= 31, "FLOAT_EXT field overflow");
        // Zero-pad to the fixed 31-byte payload (OTP's sys_memset).
        self.out.resize(start + 1 + 31, 0);
    }

    pub(crate) fn write_bigint_parts(&mut self, sign: Sign, digits: &[u8]) {
        let n = digits.len();
        let sign_byte = match sign {
            Sign::Positive => 0u8,
            Sign::Negative => 1u8,
        };
        if n <= 255 {
            self.push_u8(TAG_SMALL_BIG_EXT);
            self.push_u8(n as u8);
        } else {
            let len =
                u32::try_from(n).expect("LARGE_BIG_EXT digit count exceeds the u32 wire field");
            self.push_u8(TAG_LARGE_BIG_EXT);
            self.push_u32_be(len);
        }
        self.push_u8(sign_byte);
        self.push_bytes(digits);
    }

    fn write_bigint(&mut self, b: &BigInt) {
        self.write_bigint_parts(b.sign, &b.digits);
    }

    pub(crate) fn write_tuple_header(&mut self, arity: usize) {
        if arity < 256 {
            self.push_u8(TAG_SMALL_TUPLE_EXT);
            self.push_u8(arity as u8);
        } else {
            let arity =
                u32::try_from(arity).expect("LARGE_TUPLE_EXT arity exceeds the u32 wire field");
            self.push_u8(TAG_LARGE_TUPLE_EXT);
            self.push_u32_be(arity);
        }
    }

    /// Emit a `BINARY_EXT` (tag 109) with its length field.
    ///
    /// # Panics
    ///
    /// Panics when `bytes` exceeds the 4 GiB u32 wire field; such a
    /// payload has no ETF encoding, so writing a wrapped length would
    /// silently corrupt the output.
    pub(crate) fn write_binary_parts(&mut self, bytes: &[u8]) {
        let len = u32::try_from(bytes.len())
            .expect("BINARY_EXT payload exceeds the 4 GiB u32 wire limit");
        self.push_u8(TAG_BINARY_EXT);
        self.push_u32_be(len);
        self.push_bytes(bytes);
    }

    /// Emit a `BIT_BINARY_EXT` (tag 77) for a non-empty payload.
    ///
    /// # Panics
    ///
    /// Panics when `bits_in_last_byte` is outside `1..=8`, or when
    /// `bytes` exceeds the 4 GiB u32 wire field; either value has no ETF
    /// encoding, so writing it would silently corrupt the output.
    pub(crate) fn write_bit_binary_parts(&mut self, bytes: &[u8], bits_in_last_byte: u8) {
        assert!(
            (1..=8).contains(&bits_in_last_byte),
            "bits_in_last_byte must be 1..=8 for a non-empty bit binary"
        );
        let len = u32::try_from(bytes.len())
            .expect("BIT_BINARY_EXT payload exceeds the 4 GiB u32 wire limit");
        self.push_u8(TAG_BIT_BINARY_EXT);
        self.push_u32_be(len);
        self.push_u8(bits_in_last_byte);
        self.push_bytes(bytes);
    }

    fn begin_list<'a>(&mut self, elements: &'a [Term], tail: &'a Term) -> Option<EncodeFrame<'a>> {
        // STRING_EXT heuristic: proper list (tail == Nil) of SmallIntegers
        // with length fitting in u16. The cheap format prerequisites run
        // before the O(n) element scan, which is skipped entirely when
        // either already fails.
        let is_proper_nil = matches!(tail, Term::Nil);
        let len_fits_u16 = elements.len() <= u16::MAX as usize;
        let all_small_ints = is_proper_nil
            && len_fits_u16
            && elements.iter().all(|e| matches!(e, Term::SmallInteger(_)));

        if elements.is_empty() && is_proper_nil {
            self.push_u8(TAG_NIL_EXT);
            return None;
        }

        if is_proper_nil && all_small_ints && len_fits_u16 {
            // STRING_EXT: tag + u16 length + byte values
            self.push_u8(TAG_STRING_EXT);
            self.push_u16_be(elements.len() as u16);
            for e in elements {
                match e {
                    Term::SmallInteger(b) => self.push_u8(*b),
                    // Unreachable: the `all_small_ints` check above
                    // guarantees every element is SmallInteger before
                    // this loop.
                    _ => unreachable!(),
                }
            }
            None
        } else {
            // LIST_EXT: tag + u32 element count + elements + tail
            let count = u32::try_from(elements.len())
                .expect("LIST_EXT element count exceeds the u32 wire field");
            self.push_u8(TAG_LIST_EXT);
            self.push_u32_be(count);
            if elements.iter().all(is_leaf) && is_leaf(tail) {
                for element in elements {
                    self.write_known_leaf(element);
                }
                self.write_known_leaf(tail);
                None
            } else {
                Some(EncodeFrame::List {
                    elements,
                    tail,
                    next: 0,
                    tail_written: false,
                })
            }
        }
    }

    fn write_native_record_header(&mut self, record: &crate::NativeRecord) {
        self.push_u8(TAG_RECORD_EXT);
        self.push_u32_be(
            u32::try_from(record.fields.len()).expect("RECORD_EXT field count exceeds u32"),
        );
        self.push_u8(u8::from(record.is_exported));
        self.write_atom(&record.module);
        self.write_atom(&record.name);
        for (field_name, _) in &record.fields {
            self.write_atom(field_name);
        }
    }

    fn write_export(&mut self, e: &Export) {
        self.push_u8(TAG_EXPORT_EXT);
        self.write_atom(&e.module);
        self.write_atom(&e.function);
        // Arity is a SMALL_INTEGER_EXT on the wire (per OTP spec; the
        // decoder also accepts INTEGER_EXT for the field).
        self.push_u8(TAG_SMALL_INTEGER_EXT);
        self.push_u8(e.arity);
    }

    fn write_new_fun_header(&mut self, f: &NewFun) -> usize {
        // NEW_FUN_EXT layout:
        //   tag(1) Size(4) Arity(1) Uniq(16) Index(4) NumFree(4)
        //   Module(atom) OldIndex(int_term) OldUniq(int_term)
        //   Pid(new_pid_ext) FreeVars...
        //
        // The Size field is the total byte length of the entire NEW_FUN_EXT
        // payload including the Size field itself. We buffer the body and
        // patch the size once we know it.
        self.push_u8(TAG_NEW_FUN_EXT);

        // Record position of the Size field so we can patch it.
        let body_start = self.out.len();

        // Placeholder for Size (4 bytes), will be patched below.
        self.push_u32_be(0u32);

        self.push_u8(f.arity);
        self.push_bytes(&f.uniq);
        self.push_u32_be(f.index);
        self.push_u32_be(f.num_free());
        self.write_atom(&f.module);
        // OldIndex and OldUniq: OTP's encoder emits these through encode_small
        // (external.c `encode_small_size(... make_small(fe->old_uniq) ...)`),
        // which picks SMALL_INTEGER_EXT for `0..=255` and INTEGER_EXT for the
        // remaining i32 range. OTP's decoder accepts either tag and runs
        // `is_small` on the resulting term -- any i32 trivially passes.
        // Match that shape so the encoder round-trips every value the
        // decoder will accept.
        self.write_integer_field(f.old_index);
        self.write_integer_field(f.old_uniq);
        // Pid as NEW_PID_EXT.
        self.push_u8(TAG_NEW_PID_EXT);
        self.write_atom(f.pid.node());
        self.push_u32_be(f.pid.id());
        self.push_u32_be(f.pid.serial());
        self.push_u32_be(f.pid.creation());

        body_start
    }

    pub(crate) fn patch_new_fun_size(&mut self, body_start: usize) {
        // Total bytes from the start of the Size field to the end of the fun,
        // inclusive of the Size field itself.
        let total = u32::try_from(self.out.len() - body_start)
            .expect("NEW_FUN_EXT body exceeds the 4 GiB u32 wire limit");
        self.out[body_start..body_start + 4].copy_from_slice(&total.to_be_bytes());
    }

    /// Emit a `NEW_FUN_EXT` integer field (OldIndex, OldUniq). Picks the
    /// narrowest wire tag that fits: `SMALL_INTEGER_EXT` for `0..=255` and
    /// `INTEGER_EXT` for the rest of the i32 range. Mirrors OTP's encoder.
    pub(crate) fn write_integer_field(&mut self, v: i32) {
        if let Ok(b) = u8::try_from(v) {
            self.push_u8(TAG_SMALL_INTEGER_EXT);
            self.push_u8(b);
        } else {
            self.push_u8(TAG_INTEGER_EXT);
            self.out.extend_from_slice(&v.to_be_bytes());
        }
    }
}

struct FixedFormat<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> FixedFormat<N> {
    fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl<const N: usize> fmt::Write for FixedFormat<N> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let end = self.len.checked_add(value.len()).ok_or(fmt::Error)?;
        let target = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        target.copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}

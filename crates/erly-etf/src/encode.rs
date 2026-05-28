//! ETF encoding: [`Term`] -> bytes.
//!
//! Two entry points per the scope doc: [`encode_with_prefix`]
//! prepends the leading 131 version byte; [`encode_term`] appends a
//! term with no prefix to a caller-owned buffer (used by chained
//! encoders and the distribution layer).
//!
//! The encoder always emits canonical OTP-26+ shapes
//! (`NEW_PID_EXT`, `V4_PORT_EXT`, `NEWER_REFERENCE_EXT`,
//! `ATOM_UTF8_EXT` / `SMALL_ATOM_UTF8_EXT`).
//!
//! Encoding is infallible for well-formed [`Term`] values. "Well-
//! formed" means: all `Term` variants were constructed via the smart
//! constructors that enforce wire-level invariants -- specifically:
//! atom length (via `Atom::from_utf8` / `Atom::from_latin1`),
//! valid `Ref` id-word count (via `Ref::new`), finite floats (via
//! `EtfFloat::try_from`), valid bit counts (via `BitBinary::new`),
//! and consistent free-variable count (derived from
//! `NewFun::free_vars.len()`). Identity-type creation values
//! including zero are accepted per ADR 0012; the encoder writes
//! whatever value the `Pid` / `Port` / `Ref` carries. No `Result`
//! is needed because the invariants are enforced at construction
//! time.

use erly_symbols::Atom;

use crate::Term;
use crate::term::{BigInt, Export, NewFun, Sign};

// ETF version prefix byte.
const VERSION_BYTE: u8 = 131;

// Tag constants -- kept local to the encoder; the decoder's `mod tag`
// is private to decode.rs. They are the same values; duplication is
// intentional (avoids coupling the two modules' internals).
const TAG_RECORD_EXT: u8 = 67;
const TAG_NEW_FLOAT_EXT: u8 = 70;
const TAG_BIT_BINARY_EXT: u8 = 77;
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_INTEGER_EXT: u8 = 98;
const TAG_SMALL_TUPLE_EXT: u8 = 104;
const TAG_LARGE_TUPLE_EXT: u8 = 105;
const TAG_NIL_EXT: u8 = 106;
const TAG_STRING_EXT: u8 = 107;
const TAG_LIST_EXT: u8 = 108;
const TAG_BINARY_EXT: u8 = 109;
const TAG_SMALL_BIG_EXT: u8 = 110;
const TAG_LARGE_BIG_EXT: u8 = 111;
const TAG_NEW_FUN_EXT: u8 = 112;
const TAG_EXPORT_EXT: u8 = 113;
const TAG_MAP_EXT: u8 = 116;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;
const TAG_V4_PORT_EXT: u8 = 120;

/// Encode a term with the leading 131 version byte. The standalone
/// form `binary_to_term/1` accepts.
pub fn encode_with_prefix(term: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(VERSION_BYTE);
    encode_term(term, &mut out);
    out
}

/// Append a term's encoded bytes to `out` with no version-byte
/// prefix. Used by the distribution layer and for chained payload
/// emission.
pub fn encode_term(term: &Term, out: &mut Vec<u8>) {
    let mut enc = Encoder { out };
    enc.write_term(term);
}

// ---------------------------------------------------------------------------
// Internal encoder
// ---------------------------------------------------------------------------

struct Encoder<'a> {
    out: &'a mut Vec<u8>,
}

impl Encoder<'_> {
    #[inline]
    fn push_u8(&mut self, v: u8) {
        self.out.push(v);
    }

    #[inline]
    fn push_u16_be(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    fn push_u32_be(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    fn push_u64_be(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    fn push_i32_be(&mut self, v: i32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    fn push_bytes(&mut self, v: &[u8]) {
        self.out.extend_from_slice(v);
    }

    /// Emit an atom in the canonical OTP-26+ UTF-8 form.
    ///
    /// `SMALL_ATOM_UTF8_EXT` (119) when the UTF-8 byte length is <= 255;
    /// `ATOM_UTF8_EXT` (118) for the rare longer case.
    fn write_atom(&mut self, atom: &Atom) {
        let bytes = atom.as_bytes();
        let len = bytes.len();
        if len <= 255 {
            self.push_u8(TAG_SMALL_ATOM_UTF8_EXT);
            self.push_u8(len as u8);
        } else {
            self.push_u8(TAG_ATOM_UTF8_EXT);
            self.push_u16_be(len as u16);
        }
        self.push_bytes(bytes);
    }

    /// Emit an integer term following OTP's canonical tag selection:
    /// - `0..=255`     -> `SMALL_INTEGER_EXT` (97)
    /// - fits in i32   -> `INTEGER_EXT` (98), even for values in 256..=MAX_I32
    ///   and MIN_I32..=-1
    /// - big int       -> `SMALL_BIG_EXT` (110) / `LARGE_BIG_EXT` (111)
    fn write_term(&mut self, term: &Term) {
        match term {
            Term::SmallInteger(v) => {
                self.push_u8(TAG_SMALL_INTEGER_EXT);
                self.push_u8(*v);
            }
            Term::Integer(v) => {
                self.push_u8(TAG_INTEGER_EXT);
                self.push_i32_be(*v);
            }
            Term::BigInt(b) => self.write_bigint(b),
            Term::Float(f) => {
                self.push_u8(TAG_NEW_FLOAT_EXT);
                self.push_u64_be(f.0.to_bits());
            }
            Term::Atom(a) => self.write_atom(a),
            Term::Tuple(elements) => self.write_tuple(elements),
            Term::Nil => self.push_u8(TAG_NIL_EXT),
            Term::List { elements, tail } => self.write_list(elements, tail.as_ref()),
            Term::Binary(bytes) => {
                self.push_u8(TAG_BINARY_EXT);
                self.push_u32_be(bytes.len() as u32);
                self.push_bytes(bytes);
            }
            Term::BitBinary(bb) => {
                self.push_u8(TAG_BIT_BINARY_EXT);
                self.push_u32_be(bb.bytes().len() as u32);
                self.push_u8(bb.bits_in_last_byte());
                self.push_bytes(bb.bytes());
            }
            Term::Map(pairs) => self.write_map(pairs),
            Term::NativeRecord(record) => self.write_native_record(record),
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
            Term::Export(e) => self.write_export(e),
            Term::NewFun(f) => self.write_new_fun(f),
            Term::AtomCacheRef(_) => {
                // AtomCacheRef is an unresolved distribution-layer reference.
                // The distribution layer must resolve it to an Atom before
                // encoding. Reaching this branch is an invariant violation.
                panic!("Term::AtomCacheRef must be resolved before encoding");
            }
        }
    }

    fn write_bigint(&mut self, b: &BigInt) {
        let n = b.digits.len();
        let sign_byte = match b.sign {
            Sign::Positive => 0u8,
            Sign::Negative => 1u8,
        };
        if n <= 255 {
            self.push_u8(TAG_SMALL_BIG_EXT);
            self.push_u8(n as u8);
        } else {
            self.push_u8(TAG_LARGE_BIG_EXT);
            self.push_u32_be(n as u32);
        }
        self.push_u8(sign_byte);
        self.push_bytes(&b.digits);
    }

    fn write_tuple(&mut self, elements: &[Term]) {
        let arity = elements.len();
        if arity < 256 {
            self.push_u8(TAG_SMALL_TUPLE_EXT);
            self.push_u8(arity as u8);
        } else {
            self.push_u8(TAG_LARGE_TUPLE_EXT);
            self.push_u32_be(arity as u32);
        }
        for elem in elements {
            self.write_term(elem);
        }
    }

    fn write_list(&mut self, elements: &[Term], tail: &Term) {
        // STRING_EXT heuristic: proper list (tail == Nil) of SmallIntegers
        // with length fitting in u16.
        let is_proper_nil = matches!(tail, Term::Nil);
        let all_small_ints = elements.iter().all(|e| matches!(e, Term::SmallInteger(_)));
        let len_fits_u16 = elements.len() <= u16::MAX as usize;

        if elements.is_empty() && is_proper_nil {
            self.push_u8(TAG_NIL_EXT);
            return;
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
        } else {
            // LIST_EXT: tag + u32 element count + elements + tail
            self.push_u8(TAG_LIST_EXT);
            self.push_u32_be(elements.len() as u32);
            for e in elements {
                self.write_term(e);
            }
            self.write_term(tail);
        }
    }

    fn write_map(&mut self, pairs: &[(Term, Term)]) {
        self.push_u8(TAG_MAP_EXT);
        self.push_u32_be(pairs.len() as u32);
        for (k, v) in pairs {
            self.write_term(k);
            self.write_term(v);
        }
    }

    fn write_native_record(&mut self, record: &crate::NativeRecord) {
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
        for (_, value) in &record.fields {
            self.write_term(value);
        }
    }

    fn write_export(&mut self, e: &Export) {
        self.push_u8(TAG_EXPORT_EXT);
        self.write_atom(&e.module);
        self.write_atom(&e.function);
        // Arity is a SMALL_INTEGER_EXT on the wire (per OTP spec and the decoder).
        self.push_u8(TAG_SMALL_INTEGER_EXT);
        self.push_u8(e.arity);
    }

    fn write_new_fun(&mut self, f: &NewFun) {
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
        // Free variables.
        for var in &f.free_vars {
            self.write_term(var);
        }

        // Patch the Size field: total bytes from the start of Size field to
        // the end of the fun, inclusive of the size field itself.
        // The NEW_FUN_EXT Size field is u32, so the body is capped at 4 GiB.
        let total = u32::try_from(self.out.len() - body_start)
            .expect("NEW_FUN_EXT body exceeds the 4 GiB u32 wire limit");
        let size_bytes = total.to_be_bytes();
        self.out[body_start..body_start + 4].copy_from_slice(&size_bytes);
    }

    /// Emit a `NEW_FUN_EXT` integer field (OldIndex, OldUniq). Picks the
    /// narrowest wire tag that fits: `SMALL_INTEGER_EXT` for `0..=255` and
    /// `INTEGER_EXT` for the rest of the i32 range. Mirrors OTP's encoder.
    fn write_integer_field(&mut self, v: i32) {
        if let Ok(b) = u8::try_from(v) {
            self.push_u8(TAG_SMALL_INTEGER_EXT);
            self.push_u8(b);
        } else {
            self.push_u8(TAG_INTEGER_EXT);
            self.out.extend_from_slice(&v.to_be_bytes());
        }
    }
}

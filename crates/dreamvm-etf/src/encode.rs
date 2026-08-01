//! Direct encoding from DREAM terms to ETF bytes.
//!
//! This path avoids an intermediate `erly_etf::Term`. Tag selection and wire
//! layout follow OTP's `erts/emulator/beam/external.c` `enc_term`; golden tests
//! cover the byte-level contract.

use dreamvm_term::{FunClosure, FunKind, Pid, Port, Ref, ReprView, Term, VmIdentityDomain};
use erly_etf::MinorVersion;
use erly_symbols::Atom as ErlAtom;
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};
use smallvec::SmallVec;

use crate::error::EtfError;

// ETF version prefix byte.
const VERSION_BYTE: u8 = 131;

// Tag constants -- the same wire values `erly_etf::encode` uses. Duplicated
// here (the format is a fixed standard) so the encoder is self-contained;
// `term_to_binary_otp_golden` pins them against OTP.
const TAG_RECORD_EXT: u8 = 67;
const TAG_BIT_BINARY_EXT: u8 = 77;
const TAG_NEW_FLOAT_EXT: u8 = 70;
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_INTEGER_EXT: u8 = 98;
const TAG_FLOAT_EXT: u8 = 99;
const TAG_ATOM_EXT: u8 = 100;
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
const TAG_LOCAL_EXT: u8 = 121;

/// Serialise a DREAM term to the 131-prefixed external term format under the
/// given `minor_version`, walking the term directly (no `erly_etf::Term` tree).
///
/// This is the implementation behind `term_to_binary` / `term_to_binary_opts`.
pub(crate) fn term_to_binary(
    term: &Term,
    minor_version: MinorVersion,
) -> Result<Vec<u8>, EtfError> {
    encode(term, minor_version, true)
}

/// Measure the direct encoding without publishing magic-reference payloads.
pub(crate) fn external_size(term: &Term, minor_version: MinorVersion) -> Result<usize, EtfError> {
    encode(term, minor_version, false).map(|bytes| bytes.len())
}

fn encode(
    term: &Term,
    minor_version: MinorVersion,
    save_magic_references: bool,
) -> Result<Vec<u8>, EtfError> {
    let mut out = Vec::new();
    out.push(VERSION_BYTE);
    let mut enc = Encoder {
        out: &mut out,
        minor_version,
        save_magic_references,
        local_domain: None,
    };
    enc.write_term(term)?;
    Ok(out)
}

pub(crate) fn term_to_binary_local(
    term: &Term,
    minor_version: MinorVersion,
    domain: &VmIdentityDomain,
) -> Result<Vec<u8>, EtfError> {
    encode_local(term, minor_version, domain, true)
}

pub(crate) fn external_size_local(
    term: &Term,
    minor_version: MinorVersion,
    domain: &VmIdentityDomain,
) -> Result<usize, EtfError> {
    encode_local(term, minor_version, domain, false).map(|bytes| bytes.len())
}

fn encode_local(
    term: &Term,
    minor_version: MinorVersion,
    domain: &VmIdentityDomain,
    save_magic_references: bool,
) -> Result<Vec<u8>, EtfError> {
    if !domain.accepts_local_identity() {
        return Err(EtfError::ForeignVmLocalIdentity);
    }
    let mut out = vec![VERSION_BYTE, TAG_LOCAL_EXT, 0, 0, 0, 0];
    let mut enc = Encoder {
        out: &mut out,
        minor_version,
        save_magic_references,
        local_domain: Some(domain),
    };
    enc.write_term(term)?;
    let hash = crate::block_hash::block_hash(&out[6..], domain.local_ext_seed());
    out[2..6].copy_from_slice(&hash.to_be_bytes());
    Ok(out)
}

struct Encoder<'a> {
    out: &'a mut Vec<u8>,
    minor_version: MinorVersion,
    save_magic_references: bool,
    local_domain: Option<&'a VmIdentityDomain>,
}

/// Work left by the direct encoder. Cursor frames visit compound children in
/// wire order without retaining every sibling, while the finish frame carries
/// the one piece of postorder state needed for `NEW_FUN_EXT`.
enum EncodeFrame<'term> {
    Term(&'term Term),
    Terms {
        terms: &'term [Term],
        index: usize,
    },
    Pairs {
        pairs: &'term [(Term, Term)],
        index: usize,
    },
    SortedHamtPairs {
        pairs: Vec<(&'term Term, &'term Term)>,
        index: usize,
    },
    ListElements {
        head: &'term Term,
        tail: &'term Term,
    },
    RecordValues {
        fields: &'term [(dreamvm_term::AtomIndex, Term)],
        index: usize,
    },
    FinishNewFun {
        body_start: usize,
    },
}

type EncodeWorklist<'term> = SmallVec<[EncodeFrame<'term>; 16]>;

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
    fn push_bytes(&mut self, v: &[u8]) {
        self.out.extend_from_slice(v);
    }

    /// Encode one complete term without placing wire nesting on the native
    /// stack. Compound cursors schedule their current child after their own
    /// continuation because the worklist is LIFO; visitation therefore remains
    /// preorder and left-to-right, exactly matching the recursive traversal.
    fn write_term(&mut self, term: &Term) -> Result<(), EtfError> {
        let mut pending = EncodeWorklist::new();
        pending.push(EncodeFrame::Term(term));
        while let Some(frame) = pending.pop() {
            match frame {
                EncodeFrame::Term(term) => self.write_one(term, &mut pending)?,
                EncodeFrame::Terms { terms, index } => {
                    if let Some(term) = terms.get(index) {
                        pending.push(EncodeFrame::Terms {
                            terms,
                            index: index + 1,
                        });
                        pending.push(EncodeFrame::Term(term));
                    }
                }
                EncodeFrame::Pairs { pairs, index } => {
                    if let Some((key, value)) = pairs.get(index) {
                        pending.push(EncodeFrame::Pairs {
                            pairs,
                            index: index + 1,
                        });
                        pending.push(EncodeFrame::Term(value));
                        pending.push(EncodeFrame::Term(key));
                    }
                }
                EncodeFrame::SortedHamtPairs { pairs, index } => {
                    if let Some(&(key, value)) = pairs.get(index) {
                        pending.push(EncodeFrame::SortedHamtPairs {
                            pairs,
                            index: index + 1,
                        });
                        pending.push(EncodeFrame::Term(value));
                        pending.push(EncodeFrame::Term(key));
                    }
                }
                EncodeFrame::ListElements { head, tail } => {
                    match tail.view() {
                        ReprView::Cons(next_head, next_tail) => {
                            pending.push(EncodeFrame::ListElements {
                                head: next_head,
                                tail: next_tail,
                            });
                        }
                        _ => pending.push(EncodeFrame::Term(tail)),
                    }
                    pending.push(EncodeFrame::Term(head));
                }
                EncodeFrame::RecordValues { fields, index } => {
                    if let Some((_, value)) = fields.get(index) {
                        pending.push(EncodeFrame::RecordValues {
                            fields,
                            index: index + 1,
                        });
                        pending.push(EncodeFrame::Term(value));
                    }
                }
                EncodeFrame::FinishNewFun { body_start } => {
                    let total = wire_u32(self.out.len() - body_start, "NEW_FUN_EXT body length")?;
                    self.out[body_start..body_start + 4].copy_from_slice(&total.to_be_bytes());
                }
            }
        }
        Ok(())
    }

    /// The central per-term dispatch. Combines `dream_to_etf_inner`'s
    /// tag-selection with `erly_etf::encode`'s byte emission while scheduling
    /// rather than recursively encoding compound children.
    fn write_one<'term>(
        &mut self,
        term: &'term Term,
        pending: &mut EncodeWorklist<'term>,
    ) -> Result<(), EtfError> {
        match term.view() {
            ReprView::Nil => self.push_u8(TAG_NIL_EXT),

            // OTP integer tag selection (external.c SMALL_DEF): `0..=255` ->
            // SMALL_INTEGER_EXT, the rest of sint32 -> INTEGER_EXT, anything
            // wider than i32 -> bignum. Order matters: the 0..=255 window is a
            // subset of the i32 range and takes the narrower tag.
            ReprView::Int(v) => {
                if (0..=255).contains(&v) {
                    self.push_u8(TAG_SMALL_INTEGER_EXT);
                    self.push_u8(v as u8);
                } else if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
                    self.push_u8(TAG_INTEGER_EXT);
                    self.push_bytes(&(v as i32).to_be_bytes());
                } else {
                    self.write_bigint(&NumBigInt::from(v))?;
                }
            }

            ReprView::BigInt(n) => self.write_bigint(n)?,

            // NEW_FLOAT_EXT (mv1/mv2) or legacy FLOAT_EXT (mv0). Non-finite
            // floats are not ETF-encodable (OTP never emits NaN/Inf); reject
            // them exactly as `EtfFloat::try_from` did on the old path.
            ReprView::Float(f) => {
                if !f.is_finite() {
                    return Err(EtfError::UnsupportedTermShape {
                        reason: "non-finite float cannot be encoded in ETF",
                    });
                }
                if self.minor_version == MinorVersion::V0 {
                    self.write_float_ext(f);
                } else {
                    self.push_u8(TAG_NEW_FLOAT_EXT);
                    self.push_u64_be(f.to_bits());
                }
            }

            // The canonical `AtomIndex` carries its name (ADR 0004); no table.
            ReprView::Atom(idx) => self.write_atom(idx.atom()),

            ReprView::Pid(pid) => self.write_pid(pid)?,

            ReprView::Port(port) => self.write_port(port)?,

            ReprView::Ref(r) => {
                if self.save_magic_references
                    && let Some(payload) = term.magic_payload()
                {
                    payload.save_reference(r)?;
                }
                self.write_ref(r)?;
            }

            ReprView::Tuple(elems) => {
                let arity = elems.len();
                if arity < 256 {
                    self.push_u8(TAG_SMALL_TUPLE_EXT);
                    self.push_u8(arity as u8);
                } else {
                    self.push_u8(TAG_LARGE_TUPLE_EXT);
                    self.push_u32_be(wire_u32(arity, "tuple arity")?);
                }
                pending.push(EncodeFrame::Terms {
                    terms: elems,
                    index: 0,
                });
            }

            ReprView::Cons(head, tail) => self.write_list(head, tail, pending)?,

            ReprView::Binary(bytes) => {
                self.push_u8(TAG_BINARY_EXT);
                self.push_u32_be(wire_u32(bytes.len(), "binary length")?);
                self.push_bytes(bytes);
            }

            // BIT_BINARY_EXT (77). `to_canonical_bytes` yields the offset-0
            // buffer + tail-bit count OTP stores; the canonical-repr invariant
            // guarantees a BitBinary is never byte-aligned, so `tail_bits` is
            // always in 1..=7 here.
            ReprView::BitBinary(bb) => {
                let (bytes, tail_bits) = bb.to_canonical_bytes();
                self.push_u8(TAG_BIT_BINARY_EXT);
                self.push_u32_be(wire_u32(bytes.len(), "bitstring length")?);
                self.push_u8(tail_bits);
                self.push_bytes(&bytes);
            }

            // MAP_EXT (116). DREAM stores small maps sorted (term order); the
            // HAMT is unordered, so its arm sorts to the same canonical order.
            // This equals OTP's `[deterministic]` output (the only reproducible
            // map order); see docs/perf/runs/etf-map-order-parity-2026-07-10.md.
            ReprView::Map(sm) => {
                self.push_u8(TAG_MAP_EXT);
                self.push_u32_be(wire_u32(sm.iter().len(), "map arity")?);
                pending.push(EncodeFrame::Pairs {
                    pairs: sm.as_slice(),
                    index: 0,
                });
            }
            ReprView::HamtMap(hamt) => {
                let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
                pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                self.push_u8(TAG_MAP_EXT);
                self.push_u32_be(wire_u32(pairs.len(), "map arity")?);
                pending.push(EncodeFrame::SortedHamtPairs { pairs, index: 0 });
            }

            ReprView::Fun(closure) => self.write_fun(closure, pending)?,

            ReprView::NativeRecord(rec) => {
                self.push_u8(TAG_RECORD_EXT);
                self.push_u32_be(u32::try_from(rec.fields.len()).map_err(|_| {
                    EtfError::UnsupportedTermShape {
                        reason: "RECORD_EXT field count exceeds u32",
                    }
                })?);
                self.push_u8(u8::from(rec.is_exported));
                self.write_atom(rec.module.atom());
                self.write_atom(rec.name.atom());
                for (name, _) in &rec.fields {
                    self.write_atom(name.atom());
                }
                pending.push(EncodeFrame::RecordValues {
                    fields: &rec.fields,
                    index: 0,
                });
            }

            // Internal / non-serialisable shapes: reject with the same reasons
            // the old `dream_to_etf_inner` path produced.
            ReprView::Resource(_) => {
                return Err(EtfError::UnsupportedTermShape {
                    reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
                });
            }
            ReprView::NonValue => {
                return Err(EtfError::UnsupportedTermShape {
                    reason: "NonValue sentinel must never be serialised",
                });
            }
            ReprView::MatchContext(_) => {
                return Err(EtfError::UnsupportedTermShape {
                    reason: "binary match context must never be serialised",
                });
            }
        }
        Ok(())
    }

    /// Emit a list. A proper list whose elements are all `0..=255` integers
    /// and whose length fits `u16` takes the compact `STRING_EXT` form, exactly
    /// as OTP's encoder (and the old `dream_to_etf` + `write_list` path) does;
    /// everything else is `LIST_EXT`.
    ///
    /// The `STRING_EXT`-vs-`LIST_EXT` decision needs the element count and the
    /// "all small bytes" predicate up front (both are emitted before the
    /// elements), so this makes one cheap pointer-chase pass to compute them and
    /// a second to emit -- no `Vec` of elements is materialised. The predicate
    /// pass short-circuits at the first non-byte element, so the common
    /// non-string list pays only until its first wide/compound element.
    fn write_list<'term>(
        &mut self,
        head: &'term Term,
        tail: &'term Term,
        pending: &mut EncodeWorklist<'term>,
    ) -> Result<(), EtfError> {
        let (count, all_bytes, final_tail) = list_stats(head, tail);
        let is_proper_nil = matches!(final_tail.view(), ReprView::Nil);

        if is_proper_nil && all_bytes && count <= u16::MAX as usize {
            self.push_u8(TAG_STRING_EXT);
            self.push_u16_be(count as u16);
            self.for_each_element(head, tail, |enc, e| {
                // `all_bytes` guarantees every element is Int(0..=255).
                if let ReprView::Int(v) = e.view() {
                    enc.push_u8(v as u8);
                }
                Ok(())
            })?;
        } else {
            self.push_u8(TAG_LIST_EXT);
            self.push_u32_be(wire_u32(count, "list length")?);
            pending.push(EncodeFrame::ListElements { head, tail });
        }
        Ok(())
    }

    /// Apply `f` to every element of the cons chain rooted at `(head, tail)`,
    /// stopping at the first non-cons tail. The tail itself is not visited.
    fn for_each_element(
        &mut self,
        head: &Term,
        tail: &Term,
        mut f: impl FnMut(&mut Self, &Term) -> Result<(), EtfError>,
    ) -> Result<(), EtfError> {
        f(self, head)?;
        let mut cur = tail;
        while let ReprView::Cons(h, t) = cur.view() {
            f(self, h)?;
            cur = t;
        }
        Ok(())
    }

    /// SMALL_BIG_EXT (110) if the little-endian magnitude fits in `u8` digits,
    /// else LARGE_BIG_EXT (111); body is sign byte + LE base-256 digits. Mirrors
    /// `conv::bigint_to_etf` + `erly_etf::encode::write_bigint`.
    fn write_bigint(&mut self, n: &NumBigInt) -> Result<(), EtfError> {
        let (sign, digits) = n.to_bytes_le();
        let sign_byte = match sign {
            NumSign::Minus => 1u8,
            NumSign::Plus | NumSign::NoSign => 0u8,
        };
        let len = digits.len();
        if len <= 255 {
            self.push_u8(TAG_SMALL_BIG_EXT);
            self.push_u8(len as u8);
        } else {
            self.push_u8(TAG_LARGE_BIG_EXT);
            self.push_u32_be(wire_u32(len, "bignum digit count")?);
        }
        self.push_u8(sign_byte);
        self.push_bytes(&digits);
        Ok(())
    }

    /// Emit an atom, picking the tag per the active `minor_version`. Lifted
    /// verbatim from `erly_etf::encode::Encoder::{write_atom, write_atom_utf8}`.
    fn write_atom(&mut self, atom: &ErlAtom) {
        if self.minor_version == MinorVersion::V2 {
            self.write_atom_utf8(atom);
            return;
        }
        // mv0 / mv1: latin-1 ATOM_EXT when representable, else UTF-8.
        let s = atom.as_str();
        let latin1_len = s.chars().count();
        let is_latin1 = s.chars().all(|c| (c as u32) <= 0xFF);
        if is_latin1 && latin1_len <= 255 {
            self.push_u8(TAG_ATOM_EXT);
            self.push_u16_be(latin1_len as u16);
            for c in s.chars() {
                self.push_u8(c as u8);
            }
        } else {
            self.write_atom_utf8(atom);
        }
    }

    fn write_atom_utf8(&mut self, atom: &ErlAtom) {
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

    fn write_pid(&mut self, pid: &Pid) -> Result<(), EtfError> {
        self.push_u8(TAG_NEW_PID_EXT);
        if let Some(domain) = self.local_domain {
            if let Some((id, serial)) = pid.local_parts(domain) {
                self.push_u8(TAG_NIL_EXT);
                self.push_u32_be(id);
                self.push_u32_be(serial);
                self.push_u32_be(0);
                return Ok(());
            }
            if pid.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        pid.with_erly_parts(|node, id, serial, creation| {
            self.write_atom(node);
            self.push_u32_be(id);
            self.push_u32_be(serial);
            self.push_u32_be(creation);
        });
        Ok(())
    }

    fn write_port(&mut self, port: &Port) -> Result<(), EtfError> {
        self.push_u8(TAG_V4_PORT_EXT);
        if let Some(domain) = self.local_domain {
            if let Some(id) = port.local_parts(domain) {
                self.push_u8(TAG_NIL_EXT);
                self.push_u64_be(id);
                self.push_u32_be(0);
                return Ok(());
            }
            if port.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        port.with_erly_parts(|node, id, creation| {
            self.write_atom(node);
            self.push_u64_be(id);
            self.push_u32_be(creation);
        });
        Ok(())
    }

    fn write_ref(&mut self, reference: &Ref) -> Result<(), EtfError> {
        self.push_u8(TAG_NEWER_REFERENCE_EXT);
        self.push_u16_be(reference.ids().len() as u16);
        if let Some(domain) = self.local_domain {
            if let Some(ids) = reference.local_parts(domain) {
                self.push_u8(TAG_NIL_EXT);
                self.push_u32_be(0);
                for &word in ids {
                    self.push_u32_be(word);
                }
                return Ok(());
            }
            if reference.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        reference.with_erly_parts(|node, creation, ids| {
            self.write_atom(node);
            self.push_u32_be(creation);
            for &word in ids {
                self.push_u32_be(word);
            }
        });
        Ok(())
    }

    /// Legacy FLOAT_EXT (99, mv0 only): a fixed 31-byte C `"%.20e"` field,
    /// zero-padded. Mirrors `erly_etf::encode::Encoder::write_float_ext`.
    fn write_float_ext(&mut self, f: f64) {
        let s = format_c_double_e20(f);
        debug_assert!(s.len() <= 31, "FLOAT_EXT field overflow: {s:?}");
        let start = self.out.len();
        self.push_u8(TAG_FLOAT_EXT);
        self.push_bytes(s.as_bytes());
        self.out.resize(start + 1 + 31, 0);
    }

    /// EXPORT_EXT (113) for an external `fun M:F/A`; NEW_FUN_EXT (112) for a
    /// local closure. Mirrors `conv::fun_to_etf` + `erly_etf::encode`'s fun
    /// emission, including the NEW_FUN_EXT size back-patch.
    fn write_fun<'term>(
        &mut self,
        closure: &'term FunClosure,
        pending: &mut EncodeWorklist<'term>,
    ) -> Result<(), EtfError> {
        match closure.kind {
            FunKind::External => {
                self.push_u8(TAG_EXPORT_EXT);
                self.write_atom(closure.module.atom());
                self.write_atom(closure.function.atom());
                self.write_nonnegative_u32_field(closure.arity);
            }
            FunKind::Local => {
                let arity =
                    u8::try_from(closure.arity).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "local fun arity exceeds the 255 NEW_FUN_EXT wire limit",
                    })?;
                let uniq = closure
                    .new_uniq
                    .as_ref()
                    .ok_or(EtfError::UnsupportedTermShape {
                        reason: "local fun cannot be ETF-encoded without its 16-byte MD5 uniq",
                    })?;
                let creator = closure
                    .creator
                    .as_ref()
                    .ok_or(EtfError::UnsupportedTermShape {
                        reason: "local fun cannot be ETF-encoded without its creator pid",
                    })?;
                let old_index = i32::try_from(closure.index).unwrap_or(0);
                let old_uniq = closure.old_uniq as i32;
                // OTP's `decoded_size` rejects `num_free > MAX_ARG` (255,
                // `erl_vm.h`), and DREAM's own decoder enforces the same cap.
                // Emitting a wider environment would produce bytes no BEAM
                // node -- including this one -- can read back.
                let num_free = u32::try_from(closure.env.len())
                    .ok()
                    .filter(|count| *count <= 255)
                    .ok_or(EtfError::WireLimitExceeded {
                        field: "NEW_FUN_EXT num_free",
                        value: closure.env.len() as u64,
                        max: 255,
                    })?;

                self.push_u8(TAG_NEW_FUN_EXT);
                // Size field: total bytes from here to the end, patched below.
                let body_start = self.out.len();
                self.push_u32_be(0);

                self.push_u8(arity);
                self.push_bytes(&**uniq);
                self.push_u32_be(closure.index);
                self.push_u32_be(num_free);
                self.write_atom(closure.module.atom());
                self.write_integer_field(old_index);
                self.write_integer_field(old_uniq);
                self.write_pid(&creator.init_process())?;
                pending.push(EncodeFrame::FinishNewFun { body_start });
                pending.push(EncodeFrame::Terms {
                    terms: &closure.env,
                    index: 0,
                });
            }
        }
        Ok(())
    }

    /// A NEW_FUN_EXT integer field (OldIndex / OldUniq): SMALL_INTEGER_EXT for
    /// `0..=255`, INTEGER_EXT otherwise. Mirrors OTP's encoder.
    fn write_integer_field(&mut self, v: i32) {
        if let Ok(b) = u8::try_from(v) {
            self.push_u8(TAG_SMALL_INTEGER_EXT);
            self.push_u8(b);
        } else {
            self.push_u8(TAG_INTEGER_EXT);
            self.push_bytes(&v.to_be_bytes());
        }
    }

    /// Canonical nonnegative ETF integer used by EXPORT_EXT arity. Unlike
    /// NEW_FUN_EXT's byte field, OTP accepts the complete Uint range here.
    fn write_nonnegative_u32_field(&mut self, value: u32) {
        if let Ok(byte) = u8::try_from(value) {
            self.push_u8(TAG_SMALL_INTEGER_EXT);
            self.push_u8(byte);
        } else if let Ok(integer) = i32::try_from(value) {
            self.push_u8(TAG_INTEGER_EXT);
            self.push_bytes(&integer.to_be_bytes());
        } else {
            let bytes = value.to_le_bytes();
            let len = bytes
                .iter()
                .rposition(|byte| *byte != 0)
                .map_or(0, |index| index + 1);
            self.push_u8(TAG_SMALL_BIG_EXT);
            self.push_u8(len as u8);
            self.push_u8(0);
            self.push_bytes(&bytes[..len]);
        }
    }
}

fn wire_u32(value: usize, field: &'static str) -> Result<u32, EtfError> {
    u32::try_from(value).map_err(|_| EtfError::WireLimitExceeded {
        field,
        value: value as u64,
        max: u64::from(u32::MAX),
    })
}

/// Walk the cons chain rooted at `(head, tail)` once, returning the element
/// count, whether every element is a `0..=255` integer (the `STRING_EXT`
/// predicate), and the final non-cons tail. The predicate short-circuits: once
/// a non-byte element is seen it stays `false`, but the walk continues so the
/// count and tail are always exact.
fn list_stats<'a>(head: &'a Term, tail: &'a Term) -> (usize, bool, &'a Term) {
    let is_byte = |t: &Term| matches!(t.view(), ReprView::Int(v) if (0..=255).contains(&v));
    let mut count = 1usize;
    let mut all_bytes = is_byte(head);
    let mut cur = tail;
    while let ReprView::Cons(h, t) = cur.view() {
        count += 1;
        all_bytes &= is_byte(h);
        cur = t;
    }
    (count, all_bytes, cur)
}

/// Format a finite `f64` the way C's `printf("%.20e", f)` does (the FLOAT_EXT
/// field format). Lifted from `erly_etf::encode::format_c_double_e20`.
fn format_c_double_e20(f: f64) -> String {
    let rust = format!("{f:.20e}");
    let (mantissa, exp) = rust
        .split_once('e')
        .expect("{:e} formatting always contains an 'e'");
    let (sign, digits) = match exp.strip_prefix('-') {
        Some(rest) => ('-', rest),
        None => ('+', exp.strip_prefix('+').unwrap_or(exp)),
    };
    format!("{mantissa}e{sign}{digits:0>2}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::sync::Arc;

    use dreamvm_term::{
        AtomIndex, BinaryMatchContext, ErasedResource, NativeRecord, Pid as DreamPid, ResourceRef,
    };

    const DEEP: usize = 50_000;

    fn atom_index(name: &str) -> AtomIndex {
        AtomIndex::pack(name.parse().expect("valid test atom"), 0, 0)
    }

    fn atom(name: &str) -> Term {
        Term::from(atom_index(name))
    }

    fn creator() -> DreamPid {
        DreamPid::external(erly_symbols::Pid::new(
            "nonode@nohost".parse().expect("valid node atom"),
            7,
            0,
            0,
        ))
    }

    fn local_fun(env: Vec<Term>) -> Term {
        Term::fun(FunClosure {
            module: atom_index("encoder_test"),
            function: atom_index("nested"),
            arity: 0,
            fun_label: 0,
            env,
            index: 3,
            old_uniq: 4,
            new_uniq: Some(Box::new([0x5a; 16])),
            kind: FunKind::Local,
            creator: Some(creator()),
        })
    }

    fn nested_tuple(mut value: Term, depth: usize) -> Term {
        for _ in 0..depth {
            value = Term::tuple(vec![value]);
        }
        value
    }

    fn encode_on_small_stack(name: &str, build: impl FnOnce() -> Term + Send + 'static) {
        std::thread::Builder::new()
            .name(name.into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let term = build();
                let encoded = term_to_binary(&term, MinorVersion::V2)
                    .expect("deep term must encode without using native-stack recursion");
                assert_eq!(encoded[0], VERSION_BYTE);
                assert!(encoded.len() > DEEP);
            })
            .expect("spawn deep encoder test")
            .join()
            .expect("deep encoder must not overflow its 128 KiB native stack");
    }

    fn unsupported_reason(term: &Term) -> &'static str {
        match term_to_binary(term, MinorVersion::V2).expect_err("term must be rejected") {
            EtfError::UnsupportedTermShape { reason } => reason,
            other => panic!("expected UnsupportedTermShape, got {other:?}"),
        }
    }

    /// OTP's `decoded_size` rejects `NEW_FUN_EXT` with `num_free > MAX_ARG`
    /// (255, `erl_vm.h`), and DREAM's own decoder enforces the same cap, so the
    /// encoder must refuse rather than emit bytes nothing can read back.
    #[test]
    fn local_fun_environment_is_bounded_by_the_new_fun_ext_max_arg() {
        assert!(term_to_binary(&local_fun(vec![atom("x"); 255]), MinorVersion::V2).is_ok());
        assert!(matches!(
            term_to_binary(&local_fun(vec![atom("x"); 256]), MinorVersion::V2),
            Err(EtfError::WireLimitExceeded {
                field: "NEW_FUN_EXT num_free",
                value: 256,
                max: 255,
            })
        ));
    }

    #[test]
    fn oversized_wire_count_is_an_error() {
        let value = usize::try_from(u64::from(u32::MAX) + 1).unwrap();
        assert!(matches!(
            wire_u32(value, "test field"),
            Err(EtfError::WireLimitExceeded {
                field: "test field",
                ..
            })
        ));
    }

    #[test]
    fn shallow_preorder_bytes_are_exact() {
        let term = Term::tuple(vec![
            Term::int(1),
            Term::tuple(vec![Term::int(2), Term::int(3)]),
            Term::cons(Term::int(300), atom("tail")),
            Term::map_from_pairs(vec![
                (Term::int(2), Term::int(20)),
                (Term::int(1), Term::int(10)),
            ]),
        ]);

        assert_eq!(
            term_to_binary(&term, MinorVersion::V2).unwrap(),
            [
                131, 104, 4, // tuple/4
                97, 1, // first sibling
                104, 2, 97, 2, 97, 3, // nested tuple, left to right
                108, 0, 0, 0, 1, 98, 0, 0, 1, 44, 119, 4, b't', b'a', b'i', b'l', 116, 0, 0, 0, 2,
                97, 1, 97, 10, 97, 2, 97, 20,
            ]
        );
    }

    #[test]
    fn hamt_pair_order_remains_deterministic() {
        let pairs: Vec<_> = (0..40)
            .map(|key| (Term::int(key), Term::int(key + 100)))
            .collect();
        let forward = Term::map_from_pairs(pairs.clone());
        let reversed = Term::map_from_pairs(pairs.into_iter().rev().collect());

        assert!(matches!(forward.view(), ReprView::HamtMap(_)));
        assert_eq!(
            term_to_binary(&forward, MinorVersion::V2).unwrap(),
            term_to_binary(&reversed, MinorVersion::V2).unwrap()
        );
    }

    #[test]
    fn deep_compounds_encode_on_a_small_native_stack() {
        encode_on_small_stack("etf-encode-deep-tuple", || nested_tuple(Term::int(0), DEEP));
        encode_on_small_stack("etf-encode-deep-list-head", || {
            let mut value = Term::int(256);
            for _ in 0..DEEP {
                value = Term::cons(value, Term::nil());
            }
            value
        });
        encode_on_small_stack("etf-encode-deep-improper-tail", || {
            let mut value = Term::int(256);
            for _ in 0..DEEP {
                value = Term::cons(Term::int(256), Term::tuple(vec![value]));
            }
            value
        });
        encode_on_small_stack("etf-encode-deep-map-value", || {
            let mut value = Term::int(0);
            for _ in 0..DEEP {
                value = Term::map_from_pairs(vec![(Term::int(0), value)]);
            }
            value
        });
        encode_on_small_stack("etf-encode-deep-fun-env", || {
            let mut value = Term::int(0);
            for _ in 0..DEEP {
                value = local_fun(vec![value]);
            }
            value
        });
        encode_on_small_stack("etf-encode-deep-record", || {
            let mut value = Term::int(0);
            for _ in 0..DEEP {
                value = Term::native_record(NativeRecord {
                    module: atom_index("encoder_test"),
                    name: atom_index("wrapper"),
                    is_exported: true,
                    fields: vec![(atom_index("value"), value)],
                });
            }
            value
        });
    }

    #[test]
    fn new_fun_size_is_patched_after_its_environment() {
        let term = local_fun(vec![
            Term::tuple(vec![Term::int(1), Term::int(2)]),
            local_fun(vec![Term::int(3)]),
        ]);
        let encoded = term_to_binary(&term, MinorVersion::V2).unwrap();
        assert_eq!(&encoded[..2], &[VERSION_BYTE, TAG_NEW_FUN_EXT]);
        let declared = u32::from_be_bytes(encoded[2..6].try_into().unwrap()) as usize;

        // NEW_FUN_EXT's size counts its own four-byte size field through the
        // end of every environment child.
        assert_eq!(declared, encoded.len() - 2);
    }

    #[test]
    fn new_fun_wire_creator_is_the_init_pid() {
        let encoded = term_to_binary(&local_fun(Vec::new()), MinorVersion::V2).unwrap();
        let erly_etf::Term::NewFun(ref fun) =
            erly_etf::decode_with_prefix(&encoded).expect("decode NEW_FUN_EXT")
        else {
            panic!("local fun must encode as NEW_FUN_EXT");
        };

        // OTP 29 external.c enc_term writes `erts_init_process_id` here,
        // regardless of the process that formed the closure.
        assert_eq!(fun.pid.id(), 0);
        assert_eq!(fun.pid.serial(), 0);
        assert_eq!(fun.pid.node().as_str(), "nonode@nohost");
        assert_eq!(fun.pid.creation(), 0);
    }

    #[test]
    fn deep_errors_and_later_siblings_keep_preorder_precedence() {
        std::thread::Builder::new()
            .name("etf-encode-deep-errors".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                let invalid_first = Term::tuple(vec![
                    nested_tuple(Term::NON_VALUE, DEEP),
                    Term::match_context(BinaryMatchContext::from_bytes(Arc::from([0u8]))),
                ]);
                assert_eq!(
                    unsupported_reason(&invalid_first),
                    "NonValue sentinel must never be serialised"
                );

                let invalid_later = Term::tuple(vec![
                    nested_tuple(Term::int(0), DEEP),
                    Term::match_context(BinaryMatchContext::from_bytes(Arc::from([0u8]))),
                    Term::NON_VALUE,
                ]);
                assert_eq!(
                    unsupported_reason(&invalid_later),
                    "binary match context must never be serialised"
                );
            })
            .expect("spawn deep encoder error-order test")
            .join()
            .expect("deep error traversal must not overflow its native stack");
    }

    struct TestResource;

    impl ErasedResource for TestResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn invalid_leaf_and_local_fun_errors_are_unchanged() {
        let resource = Term::resource(ResourceRef::from_erased(
            Arc::new(TestResource),
            "TestResource",
        ));
        assert_eq!(
            unsupported_reason(&resource),
            "Resource terms are not ETF-serialisable (OTP: not distributable)"
        );
        assert_eq!(
            unsupported_reason(&Term::NON_VALUE),
            "NonValue sentinel must never be serialised"
        );
        assert_eq!(
            unsupported_reason(&Term::match_context(BinaryMatchContext::from_bytes(
                Arc::from([0u8]),
            ))),
            "binary match context must never be serialised"
        );

        let mut closure = match local_fun(Vec::new()).into_repr_owned() {
            dreamvm_term::ReprOwned::Fun(closure) => closure,
            _ => unreachable!("local_fun constructs a fun"),
        };
        closure.arity = 256;
        assert_eq!(
            unsupported_reason(&Term::fun(closure.clone())),
            "local fun arity exceeds the 255 NEW_FUN_EXT wire limit"
        );
        closure.arity = 0;
        closure.new_uniq = None;
        assert_eq!(
            unsupported_reason(&Term::fun(closure.clone())),
            "local fun cannot be ETF-encoded without its 16-byte MD5 uniq"
        );
        closure.new_uniq = Some(Box::new([0x5a; 16]));
        closure.creator = None;
        assert_eq!(
            unsupported_reason(&Term::fun(closure)),
            "local fun cannot be ETF-encoded without its creator pid"
        );
    }
}

//! Term-native ETF encoding: `dreamvm_term::Term` -> bytes, directly.
//!
//! This is the encode half of the `term_to_binary` codec. It walks a DREAM
//! [`Term`] via [`ReprView`] and appends the external-term-format bytes to a
//! caller buffer in a single pass, with **no intermediate `erly_etf::Term`
//! tree**.
//!
//! # Why this exists (and why it is not `dream_to_etf` + erly-etf's encoder)
//!
//! The original `term_to_binary` path was `dream_to_etf_unindexed(term)` (build
//! a full `erly_etf::Term` tree) followed by `erly_etf::encode_with_prefix`
//! (walk that tree, emit bytes). An `fp` profile of the `subsys_etf` perf row
//! (`docs/perf/runs/etf-term-native-codec-2026-07-10.md`) attributed ~17% of
//! the run to building that tree and ~5.9% to dropping it, against only ~3.4%
//! for the actual byte emission: the intermediate tree, not the encoding,
//! dominated. This module fuses the two walks so a tuple/list/map is never
//! materialised as a second `Vec`/`Box` before it is serialised, and a binary
//! is copied once (into the output) instead of twice (into the tree, then out).
//!
//! The `dream_to_etf` conversion still exists in [`crate::conv`]: the
//! distribution layer needs the `erly_etf::Term` shape (it resolves node-local
//! atoms and atom-cache refs against the tree before framing). This module is
//! used **only** by the `term_to_binary` / `term_to_binary_opts` entry points,
//! which have no such need.
//!
//! # Byte-for-byte equivalence
//!
//! The emitted bytes are identical to the old path for every term class. The
//! tag-selection rules are lifted verbatim from `dream_to_etf_inner`
//! (`SMALL_INTEGER_EXT` for `0..=255`, `INTEGER_EXT` for the rest of `i32`,
//! bignum otherwise; the `STRING_EXT` heuristic for a proper list of small
//! bytes; `V4_PORT_EXT` / `NEW_PID_EXT` / `NEWER_REFERENCE_EXT` identity tags;
//! `deterministic` term-sorted map order) and the byte layout is lifted from
//! `erly_etf::encode`. The `term_to_binary_otp_golden` battery is the gate.
//!
//! OTP source for every tag: `erts/emulator/beam/external.c` `enc_term`.

use dreamvm_term::{FunClosure, FunKind, ReprView, Term};
use erly_etf::MinorVersion;
use erly_symbols::Atom as ErlAtom;
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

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

/// Serialise a DREAM term to the 131-prefixed external term format under the
/// given `minor_version`, walking the term directly (no `erly_etf::Term` tree).
///
/// This is the implementation behind `term_to_binary` / `term_to_binary_opts`.
pub(crate) fn term_to_binary(
    term: &Term,
    minor_version: MinorVersion,
) -> Result<Vec<u8>, EtfError> {
    let mut out = Vec::new();
    out.push(VERSION_BYTE);
    let mut enc = Encoder {
        out: &mut out,
        minor_version,
    };
    enc.write_term(term)?;
    Ok(out)
}

struct Encoder<'a> {
    out: &'a mut Vec<u8>,
    minor_version: MinorVersion,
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
    fn push_bytes(&mut self, v: &[u8]) {
        self.out.extend_from_slice(v);
    }

    /// The central per-term dispatch. Combines `dream_to_etf_inner`'s
    /// tag-selection with `erly_etf::encode`'s byte emission.
    fn write_term(&mut self, term: &Term) -> Result<(), EtfError> {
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
                    self.write_bigint(&NumBigInt::from(v));
                }
            }

            ReprView::BigInt(n) => self.write_bigint(n),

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

            ReprView::Pid(p) => {
                let pid = p.inner();
                self.push_u8(TAG_NEW_PID_EXT);
                self.write_atom(pid.node());
                self.push_u32_be(pid.id());
                self.push_u32_be(pid.serial());
                self.push_u32_be(pid.creation());
            }

            ReprView::Port(p) => {
                let port = p.inner();
                self.push_u8(TAG_V4_PORT_EXT);
                self.write_atom(port.node());
                self.push_u64_be(port.id());
                self.push_u32_be(port.creation());
            }

            ReprView::Ref(r) => {
                let r = r.inner();
                let ids = r.ids();
                self.push_u8(TAG_NEWER_REFERENCE_EXT);
                self.push_u16_be(ids.len() as u16);
                self.write_atom(r.node());
                self.push_u32_be(r.creation());
                for &word in ids {
                    self.push_u32_be(word);
                }
            }

            ReprView::Tuple(elems) => {
                let arity = elems.len();
                if arity < 256 {
                    self.push_u8(TAG_SMALL_TUPLE_EXT);
                    self.push_u8(arity as u8);
                } else {
                    self.push_u8(TAG_LARGE_TUPLE_EXT);
                    self.push_u32_be(arity as u32);
                }
                for elem in elems {
                    self.write_term(elem)?;
                }
            }

            ReprView::Cons(head, tail) => self.write_list(head, tail)?,

            ReprView::Binary(bytes) => {
                self.push_u8(TAG_BINARY_EXT);
                self.push_u32_be(bytes.len() as u32);
                self.push_bytes(bytes);
            }

            // BIT_BINARY_EXT (77). `to_canonical_bytes` yields the offset-0
            // buffer + tail-bit count OTP stores; the canonical-repr invariant
            // guarantees a BitBinary is never byte-aligned, so `tail_bits` is
            // always in 1..=7 here.
            ReprView::BitBinary(bb) => {
                let (bytes, tail_bits) = bb.to_canonical_bytes();
                self.push_u8(TAG_BIT_BINARY_EXT);
                self.push_u32_be(bytes.len() as u32);
                self.push_u8(tail_bits);
                self.push_bytes(&bytes);
            }

            // MAP_EXT (116). DREAM stores small maps sorted (term order); the
            // HAMT is unordered, so its arm sorts to the same canonical order.
            // This equals OTP's `[deterministic]` output (the only reproducible
            // map order); see docs/perf/runs/etf-map-order-parity-2026-07-10.md.
            ReprView::Map(sm) => {
                self.push_u8(TAG_MAP_EXT);
                self.push_u32_be(sm.iter().len() as u32);
                for (k, v) in sm.iter() {
                    self.write_term(k)?;
                    self.write_term(v)?;
                }
            }
            ReprView::HamtMap(hamt) => {
                let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
                pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
                self.push_u8(TAG_MAP_EXT);
                self.push_u32_be(pairs.len() as u32);
                for (k, v) in pairs {
                    self.write_term(k)?;
                    self.write_term(v)?;
                }
            }

            ReprView::Fun(closure) => self.write_fun(closure)?,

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
                for (_, value) in &rec.fields {
                    self.write_term(value)?;
                }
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
    fn write_list(&mut self, head: &Term, tail: &Term) -> Result<(), EtfError> {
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
            self.push_u32_be(count as u32);
            self.for_each_element(head, tail, |enc, e| enc.write_term(e))?;
            self.write_term(final_tail)?;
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
    fn write_bigint(&mut self, n: &NumBigInt) {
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
            self.push_u32_be(len as u32);
        }
        self.push_u8(sign_byte);
        self.push_bytes(&digits);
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
    fn write_fun(&mut self, closure: &FunClosure) -> Result<(), EtfError> {
        let arity = u8::try_from(closure.arity).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "fun arity exceeds the 255 ETF wire limit",
        })?;

        match closure.kind {
            FunKind::External => {
                self.push_u8(TAG_EXPORT_EXT);
                self.write_atom(closure.module.atom());
                self.write_atom(closure.function.atom());
                // Arity rides as a SMALL_INTEGER_EXT on the wire.
                self.push_u8(TAG_SMALL_INTEGER_EXT);
                self.push_u8(arity);
            }
            FunKind::Local => {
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
                let old_uniq = i32::try_from(closure.old_uniq).unwrap_or(0);
                let num_free = u32::try_from(closure.env.len()).map_err(|_| {
                    EtfError::UnsupportedTermShape {
                        reason: "fun free-variable count exceeds u32",
                    }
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
                // Creator pid as NEW_PID_EXT.
                let pid = creator.inner();
                self.push_u8(TAG_NEW_PID_EXT);
                self.write_atom(pid.node());
                self.push_u32_be(pid.id());
                self.push_u32_be(pid.serial());
                self.push_u32_be(pid.creation());
                for var in &closure.env {
                    self.write_term(var)?;
                }

                let total = u32::try_from(self.out.len() - body_start)
                    .expect("NEW_FUN_EXT body exceeds the 4 GiB u32 wire limit");
                self.out[body_start..body_start + 4].copy_from_slice(&total.to_be_bytes());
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

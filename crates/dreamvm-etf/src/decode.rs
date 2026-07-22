//! Direct ETF decoding into DREAM terms.
//!
//! The `binary_to_term` entry points use this decoder to avoid building an
//! intermediate `erly_etf::Term`. Distribution still uses [`crate::conv`]
//! because it must resolve connection-local atom-cache references first.
//! Validation follows OTP's `erts/emulator/beam/external.c` `dec_term` and
//! `decoded_size` paths.

use std::collections::HashSet;
use std::io::Read as _;
use std::sync::Arc;

use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid as DreamPid, ReprView, Term};
use erly_etf::DecodeError;
use erly_symbols::{Atom as ErlAtom, AtomError, ConstructionError, Pid, Port, Ref};
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::EtfError;

// ETF version prefix byte.
const VERSION_BYTE: u8 = 131;

// Depth cap, matching `erly_etf::decode::DEPTH_CAP`. Defensive against
// deeply-nested inputs that would otherwise overflow the stack.
const DEPTH_CAP: usize = 1024;

// Maximum decompressed size for COMPRESSED terms, matching OTP's
// `dest_len > 32*1024*1024` guard and `erly_etf::decode`.
const MAX_COMPRESSED_DECODED: usize = 32 * 1024 * 1024;

// Maximum LARGE_BIG_EXT digit-byte count (65535 * 8 on 64-bit BEAM), matching
// OTP's `decoded_size` cap and `erly_etf::decode::LARGE_BIG_DIGIT_BYTE_CAP`.
const LARGE_BIG_DIGIT_BYTE_CAP: usize = 65535 * 8;

// Tag byte constants matching the OTP spec (mirrors `erly_etf::decode::tag`).
mod tag {
    pub const RECORD_EXT: u8 = 67;
    pub const COMPRESSED: u8 = 80;
    pub const ATOM_CACHE_REF: u8 = 82;
    pub const SMALL_INTEGER_EXT: u8 = 97;
    pub const INTEGER_EXT: u8 = 98;
    pub const FLOAT_EXT: u8 = 99;
    pub const REFERENCE_EXT: u8 = 101;
    pub const PORT_EXT: u8 = 102;
    pub const PID_EXT: u8 = 103;
    pub const SMALL_TUPLE_EXT: u8 = 104;
    pub const LARGE_TUPLE_EXT: u8 = 105;
    pub const NIL_EXT: u8 = 106;
    pub const STRING_EXT: u8 = 107;
    pub const LIST_EXT: u8 = 108;
    pub const BINARY_EXT: u8 = 109;
    pub const SMALL_BIG_EXT: u8 = 110;
    pub const LARGE_BIG_EXT: u8 = 111;
    pub const NEW_FUN_EXT: u8 = 112;
    pub const EXPORT_EXT: u8 = 113;
    pub const NEW_REFERENCE_EXT: u8 = 114;
    pub const SMALL_ATOM_EXT: u8 = 115;
    pub const FUN_EXT: u8 = 117;
    pub const ATOM_UTF8_EXT: u8 = 118;
    pub const SMALL_ATOM_UTF8_EXT: u8 = 119;
    pub const V4_PORT_EXT: u8 = 120;
    pub const LOCAL_EXT: u8 = 121;
    pub const BIT_BINARY_EXT: u8 = 77;
    pub const NEW_FLOAT_EXT: u8 = 70;
    pub const NEW_PID_EXT: u8 = 88;
    pub const NEW_PORT_EXT: u8 = 89;
    pub const NEWER_REFERENCE_EXT: u8 = 90;
    pub const ATOM_EXT: u8 = 100;
    pub const MAP_EXT: u8 = 116;
}

/// Decode one 131-prefixed ETF term into a DREAM [`Term`], ignoring any
/// trailing bytes (OTP `binary_to_term/1` semantics).
pub(crate) fn binary_to_term(bytes: &[u8]) -> Result<Term, EtfError> {
    let (term, _used) = decode_prefixed(bytes, None, None)?;
    Ok(term)
}

/// Decode one 131-prefixed ETF term and report how many input bytes it
/// consumed (version byte + term body, excluding trailing bytes). Backs
/// `binary_to_term/2`'s `used` option; for a COMPRESSED payload the count is
/// the compressed outer length, matching OTP.
pub(crate) fn binary_to_term_used(bytes: &[u8]) -> Result<(Term, usize), EtfError> {
    decode_prefixed(bytes, None, None)
}

pub(crate) fn binary_to_term_used_trusted_with_hooks(
    bytes: &[u8],
    atom_hook: &mut dyn FnMut(&ErlAtom) -> bool,
    hook: &mut dyn FnMut(ErlAtom, ErlAtom, u32),
) -> Result<(Term, usize), EtfError> {
    decode_prefixed(bytes, Some(atom_hook), Some(hook))
}

fn decode_prefixed(
    bytes: &[u8],
    atom_hook: Option<&mut dyn FnMut(&ErlAtom) -> bool>,
    export_hook: Option<&mut dyn FnMut(ErlAtom, ErlAtom, u32)>,
) -> Result<(Term, usize), EtfError> {
    if bytes.is_empty() {
        return Err(EtfError::Decode(DecodeError::Truncated));
    }
    if bytes[0] != VERSION_BYTE {
        return Err(EtfError::Decode(DecodeError::BadVersionByte(bytes[0])));
    }
    let mut dec = Decoder {
        buf: &bytes[1..],
        pos: 0,
        atom_hook,
        atom_admission_failed: false,
        export_hook,
    };
    let term = match dec.read_term(DEPTH_CAP) {
        Ok(term) => term,
        Err(_) if dec.atom_admission_failed => return Err(EtfError::AtomTableCapExceeded),
        Err(error) => return Err(error),
    };
    // Bytes consumed from the body, plus the 1-byte version prefix. Trailing
    // bytes are ignored (OTP semantics).
    Ok((term, 1 + dec.pos))
}

struct Decoder<'input, 'atom_hook, 'export_hook> {
    buf: &'input [u8],
    pos: usize,
    atom_hook: Option<&'atom_hook mut dyn FnMut(&ErlAtom) -> bool>,
    atom_admission_failed: bool,
    export_hook: Option<&'export_hook mut dyn FnMut(ErlAtom, ErlAtom, u32)>,
}

impl<'input> Decoder<'input, '_, '_> {
    fn read_u8(&mut self) -> Result<u8, DecodeError> {
        if self.pos >= self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self) -> Result<u16, DecodeError> {
        let hi = self.read_u8()? as u16;
        let lo = self.read_u8()? as u16;
        Ok((hi << 8) | lo)
    }

    fn read_u32(&mut self) -> Result<u32, DecodeError> {
        let a = self.read_u8()? as u32;
        let b = self.read_u8()? as u32;
        let c = self.read_u8()? as u32;
        let d = self.read_u8()? as u32;
        Ok((a << 24) | (b << 16) | (c << 8) | d)
    }

    fn read_i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.read_u32()? as i32)
    }

    fn read_u64(&mut self) -> Result<u64, DecodeError> {
        let hi = self.read_u32()? as u64;
        let lo = self.read_u32()? as u64;
        Ok((hi << 32) | lo)
    }

    fn read_f64(&mut self) -> Result<f64, DecodeError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'input [u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError::Truncated)?;
        if end > self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Read a tag byte then decode an atom to its canonical `erly_symbols::Atom`
    /// (node atoms in identity terms, module/function atoms in Export/NewFun/
    /// Record). Only the four atom tags are accepted.
    fn read_atom(&mut self) -> Result<ErlAtom, DecodeError> {
        let t = self.read_u8()?;
        self.decode_atom_for_tag(t)
    }

    fn decode_atom_for_tag(&mut self, t: u8) -> Result<ErlAtom, DecodeError> {
        let map_err = |e: AtomError| match e {
            AtomError::TooLong | AtomError::InvalidUtf8 => DecodeError::InvalidAtom,
        };
        let atom = match t {
            tag::ATOM_CACHE_REF => {
                // binary_to_term never carries a per-message atom table, so an
                // ATOM_CACHE_REF cannot be resolved. Skip the index byte and
                // surface the same error erly_etf's non-resolving decoder does.
                let _tix = self.read_u8()?;
                Err(DecodeError::AtomCacheRef)
            }
            tag::ATOM_UTF8_EXT => {
                let len = self.read_u16()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_utf8(bytes).map_err(map_err)
            }
            tag::SMALL_ATOM_UTF8_EXT => {
                let len = self.read_u8()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_utf8(bytes).map_err(map_err)
            }
            tag::ATOM_EXT => {
                let len = self.read_u16()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_latin1(bytes).map_err(map_err)
            }
            tag::SMALL_ATOM_EXT => {
                let len = self.read_u8()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_latin1(bytes).map_err(map_err)
            }
            _ => Err(DecodeError::UnknownTag(t)),
        }?;
        if self
            .atom_hook
            .as_deref_mut()
            .is_some_and(|admit| !admit(&atom))
        {
            // The public trusted wrapper maps this private sentinel back to
            // AtomTableCapExceeded. Decoder traversal stops here, so no later
            // atom or export hook can run.
            self.atom_admission_failed = true;
            return Err(DecodeError::Truncated);
        }
        Ok(atom)
    }

    /// Decode an atom tag straight to a DREAM atom term, building the index
    /// from the canonical identity (`AtomIndex::pack(a, 0, 0)`) exactly as
    /// `etf_to_dream_unindexed` does.
    fn atom_term(&mut self, t: u8) -> Result<Term, DecodeError> {
        let a = self.decode_atom_for_tag(t)?;
        Ok(Term::atom_indexed(AtomIndex::pack(a, 0, 0)))
    }

    /// Central dispatch. `depth` tracks the remaining nesting budget.
    fn read_term(&mut self, depth: usize) -> Result<Term, EtfError> {
        if depth == 0 {
            return Err(EtfError::Decode(DecodeError::DepthExceeded));
        }
        let t = self.read_u8().map_err(EtfError::Decode)?;
        self.decode_for_tag(t, depth)
    }

    fn decode_for_tag(&mut self, t: u8, depth: usize) -> Result<Term, EtfError> {
        // Leaf tags stay in the erly_etf DecodeError domain and are wrapped once
        // here; container tags recurse and manage their own error type.
        match t {
            tag::ATOM_CACHE_REF => Err(EtfError::Decode(DecodeError::AtomCacheRef)),
            tag::LOCAL_EXT => Err(EtfError::Decode(DecodeError::LocalExt)),
            tag::FUN_EXT => Err(EtfError::Decode(DecodeError::RemovedFunExt)),

            tag::COMPRESSED => self.decode_compressed(depth),

            tag::SMALL_INTEGER_EXT => {
                Ok(Term::int(self.read_u8().map_err(EtfError::Decode)? as i64))
            }
            tag::INTEGER_EXT => Ok(Term::int(self.read_i32().map_err(EtfError::Decode)? as i64)),
            tag::SMALL_BIG_EXT => {
                let n = self.read_u8().map_err(EtfError::Decode)? as usize;
                self.decode_bigint(n).map_err(EtfError::Decode)
            }
            tag::LARGE_BIG_EXT => {
                let n = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                if n > LARGE_BIG_DIGIT_BYTE_CAP {
                    return Err(EtfError::Decode(DecodeError::BigIntTooLarge {
                        declared: n,
                        cap: LARGE_BIG_DIGIT_BYTE_CAP,
                    }));
                }
                self.decode_bigint(n).map_err(EtfError::Decode)
            }

            tag::NEW_FLOAT_EXT => {
                let f = self.read_f64().map_err(EtfError::Decode)?;
                if !f.is_finite() {
                    return Err(EtfError::Decode(DecodeError::NonFiniteFloat));
                }
                Ok(Term::float(f))
            }
            tag::FLOAT_EXT => self.decode_legacy_float().map_err(EtfError::Decode),

            tag::ATOM_UTF8_EXT | tag::SMALL_ATOM_UTF8_EXT | tag::ATOM_EXT | tag::SMALL_ATOM_EXT => {
                self.atom_term(t).map_err(EtfError::Decode)
            }

            tag::SMALL_TUPLE_EXT => {
                let arity = self.read_u8().map_err(EtfError::Decode)? as usize;
                self.decode_tuple(arity, depth)
            }
            tag::LARGE_TUPLE_EXT => {
                let arity = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                self.decode_tuple(arity, depth)
            }

            tag::NIL_EXT => Ok(Term::nil()),
            tag::LIST_EXT => self.decode_list(depth),
            tag::STRING_EXT => self.decode_string_ext().map_err(EtfError::Decode),

            tag::BINARY_EXT => {
                let len = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                let bytes = self.read_bytes(len).map_err(EtfError::Decode)?;
                // One copy into the DREAM binary (the old path copied twice).
                Ok(Term::binary(bytes.to_vec()))
            }
            tag::BIT_BINARY_EXT => self.decode_bit_binary().map_err(EtfError::Decode),

            tag::MAP_EXT => self.decode_map(depth),
            tag::RECORD_EXT => self.decode_native_record(depth),

            tag::NEW_PID_EXT => self.decode_new_pid().map_err(EtfError::Decode),
            tag::PID_EXT => self.decode_pid_ext().map_err(EtfError::Decode),
            tag::V4_PORT_EXT => self.decode_v4_port().map_err(EtfError::Decode),
            tag::NEW_PORT_EXT => self.decode_new_port_ext().map_err(EtfError::Decode),
            tag::PORT_EXT => self.decode_port_ext().map_err(EtfError::Decode),
            tag::NEWER_REFERENCE_EXT => self.decode_newer_reference().map_err(EtfError::Decode),
            tag::NEW_REFERENCE_EXT => self.decode_new_reference_ext().map_err(EtfError::Decode),
            tag::REFERENCE_EXT => self.decode_reference_ext().map_err(EtfError::Decode),

            tag::EXPORT_EXT => self.decode_export(depth),
            tag::NEW_FUN_EXT => self.decode_new_fun(depth),

            other => Err(EtfError::Decode(DecodeError::UnknownTag(other))),
        }
    }

    fn decode_compressed(&mut self, depth: usize) -> Result<Term, EtfError> {
        let declared_size = self.read_u32().map_err(EtfError::Decode)?;
        let uncompressed_size = usize::try_from(declared_size)
            .map_err(|_| EtfError::Decode(DecodeError::CompressedTooLarge))?;
        if uncompressed_size > MAX_COMPRESSED_DECODED {
            return Err(EtfError::Decode(DecodeError::CompressedTooLarge));
        }
        let remaining = &self.buf[self.pos..];
        let mut inflated = Vec::with_capacity(uncompressed_size);
        {
            let mut decoder = flate2::read::ZlibDecoder::new(remaining);
            // OTP inflates into a buffer of exactly `declared_size` bytes. A
            // corrupt stream must not make us allocate beyond the declared
            // bound before the size mismatch is reported.
            decoder
                .by_ref()
                .take((uncompressed_size as u64).saturating_add(1))
                .read_to_end(&mut inflated)
                .map_err(|e| EtfError::Decode(DecodeError::Decompress(e.to_string())))?;
            let consumed = decoder.total_in() as usize;
            self.pos += consumed;
        }
        if inflated.len() != uncompressed_size {
            return Err(EtfError::Decode(DecodeError::Truncated));
        }
        let (result, atom_admission_failed, atom_hook, export_hook) = {
            let mut inner = Decoder {
                buf: &inflated,
                pos: 0,
                atom_hook: self.atom_hook.take(),
                atom_admission_failed: false,
                export_hook: self.export_hook.take(),
            };
            let result = inner.read_term(depth);
            (
                result,
                inner.atom_admission_failed,
                inner.atom_hook.take(),
                inner.export_hook.take(),
            )
        };
        self.atom_hook = atom_hook;
        self.export_hook = export_hook;
        self.atom_admission_failed |= atom_admission_failed;
        result
    }

    fn decode_bigint(&mut self, n: usize) -> Result<Term, DecodeError> {
        let sign_byte = self.read_u8()?;
        // OTP reads the sign as raw int8: any non-zero value is negative.
        let sign = if sign_byte == 0 {
            NumSign::Plus
        } else {
            NumSign::Minus
        };
        let digits = self.read_bytes(n)?;
        // erly_etf stores LE base-256 digits; num_bigint reads the same order.
        // `bigint_or_int` demotes to a small integer when the value fits i64,
        // matching OTP's "small integers stay small" invariant (etf_to_dream).
        let value = NumBigInt::from_bytes_le(sign, digits);
        Ok(Term::bigint_or_int(value))
    }

    fn decode_legacy_float(&mut self) -> Result<Term, DecodeError> {
        let raw = self.read_bytes(31)?;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(31);
        let s = std::str::from_utf8(&raw[..end]).map_err(|_| DecodeError::InvalidLegacyFloat)?;
        let f: f64 = s
            .trim()
            .parse()
            .map_err(|_| DecodeError::InvalidLegacyFloat)?;
        if !f.is_finite() {
            return Err(DecodeError::NonFiniteFloat);
        }
        Ok(Term::float(f))
    }

    fn decode_tuple(&mut self, arity: usize, depth: usize) -> Result<Term, EtfError> {
        let next_depth = depth
            .checked_sub(1)
            .ok_or(EtfError::Decode(DecodeError::DepthExceeded))?;
        let mut elements = Vec::with_capacity(arity.min(64));
        for _ in 0..arity {
            elements.push(self.read_term(next_depth)?);
        }
        Ok(Term::tuple(elements))
    }

    fn decode_list(&mut self, depth: usize) -> Result<Term, EtfError> {
        let len = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
            .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
        let next_depth = depth
            .checked_sub(1)
            .ok_or(EtfError::Decode(DecodeError::DepthExceeded))?;
        let mut elements = Vec::with_capacity(len.min(64));
        for _ in 0..len {
            elements.push(self.read_term(next_depth)?);
        }
        let tail = self.read_term(next_depth)?;
        // Build the cons chain right-to-left onto the (possibly improper) tail,
        // matching etf_to_dream's List arm.
        let mut result = tail;
        for h in elements.into_iter().rev() {
            result = Term::cons(h, result);
        }
        Ok(result)
    }

    fn decode_string_ext(&mut self) -> Result<Term, DecodeError> {
        let len = self.read_u16()? as usize;
        // OTP: `if (n == 0) { *objp = NIL; }`.
        if len == 0 {
            return Ok(Term::nil());
        }
        let bytes = self.read_bytes(len)?;
        // A list of one small integer per byte, built right-to-left.
        let mut result = Term::nil();
        for &b in bytes.iter().rev() {
            result = Term::cons(Term::int(b as i64), result);
        }
        Ok(result)
    }

    fn decode_bit_binary(&mut self) -> Result<Term, DecodeError> {
        let len = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
        let bits = self.read_u8()?;
        // OTP rule: bits in 1..=8 for non-empty payloads; 0 only when len == 0.
        let valid = if len == 0 {
            bits == 0
        } else {
            (1..=8).contains(&bits)
        };
        if !valid {
            return Err(DecodeError::InvalidBitCount(bits));
        }
        let bytes = self.read_bytes(len)?;
        // etf_to_dream: bit_len = (len-1)*8 + bits, or 0 for the empty buffer.
        let bit_len = if len == 0 {
            0
        } else {
            (len as u64 - 1) * 8 + u64::from(bits)
        };
        Ok(Term::bitstring(Arc::from(bytes), 0, bit_len))
    }

    fn decode_map(&mut self, depth: usize) -> Result<Term, EtfError> {
        let arity = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
            .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
        let next_depth = depth
            .checked_sub(1)
            .ok_or(EtfError::Decode(DecodeError::DepthExceeded))?;
        let mut pairs = Vec::with_capacity(arity.min(16));
        let mut seen_keys: HashSet<Term> = HashSet::with_capacity(arity.min(16));
        for _ in 0..arity {
            let k = self.read_term(next_depth)?;
            // OTP rejects duplicate keys at decode (external.c MAP_EXT ->
            // erts_validate_and_sort_flatmap / hashmap insert). Term equality
            // is BEAM exact term order, matching OTP's key comparison.
            if !seen_keys.insert(k.clone()) {
                return Err(EtfError::Decode(DecodeError::DuplicateMapKey));
            }
            let v = self.read_term(next_depth)?;
            pairs.push((k, v));
        }
        // `map_from_pairs` canonicalises to sorted key order (the dreamvm-term
        // map invariant), matching etf_to_dream's make_map.
        Ok(Term::map_from_pairs(pairs))
    }

    fn decode_native_record(&mut self, depth: usize) -> Result<Term, EtfError> {
        let field_count = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
            .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
        let flags = self.read_u8().map_err(EtfError::Decode)?;
        let is_exported = match flags {
            0 => false,
            1 => true,
            other => return Err(EtfError::Decode(DecodeError::InvalidRecordFlags(other))),
        };
        let module = AtomIndex::pack(self.read_atom().map_err(EtfError::Decode)?, 0, 0);
        let name = AtomIndex::pack(self.read_atom().map_err(EtfError::Decode)?, 0, 0);

        let mut field_names = Vec::with_capacity(field_count.min(64));
        for _ in 0..field_count {
            field_names.push(AtomIndex::pack(
                self.read_atom().map_err(EtfError::Decode)?,
                0,
                0,
            ));
        }

        let next_depth = depth
            .checked_sub(1)
            .ok_or(EtfError::Decode(DecodeError::DepthExceeded))?;
        let mut fields = Vec::with_capacity(field_count.min(64));
        for field_name in field_names {
            let value = self.read_term(next_depth)?;
            fields.push((field_name, value));
        }

        Ok(Term::native_record(dreamvm_term::NativeRecord {
            module,
            name,
            is_exported,
            fields,
        }))
    }

    fn decode_new_pid(&mut self) -> Result<Term, DecodeError> {
        let node = self.read_atom()?;
        let id = self.read_u32()?;
        let serial = self.read_u32()?;
        let creation = self.read_u32()?;
        Ok(Term::pid(DreamPid::new(Pid::new(
            node, id, serial, creation,
        ))))
    }

    fn decode_pid_ext(&mut self) -> Result<Term, DecodeError> {
        let node = self.read_atom()?;
        let id = self.read_u32()?;
        let serial = self.read_u32()?;
        let creation = self.tiny_creation(tag::PID_EXT)?;
        Ok(Term::pid(DreamPid::new(Pid::new(
            node, id, serial, creation,
        ))))
    }

    fn decode_v4_port(&mut self) -> Result<Term, DecodeError> {
        let node = self.read_atom()?;
        let id = self.read_u64()?;
        let creation = self.read_u32()?;
        Ok(Term::port(dreamvm_term::Port::new(Port::new(
            node, id, creation,
        ))))
    }

    fn decode_new_port_ext(&mut self) -> Result<Term, DecodeError> {
        let node = self.read_atom()?;
        let id = self.read_u32()? as u64;
        let creation = self.read_u32()?;
        Ok(Term::port(dreamvm_term::Port::new(Port::new(
            node, id, creation,
        ))))
    }

    fn decode_port_ext(&mut self) -> Result<Term, DecodeError> {
        let node = self.read_atom()?;
        let id = self.read_u32()? as u64;
        let creation = self.tiny_creation(tag::PORT_EXT)?;
        Ok(Term::port(dreamvm_term::Port::new(Port::new(
            node, id, creation,
        ))))
    }

    fn decode_newer_reference(&mut self) -> Result<Term, DecodeError> {
        let len = self.read_u16()? as usize;
        if len > 5 {
            return Err(DecodeError::RefTooManyIds);
        }
        let node = self.read_atom()?;
        let creation = self.read_u32()?;
        let mut ids = Vec::with_capacity(len);
        for _ in 0..len {
            ids.push(self.read_u32()?);
        }
        make_ref(node, creation, &ids)
    }

    fn decode_new_reference_ext(&mut self) -> Result<Term, DecodeError> {
        let len = self.read_u16()? as usize;
        if len > 5 {
            return Err(DecodeError::RefTooManyIds);
        }
        let node = self.read_atom()?;
        let creation = self.tiny_creation(tag::NEW_REFERENCE_EXT)?;
        let mut ids = Vec::with_capacity(len);
        for _ in 0..len {
            ids.push(self.read_u32()?);
        }
        make_ref(node, creation, &ids)
    }

    fn decode_reference_ext(&mut self) -> Result<Term, DecodeError> {
        let node = self.read_atom()?;
        let id = self.read_u32()?;
        let creation = self.tiny_creation(tag::REFERENCE_EXT)?;
        make_ref(node, creation, &[id])
    }

    /// Read a 1-byte creation and reject values outside 0..=3, the
    /// `is_tiny_creation` range OTP enforces on legacy identity terms.
    fn tiny_creation(&mut self, tag: u8) -> Result<u32, DecodeError> {
        let value = self.read_u8()?;
        if value > 3 {
            return Err(DecodeError::InvalidCreation { tag, value });
        }
        Ok(value as u32)
    }

    fn decode_export(&mut self, depth: usize) -> Result<Term, EtfError> {
        let module_atom = self.read_atom().map_err(EtfError::Decode)?;
        let function_atom = self.read_atom().map_err(EtfError::Decode)?;
        // OTP decodes the complete child term before checking that it is a
        // nonnegative arity value. This preserves atom and nested EXPORT_EXT
        // side effects even when the outer export ultimately fails.
        let arity_term = self.read_term(depth.saturating_sub(1))?;
        let ReprView::Int(arity) = arity_term.view() else {
            return Err(EtfError::Decode(DecodeError::InvalidExportArity));
        };
        // Pinned 64-bit OTP accepts small nonnegative values through 2^59-1,
        // then stores them in an unsigned int. Preserve that truncation while
        // keeping DREAM's persistent closure arity u32.
        if !(0..=(1_i64 << 59) - 1).contains(&arity) {
            return Err(EtfError::Decode(DecodeError::InvalidExportArity));
        }
        let arity = arity as u32;
        if let Some(hook) = self.export_hook.as_deref_mut() {
            hook(module_atom.clone(), function_atom.clone(), arity);
        }
        let module = AtomIndex::pack(module_atom, 0, 0);
        let function = AtomIndex::pack(function_atom, 0, 0);
        // External `fun M:F/A`: no environment, resolved by MFA at call time
        // (fun_label = u32::MAX sentinel). Mirrors etf_to_dream's Export arm.
        Ok(Term::fun(FunClosure {
            module,
            function,
            arity,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        }))
    }

    fn decode_new_fun(&mut self, depth: usize) -> Result<Term, EtfError> {
        // Size field is informational; the body layout is self-describing.
        let _size = self.read_u32().map_err(EtfError::Decode)?;
        let arity = self.read_u8().map_err(EtfError::Decode)?;
        let uniq: [u8; 16] = self
            .read_bytes(16)
            .map_err(EtfError::Decode)?
            .try_into()
            .expect("read_bytes(16) returned exactly 16 bytes");
        let index = self.read_u32().map_err(EtfError::Decode)?;
        let num_free = self.read_u32().map_err(EtfError::Decode)?;
        if num_free > 255 {
            return Err(EtfError::WireLimitExceeded {
                field: "NEW_FUN_EXT num_free",
                value: u64::from(num_free),
                max: 255,
            });
        }
        let module = AtomIndex::pack(self.read_atom().map_err(EtfError::Decode)?, 0, 0);
        let next_depth = depth
            .checked_sub(1)
            .ok_or(EtfError::Decode(DecodeError::DepthExceeded))?;
        // OTP decodes both legacy integer slots as complete terms before its
        // `is_small` checks. Keep the generic walk so ordered atom/export hooks
        // inside a malformed slot run before the enclosing NEW_FUN_EXT fails.
        // Pinned 64-bit smalls span -2^59..=2^59-1; the persistent fields are
        // 32-bit words, so accepted values deliberately retain their low bits.
        let old_index_term = self.read_term(next_depth)?;
        let ReprView::Int(old_index) = old_index_term.view() else {
            return Err(EtfError::Decode(DecodeError::IntegerOutOfRangeI32));
        };
        if !(-(1_i64 << 59)..=(1_i64 << 59) - 1).contains(&old_index) {
            return Err(EtfError::Decode(DecodeError::IntegerOutOfRangeI32));
        }
        let _old_index = old_index as u32;
        let old_uniq_term = self.read_term(next_depth)?;
        let ReprView::Int(old_uniq) = old_uniq_term.view() else {
            return Err(EtfError::Decode(DecodeError::IntegerOutOfRangeI32));
        };
        if !(-(1_i64 << 59)..=(1_i64 << 59) - 1).contains(&old_uniq) {
            return Err(EtfError::Decode(DecodeError::IntegerOutOfRangeI32));
        }
        // The creator Pid: decode a full term and require it to be a Pid, exactly
        // as erly_etf::decode does (it decodes the tag generically then checks).
        let pid_tag = self.read_u8().map_err(EtfError::Decode)?;
        let pid_term = self.decode_for_tag(pid_tag, next_depth)?;
        let creator = match pid_term.view() {
            ReprView::Pid(p) => DreamPid::new(p.inner().clone()),
            _ => {
                return Err(EtfError::Decode(DecodeError::NewFunPidExpected {
                    observed_tag: pid_tag,
                }));
            }
        };
        let mut env = Vec::with_capacity(num_free as usize);
        for _ in 0..num_free {
            env.push(self.read_term(next_depth)?);
        }
        // NEW_FUN_EXT carries no function-name atom; `function` mirrors `module`
        // as a placeholder until the fun entry is resolved (fun_label sentinel).
        // Mirrors etf_to_dream's NewFun arm.
        Ok(Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: u32::from(arity),
            fun_label: u32::MAX,
            env,
            index,
            old_uniq: old_uniq as u32,
            new_uniq: Some(Box::new(uniq)),
            kind: FunKind::Local,
            creator: Some(creator),
        }))
    }
}

/// Build a DREAM reference term from decoded id words, mapping the only
/// `Ref::new` failure (`InvalidRefLen`) to `RefTooManyIds`. Mirrors erly_etf's
/// `map_construction` + etf_to_dream's Reference arm.
fn make_ref(node: ErlAtom, creation: u32, ids: &[u32]) -> Result<Term, DecodeError> {
    match Ref::new(node, creation, ids) {
        Ok(r) => Ok(Term::reference(dreamvm_term::Ref::new(r))),
        Err(ConstructionError::InvalidRefLen) => Err(DecodeError::RefTooManyIds),
    }
}

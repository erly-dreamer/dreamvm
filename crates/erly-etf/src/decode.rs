//! ETF decoding: bytes -> [`Term`].
//!
//! Two entry points: [`decode_with_prefix`] validates the leading
//! 131 version byte; [`decode_term`] decodes one term with no prefix
//! and returns the unread tail (used by the distribution layer).

use alloc::boxed::Box;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::io::Read as _;

use erly_symbols::{ConstructionError, Pid, Port, Ref};
use smallvec::SmallVec;

use crate::Term;
use crate::error::DecodeError;
use crate::order::map_key_indices;
use crate::term::{BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign};
use crate::terms_wire_key_identical;

// ETF version prefix byte.
pub(crate) const VERSION_BYTE: u8 = 131;

// Maximum declared decompressed size for COMPRESSED terms. This is an erly
// resource policy, not an absolute OTP limit: OTP takes a slower sizing path
// for larger declarations. The fixed cap keeps this format-layer API from
// making unbounded allocations.
#[cfg(feature = "std")]
const MAX_COMPRESSED_DECODED: usize = 32 * 1024 * 1024;

// Inflate through a small stack buffer so the declared size does not become
// an allocation request before the compressed stream has produced anything.
#[cfg(feature = "std")]
const COMPRESSED_DECODE_CHUNK: usize = 8 * 1024;

// Maximum LARGE_BIG_EXT digit-byte count, matching OTP's
// `n > BIG_ARITY_MAX*sizeof(ErtsDigit)` cap in `external.c::decoded_size`
// (external.c:6115-6121). On 64-bit BEAM: BIG_ARITY_MAX = (1 << 16) - 1
// per `erl_term.h:466` and sizeof(ErtsDigit) = 8 (ErtsDigit = Uint per
// big.h:29), so the byte cap is 65535 * 8 = 524280. We use the 64-bit
// value as the canonical reference per the mise.toml-pinned toolchain.
pub(crate) const LARGE_BIG_DIGIT_BYTE_CAP: usize = 65535 * 8;

// Tag byte constants matching the OTP spec.
pub(crate) mod tag {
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

/// Decode a single ETF term, validating the leading 131 version
/// byte. The standalone form produced by `term_to_binary/1`.
pub fn decode_with_prefix(bytes: &[u8]) -> Result<Term, DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::Truncated);
    }
    if bytes[0] != VERSION_BYTE {
        return Err(DecodeError::BadVersionByte(bytes[0]));
    }
    let mut dec = Decoder::new(&bytes[1..]);
    let term = dec.read_outer_term()?;
    let remaining = dec.remaining();
    if !remaining.is_empty() {
        return Err(DecodeError::TrailingBytes(remaining.len()));
    }
    Ok(term)
}

/// Decode a single ETF term with no version-byte prefix. Returns the
/// decoded term and the unread suffix. Used by the distribution
/// layer when the version byte is implied by the distribution
/// header.
pub fn decode_term(bytes: &[u8]) -> Result<(Term, &[u8]), DecodeError> {
    let mut dec = Decoder::new(bytes);
    let term = dec.read_term()?;
    let remaining = dec.remaining();
    Ok((term, remaining))
}

/// Decode a single ETF term with no version-byte prefix, resolving
/// `ATOM_CACHE_REF` (tag 82) inline using the provided per-message
/// atom translation table (`attab`).
///
/// Used by the distribution layer to decode message bodies where atom
/// references appear inside compound terms (Pid node, Port node, etc.)
/// as well as at the top level.  `attab[tix]` must contain the `Atom`
/// for each reference index that may appear in the message.
///
/// Returns `DecodeError::InvalidAtomCacheRef { tix }` when a reference
/// index is out of range for the provided attab.
pub fn decode_term_resolving_cache_refs<'a>(
    bytes: &'a [u8],
    attab: &[erly_symbols::Atom],
) -> Result<(Term, &'a [u8]), DecodeError> {
    let mut dec = Decoder::new_resolving_cache_refs(bytes, attab);
    let term = dec.read_term()?;
    let remaining = dec.remaining();
    Ok((term, remaining))
}

// ---------------------------------------------------------------------------
// Internal decoder
// ---------------------------------------------------------------------------

pub(crate) struct Decoder<'a, 'b> {
    buf: &'a [u8],
    pos: usize,
    /// When present, `ATOM_CACHE_REF` (tag 82) is resolved inline using
    /// this per-message atom translation table.
    /// Only set by `decode_term_resolving_cache_refs`.
    pub(crate) attab: Option<&'b [erly_symbols::Atom]>,
}

#[derive(Clone, Copy)]
enum Request {
    Term,
    Tagged(u8),
}

enum DecodeStep {
    Complete(Term),
    Descend {
        frame: BuildFrame,
        request: Request,
    },
    /// No frame is pushed: the next request is the open list's next
    /// element. A tail-position `LIST_EXT` continues that list, and a
    /// zero-length segment in any position passes its tail term through.
    Continue(Request),
}

enum FrameStep {
    Complete(Term),
    Descend(Request),
}

enum BuildFrame {
    Tuple {
        elements: Vec<Term>,
        remaining: usize,
    },
    List {
        elements: Vec<Term>,
        remaining_elements: usize,
    },
    Map {
        pairs: Vec<(Term, Term)>,
        pending_key: Option<Term>,
        remaining_pairs: usize,
    },
    NativeRecord {
        module: Option<erly_symbols::Atom>,
        name: Option<erly_symbols::Atom>,
        is_exported: bool,
        field_names: alloc::vec::IntoIter<erly_symbols::Atom>,
        fields: Vec<(erly_symbols::Atom, Term)>,
    },
    NewFun {
        size: u32,
        arity: u8,
        uniq: [u8; 16],
        index: u32,
        module: Option<erly_symbols::Atom>,
        old_index: i32,
        old_uniq: i32,
        pid: Option<Pid>,
        free_vars: Vec<Term>,
        remaining_free_vars: usize,
    },
}

impl<'a, 'b> Decoder<'a, 'b> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            attab: None,
        }
    }

    pub(crate) fn new_resolving_cache_refs(buf: &'a [u8], attab: &'b [erly_symbols::Atom]) -> Self {
        Self {
            buf,
            pos: 0,
            attab: Some(attab),
        }
    }

    pub(crate) fn remaining(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }

    #[cfg(feature = "std")]
    fn current_remaining(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, DecodeError> {
        if self.pos >= self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    /// Read exactly `N` bytes as a fixed-size array, advancing the cursor.
    ///
    /// One bounds check covers all `N` bytes, and the array type feeds
    /// `from_be_bytes` directly -- no fallible slice conversion, so there is
    /// no unreachable-panic arm to justify.
    pub(crate) fn read_array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let arr = *self
            .remaining()
            .first_chunk::<N>()
            .ok_or(DecodeError::Truncated)?;
        self.pos += N;
        Ok(arr)
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_be_bytes(self.read_array()?))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_be_bytes(self.read_array()?))
    }

    pub(crate) fn read_i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_be_bytes(self.read_array()?))
    }

    pub(crate) fn read_u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_be_bytes(self.read_array()?))
    }

    pub(crate) fn read_f64(&mut self) -> Result<f64, DecodeError> {
        Ok(f64::from_be_bytes(self.read_array()?))
    }

    pub(crate) fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError::Truncated)?;
        if end > self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        let start = self.pos;
        self.pos = end;
        let slice = &self.buf[start..end];
        Ok(slice)
    }

    fn read_bytes_owned(&mut self, n: usize) -> Result<Vec<u8>, DecodeError> {
        Ok(self.read_bytes(n)?.to_vec())
    }

    /// Read the next tag byte and decode an atom. Accepts the four literal
    /// atom tags (118, 119, 100, 115) plus `ATOM_CACHE_REF`, which resolves
    /// against the per-message atom table when one is installed. Used for
    /// node atoms in identity terms, module/function atoms in Export, and
    /// the module atom in NewFun.
    pub(crate) fn read_atom_term(&mut self) -> Result<erly_symbols::Atom, DecodeError> {
        let t = self.read_u8()?;
        self.decode_atom_for_tag(t)
    }

    pub(crate) fn decode_atom_for_tag(&mut self, t: u8) -> Result<erly_symbols::Atom, DecodeError> {
        use erly_symbols::AtomError;
        let map_err = |e: AtomError| match e {
            AtomError::TooLong | AtomError::InvalidUtf8 => DecodeError::InvalidAtom,
        };
        match t {
            tag::ATOM_CACHE_REF => {
                // ATOM_CACHE_REF in an atom position inside a compound
                // term, for example a Pid node or an Export module or
                // function. Check the table before reading the index
                // byte so both positions take the same precedence (top-level in
                // decode_for_tag or nested here): without an attab the
                // AtomCacheRef error fires before the index is consumed,
                // and a tag byte with no index is AtomCacheRef rather than
                // Truncated.
                let Some(attab) = self.attab else {
                    return Err(DecodeError::AtomCacheRef);
                };
                let tix = self.read_u8()? as usize;
                attab
                    .get(tix)
                    .cloned()
                    .ok_or(DecodeError::InvalidAtomCacheRef { tix: tix as u8 })
            }
            tag::ATOM_UTF8_EXT => {
                let len = self.read_u16()? as usize;
                let bytes = self.read_bytes(len)?;
                erly_symbols::Atom::from_utf8(bytes).map_err(map_err)
            }
            tag::SMALL_ATOM_UTF8_EXT => {
                let len = self.read_u8()? as usize;
                let bytes = self.read_bytes(len)?;
                erly_symbols::Atom::from_utf8(bytes).map_err(map_err)
            }
            tag::ATOM_EXT => {
                let len = self.read_u16()? as usize;
                let bytes = self.read_bytes(len)?;
                erly_symbols::Atom::from_latin1(bytes).map_err(map_err)
            }
            tag::SMALL_ATOM_EXT => {
                let len = self.read_u8()? as usize;
                let bytes = self.read_bytes(len)?;
                erly_symbols::Atom::from_latin1(bytes).map_err(map_err)
            }
            _ => Err(DecodeError::UnknownTag(t)),
        }
    }

    /// Decode one term without putting compound children on the Rust stack.
    ///
    /// Build frames retain partially materialized parents while `Request`
    /// identifies the next child in wire order.
    fn read_term(&mut self) -> Result<Term, DecodeError> {
        self.read_requested_term(Request::Term)
    }

    fn read_tagged_term(&mut self, tag: u8) -> Result<Term, DecodeError> {
        self.read_requested_term(Request::Tagged(tag))
    }

    fn read_requested_term(&mut self, mut request: Request) -> Result<Term, DecodeError> {
        let mut frames: SmallVec<[BuildFrame; 4]> = SmallVec::new();

        'decode: loop {
            let mut term = match self.decode_request(request, &mut frames)? {
                DecodeStep::Complete(term) => term,
                DecodeStep::Continue(next) => {
                    request = next;
                    continue;
                }
                DecodeStep::Descend {
                    frame,
                    request: next,
                } => {
                    frames.push(frame);
                    request = next;
                    continue;
                }
            };

            loop {
                let Some(frame) = frames.last_mut() else {
                    return Ok(term);
                };
                match frame.accept(term)? {
                    FrameStep::Complete(parent) => {
                        frames.pop();
                        term = parent;
                    }
                    FrameStep::Descend(next) => {
                        request = next;
                        continue 'decode;
                    }
                }
            }
        }
    }

    fn decode_request(
        &mut self,
        request: Request,
        frames: &mut [BuildFrame],
    ) -> Result<DecodeStep, DecodeError> {
        let tag = match request {
            Request::Term => self.read_u8()?,
            Request::Tagged(tag) => tag,
        };
        self.decode_for_tag(tag, frames)
    }

    fn decode_for_tag(
        &mut self,
        t: u8,
        frames: &mut [BuildFrame],
    ) -> Result<DecodeStep, DecodeError> {
        match t {
            // ----- rejected / out-of-scope tags -----
            tag::ATOM_CACHE_REF => {
                if let Some(attab) = self.attab {
                    // Resolving mode: return the concrete atom term.
                    let tix = self.read_u8()? as usize;
                    let atom = attab
                        .get(tix)
                        .cloned()
                        .ok_or(DecodeError::InvalidAtomCacheRef { tix: tix as u8 })?;
                    Ok(DecodeStep::Complete(Term::Atom(atom)))
                } else {
                    Err(DecodeError::AtomCacheRef)
                }
            }
            tag::LOCAL_EXT => Err(DecodeError::LocalExt),
            tag::FUN_EXT => Err(DecodeError::RemovedFunExt),

            // ----- compressed wrapper -----
            tag::COMPRESSED => Err(DecodeError::CompressedNotOuter),

            // ----- integers -----
            tag::SMALL_INTEGER_EXT => {
                let v = self.read_u8()?;
                Ok(DecodeStep::Complete(Term::SmallInteger(v)))
            }
            tag::INTEGER_EXT => {
                let v = self.read_i32()?;
                Ok(DecodeStep::Complete(Term::Integer(v)))
            }
            tag::SMALL_BIG_EXT => {
                let n = self.read_u8()? as usize;
                self.decode_bigint(n).map(DecodeStep::Complete)
            }
            tag::LARGE_BIG_EXT => {
                let n = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                if n > LARGE_BIG_DIGIT_BYTE_CAP {
                    return Err(DecodeError::BigIntTooLarge {
                        declared: n,
                        cap: LARGE_BIG_DIGIT_BYTE_CAP,
                    });
                }
                self.decode_bigint(n).map(DecodeStep::Complete)
            }

            // ----- floats -----
            tag::NEW_FLOAT_EXT => {
                let f = self.read_f64()?;
                if !f.is_finite() {
                    return Err(DecodeError::NonFiniteFloat);
                }
                // Safety: we just checked is_finite.
                Ok(DecodeStep::Complete(Term::Float(EtfFloat(f))))
            }
            tag::FLOAT_EXT => self.decode_legacy_float().map(DecodeStep::Complete),

            // ----- atoms -----
            tag::ATOM_UTF8_EXT | tag::SMALL_ATOM_UTF8_EXT | tag::ATOM_EXT | tag::SMALL_ATOM_EXT => {
                let atom = self.decode_atom_for_tag(t)?;
                Ok(DecodeStep::Complete(Term::Atom(atom)))
            }

            // ----- tuples -----
            tag::SMALL_TUPLE_EXT => {
                let arity = self.read_u8()? as usize;
                self.decode_tuple(arity)
            }
            tag::LARGE_TUPLE_EXT => {
                let arity =
                    usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                // OTP `ERTS_MAX_TUPLE_SIZE` = `MAX_ARITYVAL` = (1 << 24) - 1.
                // Since OTP 29.0.5 (`c5210b42a9`) the decoder rejects oversized
                // arities. SMALL_TUPLE_EXT's 1-byte arity cannot exceed this.
                const MAX_TUPLE_ARITY: u32 = (1 << 24) - 1;
                if arity as u32 > MAX_TUPLE_ARITY {
                    return Err(DecodeError::TupleArityTooLarge {
                        declared: arity as u32,
                        cap: MAX_TUPLE_ARITY,
                    });
                }
                self.decode_tuple(arity)
            }

            // ----- lists -----
            tag::NIL_EXT => Ok(DecodeStep::Complete(Term::Nil)),
            tag::LIST_EXT => self.decode_list(frames),
            tag::STRING_EXT => self.decode_string_ext().map(DecodeStep::Complete),

            // ----- binary / bit-string -----
            tag::BINARY_EXT => {
                let len = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                let bytes = self.read_bytes_owned(len)?;
                Ok(DecodeStep::Complete(Term::Binary(bytes)))
            }
            tag::BIT_BINARY_EXT => {
                let len = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                let bits = self.read_u8()?;
                // Since OTP 29.0.5 (`dc1bf9344c`) a zero-byte
                // `BIT_BINARY_EXT` is rejected; the empty bitstring is
                // always encoded as `BINARY_EXT` (tag 109). Trailing-bits
                // must be 1..=8 (8 is accepted for backwards compat).
                if len == 0 || !(1..=8).contains(&bits) {
                    return Err(DecodeError::InvalidBitCount(bits));
                }
                let bytes = self.read_bytes_owned(len)?;
                Ok(DecodeStep::Complete(Term::BitBinary(
                    BitBinary::new(bytes, bits).map_err(|e| DecodeError::InvalidBitCount(e.0))?,
                )))
            }

            // ----- map -----
            tag::MAP_EXT => self.decode_map(),

            // ----- native record -----
            tag::RECORD_EXT => self.decode_native_record(),

            // ----- identity terms -----
            tag::NEW_PID_EXT => self.decode_new_pid().map(DecodeStep::Complete),
            tag::PID_EXT => self.decode_pid_ext().map(DecodeStep::Complete),
            tag::V4_PORT_EXT => self.decode_v4_port().map(DecodeStep::Complete),
            tag::NEW_PORT_EXT => self.decode_new_port_ext().map(DecodeStep::Complete),
            tag::PORT_EXT => self.decode_port_ext().map(DecodeStep::Complete),
            tag::NEWER_REFERENCE_EXT => self.decode_newer_reference().map(DecodeStep::Complete),
            tag::NEW_REFERENCE_EXT => self.decode_new_reference_ext().map(DecodeStep::Complete),
            tag::REFERENCE_EXT => self.decode_reference_ext().map(DecodeStep::Complete),

            // ----- functions / exports -----
            tag::EXPORT_EXT => self.decode_export().map(DecodeStep::Complete),
            tag::NEW_FUN_EXT => self.decode_new_fun(),

            other => Err(DecodeError::UnknownTag(other)),
        }
    }

    // ----- compressed -----

    fn read_outer_term(&mut self) -> Result<Term, DecodeError> {
        let tag = self.read_u8()?;
        if tag == tag::COMPRESSED {
            self.decode_outer_compressed()
        } else {
            self.read_tagged_term(tag)
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn inflate_outer_compressed(&mut self) -> Result<Vec<u8>, DecodeError> {
        let declared_size = self.read_u32()?;
        let uncompressed_size =
            usize::try_from(declared_size).map_err(|_| DecodeError::CompressedTooLarge)?;
        // Cap before allocation. OTP can take a slower sizing path above
        // 32 MiB; erly deliberately keeps a fixed resource-policy bound.
        if uncompressed_size > MAX_COMPRESSED_DECODED {
            return Err(DecodeError::CompressedTooLarge);
        }
        // Grow with produced output rather than trusting the declared size as
        // an allocation request. Explicitly capped growth also prevents Vec's
        // geometric policy from overshooting the one-byte sentinel bound.
        let output_limit = uncompressed_size + 1;
        let mut inflated = Vec::new();
        let consumed = {
            let remaining = self.current_remaining();
            let mut decoder = flate2::read::ZlibDecoder::new(remaining);
            let mut chunk = [0_u8; COMPRESSED_DECODE_CHUNK];
            while inflated.len() < output_limit {
                let readable = (output_limit - inflated.len()).min(chunk.len());
                let produced = decoder
                    .read(&mut chunk[..readable])
                    .map_err(|e| DecodeError::Decompress(e.to_string()))?;
                if produced == 0 {
                    break;
                }

                let needed = inflated.len() + produced;
                if needed > inflated.capacity() {
                    let target = if inflated.capacity() == 0 {
                        COMPRESSED_DECODE_CHUNK
                    } else {
                        inflated.capacity().saturating_mul(2)
                    }
                    .min(output_limit)
                    .max(needed);
                    inflated.reserve_exact(target - inflated.len());
                }
                inflated.extend_from_slice(&chunk[..produced]);
            }
            decoder.total_in() as usize
        };
        self.pos += consumed;
        if inflated.len() != uncompressed_size {
            // A mismatch between the declared and actual inflated sizes is
            // a corrupt compressed wrapper, not a truncated term body.
            // Reading stops at one byte past the declared size, so a full
            // buffer means the stream exceeded its declaration, not that
            // the reported count is the stream's true length.
            let detail = if inflated.len() == uncompressed_size + 1 {
                format!(
                    "compressed stream exceeds its declared uncompressed size of {uncompressed_size} bytes"
                )
            } else {
                format!(
                    "compressed stream ended after {} bytes, below its declared uncompressed size of {uncompressed_size}",
                    inflated.len()
                )
            };
            return Err(DecodeError::Decompress(detail));
        }
        Ok(inflated)
    }

    #[cfg(not(feature = "std"))]
    pub(crate) fn inflate_outer_compressed(&mut self) -> Result<Vec<u8>, DecodeError> {
        Err(DecodeError::Decompress(
            "compressed ETF decoding requires the `std` feature".into(),
        ))
    }

    fn decode_outer_compressed(&mut self) -> Result<Term, DecodeError> {
        let inflated = self.inflate_outer_compressed()?;
        // The inflated bytes start with a tag byte (no version prefix).
        // OTP accepts COMPRESSED only directly after the version byte. A
        // fresh inner decoder also prevents distribution atom-cache state
        // from leaking into standalone compressed terms.
        let mut inner = Decoder::new(&inflated);
        inner.read_term()
    }

    // ----- bigint -----

    fn decode_bigint(&mut self, n: usize) -> Result<Term, DecodeError> {
        let sign_byte = self.read_u8()?;
        // OTP reads the sign as raw int8 with no further validation:
        // `neg = get_int8(ep)` in external.c. Any non-zero value is negative.
        let sign = if sign_byte == 0 {
            Sign::Positive
        } else {
            Sign::Negative
        };
        let digits = self.read_bytes_owned(n)?;
        Ok(Term::BigInt(BigInt { sign, digits }))
    }

    // ----- legacy float -----

    pub(crate) fn read_legacy_float_val(&mut self) -> Result<EtfFloat, DecodeError> {
        let raw = self.read_bytes(31)?;
        // The 31-byte field is padded with null bytes; find the actual string.
        let end = raw.iter().position(|&b| b == 0).unwrap_or(31);
        let s = core::str::from_utf8(&raw[..end]).map_err(|_| DecodeError::InvalidLegacyFloat)?;
        // OTP uses "%.20e" format; we parse with from_str which handles that.
        let f: f64 = s
            .trim()
            .parse()
            .map_err(|_| DecodeError::InvalidLegacyFloat)?;
        if !f.is_finite() {
            return Err(DecodeError::NonFiniteFloat);
        }
        Ok(EtfFloat(f))
    }

    fn decode_legacy_float(&mut self) -> Result<Term, DecodeError> {
        self.read_legacy_float_val().map(Term::Float)
    }

    // ----- tuples -----

    fn decode_tuple(&mut self, arity: usize) -> Result<DecodeStep, DecodeError> {
        if arity == 0 {
            return Ok(DecodeStep::Complete(Term::Tuple(Vec::new())));
        }
        Ok(DecodeStep::Descend {
            frame: BuildFrame::Tuple {
                elements: Vec::with_capacity(arity.min(64)),
                remaining: arity,
            },
            request: Request::Term,
        })
    }

    // ----- lists -----

    fn decode_list(&mut self, frames: &mut [BuildFrame]) -> Result<DecodeStep, DecodeError> {
        let len = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
        // A segment read in tail position continues the open list instead
        // of nesting: valid ETF may write a list as chained `LIST_EXT`
        // segments (a peer may write each cons cell as its own segment,
        // and a chain may end in a `STRING_EXT`), and the chain is the
        // one list it spells. Continuing keeps the decode linear in the
        // chain length, where completing each segment and splicing its
        // elements into the parent would be quadratic. A segment that
        // declares no elements is its tail term, so it leaves the
        // frame expecting a tail again.
        match frames.last_mut() {
            Some(BuildFrame::List {
                remaining_elements: open,
                ..
            }) if *open == 0 => {
                *open = len;
                return Ok(DecodeStep::Continue(Request::Term));
            }
            _ => {}
        }
        if len == 0 {
            return Ok(DecodeStep::Continue(Request::Term));
        }
        Ok(DecodeStep::Descend {
            frame: BuildFrame::List {
                elements: Vec::with_capacity(len.min(64)),
                remaining_elements: len,
            },
            request: Request::Term,
        })
    }

    fn decode_string_ext(&mut self) -> Result<Term, DecodeError> {
        let len = self.read_u16()? as usize;
        // OTP's external.c: `if (n == 0) { *objp = NIL; break; }`
        if len == 0 {
            return Ok(Term::Nil);
        }
        let bytes = self.read_bytes(len)?;
        let elements = bytes
            .iter()
            .map(|&b| Term::SmallInteger(b))
            .collect::<Vec<_>>();
        Ok(Term::List {
            elements,
            tail: Box::new(Term::Nil),
        })
    }

    // ----- map -----

    fn decode_map(&mut self) -> Result<DecodeStep, DecodeError> {
        let arity = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
        if arity == 0 {
            return Ok(DecodeStep::Complete(Term::Map(Vec::new())));
        }
        Ok(DecodeStep::Descend {
            frame: BuildFrame::Map {
                pairs: Vec::with_capacity(arity.min(16)),
                pending_key: None,
                remaining_pairs: arity,
            },
            request: Request::Term,
        })
    }

    // ----- native record -----

    fn decode_native_record(&mut self) -> Result<DecodeStep, DecodeError> {
        let field_count = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
        let flags = self.read_u8()?;
        let is_exported = match flags {
            0 => false,
            1 => true,
            other => return Err(DecodeError::InvalidRecordFlags(other)),
        };
        let module = self.read_atom_term()?;
        let name = self.read_atom_term()?;

        let mut field_names = Vec::with_capacity(field_count.min(64));
        for _ in 0..field_count {
            field_names.push(self.read_atom_term()?);
        }

        if field_count == 0 {
            return Ok(DecodeStep::Complete(Term::native_record(NativeRecord {
                module,
                name,
                is_exported,
                fields: Vec::new(),
            })));
        }

        Ok(DecodeStep::Descend {
            frame: BuildFrame::NativeRecord {
                module: Some(module),
                name: Some(name),
                is_exported,
                field_names: field_names.into_iter(),
                fields: Vec::with_capacity(field_count.min(64)),
            },
            request: Request::Term,
        })
    }

    // ----- identity: Pid -----

    pub(crate) fn read_new_pid_val(&mut self) -> Result<Pid, DecodeError> {
        let node = self.read_atom_term()?;
        let id = self.read_u32()?;
        let serial = self.read_u32()?;
        let creation = self.read_u32()?;
        Ok(Pid::new(node, id, serial, creation))
    }

    pub(crate) fn read_pid_ext_val(&mut self) -> Result<Pid, DecodeError> {
        // PID_EXT: node + 4-byte id + 4-byte serial + 1-byte creation
        // OTP rejects creation > 3 via is_tiny_creation (external.c).
        let node = self.read_atom_term()?;
        let id = self.read_u32()?;
        let serial = self.read_u32()?;
        let creation_byte = self.read_u8()?;
        if creation_byte > 3 {
            return Err(DecodeError::InvalidCreation {
                tag: tag::PID_EXT,
                value: creation_byte,
            });
        }
        let creation = creation_byte as u32;
        Ok(Pid::new(node, id, serial, creation))
    }

    pub(crate) fn read_pid_for_tag(&mut self, pid_tag: u8) -> Result<Pid, DecodeError> {
        match pid_tag {
            tag::NEW_PID_EXT => self.read_new_pid_val(),
            tag::PID_EXT => self.read_pid_ext_val(),
            _ => Err(DecodeError::NewFunPidExpected {
                observed_tag: pid_tag,
            }),
        }
    }

    fn decode_new_pid(&mut self) -> Result<Term, DecodeError> {
        self.read_new_pid_val().map(Term::Pid)
    }

    fn decode_pid_ext(&mut self) -> Result<Term, DecodeError> {
        self.read_pid_ext_val().map(Term::Pid)
    }

    // ----- identity: Port -----

    pub(crate) fn read_v4_port_val(&mut self) -> Result<Port, DecodeError> {
        let node = self.read_atom_term()?;
        let id = self.read_u64()?;
        let creation = self.read_u32()?;
        Ok(Port::new(node, id, creation))
    }

    pub(crate) fn read_new_port_ext_val(&mut self) -> Result<Port, DecodeError> {
        // NEW_PORT_EXT: node + full 4-byte id + 4-byte creation. The id is
        // read as a whole u32 and kept; OTP likewise reads all four bytes
        // (external.c). Any 28-bit significance limit is a local-node
        // port-id constraint, not a rule of this wire format.
        let node = self.read_atom_term()?;
        let id32 = self.read_u32()?;
        let creation = self.read_u32()?;
        let id = id32 as u64;
        Ok(Port::new(node, id, creation))
    }

    pub(crate) fn read_port_ext_val(&mut self) -> Result<Port, DecodeError> {
        // PORT_EXT (102): node + 4-byte id + 1-byte creation
        // OTP rejects creation > 3 via is_tiny_creation (external.c).
        let node = self.read_atom_term()?;
        let id32 = self.read_u32()?;
        let creation_byte = self.read_u8()?;
        if creation_byte > 3 {
            return Err(DecodeError::InvalidCreation {
                tag: tag::PORT_EXT,
                value: creation_byte,
            });
        }
        let creation = creation_byte as u32;
        let id = id32 as u64;
        Ok(Port::new(node, id, creation))
    }

    fn decode_v4_port(&mut self) -> Result<Term, DecodeError> {
        self.read_v4_port_val().map(Term::Port)
    }

    fn decode_new_port_ext(&mut self) -> Result<Term, DecodeError> {
        self.read_new_port_ext_val().map(Term::Port)
    }

    fn decode_port_ext(&mut self) -> Result<Term, DecodeError> {
        self.read_port_ext_val().map(Term::Port)
    }

    // ----- identity: Ref -----

    pub(crate) fn read_newer_reference_val(&mut self) -> Result<Ref, DecodeError> {
        let len = self.read_u16()? as usize;
        if len > 5 {
            return Err(DecodeError::RefTooManyIds);
        }
        let node = self.read_atom_term()?;
        let creation = self.read_u32()?;
        let mut ids = [0_u32; 5];
        for id in &mut ids[..len] {
            *id = self.read_u32()?;
        }
        map_construction(Ref::new(node, creation, &ids[..len]))
    }

    pub(crate) fn read_new_reference_ext_val(&mut self) -> Result<Ref, DecodeError> {
        // NEW_REFERENCE_EXT: 2-byte Len + node + 1-byte creation + Len*4-byte ids
        // OTP rejects creation > 3 via is_tiny_creation (external.c).
        let len = self.read_u16()? as usize;
        if len > 5 {
            return Err(DecodeError::RefTooManyIds);
        }
        let node = self.read_atom_term()?;
        let creation_byte = self.read_u8()?;
        if creation_byte > 3 {
            return Err(DecodeError::InvalidCreation {
                tag: tag::NEW_REFERENCE_EXT,
                value: creation_byte,
            });
        }
        let creation = creation_byte as u32;
        let mut ids = [0_u32; 5];
        for (index, id) in ids[..len].iter_mut().enumerate() {
            *id = self.read_u32()?;
            if index == 0 && *id >= (1 << 18) {
                return Err(DecodeError::InvalidLegacyReferenceFirstWord {
                    tag: tag::NEW_REFERENCE_EXT,
                    value: *id,
                });
            }
        }
        map_construction(Ref::new(node, creation, &ids[..len]))
    }

    pub(crate) fn read_reference_ext_val(&mut self) -> Result<Ref, DecodeError> {
        // REFERENCE_EXT (101): node + 4-byte single id + 1-byte creation
        // OTP rejects creation > 3 via is_tiny_creation (external.c).
        let node = self.read_atom_term()?;
        let id = self.read_u32()?;
        if id >= (1 << 18) {
            return Err(DecodeError::InvalidLegacyReferenceFirstWord {
                tag: tag::REFERENCE_EXT,
                value: id,
            });
        }
        let creation_byte = self.read_u8()?;
        if creation_byte > 3 {
            return Err(DecodeError::InvalidCreation {
                tag: tag::REFERENCE_EXT,
                value: creation_byte,
            });
        }
        let creation = creation_byte as u32;
        map_construction(Ref::new(node, creation, &[id]))
    }

    fn decode_newer_reference(&mut self) -> Result<Term, DecodeError> {
        self.read_newer_reference_val().map(Term::Reference)
    }

    fn decode_new_reference_ext(&mut self) -> Result<Term, DecodeError> {
        self.read_new_reference_ext_val().map(Term::Reference)
    }

    fn decode_reference_ext(&mut self) -> Result<Term, DecodeError> {
        self.read_reference_ext_val().map(Term::Reference)
    }

    // ----- Export / NewFun -----

    pub(crate) fn read_export_parts(
        &mut self,
    ) -> Result<(erly_symbols::Atom, erly_symbols::Atom, u8), DecodeError> {
        let module = self.read_atom_term()?;
        let function = self.read_atom_term()?;
        // OTP decodes arity via the generic term decoder, then validates
        // `is_small(temp) && arity >= 0` (external.c). SMALL_INTEGER_EXT and
        // INTEGER_EXT are both accepted; any non-integer or negative value is
        // rejected. OTP's EXPORT_EXT decode imposes no upper bound; the 255
        // cap here is erly's own design constraint. `Export::arity` is `u8`,
        // matching the SMALL_INTEGER_EXT (0..=255) erly's encoder emits for
        // this field. OTP's MAX_ARG (erl_vm.h) does appear in the ETF decode
        // path, but it bounds NEW_FUN_EXT num_free in the sizing pass
        // (external.c), mirrored by decode_new_fun below; it never bounds
        // EXPORT_EXT arity.
        let arity_i32 = self.read_integer_term().map_err(|e| match e {
            // The value classification follows OTP's validation: a value
            // of a non-integer type (even a known tag, such as NIL_EXT)
            // or beyond the shared reader's `i32` range is an arity
            // error, while a failed read (truncated stream) and the
            // digit-byte size cap keep their own causes.
            DecodeError::UnknownTag(_) | DecodeError::IntegerOutOfRangeI32 => {
                DecodeError::InvalidExportArity
            }
            other => other,
        })?;
        if !(0..=255).contains(&arity_i32) {
            return Err(DecodeError::InvalidExportArity);
        }
        Ok((module, function, arity_i32 as u8))
    }

    fn decode_export(&mut self) -> Result<Term, DecodeError> {
        let (module, function, arity) = self.read_export_parts()?;
        Ok(Term::Export(Export {
            module,
            function,
            arity,
        }))
    }

    fn decode_new_fun(&mut self) -> Result<DecodeStep, DecodeError> {
        let size = self.read_u32()?;
        let arity = self.read_u8()?;
        let uniq: [u8; 16] = self.read_array()?;
        let index = self.read_u32()?;
        let num_free = self.read_u32()?;
        if num_free > 255 {
            return Err(DecodeError::NewFunTooManyFreeVars { declared: num_free });
        }
        let module = self.read_atom_term()?;
        // OTP's encoder emits OldIndex / OldUniq as SMALL_INTEGER_EXT or
        // INTEGER_EXT; the shared reader below (`read_integer_term`) accepts
        // the wider fixnum-producing contract documented on it.
        let old_index = self.read_integer_term()?;
        let old_uniq = self.read_integer_term()?;
        // The creator is a PID term (new or legacy). Reading it through the
        // typed pid reader before the frame opens settles the field's type
        // at its read boundary: a non-pid tag reports NewFunPidExpected
        // here instead of after an unrelated term shape decodes.
        let pid_tag = self.read_u8()?;
        let pid = self.read_pid_for_tag(pid_tag)?;
        if num_free == 0 {
            return Ok(DecodeStep::Complete(Term::new_fun(NewFun {
                size,
                arity,
                uniq,
                index,
                module,
                old_index,
                old_uniq,
                pid,
                free_vars: Vec::new(),
            })));
        }
        Ok(DecodeStep::Descend {
            frame: BuildFrame::NewFun {
                size,
                arity,
                uniq,
                index,
                module: Some(module),
                old_index,
                old_uniq,
                pid: Some(pid),
                free_vars: Vec::with_capacity(num_free as usize),
                remaining_free_vars: num_free as usize,
            },
            request: Request::Term,
        })
    }

    /// Read an integer term as i32 from any fixnum-producing tag.
    ///
    /// Used for `EXPORT_EXT` arity and `NEW_FUN_EXT` `OldIndex` / `OldUniq`
    /// fields. OTP decodes these via the generic `dec_term` and validates
    /// `is_small(temp)` (external.c:5004-5010 for export arity,
    /// external.c:5115-5130 for newfun fields), accepting any tag that
    /// produces a fixnum -- including `SMALL_BIG_EXT` and `LARGE_BIG_EXT`
    /// when the bignum value fits the fixnum range. OTP's own encoder
    /// never produces these shapes for these fields (it uses
    /// `make_small` + `enc_term` so the wire is always `SMALL_INTEGER_EXT`
    /// or `INTEGER_EXT`), but a tool builder writing a custom encoder, or
    /// a future OTP encoder change, can produce them; we mirror OTP's
    /// decode contract rather than the OTP encoder's current behavior.
    ///
    /// The erly-side storage is `i32`, which is narrower than OTP's
    /// 64-bit fixnum range; values that fit OTP fixnum but exceed `i32`
    /// surface as `IntegerOutOfRangeI32` rather than silently truncating.
    pub(crate) fn read_integer_term(&mut self) -> Result<i32, DecodeError> {
        let t = self.read_u8()?;
        match t {
            tag::SMALL_INTEGER_EXT => Ok(self.read_u8()? as i32),
            tag::INTEGER_EXT => self.read_i32(),
            tag::SMALL_BIG_EXT => {
                let n = self.read_u8()? as usize;
                self.read_bigint_as_i32(n)
            }
            tag::LARGE_BIG_EXT => {
                let n = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                if n > LARGE_BIG_DIGIT_BYTE_CAP {
                    return Err(DecodeError::BigIntTooLarge {
                        declared: n,
                        cap: LARGE_BIG_DIGIT_BYTE_CAP,
                    });
                }
                self.read_bigint_as_i32(n)
            }
            _ => Err(DecodeError::UnknownTag(t)),
        }
    }

    /// Read a `SMALL_BIG_EXT` / `LARGE_BIG_EXT` payload (sign + `n` digit
    /// bytes, little-endian) and convert to `i32`. Returns
    /// `IntegerOutOfRangeI32` when the magnitude exceeds `i32`'s range.
    /// Trailing zero-byte digits are tolerated so an encoder that pads
    /// the digit array does not falsely overflow.
    fn read_bigint_as_i32(&mut self, n: usize) -> Result<i32, DecodeError> {
        let sign_byte = self.read_u8()?;
        let negative = sign_byte != 0;
        let digits = self.read_bytes(n)?;
        // Strip trailing zero bytes; anything beyond the first 4 significant
        // bytes cannot fit i32.
        let significant_len = digits
            .iter()
            .rposition(|&b| b != 0)
            .map(|p| p + 1)
            .unwrap_or(0);
        if significant_len > 4 {
            return Err(DecodeError::IntegerOutOfRangeI32);
        }
        let mut magnitude: u64 = 0;
        for (i, &b) in digits.iter().take(significant_len).enumerate() {
            magnitude |= u64::from(b) << (i * 8);
        }
        if negative {
            // i32::MIN's magnitude is i32::MAX + 1; anything larger overflows.
            if magnitude > (i32::MAX as u64) + 1 {
                return Err(DecodeError::IntegerOutOfRangeI32);
            }
            // -magnitude as i64 fits i32 exactly when magnitude <= i32::MAX + 1.
            Ok(-(magnitude as i64) as i32)
        } else {
            i32::try_from(magnitude).map_err(|_| DecodeError::IntegerOutOfRangeI32)
        }
    }
}

impl BuildFrame {
    fn accept(&mut self, term: Term) -> Result<FrameStep, DecodeError> {
        match self {
            Self::Tuple {
                elements,
                remaining,
            } => {
                elements.push(term);
                *remaining -= 1;
                if *remaining == 0 {
                    Ok(FrameStep::Complete(Term::Tuple(core::mem::take(elements))))
                } else {
                    Ok(FrameStep::Descend(Request::Term))
                }
            }
            Self::List {
                elements,
                remaining_elements,
            } => {
                if *remaining_elements == 0 {
                    // A flat list tail continues this list: the only way
                    // one arrives here is a chain ending in a `STRING_EXT`,
                    // which decodes to a list of bytes. Erlang has no empty
                    // cons, so the tail's elements join this list and its
                    // tail is adopted. The tail is taken through `&mut`
                    // because `Term`'s manual `Drop` forbids moving fields
                    // out; the husk left behind is dropped here.
                    let mut term = term;
                    let tail = match &mut term {
                        Term::List {
                            elements: tail_elements,
                            tail: tail_tail,
                        } => {
                            elements.append(&mut core::mem::take(tail_elements));
                            core::mem::replace(tail_tail, Box::new(Term::Nil))
                        }
                        other => Box::new(core::mem::replace(other, Term::Nil)),
                    };
                    Ok(FrameStep::Complete(Term::List {
                        elements: core::mem::take(elements),
                        tail,
                    }))
                } else {
                    elements.push(term);
                    *remaining_elements -= 1;
                    Ok(FrameStep::Descend(Request::Term))
                }
            }
            Self::Map {
                pairs,
                pending_key,
                remaining_pairs,
            } => {
                if let Some(key) = pending_key.take() {
                    pairs.push((key, term));
                    *remaining_pairs -= 1;
                    if *remaining_pairs == 0 {
                        if has_duplicate_map_key(pairs) {
                            return Err(DecodeError::DuplicateMapKey);
                        }
                        Ok(FrameStep::Complete(Term::Map(core::mem::take(pairs))))
                    } else {
                        Ok(FrameStep::Descend(Request::Term))
                    }
                } else {
                    *pending_key = Some(term);
                    Ok(FrameStep::Descend(Request::Term))
                }
            }
            Self::NativeRecord {
                module,
                name,
                is_exported,
                field_names,
                fields,
            } => {
                let field_name = field_names
                    .next()
                    .expect("native-record frames retain one name per value");
                fields.push((field_name, term));
                if field_names.len() == 0 {
                    Ok(FrameStep::Complete(Term::native_record(NativeRecord {
                        module: module
                            .take()
                            .expect("a native-record frame retains its module"),
                        name: name.take().expect("a native-record frame retains its name"),
                        is_exported: *is_exported,
                        fields: core::mem::take(fields),
                    })))
                } else {
                    Ok(FrameStep::Descend(Request::Term))
                }
            }
            Self::NewFun {
                size,
                arity,
                uniq,
                index,
                module,
                old_index,
                old_uniq,
                pid,
                free_vars,
                remaining_free_vars,
            } => {
                free_vars.push(term);
                *remaining_free_vars -= 1;
                if *remaining_free_vars == 0 {
                    Ok(FrameStep::Complete(Term::new_fun(NewFun {
                        size: *size,
                        arity: *arity,
                        uniq: *uniq,
                        index: *index,
                        module: module.take().expect("a new-fun frame retains its module"),
                        old_index: *old_index,
                        old_uniq: *old_uniq,
                        pid: pid.take().expect("a new-fun frame retains its creator"),
                        free_vars: core::mem::take(free_vars),
                    })))
                } else {
                    Ok(FrameStep::Descend(Request::Term))
                }
            }
        }
    }
}

/// Wire maps with at most this many keys decode as flatmaps; larger ones
/// decode as hashmaps (`erl_map.h` `MAP_SMALL_MAP_LIMIT`, chosen by the
/// `external.c` MAP_EXT fixup).
const OTP_FLATMAP_MAX_KEYS: usize = 32;

fn has_duplicate_map_key(pairs: &[(Term, Term)]) -> bool {
    // Mirror OTP 29.1.2's MAP_EXT wire admission. `dec_term` resolves
    // NEW_FUN_EXT keys through the fun table (keyed by `(module, index,
    // arity, uniq)`, `erl_fun.c` `fun_cmp`) before the map fixup runs, so
    // identity-equal keys -- including two wire spellings that differ
    // only in legacy `old_index`/`old_uniq` -- collapse to one entry and
    // are duplicates at every map size. The identity pass matches
    // hashmaps as unordered pairs whose merge sort canonicalizes
    // ordinary keys while preserving the wire relative order of
    // fun-collision ties (`terms_wire_key_identical`): two copies of
    // an ordinary map with rotated wire pair order collapse as
    // duplicates, while the two distinct closures of the nested-map
    // witness keep their wire order and stay distinct keys. Flatmaps
    // (`<= 32` keys) additionally reject keys that are equal in the
    // exact term order: two distinct closures sharing `(module,
    // index, old_index, old_uniq)` while differing in `uniq` are
    // ordering-equal and collide in a flatmap. Live pinned-OTP
    // oracles: badarg for the rotated ordinary pair map and both
    // 2-entry collision maps, `map_size == 34` for the nested
    // closure-map outers.
    let identity_dupe = {
        let order = map_key_indices(pairs, crate::order::CompareMode::WireKeyIdentity);
        order
            .windows(2)
            .any(|adjacent| terms_wire_key_identical(&pairs[adjacent[0]].0, &pairs[adjacent[1]].0))
    };
    if identity_dupe {
        return true;
    }
    if pairs.len() > OTP_FLATMAP_MAX_KEYS {
        return false;
    }
    let order = map_key_indices(pairs, crate::order::CompareMode::Exact);
    order.windows(2).any(|adjacent| {
        crate::compare_terms_exact(&pairs[adjacent[0]].0, &pairs[adjacent[1]].0).is_eq()
    })
}

// Map ConstructionError from erly-symbols to DecodeError. Only
// `Ref::new` returns a construction error. Pid and port constructors are total.
pub(crate) fn map_construction<T>(r: Result<T, ConstructionError>) -> Result<T, DecodeError> {
    r.map_err(|e| match e {
        ConstructionError::InvalidRefLen => DecodeError::RefTooManyIds,
    })
}

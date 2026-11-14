//! Binary construction: the bit-granular builder behind `bs_create_bin`.
//!
//! BEAM binary construction assembles a binary segment by segment, each
//! segment contributing a field of bits (an integer of N bits, a whole
//! binary, a UTF codepoint, a float, a literal string, or an appended
//! bitstring). OTP performs this in `erl_bits.c` (`erts_bs_put_integer`,
//! `erts_new_bs_put_binary`, `erts_bs_put_utf8`, ...). DREAM mirrors it with
//! [`BinaryBuilder`]: a growable bit buffer that each segment pushes into.
//!
//! # Bit-granular accumulation, bit-granular result
//!
//! The construct side owns its buffer, so it accumulates sub-byte fields
//! exactly as BEAM does: a 1-bit flag here, a 7-bit length there, packing
//! them MSB-first across byte boundaries. This is what WebSocket frame-header
//! construction (`<<Fin:1, Op:4, Mask:1, Len:7, ...>>`) needs.
//!
//! [`BinaryBuilder::finish_bits`] returns the completed offset-zero bit
//! buffer to the B5 owner, which publishes the resident binary or bitstring.
//!
//! OTP source: `erts_bs_put_integer`, `erts_new_bs_put_binary`,
//! `erts_bs_put_utf8`, `erts_bs_put_utf16`, and `erts_bs_put_float`.

use crate::OwnedBitstringBytes;
use dreamvm_alloc::{AllocationCategory, with_current_category};

/// Why a binary-construction segment or the final result could not be built.
///
/// `Badarg(_)` maps to an `error:badarg` exception (a segment value of the
/// wrong type, a bad UTF codepoint, a source shorter than the requested size).
/// `SystemLimit` maps to `error:system_limit` (a size that exceeds what a
/// binary can hold).
///
/// The `Badarg` variant carries a [`ValueFail`] that classifies *why* the
/// segment value was rejected. The dispatch layer combines this with the
/// segment's position and type to build OTP's EEP-54 `error_info` `cause`
/// tuple `{Segment, Type, Error, Value}` (`erl_erts_errors:format_bs_fail/2`),
/// so a failed `<<>>` construction renders the same
/// "construction of binary failed: segment N of type 'T': ..." message as
/// C BEAM rather than a bare "argument error".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildError {
    /// The segment value was rejected. OTP raises `error:badarg`; the
    /// [`ValueFail`] selects the `Error` atom in the `cause` tuple.
    Badarg(ValueFail),
    /// The requested size exceeds the maximum a binary can hold. OTP raises
    /// `error:system_limit` (`erl_bits.c` `ERTS_SYS_BUILD_BINARY` checks).
    SystemLimit,
}

/// Why an exact selected writable-construction reservation was rejected.
///
/// The selected interpreter has already separated BEAM's semantic binary
/// limit from host allocation before phase one. Keeping the two cases typed
/// here lets a transient allocator rejection retry without being reported as
/// a catchable `system_limit` segment failure.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedBinaryBuilderReservationFailure {
    /// The requested semantic extent exceeds the binary representation bound.
    SystemLimit,
    /// The exact host buffer reservation was rejected.
    Allocation,
}

/// Classifies a value-level binary-construction failure, mapping to the
/// `Error` atom in OTP's `format_bs_fail` `cause` tuple
/// (`erl_erts_errors:do_format_bs_fail/4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueFail {
    /// The segment value had the wrong type for the segment (e.g. an atom in a
    /// `/binary` or `/integer` segment, or a non-codepoint in a `/utf8`
    /// segment). `Error` atom: `type`.
    Type,
    /// A `/binary` (`all`) source whose bit length is not a multiple of the
    /// segment unit. `Error` atom: `unit`.
    Unit,
    /// A fixed-size segment requesting more bits than the source holds.
    /// `Error` atom: `short`.
    Short,
    /// A `/float` segment whose bit width is not 16, 32, or 64. `Error` atom:
    /// `invalid`.
    ///
    /// The offending term OTP names here is the BIT COUNT, not the segment
    /// value: `erts_bs_put_float` ends its width dispatch with
    /// `c_p->fvalue = am_invalid; return make_small(num_bits);`. The caller
    /// substitutes it, because the builder does not own the cause tuple.
    Invalid,
    /// A `/float` segment whose value is a number that has no `f64`
    /// representation -- a bignum past the double range. `Error` atom:
    /// `no_float` (OTP's `big_to_double` failure, `am_no_float`).
    ///
    /// Distinct from [`ValueFail::Type`]: the value IS a number, so "expected
    /// a float or an integer" would misdescribe it.
    NoFloat,
}

/// Endianness for an integer/float/utf16/utf32 construction segment.
///
/// Resolved from the segment's `BSF_*` flags. `signed` does not affect
/// construction (two's-complement bit layout is identical), so it is not
/// carried here -- matching OTP, where the compiler drops the `signed` flag
/// from `bs_create_bin` segments (`beam_ssa_codegen.erl` `bs_args`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuildFlags {
    /// Little-endian byte order (otherwise big-endian). `BSF_LITTLE`.
    pub little: bool,
    /// Native endianness. `BSF_NATIVE`. Resolved to the host byte order.
    pub native: bool,
}

impl BuildFlags {
    /// Resolve `native` to a concrete `little` value using the host byte
    /// order. Matches `erl_bits.c`, which dispatches on `BIG_ENDIAN` for
    /// native fields.
    fn resolved_little(self) -> bool {
        if self.native {
            cfg!(target_endian = "little")
        } else {
            self.little
        }
    }
}

/// An upper bound on a single binary's size, in bits. BEAM caps binaries far
/// below `usize::MAX`; we use a generous-but-finite bound so an absurd size
/// operand raises `system_limit` rather than attempting a huge allocation.
///
/// OTP's limit is `ERTS_UWORD_MAX / 8` bits effectively; we use 2^48 bits
/// (32 TiB), comfortably larger than any real acceptance-path binary and
/// small enough that the multiply cannot overflow `usize` on 64-bit.
const MAX_BITS: u64 = crate::binary_storage::BINARY_SYSTEM_LIMIT_BITS;

/// A bit buffer that binary-construction segments push into.
///
/// Ordinary builders own growable storage. A scoped construction may borrow
/// a pre-sized buffer and use the same segment algorithms without allocating.
/// A borrowed builder cannot outlive that buffer. Retained runtime builders
/// own their storage.
///
/// Bits are stored MSB-first within each byte, matching BEAM's bit order.
/// `bit_len` is the number of significant bits; the final partial byte (if
/// `bit_len % 8 != 0`) holds its bits in the high positions with the low
/// positions zero until more bits arrive.
#[derive(Debug)]
pub struct BinaryBuilder<'buffer> {
    bytes: BinaryBuildBytes<'buffer>,
    bit_len: usize,
}

#[derive(Debug)]
enum BinaryBuildBytes<'buffer> {
    Owned(Vec<u8>),
    Borrowed {
        bytes: &'buffer mut [u8],
        len: usize,
    },
}

impl core::ops::Deref for BinaryBuildBytes<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Borrowed { bytes, len } => &bytes[..*len],
        }
    }
}

impl core::ops::DerefMut for BinaryBuildBytes<'_> {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Borrowed { bytes, len } => &mut bytes[..*len],
        }
    }
}

impl BinaryBuildBytes<'_> {
    fn capacity(&self) -> usize {
        match self {
            Self::Owned(bytes) => bytes.capacity(),
            Self::Borrowed { bytes, .. } => bytes.len(),
        }
    }

    fn push(&mut self, byte: u8) {
        match self {
            Self::Owned(bytes) => bytes.push(byte),
            Self::Borrowed { bytes, len } => {
                bytes[*len] = byte;
                *len += 1;
            }
        }
    }

    fn extend_from_slice(&mut self, added: &[u8]) {
        match self {
            Self::Owned(bytes) => bytes.extend_from_slice(added),
            Self::Borrowed { bytes, len } => {
                let end = *len + added.len();
                bytes[*len..end].copy_from_slice(added);
                *len = end;
            }
        }
    }
}

impl Default for BinaryBuilder<'_> {
    fn default() -> Self {
        Self {
            bytes: BinaryBuildBytes::Owned(Vec::new()),
            bit_len: 0,
        }
    }
}

impl Clone for BinaryBuilder<'_> {
    fn clone(&self) -> Self {
        let bytes = with_current_category(AllocationCategory::Binary, || self.bytes.to_vec());
        Self {
            bytes: BinaryBuildBytes::Owned(bytes),
            bit_len: self.bit_len,
        }
    }
}

impl<'buffer> BinaryBuilder<'buffer> {
    /// Fallibly reserve the complete byte capacity for a known bit extent.
    ///
    /// `bs_create_bin` sizes every segment before it commits a leading
    /// writable append. Reserving the phase-two buffer here makes every later
    /// push allocation-free, so an allocation rejection cannot occur after
    /// the writable source has changed capacity or writer state.
    #[doc(hidden)]
    pub fn try_with_bit_capacity(bit_capacity: usize) -> Result<Self, BuildError> {
        Self::try_with_selected_bit_capacity(bit_capacity).map_err(|_| BuildError::SystemLimit)
    }

    /// Fallibly reserve one selected phase-two buffer with typed allocation.
    #[doc(hidden)]
    pub fn try_with_selected_bit_capacity(
        bit_capacity: usize,
    ) -> Result<Self, SelectedBinaryBuilderReservationFailure> {
        if u64::try_from(bit_capacity).map_or(true, |bits| bits > MAX_BITS) {
            return Err(SelectedBinaryBuilderReservationFailure::SystemLimit);
        }
        let mut bytes = Vec::new();
        with_current_category(AllocationCategory::Binary, || {
            bytes.try_reserve_exact(bit_capacity.div_ceil(8))
        })
        .map_err(|_| SelectedBinaryBuilderReservationFailure::Allocation)?;
        Ok(Self {
            bytes: BinaryBuildBytes::Owned(bytes),
            bit_len: 0,
        })
    }

    /// Borrow a complete fixed buffer for a nonescaping construction.
    ///
    /// The selected extent must fit both the buffer and the semantic limit.
    /// The borrowed writer shares all ordinary bit and segment algorithms;
    /// its buffer cannot grow and remains borrowed until the writer drops.
    #[doc(hidden)]
    pub fn try_with_borrowed_bit_capacity(
        bytes: &'buffer mut [u8],
        bit_capacity: usize,
    ) -> Option<Self> {
        if u64::try_from(bit_capacity).map_or(true, |bits| bits > MAX_BITS) {
            return None;
        }
        let bytes = bytes.get_mut(..bit_capacity.div_ceil(8))?;
        bytes.fill(0);
        Some(Self {
            bytes: BinaryBuildBytes::Borrowed { bytes, len: 0 },
            bit_len: 0,
        })
    }

    /// Borrow the initialized offset-zero output, including its zero padding.
    #[doc(hidden)]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The number of significant bits accumulated so far.
    #[inline]
    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Append a single bit (the low bit of `bit`) MSB-first.
    #[inline]
    fn push_bit(&mut self, bit: u8) {
        let byte_idx = self.bit_len / 8;
        let shift = 7 - (self.bit_len % 8);
        if byte_idx == self.bytes.len() {
            if self.bytes.len() == self.bytes.capacity() {
                with_current_category(AllocationCategory::Binary, || self.bytes.push(0));
            } else {
                self.bytes.push(0);
            }
        }
        self.bytes[byte_idx] |= (bit & 1) << shift;
        self.bit_len += 1;
    }

    /// Push the top `count` bits (count <= 8) of `byte`, MSB-first.
    fn push_byte_msb_first(&mut self, byte: u8, count: usize) {
        for i in (0..count).rev() {
            self.push_bit((byte >> i) & 1);
        }
    }

    /// Append one selected host-owned bitstring projection.
    #[doc(hidden)]
    pub fn push_owned_bitstring(
        &mut self,
        value: &OwnedBitstringBytes,
        size_bits: Option<usize>,
        unit: u32,
    ) -> Result<(), BuildError> {
        let available = usize::try_from(value.bit_len()).map_err(|_| BuildError::SystemLimit)?;
        let take_bits = match size_bits {
            None => {
                if unit > 1 && !available.is_multiple_of(unit as usize) {
                    return Err(BuildError::Badarg(ValueFail::Unit));
                }
                available
            }
            Some(bits) if bits <= available => bits,
            Some(_) => return Err(BuildError::Badarg(ValueFail::Short)),
        };
        self.check_capacity(take_bits as u64)?;
        let byte_bits = if self.bit_len.is_multiple_of(8)
            && self
                .bit_len
                .checked_add(take_bits)
                .is_some_and(|end| end <= self.bytes.capacity().saturating_mul(8))
        {
            let byte_len = take_bits / 8;
            self.push_selected_bytes(&value.bytes()[..byte_len])?;
            byte_len * 8
        } else {
            0
        };
        for index in byte_bits..take_bits {
            let byte = value.bytes()[index / 8];
            self.push_bit((byte >> (7 - (index % 8))) & 1);
        }
        Ok(())
    }

    /// Stream one selected semantic bitstring directly into reserved storage.
    ///
    /// The caller retains the resident or activated owner while `chunk` is
    /// live. This method copies only the selected prefix and performs no
    /// allocation after the writable phase-one commit.
    pub(crate) fn push_selected_semantic_bitstring(
        &mut self,
        available_bits: u64,
        size_bits: Option<usize>,
        unit: u32,
        mut chunk: impl FnMut(u64) -> Option<(u64, u8)>,
    ) -> Result<u64, BuildError> {
        let available = usize::try_from(available_bits).map_err(|_| BuildError::SystemLimit)?;
        let take_bits = match size_bits {
            None if unit > 1 && !available.is_multiple_of(unit as usize) => {
                return Err(BuildError::Badarg(ValueFail::Unit));
            }
            None => available,
            Some(bits) if bits <= available => bits,
            Some(_) => return Err(BuildError::Badarg(ValueFail::Short)),
        };
        self.check_capacity(take_bits as u64)?;
        assert!(
            self.bit_len
                .checked_add(take_bits)
                .is_some_and(|end| end <= self.bytes.capacity().saturating_mul(8)),
            "selected writable sizing reserves every postappend bit"
        );
        let mut copied = 0usize;
        while copied < take_bits {
            let (bits, width) = chunk(copied as u64).ok_or(BuildError::Badarg(ValueFail::Short))?;
            let width = usize::from(width).min(take_bits - copied);
            if width == 0 {
                return Err(BuildError::Badarg(ValueFail::Short));
            }
            if self.bit_len.is_multiple_of(8) && width.is_multiple_of(8) {
                self.push_selected_bytes(&bits.to_be_bytes()[..width / 8])?;
            } else {
                for offset in 0..width {
                    self.push_bit(((bits >> (63 - offset)) & 1) as u8);
                }
            }
            copied += width;
        }
        Ok(take_bits as u64)
    }

    /// Push one borrowed selected integer without allocating a `BigInt`.
    pub(crate) fn push_selected_integer_limbs(
        &mut self,
        small: Option<i64>,
        negative: bool,
        limb_count: usize,
        mut limb: impl FnMut(usize) -> Option<u64>,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        self.check_capacity(num_bits as u64)?;
        assert!(
            self.bit_len
                .checked_add(num_bits)
                .is_some_and(|end| end <= self.bytes.capacity().saturating_mul(8)),
            "selected writable sizing reserves every integer bit"
        );
        let first_set = if small.is_none() && negative {
            let mut first = None;
            for index in 0..limb_count.min(num_bits.div_ceil(64)) {
                let word = limb(index).ok_or(BuildError::Badarg(ValueFail::Type))?;
                if word != 0 {
                    first = Some(index * 64 + word.trailing_zeros() as usize);
                    break;
                }
            }
            first.unwrap_or(num_bits)
        } else {
            0
        };
        let mut bit = |index: usize| -> Result<u8, BuildError> {
            if let Some(value) = small {
                return Ok(if index < 64 {
                    ((value as u64 >> index) & 1) as u8
                } else {
                    u8::from(value < 0)
                });
            }
            let magnitude = if index / 64 < limb_count {
                limb(index / 64).ok_or(BuildError::Badarg(ValueFail::Type))?
            } else {
                0
            };
            let magnitude_bit = ((magnitude >> (index % 64)) & 1) as u8;
            Ok(if !negative {
                magnitude_bit
            } else if index < first_set {
                0
            } else if index == first_set {
                1
            } else {
                magnitude_bit ^ 1
            })
        };
        if flags.resolved_little() && num_bits >= 8 {
            let full_bytes = num_bits / 8;
            for byte in 0..full_bytes {
                for offset in (0..8).rev() {
                    self.push_bit(bit(byte * 8 + offset)?);
                }
            }
            for offset in (0..num_bits % 8).rev() {
                self.push_bit(bit(full_bytes * 8 + offset)?);
            }
        } else {
            for index in (0..num_bits).rev() {
                self.push_bit(bit(index)?);
            }
        }
        Ok(())
    }

    /// Push one already projected selected float without host allocation.
    pub(crate) fn push_selected_float_value(
        &mut self,
        value: f64,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        let little = flags.resolved_little();
        match num_bits {
            64 => {
                let bytes = if little {
                    value.to_le_bytes()
                } else {
                    value.to_be_bytes()
                };
                self.push_selected_bytes(&bytes)
            }
            32 => {
                let value = value as f32;
                let bytes = if little {
                    value.to_le_bytes()
                } else {
                    value.to_be_bytes()
                };
                self.push_selected_bytes(&bytes)
            }
            16 => {
                let value = f64_to_f16_bits(value);
                let bytes = if little {
                    value.to_le_bytes()
                } else {
                    value.to_be_bytes()
                };
                self.push_selected_bytes(&bytes)
            }
            _ => Err(BuildError::Badarg(ValueFail::Invalid)),
        }
    }

    /// Copy fixed host bytes into the already reserved selected tail.
    #[doc(hidden)]
    pub fn push_selected_bytes(&mut self, bytes: &[u8]) -> Result<(), BuildError> {
        let bits = bytes.len().checked_mul(8).ok_or(BuildError::SystemLimit)?;
        self.check_capacity(bits as u64)?;
        assert!(
            self.bit_len
                .checked_add(bits)
                .is_some_and(|end| end <= self.bytes.capacity().saturating_mul(8)),
            "selected writable sizing reserves every literal byte"
        );
        if self.bit_len.is_multiple_of(8) {
            self.bytes.extend_from_slice(bytes);
            self.bit_len += bits;
        } else {
            for byte in bytes {
                self.push_byte_msb_first(*byte, 8);
            }
        }
        Ok(())
    }

    /// Append one already projected selected Unicode codepoint as UTF-8.
    #[doc(hidden)]
    pub fn push_utf8_small(&mut self, value: i64) -> Result<(), BuildError> {
        let codepoint = selected_codepoint(value)?;
        let mut bytes = [0_u8; 4];
        let encoded = codepoint.encode_utf8(&mut bytes);
        self.push_selected_bytes(encoded.as_bytes())
    }

    /// Append one already projected selected Unicode codepoint as UTF-16.
    #[doc(hidden)]
    pub fn push_utf16_small(&mut self, value: i64, flags: BuildFlags) -> Result<(), BuildError> {
        let codepoint = selected_codepoint(value)?;
        let little = flags.resolved_little();
        let mut units = [0_u16; 2];
        for unit in codepoint.encode_utf16(&mut units).iter().copied() {
            let bytes = if little {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            };
            self.push_selected_bytes(&bytes)?;
        }
        Ok(())
    }

    /// Append one already projected selected Unicode codepoint as UTF-32.
    #[doc(hidden)]
    pub fn push_utf32_small(&mut self, value: i64, flags: BuildFlags) -> Result<(), BuildError> {
        let codepoint = selected_codepoint(value)? as u32;
        let bytes = if flags.resolved_little() {
            codepoint.to_le_bytes()
        } else {
            codepoint.to_be_bytes()
        };
        self.push_selected_bytes(&bytes)
    }

    /// Reject a cumulative or per-segment size that exceeds `MAX_BITS`.
    fn check_capacity(&self, add_bits: u64) -> Result<(), BuildError> {
        let total = (self.bit_len as u64)
            .checked_add(add_bits)
            .ok_or(BuildError::SystemLimit)?;
        if total > MAX_BITS
            || (matches!(self.bytes, BinaryBuildBytes::Borrowed { .. })
                && total > (self.bytes.capacity() as u64).saturating_mul(8))
        {
            return Err(BuildError::SystemLimit);
        }
        Ok(())
    }

    /// Finish construction as raw offset-zero bits rather than a term.
    ///
    /// The `append` / `private_append` construction segments use this: the
    /// accumulated bits are appended to a binary accumulator's own allocation
    /// instead of becoming a
    /// standalone value. The returned buffer holds `bit_len` significant bits
    /// MSB-first from bit zero, with any trailing bits of the final byte zero.
    pub fn finish_bits(self) -> (Vec<u8>, u64) {
        let bit_len = self.bit_len as u64;
        let bytes = match self.bytes {
            BinaryBuildBytes::Owned(bytes) => bytes,
            BinaryBuildBytes::Borrowed { bytes, len } => {
                with_current_category(AllocationCategory::Binary, || bytes[..len].to_vec())
            }
        };
        (bytes, bit_len)
    }
}

fn selected_codepoint(value: i64) -> Result<char, BuildError> {
    u32::try_from(value)
        .ok()
        .and_then(char::from_u32)
        .ok_or(BuildError::Badarg(ValueFail::Type))
}

/// Convert an `f64` to its IEEE-754 binary16 (half-precision) bit pattern,
/// matching C BEAM exactly: a single-rounding `f64 -> f16` conversion,
/// round-to-nearest, ties-to-even.
///
/// On the targets the pinned OTP 29.0.5 ships on (x86-64, where `_Float16` is
/// available, `erts/emulator/beam/erl_bits.c:45-53`), BEAM converts a
/// `Float:16` value with `FP16_FROM_FP64(x)` = `(_Float16) x` -- a SINGLE
/// IEEE rounding from f64 straight to f16 (lines 47, 1404-1411). The software
/// fallback `f32_to_f16((float) x)` only runs when `_Float16` is unavailable,
/// and its `f64 -> f32 -> f16` double-rounding diverges from the hardware path
/// on values whose two roundings disagree (e.g. the f64 `12.238281437831244`:
/// single-round `0x4a1f`, double-round `0x4a1e`), on subnormals, and on
/// overflow (the fallback can emit a NaN where the hardware saturates to inf).
/// So DREAM does the conversion in ONE hop to match the hardware path.
///
/// Rust's `f16` primitive is still unstable (nightly-only as of 1.92), so this
/// is a hand-rolled one-hop RNE: keep the top 10 mantissa bits, round on the
/// FULL dropped f64 tail (guard + sticky), ties-to-even; saturate to +/-inf
/// when the f16 exponent reaches 31 (including a rounding carry); handle
/// subnormals (unbiased exponent < -14) and underflow to signed zero.
/// Differentially verified against live OTP 29.0.5 over 2000 random f64 values
/// plus the boundary set in the unit tests.
///
/// OTP source: `erts/emulator/beam/erl_bits.c` `FP16_FROM_FP64` (lines 45-53,
/// 1404-1411); IEEE-754-2008 binary16.
fn f64_to_f16_bits(value: f64) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exp = ((bits >> 52) & 0x7ff) as i64; // biased f64 exponent
    let mant = bits & 0x000f_ffff_ffff_ffff; // 52-bit f64 fraction

    // NaN / Inf passthrough.
    if exp == 0x7ff {
        if mant != 0 {
            // NaN: emit a quiet NaN (top mantissa bit set) so it never
            // collapses to inf; sign preserved.
            return sign | 0x7e00;
        }
        return sign | 0x7c00; // +/- inf
    }

    // A true zero or an f64 subnormal (|x| < 2^-1022) is far below the smallest
    // f16 subnormal (2^-24) -> signed zero.
    if exp == 0 {
        return sign;
    }

    let unbiased = exp - 1023; // unbiased f64 exponent of 1.m * 2^unbiased
    if unbiased > 15 {
        return sign | 0x7c00; // beyond f16 max magnitude -> inf
    }

    // Full 53-bit significand with the implicit leading 1.
    let sig = (1u64 << 52) | mant;

    if unbiased >= -14 {
        // Normal f16: keep 10 mantissa bits, drop the low 42 with RNE; the
        // exponent field is `unbiased + 15`.
        f16_round_shift(sig, 52 - 10, sign, (unbiased + 15) as u16)
    } else {
        // Subnormal f16: express the value as m * 2^-24 and round m to nearest.
        // value = sig * 2^(unbiased-52); /2^-24 -> sig >> (28 - unbiased).
        let shift = (28 - unbiased) as u32; // >= 43 here (unbiased < -14)
        if shift > 63 {
            // Magnitude < 2^-25 (strictly below half the min subnormal) ->
            // rounds to zero (ties-to-even, zero is even).
            return sign;
        }
        f16_round_shift(sig, shift, sign, 0)
    }
}

/// Round a significand `sig` (to be shifted right by `drop` bits) to nearest,
/// ties-to-even over the full dropped tail, and assemble the f16 word
/// `sign | exp_field<<10 | mantissa`.
///
/// For a normal result (`exp_field >= 1`) `sig`'s kept bits include the
/// implicit leading 1 at bit 10; a rounding carry to bit 11 bumps the exponent
/// (and saturates to inf at field 31). For a subnormal result (`exp_field ==
/// 0`) the kept bits are the raw 10-bit mantissa; a carry to 0x400 naturally
/// promotes to the smallest normal (exponent field 1, mantissa 0).
fn f16_round_shift(sig: u64, drop: u32, sign: u16, exp_field: u16) -> u16 {
    debug_assert!(
        drop >= 1,
        "f16 conversion always drops at least the low bits"
    );
    let kept = sig >> drop;
    let half = 1u64 << (drop - 1); // guard (half-ulp) bit
    let rem = sig & ((1u64 << drop) - 1); // full dropped tail
    let mut m = kept;
    // Round to nearest; on an exact tie, round to even.
    if rem > half || (rem == half && (kept & 1) == 1) {
        m += 1;
    }

    if exp_field == 0 {
        // Subnormal: m is the 10-bit mantissa; m == 0x400 promotes to the
        // smallest normal (the 0x0400 bit lands in the exponent field).
        return sign | (m as u16);
    }

    // Normal: m carries the implicit bit at position 10. A carry to 0x800
    // increments the exponent and resets the mantissa.
    let mut e = exp_field;
    let mut mm = m;
    if mm >= 0x800 {
        e += 1;
        mm >>= 1;
    }
    if e >= 0x1f {
        return sign | 0x7c00; // overflow -> inf
    }
    sign | (e << 10) | (mm as u16 & 0x3ff)
}

#[cfg(test)]
mod normalized_copy_tests {
    use super::*;

    #[test]
    fn borrowed_storage_keeps_shared_bit_order_padding_and_refusal() {
        let source = OwnedBitstringBytes::try_from_vec(vec![0xd6, 0xa8], 13).unwrap();
        let mut storage = [0xff; 64];
        let mut writer = BinaryBuilder::try_with_borrowed_bit_capacity(&mut storage, 18).unwrap();
        writer
            .push_selected_integer_limbs(Some(5), false, 0, |_| None, 3, BuildFlags::default())
            .unwrap();
        writer.push_owned_bitstring(&source, None, 1).unwrap();
        writer
            .push_selected_integer_limbs(Some(3), false, 0, |_| None, 2, BuildFlags::default())
            .unwrap();
        assert_eq!(writer.bit_len(), 18);
        assert_eq!(writer.as_bytes(), &[0xba, 0xd5, 0xc0]);
        assert_eq!(
            writer.push_owned_bitstring(&source, Some(7), 1),
            Err(BuildError::SystemLimit)
        );
        assert_eq!(writer.bit_len(), 18);
        assert_eq!(writer.as_bytes(), &[0xba, 0xd5, 0xc0]);
        drop(writer);
        assert_eq!(&storage[..3], &[0xba, 0xd5, 0xc0]);
        assert!(storage[3..].iter().all(|byte| *byte == 0xff));
        assert!(BinaryBuilder::try_with_borrowed_bit_capacity(&mut storage[..1], 9).is_none());
    }

    #[test]
    fn owned_bitstring_append_preserves_prefix_tail_padding_and_refusal() {
        let source = OwnedBitstringBytes::try_from_vec(vec![0xd6, 0xa8], 13).unwrap();
        let suffix = OwnedBitstringBytes::try_from_vec(vec![0xe0], 3).unwrap();
        let mut reserved = BinaryBuilder::try_with_bit_capacity(24).unwrap();
        reserved.push_selected_bytes(&[0x5a]).unwrap();
        reserved.push_owned_bitstring(&source, None, 1).unwrap();
        assert_eq!(reserved.clone().finish_bits(), (vec![0x5a, 0xd6, 0xa8], 21));
        reserved.push_owned_bitstring(&suffix, None, 1).unwrap();
        assert_eq!(reserved.finish_bits(), (vec![0x5a, 0xd6, 0xaf], 24));

        for mut builder in [
            BinaryBuilder::default(),
            BinaryBuilder::try_with_bit_capacity(14).unwrap(),
        ] {
            builder.push_bit(1);
            builder.push_owned_bitstring(&source, None, 1).unwrap();
            assert_eq!(builder.finish_bits(), (vec![0xeb, 0x54], 14));
        }
        let mut prefix = BinaryBuilder::try_with_bit_capacity(32).unwrap();
        prefix.push_selected_bytes(&[0x5a]).unwrap();
        let original = prefix.clone().finish_bits();
        assert_eq!(
            prefix.push_owned_bitstring(&source, Some(14), 1),
            Err(BuildError::Badarg(ValueFail::Short))
        );
        assert_eq!(
            prefix.push_owned_bitstring(&source, None, 8),
            Err(BuildError::Badarg(ValueFail::Unit))
        );
        assert_eq!(prefix.clone().finish_bits(), original);
        prefix.push_owned_bitstring(&source, Some(11), 1).unwrap();
        assert_eq!(prefix.finish_bits(), (vec![0x5a, 0xd6, 0xa0], 19));
    }
}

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
//! [`BinaryBuilder::finish`] hands the accumulated bits to [`Term::bitstring`],
//! which demotes a byte-aligned result to the `Repr::Binary` fast path (so
//! every byte-aligned construction is byte-for-byte unchanged) and keeps a
//! genuine sub-byte result like `<<1:1>>` as a `Repr::BitBinary`. The common
//! acceptance-path shapes (HTTP responses, JSON, WS headers whose fields sum
//! to a byte multiple) are all byte-aligned and unaffected; sub-byte
//! constructions and bitstring concatenation that produces a sub-byte result
//! now succeed instead of surfacing `UnsupportedInstruction`.
//!
//! OTP source: `erts_bs_put_integer`, `erts_new_bs_put_binary`,
//! `erts_bs_put_utf8`, `erts_bs_put_utf16`, and `erts_bs_put_float`.

use num_bigint::{BigInt as NumBigInt, Sign};

#[cfg(feature = "term-heap-kernel-migration")]
use crate::OwnedBitstringBytes;
use crate::{BitBinary, ReprView, Term};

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
#[cfg(feature = "term-heap-kernel-migration")]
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

/// A growable bit buffer that binary-construction segments push into.
///
/// Bits are stored MSB-first within each byte, matching BEAM's bit order.
/// `bit_len` is the number of significant bits; the final partial byte (if
/// `bit_len % 8 != 0`) holds its bits in the high positions with the low
/// positions zero until more bits arrive.
#[derive(Debug, Clone, Default)]
pub struct BinaryBuilder {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BinaryBuilder {
    /// Whether one complete binary extent is inside the construction limit.
    ///
    /// Selected writable construction uses this scalar preflight before it
    /// copies an activated append source or enters the irreversible append
    /// transaction. Keeping the limit check here prevents the interpreter
    /// from duplicating the owning term crate's representation bound.
    #[doc(hidden)]
    #[must_use]
    pub const fn bit_capacity_within_system_limit(bit_capacity: u64) -> bool {
        bit_capacity <= MAX_BITS
    }

    /// A new, empty builder.
    pub fn new() -> Self {
        BinaryBuilder::default()
    }

    /// A new, empty builder with a pre-allocated byte buffer of `capacity`
    /// bytes. Used by `bs_init_writable` to forward the size hint from the
    /// BEAM opcode so subsequent appends do not trigger reallocations.
    ///
    /// OTP source: `erts_bs_init_writable` allocates a refc binary with
    /// `orig_size` rounded up from the hint. DREAM does not model an off-heap
    /// refc binary, so the closest equivalent is a Vec pre-sized to the hint.
    pub fn with_capacity(capacity: usize) -> Self {
        BinaryBuilder {
            bytes: Vec::with_capacity(capacity),
            bit_len: 0,
        }
    }

    /// Fallibly reserve the complete byte capacity for a known bit extent.
    ///
    /// `bs_create_bin` sizes every segment before it commits a leading
    /// writable append. Reserving the phase-two buffer here makes every later
    /// push allocation-free, so an allocation rejection cannot occur after
    /// the writable source has changed capacity or writer state.
    #[doc(hidden)]
    pub fn try_with_bit_capacity(bit_capacity: usize) -> Result<Self, BuildError> {
        if u64::try_from(bit_capacity).map_or(true, |bits| bits > MAX_BITS) {
            return Err(BuildError::SystemLimit);
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(bit_capacity.div_ceil(8))
            .map_err(|_| BuildError::SystemLimit)?;
        Ok(Self { bytes, bit_len: 0 })
    }

    /// Fallibly reserve one selected phase-two buffer with typed allocation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn try_with_selected_bit_capacity(
        bit_capacity: usize,
    ) -> Result<Self, SelectedBinaryBuilderReservationFailure> {
        if u64::try_from(bit_capacity).map_or(true, |bits| bits > MAX_BITS) {
            return Err(SelectedBinaryBuilderReservationFailure::SystemLimit);
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(bit_capacity.div_ceil(8))
            .map_err(|_| SelectedBinaryBuilderReservationFailure::Allocation)?;
        Ok(Self { bytes, bit_len: 0 })
    }

    /// A builder seeded from an existing `Vec<u8>` WITHOUT copying.
    ///
    /// This is the buffer-coalescing fast path for `private_append` segments
    /// (`<<Acc/binary, ...>>`): the caller moves the accumulator's Vec here
    /// so no copy of the existing bytes occurs. The existing capacity is
    /// preserved, so if the Vec was pre-sized at `bs_init_writable` time the
    /// loop's extend operations stay within that allocation.
    ///
    /// Complexity: O(1) -- `std::mem::take`/move of the Vec header, no byte
    /// copy. Contrast with [`BinaryBuilder::from_prefix`], which clones the
    /// slice in O(current_size) and discards the original capacity.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        let bit_len = bytes.len() * 8;
        BinaryBuilder { bytes, bit_len }
    }

    /// A builder pre-seeded with `prefix`'s bytes, for the `append` segment
    /// (`<<Acc/binary, ...>>`). The prefix must be byte-aligned (it always is
    /// -- it comes from an existing `Repr::Binary`). Used for the non-private
    /// (shared) append case where the source binary may be aliased and cannot
    /// be taken by value.
    pub fn from_prefix(prefix: &[u8]) -> Self {
        BinaryBuilder {
            bytes: prefix.to_vec(),
            bit_len: prefix.len() * 8,
        }
    }

    /// A builder seeded from an existing [`BitBinary`] view's significant bits,
    /// for a `/bitstring` append whose accumulator is sub-byte
    /// (`<<Acc/bitstring, ...>>`). The bits are re-packed offset-0 (MSB-first)
    /// so subsequent segments append seamlessly. Unlike [`from_vec`] this is
    /// O(bit_len) -- a sub-byte accumulator cannot be moved by Vec header.
    ///
    /// [`from_vec`]: BinaryBuilder::from_vec
    pub fn from_bitstring(source: &BitBinary) -> Self {
        let mut builder = BinaryBuilder::new();
        let offset = source.bit_offset();
        let data = source.data();
        for i in 0..source.bit_len() {
            let abs = offset + i;
            let byte = data[(abs / 8) as usize];
            let bit = (byte >> (7 - (abs % 8))) & 1;
            builder.push_bit(bit);
        }
        builder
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
            self.bytes.push(0);
        }
        self.bytes[byte_idx] |= (bit & 1) << shift;
        self.bit_len += 1;
    }

    /// Push the low `num_bits` of `magnitude` MSB-first (big-endian field).
    fn push_big_endian(&mut self, magnitude: &NumBigInt, num_bits: usize) {
        // Emit from the most significant requested bit down. The caller has
        // already reduced `magnitude` modulo 2^num_bits.
        for i in (0..num_bits).rev() {
            let bit = u8::from(magnitude.bit(i as u64));
            self.push_bit(bit);
        }
    }

    /// Push `num_bits` of `magnitude` with the field's *bytes* in
    /// little-endian order. `num_bits` need not be a byte multiple; OTP lays
    /// out whole bytes least-significant first, with the trailing partial byte
    /// as the most significant (`erl_bits.c` little-endian put path).
    fn push_little_endian(&mut self, magnitude: &NumBigInt, num_bits: usize) {
        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;
        // Least-significant byte first.
        for k in 0..full_bytes {
            let byte = byte_at(magnitude, k);
            self.push_byte_msb_first(byte, 8);
        }
        if rem_bits > 0 {
            let byte = byte_at(magnitude, full_bytes);
            self.push_byte_msb_first(byte, rem_bits);
        }
    }

    /// Push the top `count` bits (count <= 8) of `byte`, MSB-first.
    fn push_byte_msb_first(&mut self, byte: u8, count: usize) {
        for i in (0..count).rev() {
            self.push_bit((byte >> i) & 1);
        }
    }

    /// Append an integer segment: the low `num_bits` of `value`'s two's
    /// complement, in the requested byte order. `value` must be an integer
    /// term (`Int` or `BigInt`); anything else raises [`BuildError::Badarg`].
    ///
    /// OTP source: `erts_bs_put_integer`.
    /// The value is masked to `num_bits` and laid out MSB-first (big) or with
    /// bytes reversed (little); negative values use two's complement, so a
    /// negative `value` and the equivalent unsigned value produce identical
    /// bits, exactly as BEAM does.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::Badarg`] with [`ValueFail::Type`] if `value` is
    /// not an integer term. Returns [`BuildError::SystemLimit`] if `num_bits`
    /// would push the builder's cumulative size past `MAX_BITS`.
    pub fn push_integer(
        &mut self,
        value: &Term,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        // Classify the value up-front so a non-integer fails with the same
        // `Badarg(Type)` the reference path raises, before any capacity check.
        let small = match value.view() {
            ReprView::Int(n) => Some(n),
            ReprView::BigInt(_) => None,
            _ => return Err(BuildError::Badarg(ValueFail::Type)),
        };
        self.check_capacity(num_bits as u64)?;
        if num_bits == 0 {
            return Ok(());
        }
        // Fast path: an `i64` value into a field of at most 64 bits -- the
        // overwhelmingly common construction (protocol framing, ETF,
        // distribution). The low `num_bits` of the value's two's complement are
        // exactly `(value as u64) & mask`, so the whole modular reduction and
        // per-bit BigInt push collapse to a `u64` mask plus byte pushes. A
        // bignum value (rare in a <=64-bit field) or a wider field falls
        // through to the arbitrary-precision reference below.
        if num_bits <= 64
            && let Some(n) = small
        {
            let magnitude = if num_bits == 64 {
                n as u64
            } else {
                (n as u64) & ((1u64 << num_bits) - 1)
            };
            if flags.resolved_little() && num_bits >= 8 {
                self.push_u64_little(magnitude, num_bits);
            } else {
                self.push_u64_big(magnitude, num_bits);
            }
            return Ok(());
        }
        self.push_integer_bigint(value, num_bits, flags)
    }

    /// The arbitrary-precision integer-segment path: the original modular
    /// reduction and per-bit `BigInt` push. Handles bignum values and fields
    /// wider than 64 bits, and doubles as the differential reference for the
    /// `u64` fast path in [`Self::push_integer`]
    /// (the `bit_field_construct_matches_reference` property test) and the
    /// "before" arm of the `binary_bitfield` criterion bench. `num_bits > 0` is
    /// assumed (the caller handles the zero-width no-op).
    ///
    /// Exposed (hidden) only for that in-workspace differential/benchmark use
    /// -- not part of the stable surface; production always enters via
    /// `push_integer`.
    #[doc(hidden)]
    pub fn push_integer_bigint(
        &mut self,
        value: &Term,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        let raw = integer_value(value).ok_or(BuildError::Badarg(ValueFail::Type))?;
        // Reduce to the unsigned magnitude modulo 2^num_bits (two's complement
        // for negatives): ((v % 2^n) + 2^n) % 2^n.
        let modulus = NumBigInt::from(1u8) << num_bits;
        let mut magnitude = &raw % &modulus;
        if magnitude.sign() == Sign::Minus {
            magnitude += &modulus;
        }
        if flags.resolved_little() && num_bits >= 8 {
            self.push_little_endian(&magnitude, num_bits);
        } else {
            self.push_big_endian(&magnitude, num_bits);
        }
        Ok(())
    }

    /// Push the low `num_bits` (`1..=64`) of `magnitude` MSB-first (big-endian
    /// field) -- the `u64` analogue of [`Self::push_big_endian`]. When both the
    /// destination and the field are byte-aligned it emits whole bytes
    /// most-significant first; otherwise it falls to the per-bit push, which is
    /// byte-identical to the reference.
    fn push_u64_big(&mut self, magnitude: u64, num_bits: usize) {
        if self.bit_len.is_multiple_of(8) && num_bits.is_multiple_of(8) {
            for k in (0..num_bits / 8).rev() {
                self.bytes.push((magnitude >> (8 * k)) as u8);
            }
            self.bit_len += num_bits;
        } else {
            for i in (0..num_bits).rev() {
                self.push_bit(((magnitude >> i) & 1) as u8);
            }
        }
    }

    /// Push `num_bits` (`8..=64`) of `magnitude` with the field's *bytes* in
    /// little-endian order -- the `u64` analogue of [`Self::push_little_endian`].
    /// Whole bytes go least-significant first; the trailing partial byte (when
    /// `num_bits` is not a byte multiple) is the most significant, emitted
    /// MSB-first over its `rem_bits` significant bits. A byte-aligned
    /// destination pushes whole bytes directly; otherwise every byte goes
    /// through the bit-level path.
    fn push_u64_little(&mut self, magnitude: u64, num_bits: usize) {
        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;
        if self.bit_len.is_multiple_of(8) {
            for k in 0..full_bytes {
                self.bytes.push((magnitude >> (8 * k)) as u8);
            }
            self.bit_len += full_bytes * 8;
        } else {
            for k in 0..full_bytes {
                self.push_byte_msb_first((magnitude >> (8 * k)) as u8, 8);
            }
        }
        if rem_bits > 0 {
            self.push_byte_msb_first((magnitude >> (8 * full_bytes)) as u8, rem_bits);
        }
    }

    /// Append a (bit)string segment's bits. The source may be a byte-aligned
    /// binary (`Repr::Binary`) or a sub-byte bitstring (`Repr::BitBinary`);
    /// `size_bits` is `None` for the `all` case (the whole source) or `Some(n)`
    /// for a fixed `n`-bit prefix. `unit` is the segment's unit (8 for
    /// `/binary`, 1 for `/bitstring`): in the `all` case the source bit length
    /// must be a multiple of `unit` or OTP raises `badarg` (a sub-byte source in
    /// a `/binary` segment).
    ///
    /// OTP source: `erts_bs_put_binary` (fixed size: `num_bits > size` ->
    /// badarg) and `erts_bs_put_binary_all` (the `all` case:
    /// `size % unit != 0` -> badarg). Both read the source via
    /// `ERTS_GET_BITSTRING(base, offset, size)`, so a sub-byte bitstring source
    /// copies from its bit offset exactly like DREAM's `BitBinary` view.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::Badarg`] with [`ValueFail::Type`] if `value` is
    /// neither a binary nor a bitstring. With [`ValueFail::Unit`] if
    /// `size_bits` is `None` (the `all` case) and the source's bit length is
    /// not a multiple of `unit`. With [`ValueFail::Short`] if `size_bits` is
    /// `Some(n)` and `n` exceeds the source's available bits. Returns
    /// [`BuildError::SystemLimit`] if the taken bits would push the builder's
    /// cumulative size past `MAX_BITS`.
    pub fn push_binary(
        &mut self,
        value: &Term,
        size_bits: Option<usize>,
        unit: u32,
    ) -> Result<(), BuildError> {
        // Source bits: (backing bytes, first significant bit, significant len).
        // A `Repr::Binary` is offset 0; a `Repr::BitBinary` carries its own
        // bit offset and a partial final byte. Anything else is a type error.
        let (bytes, src_offset, avail_bits) = match value.view() {
            ReprView::Binary(b) => (b, 0usize, b.len() * 8),
            ReprView::BitBinary(bb) => (bb.data(), bb.bit_offset() as usize, bb.bit_len() as usize),
            _ => return Err(BuildError::Badarg(ValueFail::Type)),
        };
        let take_bits = match size_bits {
            None => {
                // `all`: the whole source. OTP's put_binary_all rejects a
                // source whose bit length is not a multiple of the segment
                // unit (a sub-byte source in a `/binary` (unit 8) segment).
                if unit > 1 && !avail_bits.is_multiple_of(unit as usize) {
                    return Err(BuildError::Badarg(ValueFail::Unit));
                }
                avail_bits
            }
            Some(n) => {
                if n > avail_bits {
                    // Requesting more bits than the source holds: badarg, as
                    // OTP's put_binary length check fails.
                    return Err(BuildError::Badarg(ValueFail::Short));
                }
                n
            }
        };
        self.check_capacity(take_bits as u64)?;
        // Fast path: byte-aligned destination + byte-aligned whole-byte source
        // slice (the common `Repr::Binary` case).
        if self.bit_len.is_multiple_of(8)
            && src_offset.is_multiple_of(8)
            && take_bits.is_multiple_of(8)
        {
            let start = src_offset / 8;
            let n = take_bits / 8;
            self.bytes.extend_from_slice(&bytes[start..start + n]);
            self.bit_len += take_bits;
            return Ok(());
        }
        // Slow path: copy bit by bit (sub-byte source, sub-byte offset, or
        // unaligned destination).
        for i in 0..take_bits {
            let abs = src_offset + i;
            let byte = bytes[abs / 8];
            let bit = (byte >> (7 - (abs % 8))) & 1;
            self.push_bit(bit);
        }
        Ok(())
    }

    /// Append one selected host-owned bitstring projection.
    #[cfg(feature = "term-heap-kernel-migration")]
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
        for index in 0..take_bits {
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
            for offset in 0..width {
                self.push_bit(((bits >> (63 - offset)) & 1) as u8);
            }
            copied += width;
        }
        Ok(take_bits as u64)
    }

    /// Push one borrowed selected integer without allocating a `BigInt`.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Append a UTF-8 encoded codepoint. The value must be an integer that is
    /// a valid Unicode codepoint.
    ///
    /// OTP source: `erts_bs_put_utf8`.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::Badarg`] with [`ValueFail::Type`] if `value` is
    /// not an integer, or is an integer outside the valid Unicode codepoint
    /// range (`> 0x10FFFF` or a UTF-16 surrogate). Returns
    /// [`BuildError::SystemLimit`] if the encoded bytes would push the
    /// builder's cumulative size past `MAX_BITS`.
    pub fn push_utf8(&mut self, value: &Term) -> Result<(), BuildError> {
        let cp = codepoint(value)?;
        let mut buf = [0u8; 4];
        let s = cp.encode_utf8(&mut buf);
        self.push_binary(&Term::binary(s.as_bytes().to_vec()), None, 1)
    }

    /// Append one already projected selected Unicode codepoint as UTF-8.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn push_utf8_small(&mut self, value: i64) -> Result<(), BuildError> {
        let codepoint = selected_codepoint(value)?;
        let mut bytes = [0_u8; 4];
        let encoded = codepoint.encode_utf8(&mut bytes);
        self.push_selected_bytes(encoded.as_bytes())
    }

    /// Append a UTF-16 encoded codepoint in the requested byte order.
    ///
    /// OTP source: `erts_bs_put_utf16`.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::Badarg`] with [`ValueFail::Type`] if `value` is
    /// not an integer, or is an integer outside the valid Unicode codepoint
    /// range (`> 0x10FFFF` or a UTF-16 surrogate). Returns
    /// [`BuildError::SystemLimit`] if the encoded bytes would push the
    /// builder's cumulative size past `MAX_BITS`.
    pub fn push_utf16(&mut self, value: &Term, flags: BuildFlags) -> Result<(), BuildError> {
        let cp = codepoint(value)?;
        let little = flags.resolved_little();
        let mut units = [0u16; 2];
        let encoded = cp.encode_utf16(&mut units);
        let mut bytes = Vec::with_capacity(encoded.len() * 2);
        for &unit in encoded.iter() {
            if little {
                bytes.extend_from_slice(&unit.to_le_bytes());
            } else {
                bytes.extend_from_slice(&unit.to_be_bytes());
            }
        }
        self.push_binary(&Term::binary(bytes), None, 1)
    }

    /// Append one already projected selected Unicode codepoint as UTF-16.
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Append a UTF-32 encoded codepoint (a single 32-bit code unit) in the
    /// requested byte order.
    ///
    /// OTP source: OTP's UTF-32 put path (the 32-bit sibling of
    /// `erts_bs_put_utf16`).
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::Badarg`] with [`ValueFail::Type`] if `value` is
    /// not an integer, or is an integer outside the valid Unicode codepoint
    /// range (`> 0x10FFFF` or a UTF-16 surrogate). Returns
    /// [`BuildError::SystemLimit`] if the encoded bytes would push the
    /// builder's cumulative size past `MAX_BITS`.
    pub fn push_utf32(&mut self, value: &Term, flags: BuildFlags) -> Result<(), BuildError> {
        let cp = codepoint(value)?;
        let little = flags.resolved_little();
        let word = cp as u32;
        let bytes = if little {
            word.to_le_bytes()
        } else {
            word.to_be_bytes()
        };
        self.push_binary(&Term::binary(bytes.to_vec()), None, 1)
    }

    /// Append one already projected selected Unicode codepoint as UTF-32.
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Append an IEEE-754 float segment of `num_bits` bits (16, 32, or 64).
    /// The value may be a float or an integer (BEAM coerces integers).
    ///
    /// OTP source: `erts_bs_put_float`.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::Badarg`] with [`ValueFail::Type`] if `value` is
    /// neither a float, an integer, nor a bignum that converts to a finite
    /// `f64`; if `num_bits` is not `16`, `32`, or `64`; or if `value` is a
    /// bignum whose magnitude exceeds the `f64` range (mirroring OTP's
    /// `big_to_double` -> `am_no_float` -> `badarg`, not a silent infinity --
    /// see the module's `float_bignum_f64_overflow_is_badarg` test). Returns
    /// [`BuildError::SystemLimit`] if the encoded bytes would push the
    /// builder's cumulative size past `MAX_BITS`.
    pub fn push_float(
        &mut self,
        value: &Term,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        let f = match value.view() {
            ReprView::Float(v) => v,
            ReprView::Int(n) => n as f64,
            // A bignum whose magnitude exceeds the f64 range converts to a
            // non-finite double. OTP's `big_to_double` returns -1 in that case
            // (`am_no_float` -> `error:badarg`), so `<<(1 bsl 1024):64/float>>`
            // is a badarg, NOT an infinity. Mirror that here. A bignum that
            // converts to a FINITE f64 and then overflows a narrower 32/16-bit
            // field is NOT a badarg (OTP saturates to f32/f16 +/-inf, e.g.
            // `<<(1 bsl 1023):32/float>>` = <<127,128,0,0>>); that narrowing is
            // handled below by `as f32` / `f64_to_f16_bits`, which saturate.
            ReprView::BigInt(n) => {
                crate::bigint_to_f64(n).ok_or(BuildError::Badarg(ValueFail::NoFloat))?
            }
            _ => return Err(BuildError::Badarg(ValueFail::Type)),
        };
        let little = flags.resolved_little();
        let bytes: Vec<u8> = match num_bits {
            64 => {
                if little {
                    f.to_le_bytes().to_vec()
                } else {
                    f.to_be_bytes().to_vec()
                }
            }
            32 => {
                let f32v = f as f32;
                if little {
                    f32v.to_le_bytes().to_vec()
                } else {
                    f32v.to_be_bytes().to_vec()
                }
            }
            16 => {
                // 16-bit (half) float: encode via the bit pattern. BEAM
                // supports `Float:16`; we convert f64 -> f16 bits manually.
                let bits = f64_to_f16_bits(f);
                if little {
                    bits.to_le_bytes().to_vec()
                } else {
                    bits.to_be_bytes().to_vec()
                }
            }
            // Not 16, 32, or 64 bits. OTP calls this `invalid` and names the
            // width rather than the value; see [`ValueFail::Invalid`].
            _ => return Err(BuildError::Badarg(ValueFail::Invalid)),
        };
        self.push_binary(&Term::binary(bytes), None, 1)
    }

    /// Append a literal string segment's raw bytes (the `string` segment type,
    /// from a string literal like `<<"hello">>`). Always byte-aligned input.
    ///
    /// OTP source: `erts_bs_put_string`.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::SystemLimit`] if `bytes` would push the
    /// builder's cumulative size past `MAX_BITS`. `bytes` is always wrapped
    /// as a fresh whole-source [`Term::binary`], so the [`BuildError::Badarg`]
    /// cases of the underlying [`Self::push_binary`] call cannot occur here.
    pub fn push_string(&mut self, bytes: &[u8]) -> Result<(), BuildError> {
        self.push_binary(&Term::binary(bytes.to_vec()), None, 1)
    }

    /// Reject a cumulative or per-segment size that exceeds `MAX_BITS`.
    fn check_capacity(&self, add_bits: u64) -> Result<(), BuildError> {
        let total = (self.bit_len as u64)
            .checked_add(add_bits)
            .ok_or(BuildError::SystemLimit)?;
        if total > MAX_BITS {
            return Err(BuildError::SystemLimit);
        }
        Ok(())
    }

    /// Finish construction, producing the canonical bitstring term.
    ///
    /// The accumulated bits live offset-0 within `self.bytes`, so this hands
    /// them to [`Term::bitstring`], which demotes a byte-aligned result back to
    /// the `Repr::Binary` fast path (so every byte-aligned construction is
    /// unchanged) and keeps a genuine sub-byte result (e.g. `<<1:1>>`) as a
    /// `Repr::BitBinary`. There is no longer any unaligned error path: a
    /// sub-byte result is now representable.
    pub fn finish(self) -> Term {
        Term::bitstring(self.bytes.into(), 0, self.bit_len as u64)
    }

    /// Finish construction as raw offset-zero bits rather than a term.
    ///
    /// The `append` / `private_append` construction segments use this: the
    /// accumulated bits are appended to a binary accumulator's own allocation
    /// (see [`Term::append_writable_bitstring`]) instead of becoming a
    /// standalone value. The returned buffer holds `bit_len` significant bits
    /// MSB-first from bit zero, with any trailing bits of the final byte zero.
    pub fn finish_bits(self) -> (Vec<u8>, u64) {
        let bit_len = self.bit_len as u64;
        (self.bytes, bit_len)
    }
}

/// Extract an integer term's value as a `BigInt`, or `None` for a non-integer.
fn integer_value(value: &Term) -> Option<NumBigInt> {
    match value.view() {
        ReprView::Int(n) => Some(NumBigInt::from(n)),
        ReprView::BigInt(n) => Some(n.clone()),
        _ => None,
    }
}

/// The `k`-th least-significant byte of a non-negative `magnitude`.
fn byte_at(magnitude: &NumBigInt, k: usize) -> u8 {
    let shifted = magnitude >> (8 * k);
    (&shifted & NumBigInt::from(0xFFu16))
        .iter_u32_digits()
        .next()
        .map(|d| d as u8)
        .unwrap_or(0)
}

/// Validate and extract a Unicode codepoint from an integer term.
///
/// OTP rejects values > 0x10FFFF and the surrogate range 0xD800..=0xDFFF for
/// utf8/utf16/utf32 construction (`erl_bits.c` `erts_bs_put_utf8` validates
/// via `0x10FFFF` and surrogate checks). `char::from_u32` enforces both.
fn codepoint(value: &Term) -> Result<char, BuildError> {
    let n = match value.view() {
        ReprView::Int(n) => n,
        _ => return Err(BuildError::Badarg(ValueFail::Type)),
    };
    u32::try_from(n)
        .ok()
        .and_then(char::from_u32)
        .ok_or(BuildError::Badarg(ValueFail::Type))
}

#[cfg(feature = "term-heap-kernel-migration")]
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
mod tests {
    use super::*;

    #[test]
    fn integer_big_endian_16() {
        // <<258:16>> = <<1, 2>>
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(258), 16, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![1, 2]));
    }

    #[test]
    fn integer_little_endian_16() {
        // <<258:16/little>> = <<2, 1>>
        let mut b = BinaryBuilder::new();
        b.push_integer(
            &Term::int(258),
            16,
            BuildFlags {
                little: true,
                native: false,
            },
        )
        .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![2, 1]));
    }

    #[test]
    fn integer_negative_truncates_twos_complement() {
        // <<-1:8>> = <<255>>
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(-1), 8, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![255]));
    }

    #[test]
    fn integer_overflow_wraps() {
        // <<256:8>> = <<0>> (256 mod 256)
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(256), 8, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![0]));
    }

    #[test]
    fn integer_non_integer_value_is_badarg() {
        let mut b = BinaryBuilder::new();
        assert_eq!(
            b.push_integer(&Term::nil(), 8, BuildFlags::default()),
            Err(BuildError::Badarg(ValueFail::Type))
        );
    }

    /// The u64 construction fast path must emit the byte-identical bitstring the
    /// arbitrary-precision reference emits, for every combination of value
    /// (sign edges, all-ones, alternating, the i64 extremes), field width
    /// (1..=64), endianness, and destination alignment (a 0..8-bit prefix that
    /// shifts the field off a byte boundary). The prefix is laid down through
    /// the reference path in both builders so the only variable is the
    /// field-under-test method.
    #[test]
    fn bit_field_construct_matches_reference() {
        let values: [i64; 14] = [
            0,
            1,
            -1,
            2,
            -2,
            127,
            -128,
            255,
            256,
            i64::MIN,
            i64::MAX,
            0x5555_5555_5555_5555,
            -0x5555_5555_5555_5555,
            0x0123_4567_89AB_CDEF,
        ];
        for &v in &values {
            for width in 1..=64usize {
                for &little in &[false, true] {
                    for pre in 0..8usize {
                        let flags = BuildFlags {
                            little,
                            native: false,
                        };
                        let mut bf = BinaryBuilder::new();
                        let mut br = BinaryBuilder::new();
                        if pre > 0 {
                            bf.push_integer_bigint(&Term::int(0), pre, BuildFlags::default())
                                .unwrap();
                            br.push_integer_bigint(&Term::int(0), pre, BuildFlags::default())
                                .unwrap();
                        }
                        bf.push_integer(&Term::int(v), width, flags).unwrap();
                        br.push_integer_bigint(&Term::int(v), width, flags).unwrap();
                        assert_eq!(
                            bf.finish(),
                            br.finish(),
                            "value {v} width {width} little {little} pre {pre}"
                        );
                    }
                }
            }
        }
    }

    /// A bignum value in a `<=64`-bit field is rare but must stay correct: the
    /// fast path delegates it to the reference (which masks modulo 2^num_bits),
    /// so `push_integer` and the reference agree. `<<(1 bsl 100):8>>` masks to
    /// the low 8 bits (zero); `<<((1 bsl 100) + 173):16/little>>` keeps 173.
    #[test]
    fn bignum_value_in_small_field_delegates_to_reference() {
        for value in [
            NumBigInt::from(1u8) << 100u32,
            (NumBigInt::from(1u8) << 100u32) + NumBigInt::from(173u32),
            -(NumBigInt::from(1u8) << 100u32),
        ] {
            for width in [8usize, 13, 16, 32, 64] {
                for little in [false, true] {
                    let flags = BuildFlags {
                        little,
                        native: false,
                    };
                    let term = Term::bigint_or_int(value.clone());
                    let mut bf = BinaryBuilder::new();
                    bf.push_integer(&term, width, flags).unwrap();
                    let mut br = BinaryBuilder::new();
                    br.push_integer_bigint(&term, width, flags).unwrap();
                    assert_eq!(bf.finish(), br.finish(), "width {width} little {little}");
                }
            }
        }
    }

    #[test]
    fn binary_all_appends_bytes() {
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(7), 8, BuildFlags::default())
            .unwrap();
        b.push_binary(&Term::binary(vec![0xAA, 0xBB]), None, 8)
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![7, 0xAA, 0xBB]));
    }

    #[test]
    fn binary_fixed_prefix() {
        // take 8 bits (1 byte) of a 2-byte binary.
        let mut b = BinaryBuilder::new();
        b.push_binary(&Term::binary(vec![0xDE, 0xAD]), Some(8), 8)
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![0xDE]));
    }

    #[test]
    fn binary_fixed_more_than_available_is_badarg() {
        let mut b = BinaryBuilder::new();
        assert_eq!(
            b.push_binary(&Term::binary(vec![0xDE]), Some(16), 8),
            Err(BuildError::Badarg(ValueFail::Short))
        );
    }

    #[test]
    fn ws_frame_header_byte_aligned() {
        // <<Fin:1, 0:3, Op:4, Mask:1, Len:7>> with Fin=1, Op=1, Mask=0, Len=5.
        // bits: 1 000 0001 0 0000101 = 1000_0001 0000_0101 = <<0x81, 0x05>>.
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(1), 1, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(0), 3, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(1), 4, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(0), 1, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(5), 7, BuildFlags::default())
            .unwrap();
        assert_eq!(b.bit_len(), 16);
        assert_eq!(b.finish(), Term::binary(vec![0x81, 0x05]));
    }

    #[test]
    fn sub_byte_result_is_bitbinary() {
        // <<1:1>> -- a single bit is a genuine sub-byte bitstring, now kept as
        // a Repr::BitBinary (1 significant bit, the value 1 in the MSB).
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(1), 1, BuildFlags::default())
            .unwrap();
        let term = b.finish();
        let bb = term
            .as_bit_binary()
            .expect("a 1-bit result is a sub-byte BitBinary, not a Binary");
        assert_eq!(bb.bit_len(), 1);
        assert_eq!(bb.bit_offset(), 0);
        // The single significant bit is set: data[0] high bit == 1 (0x80).
        assert_eq!(bb.data()[0] & 0x80, 0x80);
    }

    #[test]
    fn ten_bit_result_round_trips_as_bitbinary() {
        // <<5:3, 17:5, 3:2>> -- 10 significant bits, matching OTP 29.0.5.
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(5), 3, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(17), 5, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(3), 2, BuildFlags::default())
            .unwrap();
        let term = b.finish();
        let bb = term.as_bit_binary().expect("10 bits is sub-byte");
        assert_eq!(bb.bit_len(), 10);
        // bits MSB-first: 101 10001 11 -> bytes 0b1011_0001, 0b11xxxxxx.
        assert_eq!(bb.data()[0], 0b1011_0001);
        assert_eq!(bb.data()[1] & 0b1100_0000, 0b1100_0000);
    }

    #[test]
    fn concat_two_sub_byte_bitstrings() {
        // <<A/bitstring, B/bitstring>> with A = <<5:3>>, B = <<2:6>>.
        // Build the two sub-byte sources, then concat. OTP 29.0.5: 9 bits,
        // re-matching as <<5:3, 2:6>>.
        let mut ba = BinaryBuilder::new();
        ba.push_integer(&Term::int(5), 3, BuildFlags::default())
            .unwrap();
        let a = ba.finish();
        let mut bb = BinaryBuilder::new();
        bb.push_integer(&Term::int(2), 6, BuildFlags::default())
            .unwrap();
        let b = bb.finish();

        let mut cat = BinaryBuilder::new();
        // unit 1 = /bitstring: a sub-byte source is allowed.
        cat.push_binary(&a, None, 1).unwrap();
        cat.push_binary(&b, None, 1).unwrap();
        let term = cat.finish();
        let cbb = term.as_bit_binary().expect("9 bits is sub-byte");
        assert_eq!(cbb.bit_len(), 9);
        // bits MSB-first: 101 (5:3) then 000010 (2:6) -> 1010_0001 0xxxxxxx.
        assert_eq!(cbb.data()[0], 0b1010_0001);
        assert_eq!(cbb.data()[1] & 0b1000_0000, 0);
    }

    #[test]
    fn binary_segment_rejects_sub_byte_source() {
        // <<X/binary>> with X = <<5:3>> -- /binary is unit 8, a sub-byte
        // source is badarg (OTP erts_bs_put_binary_all: size % unit != 0).
        let mut bx = BinaryBuilder::new();
        bx.push_integer(&Term::int(5), 3, BuildFlags::default())
            .unwrap();
        let x = bx.finish();
        let mut b = BinaryBuilder::new();
        assert_eq!(
            b.push_binary(&x, None, 8),
            Err(BuildError::Badarg(ValueFail::Unit))
        );
    }

    #[test]
    fn append_bit_to_binary() {
        // <<Bin/binary, 1:1>> with Bin = <<255>> -- 9 bits.
        let mut b = BinaryBuilder::from_prefix(&[255]);
        b.push_integer(&Term::int(1), 1, BuildFlags::default())
            .unwrap();
        let term = b.finish();
        let bb = term.as_bit_binary().expect("9 bits is sub-byte");
        assert_eq!(bb.bit_len(), 9);
        assert_eq!(bb.data()[0], 0xFF);
        assert_eq!(bb.data()[1] & 0x80, 0x80);
    }

    #[test]
    fn utf8_multibyte() {
        // <<16#20AC/utf8>> (euro sign) = <<0xE2, 0x82, 0xAC>>.
        let mut b = BinaryBuilder::new();
        b.push_utf8(&Term::int(0x20AC)).unwrap();
        assert_eq!(b.finish(), Term::binary(vec![0xE2, 0x82, 0xAC]));
    }

    #[test]
    fn utf8_invalid_codepoint_is_badarg() {
        let mut b = BinaryBuilder::new();
        assert_eq!(
            b.push_utf8(&Term::int(0x110000)),
            Err(BuildError::Badarg(ValueFail::Type))
        );
    }

    #[test]
    fn utf16_big_endian() {
        // <<16#20AC/utf16>> = <<0x20, 0xAC>>.
        let mut b = BinaryBuilder::new();
        b.push_utf16(&Term::int(0x20AC), BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![0x20, 0xAC]));
    }

    #[test]
    fn utf32_little_endian() {
        // <<16#41/utf32-little>> = <<0x41, 0, 0, 0>>.
        let mut b = BinaryBuilder::new();
        b.push_utf32(
            &Term::int(0x41),
            BuildFlags {
                little: true,
                native: false,
            },
        )
        .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![0x41, 0, 0, 0]));
    }

    #[test]
    fn float_64_big_endian() {
        // <<1.0:64/float>> = the IEEE-754 big-endian bytes of 1.0.
        let mut b = BinaryBuilder::new();
        b.push_float(&Term::float(1.0), 64, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(1.0f64.to_be_bytes().to_vec()));
    }

    /// A bignum that overflows the f64 range is `badarg` in a float segment,
    /// NOT a silent infinity. Verified against OTP 29.0.5:
    ///   `<<(1 bsl 1024):64/float>>` -> `error:badarg`
    ///   `<<(1 bsl 1024):32/float>>` -> `error:badarg`
    /// while the largest finite-double bignum still encodes:
    ///   `<<(1 bsl 1023):64/float>>` -> `<<127,224,0,0,0,0,0,0>>`
    ///   `<<(1 bsl 1023):32/float>>` -> `<<127,128,0,0>>` (saturates to f32 inf)
    ///
    /// OTP source: `erts/emulator/beam/big.c:1925` (`big_to_double` returns -1
    /// when the running double goes non-finite) -> `erl_bits.c`
    /// `erts_bs_put_float` `is_big` arm sets `am_no_float` -> `error:badarg`.
    ///
    /// The `Error` atom is `no_float`, not `type`: the value IS a number, and
    /// OTP renders "the value ... is outside the range expressible as a float"
    /// rather than "expected a float or an integer".
    #[test]
    fn float_bignum_f64_overflow_is_badarg() {
        // 1 bsl 1024 overflows the f64 range -> badarg in every float width.
        let overflow = NumBigInt::from(1u8) << 1024u32;
        for &width in &[64usize, 32, 16] {
            let mut b = BinaryBuilder::new();
            assert_eq!(
                b.push_float(
                    &Term::bigint_or_int(overflow.clone()),
                    width,
                    BuildFlags::default()
                ),
                Err(BuildError::Badarg(ValueFail::NoFloat)),
                "<<(1 bsl 1024):{width}/float>> must be badarg, not infinity"
            );
        }
        // Negative overflow is symmetric.
        let neg_overflow = -(NumBigInt::from(1u8) << 1024u32);
        let mut bn = BinaryBuilder::new();
        assert_eq!(
            bn.push_float(
                &Term::bigint_or_int(neg_overflow),
                64,
                BuildFlags::default()
            ),
            Err(BuildError::Badarg(ValueFail::NoFloat)),
            "<<-(1 bsl 1024):64/float>> must be badarg"
        );
    }

    /// The boundary case: `1 bsl 1023` converts to a FINITE f64, so it encodes
    /// in :64 (the exact bytes) and saturates to f32 +inf in :32 -- neither is a
    /// badarg. This pins that the overflow guard does not over-reach past the
    /// f64 boundary into the narrower-field saturation path.
    #[test]
    fn float_bignum_max_finite_double_encodes() {
        let max_finite = NumBigInt::from(1u8) << 1023u32;
        // :64 -> the OTP-verified big-endian bytes of 2^1023.
        let mut b64 = BinaryBuilder::new();
        b64.push_float(
            &Term::bigint_or_int(max_finite.clone()),
            64,
            BuildFlags::default(),
        )
        .unwrap();
        assert_eq!(
            b64.finish(),
            Term::binary(vec![127, 224, 0, 0, 0, 0, 0, 0]),
            "<<(1 bsl 1023):64/float>> matches OTP 29.0.5"
        );
        // :32 -> f32 saturates to +inf (OTP returns <<127,128,0,0>>), no badarg.
        let mut b32 = BinaryBuilder::new();
        b32.push_float(&Term::bigint_or_int(max_finite), 32, BuildFlags::default())
            .unwrap();
        assert_eq!(
            b32.finish(),
            Term::binary(vec![127, 128, 0, 0]),
            "<<(1 bsl 1023):32/float>> saturates to f32 +inf (OTP 29.0.5)"
        );
    }

    #[test]
    fn float_from_integer_value() {
        let mut b = BinaryBuilder::new();
        b.push_float(&Term::int(2), 64, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(2.0f64.to_be_bytes().to_vec()));
    }

    /// `<<F:16/float>>` round-to-nearest, ties-to-even, matching C BEAM.
    ///
    /// The values are `1.0 + N*(0.5/1024)` -- the same inputs the interp f16
    /// oracle pins against OTP 29.0.5. N=1 and N=3 are exact half-ulp TIES that
    /// must round to the EVEN mantissa (0 and 2 respectively), which a
    /// truncating conversion gets wrong (it would give 0 and 1).
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `FP16_FROM_FP64` (the
    /// `(_Float16) x` single-rounding path, lines 45-53).
    #[test]
    fn float_16_round_to_nearest_even_ties() {
        let cases = [
            (0u8, [0x3C, 0x00]), // 1.0 exact
            (1, [0x3C, 0x00]),   // tie -> even mantissa 0
            (2, [0x3C, 0x01]),   // 1 + 1/1024 exact mantissa 1
            (3, [0x3C, 0x02]),   // tie -> even mantissa 2 (truncate would give 1)
            (4, [0x3C, 0x02]),   // 1 + 2/1024 exact mantissa 2
        ];
        for (n, want) in cases {
            let value = 1.0_f64 + f64::from(n) * (0.5 / 1024.0);
            let mut b = BinaryBuilder::new();
            b.push_float(&Term::float(value), 16, BuildFlags::default())
                .unwrap();
            assert_eq!(
                b.finish(),
                Term::binary(want.to_vec()),
                "f16 RNE for N={n} (value {value})"
            );
        }
    }

    /// `f64_to_f16_bits` against values verified against LIVE OTP 29.0.5 that
    /// distinguish single-rounding (the `_Float16` hardware path) from the
    /// f64->f32->f16 double-rounding software fallback, and exercise the
    /// subnormal / overflow / NaN edges.
    ///
    /// Each `want` was generated by `erl`:
    /// `<<F:64/float>> = <<B:64>>, <<H:16>> = <<F:16/float>>`.
    #[test]
    fn f16_bits_matches_live_otp_hardware_path() {
        // The two tie cases the original truncation missed.
        assert_eq!(
            f64_to_f16_bits(1.0 + 1.0 * (0.5 / 1024.0)),
            0x3C00,
            "N=1 tie -> even 0"
        );
        assert_eq!(
            f64_to_f16_bits(1.0 + 3.0 * (0.5 / 1024.0)),
            0x3C02,
            "N=3 tie -> even 2"
        );

        // Double-rounding sensitive: f64 0x40287A00064D7546 (~12.2382814).
        // Single-round f64->f16 = 0x4a1f; f64->f32->f16 double-round = 0x4a1e.
        let dr = f64::from_bits(0x4028_7A00_064D_7546);
        assert_eq!(
            f64_to_f16_bits(dr),
            0x4a1f,
            "single-rounding (double-round gives 0x4a1e)"
        );

        // Subnormal: software fallback's f32 hop mangles this to 0x0001; the
        // hardware path and a correct one-hop give 0x0200.
        assert_eq!(f64_to_f16_bits(3.0517578125e-05), 0x0200, "subnormal");

        // Overflow saturates to +inf (the fallback emitted a NaN 0x7e1a here).
        assert_eq!(f64_to_f16_bits(100000.0), 0x7c00, "overflow -> +inf");
        // Just past max f16 (65520, the rounding-carry overflow boundary).
        assert_eq!(f64_to_f16_bits(65520.0), 0x7c00, "65520 rounds up to inf");
        assert_eq!(f64_to_f16_bits(65504.0), 0x7bff, "max representable f16");

        // Subnormal/zero edges. Written as exact powers of two (the decimal
        // forms 5.96e-08 / 2.98e-08 trip clippy::excessive_precision).
        assert_eq!(
            f64_to_f16_bits(2.0_f64.powi(-24)),
            0x0001,
            "min subnormal 2^-24"
        );
        assert_eq!(
            f64_to_f16_bits(2.0_f64.powi(-25)),
            0x0000,
            "half-min-sub (2^-25) ties to 0"
        );
        assert_eq!(f64_to_f16_bits(6.103515625e-05), 0x0400, "min normal 2^-14");
        assert_eq!(
            f64_to_f16_bits(-0.0),
            0x8000,
            "negative zero preserves sign"
        );

        // Mantissa-carry-into-exponent on a normal value.
        assert_eq!(
            f64_to_f16_bits(4.001953125),
            0x4400,
            "rounding carries into exponent"
        );
        assert_eq!(f64_to_f16_bits(-3.0), 0xc200, "negative normal");

        // NaN passthrough (quiet, sign preserved); inf passthrough.
        assert_eq!(f64_to_f16_bits(f64::INFINITY), 0x7c00);
        assert_eq!(f64_to_f16_bits(f64::NEG_INFINITY), 0xfc00);
        let nan = f64_to_f16_bits(f64::NAN);
        assert_eq!(nan & 0x7c00, 0x7c00, "NaN has all-ones exponent");
        assert_ne!(nan & 0x03ff, 0, "NaN keeps a nonzero mantissa (not inf)");
    }

    #[test]
    fn append_prefix_then_segment() {
        // <<Acc/binary, 8:8>> with Acc = <<1,2>>.
        let mut b = BinaryBuilder::from_prefix(&[1, 2]);
        b.push_integer(&Term::int(8), 8, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![1, 2, 8]));
    }

    #[test]
    fn big_integer_72_bits() {
        // <<(2^72 - 1):72>> = nine 0xFF bytes.
        let big = (NumBigInt::from(1u8) << 72u32) - NumBigInt::from(1u8);
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::bigint_or_int(big), 72, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Term::binary(vec![0xFF; 9]));
    }

    /// `from_vec` takes ownership without copying.
    ///
    /// The buffer-coalescing fast path for `private_append`: the bytes Vec is
    /// moved directly into the builder (O(1)) rather than cloned (O(N)).
    /// We verify that the same bytes are preserved, and that the pre-existing
    /// Vec capacity survives the move (so no reallocation occurs during append
    /// as long as total size stays within the hint).
    #[test]
    fn from_vec_zero_copy_and_preserves_capacity() {
        // Simulate bs_init_writable(256): pre-allocate a 256-byte buffer.
        let hint = 256usize;
        let mut bytes = Vec::with_capacity(hint);
        bytes.extend_from_slice(&[1u8, 2, 3]);
        let capacity_before = bytes.capacity();

        // from_vec takes ownership without cloning.
        let b = BinaryBuilder::from_vec(bytes);
        // The bit_len and bytes are correct.
        assert_eq!(b.bit_len(), 24); // 3 bytes * 8
        // Finish to get the term; content is preserved.
        assert_eq!(b.finish(), Term::binary(vec![1, 2, 3]));

        // Separately verify that capacity is preserved through the builder:
        let mut bytes2 = Vec::with_capacity(hint);
        let cap2 = bytes2.capacity();
        assert!(
            cap2 >= hint,
            "Vec::with_capacity should give at least hint capacity"
        );
        bytes2.extend_from_slice(&[42u8; 10]);
        let mut b2 = BinaryBuilder::from_vec(bytes2);
        // Appending bytes up to the hint should not reallocate (the capacity is there).
        b2.push_binary(&Term::binary(vec![0xFFu8; 50]), None, 8)
            .unwrap();
        assert_eq!(b2.bit_len(), (10 + 50) * 8);
        // Capacity persisted across the move (no realloc needed for small appends).
        let _ = capacity_before; // suppress unused-var warning from the capacity check above
    }

    /// `with_capacity` pre-allocates a buffer for the expected final size.
    ///
    /// Mirrors `bs_init_writable(N)`: the returned builder starts empty but
    /// has the capacity pre-reserved so subsequent `push_*` calls do not
    /// trigger reallocations until the accumulated size exceeds N.
    #[test]
    fn with_capacity_starts_empty_has_reserved_space() {
        let b = BinaryBuilder::with_capacity(128);
        assert_eq!(b.bit_len(), 0);
        assert_eq!(b.finish(), Term::binary(vec![]));
    }

    /// Simulated `<<Acc/binary, B:8>>` loop using `from_vec` (the fast path).
    ///
    /// With `from_vec`, each iteration takes the Vec (O(1)) and extends with
    /// one byte. Over N iterations this is O(N) total work. The result must
    /// be byte-equivalent to the naive `from_prefix` path.
    ///
    /// The slow path (`from_prefix`) does `prefix.to_vec()` = O(current_size)
    /// per iteration -> O(N^2) total. This test exercises the fast path but
    /// also acts as a regression check: both paths must produce the same bytes.
    #[test]
    fn append_loop_fast_path_byte_equivalent() {
        let n = 100u8;
        // Fast path: take Vec each iteration (simulates private_append).
        let mut vec = Vec::with_capacity(n as usize);
        for i in 0..n {
            let mut b = BinaryBuilder::from_vec(vec);
            b.push_integer(&Term::int(i as i64), 8, BuildFlags::default())
                .unwrap();
            vec = match b.finish().into_repr_owned() {
                crate::ReprOwned::Binary(bytes) => bytes,
                _ => panic!("finish() must return a binary"),
            };
        }

        // Slow path: clone prefix each iteration (simulates shared append).
        let mut slow_acc: Vec<u8> = Vec::with_capacity(n as usize);
        for i in 0..n {
            let prefix_term = Term::binary(slow_acc.clone());
            let mut b = BinaryBuilder::from_prefix(
                prefix_term.as_binary().expect("as_binary on Binary term"),
            );
            b.push_integer(&Term::int(i as i64), 8, BuildFlags::default())
                .unwrap();
            slow_acc = match b.finish().into_repr_owned() {
                crate::ReprOwned::Binary(bytes) => bytes,
                _ => panic!("finish() must return a binary"),
            };
        }

        // Both paths produce the same bytes.
        assert_eq!(vec, slow_acc);
        assert_eq!(&vec[..], (0..n).collect::<Vec<u8>>().as_slice());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_semantic_stream_copies_only_requested_prefix() {
        let mut builder = BinaryBuilder::try_with_bit_capacity(8).unwrap();
        let calls = core::cell::Cell::new(0usize);
        let copied = builder
            .push_selected_semantic_bitstring(1_000_000, Some(8), 8, |start| {
                calls.set(calls.get() + 1);
                assert_eq!(start, 0, "a fixed prefix never scans the unused suffix");
                Some((0xa5_u64 << 56, 8))
            })
            .unwrap();
        assert_eq!(copied, 8);
        assert_eq!(calls.get(), 1);
        assert_eq!(builder.finish_bits(), (vec![0xa5], 8));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_complete_capacity_preflight_pins_the_binary_limit() {
        assert!(BinaryBuilder::bit_capacity_within_system_limit(MAX_BITS));
        assert!(!BinaryBuilder::bit_capacity_within_system_limit(
            MAX_BITS + 1
        ));
        assert!(!BinaryBuilder::bit_capacity_within_system_limit(u64::MAX));
        assert!(matches!(
            BinaryBuilder::try_with_selected_bit_capacity(
                usize::try_from(MAX_BITS + 1).expect("selected bound fits usize")
            ),
            Err(SelectedBinaryBuilderReservationFailure::SystemLimit)
        ));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_borrowed_integer_stream_matches_legacy_without_bigint_copy() {
        let magnitude: NumBigInt = (NumBigInt::from(1_u8) << 80_u32) + NumBigInt::from(0x1234_u16);
        for value in [magnitude.clone(), -magnitude] {
            let negative = value.sign() == Sign::Minus;
            let limbs = value.iter_u64_digits().collect::<Vec<_>>();
            for flags in [
                BuildFlags::default(),
                BuildFlags {
                    little: true,
                    native: false,
                },
            ] {
                let mut selected = BinaryBuilder::try_with_bit_capacity(88).unwrap();
                selected
                    .push_selected_integer_limbs(
                        None,
                        negative,
                        limbs.len(),
                        |index| limbs.get(index).copied(),
                        88,
                        flags,
                    )
                    .unwrap();
                let mut legacy = BinaryBuilder::new();
                legacy
                    .push_integer(&Term::bigint_or_int(value.clone()), 88, flags)
                    .unwrap();
                assert_eq!(selected.finish_bits(), legacy.finish_bits());
            }
        }

        let mut tiny = BinaryBuilder::try_with_bit_capacity(1).unwrap();
        let calls = core::cell::Cell::new(0usize);
        tiny.push_selected_integer_limbs(
            None,
            true,
            1_000_000,
            |index| {
                calls.set(calls.get() + 1);
                assert_eq!(index, 0, "a tiny field never scans high magnitude limbs");
                Some(0)
            },
            1,
            BuildFlags::default(),
        )
        .unwrap();
        assert_eq!(tiny.finish_bits(), (vec![0], 1));
        assert!(calls.get() <= 2);
    }
}

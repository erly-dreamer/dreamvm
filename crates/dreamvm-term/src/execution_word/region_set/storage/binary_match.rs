//! Safe binary-match sources, cursors and scalar extraction.
//!
//! Backing access uses the parent storage kernel's original checked lease
//! operations. Raw descriptors, owner admission and match-context installation
//! remain in that kernel.

#![forbid(unsafe_code)]

use super::*;

/// Immutable byte input independent of a resident heap loan.
///
/// Inline binaries keep their bytes in fixed storage. Larger binaries retain
/// the exact backing owner and byte window without copying the payload.
/// This input grants no term projection or heap mutation authority.
#[doc(hidden)]
pub struct RegionSetBinaryInput {
    backing: BinaryInputBacking,
}

enum BinaryInputBacking {
    Inline {
        bytes: [u8; 64],
        len: usize,
    },
    Leased {
        owner: BinaryOwnerLease,
        start: usize,
        end: usize,
    },
}

impl RegionSetBinaryInput {
    pub(super) fn inline(bytes: [u8; 64], len: usize) -> Self {
        debug_assert!(len <= bytes.len());
        Self {
            backing: BinaryInputBacking::Inline { bytes, len },
        }
    }

    pub(super) fn leased(
        owner: BinaryOwnerLeaseRef<'_>,
        bit_start: u64,
        bit_len: u64,
        maximum_bytes: usize,
    ) -> Result<Option<Self>, RegionSetTermProjectionRejection> {
        if !bit_start.is_multiple_of(8) || !bit_len.is_multiple_of(8) {
            return Ok(None);
        }
        let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        let len = usize::try_from(bit_len / 8).map_err(|_| malformed())?;
        if len > maximum_bytes {
            return Ok(None);
        }
        let start = usize::try_from(bit_start / 8).map_err(|_| malformed())?;
        let end = start.checked_add(len).ok_or_else(malformed)?;
        owner
            .accessible_bytes()
            .get(start..end)
            .ok_or_else(malformed)?;
        let owner = owner.clone_pinned_exact().map_err(|_| malformed())?;
        Ok(Some(Self {
            backing: BinaryInputBacking::Leased { owner, start, end },
        }))
    }

    /// Lend the retained exact byte extent without a resident source borrow.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.backing {
            BinaryInputBacking::Inline { bytes, len } => &bytes[..*len],
            BinaryInputBacking::Leased { owner, start, end } => {
                &owner.accessible_bytes()[*start..*end]
            }
        }
    }
}

impl RetainedBinaryRange {
    /// Retain an already qualified immutable binary source and its exact window.
    ///
    /// # Errors
    /// Returns checked extent, allocation or backing-owner admission refusal.
    #[doc(hidden)]
    pub fn try_from_prepared_source(
        source: PreparedResidentBinaryMatchSource,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        Self::from_source(RetainedBinaryRangeOrigin::Source, source)
    }
}

pub(super) enum BinaryMatchLease<'source> {
    Owned(ResidentBinaryLeaseDescriptor),
    Borrowed(ResidentBinaryLeaseRef<'source>),
}

impl BinaryMatchLease<'_> {
    pub(super) fn owner(&self) -> BinaryOwnerLeaseRef<'_> {
        match self {
            Self::Owned(descriptor) => descriptor.owner.read(),
            Self::Borrowed(descriptor) => descriptor.owner(),
        }
    }
}

pub(super) enum PreparedResidentBinaryMatchBacking<'source> {
    Inline(OwnedBinaryBytes),
    Leased {
        descriptor: BinaryMatchLease<'source>,
        bit_start: u64,
    },
}

/// Move-only source authority for one selected binary-match instruction.
///
/// Inline payloads copy at most the fixed 512-bit resident threshold. Larger
/// payloads borrow one typed binary lease for the operation or retain an
/// immutable lease for an owned snapshot. The current cursor and
/// every extracted binary range are scalar offsets relative to this source;
/// no execution word, owner coordinate, or legacy owning term is retained.
#[doc(hidden)]
#[must_use = "a prepared binary match source must be built or retired"]
pub struct ResidentBinaryMatchSource<'source> {
    pub(super) root_alias_eligible: bool,
    pub(super) match_root_eligible: bool,
    pub(super) match_area_root: bool,
    pub(super) original_context_cursor: Option<(u64, u64)>,
    pub(super) backing: PreparedResidentBinaryMatchBacking<'source>,
    pub(super) bit_len: u64,
    pub(super) bit_position: u64,
    pub(super) bit_end: u64,
}

/// Borrowed scalar context/window for one uninterrupted owner read.
/// Its cursor is the original context's Cell; no snapshot cursor is authority.
#[doc(hidden)]
pub struct RegionSetScalarBinaryMatch<'loan> {
    pub(super) word: ExecutionWord,
    pub(super) source: ResidentBinaryMatchSource<'loan>,
    pub(super) cursor: &'loan Cell<u64>,
}
impl RegionSetScalarBinaryMatch<'_> {
    /// Test the original inert word before reusing this borrow.
    #[inline]
    pub fn matches_word(&self, word: ExecutionWord) -> bool {
        self.word == word
    }
    /// Run pure preparation and optionally publish its checked cursor.
    /// A declined or failed preparation preserves the original cursor.
    /// # Errors
    /// Rejects invalid cursor state or a preparation error before publication.
    #[inline]
    pub fn with_source<R>(
        &mut self,
        prepare: impl for<'source> FnOnce(
            &mut ResidentBinaryMatchSource<'source>,
        )
            -> Result<(R, bool), RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        if !self.source.set_bit_position(self.cursor.get()) {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        let (result, commit) = prepare(&mut self.source)?;
        if commit {
            self.cursor.set(self.source.bit_position());
        }
        Ok(result)
    }
}

impl ResidentBinaryMatchSource<'_> {
    /// Retain a portable immutable snapshot after a scoped evaluation.
    /// # Errors
    /// Returns a rejection if the borrowed backing cannot be pinned.
    #[doc(hidden)]
    pub fn into_owned(
        self,
    ) -> Result<PreparedResidentBinaryMatchSource, RegionSetTermProjectionRejection> {
        let backing = match self.backing {
            PreparedResidentBinaryMatchBacking::Inline(bytes) => {
                PreparedResidentBinaryMatchBacking::Inline(bytes)
            }
            PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } => {
                let descriptor = match descriptor {
                    BinaryMatchLease::Owned(descriptor) => descriptor,
                    BinaryMatchLease::Borrowed(descriptor) => {
                        ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            descriptor.owner().clone_pinned_exact().map_err(|_| {
                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                            })?,
                        )
                    }
                };
                PreparedResidentBinaryMatchBacking::Leased {
                    descriptor: BinaryMatchLease::Owned(descriptor),
                    bit_start,
                }
            }
        };
        Ok(ResidentBinaryMatchSource {
            root_alias_eligible: self.root_alias_eligible,
            match_root_eligible: self.match_root_eligible,
            match_area_root: self.match_area_root,
            original_context_cursor: self.original_context_cursor,
            backing,
            bit_len: self.bit_len,
            bit_position: self.bit_position,
            bit_end: self.bit_end,
        })
    }

    /// Whether this validated source still has its original match cursor.
    ///
    /// Ordinary binary sources have no original context and return false.
    /// This scalar observation grants no root or backing authority; a builder
    /// must still use the independently admitted original source root.
    #[doc(hidden)]
    #[must_use]
    pub fn has_unchanged_context_cursor(&self) -> bool {
        self.original_context_cursor == Some((self.bit_position, self.bit_end))
    }

    /// Whether the independently admitted original root is a match context.
    #[doc(hidden)]
    #[must_use]
    pub fn has_original_context_cursor(&self) -> bool {
        self.original_context_cursor.is_some()
    }

    /// Retain OTP's common `term_to_iovec` copied buffer without another copy.
    ///
    /// Every copied result element is a leased window over this one owner,
    /// including elements small enough to be inline in an ordinary binary.
    /// The borrowed variant leaves the original byte allocation unchanged
    /// on refusal, so an encoder can retry without replaying its host copies.
    ///
    /// # Errors
    ///
    /// Returns a capacity rejection if the byte length exceeds the binary limit,
    /// or an allocation rejection if the retained owner cannot be prepared.
    pub fn try_from_iovec_copied_bytes(
        mut bytes: Vec<u8>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        Self::try_from_iovec_copied_bytes_in_place(&mut bytes)
    }

    /// Retain the copied iovec arena without consuming it on refusal.
    ///
    /// # Errors
    /// Leaves the original vector unchanged on extent or allocation refusal.
    pub fn try_from_iovec_copied_bytes_in_place(
        bytes: &mut Vec<u8>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let Some(bit_len) = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
        else {
            return Err(RegionSetTermBuildRejection::Capacity);
        };
        if bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let owner = BinaryOwnerLease::try_from_iovec_copied_bytes_in_place(bytes)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Ok(Self {
            root_alias_eligible: false,
            match_root_eligible: false,
            match_area_root: false,
            original_context_cursor: None,
            backing: PreparedResidentBinaryMatchBacking::Leased {
                descriptor: BinaryMatchLease::Owned(
                    ResidentBinaryLeaseDescriptor::from_validated_owner(
                        BinaryLeaseGeneration::Young,
                        owner,
                    ),
                ),
                bit_start: 0,
            },
            bit_len,
            bit_position: 0,
            bit_end: bit_len,
        })
    }

    #[inline]
    pub(super) fn bytes(&self) -> &[u8] {
        match &self.backing {
            PreparedResidentBinaryMatchBacking::Inline(bytes) => &bytes.bytes,
            PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } => {
                descriptor.owner().accessible_bytes()
            }
        }
    }

    #[inline]
    pub(super) fn backing_bit_start(&self) -> u64 {
        match self.backing {
            PreparedResidentBinaryMatchBacking::Inline(_) => 0,
            PreparedResidentBinaryMatchBacking::Leased { bit_start, .. } => bit_start,
        }
    }

    /// Current source-relative cursor.
    #[must_use]
    #[inline]
    pub const fn bit_position(&self) -> u64 {
        self.bit_position
    }

    /// Source-relative end of the current match view.
    #[must_use]
    pub const fn bit_end(&self) -> u64 {
        self.bit_end
    }

    /// Bits not yet consumed by this cursor.
    #[must_use]
    #[inline]
    pub const fn bits_remaining(&self) -> u64 {
        self.bit_end - self.bit_position
    }

    /// Whether the current view begins on a backing byte boundary.
    #[must_use]
    pub fn is_byte_aligned(&self) -> bool {
        (self.backing_bit_start() % 8 + self.bit_position % 8).is_multiple_of(8)
    }

    /// Whether OTP's iovec encoder references this view's whole-byte payload.
    ///
    /// `external.c::enc_term_int` copies binaries at or below the 64-byte
    /// on-heap threshold and copies unaligned views. A larger aligned lease
    /// contributes its complete bytes as a separate iovec segment. The
    /// partial final byte of a bitstring remains in the copied segment.
    #[must_use]
    pub fn etf_iovec_scattered_payload(&self) -> bool {
        self.bits_remaining() > BINARY_INLINE_BITS_LIMIT
            && matches!(
                &self.backing,
                PreparedResidentBinaryMatchBacking::Leased { .. }
            )
            && self.is_byte_aligned()
    }

    /// Copy the remaining whole-byte view, aligning an unaligned backing
    /// offset as OTP does for binary BIF inputs.
    ///
    /// # Errors
    ///
    /// Returns an allocation rejection if the aligned buffer cannot be sized
    /// or reserved.
    pub fn copy_aligned_bytes(&self) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        self.copy_aligned_window(0, None)
    }

    pub(super) fn copy_aligned_window(
        &self,
        start: usize,
        requested_len: Option<usize>,
    ) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        let bits = self.bits_remaining();
        if !bits.is_multiple_of(8) {
            return Ok(None);
        }
        let byte_len =
            usize::try_from(bits / 8).map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
        let len = requested_len.unwrap_or(byte_len);
        if start.checked_add(len).is_none_or(|end| end > byte_len) {
            return Ok(None);
        }
        let bit_start = u64::try_from(start)
            .ok()
            .and_then(|start| start.checked_mul(8))
            .and_then(|start| self.bit_position.checked_add(start))
            .and_then(|start| self.backing_bit_start().checked_add(start))
            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
        let bit_len = u64::try_from(len)
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
        #[cfg(any(test, feature = "test-observability"))]
        if crate::binary_window_allocation_fault::refuse_normalization_reserve(len) {
            return Err(RegionSetTermProjectionRejection::Allocation);
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
        bytes.resize(len, 0);
        copy_bits(&mut bytes, 0, self.bytes(), bit_start, bit_len);
        Ok(Some(bytes))
    }

    /// Replace the cursor after checked `bs_set_position` validation.
    #[inline]
    pub fn set_bit_position(&mut self, position: u64) -> bool {
        if position > self.bit_end {
            return false;
        }
        self.bit_position = position;
        true
    }

    fn bit_at(&self, relative: u64) -> u8 {
        let absolute = self
            .backing_bit_start()
            .checked_add(relative)
            .expect("validated resident binary offsets remain representable");
        let byte = self.bytes()[usize::try_from(absolute / 8).expect("binary limit fits usize")];
        (byte >> (7 - (absolute % 8))) & 1
    }

    fn stream_byte(&self, position: u64, width: u64) -> u8 {
        if width == 8 {
            let absolute = self
                .backing_bit_start()
                .checked_add(position)
                .expect("validated resident binary offsets remain representable");
            if absolute.is_multiple_of(8) {
                return self.bytes()
                    [usize::try_from(absolute / 8).expect("binary limit fits usize")];
            }
        }
        let mut byte = 0_u8;
        for offset in 0..width {
            byte = (byte << 1) | self.bit_at(position + offset);
        }
        byte
    }

    fn fixed_width_unsigned_at(
        &self,
        position: u64,
        bit_len: u64,
        flags: ResidentBinaryMatchFlags,
    ) -> Option<u64> {
        fn big_endian_bits(
            source: &ResidentBinaryMatchSource<'_>,
            position: u64,
            bit_len: u64,
        ) -> Option<u64> {
            if bit_len > 64 || position.checked_add(bit_len)? > source.bit_end {
                return None;
            }
            let mut absolute = source.backing_bit_start().checked_add(position)?;
            let mut remaining = bit_len;
            let mut value = 0_u64;
            while remaining != 0 {
                let bit_offset = absolute % 8;
                let width = (8 - bit_offset).min(remaining);
                let byte_index = usize::try_from(absolute / 8).ok()?;
                let byte = *source.bytes().get(byte_index)?;
                let shift = 8 - (bit_offset + width);
                let mask = (1_u16 << width) - 1;
                let chunk = (u16::from(byte) >> shift) & mask;
                value = (value << width) | u64::from(chunk);
                absolute = absolute.checked_add(width)?;
                remaining -= width;
            }
            Some(value)
        }

        if bit_len > 64 || position.checked_add(bit_len)? > self.bit_end {
            return None;
        }
        if !flags.resolved_little() || bit_len < 8 {
            return big_endian_bits(self, position, bit_len);
        }

        let full_bytes = bit_len / 8;
        let remaining = bit_len % 8;
        let mut value = 0_u64;
        for index in 0..full_bytes {
            let offset = index.checked_mul(8)?;
            let chunk = big_endian_bits(self, position.checked_add(offset)?, 8)?;
            value |= chunk << offset;
        }
        if remaining != 0 {
            let offset = full_bytes.checked_mul(8)?;
            let chunk = big_endian_bits(self, position.checked_add(offset)?, remaining)?;
            value |= chunk << offset;
        }
        Some(value)
    }

    fn unsigned_big_endian(&self, position: u64, bit_len: u64) -> NumBigInt {
        let mut bytes = Vec::with_capacity(
            usize::try_from(bit_len.div_ceil(8)).expect("binary limit fits host storage"),
        );
        let leading = bit_len % 8;
        let mut cursor = position;
        if leading != 0 {
            bytes.push(self.stream_byte(cursor, leading));
            cursor += leading;
        }
        while cursor < position + bit_len {
            bytes.push(self.stream_byte(cursor, 8));
            cursor += 8;
        }
        NumBigInt::from_bytes_be(NumBigIntSign::Plus, &bytes)
    }

    fn unsigned_little_endian(&self, position: u64, bit_len: u64) -> NumBigInt {
        let full_bytes = bit_len / 8;
        let remaining = bit_len % 8;
        let mut bytes = Vec::with_capacity(
            usize::try_from(bit_len.div_ceil(8)).expect("binary limit fits host storage"),
        );
        let mut cursor = position;
        for _ in 0..full_bytes {
            bytes.push(self.stream_byte(cursor, 8));
            cursor += 8;
        }
        if remaining != 0 {
            bytes.push(self.stream_byte(cursor, remaining));
        }
        NumBigInt::from_bytes_le(NumBigIntSign::Plus, &bytes)
    }

    pub(super) fn unsigned_at(
        &self,
        position: u64,
        bit_len: u64,
        flags: ResidentBinaryMatchFlags,
    ) -> NumBigInt {
        if flags.resolved_little() && bit_len >= 8 {
            self.unsigned_little_endian(position, bit_len)
        } else {
            self.unsigned_big_endian(position, bit_len)
        }
    }

    /// Extract one unsigned big-endian integer within the canonical small range
    /// and advance only on success. A field up to 64 bits can fit when its
    /// leading bits are zero; a larger magnitude leaves the cursor unchanged.
    #[inline(always)]
    pub fn get_unsigned_small_be(&mut self, bit_len: u64) -> Option<i64> {
        if bit_len > self.bits_remaining() || bit_len > u64::from(u64::BITS) {
            return None;
        }
        let absolute = self.backing_bit_start().checked_add(self.bit_position)?;
        let magnitude = if absolute.is_multiple_of(8) && bit_len.is_multiple_of(8) {
            let start = usize::try_from(absolute / 8).ok()?;
            let len = usize::try_from(bit_len / 8).ok()?;
            let slice = self.bytes().get(start..start.checked_add(len)?)?;
            match len {
                0 => 0,
                1 => u64::from(slice[0]),
                2 => u64::from(u16::from_be_bytes([slice[0], slice[1]])),
                4 => u64::from(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])),
                _ => slice
                    .iter()
                    .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte)),
            }
        } else {
            self.get_unsigned_small_be_unaligned(bit_len)
        };
        if magnitude > crate::execution_word::SMALL_MAX as u64 {
            return None;
        }
        self.bit_position += bit_len;
        Some(magnitude as i64)
    }

    #[cold]
    #[inline(never)]
    fn get_unsigned_small_be_unaligned(&self, bit_len: u64) -> u64 {
        let mut magnitude = 0_u64;
        let mut remaining = bit_len;
        let mut cursor = self.bit_position;
        while remaining != 0 {
            let width = remaining.min(8);
            magnitude = (magnitude << width) | u64::from(self.stream_byte(cursor, width));
            cursor += width;
            remaining -= width;
        }
        magnitude
    }

    /// Extract one integer and advance only on success.
    pub fn get_integer(
        &mut self,
        bit_len: u64,
        flags: ResidentBinaryMatchFlags,
    ) -> Option<PreparedResidentBinaryMatchValue> {
        if bit_len > self.bits_remaining() {
            return None;
        }
        // Keep the established unsigned big-endian path ahead of the
        // generalized reader. It folds aligned whole-byte fields directly
        // from the backing slice and covers the canonical small range.
        if !flags.signed
            && !flags.resolved_little()
            && let Some(small) = self.get_unsigned_small_be(bit_len)
        {
            return Some(PreparedResidentBinaryMatchValue::Small(small));
        }
        if bit_len != 0 && bit_len <= 64 {
            let magnitude = self.fixed_width_unsigned_at(self.bit_position, bit_len, flags)?;
            let value = if flags.signed && magnitude & (1_u64 << (bit_len - 1)) != 0 {
                i128::from(magnitude) - (1_i128 << bit_len)
            } else {
                i128::from(magnitude)
            };
            let result = if (i128::from(crate::execution_word::SMALL_MIN)
                ..=i128::from(crate::execution_word::SMALL_MAX))
                .contains(&value)
            {
                PreparedResidentBinaryMatchValue::Small(value as i64)
            } else {
                PreparedResidentBinaryMatchValue::BigInt(Box::new(NumBigInt::from(value)))
            };
            self.bit_position += bit_len;
            return Some(result);
        }
        if bit_len == 0 {
            return Some(PreparedResidentBinaryMatchValue::Small(0));
        }
        let magnitude = self.unsigned_at(self.bit_position, bit_len, flags);
        // OTP erl_bits.c reads the sign from the decoded most-significant
        // bit after endian conversion, not the first source bit.
        let value = if flags.signed && magnitude.bit(bit_len - 1) {
            magnitude - (NumBigInt::from(1_u8) << usize::try_from(bit_len).ok()?)
        } else {
            magnitude
        };
        self.bit_position += bit_len;
        Some(PreparedResidentBinaryMatchValue::BigInt(Box::new(value)))
    }

    /// Extract one finite IEEE float and advance only on success.
    pub fn get_float(
        &mut self,
        bit_len: u64,
        flags: ResidentBinaryMatchFlags,
    ) -> Option<PreparedResidentBinaryMatchValue> {
        if bit_len > self.bits_remaining() || !matches!(bit_len, 0 | 16 | 32 | 64) {
            return None;
        }
        let value = if bit_len == 0 {
            0.0
        } else {
            let magnitude = self.fixed_width_unsigned_at(self.bit_position, bit_len, flags)?;
            match bit_len {
                16 => prepared_match_half_to_f64(magnitude as u16),
                32 => f32::from_bits(magnitude as u32) as f64,
                64 => f64::from_bits(magnitude),
                _ => unreachable!(),
            }
        };
        if !value.is_finite() {
            return None;
        }
        self.bit_position += bit_len;
        Some(PreparedResidentBinaryMatchValue::Float(value))
    }

    /// Select a source-relative binary range and optionally advance.
    pub fn get_binary(
        &mut self,
        bit_len: u64,
        advance: bool,
    ) -> Option<PreparedResidentBinaryMatchValue> {
        if bit_len > self.bits_remaining() {
            return None;
        }
        let bit_start = self.bit_position;
        if advance {
            self.bit_position += bit_len;
        }
        Some(PreparedResidentBinaryMatchValue::Binary { bit_start, bit_len })
    }

    /// Skip a checked field, leaving the cursor unchanged on failure.
    #[inline]
    pub fn skip(&mut self, bit_len: u64) -> bool {
        if bit_len > self.bits_remaining() {
            return false;
        }
        self.bit_position += bit_len;
        true
    }

    /// Match the next field against one signed literal in its exact bit width.
    pub fn match_integer(&mut self, bit_len: u64, value: i64) -> bool {
        if bit_len > self.bits_remaining() {
            return false;
        }
        if bit_len <= 64 {
            let Some(observed) = self.fixed_width_unsigned_at(
                self.bit_position,
                bit_len,
                ResidentBinaryMatchFlags::default(),
            ) else {
                return false;
            };
            let expected = if value < 0 {
                (1_i128 << bit_len) + i128::from(value)
            } else {
                i128::from(value)
            };
            if i128::from(observed) != expected {
                return false;
            }
            self.bit_position += bit_len;
            return true;
        }
        let Ok(width) = usize::try_from(bit_len) else {
            return false;
        };
        let observed = self.unsigned_big_endian(self.bit_position, bit_len);
        let expected = if value < 0 {
            (NumBigInt::from(1_u8) << width) + NumBigInt::from(value)
        } else {
            NumBigInt::from(value)
        };
        if observed != expected {
            return false;
        }
        self.bit_position += bit_len;
        true
    }

    /// Match a literal bit prefix and advance only when every bit agrees.
    ///
    /// # Panics
    ///
    /// Panics if a validated literal bit offset cannot index its byte slice,
    /// which violates the checked slice-length invariant.
    pub fn match_bytes(&mut self, bit_len: u64, bytes: &[u8]) -> bool {
        let Some(available) = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
        else {
            return false;
        };
        if bit_len > self.bits_remaining() || bit_len > available {
            return false;
        }
        if let Some(absolute) = self.backing_bit_start().checked_add(self.bit_position)
            && absolute.is_multiple_of(8)
            && bit_len.is_multiple_of(8)
            && let Ok(start) = usize::try_from(absolute / 8)
            && let Ok(byte_len) = usize::try_from(bit_len / 8)
            && let Some(end) = start.checked_add(byte_len)
            && let Some(observed) = self.bytes().get(start..end)
            && let Some(expected) = bytes.get(..byte_len)
        {
            if observed != expected {
                return false;
            }
            self.bit_position += bit_len;
            return true;
        }
        for offset in 0..bit_len {
            let byte = bytes[usize::try_from(offset / 8).expect("literal bit offset fits usize")];
            let expected = (byte >> (7 - (offset % 8))) & 1;
            if self.bit_at(self.bit_position + offset) != expected {
                return false;
            }
        }
        self.bit_position += bit_len;
        true
    }

    fn peek_byte(&self, byte_offset: u64) -> Option<u8> {
        let start = self.bit_position.checked_add(byte_offset.checked_mul(8)?)?;
        (start.checked_add(8)? <= self.bit_end).then(|| self.stream_byte(start, 8))
    }

    fn decode_utf8(&mut self) -> Option<u32> {
        let b0 = self.peek_byte(0)?;
        let (codepoint, bytes) = match b0 {
            0x00..=0x7f => (u32::from(b0), 1),
            0xc2..=0xdf => {
                let b1 = self.peek_byte(1)?;
                if b1 & 0xc0 != 0x80 {
                    return None;
                }
                (((u32::from(b0) & 0x1f) << 6) | (u32::from(b1) & 0x3f), 2)
            }
            0xe0..=0xef => {
                let b1 = self.peek_byte(1)?;
                let b2 = self.peek_byte(2)?;
                if b1 & 0xc0 != 0x80
                    || b2 & 0xc0 != 0x80
                    || (b0 == 0xe0 && b1 < 0xa0)
                    || (b0 == 0xed && b1 >= 0xa0)
                {
                    return None;
                }
                (
                    ((u32::from(b0) & 0x0f) << 12)
                        | ((u32::from(b1) & 0x3f) << 6)
                        | (u32::from(b2) & 0x3f),
                    3,
                )
            }
            0xf0..=0xf4 => {
                let b1 = self.peek_byte(1)?;
                let b2 = self.peek_byte(2)?;
                let b3 = self.peek_byte(3)?;
                if b1 & 0xc0 != 0x80
                    || b2 & 0xc0 != 0x80
                    || b3 & 0xc0 != 0x80
                    || (b0 == 0xf0 && b1 < 0x90)
                    || (b0 == 0xf4 && b1 >= 0x90)
                {
                    return None;
                }
                (
                    ((u32::from(b0) & 0x07) << 18)
                        | ((u32::from(b1) & 0x3f) << 12)
                        | ((u32::from(b2) & 0x3f) << 6)
                        | (u32::from(b3) & 0x3f),
                    4,
                )
            }
            _ => return None,
        };
        self.bit_position = self.bit_position.checked_add(bytes * 8)?;
        Some(codepoint)
    }

    /// Decode one UTF-8 scalar and advance only on success.
    pub fn get_utf8(&mut self) -> Option<PreparedResidentBinaryMatchValue> {
        let codepoint = self.decode_utf8()?;
        let value = PreparedResidentBinaryMatchValue::Small(i64::from(codepoint));
        Some(value)
    }

    /// Validate and skip one UTF-8 scalar.
    pub fn skip_utf8(&mut self) -> bool {
        self.decode_utf8().is_some()
    }

    fn decode_utf16(&mut self, flags: ResidentBinaryMatchFlags) -> Option<u32> {
        let little = flags.resolved_little();
        let word = prepared_match_u16(self.peek_byte(0)?, self.peek_byte(1)?, little);
        let (codepoint, bytes) = if !(0xd800..=0xdfff).contains(&word) {
            (u32::from(word), 2)
        } else if word <= 0xdbff {
            let second = prepared_match_u16(self.peek_byte(2)?, self.peek_byte(3)?, little);
            if !(0xdc00..=0xdfff).contains(&second) {
                return None;
            }
            (
                (((u32::from(word) & 0x3ff) << 10) | (u32::from(second) & 0x3ff)) + 0x10000,
                4,
            )
        } else {
            return None;
        };
        self.bit_position = self.bit_position.checked_add(bytes * 8)?;
        Some(codepoint)
    }

    /// Decode one UTF-16 scalar and advance only on success.
    pub fn get_utf16(
        &mut self,
        flags: ResidentBinaryMatchFlags,
    ) -> Option<PreparedResidentBinaryMatchValue> {
        let codepoint = self.decode_utf16(flags)?;
        let value = PreparedResidentBinaryMatchValue::Small(i64::from(codepoint));
        Some(value)
    }

    /// Validate and skip one UTF-16 scalar.
    pub fn skip_utf16(&mut self, flags: ResidentBinaryMatchFlags) -> bool {
        self.decode_utf16(flags).is_some()
    }

    fn decode_utf32(&mut self, flags: ResidentBinaryMatchFlags) -> Option<u32> {
        if self.bits_remaining() < 32 {
            return None;
        }
        let raw =
            u32::try_from(self.fixed_width_unsigned_at(self.bit_position, 32, flags)?).ok()?;
        if raw > 0x10ffff || (0xd800..=0xdfff).contains(&raw) {
            return None;
        }
        self.bit_position += 32;
        Some(raw)
    }

    /// Decode one UTF-32 scalar and advance only on success.
    pub fn get_utf32(
        &mut self,
        flags: ResidentBinaryMatchFlags,
    ) -> Option<PreparedResidentBinaryMatchValue> {
        let codepoint = self.decode_utf32(flags)?;
        let value = PreparedResidentBinaryMatchValue::Small(i64::from(codepoint));
        Some(value)
    }

    /// Validate and skip one UTF-32 scalar.
    pub fn skip_utf32(&mut self, flags: ResidentBinaryMatchFlags) -> bool {
        self.decode_utf32(flags).is_some()
    }
}

fn prepared_match_u16(first: u8, second: u8, little: bool) -> u16 {
    if little {
        u16::from(first) | (u16::from(second) << 8)
    } else {
        (u16::from(first) << 8) | u16::from(second)
    }
}

fn prepared_match_half_to_f64(bits: u16) -> f64 {
    let sign = if bits >> 15 == 0 { 1.0 } else { -1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = u64::from(bits & 0x3ff);
    match exponent {
        0 if mantissa == 0 => sign * 0.0,
        0 => sign * (mantissa as f64) * 2.0_f64.powi(-24),
        0x1f if mantissa == 0 => sign * f64::INFINITY,
        0x1f => f64::NAN,
        _ => sign * (1.0 + mantissa as f64 / 1024.0) * 2.0_f64.powi(i32::from(exponent) - 15),
    }
}

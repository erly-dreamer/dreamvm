//! Private binary storage and selected writable owner leases.
//!
//! Ordinary binaries stay on the direct `Arc<[u8]>` path. One cold path carries
//! everything else, in three shapes: canonical value bytes together with an
//! independently retained root, which covers unaligned repacks; an exact
//! native-resource binary lease, retained without accepting arbitrary external
//! owners; and a binary accumulator's over-allocated buffer, so a
//! `<<Acc/binary, ...>>` loop grows one allocation instead of building a
//! right-sized one per iteration.

use std::sync::Arc;

#[cfg(test)]
use std::cell::Cell;

use dreamvm_alloc::{AllocationCategory, with_current_category};
use triomphe::ThinArc;

use crate::NativeResourceBinaryLease;

/// The construction-wide binary system limit used before allocation.
///
/// This also leaves room for the in-band `used_bits + 1` writable state. The
/// checked construction preflight rejects an accumulated extent beyond this
/// bound before the source is moved or mutated.
pub(crate) const BINARY_SYSTEM_LIMIT_BITS: u64 = 1 << 48;

/// Check a proposed selected binary result before its destination allocates.
#[doc(hidden)]
#[must_use]
pub const fn resident_binary_bit_extent_supported(bit_len: u64) -> bool {
    bit_len <= BINARY_SYSTEM_LIMIT_BITS
}

/// OTP's `GROW_PROC_BIN_SIZE`: an accumulator that outgrows its allocation
/// doubles, or grows by a fifth once it passes 16 MiB
/// (`erts/emulator/beam/erl_bits.c`).
fn grown_writable_bytes(needed: usize) -> usize {
    if needed > (1 << 24) {
        (1.2 * needed as f64) as usize
    } else {
        needed.saturating_mul(2)
    }
}

/// The smallest allocation a freshly seeded accumulator takes, matching
/// `MAX(alloc_size, 256)` in OTP's `erts_bs_append_checked`.
const MIN_WRITABLE_BYTES: usize = 256;

/// The slack OTP leaves in place rather than reallocating a pinned accumulator
/// down to its used bytes (`erts_pin_writable_binary`: "our allocators are 8
/// byte aligned, i.e., shrinking with less than 8 bytes will have no real
/// effect").
const WRITABLE_PIN_SLACK: usize = 8;

/// One binary accumulator's allocation: OTP's writable refc binary.
///
/// `bytes` is the whole allocation (OTP's `orig_size`). `extent` uses zero for
/// untouched and `used_bits + 1` for a used accumulator. This preserves OTP's
/// distinct initial state without widening the allocation: `bs_init_writable`
/// has value length zero while its pin-apparent extent remains the allocation
/// hint. Once an append uses the accumulator, the decoded bit count determines
/// the byte extent OTP keeps when it pins.
///
/// The allocation is an ordinary `Arc<[u8]>`, so a derived view retains it
/// through the same root an ordinary binary uses and nothing else in the
/// storage layout has to know about accumulators.
pub(crate) struct WritableBinaryAlloc {
    bytes: Arc<[u8]>,
    extent: u64,
}

impl WritableBinaryAlloc {
    /// An empty accumulator over a fresh `capacity`-byte allocation. This is
    /// `bs_init_writable`, which allocates the compiler's size hint up front.
    #[cfg(test)]
    fn empty(capacity: usize) -> Self {
        Self {
            bytes: std::iter::repeat_n(0, capacity).collect(),
            extent: 0,
        }
    }

    fn try_empty(capacity: usize) -> Result<Self, ()> {
        #[cfg(test)]
        if ACTIVE_WRITABLE_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
            return Err(());
        }
        let mut bytes = Vec::new();
        with_current_category(AllocationCategory::Binary, || {
            bytes.try_reserve_exact(capacity)
        })
        .map_err(|_| ())?;
        bytes.resize(capacity, 0);
        Ok(Self {
            bytes: with_current_category(AllocationCategory::Binary, || {
                Arc::from(bytes.into_boxed_slice())
            }),
            extent: 0,
        })
    }

    #[inline]
    fn logical_bits(&self) -> u64 {
        if self.extent == 0 { 0 } else { self.extent - 1 }
    }

    /// The accumulator's used bytes, flooring a partial final byte the way
    /// OTP's `NBYTES`/`BYTE_SIZE` pair does at this boundary.
    #[inline]
    fn pin_apparent_byte_size(&self) -> usize {
        if self.extent == 0 {
            self.bytes.len()
        } else {
            self.logical_byte_size()
        }
    }

    #[inline]
    fn logical_byte_size(&self) -> usize {
        self.logical_bits().div_ceil(8) as usize
    }

    #[inline]
    fn mark_used(&mut self, bits: u64) {
        self.extent = bits
            .checked_add(1)
            .expect("the construction-wide binary limit leaves room for the state tag");
    }
}

/// Copy `bit_len` bits out of `src` at `src_bit` into `dst` at `dst_bit`,
/// MSB-first within each byte, clearing the rest of the destination's final
/// partial byte.
///
/// Whole-byte moves take the block path. The test-only candidate uses a
/// shifted-byte loop for unaligned extents, matching OTP's
/// `erts_copy_bits_fwd` structure.
#[inline]
pub(crate) fn copy_bits(dst: &mut [u8], dst_bit: u64, src: &[u8], src_bit: u64, bit_len: u64) {
    #[cfg(all(test, dreamvm_copy_bits_candidate))]
    {
        copy_bits_shifted(dst, dst_bit, src, src_bit, bit_len);
    }
    #[cfg(not(all(test, dreamvm_copy_bits_candidate)))]
    {
        copy_bits_reference(dst, dst_bit, src, src_bit, bit_len);
    }
}

#[inline]
fn copy_bits_reference(dst: &mut [u8], dst_bit: u64, src: &[u8], src_bit: u64, bit_len: u64) {
    if bit_len == 0 {
        clear_trailing_bits(dst, dst_bit);
        return;
    }
    if dst_bit.is_multiple_of(8) && src_bit.is_multiple_of(8) {
        let dst_start = (dst_bit / 8) as usize;
        let src_start = (src_bit / 8) as usize;
        let whole = (bit_len / 8) as usize;
        dst[dst_start..dst_start + whole].copy_from_slice(&src[src_start..src_start + whole]);
        let rest = bit_len % 8;
        if rest > 0 {
            let mask = (0xFFu16 << (8 - rest)) as u8;
            dst[dst_start + whole] = src[src_start + whole] & mask;
        }
        return;
    }
    for i in 0..bit_len {
        let from = src_bit + i;
        let bit = (src[(from / 8) as usize] >> (7 - (from % 8))) & 1;
        let to = dst_bit + i;
        let shift = 7 - (to % 8);
        let byte = &mut dst[(to / 8) as usize];
        *byte = (*byte & !(1 << shift)) | (bit << shift);
    }
    clear_trailing_bits(dst, dst_bit + bit_len);
}

/// Test-only shifted-byte candidate for unaligned copies.
///
/// The first and last partial destination bytes remain bounded bit peels. Once
/// the destination is byte-aligned, each full output byte combines the two
/// source bytes that contain its bits. Every neighboring read contributes to
/// a requested output bit, so exact source extents need no readable padding.
#[cfg(test)]
#[inline]
fn copy_bits_shifted(dst: &mut [u8], dst_bit: u64, src: &[u8], src_bit: u64, bit_len: u64) {
    if bit_len == 0 || (dst_bit.is_multiple_of(8) && src_bit.is_multiple_of(8)) {
        copy_bits_reference(dst, dst_bit, src, src_bit, bit_len);
        return;
    }

    let head_bits = ((8 - (dst_bit % 8)) % 8).min(bit_len);
    for offset in 0..head_bits {
        let from = src_bit + offset;
        let bit = (src[(from / 8) as usize] >> (7 - (from % 8))) & 1;
        let to = dst_bit + offset;
        let shift = 7 - (to % 8);
        let byte = &mut dst[(to / 8) as usize];
        *byte = (*byte & !(1 << shift)) | (bit << shift);
    }

    let mut source_bit = src_bit + head_bits;
    let mut destination_bit = dst_bit + head_bits;
    let remaining_bits = bit_len - head_bits;
    let whole_bytes = remaining_bits / 8;
    if whole_bytes > 0 {
        let source_byte = (source_bit / 8) as usize;
        let destination_byte = (destination_bit / 8) as usize;
        let byte_count =
            usize::try_from(whole_bytes).expect("the source slice bounds the copy size");
        let source_shift = (source_bit % 8) as u32;
        if source_shift == 0 {
            dst[destination_byte..destination_byte + byte_count]
                .copy_from_slice(&src[source_byte..source_byte + byte_count]);
        } else {
            let carry_shift = 8 - source_shift;
            for offset in 0..byte_count {
                let upper = src[source_byte + offset];
                let lower = src[source_byte + offset + 1];
                dst[destination_byte + offset] = (upper << source_shift) | (lower >> carry_shift);
            }
        }
        let copied_bits = whole_bytes * 8;
        source_bit += copied_bits;
        destination_bit += copied_bits;
    }

    let tail_bits = remaining_bits % 8;
    for offset in 0..tail_bits {
        let from = source_bit + offset;
        let bit = (src[(from / 8) as usize] >> (7 - (from % 8))) & 1;
        let to = destination_bit + offset;
        let shift = 7 - (to % 8);
        let byte = &mut dst[(to / 8) as usize];
        *byte = (*byte & !(1 << shift)) | (bit << shift);
    }
    clear_trailing_bits(dst, dst_bit + bit_len);
}

/// Zero the bits after `bit_end` in the byte `bit_end` falls inside, keeping
/// the "everything past the accumulator is zero" invariant that lets a later
/// append fill the partial byte in without re-masking.
fn clear_trailing_bits(dst: &mut [u8], bit_end: u64) {
    let rest = bit_end % 8;
    if rest > 0 {
        let mask = (0xFFu16 << (8 - rest)) as u8;
        dst[(bit_end / 8) as usize] &= mask;
    }
}

/// Opaque ownership data for one BinRef-equivalent binary root.
///
/// This is a VM-internal diagnostic seam for surfaces such as
/// `ets:info(Table, binary)`. `id` identifies the retained binary lease for the
/// lifetime of that lease, `size` is its retained byte size, and `refcount` is
/// DREAM's current strong-owner count. None of these fields are
/// part of binary value equality, ordering, hashing, or encoding.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinaryRefcInfo {
    /// Opaque owner-local identity of the retained binary lease.
    pub id: usize,
    /// Bytes retained by the allocation, including bytes outside a subrange.
    pub size: usize,
    /// Current strong-owner count for the retained allocation.
    pub refcount: usize,
}

#[derive(Clone)]
pub(crate) enum RetainedBinaryRoot {
    Ordinary(Arc<[u8]>),
    NativeResource(NativeResourceBinaryLease),
    PinnedWritable {
        root: Arc<[u8]>,
        retained_byte_charge: usize,
    },
    Prepared(ThinArc<Vec<u8>, u8>),
}

impl RetainedBinaryRoot {
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) => None,
            Self::NativeResource(lease) => Some(lease),
            Self::PinnedWritable { .. } => None,
            Self::Prepared(_) => None,
        }
    }

    #[inline]
    fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(root) => root.len(),
            Self::NativeResource(lease) => lease.retained_byte_size(),
            Self::PinnedWritable {
                retained_byte_charge,
                ..
            } => *retained_byte_charge,
            Self::Prepared(root) => root.header.header.len(),
        }
    }

    #[inline]
    fn refc_info(&self, storage_refcount: usize) -> BinaryRefcInfo {
        match self {
            Self::Ordinary(root) => BinaryRefcInfo {
                id: root.as_ptr() as usize,
                size: root.len(),
                // `root` owns one count on behalf of the retained storage.
                // Add the storage's term owners, then subtract that already
                // represented root owner.
                refcount: Arc::strong_count(root)
                    .saturating_add(storage_refcount)
                    .saturating_sub(1),
            },
            Self::NativeResource(lease) => BinaryRefcInfo {
                id: lease.binary_lease_id(),
                size: lease.retained_byte_size(),
                // `lease` owns one count on behalf of the retained storage.
                // Account for every storage owner without double-counting it.
                refcount: lease
                    .strong_count()
                    .saturating_add(storage_refcount)
                    .saturating_sub(1),
            },
            Self::PinnedWritable {
                root,
                retained_byte_charge,
            } => BinaryRefcInfo {
                id: root.as_ptr() as usize,
                size: *retained_byte_charge,
                refcount: Arc::strong_count(root)
                    .saturating_add(storage_refcount)
                    .saturating_sub(1),
            },
            Self::Prepared(root) => BinaryRefcInfo {
                id: root.header.header.as_ptr() as usize,
                size: root.header.header.len(),
                refcount: ThinArc::strong_count(root)
                    .saturating_add(storage_refcount)
                    .saturating_sub(1),
            },
        }
    }
}

/// How many bytes an accumulator's allocation reports to
/// `binary:referenced_byte_size/1`.
///
/// While the accumulator is the allocation's only owner it reports the whole
/// allocation, exactly as OTP's writable refc binary does. A shared allocation
/// reports its pin-apparent bytes, keeping slack only when it is under eight
/// bytes. The untouched state is distinct: `bs_init_writable` has logical end
/// zero but retains the allocation hint until a private append marks the
/// current logical extent as used.
///
/// The B5 owner snapshots this charge before exposing another root. Its
/// descriptor retains the persistent writer and pin state across later moves.
#[inline]
fn writable_pin_byte_charge(alloc: &WritableBinaryAlloc) -> usize {
    let allocated = alloc.bytes.len();
    let apparent = alloc.pin_apparent_byte_size();
    if allocated.saturating_sub(apparent) < WRITABLE_PIN_SLACK {
        allocated
    } else {
        apparent
    }
}

#[inline]
fn writable_retained_byte_size(alloc: &WritableBinaryAlloc, owners: usize) -> usize {
    if owners == 1 && Arc::strong_count(&alloc.bytes) == 1 {
        alloc.bytes.len()
    } else {
        writable_pin_byte_charge(alloc)
    }
}

pub(crate) enum RetainedBinaryStorage {
    NativeResource(NativeResourceBinaryLease),
    /// A binary accumulator's allocation. This shares the cold storage box
    /// with the other retained shapes so [`BinaryStorage`] keeps two variants
    /// and its sixteen-byte layout.
    Writable(WritableBinaryAlloc),
}

impl RetainedBinaryStorage {
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::NativeResource(lease) => Some(lease),
            Self::Writable(_) => None,
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::NativeResource(lease) => lease.as_slice(),
            Self::Writable(alloc) => &alloc.bytes,
        }
    }

    /// Canonical bytes visible through an immutable owner lease.
    ///
    /// Writable storage keeps spare allocation bytes after its apparent end;
    /// those bytes belong to the retained root but not to the value.
    #[inline]
    fn accessible_bytes(&self) -> &[u8] {
        match self {
            Self::Writable(alloc) => &alloc.bytes[..alloc.logical_byte_size()],
            Self::NativeResource(lease) => lease.as_slice(),
        }
    }

    #[inline]
    fn accessible_bit_len(&self) -> Option<u64> {
        match self {
            Self::Writable(alloc) => Some(alloc.logical_bits()),
            Self::NativeResource(_) => u64::try_from(self.accessible_bytes().len())
                .ok()?
                .checked_mul(8),
        }
    }

    #[inline]
    fn retained_byte_size(&self, storage_refcount: usize) -> usize {
        match self {
            Self::NativeResource(lease) => lease.retained_byte_size(),
            Self::Writable(alloc) => writable_retained_byte_size(alloc, storage_refcount),
        }
    }

    #[inline]
    fn refc_info(&self, storage_refcount: usize) -> BinaryRefcInfo {
        match self {
            Self::NativeResource(lease) => BinaryRefcInfo {
                id: lease.binary_lease_id(),
                size: lease.retained_byte_size(),
                // `lease` owns one count on behalf of retained storage. Add
                // the storage's term owners without counting that edge twice.
                refcount: lease
                    .strong_count()
                    .saturating_add(storage_refcount)
                    .saturating_sub(1),
            },
            // The allocation has exactly its storage's owners: there is no
            // separate root reference to discount.
            Self::Writable(alloc) => BinaryRefcInfo {
                id: alloc.bytes.as_ptr() as usize,
                size: writable_retained_byte_size(alloc, storage_refcount),
                refcount: storage_refcount,
            },
        }
    }
}

/// Immutable value bytes plus the root retained by large derived views.
///
/// `Ordinary` is the common path: cloning it performs exactly one `Arc`
/// refcount increment and allocates no metadata. `Retained` is the cold path
/// for a closed native binary lease, a binary accumulator's over-allocated
/// buffer. Repacked owner leases retain their original root separately.
/// Keeping two outer variants preserves the common 16-byte layout.
#[derive(Clone)]
pub(crate) enum BinaryStorage {
    Ordinary(Arc<[u8]>),
    Retained(Arc<RetainedBinaryStorage>),
}

const _: () = {
    assert!(std::mem::size_of::<WritableBinaryAlloc>() == 24);
    assert!(std::mem::size_of::<BinaryStorage>() == 16);
};

const BINARY_OWNER_LEASE_INLINE_BITS: u64 = 512;
const BINARY_OWNER_LEASE_MAX_BITS: u64 = BINARY_SYSTEM_LIMIT_BITS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryOwnerLeaseRejection {
    UnforcedInlineSizedOwner,
    BitExtentOverflow,
    BitExtentLimit,
    RetainedByteChargeMismatch,
}

pub(crate) enum BinaryOwnerLeaseRepackFailure {
    Allocation,
    Owner,
}

pub(crate) struct BinaryOwnerLeaseFailure {
    pub(crate) storage: BinaryStorage,
    pub(crate) rejection: BinaryOwnerLeaseRejection,
}

/// Immutable ownership captured for one private B5 binary lease.
///
/// Moving a writable storage into this shell is its immutable pin/freeze edge:
/// the charge follows OTP's apparent-size shrink rule without recomputing from
/// transient `Arc` counts. The physical allocation may remain larger. The
/// shell exposes no continuation or storage recovery on success.
pub(crate) struct BinaryOwnerLease {
    storage: BinaryOwnerLeaseStorage,
    retained_byte_charge: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveWritableSeedCapacity {
    FreshExact,
    Checked,
    Private,
}

enum BinaryOwnerLeaseStorage {
    Existing(BinaryStorage),
    Prepared(ThinArc<Vec<u8>, u8>),
    /// OTP term_to_iovec result_bin. Its small subwindows must stay leased.
    IovecCopied(ThinArc<Vec<u8>, u8>),
    Repacked(ThinArc<RetainedBinaryRoot, u8>),
}

impl BinaryOwnerLease {
    #[inline]
    fn profile(storage: &BinaryStorage) -> Result<(u64, bool, usize), BinaryOwnerLeaseRejection> {
        let (accessible_bits, forced_whole_small, retained_byte_charge) = match storage {
            BinaryStorage::Ordinary(bytes) => (
                u64::try_from(bytes.len())
                    .ok()
                    .and_then(|bytes| bytes.checked_mul(8))
                    .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?,
                false,
                bytes.len(),
            ),
            BinaryStorage::Retained(storage) => match &**storage {
                RetainedBinaryStorage::NativeResource(lease) => (
                    u64::try_from(lease.as_slice().len())
                        .ok()
                        .and_then(|bytes| bytes.checked_mul(8))
                        .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?,
                    true,
                    lease.retained_byte_size(),
                ),
                RetainedBinaryStorage::Writable(alloc) => {
                    (alloc.logical_bits(), true, writable_pin_byte_charge(alloc))
                }
            },
        };
        if accessible_bits > BINARY_OWNER_LEASE_MAX_BITS {
            return Err(BinaryOwnerLeaseRejection::BitExtentLimit);
        }
        if accessible_bits <= BINARY_OWNER_LEASE_INLINE_BITS && !forced_whole_small {
            return Err(BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner);
        }
        Ok((accessible_bits, forced_whole_small, retained_byte_charge))
    }

    #[inline]
    pub(crate) fn try_from_storage(
        storage: BinaryStorage,
    ) -> Result<Self, BinaryOwnerLeaseFailure> {
        let (_, _, retained_byte_charge) = match Self::profile(&storage) {
            Ok(profile) => profile,
            Err(rejection) => return Err(BinaryOwnerLeaseFailure { storage, rejection }),
        };
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Existing(storage),
            retained_byte_charge,
        })
    }

    /// Allocate one process-private writable owner without freezing it.
    ///
    /// The enclosing resident descriptor carries the writer epoch. This
    /// shell retains the allocation charge while that descriptor is active;
    /// ordinary immutable ingress continues to use [`Self::try_from_storage`].
    pub(crate) fn try_active_writable(capacity: usize) -> Result<Self, ()> {
        let max_bytes = usize::try_from(BINARY_OWNER_LEASE_MAX_BITS / 8).map_err(|_| ())?;
        if capacity > max_bytes {
            return Err(());
        }
        let alloc = WritableBinaryAlloc::try_empty(capacity)?;
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(
                with_current_category(AllocationCategory::Binary, || {
                    Arc::new(RetainedBinaryStorage::Writable(alloc))
                }),
            )),
            retained_byte_charge: capacity,
        })
    }

    /// Fallibly seed one fresh active owner from immutable source bits.
    ///
    /// The source remains borrowed and unchanged. Every allocation and copy
    /// completes before the returned owner can enter a RegionSet candidate.
    /// The caller selects exact fresh construction, OTP's checked 256-byte
    /// floor, or private growth from the resulting extent, including zero.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_seed_active_writable(
        source: &[u8],
        source_bit_offset: u64,
        source_bit_len: u64,
        tail: &[u8],
        tail_bits: u64,
        total_bits: u64,
        capacity_policy: ActiveWritableSeedCapacity,
    ) -> Result<Self, ()> {
        let source_extent = u64::try_from(source.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(())?;
        let tail_extent = u64::try_from(tail.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(())?;
        if source_bit_offset
            .checked_add(source_bit_len)
            .is_none_or(|end| end > source_extent)
            || tail_bits > tail_extent
            || source_bit_len.checked_add(tail_bits) != Some(total_bits)
            || total_bits > BINARY_OWNER_LEASE_MAX_BITS
        {
            return Err(());
        }
        let needed = usize::try_from(total_bits.div_ceil(8)).map_err(|_| ())?;
        let capacity = match capacity_policy {
            ActiveWritableSeedCapacity::FreshExact => needed,
            ActiveWritableSeedCapacity::Checked => {
                grown_writable_bytes(needed).max(MIN_WRITABLE_BYTES)
            }
            ActiveWritableSeedCapacity::Private => grown_writable_bytes(needed),
        };
        let mut alloc = WritableBinaryAlloc::try_empty(capacity)?;
        let bytes = Arc::get_mut(&mut alloc.bytes).ok_or(())?;
        copy_bits(bytes, 0, source, source_bit_offset, source_bit_len);
        copy_bits(bytes, source_bit_len, tail, 0, tail_bits);
        alloc.mark_used(total_bits);
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(
                with_current_category(AllocationCategory::Binary, || {
                    Arc::new(RetainedBinaryStorage::Writable(alloc))
                }),
            )),
            retained_byte_charge: capacity,
        })
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_active_writable_storage(&self) -> bool {
        matches!(
            &self.storage,
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage))
                if matches!(&**storage, RetainedBinaryStorage::Writable(_))
        )
    }

    #[inline]
    pub(crate) fn active_writable_is_uniquely_owned(&self) -> bool {
        matches!(
            &self.storage,
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage))
                if Arc::strong_count(storage) == 1
                    && matches!(&**storage, RetainedBinaryStorage::Writable(alloc)
                        if Arc::strong_count(&alloc.bytes) == 1)
        )
    }

    #[inline]
    pub(crate) fn validate_active_writable(&self) -> Result<(), BinaryOwnerLeaseRejection> {
        let BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage)) = &self.storage
        else {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        };
        let RetainedBinaryStorage::Writable(alloc) = &**storage else {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        };
        if alloc.logical_bits() > BINARY_OWNER_LEASE_MAX_BITS
            || alloc.logical_byte_size() > alloc.bytes.len()
            || self.retained_byte_charge != alloc.bytes.len()
        {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        }
        Ok(())
    }

    pub(crate) fn pin_active_writable(&mut self) -> Result<(), BinaryOwnerLeaseRejection> {
        let BinaryOwnerLeaseStorage::Existing(storage) = &self.storage else {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        };
        if !storage.is_writable() {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        }
        self.retained_byte_charge = Self::profile(storage)?.2;
        Ok(())
    }

    pub(crate) fn clone_pinned_exact(&self) -> Result<Self, BinaryOwnerLeaseRejection> {
        let storage = match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage.clone(),
            BinaryOwnerLeaseStorage::Prepared(bytes) => {
                return Ok(Self {
                    storage: BinaryOwnerLeaseStorage::Prepared(bytes.clone()),
                    retained_byte_charge: self.retained_byte_charge,
                });
            }
            BinaryOwnerLeaseStorage::IovecCopied(bytes) => {
                return Ok(Self {
                    storage: BinaryOwnerLeaseStorage::IovecCopied(bytes.clone()),
                    retained_byte_charge: self.retained_byte_charge,
                });
            }
            BinaryOwnerLeaseStorage::Repacked(bytes) => {
                return Ok(Self {
                    storage: BinaryOwnerLeaseStorage::Repacked(bytes.clone()),
                    retained_byte_charge: self.retained_byte_charge,
                });
            }
        };
        let retained_byte_charge = Self::profile(&storage)?.2;
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Existing(storage),
            retained_byte_charge,
        })
    }

    /// Continue the sole active allocation after its old owner was retired.
    ///
    /// Growth storage is prepared before this call. With no growth, the
    /// stable resident owner is the only Arc holder and mutation cannot fail.
    pub(crate) fn append_active_writable(
        &mut self,
        tail: &[u8],
        tail_bits: u64,
        prepared_growth: Option<BinaryOwnerLease>,
    ) -> Result<u64, ()> {
        let used_bits = self.accessible_bit_len().ok_or(())?;
        let total_bits = used_bits.checked_add(tail_bits).ok_or(())?;
        if total_bits > BINARY_OWNER_LEASE_MAX_BITS {
            return Err(());
        }
        if let Some(growth) = prepared_growth {
            growth.validate_active_writable().map_err(|_| ())?;
            *self = growth;
            return Ok(used_bits);
        }
        let BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage)) = &mut self.storage
        else {
            return Err(());
        };
        let retained = Arc::get_mut(storage).ok_or(())?;
        let RetainedBinaryStorage::Writable(alloc) = retained else {
            return Err(());
        };
        let bytes = Arc::get_mut(&mut alloc.bytes).ok_or(())?;
        let needed = usize::try_from(total_bits.div_ceil(8)).map_err(|_| ())?;
        if needed > bytes.len() {
            return Err(());
        }
        copy_bits(bytes, used_bits, tail, 0, tail_bits);
        alloc.mark_used(total_bits);
        Ok(0)
    }

    /// Fill one suffix of an already-committed unpublished active writer.
    ///
    /// The preceding append transaction fixed the complete logical extent,
    /// retained capacity, and writer epoch. The process remains stopped and
    /// this owner remains uniquely held, so the suffix copy cannot allocate
    /// or expose an intermediate value.
    pub(crate) fn finish_active_writable_tail(
        &mut self,
        tail_start: u64,
        tail: &[u8],
        tail_bits: u64,
    ) -> Result<(), ()> {
        let total_bits = self.accessible_bit_len().ok_or(())?;
        let tail_extent = u64::try_from(tail.len())
            .ok()
            .and_then(|bytes| bytes.checked_mul(8))
            .ok_or(())?;
        if tail_bits > tail_extent || tail_start.checked_add(tail_bits) != Some(total_bits) {
            return Err(());
        }
        let BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage)) = &mut self.storage
        else {
            return Err(());
        };
        let retained = Arc::get_mut(storage).ok_or(())?;
        let RetainedBinaryStorage::Writable(alloc) = retained else {
            return Err(());
        };
        let bytes = Arc::get_mut(&mut alloc.bytes).ok_or(())?;
        copy_bits(bytes, tail_start, tail, 0, tail_bits);
        Ok(())
    }

    /// Prepare the complete replacement allocation for a growing append.
    ///
    /// This performs every fallible allocation before the resident owner
    /// relocation. The returned owner is still private and unpublished.
    pub(crate) fn prepare_active_writable_growth(
        &self,
        tail: &[u8],
        tail_bits: u64,
    ) -> Result<Option<Self>, ()> {
        self.validate_active_writable().map_err(|_| ())?;
        let used_bits = self.accessible_bit_len().ok_or(())?;
        let total_bits = used_bits.checked_add(tail_bits).ok_or(())?;
        if total_bits > BINARY_OWNER_LEASE_MAX_BITS {
            return Err(());
        }
        let BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage)) = &self.storage
        else {
            return Err(());
        };
        let RetainedBinaryStorage::Writable(alloc) = &**storage else {
            return Err(());
        };
        let needed = usize::try_from(total_bits.div_ceil(8)).map_err(|_| ())?;
        if needed <= alloc.bytes.len() && self.active_writable_is_uniquely_owned() {
            return Ok(None);
        }
        // A retained immutable snapshot requires COW even when the tail fits.
        // Preserve the existing capacity for that case; only actual growth
        // selects the ordinary growth policy.
        let capacity = if needed <= alloc.bytes.len() {
            alloc.bytes.len()
        } else {
            grown_writable_bytes(needed)
        };
        let mut replacement = WritableBinaryAlloc::try_empty(capacity)?;
        let bytes = Arc::get_mut(&mut replacement.bytes).ok_or(())?;
        copy_bits(bytes, 0, &alloc.bytes, 0, used_bits);
        copy_bits(bytes, used_bits, tail, 0, tail_bits);
        replacement.mark_used(total_bits);
        Ok(Some(Self {
            storage: BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(
                with_current_category(AllocationCategory::Binary, || {
                    Arc::new(RetainedBinaryStorage::Writable(replacement))
                }),
            )),
            retained_byte_charge: capacity,
        }))
    }

    /// Fallibly retain one consuming host buffer in a shared leased owner.
    ///
    /// The bytes move into the small owner header. Keeping the ThinArc slice
    /// empty avoids a second, unbounded copy when a prepared term is built.
    pub(crate) fn try_from_prepared_bytes(bytes: Vec<u8>) -> Result<Self, triomphe::AllocError> {
        #[cfg(test)]
        if PREPARED_OWNER_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
            return Err(triomphe::AllocError);
        }
        let owner = with_current_category(AllocationCategory::Binary, || {
            ThinArc::try_from_header_and_iter(bytes, std::iter::empty::<u8>())
        })?;
        let retained_byte_charge = owner.header.header.len();
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Prepared(owner),
            retained_byte_charge,
        })
    }

    /// Move the common copied iovec buffer into one shared retained owner.
    pub(crate) fn try_from_iovec_copied_bytes(
        bytes: Vec<u8>,
    ) -> Result<Self, triomphe::AllocError> {
        let owner = Self::try_from_prepared_bytes(bytes)?;
        let BinaryOwnerLeaseStorage::Prepared(root) = owner.storage else {
            unreachable!("a prepared byte owner has the prepared storage kind")
        };
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::IovecCopied(root),
            retained_byte_charge: owner.retained_byte_charge,
        })
    }

    /// Fallibly repack canonical bytes while retaining the source's original root.
    ///
    /// A source that is already repacked contributes its root directly, so a
    /// chain of unaligned derived values never retains intermediate canonical
    /// buffers. The returned lease is admitted only for values above OTP's
    /// inline threshold and preserves the source's exact retained-byte charge.
    pub(crate) fn try_repacked_retaining_root(
        &self,
        bytes: Vec<u8>,
    ) -> Result<Self, BinaryOwnerLeaseRepackFailure> {
        self.validate()
            .map_err(|_| BinaryOwnerLeaseRepackFailure::Owner)?;
        let accessible_bits = u64::try_from(bytes.len())
            .ok()
            .and_then(|bytes| bytes.checked_mul(8))
            .ok_or(BinaryOwnerLeaseRepackFailure::Owner)?;
        if accessible_bits > BINARY_OWNER_LEASE_MAX_BITS {
            return Err(BinaryOwnerLeaseRepackFailure::Owner);
        }
        if accessible_bits <= BINARY_OWNER_LEASE_INLINE_BITS {
            return Err(BinaryOwnerLeaseRepackFailure::Owner);
        }
        let root = match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage.retained_root(),
            BinaryOwnerLeaseStorage::Prepared(root) => RetainedBinaryRoot::Prepared(root.clone()),
            BinaryOwnerLeaseStorage::IovecCopied(root) => {
                RetainedBinaryRoot::Prepared(root.clone())
            }
            BinaryOwnerLeaseStorage::Repacked(repacked) => repacked.header.header.clone(),
        };
        if root.retained_byte_size() != self.retained_byte_charge {
            return Err(BinaryOwnerLeaseRepackFailure::Owner);
        }
        #[cfg(test)]
        if PREPARED_OWNER_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
            return Err(BinaryOwnerLeaseRepackFailure::Allocation);
        }
        let repacked = with_current_category(AllocationCategory::Binary, || {
            ThinArc::try_from_header_and_iter(root, bytes.into_iter())
        })
        .map_err(|_| BinaryOwnerLeaseRepackFailure::Allocation)?;
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Repacked(repacked),
            retained_byte_charge: self.retained_byte_charge,
        })
    }

    #[inline]
    pub(crate) fn accessible_bytes(&self) -> &[u8] {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Ordinary(bytes)) => bytes,
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage)) => {
                storage.accessible_bytes()
            }
            BinaryOwnerLeaseStorage::Prepared(bytes)
            | BinaryOwnerLeaseStorage::IovecCopied(bytes) => &bytes.header.header,
            BinaryOwnerLeaseStorage::Repacked(bytes) => &bytes.slice,
        }
    }

    /// Borrow the exact native resource retained by an immutable backing.
    /// Repacked bytes keep the original resource root; copied buffers do not.
    pub(crate) fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage.native_resource_lease(),
            BinaryOwnerLeaseStorage::Repacked(bytes) => bytes.header.header.native_resource_lease(),
            BinaryOwnerLeaseStorage::Prepared(_) | BinaryOwnerLeaseStorage::IovecCopied(_) => None,
        }
    }

    /// Observe the immutable allocation retained by this lease.
    ///
    /// The returned scalar descriptor carries no storage capability. It is
    /// reserved for VM diagnostics such as `ets:info(Table, binary)` and must
    /// not participate in binary equality, ordering, or hashing.
    #[inline]
    pub(crate) fn refc_info(&self) -> BinaryRefcInfo {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage.refc_info(),
            BinaryOwnerLeaseStorage::Prepared(bytes)
            | BinaryOwnerLeaseStorage::IovecCopied(bytes) => BinaryRefcInfo {
                id: bytes.header.header.as_ptr() as usize,
                size: bytes.header.header.len(),
                refcount: ThinArc::strong_count(bytes),
            },
            BinaryOwnerLeaseStorage::Repacked(bytes) => {
                bytes.header.header.refc_info(ThinArc::strong_count(bytes))
            }
        }
    }

    #[inline]
    pub(crate) fn accessible_bit_len(&self) -> Option<u64> {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Ordinary(bytes)) => {
                u64::try_from(bytes.len()).ok()?.checked_mul(8)
            }
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage)) => {
                storage.accessible_bit_len()
            }
            BinaryOwnerLeaseStorage::Prepared(bytes)
            | BinaryOwnerLeaseStorage::IovecCopied(bytes) => {
                u64::try_from(bytes.header.header.len())
                    .ok()?
                    .checked_mul(8)
            }
            BinaryOwnerLeaseStorage::Repacked(bytes) => {
                u64::try_from(bytes.slice.len()).ok()?.checked_mul(8)
            }
        }
    }

    /// Whether the source representation must keep an owner lease even when
    /// its exact whole value fits the ordinary on-heap threshold.
    #[inline]
    pub(crate) fn is_forced_retained(&self) -> bool {
        matches!(
            &self.storage,
            BinaryOwnerLeaseStorage::IovecCopied(_)
                | BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(_))
        )
    }

    /// Whether a small subwindow is an OTP iovec view over result_bin.
    #[inline]
    pub(crate) fn is_iovec_copied(&self) -> bool {
        matches!(&self.storage, BinaryOwnerLeaseStorage::IovecCopied(_))
    }

    #[inline]
    pub(crate) fn validate(&self) -> Result<(), BinaryOwnerLeaseRejection> {
        let retained_byte_charge = match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => Self::profile(storage)?.2,
            BinaryOwnerLeaseStorage::Prepared(bytes)
            | BinaryOwnerLeaseStorage::IovecCopied(bytes) => bytes.header.header.len(),
            BinaryOwnerLeaseStorage::Repacked(bytes) => {
                let accessible_bits = u64::try_from(bytes.slice.len())
                    .ok()
                    .and_then(|bytes| bytes.checked_mul(8))
                    .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?;
                if accessible_bits > BINARY_OWNER_LEASE_MAX_BITS {
                    return Err(BinaryOwnerLeaseRejection::BitExtentLimit);
                }
                if accessible_bits <= BINARY_OWNER_LEASE_INLINE_BITS {
                    return Err(BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner);
                }
                bytes.header.header.retained_byte_size()
            }
        };
        if retained_byte_charge != self.retained_byte_charge {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        }
        Ok(())
    }

    #[inline]
    pub(crate) const fn retained_byte_charge(&self) -> usize {
        self.retained_byte_charge
    }

    #[inline]
    pub(crate) fn clone_exact(&self) -> Self {
        Self {
            storage: match &self.storage {
                BinaryOwnerLeaseStorage::Existing(storage) => {
                    BinaryOwnerLeaseStorage::Existing(storage.clone())
                }
                BinaryOwnerLeaseStorage::Prepared(bytes) => {
                    BinaryOwnerLeaseStorage::Prepared(bytes.clone())
                }
                BinaryOwnerLeaseStorage::IovecCopied(bytes) => {
                    BinaryOwnerLeaseStorage::IovecCopied(bytes.clone())
                }
                BinaryOwnerLeaseStorage::Repacked(bytes) => {
                    BinaryOwnerLeaseStorage::Repacked(bytes.clone())
                }
            },
            retained_byte_charge: self.retained_byte_charge,
        }
    }

    #[cfg(test)]
    pub(crate) fn into_fragment_source_storage(self) -> BinaryStorage {
        match self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage,
            BinaryOwnerLeaseStorage::Prepared(_)
            | BinaryOwnerLeaseStorage::IovecCopied(_)
            | BinaryOwnerLeaseStorage::Repacked(_) => {
                panic!("a prepared or repacked lease has no BinaryStorage projection")
            }
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn storage(&self) -> &BinaryStorage {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage,
            BinaryOwnerLeaseStorage::Prepared(_)
            | BinaryOwnerLeaseStorage::IovecCopied(_)
            | BinaryOwnerLeaseStorage::Repacked(_) => {
                panic!("a prepared or repacked lease has no BinaryStorage projection")
            }
        }
    }

    /// Inert identity for comparing two retained roots; never a projection address.
    #[inline]
    pub(crate) fn root_identity(&self) -> usize {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage.refc_info().id,
            BinaryOwnerLeaseStorage::Prepared(bytes)
            | BinaryOwnerLeaseStorage::IovecCopied(bytes) => bytes.header.header.as_ptr() as usize,
            BinaryOwnerLeaseStorage::Repacked(bytes) => bytes.header.header.refc_info(1).id,
        }
    }
}

#[cfg(test)]
thread_local! {
    static PREPARED_OWNER_ALLOCATION_FAULT: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_WRITABLE_ALLOCATION_FAULT: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn arm_prepared_owner_allocation_fault() {
    PREPARED_OWNER_ALLOCATION_FAULT.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(crate) fn arm_active_writable_allocation_fault() {
    ACTIVE_WRITABLE_ALLOCATION_FAULT.with(|armed| armed.set(true));
}

const _: () = {
    assert!(std::mem::size_of::<BinaryStorage>() == 16);
    assert!(std::mem::size_of::<WritableBinaryAlloc>() == 24);
    assert!(std::mem::size_of::<RetainedBinaryRoot>() == 32);
    assert!(std::mem::size_of::<BinaryOwnerLease>() == 32);
};

impl BinaryStorage {
    pub(crate) fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) => None,
            Self::Retained(storage) => storage.native_resource_lease(),
        }
    }

    #[inline]
    pub(crate) fn ordinary(bytes: Arc<[u8]>) -> Self {
        Self::Ordinary(bytes)
    }

    /// An empty binary accumulator over a fresh `capacity`-byte allocation.
    #[inline]
    #[cfg(test)]
    pub(crate) fn writable(capacity: usize) -> Self {
        let storage = with_current_category(AllocationCategory::Binary, || {
            Arc::new(RetainedBinaryStorage::Writable(WritableBinaryAlloc::empty(
                capacity,
            )))
        });
        Self::Retained(storage)
    }

    /// Whether this storage is a binary accumulator's allocation.
    ///
    /// A writable value is a refc binary at every size in OTP, so it never
    /// takes the small-value on-heap modelling the other storages do.
    #[inline]
    pub(crate) fn is_writable(&self) -> bool {
        matches!(self, Self::Retained(storage)
            if matches!(&**storage, RetainedBinaryStorage::Writable(_)))
    }

    /// Continue this accumulator in place, appending `bit_len` bits of `tail`
    /// (offset zero, MSB-first) after the `used_bits` already accumulated.
    ///
    /// Returns the storage back unchanged when it cannot be continued: it is
    /// not an accumulator, another owner holds the allocation, the caller's
    /// window is not the whole accumulated value, or the allocation is too
    /// small. Each of those is a case where OTP allocates and copies too --
    /// `erts_bs_append_checked`'s `not_writable` branch, and the traced-process
    /// branch of `erts_bs_private_append_checked`.
    #[inline]
    #[cfg(test)]
    pub(crate) fn continue_writable(
        self,
        used_bits: u64,
        tail: &[u8],
        bit_len: u64,
        total_bits: u64,
    ) -> Result<Self, Self> {
        let storage = self.continue_writable_growth(used_bits, bit_len, total_bits)?;
        storage.finish_writable_tail(used_bits, tail, bit_len)
    }

    /// Commit only writable capacity, logical extent, and writer state.
    ///
    /// The suffix bytes remain unpublished and may be filled allocation-free
    /// after ordered `bs_create_bin` puts validate. This is the irreversible
    /// first phase of OTP's append-before-put construction order.
    #[inline]
    #[cfg(test)]
    pub(crate) fn continue_writable_growth(
        self,
        used_bits: u64,
        tail_bits: u64,
        total_bits: u64,
    ) -> Result<Self, Self> {
        let Self::Retained(mut storage) = self else {
            return Err(self);
        };
        debug_assert_eq!(used_bits.checked_add(tail_bits), Some(total_bits));
        let needed = total_bits.div_ceil(8) as usize;
        match &*storage {
            RetainedBinaryStorage::Writable(alloc)
                if alloc.logical_bits() == used_bits && alloc.bytes.len() >= needed => {}
            _ => return Err(Self::Retained(storage)),
        }
        // Sole ownership is the whole safety argument: no other value can be
        // reading the room this write lands in.
        let Some(RetainedBinaryStorage::Writable(alloc)) = Arc::get_mut(&mut storage) else {
            return Err(Self::Retained(storage));
        };
        let Some(bytes) = Arc::get_mut(&mut alloc.bytes) else {
            return Err(Self::Retained(storage));
        };
        let _ = bytes;
        alloc.mark_used(total_bits);
        Ok(Self::Retained(storage))
    }

    /// Fill one already-committed unpublished writable suffix.
    ///
    /// Capacity and extent were validated by the growth phase. Sole ownership
    /// makes this copy allocation-free and infallible for a coherent staged
    /// writer.
    #[cfg(test)]
    pub(crate) fn finish_writable_tail(
        self,
        tail_start: u64,
        tail: &[u8],
        tail_bits: u64,
    ) -> Result<Self, Self> {
        let Self::Retained(mut storage) = self else {
            return Err(self);
        };
        let tail_extent = u64::try_from(tail.len())
            .ok()
            .and_then(|bytes| bytes.checked_mul(8));
        let RetainedBinaryStorage::Writable(alloc) = &*storage else {
            return Err(Self::Retained(storage));
        };
        if tail_extent.is_none_or(|extent| tail_bits > extent)
            || tail_start.checked_add(tail_bits) != Some(alloc.logical_bits())
        {
            return Err(Self::Retained(storage));
        }
        let Some(RetainedBinaryStorage::Writable(alloc)) = Arc::get_mut(&mut storage) else {
            return Err(Self::Retained(storage));
        };
        let Some(bytes) = Arc::get_mut(&mut alloc.bytes) else {
            return Err(Self::Retained(storage));
        };
        copy_bits(bytes, tail_start, tail, 0, tail_bits);
        Ok(Self::Retained(storage))
    }

    /// Root bytes selected from one exact native-resource allocation.
    #[inline]
    pub(crate) fn native_resource(lease: NativeResourceBinaryLease) -> Self {
        Self::Retained(with_current_category(AllocationCategory::Binary, || {
            Arc::new(RetainedBinaryStorage::NativeResource(lease))
        }))
    }

    fn retained_root(&self) -> RetainedBinaryRoot {
        match self {
            Self::Ordinary(root) => RetainedBinaryRoot::Ordinary(Arc::clone(root)),
            Self::Retained(storage) => match &**storage {
                RetainedBinaryStorage::NativeResource(lease) => {
                    RetainedBinaryRoot::NativeResource(lease.clone())
                }
                RetainedBinaryStorage::Writable(alloc) => RetainedBinaryRoot::PinnedWritable {
                    root: Arc::clone(&alloc.bytes),
                    retained_byte_charge: writable_pin_byte_charge(alloc),
                },
            },
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Ordinary(bytes) => bytes,
            Self::Retained(storage) => storage.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(bytes) => bytes.len(),
            Self::Retained(storage) => storage.retained_byte_size(Arc::strong_count(storage)),
        }
    }

    /// Ownership descriptor for this storage's retained allocation.
    #[inline]
    pub(crate) fn refc_info(&self) -> BinaryRefcInfo {
        match self {
            Self::Ordinary(root) => BinaryRefcInfo {
                id: root.as_ptr() as usize,
                size: root.len(),
                refcount: Arc::strong_count(root),
            },
            Self::Retained(storage) => storage.refc_info(Arc::strong_count(storage)),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn ordinary_arc(&self) -> Option<&Arc<[u8]>> {
        match self {
            Self::Ordinary(bytes) => Some(bytes),
            Self::Retained(_) => None,
        }
    }
}

impl std::fmt::Debug for BinaryStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BinaryStorage")
            .field("bytes", &self.as_slice())
            .field("retained_byte_size", &self.retained_byte_size())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn bit_at(bytes: &[u8], bit: u64) -> u8 {
        (bytes[(bit / 8) as usize] >> (7 - (bit % 8))) & 1
    }

    #[test]
    fn shifted_copy_matches_reference_for_all_offsets_and_exact_extents() {
        for source_len in 0..=5 {
            let source: Vec<_> = (0..source_len)
                .map(|index| (index as u8).wrapping_mul(73).wrapping_add(29))
                .collect();
            for source_offset in 0..8u64 {
                let source_extent = source_len as u64 * 8;
                if source_offset > source_extent {
                    continue;
                }
                for bit_len in 0..=source_extent - source_offset {
                    for destination_offset in 0..8u64 {
                        let destination_bit = 16 + destination_offset;
                        let destination_end = destination_bit + bit_len;
                        for trailing_bytes in 0..=1 {
                            let destination_len =
                                destination_end.div_ceil(8) as usize + trailing_bytes;
                            let initial: Vec<_> = (0..destination_len)
                                .map(|index| (index as u8).wrapping_mul(37).wrapping_add(0x5b))
                                .collect();
                            let mut expected = initial.clone();
                            let mut candidate = initial.clone();

                            copy_bits_reference(
                                &mut expected,
                                destination_bit,
                                &source,
                                source_offset,
                                bit_len,
                            );
                            copy_bits_shifted(
                                &mut candidate,
                                destination_bit,
                                &source,
                                source_offset,
                                bit_len,
                            );
                            assert_eq!(
                                candidate, expected,
                                "src_len={source_len}, src={source_offset}, dst={destination_offset}, len={bit_len}, suffix={trailing_bytes}"
                            );

                            let zeroed_end = destination_end.div_ceil(8) * 8;
                            for bit in 0..destination_len as u64 * 8 {
                                let want = if (destination_bit..destination_end).contains(&bit) {
                                    bit_at(&source, source_offset + bit - destination_bit)
                                } else if destination_end % 8 != 0
                                    && (destination_end..zeroed_end).contains(&bit)
                                {
                                    0
                                } else {
                                    bit_at(&initial, bit)
                                };
                                assert_eq!(
                                    bit_at(&candidate, bit),
                                    want,
                                    "src_len={source_len}, src={source_offset}, dst={destination_offset}, len={bit_len}, suffix={trailing_bytes}, bit={bit}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn active_writable_shifted_appends_preserve_fitting_growth_and_cow_extents() {
        let first = [0b1010_0000];
        let chunks: [(&[u8], u64); 3] = [
            (&[0b1101_0101], 7),
            (&[0b0011_0110, 0b1000_0000], 11),
            (&[0b1110_0000], 3),
        ];
        let mut fitting = BinaryOwnerLease::try_active_writable(8).unwrap();
        assert_eq!(fitting.append_active_writable(&first, 3, None), Ok(0));
        let mut expected = vec![0; 8];
        copy_bits_reference(&mut expected, 0, &first, 0, 3);
        let mut used_bits = 3;
        for (tail, tail_bits) in chunks {
            assert_eq!(fitting.append_active_writable(tail, tail_bits, None), Ok(0));
            copy_bits_reference(&mut expected, used_bits, tail, 0, tail_bits);
            used_bits += tail_bits;
        }
        assert_eq!(fitting.accessible_bit_len(), Some(used_bits));
        assert_eq!(
            fitting.accessible_bytes(),
            &expected[..used_bits.div_ceil(8) as usize]
        );
        fitting.validate_active_writable().unwrap();

        let growing_tail = [0b1101_0011, 0b0110_1000, 0b1000_0000];
        let growing_bits = 17;
        let mut growing = BinaryOwnerLease::try_active_writable(1).unwrap();
        assert_eq!(growing.append_active_writable(&first, 3, None), Ok(0));
        let replacement = growing
            .prepare_active_writable_growth(&growing_tail, growing_bits)
            .unwrap()
            .expect("the complete append does not fit the original allocation");
        assert!(replacement.retained_byte_charge() > 1);
        assert_eq!(
            growing.append_active_writable(&growing_tail, growing_bits, Some(replacement)),
            Ok(3)
        );
        let expected_bits = 3 + growing_bits;
        let mut expected = vec![0; growing.accessible_bytes().len()];
        copy_bits_reference(&mut expected, 0, &first, 0, 3);
        copy_bits_reference(&mut expected, 3, &growing_tail, 0, growing_bits);
        assert_eq!(growing.accessible_bit_len(), Some(expected_bits));
        assert_eq!(
            growing.accessible_bytes(),
            &expected[..expected_bits.div_ceil(8) as usize]
        );
        growing.validate_active_writable().unwrap();

        let cow_tail = [0b0110_1010, 0b1100_0000];
        let cow_bits = 10;
        let mut cow = BinaryOwnerLease::try_active_writable(8).unwrap();
        assert_eq!(cow.append_active_writable(&first, 3, None), Ok(0));
        let snapshot = cow.clone_exact();
        let snapshot_bytes = snapshot.accessible_bytes().to_vec();
        let snapshot_root = snapshot.root_identity();
        let replacement = cow
            .prepare_active_writable_growth(&cow_tail, cow_bits)
            .unwrap()
            .expect("a shared fitting allocation must copy on write");
        assert_eq!(
            replacement.retained_byte_charge(),
            cow.retained_byte_charge()
        );
        assert_eq!(
            cow.append_active_writable(&cow_tail, cow_bits, Some(replacement)),
            Ok(3)
        );
        let mut expected = vec![0; cow.accessible_bytes().len()];
        copy_bits_reference(&mut expected, 0, &first, 0, 3);
        copy_bits_reference(&mut expected, 3, &cow_tail, 0, cow_bits);
        assert_eq!(cow.accessible_bit_len(), Some(3 + cow_bits));
        assert_eq!(
            cow.accessible_bytes(),
            &expected[..(3 + cow_bits).div_ceil(8) as usize]
        );
        assert_eq!(snapshot.accessible_bytes(), snapshot_bytes);
        assert_eq!(snapshot.root_identity(), snapshot_root);
        cow.validate_active_writable().unwrap();
        snapshot.validate_active_writable().unwrap();
    }

    #[test]
    #[ignore = "manual baseline/candidate performance measurement"]
    fn measure_copy_bits_baseline_or_candidate() {
        const COPY_WORK_BYTES: usize = 16 * 1024 * 1024;
        const OWNER_WORK_BYTES: usize = 8 * 1024 * 1024;
        const ALIGNED_CONTROL_REPEATS: usize = 4 * 1024;

        let configuration = if cfg!(dreamvm_copy_bits_candidate) {
            "candidate"
        } else {
            "baseline"
        };
        let workload_filter =
            std::env::var("DREAMVM_COPY_BITS_WORKLOAD").unwrap_or_else(|_| "all".to_owned());
        let size_filter =
            std::env::var("DREAMVM_COPY_BITS_SIZE").unwrap_or_else(|_| "all".to_owned());
        let repeat_scale = std::env::var("DREAMVM_COPY_BITS_REPEATS")
            .map(|value| {
                value
                    .parse::<usize>()
                    .expect("DREAMVM_COPY_BITS_REPEATS must be a positive integer")
            })
            .unwrap_or(1);
        assert!(
            repeat_scale > 0,
            "DREAMVM_COPY_BITS_REPEATS must be positive"
        );

        let selected = |workload: &str, byte_count: usize| {
            (workload_filter == "all" || workload_filter == workload)
                && (size_filter == "all" || size_filter == byte_count.to_string())
        };
        let mut work_digest = 0xcbf2_9ce4_8422_2325u64;
        let mut measured_rows = 0usize;

        for byte_count in [64usize, 4 * 1024, 1024 * 1024] {
            let source: Vec<_> = (0..byte_count + 1)
                .map(|index| (index as u8).wrapping_mul(53).wrapping_add(17))
                .collect();
            if selected("direct", byte_count) {
                let mut destination = vec![0; byte_count + 1];
                let iterations = (COPY_WORK_BYTES / byte_count) * repeat_scale;
                let started = Instant::now();
                for _ in 0..iterations {
                    copy_bits(&mut destination, 1, &source, 3, (byte_count as u64) * 8);
                    std::hint::black_box(&destination);
                }
                let elapsed = started.elapsed();
                let digest = sampled_byte_digest(&destination);
                add_work_digest(&mut work_digest, "direct", byte_count, iterations, digest);
                measured_rows += 1;
                println!(
                    "copy_bits mode={configuration} workload=direct bytes={byte_count} iterations={iterations} elapsed_ns={} digest={digest:016x}",
                    elapsed.as_nanos(),
                );
            }

            if byte_count == 1024 * 1024 && selected("aligned_control", byte_count) {
                let mut destination = vec![0; byte_count];
                let aligned_repeats = ALIGNED_CONTROL_REPEATS * repeat_scale;
                let started = Instant::now();
                for _ in 0..aligned_repeats {
                    copy_bits(&mut destination, 0, &source, 0, (byte_count as u64) * 8);
                    std::hint::black_box(&destination);
                }
                let elapsed = started.elapsed();
                let digest = sampled_byte_digest(&destination);
                add_work_digest(
                    &mut work_digest,
                    "aligned_control",
                    byte_count,
                    aligned_repeats,
                    digest,
                );
                measured_rows += 1;
                println!(
                    "copy_bits mode={configuration} workload=aligned_control bytes={byte_count} iterations={aligned_repeats} elapsed_ns={} digest={digest:016x}",
                    elapsed.as_nanos(),
                );
            }

            if selected("fitting_append", byte_count) {
                let iterations = (COPY_WORK_BYTES / byte_count) * repeat_scale;
                let capacity = iterations * byte_count + 2;
                let tail = vec![0x6d; byte_count];
                let mut fitting = BinaryOwnerLease::try_active_writable(capacity).unwrap();
                assert_eq!(fitting.append_active_writable(&[0x80], 1, None), Ok(0));
                let started = Instant::now();
                for _ in 0..iterations {
                    assert_eq!(
                        fitting.append_active_writable(&tail, (byte_count as u64) * 8, None),
                        Ok(0)
                    );
                    std::hint::black_box(&fitting);
                }
                let elapsed = started.elapsed();
                assert_eq!(
                    fitting.accessible_bit_len(),
                    Some(1 + (iterations * byte_count * 8) as u64)
                );
                fitting.validate_active_writable().unwrap();
                let digest = sampled_byte_digest(fitting.accessible_bytes());
                add_work_digest(
                    &mut work_digest,
                    "fitting_append",
                    byte_count,
                    iterations,
                    digest,
                );
                measured_rows += 1;
                println!(
                    "copy_bits mode={configuration} workload=fitting_append bytes={byte_count} iterations={iterations} elapsed_ns={} digest={digest:016x}",
                    elapsed.as_nanos(),
                );
            }

            for workload in ["growth", "cow"] {
                if !selected(workload, byte_count) {
                    continue;
                }
                let iterations = (OWNER_WORK_BYTES / byte_count) * repeat_scale;
                let prefix = (0..byte_count + 1)
                    .map(|index| (index as u8).wrapping_mul(29).wrapping_add(7))
                    .collect::<Vec<_>>();
                let prefix_bits = (byte_count as u64) * 8 + 1;
                let tail = vec![0x93; byte_count];
                let capacity = if workload == "growth" {
                    byte_count + 1
                } else {
                    (byte_count * 2) + 2
                };
                let mut cases = Vec::with_capacity(iterations);
                for _ in 0..iterations {
                    let mut owner = BinaryOwnerLease::try_active_writable(capacity).unwrap();
                    assert_eq!(
                        owner.append_active_writable(&prefix, prefix_bits, None),
                        Ok(0)
                    );
                    let snapshot = (workload == "cow").then(|| owner.clone_exact());
                    cases.push((owner, snapshot));
                }
                let case_slot_bytes = cases.capacity() * std::mem::size_of_val(&cases[0]);
                let setup_backing_capacity_bytes = iterations * capacity;

                let started = Instant::now();
                for (owner, _) in &mut cases {
                    let replacement = owner
                        .prepare_active_writable_growth(&tail, (byte_count as u64) * 8)
                        .unwrap()
                        .expect("growth and shared ownership both require a replacement");
                    assert_eq!(
                        owner.append_active_writable(
                            &tail,
                            (byte_count as u64) * 8,
                            Some(replacement)
                        ),
                        Ok(prefix_bits)
                    );
                    std::hint::black_box(owner);
                }
                let elapsed = started.elapsed();

                let mut expected_prefix = vec![0; capacity];
                copy_bits_reference(&mut expected_prefix, 0, &prefix, 0, prefix_bits);
                let mut expected = vec![0; capacity];
                copy_bits_reference(&mut expected, 0, &prefix, 0, prefix_bits);
                copy_bits_reference(
                    &mut expected,
                    prefix_bits,
                    &tail,
                    0,
                    (byte_count as u64) * 8,
                );
                let mut digest = 0xcbf2_9ce4_8422_2325u64;
                for (index, (owner, snapshot)) in cases.iter().enumerate() {
                    assert_eq!(
                        owner.accessible_bit_len(),
                        Some(prefix_bits + (byte_count as u64) * 8)
                    );
                    owner.validate_active_writable().unwrap();
                    assert_eq!(
                        owner.accessible_bytes(),
                        &expected[..(prefix_bits + (byte_count as u64) * 8).div_ceil(8) as usize]
                    );
                    if let Some(snapshot) = snapshot {
                        assert_eq!(snapshot.accessible_bit_len(), Some(prefix_bits));
                        assert_eq!(
                            snapshot.accessible_bytes(),
                            &expected_prefix[..prefix_bits.div_ceil(8) as usize]
                        );
                    }
                    if index == 0 || index == cases.len() / 2 || index + 1 == cases.len() {
                        digest = fold_digest(digest, sampled_byte_digest(owner.accessible_bytes()));
                        if let Some(snapshot) = snapshot {
                            digest = fold_digest(
                                digest,
                                sampled_byte_digest(snapshot.accessible_bytes()),
                            );
                        }
                    }
                }
                add_work_digest(&mut work_digest, workload, byte_count, iterations, digest);
                measured_rows += 1;
                println!(
                    "copy_bits mode={configuration} workload={workload} bytes={byte_count} iterations={iterations} elapsed_ns={} case_slot_bytes={case_slot_bytes} setup_backing_capacity_bytes={setup_backing_capacity_bytes} digest={digest:016x}",
                    elapsed.as_nanos(),
                );
            }
        }

        assert!(
            measured_rows > 0,
            "the selected benchmark filters matched no rows"
        );
        println!(
            "work_digest={work_digest:016x} mode={configuration} workload={workload_filter} size={size_filter} repeats={repeat_scale} rows={measured_rows}"
        );
    }

    fn sampled_byte_digest(bytes: &[u8]) -> u64 {
        let stride = (bytes.len() / 1024).max(1);
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        for (index, byte) in bytes.iter().enumerate().step_by(stride) {
            digest = fold_digest(digest, (index as u64) ^ u64::from(*byte));
        }
        if let Some(last) = bytes.last() {
            digest = fold_digest(digest, (bytes.len() as u64) ^ u64::from(*last));
        }
        digest
    }

    fn fold_digest(digest: u64, value: u64) -> u64 {
        (digest ^ value).wrapping_mul(0x0000_0100_0000_01b3)
    }

    fn add_work_digest(
        digest: &mut u64,
        workload: &str,
        byte_count: usize,
        iterations: usize,
        row_digest: u64,
    ) {
        for byte in workload.bytes() {
            *digest = fold_digest(*digest, u64::from(byte));
        }
        *digest = fold_digest(*digest, byte_count as u64);
        *digest = fold_digest(*digest, iterations as u64);
        *digest = fold_digest(*digest, row_digest);
    }

    fn writable_with_bits(capacity: usize, bit_len: u64) -> BinaryStorage {
        let bytes = vec![0xa5; bit_len.div_ceil(8) as usize];
        BinaryStorage::writable(capacity)
            .continue_writable(0, &bytes, bit_len, bit_len)
            .expect("a fresh writable allocation has exact spare capacity")
    }

    #[test]
    fn shared_active_append_copies_without_growing_a_fitting_backing() {
        let mut owner = BinaryOwnerLease::try_active_writable(256).unwrap();
        assert_eq!(owner.append_active_writable(&[0xa5], 8, None), Ok(0));
        let snapshot = owner.clone_exact();
        let old_identity = snapshot.root_identity();
        let old_capacity = owner.retained_byte_charge();
        assert!(!owner.active_writable_is_uniquely_owned());

        let replacement = owner
            .prepare_active_writable_growth(&[0x3c], 8)
            .unwrap()
            .expect("a shared fitting backing still needs COW");
        assert_eq!(replacement.retained_byte_charge(), old_capacity);
        assert_eq!(owner.accessible_bit_len(), Some(8));
        assert_eq!(snapshot.storage().as_slice()[0], 0xa5);
        assert_eq!(
            owner.append_active_writable(&[0x3c], 8, Some(replacement)),
            Ok(8)
        );

        assert_ne!(owner.root_identity(), old_identity);
        assert_eq!(owner.retained_byte_charge(), old_capacity);
        assert_eq!(owner.accessible_bit_len(), Some(16));
        assert_eq!(&owner.storage().as_slice()[..2], &[0xa5, 0x3c]);
        assert_eq!(snapshot.root_identity(), old_identity);
        assert_eq!(snapshot.accessible_bit_len(), Some(8));
        assert_eq!(snapshot.storage().as_slice()[0], 0xa5);
        owner.validate_active_writable().unwrap();
        snapshot.validate_active_writable().unwrap();
    }

    #[test]
    fn active_owner_checked_zero_is_identity_while_private_zero_marks_apparent_extent() {
        let checked = BinaryOwnerLease::try_active_writable(256).unwrap();
        let checked_identity = checked.root_identity();
        let checked_charge = checked.retained_byte_charge();
        // The checked-zero transaction bypasses the writable continuation
        // entirely. Its exact source, epoch, state, and charge stay intact.
        assert_eq!(checked.accessible_bit_len(), Some(0));
        assert_eq!(checked.root_identity(), checked_identity);
        assert_eq!(checked.retained_byte_charge(), checked_charge);
        checked.validate_active_writable().unwrap();

        let mut private = BinaryOwnerLease::try_active_writable(256).unwrap();
        let private_identity = private.root_identity();
        assert_eq!(private.append_active_writable(&[], 0, None), Ok(0));
        assert_eq!(private.root_identity(), private_identity);
        assert_eq!(private.accessible_bit_len(), Some(0));
        private.validate_active_writable().unwrap();
        private.pin_active_writable().unwrap();
        assert_eq!(private.root_identity(), private_identity);
        assert_eq!(private.retained_byte_charge(), 0);
        private.validate().unwrap();
    }

    #[test]
    fn owner_lease_freezes_writable_pin_charge_without_arc_counting() {
        let sole = writable_with_bits(256, 512);
        let sole_root = sole.refc_info().id;
        let sole = BinaryOwnerLease::try_from_storage(sole).ok().unwrap();
        assert_eq!(sole.accessible_bytes().len(), 64);
        assert_eq!(sole.accessible_bit_len(), Some(512));
        assert_eq!(sole.retained_byte_charge(), 64);
        assert_eq!(sole.storage().refc_info().id, sole_root);

        let shared = writable_with_bits(256, 512);
        let alias = shared.clone();
        let shared_root = shared.refc_info().id;
        let shared = BinaryOwnerLease::try_from_storage(shared).ok().unwrap();
        assert_eq!(shared.retained_byte_charge(), 64);
        assert_eq!(shared.storage().refc_info().id, shared_root);
        drop(alias);
        assert_eq!(
            shared.retained_byte_charge(),
            64,
            "later alias retirement cannot change the captured B5 charge"
        );
        let relocated = shared.clone_exact();
        assert_eq!(relocated.retained_byte_charge(), 64);
        assert_eq!(relocated.storage().refc_info().id, shared_root);

        let untouched = BinaryStorage::writable(256);
        let untouched = BinaryOwnerLease::try_from_storage(untouched).ok().unwrap();
        assert!(untouched.accessible_bytes().is_empty());
        assert_eq!(untouched.accessible_bit_len(), Some(0));
        assert_eq!(untouched.retained_byte_charge(), 256);

        let used_zero = BinaryStorage::writable(256)
            .continue_writable(0, &[], 0, 0)
            .ok()
            .unwrap();
        let used_zero = BinaryOwnerLease::try_from_storage(used_zero).ok().unwrap();
        assert!(used_zero.accessible_bytes().is_empty());
        assert_eq!(used_zero.accessible_bit_len(), Some(0));
        assert_eq!(used_zero.retained_byte_charge(), 0);

        let slack_seven = BinaryOwnerLease::try_from_storage(writable_with_bits(8, 8))
            .ok()
            .unwrap();
        assert_eq!(slack_seven.retained_byte_charge(), 8);
        let slack_eight = BinaryOwnerLease::try_from_storage(writable_with_bits(9, 8))
            .ok()
            .unwrap();
        assert_eq!(slack_eight.retained_byte_charge(), 1);
    }

    #[test]
    fn owner_lease_preserves_repacked_writable_pin_metadata() {
        let writable = writable_with_bits(256, 512);
        let root_id = writable.refc_info().id;
        assert_eq!(writable.retained_byte_size(), 256);
        let source = BinaryOwnerLease::try_from_storage(writable.clone())
            .ok()
            .unwrap();
        let lease = source
            .try_repacked_retaining_root(vec![0x5a; 65])
            .ok()
            .unwrap();
        assert_eq!(
            writable.retained_byte_size(),
            64,
            "the repacked root edge pins the still-live writable source"
        );
        assert_eq!(lease.accessible_bytes(), &[0x5a; 65]);
        assert_eq!(lease.accessible_bit_len(), Some(520));
        assert_eq!(lease.retained_byte_charge(), 64);
        assert_eq!(lease.root_identity(), root_id);
        assert!(!lease.is_forced_retained());

        for (writable, expected_charge) in [
            (BinaryStorage::writable(256), 256),
            (
                BinaryStorage::writable(256)
                    .continue_writable(0, &[], 0, 0)
                    .ok()
                    .unwrap(),
                0,
            ),
        ] {
            let root_id = writable.refc_info().id;
            let source = BinaryOwnerLease::try_from_storage(writable).ok().unwrap();
            assert!(matches!(
                source.try_repacked_retaining_root(Vec::new()),
                Err(BinaryOwnerLeaseRepackFailure::Owner)
            ));
            assert_eq!(source.root_identity(), root_id);
            assert_eq!(source.retained_byte_charge(), expected_charge);
        }
    }

    #[test]
    fn owner_lease_rejection_returns_the_exact_storage() {
        let root: Arc<[u8]> = Arc::from(vec![0x5a; 64]);
        let root_id = root.as_ptr() as usize;
        let failure = BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(root))
            .err()
            .expect("a right-sized small ordinary owner stays inline");
        assert_eq!(
            failure.rejection,
            BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
        );
        assert_eq!(failure.storage.refc_info().id, root_id);

        let root: Arc<[u8]> = Arc::from(vec![0x6b; 65]);
        let root_id = root.as_ptr() as usize;
        let lease = BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(root))
            .ok()
            .expect("an ordinary value above the inline threshold needs a lease");
        assert_eq!(lease.accessible_bit_len(), Some(520));
        assert_eq!(lease.retained_byte_charge(), 65);
        assert_eq!(lease.storage().refc_info().id, root_id);

        let root: Arc<[u8]> = Arc::from(vec![0x7c; 1_024]);
        let root_id = root.as_ptr() as usize;
        let source = BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(root))
            .ok()
            .unwrap();
        assert!(matches!(
            source.try_repacked_retaining_root(vec![0x7d; 64]),
            Err(BinaryOwnerLeaseRepackFailure::Owner)
        ));
        assert_eq!(source.root_identity(), root_id);
        assert_eq!(source.accessible_bytes(), &[0x7c; 1_024]);
        assert_eq!(source.retained_byte_charge(), 1_024);
    }

    #[test]
    fn owner_lease_repack_chain_retains_one_original_root() {
        let root: Arc<[u8]> = Arc::from(vec![0x39; 1_024]);
        let weak = Arc::downgrade(&root);
        let identity = root.as_ptr() as usize;
        let source = BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(root))
            .ok()
            .unwrap();
        let first = source
            .try_repacked_retaining_root(vec![0xa5; 65])
            .ok()
            .unwrap();
        let last = first
            .try_repacked_retaining_root(vec![0x5a; 67])
            .ok()
            .unwrap();
        drop(first);
        drop(source);
        assert!(weak.upgrade().is_some());
        assert_eq!(last.root_identity(), identity);
        assert_eq!(last.retained_byte_charge(), 1_024);
        assert_eq!(last.accessible_bytes(), &[0x5a; 67]);
        assert_eq!(last.accessible_bit_len(), Some(536));
        drop(last);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn prepared_owner_allocation_fails_before_any_shared_owner_exists() {
        arm_prepared_owner_allocation_fault();
        assert!(BinaryOwnerLease::try_from_prepared_bytes(vec![0x39; 65]).is_err());

        let bytes = vec![0x39; 65];
        let byte_identity = bytes.as_ptr() as usize;
        let owner = BinaryOwnerLease::try_from_prepared_bytes(bytes).unwrap();
        let identity = owner.root_identity();
        assert_eq!(identity, byte_identity);
        let relocated = owner.clone_exact();
        assert_eq!(owner.accessible_bytes(), &[0x39; 65]);
        assert_eq!(owner.retained_byte_charge(), 65);
        assert_eq!(relocated.root_identity(), identity);
        assert_eq!(relocated.accessible_bytes(), owner.accessible_bytes());
    }
}

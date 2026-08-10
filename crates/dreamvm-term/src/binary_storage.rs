//! Private immutable storage shared by binaries, bitstrings, and match contexts.
//!
//! Ordinary binaries stay on the direct `Arc<[u8]>` path. A second, cold path
//! carries canonical value bytes together with an independently retained root.
//! The latter covers unaligned repacks. A closed third path retains an exact
//! native-resource binary lease without accepting arbitrary external owners.
//! A fourth path carries a binary accumulator's over-allocated buffer, so a
//! `<<Acc/binary, ...>>` loop grows one allocation instead of building a
//! right-sized one per iteration.

use std::sync::Arc;

use bytes::Bytes;

use crate::NativeResourceBinaryLease;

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
/// `bytes` is the whole allocation (OTP's `orig_size`) and `apparent_bits` is
/// how much of it the accumulator currently uses (OTP's `apparent_size`, kept
/// in bits so a `<<Acc/bitstring, ...>>` loop is representable). Bits at or
/// past `apparent_bits` are always zero, so appending only ever fills them in.
pub(crate) struct WritableBinaryAlloc {
    bytes: Vec<u8>,
    apparent_bits: u64,
}

impl WritableBinaryAlloc {
    /// An empty accumulator over a fresh `capacity`-byte allocation. This is
    /// `bs_init_writable`, which allocates the compiler's size hint up front.
    fn empty(capacity: usize) -> Self {
        Self {
            bytes: vec![0; capacity],
            apparent_bits: 0,
        }
    }

    /// The accumulator's used bytes, flooring a partial final byte the way
    /// OTP's `NBYTES`/`BYTE_SIZE` pair does at this boundary.
    #[inline]
    fn apparent_byte_size(&self) -> usize {
        self.apparent_bits.div_ceil(8) as usize
    }
}

/// Copy `bit_len` bits out of `src` at `src_bit` into `dst` at `dst_bit`,
/// MSB-first within each byte, clearing the rest of the destination's final
/// partial byte.
///
/// Whole-byte moves take the block path; anything unaligned falls to the
/// per-bit loop, which is what OTP's `copy_binary_to_buffer` does either way.
fn copy_bits(dst: &mut [u8], dst_bit: u64, src: &[u8], src_bit: u64, bit_len: u64) {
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
    Writable(Arc<WritableBinaryAlloc>),
}

impl RetainedBinaryRoot {
    #[inline]
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) | Self::Writable(_) => None,
            Self::NativeResource(lease) => Some(lease),
        }
    }

    #[inline]
    fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(root) => root.len(),
            Self::NativeResource(lease) => lease.retained_byte_size(),
            Self::Writable(alloc) => writable_retained_byte_size(alloc),
        }
    }

    #[inline]
    fn refc_info(&self, storage_refcount: usize) -> BinaryRefcInfo {
        match self {
            Self::Writable(alloc) => writable_refc_info(alloc, storage_refcount),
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
        }
    }
}

/// How many bytes an accumulator's allocation reports to
/// `binary:referenced_byte_size/1`.
///
/// While the accumulator is the allocation's only owner it reports the whole
/// allocation, exactly as OTP's writable refc binary does. The moment a second
/// owner appears -- a message copy, an ETS insert, a derived sub-binary -- OTP
/// pins the binary and reallocates it down to its used bytes
/// (`erts_pin_writable_binary`), keeping the slack only when it is under eight
/// bytes. Ownership count is DREAM's pin: a shared allocation reports the used
/// bytes, so both the escaping value and the value it escaped from agree with
/// C BEAM without a separate writable flag to clear.
#[inline]
fn writable_retained_byte_size(alloc: &Arc<WritableBinaryAlloc>) -> usize {
    let allocated = alloc.bytes.len();
    if Arc::strong_count(alloc) == 1 {
        return allocated;
    }
    let apparent = alloc.apparent_byte_size();
    if allocated - apparent < WRITABLE_PIN_SLACK {
        allocated
    } else {
        apparent
    }
}

#[inline]
fn writable_refc_info(alloc: &Arc<WritableBinaryAlloc>, storage_refcount: usize) -> BinaryRefcInfo {
    BinaryRefcInfo {
        id: alloc.bytes.as_ptr() as usize,
        size: writable_retained_byte_size(alloc),
        // `alloc` owns one count on behalf of the retained storage. Add the
        // storage's term owners without counting that edge twice.
        refcount: Arc::strong_count(alloc)
            .saturating_add(storage_refcount)
            .saturating_sub(1),
    }
}

pub(crate) enum RetainedBinaryStorage {
    NativeResource(NativeResourceBinaryLease),
    Repacked {
        /// Canonical bytes read by value operations.
        bytes: Bytes,
        /// Allocation whose lifetime and identity survive derived views.
        root: RetainedBinaryRoot,
    },
}

impl RetainedBinaryStorage {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::NativeResource(lease) => lease.as_slice(),
            Self::Repacked { bytes, .. } => bytes,
        }
    }

    #[inline]
    fn retained_byte_size(&self) -> usize {
        match self {
            Self::NativeResource(lease) => lease.retained_byte_size(),
            Self::Repacked { root, .. } => root.retained_byte_size(),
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
            Self::Repacked { root, .. } => root.refc_info(storage_refcount),
        }
    }

    #[inline]
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::NativeResource(lease) => Some(lease),
            Self::Repacked { root, .. } => root.native_resource_lease(),
        }
    }
}

/// Immutable value bytes plus the root retained by large derived views.
///
/// `Ordinary` is the common path: cloning it performs exactly one `Arc`
/// refcount increment and allocates no metadata. `Writable` carries a binary
/// accumulator's over-allocated buffer. `Retained` is the cold path for a
/// closed native binary lease or an unaligned repack that must preserve an
/// earlier root. The variants fit the common 16-byte layout.
#[derive(Clone)]
pub(crate) enum BinaryStorage {
    Ordinary(Arc<[u8]>),
    Writable(Arc<WritableBinaryAlloc>),
    Retained(Arc<RetainedBinaryStorage>),
}

impl BinaryStorage {
    #[inline]
    pub(crate) fn ordinary(bytes: Arc<[u8]>) -> Self {
        Self::Ordinary(bytes)
    }

    /// An empty binary accumulator over a fresh `capacity`-byte allocation.
    #[inline]
    pub(crate) fn writable(capacity: usize) -> Self {
        Self::Writable(Arc::new(WritableBinaryAlloc::empty(capacity)))
    }

    /// Whether this storage is a binary accumulator's allocation.
    ///
    /// A writable value is a refc binary at every size in OTP, so it never
    /// takes the small-value on-heap modelling the other storages do.
    #[inline]
    pub(crate) fn is_writable(&self) -> bool {
        matches!(self, Self::Writable(_))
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
    pub(crate) fn continue_writable(
        self,
        used_bits: u64,
        tail: &[u8],
        bit_len: u64,
    ) -> Result<Self, Self> {
        let Self::Writable(mut alloc) = self else {
            return Err(self);
        };
        let needed = (used_bits + bit_len).div_ceil(8) as usize;
        if alloc.apparent_bits != used_bits || alloc.bytes.len() < needed {
            return Err(Self::Writable(alloc));
        }
        let Some(owned) = Arc::get_mut(&mut alloc) else {
            return Err(Self::Writable(alloc));
        };
        copy_bits(&mut owned.bytes, used_bits, tail, 0, bit_len);
        owned.apparent_bits = used_bits + bit_len;
        Ok(Self::Writable(alloc))
    }

    /// Seed a fresh accumulator from `bit_len` bits of this storage at
    /// `bit_offset`, followed by `tail_bits` bits of `tail`.
    ///
    /// This is OTP's copying branch: allocate room to grow, copy the source in,
    /// then append. The returned bit count is the payload copied out of the
    /// source, which is what OTP charges reductions for.
    pub(crate) fn seed_writable(
        &self,
        bit_offset: u64,
        bit_len: u64,
        tail: &[u8],
        tail_bits: u64,
    ) -> Self {
        let total_bits = bit_len + tail_bits;
        let capacity =
            grown_writable_bytes(total_bits.div_ceil(8) as usize).max(MIN_WRITABLE_BYTES);
        let mut alloc = WritableBinaryAlloc::empty(capacity);
        copy_bits(&mut alloc.bytes, 0, self.as_slice(), bit_offset, bit_len);
        copy_bits(&mut alloc.bytes, bit_len, tail, 0, tail_bits);
        alloc.apparent_bits = total_bits;
        Self::Writable(Arc::new(alloc))
    }

    /// Root bytes selected from one exact native-resource allocation.
    #[inline]
    pub(crate) fn native_resource(lease: NativeResourceBinaryLease) -> Self {
        Self::Retained(Arc::new(RetainedBinaryStorage::NativeResource(lease)))
    }

    /// Repack value bytes while retaining this storage's original root.
    #[inline]
    pub(crate) fn repacked(&self, bytes: Vec<u8>) -> Self {
        let root = match self {
            Self::Ordinary(root) => RetainedBinaryRoot::Ordinary(Arc::clone(root)),
            Self::Writable(alloc) => RetainedBinaryRoot::Writable(Arc::clone(alloc)),
            Self::Retained(storage) => match &**storage {
                RetainedBinaryStorage::NativeResource(lease) => {
                    RetainedBinaryRoot::NativeResource(lease.clone())
                }
                RetainedBinaryStorage::Repacked { root, .. } => root.clone(),
            },
        };
        Self::Retained(Arc::new(RetainedBinaryStorage::Repacked {
            bytes: Bytes::from(bytes),
            root,
        }))
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Ordinary(bytes) => bytes,
            Self::Writable(alloc) => &alloc.bytes,
            Self::Retained(storage) => storage.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    pub(crate) fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(bytes) => bytes.len(),
            Self::Writable(alloc) => writable_retained_byte_size(alloc),
            Self::Retained(storage) => storage.retained_byte_size(),
        }
    }

    /// Whether this value uses a retained-root or accumulator representation
    /// even if its visible window is small.
    #[inline]
    pub(crate) fn is_retained(&self) -> bool {
        matches!(self, Self::Retained(_) | Self::Writable(_))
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
            Self::Writable(alloc) => writable_refc_info(alloc, 1),
            Self::Retained(storage) => storage.refc_info(Arc::strong_count(storage)),
        }
    }

    #[inline]
    pub(crate) fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) | Self::Writable(_) => None,
            Self::Retained(storage) => storage.native_resource_lease(),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn ordinary_arc(&self) -> Option<&Arc<[u8]>> {
        match self {
            Self::Ordinary(bytes) => Some(bytes),
            Self::Writable(_) | Self::Retained(_) => None,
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

//! Private immutable storage shared by binaries, bitstrings, and match contexts.
//!
//! Ordinary binaries stay on the direct `Arc<[u8]>` path. One cold path carries
//! everything else, in three shapes: canonical value bytes together with an
//! independently retained root, which covers unaligned repacks; an exact
//! native-resource binary lease, retained without accepting arbitrary external
//! owners; and a binary accumulator's over-allocated buffer, so a
//! `<<Acc/binary, ...>>` loop grows one allocation instead of building a
//! right-sized one per iteration.

use std::sync::Arc;

use bytes::Bytes;

use crate::NativeResourceBinaryLease;

/// The construction-wide binary system limit used before allocation.
///
/// This also leaves room for the in-band `used_bits + 1` writable state. The
/// checked construction preflight rejects an accumulated extent beyond this
/// bound before the source is moved or mutated.
pub(crate) const BINARY_SYSTEM_LIMIT_BITS: u64 = 1 << 48;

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
    fn empty(capacity: usize) -> Self {
        Self {
            bytes: std::iter::repeat_n(0, capacity).collect(),
            extent: 0,
        }
    }

    #[inline]
    fn logical_bits(&self) -> u64 {
        if self.extent == 0 { 0 } else { self.extent - 1 }
    }

    /// The accumulator's used bytes, flooring a partial final byte the way
    /// OTP's `NBYTES`/`BYTE_SIZE` pair does at this boundary.
    #[inline]
    fn apparent_byte_size(&self) -> usize {
        if self.extent == 0 {
            self.bytes.len()
        } else {
            self.logical_bits().div_ceil(8) as usize
        }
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
}

impl RetainedBinaryRoot {
    #[inline]
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) => None,
            Self::NativeResource(lease) => Some(lease),
        }
    }

    #[inline]
    fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(root) => root.len(),
            Self::NativeResource(lease) => lease.retained_byte_size(),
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
/// Ownership count is DREAM's current safe-Rust approximation of OTP's
/// persistent writable flag. It models the pin while an alias is live but does
/// not remember cross-owner pin history after that alias disappears. A later
/// B5 owner must snapshot the observed charge before creating its own clones;
/// persistent alias-cohort pin state remains a separate owner-cutover problem.
#[inline]
fn writable_retained_byte_size(alloc: &WritableBinaryAlloc, owners: usize) -> usize {
    let allocated = alloc.bytes.len();
    if owners == 1 && Arc::strong_count(&alloc.bytes) == 1 {
        return allocated;
    }
    let apparent = alloc.apparent_byte_size();
    if allocated - apparent < WRITABLE_PIN_SLACK {
        allocated
    } else {
        apparent
    }
}

pub(crate) enum RetainedBinaryStorage {
    NativeResource(NativeResourceBinaryLease),
    /// A binary accumulator's allocation. This shares the cold storage box
    /// with the other retained shapes so [`BinaryStorage`] keeps two variants
    /// and its sixteen-byte layout.
    Writable(WritableBinaryAlloc),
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
            Self::Writable(alloc) => &alloc.bytes,
            Self::Repacked { bytes, .. } => bytes,
        }
    }

    #[inline]
    fn retained_byte_size(&self, storage_refcount: usize) -> usize {
        match self {
            Self::NativeResource(lease) => lease.retained_byte_size(),
            Self::Writable(alloc) => writable_retained_byte_size(alloc, storage_refcount),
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
            // The allocation has exactly its storage's owners: there is no
            // separate root reference to discount.
            Self::Writable(alloc) => BinaryRefcInfo {
                id: alloc.bytes.as_ptr() as usize,
                size: writable_retained_byte_size(alloc, storage_refcount),
                refcount: storage_refcount,
            },
            Self::Repacked { root, .. } => root.refc_info(storage_refcount),
        }
    }

    #[inline]
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::NativeResource(lease) => Some(lease),
            Self::Writable(_) => None,
            Self::Repacked { root, .. } => root.native_resource_lease(),
        }
    }
}

/// Immutable value bytes plus the root retained by large derived views.
///
/// `Ordinary` is the common path: cloning it performs exactly one `Arc`
/// refcount increment and allocates no metadata. `Retained` is the cold path
/// for a closed native binary lease, a binary accumulator's over-allocated
/// buffer, or an unaligned repack that must preserve an earlier root. Keeping
/// two outer variants preserves the common 16-byte layout.
#[derive(Clone)]
pub(crate) enum BinaryStorage {
    Ordinary(Arc<[u8]>),
    Retained(Arc<RetainedBinaryStorage>),
}

const _: () = {
    assert!(std::mem::size_of::<WritableBinaryAlloc>() == 24);
    assert!(std::mem::size_of::<RetainedBinaryRoot>() == 16);
    assert!(std::mem::size_of::<RetainedBinaryStorage>() == 56);
    assert!(std::mem::size_of::<BinaryStorage>() == 16);
};

impl BinaryStorage {
    #[inline]
    pub(crate) fn ordinary(bytes: Arc<[u8]>) -> Self {
        Self::Ordinary(bytes)
    }

    /// An empty binary accumulator over a fresh `capacity`-byte allocation.
    #[inline]
    pub(crate) fn writable(capacity: usize) -> Self {
        Self::Retained(Arc::new(RetainedBinaryStorage::Writable(
            WritableBinaryAlloc::empty(capacity),
        )))
    }

    /// Whether this storage is a binary accumulator's allocation.
    ///
    /// A writable value is a refc binary at every size in OTP, so it never
    /// takes the small-value on-heap modelling the other storages do.
    #[inline]
    pub(crate) fn is_writable(&self) -> bool {
        matches!(self, Self::Retained(storage)
            if matches!(**storage, RetainedBinaryStorage::Writable(_)))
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
        total_bits: u64,
    ) -> Result<Self, Self> {
        let Self::Retained(mut storage) = self else {
            return Err(self);
        };
        debug_assert_eq!(used_bits.checked_add(bit_len), Some(total_bits));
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
        copy_bits(bytes, used_bits, tail, 0, bit_len);
        alloc.mark_used(total_bits);
        Ok(Self::Retained(storage))
    }

    /// Copy a shared writable value into OTP's private-append fallback.
    ///
    /// Unlike ordinary append seeding, this path has no 256-byte floor. OTP
    /// grows from the exact used byte count, including a zero-capacity result
    /// when tracing made an untouched empty writable non-writable.
    pub(crate) fn seed_private_writable(
        &self,
        bit_offset: u64,
        bit_len: u64,
        tail: &[u8],
        tail_bits: u64,
        total_bits: u64,
    ) -> Self {
        debug_assert_eq!(bit_len.checked_add(tail_bits), Some(total_bits));
        let capacity = grown_writable_bytes(total_bits.div_ceil(8) as usize);
        let mut alloc = WritableBinaryAlloc::empty(capacity);
        let bytes = Arc::get_mut(&mut alloc.bytes).expect("a just-created allocation is unshared");
        copy_bits(bytes, 0, self.as_slice(), bit_offset, bit_len);
        copy_bits(bytes, bit_len, tail, 0, tail_bits);
        alloc.mark_used(total_bits);
        Self::Retained(Arc::new(RetainedBinaryStorage::Writable(alloc)))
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
        total_bits: u64,
    ) -> Self {
        debug_assert_eq!(bit_len.checked_add(tail_bits), Some(total_bits));
        let capacity =
            grown_writable_bytes(total_bits.div_ceil(8) as usize).max(MIN_WRITABLE_BYTES);
        let mut alloc = WritableBinaryAlloc::empty(capacity);
        let bytes = Arc::get_mut(&mut alloc.bytes).expect("a just-created allocation is unshared");
        copy_bits(bytes, 0, self.as_slice(), bit_offset, bit_len);
        copy_bits(bytes, bit_len, tail, 0, tail_bits);
        alloc.mark_used(total_bits);
        Self::Retained(Arc::new(RetainedBinaryStorage::Writable(alloc)))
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
            Self::Retained(storage) => match &**storage {
                RetainedBinaryStorage::NativeResource(lease) => {
                    RetainedBinaryRoot::NativeResource(lease.clone())
                }
                // The accumulator's allocation IS an ordinary root; a repack
                // of part of it retains exactly that, with no accumulator
                // shape for the retained side to know about.
                RetainedBinaryStorage::Writable(alloc) => {
                    RetainedBinaryRoot::Ordinary(Arc::clone(&alloc.bytes))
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
            Self::Retained(storage) => storage.retained_byte_size(Arc::strong_count(storage)),
        }
    }

    /// Whether this value uses the cold retained-root representation even if
    /// its visible window is small.
    #[inline]
    pub(crate) fn is_retained(&self) -> bool {
        matches!(self, Self::Retained(_))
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

    #[inline]
    pub(crate) fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) => None,
            Self::Retained(storage) => storage.native_resource_lease(),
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

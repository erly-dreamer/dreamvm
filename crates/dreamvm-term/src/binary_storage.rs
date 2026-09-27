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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::Mutex;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(all(feature = "term-heap-kernel-migration", test))]
use std::cell::Cell;

use bytes::Bytes;
#[cfg(feature = "term-heap-kernel-migration")]
use triomphe::ThinArc;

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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    lifecycle: Arc<LegacyWritableLifecycle>,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    storage_id: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
static NEXT_LEGACY_WRITABLE_STORAGE_ID: AtomicUsize = AtomicUsize::new(1);

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn next_legacy_writable_storage_id() -> usize {
    let id = NEXT_LEGACY_WRITABLE_STORAGE_ID.fetch_add(1, Ordering::Relaxed);
    assert_ne!(id, 0, "legacy writable storage identity exhausted");
    id
}

/// Shared scalar observations for the legacy owning-Term writable path.
///
/// A raw [`crate::Term`] clone duplicates an Erlang value word, not an OTP
/// `ProcBin`. Growing the writer must therefore update the retained-capacity
/// observation seen by every clone without granting any clone mutable-byte
/// authority. Selected execution never constructs this object: its resident
/// descriptor is the sole writer and lifecycle authority.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) struct LegacyWritableLifecycle {
    state: Mutex<LegacyWritableLifecycleState>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct LegacyWritableLifecycleState {
    retained_capacity: usize,
    apparent_bytes: usize,
    current_storage_id: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl LegacyWritableLifecycle {
    fn active(capacity: usize) -> Self {
        Self {
            state: Mutex::new(LegacyWritableLifecycleState {
                retained_capacity: capacity,
                apparent_bytes: capacity,
                current_storage_id: 0,
            }),
        }
    }

    fn publish_initial(&self, storage_id: usize, retained_capacity: usize, apparent_bytes: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.retained_capacity = retained_capacity;
        state.apparent_bytes = apparent_bytes;
        state.current_storage_id = storage_id;
    }

    fn publish_replacement(
        &self,
        expected_storage_id: usize,
        replacement_storage_id: usize,
        retained_capacity: usize,
        apparent_bytes: usize,
    ) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.current_storage_id != expected_storage_id {
            return false;
        }
        state.retained_capacity = retained_capacity;
        state.apparent_bytes = apparent_bytes;
        state.current_storage_id = replacement_storage_id;
        true
    }

    fn is_current(&self, storage_id: usize) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.current_storage_id == storage_id
    }

    fn retained_capacity(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retained_capacity
    }

    fn current_retained_capacity(&self, storage_id: usize) -> Option<usize> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.current_storage_id == storage_id).then_some(state.retained_capacity)
    }

    fn identity(&self) -> usize {
        self as *const Self as usize
    }

    fn pin(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.retained_capacity.saturating_sub(state.apparent_bytes) >= WRITABLE_PIN_SLACK {
            state.retained_capacity = state.apparent_bytes;
        }
        state.current_storage_id = 0;
    }

    fn retire_if_current(&self, storage_id: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.current_storage_id == storage_id {
            state.current_storage_id = 0;
        }
    }
}

impl WritableBinaryAlloc {
    /// An empty accumulator over a fresh `capacity`-byte allocation. This is
    /// `bs_init_writable`, which allocates the compiler's size hint up front.
    fn empty(capacity: usize) -> Self {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        return Self::empty_with_lifecycle(
            capacity,
            Arc::new(LegacyWritableLifecycle::active(capacity)),
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        Self {
            bytes: std::iter::repeat_n(0, capacity).collect(),
            extent: 0,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn empty_with_lifecycle(capacity: usize, lifecycle: Arc<LegacyWritableLifecycle>) -> Self {
        Self {
            bytes: std::iter::repeat_n(0, capacity).collect(),
            extent: 0,
            lifecycle,
            storage_id: next_legacy_writable_storage_id(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn try_empty(capacity: usize) -> Result<Self, ()> {
        #[cfg(test)]
        if ACTIVE_WRITABLE_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
            return Err(());
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(capacity).map_err(|_| ())?;
        bytes.resize(capacity, 0);
        Ok(Self {
            bytes: Arc::from(bytes.into_boxed_slice()),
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
    #[cfg(feature = "term-heap-kernel-migration")]
    fn pin_apparent_byte_size(&self) -> usize {
        if self.extent == 0 {
            self.bytes.len()
        } else {
            self.logical_byte_size()
        }
    }

    #[inline]
    #[cfg(feature = "term-heap-kernel-migration")]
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
/// Whole-byte moves take the block path; anything unaligned falls to the
/// per-bit loop, which is what OTP's `copy_binary_to_buffer` does either way.
pub(crate) fn copy_bits(dst: &mut [u8], dst_bit: u64, src: &[u8], src_bit: u64, bit_len: u64) {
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    LegacyWritable {
        root: Arc<[u8]>,
        lifecycle: Arc<LegacyWritableLifecycle>,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    PinnedWritable {
        root: Arc<[u8]>,
        retained_byte_charge: usize,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    Prepared(ThinArc<(), u8>),
}

impl RetainedBinaryRoot {
    #[inline]
    fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        match self {
            Self::Ordinary(_) => None,
            Self::NativeResource(lease) => Some(lease),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::LegacyWritable { .. } => None,
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::PinnedWritable { .. } => None,
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Prepared(_) => None,
        }
    }

    #[inline]
    fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(root) => root.len(),
            Self::NativeResource(lease) => lease.retained_byte_size(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::LegacyWritable { lifecycle, .. } => lifecycle.retained_capacity(),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::PinnedWritable {
                retained_byte_charge,
                ..
            } => *retained_byte_charge,
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Prepared(root) => root.slice.len(),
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::LegacyWritable { root, lifecycle } => BinaryRefcInfo {
                id: lifecycle.identity(),
                size: lifecycle.retained_capacity(),
                // Legacy owning-Term refcounts remain the existing wrapper
                // approximation until this raw authority is deleted. The
                // shared identity and retained-capacity semantics are exact.
                refcount: Arc::strong_count(root)
                    .saturating_add(storage_refcount)
                    .saturating_sub(1),
            },
            #[cfg(feature = "term-heap-kernel-migration")]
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
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Prepared(root) => BinaryRefcInfo {
                id: root.slice.as_ptr() as usize,
                size: root.slice.len(),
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
/// Ownership count is DREAM's current safe-Rust approximation of OTP's
/// persistent writable flag. It models the pin while an alias is live but does
/// not remember cross-owner pin history after that alias disappears. A later
/// B5 owner must snapshot the observed charge before creating its own clones;
/// persistent alias-cohort pin state remains a separate owner-cutover problem.
#[inline]
#[cfg(feature = "term-heap-kernel-migration")]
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
fn writable_retained_byte_size(
    alloc: &WritableBinaryAlloc,
    owners: usize,
    #[cfg(not(feature = "term-heap-kernel-migration"))] storage_id: usize,
) -> usize {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let _ = (owners, storage_id);
        alloc.lifecycle.retained_capacity()
    }
    #[cfg(feature = "term-heap-kernel-migration")]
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
    Repacked {
        /// Canonical bytes read by value operations.
        bytes: Bytes,
        /// Allocation whose lifetime and identity survive derived views.
        root: RetainedBinaryRoot,
    },
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Drop for RetainedBinaryStorage {
    fn drop(&mut self) {
        if let Self::Writable(alloc) = self {
            alloc.lifecycle.retire_if_current(alloc.storage_id);
        }
    }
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

    /// Canonical bytes visible through an immutable owner lease.
    ///
    /// Writable storage keeps spare allocation bytes after its apparent end;
    /// those bytes belong to the retained root but not to the value.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[inline]
    fn accessible_bytes(&self) -> &[u8] {
        match self {
            Self::Writable(alloc) => &alloc.bytes[..alloc.logical_byte_size()],
            Self::NativeResource(lease) => lease.as_slice(),
            Self::Repacked { bytes, .. } => bytes,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[inline]
    fn accessible_bit_len(&self) -> Option<u64> {
        match self {
            Self::Writable(alloc) => Some(alloc.logical_bits()),
            Self::NativeResource(_) | Self::Repacked { .. } => {
                u64::try_from(self.accessible_bytes().len())
                    .ok()?
                    .checked_mul(8)
            }
        }
    }

    #[inline]
    fn retained_byte_size(&self, storage_refcount: usize, _storage_id: usize) -> usize {
        match self {
            Self::NativeResource(lease) => lease.retained_byte_size(),
            Self::Writable(alloc) => writable_retained_byte_size(
                alloc,
                storage_refcount,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                _storage_id,
            ),
            Self::Repacked { root, .. } => root.retained_byte_size(),
        }
    }

    #[inline]
    fn refc_info(&self, storage_refcount: usize, _storage_id: usize) -> BinaryRefcInfo {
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
                id: {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        alloc.bytes.as_ptr() as usize
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        alloc.lifecycle.identity()
                    }
                },
                size: writable_retained_byte_size(
                    alloc,
                    storage_refcount,
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    _storage_id,
                ),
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
    #[cfg(feature = "term-heap-kernel-migration")]
    assert!(std::mem::size_of::<WritableBinaryAlloc>() == 24);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert!(std::mem::size_of::<WritableBinaryAlloc>() == 40);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert!(std::mem::size_of::<RetainedBinaryRoot>() == 32);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert!(std::mem::size_of::<RetainedBinaryStorage>() == 64);
    assert!(std::mem::size_of::<BinaryStorage>() == 16);
};

#[cfg(feature = "term-heap-kernel-migration")]
const BINARY_OWNER_LEASE_INLINE_BITS: u64 = 512;
#[cfg(feature = "term-heap-kernel-migration")]
const BINARY_OWNER_LEASE_MAX_BITS: u64 = BINARY_SYSTEM_LIMIT_BITS;

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinaryOwnerLeaseRejection {
    UnforcedInlineSizedOwner,
    BitExtentOverflow,
    BitExtentLimit,
    RetainedByteChargeMismatch,
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum BinaryOwnerLeaseRepackFailure {
    Allocation,
    Owner,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct BinaryOwnerLease {
    storage: BinaryOwnerLeaseStorage,
    retained_byte_charge: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveWritableSeedCapacity {
    FreshExact,
    Checked,
    Private,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum BinaryOwnerLeaseStorage {
    Existing(BinaryStorage),
    Prepared(ThinArc<(), u8>),
    Repacked(ThinArc<RetainedBinaryRoot, u8>),
}

#[cfg(feature = "term-heap-kernel-migration")]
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
                RetainedBinaryStorage::Repacked { bytes, root } => (
                    u64::try_from(bytes.len())
                        .ok()
                        .and_then(|bytes| bytes.checked_mul(8))
                        .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?,
                    false,
                    root.retained_byte_size(),
                ),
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
            storage: BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(Arc::new(
                RetainedBinaryStorage::Writable(alloc),
            ))),
            retained_byte_charge: capacity,
        })
    }

    /// Fallibly seed one fresh active owner from immutable source bits.
    ///
    /// The source remains borrowed and unchanged. Every allocation and copy
    /// completes before the returned owner can enter a RegionSet candidate.
    /// The caller selects exact fresh construction, OTP's checked 256-byte
    /// floor, or private growth from the resulting extent, including zero.
    #[cfg(feature = "term-heap-kernel-migration")]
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
            storage: BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(Arc::new(
                RetainedBinaryStorage::Writable(alloc),
            ))),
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
        if needed <= alloc.bytes.len() {
            return Ok(None);
        }
        let capacity = grown_writable_bytes(needed);
        let mut replacement = WritableBinaryAlloc::try_empty(capacity)?;
        let bytes = Arc::get_mut(&mut replacement.bytes).ok_or(())?;
        copy_bits(bytes, 0, &alloc.bytes, 0, used_bits);
        copy_bits(bytes, used_bits, tail, 0, tail_bits);
        replacement.mark_used(total_bits);
        Ok(Some(Self {
            storage: BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(Arc::new(
                RetainedBinaryStorage::Writable(replacement),
            ))),
            retained_byte_charge: capacity,
        }))
    }

    /// Fallibly copy one consuming host buffer into a shared leased owner.
    pub(crate) fn try_from_prepared_bytes(bytes: Vec<u8>) -> Result<Self, triomphe::AllocError> {
        #[cfg(test)]
        if PREPARED_OWNER_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
            return Err(triomphe::AllocError);
        }
        Self::try_from_prepared_iter(bytes.into_iter())
    }

    fn try_from_prepared_iter(
        bytes: impl ExactSizeIterator<Item = u8>,
    ) -> Result<Self, triomphe::AllocError> {
        let owner = ThinArc::try_from_header_and_iter((), bytes)?;
        let retained_byte_charge = owner.slice.len();
        Ok(Self {
            storage: BinaryOwnerLeaseStorage::Prepared(owner),
            retained_byte_charge,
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
            BinaryOwnerLeaseStorage::Repacked(repacked) => repacked.header.header.clone(),
        };
        if root.retained_byte_size() != self.retained_byte_charge {
            return Err(BinaryOwnerLeaseRepackFailure::Owner);
        }
        #[cfg(test)]
        if PREPARED_OWNER_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
            return Err(BinaryOwnerLeaseRepackFailure::Allocation);
        }
        let repacked = ThinArc::try_from_header_and_iter(root, bytes.into_iter())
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
            BinaryOwnerLeaseStorage::Prepared(bytes) => &bytes.slice,
            BinaryOwnerLeaseStorage::Repacked(bytes) => &bytes.slice,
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
            BinaryOwnerLeaseStorage::Prepared(bytes) => BinaryRefcInfo {
                id: bytes.slice.as_ptr() as usize,
                size: bytes.slice.len(),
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
            BinaryOwnerLeaseStorage::Prepared(bytes) => {
                u64::try_from(bytes.slice.len()).ok()?.checked_mul(8)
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
            BinaryOwnerLeaseStorage::Existing(BinaryStorage::Retained(storage))
                if matches!(
                    &**storage,
                    RetainedBinaryStorage::NativeResource(_)
                        | RetainedBinaryStorage::Writable(_)
                )
        )
    }

    #[inline]
    pub(crate) fn validate(&self) -> Result<(), BinaryOwnerLeaseRejection> {
        let retained_byte_charge = match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => Self::profile(storage)?.2,
            BinaryOwnerLeaseStorage::Prepared(bytes) => bytes.slice.len(),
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
            BinaryOwnerLeaseStorage::Prepared(_) | BinaryOwnerLeaseStorage::Repacked(_) => {
                panic!(
                    "a selected prepared or repacked lease has no legacy BinaryStorage projection"
                )
            }
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn storage(&self) -> &BinaryStorage {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage,
            BinaryOwnerLeaseStorage::Prepared(_) | BinaryOwnerLeaseStorage::Repacked(_) => {
                panic!(
                    "a selected prepared or repacked lease has no legacy BinaryStorage projection"
                )
            }
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn root_identity(&self) -> usize {
        match &self.storage {
            BinaryOwnerLeaseStorage::Existing(storage) => storage.refc_info().id,
            BinaryOwnerLeaseStorage::Prepared(bytes) => bytes.slice.as_ptr() as usize,
            BinaryOwnerLeaseStorage::Repacked(bytes) => bytes.header.header.refc_info(1).id,
        }
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", test))]
thread_local! {
    static PREPARED_OWNER_ALLOCATION_FAULT: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_WRITABLE_ALLOCATION_FAULT: Cell<bool> = const { Cell::new(false) };
}

#[cfg(all(feature = "term-heap-kernel-migration", test))]
pub(crate) fn arm_prepared_owner_allocation_fault() {
    PREPARED_OWNER_ALLOCATION_FAULT.with(|armed| armed.set(true));
}

#[cfg(all(feature = "term-heap-kernel-migration", test))]
pub(crate) fn arm_active_writable_allocation_fault() {
    ACTIVE_WRITABLE_ALLOCATION_FAULT.with(|armed| armed.set(true));
}

#[cfg(feature = "term-heap-kernel-migration")]
const _: () = {
    assert!(std::mem::size_of::<BinaryStorage>() == 16);
    assert!(std::mem::size_of::<WritableBinaryAlloc>() == 24);
    assert!(std::mem::size_of::<RetainedBinaryRoot>() == 32);
    assert!(std::mem::size_of::<RetainedBinaryStorage>() == 64);
    assert!(std::mem::size_of::<BinaryOwnerLease>() == 32);
};

impl BinaryStorage {
    #[inline]
    pub(crate) fn ordinary(bytes: Arc<[u8]>) -> Self {
        Self::Ordinary(bytes)
    }

    /// An empty binary accumulator over a fresh `capacity`-byte allocation.
    #[inline]
    pub(crate) fn writable(capacity: usize) -> Self {
        let storage = Arc::new(RetainedBinaryStorage::Writable(WritableBinaryAlloc::empty(
            capacity,
        )));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let RetainedBinaryStorage::Writable(alloc) = &*storage {
            alloc
                .lifecycle
                .publish_initial(alloc.storage_id, capacity, capacity);
        }
        Self::Retained(storage)
    }

    /// Whether this storage is a binary accumulator's allocation.
    ///
    /// A writable value is a refc binary at every size in OTP, so it never
    /// takes the small-value on-heap modelling the other storages do.
    #[inline]
    pub(crate) fn is_writable(&self) -> bool {
        matches!(self, Self::Retained(storage)
        if matches!(&**storage, RetainedBinaryStorage::Writable(alloc)
            if {
                #[cfg(feature = "term-heap-kernel-migration")]
                { true }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                { let _ = alloc; true }
            }))
    }

    /// Retained capacity when this wrapper is the cohort's current writer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub(crate) fn current_legacy_writable_capacity(&self) -> Option<usize> {
        match self {
            Self::Retained(storage) => match &**storage {
                RetainedBinaryStorage::Writable(alloc) => {
                    alloc.lifecycle.current_retained_capacity(alloc.storage_id)
                }
                RetainedBinaryStorage::NativeResource(_)
                | RetainedBinaryStorage::Repacked { .. } => None,
            },
            Self::Ordinary(_) => None,
        }
    }

    /// Retire and shrink one legacy writable cohort before a match or escape.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn pin_legacy_writable(&self) {
        match self {
            Self::Retained(storage) => match &**storage {
                RetainedBinaryStorage::Writable(alloc) => alloc.lifecycle.pin(),
                RetainedBinaryStorage::Repacked {
                    root: RetainedBinaryRoot::LegacyWritable { lifecycle, .. },
                    ..
                } => lifecycle.pin(),
                RetainedBinaryStorage::NativeResource(_)
                | RetainedBinaryStorage::Repacked { .. } => {}
            },
            Self::Ordinary(_) => {}
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[inline]
    pub(crate) fn pin_legacy_writable(&self) {}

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
    #[cfg(feature = "term-heap-kernel-migration")]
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
                if alloc.logical_bits() == used_bits && alloc.bytes.len() >= needed && {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        true
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        alloc.lifecycle.is_current(alloc.storage_id)
                    }
                } => {}
            _ => return Err(Self::Retained(storage)),
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let storage_id = match &*storage {
            RetainedBinaryStorage::Writable(alloc) => alloc.storage_id,
            _ => unreachable!("the writable preflight selected one writable storage"),
        };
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert!(
            alloc.lifecycle.publish_replacement(
                storage_id,
                storage_id,
                alloc.bytes.len(),
                usize::try_from(total_bits.div_ceil(8))
                    .expect("the binary system limit fits a host byte extent"),
            )
        );
        Ok(Self::Retained(storage))
    }

    /// Fill one already-committed unpublished writable suffix.
    ///
    /// Capacity and extent were validated by the growth phase. Sole ownership
    /// makes this copy allocation-free and infallible for a coherent staged
    /// writer.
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

    /// Copy a shared writable value into OTP's private-append fallback.
    ///
    /// Unlike ordinary append seeding, this path has no 256-byte floor. OTP
    /// grows from the exact used byte count, including a zero-capacity result
    /// when tracing made an untouched empty writable non-writable.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn seed_private_writable(
        &self,
        bit_offset: u64,
        bit_len: u64,
        tail: &[u8],
        tail_bits: u64,
        total_bits: u64,
    ) -> Self {
        let storage = self.seed_private_writable_growth(bit_offset, bit_len, tail_bits, total_bits);
        match storage.finish_writable_tail(bit_len, tail, tail_bits) {
            Ok(storage) => storage,
            Err(_) => panic!("a fresh private writable growth remains uniquely owned"),
        }
    }

    /// Seed a private writable result while leaving its suffix unpublished.
    pub(crate) fn seed_private_writable_growth(
        &self,
        bit_offset: u64,
        bit_len: u64,
        tail_bits: u64,
        total_bits: u64,
        #[cfg(not(feature = "term-heap-kernel-migration"))] share_current_lifecycle: bool,
    ) -> Self {
        debug_assert_eq!(bit_len.checked_add(tail_bits), Some(total_bits));
        let needed = total_bits.div_ceil(8) as usize;
        let grown_capacity = grown_writable_bytes(needed);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let shared_lifecycle = match self {
            Self::Retained(storage)
                if share_current_lifecycle
                    && matches!(&**storage, RetainedBinaryStorage::Writable(alloc)
                    if bit_offset == 0
                        && alloc.logical_bits() == bit_len) =>
            {
                let RetainedBinaryStorage::Writable(alloc) = &**storage else {
                    unreachable!()
                };
                alloc
                    .lifecycle
                    .current_retained_capacity(alloc.storage_id)
                    .map(|capacity| (Arc::clone(&alloc.lifecycle), alloc.storage_id, capacity))
            }
            _ => None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let capacity = shared_lifecycle
            .as_ref()
            .map_or(grown_capacity, |(_, _, retained)| {
                if *retained >= needed {
                    *retained
                } else {
                    grown_capacity
                }
            });
        #[cfg(feature = "term-heap-kernel-migration")]
        let capacity = grown_capacity;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut alloc = match &shared_lifecycle {
            Some((lifecycle, _, _)) => {
                WritableBinaryAlloc::empty_with_lifecycle(capacity, Arc::clone(lifecycle))
            }
            None => WritableBinaryAlloc::empty(capacity),
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut alloc = WritableBinaryAlloc::empty(capacity);
        let bytes = Arc::get_mut(&mut alloc.bytes).expect("a just-created allocation is unshared");
        copy_bits(bytes, 0, self.as_slice(), bit_offset, bit_len);
        alloc.mark_used(total_bits);
        let storage = Arc::new(RetainedBinaryStorage::Writable(alloc));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let RetainedBinaryStorage::Writable(alloc) = &*storage {
            let expected = shared_lifecycle.as_ref().map_or(0, |(_, id, _)| *id);
            assert!(
                alloc.lifecycle.publish_replacement(
                    expected,
                    alloc.storage_id,
                    capacity,
                    usize::try_from(total_bits.div_ceil(8))
                        .expect("the binary system limit fits a host byte extent"),
                )
            );
        }
        Self::Retained(storage)
    }

    /// Seed a fresh accumulator from `bit_len` bits of this storage at
    /// `bit_offset`, followed by `tail_bits` bits of `tail`.
    ///
    /// This is OTP's copying branch: allocate room to grow, copy the source in,
    /// then append. The returned bit count is the payload copied out of the
    /// source, which is what OTP charges reductions for.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn seed_writable(
        &self,
        bit_offset: u64,
        bit_len: u64,
        tail: &[u8],
        tail_bits: u64,
        total_bits: u64,
    ) -> Self {
        let storage = self.seed_writable_growth(bit_offset, bit_len, tail_bits, total_bits);
        match storage.finish_writable_tail(bit_len, tail, tail_bits) {
            Ok(storage) => storage,
            Err(_) => panic!("a fresh checked writable growth remains uniquely owned"),
        }
    }

    /// Seed a checked writable result while leaving its suffix unpublished.
    pub(crate) fn seed_writable_growth(
        &self,
        bit_offset: u64,
        bit_len: u64,
        tail_bits: u64,
        total_bits: u64,
        #[cfg(not(feature = "term-heap-kernel-migration"))] share_current_lifecycle: bool,
    ) -> Self {
        debug_assert_eq!(bit_len.checked_add(tail_bits), Some(total_bits));
        let needed = total_bits.div_ceil(8) as usize;
        let grown_capacity = grown_writable_bytes(needed).max(MIN_WRITABLE_BYTES);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let shared_lifecycle = match self {
            Self::Retained(storage)
                if share_current_lifecycle
                    && matches!(&**storage, RetainedBinaryStorage::Writable(alloc)
                    if bit_offset == 0
                        && alloc.logical_bits() == bit_len) =>
            {
                let RetainedBinaryStorage::Writable(alloc) = &**storage else {
                    unreachable!()
                };
                alloc
                    .lifecycle
                    .current_retained_capacity(alloc.storage_id)
                    .map(|capacity| (Arc::clone(&alloc.lifecycle), alloc.storage_id, capacity))
            }
            _ => None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let capacity = shared_lifecycle
            .as_ref()
            .map_or(grown_capacity, |(_, _, retained)| {
                if *retained >= needed {
                    *retained
                } else {
                    grown_capacity
                }
            });
        #[cfg(feature = "term-heap-kernel-migration")]
        let capacity = grown_capacity;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut alloc = match &shared_lifecycle {
            Some((lifecycle, _, _)) => {
                WritableBinaryAlloc::empty_with_lifecycle(capacity, Arc::clone(lifecycle))
            }
            None => WritableBinaryAlloc::empty(capacity),
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut alloc = WritableBinaryAlloc::empty(capacity);
        let bytes = Arc::get_mut(&mut alloc.bytes).expect("a just-created allocation is unshared");
        copy_bits(bytes, 0, self.as_slice(), bit_offset, bit_len);
        alloc.mark_used(total_bits);
        let storage = Arc::new(RetainedBinaryStorage::Writable(alloc));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let RetainedBinaryStorage::Writable(alloc) = &*storage {
            let expected = shared_lifecycle.as_ref().map_or(0, |(_, id, _)| *id);
            assert!(
                alloc.lifecycle.publish_replacement(
                    expected,
                    alloc.storage_id,
                    capacity,
                    usize::try_from(total_bits.div_ceil(8))
                        .expect("the binary system limit fits a host byte extent"),
                )
            );
        }
        Self::Retained(storage)
    }

    /// Root bytes selected from one exact native-resource allocation.
    #[inline]
    pub(crate) fn native_resource(lease: NativeResourceBinaryLease) -> Self {
        Self::Retained(Arc::new(RetainedBinaryStorage::NativeResource(lease)))
    }

    #[cfg(feature = "term-heap-kernel-migration")]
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
                RetainedBinaryStorage::Repacked { root, .. } => root.clone(),
            },
        }
    }

    /// Repack value bytes while retaining this storage's original root.
    #[inline]
    pub(crate) fn repacked(&self, bytes: Vec<u8>) -> Self {
        #[cfg(feature = "term-heap-kernel-migration")]
        let root = self.retained_root();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let root = match self {
            Self::Ordinary(root) => RetainedBinaryRoot::Ordinary(Arc::clone(root)),
            Self::Retained(storage) => match &**storage {
                RetainedBinaryStorage::NativeResource(lease) => {
                    RetainedBinaryRoot::NativeResource(lease.clone())
                }
                RetainedBinaryStorage::Writable(alloc) => RetainedBinaryRoot::LegacyWritable {
                    root: Arc::clone(&alloc.bytes),
                    lifecycle: Arc::clone(&alloc.lifecycle),
                },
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
            Self::Retained(storage) => storage
                .retained_byte_size(Arc::strong_count(storage), Arc::as_ptr(storage) as usize),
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
            Self::Retained(storage) => {
                storage.refc_info(Arc::strong_count(storage), Arc::as_ptr(storage) as usize)
            }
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod tests {
    use super::*;

    struct ImpossibleByteExtent;

    impl Iterator for ImpossibleByteExtent {
        type Item = u8;

        fn next(&mut self) -> Option<Self::Item> {
            None
        }

        fn size_hint(&self) -> (usize, Option<usize>) {
            (usize::MAX, Some(usize::MAX))
        }
    }

    impl ExactSizeIterator for ImpossibleByteExtent {
        fn len(&self) -> usize {
            usize::MAX
        }
    }

    fn writable_with_bits(capacity: usize, bit_len: u64) -> BinaryStorage {
        let bytes = vec![0xa5; bit_len.div_ceil(8) as usize];
        BinaryStorage::writable(capacity)
            .continue_writable(0, &bytes, bit_len, bit_len)
            .expect("a fresh writable allocation has exact spare capacity")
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
        let repacked = writable.repacked(vec![0x5a; 65]);
        assert_eq!(
            writable.retained_byte_size(),
            64,
            "the repacked root edge pins the still-live writable source"
        );
        let lease = BinaryOwnerLease::try_from_storage(repacked).ok().unwrap();
        assert_eq!(lease.accessible_bytes(), &[0x5a; 65]);
        assert_eq!(lease.accessible_bit_len(), Some(520));
        assert_eq!(lease.retained_byte_charge(), 64);
        assert_eq!(lease.storage().refc_info().id, root_id);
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
            let failure = BinaryOwnerLease::try_from_storage(writable.repacked(Vec::new()))
                .err()
                .expect("a derived empty Repacked value stays inline");
            assert_eq!(
                failure.rejection,
                BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
            );
            assert_eq!(failure.storage.refc_info().id, root_id);
            assert_eq!(failure.storage.refc_info().size, expected_charge);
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
        let failure = BinaryOwnerLease::try_from_storage(
            BinaryStorage::ordinary(root).repacked(vec![0x7d; 64]),
        )
        .err()
        .expect("a derived Repacked value at the threshold stays inline");
        assert_eq!(
            failure.rejection,
            BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
        );
        assert_eq!(failure.storage.refc_info().id, root_id);
        assert_eq!(failure.storage.as_slice(), &[0x7d; 64]);
    }

    #[test]
    fn prepared_owner_allocation_fails_before_any_shared_owner_exists() {
        assert!(BinaryOwnerLease::try_from_prepared_iter(ImpossibleByteExtent).is_err());

        let owner = BinaryOwnerLease::try_from_prepared_bytes(vec![0x39; 65]).unwrap();
        let identity = owner.root_identity();
        let relocated = owner.clone_exact();
        assert_eq!(owner.accessible_bytes(), &[0x39; 65]);
        assert_eq!(owner.retained_byte_charge(), 65);
        assert_eq!(relocated.root_identity(), identity);
        assert_eq!(relocated.accessible_bytes(), owner.accessible_bytes());
    }
}

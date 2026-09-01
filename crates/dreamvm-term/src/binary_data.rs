//! Private storage for whole-byte BEAM binaries.
//!
//! Value-facing APIs project a byte slice. The backing window stays private so
//! offsets cannot leak into codecs, comparison, hashing, or native APIs. A
//! large whole-byte value repacked from an unaligned bit offset also retains
//! its original root: OTP exposes that ownership through
//! `binary:referenced_byte_size/1` even though consumers need aligned bytes.

use std::sync::Arc;

use crate::NativeResourceBinaryLease;
use crate::binary_storage::{BinaryRefcInfo, BinaryStorage};

/// OTP's largest on-heap binary, in bytes (`ERL_ONHEAP_BINARY_LIMIT`).
pub(crate) const ON_HEAP_BINARY_LIMIT: usize = 64;

type BinaryMatchParts = (BinaryStorage, usize, usize);

#[cfg(not(feature = "term-heap-kernel-migration"))]
const LEGACY_WRITER_OFFSET_FLAG: usize = 1 << (usize::BITS - 1);

/// One whole-byte binary value over immutable shared storage.
#[derive(Clone)]
pub(crate) struct BinaryData {
    backing: BinaryStorage,
    byte_offset: usize,
    byte_len: usize,
}

impl BinaryData {
    #[inline]
    pub(crate) fn from_vec(bytes: Vec<u8>) -> Self {
        let backing: Arc<[u8]> = bytes.into();
        let byte_len = backing.len();
        Self {
            backing: BinaryStorage::ordinary(backing),
            byte_offset: 0,
            byte_len,
        }
    }

    /// Build a whole binary over one exact native-resource binary lease.
    ///
    /// Unlike a derived small subrange, the initial value always retains its
    /// allocation, including at zero length.
    #[inline]
    pub(crate) fn from_native_resource(lease: NativeResourceBinaryLease) -> Self {
        let backing = BinaryStorage::native_resource(lease);
        let byte_len = backing.len();
        Self {
            backing,
            byte_offset: 0,
            byte_len,
        }
    }

    /// Build the whole-byte value a binary accumulator currently holds.
    ///
    /// The window deliberately skips the small-value copy the extraction
    /// constructors apply: OTP's writable binary is a refc binary at every
    /// size, so even a five-byte accumulator reports its whole allocation
    /// through `binary:referenced_byte_size/1`.
    #[inline]
    pub(crate) fn from_writable(backing: BinaryStorage, byte_len: usize) -> Self {
        debug_assert!(backing.is_writable());
        debug_assert!(byte_len <= backing.len());
        Self {
            backing,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            byte_offset: LEGACY_WRITER_OFFSET_FLAG,
            #[cfg(feature = "term-heap-kernel-migration")]
            byte_offset: 0,
            byte_len,
        }
    }

    /// Build canonical aligned bytes while retaining an unaligned source root.
    ///
    /// The caller applies this only above [`ON_HEAP_BINARY_LIMIT`]. Smaller
    /// extracted values must use [`Self::from_vec`] so the original root can be
    /// released, matching `erts_build_sub_bitstring`.
    #[inline]
    pub(crate) fn from_repacked(bytes: Vec<u8>, retained_root: BinaryStorage) -> Self {
        debug_assert!(bytes.len() > ON_HEAP_BINARY_LIMIT);
        let byte_len = bytes.len();
        Self {
            backing: retained_root.repacked(bytes),
            byte_offset: 0,
            byte_len,
        }
    }

    /// Build the byte-aligned value at `offset..offset + len`.
    ///
    /// OTP's `erts_build_sub_bitstring` copies values of at most 64 bytes into
    /// an on-heap binary. Larger values retain the original refcounted binary.
    /// Mirroring that threshold is observable through
    /// `binary:referenced_byte_size/1` and prevents tiny slices from retaining
    /// arbitrarily large parents.
    #[inline]
    pub(crate) fn subrange(&self, offset: usize, len: usize) -> Option<Self> {
        let end = offset.checked_add(len)?;
        if end > self.byte_len {
            return None;
        }

        if len <= ON_HEAP_BINARY_LIMIT {
            return Some(Self::from_vec(self.as_slice()[offset..end].to_vec()));
        }

        Some(Self {
            backing: self.backing.clone(),
            byte_offset: self
                .value_byte_offset()
                .checked_add(offset)
                .expect("validated binary subrange offset must not overflow"),
            byte_len: len,
        })
    }

    /// Build an aligned byte range while preserving an earlier unaligned root.
    ///
    /// A small result always copies and releases the retained root. A larger
    /// result keeps it, so nested subranges continue to report and retain the
    /// same original allocation.
    #[inline]
    pub(crate) fn from_storage_range(
        backing: BinaryStorage,
        byte_offset: usize,
        byte_len: usize,
    ) -> Self {
        let range_end = byte_offset
            .checked_add(byte_len)
            .expect("validated binary byte range must not overflow");
        assert!(
            range_end <= backing.len(),
            "validated binary byte range must fit its backing"
        );
        if byte_offset == 0 && byte_len == backing.len() {
            return Self {
                backing,
                byte_offset: 0,
                byte_len,
            };
        }
        if byte_len <= ON_HEAP_BINARY_LIMIT {
            return Self::from_vec(backing.as_slice()[byte_offset..range_end].to_vec());
        }
        Self {
            backing,
            byte_offset,
            byte_len,
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        let byte_offset = self.value_byte_offset();
        let range_end = byte_offset
            .checked_add(self.byte_len)
            .expect("binary window invariant must not overflow");
        &self.backing.as_slice()[byte_offset..range_end]
    }

    #[inline]
    pub(crate) fn referenced_byte_size(&self) -> usize {
        self.backing.retained_byte_size()
    }

    /// Descriptor when this value retains a refcounted root rather than being
    /// modelled as an OTP on-heap binary.
    #[inline]
    pub(crate) fn refc_info(&self) -> Option<BinaryRefcInfo> {
        if self.byte_len <= ON_HEAP_BINARY_LIMIT && !self.backing.is_retained() {
            return None;
        }
        Some(self.backing.refc_info())
    }

    #[inline]
    pub(crate) fn match_parts(&self) -> BinaryMatchParts {
        (
            self.backing.clone(),
            self.value_byte_offset(),
            self.byte_len,
        )
    }

    /// Whether this value is the cloneable wrapper for one raw current writer.
    ///
    /// Derived sub-binaries deliberately clear this qualification even for a
    /// full-range window. OTP represents them as volatile `ErlSubBits`: they
    /// retain the BinRef cohort for reads and diagnostics but never inherit
    /// append authority from the source `ProcBin`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub(crate) fn is_legacy_writer_qualified(&self) -> bool {
        self.byte_offset & LEGACY_WRITER_OFFSET_FLAG != 0
    }

    #[inline]
    fn value_byte_offset(&self) -> usize {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.byte_offset & !LEGACY_WRITER_OFFSET_FLAG
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.byte_offset
        }
    }

    #[inline]
    pub(crate) fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        self.backing.native_resource_lease()
    }
}

impl std::fmt::Debug for BinaryData {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(formatter)
    }
}

//! Private immutable storage shared by binaries, bitstrings, and match contexts.
//!
//! Ordinary binaries stay on the direct `Arc<[u8]>` path. A second, cold path
//! carries canonical value bytes together with an independently retained root.
//! The latter covers unaligned repacks. A closed third path retains an exact
//! native-resource binary lease without accepting arbitrary external owners.

use std::sync::Arc;

use bytes::Bytes;

use crate::NativeResourceBinaryLease;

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
/// refcount increment and allocates no metadata. `Retained` is the cold path
/// for a closed native binary lease or an unaligned repack that must preserve
/// an earlier ordinary or native root. Keeping two outer variants preserves
/// the common 16-byte layout.
#[derive(Clone)]
pub(crate) enum BinaryStorage {
    Ordinary(Arc<[u8]>),
    Retained(Arc<RetainedBinaryStorage>),
}

impl BinaryStorage {
    #[inline]
    pub(crate) fn ordinary(bytes: Arc<[u8]>) -> Self {
        Self::Ordinary(bytes)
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
            Self::Retained(storage) => storage.retained_byte_size(),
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

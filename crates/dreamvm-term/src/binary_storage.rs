//! Private immutable storage shared by binaries, bitstrings, and match contexts.
//!
//! Ordinary binaries stay on the direct `Arc<[u8]>` path. A second, cold path
//! carries canonical value bytes together with an independently retained root.
//! The latter covers both unaligned repacks and compatibility owners whose
//! allocation is not itself an `Arc<[u8]>`.

use std::any::Any;
use std::sync::Arc;

use bytes::Bytes;

trait ErasedExternalBinaryOwner: Any + Send + Sync {
    fn as_bytes(&self) -> &[u8];
    fn as_any(&self) -> &dyn Any;
}

impl<T> ErasedExternalBinaryOwner for T
where
    T: AsRef<[u8]> + Any + Send + Sync + 'static,
{
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        self.as_ref()
    }

    #[inline]
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct BytesOwner(Arc<dyn ErasedExternalBinaryOwner>);

impl AsRef<[u8]> for BytesOwner {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

#[derive(Clone)]
enum RetainedBinaryRoot {
    Ordinary(Arc<[u8]>),
    External {
        owner: Arc<dyn ErasedExternalBinaryOwner>,
        retained_byte_size: usize,
    },
}

impl RetainedBinaryRoot {
    #[inline]
    fn external_owner<T: Any>(&self) -> Option<&T> {
        match self {
            Self::Ordinary(_) => None,
            Self::External { owner, .. } => owner.as_any().downcast_ref(),
        }
    }

    #[inline]
    fn retained_byte_size(&self) -> usize {
        match self {
            Self::Ordinary(root) => root.len(),
            Self::External {
                retained_byte_size, ..
            } => *retained_byte_size,
        }
    }
}

pub(crate) struct RetainedBinaryStorage {
    /// Canonical bytes read by value operations.
    bytes: Bytes,
    /// Allocation whose lifetime and identity survive large derived views.
    root: RetainedBinaryRoot,
}

/// Immutable value bytes plus the root retained by large derived views.
///
/// `Ordinary` is the common path: cloning it performs exactly one `Arc`
/// refcount increment and allocates no metadata. `Retained` is reserved for
/// unaligned repacks and compatibility-owned storage.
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

    /// Root bytes in an owner whose allocation is independent of `Arc<[u8]>`.
    ///
    /// `Bytes::from_owner` calls `AsRef` once after taking ownership, then
    /// retains the owner until every `Bytes` clone disappears. The second Arc
    /// stored as `root` makes the opaque owner available for checked
    /// compatibility decoding without exposing it to ordinary value APIs.
    #[inline]
    pub(crate) fn external<T>(owner: Arc<T>, retained_byte_size: usize) -> Self
    where
        T: AsRef<[u8]> + Any + Send + Sync + 'static,
    {
        let owner: Arc<dyn ErasedExternalBinaryOwner> = owner;
        let bytes = Bytes::from_owner(BytesOwner(Arc::clone(&owner)));
        Self::Retained(Arc::new(RetainedBinaryStorage {
            bytes,
            root: RetainedBinaryRoot::External {
                owner,
                retained_byte_size,
            },
        }))
    }

    /// Repack value bytes while retaining this storage's original root.
    #[inline]
    pub(crate) fn repacked(&self, bytes: Vec<u8>) -> Self {
        let root = match self {
            Self::Ordinary(root) => RetainedBinaryRoot::Ordinary(Arc::clone(root)),
            Self::Retained(storage) => storage.root.clone(),
        };
        Self::Retained(Arc::new(RetainedBinaryStorage {
            bytes: Bytes::from(bytes),
            root,
        }))
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Ordinary(bytes) => bytes,
            Self::Retained(storage) => &storage.bytes,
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
            Self::Retained(storage) => storage.root.retained_byte_size(),
        }
    }

    #[inline]
    pub(crate) fn external_owner<T: Any>(&self) -> Option<&T> {
        match self {
            Self::Ordinary(_) => None,
            Self::Retained(storage) => storage.root.external_owner(),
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

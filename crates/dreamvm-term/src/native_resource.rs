//! Closed term-layer leases for Rustler-compatible native allocations.
//!
//! `dreamvm-resources` owns the concrete allocation and its finalizer policy,
//! but binary and bitstring storage lives below that crate. The types here are
//! the narrow layer boundary: one erased allocation manifest retains the exact
//! allocation, while one binary lease binds a selected immutable byte window
//! to that manifest. Neither type accepts a generic byte owner or exposes
//! callback dispatch.

use std::any::{Any, TypeId};
use std::sync::{Arc, Weak};

use yoke::Yoke;

use crate::Ref;

/// Exact erased identity retained by one linked native-resource allocation.
///
/// This trait is public only so `dreamvm-resources` can implement it without
/// reversing the layer graph. Its sole production implementation is the
/// concrete native allocation in that crate. The source-structure guard there
/// rejects additional production implementations and construction paths.
///
/// The manifest deliberately has no byte-provider, callback, finalizer,
/// registry, or release methods. Arbitrary Rust payload recovery remains the
/// one intrinsic `Any` boundary and is checked against [`TypeId`] before the
/// owning resources crate uses [`Self::as_any`] to recover its concrete
/// allocation record.
#[doc(hidden)]
pub trait NativeResourceAllocationManifest: Any + Send + Sync {
    /// Canonical BEAM reference retained by every handle to this allocation.
    fn reference(&self) -> &Ref;

    /// Original OTP resource allocation size in bytes.
    fn orig_size_bytes(&self) -> usize;

    /// Concrete Rust payload type retained by this allocation.
    fn value_type_id(&self) -> TypeId;

    /// Checked recovery seam for the owning resources crate.
    fn as_any(&self) -> &dyn Any;
}

/// Strong ownership of one exact native-resource allocation.
///
/// This named lease is the complete lower-layer allocation authority. It does
/// not reconstruct ownership from an address or consult a registry.
#[doc(hidden)]
#[derive(Clone)]
pub struct NativeResourceAllocationLease {
    manifest: Arc<dyn NativeResourceAllocationManifest>,
}

impl NativeResourceAllocationLease {
    /// Erase the sole concrete native-resource allocation implementation.
    ///
    /// This constructor is public only for `dreamvm-resources`. A structural
    /// source guard in that crate enforces the cross-crate friendship Rust's
    /// visibility system cannot express.
    #[doc(hidden)]
    pub fn from_manifest<T>(manifest: Arc<T>) -> Self
    where
        T: NativeResourceAllocationManifest,
    {
        Self { manifest }
    }

    /// Canonical BEAM reference retained by this allocation.
    pub fn reference(&self) -> &Ref {
        self.manifest.reference()
    }

    /// Original OTP resource allocation size in bytes.
    pub fn orig_size_bytes(&self) -> usize {
        self.manifest.orig_size_bytes()
    }

    /// Concrete Rust payload type retained by this allocation.
    pub fn value_type_id(&self) -> TypeId {
        self.manifest.value_type_id()
    }

    /// Recover the sole concrete manifest after checking its Rust type.
    ///
    /// This is the resources-only recovery seam. It never fabricates a cast.
    #[doc(hidden)]
    pub fn recover_manifest<T: Any>(&self) -> Option<&T> {
        self.manifest.as_any().downcast_ref()
    }

    /// Whether two leases retain the same allocation.
    pub fn same_allocation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.manifest, &other.manifest)
    }

    /// Opaque allocation identity for diagnostics and owner-local maps.
    pub fn allocation_id(&self) -> usize {
        Arc::as_ptr(&self.manifest) as *const () as usize
    }

    /// Current strong-owner count for diagnostics.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.manifest)
    }

    /// Downgrade without reconstructing allocation ownership from an address.
    pub fn downgrade(&self) -> WeakNativeResourceAllocationLease {
        WeakNativeResourceAllocationLease {
            manifest: Arc::downgrade(&self.manifest),
        }
    }

    fn clone_manifest(&self) -> Arc<dyn NativeResourceAllocationManifest> {
        Arc::clone(&self.manifest)
    }
}

impl std::fmt::Debug for NativeResourceAllocationLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceAllocationLease")
            .field("reference", self.reference())
            .field("value_type_id", &self.value_type_id())
            .field("allocation_id", &self.allocation_id())
            .finish_non_exhaustive()
    }
}

/// Weak observation of one exact native-resource allocation.
#[doc(hidden)]
#[derive(Clone)]
pub struct WeakNativeResourceAllocationLease {
    manifest: Weak<dyn NativeResourceAllocationManifest>,
}

impl WeakNativeResourceAllocationLease {
    /// Reacquire the allocation only while another exact lease keeps it live.
    pub fn upgrade(&self) -> Option<NativeResourceAllocationLease> {
        Some(NativeResourceAllocationLease {
            manifest: self.manifest.upgrade()?,
        })
    }

    /// Whether two weak leases observe the same allocation.
    pub fn same_allocation(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.manifest, &other.manifest)
    }
}

struct NativeResourceBinaryLeaseInner {
    selected: Yoke<&'static [u8], Arc<dyn NativeResourceAllocationManifest>>,
}

/// One BinRef-equivalent byte window rooted in a native-resource allocation.
///
/// The Arc identity of this lease, not the allocation or payload address, is
/// the owner-local BinRef identity. Two selectors over one allocation therefore
/// mint distinct leases, while derived windows clone one lease.
#[doc(hidden)]
#[derive(Clone)]
pub struct NativeResourceBinaryLease {
    inner: Arc<NativeResourceBinaryLeaseInner>,
}

impl NativeResourceBinaryLease {
    /// Bind one checked byte selector to an exact allocation.
    ///
    /// The selector is consumed during construction and is never retained as a
    /// callback. `dreamvm-resources` catches selector panics before exposing a
    /// term.
    #[doc(hidden)]
    pub fn from_selector<F>(allocation: NativeResourceAllocationLease, selector: F) -> Self
    where
        F: for<'a> FnOnce(&'a dyn NativeResourceAllocationManifest) -> &'a [u8],
    {
        let selected: Yoke<&'static [u8], Arc<dyn NativeResourceAllocationManifest>> =
            Yoke::attach_to_cart(allocation.clone_manifest(), move |manifest| {
                selector(manifest)
            });
        Self {
            inner: Arc::new(NativeResourceBinaryLeaseInner { selected }),
        }
    }

    /// Selected immutable value bytes.
    pub fn as_slice(&self) -> &[u8] {
        self.inner.selected.get()
    }

    /// Selected byte length used for physical storage accounting.
    pub fn retained_byte_size(&self) -> usize {
        self.as_slice().len()
    }

    /// Exact allocation kept alive by this binary lease.
    pub fn allocation(&self) -> NativeResourceAllocationLease {
        NativeResourceAllocationLease {
            manifest: Arc::clone(self.inner.selected.backing_cart()),
        }
    }

    /// Recover the sole concrete allocation manifest after a checked type
    /// match, with the borrow anchored in this binary lease.
    #[doc(hidden)]
    pub fn recover_manifest<T: Any>(&self) -> Option<&T> {
        self.inner.selected.backing_cart().as_any().downcast_ref()
    }

    /// Whether two handles retain the same owner-local binary lease.
    pub fn same_binary_lease(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Opaque owner-local binary lease identity.
    pub fn binary_lease_id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// Current strong-owner count for diagnostics.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Number of strong edges retaining the underlying allocation manifest.
    ///
    /// Derived windows may clone this binary lease, but all such clones must
    /// retain the allocation through the one edge stored in the shared lease
    /// inner.
    #[cfg(test)]
    pub(crate) fn allocation_strong_count(&self) -> usize {
        Arc::strong_count(self.inner.selected.backing_cart())
    }
}

impl std::fmt::Debug for NativeResourceBinaryLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeResourceBinaryLease")
            .field("bytes", &self.as_slice())
            .field("retained_byte_size", &self.retained_byte_size())
            .field("allocation", &self.allocation())
            .finish_non_exhaustive()
    }
}

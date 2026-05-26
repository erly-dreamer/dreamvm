//! `ResourceRef` -- the type-erased resource handle stored in `Term`.

use std::sync::Arc;

use crate::erased::ErasedResource;
use crate::error::ResourceError;

// ---------------------------------------------------------------------------
// ResourceRef
// ---------------------------------------------------------------------------

/// A type-erased, reference-counted resource handle.
///
/// `ResourceRef` is the handle stored in `dreamvm-gc`'s `Repr::Resource`
/// variant (added to `dreamvm-term` at v0.2). It erases the type `T` so that
/// `dreamvm-gc` can interact with resources without depending on the concrete
/// resource type or on `dreamvm-resources` knowing about `Term`.
///
/// ## GC interaction
///
/// When the GC collects a `Term::Resource(ref)`:
///
/// 1. It calls `ref.force_close()` (idempotent if already closed).
/// 2. It drops the `ResourceRef`, decrementing the `Arc` strong count.
/// 3. When the count reaches zero, the `ResourceInner<T>`'s `Drop` runs,
///    releasing whatever the `Arc` allocator holds.
///
/// ## Typed access
///
/// BIFs that need the typed `T` hold a `Resource<T>` directly (returned at
/// BIF call time). `ResourceRef` is for term-level storage only; typed
/// downcast from `ResourceRef` is deferred to v0.3+ when per-resource-type
/// BIFs (socket, file, etc.) land with their consumer crates.
///
/// ## Thread safety
///
/// `ResourceRef` is `Send + Sync` because `ErasedResource: Send + Sync`.
/// It can be cloned and sent across process boundaries.
#[derive(Clone)]
pub struct ResourceRef {
    /// The type-erased `Arc` pointing to the shared `ResourceInner<T>`.
    inner: Arc<dyn ErasedResource>,
    /// Rust type name of `T`, stored for diagnostics and error messages.
    ///
    /// Used by `ResourceError::TypeMismatch` when a future typed-downcast
    /// call (v0.3+) encounters a mismatch.
    type_name: &'static str,
}

impl ResourceRef {
    /// Construct a `ResourceRef` from an erased `Arc`.
    ///
    /// Not public. Called by `Resource<T>::as_resource_ref`.
    pub(crate) fn from_erased(inner: Arc<dyn ErasedResource>, type_name: &'static str) -> Self {
        Self { inner, type_name }
    }

    /// Returns `true` if the resource has been closed.
    ///
    /// A resource is closed when `Resource::close` (or `ResourceRef::close`)
    /// has been called on any clone that shares this allocation.
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Explicitly close the resource, dropping the wrapped value immediately.
    ///
    /// Idempotent: if the resource is already closed, this is a no-op.
    ///
    /// Called by the GC when collecting a `Term::Resource` that was not
    /// explicitly closed by the Erlang program, and by the `vm:resource_close`
    /// BIF (landing in `dreamvm-bif-erlang` at chunk B3).
    pub fn close(&self) {
        self.inner.force_close();
    }

    /// Return the number of strong (`Arc`) references to the underlying
    /// resource allocation, counting all `Resource<T>` and `ResourceRef`
    /// clones.
    ///
    /// Useful for debugging and tracing; not intended for synchronization.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Return the Rust type name of the wrapped `T`.
    ///
    /// Stored at construction time. Used for `ResourceError::TypeMismatch`
    /// messages when a typed downcast (v0.3+) fails.
    pub fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// Produce a `ResourceError::TypeMismatch` for the given expected type.
    ///
    /// Convenience method for BIF implementations that attempt a typed access
    /// and find the stored type does not match.
    pub fn type_mismatch_error(&self, expected: &'static str) -> ResourceError {
        ResourceError::TypeMismatch {
            expected,
            actual: self.type_name,
        }
    }
}

impl std::fmt::Debug for ResourceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceRef")
            .field("type", &self.type_name)
            .field("closed", &self.is_closed())
            .field("strong_count", &self.strong_count())
            .finish()
    }
}

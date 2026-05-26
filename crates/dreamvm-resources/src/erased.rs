//! `ErasedResource` -- the type-erased trait backing `ResourceRef`.
//!
//! This is a private implementation detail. `ResourceRef` holds an
//! `Arc<dyn ErasedResource>` so that `dreamvm-gc` can interact with resources
//! without knowing the concrete type `T`.
//!
//! The GC interacts through `ResourceRef`'s public interface (`is_closed`,
//! `force_close`); this trait is not part of the public API.

/// Internal, type-erased view of a resource.
///
/// Implemented by `ResourceInner<T>` for all `T: ResourceState`. Not part of
/// the public API; callers go through `Resource<T>` and `ResourceRef`.
pub(crate) trait ErasedResource: Send + Sync {
    /// Returns `true` if the resource has been closed (the inner value was
    /// taken out and dropped).
    fn is_closed(&self) -> bool;

    /// Close the resource, dropping the inner value immediately.
    ///
    /// Idempotent: calling on an already-closed resource is a no-op.
    fn force_close(&self);
}

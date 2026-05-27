//! `Resource<T>` -- the typed, reference-counted resource wrapper.

use std::sync::{Arc, Mutex};

use crate::erased::ErasedResource;
use crate::error::ResourceError;
// ResourceRef re-exported from dreamvm-term; used in as_resource_ref() below.
use crate::resource_ref::ResourceRef;

// ---------------------------------------------------------------------------
// ResourceState -- marker trait
// ---------------------------------------------------------------------------

/// Marker trait for types that may be wrapped in a `Resource<T>`.
///
/// The bounds express the minimal safety requirements:
///
/// - `Send`: resource handles move between threads when messages are passed
///   across process boundaries or when a process migrates between scheduler
///   pools.
/// - `Sync`: `ResourceRef` is `Clone` and may be held by multiple processes
///   simultaneously (shared via message-passing or term copying), so the
///   inner value must tolerate concurrent shared references.
/// - `'static`: resource handles may outlive the call frame that created
///   them; the wrapped type must not borrow from the stack.
///
/// This is a marker trait at v0.2. It may gain associated types or methods
/// in later milestones (e.g. a `close_hint` associated constant that
/// controls whether the `#[resource]` macro generates an explicit-close BIF
/// at v0.4+).
pub trait ResourceState: Send + Sync + 'static {}

// Blanket implementation: any `Send + Sync + 'static` type is a valid
// `ResourceState`. Concrete resource implementations do not need to derive
// anything; they are in-scope the moment they satisfy the bounds.
impl<T: Send + Sync + 'static> ResourceState for T {}

// ---------------------------------------------------------------------------
// ResourceInner<T> -- the shared allocation
// ---------------------------------------------------------------------------

/// The heap allocation shared by all `Resource<T>` and `ResourceRef` clones
/// that refer to the same resource instance.
///
/// Not public. Accessed only through `Resource<T>` and `ResourceRef`.
pub(crate) struct ResourceInner<T: ResourceState> {
    /// `Some(T)` while the resource is live; `None` after close.
    value: Mutex<Option<T>>,
    /// Rust type name of `T`, stored for `ResourceError::TypeMismatch` messages.
    type_name: &'static str,
}

impl<T: ResourceState> ResourceInner<T> {
    fn new(value: T) -> Self {
        Self {
            value: Mutex::new(Some(value)),
            type_name: std::any::type_name::<T>(),
        }
    }
}

impl<T: ResourceState> ErasedResource for ResourceInner<T> {
    fn is_closed(&self) -> bool {
        // Mutex::lock can only fail if the lock is poisoned; treat poisoning
        // as closed (the value was lost when the thread holding the lock
        // panicked). This is conservative but correct: the value may no longer
        // be in a valid state.
        self.value
            .lock()
            .map(|guard| guard.is_none())
            .unwrap_or(true)
    }

    fn force_close(&self) {
        // Take the value out, dropping it immediately. If the lock is poisoned,
        // the value is already gone (the panicking thread dropped it). Either
        // way, idempotent with respect to the "already closed" observable state.
        if let Ok(mut guard) = self.value.lock() {
            let _ = guard.take(); // T::drop runs here if Some
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        // Returns the `ResourceInner<T>` itself as `&dyn Any`.
        // BIF callers that stored state via `Resource<T>` downcast to
        // `ResourceInner<T>` and then use `with_value` to get `&T`.
        // Alternatively, custom `ErasedResource` implementors (like the
        // streaming hash BIF's `HashStateResource`) return `self` directly.
        self
    }
}

// ---------------------------------------------------------------------------
// Resource<T> -- the typed handle
// ---------------------------------------------------------------------------

/// A reference-counted, typed resource handle.
///
/// `Resource<T>` wraps an arbitrary Rust value `T: ResourceState` in a
/// reference-counted handle that can be:
///
/// - **Cloned**: multiple `Resource<T>` clones share the same underlying
///   allocation; all clones observe the same closed / open state.
/// - **Type-erased**: `Resource::as_ref` produces a `ResourceRef` (the
///   `dreamvm-gc`-facing handle) without exposing `T` to the GC.
/// - **Explicitly closed**: `Resource::close` drops the wrapped value
///   immediately, before GC collects the last `Term` reference. After
///   close, all clones observe `ResourceError::AlreadyClosed`.
///
/// The inner value lives on the system heap (Option B from the gc-strategy
/// design doc) and is not traced by the VM's process-heap GC. Its `Drop`
/// runs when the last `Arc` reference is dropped -- either at explicit-close
/// time or when the last `ResourceRef` is collected by the GC.
pub struct Resource<T: ResourceState> {
    inner: Arc<ResourceInner<T>>,
}

// Manual Clone: cloning a `Resource<T>` increments the `Arc` strong count.
// Rust's `#[derive(Clone)]` would add an unnecessary `T: Clone` bound because
// it derives `Clone` structurally; `Arc<T>` is cloneable regardless of whether
// `T` is cloneable, so we implement it manually.
impl<T: ResourceState> Clone for Resource<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: ResourceState> Resource<T> {
    /// Wrap `value` in a new resource handle.
    ///
    /// The returned `Resource<T>` is the sole owner of `value`. The
    /// `strong_count` is 1.
    pub fn new(value: T) -> Self {
        Self {
            inner: Arc::new(ResourceInner::new(value)),
        }
    }

    /// Return the number of strong (`Arc`) references to this resource,
    /// counting all `Resource<T>` and `ResourceRef` clones.
    ///
    /// Counts `ResourceRef` clones as well as `Resource<T>` clones; they share
    /// the same `Arc`. Callers debugging "why isn't my resource being collected"
    /// should check whether any `ResourceRef` handles are still live.
    ///
    /// Useful for debugging and tracing; not intended for synchronization.
    /// The count is a snapshot and may change immediately after this call.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Returns `true` if the resource has been closed.
    ///
    /// A resource is closed when `Resource::close` (or `ResourceRef::close`)
    /// has been called on any clone. After close, `with_value` returns
    /// `Err(ResourceError::AlreadyClosed)`.
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Explicitly close the resource, dropping the wrapped value immediately.
    ///
    /// This is the preferred way to release scarce resources (file descriptors,
    /// sockets, DB connections) without waiting for GC. After `close`:
    ///
    /// - All surviving `Resource<T>` and `ResourceRef` clones observe
    ///   `is_closed() == true`.
    /// - `with_value` on any clone returns `Err(ResourceError::AlreadyClosed)`.
    ///
    /// Idempotent: if the resource was already closed (by a prior call on
    /// another clone), `close` is a no-op; the second call does not re-run
    /// `T::drop`.
    ///
    /// Corresponds to OTP's `enif_release_resource`.
    pub fn close(self) {
        // Take the value out, running T::drop immediately if it was Some.
        // `self` drops at end of scope, decrementing the Arc refcount.
        self.inner.force_close();
    }

    /// Borrow the wrapped value, applying `f` to it.
    ///
    /// Returns `Err(ResourceError::AlreadyClosed)` if the resource has been
    /// closed.
    ///
    /// The closure receives a shared reference (`&T`) guarded by the internal
    /// `Mutex`. The lock is held only for the duration of `f`; do not call
    /// blocking operations or acquire other locks inside `f` (risk of deadlock
    /// if another holder of `Resource<T>` does the same).
    ///
    /// # Errors
    ///
    /// - `ResourceError::AlreadyClosed`: the resource was closed before or
    ///   during this call.
    pub fn with_value<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&T) -> R,
    {
        let guard = self
            .inner
            .value
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(value) => Ok(f(value)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }

    /// Borrow the wrapped value mutably, applying `f` to it.
    ///
    /// Same contract as `with_value` but provides a `&mut T` borrow.
    /// Required by consumers that need to mutate the wrapped value (for
    /// example, `dreamvm-rust-process::RustProcessHost::drive` calls
    /// `RustProcess::handle_message(&mut self, ...)` through this method).
    ///
    /// The lock is held only for the duration of `f`; the same re-entrance
    /// and blocking-I/O warnings from `with_value` apply.
    ///
    /// # Errors
    ///
    /// - `ResourceError::AlreadyClosed`: the resource was closed before or
    ///   during this call.
    pub fn with_value_mut<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&mut T) -> R,
    {
        let mut guard = self
            .inner
            .value
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_mut() {
            Some(value) => Ok(f(value)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }

    /// Produce a type-erased `ResourceRef` pointing to the same allocation.
    ///
    /// `ResourceRef` is the handle stored in `Term::Resource` (added to
    /// `dreamvm-term`'s `Repr` by `dreamvm-gc` at v0.2). It allows the GC to
    /// call `is_closed` and `force_close` without knowing `T`.
    ///
    /// This call increments the `Arc` strong count; `strong_count()` will
    /// reflect the new clone.
    pub fn as_resource_ref(&self) -> ResourceRef {
        // Coerce Arc<ResourceInner<T>> to Arc<dyn ErasedResource>.
        // Clone first so the returned ResourceRef holds its own strong reference.
        let cloned: Arc<ResourceInner<T>> = Arc::clone(&self.inner);
        let erased: Arc<dyn ErasedResource> = cloned;
        ResourceRef::from_erased(erased, std::any::type_name::<T>())
    }

    /// Return the Rust type name of the wrapped `T`.
    ///
    /// Useful for `ResourceError::TypeMismatch` messages and tracing.
    pub fn type_name(&self) -> &'static str {
        self.inner.type_name
    }
}

impl<T: ResourceState> std::fmt::Debug for Resource<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resource")
            .field("type", &self.inner.type_name)
            .field("closed", &self.is_closed())
            .field("strong_count", &self.strong_count())
            .finish()
    }
}

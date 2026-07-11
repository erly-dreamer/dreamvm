//! `Resource<T>` -- the typed, reference-counted resource wrapper.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::erased::ErasedResource;
use crate::error::ResourceError;
use crate::nif_resource::{NifResource, OnOwnerDown};
use crate::resource_registry::OwnerDownHook;
// ResourceRef re-exported from dreamvm-term; used in as_resource_ref() below.
use crate::resource_ref::ResourceRef;
use dreamvm_term::Pid;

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
    /// Live-instance counter for `dreamvm:resource_info` (NIF-3), or `None` for a
    /// plain (non-NIF) resource created via [`Resource::new`]. When `Some`, it
    /// was incremented at construction and is decremented exactly once when this
    /// allocation is dropped -- so it tracks *live allocations*, not open-ness
    /// (a force-closed but still-referenced resource still counts until its last
    /// `Arc` is gone, matching OTP's "collected when the last handle drops").
    count: Option<&'static AtomicUsize>,
}

impl<T: ResourceState> ResourceInner<T> {
    fn new(value: T) -> Self {
        Self {
            value: Mutex::new(Some(value)),
            type_name: std::any::type_name::<T>(),
            count: None,
        }
    }

    /// Construct a counted inner: bump `count` now, store it for the matching
    /// decrement in `Drop`. Used by the NIF constructors (`new_nif`/`new_owned`).
    fn new_counted(value: T, count: &'static AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self {
            value: Mutex::new(Some(value)),
            type_name: std::any::type_name::<T>(),
            count: Some(count),
        }
    }
}

impl<T: ResourceState> ErasedResource for ResourceInner<T> {
    fn is_closed(&self) -> bool {
        // Mutex::lock can only fail if the lock is poisoned; treat poisoning
        // as closed (the value was lost when the thread holding the lock
        // panicked). This is conservative but correct: the value may no longer
        // be in a valid state. NIF-3 P3 makes this observable-closed consistent
        // with the access path: `with_value` on a poisoned resource returns
        // `ResourceError::Poisoned`, and `is_closed()` reports it closed.
        self.value
            .lock()
            .map(|guard| guard.is_none())
            .unwrap_or(true)
    }

    fn force_close(&self) {
        // Take the value out, dropping it immediately. If the lock is poisoned,
        // the value is already gone (the panicking thread dropped it). Either
        // way, idempotent with respect to the "already closed" observable state.
        //
        // P7: run `T::drop` inside `catch_unwind` so a panicking destructor can
        // never unwind into the GC collector (`force_close` is called from the
        // GC drop hook). The value's storage is reclaimed regardless; only the
        // panic is contained.
        let taken = match self.value.lock() {
            Ok(mut guard) => guard.take(),
            Err(_poisoned) => None,
        };
        drop_caught(taken);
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

impl<T: ResourceState> Drop for ResourceInner<T> {
    fn drop(&mut self) {
        // P7: a panicking `T::drop` on the natural (last-`Arc`-gone) collection
        // path must not unwind into the GC / `Arc` drop machinery either. Take
        // the value via `get_mut` (no lock needed under `&mut self`) and drop it
        // caught. On an already-closed resource the value is `None` -- no
        // double-drop.
        let taken = match self.value.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        drop_caught(taken);
        // NIF-3 resource_info: this allocation is going away -- decrement the
        // per-type live count. Runs exactly once (this is `Drop`).
        if let Some(c) = self.count {
            c.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Drop `taken` (if any) inside `catch_unwind`, swallowing a panicking
/// destructor (P7). Isolated so both the explicit-close and the natural-drop
/// paths share one containment point. `AssertUnwindSafe` is sound here: we are
/// deliberately isolating a panic and the value is being discarded regardless.
fn drop_caught<T: Send + 'static>(taken: Option<T>) {
    if let Some(v) = taken {
        let _ = catch_unwind(AssertUnwindSafe(move || drop(v)));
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
        // P3: a poisoned lock (a holder panicked mid-mutation) refuses access
        // with `Poisoned` rather than handing back possibly-torn state. The
        // resource behaves as dead, not as a source of undefined behaviour.
        let guard = self
            .inner
            .value
            .lock()
            .map_err(|_| ResourceError::Poisoned)?;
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
        // P3: see `with_value` -- a poisoned lock refuses access with `Poisoned`.
        let mut guard = self
            .inner
            .value
            .lock()
            .map_err(|_| ResourceError::Poisoned)?;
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

    /// Recover a typed `Resource<T>` from a type-erased [`ResourceRef`] (the
    /// NIF-3 typed-decode path; `enif_get_resource` analog).
    ///
    /// Succeeds only for a `ResourceRef` whose backing allocation is a
    /// `ResourceInner<T>` for exactly this `T` -- i.e. a resource created
    /// through `Resource::<T>::new*`. The returned handle shares the same
    /// allocation (same `strong_count` family), it is not a copy.
    ///
    /// Custom `ErasedResource` implementors that store their concrete type
    /// directly (e.g. `CountersResource`) are NOT `Resource<T>`-wrapped, so this
    /// returns `TypeMismatch` for them; those use
    /// [`ResourceRef::as_erased_any`] + `downcast_ref` instead.
    ///
    /// # Errors
    ///
    /// `ResourceError::TypeMismatch` if the ref's backing type is not
    /// `ResourceInner<T>`.
    pub fn from_resource_ref(rref: &ResourceRef) -> Result<Self, ResourceError> {
        // Upcast the erased Arc to `Arc<dyn Any>` (stable trait upcasting) then
        // `Arc::downcast` to the concrete inner. No unsafe, no new allocation.
        Arc::downcast::<ResourceInner<T>>(rref.clone_any_arc())
            .map(|inner| Self { inner })
            .map_err(|_| ResourceError::TypeMismatch {
                expected: std::any::type_name::<T>(),
                actual: rref.type_name(),
            })
    }
}

impl<T: NifResource> Resource<T> {
    /// Create a NIF resource that participates in `dreamvm:resource_info` live
    /// counts, without owner-down tracking.
    ///
    /// Use this for resources that need no owner-exit cleanup (pure in-memory
    /// state: hash contexts, counters, buffers). For a resource that must run a
    /// hook when its owning process dies, implement [`OnOwnerDown`] and use
    /// [`Resource::new_owned`].
    pub fn new_nif(value: T) -> Self {
        Self {
            inner: Arc::new(ResourceInner::new_counted(value, T::live_count())),
        }
    }
}

impl<T: OnOwnerDown> Resource<T> {
    /// Create a NIF resource that is both counted (`dreamvm:resource_info`) and
    /// **owner-down tracked**: when the process that created it exits, its
    /// [`OnOwnerDown::on_owner_down`] hook fires during the exit sweep, before
    /// the GC force-close (NIF-3).
    ///
    /// Ownership is attributed to the process currently being driven on this
    /// scheduler slot (`owning_pid_attribution`, the same ambient-pid stamp the
    /// socket resources use). Called off a scheduler slot (unit tests, HO-BIF
    /// re-entries) there is no owner to attribute, so owner-down tracking is
    /// skipped -- the resource is still counted and still GC-collected normally.
    pub fn new_owned(value: T) -> Self {
        let res = Self {
            inner: Arc::new(ResourceInner::new_counted(value, T::live_count())),
        };
        if let Some(owner) = crate::async_bif::owning_pid_attribution() {
            res.track_owner(owner);
        }
        res
    }

    /// Explicitly register this resource for owner-down cleanup under `owner`.
    ///
    /// [`Resource::new_owned`] calls this with the ambient owner; a resource
    /// whose owner changes (a hand-off analog to `controlling_process/2`) can
    /// re-register under the new owner. Registration holds only a `Weak`
    /// handle, so it never pins the resource against GC.
    pub fn track_owner(&self, owner: Pid) {
        let hook: std::sync::Weak<dyn OwnerDownHook> = Arc::downgrade(&self.inner) as _;
        crate::resource_registry::current_or_fallback().register(owner, hook);
    }
}

/// A `ResourceInner<T>` whose `T` opts into owner-down cleanup can be fired by
/// the (type-erased) owner registry. The hook runs the user's
/// [`OnOwnerDown::on_owner_down`] once, caught so a panicking hook poisons the
/// resource rather than unwinding into the scheduler (P3/P7).
impl<T: OnOwnerDown> OwnerDownHook for ResourceInner<T> {
    fn fire_owner_down(&self, owner: &Pid) {
        // Hold the lock across the hook so it is mutually exclusive with
        // `with_value*` and with `force_close`. A poisoned lock means the value
        // is already dead -- nothing to fire.
        let Ok(guard) = self.value.lock() else {
            return;
        };
        if let Some(value) = guard.as_ref() {
            // P7: a panicking hook must not unwind into the exit sweep. Catching
            // here re-poisons nothing (we hold a shared ref); the panic is
            // contained and the resource proceeds to its normal force-close.
            let _ = catch_unwind(AssertUnwindSafe(|| value.on_owner_down(owner)));
        }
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

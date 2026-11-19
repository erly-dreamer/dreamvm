//! The typed, reference-counted resource wrapper.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::error::ResourceError;
use crate::nif_resource::{NifResource, OnOwnerDown};
use crate::resource_registry::{
    OwnerDownHook, OwnerRegistration, ResourceOwner, ResourceOwnerError,
};
use dreamvm_term::ErasedResource;
// The canonical handle lives in dreamvm-term; used in as_resource_ref() below.
use dreamvm_term::Pid;
use dreamvm_term::ResourceRef;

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
    /// Host-process-wide live-instance counter for `dreamvm:resource_info`, or
    /// `None` for an internal resource created via
    /// [`Resource::new_unregistered`]. When `Some`, it
    /// was incremented at construction and is decremented exactly once when this
    /// allocation is dropped -- so it tracks *live allocations*, not open-ness
    /// (a force-closed but still-referenced resource still counts until its last
    /// `Arc` is gone, matching OTP's "collected when the last handle drops").
    count: Option<&'static AtomicUsize>,
    /// Current owner-down registration, when this resource opted into one.
    /// The token holds the registry weakly so a resource cannot retain its VM.
    owner_registration: Mutex<Option<OwnerRegistration>>,
}

impl<T: ResourceState> ResourceInner<T> {
    fn new(value: T) -> Self {
        Self {
            value: Mutex::new(Some(value)),
            type_name: std::any::type_name::<T>(),
            count: None,
            owner_registration: Mutex::new(None),
        }
    }

    fn take_for_retirement(&self) -> Option<T> {
        // Serialize close with owner changes. Once the resource is closed,
        // `track_owner` must not be able to install a fresh dead hook.
        let mut registration = self
            .owner_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(registration) = registration.take() {
            registration.unregister();
        }
        let taken = match self.value.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        drop(registration);
        taken
    }

    /// Construct a counted inner: bump `count` now, store it for the matching
    /// decrement in `Drop`. Used by the registered resource constructors.
    fn new_counted(value: T, count: &'static AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self {
            value: Mutex::new(Some(value)),
            type_name: std::any::type_name::<T>(),
            count: Some(count),
            owner_registration: Mutex::new(None),
        }
    }
}

impl<T: ResourceState> ErasedResource for ResourceInner<T> {
    fn is_closed(&self) -> bool {
        // Mutex::lock can only fail if the lock is poisoned; treat poisoning
        // as closed because normal access cannot trust the retained value.
        // This is conservative but correct: the value may no longer
        // be in a valid state. This keeps the observable state consistent with
        // the access path: `with_value` on a poisoned resource returns
        // `ResourceError::Poisoned`, and `is_closed()` reports it closed.
        self.value
            .lock()
            .map(|guard| guard.is_none())
            .unwrap_or(true)
    }

    fn force_close(&self) {
        // Take even a poisoned value, then contain its destructor offguard.
        drop_caught(self.take_for_retirement());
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
        // Remove the hook while its allocation identity is still unique. This
        // also releases the registry's Weak control-block reference instead of
        // retaining it until the owner exits.
        let registration = match self.owner_registration.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(registration) = registration {
            registration.unregister();
        }
        // A panicking `T::drop` on the natural (last-`Arc`-gone) collection path
        // must not unwind into the GC / `Arc` drop machinery. Take
        // the value via `get_mut` (no lock needed under `&mut self`) and drop it
        // caught. On an already-closed resource the value is `None` -- no
        // double-drop.
        let taken = match self.value.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        drop_caught(taken);
        // This allocation is going away, so decrement its type's live count.
        // `ResourceInner::drop` runs exactly once.
        if let Some(c) = self.count {
            c.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Drop `taken` (if any) inside `catch_unwind` and [`crate::CaughtDispatch`], swallowing a
/// panicking destructor. Isolated so both the explicit-close and the natural-drop
/// paths share one containment point. `AssertUnwindSafe` is sound here: we are
/// deliberately isolating a panic and the value is being discarded regardless.
fn drop_caught<T: Send + 'static>(taken: Option<T>) {
    if let Some(v) = taken {
        let _ = catch_unwind(AssertUnwindSafe(move || {
            let _caught = crate::CaughtDispatch::new();
            drop(v);
        }));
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
/// - **Type-erased**: [`Resource::as_resource_ref`] produces a `ResourceRef` (the
///   `dreamvm-gc`-facing handle) without exposing `T` to the GC.
/// - **Explicitly closed**: `Resource::close` drops the wrapped value
///   immediately, before GC collects the last `Term` reference. After
///   close, all clones observe `ResourceError::AlreadyClosed`.
///
/// The inner value lives on the system heap and is not traced by the VM's
/// process-heap GC. Its `Drop` runs when the last `Arc` reference is dropped,
/// either at explicit-close time or when the last `ResourceRef` is collected by
/// the GC.
pub struct Resource<T: ResourceState> {
    inner: Arc<ResourceInner<T>>,
}

/// A non-owning locator for the exact allocation of a typed resource.
///
/// This handle never keeps the resource value alive. An upgrade shares the
/// original allocation and may return a closed tombstone; callers still use
/// the normal resource access checks and qualify their VM-owned route.
#[doc(hidden)]
pub struct WeakResource<T: ResourceState> {
    inner: Weak<ResourceInner<T>>,
}

impl<T: ResourceState> Clone for WeakResource<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T: ResourceState> WeakResource<T> {
    /// Borrow a strong handle to the original allocation while it exists.
    /// This neither reopens a closed value nor establishes VM membership.
    #[must_use]
    pub fn upgrade(&self) -> Option<Resource<T>> {
        self.inner.upgrade().map(|inner| Resource { inner })
    }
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
    /// Create a non-owning locator for this exact resource allocation.
    /// VM-owned registries must separately qualify their canonical identity.
    #[doc(hidden)]
    #[must_use]
    pub fn downgrade(&self) -> WeakResource<T> {
        WeakResource {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// Wrap `value` in an unregistered runtime-internal resource handle.
    ///
    /// Application resource types should derive `#[resource]` and use
    /// [`Resource::new`]. This lower-level constructor exists for DREAM's
    /// internal handles that are not exposed through the registered native
    /// resource API.
    #[doc(hidden)]
    pub fn new_unregistered(value: T) -> Self {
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
    /// has been called on any clone. A poisoned resource is also reported as
    /// closed because its value can no longer be accessed safely. After an
    /// explicit close, `with_value` returns
    /// `Err(ResourceError::AlreadyClosed)`; after poisoning it returns
    /// `Err(ResourceError::Poisoned)`.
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
    /// The handle remains usable as a tombstone after this call, for example
    /// to check [`Self::is_closed`] or receive
    /// [`ResourceError::AlreadyClosed`] from [`Self::with_value`].
    pub fn close(&self) {
        // Take the value out, running T::drop immediately if it was Some. The
        // handle itself remains live, matching `ResourceRef::close`.
        self.inner.force_close();
    }

    /// Close this allocation and move its value to the original retirement owner.
    ///
    /// All aliases become closed before this returns. The value is taken even
    /// if its access mutex is poisoned; it must only be retired, not resumed as
    /// normal resource state. Both resource and owner-registration guards end
    /// before the caller can revoke work or run the value's destructor.
    /// An already closed allocation returns `None`.
    ///
    /// Canonical runtime teardown uses this when retiring the value requires
    /// settling work that still holds its inner capabilities. Ordinary callers
    /// should use [`Self::close`], which contains the destructor itself.
    #[doc(hidden)]
    #[must_use = "retire the original value outside resource guards"]
    pub fn take_for_retirement(&self) -> Option<T> {
        self.inner.take_for_retirement()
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
    /// - `ResourceError::Poisoned`: another callback panicked while it held the
    ///   resource lock.
    pub fn with_value<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&T) -> R,
    {
        // A poisoned lock (a holder panicked mid-mutation) refuses access with
        // `Poisoned` rather than handing back possibly-torn state. The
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
    /// This has the same contract as [`Self::with_value`] but provides a
    /// mutable borrow.
    ///
    /// The lock is held only for the duration of `f`; the same re-entrance
    /// and blocking-I/O warnings from `with_value` apply.
    ///
    /// # Errors
    ///
    /// - `ResourceError::AlreadyClosed`: the resource was closed before or
    ///   during this call.
    /// - `ResourceError::Poisoned`: another callback panicked while it held the
    ///   resource lock.
    pub fn with_value_mut<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&mut T) -> R,
    {
        // See `with_value`: a poisoned lock refuses access with `Poisoned`.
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
    /// `ResourceRef` is the handle stored in a BEAM resource term. It lets the
    /// collector close the resource without knowing `T`.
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

    /// Recover a typed `Resource<T>` from a type-erased [`ResourceRef`].
    ///
    /// Succeeds only for a ref created from a `Resource<T>` with exactly the
    /// same `T`. The returned handle shares the allocation; it does not copy
    /// the value.
    ///
    /// A custom type-erased resource that was not wrapped in `Resource<T>`
    /// returns [`ResourceError::TypeMismatch`].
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

    /// Insert a strong handle into a [`dreamvm_core_heap::cold_resources::ColdResourceTable`],
    /// returning its generational [`dreamvm_core_heap::cold_resources::ColdHandleId`].
    pub fn alloc_in_cold_table(
        &self,
        table: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
    ) -> dreamvm_core_heap::cold_resources::ColdHandleId {
        let cloned = Arc::clone(&self.inner);
        let (id, keep) = table.alloc_resource_arc(cloned, None);
        drop(keep);
        id
    }

    /// Insert a strong handle into a [`dreamvm_core_heap::cold_resources::SharedColdResourceTable`].
    pub fn alloc_in_shared_cold_table(
        &self,
        table: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    ) -> dreamvm_core_heap::cold_resources::ColdHandleId {
        let cloned = Arc::clone(&self.inner);
        let (id, keep) = table.alloc_resource_arc(cloned, None);
        drop(keep);
        id
    }

    /// Allocate a slot in `table` and write its 2-word `HDR_COLD_HANDLE` boxed
    /// handle into `heap`.
    pub fn alloc_boxed_in_heap(
        &self,
        heap: &mut dreamvm_core_heap::region::HeapMut<'_>,
        table: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
    ) -> (
        dreamvm_core_heap::cold_resources::ColdHandleId,
        dreamvm_core_word::RawWord,
    ) {
        let id = self.alloc_in_cold_table(table);
        let raw = dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(heap, id);
        (id, raw)
    }

    /// Recover a [`Resource<T>`] from `table` by [`dreamvm_core_heap::cold_resources::ColdHandleId`].
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] if retired or [`ResourceError::TypeMismatch`]
    /// if the slot stores a different resource type.
    pub fn from_cold_table(
        table: &dreamvm_core_heap::cold_resources::ColdResourceTable,
        id: dreamvm_core_heap::cold_resources::ColdHandleId,
    ) -> Result<Self, ResourceError> {
        if id.kind != dreamvm_core_heap::cold_resources::ColdKind::Resource {
            return Err(ResourceError::AlreadyClosed);
        }
        if let Some(keep_arc) =
            table.get_resource_arc::<ResourceInner<T>>(id.slot_idx, id.generation)
        {
            return Ok(Self {
                inner: Arc::clone(keep_arc.as_arc()),
            });
        }
        if table.get_any(id.slot_idx, id.generation).is_some() {
            return Err(ResourceError::TypeMismatch {
                expected: std::any::type_name::<T>(),
                actual: "<mismatched cold resource>",
            });
        }
        Err(ResourceError::AlreadyClosed)
    }

    /// Recover a [`Resource<T>`] from a [`dreamvm_core_heap::cold_resources::SharedColdResourceTable`].
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] if retired or mismatched.
    pub fn from_shared_cold_table(
        table: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
        id: dreamvm_core_heap::cold_resources::ColdHandleId,
    ) -> Result<Self, ResourceError> {
        if id.kind != dreamvm_core_heap::cold_resources::ColdKind::Resource {
            return Err(ResourceError::AlreadyClosed);
        }
        if let Some(keep_arc) =
            table.get_resource_arc::<ResourceInner<T>>(id.slot_idx, id.generation)
        {
            return Ok(Self {
                inner: Arc::clone(keep_arc.as_arc()),
            });
        }
        Err(ResourceError::AlreadyClosed)
    }

    /// Decode a 2-word `HDR_COLD_HANDLE` word from `read` and resolve it in `table`.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] or [`ResourceError::TypeMismatch`].
    pub fn from_turn_read<'turn>(
        read: &dreamvm_core_heap::region::TurnRead<'_, 'turn>,
        table: &dreamvm_core_heap::cold_resources::ColdResourceTable,
        word: dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<Self, ResourceError> {
        let id = dreamvm_core_heap::cold_resources::read_cold_handle(read, word)
            .ok_or(ResourceError::AlreadyClosed)?;
        Self::from_cold_table(table, id)
    }
}

impl<T: NifResource> Resource<T> {
    /// Create a registered resource without owner-down tracking.
    ///
    /// This is the ordinary constructor for a type that derives `#[resource]`.
    /// The allocation participates in the host-process-wide
    /// `dreamvm:resource_info` live counts. It is not bound to a VM; a resource
    /// that must run a hook when its owning process dies implements
    /// [`OnOwnerDown`] and uses [`Resource::new_owned`] with a VM-bound owner.
    pub fn new(value: T) -> Self {
        Self {
            inner: Arc::new(ResourceInner::new_counted(value, T::live_count())),
        }
    }
}

impl<T: OnOwnerDown> Resource<T> {
    /// Create a NIF resource that is both counted (`dreamvm:resource_info`) and
    /// **owner-down tracked**: when the process that created it exits, its
    /// [`OnOwnerDown::on_owner_down`] hook fires during the exit sweep, before
    /// the GC force-close.
    ///
    /// `owner` carries both the process pid and its VM scope, so this remains
    /// correct when construction happens in detached async work or when several
    /// VMs share a host process. Synchronous BIFs and intercepted calls capture
    /// it with [`ResourceOwner::current`] before leaving the interpreter slot;
    /// native process homes expose their already-captured owner through the
    /// process context.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceOwnerError::VmStopped`] if the owner's VM stopped, or
    /// [`ResourceOwnerError::OwnerExited`] if the process exited before the
    /// resource could be registered.
    pub fn new_owned(value: T, owner: &ResourceOwner) -> Result<Self, ResourceOwnerError> {
        let resource = Self::new(value);
        resource.track_owner(owner)?;
        Ok(resource)
    }

    /// Explicitly register this resource for owner-down cleanup under `owner`.
    ///
    /// A resource whose owner changes (a hand-off analogous to
    /// `controlling_process/2`) can re-register with another capability.
    /// Re-registering replaces the previous owner, including across VMs, and
    /// registering the same owner twice is a no-op. Tracking an already-closed
    /// resource is also a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceOwnerError::VmStopped`] if the capability's VM has
    /// stopped, or [`ResourceOwnerError::OwnerExited`] if its process has
    /// exited. The existing registration is left unchanged.
    pub fn track_owner(&self, owner: &ResourceOwner) -> Result<(), ResourceOwnerError> {
        let hook: std::sync::Weak<dyn OwnerDownHook> = Arc::downgrade(&self.inner) as _;
        let mut registration = self
            .inner
            .owner_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Closing and owner changes take this lock in the same order. A close
        // that won the race leaves no value to track, while a track that won is
        // removed by the following close.
        let is_open = match self.inner.value.lock() {
            Ok(value) => value.is_some(),
            Err(_) => false,
        };
        if !is_open {
            return Ok(());
        }
        let registry = owner.registry()?;
        let next = registry.register_resource(owner, hook)?;
        let previous = registration.replace(next);
        if let Some(previous) = previous {
            if previous.belongs_to(&registry) {
                previous.release_lease();
            } else {
                previous.unregister();
            }
        }
        Ok(())
    }
}

/// A `ResourceInner<T>` whose `T` opts into owner-down cleanup can be fired by
/// the (type-erased) owner registry. The hook runs the user's
/// [`OnOwnerDown::on_owner_down`] once. A panic is contained at this boundary
/// rather than unwinding into the scheduler.
impl<T: OnOwnerDown> OwnerDownHook for ResourceInner<T> {
    fn fire_owner_down(&self, owner: &Pid) {
        // Hold the lock across the hook so it is mutually exclusive with
        // `with_value*` and with `force_close`. A poisoned lock means the value
        // is already dead -- nothing to fire.
        let Ok(guard) = self.value.lock() else {
            return;
        };
        if let Some(value) = guard.as_ref() {
            // A panicking hook must not unwind into the exit sweep. The panic is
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

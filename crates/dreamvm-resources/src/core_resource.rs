#![forbid(unsafe_code)]

//! Typed native resource handles, owner-down registries, and finalizer helpers
//! backed directly by `dreamvm_core_heap::cold_resources` (`HDR_COLD_HANDLE`).
//!
//! This module implements the resource lifecycle contract over
//! [`ColdResourceTable`], [`SharedColdResourceTable`], [`HeapMut`], and
//! [`TurnRead`] without referencing `dreamvm-term`:
//!
//! - [`CoreResource<T>`] wraps a `Send + Sync + 'static` value in a shared,
//!   closeable allocation that tracks live counts via [`NifResource`] and
//!   encodes as a 2-word `HDR_COLD_HANDLE` boxed object on any BEAM heap.
//! - [`ColdResourceArc<T>`] holds an external keep-reference (`KeepGuard`) so
//!   collecting the heap handle defers destructor execution and
//!   [`ResourceMonitor`] firing until the last Rust clone drops.
//! - [`CoreResourceOwnerRegistry`] and [`CoreResourceOwner`] track owning
//!   processes per VM domain and fire [`CoreOnOwnerDown::on_owner_down`] once
//!   during process exit sweeps inside [`CaughtDispatch`] + `catch_unwind`.

use core::any::{Any, TypeId};
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, RwLock, Weak};

use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ColdRef, ColdResourceLookupError, ColdResourceTable,
    FinalizerDrainStats, ResourceArc as HeapResourceArc, ResourceLayoutMeta, ResourceMonitor,
    SharedColdResourceTable, alloc_untracked_cold_handle_in_heap, read_cold_handle,
    read_cold_handle_in_heap,
};
use dreamvm_core_heap::region::{HeapMut, TurnRead};
use dreamvm_core_word::erly_bridge::{LocalPidParts, raw_word_to_local_pid};
use dreamvm_core_word::{BrandWord, RawWord};
use erly_symbols::{NodeName, Pid as ErlyPid};

pub use crate::error::{ResourceError, ResourceOwnerError};
pub use crate::native_panic::{
    CaughtDispatch, MAX_PANIC_MSG_BYTES, RustPanicMessage, RustPanicMessageSnapshotError,
    in_caught_dispatch, truncate_panic_message,
};
pub use crate::nif_resource::{
    NifResource, ResourceTypeInfo, load_count, resource_info_all, resource_info_one,
};

/// Marker trait for types that may be wrapped in a [`CoreResource<T>`].
pub trait ResourceState: Send + Sync + 'static {}

impl<T: Send + Sync + 'static> ResourceState for T {}

// ---------------------------------------------------------------------------
// ResourceTypeId & CoreResourceTypeRegistry
// ---------------------------------------------------------------------------

/// Compact monotonic identifier for a registered resource type within a VM or
/// module generation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct ResourceTypeId(pub u32);

/// Descriptor recorded for a registered resource type in a [`CoreResourceTypeRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredCoreResourceType {
    /// Assigned monotonic resource type identifier.
    pub id: ResourceTypeId,
    /// Declaring BEAM module name.
    pub module: String,
    /// Resource type name within the module.
    pub name: String,
    /// Rust [`TypeId`] of the concrete payload type.
    pub rust_type_id: TypeId,
    /// Human-readable Rust type name used in diagnostics.
    pub rust_type_name: &'static str,
}

/// Thread-safe registry mapping Rust resource types to [`ResourceTypeId`]s.
pub struct CoreResourceTypeRegistry {
    next_id: AtomicU32,
    by_rust_type: RwLock<HashMap<TypeId, RegisteredCoreResourceType>>,
}

impl Default for CoreResourceTypeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreResourceTypeRegistry {
    /// Construct an empty resource-type registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: AtomicU32::new(1),
            by_rust_type: RwLock::new(HashMap::new()),
        }
    }

    /// Register `T` under `(module, name)`, returning its stable [`ResourceTypeId`].
    ///
    /// Re-registering the same `T` returns the existing identifier.
    pub fn register_type<T: ResourceState>(
        &self,
        module: impl Into<String>,
        name: impl Into<String>,
    ) -> ResourceTypeId {
        let rust_type_id = TypeId::of::<T>();
        if let Some(existing) = self
            .by_rust_type
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&rust_type_id)
        {
            return existing.id;
        }
        let mut guard = self
            .by_rust_type
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(&rust_type_id) {
            return existing.id;
        }
        let id = ResourceTypeId(self.next_id.fetch_add(1, Ordering::Relaxed));
        guard.insert(
            rust_type_id,
            RegisteredCoreResourceType {
                id,
                module: module.into(),
                name: name.into(),
                rust_type_id,
                rust_type_name: std::any::type_name::<T>(),
            },
        );
        id
    }

    /// Look up the [`ResourceTypeId`] previously registered for `T`.
    #[must_use]
    pub fn lookup_type_id<T: ResourceState>(&self) -> Option<ResourceTypeId> {
        self.by_rust_type
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&TypeId::of::<T>())
            .map(|entry| entry.id)
    }

    /// Snapshot all registered resource types sorted by [`ResourceTypeId`].
    #[must_use]
    pub fn registered_types(&self) -> Vec<RegisteredCoreResourceType> {
        let mut out: Vec<RegisteredCoreResourceType> = self
            .by_rust_type
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        out.sort_by_key(|entry| entry.id);
        out
    }
}

// ---------------------------------------------------------------------------
// CoreVmDomainId & CorePid
// ---------------------------------------------------------------------------

static NEXT_CORE_VM_DOMAIN_ID: AtomicU64 = AtomicU64::new(1);

/// Unique identifier for one in-process VM instance so process handles from
/// distinct VMs never alias even when packed PID bits match.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct CoreVmDomainId(u64);

impl CoreVmDomainId {
    /// Mint a fresh VM domain identifier.
    #[must_use]
    pub fn next() -> Self {
        Self(NEXT_CORE_VM_DOMAIN_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// Return the raw numeric identifier.
    #[inline(always)]
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl Default for CoreVmDomainId {
    fn default() -> Self {
        Self::next()
    }
}

/// Immediate local PID handle encoded as a single 64-bit [`RawWord`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct CorePid(RawWord);

impl fmt::Debug for CorePid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts = self.parts();
        write!(
            f,
            "CorePid(<0.{}.{}>@home={})",
            parts.local_id(),
            parts.generation(),
            parts.sched_home()
        )
    }
}

impl CorePid {
    /// Construct a [`CorePid`] from `(local_id, generation)` on scheduler home `0`.
    #[inline(always)]
    #[must_use]
    pub const fn new(local_id: u32, generation: u16) -> Self {
        Self(RawWord::pid(local_id, generation))
    }

    /// Construct a [`CorePid`] with an explicit scheduler home index.
    #[inline(always)]
    #[must_use]
    pub const fn with_sched_home(sched_home: u16, local_id: u32, generation: u16) -> Self {
        Self(RawWord::local_pid(sched_home, generation, local_id))
    }

    /// Validate and wrap an immediate local PID [`RawWord`].
    #[inline(always)]
    #[must_use]
    pub const fn from_raw(raw: RawWord) -> Option<Self> {
        if raw.as_pid().is_some() {
            Some(Self(raw))
        } else {
            None
        }
    }

    /// Return the underlying tagged [`RawWord`].
    #[inline(always)]
    #[must_use]
    pub const fn raw(self) -> RawWord {
        self.0
    }

    /// Unpack `(sched_home, generation, local_id)` components.
    #[inline(always)]
    #[must_use]
    pub const fn parts(self) -> LocalPidParts {
        match raw_word_to_local_pid(self.0) {
            Some(parts) => parts,
            None => LocalPidParts::new(0, 0, 0),
        }
    }

    /// Return the 32-bit local process identifier.
    #[inline(always)]
    #[must_use]
    pub const fn local_id(self) -> u32 {
        self.parts().local_id()
    }

    /// Return the 14-bit generation counter.
    #[inline(always)]
    #[must_use]
    pub const fn generation(self) -> u16 {
        self.parts().generation()
    }

    /// Convert to a canonical [`erly_symbols::Pid`] on `node` with `creation`.
    #[inline]
    #[must_use]
    pub fn to_erly_pid(self, node: NodeName, creation: u32) -> ErlyPid {
        let parts = self.parts();
        ErlyPid::new(
            node.into(),
            parts.local_id(),
            u32::from(parts.generation()),
            creation,
        )
    }
}

// ---------------------------------------------------------------------------
// CoreOnOwnerDown, CoreResourceOwnerRegistry, & CoreResourceOwner
// ---------------------------------------------------------------------------

/// Optional hook invoked during a process's exit sweep for resources tracked via
/// [`CoreResource::new_owned`] or [`CoreResource::track_owner`].
pub trait CoreOnOwnerDown: NifResource {
    /// Release or abort external state tied to the exiting `owner` process.
    ///
    /// Invoked at most once per registration inside [`CaughtDispatch`] +
    /// `catch_unwind`. Panics are contained and never abort the exit sweep.
    fn on_owner_down(&self, owner: CorePid);
}

trait ErasedCoreOwnerDownHook: Send + Sync {
    fn fire_owner_down(&self, owner: CorePid);
}

#[derive(Default)]
struct OwnerProcessBucket {
    next_hook_id: u64,
    hooks: HashMap<u64, Weak<dyn ErasedCoreOwnerDownHook>>,
}

struct CoreOwnerLease {
    alive: AtomicBool,
}

/// Per-VM registry of process-owned resources for deterministic exit-sweep cleanup.
pub struct CoreResourceOwnerRegistry {
    domain: CoreVmDomainId,
    stopped: AtomicBool,
    buckets: Mutex<HashMap<RawWord, OwnerProcessBucket>>,
    leases: Mutex<HashMap<RawWord, Arc<CoreOwnerLease>>>,
}

impl Default for CoreResourceOwnerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreResourceOwnerRegistry {
    /// Create a fresh owner registry with a unique [`CoreVmDomainId`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            domain: CoreVmDomainId::next(),
            stopped: AtomicBool::new(false),
            buckets: Mutex::new(HashMap::new()),
            leases: Mutex::new(HashMap::new()),
        }
    }

    /// Return this registry's VM domain identifier.
    #[inline(always)]
    #[must_use]
    pub fn domain(&self) -> CoreVmDomainId {
        self.domain
    }

    /// Mint an owner capability for `pid` bound to `self`.
    #[must_use]
    pub fn owner_for(self: &Arc<Self>, pid: CorePid) -> CoreResourceOwner {
        let lease = {
            let mut leases = self
                .leases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(leases.entry(pid.raw()).or_insert_with(|| {
                Arc::new(CoreOwnerLease {
                    alive: AtomicBool::new(true),
                })
            }))
        };
        CoreResourceOwner {
            pid,
            domain: self.domain,
            registry: Arc::downgrade(self),
            lease,
        }
    }

    /// Mark the VM stopped so subsequent owner registrations return
    /// [`ResourceOwnerError::VmStopped`].
    pub fn stop_vm(&self) {
        self.stopped.store(true, Ordering::Release);
        self.buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let leases = std::mem::take(
            &mut *self
                .leases
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for lease in leases.values() {
            lease.alive.store(false, Ordering::Release);
        }
    }

    /// Fire all live [`CoreOnOwnerDown`] hooks registered under `owner` and
    /// forget `owner`. Capabilities minted for it before the sweep stay revoked,
    /// so late async registrations fail with [`ResourceOwnerError::OwnerExited`].
    ///
    /// Hooks execute outside the registry lock inside [`CaughtDispatch`] +
    /// `catch_unwind`. Returns the number of live hooks invoked.
    pub fn fire_owner_down(&self, owner: CorePid) -> usize {
        if let Some(lease) = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&owner.raw())
        {
            lease.alive.store(false, Ordering::Release);
        }
        let hooks: Vec<Arc<dyn ErasedCoreOwnerDownHook>> = {
            let mut buckets = self
                .buckets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            buckets
                .remove(&owner.raw())
                .map(|bucket| {
                    bucket
                        .hooks
                        .into_values()
                        .filter_map(|weak| weak.upgrade())
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut fired = 0usize;
        for hook in hooks {
            fired += 1;
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _caught = CaughtDispatch::new();
                hook.fire_owner_down(owner);
            }));
        }
        fired
    }

    fn register_hook(
        self: &Arc<Self>,
        owner: &CoreResourceOwner,
        hook: Weak<dyn ErasedCoreOwnerDownHook>,
    ) -> Result<CoreOwnerRegistration, ResourceOwnerError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::VmStopped);
        }
        if !owner.lease.alive.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::OwnerExited);
        }
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.stopped.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::VmStopped);
        }
        // Recheck under the bucket lock: `fire_owner_down` clears the lease
        // before it removes the bucket, so a hook inserted here is either
        // drained by that sweep or rejected now. Checking before `entry`
        // keeps a dead owner from leaving an empty bucket behind.
        if !owner.lease.alive.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::OwnerExited);
        }
        let bucket = buckets.entry(owner.pid.raw()).or_default();
        bucket.next_hook_id += 1;
        let hook_id = bucket.next_hook_id;
        bucket.hooks.insert(hook_id, hook);
        Ok(CoreOwnerRegistration {
            registry: Arc::downgrade(self),
            owner_raw: owner.pid.raw(),
            hook_id,
        })
    }

    fn unregister_hook(&self, owner_raw: RawWord, hook_id: u64) {
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(bucket) = buckets.get_mut(&owner_raw) {
            bucket.hooks.remove(&hook_id);
        }
    }
}

struct CoreOwnerRegistration {
    registry: Weak<CoreResourceOwnerRegistry>,
    owner_raw: RawWord,
    hook_id: u64,
}

impl CoreOwnerRegistration {
    fn unregister(self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.unregister_hook(self.owner_raw, self.hook_id);
        }
    }
}

/// VM-scoped process capability used to bind [`CoreResource`] owner-down cleanup.
#[derive(Clone)]
pub struct CoreResourceOwner {
    pid: CorePid,
    domain: CoreVmDomainId,
    registry: Weak<CoreResourceOwnerRegistry>,
    lease: Arc<CoreOwnerLease>,
}

impl fmt::Debug for CoreResourceOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreResourceOwner")
            .field("pid", &self.pid)
            .field("domain", &self.domain)
            .finish()
    }
}

thread_local! {
    static SAFE_CURRENT_CORE_OWNER: RefCell<Option<CoreResourceOwner>> =
        const { RefCell::new(None) };
}

struct SafeCoreOwnerGuard {
    prev: Option<CoreResourceOwner>,
}

impl Drop for SafeCoreOwnerGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        SAFE_CURRENT_CORE_OWNER.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

/// Install `owner` as the ambient [`CoreResourceOwner::current`] capability for
/// the duration of `f`, restoring any outer owner even on panic.
pub fn with_core_resource_owner<R>(owner: CoreResourceOwner, f: impl FnOnce() -> R) -> R {
    let prev = SAFE_CURRENT_CORE_OWNER.with(|slot| slot.borrow_mut().replace(owner));
    let _guard = SafeCoreOwnerGuard { prev };
    f()
}

impl CoreResourceOwner {
    /// Capture the ambient [`CoreResourceOwner`] installed on the current
    /// scheduler slot, if any.
    #[must_use]
    pub fn current() -> Option<Self> {
        SAFE_CURRENT_CORE_OWNER.with(|slot| slot.borrow().clone())
    }

    /// Return the owning process's [`CorePid`].
    #[inline(always)]
    #[must_use]
    pub const fn pid(&self) -> CorePid {
        self.pid
    }

    /// Return the [`CoreVmDomainId`] of the VM that minted this owner.
    #[inline(always)]
    #[must_use]
    pub const fn domain(&self) -> CoreVmDomainId {
        self.domain
    }

    fn upgrade_registry(&self) -> Result<Arc<CoreResourceOwnerRegistry>, ResourceOwnerError> {
        let registry = self
            .registry
            .upgrade()
            .ok_or(ResourceOwnerError::VmStopped)?;
        if registry.stopped.load(Ordering::Acquire) {
            return Err(ResourceOwnerError::VmStopped);
        }
        Ok(registry)
    }
}

// ---------------------------------------------------------------------------
// CoreResourceInner<T>, CoreResource<T>, WeakCoreResource<T>, ColdResourceArc<T>
// ---------------------------------------------------------------------------

#[repr(C)]
#[doc(hidden)]
pub struct CoreResourceInner<T: ResourceState> {
    value: Mutex<Option<T>>,
    type_name: &'static str,
    layout: ResourceLayoutMeta,
    count: Option<&'static AtomicUsize>,
    owner_registration: Mutex<Option<CoreOwnerRegistration>>,
}

impl<T: ResourceState> CoreResourceInner<T> {
    fn new_unregistered(value: T) -> Self {
        let rust_type = std::any::type_name::<T>();
        let mut layout = crate::nif_resource::dev_resource_layout_for_rust_type(rust_type)
            .unwrap_or(ResourceLayoutMeta::STATIC);
        layout.size = core::mem::size_of::<Self>();
        layout.align = core::mem::align_of::<Self>();
        Self {
            value: Mutex::new(Some(value)),
            type_name: rust_type,
            layout,
            count: None,
            owner_registration: Mutex::new(None),
        }
    }

    fn new_counted(
        value: T,
        count: &'static AtomicUsize,
        default_label: &'static str,
        default_layout_hash: u64,
    ) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        let rust_type = std::any::type_name::<T>();
        let mut layout = crate::nif_resource::dev_resource_layout_for_rust_type(rust_type)
            .unwrap_or_else(|| ResourceLayoutMeta::new(default_label, default_layout_hash, 0));
        layout.size = core::mem::size_of::<Self>();
        layout.align = core::mem::align_of::<Self>();
        Self {
            value: Mutex::new(Some(value)),
            type_name: rust_type,
            layout,
            count: Some(count),
            owner_registration: Mutex::new(None),
        }
    }

    fn is_closed(&self) -> bool {
        self.value
            .lock()
            .map(|guard| guard.is_none())
            .unwrap_or(true)
    }

    fn take_for_retirement(&self) -> Option<T> {
        let mut reg = self
            .owner_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = reg.take() {
            prev.unregister();
        }
        let taken = match self.value.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        drop(reg);
        taken
    }

    fn force_close(&self) {
        drop_caught_with_dispatch(self.take_for_retirement());
    }
}

impl<T: ResourceState> Drop for CoreResourceInner<T> {
    fn drop(&mut self) {
        let reg = match self.owner_registration.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(prev) = reg {
            prev.unregister();
        }
        let taken = match self.value.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        drop_caught_with_dispatch(taken);
        if let Some(count) = self.count {
            count.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl<T: CoreOnOwnerDown> ErasedCoreOwnerDownHook for CoreResourceInner<T> {
    fn fire_owner_down(&self, owner: CorePid) {
        let Ok(guard) = self.value.lock() else {
            return;
        };
        if let Some(value) = guard.as_ref() {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _caught = CaughtDispatch::new();
                value.on_owner_down(owner);
            }));
        }
    }
}

fn drop_caught_with_dispatch<T: Send + 'static>(taken: Option<T>) {
    if let Some(value) = taken {
        let _ = catch_unwind(AssertUnwindSafe(move || {
            let _caught = CaughtDispatch::new();
            drop(value);
        }));
    }
}

enum CoreResourceBacking<T: ResourceState> {
    Local(Arc<CoreResourceInner<T>>),
    Reborrowed {
        erased: Arc<dyn Any + Send + Sync + 'static>,
        stored_layout: ResourceLayoutMeta,
        reborrow: crate::nif_resource::DevInnerReborrowFn<T>,
    },
}

impl<T: ResourceState> Clone for CoreResourceBacking<T> {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Local(arc) => Self::Local(Arc::clone(arc)),
            Self::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => Self::Reborrowed {
                erased: Arc::clone(erased),
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
        }
    }
}

impl<T: ResourceState> CoreResourceBacking<T> {
    #[inline(always)]
    fn inner_ref(&self) -> &CoreResourceInner<T> {
        match self {
            Self::Local(arc) => arc,
            Self::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => reborrow(&**erased, stored_layout)
                .expect("dev reborrow verified at CoreResource handle construction"),
        }
    }

    #[inline(always)]
    fn erased_arc(&self) -> Arc<dyn Any + Send + Sync + 'static> {
        match self {
            Self::Local(arc) => Arc::clone(arc) as Arc<dyn Any + Send + Sync + 'static>,
            Self::Reborrowed { erased, .. } => Arc::clone(erased),
        }
    }

    #[inline]
    fn strong_count(&self) -> usize {
        match self {
            Self::Local(arc) => Arc::strong_count(arc),
            Self::Reborrowed { erased, .. } => Arc::strong_count(erased),
        }
    }
}

/// Typed, reference-counted resource handle backed by `dreamvm-core-heap`'s
/// [`ColdResourceTable`] (`HDR_COLD_HANDLE`) with zero `dreamvm-term` dependency.
pub struct CoreResource<T: ResourceState> {
    inner: CoreResourceBacking<T>,
}

impl<T: ResourceState> Clone for CoreResource<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T: ResourceState> fmt::Debug for CoreResource<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreResource")
            .field("type", &self.inner.inner_ref().type_name)
            .field("closed", &self.is_closed())
            .field("strong_count", &self.strong_count())
            .finish()
    }
}

enum WeakCoreResourceBacking<T: ResourceState> {
    Local(Weak<CoreResourceInner<T>>),
    Reborrowed {
        erased: Weak<dyn Any + Send + Sync + 'static>,
        stored_layout: ResourceLayoutMeta,
        reborrow: crate::nif_resource::DevInnerReborrowFn<T>,
    },
}

/// Non-owning weak locator for a [`CoreResource<T>`] allocation.
pub struct WeakCoreResource<T: ResourceState> {
    inner: WeakCoreResourceBacking<T>,
}

impl<T: ResourceState> Clone for WeakCoreResource<T> {
    fn clone(&self) -> Self {
        let inner = match &self.inner {
            WeakCoreResourceBacking::Local(w) => WeakCoreResourceBacking::Local(w.clone()),
            WeakCoreResourceBacking::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => WeakCoreResourceBacking::Reborrowed {
                erased: erased.clone(),
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
        };
        Self { inner }
    }
}

impl<T: ResourceState> WeakCoreResource<T> {
    /// Attempt to upgrade to a strong [`CoreResource<T>`] if the allocation is
    /// still alive.
    #[must_use]
    pub fn upgrade(&self) -> Option<CoreResource<T>> {
        match &self.inner {
            WeakCoreResourceBacking::Local(w) => w.upgrade().map(|arc| CoreResource {
                inner: CoreResourceBacking::Local(arc),
            }),
            WeakCoreResourceBacking::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => erased.upgrade().map(|arc| CoreResource {
                inner: CoreResourceBacking::Reborrowed {
                    erased: arc,
                    stored_layout: *stored_layout,
                    reborrow: *reborrow,
                },
            }),
        }
    }
}

enum ColdKeepBacking<T: ResourceState> {
    Local(HeapResourceArc<CoreResourceInner<T>>),
    Reborrowed {
        keep: HeapResourceArc<dyn Any + Send + Sync + 'static>,
        stored_layout: ResourceLayoutMeta,
        reborrow: crate::nif_resource::DevInnerReborrowFn<T>,
    },
}

/// External keep-counted resource handle tied to a [`ColdResourceTable`] slot.
///
/// While any `ColdResourceArc<T>` clone remains alive, retiring the corresponding
/// [`ColdHandleId`] defers finalizer execution and [`ResourceMonitor`] `DOWN`
/// notifications until the final `ColdResourceArc<T>` drops.
pub struct ColdResourceArc<T: ResourceState> {
    keep_arc: ColdKeepBacking<T>,
}

impl<T: ResourceState> Clone for ColdResourceArc<T> {
    #[inline]
    fn clone(&self) -> Self {
        let keep_arc = match &self.keep_arc {
            ColdKeepBacking::Local(k) => ColdKeepBacking::Local(k.clone()),
            ColdKeepBacking::Reborrowed {
                keep,
                stored_layout,
                reborrow,
            } => ColdKeepBacking::Reborrowed {
                keep: keep.clone(),
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
        };
        Self { keep_arc }
    }
}

impl<T: ResourceState> fmt::Debug for ColdResourceArc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColdResourceArc")
            .field("handle", &self.handle())
            .field("closed", &self.inner_ref().is_closed())
            .finish()
    }
}

impl<T: ResourceState> ColdResourceArc<T> {
    #[inline(always)]
    fn inner_ref(&self) -> &CoreResourceInner<T> {
        match &self.keep_arc {
            ColdKeepBacking::Local(k) => k,
            ColdKeepBacking::Reborrowed {
                keep,
                stored_layout,
                reborrow,
            } => {
                reborrow(&**keep, stored_layout).expect("verified at ColdResourceArc construction")
            }
        }
    }

    /// Return the generational [`ColdHandleId`] in [`ColdResourceTable`], if bound.
    #[inline(always)]
    #[must_use]
    pub fn handle(&self) -> Option<ColdHandleId> {
        match &self.keep_arc {
            ColdKeepBacking::Local(k) => k.handle(),
            ColdKeepBacking::Reborrowed { keep, .. } => keep.handle(),
        }
    }

    /// Borrow a [`CoreResource<T>`] sharing the same underlying allocation.
    #[inline]
    #[must_use]
    pub fn as_core_resource(&self) -> CoreResource<T> {
        let inner = match &self.keep_arc {
            ColdKeepBacking::Local(k) => CoreResourceBacking::Local(Arc::clone(k.as_arc())),
            ColdKeepBacking::Reborrowed {
                keep,
                stored_layout,
                reborrow,
            } => CoreResourceBacking::Reborrowed {
                erased: Arc::clone(keep.as_arc()),
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
        };
        CoreResource { inner }
    }

    /// Borrow `&T` under the resource's lock.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] or [`ResourceError::Poisoned`].
    pub fn with_value<R>(&self, f: impl FnOnce(&T) -> R) -> Result<R, ResourceError> {
        let guard = self
            .inner_ref()
            .value
            .lock()
            .map_err(|_| ResourceError::Poisoned)?;
        match guard.as_ref() {
            Some(v) => Ok(f(v)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }
}

impl<T: NifResource> CoreResource<T> {
    /// Construct a counted [`CoreResource<T>`] registered in `resource_info_all`
    /// / `resource_info_one`.
    #[must_use]
    pub fn new(value: T) -> Self {
        Self {
            inner: CoreResourceBacking::Local(Arc::new(CoreResourceInner::new_counted(
                value,
                T::live_count(),
                T::RESOURCE_NAME,
                T::LAYOUT_HASH,
            ))),
        }
    }
}

impl<T: CoreOnOwnerDown> CoreResource<T> {
    /// Construct a counted resource and immediately register it for owner-down
    /// cleanup under `owner`.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceOwnerError::VmStopped`] or
    /// [`ResourceOwnerError::OwnerExited`].
    pub fn new_owned(value: T, owner: &CoreResourceOwner) -> Result<Self, ResourceOwnerError> {
        let resource = Self::new(value);
        resource.track_owner(owner)?;
        Ok(resource)
    }

    /// Bind or re-bind owner-down cleanup to `owner`.
    ///
    /// Tracking an already-closed resource is a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceOwnerError::VmStopped`] or
    /// [`ResourceOwnerError::OwnerExited`].
    pub fn track_owner(&self, owner: &CoreResourceOwner) -> Result<(), ResourceOwnerError> {
        let CoreResourceBacking::Local(ref local_arc) = self.inner else {
            return Ok(());
        };
        let hook: Weak<dyn ErasedCoreOwnerDownHook> = Arc::downgrade(local_arc) as _;
        let inner_ref = self.inner.inner_ref();
        let mut reg_guard = inner_ref
            .owner_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let is_open = match inner_ref.value.lock() {
            Ok(v) => v.is_some(),
            Err(_) => false,
        };
        if !is_open {
            return Ok(());
        }
        let registry = owner.upgrade_registry()?;
        let next = registry.register_hook(owner, hook)?;
        if let Some(prev) = reg_guard.replace(next) {
            prev.unregister();
        }
        Ok(())
    }
}

impl<T: ResourceState> CoreResource<T> {
    /// Construct an unregistered internal resource handle without live-count
    /// registration.
    #[must_use]
    pub fn new_unregistered(value: T) -> Self {
        Self {
            inner: CoreResourceBacking::Local(Arc::new(CoreResourceInner::new_unregistered(value))),
        }
    }

    /// Downgrade to a non-owning [`WeakCoreResource<T>`].
    #[must_use]
    pub fn downgrade(&self) -> WeakCoreResource<T> {
        let inner = match &self.inner {
            CoreResourceBacking::Local(arc) => WeakCoreResourceBacking::Local(Arc::downgrade(arc)),
            CoreResourceBacking::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => WeakCoreResourceBacking::Reborrowed {
                erased: Arc::downgrade(erased),
                stored_layout: *stored_layout,
                reborrow: *reborrow,
            },
        };
        WeakCoreResource { inner }
    }

    /// Return the current strong reference count across [`CoreResource`] clones
    /// and live [`ColdResourceTable`] slots.
    #[inline]
    #[must_use]
    pub fn strong_count(&self) -> usize {
        self.inner.strong_count()
    }

    /// Return the concrete Rust type name of `T`.
    #[inline(always)]
    #[must_use]
    pub fn type_name(&self) -> &'static str {
        self.inner.inner_ref().type_name
    }

    /// Return `true` if [`Self::close`] was called or the value lock is poisoned.
    #[inline]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.inner_ref().is_closed()
    }

    /// Idempotently close the resource immediately inside [`CaughtDispatch`] +
    /// `catch_unwind`. Surviving handles observe [`ResourceError::AlreadyClosed`].
    pub fn close(&self) {
        self.inner.inner_ref().force_close();
    }

    /// Extract the inner value once for caller-controlled retirement outside
    /// resource locks.
    #[must_use = "retire the extracted value outside resource locks"]
    pub fn take_for_retirement(&self) -> Option<T> {
        self.inner.inner_ref().take_for_retirement()
    }

    /// Borrow `&T` under the internal mutex.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] if closed, or
    /// [`ResourceError::Poisoned`] if a prior holder panicked.
    pub fn with_value<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&T) -> R,
    {
        let guard = self
            .inner
            .inner_ref()
            .value
            .lock()
            .map_err(|_| ResourceError::Poisoned)?;
        match guard.as_ref() {
            Some(value) => Ok(f(value)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }

    /// Borrow `&mut T` under the internal mutex.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] if closed, or
    /// [`ResourceError::Poisoned`] if a prior holder panicked.
    pub fn with_value_mut<F, R>(&self, f: F) -> Result<R, ResourceError>
    where
        F: FnOnce(&mut T) -> R,
    {
        let mut guard = self
            .inner
            .inner_ref()
            .value
            .lock()
            .map_err(|_| ResourceError::Poisoned)?;
        match guard.as_mut() {
            Some(value) => Ok(f(value)),
            None => Err(ResourceError::AlreadyClosed),
        }
    }

    /// Insert a strong handle into `table`, returning its generational
    /// [`ColdHandleId`].
    ///
    /// Retiring and draining the slot closes/drops this table reference inside
    /// [`CaughtDispatch`].
    pub fn alloc_in_cold_table(&self, table: &mut ColdResourceTable) -> ColdHandleId {
        let erased = self.inner.erased_arc();
        let layout = self.inner.inner_ref().layout;
        let (id, keep) = table.alloc_erased_resource_arc_with_layout(
            erased,
            Some(Box::new(run_inner_dtor::<T>)),
            layout,
        );
        // Release the initial external keep guard so GC retirement immediately
        // enqueues finalization unless a `ColdResourceArc<T>` is explicitly taken.
        drop(keep);
        id
    }

    /// Insert a strong handle into a [`SharedColdResourceTable`], returning the slot's custody.
    ///
    /// The slot lives while some custody does: a term holding the handle, or a
    /// [`ColdResourceArc<T>`]. Dropping the last one retires the slot and queues its finalizer.
    pub fn alloc_in_shared_cold_table(&self, table: &SharedColdResourceTable) -> ColdRef {
        let erased = self.inner.erased_arc();
        let layout = self.inner.inner_ref().layout;
        let (cold, keep) = table.alloc_erased_resource_arc_sized_with_layout(
            erased,
            Some(Box::new(run_inner_dtor::<T>)),
            0,
            layout,
        );
        drop(keep);
        cold
    }

    /// Insert into `table` AND return an active [`ColdResourceArc<T>`] keep-ref
    /// whose [`Drop`] gates finalizer execution and [`ResourceMonitor`] firing.
    pub fn alloc_with_keep_in_cold_table(
        &self,
        table: &mut ColdResourceTable,
    ) -> (ColdHandleId, ColdResourceArc<T>) {
        match &self.inner {
            CoreResourceBacking::Local(arc) => {
                let (id, keep_arc) = table.alloc_resource_arc_with_layout(
                    Arc::clone(arc),
                    Some(Box::new(run_inner_dtor::<T>)),
                    arc.layout,
                );
                (
                    id,
                    ColdResourceArc {
                        keep_arc: ColdKeepBacking::Local(keep_arc),
                    },
                )
            }
            CoreResourceBacking::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => {
                let (id, keep) = table.alloc_erased_resource_arc_with_layout(
                    Arc::clone(erased),
                    Some(Box::new(run_inner_dtor::<T>)),
                    *stored_layout,
                );
                (
                    id,
                    ColdResourceArc {
                        keep_arc: ColdKeepBacking::Reborrowed {
                            keep,
                            stored_layout: *stored_layout,
                            reborrow: *reborrow,
                        },
                    },
                )
            }
        }
    }

    /// Insert into `table` (`SharedColdResourceTable`) AND return an active
    /// [`ColdResourceArc<T>`] keep-ref.
    pub fn alloc_with_keep_in_shared_cold_table(
        &self,
        table: &SharedColdResourceTable,
    ) -> (ColdHandleId, ColdResourceArc<T>) {
        match &self.inner {
            CoreResourceBacking::Local(arc) => {
                let (cold, keep_arc) = table.alloc_resource_arc_sized_with_layout(
                    Arc::clone(arc),
                    Some(Box::new(run_inner_dtor::<T>)),
                    0,
                    arc.layout,
                );
                (
                    cold.id(),
                    ColdResourceArc {
                        keep_arc: ColdKeepBacking::Local(keep_arc),
                    },
                )
            }
            CoreResourceBacking::Reborrowed {
                erased,
                stored_layout,
                reborrow,
            } => {
                let (cold, keep) = table.alloc_erased_resource_arc_sized_with_layout(
                    Arc::clone(erased),
                    Some(Box::new(run_inner_dtor::<T>)),
                    0,
                    *stored_layout,
                );
                (
                    cold.id(),
                    ColdResourceArc {
                        keep_arc: ColdKeepBacking::Reborrowed {
                            keep,
                            stored_layout: *stored_layout,
                            reborrow: *reborrow,
                        },
                    },
                )
            }
        }
    }

    /// Allocate a slot in `table` and write its 2-word `HDR_COLD_HANDLE` boxed
    /// representation (`[header(Resource, generation), slot_idx]`) into `heap`.
    pub fn alloc_boxed_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        table: &mut ColdResourceTable,
    ) -> (ColdHandleId, RawWord) {
        let id = self.alloc_in_cold_table(table);
        let raw = alloc_untracked_cold_handle_in_heap(heap, id);
        (id, raw)
    }

    fn expected_dev_layout() -> ResourceLayoutMeta {
        let mut meta =
            crate::nif_resource::dev_resource_layout_for_rust_type(std::any::type_name::<T>())
                .unwrap_or(ResourceLayoutMeta::STATIC);
        meta.size = core::mem::size_of::<CoreResourceInner<T>>();
        meta.align = core::mem::align_of::<CoreResourceInner<T>>();
        meta
    }

    fn resolve_erased_keep(
        erased_keep: HeapResourceArc<dyn Any + Send + Sync + 'static>,
        stored_layout: ResourceLayoutMeta,
        expected: ResourceLayoutMeta,
    ) -> Result<CoreResourceBacking<T>, ColdResourceLookupError> {
        if let Ok(typed) = Arc::clone(erased_keep.as_arc()).downcast::<CoreResourceInner<T>>() {
            return Ok(CoreResourceBacking::Local(typed));
        }
        if let Some(reborrow) = crate::nif_resource::lookup_dev_inner_reborrower::<T>()
            && reborrow(&**erased_keep.as_arc(), &stored_layout).is_some()
        {
            return Ok(CoreResourceBacking::Reborrowed {
                erased: Arc::clone(erased_keep.as_arc()),
                stored_layout,
                reborrow,
            });
        }
        if !stored_layout.type_name.is_empty() && stored_layout.type_name == expected.type_name {
            let new_gen = expected
                .dylib_gen
                .max(stored_layout.dylib_gen.saturating_add(1));
            return Err(ColdResourceLookupError::StaleDevResource {
                type_name: stored_layout.type_name,
                old_gen: stored_layout.dylib_gen,
                new_gen,
            });
        }
        Err(ColdResourceLookupError::TypeMismatch {
            expected: expected.type_name,
            found: stored_layout.type_name,
        })
    }

    /// Recover a [`CoreResource<T>`] from `table` by [`ColdHandleId`].
    ///
    /// # Errors
    ///
    /// - [`ResourceError::AlreadyClosed`] if the slot was retired or `id.kind` is
    ///   not [`ColdKind::Resource`].
    /// - [`ResourceError::StaleDevResource`] if the handle belongs to an older
    ///   `dreamvm dev` `cdylib` generation whose layout hash changed.
    /// - [`ResourceError::TypeMismatch`] if the live slot holds a different type.
    pub fn from_cold_table(
        table: &ColdResourceTable,
        id: ColdHandleId,
    ) -> Result<Self, ResourceError> {
        if id.kind != ColdKind::Resource {
            return Err(ResourceError::AlreadyClosed);
        }
        let expected = Self::expected_dev_layout();
        let res = table
            .get_erased_resource_arc_checked_layout(id.slot_idx, id.generation, expected)
            .and_then(|(erased_keep, stored)| {
                Self::resolve_erased_keep(erased_keep, stored, expected)
            });
        match res {
            Ok(inner) => Ok(Self { inner }),
            Err(ColdResourceLookupError::MissingOrRetired) => Err(ResourceError::AlreadyClosed),
            Err(ColdResourceLookupError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            }) => Err(ResourceError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            }),
            Err(ColdResourceLookupError::TypeMismatch { found, .. }) => {
                Err(ResourceError::TypeMismatch {
                    expected: std::any::type_name::<T>(),
                    actual: if found.is_empty() {
                        "<mismatched cold resource>"
                    } else {
                        found
                    },
                })
            }
        }
    }

    /// Recover an external keep-counted [`ColdResourceArc<T>`] from `table`.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`], [`ResourceError::StaleDevResource`],
    /// or [`ResourceError::TypeMismatch`].
    pub fn get_keep_from_cold_table(
        table: &ColdResourceTable,
        id: ColdHandleId,
    ) -> Result<ColdResourceArc<T>, ResourceError> {
        if id.kind != ColdKind::Resource {
            return Err(ResourceError::AlreadyClosed);
        }
        let expected = Self::expected_dev_layout();
        match table.get_erased_resource_arc_checked_layout(id.slot_idx, id.generation, expected) {
            Ok((erased_keep, stored)) => {
                if let Ok(typed) = table.get_resource_arc_checked_layout::<CoreResourceInner<T>>(
                    id.slot_idx,
                    id.generation,
                    expected,
                ) {
                    drop(erased_keep);
                    Ok(ColdResourceArc {
                        keep_arc: ColdKeepBacking::Local(typed),
                    })
                } else if let Some(reborrow) =
                    crate::nif_resource::lookup_dev_inner_reborrower::<T>()
                    && reborrow(&**erased_keep.as_arc(), &stored).is_some()
                {
                    Ok(ColdResourceArc {
                        keep_arc: ColdKeepBacking::Reborrowed {
                            keep: erased_keep,
                            stored_layout: stored,
                            reborrow,
                        },
                    })
                } else if !stored.type_name.is_empty() && stored.type_name == expected.type_name {
                    Err(ResourceError::StaleDevResource {
                        type_name: stored.type_name,
                        old_gen: stored.dylib_gen,
                        new_gen: expected.dylib_gen.max(stored.dylib_gen.saturating_add(1)),
                    })
                } else {
                    Err(ResourceError::TypeMismatch {
                        expected: std::any::type_name::<T>(),
                        actual: if stored.type_name.is_empty() {
                            "<mismatched cold resource>"
                        } else {
                            stored.type_name
                        },
                    })
                }
            }
            Err(ColdResourceLookupError::MissingOrRetired) => Err(ResourceError::AlreadyClosed),
            Err(ColdResourceLookupError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            }) => Err(ResourceError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            }),
            Err(ColdResourceLookupError::TypeMismatch { found, .. }) => {
                Err(ResourceError::TypeMismatch {
                    expected: std::any::type_name::<T>(),
                    actual: if found.is_empty() {
                        "<mismatched cold resource>"
                    } else {
                        found
                    },
                })
            }
        }
    }

    /// Recover a [`CoreResource<T>`] from a [`SharedColdResourceTable`].
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] if retired or mismatched, or
    /// [`ResourceError::StaleDevResource`] if the handle belongs to an older
    /// `dreamvm dev` `cdylib` generation whose layout hash changed.
    pub fn from_shared_cold_table(
        table: &SharedColdResourceTable,
        id: ColdHandleId,
    ) -> Result<Self, ResourceError> {
        if id.kind != ColdKind::Resource {
            return Err(ResourceError::AlreadyClosed);
        }
        let expected = Self::expected_dev_layout();
        let res = table
            .get_erased_resource_arc_checked_layout(id.slot_idx, id.generation, expected)
            .and_then(|(erased_keep, stored)| {
                Self::resolve_erased_keep(erased_keep, stored, expected)
            });
        match res {
            Ok(inner) => Ok(Self { inner }),
            Err(ColdResourceLookupError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            }) => Err(ResourceError::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            }),
            Err(
                ColdResourceLookupError::MissingOrRetired
                | ColdResourceLookupError::TypeMismatch { .. },
            ) => Err(ResourceError::AlreadyClosed),
        }
    }

    /// Decode a 2-word `HDR_COLD_HANDLE` word from `heap` and resolve it in `table`.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] or [`ResourceError::TypeMismatch`].
    pub fn from_heap_word(
        heap: &HeapMut<'_>,
        table: &ColdResourceTable,
        raw: RawWord,
    ) -> Result<Self, ResourceError> {
        let id = read_cold_handle_in_heap(heap, raw).ok_or(ResourceError::AlreadyClosed)?;
        Self::from_cold_table(table, id)
    }

    /// Decode a 2-word `HDR_COLD_HANDLE` word from a [`TurnRead`] view and
    /// resolve it in `table`.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceError::AlreadyClosed`] or [`ResourceError::TypeMismatch`].
    pub fn from_turn_read<'turn>(
        read: &TurnRead<'_, 'turn>,
        table: &ColdResourceTable,
        word: BrandWord<'turn>,
    ) -> Result<Self, ResourceError> {
        let id = read_cold_handle(read, word).ok_or(ResourceError::AlreadyClosed)?;
        Self::from_cold_table(table, id)
    }
}

fn run_inner_dtor<T: ResourceState>(any: &dyn Any) {
    let _caught = CaughtDispatch::new();
    let _ = any.downcast_ref::<CoreResourceInner<T>>();
}

/// Drain all ready pending finalizers from `table` under [`CaughtDispatch`] so
/// destructors observe [`in_caught_dispatch()`] `== true` and panics are isolated.
pub fn drain_cold_finalizers_caught(table: &mut ColdResourceTable) -> FinalizerDrainStats {
    let _caught = CaughtDispatch::new();
    table.drain_finalizers()
}

/// Drain all ready pending finalizers from a [`SharedColdResourceTable`] under
/// [`CaughtDispatch`] without holding the table mutex across destructors.
pub fn drain_shared_cold_finalizers_caught(table: &SharedColdResourceTable) -> FinalizerDrainStats {
    let _caught = CaughtDispatch::new();
    table.drain_finalizers()
}

/// Attach a [`ResourceMonitor`] to `id` in `table`.
pub fn add_monitor_in_cold_table(
    table: &mut ColdResourceTable,
    id: ColdHandleId,
    monitor: ResourceMonitor,
) -> bool {
    if id.kind != ColdKind::Resource {
        return false;
    }
    table.add_monitor(id.slot_idx, id.generation, monitor)
}

/// Remove a [`ResourceMonitor`] matching `ref_raw` from `id` in `table`.
pub fn remove_monitor_in_cold_table(
    table: &mut ColdResourceTable,
    id: ColdHandleId,
    ref_raw: RawWord,
) -> bool {
    if id.kind != ColdKind::Resource {
        return false;
    }
    table.remove_monitor(id.slot_idx, id.generation, ref_raw)
}

/// Non-generic release codegen verification probe: resolves a `CoreResource<u64>`
/// slot in `ColdResourceTable` and reads its `u64` value with zero `sret` stack
/// spills and zero `panic_bounds_check` calls.
#[inline(never)]
#[must_use]
pub fn core_resource_lookup_probe(
    table: &ColdResourceTable,
    slot_idx: u32,
    generation: u32,
) -> Option<u64> {
    let inner = table.get::<CoreResourceInner<u64>>(slot_idx, generation)?;
    let guard = inner.value.lock().ok()?;
    *guard
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Probe;

    static PROBE_COUNT: AtomicUsize = AtomicUsize::new(0);

    impl NifResource for Probe {
        const RESOURCE_NAME: &'static str = "core_resource_owner_leak_probe";

        fn live_count() -> &'static AtomicUsize {
            &PROBE_COUNT
        }
    }

    impl CoreOnOwnerDown for Probe {
        fn on_owner_down(&self, _owner: CorePid) {}
    }

    fn tracked(registry: &CoreResourceOwnerRegistry) -> (usize, usize) {
        let leases = registry.leases.lock().unwrap().len();
        let buckets = registry.buckets.lock().unwrap().len();
        (leases, buckets)
    }

    #[test]
    fn exited_owners_leave_no_registry_entries() {
        let registry = Arc::new(CoreResourceOwnerRegistry::new());
        let mut held = Vec::new();
        for serial in 0..64 {
            let pid = CorePid::new(1000 + serial, 1);
            let owner = registry.owner_for(pid);
            held.push(CoreResource::new_owned(Probe, &owner).expect("live owner"));
            assert_eq!(registry.fire_owner_down(pid), 1);
            // A capability captured before the sweep stays revoked and does
            // not recreate a bucket for the dead owner.
            assert_eq!(
                CoreResource::new_owned(Probe, &owner).unwrap_err(),
                ResourceOwnerError::OwnerExited
            );
            // Owners that never registered a hook leave nothing either.
            let idle = CorePid::new(5000 + serial, 1);
            let _ = registry.owner_for(idle);
            assert_eq!(registry.fire_owner_down(idle), 0);
        }
        assert_eq!(tracked(&registry), (0, 0));
    }
}
